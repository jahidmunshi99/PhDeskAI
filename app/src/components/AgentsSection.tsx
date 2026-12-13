import { useEffect, useState } from "react";
import { Copy, Download, LogIn, RefreshCw } from "lucide-react";
import { api, errText } from "../lib/api";
import type { AgentsView } from "../lib/types";
import { PickerChoice } from "./PickerChoice";

/** Settings › Other AIs: each AI's install + sign-in state, a sign-in button, and "Show in model list". */
export function AgentsSection({ onSignIn, onInstall, pickerOnly, onPickerOnly }: { onSignIn: (id: string) => void; onInstall: (id: string) => void; pickerOnly: Record<string, string[]>; onPickerOnly: (id: string, ids: string[] | null) => void }) {
  const [view, setView] = useState<AgentsView | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [copied, setCopied] = useState("");

  function refresh() {
    setBusy(true);
    setError("");
    api
      .agentsStatus()
      .then(setView)
      .catch((e) => setError(errText(e)))
      .finally(() => setBusy(false));
  }
  useEffect(refresh, []);

  return (
    <div className="agents-section">
      <p className="muted small">
        Use them as a chat's model (the model menu) or with <code>/claude …</code>, <code>/codex …</code> and <code>/gemini …</code>. They use your own subscription.
      </p>
      {!view && busy && <p className="muted small">Checking…</p>}
      {view?.agents.map((a) => {
        const shown = !view.hidden.includes(a.id);
        return (
          <div key={a.id} className="agent-row">
            <div className="agent-head">
              <span className={`dot ${a.signed_in ? "ok" : a.installed ? "warn" : ""}`} aria-hidden />
              <strong>{a.name}</strong>
              <span className="muted small agent-state">
                {!a.installed ? "Not installed" : a.signed_in ? `Signed in${a.method ? ` · ${a.method}` : ""}` : "Not signed in"}
                {a.version ? ` · ${a.version}` : ""}
              </span>
            </div>
            {a.installed && a.path && (
              <div className="muted small agent-path" title={a.path}>
                {a.path}
                {a.signed_in && a.expires ? ` · sign-in valid until ${new Date(a.expires).toLocaleDateString()}` : ""}
              </div>
            )}
            {a.error && <div className="warn small">{a.error}</div>}
            {!a.installed && !a.install && <div className="muted small">No official installer for this system yet.</div>}
            {!a.installed && a.install && (
              <div className="agent-install">
                <code>{a.install}</code>
                <button className="btn sm" onClick={() => onInstall(a.id)} title="Opens PhDeskAI's terminal, runs the official installer, then its sign-in">
                  <Download size={14} /> Install
                </button>
                <button
                  className="btn sm"
                  onClick={() =>
                    void navigator.clipboard.writeText(a.install).then(() => {
                      setCopied(a.id);
                      setTimeout(() => setCopied(""), 1500);
                    })
                  }
                >
                  <Copy size={14} /> {copied === a.id ? "Copied" : "Copy"}
                </button>
                <span className="muted small">Install runs it in PhDeskAI's terminal and then signs you in; Refresh here afterwards.</span>
              </div>
            )}
            {a.installed && !a.signed_in && (
              <button className="btn sm" onClick={() => onSignIn(a.id)} title={`Opens PhDeskAI's terminal and runs: ${a.login}`}>
                <LogIn size={14} /> Sign in…
              </button>
            )}
            {a.installed && a.signed_in && (
              <label className="check small">
                <input
                  type="checkbox"
                  checked={shown}
                  onChange={(e) =>
                    void api
                      .agentSetShown(a.id, e.target.checked)
                      .then((hidden) => setView({ ...view, hidden }))
                      .catch((x) => setError(errText(x)))
                  }
                />
                Show in model list
              </label>
            )}
            {a.installed && a.signed_in && shown && a.models.length > 0 && (
              <PickerChoice items={a.models.map((m) => ({ id: m.id, label: m.id }))} only={pickerOnly[a.id] ?? null} onChange={(ids) => onPickerOnly(a.id, ids)} />
            )}
          </div>
        );
      })}
      <button className="btn sm" disabled={busy} onClick={refresh}>
        <RefreshCw size={14} /> {busy ? "Checking…" : "Refresh"}
      </button>
      {error && <div className="error small">{error}</div>}
    </div>
  );
}
