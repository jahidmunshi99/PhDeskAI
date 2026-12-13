//! Lists the models PhDeskAI would find in a folder, with their thinking levels: `cargo run -p phdeskai-core --example models -- <dir>`
fn main() {
    let dir = std::env::args().nth(1).expect("usage: models <dir>");
    for m in phdeskai_core::engine::scan_models(std::path::Path::new(&dir)) {
        let t0 = std::time::Instant::now();
        let tpl = phdeskai_core::engine::gguf_string(&m.path, "tokenizer.chat_template").unwrap_or_default();
        let (e, d) = phdeskai_core::engine::template_efforts(&tpl);
        let ram = phdeskai_core::engine::total_ram_bytes();
        let mtp = phdeskai_core::engine::has_mtp(&m.path);
        println!("mtp={mtp} {} parts={} size={:.1}GB main={:.1}GB mmproj={} efforts={:?} default={:?} ctx={} ({} ms)", m.name, m.parts, m.size_bytes as f64 / 1e9, m.main_bytes as f64 / 1e9, m.mmproj.is_some(), e, d, phdeskai_core::engine::auto_ctx(ram, m.main_bytes), t0.elapsed().as_millis());
    }
}
