//! Lists an API connection's models: BHAI_BASE=<url> BHAI_KEY=<key> cargo run -p bhai-core --example apimodels
#[tokio::main]
async fn main() {
    let mut s = bhai_core::model::Settings::default();
    s.base_url = std::env::var("BHAI_BASE").expect("BHAI_BASE");
    s.api_key = std::env::var("BHAI_KEY").unwrap_or_default();
    match bhai_core::llm::list_models(&bhai_core::llm::client(), &s).await {
        Ok(m) => m.iter().for_each(|m| println!("{} ctx={:?} chat={}", m.id, m.context_length, bhai_core::llm::is_chat_model(&m.id))),
        Err(e) => println!("error: {e}"),
    }
}
