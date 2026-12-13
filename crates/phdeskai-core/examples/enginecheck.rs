//! Live check of the engine manager (no app needed):
//!   cargo run --release -p phdeskai-core --example enginecheck -- <llama-server> <model part 1> <scratch dir> [tune]
//! Runs auto-tune when "tune" is given, then checks the disk prompt cache: a long chat, unload (saves it),
//! load again, resume the chat, and the next request should reuse the cache.

use std::path::PathBuf;
use std::time::Instant;

use phdeskai_core::engine::{self, Engine, EngineSpec};
use tokio_util::sync::CancellationToken;

/// One request for `chat`, marked as that chat in the slot (as the app does at the end of a run).
async fn ask(engine: &std::sync::Arc<Engine>, spec: &EngineSpec, chat: &str, msgs: serde_json::Value) -> serde_json::Value {
    let (ep, _lease) = engine.ensure(spec).await.expect("engine");
    let body = serde_json::json!({"model": ep.model, "messages": msgs, "max_tokens": 4, "reasoning_effort": "low"});
    let v = reqwest::Client::new().post(format!("{}/chat/completions", ep.base_url)).bearer_auth(&ep.api_key).json(&body).send().await.unwrap().json().await.unwrap();
    engine.note_slot(chat, true);
    v
}

#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (bin, model, dir) = (PathBuf::from(&a[1]), PathBuf::from(&a[2]), PathBuf::from(&a[3]));
    let m = engine::describe_model(&model).expect("model");
    let engine = Engine::new(|s| println!("  status: {s:?}"));
    engine.set_kv_dir(dir.join("kvcache"));
    let spec = EngineSpec { binary: bin, model: model.clone(), mmproj: None, ctx: 32768, alias: m.name.clone(), mtp: engine::has_mtp(&model), ubatch: 0, ngram: false, kv_q8: std::env::var("PHDESKAI_KV_Q8").map(|v| v != "0").unwrap_or(true), ctx_auto: false, stamp: m.stamp };

    if a.get(4).map(String::as_str) == Some("tune") {
        let t0 = Instant::now();
        let t = engine::auto_tune(&engine, &spec, engine::has_mtp(&model), &CancellationToken::new()).await.expect("tune");
        println!("TUNE {:?} in {:.0}s", t, t0.elapsed().as_secs_f64());
        if a.get(5).map(String::as_str) == Some("only") {
            return;
        }
    }

    let chat = "enginecheckchat1";
    let sys = format!("You are helpful. {}", "Chat background text. ".repeat(1500));
    let m1 = serde_json::json!([{"role":"system","content":sys},{"role":"user","content":"Say hi"}]);
    engine.resume_chat(chat).await;
    let v = ask(&engine, &spec, chat, m1).await;
    println!("turn 1: prompt_n={} prompt_ms={:.0}", v["timings"]["prompt_n"], v["timings"]["prompt_ms"].as_f64().unwrap_or(0.0));
    println!("unload (saves the cache): {:?}", engine.unload(false).await);
    for e in std::fs::read_dir(dir.join("kvcache")).unwrap().flatten() {
        let md = e.metadata().unwrap();
        use std::os::unix::fs::PermissionsExt;
        println!("  saved {} {} MB mode {:o}", e.file_name().to_string_lossy(), md.len() >> 20, md.permissions().mode() & 0o777);
    }
    // Load again and continue the same chat.
    let (_ep, lease) = engine.ensure(&spec).await.expect("engine");
    engine.resume_chat(chat).await;
    drop(lease);
    let m2 = serde_json::json!([{"role":"system","content":sys},{"role":"user","content":"Say hi"},{"role":"assistant","content":"hi"},{"role":"user","content":"again"}]);
    let v = ask(&engine, &spec, chat, m2).await;
    println!("turn 2 after reload: prompt_n={} cache_n={} prompt_ms={:.0}", v["timings"]["prompt_n"], v["timings"]["cache_n"], v["timings"]["prompt_ms"].as_f64().unwrap_or(0.0));
    engine.forget_chat(chat);
    println!("after forget: {} files", std::fs::read_dir(dir.join("kvcache")).unwrap().count());
    let _ = engine.unload(true).await;
}
