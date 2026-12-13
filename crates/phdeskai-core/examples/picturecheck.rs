//! Live check of online pictures: `cargo run -p phdeskai-core --example picturecheck -- <settings.json> <connection name> <model> <out.png> "<prompt>" [size]`.
//! Reads the connection's address and key from a PhDeskAI settings file (the key is never printed).
use phdeskai_core::image::{generate_online, ImageRequest};

#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    let s: serde_json::Value = serde_json::from_slice(&std::fs::read(&a[1]).unwrap()).unwrap();
    let c = s["connections"].as_array().unwrap().iter().find(|c| c["name"] == a[2].as_str()).expect("no such connection");
    let req = ImageRequest { prompt: a[5].clone(), size: a.get(6).cloned().unwrap_or_default(), seed: None, text: String::new() };
    let t = std::time::Instant::now();
    match generate_online(c["base_url"].as_str().unwrap(), c["api_key"].as_str().unwrap(), &a[3], &req, &Default::default()).await {
        Ok((b, mime)) => {
            std::fs::write(&a[4], &b).unwrap();
            println!("ok {mime} {:?} {} bytes in {:.1}s", phdeskai_core::image::dimensions(&b), b.len(), t.elapsed().as_secs_f64());
        }
        Err(e) => println!("error: {e}"),
    }
}
