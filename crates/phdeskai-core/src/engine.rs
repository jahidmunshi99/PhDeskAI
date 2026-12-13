//! The built-in model engine: PhDeskAI starts `llama-server` itself, only when a chat needs it, and stops it
//! again after an idle period so the RAM, GPU and CPU it held go back to the system.
//!
//! Safety rules this file keeps:
//! - The server binds 127.0.0.1 on a random free port and requires a random API key, passed in the
//!   environment (not argv, which `ps` shows to every local user).
//! - The binary path comes from the caller (the app bundle); this file never searches a user-writable PATH.
//! - The server runs under a tiny `sh` guard that holds a pipe from PhDeskAI: when PhDeskAI quits OR CRASHES the
//!   pipe closes and the guard stops the server, so a model can never be left loaded behind our back.
//! - "Stopped" means the process was reaped, not that a signal was sent.

use crate::{Error, Result};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStdin};

/// What to run. Two specs that compare equal can share a running server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineSpec {
    pub binary: PathBuf,
    /// The model file; for a split model, part 1 (llama.cpp finds the other parts by name).
    pub model: PathBuf,
    pub mmproj: Option<PathBuf>,
    pub ctx: u32,
    /// The model id the server answers to.
    pub alias: String,
    /// Draft tokens with the model's own MTP head (speculative decoding).
    pub mtp: bool,
    /// Prompt tokens processed per GPU pass (llama.cpp `-ub`); 0 = llama.cpp's default (512).
    pub ubatch: u32,
    /// Draft from text already in the chat (llama.cpp `ngram-mod`): rewriting a file with a small change goes
    /// several times faster, every draft is checked by the model, and it needs no extra memory.
    pub ngram: bool,
    /// The KV cache in 8-bit (half the memory per token; measured 2026-12-10: same answers, ~5% slower reading).
    pub kv_q8: bool,
    /// `ctx` is the automatic size: at start it is lowered when other apps hold the memory it needs.
    pub ctx_auto: bool,
    /// Size + modification time of the model file: a file replaced in place is a different model.
    pub stamp: u64,
}

/// Where a running server can be reached.
#[derive(Debug, Clone)]
pub struct Endpoint {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub ctx: u32,
}

#[derive(Debug, Clone, serde::Serialize, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum EngineStatus {
    Stopped,
    Loading { model: String },
    Ready { model: String, ctx: u32 },
    Failed { error: String },
}

struct Running {
    spec: EngineSpec,
    endpoint: Endpoint,
    child: Child,
    /// Dropping this closes the guard's pipe, which stops the server.
    guard_pipe: Option<ChildStdin>,
    /// Chats using this server right now (see `Lease`).
    users: Arc<AtomicUsize>,
    /// Just started: the first chat may put its saved prompt cache back (see `resume_chat`).
    fresh: AtomicBool,
    /// The server answered with a GPU/compute failure (e.g. Metal out of memory). llama-server stays up
    /// and healthy-looking but fails every request after that, so it is replaced on the next `ensure`.
    broken: Arc<AtomicBool>,
}

/// Held while a chat is answering: an engine with a lease is never idle, and the server the lease is
/// attached to is never replaced under it.
pub struct Lease {
    engine: Arc<Engine>,
    attach: Arc<Mutex<Attach>>,
}

#[derive(Default)]
struct Attach {
    /// The lease was dropped (e.g. the chat stopped while the model was loading): attach nothing more.
    gone: bool,
    /// The user count of the server this lease uses.
    users: Option<Arc<AtomicUsize>>,
    broken: Option<Arc<AtomicBool>>,
}

impl Lease {
    /// The server this lease uses failed on the GPU side; start a fresh one for the next request.
    pub fn mark_broken(&self) {
        if let Some(b) = &self.attach.lock().unwrap().broken {
            b.store(true, Ordering::SeqCst);
        }
    }
}

/// True for llama-server errors that leave its GPU backend unusable until the process restarts.
pub fn is_backend_failure(error: &str) -> bool {
    // Only an error the model server itself sent (llm.rs words them so), never a path or other text.
    let Some(e) = error.strip_prefix("model server error: ") else { return false };
    let e = e.to_ascii_lowercase();
    e.contains("compute error") || e.contains("failed to compute") || e.contains("outofmemory") || e.contains("insufficient memory")
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut a = self.attach.lock().unwrap();
        a.gone = true;
        if let Some(u) = a.users.take() {
            u.fetch_sub(1, Ordering::SeqCst);
        }
        drop(a);
        *self.engine.last_used.lock().unwrap() = Instant::now();
        self.engine.leases.fetch_sub(1, Ordering::SeqCst);
    }
}

type StatusFn = Box<dyn Fn(&EngineStatus) + Send + Sync>;

pub struct Engine {
    running: tokio::sync::Mutex<Option<Running>>,
    leases: AtomicUsize,
    last_used: Mutex<Instant>,
    status: Mutex<EngineStatus>,
    on_status: StatusFn,
    log: Arc<Mutex<VecDeque<String>>>,
    http: reqwest::Client,
    /// Where a chat's prompt cache is saved when the model is unloaded (see `save_kv`); None = off.
    kv_dir: Mutex<Option<PathBuf>>,
    /// The chat whose prompt is in the server's slot right now (see `note_slot`); None = unknown or not a
    /// chat (benchmark, another chat overlapping). Only a known chat's cache is ever saved.
    last_chat: Mutex<Option<String>>,
    /// The chat whose cache is being written now, and whether it was deleted meanwhile.
    saving: Mutex<Option<(String, bool)>>,
}

const LOAD_TIMEOUT: Duration = Duration::from_secs(600);
/// Disk prompt cache: only chats this long are saved; at most this much disk, newest kept.
/// Saving has a large fixed part on this model family (2.0 GB for a 3.5K-token chat, measured 2026-12-09), and
/// re-reading 6K tokens takes ~7 s: below that the disk write is not worth it.
const KV_MIN_TOKENS: u64 = 6000;
const KV_MAX_BYTES: u64 = 6 << 30;
const KV_MAX_FILES: usize = 24;

/// Marks a cache file as just used (newest-kept pruning goes by modification time).
fn filetime_touch(p: &Path) -> std::io::Result<()> {
    std::fs::OpenOptions::new().append(true).open(p)?.set_modified(std::time::SystemTime::now())
}

/// Keeps the newest cache files within the limits; removes the rest.
pub fn prune_kv(dir: &Path, max_bytes: u64, max_files: usize) {
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".bin"))
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            m.is_file().then(|| (m.modified().unwrap_or(std::time::UNIX_EPOCH), m.len(), e.path()))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    let mut total = 0u64;
    for (i, (_, len, path)) in files.into_iter().enumerate() {
        total += len;
        if i >= max_files || total > max_bytes {
            let _ = std::fs::remove_file(path);
        }
    }
}
const STOP_GRACE: Duration = Duration::from_secs(10);
const LOG_LINES: usize = 60;

impl Engine {
    pub fn new(on_status: impl Fn(&EngineStatus) + Send + Sync + 'static) -> Arc<Engine> {
        Arc::new(Engine {
            running: tokio::sync::Mutex::new(None),
            leases: AtomicUsize::new(0),
            last_used: Mutex::new(Instant::now()),
            status: Mutex::new(EngineStatus::Stopped),
            on_status: Box::new(on_status),
            log: Arc::new(Mutex::new(VecDeque::new())),
            http: reqwest::Client::builder().no_proxy().build().unwrap_or_default(),
            kv_dir: Mutex::new(None),
            last_chat: Mutex::new(None),
            saving: Mutex::new(None),
        })
    }

    /// Turns on the disk prompt cache in `dir` (private to the user).
    pub fn set_kv_dir(&self, dir: PathBuf) {
        if crate::store::make_private_dir(&dir).is_ok() {
            *self.kv_dir.lock().unwrap() = Some(dir);
        }
    }

    fn kv_name(stamp: u64, chat: &str) -> Option<String> {
        (!chat.is_empty() && chat.len() <= 64 && chat.bytes().all(|c| c.is_ascii_alphanumeric())).then(|| format!("{stamp:016x}-{chat}.bin"))
    }

    fn slots_url(ep: &Endpoint, action: &str) -> String {
        format!("{}/slots/0?action={action}", ep.base_url.trim_end_matches("/v1"))
    }

    /// Called before a chat's request. Right after the model loaded, puts that chat's saved prompt cache back,
    /// so a long chat continues at once instead of being read again. Never fails the chat.
    pub async fn resume_chat(&self, chat: &str) {
        // From here on the slot's content is not known until this chat's run ends (see `note_slot`).
        *self.last_chat.lock().unwrap() = None;
        let Some(dir) = self.kv_dir.lock().unwrap().clone() else { return };
        let slot = self.running.lock().await;
        let Some(r) = slot.as_ref() else { return };
        if !r.fresh.swap(false, Ordering::SeqCst) {
            return;
        }
        let Some(name) = Self::kv_name(r.spec.stamp, chat) else { return };
        if !dir.join(&name).is_file() {
            return;
        }
        let req = self.http.post(Self::slots_url(&r.endpoint, "restore")).bearer_auth(&r.endpoint.api_key).json(&serde_json::json!({ "filename": name })).timeout(Duration::from_secs(30));
        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                let _ = filetime_touch(&dir.join(&name));
            }
            // A cache from another context size or build is refused by the server: drop it.
            _ => {
                let _ = std::fs::remove_file(dir.join(&name));
            }
        }
    }

    /// Called when a chat's run ends, while its lease is still held: when that run made a model request and
    /// no other run overlapped it, the slot now holds this chat's prompt.
    pub fn note_slot(&self, chat: &str, made_request: bool) {
        let mut last = self.last_chat.lock().unwrap();
        *last = (made_request && self.leases.load(Ordering::SeqCst) == 1).then(|| chat.to_string());
    }

    /// The slot is about to hold something that is not a chat (a benchmark).
    pub fn slot_not_a_chat(&self) {
        *self.last_chat.lock().unwrap() = None;
    }

    /// Saves the last chat's prompt cache before the server stops (idle unload, "Unload now", quit).
    async fn save_kv(&self, r: &Running) {
        let Some(dir) = self.kv_dir.lock().unwrap().clone() else { return };
        // Taken and marked as "being saved" under one lock, so a delete in between always sees one of them.
        let chat = {
            let mut last = self.last_chat.lock().unwrap();
            let Some(chat) = last.take() else { return };
            *self.saving.lock().unwrap() = Some((chat.clone(), false));
            chat
        };
        if r.users.load(Ordering::SeqCst) > 0 || r.broken.load(Ordering::SeqCst) {
            *self.saving.lock().unwrap() = None;
            return;
        }
        let Some(name) = Self::kv_name(r.spec.stamp, &chat) else {
            *self.saving.lock().unwrap() = None;
            return;
        };
        let path = dir.join(&name);
        self.write_kv(r, &dir, &name, &path).await;
        // Deleted while it was being written: remove what was just written.
        if let Some((_, true)) = self.saving.lock().unwrap().take() {
            let _ = std::fs::remove_file(&path);
        }
    }

    async fn write_kv(&self, r: &Running, dir: &Path, name: &str, path: &Path) {
        let req = self.http.post(Self::slots_url(&r.endpoint, "save")).bearer_auth(&r.endpoint.api_key).json(&serde_json::json!({ "filename": name })).timeout(Duration::from_secs(8));
        let saved = match req.send().await {
            Ok(resp) if resp.status().is_success() => resp.json::<serde_json::Value>().await.ok().and_then(|v| v.get("n_saved").and_then(serde_json::Value::as_u64)).unwrap_or(0),
            _ => 0,
        };
        // Short chats are quick to read again; only long ones are worth the disk space.
        if saved < KV_MIN_TOKENS {
            let _ = std::fs::remove_file(&path);
            return;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        prune_kv(&dir, KV_MAX_BYTES, KV_MAX_FILES);
    }

    /// Deletes a chat's saved prompt caches (the chat was deleted).
    pub fn forget_chat(&self, chat: &str) {
        {
            let mut last = self.last_chat.lock().unwrap();
            if last.as_deref() == Some(chat) {
                *last = None;
            }
        }
        if let Some((c, gone)) = self.saving.lock().unwrap().as_mut() {
            if c == chat {
                *gone = true;
            }
        }
        let Some(dir) = self.kv_dir.lock().unwrap().clone() else { return };
        if Self::kv_name(0, chat).is_none() {
            return;
        }
        let suffix = format!("-{chat}.bin");
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().ends_with(&suffix) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    pub fn status(&self) -> EngineStatus {
        self.status.lock().unwrap().clone()
    }

    /// True when a server with exactly this spec is running (used to keep a loaded vision file instead of
    /// reloading the model without it).
    pub async fn runs(&self, spec: &EngineSpec) -> bool {
        let mut slot = self.running.lock().await;
        slot.as_mut().is_some_and(|r| matches!(r.child.try_wait(), Ok(None)) && r.spec == *spec && !r.broken.load(Ordering::SeqCst))
    }

    fn set_status(&self, s: EngineStatus) {
        let changed = {
            let mut cur = self.status.lock().unwrap();
            let changed = *cur != s;
            *cur = s.clone();
            changed
        };
        if changed {
            (self.on_status)(&s);
        }
    }

    pub fn busy(&self) -> bool {
        self.leases.load(Ordering::SeqCst) > 0
    }

    /// Returns a ready server for `spec`, starting (or restarting) it if needed, and a lease that keeps it
    /// from being unloaded while held.
    pub async fn ensure(self: &Arc<Self>, spec: &EngineSpec) -> Result<(Endpoint, Lease)> {
        // Take the lease first, so the idle watcher cannot stop the server between "ready" and "in use".
        self.leases.fetch_add(1, Ordering::SeqCst);
        let attach = Arc::new(Mutex::new(Attach::default()));
        let lease = Lease { engine: self.clone(), attach: attach.clone() };
        // The load runs in its own task: if the caller is cancelled (the chat was stopped), loading still
        // finishes and is stored cleanly (the idle watcher unloads it later) instead of being killed
        // half-way, which could orphan the server or let a second model start while the first still holds
        // memory.
        let me = self.clone();
        let spec = spec.clone();
        let ep = tokio::spawn(async move { me.ensure_inner(&spec, &attach).await })
            .await
            .map_err(|e| Error::msg(format!("engine task failed: {e}")))??;
        Ok((ep, lease))
    }

    async fn ensure_inner(self: &Arc<Self>, spec: &EngineSpec, attach: &Mutex<Attach>) -> Result<Endpoint> {
        let mut slot = self.running.lock().await;
        let t0 = Instant::now();
        loop {
            let Some(r) = slot.as_mut() else { break };
            let alive = matches!(r.child.try_wait(), Ok(None));
            let in_use = r.users.load(Ordering::SeqCst) > 0;
            if alive && r.spec == *spec && !r.broken.load(Ordering::SeqCst) && (in_use || self.healthy(&r.endpoint, Duration::from_secs(3)).await) {
                Self::attach(r, attach);
                return Ok(r.endpoint.clone());
            }
            if !(alive && in_use) {
                break;
            }
            // Another chat is answering on a different setup: never pull the server from under it.
            if t0.elapsed() > Duration::from_secs(60) {
                return Err(Error::msg("Another chat is still answering with a different model setup. Try again when it finishes."));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        if let Some(old) = slot.take() {
            // Keep the chat that was in the old server (a model or setup switch, or tuning).
            self.save_kv(&old).await;
            Self::shutdown(old).await;
        }
        self.set_status(EngineStatus::Loading { model: spec.alias.clone() });
        match self.start(spec).await {
            Ok(r) => {
                let ep = r.endpoint.clone();
                self.set_status(EngineStatus::Ready { model: spec.alias.clone(), ctx: ep.ctx });
                Self::attach(&r, attach);
                *slot = Some(r);
                Ok(ep)
            }
            Err(e) => {
                self.set_status(EngineStatus::Failed { error: e.to_string() });
                Err(e)
            }
        }
    }

    /// Counts the lease as a user of `r`, unless the lease is already gone. Called with the engine locked.
    fn attach(r: &Running, attach: &Mutex<Attach>) {
        let mut a = attach.lock().unwrap();
        if !a.gone && a.users.is_none() {
            r.users.fetch_add(1, Ordering::SeqCst);
            a.users = Some(r.users.clone());
            a.broken = Some(r.broken.clone());
        }
    }

    async fn start(&self, spec: &EngineSpec) -> Result<Running> {
        if !spec.binary.is_file() {
            return Err(Error::msg(format!("The model engine is missing from the app ({}). Reinstall PhDeskAI.", spec.binary.display())));
        }
        if !spec.model.is_file() {
            return Err(Error::msg(format!("Model file not found: {}", spec.model.display())));
        }
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0")?;
            l.local_addr()?.port()
        };
        let api_key = format!("{}{}", crate::new_id(), crate::new_id());
        let ctx = if spec.ctx_auto {
            let main = std::fs::metadata(&spec.model).map(|m| m.len()).unwrap_or(0);
            // Right after a server stopped (a reload, e.g. with the vision file), macOS takes a few seconds to
            // count its memory as free again: wait up to 8 s for the full context before settling for less.
            let mut fit = fit_ctx(spec.ctx, main, available_ram_bytes(), spec.kv_q8);
            let t = Instant::now();
            while fit < spec.ctx && t.elapsed() < Duration::from_secs(8) {
                tokio::time::sleep(Duration::from_millis(400)).await;
                fit = fit_ctx(spec.ctx, main, available_ram_bytes(), spec.kv_q8);
            }
            fit
        } else {
            spec.ctx
        };
        let mut args: Vec<String> = vec![
            "-m".into(),
            spec.model.to_string_lossy().into_owned(),
            "--host".into(),
            "127.0.0.1".into(),
            "--port".into(),
            port.to_string(),
            "-c".into(),
            ctx.to_string(),
            "-ngl".into(),
            "99".into(),
            "-np".into(),
            "1".into(),
            "--jinja".into(),
            "-a".into(),
            spec.alias.clone(),
        ];
        // llama-server keeps earlier prompts in RAM to switch chats fast; its default lets that grow to 8 GiB
        // over a long session. 2 GiB keeps the last chats or two (big chats also have the disk cache).
        args.extend(["--cache-ram", "2048"].map(String::from));
        if spec.kv_q8 {
            // 8-bit V cache needs flash attention.
            args.extend(["-fa", "on", "-ctk", "q8_0", "-ctv", "q8_0"].map(String::from));
        }
        let spec_types: Vec<&str> = [(spec.mtp, "draft-mtp"), (spec.ngram, "ngram-mod")].iter().filter(|(on, _)| *on).map(|(_, t)| *t).collect();
        if !spec_types.is_empty() {
            args.push("--spec-type".into());
            args.push(spec_types.join(","));
        }
        if let Some(dir) = self.kv_dir.lock().unwrap().clone() {
            args.push("--slot-save-path".into());
            args.push(dir.to_string_lossy().into_owned());
        }
        if spec.ubatch > 0 {
            args.push("-ub".into());
            args.push(spec.ubatch.to_string());
            args.push("-b".into());
            args.push(spec.ubatch.max(2048).to_string());
        }
        if let Some(mm) = &spec.mmproj {
            args.push("--mmproj".into());
            args.push(mm.to_string_lossy().into_owned());
        }
        let mut cmd = guard_command(&spec.binary, &args);
        cmd.env("LLAMA_API_KEY", &api_key)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|e| Error::msg(format!("could not start the model engine: {e}")))?;
        let guard_pipe = child.stdin.take();
        #[cfg(windows)]
        win::adopt(&child);
        self.log.lock().unwrap().clear();
        if let Some(err) = child.stderr.take() {
            let log = self.log.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(err).lines();
                while let Ok(Some(l)) = lines.next_line().await {
                    let mut q = log.lock().unwrap();
                    if q.len() >= LOG_LINES {
                        q.pop_front();
                    }
                    q.push_back(l.chars().take(500).collect());
                }
            });
        }
        let endpoint = Endpoint { base_url: format!("http://127.0.0.1:{port}/v1"), api_key, model: spec.alias.clone(), ctx };
        let mut r = Running { spec: spec.clone(), endpoint, child, guard_pipe, users: Arc::new(AtomicUsize::new(0)), fresh: AtomicBool::new(true), broken: Arc::new(AtomicBool::new(false)) };
        let t0 = Instant::now();
        loop {
            if let Ok(Some(st)) = r.child.try_wait() {
                return Err(Error::msg(format!("the model engine stopped while loading ({st}). {}", self.last_error())));
            }
            if self.healthy(&r.endpoint, Duration::from_secs(2)).await {
                // The port was free when picked but not reserved: make sure the server answering is the
                // one we started (it knows our key and runs our model file).
                if listener_is_ours(&r.endpoint, &r.child) && self.serves(&r.endpoint, &spec.model).await {
                    return Ok(r);
                }
                Self::shutdown(r).await;
                return Err(Error::msg("another program answered on the engine's port; try again"));
            }
            if t0.elapsed() > LOAD_TIMEOUT {
                Self::shutdown(r).await;
                return Err(Error::msg("the model took more than 10 minutes to load; stopped it"));
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
    }

    /// The most useful recent engine log line, for error messages.
    pub fn last_error(&self) -> String {
        let q = self.log.lock().unwrap();
        q.iter()
            .rev()
            .find(|l| {
                let l = l.to_ascii_lowercase();
                l.contains("error") || l.contains("failed") || l.contains("unknown")
            })
            .or_else(|| q.back())
            .cloned()
            .unwrap_or_default()
    }

    async fn healthy(&self, ep: &Endpoint, timeout: Duration) -> bool {
        let url = ep.base_url.trim_end_matches("/v1").to_string() + "/health";
        // /health needs no key: never hand the key to a port before we know who listens on it.
        match self.http.get(url).timeout(timeout).send().await {
            Ok(r) => r.status().is_success(),
            Err(_) => false,
        }
    }

    /// True when the server on `ep` accepts our key and reports our model file.
    async fn serves(&self, ep: &Endpoint, model: &Path) -> bool {
        let url = ep.base_url.trim_end_matches("/v1").to_string() + "/props";
        let Ok(r) = self.http.get(url).bearer_auth(&ep.api_key).timeout(Duration::from_secs(5)).send().await else { return false };
        if !r.status().is_success() {
            return false;
        }
        let Ok(v) = r.json::<serde_json::Value>().await else { return false };
        v.get("model_path").and_then(serde_json::Value::as_str).is_some_and(|p| Path::new(p) == model)
    }

    /// Stops the server and waits until the process is gone. Refuses while a chat is answering unless `force`.
    pub async fn unload(&self, force: bool) -> Result<bool> {
        let refuse = || Error::msg("A chat is answering. Stop it first, then unload the model.");
        if !force && self.busy() {
            return Err(refuse());
        }
        let mut slot = self.running.lock().await;
        // Checked again under the lock: a chat may have started meanwhile.
        if !force && (self.busy() || slot.as_ref().is_some_and(|r| r.users.load(Ordering::SeqCst) > 0)) {
            return Err(refuse());
        }
        let had = slot.is_some();
        if let Some(r) = slot.take() {
            self.save_kv(&r).await;
            Self::shutdown(r).await;
        }
        self.set_status(EngineStatus::Stopped);
        Ok(had)
    }

    async fn shutdown(mut r: Running) {
        // Closing the pipe makes the guard send SIGTERM to the server and wait for it.
        drop(r.guard_pipe.take());
        // Windows has no guard shell: the server is stopped directly (its prompt cache was saved over HTTP first).
        #[cfg(windows)]
        kill_group(&r.child);
        if tokio::time::timeout(STOP_GRACE, r.child.wait()).await.is_err() {
            kill_group(&r.child);
            let _ = r.child.kill().await;
            let _ = r.child.wait().await;
        }
        // The guard is gone; make sure nothing of its group outlived it.
        kill_group(&r.child);
    }

    /// Stops the server once it has had no lease for `idle()`. Runs until the app exits.
    pub fn spawn_idle_watch(self: &Arc<Self>, idle: impl Fn() -> Duration + Send + 'static) {
        let me = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(10)).await;
                let Some(e) = me.upgrade() else { return };
                if e.busy() || !matches!(e.status(), EngineStatus::Ready { .. } | EngineStatus::Failed { .. }) {
                    continue;
                }
                if e.last_used.lock().unwrap().elapsed() >= idle() {
                    // try_lock: a chat that is starting the engine holds the lock; it is not idle.
                    if let Ok(mut slot) = e.running.try_lock() {
                        if e.busy() {
                            continue;
                        }
                        if let Some(r) = slot.take() {
                            e.save_kv(&r).await;
                            Self::shutdown(r).await;
                        }
                        drop(slot);
                        e.set_status(EngineStatus::Stopped);
                    }
                }
            }
        });
    }
}

#[cfg(unix)]
fn guard_command(binary: &Path, args: &[String]) -> tokio::process::Command {
    let mut c = unix_guard(binary, args);
    // Linux packages put llama.cpp's GPU/CPU backend libraries in <prefix>/lib/PhDeskAI/engines/llama; ggml looks for
    // them in the program's folder and the working directory, so the server starts in that folder.
    if let Some(libs) = linux_engine_libs(binary) {
        c.current_dir(libs);
    }
    c
}

/// `<prefix>/bin/llama-server` → `<prefix>/lib/PhDeskAI/engines/llama` (deb: /usr, AppImage: $APPDIR/usr), when it exists.
#[cfg(unix)]
fn linux_engine_libs(binary: &Path) -> Option<std::path::PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let d = binary.parent()?.parent()?.join("lib").join("PhDeskAI").join("engines").join("llama");
    d.is_dir().then_some(d)
}

#[cfg(unix)]
fn unix_guard(binary: &Path, args: &[String]) -> tokio::process::Command {
    // fd 3 = PhDeskAI's pipe. The server gets neither the pipe nor a terminal. A background reader waits for
    // the pipe to close (PhDeskAI stopped it, quit or crashed) and then stops the server; `wait` makes the
    // guard exit when the server exits on its own, so PhDeskAI sees a dead engine at once.
    const GUARD: &str = r#"exec 3<&0; "$0" "$@" </dev/null 3<&- & p=$!; (read _ <&3; kill "$p" 2>/dev/null) & exec 3<&-; wait "$p""#;
    let mut c = tokio::process::Command::new("/bin/sh");
    c.arg("-c").arg(GUARD).arg(binary).args(args);
    c.process_group(0);
    c
}

#[cfg(not(unix))]
fn guard_command(binary: &Path, args: &[String]) -> tokio::process::Command {
    // Windows: the server joins PhDeskAI's Job Object right after it starts (`win::adopt`); the job is closed by the
    // OS when PhDeskAI exits or crashes, which ends every process in it.
    let mut c = tokio::process::Command::new(binary);
    c.args(args);
    #[cfg(windows)]
    c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console window flashes up
    c
}

impl Drop for Running {
    fn drop(&mut self) {
        // However this ends (unload, quit with a time limit, a dropped task), the server goes with it:
        // the guard shell alone dying would leave llama-server running.
        if matches!(self.child.try_wait(), Ok(None)) {
            kill_group(&self.child);
        }
    }
}

#[cfg(unix)]
fn kill_group(child: &Child) {
    if let Some(pid) = child.id() {
        unsafe {
            libc::killpg(pid as libc::pid_t, libc::SIGKILL);
        }
    }
}

#[cfg(windows)]
fn kill_group(child: &Child) {
    if let Some(pid) = child.id() {
        win::terminate(pid);
    }
}

#[cfg(not(any(unix, windows)))]
fn kill_group(_child: &Child) {}

/// True when the process listening on the endpoint's port belongs to our server's process group (the
/// port was free when picked but not reserved, so another program could have taken it).
fn endpoint_port(ep: &Endpoint) -> Option<u16> {
    ep.base_url.rsplit(':').next().and_then(|p| p.split('/').next()).and_then(|p| p.parse::<u16>().ok())
}

#[cfg(target_os = "macos")]
fn listener_is_ours(ep: &Endpoint, child: &Child) -> bool {
    let (Some(group), Some(port)) = (child.id(), endpoint_port(ep)) else {
        return false;
    };
    let Ok(out) = std::process::Command::new("/usr/sbin/lsof").args(["-nP", &format!("-iTCP@127.0.0.1:{port}"), "-sTCP:LISTEN", "-t"]).output() else {
        return false;
    };
    let pids: Vec<i32> = String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.trim().parse().ok()).collect();
    !pids.is_empty() && pids.iter().all(|&p| unsafe { libc::getpgid(p) } == group as i32)
}

/// Linux: the listening socket's inode (/proc/net/tcp) must be held open by a process of our group.
#[cfg(target_os = "linux")]
fn listener_is_ours(ep: &Endpoint, child: &Child) -> bool {
    let (Some(group), Some(port)) = (child.id(), endpoint_port(ep)) else { return false };
    let Ok(tcp) = std::fs::read_to_string("/proc/net/tcp") else { return false };
    // local_address is hex "0100007F:PPPP"; state 0A = LISTEN; field 9 = inode.
    let want = format!("0100007F:{port:04X}");
    let inodes: Vec<String> = tcp
        .lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            (f.len() > 9 && f[1] == want && f[3] == "0A").then(|| f[9].to_string())
        })
        .collect();
    if inodes.is_empty() {
        return false;
    }
    let targets: Vec<String> = inodes.iter().map(|i| format!("socket:[{i}]")).collect();
    let mut holders = 0;
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<i32>().ok()) else { continue };
        let holds = std::fs::read_dir(format!("/proc/{pid}/fd"))
            .into_iter()
            .flatten()
            .flatten()
            .any(|fd| std::fs::read_link(fd.path()).is_ok_and(|t| targets.iter().any(|x| t.as_os_str() == x.as_str())));
        if holds {
            if unsafe { libc::getpgid(pid) } != group as i32 {
                return false;
            }
            holders += 1;
        }
    }
    holders > 0
}

#[cfg(windows)]
fn listener_is_ours(ep: &Endpoint, child: &Child) -> bool {
    match (child.id(), endpoint_port(ep)) {
        (Some(pid), Some(port)) => win::listener_pid(port) == Some(pid),
        _ => false,
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn listener_is_ours(_ep: &Endpoint, _child: &Child) -> bool {
    false
}

/// Windows: PhDeskAI's Job Object (engines die with PhDeskAI, even on a crash), process stop, port owner, memory.
#[cfg(windows)]
pub(crate) mod win {
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE};

    struct Job(HANDLE);
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    /// One job for the life of PhDeskAI; its handle is never closed by us, so it closes when PhDeskAI's process ends.
    fn job() -> Option<HANDLE> {
        static JOB: OnceLock<Option<Job>> = OnceLock::new();
        JOB.get_or_init(|| unsafe {
            let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if h.is_null() {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                h,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                CloseHandle(h);
                return None;
            }
            Some(Job(h))
        })
        .as_ref()
        .map(|j| j.0)
    }

    /// Puts a started helper process (engine, whisper, sd-cli, other AIs …) into PhDeskAI's job.
    pub fn adopt_pid(pid: u32) {
        let Some(j) = job() else { return };
        unsafe {
            let p = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
            if !p.is_null() {
                AssignProcessToJobObject(j, p);
                CloseHandle(p);
            }
        }
    }

    pub fn adopt(child: &tokio::process::Child) {
        if let Some(pid) = child.id() {
            adopt_pid(pid);
        }
    }

    pub fn terminate(pid: u32) {
        unsafe {
            let p = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if !p.is_null() {
                TerminateProcess(p, 1);
                CloseHandle(p);
            }
        }
    }

    /// The process listening on 127.0.0.1:`port` (TCP), if any.
    pub fn listener_pid(port: u16) -> Option<u32> {
        use windows_sys::Win32::NetworkManagement::IpHelper::{GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER};
        use windows_sys::Win32::Networking::WinSock::AF_INET;
        unsafe {
            let mut size: u32 = 0;
            GetExtendedTcpTable(std::ptr::null_mut(), &mut size, 0, AF_INET as u32, TCP_TABLE_OWNER_PID_LISTENER, 0);
            if size == 0 {
                return None;
            }
            let mut buf = vec![0u8; size as usize + 64];
            if GetExtendedTcpTable(buf.as_mut_ptr() as *mut _, &mut size, 0, AF_INET as u32, TCP_TABLE_OWNER_PID_LISTENER, 0) != 0 {
                return None;
            }
            let table = &*(buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID);
            let rows = std::slice::from_raw_parts(table.table.as_ptr() as *const MIB_TCPROW_OWNER_PID, table.dwNumEntries as usize);
            rows.iter()
                .find(|r| u16::from_be((r.dwLocalPort & 0xffff) as u16) == port && (r.dwLocalAddr == u32::from_ne_bytes([127, 0, 0, 1]) || r.dwLocalAddr == 0))
                .map(|r| r.dwOwningPid)
        }
    }

    /// (total, available) physical memory in bytes.
    pub fn memory() -> (u64, u64) {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        unsafe {
            let mut m: MEMORYSTATUSEX = std::mem::zeroed();
            m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
            if GlobalMemoryStatusEx(&mut m) == 0 {
                return (0, 0);
            }
            (m.ullTotalPhys, m.ullAvailPhys)
        }
    }
}

// ---------- local model files ----------

#[derive(Debug, Clone, serde::Serialize)]
pub struct LocalModel {
    /// Part 1 for a split model.
    pub path: PathBuf,
    pub name: String,
    /// All parts together.
    pub size_bytes: u64,
    /// The part loaded into GPU memory (part 1); the rest of a split model is read from disk as needed.
    pub main_bytes: u64,
    pub parts: u32,
    pub mmproj: Option<PathBuf>,
    /// See `EngineSpec::stamp`.
    pub stamp: u64,
}

/// Size and modification time of a file, folded into one number.
pub fn file_stamp(meta: &std::fs::Metadata) -> u64 {
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos() as u64).unwrap_or(0);
    meta.len().wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ mtime
}

/// The image projector that belongs to the model `file` in `dir`, if one can be told apart: the only
/// projector next to the only model, else the projector whose name matches the model's name best.
fn pick_mmproj(dir: &Path, file: &str) -> Option<PathBuf> {
    let mut projectors = vec![];
    let mut models = 0;
    let mut names = vec![];
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        let low = n.to_ascii_lowercase();
        if !low.ends_with(".gguf") {
            continue;
        }
        if low.starts_with("mmproj") {
            projectors.push((e.path(), low));
        } else if split_name(&n).map_or(true, |(_, no, _)| no == 1) {
            models += 1;
            names.push(low);
        }
    }
    if projectors.len() == 1 && models == 1 {
        return projectors.pop().map(|p| p.0);
    }
    let model = file.to_ascii_lowercase();
    let score = |p: &str, m: &str| {
        let name = p.trim_start_matches("mmproj").trim_start_matches(['-', '_', '.']);
        name.chars().zip(m.chars()).take_while(|(a, b)| a == b).count()
    };
    let mut scored: Vec<(usize, PathBuf, String)> = projectors.into_iter().map(|(p, n)| (score(&n, &model), p, n)).collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0));
    match scored.as_slice() {
        // The best projector for this model, clearly, and no other model fits that projector as well.
        [(best, p, n), rest @ ..]
            if *best >= 8
                && rest.first().is_none_or(|r| r.0 < *best)
                && !names.iter().any(|m| *m != model && score(n, m) >= *best) =>
        {
            Some(p.clone())
        }
        _ => None,
    }
}

/// "X-00001-of-00002.gguf" → Some(("X", 1, 2)).
pub(crate) fn split_name(file: &str) -> Option<(&str, u32, u32)> {
    let stem = file.strip_suffix(".gguf")?;
    let (head, of) = stem.rsplit_once("-of-")?;
    let (base, no) = head.rsplit_once('-')?;
    if no.len() != 5 || of.len() != 5 {
        return None;
    }
    Some((base, no.parse().ok()?, of.parse().ok()?))
}

/// The id a model answers to: its file name without the split suffix and extension.
pub fn model_alias(path: &Path) -> String {
    let f = path.file_name().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default();
    match split_name(&f) {
        Some((base, _, _)) => base.to_string(),
        None => f.trim_end_matches(".gguf").to_string(),
    }
}

/// Describes one model file (part 1 of a split model, or a single file).
pub fn describe_model(path: &Path) -> Result<LocalModel> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(Error::msg("not a file"));
    }
    let file = path.file_name().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default();
    if !file.ends_with(".gguf") {
        return Err(Error::msg("only .gguf model files can be used"));
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    let (mut size, mut parts, mut stamp) = (meta.len(), 1u32, file_stamp(&meta));
    if let Some((base, no, of)) = split_name(&file) {
        if no != 1 {
            return Err(Error::msg("pick part 1 of a split model"));
        }
        parts = of;
        for n in 2..=of {
            let p = dir.join(format!("{base}-{n:05}-of-{of:05}.gguf"));
            // metadata() follows symlinks, as llama.cpp does.
            match std::fs::metadata(&p) {
                Ok(m) if m.is_file() => {
                    size += m.len();
                    stamp = stamp.rotate_left(7) ^ file_stamp(&m);
                }
                _ => return Err(Error::msg(format!("part {n} of {of} is missing: {}", p.display()))),
            }
        }
    }
    let mmproj = pick_mmproj(dir, &file);
    Ok(LocalModel { path: path.to_path_buf(), name: model_alias(path), size_bytes: size, main_bytes: meta.len(), parts, mmproj, stamp })
}

/// Every usable model under `dir` (a few levels deep), skipping image projectors and later split parts.
pub fn scan_models(dir: &Path) -> Vec<LocalModel> {
    let mut out = vec![];
    let mut stack = vec![(dir.to_path_buf(), 0u32)];
    while let Some((d, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if depth < 4 {
                    stack.push((p, depth + 1));
                }
                continue;
            }
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            if !n.ends_with(".gguf") || n.starts_with("mmproj") {
                continue;
            }
            if let Some((_, no, _)) = split_name(&e.file_name().to_string_lossy()) {
                if no != 1 {
                    continue;
                }
            }
            if let Ok(m) = describe_model(&p) {
                out.push(m);
            }
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

// ---------- GGUF metadata ----------

/// Reads one string value (e.g. `tokenizer.chat_template`) and, if asked, the tensor names from a GGUF
/// header without loading the model. Bounded: gives up past 64 MB of header or on any malformed length.
pub fn gguf_info(path: &Path, want: &str, want_tensors: bool) -> Option<GgufInfo> {
    use std::io::{BufReader, Read};
    const MAX_HEADER: u64 = 64 << 20;
    let f = std::fs::File::open(path).ok()?;
    let mut r = BufReader::with_capacity(1 << 20, f.take(MAX_HEADER));
    fn u32_(r: &mut impl Read) -> Option<u32> {
        let mut b = [0u8; 4];
        r.read_exact(&mut b).ok()?;
        Some(u32::from_le_bytes(b))
    }
    fn u64_(r: &mut impl Read) -> Option<u64> {
        let mut b = [0u8; 8];
        r.read_exact(&mut b).ok()?;
        Some(u64::from_le_bytes(b))
    }
    fn skip(r: &mut impl Read, n: u64) -> Option<()> {
        (std::io::copy(&mut r.take(n), &mut std::io::sink()).ok()? == n).then_some(())
    }
    fn string(r: &mut impl Read, keep: bool) -> Option<Option<String>> {
        let n = u64_(r)?;
        if n > (32 << 20) {
            return None;
        }
        if !keep {
            skip(r, n)?;
            return Some(None);
        }
        let mut b = vec![0u8; n as usize];
        r.read_exact(&mut b).ok()?;
        Some(Some(String::from_utf8_lossy(&b).into_owned()))
    }
    fn skip_value(r: &mut impl Read, ty: u32, depth: u8) -> Option<()> {
        match ty {
            0 | 1 | 7 => skip(r, 1),
            2 | 3 => skip(r, 2),
            4..=6 => skip(r, 4),
            10..=12 => skip(r, 8),
            8 => string(r, false).map(|_| ()),
            9 => {
                // Arrays of arrays exist in the format, but never deeply: refuse hostile nesting.
                if depth >= 3 {
                    return None;
                }
                let (ity, n) = (u32_(r)?, u64_(r)?);
                if n > (1 << 26) {
                    return None;
                }
                for _ in 0..n {
                    skip_value(r, ity, depth + 1)?;
                }
                Some(())
            }
            _ => None,
        }
    }
    let mut magic = [0u8; 4];
    r.read_exact(&mut magic).ok()?;
    if &magic != b"GGUF" {
        return None;
    }
    let _version = u32_(&mut r)?;
    let tensors = u64_(&mut r)?;
    let kvs = u64_(&mut r)?;
    let mut value = None;
    for _ in 0..kvs.min(1 << 20) {
        let key = string(&mut r, true)??;
        let ty = u32_(&mut r)?;
        if key == want && ty == 8 && value.is_none() {
            value = string(&mut r, true)?;
            if !want_tensors {
                return Some(GgufInfo { value, tensors: vec![] });
            }
            continue;
        }
        skip_value(&mut r, ty, 0)?;
    }
    let mut names = vec![];
    if want_tensors {
        for _ in 0..tensors.min(1 << 20) {
            let Some(Some(name)) = string(&mut r, true) else { break };
            let Some(nd) = u32_(&mut r) else { break };
            if nd > 8 || skip(&mut r, nd as u64 * 8 + 4 + 8).is_none() {
                break;
            }
            names.push(name);
        }
    }
    Some(GgufInfo { value, tensors: names })
}

pub struct GgufInfo {
    pub value: Option<String>,
    pub tensors: Vec<String>,
}

pub fn gguf_string(path: &Path, want: &str) -> Option<String> {
    gguf_info(path, want, false)?.value
}

/// True when the model carries a multi-token-prediction ("nextn") head, which llama.cpp can use to draft
/// tokens ahead (speculative decoding) at no extra download.
pub fn has_mtp(path: &Path) -> bool {
    gguf_info(path, "", true).is_some_and(|i| i.tensors.iter().any(|t| t.contains(".nextn.")))
}

/// The thinking levels a model's chat template accepts, and its default, e.g. (["low","high","xhigh"], "high").
pub fn template_efforts(template: &str) -> (Vec<String>, Option<String>) {
    if !template.contains("reasoning_effort") {
        return (vec![], None);
    }
    let list = regex::Regex::new(r"reasoning_effort\s+not\s+in\s+\(([^)]*)\)").ok().and_then(|re| re.captures(template).map(|c| c[1].to_string()));
    let mut efforts: Vec<String> = list
        .map(|l| l.split(',').map(|x| x.trim().trim_matches(|c| c == '\'' || c == '"').to_string()).filter(|x| !x.is_empty() && x != "off" && x != "none").collect())
        .unwrap_or_default();
    let rank = |e: &str| ["minimal", "low", "medium", "high", "xhigh", "max"].iter().position(|x| *x == e).unwrap_or(99);
    efforts.sort_by_key(|e| rank(e));
    efforts.dedup();
    let default = regex::Regex::new(r"reasoning_effort\s+if\s+reasoning_effort\s+is\s+not\s+none\s+else\s+'(\w+)'")
        .ok()
        .and_then(|re| re.captures(template).map(|c| c[1].to_string()))
        .filter(|d| efforts.contains(d));
    (efforts, default)
}

// ---------- auto-tune ----------

/// The best setup measured for one model on this computer.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct Tune {
    pub ctx: u32,
    pub mtp: bool,
    /// Measured generation speed with the chosen setup, and without the speed-ups.
    pub tps: f64,
    pub base_tps: f64,
    /// When, and on how much memory, it was measured (re-tune if the RAM changes).
    pub at: i64,
    pub ram: u64,
    /// The model file this was measured on (see `EngineSpec::stamp`).
    #[serde(default)]
    pub stamp: u64,
    /// Chosen prompt batch (0 = default) and the prompt-reading speeds (tokens/s) with it and with the default.
    #[serde(default)]
    pub ubatch: u32,
    #[serde(default)]
    pub prompt_tps: f64,
    #[serde(default)]
    pub base_prompt_tps: f64,
    /// Drafting from the chat's own text (see `EngineSpec::ngram`), and the speed of rewriting a file with and
    /// without it.
    #[serde(default)]
    pub ngram: bool,
    #[serde(default)]
    pub edit_tps: f64,
    #[serde(default)]
    pub base_edit_tps: f64,
    /// Tune format; an older one is still used, and Settings offers to measure again (see `TUNE_VERSION`).
    #[serde(default)]
    pub version: u32,
}

/// 2: prompt batch size measured too. 3: drafting from the chat's own text measured too.
pub const TUNE_VERSION: u32 = 3;

/// Generation and prompt-reading speed of one setup.
#[derive(Debug, Clone, Copy)]
pub struct Speed {
    pub gen: f64,
    pub prompt: f64,
    /// Writing speed while rewriting a file with one small change (what an edit of a whole file looks like).
    pub edit: f64,
}

/// A small source file (~700 tokens) and the request to write it out again with one rename.
fn edit_prompt() -> String {
    let mut s = String::from("Return this whole file unchanged except rename the function `total` to `cartTotal` everywhere. Output only the code.\n\n// cart helpers\n");
    for i in 0..14u32 {
        s.push_str(&format!("function item{i}(cart, sku) {{\n  const found = cart.items.find((x) => x.sku === sku && x.n === {i});\n  if (!found) return null;\n  return {{ ...found, price: found.price * {} }};\n}}\n\n", i + 1));
    }
    s.push_str("function total(cart) {\n  return cart.items.reduce((s, x) => s + x.price * x.qty, 0);\n}\nmodule.exports = { total };\n");
    s
}

/// A long prompt (~3,000 tokens) of varied text, read without the cache to time prompt reading.
fn long_prompt() -> String {
    let mut s = String::from("Summarise this order log in one sentence.\n");
    for i in 0..220u32 {
        s.push_str(&format!("order {i}: customer c{} bought {} items of sku-{} for {}.{:02} on 2026-{:02}-{:02}\n", i * 7 % 97, i % 9 + 1, i * 13 % 501, i * 37 % 900 + 10, i * 11 % 100, i % 12 + 1, i % 28 + 1));
    }
    s
}

const BENCH_PROMPT: &str = "Write a Python function that parses a CSV file of orders (id, customer, amount, date) and returns the total amount per customer per month, with type hints and a docstring. Code only.";

/// Generation and prompt-reading speed (tokens/s) of `spec`, on the shared engine so two models are never
/// loaded at once. The first request warms the model up; the second times generation, the third prompt reading,
/// the fourth rewriting a file.
pub async fn measure(engine: &Arc<Engine>, spec: &EngineSpec, cancel: &tokio_util::sync::CancellationToken) -> Result<Speed> {
    let (ep, _lease) = tokio::select! {
        r = engine.ensure(spec) => r?,
        _ = cancel.cancelled() => return Err(Error::msg("tuning stopped")),
    };
    // The benchmark overwrites the slot: never save it as a chat's cache.
    engine.slot_not_a_chat();
    let (mut best, mut prompt, mut edit) = (0.0f64, 0.0f64, 0.0f64);
    let long = long_prompt();
    let rewrite = edit_prompt();
    // The rewrite runs twice and the second counts: in real use the file is already in the chat (it was read
    // first), which is when drafting from the chat's own text pays off.
    for round in 0..5 {
        let body = serde_json::json!({
            "model": ep.model,
            "messages": [{"role": "user", "content": match round { 2 => long.as_str(), 3 | 4 => rewrite.as_str(), _ => BENCH_PROMPT }}],
            "max_tokens": match round { 0 => 32, 1 => 256, 2 => 1, _ => 400 },
            "temperature": 0,
            "reasoning_effort": "off",
            "cache_prompt": false,
        });
        let req = engine.http.post(format!("{}/chat/completions", ep.base_url)).bearer_auth(&ep.api_key).json(&body).timeout(Duration::from_secs(300)).send();
        let r = tokio::select! {
            r = req => r.map_err(|e| Error::msg(format!("benchmark request failed: {e}")))?,
            _ = cancel.cancelled() => return Err(Error::msg("tuning stopped")),
        };
        let v: serde_json::Value = tokio::select! {
            v = r.json() => v.map_err(|e| Error::msg(format!("benchmark answer unreadable: {e}")))?,
            _ = cancel.cancelled() => return Err(Error::msg("tuning stopped")),
        };
        if round == 1 {
            best = v.pointer("/timings/predicted_per_second").and_then(serde_json::Value::as_f64).unwrap_or(0.0);
        }
        if round == 2 {
            prompt = v.pointer("/timings/prompt_per_second").and_then(serde_json::Value::as_f64).unwrap_or(0.0);
        }
        if round == 4 {
            edit = v.pointer("/timings/predicted_per_second").and_then(serde_json::Value::as_f64).unwrap_or(0.0);
        }
    }
    if best <= 0.0 || prompt <= 0.0 {
        return Err(Error::msg("the engine reported no speed"));
    }
    Ok(Speed { gen: best, prompt, edit })
}

/// Measures the model plain and with each speed-up it supports, and keeps the fastest. A speed-up must win
/// by 5% to be kept, so noise never turns on something that does not help.
pub async fn auto_tune(engine: &Arc<Engine>, base: &EngineSpec, can_mtp: bool, cancel: &tokio_util::sync::CancellationToken) -> Result<Tune> {
    let plain = EngineSpec { mtp: false, ubatch: 0, ngram: false, ..base.clone() };
    let base_speed = measure(engine, &plain, cancel).await?;
    let (mut mtp, mut speed) = (false, base_speed);
    if can_mtp {
        let with = EngineSpec { mtp: true, ..plain.clone() };
        match measure(engine, &with, cancel).await {
            Ok(t) if t.gen > base_speed.gen * 1.05 => (mtp, speed) = (true, t),
            Ok(_) => {}
            Err(e) if cancel.is_cancelled() => return Err(e),
            Err(_) => {} // the speed-up failed to load: keep the plain setup
        }
    }
    // Bigger prompt batches read long chats and files faster on some GPUs; keep one only if it is clearly
    // faster at reading and costs no generation speed.
    let default_prompt = speed.prompt;
    let mut ubatch = 0;
    for ub in [1024u32, 2048] {
        let s = EngineSpec { mtp, ubatch: ub, ..plain.clone() };
        match measure(engine, &s, cancel).await {
            Ok(t) if t.prompt > speed.prompt * 1.05 && t.gen > speed.gen * 0.97 => {
                ubatch = ub;
                speed = t;
            }
            Ok(_) => {}
            Err(e) if cancel.is_cancelled() => return Err(e),
            Err(_) => {}
        }
    }
    // Drafting from the chat's own text: kept when rewriting a file is clearly faster and normal writing is not slower.
    let base_edit = speed.edit;
    let mut ngram = false;
    let s = EngineSpec { mtp, ubatch, ngram: true, ..plain.clone() };
    let tried = measure(engine, &s, cancel).await;
    if std::env::var_os("PHDESKAI_TUNE_LOG").is_some() {
        eprintln!("tune: before {speed:?}; with ngram {tried:?}");
    }
    match tried {
        // Kept when rewriting is much faster (measured on Glimmer: 100 vs 14 tokens/s). Drafting does not touch
        // prompt reading, and that number swings 20% between runs, so it is not part of the rule; normal writing
        // may lose a little (its own noise is about 10%).
        Ok(t) if t.edit > speed.edit * 1.5 && t.gen > speed.gen * 0.85 => {
            ngram = true;
            speed = Speed { edit: t.edit, gen: t.gen, ..speed };
        }
        Ok(_) => {}
        Err(e) if cancel.is_cancelled() => return Err(e),
        Err(_) => {}
    }
    Ok(Tune {
        ctx: base.ctx,
        mtp,
        ngram,
        edit_tps: speed.edit,
        base_edit_tps: base_edit,
        tps: speed.gen,
        base_tps: base_speed.gen,
        at: crate::now_ms(),
        ram: total_ram_bytes(),
        stamp: base.stamp,
        ubatch,
        prompt_tps: speed.prompt,
        base_prompt_tps: default_prompt,
        version: TUNE_VERSION,
    })
}

// ---------- sizing ----------

pub fn total_ram_bytes() -> u64 {
    #[cfg(target_os = "macos")]
    unsafe {
        let mut v: u64 = 0;
        let mut len = std::mem::size_of::<u64>();
        let name = b"hw.memsize\0";
        if libc::sysctlbyname(name.as_ptr() as *const _, &mut v as *mut u64 as *mut _, &mut len, std::ptr::null_mut(), 0) == 0 {
            return v;
        }
        0
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|s| s.lines().find(|l| l.starts_with("MemTotal:")).and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok()))
            .map(|kb| kb * 1024)
            .unwrap_or(0)
    }
    #[cfg(windows)]
    {
        win::memory().0
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        0
    }
}

/// Memory other apps are not using now: macOS's own "free" percentage (`memory_pressure`), Linux MemAvailable.
pub fn available_ram_bytes() -> u64 {
    #[cfg(target_os = "macos")]
    unsafe {
        let mut v: i32 = 0;
        let mut len = std::mem::size_of::<i32>();
        let name = b"kern.memorystatus_level\0";
        if libc::sysctlbyname(name.as_ptr() as *const _, &mut v as *mut i32 as *mut _, &mut len, std::ptr::null_mut(), 0) == 0 && (1..=100).contains(&v) {
            return total_ram_bytes() / 100 * v as u64;
        }
        0
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|s| s.lines().find(|l| l.starts_with("MemAvailable:")).and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok()))
            .map(|kb| kb * 1024)
            .unwrap_or(0)
    }
    #[cfg(windows)]
    {
        win::memory().1
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        0
    }
}

/// The automatic context, lowered (halved, never under 32K… or 8K for tiny Macs) until the model, its KV cache
/// and 1.5 GB of breathing room fit in what is free right now. Per token ~40 KB with the 8-bit cache, ~80 KB
/// without (measured on Qwen4-35B-A3B; most models need less). 0 available = unknown: the size stays.
pub fn fit_ctx(max: u32, main_bytes: u64, available: u64, kv_q8: bool) -> u32 {
    const GB: u64 = 1 << 30;
    if available == 0 {
        return max;
    }
    let per_token: u64 = if kv_q8 { 40 << 10 } else { 80 << 10 };
    let floor = max.min(32768);
    let mut ctx = max;
    while ctx > floor && available < main_bytes + ctx as u64 * per_token + GB * 3 / 2 {
        ctx /= 2;
    }
    ctx.max(floor)
}

/// A context size that leaves the system room to breathe: what is left after the model's GPU part and
/// ~4 GB for macOS and other apps decides it.
pub fn auto_ctx(ram: u64, model_main_bytes: u64) -> u32 {
    const GB: u64 = 1 << 30;
    if ram == 0 {
        return 16384;
    }
    // Sized for the 8-bit KV cache (half the memory per token): twice what the same memory held before.
    let left = ram.saturating_sub(model_main_bytes).saturating_sub(4 * GB);
    let by_tier = match left {
        x if x < GB => 8192,
        x if x < 2 * GB => 16384,
        x if x < 4 * GB => 32768,
        x if x < 8 * GB => 65536,
        x if x < 16 * GB => 131072,
        _ => 262144,
    };
    // A small model needs little memory per token (a 1.5B model ~7 KB at 8 bits, the 35B Qwen4 ~38 KB), so on a
    // small computer it still gets the 32K a project chat needs (its tools alone are ~9K tokens). Rough, generous
    // estimate: 6 KB per token per GB of model, from what is left or an eighth of the RAM, whichever is more.
    let per_token = (model_main_bytes / GB).max(1) * (6 << 10);
    let budget = left.max(ram / 8);
    if model_main_bytes > ram / 2 {
        return by_tier; // a big model for this computer: keep the careful size
    }
    let by_size = [32768u32, 16384].into_iter().find(|&c| c as u64 * per_token <= budget).unwrap_or(8192);
    by_tier.max(by_size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kv_cache_keeps_newest_within_limits() {
        let d = tempfile::tempdir().unwrap();
        for (i, n) in ["a", "b", "c", "d"].iter().enumerate() {
            let p = d.path().join(format!("{n}.bin"));
            std::fs::write(&p, vec![0u8; 100]).unwrap();
            let t = std::time::SystemTime::now() - Duration::from_secs(100 - i as u64 * 10);
            std::fs::OpenOptions::new().append(true).open(&p).unwrap().set_modified(t).unwrap();
        }
        std::fs::write(d.path().join("keep.txt"), b"x").unwrap();
        prune_kv(d.path(), 250, 10); // room for two
        let mut left: Vec<String> = std::fs::read_dir(d.path()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, vec!["c.bin", "d.bin", "keep.txt"]);
        prune_kv(d.path(), 1 << 20, 1);
        assert!(!d.path().join("c.bin").exists() && d.path().join("d.bin").exists());
    }

    #[test]
    fn kv_names_refuse_odd_chat_ids() {
        assert_eq!(Engine::kv_name(0xab, "abc123").as_deref(), Some("00000000000000ab-abc123.bin"));
        assert!(Engine::kv_name(1, "../x").is_none());
        assert!(Engine::kv_name(1, "").is_none());
        assert!(Engine::kv_name(1, "a/b").is_none());
    }

    #[test]
    fn split_names() {
        assert_eq!(split_name("Q-IQ3_XXS-00001-of-00002.gguf"), Some(("Q-IQ3_XXS", 1, 2)));
        assert_eq!(split_name("model.gguf"), None);
        assert_eq!(model_alias(Path::new("/m/Q-IQ3_XXS-00001-of-00002.gguf")), "Q-IQ3_XXS");
        assert_eq!(model_alias(Path::new("/m/small.gguf")), "small");
    }

    #[test]
    fn scan_finds_split_models_and_skips_projectors() {
        let d = tempfile::tempdir().unwrap();
        let sub = d.path().join("org/repo");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("M-00001-of-00002.gguf"), vec![0u8; 10]).unwrap();
        std::fs::write(sub.join("M-00002-of-00002.gguf"), vec![0u8; 30]).unwrap();
        std::fs::write(sub.join("mmproj-M-BF16.gguf"), b"x").unwrap();
        std::fs::write(d.path().join("Lonely-00001-of-00003.gguf"), b"x").unwrap(); // parts 2, 3 missing
        let found = scan_models(d.path());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].name, "M");
        assert_eq!(found[0].size_bytes, 40);
        assert_eq!(found[0].main_bytes, 10);
        assert!(found[0].mmproj.is_some());
    }

    #[test]
    fn projector_matches_its_model() {
        let d = tempfile::tempdir().unwrap();
        for f in ["Qwen4-35B-A3B-Q4-00001-of-00001.gguf", "Gemma-9B-Q4.gguf", "mmproj-Qwen4-35B-A3B-BF16.gguf", "mmproj-Gemma-9B-F16.gguf"] {
            std::fs::write(d.path().join(f), b"x").unwrap();
        }
        let q = pick_mmproj(d.path(), "Qwen4-35B-A3B-Q4-00001-of-00001.gguf").unwrap();
        assert!(q.ends_with("mmproj-Qwen4-35B-A3B-BF16.gguf"), "{q:?}");
        let g = pick_mmproj(d.path(), "Gemma-9B-Q4.gguf").unwrap();
        assert!(g.ends_with("mmproj-Gemma-9B-F16.gguf"), "{g:?}");
        // a projector that matches nothing is not guessed
        let e = tempfile::tempdir().unwrap();
        for f in ["A.gguf", "B.gguf", "mmproj-Other.gguf"] {
            std::fs::write(e.path().join(f), b"x").unwrap();
        }
        assert_eq!(pick_mmproj(e.path(), "A.gguf"), None);
        // two models sharing a long prefix, one projector: neither can tell it is theirs
        let f = tempfile::tempdir().unwrap();
        for x in ["Qwen4-35B-A3B-Q4.gguf", "Qwen4-35B-A3B-Q8.gguf", "mmproj-Qwen4-35B-A3B-F16.gguf"] {
            std::fs::write(f.path().join(x), b"x").unwrap();
        }
        assert_eq!(pick_mmproj(f.path(), "Qwen4-35B-A3B-Q4.gguf"), None);
    }

    #[test]
    fn hostile_nested_arrays_are_refused() {
        let mut b = b"GGUF".to_vec();
        b.extend(3u32.to_le_bytes());
        b.extend(0u64.to_le_bytes());
        b.extend(1u64.to_le_bytes());
        b.extend(1u64.to_le_bytes());
        b.extend(b"k");
        b.extend(9u32.to_le_bytes());
        for _ in 0..100_000 {
            b.extend(9u32.to_le_bytes());
            b.extend(1u64.to_le_bytes());
        }
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("evil.gguf");
        std::fs::write(&p, &b).unwrap();
        assert!(gguf_string(&p, "tokenizer.chat_template").is_none());
    }

    #[test]
    fn context_follows_free_memory() {
        const GB: u64 = 1 << 30;
        assert_eq!(auto_ctx(24 * GB, 15 * GB), 65536); // this Mac + the Qwen4 IQ3_XXS (8-bit cache)
        assert_eq!(auto_ctx(16 * GB, 15 * GB), 8192); // a big model for this computer: careful size
        assert_eq!(auto_ctx(4 * GB, GB + GB / 10), 32768); // a small VM + a 1.5B model: room for project chats
        assert_eq!(auto_ctx(2 * GB, 8 * GB), 8192); // nothing fits: stay small
        assert_eq!(auto_ctx(64 * GB, 15 * GB), 262144);
        // At start: 64K when the Mac is idle (measured: 83% of 24 GB free), 32K when other apps hold the memory.
        assert_eq!(fit_ctx(65536, 15_500_000_000, 24 * GB * 83 / 100, true), 65536);
        assert_eq!(fit_ctx(65536, 15_500_000_000, 24 * GB * 70 / 100, true), 32768);
        assert_eq!(fit_ctx(65536, 15_500_000_000, 0, true), 65536);
        assert_eq!(fit_ctx(8192, 15_500_000_000, GB, true), 8192);
    }

    /// A fake "server" that ignores its arguments, so the guard and stop logic can be tested without a model.
    #[cfg(unix)]
    #[tokio::test]
    async fn guard_stops_the_server_when_the_pipe_closes() {
        let d = tempfile::tempdir().unwrap();
        let fake = d.path().join("srv");
        let marker = d.path().join("pid");
        std::fs::write(&fake, format!("#!/bin/sh\necho $$ > '{}'\nexec sleep 300\n", marker.display())).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut cmd = guard_command(&fake, &["-m".into(), "x".into()]);
        cmd.stdin(std::process::Stdio::piped()).kill_on_drop(true);
        let mut child = cmd.spawn().unwrap();
        let pipe = child.stdin.take();
        let mut pid = 0;
        for _ in 0..50 {
            if let Ok(s) = std::fs::read_to_string(&marker) {
                if let Ok(p) = s.trim().parse::<i32>() {
                    pid = p;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(pid > 0, "server never started");
        assert_eq!(unsafe { libc::kill(pid, 0) }, 0, "server should be running");
        drop(pipe);
        tokio::time::timeout(Duration::from_secs(5), child.wait()).await.expect("guard did not exit").unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "server still alive after the pipe closed");
    }
}

#[cfg(test)]
mod gguf_tests {
    use super::*;

    fn kv_str(out: &mut Vec<u8>, k: &str, v: &str) {
        out.extend((k.len() as u64).to_le_bytes());
        out.extend(k.as_bytes());
        out.extend(8u32.to_le_bytes());
        out.extend((v.len() as u64).to_le_bytes());
        out.extend(v.as_bytes());
    }

    #[test]
    fn reads_the_chat_template_past_other_keys() {
        let mut b = b"GGUF".to_vec();
        b.extend(3u32.to_le_bytes());
        b.extend(0u64.to_le_bytes());
        b.extend(3u64.to_le_bytes());
        kv_str(&mut b, "general.architecture", "qwen4exp");
        // an array of strings, like the vocabulary
        b.extend(16u64.to_le_bytes());
        b.extend(b"tokenizer.tokens");
        b.extend(9u32.to_le_bytes());
        b.extend(8u32.to_le_bytes());
        b.extend(2u64.to_le_bytes());
        for t in ["a", "bc"] {
            b.extend((t.len() as u64).to_le_bytes());
            b.extend(t.as_bytes());
        }
        kv_str(&mut b, "tokenizer.chat_template", "{{ x }}");
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("m.gguf");
        std::fs::write(&p, &b).unwrap();
        assert_eq!(gguf_string(&p, "tokenizer.chat_template").as_deref(), Some("{{ x }}"));
        assert_eq!(gguf_string(&p, "missing"), None);
    }

    #[test]
    fn efforts_from_template() {
        let t = "{%- if reasoning_effort is not none and reasoning_effort not in ('xhigh', 'high', 'low', 'off') -%}{%- set e = reasoning_effort if reasoning_effort is not none else 'high' -%}";
        let (e, d) = template_efforts(t);
        assert_eq!(e, vec!["low", "high", "xhigh"]);
        assert_eq!(d.as_deref(), Some("high"));
        assert_eq!(template_efforts("plain template"), (vec![], None));
    }
}
