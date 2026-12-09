import { useCallback, useEffect, useState } from "react";
import { ArrowLeft, Brain, Download, Pencil, Plus, Trash2, Upload, BookOpen } from "lucide-react";
import { api, errText } from "../lib/api";
import type { MemoryItem, MemScope, Project, SkillItem } from "../lib/types";
import { Modal } from "./Dialogs";

type Tab = "memory" | "skills";
type Edit =
  | { what: "memory"; isNew: boolean; name: string; description: string; kind: string; body: string }
  | { what: "skill"; isNew: boolean; name: string; description: string; body: string };

const KINDS: { v: string; label: string }[] = [
  { v: "feedback", label: "How to work (do / don't)" },
  { v: "user", label: "About you" },
  { v: "project", label: "Project fact" },
  { v: "reference", label: "Where things are" },
];

/** Memory & skills: what BHAI remembers (global or per project) and the user's skills. */
export function MemoryDialog({ projects, initialProject, onClose, onError, onToast }: { projects: Project[]; initialProject: string | null; onClose: () => void; onError: (m: string) => void; onToast: (m: string) => void }) {
  const [tab, setTab] = useState<Tab>("memory");
  // "" = global, else a project id.
  const [where, setWhere] = useState<string>(initialProject ?? "");
  const [mems, setMems] = useState<MemoryItem[]>([]);
  const [skills, setSkills] = useState<SkillItem[]>([]);
  const [edit, setEdit] = useState<Edit | null>(null);
  const scope: MemScope = where ? "project" : "global";
  const pid = where || null;

  const load = useCallback(() => {
    api
      .memoryList(scope, pid)
      .then((r) => {
        setMems(r.memories);
        setSkills(r.skills);
      })
      .catch((e) => onError(errText(e)));
  }, [scope, pid, onError]);
  useEffect(load, [load]);

  async function save() {
    if (!edit) return;
    try {
      if (edit.what === "memory") await api.memorySave(scope, pid, edit.name, edit.description, edit.kind, edit.body);
      else await api.skillSave(scope, pid, edit.name, edit.description, edit.body);
      setEdit(null);
      load();
    } catch (e) {
      onError(errText(e));
    }
  }

  async function importSkills() {
    try {
      const added = await api.skillImport(scope, pid);
      if (added.length) onToast(`Imported ${added.length} skill${added.length === 1 ? "" : "s"}: ${added.join(", ")}`);
      load();
    } catch (e) {
      onError(errText(e));
    }
  }

  async function exportSkill(name: string) {
    try {
      const f = await api.skillExport(scope, pid, name);
      if (f) onToast(`Exported to ${f}`);
    } catch (e) {
      onError(errText(e));
    }
  }

  const whereName = where ? projects.find((p) => p.id === where)?.name ?? "project" : "All chats";

  return (
    <Modal title="Memory & skills" onClose={onClose} wide>
      {edit ? (
        <div className="mem-edit">
          <button className="link-btn" onClick={() => setEdit(null)}>
            <ArrowLeft size={14} /> Back
          </button>
          <label className="field">
            <span>Name</span>
            <input className="input" value={edit.name} disabled={!edit.isNew} placeholder="short-name" onChange={(e) => setEdit({ ...edit, name: e.target.value })} />
          </label>
          <label className="field">
            <span>Description (one line{edit.what === "skill" ? ": when to use it" : ""})</span>
            <input className="input" value={edit.description} onChange={(e) => setEdit({ ...edit, description: e.target.value })} />
          </label>
          {edit.what === "memory" && (
            <label className="field">
              <span>Type</span>
              <select className="input" value={edit.kind} onChange={(e) => setEdit({ ...edit, kind: e.target.value })}>
                {KINDS.map((k) => (
                  <option key={k.v} value={k.v}>
                    {k.label}
                  </option>
                ))}
              </select>
            </label>
          )}
          <label className="field">
            <span>{edit.what === "memory" ? "What to remember" : "Instructions"}</span>
            <textarea className="input mem-body" value={edit.body} onChange={(e) => setEdit({ ...edit, body: e.target.value })} rows={edit.what === "skill" ? 14 : 7} />
          </label>
          <div className="modal-actions">
            <button className="btn" onClick={() => setEdit(null)}>
              Cancel
            </button>
            <button className="btn primary" disabled={!edit.name.trim() || !edit.body.trim()} onClick={() => void save()}>
              Save
            </button>
          </div>
        </div>
      ) : (
        <>
          <div className="mem-top">
            <div className="seg" role="tablist">
              <button role="tab" aria-selected={tab === "memory"} className={tab === "memory" ? "on" : ""} onClick={() => setTab("memory")}>
                <Brain size={14} /> Memory
              </button>
              <button role="tab" aria-selected={tab === "skills"} className={tab === "skills" ? "on" : ""} onClick={() => setTab("skills")}>
                <BookOpen size={14} /> Skills
              </button>
            </div>
            <select className="input mem-where" aria-label="Which memory" value={where} onChange={(e) => setWhere(e.target.value)}>
              <option value="">Global (all chats)</option>
              {projects.map((p) => (
                <option key={p.id} value={p.id}>
                  Project: {p.name}
                </option>
              ))}
            </select>
          </div>
          <p className="small muted mem-help">
            {tab === "memory"
              ? `What BHAI remembers for ${whereName === "All chats" ? "every chat" : whereName}: how you work, what to do and not do. BHAI saves these itself when you correct it or say "remember…"; you can edit or delete any of them.`
              : `Reusable instructions for ${whereName === "All chats" ? "every chat" : whereName}. Type /name in a message to use one, or BHAI loads it when the task fits its description. Same SKILL.md format as Claude Code and Codex.`}
          </p>
          <div className="mem-actions">
            {tab === "memory" ? (
              <button className="btn sm" onClick={() => setEdit({ what: "memory", isNew: true, name: "", description: "", kind: "feedback", body: "" })}>
                <Plus size={14} /> New memory
              </button>
            ) : (
              <>
                <button className="btn sm" onClick={() => setEdit({ what: "skill", isNew: true, name: "", description: "", body: "" })}>
                  <Plus size={14} /> New skill
                </button>
                <button className="btn sm" onClick={() => void importSkills()} title="Copy skills from another AI's skills folder (only SKILL.md text is copied)">
                  <Download size={14} /> Import…
                </button>
              </>
            )}
          </div>
          <ul className="mem-list">
            {tab === "memory" && mems.length === 0 && <li className="small muted pad">No memories here yet.</li>}
            {tab === "skills" && skills.length === 0 && <li className="small muted pad">No skills here yet.</li>}
            {tab === "memory" &&
              mems.map((m) => (
                <li key={m.name} className="mem-row">
                  <div className="mem-text">
                    <span className="mem-name">
                      {m.name} <span className="mem-kind">{KINDS.find((k) => k.v === m.kind)?.label ?? m.kind}</span>
                    </span>
                    <span className="small muted mem-desc">{m.description || m.body.split("\n")[0]}</span>
                  </div>
                  <button className="icon-btn sm" aria-label={`Edit ${m.name}`} title="Edit" onClick={() => setEdit({ what: "memory", isNew: false, name: m.name, description: m.description, kind: m.kind, body: m.body })}>
                    <Pencil size={14} />
                  </button>
                  <button className="icon-btn sm" aria-label={`Delete ${m.name}`} title="Delete" onClick={() => void api.memoryDelete(scope, pid, m.name).then(load).catch((e) => onError(errText(e)))}>
                    <Trash2 size={14} />
                  </button>
                </li>
              ))}
            {tab === "skills" &&
              skills.map((k) => (
                <li key={k.name} className="mem-row">
                  <div className="mem-text">
                    <span className="mem-name">/{k.name}</span>
                    <span className="small muted mem-desc">{k.description}</span>
                  </div>
                  <button className="icon-btn sm" aria-label={`Export ${k.name}`} title="Export as a SKILL.md folder" onClick={() => void exportSkill(k.name)}>
                    <Upload size={14} />
                  </button>
                  <button className="icon-btn sm" aria-label={`Edit ${k.name}`} title="Edit" onClick={() => setEdit({ what: "skill", isNew: false, name: k.name, description: k.description, body: k.body })}>
                    <Pencil size={14} />
                  </button>
                  <button className="icon-btn sm" aria-label={`Delete ${k.name}`} title="Delete" onClick={() => void api.skillDelete(scope, pid, k.name).then(load).catch((e) => onError(errText(e)))}>
                    <Trash2 size={14} />
                  </button>
                </li>
              ))}
          </ul>
        </>
      )}
    </Modal>
  );
}
