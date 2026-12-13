//! Plugins (his "1/a, 2/a", 2026-12-11): a plugin is a package of skills + slash commands + connectors (MCP servers),
//! in Claude Code's layout: `<plugin>/.claude-plugin/plugin.json`, `skills/<name>/SKILL.md`, `commands/*.md`,
//! `.mcp.json`.
//!
//! - Found in Claude Code's plugin folder (`~/.claude/plugins`), a picked folder, or a `.zip` (unpacked with the
//!   zip-slip-safe unpacker into `<data>/plugins/`). Every part is listed UNTICKED; the user picks.
//! - Skills are copied into PhDeskAI's skills; commands become skills too (so `/name` works). Connectors are added
//!   switched OFF. Hooks and agents are never imported: nothing in a plugin runs on install.
//! - `<data>/plugins.json` (0600) remembers what each install added, so a plugin can be removed as a whole.

use crate::memory::{MemoryStore, Scope};
use crate::store::{make_private_dir, write_private};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

const MAX_PLUGINS: usize = 100;
const MAX_VISITS: usize = 5_000;
const MAX_FILE: u64 = 1_000_000;

#[derive(Debug, Clone, Serialize)]
pub struct Part {
    pub id: usize,
    /// "skill" | "command" | "connector"
    pub kind: String,
    pub name: String,
    pub description: String,
    /// Written for Claude only (its own tools): shown with a note.
    pub claude_only: bool,
    #[serde(skip)]
    path: PathBuf,
    #[serde(skip)]
    connector: Option<crate::mcp::ServerForm>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Found {
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    /// Shown, never imported.
    pub skipped: Vec<String>,
    pub parts: Vec<Part>,
    #[serde(skip)]
    pub dir: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Installed {
    pub name: String,
    pub version: String,
    pub source: String,
    pub skills: Vec<String>,
    pub connectors: Vec<String>,
    pub added: i64,
    /// Where its skills went.
    pub scope: Scope,
    pub project: Option<String>,
}

fn real_dir(p: &Path) -> bool {
    fs::symlink_metadata(p).map(|m| m.is_dir()).unwrap_or(false)
}

fn read_small(p: &Path) -> Option<String> {
    let m = fs::symlink_metadata(p).ok()?;
    if !m.is_file() || m.len() > MAX_FILE {
        return None;
    }
    fs::read_to_string(p).ok()
}

fn claude_only(body: &str) -> bool {
    ["mcp__", "ToolSearch", "${CLAUDE_PLUGIN_ROOT}", "allowed-tools", "Task tool", "subagent"].iter().any(|w| body.contains(w))
}

/// Every plugin folder at most 5 folders below `from` (or `from` itself). Links are never followed.
pub fn scan(from: &Path) -> Vec<Found> {
    let mut out = vec![];
    let mut stack = vec![(from.to_path_buf(), 0usize)];
    let mut visits = 0;
    while let Some((dir, depth)) = stack.pop() {
        visits += 1;
        if out.len() >= MAX_PLUGINS || visits > MAX_VISITS {
            break;
        }
        if let Some(f) = read_plugin(&dir) {
            // The same plugin twice (Claude keeps old versions): the newest wins.
            if let Some(i) = out.iter().position(|o: &Found| o.name == f.name) {
                if version_key(&f.version) > version_key(&out[i].version) {
                    out[i] = f;
                }
            } else {
                out.push(f);
            }
            continue;
        }
        if depth >= 5 {
            continue;
        }
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        let mut subs: Vec<PathBuf> = rd.flatten().take(500).map(|e| e.path()).filter(|p| real_dir(p)).collect();
        subs.sort();
        stack.extend(subs.into_iter().rev().map(|p| (p, depth + 1)));
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// The plugins installed in Claude Code (`<plugins>/cache` and `<plugins>/synced`), not its marketplace catalogues.
pub fn scan_installed_claude(plugins: &Path) -> Vec<Found> {
    let mut out: Vec<Found> = vec![];
    for sub in ["cache", "synced"] {
        for f in scan(&plugins.join(sub)) {
            if !out.iter().any(|o| o.name == f.name) {
                out.push(f);
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn version_key(v: &str) -> Vec<u64> {
    v.split(|c: char| !c.is_ascii_digit()).filter_map(|x| x.parse().ok()).collect()
}

fn read_plugin(dir: &Path) -> Option<Found> {
    let meta: serde_json::Value = serde_json::from_str(&read_small(&dir.join(".claude-plugin").join("plugin.json"))?).ok()?;
    let s = |k: &str| meta.get(k).and_then(|v| v.as_str()).unwrap_or("").chars().take(300).collect::<String>();
    let name = crate::memory::slug(&s("name")).or_else(|| dir.file_name().and_then(|n| n.to_str()).and_then(crate::memory::slug))?;
    let author = meta.get("author").and_then(|a| a.get("name").or(Some(a))).and_then(|a| a.as_str()).unwrap_or("").chars().take(100).collect();
    let mut parts = vec![];
    for sk in crate::import::scan_skills(&dir.join("skills")) {
        parts.push(Part { id: 0, kind: "skill".into(), claude_only: sk.claude_only, name: sk.name, description: sk.description, path: sk.dir, connector: None });
    }
    if let Ok(rd) = fs::read_dir(dir.join("commands")) {
        let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "md")).collect();
        files.sort();
        for f in files.into_iter().take(100) {
            let Some(text) = read_small(&f) else { continue };
            let (kv, body) = crate::memory::parse(&text);
            let Some(name) = f.file_stem().and_then(|n| n.to_str()).and_then(crate::memory::slug) else { continue };
            if body.trim().is_empty() {
                continue;
            }
            let desc = kv.iter().find(|(k, _)| k == "description").map(|(_, v)| v.chars().take(300).collect()).unwrap_or_default();
            parts.push(Part { id: 0, kind: "command".into(), claude_only: claude_only(&text), name, description: desc, path: f, connector: None });
        }
    }
    for c in crate::mcp::scan_plugin_mcp(dir, &name) {
        let form = c.form.clone().map(|f| f.0);
        parts.push(Part { id: 0, kind: "connector".into(), claude_only: false, description: format!("{} · {}", if c.kind == "stdio" { "local" } else { "online" }, c.detail), name: c.name, path: PathBuf::new(), connector: form });
    }
    for (i, p) in parts.iter_mut().enumerate() {
        p.id = i;
    }
    let skipped = ["hooks", "agents", "scripts"].iter().filter(|d| real_dir(&dir.join(d))).map(|d| d.to_string()).collect();
    Some(Found { name, version: s("version"), description: s("description"), author, skipped, parts, dir: dir.to_path_buf() })
}

/// A command file as a skill: its text, with `$ARGUMENTS` explained (PhDeskAI passes what follows `/name`).
fn command_as_skill(path: &Path) -> Option<(String, String)> {
    let text = read_small(path)?;
    let (kv, body) = crate::memory::parse(&text);
    let desc = kv.iter().find(|(k, _)| k == "description").map(|(_, v)| v.clone()).unwrap_or_default();
    let body = body.replace("$ARGUMENTS", "(the text the user wrote after the command)");
    Some((desc, body))
}

pub struct Plugins {
    file: PathBuf,
    pub dir: PathBuf,
}

impl Plugins {
    pub fn new(data: &Path) -> Self {
        Plugins { file: data.join("plugins.json"), dir: data.join("plugins") }
    }

    pub fn list(&self) -> Vec<Installed> {
        fs::read_to_string(&self.file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    fn write(&self, all: &[Installed]) -> Result<()> {
        if let Some(d) = self.file.parent() {
            make_private_dir(d)?;
        }
        write_private(&self.file, serde_json::to_string_pretty(all)?.as_bytes())
    }

    /// Unpacks a plugin `.zip` into `<data>/plugins/` and returns the plugins inside it.
    pub fn unpack(&self, zip: &Path) -> Result<Vec<Found>> {
        make_private_dir(&self.dir)?;
        let plan = crate::unzip::plan(zip)?;
        let r = crate::unzip::extract(zip, &self.dir, &plan, &|| false, &|_, _| {})?;
        let found = scan(&r.folder);
        if found.is_empty() {
            let _ = fs::remove_dir_all(&r.folder);
            return Err(Error::msg("no plugin in that file (it needs .claude-plugin/plugin.json)"));
        }
        Ok(found)
    }

    /// Adds the picked parts of `f`: skills (commands as skills) into `scope`, connectors switched off.
    pub fn install(&self, f: &Found, picks: &[usize], mem: &MemoryStore, scope: &Scope, project: Option<&str>, mcp: &crate::mcp::Store, tmp: &Path) -> Result<Installed> {
        // A second install would lose track of what the first one added (its connectors could then never be removed).
        if self.list().iter().any(|x| x.name == f.name) {
            self.drop_unused(&f.dir, &self.list());
            return Err(Error::msg(format!("the {} plugin is installed already: remove it first to install it again", f.name)));
        }
        let chosen: Vec<&Part> = f.parts.iter().filter(|p| picks.contains(&p.id)).collect();
        if chosen.is_empty() {
            return Err(Error::msg("nothing ticked"));
        }
        let mut skill_dirs: Vec<PathBuf> = chosen.iter().filter(|p| p.kind == "skill").map(|p| p.path.clone()).collect();
        // Commands become skills: written to a private temp folder, imported like any skill, then removed.
        let stage = tmp.join(format!("plugin-{}", crate::new_id()));
        for p in chosen.iter().filter(|p| p.kind == "command") {
            let Some((desc, body)) = command_as_skill(&p.path) else { continue };
            let d = stage.join(&p.name);
            make_private_dir(&d)?;
            let desc = if desc.is_empty() { format!("/{} from the {} plugin", p.name, f.name) } else { desc };
            let text = format!("---\nname: {}\ndescription: {}\n---\n{}", p.name, desc.replace('\n', " "), body);
            write_private(&d.join("SKILL.md"), text.as_bytes())?;
            skill_dirs.push(d);
        }
        let skills = if skill_dirs.is_empty() { Ok(vec![]) } else { mem.import_skill_dirs(&skill_dirs, scope, project) };
        let _ = fs::remove_dir_all(&stage);
        let skills = skills?;
        let mut connectors = vec![];
        let have: Vec<String> = mcp.list().iter().map(|c| c.name.to_lowercase()).collect();
        for p in chosen.iter().filter(|p| p.kind == "connector") {
            let Some(mut form) = p.connector.clone() else { continue };
            if have.contains(&form.name.to_lowercase()) {
                form.name = format!("{}-{}", f.name, form.name).chars().take(40).collect();
            }
            form.enabled = false;
            if let Ok(c) = mcp.save(form) {
                connectors.push(c.id);
            }
        }
        let inst = Installed { name: f.name.clone(), version: f.version.clone(), source: f.dir.display().to_string(), skills, connectors, added: crate::now_ms(), scope: scope.clone(), project: project.map(String::from) };
        let mut all = self.list();
        all.retain(|x| x.name != inst.name);
        all.push(inst.clone());
        self.write(&all)?;
        Ok(inst)
    }

    /// An unpacked zip lives in PhDeskAI's own plugin folder: removed once no installed plugin comes from it (one zip can
    /// hold several plugins).
    fn drop_unused(&self, src: &Path, installed: &[Installed]) {
        if !src.starts_with(&self.dir) || src == self.dir {
            return;
        }
        let Some(top) = src.strip_prefix(&self.dir).ok().and_then(|r| r.components().next()) else { return };
        let top = self.dir.join(top.as_os_str());
        if installed.iter().any(|x| PathBuf::from(&x.source).starts_with(&top)) {
            return;
        }
        let _ = crate::tools::remove_tree_no_follow(&top);
    }

    /// Removes what the plugin added (its skills in `scope`, its connectors) and forgets it.
    pub fn remove(&self, name: &str, mem: &MemoryStore, mcp: &crate::mcp::Store) -> Result<Vec<String>> {
        let mut all = self.list();
        let Some(i) = all.iter().position(|x| x.name == name) else { return Err(Error::msg("that plugin is not installed")) };
        let p = all.remove(i);
        for s in &p.skills {
            let _ = mem.delete_skill(&p.scope, p.project.as_deref(), s);
        }
        for c in &p.connectors {
            let _ = mcp.delete(c);
        }
        self.write(&all)?;
        self.drop_unused(&PathBuf::from(&p.source), &all);
        Ok(p.connectors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin(root: &Path) {
        let p = root.join("cache/acme/tools/1.0.0");
        fs::create_dir_all(p.join(".claude-plugin")).unwrap();
        fs::write(p.join(".claude-plugin/plugin.json"), r#"{"name":"tools","version":"1.0.0","description":"d","author":{"name":"Acme"}}"#).unwrap();
        fs::create_dir_all(p.join("skills/write-tests")).unwrap();
        fs::write(p.join("skills/write-tests/SKILL.md"), "---\nname: write-tests\ndescription: tests\n---\nWrite tests first.").unwrap();
        fs::create_dir_all(p.join("commands")).unwrap();
        fs::write(p.join("commands/review.md"), "---\ndescription: Review the diff\n---\nReview this: $ARGUMENTS").unwrap();
        fs::create_dir_all(p.join("hooks")).unwrap();
        fs::write(p.join("hooks/hooks.json"), "{}").unwrap();
        fs::write(p.join(".mcp.json"), r#"{"mcpServers":{"acme":{"command":"${CLAUDE_PLUGIN_ROOT}/bin/srv","args":["--stdio"]}}}"#).unwrap();
        // An older copy of the same plugin.
        let old = root.join("cache/acme/tools/0.9.0");
        fs::create_dir_all(old.join(".claude-plugin")).unwrap();
        fs::write(old.join(".claude-plugin/plugin.json"), r#"{"name":"tools","version":"0.9.0"}"#).unwrap();
    }

    #[test]
    fn finds_parts_and_skips_hooks() {
        let root = std::env::temp_dir().join(format!("phdeskai-plug-{}", crate::new_id()));
        plugin(&root);
        let f = scan(&root);
        assert_eq!(f.len(), 1, "newest copy only");
        let f = &f[0];
        assert_eq!(f.version, "1.0.0");
        assert_eq!(f.skipped, vec!["hooks".to_string()]);
        let kinds: Vec<&str> = f.parts.iter().map(|p| p.kind.as_str()).collect();
        assert_eq!(kinds, vec!["skill", "command", "connector"]);
        let c = f.parts[2].connector.as_ref().unwrap();
        assert!(c.command.ends_with("1.0.0/bin/srv"), "{}", c.command);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn install_and_remove() {
        let root = std::env::temp_dir().join(format!("phdeskai-plugi-{}", crate::new_id()));
        plugin(&root.join("src"));
        let data = root.join("data");
        let mem = MemoryStore::new(&data);
        let mcp = crate::mcp::Store::new(&data);
        let pl = Plugins::new(&data);
        let f = scan(&root.join("src")).remove(0);
        let inst = pl.install(&f, &[0, 1, 2], &mem, &Scope::Global, None, &mcp, &data.join("tmp")).unwrap();
        assert_eq!(inst.skills, vec!["write-tests".to_string(), "review".to_string()]);
        let review = mem.skills(&Scope::Global, None).into_iter().find(|s| s.name == "review").unwrap();
        assert!(review.body.contains("the text the user wrote after the command") && review.description == "Review the diff");
        let c = mcp.list();
        assert_eq!(c.len(), 1);
        assert!(!c[0].enabled, "connectors from a plugin start switched off");
        assert!(!data.join("tmp").read_dir().map(|mut d| d.next().is_some()).unwrap_or(false), "staging removed");
        pl.remove("tools", &mem, &mcp).unwrap();
        assert!(mem.skills(&Scope::Global, None).is_empty());
        assert!(mcp.list().is_empty());
        assert!(pl.list().is_empty());
        let _ = fs::remove_dir_all(root);
    }
}
