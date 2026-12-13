//! Private on-disk storage: `<data>/settings.json`, `<data>/projects.json`, `<data>/chats/<id>.json`.
//! Directories are 0700 and files 0600 on Unix; on Windows both are user + SYSTEM only (see `acl`). Writes are
//! atomic (temp file + rename) on every OS.
//!
//! ⚠️ "Unreadable" is never treated as "absent": a settings or projects file that exists but cannot be
//! parsed is an error, so a bad read can never be followed by a save that wipes the user's data.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::model::{Chat, ChatMeta, Project, Settings};
use crate::{Error, Result};

pub struct Store {
    dir: PathBuf,
}

/// Chat ids arrive from the webview. Only our own format (32 lowercase hex) may become a file name.
pub fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Store {
    pub fn open(dir: PathBuf) -> Result<Self> {
        make_private_dir(&dir)?;
        make_private_dir(&dir.join("chats"))?;
        Ok(Store { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn load_settings(&self) -> Result<Settings> {
        let mut s: Settings = read_json_or_default(&self.dir.join("settings.json"))?;
        // 40 steps (the first default) stopped real work half-way; it became 200.
        if !s.steps_v2 {
            if s.max_steps == 40 {
                s.max_steps = 200;
            }
            s.steps_v2 = true;
        }
        // 0.2.8: the one external server becomes the first saved connection (written back at once, so the
        // key is not kept in two places).
        if s.migrate_connections() {
            self.save_settings(&s)?;
            // It was the active engine: every existing chat answered through it, so they keep it (a chat with
            // Claude Code/Codex/Gemini as its model stays as it is).
            if let Some(api) = s.new_chat_api.clone() {
                self.give_chats_api(&api);
            }
        }
        Ok(s)
    }

    pub fn save_settings(&self, s: &Settings) -> Result<()> {
        write_private(&self.dir.join("settings.json"), &serde_json::to_vec_pretty(s)?)
    }

    pub fn load_projects(&self) -> Result<Vec<Project>> {
        read_json_or_default(&self.dir.join("projects.json"))
    }

    pub fn save_projects(&self, p: &[Project]) -> Result<()> {
        write_private(&self.dir.join("projects.json"), &serde_json::to_vec_pretty(p)?)
    }

    fn chat_path(&self, id: &str) -> Result<PathBuf> {
        if !valid_id(id) {
            return Err(Error::msg("bad chat id"));
        }
        Ok(self.dir.join("chats").join(format!("{id}.json")))
    }

    pub fn load_chat(&self, id: &str) -> Result<Chat> {
        let p = self.chat_path(id)?;
        Ok(serde_json::from_slice(&fs::read(p)?)?)
    }

    pub fn save_chat(&self, c: &Chat) -> Result<()> {
        let p = self.chat_path(&c.id)?;
        write_private(&p, &serde_json::to_vec(c)?)
    }

    pub fn delete_chat(&self, id: &str) -> Result<()> {
        let p = self.chat_path(id)?;
        match fs::remove_file(p) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Every readable chat, newest first. A chat file that cannot be parsed is skipped (and left alone).
    /// Sets `api` on every saved chat that has no model of its own yet (the 0.2.8 migration). Unreadable chats
    /// are left alone.
    fn give_chats_api(&self, api: &crate::model::ChatApi) {
        let Ok(dir) = fs::read_dir(self.dir.join("chats")) else { return };
        for e in dir.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let Some(id) = name.strip_suffix(".json") else { continue };
            if !valid_id(id) {
                continue;
            }
            if let Ok(mut c) = self.load_chat(id) {
                if c.agent.is_none() && c.api.is_none() {
                    c.api = Some(api.clone());
                    if let Err(e) = self.save_chat(&c) {
                        eprintln!("PhDeskAI: could not move chat {id} to the saved connection: {e}");
                    }
                }
            }
        }
    }

    pub fn list_chats(&self) -> Result<Vec<ChatMeta>> {
        let mut out = vec![];
        for e in fs::read_dir(self.dir.join("chats"))? {
            let e = e?;
            let name = e.file_name().to_string_lossy().to_string();
            let Some(id) = name.strip_suffix(".json") else { continue };
            if !valid_id(id) {
                continue;
            }
            if let Ok(bytes) = fs::read(e.path()) {
                if let Ok(c) = serde_json::from_slice::<Chat>(&bytes) {
                    out.push(ChatMeta::from(&c));
                }
            }
        }
        out.sort_by(|a, b| b.updated.cmp(&a.updated));
        Ok(out)
    }
}

fn read_json_or_default<T: serde::de::DeserializeOwned + Default>(p: &Path) -> Result<T> {
    match fs::read(p) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| Error::msg(format!("{} is damaged ({e}); fix or move it away", p.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e.into()),
    }
}

/// Makes the folder (and any missing parents) and makes it owner-only: 0700 on macOS/Linux; on Windows a
/// protected access list (nothing inherited from above) giving full control to the signed-in user and SYSTEM
/// only, inherited by everything created inside it.
pub fn make_private_dir(p: &Path) -> Result<()> {
    fs::create_dir_all(p)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(p, fs::Permissions::from_mode(0o700)).map_err(|e| not_private(p, e))?;
        check_unix_private(p)?;
    }
    #[cfg(windows)]
    acl::make_private(p, true).map_err(|e| not_private(p, e))?;
    Ok(())
}

/// The error when PhDeskAI's data (chats, API and SSH keys) can't be kept private on the drive it is on. Never
/// carried on silently: the drive's file system keeps no owner-only rights (Windows: FAT/exFAT, many network
/// shares; macOS/Linux: FAT/exFAT/NTFS mounts, some network mounts), so everything saved would be readable by
/// every user of the computer. The default places (%LOCALAPPDATA%, ~/Library/Application Support,
/// ~/.local/share) are always fine; this only shows when PHDESKAI_DATA_DIR points elsewhere.
fn not_private(p: &Path, e: std::io::Error) -> Error {
    #[cfg(windows)]
    let need = "PhDeskAI's data folder must be on an NTFS drive so it can be private";
    #[cfg(not(windows))]
    let need = "PhDeskAI's data folder must be on a drive that keeps file permissions (APFS, ext4, btrfs…) so it can be private";
    Error::msg(format!("{need}: {} ({e})", p.display()))
}

/// macOS/Linux: chmod "works" on FAT/exFAT and some network mounts without changing anything. The mode that is
/// really there now decides: nothing for the group or others.
#[cfg(unix)]
fn check_unix_private(p: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(p).map_err(|e| not_private(p, e))?.permissions().mode();
    if mode & 0o077 != 0 {
        return Err(not_private(p, std::io::Error::new(std::io::ErrorKind::Unsupported, format!("its rights stay {:o}", mode & 0o777))));
    }
    Ok(())
}

/// Makes an existing file owner-only (0600; on Windows the user and SYSTEM only).
pub fn set_private(p: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(p, fs::Permissions::from_mode(0o600)).map_err(|e| not_private(p, e))?;
        check_unix_private(p)?;
    }
    #[cfg(windows)]
    acl::make_private(p, false).map_err(|e| not_private(p, e))?;
    #[cfg(not(any(unix, windows)))]
    let _ = p;
    Ok(())
}

/// Owner-only files and folders on Windows.
///
/// Why an explicit access list: under %APPDATA% new files already inherit "user + SYSTEM + Administrators", but
/// PhDeskAI's data can live elsewhere (PHDESKAI_DATA_DIR, a folder on another drive), where Windows' defaults let every
/// signed-in user READ, or even change, what is created (e.g. "Authenticated Users: Modify" on new folders at
/// the top of a drive). The data holds API keys, SSH keys and chats, so the folders get the same meaning as
/// 0700: the user and SYSTEM, nothing inherited. Windows' own ssh also refuses keys others can read.
#[cfg(windows)]
mod acl {
    use std::fs::OpenOptions;
    use std::io;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, HANDLE};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        GetSecurityInfo, SetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorDacl, GetTokenInformation, TokenUser, ACL, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, READ_CONTROL, WRITE_DAC};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// A NUL-terminated wide string that LocalAlloc made, as a String; frees it.
    unsafe fn take_local_wstr(p: *mut u16) -> String {
        let mut n = 0;
        while unsafe { *p.add(n) } != 0 {
            n += 1;
        }
        let s = std::ffi::OsString::from_wide(unsafe { std::slice::from_raw_parts(p, n) }).to_string_lossy().into_owned();
        unsafe { LocalFree(p as _) };
        s
    }

    /// The signed-in user's SID ("S-1-5-21-…"), read once from this process's token.
    fn user_sid() -> io::Result<&'static str> {
        static SID: OnceLock<String> = OnceLock::new();
        if let Some(s) = SID.get() {
            return Ok(s);
        }
        let mut tok: HANDLE = std::ptr::null_mut();
        // SAFETY: plain Win32 calls with out-pointers to locals; the token handle is closed below.
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut len = 0u32;
            GetTokenInformation(tok, TokenUser, std::ptr::null_mut(), 0, &mut len);
            // u64 elements: the buffer is aligned for TOKEN_USER.
            let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
            let ok = GetTokenInformation(tok, TokenUser, buf.as_mut_ptr() as *mut _, (buf.len() * 8) as u32, &mut len);
            let err = io::Error::last_os_error();
            CloseHandle(tok);
            if ok == 0 {
                return Err(err);
            }
            let user = &*(buf.as_ptr() as *const TOKEN_USER);
            let mut s: *mut u16 = std::ptr::null_mut();
            if ConvertSidToStringSidW(user.User.Sid, &mut s) == 0 {
                return Err(io::Error::last_os_error());
            }
            let sid = take_local_wstr(s);
            Ok(SID.get_or_init(|| sid))
        }
    }

    /// The access list wanted, as SDDL: protected (P), full access (FA) for the user and SYSTEM (SY);
    /// inherited by files and folders inside (OICI) when it is a folder.
    fn wanted(dir: bool) -> io::Result<String> {
        let inh = if dir { "OICI" } else { "" };
        Ok(format!("D:P(A;{inh};FA;;;{})(A;{inh};FA;;;SY)", user_sid()?))
    }

    /// The access-list part of an SDDL string without its flags: "(A;…)(A;…)", plus whether it is protected.
    fn split(sddl: &str) -> (bool, &str) {
        let body = sddl.strip_prefix("D:").unwrap_or(sddl);
        let i = body.find('(').unwrap_or(body.len());
        (body[..i].contains('P'), &body[i..])
    }

    /// Filesystems without access lists (FAT, exFAT, some network shares): nothing there can be private, which
    /// is an ERROR for PhDeskAI's data (see `not_private`), never a success.
    fn unsupported(code: u32) -> bool {
        code == ERROR_NOT_SUPPORTED || code == ERROR_INVALID_FUNCTION
    }

    fn no_rights(code: u32) -> io::Error {
        io::Error::new(io::ErrorKind::Unsupported, format!("this drive keeps no access rights (Windows error {code})"))
    }

    pub fn make_private(p: &Path, dir: bool) -> io::Result<()> {
        let want = wanted(dir)?;
        // Through a handle (as chmod on a Mac, a link to the folder is followed).
        let f = OpenOptions::new().access_mode(READ_CONTROL | WRITE_DAC).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(p)?;
        let h = f.as_raw_handle() as HANDLE;
        // SAFETY: Win32 calls on an open handle; every LocalAlloc'd result is freed.
        unsafe {
            // Already exactly this list: nothing to do (this runs often).
            let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            let mut dacl: *mut ACL = std::ptr::null_mut();
            let r = GetSecurityInfo(h, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, std::ptr::null_mut(), std::ptr::null_mut(), &mut dacl, std::ptr::null_mut(), &mut sd);
            if r == 0 && !sd.is_null() {
                let mut s: *mut u16 = std::ptr::null_mut();
                let ok = ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut s, std::ptr::null_mut());
                LocalFree(sd as _);
                if ok != 0 && !s.is_null() {
                    let now = take_local_wstr(s);
                    let (np, nb) = split(&now);
                    let (_, wb) = split(&want);
                    if np && nb == wb {
                        return Ok(());
                    }
                }
            } else if unsupported(r) {
                return Err(no_rights(r));
            }
            let w = wide(&want);
            let mut new_sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(w.as_ptr(), SDDL_REVISION_1, &mut new_sd, std::ptr::null_mut()) == 0 {
                return Err(io::Error::last_os_error());
            }
            let (mut present, mut defaulted) = (0, 0);
            let mut new_dacl: *mut ACL = std::ptr::null_mut();
            if GetSecurityDescriptorDacl(new_sd, &mut present, &mut new_dacl, &mut defaulted) == 0 || present == 0 {
                let e = io::Error::last_os_error();
                LocalFree(new_sd as _);
                return Err(e);
            }
            let r = SetSecurityInfo(
                h,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                new_dacl,
                std::ptr::null(),
            );
            LocalFree(new_sd as _);
            if unsupported(r) {
                return Err(no_rights(r));
            }
            if r != 0 {
                return Err(io::Error::from_raw_os_error(r as i32));
            }
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn private_folders_and_files_are_user_and_system_only() {
            let d = tempfile::tempdir().unwrap();
            let dir = d.path().join("data");
            super::super::make_private_dir(&dir).unwrap();
            std::fs::write(dir.join("f.txt"), "x").unwrap();
            let sid = super::user_sid().unwrap();
            let read = |p: &std::path::Path| {
                let o = std::process::Command::new("icacls").arg(p).output().unwrap();
                String::from_utf8_lossy(&o.stdout).into_owned()
            };
            for p in [dir.clone(), dir.join("f.txt")] {
                let out = read(&p);
                // icacls names accounts: nothing inherited from %TEMP% (Administrators) and no other users.
                for other in ["BUILTIN\\Users", "BUILTIN\\Administrators", "Authenticated Users", "Everyone"] {
                    assert!(!out.contains(other), "{}: {out}", p.display());
                }
                assert!(out.contains("NT AUTHORITY\\SYSTEM"), "{out}");
            }
            assert!(sid.starts_with("S-1-"));
            // A second call finds it already right and changes nothing.
            super::super::make_private_dir(&dir).unwrap();
            super::super::set_private(&dir.join("f.txt")).unwrap();
            assert!(super::split("D:PAI(A;OICI;FA;;;SY)").0);
            assert_eq!(super::split("D:PAI(A;OICI;FA;;;SY)").1, "(A;OICI;FA;;;SY)");
        }
    }
}

/// Atomic, owner-only write.
pub fn write_private(p: &Path, data: &[u8]) -> Result<()> {
    let dir = p.parent().ok_or_else(|| Error::msg("no parent dir"))?;
    let tmp = dir.join(format!(".{}.tmp-{}", p.file_name().unwrap_or_default().to_string_lossy(), crate::new_id()));
    {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    if let Err(e) = fs::rename(&tmp, p) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Chat, ChatAgent, Settings};

    fn chat(agent: bool) -> Chat {
        let mut c: Chat = serde_json::from_str(r#"{"id":"x","project_id":null,"title":"t","mode":"chat","created":0,"updated":0,"messages":[]}"#).unwrap();
        c.id = crate::new_id();
        if agent {
            c.agent = Some(ChatAgent { id: "codex".into(), ..Default::default() });
        }
        c
    }

    #[test]
    fn a_folder_that_cannot_be_private_is_an_error_naming_it() {
        let e = not_private(Path::new("/x/data"), std::io::Error::new(std::io::ErrorKind::Unsupported, "no rights")).to_string();
        assert!(e.contains("PhDeskAI's data folder must be on") && e.contains("so it can be private") && e.contains("/x/data"), "{e}");
        // A normal folder passes, and really is owner-only afterwards.
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("data");
        make_private_dir(&p).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o700);
            fs::write(p.join("f"), "x").unwrap();
            set_private(&p.join("f")).unwrap();
            assert_eq!(fs::metadata(p.join("f")).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn external_server_chats_move_to_the_connection_once() {
        let dir = tempfile::tempdir().unwrap();
        let st = Store::open(dir.path().to_path_buf()).unwrap();
        let (plain, codex) = (chat(false), chat(true));
        st.save_chat(&plain).unwrap();
        st.save_chat(&codex).unwrap();
        let old = Settings { engine: "external".into(), base_url: "https://api.groq.com/openai/v1".into(), api_key: "k".into(), ..Default::default() };
        st.save_settings(&old).unwrap();
        let s = st.load_settings().unwrap();
        let conn = s.connections[0].id.clone();
        assert_eq!(st.load_chat(&plain.id).unwrap().api.map(|a| a.conn), Some(conn));
        assert!(st.load_chat(&codex.id).unwrap().api.is_none(), "a chat with its own AI keeps it");
        // Saved with the flag: a second start changes nothing.
        let again = st.load_settings().unwrap();
        assert_eq!(again.connections.len(), 1);
        assert!(again.api_key.is_empty());
    }
}
