//! Project confinement. Every path the model names goes through here, and nothing it names may reach
//! outside the project folder — not with `..`, not with an absolute path, not through a symlink.

use std::path::{Component, Path, PathBuf};

use crate::{Error, Result};

#[derive(Debug, Clone)]
pub struct ProjectRoot {
    root: PathBuf,
}

impl ProjectRoot {
    pub fn new(path: &str) -> Result<Self> {
        let root = std::fs::canonicalize(path)
            .map_err(|e| Error::msg(format!("project folder {path} is not available: {e}")))?;
        if !root.is_dir() {
            return Err(Error::msg(format!("{path} is not a folder")));
        }
        Ok(ProjectRoot { root })
    }

    /// The canonical root (Windows: `\\?\C:\…`). Use it for every containment check.
    pub fn path(&self) -> &Path {
        &self.root
    }

    /// The root as people and programs expect it (Windows `C:\…`; see `plain`). For display, a working folder
    /// or a program's argument only — never for a containment check (compare with `path()`).
    pub fn plain(&self) -> PathBuf {
        plain(&self.root)
    }

    /// Lexical join: relative (or absolute-inside-root) path → absolute path under root, `..` resolved,
    /// refusing anything that climbs above the root.
    fn join_lexical(&self, rel: &str) -> Result<PathBuf> {
        let rel = rel.trim();
        if rel.contains('\0') {
            return Err(Error::msg("bad path"));
        }
        let p = Path::new(rel);
        let tail: PathBuf = if p.is_absolute() {
            // Absolute paths are accepted only when they already point inside the project (lexically);
            // the canonical check below still applies.
            match strip_root(p, &self.root) {
                Some(t) => t,
                None => return Err(Error::msg(format!("{rel} is outside the project folder"))),
            }
        } else {
            p.to_path_buf()
        };
        let mut out = self.root.clone();
        let mut depth = 0usize;
        for c in tail.components() {
            match c {
                Component::CurDir => {}
                Component::Normal(s) => {
                    // Windows: a stream name ("a.txt:x"), a device name (NUL, COM1) or a trailing dot/space
                    // would open something other than the plain file the name shows.
                    #[cfg(windows)]
                    if let Some(why) = windows_name_problem(&s.to_string_lossy()) {
                        return Err(Error::msg(format!("{rel}: {why}")));
                    }
                    out.push(s);
                    depth += 1;
                }
                Component::ParentDir => {
                    if depth == 0 {
                        return Err(Error::msg(format!("{rel} is outside the project folder")));
                    }
                    out.pop();
                    depth -= 1;
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err(Error::msg(format!("{rel} is outside the project folder")));
                }
            }
        }
        Ok(out)
    }

    /// `check_links` on a joined path, before anything follows it (see there: Windows network links).
    fn links_ok(&self, joined: &Path, rel: &str) -> Result<()> {
        check_links(joined).map_err(|e| Error::msg(format!("{rel}: {e}")))
    }

    fn check_inside(&self, canon: &Path, rel: &str) -> Result<()> {
        if canon == self.root || canon.starts_with(&self.root) {
            Ok(())
        } else {
            Err(Error::msg(format!("{rel} leads outside the project folder")))
        }
    }

    /// An existing file or folder inside the project (symlinks resolved and re-checked).
    pub fn resolve_existing(&self, rel: &str) -> Result<PathBuf> {
        let joined = self.join_lexical(rel)?;
        self.links_ok(&joined, rel)?;
        let canon = std::fs::canonicalize(&joined).map_err(|_| Error::msg(format!("{rel} does not exist")))?;
        self.check_inside(&canon, rel)?;
        Ok(canon)
    }

    /// A path to write: either an existing file inside the project, or a new one whose deepest existing
    /// ancestor is inside the project. Returns the path to write to.
    pub fn resolve_for_write(&self, rel: &str) -> Result<PathBuf> {
        let joined = self.join_lexical(rel)?;
        if joined == self.root {
            return Err(Error::msg("cannot write to the project folder itself"));
        }
        self.links_ok(&joined, rel)?;
        // An existing entry (or a dangling symlink) must resolve inside.
        if std::fs::symlink_metadata(&joined).is_ok() {
            let canon = std::fs::canonicalize(&joined)
                .map_err(|_| Error::msg(format!("{rel} is a broken link; refusing to write through it")))?;
            self.check_inside(&canon, rel)?;
            if canon.is_dir() {
                return Err(Error::msg(format!("{rel} is a folder")));
            }
            return Ok(canon);
        }
        let mut ancestor = joined.parent().map(Path::to_path_buf).unwrap_or_else(|| self.root.clone());
        let mut rest: Vec<std::ffi::OsString> = vec![joined.file_name().unwrap_or_default().to_os_string()];
        while std::fs::symlink_metadata(&ancestor).is_err() {
            rest.push(ancestor.file_name().unwrap_or_default().to_os_string());
            if !ancestor.pop() {
                return Err(Error::msg("bad path"));
            }
        }
        let canon = std::fs::canonicalize(&ancestor).map_err(|_| Error::msg(format!("{rel}: parent is a broken link")))?;
        self.check_inside(&canon, rel)?;
        if !canon.is_dir() {
            return Err(Error::msg(format!("{rel}: a parent is a file, not a folder")));
        }
        let mut out = canon;
        for part in rest.iter().rev() {
            out.push(part);
        }
        Ok(out)
    }

    /// Display form, relative to the project with forward slashes.
    pub fn rel(&self, abs: &Path) -> String {
        match abs.strip_prefix(&self.root) {
            Ok(r) if r.as_os_str().is_empty() => ".".into(),
            Ok(r) => r.to_string_lossy().replace('\\', "/"),
            Err(_) => abs.to_string_lossy().into_owned(),
        }
    }
}

/// The part of the absolute path `p` below `root`, or None when `p` is not lexically inside it.
#[cfg(not(windows))]
fn strip_root(p: &Path, root: &Path) -> Option<PathBuf> {
    p.strip_prefix(root).ok().map(Path::to_path_buf)
}

/// Windows: the root is a canonical `\\?\C:\…` path while the model writes `C:\…` or `c:/…`; names compare
/// without case. Only the lexical step: the real (canonical) path is checked exactly afterwards.
#[cfg(windows)]
fn strip_root(p: &Path, root: &Path) -> Option<PathBuf> {
    fn parts(p: &Path) -> Vec<(String, std::ffi::OsString)> {
        let plain = plain_windows_path(p);
        plain
            .components()
            .map(|c| {
                let key = match c {
                    Component::RootDir => "\\".to_string(),
                    other => other.as_os_str().to_string_lossy().to_lowercase(),
                };
                (key, c.as_os_str().to_os_string())
            })
            .collect()
    }
    let (pp, rp) = (parts(p), parts(root));
    if pp.len() < rp.len() || pp[..rp.len()].iter().zip(&rp).any(|(a, b)| a.0 != b.0) {
        return None;
    }
    Some(pp[rp.len()..].iter().map(|(_, s)| s.as_os_str()).collect())
}

/// A canonical path the way people and programs expect it. Windows: `\\?\C:\x` → `C:\x`, only when that names
/// the same file (a plain drive path, short enough, no reserved names: `dunce` rules); anything else, and every
/// path on macOS/Linux, unchanged. `cmd.exe` refuses a `\\?\` working folder and many CLIs mangle it.
/// For display and for handing to programs only: security checks compare canonical paths.
pub fn plain(p: &Path) -> PathBuf {
    dunce::simplified(p).to_path_buf()
}

/// `\\?\C:\x` → `C:\x`, `\\?\UNC\server\share\x` → `\\server\share\x`; anything else unchanged.
#[cfg(windows)]
pub fn plain_windows_path(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        let b = rest.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return PathBuf::from(rest);
        }
    }
    p.to_path_buf()
}

/// Why Windows would not treat `name` (ONE part of a path) as the plain file name it shows, or None.
/// Pure text rules, so they are tested on every OS; they are applied on Windows only (on macOS and Linux
/// these are ordinary names).
pub fn windows_name_problem(name: &str) -> Option<&'static str> {
    if name.is_empty() || name == "." || name == ".." {
        return None;
    }
    if name.contains(':') {
        return Some("the name contains a colon (on Windows that names a hidden data stream of a file)");
    }
    if name.chars().any(|c| (c as u32) < 0x20 || matches!(c, '<' | '>' | '"' | '|' | '?' | '*')) {
        return Some("the name contains a character Windows does not allow");
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Some("the name ends with a dot or a space (Windows drops them, so it would name another file)");
    }
    // CON, NUL, COM1… are devices, also with an ending ("nul.txt") on older Windows.
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ').to_uppercase();
    const DEVICES: &[&str] = &["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "CLOCK$"];
    let numbered = ["COM", "LPT"].iter().any(|d| {
        stem.strip_prefix(d).is_some_and(|n| matches!(n, "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"))
    });
    if DEVICES.contains(&stem.as_str()) || numbered {
        return Some("that is a reserved device name on Windows (CON, NUL, COM1…)");
    }
    None
}

/// A path that starts with a network or device prefix (`\\server\share`, `\\?\UNC\…`, `\\.\pipe\…`,
/// `\\?\GLOBALROOT…`). On Windows merely LOOKING at such a path contacts that computer (and offers the
/// user's sign-in to it) or opens a device, so it is refused before any file call. Never true on macOS/Linux.
pub fn remote_or_device_path(p: &Path) -> bool {
    use std::path::Prefix;
    match p.components().next() {
        Some(Component::Prefix(pre)) => !matches!(pre.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)),
        _ => false,
    }
}

// ---------------------------------------------------------------------------------------------------------
// Links that lead to the network. On Windows a symlink (or mount point) can name `\\host\share\…` or a device:
// `canonicalize`, `metadata` or `open` FOLLOW it, and following it makes Windows contact that host with the
// user's sign-in (an NTLM hash leak) before any inside-the-project check can refuse the result. So every path
// the model (or another AI) chose is walked first, part by part, WITHOUT following links: each link's target is
// read as text and refused when it leads to a network or device path (also through a chain of links).

/// Most links followed in one path (all chains together) before it is refused.
pub const MAX_LINK_HOPS: usize = 8;

/// Where the link at `link` (absolute) leads, given the target text it holds (`read_link`), resolved the way the
/// OS resolves it: an absolute target as is; a rooted one without a drive (`\x`) on the link's own drive; a
/// relative one against the link's folder, `..` taken lexically (Windows resolves link targets lexically).
/// None for a target that names no definite place (Windows `C:x`: "x in drive C's current folder").
pub fn link_target(link: &Path, target: &Path) -> Option<PathBuf> {
    if target.is_absolute() {
        return Some(target.to_path_buf());
    }
    let mut comps = target.components().peekable();
    let base: PathBuf = match comps.peek() {
        Some(Component::Prefix(_)) => return None,
        Some(Component::RootDir) => {
            comps.next();
            let mut b = PathBuf::new();
            if let Some(Component::Prefix(p)) = link.components().next() {
                b.push(p.as_os_str());
            }
            b.push(Component::RootDir.as_os_str());
            b
        }
        _ => link.parent()?.to_path_buf(),
    };
    let mut out = base;
    for c in comps {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    Some(out)
}

/// Why the link at `link`, holding `target`, must not be followed (it leads to a network or device path), or
/// None. Pure: the text rule the walk below applies to every link it meets.
pub fn link_target_problem(link: &Path, target: &Path) -> Option<&'static str> {
    match link_target(link, target) {
        None => Some("a link in that path names no definite place"),
        Some(t) if remote_or_device_path(&t) || remote_or_device_path(target) => Some("a link in that path leads to a network or device path"),
        Some(_) => None,
    }
}

/// Walks `p` from its first part down WITHOUT following links; every link met is read (not followed), judged by
/// `link_target_problem` plus `bad`, and its target walked the same way (chains share `hops`). Parts that do not
/// exist end the walk (nothing below them can be a link). Generic over `bad` so the walk itself is tested on
/// every OS; `check_links` is the real use.
fn walk_links(p: &Path, hops: &mut usize, bad: &dyn Fn(&Path) -> bool) -> std::io::Result<()> {
    use std::io::{Error as IoError, ErrorKind};
    let refuse = |why: &str| IoError::new(ErrorKind::PermissionDenied, why.to_string());
    if remote_or_device_path(p) || bad(p) {
        return Err(refuse("that path leads to a network or device path"));
    }
    // Windows takes `..` off the path TEXT before the file system sees it (`a\link\..\b` is `a\b`, never
    // "beside where link leads"): resolve them the same way first.
    let mut parts: Vec<Component> = Vec::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(parts.last(), Some(Component::Normal(_))) {
                    parts.pop();
                }
            }
            other => parts.push(other),
        }
    }
    let mut cur = PathBuf::new();
    for c in parts {
        match c {
            Component::Normal(n) => cur.push(n),
            other => {
                cur.push(other.as_os_str());
                continue;
            }
        }
        let meta = match std::fs::symlink_metadata(&cur) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        if !meta.file_type().is_symlink() {
            continue;
        }
        *hops += 1;
        if *hops > MAX_LINK_HOPS {
            return Err(refuse("that path goes through too many links"));
        }
        // Windows: read_link reads symlinks, junctions and mount points; any other link kind is refused.
        let target = std::fs::read_link(&cur).map_err(|_| refuse("that path goes through a link PhDeskAI can't read"))?;
        if let Some(why) = link_target_problem(&cur, &target) {
            return Err(refuse(why));
        }
        let next = link_target(&cur, &target).ok_or_else(|| refuse("a link in that path names no definite place"))?;
        walk_links(&next, hops, bad)?;
        // The rest of the path continues below where the link leads (already walked, so safe to look into).
        cur = next;
    }
    Ok(())
}

/// Refuses a path whose links (at any step, through chains of links) lead to a network or device path, or that
/// goes through more than `MAX_LINK_HOPS` links. Looks at every part WITHOUT following a link, so nothing remote
/// is contacted. Call it before any `canonicalize`, `metadata` or `open` of a path the model or another AI chose.
/// Windows only: on macOS and Linux a link cannot make a file call contact another computer (and the OS itself
/// limits link chains), so there it checks nothing and behaviour is unchanged.
pub fn check_links(p: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        walk_links(p, &mut 0, &|_| false)
    }
    #[cfg(not(windows))]
    {
        let _ = (p, walk_links);
        Ok(())
    }
}

/// `std::fs::canonicalize` after `check_links`: the real path of something the model or another AI named.
pub fn real_path(p: &Path) -> std::io::Result<PathBuf> {
    check_links(p)?;
    std::fs::canonicalize(p)
}

// ---------------------------------------------------------------------------------------------------------
// Opening files so a link cannot redirect them (shared by tools.rs, outside.rs and unzip.rs).

/// Opens `p` to read WITHOUT following a link at its last step (folders above it are followed: check the
/// opened file's real path with `opened_path`). Opening a pipe does not block. A link at the last step gives
/// an error for which `is_link_refusal` is true.
#[cfg(unix)]
pub fn open_read_nofollow(p: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(p)
}

/// Windows: links AND junctions/mount points (name-surrogate reparse points) are refused at the last step.
/// Other reparse points (OneDrive placeholders, deduplicated files) are ordinary files and are opened normally;
/// the caller checks the real path of what was opened either way.
#[cfg(windows)]
pub fn open_read_nofollow(p: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    let f = std::fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(p)?;
    match win::reparse_tag(&f)? {
        Some(tag) if win::is_name_surrogate(tag) => Err(win::link_refused()),
        Some(_) => {
            drop(f);
            std::fs::OpenOptions::new().read(true).open(p)
        }
        None => Ok(f),
    }
}

#[cfg(not(any(unix, windows)))]
pub fn open_read_nofollow(p: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(p)
}

/// The error `open_read_nofollow` gives for a link at the last step.
pub fn is_link_refusal(e: &std::io::Error) -> bool {
    #[cfg(unix)]
    return e.raw_os_error() == Some(libc::ELOOP);
    #[cfg(windows)]
    return e.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_STOPPED_ON_SYMLINK as i32);
    #[cfg(not(any(unix, windows)))]
    {
        let _ = e;
        false
    }
}

/// The real path of an OPEN file (where the handle actually is, whatever happened to the path since).
/// macOS: F_GETPATH. Linux: /proc/self/fd (a deleted file gives None). Windows: GetFinalPathNameByHandleW,
/// which gives the same `\\?\C:\…` form as `std::fs::canonicalize` (long names, real case).
#[cfg(target_os = "macos")]
pub fn opened_path(f: &std::fs::File) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::AsRawFd;
    let mut buf = vec![0u8; libc::PATH_MAX as usize + 1];
    // SAFETY: F_GETPATH writes at most PATH_MAX bytes plus a NUL into the buffer.
    let r = unsafe { libc::fcntl(f.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) };
    if r == -1 {
        return None;
    }
    let len = buf.iter().position(|&b| b == 0)?;
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..len])))
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn opened_path(f: &std::fs::File) -> Option<PathBuf> {
    use std::os::unix::io::AsRawFd;
    fd_link_path(f.as_raw_fd())
}

/// Linux: what /proc says an open descriptor is. A file deleted since it was opened reads as
/// "<path> (deleted)" there: that is not its path, so None.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn fd_link_path(fd: std::os::fd::RawFd) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let p = std::fs::read_link(format!("/proc/self/fd/{fd}")).ok()?;
    if !p.is_absolute() || p.as_os_str().as_bytes().ends_with(b" (deleted)") {
        return None;
    }
    Some(p)
}

#[cfg(windows)]
pub fn opened_path(f: &std::fs::File) -> Option<PathBuf> {
    win::final_path(f)
}

#[cfg(not(any(unix, windows)))]
pub fn opened_path(_f: &std::fs::File) -> Option<PathBuf> {
    None
}

/// The path still names this very open file (same disk and file number) and is not a link.
#[cfg(unix)]
pub fn path_is_open_file(f: &std::fs::File, p: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(open) = f.metadata() else { return false };
    matches!(std::fs::symlink_metadata(p), Ok(m) if m.is_file() && m.dev() == open.dev() && m.ino() == open.ino())
}

#[cfg(windows)]
pub fn path_is_open_file(f: &std::fs::File, p: &Path) -> bool {
    let Some(want) = win::file_id(f) else { return false };
    let Ok(now) = win::open_no_follow(p, windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES, false) else { return false };
    !now.metadata().map(|m| m.is_dir()).unwrap_or(true) && win::file_id(&now) == Some(want)
}

#[cfg(not(any(unix, windows)))]
pub fn path_is_open_file(_f: &std::fs::File, _p: &Path) -> bool {
    true
}

/// Windows file-handle helpers (reparse points, real paths, file identity, delete-by-handle).
#[cfg(windows)]
pub mod win {
    use std::ffi::{c_void, OsString};
    use std::fs::File;
    use std::io;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};
    use windows_sys::Win32::Foundation::{ERROR_STOPPED_ON_SYMLINK, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::{
        FileAttributeTagInfo, FileDispositionInfo, GetFileInformationByHandle, GetFileInformationByHandleEx, GetFinalPathNameByHandleW,
        SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
        FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES,
        VOLUME_NAME_DOS,
    };

    /// (volume serial number, file index): the identity of a file or folder.
    pub type Id = (u32, u64);

    fn h(f: &File) -> HANDLE {
        f.as_raw_handle() as HANDLE
    }

    pub fn link_refused() -> io::Error {
        io::Error::from_raw_os_error(ERROR_STOPPED_ON_SYMLINK as i32)
    }

    /// The reparse tag when the open file or folder IS a reparse point (opened with FILE_FLAG_OPEN_REPARSE_POINT).
    pub fn reparse_tag(f: &File) -> io::Result<Option<u32>> {
        let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
        // SAFETY: the buffer is a FILE_ATTRIBUTE_TAG_INFO of the size passed.
        let ok = unsafe {
            GetFileInformationByHandleEx(h(f), FileAttributeTagInfo, &mut info as *mut _ as *mut c_void, std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32)
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0).then_some(info.ReparseTag))
    }

    /// Symbolic links, junctions and mount points are "name surrogates": they stand for another path.
    pub fn is_name_surrogate(tag: u32) -> bool {
        tag & 0x2000_0000 != 0
    }

    pub fn final_path(f: &File) -> Option<PathBuf> {
        let mut buf = vec![0u16; 512];
        loop {
            // SAFETY: the buffer holds buf.len() UTF-16 units.
            let n = unsafe { GetFinalPathNameByHandleW(h(f), buf.as_mut_ptr(), buf.len() as u32, FILE_NAME_NORMALIZED | VOLUME_NAME_DOS) } as usize;
            if n == 0 {
                return None;
            }
            if n >= buf.len() {
                if n > 64 * 1024 {
                    return None;
                }
                buf.resize(n + 1, 0);
                continue;
            }
            return Some(PathBuf::from(OsString::from_wide(&buf[..n])));
        }
    }

    pub fn file_id(f: &File) -> Option<Id> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: info is a BY_HANDLE_FILE_INFORMATION.
        if unsafe { GetFileInformationByHandle(h(f), &mut info) } == 0 {
            return None;
        }
        Some((info.dwVolumeSerialNumber, (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow)))
    }

    /// Opens `p` itself (a link or junction is opened as the link, never followed) with `access`; folders
    /// too when `dir`. A name-surrogate reparse point at the last step is refused.
    pub fn open_no_follow(p: &Path, access: u32, dir: bool) -> io::Result<File> {
        let mut flags = FILE_FLAG_OPEN_REPARSE_POINT;
        if dir {
            flags |= FILE_FLAG_BACKUP_SEMANTICS;
        }
        let f = std::fs::OpenOptions::new().access_mode(access | FILE_READ_ATTRIBUTES).custom_flags(flags).open(p)?;
        if matches!(reparse_tag(&f)?, Some(t) if is_name_surrogate(t)) {
            return Err(link_refused());
        }
        Ok(f)
    }

    /// Deletes `p` only if it is still the file or (empty) folder `id`, through a handle to it: a link or a
    /// different file put there meanwhile is left alone. True when it was deleted.
    pub fn delete_if_same(p: &Path, id: Id, dir: bool) -> bool {
        let Ok(f) = open_no_follow(p, DELETE, dir) else { return false };
        if file_id(&f) != Some(id) {
            return false;
        }
        let info = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: info is a FILE_DISPOSITION_INFO of the size passed.
        let ok = unsafe { SetFileInformationByHandle(h(&f), FileDispositionInfo, &info as *const _ as *const c_void, std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32) };
        ok != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_paths_for_people_and_programs() {
        // macOS/Linux: unchanged.
        #[cfg(unix)]
        assert_eq!(plain(Path::new("/Users/me/p")), PathBuf::from("/Users/me/p"));
        // Windows: the drive form loses \\?\; a share or device path keeps its exact form.
        #[cfg(windows)]
        {
            assert_eq!(plain(Path::new(r"\\?\C:\Users\me\p")), PathBuf::from(r"C:\Users\me\p"));
            assert_eq!(plain(Path::new(r"\\?\UNC\srv\share\p")), PathBuf::from(r"\\?\UNC\srv\share\p"));
            assert_eq!(plain(Path::new(r"\\?\C:\p\nul")), PathBuf::from(r"\\?\C:\p\nul"));
        }
    }

    fn setup() -> (tempfile::TempDir, ProjectRoot, tempfile::TempDir) {
        let d = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("src")).unwrap();
        std::fs::write(d.path().join("src/a.txt"), "hi").unwrap();
        std::fs::write(outside.path().join("secret.txt"), "s").unwrap();
        let r = ProjectRoot::new(d.path().to_str().unwrap()).unwrap();
        (d, r, outside)
    }

    #[test]
    fn inside_paths_work() {
        let (_d, r, _o) = setup();
        assert!(r.resolve_existing("src/a.txt").is_ok());
        assert!(r.resolve_existing("./src/../src/a.txt").is_ok());
        assert!(r.resolve_for_write("src/new/deep/b.txt").is_ok());
        assert!(r.resolve_for_write("src/a.txt").is_ok());
    }

    #[test]
    fn escapes_are_refused() {
        let (_d, r, o) = setup();
        assert!(r.resolve_existing("../x").is_err());
        assert!(r.resolve_existing("src/../../x").is_err());
        assert!(r.resolve_existing("/etc/passwd").is_err());
        assert!(r.resolve_for_write("../evil.txt").is_err());
        assert!(r.resolve_for_write(o.path().join("secret.txt").to_str().unwrap()).is_err());
        assert!(r.resolve_for_write("").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_out_are_refused() {
        let (d, r, o) = setup();
        std::os::unix::fs::symlink(o.path(), d.path().join("link")).unwrap();
        std::os::unix::fs::symlink(o.path().join("secret.txt"), d.path().join("f")).unwrap();
        std::os::unix::fs::symlink(o.path().join("nope.txt"), d.path().join("dangling")).unwrap();
        assert!(r.resolve_existing("link/secret.txt").is_err());
        assert!(r.resolve_existing("f").is_err());
        assert!(r.resolve_for_write("link/new.txt").is_err());
        assert!(r.resolve_for_write("f").is_err());
        assert!(r.resolve_for_write("dangling").is_err());
        assert!(r.resolve_for_write("link/sub/new.txt").is_err());
    }

    #[test]
    fn windows_name_rules() {
        for bad in ["a.txt:secret", "a.txt::$DATA", ".git::$INDEX_ALLOCATION", "NUL", "nul.txt", "Con", "com1", "LPT9.log", "COM\u{b9}", "conin$", ".envrc.", ".git ", "a<b", "a|b", "a?b", "a*b", "a\"b", "a\u{1}b"] {
            assert!(windows_name_problem(bad).is_some(), "{bad:?} must be refused on Windows");
        }
        for ok in ["a.txt", ".env", ".git", "console.log", "com10", "nullable.rs", "lpt", "auxiliary.c", "my file.txt", "..", ".", "a.b.c"] {
            assert!(windows_name_problem(ok).is_none(), "{ok:?} is a plain name");
        }
    }

    #[cfg(unix)]
    #[test]
    fn link_targets_resolve_like_the_os() {
        let l = Path::new("/x/y/l");
        assert_eq!(link_target(l, Path::new("/abs/t")).unwrap(), PathBuf::from("/abs/t"));
        assert_eq!(link_target(l, Path::new("../z")).unwrap(), PathBuf::from("/x/z"));
        assert_eq!(link_target(l, Path::new("./a/./b")).unwrap(), PathBuf::from("/x/y/a/b"));
        assert_eq!(link_target(l, Path::new("../../../../q")).unwrap(), PathBuf::from("/q"));
        assert!(link_target_problem(l, Path::new("../z")).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn windows_link_targets() {
        let l = Path::new(r"C:\p\l");
        for bad in [r"\\host\share", r"\\host\share\x", r"\\?\UNC\host\share\x", r"\\.\pipe\x", r"\\?\Volume{0b1f8d55-0000-0000-0000-100000000000}\", r"\\?\GLOBALROOT\Device\x", "//host/share", "C:x"] {
            assert!(link_target_problem(l, Path::new(bad)).is_some(), "{bad}");
        }
        for ok in [r"C:\x", r"\\?\C:\x", r"\x", r"..\..\..\..\x", r"sub\y", r"D:\data"] {
            assert!(link_target_problem(l, Path::new(ok)).is_none(), "{ok}");
        }
        assert_eq!(link_target(l, Path::new(r"\x")).unwrap(), PathBuf::from(r"C:\x"));
        assert_eq!(link_target(l, Path::new(r"..\z")).unwrap(), PathBuf::from(r"C:\z"));
    }

    /// The walk itself, with real links, on every OS: `bad` stands in for "a network path" (which only exists
    /// on Windows).
    #[cfg(unix)]
    #[test]
    fn link_walk_refuses_bad_targets_chains_and_loops() {
        use std::os::unix::fs::symlink;
        let t = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(t.path()).unwrap();
        let far = base.join("far");
        let ok = base.join("ok");
        std::fs::create_dir_all(&far).unwrap();
        std::fs::create_dir_all(ok.join("deep")).unwrap();
        let p = base.join("proj");
        std::fs::create_dir(&p).unwrap();
        let bad = |x: &Path| x.starts_with(&far);
        let walk = |x: &Path| walk_links(x, &mut 0, &bad);
        // Direct, relative, and through a chain of links.
        symlink(&far, p.join("a")).unwrap();
        symlink("../far", p.join("rel")).unwrap();
        symlink("rel", p.join("chain")).unwrap();
        symlink(&ok, p.join("good")).unwrap();
        assert!(walk(&p.join("a/x")).is_err());
        assert!(walk(&p.join("a")).is_err());
        assert!(walk(&p.join("rel/x")).is_err());
        assert!(walk(&p.join("chain/x/y")).is_err());
        assert!(walk(&p.join("good/deep/new.txt")).is_ok());
        assert!(walk(&p.join("missing/a/x")).is_ok());
        // `..` is taken off the text first: proj/a/../good never looks through `a`.
        assert!(walk(&p.join("a/../good/deep")).is_ok());
        // A link inside a followed target that leads to the bad place is found too.
        symlink(&far, ok.join("back")).unwrap();
        assert!(walk(&p.join("good/back/x")).is_err());
        // Long chains and loops end with a refusal, not a hang.
        let mut prev = ok.clone();
        for i in 0..(MAX_LINK_HOPS + 2) {
            let l = p.join(format!("c{i}"));
            symlink(&prev, &l).unwrap();
            prev = l;
        }
        assert!(walk(&prev).is_err());
        assert!(walk(&p.join(format!("c{}", MAX_LINK_HOPS - 2))).is_ok());
        symlink(p.join("loop2"), p.join("loop1")).unwrap();
        symlink(p.join("loop1"), p.join("loop2")).unwrap();
        assert!(walk(&p.join("loop1/x")).is_err());
        // On macOS/Linux the real check changes nothing.
        assert!(check_links(&p.join("a/x")).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn no_remote_prefix_on_unix() {
        assert!(!remote_or_device_path(Path::new("//server/share/x")));
        assert!(!remote_or_device_path(Path::new("/x")));
    }

    #[cfg(unix)]
    #[test]
    fn open_nofollow_refuses_a_link_and_reports_the_real_path() {
        let (d, r, o) = setup();
        std::os::unix::fs::symlink(o.path().join("secret.txt"), d.path().join("f")).unwrap();
        let e = open_read_nofollow(&d.path().join("f")).unwrap_err();
        assert!(is_link_refusal(&e), "{e}");
        let f = open_read_nofollow(&r.path().join("src/a.txt")).unwrap();
        assert_eq!(opened_path(&f).unwrap(), r.path().join("src/a.txt"));
        assert!(path_is_open_file(&f, &r.path().join("src/a.txt")));
        std::fs::rename(r.path().join("src/a.txt"), r.path().join("src/b.txt")).unwrap();
        std::fs::write(r.path().join("src/a.txt"), "other").unwrap();
        assert!(!path_is_open_file(&f, &r.path().join("src/a.txt")));
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths() {
        let (d, r, o) = setup();
        // Streams, devices, trailing dots/spaces, other drives and network paths are refused.
        for bad in ["src/a.txt:hidden", "src/a.txt::$DATA", "NUL", "src/con.txt", "COM1", ".envrc.", ".git /config", "src\\a.txt:x", "C:x", "\\\\server\\share\\x", "\\\\?\\UNC\\server\\share\\x", "\\\\.\\pipe\\x"] {
            assert!(r.resolve_existing(bad).is_err(), "{bad}");
            assert!(r.resolve_for_write(bad).is_err(), "{bad}");
        }
        // Both separators, the plain and the \\?\ form of the root, any case.
        assert!(r.resolve_existing("src\\a.txt").is_ok());
        let plain = plain_windows_path(r.path()).to_string_lossy().into_owned();
        assert!(r.resolve_existing(&format!("{plain}\\src\\a.txt")).is_ok());
        assert!(r.resolve_existing(&format!("{}/src/a.txt", plain.to_uppercase())).is_ok());
        assert!(r.resolve_existing(&format!("{}\\src\\a.txt", r.path().display())).is_ok());
        assert!(r.resolve_existing(&format!("{plain}\\..\\x")).is_err());
        assert!(remote_or_device_path(Path::new("\\\\server\\share\\x")));
        assert!(remote_or_device_path(Path::new("//server/share/x")));
        assert!(remote_or_device_path(Path::new("\\\\.\\COM1")));
        assert!(!remote_or_device_path(Path::new("C:\\x")));
        assert!(!remote_or_device_path(Path::new("\\\\?\\C:\\x")));
        // A junction inside the project that points outside it (junctions need no admin rights).
        let st = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(d.path().join("jn"))
            .arg(o.path())
            .output()
            .unwrap();
        assert!(st.status.success(), "{}", String::from_utf8_lossy(&st.stderr));
        assert!(r.resolve_existing("jn/secret.txt").is_err());
        assert!(r.resolve_existing("jn").is_err());
        assert!(r.resolve_for_write("jn/new.txt").is_err());
        assert!(r.resolve_for_write("jn/sub/new.txt").is_err());
        let e = open_read_nofollow(&d.path().join("jn")).unwrap_err();
        assert!(is_link_refusal(&e) || e.kind() == std::io::ErrorKind::PermissionDenied, "{e}");
        // The real path of an open file is the canonical form (8.3 short names come back long).
        let f = open_read_nofollow(&r.path().join("src/a.txt")).unwrap();
        assert_eq!(opened_path(&f).unwrap(), std::fs::canonicalize(r.path().join("src/a.txt")).unwrap());
        assert!(path_is_open_file(&f, &r.path().join("src/a.txt")));
        assert!(!path_is_open_file(&f, &d.path().join("jn")));
    }

    /// A link in the project to a network share is refused WITHOUT being followed (following it would send the
    /// user's sign-in to that host). Making a symlink needs Developer Mode or admin rights: skipped without them.
    /// The address is a reserved TEST-NET one, so even a wrong follow reaches nobody.
    #[cfg(windows)]
    #[test]
    fn windows_network_links_are_refused_unfollowed() {
        let (d, r, _o) = setup();
        let unc = Path::new(r"\\192.0.2.1\share");
        if std::os::windows::fs::symlink_dir(unc, d.path().join("net")).is_ok() {
            let t0 = std::time::Instant::now();
            assert!(r.resolve_existing("net/x.txt").is_err());
            assert!(r.resolve_existing("net").is_err());
            assert!(r.resolve_for_write("net/new.txt").is_err());
            assert!(r.resolve_for_write("net/sub/new.txt").is_err());
            assert!(real_path(&d.path().join("net/x.txt")).is_err());
            // Refused from the link's text: no network wait (a follow would take seconds to time out).
            assert!(t0.elapsed() < std::time::Duration::from_secs(2), "{:?}", t0.elapsed());
            // Through a relative link to that link.
            if std::os::windows::fs::symlink_dir("net", d.path().join("hop")).is_ok() {
                assert!(r.resolve_existing("hop/x.txt").is_err());
            }
        }
        // A chain of junctions (no admin rights needed) longer than MAX_LINK_HOPS is refused; a short one works.
        let mut prev = d.path().join("src");
        for i in 0..(MAX_LINK_HOPS + 2) {
            let l = d.path().join(format!("j{i}"));
            let st = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&l).arg(&prev).output().unwrap();
            assert!(st.status.success(), "{}", String::from_utf8_lossy(&st.stderr));
            prev = l;
        }
        assert!(r.resolve_existing("j0/a.txt").is_ok());
        assert!(r.resolve_existing(&format!("j{}/a.txt", MAX_LINK_HOPS + 1)).is_err());
    }
}
