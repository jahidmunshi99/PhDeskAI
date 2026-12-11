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
    /// Words to put on the picture. The image model draws none (it can't spell, least of all Bangla):
    /// BHAI writes them over the finished picture with a real font.
    #[serde(default)]
    pub text: String,
}

pub const SIZES: &[(&str, u32, u32)] = &[("1024x1024", 1024, 1024), ("1344x768", 1344, 768), ("768x1344", 768, 1344), ("768x768", 768, 768)];
pub const MAX_PROMPT: usize = 2000;
pub const MAX_TEXT: usize = 300;

/// A picture asked for directly (`/image …` or a picture chat): words in quotes become the text BHAI writes on it,
/// and leave the description. "a sunset poster with “শুভ সকাল”" → prompt "a sunset poster", text "শুভ সকাল".
pub fn from_user(input: &str, size: &str) -> ImageRequest {
    let mut texts: Vec<String> = Vec::new();
    let mut p = input.trim().to_string();
    // Every quoted span, in order: the earliest opening quote of any kind each time.
    loop {
        let next = [('“', '”'), ('"', '"'), ('«', '»'), ('「', '」'), ('‘', '’')]
            .iter()
            .filter_map(|&(open, close)| {
                let a = p.find(open)?;
                let from = a + open.len_utf8();
                let b = p[from..].find(close)? + from;
                Some((a, from, b, b + close.len_utf8()))
            })
            .min_by_key(|t| t.0);
        let Some((a, from, b, end)) = next else { break };
        let inner = p[from..b].trim();
        if !inner.is_empty() {
            texts.push(inner.to_string());
        }
        let (before, after) = (p[..a].trim_end().to_string(), p[end..].trim_start().to_string());
        p = if after.is_empty() { before } else if before.is_empty() { after } else { format!("{before} {after}") };
    }
    let text = texts.join("\n");
    // "… with the words" / "… saying … and" left dangling at the end reads as a request for text: drop it.
    if !text.is_empty() {
        loop {
            let t = p.trim_end_matches([',', ':', ';', '-', ' ']).to_string();
            let cut = [" with the text", " with the words", " with text", " that says", " saying", " with", " and", " লেখা", " লিখে"].iter().find_map(|tail| t.strip_suffix(tail).map(str::to_string));
            match cut {
                Some(c) => p = c,
                None => {
                    p = t;
                    break;
                }
            }
        }
    }
    let mut prompt = p;
    if prompt.trim().is_empty() {
        prompt = "a clean, simple background with space for a title".into();
    }
    ImageRequest { prompt, size: size.to_string(), seed: None, text }
}

/// In a picture chat, a message that asks something ("but why is it not Bengali?", "কেন এটা বাংলা না?") goes to
/// the chat model instead of becoming a new picture. `/image …` always draws.
pub fn is_question(message: &str) -> bool {
    let t = message.trim();
    if t.starts_with("/image") {
        return false;
    }
    if t.ends_with(['?', '？']) {
        return true;
    }
    let lower = t.to_lowercase();
    let first = lower.split(|c: char| c.is_whitespace() || c == ',').find(|w| !w.is_empty()).unwrap_or("");
    // Words that open a question and practically never open a picture description.
    const ASK: &[&str] = &["why", "how", "explain", "কেন", "কিভাবে", "কীভাবে", "কেমন", "বুঝিয়ে", "ব্যাখ্যা"];
    if ASK.contains(&first) {
        return true;
    }
    // About the picture already drawn: "is it …", "can you …", "what is in it".
    ["what is", "what's", "is it", "is this", "can you", "could you", "does it", "did you", "এটা কি", "এটা কী", "এখানে কি", "তুমি কি"].iter().any(|p| lower.starts_with(p))
}

/// What the image model is told: the description, and when BHAI writes words on top, that it must draw none.
pub fn drawn_prompt(req: &ImageRequest) -> String {
    let mut p = req.prompt.trim().to_string();
    if req.text.trim().is_empty() {
        p
    } else {
        // The words never reach the image model, even when the description repeats them ("a sign reading OPEN").
        for line in req.text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            // Whole words only ("Hi" must not cut "chips"); ASCII case folding keeps byte offsets the same.
            let needle = line.to_ascii_lowercase();
            let mut from = 0;
            while let Some(i) = p.to_ascii_lowercase()[from..].find(&needle).map(|i| i + from) {
                let end = i + needle.len();
                let edge = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
                if edge(p[..i].chars().next_back()) && edge(p[end..].chars().next()) {
                    p.replace_range(i..end, "");
                    from = i;
                } else {
                    from = end;
                }
            }
        }
        let p = p.split_whitespace().collect::<Vec<_>>().join(" ");
        format!("{p}. No text, no letters, no words, no writing, no signs with writing, no watermark anywhere; leave a calm, uncluttered area for a title.")
    }
}

/// The tool the chat model can call.
pub fn definition() -> serde_json::Value {
    serde_json::json!({"type":"function","function":{
        "name":"make_image",
        "description":"Draw a picture from a description with BHAI's image model (Z-Image-Turbo, on this computer). Write the description in English, concrete and visual: subject, setting, style, lighting, colours, composition. The image model cannot write letters: never put words to show in `prompt`; put them in `text` instead, exactly as the user wants them (any language, e.g. Bangla), and BHAI writes them on the picture with a real font. The picture is drawn after your answer ends.",
        "parameters":{"type":"object","properties":{
            "prompt":{"type":"string","description":"The picture, described in detail, with no words or letters in it (at most 2000 characters)."},
            "text":{"type":"string","description":"Optional: the exact words to write on the picture (a title, a greeting, a name). Leave out when the picture needs no words."},
            "size":{"type":"string","enum":["1024x1024","1344x768","768x1344","768x768"],"description":"Square (default), wide, tall, or small square."}},
            "required":["prompt"]}}})
}

/// Checks a request before it is queued.
pub fn check(req: &ImageRequest) -> Result<()> {
    if req.text.chars().count() > MAX_TEXT {
        return Err(Error::msg(format!("the text for the picture is too long (at most {MAX_TEXT} characters)")));
    }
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
    let prompt = drawn_prompt(req);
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
        prompt,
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
    crate::shell::no_window_tokio(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| Error::msg(format!("could not start the image engine: {e}")))?;
    if let Some(pid) = child.id() {
        crate::shell::adopt(pid);
    }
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
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        crate::engine::win::terminate(pid);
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
        let r = ImageRequest { prompt: "a cat; rm -rf ~ $(x) --vae /etc/passwd".into(), size: String::new(), seed: Some(7), text: String::new() };
        let a = args(&model(), &r, Path::new("/o/x.png"), 7).unwrap();
        let i = a.iter().position(|x| x == "-p").unwrap();
        assert_eq!(a[i + 1], "a cat; rm -rf ~ $(x) --vae /etc/passwd");
        assert_eq!(a.iter().filter(|x| *x == "--vae").count(), 1);
        assert!(args(&model(), &ImageRequest { prompt: "  ".into(), size: String::new(), seed: None, text: String::new() }, Path::new("/o"), 1).is_err());
        assert!(args(&model(), &ImageRequest { prompt: "x".repeat(MAX_PROMPT + 1), size: String::new(), seed: None, text: String::new() }, Path::new("/o"), 1).is_err());
        assert!(args(&model(), &ImageRequest { prompt: "x".into(), size: "9999x9999".into(), seed: None, text: String::new() }, Path::new("/o"), 1).is_err());
    }

    #[test]
    fn quoted_words_go_on_top_not_into_the_drawing() {
        let r = from_user("a sunset poster with “শুভ সকাল” in the middle", "");
        assert_eq!(r.text, "শুভ সকাল");
        assert_eq!(r.prompt, "a sunset poster with in the middle");
        let r = from_user("birthday card, pastel colours, with the text \"Happy Birthday Mou\"", "768x768");
        assert_eq!((r.text.as_str(), r.prompt.as_str(), r.size.as_str()), ("Happy Birthday Mou", "birthday card, pastel colours", "768x768"));
        let r = from_user("a red fox in snow", "");
        assert!(r.text.is_empty());
        assert_eq!(drawn_prompt(&r), "a red fox in snow");
        let r = from_user("“কাস্টম এ্যাপস”", "");
        assert_eq!(r.text, "কাস্টম এ্যাপস");
        assert!(drawn_prompt(&r).contains("No text"));
        let a = args(&model(), &r, Path::new("/o/x.png"), 1).unwrap();
        assert!(!a.iter().any(|x| x.contains("কাস্টম")), "the words never reach the image model");
        let two = from_user("two shop signs saying “OPEN” and \"Closed\"", "");
        assert_eq!((two.text.as_str(), two.prompt.as_str()), ("OPEN\nClosed", "two shop signs"));
        let echo = ImageRequest { prompt: "a neon sign reading Open, at night".into(), size: String::new(), seed: None, text: "OPEN".into() };
        assert!(!drawn_prompt(&echo).to_lowercase().contains("open"));
        let hi = ImageRequest { prompt: "a bowl of chips".into(), size: String::new(), seed: None, text: "Hi".into() };
        assert!(drawn_prompt(&hi).starts_with("a bowl of chips."));
        assert!(check(&ImageRequest { text: "x".repeat(MAX_TEXT + 1), ..r }).is_err());
    }

    #[test]
    fn picture_chat_questions_go_to_the_chat_model() {
        for q in ["but why its not Bengali?", "কেন এটা বাংলা না", "why is the sky green", "Is it 1024 wide", "এটা কি AI দিয়ে বানানো", "can you make the text bigger", "what is in the corner"] {
            assert!(is_question(q), "{q}");
        }
        for p in ["a red fox in snow", "sunset over Dhaka, “শুভ সকাল”", "/image why not a cat?", "what a lovely garden, watercolour", "সুন্দর একটা গ্রামের ছবি"] {
            assert!(!is_question(p), "{p}");
        }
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
