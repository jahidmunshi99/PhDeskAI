//! "Take a screenshot" in the composer, the parts that differ per system and need no window handling
//! (lib.rs `capture_screenshot` hides/shows PhDeskAI's window around these).
//!
//! - macOS: `/usr/sbin/screencapture -i` (lib.rs; the system's own region picker).
//! - Windows: no system region picker can be driven from an app without the Snipping Tool's clipboard
//!   hand-off, so PhDeskAI takes the picture of the whole screen its window is on (`screen_png`, xcap/GDI) and the
//!   user drags the region in PhDeskAI's own full-screen overlay (React `ScreenPick`), which crops it.
//! - Linux: the desktop's Screenshot portal with `interactive` (GNOME, KDE and others show their own region
//!   picker; works on Wayland, where an app may not read the screen itself, and on X11). When there is no
//!   portal, a region tool that is installed (gnome-screenshot, spectacle, xfce4-screenshooter, maim, scrot,
//!   slurp + grim) is started from a fixed system folder with fixed arguments: never a shell, never PATH.

#[cfg(windows)]
/// A PNG of the whole screen that contains the point (x, y) (physical pixels, virtual-desktop coordinates),
/// else of the main screen.
pub fn screen_png(x: i32, y: i32) -> Result<Vec<u8>, String> {
    use xcap::image::{DynamicImage, ImageFormat};
    let monitor = match xcap::Monitor::from_point(x, y) {
        Ok(m) => m,
        Err(_) => {
            let all = xcap::Monitor::all().map_err(|e| format!("could not list the screens: {e}"))?;
            let primary = all.iter().position(|m| m.is_primary().unwrap_or(false)).unwrap_or(0);
            all.into_iter().nth(primary).ok_or("no screen found")?
        }
    };
    let img = monitor.capture_image().map_err(|e| format!("could not take the picture of the screen: {e}"))?;
    let mut out = std::io::Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(img).write_to(&mut out, ImageFormat::Png).map_err(|e| format!("could not save the picture: {e}"))?;
    Ok(out.into_inner())
}

/// The region tools PhDeskAI knows, with the arguments that make each one ask for a region and write `out`.
/// `None` = slurp + grim (two programs).
#[cfg(any(target_os = "linux", test))]
fn region_tools(out: &str) -> Vec<(&'static str, Option<Vec<String>>)> {
    let o = out.to_string();
    vec![
        ("gnome-screenshot", Some(vec!["-a".into(), "-f".into(), o.clone()])),
        ("spectacle", Some(vec!["-b".into(), "-n".into(), "-r".into(), "-o".into(), o.clone()])),
        ("xfce4-screenshooter", Some(vec!["-r".into(), "-s".into(), o.clone()])),
        ("maim", Some(vec!["-s".into(), o.clone()])),
        ("scrot", Some(vec!["-s".into(), o])),
        ("grim", None),
    ]
}

/// A program in a fixed system folder (never PATH, never the user's own folders).
#[cfg(any(target_os = "linux", test))]
fn system_program(name: &str) -> Option<std::path::PathBuf> {
    ["/usr/bin", "/bin", "/usr/local/bin"].iter().map(|d| std::path::Path::new(d).join(name)).find(|p| p.is_file())
}

/// slurp's answer is "X,Y WxH"; anything else is not handed on to grim.
#[cfg(any(target_os = "linux", test))]
fn slurp_geometry(s: &str) -> Option<String> {
    let s = s.trim();
    let (xy, wh) = s.split_once(' ')?;
    let (x, y) = xy.split_once(',')?;
    let (w, h) = wh.split_once('x')?;
    let num = |v: &str| !v.is_empty() && v.len() <= 6 && v.chars().all(|c| c.is_ascii_digit() || c == '-');
    (num(x) && num(y) && num(w) && num(h)).then(|| s.to_string())
}

/// Linux: a region the user picks. `Ok(None)` = cancelled. `tmp` is PhDeskAI's private temp folder.
#[cfg(target_os = "linux")]
pub async fn linux_region(tmp: &std::path::Path) -> Result<Option<Vec<u8>>, String> {
    use ashpd::desktop::screenshot::Screenshot;
    use ashpd::desktop::ResponseError;
    // 1. The desktop's portal (its own picker; the file it saves is the user's, in their Pictures folder).
    let portal = async {
        let req = Screenshot::request().interactive(true).modal(true).send().await?;
        req.response()
    };
    match tokio::time::timeout(std::time::Duration::from_secs(600), portal).await {
        Ok(Ok(shot)) => {
            let url = url_file(shot.uri().as_str()).ok_or("the screenshot was not saved as a local file")?;
            let bytes = tokio::fs::read(&url).await.map_err(|e| format!("could not read the screenshot: {e}"))?;
            return Ok(Some(bytes));
        }
        Ok(Err(ashpd::Error::Response(ResponseError::Cancelled))) => return Ok(None),
        Ok(Err(e)) => eprintln!("PhDeskAI: screenshot portal not usable ({e}); trying a screenshot tool"),
        Err(_) => return Err("the screenshot was not taken in time".into()),
    }
    // 2. An installed region tool.
    let file = tmp.join(format!("shot-{}.png", phdeskai_core::new_id()));
    let out = file.to_string_lossy().into_owned();
    for (name, args) in region_tools(&out) {
        let Some(prog) = system_program(name) else { continue };
        let ok = match args {
            Some(args) => tokio::process::Command::new(&prog).args(&args).stdin(std::process::Stdio::null()).status().await.map(|s| s.success()).unwrap_or(false),
            None => {
                let Some(slurp) = system_program("slurp") else { continue };
                let geo = tokio::process::Command::new(&slurp).stdin(std::process::Stdio::null()).output().await.ok().filter(|o| o.status.success()).and_then(|o| slurp_geometry(&String::from_utf8_lossy(&o.stdout)));
                match geo {
                    Some(g) => tokio::process::Command::new(&prog).arg("-g").arg(g).arg(&file).stdin(std::process::Stdio::null()).status().await.map(|s| s.success()).unwrap_or(false),
                    None => false, // cancelled in slurp
                }
            }
        };
        // The first tool that is installed decides: a failure there is the user's cancel, not a reason to
        // open a second picker.
        let bytes = if ok { std::fs::read(&file).ok() } else { None };
        let _ = std::fs::remove_file(&file);
        return Ok(bytes.filter(|b| !b.is_empty()));
    }
    Err("No screenshot tool was found. Install your desktop's screenshot portal (xdg-desktop-portal) or gnome-screenshot, or take a screenshot and paste it (Ctrl+V).".into())
}

/// `file:///a/b%20c.png` → `/a/b c.png`; any other kind of address → None.
#[cfg(any(target_os = "linux", test))]
fn url_file(uri: &str) -> Option<std::path::PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // Only local files ("file:///…" or "file://localhost/…").
    let path = rest.strip_prefix("localhost").unwrap_or(rest);
    if !path.starts_with('/') {
        return None;
    }
    let b = path.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok());
            if let Some(v) = hex {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(std::path::PathBuf::from(std::ffi::OsString::from_vec(out)))
    }
    #[cfg(not(unix))]
    {
        Some(std::path::PathBuf::from(String::from_utf8_lossy(&out).into_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_addresses_become_local_paths() {
        assert_eq!(url_file("file:///home/a/Pictures/Screenshot%20from%202026.png").unwrap(), std::path::PathBuf::from("/home/a/Pictures/Screenshot from 2026.png"));
        assert_eq!(url_file("file://localhost/tmp/x.png").unwrap(), std::path::PathBuf::from("/tmp/x.png"));
        assert!(url_file("https://example.com/x.png").is_none());
        assert!(url_file("file://otherhost/x.png").is_none());
        assert_eq!(url_file("file:///a%2").unwrap(), std::path::PathBuf::from("/a%2"));
    }

    #[test]
    fn only_plain_slurp_geometry_goes_to_grim() {
        assert_eq!(slurp_geometry("10,20 300x200\n").as_deref(), Some("10,20 300x200"));
        assert!(slurp_geometry("10,20 300x200; rm -rf /").is_none());
        assert!(slurp_geometry("").is_none());
        assert!(slurp_geometry("-o out.png").is_none());
    }

    #[test]
    fn every_tool_writes_the_given_file() {
        for (name, args) in region_tools("/tmp/x.png") {
            if let Some(a) = args {
                assert_eq!(a.last().map(String::as_str), Some("/tmp/x.png"), "{name}");
            }
        }
        assert!(system_program("definitely-not-a-program-phdeskai").is_none());
    }
}
