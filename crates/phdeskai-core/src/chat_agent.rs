//! Claude Code or Codex as a chat's model. Every message goes to that AI's own ongoing session (resumed, so
//! follow-ups work), and every file change or command it wants passes PhDeskAI's approvals at the chat's
//! permission level, exactly like PhDeskAI's own model: Claude asks over its stdio permission protocol (an "ask"
//! rule makes it ask for every tool, even `ls`), Codex over its app-server (approval policy "untrusted").
//! Their steps are saved as ordinary PhDeskAI steps (Read, Edit, Ran…), their text as replies.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::ChildStdin;

use crate::agent::{ask, push_and_save, Decision, Event, Host, RunCtx};
use crate::agents::{self, AgentInfo};
use crate::model::{Chat, Message, Mode, Project, Role, ToolCall, ToolRecord, ToolStatus};
use crate::paths::ProjectRoot;
use crate::{Error, Result};

/// One event line from the other AI; longer lines (a huge tool result) are skipped, never kept whole.
const MAX_LINE: usize = 4 * 1024 * 1024;
/// Earlier messages given as context when a chat starts a new session with the other AI.
const MAX_HISTORY: usize = 12_000;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Level {
    /// Chat mode: looks only.
    ReadOnly,
    /// Plan mode: looks, then writes a plan.
    Plan,
    /// Work mode: may edit and run commands (each passing the chat's permissions).
    Work,
}

impl Level {
    fn of(m: &Mode) -> Self {
        match m {
            Mode::Chat => Level::ReadOnly,
            Mode::Plan => Level::Plan,
            Mode::Work => Level::Work,
        }
    }
}

/// What a run tells the app afterwards.
#[derive(Default, Debug)]
pub struct Outcome {
    /// The session/thread id to resume next time.
    pub session: Option<String>,
    /// Usage the AI reported (tokens, cost, limit state), for Usage.
    pub usage: Option<Value>,
    /// The saved session could not be resumed (deleted or expired): the caller starts a new one.
    resume_failed: bool,
    /// The session has grown large and this AI cannot shorten it itself (Gemini): the next message starts a
    /// new session, with the latest part of the chat as context.
    fresh_next: bool,
}

pub async fn run(host: Arc<dyn Host>, mut chat: Chat, project: Option<Project>, rc: RunCtx, usage: Arc<crate::usage::Ledger>) -> Chat {
    let from = chat.messages.iter().rposition(|m| m.role == Role::User).unwrap_or(0);
    chat.suggest = None;
    // Outside text from earlier answers (also after a restart): web searches, and PhDeskAI's own tools that bring it.
    if chat.messages.iter().any(|m| m.tool.as_ref().is_some_and(|t| t.summary.starts_with("Searched the web:") || crate::agent::brings_outside_text(&t.name))) {
        rc.sites.lock().unwrap().outside_text = true;
    }
    let res = run_inner(host.as_ref(), &mut chat, project, &rc, &usage).await;
    host.emit(Event::Progress { text: String::new() });
    if let Err(e) = res {
        host.emit(Event::Error { text: e.to_string() });
    }
    crate::agent::finish_suggestion(host.as_ref(), &mut chat, from, &rc);
    host.emit(Event::Done);
    chat
}

async fn run_inner(host: &dyn Host, chat: &mut Chat, project: Option<Project>, rc: &RunCtx, usage: &crate::usage::Ledger) -> Result<()> {
    let ca = chat.agent.clone().ok_or_else(|| Error::msg("this chat has no other AI chosen"))?;
    let p = project.ok_or_else(|| Error::msg("Open a project folder first: Claude Code, Codex and Gemini work in a folder."))?;
    let name = agents::name_of(&ca.id).unwrap_or("That AI");
    let root = Roots { project: ProjectRoot::new(&p.path)?, scratch: open_scratch(host, rc, name) };
    let ag = agents::find(&ca.id).ok_or_else(|| Error::msg(format!("{name} is not installed on this computer any more. See Settings › Other AIs.")))?;
    if agents::inside_project(&ag, root.path()) {
        return Err(Error::msg(format!("Refused: the {name} found first on your PATH is inside this project ({}).", ag.path.display())));
    }
    let last = chat.messages.iter().rposition(|m| m.role == Role::User).ok_or_else(|| Error::msg("nothing to answer"))?;
    let pics = pictures(&chat.messages[last].images);
    let text = user_text(&chat.messages[last]);
    let earlier = history(&chat.messages[..last], "Earlier in this conversation (for context; you may not have seen it):");
    let level = Level::of(&chat.mode);
    let asked_handoff = crate::memory::wants_handoff(&chat.messages[last].content);
    let mut session = ca.session.clone();
    let seen = ca.upto.unwrap_or(last);
    if session.is_some() && last < seen {
        // Rewound (Regenerate, an edited message): the saved session holds answers the chat no longer has.
        session = None;
    }
    // What was said in this chat since this AI last answered (e.g. with PhDeskAI's own model in between).
    let meanwhile = if session.is_some() && last > seen { history(&chat.messages[seen..last], "Meanwhile in this chat (without you):") } else { String::new() };
    host.emit(Event::Progress { text: format!("{name} is working…") });
    let mut out = Outcome::default();
    let t0 = std::time::Instant::now();
    // Only pictures written from here on count as made in this run (see `generated_picture`).
    let started = SystemTime::now();
    for attempt in 0..2 {
        // A new session gets the earlier messages as context; a resumed one already has them.
        let before = if session.is_none() { &earlier } else { &meanwhile };
        let prompt = if before.is_empty() { text.clone() } else { format!("{before}\n\nThe user's new message:\n{text}") };
        let prompt = match &root.scratch {
            Some(s) => format!("{} {}\n\n{prompt}", scratch_line(s.path()), crate::agents::NO_GUI),
            None => format!("{}\n\n{prompt}", crate::agents::NO_GUI),
        };
        let prompt = if rc.suggest { format!("({})\n\n{prompt}", crate::suggest::INSTRUCTION) } else { prompt };
        // The project's handoff note (what the other AIs did and what is next) and how to update it.
        let prompt = match &rc.memory {
            Some(m) => match m.handoff_section(&p.id, false, asked_handoff) {
                s if s.is_empty() => prompt,
                s => format!("{}\n\n---\n\n{prompt}", s.trim()),
            },
            None => prompt,
        };
        let model = (!ca.model.is_empty()).then_some(ca.model.as_str());
        let effort = ca.effort.as_deref();
        out = match ag.id.as_str() {
            "claude" => claude(host, chat, rc, &ag, &root, level, &prompt, &pics, model, effort, session.as_deref()).await?,
            "gemini" => gemini(host, chat, rc, &ag, &root, level, &prompt, &pics, model, effort, session.as_deref()).await?,
            _ => codex(host, chat, rc, &ag, &root, level, &prompt, &pics, model, effort, session.as_deref(), started).await?,
        };
        if out.resume_failed && attempt == 0 {
            host.emit(Event::Notice { text: format!("{name} could not continue its earlier session: starting a new one (with this chat as context).") });
            session = None;
            continue;
        }
        break;
    }
    // Pictures the answer points at by file path (any of the AIs may make one and only say where it is):
    // shown in the chat, when the file was made in this run and is in the project, this chat's scratch
    // folder or that AI's own folder for made pictures.
    {
        let home = agents::home();
        let mut folders = vec![PathBuf::from(&p.path), home.join(".codex").join("generated_images"), home.join(".gemini").join("antigravity-cli").join("brain")];
        folders.extend(rc.scratch.clone());
        if attach_named_pictures(&mut chat.messages, last, &folders, started) {
            if let Err(e) = host.save(chat) {
                host.emit(Event::Error { text: format!("could not save the chat: {e}") });
            }
        }
    }
    // The updated handoff note, written at the end of the answer: saved. It stays in the answer, so the user
    // reads exactly what the next AI will be shown.
    if let Some(m) = rc.memory.as_ref().filter(|_| asked_handoff) {
        if let Some(i) = chat.messages.iter().rposition(|x| x.role == Role::Assistant && !x.content.trim().is_empty()).filter(|i| *i > last) {
            if let Some((_, note)) = crate::memory::split_handoff(&chat.messages[i].content) {
                match m.save_handoff(&p.id, &note) {
                    Ok(_) => host.emit(Event::Notice { text: "Saved the project's handoff note (Settings › Memory shows and edits it).".into() }),
                    Err(e) => host.emit(Event::Notice { text: format!("The handoff note could not be saved: {e}") }),
                }
            }
        }
    }
    let len = chat.messages.len();
    if out.fresh_next && out.session.is_some() {
        out.session = None;
        if let Some(a) = chat.agent.as_mut().filter(|a| a.id == ca.id) {
            a.session = None;
            a.upto = None;
            if let Err(e) = host.save(chat) {
                host.emit(Event::Error { text: format!("could not save the chat: {e}") });
            }
        }
        host.emit(Event::Notice { text: format!("This chat had grown large for {name}: its next message starts a fresh session with the latest part of this chat (auto-compact), which uses less of your limit.") });
    }
    if let Some(a) = chat.agent.as_mut().filter(|a| a.id == ca.id) {
        if out.session.is_some() && (a.session != out.session || a.upto != Some(len)) {
            a.session = out.session.clone();
            a.upto = Some(len);
            if let Err(e) = host.save(chat) {
                host.emit(Event::Error { text: format!("could not save the chat: {e}") });
            }
        }
    }
    let u = out.usage.take().unwrap_or(Value::Null);
    usage.agent(&ca.id, totals(&u, t0.elapsed().as_millis() as u64), u.get("limit").cloned());
    Ok(())
}

/// This chat's scratch folder, made private (0700) before the run. None (with a notice) if it can't be made: the
/// AI then works in the project only.
fn open_scratch(host: &dyn Host, rc: &RunCtx, name: &str) -> Option<ProjectRoot> {
    let dir = rc.scratch.as_ref()?;
    let made = crate::store::make_private_dir(dir).and_then(|_| ProjectRoot::new(&dir.to_string_lossy()));
    match made {
        Ok(r) => Some(r),
        Err(e) => {
            host.emit(Event::Notice { text: format!("This chat's scratch folder could not be made ({e}): {name} works in the project folder only.") });
            None
        }
    }
}

/// The one line each AI is told about the scratch folder.
fn scratch_line(dir: &Path) -> String {
    format!("Working files (screenshots, notes, temp files) go in {}, not /tmp.", crate::paths::plain(dir).display())
}

/// Claude's and Codex's usage reports, as one shape.
fn totals(u: &Value, ms: u64) -> crate::usage::AgentTotals {
    let n = |p: &str| u.pointer(p).and_then(Value::as_u64).unwrap_or(0);
    crate::usage::AgentTotals {
        runs: 1,
        input_tokens: n("/usage/input_tokens") + n("/usage/cache_creation_input_tokens") + n("/input"),
        output_tokens: n("/usage/output_tokens") + n("/output"),
        cached_tokens: n("/usage/cache_read_input_tokens") + n("/cached"),
        cost_usd: u.get("cost_usd").and_then(Value::as_f64).unwrap_or(0.0),
        ms,
    }
}

fn user_text(m: &Message) -> String {
    let mut t = m.content.clone();
    for a in &m.attachments {
        if !a.text.is_empty() {
            t.push_str(&format!("\n\nAttached file {}:\n```\n{}\n```", a.name, a.text));
        }
    }
    t
}

/// The conversation so far as plain text (newest kept when it is long), for a new session's first message.
fn history(msgs: &[Message], header: &str) -> String {
    let mut parts: Vec<String> = vec![];
    for m in msgs {
        let c = m.content.trim();
        if c.is_empty() {
            continue;
        }
        match m.role {
            Role::User => parts.push(format!("User: {c}")),
            Role::Assistant => parts.push(format!("Assistant: {c}")),
            _ => {}
        }
    }
    if parts.is_empty() {
        return String::new();
    }
    let mut body = parts.join("\n\n");
    if body.len() > MAX_HISTORY {
        let mut cut = body.len() - MAX_HISTORY;
        while !body.is_char_boundary(cut) {
            cut += 1;
        }
        body = format!("…{}", &body[cut..]);
    }
    format!("{header}\n\n{body}")
}

/// Reads one line, skipping (returning empty) a line longer than `max`. None = end of stream.
async fn next_line<R: AsyncBufRead + Unpin>(r: &mut R, max: usize) -> std::io::Result<Option<String>> {
    let mut buf: Vec<u8> = Vec::new();
    let mut over = false;
    loop {
        let avail = r.fill_buf().await?;
        if avail.is_empty() {
            return Ok((!buf.is_empty() || over).then(|| if over { String::new() } else { String::from_utf8_lossy(&buf).into_owned() }));
        }
        if let Some(i) = avail.iter().position(|&b| b == b'\n') {
            if !over && buf.len() + i <= max {
                buf.extend_from_slice(&avail[..i]);
            } else {
                over = true;
            }
            r.consume(i + 1);
            return Ok(Some(if over { String::new() } else { String::from_utf8_lossy(&buf).into_owned() }));
        }
        let n = avail.len();
        if !over && buf.len() + n <= max {
            buf.extend_from_slice(avail);
        } else {
            over = true;
            buf = Vec::new();
        }
        r.consume(n);
    }
}

/// Ends the whole process group when the run is over, however it ends.
struct Reap(u32);
impl Drop for Reap {
    fn drop(&mut self) {
        crate::shell::kill_tree(self.0);
    }
}

struct Proc {
    stdin: ChildStdin,
    lines: BufReader<tokio::process::ChildStdout>,
    child: tokio::process::Child,
    err: Arc<Mutex<String>>,
    _listed: agents::Listed,
    _reap: Reap,
}

fn spawn(ag: &AgentInfo, root: &ProjectRoot, args: &[String]) -> Result<Proc> {
    let mut c = agents::command(ag, root.path());
    c.args(args);
    let mut child = tokio::process::Command::from(c).spawn().map_err(|e| Error::msg(format!("could not start {}: {e}", ag.name)))?;
    let pid = child.id().ok_or_else(|| Error::msg("the process ended at once"))?;
    let reap = Reap(pid);
    let listed = agents::list(pid).ok_or_else(|| Error::msg("PhDeskAI is quitting"))?;
    let stdin = child.stdin.take().ok_or_else(|| Error::msg("no stdin"))?;
    let lines = BufReader::new(child.stdout.take().ok_or_else(|| Error::msg("no stdout"))?);
    let err = Arc::new(Mutex::new(String::new()));
    if let Some(mut se) = child.stderr.take() {
        let e = err.clone();
        tokio::spawn(async move {
            let mut b = [0u8; 4096];
            while let Ok(n) = se.read(&mut b).await {
                if n == 0 {
                    break;
                }
                let mut s = e.lock().unwrap();
                s.push_str(&String::from_utf8_lossy(&b[..n]));
                if s.len() > 8_000 {
                    let mut cut = s.len() - 4_000;
                    while !s.is_char_boundary(cut) {
                        cut += 1;
                    }
                    *s = s[cut..].to_string();
                }
            }
        });
    }
    Ok(Proc { stdin, lines, child, err, _listed: listed, _reap: reap })
}

async fn send(stdin: &mut ChildStdin, v: &Value) -> Result<()> {
    let mut s = v.to_string();
    s.push('\n');
    stdin.write_all(s.as_bytes()).await.map_err(|e| Error::msg(format!("the other AI stopped listening: {e}")))?;
    stdin.flush().await.map_err(|e| Error::msg(e.to_string()))
}

/// Sends a (possibly large) message, giving up if Stop comes first (a CLI that stops reading would block the
/// write forever). false = stopped.
async fn send_or_stop(stdin: &mut ChildStdin, v: &Value, rc: &RunCtx) -> Result<bool> {
    tokio::select! {
        r = send(stdin, v) => r.map(|_| true),
        _ = rc.cancel.cancelled() => Ok(false),
    }
}

/// Where the other AI may work: the project folder, plus this chat's scratch folder in PhDeskAI's data (working files
/// such as screenshots and notes). Derefs to the project, which is what everything else is about.
struct Roots {
    project: ProjectRoot,
    scratch: Option<ProjectRoot>,
}

impl std::ops::Deref for Roots {
    type Target = ProjectRoot;
    fn deref(&self) -> &ProjectRoot {
        &self.project
    }
}

/// How a scratch file is named on cards and steps (never confused with a project file of the same name).
const SCRATCH_LABEL: &str = "(scratch)";

/// A path inside one confinement root, as (root-relative path, checked absolute path). Absolute paths must already
/// be under the root; relative ones are taken from it. Links are followed and the REAL target must stay inside.
fn under(root: &ProjectRoot, p: &str, write: bool, relative_ok: bool) -> Option<(String, PathBuf)> {
    let path = Path::new(p);
    if !path.is_absolute() && !relative_ok {
        return None;
    }
    let abs = if path.is_absolute() { path.to_path_buf() } else { root.path().join(path) };
    let rel = abs.strip_prefix(root.path()).ok()?.to_string_lossy().to_string();
    let rel = if rel.is_empty() { ".".to_string() } else { rel };
    let checked = if write { root.resolve_for_write(&rel) } else { root.resolve_existing(&rel) };
    // The name of the REAL file (links followed): protected-file checks and cards must judge what is written.
    checked.ok().map(|c| (root.rel(&c), c))
}

/// A path inside this chat's scratch folder (absolute paths only: a relative path always means the project), shown
/// as "(scratch)/name". Same care as the project: `..`, links pointing out and broken links are refused.
fn in_scratch(scratch: &ProjectRoot, p: &str, write: bool) -> Option<(String, PathBuf)> {
    under(scratch, p, write, false).map(|(rel, abs)| (if rel == "." { SCRATCH_LABEL.to_string() } else { format!("{SCRATCH_LABEL}/{rel}") }, abs))
}

/// A path the other AI named, as (display path, checked absolute path): inside the project (project-relative name)
/// or inside the chat's scratch folder ("(scratch)/…"). None = anywhere else.
fn in_project(roots: &Roots, p: &str, write: bool) -> Option<(String, PathBuf)> {
    under(&roots.project, p, write, true).or_else(|| roots.scratch.as_ref().and_then(|s| in_scratch(s, p, write)))
}

/// The steps of one run: started (shown as a PhDeskAI tool step) and finished (its result).
#[derive(Default)]
struct Steps {
    open: HashMap<String, (String, String, Option<String>)>,
    /// Steps PhDeskAI declined, with the reason.
    denied: HashMap<String, String>,
}

impl Steps {
    fn start(&mut self, host: &dyn Host, chat: &mut Chat, id: &str, name: &str, summary: String, args: Value) {
        if self.open.contains_key(id) {
            return;
        }
        host.emit(Event::Progress { text: summary.clone() });
        let mut a = Message::new(Role::Assistant);
        a.tool_calls = vec![ToolCall { id: id.to_string(), name: name.into(), arguments: args.to_string() }];
        push_and_save(host, chat, a);
        self.open.insert(id.to_string(), (name.to_string(), summary, None));
    }
    fn diff(&mut self, id: &str, d: String) {
        if let Some(s) = self.open.get_mut(id) {
            s.2 = Some(d);
        }
    }
    fn finish(&mut self, host: &dyn Host, chat: &mut Chat, id: &str, ok: bool, output: &str) {
        let Some((name, summary, diff)) = self.open.remove(id) else { return };
        let denied = self.denied.remove(id);
        let status = if denied.is_some() {
            ToolStatus::Denied
        } else if ok {
            ToolStatus::Ok
        } else {
            ToolStatus::Error
        };
        let output = denied.map(|r| if r.is_empty() { "Declined.".to_string() } else { format!("Declined: {r}") }).unwrap_or_else(|| crate::shell::cap_text(output, 16_000));
        let mut t = Message::new(Role::Tool);
        t.tool_call_id = Some(id.to_string());
        t.content = output.clone();
        t.tool = Some(ToolRecord { name, summary, status, diff, output, meta: None });
        push_and_save(host, chat, t);
    }
    /// Steps that never got a result (stopped): closed, so the chat shows no step still running.
    fn close_all(&mut self, host: &dyn Host, chat: &mut Chat, why: &str) {
        let ids: Vec<String> = self.open.keys().cloned().collect();
        for id in ids {
            self.finish(host, chat, &id, false, why);
        }
    }
}

/// Absolute paths of picture files named in an answer (in a link, in backticks or bare), in order, no repeats.
fn picture_paths(text: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for (i, _) in text.match_indices('/') {
        // A path starts at a "/" that follows a bracket, quote, backtick, space or the start of the text.
        if i > 0 && !text[..i].ends_with(|c: char| c.is_whitespace() || "(<`\"'[".contains(c)) {
            continue;
        }
        let rest = &text[i..];
        // Inside a link, quotes or backticks a path may hold spaces; a bare one ends at the first space.
        let bare = i == 0 || text[..i].ends_with(char::is_whitespace);
        let end = rest.find(|c: char| c == '\n' || ")>`\"'".contains(c) || (bare && c.is_whitespace())).unwrap_or(rest.len());
        let cand = rest[..end].trim_end_matches(|c: char| c == '.' || c == ',' || c.is_whitespace()).replace("%20", " ");
        let low = cand.to_lowercase();
        if cand.len() <= 1024 && [".png", ".jpg", ".jpeg", ".webp"].iter().any(|e| low.ends_with(e)) && !out.contains(&cand) {
            out.push(cand);
        }
        if out.len() >= 8 {
            break;
        }
    }
    out
}

/// Puts the pictures that this run's answers (the messages after `last`) name by file path into those
/// answers: at most 4, each only when `generated_picture` accepts it for one of `folders`. True when a
/// message changed.
fn attach_named_pictures(messages: &mut [Message], last: usize, folders: &[PathBuf], since: SystemTime) -> bool {
    let have: Vec<String> = messages[last..].iter().flat_map(|m| m.images.iter().cloned()).collect();
    let mut added = 0;
    for m in messages.iter_mut().skip(last + 1) {
        if m.role != Role::Assistant || !m.images.is_empty() {
            continue;
        }
        for path in picture_paths(&m.content) {
            if added >= 4 {
                break;
            }
            if let Some(data) = folders.iter().find_map(|f| generated_picture(Path::new(&path), f, since).ok()) {
                if !have.contains(&data) && !m.images.contains(&data) {
                    m.images.push(data);
                    added += 1;
                }
            }
        }
    }
    added > 0
}

/// Whether a file last written at `modified` was written during the run that started at `since`. Compared
/// in whole seconds (some disks keep file times no finer); a time in the future does not count either.
fn made_since(modified: SystemTime, since: SystemTime, now: SystemTime) -> bool {
    let secs = |t: SystemTime| t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).ok();
    match (secs(modified), secs(since), secs(now)) {
        (Some(m), Some(s), Some(n)) => m >= s && m <= n.saturating_add(2),
        _ => false,
    }
}

/// A picture another AI made during this run, as a data URL for the chat. Only a real picture file (PNG,
/// JPEG or WebP, at most 20 MB, not a link) that really lies inside `folder` (the project, the chat's
/// scratch folder or that AI's folder for made pictures) and was written since `since`, the moment the run
/// started: a picture that was already there is never copied into the chat because an answer names it.
/// The kind of file and its time are read from the opened file, so they are those of the bytes copied.
fn generated_picture(path: &Path, folder: &Path, since: SystemTime) -> Result<String> {
    use base64::Engine;
    use std::io::Read;
    const MAX: u64 = 20 * 1024 * 1024;
    let bad = |m: &str| Error::msg(m);
    let folder = folder.canonicalize().map_err(|_| bad("its pictures folder was not found"))?;
    // Windows: no link on the way may lead to a network path (looking would contact it); see paths::check_links.
    crate::paths::check_links(path).map_err(|_| bad("the file was not found (or leads to a network path)"))?;
    // The named file itself must not be a link (a folder above it may be one: /tmp is, on macOS).
    if std::fs::symlink_metadata(path).map(|m| m.file_type().is_symlink()).unwrap_or(true) {
        return Err(bad("the file was not found (or is a link)"));
    }
    let real = path.canonicalize().map_err(|_| bad("the file was not found"))?;
    if !real.starts_with(&folder) {
        return Err(bad("the file is outside its pictures folder"));
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        // Never through a link put there after the checks above, and never waiting on a pipe.
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let f = opts.open(&real)?;
    let meta = f.metadata()?;
    if !meta.is_file() || meta.len() > MAX {
        return Err(bad("not a picture file PhDeskAI can show (over 20 MB?)"));
    }
    if !meta.modified().map(|t| made_since(t, since, SystemTime::now())).unwrap_or(false) {
        return Err(bad("the file was not made in this answer"));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    f.take(MAX + 1).read_to_end(&mut bytes)?;
    let mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        return Err(bad("the file is not a PNG, JPEG or WebP picture"));
    };
    Ok(format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(&bytes)))
}

fn say(host: &dyn Host, chat: &mut Chat, text: &str) {
    if text.trim().is_empty() {
        return;
    }
    let mut a = Message::new(Role::Assistant);
    a.content = text.trim().to_string();
    push_and_save(host, chat, a);
}

/// A command the other AI wants to run, judged like PhDeskAI's own `run_command`.
/// `command`: what the card shows; `check`: what the risk check reads (may hold more forms of it).
async fn decide_command(host: &dyn Host, rc: &RunCtx, level: Level, who: &str, command: &str, check: &str, summary: &str) -> Decision {
    let risky = match windows_wrapped_risky(command) {
        Some(r) => r,
        None => crate::shell::risky(check) || crate::shell::risky(command),
    };
    if level != Level::Work {
        // Read-only chats: Codex runs inside its read-only sandbox (no writes, no network); a command that
        // leaves the project or is flagged still asks.
        if !risky {
            return Decision::Allow;
        }
        return match ask(host, rc, "command", &format!("{who}: {summary}"), None, Some(command.to_string()), &|| false).await {
            Decision::Allow => Decision::Allow,
            Decision::Deny(r) => Decision::Deny(r),
            _ => Decision::Deny("Commands need their own approval.".into()),
        };
    }
    // The same Auto rules as PhDeskAI's own model: everything asks once outside text is in, and so does running a
    // file this chat wrote.
    let risky = risky || crate::agent::auto_must_ask(rc, check) || crate::agent::auto_must_ask(rc, command);
    let auto = || rc.perms.bypass.load(Ordering::SeqCst) || (!risky && rc.perms.commands.load(Ordering::SeqCst));
    if auto() {
        crate::agent::note_redirects(rc, check);
        return Decision::Allow;
    }
    match ask(host, rc, "command", &format!("{who}: {summary}"), None, Some(command.to_string()), &auto).await {
        Decision::Allow => {
            crate::agent::note_redirects(rc, check);
            Decision::Allow
        }
        Decision::Deny(r) => Decision::Deny(r),
        // "Allow all edits" never covers commands.
        _ => Decision::Deny("Commands need their own approval.".into()),
    }
}

/// A file change the other AI wants, judged like PhDeskAI's own edits. `special`: a protected file (git hooks,
/// editor tasks, executables…) that always asks except in Bypass.
async fn decide_edit(host: &dyn Host, rc: &RunCtx, level: Level, summary: &str, diff: String, special: bool, paths: &[String]) -> Decision {
    if level != Level::Work {
        return Decision::Deny("This chat is read-only: switch the permission menu to a level that may edit.".into());
    }
    let covered = || rc.perms.bypass.load(Ordering::SeqCst) || (!special && rc.perms.edits.load(Ordering::SeqCst));
    let d = if covered() {
        Decision::Allow
    } else {
        match ask(host, rc, "edit", summary, Some(diff), None, &covered).await {
            Decision::AllowAllEdits => {
                rc.perms.edits.store(true, Ordering::SeqCst);
                host.emit(Event::Notice { text: "Edits in this chat now apply without asking (Accept edits).".into() });
                Decision::Allow
            }
            Decision::AllowSite => Decision::Allow,
            d => d,
        }
    };
    // Files this AI changes count as written by the chat: running them later asks in Auto.
    if matches!(d, Decision::Allow | Decision::AllowAlways) {
        let mut st = rc.sites.lock().unwrap();
        for p in paths {
            st.written.insert(p.trim_start_matches("./").to_string());
        }
    }
    d
}

fn first_line(s: &str, n: usize) -> String {
    let l = s.lines().next().unwrap_or("");
    let t: String = l.chars().take(n).collect();
    if l.chars().count() > n || s.contains('\n') {
        format!("{t}…")
    } else {
        t
    }
}

// ───────────────────────────── Claude Code ─────────────────────────────

const CLAUDE_READ: &[&str] = &["Read", "Grep", "Glob"];
const CLAUDE_WORK: &[&str] = &["Read", "Grep", "Glob", "Edit", "Write", "Bash"];

/// A paid AI's session is shortened (by that AI itself) once one model call reads this many tokens: every later
/// message would send them again and count against the subscription. Claude Code accepts no less than 100k.
pub const COMPACT_AT: u64 = 120_000;

fn claude_args(level: Level, model: Option<&str>, effort: Option<&str>, session: Option<&str>, compact: bool, scratch: Option<&Path>, fast: bool) -> Vec<String> {
    let tools = if level == Level::Work { CLAUDE_WORK } else { CLAUDE_READ };
    // Every tool asks PhDeskAI (an "ask" rule beats Claude's own "this command is read-only" judgement), hooks off,
    // only the user's own settings (a project's .claude settings could grant itself permissions or hooks).
    let mut settings = json!({ "disableAllHooks": true, "permissions": { "ask": tools } });
    if fast {
        // Claude Code's own fast mode (it needs extra usage switched on in the user's Claude account; without
        // that Claude Code simply stays at normal speed).
        settings["fastMode"] = json!(true);
    }
    let mut a: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--permission-prompt-tool",
        "stdio",
        "--strict-mcp-config",
        "--setting-sources",
        "user",
        "--disable-slash-commands",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    a.extend(["--settings".into(), settings.to_string(), "--tools".into(), tools.join(",")]);
    a.extend(["--permission-mode".into(), if level == Level::Plan { "plan" } else { "default" }.into()]);
    if let Some(m) = model {
        a.extend(["--model".into(), m.into()]);
    }
    if let Some(e) = effort {
        a.extend(["--effort".into(), e.into()]);
    }
    if let Some(s) = session {
        a.extend(["--resume".into(), s.into()]);
    }
    if compact {
        a.extend(["--autocompact".into(), COMPACT_AT.to_string()]);
    }
    // The chat's scratch folder as a second working folder (its tools still ask PhDeskAI for every use). One `=` form:
    // the option takes several values and must not swallow what follows.
    if let Some(s) = scratch {
        a.push(format!("--add-dir={}", crate::paths::plain(s).display()));
    }
    a
}

/// A path for a step's title: project-relative, "(scratch)/…" in the scratch folder, else as given.
fn rel_of(root: &Roots, p: &str) -> String {
    let path = Path::new(p);
    if let Ok(r) = path.strip_prefix(root.path()) {
        return r.to_string_lossy().to_string();
    }
    match root.scratch.as_ref().and_then(|s| path.strip_prefix(s.path()).ok()) {
        Some(r) => format!("{SCRATCH_LABEL}/{}", r.to_string_lossy()),
        None => p.to_string(),
    }
}

/// PhDeskAI's step for one of Claude's tool uses: (tool name, summary).
fn claude_step(root: &Roots, tool: &str, input: &Value) -> (&'static str, String) {
    let g = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    match tool {
        "Read" => ("read_file", format!("Read {}", rel_of(root, &g("file_path")))),
        "Glob" => ("list_files", format!("Listed {}", g("pattern"))),
        "Grep" => ("search", format!("Searched for {}", first_line(&g("pattern"), 60))),
        "Edit" => ("edit_file", format!("Edit {}", rel_of(root, &g("file_path")))),
        "Write" => ("write_file", format!("Write {}", rel_of(root, &g("file_path")))),
        "Bash" => {
            let d = g("description");
            ("run_command", if d.is_empty() { format!("$ {}", first_line(&g("command"), 90)) } else { d })
        }
        _ => ("search", tool.to_string()),
    }
}

/// The new text of a file after Claude's Edit or Write (None = cannot apply, e.g. the text was not found).
fn claude_new_text(tool: &str, old: &str, input: &Value) -> Option<String> {
    match tool {
        "Write" => input.get("content").and_then(Value::as_str).map(String::from),
        "Edit" => {
            let o = input.get("old_string").and_then(Value::as_str)?;
            let n = input.get("new_string").and_then(Value::as_str)?;
            if o.is_empty() || !old.contains(o) {
                return None;
            }
            Some(if input.get("replace_all").and_then(Value::as_bool).unwrap_or(false) { old.replace(o, n) } else { old.replacen(o, n, 1) })
        }
        _ => None,
    }
}

/// Decides one of Claude's permission requests. Ok(()) = allow.
async fn claude_permission(host: &dyn Host, rc: &RunCtx, root: &Roots, level: Level, tool: &str, input: &Value) -> std::result::Result<Option<PathBuf>, String> {
    let g = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    match tool {
        "Read" | "Glob" | "Grep" => {
            // Reading stays inside the project folder (the same limit as PhDeskAI's own model).
            for k in ["file_path", "path"] {
                let p = g(k);
                if !p.is_empty() && in_project(root, &p, false).is_none() {
                    return Err(format!("{p} is outside the project folder; PhDeskAI keeps Claude Code inside it."));
                }
            }
            for k in ["pattern", "glob"] {
                let p = g(k);
                if tool != "Grep" || k == "glob" {
                    if p.starts_with('/') || p.starts_with('~') || p.split('/').any(|s| s == "..") {
                        return Err("Patterns must stay inside the project folder.".into());
                    }
                }
            }
            Ok(None)
        }
        "Edit" | "Write" => {
            let fp = g("file_path");
            let Some((rel, abs)) = in_project(root, &fp, true) else {
                return Err(format!("{fp} is outside the project folder; PhDeskAI keeps Claude Code inside it."));
            };
            let old = std::fs::read_to_string(&abs).unwrap_or_default();
            let new = claude_new_text(tool, &old, input).ok_or_else(|| "The text to replace was not found.".to_string())?;
            if old.len() + new.len() > 300_000 {
                return Err("This change is too large to show for approval.".into());
            }
            let diff = crate::tools::unified_diff(&rel, &old, &new);
            let special = crate::tools::needs_own_approval(&rel, &abs);
            let verb = if tool == "Write" && !abs.exists() { "Create" } else { "Edit" };
            match decide_edit(host, rc, level, &format!("Claude Code: {verb} {rel}"), diff, special, std::slice::from_ref(&rel)).await {
                // The approval is for the diff that was shown: refuse if the file changed while the card was open.
                // …and if the path now leads somewhere else (a link repointed while the card was open).
                Decision::Allow if in_project(root, &fp, true).map(|(_, a)| a) != Some(abs.clone()) => {
                    Err(format!("{fp} changed while waiting for approval; PhDeskAI keeps Claude Code inside the project folder."))
                }
                Decision::Allow if std::fs::read_to_string(&abs).unwrap_or_default() != old => {
                    Err(format!("{rel} changed while waiting for approval; read it again and redo the change."))
                }
                Decision::Allow => Ok(Some(abs)),
                Decision::Deny(r) => Err(r),
                _ => Err("Not allowed.".into()),
            }
        }
        "Bash" => {
            if level != Level::Work {
                return Err("This chat is read-only.".into());
            }
            let cmd = g("command");
            let d = g("description");
            let summary = if d.is_empty() { format!("$ {}", first_line(&cmd, 90)) } else { d };
            match decide_command(host, rc, level, "Claude Code", &cmd, &cmd, &summary).await {
                Decision::Allow => Ok(None),
                Decision::Deny(r) => Err(r),
                _ => Err("Not allowed.".into()),
            }
        }
        // Never offered (--tools), so never allowed.
        other => Err(format!("{other} is not available in PhDeskAI.")),
    }
}

fn tool_result_text(c: &Value) -> String {
    match c {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().filter_map(|b| b.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

/// A picture for another AI: its type and base64 data, from the message's `data:` URL.
pub struct Pic {
    pub mime: String,
    pub data: String,
}

/// The message's pictures that are images in a type all three AIs read (PNG, JPEG, GIF, WebP).
fn pictures(urls: &[String]) -> Vec<Pic> {
    urls.iter()
        .filter_map(|u| {
            let rest = u.strip_prefix("data:")?;
            let (mime, data) = rest.split_once(";base64,")?;
            matches!(mime, "image/png" | "image/jpeg" | "image/gif" | "image/webp").then(|| Pic { mime: mime.to_string(), data: data.to_string() })
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
async fn claude(host: &dyn Host, chat: &mut Chat, rc: &RunCtx, ag: &AgentInfo, root: &Roots, level: Level, prompt: &str, pics: &[Pic], model: Option<&str>, effort: Option<&str>, session: Option<&str>) -> Result<Outcome> {
    let mut p = spawn(ag, root, &claude_args(level, model, effort, session, rc.agent_compact, root.scratch.as_ref().map(|s| s.path()), chat.agent.as_ref().is_some_and(|a| a.fast)))?;
    let content = if pics.is_empty() {
        json!(prompt)
    } else {
        let mut parts: Vec<Value> = pics.iter().map(|p| json!({ "type": "image", "source": { "type": "base64", "media_type": p.mime, "data": p.data } })).collect();
        parts.push(json!({ "type": "text", "text": prompt }));
        Value::Array(parts)
    };
    send(&mut p.stdin, &json!({ "type": "user", "message": { "role": "user", "content": content } })).await?;
    let mut out = Outcome { session: session.map(String::from), ..Default::default() };
    let mut steps = Steps::default();
    let mut started = false;
    let mut limit: Option<Value> = None;
    let mut ended = false;
    loop {
        let line = tokio::select! {
            l = next_line(&mut p.lines, MAX_LINE) => l.map_err(|e| Error::msg(e.to_string()))?,
            _ = rc.cancel.cancelled() => break,
        };
        let Some(line) = line else { break };
        let Ok(ev) = serde_json::from_str::<Value>(line.trim()) else { continue };
        match ev.get("type").and_then(Value::as_str).unwrap_or("") {
            "system" => {
                started = true;
                if let Some(s) = ev.get("session_id").and_then(Value::as_str) {
                    out.session = Some(s.to_string());
                }
            }
            "assistant" => {
                let blocks = ev.pointer("/message/content").and_then(Value::as_array).cloned().unwrap_or_default();
                for b in blocks {
                    match b.get("type").and_then(Value::as_str) {
                        Some("text") => say(host, chat, b.get("text").and_then(Value::as_str).unwrap_or("")),
                        Some("tool_use") => {
                            let id = b.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                            let tool = b.get("name").and_then(Value::as_str).unwrap_or("");
                            let input = b.get("input").cloned().unwrap_or(Value::Null);
                            let (name, summary) = claude_step(root, tool, &input);
                            steps.start(host, chat, &id, name, summary, input);
                        }
                        _ => {}
                    }
                }
            }
            "control_request" => {
                let rid = ev.get("request_id").cloned().unwrap_or(Value::Null);
                let req = ev.get("request").cloned().unwrap_or(Value::Null);
                if req.get("subtype").and_then(Value::as_str) != Some("can_use_tool") {
                    send(&mut p.stdin, &json!({ "type": "control_response", "response": { "subtype": "error", "request_id": rid, "error": "not supported by PhDeskAI" } })).await?;
                    continue;
                }
                let tool = req.get("tool_name").and_then(Value::as_str).unwrap_or("").to_string();
                let input = req.get("input").cloned().unwrap_or(Value::Null);
                let use_id = req.get("tool_use_id").and_then(Value::as_str).map(String::from);
                let verdict = claude_permission(host, rc, root, level, &tool, &input).await;
                if rc.cancel.is_cancelled() {
                    break;
                }
                let response = match &verdict {
                    // An approved edit goes to the real file PhDeskAI checked (links already followed), not the name asked.
                    Ok(real) => {
                        let mut inp = input.clone();
                        if let (Some(r), Some(o)) = (real, inp.as_object_mut()) {
                            o.insert("file_path".into(), json!(r.to_string_lossy()));
                        }
                        json!({ "behavior": "allow", "updatedInput": inp })
                    }
                    Err(r) => json!({ "behavior": "deny", "message": if r.is_empty() { "The user declined this.".to_string() } else { format!("The user declined this: {r}") } }),
                };
                if let (Err(r), Some(id)) = (&verdict, &use_id) {
                    steps.denied.insert(id.clone(), r.clone());
                }
                if let (Ok(_), Some(id), true) = (&verdict, &use_id, tool == "Edit" || tool == "Write") {
                    // The step shows the change that was approved.
                    if let Some((rel, abs)) = in_project(root, input.get("file_path").and_then(Value::as_str).unwrap_or(""), true) {
                        let old = std::fs::read_to_string(&abs).unwrap_or_default();
                        if let Some(new) = claude_new_text(&tool, &old, &input) {
                            steps.diff(id, crate::tools::unified_diff(&rel, &old, &new));
                        }
                    }
                }
                send(&mut p.stdin, &json!({ "type": "control_response", "response": { "subtype": "success", "request_id": rid, "response": response } })).await?;
            }
            "user" => {
                let blocks = ev.pointer("/message/content").and_then(Value::as_array).cloned().unwrap_or_default();
                for b in blocks.iter().filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result")) {
                    let id = b.get("tool_use_id").and_then(Value::as_str).unwrap_or("");
                    let err = b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                    steps.finish(host, chat, id, !err, &tool_result_text(b.get("content").unwrap_or(&Value::Null)));
                }
            }
            "rate_limit_event" => limit = ev.get("rate_limit_info").cloned(),
            "result" => {
                if let Some(s) = ev.get("session_id").and_then(Value::as_str) {
                    out.session = Some(s.to_string());
                }
                out.usage = Some(json!({
                    "usage": ev.get("usage"),
                    "cost_usd": ev.get("total_cost_usd"),
                    "turns": ev.get("num_turns"),
                    "limit": limit,
                }));
                if ev.get("is_error").and_then(Value::as_bool).unwrap_or(false) {
                    let r = ev.get("result").and_then(Value::as_str).unwrap_or("").trim().to_string();
                    let msg = if r.is_empty() { ev.get("subtype").and_then(Value::as_str).unwrap_or("error").to_string() } else { r };
                    host.emit(Event::Error { text: format!("Claude Code: {msg}") });
                }
                ended = true;
                break;
            }
            _ => {}
        }
    }
    let stopped = rc.cancel.is_cancelled();
    steps.close_all(host, chat, if stopped { "Stopped by the user." } else { "Ended without a result." });
    // Lets Claude finish writing its session file, then the guard ends anything left.
    drop(p.stdin);
    let _ = tokio::time::timeout(Duration::from_secs(if ended { 5 } else { 1 }), p.child.wait()).await;
    if stopped {
        host.emit(Event::Notice { text: "Stopped.".into() });
        return Ok(out);
    }
    if !ended {
        let err = p.err.lock().unwrap().clone();
        if session.is_some() && !started && err.contains("No conversation found") {
            out.resume_failed = true;
            out.session = None;
            return Ok(out);
        }
        let tail = first_line(err.trim().lines().last().unwrap_or(""), 300);
        let hint = if err.contains("Not logged in") || err.contains("/login") { " Sign in again in Settings › Other AIs." } else { "" };
        return Err(Error::msg(format!("Claude Code ended without an answer{}.{hint}", if tail.is_empty() { String::new() } else { format!(": {tail}") })));
    }
    Ok(out)
}

// ───────────────────────────── Codex ─────────────────────────────

/// "/bin/zsh -lc 'ls -la'" → "ls -la" (what the user reads on the card; the risk check sees both).
/// The context size at which a Codex thread is compacted: `COMPACT_AT`, or 70% of a smaller model window.
fn codex_compact_at(window: u64) -> u64 {
    if window == 0 { COMPACT_AT } else { COMPACT_AT.min(window * 7 / 10) }
}

fn codex_inner_command(c: &str) -> String {
    // Windows: Codex runs commands as `"C:\\…\\powershell.exe" -Command "…"` (or pwsh / cmd /c).
    if let Some((_, inner)) = windows_inner_command(c) {
        return inner;
    }
    for sh in ["/bin/zsh -lc ", "/bin/bash -lc ", "/bin/sh -c ", "bash -lc ", "zsh -lc ", "sh -c "] {
        if let Some(rest) = c.strip_prefix(sh) {
            let r = rest.trim();
            if r.len() >= 2 && ((r.starts_with('\'') && r.ends_with('\'')) || (r.starts_with('"') && r.ends_with('"'))) {
                return r[1..r.len() - 1].replace("'\\''", "'");
            }
            return r.to_string();
        }
    }
    c.to_string()
}

/// The command inside a Windows shell call: `[path\\]powershell[.exe] [-NoProfile|-NoLogo|-NonInteractive]… -Command <x>`,
/// same for pwsh, and `cmd[.exe] /c <x>`. None = not one of those. The bool: it is cmd.exe (other quoting rules).
fn windows_inner_command(c: &str) -> Option<(bool, String)> {
    let t = c.trim_start();
    // The program: quoted or not.
    let (prog, rest) = if let Some(q) = t.strip_prefix('"') {
        let end = q.find('"')?;
        (&q[..end], &q[end + 1..])
    } else {
        let end = t.find(char::is_whitespace).unwrap_or(t.len());
        (&t[..end], &t[end..])
    };
    let name = prog.rsplit(['\\', '/']).next().unwrap_or(prog).to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    let mut rest = rest.trim_start();
    let is_cmd = name == "cmd";
    let body = match name {
        "powershell" | "pwsh" => loop {
            let (w, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            let lw = w.to_ascii_lowercase();
            if lw == "-command" || lw == "-c" {
                break after.trim_start();
            }
            if matches!(lw.as_str(), "-noprofile" | "-nologo" | "-noninteractive") {
                rest = after.trim_start();
                continue;
            }
            return None;
        },
        "cmd" => {
            let (w, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            if !w.eq_ignore_ascii_case("/c") {
                return None;
            }
            after.trim_start()
        }
        _ => return None,
    };
    let b = body.trim();
    if b.len() >= 2 && b.starts_with('"') && b.ends_with('"') {
        return Some((is_cmd, b[1..b.len() - 1].replace("\\\"", "\"")));
    }
    Some((is_cmd, b.to_string()))
}

/// Windows: whether a command Codex runs through PowerShell/cmd should ask in Auto. The wrapper itself (a known
/// shell with only harmless options) is not judged, only what it runs; cmd.exe's `%VAR%` and `^` escapes always ask.
fn windows_wrapped_risky(command: &str) -> Option<bool> {
    if !cfg!(windows) {
        return None;
    }
    let (is_cmd, inner) = windows_inner_command(command)?;
    Some(crate::shell::risky(&inner) || (is_cmd && (inner.contains('%') || inner.contains('^'))))
}

fn codex_command_of(v: &Value) -> String {
    match v.get("command") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "),
        _ => String::new(),
    }
}

/// The sandbox Codex runs its commands in (`turn/start` `sandboxPolicy`, codex-cli 0.170.0 schema
/// `WorkspaceWriteSandboxPolicy` / `ReadOnlySandboxPolicy`). Work (Ask first, Accept edits, Auto, Bypass; every
/// command still passes PhDeskAI's approvals): the project plus the chat's scratch folder are writable, and the network
/// is on (local database, .test sites, the internet). Read only / Plan: nothing writable, no network.
fn codex_sandbox_policy(level: Level, scratch: Option<&Path>) -> Value {
    if level == Level::Work {
        let roots: Vec<String> = scratch.map(|s| crate::paths::plain(s).to_string_lossy().to_string()).into_iter().collect();
        json!({ "type": "workspaceWrite", "writableRoots": roots, "networkAccess": true })
    } else {
        json!({ "type": "readOnly", "networkAccess": false })
    }
}

/// Features that run things outside PhDeskAI's approval requests (hooks, plugin/app tools, browser and computer use).
const CODEX_OFF: [&str; 6] = ["hooks", "plugins", "apps", "browser_use", "computer_use", "browser_use_external"];

/// Codex options that leave it only the tools PhDeskAI approves: the features above off, and every MCP server its
/// config gives this project switched off by name (`-c mcp_servers={}` does not clear them: Codex merges tables).
/// Fails closed: if the list can't be read or a name can't be written as a config key, Codex is not started.
async fn codex_lockdown(ag: &AgentInfo, root: &ProjectRoot) -> Result<Vec<String>> {
    let mut args = vec![];
    for f in CODEX_OFF {
        args.extend(["--disable".to_string(), f.to_string()]);
    }
    let mut c = agents::command(ag, root.path());
    c.args(&args).args(["mcp", "list", "--json"]).stdin(std::process::Stdio::null());
    let out = tokio::time::timeout(Duration::from_secs(20), tokio::process::Command::from(c).kill_on_drop(true).output())
        .await
        .map_err(|_| Error::msg("Codex took too long to list its MCP servers"))?
        .map_err(|e| Error::msg(format!("could not ask Codex for its MCP servers: {e}")))?;
    let list: Value = serde_json::from_slice(&out.stdout).map_err(|_| Error::msg("PhDeskAI could not read Codex's MCP server list, so it did not start Codex"))?;
    let Some(servers) = list.as_array() else { return Err(Error::msg("PhDeskAI could not read Codex's MCP server list, so it did not start Codex")) };
    for s in servers {
        if s.get("enabled").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        let name = s.get("name").and_then(Value::as_str).unwrap_or("");
        if name.is_empty() || !name.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-') {
            return Err(Error::msg(format!("Codex has an MCP server PhDeskAI cannot switch off ({name:?}); remove it from Codex's config to use Codex here")));
        }
        args.extend(["-c".to_string(), format!("mcp_servers.{name}.enabled=false")]);
    }
    Ok(args)
}

#[allow(clippy::too_many_arguments)]
async fn codex(host: &dyn Host, chat: &mut Chat, rc: &RunCtx, ag: &AgentInfo, root: &Roots, level: Level, prompt: &str, pics: &[Pic], model: Option<&str>, effort: Option<&str>, session: Option<&str>, started: SystemTime) -> Result<Outcome> {
    let mut args = codex_lockdown(ag, root).await?;
    args.insert(0, "app-server".to_string());
    let mut p = spawn(ag, root, &args)?;
    let sandbox = if level == Level::Work { "workspace-write" } else { "read-only" };
    let cwd = root.plain().to_string_lossy().to_string();
    let mut thread_params = json!({ "cwd": cwd, "approvalPolicy": "untrusted", "sandbox": sandbox });
    if let Some(m) = model {
        thread_params["model"] = json!(m);
    }
    let text = if level == Level::Plan {
        format!("Plan only: look around the project and write a step-by-step plan. Do not change any files or run commands that change anything.\n\n{prompt}")
    } else {
        prompt.to_string()
    };
    let mut out = Outcome { session: session.map(String::from), ..Default::default() };
    let mut steps = Steps::default();
    let mut changes: HashMap<String, Value> = HashMap::new();
    let mut commands: HashMap<String, (String, Option<String>)> = HashMap::new();
    let mut thread: Option<String> = None;
    let mut turn: Option<String> = None;
    let mut last_error = String::new();
    let (mut context_now, mut window) = (0u64, 0u64);
    let mut ended = false;
    let (init_id, open_id, turn_id) = (1, 2, 3);
    // PhDeskAI's threads are archived after each answer (his 1/a, 2026-12-11), so they never fill Codex's own app with
    // chats and unread marks; an archived thread is unarchived first, or Codex refuses to resume it.
    let unarchive_id = 12;
    send(&mut p.stdin, &json!({ "jsonrpc": "2.0", "id": init_id, "method": "initialize", "params": { "clientInfo": { "name": "phdeskai", "version": env!("CARGO_PKG_VERSION") } } })).await?;
    loop {
        let line = tokio::select! {
            l = next_line(&mut p.lines, MAX_LINE) => l.map_err(|e| Error::msg(e.to_string()))?,
            _ = rc.cancel.cancelled() => break,
        };
        let Some(line) = line else { break };
        let Ok(m) = serde_json::from_str::<Value>(line.trim()) else { continue };
        let method = m.get("method").and_then(Value::as_str).unwrap_or("").to_string();
        let params = m.get("params").cloned().unwrap_or(Value::Null);
        // Answers to our own requests.
        if method.is_empty() {
            let id = m.get("id").and_then(Value::as_i64).unwrap_or(0);
            // Unarchived (or it was never archived: an error that changes nothing): now resume.
            if id == unarchive_id {
                if let Some(s) = session {
                    let mut q = thread_params.clone();
                    q["threadId"] = json!(s);
                    // Only the thread, not its whole stored history (a long one would be one huge line).
                    q["excludeTurns"] = json!(true);
                    send(&mut p.stdin, &json!({ "jsonrpc": "2.0", "id": open_id, "method": "thread/resume", "params": q })).await?;
                }
                continue;
            }
            if let Some(err) = m.get("error") {
                let msg = err.get("message").and_then(Value::as_str).unwrap_or("error").to_string();
                if id == open_id && session.is_some() && thread.is_none() {
                    out.resume_failed = true;
                    out.session = None;
                    return Ok(out);
                }
                return Err(Error::msg(format!("Codex: {msg}")));
            }
            if id == init_id {
                send(&mut p.stdin, &json!({ "jsonrpc": "2.0", "method": "initialized" })).await?;
                match session {
                    Some(s) => send(&mut p.stdin, &json!({ "jsonrpc": "2.0", "id": unarchive_id, "method": "thread/unarchive", "params": { "threadId": s } })).await?,
                    None => send(&mut p.stdin, &json!({ "jsonrpc": "2.0", "id": open_id, "method": "thread/start", "params": thread_params.clone() })).await?,
                }
            } else if id == open_id {
                let tid = m.pointer("/result/thread/id").and_then(Value::as_str).ok_or_else(|| Error::msg("Codex did not open a thread"))?.to_string();
                out.session = Some(tid.clone());
                thread = Some(tid.clone());
                let mut input: Vec<Value> = pics.iter().map(|p| json!({ "type": "image", "url": format!("data:{};base64,{}", p.mime, p.data) })).collect();
                input.push(json!({ "type": "text", "text": text }));
                // Sent on every turn: Codex keeps a turn's policy for later turns, so a resumed thread must never
                // carry a looser one from an earlier Work-mode message into Read only / Plan.
                let mut tp = json!({ "threadId": tid, "input": input, "sandboxPolicy": codex_sandbox_policy(level, root.scratch.as_ref().map(|s| s.path())) });
                if let Some(e) = effort {
                    tp["effort"] = json!(e);
                }
                if let Some(md) = model {
                    tp["model"] = json!(md);
                }
                send(&mut p.stdin, &json!({ "jsonrpc": "2.0", "id": turn_id, "method": "turn/start", "params": tp })).await?;
            } else if id == turn_id {
                turn = m.pointer("/result/turn/id").and_then(Value::as_str).map(String::from);
            }
            continue;
        }
        // Requests from Codex (they carry an id): approvals; anything else is refused.
        if let Some(rid) = m.get("id").cloned() {
            let result = match method.as_str() {
                "item/commandExecution/requestApproval" => {
                    let item = params.get("itemId").and_then(Value::as_str).unwrap_or("");
                    // The request may leave out the command or folder: take them from the item Codex announced.
                    let known = commands.get(item);
                    let mut full = codex_command_of(&params);
                    if full.trim().is_empty() {
                        full = known.map(|k| k.0.clone()).unwrap_or_default();
                    }
                    let cwd = params.get("cwd").and_then(Value::as_str).map(String::from).or_else(|| known.and_then(|k| k.1.clone()));
                    let inner = codex_inner_command(&full);
                    let summary = format!("$ {}", first_line(&inner, 90));
                    let check = format!("{inner}\n{full}");
                    let d = if full.trim().is_empty() {
                        Decision::Deny("PhDeskAI could not see which command Codex wanted to run.".into())
                    } else if let Some(c) = cwd.as_deref().filter(|c| !c.is_empty() && in_project(root, c, false).is_none()) {
                        Decision::Deny(format!("{c} is outside the project folder; PhDeskAI keeps Codex inside it."))
                    } else {
                        decide_command(host, rc, level, "Codex", &full, &check, &summary).await
                    };
                    if let Decision::Deny(r) = &d {
                        steps.denied.insert(item.to_string(), r.clone());
                    }
                    json!({ "decision": if matches!(d, Decision::Allow) { "accept" } else { "decline" } })
                }
                "item/fileChange/requestApproval" => {
                    let item = params.get("itemId").and_then(Value::as_str).unwrap_or("").to_string();
                    let ch = changes.get(&item).cloned().and_then(|v| v.as_array().cloned()).unwrap_or_default();
                    let mut diff = String::new();
                    let mut special = false;
                    let mut refuse: Option<String> = None;
                    let mut names = vec![];
                    for c in &ch {
                        let path = c.get("path").and_then(Value::as_str).unwrap_or("");
                        let mv = c.pointer("/kind/move_path").and_then(Value::as_str);
                        for p in std::iter::once(path).chain(mv) {
                            match in_project(root, p, true) {
                                Some((rel, abs)) => {
                                    special |= crate::tools::needs_own_approval(&rel, &abs);
                                    names.push(rel);
                                }
                                None => refuse = Some(format!("{p} is outside the project folder; PhDeskAI keeps Codex inside it.")),
                            }
                        }
                        diff.push_str(c.get("diff").and_then(Value::as_str).unwrap_or(""));
                        if !diff.ends_with('\n') {
                            diff.push('\n');
                        }
                    }
                    if ch.is_empty() {
                        refuse = Some("PhDeskAI could not see what Codex wanted to change.".into());
                    }
                    if diff.len() > 300_000 {
                        refuse = Some("This change is too large to show for approval.".into());
                    }
                    let d = match refuse {
                        Some(r) => Decision::Deny(r),
                        None => {
                            names.dedup();
                            decide_edit(host, rc, level, &format!("Codex: Edit {}", names.join(", ")), diff.clone(), special, &names.iter().map(|n| n.to_string()).collect::<Vec<_>>()).await
                        }
                    };
                    if let Decision::Deny(r) = &d {
                        steps.denied.insert(item.clone(), r.clone());
                    } else {
                        steps.diff(&item, diff);
                    }
                    json!({ "decision": if matches!(d, Decision::Allow) { "accept" } else { "decline" } })
                }
                // Old-style approval requests: refused (PhDeskAI answers only the ones it can show).
                "execCommandApproval" | "applyPatchApproval" => json!({ "decision": "denied" }),
                _ => {
                    send(&mut p.stdin, &json!({ "jsonrpc": "2.0", "id": rid, "error": { "code": -32601, "message": "not supported by PhDeskAI" } })).await?;
                    continue;
                }
            };
            if rc.cancel.is_cancelled() {
                break;
            }
            send(&mut p.stdin, &json!({ "jsonrpc": "2.0", "id": rid, "result": result })).await?;
            continue;
        }
        match method.as_str() {
            "item/started" | "item/completed" => {
                let item = params.get("item").cloned().unwrap_or(Value::Null);
                let id = item.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                let done = method == "item/completed";
                match item.get("type").and_then(Value::as_str).unwrap_or("") {
                    "commandExecution" => {
                        let cwd = item.get("cwd").and_then(Value::as_str).map(String::from);
                        commands.insert(id.clone(), (codex_command_of(&item), cwd));
                        let inner = codex_inner_command(&codex_command_of(&item));
                        steps.start(host, chat, &id, "run_command", format!("$ {}", first_line(&inner, 90)), json!({ "command": inner }));
                        if done {
                            let st = item.get("status").and_then(Value::as_str).unwrap_or("");
                            if st == "declined" && !steps.denied.contains_key(&id) {
                                steps.denied.insert(id.clone(), String::new());
                            }
                            let code = item.get("exitCode").and_then(Value::as_i64).unwrap_or(0);
                            let ok = st == "completed" && code == 0;
                            let text = item.get("aggregatedOutput").and_then(Value::as_str).unwrap_or("");
                            // A command that ran and ended with an error code: the chat shows a quiet "exit N"
                            // (it reads this first line), not a failure of PhDeskAI.
                            if st == "completed" && code != 0 {
                                steps.finish(host, chat, &id, false, &format!("Exit code {code}\n{text}"));
                            } else {
                                steps.finish(host, chat, &id, ok, text);
                            }
                        }
                    }
                    "fileChange" => {
                        let ch = item.get("changes").cloned().unwrap_or(Value::Null);
                        let files: Vec<String> = ch.as_array().into_iter().flatten().filter_map(|c| c.get("path").and_then(Value::as_str)).map(|p| rel_of(root, p)).collect();
                        let add = ch.as_array().is_some_and(|a| !a.is_empty() && a.iter().all(|c| c.pointer("/kind/type").and_then(Value::as_str) == Some("add")));
                        changes.insert(id.clone(), ch);
                        steps.start(host, chat, &id, if add { "write_file" } else { "edit_file" }, format!("{} {}", if add { "Write" } else { "Edit" }, files.join(", ")), json!({ "files": files }));
                        if done {
                            let st = item.get("status").and_then(Value::as_str).unwrap_or("");
                            if st == "declined" && !steps.denied.contains_key(&id) {
                                steps.denied.insert(id.clone(), String::new());
                            }
                            steps.finish(host, chat, &id, st == "completed", "");
                        }
                    }
                    "webSearch" if done => {
                        // Search results are outside text: from here on Auto asks for every command.
                        rc.sites.lock().unwrap().outside_text = true;
                        let q = item.get("query").and_then(Value::as_str).unwrap_or("").to_string();
                        steps.start(host, chat, &id, "search", format!("Searched the web: {}", first_line(&q, 80)), json!({ "query": q }));
                        steps.finish(host, chat, &id, true, "");
                    }
                    "agentMessage" if done => say(host, chat, item.get("text").and_then(Value::as_str).unwrap_or("")),
                    // Codex's own image generator: the picture is a file in Codex's folder. It is copied into
                    // the chat, so the user sees it and can save it. Only a file written in this run: the
                    // path comes from Codex, and an older picture in that folder is not this chat's to show.
                    "imageGeneration" if done => {
                        let home = agents::home();
                        match item.get("savedPath").and_then(Value::as_str).map(|p| generated_picture(Path::new(p), &home.join(".codex").join("generated_images"), started)) {
                            Some(Ok(data)) => {
                                let mut a = Message::new(Role::Assistant);
                                a.content = "**Picture** (made by Codex)".to_string();
                                a.images = vec![data];
                                push_and_save(host, chat, a);
                            }
                            Some(Err(e)) => host.emit(Event::Notice { text: format!("Codex made a picture, but PhDeskAI could not show it: {e}") }),
                            None => {}
                        }
                    }
                    _ => {}
                }
            }
            "thread/tokenUsage/updated" => {
                // "last" = the latest model call: summed over this turn.
                let l = |k: &str| params.pointer(&format!("/tokenUsage/last/{k}")).and_then(Value::as_u64).unwrap_or(0);
                let (i, c, o) = (l("inputTokens"), l("cachedInputTokens"), l("outputTokens"));
                context_now = i;
                if let Some(w) = params.pointer("/tokenUsage/modelContextWindow").and_then(Value::as_u64) {
                    window = w;
                }
                let prev = out.usage.take().unwrap_or_else(|| json!({ "input": 0, "cached": 0, "output": 0 }));
                let g = |k: &str| prev.get(k).and_then(Value::as_u64).unwrap_or(0);
                // Codex counts cached tokens inside inputTokens.
                out.usage = Some(json!({ "input": g("input") + i.saturating_sub(c), "cached": g("cached") + c, "output": g("output") + o }));
            }
            "error" => {
                if !params.get("willRetry").and_then(Value::as_bool).unwrap_or(false) {
                    last_error = params.pointer("/error/message").and_then(Value::as_str).unwrap_or("").to_string();
                }
            }
            "turn/completed" => {
                let st = params.pointer("/turn/status").and_then(Value::as_str).unwrap_or("");
                if st == "failed" {
                    let msg = params.pointer("/turn/error/message").and_then(Value::as_str).map(String::from).unwrap_or(last_error.clone());
                    host.emit(Event::Error { text: format!("Codex: {}", if msg.is_empty() { "the turn failed".into() } else { msg }) });
                }
                ended = true;
                break;
            }
            _ => {}
        }
    }
    // Auto-compact: the thread has grown large, so Codex shortens its own memory of it now (one extra call)
    // and every later message is cheaper.
    if ended && rc.agent_compact && !rc.cancel.is_cancelled() && context_now > codex_compact_at(window) {
        if let Some(t) = &thread {
            host.emit(Event::Progress { text: "Codex is shortening its memory of this chat (auto-compact)…".into() });
            if send(&mut p.stdin, &json!({ "jsonrpc": "2.0", "id": 11, "method": "thread/compact/start", "params": { "threadId": t } })).await.is_ok() {
                let end = tokio::time::Instant::now() + Duration::from_secs(180);
                loop {
                    let line = tokio::select! {
                        l = next_line(&mut p.lines, MAX_LINE) => l.ok().flatten(),
                        _ = rc.cancel.cancelled() => None,
                        _ = tokio::time::sleep_until(end) => None,
                    };
                    let Some(line) = line else { break };
                    let Ok(m) = serde_json::from_str::<Value>(&line) else { continue };
                    let method = m.get("method").and_then(Value::as_str).unwrap_or("");
                    if let Some(rid) = m.get("id").filter(|_| !method.is_empty()) {
                        // Nothing may be approved while compacting.
                        let _ = send(&mut p.stdin, &json!({ "jsonrpc": "2.0", "id": rid, "result": { "decision": "decline" } })).await;
                        continue;
                    }
                    let failed = method.is_empty() && m.get("id").and_then(Value::as_i64) == Some(11) && m.get("error").is_some();
                    if failed || method == "thread/compacted" || method == "turn/completed" {
                        break;
                    }
                }
            }
        }
    }
    let stopped = rc.cancel.is_cancelled();
    if stopped {
        if let (Some(t), Some(u)) = (&thread, &turn) {
            let _ = send(&mut p.stdin, &json!({ "jsonrpc": "2.0", "id": 9, "method": "turn/interrupt", "params": { "threadId": t, "turnId": u } })).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }
    steps.close_all(host, chat, if stopped { "Stopped by the user." } else { "Ended without a result." });
    // Out of Codex's own chat list again (PhDeskAI keeps the chat; the next message unarchives it).
    if let Some(t) = &thread {
        if send(&mut p.stdin, &json!({ "jsonrpc": "2.0", "id": 13, "method": "thread/archive", "params": { "threadId": t } })).await.is_ok() {
            let end = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                let line = tokio::select! {
                    l = next_line(&mut p.lines, MAX_LINE) => l.ok().flatten(),
                    _ = tokio::time::sleep_until(end) => None,
                };
                let Some(line) = line else { break };
                let Ok(m) = serde_json::from_str::<Value>(&line) else { continue };
                if m.get("method").is_none() && m.get("id").and_then(Value::as_i64) == Some(13) {
                    break;
                }
            }
        }
    }
    // The app server keeps running after a turn: the guard ends it.
    drop(p.stdin);
    let _ = tokio::time::timeout(Duration::from_millis(500), p.child.wait()).await;
    if stopped {
        host.emit(Event::Notice { text: "Stopped.".into() });
        return Ok(out);
    }
    if !ended {
        let err = p.err.lock().unwrap().clone();
        let tail = first_line(err.trim().lines().last().unwrap_or(&last_error), 300);
        let hint = if err.contains("login") || err.contains("auth") { " Sign in again in Settings › Other AIs." } else { "" };
        return Err(Error::msg(format!("Codex ended without an answer{}.{hint}", if tail.is_empty() { String::new() } else { format!(": {tail}") })));
    }
    Ok(out)
}

// ───────────────────────────── Gemini (Antigravity CLI, `agy acp`) ─────────────────────────────

/// The model id to switch to: the chosen model and level, or only the level on the session's current model.
fn gemini_wanted(model: Option<&str>, effort: Option<&str>, current: &str) -> Option<String> {
    match (model, effort.filter(|e| !e.is_empty())) {
        (Some(m), e) => Some(agents::gemini_model_id(m, e)),
        (None, Some(e)) if !current.is_empty() => {
            let base = current.rsplit_once('-').filter(|(_, l)| ["low", "medium", "high", "xhigh", "max"].contains(l)).map(|(b, _)| b).unwrap_or(current);
            Some(format!("{base}-{e}"))
        }
        _ => None,
    }
}

/// The answer to an ACP permission request: the option of the wanted kind (allow_once / reject_once).
fn acp_choice(params: &Value, allow: bool) -> Value {
    let want = if allow { "allow_once" } else { "reject_once" };
    let opts = params.get("options").and_then(Value::as_array).cloned().unwrap_or_default();
    match opts.iter().find(|o| o.get("kind").and_then(Value::as_str) == Some(want)).and_then(|o| o.get("optionId")).cloned() {
        Some(id) => json!({ "outcome": { "outcome": "selected", "optionId": id } }),
        None => json!({ "outcome": { "outcome": "cancelled" } }),
    }
}

/// One file change Gemini asks for, as PhDeskAI shows it: (project-relative path, real path, text now, new text).
type GeminiChange = (String, PathBuf, String, String);

/// A diff item is either the whole new file (no `oldText`: write_file) or one replacement (`oldText` → `newText`:
/// edit_file, verified 2026-12-10). The card shows the file as it would be after the change, never the snippet alone.
fn gemini_changes(root: &Roots, tc: &Value) -> std::result::Result<Vec<GeminiChange>, String> {
    let mut out: Vec<GeminiChange> = vec![];
    let many = tc.pointer("/rawInput/AllowMultiple").and_then(Value::as_bool).unwrap_or(false);
    for c in tc.get("content").and_then(Value::as_array).into_iter().flatten() {
        if c.get("type").and_then(Value::as_str) != Some("diff") {
            continue;
        }
        let path = c.get("path").and_then(Value::as_str).unwrap_or("");
        let Some((rel, abs)) = in_project(root, path, true) else {
            return Err(format!("{path} is outside the project folder; PhDeskAI keeps Gemini inside it."));
        };
        let i = match out.iter().position(|o| o.1 == abs) {
            Some(i) => i,
            None => {
                // A file that exists but can't be read as text: the card could not show what would be lost.
                let now = match std::fs::read_to_string(&abs) {
                    Ok(t) => t,
                    Err(_) if !abs.exists() => String::new(),
                    Err(_) => return Err(format!("{rel} is not a text file PhDeskAI can show; Gemini may not change it here.")),
                };
                out.push((rel, abs, now.clone(), now));
                out.len() - 1
            }
        };
        let new = c.get("newText").and_then(Value::as_str).unwrap_or("");
        match c.get("oldText").and_then(Value::as_str) {
            None => out[i].3 = new.to_string(),
            Some("") => return Err("PhDeskAI could not see where Gemini wanted to put this change.".into()),
            Some(old) => {
                let n = out[i].3.matches(old).count();
                if n == 0 {
                    return Err(format!("The text Gemini wanted to replace is not in {} (any more).", out[i].0));
                }
                if n > 1 && !many {
                    return Err(format!("The text Gemini wanted to replace appears {n} times in {}: PhDeskAI can't tell which.", out[i].0));
                }
                out[i].3 = out[i].3.replace(old, new);
            }
        }
    }
    // Paths it names elsewhere (locations, its own arguments) must be the ones shown.
    let shown: Vec<&PathBuf> = out.iter().map(|c| &c.1).collect();
    let named = tc.get("locations").and_then(Value::as_array).into_iter().flatten().filter_map(|l| l.get("path").and_then(Value::as_str));
    for p in named.chain(tc.pointer("/rawInput/Path").and_then(Value::as_str)) {
        match in_project(root, p, true) {
            Some((_, a)) if shown.contains(&&a) => {}
            _ => return Err(format!("Gemini named {p}, which is not the change it showed; PhDeskAI refused it.")),
        }
    }
    if out.is_empty() {
        return Err("PhDeskAI could not see what Gemini wanted to change.".into());
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
async fn gemini(host: &dyn Host, chat: &mut Chat, rc: &RunCtx, ag: &AgentInfo, root: &Roots, level: Level, prompt: &str, pics: &[Pic], model: Option<&str>, effort: Option<&str>, session: Option<&str>) -> Result<Outcome> {
    let mut p = spawn(ag, root, &["acp".to_string(), "--disable-telemetry".to_string()])?;
    let cwd = root.plain().to_string_lossy().to_string();
    let text = if level == Level::Plan {
        format!("Plan only: look around the project and write a step-by-step plan. Do not change any files or run commands.\n\n{prompt}")
    } else {
        prompt.to_string()
    };
    let mut out = Outcome { session: session.map(String::from), ..Default::default() };
    let mut steps = Steps::default();
    let mut said = String::new();
    let (mut spoke, mut declined) = (false, false);
    let mut sid: Option<String> = None;
    let mut ended = false;
    let (init_id, open_id, model_id, prompt_id) = (1, 2, 3, 4);
    let mut blocks: Vec<Value> = pics.iter().map(|p| json!({ "type": "image", "mimeType": p.mime, "data": p.data })).collect();
    blocks.push(json!({ "type": "text", "text": text }));
    let prompt_msg = |s: &str| json!({ "jsonrpc": "2.0", "id": prompt_id, "method": "session/prompt", "params": { "sessionId": s, "prompt": blocks } });
    send(&mut p.stdin, &json!({ "jsonrpc": "2.0", "id": init_id, "method": "initialize", "params": { "protocolVersion": 1, "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false } } })).await?;
    loop {
        let line = tokio::select! {
            l = next_line(&mut p.lines, MAX_LINE) => l.map_err(|e| Error::msg(e.to_string()))?,
            _ = rc.cancel.cancelled() => break,
        };
        let Some(line) = line else { break };
        let Ok(m) = serde_json::from_str::<Value>(line.trim()) else { continue };
        let method = m.get("method").and_then(Value::as_str).unwrap_or("").to_string();
        let params = m.get("params").cloned().unwrap_or(Value::Null);
        // Answers to our own requests.
        if method.is_empty() {
            let id = m.get("id").and_then(Value::as_i64).unwrap_or(0);
            if let Some(err) = m.get("error") {
                let msg = err.get("message").and_then(Value::as_str).unwrap_or("error").to_string();
                if id == open_id && session.is_some() {
                    out.resume_failed = true;
                    out.session = None;
                    return Ok(out);
                }
                if id == model_id {
                    host.emit(Event::Notice { text: format!("Gemini could not switch model ({msg}): answering with its current one.") });
                    if !send_or_stop(&mut p.stdin, &prompt_msg(sid.as_deref().unwrap_or("")), rc).await? {
                        break;
                    }
                    continue;
                }
                return Err(Error::msg(format!("Gemini: {msg}")));
            }
            if id == init_id {
                let (meth, params) = match session {
                    Some(s) => ("session/resume", json!({ "sessionId": s, "cwd": cwd, "mcpServers": [] })),
                    None => ("session/new", json!({ "cwd": cwd, "mcpServers": [] })),
                };
                send(&mut p.stdin, &json!({ "jsonrpc": "2.0", "id": open_id, "method": meth, "params": params })).await?;
            } else if id == open_id {
                let s = m.pointer("/result/sessionId").and_then(Value::as_str).map(String::from).or_else(|| session.map(String::from)).ok_or_else(|| Error::msg("Gemini did not open a session"))?;
                out.session = Some(s.clone());
                sid = Some(s.clone());
                let current = m.pointer("/result/models/currentModelId").and_then(Value::as_str).unwrap_or("");
                match gemini_wanted(model, effort, current).filter(|w| w != current) {
                    Some(w) => send(&mut p.stdin, &json!({ "jsonrpc": "2.0", "id": model_id, "method": "session/set_model", "params": { "sessionId": s, "modelId": w } })).await?,
                    None => {
                        if !send_or_stop(&mut p.stdin, &prompt_msg(&s), rc).await? {
                            break;
                        }
                    }
                }
            } else if id == model_id {
                if !send_or_stop(&mut p.stdin, &prompt_msg(sid.as_deref().unwrap_or("")), rc).await? {
                    break;
                }
            } else if id == prompt_id {
                let u = m.pointer("/result/usage").cloned().unwrap_or(Value::Null);
                let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
                out.usage = Some(json!({ "input": n("inputTokens"), "cached": n("cachedReadTokens"), "output": n("outputTokens") + n("thoughtTokens") }));
                if m.pointer("/result/stopReason").and_then(Value::as_str) == Some("refusal") {
                    host.emit(Event::Error { text: "Gemini refused to answer this.".into() });
                }
                ended = true;
                break;
            }
            continue;
        }
        // Requests from Gemini (they carry an id): permission asks; anything else is refused.
        if let Some(rid) = m.get("id").cloned() {
            if method != "session/request_permission" {
                send(&mut p.stdin, &json!({ "jsonrpc": "2.0", "id": rid, "error": { "code": -32601, "message": "not supported by PhDeskAI" } })).await?;
                continue;
            }
            let tc = params.get("toolCall").cloned().unwrap_or(Value::Null);
            let tid = tc.get("toolCallId").and_then(Value::as_str).unwrap_or("").to_string();
            let d = match tc.get("kind").and_then(Value::as_str).unwrap_or("") {
                "execute" => {
                    let cmd = tc.pointer("/rawInput/CommandLine").and_then(Value::as_str).unwrap_or("").to_string();
                    let dir = tc.pointer("/rawInput/Cwd").and_then(Value::as_str).unwrap_or("");
                    if level != Level::Work {
                        // Gemini has no read-only sandbox: in Read only / Plan it runs no commands at all.
                        Decision::Deny("This chat is read-only: no commands.".into())
                    } else if cmd.trim().is_empty() {
                        Decision::Deny("PhDeskAI could not see which command Gemini wanted to run.".into())
                    } else if !dir.is_empty() && in_project(root, dir, false).is_none() {
                        Decision::Deny(format!("{dir} is outside the project folder; PhDeskAI keeps Gemini inside it."))
                    } else {
                        let d = tc.pointer("/rawInput/toolSummary").and_then(Value::as_str).unwrap_or("");
                        let summary = if d.is_empty() { format!("$ {}", first_line(&cmd, 90)) } else { d.to_string() };
                        decide_command(host, rc, level, "Gemini", &cmd, &cmd, &summary).await
                    }
                }
                "edit" => match gemini_changes(root, &tc) {
                    Err(r) => Decision::Deny(r),
                    Ok(ch) => {
                        let diff: String = ch.iter().map(|(rel, _, now, new)| crate::tools::unified_diff(rel, now, new)).collect();
                        let special = ch.iter().any(|(rel, abs, _, _)| crate::tools::needs_own_approval(rel, abs));
                        let names: Vec<&str> = ch.iter().map(|c| c.0.as_str()).collect();
                        if diff.len() > 300_000 {
                            Decision::Deny("This change is too large to show for approval.".into())
                        } else {
                            match decide_edit(host, rc, level, &format!("Gemini: Edit {}", names.join(", ")), diff.clone(), special, &names.iter().map(|n| n.to_string()).collect::<Vec<_>>()).await {
                                // The approval is for what was shown: refuse if a file changed while the card was open,
                                // or a path Gemini named now leads elsewhere (a link repointed): checked again from its request.
                                Decision::Allow if gemini_changes(root, &tc).ok().map(|again| again.iter().map(|c| (&c.1, &c.2)).eq(ch.iter().map(|c| (&c.1, &c.2)))) != Some(true) => {
                                    Decision::Deny("The file changed while waiting for approval; read it again and redo the change.".into())
                                }
                                Decision::Allow => {
                                    steps.diff(&tid, diff);
                                    Decision::Allow
                                }
                                d => d,
                            }
                        }
                    }
                },
                other => Decision::Deny(format!("PhDeskAI does not allow Gemini's \"{other}\" actions.")),
            };
            if rc.cancel.is_cancelled() {
                break;
            }
            let allow = matches!(d, Decision::Allow);
            if let Decision::Deny(r) = &d {
                declined = true;
                steps.denied.insert(tid.clone(), r.clone());
            }
            send(&mut p.stdin, &json!({ "jsonrpc": "2.0", "id": rid, "result": acp_choice(&params, allow) })).await?;
            continue;
        }
        if method != "session/update" {
            continue;
        }
        let u = params.get("update").cloned().unwrap_or(Value::Null);
        match u.get("sessionUpdate").and_then(Value::as_str).unwrap_or("") {
            // How full the session's context is now.
            "usage_update" => {
                if u.get("used").and_then(Value::as_u64).is_some_and(|used| used > COMPACT_AT) {
                    out.fresh_next = rc.agent_compact;
                }
            }
            "agent_message_chunk" => {
                if let Some(t) = u.pointer("/content/text").and_then(Value::as_str) {
                    said.push_str(t);
                }
            }
            "tool_call" | "tool_call_update" => {
                let id = u.get("toolCallId").and_then(Value::as_str).unwrap_or("").to_string();
                let title = u.get("title").and_then(Value::as_str).unwrap_or("").to_string();
                let (name, summary) = match u.get("kind").and_then(Value::as_str).unwrap_or("") {
                    "execute" => ("run_command", format!("$ {}", first_line(u.pointer("/rawInput/CommandLine").and_then(Value::as_str).unwrap_or(&title), 90))),
                    "edit" => ("edit_file", first_line(&title, 90)),
                    "read" => ("read_file", first_line(&title, 90)),
                    "search" => ("search", first_line(&title, 90)),
                    _ => ("list_files", first_line(&title, 90)),
                };
                if !said.trim().is_empty() {
                    spoke = true;
                    say(host, chat, &std::mem::take(&mut said));
                }
                said.clear();
                steps.start(host, chat, &id, name, summary, u.get("rawInput").cloned().unwrap_or(Value::Null));
                match u.get("status").and_then(Value::as_str).unwrap_or("") {
                    st @ ("completed" | "failed") => {
                        let output: String = u
                            .get("content")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(|c| c.pointer("/content/text").and_then(Value::as_str))
                            .collect::<Vec<_>>()
                            .join("\n");
                        steps.finish(host, chat, &id, st == "completed", &output);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    let spoke = spoke || !said.trim().is_empty();
    say(host, chat, &said);
    if ended && !spoke && declined {
        host.emit(Event::Notice { text: "Gemini stopped after a declined step without saying more. Tell it what to do instead, or change the permission level.".into() });
    }
    let stopped = rc.cancel.is_cancelled();
    if stopped {
        if let Some(s) = &sid {
            let _ = send(&mut p.stdin, &json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": { "sessionId": s } })).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }
    steps.close_all(host, chat, if stopped { "Stopped by the user." } else { "Ended without a result." });
    drop(p.stdin);
    let _ = tokio::time::timeout(Duration::from_millis(500), p.child.wait()).await;
    if stopped {
        host.emit(Event::Notice { text: "Stopped.".into() });
        return Ok(out);
    }
    if !ended {
        let err = p.err.lock().unwrap().clone();
        let tail = first_line(err.trim().lines().last().unwrap_or(""), 300);
        let hint = if err.contains("login") || err.contains("auth") { " Sign in again in Settings › Other AIs." } else { "" };
        return Err(Error::msg(format!("Gemini ended without an answer{}.{hint}", if tail.is_empty() { String::new() } else { format!(": {tail}") })));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_asks_for_every_tool_and_keeps_project_settings_out() {
        let a = claude_args(Level::ReadOnly, None, None, None, false, None, false);
        let i = a.iter().position(|x| x == "--tools").unwrap();
        assert_eq!(a[i + 1], "Read,Grep,Glob");
        let s = &a[a.iter().position(|x| x == "--settings").unwrap() + 1];
        let v: Value = serde_json::from_str(s).unwrap();
        assert_eq!(v["disableAllHooks"], true);
        assert_eq!(v["permissions"]["ask"], json!(["Read", "Grep", "Glob"]));
        assert!(a.windows(2).any(|w| w[0] == "--setting-sources" && w[1] == "user"));
        assert!(a.contains(&"--strict-mcp-config".to_string()) && a.contains(&"--disable-slash-commands".to_string()));
        let w = claude_args(Level::Work, Some("opus"), Some("high"), Some("abc"), true, Some(Path::new("/data/scratch/c1")), true);
        assert!(w.windows(2).any(|x| x[0] == "--tools" && x[1] == "Read,Grep,Glob,Edit,Write,Bash"));
        assert!(w.windows(2).any(|x| x[0] == "--resume" && x[1] == "abc"));
        assert!(w.windows(2).any(|x| x[0] == "--autocompact" && x[1] == "120000"));
        assert!(!a.iter().any(|x| x == "--autocompact"));
        assert!(w.iter().any(|x| x.contains("\"fastMode\":true")) && !a.iter().any(|x| x.contains("fastMode")));
        assert!(w.contains(&"--add-dir=/data/scratch/c1".to_string()));
        assert!(!a.iter().any(|x| x.starts_with("--add-dir")));
        assert!(w.windows(2).any(|x| x[0] == "--model" && x[1] == "opus"));
        assert!(claude_args(Level::Plan, None, None, None, false, None, false).windows(2).any(|x| x[0] == "--permission-mode" && x[1] == "plan"));
    }

    #[test]
    fn edits_apply_like_claude_would() {
        let e = json!({ "old_string": "a", "new_string": "b" });
        assert_eq!(claude_new_text("Edit", "a a", &e).unwrap(), "b a");
        assert_eq!(claude_new_text("Edit", "a a", &json!({ "old_string": "a", "new_string": "b", "replace_all": true })).unwrap(), "b b");
        assert!(claude_new_text("Edit", "xyz", &e).is_none());
        assert_eq!(claude_new_text("Write", "", &json!({ "content": "hi" })).unwrap(), "hi");
    }

    #[test]
    fn paths_stay_in_the_project() {
        let d = std::env::temp_dir().join(format!("phdeskai-ca-{}", crate::new_id()));
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("src/a.js"), "x").unwrap();
        let root = Roots { project: ProjectRoot::new(d.to_str().unwrap()).unwrap(), scratch: None };
        let inside = root.path().join("src/a.js");
        assert_eq!(in_project(&root, inside.to_str().unwrap(), false).unwrap().0, "src/a.js");
        assert!(in_project(&root, "src/new.js", true).is_some());
        assert!(in_project(&root, "/etc/passwd", false).is_none());
        assert!(in_project(&root, &format!("{}/../x", root.path().display()), true).is_none());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", root.path().join("out")).unwrap();
            assert!(in_project(&root, "out/passwd", false).is_none());
            assert!(in_project(&root, "out/x", true).is_none());
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A project and a scratch folder side by side, the scratch one holding links that point out.
    fn with_scratch() -> (tempfile::TempDir, Roots) {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("proj/src")).unwrap();
        std::fs::create_dir_all(d.path().join("data/scratch/c1/shots")).unwrap();
        std::fs::write(d.path().join("data/scratch/c1/notes.md"), "n").unwrap();
        std::fs::write(d.path().join("data/secret.json"), "s").unwrap();
        let project = ProjectRoot::new(d.path().join("proj").to_str().unwrap()).unwrap();
        let scratch = ProjectRoot::new(d.path().join("data/scratch/c1").to_str().unwrap()).unwrap();
        (d, Roots { project, scratch: Some(scratch) })
    }

    #[test]
    fn scratch_folder_is_reachable_but_confined() {
        let (_d, roots) = with_scratch();
        let s = roots.scratch.as_ref().unwrap().path().to_path_buf();
        let at = |p: &str| s.join(p).to_string_lossy().to_string();
        // Inside the scratch folder: read, write a new file, list the folder itself.
        assert_eq!(in_project(&roots, &at("notes.md"), false).unwrap(), ("(scratch)/notes.md".to_string(), s.join("notes.md")));
        assert_eq!(in_project(&roots, &at("shots/a.png"), true).unwrap().0, "(scratch)/shots/a.png");
        assert_eq!(in_project(&roots, &s.to_string_lossy(), false).unwrap().0, "(scratch)");
        assert!(in_project(&roots, &s.to_string_lossy(), true).is_none(), "the folder itself is not a file to write");
        // A relative name always means the project, never the scratch folder.
        assert_eq!(in_project(&roots, "notes.md", true).unwrap().0, "notes.md");
        assert!(in_project(&roots, "notes.md", false).is_none());
        // `..` out of the scratch folder (to PhDeskAI's data next to it), lexically or via the project.
        assert!(in_project(&roots, &at("../../secret.json"), false).is_none());
        assert!(in_project(&roots, &at("../c2/x"), true).is_none());
        assert!(in_project(&roots, &at("shots/../../../secret.json"), false).is_none());
        assert!(in_project(&roots, "../data/scratch/c1/notes.md", false).is_none());
        // Another chat's scratch folder is outside.
        let other = s.parent().unwrap().join("c2");
        std::fs::create_dir_all(&other).unwrap();
        assert!(in_project(&roots, &other.join("x").to_string_lossy(), true).is_none());
        // Gemini's edits: a new file in scratch is shown under its scratch name; outside is refused.
        let g = gemini_changes(&roots, &json!({ "content": [{ "type": "diff", "path": at("g.txt"), "newText": "hi" }] })).unwrap();
        assert_eq!((g[0].0.as_str(), g[0].3.as_str()), ("(scratch)/g.txt", "hi"));
        assert!(gemini_changes(&roots, &json!({ "content": [{ "type": "diff", "path": at("../c2/g.txt"), "newText": "hi" }] })).is_err());
        // Without a scratch folder nothing there is reachable.
        let bare = Roots { project: roots.project.clone(), scratch: None };
        assert!(in_project(&bare, &at("notes.md"), false).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn scratch_links_pointing_out_are_refused() {
        let (_d, roots) = with_scratch();
        let s = roots.scratch.as_ref().unwrap().path().to_path_buf();
        let data = s.parent().unwrap().parent().unwrap().to_path_buf();
        std::os::unix::fs::symlink(data.join("secret.json"), s.join("leak.json")).unwrap();
        std::os::unix::fs::symlink(&data, s.join("updir")).unwrap();
        std::os::unix::fs::symlink(s.join("gone"), s.join("dangling")).unwrap();
        std::os::unix::fs::symlink(roots.project.path().join("src"), s.join("tosrc")).unwrap();
        let at = |p: &str| s.join(p).to_string_lossy().to_string();
        assert!(in_project(&roots, &at("leak.json"), false).is_none());
        assert!(in_project(&roots, &at("leak.json"), true).is_none());
        assert!(in_project(&roots, &at("updir/secret.json"), false).is_none());
        assert!(in_project(&roots, &at("updir/new.txt"), true).is_none());
        assert!(in_project(&roots, &at("dangling"), true).is_none());
        // Even a link into the project is refused through the scratch name (the AI names the project path itself).
        std::fs::write(roots.project.path().join("src/a.js"), "x").unwrap();
        assert!(in_project(&roots, &at("tosrc/a.js"), false).is_none());
        assert!(in_project(&roots, &roots.project.path().join("src/a.js").to_string_lossy(), false).is_some());
    }

    #[test]
    fn codex_network_only_where_commands_may_change_things() {
        let s = Path::new("/data/scratch/c1");
        let w = codex_sandbox_policy(Level::Work, Some(s));
        assert_eq!(w, json!({ "type": "workspaceWrite", "writableRoots": ["/data/scratch/c1"], "networkAccess": true }));
        assert_eq!(codex_sandbox_policy(Level::Work, None)["writableRoots"], json!([]));
        for l in [Level::ReadOnly, Level::Plan] {
            assert_eq!(codex_sandbox_policy(l, Some(s)), json!({ "type": "readOnly", "networkAccess": false }));
        }
        // Every permission level that is not Read only / Plan is Work mode (Ask first, Accept edits, Auto, Bypass).
        assert_eq!(Level::of(&Mode::Work), Level::Work);
        assert_eq!(Level::of(&Mode::Chat), Level::ReadOnly);
        assert_eq!(Level::of(&Mode::Plan), Level::Plan);
    }

    #[test]
    fn picture_paths_are_found_in_links_backticks_and_bare() {
        let t = "See [the banner](/Users/x/.codex/generated_images/a/b.png). Also `/tmp/p q.JPG` and /var/out.webp, not /etc/passwd or http://site/x.png or rel/y.png";
        assert_eq!(picture_paths(t), vec!["/Users/x/.codex/generated_images/a/b.png", "/tmp/p q.JPG", "/var/out.webp"]);
        assert!(picture_paths("no pictures here").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn generated_pictures_come_only_from_the_ai_folder() {
        let d = std::env::temp_dir().join(format!("phdeskai-genpic-{}", std::process::id()));
        let (inside, outside) = (d.join("gen").join("t1"), d.join("other"));
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let png = b"\x89PNG\r\n\x1a\nrest";
        std::fs::write(inside.join("a.png"), png).unwrap();
        std::fs::write(inside.join("b.png"), b"not a picture").unwrap();
        std::fs::write(outside.join("c.png"), png).unwrap();
        std::os::unix::fs::symlink(outside.join("c.png"), inside.join("link.png")).unwrap();
        let folder = d.join("gen");
        let since = SystemTime::now() - Duration::from_secs(60);
        assert!(generated_picture(&inside.join("a.png"), &folder, since).unwrap().starts_with("data:image/png;base64,"));
        assert!(generated_picture(&inside.join("b.png"), &folder, since).is_err());
        assert!(generated_picture(&outside.join("c.png"), &folder, since).is_err());
        assert!(generated_picture(&inside.join("link.png"), &folder, since).is_err());
        assert!(generated_picture(&inside.join("../../other/c.png"), &folder, since).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Sets a file's modification time (as an old picture, or one with a wrong clock, would have).
    #[cfg(unix)]
    fn set_mtime(p: &Path, t: SystemTime) {
        std::fs::File::options().write(true).open(p).unwrap().set_modified(t).unwrap();
    }

    #[test]
    fn made_since_is_the_run_window_in_whole_seconds() {
        let at = |s: u64, ms: u64| std::time::UNIX_EPOCH + Duration::from_secs(s) + Duration::from_millis(ms);
        let (since, now) = (at(1000, 700), at(1030, 0));
        assert!(made_since(at(1001, 0), since, now));
        assert!(made_since(at(1030, 0), since, now));
        // A disk that keeps whole seconds only: written at 1000.9, stored as 1000.0.
        assert!(made_since(at(1000, 0), since, now));
        assert!(!made_since(at(999, 999), since, now));
        assert!(!made_since(at(1, 0), since, now));
        // A time in the future is not "made in this run" either.
        assert!(made_since(at(1032, 0), since, now));
        assert!(!made_since(at(1033, 0), since, now));
        assert!(!made_since(at(900_000, 0), since, now));
    }

    #[cfg(unix)]
    #[test]
    fn only_pictures_made_in_this_run_are_copied_into_the_chat() {
        let d = tempfile::tempdir().unwrap();
        let folder = d.path().join("proj");
        std::fs::create_dir_all(folder.join("private")).unwrap();
        let png = |tag: &str| [b"\x89PNG\r\n\x1a\n".as_slice(), tag.as_bytes()].concat();
        let (old, future, new) = (folder.join("private").join("id-scan.png"), folder.join("future.png"), folder.join("banner.png"));
        let since = SystemTime::now();
        // There before the run started (an hour ago), and one with a date far ahead.
        std::fs::write(&old, png("old")).unwrap();
        set_mtime(&old, since - Duration::from_secs(3600));
        std::fs::write(&future, png("future")).unwrap();
        set_mtime(&future, since + Duration::from_secs(86_400));
        // Made during the run.
        std::fs::write(&new, png("new")).unwrap();
        // A link made during the run to the old picture, and one to the new picture: never followed.
        std::os::unix::fs::symlink(&old, folder.join("link-old.png")).unwrap();
        std::os::unix::fs::symlink(&new, folder.join("link-new.png")).unwrap();

        assert!(generated_picture(&old, &folder, since).is_err());
        assert!(generated_picture(&future, &folder, since).is_err());
        assert!(generated_picture(&folder.join("link-old.png"), &folder, since).is_err());
        assert!(generated_picture(&folder.join("link-new.png"), &folder, since).is_err());
        let made = generated_picture(&new, &folder, since).unwrap();
        assert!(made.starts_with("data:image/png;base64,"));
        // The same old file is accepted only by a run that started before it was written.
        assert!(generated_picture(&old, &folder, since - Duration::from_secs(7200)).is_ok());

        // An answer steered into naming the old picture next to the new one: only the new one is embedded.
        let mut u = Message::new(Role::User);
        u.content = "make a banner".into();
        let mut a = Message::new(Role::Assistant);
        a.content = format!("Done: `{}`. See also `{}`, `{}` and `{}`.", new.display(), old.display(), future.display(), folder.join("link-old.png").display());
        let mut msgs = vec![u, a];
        assert!(attach_named_pictures(&mut msgs, 0, std::slice::from_ref(&folder), since));
        assert_eq!(msgs[1].images, vec![made]);
        // Naming only pictures that were already there changes nothing.
        let mut b = Message::new(Role::Assistant);
        b.content = format!("Your scan is at {}", old.display());
        let mut msgs = vec![Message::new(Role::User), b];
        assert!(!attach_named_pictures(&mut msgs, 0, std::slice::from_ref(&folder), since));
        assert!(msgs[1].images.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_named_like_a_picture_is_refused_without_waiting() {
        let d = tempfile::tempdir().unwrap();
        let fifo = d.path().join("p.png");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(generated_picture(&fifo, d.path(), SystemTime::now() - Duration::from_secs(60)).is_err());
    }

    #[test]
    fn scratch_is_named_in_step_titles() {
        let (_d, roots) = with_scratch();
        let s = roots.scratch.as_ref().unwrap().path().join("shot.png");
        assert_eq!(rel_of(&roots, &s.to_string_lossy()), "(scratch)/shot.png");
        assert_eq!(rel_of(&roots, &roots.project.path().join("a.txt").to_string_lossy()), "a.txt");
        assert!(scratch_line(Path::new("/x/s")).contains("go in /x/s, not /tmp"));
    }

    #[test]
    fn codex_shell_wrapper_is_unwrapped() {
        assert_eq!(codex_inner_command("/bin/zsh -lc ls"), "ls");
        assert_eq!(codex_inner_command("\"C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe\" -Command \"Get-ChildItem\""), "Get-ChildItem");
        assert_eq!(codex_inner_command("pwsh.exe -NoProfile -Command npm test"), "npm test");
        assert_eq!(codex_inner_command("cmd.exe /c dir"), "dir");
        assert_eq!(codex_inner_command("powershell.exe -File x.ps1"), "powershell.exe -File x.ps1");
        assert_eq!(codex_inner_command("/bin/zsh -lc 'touch c.txt'"), "touch c.txt");
        assert_eq!(codex_inner_command("/bin/zsh -lc \"printf 'done' > b.txt\""), "printf 'done' > b.txt");
        assert_eq!(codex_inner_command("git status"), "git status");
    }

    #[test]
    fn history_keeps_the_newest_and_skips_tools() {
        let mut u = Message::new(Role::User);
        u.content = "first".into();
        let mut t = Message::new(Role::Tool);
        t.content = "tool output".into();
        let mut a = Message::new(Role::Assistant);
        a.content = "x".repeat(MAX_HISTORY + 50);
        let h = history(&[u, t, a], "H:");
        assert!(h.starts_with("H:") && !h.contains("tool output") && !h.contains("User: first") && h.contains('…'));
        assert!(history(&[], "H:").is_empty());
    }

    #[test]
    fn gemini_cards_show_the_whole_result() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("f.txt"), "line one\nline two\nline two b\n").unwrap();
        let root = Roots { project: ProjectRoot::new(d.path().to_str().unwrap()).unwrap(), scratch: None };
        let p = root.path().join("f.txt").to_string_lossy().to_string();
        let tc = |old: Value, new: &str| json!({ "rawInput": { "Path": p }, "content": [{ "type": "diff", "path": p, "oldText": old, "newText": new }] });
        // edit_file: a snippet replacement, shown as the whole file after it.
        let ch = gemini_changes(&root, &tc(json!("line one"), "line 1")).unwrap();
        assert_eq!(ch[0].3, "line 1\nline two\nline two b\n");
        // Ambiguous or missing text, and an empty anchor, are refused.
        assert!(gemini_changes(&root, &tc(json!("line two"), "x")).is_err());
        assert!(gemini_changes(&root, &tc(json!("nope"), "x")).is_err());
        assert!(gemini_changes(&root, &tc(json!(""), "x")).is_err());
        // write_file (no oldText): the whole new file.
        let w = json!({ "content": [{ "type": "diff", "path": p, "newText": "all new" }] });
        assert_eq!(gemini_changes(&root, &w).unwrap()[0].3, "all new");
        // A named path other than the one shown is refused.
        let other = json!({ "rawInput": { "Path": "/etc/hosts" }, "content": [{ "type": "diff", "path": p, "newText": "x" }] });
        assert!(gemini_changes(&root, &other).is_err());
        // A link to a protected file is judged as that file (its own approval), not by the link's name.
        #[cfg(unix)]
        {
            std::fs::create_dir(d.path().join(".git")).unwrap();
            std::fs::write(d.path().join(".git/config"), "x").unwrap();
            std::os::unix::fs::symlink(d.path().join(".git/config"), d.path().join("safe.txt")).unwrap();
            let (rel, abs) = in_project(&root, "safe.txt", true).unwrap();
            assert_eq!(rel, ".git/config");
            assert!(crate::tools::needs_own_approval(&rel, &abs));
        }
    }

    #[tokio::test]
    async fn long_lines_are_skipped_not_kept() {
        let data = format!("{}\nshort\n", "y".repeat(100));
        let mut r = BufReader::new(data.as_bytes());
        assert_eq!(next_line(&mut r, 10).await.unwrap().unwrap(), "");
        assert_eq!(next_line(&mut r, 10).await.unwrap().unwrap(), "short");
        assert!(next_line(&mut r, 10).await.unwrap().is_none());
    }
}
