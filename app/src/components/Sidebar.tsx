import { useCallback, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { Archive, ArchiveRestore, BarChart3, Brain, ChevronDown, ChevronRight, Blocks, CodeXml, Download, Folder, FolderInput, GitFork, MessageCircle, MoreHorizontal, PanelLeftClose, PanelRight, Pencil, Pin, PinOff, Plus, Search, Server, Settings, Trash2 } from "lucide-react";
import type { ChatMeta, Project } from "../lib/types";
import { keys } from "../lib/platform";

/** What the main area shows. */
export type View = "chat" | "projects" | "connectors";
/** Plain chats, or chats that work in a project folder. */
export type Area = "chat" | "code";

interface Props {
  projects: Project[];
  chats: ChatMeta[];
  currentId: string | null;
  running: Set<string>;
  serverOk: boolean | null;
  view: View;
  area: Area;
  onArea: (a: Area) => void;
  onOpen: (id: string) => void;
  /** "New chat": the start screen, with the message box. */
  onNew: () => void;
  onSearch: () => void;
  onProjects: () => void;
  onConnectors: () => void;
  /** The ⋯ menu of each chat. */
  chatActions: ChatActions;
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

/** What the ⋯ menu can do with a chat (App does the work). */
export interface ChatActions {
  onPin: (c: ChatMeta) => void;
  onRename: (c: ChatMeta) => void;
  onFork: (c: ChatMeta) => void;
  onSide: (c: ChatMeta) => void;
  onMove: (c: ChatMeta) => void;
  onExport: (c: ChatMeta) => void;
  onArchive: (c: ChatMeta) => void;
  onDelete: (c: ChatMeta) => void;
}

function ChatRow({ c, project, active, running, menuOpen, onOpen, onMenu }: { c: ChatMeta; project?: string; active: boolean; running: boolean; menuOpen: boolean; onOpen: () => void; onMenu: (x: number, y: number) => void }) {
  return (
    <div
      className={`chat-row ${active ? "active" : ""}`}
      onContextMenu={(e) => {
        e.preventDefault();
        onMenu(e.clientX, e.clientY);
      }}
    >
      <button className="chat-open" onClick={onOpen} title={[c.title, project, ago(c.updated)].filter(Boolean).join(" · ")}>
        {running && <span className="dot live" aria-label="answering" />}
        {c.pinned && <Pin size={12} className="chat-pin" aria-label="pinned" />}
        <span className="chat-title">{c.title}</span>
      </button>
      <div className={`row-actions ${menuOpen ? "always" : ""}`}>
        <button
          className="icon-btn sm"
          aria-label={`More for ${c.title}`}
          aria-haspopup="menu"
          aria-expanded={menuOpen}
          title="More"
          onClick={(e) => {
            const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
            onMenu(r.right, r.bottom + 4);
          }}
        >
          <MoreHorizontal size={15} />
        </button>
      </div>
    </div>
  );
}

/** The ⋯ / right-click menu of one chat: floats above everything at the click, kept inside the window. */
function ChatMenu({ c, x, y, actions, onClose }: { c: ChatMeta; x: number; y: number; actions: ChatActions; onClose: () => void }) {
  const box = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState({ left: x, top: y });
  useLayoutEffect(() => {
    const el = box.current;
    if (!el) return;
    const w = el.offsetWidth;
    const h = el.offsetHeight;
    // Opens to the left of a ⋯ button (its right edge), and upwards when there is no room below.
    const left = Math.max(8, Math.min(x - w, window.innerWidth - w - 8));
    const top = y + h > window.innerHeight - 8 ? Math.max(8, y - h - 8) : y;
    setPos({ left: x - w < 8 ? Math.min(x, window.innerWidth - w - 8) : left, top });
    el.querySelector<HTMLButtonElement>("button")?.focus();
  }, [x, y]);
  useEffect(() => {
    const away = (e: MouseEvent) => {
      if (box.current && !box.current.contains(e.target as Node)) onClose();
    };
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        onClose();
      }
    };
    document.addEventListener("mousedown", away);
    window.addEventListener("keydown", key, true);
    window.addEventListener("resize", onClose);
    return () => {
      document.removeEventListener("mousedown", away);
      window.removeEventListener("keydown", key, true);
      window.removeEventListener("resize", onClose);
    };
  }, [onClose]);
  const item = (key: string, icon: ReactNode, label: string, run: (c: ChatMeta) => void, danger = false) => (
    <button
      key={key}
      role="menuitem"
      className={`pop-item ${danger ? "danger" : ""}`}
      onClick={() => {
        onClose();
        run(c);
      }}
    >
      <span className="pop-icon">{icon}</span>
      <span className="pop-text">
        <span className="pop-label">{label}</span>
      </span>
    </button>
  );
  return (
    <div ref={box} className="pop-menu chat-menu" role="menu" aria-label={`${c.title}: actions`} style={{ left: pos.left, top: pos.top }}>
      {!c.archived && item("pin", c.pinned ? <PinOff size={15} /> : <Pin size={15} />, c.pinned ? "Unpin" : "Pin", actions.onPin)}
      {item("rename", <Pencil size={15} />, "Rename", actions.onRename)}
      {item("fork", <GitFork size={15} />, "Fork", actions.onFork)}
      {item("side", <PanelRight size={15} />, "Open as side chat", actions.onSide)}
      {item("move", <FolderInput size={15} />, "Move to project…", actions.onMove)}
      {item("export", <Download size={15} />, "Export (Markdown)…", actions.onExport)}
      {item("archive", c.archived ? <ArchiveRestore size={15} /> : <Archive size={15} />, c.archived ? "Unarchive" : "Archive", actions.onArchive)}
      <div className="pop-sep" role="separator" />
      {item("delete", <Trash2 size={15} />, "Delete", actions.onDelete, true)}
    </div>
  );
}

const OPEN_BY_DEFAULT = new Set(["pinned", "today", "yesterday"]);

export function Sidebar(p: Props) {
  // Which date groups are folded (remembered); Today and Yesterday start open, older ones folded.
  const [fold, setFold] = useState<Record<string, boolean>>(() => {
    try {
      return JSON.parse(localStorage.getItem("phdeskai.groups") ?? "{}") as Record<string, boolean>;
    } catch {
      return {};
    }
  });
  const isOpen = (k: string) => fold[k] ?? (k.startsWith("p:") || OPEN_BY_DEFAULT.has(k));
  const toggle = (k: string) => {
    const next = { ...fold, [k]: !isOpen(k) };
    setFold(next);
    localStorage.setItem("phdeskai.groups", JSON.stringify(next));
  };
  const projName = new Map(p.projects.map((x) => [x.id, x.name]));
  const [menu, setMenu] = useState<{ id: string; x: number; y: number } | null>(null);
  const closeMenu = useCallback(() => setMenu(null), []);
  const code = p.area === "code";
  const sorted = p.chats.filter((c) => !!c.project_id === code).sort((a, b) => b.updated - a.updated);
  const groups: { key: string; label: string; chats: ChatMeta[] }[] = [];
  const pinned = sorted.filter((c) => c.pinned && !c.archived);
  if (pinned.length) groups.push({ key: "pinned", label: "Pinned", chats: pinned });
  for (const c of sorted.filter((c) => !c.pinned && !c.archived)) {
    // Code: by project, the one used last first. Chat: by date.
    const g = code ? projName.has(c.project_id!) ? { key: `p:${c.project_id}`, label: projName.get(c.project_id!)! } : { key: "p:", label: "Removed projects" } : dateGroup(c.updated);
    const last = code ? groups.find((x) => x.key === g.key) : groups[groups.length - 1];
    if (last && last.key === g.key) last.chats.push(c);
    else groups.push({ ...g, chats: [c] });
  }
  const archived = sorted.filter((c) => c.archived);
  if (archived.length) groups.push({ key: "archived", label: "Archived", chats: archived });
  const menuChat = menu ? p.chats.find((c) => c.id === menu.id) : undefined;
  return (
    <nav className="sidebar" aria-label="Projects and chats">
      <div className="side-head">
        <strong className="side-name">PhDeskAI</strong>
        {p.onCollapse && (
          <button className="icon-btn" aria-label="Hide sidebar" title="Hide sidebar" aria-expanded={true} onClick={p.onCollapse}>
            <PanelLeftClose size={18} />
          </button>
        )}
      </div>
      <div className="area-tabs" role="group" aria-label="Chat or Code">
        <button aria-pressed={!code} onClick={() => p.onArea("chat")}>
          <MessageCircle size={16} /> Chat
        </button>
        <button aria-pressed={code} onClick={() => p.onArea("code")}>
          <CodeXml size={16} /> Code
        </button>
      </div>
      <div className="side-nav">
        <button className={`side-nav-row ${p.view === "chat" && !p.currentId ? "active" : ""}`} onClick={p.onNew} title={`${code ? "New code chat" : "New chat"} (${keys("⌘N")})`}>
          <Plus size={16} /> {code ? "New code chat" : "New chat"}
        </button>
        <button className="side-nav-row" onClick={p.onSearch} title={`Search chats (${keys("⌘K")})`}>
          <Search size={16} /> Search
        </button>
        <button className={`side-nav-row ${p.view === "projects" ? "active" : ""}`} onClick={p.onProjects}>
          <Folder size={16} /> Projects
        </button>
        <button className={`side-nav-row ${p.view === "connectors" ? "active" : ""}`} onClick={p.onConnectors}>
          <Blocks size={16} /> Connectors
        </button>
      </div>
      <div className="side-scroll">
        {groups.length === 0 && <p className="muted small pad">{code ? "Chats in your projects appear here." : "Your chats appear here."}</p>}
        {groups.map((g) => (
          <div key={g.key} className="side-section">
            <button className="side-group" aria-expanded={isOpen(g.key)} onClick={() => toggle(g.key)}>
              {g.key.startsWith("p:") && <Folder size={14} />}
              <span className="side-group-name">{g.label}</span>
              {isOpen(g.key) ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
              {!isOpen(g.key) && <span className="side-group-n">{g.chats.length}</span>}
            </button>
            {isOpen(g.key) &&
              g.chats.map((c) => (
                <ChatRow
                  key={c.id}
                  c={c}
                  project={c.project_id ? projName.get(c.project_id) ?? "removed project" : undefined}
                  active={p.view === "chat" && c.id === p.currentId}
                  running={p.running.has(c.id)}
                  menuOpen={menu?.id === c.id}
                  onOpen={() => p.onOpen(c.id)}
                  onMenu={(x, y) => setMenu({ id: c.id, x, y })}
                />
              ))}
          </div>
        ))}
      </div>
      {menu && menuChat && <ChatMenu c={menuChat} x={menu.x} y={menu.y} actions={p.chatActions} onClose={closeMenu} />}
      <div className="side-foot">
        <button className="side-nav-row grow" onClick={p.onSettings}>
          <Settings size={16} /> Settings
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
