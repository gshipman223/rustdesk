//! Running fixed argv templates without a shell, with a timeout and bounded capture.

use std::{
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crate::OUTPUT_CAP;

/// One program invocation. `raw_tail` is appended verbatim to the Windows command line
/// (installer switches such as `PROP="a b"` that msiexec parses itself); it is ignored on
/// Unix and always comes from a validated [`crate::params::installer_args`] string.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Cmd {
    pub program: String,
    pub args: Vec<String>,
    pub raw_tail: Option<String>,
    pub env: Vec<(String, String)>,
    pub stdin: Option<Vec<u8>>,
    /// Keep the last `stdout_limit` bytes of stdout instead of the first (newest log lines).
    pub tail_stdout: bool,
}

impl Cmd {
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            ..Default::default()
        }
    }

    pub fn arg(mut self, a: impl Into<String>) -> Self {
        self.args.push(a.into());
        self
    }

    pub fn args<I: IntoIterator<Item = S>, S: Into<String>>(mut self, a: I) -> Self {
        self.args.extend(a.into_iter().map(Into::into));
        self
    }

    pub fn env(mut self, k: &str, v: &str) -> Self {
        self.env.push((k.into(), v.into()));
        self
    }

    pub fn stdin(mut self, data: Vec<u8>) -> Self {
        self.stdin = Some(data);
        self
    }

    pub fn tail_stdout(mut self) -> Self {
        self.tail_stdout = true;
        self
    }

    pub fn raw_tail(mut self, tail: Option<String>) -> Self {
        self.raw_tail = tail.filter(|t| !t.trim().is_empty());
        self
    }

    /// The full argv as one vector (for logs and tests).
    pub fn argv(&self) -> Vec<String> {
        let mut v = vec![self.program.clone()];
        v.extend(self.args.iter().cloned());
        if let Some(t) = &self.raw_tail {
            v.push(t.clone());
        }
        v
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExecOutput {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    /// First (or with [`Cmd::tail_stdout`] last) bytes of stdout, up to the limit passed to
    /// [`Executor::run`], for parsing.
    pub stdout: Vec<u8>,
    /// Last [`OUTPUT_CAP`] bytes of stdout and stderr interleaved as they arrived.
    pub output: String,
    pub spawn_error: Option<String>,
}

impl ExecOutput {
    pub fn success(&self) -> bool {
        self.exit_code == Some(0) && !self.timed_out && self.spawn_error.is_none()
    }

    pub fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

pub trait Executor: Send + Sync {
    /// Run to completion or until `timeout`, keeping up to `stdout_limit` bytes of stdout.
    fn run(&self, cmd: &Cmd, timeout: Duration, stdout_limit: usize) -> ExecOutput;
    /// Start a program that keeps running on its own (a dialog waiting for a click).
    fn spawn_detached(&self, cmd: &Cmd) -> Result<(), String>;
}

pub struct SystemExecutor;

struct Capture {
    head: std::collections::VecDeque<u8>,
    head_limit: usize,
    keep_tail: bool,
    tail: std::collections::VecDeque<u8>,
}

impl Capture {
    fn push(&mut self, data: &[u8], is_stdout: bool) {
        if is_stdout && self.keep_tail {
            self.head.extend(data);
            let excess = self.head.len().saturating_sub(self.head_limit);
            self.head.drain(..excess);
        } else if is_stdout && self.head.len() < self.head_limit {
            let n = (self.head_limit - self.head.len()).min(data.len());
            self.head.extend(&data[..n]);
        }
        self.tail.extend(data);
        let excess = self.tail.len().saturating_sub(OUTPUT_CAP + 4);
        self.tail.drain(..excess);
    }
}

fn build(cmd: &Cmd) -> Command {
    let mut c = Command::new(&cmd.program);
    c.args(&cmd.args);
    for (k, v) in &cmd.env {
        c.env(k, v);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
        if let Some(t) = &cmd.raw_tail {
            c.raw_arg(t);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Own process group so a timeout can kill everything a script started.
        c.process_group(0);
    }
    c
}

fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    #[cfg(windows)]
    {
        let _ = Command::new(crate::argv::win_sys32("taskkill.exe"))
            .args(["/F", "/T", "/PID", &child.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
}

impl Executor for SystemExecutor {
    fn run(&self, cmd: &Cmd, timeout: Duration, stdout_limit: usize) -> ExecOutput {
        // Some posix_spawn paths (glibc under emulation, seen in an amd64 container on Apple
        // silicon) report a missing program as a child exiting 127 instead of an error.
        let program = Path::new(&cmd.program);
        if program.is_absolute() && !program.exists() {
            return ExecOutput {
                spawn_error: Some(format!("{}: not found", cmd.program)),
                output: format!("failed to start {}: not found", cmd.program),
                ..Default::default()
            };
        }
        let mut command = build(cmd);
        command
            .stdin(if cmd.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = match command.spawn() {
            Ok(c) => c,
            Err(e) => {
                return ExecOutput {
                    spawn_error: Some(format!("{}: {e}", cmd.program)),
                    output: format!("failed to start {}: {e}", cmd.program),
                    ..Default::default()
                }
            }
        };
        let capture = Arc::new(Mutex::new(Capture {
            head: Default::default(),
            head_limit: stdout_limit,
            keep_tail: cmd.tail_stdout,
            tail: Default::default(),
        }));
        let mut readers = Vec::new();
        let pipes: Vec<(Box<dyn Read + Send>, bool)> = [
            child.stdout.take().map(|p| (Box::new(p) as Box<dyn Read + Send>, true)),
            child.stderr.take().map(|p| (Box::new(p) as Box<dyn Read + Send>, false)),
        ]
        .into_iter()
        .flatten()
        .collect();
        for (mut pipe, is_stdout) in pipes {
            let capture = capture.clone();
            readers.push(std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                while let Ok(n) = pipe.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    capture.lock().unwrap().push(&buf[..n], is_stdout);
                }
            }));
        }
        if let (Some(data), Some(mut stdin)) = (cmd.stdin.clone(), child.stdin.take()) {
            std::thread::spawn(move || {
                let _ = stdin.write_all(&data);
            });
        }
        let start = Instant::now();
        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break Some(s),
                Ok(None) if start.elapsed() >= timeout => {
                    timed_out = true;
                    kill_tree(&mut child);
                    break child.wait().ok();
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(_) => break None,
            }
        };
        // A grandchild holding the pipes open must not hang us after the timeout.
        let deadline = Instant::now() + Duration::from_secs(5);
        for r in readers {
            while !r.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            if r.is_finished() {
                let _ = r.join();
            }
        }
        let cap = capture.lock().unwrap();
        let tail: Vec<u8> = cap.tail.iter().copied().collect();
        ExecOutput {
            exit_code: status.and_then(|s| s.code()),
            timed_out,
            stdout: cap.head.iter().copied().collect(),
            output: crate::cap_tail(&tail, OUTPUT_CAP),
            spawn_error: None,
        }
    }

    fn spawn_detached(&self, cmd: &Cmd) -> Result<(), String> {
        let mut command = build(cmd);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = command
            .spawn()
            .map_err(|e| format!("{}: {e}", cmd.program))?;
        // Reap it in the background so it never lingers as a zombie.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn runs_argv_without_shell() {
        let out = SystemExecutor.run(
            &Cmd::new("/bin/echo").arg("a; echo injected").arg("$(id)"),
            Duration::from_secs(5),
            1024,
        );
        assert!(out.success(), "{out:?}");
        assert_eq!(out.stdout_text(), "a; echo injected $(id)\n");
    }

    #[test]
    fn output_is_capped_to_last_64k() {
        let out = SystemExecutor.run(
            &Cmd::new("/bin/sh").arg("-c").arg("head -c 200000 /dev/zero | tr '\\0' a; printf END"),
            Duration::from_secs(10),
            100,
        );
        assert!(out.success(), "{out:?}");
        assert_eq!(out.output.len(), OUTPUT_CAP);
        assert!(out.output.ends_with("END"));
        assert_eq!(out.stdout.len(), 100);
    }

    #[test]
    fn timeout_kills_process_group() {
        let start = Instant::now();
        let out = SystemExecutor.run(
            &Cmd::new("/bin/sh").arg("-c").arg("sleep 30 & sleep 30"),
            Duration::from_millis(300),
            0,
        );
        assert!(out.timed_out);
        assert!(start.elapsed() < Duration::from_secs(8));
    }

    #[test]
    fn stdin_and_missing_program() {
        let out = SystemExecutor.run(&Cmd::new("/bin/cat").stdin(b"hello".to_vec()), Duration::from_secs(5), 64);
        assert_eq!(out.stdout_text(), "hello");
        let out = SystemExecutor.run(&Cmd::new("/nonexistent/prog"), Duration::from_secs(1), 64);
        assert!(out.spawn_error.is_some() && !out.success());
    }
}
