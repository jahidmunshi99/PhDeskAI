//! Unpacking a zip onto disk, safely.
//!
//! `plan` reads only the zip's directory and decides what would be written (and what is left out, with a
//! reason) so the approval card can show it. `extract` writes the planned files into a brand-new folder
//! named after the zip inside the chosen folder. Everything in the zip is treated as hostile: names are
//! checked component by component, links/devices/encrypted entries are never written, real unpacked sizes are
//! counted while streaming (declared sizes can lie), and on any failure or cancel only what this run created
//! is removed.

use crate::{Error, Result};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

/// One file that would be written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanFile {
    /// The name as stored in the zip.
    pub name: String,
    /// Where it goes, relative to the new folder.
    pub rel: PathBuf,
    /// Unpacked size the zip declares (checked again while unpacking).
    pub size: u64,
}

/// What `extract` would do with a zip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub files: Vec<PlanFile>,
    pub total_bytes: u64,
    /// (name, reason) for every entry that will not be written.
    pub skipped: Vec<(String, String)>,
    /// SHA-256 and length of the whole zip file as it was checked: `extract` refuses a zip that differs.
    zip_sha256: [u8; 32],
    zip_len: u64,
}

/// What `extract` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// The new folder that holds the files.
    pub folder: PathBuf,
    pub files: usize,
    pub bytes: u64,
    pub skipped: Vec<(String, String)>,
}

const MAX_FILES: usize = 5_000;
const MAX_TOTAL: u64 = 1 << 30;
const MAX_FILE: u64 = 256 << 20;
/// Entries of any kind (folders and skipped ones too); only bounds the work of reading the directory.
const MAX_ENTRIES: usize = 100_000;
/// The zip file itself.
const MAX_ZIP_BYTES: u64 = 4 << 30;
const MAX_COMPONENT: usize = 240;
const MAX_PATH: usize = 1000;
const MAX_DEPTH: usize = 64;

#[derive(Clone, Copy)]
struct Limits {
    files: usize,
    total: u64,
    file: u64,
}

const LIMITS: Limits = Limits { files: MAX_FILES, total: MAX_TOTAL, file: MAX_FILE };

/// Reads the zip's directory (nothing is unpacked) and returns what would be written.
/// Over any cap → an error, never a partial plan.
pub fn plan(zip: &Path) -> Result<Plan> {
    let (z, sum, len, _) = open_zip(zip)?;
    plan_archive(&z, sum, len, &LIMITS).map(|(p, _)| p)
}

/// Unpacks `zip` into a new folder inside `dest` ("<zip name>", or "<zip name> 2", …). `plan` must be the
/// plan the user approved; the zip is checked again and must still match it. `cancel` is polled often;
/// `progress(done, total)` reports unpacked bytes. On a cap breach, cancel or error the new folder is removed
/// (only what this run created) and an error is returned. An absolute `dest` must be the folder's real
/// (canonical) path, as the caller checked it; if it no longer resolves to itself the call is refused.
pub fn extract(
    zip: &Path,
    dest: &Path,
    plan: &Plan,
    cancel: &dyn Fn() -> bool,
    progress: &dyn Fn(u64, u64),
) -> Result<Report> {
    extract_with(zip, dest, plan, cancel, progress, &LIMITS)
}

/// A short text for the approval card: counts, size, the first names and everything left out.
pub fn summary(plan: &Plan) -> String {
    const SHOW: usize = 12;
    const SHOW_SKIPPED: usize = 20;
    let n = plan.files.len();
    let mut out = format!(
        "{} file{}, {} unpacked",
        n,
        if n == 1 { "" } else { "s" },
        human_size(plan.total_bytes)
    );
    if !plan.skipped.is_empty() {
        out.push_str(&format!(", {} left out", plan.skipped.len()));
    }
    out.push('\n');
    for f in plan.files.iter().take(SHOW) {
        out.push_str(&format!("  {}  ({})\n", display_name(&f.rel.to_string_lossy()), human_size(f.size)));
    }
    if n > SHOW {
        out.push_str(&format!("  …and {} more\n", n - SHOW));
    }
    if !plan.skipped.is_empty() {
        out.push_str("Left out:\n");
        for (name, why) in plan.skipped.iter().take(SHOW_SKIPPED) {
            out.push_str(&format!("  {}: {}\n", display_name(name), why));
        }
        if plan.skipped.len() > SHOW_SKIPPED {
            out.push_str(&format!("  …and {} more\n", plan.skipped.len() - SHOW_SKIPPED));
        }
    }
    out
}

fn human_size(b: u64) -> String {
    if b < 1024 {
        format!("{b} bytes")
    } else if b < 1 << 20 {
        format!("{:.1} KB", b as f64 / 1024.0)
    } else if b < 1 << 30 {
        format!("{:.1} MB", b as f64 / (1u64 << 20) as f64)
    } else {
        format!("{:.2} GB", b as f64 / (1u64 << 30) as f64)
    }
}

/// Names from the zip shown to the user: hidden/control characters become "?" and long names are cut,
/// so a crafted name can't fake lines or reverse text on the approval card.
fn display_name(s: &str) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i >= 200 {
            out.push('…');
            break;
        }
        out.push(if is_hidden_char(c) { '?' } else { c });
    }
    out
}

fn is_hidden_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}')
}

type Archive = zip::ZipArchive<std::io::BufReader<fs::File>>;

/// Opens the zip once, hashes that open file, and reads the archive from the same handle, so the
/// fingerprint always describes the bytes that are unpacked (a file swapped at the path later is not read).
/// Also returns a second handle to the same open file, to hash it again after unpacking.
fn open_zip(zip: &Path) -> Result<(Archive, [u8; 32], u64, fs::File)> {
    use std::io::{Seek, SeekFrom};
    crate::paths::check_links(zip).map_err(|e| Error::msg(format!("the zip file: {e}")))?;
    let mut f = fs::File::open(zip).map_err(|_| Error::msg("the zip file can't be opened"))?;
    let meta = f.metadata()?;
    if !meta.is_file() {
        return Err(Error::msg("that is not a zip file"));
    }
    if meta.len() > MAX_ZIP_BYTES {
        return Err(Error::msg("the zip file is larger than 4 GB"));
    }
    let (sum, len) = hash_file(&mut f)?;
    let again = f.try_clone()?;
    f.seek(SeekFrom::Start(0))?;
    let z = zip::ZipArchive::new(std::io::BufReader::new(f)).map_err(|_| Error::msg("the zip file is damaged or not a zip"))?;
    Ok((z, sum, len, again))
}

/// SHA-256 and length of an open file, read from its start.
fn hash_file(f: &mut fs::File) -> Result<([u8; 32], u64)> {
    use sha2::{Digest, Sha256};
    use std::io::{Seek, SeekFrom};
    f.seek(SeekFrom::Start(0))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut len: u64 = 0;
    loop {
        let n = match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(Error::msg("the zip file can't be read")),
        };
        len += n as u64;
        if len > MAX_ZIP_BYTES {
            return Err(Error::msg("the zip file is larger than 4 GB"));
        }
        h.update(&buf[..n]);
    }
    Ok((h.finalize().into(), len))
}

/// Checks one stored name and turns it into a safe relative path, or says why it is left out.
/// `Ok(None)` = a folder entry or Mac metadata: left out without mention.
fn sanitise(name: &str, raw: &[u8]) -> std::result::Result<Option<PathBuf>, &'static str> {
    if raw.contains(&0) || name.contains('\0') {
        return Err("the name contains hidden characters");
    }
    if name.chars().any(is_hidden_char) {
        return Err("the name contains hidden characters");
    }
    if name.contains('\\') {
        return Err("the name contains a backslash");
    }
    let b = name.as_bytes();
    if name.starts_with('/') || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') {
        return Err("the path is absolute");
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in name.split('/') {
        match part {
            "" | "." => continue,
            ".." => return Err("the path climbs out of the folder (..)"),
            p => {
                if p.len() > MAX_COMPONENT {
                    return Err("a part of the name is longer than 240 bytes");
                }
                // Windows: "a.txt:x" writes a hidden stream, "NUL"/"COM1" open devices, and a trailing dot or
                // space is dropped (so the file would land under another name).
                #[cfg(windows)]
                if let Some(why) = crate::paths::windows_name_problem(p) {
                    return Err(why);
                }
                parts.push(p);
            }
        }
    }
    if parts.is_empty() {
        return Ok(None);
    }
    if parts[0] == "__MACOSX" || *parts.last().unwrap_or(&"") == ".DS_Store" {
        return Ok(None);
    }
    if parts.len() > MAX_DEPTH {
        return Err("the path is nested too deeply");
    }
    let rel: PathBuf = parts.iter().collect();
    if rel.as_os_str().len() > MAX_PATH {
        return Err("the path is too long");
    }
    // Belt and braces: only plain names may remain.
    if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err("the path is not a plain relative path");
    }
    Ok(Some(rel))
}

const S_IFMT: u32 = 0o170000;
const S_IFREG: u32 = 0o100000;
const S_IFDIR: u32 = 0o040000;
const S_IFLNK: u32 = 0o120000;

#[cfg(test)]
fn plan_with(zip: &Path, lim: &Limits) -> Result<(Plan, Vec<usize>)> {
    let (z, sum, len, _) = open_zip(zip)?;
    plan_archive(&z, sum, len, lim)
}

fn plan_archive(z: &Archive, zip_sha256: [u8; 32], zip_len: u64, lim: &Limits) -> Result<(Plan, Vec<usize>)> {
    if z.len() > MAX_ENTRIES {
        return Err(Error::msg(format!("the zip has more than {MAX_ENTRIES} entries")));
    }
    let mut files = Vec::new();
    let mut idx = Vec::new();
    let mut skipped: Vec<(String, String)> = Vec::new();
    let mut total: u64 = 0;
    // Lower-cased destination → is it a folder? Used for case-insensitive collisions (macOS disks).
    let mut taken: HashMap<String, bool> = HashMap::new();
    // Lower-cased folder path → the spelling first used, so "Docs/a" and "docs/b" share one folder.
    let mut dir_case: HashMap<String, PathBuf> = HashMap::new();
    for i in 0..z.len() {
        let e = z.by_index_data(i).map_err(|_| Error::msg("the zip file is damaged"))?;
        let raw = e.name_raw().to_vec();
        let name = match e.name() {
            Ok(n) => n.into_owned(),
            Err(_) => {
                skipped.push((String::from_utf8_lossy(&raw).into_owned(), "the name can't be read".into()));
                continue;
            }
        };
        let mode = e.unix_mode();
        let kind = mode.map(|m| m & S_IFMT).unwrap_or(0);
        if e.is_dir() || kind == S_IFDIR {
            continue;
        }
        if kind == S_IFLNK {
            skipped.push((name, "it is a link".into()));
            continue;
        }
        if kind != 0 && kind != S_IFREG {
            skipped.push((name, "it is a device or special file".into()));
            continue;
        }
        if e.encrypted() {
            skipped.push((name, "it is password-protected".into()));
            continue;
        }
        if !matches!(e.compression(), zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated) {
            skipped.push((name, "it is packed with a method PhDeskAI can't unpack".into()));
            continue;
        }
        let rel = match sanitise(&name, &raw) {
            Ok(Some(r)) => r,
            Ok(None) => continue,
            Err(why) => {
                skipped.push((name, why.into()));
                continue;
            }
        };
        // Re-spell the folders the way they were first seen, then check for clashes.
        let parts: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        let mut fixed = PathBuf::new();
        let mut clash = None;
        for (k, p) in parts.iter().enumerate() {
            let candidate = fixed.join(p);
            let key = candidate.to_string_lossy().to_lowercase();
            let last = k + 1 == parts.len();
            if !last {
                if taken.get(&key) == Some(&false) {
                    clash = Some("a file in the zip has the same name as its folder");
                    break;
                }
                fixed = dir_case.get(&key).cloned().unwrap_or(candidate);
            } else {
                if taken.contains_key(&key) {
                    clash = Some("another file in the zip has the same name");
                    break;
                }
                fixed = candidate;
            }
        }
        if let Some(why) = clash {
            skipped.push((name, why.into()));
            continue;
        }
        let size = e.size();
        if size > lim.file {
            return Err(Error::msg(format!(
                "{} is {} unpacked; the limit is {} per file",
                display_name(&name),
                human_size(size),
                human_size(lim.file)
            )));
        }
        total = total.saturating_add(size);
        if total > lim.total {
            return Err(Error::msg(format!("the zip unpacks to more than {}", human_size(lim.total))));
        }
        if files.len() >= lim.files {
            return Err(Error::msg(format!("the zip has more than {} files", lim.files)));
        }
        // Register the folders and the file.
        let mut acc = PathBuf::new();
        let fixed_parts: Vec<_> = fixed.components().collect();
        for (k, c) in fixed_parts.iter().enumerate() {
            acc.push(c.as_os_str());
            let key = acc.to_string_lossy().to_lowercase();
            if k + 1 == fixed_parts.len() {
                taken.insert(key, false);
            } else {
                taken.insert(key.clone(), true);
                dir_case.entry(key).or_insert_with(|| acc.clone());
            }
        }
        files.push(PlanFile { name, rel: fixed, size });
        idx.push(i);
    }
    if z.has_duplicate_names() {
        skipped.push((
            "(several names)".into(),
            "the zip lists some names more than once; only one copy of each is used".into(),
        ));
    }
    Ok((Plan { files, total_bytes: total, skipped, zip_sha256, zip_len }, idx))
}

/// Picks a folder name from the zip's file name.
fn folder_stem(zip: &Path) -> String {
    let raw = zip.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let mut s: String = raw.chars().filter(|c| !is_hidden_char(*c) && *c != '/' && *c != '\\').collect();
    while s.len() > 200 {
        s.pop();
    }
    let s = s.trim().to_string();
    #[cfg(windows)]
    if crate::paths::windows_name_problem(&s).is_some() {
        return "zip".into();
    }
    if s.is_empty() || s == "." || s == ".." || s.starts_with('.') {
        "zip".into()
    } else {
        s
    }
}

/// The new folder and everything this run created in it. On Unix every folder and file is made and removed
/// relative to an open folder handle, one name at a time, never following a link, and each folder is checked
/// to still be the one this run made: a folder swapped for a link (or another folder) while unpacking is
/// never written through, and a failed run removes exactly what it created and nothing else.
#[cfg(unix)]
mod tree {
    use std::collections::HashMap;
    use std::ffi::{CString, OsStr, OsString};
    use std::fs;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    type Id = (u64, u64);

    fn cname(s: &OsStr) -> io::Result<CString> {
        CString::new(s.as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
    }

    fn check(r: libc::c_int) -> io::Result<()> {
        if r < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn open_dir_at(dir: RawFd, name: &CString) -> io::Result<OwnedFd> {
        let fd = unsafe {
            libc::openat(dir, name.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn id_of(fd: RawFd) -> io::Result<Id> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        check(unsafe { libc::fstat(fd, &mut st) })?;
        Ok((st.st_dev as u64, st.st_ino as u64))
    }

    fn id_at(dir: RawFd, name: &CString) -> io::Result<Id> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        check(unsafe { libc::fstatat(dir, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) })?;
        Ok((st.st_dev as u64, st.st_ino as u64))
    }

    fn chmod_fd(fd: RawFd, mode: u32) -> io::Result<()> {
        check(unsafe { libc::fchmod(fd, mode as libc::mode_t) })
    }

    pub struct Tree {
        path: PathBuf,
        dest: OwnedFd,
        root_name: CString,
        root: OwnedFd,
        root_id: Id,
        /// Folders this run made (relative to the new folder), in order, with their identity.
        dirs: Vec<(PathBuf, Id)>,
        dir_ids: HashMap<PathBuf, Id>,
        /// Files this run made: (parent folder, name, identity).
        files: Vec<(PathBuf, CString, Id)>,
        /// Open handles of the folders below the new folder that the last file went into.
        stack: Vec<(OsString, OwnedFd)>,
    }

    /// The real path of an open file or folder.
    #[cfg(target_os = "macos")]
    fn fd_path(fd: RawFd) -> Option<PathBuf> {
        let mut buf = vec![0u8; libc::PATH_MAX as usize + 1];
        // SAFETY: F_GETPATH writes at most PATH_MAX bytes plus a NUL into the buffer.
        if unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr()) } == -1 {
            return None;
        }
        let len = buf.iter().position(|&b| b == 0)?;
        Some(PathBuf::from(OsStr::from_bytes(&buf[..len])))
    }

    /// Linux: /proc/self/fd (a file deleted since it was opened gives None).
    #[cfg(not(target_os = "macos"))]
    fn fd_path(fd: RawFd) -> Option<PathBuf> {
        crate::paths::fd_link_path(fd)
    }

    /// Opens the destination folder `real` (its canonical path) and checks that the folder actually opened
    /// is the one at that path: a folder on the way swapped for a link after the path was checked is refused.
    pub fn open_dest(real: &Path) -> io::Result<OwnedFd> {
        let c = cname(real.as_os_str())?;
        let fd = unsafe {
            libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        if fd_path(fd.as_raw_fd()).as_deref() != Some(real) {
            return Err(io::Error::other("the destination folder changed"));
        }
        Ok(fd)
    }

    impl Tree {
        /// Makes the new folder `name` inside the open destination folder `dest_fd` (at path `dest`) and holds
        /// it open. AlreadyExists is passed through.
        pub fn create(dest_fd: &OwnedFd, dest: &Path, name: &str) -> io::Result<Tree> {
            let dest_fd = dest_fd.try_clone()?;
            let c = cname(OsStr::new(name))?;
            check(unsafe { libc::mkdirat(dest_fd.as_raw_fd(), c.as_ptr(), 0o700) })?;
            let root = match open_dir_at(dest_fd.as_raw_fd(), &c) {
                Ok(r) => r,
                Err(e) => {
                    // Only removes it if it is still an empty folder.
                    unsafe { libc::unlinkat(dest_fd.as_raw_fd(), c.as_ptr(), libc::AT_REMOVEDIR) };
                    return Err(e);
                }
            };
            let root_id = id_of(root.as_raw_fd())?;
            chmod_fd(root.as_raw_fd(), 0o755)?;
            Ok(Tree {
                path: dest.join(name),
                dest: dest_fd,
                root_name: c,
                root,
                root_id,
                dirs: Vec::new(),
                dir_ids: HashMap::new(),
                files: Vec::new(),
                stack: Vec::new(),
            })
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        fn top(&self) -> RawFd {
            self.stack.last().map(|(_, f)| f.as_raw_fd()).unwrap_or(self.root.as_raw_fd())
        }

        /// Opens the folder `parent` (relative to the new folder), one name at a time from held handles.
        /// With `create`, folders not made yet are made now; folders made earlier must still be the same ones.
        pub fn enter(&mut self, parent: &Path, create: bool) -> io::Result<()> {
            let parts: Vec<OsString> = parent.components().map(|c| c.as_os_str().to_os_string()).collect();
            let keep = self.stack.iter().zip(parts.iter()).take_while(|((a, _), b)| a == *b).count();
            self.stack.truncate(keep);
            let mut rel: PathBuf = parts[..keep].iter().collect();
            for p in &parts[keep..] {
                rel.push(p);
                let c = cname(p)?;
                let at = self.top();
                let fd = match self.dir_ids.get(&rel).copied() {
                    Some(want) => {
                        let fd = open_dir_at(at, &c)?;
                        if id_of(fd.as_raw_fd())? != want {
                            return Err(io::Error::other("folder changed"));
                        }
                        fd
                    }
                    None if create => {
                        check(unsafe { libc::mkdirat(at, c.as_ptr(), 0o700) })?;
                        let fd = open_dir_at(at, &c)?;
                        let id = id_of(fd.as_raw_fd())?;
                        self.dirs.push((rel.clone(), id));
                        self.dir_ids.insert(rel.clone(), id);
                        chmod_fd(fd.as_raw_fd(), 0o755)?;
                        fd
                    }
                    None => return Err(io::Error::other("folder not made by this run")),
                };
                self.stack.push((p.clone(), fd));
            }
            Ok(())
        }

        /// Creates a new file `name` in the folder last entered (never an existing file, never via a link).
        pub fn create_file(&mut self, parent: &Path, name: &OsStr) -> io::Result<fs::File> {
            let c = cname(name)?;
            let fd = unsafe {
                libc::openat(
                    self.top(),
                    c.as_ptr(),
                    libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    0o600 as libc::c_uint,
                )
            };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let f = unsafe { fs::File::from_raw_fd(fd) };
            let id = id_of(fd)?;
            self.files.push((parent.to_path_buf(), c, id));
            Ok(f)
        }

        /// Removes what this run made, newest first, through held handles; anything that is no longer the
        /// thing this run made (moved, replaced, reached through a link) is left alone.
        pub fn undo(&mut self) {
            self.stack.clear();
            let files = std::mem::take(&mut self.files);
            for (parent, name, id) in files.iter().rev() {
                if self.enter(parent, false).is_err() {
                    continue;
                }
                let at = self.top();
                if id_at(at, name).ok() == Some(*id) {
                    unsafe { libc::unlinkat(at, name.as_ptr(), 0) };
                }
            }
            let dirs = std::mem::take(&mut self.dirs);
            for (rel, id) in dirs.iter().rev() {
                let (Some(parent), Some(name)) = (rel.parent(), rel.file_name()) else { continue };
                self.stack.clear();
                if self.enter(parent, false).is_err() {
                    continue;
                }
                let Ok(c) = cname(name) else { continue };
                let at = self.top();
                if id_at(at, &c).ok() == Some(*id) {
                    unsafe { libc::unlinkat(at, c.as_ptr(), libc::AT_REMOVEDIR) };
                }
            }
            self.stack.clear();
            if id_at(self.dest.as_raw_fd(), &self.root_name).ok() == Some(self.root_id) {
                unsafe { libc::unlinkat(self.dest.as_raw_fd(), self.root_name.as_ptr(), libc::AT_REMOVEDIR) };
            }
        }
    }
}

/// Windows: every folder on the way is held open WITHOUT sharing delete access, so it cannot be renamed,
/// removed or replaced by a link/junction while this run works in it (Windows refuses to move a folder that
/// has such a handle open under it). Each folder and file is checked, through its own handle, to be exactly
/// where it was meant to be (GetFinalPathNameByHandleW), and a failed run deletes only the files and folders
/// whose identity (volume + file number) is still the one this run made.
#[cfg(windows)]
mod tree {
    use crate::paths::win::{self, Id};
    use std::collections::HashMap;
    use std::ffi::OsStr;
    use std::fs;
    use std::io;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
    };

    /// Opens the folder `p` itself (never through a link at its last step), held so it can't be moved or
    /// deleted, and checks it is a real folder whose real path is exactly `want`.
    fn hold_dir(p: &Path, want: &Path) -> io::Result<fs::File> {
        let f = fs::OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(p)?;
        if win::reparse_tag(&f)?.is_some() {
            return Err(io::Error::other("the folder is a link"));
        }
        if f.metadata()?.file_attributes() & FILE_ATTRIBUTE_DIRECTORY == 0 {
            return Err(io::Error::other("not a folder"));
        }
        if win::final_path(&f).as_deref() != Some(want) {
            return Err(io::Error::other("the folder changed"));
        }
        Ok(f)
    }

    fn id(f: &fs::File) -> io::Result<Id> {
        win::file_id(f).ok_or_else(|| io::Error::other("no file identity"))
    }

    pub fn open_dest(real: &Path) -> io::Result<fs::File> {
        hold_dir(real, real)
    }

    pub struct Tree {
        path: PathBuf,
        /// The destination folder, held for the whole run.
        _dest: fs::File,
        root: Option<fs::File>,
        root_id: Id,
        /// Folders this run made (relative to the new folder), in order, with their identity and held handle.
        dirs: Vec<(PathBuf, Id)>,
        held: HashMap<PathBuf, fs::File>,
        /// Files this run made: (full path, identity).
        files: Vec<(PathBuf, Id)>,
        cur: PathBuf,
    }

    impl Tree {
        pub fn create(dest_fd: &fs::File, dest: &Path, name: &str) -> io::Result<Tree> {
            let path = dest.join(name);
            fs::create_dir(&path)?;
            let root = match hold_dir(&path, &path) {
                Ok(r) => r,
                Err(e) => {
                    // Only removes it if it is still an empty folder.
                    let _ = fs::remove_dir(&path);
                    return Err(e);
                }
            };
            let root_id = id(&root)?;
            Ok(Tree {
                cur: path.clone(),
                path,
                _dest: dest_fd.try_clone()?,
                root: Some(root),
                root_id,
                dirs: Vec::new(),
                held: HashMap::new(),
                files: Vec::new(),
            })
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        pub fn enter(&mut self, parent: &Path, create: bool) -> io::Result<()> {
            let mut rel = PathBuf::new();
            for c in parent.components() {
                rel.push(c);
                if self.held.contains_key(&rel) {
                    continue;
                }
                if !create {
                    return Err(io::Error::other("folder not made by this run"));
                }
                // The folder holding it is held open, so this path still leads where it did.
                let full = self.path.join(&rel);
                fs::create_dir(&full)?;
                let h = hold_dir(&full, &full)?;
                self.dirs.push((rel.clone(), id(&h)?));
                self.held.insert(rel.clone(), h);
            }
            self.cur = self.path.join(parent);
            Ok(())
        }

        pub fn create_file(&mut self, _parent: &Path, name: &OsStr) -> io::Result<fs::File> {
            let target = self.cur.join(name);
            // create_new never opens an existing file or link (std adds FILE_FLAG_OPEN_REPARSE_POINT for it).
            let f = fs::OpenOptions::new().write(true).create_new(true).open(&target)?;
            let fid = id(&f)?;
            self.files.push((target.clone(), fid));
            if win::final_path(&f).as_deref() != Some(target.as_path()) {
                return Err(io::Error::other("the file landed somewhere else"));
            }
            Ok(f)
        }

        /// Removes what this run made, newest first; anything that is no longer the thing this run made is left.
        pub fn undo(&mut self) {
            for (p, fid) in std::mem::take(&mut self.files).iter().rev() {
                win::delete_if_same(p, *fid, false);
            }
            for (rel, did) in std::mem::take(&mut self.dirs).iter().rev() {
                // Our own handle shares no delete access: close it first (its parent stays held).
                self.held.remove(rel);
                win::delete_if_same(&self.path.join(rel), *did, true);
            }
            self.held.clear();
            self.root = None;
            win::delete_if_same(&self.path, self.root_id, true);
        }
    }
}

/// Path-based fallback where folder handles are not available.
#[cfg(not(any(unix, windows)))]
mod tree {
    use std::collections::HashSet;
    use std::ffi::OsStr;
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};

    pub struct Tree {
        path: PathBuf,
        dirs: Vec<PathBuf>,
        made: HashSet<PathBuf>,
        files: Vec<PathBuf>,
        cur: PathBuf,
    }

    pub fn open_dest(real: &Path) -> io::Result<()> {
        if !fs::symlink_metadata(real)?.is_dir() {
            return Err(io::Error::other("the destination folder changed"));
        }
        Ok(())
    }

    impl Tree {
        pub fn create(_dest_fd: &(), dest: &Path, name: &str) -> io::Result<Tree> {
            let path = dest.join(name);
            fs::create_dir(&path)?;
            Ok(Tree { cur: path.clone(), path, dirs: Vec::new(), made: HashSet::new(), files: Vec::new() })
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        pub fn enter(&mut self, parent: &Path, create: bool) -> io::Result<()> {
            let mut cur = self.path.clone();
            for c in parent.components() {
                cur.push(c);
                if !self.made.contains(&cur) {
                    if !create {
                        return Err(io::Error::other("folder not made by this run"));
                    }
                    fs::create_dir(&cur)?;
                    self.dirs.push(cur.clone());
                    self.made.insert(cur.clone());
                }
            }
            if fs::symlink_metadata(&cur)?.file_type().is_symlink() {
                return Err(io::Error::other("folder changed"));
            }
            self.cur = cur;
            Ok(())
        }

        pub fn create_file(&mut self, _parent: &Path, name: &OsStr) -> io::Result<fs::File> {
            let target = self.cur.join(name);
            let f = fs::OpenOptions::new().write(true).create_new(true).open(&target)?;
            self.files.push(target);
            Ok(f)
        }

        pub fn undo(&mut self) {
            for f in self.files.iter().rev() {
                let _ = fs::remove_file(f);
            }
            for d in self.dirs.iter().rev() {
                let _ = fs::remove_dir(d);
            }
            let _ = fs::remove_dir(&self.path);
        }
    }
}

fn extract_with(
    zip: &Path,
    dest: &Path,
    approved: &Plan,
    cancel: &dyn Fn() -> bool,
    progress: &dyn Fn(u64, u64),
    lim: &Limits,
) -> Result<Report> {
    crate::paths::check_links(dest).map_err(|e| Error::msg(format!("the destination folder: {e}")))?;
    let dest_meta = fs::metadata(dest).map_err(|_| Error::msg("the destination folder does not exist"))?;
    if !dest_meta.is_dir() {
        return Err(Error::msg("the destination is not a folder"));
    }
    // The caller checked an absolute `dest` (its real path) before asking: it must still be that real path,
    // and the folder opened must be the one at that path (no folder on the way swapped for a link since).
    let changed = || Error::msg("the destination folder changed since it was checked; check it again");
    let real = fs::canonicalize(dest)?;
    if dest.is_absolute() && real != dest {
        return Err(changed());
    }
    let dest = real;
    #[cfg(test)]
    tests::before_dest_open();
    let dest_fd = tree::open_dest(&dest).map_err(|_| changed())?;
    // The zip is opened once: its bytes must be exactly the ones approved, and the files are read from that
    // same open file (hashed again at the end, so a rewrite in place while unpacking is caught too).
    let (mut z, sum, len, mut zip_file) = open_zip(zip)?;
    if sum != approved.zip_sha256 || len != approved.zip_len {
        return Err(Error::msg("the zip changed since you approved it; check it again"));
    }
    let (plan, idx) = plan_archive(&z, sum, len, lim)?;
    if plan.files != approved.files {
        return Err(Error::msg("the zip changed after it was checked; check it again"));
    }

    let stem = folder_stem(zip);
    let mut tree = None;
    for n in 1..=999u32 {
        let name = if n == 1 { stem.clone() } else { format!("{stem} {n}") };
        match tree::Tree::create(&dest_fd, &dest, &name) {
            Ok(t) => {
                tree = Some(t);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    let mut tree = tree.ok_or_else(|| Error::msg("could not pick a new folder name for the zip"))?;
    let res = (|| -> Result<Report> {
        let mut skipped = plan.skipped.clone();
        let mut done: u64 = 0;
        let mut written = 0usize;
        let mut buf = vec![0u8; 64 * 1024];
        let total = plan.total_bytes;
        progress(0, total);
        for (f, &i) in plan.files.iter().zip(idx.iter()) {
            if cancel() {
                return Err(Error::msg("unpacking was stopped; nothing was kept"));
            }
            let parent = f.rel.parent().unwrap_or(Path::new(""));
            let name = f.rel.file_name().ok_or_else(|| Error::msg("bad path in the zip"))?;
            // Folders: each one created by this run, and still the one it created.
            tree.enter(parent, true)
                .map_err(|_| Error::msg("a folder could not be created, or was changed, while unpacking"))?;
            let mut entry = z.by_index(i).map_err(|_| Error::msg(format!("{} can't be read from the zip", f.name)))?;
            let mut out = match tree.create_file(parent, name) {
                Ok(h) => h,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    // Names the disk treats as equal (e.g. accents written two ways): keep the first.
                    skipped.push((f.name.clone(), "another file in the zip has the same name".into()));
                    done = done.saturating_add(f.size);
                    continue;
                }
                Err(_) => return Err(Error::msg(format!("{} could not be written", display_name(&f.name)))),
            };
            let mut ctx = CopyCtx { done, total, cancel, progress, lim, buf: &mut buf };
            copy_capped(&mut entry, &mut out, f, &mut ctx)?;
            done = ctx.done;
            drop(entry);
            // Nothing from a zip is meant to be run: never an executable bit, whatever the zip says.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                out.set_permissions(fs::Permissions::from_mode(0o644))?;
            }
            drop(out);
            written += 1;
            progress(done, total);
        }
        // The bytes unpacked must be the bytes approved: the zip may have been rewritten in place meanwhile.
        if hash_file(&mut zip_file)? != (approved.zip_sha256, approved.zip_len) {
            return Err(Error::msg("the zip changed while it was being unpacked; nothing was kept"));
        }
        Ok(Report { folder: tree.path().to_path_buf(), files: written, bytes: done, skipped })
    })();
    match res {
        Ok(r) => Ok(r),
        Err(e) => {
            tree.undo();
            Err(e)
        }
    }
}

struct CopyCtx<'a> {
    done: u64,
    total: u64,
    cancel: &'a dyn Fn() -> bool,
    progress: &'a dyn Fn(u64, u64),
    lim: &'a Limits,
    buf: &'a mut [u8],
}

/// Streams one entry to disk, counting the REAL bytes: more than the entry declared, more than the per-file
/// cap, or more than the whole approved total stops it (declared sizes can lie: zip bombs).
fn copy_capped(src: &mut dyn Read, out: &mut dyn Write, f: &PlanFile, c: &mut CopyCtx) -> Result<()> {
    let bomb = || Error::msg(format!("{} unpacks to more than the zip says (a zip bomb?); unpacking was stopped", display_name(&f.name)));
    let mut this: u64 = 0;
    let mut since_report: u64 = 0;
    loop {
        if (c.cancel)() {
            return Err(Error::msg("unpacking was stopped; nothing was kept"));
        }
        let n = match src.read(c.buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            // The zip reader itself refuses data past the declared size.
            Err(e) if e.to_string().contains("declared") => return Err(bomb()),
            Err(_) => return Err(Error::msg(format!("{} is damaged inside the zip", display_name(&f.name)))),
        };
        this = this.saturating_add(n as u64);
        c.done = c.done.saturating_add(n as u64);
        if this > f.size || this > c.lim.file || c.done > c.lim.total || c.done > c.total {
            return Err(bomb());
        }
        out.write_all(&c.buf[..n])?;
        since_report += n as u64;
        if since_report >= 1 << 20 {
            since_report = 0;
            (c.progress)(c.done, c.total);
        }
    }
    if this != f.size {
        return Err(Error::msg(format!("{} is damaged inside the zip", display_name(&f.name))));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::atomic::{AtomicU64, Ordering};
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    fn opts() -> SimpleFileOptions {
        SimpleFileOptions::default().compression_method(CompressionMethod::Deflated).unix_permissions(0o644)
    }

    /// Builds a zip from (name, data) pairs.
    fn build(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut w = ZipWriter::new(Cursor::new(Vec::new()));
        for (n, d) in entries {
            w.start_file(*n, opts()).unwrap();
            w.write_all(d).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    /// Replaces a stored name (same length) in both the local header and the central directory.
    fn patch_name(bytes: &mut [u8], from: &str, to: &str) {
        assert_eq!(from.len(), to.len());
        let mut hits = 0;
        let mut i = 0;
        while i + from.len() <= bytes.len() {
            if &bytes[i..i + from.len()] == from.as_bytes() {
                bytes[i..i + from.len()].copy_from_slice(to.as_bytes());
                hits += 1;
                i += from.len();
            } else {
                i += 1;
            }
        }
        assert_eq!(hits, 2, "name should appear in local header and central directory");
    }

    fn find_all(bytes: &[u8], sig: u32) -> Vec<usize> {
        let s = sig.to_le_bytes();
        (0..bytes.len().saturating_sub(3)).filter(|&i| bytes[i..i + 4] == s).collect()
    }

    /// Sets the declared unpacked size of every entry (local headers + central directory).
    fn patch_declared_size(bytes: &mut [u8], size: u32) {
        for off in find_all(bytes, 0x04034b50) {
            bytes[off + 22..off + 26].copy_from_slice(&size.to_le_bytes());
        }
        for off in find_all(bytes, 0x02014b50) {
            bytes[off + 24..off + 28].copy_from_slice(&size.to_le_bytes());
        }
    }

    /// Sets the external attributes (unix mode in the high 16 bits) of every central-directory entry.
    fn patch_mode(bytes: &mut [u8], mode: u32) {
        for off in find_all(bytes, 0x02014b50) {
            bytes[off + 5] = 3; // made by: Unix
            bytes[off + 38..off + 42].copy_from_slice(&(mode << 16).to_le_bytes());
        }
    }

    fn patch_encrypted(bytes: &mut [u8]) {
        for off in find_all(bytes, 0x04034b50) {
            bytes[off + 6] |= 1;
        }
        for off in find_all(bytes, 0x02014b50) {
            bytes[off + 8] |= 1;
        }
    }

    struct Env {
        _t: tempfile::TempDir,
        base: PathBuf,
        zip: PathBuf,
        dest: PathBuf,
    }

    fn env(name: &str, bytes: &[u8]) -> Env {
        let t = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(t.path()).unwrap();
        let zip = base.join("in").join(name);
        fs::create_dir_all(zip.parent().unwrap()).unwrap();
        fs::write(&zip, bytes).unwrap();
        let dest = base.join("out");
        fs::create_dir(&dest).unwrap();
        Env { _t: t, base, zip, dest }
    }

    /// Every path under `dir`, relative, sorted.
    fn walk(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        fn go(d: &Path, base: &Path, out: &mut Vec<String>) {
            for e in fs::read_dir(d).unwrap() {
                let p = e.unwrap().path();
                out.push(p.strip_prefix(base).unwrap().to_string_lossy().into_owned());
                if fs::symlink_metadata(&p).unwrap().is_dir() {
                    go(&p, base, out);
                }
            }
        }
        go(dir, dir, &mut out);
        out.sort();
        out
    }

    fn no_cancel() -> bool {
        false
    }
    fn no_progress(_: u64, _: u64) {}

    fn run(e: &Env) -> Result<Report> {
        let p = plan(&e.zip)?;
        extract(&e.zip, &e.dest, &p, &no_cancel, &no_progress)
    }

    #[test]
    fn plain_extract() {
        let z = build(&[("a.txt", b"hello"), ("dir/b.txt", b"world"), ("dir/sub/c.txt", b"!")]);
        let e = env("client.zip", &z);
        let p = plan(&e.zip).unwrap();
        assert_eq!(p.files.len(), 3);
        assert_eq!(p.total_bytes, 11);
        let r = extract(&e.zip, &e.dest, &p, &no_cancel, &no_progress).unwrap();
        assert_eq!(r.folder, e.dest.join("client"));
        assert_eq!(r.files, 3);
        assert_eq!(r.bytes, 11);
        assert_eq!(fs::read(r.folder.join("dir/sub/c.txt")).unwrap(), b"!");
        let s = summary(&p);
        assert!(s.starts_with("3 files, 11 bytes unpacked"), "{s}");
        assert!(s.contains("dir/b.txt"));
    }

    #[test]
    fn zip_slip_dotdot_and_absolute_are_skipped() {
        let mut z = build(&[("aa/evil.txt", b"x"), ("/abs/evil.txt".trim_start_matches('/'), b"y"), ("ok.txt", b"z")]);
        patch_name(&mut z, "aa/evil.txt", "../evil.txt");
        patch_name(&mut z, "abs/evil.txt", "/bs/evil.txt");
        let e = env("slip.zip", &z);
        let p = plan(&e.zip).unwrap();
        assert_eq!(p.files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["ok.txt"]);
        assert!(p.skipped.iter().any(|(n, w)| n == "../evil.txt" && w.contains("..")), "{:?}", p.skipped);
        assert!(p.skipped.iter().any(|(n, w)| n == "/bs/evil.txt" && w.contains("absolute")), "{:?}", p.skipped);
        run(&e).unwrap();
        assert_eq!(walk(&e.base), ["in", "in/slip.zip", "out", "out/slip", "out/slip/ok.txt"]);
    }

    #[test]
    fn bad_names_are_skipped() {
        let long = "x".repeat(241);
        let mut z = build(&[
            ("a\u{1}b.txt", b"1"),
            ("a\\b.txt", b"2"),
            ("__MACOSX/._a.txt", b"3"),
            ("dir/.DS_Store", b"4"),
            (long.as_str(), b"5"),
            ("rtl\u{202E}txt.exe", b"6"),
            ("C:x.txt", b"7"),
            ("aa/bb", b"8"),
            ("good.txt", b"9"),
        ]);
        patch_name(&mut z, "aa/bb", "a\0/bb");
        let e = env("names.zip", &z);
        let p = plan(&e.zip).unwrap();
        assert_eq!(p.files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["good.txt"]);
        // __MACOSX and .DS_Store are left out quietly; the rest with a reason.
        assert_eq!(p.skipped.len(), 6, "{:?}", p.skipped);
        let s = summary(&p);
        assert!(!s.contains('\u{1}') && !s.contains('\u{202E}') && !s.contains('\0'), "{s:?}");
        let r = run(&e).unwrap();
        assert_eq!(walk(&r.folder), ["good.txt"]);
    }

    #[test]
    fn symlink_entry_is_skipped() {
        let mut w = ZipWriter::new(Cursor::new(Vec::new()));
        w.add_symlink("link", "/etc/passwd", SimpleFileOptions::default()).unwrap();
        w.start_file("real.txt", opts()).unwrap();
        w.write_all(b"ok").unwrap();
        let z = w.finish().unwrap().into_inner();
        let e = env("links.zip", &z);
        let p = plan(&e.zip).unwrap();
        assert_eq!(p.files.len(), 1);
        assert_eq!(p.skipped, vec![("link".to_string(), "it is a link".to_string())]);
        let r = run(&e).unwrap();
        assert_eq!(walk(&r.folder), ["real.txt"]);
    }

    #[test]
    fn device_and_encrypted_entries_are_skipped() {
        let mut z = build(&[("dev", b"x")]);
        patch_mode(&mut z, 0o020644);
        let e = env("dev.zip", &z);
        let p = plan(&e.zip).unwrap();
        assert!(p.files.is_empty());
        assert!(p.skipped[0].1.contains("special"), "{:?}", p.skipped);

        let mut z = build(&[("secret.txt", b"x")]);
        patch_encrypted(&mut z);
        let e = env("enc.zip", &z);
        let p = plan(&e.zip).unwrap();
        assert!(p.files.is_empty());
        assert!(p.skipped[0].1.contains("password"), "{:?}", p.skipped);
    }

    #[test]
    fn zip_bomb_is_stopped_and_folder_removed() {
        // 8 MB of zeros that claim to be 1,000 bytes.
        let big = vec![0u8; 8 << 20];
        let mut z = build(&[("first.txt", b"fine"), ("bomb.bin", &big)]);
        // Make "first.txt" keep its real size: patch only the bomb's headers.
        let locals = find_all(&z, 0x04034b50);
        let centrals = find_all(&z, 0x02014b50);
        let (l, c) = (locals[1], centrals[1]);
        z[l + 22..l + 26].copy_from_slice(&1000u32.to_le_bytes());
        z[c + 24..c + 28].copy_from_slice(&1000u32.to_le_bytes());
        let e = env("bomb.zip", &z);
        let p = plan(&e.zip).unwrap();
        assert_eq!(p.total_bytes, 1004);
        let err = extract(&e.zip, &e.dest, &p, &no_cancel, &no_progress).unwrap_err().to_string();
        assert!(err.contains("zip bomb"), "{err}");
        assert_eq!(walk(&e.base), ["in", "in/bomb.zip", "out"]);

        // A stored (not compressed) entry that lies about its size the same way.
        let mut w = ZipWriter::new(Cursor::new(Vec::new()));
        w.start_file("stored.bin", opts().compression_method(CompressionMethod::Stored)).unwrap();
        w.write_all(&vec![5u8; 100_000]).unwrap();
        let mut z = w.finish().unwrap().into_inner();
        patch_declared_size(&mut z, 10);
        let e = env("stored.zip", &z);
        let p = plan(&e.zip).unwrap();
        assert_eq!(p.total_bytes, 10);
        let err = extract(&e.zip, &e.dest, &p, &no_cancel, &no_progress).unwrap_err().to_string();
        assert!(err.contains("zip bomb"), "{err}");
        assert_eq!(walk(&e.dest), Vec::<String>::new());
    }

    #[test]
    fn declared_size_caps() {
        let lim = Limits { files: 3, total: 2500, file: 1000 };
        let z = build(&[("a", &[1u8; 1001])]);
        let e = env("big.zip", &z);
        let err = plan_with(&e.zip, &lim).unwrap_err().to_string();
        assert!(err.contains("per file"), "{err}");

        let z = build(&[("a", &[1u8; 900]), ("b", &[1u8; 900]), ("c", &[1u8; 900])]);
        let e = env("total.zip", &z);
        let err = plan_with(&e.zip, &lim).unwrap_err().to_string();
        assert!(err.contains("more than"), "{err}");

        let z = build(&[("a", b"1"), ("b", b"2"), ("c", b"3"), ("d", b"4")]);
        let e = env("many.zip", &z);
        let err = plan_with(&e.zip, &lim).unwrap_err().to_string();
        assert!(err.contains("more than 3 files"), "{err}");
    }

    #[test]
    fn real_size_caps_while_streaming() {
        // The zip reader already refuses data past the declared size; this checks PhDeskAI's own count, which
        // does not rely on it: a source that yields more than declared, more than the per-file cap, or
        // more than the approved total is stopped.
        let lim = Limits { files: 10, total: 1500, file: 1000 };
        let f = PlanFile { name: "a".into(), rel: "a".into(), size: 700 };
        let mut buf = [0u8; 64];
        let run = |data: &[u8], f: &PlanFile, done: u64, total: u64, buf: &mut [u8]| {
            let mut out = Vec::new();
            let mut c = CopyCtx { done, total, cancel: &no_cancel, progress: &no_progress, lim: &lim, buf };
            let r = copy_capped(&mut &data[..], &mut out, f, &mut c);
            (r, out.len())
        };
        // More than declared.
        let (r, wrote) = run(&[1u8; 2000], &f, 0, 1500, &mut buf);
        assert!(r.unwrap_err().to_string().contains("zip bomb"));
        assert!(wrote <= 700, "{wrote}");
        // More than the per-file cap (declared size above the cap would never pass the plan, but check anyway).
        let big = PlanFile { size: 5000, ..f.clone() };
        let (r, wrote) = run(&[1u8; 2000], &big, 0, 1_000_000, &mut buf);
        assert!(r.unwrap_err().to_string().contains("zip bomb"));
        assert!(wrote <= 1000, "{wrote}");
        // Over the approved total.
        let (r, _) = run(&[1u8; 700], &f, 1000, 1200, &mut buf);
        assert!(r.unwrap_err().to_string().contains("zip bomb"));
        // Exactly the declared size passes; less than declared is damage.
        let (r, wrote) = run(&[1u8; 700], &f, 0, 1500, &mut buf);
        assert!(r.is_ok() && wrote == 700);
        let (r, _) = run(&[1u8; 600], &f, 0, 1500, &mut buf);
        assert!(r.unwrap_err().to_string().contains("damaged"));
    }

    #[test]
    fn duplicate_and_case_colliding_names() {
        let z = build(&[
            ("Readme.txt", b"first"),
            ("README.TXT", b"second"),
            ("Docs/a.txt", b"a"),
            ("docs/b.txt", b"b"),
            ("x", b"file"),
            ("X/y.txt", b"under a file"),
        ]);
        let e = env("dups.zip", &z);
        let p = plan(&e.zip).unwrap();
        let rels: Vec<_> = p.files.iter().map(|f| f.rel.to_string_lossy().into_owned()).collect();
        assert_eq!(rels, ["Readme.txt", "Docs/a.txt", "Docs/b.txt", "x"]);
        assert_eq!(p.skipped.len(), 2, "{:?}", p.skipped);
        let r = run(&e).unwrap();
        assert_eq!(fs::read(r.folder.join("Readme.txt")).unwrap(), b"first");
        assert_eq!(walk(&r.folder), ["Docs", "Docs/a.txt", "Docs/b.txt", "Readme.txt", "x"]);
    }

    #[test]
    fn existing_folder_gets_a_number() {
        let z = build(&[("a.txt", b"new")]);
        let e = env("client.zip", &z);
        fs::create_dir(e.dest.join("client")).unwrap();
        fs::write(e.dest.join("client/a.txt"), b"old").unwrap();
        fs::create_dir(e.dest.join("client 2")).unwrap();
        let r = run(&e).unwrap();
        assert_eq!(r.folder, e.dest.join("client 3"));
        assert_eq!(fs::read(e.dest.join("client/a.txt")).unwrap(), b"old");
        assert_eq!(fs::read(e.dest.join("client 3/a.txt")).unwrap(), b"new");
    }

    #[test]
    fn cancel_midway_cleans_up() {
        let z = build(&[("a/1.bin", &vec![1u8; 300_000]), ("a/2.bin", &vec![2u8; 300_000]), ("b/3.bin", b"3")]);
        let e = env("c.zip", &z);
        let p = plan(&e.zip).unwrap();
        let calls = AtomicU64::new(0);
        let cancel = || calls.fetch_add(1, Ordering::SeqCst) > 4;
        let err = extract(&e.zip, &e.dest, &p, &cancel, &no_progress).unwrap_err().to_string();
        assert!(err.contains("stopped"), "{err}");
        assert!(calls.load(Ordering::SeqCst) > 4);
        assert_eq!(walk(&e.dest), Vec::<String>::new());
    }

    #[test]
    fn cleanup_never_removes_what_it_did_not_create() {
        // Something else drops a file into the new folder mid-way: the failed run leaves it (and its
        // folder) alone instead of deleting it.
        let z = build(&[("a.bin", &vec![1u8; 300_000]), ("b.bin", b"2")]);
        let e = env("keep.zip", &z);
        let p = plan(&e.zip).unwrap();
        let dest = e.dest.clone();
        let cancel = move || {
            let f = dest.join("keep/foreign.txt");
            if !f.exists() {
                let _ = fs::write(&f, b"not ours");
                return false;
            }
            true
        };
        assert!(extract(&e.zip, &e.dest, &p, &cancel, &no_progress).is_err());
        assert_eq!(walk(&e.dest), ["keep", "keep/foreign.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn modes_never_executable() {
        use std::os::unix::fs::PermissionsExt;
        let mut z = build(&[("run.sh", b"#!/bin/sh\n")]);
        patch_mode(&mut z, 0o104777);
        let mut w = ZipWriter::new(Cursor::new(Vec::new()));
        w.start_file("plain.txt", opts().unix_permissions(0o666)).unwrap();
        w.write_all(b"x").unwrap();
        w.add_directory("emptydir/", opts()).unwrap();
        let z2 = w.finish().unwrap().into_inner();
        let e = env("modes.zip", &z);
        let r = run(&e).unwrap();
        let m = fs::metadata(r.folder.join("run.sh")).unwrap().permissions().mode() & 0o7777;
        // Nothing from a zip is run: no executable bit, whatever the archive says.
        assert_eq!(m, 0o644);
        let e2 = env("plain.zip", &z2);
        let r2 = run(&e2).unwrap();
        let m = fs::metadata(r2.folder.join("plain.txt")).unwrap().permissions().mode() & 0o7777;
        assert_eq!(m, 0o644);
        let m = fs::metadata(&r2.folder).unwrap().permissions().mode() & 0o7777;
        assert_eq!(m, 0o755);
    }

    #[test]
    fn plan_must_match_the_zip() {
        let z = build(&[("a.txt", b"x")]);
        let e = env("p.zip", &z);
        let mut p = plan(&e.zip).unwrap();
        p.files[0].rel = PathBuf::from("../../escape.txt");
        let err = extract(&e.zip, &e.dest, &p, &no_cancel, &no_progress).unwrap_err().to_string();
        assert!(err.contains("changed"), "{err}");
        assert_eq!(walk(&e.dest), Vec::<String>::new());
    }

    #[test]
    fn zip_swapped_with_same_names_and_sizes_is_refused() {
        let e = env("swap.zip", &build(&[("a.txt", b"good"), ("b/c.txt", b"fine")]));
        let p = plan(&e.zip).unwrap();
        // Same names, same sizes, different content.
        fs::write(&e.zip, build(&[("a.txt", b"evil"), ("b/c.txt", b"bad!")])).unwrap();
        assert_eq!(plan(&e.zip).unwrap().files, p.files);
        let err = extract(&e.zip, &e.dest, &p, &no_cancel, &no_progress).unwrap_err().to_string();
        assert!(err.contains("changed since you approved"), "{err}");
        assert_eq!(walk(&e.dest), Vec::<String>::new());
    }

    #[cfg(unix)]
    #[test]
    fn parent_swapped_for_a_link_is_never_followed() {
        // While unpacking, a folder this run made is moved away and replaced by a link to a folder outside.
        // The failed run must not write or delete anything through that link.
        let z = build(&[("a/1.bin", b"ours"), ("c.bin", &vec![3u8; 300_000]), ("a/2.bin", b"two")]);
        let e = env("race.zip", &z);
        let victim = e.base.join("victim");
        fs::create_dir(&victim).unwrap();
        fs::write(victim.join("1.bin"), b"precious").unwrap();
        let p = plan(&e.zip).unwrap();
        let root = e.dest.join("race");
        let (root2, victim2) = (root.clone(), victim.clone());
        let swapped = std::sync::atomic::AtomicBool::new(false);
        let cancel = move || {
            if swapped.load(Ordering::SeqCst) {
                return true;
            }
            if root2.join("c.bin").exists() {
                fs::rename(root2.join("a"), root2.join("a_moved")).unwrap();
                std::os::unix::fs::symlink(&victim2, root2.join("a")).unwrap();
                swapped.store(true, Ordering::SeqCst);
            }
            false
        };
        assert!(extract(&e.zip, &e.dest, &p, &cancel, &no_progress).is_err());
        assert_eq!(fs::read(victim.join("1.bin")).unwrap(), b"precious");
        assert_eq!(walk(&victim), ["1.bin"]);

        // Swapped before the second file of that folder: it must not land outside.
        let e = env("race2.zip", &z);
        let victim = e.base.join("victim");
        fs::create_dir(&victim).unwrap();
        let root = e.dest.join("race2");
        let (root2, victim2) = (root.clone(), victim.clone());
        let swapped = std::sync::atomic::AtomicBool::new(false);
        let cancel = move || {
            if !swapped.load(Ordering::SeqCst) && root2.join("c.bin").exists() {
                fs::rename(root2.join("a"), root2.join("a_moved")).unwrap();
                std::os::unix::fs::symlink(&victim2, root2.join("a")).unwrap();
                swapped.store(true, Ordering::SeqCst);
            }
            false
        };
        assert!(extract(&e.zip, &e.dest, &p, &cancel, &no_progress).is_err());
        assert_eq!(walk(&victim), Vec::<String>::new());
    }

    thread_local! {
        static DEST_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    }

    /// Runs once, between the destination's path check and its open: lets a test swap a folder in that window.
    pub(super) fn before_dest_open() {
        if let Some(f) = DEST_HOOK.with(|h| h.borrow_mut().take()) {
            f();
        }
    }

    #[cfg(unix)]
    #[test]
    fn destination_swapped_for_a_link_is_refused() {
        let z = build(&[("a.txt", b"x")]);
        // Swapped between the path check and the open.
        let e = env("d1.zip", &z);
        let victim = e.base.join("victim");
        fs::create_dir(&victim).unwrap();
        let p = plan(&e.zip).unwrap();
        let (dest, moved, v) = (e.dest.clone(), e.base.join("out_moved"), victim.clone());
        DEST_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                fs::rename(&dest, &moved).unwrap();
                std::os::unix::fs::symlink(&v, &dest).unwrap();
            }))
        });
        let r = extract(&e.zip, &e.dest, &p, &no_cancel, &no_progress);
        DEST_HOOK.with(|h| h.borrow_mut().take());
        assert!(r.is_err(), "{r:?}");
        assert_eq!(walk(&victim), Vec::<String>::new());
        assert_eq!(walk(&e.base.join("out_moved")), Vec::<String>::new());

        // Swapped after the caller checked the folder, before extract was called (the approval wait).
        let e = env("d2.zip", &z);
        let victim = e.base.join("victim");
        fs::create_dir(&victim).unwrap();
        let p = plan(&e.zip).unwrap();
        fs::rename(&e.dest, e.base.join("out_moved")).unwrap();
        std::os::unix::fs::symlink(&victim, &e.dest).unwrap();
        let r = extract(&e.zip, &e.dest, &p, &no_cancel, &no_progress);
        assert!(r.is_err(), "{r:?}");
        assert_eq!(walk(&victim), Vec::<String>::new());
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut c = !0u32;
        for &b in data {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
            }
        }
        !c
    }

    /// `prefix` + 4 bytes whose CRC-32 is `want` (CRC is affine in the 4 bytes: solve over GF(2)).
    fn forge_crc(prefix: &[u8], want: u32) -> Vec<u8> {
        let f = |x: u32| {
            let mut d = prefix.to_vec();
            d.extend_from_slice(&x.to_le_bytes());
            crc32(&d)
        };
        let base = f(0);
        // Rows: (column value, which input bit), reduced by Gaussian elimination.
        let mut rows: Vec<(u32, u32)> = (0..32).map(|i| (f(1 << i) ^ base, 1u32 << i)).collect();
        let mut target = want ^ base;
        let mut x = 0u32;
        for bit in (0..32).rev() {
            let Some(p) = (0..rows.len()).find(|&r| rows[r].0 >> bit & 1 == 1) else { panic!("singular") };
            let piv = rows.remove(p);
            for r in rows.iter_mut() {
                if r.0 >> bit & 1 == 1 {
                    r.0 ^= piv.0;
                    r.1 ^= piv.1;
                }
            }
            if target >> bit & 1 == 1 {
                target ^= piv.0;
                x ^= piv.1;
            }
        }
        assert_eq!(target, 0);
        let mut d = prefix.to_vec();
        d.extend_from_slice(&x.to_le_bytes());
        assert_eq!(crc32(&d), want);
        d
    }

    #[test]
    fn zip_rewritten_in_place_while_unpacking_is_refused() {
        // Stored entries: the content sits in the zip as is. The new content has the same length and the same
        // CRC-32, so names, sizes and checksums all still match and only the bytes differ.
        let good = b"good\0\0\0\0".to_vec();
        let evil = forge_crc(b"evil", crc32(&good));
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let mut w = ZipWriter::new(Cursor::new(Vec::new()));
        w.start_file("a.txt", stored).unwrap();
        w.write_all(&good).unwrap();
        let bytes = w.finish().unwrap().into_inner();
        let at = bytes.windows(good.len()).position(|x| x == good.as_slice()).unwrap();
        let e = env("inplace.zip", &bytes);
        let p = plan(&e.zip).unwrap();
        let (zip, done) = (e.zip.clone(), std::sync::atomic::AtomicBool::new(false));
        let cancel = move || {
            if !done.swap(true, Ordering::SeqCst) {
                // Same file (same inode), same length: overwrite the content where it lies.
                use std::io::{Seek, SeekFrom};
                let mut f = fs::OpenOptions::new().write(true).open(&zip).unwrap();
                f.seek(SeekFrom::Start(at as u64)).unwrap();
                f.write_all(&evil).unwrap();
            }
            false
        };
        let r = extract(&e.zip, &e.dest, &p, &cancel, &no_progress);
        let err = r.as_ref().map(|r| format!("{r:?}")).unwrap_err().to_string();
        assert!(err.contains("changed"), "{err}");
        assert_eq!(walk(&e.dest), Vec::<String>::new());
    }

    #[test]
    fn destination_must_be_a_folder() {
        let z = build(&[("a.txt", b"x")]);
        let e = env("d.zip", &z);
        let p = plan(&e.zip).unwrap();
        assert!(extract(&e.zip, &e.dest.join("missing"), &p, &no_cancel, &no_progress).is_err());
        assert!(extract(&e.zip, &e.zip, &p, &no_cancel, &no_progress).is_err());
    }

    #[test]
    fn progress_is_reported() {
        let z = build(&[("a", &vec![0u8; 3 << 20])]);
        let e = env("prog.zip", &z);
        let p = plan(&e.zip).unwrap();
        let last = AtomicU64::new(0);
        let prog = |d: u64, t: u64| {
            assert_eq!(t, 3 << 20);
            last.store(d, Ordering::SeqCst);
        };
        extract(&e.zip, &e.dest, &p, &no_cancel, &prog).unwrap();
        assert_eq!(last.load(Ordering::SeqCst), 3 << 20);
    }

    #[test]
    fn damaged_zip_is_an_error() {
        let e = env("junk.zip", b"not a zip at all");
        assert!(plan(&e.zip).is_err());
    }
}
