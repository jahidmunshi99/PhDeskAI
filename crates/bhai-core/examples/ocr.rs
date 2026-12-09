//! `cargo run -p bhai-core --example ocr -- <bhai-ocr> <picture.png>`: the text a no-vision model would get.
#[tokio::main]
async fn main() {
    use base64::Engine as _;
    let a: Vec<String> = std::env::args().collect();
    let url = format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(std::fs::read(&a[2]).unwrap()));
    let t = std::time::Instant::now();
    let r = bhai_core::ocr::read(a[1].as_ref(), &std::env::temp_dir().join("bhai-ocr-test"), &url).await;
    println!("{:?} ({} ms)", r.map(|t| t.chars().take(300).collect::<String>()), t.elapsed().as_millis());
}
