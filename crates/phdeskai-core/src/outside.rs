//! Reading files and folders OUTSIDE the chat's project folder. The model may name one (for example
//! "~/Downloads/test.zip"), and it is read only after the user approves a card naming the exact file or folder;
//! after that it stays readable for that chat. Read-only, and never secrets: a deny policy on the REAL path
//! (symlinks followed) refuses private areas before any card is shown, and runs again on every read, so a link
//! inside an approved folder cannot lead to ~/.ssh.
//!
//! All name comparisons are case-insensitive, because the Mac's disk is: "~/.SSH" is "~/.ssh".

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::{Error, Result};

/// Most entries a folder listing shows.
pub const MAX_LIST_ENTRIES: usize = 2000;
/// Deepest folder listing.
pub const MAX_LIST_DEPTH: usize = 3;
/// Most characters of numbered lines returned by one read (same as a project read).
const READ_MAX_CHARS: usize = 24_000;
/// Most paths one chat may hold approvals for.
const MAX_GRANTS_PER_CHAT: usize = 256;
/// Longest path text accepted from the model.
const MAX_RAW_LEN: usize = 4096;

/// Private folders and files directly in the home folder.
const HOME_DENIED: &[&str] = &[
    ".ssh", ".gnupg", ".aws", ".config", ".docker", ".kube", ".netrc", ".npmrc", ".pypirc", ".claude", ".codex", ".gemini", ".bh-release",
];

/// System areas outside the home folder.
const SYSTEM_DENIED: &[&str] = &["/etc", "/private/etc", "/var", "/private/var", "/System", "/Library", "/usr", "/bin", "/sbin", "/dev"];

/// Linux: the kernel's live views, boot files, root's home and other system areas too.
#[cfg(all(unix, not(target_os = "macos")))]
const LINUX_DENIED: &[&str] = &["/proc", "/sys", "/run", "/boot", "/root", "/lib", "/lib32", "/lib64", "/libx32"];

/// Windows: system folders at the top of ANY drive ("c:\windows", "d:\programdata"…), lower case.
#[cfg(windows)]
const WINDOWS_SYSTEM: &[&str] = &[
    "windows", "program files", "program files (x86)", "programdata", "$recycle.bin", "system volume information", "recovery", "boot",
    "config.msi", "$windows.~bt", "$windows.~ws", "$winreagent", "pagefile.sys", "hiberfil.sys", "swapfile.sys", "documents and settings",
];

/// A file or folder outside the project, resolved to its real location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The real path (symlinks followed). For a file inside a zip, the zip.
    pub real: PathBuf,
    /// The file inside the zip, for the "a.zip/inner/path" form.
    pub inner: Option<String>,
    pub is_dir: bool,
    /// The real path with the home folder shortened to "~", safe to show on a card.
    pub display: String,
}

/// The parts of a path, lower case. A Windows drive or network prefix is the first part: "c:" for both
/// `C:\x` and `\\?\C:\x`, and one part for a share in both UNC forms. So `D:\Users\me` is never
/// `C:\Users\me`. macOS and Linux paths have no prefix.
fn lower_parts(p: &Path) -> Vec<String> {
    use std::path::Prefix;
    p.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_lowercase()),
            Component::Prefix(pre) => Some(match pre.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => format!("{}:", (d as char).to_ascii_lowercase()),
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                    format!("\\\\{}\\{}", server.to_string_lossy().to_lowercase(), share.to_string_lossy().to_lowercase())
                }
                _ => pre.as_os_str().to_string_lossy().to_lowercase(),
            }),
            _ => None,
        })
        .collect()
}

fn starts_with_parts(p: &[String], root: &[String]) -> bool {
    p.len() >= root.len() && p[..root.len()] == *root
}

/// A file or folder name that looks like it holds a secret.
fn secret_name(name: &str) -> bool {
    let n = name.to_lowercase();
    // Words of the name: "api-token.txt" is api, token, txt.
    let words: Vec<&str> = n.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let ext = n.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    let config_like = n.rsplit_once('.').is_none() || ["json", "yaml", "yml", "toml", "ini", "conf", "cfg", "txt", "env"].contains(&ext);
    let ordered = |a: &str, b: &str| n.find(a).is_some_and(|i| n[i + a.len()..].contains(b));
    n == ".env"
        || n.starts_with(".env.")
        || [".pem", ".key", ".p12", ".pfx", ".kdbx", ".kdb", ".ppk", ".jks", ".keystore", ".ovpn", ".agekey", ".gpg", ".asc", ".pgp"]
            .iter()
            .any(|e| n.ends_with(e))
        || ["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa", "credentials"].iter().any(|s| n.starts_with(s))
        || [".htpasswd", ".pgpass", "pgpass", ".netrc", "_netrc", "netrc", "wallet.dat"].contains(&n.as_str())
        || n.contains(".keychain")
        || ["secret", "password", "passwd", "passphrase", "apikey", "api_key", "api-key", "api key", "private_key", "privatekey", "private-key", "mnemonic"]
            .iter()
            .any(|s| n.contains(s))
        // "token" as a word or a word's ending (tokens.json, access_token, githubtoken), not tokenizer.json.
        || words.iter().any(|w| w.ends_with("token") || w.ends_with("tokens"))
        || (config_like && words.iter().any(|w| *w == "auth" || w.contains("oauth")))
        || ordered("recovery", "code")
        || ordered("seed", "phrase")
}

/// Why a secret-looking name is refused, and what the user can do if it is not a secret.
fn secret_message(names: &[&str], in_zip: bool) -> String {
    let what = if in_zip { "that file inside the zip has a name" } else { "the name" };
    let mut m = format!("{what} looks like it holds a key, password or token, so it is not read. If it is not a secret, attach the file to the chat yourself.");
    if names.iter().any(|c| c.to_lowercase().ends_with(".key")) {
        m.push_str(" (Keynote files: export to PDF first.)");
    }
    m
}

/// What may be read outside the project. Built once per app from the home folder and PhDeskAI's own private
/// folders (its data folder, for example).
#[derive(Debug, Clone)]
pub struct Policy {
    home: PathBuf,
    home_parts: Vec<String>,
    extra: Vec<Vec<String>>,
    system: Vec<Vec<String>>,
}

impl Policy {
    pub fn new(home: &Path, extra_denied: &[PathBuf]) -> Result<Policy> {
        let home = std::fs::canonicalize(home).map_err(|_| Error::msg("the home folder is not available"))?;
        let canon_or_same = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let mut extra: Vec<Vec<String>> = Vec::new();
        for p in extra_denied {
            // Both the given and the real form, so a folder that appears later (or through a link) stays denied.
            extra.push(lower_parts(p));
            extra.push(lower_parts(&canon_or_same(p)));
        }
        extra.retain(|e| !e.is_empty());
        #[allow(unused_mut)]
        let mut system: Vec<Vec<String>> = SYSTEM_DENIED.iter().map(|s| lower_parts(Path::new(s))).collect();
        #[cfg(all(unix, not(target_os = "macos")))]
        system.extend(LINUX_DENIED.iter().map(|s| lower_parts(Path::new(s))));
        Ok(Policy { home_parts: lower_parts(&home), home, extra, system })
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Refuses a real path (and the file inside a zip, if any) that is private. The message says why.
    pub fn check(&self, real: &Path, inner: Option<&str>) -> Result<()> {
        if !real.is_absolute() {
            return Err(Error::msg("bad path"));
        }
        let parts = lower_parts(real);
        if self.extra.iter().any(|e| starts_with_parts(&parts, e)) {
            return Err(Error::msg("that is PhDeskAI's own private data; it is not readable"));
        }
        #[cfg(windows)]
        windows_check(real, &parts)?;
        let below: &[String] = if starts_with_parts(&parts, &self.home_parts) {
            let rest = &parts[self.home_parts.len()..];
            if let Some(first) = rest.first() {
                if first == "library" && rest.get(1).map(String::as_str) != Some("mobile documents") {
                    return Err(Error::msg("~/Library holds other apps' private data (passwords, mail, messages); it is not readable. iCloud Drive (~/Library/Mobile Documents) is."));
                }
                // Windows: AppData is what ~/Library is on a Mac (browser passwords, mail, app keys); NTUSER.DAT
                // is the user's registry.
                #[cfg(windows)]
                if first == "appdata" || first.starts_with("ntuser.") || first == "ntuser.dat" {
                    return Err(Error::msg("~/AppData and the registry files hold other apps' private data (passwords, mail, keys); they are not readable"));
                }
                if HOME_DENIED.contains(&first.as_str()) {
                    return Err(Error::msg(format!("~/{first} holds keys or passwords; it is never readable")));
                }
            }
            rest
        } else {
            if self.system.iter().any(|s| starts_with_parts(&parts, s)) {
                return Err(Error::msg("that is a system folder; it is not readable"));
            }
            &parts
        };
        if below.iter().any(|c| c.starts_with('.')) {
            return Err(Error::msg("hidden files and folders (names starting with a dot) hold settings and keys; they are not readable"));
        }
        let secret: Vec<&str> = below.iter().map(String::as_str).filter(|c| secret_name(c)).collect();
        if !secret.is_empty() {
            return Err(Error::msg(secret_message(&secret, false)));
        }
        if let Some(inner) = inner {
            for c in inner.split(['/', '\\']).filter(|c| !c.is_empty()) {
                if c.starts_with('.') {
                    return Err(Error::msg("that file inside the zip looks like a key, password or settings file; it is not readable"));
                }
                if secret_name(c) {
                    return Err(Error::msg(secret_message(&[c], true)));
                }
            }
        }
        Ok(())
    }

    /// `check`, plus: a folder approval must not be wider than one folder below home ("/", the home folder
    /// and anything above it, or a top-level system folder like /Volumes are refused).
    pub fn check_grant(&self, real: &Path, is_dir: bool) -> Result<()> {
        self.check(real, None)?;
        if is_dir {
            let parts = lower_parts(real);
            if parts.len() <= 1 || starts_with_parts(&self.home_parts, &parts) {
                return Err(Error::msg("that folder is too wide to allow; name a folder inside it"));
            }
        }
        Ok(())
    }
}

/// Windows-only rules on a REAL path: only local drives and network shares (as a mapped drive resolves), no
/// device paths, no stream names or device names, no system folders on any drive.
#[cfg(windows)]
fn windows_check(real: &Path, parts: &[String]) -> Result<()> {
    use std::path::Prefix;
    match real.components().next() {
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_) | Prefix::UNC(..) | Prefix::VerbatimUNC(..)) => {}
        _ => return Err(Error::msg("that is not a file or folder on a drive; it is not readable")),
    }
    for c in real.components() {
        if let Component::Normal(n) = c {
            if let Some(why) = crate::paths::windows_name_problem(&n.to_string_lossy()) {
                return Err(Error::msg(format!("not readable: {why}")));
            }
        }
    }
    if parts.first().is_some_and(|d| d.ends_with(':')) && parts.get(1).is_some_and(|t| WINDOWS_SYSTEM.contains(&t.as_str())) {
        return Err(Error::msg("that is a system folder; it is not readable"));
    }
    Ok(())
}

/// Control and direction-changing characters in a file name could make the card say something else.
fn clean_display(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}') { '?' } else { c })
        .collect()
}

/// The path the model named, made absolute: "~/x", "/abs/x", or "x" relative to home. No variables expanded.
fn absolute(raw: &str, home: &Path) -> Result<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > MAX_RAW_LEN || raw.contains('\0') {
        return Err(Error::msg("bad path"));
    }
    if raw == "~" {
        return Ok(home.to_path_buf());
    }
    #[cfg(windows)]
    let tilde = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\"));
    #[cfg(not(windows))]
    let tilde = raw.strip_prefix("~/");
    if let Some(rest) = tilde {
        #[cfg(windows)]
        let rest = rest.trim_start_matches(['/', '\\']);
        #[cfg(not(windows))]
        let rest = rest.trim_start_matches('/');
        return Ok(home.join(rest));
    }
    if raw.starts_with('~') {
        return Err(Error::msg("only your own home folder (~/…) can be named"));
    }
    let p = Path::new(raw);
    // Windows: a network path is contacted (with the user's sign-in) the moment it is looked at, and a device
    // path opens a device; "C:x" means "x in the current folder of drive C". All refused before any file call.
    if crate::paths::remote_or_device_path(p) {
        return Err(Error::msg("network and device paths can't be named; copy the file to your computer, or map the share to a drive letter"));
    }
    #[cfg(windows)]
    {
        if matches!(p.components().next(), Some(Component::Prefix(_))) && !p.is_absolute() {
            return Err(Error::msg("name the full path (C:\\…)"));
        }
        for c in p.components() {
            if let Component::Normal(n) = c {
                if let Some(why) = crate::paths::windows_name_problem(&n.to_string_lossy()) {
                    return Err(Error::msg(why));
                }
            }
        }
    }
    Ok(if p.is_absolute() { p.to_path_buf() } else { home.join(p) })
}

/// Resolves a path the model named outside the project: "~/Downloads/x.zip", "/Users/me/x.pdf",
/// "Downloads/x.zip" (relative to home), or "~/Downloads/x.zip/inner/file.txt" (a file inside a zip). The path
/// must exist; symlinks are followed and the real location is returned. This does NOT judge the path: call
/// `Policy::check` (or use `resolve_checked`) before showing a card.
pub fn resolve(raw: &str, home: &Path) -> Result<Target> {
    let home = std::fs::canonicalize(home).map_err(|_| Error::msg("the home folder is not available"))?;
    let shorten = |real: &Path| {
        let s = match real.strip_prefix(&home) {
            Ok(r) if r.as_os_str().is_empty() => "~".to_string(),
            Ok(r) => format!("~/{}", r.to_string_lossy()),
            Err(_) => real.to_string_lossy().into_owned(),
        };
        // Windows: "~/Downloads/x.zip" and "D:\\Work\\x.zip", without the \\?\ of a real path.
        #[cfg(windows)]
        let s = if s.starts_with('~') { s.replace('\\', "/") } else { crate::paths::plain_windows_path(Path::new(&s)).to_string_lossy().into_owned() };
        clean_display(&s)
    };
    if let Some((zip, inner)) = crate::docs::zip_split(raw.trim()) {
        if let Ok(real) = crate::paths::real_path(&absolute(zip, &home)?) {
            if real.is_file() {
                let inner = inner.to_string();
                return Ok(Target { display: shorten(&real), real, inner: Some(inner), is_dir: false });
            }
        }
    }
    let abs = absolute(raw, &home)?;
    crate::paths::check_links(&abs).map_err(|e| Error::msg(format!("{}: {e}", clean_display(raw.trim()))))?;
    let real = std::fs::canonicalize(&abs).map_err(|_| Error::msg(format!("{} does not exist", clean_display(raw.trim()))))?;
    let meta = std::fs::metadata(&real)?;
    if !meta.is_dir() && !meta.is_file() {
        return Err(Error::msg("that is not a file or folder"));
    }
    Ok(Target { display: shorten(&real), is_dir: meta.is_dir(), real, inner: None })
}

/// `resolve`, then the deny policy (including the width rule for folders): what to call before showing a card.
pub fn resolve_checked(raw: &str, policy: &Policy) -> Result<Target> {
    let t = resolve(raw, policy.home())?;
    policy.check(&t.real, t.inner.as_deref())?;
    policy.check_grant(&t.real, t.is_dir)?;
    Ok(t)
}

/// The approval card's one line.
pub fn card_text(t: &Target) -> String {
    if t.is_dir {
        return format!("Read the folder {} (and everything in it)", t.display);
    }
    let size = std::fs::metadata(&t.real).map(|m| human(m.len())).unwrap_or_else(|_| "size unknown".into());
    match &t.inner {
        Some(inner) => format!("Read {} inside {} ({size}; allows the whole zip)", clean_display(inner), t.display),
        None => format!("Read {} ({size})", t.display),
    }
}

fn human(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else if n < 1024 * 1024 * 1024 {
        format!("{:.1} MB", n as f64 / 1048576.0)
    } else {
        format!("{:.1} GB", n as f64 / 1073741824.0)
    }
}

/// Approvals per chat, in memory only. Cheap to clone; clones share the same approvals.
#[derive(Debug, Clone)]
pub struct Grants {
    policy: Arc<Policy>,
    by_chat: Arc<Mutex<HashMap<String, Vec<PathBuf>>>>,
}

impl Grants {
    pub fn new(policy: Policy) -> Grants {
        Grants { policy: Arc::new(policy), by_chat: Arc::new(Mutex::new(HashMap::new())) }
    }

    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    /// True when this chat approved `real` (a real path, as in `Target::real`), or a folder holding it, AND the
    /// deny policy still allows it. Folder cover is by whole path components: "/a/Down" does not cover
    /// "/a/Downloads2".
    pub fn allows(&self, chat_id: &str, real: &Path) -> bool {
        if self.policy.check(real, None).is_err() {
            return false;
        }
        let map = self.by_chat.lock().unwrap_or_else(|e| e.into_inner());
        map.get(chat_id).is_some_and(|v| v.iter().any(|g| real == g || real.starts_with(g)))
    }

    /// Records the user's approval of `real` for this chat. The path is judged again here.
    pub fn grant(&self, chat_id: &str, real: &Path) -> Result<()> {
        let canon = crate::paths::real_path(real).map_err(|_| Error::msg("that file or folder is gone"))?;
        if canon != real {
            return Err(Error::msg("that path changed since it was shown; ask again"));
        }
        self.policy.check_grant(&canon, canon.is_dir())?;
        let mut map = self.by_chat.lock().unwrap_or_else(|e| e.into_inner());
        let v = map.entry(chat_id.to_string()).or_default();
        if !v.contains(&canon) {
            if v.len() >= MAX_GRANTS_PER_CHAT {
                v.remove(0);
            }
            v.push(canon);
        }
        Ok(())
    }

    /// Drops every approval of a chat (chat deleted, or the app wants a clean slate).
    pub fn forget_chat(&self, chat_id: &str) {
        self.by_chat.lock().unwrap_or_else(|e| e.into_inner()).remove(chat_id);
    }
}

/// The target is still where it was approved, and still allowed.
fn recheck(t: &Target, policy: &Policy) -> Result<()> {
    let now = crate::paths::real_path(&t.real).map_err(|_| Error::msg(format!("{} is gone", t.display)))?;
    if now != t.real {
        return Err(Error::msg("that path changed since it was approved; ask again"));
    }
    policy.check(&t.real, t.inner.as_deref())
}

/// Largest plain text file read (same as a project read).
const MAX_TEXT_FILE: u64 = 4 * 1024 * 1024;

/// An approved file, opened without following a link (or, on Windows, a junction) at its last step, checked to
/// be a regular file whose real location is still the approved one and still allowed. Reading from this handle
/// cannot be redirected by swapping the path for a link after the check.
fn open_checked(t: &Target, policy: &Policy) -> Result<std::fs::File> {
    let changed = || Error::msg("that path changed since it was approved; ask again");
    // Unix: O_NONBLOCK too, so opening a pipe does not hang; it is refused just below.
    let f = crate::paths::open_read_nofollow(&t.real)
        .map_err(|e| if crate::paths::is_link_refusal(&e) { changed() } else { Error::msg(format!("{} could not be opened", t.display)) })?;
    if !f.metadata()?.is_file() {
        return Err(Error::msg("that is not a regular file"));
    }
    let now = crate::paths::opened_path(&f).ok_or_else(changed)?;
    if now != t.real {
        return Err(changed());
    }
    policy.check(&now, t.inner.as_deref())?;
    Ok(f)
}

/// The path still names the very file that is open (same disk and file number, not a link).
fn same_file(f: &std::fs::File, t: &Target) -> Result<()> {
    if crate::paths::path_is_open_file(f, &t.real) {
        Ok(())
    } else {
        Err(Error::msg("that path changed while it was being read; ask again"))
    }
}

/// Readers that only take a path (zips, and scanned PDF pages read as pictures) run right after the open file was
/// checked, and the path is checked to still name that file afterwards. A swap to another file and back again
/// within the read itself is the one window left.
fn by_path<T>(f: &std::fs::File, t: &Target, read: impl FnOnce() -> Result<T>) -> Result<T> {
    same_file(f, t)?;
    let out = read()?;
    same_file(f, t)?;
    Ok(out)
}

/// The bytes of an open file, refused when larger than `max`.
fn read_capped(f: &std::fs::File, max: u64, too_big: impl FnOnce(u64) -> Error) -> Result<Vec<u8>> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    f.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(too_big(f.metadata().map(|m| m.len()).unwrap_or(max + 1)));
    }
    Ok(bytes)
}

/// The text of an approved file, read from the open handle: documents as their text, other files as text.
fn file_text(f: &std::fs::File, t: &Target) -> Result<String> {
    let name = t.real.to_string_lossy();
    if crate::docs::kind_of(&name).is_some() {
        let bytes = read_capped(f, crate::docs::MAX_BYTES, |_| Error::msg(format!("the document is larger than {} MB", crate::docs::MAX_BYTES >> 20)))?;
        let d = crate::docs::extract(&name, &bytes)?;
        if d.scanned_pages.is_empty() {
            if d.text.trim().is_empty() {
                return Err(Error::msg("the document has no text"));
            }
            return Ok(d.text);
        }
        // Scanned pages are read as pictures by a helper that opens the file by path.
        return by_path(f, t, || crate::docs::read_file_text(&t.real).map(|a| a.as_ref().clone()));
    }
    let bytes = read_capped(f, MAX_TEXT_FILE, |n| Error::msg(format!("file is {} — too big to read", human(n))))?;
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return Err(Error::msg("binary file"));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Reads an approved file (or a file inside an approved zip) as numbered lines, in the same form as a project
/// read. Blocking.
pub fn read(t: &Target, policy: &Policy, start_line: i64, max_lines: i64) -> Result<String> {
    recheck(t, policy)?;
    #[cfg(test)]
    tests::after_check();
    if t.is_dir {
        return Err(Error::msg("it is a folder; list it instead"));
    }
    let f = open_checked(t, policy)?;
    let (label, text) = match &t.inner {
        Some(inner) => (format!("{}/{}", t.display, clean_display(inner)), by_path(&f, t, || crate::docs::zip_read(&t.real, inner))?),
        None => (t.display.clone(), file_text(&f, t)?),
    };
    Ok(numbered(&label, &text, start_line, max_lines))
}

fn numbered(label: &str, text: &str, start: i64, max_lines: i64) -> String {
    let total = text.lines().count();
    if total == 0 {
        return format!("{label} is empty");
    }
    let start = (start.max(1) as usize).min(total);
    let max_lines = max_lines.clamp(1, 2000) as usize;
    let mut out = String::new();
    let mut last = start - 1;
    for (i, line) in text.lines().enumerate().skip(start - 1).take(max_lines) {
        let piece = format!("{}| {}\n", i + 1, line);
        if out.len() + piece.len() > READ_MAX_CHARS {
            break;
        }
        out.push_str(&piece);
        last = i + 1;
    }
    let mut model = format!("{label} — {total} lines\n{out}");
    if last < total {
        model.push_str(&format!("[showing lines {start}-{last} of {total}; read again with start_line={} for more]", last + 1));
    }
    model
}

/// Lists an approved folder (names and sizes, up to `depth` levels, at most 3) or an approved zip. Links are
/// never followed into folders; entries the deny policy refuses are named but marked as not readable. Blocking.
pub fn list(t: &Target, policy: &Policy, depth: i64) -> Result<String> {
    recheck(t, policy)?;
    if !t.is_dir {
        if t.inner.is_some() {
            return Err(Error::msg("that is a file inside a zip; read it instead"));
        }
        if !t.real.to_string_lossy().to_ascii_lowercase().ends_with(".zip") {
            return Err(Error::msg("it is a file; read it instead"));
        }
        let f = open_checked(t, policy)?;
        let (files, total) = by_path(&f, t, || crate::docs::zip_list(&t.real))?;
        let mut text = format!("{} — a zip with {} files. Read one as \"{}/<name>\".\n", t.display, files.len(), t.display);
        for (name, size) in files.iter().take(MAX_LIST_ENTRIES) {
            let mark = if policy.check(&t.real, Some(name)).is_err() { " (not readable: private)" } else { "" };
            text.push_str(&format!("{}  ({}){mark}\n", clean_display(name), human(*size)));
        }
        if total > files.len().min(MAX_LIST_ENTRIES) {
            text.push_str(&format!("[only the first {} of {total} entries are listed]\n", files.len().min(MAX_LIST_ENTRIES)));
        }
        return Ok(text);
    }
    let depth = depth.clamp(1, MAX_LIST_DEPTH as i64) as usize;
    let mut lines = Vec::new();
    let mut stopped = false;
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    walk(&t.real, &t.real, policy, depth, &mut lines, &mut stopped, until);
    let mut text = format!("{}/\n", t.display);
    if lines.is_empty() {
        text.push_str("(empty)\n");
    }
    for l in &lines {
        text.push_str(l);
        text.push('\n');
    }
    if stopped {
        text.push_str(&format!("[listing stopped at {MAX_LIST_ENTRIES} entries or 10 seconds; list a sub-folder]\n"));
    }
    Ok(text)
}

fn walk(base: &Path, dir: &Path, policy: &Policy, depth: usize, lines: &mut Vec<String>, stopped: &mut bool, until: std::time::Instant) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if *stopped {
            return;
        }
        if lines.len() >= MAX_LIST_ENTRIES || std::time::Instant::now() > until {
            *stopped = true;
            return;
        }
        let rel = clean_display(&p.strip_prefix(base).unwrap_or(&p).to_string_lossy());
        let Ok(lmeta) = std::fs::symlink_metadata(&p) else { continue };
        if policy.check(&p, None).is_err() {
            lines.push(format!("{rel} (not readable: private)"));
            continue;
        }
        if lmeta.file_type().is_symlink() {
            // Shown, never followed: its target must itself be inside the folder and allowed.
            let note = match crate::paths::real_path(&p) {
                Ok(real) if real.starts_with(base) && policy.check(&real, None).is_ok() => match std::fs::metadata(&real) {
                    Ok(m) if m.is_dir() => "(link to a folder)".to_string(),
                    Ok(m) => format!("({}, link)", human(m.len())),
                    Err(_) => "(broken link)".into(),
                },
                Ok(_) => "(not readable: links outside the folder or to a private place)".into(),
                Err(_) => "(broken link)".into(),
            };
            lines.push(format!("{rel} {note}"));
        } else if lmeta.is_dir() {
            lines.push(format!("{rel}/"));
            if depth > 1 {
                walk(base, &p, policy, depth - 1, lines, stopped, until);
            }
        } else {
            lines.push(format!("{rel} ({})", human(lmeta.len())));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write as _;

    thread_local! {
        static HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    }

    /// Runs once, between the path re-check and the open: lets a test swap the file in that window.
    pub(super) fn after_check() {
        if let Some(f) = HOOK.with(|h| h.borrow_mut().take()) {
            f();
        }
    }

    struct Fake {
        _dir: tempfile::TempDir,
        home: PathBuf,
        policy: Policy,
    }

    /// A fake home: Downloads with files and a zip, private folders, and PhDeskAI's data under ~/Library.
    fn fake() -> Fake {
        let dir = tempfile::Builder::new().prefix("phdeskai-outside").tempdir().unwrap();
        let home = fs::canonicalize(dir.path()).unwrap().join("home");
        fs::create_dir_all(home.join("Downloads/client-files/sub")).unwrap();
        fs::create_dir_all(home.join("Downloads2")).unwrap();
        fs::create_dir_all(home.join(".ssh")).unwrap();
        fs::create_dir_all(home.join("Library/Application Support/PhDeskAI")).unwrap();
        fs::create_dir_all(home.join("Library/Mobile Documents/com~apple~CloudDocs")).unwrap();
        fs::write(home.join(".ssh/id_rsa"), "PRIVATE KEY").unwrap();
        fs::write(home.join(".zshrc"), "export X=1").unwrap();
        fs::write(home.join("Downloads/notes.txt"), "one\ntwo\nthree\n").unwrap();
        fs::write(home.join("Downloads/other.txt"), "sibling").unwrap();
        fs::write(home.join("Downloads/client-files/a.txt"), "alpha").unwrap();
        fs::write(home.join("Downloads/client-files/sub/b.txt"), "beta").unwrap();
        fs::write(home.join("Downloads/client-files/.env"), "KEY=1").unwrap();
        fs::write(home.join("Downloads2/x.txt"), "x").unwrap();
        fs::write(home.join("Library/Mobile Documents/com~apple~CloudDocs/doc.txt"), "icloud").unwrap();
        fs::write(home.join("Library/Application Support/PhDeskAI/settings.json"), "{}").unwrap();
        let mut z = zip::ZipWriter::new(fs::File::create(home.join("Downloads/test.zip")).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("inner/readme.txt", o).unwrap();
        z.write_all(b"hello from the zip\nline 2\n").unwrap();
        z.start_file("inner/.env", o).unwrap();
        z.write_all(b"TOKEN=x").unwrap();
        z.finish().unwrap();
        let policy = Policy::new(&home, &[home.join("Library/Application Support/PhDeskAI")]).unwrap();
        Fake { _dir: dir, home, policy }
    }

    fn denied(f: &Fake, raw: &str) -> bool {
        resolve_checked(raw, &f.policy).is_err()
    }

    #[test]
    fn accepted_forms_resolve() {
        let f = fake();
        let a = resolve("~/Downloads/notes.txt", &f.home).unwrap();
        assert_eq!(a.real, f.home.join("Downloads/notes.txt"));
        assert_eq!(a.display, "~/Downloads/notes.txt");
        assert!(!a.is_dir && a.inner.is_none());
        let b = resolve(f.home.join("Downloads/notes.txt").to_str().unwrap(), &f.home).unwrap();
        assert_eq!(b, a);
        let c = resolve("Downloads/notes.txt", &f.home).unwrap();
        assert_eq!(c, a);
        let d = resolve("~/Downloads/client-files", &f.home).unwrap();
        assert!(d.is_dir);
        let z = resolve("~/Downloads/test.zip/inner/readme.txt", &f.home).unwrap();
        assert_eq!(z.real, f.home.join("Downloads/test.zip"));
        assert_eq!(z.inner.as_deref(), Some("inner/readme.txt"));
        assert!(resolve("~/Downloads/missing.zip/inner/readme.txt", &f.home).is_err());
        assert!(resolve("~/Downloads/nope.txt", &f.home).is_err());
        assert!(resolve("~root/x", &f.home).is_err());
        assert!(resolve("", &f.home).is_err());
        assert!(resolve("a\0b", &f.home).is_err());
        assert!(resolve_checked("~/Downloads/notes.txt", &f.policy).is_ok());
        assert!(resolve_checked("~/Library/Mobile Documents/com~apple~CloudDocs/doc.txt", &f.policy).is_ok());
        assert!(resolve_checked("~/Downloads/client-files", &f.policy).is_ok());
    }

    #[test]
    fn deny_rules() {
        let f = fake();
        for raw in [
            "~/.ssh/id_rsa",
            "~/.ssh",
            "~/.zshrc",
            "Downloads/../.ssh/id_rsa",
            "~/Downloads/client-files/.env",
            "~/Library",
            "~/Library/Application Support/PhDeskAI/settings.json",
            "/etc/hosts",
            "/private/etc/hosts",
            "/usr/bin/true",
            "/System",
            "/dev/null",
        ] {
            assert!(denied(&f, raw), "{raw} should be refused");
        }
        // The extra denied root is refused even where the home rules would allow it.
        let elsewhere = f.home.join("Downloads/client-files");
        let p = Policy::new(&f.home, &[elsewhere.clone()]).unwrap();
        assert!(p.check(&elsewhere.join("a.txt"), None).is_err());
        // Secret-looking names anywhere.
        for name in ["server.pem", "x.KEY", "cert.p12", "a.pfx", "id_rsa.pub", "id_ed25519", "login.keychain-db", "db.kdbx", "credentials.json", "my-Secrets.txt", ".env.local"] {
            assert!(f.policy.check(&f.home.join("Downloads").join(name), None).is_err(), "{name}");
        }
        assert!(f.policy.check(&f.home.join("Downloads/notes.txt"), None).is_ok());
        // Inside a zip too.
        assert!(f.policy.check(&f.home.join("Downloads/test.zip"), Some("inner/.env")).is_err());
        assert!(f.policy.check(&f.home.join("Downloads/test.zip"), Some("a/server.key")).is_err());
        assert!(denied(&f, "~/Downloads/test.zip/inner/.env"));
        // Volumes: hidden folders on other disks.
        assert!(f.policy.check(Path::new("/Volumes/Disk/.Trashes/x"), None).is_err());
        #[cfg(unix)]
        assert!(f.policy.check(Path::new("/Volumes/Disk/photos/x.jpg"), None).is_ok());
    }

    #[test]
    fn case_tricks_are_refused() {
        let f = fake();
        // On the Mac's disk "~/.SSH" opens ~/.ssh; on a case-sensitive disk it may not exist, so judge the path.
        assert!(f.policy.check(&f.home.join(".SSH/ID_RSA"), None).is_err());
        assert!(f.policy.check(&f.home.join("LIBRARY/Keychains/login.keychain-db"), None).is_err());
        assert!(f.policy.check(&f.home.join("library/application support/x"), None).is_err());
        assert!(f.policy.check(&f.home.join("Library/MOBILE DOCUMENTS/x.txt"), None).is_ok());
        assert!(f.policy.check(Path::new("/ETC/hosts"), None).is_err());
        assert!(f.policy.check(Path::new("/PRIVATE/VAR/db/x"), None).is_err());
        let upper_home = PathBuf::from(f.home.to_string_lossy().to_uppercase());
        assert!(f.policy.check(&upper_home.join(".ssh/id_rsa"), None).is_err());
        assert!(f.policy.check(&f.home.join("Library/Application Support/phdeskai/settings.json"), None).is_err());
        if resolve("~/.SSH/id_rsa", &f.home).is_ok() {
            assert!(denied(&f, "~/.SSH/id_rsa"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlink_to_secret_inside_granted_folder_is_refused() {
        let f = fake();
        let folder = f.home.join("Downloads/client-files");
        std::os::unix::fs::symlink(f.home.join(".ssh/id_rsa"), folder.join("innocent.txt")).unwrap();
        std::os::unix::fs::symlink(f.home.join(".ssh"), folder.join("keys")).unwrap();
        let g = Grants::new(f.policy.clone());
        g.grant("c1", &folder).unwrap();
        // The link resolves to the real secret, which the policy refuses, so neither the card nor the read happens.
        assert!(denied(&f, "~/Downloads/client-files/innocent.txt"));
        assert!(denied(&f, "~/Downloads/client-files/keys/id_rsa"));
        let real = resolve("~/Downloads/client-files/innocent.txt", &f.home).unwrap().real;
        assert!(!g.allows("c1", &real));
        // A hand-made target pointing through the link is caught by the re-check at read time.
        let forged = Target { real: folder.join("innocent.txt"), inner: None, is_dir: false, display: "x".into() };
        assert!(read(&forged, &f.policy, 1, 10).is_err());
        // The listing names the links but does not follow them.
        let t = resolve_checked("~/Downloads/client-files", &f.policy).unwrap();
        let text = list(&t, &f.policy, 3).unwrap();
        assert!(text.contains("innocent.txt (not readable"), "{text}");
        assert!(text.contains("keys (not readable"), "{text}");
        assert!(text.contains(".env (not readable: private)"), "{text}");
        assert!(text.contains("sub/b.txt"), "{text}");
        assert!(!text.contains("id_rsa"), "{text}");
    }

    #[test]
    fn grants_cover_exactly() {
        let f = fake();
        let g = Grants::new(f.policy.clone());
        let notes = f.home.join("Downloads/notes.txt");
        g.grant("c1", &notes).unwrap();
        assert!(g.allows("c1", &notes));
        // A granted file does not grant its siblings, its folder, or another chat.
        assert!(!g.allows("c1", &f.home.join("Downloads/other.txt")));
        assert!(!g.allows("c1", &f.home.join("Downloads")));
        assert!(!g.allows("c2", &notes));
        // A folder grant covers its insides by whole components only.
        let down = f.home.join("Downloads");
        g.grant("c3", &down).unwrap();
        assert!(g.allows("c3", &down.join("client-files/sub/b.txt")));
        assert!(!g.allows("c3", &f.home.join("Downloads2/x.txt")));
        // ...and stays subject to the deny policy.
        assert!(!g.allows("c3", &down.join("client-files/.env")));
        // "/home/Down" does not cover "/home/Downloads2".
        fs::create_dir_all(f.home.join("Down")).unwrap();
        g.grant("c4", &f.home.join("Down")).unwrap();
        assert!(!g.allows("c4", &f.home.join("Downloads2/x.txt")));
        assert!(!g.allows("c4", &f.home.join("Downloads/notes.txt")));
        // Clones share the approvals; forget_chat drops them.
        let g2 = g.clone();
        assert!(g2.allows("c1", &notes));
        g2.forget_chat("c1");
        assert!(!g.allows("c1", &notes));
        assert!(g.allows("c3", &down.join("notes.txt")));
    }

    #[test]
    fn too_wide_folders_are_refused() {
        let f = fake();
        let g = Grants::new(f.policy.clone());
        assert!(g.grant("c", &f.home).is_err());
        assert!(g.grant("c", Path::new("/")).is_err());
        assert!(g.grant("c", f.home.parent().unwrap()).is_err());
        assert!(denied(&f, "~"));
        assert!(denied(&f, "~/"));
        assert!(denied(&f, "/"));
        assert!(f.policy.check_grant(Path::new("/Volumes"), true).is_err());
        assert!(f.policy.check_grant(&f.home.join("Downloads"), true).is_ok());
        // Secrets can never be granted, even directly.
        assert!(g.grant("c", &f.home.join(".ssh/id_rsa")).is_err());
        assert!(g.grant("c", &f.home.join(".ssh")).is_err());
        // A path that is not the real one (here: through "..") is refused at grant time.
        assert!(g.grant("c", &f.home.join("Downloads/../Downloads/notes.txt")).is_err());
    }

    #[test]
    fn reads_files_zips_and_folders() {
        let f = fake();
        let t = resolve_checked("~/Downloads/notes.txt", &f.policy).unwrap();
        let text = read(&t, &f.policy, 1, 100).unwrap();
        assert_eq!(text, "~/Downloads/notes.txt — 3 lines\n1| one\n2| two\n3| three\n");
        let part = read(&t, &f.policy, 2, 1).unwrap();
        assert!(part.contains("2| two") && part.contains("start_line=3"), "{part}");
        let z = resolve_checked("~/Downloads/test.zip/inner/readme.txt", &f.policy).unwrap();
        let zt = read(&z, &f.policy, 1, 10).unwrap();
        assert!(zt.starts_with("~/Downloads/test.zip/inner/readme.txt — 2 lines\n1| hello from the zip"), "{zt}");
        let zl = list(&resolve_checked("~/Downloads/test.zip", &f.policy).unwrap(), &f.policy, 1).unwrap();
        assert!(zl.contains("inner/readme.txt") && zl.contains("inner/.env  (7 B) (not readable: private)"), "{zl}");
        let d = resolve_checked("~/Downloads/client-files", &f.policy).unwrap();
        assert!(read(&d, &f.policy, 1, 10).is_err());
        let shallow = list(&d, &f.policy, 1).unwrap();
        assert!(shallow.contains("a.txt (5 B)") && shallow.contains("sub/") && !shallow.contains("b.txt"), "{shallow}");
    }

    #[test]
    fn card_text_names_the_target() {
        let f = fake();
        let t = resolve_checked("~/Downloads/notes.txt", &f.policy).unwrap();
        assert_eq!(card_text(&t), "Read ~/Downloads/notes.txt (14 B)");
        let d = resolve_checked("~/Downloads/client-files", &f.policy).unwrap();
        assert_eq!(card_text(&d), "Read the folder ~/Downloads/client-files (and everything in it)");
        let z = resolve_checked("~/Downloads/test.zip/inner/readme.txt", &f.policy).unwrap();
        assert!(card_text(&z).starts_with("Read inner/readme.txt inside ~/Downloads/test.zip ("), "{}", card_text(&z));
        // A file name cannot inject a new line or reverse the text on the card.
        assert_eq!(clean_display("a\nb\u{202E}c"), "a?b?c");
    }

    #[test]
    fn more_secret_names_are_refused() {
        let f = fake();
        for name in [
            "passwords.txt", "My Passwd.csv", "passphrase.txt", "tokens.json", "api-token.txt", "access_token", "GitHubToken.txt",
            "auth.json", "google-oauth.json", "apikey.txt", "api_key.env", "api-key.yaml", "private_key.txt", "privatekey",
            "site.htpasswd", "pgpass", "_netrc", "wallet.dat", "work.ovpn", "old.kdb", "me.agekey", "recovery-codes.txt",
            "Recovery Codes.pdf", "seed phrase.txt", "mnemonic.txt", "mine.gpg", "pub.asc", "k.pgp", "talk.key",
        ] {
            assert!(f.policy.check(&f.home.join("Downloads").join(name), None).is_err(), "{name}");
            assert!(f.policy.check(&f.home.join("Downloads/test.zip"), Some(&format!("a/{name}"))).is_err(), "zip {name}");
        }
        for name in ["tokenizer.json", "detokenize.py", "authors.txt", "oauth-guide.pdf", "keyboard.txt", "seeds.txt", "code-review.md"] {
            assert!(f.policy.check(&f.home.join("Downloads").join(name), None).is_ok(), "{name}");
        }
        // A folder named like a secret hides what is in it too.
        assert!(f.policy.check(&f.home.join("Downloads/passwords/list.txt"), None).is_err());
        let e = f.policy.check(&f.home.join("Downloads/passwords.txt"), None).unwrap_err().to_string();
        assert!(e.contains("attach"), "{e}");
        let k = f.policy.check(&f.home.join("Downloads/talk.key"), None).unwrap_err().to_string();
        assert!(k.contains("Keynote"), "{k}");
    }

    #[cfg(unix)]
    #[test]
    fn swap_for_a_link_after_the_check_is_refused() {
        let f = fake();
        let notes = f.home.join("Downloads/notes.txt");
        let t = resolve_checked("~/Downloads/notes.txt", &f.policy).unwrap();
        let (n, secret) = (notes.clone(), f.home.join(".ssh/id_rsa"));
        HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                fs::remove_file(&n).unwrap();
                std::os::unix::fs::symlink(&secret, &n).unwrap();
            }))
        });
        let r = read(&t, &f.policy, 1, 10);
        assert!(r.as_ref().is_err_and(|e| !e.to_string().contains("PRIVATE")), "{r:?}");
        // The same for a zip, swapped for a link to a zip in a private folder.
        let zip = f.home.join("Downloads/test.zip");
        fs::copy(&zip, f.home.join(".ssh/keys.zip")).unwrap();
        let z = resolve_checked("~/Downloads/test.zip/inner/readme.txt", &f.policy).unwrap();
        let (zp, private) = (zip.clone(), f.home.join(".ssh/keys.zip"));
        HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                fs::remove_file(&zp).unwrap();
                std::os::unix::fs::symlink(&private, &zp).unwrap();
            }))
        });
        assert!(read(&z, &f.policy, 1, 10).is_err());
    }

    #[test]
    fn reads_documents_from_the_open_file() {
        let f = fake();
        let path = f.home.join("Downloads/brief.rtf");
        fs::write(&path, r"{\rtf1\ansi Hello client brief\par Second line\par}").unwrap();
        let t = resolve_checked("~/Downloads/brief.rtf", &f.policy).unwrap();
        let text = read(&t, &f.policy, 1, 10).unwrap();
        assert!(text.starts_with("~/Downloads/brief.rtf — ") && text.contains("Hello client brief"), "{text}");
    }

    #[cfg(windows)]
    #[test]
    fn windows_rules() {
        let f = fake();
        fs::create_dir_all(f.home.join("AppData/Roaming/App")).unwrap();
        fs::write(f.home.join("AppData/Roaming/App/x.txt"), "x").unwrap();
        fs::write(f.home.join("NTUSER.DAT"), "x").unwrap();
        for raw in [
            "~/AppData/Roaming/App/x.txt",
            "~\\AppData",
            "~/NTUSER.DAT",
            "C:\\Windows\\win.ini",
            "c:/windows/system32/drivers/etc/hosts",
            "C:\\ProgramData",
            "C:\\Program Files",
            "\\\\server\\share\\x.txt",
            "//server/share/x.txt",
            "\\\\?\\UNC\\server\\share\\x.txt",
            "\\\\.\\PhysicalDrive0",
            "\\\\?\\GLOBALROOT\\Device\\x",
            "C:x.txt",
            "~/Downloads/notes.txt:hidden",
            "~/Downloads/NUL",
            "~/Downloads/notes.txt.",
        ] {
            assert!(denied(&f, raw), "{raw} should be refused");
        }
        // Both separators after "~", any case, and the card shows "/" after "~".
        let a = resolve_checked("~\\Downloads\\notes.txt", &f.policy).unwrap();
        assert_eq!(a.display, "~/Downloads/notes.txt");
        assert!(resolve_checked("~/DOWNLOADS/Notes.TXT", &f.policy).is_ok());
        // Another drive's "Users\<name>" is not the home folder.
        let other = PathBuf::from(format!("Z:{}", crate::paths::plain_windows_path(&f.home).to_string_lossy().get(2..).unwrap()));
        assert!(lower_parts(&other) != lower_parts(&f.home));
        // A junction inside an approved folder that leads to a private folder is not read.
        let folder = f.home.join("Downloads/client-files");
        let o = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(folder.join("keys")).arg(f.home.join(".ssh")).output().unwrap();
        assert!(o.status.success());
        let g = Grants::new(f.policy.clone());
        g.grant("c", &folder).unwrap();
        assert!(denied(&f, "~/Downloads/client-files/keys/id_rsa"));
        let listing = list(&resolve_checked("~/Downloads/client-files", &f.policy).unwrap(), &f.policy, 2).unwrap();
        assert!(!listing.contains("id_rsa"), "{listing}");
    }
}
