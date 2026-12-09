import { useState } from "react";
import { BarChart3, ChevronDown, ChevronRight, Code2, Folder, FolderPlus, MessageSquare, PanelLeftClose, Pencil, Plus, Settings, SquarePen, Trash2, X } from "lucide-react";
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
  onOpen: (id: string) => void;
  onNewChat: (projectId: string | null) => void;
  onAddProject: () => void;
  onRemoveProject: (p: Project) => void;
  onDeleteChat: (c: ChatMeta) => void;
  onRenameChat: (c: ChatMeta) => void;
  onSettings: () => void;
  onUsage: () => void;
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

function ChatRow({ c, active, running, onOpen, onDelete, onRename }: { c: ChatMeta; active: boolean; running: boolean; onOpen: () => void; onDelete: () => void; onRename: () => void }) {
  return (
    <div className={`chat-row ${active ? "active" : ""}`}>
      <button className="chat-open" onClick={onOpen} title={c.title}>
        {running ? <span className="dot live" aria-label="answering" /> : <span className={`mode-tag ${c.mode}`} title={c.mode === "work" ? "Work mode" : "Chat mode"}>{c.mode === "work" ? <Code2 size={14} /> : <MessageSquare size={14} />}</span>}
        <span className="chat-title">{c.title}</span>
        <span className="muted small">{ago(c.updated)}</span>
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

export function Sidebar(p: Props) {
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({});
  const loose = p.chats.filter((c) => !c.project_id || !p.projects.some((x) => x.id === c.project_id));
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
      </div>
      <div className="side-scroll">
        <div className="side-section">
          <div className="side-label">
            Projects
            <button className="link-btn" onClick={p.onAddProject}>
              <FolderPlus size={14} /> Open folder
            </button>
          </div>
          {p.projects.length === 0 && <p className="muted small pad">Open a project folder so BHAI can read, edit and run code in it.</p>}
          {p.projects.map((proj) => {
            const list = p.chats.filter((c) => c.project_id === proj.id);
            const closed = collapsed[proj.id];
            return (
              <div key={proj.id} className="project">
                <div className="project-row">
                  <button className="project-name" onClick={() => setCollapsed({ ...collapsed, [proj.id]: !closed })} title={proj.path} aria-expanded={!closed}>
                    <span className="chev">{closed ? <ChevronRight size={14} /> : <ChevronDown size={14} />}</span>
                    <Folder size={15} className="ico-folder" />
                    <span className="project-title">{proj.name}</span>
                  </button>
                  <div className="row-actions always">
                    <button className="icon-btn sm" title="New chat in this project" aria-label={`New chat in ${proj.name}`} onClick={() => p.onNewChat(proj.id)}>
                      <Plus size={15} />
                    </button>
                    <button className="icon-btn sm" title="Remove from BHAI (files are not touched)" aria-label={`Remove ${proj.name}`} onClick={() => p.onRemoveProject(proj)}>
                      <X size={15} />
                    </button>
                  </div>
                </div>
                {!closed && (
                  <div className="project-chats">
                    {list.length === 0 && <p className="muted small pad">No chats yet</p>}
                    {list.map((c) => (
                      <ChatRow key={c.id} c={c} active={c.id === p.currentId} running={p.running.has(c.id)} onOpen={() => p.onOpen(c.id)} onDelete={() => p.onDeleteChat(c)} onRename={() => p.onRenameChat(c)} />
                    ))}
                  </div>
                )}
              </div>
            );
          })}
        </div>
        <div className="side-section">
          <div className="side-label">Chats</div>
          {loose.length === 0 && <p className="muted small pad">Plain chats appear here</p>}
          {loose.map((c) => (
            <ChatRow key={c.id} c={c} active={c.id === p.currentId} running={p.running.has(c.id)} onOpen={() => p.onOpen(c.id)} onDelete={() => p.onDeleteChat(c)} onRename={() => p.onRenameChat(c)} />
          ))}
        </div>
      </div>
      <div className="side-foot">
        <button className="btn ghost grow" onClick={p.onSettings}>
          <Settings size={15} /> Settings
        </button>
        <button className="icon-btn sm" aria-label="Usage" title="Usage" onClick={p.onUsage}>
          <BarChart3 size={16} />
        </button>
        <span className={`dot ${p.serverOk === null ? "" : p.serverOk ? "ok" : "bad"}`} title={p.serverOk ? "Model server reachable" : p.serverOk === false ? "Model server not reachable" : "Checking…"} />
      </div>
    </nav>
  );
}
