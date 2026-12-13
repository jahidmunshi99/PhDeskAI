//! Import skills and memory from Claude Code / Codex (his "1/a, 1/a", 2026-12-11).
//!
//! Both work in two steps: a scan that lists what was found (the window shows a tick list), then an import of the
//! ticked entries. The window only ever sends back NUMBERS into the scan kept here, never paths or text.

use crate::memory::{parse, slug, MAX_MEMORY};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

const MAX_FOUND: usize = 300;
const MAX_FILE: u64 = 1_000_000;
/// How deep below the picked folder a SKILL.md is looked for (Claude keeps them in `skills/synced/<id>/<skill>/`).
const SKILL_DEPTH: usize = 3;
/// Folders looked into in all, whatever the tree (a huge picked folder can't make the scan run for ages).
const MAX_VISITS: usize = 5_000;
/// Room for the "(Part N of M)" line, so a part is never cut when it is saved.
const PART: usize = MAX_MEMORY - 40;

/// Skills that only work inside Claude (they drive Claude's own tools): offered, but not ticked.
const CLAUDE_ONLY: &[&str] = &["docs", "computer-use", "chrome-browser", "built-in-browser", "morning", "import-memory", "consolidate-memory", "setup-claude"];

#[derive(Debug, Clone, Serialize)]
pub struct FoundSkill {
    pub id: usize,
    pub name: String,
    pub description: String,
    /// Where it was found, relative to the picked folder.
    pub place: String,
    /// Uses tools only Claude has: unticked by default.
    pub claude_only: bool,
    #[serde(skip)]
    pub dir: PathBuf,
}

fn is_real_dir(p: &Path) -> bool {
    fs::symlink_metadata(p).map(|m| m.is_dir()).unwrap_or(false)
}

/// Older than this, a found memory is listed unticked.
const FRESH_MS: i64 = 30 * 24 * 3600 * 1000;

/// An IPv4 address, an ssh command or login, or a key/password assignment or private key block.
fn looks_private(text: &str) -> bool {
    let low = text.to_lowercase();
    if ["ssh ", "root@", "-----begin", "password=", "api_key=", "token=", "secret="].iter().any(|w| low.contains(w)) {
        return true;
    }
    // a.b.c.d with every part 0-255 (version numbers like 1.2.3 have three parts).
    low.split(|c: char| !(c.is_ascii_digit() || c == '.')).any(|w| {
        let p: Vec<&str> = w.trim_matches('.').split('.').collect();
        p.len() == 4 && p.iter().all(|x| !x.is_empty() && x.len() <= 3 && x.parse::<u16>().is_ok_and(|n| n <= 255))
    })
}

fn changed_ms(p: &Path) -> i64 {
    fs::symlink_metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn fresh(updated: i64) -> bool {
    updated > 0 && crate::now_ms() - updated < FRESH_MS
}

fn read_small(p: &Path) -> Option<String> {
    let m = fs::symlink_metadata(p).ok()?;
    if !m.is_file() || m.len() > MAX_FILE {
        return None;
    }
    fs::read_to_string(p).ok()
}

/// Every skill folder (one holding a SKILL.md) at most SKILL_DEPTH folders below `from`. Links are never followed;
/// the same skill found twice (same name and text) is listed once.
pub fn scan_skills(from: &Path) -> Vec<FoundSkill> {
    let mut out: Vec<FoundSkill> = vec![];
    let mut seen: Vec<(String, String)> = vec![];
    let mut stack = vec![(from.to_path_buf(), 0usize)];
    let mut visits = 0;
    while let Some((dir, depth)) = stack.pop() {
        visits += 1;
        if out.len() >= MAX_FOUND || visits > MAX_VISITS {
            break;
        }
        if let Some(text) = read_small(&dir.join("SKILL.md")) {
            let (kv, body) = parse(&text);
            let get = |k: &str| kv.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
            let name = get("name").and_then(|n| slug(&n)).or_else(|| dir.file_name().and_then(|n| n.to_str()).and_then(slug));
            if let Some(name) = name.filter(|_| !body.trim().is_empty()) {
                let key = (name.clone(), body.trim().to_string());
                if !seen.contains(&key) {
                    seen.push(key);
                    let claude_only = CLAUDE_ONLY.contains(&name.as_str()) || body.contains("mcp__") || body.contains("ToolSearch");
                    let place = dir.strip_prefix(from).map(|p| p.display().to_string()).unwrap_or_default();
                    out.push(FoundSkill { id: 0, name, description: get("description").unwrap_or_default().chars().take(300).collect(), place, claude_only, dir: dir.clone() });
                }
            }
            continue; // a skill's own sub-folders are its files, not more skills
        }
        if depth >= SKILL_DEPTH {
            continue;
        }
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        let mut subs: Vec<PathBuf> = rd.flatten().take(MAX_FOUND).map(|e| e.path()).filter(|p| is_real_dir(p)).collect();
        subs.sort();
        subs.reverse(); // the stack pops the last one first: keep the list alphabetical
        stack.extend(subs.into_iter().map(|p| (p, depth + 1)));
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    for (i, s) in out.iter_mut().enumerate() {
        s.id = i;
    }
    out
}

#[derive(Debug, Clone, Serialize)]
pub struct FoundMemory {
    pub id: usize,
    /// "Claude Code · this project", "Claude Code · global", "Claude Code · CLAUDE.md", "Codex · AGENTS.md".
    pub source: String,
    pub name: String,
    pub description: String,
    pub kind: String,
    pub chars: usize,
    /// Pre-ticked: what fits the scope being imported into and changed in the last 30 days (older notes are often
    /// outdated: his ~/.claude/memory was last written in June, when it still said ServBay and CWP).
    pub ticked: bool,
    /// When the file it comes from last changed (ms since 1970; 0 = unknown).
    pub updated: i64,
    /// Looks like it holds a server address, an ssh login or a key: never pre-ticked (memory reaches every AI
    /// that answers in PhDeskAI, outside API providers included).
    pub private: bool,
    /// What will be saved: one or more (name, text) parts, each within MAX_MEMORY.
    #[serde(skip)]
    pub parts: Vec<(String, String)>,
    pub part_count: usize,
}

/// Claude Code's folder name for a project: every character that is not a letter or digit becomes '-'.
/// On Windows (`C:\Users\me\app` → "C--Users-me-app") a `\\?\` prefix of a real path is left out first.
pub fn claude_project_dir(path: &str) -> String {
    #[cfg(windows)]
    let plain = crate::paths::plain_windows_path(std::path::Path::new(path)).to_string_lossy().into_owned();
    #[cfg(windows)]
    let path = plain.as_str();
    path.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// One-fact memory files (front matter name/description/type) in a folder; MEMORY.md is only their index.
fn memory_files(dir: &Path, source: &str, ticked: bool, out: &mut Vec<FoundMemory>) {
    // A link (to the folder or to any file in it) is never followed: only what really sits there is offered.
    if !is_real_dir(dir) {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut files: Vec<PathBuf> = rd.flatten().take(MAX_FOUND).map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "md") && !p.ends_with("MEMORY.md")).collect();
    files.sort();
    for f in files {
        let Some(text) = read_small(&f) else { continue };
        let (kv, body) = parse(&text);
        let get = |k: &str| kv.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
        let Some(name) = get("name").and_then(|n| slug(&n)).or_else(|| f.file_stem().and_then(|n| n.to_str()).and_then(slug)) else { continue };
        if body.trim().is_empty() {
            continue;
        }
        let description = get("description").unwrap_or_default();
        let kind = get("type").unwrap_or_else(|| "note".into());
        let updated = changed_ms(&f);
        push_found(out, source, &name, &description, &kind, body.trim(), ticked && fresh(updated), updated);
    }
}

#[allow(clippy::too_many_arguments)]
fn push_found(out: &mut Vec<FoundMemory>, source: &str, name: &str, description: &str, kind: &str, body: &str, ticked: bool, updated: i64) {
    let parts = split_parts(name, body);
    if parts.is_empty() || out.len() >= MAX_FOUND {
        return;
    }
    let private = looks_private(body);
    let ticked = ticked && !private;
    out.push(FoundMemory {
        id: out.len(),
        source: source.into(),
        name: name.into(),
        description: description.chars().take(200).collect(),
        kind: kind.into(),
        chars: body.chars().count(),
        ticked,
        updated,
        private,
        part_count: parts.len(),
        parts,
    });
}

/// A long text cut into memories of at most MAX_MEMORY characters, at headings or blank lines where possible.
/// Nothing is lost or changed: the parts put back together are exactly the (trimmed) text.
pub fn split_parts(name: &str, body: &str) -> Vec<(String, String)> {
    let body = body.trim();
    if body.is_empty() {
        return vec![];
    }
    let len = |x: &str| x.chars().count();
    // Blocks: runs of lines that end after a blank line or before a "### " heading. Each line keeps its "\n".
    let mut blocks: Vec<String> = vec![];
    let mut b = String::new();
    for line in body.split_inclusive('\n') {
        if line.starts_with("### ") && !b.trim().is_empty() {
            blocks.push(std::mem::take(&mut b));
        }
        b.push_str(line);
        if line.trim().is_empty() && !b.trim().is_empty() {
            blocks.push(std::mem::take(&mut b));
        }
    }
    if !b.is_empty() {
        blocks.push(b);
    }
    // Pieces no longer than PART: a block, or for a too-long block its lines, or for a too-long line its characters.
    let mut pieces: Vec<String> = vec![];
    for b in blocks {
        if len(&b) <= PART {
            pieces.push(b);
            continue;
        }
        for line in b.split_inclusive('\n') {
            let chars: Vec<char> = line.chars().collect();
            for c in chars.chunks(PART) {
                pieces.push(c.iter().collect());
            }
        }
    }
    let mut chunks: Vec<String> = vec![];
    let mut cur = String::new();
    for p in pieces {
        // A bit of leftover whitespace (a line break after a cut line) stays with the part before it: never a part
        // of its own. PART keeps 40 characters of room; the "(Part N of M)" line needs under 20.
        let spare = p.trim().is_empty() && len(&cur) + len(&p) <= PART + 20;
        if !cur.is_empty() && !spare && len(&cur) + len(&p) > PART {
            chunks.push(std::mem::take(&mut cur));
        }
        cur.push_str(&p);
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    let n = chunks.len();
    chunks
        .into_iter()
        .enumerate()
        .map(|(i, c)| {
            let nm = if i == 0 { name.to_string() } else { let t = format!("-{}", i + 1); format!("{}{t}", name.chars().take(60 - t.len()).collect::<String>().trim_end_matches('-')) };
            let c = if n > 1 { format!("(Part {} of {n})\n{c}", i + 1) } else { c };
            (nm, c)
        })
        .collect()
}

/// A markdown file cut at its "## " headings (not inside code blocks). Text before the first heading is "intro".
pub fn sections(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    let mut title = String::from("intro");
    let mut cur = String::new();
    let mut fence = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            fence = !fence;
        }
        if !fence && line.starts_with("## ") {
            if !cur.trim().is_empty() {
                out.push((title.clone(), cur.trim().to_string()));
            }
            title = line[3..].trim().to_string();
            cur = String::new();
            continue;
        }
        cur.push_str(line);
        cur.push('\n');
    }
    if !cur.trim().is_empty() {
        out.push((title, cur.trim().to_string()));
    }
    out
}

fn file_sections(path: &Path, source: &str, prefix: &str, ticked: bool, out: &mut Vec<FoundMemory>) {
    let Some(text) = read_small(path) else { return };
    let updated = changed_ms(path);
    let ticked = ticked && fresh(updated);
    for (title, body) in sections(&text) {
        let clean: String = title.chars().filter(|c| c.is_alphanumeric() || c.is_whitespace() || "-—/.,()&'`".contains(*c)).collect();
        let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
        let Some(name) = slug(&format!("{prefix} {clean}")) else { continue };
        let body = format!("## {title}\n{body}");
        push_found(out, source, &name, &clean, "user", &body, ticked, updated);
    }
}

/// Claude Code's knowledge notes (~/.claude/knowledge/*.md): one item per file, never pre-ticked (they are long
/// reference files; the user picks the ones they need).
fn knowledge_files(dir: &Path, source: &str, out: &mut Vec<FoundMemory>) {
    if !is_real_dir(dir) {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut files: Vec<PathBuf> = rd.flatten().take(MAX_FOUND).map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "md")).collect();
    files.sort();
    for f in files {
        let Some(text) = read_small(&f) else { continue };
        let Some(stem) = f.file_stem().and_then(|n| n.to_str()) else { continue };
        let Some(name) = slug(&format!("knowledge {stem}")) else { continue };
        let first = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").trim_start_matches('#').trim().to_string();
        push_found(out, source, &name, &first, "reference", text.trim(), false, changed_ms(&f));
    }
}

/// What can be imported into memory. `project_path` = the PhDeskAI project being imported into (None = global).
pub fn scan_memory(home: &Path, project_path: Option<&str>) -> Vec<FoundMemory> {
    let mut out = vec![];
    let claude = home.join(".claude");
    if let Some(p) = project_path {
        memory_files(&claude.join("projects").join(claude_project_dir(p)).join("memory"), "Claude Code · this project", true, &mut out);
    }
    // CLAUDE.md first: it holds the user's current standing rules (ticked when importing into global memory).
    file_sections(&claude.join("CLAUDE.md"), "Claude Code · CLAUDE.md", "claude", project_path.is_none(), &mut out);
    memory_files(&claude.join("memory"), "Claude Code · global memory", project_path.is_none(), &mut out);
    knowledge_files(&claude.join("knowledge"), "Claude Code · knowledge notes", &mut out);
    file_sections(&home.join(".codex").join("AGENTS.md"), "Codex · AGENTS.md", "codex", false, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_project_folder_name() {
        assert_eq!(claude_project_dir("/Users/x/BHServe/www/phdeskai"), "-Users-x-BHServe-www-phdeskai");
        assert_eq!(claude_project_dir("/a/b.c d"), "-a-b-c-d");
        #[cfg(windows)]
        {
            assert_eq!(claude_project_dir(r"C:\Users\benja\BHServe\www\x"), "C--Users-benja-BHServe-www-x");
            assert_eq!(claude_project_dir(r"\\?\C:\Users\benja\x"), "C--Users-benja-x");
        }
    }

    #[test]
    fn long_text_is_split_without_losing_anything() {
        let para = "word ".repeat(300); // 1,500 chars
        let body = (0..8).map(|i| format!("### H{i}\n{para}")).collect::<Vec<_>>().join("\n\n");
        let parts = split_parts("big", &body);
        assert!(parts.len() > 1);
        assert_eq!(parts[0].0, "big");
        assert_eq!(parts[1].0, "big-2");
        for (_, t) in &parts {
            assert!(t.chars().count() <= MAX_MEMORY, "{}", t.chars().count());
        }
        let joined: String = parts.iter().map(|(_, t)| t.as_str()).collect();
        for i in 0..8 {
            assert!(joined.contains(&format!("### H{i}")));
        }
        assert_eq!(joined.matches("word").count(), 8 * 300);
        // Put back together, the parts are exactly the text (blank-line runs and code kept as they were).
        let text = format!("a\n\n\n```\nx\n\n\ny\n```\n{}\n{}\nend", "z".repeat(PART), "q ".repeat(3000));
        let parts = split_parts("t", &text);
        let back: String = parts.iter().map(|(_, t)| t.split_once('\n').unwrap().1).collect();
        assert_eq!(back, text);
        assert!(parts.iter().all(|(_, t)| t.chars().count() <= MAX_MEMORY && t.split_once('\n').unwrap().1.trim().len() > 0));
        // One line longer than a memory is cut too, nothing dropped.
        let one = "x".repeat(MAX_MEMORY * 2 + 5);
        let p = split_parts("one", &one);
        assert_eq!(p.iter().map(|(_, t)| t.matches('x').count()).sum::<usize>(), MAX_MEMORY * 2 + 5);
    }

    #[test]
    fn old_notes_unticked_claude_md_and_knowledge_listed() {
        let h = std::env::temp_dir().join(format!("phdeskai-imp-{}", crate::new_id()));
        let c = h.join(".claude");
        fs::create_dir_all(c.join("memory")).unwrap();
        fs::create_dir_all(c.join("knowledge")).unwrap();
        fs::write(c.join("CLAUDE.md"), "## Rules\nuse BHServe\n").unwrap();
        fs::write(c.join("memory/old.md"), "---\nname: old\ndescription: d\n---\nServBay\n").unwrap();
        fs::write(c.join("memory/new.md"), "---\nname: new\ndescription: d\n---\nBHPanel\n").unwrap();
        fs::write(c.join("knowledge/whmcs.md"), "# WHMCS traps\nbody\n").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(60 * 86_400);
        fs::File::options().write(true).open(c.join("memory/old.md")).unwrap().set_modified(old).unwrap();
        let f = scan_memory(&h, None);
        let t = |n: &str| f.iter().find(|x| x.name == n).map(|x| x.ticked);
        assert_eq!(t("claude-rules"), Some(true));
        assert_eq!(t("new"), Some(true));
        assert_eq!(t("old"), Some(false));
        assert_eq!(t("knowledge-whmcs"), Some(false));
        assert!(f.iter().all(|x| x.updated > 0));
        assert!(looks_private("server 203.0.113.45 nl") && looks_private("ssh -p 22 x") && !looks_private("llama.cpp v1.1.1 and 2026-12-11"));
        // Into a project: CLAUDE.md is global rules, so not pre-ticked there.
        assert!(scan_memory(&h, Some("/p")).iter().all(|x| !x.ticked));
        fs::remove_dir_all(&h).unwrap();
    }

    #[test]
    fn sections_skip_headings_inside_code() {
        let s = sections("intro text\n## A\none\n```\n## not a heading\n```\n## B\ntwo\n");
        let titles: Vec<_> = s.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(titles, ["intro", "A", "B"]);
        assert!(s[1].1.contains("## not a heading"));
    }

    #[test]
    fn skills_are_found_three_folders_deep_once() {
        let d = std::env::temp_dir().join(format!("phdeskai-skscan-{}", crate::new_id()));
        let mk = |rel: &str, name: &str, body: &str| {
            let p = d.join(rel);
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join("SKILL.md"), format!("---\nname: {name}\ndescription: d {name}\n---\n{body}\n")).unwrap();
        };
        mk("synced/abc/pdf", "pdf", "read pdfs");
        mk("synced/.bucket-abc/pdf", "pdf", "read pdfs"); // the same skill again
        mk("synced/abc/computer-use", "computer-use", "use mcp__computer-use__screenshot");
        mk("a/b/c/d/too-deep", "deep", "x");
        let found = scan_skills(&d);
        let names: Vec<_> = found.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["computer-use", "pdf"]);
        assert!(found[0].claude_only && !found[1].claude_only);
        let _ = fs::remove_dir_all(&d);
    }
}
