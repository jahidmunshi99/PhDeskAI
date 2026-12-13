//! Live check of a handed-off run (what `/claude …`, `/codex …`, `/gemini …` do), without the app.
//! cargo run -p phdeskai-core --example handoff -- <agent id> <project dir> "<task>" [edits]
use tokio_util::sync::CancellationToken;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let (id, dir, task) = (&a[0], std::path::Path::new(&a[1]), &a[2]);
    let edits = a.get(3).is_some_and(|x| x == "edits");
    let ag = phdeskai_core::agents::find(id).expect("not installed");
    let r = phdeskai_core::agents::run(&ag, dir, task, edits, &CancellationToken::new(), &mut |p| eprintln!("… {p}")).expect("run failed");
    println!("ok={} ms={} usage={}\n--- transcript ---\n{}\n--- answer ---\n{}", r.ok, r.ms, r.usage, r.transcript, r.answer);
}
