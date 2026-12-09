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

pub async fn list_models(c: &reqwest::Client, s: &Settings) -> Result<Vec<ModelInfo>> {
    let r = auth(c.get(format!("{}/models", s.base_url)), s)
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
        let ctx = ["context_length", "max_model_len", "context_window", "max_context_length"]
            .iter()
            .find_map(|k| m.get(*k).and_then(Value::as_u64))
            .map(|n| n.min(u32::MAX as u64) as u32);
        let vision = m.get("vision").and_then(Value::as_bool).or_else(|| {
            m.get("input_modalities").and_then(Value::as_array).map(|a| a.iter().any(|x| x.as_str() == Some("image")))
        });
        let efforts = m
            .pointer("/reasoning/efforts")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        let default_effort = m.pointer("/reasoning/default").and_then(Value::as_str).map(str::to_string);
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
}

#[derive(Debug, Default)]
pub struct StreamResult {
    pub content: String,
    pub reasoning: String,
    pub tool_calls: Vec<ToolCall>,
    pub finish_reason: Option<String>,
    pub stats: Stats,
    pub cancelled: bool,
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
    let started = Instant::now();
    let req = auth(c.post(format!("{}/chat/completions", s.base_url)), s).json(&body).send();
    let resp = tokio::select! {
        r = req => r.map_err(|e| connect_error(e, s))?,
        _ = cancel.cancelled() => return Ok(StreamResult { cancelled: true, ..Default::default() }),
    };
    let status = resp.status();
    if !status.is_success() {
        let t = read_capped(resp, 64 * 1024).await.unwrap_or_default();
        return Err(http_error(status, &t));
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
                    Delta::ToolName(_) => {}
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
}
