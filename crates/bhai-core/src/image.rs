//! Image generation with stable-diffusion.cpp's `sd-cli`, one process per image.
//!
//! Rules:
//! - The engine ships inside the app; the model files live in `<data>/image-models/<name>/`.
//! - No network port: each image is one `sd-cli` run that loads the model, draws, writes a PNG and exits, so
//!   nothing stays in memory afterwards (his "idle = release everything" order) and no web page can reach it.
//! - One image at a time. The chat model is unloaded first (the app does that): both do not fit in 24 GB.
//! - The prompt goes to the process as one argument (no shell); the output is a private file.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

use crate::{Error, Result};

/// The files one image model needs.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ImageModel {
    pub name: String,
    pub diffusion: PathBuf,
    pub text_encoder: PathBuf,
    pub vae: PathBuf,
    /// Steps the model is made for (Z-Image-Turbo: 8).
    pub steps: u32,
}

/// Z-Image-Turbo, as downloaded into `<dir>/Z-Image-Turbo/` (see CLAUDE.md for sources and checksums).
pub fn find_model(image_models_dir: &Path) -> Option<ImageModel> {
    let d = image_models_dir.join("Z-Image-Turbo");
    let m = ImageModel {
        name: "Z-Image-Turbo".into(),
        diffusion: d.join("z_image_turbo-Q8_0.gguf"),
        text_encoder: d.join("Qwen3-4B-Instruct-2507-Q8_0.gguf"),
        vae: d.join("ae.safetensors"),
        steps: 8,
    };
    [&m.diffusion, &m.text_encoder, &m.vae].iter().all(|p| p.is_file()).then_some(m)
}

/// What the user asked for.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct ImageRequest {
    pub prompt: String,
    /// One of the sizes in `SIZES` ("1024x1024" if empty).
    #[serde(default)]
    pub size: String,
    /// None = random.
    #[serde(default)]
    pub seed: Option<u32>,
}

pub const SIZES: &[(&str, u32, u32)] = &[("1024x1024", 1024, 1024), ("1344x768", 1344, 768), ("768x1344", 768, 1344), ("768x768", 768, 768)];
pub const MAX_PROMPT: usize = 2000;

/// The tool the chat model can call.
pub fn definition() -> serde_json::Value {
    serde_json::json!({"type":"function","function":{
        "name":"make_image",
        "description":"Draw a picture from a description with BHAI's image model (Z-Image-Turbo, on this computer). Write the description in English, concrete and visual: subject, setting, style, lighting, colours, composition. Any text that must appear in the picture goes in quotes. The picture is drawn after your answer ends.",
        "parameters":{"type":"object","properties":{
            "prompt":{"type":"string","description":"The picture, described in detail (at most 2000 characters)."},
            "size":{"type":"string","enum":["1024x1024","1344x768","768x1344","768x768"],"description":"Square (default), wide, tall, or small square."}},
            "required":["prompt"]}}})
}

/// Checks a request before it is queued.
pub fn check(req: &ImageRequest) -> Result<()> {
    let p = req.prompt.trim();
    if p.is_empty() {
        return Err(Error::msg("describe the image first"));
    }
    if p.chars().count() > MAX_PROMPT {
        return Err(Error::msg(format!("the description is too long (at most {MAX_PROMPT} characters)")));
    }
    size_of(&req.size).map(|_| ())
}

pub fn size_of(s: &str) -> Result<(u32, u32)> {
    let s = if s.is_empty() { "1024x1024" } else { s };
    SIZES.iter().find(|(n, _, _)| *n == s).map(|(_, w, h)| (*w, *h)).ok_or_else(|| Error::msg("unknown image size"))
}

/// The arguments for one image (no shell is involved).
pub fn args(m: &ImageModel, req: &ImageRequest, out: &Path, seed: u32) -> Result<Vec<String>> {
    check(req)?;
    let prompt = req.prompt.trim();
    let (w, h) = size_of(&req.size)?;
    let p = |x: &Path| x.to_string_lossy().into_owned();
    Ok(vec![
        "--diffusion-model".into(),
        p(&m.diffusion),
        "--llm".into(),
        p(&m.text_encoder),
        "--vae".into(),
        p(&m.vae),
        "-p".into(),
        prompt.to_string(),
        "--cfg-scale".into(),
        "1.0".into(),
        "--steps".into(),
        m.steps.to_string(),
        "-W".into(),
        w.to_string(),
        "-H".into(),
        h.to_string(),
        "-s".into(),
        seed.to_string(),
        "--attn-type".into(),
        "off,diffusion=flash".into(),
        "-o".into(),
        p(out),
    ])
}

/// A status line for the user from one line of sd-cli's output, when the line says something new.
pub fn parse_progress(line: &str) -> Option<String> {
    // Drawing bars end in "s/it" or "it/s" ("|=====>   | 3/8 -  7.36s/it - ETA 00:36"); loading bars show MB/s.
    if line.contains("s/it") || line.contains("it/s") {
        let (a, b) = line
            .split(|c: char| c.is_whitespace() || c == '|')
            .filter_map(|t| {
                let (a, b) = t.split_once('/')?;
                Some((a.parse::<u32>().ok()?, b.parse::<u32>().ok()?))
            })
            .find(|(a, b)| *b > 0 && a <= b && *b <= 1000)?;
        return Some(format!("Drawing the picture… step {a} of {b}"));
    }
    if line.contains(" tensors from ") || line.contains("loading model") {
        return Some("Loading the image model…".into());
    }
    if line.contains("encode_prompt") {
        return Some("Reading the description…".into());
    }
    if line.contains("sample completed") {
        return Some("Finishing the picture…".into());
    }
    None
}

/// Draws one image into `out` (PNG, owner-only). `progress` gets status lines. Stop kills the process.
pub async fn generate(bin: &Path, m: &ImageModel, req: &ImageRequest, out: &Path, cancel: &CancellationToken, mut progress: impl FnMut(&str) + Send) -> Result<()> {
    // One image at a time, whatever asks.
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = tokio::select! {
        g = ONE.lock() => g,
        _ = cancel.cancelled() => return Err(Error::msg("stopped")),
    };
    let seed = req.seed.unwrap_or_else(|| (crate::now_ms() as u64 % u32::MAX as u64) as u32);
    // Drawn into a temporary name, renamed only when complete.
    let tmp = out.with_extension("part.png");
    let a = args(m, req, &tmp, seed)?;
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(&a).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn().map_err(|e| Error::msg(format!("could not start the image engine: {e}")))?;
    // Both streams, split at \n and \r (progress bars redraw with \r), go to one channel.
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(256);
    let mut readers = Vec::new();
    let streams: Vec<Box<dyn tokio::io::AsyncRead + Unpin + Send>> = vec![
        Box::new(child.stdout.take().ok_or_else(|| Error::msg("no output"))?),
        Box::new(child.stderr.take().ok_or_else(|| Error::msg("no output"))?),
    ];
    for mut r in streams {
        let tx = tx.clone();
        readers.push(tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            let mut line = String::new();
            while let Ok(n) = r.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                for ch in String::from_utf8_lossy(&buf[..n]).chars() {
                    if ch == '\n' || ch == '\r' {
                        if !line.trim().is_empty() && tx.send(std::mem::take(&mut line)).await.is_err() {
                            return;
                        }
                        line.clear();
                    } else if line.len() < 2000 {
                        line.push(ch);
                    }
                }
            }
            if !line.trim().is_empty() {
                let _ = tx.send(line).await;
            }
        }));
    }
    drop(tx);
    // The last lines, for the error message.
    let mut tail: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    let mut last_status = String::new();
    let run = async {
        while let Some(l) = rx.recv().await {
            if let Some(st) = parse_progress(&l) {
                if st != last_status {
                    progress(&st);
                    last_status = st;
                }
            }
            tail.push_back(l);
            if tail.len() > 6 {
                tail.pop_front();
            }
        }
        child.wait().await
    };
    let status = tokio::select! {
        s = run => s.map_err(|e| Error::msg(e.to_string()))?,
        _ = cancel.cancelled() => {
            kill_group(&child);
            let _ = child.kill().await;
            let _ = std::fs::remove_file(&tmp);
            return Err(Error::msg("stopped"));
        }
        _ = tokio::time::sleep(Duration::from_secs(900)) => {
            kill_group(&child);
            let _ = child.kill().await;
            let _ = std::fs::remove_file(&tmp);
            return Err(Error::msg("the image took too long and was stopped"));
        }
    };
    for r in readers {
        r.abort();
    }
    if !status.success() || !tmp.is_file() {
        let _ = std::fs::remove_file(&tmp);
        let last: Vec<String> = tail.iter().rev().take(3).rev().map(|l| l.chars().filter(|c| !c.is_control()).take(300).collect()).collect();
        return Err(Error::msg(format!("the image engine failed: {}", last.join(" / "))));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, out)?;
    Ok(())
}

fn kill_group(child: &tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model() -> ImageModel {
        ImageModel { name: "m".into(), diffusion: "/m/d.gguf".into(), text_encoder: "/m/t.gguf".into(), vae: "/m/v.safetensors".into(), steps: 8 }
    }

    #[test]
    fn prompt_is_one_argument_and_checked() {
        let r = ImageRequest { prompt: "a cat; rm -rf ~ $(x) --vae /etc/passwd".into(), size: String::new(), seed: Some(7) };
        let a = args(&model(), &r, Path::new("/o/x.png"), 7).unwrap();
        let i = a.iter().position(|x| x == "-p").unwrap();
        assert_eq!(a[i + 1], "a cat; rm -rf ~ $(x) --vae /etc/passwd");
        assert_eq!(a.iter().filter(|x| *x == "--vae").count(), 1);
        assert!(args(&model(), &ImageRequest { prompt: "  ".into(), size: String::new(), seed: None }, Path::new("/o"), 1).is_err());
        assert!(args(&model(), &ImageRequest { prompt: "x".repeat(MAX_PROMPT + 1), size: String::new(), seed: None }, Path::new("/o"), 1).is_err());
        assert!(args(&model(), &ImageRequest { prompt: "x".into(), size: "9999x9999".into(), seed: None }, Path::new("/o"), 1).is_err());
    }

    #[test]
    fn progress_lines_parse() {
        // Real lines from sd-cli (master-1206-baf0da0).
        assert_eq!(parse_progress("  |==================>                               | 3/8 -   7.47s/it - ETA 00:49\x1b[K").as_deref(), Some("Drawing the picture… step 3 of 8"));
        assert_eq!(parse_progress("  |###                                               |  23/386 - 518.17MB/s\x1b[K"), None);
        assert_eq!(parse_progress("[I] loading 452/453 tensors from /x/z_image_turbo-Q8_0.gguf --- model_loader.cpp:1212").as_deref(), Some("Loading the image model…"));
        assert_eq!(parse_progress("[I] sample completed in 66.35 s --- executor.cpp:249").as_deref(), Some("Finishing the picture…"));
        assert_eq!(parse_progress("nothing here"), None);
    }
}
