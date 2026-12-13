//! Background tasks: long-running commands the AI starts (a dev server, a watcher) that keep running while
//! the chat goes on. Same approval as any command; the user sees them in the Background tasks panel with
//! their live output and a Stop button. Every task is stopped when PhDeskAI quits.

use std::collections::HashMap;
use std::io::Read;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use serde::Serialize;

use crate::{Error, Result};

/// Output kept per task (the newest part).
const KEEP: usize = 512 * 1024;
/// Tasks running at once (all chats).
pub const MAX_RUNNING: usize = 6;
/// Finished tasks kept in the list.
const MAX_KEPT: usize = 30;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Running,
    Exited,
    Stopped,
}

pub struct Task {
    pub id: String,
    pub chat_id: String,
    pub command: String,
    pub title: String,
    pub cwd: String,
    pub started_ms: i64,
    pid: u32,
    out: Mutex<Vec<u8>>,
    /// Bytes ever written (the output buffer keeps only the newest KEEP).
    total: Mutex<u64>,
    state: Mutex<(TaskState, Option<i32>, i64)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskView {
    pub id: String,
    pub chat_id: String,
    pub command: String,
    pub title: String,
    pub cwd: String,
    pub started_ms: i64,
    pub state: TaskState,
    pub exit_code: Option<i32>,
    pub ended_ms: i64,
    pub bytes: u64,
}

impl Task {
    pub fn view(&self) -> TaskView {
        let st = self.state.lock().unwrap().clone();
        TaskView {
            id: self.id.clone(),
            chat_id: self.chat_id.clone(),
            command: self.command.clone(),
            title: self.title.clone(),
            cwd: self.cwd.clone(),
            started_ms: self.started_ms,
            state: st.0,
            exit_code: st.1,
            ended_ms: st.2,
            bytes: *self.total.lock().unwrap(),
        }
    }

    /// The newest `max` bytes of output, as text.
    pub fn tail(&self, max: usize) -> String {
        let b = self.out.lock().unwrap();
        let from = b.len().saturating_sub(max);
        let mut s = String::from_utf8_lossy(&b[from..]).into_owned();
        if from > 0 {
            // Start at a whole line.
            if let Some(i) = s.find('\n') {
                s = s[i + 1..].to_string();
            }
        }
        s
    }

    pub fn running(&self) -> bool {
        self.state.lock().unwrap().0 == TaskState::Running
    }

    fn stop(&self) {
        if self.running() {
            {
                let mut st = self.state.lock().unwrap();
                st.0 = TaskState::Stopped;
                st.2 = crate::now_ms();
            }
            let pid = self.pid;
            std::thread::spawn(move || crate::shell::kill_tree(pid));
        }
    }
}

#[derive(Default)]
pub struct Tasks {
    all: Mutex<Vec<Arc<Task>>>,
}

impl Tasks {
    pub fn new() -> Arc<Self> {
        Arc::new(Tasks::default())
    }

    /// Starts `cmd` in `cwd` as a background task of `chat_id`.
    /// Nothing starts once `cancel` is set (Stop pressed while this waited).
    pub fn start(&self, chat_id: &str, cmd: &str, title: &str, cwd: &std::path::Path, cancel: &tokio_util::sync::CancellationToken) -> Result<Arc<Task>> {
        // Held until the new task is in the list, so two starts can't both pass the limit.
        let mut all = self.all.lock().unwrap();
        if cancel.is_cancelled() {
            return Err(Error::msg("Stopped by the user."));
        }
        if all.iter().filter(|t| t.running()).count() >= MAX_RUNNING {
            return Err(Error::msg(format!("{MAX_RUNNING} background tasks are already running; stop one first (task_stop)")));
        }
        let mut c = crate::shell::build(cmd, cwd);
        c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        c.env("PhDeskAI", "1");
        c.env("TERM", "dumb");
        c.env("NO_COLOR", "1");
        c.env("GIT_PAGER", "cat");
        c.env("PAGER", "cat");
        let mut child = c.spawn().map_err(|e| Error::msg(format!("could not start the shell: {e}")))?;
        crate::shell::adopt(child.id());
        let task = Arc::new(Task {
            id: crate::new_id().chars().take(8).collect(),
            chat_id: chat_id.to_string(),
            command: cmd.to_string(),
            title: title.to_string(),
            cwd: cwd.to_string_lossy().into_owned(),
            started_ms: crate::now_ms(),
            pid: child.id(),
            out: Mutex::new(Vec::new()),
            total: Mutex::new(0),
            state: Mutex::new((TaskState::Running, None, 0)),
        });
        for stream in [child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>), child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>)]
            .into_iter()
            .flatten()
        {
            let t = task.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut chunk = [0u8; 8192];
                loop {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            *t.total.lock().unwrap() += n as u64;
                            let mut b = t.out.lock().unwrap();
                            b.extend_from_slice(&chunk[..n]);
                            if b.len() > KEEP {
                                let cut = b.len() - KEEP;
                                b.drain(..cut);
                            }
                        }
                    }
                }
            });
        }
        let t = task.clone();
        std::thread::spawn(move || {
            let code = child.wait().ok().and_then(|s| s.code());
            // The shell is gone, but what it started in the background may still run in its process group.
            // The task counts as running until that group is empty, so Stop and quit still end those processes.
            // (While any member is alive the group id can't be reused, so killing it never hits another program.)
            #[cfg(unix)]
            while t.running() && unsafe { libc::kill(-(t.pid as i32), 0) } == 0 {
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            let mut st = t.state.lock().unwrap();
            if st.0 == TaskState::Running {
                *st = (TaskState::Exited, code, crate::now_ms());
            }
        });
        all.push(task.clone());
        // Forget the oldest finished ones.
        while all.len() > MAX_KEPT {
            match all.iter().position(|t| !t.running()) {
                Some(i) => {
                    all.remove(i);
                }
                None => break,
            }
        }
        Ok(task)
    }

    pub fn get(&self, id: &str) -> Option<Arc<Task>> {
        self.all.lock().unwrap().iter().find(|t| t.id == id).cloned()
    }

    pub fn list(&self) -> Vec<TaskView> {
        self.all.lock().unwrap().iter().rev().map(|t| t.view()).collect()
    }

    pub fn stop(&self, id: &str) -> bool {
        match self.get(id) {
            Some(t) => {
                t.stop();
                true
            }
            None => false,
        }
    }

    /// Removes a finished task from the list.
    pub fn forget(&self, id: &str) {
        self.all.lock().unwrap().retain(|t| t.id != id || t.running());
    }

    /// On quit: every running task's process group is ended (waits for the kills).
    pub fn stop_all(&self) {
        let running: Vec<Arc<Task>> = self.all.lock().unwrap().iter().filter(|t| t.running()).cloned().collect();
        let hs: Vec<_> = running
            .iter()
            .map(|t| {
                {
                    let mut st = t.state.lock().unwrap();
                    st.0 = TaskState::Stopped;
                    st.2 = crate::now_ms();
                }
                let pid = t.pid;
                std::thread::spawn(move || crate::shell::kill_tree(pid))
            })
            .collect();
        for h in hs {
            let _ = h.join();
        }
    }

    /// A chat's tasks, newest first (what the model may see and stop).
    pub fn of_chat(&self, chat_id: &str) -> HashMap<String, Arc<Task>> {
        self.all.lock().unwrap().iter().filter(|t| t.chat_id == chat_id).map(|t| (t.id.clone(), t.clone())).collect()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn leftovers_keep_the_task_running_until_stopped() {
        let tasks = Tasks::new();
        let dir = std::env::temp_dir();
        // The shell exits at once; the sleep it started in the background keeps going.
        let t = tasks.start("c", "sleep 30 >/dev/null 2>&1 &", "bg", &dir, &Default::default()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1500));
        assert!(t.running(), "a task whose processes still run is still running");
        tasks.stop_all();
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_ne!(unsafe { libc::kill(-(t.pid as i32), 0) }, 0, "its process group is gone");
    }

    #[test]
    fn a_task_runs_in_the_background_and_stops() {
        let dir = std::env::temp_dir();
        let ts = Tasks::new();
        let t = ts.start("c1", "echo hello; sleep 30", "test", &dir, &Default::default()).unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !t.tail(1000).contains("hello") && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(t.tail(1000).contains("hello"));
        assert!(t.running());
        assert!(ts.stop(&t.id));
        assert_eq!(t.view().state, TaskState::Stopped);
        let e = ts.start("c1", "exit 3", "x", &dir, &Default::default()).unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while e.running() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(e.view().exit_code, Some(3));
        assert_eq!(ts.of_chat("c1").len(), 2);
        assert!(ts.of_chat("other").is_empty());
    }
}

/// The model's background-task tools (Work mode only).
pub fn definitions() -> Vec<serde_json::Value> {
    use serde_json::json;
    vec![
        json!({"type":"function","function":{
            "name":"start_task",
            "description":"Start a long-running command in the background, in the project folder (the user approves it first): a dev server, a watcher, a long build. It keeps running while you continue; you get its id and first output. For commands that finish on their own, use run_command.",
            "parameters":{"type":"object","properties":{
                "command":{"type":"string"},
                "description":{"type":"string","description":"What it is in 3-8 plain words, shown to the user, e.g. \"Start the dev server\""}},
                "required":["command"]}}}),
        json!({"type":"function","function":{
            "name":"task_output",
            "description":"Read the newest output of a background task this chat started, and whether it is still running.",
            "parameters":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}}}),
        json!({"type":"function","function":{
            "name":"task_stop",
            "description":"Stop a background task this chat started.",
            "parameters":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}}}),
    ]
}

/// What the model is told about a task: state + the newest output.
pub fn report(t: &Task, max: usize) -> String {
    let v = t.view();
    let state = match v.state {
        TaskState::Running => "running".to_string(),
        TaskState::Stopped => "stopped".to_string(),
        TaskState::Exited => match v.exit_code {
            Some(c) => format!("exited with code {c}"),
            None => "ended by a signal".to_string(),
        },
    };
    let out = t.tail(max);
    format!("Task {} ({state}).\n{}", v.id, if out.trim().is_empty() { "(no output yet)".to_string() } else { out })
}
