import { useCallback, useEffect, useMemo, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { ArrowLeft, AtSign, ChevronDown, ChevronRight, File, FileDiff, Folder, FolderOpen, Globe, ListTree, MessagesSquare, PanelRight, RefreshCw, Square, SquareTerminal, Trash2, Workflow, X, type LucideIcon } from "lucide-react";
import { api, errText } from "../lib/api";
import { keys } from "../lib/platform";
import type { Chat, DirEntry, PanelKind, Project, TaskView } from "../lib/types";
import { DiffView } from "./Messages";

export const PANELS: { kind: PanelKind; name: string; icon: LucideIcon; keys?: string }[] = [
  { kind: "changes", name: "Changes", icon: FileDiff, keys: "⇧⌘D" },
  { kind: "browser", name: "Browser", icon: Globe, keys: "⇧⌘B" },
  { kind: "files", name: "Files", icon: ListTree, keys: "⇧⌘F" },
  { kind: "terminal", name: "Terminal", icon: SquareTerminal, keys: "⌘J" },
  { kind: "side", name: "Side chat", icon: MessagesSquare, keys: "⌘;" },
  { kind: "tasks", name: "Background tasks", icon: Workflow },
];

/** The panel's shortcut from a key event, if it is one. */
export function panelForKey(e: KeyboardEvent): PanelKind | null {
  if (!(e.metaKey || e.ctrlKey) || e.altKey) return null;
  const k = e.key.toLowerCase();
  if (e.shiftKey) return k === "d" ? "changes" : k === "b" ? "browser" : k === "f" ? "files" : null;
  return k === "j" ? "terminal" : k === ";" ? "side" : null;
}

export interface FileChange {
  path: string;
  adds: number;
  dels: number;
  diffs: string[];
}

/** Files the AI changed in this chat (successful edits/writes), in the order first changed. */
export function chatChanges(chat: Chat | null): FileChange[] {
  if (!chat) return [];
  const map = new Map<string, FileChange>();
  for (const m of chat.messages) {
    const t = m.tool;
    if (!t || t.status !== "ok" || !t.diff || (t.name !== "edit_file" && t.name !== "write_file")) continue;
    const head = /^\+\+\+ (?:b\/)?(.+)$/m.exec(t.diff);
    const path = (head?.[1] ?? t.summary.replace(/^(Edit|Write|Create)\s+/, "")).trim();
    const c = map.get(path) ?? { path, adds: 0, dels: 0, diffs: [] };
    for (const l of t.diff.split("\n")) {
      if (l.startsWith("+") && !l.startsWith("+++")) c.adds++;
      else if (l.startsWith("-") && !l.startsWith("---")) c.dels++;
    }
    c.diffs.push(t.diff);
    map.set(path, c);
  }
  return [...map.values()];
}

/** The empty panel: pick what to show (as in Claude). */
export function PanelLauncher({ onPick, onHide, changes }: { onPick: (k: PanelKind) => void; onHide: () => void; changes: FileChange[] }) {
  const adds = changes.reduce((n, c) => n + c.adds, 0);
  const dels = changes.reduce((n, c) => n + c.dels, 0);
  return (
    <aside className="browser-pane side-panel" aria-label="Side panel">
      <div className="panel-head">
        <span className="grow" />
        <HideBtn onHide={onHide} />
      </div>
      <div className="panel-launcher">
        {PANELS.map((p) => (
          <button key={p.kind} className="launcher-row" onClick={() => onPick(p.kind)}>
            <p.icon size={17} />
            <span className="grow">
              {p.name}
              {p.kind === "changes" && (adds > 0 || dels > 0) && (
                <span className="launcher-count">
                  <span className="add">+{adds}</span> <span className="del">−{dels}</span>
                </span>
              )}
            </span>
            {p.keys && <kbd>{keys(p.keys)}</kbd>}
          </button>
        ))}
      </div>
    </aside>
  );
}

function HideBtn({ onHide }: { onHide: () => void }) {
  return (
    <button className="icon-btn" aria-label="Hide side panel" title={`Hide side panel (${keys("⌘.")})`} onClick={onHide}>
      <PanelRight size={18} />
    </button>
  );
}

/** A panel's top row: which panel (click to switch) … extra buttons … hide. */
export function PanelHead({ kind, onMenu, onHide, children }: { kind: PanelKind; onMenu: () => void; onHide: () => void; children?: React.ReactNode }) {
  const p = PANELS.find((x) => x.kind === kind)!;
  return (
    <div className="panel-head">
      <button className="panel-switch" title="Show another panel" aria-label={`${p.name}: show another panel`} onClick={onMenu}>
        <p.icon size={16} /> <span>{p.name}</span> <ChevronDown size={14} />
      </button>
      <span className="grow" />
      {children}
      <HideBtn onHide={onHide} />
    </div>
  );
}

// ---------------------------------------------------------------- Changes

export function ChangesPanel({ chat, head }: { chat: Chat | null; head: React.ReactNode }) {
  const changes = useMemo(() => chatChanges(chat), [chat]);
  const [open, setOpen] = useState<string | null>(null);
  return (
    <aside className="browser-pane side-panel" aria-label="Changes">
      {head}
      <div className="panel-body">
        {changes.length === 0 ? (
          <div className="panel-empty">
            <FileDiff size={26} />
            <p>No changes yet</p>
            <p className="small muted">Files the AI edits or creates in this chat show here, with what changed.</p>
          </div>
        ) : (
          <ul className="change-list">
            {changes.map((c) => (
              <li key={c.path}>
                <button className="change-row" aria-expanded={open === c.path} onClick={() => setOpen(open === c.path ? null : c.path)}>
                  {open === c.path ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                  <span className="grow change-path" title={c.path}>
                    {c.path}
                  </span>
                  <span className="add">+{c.adds}</span> <span className="del">−{c.dels}</span>
                </button>
                {open === c.path && (
                  <div className="change-diffs">
                    {c.diffs.map((d, i) => (
                      <DiffView key={i} diff={d} />
                    ))}
                  </div>
                )}
              </li>
            ))}
          </ul>
        )}
      </div>
    </aside>
  );
}

// ---------------------------------------------------------------- Files

function Tree({ projectId, path, depth, onOpen, onError }: { projectId: string; path: string; depth: number; onOpen: (p: string) => void; onError: (m: string) => void }) {
  const [items, setItems] = useState<DirEntry[] | null>(null);
  const [open, setOpen] = useState<Set<string>>(new Set());
  useEffect(() => {
    let live = true;
    api
      .filesList(projectId, path)
      .then((v) => live && setItems(v))
      .catch((e) => {
        if (live) setItems([]);
        onError(errText(e));
      });
    return () => {
      live = false;
    };
  }, [projectId, path, onError]);
  if (!items) return <div className="tree-loading small muted" style={{ paddingLeft: 12 + depth * 14 }}>Loading…</div>;
  if (items.length === 0 && depth === 0) return <p className="small muted pad">This folder is empty.</p>;
  return (
    <ul className="tree">
      {items.map((it) => (
        <li key={it.path}>
          <button
            className="tree-row"
            style={{ paddingLeft: 8 + depth * 14 }}
            title={it.path}
            aria-expanded={it.dir ? open.has(it.path) : undefined}
            onClick={() => {
              if (!it.dir) return onOpen(it.path);
              setOpen((o) => {
                const n = new Set(o);
                if (n.has(it.path)) n.delete(it.path);
                else n.add(it.path);
                return n;
              });
            }}
          >
            {it.dir ? (open.has(it.path) ? <ChevronDown size={13} /> : <ChevronRight size={13} />) : <span className="tree-gap" />}
            {it.dir ? open.has(it.path) ? <FolderOpen size={15} /> : <Folder size={15} /> : <File size={15} />}
            <span className="tree-name">{it.name}</span>
          </button>
          {it.dir && open.has(it.path) && <Tree projectId={projectId} path={it.path} depth={depth + 1} onOpen={onOpen} onError={onError} />}
        </li>
      ))}
    </ul>
  );
}

export function FilesPanel({ project, head, onError }: { project: Project | null; head: React.ReactNode; onError: (m: string) => void }) {
  const [file, setFile] = useState<string | null>(null);
  const [text, setText] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [gen, setGen] = useState(0);
  useEffect(() => {
    setFile(null);
  }, [project?.id]);
  useEffect(() => {
    if (!file || !project) return;
    let live = true;
    setText(null);
    setErr(null);
    api
      .filesRead(project.id, file)
      .then((t) => live && setText(t))
      .catch((e) => live && setErr(errText(e)));
    return () => {
      live = false;
    };
  }, [file, project]);
  const quiet = useCallback((m: string) => onError(m), [onError]);
  return (
    <aside className="browser-pane side-panel" aria-label="Files">
      {head}
      {!project ? (
        <div className="panel-body">
          <div className="panel-empty">
            <ListTree size={26} />
            <p>No project folder</p>
            <p className="small muted">This is a plain chat. Open a chat in a project to see its files here.</p>
          </div>
        </div>
      ) : file ? (
        <>
          <div className="panel-sub">
            <button className="icon-btn sm" aria-label="Back to the file list" title="Back" onClick={() => setFile(null)}>
              <ArrowLeft size={16} />
            </button>
            <span className="grow file-path" title={file}>
              {file}
            </span>
            <button className="btn sm" title="Add @file to your message" onClick={() => window.dispatchEvent(new CustomEvent("phdeskai-mention", { detail: file }))}>
              <AtSign size={14} /> Mention
            </button>
          </div>
          <div className="panel-body">
            {err ? (
              <p className="small muted pad">{err}</p>
            ) : text === null ? (
              <p className="small muted pad">Loading…</p>
            ) : (
              <div className="code-view" role="region" aria-label={file} tabIndex={0}>
                {text.split("\n").map((l, i) => (
                  <div key={i} className="code-line">
                    <span className="ln">{i + 1}</span>
                    <span className="lt">{l || " "}</span>
                  </div>
                ))}
              </div>
            )}
          </div>
        </>
      ) : (
        <>
          <div className="panel-sub">
            <Folder size={15} />
            <span className="grow file-path" title={project.path}>
              {project.name}
            </span>
            <button className="icon-btn sm" aria-label="Refresh" title="Refresh" onClick={() => setGen((g) => g + 1)}>
              <RefreshCw size={14} />
            </button>
          </div>
          <div className="panel-body">
            <Tree key={`${project.id}-${gen}`} projectId={project.id} path="" depth={0} onOpen={setFile} onError={quiet} />
          </div>
        </>
      )}
    </aside>
  );
}

// ---------------------------------------------------------------- Background tasks

function ago(ms: number) {
  const s = Math.max(0, Math.round((Date.now() - ms) / 1000));
  return s < 60 ? `${s}s` : s < 3600 ? `${Math.floor(s / 60)}m` : `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
}

export function TasksPanel({ head, chatTitle, onError }: { head: React.ReactNode; chatTitle: (id: string) => string; onError: (m: string) => void }) {
  const [tasks, setTasks] = useState<TaskView[]>([]);
  const [open, setOpen] = useState<string | null>(null);
  const [out, setOut] = useState("");
  const refresh = useCallback(() => void api.tasksList().then(setTasks).catch(() => {}), []);
  useEffect(() => {
    refresh();
    const un = listen("tasks-changed", refresh);
    const t = window.setInterval(refresh, 2000);
    return () => {
      window.clearInterval(t);
      void un.then((f) => f());
    };
  }, [refresh]);
  // The open task's output, live while it runs.
  useEffect(() => {
    if (!open) return;
    let live = true;
    const pull = () => void api.taskOutput(open).then((o) => live && setOut(o)).catch(() => live && setOpen(null));
    pull();
    const t = window.setInterval(pull, 1000);
    return () => {
      live = false;
      window.clearInterval(t);
    };
  }, [open]);
  const cur = tasks.find((t) => t.id === open);
  return (
    <aside className="browser-pane side-panel" aria-label="Background tasks">
      {head}
      {cur ? (
        <>
          <div className="panel-sub">
            <button className="icon-btn sm" aria-label="Back to the task list" title="Back" onClick={() => setOpen(null)}>
              <ArrowLeft size={16} />
            </button>
            <span className="grow file-path" title={cur.command}>
              {cur.title}
            </span>
            {cur.state === "running" && (
              <button className="btn sm" onClick={() => void api.taskStop(cur.id).then(refresh).catch((e) => onError(errText(e)))}>
                <Square size={12} /> Stop
              </button>
            )}
          </div>
          <div className="panel-body">
            <pre className="task-cmd">$ {cur.command}</pre>
            <pre className="task-out">{out || "(no output yet)"}</pre>
          </div>
        </>
      ) : (
        <div className="panel-body">
          {tasks.length === 0 ? (
            <div className="panel-empty">
              <Workflow size={26} />
              <p>No background tasks</p>
              <p className="small muted">Long-running commands the AI starts, such as a dev server, show here with their output. You can stop them any time; they all stop when PhDeskAI quits.</p>
            </div>
          ) : (
            <ul className="task-list">
              {tasks.map((t) => (
                <li key={t.id} className="task-row">
                  <button className="task-main" onClick={() => setOpen(t.id)}>
                    <span className={`task-dot ${t.state}`} aria-hidden />
                    <span className="grow task-text">
                      <span className="task-title">{t.title}</span>
                      <span className="small muted task-sub">
                        {t.state === "running" ? `Running ${ago(t.started_ms)}` : t.state === "stopped" ? "Stopped" : t.exit_code === 0 ? "Finished" : `Exited${t.exit_code !== null ? ` (${t.exit_code})` : ""}`} · {chatTitle(t.chat_id)}
                      </span>
                    </span>
                  </button>
                  {t.state === "running" ? (
                    <button className="icon-btn sm" aria-label={`Stop ${t.title}`} title="Stop" onClick={() => void api.taskStop(t.id).then(refresh).catch((e) => onError(errText(e)))}>
                      <Square size={13} />
                    </button>
                  ) : (
                    <button className="icon-btn sm" aria-label={`Remove ${t.title} from the list`} title="Remove from the list" onClick={() => void api.taskForget(t.id).then(refresh)}>
                      <Trash2 size={13} />
                    </button>
                  )}
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
    </aside>
  );
}

export { X };
