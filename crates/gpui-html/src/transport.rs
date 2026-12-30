//! The document worker owns this client. Only the pipe thread can block in read/write.
//! Timeout, disconnect and cancellation all reap the exact child process handle.
use HtmlError::{ProtocolMismatch, ScriptTimeout, ScriptUnavailable};
use gpui_html_protocol::{
    HtmlConfig, HtmlError, HtmlTheme, MAX_HTML, SceneHeader, SceneSnapshot, Viewport,
    ipc::{CHUNK, Envelope, Frame, Hello, Kind, Render, Rendered, ScriptEvent},
};
use std::{
    hash::{BuildHasher, RandomState},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, HtmlError>;
const WATCHDOG: Duration = Duration::from_secs(2);

fn helper_path() -> Result<PathBuf> {
    let app = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(|_| ScriptUnavailable)?;
    let dir = app.parent().ok_or(ScriptUnavailable)?;
    let candidate = dir.join(format!(
        "gpui-html-script-host{}",
        std::env::consts::EXE_SUFFIX
    ));
    let path = candidate.canonicalize().map_err(|_| ScriptUnavailable)?;
    if path != candidate || !path.is_absolute() || !path.is_file() {
        return Err(ScriptUnavailable);
    }
    Ok(path)
}

pub(crate) struct ScriptHost {
    child: Child,
    #[cfg(windows)]
    _job: std::os::windows::io::OwnedHandle,
    #[cfg(windows)]
    stopping: Arc<std::sync::atomic::AtomicBool>,
    tx: SyncSender<Frame>,
    rx: Receiver<Result<Frame>>,
    envelope: Envelope,
    shutdown: Duration,
    timer: Option<Instant>,
    ack: Option<u64>,
    text: Arc<str>,
    unsaved: bool,
    failed: bool,
    paused: bool,
}

impl ScriptHost {
    /// The caller has already consumed the one-shot grant for this exact source.
    pub fn start(
        html: &str,
        header: SceneHeader,
        view: &Viewport,
        theme: &HtmlTheme,
        config: &HtmlConfig,
    ) -> Result<Self> {
        if html.len() > MAX_HTML {
            return Err(HtmlError::ParseLimit("HTML > 2 MiB".into()));
        }
        config.validate()?;
        let js = &config.javascript;
        if js.activation != gpui_html_protocol::JS_ACTIVATION_EXPLICIT_TRUSTED_REVISION {
            return Err(HtmlError::ScriptDenied);
        }
        let hello = Hello {
            source_bytes: html.len(),
            runtime_bytes: js
                .runtime_mib
                .checked_mul(1024 * 1024)
                .ok_or(ProtocolMismatch)?,
            stack_bytes: js.stack_kib.checked_mul(1024).ok_or(ProtocolMismatch)?,
            viewport: *view,
            theme: theme.clone(),
        };
        let id = RandomState::new().hash_one(header).max(1);
        let envelope = Envelope {
            session: id,
            stamp: header.stamp,
            sequence: 1,
        };
        let first = Frame::json(envelope, Kind::Hello, &hello)?;
        let path = helper_path()?;
        let mut command = Command::new(&path);
        command
            .arg("--stdio")
            .current_dir(path.parent().ok_or(ScriptUnavailable)?)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
            if let Some(root) = std::env::var_os("SystemRoot") {
                command.env("SystemRoot", root);
            }
        }
        let mut child = command.spawn().map_err(|_| ScriptUnavailable)?;
        #[cfg(windows)]
        let job = bind_job(&child).inspect_err(|_| terminate(&mut child))?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let mut stdout = child.stdout.take().expect("piped stdout");
        let (tx, requests) = mpsc::sync_channel::<Frame>(1);
        let (replies, rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("html-script-pipe".into())
            .spawn(move || {
                for request in requests {
                    let stop = request.kind == Kind::Stop;
                    let result = request
                        .write_to(&mut stdin)
                        .and_then(|_| Frame::read_from(&mut stdout));
                    let broken = result.is_err();
                    if replies.send(result).is_err() || broken || stop {
                        break;
                    }
                }
            })
            .map_err(|_| {
                terminate(&mut child);
                ScriptUnavailable
            })?;
        let mut host = Self {
            child,
            #[cfg(windows)]
            _job: job,
            #[cfg(windows)]
            stopping: Arc::default(),
            tx,
            rx,
            envelope,
            shutdown: Duration::from_millis(js.shutdown_timeout_ms),
            timer: None,
            ack: None,
            text: Arc::from(""),
            unsaved: false,
            failed: false,
            paused: false,
        };
        let timeout = Duration::from_millis(js.handshake_timeout_ms);
        let started = Instant::now();
        host.call(first, Kind::Ack, timeout)?;
        for bytes in html.as_bytes().chunks(CHUNK) {
            let frame = Frame {
                envelope: host.envelope,
                kind: Kind::Source,
                payload: bytes.to_vec(),
            };
            host.call(frame, Kind::Ack, timeout.saturating_sub(started.elapsed()))?;
        }
        host.call(
            Frame::empty(host.envelope, Kind::Start),
            Kind::Ack,
            timeout.saturating_sub(started.elapsed()),
        )?;
        Ok(host)
    }

    /// Wake a sleeping document worker when an idle helper crashes. No polling,
    /// and the duplicated process handle cannot be redirected by PID reuse.
    #[cfg(windows)]
    pub fn on_exit(&self, callback: impl FnOnce() + Send + 'static) -> Result<()> {
        use std::os::windows::io::{AsHandle, AsRawHandle};
        use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};
        let child = self
            .child
            .as_handle()
            .try_clone_to_owned()
            .map_err(|_| ScriptUnavailable)?;
        let stopping = self.stopping.clone();
        thread::Builder::new()
            .name("html-script-exit".into())
            .spawn(move || {
                // SAFETY: the thread exclusively owns the duplicated process handle.
                let result = unsafe { WaitForSingleObject(child.as_raw_handle(), INFINITE) };
                if result == windows_sys::Win32::Foundation::WAIT_FAILED {
                    eprintln!("gpui-html: helper wait failed");
                }
                if !stopping.load(std::sync::atomic::Ordering::Acquire) {
                    callback();
                }
            })
            .map_err(|_| ScriptUnavailable)?;
        Ok(())
    }

    fn call(&mut self, frame: Frame, expect: Kind, timeout: Duration) -> Result<Frame> {
        if self.failed {
            return Err(ScriptUnavailable);
        }
        self.failed = true;
        self.tx.try_send(frame).map_err(|_| ScriptUnavailable)?;
        let reply = self.rx.recv_timeout(timeout).map_err(|e| match e {
            mpsc::RecvTimeoutError::Disconnected => ScriptUnavailable,
            mpsc::RecvTimeoutError::Timeout => ScriptTimeout,
        })??;
        if reply.envelope != self.envelope {
            return Err(ProtocolMismatch);
        }
        self.envelope.sequence = self
            .envelope
            .sequence
            .checked_add(1)
            .ok_or(ProtocolMismatch)?;
        if reply.kind == Kind::Error {
            let error = reply.decode::<HtmlError>()?;
            self.failed = error != HtmlError::StaleReply;
            return Err(error);
        }
        if reply.kind != expect {
            return Err(ProtocolMismatch);
        }
        self.failed = false;
        Ok(reply)
    }

    pub fn render(
        &mut self,
        header: SceneHeader,
        view: &Viewport,
        theme: &HtmlTheme,
        event: Option<ScriptEvent>,
        find: Option<(String, usize)>,
    ) -> Result<SceneSnapshot> {
        self.check_alive()?;
        let mut stamp = self.envelope.stamp;
        if header.stamp.layout < stamp.layout {
            return Err(HtmlError::StaleReply);
        }
        stamp.layout = header.stamp.layout;
        if stamp != header.stamp {
            return Err(HtmlError::StaleReply);
        }
        self.envelope.stamp = stamp;
        let edited = event
            .as_ref()
            .is_some_and(|e| matches!(e.kind.as_str(), "input" | "change"));
        let request = Render {
            header,
            viewport: *view,
            theme: theme.clone(),
            event,
            find,
            ack: self.ack,
        };
        let frame = Frame::json(self.envelope, Kind::Render, &request)?;
        let response = self.call(frame, Kind::Scene, WATCHDOG)?;
        self.failed = true;
        let Rendered {
            mut scene,
            text,
            next_ms,
        } = response.decode()?;
        if scene.header != header || !scene.text.is_empty() {
            return Err(ProtocolMismatch);
        }
        if let Some(delta) = text {
            self.text = delta.apply(&self.text)?;
        }
        scene.text = self.text.clone();
        validate_scene(&mut scene)?;
        self.ack = Some(response.envelope.sequence);
        self.unsaved |= edited;
        self.timer = match next_ms {
            None => None,
            Some(ms) => Some(
                Instant::now()
                    .checked_add(Duration::from_millis(ms))
                    .ok_or(ProtocolMismatch)?,
            ),
        };
        self.failed = false;
        Ok(scene)
    }

    pub fn pause(&mut self, paused: bool) -> Result<()> {
        if self.paused == paused {
            return self.check_alive();
        }
        let kind = if paused { Kind::Pause } else { Kind::Resume };
        self.call(Frame::empty(self.envelope, kind), Kind::Ack, WATCHDOG)?;
        self.timer = None;
        self.paused = paused;
        Ok(())
    }
    pub fn next_timer(&self) -> Option<Duration> {
        self.timer
            .map(|due| due.saturating_duration_since(Instant::now()))
    }
    pub fn has_unsaved_input(&self) -> bool {
        self.unsaved
    }
    pub fn check_alive(&mut self) -> Result<()> {
        if self.failed
            || self
                .child
                .try_wait()
                .map_err(|_| ScriptUnavailable)?
                .is_some()
        {
            self.failed = true;
            return Err(ScriptUnavailable);
        }
        Ok(())
    }
}

fn validate_scene(scene: &mut SceneSnapshot) -> Result<()> {
    if scene.doc_width < 0. || scene.doc_height < 0. {
        return Err(ProtocolMismatch);
    }
    // Validate against the reconstructed document text, and account for the
    // host allocations rather than trusting a size reported by the child.
    scene.estimated_bytes =
        gpui_html_engine::RecordingBackend::validate(scene).map_err(|_| ProtocolMismatch)?;
    Ok(())
}
fn terminate(child: &mut Child) {
    if !matches!(child.try_wait(), Ok(Some(_))) {
        // The child may have exited between try_wait and kill.
        if child.kill().is_err() && !matches!(child.try_wait(), Ok(Some(_))) {
            eprintln!("gpui-html: helper termination failed");
            return;
        }
    }
    if child.wait().is_err() {
        eprintln!("gpui-html: helper wait failed");
    }
}

impl Drop for ScriptHost {
    fn drop(&mut self) {
        #[cfg(windows)]
        self.stopping
            .store(true, std::sync::atomic::Ordering::Release);
        if !self.failed {
            let started = Instant::now();
            let stop = Frame::empty(self.envelope, Kind::Stop);
            if self.call(stop, Kind::Ack, self.shutdown).is_ok() {
                while started.elapsed() < self.shutdown {
                    match self.child.try_wait() {
                        Ok(Some(_)) => return,
                        Ok(None) => thread::sleep(Duration::from_millis(2)),
                        Err(_) => break,
                    }
                }
            }
            eprintln!("gpui-html: helper shutdown did not complete normally");
        }
        terminate(&mut self.child);
    }
}

// The job handle never leaves this process. If the host crashes during a call,
// Windows closes the last job handle and reaps its member automatically.
#[cfg(windows)]
fn bind_job(child: &Child) -> Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::*;
    // SAFETY: unnamed job with default security, unique owner for a successful
    // CreateJobObjectW, live child and job handles for both Win32 calls.
    unsafe {
        let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if raw.is_null() {
            return Err(ScriptUnavailable);
        }
        let job = OwnedHandle::from_raw_handle(raw);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        ) == 0
            || AssignProcessToJobObject(raw, child.as_raw_handle()) == 0
        {
            return Err(ScriptUnavailable);
        }
        Ok(job)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_html_protocol::DrawOp;
    #[test]
    fn inconsistent_scenes_never_reach_the_window() {
        let mut scene = SceneSnapshot::default();
        scene.ops.push(DrawOp::PopClip);
        assert_eq!(validate_scene(&mut scene), Err(ProtocolMismatch));
        scene.ops[0] = DrawOp::TextRun(0);
        assert_eq!(validate_scene(&mut scene), Err(ProtocolMismatch));
    }
}
