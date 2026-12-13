//! Files the model creates for the user in a chat (`make_file`): kept in PhDeskAI's own data folder, one folder per
//! chat, shown in the chat as a card (Save as… / Open / Show in Finder). Text formats are written as given;
//! .docx and .pdf are made from Markdown, .xlsx from CSV text or `## Sheet: Name` sections. Nothing PhDeskAI creates
//! here is ever run, and no file is executable.

use crate::{Error, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Largest content of one file, and most files kept per chat.
pub const MAX_CONTENT: usize = 5 * 1024 * 1024;
pub const MAX_FILES: usize = 200;

/// File endings PhDeskAI will not create: things the system runs on a double click.
const REFUSED: &[&str] = &["app", "command", "tool", "action", "workflow", "scpt", "scptd", "applescript", "terminal", "inetloc", "webloc", "fileloc", "url", "desktop", "exe", "dll", "bat", "cmd", "com", "msi", "scr", "lnk", "pif", "vbs", "wsf", "jar", "dmg", "pkg", "mpkg", "plist", "mobileconfig", "kext", "dylib", "so", "service", "docm", "xlsm", "pptm"];

pub fn definition() -> Value {
    json!({"type":"function","function":{
        "name":"make_file",
        "description":"Create a file for the user, shown in the chat as a card they can save, open or share (for example a file to send to a client). The ending of `name` decides the type: any text or code file (.txt .md .html .css .js .php .json .csv .xml .sql .py …) is written exactly as `content`; .docx (Word) and .pdf are made from `content` written in Markdown (headings, lists, tables, bold); .xlsx (Excel) is made from `content` as CSV text, or several sheets separated by lines `## Sheet: Name`. Use it when the user asks for a file; do not use it for files of the open project (write_file does that).",
        "parameters":{"type":"object","properties":{
            "name":{"type":"string","description":"File name with its ending, e.g. \"offer.docx\" or \"index.html\". No folders."},
            "content":{"type":"string","description":"The whole content (see the description for .docx/.pdf/.xlsx)."}},
            "required":["name","content"]}}})
}

/// A safe file name: the last path part only, no control characters or separators, not hidden, at most 120
/// characters, with an ending that is not on the refused list.
pub fn safe_name(raw: &str) -> Result<String> {
    let last = raw.trim().rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = last.chars().filter(|c| !c.is_control() && !matches!(c, ':' | '\0')).collect();
    let cleaned = cleaned.trim().trim_start_matches('.').trim_end_matches(['.', ' ']).to_string();
    let Some((stem, ext)) = cleaned.rsplit_once('.') else {
        return Err(Error::msg("the file name needs an ending, like notes.txt or offer.docx"));
    };
    if stem.trim().is_empty() || ext.is_empty() || ext.len() > 10 || !ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(Error::msg("that is not a usable file name"));
    }
    let ext = ext.to_ascii_lowercase();
    if REFUSED.contains(&ext.as_str()) {
        return Err(Error::msg(format!("PhDeskAI does not create .{ext} files (the system would run them)")));
    }
    let stem: String = stem.trim().chars().take(120 - ext.len() - 1).collect();
    Ok(format!("{stem}.{ext}"))
}

/// What a made file is, for the card (which buttons it gets).
pub fn kind(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("docx") => "word",
        Some("xlsx") => "excel",
        Some("pdf") => "pdf",
        Some("txt" | "md" | "csv" | "log" | "rtf") => "text",
        _ => "code",
    }
}

/// Only documents and plain text open with a click. Code and web pages are for saving and sharing: opening
/// model-written HTML or scripts would run them.
pub fn opens(name: &str) -> bool {
    matches!(kind(name), "word" | "excel" | "pdf" | "text")
}

#[derive(Debug, Clone)]
pub struct Made {
    pub name: String,
    pub path: PathBuf,
    pub bytes: u64,
}

/// "<stem> 2.ext" when the name is taken.
fn free_name(dir: &Path, name: &str) -> Result<String> {
    if std::fs::symlink_metadata(dir.join(name)).is_err() {
        return Ok(name.to_string());
    }
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    for n in 2..1000 {
        let cand = format!("{stem} {n}.{ext}");
        if std::fs::symlink_metadata(dir.join(&cand)).is_err() {
            return Ok(cand);
        }
    }
    Err(Error::msg("too many files with this name"))
}

/// Shown when a PDF is asked for and nothing on this computer can make one.
pub const NO_PDF_MAKER: &str = "Making PDF files needs Google Chrome, Chromium or Microsoft Edge. Install one, or ask for a Word (.docx) file.";

/// Creates the file in `dir` (the chat's own folder, made private). `pdf_tool` is the bundled `phdeskai-pdf`
/// (macOS only). PDFs are printed by the installed Chromium browser (Chrome, Chromium, Edge, Brave) when there is
/// one, else by `phdeskai-pdf`. Blocking (a PDF takes a second or two).
pub fn make(dir: &Path, raw_name: &str, content: &str, pdf_tool: Option<&Path>) -> Result<Made> {
    let browser = if kind(&safe_name(raw_name).unwrap_or_default()) == "pdf" { crate::web_render::find_chrome() } else { None };
    make_with(dir, raw_name, content, pdf_tool, browser.as_deref())
}

/// `make` with the PDF makers given (tests pass none, or a real browser).
pub fn make_with(dir: &Path, raw_name: &str, content: &str, pdf_tool: Option<&Path>, browser: Option<&Path>) -> Result<Made> {
    let name = safe_name(raw_name)?;
    if content.len() > MAX_CONTENT {
        return Err(Error::msg("the content is larger than 5 MB"));
    }
    crate::store::make_private_dir(dir)?;
    if std::fs::read_dir(dir)?.count() >= MAX_FILES {
        return Err(Error::msg("this chat already has 200 created files"));
    }
    let name = free_name(dir, &name)?;
    let path = dir.join(&name);
    let bytes: Vec<u8> = match kind(&name) {
        "word" => crate::docs_write::docx_from_markdown(content)?,
        "excel" => {
            let sheets = crate::docs_write::sheets_from_text(content);
            if sheets.iter().all(|s| s.rows.is_empty()) {
                return Err(Error::msg("no rows found: give the content as CSV text"));
            }
            crate::docs_write::xlsx_from_sheets(&sheets)?
        }
        // The browser first; if it is missing, or fails to start or print, the bundled maker (macOS) still makes it.
        "pdf" => match (browser.filter(|b| b.is_file()), pdf_tool.filter(|t| cfg!(target_os = "macos") && t.is_file())) {
            (Some(b), tool) => match pdf_with_browser(b, dir, content) {
                Ok(bytes) => bytes,
                Err(e) => match tool {
                    Some(tool) => make_pdf(tool, dir, content)?,
                    None => return Err(e),
                },
            },
            (None, Some(tool)) => make_pdf(tool, dir, content)?,
            (None, None) => return Err(Error::msg(NO_PDF_MAKER)),
        },
        _ => content.as_bytes().to_vec(),
    };
    // Never executable, never through a link: a new file, private.
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
    f.write_all(&bytes)?;
    drop(f);
    crate::store::set_private(&path)?;
    Ok(Made { name, path, bytes: bytes.len() as u64 })
}

/// Prints the Markdown (as PhDeskAI's HTML) in a headless browser, on a thread of its own with its own small
/// runtime (this runs inside blocking code). The browser's temporary profile goes in a hidden folder next to the
/// chats' folders, inside PhDeskAI's private data, and is removed afterwards.
fn pdf_with_browser(browser: &Path, dir: &Path, markdown: &str) -> Result<Vec<u8>> {
    // Browsers give the page body an 8 px margin of its own (the macOS maker ignores it): the 20 mm page margin
    // is the only one. Table rows and code blocks are not cut across pages.
    let html = crate::docs_write::html_from_markdown(markdown).replacen("</head>", "<style>body{margin:0;}tr,pre,blockquote{break-inside:avoid;}h1,h2,h3,h4,h5,h6{break-after:avoid;}</style></head>", 1);
    let base = dir.parent().unwrap_or(dir).join(".render");
    let browser = browser.to_path_buf();
    let job = std::thread::Builder::new().name("phdeskai-pdf".into()).spawn(move || -> Result<Vec<u8>> {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| Error::msg(format!("the PDF could not be made ({e})")))?;
        rt.block_on(crate::web_render::print_pdf(&browser, &html, &base, std::time::Duration::from_secs(60), &tokio_util::sync::CancellationToken::new()))
    })?;
    match job.join() {
        Ok(r) => r.map_err(|e| Error::msg(format!("the PDF could not be made: {e}"))),
        Err(_) => Err(Error::msg("the PDF could not be made")),
    }
}

fn make_pdf(tool: &Path, dir: &Path, markdown: &str) -> Result<Vec<u8>> {
    let id = crate::new_id();
    let html = dir.join(format!(".pdf-{id}.html"));
    let out = dir.join(format!(".pdf-{id}.pdf"));
    struct Clean(Vec<PathBuf>);
    impl Drop for Clean {
        fn drop(&mut self) {
            for p in &self.0 {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    let _c = Clean(vec![html.clone(), out.clone()]);
    crate::store::write_private(&html, crate::docs_write::html_from_markdown(markdown).as_bytes())?;
    let mut child = std::process::Command::new(tool)
        .arg(&html)
        .arg(&out)
        .env_clear()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| Error::msg(format!("could not start the PDF maker: {e}")))?;
    let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let ok = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.success(),
            Ok(None) if std::time::Instant::now() < end => std::thread::sleep(std::time::Duration::from_millis(40)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    if !ok {
        return Err(Error::msg("the PDF could not be made"));
    }
    let bytes = std::fs::read(&out)?;
    if !bytes.starts_with(b"%PDF") {
        return Err(Error::msg("the PDF could not be made"));
    }
    Ok(bytes)
}

/// The file `name` of a chat's folder, only if it is a plain file directly inside it (a name from the UI is
/// never trusted as a path).
pub fn existing(dir: &Path, name: &str) -> Result<PathBuf> {
    if name.is_empty() || name.contains(['/', '\\', '\0']) || name.starts_with('.') {
        return Err(Error::msg("no such file"));
    }
    let p = dir.join(name);
    let meta = std::fs::symlink_metadata(&p).map_err(|_| Error::msg("the file is gone (it is deleted with its chat)"))?;
    if !meta.is_file() {
        return Err(Error::msg("no such file"));
    }
    Ok(p)
}

/// Removes a chat's created files: only plain files directly inside its folder, then the folder if empty.
pub fn remove_chat(dir: &Path) {
    // Through folder handles, never following a link: neither the chat's folder nor the one holding it.
    let _ = crate::tools::remove_tree_no_follow(dir);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_made_safe() {
        assert_eq!(safe_name("offer.docx").unwrap(), "offer.docx");
        assert_eq!(safe_name("../../etc/Offer Final.PDF").unwrap(), "Offer Final.pdf");
        assert_eq!(safe_name("C:\\x\\index.html").unwrap(), "index.html");
        assert_eq!(safe_name(".env.txt").unwrap(), "env.txt");
        assert_eq!(safe_name("প্রস্তাব.docx").unwrap(), "প্রস্তাব.docx");
        for bad in ["noending", "run.command", "x.app", "a.sh.exe", ".", "..", "a.", "evil.plist", "macro.docm", "x.verylongending"] {
            assert!(safe_name(bad).is_err(), "{bad}");
        }
        assert!(safe_name(&format!("{}.txt", "a".repeat(400))).unwrap().chars().count() <= 120);
    }

    #[test]
    fn text_word_and_excel_files_are_created_private_and_never_overwritten() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("chat1");
        let a = make(&dir, "index.php", "<?php echo 1;", None).unwrap();
        assert_eq!(std::fs::read_to_string(&a.path).unwrap(), "<?php echo 1;");
        let b = make(&dir, "index.php", "second", None).unwrap();
        assert_eq!(b.name, "index 2.php");
        assert_eq!(std::fs::read_to_string(&a.path).unwrap(), "<?php echo 1;");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&a.path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let w = make(&dir, "offer.docx", "# Offer\n\nমোট ৫০০", None).unwrap();
        assert!(crate::docs::extract("offer.docx", &std::fs::read(&w.path).unwrap()).unwrap().text.contains("মোট ৫০০"));
        let x = make(&dir, "prices.xlsx", "Item,Price\nPen,12\n", None).unwrap();
        assert!(crate::docs::extract("prices.xlsx", &std::fs::read(&x.path).unwrap()).unwrap().text.contains("Pen | 12"));
        assert!(make(&dir, "empty.xlsx", "", None).is_err());
        let e = make_with(&dir, "a.pdf", "# x", None, None).unwrap_err().to_string();
        assert!(e.contains("Google Chrome, Chromium or Microsoft Edge"), "{e}");
        assert!(existing(&dir, "index.php").is_ok());
        for bad in ["../chat1/index.php", "", ".hidden", "nope.txt", "a/b"] {
            assert!(existing(&dir, bad).is_err(), "{bad}");
        }
        assert!(opens("offer.docx") && opens("a.pdf") && !opens("index.html") && !opens("x.php") && !opens("run.sh"));
        remove_chat(&dir);
        assert!(!dir.exists());
    }

    /// With the real tool: `PHDESKAI_PDF=<phdeskai-pdf> cargo test -p phdeskai-core made`.
    #[test]
    fn a_pdf_is_made_with_the_bundled_tool() {
        let Some(tool) = std::env::var_os("PHDESKAI_PDF").map(PathBuf::from) else { return };
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("c");
        let md = std::env::var_os("PHDESKAI_PDF_MD").and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_else(|| "# Offer\n\nআমার নাম। Total **500**\n\n| A | B |\n|---|---|\n| 1 | 2 |\n".into());
        let m = make_with(&dir, "offer.pdf", &md, Some(&tool), None).unwrap();
        let bytes = std::fs::read(&m.path).unwrap();
        assert!(bytes.starts_with(b"%PDF") && bytes.len() > 1000);
        assert!(crate::docs::extract("offer.pdf", &bytes).unwrap().text.contains("Offer"));
        // Only the PDF is left: the working files are gone.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        if let Some(keep) = std::env::var_os("PHDESKAI_PDF_KEEP") {
            std::fs::copy(&m.path, keep).unwrap();
        }
    }

    /// A browser that fails to start or print never costs the PDF on macOS: the bundled maker makes it.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_failing_browser_falls_back_to_the_bundled_tool() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let script = |name: &str, body: &str| {
            let p = bin.join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
            p
        };
        let browser = script("chrome", "exit 1");
        let tool = script("phdeskai-pdf", "printf '%%PDF-1.4 fake' > \"$2\"");
        let dir = d.path().join("files").join("c");
        let m = make_with(&dir, "a.pdf", "# x", Some(&tool), Some(&browser)).unwrap();
        assert!(std::fs::read(&m.path).unwrap().starts_with(b"%PDF"));
        // Without the bundled maker the browser's error is the answer.
        assert!(make_with(&dir, "b.pdf", "# x", None, Some(&browser)).is_err());
    }

    /// With the installed browser: `cargo test -p phdeskai-core made -- --ignored`. `PHDESKAI_PDF_KEEP=<file>` keeps it.
    #[test]
    #[ignore]
    fn a_pdf_is_made_with_the_browser() {
        let Some(browser) = crate::web_render::find_chrome() else { return };
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("files").join("c");
        let md = std::env::var_os("PHDESKAI_PDF_MD").and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_else(|| "# Offer\n\nআমার নাম। Total **500**\n\n| A | B |\n|---|---|\n| 1 | 2 |\n\n```\nfn main() {}\n```\n".into());
        let m = make_with(&dir, "offer.pdf", &md, None, Some(&browser)).unwrap();
        let bytes = std::fs::read(&m.path).unwrap();
        assert!(bytes.starts_with(b"%PDF") && bytes.len() > 1000);
        let text = crate::docs::extract("offer.pdf", &bytes).unwrap().text;
        assert!(text.contains("Offer"), "{text}");
        // Only the PDF is left in the chat's folder, and no browser profile next to it.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let left = std::fs::read_dir(d.path().join("files").join(".render")).map(|r| r.count()).unwrap_or(0);
        assert_eq!(left, 0);
        if let Some(keep) = std::env::var_os("PHDESKAI_PDF_KEEP") {
            std::fs::copy(&m.path, keep).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_the_folder_is_never_written_through_or_followed() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("chat1");
        std::fs::create_dir_all(&dir).unwrap();
        let outside = d.path().join("outside.txt");
        std::fs::write(&outside, "keep").unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("note.txt")).unwrap();
        let m = make(&dir, "note.txt", "new", None).unwrap();
        assert_eq!(m.name, "note 2.txt");
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");
        assert!(existing(&dir, "note.txt").is_err());
        remove_chat(&dir);
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");
    }
}
