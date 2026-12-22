import { createContext, memo, useContext, useEffect, useState, type ReactNode } from "react";
import { BookOpen, Bot, CircleHelp, Braces, Brain, Server, Camera, ChevronDown, Download, Type, ChevronRight, FilePen, FilePlus2, FileText, FolderTree, Globe, Keyboard, MousePointerClick, MoveVertical, ScrollText, Search, SquareTerminal, Undo2, Wrench, type LucideIcon } from "lucide-react";
import { exitCodeOf, picturePaths, type Message, type PendingApproval, type TextOverlay, type ToolCall, type ToolRecord } from "../lib/types";
import { useComposed } from "../lib/overlay";
import { api } from "../lib/api";
import { isMac, revealLabel } from "../lib/platform";
import { splitCall, toolLabel } from "../lib/catalog";
import { TileByName } from "./ConnectorTile";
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
  browser_fill: Keyboard,
  browser_wait: Globe,
  browser_tabs: Globe,
  browser_dialog: CircleHelp,
  browser_upload: FilePlus2,
  memory_save: Brain,
  skill_save: Brain,
  memory_read: Brain,
  memory_delete: Brain,
  skill_load: BookOpen,
  start_task: SquareTerminal,
  task_output: SquareTerminal,
  task_stop: SquareTerminal,
  server_run: Server,
  ask_agent: Bot,
  ask_user: CircleHelp,
  mac_apps: Search,
  mac_look: Camera,
  mac_press: MousePointerClick,
  mac_click_at: MousePointerClick,
  mac_set_text: Keyboard,
  mac_type: Keyboard,
  mac_key: Keyboard,
  mac_scroll: MoveVertical,
};

function ToolIcon({ name }: { name: string }) {
  const I = ICON[name] ?? Wrench;
  return <I size={15} />;
}

/** Which chat the steps belong to (for picture previews) and how a picture opens full size. */
export const StepContext = createContext<{ chat: string; onImage?: (url: string) => void } | null>(null);

/** The step's state as a badge: a command that ended with its own exit code is a quiet grey "exit N". */
function StepBadge({ t, okText }: { t: ToolRecord; okText?: string }) {
  const exit = exitCodeOf(t);
  if (exit !== null) return <span className="badge badge-exit" title="The command ran and ended with this exit code">exit {exit}</span>;
  if (t.status === "ok") return okText ? <span className="badge badge-ok">{okText}</span> : null;
  return <span className={`badge badge-${t.status}`}>{t.status === "denied" ? "declined" : okText ? "error" : "failed"}</span>;
}

/** Small previews of the pictures a step read or wrote (asked from the app, which checks every path). */
function StepPictures({ t }: { t: ToolRecord }) {
  const ctx = useContext(StepContext);
  const paths = picturePaths(t);
  const key = paths.join("\n");
  const [urls, setUrls] = useState<{ path: string; url: string }[]>([]);
  useEffect(() => {
    if (!ctx?.chat || !key) return;
    let live = true;
    void Promise.all(key.split("\n").map((p) => api.stepPicture(ctx.chat, p).then((url) => ({ path: p, url })).catch(() => null))).then((r) => {
      if (live) setUrls(r.filter((x): x is { path: string; url: string } => !!x));
    });
    return () => {
      live = false;
    };
  }, [ctx?.chat, key]);
  if (!urls.length) return null;
  return (
    <div className="step-pics">
      {urls.map((u) => (
        <button key={u.path} className="step-pic" onClick={() => ctx?.onImage?.(u.url)} aria-label={`Open ${u.path.split(/[\\/]/).pop()}`} title={u.path}>
          <img src={u.url} alt="" />
        </button>
      ))}
    </div>
  );
}

/** Small previews of the page screenshots a step took (kept in the chat), opening full size on click. */
function ShotThumbs({ m }: { m: Message }) {
  const ctx = useContext(StepContext);
  if (!m.images?.length) return null;
  return (
    <div className="step-pics">
      {m.images.map((u, i) => (
        <button key={i} className="step-pic" onClick={() => ctx?.onImage?.(u)} aria-label="Open the screenshot" title="Screenshot the AI took">
          <img src={u} alt="" />
        </button>
      ))}
    </div>
  );
}

export function ToolCard({ m }: { m: Message }) {
  const t = m.tool;
  const [open, setOpen] = useState(false);
  if (!t) return null;
  const hasBody = !!(t.diff || t.output || m.images?.length);
  return (
    <div className={`tool tool-${exitCodeOf(t) !== null ? "exit" : t.status}`}>
      <button className="tool-head" onClick={() => hasBody && setOpen(!open)} aria-expanded={open} disabled={!hasBody}>
        <span className="tool-icon" aria-hidden>
          <ToolIcon name={t.name} />
        </span>
        <span className="tool-summary">{t.summary}</span>
        <StepBadge t={t} okText="done" />
        {hasBody && <span className="chev">{open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}</span>}
      </button>
      <StepPictures t={t} />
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
  browser_fill: ["Filled in", "form"],
  browser_wait: ["Waited", "time"],
  browser_tabs: ["Used tabs", "time"],
  browser_dialog: ["Answered", "dialog"],
  browser_upload: ["Uploaded", "time"],
  ask_user: ["Asked", "time"],
  mac_apps: ["Listed open apps", "time"],
  mac_look: ["Looked at an app", "time"],
  mac_press: ["Clicked in an app", "time"],
  mac_click_at: ["Clicked in an app", "time"],
  mac_set_text: ["Filled a field", "time"],
  mac_type: ["Typed in an app", "time"],
  mac_key: ["Pressed", "key"],
  mac_scroll: ["Scrolled", "time"],
};

/** "List pull requests · GitHub" for a connector's step; null for every other step. */
function callTitle(t: { name: string; summary: string }): string | null {
  const c = t.name.startsWith("mcp__") ? splitCall(t.summary) : null;
  return c && `${toolLabel(c.tool)} · ${c.server}`;
}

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
          {callTitle(t) ? <TileByName name={splitCall(t.summary)!.server} size={18} /> : <ToolIcon name={t.name} />}
        </span>
        <span className={`step-text${raw ? " mono" : ""}`}>{callTitle(t) ?? t.summary}</span>
        <StepBadge t={t} />
        {hasBody && <span className="chev">{open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}</span>}
      </button>
      <StepPictures t={t} />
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
  // A command that ended with its own exit code is not counted as failed (its step shows a grey "exit N").
  const failed = tools.filter((m) => m.tool?.status === "error" && exitCodeOf(m.tool) === null).length;
  const declined = tools.filter((m) => m.tool?.status === "denied").length;
  const withPictures = tools.filter((m) => m.tool && picturePaths(m.tool).length).slice(-3);
  // Page screenshots it took show too (the last two), so the user sees what the AI looked at.
  const withShots = tools.filter((m) => m.images?.length).slice(-2);
  // One step: its own description is the clearest title.
  const title = tools.length === 1 ? (callTitle(tools[0]!.tool!) ?? tools[0]!.tool!.summary) : activityTitle(tools);
  // The services it used, as tiles.
  const services = [...new Set(tools.filter((m) => m.tool && callTitle(m.tool)).map((m) => splitCall(m.tool!.summary)!.server))].slice(0, 4);
  return (
    <div className={`activity${open ? " open" : ""}`}>
      <button className="activity-head" onClick={() => setOpen(!open)} aria-expanded={open}>
        {live ? <span className="spinner" aria-hidden /> : null}
        {services.length > 0 && (
          <span className="tile-stack">
            {services.map((n) => (
              <TileByName key={n} name={n} />
            ))}
          </span>
        )}
        <span className={`activity-title${tools.length === 1 && title.startsWith("$ ") ? " mono" : ""}`}>{title}</span>
        {failed > 0 && <span className="activity-flag err">{failed} failed</span>}
        {declined > 0 && <span className="activity-flag">{declined} declined</span>}
        <span className="chev">{open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}</span>
      </button>
      {/* Folded: the pictures its steps read or wrote still show (the last few), so the user sees what it checked. */}
      {!open && withPictures.map((m) => <StepPictures key={m.id} t={m.tool!} />)}
      {!open && withShots.map((m) => <ShotThumbs key={`shot-${m.id}`} m={m} />)}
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

export const UserMessage = memo(function UserMessage({ m, onImage, editor }: { m: Message; onImage: (u: string) => void; /** Shown in place of the text while the message is being edited. */ editor?: ReactNode }) {
  return (
    <div className="msg msg-user">
      <div className={`bubble${editor ? " editing" : ""}`}>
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
        {editor ?? (m.content && <div className="user-text">{m.content}</div>)}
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

const TITLE: Record<string, string> = { edit: "Allow this change?", command: "Run this command?", browse: "Open this page?", fetch: "Read this page?", outside: "Let PhDeskAI read this? It is outside the project.", extract: "Unpack this zip?", click: "Click this?", type: "Type this text?", fill: "Fill in these fields?", upload: "Upload these files?", script: "Run this JavaScript in the page?", memory: "Save this to memory?", server: "Run this on the server?", server_danger: "Run this on the server? It may change something there.", agent: "Hand this to another AI?", agent_ro: "Hand this to another AI?", agent_edit: "Let another AI change files?", mcp: "Use this connector tool?", mcp_read: "Let PhDeskAI read with this connector?", mcp_danger: "Send, post, pay or delete with this connector? This asks every time.", mail: "Let PhDeskAI read your mail?", mail_draft: "Save this draft? You send it yourself.", mac: "Act in another app?", mac_app: isMac ? "Mac app control:" : "App control:" };
const VERB: Record<string, string> = { edit: "Allow", command: "Run", browse: "Open", fetch: "Read", outside: "Allow for this chat", extract: "Unpack", click: "Click", type: "Type", fill: "Fill in", upload: "Upload", script: "Run", memory: "Save", server: "Run", server_danger: "Run", agent: "Run read-only", agent_ro: "Run read-only", agent_edit: "Run and allow edits", mac: "Allow", mac_app: "Allow in this chat" };

/** What a connector tool is asked to do, field by field. All of it: nothing is cut or left out. */
function CallFields({ command }: { command: string }) {
  const json = command.slice(command.indexOf("\n") + 1);
  let v: unknown;
  try {
    v = JSON.parse(json);
  } catch {
    v = null;
  }
  if (!v || typeof v !== "object" || Array.isArray(v)) return <pre className="cmd soft">{json}</pre>;
  const rows = Object.entries(v);
  if (!rows.length) return null;
  return (
    <dl className="call-fields">
      {rows.map(([k, x]) => (
        <div key={k}>
          <dt>{k}</dt>
          <dd>{typeof x === "string" ? x || "(empty)" : JSON.stringify(x, null, 2)}</dd>
        </div>
      ))}
    </dl>
  );
}

export function ApprovalCard({
  a,
  onAnswer,
}: {
  a: PendingApproval;
  onAnswer: (decision: "allow" | "allow_all" | "allow_site" | "allow_always" | "deny", reason?: string) => void;
}) {
  const [denying, setDenying] = useState(false);
  const [reason, setReason] = useState("");
  const call = a.kind.startsWith("mcp") ? splitCall(a.summary) : null;
  return (
    <div className="approval" role="group" aria-label="Approval needed">
      {call ? (
        <div className="approval-title of-connector">
          <TileByName name={call.server} size={26} />
          <span title={call.tool}>{toolLabel(call.tool)}?</span>
          <span className="muted">
            {call.server}
            {a.kind === "mcp_read" ? " · only looks" : a.kind === "mcp_danger" ? " · sends, pays or deletes: asks every time" : " · changes something"}
          </span>
        </div>
      ) : (
        <div className="approval-title">
          {TITLE[a.kind]} <span className="muted">{a.kind === "mac" ? a.summary.split("\n")[0] : a.summary}</span>
        </div>
      )}
      {a.diff && <DiffView diff={a.diff} />}
      {a.image && (
        <div className="approval-shot">
          <img src={a.image} alt="Where PhDeskAI will click" />
          {a.point && <span className="shot-mark" style={{ left: `${a.point[0] * 100}%`, top: `${a.point[1] * 100}%` }} aria-hidden />}
        </div>
      )}
      {(a.kind as string) === "upload" && <div className="approval-note">These files will be sent to the website.</div>}
      {a.kind === "script" && <div className="approval-note">The script can read and change anything on this page with your sign-ins, password fields included (the other browser tools never touch those). Run it only if you understand it.</div>}
      {a.kind === "mac" && a.summary.includes("\n") && <div className="approval-note mac-risk">{a.summary.split("\n").slice(1).join(" ")}</div>}
      {a.kind === "mac_app" && a.command && <div className="approval-note">{a.command}</div>}
      {a.kind === "mac" && a.command && <div className="muted small">The full text PhDeskAI will type:</div>}
      {call && a.command && <CallFields command={a.command} />}
      {!call && a.command && a.kind !== "mac_app" && <pre className={a.kind === "command" || a.kind === "script" ? "cmd" : "cmd soft"}>{a.command}</pre>}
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
            {VERB[a.kind] ?? "Allow once"}
          </button>
          {(a.kind === "browse" || a.kind === "click") && (
            <button className="btn" onClick={() => onAnswer("allow_site")} title="Clicking and opening links shown on this site will not ask again in this chat. Typing, and addresses PhDeskAI makes up itself, still ask.">
              Allow this site in this chat
            </button>
          )}
          {a.kind === "script" && (
            <button className="btn" onClick={() => onAnswer("allow_site")} title="Scripts on this site will run without asking again in this chat (in this browser). Each one still shows in the chat with its code. Another site asks again.">
              Allow scripts on this site
            </button>
          )}
          {a.kind === "fetch" && (
            <>
              <button className="btn" onClick={() => onAnswer("allow_site")} title="Pages on this site will be read without asking again in this chat.">
                Allow in this chat
              </button>
              <button className="btn" onClick={() => onAnswer("allow_always")} title="Pages on this site will be read without asking, in every chat. Remove it any time in Settings › General › Internet.">
                Allow always
              </button>
            </>
          )}
          {a.kind === "server" && (
            <button className="btn" onClick={() => onAnswer("allow_site")} title="Read-only commands on this server will not ask again in this chat. Commands that change, delete, stop or restart something still ask every time.">
              Allow this server in this chat
            </button>
          )}
          {a.kind === "mail" && (
            <button className="btn" onClick={() => onAnswer("allow_site")} title="PhDeskAI may list, search and read this account's mail in this chat without asking again. Nothing is ever marked read, moved, deleted or sent.">
              Allow this account in this chat
            </button>
          )}
          {a.kind === "mcp_read" && (
            <button className="btn" onClick={() => onAnswer("allow_site")} title="This connector's reading tools (get, list, search…) will not ask again in this chat. Tools that change, send, post, pay or delete still ask.">
              Allow in this chat
            </button>
          )}
          {a.kind === "mcp" && (
            <button className="btn" onClick={() => onAnswer("allow_site")} title="This one tool will not ask again in this chat. The connector's other changing tools still ask.">
              Allow in this chat
            </button>
          )}
          {a.kind === "agent" && (
            <button className="btn" onClick={() => onAnswer("allow_all")} title="Let it change files in this project folder for this run.">
              Allow edits too
            </button>
          )}
          {a.kind === "edit" && (
            <button className="btn" onClick={() => onAnswer("allow_all")} title="Edits in this chat will no longer ask (until you turn it off or restart PhDeskAI). Commands still ask.">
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

function sizeText(n: number): string {
  if (n < 1024) return `${n} bytes`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(n < 10240 ? 1 : 0)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

const FILE_KIND: Record<string, string> = { word: "Word document", excel: "Excel workbook", pdf: "PDF", text: "Text file", code: "File" };

/** A file the model created for the user (make_file): save it, open it, or show it in Finder / Explorer / the file manager. */
export function FileCard({ chat, m, onError }: { chat: string; m: Message; onError: (e: unknown) => void }) {
  const meta = m.tool?.meta as { file?: string; bytes?: number; kind?: string; opens?: boolean } | undefined;
  const [saved, setSaved] = useState(false);
  if (!meta?.file) return null;
  const name = meta.file;
  return (
    <div className="file-card">
      <FileText size={22} className="file-card-icon" />
      <div className="file-card-text">
        <div className="file-card-name" title={name}>{name}</div>
        <div className="muted small">
          {FILE_KIND[meta.kind ?? "code"] ?? "File"} · {sizeText(meta.bytes ?? 0)}{saved ? " · saved" : ""}
        </div>
      </div>
      <div className="file-card-actions">
        <button className="btn" onClick={() => api.madeSave(chat, name).then((ok) => ok && setSaved(true)).catch(onError)}>
          <Download size={14} /> Save as…
        </button>
        {meta.opens && (
          <button className="btn" onClick={() => api.madeOpen(chat, name).catch(onError)}>Open</button>
        )}
        <button className="btn" onClick={() => api.madeReveal(chat, name).catch(onError)}>{revealLabel}</button>
      </div>
    </div>
  );
}

/** "Saved to memory: name · Undo" under the answer that saved it. */
export function MemoryNote({ m, onUndo }: { m: Message; onUndo: () => Promise<void> }) {
  const [state, setState] = useState<"idle" | "busy" | "undone">("idle");
  const meta = m.tool?.meta as { name?: string; updated?: boolean; what?: string } | undefined;
  if (!meta?.name) return null;
  const skill = meta.what === "skill";
  return (
    <div className="memory-note">
      <Brain size={14} />
      <span className="grow">
        {skill
          ? state === "undone"
            ? `Skill change undone: /${meta.name}`
            : `${meta.updated ? "Skill updated" : "Saved skill"}: /${meta.name}`
          : state === "undone"
            ? `Memory change undone: ${meta.name}`
            : `${meta.updated ? "Memory updated" : "Saved to memory"}: ${meta.name}`}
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
