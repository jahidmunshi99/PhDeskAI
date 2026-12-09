//! Transcribes a WAV with the voice path BHAI uses: `cargo run -p bhai-core --example voice -- <whisper-cli> <model> <wav>`
#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    let wav = std::fs::read(&a[3]).unwrap();
    let t0 = std::time::Instant::now();
    let tmp = std::env::temp_dir().join("bhai-voice-test");
    let r = bhai_core::voice::transcribe(a[1].as_ref(), a[2].as_ref(), &tmp, &wav, "auto", &Default::default()).await;
    println!("{:?} ({} ms)", r, t0.elapsed().as_millis());
}
