//! Text in pictures for local models that cannot see: the bundled `bhai-ocr` (macOS Vision, offline) reads each
//! picture once, and the words go to the model as an attachment of the message. macOS reads English and ~30 other
//! languages but not Bangla, so the bundled Tesseract (Bangla + English) reads it too, and its text is used when
//! it found Bangla letters.

use crate::{Error, Result};
use base64::Engine as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Most text kept per picture.
pub const MAX_CHARS: usize = 20_000;

/// The programs that read pictures.
#[derive(Clone, Debug)]
pub struct Ocr {
    /// `bhai-ocr` (macOS Vision; also turns a picture into PGM for Tesseract).
    pub helper: PathBuf,
    /// Private temp folder.
    pub tmp: PathBuf,
    /// `tesseract` + its language data folder (ben/eng.traineddata), when bundled.
    pub tesseract: Option<(PathBuf, PathBuf)>,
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
    let out = tokio::time::timeout(Duration::from_secs(secs), child.wait_with_output()).await.map_err(|_| Error::msg("reading the picture took too long"))??;
    if !out.status.success() {
        return Err(Error::msg("could not read the picture"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// At least three Bangla letters (vowels and consonants; digits and signs don't count).
fn has_bangla(s: &str) -> bool {
    s.chars().filter(|c| matches!(c, '\u{0985}'..='\u{09B9}' | '\u{09CE}' | '\u{09DC}'..='\u{09DF}')).count() >= 3
}

/// Tesseract's text of the picture file (Bangla + English), or None when it is not bundled or fails.
async fn tesseract(o: &Ocr, file: &Path) -> Option<String> {
    let (bin, data) = o.tesseract.as_ref().filter(|(b, d)| b.is_file() && d.join("ben.traineddata").is_file())?;
    let pgm = o.tmp.join(format!("ocr-{}.pgm", crate::new_id()));
    let _c = Cleanup(vec![pgm.clone()]);
    run(tokio::process::Command::new(&o.helper).arg("--pgm").arg(file).arg(&pgm), 20).await.ok()?;
    // OMP_THREAD_LIMIT: no thread storm on big pictures. Only this data folder is read (no TESSDATA_PREFIX from outside).
    run(
        tokio::process::Command::new(bin)
            .env_clear()
            .env("OMP_THREAD_LIMIT", "2")
            .arg(&pgm)
            .arg("-")
            .args(["-l", "ben+eng", "--psm", "3", "--tessdata-dir"])
            .arg(data),
        20,
    )
    .await
    .ok()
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
        _ => return Err(Error::msg("not a supported picture type")),
    };
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64.trim()).map_err(|_| Error::msg("damaged picture"))?;
    crate::store::make_private_dir(tmp_dir)?;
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
    Ok(match text.char_indices().nth(MAX_CHARS) {
        Some((i, _)) => format!("{}\n[…cut]", &text[..i]),
        None => text,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn bangla_needs_a_few_letters() {
        assert!(super::has_bangla("মোট দাম ৫০৯০"));
        assert!(!super::has_bangla("Order #1042 · ক"));
        assert!(!super::has_bangla("Total ৫০৯০ ৳"));
    }
}
