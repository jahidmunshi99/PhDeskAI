//! Chrome starts this program when the BHAI extension connects (native messaging; Chrome lets only the
//! extension named in the host manifest start it). It connects to the running BHAI app over a Unix socket in
//! BHAI's private data folder and passes messages both ways:
//!   Chrome → here: 4-byte length (native order) + JSON  →  one JSON line to BHAI
//!   BHAI → here: one JSON line  →  4-byte length + JSON to Chrome
//! It reads and sends nothing else, and ends as soon as either side closes.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;

/// Chrome refuses messages over 1 MB from a host.
const TO_CHROME_MAX: usize = 1024 * 1024;
/// What we accept from the extension (page text, screenshots).
const FROM_CHROME_MAX: usize = 64 * 1024 * 1024;

fn socket_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Application Support/BHAI/chrome.sock"))
}

fn send_frame(out: &mut impl Write, json: &[u8]) -> std::io::Result<()> {
    out.write_all(&(json.len() as u32).to_ne_bytes())?;
    out.write_all(json)?;
    out.flush()
}

fn main() {
    let mut stdout = std::io::stdout().lock();
    #[cfg(unix)]
    {
        use std::os::unix::net::UnixStream;
        let sock = match socket_path().map(UnixStream::connect) {
            Some(Ok(s)) => s,
            _ => {
                // BHAI is not running: tell the extension, which tries again later.
                let _ = send_frame(&mut stdout, br#"{"ev":"offline"}"#);
                return;
            }
        };
        let mut to_app = match sock.try_clone() {
            Ok(s) => s,
            Err(_) => return,
        };
        // Chrome → BHAI.
        let up = std::thread::spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut len = [0u8; 4];
            while stdin.read_exact(&mut len).is_ok() {
                let n = u32::from_ne_bytes(len) as usize;
                if n > FROM_CHROME_MAX {
                    break;
                }
                let mut buf = vec![0u8; n];
                if stdin.read_exact(&mut buf).is_err() {
                    break;
                }
                // Chrome writes compact JSON; a raw newline can only be whitespace between tokens.
                for b in buf.iter_mut() {
                    if *b == b'\n' || *b == b'\r' {
                        *b = b' ';
                    }
                }
                buf.push(b'\n');
                if to_app.write_all(&buf).is_err() {
                    break;
                }
            }
            let _ = to_app.shutdown(std::net::Shutdown::Both);
        });
        // BHAI → Chrome.
        let mut lines = BufReader::new(sock);
        let mut line = Vec::new();
        loop {
            line.clear();
            match lines.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            while line.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
                line.pop();
            }
            if line.is_empty() || line.len() > TO_CHROME_MAX {
                continue;
            }
            if send_frame(&mut stdout, &line).is_err() {
                break;
            }
        }
        drop(up);
        std::process::exit(0);
    }
    #[cfg(not(unix))]
    {
        let _ = send_frame(&mut stdout, br#"{"ev":"offline"}"#);
    }
}
