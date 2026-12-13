//! Text in pictures for local models that cannot see: the bundled `phdeskai-ocr` (macOS Vision, offline) reads each
//! picture once, and the words go to the model as an attachment of the message. macOS reads English and ~30 other
//! languages but not Bangla, so the bundled Tesseract (Bangla + English) reads it too, and its text is used when
//! it found Bangla letters.
//!
//! Windows and Linux have no `phdeskai-ocr`: the picture is decoded in Rust (`crate::picture`) and Tesseract reads it
//! twice, English alone and Bangla + English; the Bangla reading wins when it found Bangla letters (the same rule).

use crate::{Error, Result};
use base64::Engine as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Most text kept per picture.
pub const MAX_CHARS: usize = 20_000;

/// The programs that read pictures.
#[derive(Clone, Debug)]
pub struct Ocr {
    /// `phdeskai-ocr` (macOS Vision; also turns a picture into PGM for Tesseract).
    pub helper: PathBuf,
    /// Private temp folder.
    pub tmp: PathBuf,
    /// `tesseract` + its language data folder (ben/eng.traineddata), when bundled.
    pub tesseract: Option<(PathBuf, PathBuf)>,
}

/// Rust decoding + Tesseract only (Windows, Linux). macOS uses `phdeskai-ocr` unless a test turns this on.
static PORTABLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(!cfg!(target_os = "macos"));

/// Tests on macOS: read pictures the way Windows and Linux do.
pub fn force_portable(on: bool) {
    PORTABLE.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn portable() -> bool {
    PORTABLE.load(std::sync::atomic::Ordering::Relaxed)
}

/// A file that exists and is not an empty placeholder.
fn real_file(p: &Path) -> bool {
    std::fs::metadata(p).map(|m| m.is_file() && m.len() > 0).unwrap_or(false)
}

impl Ocr {
    /// Tesseract and both language files, when bundled.
    pub(crate) fn tess(&self) -> Option<(&Path, &Path)> {
        let (b, d) = self.tesseract.as_ref()?;
        (real_file(b) && real_file(&d.join("ben.traineddata")) && real_file(&d.join("eng.traineddata"))).then_some((b.as_path(), d.as_path()))
    }

    /// Whether pictures can be read on this computer.
    pub fn available(&self) -> bool {
        if portable() {
            self.tess().is_some()
        } else {
            real_file(&self.helper)
        }
    }
}

/// Tesseract reading `pgm` in languages `langs`, printing to stdout. Only this data folder is read (no
/// TESSDATA_PREFIX from outside); OMP_THREAD_LIMIT: no thread storm on big pictures.
pub(crate) fn tess_args(bin: &Path, data: &Path, pgm: &Path, langs: &str) -> std::process::Command {
    let mut c = std::process::Command::new(bin);
    c.env_clear().env("OMP_THREAD_LIMIT", "2");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // Windows programs need SystemRoot even with nothing else; no console window flashes up.
        if let Some(v) = std::env::var_os("SystemRoot") {
            c.env("SystemRoot", v);
        }
        c.creation_flags(0x0800_0000);
    }
    c.arg(pgm).arg("-").args(["-l", langs, "--psm", "3", "--tessdata-dir"]).arg(data);
    c
}

/// Of Tesseract's English and Bangla + English readings: the Bangla one when it found Bangla letters.
pub(crate) fn pick(eng: Option<String>, ben: Option<String>) -> Option<String> {
    match (eng, ben) {
        (_, Some(b)) if has_bangla(&b) => Some(b),
        (Some(e), b) if !e.trim().is_empty() || b.is_none() => Some(e),
        (_, b) => b,
    }
}

struct Cleanup(Vec<PathBuf>);
impl Drop for Cleanup {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

async fn run(cmd: &mut tokio::process::Command, secs: u64) -> Result<String> {
    let child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| Error::msg(format!("could not start text reading: {e}")))?;
    #[cfg(windows)]
    crate::engine::win::adopt(&child);
    let out = tokio::time::timeout(Duration::from_secs(secs), child.wait_with_output()).await.map_err(|_| Error::msg("reading the picture took too long"))??;
    if !out.status.success() {
        return Err(Error::msg("could not read the picture"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// At least three Bangla letters (vowels and consonants; digits and signs don't count).
pub(crate) fn has_bangla(s: &str) -> bool {
    s.chars().filter(|c| matches!(c, '\u{0985}'..='\u{09B9}' | '\u{09CE}' | '\u{09DC}'..='\u{09DF}')).count() >= 3
}

/// Tesseract's text of the picture file (Bangla + English), or None when it is not bundled or fails. macOS.
async fn tesseract(o: &Ocr, file: &Path) -> Option<String> {
    let (bin, data) = o.tess()?;
    let pgm = o.tmp.join(format!("ocr-{}.pgm", crate::new_id()));
    let _c = Cleanup(vec![pgm.clone()]);
    run(tokio::process::Command::new(&o.helper).arg("--pgm").arg(file).arg(&pgm), 20).await.ok()?;
    run(&mut tokio::process::Command::from(tess_args(bin, data, &pgm, "ben+eng")), 20).await.ok()
}

/// Windows/Linux: the picture decoded in Rust, then Tesseract in English and in Bangla + English at once.
async fn read_portable(o: &Ocr, bytes: Vec<u8>) -> Result<String> {
    let (bin, data) = o.tess().ok_or_else(|| Error::msg("the text reader is not installed"))?;
    let gray = tokio::task::spawn_blocking(move || crate::picture::decode_gray(&bytes)).await.map_err(|_| Error::msg("could not read the picture"))??;
    let pgm = o.tmp.join(format!("ocr-{}.pgm", crate::new_id()));
    let _c = Cleanup(vec![pgm.clone()]);
    let p = pgm.clone();
    tokio::task::spawn_blocking(move || crate::picture::write_pgm(&gray, &p)).await.map_err(|_| Error::msg("could not read the picture"))??;
    let mut c_eng = tokio::process::Command::from(tess_args(bin, data, &pgm, "eng"));
    let mut c_ben = tokio::process::Command::from(tess_args(bin, data, &pgm, "ben+eng"));
    let (eng, ben) = tokio::join!(run(&mut c_eng, 60), run(&mut c_ben, 60));
    if let (Err(e), Err(_)) = (&eng, &ben) {
        return Err(Error::msg(e.to_string()));
    }
    Ok(pick(eng.ok(), ben.ok()).unwrap_or_default())
}

/// Reads the text in one `data:image/...;base64,` picture. `Ok("")` = no text found.
pub async fn read(o: &Ocr, data_url: &str) -> Result<String> {
    let (bin, tmp_dir) = (&o.helper, &o.tmp);
    let rest = data_url.strip_prefix("data:").ok_or_else(|| Error::msg("not a picture"))?;
    let (mime, b64) = rest.split_once(";base64,").ok_or_else(|| Error::msg("not a picture"))?;
    let ext = match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        _ => return Err(Error::msg("not a supported picture type")),
    };
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64.trim()).map_err(|_| Error::msg("damaged picture"))?;
    crate::store::make_private_dir(tmp_dir)?;
    if portable() {
        return read_portable(o, bytes).await.map(cut);
    }
    let file = tmp_dir.join(format!("ocr-{}.{ext}", crate::new_id()));
    crate::store::write_private(&file, &bytes)?;
    let _c = Cleanup(vec![file.clone()]);
    // Both readers at once. The first Vision run after install loads macOS's model (~1 minute); later ones are fast.
    let mut vcmd = tokio::process::Command::new(bin);
    vcmd.arg(&file);
    let (vision, tess) = tokio::join!(run(&mut vcmd, 120), tesseract(o, &file));
    let text = match tess {
        Some(t) if has_bangla(&t) => t,
        _ => vision?,
    };
    Ok(cut(text))
}

fn cut(text: String) -> String {
    match text.char_indices().nth(MAX_CHARS) {
        Some((i, _)) => format!("{}\n[…cut]", &text[..i]),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn bangla_needs_a_few_letters() {
        assert!(super::has_bangla("মোট দাম ৫০৯০"));
        assert!(!super::has_bangla("Order #1042 · ক"));
        assert!(!super::has_bangla("Total ৫০৯০ ৳"));
    }

    #[test]
    fn bangla_reading_wins_only_with_bangla() {
        use super::pick;
        assert_eq!(pick(Some("Total 50".into()), Some("মোট দাম ৫০".into())).as_deref(), Some("মোট দাম ৫০"));
        assert_eq!(pick(Some("Total 50".into()), Some("Tota1 5O".into())).as_deref(), Some("Total 50"));
        assert_eq!(pick(Some("".into()), Some("x".into())).as_deref(), Some("x"));
        assert_eq!(pick(None, None), None);
    }
}
