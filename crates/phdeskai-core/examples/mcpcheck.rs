//! Live connector (MCP) check, in a throwaway data folder.
//!
//!   cargo run -p phdeskai-core --example mcpcheck -- <scratch-dir> stdio <command> [args…]
//!   cargo run -p phdeskai-core --example mcpcheck -- <scratch-dir> http <url>
//!
//! Starts the server, lists its tools with their class (read / write / risky), calls `echo` when it has one,
//! and stops it.

use phdeskai_core::mcp::{class_of, Hub, ServerForm};
use serde_json::json;
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 3 {
        eprintln!("usage: mcpcheck <scratch-dir> stdio <command> [args…] | http <url>");
        std::process::exit(2);
    }
    let hub = Hub::new(std::path::Path::new(&a[0]));
    let form = match a[1].as_str() {
        "stdio" => ServerForm { id: String::new(), name: "check".into(), kind: "stdio".into(), command: a[2].clone(), args: a[3..].to_vec(), url: String::new(), env: vec![], headers: vec![], enabled: true, oauth: None, source: String::new() },
        _ => ServerForm { id: String::new(), name: "check".into(), kind: "http".into(), command: String::new(), args: vec![], url: a[2].clone(), env: vec![], headers: vec![], enabled: true, oauth: None, source: String::new() },
    };
    let cfg = hub.store.save(form).expect("save");
    let t0 = std::time::Instant::now();
    let o = hub.offer(false, &[]).await;
    println!("started in {:.1}s; problems: {:?}; {} tools offered", t0.elapsed().as_secs_f32(), o.problems, o.defs.len());
    let c = hub.conn(&cfg).await.expect("conn");
    for t in c.tools.lock().unwrap().iter() {
        println!("  {:<28} {:?}", t.name, class_of(t));
    }
    let read_only = hub.offer(true, &[]).await;
    println!("read-only modes get {} tools", read_only.defs.len());
    // The model's name for `echo` is looked up from the last offer.
    let _ = hub.offer(false, &[]).await;
    if let Some((cfg, t)) = hub.resolve("mcp__check__echo") {
        let r = hub.call(&cfg, &t.name, json!({"message": "hello from PhDeskAI"}), &CancellationToken::new()).await;
        println!("echo → {r:?}");
    }
    hub.stop_all().await;
    println!("stopped");
}
