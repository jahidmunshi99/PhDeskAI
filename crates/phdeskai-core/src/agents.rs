//! Other AI coding agents installed on this computer (Claude Code, Codex): PhDeskAI can hand one a task.
//!
//! - Found on the user's login-shell PATH (what Terminal sees) plus the usual install folders.
//! - Run in the project folder, the task on stdin (never on the command line), output read as it comes.
//! - Read-only by default: Claude Code gets only its read tools and no MCP servers; Codex runs in its
//!   read-only sandbox. "Allow edits": Claude Code may also edit files (no shell commands: in print mode
//!   nothing could ask the user, so a command would run unattended); Codex gets its workspace-write
//!   sandbox (it may run commands, but writes stay inside the folder).
//! - Every run is approved by the user first (the agent layer asks; it uses the user's own subscription).

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::{Error, Result};

/// The agents PhDeskAI knows how to drive: (id, display name, executable name).
const KNOWN: &[(&str, &str, &str)] = &[("claude", "Claude Code", "claude"), ("codex", "Codex", "codex"), ("gemini", "Gemini", "agy")];

/// The ones `/name …` and the `ask_agent` tool can hand a task to (Gemini works as a chat's model only, so far).
const HANDOFF: &[&str] = &["claude", "codex", "gemini"];

pub fn handoff(id: &str) -> bool {
    HANDOFF.contains(&id)
}

/// The installed agents a task can be handed to.
pub fn detect_handoff() -> Vec<AgentInfo> {
    detect().into_iter().filter(|a| handoff(&a.id)).collect()
}

/// A run may take a while (a whole audit); Stop ends it sooner.
pub const TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// The most of the agent's transcript kept for the chat.
const MAX_TRANSCRIPT: usize = 200_000;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AgentInfo {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    /// Windows npm shims (`claude.cmd`): the program and script behind the shim, run directly (node + cli.js), so
    /// nothing goes through cmd.exe. None = `path` is the program itself.
    #[serde(skip)]
    pub(crate) via: Option<(PathBuf, PathBuf)>,
}

pub fn name_of(id: &str) -> Option<&'static str> {
    KNOWN.iter().find(|k| k.0 == id).map(|k| k.1)
}

/// The PATH of the user's login shell (Homebrew, npm, fnm…), read once. GUI apps start with a short PATH.
fn login_path() -> String {
    static P: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    P.get_or_init(|| {
        let base = std::env::var("PATH").unwrap_or_default();
        #[cfg(unix)]
        {
            let mut c = Command::new(crate::shell::user_shell());
            c.args(["-l", "-c", "printf %s \"$PATH\""]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
            if let Ok(mut child) = c.spawn() {
                let start = Instant::now();
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) => break,
                        Ok(None) if start.elapsed() < Duration::from_secs(8) => std::thread::sleep(Duration::from_millis(50)),
                        _ => {
                            let _ = child.kill();
                            let _ = child.wait();
                            return base;
                        }
                    }
                }
                let mut out = String::new();
                if let Some(mut so) = child.stdout.take() {
                    let _ = so.read_to_string(&mut out);
                }
                let out = out.trim();
                if !out.is_empty() {
                    return if base.is_empty() { out.to_string() } else { format!("{out}:{base}") };
                }
            }
        }
        base
    })
    .clone()
}

fn search_dirs() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::env::split_paths(&login_path()).filter(|p| p.is_absolute()).collect();
    #[cfg(windows)]
    {
        let env = |k: &str| std::env::var_os(k).map(PathBuf::from).filter(|p| p.is_absolute());
        if let Some(a) = env("APPDATA") {
            v.push(a.join("npm"));
        }
        if let Some(h) = env("USERPROFILE") {
            for d in [".local\\bin", ".claude\\local", ".bun\\bin", "scoop\\shims"] {
                v.push(h.join(d));
            }
        }
        if let Some(l) = env("LOCALAPPDATA") {
            for d in ["Microsoft\\WinGet\\Links", "pnpm", "Volta\\bin"] {
                v.push(l.join(d));
            }
        }
        if let Some(pf) = env("ProgramFiles") {
            v.push(pf.join("nodejs"));
        }
        return v;
    }
    #[allow(unreachable_code)]
    {
        if let Some(h) = std::env::var_os("HOME").map(PathBuf::from) {
            for d in [".local/bin", ".claude/local", ".npm-global/bin", ".bun/bin", ".volta/bin", ".bhserve/bin"] {
                v.push(h.join(d));
            }
            #[cfg(target_os = "linux")]
            v.extend(linux_home_dirs(&h));
        }
        for d in ["/opt/homebrew/bin", "/usr/local/bin"] {
            v.push(PathBuf::from(d));
        }
        #[cfg(target_os = "linux")]
        for d in ["/usr/bin", "/snap/bin", "/home/linuxbrew/.linuxbrew/bin"] {
            v.push(PathBuf::from(d));
        }
        v
    }
}

/// Linux: where npm/node version managers put global programs. A login shell started by PhDeskAI does not read
/// ~/.bashrc, where nvm is usually set up, so its folders are looked at directly (newest Node first).
#[cfg(any(target_os = "linux", test))]
fn linux_home_dirs(h: &Path) -> Vec<PathBuf> {
    let mut v = vec![];
    let mut nvm: Vec<PathBuf> = std::fs::read_dir(h.join(".nvm/versions/node")).into_iter().flatten().flatten().map(|e| e.path().join("bin")).collect();
    nvm.sort_by_key(|p| std::cmp::Reverse(node_version(p)));
    v.extend(nvm);
    for d in [".local/share/fnm/aliases/default/bin", ".fnm/aliases/default/bin", ".local/share/pnpm", ".yarn/bin", ".linuxbrew/bin"] {
        v.push(h.join(d));
    }
    v
}

/// "…/v22.11.0/bin" → (22, 11, 0), for sorting nvm's folders.
#[cfg(any(target_os = "linux", test))]
fn node_version(bin: &Path) -> (u32, u32, u32) {
    let name = bin.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()).unwrap_or("");
    let mut it = name.trim_start_matches('v').split('.').map(|x| x.parse::<u32>().unwrap_or(0));
    (it.next().unwrap_or(0), it.next().unwrap_or(0), it.next().unwrap_or(0))
}

#[cfg_attr(not(windows), allow(dead_code))]
/// The script an npm/pnpm Windows shim (`claude.cmd`) starts with node: the quoted `%dp0%\…\cli.js` (or
/// `%~dp0\…`) in its last line, made absolute from the shim's folder. None = not a shim PhDeskAI understands (it is
/// then not used: running a .cmd goes through cmd.exe, which can't be given untrusted text safely).
pub(crate) fn shim_script(text: &str, dir: &Path) -> Option<PathBuf> {
    let parts: Vec<&str> = text.split('"').collect();
    // Quoted spans are the odd parts.
    for q in parts.iter().skip(1).step_by(2).rev() {
        let low = q.to_ascii_lowercase();
        let Some(rest) = low.strip_prefix("%dp0%").or_else(|| low.strip_prefix("%~dp0")).map(|r| &q[q.len() - r.len()..]) else { continue };
        if ![".js", ".cjs", ".mjs"].iter().any(|e| low.ends_with(e)) {
            continue;
        }
        let rel = rest.trim_start_matches(['\\', '/']);
        if rel.is_empty() || rel.contains('%') || rel.contains('!') {
            return None;
        }
        let mut p = dir.to_path_buf();
        for c in rel.split(['\\', '/']).filter(|c| !c.is_empty() && *c != ".") {
            if c == ".." {
                p.pop();
            } else {
                p.push(c);
            }
        }
        return Some(p);
    }
    None
}

/// What runs for `exe` in folder `d` on Windows: `exe.exe` itself, or the node script behind `exe.cmd`.
#[cfg(windows)]
fn windows_candidate(d: &Path, exe: &str, dirs: &[PathBuf]) -> Option<(PathBuf, Option<(PathBuf, PathBuf)>)> {
    let direct = d.join(format!("{exe}.exe"));
    if direct.is_file() {
        return Some((direct, None));
    }
    let shim = d.join(format!("{exe}.cmd"));
    if !shim.is_file() {
        return None;
    }
    let text = std::fs::read(&shim).ok().filter(|t| t.len() < 64 * 1024)?;
    let script = shim_script(&String::from_utf8_lossy(&text), d).filter(|p| p.is_file())?;
    let node = Some(d.join("node.exe")).filter(|p| p.is_file()).or_else(|| dirs.iter().map(|x| x.join("node.exe")).find(|p| p.is_file()))?;
    Some((shim, Some((node, script))))
}

/// The PATH an agent's process gets: the login PATH, plus (Linux, Windows) the agent's own folder and node's,
/// so an npm program that starts `node` finds the same one it was installed with.
fn child_path(agent: &AgentInfo) -> std::ffi::OsString {
    let base = login_path();
    if cfg!(target_os = "macos") {
        return base.into();
    }
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&base).collect();
    for p in [Some(&agent.path), agent.via.as_ref().map(|v| &v.0)].into_iter().flatten() {
        if let Some(d) = p.parent().filter(|d| d.is_absolute() && !dirs.iter().any(|x| x == d)) {
            dirs.push(d.to_path_buf());
        }
    }
    std::env::join_paths(dirs).unwrap_or_else(|_| base.into())
}

/// A Command for the agent's program (node + script for a Windows npm shim), with no console window on Windows.
fn base_command(agent: &AgentInfo) -> Command {
    let mut c = match &agent.via {
        Some((node, script)) => {
            let mut c = Command::new(node);
            c.arg(script);
            c
        }
        None => Command::new(&agent.path),
    };
    crate::shell::no_window(&mut c);
    c
}

#[cfg_attr(windows, allow(dead_code))]
/// A program by name in the user's login PATH and the usual install folders (MCP servers: npx, uvx, node…),
/// or an absolute path as given. Windows also tries .exe / .cmd / .bat.
pub(crate) fn find_program(name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    if p.is_absolute() {
        return is_exec(p).then(|| p.to_path_buf());
    }
    if name.is_empty() || name.contains('/') || name.contains('\\') {
        return None;
    }
    let exts: &[&str] = if cfg!(windows) { &["", ".exe", ".cmd", ".bat"] } else { &[""] };
    search_dirs().into_iter().flat_map(|d| exts.iter().map(move |e| d.join(format!("{name}{e}")))).find(|c| is_exec(c))
}

/// The PATH a program PhDeskAI starts gets: the login shell's (GUI apps start with a short one).
pub(crate) fn user_path() -> std::ffi::OsString {
    let mut dirs = search_dirs();
    dirs.dedup();
    std::env::join_paths(dirs).unwrap_or_else(|_| login_path().into())
}

fn is_exec(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        p.is_file()
    }
}

/// The installed agents (looked up again at most once a minute).
pub fn detect() -> Vec<AgentInfo> {
    {
        static CACHE: Mutex<Option<(Instant, Vec<AgentInfo>)>> = Mutex::new(None);
        let mut c = CACHE.lock().unwrap();
        if let Some((t, v)) = c.as_ref() {
            if t.elapsed() < Duration::from_secs(60) {
                return v.clone();
            }
        }
        let dirs = search_dirs();
        #[cfg(windows)]
        let found: Vec<AgentInfo> = KNOWN
            .iter()
            .filter_map(|(id, name, exe)| {
                dirs.iter().find_map(|d| windows_candidate(d, exe, &dirs)).map(|(path, via)| AgentInfo { id: id.to_string(), name: name.to_string(), path, via })
            })
            .collect();
        #[cfg(not(windows))]
        let found: Vec<AgentInfo> = KNOWN
            .iter()
            .filter_map(|(id, name, exe)| {
                dirs.iter().map(|d| d.join(exe)).find(|p| is_exec(p)).map(|path| AgentInfo { id: id.to_string(), name: name.to_string(), path, via: None })
            })
            .collect();
        *c = Some((Instant::now(), found.clone()));
        found
    }
}

/// "Install": that AI's official installer, then its own sign-in, as one line for PhDeskAI's terminal. Fixed text per
/// known AI (never built from anything the window sends).
pub fn install_line(id: &str) -> Option<&'static str> {
    if cfg!(windows) {
        // PhDeskAI's terminal on Windows is PowerShell.
        return Some(match id {
            "claude" => "irm https://claude.ai/install.ps1 | iex; & \"$env:USERPROFILE\\.local\\bin\\claude.exe\"",
            "codex" => "npm install -g @openai/codex; codex login",
            _ => return None,
        });
    }
    if cfg!(target_os = "linux") {
        return Some(match id {
            "claude" => "curl -fsSL https://claude.ai/install.sh | bash && \"$HOME/.local/bin/claude\"",
            "codex" => "npm install -g @openai/codex && codex login",
            _ => return None,
        });
    }
    Some(match id {
        "claude" => "curl -fsSL https://claude.ai/install.sh | bash && \"$HOME/.local/bin/claude\"",
        "codex" => "brew install codex && codex login",
        "gemini" => "brew install --cask antigravity-cli && agy",
        _ => return None,
    })
}

/// The install command Settings shows (without the sign-in part). Empty = no known installer for this OS.
fn install_hint(id: &str) -> &'static str {
    match (id, cfg!(windows), cfg!(target_os = "linux")) {
        ("claude", true, _) => "irm https://claude.ai/install.ps1 | iex",
        ("claude", _, _) => "curl -fsSL https://claude.ai/install.sh | bash",
        ("gemini", false, false) => "brew install --cask antigravity-cli",
        ("gemini", _, _) => "",
        (_, false, false) => "brew install codex",
        _ => "npm install -g @openai/codex",
    }
}

/// A program path as PhDeskAI's terminal needs it: single-quoted for a Unix shell, `& '…'` for PowerShell.
fn terminal_program(p: &Path) -> String {
    let s = p.to_string_lossy();
    if cfg!(windows) {
        // PowerShell single quotes: only quote characters are special (the typographic ones count too).
        let mut q = String::from("& '");
        for ch in s.chars() {
            if matches!(ch, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
                q.push(ch);
            }
            q.push(ch);
        }
        q.push('\'');
        q
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

pub fn find(id: &str) -> Option<AgentInfo> {
    detect().into_iter().find(|a| a.id == id)
}

/// One model an agent offers, with its thinking levels.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AgentModel {
    pub id: String,
    pub efforts: Vec<String>,
    /// The model's own default level ("" = the CLI decides).
    pub default_effort: String,
}

/// What Settings › Other AIs shows, and what the model picker lists (installed AND signed in).
#[derive(Debug, Clone, Serialize, Default)]
pub struct AgentStatus {
    pub id: String,
    pub name: String,
    pub installed: bool,
    pub path: Option<PathBuf>,
    pub version: String,
    pub signed_in: bool,
    /// e.g. "Claude subscription", "ChatGPT", "API key".
    pub method: String,
    /// When the sign-in ends (ms since 1970), when the CLI says.
    pub expires: Option<i64>,
    pub models: Vec<AgentModel>,
    /// The user's own defaults in that AI's settings ("" = none set).
    pub default_model: String,
    pub default_effort: String,
    /// How to install it (shown with a Copy button when it is missing).
    pub install: String,
    /// The command that signs in (run in PhDeskAI's terminal).
    pub login: String,
    /// A status check that failed (shown as is).
    pub error: Option<String>,
}

/// The subscription limits that cost nothing to read: Codex (its app server's account call) and Gemini
/// (`agy usage`). Claude Code reports its limit only with a run, so it is not asked here. Blocking, a few seconds.
pub fn read_limits(now_ms: i64) -> Vec<crate::limits::Limit> {
    let mut out = vec![];
    for a in detect() {
        let l = match a.id.as_str() {
            "gemini" => quiet(&a, &["usage"], Duration::from_secs(20)).filter(|(_, ok)| *ok).and_then(|(text, _)| crate::limits::parse_gemini(&text, now_ms)),
            "codex" => codex_limits(&a).and_then(|v| crate::limits::parse_codex(&v, now_ms)),
            _ => None,
        };
        out.extend(l);
    }
    out
}

/// `account/rateLimits/read` over a short-lived `codex app-server`: no model call, no thread.
fn codex_limits(agent: &AgentInfo) -> Option<serde_json::Value> {
    use std::io::{BufRead, Write};
    let mut c = base_command(agent);
    c.arg("app-server").env_clear().env("PATH", child_path(agent)).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    if let Some(home) = Some(home()).filter(|h| h.is_absolute()) {
        c.current_dir(home);
    }
    for (k, v) in std::env::vars_os() {
        if k.to_str().is_some_and(|k| env_allowed(&agent.id, k)) {
            c.env(k, v);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        c.process_group(0);
    }
    let mut child = c.spawn().ok()?;
    crate::shell::adopt(child.id());
    let mut stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel::<serde_json::Value>();
    std::thread::spawn(move || {
        // Lines are capped: a runaway line ends the read.
        let mut r = std::io::BufReader::new(stdout.take(4 << 20));
        let mut line = String::new();
        while r.read_line(&mut line).is_ok_and(|n| n > 0) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                if tx.send(v).is_err() {
                    break;
                }
            }
            line.clear();
        }
    });
    let say = |stdin: &mut std::process::ChildStdin, v: serde_json::Value| writeln!(stdin, "{v}").and_then(|_| stdin.flush()).is_ok();
    let end = std::time::Instant::now() + Duration::from_secs(15);
    let mut answer = None;
    if say(&mut stdin, serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "clientInfo": { "name": "phdeskai", "version": env!("CARGO_PKG_VERSION") } } })) {
        while let Ok(v) = rx.recv_timeout(end.saturating_duration_since(std::time::Instant::now())) {
            let id = v.get("id").and_then(serde_json::Value::as_i64);
            let is_answer = v.get("method").is_none();
            if is_answer && id == Some(1) {
                if v.get("error").is_some()
                    || !say(&mut stdin, serde_json::json!({ "jsonrpc": "2.0", "method": "initialized" }))
                    || !say(&mut stdin, serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "account/rateLimits/read" }))
                {
                    break;
                }
            } else if is_answer && id == Some(2) {
                answer = v.get("result").cloned();
                break;
            }
        }
    }
    drop(stdin);
    #[cfg(windows)]
    crate::shell::kill_tree(child.id());
    let _ = child.kill();
    let _ = child.wait();
    answer
}

/// A short command with a time limit and the same trimmed environment as a run. (stdout, success)
fn quiet(agent: &AgentInfo, args: &[&str], limit: Duration) -> Option<(String, bool)> {
    let mut c = base_command(agent);
    // stderr too: `codex login status` prints its answer there.
    c.args(args).env_clear().env("PATH", child_path(agent)).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (k, v) in std::env::vars_os() {
        if k.to_str().is_some_and(|k| env_allowed(&agent.id, k)) {
            c.env(k, v);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        c.process_group(0);
    }
    let mut child = c.spawn().ok()?;
    crate::shell::adopt(child.id());
    fn drain(r: Option<impl Read + Send + 'static>) -> Option<std::thread::JoinHandle<String>> {
        r.map(|r| {
            std::thread::spawn(move || {
                let mut s = String::new();
                let _ = r.take(256 * 1024).read_to_string(&mut s);
                s
            })
        })
    }
    let (out, err) = (drain(child.stdout.take()), drain(child.stderr.take()));
    let start = Instant::now();
    let ok = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.success(),
            Ok(None) if start.elapsed() < limit => std::thread::sleep(Duration::from_millis(40)),
            _ => {
                crate::shell::kill_tree(child.id());
                let _ = child.wait();
                return None;
            }
        }
    };
    let mut text = out.and_then(|t| t.join().ok()).unwrap_or_default();
    let e = err.and_then(|t| t.join().ok()).unwrap_or_default();
    if !e.trim().is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&e);
    }
    Some((text, ok))
}

/// The user's home folder (HOME; on Windows USERPROFILE when HOME is not set).
pub(crate) fn home() -> PathBuf {
    #[cfg(windows)]
    if std::env::var_os("HOME").is_none() {
        return std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default();
    }
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// `key = "value"` from a simple TOML file (top-level keys only; good enough for Codex's model defaults).
fn toml_top(text: &str, key: &str) -> String {
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            break; // tables start: no more top-level keys
        }
        if let Some((k, v)) = l.split_once('=') {
            if k.trim() == key {
                return v.trim().trim_matches('"').to_string();
            }
        }
    }
    String::new()
}

const CLAUDE_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// The models Codex lists (its own cache), with their levels; and the user's defaults from config.toml.
fn codex_models() -> (Vec<AgentModel>, String, String) {
    let dir = std::env::var_os("CODEX_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".codex"));
    let mut models = vec![];
    if let Ok(t) = std::fs::read_to_string(dir.join("models_cache.json")) {
        if let Ok(v) = serde_json::from_str::<Value>(&t) {
            for m in v.get("models").and_then(Value::as_array).into_iter().flatten() {
                if m.get("visibility").and_then(Value::as_str) != Some("list") {
                    continue;
                }
                let Some(id) = m.get("slug").and_then(Value::as_str) else { continue };
                let efforts = m
                    .get("supported_reasoning_levels")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|e| e.get("effort").and_then(Value::as_str).or_else(|| e.as_str()).map(String::from))
                    .collect();
                let default_effort = m.get("default_reasoning_level").and_then(Value::as_str).unwrap_or("").to_string();
                models.push(AgentModel { id: id.to_string(), efforts, default_effort });
            }
        }
    }
    let cfg = std::fs::read_to_string(dir.join("config.toml")).unwrap_or_default();
    (models, toml_top(&cfg, "model"), toml_top(&cfg, "model_reasoning_effort"))
}

/// Claude Code takes model aliases (always the newest of each); the user's default from its settings.
fn claude_models() -> (Vec<AgentModel>, String, String) {
    let efforts: Vec<String> = CLAUDE_EFFORTS.iter().map(|s| s.to_string()).collect();
    let models = ["fable", "opus", "sonnet", "haiku"].iter().map(|m| AgentModel { id: m.to_string(), efforts: efforts.clone(), default_effort: String::new() }).collect();
    let dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|| home().join(".claude"));
    let s: Value = std::fs::read_to_string(dir.join("settings.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let g = |k: &str| s.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    (models, g("model"), g("effortLevel"))
}

/// Gemini (`agy models`: "gemini-4-hydrogen-high\tGemini 4 Hydrogen (High)"): one model per name, its thinking
/// levels from the id endings. The level is chosen by picking that model id (`<model>-<level>`).
fn gemini_models(a: &AgentInfo) -> (Vec<AgentModel>, String, String) {
    const LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
    let mut models: Vec<AgentModel> = vec![];
    if let Some((out, true)) = quiet(a, &["models"], Duration::from_secs(20)) {
        for id in out.lines().filter_map(|l| l.split('\t').next()).map(str::trim).filter(|s| s.starts_with("gemini")) {
            let (base, lvl) = match id.rsplit_once('-') {
                Some((b, l)) if LEVELS.contains(&l) => (b, l),
                _ => (id, ""),
            };
            let i = match models.iter().position(|m| m.id == base) {
                Some(i) => i,
                None => {
                    models.push(AgentModel { id: base.to_string(), efforts: vec![], default_effort: String::new() });
                    models.len() - 1
                }
            };
            if !lvl.is_empty() && !models[i].efforts.iter().any(|e| e == lvl) {
                models[i].efforts.push(lvl.to_string());
            }
        }
    }
    for m in &mut models {
        m.efforts.sort_by_key(|e| LEVELS.iter().position(|l| l == e));
        if m.efforts.iter().any(|e| e == "high") {
            m.default_effort = "high".into();
        }
    }
    let dm = models.first().map(|m| m.id.clone()).unwrap_or_default();
    let de = models.first().map(|m| m.default_effort.clone()).unwrap_or_default();
    (models, dm, de)
}

/// The model id Gemini's ACP server takes: `<model>-<level>` when that model has levels.
pub fn gemini_model_id(model: &str, effort: Option<&str>) -> String {
    match effort.filter(|e| !e.is_empty()) {
        Some(e) => format!("{model}-{e}"),
        None => format!("{model}-high"),
    }
}

fn parse_iso_ms(s: &str) -> Option<i64> {
    // "2027-01-07T19:53:04.705Z" → ms (UTC). Days from civil date (Howard Hinnant's algorithm).
    let (date, time) = s.trim_end_matches('Z').split_once('T')?;
    let mut d = date.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, dd) = (d.next()??, d.next()??, d.next()??);
    let mut t = time.split(':');
    let (h, mi) = (t.next()?.parse::<i64>().ok()?, t.next()?.parse::<i64>().ok()?);
    let sec: f64 = t.next()?.parse().ok()?;
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + dd - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 86_400 + h * 3600 + mi * 60) as f64 * 1000.0 + sec * 1000.0) as i64)
}

/// Install and sign-in state of every agent PhDeskAI knows (blocking, a few seconds at most; free: no messages).
pub fn statuses() -> Vec<AgentStatus> {
    let found = detect();
    KNOWN
        .iter()
        .map(|(id, name, _)| {
            let mut s = AgentStatus {
                id: id.to_string(),
                name: name.to_string(),
                install: install_hint(id).into(),
                login: match *id {
                    "claude" => "claude".into(),
                    "gemini" => "agy".into(),
                    _ => "codex login".into(),
                },
                ..Default::default()
            };
            let Some(a) = found.iter().find(|a| a.id == *id) else { return s };
            s.installed = true;
            s.path = Some(a.path.clone());
            // The login command with the exact program, so the terminal runs the same one PhDeskAI will.
            s.login = if *id == "codex" { format!("{} login", terminal_program(&a.path)) } else { terminal_program(&a.path) };
            if let Some((v, _)) = quiet(a, &["--version"], Duration::from_secs(10)) {
                s.version = v.lines().next().unwrap_or("").trim().to_string();
            }
            match *id {
                "claude" => match quiet(a, &["auth", "status"], Duration::from_secs(15)) {
                    // The JSON object only (a warning line on stderr must not break it).
                    Some((out, _)) => match serde_json::from_str::<Value>(out.find('{').zip(out.rfind('}')).filter(|(a, b)| a < b).map(|(a, b)| &out[a..=b]).unwrap_or("")) {
                        Ok(v) => {
                            s.signed_in = v.get("loggedIn").and_then(Value::as_bool).unwrap_or(false);
                            s.method = match v.get("authMethod").and_then(Value::as_str).unwrap_or("") {
                                "claude.ai" => "Claude subscription".into(),
                                "" => String::new(),
                                m if m.contains("console") || m.contains("api") => "API key".into(),
                                m => m.to_string(),
                            };
                            s.expires = v.get("loginExpiresAt").and_then(Value::as_str).and_then(parse_iso_ms);
                        }
                        Err(_) => s.error = Some("could not read `claude auth status`".into()),
                    },
                    None => s.error = Some("`claude auth status` did not answer".into()),
                },
                // `agy usage` answers only when signed in: "Gemini Models\tWeekly Limit Remaining\t100%\t<reset>".
                "gemini" => match quiet(a, &["usage"], Duration::from_secs(20)) {
                    Some((out, ok)) => {
                        s.signed_in = ok && out.lines().any(|l| l.contains("Remaining") && l.contains('%'));
                        if s.signed_in {
                            s.method = "Google account".into();
                        }
                    }
                    None => s.error = Some("`agy usage` did not answer".into()),
                },
                _ => match quiet(a, &["login", "status"], Duration::from_secs(15)) {
                    Some((out, ok)) => {
                        let line = out.lines().map(str::trim).find(|l| l.to_lowercase().contains("logged in")).unwrap_or("").to_string();
                        s.signed_in = ok && line.to_lowercase().starts_with("logged in");
                        s.method = line.split_once(" using ").map(|x| x.1.trim().to_string()).unwrap_or_default();
                    }
                    None => s.error = Some("`codex login status` did not answer".into()),
                },
            }
            let (models, dm, de) = match *id {
                "claude" => claude_models(),
                "gemini" if s.signed_in => gemini_models(a),
                "gemini" => (vec![], String::new(), String::new()),
                _ => codex_models(),
            };
            s.models = models;
            s.default_model = dm;
            s.default_effort = de;
            s
        })
        .collect()
}

/// Settings › "Show in model list" switches, in `<data>/agents.json` (0600). Absent = shown.
#[derive(Debug, Clone, Serialize, serde::Deserialize, Default)]
pub struct AgentPrefs {
    #[serde(default)]
    pub hidden: Vec<String>,
}

impl AgentPrefs {
    pub fn load(data: &Path) -> Self {
        std::fs::read_to_string(data.join("agents.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }
    pub fn set_shown(data: &Path, id: &str, shown: bool) -> Result<Self> {
        if name_of(id).is_none() {
            return Err(Error::msg("unknown AI"));
        }
        let mut p = Self::load(data);
        p.hidden.retain(|x| x != id);
        if !shown {
            p.hidden.push(id.to_string());
        }
        crate::store::write_private(&data.join("agents.json"), serde_json::to_string_pretty(&p).unwrap_or_default().as_bytes())?;
        Ok(p)
    }
}

/// The command-line arguments (the task itself goes on stdin).
pub fn args(id: &str, dir: &Path, edits: bool) -> Vec<String> {
    let s = |x: &str| x.to_string();
    match id {
        "claude" => {
            let tools = if edits { "Read,Grep,Glob,Edit,Write" } else { "Read,Grep,Glob" };
            vec![
                s("-p"),
                s("--output-format"),
                s("stream-json"),
                s("--verbose"),
                s("--no-session-persistence"),
                // No MCP servers: their tools could write or reach out, past the read-only promise.
                s("--strict-mcp-config"),
                // No project settings and no hooks: a project's .claude/settings.json could run any command
                // at session start (verified), and even add text the approval card never showed.
                s("--setting-sources"),
                s("user"),
                s("--settings"),
                s(r#"{"disableAllHooks":true}"#),
                s("--permission-mode"),
                s(if edits { "acceptEdits" } else { "default" }),
                s("--tools"),
                s(tools),
            ]
        }
        "codex" => vec![
            s("exec"),
            s("--json"),
            s("--skip-git-repo-check"),
            s("--ephemeral"),
            s("-s"),
            s(if edits { "workspace-write" } else { "read-only" }),
            s("-C"),
            dir.to_string_lossy().into_owned(),
            s("-"),
        ],
        _ => vec![],
    }
}

#[derive(Debug, Default)]
pub struct RunResult {
    /// The agent's last answer.
    pub answer: String,
    /// Everything it did, readable (answers, files read, commands, changes).
    pub transcript: String,
    pub ok: bool,
    pub cancelled: bool,
    pub timed_out: bool,
    pub exit_code: Option<i32>,
    pub ms: u64,
    /// e.g. "4 turns · $0.12" or "37,209 tokens in · 86 out".
    pub usage: String,
}

/// One line of the agent's JSON output, made readable. `progress`: a short line for the chat's status.
#[derive(Default, Debug, PartialEq)]
struct Parsed {
    text: Option<String>,
    progress: Option<String>,
    answer: Option<String>,
    usage: Option<String>,
    failed: Option<String>,
}

fn short(s: &str, n: usize) -> String {
    let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > n {
        format!("{}…", one.chars().take(n).collect::<String>())
    } else {
        one
    }
}

fn parse_claude(v: &Value) -> Parsed {
    let mut p = Parsed::default();
    match v.get("type").and_then(Value::as_str) {
        Some("assistant") => {
            let mut parts = vec![];
            for c in v.pointer("/message/content").and_then(Value::as_array).into_iter().flatten() {
                match c.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let t = c.get("text").and_then(Value::as_str).unwrap_or("").trim();
                        if !t.is_empty() {
                            parts.push(t.to_string());
                            p.progress = Some(short(t, 90));
                        }
                    }
                    Some("tool_use") => {
                        let name = c.get("name").and_then(Value::as_str).unwrap_or("tool");
                        let i = c.get("input").cloned().unwrap_or(Value::Null);
                        let what = ["file_path", "pattern", "path", "command"].iter().find_map(|k| i.get(*k).and_then(Value::as_str)).unwrap_or("");
                        let line = format!("→ {name} {}", short(what, 120)).trim_end().to_string();
                        p.progress = Some(line.clone());
                        parts.push(line);
                    }
                    _ => {}
                }
            }
            if !parts.is_empty() {
                p.text = Some(parts.join("\n"));
            }
        }
        Some("result") => {
            let r = v.get("result").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if v.get("is_error").and_then(Value::as_bool) == Some(true) {
                p.failed = Some(if r.is_empty() { "Claude Code reported an error.".into() } else { r.clone() });
            }
            if !r.is_empty() {
                p.answer = Some(r);
            }
            let turns = v.get("num_turns").and_then(Value::as_u64).unwrap_or(0);
            let cost = v.get("total_cost_usd").and_then(Value::as_f64).unwrap_or(0.0);
            p.usage = Some(if cost > 0.0 { format!("{turns} turns · ${cost:.2}") } else { format!("{turns} turns") });
        }
        _ => {}
    }
    p
}

fn parse_codex(v: &Value) -> Parsed {
    let mut p = Parsed::default();
    let item = v.get("item");
    let it = |k: &str| item.and_then(|i| i.get(k)).and_then(Value::as_str).unwrap_or("");
    match (v.get("type").and_then(Value::as_str), item.and_then(|i| i.get("type")).and_then(Value::as_str)) {
        (Some("item.started"), Some("command_execution")) => p.progress = Some(format!("$ {}", short(it("command"), 100))),
        (Some("item.completed"), Some("agent_message")) => {
            let t = it("text").trim().to_string();
            if !t.is_empty() {
                p.progress = Some(short(&t, 90));
                p.text = Some(t.clone());
                p.answer = Some(t);
            }
        }
        (Some("item.completed"), Some("command_execution")) => {
            let code = item.and_then(|i| i.get("exit_code")).and_then(Value::as_i64);
            p.text = Some(format!("$ {}{}", short(it("command"), 200), code.map(|c| format!("  (exit {c})")).unwrap_or_default()));
        }
        (Some("item.completed"), Some("file_change")) => {
            let ch: Vec<String> = item
                .and_then(|i| i.get("changes"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|c| format!("{} {}", c.get("kind").and_then(Value::as_str).unwrap_or("change"), c.get("path").and_then(Value::as_str).unwrap_or("?")))
                .collect();
            let line = format!("✎ {}", ch.join(", "));
            p.progress = Some(short(&line, 100));
            p.text = Some(line);
        }
        (Some("item.completed"), Some("error")) | (Some("error"), _) => {
            let m = item.and_then(|i| i.get("message")).or_else(|| v.get("message")).and_then(Value::as_str).unwrap_or("error");
            p.text = Some(format!("Error: {m}"));
        }
        (Some("turn.failed"), _) => {
            let m = v.pointer("/error/message").and_then(Value::as_str).unwrap_or("Codex stopped with an error.");
            p.failed = Some(m.to_string());
        }
        (Some("turn.completed"), _) => {
            let n = |k: &str| v.pointer(&format!("/usage/{k}")).and_then(Value::as_u64).unwrap_or(0);
            p.usage = Some(format!("{} tokens in · {} out", n("input_tokens"), n("output_tokens") + n("reasoning_output_tokens")));
        }
        _ => {}
    }
    p
}

fn parse(id: &str, line: &str) -> Parsed {
    match serde_json::from_str::<Value>(line) {
        Ok(v) if id == "claude" => parse_claude(&v),
        Ok(v) => parse_codex(&v),
        Err(_) => Parsed::default(),
    }
}

/// What the other AI's process may see of PhDeskAI's environment: what a CLI needs to run and sign in, never
/// anything else (a key PhDeskAI was started with must not reach a program that can print its environment).
/// Each AI gets only its own sign-in key and config folder (Codex never sees an Anthropic key, and back).
fn env_allowed(id: &str, k: &str) -> bool {
    const EXACT: &[&str] = &[
        "HOME", "USER", "LOGNAME", "SHELL", "TMPDIR", "LANG", "TERM", "COLORTERM", "TZ",
        "HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY", "http_proxy", "https_proxy", "no_proxy",
        "SSL_CERT_FILE", "SSL_CERT_DIR", "NODE_EXTRA_CA_CERTS",
    ];
    let own: &[&str] = match id {
        "claude" => &["ANTHROPIC_API_KEY", "CLAUDE_CONFIG_DIR"],
        "codex" => &["OPENAI_API_KEY", "CODEX_HOME"],
        "gemini" => &["GEMINI_API_KEY"],
        _ => &[],
    };
    #[cfg(windows)]
    {
        // What any Windows program needs to start and find the user's folders (names are case-insensitive there).
        const WIN: &[&str] = &[
            "SYSTEMROOT", "WINDIR", "SYSTEMDRIVE", "COMSPEC", "PATHEXT", "TEMP", "TMP", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "PROGRAMDATA",
            "PROGRAMFILES", "PROGRAMFILES(X86)", "PROGRAMW6432", "COMMONPROGRAMFILES", "COMMONPROGRAMFILES(X86)", "COMMONPROGRAMW6432",
            "HOMEDRIVE", "HOMEPATH", "USERNAME", "USERDOMAIN", "COMPUTERNAME", "OS", "PROCESSOR_ARCHITECTURE", "NUMBER_OF_PROCESSORS", "PSMODULEPATH",
        ];
        let up = k.to_ascii_uppercase();
        if WIN.contains(&up.as_str()) || EXACT.iter().chain(own).any(|e| e.eq_ignore_ascii_case(k)) {
            return true;
        }
    }
    EXACT.contains(&k) || own.contains(&k) || k.starts_with("LC_") || k.starts_with("XDG_")
}

/// Set (under the RUNNING lock) when PhDeskAI quits: an agent that starts after that is ended at once.
static QUITTING: AtomicBool = AtomicBool::new(false);

/// Process groups of running agents, so quitting PhDeskAI can end them (their own watcher dies with the app).
static RUNNING: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Quit: end every running agent at once (an "allow edits" run must not keep changing files after PhDeskAI is gone).
pub fn kill_all() {
    let pids: Vec<u32> = {
        let mut r = RUNNING.lock().unwrap();
        QUITTING.store(true, Ordering::SeqCst);
        std::mem::take(&mut *r)
    };
    #[cfg(unix)]
    for p in &pids {
        unsafe {
            libc::kill(-(*p as i32), libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    for p in pids {
        crate::shell::kill_tree(p);
    }
}

/// Lines of at most `max` bytes (longer ones are cut, the rest of the line skipped), so one huge output
/// line can't take unbounded memory.
fn bounded_lines(r: impl Read, max: usize, mut f: impl FnMut(&str)) {
    let mut r = BufReader::new(r);
    let mut line: Vec<u8> = Vec::new();
    let mut skipping = false;
    loop {
        let buf = match r.fill_buf() {
            Ok([]) => break,
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let (chunk, nl) = match buf.iter().position(|&b| b == b'\n') {
            Some(i) => (&buf[..i], Some(i + 1)),
            None => (buf, None),
        };
        if !skipping {
            let room = max.saturating_sub(line.len());
            line.extend_from_slice(&chunk[..chunk.len().min(room)]);
            if chunk.len() > room {
                skipping = true;
            }
        }
        let used = nl.unwrap_or(buf.len());
        r.consume(used);
        if nl.is_some() {
            f(&String::from_utf8_lossy(&line));
            line.clear();
            skipping = false;
        }
    }
    if !line.is_empty() {
        f(&String::from_utf8_lossy(&line));
    }
}

/// Blocking: call from `spawn_blocking`. `progress` gets a short line as the agent works.
/// A command for `agent` with the trimmed environment, in its own process group (for the chat runner).
pub(crate) fn command(agent: &AgentInfo, dir: &Path) -> Command {
    let mut c = base_command(agent);
    // Windows: `C:\…`, not the canonical `\\?\C:\…` (the CLIs and their shells mishandle it).
    c.current_dir(crate::paths::plain(dir)).env_clear().env("PATH", child_path(agent));
    for (k, v) in std::env::vars_os() {
        if k.to_str().is_some_and(|k| env_allowed(&agent.id, k)) {
            c.env(k, v);
        }
    }
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        c.process_group(0);
    }
    c
}

/// Keeps a started agent process on the quit list; dropping it takes it off.
pub(crate) struct Listed(u32);
impl Drop for Listed {
    fn drop(&mut self) {
        RUNNING.lock().unwrap().retain(|p| *p != self.0);
    }
}

/// Puts a just-started process on the quit list. None = PhDeskAI is quitting: the caller must end it at once.
pub(crate) fn list(pid: u32) -> Option<Listed> {
    let mut r = RUNNING.lock().unwrap();
    if QUITTING.load(Ordering::SeqCst) {
        return None;
    }
    r.push(pid);
    crate::shell::adopt(pid);
    Some(Listed(pid))
}

/// Whether the program (or what it links to) lies inside the project: such a program is the project's own
/// code, not the installed AI, and is never run.
pub fn inside_project(agent: &AgentInfo, root: &Path) -> bool {
    let root_canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let inside = |p: &Path| {
        let canon = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        p.starts_with(root) || canon.starts_with(root) || canon.starts_with(&root_canon)
    };
    inside(&agent.path) || agent.via.as_ref().is_some_and(|(node, script)| inside(node) || inside(script))
}

/// Told to Claude Code, Codex and Gemini on every run (hand-offs and chat models): their sandbox has no screen,
/// so a browser or other window app they start crashes (Codex started headless Chrome 4 times: 4 crash reports).
pub const NO_GUI: &str = "Your sandbox cannot reach the screen: do not start Chrome or any other browser (headless included), \
any app with a window, or screencapture. To check a web page use curl; for anything that needs a browser or the screen, ask the user.";

pub fn run(agent: &AgentInfo, dir: &Path, task: &str, edits: bool, cancel: &CancellationToken, progress: &mut dyn FnMut(&str)) -> Result<RunResult> {
    // Windows: `C:\…` for the CLI's working folder and arguments (confinement re-checks canonical paths).
    let dir = &crate::paths::plain(dir);
    if !handoff(&agent.id) {
        return Err(Error::msg(format!("{} can't take a handed-off task yet: pick it as the chat's model instead.", agent.name)));
    }
    if agent.id == "gemini" {
        return run_gemini(agent, dir, task, edits, cancel, progress);
    }
    let start = Instant::now();
    let mut c = base_command(agent);
    c.args(args(&agent.id, dir, edits)).current_dir(dir).env_clear().env("PATH", child_path(agent));
    // Only what a CLI needs. (CLAUDECODE / CLAUDE_CODE_* are not kept: from inside a Claude Code session,
    // Claude Code would refuse to start as a "nested session".)
    for (k, v) in std::env::vars_os() {
        if k.to_str().is_some_and(|k| env_allowed(&agent.id, k)) {
            c.env(k, v);
        }
    }
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        c.process_group(0);
    }
    let mut child = c.spawn().map_err(|e| Error::msg(format!("could not start {}: {e}", agent.name)))?;
    let pid = child.id();
    {
        // Registered and checked under one lock: either quit's kill_all sees this run, or this run sees quit.
        let mut r = RUNNING.lock().unwrap();
        if QUITTING.load(Ordering::SeqCst) {
            drop(r);
            crate::shell::kill_tree(pid);
            let _ = child.wait();
            return Err(Error::msg("PhDeskAI is quitting"));
        }
        r.push(pid);
        crate::shell::adopt(pid);
    }
    struct Unlist(u32);
    impl Drop for Unlist {
        fn drop(&mut self) {
            RUNNING.lock().unwrap().retain(|p| *p != self.0);
        }
    }
    let _unlist = Unlist(pid);
    if let Some(mut si) = child.stdin.take() {
        // Its own thread: a CLI that never reads stdin must not block Stop or the time limit.
        let t = format!("{NO_GUI}\n\n{task}");
        std::thread::spawn(move || {
            let _ = si.write_all(t.as_bytes());
        });
    }
    // Stop and the time limit end the whole process group.
    let done = Arc::new(AtomicBool::new(false));
    let killed = Arc::new(Mutex::new((false, false)));
    {
        let (done, killed, cancel) = (done.clone(), killed.clone(), cancel.clone());
        std::thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                let (stop, late) = (cancel.is_cancelled(), start.elapsed() > TIMEOUT);
                if stop || late {
                    *killed.lock().unwrap() = (stop, late && !stop);
                    crate::shell::kill_tree(pid);
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        });
    }
    let err_tail = Arc::new(Mutex::new(String::new()));
    let err_thread = child.stderr.take().map(|se| {
        let t = err_tail.clone();
        std::thread::spawn(move || {
            bounded_lines(se, 4_000, |l| {
                let mut s = t.lock().unwrap();
                s.push_str(l);
                s.push('\n');
                if s.len() > 8_000 {
                    let cut = s.len() - 4_000;
                    let cut = (cut..s.len()).find(|i| s.is_char_boundary(*i)).unwrap_or(0);
                    s.replace_range(..cut, "");
                }
            })
        })
    });
    let mut r = RunResult::default();
    let mut failed: Option<String> = None;
    if let Some(so) = child.stdout.take() {
        // One JSON event per line; 1 MB is far more than any real event (a longer one is dropped as unreadable).
        bounded_lines(so, 1_000_000, |line| {
            let p = parse(&agent.id, line);
            if let Some(t) = p.text {
                if r.transcript.len() < MAX_TRANSCRIPT {
                    r.transcript.push_str(&t);
                    r.transcript.push_str("\n\n");
                }
            }
            if let Some(a) = p.answer {
                r.answer = crate::shell::cap_text(&a, 100_000);
            }
            if let Some(u) = p.usage {
                r.usage = u;
            }
            if p.failed.is_some() {
                failed = p.failed;
            }
            if let Some(pr) = p.progress {
                progress(&pr);
            }
        });
    }
    let status = child.wait();
    done.store(true, Ordering::SeqCst);
    if let Some(t) = err_thread {
        let _ = t.join();
    }
    let (stopped, late) = *killed.lock().unwrap();
    r.cancelled = stopped;
    r.timed_out = late;
    r.exit_code = status.ok().and_then(|s| s.code());
    r.ms = start.elapsed().as_millis() as u64;
    r.ok = !stopped && !late && r.exit_code == Some(0) && failed.is_none();
    if !r.ok && !stopped && !late {
        let mut why = failed.unwrap_or_default();
        let err = err_tail.lock().unwrap().trim().to_string();
        if why.is_empty() && !err.is_empty() {
            why = crate::shell::cap_text(&err, 2_000);
        }
        if why.to_lowercase().contains("not logged in") || why.contains("/login") {
            why.push_str(&format!("\n(Open Terminal and run `{}` once to sign in, then try again.)", agent.id));
        }
        if !why.is_empty() {
            r.transcript.push_str(&format!("Error: {why}\n"));
            if r.answer.is_empty() {
                r.answer = why;
            }
        }
    }
    Ok(r)
}

/// What a handed-off Gemini run may do when it asks (`agy acp` asks for every command and every write):
/// read-only = nothing; "allow edits" = file changes inside the project only (no protected files), never commands.
fn gemini_handoff_allows(root: &crate::paths::ProjectRoot, edits: bool, tc: &Value) -> std::result::Result<(), String> {
    if tc.get("kind").and_then(Value::as_str) != Some("edit") {
        return Err("This run may not run commands.".into());
    }
    if !edits {
        return Err("This run is read-only.".into());
    }
    let diffs = tc.get("content").and_then(Value::as_array).into_iter().flatten().filter_map(|c| c.get("path").and_then(Value::as_str));
    let named = tc.get("locations").and_then(Value::as_array).into_iter().flatten().filter_map(|l| l.get("path").and_then(Value::as_str));
    let mut any = false;
    for p in diffs.chain(named).chain(tc.pointer("/rawInput/Path").and_then(Value::as_str)) {
        any = true;
        let abs = root.resolve_for_write(p).map_err(|_| format!("{p} is outside the project folder."))?;
        let rel = root.rel(&abs);
        if crate::tools::needs_own_approval(&rel, &abs) {
            return Err(format!("{rel} is a protected file: change it yourself or ask in PhDeskAI's chat."));
        }
    }
    if !any {
        return Err("PhDeskAI could not see which file this changes.".into());
    }
    Ok(())
}

/// `/gemini …` and the ask_agent tool for Gemini: one ACP session, answered like the other agents' runs.
fn run_gemini(agent: &AgentInfo, dir: &Path, task: &str, edits: bool, cancel: &CancellationToken, progress: &mut dyn FnMut(&str)) -> Result<RunResult> {
    let start = Instant::now();
    let root = crate::paths::ProjectRoot::new(&dir.to_string_lossy())?;
    let mut c = command(agent, dir);
    c.args(["acp", "--disable-telemetry"]);
    let mut child = c.spawn().map_err(|e| Error::msg(format!("could not start {}: {e}", agent.name)))?;
    let pid = child.id();
    let Some(_listed) = list(pid) else {
        crate::shell::kill_tree(pid);
        let _ = child.wait();
        return Err(Error::msg("PhDeskAI is quitting"));
    };
    // Stop, the time limit, and the end of the answer all end the whole process group.
    let done = Arc::new(AtomicBool::new(false));
    let killed = Arc::new(Mutex::new((false, false)));
    {
        let (done, killed, cancel) = (done.clone(), killed.clone(), cancel.clone());
        std::thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                let (stop, late) = (cancel.is_cancelled(), start.elapsed() > TIMEOUT);
                if stop || late {
                    *killed.lock().unwrap() = (stop, late && !stop);
                    crate::shell::kill_tree(pid);
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        });
    }
    let err_tail = Arc::new(Mutex::new(String::new()));
    let err_thread = child.stderr.take().map(|se| {
        let t = err_tail.clone();
        std::thread::spawn(move || {
            bounded_lines(se, 4_000, |l| {
                let mut s = t.lock().unwrap();
                if s.len() < 8_000 {
                    s.push_str(l);
                    s.push('\n');
                }
            })
        })
    });
    // Writes go through their own thread: a CLI that stops reading must never block reading its output.
    let mut stdin = child.stdin.take().ok_or_else(|| Error::msg("no stdin"))?;
    let (tx, rx) = std::sync::mpsc::channel::<Value>();
    let writer = std::thread::spawn(move || {
        for v in rx {
            if writeln!(stdin, "{v}").and_then(|_| stdin.flush()).is_err() {
                break;
            }
        }
    });
    let put = |v: Value| {
        let _ = tx.send(v);
    };
    let mut r = RunResult::default();
    let mut answer = String::new();
    let mut failed: Option<String> = None;
    let mut finished = false;
    let cwd = dir.to_string_lossy().to_string();
    put(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": 1, "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false } } }));
    if let Some(so) = child.stdout.take() {
        bounded_lines(so, 1_000_000, |line| {
            if finished {
                return;
            }
            let Ok(m) = serde_json::from_str::<Value>(line.trim()) else { return };
            let method = m.get("method").and_then(Value::as_str).unwrap_or("");
            let params = m.get("params").cloned().unwrap_or(Value::Null);
            if method.is_empty() {
                let id = m.get("id").and_then(Value::as_i64).unwrap_or(0);
                if let Some(e) = m.get("error") {
                    failed = Some(e.get("message").and_then(Value::as_str).unwrap_or("error").to_string());
                    finished = true;
                    crate::shell::kill_tree(pid);
                    return;
                }
                match id {
                    1 => {
                        put(json!({ "jsonrpc": "2.0", "id": 2, "method": "session/new", "params": { "cwd": cwd, "mcpServers": [] } }));
                    }
                    2 => {
                        let sid = m.pointer("/result/sessionId").and_then(Value::as_str).unwrap_or("").to_string();
                        // It is told its limits up front: a refused step otherwise ends its turn without an answer.
                        let rules = if edits {
                            "You may read and change files in this project folder, but you may not run any commands."
                        } else {
                            "This run is read-only: read files and answer. Do not change any file and do not run any commands."
                        };
                        let text = format!("{rules} {NO_GUI}\n\n{task}");
                        put(json!({ "jsonrpc": "2.0", "id": 3, "method": "session/prompt", "params": { "sessionId": sid, "prompt": [{ "type": "text", "text": text }] } }));
                    }
                    3 => {
                        let u = m.pointer("/result/usage").cloned().unwrap_or(Value::Null);
                        let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
                        r.usage = format!("{} tokens in · {} out", n("inputTokens") + n("cachedReadTokens"), n("outputTokens") + n("thoughtTokens"));
                        finished = true;
                        match m.pointer("/result/stopReason").and_then(Value::as_str).unwrap_or("end_turn") {
                            "end_turn" => {}
                            "max_tokens" | "max_turn_requests" => answer.push_str("\n\n(Gemini hit its length limit; the answer may be cut short.)"),
                            other => failed = Some(format!("Gemini ended the turn: {other}")),
                        }
                        // agy keeps serving after the answer: end it.
                        crate::shell::kill_tree(pid);
                    }
                    _ => {}
                }
                return;
            }
            if let Some(rid) = m.get("id").cloned() {
                if method != "session/request_permission" {
                    put(json!({ "jsonrpc": "2.0", "id": rid, "error": { "code": -32601, "message": "not supported by PhDeskAI" } }));
                    return;
                }
                let tc = params.get("toolCall").cloned().unwrap_or(Value::Null);
                let title = tc.get("title").and_then(Value::as_str).unwrap_or("").to_string();
                let verdict = gemini_handoff_allows(&root, edits, &tc);
                if r.transcript.len() < MAX_TRANSCRIPT {
                    match &verdict {
                        Ok(()) => r.transcript.push_str(&format!("Allowed to change: {}\n\n", short(&title, 200))),
                        Err(why) => r.transcript.push_str(&format!("Refused ({why}): {}\n\n", short(&title, 200))),
                    }
                }
                let want = if verdict.is_ok() { "allow_once" } else { "reject_once" };
                let opts = params.get("options").and_then(Value::as_array).cloned().unwrap_or_default();
                let result = match opts.iter().find(|o| o.get("kind").and_then(Value::as_str) == Some(want)).and_then(|o| o.get("optionId")).cloned() {
                    Some(id) => json!({ "outcome": { "outcome": "selected", "optionId": id } }),
                    None => json!({ "outcome": { "outcome": "cancelled" } }),
                };
                put(json!({ "jsonrpc": "2.0", "id": rid, "result": result }));
                return;
            }
            if method != "session/update" {
                return;
            }
            let u = params.get("update").cloned().unwrap_or(Value::Null);
            match u.get("sessionUpdate").and_then(Value::as_str).unwrap_or("") {
                "agent_message_chunk" => {
                    if let Some(t) = u.pointer("/content/text").and_then(Value::as_str) {
                        answer.push_str(t);
                    }
                }
                "tool_call" => {
                    let title = short(u.get("title").and_then(Value::as_str).unwrap_or(""), 120);
                    if !title.is_empty() {
                        progress(&title);
                        if r.transcript.len() < MAX_TRANSCRIPT {
                            if !answer.trim().is_empty() {
                                r.transcript.push_str(answer.trim());
                                r.transcript.push_str("\n\n");
                                answer.clear();
                            }
                            r.transcript.push_str(&format!("• {title}\n\n"));
                        }
                    }
                }
                _ => {}
            }
        });
    }
    drop(tx);
    let status = child.wait();
    done.store(true, Ordering::SeqCst);
    let _ = writer.join();
    if let Some(t) = err_thread {
        let _ = t.join();
    }
    let (stopped, late) = *killed.lock().unwrap();
    r.cancelled = stopped;
    r.timed_out = late;
    r.exit_code = status.ok().and_then(|s| s.code());
    r.ms = start.elapsed().as_millis() as u64;
    r.answer = crate::shell::cap_text(answer.trim(), 100_000);
    if r.answer.is_empty() && finished && r.transcript.contains("Refused (") {
        r.answer = "Gemini stopped without an answer after PhDeskAI refused a step (see above). Ask again, or allow edits for this run.".into();
    }
    if !r.answer.is_empty() && r.transcript.len() < MAX_TRANSCRIPT {
        r.transcript.push_str(&r.answer.clone());
        r.transcript.push('\n');
    }
    r.ok = !stopped && !late && finished && failed.is_none();
    if !r.ok && !stopped && !late {
        let mut why = failed.unwrap_or_default();
        let err = err_tail.lock().unwrap().trim().to_string();
        if why.is_empty() && !err.is_empty() {
            why = crate::shell::cap_text(&err, 2_000);
        }
        if why.is_empty() {
            why = "Gemini ended without an answer.".into();
        }
        if why.to_lowercase().contains("login") || why.to_lowercase().contains("auth") {
            why.push_str("\n(Sign in again in Settings › Other AIs, then try again.)");
        }
        r.transcript.push_str(&format!("Error: {why}\n"));
        if r.answer.is_empty() {
            r.answer = why;
        }
    }
    Ok(r)
}

/// The tool the chat model gets when agents are installed.
pub fn definition(found: &[AgentInfo], work: bool) -> Value {
    let ids: Vec<&str> = found.iter().map(|a| a.id.as_str()).collect();
    let names: Vec<&str> = found.iter().map(|a| a.name.as_str()).collect();
    let mut props = json!({
        "agent": { "type": "string", "enum": ids, "description": "Which AI." },
        "task": { "type": "string", "description": "The full task, self-contained: the other AI does not see this chat. Say what to look at and what to report." },
    });
    if work {
        props["allow_edits"] = json!({ "type": "boolean", "description": "Let it change files to do the task (default false: it only reads and reports)." });
    }
    json!({
        "type": "function",
        "function": {
            "name": "ask_agent",
            "description": format!(
                "Hand a task to another AI coding agent installed on this computer ({}), working in this project folder. \
                 It answers with its findings. Use it when the user asks for it (e.g. \"have Codex review this\", \"ask Claude\"). \
                 Read-only unless allow_edits. Every run asks the user first (it uses their own subscription). \
                 After a review, either fix the findings yourself or, if the user wants, ask the agent again with allow_edits.",
                names.join(", ")
            ),
            "parameters": { "type": "object", "properties": props, "required": ["agent", "task"] }
        }
    })
}

/// "/codex review src" → ("codex", "review src"), when that agent is known.
pub fn slash(text: &str) -> Option<(&'static str, &str)> {
    let t = text.trim_start();
    let rest = t.strip_prefix('/')?;
    KNOWN.iter().filter(|k| handoff(k.0)).find_map(|(id, _, _)| {
        let r = rest.strip_prefix(id)?;
        (r.is_empty() || r.starts_with(char::is_whitespace)).then(|| (*id, r.trim()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_npm_shims_are_resolved() {
        // npm's cmd-shim (npm 10/11), as it is written into %APPDATA%\npm\claude.cmd.
        let npm = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n  SET PATHEXT=%PATHEXT:;.JS;=;%\r\n)\r\n\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \"%dp0%\\node_modules\\@anthropic-ai\\claude-code\\cli.js\" %*\r\n";
        let dir = Path::new("/users/x/appdata/roaming/npm");
        assert_eq!(shim_script(npm, dir), Some(dir.join("node_modules").join("@anthropic-ai").join("claude-code").join("cli.js")));
        // pnpm style: %~dp0 and a parent folder.
        let pnpm = "@SETLOCAL\r\n@IF EXIST \"%~dp0\\node.exe\" (\r\n  \"%~dp0\\node.exe\"  \"%~dp0\\..\\pnpm-global\\5\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n) ELSE (\r\n  node  \"%~dp0\\..\\pnpm-global\\5\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n)\r\n";
        let d2 = Path::new("/l/pnpm");
        assert_eq!(shim_script(pnpm, d2), Some(Path::new("/l").join("pnpm-global").join("5").join("node_modules").join("@openai").join("codex").join("bin").join("codex.js")));
        // Anything else (a batch file that runs a program by name, variables in the path) is not used.
        assert_eq!(shim_script("@echo off\r\nclaude-real.exe %*\r\n", dir), None);
        assert_eq!(shim_script("\"%dp0%\\%X%\\cli.js\"", dir), None);
    }

    #[test]
    fn nvm_folders_newest_first() {
        assert_eq!(node_version(Path::new("/h/.nvm/versions/node/v22.11.0/bin")), (22, 11, 0));
        assert!(node_version(Path::new("/h/.nvm/versions/node/v20.9.1/bin")) < node_version(Path::new("/h/.nvm/versions/node/v20.10.0/bin")));
        let h = tempfile::tempdir().unwrap();
        for v in ["v18.1.0", "v22.3.0", "v20.0.0"] {
            std::fs::create_dir_all(h.path().join(".nvm/versions/node").join(v).join("bin")).unwrap();
        }
        let d = linux_home_dirs(h.path());
        assert!(d[0].ends_with("v22.3.0/bin") && d[2].ends_with("v18.1.0/bin"));
    }

    #[test]
    fn terminal_lines_are_quoted() {
        let p = Path::new("/Users/x/it's/claude");
        if cfg!(windows) {
            assert!(terminal_program(p).starts_with("& '"));
        } else {
            assert_eq!(terminal_program(p), "'/Users/x/it'\\''s/claude'");
        }
    }

    #[test]
    fn slash_commands() {
        assert_eq!(slash("/codex review src"), Some(("codex", "review src")));
        assert_eq!(slash("  /claude  audit the auth code "), Some(("claude", "audit the auth code")));
        assert_eq!(slash("/claude"), Some(("claude", "")));
        assert_eq!(slash("/codexx hi"), None);
        assert_eq!(slash("please /codex"), None);
        assert_eq!(slash("/image a fox"), None);
    }

    #[test]
    fn read_only_by_default() {
        let d = Path::new("/p");
        let a = args("claude", d, false);
        assert!(a.windows(2).any(|w| w[0] == "--tools" && w[1] == "Read,Grep,Glob"));
        assert!(a.contains(&"--strict-mcp-config".to_string()));
        for x in [&a, &args("claude", d, true)] {
            assert!(x.windows(2).any(|w| w[0] == "--setting-sources" && w[1] == "user"));
            assert!(x.windows(2).any(|w| w[0] == "--settings" && w[1].contains("\"disableAllHooks\":true")));
        }
        assert!(!a.iter().any(|x| x.contains("Bash") || x == "bypassPermissions"));
        let e = args("claude", d, true);
        assert!(e.windows(2).any(|w| w[0] == "--tools" && w[1] == "Read,Grep,Glob,Edit,Write"));
        assert!(!e.iter().any(|x| x.contains("Bash")));
        let c = args("codex", d, false);
        assert!(c.windows(2).any(|w| w[0] == "-s" && w[1] == "read-only"));
        assert!(!c.iter().any(|x| x.contains("dangerously")));
        assert!(args("codex", d, true).windows(2).any(|w| w[0] == "-s" && w[1] == "workspace-write"));
        assert_eq!(c.last().map(String::as_str), Some("-"));
    }

    #[test]
    fn gemini_handoff_rules() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "x").unwrap();
        let root = crate::paths::ProjectRoot::new(d.path().to_str().unwrap()).unwrap();
        let p = root.path().join("a.txt").to_string_lossy().to_string();
        let edit = json!({ "kind": "edit", "content": [{ "type": "diff", "path": p, "newText": "y" }] });
        let cmd = json!({ "kind": "execute", "rawInput": { "CommandLine": "ls" } });
        // Read-only: nothing. Allow edits: edits in the project only, never commands.
        assert!(gemini_handoff_allows(&root, false, &edit).is_err());
        assert!(gemini_handoff_allows(&root, true, &edit).is_ok());
        assert!(gemini_handoff_allows(&root, true, &cmd).is_err());
        let out = json!({ "kind": "edit", "content": [{ "type": "diff", "path": "/etc/hosts", "newText": "y" }] });
        assert!(gemini_handoff_allows(&root, true, &out).is_err());
        let hook = json!({ "kind": "edit", "content": [{ "type": "diff", "path": root.path().join(".git/hooks/pre-commit").to_string_lossy(), "newText": "y" }] });
        assert!(gemini_handoff_allows(&root, true, &hook).is_err());
        assert!(gemini_handoff_allows(&root, true, &json!({ "kind": "edit" })).is_err());
    }

    #[test]
    fn long_lines_are_cut_and_secrets_stay_home() {
        let mut got = vec![];
        let input = format!("short\n{}\nafter", "x".repeat(50));
        bounded_lines(input.as_bytes(), 10, |l| got.push(l.to_string()));
        assert_eq!(got, vec!["short".to_string(), "x".repeat(10), "after".to_string()]);
        assert!(env_allowed("codex", "HOME") && env_allowed("claude", "LC_ALL") && env_allowed("codex", "CODEX_HOME"));
        assert!(env_allowed("codex", "OPENAI_API_KEY") && env_allowed("claude", "ANTHROPIC_API_KEY"));
        assert!(!env_allowed("codex", "ANTHROPIC_API_KEY") && !env_allowed("claude", "OPENAI_API_KEY"));
        for k in ["LLAMA_API_KEY", "AWS_SECRET_ACCESS_KEY", "GITHUB_TOKEN", "CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT", "DYLD_INSERT_LIBRARIES"] {
            assert!(!env_allowed("claude", k) && !env_allowed("codex", k), "{k} must not reach the other AI");
        }
    }

    #[test]
    fn reads_codex_events() {
        let p = parse("codex", r#"{"type":"item.completed","item":{"id":"i1","type":"agent_message","text":"src/units.js exports 3 functions."}}"#);
        assert_eq!(p.answer.as_deref(), Some("src/units.js exports 3 functions."));
        let p = parse("codex", r#"{"type":"item.completed","item":{"type":"command_execution","command":"rg -n export src","exit_code":0}}"#);
        assert_eq!(p.text.as_deref(), Some("$ rg -n export src  (exit 0)"));
        let p = parse("codex", r#"{"type":"turn.completed","usage":{"input_tokens":37209,"output_tokens":86,"reasoning_output_tokens":0}}"#);
        assert_eq!(p.usage.as_deref(), Some("37209 tokens in · 86 out"));
        let p = parse("codex", r#"{"type":"turn.failed","error":{"message":"quota"}}"#);
        assert_eq!(p.failed.as_deref(), Some("quota"));
        assert_eq!(parse("codex", "not json"), Parsed::default());
    }

    #[test]
    fn reads_claude_events() {
        let p = parse("claude", r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Looking."},{"type":"tool_use","name":"Read","input":{"file_path":"/p/src/a.js"}}]}}"#);
        assert_eq!(p.text.as_deref(), Some("Looking.\n→ Read /p/src/a.js"));
        let p = parse("claude", r#"{"type":"result","subtype":"success","is_error":true,"result":"Not logged in · Please run /login","num_turns":1,"total_cost_usd":0}"#);
        assert_eq!(p.failed.as_deref(), Some("Not logged in · Please run /login"));
        assert_eq!(p.usage.as_deref(), Some("1 turns"));
    }
}
