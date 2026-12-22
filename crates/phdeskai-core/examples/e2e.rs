//! Live check of the agent loop against a running model server (default Splash on :8000).
//!   cargo run -p phdeskai-core --example e2e -- <scratch-dir> "<prompt>" [allow|deny]
//! Approvals are answered automatically (allow, or deny when the 3rd arg is "deny").

use std::sync::{Arc, Mutex};

use phdeskai_core::agent::{self, Approvals, Decision, Event, Host, RunCtx};
use phdeskai_core::model::*;
use tokio_util::sync::CancellationToken;

struct Print {
    approvals: Mutex<Option<Approvals>>,
    deny: bool,
}
impl Host for Print {
    fn emit(&self, e: Event) {
        match &e {
            Event::Reasoning { .. } | Event::Content { .. } => {}
            Event::Approval { approval_id, kind, summary, diff, command, .. } => {
                println!("APPROVAL {kind}: {summary}\n{}", diff.clone().or(command.clone()).unwrap_or_default());
                let a = self.approvals.lock().unwrap().clone().unwrap();
                let id = approval_id.clone();
                let deny = self.deny;
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    a.answer(&id, if deny { Decision::Deny("not now".into()) } else { Decision::Allow });
                });
            }
            Event::Message { message } => {
                let m = message;
                match m.role {
                    Role::Assistant => {
                        println!(
                            "ASSISTANT: {}{}{}",
                            m.content.chars().take(600).collect::<String>(),
                            if m.tool_calls.is_empty() { String::new() } else { format!("\n  calls: {:?}", m.tool_calls.iter().map(|c| format!("{}({})", c.name, c.arguments)).collect::<Vec<_>>()) },
                            m.note.as_ref().map(|n| format!("\n  note: {n}")).unwrap_or_default()
                        );
                        if let Some(st) = &m.stats {
                            println!("  STATS prompt={} cached={} prompt_ms={:.0} out={}", st.prompt_tokens, st.cached_tokens, st.prompt_ms, st.output_tokens);
                        }
                    }
                    Role::Tool => {
                        let t = m.tool.as_ref().unwrap();
                        println!("TOOL [{:?}] {}: {}", t.status, t.summary, m.content.chars().take(300).collect::<String>());
                    }
                    Role::User => {}
                }
            }
            other => println!("{other:?}"),
        }
    }
    fn save(&self, _c: &Chat) -> phdeskai_core::Result<()> {
        Ok(())
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dir = &args[1];
    let prompt = &args[2];
    let deny = args.get(3).map(|s| s == "deny").unwrap_or(false);
    let project = Project { id: phdeskai_core::new_id(), name: "demo".into(), path: std::fs::canonicalize(dir).unwrap().display().to_string(), added: 0 };
    let mut user = Message::new(Role::User);
    user.content = prompt.clone();
    let chat = Chat { id: phdeskai_core::new_id(), project_id: Some(project.id.clone()), title: "t".into(), mode: Mode::Work, effort: Some("low".into()), created: 0, updated: 0, messages: vec![user], summary: None, overview: None, image_mode: false, image_size: String::new(), side_of: None, agent: None, api: None, suggest: None, pinned: false, archived: false, connectors_off: vec![] };
    let approvals = Approvals::default();
    let host = Arc::new(Print { approvals: Mutex::new(Some(approvals.clone())), deny });
    let mk_rc = |approvals: Approvals| RunCtx { cancel: CancellationToken::new(), approvals, perms: Default::default(), browser: None, sites: Default::default(), chrome: None, chrome_default: false, chrome_sites: Default::default(), last_browser: Default::default(), image: None, image_online: None, tasks: None, devservers: None, memory: None, tainted: Default::default(), servers: None, mail: None, mcp: None, web: std::env::var("PHDESKAI_WEB").is_ok(), agent_compact: true, suggest: false, scratch: None, render_tmp: std::env::var("PHDESKAI_RENDER_TMP").ok().map(Into::into), web_always: None, outside: None, made: std::env::var("PHDESKAI_MADE").ok().map(|d| (d.into(), std::env::var("PHDESKAI_PDF").ok().map(Into::into))), ocr: std::env::var("PHDESKAI_OCR").ok().map(|b| phdeskai_core::ocr::Ocr { helper: b.into(), tmp: std::env::temp_dir().join("phdeskai-e2e-ocr"), tesseract: None }), mac: None, vision_later: None };
    let rc = mk_rc(approvals.clone());
    let mut s = Settings::default();
    s.max_steps = 12;
    // PHDESKAI_BASE=http://127.0.0.1:PORT/v1 (+ PHDESKAI_KEY): talk to a llama-server started by hand.
    if let Ok(v) = std::env::var("PHDESKAI_BASE") {
        s.base_url = v;
        s.api_key = std::env::var("PHDESKAI_KEY").unwrap_or_default();
    }
    if let Ok(v) = std::env::var("PHDESKAI_MODEL") {
        s.model = v;
    }
    // PHDESKAI_CTX=4096 PHDESKAI_SEED_TURNS=6: a small context plus earlier filler turns, to exercise auto-compact.
    if let Ok(v) = std::env::var("PHDESKAI_CTX") {
        s.context_override = v.parse().unwrap_or(0);
    }
    let mut chat = chat;
    if let Ok(n) = std::env::var("PHDESKAI_SEED_TURNS") {
        let last = chat.messages.pop().expect("prompt");
        for i in 0..n.parse::<usize>().unwrap_or(0) {
            let mut u = phdeskai_core::model::Message::new(phdeskai_core::model::Role::User);
            u.content = format!("Earlier question {i}: explain the project layout again. {}", "Some background detail. ".repeat(40));
            let mut a = phdeskai_core::model::Message::new(phdeskai_core::model::Role::Assistant);
            a.content = format!("Earlier answer {i}: the project has math.js and test.js. {}", "More explanation here. ".repeat(40));
            chat.messages.push(u);
            chat.messages.push(a);
        }
        chat.messages.push(last);
    }
    // PHDESKAI_AGENT=codex|claude|gemini: the chat's model is that AI (its own session), not an API.
    if let Ok(id) = std::env::var("PHDESKAI_AGENT") {
        let usage = Arc::new(phdeskai_core::usage::Ledger::open(std::env::temp_dir().join("phdeskai-e2e-usage.json"), Vec::new));
        chat.agent = Some(phdeskai_core::model::ChatAgent { id, effort: Some("low".into()), ..Default::default() });
        let mut chat = phdeskai_core::chat_agent::run(host.clone(), chat, Some(project.clone()), rc, usage.clone()).await;
        println!("--- session {:?}", chat.agent.as_ref().and_then(|a| a.session.clone()));
        if let Ok(p) = std::env::var("PHDESKAI_SECOND") {
            println!("=== turn 2");
            let mut u = Message::new(Role::User);
            u.content = p;
            chat.messages.push(u);
            chat = phdeskai_core::chat_agent::run(host, chat, Some(project), mk_rc(approvals), usage).await;
            println!("--- session {:?}", chat.agent.as_ref().and_then(|a| a.session.clone()));
        }
        return;
    }
    let mut chat = agent::run(host.clone(), phdeskai_core::llm::client(), s.clone(), chat, Some(project.clone()), rc).await;
    // PHDESKAI_SECOND="<prompt>": a second turn in the same chat (checks the prompt cache across turns).
    if let Ok(p) = std::env::var("PHDESKAI_SECOND") {
        println!("=== turn 2");
        let mut u = Message::new(Role::User);
        u.content = p;
        chat.messages.push(u);
        chat = agent::run(host, phdeskai_core::llm::client(), s, chat, Some(project), mk_rc(approvals)).await;
    }
    println!("--- {} messages", chat.messages.len());
}
