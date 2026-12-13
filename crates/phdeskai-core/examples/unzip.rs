//! `cargo run -p phdeskai-core --example unzip -- <file.zip> [<dest folder>]`: shows what PhDeskAI would unpack (the
//! approval-card text); with a destination folder, unpacks it there into a new sub-folder.
fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 2 {
        eprintln!("usage: unzip <file.zip> [<dest folder>]");
        std::process::exit(2);
    }
    let zip = std::path::Path::new(&a[1]);
    let plan = match phdeskai_core::unzip::plan(zip) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    };
    print!("{}", phdeskai_core::unzip::summary(&plan));
    let Some(dest) = a.get(2) else { return };
    let progress = |done: u64, total: u64| eprint!("\r{done} / {total} bytes");
    match phdeskai_core::unzip::extract(zip, std::path::Path::new(dest), &plan, &|| false, &progress) {
        Ok(r) => println!("\nunpacked {} files, {} bytes into {}", r.files, r.bytes, r.folder.display()),
        Err(e) => {
            eprintln!("\nerror: {e}");
            std::process::exit(1);
        }
    }
}
