//! Live check of the updater against GitHub: `cargo run -p phdeskai-core --example update_check -- <version> [download-dir]`.
#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    let cur = a.get(1).map(String::as_str).unwrap_or("0.0.1");
    let got = phdeskai_core::update::fetch_latest(cur).await;
    println!("{got:?}");
    if let (Ok(Some(av)), Some(dir)) = (got, a.get(2)) {
        let t = tokio_util::sync::CancellationToken::new();
        match phdeskai_core::update::download(&av, std::path::Path::new(dir), &t).await {
            Ok(p) => println!("downloaded and signature OK: {}", p.display()),
            Err(e) => println!("download refused: {e}"),
        }
    }
}
