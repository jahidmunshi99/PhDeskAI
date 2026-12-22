import { useEffect, useRef, useState, type ReactNode } from "react";
import { listen } from "@tauri-apps/api/event";
import { Blocks, ChevronDown, ChevronRight, Cpu, Download, FilePlus2, Gauge, Globe, Mail, Puzzle, Settings2, ShieldCheck, X, type LucideIcon } from "lucide-react";
import { api, errText } from "../lib/api";
import { setVoiceOn, voiceOn } from "../lib/voice";
import type { EngineStatus, LocalModel, SettingsUpdate, SettingsView, Tune } from "../lib/types";
import { AgentsSection } from "./AgentsSection";
import { BackupSection } from "./BackupSection";
import { ChromeSection } from "./ChromeSection";
import { ConnectionsSection } from "./ConnectionsSection";
import { Switch } from "./ConnectorTile";
import { engineText, gb } from "./Dialogs";
import { appControlTitle, MacControlSection } from "./MacControlSection";
import { MailSection } from "./MailSection";
import { PickerChoice } from "./PickerChoice";
import { PicturesSection } from "./PicturesSection";
import { PluginsSection } from "./PluginsSection";
import { UpdatesSection } from "./Updates";
import { VoiceLearned } from "./VoiceLearned";
import { WebAlways } from "./WebAlways";

export type SettingsTab = "general" | "models" | "connectors" | "plugins" | "mail" | "browser" | "privacy" | "updates";

const TABS: { key: SettingsTab; name: string; icon: LucideIcon }[] = [
  { key: "general", name: "General", icon: Settings2 },
  { key: "models", name: "Models", icon: Cpu },
  { key: "connectors", name: "Connectors", icon: Blocks },
  { key: "plugins", name: "Plugins", icon: Puzzle },
  { key: "mail", name: "Mail", icon: Mail },
  { key: "browser", name: "Browser and apps", icon: Globe },
  { key: "privacy", name: "Privacy and backup", icon: ShieldCheck },
  { key: "updates", name: "Updates", icon: Download },
];

/** What the user typed and has not saved yet. App keeps it, so closing Settings does not lose it. */
export interface SettingsEdits {
  changed: Partial<SettingsView>;
  brave: string;
  clearBrave: boolean;
}
export const NO_EDITS: SettingsEdits = { changed: {}, brave: "", clearBrave: false };

interface Props {
  settings: SettingsView;
  edits: SettingsEdits;
  onEdits: (e: SettingsEdits) => void;
  tab: SettingsTab;
  onTab: (t: SettingsTab) => void;
  onClose: () => void;
  dataDir: string;
  version: string;
  onSaved: (s: SettingsView) => void;
  /** What the Connectors section shows. */
  connectors: ReactNode;
  onShortcuts: () => void;
  onModels: () => void;
  onAgentSignIn: (id: string) => void;
  onAgentInstall: (id: string) => void;
}

/** One line of General: what it is, and its switch or button. `children` (its details) show under it. */
function Row({ title, hint, control, children }: { title: string; hint: string; control: ReactNode; children?: ReactNode }) {
  return (
    <div className="set-row-wrap">
      <div className="set-row">
        <div className="grow">
          <div className="set-row-title">{title}</div>
          <div className="muted small">{hint}</div>
        </div>
        {control}
      </div>
      {children && <div className="set-row-more">{children}</div>}
    </div>
  );
}

/** Settings, over the window: sections on the left, the picked one on the right. Switches count at once; what is
 *  typed waits for Save. */
export function SettingsDialog({ settings, edits, onEdits, tab, onTab, onClose, dataDir, version, onSaved, connectors, onShortcuts, onModels, onAgentSignIn, onAgentInstall }: Props) {
  const s: SettingsView = { ...settings, ...edits.changed };
  const { brave, clearBrave } = edits;
  const setS = (next: SettingsView) => {
    const changed = Object.fromEntries(Object.entries(next).filter(([k, v]) => k !== "picker_only" && v !== settings[k as keyof SettingsView])) as Partial<SettingsView>;
    onEdits({ ...edits, changed });
  };
  const setBrave = (v: string) => onEdits({ ...edits, brave: v });
  const setClearBrave = (v: boolean) => onEdits({ ...edits, clearBrave: v });
  const reset = () => onEdits(NO_EDITS);
  const dirty = Object.keys(edits.changed).length > 0 || !!brave.trim() || clearBrave;
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);
  const [more, setMore] = useState<string | null>(null);
  const [mic, setMic] = useState(voiceOn);

  // `from` = what to save (the form by default); `keyToo` = also the search key typed in the form.
  const update = (from: SettingsView = s, keyToo = true): SettingsUpdate => {
    const s = from;
    return {
    base_url: s.base_url,
    model: s.model,
    // The old single server's key moved into Settings › API connections (0.2.8); never changed here.
    api_key: null,
    context_override: s.context_override,
    max_output_tokens: s.max_output_tokens,
    temperature: s.temperature,
    max_steps: s.max_steps,
    command_timeout_secs: s.command_timeout_secs,
    theme: s.theme,
    default_mode: s.default_mode,
    auto_compact: s.auto_compact,
    api_compact_at: s.api_compact_at,
    suggest_next: s.suggest_next,
    handoff_ask: s.handoff_ask,
    web_access: s.web_access,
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

  const [tune, setTune] = useState<{ running: boolean; outdated?: boolean; tune: Tune | null } | null>(null);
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
      reset();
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

  async function save() {
    setSaving(true);
    setError("");
    try {
      onSaved(await api.saveSettings(update()));
      reset();
    } catch (e) {
      setError(errText(e));
    } finally {
      setSaving(false);
    }
  }

  /** Counts at once, on its own: what is typed elsewhere on the page still waits for Save. */
  async function now(patch: Partial<SettingsView>) {
    setError("");
    try {
      onSaved(await api.saveSettings(update({ ...settings, ...patch }, false)));
    } catch (e) {
      setError(errText(e));
    }
  }

  async function pickerOnly(provider: string, ids: string[] | null) {
    try {
      onSaved(await api.setPickerOnly(provider, ids));
    } catch (e) {
      setError(errText(e));
    }
  }

  const box = useRef<HTMLDivElement>(null);
  // Focus comes in, and goes back to where it was.
  useEffect(() => {
    const before = document.activeElement as HTMLElement | null;
    box.current?.focus();
    return () => before?.focus?.();
  }, []);
  // Esc closes it, unless something opened over it (a dialog, a menu) takes that Esc.
  useEffect(() => {
    const k = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      const top = [...document.querySelectorAll('[aria-modal="true"]')].pop();
      if (top !== box.current || document.querySelector(".pop-menu")) return;
      e.preventDefault();
      e.stopPropagation(); // must not also stop the answer
      onClose();
    };
    window.addEventListener("keydown", k, true);
    return () => window.removeEventListener("keydown", k, true);
  }, [onClose]);
  /** Tab stays inside. */
  const keepFocus = (e: React.KeyboardEvent) => {
    if (e.key !== "Tab" || !box.current) return;
    const all = [...box.current.querySelectorAll<HTMLElement>("button, input, select, textarea, a[href], [tabindex='0']")].filter((x) => !x.matches(":disabled") && x.offsetParent !== null);
    const first = all[0];
    const last = all[all.length - 1];
    const at = document.activeElement;
    if (e.shiftKey && (at === first || at === box.current)) {
      e.preventDefault();
      last?.focus();
    } else if (!e.shiftKey && at === last) {
      e.preventDefault();
      first?.focus();
    }
  };
  const title = TABS.find((t) => t.key === tab)?.name;

  const num = (v: string) => (v.trim() === "" ? 0 : Math.max(0, Math.floor(Number(v)) || 0));
  const edit = (key: string, name: string) => (
    <button className="btn" aria-expanded={more === key} aria-label={`${more === key ? "Close" : "Edit"} ${name}`} onClick={() => setMore(more === key ? null : key)}>
      {more === key ? "Close" : "Edit"}
    </button>
  );

  return (
    <div className="modal-backdrop" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div ref={box} tabIndex={-1} className="settings-modal" role="dialog" aria-modal="true" aria-label="Settings" onKeyDown={keepFocus}>
        <nav className="settings-nav" aria-label="Settings sections">
          <strong className="settings-name">Settings</strong>
          {TABS.map((t) => (
            <button key={t.key} className={t.key === tab ? "active" : ""} aria-current={t.key === tab ? "page" : undefined} onClick={() => onTab(t.key)}>
              <t.icon size={16} /> {t.name}
            </button>
          ))}
        </nav>
        <section className="settings-main" aria-label={title}>
          <div className="settings-head">
            <h1>{title}</h1>
            <button className="icon-btn" aria-label="Close settings" onClick={onClose}>
              <X size={18} />
            </button>
          </div>
          <div className="settings-body form" key={tab}>
          {tab === "connectors" && connectors}
          {tab === "general" && (
            <>
              <Row
                title="Theme"
                hint="How PhDeskAI looks"
                control={
                  <div className="seg" role="radiogroup" aria-label="Theme">
                    {(["light", "dark", "system"] as const).map((t) => (
                      <button key={t} type="button" role="radio" aria-checked={settings.theme === t} className={settings.theme === t ? "on" : ""} onClick={() => void now({ theme: t })}>
                        {t === "system" ? "System" : t === "light" ? "Light" : "Dark"}
                      </button>
                    ))}
                  </div>
                }
              />
              <Row title="Answers" hint="Length, temperature, steps, compacting and suggestions" control={edit("answers", "Answers")}>
                {more === "answers" && (
                  <>
        <div className="grid2">
          <label className="field">
            <span>API connections: context length (0 = ask the server)</span>
            <input className="input" inputMode="numeric" value={s.context_override || ""} placeholder="0" onChange={(e) => setS({ ...s, context_override: num(e.target.value) })} />
          </label>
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
        <label className="field" style={{ marginTop: 10 }}>
          <span>API connections: compact a chat once it passes (tokens; 0 = only near the model's limit)</span>
          <input className="input" inputMode="numeric" disabled={!s.auto_compact} value={s.api_compact_at || ""} placeholder="0" onChange={(e) => setS({ ...s, api_compact_at: Math.max(0, Math.floor(Number(e.target.value.trim() || 0)) || 0) })} />
          <small className="muted">Paid APIs charge for the whole chat on every message; a smaller chat costs less. Default 100,000. “Compact now” in the context ring does it by hand.</small>
        </label>
        <label className="check" style={{ marginTop: 10 }}>
          <input type="checkbox" checked={s.suggest_next} onChange={(e) => setS({ ...s, suggest_next: e.target.checked })} />
          Suggest my next message: after an answer, show a likely next message in the box (Tab takes it)
        </label>
                  </>
                )}
              </Row>
              <Row
                title="Voice"
                hint="Speak instead of typing, on this computer"
                control={
                  <>
                    {mic && edit("voice", "Voice")}
                    <Switch
                      on={mic}
                      label="Voice"
                      onChange={(on) => {
                        setVoiceOn(on);
                        setMic(on);
                      }}
                    />
                  </>
                }
              >
                {mic && more === "voice" && (
                  <>
        <div className="seg" role="radiogroup" aria-label="Voice language">
          {([["auto", "Auto (English / বাংলা)"], ["en", "English"], ["bn", "বাংলা"], ["any", "Any language"]] as const).map(([v, label]) => (
            <button key={v} type="button" role="radio" aria-checked={s.voice_lang === v} className={s.voice_lang === v ? "on" : ""} onClick={() => setS({ ...s, voice_lang: v })}>
              {label}
            </button>
          ))}
        </div>
        <p className="muted small">The language you speak into the mic. Auto writes English, or Bangla when it hears Bangla. Any language: Whisper decides (Hindi and others).</p>
        <VoiceLearned onError={setError} />
                  </>
                )}
              </Row>
              <Row
                title="Internet"
                hint="Let the AI search the web and read pages, asking first"
                control={
                  <>
                    {settings.web_access && edit("internet", "Internet")}
                    <Switch on={settings.web_access} label="Internet" onChange={(on) => void now({ web_access: on })} />
                  </>
                }
              >
                {settings.web_access && more === "internet" && (
                  <>
        <p className="muted small">
          The AI searches the web and reads pages directly, without a browser. Each new site asks once per chat, unless you chose “Allow always” for it. Searches use DuckDuckGo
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
        <WebAlways onError={setError} />
                  </>
                )}
              </Row>
              <Row title="Handoff note" hint="Offer to update it after work that changed files (/handoff works either way)" control={<Switch on={settings.handoff_ask} label="Handoff note" onChange={(on) => void now({ handoff_ask: on })} />} />
              <Row
                title="Shortcuts"
                hint="See every keyboard shortcut and / command"
                control={
                  <button className="btn" onClick={onShortcuts}>
                    Show
                  </button>
                }
              />
            </>
          )}
          {tab === "models" && (
            <>
        <h2>Built-in model</h2>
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
                {!tune?.running && tune?.outdated && <span className="muted"> · Measured by an older PhDeskAI: newer speed options not tried yet.</span>}
              </span>
              <button className="btn sm" disabled={!!tune?.running} onClick={() => void tuneNow()} title={tune?.outdated ? "Takes about a minute; the model is loaded and stopped a few times" : undefined}>
                {tune?.outdated ? "Re-measure for the new speed options" : tune?.tune ? "Re-tune" : "Tune now"}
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
            <PickerChoice items={(local ?? []).map((m) => ({ id: m.path, label: m.name }))} only={s.picker_only?.builtin ?? null} prefer={s.local_model || undefined} onChange={(ids) => void pickerOnly("builtin", ids)} />
              <h2>API connections</h2>
              <ConnectionsSection />
              <h2>Other AIs (Claude Code, Codex, Gemini)</h2>
              <AgentsSection onSignIn={onAgentSignIn} onInstall={onAgentInstall} pickerOnly={s.picker_only ?? {}} onPickerOnly={(id, ids) => void pickerOnly(id, ids)} />
              <h2>Pictures</h2>
              <PicturesSection />
            </>
          )}
          {tab === "plugins" && (
            <>
              <PluginsSection onError={setError} />
            </>
          )}
          {tab === "mail" && (
            <>
              <MailSection onError={setError} />
            </>
          )}
          {tab === "browser" && (
            <>
              <h2>AI browser</h2>
              <ChromeSection value={settings.ai_browser} onChange={(v) => void now({ ai_browser: v })} />
              <h2>{appControlTitle}</h2>
              <MacControlSection />
            </>
          )}
          {tab === "privacy" && (
            <>
              <h2>Your data</h2>
              <p className="muted small">
                Chats, memory and settings stay in one folder on this computer: <code>{dataDir}</code>
              </p>
              <h2>Backup &amp; restore</h2>
              <BackupSection />
            </>
          )}
          {tab === "updates" && (
            <>
              <UpdatesSection />
              <p className="muted small">PhDeskAI {version}</p>
            </>
          )}
          {error && (
            <div className="error small" role="alert">
              {error}
            </div>
          )}
          {dirty && (
            <div className="save-bar">
              <span className="grow small">You have changes that are not saved.</span>
              <button className="btn" onClick={reset}>
                Discard
              </button>
              <button className="btn primary" disabled={saving} onClick={() => void save()}>
                Save
              </button>
            </div>
          )}
          </div>
        </section>
      </div>
    </div>
  );
}
