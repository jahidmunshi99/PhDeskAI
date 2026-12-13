//! Deciding whether a GitHub release is an update, and which installer to offer.
//!
//! The same rules as BHUninstaller / BHNotepad / BHServe:
//!
//! - **Only GitHub.** A download URL must be HTTPS on exactly `github.com` or
//!   `objects.githubusercontent.com` -- an exact match, never a prefix (`github.com.evil.example`),
//!   and anything carrying userinfo (`https://github.com@evil.example/`) is refused outright.
//! - **Numbers, not strings.** `1.10.0` is newer than `1.9.3`.
//! - **A failed check is never "you are up to date".** That is the caller's to keep apart; here a
//!   reply that cannot be read is an error, never `Ok(None)`.
//! - **Signed by BiswasHost.** Every installer has a `<name>.sig` next to it: an Ed25519 signature
//!   (key kept off GitHub, on the publisher's Mac) over the file's name and SHA-256. A release asset
//!   without a valid signature is never opened, whoever managed to upload it.
//! - **Nothing is installed behind the user's back.** The shell downloads on request and hands the
//!   installer to the OS; the user approves it there.
//!
//! The rules are pure and testable offline; `fetch_latest` and `download` below do the network with an
//! HTTPS-only client (redirects included) and no credentials.

use serde::{Deserialize, Serialize};

/// The repository the check reads. Not a setting: a settable update source is a way to redirect
/// someone's installer.
pub const REPO: &str = "jahidmunshi99/PhDeskAI";
pub const RELEASES_API: &str = "https://api.github.com/repos/jahidmunshi99/PhDeskAI/releases/latest";
pub const RELEASES_PAGE: &str = "https://github.com/jahidmunshi99/PhDeskAI/releases/latest";

/// Automatic checks at most this often (GitHub allows 60 unauthenticated calls an hour per IP,
/// shared by everyone behind it). A check the user asks for always runs.
pub const AUTO_CHECK_MIN_SECS: i64 = 30 * 60;
/// A menu-bar app runs for days: re-check this often while running (BHServe does the same).
pub const POLL_SECS: u64 = 6 * 60 * 60;

#[derive(Debug, Clone, Deserialize)]
struct Asset {
    name: String,
    #[serde(rename = "browser_download_url")]
    url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    assets: Vec<Asset>,
}

/// BiswasHost's update-signing public key (Ed25519). The private half never leaves the publisher's Mac.
pub const SIGNING_KEY: [u8; 32] = include!("update_key.in");

/// What the signature covers: a fixed label, the installer's file name and its SHA-256.
pub fn signed_message(name: &str, sha256: &[u8; 32]) -> Vec<u8> {
    let mut m = b"PhDeskAI release installer v1\0".to_vec();
    m.extend_from_slice(name.as_bytes());
    m.push(0);
    m.extend_from_slice(sha256);
    m
}

/// True when `sig_b64` is BiswasHost's signature of this installer.
pub fn signature_ok(name: &str, sha256: &[u8; 32], sig_b64: &str) -> bool {
    use base64::Engine;
    let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(sig_b64.trim()) else { return false };
    let Ok(sig) = ed25519_dalek::Signature::from_slice(&raw) else { return false };
    let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(&SIGNING_KEY) else { return false };
    key.verify_strict(&signed_message(name, sha256), &sig).is_ok()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Available {
    pub version: String,
    /// The installer for this machine, when the release has one (and its signature file).
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub asset_size: u64,
    #[serde(default)]
    pub sig_url: Option<String>,
    /// Always set (and always on github.com): where to send someone who wants to look first.
    pub page_url: String,
}

/// Numeric, component-wise; a pre-release suffix is ignored; rubbish counts as zero (no update).
pub fn is_newer(candidate: &str, current: &str) -> bool {
    let parts = |s: &str| -> Vec<u64> {
        s.trim().trim_start_matches(['v', 'V']).split(['-', '+']).next().unwrap_or("")
            .split('.').map(|p| p.trim().parse().unwrap_or(0)).collect()
    };
    let (a, b) = (parts(candidate), parts(current));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y { return x > y; }
    }
    false
}

/// HTTPS on one of GitHub's download hosts, exactly.
pub fn is_trusted_download(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') || authority.contains(':') { return false; }
    ["github.com", "objects.githubusercontent.com"].iter().any(|h| authority.eq_ignore_ascii_case(h))
}

/// Where every official installer lives. An asset URL must start with this: being on GitHub is
/// not enough, since anyone can publish a release in their own repository (audit 2026-10-13).
pub const ASSET_PREFIX: &str = "https://github.com/jahidmunshi99/PhDeskAI/releases/download/";

/// An installer download: on a trusted host AND under this repository's releases.
pub fn is_official_asset(url: &str) -> bool {
    is_trusted_download(url) && url.starts_with(ASSET_PREFIX) && !url[ASSET_PREFIX.len()..].contains("..")
}

/// Installer suffixes to accept, in order of preference, for `os` (`std::env::consts::OS`).
/// `linux_rpm`: the machine uses rpm rather than dpkg (Fedora, openSUSE), so offer the .rpm.
///
/// ⚠️ Windows: the per-user NSIS `-setup.exe` ONLY, never an `.msi` (decision 31). An MSI makes
/// msiexec elevate and start the app as SYSTEM, which breaks WebView2 (BHNotepad hit exactly that).
/// macOS: the `.pkg` -- it quits the running copy and reopens it; a `.dmg` cannot.
pub fn wanted_suffixes(os: &str, linux_rpm: bool) -> &'static [&'static str] {
    match os {
        "macos" => &[".pkg"],
        "windows" => &["-setup.exe"],
        _ if linux_rpm => &[".rpm"],
        _ => &[".deb"],
    }
}

/// Release files name one architecture several ways: `aarch64` (rpm), `arm64` (deb, exe),
/// `x86_64` (rpm), `amd64` (deb), `x64` (exe). The macOS build is `universal`.
fn arch_matches(name: &str, arch: &str) -> bool {
    let n = name.to_ascii_lowercase();
    if n.contains("universal") { return true; }
    // A name with no CPU in it ("PhDeskAI-1.2.0.pkg") is the only build for that system.
    if !["aarch64", "arm64", "x86_64", "amd64", "x64"].iter().any(|a| n.contains(a)) { return true; }
    match arch {
        "aarch64" | "arm64" => n.contains("aarch64") || n.contains("arm64"),
        _ => n.contains("x86_64") || n.contains("amd64") || n.contains("x64"),
    }
}

/// Read a `releases/latest` reply. `Ok(None)` = nothing newer; `Err` = the reply could not be read
/// (which the caller must never present as "up to date").
pub fn evaluate(body: &str, current: &str, os: &str, arch: &str, linux_rpm: bool) -> Result<Option<Available>, String> {
    let rel: GhRelease = serde_json::from_str(body).map_err(|_| "GitHub's reply was not a release".to_string())?;
    let version = rel.tag_name.trim().trim_start_matches(['v', 'V']).to_string();
    if version.is_empty() { return Err("GitHub's reply named no version".into()); }
    if !is_newer(&version, current) { return Ok(None); }
    let asset = wanted_suffixes(os, linux_rpm).iter().find_map(|suffix| {
        rel.assets.iter().find(|a| {
            a.name.to_ascii_lowercase().ends_with(suffix) && arch_matches(&a.name, arch) && is_official_asset(&a.url)
        })
    });
    // An installer without its signature file is not offered (What's New still is).
    let sig = asset.and_then(|a| {
        let want = format!("{}.sig", a.name);
        rel.assets.iter().find(|s| s.name == want && is_official_asset(&s.url))
    });
    let asset = asset.filter(|_| sig.is_some());
    // A tampered page link is replaced, not followed.
    let page_url = if rel.html_url.starts_with("https://github.com/") && is_trusted_download(&rel.html_url) {
        rel.html_url.clone()
    } else {
        RELEASES_PAGE.into()
    };
    Ok(Some(Available {
        version,
        asset_name: asset.map(|a| a.name.clone()),
        asset_url: asset.map(|a| a.url.clone()),
        asset_size: asset.map(|a| a.size).unwrap_or(0),
        sig_url: sig.map(|s| s.url.clone()),
        page_url,
    }))
}

/// A downloaded file's name comes from GitHub, so it is reduced to plain characters before it
/// becomes part of a path.
pub fn safe_file_name(name: &str) -> String {
    let s: String = name.chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect();
    let s = s.trim_start_matches('.').to_string();
    if s.is_empty() { "PhDeskAI-update".into() } else { s }
}

fn https_client() -> crate::Result<reqwest::Client> {
    https_client_with(reqwest::redirect::Policy::default())
}

fn https_client_with(redirect: reqwest::redirect::Policy) -> crate::Result<reqwest::Client> {
    reqwest::Client::builder()
        .https_only(true)
        .redirect(redirect)
        .user_agent(concat!("PhDeskAI/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| crate::Error::msg(e.to_string()))
}

/// Where `releases/latest` sends the browser: `…/releases/tag/v<version>`.
pub const TAG_PREFIX: &str = "https://github.com/jahidmunshi99/PhDeskAI/releases/tag/";

/// The version in a `releases/latest` redirect, only when it points into this repository's tags and
/// is a plain version (it becomes part of the download address).
pub fn version_from_redirect(location: &str) -> Option<String> {
    // Only the form every release uses (`v1.2.3`): the download address is built from it.
    let v = location.strip_prefix(TAG_PREFIX)?.strip_prefix('v')?;
    let plain = !v.is_empty() && v.len() <= 20 && v.chars().all(|c| c.is_ascii_digit() || c == '.') && !v.starts_with('.') && !v.ends_with('.') && !v.contains("..");
    plain.then(|| v.to_string())
}

/// The installer file every release carries for this system (the release script's names), or None.
pub fn expected_asset(version: &str, os: &str, arch: &str, linux_rpm: bool) -> Option<String> {
    let arm = matches!(arch, "aarch64" | "arm64");
    Some(match os {
        "macos" => format!("PhDeskAI-{version}.pkg"),
        // One x64 installer (Windows on Arm runs it emulated), as the release workflow names it.
        "windows" => format!("PhDeskAI-{version}-setup.exe"),
        "linux" if linux_rpm => format!("PhDeskAI-{version}-1.{}.rpm", if arm { "aarch64" } else { "x86_64" }),
        "linux" => format!("PHDESKAI_{version}_{}.deb", if arm { "arm64" } else { "amd64" }),
        _ => return None,
    })
}

/// The update offered for a version learned from the redirect. The size is unknown here: the download
/// is still capped, and the BiswasHost signature decides whether it is ever opened.
pub fn from_version(version: &str, current: &str, os: &str, arch: &str, linux_rpm: bool) -> Option<Available> {
    if !is_newer(version, current) {
        return None;
    }
    let name = expected_asset(version, os, arch, linux_rpm);
    let url = name.as_ref().map(|n| format!("{ASSET_PREFIX}v{version}/{n}"));
    Some(Available {
        version: version.to_string(),
        sig_url: url.as_ref().map(|u| format!("{u}.sig")),
        asset_url: url,
        asset_name: name,
        asset_size: 0,
        page_url: format!("{TAG_PREFIX}v{version}"),
    })
}

/// Asks GitHub. `Ok(None)` = nothing newer; `Err` = the check did not complete (never "up to date").
/// First the plain `releases/latest` page (its redirect names the newest version; GitHub does not count
/// it against the small per-address API allowance that many people behind one ISP address share), and
/// the API only when that page gives no usable answer.
pub async fn fetch_latest(current: &str) -> crate::Result<Option<Available>> {
    let rpm = cfg!(target_os = "linux") && !std::path::Path::new("/usr/bin/dpkg").exists() && std::path::Path::new("/usr/bin/rpm").exists();
    if let Ok(v) = latest_by_redirect().await {
        let Some(mut a) = from_version(&v, current, std::env::consts::OS, std::env::consts::ARCH, rpm) else {
            return Ok(None);
        };
        // Install is offered only when the signature file is really there (a release still uploading,
        // or one without an installer for this system, gets What's New only).
        let signed = match a.sig_url.as_deref() {
            Some(u) => https_client()?.head(u).timeout(std::time::Duration::from_secs(30)).send().await.is_ok_and(|r| r.status().is_success()),
            None => false,
        };
        if !signed {
            a.asset_name = None;
            a.asset_url = None;
            a.sig_url = None;
        }
        return Ok(Some(a));
    }
    fetch_latest_api(current, rpm).await
}

/// The newest version, from the page's redirect. Any other answer (a 404 included) is an error, so
/// the API is asked instead: never "up to date" from a page that did not answer.
async fn latest_by_redirect() -> crate::Result<String> {
    // A throwaway query makes GitHub's cache answer fresh: right after a release its plain address kept
    // pointing at the old (even deleted) tag for minutes (seen 2026-12-10).
    let resp = https_client_with(reqwest::redirect::Policy::none())?
        .head(format!("{RELEASES_PAGE}?t={}", crate::new_id()))
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| crate::Error::msg(format!("could not reach GitHub ({e})")))?;
    match resp.status().as_u16() {
        301 | 302 | 303 | 307 | 308 => {}
        c => return Err(crate::Error::msg(format!("GitHub answered HTTP {c}"))),
    }
    let loc = resp.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok()).unwrap_or_default();
    version_from_redirect(loc).ok_or_else(|| crate::Error::msg("GitHub's answer named no version"))
}

async fn fetch_latest_api(current: &str, rpm: bool) -> crate::Result<Option<Available>> {
    let resp = https_client()?
        .get(RELEASES_API)
        .header("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| crate::Error::msg(format!("could not reach GitHub ({e})")))?;
    match resp.status().as_u16() {
        200 => {}
        404 => return Ok(None), // nothing published yet: an answer, not a failure
        403 | 429 => return Err(crate::Error::msg("GitHub rate-limited the check; try again in a few minutes")),
        c => return Err(crate::Error::msg(format!("GitHub answered HTTP {c}"))),
    }
    let body = resp.text().await.map_err(|e| crate::Error::msg(e.to_string()))?;
    if body.len() > 2_000_000 {
        return Err(crate::Error::msg("GitHub's reply was too large"));
    }
    evaluate(&body, current, std::env::consts::OS, std::env::consts::ARCH, rpm).map_err(crate::Error::msg)
}

/// Downloads the installer of `a` into `dir` (which the caller created privately). Only official
/// assets; the size must match what GitHub said.
pub async fn download(a: &Available, dir: &std::path::Path, cancel: &tokio_util::sync::CancellationToken) -> crate::Result<std::path::PathBuf> {
    use tokio::io::AsyncWriteExt;
    use sha2::Digest;
    let (Some(url), Some(name), Some(sig_url)) = (a.asset_url.as_deref(), a.asset_name.as_deref(), a.sig_url.as_deref()) else {
        return Err(crate::Error::msg("this release has no installer for this computer; use What's New to download it"));
    };
    // Checked again here: this is the call that acts on the URL.
    if !is_official_asset(url) || !is_official_asset(sig_url) {
        return Err(crate::Error::msg("that download is not a PhDeskAI release; refusing it"));
    }
    // The signature first (small): no point downloading an installer that cannot be checked.
    let sig = {
        let r = https_client()?.get(sig_url).timeout(std::time::Duration::from_secs(60)).send().await
            .map_err(|e| crate::Error::msg(format!("could not get the update's signature ({e})")))?;
        if !r.status().is_success() {
            return Err(crate::Error::msg(format!("could not get the update's signature (HTTP {})", r.status())));
        }
        let b = r.bytes().await.map_err(|e| crate::Error::msg(e.to_string()))?;
        if b.len() > 1024 {
            return Err(crate::Error::msg("the update's signature file is not valid"));
        }
        String::from_utf8_lossy(&b).into_owned()
    };
    let mut hasher = sha2::Sha256::new();
    let path = dir.join(safe_file_name(name));
    let mut resp = https_client()?
        .get(url)
        .timeout(std::time::Duration::from_secs(900))
        .send()
        .await
        .map_err(|e| crate::Error::msg(format!("download failed ({e})")))?;
    if !resp.status().is_success() {
        return Err(crate::Error::msg(format!("download failed (HTTP {})", resp.status())));
    }
    let mut out = tokio::fs::OpenOptions::new().write(true).create_new(true).open(&path).await?;
    let mut n = 0u64;
    loop {
        let chunk = tokio::select! {
            c = resp.chunk() => c.map_err(|e| crate::Error::msg(format!("download interrupted ({e})")))?,
            _ = cancel.cancelled() => { drop(out); let _ = std::fs::remove_file(&path); return Err(crate::Error::msg("download stopped")); }
        };
        let Some(chunk) = chunk else { break };
        n += chunk.len() as u64;
        if n > 1_000_000_000 || (a.asset_size > 0 && n > a.asset_size) {
            drop(out);
            let _ = std::fs::remove_file(&path);
            return Err(crate::Error::msg("the download is larger than expected; discarded"));
        }
        hasher.update(&chunk);
        out.write_all(&chunk).await?;
    }
    out.flush().await?;
    drop(out);
    if a.asset_size > 0 && n != a.asset_size {
        let _ = std::fs::remove_file(&path);
        return Err(crate::Error::msg("the download was incomplete; try again"));
    }
    let digest: [u8; 32] = hasher.finalize().into();
    if !signature_ok(name, &digest, &sig) {
        let _ = std::fs::remove_file(&path);
        return Err(crate::Error::msg("this update is not signed by the PhDeskAI release key; it was deleted and will not be opened"));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Adds `<name>.sig` next to every asset (every real release has them).
    fn with_sigs(body: &str) -> String {
        let mut v: serde_json::Value = serde_json::from_str(body).unwrap();
        let assets = v["assets"].as_array().cloned().unwrap_or_default();
        let mut all = assets.clone();
        for a in assets {
            let (n, u) = (a["name"].as_str().unwrap(), a["browser_download_url"].as_str().unwrap());
            all.push(serde_json::json!({"name": format!("{n}.sig"), "browser_download_url": format!("{u}.sig"), "size": 89}));
        }
        v["assets"] = serde_json::Value::Array(all);
        v.to_string()
    }

    #[test]
    fn the_latest_page_redirect_gives_a_safe_version() {
        assert_eq!(version_from_redirect("https://github.com/jahidmunshi99/PhDeskAI/releases/tag/v0.3.1").as_deref(), Some("0.3.1"));
        assert_eq!(version_from_redirect("https://github.com/evil/PhDeskAI/releases/tag/v9.0.0"), None);
        assert_eq!(version_from_redirect("https://github.com/jahidmunshi99/PhDeskAI/releases/tag/v1.0.0/../../x"), None);
        assert_eq!(version_from_redirect("https://github.com/jahidmunshi99/PhDeskAI/releases/tag/v1.0.0%2F..%2Fx"), None);
        assert_eq!(version_from_redirect("https://github.com/jahidmunshi99/PhDeskAI/releases"), None);
        assert_eq!(version_from_redirect("https://github.com/jahidmunshi99/PhDeskAI/releases/tag/V1.2.3"), None);
        assert_eq!(version_from_redirect("https://github.com/jahidmunshi99/PhDeskAI/releases/tag/1.2.3"), None);
        let a = from_version("0.3.0", "0.2.0", "macos", "aarch64", false).unwrap();
        assert_eq!(a.asset_url.as_deref(), Some("https://github.com/jahidmunshi99/PhDeskAI/releases/download/v0.3.0/PhDeskAI-0.3.0.pkg"));
        assert_eq!(a.sig_url.as_deref(), Some("https://github.com/jahidmunshi99/PhDeskAI/releases/download/v0.3.0/PhDeskAI-0.3.0.pkg.sig"));
        assert!(is_official_asset(a.asset_url.as_deref().unwrap()));
        assert!(from_version("0.2.0", "0.2.0", "macos", "aarch64", false).is_none());
        assert_eq!(expected_asset("1.2.0", "windows", "x86_64", false).as_deref(), Some("PhDeskAI-1.2.0-setup.exe"));
    }

    #[test]
    fn unsigned_installers_are_not_offered() {
        let rel = r#"{"tag_name":"v2.0.0","assets":[
            {"name":"PhDeskAI-2.0.0.pkg","browser_download_url":"https://github.com/jahidmunshi99/PhDeskAI/releases/download/v2.0.0/PhDeskAI-2.0.0.pkg","size":5}]}"#;
        let a = evaluate(rel, "0.1.0", "macos", "aarch64", false).unwrap().unwrap();
        assert!(a.asset_url.is_none() && a.sig_url.is_none(), "{a:?}");
        let a = evaluate(&with_sigs(rel), "0.1.0", "macos", "aarch64", false).unwrap().unwrap();
        assert!(a.sig_url.as_deref().is_some_and(|u| u.ends_with("PhDeskAI-2.0.0.pkg.sig")), "{a:?}");
    }

    #[test]
    fn only_biswashost_signatures_pass() {
        use base64::Engine;
        use ed25519_dalek::Signer;
        let d = [7u8; 32];
        // Another key's valid signature, garbage, and nothing: all refused.
        let other = ed25519_dalek::SigningKey::from_bytes(&[9u8; 32]);
        let sig = base64::engine::general_purpose::STANDARD.encode(other.sign(&signed_message("PhDeskAI-1.pkg", &d)).to_bytes());
        assert!(!signature_ok("PhDeskAI-1.pkg", &d, &sig));
        assert!(!signature_ok("PhDeskAI-1.pkg", &d, "bm90IGEgc2ln"));
        assert!(!signature_ok("PhDeskAI-1.pkg", &d, ""));
        assert_ne!(SIGNING_KEY, [0u8; 32]);
    }

    const REL: &str = r#"{
      "tag_name": "v1.2.0",
      "html_url": "https://github.com/jahidmunshi99/PhDeskAI/releases/tag/v1.2.0",
      "assets": [
        {"name":"PhDeskAI-1.2.0-universal.pkg","browser_download_url":"https://github.com/jahidmunshi99/PhDeskAI/releases/download/v1.2.0/PhDeskAI-1.2.0-universal.pkg","size":7000000},
        {"name":"PhDeskAI-1.2.0-universal.dmg","browser_download_url":"https://github.com/jahidmunshi99/PhDeskAI/releases/download/v1.2.0/PhDeskAI-1.2.0-universal.dmg","size":9000000},
        {"name":"PhDeskAI-1.2.0-setup.exe","browser_download_url":"https://github.com/jahidmunshi99/PhDeskAI/releases/download/v1.2.0/PhDeskAI-1.2.0-setup.exe","size":2600000},
        {"name":"PHDESKAI_1.2.0_amd64.deb","browser_download_url":"https://github.com/jahidmunshi99/PhDeskAI/releases/download/v1.2.0/PHDESKAI_1.2.0_amd64.deb","size":3600000},
        {"name":"PHDESKAI_1.2.0_arm64.deb","browser_download_url":"https://github.com/jahidmunshi99/PhDeskAI/releases/download/v1.2.0/PHDESKAI_1.2.0_arm64.deb","size":3400000},
        {"name":"PhDeskAI-1.2.0-1.x86_64.rpm","browser_download_url":"https://github.com/jahidmunshi99/PhDeskAI/releases/download/v1.2.0/PhDeskAI-1.2.0-1.x86_64.rpm","size":3600000},
        {"name":"PhDeskAI-1.2.0-1.aarch64.rpm","browser_download_url":"https://github.com/jahidmunshi99/PhDeskAI/releases/download/v1.2.0/PhDeskAI-1.2.0-1.aarch64.rpm","size":3400000},
        {"name":"PHDESKAI_1.2.0_x64_en-US.msi","browser_download_url":"https://github.com/jahidmunshi99/PhDeskAI/releases/download/v1.2.0/x.msi","size":1}
      ]}"#;

    fn pick(os: &str, arch: &str, rpm: bool) -> String {
        evaluate(&with_sigs(REL), "1.0.1", os, arch, rpm).unwrap().unwrap().asset_name.unwrap_or_default()
    }

    #[test]
    fn every_platform_and_cpu_gets_its_own_installer() {
        assert_eq!(pick("macos", "aarch64", false), "PhDeskAI-1.2.0-universal.pkg");
        assert_eq!(pick("macos", "x86_64", false), "PhDeskAI-1.2.0-universal.pkg");
        assert_eq!(pick("windows", "x86_64", false), "PhDeskAI-1.2.0-setup.exe");
        assert_eq!(pick("windows", "aarch64", false), "PhDeskAI-1.2.0-setup.exe");
        assert_eq!(pick("linux", "x86_64", false), "PHDESKAI_1.2.0_amd64.deb");
        assert_eq!(pick("linux", "aarch64", false), "PHDESKAI_1.2.0_arm64.deb");
        assert_eq!(pick("linux", "x86_64", true), "PhDeskAI-1.2.0-1.x86_64.rpm");
        assert_eq!(pick("linux", "aarch64", true), "PhDeskAI-1.2.0-1.aarch64.rpm");
    }

    #[test]
    fn a_plain_name_is_the_only_build() {
        let rel = r#"{"tag_name":"v2.0.0","assets":[
            {"name":"PhDeskAI-2.0.0.dmg","browser_download_url":"https://github.com/jahidmunshi99/PhDeskAI/releases/download/v2.0.0/PhDeskAI-2.0.0.dmg","size":5},
            {"name":"PhDeskAI-2.0.0.pkg","browser_download_url":"https://github.com/jahidmunshi99/PhDeskAI/releases/download/v2.0.0/PhDeskAI-2.0.0.pkg","size":5}]}"#;
        assert_eq!(evaluate(&with_sigs(rel), "0.1.0", "macos", "aarch64", false).unwrap().unwrap().asset_name.as_deref(), Some("PhDeskAI-2.0.0.pkg"));
    }

    #[test]
    fn windows_never_gets_an_msi() {
        let only_msi = r#"{"tag_name":"v9.0.0","assets":[{"name":"PHDESKAI_9_x64_en-US.msi",
            "browser_download_url":"https://github.com/a/b/x64.msi"}]}"#;
        let a = evaluate(only_msi, "1.0.0", "windows", "x86_64", false).unwrap().unwrap();
        assert!(a.asset_url.is_none(), "an MSI must never be offered: {a:?}");
        assert!(wanted_suffixes("windows", false).iter().all(|s| !s.ends_with(".msi")));
    }

    #[test]
    fn same_or_older_is_not_an_update_and_rubbish_is_an_error() {
        assert_eq!(evaluate(&with_sigs(REL), "1.2.0", "macos", "aarch64", false).unwrap(), None);
        assert_eq!(evaluate(&with_sigs(REL), "1.10.0", "macos", "aarch64", false).unwrap(), None);
        assert!(evaluate("<html>rate limited</html>", "1.0.0", "macos", "aarch64", false).is_err());
        assert!(evaluate(r#"{"message":"Not Found"}"#, "1.0.0", "macos", "aarch64", false).is_err());
    }

    #[test]
    fn versions_compare_as_numbers() {
        assert!(is_newer("1.10.0", "1.9.3"));
        assert!(is_newer("v1.0.1", "1.0.0"));
        assert!(!is_newer("1.0", "1.0.0"));
        assert!(!is_newer("1.0.0-beta", "1.0.0"));
        assert!(!is_newer("latest", "1.0.0"));
    }

    #[test]
    fn only_exact_github_hosts_over_https() {
        for good in ["https://github.com/a/b.pkg", "https://objects.githubusercontent.com/x", "https://GitHub.com/x"] {
            assert!(is_trusted_download(good), "{good}");
        }
        for bad in ["https://github.com.evil.example/x.pkg", "https://notgithub.com/x", "https://evil.example/github.com/x",
                    "https://github.com@evil.example/x", "http://github.com/x", "https://github.com:8443/x", ""] {
            assert!(!is_trusted_download(bad), "{bad}");
        }
    }

    #[test]
    fn a_tampered_asset_or_page_link_is_not_followed() {
        let evil = r#"{"tag_name":"v9.0.0","html_url":"https://evil.example/r",
            "assets":[{"name":"PhDeskAI-9-universal.pkg","browser_download_url":"https://github.com.evil.example/x.pkg"}]}"#;
        let a = evaluate(evil, "1.0.0", "macos", "aarch64", false).unwrap().unwrap();
        assert!(a.asset_url.is_none());
        assert_eq!(a.page_url, RELEASES_PAGE);
    }

    #[test]
    fn an_installer_from_another_repository_is_refused() {
        let other = r#"{"tag_name":"v9.0.0","assets":[
            {"name":"PhDeskAI-9-universal.pkg","browser_download_url":"https://github.com/attacker/x/releases/download/v9/PhDeskAI-9-universal.pkg"},
            {"name":"PHDESKAI_9_x64-setup.exe","browser_download_url":"https://objects.githubusercontent.com/github-production-release-asset/1/x.exe"}]}"#;
        assert!(evaluate(other, "1.0.0", "macos", "aarch64", false).unwrap().unwrap().asset_url.is_none());
        assert!(evaluate(other, "1.0.0", "windows", "x86_64", false).unwrap().unwrap().asset_url.is_none());
        assert!(!is_official_asset("https://github.com/jahidmunshi99/PhDeskAI/releases/download/../../attacker/x.pkg"));
        assert!(is_official_asset("https://github.com/jahidmunshi99/PhDeskAI/releases/download/v1.0.0/PhDeskAI-1.0.0-universal.pkg"));
    }

    #[test]
    fn downloaded_names_cannot_escape_their_folder() {
        assert_eq!(safe_file_name("../../x.pkg"), "_.._x.pkg");
        assert!(!safe_file_name("a/b\\c.exe").contains(['/', '\\']));
        assert_eq!(safe_file_name(""), "PhDeskAI-update");
    }
}
