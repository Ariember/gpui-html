//! Subprocess host driver (`html-gallery --bench` or custom `--host`).
//!
//! Resolves the host executable (preferring explicit `--host`, sibling executable, or Cargo
//! metadata `target/release/html-gallery.exe`), spawns it with piped stdin/stdout/stderr, binds
//! it to a kill-on-close Windows Job Object, and implements strict timeout-bounded command/reply
//! synchronization on `HTMLBENCH {...}` lines.

use crate::protocol::{BenchCommand, BenchReply};
use anyhow::{Context, Result, anyhow};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::io::OwnedHandle;

/// Launch parameters for a single benchmark host process.
#[derive(Debug, Clone)]
pub struct HostLaunchConfig {
    pub host_binary: PathBuf,
    pub fixtures_dir: PathBuf,
    pub retain_all: bool,
    pub interactive: bool,
    pub extra_args: Vec<String>,
    pub working_dir: Option<PathBuf>,
}

/// Abstract host driver so scenario logic can be unit-tested deterministically without a GPU.
pub trait HostSession {
    fn pid(&self) -> u32;
    fn send(&mut self, cmd: &BenchCommand, timeout: Duration) -> Result<BenchReply>;
    fn is_alive(&mut self) -> bool;
    fn drain_logs(&mut self) -> Vec<String>;
    fn shutdown(&mut self, timeout: Duration) -> Result<()>;
}

enum StdoutEvent {
    Reply(Result<Box<BenchReply>>),
    Eof,
}

/// Real OS subprocess host session communicating over stdin/stdout lines.
pub struct ProcessHostSession {
    pid: u32,
    child: Child,
    #[cfg(windows)]
    _job: Option<OwnedHandle>,
    stdin: Option<ChildStdin>,
    reply_rx: mpsc::Receiver<StdoutEvent>,
    logs: Arc<Mutex<Vec<String>>>,
    stdout_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
}

impl ProcessHostSession {
    /// Spawns the configured benchmark host process.
    pub fn spawn(cfg: &HostLaunchConfig) -> Result<Self> {
        let mut cmd = Command::new(&cfg.host_binary);
        cmd.arg("--bench").arg("--fixtures").arg(&cfg.fixtures_dir);
        if cfg.retain_all {
            cmd.arg("--retain-all");
        }
        if cfg.interactive {
            cmd.arg("--interactive");
        }
        for arg in &cfg.extra_args {
            cmd.arg(arg);
        }
        if let Some(dir) = &cfg.working_dir {
            cmd.current_dir(dir);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn().with_context(|| {
            format!(
                "failed to spawn benchmark host `{}` with fixtures `{}`",
                cfg.host_binary.display(),
                cfg.fixtures_dir.display()
            )
        })?;
        let pid = child.id();
        let logs = Arc::new(Mutex::new(Vec::<String>::new()));

        #[cfg(windows)]
        let job = match crate::sampler::windows::bind_kill_on_close_job(&child) {
            Ok(j) => Some(j),
            Err(err) => {
                if let Ok(mut guard) = logs.lock() {
                    guard.push(format!(
                        "[bench] warning: could not attach host PID {pid} to Job Object ({err}); will rely on explicit Drop termination"
                    ));
                }
                None
            }
        };

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("failed to capture piped stdin of host PID {pid}"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("failed to capture piped stdout of host PID {pid}"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| anyhow!("failed to capture piped stderr of host PID {pid}"))?;

        let (reply_tx, reply_rx) = mpsc::channel::<StdoutEvent>();
        let stdout_logs = Arc::clone(&logs);
        let stdout_thread = thread::Builder::new()
            .name(format!("bench-stdout-{pid}"))
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) => {
                            let _ = reply_tx.send(StdoutEvent::Eof);
                            break;
                        }
                        Ok(_) => match BenchReply::parse_line(&line) {
                            Ok(Some(reply)) => {
                                if reply_tx
                                    .send(StdoutEvent::Reply(Ok(Box::new(reply))))
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            Ok(None) => {
                                let trimmed = line.trim_end_matches(['\r', '\n']);
                                if !trimmed.is_empty()
                                    && let Ok(mut guard) = stdout_logs.lock()
                                {
                                    push_bounded_log(&mut guard, format!("[stdout] {trimmed}"));
                                }
                            }
                            Err(err) => {
                                if reply_tx.send(StdoutEvent::Reply(Err(err))).is_err() {
                                    break;
                                }
                            }
                        },
                        Err(err) => {
                            if let Ok(mut guard) = stdout_logs.lock() {
                                push_bounded_log(
                                    &mut guard,
                                    format!("[bench] stdout read error: {err}"),
                                );
                            }
                            let _ = reply_tx.send(StdoutEvent::Eof);
                            break;
                        }
                    }
                }
            })
            .context("failed to spawn host stdout reader thread")?;

        let stderr_logs = Arc::clone(&logs);
        let stderr_thread = thread::Builder::new()
            .name(format!("bench-stderr-{pid}"))
            .spawn(move || {
                let mut reader = BufReader::new(stderr);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) => {
                            let trimmed = line.trim_end_matches(['\r', '\n']);
                            if !trimmed.is_empty()
                                && let Ok(mut guard) = stderr_logs.lock()
                            {
                                push_bounded_log(&mut guard, format!("[stderr] {trimmed}"));
                            }
                        }
                        Err(err) => {
                            if let Ok(mut guard) = stderr_logs.lock() {
                                push_bounded_log(
                                    &mut guard,
                                    format!("[bench] stderr read error: {err}"),
                                );
                            }
                            break;
                        }
                    }
                }
            })
            .context("failed to spawn host stderr reader thread")?;

        Ok(Self {
            pid,
            child,
            #[cfg(windows)]
            _job: job,
            stdin: Some(stdin),
            reply_rx,
            logs,
            stdout_thread: Some(stdout_thread),
            stderr_thread: Some(stderr_thread),
        })
    }

    fn recent_log_tail(&self, max_lines: usize) -> String {
        let Ok(guard) = self.logs.lock() else {
            return String::new();
        };
        if guard.is_empty() {
            return String::new();
        }
        let start = guard.len().saturating_sub(max_lines);
        guard[start..].join("\n")
    }

    fn force_terminate(&mut self) {
        self.stdin.take();
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

fn push_bounded_log(buf: &mut Vec<String>, line: String) {
    const MAX_BUFFERED_LOG_LINES: usize = 2_000;
    if buf.len() >= MAX_BUFFERED_LOG_LINES {
        buf.remove(0);
    }
    buf.push(line);
}

impl HostSession for ProcessHostSession {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn send(&mut self, cmd: &BenchCommand, timeout: Duration) -> Result<BenchReply> {
        let wire = cmd.to_wire_line();
        {
            let stdin = self
                .stdin
                .as_mut()
                .ok_or_else(|| anyhow!("cannot send `{wire}`: host stdin already closed"))?;
            writeln!(stdin, "{wire}")
                .and_then(|()| stdin.flush())
                .with_context(|| {
                    let tail = self.recent_log_tail(8);
                    if tail.is_empty() {
                        format!("failed writing command `{wire}` to host PID {}", self.pid)
                    } else {
                        format!(
                            "failed writing command `{wire}` to host PID {}; recent logs:\n{tail}",
                            self.pid
                        )
                    }
                })?;
        }

        match self.reply_rx.recv_timeout(timeout) {
            Ok(StdoutEvent::Reply(res)) => res.map(|r| *r),
            Ok(StdoutEvent::Eof) => {
                let status = self
                    .child
                    .try_wait()
                    .ok()
                    .flatten()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "unknown/exiting".to_owned());
                let tail = self.recent_log_tail(12);
                if tail.is_empty() {
                    Err(anyhow!(
                        "host PID {} closed stdout (status={status}) before replying to `{wire}`",
                        self.pid
                    ))
                } else {
                    Err(anyhow!(
                        "host PID {} closed stdout (status={status}) before replying to `{wire}`; recent logs:\n{tail}",
                        self.pid
                    ))
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let tail = self.recent_log_tail(12);
                if tail.is_empty() {
                    Err(anyhow!(
                        "timed out after {} ms waiting for HTMLBENCH reply to `{wire}` (host PID {})",
                        timeout.as_millis(),
                        self.pid
                    ))
                } else {
                    Err(anyhow!(
                        "timed out after {} ms waiting for HTMLBENCH reply to `{wire}` (host PID {}); recent logs:\n{tail}",
                        timeout.as_millis(),
                        self.pid
                    ))
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(anyhow!(
                "stdout reader thread disconnected before replying to `{wire}` (host PID {})",
                self.pid
            )),
        }
    }

    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn drain_logs(&mut self) -> Vec<String> {
        if let Ok(mut guard) = self.logs.lock() {
            std::mem::take(&mut *guard)
        } else {
            Vec::new()
        }
    }

    fn shutdown(&mut self, timeout: Duration) -> Result<()> {
        let acknowledgement = if self.is_alive() && self.stdin.is_some() {
            let quit_wait = timeout.min(Duration::from_secs(3));
            self.send(&BenchCommand::Quit, quit_wait).and_then(|reply| {
                if let Some(error) = reply.error {
                    Err(anyhow!("host rejected quit: {error}"))
                } else {
                    Ok(())
                }
            })
        } else {
            Err(anyhow!("host PID {} unavailable before quit", self.pid))
        };
        self.stdin.take();

        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    if let Some(t) = self.stdout_thread.take() {
                        let _ = t.join();
                    }
                    if let Some(t) = self.stderr_thread.take() {
                        let _ = t.join();
                    }
                    if !status.success() {
                        return Err(anyhow!(
                            "host PID {} failed during shutdown: {status}",
                            self.pid
                        ));
                    }
                    return acknowledgement;
                }
                Ok(None) => thread::sleep(Duration::from_millis(20)),
                Err(err) => {
                    self.force_terminate();
                    return Err(anyhow!(
                        "error waiting for host PID {} exit: {err}",
                        self.pid
                    ));
                }
            }
        }

        self.force_terminate();
        if let Some(t) = self.stdout_thread.take() {
            let _ = t.join();
        }
        if let Some(t) = self.stderr_thread.take() {
            let _ = t.join();
        }
        Err(anyhow!(
            "host PID {} exceeded shutdown timeout of {timeout:?}",
            self.pid
        ))
    }
}

impl Drop for ProcessHostSession {
    fn drop(&mut self) {
        self.force_terminate();
        if let Some(t) = self.stdout_thread.take() {
            let _ = t.join();
        }
        if let Some(t) = self.stderr_thread.take() {
            let _ = t.join();
        }
    }
}

/// Resolves the benchmark host executable path (`--host` override, sibling of `html-bench`,
/// `cargo metadata` target directory, or workspace `target/release` fallback).
pub fn resolve_host_binary(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        if !path.is_file() {
            return Err(anyhow!(
                "explicit --host executable does not exist or is not a file: {}",
                path.display()
            ));
        }
        return Ok(path.canonicalize().unwrap_or_else(|_| path.to_path_buf()));
    }

    let bin_name = format!("html-gallery{}", std::env::consts::EXE_SUFFIX);
    let mut searched = Vec::<PathBuf>::new();

    // 1. Sibling binary in the exact same directory as `html-bench` (e.g., `target/release/`).
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(&bin_name);
        if !cfg!(debug_assertions) && sibling.is_file() {
            return Ok(sibling.canonicalize().unwrap_or(sibling));
        }
        searched.push(sibling);
    }

    // 2. Cargo metadata `target_directory` (Release only).
    if let Some(target_dir) = query_cargo_target_directory() {
        let candidate = target_dir.join("release").join(&bin_name);
        if candidate.is_file() {
            return Ok(candidate.canonicalize().unwrap_or(candidate));
        }
        searched.push(candidate);
    }

    // 3. Relative `target/release` from current working directory.
    if let Ok(cwd) = std::env::current_dir() {
        let candidate = cwd.join("target").join("release").join(&bin_name);
        if candidate.is_file() {
            return Ok(candidate.canonicalize().unwrap_or(candidate));
        }
        searched.push(candidate);
    }

    let searched_list = searched
        .iter()
        .map(|p| format!("  - {}", p.display()))
        .collect::<Vec<_>>()
        .join("\n");
    Err(anyhow!(
        "could not locate `{bin_name}`.\nSearched:\n{searched_list}\n\
         Build it first with:\n  cargo build --locked --release -p gpui-html-script-host -p html-gallery --features html-gallery/script-client\n\
         or specify `--host <path-to-exe>`."
    ))
}

fn query_cargo_target_directory() -> Option<PathBuf> {
    let output = Command::new("cargo")
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let dir = val.get("target_directory")?.as_str()?;
    Some(PathBuf::from(dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_missing_host_returns_clear_error() {
        let missing = PathBuf::from(r"E:\definitely-does-not-exist-html-gallery.exe");
        let err = resolve_host_binary(Some(&missing)).expect_err("missing host must error");
        let msg = err.to_string();
        assert!(msg.contains("--host"), "unexpected error: {msg}");
    }
}
