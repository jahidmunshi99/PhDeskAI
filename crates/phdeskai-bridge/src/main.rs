//! Chrome starts this program when the PhDeskAI extension connects (native messaging; Chrome lets only the
//! extension named in the host manifest start it). It connects to the running PhDeskAI app and passes messages
//! both ways:
//!   Chrome → here: 4-byte length (native order) + JSON  →  one JSON line to PhDeskAI
//!   PhDeskAI → here: one JSON line  →  4-byte length + JSON to Chrome
//! It reads and sends nothing else, and ends as soon as either side closes.
//!
//! The link to PhDeskAI: macOS/Linux = the Unix socket `chrome.sock` in PhDeskAI's private data folder; Windows = a
//! named pipe whose random name PhDeskAI writes to `chrome.pipe` in its data folder each time it starts (the pipe
//! itself only lets this user in and refuses other computers).

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;

/// Chrome refuses messages over 1 MB from a host.
const TO_CHROME_MAX: usize = 1024 * 1024;
/// What we accept from the extension (page text, screenshots).
const FROM_CHROME_MAX: usize = 64 * 1024 * 1024;

/// Which OS's folder rules to use (a parameter so every rule is tested on every OS).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)]
enum Os {
    Mac,
    Linux,
    Windows,
}

#[cfg(target_os = "macos")]
const THIS_OS: Os = Os::Mac;
#[cfg(windows)]
const THIS_OS: Os = Os::Windows;
#[cfg(not(any(target_os = "macos", windows)))]
const THIS_OS: Os = Os::Linux;

/// PhDeskAI's data folder, the same one the app uses (Chrome starts us without PhDeskAI's environment):
/// macOS `~/Library/Application Support/PhDeskAI`, Linux `$XDG_DATA_HOME/PhDeskAI` (absolute only) else
/// `~/.local/share/PhDeskAI`, Windows `%LOCALAPPDATA%\io.github.jahidmunshi99.phdeskai` (the LOCAL app data folder, never Roaming).
fn data_dir_for(os: Os, env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let get = |k: &str| env(k).filter(|v| !v.is_empty());
    let base = match os {
        Os::Mac => PathBuf::from(get("HOME")?).join("Library").join("Application Support"),
        Os::Linux => match get("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()) {
            Some(p) => p,
            None => PathBuf::from(get("HOME")?).join(".local").join("share"),
        },
        Os::Windows => match get("LOCALAPPDATA") {
            Some(p) => PathBuf::from(p),
            None => PathBuf::from(get("USERPROFILE")?).join("AppData").join("Local"),
        },
    };
    // Windows: the per-user installer puts the PROGRAM in %LOCALAPPDATA%\PhDeskAI, so the data has its own folder
    // (the one its uninstaller's "delete app data" box removes).
    Some(base.join(if matches!(os, Os::Windows) { "io.github.jahidmunshi99.phdeskai" } else { "PhDeskAI" }))
}

fn data_dir() -> Option<PathBuf> {
    data_dir_for(THIS_OS, &|k| std::env::var(k).ok())
}

/// The pipe name PhDeskAI wrote, accepted only in the exact shape PhDeskAI makes (`\\.\pipe\phdeskai-chrome-<32 hex>`):
/// a damaged file can never send us to another pipe or a file path.
#[allow(dead_code)]
fn pipe_name_from(text: &str) -> Option<String> {
    let t = text.trim();
    let id = t.strip_prefix(r"\\.\pipe\phdeskai-chrome-")?;
    (id.len() == 32 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))).then(|| t.to_string())
}

fn send_frame(out: &mut impl Write, json: &[u8]) -> std::io::Result<()> {
    out.write_all(&(json.len() as u32).to_ne_bytes())?;
    out.write_all(json)?;
    out.flush()
}

fn offline(stdout: &mut impl Write) {
    // PhDeskAI is not running: tell the extension, which tries again later.
    let _ = send_frame(stdout, br#"{"ev":"offline"}"#);
}

/// Passes messages until either side closes. `close_app` ends the link to PhDeskAI once Chrome's side has ended,
/// so the reading loop below stops too.
fn relay(app_in: impl Read, mut app_out: impl Write + Send + 'static, close_app: impl FnOnce() + Send + 'static, stdout: &mut impl Write) {
    // Chrome → PhDeskAI.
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
            if app_out.write_all(&buf).and_then(|_| app_out.flush()).is_err() {
                break;
            }
        }
        close_app();
    });
    // PhDeskAI → Chrome.
    let mut lines = BufReader::new(app_in);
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
        if send_frame(stdout, &line).is_err() {
            break;
        }
    }
    drop(up);
}

#[cfg(unix)]
fn main() {
    use std::os::unix::net::UnixStream;
    let mut stdout = std::io::stdout().lock();
    let sock = match data_dir().map(|d| UnixStream::connect(d.join("chrome.sock"))) {
        Some(Ok(s)) => s,
        _ => return offline(&mut stdout),
    };
    let (Ok(to_app), Ok(closer)) = (sock.try_clone(), sock.try_clone()) else { return };
    relay(sock, to_app, move || {
        let _ = closer.shutdown(std::net::Shutdown::Both);
    }, &mut stdout);
    std::process::exit(0);
}

#[cfg(windows)]
fn main() {
    use std::sync::Arc;
    let mut stdout = std::io::stdout().lock();
    let name = data_dir().and_then(|d| std::fs::read_to_string(d.join("chrome.pipe")).ok()).and_then(|t| pipe_name_from(&t));
    let Some(pipe) = name.and_then(|n| win::open(&n).ok()) else { return offline(&mut stdout) };
    let pipe = Arc::new(pipe);
    let closer = pipe.clone();
    relay(win::PipeIo::new(pipe.clone()), win::PipeIo::new(pipe), move || closer.cancel(), &mut stdout);
    std::process::exit(0);
}

/// Windows: the pipe is opened for overlapped I/O. A pipe handle opened for ordinary (synchronous) I/O lets only
/// one call run at a time, so a read waiting for PhDeskAI would block every message from Chrome.
#[cfg(windows)]
mod win {
    use std::fs::File;
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::sync::Arc;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_NOT_CONNECTED, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, SECURITY_IDENTIFICATION};
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Pipes::WaitNamedPipeW;
    use windows_sys::Win32::System::Threading::CreateEventW;

    pub struct Pipe(File);

    impl Pipe {
        fn h(&self) -> HANDLE {
            self.0.as_raw_handle() as HANDLE
        }
        /// Ends every read or write still waiting (the other thread sees end of stream).
        pub fn cancel(&self) {
            unsafe { CancelIoEx(self.h(), std::ptr::null()) };
        }
    }

    pub fn open(name: &str) -> io::Result<Pipe> {
        let try_open = || {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(FILE_FLAG_OVERLAPPED)
                // PhDeskAI may only identify us, never act as us (std adds SECURITY_SQOS_PRESENT).
                .security_qos_flags(SECURITY_IDENTIFICATION)
                .open(name)
        };
        match try_open() {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                // Between two connections PhDeskAI is making the next pipe end: wait for it briefly.
                let w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
                unsafe { WaitNamedPipeW(w.as_ptr(), 3000) };
                try_open().map(Pipe)
            }
            r => r.map(Pipe),
        }
    }

    /// One direction of the pipe, with its own event, so a read and a write can wait at the same time.
    pub struct PipeIo {
        pipe: Arc<Pipe>,
        event: HANDLE,
    }

    // The event handle belongs to this value alone.
    unsafe impl Send for PipeIo {}

    impl PipeIo {
        pub fn new(pipe: Arc<Pipe>) -> PipeIo {
            let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            PipeIo { pipe, event }
        }

        fn run(&mut self, write: bool, ptr: *mut u8, len: usize) -> io::Result<usize> {
            if self.event.is_null() {
                return Err(io::Error::other("no event"));
            }
            let len = len.min(u32::MAX as usize) as u32;
            let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
            ov.hEvent = self.event;
            let mut n: u32 = 0;
            let h = self.pipe.h();
            let ok = unsafe { if write { WriteFile(h, ptr, len, std::ptr::null_mut(), &mut ov) } else { ReadFile(h, ptr, len, std::ptr::null_mut(), &mut ov) } };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err != ERROR_IO_PENDING {
                    return end_or(err);
                }
            }
            // Wait for this operation (the buffer stays borrowed until it has finished or been cancelled).
            if unsafe { GetOverlappedResult(h, &ov, &mut n, 1) } == 0 {
                return end_or(unsafe { GetLastError() });
            }
            Ok(n as usize)
        }
    }

    fn end_or(err: u32) -> io::Result<usize> {
        if matches!(err, ERROR_BROKEN_PIPE | ERROR_OPERATION_ABORTED | ERROR_PIPE_NOT_CONNECTED) {
            Ok(0)
        } else {
            Err(io::Error::from_raw_os_error(err as i32))
        }
    }

    impl Drop for PipeIo {
        fn drop(&mut self) {
            if !self.event.is_null() {
                unsafe { CloseHandle(self.event) };
            }
        }
    }

    impl io::Read for PipeIo {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.run(false, buf.as_mut_ptr(), buf.len())
        }
    }

    impl io::Write for PipeIo {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            match self.run(true, buf.as_ptr() as *mut u8, buf.len())? {
                0 if !buf.is_empty() => Err(io::ErrorKind::WriteZero.into()),
                n => Ok(n),
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |k| m.get(k).cloned()
    }

    #[test]
    fn data_dir_per_os() {
        let e = env(&[("HOME", "/home/u"), ("LOCALAPPDATA", r"C:\Users\u\AppData\Local"), ("USERPROFILE", r"C:\Users\u")]);
        assert_eq!(data_dir_for(Os::Mac, &e), Some(PathBuf::from("/home/u").join("Library").join("Application Support").join("PhDeskAI")));
        assert_eq!(data_dir_for(Os::Linux, &e), Some(PathBuf::from("/home/u").join(".local").join("share").join("PhDeskAI")));
        assert_eq!(data_dir_for(Os::Windows, &e), Some(PathBuf::from(r"C:\Users\u\AppData\Local").join("io.github.jahidmunshi99.phdeskai")));
        // XDG_DATA_HOME wins on Linux only when absolute (the same rule as the app's `dirs` crate).
        let x = env(&[("HOME", "/home/u"), ("XDG_DATA_HOME", "/data/x")]);
        assert_eq!(data_dir_for(Os::Linux, &x), Some(PathBuf::from("/data/x").join("PhDeskAI")));
        let rel = env(&[("HOME", "/home/u"), ("XDG_DATA_HOME", "rel/x")]);
        assert_eq!(data_dir_for(Os::Linux, &rel), Some(PathBuf::from("/home/u").join(".local").join("share").join("PhDeskAI")));
        // Windows without LOCALAPPDATA: the profile's AppData\Local.
        let w = env(&[("USERPROFILE", r"C:\Users\u")]);
        assert_eq!(data_dir_for(Os::Windows, &w), Some(PathBuf::from(r"C:\Users\u").join("AppData").join("Local").join("io.github.jahidmunshi99.phdeskai")));
        assert_eq!(data_dir_for(Os::Mac, &env(&[])), None);
        assert_eq!(data_dir_for(Os::Windows, &env(&[("LOCALAPPDATA", "")])), None);
    }

    #[test]
    fn pipe_name_shape() {
        let good = r"\\.\pipe\phdeskai-chrome-0123456789abcdef0123456789abcdef";
        assert_eq!(pipe_name_from(&format!("{good}\r\n")).as_deref(), Some(good));
        assert_eq!(pipe_name_from(r"\\.\pipe\phdeskai-chrome-0123456789ABCDEF0123456789abcdef"), None);
        assert_eq!(pipe_name_from(r"\\.\pipe\phdeskai-chrome-0123"), None);
        assert_eq!(pipe_name_from(r"\\server\pipe\phdeskai-chrome-0123456789abcdef0123456789abcdef"), None);
        assert_eq!(pipe_name_from(r"C:\Windows\System32\x"), None);
        assert_eq!(pipe_name_from(r"\\.\pipe\phdeskai-chrome-0123456789abcdef0123456789abcde\"), None);
    }
}
