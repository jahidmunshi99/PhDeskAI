import { useCallback, useEffect, useState } from "react";
import { ArrowLeft, Copy, KeyRound, Pencil, Plug, Plus, Server, Trash2 } from "lucide-react";
import { api, errText } from "../lib/api";
import type { ServerItem, SshKey } from "../lib/types";
import { Confirm, Modal } from "./Dialogs";

type Form = ServerItem & { old: string | null };
const EMPTY: Form = { name: "", host: "", port: 22, user: "root", key: null, note: "", old: null };

/** Servers (SSH): the servers the AI may run commands on, and the keys it logs in with. */
export function ServersDialog({ onClose }: { onClose: () => void }) {
  const [servers, setServers] = useState<ServerItem[]>([]);
  const [keys, setKeys] = useState<SshKey[]>([]);
  const [form, setForm] = useState<Form | null>(null);
  const [error, setError] = useState("");
  // window.confirm shows nothing in this webview (and answers yes): an in-app dialog asks instead.
  const [delKey, setDelKey] = useState<{ path: string; text: string } | null>(null);
  const [tests, setTests] = useState<Record<string, { ok: boolean; text: string } | "busy">>({});
  // A key just made: its public half is shown to copy to the server.
  const [made, setMade] = useState<SshKey | null>(null);
  const [newKey, setNewKey] = useState("");
  const [copied, setCopied] = useState("");

  const load = useCallback(() => {
    api
      .serversList()
      .then((r) => {
        setServers(r.servers);
        setKeys(r.keys);
      })
      .catch((e) => setError(errText(e)));
  }, []);
  useEffect(load, [load]);

  function copy(text: string, what: string) {
    void navigator.clipboard.writeText(text).then(() => {
      setCopied(what);
      window.setTimeout(() => setCopied((c) => (c === what ? "" : c)), 2000);
    });
  }

  async function save() {
    if (!form) return;
    setError("");
    try {
      const { old, ...server } = form;
      await api.serverSave({ ...server, port: Number(server.port) || 22 }, old);
      setForm(null);
      setMade(null);
      load();
    } catch (e) {
      setError(errText(e));
    }
  }

  async function generate() {
    if (!form) return;
    setError("");
    try {
      const k = await api.sshKeyGenerate(newKey.trim() || form.name || "phdeskai");
      setMade(k);
      setNewKey("");
      setForm({ ...form, key: k.path });
      load();
    } catch (e) {
      setError(errText(e));
    }
  }

  async function test(name: string) {
    setTests((t) => ({ ...t, [name]: "busy" }));
    try {
      const r = await api.serverTest(name);
      setTests((t) => ({ ...t, [name]: { ok: true, text: r ? `Connected · ${r}` : "Connected" } }));
    } catch (e) {
      setTests((t) => ({ ...t, [name]: { ok: false, text: errText(e) } }));
    }
  }

  const keyLabel = (path: string | null) => (path ? keys.find((k) => k.path === path)?.label ?? path : "default keys (~/.ssh/id_*, ssh-agent)");
  const authLine = (k: SshKey) => `echo '${k.public ?? ""}' >> ~/.ssh/authorized_keys`;

  return (
    <Modal title="Servers" onClose={onClose} wide>
      {delKey && (
        <Confirm
          title="Delete key"
          text={delKey.text}
          action="Delete"
          danger
          onYes={() => {
            const path = delKey.path;
            setDelKey(null);
            void api.sshKeyDelete(path).then(load).catch((e) => setError(errText(e)));
          }}
          onClose={() => setDelKey(null)}
        />
      )}
      {error && <p className="error small">{error}</p>}
      {form ? (
        <div className="mem-edit">
          <button className="link-btn" onClick={() => { setForm(null); setMade(null); setError(""); }}>
            <ArrowLeft size={14} /> Back
          </button>
          <div className="srv-grid">
            <label className="field">
              <span>Name (what you call it in chat)</span>
              <input className="input" value={form.name} placeholder="s1" onChange={(e) => setForm({ ...form, name: e.target.value })} />
            </label>
            <label className="field">
              <span>Host or IP</span>
              <input className="input" value={form.host} placeholder="s1.example.com" autoCapitalize="off" spellCheck={false} onChange={(e) => setForm({ ...form, host: e.target.value })} />
            </label>
            <label className="field">
              <span>User</span>
              <input className="input" value={form.user} autoCapitalize="off" spellCheck={false} onChange={(e) => setForm({ ...form, user: e.target.value })} />
            </label>
            <label className="field">
              <span>Port</span>
              <input className="input" inputMode="numeric" value={form.port} onChange={(e) => setForm({ ...form, port: Number(e.target.value.replace(/\D/g, "")) || 0 })} />
            </label>
          </div>
          <label className="field">
            <span>Key</span>
            <select
              className="input"
              value={form.key ?? ""}
              onChange={(e) => {
                const v = e.target.value;
                if (v === "__pick") {
                  void api.sshKeyPick().then((p) => p && setForm({ ...form, key: p }));
                  return;
                }
                setForm({ ...form, key: v || null });
                setMade(null);
              }}
            >
              <option value="">Default keys (~/.ssh/id_*, ssh-agent)</option>
              {keys.map((k) => (
                <option key={k.path} value={k.path}>
                  {k.label}
                </option>
              ))}
              {form.key && !keys.some((k) => k.path === form.key) && <option value={form.key}>{form.key}</option>}
              <option value="__pick">Other key file…</option>
            </select>
          </label>
          <div className="srv-gen">
            <KeyRound size={14} />
            <span className="small muted grow">Or make a new key for PhDeskAI (kept in PhDeskAI's private folder):</span>
            <input className="input srv-gen-name" value={newKey} placeholder={form.name || "key name"} onChange={(e) => setNewKey(e.target.value)} aria-label="New key name" />
            <button className="btn sm" onClick={() => void generate()}>
              Make key
            </button>
          </div>
          {made && (
            <div className="srv-pub">
              <p className="small">
                New key made. Add it to the server once: run this <b>on the server</b> (logged in as {form.user || "the user"}), or paste the key into your host's SSH keys page.
              </p>
              <pre className="srv-pre">{authLine(made)}</pre>
              <div className="mem-actions">
                <button className="btn sm" onClick={() => copy(authLine(made), "cmd")}>
                  <Copy size={14} /> {copied === "cmd" ? "Copied" : "Copy command"}
                </button>
                <button className="btn sm" onClick={() => copy(made.public ?? "", "pub")}>
                  <Copy size={14} /> {copied === "pub" ? "Copied" : "Copy public key"}
                </button>
              </div>
            </div>
          )}
          <label className="field">
            <span>Note for the AI (optional)</span>
            <input className="input" value={form.note} placeholder="AlmaLinux 8, CWP, main web server" onChange={(e) => setForm({ ...form, note: e.target.value })} />
          </label>
          <p className="small muted">No passwords are stored. A key with a passphrase works when it is loaded in your ssh-agent. Your ~/.ssh/config is not used: enter the real host, port and user here.</p>
          <div className="modal-actions">
            <button className="btn" onClick={() => { setForm(null); setMade(null); }}>
              Cancel
            </button>
            <button className="btn primary" disabled={!form.name.trim() || !form.host.trim() || !form.user.trim()} onClick={() => void save()}>
              Save
            </button>
          </div>
        </div>
      ) : (
        <>
          <p className="small muted mem-help">
            Servers the AI can run commands on in Work mode, e.g. "check disk space on s1". Each command asks you first; you can allow a server for one chat. Commands that change, delete, stop or restart something always ask.
          </p>
          <div className="mem-actions">
            <button className="btn sm" onClick={() => { setForm({ ...EMPTY }); setError(""); }}>
              <Plus size={14} /> Add server
            </button>
          </div>
          <ul className="mem-list">
            {servers.length === 0 && <li className="small muted pad">No servers yet.</li>}
            {servers.map((s) => {
              const t = tests[s.name];
              return (
                <li key={s.name} className="mem-row srv-row">
                  <Server size={16} className="muted" />
                  <div className="mem-text">
                    <span className="mem-name">
                      {s.name} <span className="small muted">{s.user}@{s.host}{s.port !== 22 ? `:${s.port}` : ""}</span>
                    </span>
                    <span className="small muted mem-desc">{s.note || keyLabel(s.key)}</span>
                    {t && t !== "busy" && <span className={`small srv-test ${t.ok ? "ok" : "bad"}`}>{t.text}</span>}
                  </div>
                  <button className="btn sm" disabled={t === "busy"} onClick={() => void test(s.name)} title="Log in and run a harmless echo">
                    <Plug size={14} /> {t === "busy" ? "Testing…" : "Test"}
                  </button>
                  <button className="icon-btn sm" aria-label={`Edit ${s.name}`} title="Edit" onClick={() => { setForm({ ...s, old: s.name }); setError(""); }}>
                    <Pencil size={14} />
                  </button>
                  <button className="icon-btn sm" aria-label={`Delete ${s.name}`} title="Delete" onClick={() => void api.serverDelete(s.name).then(load).catch((e) => setError(errText(e)))}>
                    <Trash2 size={14} />
                  </button>
                </li>
              );
            })}
          </ul>
          {keys.some((k) => k.phdeskai) && (
            <>
              <h3 className="srv-h">Keys made by PhDeskAI</h3>
              <ul className="mem-list">
                {keys
                  .filter((k) => k.phdeskai)
                  .map((k) => (
                    <li key={k.path} className="mem-row">
                      <KeyRound size={16} className="muted" />
                      <div className="mem-text">
                        <span className="mem-name">{k.label.replace(" (made by PhDeskAI)", "")}</span>
                        <span className="small muted mem-desc">{k.public}</span>
                      </div>
                      <button className="icon-btn sm" aria-label="Copy public key" title={copied === k.path ? "Copied" : "Copy public key"} onClick={() => copy(k.public ?? "", k.path)}>
                        <Copy size={14} />
                      </button>
                      <button
                        className="icon-btn sm"
                        aria-label="Delete key"
                        title="Delete key"
                        onClick={() => {
                          const used = servers.filter((s) => s.key === k.path).map((s) => s.name);
                          setDelKey({ path: k.path, text: `Delete this key? It cannot be undone.${used.length ? ` ${used.join(", ")} use${used.length === 1 ? "s" : ""} it and will stop connecting.` : ""}` });
                        }}
                      >
                        <Trash2 size={14} />
                      </button>
                    </li>
                  ))}
              </ul>
            </>
          )}
        </>
      )}
    </Modal>
  );
}
