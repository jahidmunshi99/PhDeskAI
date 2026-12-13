import "./limitbar.css";

export type LimitWindow = { label: string; used_percent: number; resets_at: number | null };
export type LimitInfo = { agent: string; windows: LimitWindow[]; as_of: number; note?: string | null };
export type LimitLevel = "ok" | "warn" | "high";

/** "ok" below 75%, "warn" from 75%, "high" from 90% (same as phdeskai-core `limits::level`). */
export function limitLevel(used: number): LimitLevel {
  if (!Number.isFinite(used)) return "ok";
  if (used >= 90) return "high";
  if (used >= 75) return "warn";
  return "ok";
}

function pct(n: number): number {
  return Number.isFinite(n) ? Math.min(100, Math.max(0, n)) : 0;
}

function hm(ms: number): string {
  return new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", hour12: false });
}

/** "resets in 40 min", "resets in 3 h", "resets Thu 11:00", "resets in 9 days" (same rules as `limits::fmt_reset`). */
export function resetText(at: number, now: number): string {
  const left = at - now;
  if (!Number.isFinite(left) || left <= 0) return "reset due now";
  const mins = Math.ceil(left / 60_000);
  if (mins < 60) return `resets in ${mins} min`;
  const hours = Math.round(left / 3_600_000);
  if (hours < 24) return `resets in ${hours} h`;
  if (left < 6 * 86_400_000) {
    const d = new Date(at);
    return `resets ${d.toLocaleDateString("en-US", { weekday: "short" })} ${hm(at)}`;
  }
  return `resets in ${Math.round(left / 86_400_000)} days`;
}

/** A window that has passed its reset time since the report has started again (as `limits::effective`). */
function current(w: LimitWindow, asOf: number, now: number): LimitWindow {
  if (w.resets_at != null && w.resets_at <= now && asOf < w.resets_at) return { ...w, used_percent: 0, resets_at: null };
  return w;
}

const LEVEL_TEXT: Record<LimitLevel, string> = { ok: "", warn: "Getting close", high: "Almost used up" };
const LEVEL_ICON: Record<LimitLevel, string> = { ok: "", warn: "!", high: "!!" };

function windowLine(w: LimitWindow, now: number): string {
  const used = Math.round(pct(w.used_percent));
  const parts = [`${used}% used`, `${100 - used}% left`];
  if (w.resets_at != null) parts.push(resetText(w.resets_at, now));
  return parts.join(" · ");
}

/** Subscription limit of a paid AI: a bar per window, or (compact) just the most used percentage. */
export function LimitBar({ limit, compact }: { limit: LimitInfo; compact?: boolean }) {
  const now = Date.now();
  const windows = (limit.windows ?? []).map((w) => current(w, limit.as_of, now));
  const asOf = `as of ${hm(limit.as_of)}`;

  if (compact) {
    if (windows.length === 0) return null;
    const top = windows.reduce((a, b) => (pct(b.used_percent) > pct(a.used_percent) ? b : a));
    const used = Math.round(pct(top.used_percent));
    const lvl = limitLevel(used);
    const detail = [...windows.map((w) => `${w.label}: ${windowLine(w, now)}`), asOf, limit.note ?? ""].filter(Boolean).join("\n");
    return (
      <span className={`limit-compact limit-${lvl}`} title={detail} role="img" aria-label={`${used}% of the limit used. ${LEVEL_TEXT[lvl]}`.trim()}>
        {LEVEL_ICON[lvl] && <span className="limit-icon" aria-hidden="true">{LEVEL_ICON[lvl]}</span>}
        {used}%
      </span>
    );
  }

  return (
    <div className="limit-bar">
      {windows.length === 0 && <div className="limit-empty">No limit reported yet.</div>}
      {windows.map((w, i) => {
        const used = Math.round(pct(w.used_percent));
        const lvl = limitLevel(used);
        return (
          <div className={`limit-row limit-${lvl}`} key={`${w.label}-${i}`}>
            <div className="limit-head">
              <span className="limit-label">{w.label}</span>
              {lvl !== "ok" && (
                <span className="limit-flag">
                  <span className="limit-icon" aria-hidden="true">{LEVEL_ICON[lvl]}</span>
                  {LEVEL_TEXT[lvl]}
                </span>
              )}
            </div>
            <div
              className="limit-track"
              role="progressbar"
              aria-label={`${w.label} limit`}
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={used}
              aria-valuetext={windowLine(w, now)}
            >
              <div className="limit-fill" style={{ width: `${used}%` }} />
            </div>
            <div className="limit-detail">{windowLine(w, now)}</div>
          </div>
        );
      })}
      <div className="limit-meta">
        <span>{asOf}</span>
        {limit.note && <span className="limit-note">{limit.note}</span>}
      </div>
    </div>
  );
}
