import { useEffect, useState } from "react";
import { api } from "../lib/api";
import type { McpForm, McpFound, McpServer } from "../lib/types";

const EMPTY: McpForm = { id: "", name: "", kind: "stdio", command: "", args: [], url: "", env: [], headers: [], enabled: true, source: "" };

const CLASS_LABEL: Record<string, string> = { read: "reads", write: "changes", risky: "sends / pays / deletes: always asks" };

/** "KEY=value" lines ⇄ pairs. A line with only a name ("KEY=") keeps the stored value. */
const toLines = (keys: string[]) => keys.map((k) => `${k}=`).join("\n");
const toPairs = (text: string): [string, string][] =>
  text
    .split("\n")
    .map((l) => l.trim())
    .filter(Boolean)
    .map((l) => {
      const i = l.indexOf("=");
      return (i < 0 ? [l, ""] : [l.slice(0, i).trim(), l.slice(i + 1)]) as [string, string];
    });

/** Settings › Connectors: the user's MCP servers. Local = a program PhDeskAI starts; online = an address (sign in in the
 *  browser). Switch each on/off, and each tool. Values of environment variables and headers are write-only. */
export function ConnectorsSection({ onError }: { onError: (e: string) => void }) {
  const [list, setList] = useState<McpServer[] | null>(null);
  const [form, setForm] = useState<McpForm | null>(null);
  const [argsText, setArgsText] = useState("");
  const [pairsText, setPairsText] = useState("");
  const [open, setOpen] = useState<string | null>(null);
  const [busy, setBusy] = useState<Record<string, string>>({});
  const [confirmDel, setConfirmDel] = useState<string | null>(null);
  const [scan, setScan] = useState<{ token: string; found: McpFound[]; picked: Set<number> } | null>(null);

  const load = () => api.mcpList().then(setList, (e) => onError(String(e)));
  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const run = async (id: string, label: string, f: () => Promise<unknown>) => {
    setBusy((b) => ({ ...b, [id]: label }));
    try {
      const r = await f();
      setBusy((b) => ({ ...b, [id]: typeof r === "string" ? r : "" }));
    } catch (e) {
      setBusy((b) => ({ ...b, [id]: "" }));
      onError(String(e));
    }
    await load();
  };

  const edit = (s: McpServer | null) => {
    if (!s) {
      setForm({ ...EMPTY });
      setArgsText("");
      setPairsText("");
      return;
    }
    setForm({ id: s.id, name: s.name, kind: s.kind, command: s.command, args: s.args, url: s.url, env: [], headers: [], enabled: s.enabled, source: s.source });
    setArgsText(s.args.join("\n"));
    setPairsText(toLines(s.kind === "stdio" ? s.env_keys : s.header_keys));
  };

  const save = async () => {
    if (!form) return;
    const pairs = toPairs(pairsText);
    const f: McpForm = { ...form, args: argsText.split("\n").map((a) => a.trim()).filter(Boolean), env: form.kind === "stdio" ? pairs : [], headers: form.kind === "http" ? pairs : [] };
    try {
      const id = await api.mcpSave(f);
      setForm(null);
      await load();
      if (f.enabled) void run(id, "Starting…", () => api.mcpStart(id));
    } catch (e) {
      onError(String(e));
    }
  };

  const doScan = async () => {
    try {
      const r = await api.mcpImportScan(null);
      setScan({ ...r, picked: new Set() });
    } catch (e) {
      onError(String(e));
    }
  };

  const doImport = async () => {
    if (!scan) return;
    try {
      await api.mcpImportPick(scan.token, [...scan.picked]);
      setScan(null);
      await load();
    } catch (e) {
      onError(String(e));
    }
  };

  return (
    <div className="mcp-section">
      <p className="muted small">
        Connectors give the AI tools from other programs and sites (MCP servers). Each call that changes something asks first; sending, posting, paying and
        deleting ask every time, even in Bypass. Reading tools ask once per chat.
      </p>
      {list && list.length > 0 && (
        <div className="learned-list" role="list" aria-label="Connectors">
          {list.map((s) => (
            <div className="mcp-item" role="listitem" key={s.id}>
              <div className="mail-row">
                <label className="check mcp-switch" title={s.enabled ? "On: the AI may use it" : "Off"}>
                  <input type="checkbox" checked={s.enabled} onChange={(e) => void run(s.id, "", () => api.mcpSetEnabled(s.id, e.target.checked))} />
                </label>
                <div className="mail-row-main">
                  <strong>{s.name}</strong> <span className="muted small">{s.kind === "stdio" ? "local" : "online"}</span>
                  {s.source && <span className="muted small"> · from {s.source.startsWith("plugin:") ? `plugin ${s.source.slice(7)}` : "Claude Code"}</span>}
                  <div className="muted small mcp-detail">{s.kind === "stdio" ? `${s.command} ${s.args.join(" ")}` : s.url}</div>
                  <div className="muted small">
                    {busy[s.id] || (s.status === "running" ? `running · ${s.tools.length} tools` : s.status === "needs_sign_in" ? "needs sign-in" : s.status.startsWith("error") ? s.status : "")}
                  </div>
                </div>
                <div className="mail-row-actions">
                  {s.kind === "http" &&
                    (s.signed_in ? (
                      <button type="button" className="btn sm" onClick={() => void run(s.id, "", () => api.mcpSignOut(s.id))}>
                        Sign out
                      </button>
                    ) : (
                      <button type="button" className="btn sm" title="Opens the sign-in page in your browser" onClick={() => void run(s.id, "Waiting for the browser sign-in…", () => api.mcpSignIn(s.id))}>
                        Sign in
                      </button>
                    ))}
                  <button type="button" className="btn sm" disabled={!s.enabled} title="Start it and list its tools" onClick={() => void run(s.id, "Starting…", () => api.mcpStart(s.id))}>
                    Start
                  </button>
                  <button type="button" className="btn sm" onClick={() => setOpen(open === s.id ? null : s.id)} aria-expanded={open === s.id}>
                    Tools
                  </button>
                  <button type="button" className="btn sm" onClick={() => edit(s)}>
                    Edit
                  </button>
                  {confirmDel === s.id ? (
                    <>
                      <button type="button" className="btn sm danger" onClick={() => { setConfirmDel(null); void run(s.id, "", () => api.mcpDelete(s.id)); }}>
                        Remove
                      </button>
                      <button type="button" className="btn sm" onClick={() => setConfirmDel(null)}>
                        Keep
                      </button>
                    </>
                  ) : (
                    <button type="button" className="btn sm" onClick={() => setConfirmDel(s.id)}>
                      Remove
                    </button>
                  )}
                </div>
              </div>
              {open === s.id && (
                <div className="mcp-tools">
                  {s.tools.length === 0 && <p className="muted small">Press Start to see its tools.</p>}
                  {s.tools.map((t) => (
                    <label className="check mcp-tool" key={t.name} title={t.description}>
                      <input type="checkbox" checked={t.on} onChange={(e) => void run(s.id, "", () => api.mcpSetTool(s.id, t.name, e.target.checked))} />
                      <span className="mcp-tool-name">{t.title || t.name}</span>
                      <span className={`muted small mcp-class-${t.class}`}>{CLASS_LABEL[t.class]}</span>
                    </label>
                  ))}
                  {s.log.length > 0 && (
                    <details>
                      <summary className="muted small">What it printed</summary>
                      <pre className="cmd soft mcp-log">{s.log.slice(-40).join("\n")}</pre>
                    </details>
                  )}
                </div>
              )}
            </div>
          ))}
        </div>
      )}
      {form ? (
        <div className="mail-form">
          <div className="seg" role="radiogroup" aria-label="Kind of connector">
            {(
              [
                ["stdio", "Local program"],
                ["http", "Online address"],
              ] as const
            ).map(([k, label]) => (
              <button key={k} type="button" role="radio" aria-checked={form.kind === k} className={form.kind === k ? "on" : ""} onClick={() => setForm({ ...form, kind: k })}>
                {label}
              </button>
            ))}
          </div>
          <label className="field">
            <span>Name</span>
            <input className="input" value={form.name} placeholder="github, fiverr…" onChange={(e) => setForm({ ...form, name: e.target.value })} />
          </label>
          {form.kind === "stdio" ? (
            <>
              <label className="field">
                <span>Command</span>
                <input className="input" autoComplete="off" value={form.command} placeholder="npx" onChange={(e) => setForm({ ...form, command: e.target.value })} />
              </label>
              <label className="field">
                <span>Arguments (one per line)</span>
                <textarea className="input" rows={3} value={argsText} placeholder={"-y\n@modelcontextprotocol/server-everything"} onChange={(e) => setArgsText(e.target.value)} />
              </label>
              <label className="field">
                <span>Environment (NAME=value per line; NAME= keeps the stored value)</span>
                <textarea className="input" rows={2} autoComplete="off" spellCheck={false} value={pairsText} onChange={(e) => setPairsText(e.target.value)} />
              </label>
            </>
          ) : (
            <>
              <label className="field">
                <span>Address</span>
                <input className="input" autoComplete="off" value={form.url} placeholder="https://example.com/mcp" onChange={(e) => setForm({ ...form, url: e.target.value })} />
              </label>
              <label className="field">
                <span>Headers (Name=value per line; optional; Name= keeps the stored value)</span>
                <textarea className="input" rows={2} autoComplete="off" spellCheck={false} value={pairsText} onChange={(e) => setPairsText(e.target.value)} />
              </label>
              <p className="muted small">Most online connectors ask you to sign in: after saving, press Sign in and finish in your browser.</p>
            </>
          )}
          <div className="mail-form-actions">
            <button type="button" className="btn" onClick={() => setForm(null)}>
              Cancel
            </button>
            <button type="button" className="btn primary" disabled={!form.name.trim() || (form.kind === "stdio" ? !form.command.trim() : !form.url.trim())} onClick={() => void save()}>
              Save
            </button>
          </div>
        </div>
      ) : scan ? (
        <div className="mail-form">
          <h4 className="small">Connectors in Claude Code</h4>
          {scan.found.length === 0 && <p className="muted small">None found.</p>}
          {scan.found.map((f, i) => (
            <label className="check mcp-tool" key={i}>
              <input
                type="checkbox"
                checked={scan.picked.has(i)}
                onChange={(e) => {
                  const p = new Set(scan.picked);
                  if (e.target.checked) p.add(i);
                  else p.delete(i);
                  setScan({ ...scan, picked: p });
                }}
              />
              <span className="mcp-tool-name">{f.name}</span>
              <span className="muted small mcp-detail">
                {f.scope} · {f.detail}
              </span>
            </label>
          ))}
          <p className="muted small">Added ones start switched off: turn each on when you want the AI to use it. Their keys and settings are copied into PhDeskAI.</p>
          <div className="mail-form-actions">
            <button type="button" className="btn" onClick={() => setScan(null)}>
              Cancel
            </button>
            <button type="button" className="btn primary" disabled={scan.picked.size === 0} onClick={() => void doImport()}>
              Add {scan.picked.size || ""}
            </button>
          </div>
        </div>
      ) : (
        <div className="mail-form-actions mcp-add">
          <button type="button" className="btn sm" onClick={() => void doScan()}>
            Import from Claude Code…
          </button>
          <button type="button" className="btn sm" onClick={() => edit(null)}>
            Add connector
          </button>
        </div>
      )}
    </div>
  );
}
