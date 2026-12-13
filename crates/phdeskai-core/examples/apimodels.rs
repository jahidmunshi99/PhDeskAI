//! Lists an API connection's models: PHDESKAI_BASE=<url> PHDESKAI_KEY=<key> cargo run -p phdeskai-core --example apimodels
#[tokio::main]
async fn main() {
    let mut s = phdeskai_core::model::Settings::default();
    s.base_url = std::env::var("PHDESKAI_BASE").expect("PHDESKAI_BASE");
    s.api_key = std::env::var("PHDESKAI_KEY").unwrap_or_default();
    match phdeskai_core::llm::list_models(&phdeskai_core::llm::client(), &s).await {
        Ok(m) => m.iter().for_each(|m| println!("{} ctx={:?} chat={}", m.id, m.context_length, phdeskai_core::llm::is_chat_model(&m.id))),
        Err(e) => println!("error: {e}"),
    }
}
