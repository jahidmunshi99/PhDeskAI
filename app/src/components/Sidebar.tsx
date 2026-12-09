import { useState } from "react";
import { BarChart3, Brain, ChevronDown, Server, ChevronRight, Code2, Folder, PanelLeftClose, Pencil, Plus, Search, Settings, SquarePen, Trash2 } from "lucide-react";
import type { ChatMeta, Project } from "../lib/types";

export function Wordmark() {
  // Two-tone "BH" + "AI" so it reads as B-H-A-I, not one word.
  return (
    <span className="wordmark" aria-label="BH AI">
      <span className="wm-bh">BH</span>
      <span className="wm-ai">AI</span>
    </span>
  );
}

interface Props {
  projects: Project[];
  chats: ChatMeta[];
  currentId: string | null;
  running: Set<string>;
  serverOk: boolean | null;
  /** The Projects page is showing. */
  projectsOpen: boolean;
  onOpen: (id: string) => void;
  onNewChat: (projectId: string | null) => void;
  /** New chat in the current chat's project (or a plain one). */
  onNew: () => void;
  onSearch: () => void;
  onProjects: () => void;
  onAddProject: () => void;
  onDeleteChat: (c: ChatMeta) => void;
  onRenameChat: (c: ChatMeta) => void;
  onSettings: () => void;
  onUsage: () => void;
  onMemory: () => void;
  onServers: () => void;
  /** Wide window only: hides the sidebar (the drawer on narrow windows has its own close). */
  onCollapse?: () => void;
}

function ago(ms: number) {
  const s = (Date.now() - ms) / 1000;
  if (s < 60) return "now";
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86400) return `${Math.floor(s / 3600)}h`;
  return `${Math.floor(s / 86400)}d`;
}

/** Date groups like Claude's: Today, Yesterday, Previous 7 days, Earlier this month, Last month, then months. */
export function dateGroup(ms: number, now = new Date()): { key: string; label: string } {
  const day = (d: Date) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
  const today = day(now);
  const t = day(new Date(ms));
  const DAY = 86_400_000;
  if (t >= today) return { key: "today", label: "Today" };
  if (t >= today - DAY) return { key: "yesterday", label: "Yesterday" };
  if (t >= today - 7 * DAY) return { key: "week", label: "Previous 7 days" };
  const d = new Date(ms);
  if (d.getFullYear() === now.getFullYear() && d.getMonth() === now.getMonth()) return { key: "month", label: "Earlier this month" };
  const last = new Date(now.getFullYear(), now.getMonth() - 1, 1);
  if (d.getFullYear() === last.getFullYear() && d.getMonth() === last.getMonth()) return { key: "lastmonth", label: "Last month" };
  return { key: `${d.getFullYear()}-${d.getMonth()}`, label: d.toLocaleDateString(undefined, { month: "long", year: "numeric" }) };
}

function ChatRow({ c, project, active, running, onOpen, onDelete, onRename }: { c: ChatMeta; project?: string; active: boolean; running: boolean; onOpen: () => void; onDelete: () => void; onRename: () => void }) {
  return (
    <div className={`chat-row ${active ? "active" : ""}`}>
      <button className="chat-open" onClick={onOpen} title={project ? `${c.title} · ${project}` : c.title}>
        {running && <span className="dot live" aria-label="answering" />}
        <span className="chat-title">{c.title}</span>
        <span className="muted small chat-ago">{ago(c.updated)}</span>
      </button>
      <div className="row-actions">
        <button className="icon-btn sm" aria-label="Rename chat" title="Rename" onClick={onRename}>
          <Pencil size={14} />
        </button>
        <button className="icon-btn sm" aria-label="Delete chat" title="Delete" onClick={onDelete}>
          <Trash2 size={14} />
        </button>
      </div>
    </div>
  );
}

const OPEN_BY_DEFAULT = new Set(["today", "yesterday"]);

export function Sidebar(p: Props) {
  // Which date groups are folded (remembered); Today and Yesterday start open, older ones folded.
  const [fold, setFold] = useState<Record<string, boolean>>(() => {
    try {
      return JSON.parse(localStorage.getItem("bhai.groups") ?? "{}") as Record<string, boolean>;
    } catch {
      return {};
    }
  });
  const isOpen = (k: string) => fold[k] ?? OPEN_BY_DEFAULT.has(k);
  const toggle = (k: string) => {
    const next = { ...fold, [k]: !isOpen(k) };
    setFold(next);
    localStorage.setItem("bhai.groups", JSON.stringify(next));
  };
  const projName = new Map(p.projects.map((x) => [x.id, x.name]));
  const groups: { key: string; label: string; chats: ChatMeta[] }[] = [];
  for (const c of [...p.chats].sort((a, b) => b.updated - a.updated)) {
    const g = dateGroup(c.updated);
    const last = groups[groups.length - 1];
    if (last && last.key === g.key) last.chats.push(c);
    else groups.push({ ...g, chats: [c] });
  }
  return (
    <nav className="sidebar" aria-label="Projects and chats">
      <div className="side-head">
        <div className="side-head-actions">
          <button className="btn sm" onClick={() => p.onNewChat(null)} title="New chat without a project">
            <SquarePen size={15} /> Chat
          </button>
          <button className="btn sm" onClick={p.onAddProject} title="Pick a project folder and start coding in it">
            <Code2 size={15} /> Code
          </button>
          {p.onCollapse && (
            <button className="icon-btn" aria-label="Hide sidebar" title="Hide sidebar" aria-expanded={true} onClick={p.onCollapse}>
              <PanelLeftClose size={18} />
            </button>
          )}
        </div>
        <div className="side-nav">
          <button className="side-nav-row" onClick={p.onNew} title="New chat (⌘N)">
            <Plus size={16} /> New chat
          </button>
          <button className="side-nav-row" onClick={p.onSearch} title="Search chats (⌘K)">
            <Search size={16} /> Search
          </button>
          <button className={`side-nav-row ${p.projectsOpen ? "active" : ""}`} onClick={p.onProjects} aria-pressed={p.projectsOpen}>
            <Folder size={16} /> Projects
          </button>
        </div>
      </div>
      <div className="side-scroll">
        {groups.length === 0 && <p className="muted small pad">Your chats appear here.</p>}
        {groups.map((g) => (
          <div key={g.key} className="side-section">
            <button className="side-group" aria-expanded={isOpen(g.key)} onClick={() => toggle(g.key)}>
              {g.label}
              {isOpen(g.key) ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
              {!isOpen(g.key) && <span className="side-group-n">{g.chats.length}</span>}
            </button>
            {isOpen(g.key) &&
              g.chats.map((c) => (
                <ChatRow
                  key={c.id}
                  c={c}
                  project={c.project_id ? projName.get(c.project_id) ?? "removed project" : undefined}
                  active={c.id === p.currentId}
                  running={p.running.has(c.id)}
                  onOpen={() => p.onOpen(c.id)}
                  onDelete={() => p.onDeleteChat(c)}
                  onRename={() => p.onRenameChat(c)}
                />
              ))}
          </div>
        ))}
      </div>
      <div className="side-foot">
        <button className="btn ghost grow" onClick={p.onSettings}>
          <Settings size={15} /> Settings
        </button>
        <button className="icon-btn sm" aria-label="Servers" title="Servers (SSH)" onClick={p.onServers}>
          <Server size={16} />
        </button>
        <button className="icon-btn sm" aria-label="Memory and skills" title="Memory & skills" onClick={p.onMemory}>
          <Brain size={16} />
        </button>
        <button className="icon-btn sm" aria-label="Usage" title="Usage" onClick={p.onUsage}>
          <BarChart3 size={16} />
        </button>
        <span className={`dot ${p.serverOk === null ? "" : p.serverOk ? "ok" : "bad"}`} title={p.serverOk ? "Model server reachable" : p.serverOk === false ? "Model server not reachable" : "Checking…"} />
      </div>
    </nav>
  );
}
