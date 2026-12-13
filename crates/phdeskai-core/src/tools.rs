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
            "description":"List files and folders in the project (respects .gitignore). Paths are relative to the project root. A path to a .zip file lists the files inside it.",
            "parameters":{"type":"object","properties":{
                "path":{"type":"string","description":"Folder to list, relative to the project root. Default: the root."},
                "depth":{"type":"integer","description":"How many levels deep, 1-4. Default 2."}}}}}),
        json!({"type":"function","function":{
            "name":"read_file",
            "description":"Read a file from the project as text: text and code files, and also PDF, Word (.docx), Excel (.xlsx/.xls), PowerPoint (.pptx) and RTF documents (their text; scanned PDF pages are read from the page pictures). A file inside a zip is read as \"archive.zip/inner/path\". Lines come back numbered as `N| text`; the numbers are not part of the file.",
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
        Ok(z) if z.to_string_lossy().to_ascii_lowercase().ends_with(".zip") => {
            return match crate::docs::zip_list(&z) {
                Ok((files, total)) => {
                    let rel = root.rel(&z);
                    let mut text = format!("{rel} — a zip with {} files. Read one with read_file \"{rel}/<name>\".\n", files.len());
                    for (name, size) in &files {
                        text.push_str(&format!("{name}  ({})\n", human(*size)));
                    }
                    if total > crate::docs::MAX_ZIP_ENTRIES {
                        text.push_str(&format!("[only the first {} of {total} entries are listed]\n", crate::docs::MAX_ZIP_ENTRIES));
                    }
                    ToolOutcome::ok("list_files", summary, text.clone(), text)
                }
                Err(e) => ToolOutcome::err("list_files", summary, e.to_string()),
            };
        }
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

/// Read a text file (refusing binaries and huge files). PDF, Word, Excel, PowerPoint and RTF files are read as
/// their text.
pub fn read_text(abs: &Path) -> Result<String> {
    let meta = fs::metadata(abs)?;
    if meta.is_dir() {
        return Err(Error::msg("it is a folder; use list_files"));
    }
    if crate::docs::kind_of(&abs.to_string_lossy()).is_some() {
        return crate::docs::read_file_text(abs).map(|t| t.as_ref().clone());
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

/// For files PhDeskAI will WRITE: invalid UTF-8 is refused, because a lossy read followed by a write would
/// silently replace those bytes.
pub fn read_text_strict(abs: &Path) -> Result<String> {
    let meta = fs::metadata(abs)?;
    if meta.is_dir() {
        return Err(Error::msg("it is a folder"));
    }
    if crate::docs::kind_of(&abs.to_string_lossy()).is_some() {
        return Err(Error::msg("it is a document (PDF/Word/Excel…): PhDeskAI can read it but not change it in place; write a new file with make_file instead"));
    }
    if meta.len() > MAX_TEXT_FILE {
        return Err(Error::msg(format!("file is {} — too big to edit", human(meta.len()))));
    }
    let bytes = fs::read(abs)?;
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return Err(Error::msg("binary file"));
    }
    String::from_utf8(bytes).map_err(|_| Error::msg("the file is not UTF-8 text (another encoding); PhDeskAI will not edit it, to avoid corrupting it"))
}

pub fn read_file(root: &ProjectRoot, path: &str, start: i64, max_lines: i64) -> ToolOutcome {
    // "a.zip/inner/file" reads a file inside a zip (in memory; nothing is unpacked to disk).
    let inside = crate::docs::zip_split(path).and_then(|(z, inner)| root.resolve_existing(z).ok().filter(|a| a.is_file()).map(|a| (a, inner)));
    let (rel, text) = if let Some((zip, inner)) = inside {
        let rel = format!("{}/{inner}", root.rel(&zip));
        match crate::docs::zip_read(&zip, inner) {
            Ok(t) => (rel, t),
            Err(e) => return ToolOutcome::err("read_file", format!("Read {rel}"), e.to_string()),
        }
    } else {
        let abs = match root.resolve_existing(path) {
            Ok(a) => a,
            Err(e) => return ToolOutcome::err("read_file", format!("Read {path}"), e.to_string()),
        };
        let rel = root.rel(&abs);
        match read_text(&abs) {
            Ok(t) => (rel, t),
            Err(e) => return ToolOutcome::err("read_file", format!("Read {rel}"), e.to_string()),
        }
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
    // Windows has no "executable" bit: a file runs by its ending. Replacing an existing one asks.
    #[cfg(windows)]
    if windows_runs_by_ending(rel) && fs::metadata(abs).is_ok_and(|m| m.is_file()) {
        return true;
    }
    false
}

/// File endings Windows runs (or opens as settings/shortcuts) on a double click. `.js` is left out on purpose:
/// it is ordinary source code in nearly every project.
pub fn windows_runs_by_ending(rel: &str) -> bool {
    const RUNS: &[&str] = &[
        "exe", "com", "bat", "cmd", "ps1", "psm1", "psd1", "vbs", "vbe", "jse", "wsf", "wsh", "msi", "msp", "scr", "pif", "lnk", "reg", "hta",
        "cpl", "msc", "appref-ms", "settingcontent-ms",
    ];
    let name = rel.rsplit(['/', '\\']).next().unwrap_or("");
    name.rsplit_once('.').is_some_and(|(_, e)| RUNS.contains(&e.to_ascii_lowercase().as_str()))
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
    // Rewriting a file that uses Windows line endings keeps them (the model writes \n only), so the diff
    // shows the real change instead of every line.
    let fixed;
    let content = match &old {
        Some(o) if mostly_crlf(o) && !content.contains('\r') => {
            fixed = content.replace('\n', "\r\n");
            fixed.as_str()
        }
        _ => content,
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
    // Windows line endings: let a \n-only old_text match a CRLF file, and keep the file's own endings in the
    // lines it adds (read_file shows lines without their \r, so the model never writes one).
    let plain = !old_text.contains('\r') && !new_text.contains('\r');
    let (old_t, new_t) = if plain && !current.contains(old_text) && current.contains("\r\n") {
        (old_text.replace('\n', "\r\n"), new_text.replace('\n', "\r\n"))
    } else if plain && !old_text.contains('\n') && mostly_crlf(&current) {
        (old_text.to_string(), new_text.replace('\n', "\r\n"))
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

/// Most of the text's line breaks are Windows ones (\r\n).
fn mostly_crlf(t: &str) -> bool {
    let crlf = t.matches("\r\n").count();
    crlf > 0 && crlf * 2 >= t.matches('\n').count()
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
        crate::paths::real_path(p)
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
    let tmp = dir.join(format!(".{}.phdeskai-{}", abs.file_name().unwrap_or_default().to_string_lossy(), crate::new_id()));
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
        // The command ran and ended with its own exit code: not a failure of PhDeskAI (the chat shows a quiet
        // "exit N"); stops, timeouts and signals stay errors.
        if let (false, false, Some(c)) = (o.cancelled, o.timed_out, o.exit_code) {
            out.record.meta = Some(json!({ "exit": c }));
        }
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
    fn zips_and_documents_are_read_but_never_edited() {
        use std::io::Write;
        let (d, r) = proj();
        let mut w = zip::ZipWriter::new(fs::File::create(d.path().join("client.zip")).unwrap());
        w.start_file("notes/brief.txt", zip::write::SimpleFileOptions::default()).unwrap();
        w.write_all(b"The client wants blue.").unwrap();
        w.finish().unwrap();
        let o = list_files(&r, "client.zip", 2, &tok());
        assert!(o.model_text.contains("notes/brief.txt"), "{}", o.model_text);
        let o = read_file(&r, "client.zip/notes/brief.txt", 1, 50);
        assert!(o.model_text.contains("1| The client wants blue."), "{}", o.model_text);
        // A zip outside the project stays out of reach, also through the inner-path form.
        let o = read_file(&r, "../other.zip/a.txt", 1, 50);
        assert_eq!(o.record.status, ToolStatus::Error);
        // Documents are read-only: an edit is refused before any approval.
        fs::write(d.path().join("offer.docx"), b"PK\x03\x04").unwrap();
        match plan(&r, &Mode::Work, "edit_file", r#"{"path":"offer.docx","old_text":"a","new_text":"b"}"#, 60, &tok()) {
            Planned::Done(o) => assert!(o.model_text.contains("document"), "{}", o.model_text),
            _ => panic!("must refuse to edit a document"),
        }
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
    fn crlf_files_keep_their_line_endings() {
        let (_d, r) = proj();
        fs::write(r.path().join("w.txt"), "one\r\ntwo\r\nthree\r\n").unwrap();
        let edit = |args: &str| match plan(&r, &Mode::Work, "edit_file", args, 60, &tok()) {
            Planned::Edit(e) => e,
            _ => panic!("expected an edit plan for {args}"),
        };
        // A multi-line old_text written with \n only.
        let e = edit(r#"{"path":"w.txt","old_text":"one\ntwo","new_text":"one\nuno\ntwo"}"#);
        assert_eq!(e.new, "one\r\nuno\r\ntwo\r\nthree\r\n");
        // A one-line old_text whose replacement adds a line.
        let e = edit(r#"{"path":"w.txt","old_text":"three","new_text":"three\nfour"}"#);
        assert_eq!(e.new, "one\r\ntwo\r\nthree\r\nfour\r\n");
        assert_eq!(apply_edit(&r, &e).record.status, ToolStatus::Ok);
        assert_eq!(fs::read(r.path().join("w.txt")).unwrap(), b"one\r\ntwo\r\nthree\r\nfour\r\n");
        // Rewriting the whole file keeps its endings, and the diff shows only the real change.
        let Planned::Edit(w) = plan(&r, &Mode::Work, "write_file", r#"{"path":"w.txt","content":"one\ntwo\nTHREE\nfour\n"}"#, 60, &tok()) else { panic!() };
        assert_eq!(w.new, "one\r\ntwo\r\nTHREE\r\nfour\r\n");
        assert_eq!(w.diff.matches("\n-").count(), 1, "{}", w.diff);
        // A \n file stays \n.
        let e = edit(r#"{"path":"src/a.txt","old_text":"one","new_text":"one\nhalf"}"#);
        assert_eq!(e.new, "one\nhalf\ntwo\nthree\ntwo\n");
    }

    #[test]
    fn windows_endings_that_run() {
        for p in ["build.bat", "x/Setup.EXE", "a\\b.ps1", "run.cmd", "x.lnk", "fix.reg"] {
            assert!(windows_runs_by_ending(p), "{p}");
        }
        for p in ["app.js", "main.rs", "bat", "README.md", "x.exe.txt"] {
            assert!(!windows_runs_by_ending(p), "{p}");
        }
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

// ---------------------------------------------------------------------------------------------------------
// ask_user: multiple-choice questions for the user, shown as a card; the answer ends there.

/// Limits for `ask_user` (the card stays readable on a phone-sized window).
pub const ASK_MAX_QUESTIONS: usize = 4;
pub const ASK_MAX_OPTIONS: usize = 4;
const ASK_QUESTION_CHARS: usize = 300;
const ASK_OPTION_CHARS: usize = 120;

/// The model text of a successful `ask_user`.
pub const ASK_USER_REPLY: &str = "The user will answer with their next message. End your answer now.";

pub fn ask_user_definition() -> Value {
    json!({"type":"function","function":{
        "name":"ask_user",
        "description":"Ask the user 1-4 multiple-choice questions when you need their decision before going on. Each question has 2-4 short options; mark the one you recommend. The user sees them as buttons and answers with their next message (e.g. \"1/a, 2/b\"). This ENDS your answer: call it last, and do not write the questions again in text.",
        "parameters":{"type":"object","properties":{
            "questions":{"type":"array","minItems":1,"maxItems":ASK_MAX_QUESTIONS,"items":{"type":"object","properties":{
                "question":{"type":"string"},
                "options":{"type":"array","minItems":2,"maxItems":ASK_MAX_OPTIONS,"items":{"type":"object","properties":{
                    "label":{"type":"string"},
                    "recommended":{"type":"boolean"}},"required":["label"]}}},
                "required":["question","options"]}}},
            "required":["questions"]}}})
}

/// One line, whitespace folded, at most `max` characters (else an error naming `what`).
fn ask_text(v: Option<&Value>, what: &str, max: usize) -> std::result::Result<String, String> {
    let s = v.and_then(Value::as_str).unwrap_or("");
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.is_empty() {
        return Err(format!("{what} is empty"));
    }
    if s.chars().count() > max {
        return Err(format!("{what} is longer than {max} characters"));
    }
    Ok(s)
}

/// Checks and normalises `ask_user`'s arguments into the card's shape:
/// `{"questions":[{"n":1,"text":…,"options":[{"key":"a","label":…,"recommended":bool}]}]}`.
/// At most one option per question is recommended (the first one marked).
pub fn ask_user_questions(args: &str) -> std::result::Result<Value, String> {
    let v: Value = serde_json::from_str(if args.trim().is_empty() { "{}" } else { args }).map_err(|e| format!("bad arguments: {e}"))?;
    let qs = v.get("questions").and_then(Value::as_array).ok_or("questions is required")?;
    if qs.is_empty() || qs.len() > ASK_MAX_QUESTIONS {
        return Err(format!("ask 1-{ASK_MAX_QUESTIONS} questions"));
    }
    let mut out = Vec::new();
    for (i, q) in qs.iter().enumerate() {
        let n = i + 1;
        let text = ask_text(q.get("question"), &format!("question {n}"), ASK_QUESTION_CHARS)?;
        let opts = q.get("options").and_then(Value::as_array).ok_or(format!("question {n} has no options"))?;
        if opts.len() < 2 || opts.len() > ASK_MAX_OPTIONS {
            return Err(format!("question {n} needs 2-{ASK_MAX_OPTIONS} options"));
        }
        let mut seen_rec = false;
        let mut options = Vec::new();
        for (j, o) in opts.iter().enumerate() {
            let key = ((b'a' + j as u8) as char).to_string();
            // A plain string is accepted as the label (small models often send that).
            let (label, rec) = match o {
                Value::String(_) => (ask_text(Some(o), &format!("option {n}{key}"), ASK_OPTION_CHARS)?, false),
                _ => (ask_text(o.get("label"), &format!("option {n}{key}"), ASK_OPTION_CHARS)?, o.get("recommended").and_then(Value::as_bool).unwrap_or(false)),
            };
            let rec = rec && !seen_rec;
            seen_rec |= rec;
            options.push(json!({"key": key, "label": label, "recommended": rec}));
        }
        out.push(json!({"n": n, "text": text, "options": options}));
    }
    Ok(json!({ "questions": out }))
}

/// The `ask_user` step: the card's data goes in the record's meta; the model is told to stop.
pub fn ask_user(args: &str) -> ToolOutcome {
    let name = "ask_user";
    match ask_user_questions(args) {
        Ok(meta) => {
            let qs = meta["questions"].as_array().cloned().unwrap_or_default();
            let mut shown = String::new();
            for q in &qs {
                shown.push_str(&format!("{}. {}\n", q["n"], q["text"].as_str().unwrap_or("")));
                for o in q["options"].as_array().into_iter().flatten() {
                    let rec = if o["recommended"].as_bool() == Some(true) { " (recommended)" } else { "" };
                    shown.push_str(&format!("   {}) {}{rec}\n", o["key"].as_str().unwrap_or(""), o["label"].as_str().unwrap_or("")));
                }
            }
            let summary = if qs.len() == 1 {
                format!("Asked: {}", qs[0]["text"].as_str().unwrap_or("").chars().take(90).collect::<String>())
            } else {
                format!("Asked {} questions", qs.len())
            };
            let mut o = ToolOutcome::ok(name, summary, ASK_USER_REPLY.into(), shown.trim_end().to_string());
            o.record.meta = Some(meta);
            o
        }
        Err(e) => ToolOutcome::err(name, "Ask the user".into(), format!("{e}. Fix the arguments and call ask_user again, or ask in plain text.")),
    }
}

// ---------------------------------------------------------------------------------------------------------
// Picture previews of steps, and removing a chat's scratch folder.

/// Largest picture a step preview loads.
pub const STEP_PICTURE_MAX: u64 = 15 * 1024 * 1024;

/// The picture type from the file's first bytes (never from its name).
pub fn picture_mime(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// Whether a path's name ends like a picture (png, jpg, jpeg, webp, gif).
pub fn has_picture_ending(p: &str) -> bool {
    let l = p.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".webp", ".gif"].iter().any(|e| l.ends_with(e))
}

/// A picture a step names, for its preview. `path` is absolute or relative to `roots[0]` (the project); the
/// file must be a regular file whose REAL path (links resolved) is inside one of `roots` (the chat's project
/// folder and its own scratch folder), with a picture ending, picture bytes and at most 15 MB.
/// Returns the bytes and their type.
pub fn step_picture(path: &str, roots: &[&Path]) -> Result<(Vec<u8>, &'static str)> {
    use std::io::Read;
    let path = path.trim();
    if path.is_empty() || path.contains('\0') || !has_picture_ending(path) {
        return Err(Error::msg("not a picture"));
    }
    let p = Path::new(path);
    // Windows: a network or device path would be contacted/opened by the checks below themselves.
    if crate::paths::remote_or_device_path(p) {
        return Err(Error::msg("not a picture of this chat"));
    }
    let full = if p.is_absolute() {
        p.to_path_buf()
    } else {
        match roots.first() {
            Some(r) => r.join(p),
            None => return Err(Error::msg("not a picture of this chat")),
        }
    };
    let real = crate::paths::real_path(&full).map_err(|_| Error::msg("no such picture"))?;
    let canon_roots: Vec<PathBuf> = roots.iter().filter_map(|r| fs::canonicalize(r).ok()).collect();
    let inside = |p: &Path| canon_roots.iter().any(|r| p.starts_with(r) && p != r.as_path()) && has_picture_ending(&p.to_string_lossy());
    if !inside(&real) {
        return Err(Error::msg("not a picture of this chat"));
    }
    // Opened without following a link at the last step; then the OPEN file's own real path is checked again
    // (a folder above it swapped for a link after the check above would otherwise lead outside).
    #[cfg(test)]
    picture_and_ask_tests::after_picture_check();
    // (Unix: O_NOFOLLOW + O_NONBLOCK, so a pipe with a picture name does not hang the open; it is refused
    // below. Windows: links and junctions at the last step are refused.)
    let f = crate::paths::open_read_nofollow(&real).map_err(|_| Error::msg("no such picture"))?;
    let md = f.metadata()?;
    if !md.is_file() {
        return Err(Error::msg("not a file"));
    }
    {
        let now = crate::paths::opened_path(&f).ok_or_else(|| Error::msg("no such picture"))?;
        if !inside(&now) {
            return Err(Error::msg("not a picture of this chat"));
        }
    }
    if md.len() > STEP_PICTURE_MAX {
        return Err(Error::msg("the picture is too big to preview"));
    }
    let mut bytes = Vec::with_capacity(md.len() as usize);
    f.take(STEP_PICTURE_MAX + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > STEP_PICTURE_MAX {
        return Err(Error::msg("the picture is too big to preview"));
    }
    let mime = picture_mime(&bytes).ok_or_else(|| Error::msg("this file is not a picture"))?;
    Ok((bytes, mime))
}

/// Removes `dir` and everything under it WITHOUT following links: a link is removed as a link, never its
/// target; files and folders elsewhere are never touched. `dir` itself must be a real folder (not a link),
/// and so must the folder that holds it (for a chat's scratch folder: `<data>/scratch`): a link there is
/// refused, so a same-named folder at the link's target is never removed. Only the path ABOVE the holding
/// folder (the data folder, which the caller trusts and which may itself be a link) is followed.
/// Missing = nothing to do.
/// On unix the walk goes through held folder handles (openat with O_NOFOLLOW|O_DIRECTORY, unlinkat), so a
/// folder swapped for a link while the walk runs is removed as a link, never entered.
#[cfg(unix)]
pub fn remove_tree_no_follow(dir: &Path) -> std::io::Result<()> {
    use std::ffi::{CStr, CString};
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;

    fn check(r: libc::c_int) -> io::Result<()> {
        if r < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
    fn open_dir_at(at: RawFd, name: &CStr) -> io::Result<OwnedFd> {
        // SAFETY: name is NUL-terminated; the returned fd is owned below.
        let fd = unsafe { libc::openat(at, name.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
    fn is_dir_at(at: RawFd, name: &CStr) -> io::Result<bool> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        check(unsafe { libc::fstatat(at, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) })?;
        Ok(st.st_mode & libc::S_IFMT == libc::S_IFDIR)
    }
    fn clear_errno() {
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
        unsafe {
            *libc::__error() = 0
        };
        #[cfg(any(target_os = "linux", target_os = "android"))]
        unsafe {
            *libc::__errno_location() = 0
        };
    }
    /// The names in an open folder (without "." and ".."), read from a duplicate of its handle.
    fn names(fd: RawFd) -> io::Result<Vec<CString>> {
        let dup = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
        if dup < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fdopendir takes ownership of `dup` on success; on failure it is closed here.
        let d = unsafe { libc::fdopendir(dup) };
        if d.is_null() {
            let e = io::Error::last_os_error();
            unsafe { libc::close(dup) };
            return Err(e);
        }
        unsafe { libc::rewinddir(d) };
        let mut out = Vec::new();
        let res = loop {
            clear_errno();
            let ent = unsafe { libc::readdir(d) };
            if ent.is_null() {
                let e = io::Error::last_os_error();
                break if e.raw_os_error().unwrap_or(0) != 0 { Err(e) } else { Ok(()) };
            }
            // SAFETY: d_name is NUL-terminated inside the entry readdir returned.
            let n = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) };
            let b = n.to_bytes();
            if b != b"." && b != b".." {
                out.push(n.to_owned());
            }
        };
        unsafe { libc::closedir(d) };
        res.map(|_| out)
    }
    fn walk(fd: RawFd, depth: usize) -> io::Result<()> {
        if depth > 64 {
            return Err(io::Error::other("folders nested too deep"));
        }
        for name in names(fd)? {
            let is_dir = match is_dir_at(fd, &name) {
                Ok(d) => d,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            if is_dir {
                #[cfg(test)]
                picture_and_ask_tests::before_dir_open(std::ffi::OsStr::from_bytes(name.to_bytes()));
                match open_dir_at(fd, &name) {
                    Ok(sub) => {
                        walk(sub.as_raw_fd(), depth + 1)?;
                        drop(sub);
                        check(unsafe { libc::unlinkat(fd, name.as_ptr(), libc::AT_REMOVEDIR) })?;
                    }
                    // No longer a folder (swapped for a link or a file): the entry itself goes, never its target.
                    Err(e) if matches!(e.raw_os_error(), Some(libc::ELOOP) | Some(libc::ENOTDIR)) => {
                        check(unsafe { libc::unlinkat(fd, name.as_ptr(), 0) })?;
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            } else {
                // Files, links (to files or folders), sockets…: the entry itself goes.
                match check(unsafe { libc::unlinkat(fd, name.as_ptr(), 0) }) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    r => r?,
                }
            }
        }
        Ok(())
    }

    let name = dir.file_name().ok_or_else(|| io::Error::other("not a folder"))?;
    let cname = CString::new(name.as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let parent = match dir.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    // The holding folder is opened without following a link as its last part: if it was replaced by a link,
    // a same-named folder at the link's target must not be removed. Everything from here on goes through
    // this handle and the ones under it, so a swap after this point cannot redirect the removal either.
    let cparent = CString::new(parent.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let parent_fd = match open_dir_at(libc::AT_FDCWD, &cparent) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) if matches!(e.raw_os_error(), Some(libc::ELOOP) | Some(libc::ENOTDIR)) => {
            return Err(io::Error::other("the folder that holds it is not a real folder"));
        }
        Err(e) => return Err(e),
    };
    let root = match open_dir_at(parent_fd.as_raw_fd(), &cname) {
        Ok(r) => r,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) if matches!(e.raw_os_error(), Some(libc::ELOOP) | Some(libc::ENOTDIR)) => return Err(io::Error::other("not a folder")),
        Err(e) => return Err(e),
    };
    walk(root.as_raw_fd(), 0)?;
    drop(root);
    check(unsafe { libc::unlinkat(parent_fd.as_raw_fd(), cname.as_ptr(), libc::AT_REMOVEDIR) })
}

/// Windows: the folder and the one holding it must be real folders (not links or junctions); the tree is
/// then removed by `std::fs::remove_dir_all`, which on Windows works through open handles and removes links
/// and junctions as links, never what they point to, even when an entry is swapped for one mid-way.
#[cfg(windows)]
pub fn remove_tree_no_follow(dir: &Path) -> std::io::Result<()> {
    let real_dir = |p: &Path| fs::symlink_metadata(p).map(|m| m.file_type().is_dir() && !m.file_type().is_symlink());
    if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        match real_dir(parent) {
            Ok(true) => {}
            Ok(false) => return Err(std::io::Error::other("the folder that holds it is not a real folder")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        }
    }
    match real_dir(dir) {
        Ok(true) => {}
        Ok(false) => return Err(std::io::Error::other("not a folder")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    }
    fs::remove_dir_all(dir)
}

/// Path-based fallback where folder handles are not available.
#[cfg(not(any(unix, windows)))]
pub fn remove_tree_no_follow(dir: &Path) -> std::io::Result<()> {
    // The holding folder must be a real folder too (a link there would lead to a same-named folder elsewhere).
    if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        match fs::symlink_metadata(parent) {
            Ok(m) if m.file_type().is_dir() => {}
            Ok(_) => return Err(std::io::Error::other("the folder that holds it is not a real folder")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        }
    }
    let md = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if !md.file_type().is_dir() {
        return Err(std::io::Error::other("not a folder"));
    }
    fn walk(dir: &Path, depth: usize) -> std::io::Result<()> {
        if depth > 64 {
            return Err(std::io::Error::other("folders nested too deep"));
        }
        for e in fs::read_dir(dir)? {
            let p = e?.path();
            let ft = fs::symlink_metadata(&p)?.file_type();
            if ft.is_dir() {
                walk(&p, depth + 1)?;
                fs::remove_dir(&p)?;
            } else {
                // Files, links (to files or folders), sockets…: the entry itself goes.
                fs::remove_file(&p)?;
            }
        }
        Ok(())
    }
    walk(dir, 0)?;
    fs::remove_dir(dir)
}

#[cfg(test)]
mod picture_and_ask_tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

    thread_local! {
        static PICTURE_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
        static DIR_HOOK: std::cell::RefCell<Option<Box<dyn FnMut(&std::ffi::OsStr)>>> = const { std::cell::RefCell::new(None) };
    }

    /// Runs once, between step_picture's confinement check and its open: lets a test swap a folder in that window.
    pub(super) fn after_picture_check() {
        if let Some(f) = PICTURE_HOOK.with(|h| h.borrow_mut().take()) {
            f();
        }
    }

    /// Runs for every sub-folder remove_tree_no_follow found, after it was seen as a folder and before it is opened.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(super) fn before_dir_open(name: &std::ffi::OsStr) {
        DIR_HOOK.with(|h| {
            if let Some(f) = h.borrow_mut().as_mut() {
                f(name);
            }
        });
    }

    #[cfg(unix)]
    #[test]
    fn step_picture_refuses_a_folder_swapped_for_a_link_after_the_check() {
        let base = tempfile::tempdir().unwrap();
        let proj = base.path().join("proj");
        let scratch = base.path().join("scratch/chat1");
        let outdir = base.path().join("elsewhere");
        for d in [proj.join("sub"), scratch.clone(), outdir.clone()] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(proj.join("sub/pic.png"), PNG).unwrap();
        fs::write(outdir.join("pic.png"), b"\x89PNG\r\n\x1a\nOUTSIDE").unwrap();
        let roots = [proj.as_path(), scratch.as_path()];
        let (p, o) = (proj.clone(), outdir.clone());
        PICTURE_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                fs::rename(p.join("sub"), p.join("sub-old")).unwrap();
                std::os::unix::fs::symlink(&o, p.join("sub")).unwrap();
            }))
        });
        let r = step_picture("sub/pic.png", &roots);
        assert!(r.is_err(), "read a picture outside the chat's folders: {:?}", r.map(|(b, _)| String::from_utf8_lossy(&b).into_owned()));
        // Without a swap the same picture still reads.
        fs::remove_file(proj.join("sub")).unwrap();
        fs::rename(proj.join("sub-old"), proj.join("sub")).unwrap();
        assert!(step_picture("sub/pic.png", &roots).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn scratch_removal_survives_a_folder_swapped_for_a_link_mid_walk() {
        let base = tempfile::tempdir().unwrap();
        let keep = base.path().join("keep");
        fs::create_dir_all(keep.join("sub")).unwrap();
        fs::write(keep.join("precious.txt"), "x").unwrap();
        fs::write(keep.join("sub/also.txt"), "y").unwrap();
        let s = base.path().join("scratch/c1");
        fs::create_dir_all(s.join("a/b")).unwrap();
        fs::write(s.join("a/b/f.txt"), "z").unwrap();
        let (sa, moved, k) = (s.join("a"), base.path().join("moved-a"), keep.clone());
        let mut done = false;
        DIR_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |name| {
                if !done && name == "a" {
                    done = true;
                    fs::rename(&sa, &moved).unwrap();
                    std::os::unix::fs::symlink(&k, &sa).unwrap();
                }
            }))
        });
        let r = remove_tree_no_follow(&s);
        DIR_HOOK.with(|h| *h.borrow_mut() = None);
        assert!(keep.join("precious.txt").is_file(), "followed the swapped link and deleted outside files");
        assert!(keep.join("sub/also.txt").is_file(), "followed the swapped link and deleted outside files");
        // The swapped-in link was removed as a link and the rest of the walk finished.
        r.unwrap();
        assert!(fs::symlink_metadata(&s).is_err());
        assert!(base.path().join("moved-a/b/f.txt").is_file());
    }

    #[test]
    fn step_pictures_stay_inside_the_chats_folders() {
        let base = tempfile::tempdir().unwrap();
        let proj = base.path().join("proj");
        let scratch = base.path().join("scratch/chat1");
        let other = base.path().join("scratch/chat2");
        for d in [&proj, &scratch, &other] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(proj.join("shot.png"), PNG).unwrap();
        fs::write(scratch.join("s.png"), PNG).unwrap();
        fs::write(other.join("o.png"), PNG).unwrap();
        fs::write(base.path().join("out.png"), PNG).unwrap();
        fs::write(proj.join("fake.png"), b"#!/bin/sh\necho hi\n").unwrap();
        fs::write(proj.join("real.txt"), PNG).unwrap();
        let roots = [proj.as_path(), scratch.as_path()];
        // Inside: relative to the project, absolute in the project, absolute in this chat's scratch.
        assert_eq!(step_picture("shot.png", &roots).unwrap().1, "image/png");
        assert!(step_picture(proj.join("shot.png").to_str().unwrap(), &roots).is_ok());
        assert!(step_picture(scratch.join("s.png").to_str().unwrap(), &roots).is_ok());
        // Out: traversal, another chat's scratch, a file outside, wrong bytes, wrong ending.
        assert!(step_picture("../out.png", &roots).is_err());
        assert!(step_picture(other.join("o.png").to_str().unwrap(), &roots).is_err());
        assert!(step_picture(base.path().join("out.png").to_str().unwrap(), &roots).is_err());
        assert!(step_picture("fake.png", &roots).is_err());
        assert!(step_picture("real.txt", &roots).is_err());
        #[cfg(unix)]
        {
            // A link inside that points out is judged by where it really goes.
            std::os::unix::fs::symlink(base.path().join("out.png"), proj.join("link.png")).unwrap();
            assert!(step_picture("link.png", &roots).is_err());
            std::os::unix::fs::symlink(&other, proj.join("dirlink")).unwrap();
            assert!(step_picture("dirlink/o.png", &roots).is_err());
            // A link to a picture inside is fine.
            std::os::unix::fs::symlink(proj.join("shot.png"), proj.join("inlink.png")).unwrap();
            assert!(step_picture("inlink.png", &roots).is_ok());
        }
        // Too big.
        let mut big = PNG.to_vec();
        big.resize(STEP_PICTURE_MAX as usize + 10, 0);
        fs::write(proj.join("big.png"), big).unwrap();
        assert!(step_picture("big.png", &roots).is_err());
    }

    #[test]
    fn a_nonzero_exit_is_marked_but_the_model_text_is_unchanged() {
        let out = |exit_code, timed_out, cancelled| CommandOutput { exit_code, output: "boom".into(), timed_out, cancelled, ms: 1200 };
        let o = command_outcome("$ false".into(), "false", &out(Some(2), false, false));
        assert_eq!(o.record.status, ToolStatus::Error);
        assert_eq!(o.record.meta, Some(json!({"exit": 2})));
        assert!(o.model_text.starts_with("Exit code 2. (1.2s)\nboom"), "{}", o.model_text);
        // Success, a timeout, a stop and a signal carry no exit mark (the last three stay red).
        assert_eq!(command_outcome("$ true".into(), "true", &out(Some(0), false, false)).record.meta, None);
        for o in [out(None, true, false), out(Some(1), true, false), out(Some(1), false, true), out(None, false, false)] {
            let r = command_outcome("$ x".into(), "x", &o).record;
            assert_eq!(r.status, ToolStatus::Error);
            assert_eq!(r.meta, None);
        }
    }

    #[test]
    fn picture_bytes_are_recognised() {
        assert_eq!(picture_mime(PNG), Some("image/png"));
        assert_eq!(picture_mime(b"\xFF\xD8\xFF\xE0"), Some("image/jpeg"));
        assert_eq!(picture_mime(b"GIF89a.."), Some("image/gif"));
        assert_eq!(picture_mime(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(picture_mime(b"<svg"), None);
        assert_eq!(picture_mime(b""), None);
    }

    #[cfg(unix)]
    #[test]
    fn scratch_removal_never_follows_links() {
        let base = tempfile::tempdir().unwrap();
        let keep = base.path().join("keep");
        fs::create_dir_all(keep.join("sub")).unwrap();
        fs::write(keep.join("precious.txt"), "x").unwrap();
        fs::write(keep.join("sub/also.txt"), "y").unwrap();
        let s = base.path().join("scratch/c1");
        fs::create_dir_all(s.join("a/b")).unwrap();
        fs::write(s.join("a/b/f.txt"), "z").unwrap();
        fs::write(s.join("top.png"), PNG).unwrap();
        std::os::unix::fs::symlink(&keep, s.join("outdir")).unwrap();
        std::os::unix::fs::symlink(&keep, s.join("a/outdir2")).unwrap();
        std::os::unix::fs::symlink(keep.join("precious.txt"), s.join("a/file-link")).unwrap();
        remove_tree_no_follow(&s).unwrap();
        assert!(!s.exists() && fs::symlink_metadata(&s).is_err());
        assert!(keep.join("precious.txt").is_file() && keep.join("sub/also.txt").is_file());
        assert!(base.path().join("scratch").is_dir());
        // Missing: nothing to do. A link as the folder itself: refused, target kept.
        remove_tree_no_follow(&s).unwrap();
        std::os::unix::fs::symlink(&keep, base.path().join("scratch/c2")).unwrap();
        assert!(remove_tree_no_follow(&base.path().join("scratch/c2")).is_err());
        assert!(keep.join("precious.txt").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn scratch_removal_refuses_a_holding_folder_swapped_for_a_link() {
        // <data>/scratch replaced by a link to another place that has a folder with the chat's name.
        let base = tempfile::tempdir().unwrap();
        let elsewhere = base.path().join("elsewhere");
        fs::create_dir_all(elsewhere.join("c1/sub")).unwrap();
        fs::write(elsewhere.join("c1/precious.txt"), "x").unwrap();
        fs::write(elsewhere.join("c1/sub/also.txt"), "y").unwrap();
        let data = base.path().join("data");
        fs::create_dir_all(&data).unwrap();
        std::os::unix::fs::symlink(&elsewhere, data.join("scratch")).unwrap();
        let r = remove_tree_no_follow(&data.join("scratch/c1"));
        assert!(elsewhere.join("c1/precious.txt").is_file(), "went through the link and deleted a folder elsewhere");
        assert!(elsewhere.join("c1/sub/also.txt").is_file(), "went through the link and deleted a folder elsewhere");
        assert!(r.is_err(), "a link as the holding folder must be refused, not reported as done");
        // The link itself is left alone.
        assert!(fs::symlink_metadata(data.join("scratch")).unwrap().file_type().is_symlink());
        // The holding folder is a file: refused too.
        let data2 = base.path().join("data2");
        fs::create_dir_all(&data2).unwrap();
        fs::write(data2.join("scratch"), "not a folder").unwrap();
        assert!(remove_tree_no_follow(&data2.join("scratch/c1")).is_err());
        // The holding folder is missing: nothing to do.
        remove_tree_no_follow(&base.path().join("data3/scratch/c1")).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn scratch_removal_still_works_when_the_data_folder_itself_is_a_link() {
        // The data folder may be a link (moved to another disk): only the two last parts must be real folders.
        let base = tempfile::tempdir().unwrap();
        let real = base.path().join("real-data");
        fs::create_dir_all(real.join("scratch/c1/a")).unwrap();
        fs::write(real.join("scratch/c1/a/f.txt"), "z").unwrap();
        fs::create_dir_all(real.join("scratch/c2")).unwrap();
        std::os::unix::fs::symlink(&real, base.path().join("data")).unwrap();
        remove_tree_no_follow(&base.path().join("data/scratch/c1")).unwrap();
        assert!(fs::symlink_metadata(real.join("scratch/c1")).is_err());
        assert!(real.join("scratch/c2").is_dir());
    }

    #[test]
    fn ask_user_is_checked_and_normalised() {
        let ok = r#"{"questions":[{"question":"  Which   files? ","options":[{"label":"PDF","recommended":true},{"label":"Word","recommended":true},"Excel"]}]}"#;
        let m = ask_user_questions(ok).unwrap();
        let q = &m["questions"][0];
        assert_eq!(q["n"], 1);
        assert_eq!(q["text"], "Which files?");
        assert_eq!(q["options"][0]["key"], "a");
        assert_eq!(q["options"][0]["recommended"], true);
        // Only the first marked option stays recommended.
        assert_eq!(q["options"][1]["recommended"], false);
        assert_eq!(q["options"][2]["label"], "Excel");
        let o = ask_user(ok);
        assert_eq!(o.record.status, ToolStatus::Ok);
        assert_eq!(o.model_text, ASK_USER_REPLY);
        assert!(o.record.meta.is_some());
        let opt = |n: usize| (0..n).map(|i| format!(r#"{{"label":"o{i}"}}"#)).collect::<Vec<_>>().join(",");
        let qn = |n: usize, o: usize| format!(r#"{{"questions":[{}]}}"#, (0..n).map(|i| format!(r#"{{"question":"q{i}","options":[{}]}}"#, opt(o))).collect::<Vec<_>>().join(","));
        assert!(ask_user_questions(&qn(4, 4)).is_ok());
        for bad in [qn(0, 2), qn(5, 2), qn(1, 1), qn(1, 5), "{}".into(), "nonsense".into(), r#"{"questions":[{"question":"","options":["a","b"]}]}"#.into()] {
            assert!(ask_user_questions(&bad).is_err(), "{bad}");
            assert_eq!(ask_user(&bad).record.status, ToolStatus::Error);
        }
        let long = format!(r#"{{"questions":[{{"question":"{}","options":["a","b"]}}]}}"#, "x".repeat(301));
        assert!(ask_user_questions(&long).is_err());
        let long = format!(r#"{{"questions":[{{"question":"q","options":["{}","b"]}}]}}"#, "y".repeat(121));
        assert!(ask_user_questions(&long).is_err());
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    fn junction(link: &Path, target: &Path) {
        let o = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }

    #[test]
    fn scratch_removal_never_follows_junctions() {
        let base = tempfile::tempdir().unwrap();
        let keep = base.path().join("keep");
        let scratch = base.path().join("scratch/chat1");
        fs::create_dir_all(&keep).unwrap();
        fs::create_dir_all(scratch.join("sub")).unwrap();
        fs::write(keep.join("precious.txt"), "x").unwrap();
        fs::write(scratch.join("sub/a.txt"), "a").unwrap();
        junction(&scratch.join("sub/jn"), &keep);
        remove_tree_no_follow(&scratch).unwrap();
        assert!(!scratch.exists());
        assert!(keep.join("precious.txt").exists());
        // The folder itself, or the one holding it, being a junction is refused.
        let other = base.path().join("other/chat2");
        fs::create_dir_all(&other).unwrap();
        junction(&base.path().join("scratch2"), &base.path().join("other"));
        assert!(remove_tree_no_follow(&base.path().join("scratch2/chat2")).is_err());
        assert!(other.exists());
    }

    #[test]
    fn step_picture_refuses_network_paths_and_junctions() {
        const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
        let base = tempfile::tempdir().unwrap();
        let proj = base.path().join("proj");
        let out = base.path().join("out");
        fs::create_dir_all(&proj).unwrap();
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("p.png"), PNG).unwrap();
        fs::write(proj.join("p.png"), PNG).unwrap();
        junction(&proj.join("jn"), &out);
        let roots = [proj.as_path()];
        assert!(step_picture("p.png", &roots).is_ok());
        assert!(step_picture("jn/p.png", &roots).is_err());
        assert!(step_picture(r"\\server\share\p.png", &roots).is_err());
        assert!(step_picture(r"\\?\UNC\server\share\p.png", &roots).is_err());
    }

    #[test]
    fn existing_windows_programs_need_their_own_approval() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("setup.bat");
        fs::write(&f, "@echo off\r\n").unwrap();
        assert!(needs_own_approval("setup.bat", &f));
        assert!(!needs_own_approval("new.bat", &d.path().join("new.bat")));
    }
}
