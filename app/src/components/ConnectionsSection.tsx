import { useEffect, useState } from "react";
import { Pencil, Plus, RefreshCw, Trash2 } from "lucide-react";
import { api, errText } from "../lib/api";
import type { ConnectionView } from "../lib/types";
import { PickerChoice } from "./PickerChoice";
import { Confirm } from "./Dialogs";
import { isChatModel } from "./ComposerBar";

/** Quick fills for the add form (the user still types the key). */
const PRESETS: { name: string; url: string }[] = [
  { name: "Groq", url: "https://api.groq.com/openai/v1" },
  { name: "OpenAI", url: "https://api.openai.com/v1" },
  { name: "Claude API", url: "https://api.anthropic.com/v1" },
  { name: "Gemini", url: "https://generativelanguage.googleapis.com/v1beta/openai" },
  { name: "Grok", url: "https://api.x.ai/v1" },
  { name: "OpenRouter", url: "https://openrouter.ai/api/v1" },
  { name: "DeepSeek", url: "https://api.deepseek.com/v1" },
  { name: "Mistral", url: "https://api.mistral.ai/v1" },
  { name: "LM Studio", url: "http://127.0.0.1:1234/v1" },
  { name: "Ollama", url: "http://127.0.0.1:11434/v1" },
  // Any other OpenAI-compatible server: an empty form to fill in.
  { name: "Custom", url: "" },
];

interface Draft {
  id: string | null;
  name: string;
  base_url: string;
  key: string;
  clearKey: boolean;
  has_api_key: boolean;
  enabled: boolean;
  default_model: string;
  only: string[] | null;
  models: string[];
  context: number;
}

const draftOf = (c: ConnectionView): Draft => ({ id: c.id, name: c.name, base_url: c.base_url, key: "", clearKey: false, has_api_key: c.has_api_key, enabled: c.enabled, default_model: c.default_model, only: c.show_all ? null : c.shown, models: c.models, context: c.context });
const EMPTY: Draft = { id: null, name: "", base_url: "", key: "", clearKey: false, has_api_key: false, enabled: true, default_model: "", only: null, models: [], context: 0 };

/** Settings › API connections: saved OpenAI-compatible servers, each offered in the model picker beside the built-in model. */
export function ConnectionsSection({ onChanged }: { onChanged?: () => void }) {
  const [list, setList] = useState<ConnectionView[] | null>(null);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const [info, setInfo] = useState<Record<string, string>>({});
  // window.confirm shows nothing in this webview (and answers yes): an in-app dialog asks instead.
  const [removing, setRemoving] = useState<ConnectionView | null>(null);

  useEffect(() => {
    api.listConnections().then(setList).catch((e) => setError(errText(e)));
  }, []);

  const changed = (l: ConnectionView[]) => {
    setList(l);
    onChanged?.();
  };

  async function check(id: string) {
    setBusy(id);
    setError("");
    try {
      const models = await api.checkConnection(id);
      setInfo((i) => ({ ...i, [id]: models.length ? `Connected · ${models.length} model(s)` : "Connected, but the server lists no models." }));
      changed(await api.listConnections());
    } catch (e) {
      setInfo((i) => ({ ...i, [id]: "" }));
      setError(errText(e));
    } finally {
      setBusy("");
    }
  }

  async function save(d: Draft) {
    setBusy("save");
    setError("");
    try {
      const before = new Set((list ?? []).map((c) => c.id));
      const l = await api.saveConnection({
        id: d.id,
        name: d.name,
        base_url: d.base_url,
        api_key: d.clearKey ? "" : d.key.trim() ? d.key.trim() : null,
        enabled: d.enabled,
        default_model: d.default_model,
        show_all: d.only === null,
        shown: d.only ?? [],
        context: d.context,
      });
      changed(l);
      setDraft(null);
      // A new connection (or one with a new address/key) lists its models right away.
      const id = d.id ?? l.find((c) => !before.has(c.id))?.id;
      if (id && (!d.id || d.key.trim() || !l.find((c) => c.id === id)?.models.length)) void check(id);
    } catch (e) {
      setError(errText(e));
    } finally {
      setBusy("");
    }
  }

  async function toggle(c: ConnectionView, on: boolean) {
    try {
      changed(await api.saveConnection({ id: c.id, name: c.name, base_url: c.base_url, api_key: null, enabled: on, default_model: c.default_model, show_all: c.show_all, shown: c.shown, context: c.context }));
    } catch (e) {
      setError(errText(e));
    }
  }

  async function remove(c: ConnectionView) {
    setRemoving(null);
    try {
      changed(await api.deleteConnection(c.id));
      if (draft?.id === c.id) setDraft(null);
    } catch (e) {
      setError(errText(e));
    }
  }

  const form = (d: Draft) => (
    <div className="conn-form">
      {!d.id && (
        <div className="conn-presets">
          {PRESETS.map((p) => (
            <button key={p.name} className="btn sm" onClick={() => setDraft({ ...d, name: p.url ? p.name : "", base_url: p.url })}>
              {p.name}
            </button>
          ))}
        </div>
      )}
      <div className="grid2">
        <label className="field">
          <span>Name</span>
          <input className="input" value={d.name} placeholder="e.g. Groq" onChange={(e) => setDraft({ ...d, name: e.target.value })} />
        </label>
        <label className="field">
          <span>Address (OpenAI-compatible base, usually ends in /v1)</span>
          <input className="input" value={d.base_url} placeholder="https://api.groq.com/openai/v1" onChange={(e) => setDraft({ ...d, base_url: e.target.value })} />
        </label>
      </div>
      <label className="field">
        <span>API key {d.has_api_key && !d.clearKey ? <em className="muted">(one is stored)</em> : null}</span>
        <input className="input" type="password" autoComplete="off" value={d.key} placeholder={d.has_api_key ? "Leave empty to keep the stored key" : "Only if the server needs one"} onChange={(e) => setDraft({ ...d, key: e.target.value })} />
        {d.has_api_key && (
          <label className="check">
            <input type="checkbox" checked={d.clearKey} onChange={(e) => setDraft({ ...d, clearKey: e.target.checked })} /> Delete the stored key
          </label>
        )}
      </label>
      <label className="field">
        <span>Default model</span>
        {d.models.length ? (
          <select className="input" value={d.default_model} onChange={(e) => setDraft({ ...d, default_model: e.target.value })}>
            <option value="">First model the server lists</option>
            {d.models.filter(isChatModel).map((m) => (
              <option key={m} value={m}>
                {m}
              </option>
            ))}
            {d.default_model && !d.models.includes(d.default_model) && <option value={d.default_model}>{d.default_model}</option>}
          </select>
        ) : (
          <input className="input" value={d.default_model} placeholder="Save, then Test to list the models (or type a model id)" onChange={(e) => setDraft({ ...d, default_model: e.target.value })} />
        )}
      </label>
      <label className="field">
        <span>Context length (0 = Settings › General › Answers, or what the server reports)</span>
        <input className="input" inputMode="numeric" value={d.context || ""} placeholder="0" onChange={(e) => setDraft({ ...d, context: Math.max(0, Math.floor(Number(e.target.value.trim() || 0)) || 0) })} />
        <small className="muted">Set by PhDeskAI itself when the server refuses a request as too large (e.g. Groq's free plan: 8,000 tokens for gpt-oss-120b).</small>
      </label>
      <PickerChoice items={d.models.filter(isChatModel).map((m) => ({ id: m, label: m }))} only={d.only} prefer={d.default_model} onChange={(only) => setDraft({ ...d, only })} />
      <div className="row conn-actions">
        <button className="btn primary sm" disabled={busy === "save" || !d.base_url.trim()} onClick={() => void save(d)}>
          {busy === "save" ? "Saving…" : "Save"}
        </button>
        <button className="btn sm" onClick={() => setDraft(null)}>
          Cancel
        </button>
      </div>
    </div>
  );

  return (
    <div className="agents-section">
      {removing && (
        <Confirm title="Remove connection" text={`Remove “${removing.name}” and its stored key? Chats that use it will need another model.`} action="Remove" danger onYes={() => void remove(removing)} onClose={() => setRemoving(null)} />
      )}
      <p className="muted small">
        Groq, OpenAI, the Claude API, Gemini, Grok, OpenRouter, DeepSeek, Mistral, LM Studio, Ollama or any OpenAI-compatible server. Every connection that is on shows in the model picker next to the built-in model; each chat picks its own. Keys are kept in PhDeskAI's private settings file and only sent to their own address.
      </p>
      {list?.map((c) =>
        draft?.id === c.id ? (
          <div key={c.id} className="agent-row">
            {form(draft)}
          </div>
        ) : (
          <div key={c.id} className="agent-row">
            <div className="agent-head conn-head">
              <span className={`dot ${c.enabled ? "ok" : ""}`} aria-hidden />
              <strong>{c.name}</strong>
              <span className="muted small agent-state">
                {c.models.length ? `${c.show_all ? c.models.length : c.shown.length} of ${c.models.length} model(s) shown` : "Models not listed yet"}
                {c.default_model ? ` · default ${c.default_model}` : ""}
                {c.context ? ` · ${c.context.toLocaleString()} tokens per request` : ""}
                {c.has_api_key ? "" : " · no key"}
              </span>
              <label className="check small conn-on">
                <input type="checkbox" checked={c.enabled} onChange={(e) => void toggle(c, e.target.checked)} /> On
              </label>
            </div>
            <div className="muted small agent-path" title={c.base_url}>
              {c.base_url}
            </div>
            {info[c.id] && <div className="ok small">{info[c.id]}</div>}
            <div className="row conn-actions">
              <button className="btn sm" onClick={() => setDraft(draftOf(c))}>
                <Pencil size={14} /> Edit
              </button>
              <button className="btn sm" disabled={busy === c.id} onClick={() => void check(c.id)}>
                <RefreshCw size={14} /> {busy === c.id ? "Checking…" : "Test"}
              </button>
              <button className="btn sm danger-text" onClick={() => setRemoving(c)}>
                <Trash2 size={14} /> Remove
              </button>
            </div>
          </div>
        ),
      )}
      {draft && draft.id === null ? (
        <div className="agent-row">{form(draft)}</div>
      ) : (
        <button className="btn sm" onClick={() => setDraft(EMPTY)}>
          <Plus size={14} /> Add connection
        </button>
      )}
      {error && <div className="error small">{error}</div>}
    </div>
  );
}
