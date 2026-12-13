//! Prints what Settings › Claude Code & Codex will show: `cargo run -p phdeskai-core --example agent_status`.
fn main() {
    for s in phdeskai_core::agents::statuses() {
        println!(
            "{}: installed={} signed_in={} method={:?} version={:?} expires={:?} models={} default={:?}/{:?} error={:?}",
            s.name, s.installed, s.signed_in, s.method, s.version, s.expires, s.models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>().join(","), s.default_model, s.default_effort, s.error
        );
    }
}
