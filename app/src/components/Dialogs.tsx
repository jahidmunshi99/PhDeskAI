import { VoiceLearned } from "./VoiceLearned";
import { AgentsSection } from "./AgentsSection";
import { useEffect, useState, type ReactNode } from "react";
import { ChevronDown, ChevronRight, Cpu, Download, FilePlus2, Gauge, Server, X } from "lucide-react";
import { UpdatesSection } from "./Updates";
import { ChromeSection } from "./ChromeSection";
import { MacControlSection } from "./MacControlSection";
import { listen } from "@tauri-apps/api/event";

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
import { api, errText } from "../lib/api";
import type { ChatMeta, EngineStatus, LocalModel, ModelInfo, Project, SettingsUpdate, SettingsView, Tune } from "../lib/types";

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
      <p>{text}</p>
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

export function SettingsDialog({ initial, dataDir, version, onSaved, onClose, onModels, onAgentSignIn }: { initial: SettingsView; dataDir: string; version: string; onSaved: (s: SettingsView) => void; onClose: () => void; onModels: () => void; onAgentSignIn: (id: string) => void }) {
  const [s, setS] = useState(initial);
  const [key, setKey] = useState("");
  const [clearKey, setClearKey] = useState(false);
  const [brave, setBrave] = useState("");
  const [clearBrave, setClearBrave] = useState(false);
  const [models, setModels] = useState<ModelInfo[] | null>(null);
  const [probe, setProbe] = useState<string>("");
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);

  // `from` = what to save (the form by default); `keyToo` = also the API key typed in the form.
  const update = (from: SettingsView = s, keyToo = true): SettingsUpdate => {
    const s = from;
    return {
    base_url: s.base_url,
    model: s.model,
    api_key: !keyToo ? null : clearKey ? "" : key.trim() ? key.trim() : null,
    context_override: s.context_override,
    max_output_tokens: s.max_output_tokens,
    temperature: s.temperature,
    max_steps: s.max_steps,
    command_timeout_secs: s.command_timeout_secs,
    theme: s.theme,
    default_mode: s.default_mode,
    auto_compact: s.auto_compact,
    suggest_next: s.suggest_next,
    engine: s.engine,
    local_model: s.local_model,
    engine_ctx: s.engine_ctx,
    idle_unload_mins: s.idle_unload_mins,
    engine_mtp: s.engine_mtp,
    ai_browser: s.ai_browser,
    brave_key: !keyToo ? null : clearBrave ? "" : brave.trim() ? brave.trim() : null,
    voice_lang: s.voice_lang,
  };
  };

  const [tune, setTune] = useState<{ running: boolean; tune: Tune | null } | null>(null);
  const [advanced, setAdvanced] = useState(false);
  useEffect(() => {
    const load = () => api.tuneStatus().then(setTune).catch(() => {});
    load();
    const un = listen<boolean>("tune-status", () => void load());
    return () => {
      void un.then((f) => f());
    };
  }, []);
  async function tuneNow() {
    setError("");
    try {
      // Tune what is on screen: save first.
      onSaved(await api.saveSettings(update()));
      setTune({ running: true, tune: tune?.tune ?? null });
      await api.tuneModel();
    } catch (e) {
      setError(errText(e));
    } finally {
      setTune(await api.tuneStatus());
    }
  }

  const [local, setLocal] = useState<LocalModel[] | null>(null);
  const [engine, setEngine] = useState<EngineStatus | null>(null);
  useEffect(() => {
    api.listLocalModels().then(setLocal).catch(() => setLocal([]));
    api.engineStatus().then(setEngine).catch(() => {});
    const un = listen<EngineStatus>("engine-status", (e) => setEngine(e.payload));
    return () => {
      void un.then((f) => f());
    };
  }, []);
  async function unload() {
    try {
      await api.unloadModel();
    } catch (e) {
      setError(errText(e));
    }
  }

  async function test() {
    setProbe("Checking…");
    setError("");
    try {
      // Save the address first so the check talks to what is on screen.
      const saved = await api.saveSettings(update());
      onSaved(saved);
      const list = await api.listModels();
      setModels(list);
      const m = list.find((x) => x.id === s.model) ?? list[0];
      setProbe(
        list.length
          ? `Connected · ${list.length} model(s)${m ? ` · ${m.id}: ${m.context_length ? `${(m.context_length / 1024).toFixed(0)}K context` : "context unknown"}, ${m.vision === false ? "text only" : m.vision ? "sees images" : "images unknown"}` : ""}`
          : "Connected, but the server lists no models.",
      );
    } catch (e) {
      setProbe("");
      setError(errText(e));
    }
  }

  useEffect(() => {
    api.listModels().then(setModels).catch(() => setModels([]));
  }, []);

  async function save() {
    setSaving(true);
    setError("");
    try {
      const saved = await api.saveSettings(update());
      onSaved(saved);
      onClose();
    } catch (e) {
      setError(errText(e));
    } finally {
      setSaving(false);
    }
  }

  const num = (v: string) => (v.trim() === "" ? 0 : Math.max(0, Math.floor(Number(v)) || 0));

  return (
    <Modal title="Settings" onClose={onClose} wide>
      <div className="form">
        <h3>Model</h3>
        <div className="seg" role="radiogroup" aria-label="Engine">
          <button className={s.engine === "builtin" ? "on" : ""} onClick={() => setS({ ...s, engine: "builtin" })}>
            <Cpu size={15} /> Built-in (runs here)
          </button>
          <button className={s.engine === "external" ? "on" : ""} onClick={() => setS({ ...s, engine: "external" })}>
            <Server size={15} /> External server
          </button>
        </div>
        {s.engine === "builtin" ? (
          <>
            <label className="field">
              <span>Model file</span>
              <select className="input" value={s.local_model} onChange={(e) => setS({ ...s, local_model: e.target.value })}>
                <option value="">{local?.length ? `First model found (${local[0]!.name})` : "No model found yet"}</option>
                {local?.map((m) => (
                  <option key={m.path} value={m.path}>
                    {m.name} · {gb(m.size_bytes)}
                    {m.parts > 1 ? ` (${m.parts} parts)` : ""}
                    {m.mmproj ? " · images" : ""}
                  </option>
                ))}
              </select>
              <div className="row engine-row">
                <small className="muted grow">Models in {dataDir}/models are found on their own.</small>
                <button
                  className="btn sm"
                  onClick={async () => {
                    try {
                      const m = await api.pickModelFile();
                      if (m) {
                        setLocal((l) => [m, ...(l ?? []).filter((x) => x.path !== m.path)]);
                        setS({ ...s, local_model: m.path });
                      }
                    } catch (e) {
                      setError(errText(e));
                    }
                  }}
                >
                  <FilePlus2 size={14} /> Add model file…
                </button>
                <button className="btn sm" onClick={onModels}>
                  <Download size={14} /> Download models…
                </button>
              </div>
            </label>
            <div className="grid2">
              <label className="field">
                <span>Context length (0 = sized to your memory)</span>
                <input className="input" inputMode="numeric" value={s.engine_ctx || ""} placeholder="0" onChange={(e) => setS({ ...s, engine_ctx: num(e.target.value) })} />
              </label>
              <label className="field">
                <span>Unload after idle (minutes)</span>
                <input className="input" inputMode="numeric" value={s.idle_unload_mins} onChange={(e) => setS({ ...s, idle_unload_mins: Math.max(1, num(e.target.value)) })} />
              </label>
            </div>
            <div className="row engine-row">
              <Gauge size={15} className="ico-folder" />
              <span className="small grow">
                {tune?.running
                  ? "Measuring the fastest setup for this model on your computer… (about a minute)"
                  : tune?.tune
                    ? `Auto-tuned: ${tune.tune.tps.toFixed(0)} tokens/s${tune.tune.mtp ? ` with speed-up (${tune.tune.base_tps.toFixed(0)} without)` : ""} · ${tune.tune.prompt_tps ? `reads ${tune.tune.prompt_tps.toFixed(0)} tokens/s${tune.tune.ubatch ? ` (batch ${tune.tune.ubatch}; ${(tune.tune.base_prompt_tps ?? 0).toFixed(0)} at default)` : ""} · ` : ""}${tune.tune.ngram ? `rewrites files at ${(tune.tune.edit_tps ?? 0).toFixed(0)} tokens/s (${(tune.tune.base_edit_tps ?? 0).toFixed(0)} without) · ` : ""}${Math.round(tune.tune.ctx / 1024)}K context`
                    : "Not tuned yet: using safe defaults."}
              </span>
              <button className="btn sm" disabled={!!tune?.running} onClick={() => void tuneNow()}>
                {tune?.tune ? "Re-tune" : "Tune now"}
              </button>
            </div>
            <button className="link-btn" onClick={() => setAdvanced(!advanced)} aria-expanded={advanced}>
              {advanced ? <ChevronDown size={14} /> : <ChevronRight size={14} />} Advanced
            </button>
            {advanced && (
              <label className="field">
                <span>Speed-up (the model's own draft head)</span>
                <select className="input" value={s.engine_mtp} onChange={(e) => setS({ ...s, engine_mtp: e.target.value as "auto" | "on" | "off" })}>
                  <option value="auto">Auto: what auto-tune measured</option>
                  <option value="on">Always on</option>
                  <option value="off">Off</option>
                </select>
              </label>
            )}
            <div className="row engine-row">
              <span className={`dot ${engine?.state === "ready" ? "ok" : engine?.state === "failed" ? "bad" : engine?.state === "loading" ? "live" : ""}`} />
              <span className="small grow">{engineText(engine)}</span>
              <button className="btn sm" disabled={engine?.state !== "ready"} onClick={() => void unload()}>
                Unload now
              </button>
            </div>
          </>
        ) : (
          <>
        <label className="field">
          <span>Server address (OpenAI-compatible)</span>
          <div className="row">
            <input className="input grow" value={s.base_url} onChange={(e) => setS({ ...s, base_url: e.target.value })} placeholder="http://127.0.0.1:8000/v1" />
            <button className="btn" onClick={() => void test()}>
              Test
            </button>
          </div>
          <small className="muted">LM Studio: http://127.0.0.1:1234/v1 · Ollama: http://127.0.0.1:11434/v1</small>
        </label>
        {probe && <div className="ok small">{probe}</div>}
        <label className="field">
          <span>Model</span>
          <select className="input" value={s.model} onChange={(e) => setS({ ...s, model: e.target.value })}>
            <option value="">First model the server lists</option>
            {models?.map((m) => (
              <option key={m.id} value={m.id}>
                {m.id}
              </option>
            ))}
            {s.model && !models?.some((m) => m.id === s.model) && <option value={s.model}>{s.model}</option>}
          </select>
        </label>
        <label className="field">
          <span>API key {s.has_api_key && !clearKey ? <em className="muted">(one is stored)</em> : null}</span>
          <input className="input" type="password" autoComplete="off" value={key} placeholder={s.has_api_key ? "Leave empty to keep the stored key" : "Only if your server needs one"} onChange={(e) => setKey(e.target.value)} />
          {s.has_api_key && (
            <label className="check">
              <input type="checkbox" checked={clearKey} onChange={(e) => setClearKey(e.target.checked)} /> Delete the stored key
            </label>
          )}
        </label>
          </>
        )}

        <h3>Answers</h3>
        <div className="grid2">
          {s.engine === "external" && (
            <label className="field">
              <span>Context length (0 = ask the server)</span>
              <input className="input" inputMode="numeric" value={s.context_override || ""} placeholder="0" onChange={(e) => setS({ ...s, context_override: num(e.target.value) })} />
            </label>
          )}
          <label className="field">
            <span>Max answer tokens (0 = automatic)</span>
            <input className="input" inputMode="numeric" value={s.max_output_tokens || ""} placeholder="0" onChange={(e) => setS({ ...s, max_output_tokens: num(e.target.value) })} />
          </label>
          <label className="field">
            <span>Temperature (empty = model default)</span>
            <input
              className="input"
              inputMode="decimal"
              value={s.temperature ?? ""}
              placeholder="default"
              onChange={(e) => {
                const v = e.target.value.trim();
                setS({ ...s, temperature: v === "" ? null : Math.min(2, Math.max(0, Number(v) || 0)) });
              }}
            />
          </label>
          <label className="field">
            <span>Max agent steps per message</span>
            <input className="input" inputMode="numeric" value={s.max_steps} onChange={(e) => setS({ ...s, max_steps: Math.max(1, num(e.target.value)) })} />
          </label>
          <label className="field">
            <span>Command timeout (seconds)</span>
            <input className="input" inputMode="numeric" value={s.command_timeout_secs} onChange={(e) => setS({ ...s, command_timeout_secs: Math.max(5, num(e.target.value)) })} />
          </label>
          <label className="field">
            <span>New project chats start in</span>
            <select className="input" value={s.default_mode} onChange={(e) => setS({ ...s, default_mode: e.target.value as "chat" | "work" })}>
              <option value="work">Work mode (can edit, with approval)</option>
              <option value="chat">Chat mode (read-only)</option>
            </select>
          </label>
        </div>
        <label className="check" style={{ marginTop: 10 }}>
          <input type="checkbox" checked={s.auto_compact} onChange={(e) => setS({ ...s, auto_compact: e.target.checked })} />
          Auto-compact: when a chat nears the context limit, summarise older messages automatically
        </label>
        <label className="check" style={{ marginTop: 10 }}>
          <input type="checkbox" checked={s.suggest_next} onChange={(e) => setS({ ...s, suggest_next: e.target.checked })} />
          Suggest my next message: after an answer, show a likely next message in the box (Tab takes it)
        </label>

        <h3>Appearance</h3>
        <div className="seg">
          {(["system", "light", "dark"] as const).map((t) => (
            <button
              key={t}
              className={s.theme === t ? "on" : ""}
              onClick={() => {
                // Applies at once: saved on its own (the rest of the form still waits for Save).
                setS({ ...s, theme: t });
                api
                  .saveSettings({ ...update(initial, false), theme: t })
                  .then(onSaved)
                  .catch((e) => setError(errText(e)));
              }}
            >
              {t === "system" ? "Match system" : t === "light" ? "Light" : "Dark"}
            </button>
          ))}
        </div>
        <h3>Other AIs (Claude Code, Codex, Gemini)</h3>
        <AgentsSection onSignIn={onAgentSignIn} />
        <h3>Voice</h3>
        <div className="seg" role="radiogroup" aria-label="Voice language">
          {([["auto", "Auto (English / বাংলা)"], ["en", "English"], ["bn", "বাংলা"], ["any", "Any language"]] as const).map(([v, label]) => (
            <button key={v} type="button" role="radio" aria-checked={s.voice_lang === v} className={s.voice_lang === v ? "on" : ""} onClick={() => setS({ ...s, voice_lang: v })}>
              {label}
            </button>
          ))}
        </div>
        <p className="muted small">The language you speak into the mic. Auto writes English, or Bangla when it hears Bangla. Any language: Whisper decides (Hindi and others).</p>
        <VoiceLearned onError={setError} />
        <h3>Internet</h3>
        <p className="muted small">
          The AI searches the web and reads pages directly, without a browser. Each new site asks once per chat. Searches use DuckDuckGo
          (no account); for more reliable search, add a free Brave Search API key from api-dashboard.search.brave.com.
        </p>
        <label className="field">
          <span>Brave Search API key {s.has_brave_key && !clearBrave ? <em className="muted">(one is stored, Brave is used)</em> : null}</span>
          <input className="input" type="password" autoComplete="off" value={brave} placeholder={s.has_brave_key ? "Leave empty to keep the stored key" : "Optional"} onChange={(e) => setBrave(e.target.value)} />
          {s.has_brave_key && (
            <label className="check">
              <input type="checkbox" checked={clearBrave} onChange={(e) => setClearBrave(e.target.checked)} /> Delete the stored key (back to DuckDuckGo)
            </label>
          )}
        </label>
        <h3>AI browser</h3>
        <ChromeSection value={s.ai_browser} onChange={(v) => setS({ ...s, ai_browser: v })} />
        <h3>Mac app control</h3>
        <MacControlSection />
        <h3>Updates</h3>
        <UpdatesSection />
        <p className="muted small">
          BHAI {version} · Data folder: <code>{dataDir}</code>
        </p>
        {error && <div className="error small">{error}</div>}
      </div>
      <div className="modal-actions">
        <button className="btn" onClick={onClose}>
          Cancel
        </button>
        <button className="btn primary" disabled={saving} onClick={() => void save()}>
          Save
        </button>
      </div>
    </Modal>
  );
}
