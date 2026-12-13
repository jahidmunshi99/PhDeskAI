import { useEffect, useRef, useState } from "react";
import { ChevronDown, ChevronRight, Folder, FolderPlus, MessageSquare, Pencil, Plus, Search, X } from "lucide-react";
import { api, errText } from "../lib/api";
import type { ChatMeta, Project, SearchHit } from "../lib/types";
import { Modal } from "./Dialogs";

function when(ms: number) {
  const d = new Date(ms);
  const sameDay = d.toDateString() === new Date().toDateString();
  return sameDay ? d.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" }) : d.toLocaleDateString(undefined, { day: "numeric", month: "short", year: d.getFullYear() === new Date().getFullYear() ? undefined : "numeric" });
}

/** Search all chats (titles and messages). */
export function SearchDialog({ projects, onOpen, onClose }: { projects: Project[]; onOpen: (id: string) => void; onClose: () => void }) {
  const [q, setQ] = useState("");
  const [hits, setHits] = useState<SearchHit[] | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [sel, setSel] = useState(0);
  const seq = useRef(0);
  useEffect(() => {
    const n = ++seq.current;
    if (!q.trim()) {
      setHits(null);
      return;
    }
    const t = window.setTimeout(() => {
      api
        .searchChats(q)
        .then((h) => {
          if (n !== seq.current) return;
          setHits(h);
          setSel(0);
          setErr(null);
        })
        .catch((e) => n === seq.current && setErr(errText(e)));
    }, 180);
    return () => window.clearTimeout(t);
  }, [q]);
  const proj = new Map(projects.map((p) => [p.id, p.name]));
  return (
    <Modal title="Search chats" onClose={onClose} wide>
      <div className="search-box">
        <Search size={16} />
        <input
          className="input"
          autoFocus
          placeholder="Search titles and messages"
          value={q}
          onChange={(e) => setQ(e.target.value)}
          onKeyDown={(e) => {
            if (!hits?.length) return;
            if (e.key === "ArrowDown") {
              e.preventDefault();
              setSel((s) => Math.min(hits.length - 1, s + 1));
            } else if (e.key === "ArrowUp") {
              e.preventDefault();
              setSel((s) => Math.max(0, s - 1));
            } else if (e.key === "Enter") {
              onOpen(hits[sel]!.id);
            }
          }}
        />
      </div>
      <div className="search-results" role="listbox" aria-label="Results">
        {err && <p className="small muted pad">{err}</p>}
        {hits && hits.length === 0 && <p className="small muted pad">Nothing found.</p>}
        {hits?.map((h, i) => (
          <button key={h.id} role="option" aria-selected={i === sel} className={`search-hit ${i === sel ? "sel" : ""}`} onMouseEnter={() => setSel(i)} onClick={() => onOpen(h.id)}>
            <span className="search-hit-top">
              <span className="grow search-title">{h.title}</span>
              <span className="small muted">{when(h.updated)}</span>
            </span>
            {(h.snippet || h.project_id) && (
              <span className="small muted search-snip">
                {h.project_id && <span className="search-proj">{proj.get(h.project_id) ?? "removed project"}</span>}
                {h.snippet}
              </span>
            )}
          </button>
        ))}
      </div>
    </Modal>
  );
}

/** The Projects page: every project folder with its chats. */
export function ProjectsPage({
  projects,
  chats,
  onOpen,
  onNewChat,
  onAdd,
  onRemove,
  onRenamed,
  onError,
}: {
  projects: Project[];
  chats: ChatMeta[];
  onOpen: (id: string) => void;
  onNewChat: (projectId: string) => void;
  onAdd: () => void;
  onRemove: (p: Project) => void;
  onRenamed: () => void;
  onError: (m: string) => void;
}) {
  const [open, setOpen] = useState<string | null>(null);
  const [editing, setEditing] = useState<{ id: string; name: string } | null>(null);
  const [filter, setFilter] = useState("");
  const list = projects
    .map((p) => {
      const mine = chats.filter((c) => c.project_id === p.id).sort((a, b) => b.updated - a.updated);
      return { p, mine, last: mine[0]?.updated ?? p.added };
    })
    .filter((x) => !filter.trim() || x.p.name.toLowerCase().includes(filter.trim().toLowerCase()))
    .sort((a, b) => b.last - a.last);

  async function saveName() {
    if (!editing) return;
    try {
      await api.renameProject(editing.id, editing.name);
      setEditing(null);
      onRenamed();
    } catch (e) {
      onError(errText(e));
    }
  }

  return (
    <div className="projects-page">
      <div className="projects-head">
        <h1>Projects</h1>
        <button className="btn" onClick={onAdd}>
          <FolderPlus size={16} /> Open folder
        </button>
      </div>
      {projects.length > 4 && <input className="input projects-filter" placeholder="Find a project" value={filter} onChange={(e) => setFilter(e.target.value)} />}
      {projects.length === 0 && <p className="muted">Open a project folder so PhDeskAI can read, edit and run code in it. Each project keeps its own chats and memory.</p>}
      <ul className="project-cards">
        {list.map(({ p, mine, last }) => (
          <li key={p.id} className="project-card">
            <div className="project-card-row">
              <button className="project-card-main" aria-expanded={open === p.id} onClick={() => setOpen(open === p.id ? null : p.id)}>
                {open === p.id ? <ChevronDown size={15} /> : <ChevronRight size={15} />}
                <Folder size={17} className="ico-folder" />
                <span className="project-card-text">
                  {editing?.id === p.id ? null : <span className="project-card-name">{p.name}</span>}
                  <span className="small muted project-card-path" title={p.path}>
                    {p.path}
                  </span>
                </span>
              </button>
              {editing?.id === p.id && (
                <input
                  className="input project-rename"
                  autoFocus
                  aria-label="Project name"
                  value={editing.name}
                  onChange={(e) => setEditing({ id: p.id, name: e.target.value })}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") void saveName();
                    if (e.key === "Escape") {
                      e.stopPropagation();
                      setEditing(null);
                    }
                  }}
                  onBlur={() => void saveName()}
                />
              )}
              <span className="small muted project-card-meta">
                {mine.length} chat{mine.length === 1 ? "" : "s"} · {when(last)}
              </span>
              <div className="row-actions always">
                <button className="icon-btn sm" title="New chat in this project" aria-label={`New chat in ${p.name}`} onClick={() => onNewChat(p.id)}>
                  <Plus size={15} />
                </button>
                <button className="icon-btn sm" title="Rename" aria-label={`Rename ${p.name}`} onClick={() => setEditing({ id: p.id, name: p.name })}>
                  <Pencil size={14} />
                </button>
                <button className="icon-btn sm" title="Remove from PhDeskAI (files are not touched)" aria-label={`Remove ${p.name}`} onClick={() => onRemove(p)}>
                  <X size={15} />
                </button>
              </div>
            </div>
            {open === p.id && (
              <div className="project-card-chats">
                {mine.length === 0 && <p className="small muted pad">No chats yet.</p>}
                {mine.map((c) => (
                  <button key={c.id} className="project-chat" onClick={() => onOpen(c.id)}>
                    <MessageSquare size={14} />
                    <span className="grow chat-title">{c.title}</span>
                    <span className="small muted">{when(c.updated)}</span>
                  </button>
                ))}
              </div>
            )}
          </li>
        ))}
      </ul>
    </div>
  );
}
