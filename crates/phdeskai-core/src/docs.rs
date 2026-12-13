//! Reading documents as text: PDF, Word (.docx), Excel (.xlsx/.xlsm/.xls/.xlsb/.ods), PowerPoint (.pptx), RTF.
//! Pure Rust, nothing is executed (no macros, no scripts, no external links followed). Every input is untrusted:
//! sizes are capped before and after unpacking, and a parser panic becomes an error.

use crate::{Error, Result};
use std::io::{Cursor, Read};

/// Largest document file read.
pub const MAX_BYTES: u64 = 64 << 20;
/// Most text kept from one document.
pub const MAX_CHARS: usize = 1_500_000;
/// Most bytes unpacked from one part of a .docx/.pptx (a "zip bomb" stops here).
const MAX_PART: u64 = 48 << 20;
/// Most bytes unpacked from all parts of one document together (thousands of small compressed parts add up).
const MAX_UNPACKED: u64 = 200 << 20;

/// What is still allowed to be unpacked. One budget is shared by everything read for one request.
struct Budget {
    left: u64,
}

impl Budget {
    fn new(n: u64) -> Self {
        Budget { left: n }
    }

    fn spend(&mut self, n: u64) -> Result<()> {
        if n > self.left {
            self.left = 0;
            return Err(Error::msg("the document is too large when unpacked"));
        }
        self.left -= n;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Pdf,
    Docx,
    Sheet,
    Pptx,
    Rtf,
}

/// The document type of a file name, by its ending.
pub fn kind_of(name: &str) -> Option<Kind> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "pdf" => Kind::Pdf,
        "docx" | "docm" => Kind::Docx,
        "xlsx" | "xlsm" | "xls" | "xlsb" | "ods" => Kind::Sheet,
        "pptx" | "pptm" => Kind::Pptx,
        "rtf" => Kind::Rtf,
        _ => return None,
    })
}

/// What was read.
#[derive(Debug, Clone, Default)]
pub struct DocText {
    pub text: String,
    /// PDF pages (1-based) with no text layer: scanned pages, readable only as pictures.
    pub scanned_pages: Vec<u32>,
    pub pages: u32,
}

/// The text of a document. Blocking and possibly slow (big PDFs): call it off the async runtime.
pub fn extract(name: &str, bytes: &[u8]) -> Result<DocText> {
    let limit = if kind_of(name) == Some(Kind::Sheet) { SHEET_UNPACKED } else { MAX_UNPACKED };
    extract_in(name, bytes, &mut Budget::new(limit))
}

/// `extract`, with everything unpacked counted against `b`.
fn extract_in(name: &str, bytes: &[u8], b: &mut Budget) -> Result<DocText> {
    let kind = kind_of(name).ok_or_else(|| Error::msg("not a document type PhDeskAI reads"))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(Error::msg(format!("the document is larger than {} MB", MAX_BYTES >> 20)));
    }
    // Third-party parsers on hostile files: a panic must not take the run down.
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match kind {
        Kind::Pdf => pdf(bytes),
        Kind::Docx => docx(bytes, b).map(plain),
        Kind::Sheet => sheet(bytes, b).map(plain),
        Kind::Pptx => pptx(bytes, b).map(plain),
        Kind::Rtf => rtf(bytes).map(plain),
    }));
    let mut d = match r {
        Ok(d) => d?,
        Err(_) => return Err(Error::msg("the document is damaged or in a form PhDeskAI cannot read")),
    };
    d.text = cap(tidy(&d.text));
    Ok(d)
}

fn plain(text: String) -> DocText {
    DocText { text, ..Default::default() }
}

fn cap(s: String) -> String {
    match s.char_indices().nth(MAX_CHARS) {
        Some((i, _)) => format!("{}\n[…the rest of the document is cut here]", &s[..i]),
        None => s,
    }
}

/// No control characters, no trailing spaces, at most one empty line in a row.
fn tidy(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut empty = 0;
    for line in s.lines() {
        // PDFs store "ff", "fi"… as one ligature character: spelled out, so words can be found.
        let mut l = String::with_capacity(line.len());
        for c in line.chars().filter(|c| *c == '\t' || !c.is_control()) {
            match c {
                '\u{FB00}' => l.push_str("ff"),
                '\u{FB01}' => l.push_str("fi"),
                '\u{FB02}' => l.push_str("fl"),
                '\u{FB03}' => l.push_str("ffi"),
                '\u{FB04}' => l.push_str("ffl"),
                _ => l.push(c),
            }
        }
        let l = l.trim_end();
        if l.trim().is_empty() {
            empty += 1;
            if empty > 1 {
                continue;
            }
        } else {
            empty = 0;
        }
        out.push_str(l);
        out.push('\n');
    }
    out.trim().to_string()
}

// ---------- files on disk (with scanned pages read as pictures) ----------

/// The picture-text reader for scanned PDF pages, set once by the app.
pub static OCR: std::sync::OnceLock<crate::ocr::Ocr> = std::sync::OnceLock::new();

/// Most scanned pages read as pictures per document.
const MAX_SCANNED: usize = 40;

type Cached = (std::path::PathBuf, u64, std::time::SystemTime, std::sync::Arc<String>);
static CACHE: std::sync::Mutex<Vec<Cached>> = std::sync::Mutex::new(Vec::new());

/// The text of a document file, with scanned PDF pages read by the picture-text reader. The last few documents
/// are kept in memory, so reading one in pieces does not parse it again each time. Blocking.
pub fn read_file_text(path: &std::path::Path) -> Result<std::sync::Arc<String>> {
    let meta = std::fs::metadata(path)?;
    if meta.len() > MAX_BYTES {
        return Err(Error::msg(format!("the document is larger than {} MB", MAX_BYTES >> 20)));
    }
    let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
    if let Some(hit) = CACHE.lock().unwrap().iter().find(|c| c.0 == path && c.1 == meta.len() && c.2 == mtime) {
        return Ok(hit.3.clone());
    }
    let bytes = std::fs::read(path)?;
    let name = path.to_string_lossy();
    let mut d = extract(&name, &bytes)?;
    drop(bytes);
    if !d.scanned_pages.is_empty() {
        let read = OCR.get().map(|o| ocr_pages(o, path, &d.scanned_pages)).unwrap_or_default();
        let mut note = format!("\n\n[{} of {} pages have no text layer (scanned pages).", d.scanned_pages.len(), d.pages);
        if read.is_empty() {
            note.push_str(" Their text could not be read.]");
        } else {
            note.push_str(" Their text below was read from the page pictures; small errors are possible.]\n");
            for (n, t) in &read {
                note.push_str(&format!("\n--- Page {n} (read from the picture) ---\n{t}\n"));
            }
            if d.scanned_pages.len() > read.len() {
                note.push_str(&format!("\n[Only the first {} scanned pages were read.]", read.len()));
            }
        }
        d.text.push_str(&note);
        d.text = cap(std::mem::take(&mut d.text));
    }
    if d.text.trim().is_empty() {
        return Err(Error::msg("the document has no text"));
    }
    let text = std::sync::Arc::new(d.text);
    let mut c = CACHE.lock().unwrap();
    c.retain(|e| e.0 != path);
    c.insert(0, (path.to_path_buf(), meta.len(), mtime, text.clone()));
    c.truncate(4);
    Ok(text)
}

/// Runs a reader with a time limit; its output, or None.
fn run_limited(cmd: &mut std::process::Command, secs: u64) -> Option<String> {
    use std::io::Read as _;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn().ok()?;
    #[cfg(windows)]
    crate::engine::win::adopt_pid(child.id());
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = out.by_ref().take(4 << 20).read_to_end(&mut s);
        s
    });
    let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    let ok = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.success(),
            Ok(None) if std::time::Instant::now() < end => std::thread::sleep(std::time::Duration::from_millis(30)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let bytes = reader.join().ok()?;
    ok.then(|| String::from_utf8_lossy(&bytes).trim().to_string())
}

/// The text of scanned PDF pages: macOS text recognition, and Tesseract when the page has Bangla. On Windows and
/// Linux (or when forced): the page's picture decoded in Rust, then Tesseract in English and Bangla + English.
fn ocr_pages(o: &crate::ocr::Ocr, pdf: &std::path::Path, pages: &[u32]) -> Vec<(u32, String)> {
    if !o.available() || crate::store::make_private_dir(&o.tmp).is_err() {
        return Vec::new();
    }
    if crate::ocr::portable() {
        return ocr_pages_portable(o, pdf, pages);
    }
    let started = std::time::Instant::now();
    let mut out = Vec::new();
    for &n in pages.iter().take(MAX_SCANNED) {
        // The whole document gets two minutes (the first run after install loads macOS's model).
        if started.elapsed().as_secs() > 120 {
            break;
        }
        let src = format!("{}#{n}", pdf.display());
        let mut text = run_limited(std::process::Command::new(&o.helper).arg(&src), 90).unwrap_or_default();
        if let Some((tess, data)) = o.tess() {
            let pgm = o.tmp.join(format!("ocr-{}.pgm", crate::new_id()));
            if run_limited(std::process::Command::new(&o.helper).arg("--pgm").arg(&src).arg(&pgm), 20).is_some() {
                let t = run_limited(&mut crate::ocr::tess_args(tess, data, &pgm, "ben+eng"), 20);
                if let Some(t) = t.filter(|t| crate::ocr::has_bangla(t)) {
                    text = t;
                }
            }
            let _ = std::fs::remove_file(&pgm);
        }
        if !text.trim().is_empty() {
            out.push((n, text));
        }
    }
    out
}

/// Windows/Linux: each page's embedded picture, read by Tesseract twice at once (English; Bangla + English).
fn ocr_pages_portable(o: &crate::ocr::Ocr, pdf: &std::path::Path, pages: &[u32]) -> Vec<(u32, String)> {
    let Some((tess, data)) = o.tess() else { return Vec::new() };
    let Ok(doc) = std::fs::read(pdf).map_err(|_| ()).and_then(|b| crate::picture::ScannedPdf::open(&b).map_err(|_| ())) else { return Vec::new() };
    let started = std::time::Instant::now();
    let mut out = Vec::new();
    for &n in pages.iter().take(MAX_SCANNED) {
        if started.elapsed().as_secs() > 120 {
            break;
        }
        let gray = match doc.page(n) {
            Ok(g) => g,
            Err(e) => {
                out.push((n, format!("(could not read this page: {e})")));
                continue;
            }
        };
        let pgm = o.tmp.join(format!("ocr-{}.pgm", crate::new_id()));
        if crate::picture::write_pgm(&gray, &pgm).is_ok() {
            drop(gray);
            let (p1, p2) = (pgm.clone(), pgm.clone());
            let (t, d) = (tess.to_path_buf(), data.to_path_buf());
            let ben = std::thread::spawn(move || run_limited(&mut crate::ocr::tess_args(&t, &d, &p1, "ben+eng"), 60));
            let eng = run_limited(&mut crate::ocr::tess_args(tess, data, &p2, "eng"), 60);
            let text = crate::ocr::pick(eng, ben.join().ok().flatten()).unwrap_or_default();
            if !text.trim().is_empty() {
                out.push((n, text));
            }
        }
        let _ = std::fs::remove_file(&pgm);
    }
    out
}

// ---------- zip archives ----------

/// Largest .zip opened, most entries listed, and the largest single file read out of one.
pub const MAX_ZIP_BYTES: u64 = 2 << 30;
pub const MAX_ZIP_ENTRIES: usize = 5000;

/// Splits "folder/a.zip/inner/file.txt" into ("folder/a.zip", "inner/file.txt"); None when the path does not go
/// into a zip.
pub fn zip_split(path: &str) -> Option<(&str, &str)> {
    let lower = path.to_ascii_lowercase();
    let i = lower.find(".zip/")?;
    let inner = path[i + 5..].trim_matches('/');
    (!inner.is_empty()).then_some((&path[..i + 4], inner))
}

fn open_zip_file(path: &std::path::Path) -> Result<zip::ZipArchive<std::io::BufReader<std::fs::File>>> {
    let f = std::fs::File::open(path)?;
    if f.metadata()?.len() > MAX_ZIP_BYTES {
        return Err(Error::msg("the zip file is larger than 2 GB"));
    }
    zip::ZipArchive::new(std::io::BufReader::new(f)).map_err(|_| Error::msg("the zip file is damaged or not a zip"))
}

/// The files in a zip: (name, unpacked size). Folders are left out. Nothing is unpacked.
pub fn zip_list(path: &std::path::Path) -> Result<(Vec<(String, u64)>, usize)> {
    let mut z = open_zip_file(path)?;
    let total = z.len();
    let mut out = Vec::new();
    for i in 0..total.min(MAX_ZIP_ENTRIES) {
        let Ok(f) = z.by_index(i) else { continue };
        if f.is_dir() {
            continue;
        }
        let Ok(name) = f.name().map(|n| n.into_owned()) else { continue };
        out.push((name, f.size()));
    }
    out.sort();
    Ok((out, total))
}

/// The text of one file inside a zip, read in memory (nothing is written to disk): text files as they are,
/// documents as their text.
pub fn zip_read(path: &std::path::Path, inner: &str) -> Result<String> {
    let mut z = open_zip_file(path)?;
    let limit = if kind_of(inner) == Some(Kind::Sheet) { SHEET_UNPACKED } else { MAX_UNPACKED };
    zip_entry_text(&mut z, inner, &mut Budget::new(MAX_BYTES + limit))
}

/// One file inside an open zip as text; the file itself and anything unpacked from it count against `b`.
fn zip_entry_text(z: &mut zip::ZipArchive<std::io::BufReader<std::fs::File>>, inner: &str, b: &mut Budget) -> Result<String> {
    let f = z.by_name(inner).map_err(|_| Error::msg(format!("{inner} is not in the zip; list the zip to see its files")))?;
    if f.is_dir() {
        return Err(Error::msg("it is a folder inside the zip"));
    }
    if f.encrypted() {
        return Err(Error::msg("the file is password-protected inside the zip"));
    }
    let limit = MAX_BYTES.min(b.left);
    let mut buf = Vec::new();
    f.take(limit + 1).read_to_end(&mut buf).map_err(|_| Error::msg("the zip file is damaged"))?;
    if buf.len() as u64 > MAX_BYTES {
        return Err(Error::msg(format!("the file is larger than {} MB unpacked", MAX_BYTES >> 20)));
    }
    if buf.len() as u64 > limit {
        b.left = 0;
        return Err(Error::msg("the zip is too large when unpacked"));
    }
    b.spend(buf.len() as u64)?;
    if kind_of(inner).is_some() {
        let d = extract_in(inner, &buf, b)?;
        let mut t = d.text;
        if !d.scanned_pages.is_empty() {
            t.push_str(&format!("\n\n[{} of {} pages are scanned pictures; extract the zip to read them.]", d.scanned_pages.len(), d.pages));
        }
        return Ok(t);
    }
    if buf[..buf.len().min(8192)].contains(&0) {
        return Err(Error::msg("binary file"));
    }
    Ok(cap(String::from_utf8_lossy(&buf).into_owned()))
}

/// A zip as one piece of text for an attachment: the list of its files, then the text of the readable ones
/// (text files and documents) until `budget` characters are used; the rest are only listed.
pub fn zip_digest(path: &std::path::Path, budget: usize) -> Result<String> {
    zip_digest_with(path, budget, DIGEST_UNPACKED, DIGEST_READS)
}

/// Most bytes unpacked for one zip digest (files and the parts of documents inside it, all together), and the
/// most files opened for it.
const DIGEST_UNPACKED: u64 = 200 << 20;
const DIGEST_READS: usize = 200;
/// Longest file name shown in a digest, in characters.
const NAME_SHOWN: usize = 200;

/// A file name cut to `NAME_SHOWN` characters.
fn shown_name(n: &str) -> String {
    match n.char_indices().nth(NAME_SHOWN - 1) {
        Some((i, _)) if n.chars().count() > NAME_SHOWN => format!("{}…", &n[..i]),
        _ => n.to_string(),
    }
}

/// Appends `s` and keeps the character count without rescanning the whole output.
fn push_counted(out: &mut String, used: &mut usize, s: &str) {
    out.push_str(s);
    *used += s.chars().count();
}

fn zip_digest_with(path: &std::path::Path, budget: usize, unpack: u64, max_reads: usize) -> Result<String> {
    let (files, total) = zip_list(path)?;
    let mut z = open_zip_file(path)?;
    let (mut out, mut used) = (String::new(), 0usize);
    push_counted(&mut out, &mut used, &format!("A zip with {} files:\n", files.len()));
    // The list takes at most half of the budget, so there is room left for the files' text.
    let list_room = budget / 2;
    let mut unlisted = 0;
    for (i, (name, size)) in files.iter().enumerate() {
        let line = format!("  {}  ({} bytes)\n", shown_name(name), size);
        if used + line.chars().count() > list_room {
            unlisted = files.len() - i;
            break;
        }
        push_counted(&mut out, &mut used, &line);
    }
    if unlisted > 0 {
        push_counted(&mut out, &mut used, &format!("  […{unlisted} more files not listed]\n"));
    }
    if total > MAX_ZIP_ENTRIES {
        push_counted(&mut out, &mut used, &format!("  […only the first {MAX_ZIP_ENTRIES} of {total} entries]\n"));
    }
    let per_file = (budget / 4).max(2000);
    let mut b = Budget::new(unpack);
    let (mut skipped, mut reads) = (0, 0);
    for (name, _) in &files {
        if used >= budget || reads >= max_reads || b.left == 0 {
            skipped += 1;
            continue;
        }
        // Pictures, fonts, archives and the like are not opened at all.
        let lower = name.to_ascii_lowercase();
        if [".png", ".jpg", ".jpeg", ".gif", ".webp", ".ico", ".woff", ".woff2", ".ttf", ".otf", ".zip", ".mp4", ".mov", ".mp3", ".psd", ".ai", ".exe", ".dmg", ".pkg", ".ds_store"].iter().any(|e| lower.ends_with(e)) || lower.starts_with("__macosx/") {
            continue;
        }
        reads += 1;
        let Ok(text) = zip_entry_text(&mut z, name, &mut b) else { continue };
        if text.trim().is_empty() {
            continue;
        }
        let head = format!("\n===== {} =====\n", shown_name(name));
        let room = budget.saturating_sub(used + head.chars().count() + 1).max(1);
        let cut: String = text.chars().take(per_file.min(room)).collect();
        push_counted(&mut out, &mut used, &head);
        push_counted(&mut out, &mut used, &cut);
        push_counted(&mut out, &mut used, "\n");
        if cut.len() < text.len() {
            push_counted(&mut out, &mut used, "[…cut; the file is longer]\n");
        }
    }
    if skipped > 0 {
        out.push_str(&format!("\n[{skipped} more files were not opened: the attachment is full.]\n"));
    }
    Ok(out)
}

// ---------- PDF ----------

/// Most PDF pages read, and most bytes of text taken from one PDF while it is read.
const MAX_PDF_PAGES: usize = 2000;
const MAX_PDF_TEXT: usize = MAX_CHARS * 4;

/// The text of the pages read so far. The writer stops the PDF reader once the text budget is used up, so a
/// small file that draws a huge amount of text never builds it all in memory.
struct PdfPages {
    pages: Vec<String>,
    cur: String,
    total: usize,
    limit: usize,
    max_pages: usize,
    full: bool,
    more_pages: bool,
}

type Shared = std::rc::Rc<std::cell::RefCell<PdfPages>>;

struct PdfSink(Shared);

impl std::fmt::Write for PdfSink {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let mut t = self.0.borrow_mut();
        let room = t.limit.saturating_sub(t.total);
        if s.len() > room {
            let mut i = room;
            while !s.is_char_boundary(i) {
                i -= 1;
            }
            t.cur.push_str(&s[..i]);
            t.total += i;
            t.full = true;
            return Err(std::fmt::Error);
        }
        t.cur.push_str(s);
        t.total += s.len();
        Ok(())
    }
}

impl pdf_extract::ConvertToFmt for PdfSink {
    type Writer = PdfSink;
    fn convert(self) -> PdfSink {
        self
    }
}

/// pdf-extract's plain-text layout, fresh for each page (as when pages are read one by one), with limits.
struct PdfDev {
    st: Shared,
    inner: pdf_extract::PlainTextOutput<PdfSink>,
}

impl pdf_extract::OutputDev for PdfDev {
    fn begin_page(&mut self, n: u32, mb: &pdf_extract::MediaBox, art: Option<(f64, f64, f64, f64)>) -> std::result::Result<(), pdf_extract::OutputError> {
        {
            let mut t = self.st.borrow_mut();
            if t.pages.len() >= t.max_pages {
                t.more_pages = true;
                return Err(pdf_extract::OutputError::FormatError(std::fmt::Error));
            }
            t.cur.clear();
        }
        self.inner = pdf_extract::PlainTextOutput::new(PdfSink(self.st.clone()));
        self.inner.begin_page(n, mb, art)
    }
    fn end_page(&mut self) -> std::result::Result<(), pdf_extract::OutputError> {
        self.inner.end_page()?;
        let mut t = self.st.borrow_mut();
        let page = std::mem::take(&mut t.cur);
        t.pages.push(page);
        Ok(())
    }
    fn output_character(&mut self, trm: &pdf_extract::Transform, width: f64, spacing: f64, font_size: f64, c: &str) -> std::result::Result<(), pdf_extract::OutputError> {
        self.inner.output_character(trm, width, spacing, font_size, c)
    }
    fn begin_word(&mut self) -> std::result::Result<(), pdf_extract::OutputError> {
        self.inner.begin_word()
    }
    fn end_word(&mut self) -> std::result::Result<(), pdf_extract::OutputError> {
        self.inner.end_word()
    }
    fn end_line(&mut self) -> std::result::Result<(), pdf_extract::OutputError> {
        self.inner.end_line()
    }
}

/// The text of each page, read with limits: at most `max_pages` pages and `limit` bytes of text. Pages after
/// one that cannot be read are left out (as pdf-extract's own page-by-page reading does). Returns the pages and
/// whether more pages were left unread.
fn pdf_pages(bytes: &[u8], max_pages: usize, limit: usize) -> Result<(Vec<String>, bool)> {
    let unreadable = |e: &dyn std::fmt::Display| {
        let m = e.to_string().to_lowercase();
        if m.contains("encrypt") || m.contains("password") {
            Error::msg("the PDF is password-protected")
        } else {
            Error::msg("the PDF could not be read")
        }
    };
    let mut doc = pdf_extract::Document::load_mem(bytes).map_err(|e| unreadable(&e))?;
    if doc.is_encrypted() {
        // Many PDFs are "encrypted" with an empty password only to restrict printing; those read fine.
        doc.decrypt("").map_err(|_| Error::msg("the PDF is password-protected"))?;
    }
    let st: Shared = std::rc::Rc::new(std::cell::RefCell::new(PdfPages { pages: Vec::new(), cur: String::new(), total: 0, limit, max_pages, full: false, more_pages: false }));
    let mut dev = PdfDev { st: st.clone(), inner: pdf_extract::PlainTextOutput::new(PdfSink(st.clone())) };
    let _ = pdf_extract::output_doc(&doc, &mut dev);
    drop(dev);
    let mut t = std::rc::Rc::try_unwrap(st).map_err(|_| Error::msg("the PDF could not be read"))?.into_inner();
    if t.full {
        // The page that filled the budget is kept up to where it was cut.
        let page = std::mem::take(&mut t.cur);
        t.pages.push(page);
    }
    Ok((t.pages, t.more_pages || t.full))
}

fn pdf(bytes: &[u8]) -> Result<DocText> {
    let (pages, more) = pdf_pages(bytes, MAX_PDF_PAGES, MAX_PDF_TEXT)?;
    let mut d = DocText { pages: pages.len() as u32, ..Default::default() };
    for (i, p) in pages.iter().enumerate() {
        let n = i as u32 + 1;
        let t = p.trim();
        if t.chars().filter(|c| c.is_alphanumeric()).count() < 8 {
            d.scanned_pages.push(n);
        }
        if pages.len() > 1 {
            d.text.push_str(&format!("--- Page {n} ---\n"));
        }
        d.text.push_str(t);
        d.text.push_str("\n\n");
        if d.text.len() > MAX_CHARS * 4 {
            break;
        }
    }
    if more {
        d.text.push_str(&format!("[…only the first {} pages were read; the rest of the PDF is left out]\n", pages.len()));
    }
    Ok(d)
}

// ---------- zip parts (Word, PowerPoint) ----------

type Zip<'a> = zip::ZipArchive<Cursor<&'a [u8]>>;

fn open_zip(bytes: &[u8]) -> Result<Zip<'_>> {
    zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| Error::msg("the file is damaged (not a valid document package)"))
}

fn part(z: &mut Zip<'_>, name: &str, b: &mut Budget) -> Result<String> {
    let f = z.by_name(name).map_err(|_| Error::msg("the document has no text part"))?;
    let limit = MAX_PART.min(b.left);
    let mut buf = Vec::new();
    f.take(limit + 1).read_to_end(&mut buf).map_err(|_| Error::msg("the document is damaged"))?;
    if buf.len() as u64 > limit {
        b.left = 0;
        return Err(Error::msg("the document is too large when unpacked"));
    }
    b.spend(buf.len() as u64)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// One piece of XML: a tag (name without prefix, closing?, self-closing?, raw attributes) or text.
enum Xml<'a> {
    Open(&'a str, &'a str, bool),
    Close(&'a str),
    Text(String),
}

/// A small tag/text scanner, enough for the Office formats: no DTDs or entities beyond the built-in five and
/// numeric ones are honoured (nothing is fetched or expanded).
fn scan(xml: &str, mut f: impl FnMut(Xml<'_>)) {
    let mut rest = xml;
    while let Some(lt) = rest.find('<') {
        if lt > 0 {
            f(Xml::Text(unescape(&rest[..lt])));
        }
        rest = &rest[lt..];
        if let Some(r) = rest.strip_prefix("<!--") {
            rest = r.find("-->").map(|i| &r[i + 3..]).unwrap_or("");
            continue;
        }
        let Some(gt) = rest.find('>') else { break };
        let tag = &rest[1..gt];
        rest = &rest[gt + 1..];
        if tag.starts_with('?') || tag.starts_with('!') {
            continue;
        }
        let local = |n: &'_ str| -> usize { n.rfind(':').map(|i| i + 1).unwrap_or(0) };
        if let Some(name) = tag.strip_prefix('/') {
            let name = name.trim();
            f(Xml::Close(&name[local(name)..]));
        } else {
            let selfc = tag.ends_with('/');
            let body = tag.trim_end_matches('/');
            let (name, attrs) = body.split_once(|c: char| c.is_whitespace()).unwrap_or((body, ""));
            f(Xml::Open(&name[local(name)..], attrs, selfc));
        }
    }
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest[..rest.len().min(12)].find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => ent
                .strip_prefix("#x")
                .or_else(|| ent.strip_prefix("#X"))
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The value of `name="…"` inside a tag's raw attributes (prefix ignored).
fn attr<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = attrs;
    while let Some(eq) = rest.find('=') {
        let key = rest[..eq].trim();
        let after = rest[eq + 1..].trim_start();
        let q = after.chars().next()?;
        if q != '"' && q != '\'' {
            return None;
        }
        let end = after[1..].find(q)?;
        if key.rsplit(':').next() == Some(name) {
            return Some(&after[1..1 + end]);
        }
        rest = &after[end + 2..];
    }
    None
}

// ---------- Word ----------

fn docx(bytes: &[u8], b: &mut Budget) -> Result<String> {
    let mut z = open_zip(bytes)?;
    let xml = part(&mut z, "word/document.xml", b)?;
    let mut out = String::new();
    let (mut in_text, mut para, mut heading) = (false, String::new(), 0usize);
    // Tables: rows of cells, written as Markdown-style lines.
    let (mut depth, mut row, mut cell): (u32, Vec<String>, String) = (0, Vec::new(), String::new());
    let mut first_row = false;
    scan(&xml, |x| match x {
        Xml::Open("t", _, selfc) => in_text = !selfc,
        Xml::Close("t") => in_text = false,
        Xml::Text(t) if in_text => para.push_str(&t),
        Xml::Open("tab", ..) => para.push('\t'),
        Xml::Open("br", ..) | Xml::Open("cr", ..) => para.push('\n'),
        Xml::Open("pStyle", a, _) => {
            let v = attr(a, "val").unwrap_or("");
            heading = match v.strip_prefix("Heading").or_else(|| v.strip_prefix("heading")).and_then(|n| n.trim().parse::<usize>().ok()) {
                Some(n) => n.clamp(1, 6),
                None if v == "Title" => 1,
                None => 0,
            };
        }
        Xml::Open("tbl", ..) => {
            depth += 1;
            first_row = depth == 1;
        }
        Xml::Close("tbl") => {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                out.push('\n');
            }
        }
        Xml::Close("tc") if depth == 1 => row.push(std::mem::take(&mut cell).trim().replace('\n', " / ").replace('|', "\\|")),
        Xml::Close("tr") if depth == 1 => {
            out.push_str(&format!("| {} |\n", row.join(" | ")));
            if first_row {
                out.push_str(&format!("|{}\n", " --- |".repeat(row.len().max(1))));
                first_row = false;
            }
            row.clear();
        }
        Xml::Close("p") => {
            let p = std::mem::take(&mut para);
            if depth > 0 {
                if !cell.is_empty() && !p.trim().is_empty() {
                    cell.push('\n');
                }
                cell.push_str(p.trim());
            } else {
                if heading > 0 && !p.trim().is_empty() {
                    out.push_str(&"#".repeat(heading));
                    out.push(' ');
                }
                out.push_str(&p);
                out.push_str("\n\n");
            }
            heading = 0;
        }
        _ => {}
    });
    Ok(out)
}

// ---------- PowerPoint ----------

/// Most slides read from one presentation.
const MAX_SLIDES: usize = 2000;

fn pptx(bytes: &[u8], b: &mut Budget) -> Result<String> {
    let mut z = open_zip(bytes)?;
    let mut slides: Vec<(u32, String)> = z
        .file_names()
        .filter_map(|n| n.ok().map(|n| n.into_owned()))
        .filter_map(|n| {
            let num = n.strip_prefix("ppt/slides/slide")?.strip_suffix(".xml")?.parse::<u32>().ok()?;
            Some((num, n))
        })
        .collect();
    slides.sort();
    if slides.is_empty() {
        return Err(Error::msg("the presentation has no slides"));
    }
    let more = slides.len().saturating_sub(MAX_SLIDES);
    let mut out = String::new();
    for (n, name) in slides.into_iter().take(MAX_SLIDES) {
        let xml = part(&mut z, &name, b)?;
        out.push_str(&format!("--- Slide {n} ---\n"));
        let mut in_text = false;
        scan(&xml, |x| match x {
            Xml::Open("t", _, selfc) => in_text = !selfc,
            Xml::Close("t") => in_text = false,
            Xml::Text(t) if in_text => out.push_str(&t),
            Xml::Open("br", ..) | Xml::Close("p") => out.push('\n'),
            Xml::Close("tc") => out.push_str(" | "),
            _ => {}
        });
        out.push('\n');
        if out.len() > MAX_CHARS * 4 {
            break;
        }
    }
    if more > 0 {
        out.push_str(&format!("[…{more} more slides not read]\n"));
    }
    Ok(out)
}

// ---------- spreadsheets ----------

/// Most rows and columns shown per sheet.
const MAX_ROWS: usize = 5000;
const MAX_COLS: usize = 60;

/// Most bytes unpacked from one spreadsheet package (all parts), and from one part of it.
const SHEET_UNPACKED: u64 = 300 << 20;
const SHEET_PART: u64 = 150 << 20;
/// Most parts in a spreadsheet package.
const SHEET_ENTRIES: usize = 10_000;
/// Largest sheet area (rows × columns, counted from the first to the last filled cell) read. calamine keeps a
/// sheet as one dense grid, so two far-apart cells would otherwise cost gigabytes.
const MAX_SHEET_CELLS: u64 = 5_000_000;

/// For the zip-based formats (.xlsx/.xlsm/.xlsb/.ods): checks every part BEFORE calamine opens the file, which
/// reads shared strings (and, for .ods, every sheet) at once. The sizes a zip declares can lie, so each part is
/// really unpacked (into nothing) and counted. The legacy .xls is not a zip; it is bounded by MAX_BYTES and by the
/// cell limit `open_sheets` gives calamine.
fn sheet_package_check(z: &mut Zip<'_>, b: &mut Budget) -> Result<()> {
    let too_big = || Error::msg("the spreadsheet is too large when unpacked");
    if z.len() > SHEET_ENTRIES {
        return Err(Error::msg("the spreadsheet has too many parts"));
    }
    let mut declared: u64 = 0;
    for i in 0..z.len() {
        let f = z.by_index_raw(i).map_err(|_| Error::msg("the spreadsheet is damaged"))?;
        declared = declared.saturating_add(f.size());
        if f.size() > SHEET_PART || declared > b.left {
            return Err(too_big());
        }
    }
    for i in 0..z.len() {
        let f = z.by_index(i).map_err(|_| Error::msg("the spreadsheet could not be read (damaged or password-protected)"))?;
        let limit = SHEET_PART.min(b.left);
        let n = std::io::copy(&mut f.take(limit + 1), &mut std::io::sink()).map_err(|_| Error::msg("the spreadsheet is damaged"))?;
        if n > limit {
            b.left = 0;
            return Err(too_big());
        }
        b.spend(n)?;
    }
    Ok(())
}

/// Rows × columns from the first to the last filled cell, given the filled cells' positions; stops early once
/// it is over `MAX_SHEET_CELLS` (also when there are that many cells at all).
fn sheet_area(cells: &mut dyn FnMut() -> Option<(u32, u32)>) -> u64 {
    let (mut r0, mut r1, mut c0, mut c1, mut n) = (u32::MAX, 0u32, u32::MAX, 0u32, 0u64);
    while let Some((r, c)) = cells() {
        (r0, r1, c0, c1) = (r0.min(r), r1.max(r), c0.min(c), c1.max(c));
        n += 1;
        let area = (u64::from(r1 - r0) + 1) * (u64::from(c1 - c0) + 1);
        if area > MAX_SHEET_CELLS || n > MAX_SHEET_CELLS {
            return area.max(n);
        }
    }
    if n == 0 {
        return 0;
    }
    (u64::from(r1 - r0) + 1) * (u64::from(c1 - c0) + 1)
}

/// The largest sheet area in an .ods content.xml, counted the way calamine expands repeated rows and cells
/// (a filled cell repeated 16,384 times becomes 16,384 cells).
fn ods_area(xml: &str) -> u64 {
    let rep = |a: &str, k: &str| attr(a, k).and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(1).clamp(1, 1 << 32);
    let (mut worst, mut row, mut first, mut row_end, mut col_end) = (0u64, 0u64, None::<u64>, 0u64, 0u64);
    let (mut col, mut row_rep, mut row_filled) = (0u64, 1u64, false);
    scan(xml, |x| match x {
        Xml::Open("table", _, false) => (row, first, row_end, col_end) = (0, None, 0, 0),
        Xml::Open("table-row", a, selfc) => {
            (col, row_rep, row_filled) = (0, rep(a, "number-rows-repeated"), false);
            if selfc {
                row = row.saturating_add(row_rep);
            }
        }
        Xml::Open("table-cell" | "covered-table-cell", a, selfc) => {
            let n = rep(a, "number-columns-repeated");
            if !selfc || attr(a, "value-type").is_some() {
                row_filled = true;
                col_end = col_end.max(col.saturating_add(n));
            }
            col = col.saturating_add(n);
        }
        Xml::Close("table-row") => {
            if row_filled {
                first.get_or_insert(row);
                row_end = row.saturating_add(row_rep);
            }
            row = row.saturating_add(row_rep);
        }
        Xml::Close("table") => {
            if let Some(f) = first {
                worst = worst.max(row_end.saturating_sub(f).saturating_mul(col_end));
            }
        }
        _ => {}
    });
    worst
}

/// Opens a spreadsheet in the same order as `calamine::open_workbook_auto_from_rs`, but the legacy .xls with a
/// cell limit: calamine builds the dense grid of EVERY .xls sheet (cells and formulas) while opening, so a small
/// file with far-apart cells on several sheets would otherwise cost gigabytes before any check here could run.
/// calamine adds up the grid sizes of all sheets so far and refuses before allocating the one that goes over.
fn open_sheets(bytes: &[u8]) -> Result<calamine::Sheets<Cursor<&[u8]>>> {
    use calamine::{Reader, Sheets, Xls, XlsError, XlsOptions};
    let damaged = || Error::msg("the spreadsheet could not be read (damaged or password-protected)");
    let mut opts = XlsOptions::default();
    opts.max_cells = MAX_SHEET_CELLS as usize;
    match Xls::new_with_options(Cursor::new(bytes), opts) {
        Ok(x) => return Ok(Sheets::Xls(x)),
        Err(XlsError::CellLimitExceeded { requested, .. }) => {
            return Err(Error::msg(format!(
                "this old Excel file is too large or unusual to read safely (its sheets span {requested} cells, more than PhDeskAI reads); save it as .xlsx"
            )))
        }
        Err(XlsError::Password) => return Err(damaged()),
        Err(_) => {}
    }
    // Never calamine's automatic opener here: it would retry .xls with no cell limit.
    let c = || Cursor::new(bytes);
    if let Ok(x) = calamine::Xlsx::new(c()) {
        Ok(Sheets::Xlsx(x))
    } else if let Ok(x) = calamine::Xlsb::new(c()) {
        Ok(Sheets::Xlsb(x))
    } else if let Ok(x) = calamine::Ods::new(c()) {
        Ok(Sheets::Ods(x))
    } else {
        Err(damaged())
    }
}

fn sheet(bytes: &[u8], b: &mut Budget) -> Result<String> {
    use calamine::{Data, DataRef, Reader, Sheets};
    let too_wide = |name: &str, area: u64| format!("## Sheet: {name}\n[not read: the sheet spans {area} cells, more than PhDeskAI reads]\n\n");
    if bytes.starts_with(b"PK") {
        let mut z = open_zip(bytes)?;
        sheet_package_check(&mut z, b)?;
        if let Ok(xml) = part(&mut z, "content.xml", &mut Budget::new(SHEET_PART)) {
            let area = ods_area(&xml);
            if area > MAX_SHEET_CELLS {
                return Err(Error::msg(format!("the spreadsheet has a sheet of {area} cells, more than PhDeskAI reads")));
            }
        }
    }
    let mut wb = open_sheets(bytes)?;
    let names = wb.sheet_names().to_vec();
    let mut out = String::new();
    for name in names.iter().take(100) {
        // A first pass over the cells, which streams, says how big calamine's grid would be.
        let area = match &mut wb {
            Sheets::Xlsx(x) => match x.worksheet_cells_reader(name) {
                Ok(mut r) => sheet_area(&mut || loop {
                    match r.next_cell() {
                        Ok(Some(c)) if matches!(c.get_value(), DataRef::Empty) => continue,
                        Ok(Some(c)) => break Some(c.get_position()),
                        _ => break None,
                    }
                }),
                Err(_) => 0,
            },
            Sheets::Xlsb(x) => match x.worksheet_cells_reader(name) {
                Ok(mut r) => sheet_area(&mut || loop {
                    match r.next_cell() {
                        Ok(Some(c)) if matches!(c.get_value(), DataRef::Empty) => continue,
                        Ok(Some(c)) => break Some(c.get_position()),
                        _ => break None,
                    }
                }),
                Err(_) => 0,
            },
            _ => 0,
        };
        if area > MAX_SHEET_CELLS {
            out.push_str(&too_wide(name, area));
            continue;
        }
        let Ok(range) = wb.worksheet_range(name) else { continue };
        let (h, w) = range.get_size();
        out.push_str(&format!("## Sheet: {name} ({h} rows × {w} columns)\n"));
        for (i, r) in range.rows().enumerate() {
            if i >= MAX_ROWS {
                out.push_str(&format!("[…{} more rows not shown]\n", h - MAX_ROWS));
                break;
            }
            let last = r.iter().rposition(|c| !matches!(c, Data::Empty)).map(|p| p + 1).unwrap_or(0);
            if last == 0 {
                continue;
            }
            let cells: Vec<String> = r[..last.min(MAX_COLS)]
                .iter()
                .map(|c| match c {
                    Data::Empty => String::new(),
                    Data::Float(f) if f.fract() == 0.0 && f.abs() < 1e15 => format!("{}", *f as i64),
                    other => other.to_string().replace(['\n', '\r'], " ").replace('|', "\\|"),
                })
                .collect();
            // Row numbers as in Excel, so the model can refer to cells.
            out.push_str(&format!("{}: {}\n", range.start().map(|s| s.0 as usize).unwrap_or(0) + i + 1, cells.join(" | ")));
            if last > MAX_COLS {
                out.push_str("   […more columns not shown]\n");
            }
        }
        out.push('\n');
        if out.len() > MAX_CHARS * 4 {
            break;
        }
    }
    if out.is_empty() {
        return Err(Error::msg("the spreadsheet has no readable sheets"));
    }
    Ok(out)
}

// ---------- RTF ----------

/// Windows-1252 byte → character (0x80–0x9F differ from Latin-1).
fn cp1252(b: u8) -> char {
    const HI: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8D}', 'Ž', '\u{8F}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9D}', 'ž', 'Ÿ',
    ];
    if (0x80..0xA0).contains(&b) {
        HI[(b - 0x80) as usize]
    } else {
        b as char
    }
}

/// Deepest nesting of { } groups accepted in an RTF file.
const MAX_RTF_DEPTH: usize = 1000;

/// Plain text of an RTF file: text and paragraph breaks; fonts, colours, pictures and other hidden groups are
/// skipped. Bytes written as \'hh are read as Windows-1252 (Latin); \uN is Unicode.
fn rtf(bytes: &[u8]) -> Result<String> {
    const SKIP: &[&str] = &["fonttbl", "colortbl", "stylesheet", "info", "pict", "object", "header", "footer", "themedata", "datastore", "latentstyles", "generator", "listtable", "listoverridetable", "rsidtbl", "xmlnstbl", "fldinst"];
    let s = bytes;
    let mut out = String::new();
    // Group stack: is this group skipped? and its \ucN (fallback characters after \u).
    let mut stack: Vec<(bool, usize)> = vec![(false, 1)];
    let mut skip_chars = 0usize;
    let mut i = 0;
    while i < s.len() && out.len() < MAX_CHARS * 4 {
        let (skipping, uc) = *stack.last().unwrap_or(&(false, 1));
        match s[i] {
            b'{' => {
                // Real files nest a few dozen deep; millions of "{" would only grow this stack.
                if stack.len() > MAX_RTF_DEPTH {
                    return Err(Error::msg("the document is damaged"));
                }
                stack.push((skipping, uc));
                i += 1;
            }
            b'}' => {
                if stack.len() > 1 {
                    stack.pop();
                }
                i += 1;
            }
            b'\\' => {
                i += 1;
                let Some(&c) = s.get(i) else { break };
                if c == b'\'' {
                    let h = s.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
                    i += 3;
                    if skip_chars > 0 {
                        skip_chars -= 1;
                    } else if let (Some(b), false) = (h, skipping) {
                        out.push(cp1252(b));
                    }
                } else if c == b'*' {
                    if let Some(g) = stack.last_mut() {
                        g.0 = true;
                    }
                    i += 1;
                } else if !c.is_ascii_alphabetic() {
                    if !skipping {
                        match c {
                            b'\\' | b'{' | b'}' => out.push(c as char),
                            b'~' => out.push(' '),
                            b'\n' | b'\r' => out.push('\n'),
                            _ => {}
                        }
                    }
                    i += 1;
                } else {
                    let st = i;
                    while i < s.len() && s[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    let word = std::str::from_utf8(&s[st..i]).unwrap_or("");
                    let ns = i;
                    if s.get(i) == Some(&b'-') {
                        i += 1;
                    }
                    while i < s.len() && s[i].is_ascii_digit() {
                        i += 1;
                    }
                    let num: Option<i32> = std::str::from_utf8(&s[ns..i]).ok().and_then(|n| n.parse().ok());
                    if s.get(i) == Some(&b' ') {
                        i += 1;
                    }
                    if SKIP.contains(&word) {
                        if let Some(g) = stack.last_mut() {
                            g.0 = true;
                        }
                    } else if word == "uc" {
                        if let Some(g) = stack.last_mut() {
                            g.1 = num.unwrap_or(1).clamp(0, 8) as usize;
                        }
                    } else if !skipping {
                        match word {
                            "par" | "line" | "row" | "sect" | "page" => out.push('\n'),
                            "tab" | "cell" => out.push('\t'),
                            "u" => {
                                let n = num.unwrap_or(0);
                                let cp = if n < 0 { (n + 65536) as u32 } else { n as u32 };
                                out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                                skip_chars = uc;
                            }
                            "emdash" => out.push('—'),
                            "endash" => out.push('–'),
                            "lquote" => out.push('‘'),
                            "rquote" => out.push('’'),
                            "ldblquote" => out.push('“'),
                            "rdblquote" => out.push('”'),
                            "bullet" => out.push('•'),
                            _ => {}
                        }
                    }
                }
            }
            b'\r' | b'\n' => i += 1,
            _ => {
                // A run of plain bytes (UTF-8 in modern files, else Latin).
                let st = i;
                while i < s.len() && !matches!(s[i], b'{' | b'}' | b'\\' | b'\r' | b'\n') {
                    i += 1;
                }
                if skipping {
                    continue;
                }
                let mut run = &s[st..i];
                while skip_chars > 0 && !run.is_empty() {
                    run = &run[1..];
                    skip_chars -= 1;
                }
                match std::str::from_utf8(run) {
                    Ok(t) => out.push_str(t),
                    Err(_) => out.extend(run.iter().map(|b| *b as char)),
                }
            }
        }
    }
    // UTF-16 pairs written as two \u values.
    let units: Vec<u16> = out.chars().flat_map(|c| if (c as u32) < 0x10000 { vec![c as u32 as u16] } else { c.encode_utf16(&mut [0; 2]).to_vec() }).collect();
    Ok(String::from_utf16_lossy(&units))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip_of(files: &[(&str, &str)]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (n, c) in files {
            w.start_file(*n, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(c.as_bytes()).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    #[test]
    fn kinds_by_ending() {
        assert_eq!(kind_of("Offer.PDF"), Some(Kind::Pdf));
        assert_eq!(kind_of("a.b.xlsx"), Some(Kind::Sheet));
        assert_eq!(kind_of("notes.txt"), None);
        assert_eq!(kind_of("docx"), None);
    }

    #[test]
    fn word_text_headings_and_tables() {
        let xml = r#"<w:document><w:body>
          <w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Offer</w:t></w:r></w:p>
          <w:p><w:r><w:t xml:space="preserve">Price: 5 &amp; up</w:t></w:r><w:r><w:tab/><w:t>ok</w:t></w:r></w:p>
          <w:tbl><w:tr><w:tc><w:p><w:r><w:t>Item</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Qty</w:t></w:r></w:p></w:tc></w:tr>
          <w:tr><w:tc><w:p><w:r><w:t>বই</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>2</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
        </w:body></w:document>"#;
        let d = extract("a.docx", &zip_of(&[("word/document.xml", xml)])).unwrap();
        assert!(d.text.contains("# Offer"), "{}", d.text);
        assert!(d.text.contains("Price: 5 & up\tok"), "{}", d.text);
        assert!(d.text.contains("| Item | Qty |\n| --- | --- |\n| বই | 2 |"), "{}", d.text);
    }

    #[test]
    fn slides_in_number_order() {
        let s = |t: &str| format!("<p:sld><a:p><a:r><a:t>{t}</a:t></a:r></a:p></p:sld>");
        let d = extract("a.pptx", &zip_of(&[("ppt/slides/slide10.xml", &s("ten")), ("ppt/slides/slide2.xml", &s("two"))])).unwrap();
        assert!(d.text.find("two").unwrap() < d.text.find("ten").unwrap(), "{}", d.text);
        assert!(d.text.contains("--- Slide 2 ---"));
    }

    #[test]
    fn rtf_text_without_the_hidden_groups() {
        let r = [br"{\rtf1\ansi{\fonttbl{\f0 Helvetica;}}{\*\generator X;}\f0 Hello \b world\b0\par caf\'e9 ".as_slice(), b"\\u2476?\\u2494?", br" done\par}"].concat();
        let d = extract("a.rtf", &r).unwrap();
        assert_eq!(d.text, "Hello world\ncafé বা done");
    }

    #[test]
    fn files_inside_a_zip() {
        assert_eq!(zip_split("in/Client.ZIP/docs/brief.txt"), Some(("in/Client.ZIP", "docs/brief.txt")));
        assert_eq!(zip_split("in/client.zip"), None);
        assert_eq!(zip_split("in/client.zip/"), None);
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("c.zip");
        let word = zip_of(&[("word/document.xml", "<w:p><w:r><w:t>Budget is 500</w:t></w:r></w:p>")]);
        let mut w = zip::ZipWriter::new(std::fs::File::create(&p).unwrap());
        w.start_file("notes/brief.txt", zip::write::SimpleFileOptions::default()).unwrap();
        w.write_all("The client wants blue.".as_bytes()).unwrap();
        w.start_file("offer.docx", zip::write::SimpleFileOptions::default()).unwrap();
        w.write_all(&word).unwrap();
        w.start_file("logo.bin", zip::write::SimpleFileOptions::default()).unwrap();
        w.write_all(&[0, 1, 2, 0]).unwrap();
        w.finish().unwrap();
        let (list, total) = zip_list(&p).unwrap();
        assert_eq!(total, 3);
        assert_eq!(list.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), ["logo.bin", "notes/brief.txt", "offer.docx"]);
        assert_eq!(zip_read(&p, "notes/brief.txt").unwrap(), "The client wants blue.");
        assert_eq!(zip_read(&p, "offer.docx").unwrap(), "Budget is 500");
        assert!(zip_read(&p, "logo.bin").is_err());
        assert!(zip_read(&p, "../etc/passwd").is_err());
    }

    #[test]
    fn damaged_files_are_errors_not_crashes() {
        assert!(extract("a.docx", b"not a zip").is_err());
        assert!(extract("a.pdf", b"%PDF-1.4 broken").is_err());
        assert!(extract("a.xlsx", b"\0\0\0").is_err());
        assert!(extract("a.pptx", &zip_of(&[("x", "y")])).is_err());
    }

    #[test]
    fn a_part_that_unpacks_too_big_is_refused() {
        let big = "a".repeat((MAX_PART + 10) as usize);
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        w.start_file("word/document.xml", zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated)).unwrap();
        w.write_all(big.as_bytes()).unwrap();
        let z = w.finish().unwrap().into_inner();
        assert!(z.len() < 1 << 20);
        assert!(extract("a.docx", &z).is_err());
    }

    /// A zip in which `copies` entries all hold the same deflated data (compressed once, copied raw).
    fn zip_copies(content: &[u8], names: &[String]) -> Vec<u8> {
        let mut one = zip::ZipWriter::new(Cursor::new(Vec::new()));
        one.start_file("x", zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated)).unwrap();
        one.write_all(content).unwrap();
        let one = one.finish().unwrap().into_inner();
        let mut src = zip::ZipArchive::new(Cursor::new(one)).unwrap();
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for n in names {
            w.raw_copy_file_rename(src.by_index(0).unwrap(), n).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    #[test]
    fn rtf_deep_nesting_is_refused() {
        let deep = [b"{\\rtf1 ".as_slice(), &vec![b'{'; 100_000], b"x"].concat();
        assert!(extract("a.rtf", &deep).is_err());
        let fine = [b"{\\rtf1 ".as_slice(), &vec![b'{'; 900], b"Hello there"].concat();
        assert_eq!(extract("a.rtf", &fine).unwrap().text, "Hello there");
    }

    #[test]
    fn slides_share_one_unpack_budget() {
        // Each slide is under the per-part limit; together they are over the per-document one.
        let per = (MAX_UNPACKED / 5 + (1 << 20)) as usize;
        assert!((per as u64) < MAX_PART);
        let mut slide = b"<p:sld><a:t>hi</a:t></p:sld>".to_vec();
        slide.resize(per, b' ');
        let names: Vec<String> = (1..=5).map(|i| format!("ppt/slides/slide{i}.xml")).collect();
        let z = zip_copies(&slide, &names);
        assert!((z.len() as u64) < MAX_BYTES);
        assert!(extract("a.pptx", &z).is_err());
        let z = zip_copies(&slide, &names[..2]);
        assert!(extract("a.pptx", &z).unwrap().text.contains("--- Slide 2 ---"));
    }

    fn write_zip(p: &std::path::Path, files: &[(String, Vec<u8>)]) {
        let mut w = zip::ZipWriter::new(std::fs::File::create(p).unwrap());
        for (n, c) in files {
            w.start_file(n.as_str(), zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(c).unwrap();
        }
        w.finish().unwrap();
    }

    #[test]
    fn zip_digest_names_and_list_stay_in_budget() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("names.zip");
        let long = format!("{}.txt", "n".repeat(5000));
        let mut files: Vec<(String, Vec<u8>)> = (0..1000).map(|i| (format!("{i:04}-{}.txt", "x".repeat(90)), b"text".to_vec())).collect();
        files.push((long, b"the long one".to_vec()));
        write_zip(&p, &files);
        let budget = 20_000;
        let out = zip_digest(&p, budget).unwrap();
        assert!(!out.contains(&"n".repeat(NAME_SHOWN + 1)), "a long name is shown whole");
        assert!(out.contains("more files not listed"), "{}", &out[..300]);
        assert!(out.chars().count() < budget + 500, "{} chars", out.chars().count());
    }

    #[test]
    fn zip_digest_opens_a_limited_number_of_files() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("many.zip");
        let files: Vec<(String, Vec<u8>)> = (0..DIGEST_READS + 50).map(|i| (format!("f{i:04}.txt"), b"x".to_vec())).collect();
        write_zip(&p, &files);
        let out = zip_digest(&p, 10_000_000).unwrap();
        assert_eq!(out.matches("=====\nx\n").count(), DIGEST_READS);
        assert!(out.contains("[50 more files were not opened"), "{}", &out[out.len() - 200..]);
    }

    #[test]
    fn zip_digest_has_one_unpack_budget() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("bomb.zip");
        let per = (DIGEST_UNPACKED / 4) as usize;
        assert!((per as u64) < MAX_BYTES);
        let mut text = b"readable ".to_vec();
        text.resize(per, b'a');
        let names: Vec<String> = (1..=6).map(|i| format!("f{i}.txt")).collect();
        std::fs::write(&p, zip_copies(&text, &names)).unwrap();
        let out = zip_digest(&p, 10_000_000).unwrap();
        // Four use up the budget exactly; the other two are not opened.
        assert_eq!(out.matches("readable").count(), 4, "{}", out.len());
        assert!(out.contains("[2 more files were not opened"));
    }

    /// A minimal .xlsx with the given cells (reference, number).
    fn xlsx_of(cells: &[(&str, &str)]) -> Vec<u8> {
        let rows: String = cells.iter().map(|(r, v)| format!(r#"<row r="{}"><c r="{r}"><v>{v}</v></c></row>"#, r.trim_start_matches(|c: char| c.is_ascii_alphabetic()))).collect();
        zip_of(&[
            ("[Content_Types].xml", r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#),
            ("_rels/.rels", r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#),
            ("xl/workbook.xml", r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#),
            ("xl/_rels/workbook.xml.rels", r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#),
            ("xl/worksheets/sheet1.xml", &format!(r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:XFD1048576"/><sheetData>{rows}</sheetData></worksheet>"#)),
        ])
    }

    #[test]
    fn far_apart_cells_do_not_build_a_huge_grid() {
        let ok = extract("a.xlsx", &xlsx_of(&[("A1", "7"), ("B3", "8")])).unwrap();
        assert!(ok.text.contains("1: 7"), "{}", ok.text);
        // A1 and E1000001: 5,000,005 cells for calamine's dense grid.
        let far = extract("a.xlsx", &xlsx_of(&[("A1", "7"), ("E1000001", "8")])).unwrap();
        assert!(far.text.contains("not read"), "{}", &far.text[..far.text.len().min(300)]);
    }

    /// A minimal legacy .xls (an OLE2/CFB container, version 3, with a BIFF8 "Workbook" stream): one worksheet per
    /// entry of `sheets`, each with the given number cells (row, column, value).
    fn xls_of(sheets: &[&[(u16, u16, f64)]]) -> Vec<u8> {
        fn rec(out: &mut Vec<u8>, typ: u16, data: &[u8]) {
            out.extend(typ.to_le_bytes());
            out.extend((data.len() as u16).to_le_bytes());
            out.extend(data);
        }
        let bof = |dt: u16| [&0x0600u16.to_le_bytes()[..], &dt.to_le_bytes(), &[0u8; 12]].concat();
        let sheet_rec = |pos: u32, i: usize| {
            let name = format!("S{i}");
            [&pos.to_le_bytes()[..], &[0, 0, name.len() as u8, 0], name.as_bytes()].concat()
        };
        // Globals first, with placeholder sheet offsets, then each sheet's substream.
        let globals_len = |n: usize| -> usize { 4 + 16 + (0..n).map(|i| 4 + sheet_rec(0, i).len()).sum::<usize>() + 4 };
        let mut subs = Vec::new();
        let mut offsets = Vec::new();
        for cells in sheets {
            offsets.push((globals_len(sheets.len()) + subs.len()) as u32);
            rec(&mut subs, 0x0809, &bof(0x0010));
            for &(r, c, v) in *cells {
                rec(&mut subs, 0x0203, &[&r.to_le_bytes()[..], &c.to_le_bytes(), &0u16.to_le_bytes(), &v.to_le_bytes()].concat());
            }
            rec(&mut subs, 0x000A, &[]);
        }
        let mut wb = Vec::new();
        rec(&mut wb, 0x0809, &bof(0x0005));
        for (i, pos) in offsets.iter().enumerate() {
            rec(&mut wb, 0x0085, &sheet_rec(*pos, i));
        }
        rec(&mut wb, 0x000A, &[]);
        assert_eq!(wb.len(), globals_len(sheets.len()));
        wb.extend(subs);
        // At least 4096 bytes, so the stream lives in normal sectors (no mini stream).
        let size = wb.len().max(4096);
        wb.resize(size.div_ceil(512) * 512, 0);
        let n = wb.len() / 512;
        assert!(n + 2 <= 128, "test workbook too large for one FAT sector");
        const END: u32 = 0xFFFF_FFFE;
        const FREE: u32 = 0xFFFF_FFFF;
        // Header: sector 0 = FAT, sector 1 = directory, sectors 2.. = the Workbook stream.
        let mut f = vec![0u8; 512];
        f[..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
        let put = |f: &mut [u8], at: usize, v: &[u8]| f[at..at + v.len()].copy_from_slice(v);
        put(&mut f, 24, &0x003Eu16.to_le_bytes());
        put(&mut f, 26, &3u16.to_le_bytes());
        put(&mut f, 28, &0xFFFEu16.to_le_bytes());
        put(&mut f, 30, &9u16.to_le_bytes());
        put(&mut f, 32, &6u16.to_le_bytes());
        put(&mut f, 44, &1u32.to_le_bytes());
        put(&mut f, 48, &1u32.to_le_bytes());
        put(&mut f, 56, &4096u32.to_le_bytes());
        put(&mut f, 60, &END.to_le_bytes());
        put(&mut f, 68, &END.to_le_bytes());
        put(&mut f, 76, &0u32.to_le_bytes());
        for i in 1..109 {
            put(&mut f, 76 + i * 4, &FREE.to_le_bytes());
        }
        let mut fat = vec![FREE; 128];
        fat[0] = 0xFFFF_FFFD;
        fat[1] = END;
        for s in 0..n {
            fat[2 + s] = if s + 1 == n { END } else { (3 + s) as u32 };
        }
        f.extend(fat.iter().flat_map(|v| v.to_le_bytes()));
        let entry = |name: &str, typ: u8, child: u32, start: u32, size: u32| {
            let mut e = vec![0u8; 128];
            if !name.is_empty() {
                let units: Vec<u8> = name.encode_utf16().chain([0]).flat_map(|u| u.to_le_bytes()).collect();
                e[..units.len()].copy_from_slice(&units);
                e[64..66].copy_from_slice(&(units.len() as u16).to_le_bytes());
                e[67] = 1;
            }
            e[66] = typ;
            e[68..72].copy_from_slice(&FREE.to_le_bytes());
            e[72..76].copy_from_slice(&FREE.to_le_bytes());
            e[76..80].copy_from_slice(&child.to_le_bytes());
            e[116..120].copy_from_slice(&start.to_le_bytes());
            e[120..124].copy_from_slice(&size.to_le_bytes());
            e
        };
        f.extend(entry("Root Entry", 5, 1, END, 0));
        f.extend(entry("Workbook", 2, FREE, 2, size as u32));
        f.extend(entry("", 0, FREE, 0, 0));
        f.extend(entry("", 0, FREE, 0, 0));
        f.extend(wb);
        f
    }

    #[test]
    fn small_old_excel_file_is_read() {
        let t = extract("a.xls", &xls_of(&[&[(0, 0, 7.0), (2, 1, 8.0)], &[(0, 0, 9.0)]])).unwrap().text;
        assert!(t.contains("## Sheet: S0 (3 rows × 2 columns)") && t.contains("1: 7") && t.contains("3:  | 8"), "{t}");
        assert!(t.contains("## Sheet: S1") && t.contains("1: 9"), "{t}");
    }

    #[test]
    fn old_excel_sheet_larger_than_the_limit_is_refused() {
        // A1 and IV20000: a 20,000 × 256 = 5,120,000-cell grid (just over MAX_SHEET_CELLS) from two cells.
        let e = extract("a.xls", &xls_of(&[&[(0, 0, 1.0), (19_999, 255, 2.0)]])).map(|d| d.text[..d.text.len().min(200)].to_string());
        assert!(e.as_ref().is_err_and(|e| e.to_string().contains("save it as .xlsx")), "{e:?}");
    }

    #[test]
    fn old_excel_far_apart_cells_on_several_sheets_are_refused_before_the_grid() {
        // A1 and IV65536 on 8 sheets: 8 × 16,777,216 cells (~4 GB of grid) from 16 cells. Refused while opening,
        // before the first grid is built (this test would take gigabytes otherwise).
        let far: &[(u16, u16, f64)] = &[(0, 0, 1.0), (65_535, 255, 2.0)];
        let e = extract("a.xls", &xls_of(&[far; 8])).map(|d| d.text.len());
        assert!(e.as_ref().is_err_and(|e| e.to_string().contains("too large or unusual")), "{e:?}");
    }

    #[test]
    fn old_excel_limit_counts_all_sheets_together() {
        // Each sheet alone (2,000 × 256 = 512,000 cells) is fine; .xls keeps every sheet's grid in memory at
        // once, so 10 of them (5,120,000) go over.
        let mid: &[(u16, u16, f64)] = &[(0, 0, 1.0), (1_999, 255, 2.0)];
        assert!(extract("a.xls", &xls_of(&[mid; 9])).is_ok());
        assert!(extract("a.xls", &xls_of(&[mid; 10])).is_err());
    }

    #[test]
    fn damaged_old_excel_files_are_errors() {
        let good = xls_of(&[&[(0, 0, 7.0)]]);
        for cut in [8, 100, 511, 600, 1100, 1600, good.len() - 1000] {
            assert!(extract("a.xls", &good[..cut]).is_err(), "cut at {cut}");
        }
        // A FAT chain that loops back on itself.
        let mut cyclic = good.clone();
        let at = 512 + 4 * 3;
        cyclic[at..at + 4].copy_from_slice(&2u32.to_le_bytes());
        assert!(extract("a.xls", &cyclic).is_err());
    }

    #[test]
    fn a_spreadsheet_part_that_unpacks_too_big_is_refused() {
        let base = xlsx_of(&[("A1", "1")]);
        let mut src = zip::ZipArchive::new(Cursor::new(base)).unwrap();
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for i in 0..src.len() {
            w.raw_copy_file(src.by_index(i).unwrap()).unwrap();
        }
        let o = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        w.start_file("xl/media/junk.bin", o).unwrap();
        let chunk = vec![0u8; 1 << 20];
        for _ in 0..(SHEET_PART >> 20) + 1 {
            w.write_all(&chunk).unwrap();
        }
        let z = w.finish().unwrap().into_inner();
        assert!((z.len() as u64) < MAX_BYTES);
        assert!(extract("a.xlsx", &z).is_err());
    }

    #[test]
    fn ods_repeated_cells_are_counted_before_opening() {
        let ods = |rows: u32, cols: u32| {
            let content = format!(
                r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:spreadsheet><table:table table:name="T"><table:table-row table:number-rows-repeated="{rows}"><table:table-cell table:number-columns-repeated="{cols}" office:value-type="float" office:value="1"><text:p>1</text:p></table:table-cell></table:table-row><table:table-row table:number-rows-repeated="1048000"><table:table-cell table:number-columns-repeated="1024"/></table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#
            );
            let manifest = r#"<?xml version="1.0"?><manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"><manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.spreadsheet"/><manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/></manifest:manifest>"#;
            zip_of(&[("mimetype", "application/vnd.oasis.opendocument.spreadsheet"), ("META-INF/manifest.xml", manifest), ("content.xml", &content)])
        };
        let small = extract("a.ods", &ods(2, 3)).unwrap();
        assert!(small.text.contains("2: 1 | 1 | 1"), "{}", small.text);
        // 3,000 × 2,000 = 6 million cells from a file of a few hundred bytes.
        assert!(extract("a.ods", &ods(3000, 2000)).is_err());
        assert_eq!(ods_area(&String::from_utf8_lossy(&{
            let mut z = zip::ZipArchive::new(Cursor::new(ods(2, 3))).unwrap();
            let mut s = Vec::new();
            z.by_name("content.xml").unwrap().read_to_end(&mut s).unwrap();
            s
        })), 6);
    }

    /// A PDF with one page per text, in Helvetica.
    fn pdf_of(texts: &[String]) -> Vec<u8> {
        use pdf_extract::{Dictionary, Document, Object, Stream};
        let name = |s: &str| Object::Name(s.as_bytes().to_vec());
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let mut font = Dictionary::new();
        font.set("Type", name("Font"));
        font.set("Subtype", name("Type1"));
        font.set("BaseFont", name("Helvetica"));
        let font = doc.add_object(font);
        let mut fonts = Dictionary::new();
        fonts.set("F1", Object::Reference(font));
        let mut res = Dictionary::new();
        res.set("Font", Object::Dictionary(fonts));
        let res = doc.add_object(res);
        let mut kids = Vec::new();
        for t in texts {
            let c = doc.add_object(Stream::new(Dictionary::new(), format!("BT /F1 12 Tf 72 700 Td ({t}) Tj ET").into_bytes()));
            let mut p = Dictionary::new();
            p.set("Type", name("Page"));
            p.set("Parent", Object::Reference(pages_id));
            p.set("Contents", Object::Reference(c));
            p.set("Resources", Object::Reference(res));
            p.set("MediaBox", Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()]));
            kids.push(Object::Reference(doc.add_object(p)));
        }
        let mut pages = Dictionary::new();
        pages.set("Type", name("Pages"));
        pages.set("Count", Object::Integer(kids.len() as i64));
        pages.set("Kids", Object::Array(kids));
        doc.objects.insert(pages_id, Object::Dictionary(pages));
        let mut cat = Dictionary::new();
        cat.set("Type", name("Catalog"));
        cat.set("Pages", Object::Reference(pages_id));
        let cat = doc.add_object(cat);
        doc.trailer.set("Root", Object::Reference(cat));
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        out
    }

    #[test]
    fn pdf_pages_marked_and_scanned_pages_found() {
        let d = extract("a.pdf", &pdf_of(&["Hello from page one".into(), "x".into(), "Third page here".into()])).unwrap();
        assert_eq!(d.pages, 3);
        assert_eq!(d.scanned_pages, vec![2]);
        assert!(d.text.contains("--- Page 1 ---\nHello from page one"), "{}", d.text);
        assert!(d.text.contains("--- Page 3 ---\nThird page here"), "{}", d.text);
        assert!(!d.text.contains("only the first"));
    }

    #[test]
    fn pdf_page_count_is_capped() {
        let texts: Vec<String> = (1..=MAX_PDF_PAGES + 5).map(|i| format!("Page number {i}")).collect();
        let d = extract("a.pdf", &pdf_of(&texts)).unwrap();
        assert_eq!(d.pages as usize, MAX_PDF_PAGES);
        assert!(d.text.contains(&format!("only the first {MAX_PDF_PAGES} pages were read")));
    }

    #[test]
    fn pdf_text_stops_at_the_budget_while_reading() {
        let long = "Lorem ipsum dolor sit amet ".repeat(200);
        let (pages, more) = pdf_pages(&pdf_of(&[long.clone(), long]), 10, 1000).unwrap();
        assert!(more);
        assert_eq!(pages.len(), 1);
        assert!(pages[0].len() <= 1000 && pages[0].trim_start().starts_with("Lorem ipsum"), "{:?}", &pages[0][..40]);
    }
}
