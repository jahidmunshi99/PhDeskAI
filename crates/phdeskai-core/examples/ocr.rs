//! `cargo run -p phdeskai-core --example ocr -- <phdeskai-ocr> <picture> [<tesseract> <tessdata-dir>]`: the text a
//! no-vision model would get. `PHDESKAI_OCR_PORTABLE=1` reads it the Windows/Linux way (Rust decoding + Tesseract only;
//! `<phdeskai-ocr>` is then unused, pass `-`).
#[tokio::main]
async fn main() {
    use base64::Engine as _;
    let a: Vec<String> = std::env::args().collect();
    if std::env::var_os("PHDESKAI_OCR_PORTABLE").is_some() {
        phdeskai_core::ocr::force_portable(true);
    }
    let mime = match a[2].rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        _ => "image/png",
    };
    let url = format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(std::fs::read(&a[2]).unwrap()));
    let o = phdeskai_core::ocr::Ocr {
        helper: a[1].clone().into(),
        tmp: std::env::temp_dir().join("phdeskai-ocr-test"),
        tesseract: a.get(3).zip(a.get(4)).map(|(b, d)| (b.into(), d.into())),
    };
    let t = std::time::Instant::now();
    let r = phdeskai_core::ocr::read(&o, &url).await;
    match r {
        Ok(text) => println!("{text}\n({} ms)", t.elapsed().as_millis()),
        Err(e) => println!("error: {e}"),
    }
}
