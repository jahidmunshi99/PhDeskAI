import { useCallback, useEffect, useState } from "react";
import { ArrowLeft, Brain, Download, Pencil, Plus, Trash2, Upload, BookOpen } from "lucide-react";
import { api, errText } from "../lib/api";
import type { FoundMemory, FoundSkill, MemoryItem, MemScope, Project, SkillItem } from "../lib/types";
import { Confirm, Modal } from "./Dialogs";

/** "3 days ago" / "5 months ago" for an import's last-changed date. */
function age(ms: number): string {
  if (!ms) return "";
  const d = Math.floor((Date.now() - ms) / 86_400_000);
  if (d < 1) return "today";
  if (d < 30) return `${d} day${d === 1 ? "" : "s"} ago`;
  const m = Math.floor(d / 30);
  return m < 12 ? `${m} month${m === 1 ? "" : "s"} ago` : `${Math.floor(m / 12)} year${m >= 24 ? "s" : ""} ago`;
}

type Tab = "memory" | "skills";
type Picker = { what: "skills"; token: string; items: FoundSkill[]; on: Set<number> } | { what: "memory"; token: string; items: FoundMemory[]; on: Set<number> };
type Edit =
  | { what: "memory"; isNew: boolean; name: string; description: string; kind: string; body: string }
  | { what: "skill"; isNew: boolean; name: string; description: string; body: string };

const KINDS: { v: string; label: string }[] = [
  { v: "feedback", label: "How to work (do / don't)" },
  { v: "user", label: "About you" },
  { v: "project", label: "Project fact" },
  { v: "reference", label: "Where things are" },
];

/** Memory & skills: what PhDeskAI remembers (global or per project) and the user's skills. */
export function MemoryDialog({ projects, initialProject, initialTab, onClose, onError, onToast }: { projects: Project[]; initialProject: string | null; initialTab?: "memory" | "skills"; onClose: () => void; onError: (m: string) => void; onToast: (m: string) => void }) {
  const [tab, setTab] = useState<Tab>(initialTab ?? "memory");
  // "" = global, else a project id.
  const [where, setWhere] = useState<string>(initialProject ?? "");
  const [mems, setMems] = useState<MemoryItem[]>([]);
  const [skills, setSkills] = useState<SkillItem[]>([]);
  const [edit, setEdit] = useState<Edit | null>(null);
  const [picker, setPicker] = useState<Picker | null>(null);
  const [busy, setBusy] = useState(false);
  const [askDeleteAll, setAskDeleteAll] = useState(false);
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

  async function setOn(what: "memory" | "skill", name: string, on: boolean) {
    // Shown at once; the list is re-read from disk afterwards.
    if (what === "memory") setMems((l) => l.map((m) => (m.name === name ? { ...m, off: !on } : m)));
    else setSkills((l) => l.map((k) => (k.name === name ? { ...k, off: !on } : k)));
    try {
      await api.memorySetOff(scope, pid, what, name, !on);
    } catch (e) {
      onError(errText(e));
    }
    load();
  }

  /** Tick or untick every memory (or skill) in this list. */
  async function setAll(on: boolean) {
    const what = tab === "memory" ? "memory" : "skill";
    try {
      await api.memorySetAllOff(scope, pid, what, !on);
    } catch (e) {
      onError(errText(e));
    }
    load();
  }

  async function deleteAll() {
    const names = (tab === "memory" ? mems : skills).map((x) => x.name);
    let done = 0;
    for (const n of names) {
      try {
        if (tab === "memory") await api.memoryDelete(scope, pid, n);
        else await api.skillDelete(scope, pid, n);
        done++;
      } catch (e) {
        onError(errText(e));
        break;
      }
    }
    onToast(`Deleted ${done} ${tab === "memory" ? (done === 1 ? "memory" : "memories") : done === 1 ? "skill" : "skills"}`);
    load();
  }

  async function importSkills() {
    try {
      const r = await api.skillImportScan(scope, pid);
      if (r) setPicker({ what: "skills", token: r.token, items: r.items, on: new Set(r.items.filter((f) => !f.claude_only).map((f) => f.id)) });
    } catch (e) {
      onError(errText(e));
    }
  }

  async function importMemory() {
    try {
      const r = await api.memoryImportScan(scope, pid);
      const found = r.items;
      if (!found.length) {
        onError("No Claude Code or Codex memory found (~/.claude/memory, ~/.claude/CLAUDE.md, ~/.codex/AGENTS.md" + (pid ? ", or this project's Claude memory)." : ")."));
        return;
      }
      setPicker({ what: "memory", token: r.token, items: found, on: new Set(found.filter((f) => f.ticked).map((f) => f.id)) });
    } catch (e) {
      onError(errText(e));
    }
  }

  async function pickDone() {
    if (!picker) return;
    setBusy(true);
    try {
      const added = await api.importPick(picker.token, scope, pid, [...picker.on]);
      const what = picker.what === "skills" ? "skill" : "memor";
      const plural = picker.what === "skills" ? "s" : "ies";
      const one = picker.what === "skills" ? "" : "y";
      onToast(added.length ? `Imported ${added.length} ${what}${added.length === 1 ? one : plural}` : "Nothing new to import (already here).");
      setPicker(null);
      load();
    } catch (e) {
      onError(errText(e));
    } finally {
      setBusy(false);
    }
  }

  function toggle(id: number) {
    if (!picker) return;
    const on = new Set(picker.on);
    if (on.has(id)) on.delete(id);
    else on.add(id);
    setPicker({ ...picker, on } as Picker);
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
      {picker ? (
        <div className="mem-edit">
          <button className="link-btn" onClick={() => setPicker(null)}>
            <ArrowLeft size={14} /> Back
          </button>
          <p className="small muted mem-help">
            {picker.what === "skills"
              ? `Tick the skills to copy into ${whereName === "All chats" ? "global skills" : whereName}. Only their SKILL.md text is copied. Unticked: skills that drive Claude's own tools (they won't work in PhDeskAI).`
              : `Tick what to copy into ${whereName === "All chats" ? "global memory" : `${whereName}'s memory`}. Long sections are saved in parts. Memory goes to whichever AI answers in PhDeskAI, so leave out anything private (server addresses, keys).`}
          </p>
          <div className="mem-actions">
            <button className="btn sm" onClick={() => setPicker({ ...picker, on: new Set(picker.items.map((i) => i.id)) } as Picker)}>
              Select all
            </button>
            <button className="btn sm" onClick={() => setPicker({ ...picker, on: new Set<number>() } as Picker)}>
              Select none
            </button>
          </div>
          <ul className="mem-list">
            {picker.items.map((it, i) => {
              const src = "source" in it ? it.source : "";
              const prev = i > 0 && "source" in picker.items[i - 1] ? (picker.items[i - 1] as FoundMemory).source : "";
              return (
                <li key={it.id} className="mem-pick-li">
                  {src && src !== prev && <div className="mem-pick-src small">{src}</div>}
                  <label className="mem-row mem-pick">
                    <input type="checkbox" checked={picker.on.has(it.id)} onChange={() => toggle(it.id)} />
                    <span className="mem-text">
                      <span className="mem-name">
                        {it.name}
                        {"claude_only" in it && it.claude_only && <span className="mem-kind">Claude only</span>}
                        {"part_count" in it && it.part_count > 1 && <span className="mem-kind">{it.part_count} parts</span>}
                        {"chars" in it && <span className="mem-kind">{it.chars.toLocaleString()} chars</span>}
                        {"private" in it && it.private && (
                          <span className="mem-kind mem-old" title="Looks like it holds a server address, an ssh login or a key. Memory reaches every AI that answers in PhDeskAI.">
                            private?
                          </span>
                        )}
                        {"updated" in it && it.updated > 0 && (
                          <span className={`mem-kind ${Date.now() - it.updated > 30 * 86_400_000 ? "mem-old" : ""}`} title={new Date(it.updated).toLocaleString()}>
                            changed {age(it.updated)}
                          </span>
                        )}
                      </span>
                      <span className="small muted mem-desc">{it.description || ("place" in it ? it.place : "")}</span>
                    </span>
                  </label>
                </li>
              );
            })}
          </ul>
          <div className="modal-actions">
            <button className="btn" onClick={() => setPicker(null)}>
              Cancel
            </button>
            <button className="btn primary" disabled={busy || picker.on.size === 0} onClick={() => void pickDone()}>
              Import {picker.on.size}
            </button>
          </div>
        </div>
      ) : edit ? (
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
              ? `What PhDeskAI remembers for ${whereName === "All chats" ? "every chat" : whereName}: how you work, what to do and not do. PhDeskAI saves these itself when you correct it or say "remember…"; you can edit or delete any of them.`
              : `Reusable instructions for ${whereName === "All chats" ? "every chat" : whereName}. Type /name in a message to use one, or PhDeskAI loads it when the task fits its description. Same SKILL.md format as Claude Code and Codex.`}
          </p>
          <div className="mem-actions">
            {tab === "memory" ? (
              <>
                <button className="btn sm" onClick={() => setEdit({ what: "memory", isNew: true, name: "", description: "", kind: "feedback", body: "" })}>
                  <Plus size={14} /> New memory
                </button>
                <button className="btn sm" onClick={() => void importMemory()} title="Copy memory from Claude Code and Codex (you tick what)">
                  <Download size={14} /> Import from Claude / Codex…
                </button>
              </>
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
          {(tab === "memory" ? mems : skills).length > 0 && (
            <div className="mem-count-row">
              <p className="small muted mem-count">
                {(tab === "memory" ? mems : skills).filter((x) => !x.off).length} of {(tab === "memory" ? mems : skills).length} in use · untick one to keep it without PhDeskAI using it
              </p>
              <span className="mem-bulk">
                {(tab === "memory" ? mems : skills).some((x) => !x.off) ? (
                  <button className="btn sm" onClick={() => void setAll(false)}>
                    Untick all
                  </button>
                ) : (
                  <button className="btn sm" onClick={() => void setAll(true)}>
                    Tick all
                  </button>
                )}
                <button className="btn sm danger-text" onClick={() => setAskDeleteAll(true)}>
                  <Trash2 size={13} /> Delete all
                </button>
              </span>
            </div>
          )}
          {askDeleteAll && (
            <Confirm
              title={tab === "memory" ? "Delete all memories here?" : "Delete all skills here?"}
              text={`This deletes all ${(tab === "memory" ? mems : skills).length} ${tab === "memory" ? "memories" : "skills"} in ${whereName === "All chats" ? "global memory" : whereName}. It cannot be undone. To only stop using them, Untick all instead.`}
              action="Delete all"
              danger
              onYes={() => void deleteAll()}
              onClose={() => setAskDeleteAll(false)}
            />
          )}
          <ul className="mem-list">
            {tab === "memory" && mems.length === 0 && <li className="small muted pad">No memories here yet.</li>}
            {tab === "skills" && skills.length === 0 && <li className="small muted pad">No skills here yet.</li>}
            {tab === "memory" &&
              mems.map((m) => (
                <li key={m.name} className={`mem-row ${m.off ? "off" : ""}`}>
                  <label className="mem-on-box"><input type="checkbox" className="mem-on" checked={!m.off} aria-label={`Use ${m.name}`} title={m.off ? "Not used: tick to use it again" : "In use: untick to keep it without using it"} onChange={(e) => void setOn("memory", m.name, e.target.checked)} /></label>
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
                <li key={k.name} className={`mem-row ${k.off ? "off" : ""}`}>
                  <label className="mem-on-box"><input type="checkbox" className="mem-on" checked={!k.off} aria-label={`Use /${k.name}`} title={k.off ? "Not used: tick to use it again" : "In use: untick to keep it without using it"} onChange={(e) => void setOn("skill", k.name, e.target.checked)} /></label>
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
