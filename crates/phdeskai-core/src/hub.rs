//! Chat models from Hugging Face: search, list a repository's GGUF files, download them (resumable,
//! sha256-checked) into PhDeskAI's models folder, and delete downloaded models. Public models only: no
//! account, no token is ever sent.

use crate::engine::{describe_model, split_name, LocalModel};
use crate::{Error, Result};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

const HUB: &str = "https://huggingface.co";
/// Kept free on the disk after a download.
const DISK_SPARE: u64 = 2 << 30;

#[derive(Debug, Clone, serde::Serialize)]
pub struct HubModel {
    pub id: String,
    pub downloads: u64,
    pub likes: u64,
    /// Needs a sign-in and accepted terms on Hugging Face: PhDeskAI cannot download it.
    pub gated: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct HubFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    /// The name it gets in the models folder (usually its own; a shared last part gets the part name).
    pub save_as: String,
}

/// One downloadable model: a single GGUF file, or every part of a split one.
#[derive(Debug, Clone, serde::Serialize)]
pub struct HubChoice {
    /// Unique within the repository.
    pub key: String,
    /// e.g. "Qwen3-4B-Instruct-2507-Q4_K_M" (the name it will have in PhDeskAI).
    pub name: String,
    /// Extra words for the user, e.g. which shared last part comes with it.
    pub note: Option<String>,
    pub files: Vec<HubFile>,
    pub size: u64,
    /// The part loaded into GPU memory (part 1).
    pub main_size: u64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct RepoFiles {
    pub id: String,
    pub choices: Vec<HubChoice>,
    /// Image projectors ("mmproj-…gguf"): let the model see pictures.
    pub projectors: Vec<HubFile>,
}

/// "owner/name", each part 1–96 of [A-Za-z0-9._-], not starting with a dot.
pub fn valid_repo_id(id: &str) -> bool {
    let ok = |p: &str| !p.is_empty() && p.len() <= 96 && !p.starts_with('.') && p.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    matches!(id.split_once('/'), Some((a, b)) if ok(a) && ok(b))
}

/// A file path inside a repository that is safe to name on disk by its last part.
fn valid_file_path(p: &str) -> bool {
    p.len() <= 300
        && p.ends_with(".gguf")
        && p.split('/').all(|c| !c.is_empty() && c != "." && c != ".." && !c.starts_with('.') && !c.chars().any(|ch| ch.is_control() || ch == '\\' || ch == ':'))
}

fn base_name(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

fn api_url(segments: &[&str]) -> Result<reqwest::Url> {
    let mut u = reqwest::Url::parse(HUB).map_err(|e| Error::msg(e.to_string()))?;
    u.path_segments_mut().map_err(|_| Error::msg("bad url"))?.extend(segments);
    Ok(u)
}

fn file_url(id: &str, path: &str) -> Result<reqwest::Url> {
    let (owner, name) = id.split_once('/').ok_or_else(|| Error::msg("bad model id"))?;
    let mut segs = vec![owner, name, "resolve", "main"];
    segs.extend(path.split('/'));
    api_url(&segs)
}

fn hub_error(status: reqwest::StatusCode) -> Error {
    match status.as_u16() {
        401 | 403 => Error::msg("This model needs a Hugging Face sign-in and accepted terms; PhDeskAI downloads public models only."),
        404 => Error::msg("Hugging Face does not have that model or file."),
        429 => Error::msg("Hugging Face is limiting requests; try again in a minute."),
        _ => Error::msg(format!("Hugging Face answered {status}")),
    }
}

/// GGUF models on Hugging Face matching `query`, most downloaded first.
pub async fn search(client: &reqwest::Client, query: &str) -> Result<Vec<HubModel>> {
    let q: String = query.trim().chars().filter(|c| !c.is_control()).take(100).collect();
    let mut u = api_url(&["api", "models"])?;
    u.query_pairs_mut().append_pair("search", &q).append_pair("filter", "gguf").append_pair("sort", "downloads").append_pair("limit", "40");
    let resp = client.get(u).timeout(Duration::from_secs(30)).send().await.map_err(|e| Error::msg(format!("could not reach Hugging Face: {e}")))?;
    if !resp.status().is_success() {
        return Err(hub_error(resp.status()));
    }
    let v: Vec<serde_json::Value> = resp.json().await.map_err(|e| Error::msg(format!("unexpected answer from Hugging Face: {e}")))?;
    Ok(v.iter()
        .filter_map(|m| {
            let id = m.get("id")?.as_str()?.to_string();
            valid_repo_id(&id).then(|| HubModel {
                downloads: m.get("downloads").and_then(|x| x.as_u64()).unwrap_or(0),
                likes: m.get("likes").and_then(|x| x.as_u64()).unwrap_or(0),
                gated: m.get("gated").is_some_and(|g| !matches!(g, serde_json::Value::Bool(false) | serde_json::Value::Null)),
                id,
            })
        })
        .collect())
}

/// The downloadable models in a repository.
pub async fn files(client: &reqwest::Client, id: &str) -> Result<RepoFiles> {
    if !valid_repo_id(id) {
        return Err(Error::msg("not a Hugging Face model id"));
    }
    let (owner, name) = id.split_once('/').unwrap();
    let mut u = api_url(&["api", "models", owner, name, "tree", "main"])?;
    u.query_pairs_mut().append_pair("recursive", "true");
    let mut all = vec![];
    // Hugging Face pages long listings (Link: <…>; rel="next"); at most 20 pages are read.
    for _ in 0..20 {
        let resp = client.get(u.clone()).timeout(Duration::from_secs(30)).send().await.map_err(|e| Error::msg(format!("could not reach Hugging Face: {e}")))?;
        if !resp.status().is_success() {
            return Err(hub_error(resp.status()));
        }
        let next = resp.headers().get("link").and_then(|h| h.to_str().ok()).and_then(next_link);
        let v: Vec<serde_json::Value> = resp.json().await.map_err(|e| Error::msg(format!("unexpected answer from Hugging Face: {e}")))?;
        all.extend(v);
        match next {
            Some(n) => u = n,
            None => break,
        }
    }
    Ok(group(id, &all))
}

/// The rel="next" URL of a Link header, only when it is on huggingface.co over HTTPS.
fn next_link(h: &str) -> Option<reqwest::Url> {
    h.split(',').find(|p| p.contains("rel=\"next\"")).and_then(|p| {
        let raw = p.split_once('<')?.1.split_once('>')?.0;
        let u = reqwest::Url::parse(raw).ok()?;
        (u.scheme() == "https" && u.host_str() == Some("huggingface.co") && u.username().is_empty() && u.port().is_none()).then_some(u)
    })
}

fn group(id: &str, entries: &[serde_json::Value]) -> RepoFiles {
    let mut singles = vec![];
    let mut projectors = vec![];
    // (folder, base, count) → parts by number
    let mut splits: std::collections::BTreeMap<(String, String, u32), std::collections::BTreeMap<u32, HubFile>> = Default::default();
    for e in entries {
        let Some(path) = e.get("path").and_then(|x| x.as_str()) else { continue };
        let lfs = e.get("lfs");
        let sha = lfs.and_then(|l| l.get("oid")).and_then(|x| x.as_str()).unwrap_or("");
        let size = lfs.and_then(|l| l.get("size")).and_then(|x| x.as_u64()).unwrap_or(0);
        if !valid_file_path(path) || sha.len() != 64 || !sha.chars().all(|c| c.is_ascii_hexdigit()) || size == 0 {
            continue;
        }
        let f = HubFile { path: path.to_string(), size, sha256: sha.to_ascii_lowercase(), save_as: base_name(path).to_string() };
        let base = base_name(path);
        if base.to_ascii_lowercase().starts_with("mmproj") {
            projectors.push(f);
        } else if let Some((b, no, of)) = split_name(base) {
            let folder = path[..path.len() - base.len()].to_string();
            splits.entry((folder, b.to_string(), of)).or_default().insert(no, f);
        } else {
            singles.push(f);
        }
    }
    // Some repositories ship only the first parts and one shared last part in a subfolder (e.g. a large
    // n-gram table in "ngram/", saved under each model's part name, as their model cards say). Single
    // files in subfolders are those shared parts when a set is missing exactly its last part.
    let needs_last = splits.iter().any(|((_, _, of), parts)| *of >= 2 && parts.len() as u32 == of - 1 && (1..*of).all(|n| parts.contains_key(&n)));
    let (shared, singles): (Vec<HubFile>, Vec<HubFile>) = singles.into_iter().partition(|f| needs_last && f.path.contains('/'));
    let mut choices: Vec<HubChoice> = singles
        .into_iter()
        .map(|f| {
            let name = base_name(&f.path).trim_end_matches(".gguf").to_string();
            HubChoice { key: format!("file:{}", f.path), name, note: None, size: f.size, main_size: f.size, files: vec![f] }
        })
        .collect();
    for ((folder, base, of), parts) in splits {
        let complete = parts.len() as u32 == of && (1..=of).all(|n| parts.contains_key(&n));
        if complete {
            let files: Vec<HubFile> = parts.into_values().collect();
            choices.push(HubChoice { key: format!("split:{folder}{base}"), name: base, note: None, size: files.iter().map(|f| f.size).sum(), main_size: files[0].size, files });
            continue;
        }
        if of < 2 || parts.len() as u32 != of - 1 || !(1..of).all(|n| parts.contains_key(&n)) {
            continue;
        }
        let firsts: Vec<HubFile> = parts.into_values().collect();
        // Only a shared part whose name clearly belongs to this model family (a common start of at least
        // 8 characters ending at a separator, e.g. "Qwen4-35B-A3B-").
        for s in shared.iter().filter(|s| related(base_name(&s.path), &base)) {
            let mut last = s.clone();
            last.save_as = format!("{base}-{of:05}-of-{of:05}.gguf");
            let mut files = firsts.clone();
            files.push(last);
            let stem = base_name(&s.path).trim_end_matches(".gguf");
            choices.push(HubChoice {
                key: format!("split:{folder}{base}+{}", s.path),
                name: base.clone(),
                note: Some(format!("with {stem} ({:.1} GB) as its last part", s.size as f64 / 1e9)),
                size: files.iter().map(|f| f.size).sum(),
                main_size: files[0].size,
                files,
            });
        }
    }
    // Choices that would land on the same file names: the first (smallest) one is offered.
    choices.sort_by_key(|c| c.size);
    let mut seen = std::collections::HashSet::new();
    choices.retain(|c| {
        let names: Vec<&str> = c.files.iter().map(|f| f.save_as.as_str()).collect();
        if names.iter().any(|n| seen.contains(*n)) {
            return false;
        }
        seen.extend(names.into_iter().map(String::from));
        true
    });
    RepoFiles { id: id.to_string(), choices, projectors }
}

fn related(a: &str, b: &str) -> bool {
    let n = a.chars().zip(b.chars()).take_while(|(x, y)| x.eq_ignore_ascii_case(y)).count();
    let common: String = a.chars().take(n).collect();
    let cut = common.rfind(['-', '_', '.']).map_or(0, |i| i + 1);
    cut >= 8
}

/// The folder a repository's files are downloaded into.
pub fn repo_dir(models_dir: &Path, id: &str) -> Result<PathBuf> {
    if !valid_repo_id(id) {
        return Err(Error::msg("not a Hugging Face model id"));
    }
    let (owner, name) = id.split_once('/').unwrap();
    Ok(models_dir.join(owner).join(name))
}

pub fn free_disk_bytes(p: &Path) -> Option<u64> {
    #[cfg(unix)]
    unsafe {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
        let mut s: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut s) == 0 {
            return Some(s.f_bavail as u64 * s.f_frsize as u64);
        }
        None
    }
    #[cfg(windows)]
    unsafe {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        // The nearest folder that exists (the models folder may not be made yet).
        let mut dir = p;
        while !dir.exists() {
            dir = dir.parent()?;
        }
        let w: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let mut free: u64 = 0;
        if GetDiskFreeSpaceExW(w.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) != 0 {
            return Some(free);
        }
        None
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = p;
        None
    }
}

fn sha256_file(p: PathBuf) -> Result<String> {
    let mut h = Sha256::new();
    let mut f = std::fs::File::open(&p)?;
    std::io::copy(&mut f, &mut h)?;
    Ok(format!("{:x}", h.finalize()))
}

async fn sha256_of(p: &Path) -> Result<String> {
    let p = p.to_path_buf();
    tokio::task::spawn_blocking(move || sha256_file(p)).await.map_err(|e| Error::msg(e.to_string()))?
}

/// Progress: (file name, bytes done across all files, bytes in all files).
pub type Progress<'a> = &'a (dyn Fn(&str, u64, u64) + Send + Sync);

/// Downloads `files` (a choice, plus a projector if wanted) of repository `id` into the models folder.
/// Resumes partial downloads; every file must match its sha256 before it gets its real name. Returns
/// the model (part 1).
pub async fn download(client: &reqwest::Client, models_dir: &Path, id: &str, files: &[HubFile], progress: Progress<'_>, cancel: &CancellationToken) -> Result<LocalModel> {
    let dir = repo_dir(models_dir, id)?;
    crate::store::make_private_dir(models_dir)?;
    if let Some(owner) = dir.parent() {
        crate::store::make_private_dir(owner)?;
    }
    crate::store::make_private_dir(&dir)?;
    let total: u64 = files.iter().map(|f| f.size).sum();
    let mut need = 0u64;
    for f in files {
        if !valid_file_path(&f.path) || !valid_file_path(&f.save_as) || f.save_as.contains('/') {
            return Err(Error::msg("unsafe file name"));
        }
        let dest = dir.join(&f.save_as);
        if std::fs::metadata(&dest).map(|m| m.len()).ok() != Some(f.size) {
            let part = std::fs::metadata(part_path(&dest)).map(|m| m.len()).unwrap_or(0).min(f.size);
            need += f.size - part;
        }
    }
    if let Some(free) = free_disk_bytes(&dir) {
        if free < need + DISK_SPARE {
            return Err(Error::msg(format!("Not enough disk space: {:.1} GB needed, {:.1} GB free.", (need + DISK_SPARE) as f64 / 1e9, free as f64 / 1e9)));
        }
    }
    let mut before = 0u64;
    let mut first = None;
    for f in files {
        let dest = dir.join(&f.save_as);
        fetch_one(client, id, f, &dest, before, total, progress, cancel).await?;
        before += f.size;
        if first.is_none() && !f.save_as.to_ascii_lowercase().starts_with("mmproj") {
            first = Some(dest);
        }
    }
    let first = first.ok_or_else(|| Error::msg("no model file in the download"))?;
    describe_model(&first)
}

fn part_path(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

#[allow(clippy::too_many_arguments)]
async fn fetch_one(client: &reqwest::Client, id: &str, f: &HubFile, dest: &Path, before: u64, total: u64, progress: Progress<'_>, cancel: &CancellationToken) -> Result<()> {
    let name = f.save_as.clone();
    // Already here and of the right size: checked once more, kept if it matches.
    if std::fs::symlink_metadata(dest).is_ok_and(|m| m.is_file() && m.len() == f.size) {
        progress(&format!("Checking {name}"), before, total);
        if sha256_of(dest).await? == f.sha256 {
            progress(&name, before + f.size, total);
            return Ok(());
        }
        return Err(Error::msg(format!("{name} is already in the models folder but differs from the one on Hugging Face; remove it first.")));
    }
    if std::fs::symlink_metadata(dest).is_ok() {
        return Err(Error::msg(format!("{name} is already in the models folder; remove it first.")));
    }
    let part = part_path(dest);
    if std::fs::symlink_metadata(&part).is_ok_and(|m| !m.is_file()) {
        return Err(Error::msg("unexpected file in the models folder"));
    }
    let mut have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    if have > f.size {
        std::fs::remove_file(&part)?;
        have = 0;
    }
    if have < f.size {
        // No Authorization header: public files only. Redirects (to Hugging Face's file servers) are followed.
        let mut req = client.get(file_url(id, &f.path)?).timeout(Duration::from_secs(6 * 3600));
        if have > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={have}-"));
        }
        let mut resp = tokio::select! {
            r = req.send() => r.map_err(|e| Error::msg(format!("download failed: {e}")))?,
            _ = cancel.cancelled() => return Err(Error::msg("download stopped")),
        };
        let status = resp.status();
        if !status.is_success() {
            return Err(hub_error(status));
        }
        if have > 0 && status != reqwest::StatusCode::PARTIAL_CONTENT {
            have = 0;
        }
        let mut opts = tokio::fs::OpenOptions::new();
        opts.create(true);
        if have > 0 {
            opts.append(true);
        } else {
            opts.write(true).truncate(true);
        }
        #[cfg(unix)]
        opts.mode(0o600);
        let mut out = opts.open(&part).await?;
        progress(&name, before + have, total);
        let mut last = have;
        loop {
            let chunk = tokio::select! {
                c = resp.chunk() => c.map_err(|e| Error::msg(format!("download interrupted: {e}")))?,
                _ = cancel.cancelled() => { out.flush().await?; return Err(Error::msg("download stopped")); }
            };
            let Some(chunk) = chunk else { break };
            have += chunk.len() as u64;
            if have > f.size {
                drop(out);
                let _ = std::fs::remove_file(&part);
                return Err(Error::msg("the download is larger than expected; discarded"));
            }
            out.write_all(&chunk).await?;
            if have - last >= 8 << 20 || have == f.size {
                last = have;
                progress(&name, before + have, total);
            }
        }
        out.flush().await?;
        out.sync_all().await?;
    }
    if have != f.size {
        return Err(Error::msg("the download ended early; download again to resume"));
    }
    progress(&format!("Checking {name}"), before + have, total);
    if sha256_of(&part).await? != f.sha256 {
        let _ = std::fs::remove_file(&part);
        return Err(Error::msg(format!("{name} did not match its checksum and was discarded; download again.")));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&part, dest)?;
    progress(&name, before + f.size, total);
    Ok(())
}

/// The files that make up the model at `path` (all its parts), if it lies inside `models_dir`.
/// Projectors are removed with it only when no other model is left in that folder.
pub fn model_files_for_delete(models_dir: &Path, path: &Path) -> Result<Vec<PathBuf>> {
    let root = std::fs::canonicalize(models_dir)?;
    // The chosen file itself must be a plain file (a symlink is never followed to delete what it points to);
    // only its folder is resolved, to check it lies inside the models folder.
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(Error::msg("that model is a link or not a plain file; remove it by hand"));
    }
    let fname = path.file_name().ok_or_else(|| Error::msg("bad path"))?.to_string_lossy().into_owned();
    let dir = std::fs::canonicalize(path.parent().ok_or_else(|| Error::msg("bad path"))?)?;
    if !dir.starts_with(&root) || dir == root {
        return Err(Error::msg("only models in PhDeskAI's models folder can be deleted here"));
    }
    let file = dir.join(&fname);
    let m = describe_model(&file)?;
    let mut out = vec![file.clone()];
    if let Some((base, _, of)) = split_name(&fname) {
        for n in 2..=of {
            out.push(dir.join(format!("{base}-{n:05}-of-{of:05}.gguf")));
        }
    }
    // Every part must itself be a plain file inside the models folder (a symlinked part is left alone).
    for p in &out {
        let md = std::fs::symlink_metadata(p)?;
        if !md.is_file() || !p.starts_with(&root) {
            return Err(Error::msg(format!("{} is not a plain file in the models folder; remove it by hand", p.display())));
        }
    }
    let others = std::fs::read_dir(&dir)?
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            n.ends_with(".gguf") && !n.starts_with("mmproj") && !out.iter().any(|p| p.file_name() == Some(e.file_name().as_os_str()))
        })
        .count();
    // The model's own picture reader (the one PhDeskAI pairs with it), when no other model is left to use it.
    if others == 0 {
        if let Some(p) = m.mmproj.filter(|p| p.parent() == Some(dir.as_path()) && std::fs::symlink_metadata(p).is_ok_and(|x| x.is_file())) {
            out.push(p);
        }
    }
    Ok(out)
}

/// Deletes those files, then the folders they leave empty (up to, not including, the models folder).
pub fn delete_files(models_dir: &Path, files: &[PathBuf]) -> Result<()> {
    let root = std::fs::canonicalize(models_dir)?;
    for f in files {
        std::fs::remove_file(f)?;
    }
    if let Some(mut d) = files.first().and_then(|f| f.parent()).map(Path::to_path_buf) {
        while d != root && d.starts_with(&root) && std::fs::remove_dir(&d).is_ok() {
            match d.parent() {
                Some(p) => d = p.to_path_buf(),
                None => break,
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_paths() {
        assert!(valid_repo_id("unsloth/Qwen3-4B-Instruct-2507-GGUF"));
        for bad in ["", "a", "a/b/c", "../x", "a/..", ".a/b", "a/b c", "a/", "/b"] {
            assert!(!valid_repo_id(bad), "{bad}");
        }
        assert!(valid_file_path("Q4_K_M/model-00001-of-00002.gguf"));
        for bad in ["../x.gguf", "a/../x.gguf", "x.bin", "X.GGUF", ".hidden.gguf", "a//x.gguf", "a\\b.gguf", "/x.gguf"] {
            assert!(!valid_file_path(bad), "{bad}");
        }
        assert_eq!(file_url("a/b", "Q4/m x.gguf").unwrap().as_str(), "https://huggingface.co/a/b/resolve/main/Q4/m%20x.gguf");
    }

    #[test]
    fn groups_files() {
        let sha = "a".repeat(64);
        let e = |p: &str, s: u64| serde_json::json!({ "path": p, "size": s, "lfs": { "oid": sha, "size": s } });
        let v = vec![
            e("M-Q4_K_M.gguf", 10),
            e("big/M-Q8_0-00001-of-00002.gguf", 30),
            e("big/M-Q8_0-00002-of-00002.gguf", 20),
            e("half/M-F16-00001-of-00003.gguf", 5),
            e("mmproj-M-F16.gguf", 3),
            e("../evil.gguf", 1),
            serde_json::json!({ "path": "README.md", "size": 1 }),
        ];
        let r = group("a/b", &v);
        let names: Vec<&str> = r.choices.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["M-Q4_K_M", "M-Q8_0"]);
        assert_eq!(r.choices.iter().map(|c| c.key.as_str()).collect::<Vec<_>>(), ["file:M-Q4_K_M.gguf", "split:big/M-Q8_0"]);
        assert_eq!(r.choices[1].size, 50);
        assert_eq!(r.choices[1].main_size, 30);
        assert_eq!(r.projectors.len(), 1);

        // Part 1 files plus a shared last part in a subfolder (ISTA-DASLab layout).
        let v = vec![
            e("Qwen4-35B-IQ3_XXS-00001-of-00002.gguf", 15),
            e("Qwen4-35B-IQ2_S-00001-of-00002.gguf", 13),
            e("ngram/Qwen4-35B-ngram-Q8_0.gguf", 21),
            e("ngram/Qwen4-35B-ngram-BF16.gguf", 40),
            e("other/Unrelated.gguf", 1),
            e("mmproj-Q-BF16.gguf", 1),
        ];
        let r = group("a/b", &v);
        let got: Vec<(String, u64, String)> = r.choices.iter().map(|c| (c.name.clone(), c.size, c.files[1].save_as.clone())).collect();
        assert_eq!(got[0], ("Qwen4-35B-IQ2_S".into(), 34, "Qwen4-35B-IQ2_S-00002-of-00002.gguf".into()));
        // The smaller shared part wins (both would be saved under the same part name); never offered alone.
        assert_eq!(r.choices.len(), 2);
        assert!(r.choices.iter().all(|c| c.files[1].path == "ngram/Qwen4-35B-ngram-Q8_0.gguf"), "{:?}", r.choices.iter().map(|c| &c.key).collect::<Vec<_>>());
        assert!(r.choices.iter().all(|c| c.files[1].path.starts_with("ngram/")));
    }

    #[test]
    fn next_page_only_on_hugging_face() {
        assert!(next_link("<https://huggingface.co/api/models/a/b/tree/main?cursor=x>; rel=\"next\"").is_some());
        assert!(next_link("<https://evil.example/x>; rel=\"next\"").is_none());
        assert!(next_link("<http://huggingface.co/x>; rel=\"next\"").is_none());
        assert!(next_link("<https://huggingface.co/x>; rel=\"prev\"").is_none());
    }

    #[test]
    fn delete_stays_inside() {
        let d = std::env::temp_dir().join(format!("phdeskai-hub-{}", crate::new_id()));
        let m = d.join("models/o/r");
        std::fs::create_dir_all(&m).unwrap();
        std::fs::write(m.join("X-00001-of-00002.gguf"), b"1").unwrap();
        std::fs::write(m.join("X-00002-of-00002.gguf"), b"2").unwrap();
        std::fs::write(m.join("mmproj-X.gguf"), b"3").unwrap();
        std::fs::write(d.join("outside.gguf"), b"4").unwrap();
        assert!(model_files_for_delete(&d.join("models"), &d.join("outside.gguf")).is_err());
        let files = model_files_for_delete(&d.join("models"), &m.join("X-00001-of-00002.gguf")).unwrap();
        assert_eq!(files.len(), 3);
        // A link to the model is refused, never followed.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(m.join("X-00001-of-00002.gguf"), m.join("alias.gguf")).unwrap();
            assert!(model_files_for_delete(&d.join("models"), &m.join("alias.gguf")).is_err());
            std::fs::remove_file(m.join("alias.gguf")).unwrap();
        }
        delete_files(&d.join("models"), &files).unwrap();
        assert!(!d.join("models/o").exists());
        assert!(d.join("models").exists() && d.join("outside.gguf").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
