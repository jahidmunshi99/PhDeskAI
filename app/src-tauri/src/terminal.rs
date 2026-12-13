//! The Terminal panel: the user's own shell (a real PTY) in the project folder. It is the user's terminal,
//! not the AI's: the model has no tool for it. Output goes to the window as `term-out` events and the newest
//! part is kept so the panel can redraw after it was hidden. Every shell is ended when PhDeskAI quits.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use serde::Serialize;
use tauri::{Emitter, Manager};

/// Output kept per terminal for redraws.
const KEEP: usize = 256 * 1024;
const MAX_TERMS: usize = 8;

struct Term {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
    buf: Arc<Mutex<Vec<u8>>>,
    alive: Arc<Mutex<bool>>,
}

#[derive(Default)]
pub struct Terminals {
    all: Mutex<HashMap<String, Term>>,
    next: Mutex<u64>,
}

#[derive(Clone, Serialize)]
struct Out {
    id: String,
    /// Raw bytes as text (lossy only across a split UTF-8 sequence, which the reader avoids).
    data: String,
}

#[derive(Serialize)]
pub struct TermInfo {
    pub id: String,
    pub alive: bool,
}

impl Terminals {
    pub fn open(&self, app: &tauri::AppHandle, cwd: &std::path::Path, cols: u16, rows: u16) -> Result<String, String> {
        if self.all.lock().unwrap().len() >= MAX_TERMS {
            return Err(format!("{MAX_TERMS} terminals are open; close one first."));
        }
        let pty = native_pty_system();
        let pair = pty
            .openpty(PtySize { rows: rows.clamp(2, 500), cols: cols.clamp(10, 1000), pixel_width: 0, pixel_height: 0 })
            .map_err(|e| format!("could not open a terminal: {e}"))?;
        #[cfg(unix)]
        let mut cmd = {
            let sh = std::env::var("SHELL").ok().filter(|s| s.starts_with('/')).unwrap_or_else(|| "/bin/zsh".into());
            let mut c = CommandBuilder::new(sh);
            c.arg("-l");
            c
        };
        #[cfg(windows)]
        let mut cmd = CommandBuilder::new("powershell.exe");
        cmd.cwd(cwd);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("TERM_PROGRAM", "PhDeskAI");
        let child = pair.slave.spawn_command(cmd).map_err(|e| format!("could not start the shell: {e}"))?;
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
        let id = {
            let mut n = self.next.lock().unwrap();
            *n += 1;
            format!("t{}", *n)
        };
        let buf = Arc::new(Mutex::new(Vec::new()));
        let alive = Arc::new(Mutex::new(true));
        {
            let (id, buf, alive, app) = (id.clone(), buf.clone(), alive.clone(), app.clone());
            std::thread::spawn(move || {
                let mut chunk = [0u8; 16384];
                let mut carry: Vec<u8> = Vec::new();
                loop {
                    match reader.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            carry.extend_from_slice(&chunk[..n]);
                            // Send only whole UTF-8 characters; keep a split one for the next read.
                            let upto = match std::str::from_utf8(&carry) {
                                Ok(_) => carry.len(),
                                Err(e) if e.error_len().is_none() => e.valid_up_to(),
                                Err(_) => carry.len(),
                            };
                            let bytes: Vec<u8> = carry.drain(..upto).collect();
                            {
                                let mut b = buf.lock().unwrap();
                                b.extend_from_slice(&bytes);
                                if b.len() > KEEP {
                                    let cut = b.len() - KEEP;
                                    b.drain(..cut);
                                }
                            }
                            let data = String::from_utf8_lossy(&bytes).into_owned();
                            if let Some(w) = app.get_webview_window("main") {
                                let _ = w.emit("term-out", Out { id: id.clone(), data });
                            }
                        }
                    }
                }
                *alive.lock().unwrap() = false;
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.emit("term-exit", id.clone());
                }
            });
        }
        self.all.lock().unwrap().insert(id.clone(), Term { master: pair.master, writer, child, buf, alive });
        Ok(id)
    }

    pub fn write(&self, id: &str, data: &str) -> Result<(), String> {
        let mut all = self.all.lock().unwrap();
        let t = all.get_mut(id).ok_or("That terminal is closed.")?;
        t.writer.write_all(data.as_bytes()).map_err(|e| e.to_string())?;
        t.writer.flush().map_err(|e| e.to_string())
    }

    pub fn resize(&self, id: &str, cols: u16, rows: u16) -> Result<(), String> {
        let all = self.all.lock().unwrap();
        let t = all.get(id).ok_or("That terminal is closed.")?;
        t.master.resize(PtySize { rows: rows.clamp(2, 500), cols: cols.clamp(10, 1000), pixel_width: 0, pixel_height: 0 }).map_err(|e| e.to_string())
    }

    /// What the terminal showed lately (to redraw it).
    pub fn buffer(&self, id: &str) -> Result<String, String> {
        let all = self.all.lock().unwrap();
        let t = all.get(id).ok_or("That terminal is closed.")?;
        let b = t.buf.lock().unwrap();
        // Start after a split UTF-8 character, if the cut made one.
        let mut from = 0;
        while from < b.len() && from < 4 && (b[from] & 0xC0) == 0x80 {
            from += 1;
        }
        Ok(String::from_utf8_lossy(&b[from..]).into_owned())
    }

    pub fn list(&self) -> Vec<TermInfo> {
        let all = self.all.lock().unwrap();
        let mut v: Vec<TermInfo> = all.iter().map(|(id, t)| TermInfo { id: id.clone(), alive: *t.alive.lock().unwrap() }).collect();
        v.sort_by_key(|t| t.id.trim_start_matches('t').parse::<u64>().unwrap_or(0));
        v
    }

    pub fn close(&self, id: &str) {
        if let Some(mut t) = self.all.lock().unwrap().remove(id) {
            kill(&mut t);
        }
    }

    pub fn close_all(&self) {
        let all: Vec<Term> = self.all.lock().unwrap().drain().map(|(_, t)| t).collect();
        for mut t in all {
            kill(&mut t);
        }
    }
}

fn kill(t: &mut Term) {
    // The shell's whole process group (jobs it started), then the shell itself.
    #[cfg(unix)]
    if let Some(pid) = t.child.process_id() {
        unsafe {
            libc::kill(-(pid as i32), libc::SIGHUP);
        }
    }
    let _ = t.child.kill();
    let _ = t.child.wait();
}
