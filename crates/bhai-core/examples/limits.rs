//! Prints the subscription limits that are free to read (Codex, Gemini): `cargo run -p bhai-core --example limits`.
fn main() {
    let now = bhai_core::now_ms();
    for l in bhai_core::agents::read_limits(now) {
        println!("{}: {}", l.agent, l.note.clone().unwrap_or_default());
        for w in &l.windows {
            println!("  {}: {:.0}% used{}", w.label, w.used_percent, w.resets_at.map(|r| format!(" · {}", bhai_core::limits::fmt_reset(r, now))).unwrap_or_default());
        }
    }
}
