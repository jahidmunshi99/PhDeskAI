import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { Globe } from "lucide-react";
import { api, errText } from "../lib/api";
import type { ChromeState } from "../lib/types";

/** Settings › Chrome: the link to the "BHAI for Chrome" extension. */
export function ChromeSection({ value, onChange }: { value: "builtin" | "chrome"; onChange: (v: "builtin" | "chrome") => void }) {
  const [st, setSt] = useState<ChromeState | null>(null);
  const [setup, setSetup] = useState<{ browsers: string[]; extension_dir: string; extension_id: string } | null>(null);
  const [err, setErr] = useState("");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    api.chromeState().then(setSt).catch(() => {});
    const un = listen<ChromeState>("chrome-state", (e) => setSt(e.payload));
    return () => void un.then((f) => f());
  }, []);

  return (
    <div className="chrome-box">
      <div className="seg">
        <button className={value === "builtin" ? "on" : ""} onClick={() => onChange("builtin")}>
          BHAI's own browser
        </button>
        <button className={value === "chrome" ? "on" : ""} onClick={() => onChange("chrome")}>
          Your Chrome
        </button>
      </div>
      <p className="muted small">
        {value === "chrome"
          ? "The AI works in a blue “BHAI” tab group in your Chrome, with your sign-ins. It never reads your other tabs. New sites, clicks and typing still ask you first; press Cancel on Chrome's “debugging this browser” bar to stop it at any time."
          : "The AI uses the browser panel inside BHAI (its own sign-ins, separate from your browsers)."}
      </p>
      <div className="chrome-status">
        <Globe size={16} />
        <span className="grow min0">
          {st?.connected ? (
            <>
              <span className="dot-on" /> Connected to {st.browser}
              {st.version && <span className="muted"> · extension {st.version}</span>}
            </>
          ) : (
            <span className="muted">Chrome extension not connected</span>
          )}
        </span>
        <button
          className="btn sm"
          disabled={busy}
          onClick={() => {
            setBusy(true);
            setErr("");
            api
              .chromeSetup()
              .then(setSetup)
              .catch((e) => setErr(errText(e)))
              .finally(() => setBusy(false));
          }}
        >
          {st?.connected ? "Set up again" : "Set up Chrome…"}
        </button>
      </div>
      {err && <p className="error small">{err}</p>}
      {setup && !st?.connected && (
        <ol className="small chrome-steps">
          <li>BHAI is registered with: {setup.browsers.join(", ")}.</li>
          <li>
            In Chrome open <code>chrome://extensions</code> and turn on <b>Developer mode</b> (top right).
          </li>
          <li>
            Click <b>Load unpacked</b>, press <b>⇧⌘G</b>, paste <code className="selectable">{setup.extension_dir}</code> and click <b>Select</b>.
          </li>
          <li>This box turns to “Connected” within half a minute.</li>
        </ol>
      )}
    </div>
  );
}
