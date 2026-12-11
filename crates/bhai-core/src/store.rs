//! Private on-disk storage: `<data>/settings.json`, `<data>/projects.json`, `<data>/chats/<id>.json`.
//! Directories are 0700 and files 0600 on Unix. Writes are atomic (temp file + rename).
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
                        eprintln!("BHAI: could not move chat {id} to the saved connection: {e}");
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

pub fn make_private_dir(p: &Path) -> Result<()> {
    fs::create_dir_all(p)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(p, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Makes an existing file owner-only (0600).
pub fn set_private(p: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(p, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = p;
    Ok(())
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
