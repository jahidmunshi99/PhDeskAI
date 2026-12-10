//! `cargo run -p bhai-core --example ocr -- <bhai-ocr> <picture.png> [<tesseract> <tessdata-dir>]`: the text a
//! no-vision model would get.
#[tokio::main]
async fn main() {
    use base64::Engine as _;
    let a: Vec<String> = std::env::args().collect();
    let url = format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(std::fs::read(&a[2]).unwrap()));
    let o = bhai_core::ocr::Ocr {
        helper: a[1].clone().into(),
        tmp: std::env::temp_dir().join("bhai-ocr-test"),
        tesseract: a.get(3).zip(a.get(4)).map(|(b, d)| (b.into(), d.into())),
    };
    let t = std::time::Instant::now();
    let r = bhai_core::ocr::read(&o, &url).await;
    match r {
        Ok(text) => println!("{text}\n({} ms)", t.elapsed().as_millis()),
        Err(e) => println!("error: {e}"),
    }
}
