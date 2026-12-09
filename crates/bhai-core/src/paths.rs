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

    pub fn path(&self) -> &Path {
        &self.root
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
            match p.strip_prefix(&self.root) {
                Ok(t) => t.to_path_buf(),
                Err(_) => return Err(Error::msg(format!("{rel} is outside the project folder"))),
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
