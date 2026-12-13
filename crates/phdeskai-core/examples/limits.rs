//! Prints the subscription limits that are free to read (Codex, Gemini): `cargo run -p phdeskai-core --example limits`.
fn main() {
    let now = phdeskai_core::now_ms();
    for l in phdeskai_core::agents::read_limits(now) {
        println!("{}: {}", l.agent, l.note.clone().unwrap_or_default());
        for w in &l.windows {
            println!("  {}: {:.0}% used{}", w.label, w.used_percent, w.resets_at.map(|r| format!(" · {}", phdeskai_core::limits::fmt_reset(r, now))).unwrap_or_default());
        }
    }
}
