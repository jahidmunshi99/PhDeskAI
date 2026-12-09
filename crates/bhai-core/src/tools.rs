//! The tools the model may call. Read-only tools run at once; `write_file` / `edit_file` are PLANNED
//! first (the diff is shown for approval) and applied only after the user allows them; `run_command`
//! always waits for approval. Every path goes through `ProjectRoot`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::model::{Mode, ToolRecord, ToolStatus};
use crate::paths::ProjectRoot;
use crate::shell::{cap_text, CommandOutput};
use crate::{Error, Result};

const MAX_TEXT_FILE: u64 = 4 * 1024 * 1024;
const READ_DEFAULT_LINES: usize = 250;
const READ_MAX_CHARS: usize = 24_000;

pub struct ToolOutcome {
    /// What the model sees.
    pub model_text: String,
    pub record: ToolRecord,
    /// Pictures the model sees with it (data: URLs), e.g. a browser screenshot.
    pub images: Vec<String>,
}

impl ToolOutcome {
    pub fn ok(name: &str, summary: String, model_text: String, display: String) -> Self {
        ToolOutcome {
            model_text,
            record: ToolRecord { name: name.into(), summary, status: ToolStatus::Ok, diff: None, output: cap_text(&display, 16_000), meta: None },
            images: vec![],
        }
    }
    pub fn err(name: &str, summary: String, msg: String) -> Self {
        ToolOutcome {
            model_text: format!("Error: {msg}"),
            record: ToolRecord { name: name.into(), summary, status: ToolStatus::Error, diff: None, output: msg, meta: None },
            images: vec![],
        }
    }
    pub fn denied(name: &str, summary: String, reason: &str) -> Self {
        let reason = reason.trim();
        let model_text = if reason.is_empty() {
            "The user declined this action. Do not retry it; ask what they would like instead.".to_string()
        } else {
            format!("The user declined this action and said: {reason}")
        };
        ToolOutcome {
            model_text,
            record: ToolRecord { name: name.into(), summary, status: ToolStatus::Denied, diff: None, output: reason.to_string(), meta: None },
            images: vec![],
        }
    }
}

pub struct PlannedEdit {
    pub rel: String,
    pub abs: PathBuf,
    /// None = the file does not exist yet.
    pub old: Option<String>,
    pub new: String,
    pub diff: String,
    pub summary: String,
}

pub enum Planned {
    Done(ToolOutcome),
    Edit(PlannedEdit),
    /// `background`: a long-running task (dev server, watcher) that keeps running after the answer step.
    Command { command: String, timeout_secs: u32, summary: String, background: bool },
}

pub fn definitions(mode: &Mode) -> Value {
    let mut tools = vec![
        json!({"type":"function","function":{
            "name":"list_files",
            "description":"List files and folders in the project (respects .gitignore). Paths are relative to the project root.",
            "parameters":{"type":"object","properties":{
                "path":{"type":"string","description":"Folder to list, relative to the project root. Default: the root."},
                "depth":{"type":"integer","description":"How many levels deep, 1-4. Default 2."}}}}}),
        json!({"type":"function","function":{
            "name":"read_file",
            "description":"Read a text file from the project. Lines come back numbered as `N| text`; the numbers are not part of the file.",
            "parameters":{"type":"object","properties":{
                "path":{"type":"string"},
                "start_line":{"type":"integer","description":"First line to read (1-based). Default 1."},
                "max_lines":{"type":"integer","description":"How many lines. Default 250."}},
                "required":["path"]}}}),
        json!({"type":"function","function":{
            "name":"search",
            "description":"Search the text of project files. Returns `path:line: text` for each match.",
            "parameters":{"type":"object","properties":{
                "pattern":{"type":"string","description":"Text to find (or a regular expression if regex is true)."},
                "regex":{"type":"boolean"},
                "ignore_case":{"type":"boolean"},
                "path":{"type":"string","description":"Limit the search to this folder or file."}},
                "required":["pattern"]}}}),
    ];
    if *mode == Mode::Work {
        tools.push(json!({"type":"function","function":{
            "name":"edit_file",
            "description":"Replace exact text in an existing file. old_text must match the file exactly (without the line-number prefix) and be unique unless replace_all is true. Prefer this over write_file for changes to existing files.",
            "parameters":{"type":"object","properties":{
                "path":{"type":"string"},
                "old_text":{"type":"string"},
                "new_text":{"type":"string"},
                "replace_all":{"type":"boolean"}},
                "required":["path","old_text","new_text"]}}}));
        tools.push(json!({"type":"function","function":{
            "name":"write_file",
            "description":"Create a new file, or replace a whole file, with the given content.",
            "parameters":{"type":"object","properties":{
                "path":{"type":"string"},
                "content":{"type":"string"}},
                "required":["path","content"]}}}));
        tools.push(json!({"type":"function","function":{
            "name":"run_command",
            "description":"Run a shell command in the project folder (the user approves it first). Use for tests, builds, git status, package managers. Not interactive: stdin is empty.",
            "parameters":{"type":"object","properties":{
                "command":{"type":"string"},
                "description":{"type":"string","description":"What the command does in 3-8 plain words, shown to the user, e.g. \"Check the shop page loads\""},
                "timeout_seconds":{"type":"integer"}},
                "required":["command"]}}}));
    }
    Value::Array(tools)
}

fn s<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(Value::as_str)
}
fn n(a: &Value, k: &str) -> Option<i64> {
    a.get(k).and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())))
}
fn b(a: &Value, k: &str) -> bool {
    a.get(k).map(|v| v.as_bool().unwrap_or_else(|| v.as_str() == Some("true"))).unwrap_or(false)
}

/// Plan (and for read-only tools, run) one call.
pub fn plan(root: &ProjectRoot, mode: &Mode, name: &str, args_text: &str, default_timeout: u32, cancel: &CancellationToken) -> Planned {
    let args: Value = if args_text.trim().is_empty() {
        json!({})
    } else {
        match serde_json::from_str(args_text) {
            Ok(v) => v,
            Err(e) => return Planned::Done(ToolOutcome::err(name, name.to_string(), format!("arguments are not valid JSON ({e}). Send a JSON object."))),
        }
    };
    let write_tool = matches!(name, "edit_file" | "write_file" | "run_command" | "start_task");
    if write_tool && *mode != Mode::Work {
        return Planned::Done(ToolOutcome::err(name, name.into(), "this chat is in Chat mode (read-only). Tell the user what to change, or ask them to switch to Work mode.".into()));
    }
    match name {
        "list_files" => Planned::Done(list_files(root, s(&args, "path").unwrap_or("."), n(&args, "depth").unwrap_or(2), cancel)),
        "read_file" => match s(&args, "path") {
            Some(p) => Planned::Done(read_file(root, p, n(&args, "start_line").unwrap_or(1), n(&args, "max_lines").unwrap_or(READ_DEFAULT_LINES as i64))),
            None => Planned::Done(ToolOutcome::err(name, "read_file".into(), "path is required".into())),
        },
        "search" => match s(&args, "pattern") {
            Some(p) if !p.is_empty() => Planned::Done(search(root, p, b(&args, "regex"), b(&args, "ignore_case"), s(&args, "path").unwrap_or("."), cancel)),
            _ => Planned::Done(ToolOutcome::err(name, "search".into(), "pattern is required".into())),
        },
        "write_file" => match (s(&args, "path"), s(&args, "content")) {
            (Some(p), Some(c)) => plan_write(root, p, c),
            _ => Planned::Done(ToolOutcome::err(name, "write_file".into(), "path and content are required".into())),
        },
        "edit_file" => match (s(&args, "path"), s(&args, "old_text"), s(&args, "new_text")) {
            (Some(p), Some(o), Some(nw)) => plan_edit(root, p, o, nw, b(&args, "replace_all")),
            _ => Planned::Done(ToolOutcome::err(name, "edit_file".into(), "path, old_text and new_text are required".into())),
        },
        "run_command" => match s(&args, "command") {
            Some(c) if !c.trim().is_empty() => {
                let t = n(&args, "timeout_seconds").map(|t| t.clamp(5, 3600) as u32).unwrap_or(default_timeout);
                // The user sees the model's short description; the command itself is shown when opened.
                let summary = match s(&args, "description").map(|d| first_line(d.trim(), 100)) {
                    Some(d) if !d.is_empty() => d,
                    _ => format!("$ {}", first_line(c, 160)),
                };
                Planned::Command { command: c.to_string(), timeout_secs: t, summary, background: false }
            }
            _ => Planned::Done(ToolOutcome::err(name, "run_command".into(), "command is required".into())),
        },
        "start_task" => match s(&args, "command") {
            Some(c) if !c.trim().is_empty() => {
                let summary = match s(&args, "description").map(|d| first_line(d.trim(), 100)) {
                    Some(d) if !d.is_empty() => d,
                    _ => format!("$ {}", first_line(c, 160)),
                };
                Planned::Command { command: c.to_string(), timeout_secs: 0, summary, background: true }
            }
            _ => Planned::Done(ToolOutcome::err(name, "start_task".into(), "command is required".into())),
        },
        other => Planned::Done(ToolOutcome::err(other, other.into(), format!("unknown tool `{other}`. Available: list_files, read_file, search{}.", if *mode == Mode::Work { ", edit_file, write_file, run_command" } else { "" }))),
    }
}

fn first_line(s: &str, max: usize) -> String {
    let l = s.lines().next().unwrap_or("");
    let mut out: String = l.chars().take(max).collect();
    if out.len() < l.len() || s.lines().count() > 1 {
        out.push('…');
    }
    out
}

fn walker(dir: &Path, depth: Option<usize>) -> ignore::Walk {
    let mut w = ignore::WalkBuilder::new(dir);
    w.hidden(false).git_ignore(true).git_global(true).git_exclude(true).parents(true).follow_links(false).max_depth(depth);
    w.filter_entry(|e| {
        let n = e.file_name().to_string_lossy();
        !(n == ".git" || n == "node_modules" || n == ".DS_Store" || n.ends_with(".noindex"))
    });
    w.build()
}

/// Time + Stop bound for directory walks on big projects.
struct WalkBudget<'a> {
    until: std::time::Instant,
    cancel: &'a CancellationToken,
}
impl<'a> WalkBudget<'a> {
    fn new(cancel: &'a CancellationToken) -> Self {
        WalkBudget { until: std::time::Instant::now() + std::time::Duration::from_secs(10), cancel }
    }
    fn spent(&self) -> bool {
        self.cancel.is_cancelled() || std::time::Instant::now() > self.until
    }
}

pub fn list_files(root: &ProjectRoot, path: &str, depth: i64, cancel: &CancellationToken) -> ToolOutcome {
    let summary = format!("List {}", if path.is_empty() { "." } else { path });
    let dir = match root.resolve_existing(path) {
        Ok(d) if d.is_dir() => d,
        Ok(_) => return ToolOutcome::err("list_files", summary, format!("{path} is a file; use read_file")),
        Err(e) => return ToolOutcome::err("list_files", summary, e.to_string()),
    };
    let depth = depth.clamp(1, 4) as usize;
    let mut lines = vec![];
    let mut more = 0usize;
    let budget = WalkBudget::new(cancel);
    for e in walker(&dir, Some(depth)).flatten() {
        if e.depth() == 0 {
            continue;
        }
        if lines.len() >= 300 {
            more += 1;
            // Counting the rest is cheap but not free: stop counting at a bound.
            if more >= 5000 || budget.spent() {
                lines.push("… and more (list a sub-folder)".into());
                more = 0;
                break;
            }
            continue;
        }
        if budget.spent() {
            lines.push("[listing stopped early]".into());
            break;
        }
        let rel = root.rel(e.path());
        if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            lines.push(format!("{rel}/"));
        } else {
            let size = e.metadata().map(|m| m.len()).unwrap_or(0);
            lines.push(format!("{rel} ({})", human(size)));
        }
    }
    if more > 0 {
        lines.push(format!("… and {more} more (list a sub-folder)"));
    }
    if lines.is_empty() {
        lines.push("(empty)".into());
    }
    let text = lines.join("\n");
    ToolOutcome::ok("list_files", summary, text.clone(), text)
}

fn human(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / 1048576.0)
    }
}

/// Read a text file (refusing binaries and huge files).
pub fn read_text(abs: &Path) -> Result<String> {
    let meta = fs::metadata(abs)?;
    if meta.is_dir() {
        return Err(Error::msg("it is a folder; use list_files"));
    }
    if meta.len() > MAX_TEXT_FILE {
        return Err(Error::msg(format!("file is {} — too big to read", human(meta.len()))));
    }
    let bytes = fs::read(abs)?;
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return Err(Error::msg("binary file"));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// For files BHAI will WRITE: invalid UTF-8 is refused, because a lossy read followed by a write would
/// silently replace those bytes.
pub fn read_text_strict(abs: &Path) -> Result<String> {
    let meta = fs::metadata(abs)?;
    if meta.is_dir() {
        return Err(Error::msg("it is a folder"));
    }
    if meta.len() > MAX_TEXT_FILE {
        return Err(Error::msg(format!("file is {} — too big to edit", human(meta.len()))));
    }
    let bytes = fs::read(abs)?;
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return Err(Error::msg("binary file"));
    }
    String::from_utf8(bytes).map_err(|_| Error::msg("the file is not UTF-8 text (another encoding); BHAI will not edit it, to avoid corrupting it"))
}

pub fn read_file(root: &ProjectRoot, path: &str, start: i64, max_lines: i64) -> ToolOutcome {
    let abs = match root.resolve_existing(path) {
        Ok(a) => a,
        Err(e) => return ToolOutcome::err("read_file", format!("Read {path}"), e.to_string()),
    };
    let rel = root.rel(&abs);
    let text = match read_text(&abs) {
        Ok(t) => t,
        Err(e) => return ToolOutcome::err("read_file", format!("Read {rel}"), e.to_string()),
    };
    let total = text.lines().count();
    let start = (start.max(1) as usize).min(total.max(1));
    let max_lines = max_lines.clamp(1, 2000) as usize;
    let mut out = String::new();
    let mut last = start - 1;
    for (i, line) in text.lines().enumerate().skip(start - 1).take(max_lines) {
        let piece = format!("{}| {}\n", i + 1, line);
        if out.len() + piece.len() > READ_MAX_CHARS {
            break;
        }
        out.push_str(&piece);
        last = i + 1;
    }
    let summary = if start == 1 && last >= total { format!("Read {rel}") } else { format!("Read {rel} (lines {start}-{last})") };
    let mut model = format!("{rel} — {total} lines\n{out}");
    if last < total {
        model.push_str(&format!("[showing lines {start}-{last} of {total}; call read_file with start_line={} for more]", last + 1));
    }
    if total == 0 {
        model = format!("{rel} is empty");
    }
    ToolOutcome::ok("read_file", summary, model, String::new())
}

pub fn search(root: &ProjectRoot, pattern: &str, regex: bool, ignore_case: bool, path: &str, cancel: &CancellationToken) -> ToolOutcome {
    let summary = format!("Search “{}”{}", first_line(pattern, 60), if path == "." || path.is_empty() { String::new() } else { format!(" in {path}") });
    let src = if regex { pattern.to_string() } else { regex::escape(pattern) };
    let re = match regex::RegexBuilder::new(&src).case_insensitive(ignore_case).size_limit(1 << 20).build() {
        Ok(r) => r,
        Err(e) => return ToolOutcome::err("search", summary, format!("bad pattern: {e}")),
    };
    let base = match root.resolve_existing(path) {
        Ok(b) => b,
        Err(e) => return ToolOutcome::err("search", summary, e.to_string()),
    };
    let mut hits = vec![];
    let mut files = 0usize;
    let mut scanned = 0usize;
    let mut cut_short = false;
    let budget = WalkBudget::new(cancel);
    'outer: for e in walker(&base, None).flatten() {
        if !e.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        scanned += 1;
        if scanned > 30_000 || budget.spent() {
            cut_short = true;
            break;
        }
        if e.metadata().map(|m| m.len() > 1024 * 1024).unwrap_or(true) {
            continue;
        }
        let Ok(bytes) = fs::read(e.path()) else { continue };
        if bytes[..bytes.len().min(8192)].contains(&0) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        let rel = root.rel(e.path());
        let mut found = false;
        for (i, line) in text.lines().enumerate() {
            if re.is_match(line) {
                found = true;
                let l: String = line.trim().chars().take(200).collect();
                hits.push(format!("{rel}:{}: {l}", i + 1));
                if hits.len() >= 80 {
                    hits.push("[stopped at 80 matches; narrow the search]".into());
                    break 'outer;
                }
            }
        }
        if found {
            files += 1;
        }
    }
    let mut text = if hits.is_empty() { "No matches.".to_string() } else { hits.join("\n") };
    if cut_short {
        text.push_str("\n[search stopped early (time or file limit); narrow it with `path`]");
    }
    let disp = format!("{} match(es) in {files} file(s)", hits.len().min(80));
    ToolOutcome::ok("search", summary, text, disp)
}

/// The whole diff: an approval card never hides part of a change. Larger changes are refused
/// (`too_big_to_review`) instead of being shown cut.
pub fn unified_diff(rel: &str, old: &str, new: &str) -> String {
    let d = similar::TextDiff::from_lines(old, new);
    d.unified_diff().context_radius(3).header(&format!("a/{rel}"), &format!("b/{rel}")).to_string()
}

/// Largest diff an approval card shows (the whole of it).
pub const MAX_REVIEW_DIFF: usize = 300_000;

fn too_big_to_review(name: &str, rel: &str, diff: &str) -> Option<Planned> {
    (diff.len() > MAX_REVIEW_DIFF).then(|| {
        Planned::Done(ToolOutcome::err(
            name,
            format!("Change {rel}"),
            format!("this change is too large to review in one step ({} KB of diff); make it in smaller edits", diff.len() / 1024),
        ))
    })
}

/// Files that make other programs run code (git hooks and settings, editor tasks, direnv, agent settings):
/// a change to them always asks, even in Accept edits and Auto. So does replacing an executable file.
pub fn needs_own_approval(rel: &str, abs: &Path) -> bool {
    let parts: Vec<String> = rel.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".").map(|p| p.to_ascii_lowercase()).collect();
    const DIRS: &[&str] = &[".git", ".husky", ".vscode", ".idea", ".claude", ".cursor", ".devcontainer", ".githooks", ".zed", ".fleet"];
    const FILES: &[&str] = &[".envrc", ".gitmodules", ".gitattributes", ".npmrc", ".yarnrc", ".yarnrc.yml", ".pre-commit-config.yaml", ".lefthook.yml", "lefthook.yml", ".bashrc", ".zshrc", ".profile"];
    if parts.iter().any(|p| DIRS.contains(&p.as_str())) || parts.last().is_some_and(|f| FILES.contains(&f.as_str())) {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::metadata(abs).is_ok_and(|m| m.permissions().mode() & 0o111 != 0) {
            return true;
        }
    }
    false
}

fn plan_write(root: &ProjectRoot, path: &str, content: &str) -> Planned {
    let abs = match root.resolve_for_write(path) {
        Ok(a) => a,
        Err(e) => return Planned::Done(ToolOutcome::err("write_file", format!("Write {path}"), e.to_string())),
    };
    let rel = root.rel(&abs);
    let old = if abs.exists() {
        match read_text_strict(&abs) {
            Ok(t) => Some(t),
            Err(e) => return Planned::Done(ToolOutcome::err("write_file", format!("Write {rel}"), format!("cannot replace it: {e}"))),
        }
    } else {
        None
    };
    let diff = unified_diff(&rel, old.as_deref().unwrap_or(""), content);
    if let Some(p) = too_big_to_review("write_file", &rel, &diff) {
        return p;
    }
    let summary = if old.is_some() { format!("Rewrite {rel}") } else { format!("Create {rel}") };
    Planned::Edit(PlannedEdit { rel, abs, old, new: content.to_string(), diff, summary })
}

fn plan_edit(root: &ProjectRoot, path: &str, old_text: &str, new_text: &str, replace_all: bool) -> Planned {
    let abs = match root.resolve_existing(path) {
        Ok(a) => a,
        Err(e) => return Planned::Done(ToolOutcome::err("edit_file", format!("Edit {path}"), format!("{e}. To create a file use write_file."))),
    };
    let rel = root.rel(&abs);
    let summary = format!("Edit {rel}");
    let current = match read_text_strict(&abs) {
        Ok(t) => t,
        Err(e) => return Planned::Done(ToolOutcome::err("edit_file", summary, e.to_string())),
    };
    if old_text.is_empty() {
        return Planned::Done(ToolOutcome::err("edit_file", summary, "old_text is empty".into()));
    }
    // Windows line endings: let a \n-only old_text match a CRLF file.
    let (old_t, new_t) = if !current.contains(old_text) && current.contains("\r\n") && !old_text.contains('\r') {
        (old_text.replace('\n', "\r\n"), new_text.replace('\n', "\r\n"))
    } else {
        (old_text.to_string(), new_text.to_string())
    };
    let count = current.matches(&old_t).count();
    if count == 0 {
        return Planned::Done(ToolOutcome::err("edit_file", summary, format!("old_text was not found in {rel}. Read the file again and copy the text exactly (without the `N| ` line-number prefix).")));
    }
    if count > 1 && !replace_all {
        return Planned::Done(ToolOutcome::err("edit_file", summary, format!("old_text appears {count} times in {rel}. Include more surrounding lines so it is unique, or set replace_all.")));
    }
    let new = if replace_all { current.replace(&old_t, &new_t) } else { current.replacen(&old_t, &new_t, 1) };
    if new == current {
        return Planned::Done(ToolOutcome::err("edit_file", summary, "the edit changes nothing".into()));
    }
    let diff = unified_diff(&rel, &current, &new);
    if let Some(p) = too_big_to_review("edit_file", &rel, &diff) {
        return p;
    }
    Planned::Edit(PlannedEdit { rel, abs, old: Some(current), new, diff, summary })
}

/// Apply an approved edit — only if the file is still exactly what was shown in the diff.
pub fn apply_edit(root: &ProjectRoot, e: &PlannedEdit) -> ToolOutcome {
    let name = if e.summary.starts_with("Edit") { "edit_file" } else { "write_file" };
    // Re-resolve now: a folder swapped for a symlink since the diff was shown must not redirect the write.
    match root.resolve_for_write(&e.rel) {
        Ok(p) if p == e.abs => {}
        _ => return ToolOutcome::err(name, e.summary.clone(), format!("{} moved or changed since the diff was shown; nothing was written.", e.rel)),
    }
    let now = if e.abs.exists() { read_text_strict(&e.abs).ok() } else { None };
    if now != e.old {
        return ToolOutcome::err(name, e.summary.clone(), format!("{} changed on disk after the diff was shown; nothing was written. Read it again.", e.rel));
    }
    // Write through the folder's REAL path, checked to be inside the project right now: a link swapped in
    // after the check above can no longer redirect the temp file or the rename. (What remains is a
    // microsecond window that only a process already running as the user could hit — and such a process
    // can write those files itself anyway.)
    let target = match e.abs.parent().map(|p| {
        let _ = fs::create_dir_all(p);
        fs::canonicalize(p)
    }) {
        Some(Ok(dir)) if dir.starts_with(root.path()) => dir.join(e.abs.file_name().unwrap_or_default()),
        _ => return ToolOutcome::err(name, e.summary.clone(), format!("{} is no longer inside the project; nothing was written.", e.rel)),
    };
    if let Err(err) = write_atomic(&target, e.new.as_bytes()) {
        return ToolOutcome::err(name, e.summary.clone(), format!("could not write {}: {err}", e.rel));
    }
    let lines = e.new.lines().count();
    let mut o = ToolOutcome::ok(name, e.summary.clone(), format!("{} saved ({lines} lines).", e.rel), String::new());
    o.record.diff = Some(e.diff.clone());
    o
}

fn write_atomic(abs: &Path, data: &[u8]) -> std::io::Result<()> {
    let dir = abs.parent().ok_or_else(|| std::io::Error::other("no parent"))?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{}.bhai-{}", abs.file_name().unwrap_or_default().to_string_lossy(), crate::new_id()));
    {
        let mut f = fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    if let Ok(m) = fs::metadata(abs) {
        let _ = fs::set_permissions(&tmp, m.permissions());
    }
    if let Err(e) = fs::rename(&tmp, abs) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

pub fn command_outcome(summary: String, command: &str, o: &CommandOutput) -> ToolOutcome {
    let mut head = match (o.cancelled, o.timed_out, o.exit_code) {
        (true, _, _) => "Stopped by the user.".to_string(),
        (_, true, _) => format!("Timed out after {:.0}s and was stopped.", o.ms as f64 / 1000.0),
        (_, _, Some(c)) => format!("Exit code {c}."),
        _ => "Ended by a signal.".to_string(),
    };
    head.push_str(&format!(" ({:.1}s)", o.ms as f64 / 1000.0));
    let body = if o.output.trim().is_empty() { "(no output)".to_string() } else { o.output.clone() };
    let model = format!("{head}\n{}", cap_text(&body, 12_000));
    let status_ok = !o.cancelled && !o.timed_out && o.exit_code == Some(0);
    let mut out = ToolOutcome::ok("run_command", summary, model, format!("$ {command}\n{head}\n{body}"));
    if !status_ok {
        out.record.status = ToolStatus::Error;
    }
    out
}

/// Compact project overview for the system prompt: top two levels + the start of AGENTS.md / CLAUDE.md.
pub fn project_overview(root: &ProjectRoot, max_chars: usize) -> String {
    let mut tree = String::new();
    let mut count = 0;
    for e in walker(root.path(), Some(2)).flatten() {
        if e.depth() == 0 {
            continue;
        }
        let rel = root.rel(e.path());
        let line = if e.file_type().map(|t| t.is_dir()).unwrap_or(false) { format!("{rel}/\n") } else { format!("{rel}\n") };
        if tree.len() + line.len() > max_chars {
            tree.push_str("…\n");
            break;
        }
        tree.push_str(&line);
        count += 1;
    }
    if count == 0 {
        tree.push_str("(empty folder)\n");
    }
    let mut notes = String::new();
    for f in ["AGENTS.md", "CLAUDE.md", ".github/copilot-instructions.md"] {
        if let Ok(abs) = root.resolve_existing(f) {
            if let Ok(t) = read_text(&abs) {
                let cut: String = t.chars().take(max_chars / 2).collect();
                notes = format!("\nProject notes from {f} (may be cut):\n{cut}\n");
                break;
            }
        }
    }
    format!("Top of the project tree:\n{tree}{notes}")
}

/// Files matching `query` (case-insensitive substring of the relative path), for @-mentions.
pub fn find_files(root: &ProjectRoot, query: &str, limit: usize) -> Vec<String> {
    let q = query.to_lowercase();
    let mut out: Vec<(usize, String)> = vec![];
    for (i, e) in walker(root.path(), Some(12)).flatten().enumerate() {
        if i > 20_000 {
            break;
        }
        if !e.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let rel = root.rel(e.path());
        let l = rel.to_lowercase();
        if q.is_empty() || l.contains(&q) {
            let fname_hit = l.rsplit('/').next().map(|f| f.contains(&q)).unwrap_or(false);
            out.push((if fname_hit { 0 } else { 1 } * 1000 + rel.len(), rel));
        }
    }
    out.sort();
    out.into_iter().take(limit).map(|(_, r)| r).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proj() -> (tempfile::TempDir, ProjectRoot) {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir(d.path().join("src")).unwrap();
        fs::write(d.path().join("src/a.txt"), "one\ntwo\nthree\ntwo\n").unwrap();
        let r = ProjectRoot::new(d.path().to_str().unwrap()).unwrap();
        (d, r)
    }

    #[test]
    fn edit_requires_unique_and_applies() {
        let (_d, r) = proj();
        match plan(&r, &Mode::Work, "edit_file", r#"{"path":"src/a.txt","old_text":"two","new_text":"2"}"#, 60, &tok()) {
            Planned::Done(o) => assert!(o.model_text.contains("2 times")),
            _ => panic!("must refuse a non-unique edit"),
        }
        match plan(&r, &Mode::Work, "edit_file", r#"{"path":"src/a.txt","old_text":"three","new_text":"3"}"#, 60, &tok()) {
            Planned::Edit(e) => {
                assert!(e.diff.contains("-three") && e.diff.contains("+3"));
                let o = apply_edit(&r, &e);
                assert_eq!(o.record.status, ToolStatus::Ok, "{}", o.model_text);
                assert_eq!(fs::read_to_string(r.path().join("src/a.txt")).unwrap(), "one\ntwo\n3\ntwo\n");
            }
            _ => panic!("expected an edit plan"),
        }
    }

    #[test]
    fn stale_edit_is_refused() {
        let (_d, r) = proj();
        let Planned::Edit(e) = plan(&r, &Mode::Work, "write_file", r#"{"path":"src/a.txt","content":"x"}"#, 60, &tok()) else { panic!() };
        fs::write(r.path().join("src/a.txt"), "changed meanwhile").unwrap();
        assert_eq!(apply_edit(&r, &e).record.status, ToolStatus::Error);
        assert_eq!(fs::read_to_string(r.path().join("src/a.txt")).unwrap(), "changed meanwhile");
    }

    #[test]
    fn chat_mode_cannot_write() {
        let (_d, r) = proj();
        for (t, a) in [("write_file", r#"{"path":"b.txt","content":"x"}"#), ("run_command", r#"{"command":"touch x"}"#)] {
            match plan(&r, &Mode::Chat, t, a, 60, &tok()) {
                Planned::Done(o) => assert_eq!(o.record.status, ToolStatus::Error),
                _ => panic!("chat mode must refuse {t}"),
            }
        }
        assert!(!r.path().join("b.txt").exists());
    }

    #[test]
    fn read_and_search() {
        let (_d, r) = proj();
        let o = read_file(&r, "src/a.txt", 2, 2);
        assert!(o.model_text.contains("2| two") && o.model_text.contains("start_line=4"));
        let s = search(&r, "thr", false, false, ".", &tok());
        assert!(s.model_text.contains("src/a.txt:3:"));
        assert!(read_file(&r, "../etc/passwd", 1, 10).model_text.starts_with("Error"));
    }

    #[test]
    fn non_utf8_files_are_not_edited() {
        let (_d, r) = proj();
        let latin1 = b"caf\xe9\nline\n";
        fs::write(r.path().join("l1.txt"), latin1).unwrap();
        for (t, a) in [("edit_file", r#"{"path":"l1.txt","old_text":"line","new_text":"x"}"#), ("write_file", r#"{"path":"l1.txt","content":"x"}"#)] {
            match plan(&r, &Mode::Work, t, a, 60, &tok()) {
                Planned::Done(o) => assert!(o.model_text.contains("not UTF-8"), "{}", o.model_text),
                _ => panic!("{t} must refuse a non-UTF-8 file"),
            }
        }
        assert_eq!(fs::read(r.path().join("l1.txt")).unwrap(), latin1);
    }

    #[cfg(unix)]
    #[test]
    fn folder_swapped_for_symlink_after_approval_is_refused() {
        let (_d, r) = proj();
        let outside = tempfile::tempdir().unwrap();
        let Planned::Edit(e) = plan(&r, &Mode::Work, "write_file", r#"{"path":"sub/new.txt","content":"x"}"#, 60, &tok()) else { panic!() };
        // Swap: `sub` becomes a symlink to a folder outside the project.
        std::os::unix::fs::symlink(outside.path(), r.path().join("sub")).unwrap();
        assert_eq!(apply_edit(&r, &e).record.status, ToolStatus::Error);
        assert!(!outside.path().join("new.txt").exists());
    }

    #[test]
    fn stopped_search_ends() {
        let (_d, r) = proj();
        let t = tok();
        t.cancel();
        let s = search(&r, "zzz", false, false, ".", &t);
        assert!(s.model_text.contains("stopped early"));
    }

    fn tok() -> CancellationToken {
        CancellationToken::new()
    }
}

#[cfg(test)]
mod own_approval_tests {
    use super::needs_own_approval;
    use std::path::Path;

    #[test]
    fn code_running_files_need_their_own_approval() {
        let none = Path::new("/nonexistent/x");
        for p in [".git/config", ".git/hooks/pre-commit", "sub/.git/config", ".husky/pre-commit", ".vscode/tasks.json", ".envrc", ".claude/settings.json", ".npmrc"] {
            assert!(needs_own_approval(p, none), "{p}");
        }
        for p in ["src/main.rs", "README.md", "package.json", ".gitignore", "github/x"] {
            assert!(!needs_own_approval(p, none), "{p}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let d = tempfile::tempdir().unwrap();
            let f = d.path().join("run.sh");
            std::fs::write(&f, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(needs_own_approval("run.sh", &f));
        }
    }
}

/// One entry of a folder, for the Files panel.
#[derive(Debug, Clone, serde::Serialize)]
pub struct DirEntry {
    pub name: String,
    /// Project-relative path ("src/app.ts").
    pub path: String,
    pub dir: bool,
    pub size: u64,
}

/// The folder `rel` of the project (inside it, same ignore rules as the model's tools), folders first.
pub fn list_dir(root: &ProjectRoot, rel: &str) -> Result<Vec<DirEntry>> {
    let dir = if rel.trim().is_empty() { root.path().to_path_buf() } else { root.resolve_existing(rel)? };
    if !dir.is_dir() {
        return Err(Error::msg("not a folder"));
    }
    let mut out = Vec::new();
    for e in walker(&dir, Some(1)).flatten().skip(1).take(5000) {
        let p = e.path();
        // Links are listed but never followed (and only when they stay inside the project).
        if root.resolve_existing(&root.rel(p)).is_err() {
            continue;
        }
        let md = match std::fs::symlink_metadata(p) {
            Ok(m) => m,
            Err(_) => continue,
        };
        let is_dir = p.is_dir() && !md.file_type().is_symlink();
        out.push(DirEntry { name: e.file_name().to_string_lossy().into_owned(), path: root.rel(p), dir: is_dir, size: if is_dir { 0 } else { md.len() } });
    }
    out.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(out)
}

/// A project file's text for the Files panel (at most 2 MB; binary files are refused).
pub fn view_file(root: &ProjectRoot, rel: &str) -> Result<String> {
    const MAX: u64 = 2 * 1024 * 1024;
    let p = root.resolve_existing(rel)?;
    let md = std::fs::metadata(&p)?;
    if !md.is_file() {
        return Err(Error::msg("not a file"));
    }
    if md.len() > MAX {
        return Err(Error::msg("this file is larger than 2 MB; open it in your editor"));
    }
    let bytes = std::fs::read(&p)?;
    if bytes.iter().take(8192).any(|b| *b == 0) {
        return Err(Error::msg("this looks like a binary file"));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}
