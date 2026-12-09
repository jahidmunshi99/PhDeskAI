//! The agent loop: ask the model, run the tools it asks for (with the user's approval where needed),
//! feed results back, repeat until it answers without tools, the step limit, Stop, or an error.
//! The chat is saved after every message, so a crash or quit loses at most the answer in flight.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::context;
use crate::llm::{self, Delta, ModelInfo};
use crate::model::{Chat, Message, Mode, Project, Role, Settings, Summary};
use crate::paths::ProjectRoot;
use crate::tools::{self, Planned, ToolOutcome};
use crate::{Error, Result};

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// A new assistant message is streaming.
    Started { message_id: String },
    Reasoning { message_id: String, text: String },
    Content { message_id: String, text: String },
    ToolName { message_id: String, name: String },
    /// A finished message (append, or replace the streaming one with the same id).
    Message { message: Message },
    Approval { approval_id: String, kind: String, summary: String, diff: Option<String>, command: Option<String> },
    ApprovalCleared { approval_id: String },
    /// Older messages up to this index were summarised (auto-compact).
    Compacted { upto: usize },
    Usage { estimated: u32, limit: u32, model: String, vision: Option<bool> },
    Notice { text: String },
    /// A one-line status that replaces the previous one (empty = none), e.g. picture drawing steps.
    Progress { text: String },
    Error { text: String },
    Done,
}

#[derive(Debug, Clone)]
pub enum Decision {
    Allow,
    AllowAllEdits,
    /// Browser: allow opening and clicking on this site for the rest of the chat.
    AllowSite,
    Deny(String),
}

pub trait Host: Send + Sync {
    fn emit(&self, e: Event);
    fn save(&self, chat: &Chat) -> Result<()>;
}

#[derive(Clone, Default)]
pub struct Approvals(Arc<Mutex<HashMap<String, oneshot::Sender<Decision>>>>);

impl Approvals {
    pub fn answer(&self, approval_id: &str, d: Decision) -> bool {
        match self.0.lock().unwrap().remove(approval_id) {
            Some(tx) => tx.send(d).is_ok(),
            None => false,
        }
    }
    fn wait(&self, call_id: &str) -> oneshot::Receiver<Decision> {
        let (tx, rx) = oneshot::channel();
        self.0.lock().unwrap().insert(call_id.to_string(), tx);
        rx
    }
    fn forget(&self, call_id: &str) {
        self.0.lock().unwrap().remove(call_id);
    }
}

/// What a chat may do without asking. Lives as long as the app runs, per chat, and is read at every
/// step, so a change during an answer counts at once (a waiting approval it covers is answered).
#[derive(Default)]
pub struct Perms {
    /// "Accept edits" and "Auto".
    pub edits: AtomicBool,
    /// "Auto": commands that `shell::risky` does not flag.
    pub commands: AtomicBool,
    /// "Bypass permissions": every edit and command without asking (browser sites, clicks and typing still ask:
    /// web pages are untrusted).
    pub bypass: AtomicBool,
    pub changed: tokio::sync::Notify,
    /// A thinking level chosen while the chat is answering: used from the next model call (Some(None) = default).
    pub effort: std::sync::Mutex<Option<Option<String>>>,
}

impl Perms {
    pub fn set(&self, edits: bool, commands: bool, bypass: bool) {
        self.edits.store(edits || commands || bypass, Ordering::SeqCst);
        self.commands.store(commands || bypass, Ordering::SeqCst);
        self.bypass.store(bypass, Ordering::SeqCst);
        self.changed.notify_waiters();
    }
}

pub struct RunCtx {
    pub cancel: CancellationToken,
    pub approvals: Approvals,
    pub perms: Arc<Perms>,
    /// The browser panel, when the app has one.
    pub browser: Option<Arc<dyn crate::browser::Browser>>,
    /// Sites allowed in this chat (browser).
    pub sites: crate::browser::Sites,
    /// Set when an image model is installed: a `make_image` call leaves its request here, and the answer
    /// ends so the app can unload the chat model and draw the picture.
    pub image: Option<Arc<std::sync::Mutex<Option<crate::image::ImageRequest>>>>,
}

pub fn os_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "macOS (zsh)"
    } else if cfg!(target_os = "windows") {
        "Windows (PowerShell)"
    } else {
        "Linux"
    }
}

pub async fn pick_model(c: &reqwest::Client, s: &Settings) -> Result<ModelInfo> {
    let models = llm::list_models(c, s).await?;
    if !s.model.is_empty() {
        if let Some(m) = models.iter().find(|m| m.id == s.model) {
            return Ok(m.clone());
        }
        // A server that does not list it may still serve it.
        return Ok(ModelInfo { id: s.model.clone(), ..Default::default() });
    }
    models.into_iter().next().ok_or_else(|| Error::msg("the server lists no models — load one in Splash first"))
}

fn ctx_len(s: &Settings, m: &ModelInfo) -> u32 {
    if s.context_override > 0 {
        s.context_override
    } else {
        m.context_length.unwrap_or(8192)
    }
}

fn request_body(s: &Settings, m: &ModelInfo, chat: &Chat, messages: Vec<Value>, tools: Option<Value>) -> Value {
    let mut body = json!({ "model": m.id, "messages": messages });
    if let Some(t) = tools {
        body["tools"] = t;
        body["tool_choice"] = json!("auto");
    }
    if let Some(t) = s.temperature {
        body["temperature"] = json!(t);
    }
    if s.max_output_tokens > 0 {
        body["max_tokens"] = json!(s.max_output_tokens);
    }
    if let Some(e) = &chat.effort {
        if m.efforts.is_empty() || m.efforts.iter().any(|x| x == e) {
            body["reasoning_effort"] = json!(e);
        }
    }
    body
}

fn push_and_save(host: &dyn Host, chat: &mut Chat, m: Message) {
    chat.messages.push(m.clone());
    chat.updated = crate::now_ms();
    if let Err(e) = host.save(chat) {
        host.emit(Event::Error { text: format!("could not save the chat: {e}") });
    }
    host.emit(Event::Message { message: m });
}

/// Run the loop for the newest user message already in `chat`. Returns the updated chat.
pub async fn run(host: Arc<dyn Host>, client: reqwest::Client, settings: Settings, mut chat: Chat, project: Option<Project>, rc: RunCtx) -> Chat {
    if let Err(e) = run_inner(host.as_ref(), &client, &settings, &mut chat, project.as_ref(), &rc).await {
        host.emit(Event::Error { text: e.to_string() });
    }
    host.emit(Event::Done);
    chat
}

async fn run_inner(host: &dyn Host, client: &reqwest::Client, s: &Settings, chat: &mut Chat, project: Option<&Project>, rc: &RunCtx) -> Result<()> {
    let model = pick_model(client, s).await?;
    let ctx = ctx_len(s, &model);
    let vision = model.vision.unwrap_or(true);
    if !vision && chat.messages.last().map(|m| !m.images.is_empty()).unwrap_or(false) {
        host.emit(Event::Notice { text: "This model is text-only, so it cannot see the attached image(s). Use a model with image support (an mmproj file next to it).".into() });
    }
    let root = match project {
        Some(p) => Some(ProjectRoot::new(&p.path)?),
        None => None,
    };
    let make_system = |chat: &mut Chat| {
        let overview = root.as_ref().map(|r| {
            chat.overview.get_or_insert_with(|| tools::project_overview(r, context::overview_chars(ctx))).clone()
        });
        context::system_prompt(&chat.mode, project.zip(overview).map(|(p, o)| (p.name.as_str(), p.path.as_str(), o)), os_name(), rc.browser.as_ref().map(|b| b.is_users_chrome()))
    };
    let mut system = make_system(chat);
    let tool_defs = {
        let mut defs: Vec<Value> = root.as_ref().map(|_| tools::definitions(&chat.mode)).and_then(|v| v.as_array().cloned()).unwrap_or_default();
        if rc.browser.is_some() {
            defs.extend(crate::browser::definitions(rc.browser.as_ref().is_some_and(|b| b.is_users_chrome())));
        }
        if rc.image.is_some() {
            defs.push(crate::image::definition());
        }
        (!defs.is_empty()).then(|| Value::Array(defs))
    };

    for step in 0..s.max_steps {
        if rc.cancel.is_cancelled() {
            return Ok(());
        }
        if let Some(e) = rc.perms.effort.lock().unwrap().take() {
            chat.effort = e;
        }
        let mut built = context::build(chat, &system, ctx, s.max_output_tokens, vision);
        if s.auto_compact && (built.dropped > 0 || built.estimated_tokens as u64 * 100 > built.budget as u64 * 85) {
            // Summarise everything before the current request; the request itself stays word for word.
            let last_user = chat.messages.iter().rposition(|m| m.role == Role::User).unwrap_or(0);
            let done_upto = chat.summary.as_ref().map(|x| x.upto).unwrap_or(0);
            if last_user > done_upto {
                host.emit(Event::Notice { text: "The chat is near the model's context limit; summarising older messages (auto-compact)…".into() });
                match compact_upto(client, s, &model, chat, last_user, &rc.cancel).await {
                    Ok(()) => {
                        system = make_system(chat);
                        host.save(chat)?;
                        host.emit(Event::Compacted { upto: last_user });
                        built = context::build(chat, &system, ctx, s.max_output_tokens, vision);
                    }
                    Err(_) if rc.cancel.is_cancelled() => return Ok(()),
                    Err(e) => host.emit(Event::Notice { text: format!("Auto-compact failed ({e}); older messages are trimmed instead.") }),
                }
            }
        }
        host.emit(Event::Usage { estimated: built.estimated_tokens, limit: ctx, model: model.id.clone(), vision: model.vision });
        if built.estimated_tokens > built.budget {
            host.emit(Event::Notice { text: format!("This request (~{} tokens) is bigger than the model's context allows (~{}). Attach less, start a new chat, or raise the context length in Splash.", built.estimated_tokens, built.budget) });
        }
        let body = request_body(s, &model, chat, built.messages, tool_defs.clone());

        let mut msg = Message::new(Role::Assistant);
        let mid = msg.id.clone();
        host.emit(Event::Started { message_id: mid.clone() });
        let res = llm::stream_chat(client, s, body, &rc.cancel, |d| match d {
            Delta::Reasoning(t) => host.emit(Event::Reasoning { message_id: mid.clone(), text: t }),
            Delta::Content(t) => host.emit(Event::Content { message_id: mid.clone(), text: t }),
            Delta::ToolName(n) => host.emit(Event::ToolName { message_id: mid.clone(), name: n }),
        })
        .await;
        let res = match res {
            Ok(r) => r,
            Err(e) => {
                // Keep nothing half-made; the error is shown and the user can retry.
                host.emit(Event::Message { message: Message { note: Some("failed".into()), ..msg } });
                return Err(e);
            }
        };
        msg.content = res.content.trim_start().to_string();
        msg.reasoning = res.reasoning;
        msg.stats = Some(res.stats);
        if res.cancelled {
            msg.note = Some("Stopped".into());
            // A half-streamed tool call is never run.
            push_and_save(host, chat, msg);
            return Ok(());
        }
        msg.tool_calls = if tool_defs.is_some() { res.tool_calls } else { vec![] };
        if res.finish_reason.as_deref() == Some("length") {
            msg.note = Some("The answer hit the length limit.".into());
            if !msg.tool_calls.is_empty() {
                // Arguments may be cut off mid-way; don't run them.
                msg.tool_calls.clear();
                msg.note = Some("The answer hit the length limit before its tool call was complete.".into());
            }
        }
        if msg.content.is_empty() && msg.tool_calls.is_empty() && msg.note.is_none() {
            msg.note = Some("The model returned an empty answer.".into());
        }
        let calls = msg.tool_calls.clone();
        push_and_save(host, chat, msg);
        if calls.is_empty() {
            return Ok(());
        }
        for call in calls {
            if rc.cancel.is_cancelled() {
                let mut t = Message::new(Role::Tool);
                t.tool_call_id = Some(call.id.clone());
                let o = ToolOutcome::denied(&call.name, call.name.clone(), "Stopped by the user before this ran.");
                t.content = o.model_text;
                t.tool = Some(o.record);
                push_and_save(host, chat, t);
                continue;
            }
            let outcome = if call.name == "make_image" {
                match &rc.image {
                    Some(slot) => make_image_call(&call.arguments, slot),
                    None => ToolOutcome::err(&call.name, call.name.clone(), "no image model is installed".into()),
                }
            } else if crate::browser::is_browser_tool(&call.name) {
                match &rc.browser {
                    Some(b) => run_browser(host, b.as_ref(), &call.name, &call.arguments, rc).await,
                    None => ToolOutcome::err(&call.name, call.name.clone(), "there is no browser in this app".into()),
                }
            } else {
                match root.as_ref() {
                    Some(root) => run_one(host, root, &chat.mode, s, &call.name, &call.arguments, rc).await,
                    None => ToolOutcome::err(&call.name, call.name.clone(), "no project folder is open in this chat, so file tools are not available".into()),
                }
            };
            let mut t = Message::new(Role::Tool);
            t.tool_call_id = Some(call.id.clone());
            t.content = outcome.model_text;
            t.tool = Some(outcome.record);
            push_and_save(host, chat, t);
        }
        if rc.image.as_ref().is_some_and(|s| s.lock().unwrap().is_some()) {
            // The picture is drawn after this answer, once the chat model is out of memory.
            return Ok(());
        }
        if step + 1 == s.max_steps {
            host.emit(Event::Notice { text: format!("Paused after {} steps (Settings › Max steps). Press Continue to go on.", s.max_steps) });
        }
    }
    Ok(())
}

fn make_image_call(args: &str, slot: &std::sync::Mutex<Option<crate::image::ImageRequest>>) -> ToolOutcome {
    let name = "make_image";
    let req: crate::image::ImageRequest = match serde_json::from_str(if args.trim().is_empty() { "{}" } else { args }) {
        Ok(r) => r,
        Err(e) => return ToolOutcome::err(name, name.into(), format!("bad arguments: {e}")),
    };
    if let Err(e) = crate::image::check(&req) {
        return ToolOutcome::err(name, name.into(), e.to_string());
    }
    let mut s = slot.lock().unwrap();
    if s.is_some() {
        return ToolOutcome::err(name, name.into(), "one picture per answer".into());
    }
    let label: String = req.prompt.chars().take(80).collect();
    *s = Some(req);
    ToolOutcome::ok(name, format!("picture: {label}"), "The picture will be drawn as soon as this answer ends (it appears in the chat). End your answer now without describing it further.".into(), String::new())
}

/// Ask the user. The approval id is made here, never taken from the model, so two tool calls can never
/// share one approval (a model may repeat a call id).
/// `covered`: whether the chat's permissions now allow this without asking; checked again whenever they
/// change while the card waits.
async fn ask(host: &dyn Host, rc: &RunCtx, kind: &str, summary: &str, diff: Option<String>, command: Option<String>, covered: &(dyn Fn() -> bool + Send + Sync)) -> Decision {
    let approval_id = crate::new_id();
    let mut rx = rc.approvals.wait(&approval_id);
    host.emit(Event::Approval { approval_id: approval_id.clone(), kind: kind.into(), summary: summary.into(), diff, command });
    let d = loop {
        let changed = rc.perms.changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        if covered() {
            break Decision::Allow;
        }
        tokio::select! {
            d = &mut rx => break d.unwrap_or(Decision::Deny(String::new())),
            _ = rc.cancel.cancelled() => break Decision::Deny("Stopped by the user.".into()),
            _ = &mut changed => {}
        }
    };
    rc.approvals.forget(&approval_id);
    host.emit(Event::ApprovalCleared { approval_id });
    // Stop pressed while the approval was being answered wins: nothing happens after Stop.
    if rc.cancel.is_cancelled() {
        return Decision::Deny("Stopped by the user.".into());
    }
    d
}

async fn run_one(host: &dyn Host, root: &ProjectRoot, mode: &Mode, s: &Settings, name: &str, args: &str, rc: &RunCtx) -> ToolOutcome {
    // Planning walks/reads files: keep it off the async workers, and let Stop interrupt long walks.
    let planned = {
        let (root, mode, n, args, cancel, t) = (root.clone(), mode.clone(), name.to_string(), args.to_string(), rc.cancel.clone(), s.command_timeout_secs);
        match tokio::task::spawn_blocking(move || tools::plan(&root, &mode, &n, &args, t, &cancel)).await {
            Ok(p) => p,
            Err(e) => return ToolOutcome::err(name, name.to_string(), format!("tool task failed: {e}")),
        }
    };
    match planned {
        Planned::Done(o) => o,
        Planned::Edit(e) => {
            // Git hooks/settings, editor tasks, executables…: always their own approval (except Bypass).
            let special = tools::needs_own_approval(&e.rel, &e.abs);
            let covered = || rc.perms.bypass.load(Ordering::SeqCst) || (!special && rc.perms.edits.load(Ordering::SeqCst));
            if !covered() {
                match ask(host, rc, "edit", &e.summary, Some(e.diff.clone()), None, &covered).await {
                    Decision::Allow | Decision::AllowSite => {}
                    Decision::AllowAllEdits => {
                        rc.perms.edits.store(true, Ordering::SeqCst);
                        host.emit(Event::Notice { text: "Edits in this chat now apply without asking (Accept edits).".into() });
                    }
                    Decision::Deny(r) => {
                        let mut o = ToolOutcome::denied(name, e.summary.clone(), &r);
                        o.record.diff = Some(e.diff);
                        return o;
                    }
                }
            }
            if rc.cancel.is_cancelled() {
                return ToolOutcome::denied(name, e.summary.clone(), "Stopped by the user before this was applied.");
            }
            let out = tools::apply_edit(root, &e);
            if matches!(out.record.status, crate::model::ToolStatus::Ok) {
                rc.sites.lock().unwrap().written.insert(e.rel.trim_start_matches("./").to_string());
            }
            out
        }
        Planned::Command { command, timeout_secs, summary } => {
            // Running a file this chat wrote itself: Auto cannot judge what is inside, so it asks.
            let runs_own = {
                let w = &rc.sites.lock().unwrap().written;
                crate::shell::dequoted(&command).split(|c: char| c.is_whitespace() || ";&|()<>`=".contains(c)).filter(|t| !t.is_empty()).any(|t| {
                    let t = t.trim_start_matches("./");
                    w.iter().any(|f| f == t || f.rsplit('/').next() == Some(t) || f.ends_with(&format!("/{t}")))
                })
            };
            let risky = runs_own || crate::shell::risky(&command);
            let auto = || rc.perms.bypass.load(Ordering::SeqCst) || (!risky && rc.perms.commands.load(Ordering::SeqCst));
            let unattended = auto();
            let d = if unattended { Decision::Allow } else { ask(host, rc, "command", &summary, None, Some(command.clone()), &auto).await };
            // Ran without a card: the step shows the real command, not only the model's description.
            let summary = if unattended && !summary.starts_with('$') {
                let c: String = command.lines().next().unwrap_or("").chars().take(90).collect();
                format!("{summary} — $ {c}{}", if command.chars().count() > 90 || command.contains('\n') { "…" } else { "" })
            } else {
                summary
            };
            match d {
                Decision::Allow => {}
                // "Allow all edits" never covers commands.
                Decision::AllowAllEdits | Decision::AllowSite => return ToolOutcome::denied(name, summary, "Commands need their own approval."),
                Decision::Deny(r) => return ToolOutcome::denied(name, summary, &r),
            }
            let cwd = root.path().to_path_buf();
            let cancel = rc.cancel.child_token();
            let shown = command.clone();
            let res = tokio::task::spawn_blocking(move || crate::shell::run(&command, &cwd, Duration::from_secs(timeout_secs as u64), &cancel)).await;
            match res {
                Ok(Ok(o)) => tools::command_outcome(summary, &shown, &o),
                Ok(Err(e)) => ToolOutcome::err(name, summary, e.to_string()),
                Err(e) => ToolOutcome::err(name, summary, format!("command task failed: {e}")),
            }
        }
    }
}

/// Browser tools. Opening a page on a new site, clicking and typing ask first; reading does not.
/// One chat at a time drives the browser: a page load or a script answer can never reach another chat.
static BROWSER_TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn run_browser(host: &dyn Host, b: &dyn crate::browser::Browser, name: &str, args: &str, rc: &RunCtx) -> ToolOutcome {
    use crate::browser as br;
    let args: Value = if args.trim().is_empty() {
        json!({})
    } else {
        match serde_json::from_str(args) {
            Ok(v) => v,
            Err(e) => return ToolOutcome::err(name, name.into(), format!("arguments are not valid JSON ({e})")),
        }
    };
    let num = |k: &str| args.get(k).and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|x| x.trim().trim_start_matches('[').trim_end_matches(']').parse().ok())));
    let allowed = |origin: &str| !origin.is_empty() && rc.sites.lock().unwrap().allowed.contains(origin);
    // Runs a browser step unless Stop is pressed first.
    macro_rules! stoppable {
        ($fut:expr, $summary:expr) => {
            tokio::select! {
                r = $fut => r,
                _ = rc.cancel.cancelled() => return ToolOutcome::denied(name, $summary, "Stopped by the user."),
            }
        };
    }
    // Reads the open page for the model — but only a page on a site the user approved in this chat or opened
    // themselves. A page that went somewhere else by itself (redirect, script, a click) asks first.
    // `held`: the browser lock already taken for the step that led here, so no other chat can move the page
    // between that step and this read. It is let go only while the user is being asked.
    let read = |start: usize, summary: String, held: Option<tokio::sync::MutexGuard<'static, ()>>| async move {
        let mut turn = match held {
            Some(g) => g,
            None => BROWSER_TURN.lock().await,
        };
        let url = b.current_url();
        let origin = br::origin_of(&url);
        if origin.is_empty() {
            return Ok::<_, Error>(ToolOutcome::err(name, summary, "no web page is open".into()));
        }
        // Only what THIS chat was allowed: a site the user opened in the panel is not readable by every chat.
        let readable = rc.sites.lock().unwrap().readable(&origin);
        if !readable {
            let note = format!("The page is now on {origin}, a site not approved in this chat");
            drop(turn);
            match ask(host, rc, "browse", &format!("Let BHAI read this page on {origin}?"), None, Some(url.clone()), &|| false).await {
                Decision::Allow => {
                    rc.sites.lock().unwrap().approved.insert(origin.clone());
                }
                Decision::AllowSite => {
                    rc.sites.lock().unwrap().allowed.insert(origin.clone());
                }
                Decision::AllowAllEdits => return Ok(ToolOutcome::denied(name, summary, "Reading a new site needs its own approval.")),
                Decision::Deny(r) => return Ok(ToolOutcome::denied(name, format!("{summary} — {note}"), &r)),
            }
            turn = BROWSER_TURN.lock().await;
            // The page may have moved on while the user decided.
            if b.current_url() != url {
                return Ok(ToolOutcome::err(name, summary, "the page moved again while waiting for approval; read it again".into()));
            }
        }
        let raw = b.eval(&br::read_js()).await?;
        drop(turn);
        let p: br::Page = br::parse(&raw)?;
        if let Some(e) = p.error.clone() {
            return Err(Error::msg(e));
        }
        if br::origin_of(&p.url) != origin {
            return Err(Error::msg("the page moved while it was being read; read it again"));
        }
        {
            let mut st = rc.sites.lock().unwrap();
            st.tok = p.tok.clone();
        }
        if start == 0 {
            let mut st = rc.sites.lock().unwrap();
            st.links = p.els.iter().filter_map(|e| e.href.as_deref()).map(br::normal_url).filter(|u| !u.is_empty()).collect();
        }
        Ok(ToolOutcome::ok(name, summary, br::page_for_model(&p, start), br::display_for_ui(&p)))
    };
    let label = match name {
        "browser_read" => "Read the page",
        "browser_back" => "Back",
        "browser_click" => "Click",
        "browser_type" => "Type",
        _ => "Browser",
    };
    let no_page = || ToolOutcome::err(name, format!("{label} (no page open)"), "no page is open; use browser_open first".into());

    match name {
        "browser_open" => {
            let Some(raw) = args.get("url").and_then(Value::as_str) else {
                return ToolOutcome::err(name, "browser_open".into(), "url is required".into());
            };
            let (url, origin) = match br::check_url(raw) {
                Ok(x) => x,
                Err(e) => return ToolOutcome::err(name, format!("Open {raw}"), e.to_string()),
            };
            let summary = format!("Open {url}");
            // An allowed site opens without asking only at its front page or at a link one of its pages
            // showed: an address the model composed itself could carry data out in its path or query.
            let shown = {
                let st = rc.sites.lock().unwrap();
                let n = br::normal_url(&url);
                n == format!("{origin}/") || st.links.contains(&n)
            };
            if !(allowed(&origin) && shown) {
                match ask(host, rc, "browse", &format!("Open a page on {origin}"), None, Some(url.clone()), &|| false).await {
                    Decision::Allow => {
                        rc.sites.lock().unwrap().approved.insert(origin.clone());
                    }
                    Decision::AllowSite => {
                        let mut st = rc.sites.lock().unwrap();
                        st.allowed.insert(origin.clone());
                        st.approved.insert(origin.clone());
                    }
                    Decision::AllowAllEdits => return ToolOutcome::denied(name, summary, "Opening sites needs its own approval."),
                    Decision::Deny(r) => return ToolOutcome::denied(name, summary, &r),
                }
            }
            let turn = BROWSER_TURN.lock().await;
            if let Err(e) = stoppable!(b.navigate(&url), summary.clone()) {
                return ToolOutcome::err(name, summary, e.to_string());
            }
            stoppable!(read(0, summary.clone(), Some(turn)), summary.clone()).unwrap_or_else(|e| ToolOutcome::err(name, summary, e.to_string()))
        }
        "browser_read" => {
            let url = b.current_url();
            if url.is_empty() {
                return no_page();
            }
            let start = num("start").unwrap_or(0) as usize;
            let summary = if start > 0 { format!("Read {url} (from character {start})") } else { format!("Read {url}") };
            stoppable!(read(start, summary.clone(), None), summary.clone()).unwrap_or_else(|e| ToolOutcome::err(name, summary, e.to_string()))
        }
        "browser_back" => {
            if b.current_url().is_empty() {
                return no_page();
            }
            let summary = "Back".to_string();
            let turn = BROWSER_TURN.lock().await;
            if let Err(e) = stoppable!(b.back(), summary.clone()) {
                return ToolOutcome::err(name, summary, e.to_string());
            }
            let summary = format!("Back to {}", b.current_url());
            stoppable!(read(0, summary.clone(), Some(turn)), summary.clone()).unwrap_or_else(|e| ToolOutcome::err(name, summary, e.to_string()))
        }
        "browser_click" | "browser_type" => {
            let url = b.current_url();
            if url.is_empty() {
                return no_page();
            }
            let Some(id) = num("element").and_then(|n| u32::try_from(n).ok()) else {
                return ToolOutcome::err(name, name.into(), "element (a number from the last read) is required".into());
            };
            let origin = br::origin_of(&url);
            if !rc.sites.lock().unwrap().readable(&origin) {
                return ToolOutcome::err(name, format!("Element {id}"), "this page is on a site not approved in this chat; read it first (the user will be asked)".into());
            }
            let tok = rc.sites.lock().unwrap().tok.clone();
            let describe = br::describe_js(id, &tok);
            let described = {
                let _turn = BROWSER_TURN.lock().await;
                stoppable!(b.eval(&describe), name.into())
            };
            let d: br::Described = match described.and_then(|r| br::parse(&r)) {
                Ok(d) => d,
                Err(e) => return ToolOutcome::err(name, format!("Element {id}"), e.to_string()),
            };
            if let Some(e) = d.error.clone() {
                return ToolOutcome::err(name, format!("Element {id}"), e);
            }
            let what = br::describe_line(&d);
            let (summary, script, detail) = if name == "browser_click" {
                (format!("Click {what} on {origin}"), br::click_js(id, &tok, &d.fp), None)
            } else {
                if d.secret || d.kind == "password" {
                    return ToolOutcome::denied(name, format!("Type into {what}"), "Password, token and card fields are filled in by the user, never by BHAI.");
                }
                let Some(text) = args.get("text").and_then(Value::as_str) else {
                    return ToolOutcome::err(name, format!("Type into {what}"), "text is required".into());
                };
                let submit = args.get("submit").map(|v| v.as_bool().unwrap_or_else(|| v.as_str() == Some("true"))).unwrap_or(false);
                let summary = format!("Type into {what} on {origin}{}", if submit { " and press Enter" } else { "" });
                (summary, br::type_js(id, &tok, &d.fp, text, submit), Some(text.to_string()))
            };
            // Typing always asks; clicking asks unless the site was allowed in this chat.
            if detail.is_some() || !allowed(&origin) {
                let kind = if detail.is_some() { "type" } else { "click" };
                match ask(host, rc, kind, &summary, None, Some(detail.clone().unwrap_or_else(|| url.clone())), &|| false).await {
                    Decision::Allow => {}
                    Decision::AllowSite if detail.is_none() => {
                        rc.sites.lock().unwrap().allowed.insert(origin.clone());
                    }
                    Decision::AllowSite => {}
                    Decision::AllowAllEdits => return ToolOutcome::denied(name, summary, "Browser actions need their own approval."),
                    Decision::Deny(r) => return ToolOutcome::denied(name, summary, &r),
                }
            }
            let turn = BROWSER_TURN.lock().await;
            // The page may have changed while the user decided: act only on the same page, and the script
            // itself refuses an element that is no longer the one approved.
            if b.current_url() != url {
                return ToolOutcome::err(name, summary, "the page changed while waiting for approval; read it again".into());
            }
            let acted = stoppable!(b.eval(&script), summary.clone());
            let r: br::Described = match acted.and_then(|r| br::parse(&r)) {
                Ok(r) => r,
                Err(e) => return ToolOutcome::err(name, summary, e.to_string()),
            };
            if let Some(e) = r.error {
                return ToolOutcome::err(name, summary, e);
            }
            stoppable!(read(0, summary.clone(), Some(turn)), summary.clone()).unwrap_or_else(|e| ToolOutcome::err(name, summary, e.to_string()))
        }
        _ => ToolOutcome::err(name, name.into(), "unknown browser tool".into()),
    }
}

/// Replace the conversation so far with a model-written summary (the messages stay visible in the UI).
/// Summarise the whole chat (the Compact button).
pub async fn compact(client: &reqwest::Client, s: &Settings, chat: &mut Chat, cancel: &CancellationToken) -> Result<()> {
    let model = pick_model(client, s).await?;
    let upto = chat.messages.len();
    compact_upto(client, s, &model, chat, upto, cancel).await
}

/// Summarise messages[..upto] (plus any earlier summary); messages from `upto` on stay word for word.
async fn compact_upto(client: &reqwest::Client, s: &Settings, model: &ModelInfo, chat: &mut Chat, upto: usize, cancel: &CancellationToken) -> Result<()> {
    let ctx = ctx_len(s, model);
    let upto = upto.min(chat.messages.len());
    let from = chat.summary.as_ref().map(|x| x.upto).unwrap_or(0).min(upto);
    let mut transcript = String::new();
    if let Some(prev) = &chat.summary {
        transcript.push_str(&format!("Earlier summary:\n{}\n\n", prev.text));
    }
    for m in &chat.messages[from..upto] {
        let line = match m.role {
            Role::User => format!("USER: {}\n", m.content),
            Role::Assistant => {
                let calls: Vec<String> = m.tool_calls.iter().map(|c| format!("{}({})", c.name, c.arguments.chars().take(200).collect::<String>())).collect();
                format!("ASSISTANT: {}{}\n", m.content, if calls.is_empty() { String::new() } else { format!(" [tools: {}]", calls.join(", ")) })
            }
            Role::Tool => format!("TOOL RESULT: {}\n", m.tool.as_ref().map(|t| t.summary.clone()).unwrap_or_default()),
        };
        transcript.push_str(&line);
    }
    // Keep the newest part if the transcript itself is too long for the model.
    let max_chars = ((ctx as usize).saturating_sub(1500) * 3).max(2000);
    if transcript.len() > max_chars {
        let mut cut = transcript.len() - max_chars;
        while !transcript.is_char_boundary(cut) {
            cut += 1;
        }
        transcript = format!("[start cut]\n{}", &transcript[cut..]);
    }
    let mut body = json!({
        "model": model.id,
        "messages": [
            {"role":"system","content":"You write compact working notes so a coding assistant can continue a conversation it can no longer see. Keep: the user's goals and preferences, decisions made, files changed and why, current state, open tasks. Use short bullet points. No preamble."},
            {"role":"user","content": transcript}
        ]
    });
    if model.efforts.iter().any(|e| e == "low") {
        body["reasoning_effort"] = json!("low");
    }
    let text = llm::complete(client, s, body, cancel).await?;
    if text.trim().is_empty() {
        return Err(Error::msg("the model returned an empty summary"));
    }
    chat.summary = Some(Summary { upto, text: text.trim().to_string() });
    chat.overview = None;
    chat.updated = crate::now_ms();
    Ok(())
}
