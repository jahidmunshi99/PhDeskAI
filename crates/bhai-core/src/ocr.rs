//! Text in pictures for local models that cannot see: the bundled `bhai-ocr` (macOS Vision, offline) reads each
//! picture once, and the words go to the model as an attachment of the message. macOS reads English and ~30 other
//! languages, not Bangla.

use crate::{Error, Result};
use base64::Engine as _;
use std::path::Path;
use std::time::Duration;

/// Most text kept per picture.
pub const MAX_CHARS: usize = 20_000;

/// Reads the text in one `data:image/...;base64,` picture. `Ok("")` = no text found.
pub async fn read(bin: &Path, tmp_dir: &Path, data_url: &str) -> Result<String> {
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
    struct Cleanup<'a>(&'a Path);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.0);
        }
    }
    let _c = Cleanup(&file);
    let child = tokio::process::Command::new(bin)
        .arg(&file)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| Error::msg(format!("could not start text reading: {e}")))?;
    // The first run after install loads macOS's recognition model (~1 minute); later ones take a fraction of a second.
    let out = tokio::time::timeout(Duration::from_secs(120), child.wait_with_output()).await.map_err(|_| Error::msg("reading the picture took too long"))??;
    if !out.status.success() {
        return Err(Error::msg("could not read the picture"));
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok(match text.char_indices().nth(MAX_CHARS) {
        Some((i, _)) => format!("{}\n[…cut]", &text[..i]),
        None => text,
    })
}
