//! Live mail check against an account saved in a PhDeskAI data folder (Settings › Mail there).
//!
//!   cargo run -p phdeskai-core --example mailcheck -- <data-dir> folders [account]
//!   cargo run -p phdeskai-core --example mailcheck -- <data-dir> list [account]
//!   cargo run -p phdeskai-core --example mailcheck -- <data-dir> search <words> [account]
//!   cargo run -p phdeskai-core --example mailcheck -- <data-dir> read <uid> [account]
//!
//! Read-only (EXAMINE + BODY.PEEK): it never changes the mailbox. Prints what the model would see.

use phdeskai_core::mail::{self, Mail, Query};

#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 2 {
        eprintln!("usage: mailcheck <data-dir> folders|list|search <words>|read <uid> [account]");
        std::process::exit(2);
    }
    let store = Mail::new(std::path::Path::new(&a[0]));
    let arg = a.get(2).cloned().unwrap_or_default();
    let which = |i: usize| a.get(i).map(String::as_str);
    let r = async {
        match a[1].as_str() {
            "folders" => {
                let acct = store.find(which(2))?;
                for f in mail::folders(&acct).await? {
                    println!("{}{}", f.name, if f.drafts { "  (drafts)" } else { "" });
                }
            }
            "list" => {
                let acct = store.find(which(2))?;
                let (f, total, list) = mail::search(&acct, None, &Query::default(), 10).await?;
                print!("{}", mail::summaries_for_model(&acct.name, &f, total, &list));
            }
            "search" => {
                let acct = store.find(which(3))?;
                let (f, total, list) = mail::search(&acct, None, &Query { text: arg, ..Default::default() }, 10).await?;
                print!("{}", mail::summaries_for_model(&acct.name, &f, total, &list));
            }
            "read" => {
                let acct = store.find(which(3))?;
                let l = mail::read(&acct, None, arg.parse().unwrap_or(0)).await?;
                print!("{}", mail::letter_for_model(&acct.name, &l, 0));
            }
            other => return Err(phdeskai_core::Error::msg(format!("unknown command {other}"))),
        }
        Ok::<_, phdeskai_core::Error>(())
    };
    if let Err(e) = r.await {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
