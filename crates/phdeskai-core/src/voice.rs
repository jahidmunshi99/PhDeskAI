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
pub async fn download_model(client: &reqwest::Client, voice_dir: &Path, progress: impl Fn(u64, u64) + Sync, cancel: &CancellationToken) -> Result<PathBuf> {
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
    fetch(client, MODEL_URL, &dest, MODEL_SIZE, MODEL_SHA256, &progress, cancel).await?;
    mark_verified(voice_dir)?;
    Ok(dest)
}

/// Downloads `url` to `dest` (resuming `dest.part`), keeping it only if size and SHA-256 match.
async fn fetch(client: &reqwest::Client, url: &str, dest: &Path, size: u64, sha: &str, progress: &(dyn Fn(u64, u64) + Sync), cancel: &CancellationToken) -> Result<()> {
    if std::fs::metadata(dest).is_ok_and(|m| m.len() == size) {
        let d = dest.to_path_buf();
        if tokio::task::spawn_blocking(move || sha256_file(d)).await.map_err(|e| Error::msg(e.to_string()))?? == sha {
            progress(size, size);
            return Ok(());
        }
    }
    let _ = std::fs::remove_file(dest);
    let mut part = dest.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    if std::fs::symlink_metadata(&part).is_ok_and(|m| !m.is_file()) {
        return Err(Error::msg("a download file was replaced by a link; refused"));
    }
    let mut have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    if have > size {
        std::fs::remove_file(&part)?;
        have = 0;
    }
    if have < size {
        let mut req = client.get(url).timeout(Duration::from_secs(4 * 3600));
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
        progress(have, size);
        loop {
            let chunk = tokio::select! {
                c = resp.chunk() => c.map_err(|e| Error::msg(format!("download interrupted: {e}")))?,
                _ = cancel.cancelled() => { f.flush().await?; return Err(Error::msg("download stopped")); }
            };
            let Some(chunk) = chunk else { break };
            have += chunk.len() as u64;
            if have > size {
                drop(f);
                let _ = std::fs::remove_file(&part);
                return Err(Error::msg("the download is larger than expected; discarded"));
            }
            f.write_all(&chunk).await?;
            progress(have, size);
        }
        f.flush().await?;
        f.sync_all().await?;
    }
    if have != size {
        return Err(Error::msg("the download ended early; try again to resume"));
    }
    let part2 = part.clone();
    let digest = tokio::task::spawn_blocking(move || sha256_file(part2)).await.map_err(|e| Error::msg(e.to_string()))??;
    if digest != sha {
        let _ = std::fs::remove_file(&part);
        return Err(Error::msg("a downloaded file failed its checksum and was deleted"));
    }
    std::fs::rename(&part, dest)?;
    Ok(())
}

/// Bangla speech: the Bengali.AI competition winner's Whisper-medium fine-tune (Apache-2.0,
/// huggingface.co/bengaliAI/tugstugi_bengaliai-asr_whisper-medium), fetched from its authors at a pinned
/// revision and converted on this Mac (`voice_convert` + the bundled `whisper-quantize`).
pub const BN_FILE: &str = "ggml-bengaliai-whisper-medium-q5_0.bin";
const BN_REPO: &str = "https://huggingface.co/bengaliAI/tugstugi_bengaliai-asr_whisper-medium/resolve/da605cc1bd2f60a18d8e440e977ddfa921a88e63";
const BN_SOURCES: [(&str, u64, &str); 3] = [
    ("config.json", 1_463, "33374500a2ec68108d4ab6c4f60ade7d95419ee87c7bb7f98287c515815906f2"),
    ("vocab.json", 978_016, "2372434fea54a0a493ea4e83a926161a50cba4538b4d60e32bba68cf773236cc"),
    ("model.safetensors", 3_055_544_304, "2d92fc5c8bc57192733e515d8adb3755de4e860417d28830f12c8ed215cfb416"),
];
/// The converted, shrunk file is the same on every Mac (measured twice): anything else is refused.
pub const BN_SIZE: u64 = 539_257_671;
pub const BN_SHA256: &str = "379fff8b01c900b35500b3fea46f629fd17176771b23cea5380bfcfae844d6f9";
/// Shown before the download: the original files, plus room for the steps in between.
pub const BN_DOWNLOAD: u64 = 3_056_523_783;

pub fn bn_path(voice_dir: &Path) -> PathBuf {
    voice_dir.join(BN_FILE)
}

fn bn_marker(voice_dir: &Path) -> PathBuf {
    voice_dir.join(format!("{BN_FILE}.verified"))
}

pub fn bn_ready(voice_dir: &Path) -> bool {
    let Ok(m) = std::fs::metadata(bn_path(voice_dir)) else { return false };
    m.is_file() && m.len() == BN_SIZE && std::fs::read_to_string(bn_marker(voice_dir)).is_ok_and(|s| s.trim() == crate::engine::file_stamp(&m).to_string())
}

/// Stages of preparing the Bangla model, for the progress line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BnStage {
    Download,
    Convert,
    Shrink,
    Check,
}

/// Downloads the original Bangla model, converts and shrinks it, checks the result and removes the
/// 3 GB original. Resumable: finished downloads are kept until the end. `progress(stage, done, total)`.
pub async fn prepare_bangla(client: &reqwest::Client, voice_dir: &Path, quantize: &Path, progress: impl Fn(BnStage, u64, u64) + Sync, cancel: &CancellationToken) -> Result<PathBuf> {
    crate::store::make_private_dir(voice_dir)?;
    let dest = bn_path(voice_dir);
    if bn_ready(voice_dir) {
        return Ok(dest);
    }
    if !quantize.is_file() {
        return Err(Error::msg("the Bangla model tool is missing from the app; reinstall PhDeskAI"));
    }
    let src = voice_dir.join("bangla-source");
    crate::store::make_private_dir(&src)?;
    let total: u64 = BN_SOURCES.iter().map(|s| s.1).sum();
    let mut before = 0u64;
    for (name, size, sha) in BN_SOURCES {
        let base = before;
        fetch(client, &format!("{BN_REPO}/{name}"), &src.join(name), size, sha, &|d, _| progress(BnStage::Download, base + d, total), cancel).await?;
        before += size;
    }

    progress(BnStage::Convert, 0, 1);
    let f16 = voice_dir.join("bangla-f16.bin");
    let small = voice_dir.join(format!("{BN_FILE}.new"));
    // The big in-between files go on every way out: done, stopped, timed out or failed.
    struct Temp(Vec<PathBuf>);
    impl Drop for Temp {
        fn drop(&mut self) {
            for p in &self.0 {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    let _temp = Temp(vec![f16.clone(), small.clone(), f16.with_extension("part")]);
    for p in [&f16, &small] {
        if std::fs::symlink_metadata(p).is_ok() {
            std::fs::remove_file(p)?;
        }
    }
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watch = {
        let stop = stop.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move {
            cancel.cancelled().await;
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        })
    };
    let (s2, f2, st2) = (src.clone(), f16.clone(), stop.clone());
    let converted = tokio::task::spawn_blocking(move || crate::voice_convert::convert(&s2, &f2, &|| st2.load(std::sync::atomic::Ordering::Relaxed), &mut |_, _| {})).await;
    watch.abort();
    converted.map_err(|e| Error::msg(e.to_string()))??;
    let _ = crate::store::set_private(&f16);

    progress(BnStage::Shrink, 0, 1);
    let mut qc = tokio::process::Command::new(quantize);
    qc.arg(&f16)
        .arg(&small)
        .arg("q5_0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    crate::shell::no_window_tokio(&mut qc);
    let child = qc.spawn().map_err(|e| Error::msg(format!("could not start the Bangla model tool: {e}")))?;
    if let Some(pid) = child.id() {
        crate::shell::adopt(pid);
    }
    let out = tokio::select! {
        o = tokio::time::timeout(Duration::from_secs(1800), child.wait_with_output()) => match o {
            Ok(o) => o?,
            Err(_) => return Err(Error::msg("shrinking the Bangla model took too long")),
        },
        _ = cancel.cancelled() => return Err(Error::msg("stopped")),
    };
    let _ = std::fs::remove_file(&f16);
    if !out.status.success() {
        let _ = std::fs::remove_file(&small);
        let err = String::from_utf8_lossy(&out.stderr);
        let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").chars().take(200).collect::<String>();
        return Err(Error::msg(format!("shrinking the Bangla model failed: {last}")));
    }

    progress(BnStage::Check, 0, 1);
    let s3 = small.clone();
    let digest = tokio::task::spawn_blocking(move || sha256_file(s3)).await.map_err(|e| Error::msg(e.to_string()))??;
    if std::fs::metadata(&small)?.len() != BN_SIZE || digest != BN_SHA256 {
        let _ = std::fs::remove_file(&small);
        return Err(Error::msg("the converted Bangla model is not the expected file; it was deleted"));
    }
    crate::store::set_private(&small)?;
    std::fs::rename(&small, &dest)?;
    let m = std::fs::metadata(&dest)?;
    crate::store::write_private(&bn_marker(voice_dir), crate::engine::file_stamp(&m).to_string().as_bytes())?;
    // The 3 GB original is not needed any more.
    for (name, _, _) in BN_SOURCES {
        let _ = std::fs::remove_file(src.join(name));
    }
    let _ = std::fs::remove_dir(&src);
    Ok(dest)
}

/// Checks the recording is a small PCM WAV before it is written to disk and handed to whisper.
pub fn check_wav(wav: &[u8]) -> Result<()> {
    if wav.len() < 44 || wav.len() > MAX_WAV_BYTES || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return Err(Error::msg("the recording is not a WAV file of a supported length"));
    }
    Ok(())
}

/// Steers Whisper to Bangla script: without it Bangla speech comes out in Hindi letters (measured 2026-12-10).
const BANGLA_PROMPT: &str = "আমি বাংলায় কথা বলছি। এটা বাংলা লেখা।";

/// Languages Whisper's guess lands on for Bangla speech (it guessed Hindi at 53% on a Bangla sentence).
fn sounds_bangla(detected: &str, text: &str) -> bool {
    matches!(detected, "bn" | "hi" | "as" | "or") || text.chars().any(|c| ('\u{0900}'..='\u{09ff}').contains(&c))
}

/// What a recording turned into. `bangla`: Bangla was spoken (or asked for), so the caller can offer the
/// Bangla model when it is not there yet.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Heard {
    pub text: String,
    pub bangla: bool,
}

/// Turns a 16 kHz mono WAV recording into text. `language`: "auto" (English, or Bangla when Whisper hears
/// Bangla or a close neighbour), "en", "bn", or another short code. `model` = the general model (may be absent
/// in "bn"), `bn_model` = the Bangla model when it is ready: Bangla speech goes to it, else to the general
/// model steered with a Bangla prompt.
/// `learned`: the user's corrections, applied to the result; its word list steers the general model.
#[allow(clippy::too_many_arguments)]
pub async fn transcribe(binary: &Path, model: Option<&Path>, bn_model: Option<&Path>, tmp_dir: &Path, wav: &[u8], language: &str, learned: &crate::voice_learn::Learned, cancel: &CancellationToken) -> Result<Heard> {
    check_wav(wav)?;
    if !binary.is_file() {
        return Err(Error::msg("voice input is missing from the app; reinstall PhDeskAI"));
    }
    let any = language == "any";
    let language = if any { "auto_any" } else { language };
    let lang: String = if language == "auto_any" {
        "auto".into()
    } else if language == "auto" || (language.len() <= 3 && language.chars().all(|c| c.is_ascii_lowercase())) && !language.is_empty() {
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
    let bangla = |m: Option<&Path>| -> Result<(PathBuf, Option<&'static str>)> {
        match (bn_model, m) {
            // The Bangla-trained model reads Bangla best on its own (a prompt made it skip a sentence).
            (Some(b), _) => Ok((b.to_path_buf(), None)),
            (None, Some(g)) => Ok((g.to_path_buf(), Some(BANGLA_PROMPT))),
            (None, None) => Err(Error::msg("download a speech model first")),
        }
    };
    if lang == "bn" {
        let (m, prompt) = bangla(model)?;
        let text = run_whisper(binary, &m, &file, "bn", prompt, cancel).await?.0;
        return Ok(Heard { text: learned.apply(&to_bangla_script(&text)), bangla: true });
    }
    let general = model.ok_or_else(|| Error::msg("download the speech model first"))?;
    // Language detection looks at the sound only, so the word list does not tip it towards English.
    let hint = learned.prompt();
    let (text, detected) = run_whisper(binary, general, &file, &lang, hint.as_deref(), cancel).await?;
    if lang == "auto" && !any && sounds_bangla(&detected, &text) {
        // "auto" is the English / Bangla mode: Whisper's "Hindi" guess there is Bangla (measured). Someone who
        // speaks Hindi or another language picks "any", where Whisper's own guess stands.
        let (m, prompt) = bangla(Some(general))?;
        let text = run_whisper(binary, &m, &file, "bn", prompt, cancel).await?.0;
        return Ok(Heard { text: learned.apply(&to_bangla_script(&text)), bangla: true });
    }
    Ok(Heard { text: learned.apply(&text), bangla: false })
}

/// Whisper sometimes slips into Hindi letters halfway through Bangla speech (seen on a real 36 s recording, even
/// with the Bangla prompt kept). The two scripts sit 0x80 apart in Unicode, letter for letter; the few Hindi
/// letters without a twin at that spot get their nearest Bangla letter.
pub fn to_bangla_script(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let u = c as u32;
        if !(0x0900..=0x097F).contains(&u) {
            out.push(c);
            continue;
        }
        let near = match u {
            0x0904 => "অ",
            0x090D | 0x090E => "এ",
            0x0911 | 0x0912 => "ও",
            0x0929 => "ন",
            0x0931 => "র",
            0x0933 | 0x0934 => "ল",
            0x0935 | 0x097F => "ব",
            0x0945 | 0x0946 | 0x0955 => "ে",
            0x0949 | 0x094A => "ো",
            0x0950 => "ওঁ",
            0x0958 => "ক",
            0x0959 => "খ",
            0x095A => "গ",
            0x095B => "জ",
            0x095E => "ফ",
            0x0964 | 0x0965 => {
                out.push(c); // the danda is shared by both scripts
                continue;
            }
            0x093A | 0x093B | 0x094F | 0x0951..=0x0954 | 0x0956 | 0x0957 => "",
            _ => match char::from_u32(u + 0x80) {
                Some(b) => {
                    out.push(b);
                    continue;
                }
                None => "",
            },
        };
        out.push_str(near);
    }
    out
}

/// One whisper-cli run: the text, and the language it detected (when asked to detect).
async fn run_whisper(binary: &Path, model: &Path, file: &Path, lang: &str, prompt: Option<&str>, cancel: &CancellationToken) -> Result<(String, String)> {
    let threads = std::thread::available_parallelism().map(|n| n.get().min(8)).unwrap_or(4);
    let mut cmd = tokio::process::Command::new(binary);
    cmd.arg("-m")
        .arg(model)
        .arg("-f")
        .arg(file)
        .args(["-l", lang, "-nt", "-np", "-t", &threads.to_string()]);
    if let Some(p) = prompt {
        cmd.arg("--prompt").arg(p).arg("--carry-initial-prompt");
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    crate::shell::no_window_tokio(&mut cmd);
    let child = cmd.spawn().map_err(|e| Error::msg(format!("could not start voice input: {e}")))?;
    if let Some(pid) = child.id() {
        crate::shell::adopt(pid);
    }
    let out = tokio::select! {
        o = tokio::time::timeout(Duration::from_secs(180), child.wait_with_output()) => match o {
            Ok(o) => o?,
            Err(_) => return Err(Error::msg("voice input took too long")),
        },
        _ = cancel.cancelled() => return Err(Error::msg("voice input stopped")),
    };
    let err = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").chars().take(300).collect::<String>();
        return Err(Error::msg(format!("voice input failed: {last}")));
    }
    // "whisper_full_with_state: auto-detected language: hi (p = 0.529974)"
    let detected = err
        .lines()
        .find_map(|l| l.split_once("auto-detected language: ").map(|(_, r)| r.split_whitespace().next().unwrap_or("").to_string()))
        .unwrap_or_default();
    let text = String::from_utf8_lossy(&out.stdout);
    let joined = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !is_noise(l))
        .collect::<Vec<_>>()
        .join(" ");
    Ok((joined, detected))
}

/// whisper writes these for silence or background sound.
fn is_noise(l: &str) -> bool {
    let t = l.trim_matches(|c: char| c == '[' || c == ']' || c == '(' || c == ')' || c.is_whitespace()).to_ascii_lowercase();
    matches!(t.as_str(), "blank_audio" | "silence" | "music" | "no speech" | "inaudible")
}

#[cfg(test)]
mod tests {
    #[test]
    fn bangla_is_recognised_from_whispers_guess() {
        assert!(super::sounds_bangla("hi", "अमार नाम"));
        assert!(super::sounds_bangla("en", "আমার নাম")); // Bangla letters
        assert!(super::sounds_bangla("bn", ""));
        assert!(!super::sounds_bangla("en", "my name is"));
    }

    #[test]
    fn hindi_letters_become_bangla() {
        assert_eq!(super::to_bangla_script("धन्न बाक्त।"), "ধন্ন বাক্ত।");
        assert_eq!(super::to_bangla_script("स्वाम्पॉर्ण"), "স্বাম্পোর্ণ");
        assert_eq!(super::to_bangla_script("ok आমি 42"), "ok আমি 42");
    }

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
