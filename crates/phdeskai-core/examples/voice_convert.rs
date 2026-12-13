//! `cargo run --release -p phdeskai-core --example voice_convert -- <hf-dir> <out.bin>`: the in-app converter, by hand.
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let t = std::time::Instant::now();
    let r = phdeskai_core::voice_convert::convert(a[1].as_ref(), a[2].as_ref(), &|| false, &mut |_, _| {});
    println!("{r:?} ({:.1} s)", t.elapsed().as_secs_f64());
}
