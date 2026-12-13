//! OpenAI-compatible client (Splash, llama.cpp, LM Studio, Ollama's /v1, vLLM, OpenAI itself…).
//! Streams `/chat/completions` over SSE, collecting thinking, text and tool calls.

use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::model::{Settings, Stats, ToolCall};
use crate::{Error, Result};

#[derive(Debug, Clone, Serialize, Default)]
pub struct ModelInfo {
    pub id: String,
    pub context_length: Option<u32>,
    /// None = the server does not say.
    pub vision: Option<bool>,
    pub efforts: Vec<String>,
    pub default_effort: Option<String>,
}

// Bounds on what a (possibly broken or hostile) server can make us hold in memory.
const MAX_LINE: usize = 16 * 1024 * 1024;
const MAX_TEXT: usize = 8 * 1024 * 1024;
const MAX_ARGS: usize = 2 * 1024 * 1024;
const MAX_CALLS: usize = 32;

/// Read a response body, refusing more than `cap` bytes.
async fn read_capped(r: reqwest::Response, cap: usize) -> Result<String> {
    let mut out: Vec<u8> = vec![];
    let mut s = r.bytes_stream();
    while let Some(c) = s.next().await {
        let c = c.map_err(|e| Error::msg(format!("read failed: {e}")))?;
        if out.len() + c.len() > cap {
            out.extend_from_slice(&c[..cap.saturating_sub(out.len())]);
            break;
        }
        out.extend_from_slice(&c);
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// Client for the MODEL server (built-in engine on 127.0.0.1, or the user's own server). Never through a
/// system proxy: the proxy would see every prompt and the engine's key.
pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(10))
        // No overall timeout: a long answer from a slow local model may stream for many minutes.
        .build()
        .expect("http client")
}

fn auth(rb: reqwest::RequestBuilder, s: &Settings) -> reqwest::RequestBuilder {
    if s.api_key.is_empty() {
        rb
    } else {
        rb.bearer_auth(&s.api_key)
    }
}

fn http_error(status: reqwest::StatusCode, body: &str) -> Error {
    let detail = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.pointer("/error/message").and_then(Value::as_str).map(str::to_string).or_else(|| v.get("error").and_then(Value::as_str).map(str::to_string)))
        .unwrap_or_else(|| body.chars().take(400).collect());
    Error::msg(format!("server answered {status}: {detail}"))
}

fn connect_error(e: reqwest::Error, s: &Settings) -> Error {
    if e.is_connect() {
        Error::msg(format!("cannot reach {} — is that model server running?", s.base_url))
    } else {
        Error::msg(format!("request failed: {e}"))
    }
}

/// Anthropic's own address: its OpenAI-compatible part answers chats with a Bearer key, but its model list is the
/// native API, which wants `x-api-key` + `anthropic-version` (and pages 20 at a time unless asked for more).
pub fn is_anthropic(base_url: &str) -> bool {
    reqwest::Url::parse(base_url).ok().and_then(|u| u.host_str().map(|h| h.eq_ignore_ascii_case("api.anthropic.com"))).unwrap_or(false)
}

/// OpenAI's own address: its reasoning models cannot use tools on /chat/completions, so PhDeskAI talks to it through
/// /responses instead (`to_responses` + `read_responses`).
pub fn is_openai(base_url: &str) -> bool {
    reqwest::Url::parse(base_url).ok().and_then(|u| u.host_str().map(|h| h.eq_ignore_ascii_case("api.openai.com"))).unwrap_or(false)
}

fn host_of(base_url: &str) -> String {
    reqwest::Url::parse(base_url).ok().and_then(|u| u.host_str().map(str::to_ascii_lowercase)).unwrap_or_default()
}

/// Thinking levels of an API provider's model, for the thinking menu (none = the model has no such option).
/// A level the server refuses is swapped for the nearest one it names (`effort_fallback`), so a wrong guess here
/// costs one retry, never an error.
pub fn api_efforts(base_url: &str, id: &str) -> Vec<String> {
    let id = id.to_ascii_lowercase();
    let v = |l: &[&str]| l.iter().map(|x| x.to_string()).collect();
    match host_of(base_url).as_str() {
        "api.openai.com" => {
            let reasoning = id.starts_with("gpt-5") || id.starts_with("gpt-6") || ["o1", "o3", "o4"].iter().any(|p| id.starts_with(p));
            if !reasoning || id.contains("chat-latest") {
                vec![]
            } else if id.starts_with("gpt-6") {
                v(&["low", "medium", "high", "xhigh"])
            } else {
                v(&["low", "medium", "high"])
            }
        }
        "api.anthropic.com" if id.starts_with("claude-") && !id.contains("claude-3") => v(&["low", "medium", "high"]),
        "api.groq.com" if id.contains("gpt-oss") => v(&["low", "medium", "high"]),
        "generativelanguage.googleapis.com" if id.contains("gemini-2.5") || id.contains("gemini-3") => v(&["low", "medium", "high"]),
        "api.x.ai" if id.contains("grok-3-mini") => v(&["low", "high"]),
        // OpenRouter passes the level on to the model's own provider.
        "openrouter.ai" if ["openai/gpt-5", "openai/gpt-6", "openai/o", "anthropic/claude", "google/gemini-2.5", "google/gemini-3", "openai/gpt-oss"].iter().any(|p| id.starts_with(p)) => v(&["low", "medium", "high"]),
        _ => vec![],
    }
}

const EFFORT_ORDER: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/// A server refused the request's thinking level: the same request with the nearest level it accepts ("Supported
/// values are: 'low', 'medium' …"), or without a level when the model takes none.
fn effort_fallback(body: &Value, err: &str) -> Option<Value> {
    let asked = body.get("reasoning_effort")?.as_str()?.to_string();
    let low = err.to_ascii_lowercase();
    if !low.contains("reasoning") {
        return None;
    }
    let mut out = body.clone();
    if let Some(at) = low.find("supported values are") {
        let names: Vec<String> = err[at..].split('\'').skip(1).step_by(2).map(str::to_string).filter(|x| EFFORT_ORDER.contains(&x.as_str())).collect();
        let rank = |x: &str| EFFORT_ORDER.iter().position(|o| *o == x).unwrap_or(0);
        let pick = names.iter().filter(|n| rank(n) <= rank(&asked)).max_by_key(|n| rank(n)).or_else(|| names.iter().min_by_key(|n| rank(n)))?;
        if *pick == asked {
            return None;
        }
        out["reasoning_effort"] = json!(pick);
    } else if low.contains("not supported") || low.contains("unsupported") || low.contains("unrecognized") || low.contains("unknown") {
        out.as_object_mut()?.remove("reasoning_effort");
    } else {
        return None;
    }
    Some(out)
}

/// Tool results carry text only; their pictures move into one user message placed after each run of
/// tool results (a user message between results of one call batch would break the order servers require).
fn tool_pictures_to_user(body: &mut Value) {
    let Some(msgs) = body.get_mut("messages").and_then(Value::as_array_mut) else { return };
    let mut out = Vec::with_capacity(msgs.len());
    let mut pics: Vec<Value> = vec![];
    for mut m in std::mem::take(msgs) {
        let is_tool = m.get("role").and_then(Value::as_str) == Some("tool");
        if !is_tool && !pics.is_empty() {
            let mut parts = vec![json!({"type": "text", "text": "Pictures returned by the tool calls above:"})];
            parts.append(&mut pics);
            out.push(json!({"role": "user", "content": parts}));
        }
        if is_tool {
            if let Some(Value::Array(parts)) = m.get("content").cloned() {
                let mut text = vec![];
                for p in parts {
                    match p.get("type").and_then(Value::as_str) {
                        Some("image_url") => pics.push(p),
                        _ => text.push(p.get("text").and_then(Value::as_str).unwrap_or_default().to_string()),
                    }
                }
                let t = text.join("\n");
                m["content"] = json!(if t.trim().is_empty() { "(picture: see the next message)".to_string() } else { t });
            }
        }
        out.push(m);
    }
    if !pics.is_empty() {
        let mut parts = vec![json!({"type": "text", "text": "Pictures returned by the tool calls above:"})];
        parts.append(&mut pics);
        out.push(json!({"role": "user", "content": parts}));
    }
    *msgs = out;
}

/// A /chat/completions body as an OpenAI /responses body (stateless: `store: false`).
fn to_responses(b: &Value) -> Value {
    fn part(p: &Value) -> Value {
        match p.get("type").and_then(Value::as_str) {
            Some("image_url") => json!({"type": "input_image", "image_url": p.pointer("/image_url/url").cloned().unwrap_or(Value::Null)}),
            _ => json!({"type": "input_text", "text": p.get("text").and_then(Value::as_str).unwrap_or_default()}),
        }
    }
    fn text_of(c: &Value) -> String {
        match c {
            Value::String(t) => t.clone(),
            Value::Array(a) => a.iter().filter_map(|p| p.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("\n"),
            _ => String::new(),
        }
    }
    let mut input = vec![];
    for m in b.get("messages").and_then(Value::as_array).into_iter().flatten() {
        let role = m.get("role").and_then(Value::as_str).unwrap_or("user");
        let content = m.get("content").cloned().unwrap_or(Value::Null);
        match role {
            "tool" => {
                let output = match &content {
                    Value::Array(a) => json!(a.iter().map(part).collect::<Vec<_>>()),
                    v => json!(text_of(v)),
                };
                input.push(json!({"type": "function_call_output", "call_id": m.get("tool_call_id").cloned().unwrap_or(json!("")), "output": output}));
            }
            "assistant" => {
                // Its reasoning first, as the model produced it.
                for r in m.get("reasoning_items").and_then(Value::as_array).into_iter().flatten() {
                    input.push(r.clone());
                }
                let t = text_of(&content);
                if !t.is_empty() {
                    input.push(json!({"role": "assistant", "content": t}));
                }
                for tc in m.get("tool_calls").and_then(Value::as_array).into_iter().flatten() {
                    input.push(json!({
                        "type": "function_call",
                        "call_id": tc.get("id").cloned().unwrap_or(json!("")),
                        "name": tc.pointer("/function/name").cloned().unwrap_or(json!("")),
                        "arguments": tc.pointer("/function/arguments").cloned().unwrap_or(json!("{}")),
                    }));
                }
            }
            r => {
                let c = match &content {
                    Value::Array(a) => json!(a.iter().map(part).collect::<Vec<_>>()),
                    v => json!(text_of(v)),
                };
                input.push(json!({"role": r, "content": c}));
            }
        }
    }
    let mut out = json!({"model": b.get("model").cloned().unwrap_or(Value::Null), "input": input, "stream": true, "store": false, "include": ["reasoning.encrypted_content"]});
    if let Some(tools) = b.get("tools").and_then(Value::as_array) {
        out["tools"] = json!(tools
            .iter()
            .map(|t| {
                let f = t.get("function").cloned().unwrap_or(Value::Null);
                json!({"type": "function", "name": f.get("name"), "description": f.get("description"), "parameters": f.get("parameters")})
            })
            .collect::<Vec<_>>());
        if let Some(tc) = b.get("tool_choice") {
            out["tool_choice"] = tc.clone();
        }
    }
    if let Some(n) = b.get("max_tokens") {
        out["max_output_tokens"] = n.clone();
    }
    if let Some(t) = b.get("temperature") {
        out["temperature"] = t.clone();
    }
    if let Some(e) = b.get("reasoning_effort") {
        out["reasoning"] = json!({"effort": e});
    }
    out
}

/// Reads an OpenAI /responses event stream into the same result /chat/completions gives.
async fn read_responses(resp: reqwest::Response, started: Instant, cancel: &CancellationToken, on_delta: &mut impl FnMut(Delta)) -> Result<StreamResult> {
    let mut res = StreamResult::default();
    let mut calls: Vec<(String, ToolCall)> = vec![]; // (item id, call)
    let mut stream = resp.bytes_stream();
    let mut buf: Vec<u8> = vec![];
    let mut first_token: Option<Instant> = None;
    let mut length = false;
    let mut done = false;
    'read: loop {
        let chunk = tokio::select! {
            c = stream.next() => c,
            _ = cancel.cancelled() => { res.cancelled = true; break 'read; }
        };
        let Some(chunk) = chunk else { break };
        let chunk = chunk.map_err(|e| Error::msg(format!("stream broke: {e}")))?;
        buf.extend_from_slice(&chunk);
        if buf.len() > MAX_LINE {
            return Err(Error::msg("the model server sent an oversized line; stopped"));
        }
        while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line);
            let Some(data) = line.trim().strip_prefix("data:") else { continue };
            let Ok(v) = serde_json::from_str::<Value>(data.trim()) else { continue };
            let str_of = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
            let mut out = vec![];
            match v.get("type").and_then(Value::as_str).unwrap_or_default() {
                "response.output_text.delta" | "response.refusal.delta" => out.push(Delta::Content(str_of("delta"))),
                "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => out.push(Delta::Reasoning(str_of("delta"))),
                "response.output_item.added" | "response.output_item.done" => {
                    let item = v.get("item").cloned().unwrap_or(Value::Null);
                    if item.get("type").and_then(Value::as_str) == Some("reasoning") && v.get("type").and_then(Value::as_str) == Some("response.output_item.done") {
                        if res.reasoning_items.len() < MAX_CALLS && item.to_string().len() < MAX_ARGS {
                            res.reasoning_items.push(item.clone());
                        }
                    }
                    if item.get("type").and_then(Value::as_str) == Some("function_call") {
                        let iid = item.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                        let pos = match calls.iter().position(|(i, _)| *i == iid) {
                            Some(p) => p,
                            None => {
                                if calls.len() >= MAX_CALLS {
                                    return Err(Error::msg("the model asked for too many tool calls at once; stopped"));
                                }
                                let name = item.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
                                let id = item.get("call_id").and_then(Value::as_str).unwrap_or_default().to_string();
                                out.push(Delta::ToolName(name.clone()));
                                calls.push((iid, ToolCall { id, name, arguments: String::new() }));
                                calls.len() - 1
                            }
                        };
                        // The finished item carries the whole arguments.
                        if let Some(a) = item.get("arguments").and_then(Value::as_str).filter(|a| !a.is_empty()) {
                            if a.len() > MAX_ARGS {
                                return Err(Error::msg("a tool call's arguments are too large (over 2 MB); stopped"));
                            }
                            calls[pos].1.arguments = a.to_string();
                        }
                    }
                }
                "response.function_call_arguments.delta" => {
                    let iid = str_of("item_id");
                    if let Some((_, c)) = calls.iter_mut().find(|(i, _)| *i == iid) {
                        let d = str_of("delta");
                        if c.arguments.len() + d.len() > MAX_ARGS {
                            return Err(Error::msg("a tool call's arguments are too large (over 2 MB); stopped"));
                        }
                        c.arguments.push_str(&d);
                    }
                }
                t @ ("response.completed" | "response.incomplete") => {
                    if let Some(u) = v.pointer("/response/usage") {
                        res.stats.prompt_tokens = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                        res.stats.cached_tokens = u.pointer("/input_tokens_details/cached_tokens").and_then(Value::as_u64).unwrap_or(0);
                        res.stats.output_tokens = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                    }
                    if t == "response.incomplete" {
                        // Cut short (length, content filter …): its tool calls may be unfinished and never run.
                        length = true;
                        if v.pointer("/response/incomplete_details/reason").and_then(Value::as_str) != Some("max_output_tokens") {
                            res.tool_calls.clear();
                            calls.clear();
                        }
                    }
                    done = true;
                    break 'read;
                }
                "response.failed" | "error" => {
                    let m = v.pointer("/response/error/message").or_else(|| v.get("message")).or_else(|| v.pointer("/error/message")).and_then(Value::as_str).unwrap_or("the request failed").to_string();
                    return Err(Error::msg(format!("model server error: {m}")));
                }
                _ => {}
            }
            for dl in out {
                if first_token.is_none() {
                    first_token = Some(Instant::now());
                }
                match &dl {
                    Delta::Reasoning(r) | Delta::Content(r) => {
                        if res.reasoning.len() + res.content.len() + r.len() > MAX_TEXT {
                            return Err(Error::msg("the answer grew past 8 MB; stopped"));
                        }
                        if matches!(dl, Delta::Reasoning(_)) {
                            res.reasoning.push_str(r)
                        } else {
                            res.content.push_str(r)
                        }
                    }
                    _ => {}
                }
                on_delta(dl);
            }
        }
    }
    // The stream ended without saying the answer was complete: nothing it began is run.
    if !done && !res.cancelled {
        return Err(Error::msg("the model server's answer stopped before it was complete"));
    }
    res.tool_calls = calls.into_iter().map(|(_, c)| c).filter(|c| !c.name.is_empty()).collect();
    for c in res.tool_calls.iter_mut().filter(|c| c.id.is_empty()) {
        c.id = format!("call_{}", &crate::new_id()[..12]);
    }
    res.finish_reason = Some(if length { "length" } else if res.tool_calls.is_empty() { "stop" } else { "tool_calls" }.into());
    res.stats.ms = started.elapsed().as_millis() as u64;
    if let Some(ft) = first_token.filter(|_| res.stats.output_tokens > 0) {
        let secs = ft.elapsed().as_secs_f64();
        if secs > 0.0 {
            res.stats.tokens_per_second = res.stats.output_tokens as f64 / secs;
        }
    }
    Ok(res)
}

pub async fn list_models(c: &reqwest::Client, s: &Settings) -> Result<Vec<ModelInfo>> {
    let req = if is_anthropic(&s.base_url) {
        c.get(format!("{}/models?limit=1000", s.base_url)).header("x-api-key", &s.api_key).header("anthropic-version", "2023-06-01")
    } else {
        auth(c.get(format!("{}/models", s.base_url)), s)
    };
    let r = req
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| connect_error(e, s))?;
    let status = r.status();
    let body = read_capped(r, 4 * 1024 * 1024).await?;
    if !status.is_success() {
        return Err(http_error(status, &body));
    }
    let v: Value = serde_json::from_str(&body)?;
    let mut out = vec![];
    for m in v.get("data").and_then(Value::as_array).cloned().unwrap_or_default() {
        let Some(id) = m.get("id").and_then(Value::as_str) else { continue };
        let ctx = ["context_length", "max_model_len", "context_window", "max_context_length", "max_input_tokens"]
            .iter()
            .find_map(|k| m.get(*k).and_then(Value::as_u64))
            .map(|n| n.min(u32::MAX as u64) as u32);
        let vision = m.get("vision").and_then(Value::as_bool).or_else(|| {
            m.get("input_modalities").and_then(Value::as_array).map(|a| a.iter().any(|x| x.as_str() == Some("image")))
        });
        let efforts: Vec<String> = m
            .pointer("/reasoning/efforts")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        let listed = !efforts.is_empty();
        let efforts = if listed { efforts } else { api_efforts(&s.base_url, id) };
        let default_effort = m.pointer("/reasoning/default").and_then(Value::as_str).map(str::to_string).or_else(|| (!listed && efforts.iter().any(|e| e == "medium")).then(|| "medium".into()));
        out.push(ModelInfo { id: id.to_string(), context_length: ctx, vision, efforts, default_effort });
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub enum Delta {
    Reasoning(String),
    Content(String),
    /// A tool call has started streaming (name known).
    ToolName(String),
    /// The server said "too many requests"; waiting this many seconds before asking again.
    Waiting(u64),
}

/// False for models an OpenAI-compatible server lists that cannot answer a chat: speech to text, text to speech,
/// embeddings, safety classifiers, image makers (e.g. Groq's whisper-large-v3, llama-guard; OpenAI's tts-1).
pub fn is_chat_model(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    const NOT_CHAT: [&str; 18] = ["whisper", "tts", "transcribe", "embed", "guard", "moderation", "rerank", "dall-e", "gpt-image", "orpheus", "playai", "distil-whisper", "imagen", "veo-", "aqa", "native-audio", "grok-2-image", "sora"];
    !NOT_CHAT.iter().any(|w| id.contains(w))
}

/// The limit a server named when it refused a request as too large ("413 … Request too large … Limit 8000,
/// Requested 9471"), when the request asked for more than that limit.
pub fn too_large_limit(err: &str) -> Option<u32> {
    let low = err.to_ascii_lowercase();
    if !(low.contains("413") || low.contains("too large")) {
        return None;
    }
    let num_after = |key: &str| -> Option<u64> {
        let at = low.find(key)? + key.len();
        let digits: String = low[at..].trim_start().chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    };
    let (limit, asked) = (num_after("limit")?, num_after("requested")?);
    (asked > limit && limit > 0).then(|| limit.min(u32::MAX as u64) as u32)
}

/// How many times one request is retried after a 429 before the error is shown.
const RATE_RETRIES: u32 = 5;
/// A wait longer than this (e.g. a daily limit) is not waited out: the user sees the error.
const RATE_MAX_WAIT: f64 = 120.0;

/// Seconds since 1970 of an IMF-fixdate ("Wed, 21 Oct 2026 07:28:00 GMT"), the date form HTTP servers send.
fn http_date_secs(v: &str) -> Option<f64> {
    let p: Vec<&str> = v.split_whitespace().collect();
    let [_, day, mon, year, time, "GMT"] = p.as_slice() else { return None };
    let d: i64 = day.parse().ok()?;
    let m = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"].iter().position(|x| x == mon)? as i64 + 1;
    let y: i64 = year.parse().ok()?;
    let t: Vec<i64> = time.split(':').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    let [hh, mm, ss] = t.as_slice() else { return None };
    if !(1..=31).contains(&d) || *hh > 23 || *mm > 59 || *ss > 60 {
        return None;
    }
    // Days from civil date (Howard Hinnant's algorithm).
    let (y2, m2) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * m2 + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some((days * 86_400 + hh * 3600 + mm * 60 + ss) as f64)
}

/// Seconds to wait from a 429: the Retry-After header, else "try again in 8.985s" / "1m2.5s" / "450ms" in the message.
pub fn rate_wait(retry_after: Option<&str>, body: &str) -> Option<f64> {
    if let Some(v) = retry_after.map(str::trim) {
        if let Ok(n) = v.parse::<f64>() {
            return Some(n.max(0.0));
        }
        // The other allowed form: an HTTP date ("Wed, 21 Oct 2026 07:28:00 GMT").
        if let (Some(at), Ok(now)) = (http_date_secs(v), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)) {
            return Some((at - now.as_secs_f64()).max(0.0));
        }
    }
    let low = body.to_ascii_lowercase();
    let at = low.find("try again in ")? + "try again in ".len();
    let rest = &low[at..];
    let mut total = 0.0;
    let mut num = String::new();
    let mut any = false;
    let mut chars = rest.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() || c == '.' {
            num.push(c);
            continue;
        }
        let n: f64 = num.parse().ok()?;
        num.clear();
        let unit = match c {
            'h' => 3600.0,
            'm' if chars.peek() == Some(&'s') => {
                chars.next();
                0.001
            }
            'm' => 60.0,
            's' => 1.0,
            _ => return None,
        };
        total += n * unit;
        any = true;
        match chars.peek() {
            Some(c) if c.is_ascii_digit() => {}
            _ => break,
        }
    }
    any.then_some(total)
}

#[derive(Debug, Default)]
pub struct StreamResult {
    pub content: String,
    pub reasoning: String,
    pub tool_calls: Vec<ToolCall>,
    pub finish_reason: Option<String>,
    pub stats: Stats,
    pub cancelled: bool,
    /// OpenAI /responses reasoning items (with encrypted content) to send back next step.
    pub reasoning_items: Vec<Value>,
}

/// Splits `<think>…</think>` out of the content stream for servers that don't do it themselves.
#[derive(Default)]
struct ThinkSplitter {
    started: bool,
    inside: bool,
    pending: String,
}

impl ThinkSplitter {
    fn push(&mut self, text: &str, out: &mut Vec<Delta>) {
        self.pending.push_str(text);
        loop {
            if !self.started {
                let t = self.pending.trim_start();
                if t.is_empty() {
                    return;
                }
                if t.starts_with("<think>") {
                    let cut = self.pending.find("<think>").unwrap() + 7;
                    self.pending.drain(..cut);
                    self.inside = true;
                    self.started = true;
                    continue;
                }
                if "<think>".starts_with(t) {
                    return; // could still become <think>
                }
                self.started = true;
            }
            if self.inside {
                if let Some(i) = self.pending.find("</think>") {
                    let r: String = self.pending.drain(..i).collect();
                    self.pending.drain(..8);
                    if !r.is_empty() {
                        out.push(Delta::Reasoning(r));
                    }
                    self.inside = false;
                    // drop leading newlines after </think>
                    let trimmed = self.pending.trim_start_matches(['\n', '\r']).to_string();
                    self.pending = trimmed;
                    continue;
                }
                // keep a possible partial "</think>" tail
                let keep = partial_suffix(&self.pending, "</think>");
                let emit: String = self.pending.drain(..self.pending.len() - keep).collect();
                if !emit.is_empty() {
                    out.push(Delta::Reasoning(emit));
                }
                return;
            }
            if !self.pending.is_empty() {
                out.push(Delta::Content(std::mem::take(&mut self.pending)));
            }
            return;
        }
    }
}

fn partial_suffix(s: &str, tag: &str) -> usize {
    for k in (1..tag.len()).rev() {
        if s.len() >= k && s.is_char_boundary(s.len() - k) && tag.starts_with(&s[s.len() - k..]) {
            return k;
        }
    }
    0
}

/// Stream one completion. `on_delta` is called for every piece as it arrives.
pub async fn stream_chat(
    c: &reqwest::Client,
    s: &Settings,
    mut body: Value,
    cancel: &CancellationToken,
    mut on_delta: impl FnMut(Delta),
) -> Result<StreamResult> {
    body["stream"] = json!(true);
    body["stream_options"] = json!({"include_usage": true});
    let mut tries = 0;
    let openai = is_openai(&s.base_url);
    // OpenAI's reasoning items mean nothing to another server (a chat may have moved to one): not sent there.
    if !openai {
        for m in body.get_mut("messages").and_then(Value::as_array_mut).into_iter().flatten() {
            if let Some(o) = m.as_object_mut() {
                o.remove("reasoning_items");
            }
        }
    }
    // OpenAI-style servers take only text in a tool result (Anthropic's: "Input should be a valid string").
    // Pictures from tool results go in one user message after that run of results.
    if !openai {
        tool_pictures_to_user(&mut body);
    }
    let mut effort_fixed = false;
    let (resp, started) = loop {
        let started = Instant::now();
        let req = if openai {
            auth(c.post(format!("{}/responses", s.base_url)), s).json(&to_responses(&body)).send()
        } else {
            auth(c.post(format!("{}/chat/completions", s.base_url)), s).json(&body).send()
        };
        let resp = tokio::select! {
            r = req => r.map_err(|e| connect_error(e, s))?,
            _ = cancel.cancelled() => return Ok(StreamResult { cancelled: true, ..Default::default() }),
        };
        let status = resp.status();
        if status.is_success() {
            break (resp, started);
        }
        let retry_after = resp.headers().get(reqwest::header::RETRY_AFTER).and_then(|v| v.to_str().ok()).map(str::to_string);
        let t = read_capped(resp, 64 * 1024).await.unwrap_or_default();
        // A thinking level this model does not take: once more with the nearest one it names (or none).
        if status == reqwest::StatusCode::BAD_REQUEST && !effort_fixed {
            if let Some(b) = effort_fallback(&body, &t) {
                effort_fixed = true;
                body = b;
                continue;
            }
        }
        // A paid API's per-minute limit: wait what the server asks (plus a little) and ask again.
        let wait = (status == reqwest::StatusCode::TOO_MANY_REQUESTS && tries < RATE_RETRIES)
            .then(|| rate_wait(retry_after.as_deref(), &t).unwrap_or(5.0 * 2f64.powi(tries as i32)))
            .filter(|w| *w <= RATE_MAX_WAIT);
        let Some(wait) = wait else { return Err(http_error(status, &t)) };
        tries += 1;
        let wait = wait + 0.5;
        on_delta(Delta::Waiting(wait.ceil() as u64));
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs_f64(wait)) => {}
            _ = cancel.cancelled() => return Ok(StreamResult { cancelled: true, ..Default::default() }),
        }
    };
    if openai {
        return read_responses(resp, started, cancel, &mut on_delta).await;
    }
    let mut res = StreamResult::default();
    let mut calls: Vec<ToolCall> = vec![];
    let mut splitter = ThinkSplitter::default();
    let mut stream = resp.bytes_stream();
    let mut buf: Vec<u8> = vec![];
    let mut first_token: Option<Instant> = None;
    'read: loop {
        let chunk = tokio::select! {
            c = stream.next() => c,
            _ = cancel.cancelled() => { res.cancelled = true; break 'read; }
        };
        let Some(chunk) = chunk else { break };
        let chunk = chunk.map_err(|e| Error::msg(format!("stream broke: {e}")))?;
        buf.extend_from_slice(&chunk);
        if buf.len() > MAX_LINE {
            return Err(Error::msg("the model server sent an oversized line; stopped"));
        }
        while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim();
            let Some(data) = line.strip_prefix("data:") else { continue };
            let data = data.trim();
            if data == "[DONE]" {
                break 'read;
            }
            let Ok(v) = serde_json::from_str::<Value>(data) else { continue };
            if let Some(err) = v.get("error") {
                let m = err.get("message").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| err.to_string());
                return Err(Error::msg(format!("model server error: {m}")));
            }
            if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
                res.stats.prompt_tokens = u.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(res.stats.prompt_tokens);
                res.stats.output_tokens = u.get("completion_tokens").and_then(Value::as_u64).unwrap_or(res.stats.output_tokens);
            }
            if let Some(t) = v.get("timings") {
                if let Some(p) = t.get("prompt_n").and_then(Value::as_u64) {
                    let cached = t.get("cache_n").and_then(Value::as_u64).unwrap_or(0);
                    res.stats.prompt_tokens = p + cached;
                    res.stats.cached_tokens = cached;
                }
                if let Some(p) = t.get("prompt_ms").and_then(Value::as_f64) {
                    res.stats.prompt_ms = p;
                }
                if let Some(p) = t.get("predicted_n").and_then(Value::as_u64) {
                    res.stats.output_tokens = p;
                }
                if let Some(p) = t.get("predicted_per_second").and_then(Value::as_f64) {
                    res.stats.tokens_per_second = p;
                }
            }
            let Some(choice) = v.get("choices").and_then(|c| c.get(0)) else { continue };
            if let Some(fr) = choice.get("finish_reason").and_then(Value::as_str) {
                res.finish_reason = Some(fr.to_string());
            }
            let Some(d) = choice.get("delta") else { continue };
            let mut out = vec![];
            for k in ["reasoning_content", "reasoning"] {
                if let Some(r) = d.get(k).and_then(Value::as_str) {
                    if !r.is_empty() {
                        out.push(Delta::Reasoning(r.to_string()));
                    }
                }
            }
            if let Some(t) = d.get("content").and_then(Value::as_str) {
                if !t.is_empty() {
                    splitter.push(t, &mut out);
                }
            }
            if let Some(tcs) = d.get("tool_calls").and_then(Value::as_array) {
                for tc in tcs {
                    let idx = tc.get("index").and_then(Value::as_u64).unwrap_or(calls.len().saturating_sub(1) as u64) as usize;
                    if idx >= MAX_CALLS {
                        return Err(Error::msg("the model asked for too many tool calls at once; stopped"));
                    }
                    while calls.len() <= idx {
                        calls.push(ToolCall::default());
                    }
                    let call = &mut calls[idx];
                    if let Some(id) = tc.get("id").and_then(Value::as_str) {
                        if !id.is_empty() {
                            call.id = id.to_string();
                        }
                    }
                    if let Some(f) = tc.get("function") {
                        if let Some(nm) = f.get("name").and_then(Value::as_str) {
                            if !nm.is_empty() && call.name.is_empty() {
                                call.name = nm.to_string();
                                out.push(Delta::ToolName(nm.to_string()));
                            }
                        }
                        if let Some(a) = f.get("arguments") {
                            match a {
                                Value::String(s) => {
                                    if call.arguments.len() + s.len() > MAX_ARGS {
                                        return Err(Error::msg("a tool call's arguments are too large (over 2 MB); stopped"));
                                    }
                                    call.arguments.push_str(s)
                                }
                                Value::Null => {}
                                other => {
                                    let s = other.to_string();
                                    if call.arguments.len() + s.len() > MAX_ARGS {
                                        return Err(Error::msg("a tool call's arguments are too large (over 2 MB); stopped"));
                                    }
                                    call.arguments.push_str(&s)
                                }
                            }
                        }
                    }
                }
            }
            for dl in out {
                if first_token.is_none() {
                    first_token = Some(Instant::now());
                }
                match &dl {
                    Delta::Reasoning(r) => {
                        if res.reasoning.len() + res.content.len() + r.len() > MAX_TEXT {
                            return Err(Error::msg("the answer grew past 8 MB; stopped"));
                        }
                        res.reasoning.push_str(r)
                    }
                    Delta::Content(t) => {
                        if res.reasoning.len() + res.content.len() + t.len() > MAX_TEXT {
                            return Err(Error::msg("the answer grew past 8 MB; stopped"));
                        }
                        res.content.push_str(t)
                    }
                    Delta::ToolName(_) | Delta::Waiting(_) => {}
                }
                on_delta(dl);
            }
        }
    }
    // Flush a dangling partial tag.
    if !splitter.pending.is_empty() {
        let p = std::mem::take(&mut splitter.pending);
        if splitter.inside {
            res.reasoning.push_str(&p);
            on_delta(Delta::Reasoning(p));
        } else {
            res.content.push_str(&p);
            on_delta(Delta::Content(p));
        }
    }
    for c in calls.iter_mut() {
        if c.id.is_empty() {
            c.id = format!("call_{}", &crate::new_id()[..12]);
        }
    }
    res.tool_calls = calls.into_iter().filter(|c| !c.name.is_empty()).collect();
    if res.tool_calls.is_empty() && res.content.contains("<tool_call>") {
        let (rest, calls) = parse_text_tool_calls(&res.content);
        if !calls.is_empty() {
            res.content = rest;
            res.tool_calls = calls;
        }
    }
    res.stats.ms = started.elapsed().as_millis() as u64;
    if res.stats.tokens_per_second == 0.0 && res.stats.output_tokens > 0 {
        if let Some(ft) = first_token {
            let secs = ft.elapsed().as_secs_f64();
            if secs > 0.0 {
                res.stats.tokens_per_second = res.stats.output_tokens as f64 / secs;
            }
        }
    }
    Ok(res)
}

/// Models that write `<tool_call>{"name":…,"arguments":{…}}</tool_call>` as plain text (Hermes/Qwen
/// style) when the server does not parse it into `tool_calls`.
pub fn parse_text_tool_calls(text: &str) -> (String, Vec<ToolCall>) {
    let mut rest = String::new();
    let mut calls = vec![];
    let mut s = text;
    while let Some(i) = s.find("<tool_call>") {
        rest.push_str(&s[..i]);
        let after = &s[i + 11..];
        let Some(j) = after.find("</tool_call>") else {
            s = &s[i..];
            break;
        };
        let inner = after[..j].trim();
        if let Ok(v) = serde_json::from_str::<Value>(inner) {
            if let Some(name) = v.get("name").and_then(Value::as_str) {
                let args = match v.get("arguments") {
                    Some(Value::String(a)) => a.clone(),
                    Some(other) => other.to_string(),
                    None => "{}".into(),
                };
                if calls.len() >= MAX_CALLS {
                    break;
                }
                calls.push(ToolCall { id: format!("call_{}", &crate::new_id()[..12]), name: name.into(), arguments: args });
            }
        }
        s = &after[j + 12..];
    }
    rest.push_str(s);
    (rest.trim().to_string(), calls)
}

/// Client for the public web (Hugging Face downloads): follows the system's proxy settings.
pub fn web_client() -> reqwest::Client {
    reqwest::Client::builder().connect_timeout(Duration::from_secs(20)).build().expect("http client")
}

/// One short non-streamed answer (used for compaction).
pub async fn complete(c: &reqwest::Client, s: &Settings, body: Value, cancel: &CancellationToken) -> Result<String> {
    let r = stream_chat(c, s, body, cancel, |_| {}).await?;
    if r.cancelled {
        return Err(Error::msg("stopped"));
    }
    Ok(r.content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn think_tags_split_across_chunks() {
        let mut sp = ThinkSplitter::default();
        let mut out = vec![];
        for piece in ["<th", "ink>plan", " it</th", "ink>\n\nHello", " world"] {
            sp.push(piece, &mut out);
        }
        let r: String = out.iter().filter_map(|d| if let Delta::Reasoning(r) = d { Some(r.as_str()) } else { None }).collect();
        let c: String = out.iter().filter_map(|d| if let Delta::Content(r) = d { Some(r.as_str()) } else { None }).collect();
        assert_eq!(r, "plan it");
        assert_eq!(c, "Hello world");
    }

    #[test]
    fn text_tool_calls() {
        let (rest, calls) = parse_text_tool_calls("I'll look.\n<tool_call>\n{\"name\":\"read_file\",\"arguments\":{\"path\":\"a\"}}\n</tool_call>");
        assert_eq!(rest, "I'll look.");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "read_file");
        assert!(calls[0].arguments.contains("\"path\""));
    }

    #[test]
    fn too_large_names_its_limit() {
        let groq = "server answered 413 Payload Too Large: Request too large for model `openai/gpt-oss-120b` in organization `org_x` service tier `on_demand` on tokens per minute (TPM): Limit 8000, Requested 9471, please reduce your message size";
        assert_eq!(too_large_limit(groq), Some(8000));
        // A 429 with room left (wait, don't shrink) and unrelated errors: none.
        assert_eq!(too_large_limit("server answered 429 Too Many Requests: Limit 8000, Used 3795, Requested 5403"), None);
        assert_eq!(too_large_limit("server answered 400 Bad Request: whisper"), None);
    }

    #[test]
    fn a_refused_thinking_level_falls_back() {
        let b = json!({"model": "m", "reasoning_effort": "max"});
        let e = "Unsupported value: 'reasoning_effort' does not support 'max' with this model. Supported values are: 'low', 'medium', 'high', and 'xhigh'.";
        assert_eq!(effort_fallback(&b, e).unwrap()["reasoning_effort"], "xhigh");
        let b = json!({"model": "m", "reasoning_effort": "none"});
        assert_eq!(effort_fallback(&b, e).unwrap()["reasoning_effort"], "low");
        let gone = effort_fallback(&json!({"reasoning_effort": "high"}), "reasoning_effort is not supported with this model").unwrap();
        assert!(gone.get("reasoning_effort").is_none());
        assert!(effort_fallback(&json!({"reasoning_effort": "high"}), "context too long").is_none());
        assert!(effort_fallback(&json!({"model": "m"}), e).is_none());
        assert_eq!(api_efforts("https://api.openai.com/v1", "gpt-6.2-sol").len(), 4);
        assert!(api_efforts("https://api.openai.com/v1", "gpt-4o").is_empty());
        assert!(api_efforts("http://127.0.0.1:1234/v1", "gpt-5").is_empty());
    }

    #[test]
    fn chat_body_becomes_a_responses_body() {
        let b = json!({"model": "gpt-6.2-sol", "max_tokens": 100, "reasoning_effort": "low", "tool_choice": "auto",
            "tools": [{"type": "function", "function": {"name": "read_file", "description": "d", "parameters": {"type": "object"}}}],
            "messages": [
                {"role": "system", "content": "sys"},
                {"role": "user", "content": [{"type": "text", "text": "look"}, {"type": "image_url", "image_url": {"url": "data:image/png;base64,AA"}}]},
                {"role": "assistant", "content": "", "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "read_file", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "c1", "content": "x"}
            ]});
        let r = to_responses(&b);
        assert_eq!(r["reasoning"]["effort"], "low");
        assert_eq!(r["max_output_tokens"], 100);
        assert_eq!(r["store"], false);
        assert_eq!(r["tools"][0]["name"], "read_file");
        let inp = r["input"].as_array().unwrap();
        assert_eq!(inp[1]["content"][1]["type"], "input_image");
        assert_eq!(inp[2]["type"], "function_call");
        assert_eq!(inp[3]["type"], "function_call_output");
        assert_eq!(inp[3]["call_id"], "c1");
        assert_eq!(inp.len(), 4, "an empty assistant text is not sent");
    }

    #[test]
    fn only_anthropics_own_address_gets_its_headers() {
        assert!(is_anthropic("https://api.anthropic.com/v1"));
        assert!(is_anthropic("https://API.anthropic.com/v1/"));
        assert!(!is_anthropic("https://api.anthropic.com.evil.test/v1"));
        assert!(!is_anthropic("https://api.groq.com/openai/v1"));
    }

    #[test]
    fn speech_and_guard_models_are_not_chat_models() {
        for id in ["whisper-large-v3", "whisper-large-v3-turbo", "meta-llama/llama-guard-4-12b", "playai-tts", "text-embedding-3-small", "tts-1", "gpt-4o-transcribe", "omni-moderation-latest"] {
            assert!(!is_chat_model(id), "{id}");
        }
        for id in ["openai/gpt-oss-120b", "llama-3.3-70b-versatile", "claude-opus-5-5", "gpt-5", "qwen/qwen3-32b"] {
            assert!(is_chat_model(id), "{id}");
        }
    }

    #[test]
    fn rate_wait_reads_header_and_message() {
        assert_eq!(rate_wait(Some("7"), ""), Some(7.0));
        let groq = "Rate limit reached for model `x` on tokens per minute (TPM): Limit 8000, Used 3795, Requested 5403. Please try again in 8.985s. Need more tokens?";
        assert!((rate_wait(None, groq).unwrap() - 8.985).abs() < 1e-9);
        assert!((rate_wait(None, "Please try again in 1m2.5s.").unwrap() - 62.5).abs() < 1e-9);
        assert!((rate_wait(None, "try again in 450ms").unwrap() - 0.45).abs() < 1e-9);
        assert!((rate_wait(None, "Try again in 2h3m.").unwrap() - 7380.0).abs() < 1e-9);
        assert_eq!(rate_wait(None, "no hint here"), None);
        assert_eq!(rate_wait(None, "try again in a moment"), None);
        assert_eq!(http_date_secs("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0.0));
        assert_eq!(http_date_secs("Fri, 11 Dec 2026 08:00:00 GMT"), Some(1_796_976_000.0));
        assert_eq!(http_date_secs("Tue, 29 Feb 2028 12:30:15 GMT"), Some(1_835_440_215.0));
        assert_eq!(rate_wait(Some("Thu, 01 Jan 1970 00:00:00 GMT"), "try again in 9s"), Some(0.0));
        assert_eq!(http_date_secs("soon"), None);
    }

    /// One fake server: the first request gets a 429 with a short wait, the next a normal stream.
    async fn rate_server(always_429: bool) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = l.accept().await else { return };
                let n = h.fetch_add(1, Ordering::SeqCst);
                let mut buf = vec![0u8; 65536];
                let _ = sock.read(&mut buf).await;
                let reply = if always_429 || n == 0 {
                    let b = r#"{"error":{"message":"Rate limit reached. Please try again in 0.05s."}}"#;
                    format!("HTTP/1.1 429 Too Many Requests\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{b}", b.len())
                } else {
                    let b = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n";
                    format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{b}", b.len())
                };
                let _ = sock.write_all(reply.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });
        (format!("http://127.0.0.1:{port}/v1"), hits)
    }

    #[tokio::test]
    async fn a_429_waits_and_retries() {
        let (url, hits) = rate_server(false).await;
        let s = Settings { base_url: url, ..Default::default() };
        let mut waits = vec![];
        let r = stream_chat(&reqwest::Client::new(), &s, json!({"model":"m","messages":[]}), &CancellationToken::new(), |d| {
            if let Delta::Waiting(n) = d {
                waits.push(n)
            }
        })
        .await
        .unwrap();
        assert_eq!(r.content, "hi");
        assert_eq!(waits, vec![1]);
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_429_gives_up_after_the_retries() {
        let (url, hits) = rate_server(true).await;
        let s = Settings { base_url: url, ..Default::default() };
        let e = stream_chat(&reqwest::Client::new(), &s, json!({"model":"m","messages":[]}), &CancellationToken::new(), |_| {}).await.unwrap_err();
        assert!(e.to_string().contains("429"), "{e}");
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), RATE_RETRIES as usize + 1);
    }

    #[test]
    fn tool_pictures_move_to_a_user_message_after_the_results() {
        let mut b = json!({"messages": [
            {"role": "user", "content": "look"},
            {"role": "assistant", "content": "", "tool_calls": [{"id": "a"}, {"id": "b"}]},
            {"role": "tool", "tool_call_id": "a", "content": [{"type": "text", "text": "shot"}, {"type": "image_url", "image_url": {"url": "data:image/png;base64,AA"}}]},
            {"role": "tool", "tool_call_id": "b", "content": "plain"},
            {"role": "assistant", "content": "done"}
        ]});
        tool_pictures_to_user(&mut b);
        let m = b["messages"].as_array().unwrap();
        assert_eq!(m.len(), 6);
        assert_eq!(m[2]["content"], json!("shot"));
        assert_eq!(m[3]["content"], json!("plain"));
        assert_eq!(m[4]["role"], "user");
        assert_eq!(m[4]["content"][1]["image_url"]["url"], "data:image/png;base64,AA");
        assert_eq!(m[5]["role"], "assistant");
        // A picture in the last results (the usual case: the model looks next) still goes out.
        let mut b = json!({"messages": [{"role": "tool", "tool_call_id": "a", "content": [{"type": "image_url", "image_url": {"url": "u"}}]}]});
        tool_pictures_to_user(&mut b);
        assert_eq!(b["messages"][1]["role"], "user");
        assert_eq!(b["messages"][0]["content"], json!("(picture: see the next message)"));
    }
}
