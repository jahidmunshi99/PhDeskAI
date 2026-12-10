import { useCallback, useEffect, useState } from "react";
import { Monitor } from "lucide-react";
import { api, errText } from "../lib/api";

type St = { available: boolean; accessibility: boolean; screen: boolean };

/** Settings › Mac app control: the two macOS permissions it needs, and where to turn them on. */
export function MacControlSection() {
  const [st, setSt] = useState<St | null>(null);
  const [err, setErr] = useState("");
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(() => {
    setBusy(true);
    setErr("");
    api
      .macControlStatus()
      .then(setSt)
      .catch((e) => setErr(errText(e)))
      .finally(() => setBusy(false));
  }, []);
  useEffect(refresh, [refresh]);

  const open = (which: "accessibility" | "screen") => void api.macControlOpenPane(which).catch((e) => setErr(errText(e)));

  if (st && !st.available) return <p className="muted small">Mac app control is not part of this build.</p>;
  const row = (on: boolean | undefined, name: string, why: string, which: "accessibility" | "screen") => (
    <div className="mac-perm">
      <Monitor size={16} aria-hidden />
      <span className="grow min0">
        <b>{name}</b> · {st ? on ? <span className="mac-ok">granted</span> : <span className="mac-no">not granted</span> : <span className="muted">checking…</span>}
        <span className="muted small mac-why">{why}</span>
      </span>
      <button className="btn sm" onClick={() => open(which)}>
        Open {name}…
      </button>
    </div>
  );
  return (
    <div className="mac-box">
      <p className="muted small">
        In Work mode BHAI's own model can look at another open app and press its buttons, fill its fields and type. The first look at each app in a chat asks you, and every click, key and piece of typing asks again, in every permission mode. Browsers and System Settings are look-only, terminals and code editors are never typed into, and password managers, money apps and password fields are never used.
      </p>
      {row(st?.accessibility, "Accessibility", "Needed to read an app's buttons and fields and to act in it.", "accessibility")}
      {row(st?.screen, "Screen Recording", "Only for window pictures, when the list of buttons is not enough.", "screen")}
      <p className="muted small">In System Settings turn on BHAI in each list. If BHAI is not listed, press + and choose BHAI in Applications. Then press Refresh.</p>
      <div className="mac-actions">
        <button className="btn sm" disabled={busy} onClick={refresh}>
          Refresh
        </button>
      </div>
      {err && <p className="error small">{err}</p>}
    </div>
  );
}
