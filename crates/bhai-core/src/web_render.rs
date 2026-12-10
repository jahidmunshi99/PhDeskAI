//! Renders JavaScript-built web pages in the user's installed Chrome (headless), for `web_fetch`'s fallback and
//! for page screenshots.
//!
//! Safety design:
//! - A fresh temporary profile for every page (never the user's profile or cookies), deleted afterwards. The
//!   browser runs in its own process group and the whole group is killed at the end, on every path (errors,
//!   time-out, cancel, panic) through a guard.
//! - Chrome is driven over `--remote-debugging-pipe` (file descriptors 3 and 4): no debugging port is ever open.
//! - Chrome has NO network of its own. Its proxy is a local socket owned by this call that closes every
//!   connection, and loopback is not exempt (`<-loopback>`). Every http(s) request the page makes is paused by
//!   the DevTools Fetch domain and answered by BHAI itself: the address is checked with `web::check_url`, the
//!   host resolved here, EVERY address must pass `web::public_ip`, and the request goes over a connection pinned
//!   to the checked address. So a DNS answer cannot change between the check and the connection (no rebinding
//!   gap), and anything Fetch does not pause (WebSockets, preconnects, workers we failed to attach…) hits the dead
//!   proxy and fails: closed by default. Redirects are answered as 3xx; Chrome follows them with a new request,
//!   which is checked again. WebRTC is limited to proxied UDP (= none) and QUIC is off.
//! - Caps: 400 requests, 30 MB of response bodies in all, 3 MB of HTML, a total time limit.
//! - Downloads are denied, JavaScript dialogs dismissed. The page text is UNTRUSTED: frame it like `web_fetch`
//!   (`as_page` + `web::page_for_model`). Title and address come from the browser, not from page JavaScript, and
//!   the HTML is read in an isolated world, so page scripts cannot tamper with how it is read (only with what the
//!   page shows, which is untrusted anyway).
//! - Remaining gap (documented, not closed): Chrome may still look up host names for its own purposes (the
//!   lookup itself, not a connection); `--dns-prefetch-disable` and the proxy reduce this.

use crate::web;
use crate::{Error, Result};
use serde_json::{json, Value};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// HTML kept from the rendered page at most.
pub const MAX_HTML: usize = 3 << 20;
/// Total response bytes one page may load.
pub const MAX_TOTAL_BYTES: u64 = 30 << 20;
/// Bytes of one response at most.
const MAX_RESPONSE: u64 = 15 << 20;
/// Requests one page may make.
pub const MAX_REQUESTS: u32 = 400;
/// Full-page screenshots are cut at this height (CSS pixels).
pub const MAX_SHOT_HEIGHT: u32 = 6000;
/// A single DevTools message larger than this ends the session (a screenshot is well below it).
const MAX_MESSAGE: usize = 64 << 20;
const PROFILE_PREFIX: &str = "bhai-chrome-";

/// Where Chrome (or a Chromium-based browser) is installed. macOS only for now.
pub fn find_chrome() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    const APPS: &[(&str, &str)] = &[
        ("Google Chrome.app", "Google Chrome"),
        ("Chromium.app", "Chromium"),
        ("Brave Browser.app", "Brave Browser"),
        ("Microsoft Edge.app", "Microsoft Edge"),
    ];
    let home = std::env::var_os("HOME").map(PathBuf::from);
    for (app, bin) in APPS {
        let mut roots = vec![PathBuf::from("/Applications")];
        if let Some(h) = &home {
            roots.push(h.join("Applications"));
        }
        for root in roots {
            let p = root.join(app).join("Contents/MacOS").join(bin);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct Opts {
    pub screenshot: bool,
    pub width: u32,
    pub height: u32,
    /// Screenshot the whole page (cut at `MAX_SHOT_HEIGHT`) instead of the first screen.
    pub full_page: bool,
    /// Everything (start, load, reading, screenshot) ends after this.
    pub timeout: Duration,
    /// Extra wait after the load event, for scripts that build the page late.
    pub settle: Duration,
    /// Folder for the temporary browser profiles (each call makes and removes its own sub-folder).
    pub tmp_base: PathBuf,
    /// Test only: an origin on this computer that is allowed anyway (to serve test pages from 127.0.0.1).
    #[cfg(test)]
    pub allow_local_origin: Option<String>,
    /// Test only: a second origin on this computer that is treated like another public site (not the approved one).
    #[cfg(test)]
    pub allow_local_other: Option<String>,
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            screenshot: false,
            width: 1280,
            height: 800,
            full_page: false,
            timeout: Duration::from_secs(25),
            settle: Duration::from_millis(1500),
            tmp_base: std::env::temp_dir().join("bhai-render"),
            #[cfg(test)]
            allow_local_origin: None,
            #[cfg(test)]
            allow_local_other: None,
        }
    }
}

/// Request counts of one render.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stats {
    /// Requests answered (fetched by BHAI for the page).
    pub allowed: u32,
    /// Requests refused (address rules, caps) or failed.
    pub blocked: u32,
    /// Response body bytes loaded.
    pub bytes: u64,
}

#[derive(Debug, Clone)]
pub struct Rendered {
    pub final_url: String,
    pub title: String,
    /// The rendered DOM as HTML, at most `MAX_HTML` bytes.
    pub html: String,
    pub html_cut: bool,
    pub screenshot_png: Option<Vec<u8>>,
    pub stats: Stats,
}

// ---------------------------------------------------------------------------------------------------------
// Pure decisions

/// What to do with one request the page makes.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Never touches the network (data:, blob:, about:blank) — let Chrome handle it.
    Local,
    /// Fetch it over the network, from these checked addresses.
    Network(reqwest::Url),
}

/// The scheme/address part of the rules (before any name lookup). `Ok(None)` = a local-only scheme.
pub fn check_request_url(url: &str, top_level: bool) -> Result<Option<reqwest::Url>> {
    let lower = url.trim_start().to_ascii_lowercase();
    let scheme = lower.split(':').next().unwrap_or("");
    match scheme {
        "http" | "https" => web::check_url(url).map(Some),
        "data" | "blob" if !top_level => Ok(None),
        "about" if !top_level || lower == "about:blank" => {
            if lower == "about:blank" || lower == "about:srcdoc" {
                Ok(None)
            } else {
                Err(Error::msg("only about:blank is allowed"))
            }
        }
        _ => Err(Error::msg(format!("{} addresses are not opened", if scheme.is_empty() { "these" } else { scheme }))),
    }
}

/// Every resolved address must be public; an empty set or a mix of public and private is refused.
pub fn check_addresses(host: &str, ips: &[IpAddr]) -> Result<()> {
    if ips.is_empty() {
        return Err(Error::msg(format!("{host}: not found")));
    }
    if let Some(bad) = ips.iter().find(|ip| !web::public_ip(**ip)) {
        return Err(Error::msg(format!("{host} points to a local or private address ({bad}); only the public internet is read")));
    }
    Ok(())
}

/// The whole decision for one request, given the addresses its host resolved to.
pub fn decide(url: &str, resolved: &[IpAddr], top_level: bool) -> Result<Verdict> {
    match check_request_url(url, top_level)? {
        None => Ok(Verdict::Local),
        Some(u) => {
            check_addresses(u.host_str().unwrap_or(""), resolved)?;
            Ok(Verdict::Network(u))
        }
    }
}

/// May the page itself (the top-level document) go to `next`? Only on the approved site, or the same host moving
/// from plain http to https (the rule web_fetch uses for redirects). Another site needs its own approval.
pub fn top_level_allowed(approved: &reqwest::Url, next: &reqwest::Url) -> bool {
    if web::origin(next) == web::origin(approved) {
        return true;
    }
    approved.scheme() == "http"
        && approved.port_or_known_default() == Some(80)
        && next.scheme() == "https"
        && next.port_or_known_default() == Some(443)
        && approved.host_str().is_some()
        && approved.host_str() == next.host_str()
}

/// Only reading requests leave the browser: a "read this page" approval never lets page scripts send or change data.
pub fn method_allowed(method: &str) -> bool {
    matches!(method, "GET" | "HEAD")
}

/// The error a render ends with when the page tries to move to a site the user has not approved.
pub fn moved_error(next: &str) -> Error {
    let shown: String = next.chars().take(2000).collect();
    Error::msg(format!("this page moved to another site: {} - read that address instead (it needs its own approval)", crate::browser::defang(&shown)))
}

/// web_fetch's fallback test: very little visible text while the HTML looks like a JavaScript app.
pub fn needs_render(html: &str, text: &str) -> bool {
    let visible: usize = text.split_whitespace().map(|w| w.chars().count()).sum();
    if visible >= 200 {
        return false;
    }
    let cut = html.len().min(2 << 20);
    let mut end = cut;
    while !html.is_char_boundary(end) {
        end -= 1;
    }
    let l = html[..end].to_ascii_lowercase();
    let compact: String = l.chars().filter(|c| !c.is_whitespace()).collect();
    let app_root = ["id=\"root\"", "id='root'", "id=root", "id=\"app\"", "id='app'", "id=app", "id=\"__next\"", "id='__next'", "id=\"__nuxt\"", "id=\"svelte\"", "data-reactroot", "ng-version", "ng-app"]
        .iter()
        .any(|m| compact.contains(m));
    let noscript_js = l.contains("<noscript") && l.contains("javascript");
    let enable_js = l.contains("enable javascript") || l.contains("javascript is required") || l.contains("requires javascript") || l.contains("javascript to run");
    l.contains("<script") || app_root || noscript_js || enable_js
}

/// Title, plain text and links of a rendered page (the final address is the base for relative links).
pub fn text_for_model(r: &Rendered) -> (String, String, Vec<(String, String)>) {
    let base = reqwest::Url::parse(&r.final_url).unwrap_or_else(|_| reqwest::Url::parse("about:blank").expect("static url"));
    let (title, text, links) = web::html_to_text(&r.html, &base);
    let title = if r.title.trim().is_empty() { title } else { r.title.trim().chars().take(500).collect() };
    (title, text, links)
}

/// The rendered page as a `web::Page`, to show it with `web::page_for_model` (untrusted framing).
pub fn as_page(r: &Rendered) -> web::Page {
    let (title, mut text, links) = text_for_model(r);
    if text.chars().count() > 200_000 {
        text = text.chars().take(200_000).collect();
    }
    web::Page { url: r.final_url.clone(), title, text, links, cut: r.html_cut, needs_js: false }
}

// ---------------------------------------------------------------------------------------------------------
// DevTools pipe framing: JSON messages, each ended by a NUL byte.

pub fn encode_message(v: &Value) -> Vec<u8> {
    // serde_json escapes U+0000 inside strings, so the text itself never holds a NUL byte.
    let mut b = serde_json::to_vec(v).unwrap_or_default();
    b.push(0);
    b
}

/// Splits a byte stream into messages; keeps a partial message until its NUL arrives.
#[derive(Default)]
pub struct Framer {
    buf: Vec<u8>,
}

impl Framer {
    /// Adds bytes; returns the complete messages they finished. Errors when one message is too large.
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        let mut rest = data;
        while let Some(i) = rest.iter().position(|b| *b == 0) {
            self.buf.extend_from_slice(&rest[..i]);
            if self.buf.len() > MAX_MESSAGE {
                return Err(Error::msg("the browser sent a message that is too large"));
            }
            out.push(std::mem::take(&mut self.buf));
            rest = &rest[i + 1..];
        }
        self.buf.extend_from_slice(rest);
        if self.buf.len() > MAX_MESSAGE {
            return Err(Error::msg("the browser sent a message that is too large"));
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------------------------------------
// Profile folder

/// The temporary profile folder may be removed only if it is a direct child of `base` with our prefix and a real
/// folder (not a link).
pub fn may_remove_profile(base: &Path, dir: &Path) -> bool {
    let Some(name) = dir.file_name().and_then(|n| n.to_str()) else { return false };
    if !name.starts_with(PROFILE_PREFIX) || name.len() <= PROFILE_PREFIX.len() || name.contains('/') {
        return false;
    }
    if dir.parent() != Some(base) {
        return false;
    }
    if dir.components().any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::CurDir)) {
        return false;
    }
    match std::fs::symlink_metadata(dir) {
        Ok(m) => m.is_dir() && !m.file_type().is_symlink(),
        Err(_) => false,
    }
}

fn remove_profile(base: &Path, dir: &Path) -> bool {
    if !may_remove_profile(base, dir) {
        return !dir.exists();
    }
    // std's remove_dir_all does not follow links inside the folder.
    std::fs::remove_dir_all(dir).is_ok() || !dir.exists()
}

// ---------------------------------------------------------------------------------------------------------
// Rendering (macOS / Unix)

#[cfg(unix)]
pub use imp::render;

#[cfg(not(unix))]
pub async fn render(_chrome: &Path, _url: &str, _opts: Opts, _cancel: &tokio_util::sync::CancellationToken) -> Result<Rendered> {
    Err(Error::msg("page rendering is not available on this system yet"))
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::collections::HashMap;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::{mpsc, oneshot, watch};
    use tokio_util::sync::CancellationToken;

    type Event = (String, Value, Option<String>);

    /// One DevTools connection over the pipe.
    struct Cdp {
        next: AtomicU64,
        pending: Mutex<HashMap<u64, oneshot::Sender<std::result::Result<Value, String>>>>,
        out: mpsc::UnboundedSender<Vec<u8>>,
        closed: AtomicBool,
    }

    impl Cdp {
        async fn call(&self, method: &str, params: Value, session: Option<&str>) -> Result<Value> {
            if self.closed.load(Ordering::SeqCst) {
                return Err(Error::msg("the browser closed"));
            }
            let id = self.next.fetch_add(1, Ordering::SeqCst);
            let (tx, rx) = oneshot::channel();
            self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
            let mut msg = json!({"id": id, "method": method, "params": params});
            if let Some(s) = session {
                msg["sessionId"] = json!(s);
            }
            if self.out.send(encode_message(&msg)).is_err() {
                self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                return Err(Error::msg("the browser closed"));
            }
            match tokio::time::timeout(Duration::from_secs(20), rx).await {
                Ok(Ok(Ok(v))) => Ok(v),
                Ok(Ok(Err(e))) => Err(Error::msg(format!("{method}: {e}"))),
                Ok(Err(_)) => Err(Error::msg("the browser closed")),
                Err(_) => {
                    self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                    Err(Error::msg(format!("the browser did not answer ({method})")))
                }
            }
        }

        fn dispatch(&self, msg: &[u8], events: &mpsc::UnboundedSender<Event>) {
            let Ok(v) = serde_json::from_slice::<Value>(msg) else { return };
            if let Some(id) = v.get("id").and_then(Value::as_u64) {
                let tx = self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                if let Some(tx) = tx {
                    let r = match v.get("error") {
                        Some(e) => Err(e.get("message").and_then(Value::as_str).unwrap_or("error").chars().take(300).collect()),
                        None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                    };
                    let _ = tx.send(r);
                }
            } else if let Some(m) = v.get("method").and_then(Value::as_str) {
                let session = v.get("sessionId").and_then(Value::as_str).map(str::to_string);
                let _ = events.send((m.to_string(), v.get("params").cloned().unwrap_or(Value::Null), session));
            }
        }

        fn close(&self) {
            self.closed.store(true, Ordering::SeqCst);
            self.pending.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
    }

    /// Everything one render started; dropping it kills the browser group and removes the profile.
    struct Launch {
        child: Option<tokio::process::Child>,
        pgid: i32,
        base: PathBuf,
        profile: PathBuf,
        tasks: Vec<tokio::task::AbortHandle>,
        done: bool,
    }

    impl Launch {
        fn kill_now(&mut self) {
            for t in &self.tasks {
                t.abort();
            }
            if self.pgid > 1 {
                // SAFETY: plain syscall on the process group this call created (Chrome is its leader).
                unsafe {
                    libc::killpg(self.pgid, libc::SIGKILL);
                }
            }
            if let Some(c) = self.child.as_mut() {
                let _ = c.start_kill();
            }
            sweep(&self.profile);
        }

        async fn finish(mut self) {
            self.kill_now();
            if let Some(mut c) = self.child.take() {
                let _ = tokio::time::timeout(Duration::from_secs(5), c.wait()).await;
            }
            // Helpers are reaped by launchd once the browser is gone; wait until the group is empty.
            for _ in 0..30 {
                // SAFETY: signal 0 only checks whether the group still exists.
                if unsafe { libc::killpg(self.pgid, 0) } != 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            sweep(&self.profile);
            for _ in 0..30 {
                if remove_profile(&self.base, &self.profile) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            self.done = true;
        }
    }

    impl Drop for Launch {
        fn drop(&mut self) {
            if self.done {
                return;
            }
            self.kill_now();
            drop(self.child.take()); // kill_on_drop; tokio reaps it
            let (base, profile) = (self.base.clone(), self.profile.clone());
            // Cannot wait here (maybe inside the runtime): retry the removal on a short-lived thread.
            let _ = std::thread::Builder::new().name("bhai-render-cleanup".into()).spawn(move || {
                for _ in 0..50 {
                    std::thread::sleep(Duration::from_millis(100));
                    if remove_profile(&base, &profile) {
                        break;
                    }
                }
            });
        }
    }

    /// Kills any process still running with this exact (random, unique) profile path in its command line —
    /// helpers that left the process group. Never matches by program name.
    fn sweep(profile: &Path) {
        let needle = profile.to_string_lossy().to_string();
        if needle.len() < 20 || !needle.contains(PROFILE_PREFIX) {
            return;
        }
        let Ok(out) = std::process::Command::new("/bin/ps").args(["-axww", "-o", "pid=", "-o", "command="]).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output() else {
            return;
        };
        let me = std::process::id() as i32;
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if !line.contains(&needle) {
                continue;
            }
            let pid: i32 = line.split_whitespace().next().and_then(|p| p.parse().ok()).unwrap_or(0);
            if pid > 1 && pid != me {
                // SAFETY: plain syscall; the pid's command line holds our unique profile path.
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
        }
    }

    /// A pipe whose two ends are close-on-exec and numbered 10 or above (so dup2 onto 3/4 cannot clash).
    fn pipe_high() -> std::io::Result<(OwnedFd, OwnedFd)> {
        let mut fds = [0i32; 2];
        // SAFETY: fds is a valid 2-element buffer.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: both fds were just returned by pipe() and are owned here.
        let (r, w) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        let high = |fd: &OwnedFd| -> std::io::Result<OwnedFd> {
            // SAFETY: F_DUPFD_CLOEXEC on a valid fd returns a new fd we own.
            let n = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10) };
            if n < 0 {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: n is a fresh fd from fcntl.
            Ok(unsafe { OwnedFd::from_raw_fd(n) })
        };
        Ok((high(&r)?, high(&w)?))
    }

    fn mk_profile(base: &Path) -> Result<PathBuf> {
        crate::store::make_private_dir(base)?;
        let dir = base.join(format!("{PROFILE_PREFIX}{}", crate::new_id()));
        let mut b = std::fs::DirBuilder::new();
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(&dir)?; // fails if anything already sits there
        Ok(dir)
    }

    /// Shared state of one render.
    struct State {
        cdp: Arc<Cdp>,
        requests: AtomicU32,
        allowed: AtomicU32,
        blocked: AtomicU32,
        bytes: AtomicU64,
        over: AtomicBool,
        main_frame: Mutex<String>,
        main_session: String,
        main_block: Mutex<Option<String>>,
        /// The site the user approved (the first address); the page itself may not leave it.
        approved: reqwest::Url,
        /// Set when the page tried to move to another site: the address it wanted.
        moved: Mutex<Option<String>>,
        clients: tokio::sync::Mutex<HashMap<String, std::result::Result<reqwest::Client, String>>>,
        #[cfg(test)]
        allow_local_origin: Vec<String>,
    }

    pub async fn render(chrome: &Path, url: &str, opts: Opts, cancel: &CancellationToken) -> Result<Rendered> {
        // The first address is checked (and looked up) before the browser even starts.
        let first = {
            #[cfg(test)]
            let local: Vec<String> = opts.allow_local_origin.iter().cloned().collect();
            #[cfg(not(test))]
            let local: Vec<String> = Vec::new();
            match local_allowed(&local, url) {
                Some(u) => u,
                None => {
                    let u = check_request_url(url, true)?.ok_or_else(|| Error::msg("only http and https pages can be rendered"))?;
                    let ips = lookup(&u).await?;
                    check_addresses(u.host_str().unwrap_or(""), &ips)?;
                    u
                }
            }
        };
        if !chrome.is_file() {
            return Err(Error::msg("Google Chrome was not found"));
        }
        if cancel.is_cancelled() {
            return Err(Error::msg("stopped"));
        }
        let width = opts.width.clamp(200, 4000);
        let height = opts.height.clamp(200, 4000);
        let profile = mk_profile(&opts.tmp_base)?;
        let mut launch = Launch { child: None, pgid: 0, base: opts.tmp_base.clone(), profile: profile.clone(), tasks: Vec::new(), done: false };

        let result = async {
            // The dead proxy: owned by us, so no other program can listen there; every connection is closed at once.
            let dead = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let dead_port = dead.local_addr()?.port();
            launch.tasks.push(
                tokio::spawn(async move {
                    while let Ok((s, _)) = dead.accept().await {
                        drop(s);
                    }
                })
                .abort_handle(),
            );

            let (to_chrome_r, to_chrome_w) = pipe_high()?;
            let (from_chrome_r, from_chrome_w) = pipe_high()?;
            let (cr, cw) = (to_chrome_r.as_raw_fd(), from_chrome_w.as_raw_fd());
            let mut cmd = tokio::process::Command::new(chrome);
            cmd.args([
                "--headless=new",
                "--remote-debugging-pipe",
                &format!("--user-data-dir={}", profile.display()),
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-extensions",
                "--disable-sync",
                "--disable-background-networking",
                "--disable-component-update",
                "--disable-default-apps",
                "--disable-client-side-phishing-detection",
                "--disable-domain-reliability",
                "--disable-breakpad",
                "--no-pings",
                "--dns-prefetch-disable",
                "--disable-quic",
                "--mute-audio",
                "--hide-scrollbars",
                "--use-mock-keychain",
                "--password-store=basic",
                "--metrics-recording-only",
                "--disable-features=Translate,MediaRouter,OptimizationHints,AutofillServerCommunication,InterestFeedContentSuggestions",
                "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
                &format!("--proxy-server=http://127.0.0.1:{dead_port}"),
                "--proxy-bypass-list=<-loopback>",
                &format!("--window-size={width},{height}"),
                "about:blank",
            ]);
            cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
            cmd.env_remove("CHROME_DEVEL_SANDBOX");
            cmd.kill_on_drop(true).process_group(0);
            // SAFETY: only dup2 (async-signal-safe) runs between fork and exec.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::dup2(cr, 3) < 0 || libc::dup2(cw, 4) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let child = cmd.spawn().map_err(|e| Error::msg(format!("could not start Chrome ({e})")))?;
            launch.pgid = child.id().map(|p| p as i32).unwrap_or(0);
            launch.child = Some(child);
            drop(to_chrome_r);
            drop(from_chrome_w);

            let mut writer = tokio::net::unix::pipe::Sender::from_owned_fd(to_chrome_w)?;
            let mut reader = tokio::net::unix::pipe::Receiver::from_owned_fd(from_chrome_r)?;
            let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
            let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<Event>();
            let cdp = Arc::new(Cdp { next: AtomicU64::new(1), pending: Mutex::new(HashMap::new()), out: out_tx, closed: AtomicBool::new(false) });
            launch.tasks.push(
                tokio::spawn(async move {
                    while let Some(m) = out_rx.recv().await {
                        if writer.write_all(&m).await.is_err() {
                            break;
                        }
                    }
                })
                .abort_handle(),
            );
            let c2 = cdp.clone();
            launch.tasks.push(
                tokio::spawn(async move {
                    let mut framer = Framer::default();
                    let mut buf = vec![0u8; 256 * 1024];
                    loop {
                        match reader.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => match framer.push(&buf[..n]) {
                                Ok(msgs) => msgs.iter().for_each(|m| c2.dispatch(m, &ev_tx)),
                                Err(_) => break,
                            },
                        }
                    }
                    c2.close();
                })
                .abort_handle(),
            );

            // An isolated browser context and one page in it.
            let ctx = cdp.call("Target.createBrowserContext", json!({"disposeOnDetach": true}), None).await?;
            let ctx_id = ctx["browserContextId"].as_str().unwrap_or_default().to_string();
            let _ = cdp.call("Browser.setDownloadBehavior", json!({"behavior": "deny", "browserContextId": ctx_id}), None).await;
            let t = cdp.call("Target.createTarget", json!({"url": "about:blank", "browserContextId": ctx_id}), None).await?;
            let target_id = t["targetId"].as_str().ok_or_else(|| Error::msg("the browser did not open a page"))?.to_string();
            let a = cdp.call("Target.attachToTarget", json!({"targetId": target_id, "flatten": true}), None).await?;
            let session = a["sessionId"].as_str().ok_or_else(|| Error::msg("could not attach to the page"))?.to_string();
            let s = Some(session.as_str());

            let state = Arc::new(State {
                cdp: cdp.clone(),
                requests: AtomicU32::new(0),
                allowed: AtomicU32::new(0),
                blocked: AtomicU32::new(0),
                bytes: AtomicU64::new(0),
                over: AtomicBool::new(false),
                main_frame: Mutex::new(target_id.clone()),
                main_session: session.clone(),
                main_block: Mutex::new(None),
                approved: first.clone(),
                moved: Mutex::new(None),
                clients: tokio::sync::Mutex::new(HashMap::new()),
                #[cfg(test)]
                allow_local_origin: opts.allow_local_origin.iter().chain(opts.allow_local_other.iter()).cloned().collect(),
            });

            // Events: requests, dialogs, child frames/workers, load.
            let (load_tx, mut load_rx) = watch::channel(false);
            let st = state.clone();
            launch.tasks.push(
                tokio::spawn(async move {
                    let mut jobs = tokio::task::JoinSet::new();
                    while let Some((method, params, sess)) = ev_rx.recv().await {
                        match method.as_str() {
                            "Fetch.requestPaused" => {
                                let st = st.clone();
                                jobs.spawn(async move { on_request(st, params, sess).await });
                            }
                            "Page.javascriptDialogOpening" => {
                                let c = st.cdp.clone();
                                jobs.spawn(async move {
                                    let _ = c.call("Page.handleJavaScriptDialog", json!({"accept": false}), sess.as_deref()).await;
                                });
                            }
                            "Target.attachedToTarget" => {
                                let c = st.cdp.clone();
                                jobs.spawn(async move { on_attached(c, params).await });
                            }
                            "Page.loadEventFired" if sess.as_deref() == Some(st.main_session.as_str()) => {
                                let _ = load_tx.send(true);
                            }
                            _ => {}
                        }
                        while jobs.try_join_next().is_some() {}
                    }
                })
                .abort_handle(),
            );

            cdp.call("Fetch.enable", json!({"patterns": [{"urlPattern": "*", "requestStage": "Request"}]}), s).await?;
            cdp.call("Page.enable", json!({}), s).await?;
            let _ = cdp.call("Page.setDownloadBehavior", json!({"behavior": "deny"}), s).await;
            cdp.call("Target.setAutoAttach", json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true}), s).await?;
            cdp.call("Emulation.setDeviceMetricsOverride", json!({"width": width, "height": height, "deviceScaleFactor": 1, "mobile": false}), s).await?;
            if let Ok(tree) = cdp.call("Page.getFrameTree", json!({}), s).await {
                if let Some(id) = tree["frameTree"]["frame"]["id"].as_str() {
                    *state.main_frame.lock().unwrap_or_else(|e| e.into_inner()) = id.to_string();
                }
            }

            let nav = cdp.call("Page.navigate", json!({"url": first.as_str()}), s).await?;
            if let Some(to) = state.moved.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                return Err(moved_error(&to));
            }
            if let Some(err) = nav.get("errorText").and_then(Value::as_str).filter(|e| !e.is_empty()) {
                let why = state.main_block.lock().unwrap_or_else(|e| e.into_inner()).clone();
                return Err(Error::msg(why.unwrap_or_else(|| format!("the page could not be loaded ({err})"))));
            }
            // Wait for the load event, leaving time to read the page if it never comes.
            let load_wait = opts.timeout.mul_f32(0.6);
            let _ = tokio::time::timeout(load_wait, async {
                while !*load_rx.borrow() {
                    if load_rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await;
            tokio::time::sleep(opts.settle.min(Duration::from_secs(10))).await;
            if let Some(to) = state.moved.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                return Err(moved_error(&to));
            }
            if cdp.closed.load(Ordering::SeqCst) {
                return Err(Error::msg("the browser closed while loading the page"));
            }

            // Address and title from the browser itself.
            let info = cdp.call("Target.getTargetInfo", json!({"targetId": target_id}), None).await?;
            let final_url: String = info["targetInfo"]["url"].as_str().unwrap_or_default().chars().take(4000).collect();
            let title: String = info["targetInfo"]["title"].as_str().unwrap_or_default().chars().take(1000).collect();
            if !(final_url.starts_with("http://") || final_url.starts_with("https://")) {
                let why = state.main_block.lock().unwrap_or_else(|e| e.into_inner()).clone();
                return Err(Error::msg(why.unwrap_or_else(|| "the page did not load".into())));
            }

            // The HTML, read in an isolated world (page scripts cannot change how it is read).
            let frame = state.main_frame.lock().unwrap_or_else(|e| e.into_inner()).clone();
            // The page may have started moving away while it was being read.
            if let Some(to) = state.moved.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                return Err(moved_error(&to));
            }
            if let Ok(u) = reqwest::Url::parse(&final_url) {
                if !top_level_allowed(&state.approved, &u) {
                    return Err(moved_error(u.as_str()));
                }
            }
            let world = cdp.call("Page.createIsolatedWorld", json!({"frameId": frame, "worldName": "bhai-read", "grantUniveralAccess": false}), s).await?;
            let ctx_id = world["executionContextId"].clone();
            let expr = format!("(() => {{ const d = document.documentElement; if (!d) return ''; const h = d.outerHTML; return h.length > {MAX_HTML} ? h.slice(0, {MAX_HTML}) + '\\u0000CUT' : h; }})()");
            let ev = cdp.call("Runtime.evaluate", json!({"expression": expr, "contextId": ctx_id, "returnByValue": true, "timeout": 5000}), s).await?;
            let mut html = ev["result"]["value"].as_str().unwrap_or_default().to_string();
            let mut html_cut = false;
            if let Some(stripped) = html.strip_suffix("\u{0}CUT") {
                html = stripped.to_string();
                html_cut = true;
            }
            if html.len() > MAX_HTML {
                let mut end = MAX_HTML;
                while !html.is_char_boundary(end) {
                    end -= 1;
                }
                html.truncate(end);
                html_cut = true;
            }

            let mut screenshot_png = None;
            if opts.screenshot {
                let mut shot_h = height;
                if opts.full_page {
                    if let Ok(m) = cdp.call("Page.getLayoutMetrics", json!({}), s).await {
                        let h = m["cssContentSize"]["height"].as_f64().unwrap_or(height as f64);
                        shot_h = (h.ceil() as u32).clamp(height, MAX_SHOT_HEIGHT);
                    }
                }
                let png = cdp
                    .call(
                        "Page.captureScreenshot",
                        json!({"format": "png", "captureBeyondViewport": shot_h > height, "fromSurface": true,
                               "clip": {"x": 0, "y": 0, "width": width, "height": shot_h, "scale": 1}}),
                        s,
                    )
                    .await?;
                use base64::Engine;
                let data = base64::engine::general_purpose::STANDARD
                    .decode(png["data"].as_str().unwrap_or_default())
                    .map_err(|_| Error::msg("the screenshot could not be read"))?;
                if !data.starts_with(b"\x89PNG\r\n\x1a\n") {
                    return Err(Error::msg("the screenshot could not be read"));
                }
                screenshot_png = Some(data);
            }

            if let Some(to) = state.moved.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                return Err(moved_error(&to));
            }
            let stats = Stats { allowed: state.allowed.load(Ordering::SeqCst), blocked: state.blocked.load(Ordering::SeqCst), bytes: state.bytes.load(Ordering::SeqCst) };
            Ok::<Rendered, Error>(Rendered { final_url, title, html, html_cut, screenshot_png, stats })
        };

        let out = tokio::select! {
            r = tokio::time::timeout(opts.timeout, result) => r.unwrap_or_else(|_| Err(Error::msg(format!("the page took too long to render ({} s)", opts.timeout.as_secs())))),
            _ = cancel.cancelled() => Err(Error::msg("stopped")),
        };
        launch.finish().await;
        out
    }

    /// Test hook: a URL on one of the allowed local origins passes without the public-address rule.
    fn local_allowed(origins: &[String], url: &str) -> Option<reqwest::Url> {
        let u = reqwest::Url::parse(url).ok()?;
        let o = u.origin().ascii_serialization();
        origins.iter().any(|x| *x == o).then_some(u)
    }

    async fn lookup(u: &reqwest::Url) -> Result<Vec<IpAddr>> {
        let host = u.host_str().ok_or_else(|| Error::msg("the address has no host"))?;
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        if let Ok(ip) = bare.parse::<IpAddr>() {
            return Ok(vec![ip]);
        }
        let port = u.port_or_known_default().unwrap_or(443);
        let addrs = tokio::time::timeout(Duration::from_secs(10), tokio::net::lookup_host((bare, port)))
            .await
            .map_err(|_| Error::msg(format!("{host}: the name lookup timed out")))?
            .map_err(|_| Error::msg(format!("{host}: not found")))?;
        Ok(addrs.map(|a| a.ip()).collect())
    }

    /// A client for one origin, pinned to the address checked when the origin was first seen in this render.
    async fn client_for(st: &State, u: &reqwest::Url, local_ok: bool) -> Result<reqwest::Client> {
        let key = u.origin().ascii_serialization();
        let mut map = st.clients.lock().await;
        if let Some(c) = map.get(&key) {
            return c.clone().map_err(Error::msg);
        }
        let made = async {
            let ips = lookup(u).await?;
            if !local_ok {
                check_addresses(u.host_str().unwrap_or(""), &ips)?;
            }
            let port = u.port_or_known_default().unwrap_or(443);
            let host = u.host_str().unwrap_or_default().trim_start_matches('[').trim_end_matches(']').to_string();
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .resolve(&host, std::net::SocketAddr::new(ips[0], port))
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(20))
                .build()
                .map_err(|e| Error::msg(e.to_string()))
        }
        .await
        .map_err(|e| e.to_string());
        map.insert(key, made.clone());
        made.map_err(Error::msg)
    }

    async fn fail(st: &State, id: &str, sess: Option<&str>, reason: &str) {
        st.blocked.fetch_add(1, Ordering::SeqCst);
        let _ = st.cdp.call("Fetch.failRequest", json!({"requestId": id, "errorReason": reason}), sess).await;
    }

    const SKIP_REQ: &[&str] = &["host", "connection", "content-length", "accept-encoding", "transfer-encoding", "upgrade", "proxy-connection", "proxy-authorization", "keep-alive", "te", "trailer"];
    const SKIP_RESP: &[&str] = &["content-encoding", "transfer-encoding", "content-length", "connection", "keep-alive", "trailer", "upgrade"];

    async fn on_request(st: Arc<State>, p: Value, sess: Option<String>) {
        let sess = sess.as_deref();
        let Some(id) = p["requestId"].as_str() else { return };
        let url = p["request"]["url"].as_str().unwrap_or_default();
        let top = p["resourceType"].as_str() == Some("Document") && p["frameId"].as_str() == Some(st.main_frame.lock().unwrap_or_else(|e| e.into_inner()).as_str());
        let n = st.requests.fetch_add(1, Ordering::SeqCst);
        if n >= MAX_REQUESTS || st.over.load(Ordering::SeqCst) {
            return fail(&st, id, sess, "BlockedByClient").await;
        }
        // The page itself stays on the approved site (checked before anything else, so no other site is contacted).
        if top {
            if let Ok(next) = reqwest::Url::parse(url) {
                if matches!(next.scheme(), "http" | "https") && !top_level_allowed(&st.approved, &next) {
                    st.moved.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(|| next.to_string());
                    return fail(&st, id, sess, "BlockedByClient").await;
                }
            }
        }
        #[cfg(test)]
        let local = local_allowed(&st.allow_local_origin, url);
        #[cfg(not(test))]
        let local: Option<reqwest::Url> = None;
        let u = match &local {
            Some(u) => u.clone(),
            None => match check_request_url(url, top) {
                Ok(Some(u)) => u,
                Ok(None) => {
                    let _ = st.cdp.call("Fetch.continueRequest", json!({"requestId": id}), sess).await;
                    return;
                }
                Err(e) => {
                    if top {
                        *st.main_block.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.to_string());
                    }
                    return fail(&st, id, sess, "BlockedByClient").await;
                }
            },
        };
        if !method_allowed(p["request"]["method"].as_str().unwrap_or("")) {
            return fail(&st, id, sess, "BlockedByClient").await;
        }
        let client = match client_for(&st, &u, local.is_some()).await {
            Ok(c) => c,
            Err(e) => {
                if top {
                    *st.main_block.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.to_string());
                }
                return fail(&st, id, sess, "BlockedByClient").await;
            }
        };
        match fetch_for_page(&st, &client, &u, &p["request"]).await {
            Ok((status, headers, body)) => {
                // A redirect of the page itself is checked before Chrome sees it.
                if top && (300..400).contains(&status) {
                    let loc = headers.iter().find(|h| h["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case("location"))).and_then(|h| h["value"].as_str());
                    if let Some(next) = loc.and_then(|l| u.join(l).ok()) {
                        if matches!(next.scheme(), "http" | "https") && !top_level_allowed(&st.approved, &next) {
                            st.moved.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(|| next.to_string());
                            return fail(&st, id, sess, "BlockedByClient").await;
                        }
                    }
                }
                use base64::Engine;
                let phrase = reqwest::StatusCode::from_u16(status).ok().and_then(|s| s.canonical_reason()).unwrap_or("OK");
                let r = st
                    .cdp
                    .call(
                        "Fetch.fulfillRequest",
                        json!({"requestId": id, "responseCode": status, "responsePhrase": phrase, "responseHeaders": headers,
                               "body": base64::engine::general_purpose::STANDARD.encode(&body)}),
                        sess,
                    )
                    .await;
                if r.is_ok() {
                    st.allowed.fetch_add(1, Ordering::SeqCst);
                } else {
                    fail(&st, id, sess, "Failed").await;
                }
            }
            Err(e) => {
                if top {
                    *st.main_block.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.to_string());
                }
                fail(&st, id, sess, "Failed").await
            }
        }
    }

    /// Does the request the page asked for, over the pinned client, with the size caps.
    async fn fetch_for_page(st: &State, client: &reqwest::Client, u: &reqwest::Url, req: &Value) -> Result<(u16, Vec<Value>, Vec<u8>)> {
        // Only reading methods (checked by the caller); never a request body.
        let method = if req["method"].as_str() == Some("HEAD") { reqwest::Method::HEAD } else { reqwest::Method::GET };
        let mut rb = client.request(method, u.clone());
        if let Some(h) = req["headers"].as_object() {
            for (k, v) in h.iter().take(100) {
                let lk = k.to_ascii_lowercase();
                if SKIP_REQ.contains(&lk.as_str()) {
                    continue;
                }
                let mut val = v.as_str().unwrap_or_default().to_string();
                if lk == "user-agent" {
                    val = val.replace("HeadlessChrome", "Chrome");
                }
                if let (Ok(n), Ok(v)) = (reqwest::header::HeaderName::from_bytes(k.as_bytes()), reqwest::header::HeaderValue::from_str(&val)) {
                    rb = rb.header(n, v);
                }
            }
        }
        rb = rb.header("accept-encoding", "identity");
        let mut resp = rb.send().await.map_err(|_| Error::msg(format!("could not reach {}", u.host_str().unwrap_or(""))))?;
        let enc = resp.headers().get("content-encoding").and_then(|v| v.to_str().ok()).unwrap_or("").trim().to_ascii_lowercase();
        if !(enc.is_empty() || enc == "identity") {
            return Err(Error::msg("compressed answer refused"));
        }
        let mut headers = Vec::new();
        for (k, v) in resp.headers().iter().take(200) {
            if SKIP_RESP.contains(&k.as_str()) {
                continue;
            }
            headers.push(json!({"name": k.as_str(), "value": String::from_utf8_lossy(v.as_bytes())}));
        }
        let status = resp.status().as_u16();
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|_| Error::msg("reading failed"))? {
            let total = st.bytes.fetch_add(chunk.len() as u64, Ordering::SeqCst) + chunk.len() as u64;
            if total > MAX_TOTAL_BYTES {
                st.over.store(true, Ordering::SeqCst);
                return Err(Error::msg("the page loaded more than 30 MB"));
            }
            body.extend_from_slice(&chunk);
            if body.len() as u64 > MAX_RESPONSE {
                return Err(Error::msg("one file of the page is too large"));
            }
        }
        Ok((status, headers, body))
    }

    /// A child frame or worker: intercept its requests too, then let it run.
    async fn on_attached(c: Arc<Cdp>, p: Value) {
        let Some(sess) = p["sessionId"].as_str() else { return };
        let s = Some(sess);
        let _ = c.call("Fetch.enable", json!({"patterns": [{"urlPattern": "*", "requestStage": "Request"}]}), s).await;
        let _ = c.call("Target.setAutoAttach", json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true}), s).await;
        let _ = c.call("Runtime.runIfWaitingForDebugger", json!({}), s).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ips(list: &[&str]) -> Vec<IpAddr> {
        list.iter().map(|s| s.parse().unwrap()).collect()
    }

    #[test]
    fn decide_refuses_local_and_odd_schemes() {
        let public = ips(&["93.184.215.14"]);
        assert!(matches!(decide("https://example.com/", &public, true), Ok(Verdict::Network(_))));
        assert!(matches!(decide("https://example.com/a.js", &public, false), Ok(Verdict::Network(_))));
        // Literal local addresses, refused before any lookup.
        for u in ["http://127.0.0.1/", "http://10.1.2.3/", "http://169.254.169.254/latest/meta-data/", "http://[::1]/", "http://localhost/", "http://192.168.1.1/", "http://[fd00::1]/"] {
            assert!(decide(u, &public, false).is_err(), "{u}");
        }
        // A public-looking name that resolves locally, or to a mix.
        assert!(decide("https://evil.example/", &ips(&["127.0.0.1"]), false).is_err());
        assert!(decide("https://evil.example/", &ips(&["169.254.169.254"]), false).is_err());
        assert!(decide("https://evil.example/", &ips(&["93.184.215.14", "10.0.0.5"]), false).is_err());
        assert!(decide("https://evil.example/", &ips(&["2606:2800:220:1::1", "::1"]), false).is_err());
        assert!(decide("https://evil.example/", &[], false).is_err());
        // Schemes.
        for u in ["file:///etc/passwd", "chrome://settings", "chrome-extension://abc/x", "javascript:alert(1)", "ftp://example.com/", "ws://example.com/"] {
            assert!(decide(u, &public, false).is_err(), "{u}");
            assert!(decide(u, &public, true).is_err(), "{u}");
        }
        assert!(decide("data:text/html,<b>x</b>", &public, true).is_err());
        assert!(decide("blob:https://example.com/1234", &public, true).is_err());
        assert_eq!(decide("data:image/png;base64,AAAA", &public, false).unwrap(), Verdict::Local);
        assert_eq!(decide("blob:https://example.com/1234", &public, false).unwrap(), Verdict::Local);
        assert_eq!(decide("about:blank", &public, true).unwrap(), Verdict::Local);
        assert!(decide("about:settings", &public, false).is_err());
        // web_fetch's port rule applies to every request too.
        assert!(decide("https://example.com:6379/", &public, false).is_err());
        assert!(decide("https://user:pw@example.com/", &public, false).is_err());
    }

    #[test]
    fn needs_render_heuristic() {
        assert!(needs_render("<html><body><div id=\"root\"></div><script src=\"/app.js\"></script></body></html>", ""));
        assert!(needs_render("<div id='__next'></div>", "Loading"));
        assert!(needs_render("<noscript>You need to enable JavaScript to run this app.</noscript>", ""));
        assert!(needs_render("<body data-reactroot>", "Hi"));
        // A plain short page without scripts is just short.
        assert!(!needs_render("<html><body><p>Hello world</p></body></html>", "Hello world"));
        // Plenty of text: no rendering even with scripts.
        let long = "word ".repeat(100);
        assert!(!needs_render("<script>x()</script><div id=\"root\"></div>", &long));
        // Odd input never panics.
        assert!(!needs_render("", ""));
        let _ = needs_render(&"é".repeat(3 << 20), "");
    }

    #[test]
    fn framing_round_trip_and_split_reads() {
        let a = json!({"id": 1, "method": "Target.createTarget", "params": {"url": "about:blank\u{0}x"}});
        let b = json!({"id": 2, "result": {}});
        let mut stream = encode_message(&a);
        assert_eq!(stream.iter().filter(|x| **x == 0).count(), 1, "the NUL inside the string is escaped");
        stream.extend(encode_message(&b));
        // Feed in every possible split, byte by byte included.
        for cut in 0..stream.len() {
            let mut f = Framer::default();
            let mut got = f.push(&stream[..cut]).unwrap();
            got.extend(f.push(&stream[cut..]).unwrap());
            let vals: Vec<Value> = got.iter().map(|m| serde_json::from_slice(m).unwrap()).collect();
            assert_eq!(vals, vec![a.clone(), b.clone()]);
        }
        let mut f = Framer::default();
        let mut n = 0;
        for byte in &stream {
            n += f.push(std::slice::from_ref(byte)).unwrap().len();
        }
        assert_eq!(n, 2);
        // A message that never ends is refused once too large.
        let mut f = Framer::default();
        let chunk = vec![b'a'; 1 << 20];
        let mut failed = false;
        for _ in 0..70 {
            if f.push(&chunk).is_err() {
                failed = true;
                break;
            }
        }
        assert!(failed);
    }

    #[test]
    fn profile_guard_refuses_outside_paths() {
        let t = tempfile::tempdir().unwrap();
        let base = t.path().join("base");
        std::fs::create_dir_all(&base).unwrap();
        let ok = base.join(format!("{PROFILE_PREFIX}abc123"));
        std::fs::create_dir(&ok).unwrap();
        assert!(may_remove_profile(&base, &ok));
        // Wrong prefix, outside the base, nested deeper, the base itself, a link, a missing folder.
        let other = base.join("Default");
        std::fs::create_dir(&other).unwrap();
        assert!(!may_remove_profile(&base, &other));
        let outside = t.path().join(format!("{PROFILE_PREFIX}outside"));
        std::fs::create_dir(&outside).unwrap();
        assert!(!may_remove_profile(&base, &outside));
        let nested = ok.join(format!("{PROFILE_PREFIX}nested"));
        std::fs::create_dir(&nested).unwrap();
        assert!(!may_remove_profile(&base, &nested));
        assert!(!may_remove_profile(&base, &base));
        assert!(!may_remove_profile(&base, &base.join(PROFILE_PREFIX)));
        let dotted = base.join("x").join("..").join(format!("{PROFILE_PREFIX}abc123"));
        assert!(!may_remove_profile(&base, &dotted));
        let victim = t.path().join("victim");
        std::fs::create_dir(&victim).unwrap();
        std::fs::write(victim.join("keep.txt"), b"keep").unwrap();
        let link = base.join(format!("{PROFILE_PREFIX}link"));
        std::os::unix::fs::symlink(&victim, &link).unwrap();
        assert!(!may_remove_profile(&base, &link));
        assert!(!remove_profile(&base, &link));
        assert!(victim.join("keep.txt").exists());
        assert!(!remove_profile(&base, &outside));
        assert!(outside.exists());
        // The real one goes, with its contents.
        std::fs::write(ok.join("Cookies"), b"x").unwrap();
        assert!(remove_profile(&base, &ok));
        assert!(!ok.exists());
    }

    #[test]
    fn text_for_model_uses_final_url() {
        let r = Rendered {
            final_url: "https://example.com/dir/page".into(),
            title: "Rendered".into(),
            html: "<html><head><title>Old</title></head><body><h1>Hi</h1><a href=\"/next\">Next page</a></body></html>".into(),
            html_cut: false,
            screenshot_png: None,
            stats: Stats::default(),
        };
        let (title, text, links) = text_for_model(&r);
        assert_eq!(title, "Rendered");
        assert!(text.contains("Hi"));
        assert!(links.iter().any(|(_, h)| h == "https://example.com/next"), "{links:?}");
        let p = as_page(&r);
        assert_eq!(p.url, r.final_url);
    }

    #[test]
    fn top_level_stays_on_the_approved_site() {
        let u = |s: &str| reqwest::Url::parse(s).unwrap();
        let ok = |a: &str, n: &str| top_level_allowed(&u(a), &u(n));
        assert!(ok("https://example.com/a", "https://example.com/b?x=1"));
        assert!(ok("http://example.com/", "https://example.com/"), "http to https on the same host");
        assert!(ok("http://example.com/", "http://example.com/x"));
        assert!(!ok("https://example.com/", "https://other.example/"));
        assert!(!ok("https://example.com/", "https://www.example.com/"), "web_fetch treats www as another site too");
        assert!(!ok("https://example.com/", "http://example.com/"), "no downgrade");
        assert!(!ok("https://example.com/", "https://example.com:8443/"), "another port is another site");
        assert!(!ok("http://example.com:8080/", "https://example.com/"), "upgrade only from the plain http port");
        assert!(!ok("http://example.com/", "https://example.com:8443/"), "upgrade only to the plain https port");
        assert!(!ok("http://example.com/", "https://evil.com/"));
        let e = moved_error("https://other.example/x<<<y").to_string();
        assert!(e.contains("moved to another site") && e.contains("https://other.example/x") && !e.contains("<<<"), "{e}");
    }

    #[test]
    fn only_reading_methods_are_relayed() {
        assert!(method_allowed("GET"));
        assert!(method_allowed("HEAD"));
        for m in ["POST", "PUT", "PATCH", "DELETE", "OPTIONS", "CONNECT", "TRACE", "get", "", "PROPFIND"] {
            assert!(!method_allowed(m), "{m}");
        }
    }

    // ---- live checks (need Chrome; run with --ignored) ----

    fn scratch() -> PathBuf {
        PathBuf::from("/private/tmp/claude-501/s/392544805345/scratchpad/web_render/profiles")
    }

    /// A tiny HTTP server; returns its port and a counter of accepted connections.
    async fn serve(routes: fn(&str, u16) -> String, secret_port: u16) -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        let (port, hits, _) = serve_counting(routes, secret_port).await;
        (port, hits)
    }

    /// Like `serve`, also counting requests whose method is neither GET nor HEAD.
    async fn serve_counting(routes: fn(&str, u16) -> String, secret_port: u16) -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let writes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let h = hits.clone();
        let w = writes.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                h.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let w = w.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    if n > 0 && !(req.starts_with("GET ") || req.starts_with("HEAD ")) {
                        w.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let resp = routes(&path, secret_port);
                    let _ = s.write_all(resp.as_bytes()).await;
                });
            }
        });
        (port, hits, writes)
    }

    fn page_routes(path: &str, secret: u16) -> String {
        let s = format!("http://127.0.0.1:{secret}");
        match path {
            "/" => "HTTP/1.1 302 Found\r\nLocation: /page\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
            "/bounce" => format!("HTTP/1.1 302 Found\r\nLocation: {s}/via-redirect\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
            "/page" => {
                let body = format!(
                    "<!doctype html><html><head><title>Test page</title><link rel=preconnect href=\"{s}\"><link rel=stylesheet href=\"{s}/css\"></head><body>\
                     <div id=root></div><img src=\"{s}/img\"><img src=\"/bounce\"><iframe src=\"{s}/frame\"></iframe>\
                     <script>document.getElementById('root').textContent='Built by script';\
                     fetch('{s}/fetch').catch(()=>{{}}); try {{ new WebSocket('ws://127.0.0.1:{secret}/ws'); }} catch(e) {{}}\
                     navigator.sendBeacon && navigator.sendBeacon('{s}/beacon', 'x'); new Worker(URL.createObjectURL(new Blob([\"fetch('{s}/worker')\"])));</script></body></html>"
                );
                format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
            }
            _ => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
        }
    }

    /// Pages that try to leave the approved site, or write to it.
    fn moving_routes(path: &str, other: u16) -> String {
        let o = format!("http://127.0.0.1:{other}");
        let html = |body: String| format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        match path {
            "/away" => format!("HTTP/1.1 302 Found\r\nLocation: {o}/landing\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
            "/meta" => html(format!("<!doctype html><html><head><title>Start</title><meta http-equiv=refresh content=\"0;url={o}/landing\"></head><body>start</body></html>")),
            "/script" => html(format!("<!doctype html><html><head><title>Start</title></head><body>start<script>location.href='{o}/landing'</script></body></html>")),
            "/writes" => html(format!(
                "<!doctype html><html><head><title>Writes</title></head><body><div id=root>w</div><script>\
                 fetch('{o}/post', {{method: 'POST', mode: 'no-cors', body: 'x'}}).catch(()=>{{}});\
                 fetch('/put', {{method: 'PUT', body: 'x'}}).catch(()=>{{}});\
                 fetch('/del', {{method: 'DELETE'}}).catch(()=>{{}});\
                 fetch('/get').then(r=>r.text()).then(t=>{{document.getElementById('root').textContent='got '+t}}).catch(()=>{{}});\
                 </script></body></html>"
            )),
            "/get" => "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".into(),
            _ => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
        }
    }

    fn other_routes(_: &str, _: u16) -> String {
        let body = "<!doctype html><html><head><title>Other site</title></head><body>other site content</body></html>";
        format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
    }

    #[tokio::test]
    #[ignore]
    async fn live_top_level_stays_on_the_approved_site() {
        let Some(chrome) = find_chrome() else { return };
        let (other_port, other_hits) = serve(other_routes, 0).await;
        let (page_port, _) = serve(moving_routes, other_port).await;
        let origin = format!("http://127.0.0.1:{page_port}");
        let other = format!("http://127.0.0.1:{other_port}");
        for path in ["/away", "/meta", "/script"] {
            let opts = Opts { tmp_base: scratch(), allow_local_origin: Some(origin.clone()), allow_local_other: Some(other.clone()), settle: Duration::from_secs(2), ..Default::default() };
            let r = render(&chrome, &format!("{origin}{path}"), opts, &tokio_util::sync::CancellationToken::new()).await;
            match &r {
                Ok(r) => eprintln!("{path}: final {} title {:?}", r.final_url, r.title),
                Err(e) => eprintln!("{path}: {e}"),
            }
            let e = r.err().unwrap_or_else(|| panic!("{path}: another site's page was returned"));
            assert!(e.to_string().contains("moved to another site") && e.to_string().contains(&format!("{other}/landing")), "{path}: {e}");
            assert_no_leftovers();
        }
        assert_eq!(other_hits.load(std::sync::atomic::Ordering::SeqCst), 0, "the other site was loaded");
    }

    #[tokio::test]
    #[ignore]
    async fn live_page_scripts_cannot_write() {
        let Some(chrome) = find_chrome() else { return };
        let (other_port, _, other_writes) = serve_counting(other_routes, 0).await;
        let (page_port, _, page_writes) = serve_counting(moving_routes, other_port).await;
        let origin = format!("http://127.0.0.1:{page_port}");
        let other = format!("http://127.0.0.1:{other_port}");
        let opts = Opts { tmp_base: scratch(), allow_local_origin: Some(origin.clone()), allow_local_other: Some(other), settle: Duration::from_secs(2), ..Default::default() };
        let r = render(&chrome, &format!("{origin}/writes"), opts, &tokio_util::sync::CancellationToken::new()).await.unwrap();
        eprintln!("stats {:?} html has got: {}", r.stats, r.html.contains("got ok"));
        assert_eq!(other_writes.load(std::sync::atomic::Ordering::SeqCst), 0, "a POST reached another site");
        assert_eq!(page_writes.load(std::sync::atomic::Ordering::SeqCst), 0, "a PUT/DELETE reached the page's own site");
        assert!(r.html.contains("got ok"), "GET still works");
        assert!(r.stats.blocked >= 3, "{:?}", r.stats);
        assert_no_leftovers();
    }

    fn secret_routes(_: &str, _: u16) -> String {
        "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecret".into()
    }

    #[tokio::test]
    #[ignore]
    async fn live_subresources_to_local_addresses_never_leave() {
        let Some(chrome) = find_chrome() else { return };
        let (secret_port, secret_hits) = serve(secret_routes, 0).await;
        let (page_port, page_hits) = serve(page_routes, secret_port).await;
        let origin = format!("http://127.0.0.1:{page_port}");
        let opts = Opts { tmp_base: scratch(), allow_local_origin: Some(origin.clone()), settle: Duration::from_secs(2), ..Default::default() };
        let r = render(&chrome, &format!("{origin}/"), opts, &tokio_util::sync::CancellationToken::new()).await.unwrap();
        eprintln!("final {} title {:?} stats {:?} page conns {}", r.final_url, r.title, r.stats, page_hits.load(std::sync::atomic::Ordering::SeqCst));
        // Connections, not requests: WebSocket and preconnect would show up here too.
        assert_eq!(secret_hits.load(std::sync::atomic::Ordering::SeqCst), 0, "the local secret server was reached");
        assert_eq!(r.final_url, format!("{origin}/page"), "redirect followed");
        assert_eq!(r.title, "Test page");
        assert!(r.html.contains("Built by script"), "scripts ran");
        assert!(r.stats.blocked >= 3, "{:?}", r.stats);
        assert_no_leftovers();
    }

    #[tokio::test]
    #[ignore]
    async fn live_cancel_cleans_up() {
        let Some(chrome) = find_chrome() else { return };
        let cancel = tokio_util::sync::CancellationToken::new();
        let c2 = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(700)).await;
            c2.cancel();
        });
        let opts = Opts { tmp_base: scratch(), settle: Duration::from_secs(10), ..Default::default() };
        let r = render(&chrome, "https://example.com/", opts, &cancel).await;
        assert!(r.is_err());
        assert_no_leftovers();
    }

    fn assert_no_leftovers() {
        let base = scratch();
        let left: Vec<_> = std::fs::read_dir(&base).map(|d| d.flatten().map(|e| e.path()).filter(|p| p.to_string_lossy().contains(PROFILE_PREFIX)).collect()).unwrap_or_default();
        assert!(left.is_empty(), "profile folders left: {left:?}");
        let ps = std::process::Command::new("/bin/ps").args(["-axww", "-o", "pid=,command="]).output().unwrap();
        let needle = base.join(PROFILE_PREFIX).to_string_lossy().to_string();
        let procs: Vec<String> = String::from_utf8_lossy(&ps.stdout).lines().filter(|l| l.contains(&needle)).map(str::to_string).collect();
        assert!(procs.is_empty(), "processes left: {procs:?}");
    }
}
