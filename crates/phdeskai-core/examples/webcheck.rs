//! Live check of the internet tools: `cargo run -p phdeskai-core --example webcheck -- search "<query>"` or `-- fetch <url>`.
//! A Brave key in BRAVE_KEY uses Brave Search instead of DuckDuckGo.
#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    match a.get(1).map(String::as_str) {
        Some("search") => {
            let key = std::env::var("BRAVE_KEY").unwrap_or_default();
            match phdeskai_core::web::search(&a[2], 5, &key).await {
                Ok(h) => println!("{}", phdeskai_core::web::hits_for_model(&a[2], &h, if key.is_empty() { "DuckDuckGo" } else { "Brave" })),
                Err(e) => println!("ERROR {e}"),
            }
        }
        Some("fetch") => match phdeskai_core::web::fetch(&a[2]).await {
            Ok(p) => println!("{}", phdeskai_core::web::page_for_model(&p, 0).chars().take(1500).collect::<String>()),
            Err(e) => println!("ERROR {e}"),
        },
        _ => eprintln!("usage: webcheck search <query> | fetch <url>"),
    }
}
