//! The OS-neutral half of the helper: arguments, fingerprints, the look token, finding an element again, key
//! combinations and what may be typed. Same rules and formats as the macOS helper (tools/phdeskai-control/main.swift),
//! so PhDeskAI's core (`control.rs` / `mac.rs`) talks to all three the same way.

use serde_json::{json, Map, Value};

/// A refusal or failure: the helper prints `{"error": <this>}` and exits 1. The words before ':' are the code that
/// `control::helper_error` turns into a sentence.
pub type Res<T> = std::result::Result<T, String>;

pub const CHANGED: &str = "changed: the window changed since PhDeskAI looked; look again";

// ---------------------------------------------------------------- arguments

/// The command line after the program name, consumed like the Swift helper does.
#[derive(Debug, Clone)]
pub struct Args {
    pub v: Vec<String>,
}

impl Args {
    pub fn new(v: Vec<String>) -> Self {
        Args { v }
    }
    /// `--name value`: removed from the list and returned.
    pub fn option(&mut self, name: &str) -> Option<String> {
        let i = self.v.iter().position(|a| a == name)?;
        if i + 1 >= self.v.len() {
            return None;
        }
        let val = self.v.remove(i + 1);
        self.v.remove(i);
        Some(val)
    }
    /// `--name`: removed; was it there?
    pub fn switch(&mut self, name: &str) -> bool {
        match self.v.iter().position(|a| a == name) {
            Some(i) => {
                self.v.remove(i);
                true
            }
            None => false,
        }
    }
    /// `--focused <i> <fp>` (read before the other options: the fingerprint may look like anything).
    pub fn focused(&mut self) -> Res<Option<(usize, String)>> {
        let Some(k) = self.v.iter().position(|a| a == "--focused") else { return Ok(None) };
        if k + 2 >= self.v.len() {
            return Err("usage: --focused <i> <fp>".into());
        }
        let i: usize = self.v[k + 1].parse().map_err(|_| "usage: --focused <i> <fp>".to_string())?;
        let fp = self.v[k + 2].clone();
        self.v.drain(k..=k + 2);
        Ok(Some((i, fp)))
    }
    /// `--max N` (default 400, kept within 1..=2000) and `--menus`.
    pub fn max_menus(&mut self) -> (usize, bool) {
        let max = self.option("--max").and_then(|s| s.parse::<usize>().ok()).unwrap_or(400).clamp(1, 2000);
        (max, self.switch("--menus"))
    }
    pub fn get(&self, i: usize) -> Option<&str> {
        self.v.get(i).map(String::as_str)
    }
    pub fn len(&self) -> usize {
        self.v.len()
    }
}

// ---------------------------------------------------------------- elements and looks

/// One element of a walk, with the OS's own handle `E` for acting on it.
#[derive(Debug, Clone)]
pub struct Found<E> {
    pub el: E,
    pub role: String,
    pub subrole: String,
    pub title: String,
    pub value: Option<String>,
    pub enabled: bool,
    pub focused: bool,
    /// Screen x, y, width, height.
    pub frame: [f64; 4],
    pub secure: bool,
    pub fp: String,
}

pub fn cut(s: &str, n: usize) -> String {
    if s.chars().count() > n {
        let mut t: String = s.chars().take(n).collect();
        t.push('…');
        t
    } else {
        s.to_string()
    }
}

/// role|subrole|label|parent label — the same shape as the Swift helper's.
pub fn fingerprint(role: &str, subrole: &str, title: &str, parent: &str) -> String {
    [role, subrole, &cut(title, 120), &cut(parent, 60)].join("|")
}

/// FNV-1a over a list of strings, like the Swift helper: equal hash = the same strings in the same order.
pub fn fnv(parts: &[String]) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for p in parts {
        for b in p.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        h ^= 0x1f;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

/// What one look was of: the window, and what was in it. `context` = selected rows/tabs and dialog words.
#[derive(Debug, Clone)]
pub struct Snap<E> {
    pub found: Vec<Found<E>>,
    pub context: Vec<String>,
    pub truncated: bool,
    pub title: String,
    pub frame: [f64; 4],
    /// The OS's number of the window (Windows: the window handle; X11: the window id; 0 = unknown).
    pub number: u64,
    pub kind: String,
    pub document: String,
}

impl<E> Snap<E> {
    pub fn content_hash(&self) -> String {
        fnv(&self.found.iter().map(|f| f.fp.clone()).collect::<Vec<_>>())
    }
    pub fn context_hash(&self) -> String {
        let mut parts = vec![format!("W|{}", self.number), self.title.clone(), self.kind.clone(), self.document.clone()];
        parts.extend(self.context.iter().cloned());
        fnv(&parts)
    }
    /// "<content>-<context>": see the top of the Swift helper.
    pub fn token(&self) -> String {
        format!("{}-{}", self.content_hash(), self.context_hash())
    }
}

/// The two halves of a look token, or None when it is not one.
pub fn split_token(t: &str) -> Option<(&str, &str)> {
    let (a, b) = t.split_once('-')?;
    (!a.is_empty() && !b.is_empty() && !b.contains('-')).then_some((a, b))
}

/// Element number `i` of the look. Same content: it must still be that fingerprint at that number. Changed
/// content: only when exactly ONE element has the fingerprint.
pub fn locate<E>(f: &[Found<E>], same: bool, i: usize, fp: &str) -> Option<usize> {
    if same {
        return (i >= 1 && i <= f.len() && f[i - 1].fp == fp).then(|| i - 1);
    }
    let mut m = f.iter().enumerate().filter(|(_, e)| e.fp == fp);
    match (m.next(), m.next()) {
        (Some((k, _)), None) => Some(k),
        _ => None,
    }
}

pub fn rect(r: [f64; 4]) -> Value {
    json!(r.iter().map(|v| (v * 10.0).round() / 10.0).collect::<Vec<_>>())
}

pub fn contains(r: [f64; 4], x: f64, y: f64) -> bool {
    r[2] > 0.0 && r[3] > 0.0 && x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3]
}

pub fn intersects(a: [f64; 4], b: [f64; 4], pad: f64) -> bool {
    a[0] < b[0] + b[2] + pad && b[0] - pad < a[0] + a[2] && a[1] < b[1] + b[3] + pad && b[1] - pad < a[1] + a[3]
}

pub fn near(a: [f64; 4], b: [f64; 4], d: f64) -> bool {
    (0..4).all(|k| (a[k] - b[k]).abs() < d)
}

/// The `tree` answer.
pub fn tree_json<E>(app: &str, pid: i64, s: &Snap<E>, focus: (usize, String)) -> Value {
    let list: Vec<Value> = s
        .found
        .iter()
        .enumerate()
        .map(|(n, e)| {
            let mut o = Map::new();
            o.insert("i".into(), json!(n + 1));
            o.insert("role".into(), json!(e.role));
            o.insert("subrole".into(), json!(e.subrole));
            o.insert("title".into(), json!(e.title));
            o.insert("enabled".into(), json!(e.enabled));
            o.insert("focused".into(), json!(e.focused));
            o.insert("frame".into(), rect(e.frame));
            o.insert("secure".into(), json!(e.secure));
            o.insert("fp".into(), json!(e.fp));
            // A password field's value is never sent (it is never read either).
            if let (false, Some(v)) = (e.secure, &e.value) {
                o.insert("value".into(), json!(v));
            }
            Value::Object(o)
        })
        .collect();
    json!({
        "app": app, "pid": pid,
        "window": {"title": s.title, "frame": rect(s.frame), "id": s.number},
        "snapshot": s.token(), "focus": {"i": focus.0, "fp": focus.1},
        "count": list.len(), "cut": s.truncated, "elements": list,
    })
}

/// The fingerprint of something that has the keyboard but is not listed (a list, a document, a web page): what it
/// is and its place inside the window, like the Swift helper's `focusOf`.
pub fn unlisted_focus(role: &str, subrole: &str, label: &str, el: [f64; 4], win: [f64; 4]) -> String {
    let place = if el[2] > 0.0 || el[3] > 0.0 {
        [el[0] - win[0], el[1] - win[1], el[2], el[3]].iter().map(|v| (v.round() as i64).to_string()).collect::<Vec<_>>().join(",")
    } else {
        "?".into()
    };
    [role, subrole, &cut(label, 120), &place].join("|")
}

// ---------------------------------------------------------------- keys

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mod {
    Shift,
    Ctrl,
    Alt,
}

/// A key the helper can press: a named key or one printable character.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    Named(&'static str),
    Char(char),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Combo {
    pub mods: Vec<Mod>,
    pub key: Key,
    /// The normal form (modifiers sorted, as PhDeskAI's core writes it).
    pub form: String,
}

pub const NAMED_KEYS: &[&str] = &[
    "return", "enter", "tab", "space", "delete", "backspace", "forwarddelete", "escape", "esc", "left", "right", "down", "up",
    "home", "end", "pageup", "pagedown", "f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9", "f10", "f11", "f12",
];
const CHAR_KEYS: &str = "abcdefghijklmnopqrstuvwxyz0123456789=-[]';\\,./`";

/// Combos that leave the app on Windows and Linux (switch apps, Start/launcher, task manager, lock, log out, switch
/// to a text console, open a terminal). "cmd" is Ctrl here, so cmd+… is in the normal form already mapped.
const BLOCKED: &[&str] = &[
    "alt+tab", "alt+shift+tab", "alt+esc", "alt+escape", "alt+shift+esc", "alt+shift+escape", "ctrl+esc", "ctrl+escape",
    "ctrl+shift+esc", "ctrl+shift+escape", "ctrl+alt+delete", "ctrl+alt+forwarddelete", "ctrl+alt+backspace", "ctrl+alt+l",
    "ctrl+alt+t", "ctrl+alt+d", "ctrl+alt+tab", "alt+f1", "alt+f2", "alt+`", "alt+shift+`", "ctrl+alt+left", "ctrl+alt+right",
    "ctrl+alt+up", "ctrl+alt+down", "ctrl+alt+esc", "ctrl+alt+escape",
];
/// macOS forms PhDeskAI's core may send (compared before "cmd" becomes Ctrl): the core refuses them too.
const BLOCKED_MAC: &[&str] = &[
    "cmd+tab", "cmd+shift+tab", "cmd+space", "ctrl+space", "alt+cmd+escape", "alt+cmd+esc", "cmd+ctrl+q", "cmd+shift+q",
    "alt+cmd+shift+q", "alt+cmd+shift+escape", "cmd+ctrl+space", "cmd+`", "cmd+h", "alt+cmd+h", "cmd+ctrl+f",
];

/// "ctrl+alt+delete" → "alt+ctrl+delete": modifiers sorted like PhDeskAI's core writes them.
fn canon(c: &str) -> String {
    let mut parts: Vec<&str> = c.split('+').collect();
    let key = parts.pop().unwrap_or("");
    parts.sort_unstable();
    parts.push(key);
    parts.join("+")
}

fn blocked(list: &[&str], form: &str) -> bool {
    list.iter().any(|b| canon(b) == form)
}

/// "cmd+shift+s" → modifiers + key. On Windows and Linux "cmd" means Ctrl (the shortcut a Mac's Command stands for).
/// Unknown names, two keys, modifiers alone and combos that leave the app are refused.
pub fn parse_combo(combo: &str) -> Res<Combo> {
    let mut words: Vec<&str> = Vec::new();
    let mut key: Option<String> = None;
    let lower = combo.to_lowercase();
    let parts: Vec<&str> = lower.split('+').map(str::trim).collect();
    for raw in &parts {
        match *raw {
            "cmd" | "command" | "⌘" => words.push("cmd"),
            "shift" | "⇧" => words.push("shift"),
            "alt" | "opt" | "option" | "⌥" => words.push("alt"),
            "ctrl" | "control" | "⌃" => words.push("ctrl"),
            "win" | "super" | "meta" | "windows" => return Err(format!("refused: {raw} keys act outside the app")),
            // "ctrl++", "a+" and an empty combo are not supported.
            "" => return Err(format!("unknown key: {combo}")),
            k => {
                if key.is_some() {
                    return Err("one key at a time".into());
                }
                key = Some(k.to_string());
            }
        }
    }
    let k = key.ok_or_else(|| format!("unknown key: {combo}"))?;
    let key = if let Some(n) = NAMED_KEYS.iter().find(|n| **n == k) {
        Key::Named(n)
    } else if k.chars().count() == 1 && CHAR_KEYS.contains(k.as_str()) {
        Key::Char(k.chars().next().unwrap())
    } else {
        return Err(format!("unknown key: {combo}"));
    };
    let mut sorted = words.clone();
    sorted.sort_unstable();
    sorted.dedup();
    let given = {
        let mut f = sorted.join("+");
        if !f.is_empty() {
            f.push('+');
        }
        f.push_str(&k);
        f
    };
    if blocked(BLOCKED_MAC, &given) {
        return Err(format!("refused: {given} acts outside the app"));
    }
    // What is really pressed: cmd → ctrl.
    let mut mods: Vec<Mod> = Vec::new();
    let mut names: Vec<&str> = Vec::new();
    for w in &sorted {
        let (m, name) = match *w {
            "cmd" | "ctrl" => (Mod::Ctrl, "ctrl"),
            "shift" => (Mod::Shift, "shift"),
            _ => (Mod::Alt, "alt"),
        };
        if !mods.contains(&m) {
            mods.push(m);
            names.push(name);
        }
    }
    names.sort_unstable();
    let mut form = names.join("+");
    if !form.is_empty() {
        form.push('+');
    }
    form.push_str(&k);
    // Ctrl+Alt+F1…F12 switches to a text console on Linux.
    let vt = mods.contains(&Mod::Ctrl) && mods.contains(&Mod::Alt) && matches!(key, Key::Named(n) if n.len() > 1 && n.starts_with('f') && n[1..].bytes().all(|b| b.is_ascii_digit()));
    if blocked(BLOCKED, &form) || vt {
        return Err(format!("refused: {form} acts outside the app"));
    }
    Ok(Combo { mods, key, form })
}

/// What `type` may post: text, Return (a line break) and Tab. Any other control character would act as a key
/// press hidden inside "text": refused. (Private-use function-key codes too, as on macOS.)
pub fn typable(text: &str) -> bool {
    text.chars().all(|c| matches!(c, '\n' | '\r' | '\t') || !(c.is_control() || ('\u{F700}'..='\u{F7FF}').contains(&c)))
}

/// Text read from stdin, with the Swift helper's limits.
pub fn read_stdin(limit: usize) -> Res<String> {
    use std::io::Read;
    let mut buf = Vec::new();
    std::io::stdin().take((limit * 4 + 1) as u64).read_to_end(&mut buf).map_err(|_| "text could not be read".to_string())?;
    if buf.len() > limit * 4 {
        return Err("text too long".into());
    }
    let s = String::from_utf8(buf).map_err(|_| "text is not UTF-8".to_string())?;
    if s.chars().count() > limit {
        return Err("text too long".into());
    }
    Ok(s)
}

/// The characters of typed text, with "\r\n" as one Return.
pub fn typed_units(text: &str) -> Vec<char> {
    let mut out = Vec::new();
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\r' {
            if it.peek() == Some(&'\n') {
                it.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

/// "--frame x,y,w,h" of a click.
pub fn parse_frame(s: &str) -> Option<[f64; 4]> {
    let v: Vec<f64> = s.split(',').map(|p| p.trim().parse::<f64>()).collect::<Result<_, _>>().ok()?;
    (v.len() == 4 && v.iter().all(|x| x.is_finite()) && v[2] > 0.0 && v[3] > 0.0).then(|| [v[0], v[1], v[2], v[3]])
}

/// A picture path: absolute, ending in .png, not there yet.
pub fn check_out_path(out: &str) -> Res<()> {
    let p = std::path::Path::new(out);
    if !p.is_absolute() || !out.to_lowercase().ends_with(".png") {
        return Err("the picture path must be absolute and end in .png".into());
    }
    if p.exists() {
        return Err("the picture file already exists".into());
    }
    Ok(())
}

/// RGBA pixels → a PNG file, private to the user where the OS has modes.
pub fn write_png(out: &str, w: u32, h: u32, rgba: &[u8]) -> Res<()> {
    let f = {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        o.open(out).map_err(|_| "cannot write the picture".to_string())?
    };
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut wr = enc.write_header().map_err(|_| "cannot write the picture".to_string())?;
    wr.write_image_data(rgba).map_err(|_| "cannot write the picture".to_string())?;
    wr.finish().map_err(|_| "cannot write the picture".to_string())?;
    Ok(())
}

/// Nearest-neighbour-free box downscale so the long side is at most `long` (as the Swift helper: 1600).
pub fn downscale(w: u32, h: u32, rgba: Vec<u8>, long: u32) -> (u32, u32, Vec<u8>) {
    let l = w.max(h);
    if l <= long || w == 0 || h == 0 {
        return (w, h, rgba);
    }
    let k = long as f64 / l as f64;
    let (nw, nh) = (((w as f64 * k) as u32).max(1), ((h as f64 * k) as u32).max(1));
    let mut out = vec![0u8; (nw * nh * 4) as usize];
    for y in 0..nh {
        let (y0, y1) = ((y as f64 / k) as u32, (((y + 1) as f64 / k) as u32).min(h).max((y as f64 / k) as u32 + 1));
        for x in 0..nw {
            let (x0, x1) = ((x as f64 / k) as u32, (((x + 1) as f64 / k) as u32).min(w).max((x as f64 / k) as u32 + 1));
            let mut acc = [0u64; 4];
            let mut n = 0u64;
            for sy in y0..y1.min(h) {
                for sx in x0..x1.min(w) {
                    let o = ((sy * w + sx) * 4) as usize;
                    for c in 0..4 {
                        acc[c] += rgba[o + c] as u64;
                    }
                    n += 1;
                }
            }
            let o = ((y * nw + x) * 4) as usize;
            for c in 0..4 {
                out[o + c] = (acc[c] / n.max(1)) as u8;
            }
        }
    }
    (nw, nh, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(fp: &str) -> Found<()> {
        Found { el: (), role: "AXButton".into(), subrole: String::new(), title: String::new(), value: None, enabled: true, focused: false, frame: [0.0; 4], secure: false, fp: fp.into() }
    }

    #[test]
    fn arguments_like_the_swift_helper() {
        let mut a = Args::new(["key", "notepad.exe", "ctrl+s", "--snapshot", "a-b", "--max", "300", "--menus", "--focused", "0", "Edit||Text|0,0,1,1"].iter().map(|s| s.to_string()).collect());
        assert_eq!(a.focused().unwrap(), Some((0, "Edit||Text|0,0,1,1".to_string())));
        assert_eq!(a.max_menus(), (300, true));
        assert_eq!(a.option("--snapshot").as_deref(), Some("a-b"));
        assert_eq!(a.v, vec!["key", "notepad.exe", "ctrl+s"]);
        let mut b = Args::new(vec!["type".into(), "--focused".into(), "x".into(), "y".into()]);
        assert!(b.focused().is_err());
        let mut c = Args::new(vec!["tree".into(), "--max".into(), "999999".into()]);
        assert_eq!(c.max_menus(), (2000, false));
    }

    #[test]
    fn hashes_and_tokens() {
        // The same FNV-1a as the Swift helper (empty list and one known value).
        assert_eq!(fnv(&[]), "cbf29ce484222325");
        assert_ne!(fnv(&["a".into(), "b".into()]), fnv(&["ab".into()]));
        let s = Snap::<()> { found: vec![el("AXButton||Save|")], context: vec![], truncated: false, title: "T".into(), frame: [0.0; 4], number: 5, kind: String::new(), document: String::new() };
        let t = s.token();
        let (a, b) = split_token(&t).unwrap();
        assert_eq!(a, s.content_hash());
        assert_eq!(b, s.context_hash());
        assert!(split_token("abc").is_none() && split_token("-x").is_none() && split_token("a-").is_none() && split_token("a-b-c").is_none());
        let mut s2 = s.clone();
        s2.number = 6;
        assert_ne!(s2.context_hash(), s.context_hash(), "another window is another context");
        assert_eq!(fingerprint("AXButton", "", "Save", "Toolbar"), "AXButton||Save|Toolbar");
        assert_eq!(cut("abcdef", 3), "abc…");
    }

    #[test]
    fn locate_needs_a_unique_fingerprint_when_changed() {
        let f = vec![el("A"), el("B"), el("B")];
        assert_eq!(locate(&f, true, 1, "A"), Some(0));
        assert_eq!(locate(&f, true, 2, "A"), None);
        assert_eq!(locate(&f, true, 9, "A"), None);
        assert_eq!(locate(&f, false, 7, "A"), Some(0));
        assert_eq!(locate(&f, false, 2, "B"), None, "two of them: not \"the same button\"");
    }

    #[test]
    fn key_combinations() {
        let c = parse_combo("Command+Shift+S").unwrap();
        assert_eq!(c.form, "ctrl+shift+s");
        assert_eq!(parse_combo("ctrl+h").unwrap().form, "ctrl+h", "Replace in Notepad: only cmd+h is blocked (macOS hide)");
        assert!(parse_combo("cmd+h").is_err());
        assert_eq!(c.key, Key::Char('s'));
        assert!(c.mods.contains(&Mod::Ctrl) && c.mods.contains(&Mod::Shift));
        assert_eq!(parse_combo("return").unwrap().key, Key::Named("return"));
        assert_eq!(parse_combo("cmd+ctrl+a").unwrap().form, "ctrl+a");
        for bad in ["alt+tab", "ctrl+alt+delete", "ctrl+shift+esc", "ctrl+esc", "ctrl+alt+t", "ctrl+alt+l", "win+r", "super", "alt+f2", "cmd+tab", "cmd+space", "cmd+alt+t"] {
            assert!(parse_combo(bad).is_err(), "{bad}");
        }
        for bad in ["ctrl", "a+b", "ctrl+", "ctrl++", "f13", "ctrl+é", ""] {
            assert!(parse_combo(bad).is_err(), "{bad}");
        }
        assert!(parse_combo("ctrl+alt+f3").is_err(), "text console switch");
        assert!(parse_combo("alt+f4").is_ok() && parse_combo("ctrl+tab").is_ok() && parse_combo("f5").is_ok());
    }

    #[test]
    fn typing_rules() {
        assert!(typable("Hello\nworld\tগ্রাম ✓"));
        assert!(!typable("a\u{1b}b"), "Escape hidden in text");
        assert!(!typable("\u{8}"), "Backspace hidden in text");
        assert!(!typable("\u{F702}"));
        assert_eq!(typed_units("a\r\nb\rc"), vec!['a', '\n', 'b', '\n', 'c']);
    }

    #[test]
    fn frames_and_paths() {
        assert_eq!(parse_frame("0,0,800,600"), Some([0.0, 0.0, 800.0, 600.0]));
        assert!(parse_frame("0,0,0,600").is_none() && parse_frame("a,b,c,d").is_none() && parse_frame("1,2,3").is_none());
        assert!(check_out_path("relative.png").is_err());
        assert!(contains([10.0, 10.0, 5.0, 5.0], 12.0, 12.0) && !contains([10.0, 10.0, 5.0, 5.0], 15.0, 12.0));
        assert!(near([0.0, 0.0, 10.0, 10.0], [1.0, 0.0, 10.0, 10.0], 1.5));
        let (w, h, px) = downscale(4000, 2000, vec![255; 4000 * 2000 * 4], 1600);
        assert_eq!((w, h), (1600, 800));
        assert!(px.iter().all(|b| *b == 255));
    }

    #[test]
    fn tree_answer_never_carries_a_password_value() {
        let mut pw = el("AXTextField|AXSecureTextField|Password|");
        pw.secure = true;
        pw.value = Some("hunter2".into());
        let s = Snap { found: vec![pw], context: vec![], truncated: false, title: String::new(), frame: [0.0; 4], number: 1, kind: String::new(), document: String::new() };
        let v = tree_json("App", 1, &s, (0, "-".into()));
        assert!(!v.to_string().contains("hunter2"));
        assert_eq!(v["elements"][0]["secure"], json!(true));
        assert_eq!(v["focus"]["fp"], json!("-"));
    }
}
