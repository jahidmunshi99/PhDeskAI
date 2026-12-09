//! The Tauri shell for BHAI: owns the window, the data directory and the IPC commands. Every decision
//! lives in `bhai-core`.
//!
//! Trust boundary: the webview is our own code, but everything it shows comes from a model that may have
//! read hostile text. So the webview is never trusted with a path or a root: project roots come only from
//! the native folder dialog here, every model path is confined by `bhai_core::paths`, and the API key never
//! leaves Rust.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

mod browser_host;
mod chrome_link;
mod engine_host;
mod terminal;
mod updater;

use bhai_core::agent::{self, Approvals, Decision, Event, Host, RunCtx};
use bhai_core::engine::{Engine, EngineStatus, LocalModel};
use bhai_core::llm::{self, ModelInfo};
use bhai_core::model::{Attachment, Chat, ChatMeta, Message, Mode, Project, Role, Settings, SettingsUpdate, SettingsView};
use bhai_core::paths::ProjectRoot;
use bhai_core::store::{self, Store};
use bhai_core::{new_id, now_ms, tools};
use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tauri::{Manager, State};
use tokio_util::sync::CancellationToken;

const MAX_IMAGES: usize = 12;
const MAX_IMAGE_BYTES: usize = 24 * 1024 * 1024;
const MAX_ATTACH_CHARS: usize = 200_000;
const MAX_MENTIONS: usize = 12;
const MAX_TEXT_BYTES: usize = 1024 * 1024;

struct RunHandle {
    cancel: CancellationToken,
    approvals: Approvals,
}

struct AppState {
    store: Arc<Store>,
    settings: Mutex<Settings>,
    projects: Mutex<Vec<Project>>,
    runs: Arc<Mutex<HashMap<String, RunHandle>>>,
    perms: Mutex<HashMap<String, Arc<bhai_core::agent::Perms>>>,
    /// Browser sites allowed per chat (while BHAI runs).
    sites: Mutex<HashMap<String, bhai_core::browser::Sites>>,
    /// The same for the user's Chrome (kept apart: Chrome has the user's sign-ins).
    chrome_sites: Mutex<HashMap<String, bhai_core::browser::Sites>>,
    /// The browser each chat used last (true = Chrome).
    last_browser: Mutex<HashMap<String, Arc<Mutex<Option<bool>>>>>,
    client: bhai_core::reqwest::Client,
    /// Public web (Hugging Face): uses the system proxy. `client` (model server) never does.
    web: bhai_core::reqwest::Client,
    engine: Arc<Engine>,
    models: PathBuf,
    usage: Arc<bhai_core::usage::Ledger>,
    /// Chats hold it shared while they run; drawing a picture holds it alone (the chat model is unloaded
    /// then: the two never fit in memory together).
    heavy: Arc<tokio::sync::RwLock<()>>,
    tunes: Arc<engine_host::Tunes>,
    /// Set while auto-tune runs; cancelled when a chat needs the engine.
    tuning: Mutex<Option<CancellationToken>>,
    /// Model files the user picked in the native dialog this session (the webview never names a path).
    picked_models: Mutex<std::collections::HashSet<String>>,
    /// Set while the speech model downloads (Stop cancels it).
    voice_dl: Mutex<Option<CancellationToken>>,
    bn_dl: Mutex<Option<CancellationToken>>,
    model_dl: Mutex<Option<CancellationToken>>,
    /// Long-running commands the AI started (Background tasks panel); all stopped on quit.
    tasks: Arc<bhai_core::tasks::Tasks>,
    /// Memory and skills (global + per project).
    memory: Arc<bhai_core::memory::MemoryStore>,
    servers: Arc<bhai_core::servers::Servers>,
    /// Held while side chats are listed+deleted with their main chat, or one is created.
    sides: std::sync::Mutex<()>,
}

/// Set once the app is built, so engine status changes can reach the window and the tray.
static APP: std::sync::OnceLock<tauri::AppHandle> = std::sync::OnceLock::new();

fn engine_status_changed(st: &EngineStatus) {
    let Some(app) = APP.get() else { return };
    use tauri::Emitter;
    let _ = app.emit("engine-status", st.clone());
    // Tray items are changed on the main thread and the call waits for it. Never wait here: the caller
    // may hold the engine lock while the main thread waits for that lock (quit).
    let st = st.clone();
    let app = app.clone();
    std::thread::spawn(move || {
        if let Some(items) = app.try_state::<TrayItems>() {
            let (label, can_unload) = match &st {
                EngineStatus::Stopped => ("Model: not loaded".to_string(), false),
                EngineStatus::Loading { model } => (format!("Loading {model}…"), false),
                EngineStatus::Ready { model, .. } => (format!("Model: {model}"), true),
                EngineStatus::Failed { .. } => ("Model: failed to load".to_string(), false),
            };
            let _ = items.status.set_text(label);
            let _ = items.unload.set_enabled(can_unload);
        }
    });
}

struct TrayItems {
    status: tauri::menu::MenuItem<tauri::Wry>,
    unload: tauri::menu::MenuItem<tauri::Wry>,
    update: tauri::menu::MenuItem<tauri::Wry>,
}

type CmdResult<T> = Result<T, String>;

fn e2s<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

fn data_root() -> PathBuf {
    if let Ok(d) = std::env::var("BHAI_DATA_DIR") {
        if !d.is_empty() {
            return PathBuf::from(d);
        }
    }
    dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("BHAI")
}

struct ChannelHost {
    channel: Channel<Event>,
    store: Arc<Store>,
    usage: Arc<bhai_core::usage::Ledger>,
    /// Set when the model server reports a GPU/compute failure (see `engine::is_backend_failure`).
    backend_failed: Arc<AtomicBool>,
}

impl Host for ChannelHost {
    fn emit(&self, e: Event) {
        // "done" is sent by start_run itself, after the slot is freed and any restore is saved, so the
        // UI never reloads a chat that is still being written.
        if matches!(e, Event::Done) {
            return;
        }
        if matches!(e, Event::Tasks) {
            if let Some(app) = APP.get() {
                use tauri::Emitter;
                let _ = app.emit("tasks-changed", ());
            }
            return;
        }
        if let Event::Error { text } = &e {
            if bhai_core::engine::is_backend_failure(text) {
                self.backend_failed.store(true, Ordering::SeqCst);
                let _ = self.channel.send(Event::Error {
                    text: format!("{text}\nThe model engine failed on the GPU (usually not enough free memory). BHAI restarts it on your next message; close other heavy apps if this keeps happening."),
                });
                return;
            }
        }
        if let Event::Message { message } = &e {
            self.usage.answer(message);
        }
        let _ = self.channel.send(e);
    }
    fn save(&self, chat: &Chat) -> bhai_core::Result<()> {
        self.store.save_chat(chat)
    }
}

#[derive(Serialize)]
struct AppInfo {
    version: String,
    os: String,
    data_dir: String,
    can_capture: bool,
}

#[tauri::command]
fn app_info(state: State<'_, AppState>) -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION").into(),
        os: std::env::consts::OS.into(),
        data_dir: state.store.dir().display().to_string(),
        can_capture: cfg!(target_os = "macos"),
    }
}

#[tauri::command]
fn get_settings(state: State<'_, AppState>) -> SettingsView {
    state.settings.lock().unwrap().view()
}

#[tauri::command]
fn save_settings(state: State<'_, AppState>, update: SettingsUpdate) -> CmdResult<SettingsView> {
    let mut s = state.settings.lock().unwrap();
    let mut next = s.clone();
    next.apply(update).map_err(e2s)?;
    // The engine runs whatever file this names, so it must come from the models folder, the native
    // picker, or already be the saved choice.
    if !next.local_model.is_empty()
        && next.local_model != s.local_model
        && !state.picked_models.lock().unwrap().contains(&next.local_model)
        && !bhai_core::engine::scan_models(&state.models).iter().any(|m| m.path.to_string_lossy() == next.local_model)
    {
        return Err("Choose the model with “Add model file…”.".into());
    }
    state.store.save_settings(&next).map_err(e2s)?;
    let model_changed = next.engine == "builtin" && (next.local_model != s.local_model || s.engine != "builtin");
    *s = next;
    // A newly chosen model is measured in the background (skipped if it was tuned before).
    if model_changed {
        if let Some(t) = state.tuning.lock().unwrap().as_ref() {
            t.cancel(); // it was measuring the previous model
        }
    }
    if model_changed && engine_host::tune_of(&s, &state.models, &state.tunes).is_none() {
        if let Some(app) = APP.get().cloned() {
            tauri::async_runtime::spawn(async move {
                let st = app.state::<AppState>();
                for _ in 0..240 {
                    if st.tuning.lock().unwrap().is_none() {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                }
                let s = st.settings.lock().unwrap().clone();
                if engine_host::tune_of(&s, &st.models, &st.tunes).is_none() {
                    let _ = run_tune(&st).await;
                }
            });
        }
    }
    Ok(s.view())
}

#[tauri::command]
async fn list_models(state: State<'_, AppState>) -> CmdResult<Vec<ModelInfo>> {
    let s = state.settings.lock().unwrap().clone();
    if s.engine == "builtin" {
        return Ok(vec![engine_host::model_info(&s, &state.models, &state.tunes)?]);
    }
    llm::list_models(&state.client, &s).await.map_err(e2s)
}

#[tauri::command]
fn engine_status(state: State<'_, AppState>) -> EngineStatus {
    state.engine.status()
}

#[tauri::command]
async fn unload_model(state: State<'_, AppState>) -> CmdResult<bool> {
    state.engine.unload(false).await.map_err(e2s)
}

#[derive(Serialize)]
struct TuneView {
    running: bool,
    tune: Option<bhai_core::engine::Tune>,
}

#[tauri::command]
fn tune_status(state: State<'_, AppState>) -> TuneView {
    let s = state.settings.lock().unwrap().clone();
    TuneView { running: state.tuning.lock().unwrap().is_some(), tune: engine_host::tune_of(&s, &state.models, &state.tunes) }
}

/// Measures the chosen model's setups and keeps the fastest. Refused while a chat is answering.
#[tauri::command]
async fn tune_model(state: State<'_, AppState>) -> CmdResult<bhai_core::engine::Tune> {
    run_tune(&state).await
}

async fn run_tune(state: &AppState) -> CmdResult<bhai_core::engine::Tune> {
    let cancel = {
        let mut t = state.tuning.lock().unwrap();
        if t.is_some() {
            return Err("Tuning is already running.".into());
        }
        if !state.runs.lock().unwrap().is_empty() {
            return Err("Wait until the chats finish answering, then tune.".into());
        }
        let c = CancellationToken::new();
        *t = Some(c.clone());
        c
    };
    // Never next to a picture being drawn (both models together do not fit in memory).
    let Ok(_shared) = state.heavy.try_read() else {
        *state.tuning.lock().unwrap() = None;
        return Err("A picture is being drawn; tune when it is done.".into());
    };
    emit_tune(true);
    let s = state.settings.lock().unwrap().clone();
    let r = engine_host::tune(&state.engine, &state.tunes, &s, &state.models, &cancel).await;
    *state.tuning.lock().unwrap() = None;
    emit_tune(false);
    r
}

fn emit_tune(running: bool) {
    if let Some(app) = APP.get() {
        use tauri::Emitter;
        let _ = app.emit("tune-status", running);
    }
}

#[derive(Serialize)]
struct VoiceView {
    ready: bool,
    downloading: bool,
    size: u64,
    lang: String,
    bn_ready: bool,
    bn_downloading: bool,
    bn_size: u64,
}

#[tauri::command]
fn voice_status(state: State<'_, AppState>) -> VoiceView {
    VoiceView {
        ready: bhai_core::voice::model_ready(&data_root().join("voice")),
        downloading: state.voice_dl.lock().unwrap().is_some(),
        size: bhai_core::voice::MODEL_SIZE,
        lang: state.settings.lock().unwrap().voice_lang.clone(),
        bn_ready: bhai_core::voice::bn_ready(&data_root().join("voice")),
        bn_downloading: state.bn_dl.lock().unwrap().is_some(),
        bn_size: bhai_core::voice::BN_DOWNLOAD,
    }
}

/// The Bangla speech model: downloaded from its authors, converted and shrunk on this Mac. Progress goes out as
/// "voice-bangla" events: [stage, done, total].
#[tauri::command]
async fn download_bangla_model(state: State<'_, AppState>) -> CmdResult<()> {
    let cancel = {
        let mut d = state.bn_dl.lock().unwrap();
        if d.is_some() {
            return Err("The Bangla speech model is already being prepared.".into());
        }
        let c = CancellationToken::new();
        *d = Some(c.clone());
        c
    };
    let last = Mutex::new((None, 0u64));
    let r = bhai_core::voice::prepare_bangla(
        &state.web,
        &data_root().join("voice"),
        &engine_host::sidecar("whisper-quantize"),
        |stage, done, total| {
            let mut l = last.lock().unwrap();
            if l.0 != Some(stage) || done == total || done.saturating_sub(l.1) >= 8 << 20 {
                *l = (Some(stage), done);
                if let Some(app) = APP.get() {
                    use tauri::Emitter;
                    let _ = app.emit("voice-bangla", (stage, done, total));
                }
            }
        },
        &cancel,
    )
    .await;
    *state.bn_dl.lock().unwrap() = None;
    r.map(|_| ()).map_err(e2s)
}

/// One writer at a time for learned.json (learning and the Settings list).
static LEARNED_LOCK: Mutex<()> = Mutex::new(());

/// Learns from a voice transcript the user corrected before sending; returns the new or changed fixes.
#[tauri::command]
fn learn_voice(heard: String, sent: String) -> CmdResult<Vec<bhai_core::voice_learn::Fix>> {
    if heard.len() > 20_000 || sent.len() > 200_000 {
        return Ok(Vec::new());
    }
    let dir = data_root().join("voice");
    let _g = LEARNED_LOCK.lock().unwrap();
    let mut l = bhai_core::voice_learn::load(&dir);
    let changed = l.learn(&heard, &sent);
    if !changed.is_empty() || !l.fixes.is_empty() {
        bhai_core::voice_learn::save(&dir, &l).map_err(e2s)?;
    }
    Ok(changed)
}

#[tauri::command]
fn voice_learned() -> Vec<bhai_core::voice_learn::Fix> {
    bhai_core::voice_learn::load(&data_root().join("voice")).fixes
}

/// Saves the list as edited in Settings › Voice (cleaned: no blanks, no duplicates, capped).
#[tauri::command]
fn set_voice_learned(fixes: Vec<bhai_core::voice_learn::Fix>) -> CmdResult<Vec<bhai_core::voice_learn::Fix>> {
    if fixes.len() > bhai_core::voice_learn::MAX_FIXES * 2 {
        return Err("Too many entries.".into());
    }
    let _g = LEARNED_LOCK.lock().unwrap();
    let l = bhai_core::voice_learn::Learned { fixes: bhai_core::voice_learn::clean(fixes) };
    bhai_core::voice_learn::save(&data_root().join("voice"), &l).map_err(e2s)?;
    Ok(l.fixes)
}

#[tauri::command]
fn cancel_bangla_download(state: State<'_, AppState>) {
    if let Some(c) = state.bn_dl.lock().unwrap().as_ref() {
        c.cancel();
    }
}

/// The one-time speech model download (fixed address, pinned checksum). Progress goes out as
/// "voice-download" events: [done, total].
#[tauri::command]
async fn download_voice_model(state: State<'_, AppState>) -> CmdResult<()> {
    let cancel = {
        let mut d = state.voice_dl.lock().unwrap();
        if d.is_some() {
            return Err("The speech model is already downloading.".into());
        }
        let c = CancellationToken::new();
        *d = Some(c.clone());
        c
    };
    let last = std::sync::atomic::AtomicU64::new(0);
    let r = bhai_core::voice::download_model(
        &state.web,
        &data_root().join("voice"),
        |done, total| {
            // At most one event per ~4 MB.
            if done == total || done.saturating_sub(last.load(std::sync::atomic::Ordering::Relaxed)) >= 4 << 20 {
                last.store(done, std::sync::atomic::Ordering::Relaxed);
                if let Some(app) = APP.get() {
                    use tauri::Emitter;
                    let _ = app.emit("voice-download", (done, total));
                }
            }
        },
        &cancel,
    )
    .await;
    *state.voice_dl.lock().unwrap() = None;
    r.map(|_| ()).map_err(e2s)
}

#[tauri::command]
fn cancel_voice_download(state: State<'_, AppState>) {
    if let Some(c) = state.voice_dl.lock().unwrap().as_ref() {
        c.cancel();
    }
}

#[derive(serde::Serialize)]
struct HubRepoView {
    #[serde(flatten)]
    files: bhai_core::hub::RepoFiles,
    /// Keys of the choices already in the models folder (every file there with its size).
    installed: Vec<String>,
    ram_bytes: u64,
    free_disk_bytes: Option<u64>,
}

#[tauri::command]
async fn hub_search(state: State<'_, AppState>, query: String) -> CmdResult<Vec<bhai_core::hub::HubModel>> {
    bhai_core::hub::search(&state.web, &query).await.map_err(e2s)
}

#[tauri::command]
async fn hub_files(state: State<'_, AppState>, id: String) -> CmdResult<HubRepoView> {
    let files = bhai_core::hub::files(&state.web, &id).await.map_err(e2s)?;
    let _ = bhai_core::store::make_private_dir(&state.models);
    let dir = bhai_core::hub::repo_dir(&state.models, &files.id).map_err(e2s)?;
    let installed = files.choices.iter().filter(|c| c.files.iter().all(|f| std::fs::metadata(dir.join(&f.save_as)).is_ok_and(|m| m.len() == f.size))).map(|c| c.key.clone()).collect();
    Ok(HubRepoView { installed, files, ram_bytes: bhai_core::engine::total_ram_bytes(), free_disk_bytes: bhai_core::hub::free_disk_bytes(&state.models) })
}

/// Downloads one model (`choice`, by name) and optionally an image projector (`projector`, by path) from
/// repository `id`. The file list, sizes and checksums are fetched here again, never taken from the page.
/// "model-download" events: { file, done, total }.
#[tauri::command]
async fn hub_download(state: State<'_, AppState>, id: String, choice: String, projector: Option<String>) -> CmdResult<LocalModel> {
    let cancel = {
        let mut d = state.model_dl.lock().unwrap();
        if d.is_some() {
            return Err("A model is already downloading.".into());
        }
        let c = CancellationToken::new();
        *d = Some(c.clone());
        c
    };
    let r = async {
        let repo = bhai_core::hub::files(&state.web, &id).await.map_err(e2s)?;
        let c = repo.choices.iter().find(|c| c.key == choice).ok_or("That model file is no longer offered.")?;
        let mut files = c.files.clone();
        if let Some(p) = projector {
            files.push(repo.projectors.iter().find(|f| f.path == p).ok_or("That image file is no longer offered.")?.clone());
        }
        let progress = |file: &str, done: u64, total: u64| {
            if let Some(app) = APP.get() {
                use tauri::Emitter;
                let _ = app.emit("model-download", serde_json::json!({ "id": id, "file": file, "done": done, "total": total }));
            }
        };
        bhai_core::hub::download(&state.web, &state.models, &id, &files, &progress, &cancel).await.map_err(e2s)
    }
    .await;
    *state.model_dl.lock().unwrap() = None;
    r
}

#[tauri::command]
fn cancel_model_download(state: State<'_, AppState>) {
    if let Some(c) = state.model_dl.lock().unwrap().as_ref() {
        c.cancel();
    }
}

/// Deletes a downloaded model (all its parts) from BHAI's models folder. The model is unloaded first;
/// refused while a chat is answering or a picture is drawn.
#[tauri::command]
async fn delete_model(state: State<'_, AppState>, path: String) -> CmdResult<()> {
    // Holds the download slot while deleting: a download cannot start meanwhile (and none is running).
    let dl_guard = {
        let mut d = state.model_dl.lock().unwrap();
        if d.is_some() {
            return Err("A model is downloading; delete when it is done.".into());
        }
        let c = CancellationToken::new();
        *d = Some(c.clone());
        c
    };
    struct Free<'a>(&'a Mutex<Option<CancellationToken>>);
    impl Drop for Free<'_> {
        fn drop(&mut self) {
            *self.0.lock().unwrap() = None;
        }
    }
    let _free = Free(&state.model_dl);
    let _ = dl_guard;
    let files = bhai_core::hub::model_files_for_delete(&state.models, std::path::Path::new(&path)).map_err(e2s)?;
    // Held while deleting: no chat can start the model meanwhile.
    let Ok(_alone) = state.heavy.try_write() else {
        return Err("Wait until chats and pictures finish, then delete.".into());
    };
    if state.tuning.lock().unwrap().is_some() {
        return Err("Tuning is running; delete when it is done.".into());
    }
    state.engine.unload(false).await.map_err(e2s)?;
    bhai_core::hub::delete_files(&state.models, &files).map_err(e2s)?;
    let chosen = state.settings.lock().unwrap().local_model.clone();
    if !chosen.is_empty() && files.iter().any(|f| std::fs::canonicalize(&chosen).map_or(true, |c| &c == f)) {
        let next = {
            let mut s = state.settings.lock().unwrap();
            s.local_model.clear();
            s.clone()
        };
        state.store.save_settings(&next).map_err(e2s)?;
    }
    Ok(())
}

/// Speech to text. The recording arrives as the raw request body (a 16 kHz mono WAV).
#[tauri::command]
async fn transcribe(state: State<'_, AppState>, request: tauri::ipc::Request<'_>) -> CmdResult<bhai_core::voice::Heard> {
    let tauri::ipc::InvokeBody::Raw(wav) = request.body() else {
        return Err("Expected the recording as raw bytes.".into());
    };
    // One recording at a time: each run loads the speech model into memory.
    static BUSY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let Ok(_one) = BUSY.try_lock() else {
        return Err("Still turning the last recording into text.".into());
    };
    let voice = data_root().join("voice");
    let lang = state.settings.lock().unwrap().voice_lang.clone();
    let general = bhai_core::voice::model_ready(&voice).then(|| bhai_core::voice::model_path(&voice));
    let bangla = bhai_core::voice::bn_ready(&voice).then(|| bhai_core::voice::bn_path(&voice));
    if general.is_none() && !(lang == "bn" && bangla.is_some()) {
        return Err("Download the speech model first.".into());
    }
    let cancel = CancellationToken::new();
    let learned = bhai_core::voice_learn::load(&voice);
    bhai_core::voice::transcribe(&engine_host::whisper_binary(), general.as_deref(), bangla.as_deref(), &data_root().join("tmp"), wav, &lang, &learned, &cancel)
        .await
        .map_err(e2s)
}

#[tauri::command]
fn list_local_models(state: State<'_, AppState>) -> Vec<LocalModel> {
    let mut list = bhai_core::engine::scan_models(&state.models);
    let chosen = state.settings.lock().unwrap().local_model.clone();
    if !chosen.is_empty() && !list.iter().any(|m| m.path.to_string_lossy() == chosen) {
        if let Ok(m) = bhai_core::engine::describe_model(std::path::Path::new(&chosen)) {
            list.insert(0, m);
        }
    }
    list
}

#[tauri::command]
fn list_projects(state: State<'_, AppState>) -> Vec<Project> {
    state.projects.lock().unwrap().clone()
}

/// "Add model file": the user picks a .gguf in the native dialog (part 1 of a split model).
#[tauri::command]
async fn pick_model_file(app: tauri::AppHandle, state: State<'_, AppState>) -> CmdResult<Option<LocalModel>> {
    use tauri_plugin_dialog::DialogExt;
    let picked = app.dialog().file().set_title("Choose a GGUF model file").add_filter("GGUF model", &["gguf"]).blocking_pick_file();
    let Some(fp) = picked else { return Ok(None) };
    let path = std::fs::canonicalize(fp.into_path().map_err(e2s)?).map_err(e2s)?;
    let m = bhai_core::engine::describe_model(&path).map_err(e2s)?;
    state.picked_models.lock().unwrap().insert(m.path.to_string_lossy().into_owned());
    Ok(Some(m))
}

/// The ONLY way a folder becomes a project: the user picks it in the native dialog.
#[tauri::command]
async fn add_project(app: tauri::AppHandle, state: State<'_, AppState>) -> CmdResult<Option<Project>> {
    use tauri_plugin_dialog::DialogExt;
    let picked = app.dialog().file().set_title("Open a project folder").blocking_pick_folder();
    let Some(fp) = picked else { return Ok(None) };
    let path = fp.into_path().map_err(e2s)?;
    let canon = std::fs::canonicalize(&path).map_err(e2s)?;
    if !canon.is_dir() {
        return Err("That is not a folder.".into());
    }
    if canon.parent().is_none() {
        return Err("Pick a project folder, not the whole disk.".into());
    }
    if let Some(home) = dirs::home_dir().and_then(|h| std::fs::canonicalize(h).ok()) {
        if canon == home {
            return Err("Pick a project folder inside your home folder, not the home folder itself.".into());
        }
    }
    let path_s = canon.to_string_lossy().to_string();
    let mut projects = state.projects.lock().unwrap();
    if let Some(p) = projects.iter().find(|p| p.path == path_s) {
        return Ok(Some(p.clone()));
    }
    let name = canon.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path_s.clone());
    let p = Project { id: new_id(), name, path: path_s, added: now_ms() };
    let mut next = projects.clone();
    next.push(p.clone());
    state.store.save_projects(&next).map_err(e2s)?;
    *projects = next;
    Ok(Some(p))
}

/// "Send in a forked chat": a new chat holding a copy of this one's conversation.
#[tauri::command]
fn fork_chat(state: State<'_, AppState>, id: String) -> CmdResult<Chat> {
    let src = state.store.load_chat(&id).map_err(e2s)?;
    let mut c = src.clone();
    c.id = new_id();
    c.title = format!("{} (fork)", src.title.chars().take(80).collect::<String>());
    // A fork starts as an ordinary chat: not pinned, not archived.
    c.pinned = false;
    c.archived = false;
    c.created = now_ms();
    c.updated = now_ms();
    c.side_of = None;
    // The other AI's session belongs to the original chat: the fork starts its own (with the history as context).
    if let Some(a) = c.agent.as_mut() {
        a.session = None;
        a.upto = None;
    }
    state.store.save_chat(&c).map_err(e2s)?;
    Ok(c)
}

#[tauri::command]
fn rename_project(state: State<'_, AppState>, id: String, name: String) -> CmdResult<Project> {
    let name: String = name.trim().chars().filter(|c| !c.is_control()).take(80).collect();
    if name.is_empty() {
        return Err("The name is empty.".into());
    }
    let mut projects = state.projects.lock().unwrap();
    let mut next = projects.clone();
    let p = next.iter_mut().find(|p| p.id == id).ok_or("That project is no longer in BHAI.")?;
    p.name = name;
    let out = p.clone();
    state.store.save_projects(&next).map_err(e2s)?;
    *projects = next;
    Ok(out)
}

/// Files panel: one folder of a project (inside it only).
#[tauri::command]
async fn files_list(state: State<'_, AppState>, project_id: String, path: String) -> CmdResult<Vec<bhai_core::tools::DirEntry>> {
    let p = project_by_id(&state, &Some(project_id))?.ok_or("No project.")?;
    tokio::task::spawn_blocking(move || {
        let root = ProjectRoot::new(&p.path).map_err(e2s)?;
        bhai_core::tools::list_dir(&root, &path).map_err(e2s)
    })
    .await
    .map_err(e2s)?
}

/// Files panel: a project file's text.
#[tauri::command]
async fn files_read(state: State<'_, AppState>, project_id: String, path: String) -> CmdResult<String> {
    let p = project_by_id(&state, &Some(project_id))?.ok_or("No project.")?;
    tokio::task::spawn_blocking(move || {
        let root = ProjectRoot::new(&p.path).map_err(e2s)?;
        bhai_core::tools::view_file(&root, &path).map_err(e2s)
    })
    .await
    .map_err(e2s)?
}

#[derive(Serialize)]
struct SearchHit {
    id: String,
    title: String,
    project_id: Option<String>,
    updated: i64,
    /// A short piece of the matching message ("" when the title matched).
    snippet: String,
}

/// Search: chat titles and message text, newest first (at most 50).
#[tauri::command]
async fn search_chats(state: State<'_, AppState>, query: String) -> CmdResult<Vec<SearchHit>> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Ok(vec![]);
    }
    let store = state.store.clone();
    tokio::task::spawn_blocking(move || {
        let mut metas = store.list_chats().map_err(e2s)?;
        metas.sort_by(|a, b| b.updated.cmp(&a.updated));
        let mut out = Vec::new();
        for m in metas {
            if out.len() >= 50 {
                break;
            }
            let mut snippet = None;
            if m.title.to_lowercase().contains(&q) {
                snippet = Some(String::new());
            } else if let Ok(c) = store.load_chat(&m.id) {
                for msg in c.messages.iter().filter(|x| matches!(x.role, Role::User | Role::Assistant)) {
                    let low = msg.content.to_lowercase();
                    if let Some(i) = low.find(&q) {
                        // Map the byte index in the lowercased text back by chars (lowercasing can change lengths).
                        let ci = low[..i].chars().count();
                        let chars: Vec<char> = msg.content.chars().collect();
                        let a = ci.saturating_sub(40);
                        let b = (ci + q.chars().count() + 80).min(chars.len());
                        let s: String = chars[a.min(chars.len())..b].iter().collect();
                        snippet = Some(format!("{}{}{}", if a > 0 { "…" } else { "" }, s.split_whitespace().collect::<Vec<_>>().join(" "), if b < chars.len() { "…" } else { "" }));
                        break;
                    }
                }
            }
            if let Some(snippet) = snippet {
                out.push(SearchHit { id: m.id, title: m.title, project_id: m.project_id, updated: m.updated, snippet });
            }
        }
        Ok(out)
    })
    .await
    .map_err(e2s)?
}

/// Terminal panel: a new shell in the project folder (or the home folder for a plain chat).
#[tauri::command]
fn term_open(app: tauri::AppHandle, state: State<'_, AppState>, terms: State<'_, terminal::Terminals>, project_id: Option<String>, cols: u16, rows: u16) -> CmdResult<String> {
    let cwd = match project_by_id(&state, &project_id)? {
        Some(p) => PathBuf::from(p.path),
        None => dirs::home_dir().ok_or("No home folder.")?,
    };
    terms.open(&app, &cwd, cols, rows)
}

#[tauri::command]
fn term_write(terms: State<'_, terminal::Terminals>, id: String, data: String) -> CmdResult<()> {
    terms.write(&id, &data)
}

#[tauri::command]
fn term_resize(terms: State<'_, terminal::Terminals>, id: String, cols: u16, rows: u16) -> CmdResult<()> {
    terms.resize(&id, cols, rows)
}

#[tauri::command]
fn term_buffer(terms: State<'_, terminal::Terminals>, id: String) -> CmdResult<String> {
    terms.buffer(&id)
}

#[tauri::command]
fn term_list(terms: State<'_, terminal::Terminals>) -> Vec<terminal::TermInfo> {
    terms.list()
}

#[tauri::command]
fn term_close(terms: State<'_, terminal::Terminals>, id: String) {
    terms.close(&id);
}

fn scope_of(s: &str) -> bhai_core::memory::Scope {
    if s == "project" { bhai_core::memory::Scope::Project } else { bhai_core::memory::Scope::Global }
}

/// The project id for project scope (checked to be a known project).
fn scope_project(state: &AppState, scope: &str, project_id: Option<String>) -> CmdResult<Option<String>> {
    if scope != "project" {
        return Ok(None);
    }
    Ok(project_by_id(state, &project_id)?.map(|p| p.id))
}

#[derive(Serialize)]
struct MemoryLists {
    memories: Vec<bhai_core::memory::Memory>,
    skills: Vec<bhai_core::memory::Skill>,
}

#[tauri::command]
fn memory_list(state: State<'_, AppState>, scope: String, project_id: Option<String>) -> CmdResult<MemoryLists> {
    let p = scope_project(&state, &scope, project_id)?;
    let sc = scope_of(&scope);
    Ok(MemoryLists { memories: state.memory.memories(&sc, p.as_deref()), skills: state.memory.skills(&sc, p.as_deref()) })
}

#[tauri::command]
fn memory_save(state: State<'_, AppState>, scope: String, project_id: Option<String>, name: String, description: String, kind: String, body: String) -> CmdResult<String> {
    let p = scope_project(&state, &scope, project_id)?;
    state.memory.save_memory(&scope_of(&scope), p.as_deref(), &name, &description, &kind, &body).map(|r| r.0).map_err(e2s)
}

#[tauri::command]
fn memory_delete(state: State<'_, AppState>, scope: String, project_id: Option<String>, name: String) -> CmdResult<()> {
    let p = scope_project(&state, &scope, project_id)?;
    state.memory.delete_memory(&scope_of(&scope), p.as_deref(), &name).map(|_| ()).map_err(e2s)
}

#[tauri::command]
fn memory_undo(state: State<'_, AppState>, scope: String, project_id: Option<String>, name: String, stamp: Option<String>) -> CmdResult<()> {
    let p = scope_project(&state, &scope, project_id)?;
    // Undo comes from a chat note: it needs the stamp of the save it undoes.
    let stamp = stamp.ok_or("this note can no longer undo; edit the memory in Memory & skills")?;
    state.memory.undo_memory(&scope_of(&scope), p.as_deref(), &name, Some(&stamp)).map_err(e2s)
}

#[tauri::command]
fn skill_save(state: State<'_, AppState>, scope: String, project_id: Option<String>, name: String, description: String, body: String) -> CmdResult<String> {
    let p = scope_project(&state, &scope, project_id)?;
    state.memory.save_skill(&scope_of(&scope), p.as_deref(), &name, &description, &body).map_err(e2s)
}

#[tauri::command]
fn skill_delete(state: State<'_, AppState>, scope: String, project_id: Option<String>, name: String) -> CmdResult<()> {
    let p = scope_project(&state, &scope, project_id)?;
    state.memory.delete_skill(&scope_of(&scope), p.as_deref(), &name).map_err(e2s)
}

/// Import skills from a folder the user picks (native dialog). Returns the names added ([] = cancelled).
#[tauri::command]
async fn skill_import(app: tauri::AppHandle, state: State<'_, AppState>, scope: String, project_id: Option<String>) -> CmdResult<Vec<String>> {
    use tauri_plugin_dialog::DialogExt;
    let p = scope_project(&state, &scope, project_id)?;
    let mut d = app.dialog().file().set_title("Import skills: pick a skill folder, or a folder of skills (e.g. ~/.claude/skills)");
    if let Some(home) = dirs::home_dir() {
        let claude = home.join(".claude").join("skills");
        d = d.set_directory(if claude.is_dir() { claude } else { home });
    }
    let Some(fp) = d.blocking_pick_folder() else { return Ok(vec![]) };
    let path = fp.into_path().map_err(e2s)?;
    let mem = state.memory.clone();
    let sc = scope_of(&scope);
    tokio::task::spawn_blocking(move || mem.import_skills(&path, &sc, p.as_deref())).await.map_err(e2s)?.map_err(e2s)
}

// ------------------------------------------------------------ SSH servers

#[derive(Serialize)]
struct ServersView {
    servers: Vec<bhai_core::servers::Server>,
    keys: Vec<bhai_core::servers::KeyInfo>,
}

#[tauri::command]
fn servers_list(state: State<'_, AppState>) -> CmdResult<ServersView> {
    Ok(ServersView { servers: state.servers.list(), keys: state.servers.keys() })
}

#[tauri::command]
fn server_save(state: State<'_, AppState>, server: bhai_core::servers::Server, old: Option<String>) -> CmdResult<bhai_core::servers::Server> {
    state.servers.save(server, old.as_deref()).map_err(e2s)
}

#[tauri::command]
fn server_delete(state: State<'_, AppState>, name: String) -> CmdResult<()> {
    state.servers.delete(&name).map_err(e2s)
}

#[tauri::command]
fn ssh_key_generate(state: State<'_, AppState>, name: String) -> CmdResult<bhai_core::servers::KeyInfo> {
    state.servers.generate_key(&name).map_err(e2s)
}

#[tauri::command]
fn ssh_key_delete(state: State<'_, AppState>, path: String) -> CmdResult<()> {
    state.servers.delete_key(&path).map_err(e2s)
}

/// "Other key file…": the user picks a private key (native dialog, starting in ~/.ssh). Never copied.
#[tauri::command]
async fn ssh_key_pick(app: tauri::AppHandle) -> CmdResult<Option<String>> {
    use tauri_plugin_dialog::DialogExt;
    let mut d = app.dialog().file().set_title("Pick the private key file (not the .pub)");
    if let Some(home) = dirs::home_dir() {
        let ssh = home.join(".ssh");
        d = d.set_directory(if ssh.is_dir() { ssh } else { home });
    }
    let Some(fp) = d.blocking_pick_file() else { return Ok(None) };
    Ok(Some(fp.into_path().map_err(e2s)?.to_string_lossy().into_owned()))
}

/// Settings › Other AIs: install + sign-in state (free checks, no messages) and the user's switches.
#[derive(serde::Serialize)]
struct AgentsView {
    agents: Vec<bhai_core::agents::AgentStatus>,
    hidden: Vec<String>,
}

#[tauri::command]
async fn agents_status() -> CmdResult<AgentsView> {
    let agents = tauri::async_runtime::spawn_blocking(bhai_core::agents::statuses).await.map_err(e2s)?;
    Ok(AgentsView { agents, hidden: bhai_core::agents::AgentPrefs::load(&data_root()).hidden })
}

/// The model menu: Claude Code / Codex (with model + thinking level) as this chat's model, or None = BHAI's own
/// model. Between answers only. The same AI keeps its session (follow-ups continue); another AI starts fresh.
#[tauri::command]
fn set_chat_agent(state: State<'_, AppState>, id: String, agent: Option<bhai_core::model::ChatAgent>) -> CmdResult<Chat> {
    let _slot = reserve(&state, &id, "Wait for the answer to finish (or press Stop) first.")?;
    let mut c = state.store.load_chat(&id).map_err(e2s)?;
    match agent {
        None => c.agent = None,
        Some(a) => {
            let name = bhai_core::agents::name_of(&a.id).ok_or("Unknown AI.")?;
            if c.project_id.is_none() {
                return Err(format!("{name} works in a project folder: start a chat in a project (Code) to use it."));
            }
            bhai_core::agents::find(&a.id).ok_or_else(|| format!("{name} is not installed."))?;
            let ok_text = |s: &str| s.len() <= 64 && s.chars().all(|ch| ch.is_ascii_alphanumeric() || "-._:/[]".contains(ch));
            if !ok_text(&a.model) || a.effort.as_deref().is_some_and(|e| !ok_text(e) || e.is_empty()) {
                return Err("That model name is not valid.".into());
            }
            // The session and what it has seen come only from the saved chat, never from the window.
            let same = c.agent.as_ref().filter(|o| o.id == a.id);
            let (session, upto) = (same.and_then(|o| o.session.clone()), same.and_then(|o| o.upto));
            c.agent = Some(bhai_core::model::ChatAgent { id: a.id, model: a.model, effort: a.effort, session, upto });
            c.image_mode = false;
        }
    }
    state.store.save_chat(&c).map_err(e2s)?;
    Ok(c)
}

/// Usage › the paid AIs' tabs.
#[tauri::command]
fn agents_usage(state: State<'_, AppState>) -> Vec<bhai_core::usage::AgentSummary> {
    state.usage.agent_summaries(now_ms())
}

#[tauri::command]
fn agent_set_shown(id: String, shown: bool) -> CmdResult<Vec<String>> {
    bhai_core::agents::AgentPrefs::set_shown(&data_root(), &id, shown).map(|p| p.hidden).map_err(e2s)
}

/// "Sign in…": a new terminal (home folder) running that AI's own login command. The user signs in there;
/// BHAI never sees a password.
#[tauri::command]
fn agent_sign_in(app: tauri::AppHandle, terms: State<'_, terminal::Terminals>, id: String) -> CmdResult<String> {
    let a = bhai_core::agents::find(&id).ok_or("That AI is not installed.")?;
    let q = format!("'{}'", a.path.to_string_lossy().replace('\'', "'\\''"));
    let cmd = if id == "codex" { format!("{q} login") } else { q };
    let home = dirs::home_dir().ok_or("No home folder.")?;
    let tid = terms.open(&app, &home, 80, 24)?;
    terms.write(&tid, &format!("{cmd}\r"))?;
    Ok(tid)
}

/// "Test connection": logs in and runs a harmless echo (the user's own click: no approval card).
#[tauri::command]
async fn server_test(state: State<'_, AppState>, name: String) -> CmdResult<String> {
    let srv = state.servers.get(&name).ok_or("no such server")?;
    let line = bhai_core::servers::Servers::ssh_command(&srv, "echo BHAI-OK; uname -sr");
    let cwd = dirs::home_dir().unwrap_or_else(std::env::temp_dir);
    let out = tokio::task::spawn_blocking(move || bhai_core::shell::run(&line, &cwd, std::time::Duration::from_secs(25), &Default::default())).await.map_err(e2s)?.map_err(e2s)?;
    if out.output.contains("BHAI-OK") && out.exit_code == Some(0) {
        Ok(out.output.lines().filter(|l| !l.contains("BHAI-OK") && !l.trim().is_empty()).last().unwrap_or("").trim().to_string())
    } else if out.timed_out {
        Err("No answer within 25 seconds (host, port or firewall?)".into())
    } else {
        Err(out.output.trim().chars().take(600).collect::<String>())
    }
}

/// Export a skill as <folder>/<name>/SKILL.md (native folder dialog). Returns the file written, or None.
#[tauri::command]
async fn skill_export(app: tauri::AppHandle, state: State<'_, AppState>, scope: String, project_id: Option<String>, name: String) -> CmdResult<Option<String>> {
    use tauri_plugin_dialog::DialogExt;
    let p = scope_project(&state, &scope, project_id)?;
    let Some(fp) = app.dialog().file().set_title("Export skill: pick a folder (it gets a folder with SKILL.md)").blocking_pick_folder() else { return Ok(None) };
    let path = fp.into_path().map_err(e2s)?;
    state.memory.export_skill(p.as_deref(), &scope_of(&scope), &name, &path).map(|f| Some(f.to_string_lossy().into_owned())).map_err(e2s)
}

#[tauri::command]
fn tasks_list(state: State<'_, AppState>) -> Vec<bhai_core::tasks::TaskView> {
    state.tasks.list()
}

#[tauri::command]
fn task_output(state: State<'_, AppState>, id: String) -> CmdResult<String> {
    state.tasks.get(&id).map(|t| t.tail(256 * 1024)).ok_or_else(|| "That task is gone.".into())
}

#[tauri::command]
fn task_stop(state: State<'_, AppState>, id: String) {
    state.tasks.stop(&id);
}

#[tauri::command]
fn task_forget(state: State<'_, AppState>, id: String) {
    state.tasks.forget(&id);
}

#[tauri::command]
fn remove_project(state: State<'_, AppState>, id: String) -> CmdResult<()> {
    let mut projects = state.projects.lock().unwrap();
    let next: Vec<Project> = projects.iter().filter(|p| p.id != id).cloned().collect();
    state.store.save_projects(&next).map_err(e2s)?;
    *projects = next;
    Ok(())
}

fn project_by_id(state: &AppState, id: &Option<String>) -> CmdResult<Option<Project>> {
    match id {
        None => Ok(None),
        Some(id) => state.projects.lock().unwrap().iter().find(|p| &p.id == id).cloned().map(Some).ok_or_else(|| "That project is no longer in BHAI.".to_string()),
    }
}

#[tauri::command]
fn list_chats(state: State<'_, AppState>) -> CmdResult<Vec<ChatMeta>> {
    state.store.list_chats().map_err(e2s)
}

#[tauri::command]
fn get_chat(state: State<'_, AppState>, id: String) -> CmdResult<Chat> {
    state.store.load_chat(&id).map_err(e2s)
}

#[tauri::command]
fn new_chat(state: State<'_, AppState>, project_id: Option<String>, mode: Option<Mode>, side_of: Option<String>) -> CmdResult<Chat> {
    let project = project_by_id(&state, &project_id)?;
    let side_of = side_of.filter(|s| bhai_core::store::valid_id(s));
    // A side chat is made only for a main chat that exists (or the start page), never during its deletion.
    let _sides = state.sides.lock().unwrap();
    if let Some(o) = &side_of {
        if o.chars().any(|c| c != '0') && state.store.load_chat(o).is_err() {
            return Err("that chat no longer exists".into());
        }
    }
    let default_mode = state.settings.lock().unwrap().default_mode.clone();
    let c = Chat {
        id: new_id(),
        project_id: project.map(|p| p.id),
        mode: mode.unwrap_or(default_mode),
        effort: None,
        created: now_ms(),
        updated: now_ms(),
        messages: vec![],
        summary: None,
        overview: None,
        image_mode: false,
        image_size: String::new(),
        title: if side_of.is_some() { "Side chat".into() } else { "New chat".into() },
        side_of,
        agent: None,
        pinned: false,
        archived: false,
    };
    state.store.save_chat(&c).map_err(e2s)?;
    Ok(c)
}

/// The text on a drawn picture: changed in the picture's text editor (None = no text on it).
#[tauri::command]
fn set_image_overlay(state: State<'_, AppState>, chat_id: String, message_id: String, overlay: Option<bhai_core::model::TextOverlay>) -> CmdResult<Chat> {
    let _slot = reserve(&state, &chat_id, "Wait for the answer to finish (or press Stop) first.")?;
    if let Some(o) = &overlay {
        o.check()?;
    }
    let mut c = state.store.load_chat(&chat_id).map_err(e2s)?;
    let m = c.messages.iter_mut().find(|m| m.id == message_id && m.role == Role::Assistant && !m.images.is_empty()).ok_or("That picture is gone.")?;
    // The chat model reads the message text: keep its note about the words in step with the picture.
    // Only BHAI's own note is cut: the last one, and only when it added one (a description may say anything).
    const NOTE: &str = "\n\nText on the picture: ";
    let base = match (m.overlay.is_some(), m.content.rfind(NOTE)) {
        (true, Some(i)) => m.content[..i].to_string(),
        _ => m.content.clone(),
    };
    m.content = match &overlay {
        Some(o) => format!("{base}\n\nText on the picture: “{}”", o.text.trim()),
        None => base,
    };
    m.overlay = overlay;
    state.store.save_chat(&c).map_err(e2s)?;
    Ok(c)
}

/// ⋯ menu: Pin / Unpin, Archive / Unarchive (a None leaves that flag as it is).
#[tauri::command]
fn set_chat_flags(state: State<'_, AppState>, id: String, pinned: Option<bool>, archived: Option<bool>) -> CmdResult<Chat> {
    let _slot = reserve(&state, &id, "Wait for the answer to finish (or press Stop) first.")?;
    let mut c = state.store.load_chat(&id).map_err(e2s)?;
    if let Some(p) = pinned {
        c.pinned = p;
    }
    if let Some(a) = archived {
        c.archived = a;
        // An archived chat leaves the list's top, too.
        if a {
            c.pinned = false;
        }
    }
    state.store.save_chat(&c).map_err(e2s)?;
    Ok(c)
}

/// ⋯ menu › Move to project. The chat then works in the new folder: its frozen overview and any other AI's session
/// (tied to the old folder) are dropped. Without a project it becomes a plain chat (no folder, no tools, no other AI).
#[tauri::command]
fn move_chat(state: State<'_, AppState>, id: String, project_id: Option<String>) -> CmdResult<Chat> {
    let _slot = reserve(&state, &id, "Wait for the answer to finish (or press Stop) first.")?;
    let mut c = state.store.load_chat(&id).map_err(e2s)?;
    if c.side_of.is_some() {
        return Err("A side chat stays with its chat: open it in the main view first.".into());
    }
    if let Some(pid) = &project_id {
        if !state.projects.lock().unwrap().iter().any(|p| &p.id == pid) {
            return Err("That project is gone.".into());
        }
    }
    if c.project_id == project_id {
        return Ok(c);
    }
    c.project_id = project_id;
    c.overview = None;
    if c.project_id.is_none() {
        c.mode = Mode::Chat;
        c.agent = None;
    } else if let Some(a) = c.agent.as_mut() {
        a.session = None;
        a.upto = None;
    }
    state.engine.forget_chat(&id);
    state.store.save_chat(&c).map_err(e2s)?;
    Ok(c)
}

/// ⋯ menu › Export: the chat as a Markdown file where the user chooses. false = cancelled.
#[tauri::command]
async fn export_chat(app: tauri::AppHandle, state: State<'_, AppState>, id: String) -> CmdResult<bool> {
    use tauri_plugin_dialog::DialogExt;
    let c = state.store.load_chat(&id).map_err(e2s)?;
    let md = bhai_core::model::chat_markdown(&c);
    let safe: String = c.title.chars().map(|ch| if ch.is_alphanumeric() || ch == ' ' || ch == '-' || ch == '_' { ch } else { '-' }).take(60).collect();
    let name = format!("{}.md", if safe.trim().is_empty() { "chat" } else { safe.trim() });
    let mut dlg = app.dialog().file().set_title("Export chat").set_file_name(&name).add_filter("Markdown", &["md"]);
    if let Some(dir) = dirs_documents() {
        dlg = dlg.set_directory(dir);
    }
    let picked = tauri::async_runtime::spawn_blocking(move || dlg.blocking_save_file()).await.map_err(e2s)?;
    let Some(fp) = picked else { return Ok(false) };
    let path = fp.into_path().map_err(e2s)?;
    std::fs::write(&path, md.as_bytes()).map_err(|e| format!("Could not save: {e}"))?;
    Ok(true)
}

/// The prompt caches of versions before the 8-bit cache (agreed with him 2026-12-10): only BHAI's own cache files
/// (`<hex>-<chat id>.bin`, regular files, not links) go, one by one; the folder only if that left it empty.
fn remove_old_kv_cache(dir: &std::path::Path) {
    let Ok(meta) = std::fs::symlink_metadata(dir) else { return };
    if !meta.is_dir() {
        return;
    }
    let Ok(list) = std::fs::read_dir(dir) else { return };
    for e in list.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let ours = name.ends_with(".bin") && name.split_once('-').is_some_and(|(h, _)| !h.is_empty() && h.bytes().all(|b| b.is_ascii_hexdigit()));
        if ours && e.file_type().is_ok_and(|t| t.is_file()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
    let _ = std::fs::remove_dir(dir); // fails (and keeps it) when anything else is inside
}

fn dirs_documents() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Documents")).filter(|p| p.is_dir())
}

#[tauri::command]
fn chrome_state(link: State<'_, Arc<chrome_link::ChromeLink>>) -> chrome_link::ChromeState {
    link.state()
}

#[derive(Serialize)]
struct ChromeSetup {
    browsers: Vec<String>,
    extension_dir: String,
    extension_id: &'static str,
}

/// Registers BHAI's helper with the installed Chromium browsers and shows the extension folder in Finder,
/// for "Load unpacked". Only on the user's click.
#[tauri::command]
fn chrome_setup(app: tauri::AppHandle) -> CmdResult<ChromeSetup> {
    let exe = std::env::current_exe().map_err(e2s)?;
    let bridge = exe.parent().map(|d| d.join("bhai-chrome-bridge")).ok_or("no app folder")?;
    let browsers = chrome_link::install_host(&bridge).map_err(e2s)?;
    let src = app.path().resource_dir().map_err(e2s)?.join("chrome-extension");
    if !src.join("manifest.json").is_file() {
        return Err("The extension is missing from BHAI.".into());
    }
    // Chrome's folder picker cannot open a folder inside an app bundle: copy it to a plain folder
    // (refreshed on every setup, so an updated BHAI brings an updated extension).
    let dir = chrome_link::socket_path().parent().map(|d| d.join("chrome-extension")).ok_or("no data folder")?;
    copy_dir(&src, &dir).map_err(e2s)?;
    let _ = std::process::Command::new("/usr/bin/open").arg("-R").arg(dir.join("manifest.json")).spawn();
    Ok(ChromeSetup { browsers, extension_dir: dir.to_string_lossy().into_owned(), extension_id: chrome_link::EXTENSION_ID })
}

/// Copies a folder of plain files (no links) over `to`.
fn copy_dir(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let t = e.file_type()?;
        let dest = to.join(e.file_name());
        if t.is_dir() {
            copy_dir(&e.path(), &dest)?;
        } else if t.is_file() {
            std::fs::copy(e.path(), &dest)?;
        }
    }
    Ok(())
}

/// Thinking level, also while the chat is answering (then it counts from the next model call).
#[tauri::command]
fn set_chat_effort(state: State<'_, AppState>, id: String, effort: Option<String>) -> CmdResult<Option<String>> {
    let effort = effort.filter(|e| matches!(e.as_str(), "low" | "medium" | "high" | "xhigh" | "minimal" | "none"));
    loop {
        {
            let runs = state.runs.lock().unwrap();
            if runs.contains_key(&id) {
                let p = state.perms.lock().unwrap().entry(id.clone()).or_default().clone();
                *p.effort.lock().unwrap() = Some(effort.clone());
                return Ok(effort);
            }
        }
        if let Ok(_slot) = reserve(&state, &id, "") {
            let mut c = state.store.load_chat(&id).map_err(e2s)?;
            c.effort = effort.clone();
            state.store.save_chat(&c).map_err(e2s)?;
            return Ok(effort);
        }
    }
}

#[tauri::command]
fn set_chat_options(state: State<'_, AppState>, id: String, mode: Mode, effort: Option<String>) -> CmdResult<Chat> {
    let _slot = reserve(&state, &id, "Wait for the answer to finish (or press Stop) first.")?;
    let mut c = state.store.load_chat(&id).map_err(e2s)?;
    c.mode = mode;
    c.effort = effort.filter(|e| matches!(e.as_str(), "low" | "medium" | "high" | "xhigh" | "minimal" | "none"));
    state.store.save_chat(&c).map_err(e2s)?;
    Ok(c)
}

#[derive(Serialize)]
struct ImageModelInfo {
    name: String,
    size_bytes: u64,
}

/// The installed image model, if any.
#[tauri::command]
fn image_model() -> Option<ImageModelInfo> {
    let m = bhai_core::image::find_model(&engine_host::image_models_dir(&data_root()))?;
    let size_bytes = [&m.diffusion, &m.text_encoder, &m.vae].iter().filter_map(|p| std::fs::metadata(p).ok()).map(|x| x.len()).sum();
    Some(ImageModelInfo { name: m.name, size_bytes })
}

/// Image mode on/off for a chat, and its picture size.
#[tauri::command]
fn set_chat_image(state: State<'_, AppState>, id: String, on: bool, size: String) -> CmdResult<Chat> {
    let _slot = reserve(&state, &id, "Wait for the answer to finish (or press Stop) first.")?;
    if on && bhai_core::image::find_model(&engine_host::image_models_dir(&data_root())).is_none() {
        return Err("No image model is installed yet.".into());
    }
    bhai_core::image::size_of(&size).map_err(e2s)?;
    let mut c = state.store.load_chat(&id).map_err(e2s)?;
    c.image_mode = on;
    c.image_size = size;
    state.store.save_chat(&c).map_err(e2s)?;
    Ok(c)
}

#[tauri::command]
fn rename_chat(state: State<'_, AppState>, id: String, title: String) -> CmdResult<Chat> {
    let _slot = reserve(&state, &id, "Wait for the answer to finish (or press Stop) first.")?;
    let t: String = title.trim().chars().take(120).collect();
    if t.is_empty() {
        return Err("The name cannot be empty.".into());
    }
    let mut c = state.store.load_chat(&id).map_err(e2s)?;
    c.title = t;
    state.store.save_chat(&c).map_err(e2s)?;
    Ok(c)
}

#[tauri::command]
fn delete_chat(state: State<'_, AppState>, id: String) -> CmdResult<()> {
    let _slot = reserve(&state, &id, "Stop this chat before deleting it.")?;
    // Its side chats go with it (they are not listed anywhere else): all of them stopped first, or nothing goes.
    let _sides = state.sides.lock().unwrap();
    let sides: Vec<String> = state.store.list_chats().map_err(e2s)?.into_iter().filter(|c| c.side_of.as_deref() == Some(id.as_str())).map(|c| c.id).collect();
    let mut held = Vec::new();
    for s in &sides {
        held.push(reserve(&state, s, "Its side chat is still answering: stop it first.")?);
    }
    state.engine.forget_chat(&id);
    state.store.delete_chat(&id).map_err(e2s)?;
    for s in &sides {
        state.engine.forget_chat(s);
        let _ = state.store.delete_chat(s);
    }
    drop(held);
    Ok(())
}

/// "Open in main view": a side chat becomes an ordinary chat (listed, kept when its old main chat is deleted).
#[tauri::command]
fn promote_chat(state: State<'_, AppState>, id: String) -> CmdResult<Chat> {
    let _slot = reserve(&state, &id, "Stop the side chat before opening it in the main view.")?;
    let mut c = state.store.load_chat(&id).map_err(e2s)?;
    c.side_of = None;
    state.store.save_chat(&c).map_err(e2s)?;
    Ok(c)
}

#[derive(Deserialize)]
struct InAttachment {
    name: String,
    text: String,
}

/// Saves a picture from the chat where the user chooses (native save dialog). Returns false when cancelled.
#[tauri::command]
async fn save_image(app: tauri::AppHandle, url: String) -> CmdResult<bool> {
    use base64::Engine as _;
        let (ext, b64) = [("png", "data:image/png;base64,"), ("jpg", "data:image/jpeg;base64,"), ("webp", "data:image/webp;base64,"), ("gif", "data:image/gif;base64,")]
        .iter()
        .find_map(|(e, p)| url.strip_prefix(p).map(|b| (*e, b)))
        .ok_or("Not a picture.")?;
    if b64.len() > 64 << 20 {
        return Err("The picture is too large.".into());
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).map_err(|_| "The picture is damaged.")?;
    let (y, mo, d) = bhai_core::usage::local_day(now_ms());
    let name = format!("BHAI picture {y:04}-{mo:02}-{d:02} {}.{ext}", &new_id()[..6]);
    save_with_dialog(&app, "Save picture", &name, ext, bytes).await
}

/// Native save dialog (in Pictures), then writes the bytes. False when cancelled.
async fn save_with_dialog(app: &tauri::AppHandle, title: &str, name: &str, ext: &str, bytes: Vec<u8>) -> CmdResult<bool> {
    use tauri_plugin_dialog::DialogExt;
    let mut dlg = app.dialog().file().set_title(title).set_file_name(name).add_filter("Picture", &[ext]);
    if let Some(dir) = dirs_pictures() {
        dlg = dlg.set_directory(dir);
    }
    let picked = tauri::async_runtime::spawn_blocking(move || dlg.blocking_save_file()).await.map_err(e2s)?;
    let Some(fp) = picked else { return Ok(false) };
    let path = fp.into_path().map_err(e2s)?;
    std::fs::write(&path, &bytes).map_err(|e| format!("Could not save: {e}"))?;
    Ok(true)
}

/// Saves what the browser's active tab shows now as a PNG, where the user chooses.
#[tauri::command]
async fn browser_save_screenshot(app: tauri::AppHandle) -> CmdResult<bool> {
    let host = app.state::<Arc<browser_host::BrowserHost>>().inner().clone();
    let png = host.snapshot().await.map_err(e2s)?;
    let site = host.active_url().and_then(|u| tauri::Url::parse(&u).ok()).and_then(|u| u.host_str().map(String::from)).unwrap_or_else(|| "page".into());
    let site: String = site.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-').take(60).collect();
    let (y, mo, d) = bhai_core::usage::local_day(now_ms());
    let name = format!("BHAI browser {site} {y:04}-{mo:02}-{d:02} {}.png", &new_id()[..6]);
    save_with_dialog(&app, "Save screenshot", &name, "png", png).await
}

fn dirs_pictures() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let p = home.join("Pictures");
    p.is_dir().then_some(p)
}

fn valid_image(u: &str) -> bool {
    ["data:image/png;base64,", "data:image/jpeg;base64,", "data:image/webp;base64,", "data:image/gif;base64,"].iter().any(|p| u.starts_with(p))
}

fn title_from(text: &str) -> String {
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut s: String = t.chars().take(60).collect();
    if t.chars().count() > 60 {
        s.push('…');
    }
    if s.is_empty() {
        "Image".into()
    } else {
        s
    }
}

/// Holds a chat's slot in `runs`. Every command that changes a chat takes the slot FIRST (one lock),
/// so two sends, a send and a compact, or a compact and a delete can never work on the same chat at once.
/// Dropping the guard frees the slot, unless it was handed to a run.
struct Slot {
    runs: Arc<Mutex<HashMap<String, RunHandle>>>,
    id: String,
    cancel: CancellationToken,
    approvals: Approvals,
    armed: bool,
}

impl Drop for Slot {
    fn drop(&mut self) {
        if self.armed {
            self.runs.lock().unwrap().remove(&self.id);
        }
    }
}

fn reserve(state: &AppState, id: &str, busy: &str) -> CmdResult<Slot> {
    let mut runs = state.runs.lock().unwrap();
    if runs.contains_key(id) {
        return Err(busy.into());
    }
    let (cancel, approvals) = (CancellationToken::new(), Approvals::default());
    runs.insert(id.to_string(), RunHandle { cancel: cancel.clone(), approvals: approvals.clone() });
    Ok(Slot { runs: state.runs.clone(), id: id.to_string(), cancel, approvals, armed: true })
}

/// Start the agent on a chat whose slot is held. `restore`: messages to put back if the run ends with
/// no new answer (regenerate must never lose the old answer to a dead server).
fn start_run(state: &AppState, mut slot: Slot, chat: Chat, project: Option<Project>, channel: Channel<Event>, restore: Vec<Message>, direct_image: Option<bhai_core::image::ImageRequest>) {
    let image_model = bhai_core::image::find_model(&engine_host::image_models_dir(&data_root()));
    let image_slot = image_model.as_ref().map(|_| Arc::new(Mutex::new(direct_image)));
    let run_perms = state.perms.lock().unwrap().entry(chat.id.clone()).or_default().clone();
    let rc = RunCtx {
        image: image_slot.clone(),
        cancel: slot.cancel.clone(),
        approvals: slot.approvals.clone(),
        perms: run_perms.clone(),
        // Both browsers: the model picks one from the user's words; Settings › AI browser is the default.
        browser: APP.get().and_then(|a| a.try_state::<Arc<browser_host::BrowserHost>>()).map(|b| b.inner().clone() as Arc<dyn bhai_core::browser::Browser>),
        chrome: APP.get().and_then(|a| a.try_state::<Arc<chrome_link::ChromeLink>>()).map(|b| b.inner().clone() as Arc<dyn bhai_core::browser::Browser>),
        chrome_default: state.settings.lock().unwrap().ai_browser == "chrome",
        sites: state.sites.lock().unwrap().entry(chat.id.clone()).or_default().clone(),
        chrome_sites: state.chrome_sites.lock().unwrap().entry(chat.id.clone()).or_default().clone(),
        last_browser: state.last_browser.lock().unwrap().entry(chat.id.clone()).or_default().clone(),
        tasks: Some(state.tasks.clone()),
        memory: Some(state.memory.clone()),
        tainted: Default::default(),
        servers: Some(state.servers.clone()),
        web: true,
        ocr: Some((engine_host::sidecar("bhai-ocr"), data_root().join("tmp"))),
    };
    slot.armed = false;
    let done_channel = channel.clone();
    let backend_failed = Arc::new(AtomicBool::new(false));
    let host: Arc<dyn Host> = Arc::new(ChannelHost { channel, store: state.store.clone(), usage: state.usage.clone(), backend_failed: backend_failed.clone() });
    let settings = state.settings.lock().unwrap().clone();
    let client = state.client.clone();
    let store = state.store.clone();
    let id = chat.id.clone();
    let base_len = chat.messages.len();
    let runs = state.runs.clone();
    let (engine, models, tunes) = (state.engine.clone(), state.models.clone(), state.tunes.clone());
    let (heavy, usage) = (state.heavy.clone(), state.usage.clone());
    let image_only = image_slot.as_ref().is_some_and(|s| s.lock().unwrap().is_some());
    // A chat outranks tuning: stop it so the two never fight over the engine.
    if let Some(t) = state.tuning.lock().unwrap().as_ref() {
        t.cancel();
    }
    tauri::async_runtime::spawn(async move {
        let (host2, cancel2) = (host.clone(), rc.cancel.clone());
        let shared = tokio::select! {
            g = heavy.clone().read_owned() => Some(g),
            _ = rc.cancel.cancelled() => None,
        };
        // "/codex …": the other AI runs without the chat model (nothing is loaded for it).
        let slash_agent = !image_only && chat.messages.last().is_some_and(|m| m.role == Role::User && bhai_core::agents::slash(&m.content).is_some());
        let mut done = if image_only || shared.is_none() {
            chat
        } else if slash_agent {
            agent::run_slash_agent(host, chat, project, rc).await
        } else if chat.agent.is_some() && !chat.image_mode {
            // Claude Code / Codex is this chat's model: nothing local is loaded.
            bhai_core::chat_agent::run(host, chat, project, rc, usage.clone()).await
        } else {
        if settings.engine == "builtin" && !matches!(engine.status(), EngineStatus::Ready { .. }) {
            host.emit(Event::Notice { text: "Loading the model…".into() });
        }
        match engine_host::resolve(&engine, &tunes, &settings, &models, &rc.cancel).await {
            Ok((settings, lease)) => {
                if lease.is_some() {
                    // Right after a load, a long chat gets its saved prompt cache back.
                    engine.resume_chat(&chat.id).await;
                }
                let chat_id = chat.id.clone();
                let done = agent::run(host, client, settings, chat, project, rc).await;
                if lease.is_some() {
                    let made_request = done.messages[base_len.min(done.messages.len())..].iter().any(|m| m.role == Role::Assistant && m.stats.is_some());
                    engine.note_slot(&chat_id, made_request);
                }
                if backend_failed.load(Ordering::SeqCst) {
                    // llama-server keeps running but every later request fails; the next message starts a fresh one.
                    if let Some(l) = &lease {
                        l.mark_broken();
                    }
                }
                done
            }
            Err(e) => {
                if !rc.cancel.is_cancelled() {
                    host.emit(Event::Error { text: e });
                }
                chat
            }
        }
        };
        drop(shared);
        let wanted = image_slot.as_ref().and_then(|s| s.lock().unwrap().take());
        // A requested picture that was not drawn means there is no new answer (the old one comes back).
        let mut picture_failed = false;
        if let (Some(req), Some(model)) = (wanted, image_model) {
            picture_failed = cancel2.is_cancelled() || !draw_image(&heavy, &engine, &usage, host2.as_ref(), &mut done, &model, &req, &cancel2).await;
        }
        let new_answer = !picture_failed && done.messages[base_len.min(done.messages.len())..].iter().any(|m| m.role == Role::Assistant && (!m.content.is_empty() || !m.tool_calls.is_empty() || !m.images.is_empty()));
        if !restore.is_empty() && !new_answer {
            done.messages.truncate(base_len);
            done.messages.extend(restore);
            done.updated = now_ms();
            let _ = store.save_chat(&done);
        }
        {
            // A thinking level picked after the last model call is kept for the next message.
            let mut r = runs.lock().unwrap();
            r.remove(&id);
            if let Some(e) = run_perms.effort.lock().unwrap().take() {
                done.effort = e;
                let _ = store.save_chat(&done);
            }
        }
        let _ = done_channel.send(Event::Done);
    });
}

/// Draws a picture for `chat` once no chat uses the model: unloads the chat model, runs sd-cli, adds the
/// picture to the chat as an assistant message.
#[allow(clippy::too_many_arguments)]
/// Returns whether the picture was added.
async fn draw_image(heavy: &tokio::sync::RwLock<()>, engine: &Engine, usage: &bhai_core::usage::Ledger, host: &dyn Host, chat: &mut Chat, model: &bhai_core::image::ImageModel, req: &bhai_core::image::ImageRequest, cancel: &CancellationToken) -> bool {
    let progress = |t: &str| host.emit(Event::Progress { text: t.to_string() });
    progress("Waiting for other chats to finish…");
    let _alone = tokio::select! {
        g = heavy.write() => g,
        _ = cancel.cancelled() => { progress(""); return false; }
    };
    progress("Unloading the chat model to make room…");
    let _ = engine.unload(true).await;
    let dir = data_root().join("tmp");
    let _ = store::make_private_dir(&dir);
    let out = dir.join(format!("img-{}.png", new_id()));
    progress("Loading the image model…");
    let t0 = std::time::Instant::now();
    let r = bhai_core::image::generate(&engine_host::sd_binary(), model, req, &out, cancel, |st| {
        host.emit(Event::Progress { text: st.to_string() });
    })
    .await;
    progress("");
    let bytes = match r.and_then(|_| std::fs::read(&out).map_err(Into::into)) {
        Ok(b) => b,
        Err(e) => {
            let _ = std::fs::remove_file(&out);
            if !cancel.is_cancelled() {
                host.emit(Event::Error { text: e.to_string() });
            }
            return false;
        }
    };
    let _ = std::fs::remove_file(&out);
    use base64::Engine as _;
    let mut msg = Message::new(Role::Assistant);
    let (w, h) = bhai_core::image::size_of(&req.size).unwrap_or((1024, 1024));
    msg.content = format!("**Picture** ({w}×{h}, {}, {:.0}s): {}", model.name, t0.elapsed().as_secs_f64(), req.prompt.trim());
    if !req.text.trim().is_empty() {
        // The words go on top with a real font (the model drew none); the user can move, resize and recolour them.
        msg.content.push_str(&format!("\n\nText on the picture: “{}”", req.text.trim()));
        msg.overlay = Some(bhai_core::model::TextOverlay::new(&req.text));
    }
    msg.images = vec![format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(&bytes))];
    chat.messages.push(msg.clone());
    chat.updated = now_ms();
    if let Err(e) = host.save(chat) {
        host.emit(Event::Error { text: format!("could not save the chat: {e}") });
    }
    host.emit(Event::Message { message: msg });
    usage.image();
    true
}

#[tauri::command]
async fn send_message(
    state: State<'_, AppState>,
    chat_id: String,
    text: String,
    images: Vec<String>,
    attachments: Vec<InAttachment>,
    mentions: Vec<String>,
    on_event: Channel<Event>,
) -> CmdResult<Message> {
    if text.len() > MAX_TEXT_BYTES || attachments.iter().map(|a| a.text.len() + a.name.len()).sum::<usize>() > MAX_TEXT_BYTES * 4 {
        return Err("The message is too long; attach big text as a file of the project instead.".into());
    }
    let slot = reserve(&state, &chat_id, "This chat is already answering.")?;
    let mut chat = state.store.load_chat(&chat_id).map_err(e2s)?;
    let project = project_by_id(&state, &chat.project_id)?;
    if images.len() > MAX_IMAGES {
        return Err(format!("At most {MAX_IMAGES} images per message."));
    }
    let img_bytes: usize = images.iter().map(String::len).sum();
    if img_bytes > MAX_IMAGE_BYTES || images.iter().any(|u| !valid_image(u)) {
        return Err("Images must be PNG, JPEG, WebP or GIF and under 24 MB in total.".into());
    }
    let mut msg = Message::new(Role::User);
    msg.content = text.trim_end().to_string();
    msg.images = images;
    for a in attachments.into_iter().take(20) {
        let name: String = a.name.chars().take(200).collect();
        let text: String = a.text.chars().take(MAX_ATTACH_CHARS).collect();
        msg.attachments.push(Attachment { name, text });
    }
    // "/skill-name …" at the start: the skill's instructions go with the message.
    if let Some(word) = msg.content.strip_prefix('/').and_then(|r| r.split_whitespace().next()) {
        if let Some(sk) = state.memory.find_skill(project.as_ref().map(|p| p.id.as_str()), word) {
            msg.attachments.push(Attachment { name: format!("Skill: {}", sk.name), text: format!("The user invoked the skill \"{}\". Follow these instructions:\n{}", sk.name, sk.body) });
        }
    }
    if !mentions.is_empty() {
        let Some(p) = &project else { return Err("@-mentions need a project.".into()) };
        let root = ProjectRoot::new(&p.path).map_err(e2s)?;
        let mut seen = std::collections::HashSet::new();
        for m in mentions.into_iter().take(MAX_MENTIONS) {
            if !seen.insert(m.clone()) {
                continue;
            }
            let abs = root.resolve_existing(&m).map_err(e2s)?;
            let text = tools::read_text(&abs).map_err(|e| format!("{m}: {e}"))?;
            msg.attachments.push(Attachment { name: root.rel(&abs), text: text.chars().take(MAX_ATTACH_CHARS).collect() });
        }
    }
    if msg.content.is_empty() && msg.images.is_empty() && msg.attachments.is_empty() {
        return Err("Type a message first.".into());
    }
    // Image mode, or "/image <description>": draws right away, without the chat model. Checked before
    // anything is saved, so a refused request leaves no unanswered message.
    // In a picture chat a question ("but why is it not Bengali?") goes to the chat model, not to the drawer.
    let slash = msg.content.strip_prefix("/image").filter(|r| r.starts_with(char::is_whitespace));
    let prompt = if chat.image_mode && !bhai_core::image::is_question(&msg.content) { Some(slash.unwrap_or(msg.content.as_str())) } else { slash };
    let direct = prompt.map(|r| bhai_core::image::from_user(r, &chat.image_size));
    if let Some(d) = &direct {
        if bhai_core::image::find_model(&engine_host::image_models_dir(&data_root())).is_none() {
            return Err("No image model is installed yet.".into());
        }
        bhai_core::image::check(d).map_err(e2s)?;
    }
    // "/claude <task>", "/codex <task>": that AI works in the project folder (checked before saving too).
    if direct.is_none() {
        if let Some((id, task)) = bhai_core::agents::slash(&msg.content) {
            let name = bhai_core::agents::name_of(id).unwrap_or(id);
            if project.is_none() {
                return Err(format!("{name} works in a project folder: open this chat in a project first (Code, or Projects › +)."));
            }
            if task.is_empty() {
                return Err(format!("Say what {name} should do, e.g. /{id} review the changes in src for bugs"));
            }
            if bhai_core::agents::find(id).is_none() {
                return Err(format!("{name} is not installed on this computer (or not on your Terminal PATH)."));
            }
        }
    }
    if chat.messages.is_empty() || chat.title == "New chat" {
        chat.title = title_from(&msg.content);
    }
    chat.messages.push(msg.clone());
    chat.updated = now_ms();
    state.store.save_chat(&chat).map_err(e2s)?;
    state.usage.message();
    start_run(&state, slot, chat, project, on_event, vec![], direct);
    Ok(msg)
}

/// Drop the last answer (everything after the last user message) and ask again. The old answer is
/// put back if no new one arrives (server down, Stop before any answer).
#[tauri::command]
async fn regenerate(state: State<'_, AppState>, chat_id: String, on_event: Channel<Event>) -> CmdResult<Chat> {
    let slot = reserve(&state, &chat_id, "This chat is already answering.")?;
    let mut chat = state.store.load_chat(&chat_id).map_err(e2s)?;
    let Some(last_user) = chat.messages.iter().rposition(|m| m.role == Role::User) else {
        return Err("Nothing to regenerate.".into());
    };
    let old_tail = chat.messages.split_off(last_user + 1);
    if old_tail.is_empty() {
        return Err("Nothing to regenerate.".into());
    }
    if let Some(s) = &chat.summary {
        if s.upto > chat.messages.len() {
            chat.summary = None;
        }
    }
    chat.updated = now_ms();
    let project = project_by_id(&state, &chat.project_id)?;
    // Image mode: draw the last request again (a new seed gives a new picture).
    let direct = if chat.image_mode {
        chat.messages.iter().rev().find(|m| m.role == Role::User).filter(|m| !bhai_core::image::is_question(&m.content)).map(|m| bhai_core::image::from_user(m.content.strip_prefix("/image").unwrap_or(&m.content), &chat.image_size)).filter(|r| bhai_core::image::check(r).is_ok())
    } else {
        None
    };
    start_run(&state, slot, chat.clone(), project, on_event, old_tail, direct);
    Ok(chat)
}

#[tauri::command]
fn stop(state: State<'_, AppState>, chat_id: String) {
    if let Some(h) = state.runs.lock().unwrap().get(&chat_id) {
        h.cancel.cancel();
    }
}

#[tauri::command]
fn running_chats(state: State<'_, AppState>) -> Vec<String> {
    state.runs.lock().unwrap().keys().cloned().collect()
}

#[tauri::command]
fn answer_approval(state: State<'_, AppState>, chat_id: String, approval_id: String, decision: String, reason: Option<String>) -> CmdResult<()> {
    let d = match decision.as_str() {
        "allow" => Decision::Allow,
        "allow_all" => Decision::AllowAllEdits,
        "allow_site" => Decision::AllowSite,
        "deny" => Decision::Deny(reason.unwrap_or_default().chars().take(2000).collect()),
        _ => return Err("bad decision".into()),
    };
    let runs = state.runs.lock().unwrap();
    let h = runs.get(&chat_id).ok_or("This chat is not running.")?;
    if h.approvals.answer(&approval_id, d) {
        Ok(())
    } else {
        Err("That request is no longer waiting.".into())
    }
}

/// BHAI's commands answer only BHAI's own page. Web pages in the browser panel (or any other web view)
/// are refused before any command code runs.
fn only_main<F>(inner: F) -> impl Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static
where
    F: Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static,
{
    move |invoke| {
        if invoke.message.webview_ref().label() != "main" {
            invoke.resolver.reject("not allowed");
            return true;
        }
        inner(invoke)
    }
}

// ---------- browser panel (the user's own controls; the AI goes through bhai-core::browser) ----------

#[tauri::command]
fn browser_layout(app: tauri::AppHandle, rect: Option<browser_host::Rect>) {
    app.state::<Arc<browser_host::BrowserHost>>().layout(rect);
}

#[tauri::command]
async fn browser_go(app: tauri::AppHandle, url: String) -> CmdResult<()> {
    let b = app.state::<Arc<browser_host::BrowserHost>>().inner().clone();
    b.go(&url).await.map_err(e2s)
}

#[tauri::command]
fn browser_nav(app: tauri::AppHandle, action: String) -> CmdResult<()> {
    app.state::<Arc<browser_host::BrowserHost>>().nav(&action).map_err(e2s)
}

#[tauri::command]
fn usage_summary(state: State<'_, AppState>) -> bhai_core::usage::Summary {
    state.usage.summary(now_ms())
}

#[tauri::command]
fn browser_new_tab(app: tauri::AppHandle) -> CmdResult<()> {
    let b = app.state::<Arc<browser_host::BrowserHost>>();
    b.new_tab(None).map(|_| ()).map_err(e2s)
}

#[tauri::command]
fn browser_select_tab(app: tauri::AppHandle, id: u32) -> CmdResult<()> {
    app.state::<Arc<browser_host::BrowserHost>>().select_tab(id).map_err(e2s)
}

#[tauri::command]
fn browser_open_external(app: tauri::AppHandle) -> CmdResult<()> {
    use tauri_plugin_opener::OpenerExt;
    let url = app.state::<Arc<browser_host::BrowserHost>>().active_url().ok_or("No web page is open.")?;
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
fn browser_close_others(app: tauri::AppHandle) {
    app.state::<Arc<browser_host::BrowserHost>>().close_others();
}

#[tauri::command]
fn browser_clear_data(app: tauri::AppHandle) -> CmdResult<()> {
    app.state::<Arc<browser_host::BrowserHost>>().clear_data().map_err(e2s)
}

#[tauri::command]
fn browser_close_tab(app: tauri::AppHandle, id: u32) {
    app.state::<Arc<browser_host::BrowserHost>>().close_tab(id);
}

#[tauri::command]
fn browser_close(app: tauri::AppHandle) {
    app.state::<Arc<browser_host::BrowserHost>>().close();
}

#[tauri::command]
fn browser_state(app: tauri::AppHandle) -> browser_host::BrowserState {
    app.state::<Arc<browser_host::BrowserHost>>().state()
}

#[derive(Serialize)]
struct PermsView {
    edits: bool,
    commands: bool,
    bypass: bool,
}

/// What this chat may do without asking. "Accept edits" = edits; "Auto" = edits + commands that are not
/// risky. Takes effect at once, also during an answer (a waiting approval it covers is answered).
#[tauri::command]
fn set_permission(state: State<'_, AppState>, chat_id: String, edits: bool, commands: bool, bypass: Option<bool>) {
    let p = state.perms.lock().unwrap().entry(chat_id).or_default().clone();
    p.set(edits, commands, bypass.unwrap_or(false));
}

#[tauri::command]
fn permission_state(state: State<'_, AppState>, chat_id: String) -> PermsView {
    let p = state.perms.lock().unwrap().get(&chat_id).cloned();
    let get = |f: fn(&bhai_core::agent::Perms) -> &AtomicBool| p.as_deref().is_some_and(|p| f(p).load(Ordering::SeqCst));
    PermsView { edits: get(|p| &p.edits), commands: get(|p| &p.commands), bypass: get(|p| &p.bypass) }
}

#[tauri::command]
async fn compact_chat(state: State<'_, AppState>, chat_id: String) -> CmdResult<Chat> {
    // Holding the slot keeps sends, renames and deletes out until the summary is saved; Stop cancels it.
    let slot = reserve(&state, &chat_id, "Wait for the answer to finish first.")?;
    let mut chat = state.store.load_chat(&chat_id).map_err(e2s)?;
    if chat.messages.len() < 2 {
        return Err("Nothing to compact yet.".into());
    }
    let s = state.settings.lock().unwrap().clone();
    if let Some(t) = state.tuning.lock().unwrap().as_ref() {
        t.cancel();
    }
    // Never next to a picture being drawn (both models together do not fit in memory).
    let _shared = tokio::select! {
        g = state.heavy.read() => g,
        _ = slot.cancel.cancelled() => return Err("Stopped.".into()),
    };
    let (s, _lease) = engine_host::resolve(&state.engine, &state.tunes, &s, &state.models, &slot.cancel).await?;
    agent::compact(&state.client, &s, &mut chat, &slot.cancel).await.map_err(e2s)?;
    state.store.save_chat(&chat).map_err(e2s)?;
    drop(slot);
    Ok(chat)
}

#[tauri::command]
async fn find_files(state: State<'_, AppState>, project_id: String, query: String) -> CmdResult<Vec<String>> {
    let p = project_by_id(&state, &Some(project_id))?.ok_or("no project")?;
    let q: String = query.chars().take(200).collect();
    tauri::async_runtime::spawn_blocking(move || {
        let root = ProjectRoot::new(&p.path).map_err(e2s)?;
        Ok(tools::find_files(&root, &q, 30))
    })
    .await
    .map_err(e2s)?
}

/// macOS: interactive region capture (Space switches to window capture, Esc cancels).
#[tauri::command]
async fn capture_screenshot(app: tauri::AppHandle, state: State<'_, AppState>) -> CmdResult<Option<String>> {
    #[cfg(target_os = "macos")]
    {
        let dir = state.store.dir().join("tmp");
        store::make_private_dir(&dir).map_err(e2s)?;
        let file = dir.join(format!("shot-{}.png", new_id()));
        let win = app.get_window("main");
        if let Some(w) = &win {
            let _ = w.minimize();
        }
        let f2 = file.clone();
        let status = tauri::async_runtime::spawn_blocking(move || {
            std::process::Command::new("/usr/sbin/screencapture").args(["-i", "-x", "-t", "png"]).arg(&f2).stdin(std::process::Stdio::null()).status()
        })
        .await
        .map_err(e2s)?
        .map_err(e2s)?;
        if let Some(w) = &win {
            let _ = w.unminimize();
            let _ = w.set_focus();
        }
        if !status.success() || !file.exists() {
            let _ = std::fs::remove_file(&file);
            return Ok(None); // cancelled
        }
        let bytes = std::fs::read(&file).map_err(e2s);
        let _ = std::fs::remove_file(&file);
        let bytes = bytes?;
        use base64::Engine;
        Ok(Some(format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes))))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, state);
        Err("Screen capture from BHAI is macOS-only for now. Take a screenshot and paste it (Ctrl+V).".into())
    }
}

#[tauri::command]
fn open_url(app: tauri::AppHandle, url: String) -> CmdResult<()> {
    use tauri_plugin_opener::OpenerExt;
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) || url.len() > 4000 || url.chars().any(|c| c.is_control()) {
        return Err("Only web links (http/https) open from BHAI.".into());
    }
    app.opener().open_url(url, None::<&str>).map_err(e2s)
}

// ---------- menu-bar app (same pattern as BHCapture / BHChat) ----------
// Closing the window only hides it: BHAI stays in the menu bar, and the Dock icon is shown only while
// the window is open.

#[cfg(target_os = "macos")]
extern "C" {
    fn bhai_refresh_menu_bar();
}

#[cfg(target_os = "macos")]
static DOCK_SHOWN: AtomicBool = AtomicBool::new(true);

fn set_dock(app: &tauri::AppHandle, show: bool) {
    #[cfg(target_os = "macos")]
    {
        use std::sync::atomic::Ordering;
        if DOCK_SHOWN.swap(show, Ordering::SeqCst) == show {
            return;
        }
        let _ = app.set_activation_policy(if show { tauri::ActivationPolicy::Regular } else { tauri::ActivationPolicy::Accessory });
        if show {
            // Without this the app menus draw but do not open after the switch (macOS quirk).
            let _ = app.run_on_main_thread(|| unsafe { bhai_refresh_menu_bar() });
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (app, show);
}

fn show_main(app: &tauri::AppHandle) {
    if let Some(w) = app.get_window("main") {
        set_dock(app, true);
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn hide_main(app: &tauri::AppHandle) {
    if let Some(w) = app.get_window("main") {
        let _ = w.hide();
    }
    set_dock(app, false);
}

fn build_tray(app: &tauri::App) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
    use tauri::tray::TrayIconBuilder;
    use tauri::Emitter;
    let open_i = MenuItem::with_id(app, "open", "Open BHAI", true, None::<&str>)?;
    let new_i = MenuItem::with_id(app, "new-chat", "New Chat", true, None::<&str>)?;
    let quit_i = MenuItem::with_id(app, "quit", "Quit BHAI", true, None::<&str>)?;
    let status_i = MenuItem::with_id(app, "model-status", "Model: not loaded", false, None::<&str>)?;
    let unload_i = MenuItem::with_id(app, "unload", "Unload Model", false, None::<&str>)?;
    let update_i = MenuItem::with_id(app, "update", "Check for Updates…", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[&open_i, &new_i, &PredefinedMenuItem::separator(app)?, &status_i, &unload_i, &PredefinedMenuItem::separator(app)?, &update_i, &quit_i],
    )?;
    app.manage(TrayItems { status: status_i, unload: unload_i, update: update_i });
    let tray = TrayIconBuilder::with_id("bhai")
        // A template image is recoloured with the menu bar; otherwise it vanishes in dark mode.
        .icon_templated(tauri::image::Image::from_bytes(include_bytes!("../icons/tray.png"))?)
        .tooltip("BHAI")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, ev| match ev.id().as_ref() {
            "open" => show_main(app),
            "new-chat" => {
                show_main(app);
                let _ = app.emit_to("main", "tray-new-chat", ());
            }
            "quit" => app.exit(0),
            "update" => updater::from_tray(app),
            "unload" => {
                let engine = app.state::<AppState>().engine.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = engine.unload(false).await;
                });
            }
            _ => {}
        })
        .build(app)?;
    // Keep the tray alive: dropping it removes the icon from the menu bar.
    app.manage(tray);
    Ok(())
}

pub fn run() {
    let store = match Store::open(data_root()) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("BHAI cannot open its data folder: {e}");
            std::process::exit(1);
        }
    };
    // A damaged settings/projects file stops the app with a message instead of being overwritten.
    let settings = store.load_settings().unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1)
    });
    let projects = store.load_projects().unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1)
    });
    let usage = {
        let s = store.clone();
        Arc::new(bhai_core::usage::Ledger::open(data_root().join("usage.json"), move || {
            s.list_chats().unwrap_or_default().iter().filter_map(|m| s.load_chat(&m.id).ok()).collect()
        }))
    };
    let state = AppState {
        tasks: bhai_core::tasks::Tasks::new(),
        memory: Arc::new(bhai_core::memory::MemoryStore::new(&data_root())),
        sides: Default::default(),
        servers: Arc::new(bhai_core::servers::Servers::new(&data_root())),
        heavy: Arc::new(tokio::sync::RwLock::new(())),
        usage,
        store,
        settings: Mutex::new(settings),
        projects: Mutex::new(projects),
        runs: Arc::new(Mutex::new(HashMap::new())),
        perms: Mutex::new(HashMap::new()),
        sites: Mutex::new(HashMap::new()),
        chrome_sites: Mutex::new(HashMap::new()),
        last_browser: Mutex::new(HashMap::new()),
        client: llm::client(),
        web: llm::web_client(),
        engine: {
            let e = Engine::new(engine_status_changed);
            e.set_kv_dir(data_root().join("kvcache-q8")); // 8-bit cache: never mix with old saves
            remove_old_kv_cache(&data_root().join("kvcache"));
            e
        },
        models: engine_host::models_dir(&data_root()),
        tunes: Arc::new(engine_host::Tunes::open(&data_root())),
        tuning: Mutex::new(None),
        picked_models: Mutex::new(Default::default()),
        voice_dl: Mutex::new(None),
        bn_dl: Mutex::new(None),
        model_dl: Mutex::new(None),
    };

    #[cfg_attr(target_os = "macos", allow(unused_mut))]
    let mut builder = tauri::Builder::default();
    // macOS: one BHAI per data folder, by a lock file inside the private (0700) data folder. The
    // single-instance plugin's socket lives in /tmp, where another account could hold the name and keep
    // BHAI from starting. A second launch asks the first one to show its window and quits.
    #[cfg(target_os = "macos")]
    let _instance_lock = {
        let dir = data_root();
        let _ = bhai_core::store::make_private_dir(&dir);
        let lock = {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(dir.join("bhai.lock"))
        };
        match lock {
            Ok(f) => match f.try_lock() {
                Ok(()) => Some(f),
                Err(std::fs::TryLockError::WouldBlock) => {
                    let _ = std::process::Command::new("/usr/bin/open").args(["-b", "com.biswashost.bhai"]).status();
                    std::process::exit(0);
                }
                Err(_) => None,
            },
            Err(_) => None,
        }
    };
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    {
        if std::env::var("BHAI_DATA_DIR").map(|v| v.is_empty()).unwrap_or(true) {
            builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_main(app)));
        }
    }
    builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(state)
        .manage(terminal::Terminals::default())
        .setup(|app| {
            let _ = APP.set(app.handle().clone());
            app.manage(browser_host::BrowserHost::new(app.handle().clone()));
            app.manage(chrome_link::ChromeLink::start(app.handle().clone()));
            build_tray(app)?;
            updater::start_background(app.handle());
            let _ = std::fs::create_dir_all(&app.state::<AppState>().models);
            // Unload the model after the idle time in Settings (read fresh each check).
            let handle = app.handle().clone();
            let engine = app.state::<AppState>().engine.clone();
            let _rt = tauri::async_runtime::handle().inner().enter();
            engine.spawn_idle_watch(move || {
                let mins = handle.state::<AppState>().settings.lock().unwrap().idle_unload_mins.max(1);
                std::time::Duration::from_secs(mins as u64 * 60)
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            // The red close button hides the window; BHAI keeps running in the menu bar.
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" {
                    api.prevent_close();
                    hide_main(window.app_handle());
                }
            }
        })
        .invoke_handler(only_main(tauri::generate_handler![
            app_info,
            rename_project,
            fork_chat,
            promote_chat,
            servers_list,
            server_save,
            server_delete,
            ssh_key_generate,
            ssh_key_delete,
            ssh_key_pick,
            server_test,
            agents_status,
            agent_set_shown,
            set_chat_agent,
            agents_usage,
            agent_sign_in,
            memory_list,
            memory_save,
            memory_delete,
            memory_undo,
            skill_save,
            skill_delete,
            skill_import,
            skill_export,
            term_open,
            term_write,
            term_resize,
            term_buffer,
            term_list,
            term_close,
            files_list,
            files_read,
            search_chats,
            tasks_list,
            task_output,
            task_stop,
            task_forget,
            chrome_state,
            chrome_setup,
            get_settings,
            save_settings,
            list_models,
            engine_status,
            unload_model,
            list_local_models,
            tune_status,
            tune_model,
            pick_model_file,
            voice_status,
            download_voice_model,
            cancel_voice_download,
            download_bangla_model,
            cancel_bangla_download,
            learn_voice,
            voice_learned,
            set_voice_learned,
            hub_search,
            hub_files,
            hub_download,
            cancel_model_download,
            delete_model,
            transcribe,
            list_projects,
            add_project,
            remove_project,
            list_chats,
            get_chat,
            new_chat,
            set_chat_options,
            set_chat_effort,
            rename_chat,
            set_chat_flags,
            set_image_overlay,
            move_chat,
            export_chat,
            delete_chat,
            send_message,
            regenerate,
            stop,
            running_chats,
            answer_approval,
            set_permission,
            permission_state,
            compact_chat,
            find_files,
            capture_screenshot,
            open_url,
            browser_layout,
            browser_go,
            browser_nav,
            browser_close,
            browser_new_tab,
            usage_summary,
            image_model,
            save_image,
            browser_save_screenshot,
            updater::update_info,
            updater::update_check,
            updater::update_set_auto,
            updater::update_install,
            updater::update_open_page,
            set_chat_image,
            browser_select_tab,
            browser_close_tab,
            browser_open_external,
            browser_close_others,
            browser_clear_data,
            browser_state
        ]))
        .build(tauri::generate_context!())
        .expect("error while building BHAI")
        .run(|app, event| {
            // Clicking the Dock icon (while it is shown) brings the window back.
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = event {
                show_main(app);
            }
            // Quit frees the model's memory before the process ends (a crash frees it via the engine's guard).
            if let tauri::RunEvent::Exit = event {
                app.state::<AppState>().tasks.stop_all();
                app.state::<terminal::Terminals>().close_all();
                // Claude Code / Codex runs end with BHAI: an "allow edits" run must not keep changing files.
                bhai_core::agents::kill_all();
                let engine = app.state::<AppState>().engine.clone();
                // Bounded: quitting never hangs on the engine. If this times out the guard still stops the
                // server when BHAI's process ends (its pipe closes).
                tauri::async_runtime::block_on(async move {
                    let _ = tokio::time::timeout(std::time::Duration::from_secs(12), engine.unload(true)).await;
                });
            }
            let _ = (app, event);
        });
}
