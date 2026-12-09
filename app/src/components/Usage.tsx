import { useEffect, useState } from "react";
import { BarChart3 } from "lucide-react";
import { api } from "../lib/api";
import type { UsageSummary, UsageTotals } from "../lib/types";
import { Modal } from "./Dialogs";

type Range = "today" | "week" | "month" | "year" | "all";
const RANGES: { id: Range; label: string }[] = [
  { id: "today", label: "Today" },
  { id: "week", label: "7 days" },
  { id: "month", label: "This month" },
  { id: "year", label: "This year" },
  { id: "all", label: "All time" },
];

export function compact(n: number) {
  if (n >= 1e9) return `${(n / 1e9).toFixed(n >= 1e10 ? 0 : 1)}B`;
  if (n >= 1e6) return `${(n / 1e6).toFixed(n >= 1e7 ? 0 : 1)}M`;
  if (n >= 1e3) return `${(n / 1e3).toFixed(n >= 1e4 ? 0 : 1)}K`;
  return String(n);
}

function duration(ms: number) {
  const m = Math.round(ms / 60000);
  if (m < 1) return `${Math.round(ms / 1000)}s`;
  if (m < 60) return `${m} min`;
  const h = Math.floor(m / 60);
  return `${h}h ${m % 60}m`;
}

const tokens = (t: UsageTotals) => t.prompt_tokens + t.output_tokens;

/** The short line on the start page. */
export function UsageStrip({ onOpen }: { onOpen: () => void }) {
  const [s, setS] = useState<UsageSummary | null>(null);
  useEffect(() => {
    api.usageSummary().then(setS).catch(() => {});
  }, []);
  if (!s || s.all.answers + s.all.messages + s.all.images === 0) return null;
  const items: [string, UsageTotals][] = [
    ["Today", s.today],
    ["7 days", s.week],
    ["All time", s.all],
  ];
  return (
    <button className="usage-strip" onClick={onOpen} title="See usage statistics">
      {items.map(([label, t]) => (
        <span key={label} className="usage-strip-item">
          <span className="usage-strip-label">{label}</span>
          <strong>{compact(tokens(t))}</strong>
          <span className="muted"> tokens · {compact(t.answers)} answers</span>
        </span>
      ))}
      <BarChart3 size={15} className="usage-strip-icon" />
    </button>
  );
}

function Bars({ rows, label }: { rows: [string, UsageTotals][]; label: (k: string) => string }) {
  const [hover, setHover] = useState<number | null>(null);
  const max = Math.max(1, ...rows.map(([, t]) => tokens(t)));
  const h = hover !== null ? rows[hover] : null;
  return (
    <div className="usage-chart">
      <div className="usage-chart-head">
        <span>Tokens per {rows[0]?.[0].length === 10 ? "day" : rows[0]?.[0].length === 4 ? "year" : "month"}</span>
        <span className="muted">{h ? `${label(h[0])}: ${tokens(h[1]).toLocaleString()} tokens · ${h[1].answers} answers` : `peak ${compact(max)}`}</span>
      </div>
      <div className="usage-bars" onMouseLeave={() => setHover(null)}>
        {rows.map(([k, t], i) => (
          <div
            key={k}
            className={`usage-bar-slot${hover === i ? " on" : ""}`}
            onMouseEnter={() => setHover(i)}
            onClick={() => setHover(i)}
            role="img"
            aria-label={`${label(k)}: ${tokens(t)} tokens`}
          >
            <div className="usage-bar" style={{ height: `${tokens(t) ? Math.max(2, (tokens(t) / max) * 100) : 0}%` }} />
          </div>
        ))}
      </div>
      <div className="usage-axis muted">
        <span>{label(rows[0]?.[0] ?? "")}</span>
        <span>{label(rows[rows.length - 1]?.[0] ?? "")}</span>
      </div>
    </div>
  );
}

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
function keyLabel(k: string) {
  if (k.length === 10) return `${MONTHS[Number(k.slice(5, 7)) - 1]} ${Number(k.slice(8))}`;
  if (k.length === 7) return `${MONTHS[Number(k.slice(5, 7)) - 1]} ${k.slice(0, 4)}`;
  return k;
}

export function UsageDialog({ onClose }: { onClose: () => void }) {
  const [s, setS] = useState<UsageSummary | null>(null);
  const [range, setRange] = useState<Range>("week");
  const [err, setErr] = useState<string | null>(null);
  useEffect(() => {
    api.usageSummary().then(setS).catch((e) => setErr(String(e)));
  }, []);
  const t = s?.[range];
  const rows: [string, UsageTotals][] = !s
    ? []
    : range === "week" || range === "today"
      ? s.daily.slice(-7)
      : range === "month"
        ? s.daily.filter(([k]) => k.startsWith(s.daily[s.daily.length - 1][0].slice(0, 7)))
        : range === "year"
          ? s.monthly.filter(([k]) => k.startsWith(s.monthly[s.monthly.length - 1][0].slice(0, 4)))
          : s.yearly.length > 1
            ? s.yearly
            : s.monthly;
  const cachedShare = t && t.prompt_tokens > 0 ? Math.round((t.cached_tokens / t.prompt_tokens) * 100) : null;
  return (
    <Modal title="Usage" onClose={onClose} wide>
      {err && <p className="warn">{err}</p>}
      {s && t && (
        <>
          <div className="seg usage-ranges" role="tablist">
            {RANGES.map((r) => (
              <button key={r.id} role="tab" aria-selected={range === r.id} className={range === r.id ? "on" : ""} onClick={() => setRange(r.id)}>
                {r.label}
              </button>
            ))}
          </div>
          <div className="usage-tiles">
            <div className="usage-tile">
              <span className="muted small">Tokens</span>
              <strong>{compact(tokens(t))}</strong>
              <span className="muted small">{compact(t.output_tokens)} written · {compact(t.prompt_tokens)} read</span>
            </div>
            <div className="usage-tile">
              <span className="muted small">Answers</span>
              <strong>{t.answers.toLocaleString()}</strong>
              <span className="muted small">{t.messages.toLocaleString()} messages from you</span>
            </div>
            <div className="usage-tile">
              <span className="muted small">Model time</span>
              <strong>{duration(t.ms)}</strong>
              <span className="muted small">{t.ms > 0 ? `${Math.round(t.output_tokens / (t.ms / 1000))} tokens/s overall` : "—"}</span>
            </div>
            <div className="usage-tile">
              <span className="muted small">From cache</span>
              <strong>{cachedShare === null ? "—" : `${cachedShare}%`}</strong>
              <span className="muted small">{t.images ? `${t.images} images made` : "of tokens read"}</span>
            </div>
          </div>
          {rows.length > 0 && <Bars rows={rows} label={keyLabel} />}
          <p className="muted small">
            Everything is counted on this computer only{s.first_day ? `, since ${keyLabel(s.first_day)}${s.first_day.length === 10 ? `, ${s.first_day.slice(0, 4)}` : ""}` : ""}. Deleting a chat keeps its numbers here.
          </p>
        </>
      )}
    </Modal>
  );
}
