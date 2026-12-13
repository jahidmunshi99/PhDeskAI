import { useEffect, useState } from "react";
import { Trash2 } from "lucide-react";
import { api, errText } from "../lib/api";
import { onThisComputer } from "../lib/platform";

type Fix = { from: string; to: string; count: number };

/** Settings › Voice: the Bangla model's state and the words PhDeskAI learned from the user's corrections. */
export function VoiceLearned({ onError }: { onError: (m: string) => void }) {
  const [fixes, setFixes] = useState<Fix[] | null>(null);
  const [bnReady, setBnReady] = useState<boolean | null>(null);
  const [dirty, setDirty] = useState(false);

  useEffect(() => {
    void api.voiceLearned().then(setFixes).catch((e) => onError(errText(e)));
    void api.voiceStatus().then((s) => setBnReady(s.bn_ready)).catch(() => {});
  }, [onError]);

  async function save(next: Fix[]) {
    try {
      setFixes(await api.setVoiceLearned(next));
      setDirty(false);
    } catch (e) {
      onError(errText(e));
    }
  }

  const edit = (i: number, k: "from" | "to", v: string) => {
    setFixes((f) => (f ? f.map((x, j) => (j === i ? { ...x, [k]: v } : x)) : f));
    setDirty(true);
  };

  return (
    <div className="voice-learned">
      <p className="muted small">
        Bangla voice model:{" "}
        {bnReady === null ? "…" : bnReady ? "ready (used for Bangla speech)" : "not downloaded yet; it is offered the first time you speak Bangla or pick বাংলা"}
      </p>
      <h4 className="small">Learned words</h4>
      <p className="muted small">When you correct voice text before sending, PhDeskAI remembers the fix and applies it next time. Stays {onThisComputer}.</p>
      {fixes === null ? null : fixes.length === 0 ? (
        <p className="muted small">Nothing learned yet.</p>
      ) : (
        <div className="learned-list" role="table" aria-label="Learned words">
          {fixes.map((f, i) => (
            <div className="learned-row" role="row" key={i}>
              <input aria-label="Heard" value={f.from} onChange={(e) => edit(i, "from", e.target.value)} />
              <span aria-hidden>→</span>
              <input aria-label="Write instead" value={f.to} onChange={(e) => edit(i, "to", e.target.value)} />
              <button type="button" className="icon-btn sm" aria-label={`Forget ${f.from}`} title="Forget" onClick={() => void save(fixes.filter((_, j) => j !== i))}>
                <Trash2 size={14} />
              </button>
            </div>
          ))}
        </div>
      )}
      {dirty && fixes && (
        <button type="button" className="btn sm" onClick={() => void save(fixes)}>
          Save changes
        </button>
      )}
    </div>
  );
}
