//! Live check of headless Chrome rendering: `cargo run -p phdeskai-core --example web_render -- <url> [shot.png] [--full]`.
//! Profiles go to $PHDESKAI_RENDER_TMP (default: the system temp folder).
#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    let Some(url) = a.get(1) else {
        eprintln!("usage: web_render <url> [shot.png] [--full]");
        std::process::exit(2);
    };
    let shot = a.get(2).filter(|s| !s.starts_with("--")).cloned();
    let Some(chrome) = phdeskai_core::web_render::find_chrome() else {
        println!("ERROR Chrome not found");
        std::process::exit(1);
    };
    println!("chrome: {}", chrome.display());
    let mut opts = phdeskai_core::web_render::Opts { screenshot: shot.is_some(), full_page: a.iter().any(|x| x == "--full"), ..Default::default() };
    if let Ok(t) = std::env::var("PHDESKAI_RENDER_TMP") {
        opts.tmp_base = t.into();
    }
    let t0 = std::time::Instant::now();
    match phdeskai_core::web_render::render(&chrome, url, opts, &tokio_util::sync::CancellationToken::new()).await {
        Ok(r) => {
            let (title, text, links) = phdeskai_core::web_render::text_for_model(&r);
            println!("final url: {}", r.final_url);
            println!("title: {title}");
            println!("time: {} ms, html {} bytes{}", t0.elapsed().as_millis(), r.html.len(), if r.html_cut { " (cut)" } else { "" });
            println!("requests: {} allowed, {} blocked, {} bytes loaded", r.stats.allowed, r.stats.blocked, r.stats.bytes);
            println!("links: {}", links.len());
            println!("text: {}", text.chars().take(600).collect::<String>());
            if let (Some(path), Some(png)) = (shot, r.screenshot_png) {
                match std::fs::write(&path, &png) {
                    Ok(()) => println!("screenshot: {path} ({} bytes)", png.len()),
                    Err(e) => println!("ERROR writing {path}: {e}"),
                }
            }
        }
        Err(e) => println!("ERROR {e} ({} ms)", t0.elapsed().as_millis()),
    }
}
