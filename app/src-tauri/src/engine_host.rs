//! Connects the core's built-in engine to the app: which binary, which model, and the settings a run
//! should use (the built-in server's address and key replace the external server's for that run only).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use phdeskai_core::engine::{self, Engine, EngineSpec, Lease, LocalModel, Tune};
use phdeskai_core::llm::ModelInfo;
use phdeskai_core::model::Settings;
use tokio_util::sync::CancellationToken;

/// The engine ships inside the app: next to PhDeskAI's own executable (Contents/MacOS on macOS), never a
/// user-writable path. Debug builds may point elsewhere for development.
pub fn engine_binary() -> PathBuf {
    #[cfg(debug_assertions)]
    if let Ok(p) = std::env::var("PHDESKAI_ENGINE_BIN") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let name = if cfg!(windows) { "llama-server.exe" } else { "llama-server" };
    exe.parent().map(|d| d.join(name)).unwrap_or_else(|| PathBuf::from(name))
}

/// whisper-cli, shipped next to PhDeskAI's executable like the engine.
pub fn whisper_binary() -> PathBuf {
    #[cfg(debug_assertions)]
    if let Ok(p) = std::env::var("PHDESKAI_WHISPER_BIN") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let name = if cfg!(windows) { "whisper-cli.exe" } else { "whisper-cli" };
    exe.parent().map(|d| d.join(name)).unwrap_or_else(|| PathBuf::from(name))
}

/// A helper program shipped next to PhDeskAI's executable (`Contents/MacOS` on macOS).
pub fn sidecar(name: &str) -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    let file = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    exe.parent().map(|d| d.join(&file)).unwrap_or_else(|| PathBuf::from(file))
}

/// sd-cli (stable-diffusion.cpp), shipped next to PhDeskAI's executable like the engine.
pub fn sd_binary() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    let name = if cfg!(windows) { "sd-cli.exe" } else { "sd-cli" };
    exe.parent().map(|d| d.join(name)).unwrap_or_else(|| PathBuf::from(name))
}

pub fn image_models_dir(data_root: &Path) -> PathBuf {
    data_root.join("image-models")
}

pub fn models_dir(data_root: &Path) -> PathBuf {
    data_root.join("models")
}

/// The model the built-in engine should run: the chosen one, else the first one found.
pub fn chosen_model(s: &Settings, models: &Path) -> Result<LocalModel, String> {
    if !s.local_model.is_empty() {
        return engine::describe_model(Path::new(&s.local_model)).map_err(|e| format!("The chosen model cannot be used: {e}. Pick another in Settings."));
    }
    engine::scan_models(models)
        .into_iter()
        .next()
        .ok_or_else(|| format!("No model yet. Put a .gguf model in {} or pick one in Settings.", models.display()))
}

/// The settings a model runs with: what the user set, else what auto-tune measured, else safe guesses
/// (context from memory; the model's own speed-up head when it has one).
pub fn spec(s: &Settings, m: &LocalModel, tunes: &Tunes) -> EngineSpec {
    let tune = tunes.get(&m.path);
    let ctx = if s.engine_ctx > 0 { s.engine_ctx } else { engine::auto_ctx(engine::total_ram_bytes(), m.main_bytes) };
    let mtp = match s.engine_mtp.as_str() {
        "on" => mtp_capable(&m.path),
        "off" => false,
        _ => tune.as_ref().map(|t| t.mtp).unwrap_or_else(|| mtp_capable(&m.path)),
    };
    let ubatch = tune.as_ref().map(|t| t.ubatch).unwrap_or(0);
    // Only when measured as a win on this model (auto-tune).
    let ngram = tune.as_ref().is_some_and(|t| t.ngram);
    EngineSpec { ngram, binary: engine_binary(), model: m.path.clone(), mmproj: m.mmproj.clone(), ctx, alias: m.name.clone(), mtp, ubatch, kv_q8: true, ctx_auto: s.engine_ctx == 0, stamp: m.stamp }
}

/// Cache key for facts read from a model file: its path and identity (a replaced file is re-read).
fn file_key(path: &Path) -> (PathBuf, u64) {
    (path.to_path_buf(), std::fs::metadata(path).map(|m| engine::file_stamp(&m)).unwrap_or(0))
}

fn mtp_capable(path: &Path) -> bool {
    static CACHE: OnceLock<Mutex<HashMap<(PathBuf, u64), bool>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let key = file_key(path);
    if let Some(v) = cache.lock().unwrap().get(&key) {
        return *v;
    }
    let v = engine::has_mtp(path);
    cache.lock().unwrap().insert(key, v);
    v
}

/// Auto-tune results per model file, kept in `tuning.json` (0600) in the data folder.
pub struct Tunes {
    file: PathBuf,
    map: Mutex<HashMap<PathBuf, Tune>>,
}

impl Tunes {
    pub fn open(data_root: &Path) -> Tunes {
        let file = data_root.join("tuning.json");
        let map = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Tunes { file, map: Mutex::new(map) }
    }
    pub fn get(&self, p: &Path) -> Option<Tune> {
        let t = self.map.lock().unwrap().get(p).cloned()?;
        // Measured on different hardware (memory changed) or on a file since replaced: measure again.
        // The same stamp the tune was saved with: folded over every part of a split model.
        // An older tune FORMAT is still used (its missing options stay off); Settings offers to measure again
        // instead of doing it by itself (his 1/a, 2026-12-11: no surprise re-measuring after an update).
        let stamp = engine::describe_model(p).map(|m| m.stamp).unwrap_or(0);
        (t.ram == engine::total_ram_bytes() && t.stamp == stamp).then_some(t)
    }
    pub fn put(&self, p: &Path, t: Tune) {
        let mut m = self.map.lock().unwrap();
        m.insert(p.to_path_buf(), t);
        if let Ok(b) = serde_json::to_vec_pretty(&*m) {
            let _ = phdeskai_core::store::write_private(&self.file, &b);
        }
    }
}

/// Measures the model and stores the fastest setup. The caller makes sure no chat is answering.
pub async fn tune(engine: &Arc<Engine>, tunes: &Tunes, s: &Settings, models: &Path, cancel: &CancellationToken) -> Result<Tune, String> {
    let m = chosen_model(s, models)?;
    let mut plain = s.clone();
    plain.engine_mtp = "off".into();
    let base = spec(&plain, &m, tunes);
    let t = engine::auto_tune(engine, &base, mtp_capable(&m.path), cancel).await.map_err(|e| e.to_string())?;
    tunes.put(&m.path, t.clone());
    Ok(t)
}

pub fn tune_of(s: &Settings, models: &Path, tunes: &Tunes) -> Option<Tune> {
    chosen_model(s, models).ok().and_then(|m| tunes.get(&m.path))
}

/// Thinking levels per model file, read once from its header.
fn efforts(path: &Path) -> (Vec<String>, Option<String>) {
    static CACHE: OnceLock<Mutex<HashMap<(PathBuf, u64), (Vec<String>, Option<String>)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let key = file_key(path);
    if let Some(v) = cache.lock().unwrap().get(&key) {
        return v.clone();
    }
    let tpl = engine::gguf_string(path, "tokenizer.chat_template").unwrap_or_default();
    let v = engine::template_efforts(&tpl);
    cache.lock().unwrap().insert(key, v.clone());
    v
}

/// Whether the chosen model has a vision file (it may not be loaded yet).
pub fn has_vision_file(s: &Settings, models: &Path) -> bool {
    s.engine == "builtin" && chosen_model(s, models).is_ok_and(|m| m.mmproj.is_some())
}

/// What the UI shows for the built-in model, without loading it.
pub fn model_info(s: &Settings, models: &Path, tunes: &Tunes) -> Result<ModelInfo, String> {
    let m = chosen_model(s, models)?;
    let sp = spec(s, &m, tunes);
    let (efforts, default_effort) = efforts(&m.path);
    Ok(ModelInfo { id: m.name, context_length: Some(sp.ctx), vision: Some(m.mmproj.is_some()), efforts, default_effort })
}

/// The settings a run uses. Built-in engine: start it if needed (stoppable through `cancel`) and hold a
/// lease so it is not unloaded mid-answer. The model's vision file (~0.9 GB of RAM) is loaded only when
/// `vision` says the chat needs pictures; a server already running with it keeps it (no reload).
pub async fn resolve(engine: &Arc<Engine>, tunes: &Tunes, s: &Settings, models: &Path, vision: bool, cancel: &CancellationToken) -> Result<(Settings, Option<Lease>), String> {
    if s.engine != "builtin" {
        return Ok((s.clone(), None));
    }
    let m = chosen_model(s, models)?;
    let mut sp = spec(s, &m, tunes);
    if !vision && sp.mmproj.is_some() {
        // Waiting for another chat's model load must stay stoppable.
        let keep = tokio::select! {
            k = engine.runs(&sp) => k,
            _ = cancel.cancelled() => return Err("Stopped while the model was loading.".into()),
        };
        if !keep {
            sp.mmproj = None;
        }
    }
    let (ep, lease) = tokio::select! {
        r = engine.ensure(&sp) => r.map_err(|e| e.to_string())?,
        _ = cancel.cancelled() => return Err("Stopped while the model was loading.".into()),
    };
    let mut out = s.clone();
    out.base_url = ep.base_url;
    out.api_key = ep.api_key;
    out.model = ep.model;
    out.context_override = ep.ctx;
    out.vision_now = Some(sp.mmproj.is_some());
    Ok((out, Some(lease)))
}
