//! Read-only live check of the Mac app control helper (never clicks, types, presses keys or takes pictures):
//!   cargo run -p phdeskai-core --example control -- <phdeskai-control> status
//!   cargo run -p phdeskai-core --example control -- <phdeskai-control> apps
//!   cargo run -p phdeskai-core --example control -- <phdeskai-control> look <app name or id> [--menus]
//! `look` prints exactly what the model would get, plus the class of the app.
use phdeskai_core::control;
use std::path::PathBuf;
use std::time::Duration;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 2 {
        eprintln!("usage: control <phdeskai-control> status|apps|look <app> [--menus]");
        std::process::exit(2);
    }
    let helper = PathBuf::from(&a[0]);
    let run = |args: &[&str]| control::run_helper(&helper, args, None, Duration::from_secs(20)).unwrap_or_else(|e| {
        eprintln!("error: {e}");
        std::process::exit(1)
    });
    match a[1].as_str() {
        "status" => println!("{}", run(&["status"])),
        "apps" => {
            let apps = control::parse_apps(&run(&["apps"])).expect("apps");
            print!("{}", control::apps_for_model(&apps));
        }
        "look" => {
            let wanted = a.get(2).map(String::as_str).unwrap_or("");
            let apps = control::parse_apps(&run(&["apps"])).expect("apps");
            let Some(app) = control::resolve_app(&apps, wanted) else {
                eprintln!("no open app called {wanted}");
                std::process::exit(1)
            };
            let class = control::classify(&app.bundle_id, &app.name);
            println!("class: {class:?}");
            let mut s = control::Session::default();
            s.allow_app(&app.bundle_id);
            let plan = s.plan("mac_look", &serde_json::json!({"app": wanted, "menus": a.iter().any(|x| x == "--menus")}), app).unwrap_or_else(|e| {
                eprintln!("refused: {e}");
                std::process::exit(1)
            });
            let args: Vec<&str> = plan.args.iter().map(String::as_str).collect();
            let snap = control::parse_tree(&run(&args), &plan.bundle_id, plan.menus, control::MAX_ELEMENTS).expect("tree");
            print!("{}", control::tree_for_model(&snap.app, &snap.window_title, &snap.elements));
        }
        x => {
            eprintln!("unknown or not read-only: {x}");
            std::process::exit(2);
        }
    }
}
