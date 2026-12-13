//! `cargo run --release -p phdeskai-core --example voice_bn -- <voice-dir> <whisper-quantize>`: the in-app Bangla
//! model preparation (download from source → convert → shrink → check), printing each stage.
#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let t = std::time::Instant::now();
    let last = std::sync::Mutex::new(None);
    let r = phdeskai_core::voice::prepare_bangla(&client, a[1].as_ref(), a[2].as_ref(), |s, d, n| {
        let mut l = last.lock().unwrap();
        if *l != Some(s) {
            println!("{:>5.1}s {s:?} {d}/{n}", t.elapsed().as_secs_f64());
            *l = Some(s);
        }
    }, &Default::default()).await;
    println!("{r:?} ({:.1} s)", t.elapsed().as_secs_f64());
}
