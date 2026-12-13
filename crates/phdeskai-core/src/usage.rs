//! Usage statistics: totals per local day in `<data>/usage.json` (0600). Kept apart from the chats, so deleting
//! a chat does not rewrite history. Filled from the existing chats the first time.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::model::{Chat, Message, Role};
use crate::Result;

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Totals {
    #[serde(default)]
    pub answers: u64,
    #[serde(default)]
    pub messages: u64,
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_tokens: u64,
    /// Time spent answering (ms).
    #[serde(default)]
    pub ms: u64,
    #[serde(default)]
    pub images: u64,
}

impl Totals {
    fn add(&mut self, o: &Totals) {
        self.answers += o.answers;
        self.messages += o.messages;
        self.prompt_tokens += o.prompt_tokens;
        self.output_tokens += o.output_tokens;
        self.cached_tokens += o.cached_tokens;
        self.ms += o.ms;
        self.images += o.images;
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Data {
    #[serde(default)]
    version: u32,
    /// "YYYY-MM-DD" (local) → totals.
    #[serde(default)]
    days: BTreeMap<String, Totals>,
    /// Paid AIs used as a chat's model ("claude" | "codex") → local day → totals. Apart from the local model's.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    agents: BTreeMap<String, BTreeMap<String, AgentTotals>>,
    /// The last subscription-limit state each AI reported (as it reported it), with when.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    limits: BTreeMap<String, serde_json::Value>,
}

/// One paid AI's use (Claude Code, Codex): what their CLIs report.
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct AgentTotals {
    #[serde(default)]
    pub runs: u64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_tokens: u64,
    /// What the run would cost at API prices, when the AI reports it (Claude does; a subscription pays it).
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub ms: u64,
}

impl AgentTotals {
    fn add(&mut self, o: &AgentTotals) {
        self.runs += o.runs;
        self.input_tokens += o.input_tokens;
        self.output_tokens += o.output_tokens;
        self.cached_tokens += o.cached_tokens;
        self.cost_usd += o.cost_usd;
        self.ms += o.ms;
    }
}

/// The Usage tab of one paid AI.
#[derive(Debug, Serialize)]
pub struct AgentSummary {
    pub id: String,
    pub today: AgentTotals,
    pub week: AgentTotals,
    pub month: AgentTotals,
    pub year: AgentTotals,
    pub all: AgentTotals,
    /// The last 31 days, oldest first.
    pub daily: Vec<(String, AgentTotals)>,
    pub limit: Option<serde_json::Value>,
}

#[derive(Debug, Serialize)]
pub struct Summary {
    pub today: Totals,
    pub week: Totals,
    pub month: Totals,
    pub year: Totals,
    pub all: Totals,
    /// The last 31 days, oldest first (days without use included, as zero).
    pub daily: Vec<(String, Totals)>,
    /// The last 12 months, oldest first ("YYYY-MM").
    pub monthly: Vec<(String, Totals)>,
    /// Every year with use ("YYYY").
    pub yearly: Vec<(String, Totals)>,
    pub first_day: Option<String>,
}

pub struct Ledger {
    path: PathBuf,
    /// False when the file exists but could not be read: then it is never overwritten.
    writable: bool,
    data: Mutex<Data>,
    /// Answers already counted (an answer can be sent to the window more than once).
    seen: Mutex<VecDeque<String>>,
}

/// The local calendar day of a time (ms since 1970).
pub fn local_day(ms: i64) -> (i32, u32, u32) {
    #[cfg(unix)]
    unsafe {
        let t: libc::time_t = (ms.div_euclid(1000)) as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if !libc::localtime_r(&t, &mut tm).is_null() {
            return (tm.tm_year + 1900, (tm.tm_mon + 1) as u32, tm.tm_mday as u32);
        }
    }
    civil_from_days(ms.div_euclid(86_400_000))
}

/// Days since 1970-01-01 → (year, month, day) (H. Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    ((if m <= 2 { y + 1 } else { y }) as i32, m, d)
}

pub fn day_key(ms: i64) -> String {
    let (y, m, d) = local_day(ms);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Days since 1970-01-01 of a calendar date (inverse of `civil_from_days`).
fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y as i64 - 1 } else { y as i64 };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The local date `back` calendar days before the local date of `now` (no 24-hour steps: safe across DST).
fn day_key_back(now: i64, back: i64) -> String {
    let (y, m, d) = local_day(now);
    let (y, m, d) = civil_from_days(days_from_civil(y, m, d) - back);
    format!("{y:04}-{m:02}-{d:02}")
}

fn answer_totals(m: &Message) -> Option<Totals> {
    if m.role != Role::Assistant || m.note.as_deref() == Some("failed") {
        return None;
    }
    let s = m.stats.as_ref()?;
    Some(Totals { answers: 1, prompt_tokens: s.prompt_tokens, output_tokens: s.output_tokens, cached_tokens: s.cached_tokens, ms: s.ms, ..Default::default() })
}

impl Ledger {
    /// Opens the ledger; when there is none yet, `chats` gives the existing chats to count once.
    pub fn open(path: PathBuf, chats: impl FnOnce() -> Vec<Chat>) -> Ledger {
        let (existing, writable) = match std::fs::read(&path) {
            Ok(b) => match serde_json::from_slice::<Data>(&b) {
                Ok(d) => (Some(d), true),
                Err(_) => {
                    // Damaged content: keep it aside, then count again from the chats.
                    let moved = std::fs::rename(&path, path.with_extension(format!("bad-{}", crate::now_ms()))).is_ok();
                    (None, moved)
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, true),
            // Exists but unreadable (permissions, I/O): never touch it; count in memory only this time.
            Err(_) => (None, false),
        };
        // Counted from the chats whenever there is no readable ledger (kept in memory only if unwritable).
        let fresh = existing.is_none();
        let l = Ledger { path, writable, data: Mutex::new(existing.unwrap_or_default()), seen: Mutex::new(VecDeque::new()) };
        if fresh {
            {
                let mut d = l.data.lock().unwrap();
                d.version = 1;
                for c in chats() {
                    for m in &c.messages {
                        let ms = m.created;
                        let t = if m.role == Role::User {
                            Some(Totals { messages: 1, ..Default::default() })
                        } else if m.role == Role::Assistant && !m.images.is_empty() {
                            Some(Totals { images: m.images.len() as u64, ..Default::default() })
                        } else {
                            answer_totals(m)
                        };
                        if let Some(t) = t {
                            d.days.entry(day_key(ms)).or_default().add(&t);
                        }
                    }
                }
            }
            let _ = l.save();
        }
        l
    }

    fn save(&self) -> Result<()> {
        if !self.writable {
            return Ok(());
        }
        let d = self.data.lock().unwrap();
        crate::store::write_private(&self.path, &serde_json::to_vec(&*d)?)
    }

    fn add(&self, ms: i64, t: Totals) {
        self.data.lock().unwrap().days.entry(day_key(ms)).or_default().add(&t);
        if let Err(e) = self.save() {
            eprintln!("PhDeskAI: could not save usage statistics: {e}");
        }
    }

    /// A finished assistant answer (counted once per message id).
    pub fn answer(&self, m: &Message) {
        let Some(t) = answer_totals(m) else { return };
        if !self.first_time(m) {
            return;
        }
        self.add(crate::now_ms(), t);
    }

    /// A finished answer from a saved API connection: its own Usage tab ("api:<connection id>"), not "This Mac".
    pub fn api_answer(&self, conn: &str, m: &Message) {
        let Some(t) = answer_totals(m) else { return };
        if !crate::store::valid_id(conn) || !self.first_time(m) {
            return;
        }
        // prompt_tokens includes the cached part; AgentTotals keeps them apart (as Claude/Codex report them).
        let a = AgentTotals { runs: 1, input_tokens: t.prompt_tokens.saturating_sub(t.cached_tokens), output_tokens: t.output_tokens, cached_tokens: t.cached_tokens, cost_usd: 0.0, ms: t.ms };
        self.data.lock().unwrap().agents.entry(format!("api:{conn}")).or_default().entry(day_key(crate::now_ms())).or_default().add(&a);
        if let Err(e) = self.save() {
            eprintln!("PhDeskAI: could not save usage statistics: {e}");
        }
    }

    /// True the first time an answer is seen (an answer can be sent to the window more than once).
    fn first_time(&self, m: &Message) -> bool {
        {
            let mut seen = self.seen.lock().unwrap();
            if seen.contains(&m.id) {
                return false;
            }
            seen.push_back(m.id.clone());
            if seen.len() > 2000 {
                seen.pop_front();
            }
        }
        true
    }

    pub fn message(&self) {
        self.add(crate::now_ms(), Totals { messages: 1, ..Default::default() });
    }

    pub fn image(&self) {
        self.add(crate::now_ms(), Totals { images: 1, ..Default::default() });
    }

    /// One answer from a paid AI; `limit` = its latest subscription-limit report, if it sent one.
    pub fn agent(&self, id: &str, t: AgentTotals, limit: Option<serde_json::Value>) {
        if crate::agents::name_of(id).is_none() {
            return;
        }
        {
            let mut d = self.data.lock().unwrap();
            d.agents.entry(id.to_string()).or_default().entry(day_key(crate::now_ms())).or_default().add(&t);
            if let Some(l) = limit.filter(|l| !l.is_null()) {
                d.limits.insert(id.to_string(), serde_json::json!({ "at": crate::now_ms(), "info": l }));
            }
        }
        if let Err(e) = self.save() {
            eprintln!("PhDeskAI: could not save usage statistics: {e}");
        }
    }

    /// The paid AIs used so far, each with its totals (the Usage dialog's extra tabs).
    pub fn agent_summaries(&self, now: i64) -> Vec<AgentSummary> {
        let d = self.data.lock().unwrap();
        let today = day_key(now);
        let week_from = day_key_back(now, 6);
        let (month, year) = (today[..7].to_string(), today[..4].to_string());
        d.agents
            .iter()
            .map(|(id, days)| {
                let mut s = AgentSummary { id: id.clone(), today: Default::default(), week: Default::default(), month: Default::default(), year: Default::default(), all: Default::default(), daily: vec![], limit: d.limits.get(id).cloned() };
                for (k, t) in days {
                    s.all.add(t);
                    if *k == today {
                        s.today.add(t);
                    }
                    if *k >= week_from && *k <= today {
                        s.week.add(t);
                    }
                    if k.starts_with(&month) {
                        s.month.add(t);
                    }
                    if k.starts_with(&year) {
                        s.year.add(t);
                    }
                }
                for i in (0..31).rev() {
                    let k = day_key_back(now, i);
                    s.daily.push((k.clone(), days.get(&k).copied().unwrap_or_default()));
                }
                s
            })
            .collect()
    }

    pub fn summary(&self, now: i64) -> Summary {
        let d = self.data.lock().unwrap();
        let today = day_key(now);
        let week_from = day_key_back(now, 6);
        let (month, year) = (today[..7].to_string(), today[..4].to_string());
        let mut s = Summary {
            today: Totals::default(),
            week: Totals::default(),
            month: Totals::default(),
            year: Totals::default(),
            all: Totals::default(),
            daily: Vec::new(),
            monthly: Vec::new(),
            yearly: Vec::new(),
            first_day: d.days.keys().next().cloned(),
        };
        let mut months: BTreeMap<String, Totals> = BTreeMap::new();
        let mut years: BTreeMap<String, Totals> = BTreeMap::new();
        for (k, t) in &d.days {
            s.all.add(t);
            if *k == today {
                s.today.add(t);
            }
            if *k >= week_from && *k <= today {
                s.week.add(t);
            }
            if k.starts_with(&month) {
                s.month.add(t);
            }
            if k.starts_with(&year) {
                s.year.add(t);
            }
            months.entry(k[..7].to_string()).or_default().add(t);
            years.entry(k[..4].to_string()).or_default().add(t);
        }
        for i in (0..31).rev() {
            let k = day_key_back(now, i);
            s.daily.push((k.clone(), d.days.get(&k).copied().unwrap_or_default()));
        }
        let (mut y, mut m): (i32, i32) = (today[..4].parse().unwrap_or(1970), today[5..7].parse().unwrap_or(1));
        let mut ms = Vec::new();
        for _ in 0..12 {
            let k = format!("{y:04}-{m:02}");
            ms.push((k.clone(), months.get(&k).copied().unwrap_or_default()));
            m -= 1;
            if m == 0 {
                m = 12;
                y -= 1;
            }
        }
        ms.reverse();
        s.monthly = ms;
        s.yearly = years.into_iter().collect();
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Stats;

    #[test]
    fn calendar_math() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_431), (2025, 12, 9));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
        for z in [0, 19_782, 20_431, -1, 100_000] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m, d), z);
        }
    }

    #[test]
    fn api_answers_go_to_their_connection_tab() {
        let dir = tempfile::tempdir().unwrap();
        let l = Ledger::open(dir.path().join("usage.json"), Vec::new);
        let mut a = Message::new(Role::Assistant);
        a.stats = Some(Stats { output_tokens: 50, prompt_tokens: 1000, cached_tokens: 400, ..Default::default() });
        let conn = crate::new_id();
        l.api_answer(&conn, &a);
        l.api_answer(&conn, &a); // the same answer sent twice counts once
        l.api_answer("not-an-id", &Message { id: crate::new_id(), ..a.clone() });
        assert_eq!(l.summary(crate::now_ms()).all.answers, 0, "not counted as This Mac");
        let tabs = l.agent_summaries(crate::now_ms());
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].id, format!("api:{conn}"));
        let t = tabs[0].today;
        assert_eq!((t.runs, t.input_tokens, t.cached_tokens, t.output_tokens), (1, 600, 400, 50));
        // Kept across a restart.
        let again = Ledger::open(dir.path().join("usage.json"), Vec::new);
        assert_eq!(again.agent_summaries(crate::now_ms())[0].all.runs, 1);
    }

    #[test]
    fn counts_once_and_sums_ranges() {
        let dir = tempfile::tempdir().unwrap();
        let mut old = Message::new(Role::Assistant);
        old.created = crate::now_ms() - 40 * 86_400_000;
        old.stats = Some(Stats { output_tokens: 100, prompt_tokens: 1000, ..Default::default() });
        let mut u = Message::new(Role::User);
        u.created = old.created;
        let chat = Chat { messages: vec![u, old], ..serde_json::from_str(r#"{"id":"c","project_id":null,"title":"t","mode":"chat","created":0,"updated":0,"messages":[]}"#).unwrap() };
        let l = Ledger::open(dir.path().join("usage.json"), || vec![chat]);
        assert_eq!(l.summary(crate::now_ms()).all.output_tokens, 100);
        assert_eq!(l.summary(crate::now_ms()).today.answers, 0);
        let mut a = Message::new(Role::Assistant);
        a.stats = Some(Stats { output_tokens: 7, ..Default::default() });
        l.answer(&a);
        l.answer(&a);
        let mut f = a.clone();
        f.id = "x".into();
        f.note = Some("failed".into());
        l.answer(&f);
        l.message();
        let s = l.summary(crate::now_ms());
        assert_eq!((s.today.answers, s.today.output_tokens, s.today.messages), (1, 7, 1));
        assert_eq!(s.week.output_tokens, 7);
        assert_eq!(s.all.output_tokens, 107);
        assert_eq!(s.all.messages, 2);
        assert_eq!(s.daily.len(), 31);
        assert_eq!(s.monthly.len(), 12);
        // Reopened: kept, not filled again from chats.
        let l2 = Ledger::open(dir.path().join("usage.json"), || panic!("must not re-count"));
        assert_eq!(l2.summary(crate::now_ms()).all.output_tokens, 107);
    }
}
