//! OAuth 2.1 sign-in for remote MCP servers (MCP authorization spec 2025-06-18).
//!
//! Flow: protected-resource metadata (RFC 9728) → authorization-server metadata (RFC 8414 / OpenID) → dynamic client
//! registration (RFC 7591) → Authorization Code + PKCE S256 with a loopback redirect on 127.0.0.1 → token exchange
//! with the RFC 8707 `resource` parameter. `refresh` renews the access token.
//!
//! Rules: every URL taken from metadata must be https (plain http only for localhost / 127.0.0.1 / [::1]); no system
//! proxy; 20 s per request; response bodies capped; tokens never appear in error messages.

use crate::{Error, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Tokens {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    /// Unix seconds; None = unknown.
    #[serde(default)]
    pub expires_at: Option<u64>,
    pub token_endpoint: String,
    pub client_id: String,
    #[serde(default)]
    pub client_secret: Option<String>,
    /// The MCP server URL the token is for (RFC 8707 `resource`).
    pub resource: String,
    #[serde(default)]
    pub scope: Option<String>,
    /// The connector's own address. `resource` can be shorter (the server's name for itself). "" = saved by an
    /// earlier version, which only kept `resource`.
    #[serde(default)]
    pub server: String,
}

impl Tokens {
    /// Whether this sign-in was made for the connector at `url`.
    pub fn is_for(&self, url: &str) -> bool {
        if self.server.is_empty() { self.resource == url } else { self.server == url }
    }

    /// True when the token expires within 60 seconds (unknown expiry = not expired).
    pub fn expired_soon(&self, now_secs: u64) -> bool {
        match self.expires_at {
            Some(t) => now_secs.saturating_add(60) >= t,
            None => false,
        }
    }
}

const REQ_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_BODY: usize = 1024 * 1024;
const MAX_CALLBACK_REQ: usize = 8 * 1024;
const CALLBACK_READ_TIME: Duration = Duration::from_secs(10);

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// https anywhere; plain http only to this computer. No user:password@ in the URL.
fn allowed_url(u: &Url) -> bool {
    if !u.username().is_empty() || u.password().is_some() {
        return false;
    }
    match u.scheme() {
        "https" => u.host().is_some(),
        "http" => match u.host_str() {
            Some(h) if h.eq_ignore_ascii_case("localhost") => true,
            Some(h) => h
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback()),
            None => false,
        },
        _ => false,
    }
}

fn parse_allowed(s: &str, what: &str) -> Result<Url> {
    parse_for(s, what, true)
}

/// Whether a URL names this computer or the local network ("localhost", 127.0.0.1, 10.x, 192.168.x, fe80::…).
fn private_host(u: &Url) -> bool {
    let Some(h) = u.host_str() else { return true };
    let h = h.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    match h.parse::<std::net::IpAddr>() {
        Ok(ip) => !crate::web::public_ip(ip),
        Err(_) => h == "localhost" || h.ends_with(".localhost"),
    }
}

/// `local`: the connector itself is on this computer or the local network, so its sign-in may be too. For a
/// connector on the internet, every sign-in address (from its own metadata, which it controls) must be public.
fn allowed_for(u: &Url, local: bool) -> bool {
    allowed_url(u) && (local || !private_host(u))
}

fn parse_for(s: &str, what: &str, local: bool) -> Result<Url> {
    let u = Url::parse(s.trim()).map_err(|_| Error::msg(format!("The {what} address is not a valid web address.")))?;
    if !allowed_url(&u) {
        return Err(Error::msg(format!("The {what} address must use https; refused for safety.")));
    }
    if !local && private_host(&u) {
        return Err(Error::msg(format!("The {what} address points to this computer or the local network, but the connector is on the internet; refused for safety.")));
    }
    Ok(u)
}

/// Name lookups for a connector on the internet: only public addresses (a name that leads to this computer or
/// the local network is refused, also after a redirect).
struct PublicOnly;

impl reqwest::dns::Resolve for PublicOnly {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            if addrs.is_empty() || addrs.iter().any(|a| !crate::web::public_ip(a.ip())) {
                return Err(format!("{host} points to a local or private address").into());
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

fn client_for(local: bool) -> Result<reqwest::Client> {
    let mut b = reqwest::Client::builder()
        .no_proxy()
        .timeout(REQ_TIMEOUT)
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::custom(move |a| {
            if a.previous().len() >= 5 || !allowed_for(a.url(), local) {
                a.stop()
            } else {
                a.follow()
            }
        }));
    if !local {
        b = b.dns_resolver(std::sync::Arc::new(PublicOnly));
    }
    b.build()
        .map_err(|_| Error::msg("Could not set up the network connection for sign-in."))
}

fn net_err(_e: reqwest::Error) -> Error {
    // The reqwest error text can carry the full URL (with ?code=…); keep it out.
    Error::msg("Could not reach the sign-in server.")
}

async fn read_limited(mut resp: reqwest::Response) -> Result<Vec<u8>> {
    if resp.content_length().is_some_and(|n| n as usize > MAX_BODY) {
        return Err(Error::msg("The sign-in server sent too much data."));
    }
    let mut out = Vec::new();
    while let Some(c) = resp.chunk().await.map_err(net_err)? {
        if out.len() + c.len() > MAX_BODY {
            return Err(Error::msg("The sign-in server sent too much data."));
        }
        out.extend_from_slice(&c);
    }
    Ok(out)
}

/// GET a JSON document; None for any failure (missing, not JSON, wrong status).
async fn get_json(c: &reqwest::Client, url: &str, local: bool) -> Option<serde_json::Value> {
    let u = Url::parse(url).ok()?;
    if !allowed_for(&u, local) {
        return None;
    }
    let resp = c.get(u).header("Accept", "application/json").header("MCP-Protocol-Version", "2025-06-18").send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body = read_limited(resp).await.ok()?;
    let v: serde_json::Value = serde_json::from_slice(&body).ok()?;
    v.is_object().then_some(v)
}

/// Value of one auth-param (e.g. `resource_metadata`) in a WWW-Authenticate header.
fn auth_param(header: &str, name: &str) -> Option<String> {
    let lower = header.to_ascii_lowercase();
    let name = name.to_ascii_lowercase();
    let bytes = header.as_bytes();
    let mut from = 0;
    while let Some(pos) = lower[from..].find(&name) {
        let start = from + pos;
        from = start + name.len();
        // Must start a parameter: beginning, after a space or a comma.
        if start > 0 && !matches!(bytes[start - 1], b' ' | b',' | b'\t') {
            continue;
        }
        let mut i = start + name.len();
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'"' {
            let mut out = String::new();
            let mut chars = header[i + 1..].chars();
            loop {
                match chars.next() {
                    None => return None,
                    Some('"') => return Some(out),
                    Some('\\') => out.push(chars.next()?),
                    Some(ch) => out.push(ch),
                }
            }
        }
        let rest = &header[i..];
        let end = rest.find([',', ' ', '\t']).unwrap_or(rest.len());
        let v = &rest[..end];
        return (!v.is_empty()).then(|| v.to_string());
    }
    None
}

/// `<origin>/.well-known/<suffix><path>` (RFC 8414 / RFC 9728 path insertion). A bare "/" path adds nothing.
fn well_known(base: &Url, suffix: &str) -> String {
    let path = base.path().trim_end_matches('/');
    format!("{}/.well-known/{}{}", base.origin().ascii_serialization(), suffix, path)
}

/// scheme + host + port + path, no query or fragment; a bare "/" path is dropped.
fn canonical_resource(u: &Url) -> String {
    let path = u.path();
    let path = if path == "/" { "" } else { path };
    format!("{}{}", u.origin().ascii_serialization(), path)
}

/// The address itself asks for reading only (Supabase's way).
fn read_only(u: &Url) -> bool {
    u.query_pairs().any(|(k, v)| k == "read_only" && v == "true")
}

/// Without the scopes that change something or show stored secrets, whatever the server suggests.
fn reading_scopes(scope: &str) -> String {
    scope.split_whitespace().filter(|s| !s.ends_with(":write") && !s.starts_with("secrets:")).collect::<Vec<_>>().join(" ")
}

fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn random_b64(n: usize) -> Result<String> {
    use ring::rand::SecureRandom;
    let mut buf = vec![0u8; n];
    ring::rand::SystemRandom::new()
        .fill(&mut buf)
        .map_err(|_| Error::msg("Could not make a random sign-in code."))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

fn str_field(v: &serde_json::Value, k: &str) -> Option<String> {
    v.get(k).and_then(|x| x.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Only short, plain error codes from a server go into a message shown to the user.
fn safe_code(s: &str) -> String {
    let s: String = s.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')).take(60).collect();
    if s.is_empty() { "unknown error".into() } else { s }
}

struct AuthServer {
    authorization_endpoint: Url,
    token_endpoint: Url,
    registration_endpoint: Option<Url>,
}

fn as_from_metadata(v: &serde_json::Value, local: bool) -> Result<AuthServer> {
    let auth = str_field(v, "authorization_endpoint")
        .ok_or_else(|| Error::msg("The sign-in server did not say where to sign in."))?;
    let token =
        str_field(v, "token_endpoint").ok_or_else(|| Error::msg("The sign-in server did not give a token address."))?;
    if let Some(m) = v.get("code_challenge_methods_supported").and_then(|m| m.as_array()) {
        if !m.iter().any(|x| x.as_str() == Some("S256")) {
            return Err(Error::msg("The sign-in server does not support secure sign-in (PKCE S256)."));
        }
    }
    let registration = match str_field(v, "registration_endpoint") {
        Some(r) => Some(parse_for(&r, "registration", local)?),
        None => None,
    };
    Ok(AuthServer {
        authorization_endpoint: parse_for(&auth, "sign-in page", local)?,
        token_endpoint: parse_for(&token, "token", local)?,
        registration_endpoint: registration,
    })
}

/// Authorization server metadata: RFC 8414 (path inserted), then OpenID (path inserted, then path appended).
async fn discover_as(c: &reqwest::Client, issuer: &Url, local: bool) -> Option<serde_json::Value> {
    let mut urls = vec![well_known(issuer, "oauth-authorization-server"), well_known(issuer, "openid-configuration")];
    let path = issuer.path().trim_end_matches('/');
    if !path.is_empty() {
        urls.push(format!("{}{}/.well-known/openid-configuration", issuer.origin().ascii_serialization(), path));
    }
    for u in urls {
        if let Some(v) = get_json(c, &u, local).await {
            return Some(v);
        }
    }
    None
}

/// Wait for the browser to come back to the loopback address with `?code=…&state=…`.
async fn wait_for_code(
    listener: TcpListener,
    state: &str,
    wait: Duration,
    cancel: &CancellationToken,
) -> Result<String> {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<String>>(4);
    let expected: Arc<str> = Arc::from(state);
    let mut conns = tokio::task::JoinSet::new();
    let deadline = tokio::time::sleep(wait);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return Err(Error::msg("Sign-in was cancelled.")),
            _ = &mut deadline => return Err(Error::msg("Sign-in timed out: the browser did not come back to PhDeskAI.")),
            Some(r) = rx.recv() => return r,
            acc = listener.accept() => {
                let Ok((sock, _)) = acc else { continue };
                if conns.len() >= 32 {
                    continue; // drop the socket: too many open connections
                }
                let tx = tx.clone();
                let expected = expected.clone();
                conns.spawn(async move {
                    if let Some(r) = handle_callback(sock, &expected).await {
                        let _ = tx.send(r).await;
                    }
                });
            }
            Some(_) = conns.join_next(), if !conns.is_empty() => {}
        }
    }
}

fn page(title: &str, text: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\">\
         <title>PhDeskAI</title><style>body{{font:16px -apple-system,system-ui,sans-serif;margin:3em auto;max-width:32em;\
         padding:0 1em;color:#222}}@media(prefers-color-scheme:dark){{body{{background:#1f1e1d;color:#eee}}}}</style>\
         </head><body><h2>{title}</h2><p>{text}</p></body></html>"
    )
}

async fn respond(sock: &mut TcpStream, status: &str, body: &str) {
    let msg = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         Referrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        let _ = sock.write_all(msg.as_bytes()).await;
        let _ = sock.shutdown().await;
    })
    .await;
}

/// One connection to the loopback address. Some(result) only for a `/callback` with the right `state`.
async fn handle_callback(mut sock: TcpStream, expected_state: &str) -> Option<Result<String>> {
    let mut buf = Vec::with_capacity(1024);
    let read = tokio::time::timeout(CALLBACK_READ_TIME, async {
        let mut chunk = [0u8; 1024];
        loop {
            let n = sock.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.windows(2).any(|w| w == b"\r\n") {
                return Some(()); // the request line is all we need
            }
            if buf.len() > MAX_CALLBACK_REQ {
                return None;
            }
        }
    })
    .await;
    if !matches!(read, Ok(Some(()))) {
        return None;
    }
    let line_end = buf.windows(2).position(|w| w == b"\r\n")?;
    if line_end > MAX_CALLBACK_REQ {
        return None;
    }
    let line = String::from_utf8_lossy(&buf[..line_end]).into_owned();
    let mut parts = line.split(' ');
    let (method, target) = (parts.next()?, parts.next()?);
    if method != "GET" || !target.starts_with('/') {
        respond(&mut sock, "405 Method Not Allowed", &page("Not here", "This address is only for PhDeskAI's sign-in.")).await;
        return None;
    }
    let url = Url::parse(&format!("http://127.0.0.1{target}")).ok()?;
    if url.path() != "/callback" {
        respond(&mut sock, "404 Not Found", &page("Not found", "")).await;
        return None;
    }
    let get = |k: &str| url.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned());
    if get("state").as_deref() != Some(expected_state) {
        respond(
            &mut sock,
            "400 Bad Request",
            &page("Sign-in not accepted", "This sign-in did not come from PhDeskAI. Start the sign-in again from PhDeskAI."),
        )
        .await;
        return None;
    }
    if let Some(err) = get("error") {
        respond(&mut sock, "200 OK", &page("Sign-in failed", "You can close this tab and go back to PhDeskAI.")).await;
        let code = safe_code(&err);
        let msg = if code == "access_denied" {
            "Sign-in was declined in the browser.".to_string()
        } else {
            format!("The sign-in page reported an error: {code}.")
        };
        return Some(Err(Error::msg(msg)));
    }
    match get("code").filter(|c| !c.is_empty()) {
        Some(code) => {
            respond(&mut sock, "200 OK", &page("Signed in", "Signed in — you can close this tab and go back to PhDeskAI."))
                .await;
            Some(Ok(code))
        }
        None => {
            respond(&mut sock, "400 Bad Request", &page("Sign-in failed", "The sign-in page sent no code.")).await;
            Some(Err(Error::msg("The sign-in page sent no code back.")))
        }
    }
}

/// POST a token request; parse the answer into (access, refresh, expires_at, scope).
async fn token_request(
    c: &reqwest::Client,
    endpoint: &Url,
    form: &[(&str, &str)],
) -> Result<(String, Option<String>, Option<u64>, Option<String>)> {
    let resp = c
        .post(endpoint.clone())
        .header("Accept", "application/json")
        .form(form)
        .send()
        .await
        .map_err(net_err)?;
    let status = resp.status();
    let body = read_limited(resp).await?;
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
    if !status.is_success() {
        let msg = match str_field(&v, "error") {
            Some(e) if e == "invalid_grant" => "The sign-in has expired or was revoked. Sign in again.".to_string(),
            Some(e) => format!("The sign-in server refused the request: {}.", safe_code(&e)),
            None => format!("The sign-in server refused the request (HTTP {}).", status.as_u16()),
        };
        return Err(Error::msg(msg));
    }
    let access =
        str_field(&v, "access_token").ok_or_else(|| Error::msg("The sign-in server sent no access token."))?;
    if let Some(tt) = str_field(&v, "token_type") {
        if !tt.eq_ignore_ascii_case("bearer") {
            return Err(Error::msg("The sign-in server sent an unsupported kind of token."));
        }
    }
    let expires_at = v
        .get("expires_in")
        .and_then(|x| x.as_u64().or_else(|| x.as_str().and_then(|s| s.trim().parse().ok())))
        .map(|n| now_secs().saturating_add(n));
    Ok((access, str_field(&v, "refresh_token"), expires_at, str_field(&v, "scope")))
}

/// Full sign-in. `open` is called once with the authorization URL (the app opens it in the user's browser).
/// Waits up to `wait` for the browser to come back to the loopback address. `www_authenticate`: the value of the
/// WWW-Authenticate header from the server's 401, if the caller has it (may carry resource_metadata="...").
/// `app`: the user's own sign-in app, used instead of registering PhDeskAI at the server.
pub async fn sign_in(
    mcp_url: &str,
    www_authenticate: Option<&str>,
    app: Option<&crate::mcp::OauthApp>,
    open: &(dyn Fn(&str) + Send + Sync),
    wait: Duration,
    cancel: &CancellationToken,
) -> Result<Tokens> {
    let mcp = parse_allowed(mcp_url, "server")?;
    let local = private_host(&mcp);
    let c = client_for(local)?;
    let mut resource = canonical_resource(&mcp);

    // 1. Protected resource metadata.
    let mut prm_urls = Vec::new();
    if let Some(rm) = www_authenticate.and_then(|h| auth_param(h, "resource_metadata")) {
        prm_urls.push(rm);
    }
    // The address's own query belongs to it (RFC 9728): Supabase suggests less access for "?read_only=true".
    let query = mcp.query().map(|q| format!("?{q}")).unwrap_or_default();
    prm_urls.push(format!("{}{query}", well_known(&mcp, "oauth-protected-resource")));
    let bare = format!("{}/.well-known/oauth-protected-resource", mcp.origin().ascii_serialization());
    if !prm_urls.contains(&bare) {
        prm_urls.push(bare);
    }
    let mut prm = None;
    for u in &prm_urls {
        if cancel.is_cancelled() {
            return Err(Error::msg("Sign-in was cancelled."));
        }
        if let Some(v) = get_json(&c, u, local).await {
            prm = Some(v);
            break;
        }
    }
    let header_scope = www_authenticate.and_then(|h| auth_param(h, "scope"));
    let mut scope = header_scope.filter(|s| !s.trim().is_empty());
    let mut issuer: Option<Url> = None;
    if let Some(p) = &prm {
        if let Some(first) = p.get("authorization_servers").and_then(|a| a.as_array()).and_then(|a| a.first()) {
            if let Some(s) = first.as_str() {
                issuer = Some(parse_for(s, "sign-in server", local)?);
            }
        }
        if scope.is_none() {
            if let Some(list) = p.get("scopes_supported").and_then(|a| a.as_array()) {
                let joined: Vec<&str> = list.iter().filter_map(|x| x.as_str()).filter(|s| !s.is_empty()).collect();
                if !joined.is_empty() {
                    scope = Some(joined.join(" "));
                }
            }
        }
        // Use the server's own name for itself when it is this same server (same origin, a prefix of the URL).
        if let Some(r) = str_field(p, "resource") {
            if let Ok(ru) = Url::parse(&r) {
                let rc = canonical_resource(&ru);
                if ru.origin() == mcp.origin() && resource.starts_with(rc.trim_end_matches('/')) {
                    resource = rc;
                }
            }
        }
    }

    // 2. Authorization server metadata.
    let fallback = issuer.is_none();
    let issuer = issuer.unwrap_or_else(|| {
        Url::parse(&format!("{}/", mcp.origin().ascii_serialization())).unwrap_or_else(|_| mcp.clone())
    });
    let asm = match discover_as(&c, &issuer, local).await {
        Some(v) => as_from_metadata(&v, local)?,
        None if fallback => {
            // Older MCP servers: default endpoints on the server's own origin.
            let o = mcp.origin().ascii_serialization();
            AuthServer {
                authorization_endpoint: parse_allowed(&format!("{o}/authorize"), "sign-in page")?,
                token_endpoint: parse_allowed(&format!("{o}/token"), "token")?,
                registration_endpoint: Some(parse_allowed(&format!("{o}/register"), "registration")?),
            }
        }
        None => return Err(Error::msg("Could not find the sign-in server's settings.")),
    };

    if read_only(&mcp) {
        scope = scope.map(|s| reading_scopes(&s)).filter(|s| !s.is_empty());
    }

    // 4. Loopback listener (needed before registration: the redirect address names its port).
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|_| Error::msg("Could not open a local address for the browser to come back to."))?;
    let port = listener.local_addr().map_err(|_| Error::msg("Could not open a local address for sign-in."))?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");

    // 3. The user's own sign-in app, or dynamic client registration.
    let (client_id, client_secret) = if let Some(a) = app {
        if !a.scope.is_empty() {
            scope = Some(a.scope.clone());
        }
        (a.client_id.clone(), Some(a.client_secret.clone()).filter(|s| !s.is_empty()))
    } else {
        let Some(reg) = &asm.registration_endpoint else {
            return Err(Error::msg("This service does not register apps by itself: add a client ID from your own account there (Connectors, the connector, Sign-in app)."));
        };
        let body = serde_json::json!({
            "client_name": "PhDeskAI",
            "redirect_uris": [redirect_uri],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
        });
        let resp = c
            .post(reg.clone())
            .header("Accept", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(net_err)?;
        let status = resp.status();
        let rbody = read_limited(resp).await?;
        let rv: serde_json::Value = serde_json::from_slice(&rbody).unwrap_or(serde_json::Value::Null);
        if !status.is_success() {
            let why = str_field(&rv, "error").map(|e| format!(": {}", safe_code(&e))).unwrap_or_default();
            return Err(Error::msg(format!("The sign-in server would not register PhDeskAI{why}.")));
        }
        let id =
            str_field(&rv, "client_id").ok_or_else(|| Error::msg("The sign-in server did not give PhDeskAI a client id."))?;
        (id, str_field(&rv, "client_secret"))
    };

    // 5. PKCE + state.
    let verifier = random_b64(32)?;
    let challenge = pkce_challenge(&verifier);
    let state = random_b64(16)?;

    // 6. Authorization URL.
    let mut auth = asm.authorization_endpoint.clone();
    {
        let mut q = auth.query_pairs_mut();
        q.append_pair("response_type", "code")
            .append_pair("client_id", &client_id)
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &state)
            .append_pair("resource", &resource);
        if let Some(s) = &scope {
            q.append_pair("scope", s);
        }
        // Google gives a refresh token only when asked this way (else: a new sign-in every hour).
        if asm.authorization_endpoint.host_str() == Some("accounts.google.com") {
            q.append_pair("access_type", "offline").append_pair("prompt", "consent");
        }
    }
    if cancel.is_cancelled() {
        return Err(Error::msg("Sign-in was cancelled."));
    }
    open(auth.as_str());
    let code = wait_for_code(listener, &state, wait, cancel).await?;

    // 7. Token exchange.
    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "authorization_code"),
        ("code", &code),
        ("redirect_uri", &redirect_uri),
        ("client_id", &client_id),
        ("code_verifier", &verifier),
        ("resource", &resource),
    ];
    if let Some(s) = &client_secret {
        form.push(("client_secret", s));
    }
    let (access_token, refresh_token, expires_at, got_scope) = tokio::select! {
        _ = cancel.cancelled() => return Err(Error::msg("Sign-in was cancelled.")),
        r = token_request(&c, &asm.token_endpoint, &form) => r?,
    };
    Ok(Tokens {
        access_token,
        refresh_token,
        expires_at,
        token_endpoint: asm.token_endpoint.to_string(),
        client_id,
        client_secret,
        resource,
        scope: got_scope.or(scope),
        server: mcp_url.to_string(),
    })
}

/// Refresh with the refresh token (keeps the old refresh token when the server returns none).
pub async fn refresh(t: &Tokens) -> Result<Tokens> {
    let Some(rt) = t.refresh_token.as_deref().filter(|s| !s.is_empty()) else {
        return Err(Error::msg("The sign-in has expired. Sign in again."));
    };
    // Local only when the connector itself is local (a sign-in saved before this check could pair an internet
    // connector with a loopback token address: refused).
    let local = Url::parse(&t.resource).is_ok_and(|r| private_host(&r));
    let endpoint = parse_for(&t.token_endpoint, "token", local)?;
    let c = client_for(local)?;
    let mut form: Vec<(&str, &str)> =
        vec![("grant_type", "refresh_token"), ("refresh_token", rt), ("client_id", &t.client_id), ("resource", &t.resource)];
    if let Some(s) = &t.client_secret {
        form.push(("client_secret", s));
    }
    let (access_token, refresh_token, expires_at, scope) = token_request(&c, &endpoint, &form).await?;
    Ok(Tokens {
        access_token,
        refresh_token: refresh_token.or_else(|| t.refresh_token.clone()),
        expires_at,
        token_endpoint: t.token_endpoint.clone(),
        client_id: t.client_id.clone(),
        client_secret: t.client_secret.clone(),
        resource: t.resource.clone(),
        scope: scope.or_else(|| t.scope.clone()),
        server: t.server.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn internet_connector_sign_in_stays_on_the_internet() {
        let u = |s: &str| Url::parse(s).unwrap();
        for private in ["http://127.0.0.1:8080/x", "https://10.0.0.5/meta", "https://192.168.1.1/", "https://[::1]/", "https://localhost/", "https://169.254.169.254/latest"] {
            assert!(private_host(&u(private)), "{private}");
            assert!(!allowed_for(&u(private), false), "remote connector may not reach {private}");
        }
        assert!(allowed_for(&u("http://127.0.0.1:8080/x"), true), "a local connector signs in locally");
        assert!(allowed_for(&u("https://auth.example.com/.well-known/x"), false));
        assert!(parse_for("https://10.1.2.3/token", "token", false).is_err());
        assert!(parse_for("https://auth.example.com/token", "token", false).is_ok());
    }

    #[test]
    fn pkce_rfc7636_example() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let v = random_b64(32).unwrap();
        assert_eq!(v.len(), 43);
        assert_ne!(v, random_b64(32).unwrap());
    }

    #[test]
    fn https_only() {
        let ok = |s: &str| allowed_url(&Url::parse(s).unwrap());
        assert!(ok("https://auth.example.com/token"));
        assert!(ok("http://localhost:8080/x"));
        assert!(ok("http://127.0.0.1:9/x"));
        assert!(ok("http://[::1]:9/x"));
        assert!(!ok("http://auth.example.com/token"));
        assert!(!ok("http://192.168.1.5/token"));
        assert!(!ok("http://localhost.evil.com/x"));
        assert!(!ok("ftp://example.com/x"));
        assert!(!ok("https://user:pw@example.com/x"));
        assert!(!ok("javascript:alert(1)"));
        assert!(parse_allowed("http://example.com/a", "token").is_err());
    }

    #[test]
    fn www_authenticate_params() {
        let h = r#"Bearer error="invalid_token", resource_metadata="https://x.example/.well-known/oauth-protected-resource""#;
        assert_eq!(
            auth_param(h, "resource_metadata").as_deref(),
            Some("https://x.example/.well-known/oauth-protected-resource")
        );
        assert_eq!(auth_param(h, "error").as_deref(), Some("invalid_token"));
        assert_eq!(auth_param("Bearer realm=x, scope=\"a b\"", "scope").as_deref(), Some("a b"));
        assert_eq!(auth_param("Bearer Resource_Metadata=https://y/z", "resource_metadata").as_deref(), Some("https://y/z"));
        // Not a parameter boundary.
        assert_eq!(auth_param("Bearer xresource_metadata=\"no\"", "resource_metadata"), None);
        assert_eq!(auth_param("Bearer", "resource_metadata"), None);
    }

    #[test]
    fn well_known_urls() {
        let u = Url::parse("https://mcp.example.com/tenant/mcp").unwrap();
        assert_eq!(
            well_known(&u, "oauth-protected-resource"),
            "https://mcp.example.com/.well-known/oauth-protected-resource/tenant/mcp"
        );
        let root = Url::parse("https://auth.example.com/").unwrap();
        assert_eq!(
            well_known(&root, "oauth-authorization-server"),
            "https://auth.example.com/.well-known/oauth-authorization-server"
        );
        let p = Url::parse("https://auth.example.com:8443/issuer1/").unwrap();
        assert_eq!(
            well_known(&p, "oauth-authorization-server"),
            "https://auth.example.com:8443/.well-known/oauth-authorization-server/issuer1"
        );
        assert_eq!(canonical_resource(&Url::parse("HTTPS://MCP.Example.com:443/mcp?x=1#f").unwrap()), "https://mcp.example.com/mcp");
        assert_eq!(canonical_resource(&Url::parse("https://mcp.example.com/").unwrap()), "https://mcp.example.com");
    }

    #[test]
    fn expiry() {
        let mut t = Tokens {
            access_token: "a".into(),
            refresh_token: None,
            expires_at: Some(1000),
            token_endpoint: "https://x/t".into(),
            client_id: "c".into(),
            client_secret: None,
            resource: "https://x".into(),
            scope: None,
            server: String::new(),
        };
        assert!(!t.expired_soon(900));
        assert!(t.expired_soon(941));
        t.expires_at = None;
        assert!(!t.expired_soon(u64::MAX - 1));
    }

    // ---- fake authorization + resource server on 127.0.0.1 ----

    #[derive(Default)]
    struct Fake {
        challenge: Option<String>,
        token_forms: Vec<Vec<(String, String)>>,
    }

    async fn read_req(sock: &mut TcpStream) -> Option<(String, String, String)> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let head_end = loop {
            let n = sock.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break p + 4;
            }
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
        let len = head
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("content-length").then(|| v.trim().parse::<usize>().ok())?
            })
            .unwrap_or(0);
        while buf.len() < head_end + len {
            let n = sock.read(&mut chunk).await.ok()?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        let mut first = head.lines().next()?.split(' ');
        let method = first.next()?.to_string();
        let target = first.next()?.to_string();
        Some((method, target, String::from_utf8_lossy(&buf[head_end..]).into_owned()))
    }

    async fn serve_fake(listener: TcpListener, base: String, fake: Arc<Mutex<Fake>>) {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let base = base.clone();
            let fake = fake.clone();
            tokio::spawn(async move {
                let Some((method, target, body)) = read_req(&mut sock).await else { return };
                let path = target.split('?').next().unwrap_or("").to_string();
                let (status, json) = match (method.as_str(), path.as_str()) {
                    ("GET", "/.well-known/oauth-protected-resource/mcp") => (
                        "200 OK",
                        serde_json::json!({
                            "resource": format!("{base}/mcp"),
                            "authorization_servers": [base.clone()],
                            "scopes_supported": if target.contains('?') { vec!["database:read", "database:write", "secrets:read"] } else { vec!["read", "write"] },
                        }),
                    ),
                    ("GET", "/.well-known/oauth-authorization-server") => (
                        "200 OK",
                        serde_json::json!({
                            "issuer": base.clone(),
                            "authorization_endpoint": format!("{base}/authorize"),
                            "token_endpoint": format!("{base}/token"),
                            "registration_endpoint": format!("{base}/register"),
                            "code_challenge_methods_supported": ["S256"],
                        }),
                    ),
                    ("POST", "/register") => {
                        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
                        assert_eq!(v["client_name"], "PhDeskAI");
                        assert_eq!(v["token_endpoint_auth_method"], "none");
                        assert!(v["redirect_uris"][0].as_str().unwrap().starts_with("http://127.0.0.1:"));
                        ("201 Created", serde_json::json!({"client_id": "cid-123"}))
                    }
                    ("POST", "/token") => {
                        let form: Vec<(String, String)> = Url::parse(&format!("http://x/?{body}"))
                            .unwrap()
                            .query_pairs()
                            .map(|(k, v)| (k.into_owned(), v.into_owned()))
                            .collect();
                        let get = |k: &str| form.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
                        let mut f = fake.lock().unwrap();
                        f.token_forms.push(form.clone());
                        match get("grant_type").as_deref() {
                            Some("authorization_code") => {
                                let ok = get("code").as_deref() == Some("abc")
                                    && get("client_id").as_deref() == Some("cid-123")
                                    && get("code_verifier").map(|v| pkce_challenge(&v)) == f.challenge;
                                if ok {
                                    ("200 OK", serde_json::json!({"access_token": "at-1", "refresh_token": "rt-1",
                                        "expires_in": 3600, "token_type": "Bearer"}))
                                } else {
                                    ("400 Bad Request", serde_json::json!({"error": "invalid_grant"}))
                                }
                            }
                            Some("refresh_token") if get("refresh_token").as_deref() == Some("rt-1") => {
                                ("200 OK", serde_json::json!({"access_token": "at-2", "token_type": "bearer"}))
                            }
                            _ => ("400 Bad Request", serde_json::json!({"error": "invalid_grant"})),
                        }
                    }
                    _ => ("404 Not Found", serde_json::json!({})),
                };
                let body = json.to_string();
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    }

    /// What a browser does: GET the loopback address, return the status line.
    fn browser_get(addr: &str, target: &str) -> String {
        use std::io::{Read, Write};
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(s, "GET {target} HTTP/1.1\r\nHost: {addr}\r\n\r\n").unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        out.lines().next().unwrap_or("").to_string()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn end_to_end_with_fake_server() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let fake = Arc::new(Mutex::new(Fake::default()));
        tokio::spawn(serve_fake(listener, base.clone(), fake.clone()));

        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let (fake2, seen2) = (fake.clone(), seen.clone());
        let open = move |auth: &str| {
            let u = Url::parse(auth).unwrap();
            let q = |k: &str| u.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned());
            fake2.lock().unwrap().challenge = q("code_challenge");
            let redirect = Url::parse(&q("redirect_uri").unwrap()).unwrap();
            let state = q("state").unwrap();
            assert_eq!(q("code_challenge_method").as_deref(), Some("S256"));
            assert_eq!(q("scope").as_deref(), Some("read write"));
            assert_eq!(q("client_id").as_deref(), Some("cid-123"));
            assert!(q("resource").unwrap().ends_with("/mcp"));
            assert_eq!(u.path(), "/authorize");
            let addr = format!("127.0.0.1:{}", redirect.port().unwrap());
            let seen = seen2.clone();
            std::thread::spawn(move || {
                let mut s = seen.lock().unwrap();
                s.push(browser_get(&addr, "/favicon.ico"));
                s.push(browser_get(&addr, "/callback?code=evil&state=wrong"));
                s.push(browser_get(&addr, &format!("/callback?code=abc&state={state}")));
            });
        };
        let cancel = CancellationToken::new();
        let t = sign_in(&format!("{base}/mcp"), None, None, &open, Duration::from_secs(20), &cancel).await.unwrap();
        assert!(t.is_for(&format!("{base}/mcp")) && !t.is_for(&base));
        assert_eq!(t.access_token, "at-1");
        assert_eq!(t.refresh_token.as_deref(), Some("rt-1"));
        assert_eq!(t.client_id, "cid-123");
        assert_eq!(t.resource, format!("{base}/mcp"));
        assert_eq!(t.token_endpoint, format!("{base}/token"));
        assert_eq!(t.scope.as_deref(), Some("read write"));
        let exp = t.expires_at.unwrap();
        assert!(exp > now_secs() + 3500 && exp <= now_secs() + 3600);

        // Browser side: 404 for the icon, refused wrong state, success page for the real callback.
        for _ in 0..50 {
            if seen.lock().unwrap().len() == 3 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let s = seen.lock().unwrap().clone();
        assert!(s[0].contains("404"), "{s:?}");
        assert!(s[1].contains("400"), "{s:?}");
        assert!(s[2].contains("200"), "{s:?}");

        // The token request carried the PKCE verifier and the resource.
        {
            let f = fake.lock().unwrap();
            let form = &f.token_forms[0];
            assert!(form.iter().any(|(k, v)| k == "resource" && *v == format!("{base}/mcp")));
            assert!(form.iter().any(|(k, v)| k == "redirect_uri" && v.starts_with("http://127.0.0.1:")));
        }

        // Refresh keeps the old refresh token when none comes back.
        let r = refresh(&t).await.unwrap();
        assert_eq!(r.access_token, "at-2");
        assert_eq!(r.refresh_token.as_deref(), Some("rt-1"));
        assert_eq!(r.expires_at, None);
        assert_eq!(r.scope.as_deref(), Some("read write"));
    }

    /// The user's own sign-in app: no registration, its id, secret and scope are used.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn own_sign_in_app() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let fake = Arc::new(Mutex::new(Fake::default()));
        tokio::spawn(serve_fake(listener, base.clone(), fake.clone()));
        let fake2 = fake.clone();
        let open = move |auth: &str| {
            let u = Url::parse(auth).unwrap();
            let q = |k: &str| u.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned());
            assert_eq!(q("client_id").as_deref(), Some("cid-123"));
            assert_eq!(q("scope").as_deref(), Some("only.read"));
            fake2.lock().unwrap().challenge = q("code_challenge");
            let addr = format!("127.0.0.1:{}", Url::parse(&q("redirect_uri").unwrap()).unwrap().port().unwrap());
            let state = q("state").unwrap();
            std::thread::spawn(move || browser_get(&addr, &format!("/callback?code=abc&state={state}")));
        };
        let app = crate::mcp::OauthApp { client_id: "cid-123".into(), client_secret: "sec".into(), scope: "only.read".into() };
        let t = sign_in(&format!("{base}/mcp"), None, Some(&app), &open, Duration::from_secs(20), &CancellationToken::new()).await.unwrap();
        assert_eq!(t.access_token, "at-1");
        assert_eq!(t.client_secret.as_deref(), Some("sec"));
        assert!(fake.lock().unwrap().token_forms[0].iter().any(|(k, v)| k == "client_secret" && v == "sec"));
    }

    /// "?read_only=true": only reading is asked for, also when the server suggests more.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn read_only_address_asks_only_for_reading() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let fake = Arc::new(Mutex::new(Fake::default()));
        tokio::spawn(serve_fake(listener, base.clone(), fake.clone()));
        let fake2 = fake.clone();
        let open = move |auth: &str| {
            let u = Url::parse(auth).unwrap();
            let q = |k: &str| u.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned());
            assert_eq!(q("scope").as_deref(), Some("database:read"));
            fake2.lock().unwrap().challenge = q("code_challenge");
            let addr = format!("127.0.0.1:{}", Url::parse(&q("redirect_uri").unwrap()).unwrap().port().unwrap());
            let state = q("state").unwrap();
            std::thread::spawn(move || browser_get(&addr, &format!("/callback?code=abc&state={state}")));
        };
        let url = format!("{base}/mcp?read_only=true");
        let t = sign_in(&url, None, None, &open, Duration::from_secs(20), &CancellationToken::new()).await.unwrap();
        assert_eq!(t.scope.as_deref(), Some("database:read"));
        assert!(t.is_for(&url));
    }

    #[tokio::test]
    async fn cancel_and_timeout() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        let e = wait_for_code(listener, "s", Duration::from_secs(5), &cancel).await.unwrap_err();
        assert!(e.to_string().contains("cancelled"));
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let e = wait_for_code(listener, "s", Duration::from_millis(50), &CancellationToken::new()).await.unwrap_err();
        assert!(e.to_string().contains("timed out"));
    }

    #[tokio::test]
    async fn browser_error_is_reported() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            browser_get(&addr, "/callback?error=access_denied&state=s1");
        });
        let e = wait_for_code(listener, "s1", Duration::from_secs(5), &CancellationToken::new()).await.unwrap_err();
        assert!(e.to_string().contains("declined"));
    }
}
