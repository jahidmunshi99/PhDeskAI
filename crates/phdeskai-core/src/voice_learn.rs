//! Voice input that learns from its user, privately: when a transcript is corrected before sending, the changed
//! words are remembered ("বেন্জামি" → "বেঞ্জামিন") and fixed in later transcripts. The corrected words also go
//! to the general speech model as a word list, so it hears those names right in the first place.
//! Kept in `<data>/voice/learned.json` (0600); the user sees, edits and deletes them in Settings › Voice.

use crate::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const MAX_FIXES: usize = 500;
const MAX_WORDS: usize = 3;
const MAX_CHARS: usize = 60;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Fix {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub count: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Learned {
    #[serde(default)]
    pub fixes: Vec<Fix>,
}

pub fn path(voice_dir: &Path) -> PathBuf {
    voice_dir.join("learned.json")
}

/// A damaged file reads as empty and is kept aside, never overwritten in place.
pub fn load(voice_dir: &Path) -> Learned {
    let p = path(voice_dir);
    match std::fs::read(&p) {
        Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|_| {
            let _ = std::fs::rename(&p, p.with_extension(format!("bad-{}", crate::new_id())));
            Learned::default()
        }),
        Err(_) => Learned::default(),
    }
}

pub fn save(voice_dir: &Path, l: &Learned) -> Result<()> {
    crate::store::make_private_dir(voice_dir)?;
    crate::store::write_private(&path(voice_dir), &serde_json::to_vec_pretty(l)?)
}

/// Cleans a list the user edited: trimmed, no blanks, no from == to, sizes capped, one entry per `from`.
pub fn clean(fixes: Vec<Fix>) -> Vec<Fix> {
    let mut out: Vec<Fix> = Vec::new();
    for f in fixes {
        let from = words(&f.from).join(" ");
        let to = f.to.split_whitespace().collect::<Vec<_>>().join(" ");
        if from.is_empty() || to.is_empty() || from == to || from.chars().count() > MAX_CHARS || to.chars().count() > MAX_CHARS {
            continue;
        }
        if let Some(e) = out.iter_mut().find(|e| e.from == from) {
            *e = Fix { from, to, count: f.count.max(e.count) };
        } else {
            out.push(Fix { from, to, count: f.count });
        }
    }
    out.truncate(MAX_FIXES);
    out
}

/// Words without the punctuation stuck to them (Bangla dari and English marks alike).
fn words(t: &str) -> Vec<String> {
    t.split_whitespace()
        .map(|w| w.trim_matches(|c: char| c.is_ascii_punctuation() || matches!(c, '।' | '॥' | '“' | '”' | '‘' | '’' | '…')).to_string())
        .filter(|w| !w.is_empty())
        .collect()
}

/// What changed between what was heard and what was sent: short replaced runs (1–3 words each side) between
/// unchanged words. Nothing is learned when most of the transcript was rewritten (that is new text, not a fix).
pub fn corrections(heard: &str, sent: &str) -> Vec<(String, String)> {
    let a = words(heard);
    let b = words(sent);
    if a.is_empty() || b.is_empty() || a.len() > 400 || b.len() > 2000 {
        return Vec::new();
    }
    // Longest common subsequence of words.
    let (n, m) = (a.len(), b.len());
    let mut dp = vec![vec![0u16; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i] == b[j] { dp[i + 1][j + 1] + 1 } else { dp[i + 1][j].max(dp[i][j + 1]) };
        }
    }
    let same = dp[0][0] as usize;
    if same * 2 < n {
        return Vec::new();
    }
    // Walk the alignment, collecting the replaced runs between matches.
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    let (mut ra, mut rb): (Vec<&str>, Vec<&str>) = (Vec::new(), Vec::new());
    let mut flush = |ra: &mut Vec<&str>, rb: &mut Vec<&str>, anchored_after: bool, anchored_before: bool| {
        if !ra.is_empty() && !rb.is_empty() && ra.len() <= MAX_WORDS && rb.len() <= MAX_WORDS && (anchored_before || anchored_after) {
            let (f, t) = (ra.join(" "), rb.join(" "));
            if f != t && f.chars().count() <= MAX_CHARS && t.chars().count() <= MAX_CHARS {
                out.push((f, t));
            }
        }
        ra.clear();
        rb.clear();
    };
    let mut matched_before = false;
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            flush(&mut ra, &mut rb, true, matched_before);
            matched_before = true;
            i += 1;
            j += 1;
        } else if j < m && (i == n || dp[i][j + 1] >= dp[i + 1][j]) {
            rb.push(&b[j]);
            j += 1;
        } else {
            ra.push(&a[i]);
            i += 1;
        }
    }
    // A change at the very end counts only when the transcript had words before it (sent text often goes on
    // past what was spoken; those added words are not a correction).
    if i == n && ra.is_empty() {
        rb.clear();
    }
    flush(&mut ra, &mut rb, false, matched_before);
    out
}

impl Learned {
    /// Records the corrections in `heard` → `sent`; returns the ones that are new or changed.
    pub fn learn(&mut self, heard: &str, sent: &str) -> Vec<Fix> {
        let mut changed = Vec::new();
        for (from, to) in corrections(heard, sent) {
            if let Some(f) = self.fixes.iter_mut().find(|f| f.from == from) {
                if f.to != to {
                    f.to = to;
                    f.count = 1;
                    changed.push(f.clone());
                } else {
                    f.count = f.count.saturating_add(1);
                }
            } else {
                let f = Fix { from, to, count: 1 };
                changed.push(f.clone());
                self.fixes.push(f);
            }
        }
        if self.fixes.len() > MAX_FIXES {
            // Drop the least used first.
            self.fixes.sort_by(|a, b| b.count.cmp(&a.count));
            self.fixes.truncate(MAX_FIXES);
        }
        changed
    }

    /// Fixes a fresh transcript: whole-word runs only, longest `from` first.
    pub fn apply(&self, text: &str) -> String {
        if self.fixes.is_empty() {
            return text.to_string();
        }
        let mut order: Vec<&Fix> = self.fixes.iter().collect();
        order.sort_by_key(|f| std::cmp::Reverse(f.from.split(' ').count()));
        // Tokens keep their punctuation and spacing; matching looks at the bare word.
        let toks: Vec<&str> = text.split(' ').collect();
        let bare: Vec<String> = toks.iter().map(|t| words(t).join(" ")).collect();
        let mut out: Vec<String> = Vec::new();
        let mut i = 0;
        'outer: while i < toks.len() {
            for f in &order {
                let fw: Vec<&str> = f.from.split(' ').collect();
                if i + fw.len() <= toks.len() && fw.iter().enumerate().all(|(k, w)| bare[i + k] == *w) {
                    // Keep the punctuation around the replaced words.
                    let lead: String = toks[i].chars().take_while(|c| c.is_ascii_punctuation() || matches!(c, '“' | '‘')).collect();
                    let last = toks[i + fw.len() - 1];
                    let tail: String = last.chars().rev().take_while(|c| c.is_ascii_punctuation() || matches!(c, '।' | '॥' | '”' | '’')).collect::<Vec<_>>().into_iter().rev().collect();
                    out.push(format!("{lead}{}{tail}", f.to));
                    i += fw.len();
                    continue 'outer;
                }
            }
            out.push(toks[i].to_string());
            i += 1;
        }
        out.join(" ")
    }

    /// Words for the general model's starting text (names and terms the user had to correct), most used first.
    pub fn prompt(&self) -> Option<String> {
        let mut v: Vec<&Fix> = self.fixes.iter().filter(|f| f.to.is_ascii()).collect();
        if v.is_empty() {
            return None;
        }
        v.sort_by(|a, b| b.count.cmp(&a.count));
        let list: Vec<&str> = v.iter().take(30).map(|f| f.to.as_str()).collect();
        Some(format!("Words: {}.", list.join(", ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn learns_a_corrected_name() {
        let c = corrections("আমার নাম বেন্জামি আজকে আমি", "আমার নাম বেঞ্জামিন আজকে আমি");
        assert_eq!(c, vec![("বেন্জামি".to_string(), "বেঞ্জামিন".to_string())]);
        let c = corrections("আশা করি আমাদের নতুন বিএসআই আই খুব ভালো", "আশা করি আমাদের নতুন PhDeskAI খুব ভালো");
        assert_eq!(c, vec![("বিএসআই আই".to_string(), "PhDeskAI".to_string())]);
    }

    #[test]
    fn ignores_rewrites_and_added_text() {
        assert!(corrections("one two three four", "totally different message here now").is_empty());
        // Typing more after the transcript is not a correction.
        assert!(corrections("check my site", "check my site and also the server logs").is_empty());
        // Punctuation alone is not a correction.
        assert!(corrections("hello world", "Hello world!").len() <= 1);
        assert!(corrections("hello world", "hello world.").is_empty());
    }

    #[test]
    fn applies_whole_words_and_keeps_punctuation() {
        let mut l = Learned::default();
        l.learn("আমাদের নতুন বিএসআই আই খুব ভালো", "আমাদের নতুন PhDeskAI খুব ভালো");
        l.learn("আমার নাম বেন্জামি আজকে", "আমার নাম বেঞ্জামিন আজকে");
        assert_eq!(l.apply("আমার নাম বেন্জামি। নতুন বিএসআই আই অ্যাপ"), "আমার নাম বেঞ্জামিন। নতুন PhDeskAI অ্যাপ");
        // Part of a longer word is left alone.
        assert_eq!(l.apply("বেন্জামিরা"), "বেন্জামিরা");
        assert_eq!(l.prompt().as_deref(), Some("Words: PhDeskAI."));
        l.learn("hi Ben there", "hi Benjamin there");
        assert_eq!(l.apply("say \"Ben\" now"), "say \"Benjamin\" now");
    }

    #[test]
    fn edited_lists_are_cleaned() {
        let f = |a: &str, b: &str| Fix { from: a.into(), to: b.into(), count: 1 };
        let c = clean(vec![f(" x ", "y"), f("x", "z"), f("", "q"), f("same", "same"), f("a", "")]);
        assert_eq!(c, vec![Fix { from: "x".into(), to: "z".into(), count: 1 }]);
    }
}
