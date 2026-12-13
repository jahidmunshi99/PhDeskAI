//! Dev servers per project: saved commands (name, command, port, folder) that the user starts and stops from
//! the browser panel's Servers menu, plus the entries of the project's own `.claude/launch.json`.
//!
//! Rules:
//! - A server runs as a background task in the project folder (or a subfolder inside it); all stop on quit.
//! - A saved server was added by the user (or by the AI after a card showing the exact command), so starting
//!   it later needs no card.
//! - A `launch.json` entry comes from the project's files, not from the user: it asks once before its first
//!   run, and again whenever its command or folder changed.
//! - Only `http://localhost:<port>` is ever opened for a server.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::tasks::{Task, Tasks};
use crate::{Error, Result};

const MAX_SERVERS: usize = 20;
const MAX_COMMAND: usize = 2_000;
/// Id prefix of entries that come from `.claude/launch.json`.
const LAUNCH: &str = "launch:";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DevServer {
    pub id: String,
    pub name: String,
    pub command: String,
    pub port: u16,
    /// Folder inside the project to run in ("" = the project folder).
    #[serde(default)]
    pub folder: String,
}

/// What the window and the model see.
#[derive(Debug, Clone, Serialize)]
pub struct ServerView {
    pub id: String,
    pub name: String,
    pub command: String,
    pub port: u16,
    pub folder: String,
    /// "saved" or "launch.json".
    pub source: &'static str,
    pub running: bool,
    /// Something answers on the port (this server, or another program already using it).
    pub answering: bool,
    pub url: String,
    /// A launch.json entry that must be approved before it runs (new, or its command changed).
    pub needs_ok: bool,
    pub task_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ServerForm {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub command: String,
    pub port: u16,
    #[serde(default)]
    pub folder: String,
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    projects: HashMap<String, Vec<DevServer>>,
    /// project id → launch.json entry name → fingerprint of the command + folder the user approved.
    #[serde(default)]
    approved: HashMap<String, HashMap<String, String>>,
}

pub struct DevServers {
    file: PathBuf,
    saved: Mutex<Saved>,
    tasks: Arc<Tasks>,
    /// "project|server id" → its task.
    running: Mutex<HashMap<String, Arc<Task>>>,
}

pub fn url_of(port: u16) -> String {
    format!("http://localhost:{port}/")
}

/// Something accepts connections on localhost:port (IPv4 or IPv6).
pub fn answering(port: u16) -> bool {
    use std::net::{SocketAddr, TcpStream};
    let t = std::time::Duration::from_millis(250);
    ["127.0.0.1", "[::1]"].iter().any(|h| format!("{h}:{port}").parse::<SocketAddr>().is_ok_and(|a| TcpStream::connect_timeout(&a, t).is_ok()))
}

/// What an approval of a launch.json entry is bound to: the exact command and folder that were shown.
pub fn fingerprint(command: &str, folder: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(command.as_bytes());
    h.update([0]);
    h.update(folder.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// One argument quoted for the shell PhDeskAI runs commands in.
fn quote(a: &str) -> String {
    let plain = !a.is_empty() && a.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=@+,%".contains(c));
    if plain {
        return a.to_string();
    }
    if cfg!(windows) {
        // PowerShell: single quotes, a quote inside doubled.
        format!("'{}'", a.replace('\'', "''"))
    } else {
        format!("'{}'", a.replace('\'', "'\\''"))
    }
}

/// The servers listed in `<root>/.claude/launch.json` (Claude Code's format). Bad entries are skipped.
pub fn read_launch(root: &Path) -> Vec<DevServer> {
    let p = root.join(".claude").join("launch.json");
    // Not through a link: the file must really be inside the project.
    let Ok(f) = crate::paths::open_read_nofollow(&p) else { return vec![] };
    let mut text = String::new();
    use std::io::Read;
    if f.take(256 * 1024).read_to_string(&mut text).is_err() {
        return vec![];
    }
    let Ok(v) = serde_json::from_str::<Value>(&text) else { return vec![] };
    let mut out = Vec::new();
    for c in v.get("configurations").and_then(|c| c.as_array()).into_iter().flatten() {
        let name = c.get("name").and_then(|x| x.as_str()).unwrap_or("").trim();
        let exe = c.get("runtimeExecutable").and_then(|x| x.as_str()).unwrap_or("").trim();
        if name.is_empty() || exe.is_empty() || name.chars().count() > 60 {
            continue;
        }
        let args: Vec<String> = c.get("runtimeArgs").and_then(|a| a.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(quote)).collect()).unwrap_or_default();
        let mut command = quote(exe);
        for a in args {
            command.push(' ');
            command.push_str(&a);
        }
        let port = c.get("port").and_then(|x| x.as_u64()).filter(|p| (1..=65535).contains(p));
        let Some(port) = port else { continue };
        let folder = c.get("cwd").and_then(|x| x.as_str()).unwrap_or("").trim().trim_start_matches("./").trim_end_matches('/').to_string();
        if command.len() > MAX_COMMAND || command.contains('\n') {
            continue;
        }
        out.push(DevServer { id: format!("{LAUNCH}{name}"), name: name.to_string(), command, port: port as u16, folder });
        if out.len() >= MAX_SERVERS {
            break;
        }
    }
    out
}

fn check_form(f: &ServerForm) -> Result<()> {
    let name = f.name.trim();
    if name.is_empty() || name.chars().count() > 40 {
        return Err(Error::msg("Give the server a name (up to 40 characters)."));
    }
    let cmd = f.command.trim();
    if cmd.is_empty() || cmd.len() > MAX_COMMAND || cmd.contains('\n') || cmd.contains('\0') {
        return Err(Error::msg("The command must be one line (up to 2,000 characters)."));
    }
    if f.port == 0 {
        return Err(Error::msg("Give the port the server listens on (1–65535)."));
    }
    let folder = f.folder.trim();
    if folder.starts_with('/') || folder.starts_with('\\') || folder.contains(':') || folder.split(['/', '\\']).any(|p| p == "..") {
        return Err(Error::msg("The folder must be inside the project (for example `web` or `apps/site`)."));
    }
    Ok(())
}

impl DevServers {
    pub fn open(data_dir: &Path, tasks: Arc<Tasks>) -> Arc<Self> {
        let file = data_dir.join("devservers.json");
        let saved = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Arc::new(DevServers { file, saved: Mutex::new(saved), tasks, running: Mutex::new(HashMap::new()) })
    }

    fn write(&self, s: &Saved) -> Result<()> {
        crate::store::write_private(&self.file, &serde_json::to_vec_pretty(s)?)
    }

    fn key(pid: &str, id: &str) -> String {
        format!("{pid}|{id}")
    }

    /// Saved servers first, then launch.json entries whose name is not already saved.
    fn entries(&self, pid: &str, root: &Path) -> Vec<DevServer> {
        let mut all = self.saved.lock().unwrap().projects.get(pid).cloned().unwrap_or_default();
        for l in read_launch(root) {
            if !all.iter().any(|s| s.name.eq_ignore_ascii_case(&l.name)) {
                all.push(l);
            }
        }
        all
    }

    fn task_of(&self, pid: &str, id: &str) -> Option<Arc<Task>> {
        let mut r = self.running.lock().unwrap();
        let k = Self::key(pid, id);
        match r.get(&k) {
            Some(t) if t.running() => Some(t.clone()),
            Some(_) => {
                r.remove(&k);
                None
            }
            None => None,
        }
    }

    fn needs_ok(&self, pid: &str, s: &DevServer) -> bool {
        s.id.starts_with(LAUNCH)
            && self.saved.lock().unwrap().approved.get(pid).and_then(|m| m.get(&s.name)) != Some(&fingerprint(&s.command, &s.folder))
    }

    pub fn list(&self, pid: &str, root: &Path) -> Vec<ServerView> {
        self.entries(pid, root)
            .into_iter()
            .map(|s| {
                let task = self.task_of(pid, &s.id);
                ServerView {
                    needs_ok: self.needs_ok(pid, &s),
                    source: if s.id.starts_with(LAUNCH) { "launch.json" } else { "saved" },
                    running: task.is_some(),
                    answering: answering(s.port),
                    url: url_of(s.port),
                    task_id: task.map(|t| t.id.clone()),
                    id: s.id,
                    name: s.name,
                    command: s.command,
                    port: s.port,
                    folder: s.folder,
                }
            })
            .collect()
    }

    /// Finds a server by id or (case-insensitive) name.
    pub fn find(&self, pid: &str, root: &Path, which: &str) -> Option<DevServer> {
        let w = which.trim();
        self.entries(pid, root).into_iter().find(|s| s.id == w || s.name.eq_ignore_ascii_case(w))
    }

    /// Adds or changes a saved server. Returns its id.
    pub fn save(&self, pid: &str, f: &ServerForm) -> Result<String> {
        check_form(f)?;
        let mut s = self.saved.lock().unwrap();
        let list = s.projects.entry(pid.to_string()).or_default();
        let name = f.name.trim().to_string();
        let id = f.id.clone().filter(|i| !i.starts_with(LAUNCH) && list.iter().any(|x| &x.id == i));
        if list.iter().any(|x| x.name.eq_ignore_ascii_case(&name) && Some(&x.id) != id.as_ref()) {
            return Err(Error::msg(format!("A server named \"{name}\" is already saved in this project.")));
        }
        let entry = DevServer {
            id: id.clone().unwrap_or_else(|| crate::new_id().chars().take(8).collect()),
            name,
            command: f.command.trim().to_string(),
            port: f.port,
            folder: f.folder.trim().trim_start_matches("./").trim_end_matches(['/', '\\']).to_string(),
        };
        let new_id = entry.id.clone();
        match list.iter_mut().find(|x| Some(&x.id) == id.as_ref()) {
            Some(x) => *x = entry,
            None => {
                if list.len() >= MAX_SERVERS {
                    return Err(Error::msg(format!("A project can keep up to {MAX_SERVERS} servers.")));
                }
                list.push(entry)
            }
        }
        self.write(&s)?;
        Ok(new_id)
    }

    /// Removes a saved server (stopping it first). launch.json entries can't be removed here.
    pub fn delete(&self, pid: &str, id: &str) -> Result<()> {
        if id.starts_with(LAUNCH) {
            return Err(Error::msg("This server comes from the project's .claude/launch.json; change that file to remove it."));
        }
        self.stop(pid, id);
        let mut s = self.saved.lock().unwrap();
        if let Some(l) = s.projects.get_mut(pid) {
            l.retain(|x| x.id != id);
        }
        self.write(&s)
    }

    /// Starts a server. A launch.json entry that is not approved yet fails with `NeedsOk` unless `approve`.
    pub fn start(&self, pid: &str, root: &crate::paths::ProjectRoot, id: &str, approve: Option<&str>, cancel: &tokio_util::sync::CancellationToken) -> Result<Arc<Task>> {
        let s = self.find(pid, root.path(), id).ok_or_else(|| Error::msg(format!("no server `{id}` in this project")))?;
        if let Some(t) = self.task_of(pid, &s.id) {
            return Ok(t);
        }
        if self.needs_ok(pid, &s) {
            let key = fingerprint(&s.command, &s.folder);
            match approve {
                // Answered as `NEEDS_OK key\nfolder\ncommand`: the window shows those and sends the key back.
                None => return Err(Error::msg(format!("{NEEDS_OK}{key}\n{}\n{}", s.folder, s.command))),
                // The entry changed while the user was being asked: what runs must be what they saw.
                Some(k) if k != key => return Err(Error::msg("the server's command or folder changed while you were asked; start it again to see the new one")),
                Some(_) => {}
            }
            let mut sv = self.saved.lock().unwrap();
            sv.approved.entry(pid.to_string()).or_default().insert(s.name.clone(), fingerprint(&s.command, &s.folder));
            self.write(&sv)?;
        }
        let cwd = if s.folder.is_empty() { root.path().to_path_buf() } else { root.resolve_existing(&s.folder)? };
        if !cwd.is_dir() {
            return Err(Error::msg(format!("`{}` is not a folder in this project", s.folder)));
        }
        let cwd = crate::paths::plain(&cwd);
        let t = self.tasks.start(&format!("devserver:{pid}"), &s.command, &format!("Server: {}", s.name), &cwd, cancel)?;
        self.running.lock().unwrap().insert(Self::key(pid, &s.id), t.clone());
        Ok(t)
    }

    pub fn stop(&self, pid: &str, id: &str) -> bool {
        match self.running.lock().unwrap().remove(&Self::key(pid, id)) {
            Some(t) => self.tasks.stop(&t.id),
            None => false,
        }
    }

    /// Stops every server of a project; returns how many were running.
    pub fn stop_all(&self, pid: &str) -> usize {
        let prefix = format!("{pid}|");
        let mut r = self.running.lock().unwrap();
        let keys: Vec<String> = r.keys().filter(|k| k.starts_with(&prefix)).cloned().collect();
        let mut n = 0;
        for k in keys {
            if let Some(t) = r.remove(&k) {
                if t.running() {
                    n += 1;
                }
                self.tasks.stop(&t.id);
            }
        }
        n
    }

    /// The servers of a project removed from PhDeskAI: forget them.
    pub fn forget_project(&self, pid: &str) {
        self.stop_all(pid);
        let mut s = self.saved.lock().unwrap();
        let a = s.projects.remove(pid).is_some();
        let b = s.approved.remove(pid).is_some();
        if a || b {
            let _ = self.write(&s);
        }
    }
}

/// Error text prefix of a start that needs the user's OK; the command follows.
pub const NEEDS_OK: &str = "needs approval: ";

pub fn is_devserver_tool(name: &str) -> bool {
    matches!(name, "dev_server_list" | "dev_server_start" | "dev_server_stop" | "dev_server_add")
}

/// The model's tools. `work` = it may start, stop and add (reading the list is always offered in a project).
pub fn definitions(work: bool) -> Vec<Value> {
    use serde_json::json;
    let mut v = vec![json!({"type":"function","function":{
        "name":"dev_server_list",
        "description":"List this project's dev servers (saved by the user, or from .claude/launch.json): name, command, port, whether it runs and whether its port answers.",
        "parameters":{"type":"object","properties":{}}}})];
    if work {
        v.push(json!({"type":"function","function":{
            "name":"dev_server_start",
            "description":"Start one of this project's dev servers by name (see dev_server_list). It runs in the background; you get its first output and its address http://localhost:<port>/ once it answers. Open that address with the browser tools to check the site.",
            "parameters":{"type":"object","properties":{"name":{"type":"string"}},"required":["name"]}}}));
        v.push(json!({"type":"function","function":{
            "name":"dev_server_stop",
            "description":"Stop one of this project's dev servers by name.",
            "parameters":{"type":"object","properties":{"name":{"type":"string"}},"required":["name"]}}}));
        v.push(json!({"type":"function","function":{
            "name":"dev_server_add",
            "description":"Save a new dev server for this project (the user approves the exact command first). Use it when the project has no saved server for what you need to run, e.g. name \"web\", command \"npm run dev\", port 3000. Afterwards start it with dev_server_start.",
            "parameters":{"type":"object","properties":{
                "name":{"type":"string"},
                "command":{"type":"string","description":"One line, run in the folder below"},
                "port":{"type":"integer","description":"The port it listens on"},
                "folder":{"type":"string","description":"Subfolder of the project to run in; empty = the project folder"}},
                "required":["name","command","port"]}}}));
    }
    v
}

pub fn describe(list: &[ServerView]) -> String {
    if list.is_empty() {
        return "No dev servers are saved for this project (add one with dev_server_add).".into();
    }
    list.iter()
        .map(|s| {
            let state = match (s.running, s.answering) {
                (true, true) => format!("running, answers at {}", s.url),
                (true, false) => "starting (port not answering yet)".to_string(),
                (false, true) => format!("not started by PhDeskAI, but something already answers at {}", s.url),
                (false, false) => "stopped".to_string(),
            };
            let from = if s.source == "launch.json" { " [from .claude/launch.json]" } else { "" };
            let dir = if s.folder.is_empty() { String::new() } else { format!(" in {}", s.folder) };
            format!("- {}: `{}`{dir}, port {} — {state}{from}", s.name, s.command, s.port)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("phdeskai-devsrv-{name}-{}", crate::new_id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn launch_json_is_read_and_quoted() {
        let root = tmp("launch");
        std::fs::create_dir_all(root.join(".claude")).unwrap();
        std::fs::write(
            root.join(".claude/launch.json"),
            r#"{"version":"0.0.1","configurations":[
                {"name":"web","runtimeExecutable":"npm","runtimeArgs":["run","dev","--","-p","3000"],"port":3000},
                {"name":"odd","runtimeExecutable":"node","runtimeArgs":["a b.js","it's"],"port":4000,"cwd":"./site/"},
                {"name":"noport","runtimeExecutable":"x"},
                {"name":"","runtimeExecutable":"x","port":1}]}"#,
        )
        .unwrap();
        let l = read_launch(&root);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].command, "npm run dev -- -p 3000");
        assert_eq!(l[0].id, "launch:web");
        #[cfg(unix)]
        assert_eq!(l[1].command, "node 'a b.js' 'it'\\''s'");
        assert_eq!(l[1].folder, "site");
    }

    #[test]
    fn saved_servers_and_launch_approval() {
        let data = tmp("data");
        let rootd = tmp("root");
        std::fs::create_dir_all(rootd.join(".claude")).unwrap();
        std::fs::write(rootd.join(".claude/launch.json"), r#"{"configurations":[{"name":"api","runtimeExecutable":"sleep","runtimeArgs":["30"],"port":59871}]}"#).unwrap();
        let root = crate::paths::ProjectRoot::new(rootd.to_str().unwrap()).unwrap();
        let ds = DevServers::open(&data, Tasks::new());
        let bad = ServerForm { id: None, name: "x".into(), command: "ls".into(), port: 3000, folder: "../up".into() };
        assert!(ds.save("p", &bad).is_err());
        let id = ds.save("p", &ServerForm { id: None, name: "Web".into(), command: "sleep 30".into(), port: 59872, folder: "".into() }).unwrap();
        assert!(ds.save("p", &ServerForm { id: None, name: "web".into(), command: "ls".into(), port: 1, folder: "".into() }).is_err(), "same name twice");
        let l = ds.list("p", root.path());
        assert_eq!(l.len(), 2);
        assert!(!l[0].needs_ok && l[1].needs_ok);
        // launch.json entry: refused until approved, then runs.
        let c = tokio_util::sync::CancellationToken::new();
        let e = ds.start("p", &root, "api", None, &c).err().unwrap().to_string();
        assert!(e.contains(NEEDS_OK) && e.contains("sleep 30"));
        let key = e.strip_prefix(NEEDS_OK).unwrap().lines().next().unwrap().to_string();
        assert!(ds.start("p", &root, "api", Some("0000"), &c).is_err(), "a key for another command is refused");
        let t = ds.start("p", &root, "api", Some(&key), &c).unwrap();
        assert!(t.running());
        assert!(!ds.list("p", root.path())[1].needs_ok);
        // The command changes → asks again.
        std::fs::write(rootd.join(".claude/launch.json"), r#"{"configurations":[{"name":"api","runtimeExecutable":"sleep","runtimeArgs":["31"],"port":59871}]}"#).unwrap();
        assert!(ds.list("p", root.path())[1].needs_ok);
        // Saved: runs without approval; starting twice gives the same task.
        let a = ds.start("p", &root, "web", None, &c).unwrap();
        let b = ds.start("p", &root, &id, None, &c).unwrap();
        assert_eq!(a.id, b.id);
        assert_eq!(ds.stop_all("p"), 2);
        assert!(!ds.list("p", root.path()).iter().any(|s| s.running));
        // Kept across a restart.
        let again = DevServers::open(&data, Tasks::new());
        assert_eq!(again.list("p", root.path())[0].name, "Web");
        again.delete("p", &id).unwrap();
        assert!(again.delete("p", "launch:api").is_err());
    }
}
