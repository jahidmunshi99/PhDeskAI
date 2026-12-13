//! Transcribes a WAV with the voice path PhDeskAI uses:
//! `cargo run -p phdeskai-core --example voice -- <whisper-cli> <model|-> <wav> [lang auto|en|bn] [bangla-model]`
#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    let wav = std::fs::read(&a[3]).unwrap();
    let lang = a.get(4).map(String::as_str).unwrap_or("auto");
    let model = (a[2] != "-").then(|| std::path::PathBuf::from(&a[2]));
    let bn = a.get(5).map(std::path::PathBuf::from);
    let t0 = std::time::Instant::now();
    let tmp = std::env::temp_dir().join("phdeskai-voice-test");
    let r = phdeskai_core::voice::transcribe(a[1].as_ref(), model.as_deref(), bn.as_deref(), &tmp, &wav, lang, &Default::default(), &Default::default()).await;
    match r {
        Ok(h) => println!("bangla={} {} ({} ms)", h.bangla, h.text, t0.elapsed().as_millis()),
        Err(e) => println!("error: {e}"),
    }
}
