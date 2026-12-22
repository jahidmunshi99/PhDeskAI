//! The browser panel: a web view placed inside the main window, over the area the React pane leaves for it.
//! It has its own cookie store (never PhDeskAI's), cannot call PhDeskAI's commands (see the invoke guard in lib.rs),
//! loads only http(s) and never downloads. Tabs: one web view each, only the active one is shown; the AI
//! works in the active tab. "New window" links open a new tab (at most MAX_TABS, then in place).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use phdeskai_core::browser::{BoxFut, Browser, View};
use phdeskai_core::{Error, Result};
use serde::Serialize;
use tauri::webview::{NewWindowResponse, PageLoadEvent, WebviewBuilder};
use tauri::{AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, Url, Webview, WebviewUrl};

const MAX_TABS: usize = 12;
const LOAD_TIMEOUT: Duration = Duration::from_secs(20);
const EVAL_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Default, serde::Deserialize, Debug)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// Height of PhDeskAI's page viewport (window.innerHeight): the title bar may cover the top of the
    /// main web view, so page coordinates start that much lower in the window.
    #[serde(default)]
    pub vh: f64,
}

#[derive(Clone, Serialize)]
pub struct TabInfo {
    pub id: u32,
    pub title: String,
    pub url: String,
}

#[derive(Clone, Serialize)]
pub struct BrowserState {
    pub open: bool,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub tabs: Vec<TabInfo>,
    pub active: Option<u32>,
    /// How the page is shown now (the AI's browser_resize wins over the user's size menu while it lasts).
    pub view: View,
    /// The user's own pick in the panel's size menu.
    pub user_view: View,
}

/// One tab: its web view and its load counters.
#[derive(Clone)]
pub(crate) struct Tab {
    id: u32,
    view: Webview,
    /// Bumped on every finished page load.
    loads: Arc<AtomicU64>,
    loading: Arc<AtomicBool>,
    title: Arc<Mutex<String>>,
}

impl Tab {
    fn url(&self) -> String {
        self.view.url().ok().filter(allowed_scheme).map(|u| u.to_string()).unwrap_or_default()
    }
}

pub struct BrowserHost {
    app: AppHandle,
    tabs: Mutex<Vec<Tab>>,
    active: Mutex<Option<u32>>,
    next_id: AtomicU64,
    /// Tabs being made right now (counted against MAX_TABS until they are in `tabs`).
    making: AtomicU64,
    rect: Mutex<Option<Rect>>,
    /// Origins the user went to by typing in the panel's address bar.
    user_origins: Mutex<std::collections::HashSet<String>>,
    /// Things the AI should hear about after its next step (a link opened a new tab).
    notes: Arc<Mutex<Vec<String>>>,
    /// Windows: the page views stay hidden while the screenshot overlay covers PhDeskAI's window (a native page
    /// view would sit on top of it).
    held_back: AtomicBool,
    /// Set by the AI (browser_resize), cleared when its answer ends.
    ai_view: Mutex<View>,
    /// Set by the user in the panel's size menu.
    user_view: Mutex<View>,
}

fn allowed_scheme(u: &Url) -> bool {
    matches!(u.scheme(), "http" | "https") || u.as_str() == "about:blank"
}

/// macOS 14+ can keep a separate, persistent store per id; older systems get a private one (forgotten on quit)
/// rather than sharing PhDeskAI's own store.
#[cfg(target_os = "macos")]
fn separate_store(b: WebviewBuilder<tauri::Wry>) -> WebviewBuilder<tauri::Wry> {
    let major = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", "kern.osproductversion"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).split('.').next().and_then(|m| m.trim().parse::<u32>().ok()))
        .unwrap_or(0);
    if major >= 14 {
        // Fixed id = the same browser profile on every launch (sign-ins are kept).
        b.profile_identifier(*b"PhDk-browser-v1\0")
    } else {
        b.incognito(true)
    }
}

#[cfg(not(target_os = "macos"))]
fn separate_store(b: WebviewBuilder<tauri::Wry>) -> WebviewBuilder<tauri::Wry> {
    b.data_directory(crate::data_root().join("browser"))
}

impl BrowserHost {
    pub fn new(app: AppHandle) -> Arc<Self> {
        Arc::new(BrowserHost {
            app,
            tabs: Mutex::new(Vec::new()),
            active: Mutex::new(None),
            next_id: AtomicU64::new(1),
            making: AtomicU64::new(0),
            rect: Mutex::new(None),
            user_origins: Mutex::new(Default::default()),
            notes: Arc::new(Mutex::new(Vec::new())),
            held_back: AtomicBool::new(false),
            ai_view: Mutex::new(View::default()),
            user_view: Mutex::new(View::default()),
        })
    }

    /// The view in effect: the AI's while it set one, else the user's.
    fn effective_view(&self) -> View {
        let ai = self.ai_view.lock().unwrap().clone();
        if ai.is_default() { self.user_view.lock().unwrap().clone() } else { ai }
    }

    /// The user's pick in the panel's size menu (Mobile / Tablet / Desktop / Custom, light / dark).
    pub fn set_user_view(&self, v: View) {
        *self.user_view.lock().unwrap() = v;
        self.apply_view();
    }

    /// Re-places the active tab and sets light/dark on every tab.
    fn apply_view(&self) {
        let v = self.effective_view();
        let rect = *self.rect.lock().unwrap();
        let active = *self.active.lock().unwrap();
        for t in self.all_tabs() {
            set_scheme(&t.view, v.scheme.as_deref());
            if Some(t.id) == active {
                self.place(&t.view, rect);
            }
        }
        BrowserHost::emit_state(&self.app);
    }

    /// The tabs as they are now. Anything that talks to a web view works on this copy, never under the lock:
    /// off the main thread such calls wait for the main thread, which may itself be waiting for the lock
    /// (a layout report, a page-load event), and PhDeskAI would freeze.
    fn all_tabs(&self) -> Vec<Tab> {
        self.tabs.lock().unwrap().clone()
    }

    fn active_tab(&self) -> Option<Tab> {
        let id = (*self.active.lock().unwrap())?;
        self.tabs.lock().unwrap().iter().find(|t| t.id == id).cloned()
    }

    pub fn state(&self) -> BrowserState {
        let tabs = self.all_tabs();
        let active = *self.active.lock().unwrap();
        let cur = tabs.iter().find(|t| Some(t.id) == active);
        BrowserState {
            open: cur.is_some(),
            url: cur.map(Tab::url).unwrap_or_default(),
            title: cur.map(|t| t.title.lock().unwrap().clone()).unwrap_or_default(),
            loading: cur.map(|t| t.loading.load(Ordering::SeqCst)).unwrap_or(false),
            tabs: tabs.iter().map(|t| TabInfo { id: t.id, title: t.title.lock().unwrap().clone(), url: t.url() }).collect(),
            active,
            view: self.effective_view(),
            user_view: self.user_view.lock().unwrap().clone(),
        }
    }

    fn emit_state(app: &AppHandle) {
        if let Some(h) = app.try_state::<Arc<BrowserHost>>() {
            let _ = app.emit_to("main", "browser-state", h.state());
        }
    }

    /// The active tab, made on first use.
    fn view(&self) -> Result<Tab> {
        if let Some(t) = self.active_tab() {
            return Ok(t);
        }
        self.new_tab(None)
    }

    /// Opens a new tab (blank, or at `url`, which the caller has checked) and makes it the active one.
    /// Never call it on the main thread (a synchronous command): on Windows making a web view there deadlocks.
    pub fn new_tab(&self, url: Option<Url>) -> Result<Tab> {
        {
            // Checked and reserved under the tabs lock: many "new window" calls at once cannot pass together.
            let tabs = self.tabs.lock().unwrap();
            if tabs.len() + self.making.load(Ordering::SeqCst) as usize >= MAX_TABS {
                return Err(Error::msg(format!("At most {MAX_TABS} tabs; close one first.")));
            }
            self.making.fetch_add(1, Ordering::SeqCst);
        }
        let made = self.make_tab(url);
        self.making.fetch_sub(1, Ordering::SeqCst);
        let tab = made?;
        self.activate(tab.id);
        Ok(tab)
    }

    fn make_tab(&self, url: Option<Url>) -> Result<Tab> {
        let win = self.app.get_window("main").ok_or_else(|| Error::msg("the PhDeskAI window is not open"))?;
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) as u32;
        let (loads, loading, title) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(String::new())));
        let (l2, g2, t2, app) = (loads.clone(), loading.clone(), title.clone(), self.app.clone());
        let app2 = self.app.clone();
        let notes = self.notes.clone();
        let label = format!("browser-{id}");
        let label2 = label.clone();
        let b = WebviewBuilder::new(&label, WebviewUrl::External(url.unwrap_or_else(|| Url::parse("about:blank").unwrap())))
            // Runs before any page script: keeps the browser's own functions safe from the page.
            .initialization_script(phdeskai_core::browser::INIT_JS)
            .on_navigation(allowed_scheme)
            .on_new_window(move |url, _| {
                // Links that would open a new window open in a new tab (or here, when there are too many).
                if matches!(url.scheme(), "http" | "https") {
                    let app = app2.clone();
                    let here = label2.clone();
                    // Not inside this callback: making a web view waits for the main thread.
                    let notes = notes.clone();
                    tauri::async_runtime::spawn(async move {
                        let Some(h) = app.try_state::<Arc<BrowserHost>>() else { return };
                        let shown: String = url.as_str().chars().take(300).collect();
                        let note = match h.new_tab(Some(url.clone())) {
                            Ok(t) => format!("The page opened a new tab (#{}) at {shown}; PhDeskAI now works in that tab (browser_tabs switches back).", t.id),
                            Err(_) => {
                                if let Some(v) = app.get_webview(&here) {
                                    let _ = v.navigate(url);
                                }
                                format!("The page wanted a new tab for {shown}; there were too many, so it opened in the same tab.")
                            }
                        };
                        let mut n = notes.lock().unwrap();
                        if n.len() < 20 {
                            n.push(note);
                        }
                    });
                }
                NewWindowResponse::Deny
            })
            .on_download(|_, _| false)
            .on_page_load(move |wv, p| {
                match p.event() {
                    PageLoadEvent::Started => g2.store(true, Ordering::SeqCst),
                    PageLoadEvent::Finished => {
                        g2.store(false, Ordering::SeqCst);
                        l2.fetch_add(1, Ordering::SeqCst);
                        // Linux sets light/dark with a page script: every new page needs it again.
                        #[cfg(target_os = "linux")]
                        if let Some(h) = app.try_state::<Arc<BrowserHost>>() {
                            if let Some(s) = h.effective_view().scheme {
                                set_scheme(&wv, Some(&s));
                            }
                        }
                        let (title, app) = (t2.clone(), app.clone());
                        let _ = wv.eval_with_callback("document.title", move |t| {
                            *title.lock().unwrap() = serde_json::from_str::<String>(&t).unwrap_or_default();
                            BrowserHost::emit_state(&app);
                        });
                    }
                }
                BrowserHost::emit_state(&app);
            });
        let b = separate_store(b);
        let r = self.rect.lock().unwrap().unwrap_or(Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0, vh: 0.0 });
        let (ox, oy) = self.origin(r.vh);
        let v = win.add_child(b, LogicalPosition::new(r.x + ox, r.y + oy), LogicalSize::new(r.w.max(1.0), r.h.max(1.0))).map_err(|e| Error::msg(format!("could not open the browser: {e}")))?;
        if let Some(s) = self.effective_view().scheme {
            set_scheme(&v, Some(&s));
        }
        let tab = Tab { id, view: v, loads, loading, title };
        self.tabs.lock().unwrap().push(tab.clone());
        Ok(tab)
    }

    /// Shows tab `id` and hides the others.
    fn activate(&self, id: u32) {
        *self.active.lock().unwrap() = Some(id);
        for t in self.all_tabs() {
            // Read for each tab: another tab may be picked, or the panel moved, meanwhile.
            if Some(t.id) == *self.active.lock().unwrap() {
                let rect = *self.rect.lock().unwrap();
                self.place(&t.view, rect);
            } else {
                let _ = t.view.hide();
            }
        }
        BrowserHost::emit_state(&self.app);
    }

    pub fn select_tab(&self, id: u32) -> Result<()> {
        if !self.tabs.lock().unwrap().iter().any(|t| t.id == id) {
            return Err(Error::msg("that tab is closed"));
        }
        self.activate(id);
        Ok(())
    }

    pub fn close_tab(&self, id: u32) {
        let (gone, next) = {
            let mut tabs = self.tabs.lock().unwrap();
            let Some(i) = tabs.iter().position(|t| t.id == id) else { return };
            let gone = tabs.remove(i);
            let next = tabs.get(i.min(tabs.len().saturating_sub(1))).map(|t| t.id);
            (gone, next)
        };
        let _ = gone.view.close();
        let was_active = *self.active.lock().unwrap() == Some(id);
        if was_active {
            *self.active.lock().unwrap() = None;
            if let Some(n) = next {
                self.activate(n);
            }
        }
        BrowserHost::emit_state(&self.app);
    }

    fn place(&self, v: &Webview, rect: Option<Rect>) {
        if self.held_back.load(Ordering::SeqCst) {
            let _ = v.hide();
            return;
        }
        match rect {
            Some(r) if r.w >= 1.0 && r.h >= 1.0 => {
                let (ox, oy) = self.origin(r.vh);
                // A chosen size is drawn scaled to fit the panel (centred, top-aligned): the view gets the fitted
                // box and the page zoom makes its CSS viewport exactly width × height.
                let (x, w, h, zoom) = match self.effective_view() {
                    View { width: Some(cw), height: Some(ch), .. } => {
                        let (cw, ch) = (cw as f64, ch as f64);
                        let s = (r.w / cw).min(r.h / ch).min(1.0);
                        let (w, h) = ((cw * s).max(1.0), (ch * s).max(1.0));
                        (r.x + (r.w - w) / 2.0, w, h, s)
                    }
                    _ => (r.x, r.w, r.h, 1.0),
                };
                let _ = v.set_position(LogicalPosition::new(x + ox, r.y + oy));
                let _ = v.set_size(LogicalSize::new(w, h));
                let _ = v.set_zoom(zoom);
                let _ = v.show();
            }
            _ => {
                let _ = v.hide();
            }
        }
    }

    /// Where PhDeskAI's own page starts inside the window (below the title bar), in logical points: the pane
    /// reports positions relative to that page, the child view is placed relative to the window.
    fn origin(&self, page_h: f64) -> (f64, f64) {
        let Some(main) = self.app.get_webview("main") else { return (0.0, 0.0) };
        let scale = main.window().scale_factor().unwrap_or(1.0);
        let (x, y) = main.position().map(|p| (p.x as f64 / scale, p.y as f64 / scale)).unwrap_or((0.0, 0.0));
        let h = main.size().map(|s| s.height as f64 / scale).unwrap_or(0.0);
        // The page's viewport ends at the view's bottom; whatever is missing at its top is the title bar.
        let covered = if page_h > 0.0 && h > page_h { h - page_h } else { 0.0 };
        (x, y + covered)
    }

    /// The React pane reports where the page area is (window coordinates) or that it is hidden.
    pub fn layout(&self, rect: Option<Rect>) {
        *self.rect.lock().unwrap() = rect;
        if let Some(t) = self.active_tab() {
            self.place(&t.view, rect);
        }
    }

    /// Hides the page views while PhDeskAI's window shows the screenshot overlay, and puts them back after.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn hold_back(&self, on: bool) {
        self.held_back.store(on, Ordering::SeqCst);
        let rect = *self.rect.lock().unwrap();
        if let Some(t) = self.active_tab() {
            self.place(&t.view, rect);
        }
    }

    /// Asks the app to show the browser pane (it then reports the layout).
    fn reveal(&self) {
        let _ = self.app.emit_to("main", "browser-reveal", ());
    }

    async fn wait_load(t: &Tab, before: u64) {
        let until = tokio::time::Instant::now() + LOAD_TIMEOUT;
        while t.loads.load(Ordering::SeqCst) == before && tokio::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await; // let scripts draw the page
    }

    /// The user's own navigation from the pane (no approval: they typed it): an address, or words to search for.
    pub async fn go(&self, typed: &str) -> Result<()> {
        let (url, origin) = phdeskai_core::browser::address_or_search(typed)?;
        let v = self.view()?.view;
        self.reveal();
        if let Some(origin) = origin {
            self.user_origins.lock().unwrap().insert(origin);
        }
        v.navigate(Url::parse(&url).map_err(|e| Error::msg(e.to_string()))?).map_err(|e| Error::msg(e.to_string()))?;
        Ok(())
    }

    pub fn nav(&self, action: &str) -> Result<()> {
        let Some(v) = self.active_tab().map(|t| t.view) else { return Ok(()) };
        match action {
            "back" => v.eval("history.back()"),
            "forward" => v.eval("history.forward()"),
            "reload" => v.reload(),
            _ => return Err(Error::msg("unknown action")),
        }
        .map_err(|e| Error::msg(e.to_string()))
    }

    /// The active tab's address (http/https only), for "Copy link" and "Open in your browser".
    /// A PNG of what the active tab shows now (its visible part).
    pub async fn snapshot(&self) -> Result<Vec<u8>> {
        let tab = self.active_tab().ok_or_else(|| Error::msg("No page is open."))?;
        snapshot_png(&tab.view).await
    }

    pub fn active_url(&self) -> Option<String> {
        self.active_tab().map(|t| t.url()).filter(|u| u.starts_with("http://") || u.starts_with("https://"))
    }

    pub fn close_others(&self) {
        let keep = *self.active.lock().unwrap();
        let ids: Vec<u32> = self.tabs.lock().unwrap().iter().map(|t| t.id).filter(|id| Some(*id) != keep).collect();
        for id in ids {
            self.close_tab(id);
        }
    }

    /// Forgets the browser's sign-ins, cookies, cache and site storage (its own store only, never PhDeskAI's).
    pub fn clear_data(&self) -> Result<()> {
        let tab = self.tabs.lock().unwrap().first().cloned();
        let (tab, temporary) = match tab {
            Some(t) => (t, false),
            None => (self.new_tab(None)?, true),
        };
        let r = tab.view.clear_all_browsing_data().map_err(|e| Error::msg(format!("could not clear: {e}")));
        if temporary {
            self.close_tab(tab.id);
        } else {
            for t in self.all_tabs() {
                let _ = t.view.reload();
            }
        }
        self.user_origins.lock().unwrap().clear();
        r
    }

    /// Closes every tab (the cookie store stays).
    pub fn close(&self) {
        let tabs: Vec<Tab> = std::mem::take(&mut *self.tabs.lock().unwrap());
        *self.active.lock().unwrap() = None;
        for t in tabs {
            let _ = t.view.close();
        }
        BrowserHost::emit_state(&self.app);
    }
}

impl BrowserHost {
    /// Runs a script in the tab and returns its answer (JSON text).
    async fn run_js(t: &Tab, js: &str) -> Result<String> {
        let (tx, rx) = tokio::sync::oneshot::channel::<String>();
        let tx = Mutex::new(Some(tx));
        t.view
            .eval_with_callback(js, move |r| {
                if let Some(tx) = tx.lock().unwrap().take() {
                    let _ = tx.send(r);
                }
            })
            .map_err(|e| Error::msg(e.to_string()))?;
        tokio::time::timeout(EVAL_TIMEOUT, rx).await.map_err(|_| Error::msg("the page did not answer in time"))?.map_err(|_| Error::msg("the page closed"))
    }
}

/// Light or dark (`prefers-color-scheme`) for one page view; None = the system's.
#[cfg(target_os = "macos")]
fn set_scheme(view: &Webview, scheme: Option<&str>) {
    let scheme = scheme.map(str::to_string);
    let _ = view.with_webview(move |pw| {
        use objc2_app_kit::{NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua};
        use objc2_web_kit::WKWebView;
        let wk = pw.inner() as *const WKWebView;
        let Some(wk) = (unsafe { wk.as_ref() }) else { return };
        // A view's own appearance is what WebKit reports as prefers-color-scheme.
        let look = match scheme.as_deref() {
            Some("dark") => NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }),
            Some("light") => NSAppearance::appearanceNamed(unsafe { NSAppearanceNameAqua }),
            _ => None,
        };
        wk.setAppearance(look.as_deref());
    });
}

/// Windows: WebView2's preferred colour scheme of the browser's profile (PhDeskAI's browser has its own data folder).
#[cfg(windows)]
fn set_scheme(view: &Webview, scheme: Option<&str>) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2_13, COREWEBVIEW2_PREFERRED_COLOR_SCHEME_AUTO, COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK, COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT,
    };
    use windows::core::Interface;
    let value = match scheme {
        Some("dark") => COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK,
        Some("light") => COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT,
        _ => COREWEBVIEW2_PREFERRED_COLOR_SCHEME_AUTO,
    };
    let _ = view.with_webview(move |pw| {
        let _ = (|| -> windows::core::Result<()> {
            let core = unsafe { pw.controller().CoreWebView2()? };
            let c13: ICoreWebView2_13 = core.cast()?;
            let profile = unsafe { c13.Profile()? };
            unsafe { profile.SetPreferredColorScheme(value) }
        })();
    });
}

/// Linux: WebKitGTK has no per-view setting, so a page script switches the page's colour-scheme media rules and
/// `matchMedia`, and puts the originals back for "system". Stylesheets of other sites cannot be read by a page
/// script: those keep the system's choice.
#[cfg(target_os = "linux")]
fn set_scheme(view: &Webview, scheme: Option<&str>) {
    let want = match scheme {
        Some("dark") => "\"dark\"",
        Some("light") => "\"light\"",
        _ => "null",
    };
    let _ = view.eval(SCHEME_JS.replace("__WANT__", want));
}

#[cfg(target_os = "linux")]
const SCHEME_JS: &str = r#"(() => {
  const want = __WANT__;
  const st = window.__phdeskaiScheme || (window.__phdeskaiScheme = { orig: new WeakMap(), mm: window.matchMedia.bind(window) });
  const swap = (text) => text.replace(/\(\s*prefers-color-scheme\s*:\s*(dark|light)\s*\)/gi, (_, s) => (s.toLowerCase() === want ? "(min-width: 0px)" : "(max-width: 0px)"));
  const walk = (rules) => {
    for (const r of rules) {
      if (r.media && r.cssRules) {
        if (!st.orig.has(r)) st.orig.set(r, r.media.mediaText);
        const o = st.orig.get(r);
        if (/prefers-color-scheme/i.test(o)) r.media.mediaText = want ? swap(o) : o;
      }
      if (r.cssRules) walk(r.cssRules);
    }
  };
  for (const s of document.styleSheets) { try { walk(s.cssRules); } catch (e) {} }
  window.matchMedia = want ? (q) => st.mm(swap(String(q))) : st.mm;
  document.documentElement.style.colorScheme = want || "";
})()"#;

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
fn set_scheme(_view: &Webview, _scheme: Option<&str>) {}

impl Browser for BrowserHost {
    fn set_view<'a>(&'a self, v: &'a View) -> BoxFut<'a, String> {
        Box::pin(async move {
            *self.ai_view.lock().unwrap() = v.clone();
            if !v.is_default() {
                self.reveal();
            }
            self.apply_view();
            // Give the page a moment to lay itself out at the new size.
            tokio::time::sleep(Duration::from_millis(400)).await;
            Ok(self.effective_view().describe())
        })
    }

    fn navigate<'a>(&'a self, url: &'a str) -> BoxFut<'a, ()> {
        Box::pin(async move {
            let (url, _) = phdeskai_core::browser::check_url(url)?;
            let t = self.view()?;
            self.reveal();
            let before = t.loads.load(Ordering::SeqCst);
            t.view.navigate(Url::parse(&url).map_err(|e| Error::msg(e.to_string()))?).map_err(|e| Error::msg(e.to_string()))?;
            Self::wait_load(&t, before).await;
            Ok(())
        })
    }

    fn back(&self) -> BoxFut<'_, ()> {
        Box::pin(async move {
            let t = self.view()?;
            let before = t.loads.load(Ordering::SeqCst);
            t.view.eval("history.back()").map_err(|e| Error::msg(e.to_string()))?;
            tokio::time::sleep(Duration::from_millis(500)).await;
            if t.loading.load(Ordering::SeqCst) {
                Self::wait_load(&t, before).await;
            }
            Ok(())
        })
    }

    fn eval<'a>(&'a self, js: &'a str) -> BoxFut<'a, String> {
        Box::pin(async move {
            let t = self.view()?;
            let before = t.loads.load(Ordering::SeqCst);
            let out = Self::run_js(&t, js).await?;
            // A click or Enter may start loading a new page: give it time to arrive.
            tokio::time::sleep(Duration::from_millis(600)).await;
            if t.loading.load(Ordering::SeqCst) {
                Self::wait_load(&t, before).await;
            }
            Ok(out)
        })
    }

    fn current_url(&self) -> String {
        self.state().url
    }

    fn user_opened(&self, origin: &str) -> bool {
        self.user_origins.lock().unwrap().contains(origin)
    }

    fn screenshot(&self) -> BoxFut<'_, (Vec<u8>, Option<(f64, f64)>)> {
        Box::pin(async move {
            let t = self.view()?;
            Ok((snapshot_png(&t.view).await?, None))
        })
    }

    fn peek<'a>(&'a self, js: &'a str) -> BoxFut<'a, String> {
        Box::pin(async move { Self::run_js(&self.view()?, js).await })
    }

    fn tabs(&self) -> BoxFut<'_, Vec<phdeskai_core::browser::TabEntry>> {
        Box::pin(async move {
            let s = self.state();
            Ok(s.tabs.into_iter().map(|t| phdeskai_core::browser::TabEntry { id: t.id as u64, current: Some(t.id) == s.active, url: t.url, title: t.title }).collect())
        })
    }

    fn tab_switch(&self, id: u64) -> BoxFut<'_, ()> {
        Box::pin(async move {
            let id = u32::try_from(id).map_err(|_| Error::msg("there is no such tab"))?;
            self.select_tab(id)?;
            self.reveal();
            Ok(())
        })
    }

    fn tab_close(&self, id: u64) -> BoxFut<'_, ()> {
        Box::pin(async move {
            let id = u32::try_from(id).map_err(|_| Error::msg("there is no such tab"))?;
            if !self.tabs.lock().unwrap().iter().any(|t| t.id == id) {
                return Err(Error::msg("there is no such tab"));
            }
            self.close_tab(id);
            Ok(())
        })
    }

    fn tab_new(&self) -> BoxFut<'_, ()> {
        Box::pin(async move {
            self.new_tab(None)?;
            self.reveal();
            Ok(())
        })
    }

    fn take_notes(&self) -> Vec<String> {
        std::mem::take(&mut *self.notes.lock().unwrap())
    }
}

#[cfg(target_os = "macos")]
async fn snapshot_png(view: &Webview) -> Result<Vec<u8>> {
    use block2::RcBlock;
    use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSImage};
    use objc2_foundation::{NSDictionary, NSError};
    use objc2_web_kit::WKWebView;
    let (tx, rx) = tokio::sync::oneshot::channel::<Result<Vec<u8>>>();
    let tx = std::sync::Mutex::new(Some(tx));
    view.with_webview(move |pw| {
        // Runs on the main thread; the completion handler is called there too.
        let wk = pw.inner() as *const WKWebView;
        if wk.is_null() {
            if let Some(t) = tx.lock().unwrap().take() {
                let _ = t.send(Err(Error::msg("no page view")));
            }
            return;
        }
        let tx = std::sync::Arc::new(tx);
        let block = RcBlock::new(move |img: *mut NSImage, _err: *mut NSError| {
            let out = (|| -> Result<Vec<u8>> {
                let img = unsafe { img.as_ref() }.ok_or_else(|| Error::msg("the page could not be captured"))?;
                let tiff = img.TIFFRepresentation().ok_or_else(|| Error::msg("the page could not be captured"))?;
                let rep = NSBitmapImageRep::imageRepWithData(&tiff).ok_or_else(|| Error::msg("the page could not be captured"))?;
                let png = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }.ok_or_else(|| Error::msg("the page could not be captured"))?;
                Ok(png.to_vec())
            })();
            if let Some(t) = tx.lock().unwrap().take() {
                let _ = t.send(out);
            }
        });
        unsafe { (*wk).takeSnapshotWithConfiguration_completionHandler(None, &block) };
    })
    .map_err(|e| Error::msg(e.to_string()))?;
    tokio::time::timeout(std::time::Duration::from_secs(15), rx).await.map_err(|_| Error::msg("the page did not answer"))?.map_err(|_| Error::msg("the page could not be captured"))?
}

/// Windows: WebView2's own picture of the page (`ICoreWebView2::CapturePreview`, PNG), the counterpart of
/// WKWebView's snapshot: what the view shows, no screen permission involved.
#[cfg(windows)]
async fn snapshot_png(view: &Webview) -> Result<Vec<u8>> {
    use webview2_com::CapturePreviewCompletedHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG;
    use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
    use windows::Win32::System::Com::{IStream, STREAM_SEEK_SET};

    /// Everything written into the in-memory stream, from its start.
    fn read_all(stream: &IStream) -> windows::core::Result<Vec<u8>> {
        let mut out = Vec::new();
        unsafe { stream.Seek(0, STREAM_SEEK_SET, None)? };
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let mut got = 0u32;
            unsafe { stream.Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut got)).ok()? };
            if got == 0 {
                break;
            }
            out.extend_from_slice(&buf[..got as usize]);
            if out.len() > 200 * 1024 * 1024 {
                return Err(windows::core::Error::from(windows::Win32::Foundation::E_OUTOFMEMORY));
            }
        }
        Ok(out)
    }

    type Tx = Arc<Mutex<Option<tokio::sync::oneshot::Sender<Result<Vec<u8>>>>>>;
    fn send(tx: &Tx, r: Result<Vec<u8>>) {
        if let Some(t) = tx.lock().unwrap().take() {
            let _ = t.send(r);
        }
    }
    let (t, rx) = tokio::sync::oneshot::channel::<Result<Vec<u8>>>();
    let tx: Tx = Arc::new(Mutex::new(Some(t)));
    let tx_outer = tx.clone();
    view.with_webview(move |pw| {
        // Runs on the main thread; WebView2 calls the handler there too.
        let started = (|| -> windows::core::Result<()> {
            let core = unsafe { pw.controller().CoreWebView2()? };
            let stream: IStream = unsafe { CreateStreamOnHGlobal(Default::default(), true)? };
            let (s2, tx2) = (stream.clone(), tx.clone());
            let handler = CapturePreviewCompletedHandler::create(Box::new(move |res| {
                let out = res.and_then(|_| read_all(&s2)).map_err(|e| Error::msg(format!("the page could not be captured ({e})")));
                send(&tx2, out.and_then(|b| if b.is_empty() { Err(Error::msg("the page could not be captured")) } else { Ok(b) }));
                Ok(())
            }));
            unsafe { core.CapturePreview(COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG, &stream, &handler) }
        })();
        if let Err(e) = started {
            send(&tx, Err(Error::msg(format!("the page could not be captured ({e})"))));
        }
    })
    .map_err(|e| Error::msg(e.to_string()))?;
    let r = tokio::time::timeout(std::time::Duration::from_secs(15), rx).await;
    drop(tx_outer);
    r.map_err(|_| Error::msg("the page did not answer"))?.map_err(|_| Error::msg("the page could not be captured"))?
}

/// Linux: WebKitGTK's own snapshot of the visible part of the page, as PNG.
#[cfg(target_os = "linux")]
async fn snapshot_png(view: &Webview) -> Result<Vec<u8>> {
    use webkit2gtk::{SnapshotOptions, SnapshotRegion, WebViewExt};
    type Tx = Arc<Mutex<Option<tokio::sync::oneshot::Sender<Result<Vec<u8>>>>>>;
    fn send(tx: &Tx, r: Result<Vec<u8>>) {
        if let Some(t) = tx.lock().unwrap().take() {
            let _ = t.send(r);
        }
    }
    let (t, rx) = tokio::sync::oneshot::channel::<Result<Vec<u8>>>();
    let tx: Tx = Arc::new(Mutex::new(Some(t)));
    let tx_outer = tx.clone();
    view.with_webview(move |pw| {
        // Runs on the GTK main thread; the callback comes from the same main loop.
        let wv = pw.inner();
        let tx2 = tx.clone();
        wv.snapshot(SnapshotRegion::Visible, SnapshotOptions::NONE, None::<&webkit2gtk::gio::Cancellable>, move |res| {
            let out = (|| -> Result<Vec<u8>> {
                let surface = res.map_err(|e| Error::msg(format!("the page could not be captured ({e})")))?;
                let img = cairo::ImageSurface::try_from(surface).map_err(|_| Error::msg("the page could not be captured"))?;
                let mut png = Vec::new();
                img.write_to_png(&mut png).map_err(|e| Error::msg(format!("the page could not be captured ({e})")))?;
                Ok(png)
            })();
            send(&tx2, out);
        });
    })
    .map_err(|e| Error::msg(e.to_string()))?;
    let r = tokio::time::timeout(std::time::Duration::from_secs(15), rx).await;
    drop(tx_outer);
    r.map_err(|_| Error::msg("the page did not answer"))?.map_err(|_| Error::msg("the page could not be captured"))?
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
async fn snapshot_png(_view: &Webview) -> Result<Vec<u8>> {
    Err(Error::msg("Saving a screenshot is not available on this system."))
}
