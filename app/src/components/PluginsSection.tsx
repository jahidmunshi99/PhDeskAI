import { useEffect, useState } from "react";
import { api } from "../lib/api";
import type { PluginFound, PluginInstalled } from "../lib/types";

const KIND: Record<string, string> = { skill: "skill", command: "command → /name", connector: "connector (added switched off)" };

/** Settings › Plugins: packages of skills, slash commands and connectors (Claude Code's plugin layout). Found ones
 *  list every part UNTICKED; nothing in a plugin runs on install (hooks and agents are never imported). Skills go
 *  to the global skills; a plugin is removed with everything it added. */
export function PluginsSection({ onError, onChanged }: { onError: (e: string) => void; onChanged?: () => void }) {
  const [installed, setInstalled] = useState<PluginInstalled[]>([]);
  const [scan, setScan] = useState<{ token: string; found: PluginFound[] } | null>(null);
  const [picked, setPicked] = useState<Record<number, Set<number>>>({});
  const [busy, setBusy] = useState(false);
  const [confirmDel, setConfirmDel] = useState<string | null>(null);
  const [note, setNote] = useState("");

  const load = () => api.pluginsList().then(setInstalled, (e) => onError(String(e)));
  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const doScan = async (from: "claude" | "folder" | "zip") => {
    setBusy(true);
    setNote("");
    try {
      const r = await api.pluginsScan(from);
      if (r) {
        setScan(r);
        setPicked({});
      }
    } catch (e) {
      onError(String(e));
    }
    setBusy(false);
  };

  const toggle = (p: number, id: number, on: boolean) =>
    setPicked((all) => {
      const s = new Set(all[p] ?? []);
      if (on) s.add(id);
      else s.delete(id);
      return { ...all, [p]: s };
    });

  const install = async () => {
    if (!scan) return;
    setBusy(true);
    const done: string[] = [];
    for (const [pi, ids] of Object.entries(picked)) {
      if (ids.size === 0) continue;
      try {
        const r = await api.pluginsInstall(scan.token, Number(pi), [...ids], "global", null);
        done.push(`${r.name}: ${r.skills.length} skills${r.connectors.length ? `, ${r.connectors.length} connectors (switched off)` : ""}`);
      } catch (e) {
        onError(String(e));
      }
    }
    setBusy(false);
    setScan(null);
    setNote(done.join(" · "));
    await load();
    onChanged?.();
  };

  const count = Object.values(picked).reduce((n, s) => n + s.size, 0);

  return (
    <div className="mcp-section">
      <p className="muted small">Plugins bundle skills, slash commands and connectors. You pick each part; nothing in a plugin runs when it is added.</p>
      {installed.length > 0 && (
        <div className="learned-list" role="list" aria-label="Installed plugins">
          {installed.map((p) => (
            <div className="mail-row" role="listitem" key={p.name}>
              <div className="mail-row-main">
                <strong>{p.name}</strong> {p.version && <span className="muted small">{p.version}</span>}
                <div className="muted small mcp-detail">
                  {p.skills.length ? `skills: ${p.skills.map((s) => `/${s}`).join(" ")}` : "no skills"}
                  {p.connectors.length ? ` · ${p.connectors.length} connector${p.connectors.length > 1 ? "s" : ""}` : ""}
                </div>
              </div>
              <div className="mail-row-actions">
                {confirmDel === p.name ? (
                  <>
                    <button type="button" className="btn sm danger" onClick={() => { setConfirmDel(null); api.pluginsRemove(p.name).then(() => { void load(); onChanged?.(); }, (e) => onError(String(e))); }}>
                      Remove with its skills
                    </button>
                    <button type="button" className="btn sm" onClick={() => setConfirmDel(null)}>
                      Keep
                    </button>
                  </>
                ) : (
                  <button type="button" className="btn sm" onClick={() => setConfirmDel(p.name)}>
                    Remove
                  </button>
                )}
              </div>
            </div>
          ))}
        </div>
      )}
      {note && <p className="muted small">Added — {note}</p>}
      {scan ? (
        <div className="mail-form">
          {scan.found.map((f, pi) => (
            <div key={pi} className="plugin-found">
              <div>
                <strong>{f.name}</strong> <span className="muted small">{[f.version, f.author].filter(Boolean).join(" · ")}</span>
                {installed.some((i) => i.name === f.name) && <span className="muted small"> · already added (adding again keeps both copies of its skills)</span>}
              </div>
              {f.description && <div className="muted small">{f.description}</div>}
              {f.parts.map((p) => (
                <label className="check mcp-tool" key={p.id} title={p.description}>
                  <input type="checkbox" checked={picked[pi]?.has(p.id) ?? false} onChange={(e) => toggle(pi, p.id, e.target.checked)} />
                  <span className="mcp-tool-name">{p.kind === "connector" ? p.name : `/${p.name}`}</span>
                  <span className="muted small">{KIND[p.kind]}</span>
                  {p.claude_only && <span className="muted small">· written for Claude's own tools</span>}
                </label>
              ))}
              {f.parts.length === 0 && <p className="muted small">Nothing PhDeskAI can use.</p>}
              {f.skipped.length > 0 && <p className="muted small">Not added (they run code): {f.skipped.join(", ")}.</p>}
            </div>
          ))}
          <div className="mail-form-actions">
            <button type="button" className="btn" onClick={() => setScan(null)}>
              Cancel
            </button>
            <button type="button" className="btn primary" disabled={count === 0 || busy} onClick={() => void install()}>
              Add {count || ""}
            </button>
          </div>
        </div>
      ) : (
        <div className="mail-form-actions mcp-add">
          <button type="button" className="btn sm" disabled={busy} onClick={() => void doScan("claude")}>
            Import from Claude Code…
          </button>
          <button type="button" className="btn sm" disabled={busy} onClick={() => void doScan("folder")}>
            From a folder…
          </button>
          <button type="button" className="btn sm" disabled={busy} onClick={() => void doScan("zip")}>
            From a .zip…
          </button>
        </div>
      )}
    </div>
  );
}
