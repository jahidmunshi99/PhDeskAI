import { memo, useState } from "react";
import { BookOpen, Bot, Braces, Brain, Server, Camera, ChevronDown, Download, Type, ChevronRight, FilePen, FilePlus2, FileText, FolderTree, Globe, Keyboard, MousePointerClick, MoveVertical, ScrollText, Search, SquareTerminal, Undo2, Wrench, type LucideIcon } from "lucide-react";
import type { Message, PendingApproval, TextOverlay, ToolCall } from "../lib/types";
import { useComposed } from "../lib/overlay";
import { Markdown } from "./Markdown";

export function DiffView({ diff }: { diff: string }) {
  const lines = diff.split("\n");
  return (
    <div className="diff">
      {lines.map((l, i) => {
        const cls = l.startsWith("+++") || l.startsWith("---") ? "d-head" : l.startsWith("@@") ? "d-hunk" : l.startsWith("+") ? "d-add" : l.startsWith("-") ? "d-del" : "";
        return (
          <div key={i} className={`d-line ${cls}`}>
            {l || " "}
          </div>
        );
      })}
    </div>
  );
}

const ICON: Record<string, LucideIcon> = {
  list_files: FolderTree,
  read_file: FileText,
  search: Search,
  edit_file: FilePen,
  write_file: FilePlus2,
  run_command: SquareTerminal,
  browser_open: Globe,
  browser_read: Globe,
  browser_back: Undo2,
  browser_click: MousePointerClick,
  browser_type: Keyboard,
  browser_screenshot: Camera,
  browser_click_at: MousePointerClick,
  browser_scroll: MoveVertical,
  browser_key: Keyboard,
  browser_console: ScrollText,
  browser_eval: Braces,
  memory_save: Brain,
  memory_read: Brain,
  memory_delete: Brain,
  skill_load: BookOpen,
  start_task: SquareTerminal,
  task_output: SquareTerminal,
  task_stop: SquareTerminal,
  server_run: Server,
  ask_agent: Bot,
};

function ToolIcon({ name }: { name: string }) {
  const I = ICON[name] ?? Wrench;
  return <I size={15} />;
}

export function ToolCard({ m }: { m: Message }) {
  const t = m.tool;
  const [open, setOpen] = useState(false);
  if (!t) return null;
  const hasBody = !!(t.diff || t.output || m.images?.length);
  return (
    <div className={`tool tool-${t.status}`}>
      <button className="tool-head" onClick={() => hasBody && setOpen(!open)} aria-expanded={open} disabled={!hasBody}>
        <span className="tool-icon" aria-hidden>
          <ToolIcon name={t.name} />
        </span>
        <span className="tool-summary">{t.summary}</span>
        <span className={`badge badge-${t.status}`}>{t.status === "ok" ? "done" : t.status === "denied" ? "declined" : "error"}</span>
        {hasBody && <span className="chev">{open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}</span>}
      </button>
      {open && (
        <div className="tool-body">
          {t.diff && <DiffView diff={t.diff} />}
          <Shots m={m} />
          {t.output && <pre className="tool-output">{t.output}</pre>}
        </div>
      )}
    </div>
  );
}

/** A browser screenshot the model saw, inside its step. */
function Shots({ m }: { m: Message }) {
  if (!m.images?.length) return null;
  return (
    <>
      {m.images.map((u, i) => (
        <img key={i} className="step-shot" src={u} alt="Screenshot the AI took" />
      ))}
    </>
  );
}

const KIND: Record<string, [string, string]> = {
  read_file: ["Read", "file"],
  list_files: ["Listed", "folder"],
  search: ["Searched", "time"],
  edit_file: ["Edited", "file"],
  write_file: ["Wrote", "file"],
  run_command: ["Ran", "command"],
  browser_open: ["Opened", "page"],
  browser_read: ["Read", "page"],
  browser_back: ["Went back", "time"],
  browser_click: ["Clicked", "time"],
  browser_type: ["Typed", "time"],
  browser_screenshot: ["Took", "screenshot"],
  browser_click_at: ["Clicked", "time"],
  browser_scroll: ["Scrolled", "time"],
  browser_key: ["Pressed", "key"],
  browser_console: ["Read the console", "time"],
  browser_eval: ["Ran", "script"],
};

/** "Read 3 files, ran 2 commands" — what a run of steps did, in words. */
export function activityTitle(tools: Message[]): string {
  const counts = new Map<string, number>();
  for (const m of tools) {
    const k = m.tool?.name ?? "tool";
    counts.set(k, (counts.get(k) ?? 0) + 1);
  }
  const parts = [...counts].map(([k, n]) => {
    const [verb, noun] = KIND[k] ?? ["Used", "tool"];
    if (noun === "time") return n === 1 ? verb : `${verb} ${n} times`;
    return `${verb} ${n} ${noun}${n === 1 ? "" : "s"}`;
  });
  const t = parts.join(", ").toLowerCase();
  return t.charAt(0).toUpperCase() + t.slice(1);
}

function StepRow({ m }: { m: Message }) {
  const t = m.tool!;
  const [open, setOpen] = useState(false);
  const hasBody = !!(t.diff || t.output || m.images?.length);
  const raw = t.summary.startsWith("$ ");
  return (
    <div className="step">
      <button className="step-head" onClick={() => hasBody && setOpen(!open)} aria-expanded={open} disabled={!hasBody}>
        <span className="tool-icon" aria-hidden>
          <ToolIcon name={t.name} />
        </span>
        <span className={`step-text${raw ? " mono" : ""}`}>{t.summary}</span>
        {t.status !== "ok" && <span className={`badge badge-${t.status}`}>{t.status === "denied" ? "declined" : "failed"}</span>}
        {hasBody && <span className="chev">{open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}</span>}
      </button>
      {open && (
        <div className="tool-body">
          {t.diff && <DiffView diff={t.diff} />}
          <Shots m={m} />
          {t.output && t.name !== "browser_screenshot" && <pre className="tool-output">{t.output}</pre>}
        </div>
      )}
    </div>
  );
}

/** A run of tool steps shown as one readable line ("Ran 2 commands ›"); opens to the steps, each opens to its detail. */
export const ActivityGroup = memo(function ActivityGroup({ tools, thoughts, live }: { tools: Message[]; thoughts: string; live: boolean }) {
  const [open, setOpen] = useState(false);
  const failed = tools.filter((m) => m.tool?.status === "error").length;
  const declined = tools.filter((m) => m.tool?.status === "denied").length;
  // One step: its own description is the clearest title.
  const title = tools.length === 1 ? tools[0]!.tool!.summary : activityTitle(tools);
  return (
    <div className={`activity${open ? " open" : ""}`}>
      <button className="activity-head" onClick={() => setOpen(!open)} aria-expanded={open}>
        {live ? <span className="spinner" aria-hidden /> : null}
        <span className={`activity-title${tools.length === 1 && title.startsWith("$ ") ? " mono" : ""}`}>{title}</span>
        {failed > 0 && <span className="activity-flag err">{failed} failed</span>}
        {declined > 0 && <span className="activity-flag">{declined} declined</span>}
        <span className="chev">{open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}</span>
      </button>
      {open && (
        <div className="activity-body">
          {thoughts.trim() && <Thinking text={thoughts} live={false} />}
          {tools.map((m) => (
            <StepRow key={m.id} m={m} />
          ))}
        </div>
      )}
    </div>
  );
});

function Thinking({ text, live }: { text: string; live: boolean }) {
  const [open, setOpen] = useState(false);
  if (!text.trim()) return null;
  return (
    <div className="thinking">
      <button className="link-btn" onClick={() => setOpen(!open)}>
        <Brain size={13} /> {live ? "Thinking…" : "Thought"} <span className="muted">· {Math.round(text.length / 4)} tokens</span>
      </button>
      {open && <div className="thinking-body">{text}</div>}
    </div>
  );
}

function PendingCall({ call }: { call: ToolCall }) {
  let label = call.name;
  try {
    const a = JSON.parse(call.arguments || "{}");
    label =
      call.name === "ask_agent" && a.agent
        ? `Ask ${a.agent === "codex" ? "Codex" : a.agent === "claude" ? "Claude Code" : a.agent === "gemini" ? "Gemini" : String(a.agent)}: ${String(a.task ?? "").split("\n")[0]}`
        : a.path
          ? `${call.name} ${a.path}`
          : a.command
            ? `$ ${String(a.command).split("\n")[0]}`
            : a.pattern
              ? `search “${a.pattern}”`
              : call.name;
  } catch {
    /* partial JSON */
  }
  return (
    <div className="tool tool-pending">
      <div className="tool-head">
        <span className="spinner" aria-hidden />
        <span className="tool-summary">{label}</span>
      </div>
    </div>
  );
}

export const UserMessage = memo(function UserMessage({ m, onImage }: { m: Message; onImage: (u: string) => void }) {
  return (
    <div className="msg msg-user">
      <div className="bubble">
        {!!m.images?.length && (
          <div className="thumbs">
            {m.images.map((u, i) => (
              <button key={i} className="thumb" onClick={() => onImage(u)} aria-label="Open image">
                <img src={u} alt="" />
              </button>
            ))}
          </div>
        )}
        {!!m.attachments?.length && (
          <div className="chips">
            {m.attachments.map((a, i) => (
              <span key={i} className="chip" title={`${a.text.length.toLocaleString()} characters`}>
                <FileText size={13} /> {a.name}
              </span>
            ))}
          </div>
        )}
        {m.content && <div className="user-text">{m.content}</div>}
      </div>
    </div>
  );
});

/** A drawn picture, with its words composed on (the same drawing Open and Save use). */
function MadeImage({ url, overlay, onImage, onSaveImage, onEditText }: { url: string; overlay?: TextOverlay | null; onImage?: (u: string) => void; onSaveImage?: (u: string) => void; onEditText?: () => void }) {
  const shown = useComposed(url, overlay);
  return (
    <div className="made-image-wrap">
      <button className="made-image" onClick={() => onImage?.(shown)} aria-label="Open picture">
        <img src={shown} alt={overlay?.text ?? ""} />
      </button>
      <div className="made-image-actions">
        {onSaveImage && (
          <button className="btn sm ghost" onClick={() => onSaveImage(shown)}>
            <Download size={14} /> Save…
          </button>
        )}
        {onEditText && (
          <button className="btn sm ghost" onClick={onEditText} title="Write words on the picture with a real font (Bangla works)">
            <Type size={14} /> {overlay ? "Edit text" : "Add text"}
          </button>
        )}
      </div>
    </div>
  );
}

export const AssistantMessage = memo(function AssistantMessage({
  m,
  live,
  answeredCalls,
  showPending,
  onImage,
  onSaveImage,
  onEditText,
}: {
  m: Message;
  live: boolean;
  answeredCalls: Set<string>;
  showPending: boolean;
  onImage?: (u: string) => void;
  onSaveImage?: (u: string) => void;
  /** The picture's "Text" button (main chat only). */
  onEditText?: (m: Message) => void;
}) {
  const stats = m.stats;
  return (
    <div className="msg msg-assistant">
      <Thinking text={m.reasoning ?? ""} live={live && !m.content} />
      {!!m.images?.length && (
        <div className="made-images">
          {m.images.map((u, i) => (
            <MadeImage key={i} url={u} overlay={i === 0 ? m.overlay : null} onImage={onImage} onSaveImage={onSaveImage} onEditText={i === 0 && onEditText ? () => onEditText(m) : undefined} />
          ))}
        </div>
      )}
      {m.content ? <Markdown text={m.content} /> : live && !m.reasoning ? <div className="typing"><span /><span /><span /></div> : null}
      {showPending && m.tool_calls?.filter((c) => !answeredCalls.has(c.id)).map((c) => <PendingCall key={c.id} call={c} />)}
      {m.note && <div className="note">{m.note}</div>}
      {!live && stats && stats.output_tokens > 0 && !!m.content.trim() && !m.tool_calls?.length && (
        <div className="stats muted">
          {stats.output_tokens.toLocaleString()} tokens
          {stats.tokens_per_second > 0 && ` · ${stats.tokens_per_second.toFixed(0)} tok/s`}
          {stats.ms > 0 && ` · ${(stats.ms / 1000).toFixed(1)}s`}
        </div>
      )}
    </div>
  );
});

const TITLE: Record<string, string> = { edit: "Allow this change?", command: "Run this command?", browse: "Open this page?", fetch: "Read this page?", click: "Click this?", type: "Type this text?", script: "Run this JavaScript in the page?", memory: "Save this to memory?", server: "Run this on the server?", server_danger: "Run this on the server? It may change something there.", agent: "Hand this to another AI?", agent_ro: "Hand this to another AI?", agent_edit: "Let another AI change files?" };
const VERB: Record<string, string> = { edit: "Allow", command: "Run", browse: "Open", fetch: "Read", click: "Click", type: "Type", script: "Run", memory: "Save", server: "Run", server_danger: "Run", agent: "Run read-only", agent_ro: "Run read-only", agent_edit: "Run and allow edits" };

export function ApprovalCard({
  a,
  onAnswer,
}: {
  a: PendingApproval;
  onAnswer: (decision: "allow" | "allow_all" | "allow_site" | "deny", reason?: string) => void;
}) {
  const [denying, setDenying] = useState(false);
  const [reason, setReason] = useState("");
  return (
    <div className="approval" role="group" aria-label="Approval needed">
      <div className="approval-title">
        {TITLE[a.kind]} <span className="muted">{a.summary}</span>
      </div>
      {a.diff && <DiffView diff={a.diff} />}
      {a.image && (
        <div className="approval-shot">
          <img src={a.image} alt="Where BHAI will click" />
          {a.point && <span className="shot-mark" style={{ left: `${a.point[0] * 100}%`, top: `${a.point[1] * 100}%` }} aria-hidden />}
        </div>
      )}
      {a.kind === "script" && <div className="approval-note">The script can read and change anything on this page with your sign-ins, password fields included (the other browser tools never touch those). Run it only if you understand it.</div>}
      {a.command && <pre className={a.kind === "command" || a.kind === "script" ? "cmd" : "cmd soft"}>{a.command}</pre>}
      {a.kind.startsWith("agent") && (
        <div className="approval-note">
          {a.kind === "agent_edit"
            ? "It works in this project folder and may change files without asking each time (Codex: commands run in its sandbox; Claude Code: file edits only). It uses your own subscription."
            : "It works in this project folder and only reads and reports. It uses your own subscription."}
        </div>
      )}
      {denying ? (
        <div className="approval-actions">
          <input
            autoFocus
            className="input grow"
            placeholder="Tell the AI what to do instead (optional)"
            value={reason}
            onChange={(e) => setReason(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") onAnswer("deny", reason);
              if (e.key === "Escape") setDenying(false);
            }}
          />
          <button className="btn danger" onClick={() => onAnswer("deny", reason)}>
            Decline
          </button>
          <button className="btn" onClick={() => setDenying(false)}>
            Back
          </button>
        </div>
      ) : (
        <div className="approval-actions">
          <button className="btn primary" onClick={() => onAnswer("allow")}>
            {VERB[a.kind]}
          </button>
          {(a.kind === "browse" || a.kind === "click") && (
            <button className="btn" onClick={() => onAnswer("allow_site")} title="Clicking and opening links shown on this site will not ask again in this chat. Typing, and addresses BHAI makes up itself, still ask.">
              Allow this site in this chat
            </button>
          )}
          {a.kind === "fetch" && (
            <button className="btn" onClick={() => onAnswer("allow_site")} title="Pages on this site will be read without asking again in this chat.">
              Allow this site in this chat
            </button>
          )}
          {a.kind === "server" && (
            <button className="btn" onClick={() => onAnswer("allow_site")} title="Read-only commands on this server will not ask again in this chat. Commands that change, delete, stop or restart something still ask every time.">
              Allow this server in this chat
            </button>
          )}
          {a.kind === "agent" && (
            <button className="btn" onClick={() => onAnswer("allow_all")} title="Let it change files in this project folder for this run.">
              Allow edits too
            </button>
          )}
          {a.kind === "edit" && (
            <button className="btn" onClick={() => onAnswer("allow_all")} title="Edits in this chat will no longer ask (until you turn it off or restart BHAI). Commands still ask.">
              Allow all edits in this chat
            </button>
          )}
          <button className="btn" onClick={() => setDenying(true)}>
            Decline…
          </button>
        </div>
      )}
    </div>
  );
}

/** "Saved to memory: name · Undo" under the answer that saved it. */
export function MemoryNote({ m, onUndo }: { m: Message; onUndo: () => Promise<void> }) {
  const [state, setState] = useState<"idle" | "busy" | "undone">("idle");
  const meta = m.tool?.meta as { name?: string; updated?: boolean } | undefined;
  if (!meta?.name) return null;
  return (
    <div className="memory-note">
      <Brain size={14} />
      <span className="grow">
        {state === "undone" ? `Memory change undone: ${meta.name}` : `${meta.updated ? "Memory updated" : "Saved to memory"}: ${meta.name}`}
      </span>
      {state !== "undone" && (
        <button
          className="link-btn"
          disabled={state === "busy"}
          onClick={() => {
            setState("busy");
            onUndo()
              .then(() => setState("undone"))
              .catch(() => setState("idle"));
          }}
        >
          Undo
        </button>
      )}
    </div>
  );
}
