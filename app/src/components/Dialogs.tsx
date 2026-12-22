import { useEffect, useState, type ReactNode } from "react";
import { X } from "lucide-react";

export function gb(n: number) {
  return `${(n / 1e9).toFixed(1)} GB`;
}

export function engineText(st: EngineStatus | null) {
  if (!st) return "Checking…";
  switch (st.state) {
    case "stopped":
      return "Not loaded: no memory in use. It loads when you send a message.";
    case "loading":
      return `Loading ${st.model}…`;
    case "ready":
      return `Loaded: ${st.model} · ${Math.round(st.ctx / 1024)}K context`;
    case "failed":
      return `Failed to load: ${st.error}`;
  }
}
import type { ChatMeta, EngineStatus, Project } from "../lib/types";

// window.confirm in a Tauri webview returns TRUE without showing anything — never use it.

export function Modal({ title, children, onClose, wide }: { title: string; children: ReactNode; onClose: () => void; wide?: boolean }) {
  useEffect(() => {
    const k = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", k);
    return () => window.removeEventListener("keydown", k);
  }, [onClose]);
  return (
    <div className="modal-backdrop" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className={`modal ${wide ? "wide" : ""}`} role="dialog" aria-modal="true" aria-label={title}>
        <div className="modal-head">
          <h2>{title}</h2>
          <button className="icon-btn" aria-label="Close" onClick={onClose}>
            <X size={17} />
          </button>
        </div>
        <div className="modal-body">{children}</div>
      </div>
    </div>
  );
}

export function Confirm({ title, text, action, danger, onYes, onClose }: { title: string; text: string; action: string; danger?: boolean; onYes: () => void; onClose: () => void }) {
  return (
    <Modal title={title} onClose={onClose}>
      <p className="confirm-text">{text}</p>
      <div className="modal-actions">
        <button className="btn" onClick={onClose}>
          Cancel
        </button>
        <button
          className={`btn ${danger ? "danger" : "primary"}`}
          autoFocus
          onClick={() => {
            onYes();
            onClose();
          }}
        >
          {action}
        </button>
      </div>
    </Modal>
  );
}

export function Rename({ initial, onSave, onClose }: { initial: string; onSave: (t: string) => void; onClose: () => void }) {
  const [t, setT] = useState(initial);
  return (
    <Modal title="Rename chat" onClose={onClose}>
      <input
        className="input"
        autoFocus
        value={t}
        maxLength={120}
        onChange={(e) => setT(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter" && t.trim()) {
            onSave(t.trim());
            onClose();
          }
        }}
      />
      <div className="modal-actions">
        <button className="btn" onClick={onClose}>
          Cancel
        </button>
        <button
          className="btn primary"
          disabled={!t.trim()}
          onClick={() => {
            onSave(t.trim());
            onClose();
          }}
        >
          Save
        </button>
      </div>
    </Modal>
  );
}

/** ⋯ menu › Move to project: pick the folder the chat works in (or none: a plain chat). */
export function MoveChat({ chat, projects, onMove, onClose }: { chat: ChatMeta; projects: Project[]; onMove: (projectId: string | null) => void; onClose: () => void }) {
  const [pick, setPick] = useState<string | null>(chat.project_id);
  const changed = pick !== chat.project_id;
  return (
    <Modal title="Move to project" onClose={onClose}>
      <p className="muted small">
        “{chat.title}” will work in the folder you pick. Claude Code, Codex or Gemini start a new session there; without a project it becomes a plain chat (no files, no tools).
      </p>
      <div className="move-list" role="radiogroup" aria-label="Project">
        {[{ id: null as string | null, name: "No project (plain chat)", path: "" }, ...projects].map((p) => (
          <button key={p.id ?? "none"} type="button" role="radio" aria-checked={pick === p.id} className={`move-item ${pick === p.id ? "on" : ""}`} onClick={() => setPick(p.id)}>
            <span className="move-name">{p.name}</span>
            {p.path && <span className="muted small move-path">{p.path}</span>}
            {chat.project_id === p.id && <span className="muted small">now</span>}
          </button>
        ))}
      </div>
      <div className="modal-actions">
        <button className="btn" onClick={onClose}>
          Cancel
        </button>
        <button
          className="btn primary"
          disabled={!changed}
          onClick={() => {
            onMove(pick);
            onClose();
          }}
        >
          Move
        </button>
      </div>
    </Modal>
  );
}
