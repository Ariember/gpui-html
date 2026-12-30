//! Stdin/stdout benchmark driver (`html-gallery --bench`) using an OS stdin thread,
//! `async-channel`, and `cx.spawn`. Uses short timers only while awaiting an active
//! command; stays completely idle between commands so background frames remain zero.

use crate::fixtures::load_page;
use crate::ui::GalleryView;
use gpui_html::{HtmlMetricsSnapshot, SemanticKind, TabId, TabState};
use gpui_kit::component::{ActiveTheme as _, Theme, ThemeMode};
use gpui_kit::{App, AsyncApp, WeakEntity};
use std::io::{BufRead, Write};
use std::time::{Duration, Instant};

const REPLY_PREFIX: &str = "HTMLBENCH ";
const DEFAULT_INPUT_TEXT: &str = "窗口验收测试";
const POLL_INTERVAL: Duration = Duration::from_millis(2);
const PAINT_TIMEOUT: Duration = Duration::from_secs(30);
const ACTION_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq)]
pub enum BenchCmd {
    Status,
    Split(bool),
    Open {
        tab: TabId,
        interactive: Option<bool>,
    },
    Switch(TabId),
    Fast(TabId),
    Scroll {
        dx: f32,
        dy: f32,
    },
    Zoom(f32),
    Theme(Option<bool>),
    CloseAll,
    Interactive(Option<TabId>),
    Click(String),
    Input {
        target: Option<String>,
        text: String,
    },
    Stop(Option<TabId>),
    Quit,
}

pub fn parse_command(line: &str) -> Result<BenchCmd, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err("empty benchmark command".to_owned());
    }

    let mut parts = trimmed.split_whitespace();
    let verb = parts
        .next()
        .ok_or_else(|| "missing benchmark command".to_owned())?
        .to_ascii_lowercase();

    match verb.as_str() {
        "split" => {
            let open = match parts.next() {
                Some("on") => true,
                Some("off") => false,
                _ => return Err("expected split on/off".into()),
            };
            ensure_no_extra(&mut parts, "split")?;
            Ok(BenchCmd::Split(open))
        }
        "status" => {
            ensure_no_extra(&mut parts, "status")?;
            Ok(BenchCmd::Status)
        }
        "open" => {
            let tab = parse_tab_id(parts.next(), "open")?;
            let mut interactive = None;
            for flag in parts {
                match flag {
                    "--interactive" => interactive = Some(true),
                    "--static" => interactive = Some(false),
                    other => return Err(format!("unknown `open` flag: {other}")),
                }
            }
            Ok(BenchCmd::Open { tab, interactive })
        }
        "switch" => {
            let tab = parse_tab_id(parts.next(), "switch")?;
            ensure_no_extra(&mut parts, "switch")?;
            Ok(BenchCmd::Switch(tab))
        }
        "fast" => {
            let tab = parse_tab_id(parts.next(), "fast")?;
            ensure_no_extra(&mut parts, "fast")?;
            Ok(BenchCmd::Fast(tab))
        }
        "scroll" => {
            let first = parse_finite_f32(parts.next(), "scroll delta")?;
            if let Some(second_raw) = parts.next() {
                let second = parse_finite_f32(Some(second_raw), "scroll dy")?;
                ensure_no_extra(&mut parts, "scroll")?;
                Ok(BenchCmd::Scroll {
                    dx: first,
                    dy: second,
                })
            } else {
                Ok(BenchCmd::Scroll { dx: 0.0, dy: first })
            }
        }
        "zoom" => {
            let ratio = parse_finite_f32(parts.next(), "zoom ratio")?;
            ensure_no_extra(&mut parts, "zoom")?;
            Ok(BenchCmd::Zoom(ratio))
        }
        "theme" => {
            let mode = match parts.next() {
                None => None,
                Some(arg) if arg.eq_ignore_ascii_case("dark") => Some(true),
                Some(arg) if arg.eq_ignore_ascii_case("light") => Some(false),
                Some(other) => return Err(format!("invalid theme argument: {other}")),
            };
            ensure_no_extra(&mut parts, "theme")?;
            Ok(BenchCmd::Theme(mode))
        }
        "close-all" => {
            ensure_no_extra(&mut parts, "close-all")?;
            Ok(BenchCmd::CloseAll)
        }
        "interactive" => {
            let tab = match parts.next() {
                None => None,
                Some(arg) => Some(parse_tab_id(Some(arg), "interactive")?),
            };
            ensure_no_extra(&mut parts, "interactive")?;
            Ok(BenchCmd::Interactive(tab))
        }
        "click" => {
            let id = match parts.next() {
                None => "inc".to_owned(),
                Some(raw) => raw.trim_start_matches('#').to_owned(),
            };
            if id.is_empty() {
                return Err("click target id cannot be empty".to_owned());
            }
            ensure_no_extra(&mut parts, "click")?;
            Ok(BenchCmd::Click(id))
        }
        "input" => {
            let rest = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, tail)| tail.trim())
                .unwrap_or("");
            if rest.is_empty() {
                Ok(BenchCmd::Input {
                    target: None,
                    text: DEFAULT_INPUT_TEXT.to_owned(),
                })
            } else if let Some((first, tail)) = rest.split_once(char::is_whitespace)
                && first.starts_with('#')
                && !tail.trim().is_empty()
            {
                Ok(BenchCmd::Input {
                    target: Some(first.trim_start_matches('#').to_owned()),
                    text: tail.trim().to_owned(),
                })
            } else {
                Ok(BenchCmd::Input {
                    target: None,
                    text: rest.to_owned(),
                })
            }
        }
        "stop" => {
            let tab = match parts.next() {
                None => None,
                Some(arg) => Some(parse_tab_id(Some(arg), "stop")?),
            };
            ensure_no_extra(&mut parts, "stop")?;
            Ok(BenchCmd::Stop(tab))
        }
        "quit" => {
            ensure_no_extra(&mut parts, "quit")?;
            Ok(BenchCmd::Quit)
        }
        other => Err(format!("unknown benchmark command: {other}")),
    }
}

fn parse_tab_id(raw: Option<&str>, cmd: &str) -> Result<TabId, String> {
    let raw = raw.ok_or_else(|| format!("`{cmd}` requires a tab number (1..=6)"))?;
    let id: TabId = raw
        .parse()
        .map_err(|_| format!("invalid tab number for `{cmd}`: {raw}"))?;
    if !(1..=6).contains(&id) {
        return Err(format!(
            "tab number out of range for `{cmd}`: {id} (expected 1..=6)"
        ));
    }
    Ok(id)
}

fn parse_finite_f32(raw: Option<&str>, label: &str) -> Result<f32, String> {
    let raw = raw.ok_or_else(|| format!("missing {label}"))?;
    let value: f32 = raw.parse().map_err(|_| format!("invalid {label}: {raw}"))?;
    if !value.is_finite() {
        return Err(format!("{label} must be finite, got {raw}"));
    }
    Ok(value)
}

fn ensure_no_extra<'a>(parts: &mut impl Iterator<Item = &'a str>, cmd: &str) -> Result<(), String> {
    if let Some(extra) = parts.next() {
        return Err(format!("unexpected extra argument for `{cmd}`: {extra}"));
    }
    Ok(())
}

/// Spawns a dedicated OS thread reading plain-text commands line-by-line from stdin.
pub fn start_stdin_reader() -> async_channel::Receiver<String> {
    let (tx, rx) = async_channel::unbounded();
    std::thread::Builder::new()
        .name("html-bench-stdin".into())
        .spawn(move || {
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                match line {
                    Ok(text) => {
                        let trimmed = text.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if tx.send_blocking(trimmed.to_owned()).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        })
        .expect("spawn html-bench stdin reader thread");
    rx
}

/// Emits one `HTMLBENCH {...}` JSON line and flushes stdout immediately.
pub fn emit_reply(
    metrics: Option<&HtmlMetricsSnapshot>,
    error: Option<&str>,
    state: Option<TabState>,
    elapsed_ms: f64,
) {
    let elapsed_ms = if elapsed_ms.is_finite() && elapsed_ms >= 0.0 {
        elapsed_ms
    } else {
        0.0
    };
    let state_name = state.map(|s| format!("{s:?}"));
    let payload = serde_json::json!({
        "metrics": metrics,
        "error": error,
        "state": state_name,
        "elapsed_ms": elapsed_ms,
    });
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{REPLY_PREFIX}{payload}");
    let _ = stdout.flush();
}

/// Runs the asynchronous benchmark command loop on GPUI's foreground executor.
pub fn spawn_bench_loop(
    view: WeakEntity<GalleryView>,
    rx: async_channel::Receiver<String>,
    cx: &mut App,
) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        while let Ok(line) = rx.recv().await {
            let started = Instant::now();
            let (metrics, error, state, should_quit) = match parse_command(&line) {
                Ok(cmd) => execute_command(&view, cmd, cx).await,
                Err(parse_err) => {
                    let (metrics, state) = snapshot_metrics_and_active_state(&view, cx);
                    (metrics, Some(parse_err), state, false)
                }
            };
            let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
            emit_reply(metrics.as_ref(), error.as_deref(), state, elapsed_ms);
            if should_quit {
                cx.update(|cx| cx.quit());
                return;
            }
        }
        cx.update(|cx| cx.quit());
    })
    .detach();
}

// Worker release can precede the frame that drops the old input handlers
// and their decoded pixels. The standalone benchmark owns the whole pool.
fn preview_released(m: &HtmlMetricsSnapshot) -> bool {
    m.active_docs == 0
        && m.warm_docs == 0
        && m.cold_tabs == 0
        && m.helper_processes == 0
        && m.js_runtimes == 0
        && m.pending_scenes == 0
        && m.decoded_live_bytes == Some(0)
        && m.scene_live_bytes == Some(0)
}

enum WaitStep {
    Done,
    Pending,
    Failed(String),
}

async fn wait_until(
    view: &WeakEntity<GalleryView>,
    timeout: Duration,
    cx: &mut AsyncApp,
    mut check: impl FnMut(&GalleryView, &App) -> WaitStep,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        let step = view
            .read_with(cx, |v, cx| check(v, cx))
            .map_err(|_| "gallery view was released".to_owned())?;
        match step {
            WaitStep::Done => return Ok(()),
            WaitStep::Failed(err) => return Err(err),
            WaitStep::Pending => {}
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out after {} ms", timeout.as_millis()));
        }
        cx.background_executor().timer(POLL_INTERVAL).await;
    }
}

fn snapshot_metrics(view: &WeakEntity<GalleryView>, cx: &AsyncApp) -> Option<HtmlMetricsSnapshot> {
    view.read_with(cx, |v, cx| v.metrics(cx)).ok()
}

fn snapshot_metrics_and_active_state(
    view: &WeakEntity<GalleryView>,
    cx: &AsyncApp,
) -> (Option<HtmlMetricsSnapshot>, Option<TabState>) {
    view.read_with(cx, |v, cx| {
        let metrics = v.metrics(cx);
        let state = v.active_tab().and_then(|tab| v.tab_state(tab, cx));
        (Some(metrics), state)
    })
    .unwrap_or((None, None))
}

async fn execute_command(
    view: &WeakEntity<GalleryView>,
    cmd: BenchCmd,
    cx: &mut AsyncApp,
) -> (
    Option<HtmlMetricsSnapshot>,
    Option<String>,
    Option<TabState>,
    bool,
) {
    match cmd {
        BenchCmd::Split(open) => {
            let mut result = view
                .update(cx, |v, cx| v.bench_split(open, cx))
                .map_err(|_| "gallery view unavailable".to_owned())
                .and_then(|r| r.map_err(|e| e.to_string()));
            if result.is_ok() && open {
                result = wait_until(view, PAINT_TIMEOUT, cx, |v, cx| {
                    if v.split_ready(cx) {
                        WaitStep::Done
                    } else {
                        WaitStep::Pending
                    }
                })
                .await;
                if let Err(e) = &mut result
                    && let Ok(detail) = view.read_with(cx, |v, cx| v.split_state(cx))
                {
                    e.push_str(&format!(" ({detail})"));
                }
            }
            let (metrics, state) = snapshot_metrics_and_active_state(view, cx);
            (metrics, result.err(), state, false)
        }
        BenchCmd::Status => {
            let (metrics, state) = snapshot_metrics_and_active_state(view, cx);
            let err = metrics
                .is_none()
                .then(|| "gallery view unavailable".to_owned());
            (metrics, err, state, false)
        }
        BenchCmd::Quit => {
            let (metrics, state) = snapshot_metrics_and_active_state(view, cx);
            (metrics, None, state, true)
        }
        BenchCmd::Open { tab, interactive } => {
            let prep = view.read_with(cx, |v, cx| {
                let prev_state = v.tab_state(tab, cx);
                let use_interactive_6 = interactive.unwrap_or(v.mode().interactive_6);
                let root = v.project_root().clone();
                (prev_state, use_interactive_6, root)
            });
            let Ok((prev_state, use_interactive_6, root)) = prep else {
                return (
                    None,
                    Some("gallery view unavailable".to_owned()),
                    None,
                    false,
                );
            };

            let loaded = match load_page(&root, tab, use_interactive_6) {
                Ok(page) => page,
                Err(err) => {
                    return (
                        snapshot_metrics(view, cx),
                        Some(err.to_string()),
                        prev_state,
                        false,
                    );
                }
            };

            let open_res = view
                .update(cx, |v, cx| v.bench_open_and_activate(loaded, cx))
                .map_err(|_| "gallery view unavailable".to_owned())
                .and_then(|res| res.map_err(|e| e.to_string()));
            if let Err(err) = open_res {
                return (snapshot_metrics(view, cx), Some(err), prev_state, false);
            }
            cx.refresh();

            let wait_res = wait_until(view, PAINT_TIMEOUT, cx, |v, cx| {
                if let Some(err) = v.tab_error(tab, cx) {
                    return WaitStep::Failed(err.to_string());
                }
                if v.is_painted(tab, cx) {
                    WaitStep::Done
                } else {
                    WaitStep::Pending
                }
            })
            .await;

            (
                snapshot_metrics(view, cx),
                wait_res.err(),
                prev_state,
                false,
            )
        }
        BenchCmd::Switch(tab) => {
            let prev_state = view
                .read_with(cx, |v, cx| v.tab_state(tab, cx))
                .ok()
                .flatten();
            let activate_res = view
                .update(cx, |v, cx| v.bench_activate(tab, cx))
                .map_err(|_| "gallery view unavailable".to_owned())
                .and_then(|res| res.map_err(|e| e.to_string()));
            if let Err(err) = activate_res {
                return (snapshot_metrics(view, cx), Some(err), prev_state, false);
            }
            cx.refresh();

            let wait_res = wait_until(view, PAINT_TIMEOUT, cx, |v, cx| {
                if let Some(err) = v.tab_error(tab, cx) {
                    return WaitStep::Failed(err.to_string());
                }
                if v.is_painted(tab, cx) {
                    WaitStep::Done
                } else {
                    WaitStep::Pending
                }
            })
            .await;

            (
                snapshot_metrics(view, cx),
                wait_res.err(),
                prev_state,
                false,
            )
        }
        BenchCmd::Fast(tab) => {
            let prev_state = view
                .read_with(cx, |v, cx| v.tab_state(tab, cx))
                .ok()
                .flatten();
            let activate_res = view
                .update(cx, |v, cx| v.bench_activate(tab, cx))
                .map_err(|_| "gallery view unavailable".to_owned())
                .and_then(|res| res.map_err(|e| e.to_string()));
            (
                snapshot_metrics(view, cx),
                activate_res.err(),
                prev_state,
                false,
            )
        }
        BenchCmd::Scroll { dx, dy } => {
            let info = view.update(cx, |v, cx| {
                let Some(tab) = v.active_tab() else {
                    return Err("no active tab to scroll".to_owned());
                };
                let prev_state = v.tab_state(tab, cx);
                let session = v.session().clone();
                let vp = session.read(cx).viewport(tab);
                let scene = session.read(cx).scene(tab);
                let (max_x, max_y) = match scene {
                    Some(s) => (
                        (s.doc_width - vp.width).max(0.0),
                        (s.doc_height - vp.height).max(0.0),
                    ),
                    None => (f32::MAX, f32::MAX),
                };
                let target_x = (vp.scroll_x + dx).clamp(0.0, max_x);
                let target_y = (vp.scroll_y + dy).clamp(0.0, max_y);
                v.clear_tab_diagnostic(tab);
                session.update(cx, |s, cx| s.scroll_to(tab, target_x, target_y, cx));
                let needs_wait = !session.read(cx).is_painted(tab);
                Ok((tab, prev_state, needs_wait))
            });
            let (tab, prev_state, needs_wait) = match info {
                Ok(Ok(val)) => val,
                Ok(Err(err)) => return (snapshot_metrics(view, cx), Some(err), None, false),
                Err(_) => {
                    return (
                        None,
                        Some("gallery view unavailable".to_owned()),
                        None,
                        false,
                    );
                }
            };
            let wait_err = if needs_wait {
                cx.refresh();
                wait_until(view, ACTION_TIMEOUT, cx, |v, cx| {
                    if let Some(err) = v.tab_error(tab, cx) {
                        return WaitStep::Failed(err.to_string());
                    }
                    if v.is_painted(tab, cx) {
                        WaitStep::Done
                    } else {
                        WaitStep::Pending
                    }
                })
                .await
                .err()
            } else {
                None
            };
            (snapshot_metrics(view, cx), wait_err, prev_state, false)
        }
        BenchCmd::Zoom(ratio) => {
            let info = view.update(cx, |v, cx| {
                let Some(tab) = v.active_tab() else {
                    return Err(("no active tab for zoom".to_owned(), None));
                };
                let prev_state = v.tab_state(tab, cx);
                v.clear_tab_diagnostic(tab);
                let session = v.session().clone();
                if let Err(err) = session.update(cx, |s, cx| s.set_zoom(tab, ratio, cx)) {
                    return Err((err.to_string(), prev_state));
                }
                let needs_wait = !session.read(cx).is_painted(tab);
                cx.notify();
                Ok((tab, prev_state, needs_wait))
            });
            let (tab, prev_state, needs_wait) = match info {
                Ok(Ok(val)) => val,
                Ok(Err((err, st))) => return (snapshot_metrics(view, cx), Some(err), st, false),
                Err(_) => {
                    return (
                        None,
                        Some("gallery view unavailable".to_owned()),
                        None,
                        false,
                    );
                }
            };
            let wait_err = if needs_wait {
                cx.refresh();
                wait_until(view, ACTION_TIMEOUT, cx, |v, cx| {
                    if let Some(err) = v.tab_error(tab, cx) {
                        return WaitStep::Failed(err.to_string());
                    }
                    if v.is_painted(tab, cx) {
                        WaitStep::Done
                    } else {
                        WaitStep::Pending
                    }
                })
                .await
                .err()
            } else {
                None
            };
            (snapshot_metrics(view, cx), wait_err, prev_state, false)
        }
        BenchCmd::Theme(explicit_dark) => {
            let info = view.read_with(cx, |v, cx| {
                let active = v.active_tab();
                let prev_state = active.and_then(|t| v.tab_state(t, cx));
                let prev_layout = active
                    .and_then(|t| v.session().read(cx).scene(t))
                    .map(|s| s.header.stamp.layout);
                let was_dark = cx.theme().is_dark();
                (active, prev_state, prev_layout, was_dark)
            });
            let Ok((active, prev_state, prev_layout, was_dark)) = info else {
                return (
                    None,
                    Some("gallery view unavailable".to_owned()),
                    None,
                    false,
                );
            };
            let next_dark = explicit_dark.unwrap_or(!was_dark);
            let next_mode = if next_dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            };
            cx.update(|cx| Theme::change(next_mode, None, cx));
            cx.refresh();

            let wait_err = if let Some(tab) = active
                && next_dark != was_dark
            {
                wait_until(view, ACTION_TIMEOUT, cx, |v, cx| {
                    if let Some(err) = v.tab_error(tab, cx) {
                        return WaitStep::Failed(err.to_string());
                    }
                    let layout_changed = v
                        .session()
                        .read(cx)
                        .scene(tab)
                        .is_some_and(|s| Some(s.header.stamp.layout) != prev_layout);
                    if layout_changed && v.is_painted(tab, cx) {
                        WaitStep::Done
                    } else {
                        WaitStep::Pending
                    }
                })
                .await
                .err()
            } else {
                None
            };
            (snapshot_metrics(view, cx), wait_err, prev_state, false)
        }
        BenchCmd::CloseAll => {
            let close_res = view.update(cx, |v, cx| {
                let prev_state = v.active_tab().and_then(|t| v.tab_state(t, cx));
                let err = v.bench_close_all(cx).err().map(|e| e.to_string());
                (prev_state, err)
            });
            let (prev_state, immediate_err) = match close_res {
                Ok(val) => val,
                Err(_) => {
                    return (
                        None,
                        Some("gallery view unavailable".to_owned()),
                        None,
                        false,
                    );
                }
            };
            if let Some(err) = immediate_err {
                return (snapshot_metrics(view, cx), Some(err), prev_state, false);
            }
            cx.refresh();

            let wait_res = wait_until(view, PAINT_TIMEOUT, cx, |v, cx| {
                let s = v.session().read(cx);
                let m = s.metrics();
                let all_closed = (1..=6).all(|id| s.state(id).is_none());
                if s.pending_releases() == 0 && all_closed && preview_released(&m) {
                    WaitStep::Done
                } else {
                    WaitStep::Pending
                }
            })
            .await;

            (
                snapshot_metrics(view, cx),
                wait_res.err(),
                prev_state,
                false,
            )
        }
        BenchCmd::Interactive(target_tab) => {
            let req = view.update(cx, |v, cx| {
                let Some(tab) = target_tab.or_else(|| v.active_tab()) else {
                    return Err(("no active tab for interactive mode".to_owned(), None));
                };
                let prev_state = v.tab_state(tab, cx);
                v.clear_tab_diagnostic(tab);
                let session = v.session().clone();
                let res = session.update(cx, |s, cx| {
                    let grant = s.grant(tab)?;
                    s.request_interactive(tab, grant, cx)
                });
                match res {
                    Ok(()) => {
                        cx.notify();
                        Ok((tab, prev_state))
                    }
                    Err(err) => Err((err.to_string(), prev_state)),
                }
            });
            let (tab, prev_state) = match req {
                Ok(Ok(val)) => val,
                Ok(Err((err, st))) => return (snapshot_metrics(view, cx), Some(err), st, false),
                Err(_) => {
                    return (
                        None,
                        Some("gallery view unavailable".to_owned()),
                        None,
                        false,
                    );
                }
            };
            cx.refresh();

            let wait_res = wait_until(view, PAINT_TIMEOUT, cx, |v, cx| {
                if let Some(err) = v.tab_error(tab, cx) {
                    return WaitStep::Failed(err.to_string());
                }
                let s = v.session().read(cx);
                if s.is_interactive(tab) && s.is_painted(tab) {
                    WaitStep::Done
                } else {
                    WaitStep::Pending
                }
            })
            .await;

            (
                snapshot_metrics(view, cx),
                wait_res.err(),
                prev_state,
                false,
            )
        }
        BenchCmd::Click(target_id) => {
            let req = view.update(cx, |v, cx| {
                let Some(tab) = v.active_tab() else {
                    return Err(("no active tab for click".to_owned(), None));
                };
                let prev_state = v.tab_state(tab, cx);
                let session = v.session().clone();
                let Some(scene) = session.read(cx).scene(tab) else {
                    return Err(("no rendered scene for active tab".to_owned(), prev_state));
                };
                let Some(hit) = scene.hits.iter().find(|h| h.id == target_id).cloned() else {
                    return Err((
                        format!("hit region `#{target_id}` not found in current scene"),
                        prev_state,
                    ));
                };
                let before_seq = scene.header.sequence;
                let interactive = session.read(cx).is_interactive(tab);
                v.clear_tab_diagnostic(tab);
                session.update(cx, |s, cx| s.click(tab, scene.header, hit, cx));
                Ok((tab, prev_state, before_seq, interactive))
            });
            let (tab, prev_state, before_seq, interactive) = match req {
                Ok(Ok(val)) => val,
                Ok(Err((err, st))) => return (snapshot_metrics(view, cx), Some(err), st, false),
                Err(_) => {
                    return (
                        None,
                        Some("gallery view unavailable".to_owned()),
                        None,
                        false,
                    );
                }
            };
            cx.refresh();

            let wait_err = if interactive {
                wait_until(view, ACTION_TIMEOUT, cx, |v, cx| {
                    if let Some(err) = v.tab_error(tab, cx) {
                        return WaitStep::Failed(err.to_string());
                    }
                    let s = v.session().read(cx);
                    let advanced = s
                        .scene(tab)
                        .is_some_and(|sc| sc.header.sequence > before_seq);
                    if advanced && s.is_painted(tab) {
                        WaitStep::Done
                    } else {
                        WaitStep::Pending
                    }
                })
                .await
                .err()
            } else {
                None
            };
            (snapshot_metrics(view, cx), wait_err, prev_state, false)
        }
        BenchCmd::Input { target, text } => {
            let req = view.update(cx, |v, cx| {
                let Some(tab) = v.active_tab() else {
                    return Err(("no active tab for input".to_owned(), None));
                };
                let prev_state = v.tab_state(tab, cx);
                let session = v.session().clone();
                let Some(scene) = session.read(cx).scene(tab) else {
                    return Err(("no rendered scene for active tab".to_owned(), prev_state));
                };
                let target_id = target.as_deref().unwrap_or("name");
                let hit = scene
                    .hits
                    .iter()
                    .find(|h| h.id == target_id)
                    .or_else(|| scene.hits.iter().find(|h| h.kind == SemanticKind::Input))
                    .cloned();
                let Some(hit) = hit else {
                    return Err((
                        format!("input hit region `#{target_id}` not found in current scene"),
                        prev_state,
                    ));
                };
                let before_seq = scene.header.sequence;
                let interactive = session.read(cx).is_interactive(tab);
                v.clear_tab_diagnostic(tab);
                session.update(cx, |s, cx| {
                    s.input(tab, hit.node, "input".to_owned(), text, cx);
                });
                Ok((tab, prev_state, before_seq, interactive))
            });
            let (tab, prev_state, before_seq, interactive) = match req {
                Ok(Ok(val)) => val,
                Ok(Err((err, st))) => return (snapshot_metrics(view, cx), Some(err), st, false),
                Err(_) => {
                    return (
                        None,
                        Some("gallery view unavailable".to_owned()),
                        None,
                        false,
                    );
                }
            };
            cx.refresh();

            let wait_err = if interactive {
                wait_until(view, ACTION_TIMEOUT, cx, |v, cx| {
                    if let Some(err) = v.tab_error(tab, cx) {
                        return WaitStep::Failed(err.to_string());
                    }
                    let s = v.session().read(cx);
                    let advanced = s
                        .scene(tab)
                        .is_some_and(|sc| sc.header.sequence > before_seq);
                    if advanced && s.is_painted(tab) {
                        WaitStep::Done
                    } else {
                        WaitStep::Pending
                    }
                })
                .await
                .err()
            } else {
                None
            };
            (snapshot_metrics(view, cx), wait_err, prev_state, false)
        }
        BenchCmd::Stop(target_tab) => {
            let req = view.update(cx, |v, cx| {
                let Some(tab) = target_tab.or_else(|| v.active_tab()) else {
                    return Err(("no active tab to stop".to_owned(), None));
                };
                let prev_state = v.tab_state(tab, cx);
                v.clear_tab_diagnostic(tab);
                let session = v.session().clone();
                if let Err(err) = session.update(cx, |s, cx| s.return_to_static(tab, cx)) {
                    return Err((err.to_string(), prev_state));
                }
                cx.notify();
                Ok((tab, prev_state))
            });
            let (tab, prev_state) = match req {
                Ok(Ok(val)) => val,
                Ok(Err((err, st))) => return (snapshot_metrics(view, cx), Some(err), st, false),
                Err(_) => {
                    return (
                        None,
                        Some("gallery view unavailable".to_owned()),
                        None,
                        false,
                    );
                }
            };
            cx.refresh();

            let wait_res = wait_until(view, ACTION_TIMEOUT, cx, |v, cx| {
                if let Some(err) = v.tab_error(tab, cx) {
                    return WaitStep::Failed(err.to_string());
                }
                let s = v.session().read(cx);
                let m = s.metrics();
                if !s.is_interactive(tab)
                    && m.js_runtimes == 0
                    && m.helper_processes == 0
                    && s.is_painted(tab)
                {
                    WaitStep::Done
                } else {
                    WaitStep::Pending
                }
            })
            .await;

            (
                snapshot_metrics(view, cx),
                wait_res.err(),
                prev_state,
                false,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_all_waits_for_the_last_frame_to_retire() {
        let mut m = super::HtmlMetricsSnapshot {
            scene_live_bytes: Some(0),
            ..Default::default()
        };
        assert!(!super::preview_released(&m));
        m.decoded_live_bytes = Some(196_608);
        assert!(!super::preview_released(&m));
        m.decoded_live_bytes = Some(0);
        assert!(super::preview_released(&m));
    }

    #[test]
    fn parses_all_documented_bench_commands() {
        assert_eq!(parse_command("status"), Ok(BenchCmd::Status));
        assert_eq!(
            parse_command("open 1"),
            Ok(BenchCmd::Open {
                tab: 1,
                interactive: None
            })
        );
        assert_eq!(
            parse_command("open 6 --interactive"),
            Ok(BenchCmd::Open {
                tab: 6,
                interactive: Some(true)
            })
        );
        assert_eq!(parse_command("switch 2"), Ok(BenchCmd::Switch(2)));
        assert_eq!(parse_command("fast 3"), Ok(BenchCmd::Fast(3)));
        assert_eq!(
            parse_command("scroll 120"),
            Ok(BenchCmd::Scroll { dx: 0.0, dy: 120.0 })
        );
        assert_eq!(
            parse_command("scroll -180.5"),
            Ok(BenchCmd::Scroll {
                dx: 0.0,
                dy: -180.5
            })
        );
        assert_eq!(parse_command("zoom 1.25"), Ok(BenchCmd::Zoom(1.25)));
        assert_eq!(parse_command("theme"), Ok(BenchCmd::Theme(None)));
        assert_eq!(parse_command("theme dark"), Ok(BenchCmd::Theme(Some(true))));
        assert_eq!(parse_command("close-all"), Ok(BenchCmd::CloseAll));
        assert_eq!(
            parse_command("interactive"),
            Ok(BenchCmd::Interactive(None))
        );
        assert_eq!(parse_command("click"), Ok(BenchCmd::Click("inc".into())));
        assert_eq!(
            parse_command("click #trigger-promise"),
            Ok(BenchCmd::Click("trigger-promise".into()))
        );
        assert_eq!(
            parse_command("input"),
            Ok(BenchCmd::Input {
                target: None,
                text: DEFAULT_INPUT_TEXT.into()
            })
        );
        assert_eq!(
            parse_command("input 中文测试输入"),
            Ok(BenchCmd::Input {
                target: None,
                text: "中文测试输入".into()
            })
        );
        assert_eq!(parse_command("stop"), Ok(BenchCmd::Stop(None)));
        assert_eq!(parse_command("quit"), Ok(BenchCmd::Quit));
    }

    #[test]
    fn rejects_out_of_range_and_malformed_commands() {
        assert!(parse_command("").is_err());
        assert!(parse_command("open 0").is_err());
        assert!(parse_command("open 7").is_err());
        assert!(parse_command("switch abc").is_err());
        assert!(parse_command("scroll NaN").is_err());
        assert!(parse_command("zoom inf").is_err());
        assert!(parse_command("unknown-cmd").is_err());
    }
}
