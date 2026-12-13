//! The link to the user's Chrome (the "PhDeskAI for Chrome" extension).
//!
//! Chrome → native messaging → `phdeskai-chrome-bridge` (inside PhDeskAI.app; Chrome starts it only for the extension
//! named in the host manifest) → this Unix socket in PhDeskAI's private data folder (folder 0700, socket 0600, and a
//! peer must be this same user). No network port is opened, so no website can reach it.
//! Windows: a named pipe in place of the socket — a new random name each start (written to `chrome.pipe` in
//! the data folder, which only this user can read), first instance only (nobody can make it before us), remote
//! clients refused, and a DACL that lets in this user alone (the default pipe DACL also gives Everyone read).
//!
//! The extension drives one tab of its own (blue "PhDeskAI" tab group) through Chrome's debugger API and implements
//! the same small `Browser` interface as PhDeskAI's own panel, so every approval rule (sites, clicks, typing,
//! untrusted page text, password fields) is the same code for both.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use phdeskai_core::browser::{BoxFut, Browser, Dialog, TabEntry, UploadFile};
use phdeskai_core::{Error, Result};
use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

/// The extension's fixed ID (from the public key in extension/manifest.json).
pub const EXTENSION_ID: &str = "lfhhahikfbeidhhfommphcjacobhbian";
pub const HOST_NAME: &str = "io.github.jahidmunshi99.phdeskai";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
/// Lines from the extension above this are dropped (page text is capped far lower by the read script).
const MAX_LINE: usize = 64 * 1024 * 1024;

#[derive(Clone, Serialize, Default)]
pub struct ChromeState {
    pub connected: bool,
    pub browser: String,
    pub version: String,
    pub url: String,
}

struct Conn {
    serial: u64,
    tx: mpsc::UnboundedSender<String>,
}

pub struct ChromeLink {
    app: AppHandle,
    conn: Mutex<Option<Conn>>,
    pending: Mutex<HashMap<u64, oneshot::Sender<std::result::Result<Value, String>>>>,
    next: AtomicU64,
    state: Mutex<ChromeState>,
    /// A confirm / prompt / leave-page dialog waiting in PhDeskAI's tab (the extension reports it).
    dialog: Mutex<Option<Dialog>>,
    /// New tabs and downloads the extension reported since the agent last looked.
    notes: Mutex<Vec<String>>,
}

/// PhDeskAI's real data folder, where the bridge looks for PhDeskAI (Chrome starts the bridge without our env, so
/// never PHDESKAI_DATA_DIR). Same rule as the bridge's own `data_dir`.
pub fn link_dir() -> PathBuf {
    crate::phdeskai_data_base().unwrap_or_else(|| PathBuf::from(".")).join(crate::DATA_DIR_NAME)
}

/// The Unix socket (macOS/Linux). Windows uses a named pipe instead.
#[cfg(unix)]
pub fn socket_path() -> PathBuf {
    link_dir().join("chrome.sock")
}

/// A new pipe name: `\\.\pipe\phdeskai-chrome-` + 128 random bits as hex (the shape the bridge accepts).
#[cfg_attr(not(windows), allow(dead_code))]
fn pipe_name(random: u128) -> String {
    format!(r"\\.\pipe\phdeskai-chrome-{random:032x}")
}

impl ChromeLink {
    pub fn start(app: AppHandle) -> Arc<Self> {
        let link = Arc::new(ChromeLink { app, conn: Mutex::new(None), pending: Mutex::new(HashMap::new()), next: AtomicU64::new(1), state: Mutex::new(ChromeState::default()), dialog: Mutex::new(None), notes: Mutex::new(Vec::new()) });
        let l = link.clone();
        tauri::async_runtime::spawn(async move {
            // AppImage: keep the stable copy of the bridge (if Chrome was set up) the same as this version's.
            #[cfg(target_os = "linux")]
            {
                if let Err(e) = appimage_bridge(&crate::engine_host::sidecar("phdeskai-chrome-bridge"), false) {
                    eprintln!("chrome link: could not refresh the Chrome helper: {e}");
                }
            }
            if let Err(e) = l.listen().await {
                eprintln!("chrome link: {e}");
            }
        });
        link
    }

    pub fn state(&self) -> ChromeState {
        self.state.lock().unwrap().clone()
    }

    fn emit(&self) {
        let _ = self.app.emit("chrome-state", self.state());
    }

    /// Takes the "one PhDeskAI owns the Chrome link" lock: held for as long as this one runs (the OS drops it on
    /// exit or crash), taken before the socket/pipe is looked at, so two starting together cannot take each
    /// other's.
    fn take_lock(dir: &Path) -> std::io::Result<std::fs::File> {
        let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("chrome.lock"))?;
        if lock.try_lock().is_err() {
            return Err(std::io::Error::other("another PhDeskAI is connected to Chrome"));
        }
        Ok(lock)
    }

    /// Starts serving one connection from the bridge. A second connection never takes over a live one (a
    /// Chrome restart closes the old one first): it is dropped.
    fn attach<R, W>(self: &Arc<Self>, rd: R, mut wr: W, serial: u64)
    where
        R: tokio::io::AsyncRead + Unpin + Send + 'static,
        W: tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        {
            let mut c = self.conn.lock().unwrap();
            if c.is_some() {
                return;
            }
            *c = Some(Conn { serial, tx: tx.clone() });
        }
        tauri::async_runtime::spawn(async move {
            while let Some(line) = rx.recv().await {
                if wr.write_all(line.as_bytes()).await.is_err() || wr.write_all(b"\n").await.is_err() || wr.flush().await.is_err() {
                    break;
                }
            }
        });
        // PhDeskAI's page guard runs in every page of the PhDeskAI tab before the page's own scripts.
        let _ = tx.send(json!({ "op": "init", "js": phdeskai_core::browser::INIT_JS }).to_string());
        let me2 = self.clone();
        tauri::async_runtime::spawn(async move {
            let mut lines = BufReader::new(rd);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                // Never buffer more than MAX_LINE: a longer line ends the link.
                use tokio::io::AsyncReadExt;
                match (&mut lines).take(MAX_LINE as u64 + 1).read_until(b'\n', &mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) if buf.len() > MAX_LINE || buf.last() != Some(&b'\n') => break,
                    Ok(_) => {}
                }
                if let Ok(v) = serde_json::from_slice::<Value>(&buf) {
                    me2.on_message(v);
                }
            }
            me2.disconnected(serial);
        });
    }

    #[cfg(unix)]
    async fn listen(self: Arc<Self>) -> std::io::Result<()> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let path = socket_path();
        let dir = path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        let _lock = Self::take_lock(dir)?;
        // A socket left by a crash: remove it (only a socket, never a file or link of something else).
        if let Ok(m) = std::fs::symlink_metadata(&path) {
            use std::os::unix::fs::FileTypeExt;
            if m.file_type().is_socket() {
                // Another PhDeskAI (a second copy, a test build) still listening keeps its link with Chrome.
                if std::os::unix::net::UnixStream::connect(&path).is_ok() {
                    return Err(std::io::Error::other("another PhDeskAI is connected to Chrome"));
                }
                let _ = std::fs::remove_file(&path);
            } else {
                return Err(std::io::Error::other("chrome.sock exists and is not a socket"));
            }
        }
        let listener = tokio::net::UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        let me = std::fs::metadata(dir)?.uid();
        let mut serial = 0u64;
        loop {
            let (stream, _) = listener.accept().await?;
            // Only this user's processes (the folder already allows no one else).
            match stream.peer_cred() {
                Ok(c) if c.uid() == me => {}
                _ => continue,
            }
            serial += 1;
            let (rd, wr) = stream.into_split();
            self.attach(rd, wr, serial);
        }
    }

    #[cfg(windows)]
    async fn listen(self: Arc<Self>) -> std::io::Result<()> {
        use tokio::net::windows::named_pipe::{PipeMode, ServerOptions};
        let dir = link_dir();
        std::fs::create_dir_all(&dir)?;
        let _lock = Self::take_lock(&dir)?;
        let name = pipe_name(uuid::Uuid::new_v4().as_u128());
        let sd = win::OwnerOnly::new()?;
        let make = |first: bool| -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
            let mut o = ServerOptions::new();
            // first_pipe_instance: fails if anyone already made a pipe with this name (squatting).
            o.first_pipe_instance(first).reject_remote_clients(true).pipe_mode(PipeMode::Byte);
            // SAFETY: the SECURITY_ATTRIBUTES (and the descriptor it points to) live in `sd` for this whole loop.
            unsafe { o.create_with_security_attributes_raw(&name, sd.attrs()) }
        };
        let mut server = make(true)?;
        // Only now tell the bridge where we are: the pipe exists, so the name is ours. Written whole
        // (temp + rename) so the bridge never reads half a name.
        let tmp = dir.join(".chrome.pipe.new");
        std::fs::write(&tmp, &name)?;
        std::fs::rename(&tmp, dir.join("chrome.pipe"))?;
        let mut serial = 0u64;
        loop {
            server.connect().await?;
            let client = std::mem::replace(&mut server, make(false)?);
            serial += 1;
            let (rd, wr) = tokio::io::split(client);
            self.attach(rd, wr, serial);
        }
    }

    #[cfg(not(any(unix, windows)))]
    async fn listen(self: Arc<Self>) -> std::io::Result<()> {
        Ok(())
    }

    fn on_message(&self, v: Value) {
        if let Some(url) = v.get("url").and_then(Value::as_str) {
            self.state.lock().unwrap().url = url.to_string();
        }
        // The extension says with every answer and state change whether a dialog waits (null = none).
        if let Some(d) = v.get("dialog") {
            *self.dialog.lock().unwrap() = Dialog::from_value(d);
        }
        if let Some(list) = v.get("notes").and_then(Value::as_array) {
            let mut n = self.notes.lock().unwrap();
            for item in list.iter().filter_map(Value::as_str).take(20) {
                if n.len() >= 40 {
                    n.remove(0);
                }
                n.push(item.chars().take(400).collect());
            }
        }
        match v.get("ev").and_then(Value::as_str) {
            Some("hello") => {
                {
                    let mut s = self.state.lock().unwrap();
                    s.connected = true;
                    s.browser = v.get("browser").and_then(Value::as_str).unwrap_or("Chrome").chars().take(40).collect();
                    s.version = v.get("version").and_then(Value::as_str).unwrap_or("").chars().take(20).collect();
                }
                self.emit();
                return;
            }
            Some("state") => {
                self.emit();
                return;
            }
            _ => {}
        }
        let Some(id) = v.get("id").and_then(Value::as_u64) else { return };
        let Some(tx) = self.pending.lock().unwrap().remove(&id) else { return };
        let r = if v.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(v.get("result").cloned().unwrap_or(Value::Null))
        } else {
            Err(v.get("error").and_then(Value::as_str).unwrap_or("Chrome could not do that").chars().take(500).collect())
        };
        let _ = tx.send(r);
    }

    fn disconnected(&self, serial: u64) {
        {
            let mut c = self.conn.lock().unwrap();
            if c.as_ref().map(|c| c.serial) != Some(serial) {
                return;
            }
            *c = None;
        }
        self.fail_all("Chrome disconnected.");
        {
            let mut s = self.state.lock().unwrap();
            s.connected = false;
        }
        *self.dialog.lock().unwrap() = None;
        self.emit();
    }

    fn fail_all(&self, why: &str) {
        for (_, tx) in self.pending.lock().unwrap().drain() {
            let _ = tx.send(Err(why.into()));
        }
    }

    async fn request(&self, mut msg: Value) -> Result<Value> {
        // Part of every safety check lives in the extension: an older one is not used at all.
        {
            let s = self.state.lock().unwrap();
            if s.connected && !phdeskai_core::browser::extension_ok(&s.version) {
                return Err(Error::msg(phdeskai_core::browser::OLD_EXTENSION));
            }
        }
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        msg["id"] = json!(id);
        let (tx, rx) = oneshot::channel();
        {
            let conn = self.conn.lock().unwrap();
            let Some(c) = conn.as_ref() else {
                return Err(Error::msg("Chrome is not connected. Open Chrome with the PhDeskAI for Chrome extension (Settings › Chrome), or switch Settings › AI browser to PhDeskAI's own browser."));
            };
            self.pending.lock().unwrap().insert(id, tx);
            if c.tx.send(msg.to_string()).is_err() {
                self.pending.lock().unwrap().remove(&id);
                return Err(Error::msg("Chrome disconnected."));
            }
        }
        // Stop (the agent drops this future) or a timeout: withdraw the request if Chrome has not started it.
        struct Withdraw<'a> {
            link: &'a ChromeLink,
            id: u64,
            done: bool,
        }
        impl Drop for Withdraw<'_> {
            fn drop(&mut self) {
                if !self.done {
                    self.link.pending.lock().unwrap().remove(&self.id);
                    if let Some(c) = self.link.conn.lock().unwrap().as_ref() {
                        let _ = c.tx.send(json!({ "op": "cancel", "id": self.id }).to_string());
                    }
                }
            }
        }
        let mut guard = Withdraw { link: self, id, done: false };
        let out = tokio::time::timeout(REQUEST_TIMEOUT, rx).await;
        guard.done = !matches!(out, Err(_));
        drop(guard);
        match out {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(e))) => Err(Error::msg(e)),
            Ok(Err(_)) => Err(Error::msg("Chrome disconnected.")),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(Error::msg("Chrome did not answer in time."))
            }
        }
    }
}

impl Browser for ChromeLink {
    fn navigate<'a>(&'a self, url: &'a str) -> BoxFut<'a, ()> {
        Box::pin(async move {
            let (url, _) = phdeskai_core::browser::check_url(url)?;
            self.request(json!({ "op": "navigate", "url": url })).await.map(|_| ())
        })
    }

    fn back(&self) -> BoxFut<'_, ()> {
        Box::pin(async move { self.request(json!({ "op": "back" })).await.map(|_| ()) })
    }

    fn eval<'a>(&'a self, js: &'a str) -> BoxFut<'a, String> {
        // Same shape as the built-in browser: the script's value as JSON text.
        Box::pin(async move { self.request(json!({ "op": "eval", "js": js })).await.map(|v| v.to_string()) })
    }

    fn peek<'a>(&'a self, js: &'a str) -> BoxFut<'a, String> {
        Box::pin(async move { self.request(json!({ "op": "eval", "js": js, "quick": true })).await.map(|v| v.to_string()) })
    }

    // The extension runs PhDeskAI's scripts in a world of PhDeskAI's own (the page cannot reach it); only these two
    // run where the page's own scripts run ("page": true): the approved browser_eval code and the console log.
    fn eval_page<'a>(&'a self, js: &'a str) -> BoxFut<'a, String> {
        Box::pin(async move { self.request(json!({ "op": "eval", "js": js, "page": true })).await.map(|v| v.to_string()) })
    }

    fn peek_page<'a>(&'a self, js: &'a str) -> BoxFut<'a, String> {
        Box::pin(async move { self.request(json!({ "op": "eval", "js": js, "quick": true, "page": true })).await.map(|v| v.to_string()) })
    }

    fn current_url(&self) -> String {
        self.state.lock().unwrap().url.clone()
    }

    fn user_opened(&self, _origin: &str) -> bool {
        // We cannot tell the user's own navigation from a page's redirect in Chrome: always ask.
        false
    }
    fn is_users_chrome(&self) -> bool {
        true
    }

    fn connected(&self) -> bool {
        self.state.lock().unwrap().connected
    }

    /// Chrome's own device and colour-scheme emulation (DevTools Emulation), in PhDeskAI's tab only.
    fn set_view<'a>(&'a self, v: &'a phdeskai_core::browser::View) -> BoxFut<'a, String> {
        Box::pin(async move {
            let r = self.request(json!({ "op": "view", "width": v.width, "height": v.height, "scheme": v.scheme })).await;
            match r {
                Ok(_) => Ok(v.describe()),
                Err(e) if e.to_string().contains("unknown request") => {
                    Err(Error::msg("the Chrome extension is too old for this: Settings › AI browser › Set up Chrome…, then Reload it in chrome://extensions"))
                }
                Err(e) => Err(e),
            }
        })
    }

    fn screenshot(&self) -> BoxFut<'_, (Vec<u8>, Option<(f64, f64)>)> {
        Box::pin(async move {
            use base64::Engine;
            let v = self.request(json!({ "op": "screenshot" })).await?;
            let b64 = v.get("data").and_then(Value::as_str).ok_or_else(|| Error::msg("Chrome sent no picture"))?;
            let bytes = base64::engine::general_purpose::STANDARD.decode(b64).map_err(|_| Error::msg("Chrome sent a damaged picture"))?;
            let size = v.get("w").and_then(Value::as_f64).zip(v.get("h").and_then(Value::as_f64));
            Ok((bytes, size))
        })
    }

    /// Real mouse and keyboard events (Chrome's own input, like a person's).
    fn input<'a>(&'a self, ev: &'a phdeskai_core::browser::Input) -> BoxFut<'a, ()> {
        use phdeskai_core::browser::{Input, KeySpec};
        // Typing and deleting are done inside the page on the approved field itself (never "whatever has
        // focus" a moment later, which a page could switch to a password field between two commands).
        // Real typing (`Insert`) is checked by the extension right before it: the field must still be `fid`.
        let edits = |key: &str, mods: u8| KeySpec { key: key.to_string(), mods }.edits_text();
        if matches!(ev, Input::Text { .. }) || matches!(ev, Input::Key { key, mods, .. } if edits(key, *mods)) {
            return phdeskai_core::browser::input_in_page(self, ev);
        }
        let msg = match ev {
            Input::Pointer { x, y, act, to } => {
                let mut m = json!({ "op": "input", "kind": "pointer", "act": act.js(), "x": x, "y": y });
                if let Some((tx, ty)) = to {
                    m["tx"] = json!(tx);
                    m["ty"] = json!(ty);
                }
                m
            }
            Input::Scroll { x, y, dx, dy } => json!({ "op": "input", "kind": "scroll", "x": x, "y": y, "dx": dx, "dy": dy }),
            Input::Key { key, mods, repeat } => json!({ "op": "input", "kind": "key", "key": key, "mods": mods, "repeat": repeat }),
            Input::Text { text, fid } | Input::Insert { text, fid } => json!({ "op": "input", "kind": "text", "text": text, "fid": fid }),
        };
        Box::pin(async move { self.request(msg).await.map(|_| ()) })
    }

    fn trusted_input(&self) -> bool {
        true
    }

    fn tabs(&self) -> BoxFut<'_, Vec<TabEntry>> {
        Box::pin(async move {
            let v = self.request(json!({ "op": "tabs" })).await?;
            let list = v.as_array().ok_or_else(|| Error::msg("Chrome sent no tab list"))?;
            Ok(list.iter().take(30).filter_map(|t| serde_json::from_value::<TabEntry>(t.clone()).ok()).collect())
        })
    }

    fn tab_switch(&self, id: u64) -> BoxFut<'_, ()> {
        Box::pin(async move { self.request(json!({ "op": "tab_switch", "tab": id })).await.map(|_| ()) })
    }

    fn tab_close(&self, id: u64) -> BoxFut<'_, ()> {
        Box::pin(async move { self.request(json!({ "op": "tab_close", "tab": id })).await.map(|_| ()) })
    }

    fn tab_new(&self) -> BoxFut<'_, ()> {
        Box::pin(async move { self.request(json!({ "op": "tab_new" })).await.map(|_| ()) })
    }

    fn dialog(&self) -> Option<Dialog> {
        self.dialog.lock().unwrap().clone()
    }

    fn answer_dialog<'a>(&'a self, accept: bool, text: Option<&'a str>, expect: &'a Dialog) -> BoxFut<'a, ()> {
        Box::pin(async move {
            // The extension answers only the dialog the user approved: that very opening (its number), in that
            // tab, with the same kind and message.
            let mut m = json!({ "op": "dialog", "accept": accept, "expect": { "type": expect.kind, "message": expect.message, "id": expect.id, "tab": expect.tab } });
            if let Some(t) = text {
                m["text"] = json!(t);
            }
            self.request(m).await.map(|_| ())
        })
    }

    fn take_notes(&self) -> Vec<String> {
        std::mem::take(&mut *self.notes.lock().unwrap())
    }

    fn upload<'a>(&'a self, id: u32, tok: &'a str, fp: &'a str, files: &'a [UploadFile]) -> BoxFut<'a, ()> {
        Box::pin(async move {
            // Chrome reads the files itself (DOM.setFileInputFiles), when the page sends them: `files` are PhDeskAI's
            // private copies (made and hashed before the card, checked again after it), never project paths.
            // Windows: `C:\…`, not `\\?\C:\…`, for Chrome.
            let paths: Vec<String> = files.iter().map(|f| phdeskai_core::paths::plain(&f.path).to_string_lossy().to_string()).collect();
            let js = phdeskai_core::browser::upload_find_js(id, tok, fp);
            self.request(json!({ "op": "upload", "js": js, "files": paths })).await.map(|_| ())
        })
    }
}

/// Which OS's rules to use (a parameter so every OS's rules are unit-tested on every OS).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)]
enum Os {
    Mac,
    Linux,
    Windows,
}

#[cfg(target_os = "macos")]
const THIS_OS: Os = Os::Mac;
#[cfg(windows)]
const THIS_OS: Os = Os::Windows;
#[cfg(not(any(target_os = "macos", windows)))]
const THIS_OS: Os = Os::Linux;

/// macOS: browsers whose native-messaging folder we write to (only when the browser is installed), relative to
/// ~/Library/Application Support.
const BROWSER_DIRS: &[(&str, &str)] = &[
    ("Google Chrome", "Google/Chrome"),
    ("Google Chrome Beta", "Google/Chrome Beta"),
    ("Google Chrome Canary", "Google/Chrome Canary"),
    ("Chromium", "Chromium"),
    ("Brave", "BraveSoftware/Brave-Browser"),
    ("Microsoft Edge", "Microsoft Edge"),
];

/// Linux: the same, relative to ~/.config ($XDG_CONFIG_HOME).
const LINUX_BROWSER_DIRS: &[(&str, &str)] = &[
    ("Google Chrome", "google-chrome"),
    ("Google Chrome Beta", "google-chrome-beta"),
    ("Google Chrome Dev", "google-chrome-unstable"),
    ("Chromium", "chromium"),
    ("Brave", "BraveSoftware/Brave-Browser"),
    ("Microsoft Edge", "microsoft-edge"),
    ("Microsoft Edge Beta", "microsoft-edge-beta"),
    ("Microsoft Edge Dev", "microsoft-edge-dev"),
];

/// Linux browsers inside a Flatpak or Snap sandbox (relative to the home folder). Their sandbox does not let them
/// start a program outside it, so PhDeskAI's helper cannot run there.
const LINUX_SANDBOXED: &[(&str, &str)] = &[
    ("Google Chrome (Flatpak)", ".var/app/com.google.Chrome"),
    ("Chromium (Flatpak)", ".var/app/org.chromium.Chromium"),
    ("Brave (Flatpak)", ".var/app/com.brave.Browser"),
    ("Microsoft Edge (Flatpak)", ".var/app/com.microsoft.Edge"),
    ("Chromium (Snap)", "snap/chromium"),
];

/// Windows: (browser, its user-data folder under %LOCALAPPDATA% — there when it has been used —, the HKCU key
/// under which it looks for native-messaging hosts). Chrome Beta/Dev/Canary read Chrome's key. Brave reads
/// its own key (older Brave builds read Chrome's, which we write too).
#[cfg_attr(not(windows), allow(dead_code))]
const WIN_BROWSERS: &[(&str, &str, &str)] = &[
    ("Google Chrome", r"Google\Chrome\User Data", r"Software\Google\Chrome\NativeMessagingHosts"),
    ("Microsoft Edge", r"Microsoft\Edge\User Data", r"Software\Microsoft\Edge\NativeMessagingHosts"),
    ("Chromium", r"Chromium\User Data", r"Software\Chromium\NativeMessagingHosts"),
    ("Brave", r"BraveSoftware\Brave-Browser\User Data", r"Software\BraveSoftware\Brave-Browser\NativeMessagingHosts"),
];

/// What a Flatpak/Snap-only Linux setup is told.
pub const SANDBOXED_ONLY: &str = "Your Chrome is installed as a Flatpak or Snap. Its sandbox does not let it start PhDeskAI's helper, so PhDeskAI cannot connect to it. Install Google Chrome from google.com/chrome (the .deb or .rpm), or Chromium/Brave/Edge from their own packages, then press Set up Chrome again.";

/// The manifest file for one browser folder (macOS / Linux): `<browser folder>/NativeMessagingHosts/<host>.json`.
fn manifest_file(base: &Path, rel: &str) -> PathBuf {
    let mut p = base.to_path_buf();
    for part in rel.split('/') {
        p.push(part);
    }
    p.join("NativeMessagingHosts").join(format!("{HOST_NAME}.json"))
}

/// The registry key (under HKEY_CURRENT_USER) whose default value is the manifest's full path.
#[cfg_attr(not(windows), allow(dead_code))]
fn registry_key(hosts_key: &str) -> String {
    format!(r"{hosts_key}\{HOST_NAME}")
}

/// The native-messaging host manifest: only PhDeskAI's extension may start the bridge.
fn host_manifest(bridge: &Path) -> Value {
    json!({
        "name": HOST_NAME,
        "description": "PhDeskAI for Chrome",
        "path": bridge.to_string_lossy(),
        "type": "stdio",
        "allowed_origins": [format!("chrome-extension://{EXTENSION_ID}/")],
    })
}

/// The pipe's DACL: protected (nothing inherited), full access for this user's SID alone.
#[cfg_attr(not(windows), allow(dead_code))]
fn owner_only_sddl(sid: &str) -> String {
    format!("D:P(A;;GA;;;{sid})")
}

/// Linux sandboxed browsers found under `home`.
fn sandboxed_under(home: &Path) -> Vec<String> {
    LINUX_SANDBOXED.iter().filter(|(_, rel)| home.join(rel).is_dir()).map(|(n, _)| (*n).to_string()).collect()
}

/// Flatpak/Snap browsers on this Linux computer (they cannot use PhDeskAI's helper). Empty on macOS/Windows.
pub fn sandboxed_browsers() -> Vec<String> {
    match (THIS_OS, dirs::home_dir()) {
        (Os::Linux, Some(h)) => sandboxed_under(&h),
        _ => Vec::new(),
    }
}

/// Writes a file whole (temp + rename), so a browser never reads half of it.
fn write_whole(file: &Path, bytes: &[u8]) -> Result<()> {
    let dir = file.parent().ok_or_else(|| Error::msg("no folder"))?;
    std::fs::create_dir_all(dir).map_err(|e| Error::msg(e.to_string()))?;
    let name = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.new"));
    std::fs::write(&tmp, bytes).map_err(|e| Error::msg(e.to_string()))?;
    std::fs::rename(&tmp, file).map_err(|e| Error::msg(e.to_string()))
}

/// Registers the bridge for the extension in each installed Chromium browser. Returns the browsers set up.
pub fn install_host(bridge: &Path) -> Result<Vec<String>> {
    if !bridge.is_file() {
        return Err(Error::msg(format!("the Chrome helper is missing from PhDeskAI ({})", bridge.display())));
    }
    // AppImage: the bundled bridge's path changes at every start, so the browsers get a stable copy.
    #[cfg(target_os = "linux")]
    let stable = appimage_bridge(bridge, true).map_err(|e| Error::msg(format!("could not copy the Chrome helper: {e}")))?;
    #[cfg(not(target_os = "linux"))]
    let stable: Option<PathBuf> = None;
    let bridge = stable.as_deref().unwrap_or(bridge);
    let manifest = serde_json::to_vec_pretty(&host_manifest(bridge)).unwrap_or_default();
    match THIS_OS {
        Os::Windows => install_windows(&manifest),
        Os::Mac | Os::Linux => {
            let (base, list, place) = if THIS_OS == Os::Mac {
                (dirs::data_dir().ok_or_else(|| Error::msg("no Application Support folder"))?, BROWSER_DIRS, "this Mac")
            } else {
                (dirs::config_dir().ok_or_else(|| Error::msg("no ~/.config folder"))?, LINUX_BROWSER_DIRS, "this computer")
            };
            let mut done = Vec::new();
            for (name, rel) in list {
                let file = manifest_file(&base, rel);
                // The browser's own folder (two levels above the file) shows it is installed.
                if !file.parent().and_then(Path::parent).is_some_and(Path::is_dir) {
                    continue;
                }
                write_whole(&file, &manifest)?;
                done.push((*name).to_string());
            }
            if done.is_empty() {
                if !sandboxed_browsers().is_empty() {
                    return Err(Error::msg(SANDBOXED_ONLY));
                }
                return Err(Error::msg(format!("No Chrome, Brave, Edge or Chromium found on {place}.")));
            }
            Ok(done)
        }
    }
}

#[cfg(windows)]
fn install_windows(manifest: &[u8]) -> Result<Vec<String>> {
    // One manifest file in PhDeskAI's data folder; each browser's registry key points at it.
    let file = link_dir().join("chrome-host").join(format!("{HOST_NAME}.json"));
    write_whole(&file, manifest)?;
    let path = file.to_string_lossy().to_string();
    let local = dirs::data_local_dir();
    let mut done = Vec::new();
    // Every key is written (a browser installed but never opened has no user-data folder yet; an unused HKCU
    // key is harmless). The list names the browsers found.
    for (name, user_data, key) in WIN_BROWSERS {
        win::set_default_value(&registry_key(key), &path).map_err(|e| Error::msg(format!("could not register the Chrome helper for {name}: {e}")))?;
        if local.as_ref().is_some_and(|l| l.join(user_data).is_dir()) {
            done.push((*name).to_string());
        }
    }
    if done.is_empty() {
        done = WIN_BROWSERS.iter().map(|(n, _, _)| (*n).to_string()).collect();
    }
    Ok(done)
}

#[cfg(not(windows))]
fn install_windows(_manifest: &[u8]) -> Result<Vec<String>> {
    Err(Error::msg("not Windows"))
}

/// Linux AppImage: the app runs from a new /tmp/.mount_XXXX folder every time, so a manifest pointing inside it
/// breaks after the next start. The bridge is copied to `<data>/chrome-host/phdeskai-chrome-bridge` (folder 0700,
/// file 0755, written whole) and the manifest points there. `create` = on "Set up Chrome"; otherwise (each
/// start) an existing copy is only refreshed when its bytes differ from the running AppImage's bridge.
/// Not an AppImage (the .deb's /usr/lib/PhDeskAI path is stable): None.
#[cfg(target_os = "linux")]
fn appimage_bridge(src: &Path, create: bool) -> std::io::Result<Option<PathBuf>> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if std::env::var_os("APPIMAGE").is_none_or(|v| v.is_empty()) {
        return Ok(None);
    }
    let dir = link_dir().join("chrome-host");
    let dest = dir.join("phdeskai-chrome-bridge");
    if !create && std::fs::symlink_metadata(&dest).is_err() {
        return Ok(None);
    }
    std::fs::create_dir_all(&dir)?;
    // Never through a link someone put there.
    if !std::fs::symlink_metadata(&dir)?.is_dir() {
        return Err(std::io::Error::other("chrome-host is not a folder"));
    }
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let new = std::fs::read(src)?;
    let same = match std::fs::symlink_metadata(&dest) {
        Ok(m) if m.is_file() => std::fs::read(&dest).map(|old| old == new).unwrap_or(false),
        _ => false,
    };
    if !same {
        let tmp = dir.join(".phdeskai-chrome-bridge.new");
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o755).open(&tmp)?;
        f.write_all(&new)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, &dest)?;
    }
    Ok(Some(dest))
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::io;
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE};
    use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER};
    use windows_sys::Win32::System::Registry::{RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// This process's user SID as text (S-1-5-21-…).
    fn user_sid() -> io::Result<String> {
        unsafe {
            let mut tok: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut len = 0u32;
            GetTokenInformation(tok, TokenUser, std::ptr::null_mut(), 0, &mut len);
            // u64 words: TOKEN_USER needs pointer alignment.
            let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
            let ok = GetTokenInformation(tok, TokenUser, buf.as_mut_ptr() as *mut c_void, len, &mut len);
            CloseHandle(tok);
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            let tu = &*(buf.as_ptr() as *const TOKEN_USER);
            let mut s: *mut u16 = std::ptr::null_mut();
            if ConvertSidToStringSidW(tu.User.Sid, &mut s) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut n = 0;
            while *s.add(n) != 0 {
                n += 1;
            }
            let out = String::from_utf16_lossy(std::slice::from_raw_parts(s, n));
            LocalFree(s as _);
            Ok(out)
        }
    }

    /// A security descriptor that lets in this user alone (no inherited entries; the default named-pipe DACL
    /// would also give Everyone and Anonymous read access), with the SECURITY_ATTRIBUTES pointing at it.
    pub struct OwnerOnly {
        sd: PSECURITY_DESCRIPTOR,
        sa: Box<SECURITY_ATTRIBUTES>,
    }

    // Read-only after creation; freed once in Drop.
    unsafe impl Send for OwnerOnly {}
    unsafe impl Sync for OwnerOnly {}

    impl OwnerOnly {
        pub fn new() -> io::Result<OwnerOnly> {
            let sddl = wide(&super::owner_only_sddl(&user_sid()?));
            let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let sa = Box::new(SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd, bInheritHandle: 0 });
            Ok(OwnerOnly { sd, sa })
        }

        pub fn attrs(&self) -> *mut c_void {
            &*self.sa as *const SECURITY_ATTRIBUTES as *mut c_void
        }
    }

    impl Drop for OwnerOnly {
        fn drop(&mut self) {
            unsafe { LocalFree(self.sd as _) };
        }
    }

    /// HKCU\<subkey> (created if missing), default value = `value` (REG_SZ).
    pub fn set_default_value(subkey: &str, value: &str) -> io::Result<()> {
        let k = wide(subkey);
        let v = wide(value);
        unsafe {
            let mut h: HKEY = std::ptr::null_mut();
            let r = RegCreateKeyExW(HKEY_CURRENT_USER, k.as_ptr(), 0, std::ptr::null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, std::ptr::null(), &mut h, std::ptr::null_mut());
            if r != 0 {
                return Err(io::Error::from_raw_os_error(r as i32));
            }
            let r = RegSetValueExW(h, std::ptr::null(), 0, REG_SZ, v.as_ptr() as *const u8, (v.len() * 2) as u32);
            RegCloseKey(h);
            if r != 0 {
                return Err(io::Error::from_raw_os_error(r as i32));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_files_per_os() {
        let mac = Path::new("/Users/u/Library/Application Support");
        assert_eq!(manifest_file(mac, "Google/Chrome"), mac.join("Google").join("Chrome").join("NativeMessagingHosts").join("io.github.jahidmunshi99.phdeskai.json"));
        let lin = Path::new("/home/u/.config");
        let names: Vec<PathBuf> = LINUX_BROWSER_DIRS.iter().map(|(_, r)| manifest_file(lin, r)).collect();
        assert!(names.contains(&lin.join("google-chrome").join("NativeMessagingHosts").join("io.github.jahidmunshi99.phdeskai.json")));
        assert!(names.contains(&lin.join("chromium").join("NativeMessagingHosts").join("io.github.jahidmunshi99.phdeskai.json")));
        assert!(names.contains(&lin.join("BraveSoftware").join("Brave-Browser").join("NativeMessagingHosts").join("io.github.jahidmunshi99.phdeskai.json")));
        assert!(names.contains(&lin.join("microsoft-edge").join("NativeMessagingHosts").join("io.github.jahidmunshi99.phdeskai.json")));
    }

    #[test]
    fn registry_keys() {
        let keys: Vec<String> = WIN_BROWSERS.iter().map(|(_, _, k)| registry_key(k)).collect();
        assert_eq!(
            keys,
            [
                r"Software\Google\Chrome\NativeMessagingHosts\io.github.jahidmunshi99.phdeskai",
                r"Software\Microsoft\Edge\NativeMessagingHosts\io.github.jahidmunshi99.phdeskai",
                r"Software\Chromium\NativeMessagingHosts\io.github.jahidmunshi99.phdeskai",
                r"Software\BraveSoftware\Brave-Browser\NativeMessagingHosts\io.github.jahidmunshi99.phdeskai",
            ]
        );
    }

    #[test]
    fn manifest_pins_the_extension() {
        let m = host_manifest(Path::new("/x/phdeskai-chrome-bridge"));
        assert_eq!(m["name"], HOST_NAME);
        assert_eq!(m["type"], "stdio");
        assert_eq!(m["path"], "/x/phdeskai-chrome-bridge");
        assert_eq!(m["allowed_origins"], json!([format!("chrome-extension://{EXTENSION_ID}/")]));
    }

    #[test]
    fn pipe_names() {
        let a = pipe_name(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);
        assert_eq!(a, r"\\.\pipe\phdeskai-chrome-0123456789abcdef0123456789abcdef");
        // Small numbers keep all 32 digits (the bridge accepts exactly 32 lowercase hex digits).
        assert_eq!(pipe_name(1), r"\\.\pipe\phdeskai-chrome-00000000000000000000000000000001");
        assert_eq!(pipe_name(u128::MAX).len(), r"\\.\pipe\phdeskai-chrome-".len() + 32);
    }

    #[test]
    fn sddl_owner_only() {
        assert_eq!(owner_only_sddl("S-1-5-21-1-2-3-1001"), "D:P(A;;GA;;;S-1-5-21-1-2-3-1001)");
    }

    #[test]
    fn sandboxed_list_reads_home() {
        let home = std::env::temp_dir().join(format!("phdeskai-sbx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join(".var/app/com.google.Chrome")).unwrap();
        std::fs::create_dir_all(home.join("snap/chromium")).unwrap();
        assert_eq!(sandboxed_under(&home), vec!["Google Chrome (Flatpak)".to_string(), "Chromium (Snap)".to_string()]);
        let _ = std::fs::remove_dir_all(&home);
    }
}
