//! Checking for, downloading and starting a newer PhDeskAI (the BH family pattern, from BHCapture):
//! a check a little after launch and every few hours, a Settings section and a tray item, a banner
//! when a new version appears. Only GitHub release assets of jahidmunshi99/PhDeskAI are downloaded, into
//! a private folder; only the file this process downloaded is ever started; nothing installs without
//! the user's click. macOS: Installer opens the .pkg, which quits PhDeskAI and reopens it. Windows: the per-user
//! NSIS `PhDeskAI-X.Y.Z-setup.exe` runs in passive mode (progress only) after PhDeskAI has stopped its engine and
//! helpers, replaces the app in place and starts it again (`/R`). Linux: PhDeskAI never installs anything; it
//! says a new version is out and opens the release page (AppImage/.deb are the user's or the package
//! manager's business).

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use phdeskai_core::update::{self, Available};
use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager};

#[derive(Clone, Serialize, Default)]
pub(crate) struct UpdateView {
    current: String,
    auto: bool,
    /// "idle" | "checking" | "uptodate" | "available" | "downloading" | "ready" | "failed"
    status: String,
    available: Option<Available>,
    error: Option<String>,
}

/// `<data>/update.json`: the automatic-check switch and its throttle.
#[derive(Clone, Serialize, Deserialize)]
struct Prefs {
    #[serde(default = "yes")]
    auto: bool,
    #[serde(default)]
    last_check: i64,
    /// The version the banner was shown for (shown once per version).
    #[serde(default)]
    notified: String,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs { auto: true, last_check: 0, notified: String::new() }
    }
}

fn yes() -> bool {
    true
}

static VIEW: Mutex<Option<UpdateView>> = Mutex::new(None);
static PREFS: Mutex<Option<Prefs>> = Mutex::new(None);
/// The installer this process downloaded. `start` runs this exact file and no other.
static DOWNLOADED: Mutex<Option<PathBuf>> = Mutex::new(None);
static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn prefs_path() -> PathBuf {
    crate::data_root().join("update.json")
}

fn prefs() -> Prefs {
    let mut g = PREFS.lock().unwrap();
    g.get_or_insert_with(|| std::fs::read(prefs_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()).clone()
}

fn set_prefs(f: impl FnOnce(&mut Prefs)) -> Result<(), String> {
    let mut p = prefs();
    f(&mut p);
    *PREFS.lock().unwrap() = Some(p.clone());
    let bytes = serde_json::to_vec_pretty(&p).map_err(|e| e.to_string())?;
    phdeskai_core::store::write_private(&prefs_path(), &bytes).map_err(|e| e.to_string())
}

fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// The version compared against GitHub. `PHDESKAI_UPDATE_AS_VERSION` (debug builds only) pretends to be
/// older, to try the flow.
fn running_version() -> String {
    #[cfg(debug_assertions)]
    if let Ok(v) = std::env::var("PHDESKAI_UPDATE_AS_VERSION") {
        return v;
    }
    env!("CARGO_PKG_VERSION").to_string()
}

fn current_view() -> UpdateView {
    let mut v = VIEW.lock().unwrap().clone().unwrap_or_else(|| UpdateView { current: running_version(), status: "idle".into(), ..Default::default() });
    v.auto = prefs().auto;
    v
}

fn set_view(app: &tauri::AppHandle, f: impl FnOnce(&mut UpdateView)) {
    let v = {
        let mut g = VIEW.lock().unwrap();
        let v = g.get_or_insert_with(|| UpdateView { current: running_version(), status: "idle".into(), ..Default::default() });
        f(v);
        v.auto = prefs().auto;
        v.clone()
    };
    let _ = app.emit_to("main", "update-state", v);
}

/// One check. Automatic checks respect the switch and the throttle and stay quiet unless they find
/// something; a manual check always runs and always reports.
pub(crate) async fn check(app: &tauri::AppHandle, manual: bool) {
    if !manual {
        let p = prefs();
        if !p.auto || now_secs() - p.last_check < update::AUTO_CHECK_MIN_SECS {
            return;
        }
        // Stamped BEFORE asking, so a failure backs off too.
        let _ = set_prefs(|p| p.last_check = now_secs());
    }
    if VIEW.lock().unwrap().as_ref().is_some_and(|v| matches!(v.status.as_str(), "downloading" | "ready" | "checking")) {
        return;
    }
    if manual {
        set_view(app, |v| {
            v.status = "checking".into();
            v.error = None;
        });
    }
    match update::fetch_latest(&running_version()).await {
        Ok(Some(a)) => {
            let a = for_this_system(a);
            let version = a.version.clone();
            let announce = !manual && prefs().notified != version;
            if announce {
                let _ = set_prefs(|p| p.notified = version.clone());
            }
            set_view(app, |v| {
                v.status = "available".into();
                v.available = Some(a);
                v.error = None;
            });
            set_tray_label(app, Some(&version));
            if announce {
                let _ = app.emit_to("main", "update-announce", version);
            }
        }
        Ok(None) => set_view(app, |v| {
            if manual || v.status == "checking" {
                v.status = "uptodate".into();
            }
            v.available = None;
        }),
        Err(e) => {
            eprintln!("PhDeskAI: update check failed: {e}");
            if manual {
                set_view(app, |v| {
                    v.status = "failed".into();
                    v.error = Some(e.to_string());
                });
            }
        }
    }
}

/// What this system may do with a new version. Linux: never an installer, only the release page (the newest
/// release, where the AppImage and .deb for every CPU are). Windows: only the NSIS `-setup.exe`.
fn for_this_system(mut a: Available) -> Available {
    let keep = match std::env::consts::OS {
        "linux" => false,
        "windows" => a.asset_name.as_deref().is_some_and(|n| n.to_ascii_lowercase().ends_with("-setup.exe")),
        _ => true,
    };
    if !keep {
        a.asset_name = None;
        a.asset_url = None;
        a.sig_url = None;
        a.asset_size = 0;
    }
    if cfg!(target_os = "linux") {
        a.page_url = update::RELEASES_PAGE.to_string();
    }
    a
}

fn set_tray_label(app: &tauri::AppHandle, version: Option<&str>) {
    let text = match version {
        Some(v) => format!("Update Available (v{v})…"),
        None => "Check for Updates…".into(),
    };
    let a = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(items) = a.try_state::<crate::TrayItems>() {
            let _ = items.update.set_text(text);
        }
    });
}

/// A check a little after launch (start-up is not slowed), then every few hours.
pub(crate) fn start_background(app: &tauri::AppHandle) {
    let a = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(10)).await;
        loop {
            check(&a, false).await;
            tokio::time::sleep(Duration::from_secs(update::POLL_SECS)).await;
        }
    });
}

#[tauri::command]
pub(crate) fn update_info() -> UpdateView {
    current_view()
}

#[tauri::command]
pub(crate) async fn update_check(app: tauri::AppHandle) {
    check(&app, true).await;
}

#[tauri::command]
pub(crate) async fn update_set_auto(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    set_prefs(|p| p.auto = enabled)?;
    set_view(&app, |_| {});
    if enabled {
        check(&app, false).await;
    }
    Ok(())
}

/// A folder only this process created (unpredictable name; `create_dir` refuses anything already
/// there, a symlink included), inside PhDeskAI's private data folder.
fn private_dir() -> Result<PathBuf, String> {
    let base = crate::data_root().join("tmp");
    phdeskai_core::store::make_private_dir(&base).map_err(|e| e.to_string())?;
    for _ in 0..8 {
        let dir = base.join(format!("update-{}", phdeskai_core::new_id()));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut b = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        if b.create(&dir).is_ok() {
            let m = std::fs::symlink_metadata(&dir).map_err(|e| e.to_string())?;
            if m.file_type().is_symlink() || !m.is_dir() {
                return Err("the download folder was not what PhDeskAI created".into());
            }
            return Ok(dir);
        }
    }
    Err("could not create a folder for the download".into())
}

/// Downloads the installer for this computer, then starts it.
#[tauri::command]
pub(crate) async fn update_install(app: tauri::AppHandle) -> Result<(), String> {
    if BUSY.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return Err("The update is already downloading.".into());
    }
    let r = install(&app).await;
    BUSY.store(false, std::sync::atomic::Ordering::SeqCst);
    if let Err(e) = &r {
        set_view(&app, |v| {
            v.status = "failed".into();
            v.error = Some(e.clone());
        });
    }
    r
}

async fn install(app: &tauri::AppHandle) -> Result<(), String> {
    let avail = VIEW.lock().unwrap().as_ref().and_then(|v| v.available.clone()).ok_or("No update is waiting.")?;
    set_view(app, |v| {
        v.status = "downloading".into();
        v.error = None;
    });
    let dir = private_dir()?;
    let path = match update::download(&avail, &dir, &tokio_util::sync::CancellationToken::new()).await {
        Ok(p) => p,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e.to_string());
        }
    };
    *DOWNLOADED.lock().unwrap() = Some(path.clone());
    set_view(app, |v| v.status = "ready".into());
    // Windows: the installer replaces files PhDeskAI and its helpers have open. Everything PhDeskAI started is
    // stopped first (the model is unloaded the normal way), then the installer starts and PhDeskAI quits.
    #[cfg(windows)]
    {
        crate::stop_helpers(app).await;
        start(&path)?;
        let a = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            a.exit(0);
        });
        Ok(())
    }
    #[cfg(not(windows))]
    {
        start(&path)?;
        // PhDeskAI keeps running while Installer is open; if it is cancelled, the update stays on offer.
        let a = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            set_view(&a, |v| {
                if v.status == "ready" {
                    v.status = "available".into();
                }
            });
        });
        Ok(())
    }
}

/// Hands the downloaded installer to the system. Only ever the exact file `install` just saved.
fn start(path: &std::path::Path) -> Result<(), String> {
    if DOWNLOADED.lock().unwrap().as_deref() != Some(path) {
        return Err("that file was not downloaded by PhDeskAI; refusing to run it".into());
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    // Per system: the .pkg on macOS, the NSIS setup .exe on Windows; Linux never installs (see for_this_system).
    let wanted = if cfg!(target_os = "macos") { "pkg" } else if cfg!(windows) { "exe" } else { "" };
    if ext.is_empty() || ext != wanted {
        return Err(format!("{ext} is not an installer for this computer"));
    }
    #[cfg(debug_assertions)]
    if std::env::var_os("PHDESKAI_UPDATE_NO_START").is_some() {
        eprintln!("PhDeskAI: test build, not starting {}", path.display());
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    std::process::Command::new("/usr/bin/open").arg(path).spawn().map_err(|e| format!("could not open the installer: {e}"))?;
    // Tauri's NSIS installer: /P = passive (a progress window, no questions; it closes a PhDeskAI that is still
    // running), /R = start PhDeskAI again when it is done. Per-user install: no administrator prompt.
    #[cfg(windows)]
    std::process::Command::new(path).args(["/P", "/R"]).spawn().map_err(|e| format!("could not start the installer: {e}"))?;
    #[cfg(not(any(target_os = "macos", windows)))]
    return Err("PhDeskAI does not install updates on this system; use the download page.".into());
    #[cfg(any(target_os = "macos", windows))]
    Ok(())
}

/// What's New: the release page, on github.com only.
#[tauri::command]
pub(crate) fn update_open_page(app: tauri::AppHandle) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let url = VIEW.lock().unwrap().as_ref().and_then(|v| v.available.as_ref().map(|a| a.page_url.clone())).unwrap_or_else(|| update::RELEASES_PAGE.to_string());
    if !url.starts_with("https://github.com/") || !update::is_trusted_download(&url) {
        return Err("that link is not on github.com".into());
    }
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

/// The tray's "Check for Updates…": opens PhDeskAI on its update section and checks.
pub(crate) fn from_tray(app: &tauri::AppHandle) {
    crate::show_main(app);
    let _ = app.emit_to("main", "open-updates", ());
    let a = app.clone();
    tauri::async_runtime::spawn(async move { check(&a, true).await });
}
