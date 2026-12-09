//! Offline voice input: speech-to-text with whisper.cpp's `whisper-cli`, which ships inside the app.
//! The speech model is a one-time download from a fixed address, resumable, and kept only if its
//! SHA-256 matches the pinned value. whisper-cli runs once per recording, so nothing stays in memory.

use crate::{Error, Result};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

pub const MODEL_FILE: &str = "ggml-large-v3-turbo-q5_0.bin";
pub const MODEL_URL: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q5_0.bin";
pub const MODEL_SHA256: &str = "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2";
pub const MODEL_SIZE: u64 = 574_041_195;

/// Longest recording accepted: 16 kHz mono 16-bit WAV, ~10 minutes.
pub const MAX_WAV_BYTES: usize = 20 * 1024 * 1024;

pub fn model_path(voice_dir: &Path) -> PathBuf {
    voice_dir.join(MODEL_FILE)
}

/// The model is ready only once its checksum was verified for this exact file (size + mtime marker).
pub fn model_ready(voice_dir: &Path) -> bool {
    let Ok(m) = std::fs::metadata(model_path(voice_dir)) else { return false };
    m.is_file() && m.len() == MODEL_SIZE && std::fs::read_to_string(marker_path(voice_dir)).is_ok_and(|s| s.trim() == crate::engine::file_stamp(&m).to_string())
}

fn marker_path(voice_dir: &Path) -> PathBuf {
    voice_dir.join(format!("{MODEL_FILE}.verified"))
}

fn sha256_file(p: PathBuf) -> Result<String> {
    let mut h = Sha256::new();
    let mut f = std::fs::File::open(&p)?;
    std::io::copy(&mut f, &mut h)?;
    Ok(format!("{:x}", h.finalize()))
}

fn mark_verified(voice_dir: &Path) -> Result<()> {
    let m = std::fs::metadata(model_path(voice_dir))?;
    crate::store::write_private(&marker_path(voice_dir), crate::engine::file_stamp(&m).to_string().as_bytes())?;
    Ok(())
}

/// Downloads the speech model into `voice_dir`, resuming a partial download. `progress(done, total)`.
pub async fn download_model(client: &reqwest::Client, voice_dir: &Path, progress: impl Fn(u64, u64), cancel: &CancellationToken) -> Result<PathBuf> {
    crate::store::make_private_dir(voice_dir)?;
    let dest = model_path(voice_dir);
    if model_ready(voice_dir) {
        return Ok(dest);
    }
    // A file of the right size that was never verified (or changed since): check it, else fetch again.
    if std::fs::metadata(&dest).is_ok_and(|m| m.len() == MODEL_SIZE) {
        let d = dest.clone();
        let digest = tokio::task::spawn_blocking(move || sha256_file(d)).await.map_err(|e| Error::msg(e.to_string()))??;
        if digest == MODEL_SHA256 {
            mark_verified(voice_dir)?;
            return Ok(dest);
        }
    }
    let _ = std::fs::remove_file(&dest);
    let part = voice_dir.join(format!("{MODEL_FILE}.part"));
    let mut have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    if have > MODEL_SIZE {
        std::fs::remove_file(&part)?;
        have = 0;
    }
    if have < MODEL_SIZE {
        let mut req = client.get(MODEL_URL).timeout(Duration::from_secs(3600));
        if have > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={have}-"));
        }
        let mut resp = tokio::select! {
            r = req.send() => r.map_err(|e| Error::msg(format!("download failed: {e}")))?,
            _ = cancel.cancelled() => return Err(Error::msg("download stopped")),
        };
        let status = resp.status();
        if have > 0 && status != reqwest::StatusCode::PARTIAL_CONTENT {
            // The server ignored the range: start over.
            have = 0;
        }
        if !status.is_success() {
            return Err(Error::msg(format!("download failed: server answered {status}")));
        }
        let mut opts = tokio::fs::OpenOptions::new();
        opts.create(true);
        if have > 0 {
            opts.append(true);
        } else {
            opts.write(true).truncate(true);
        }
        #[cfg(unix)]
        opts.mode(0o600);
        let mut f = opts.open(&part).await?;
        progress(have, MODEL_SIZE);
        loop {
            let chunk = tokio::select! {
                c = resp.chunk() => c.map_err(|e| Error::msg(format!("download interrupted: {e}")))?,
                _ = cancel.cancelled() => { f.flush().await?; return Err(Error::msg("download stopped")); }
            };
            let Some(chunk) = chunk else { break };
            have += chunk.len() as u64;
            if have > MODEL_SIZE {
                drop(f);
                let _ = std::fs::remove_file(&part);
                return Err(Error::msg("the download is larger than expected; discarded"));
            }
            f.write_all(&chunk).await?;
            progress(have, MODEL_SIZE);
        }
        f.flush().await?;
        f.sync_all().await?;
    }
    if have != MODEL_SIZE {
        return Err(Error::msg("the download ended early; try again to resume"));
    }
    let part2 = part.clone();
    let digest = tokio::task::spawn_blocking(move || sha256_file(part2)).await.map_err(|e| Error::msg(e.to_string()))??;
    if digest != MODEL_SHA256 {
        let _ = std::fs::remove_file(&part);
        return Err(Error::msg("the downloaded speech model failed its checksum and was deleted"));
    }
    std::fs::rename(&part, &dest)?;
    mark_verified(voice_dir)?;
    Ok(dest)
}

/// Checks the recording is a small PCM WAV before it is written to disk and handed to whisper.
pub fn check_wav(wav: &[u8]) -> Result<()> {
    if wav.len() < 44 || wav.len() > MAX_WAV_BYTES || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return Err(Error::msg("the recording is not a WAV file of a supported length"));
    }
    Ok(())
}

/// Turns a 16 kHz mono WAV recording into text. `language`: "auto" or a code such as "en", "bn".
pub async fn transcribe(binary: &Path, model: &Path, tmp_dir: &Path, wav: &[u8], language: &str, cancel: &CancellationToken) -> Result<String> {
    check_wav(wav)?;
    if !binary.is_file() {
        return Err(Error::msg("voice input is missing from the app; reinstall BHAI"));
    }
    let lang: String = if language == "auto" || (language.len() <= 3 && language.chars().all(|c| c.is_ascii_lowercase())) && !language.is_empty() {
        language.to_string()
    } else {
        "auto".into()
    };
    crate::store::make_private_dir(tmp_dir)?;
    let file = tmp_dir.join(format!("rec-{}.wav", crate::new_id()));
    crate::store::write_private(&file, wav)?;
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(file.clone());
    let threads = std::thread::available_parallelism().map(|n| n.get().min(8)).unwrap_or(4);
    let mut cmd = tokio::process::Command::new(binary);
    cmd.arg("-m")
        .arg(model)
        .arg("-f")
        .arg(&file)
        .args(["-l", &lang, "-nt", "-np", "-t", &threads.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let child = cmd.spawn().map_err(|e| Error::msg(format!("could not start voice input: {e}")))?;
    let out = tokio::select! {
        o = tokio::time::timeout(Duration::from_secs(180), child.wait_with_output()) => match o {
            Ok(o) => o?,
            Err(_) => return Err(Error::msg("voice input took too long")),
        },
        _ = cancel.cancelled() => return Err(Error::msg("voice input stopped")),
    };
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").chars().take(300).collect::<String>();
        return Err(Error::msg(format!("voice input failed: {last}")));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let joined = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !is_noise(l))
        .collect::<Vec<_>>()
        .join(" ");
    Ok(joined)
}

/// whisper writes these for silence or background sound.
fn is_noise(l: &str) -> bool {
    let t = l.trim_matches(|c: char| c == '[' || c == ']' || c == '(' || c == ')' || c.is_whitespace()).to_ascii_lowercase();
    matches!(t.as_str(), "blank_audio" | "silence" | "music" | "no speech" | "inaudible")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_checks() {
        let mut ok = b"RIFF\0\0\0\0WAVE".to_vec();
        ok.resize(100, 0);
        assert!(check_wav(&ok).is_ok());
        assert!(check_wav(b"hello").is_err());
        let mut big = ok.clone();
        big.resize(MAX_WAV_BYTES + 1, 0);
        assert!(check_wav(&big).is_err());
    }

    #[test]
    fn noise_lines_are_dropped() {
        assert!(is_noise("[BLANK_AUDIO]"));
        assert!(is_noise(" (music) "));
        assert!(!is_noise("hello there"));
    }
}
