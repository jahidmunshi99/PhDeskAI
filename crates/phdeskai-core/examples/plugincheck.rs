//! Lists the plugins PhDeskAI finds (nothing is installed):
//!   cargo run -p phdeskai-core --example plugincheck -- ~/.claude/plugins   (installed ones: cache/ + synced/)
fn main() {
    let dir = std::env::args().nth(1).expect("usage: plugincheck <folder>");
    for f in phdeskai_core::plugins::scan_installed_claude(std::path::Path::new(&dir)) {
        println!("{} {} ({}) — not imported: {:?}", f.name, f.version, f.author, f.skipped);
        for p in &f.parts {
            println!("   [{}] {}{}", p.kind, p.name, if p.claude_only { "  (Claude-only)" } else { "" });
        }
    }
}
