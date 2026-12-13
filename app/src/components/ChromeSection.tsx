import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { Globe } from "lucide-react";
import { api, errText } from "../lib/api";
import { isMac, isWindows } from "../lib/platform";
import type { ChromeState } from "../lib/types";

/** Settings › Chrome: the link to the "PhDeskAI for Chrome" extension. */
export function ChromeSection({ value, onChange }: { value: "builtin" | "chrome"; onChange: (v: "builtin" | "chrome") => void }) {
  const [st, setSt] = useState<ChromeState | null>(null);
  const [setup, setSetup] = useState<{ browsers: string[]; extension_dir: string; extension_id: string; sandboxed: string[]; sandboxed_note: string } | null>(null);
  const [err, setErr] = useState("");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    api.chromeState().then(setSt).catch(() => {});
    const un = listen<ChromeState>("chrome-state", (e) => setSt(e.payload));
    return () => void un.then((f) => f());
  }, []);

  // Set up just now and the extension connected: that is what the user wanted, so pick Your Chrome.
  useEffect(() => {
    if (setup && st?.connected && value !== "chrome") onChange("chrome");
  }, [setup, st?.connected, value, onChange]);

  return (
    <div className="chrome-box">
      <div className="seg">
        <button className={value === "builtin" ? "on" : ""} onClick={() => onChange("builtin")}>
          PhDeskAI's own browser
        </button>
        <button className={value === "chrome" ? "on" : ""} onClick={() => onChange("chrome")}>
          Your Chrome
        </button>
      </div>
      <p className="muted small">
        {value === "chrome"
          ? "The AI starts in a blue “PhDeskAI” tab group in your Chrome, with your sign-ins. It never reads your other tabs. New sites, clicks, typing and scripts still ask you first; press Cancel on Chrome's “debugging this browser” bar to stop it at any time."
          : "The AI starts in the browser panel inside PhDeskAI (its own sign-ins, separate from your browsers)."}{" "}
        {st?.connected ? "Either way you can say “in my Chrome” or “in PhDeskAI's browser” in a chat to pick the other one." : ""}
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
      {setup && setup.sandboxed.length > 0 && (
        <p className="error small">
          Not usable: {setup.sandboxed.join(", ")}. {setup.sandboxed_note}
        </p>
      )}
      {setup && !st?.connected && (
        <ol className="small chrome-steps">
          <li>PhDeskAI is registered with: {setup.browsers.join(", ")}.</li>
          {isMac ? (
            <>
              <li>
                In Chrome open <code>chrome://extensions</code> and turn on <b>Developer mode</b> (top right).
              </li>
              <li>
                Click <b>Load unpacked</b>, press <b>⇧⌘G</b>, paste <code className="selectable">{setup.extension_dir}</code> and click <b>Select</b>.
              </li>
            </>
          ) : (
            <>
              <li>
                Open <code>chrome://extensions</code> (Edge: <code>edge://extensions</code>, Brave: <code>brave://extensions</code>) and turn on <b>Developer mode</b>.
              </li>
              <li>
                Click <b>Load unpacked</b> and pick the <b>chrome-extension</b> folder PhDeskAI opened in {isWindows ? "Explorer" : "your file manager"}: <code className="selectable">{setup.extension_dir}</code>
                {isWindows ? <> (you can paste it into the address bar at the top)</> : <> (press <b>Ctrl+L</b> to paste it)</>}, then click <b>Select Folder</b>.
              </li>
            </>
          )}
          <li>This box turns to “Connected” within half a minute.</li>
        </ol>
      )}
    </div>
  );
}
