import { useEffect, useMemo, useState } from "react";
import { ArrowLeft, Check, ExternalLink, Lock, Plus, Search, ShieldCheck } from "lucide-react";
import { api, errText } from "../lib/api";
import { CATALOG, CATEGORIES, entryFor, stateOf, toolLabel, type CatalogEntry, type Category } from "../lib/catalog";
import type { McpForm, McpFound, McpServer, McpTool, ToolPolicy } from "../lib/types";
import { ConnectorTile, Switch } from "./ConnectorTile";
import { Confirm, Modal } from "./Dialogs";

interface Props {
  list: McpServer[] | null;
  /** Reads the list again. */
  reload: () => Promise<McpServer[]>;
  /** The connector whose page shows (null = the list). */
  open: string | null;
  onOpen: (id: string | null) => void;
  /** Settings › Mail, for Gmail with an app password. */
  onMail: () => void;
  onError: (m: string) => void;
}

const EMPTY: McpForm = { id: "", name: "", kind: "stdio", command: "", args: [], url: "", env: [], headers: [], enabled: true, source: "" };

const STATE = { on: "Connected", off: "Off", sign_in: "Sign in", error: "Needs a look" } as const;

/** "KEY=value" lines ⇄ pairs. A line with only a name ("KEY=") keeps the stored value. */
const toLines = (names: string[]) => names.map((k) => `${k}=`).join("\n");
const toPairs = (text: string): [string, string][] =>
  text
    .split("\n")
    .map((l) => l.trim())
    .filter(Boolean)
    .map((l) => {
      const i = l.indexOf("=");
      return (i < 0 ? [l, ""] : [l.slice(0, i).trim(), l.slice(i + 1)]) as [string, string];
    });

type Ask = { entry: CatalogEntry; id: string } | null;

/** The Connectors section of Settings: the user's own and a few to add. The rest is on the Connectors page. */
export function ConnectorsShort(p: Omit<Props, "open">) {
  return <ConnectorsPage {...p} open={null} short />;
}

/** The Connectors page: ready-made services and the user's own MCP servers, each with its own permissions page. */
export function ConnectorsPage({ list, reload, open, onOpen, onMail, onError, short }: Props & { short?: boolean }) {
  const [query, setQuery] = useState("");
  const [cat, setCat] = useState<Category | "All">("All");
  /** What a connector is doing now ("Waiting for the browser sign-in…"), by id or catalog key. */
  const [busy, setBusy] = useState<Record<string, string>>({});
  const [ask, setAsk] = useState<Ask>(null);
  const [custom, setCustom] = useState<McpServer | "new" | null>(null);
  const [importing, setImporting] = useState(false);
  const [guarded, setGuarded] = useState<boolean | null>(null);
  useEffect(() => {
    api.mcpProtected().then(setGuarded).catch(() => setGuarded(null));
  }, []);

  const work = async (key: string, label: string, f: () => Promise<unknown>) => {
    setBusy((b) => ({ ...b, [key]: label }));
    try {
      await f();
    } catch (e) {
      onError(errText(e));
    } finally {
      setBusy((b) => ({ ...b, [key]: "" }));
      await reload().catch(() => {});
    }
  };

  /** Starts it, and opens the browser sign-in when the service asks for one. */
  const start = (id: string, key = id) =>
    work(key, "Connecting…", async () => {
      const signIn = async () => {
        setBusy((b) => ({ ...b, [key]: "Finish signing in in your browser…" }));
        await api.mcpSignIn(id);
        await api.mcpStart(id);
      };
      const now = (await reload()).find((s) => s.id === id);
      if (now && stateOf(now) === "sign_in") return signIn();
      try {
        await api.mcpStart(id);
      } catch (e) {
        const s = (await reload()).find((x) => x.id === id);
        if (s?.status !== "needs_sign_in") throw e;
        await signIn();
      }
    });

  const connect = (e: CatalogEntry) => {
    if (e.by === "token" || e.by === "app") {
      setAsk({ entry: e, id: "" });
      return;
    }
    void work(e.key, "Connecting…", async () => {
      const id = await api.mcpSave({ ...EMPTY, kind: "http", name: e.name, url: e.url });
      await reload();
      await start(id, e.key);
    });
  };

  const servers = list ?? [];
  const current = servers.find((s) => s.id === open);
  const dialogs = (
    <>
      {ask && (
        <KeyDialog
          entry={ask.entry}
          id={ask.id}
          clientId={servers.find((s) => s.id === ask.id)?.client_id ?? ""}
          enabled={servers.find((s) => s.id === ask.id)?.enabled ?? true}
          onClose={() => setAsk(null)}
          onMail={() => {
            setAsk(null);
            onMail();
          }}
          onSaved={(id) => {
            setAsk(null);
            void start(id, id === ask.id ? id : ask.entry.key);
          }}
        />
      )}
      {custom && (
        <CustomDialog
          server={custom === "new" ? null : custom}
          onClose={() => setCustom(null)}
          onSaved={(id, on) => {
            setCustom(null);
            if (on) void start(id);
            else void reload();
          }}
        />
      )}
      {importing && <ImportDialog onClose={() => setImporting(false)} onDone={() => void reload()} onError={onError} />}
    </>
  );

  if (current) {
    return (
      <>
        <Detail
          key={current.id}
          s={current}
          busy={busy[current.id] ?? ""}
          onBack={() => onOpen(null)}
          onStart={() => void start(current.id)}
          onSwitch={(on) => void work(current.id, "", () => api.mcpSetEnabled(current.id, on))}
          onPolicy={(t, p) => void work(current.id, "", () => api.mcpSetPolicy(current.id, t, p))}
          onEdit={() => {
            const e = entryFor(current.url);
            if (e && (e.by === "token" || e.by === "app")) setAsk({ entry: e, id: current.id });
            else setCustom(current);
          }}
          onRemove={() =>
            void work(current.id, "", async () => {
              await api.mcpDelete(current.id);
              onOpen(null);
            })
          }
        />
        {dialogs}
      </>
    );
  }

  const q = query.trim().toLowerCase();
  const hit = (...t: string[]) => !q || t.some((x) => x.toLowerCase().includes(q));
  const ready = CATALOG.filter((e) => (cat === "All" || e.category === cat) && hit(e.name, e.desc, e.category));
  // The user's own come first; a second one at the same address (another account) is shown too.
  const first = new Map<string, McpServer>();
  for (const s of servers) {
    const e = entryFor(s.url);
    if (e && !first.has(e.key)) first.set(e.key, s);
  }
  const own = servers.filter((s) => {
    const e = entryFor(s.url);
    return (!e || first.get(e.key) !== s) && (cat === "All" || e?.category === cat) && hit(s.name, s.url, s.command);
  });

  const right = (key: string, s: McpServer | undefined, e?: CatalogEntry) => {
    const doing = (s && busy[s.id]) || busy[key];
    if (doing) return <span className="muted small conn-doing" role="status">{doing}</span>;
    if (!s) {
      return e?.by === "none" ? (
        <span className="muted small conn-doing" title={e.why}>
          Not available yet
        </span>
      ) : (
        <button className="btn" aria-label={`Connect ${e?.name}`} onClick={() => e && connect(e)}>
          Connect
        </button>
      );
    }
    const st = stateOf(s);
    if (st === "sign_in")
      return (
        <button className="btn" aria-label={`Sign in to ${s.name}`} onClick={() => void start(s.id)}>
          Sign in
        </button>
      );
    return (
      <button className={`conn-state ${st}`} aria-label={`${s.name}: ${STATE[st]}. Open`} onClick={() => onOpen(s.id)}>
        {st === "on" && <Check size={14} />}
        {STATE[st]}
      </button>
    );
  };
  const card = (key: string, name: string, desc: string, url: string, s: McpServer | undefined, e?: CatalogEntry) => (
    <div className="conn-card" role="listitem" key={key}>
      <ConnectorTile name={name} url={url} size={40} />
      <button className="conn-card-main" disabled={!s} onClick={() => s && onOpen(s.id)}>
        <span className="conn-name">{name}</span>
        <span className="conn-desc">{desc}</span>
      </button>
      {right(key, s, e)}
    </div>
  );

  if (short) {
    const mine = ready.filter((e) => first.has(e.key));
    const more = ready.filter((e) => !first.has(e.key) && e.by !== "none").slice(0, Math.max(2, 5 - mine.length - own.length));
    return (
      <>
        <div className="conn-rows" role="list" aria-label="Connectors">
          {own.map((s) => card(s.id, s.name, s.kind === "stdio" ? "Runs on this computer" : hostOf(s.url), s.url, s))}
          {[...mine, ...more].map((e) => {
            const s = first.get(e.key);
            return card(e.key, s?.name ?? e.name, e.desc, e.url, s, e);
          })}
        </div>
        <div className="set-row">
          <div className="grow">
            <div className="set-row-title">All connectors</div>
            <div className="muted small">Browse the full list or add your own</div>
          </div>
          <button className="btn" onClick={() => onOpen(null)}>
            Browse
          </button>
        </div>
        {dialogs}
      </>
    );
  }

  return (
    <div className="page conn-page">
      <div className="page-head">
        <div className="grow">
          <h1>Connectors</h1>
          <p className="muted">Let PhDeskAI work with the apps you already use.</p>
        </div>
        <button className="btn" onClick={() => setImporting(true)}>
          Import from Claude Code
        </button>
        <button className="btn" onClick={() => setCustom("new")}>
          <Plus size={15} /> Add custom
        </button>
      </div>
      <label className="page-search">
        <Search size={16} />
        <input type="search" aria-label="Search connectors" placeholder="Search connectors" value={query} onChange={(e) => setQuery(e.target.value)} />
      </label>
      <div className="pills" role="group" aria-label="Category">
        {(["All", ...CATEGORIES] as const).map((c) => (
          <button key={c} aria-pressed={cat === c} className={cat === c ? "on" : ""} onClick={() => setCat(c)}>
            {c}
          </button>
        ))}
      </div>
      <div className="conn-grid" role="list" aria-label="Connectors">
        {own.map((s) => card(s.id, s.name, s.kind === "stdio" ? "Runs on this computer" : hostOf(s.url), s.url, s))}
        {ready.map((e) => {
          const s = first.get(e.key);
          return card(e.key, s?.name ?? e.name, e.desc, e.url, s, e);
        })}
      </div>
      {own.length + ready.length === 0 && <p className="muted">Nothing found. “Add custom” takes any MCP server.</p>}
      {guarded !== null && (
        <p className="page-note">
          <Lock size={15} />
          {guarded
            ? "Sign-in keys are encrypted with a key in this computer's own keychain. You can disconnect at any time."
            : "This computer has no password store PhDeskAI can use: sign-in keys are in a file only your account can read. You can disconnect at any time."}
        </p>
      )}
      {dialogs}
    </div>
  );
}

function hostOf(url: string): string {
  try {
    return new URL(url).host;
  } catch {
    return url;
  }
}

const GROUPS: { cls: McpTool["class"]; title: string; hint: string }[] = [
  { cls: "read", title: "Reading", hint: "looks, never changes" },
  { cls: "write", title: "Changing", hint: "you see it before it happens" },
  { cls: "risky", title: "Sending and deleting", hint: "always asks, even in Bypass" },
];
const POLICY: Record<ToolPolicy, string> = { allow: "Allow", ask: "Ask", block: "Block" };

/** One connector: on/off, disconnect, and Allow / Ask / Block for each of its tools. */
function Detail({ s, busy, onBack, onStart, onSwitch, onPolicy, onEdit, onRemove }: { s: McpServer; busy: string; onBack: () => void; onStart: () => void; onSwitch: (on: boolean) => void; onPolicy: (tool: string, p: ToolPolicy) => void; onEdit: () => void; onRemove: () => void }) {
  const [confirm, setConfirm] = useState(false);
  const entry = entryFor(s.url);
  const state = stateOf(s);
  // Its tools are known only while it runs: started once when its page opens.
  useEffect(() => {
    if (state === "on" && !s.tools.length && s.status !== "running") onStart();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const groups = useMemo(() => GROUPS.map((g) => ({ ...g, tools: s.tools.filter((t) => t.class === g.cls) })).filter((g) => g.tools.length), [s.tools]);
  return (
    <div className="page conn-page">
      <button className="link-btn" onClick={onBack}>
        <ArrowLeft size={15} /> All connectors
      </button>
      <div className="conn-head-row">
        <ConnectorTile name={s.name} url={s.url} size={52} />
        <div className="grow conn-title">
          <h1>{s.name}</h1>
          <div className="muted small" role="status">
            {busy || (state === "error" ? s.status : state === "sign_in" ? "Needs you to sign in" : state === "off" ? "Off: the AI cannot use it" : "Connected")}
            {!entry && <> · {s.kind === "stdio" ? [s.command, ...s.args].join(" ") : s.url}</>}
            {s.source && <> · from {s.source.startsWith("plugin:") ? `plugin ${s.source.slice(7)}` : "Claude Code"}</>}
          </div>
        </div>
        {(state === "sign_in" || state === "error") && (
          <button className="btn primary" disabled={!!busy} onClick={onStart}>
            {state === "sign_in" ? "Sign in" : "Try again"}
          </button>
        )}
        {entry?.manage && (
          <button className="btn" onClick={() => void api.openUrl(entry.manage!)}>
            <ExternalLink size={14} /> Manage access
          </button>
        )}
        {(!entry || entry.by === "token" || entry.by === "app") && (
          <button className="btn" onClick={onEdit}>
            {entry?.by === "token" ? "Change token" : entry?.by === "app" ? "Sign-in app" : "Edit"}
          </button>
        )}
        <button className="btn" onClick={() => setConfirm(true)}>
          Disconnect
        </button>
        <Switch on={s.enabled} label={`${s.name} on`} onChange={onSwitch} />
      </div>
      {groups.map((g) => (
        <section className="tool-group" key={g.cls} aria-label={g.title}>
          <div className="tool-group-head">
            <strong>{g.title}</strong>
            <span className="muted small">{g.hint}</span>
          </div>
          {g.tools.map((t) => (
            <div className="tool-line" key={t.name}>
              <div className="tool-line-text">
                <span title={t.name}>{t.title || toolLabel(t.name)}</span>
                {t.description && (
                  <span className="muted small tool-line-desc" title={t.description}>
                    {t.description}
                  </span>
                )}
              </div>
              <div className="seg" role="radiogroup" aria-label={`${t.title || toolLabel(t.name)}: permission`}>
                {(g.cls === "risky" ? (["ask", "block"] as const) : (["allow", "ask", "block"] as const)).map((p) => (
                  <button key={p} type="button" role="radio" aria-checked={t.policy === p} className={t.policy === p ? "on" : ""} onClick={() => t.policy !== p && onPolicy(t.name, p)}>
                    {POLICY[p]}
                  </button>
                ))}
              </div>
            </div>
          ))}
        </section>
      ))}
      {!groups.length && (
        <p className="muted">
          {busy ? "Its tools appear here." : state === "off" ? "Switch it on to see its tools." : state === "on" ? "It has no tools, or has not started." : "Its tools appear here once it is connected."}{" "}
          {!busy && state === "on" && (
            <button className="btn sm" onClick={onStart}>
              Start
            </button>
          )}
        </p>
      )}
      <p className="page-note">
        <ShieldCheck size={15} />
        What a connector returns is marked as untrusted. Reading set to Ask asks once per chat; a change asks every time, unless you allow it.
      </p>
      {s.log.length > 0 && (
        <details>
          <summary className="muted small">What it printed</summary>
          <pre className="cmd soft mcp-log">{s.log.slice(-40).join("\n")}</pre>
        </details>
      )}
      {confirm && <Confirm title={`Disconnect ${s.name}?`} text="PhDeskAI forgets its sign-in, keys and permissions on this computer. Access you gave at the service itself stays there until you remove it there." action="Disconnect" danger onYes={onRemove} onClose={() => setConfirm(false)} />}
    </div>
  );
}

/** Connect with a key the user makes at the service: an access token (GitHub) or a sign-in app (Google). */
function KeyDialog({ entry, id, clientId, enabled, onClose, onSaved, onMail }: { entry: CatalogEntry; id: string; clientId: string; enabled: boolean; onClose: () => void; onSaved: (id: string) => void; onMail: () => void }) {
  const [token, setToken] = useState("");
  const [cid, setCid] = useState(clientId);
  const [secret, setSecret] = useState("");
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);
  const byToken = entry.by === "token";
  const save = async () => {
    setSaving(true);
    setError("");
    try {
      const form: McpForm = { ...EMPTY, id, enabled, kind: "http", name: entry.name, url: entry.url };
      onSaved(
        await api.mcpSave(byToken ? { ...form, headers: [["Authorization", `Bearer ${token.trim()}`]] } : { ...form, oauth: { client_id: cid.trim(), client_secret: secret.trim(), scope: entry.scope ?? "" } }),
      );
    } catch (e) {
      setError(errText(e));
      setSaving(false);
    }
  };
  const ready = byToken ? /^\S+$/.test(token.trim()) : /^\S+$/.test(cid.trim()) && (!!secret.trim() || (!!clientId && cid.trim() === clientId));
  return (
    <Modal title={`Connect ${entry.name}`} onClose={onClose}>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          if (ready && !saving) void save();
        }}
      >
        <ol className="connect-steps">
          <li>
            {byToken ? "Make an access token at GitHub. Pick only the repositories and rights you want PhDeskAI to have." : "Follow Google's guide once: switch the service on, and make a client ID of the type “Desktop app”."}
            <div>
              <button type="button" className="btn sm" onClick={() => void api.openUrl(entry.setup!)}>
                <ExternalLink size={14} /> {byToken ? "Open GitHub" : "Open Google's guide"}
              </button>
            </div>
          </li>
          <li>{byToken ? "Paste it here." : "Paste the client ID and its secret here. Then you sign in to Google in your browser."}</li>
        </ol>
        {byToken ? (
          <label className="field">
            <span>Access token</span>
            <input className="input" type="password" autoComplete="off" autoFocus value={token} onChange={(e) => setToken(e.target.value)} />
          </label>
        ) : (
          <>
            <label className="field">
              <span>Client ID</span>
              <input className="input" autoComplete="off" spellCheck={false} autoFocus value={cid} onChange={(e) => setCid(e.target.value)} />
            </label>
            <label className="field">
              <span>Client secret{clientId ? " (empty = keep the stored one)" : ""}</span>
              <input className="input" type="password" autoComplete="off" value={secret} onChange={(e) => setSecret(e.target.value)} />
            </label>
          </>
        )}
        {entry.key === "gmail" && (
          <p className="muted small">
            Simpler: PhDeskAI can also read Gmail and save drafts with an app password.{" "}
            <button type="button" className="link-btn" onClick={onMail}>
              Use Mail instead
            </button>
          </p>
        )}
        {error && <div className="error small">{error}</div>}
        <div className="modal-actions">
          <button type="button" className="btn" onClick={onClose}>
            Cancel
          </button>
          <button type="submit" className="btn primary" disabled={!ready || saving}>
            Connect
          </button>
        </div>
      </form>
    </Modal>
  );
}

/** Any MCP server: a program PhDeskAI starts, or an address. Values of variables and headers are write-only. */
function CustomDialog({ server: s, onClose, onSaved }: { server: McpServer | null; onClose: () => void; onSaved: (id: string, on: boolean) => void }) {
  const [form, setForm] = useState<McpForm>(() => (s ? { ...EMPTY, id: s.id, name: s.name, kind: s.kind, command: s.command, url: s.url, enabled: s.enabled, source: s.source } : { ...EMPTY, kind: "http" }));
  const [args, setArgs] = useState(s?.args.join("\n") ?? "");
  const [pairs, setPairs] = useState(s ? toLines(s.kind === "stdio" ? s.env_keys : s.header_keys) : "");
  const [cid, setCid] = useState(s?.client_id ?? "");
  const [secret, setSecret] = useState("");
  const [error, setError] = useState("");
  const http = form.kind === "http";
  const save = async () => {
    setError("");
    try {
      const p = toPairs(pairs);
      const own = http && (cid.trim() || s?.client_id) ? { oauth: { client_id: cid.trim(), client_secret: secret.trim(), scope: "" } } : {};
      const id = await api.mcpSave({ ...form, args: args.split("\n").map((a) => a.trim()).filter(Boolean), env: http ? [] : p, headers: http ? p : [], ...own });
      onSaved(id, form.enabled);
    } catch (e) {
      setError(errText(e));
    }
  };
  return (
    <Modal title={s ? `Edit ${s.name}` : "Add a connector"} onClose={onClose}>
      <div className="seg" role="radiogroup" aria-label="Kind of connector">
        {(
          [
            ["http", "Online address"],
            ["stdio", "Local program"],
          ] as const
        ).map(([k, label]) => (
          <button key={k} type="button" role="radio" aria-checked={form.kind === k} className={form.kind === k ? "on" : ""} onClick={() => setForm({ ...form, kind: k })}>
            {label}
          </button>
        ))}
      </div>
      <div className="connect-form">
        <label className="field">
          <span>Name</span>
          <input className="input" value={form.name} onChange={(e) => setForm({ ...form, name: e.target.value })} />
        </label>
        {http ? (
          <>
            <label className="field">
              <span>Address</span>
              <input className="input" autoComplete="off" value={form.url} placeholder="https://example.com/mcp" onChange={(e) => setForm({ ...form, url: e.target.value })} />
            </label>
            <details>
              <summary className="small">Keys and sign-in app (optional)</summary>
              <label className="field">
                <span>Headers (Name=value per line; Name= keeps the stored value)</span>
                <textarea className="input" rows={2} autoComplete="off" spellCheck={false} value={pairs} onChange={(e) => setPairs(e.target.value)} />
              </label>
              <label className="field">
                <span>Client ID</span>
                <input className="input" autoComplete="off" spellCheck={false} value={cid} onChange={(e) => setCid(e.target.value)} />
              </label>
              <label className="field">
                <span>Client secret{s?.client_id ? " (empty = keep the stored one)" : ""}</span>
                <input className="input" type="password" autoComplete="off" value={secret} onChange={(e) => setSecret(e.target.value)} />
              </label>
            </details>
          </>
        ) : (
          <>
            <label className="field">
              <span>Command</span>
              <input className="input" autoComplete="off" value={form.command} placeholder="npx" onChange={(e) => setForm({ ...form, command: e.target.value })} />
            </label>
            <label className="field">
              <span>Arguments (one per line)</span>
              <textarea className="input" rows={3} value={args} placeholder={"-y\n@modelcontextprotocol/server-everything"} onChange={(e) => setArgs(e.target.value)} />
            </label>
            <label className="field">
              <span>Environment (NAME=value per line; NAME= keeps the stored value)</span>
              <textarea className="input" rows={2} autoComplete="off" spellCheck={false} value={pairs} onChange={(e) => setPairs(e.target.value)} />
            </label>
            <p className="muted small">It runs on this computer with your account's rights. Add only programs you trust.</p>
          </>
        )}
      </div>
      {error && <div className="error small">{error}</div>}
      <div className="modal-actions">
        <button className="btn" onClick={onClose}>
          Cancel
        </button>
        <button className="btn primary" disabled={!form.name.trim() || !(http ? form.url : form.command).trim()} onClick={() => void save()}>
          {s ? "Save" : "Add"}
        </button>
      </div>
    </Modal>
  );
}

function ImportDialog({ onClose, onDone, onError }: { onClose: () => void; onDone: () => void; onError: (m: string) => void }) {
  const [scan, setScan] = useState<{ token: string; found: McpFound[] } | null>(null);
  const [picked, setPicked] = useState<Set<number>>(new Set());
  useEffect(() => {
    api.mcpImportScan(null).then(setScan, (e) => {
      onError(errText(e));
      onClose();
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  return (
    <Modal title="Import from Claude Code" onClose={onClose}>
      {!scan ? (
        <p className="muted">Looking…</p>
      ) : scan.found.length === 0 ? (
        <p className="muted">No connectors found in Claude Code on this computer.</p>
      ) : (
        <>
          {scan.found.map((f, i) => (
            <label className="check mcp-tool" key={i}>
              <input
                type="checkbox"
                checked={picked.has(i)}
                onChange={(e) => {
                  const p = new Set(picked);
                  if (e.target.checked) p.add(i);
                  else p.delete(i);
                  setPicked(p);
                }}
              />
              <span className="mcp-tool-name">{f.name}</span>
              <span className="muted small mcp-detail">
                {f.scope} · {f.detail}
              </span>
            </label>
          ))}
          <p className="muted small">Added ones start switched off: turn each on when you want the AI to use it. Their keys and settings are copied into PhDeskAI.</p>
        </>
      )}
      <div className="modal-actions">
        <button className="btn" onClick={onClose}>
          Cancel
        </button>
        <button
          className="btn primary"
          disabled={!scan || picked.size === 0}
          onClick={() =>
            void api
              .mcpImportPick(scan!.token, [...picked])
              .then(() => {
                onDone();
                onClose();
              })
              .catch((e) => onError(errText(e)))
          }
        >
          Add {picked.size || ""}
        </button>
      </div>
    </Modal>
  );
}
