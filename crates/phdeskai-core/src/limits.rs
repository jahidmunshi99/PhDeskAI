//! Subscription limits of the paid AI programs (Claude Code, Codex, Gemini/Antigravity): how much of each
//! limit window is used and when it resets. Parsed from what the programs report themselves (Codex
//! `account/rateLimits/read`, Claude's stream `rate_limit_event`, `agy usage`), and kept in `<data>/limits.json`
//! (0600) so the window can show the last known state. Everything parsed here comes from another program's
//! output: sizes are capped, odd values are dropped, nothing panics.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Error, Result};

/// One limit window, e.g. "5 hours" at 51% used.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Window {
    pub label: String,
    /// 0..=100.
    pub used_percent: f64,
    /// When the window starts again (ms since 1970).
    #[serde(default)]
    pub resets_at: Option<i64>,
}

/// The last known limit state of one AI program.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Limit {
    /// "claude" | "codex" | "gemini".
    pub agent: String,
    #[serde(default)]
    pub windows: Vec<Window>,
    /// When this was reported (ms).
    pub as_of: i64,
    #[serde(default)]
    pub note: Option<String>,
}

const MAX_WINDOWS: usize = 8;
const MAX_LABEL: usize = 48;
const MAX_NOTE: usize = 120;
const MAX_GEMINI_INPUT: usize = 64 * 1024;
const MAX_GEMINI_LINES: usize = 200;
const MAX_FILE: u64 = 1024 * 1024;
const KNOWN_AGENTS: [&str; 3] = ["claude", "codex", "gemini"];

// ---------- small helpers ----------

/// First value found under any of the keys (camelCase and snake_case spellings).
fn field<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    let o = v.as_object()?;
    keys.iter().filter_map(|k| o.get(*k)).find(|x| !x.is_null())
}

/// A finite number from a JSON number or a numeric string.
fn num(v: &Value) -> Option<f64> {
    let n = match v {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().trim_end_matches('%').trim().parse::<f64>().ok()?,
        _ => return None,
    };
    n.is_finite().then_some(n)
}

fn clamp_pct(p: f64) -> Option<f64> {
    p.is_finite().then(|| p.clamp(0.0, 100.0))
}

/// Seconds or milliseconds since 1970 → ms. Values above 10^12 are taken as ms already.
fn epoch_ms(n: f64) -> Option<i64> {
    if !n.is_finite() || n <= 0.0 {
        return None;
    }
    let ms = if n >= 1e12 { n } else { n * 1000.0 };
    // Up to the year 9999.
    (ms < 253_402_300_800_000.0).then_some(ms as i64)
}

/// A time from a JSON number (unix seconds or ms), a numeric string, or an ISO 8601 string → ms.
fn time_ms(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => epoch_ms(n.as_f64()?),
        Value::String(s) => {
            let s = s.trim();
            if s.len() > 64 {
                return None;
            }
            match s.parse::<f64>() {
                Ok(n) => epoch_ms(n),
                Err(_) => parse_iso(s),
            }
        }
        _ => None,
    }
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// "2026-12-17T05:00:00Z", with optional fraction and "+05:30"/"-0800" offsets (a space instead of T is fine).
fn parse_iso(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 || !s.is_ascii() {
        return None;
    }
    let digits = |r: std::ops::Range<usize>| -> Option<i64> {
        let t = s.get(r)?;
        if t.bytes().all(|c| c.is_ascii_digit()) { t.parse().ok() } else { None }
    };
    if b[4] != b'-' || b[7] != b'-' || !(b[10] == b'T' || b[10] == b't' || b[10] == b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let (y, mo, d, h, mi, se) = (digits(0..4)?, digits(5..7)?, digits(8..10)?, digits(11..13)?, digits(14..16)?, digits(17..19)?);
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    let mut i = 19;
    let mut frac_ms = 0i64;
    if i < b.len() && (b[i] == b'.' || b[i] == b',') {
        i += 1;
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
        let f = &s[start..i.min(start + 3)];
        frac_ms = f.parse::<i64>().ok()? * 10i64.pow(3 - f.len() as u32);
    }
    let rest = &s[i..];
    let offset_min = match rest {
        "Z" | "z" | "" => 0,
        _ => {
            let sign = match rest.as_bytes()[0] {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let r = rest[1..].replace(':', "");
            if r.len() != 4 || !r.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let (oh, om): (i64, i64) = (r[..2].parse().ok()?, r[2..].parse().ok()?);
            if oh > 23 || om > 59 {
                return None;
            }
            sign * (oh * 60 + om)
        }
    };
    let days = days_from_civil(y, mo, d);
    let secs = days * 86_400 + h * 3600 + mi * 60 + se - offset_min * 60;
    let ms = secs.checked_mul(1000)?.checked_add(frac_ms)?;
    (ms > 0).then_some(ms)
}

/// Printable, single-line, capped text (labels and notes come from other programs).
fn clean_text(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        if c.is_control() {
            continue;
        }
        // Bidi controls and other invisible format characters could disguise a label.
        if matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}') {
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        if out.chars().count() >= max {
            break;
        }
        out.push(c);
    }
    out
}

/// A window length in minutes → "5 hours", "Week", "Day", "3 days", "90 minutes".
pub fn duration_label(mins: i64) -> Option<String> {
    if mins <= 0 || mins > 366 * 1440 {
        return None;
    }
    Some(match mins {
        10_080 => "Week".into(),
        1440 => "Day".into(),
        60 => "1 hour".into(),
        m if m % 1440 == 0 => format!("{} days", m / 1440),
        m if m % 60 == 0 => format!("{} hours", m / 60),
        m => format!("{m} minutes"),
    })
}

fn sort_windows(ws: &mut Vec<(i64, Window)>) {
    ws.sort_by_key(|(d, _)| *d);
    ws.truncate(MAX_WINDOWS);
}

// ---------- Codex ----------

/// Codex `account/rateLimits/read`: the whole JSON-RPC reply, its `result`, or the `rateLimits` object itself.
pub fn parse_codex(v: &Value, now_ms: i64) -> Option<Limit> {
    let root = field(v, &["result"]).unwrap_or(v);
    let rl = field(root, &["rateLimits", "rate_limits"]).unwrap_or(root);
    let mut ws: Vec<(i64, Window)> = Vec::new();
    for (i, key) in ["primary", "secondary"].into_iter().enumerate() {
        let Some(w) = field(rl, &[key]) else { continue };
        let Some(used) = field(w, &["usedPercent", "used_percent"]).and_then(num).and_then(clamp_pct) else { continue };
        let mins = field(w, &["windowDurationMins", "window_duration_mins", "windowMinutes", "window_minutes"])
            .and_then(num)
            .filter(|m| *m > 0.0 && *m < 1e9)
            .map(|m| m.round() as i64);
        let label = mins.and_then(duration_label).unwrap_or_else(|| if i == 0 { "Current".into() } else { "Longer".into() });
        let resets_at = field(w, &["resetsAt", "resets_at"]).and_then(time_ms);
        // Unknown lengths sort after the known ones, primary first.
        ws.push((mins.unwrap_or(i64::MAX - 1 + i as i64), Window { label, used_percent: used, resets_at }));
    }
    if ws.is_empty() {
        return None;
    }
    sort_windows(&mut ws);
    let credits = field(root, &["rateLimitResetCredits", "rate_limit_reset_credits"])
        .or_else(|| field(rl, &["rateLimitResetCredits", "rate_limit_reset_credits"]))
        .and_then(|c| field(c, &["availableCount", "available_count"]))
        .and_then(num)
        .filter(|n| *n >= 1.0 && *n < 1e6)
        .map(|n| n.floor() as u64);
    let note = credits.map(|n| if n == 1 { "1 limit reset available".to_string() } else { format!("{n} limit resets available") });
    Some(Limit { agent: "codex".into(), windows: ws.into_iter().map(|(_, w)| w).collect(), as_of: now_ms, note })
}

// ---------- Claude Code ----------

/// Claude window names ("five_hour", "seven_day", "seven_day_opus") → (minutes, label).
fn claude_window(name: &str) -> (i64, String) {
    let name = clean_text(name, MAX_LABEL);
    let parts: Vec<&str> = name.split('_').collect();
    let n = match parts.first().copied() {
        Some("one") => Some(1),
        Some("two") => Some(2),
        Some("three") => Some(3),
        Some("four") => Some(4),
        Some("five") => Some(5),
        Some("six") => Some(6),
        Some("seven") => Some(7),
        Some("eight") => Some(8),
        Some("nine") => Some(9),
        Some("ten") => Some(10),
        Some("twelve") => Some(12),
        Some("thirty") => Some(30),
        Some(d) => d.parse::<i64>().ok().filter(|n| (1..=1000).contains(n)),
        None => None,
    };
    let unit = parts.get(1).map(|u| u.trim_end_matches('s'));
    let mins = match (n, unit) {
        (Some(n), Some("minute")) => Some(n),
        (Some(n), Some("hour")) => Some(n * 60),
        (Some(n), Some("day")) => Some(n * 1440),
        (Some(n), Some("week")) => Some(n * 10_080),
        _ => None,
    };
    let Some(mins) = mins else {
        // Unknown name: show it readably, after the known ones.
        let l = name.replace('_', " ");
        let l = if l.is_empty() { "Limit".to_string() } else { l };
        return (i64::MAX, l);
    };
    let base = duration_label(mins).unwrap_or_else(|| "Limit".into());
    let extra: Vec<String> = parts[2..]
        .iter()
        .filter(|p| !p.is_empty())
        .map(|p| {
            let mut c = p.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
        })
        .collect();
    let label = if extra.is_empty() { base } else { clean_text(&format!("{base} ({})", extra.join(" ")), MAX_LABEL) };
    (mins, label)
}

/// One `{"type":"rate_limit_event", "rate_limit_info": {…}}` line of Claude Code's stream-json output.
pub fn parse_claude_event(v: &Value, now_ms: i64) -> Option<Limit> {
    if v.get("type").and_then(Value::as_str) != Some("rate_limit_event") {
        return None;
    }
    let info = field(v, &["rate_limit_info", "rateLimitInfo"])?;
    let mut ws: Vec<(i64, Window)> = Vec::new();
    if let Some(Value::Object(m)) = field(info, &["unifiedWindows", "unified_windows"]) {
        for (name, w) in m.iter().take(32) {
            let Some(u) = field(w, &["utilization"]).and_then(num) else { continue };
            let Some(used) = clamp_pct(u * 100.0) else { continue };
            let (mins, label) = claude_window(name);
            let resets_at = field(w, &["resetsAt", "resets_at"]).and_then(time_ms);
            ws.push((mins, Window { label, used_percent: used, resets_at }));
        }
    }
    let status = field(info, &["status"]).and_then(Value::as_str).unwrap_or("");
    if ws.is_empty() {
        // No per-window numbers: use the overall ones when present.
        let (mins, label) = field(info, &["rateLimitType", "rate_limit_type"])
            .and_then(Value::as_str)
            .map(claude_window)
            .unwrap_or((i64::MAX, "Limit".into()));
        let used = field(info, &["utilization"]).and_then(num).and_then(|u| clamp_pct(u * 100.0)).or_else(|| (status == "rejected").then_some(100.0));
        if let Some(used) = used {
            let resets_at = field(info, &["resetsAt", "resets_at"]).and_then(time_ms);
            ws.push((mins, Window { label, used_percent: used, resets_at }));
        }
    }
    if ws.is_empty() {
        return None;
    }
    sort_windows(&mut ws);
    let note = match status {
        "allowed_warning" => Some("Close to the limit".to_string()),
        "rejected" => Some("Limit reached".to_string()),
        _ => None,
    };
    Some(Limit { agent: "claude".into(), windows: ws.into_iter().map(|(_, w)| w).collect(), as_of: now_ms, note })
}

// ---------- Gemini (Antigravity `agy usage`) ----------

/// Removes ANSI colour/cursor sequences.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' {
            if it.peek() == Some(&'[') {
                it.next();
                for d in it.by_ref() {
                    if ('@'..='~').contains(&d) {
                        break;
                    }
                }
            } else {
                it.next();
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// `agy usage` output: lines like "Gemini Models\tWeekly Limit Remaining\t87%\t2026-12-17T05:00:00Z".
/// The percentage there is what is LEFT.
pub fn parse_gemini(stdout: &str, now_ms: i64) -> Option<Limit> {
    let mut cut = stdout.len().min(MAX_GEMINI_INPUT);
    while !stdout.is_char_boundary(cut) {
        cut -= 1;
    }
    let text = strip_ansi(&stdout[..cut]);
    let columns = regex::Regex::new(r"\s{2,}").ok()?;
    let mut ws: Vec<(i64, Window)> = Vec::new();
    for line in text.lines().take(MAX_GEMINI_LINES) {
        let fields: Vec<&str> = if line.contains('\t') {
            line.split('\t').map(str::trim).filter(|f| !f.is_empty()).collect()
        } else {
            // Fallback for column output padded with spaces.
            columns.split(line.trim()).filter(|f| !f.is_empty()).collect()
        };
        let Some(pi) = fields.iter().position(|f| f.ends_with('%') && f.len() <= 8 && f.trim_end_matches('%').trim().parse::<f64>().is_ok()) else {
            continue;
        };
        let Some(left) = num(&Value::String(fields[pi].to_string())).and_then(clamp_pct) else { continue };
        let names: Vec<&str> = fields[..pi].to_vec();
        let model = names.first().map(|s| clean_text(s, 32)).unwrap_or_default();
        let kind = names.get(1).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
        let (mins, period) = if kind.contains("week") {
            (10_080, "Weekly".to_string())
        } else if kind.contains("daily") || kind.contains("day") {
            (1440, "Daily".to_string())
        } else if kind.contains("hour") {
            (60, "Hourly".to_string())
        } else if kind.contains("month") {
            (43_200, "Monthly".to_string())
        } else if let Some(k) = names.get(1) {
            let k = k.replace("Limit Remaining", "").replace("Remaining", "");
            let k = clean_text(&k, 24);
            (i64::MAX, if k.is_empty() { "Limit".into() } else { k })
        } else {
            (i64::MAX, "Limit".to_string())
        };
        let label = if model.is_empty() { period } else { clean_text(&format!("{period} ({model})"), MAX_LABEL) };
        let resets_at = fields[pi + 1..].iter().find_map(|f| time_ms(&Value::String(f.to_string())));
        ws.push((mins, Window { label, used_percent: (100.0 - left).clamp(0.0, 100.0), resets_at }));
        if ws.len() >= MAX_WINDOWS {
            break;
        }
    }
    if ws.is_empty() {
        return None;
    }
    // Stable: same-length windows keep their printed order.
    sort_windows(&mut ws);
    Some(Limit { agent: "gemini".into(), windows: ws.into_iter().map(|(_, w)| w).collect(), as_of: now_ms, note: None })
}

// ---------- reading the state ----------

/// The limit as it stands now: a window whose reset time has passed since the report started again (0% used,
/// next reset unknown). A report made after the reset already counts the new window and is kept.
pub fn effective(l: &Limit, now_ms: i64) -> Limit {
    let mut out = l.clone();
    for w in &mut out.windows {
        if let Some(r) = w.resets_at {
            if r <= now_ms && l.as_of < r {
                w.used_percent = 0.0;
                w.resets_at = None;
            }
        }
    }
    out
}

/// The most used window.
pub fn worst(l: &Limit) -> Option<&Window> {
    l.windows.iter().filter(|w| w.used_percent.is_finite()).max_by(|a, b| a.used_percent.total_cmp(&b.used_percent))
}

/// "ok" below 75%, "warn" from 75%, "high" from 90%.
pub fn level(used: f64) -> &'static str {
    if used >= 90.0 {
        "high"
    } else if used >= 75.0 {
        "warn"
    } else {
        "ok"
    }
}

/// (weekday 0 = Sunday, hour, minute) of a time, in local time where available.
fn local_wday_hm(ms: i64) -> (u32, u32, u32) {
    #[cfg(unix)]
    unsafe {
        let t: libc::time_t = ms.div_euclid(1000) as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if !libc::localtime_r(&t, &mut tm).is_null() {
            return (tm.tm_wday.clamp(0, 6) as u32, tm.tm_hour.clamp(0, 23) as u32, tm.tm_min.clamp(0, 59) as u32);
        }
    }
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
        use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
        // FILETIME: 100 ns steps since 1601-01-01 (UTC).
        let ft = (ms.max(0) as u64).saturating_mul(10_000).saturating_add(116_444_736_000_000_000);
        let f = FILETIME { dwLowDateTime: ft as u32, dwHighDateTime: (ft >> 32) as u32 };
        let mut utc: SYSTEMTIME = std::mem::zeroed();
        let mut local: SYSTEMTIME = std::mem::zeroed();
        if FileTimeToSystemTime(&f, &mut utc) != 0 && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) != 0 {
            return ((local.wDayOfWeek as u32).min(6), (local.wHour as u32).min(23), (local.wMinute as u32).min(59));
        }
    }
    // UTC fallback.
    let days = ms.div_euclid(86_400_000);
    let secs = ms.div_euclid(1000).rem_euclid(86_400);
    (((days + 4).rem_euclid(7)) as u32, (secs / 3600) as u32, ((secs % 3600) / 60) as u32)
}

/// "resets in 40 min", "resets in 3 h", "resets Thu 11:00" (within 6 days), "resets in 9 days".
pub fn fmt_reset(resets_at_ms: i64, now_ms: i64) -> String {
    let left = resets_at_ms.saturating_sub(now_ms);
    if left <= 0 {
        return "reset due now".into();
    }
    let mins = left.saturating_add(59_999) / 60_000;
    if mins < 60 {
        return format!("resets in {mins} min");
    }
    let hours = left.saturating_add(1_800_000) / 3_600_000;
    if hours < 24 {
        return format!("resets in {hours} h");
    }
    if left < 6 * 86_400_000 {
        const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        let (wd, h, m) = local_wday_hm(resets_at_ms);
        return format!("resets {} {:02}:{:02}", DAYS[wd as usize % 7], h, m);
    }
    format!("resets in {} days", left.saturating_add(43_200_000) / 86_400_000)
}

// ---------- the store ----------

/// One lock for every read-modify-write of limits.json in this process.
static LOCK: Mutex<()> = Mutex::new(());

#[derive(Serialize, Deserialize, Default)]
struct Data {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    limits: Vec<Limit>,
}

/// Saved limits, `<data>/limits.json` (0600), one entry per AI program.
pub struct Store {
    path: PathBuf,
}

enum Read {
    Ok(Vec<Limit>),
    Missing,
    /// Moved aside (or could not be moved aside): start empty.
    Damaged { moved: bool },
    /// Exists but cannot be read: never overwrite it.
    Unreadable,
}

/// Drops values a damaged or hand-edited file could carry.
fn sane(mut l: Limit) -> Option<Limit> {
    if !KNOWN_AGENTS.contains(&l.agent.as_str()) {
        return None;
    }
    l.windows.retain(|w| w.used_percent.is_finite());
    l.windows.truncate(MAX_WINDOWS);
    for w in &mut l.windows {
        w.used_percent = w.used_percent.clamp(0.0, 100.0);
        w.label = clean_text(&w.label, MAX_LABEL);
    }
    l.note = l.note.map(|n| clean_text(&n, MAX_NOTE)).filter(|n| !n.is_empty());
    Some(l)
}

impl Store {
    pub fn new(path: PathBuf) -> Store {
        Store { path }
    }

    /// The store in PhDeskAI's data folder.
    pub fn in_dir(data_dir: &Path) -> Store {
        Store { path: data_dir.join("limits.json") }
    }

    fn read(&self) -> Read {
        let damaged = |p: &Path| Read::Damaged { moved: std::fs::rename(p, p.with_extension(format!("bad-{}", crate::now_ms()))).is_ok() };
        match std::fs::symlink_metadata(&self.path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Read::Missing,
            Err(_) => return Read::Unreadable,
            // Not a plain file (link, folder): leave it alone.
            Ok(m) if !m.is_file() => return Read::Unreadable,
            Ok(m) if m.len() > MAX_FILE => return damaged(&self.path),
            Ok(_) => {}
        }
        match std::fs::read(&self.path) {
            Ok(b) => match serde_json::from_slice::<Data>(&b) {
                Ok(d) => {
                    let mut out: Vec<Limit> = Vec::new();
                    for l in d.limits.into_iter().filter_map(sane) {
                        if !out.iter().any(|o| o.agent == l.agent) {
                            out.push(l);
                        }
                    }
                    Read::Ok(out)
                }
                Err(_) => damaged(&self.path),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Read::Missing,
            Err(_) => Read::Unreadable,
        }
    }

    /// The saved limits (empty when there are none or the file is damaged/unreadable).
    pub fn load(&self) -> Vec<Limit> {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        match self.read() {
            Read::Ok(v) => v,
            _ => Vec::new(),
        }
    }

    /// Saves one program's limit, replacing its earlier one unless that one is newer (reports can arrive out
    /// of order). Returns the saved list.
    pub fn put(&self, limit: Limit) -> Result<Vec<Limit>> {
        let limit = sane(limit).ok_or_else(|| Error::msg("Unknown AI program for limits."))?;
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = match self.read() {
            Read::Ok(v) => v,
            Read::Missing | Read::Damaged { moved: true } => Vec::new(),
            Read::Damaged { moved: false } | Read::Unreadable => {
                return Err(Error::msg("The saved limits file can't be read, so it was left as it is."));
            }
        };
        match all.iter_mut().find(|l| l.agent == limit.agent) {
            Some(old) if old.as_of > limit.as_of => {}
            Some(old) => *old = limit,
            None => all.push(limit),
        }
        if let Some(dir) = self.path.parent() {
            if !dir.as_os_str().is_empty() && !dir.exists() {
                crate::store::make_private_dir(dir)?;
            }
        }
        let data = Data { version: 1, limits: all };
        crate::store::write_private(&self.path, &serde_json::to_vec_pretty(&data)?)?;
        Ok(data.limits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: i64 = 1_765_000_000_000; // 2025-12-06

    #[test]
    fn codex_documented_shape() {
        let v = json!({"id": 3, "result": {"rateLimits": {
            "primary": {"usedPercent": 11, "windowDurationMins": 300, "resetsAt": 1_765_010_000},
            "secondary": {"usedPercent": 51.5, "windowDurationMins": 10080, "resetsAt": "2025-12-10T11:00:00Z"}},
            "rateLimitResetCredits": {"availableCount": 2}}});
        let l = parse_codex(&v, NOW).unwrap();
        assert_eq!(l.agent, "codex");
        assert_eq!(l.as_of, NOW);
        assert_eq!(l.windows.len(), 2);
        assert_eq!(l.windows[0], Window { label: "5 hours".into(), used_percent: 11.0, resets_at: Some(1_765_010_000_000) });
        assert_eq!(l.windows[1].label, "Week");
        assert_eq!(l.windows[1].used_percent, 51.5);
        assert_eq!(l.windows[1].resets_at, Some(parse_iso("2025-12-10T11:00:00Z").unwrap()));
        assert_eq!(l.note.as_deref(), Some("2 limit resets available"));
    }

    #[test]
    fn codex_variants() {
        // Bare rateLimits object, snake_case, ms reset, null secondary, clamping.
        let v = json!({"primary": {"used_percent": 140, "window_duration_mins": 1440, "resets_at": 1_765_010_000_000i64}, "secondary": null});
        let l = parse_codex(&v, NOW).unwrap();
        assert_eq!(l.windows, vec![Window { label: "Day".into(), used_percent: 100.0, resets_at: Some(1_765_010_000_000) }]);
        assert_eq!(l.note, None);
        // Nested under result.rate_limits, negative clamps to 0, unknown duration + garbage reset.
        let v = json!({"result": {"rate_limits": {"primary": {"usedPercent": -5, "resetsAt": "soon"}, "secondary": {"usedPercent": "42"}}, "rate_limit_reset_credits": {"available_count": 1}}});
        let l = parse_codex(&v, NOW).unwrap();
        assert_eq!(l.windows.len(), 2);
        assert_eq!(l.windows[0], Window { label: "Current".into(), used_percent: 0.0, resets_at: None });
        assert_eq!(l.windows[1].used_percent, 42.0);
        assert_eq!(l.note.as_deref(), Some("1 limit reset available"));
        // 2880 min, 90 min labels.
        let v = json!({"primary": {"usedPercent": 1, "windowDurationMins": 2880}, "secondary": {"usedPercent": 2, "windowDurationMins": 90}});
        let l = parse_codex(&v, NOW).unwrap();
        assert_eq!(l.windows[0].label, "90 minutes");
        assert_eq!(l.windows[1].label, "2 days");
        // Garbage.
        for g in [json!(null), json!([]), json!("x"), json!({"rateLimits": {"primary": {"usedPercent": null}}}), json!({"rateLimits": {"primary": {"usedPercent": "NaN"}}}), json!({"rateLimits": 5})] {
            assert_eq!(parse_codex(&g, NOW), None, "{g}");
        }
    }

    #[test]
    fn claude_documented_shape() {
        let v = json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed", "rateLimitType": "seven_day", "resetsAt": 1_765_300_000,
            "unifiedWindows": {"seven_day": {"utilization": 0.51, "resetsAt": 1_765_300_000}, "five_hour": {"utilization": 0.12, "resetsAt": 1_765_010_000}}}});
        let l = parse_claude_event(&v, NOW).unwrap();
        assert_eq!(l.agent, "claude");
        assert_eq!(l.windows.len(), 2);
        assert_eq!(l.windows[0].label, "5 hours");
        assert!((l.windows[0].used_percent - 12.0).abs() < 1e-9);
        assert_eq!(l.windows[0].resets_at, Some(1_765_010_000_000));
        assert_eq!(l.windows[1].label, "Week");
        assert!((l.windows[1].used_percent - 51.0).abs() < 1e-9);
        assert_eq!(l.note, None);
    }

    #[test]
    fn claude_variants() {
        // No unifiedWindows: nothing usable unless rejected (limit reached) or a utilization is given.
        let v = json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed", "rateLimitType": "seven_day", "resetsAt": 1_765_300_000}});
        assert_eq!(parse_claude_event(&v, NOW), None);
        let v = json!({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected", "rateLimitType": "five_hour", "resetsAt": "1765010000"}});
        let l = parse_claude_event(&v, NOW).unwrap();
        assert_eq!(l.windows, vec![Window { label: "5 hours".into(), used_percent: 100.0, resets_at: Some(1_765_010_000_000) }]);
        assert_eq!(l.note.as_deref(), Some("Limit reached"));
        let v = json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed_warning", "rateLimitType": "seven_day", "utilization": 0.8}});
        let l = parse_claude_event(&v, NOW).unwrap();
        assert_eq!(l.windows[0].label, "Week");
        assert!((l.windows[0].used_percent - 80.0).abs() < 1e-9);
        assert_eq!(l.note.as_deref(), Some("Close to the limit"));
        // Over-limit utilization clamps; model-specific and unknown window names; bad windows skipped.
        let v = json!({"type": "rate_limit_event", "rate_limit_info": {"unifiedWindows": {
            "seven_day_opus": {"utilization": 1.7}, "mystery\u{202E}_thing": {"utilization": 0.3}, "five_hour": {"utilization": null}, "x": 7}}});
        let l = parse_claude_event(&v, NOW).unwrap();
        assert_eq!(l.windows.len(), 2);
        assert_eq!(l.windows[0], Window { label: "Week (Opus)".into(), used_percent: 100.0, resets_at: None });
        assert_eq!(l.windows[1].label, "mystery thing");
        // Other events and garbage.
        for g in [json!({"type": "assistant"}), json!({"type": "rate_limit_event"}), json!({"type": "rate_limit_event", "rate_limit_info": "x"}), json!(null), json!(3)] {
            assert_eq!(parse_claude_event(&g, NOW), None, "{g}");
        }
    }

    #[test]
    fn gemini_documented_and_variants() {
        let out = "Model\tLimit\tRemaining\tResets\n\nGemini Models\tWeekly Limit Remaining\t87%\t2026-12-17T05:00:00Z\r\n";
        let l = parse_gemini(out, NOW).unwrap();
        assert_eq!(l.agent, "gemini");
        assert_eq!(l.windows.len(), 1);
        assert_eq!(l.windows[0].label, "Weekly (Gemini Models)");
        assert!((l.windows[0].used_percent - 13.0).abs() < 1e-9);
        assert_eq!(l.windows[0].resets_at, Some(parse_iso("2026-12-17T05:00:00Z").unwrap()));
        // Several models, colours, a missing reset, space-padded columns, over 100% / negative clamps.
        let out = "\x1b[1mGemini Models\x1b[0m\tDaily Limit Remaining\t0%\n\
                   Other Model    Weekly Limit Remaining    120 %    garbage\n\
                   Flash\tWeekly Limit Remaining\t-3%\t1765300000\n";
        let l = parse_gemini(out, NOW).unwrap();
        assert_eq!(l.windows.len(), 3);
        assert_eq!(l.windows[0], Window { label: "Daily (Gemini Models)".into(), used_percent: 100.0, resets_at: None });
        assert_eq!(l.windows[1], Window { label: "Weekly (Other Model)".into(), used_percent: 0.0, resets_at: None });
        assert_eq!(l.windows[2], Window { label: "Weekly (Flash)".into(), used_percent: 100.0, resets_at: Some(1_765_300_000_000) });
        // Nothing usable.
        for g in ["", "Not signed in.\n", "a\tb\tNaN%\n", "\u{0}\u{1b}[", "x\t%\n"] {
            assert_eq!(parse_gemini(g, NOW), None, "{g:?}");
        }
        // Huge input is capped and does not panic on a char boundary.
        let big = "é".repeat(MAX_GEMINI_INPUT);
        assert_eq!(parse_gemini(&big, NOW), None);
    }

    #[test]
    fn iso_times() {
        let z = parse_iso("2026-12-17T05:00:00Z").unwrap();
        assert_eq!(z, 1_797_483_600_000);
        assert_eq!(parse_iso("2026-12-17T10:30:00+05:30"), Some(z));
        assert_eq!(parse_iso("2026-12-17T00:00:00-0500"), Some(z));
        assert_eq!(parse_iso("2026-12-17 05:00:00.250Z"), Some(z + 250));
        for bad in ["2026-13-01T00:00:00Z", "2026-12-17", "2026-12-17T05:00:00X", "２０２６-12-17T05:00:00Z", "2026-12-17T05:00:00+5"] {
            assert_eq!(parse_iso(bad), None, "{bad}");
        }
        assert_eq!(time_ms(&json!(1_765_000_000)), Some(1_765_000_000_000));
        assert_eq!(time_ms(&json!(1_765_000_000_123i64)), Some(1_765_000_000_123));
        assert_eq!(time_ms(&json!(-1)), None);
        assert_eq!(time_ms(&json!(1e300)), None);
        assert_eq!(time_ms(&json!(true)), None);
    }

    #[test]
    fn rollover_and_worst() {
        let l = Limit {
            agent: "codex".into(),
            windows: vec![
                Window { label: "5 hours".into(), used_percent: 80.0, resets_at: Some(NOW + 1000) },
                Window { label: "Week".into(), used_percent: 40.0, resets_at: Some(NOW + 9_000_000) },
            ],
            as_of: NOW,
            note: None,
        };
        assert_eq!(effective(&l, NOW), l);
        assert_eq!(worst(&l).unwrap().label, "5 hours");
        let later = effective(&l, NOW + 2000);
        assert_eq!(later.windows[0], Window { label: "5 hours".into(), used_percent: 0.0, resets_at: None });
        assert_eq!(later.windows[1], l.windows[1]);
        assert_eq!(worst(&later).unwrap().label, "Week");
        // Reported after the reset already: the report counts the new window, keep it.
        let fresh = Limit { as_of: NOW + 5000, ..l.clone() };
        assert_eq!(effective(&fresh, NOW + 6000).windows[0].used_percent, 80.0);
        assert_eq!(worst(&Limit { windows: vec![], ..l }), None);
    }

    #[test]
    fn levels() {
        assert_eq!(level(0.0), "ok");
        assert_eq!(level(74.99), "ok");
        assert_eq!(level(75.0), "warn");
        assert_eq!(level(89.99), "warn");
        assert_eq!(level(90.0), "high");
        assert_eq!(level(100.0), "high");
        assert_eq!(level(f64::NAN), "ok");
    }

    #[test]
    fn reset_text() {
        assert_eq!(fmt_reset(NOW, NOW), "reset due now");
        assert_eq!(fmt_reset(NOW + 40 * 60_000, NOW), "resets in 40 min");
        assert_eq!(fmt_reset(NOW + 1, NOW), "resets in 1 min");
        assert_eq!(fmt_reset(NOW + 3 * 3_600_000 + 60_000, NOW), "resets in 3 h");
        let t = fmt_reset(NOW + 3 * 86_400_000, NOW);
        assert!(regex::Regex::new(r"^resets (Sun|Mon|Tue|Wed|Thu|Fri|Sat) \d\d:\d\d$").unwrap().is_match(&t), "{t}");
        assert_eq!(fmt_reset(NOW + 9 * 86_400_000, NOW), "resets in 9 days");
        // Extreme values do not overflow.
        assert!(fmt_reset(i64::MAX, i64::MIN).starts_with("resets in "));
        assert_eq!(fmt_reset(i64::MIN, i64::MAX), "reset due now");
    }

    fn sample(agent: &str, as_of: i64, used: f64) -> Limit {
        Limit { agent: agent.into(), windows: vec![Window { label: "Week".into(), used_percent: used, resets_at: Some(as_of + 1) }], as_of, note: Some("n".into()) }
    }

    #[test]
    fn store_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::in_dir(&dir.path().join("data"));
        assert!(s.load().is_empty());
        s.put(sample("codex", 10, 20.0)).unwrap();
        s.put(sample("claude", 10, 30.0)).unwrap();
        s.put(sample("codex", 20, 25.0)).unwrap();
        // Older report does not replace a newer one.
        s.put(sample("codex", 15, 99.0)).unwrap();
        let all = s.load();
        assert_eq!(all.len(), 2);
        assert_eq!(all.iter().find(|l| l.agent == "codex").unwrap(), &sample("codex", 20, 25.0));
        assert!(s.put(sample("evil", 1, 1.0)).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join("data/limits.json")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
            let dmode = std::fs::metadata(dir.path().join("data")).unwrap().permissions().mode();
            assert_eq!(dmode & 0o777, 0o700);
        }
        // Hand-edited file: out-of-range values are cleaned on load.
        std::fs::write(dir.path().join("data/limits.json"), r#"{"version":1,"limits":[{"agent":"gemini","windows":[{"label":"W\u0007k","used_percent":500}],"as_of":1},{"agent":"bad","as_of":1}]}"#).unwrap();
        let all = s.load();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].windows[0], Window { label: "Wk".into(), used_percent: 100.0, resets_at: None });
    }

    #[test]
    fn store_damaged_file_kept_aside() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("limits.json");
        std::fs::write(&p, b"{not json").unwrap();
        let s = Store::new(p.clone());
        assert!(s.load().is_empty());
        let bad: Vec<_> = std::fs::read_dir(dir.path()).unwrap().filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().starts_with("limits.bad-")).collect();
        assert_eq!(bad.len(), 1);
        assert_eq!(std::fs::read(bad[0].path()).unwrap(), b"{not json");
        s.put(sample("gemini", 5, 13.0)).unwrap();
        assert_eq!(s.load(), vec![sample("gemini", 5, 13.0)]);
    }

    #[cfg(unix)]
    #[test]
    fn store_never_overwrites_what_it_cannot_read() {
        let dir = tempfile::tempdir().unwrap();
        // A link in place of the file: left alone, nothing written through it.
        let target = dir.path().join("elsewhere.json");
        std::fs::write(&target, b"keep").unwrap();
        let p = dir.path().join("limits.json");
        std::os::unix::fs::symlink(&target, &p).unwrap();
        let s = Store::new(p.clone());
        assert!(s.load().is_empty());
        assert!(s.put(sample("codex", 1, 1.0)).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
        assert!(std::fs::symlink_metadata(&p).unwrap().file_type().is_symlink());
    }
}
