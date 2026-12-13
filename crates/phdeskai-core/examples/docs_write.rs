//! Try the document writers.
//!   cargo run -p phdeskai-core --example docs_write -- docx <in.md> <out.docx>
//!   cargo run -p phdeskai-core --example docs_write -- html <in.md> <out.html>
//!   cargo run -p phdeskai-core --example docs_write -- xlsx <in.csv|in.md|in.txt> <out.xlsx>

use phdeskai_core::docs_write;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 3 {
        eprintln!("usage: docs_write docx|html|xlsx <input> <output>");
        std::process::exit(2);
    }
    let text = match std::fs::read_to_string(&args[1]) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("cannot read {}: {e}", args[1]);
            std::process::exit(1);
        }
    };
    let out = match args[0].as_str() {
        "docx" => docs_write::docx_from_markdown(&text),
        "html" => Ok(docs_write::html_from_markdown(&text).into_bytes()),
        "xlsx" => {
            let sheets = docs_write::sheets_from_text(&text);
            for s in &sheets {
                println!("sheet \"{}\": {} rows", s.name, s.rows.len());
            }
            docs_write::xlsx_from_sheets(&sheets)
        }
        other => {
            eprintln!("unknown kind {other}");
            std::process::exit(2);
        }
    };
    match out.and_then(|b| std::fs::write(&args[2], &b).map(|_| b.len()).map_err(Into::into)) {
        Ok(n) => println!("wrote {} ({n} bytes)", args[2]),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
