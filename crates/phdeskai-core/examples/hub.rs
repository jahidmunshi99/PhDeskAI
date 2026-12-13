//! `cargo run -p phdeskai-core --example hub -- search <query>` or `-- files <owner/name>` (no downloads).
#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let c = reqwest::Client::new();
    match a.first().map(String::as_str) {
        Some("search") => {
            for m in phdeskai_core::hub::search(&c, a.get(1).map(String::as_str).unwrap_or("")).await.unwrap().iter().take(8) {
                println!("{} dl={} gated={}", m.id, m.downloads, m.gated);
            }
        }
        Some("files") => {
            let r = phdeskai_core::hub::files(&c, &a[1]).await.unwrap();
            for ch in &r.choices {
                println!("{} {:.2} GB files={}", ch.name, ch.size as f64 / 1e9, ch.files.len());
            }
            for p in &r.projectors {
                println!("projector {} {:.2} GB", p.path, p.size as f64 / 1e9);
            }
        }
        Some("download") => {
            // download <id> <key> <models_dir> [stop_after_bytes]
            let r = phdeskai_core::hub::files(&c, &a[1]).await.unwrap();
            let ch = r.choices.iter().find(|x| x.key == a[2]).expect("no such key").clone();
            let stop: u64 = a.get(4).and_then(|x| x.parse().ok()).unwrap_or(u64::MAX);
            let cancel = tokio_util::sync::CancellationToken::new();
            let c2 = cancel.clone();
            let progress = move |f: &str, done: u64, total: u64| {
                if done >= stop {
                    c2.cancel();
                }
                if f.starts_with("Checking") || done == total {
                    println!("{f} {done}/{total}");
                }
            };
            let t = std::time::Instant::now();
            match phdeskai_core::hub::download(&c, std::path::Path::new(&a[3]), &a[1], &ch.files, &progress, &cancel).await {
                Ok(m) => println!("OK {} {} bytes in {:.1}s", m.path.display(), m.size_bytes, t.elapsed().as_secs_f64()),
                Err(e) => println!("ERR {e} after {:.1}s", t.elapsed().as_secs_f64()),
            }
        }
        Some("delete") => {
            let files = phdeskai_core::hub::model_files_for_delete(std::path::Path::new(&a[1]), std::path::Path::new(&a[2])).unwrap();
            println!("deleting {files:?}");
            phdeskai_core::hub::delete_files(std::path::Path::new(&a[1]), &files).unwrap();
        }
        _ => eprintln!("search <q> | files <id>"),
    }
}
