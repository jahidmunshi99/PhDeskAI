import { defaultPick, replyFor, type ParsedQuestions } from "../lib/questions";

/** Max characters per option for the one-click buttons of a single short question (yes/no style). */
const SHORT = 28;

/** The answer's closing questions as chips; picks feed the composer's suggested reply. */
export function QuestionCard({
  parsed,
  picks,
  onPick,
  onSend,
  disabled,
}: {
  parsed: ParsedQuestions;
  picks: Record<number, string>;
  onPick: (n: number, key: string) => void;
  /** Sends a reply now (the one-click buttons). */
  onSend: (text: string) => void;
  disabled?: boolean;
}) {
  const qs = parsed.questions;
  const quick = qs.length === 1 && qs[0]!.options.length <= 4 && qs[0]!.options.every((o) => o.label.length <= SHORT);
  return (
    <div className="qcard" role="group" aria-label="Questions">
      {qs.map((q) => {
        const sel = picks[q.n] ?? defaultPick(q);
        return (
          <div key={q.n} className="qcard-q">
            <div className="qcard-text">
              <span className="qcard-n">{q.n}.</span> {q.text}
            </div>
            <div className="qcard-opts" role="radiogroup" aria-label={q.text}>
              {q.options.map((o) => (
                <button
                  key={o.key}
                  role="radio"
                  aria-checked={sel === o.key}
                  className={`qchip${sel === o.key ? " on" : ""}`}
                  onClick={() => onPick(q.n, o.key)}
                >
                  <span className="qchip-key">{o.key})</span>
                  <span className="qchip-label">{o.label}</span>
                  {o.recommended && <span className="qchip-rec">recommended</span>}
                </button>
              ))}
            </div>
          </div>
        );
      })}
      {quick ? (
        <div className="qcard-quick">
          <span className="small muted">Answer now:</span>
          {qs[0]!.options.map((o) => (
            <button key={o.key} className="btn sm qcard-send" disabled={disabled} onClick={() => onSend(`${qs[0]!.n}/${o.key}`)}>
              {o.label}
            </button>
          ))}
        </div>
      ) : (
        <div className="qcard-quick">
          <span className="small muted grow">Your picks are suggested in the message box (Tab to edit them).</span>
          <button className="btn sm qcard-send" disabled={disabled} onClick={() => onSend(replyFor(qs, picks))}>
            Send {replyFor(qs, picks)}
          </button>
        </div>
      )}
    </div>
  );
}
