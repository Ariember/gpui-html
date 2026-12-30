//! Line-based stdin/stdout protocol between `html-bench` and `html-gallery --bench`.
//!
//! Each command is sent as a single plain-text line on stdin.
//! The host replies with a dedicated stdout line starting with `"HTMLBENCH "` followed by JSON:
//! `{"metrics": HtmlMetricsSnapshot, "error": null | "...", "state": "Cold"|"Warm"|"Active"|..., "elapsed_ms": 12.34}`.

use anyhow::{Context, Result, anyhow};
use gpui_html_protocol::HtmlMetricsSnapshot;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Exact line prefix emitted by the benchmark host for every command reply.
pub const REPLY_PREFIX: &str = "HTMLBENCH ";

/// Target tab lifecycle state reported by the host *before* executing a switch/open command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TargetTabState {
    Cold,
    Loading,
    Active,
    Warm,
    PausedScript,
    Closing,
    Unknown,
}

impl TargetTabState {
    /// Parses a host-reported state string case-insensitively.
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "cold" => Self::Cold,
            "loading" => Self::Loading,
            "active" => Self::Active,
            "warm" => Self::Warm,
            "pausedscript" | "paused_script" | "paused-script" => Self::PausedScript,
            "closing" => Self::Closing,
            _ => Self::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cold => "Cold",
            Self::Loading => "Loading",
            Self::Active => "Active",
            Self::Warm => "Warm",
            Self::PausedScript => "PausedScript",
            Self::Closing => "Closing",
            Self::Unknown => "Unknown",
        }
    }
}

impl fmt::Display for TargetTabState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Commands accepted by `html-gallery --bench` on stdin (one command per line).
#[derive(Debug, Clone, PartialEq)]
pub enum BenchCommand {
    /// `status` — query current metrics snapshot without altering page state.
    Status,
    /// `open <index>` — open tab by 1-based index and activate until painted.
    Open(usize),
    /// `switch <index>` — switch to tab by 1-based index and wait until painted.
    Switch(usize),
    /// `fast <index>` — request activation immediately without waiting for paint.
    Fast(usize),
    /// `scroll <delta_y>` — relative vertical scroll in CSS pixels (signed).
    Scroll(f32),
    /// `zoom <factor>` — set zoom factor (e.g. `1.25`).
    Zoom(f32),
    /// `theme` — toggle light/dark theme.
    Theme,
    /// `close-all` — close all tabs and wait until all are `Released`.
    CloseAll,
    /// `interactive` — grant script interactive authorization on the active page.
    Interactive,
    /// `click` — click `#inc` in the interactive benchmark page.
    Click,
    Promise,
    /// `input` — input Chinese text in the interactive benchmark page.
    Input,
    /// `stop` — stop/revoke the active interactive script session.
    Stop,
    /// `quit` — exit the host process cleanly.
    Quit,
}

impl BenchCommand {
    /// Formats the command as a single plain-text line (without trailing newline).
    pub fn to_wire_line(&self) -> String {
        match self {
            Self::Status => "status".to_owned(),
            Self::Open(index) => format!("open {index}"),
            Self::Switch(index) => format!("switch {index}"),
            Self::Fast(index) => format!("fast {index}"),
            Self::Scroll(delta_y) => {
                if delta_y.fract().abs() < f32::EPSILON {
                    format!("scroll {}", *delta_y as i64)
                } else {
                    format!("scroll {delta_y:.2}")
                }
            }
            Self::Zoom(factor) => format!("zoom {factor:.2}"),
            Self::Theme => "theme".to_owned(),
            Self::CloseAll => "close-all".to_owned(),
            Self::Interactive => "interactive".to_owned(),
            Self::Click => "click".to_owned(),
            Self::Promise => "click #trigger-promise".to_owned(),
            Self::Input => "input".to_owned(),
            Self::Stop => "stop".to_owned(),
            Self::Quit => "quit".to_owned(),
        }
    }
}

impl fmt::Display for BenchCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_wire_line())
    }
}

/// Parsed response from a single `HTMLBENCH {...}` stdout line.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchReply {
    pub metrics: Option<HtmlMetricsSnapshot>,
    pub error: Option<String>,
    pub state: Option<String>,
    pub elapsed_ms: Option<f64>,
}

impl BenchReply {
    /// Parses a stdout line if it starts with `HTMLBENCH `.
    ///
    /// Returns `Ok(None)` for unrelated stdout lines (e.g., GPU/driver logs) so callers can
    /// ignore noise while logging it separately. Returns `Err` if a line starts with
    /// `HTMLBENCH ` but contains invalid JSON or unexpected structure.
    pub fn parse_line(line: &str) -> Result<Option<Self>> {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let Some(payload) = trimmed.strip_prefix(REPLY_PREFIX) else {
            return Ok(None);
        };
        let value: serde_json::Value = serde_json::from_str(payload)
            .with_context(|| format!("invalid JSON after `{REPLY_PREFIX}`: {payload}"))?;
        let obj = value
            .as_object()
            .ok_or_else(|| anyhow!("HTMLBENCH reply payload must be a JSON object: {payload}"))?;

        let metrics = match obj.get("metrics").filter(|v| !v.is_null()) {
            Some(v) => Some(
                serde_json::from_value::<HtmlMetricsSnapshot>(v.clone()).with_context(|| {
                    format!("failed to decode `metrics` as HtmlMetricsSnapshot: {v}")
                })?,
            ),
            None => None,
        };

        let error = match obj.get("error") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(s)) => Some(s.clone()),
            Some(other) => Some(other.to_string()),
        };

        let state = match obj.get("state") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(s)) => Some(s.clone()),
            Some(other) => Some(other.to_string()),
        };

        let elapsed_ms = match obj.get("elapsed_ms") {
            None | Some(serde_json::Value::Null) => None,
            Some(v) => {
                let parsed = v
                    .as_f64()
                    .ok_or_else(|| anyhow!("HTMLBENCH `elapsed_ms` must be numeric: {v}"))?;
                if !parsed.is_finite() || parsed < 0.0 {
                    return Err(anyhow!(
                        "HTMLBENCH `elapsed_ms` must be finite and non-negative, got {parsed}"
                    ));
                }
                Some(parsed)
            }
        };

        Ok(Some(Self {
            metrics,
            error,
            state,
            elapsed_ms,
        }))
    }

    /// Returns the parsed pre-switch target state if present.
    pub fn parsed_state(&self) -> TargetTabState {
        self.state
            .as_deref()
            .map(TargetTabState::parse)
            .unwrap_or(TargetTabState::Unknown)
    }

    /// Returns `Ok(&HtmlMetricsSnapshot)` if present and `error` is `None`.
    pub fn require_ok_metrics(&self, cmd: &BenchCommand) -> Result<&HtmlMetricsSnapshot> {
        if let Some(err) = self.error.as_deref() {
            return Err(anyhow!("host returned error for `{cmd}`: {err}"));
        }
        self.metrics
            .as_ref()
            .ok_or_else(|| anyhow!("host reply for `{cmd}` omitted `metrics`"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_commands_match_bench_contract() {
        assert_eq!(BenchCommand::Status.to_wire_line(), "status");
        assert_eq!(BenchCommand::Open(1).to_wire_line(), "open 1");
        assert_eq!(BenchCommand::Switch(6).to_wire_line(), "switch 6");
        assert_eq!(BenchCommand::Fast(3).to_wire_line(), "fast 3");
        assert_eq!(BenchCommand::Scroll(120.0).to_wire_line(), "scroll 120");
        assert_eq!(BenchCommand::Scroll(-180.0).to_wire_line(), "scroll -180");
        assert_eq!(BenchCommand::Zoom(1.25).to_wire_line(), "zoom 1.25");
        assert_eq!(BenchCommand::Theme.to_wire_line(), "theme");
        assert_eq!(BenchCommand::CloseAll.to_wire_line(), "close-all");
        assert_eq!(BenchCommand::Interactive.to_wire_line(), "interactive");
        assert_eq!(BenchCommand::Click.to_wire_line(), "click");
        assert_eq!(
            BenchCommand::Promise.to_wire_line(),
            "click #trigger-promise"
        );
        assert_eq!(BenchCommand::Input.to_wire_line(), "input");
        assert_eq!(BenchCommand::Stop.to_wire_line(), "stop");
        assert_eq!(BenchCommand::Quit.to_wire_line(), "quit");
    }

    #[test]
    fn parses_valid_reply_and_ignores_noise_lines() {
        assert!(
            BenchReply::parse_line("wgpu adapter initialized\n")
                .expect("noise line should not error")
                .is_none()
        );

        let line = r#"HTMLBENCH {"metrics":{"scenario":"six-static","phase":"active","run":1,"sample_ms":1000,"host_private_commit_bytes":null,"helper_private_commit_bytes":null,"private_working_set_bytes":null,"gpu_dedicated_bytes":null,"gpu_shared_bytes":null,"active_docs":1,"warm_docs":1,"cold_tabs":4,"js_runtimes":0,"pending_scenes":0,"full_viewport_readbacks":0,"decoded_live_bytes":1024,"scene_live_bytes":2048,"stale_replies_dropped":2,"helper_processes":0,"helper_starts":0,"layouts":5,"frames":6,"paints":6},"error":null,"state":"Warm","elapsed_ms":14.75}"#;
        let reply = BenchReply::parse_line(&format!("{line}\r\n"))
            .expect("valid HTMLBENCH line should parse")
            .expect("prefix should match");
        assert_eq!(reply.error, None);
        assert_eq!(reply.parsed_state(), TargetTabState::Warm);
        assert_eq!(reply.elapsed_ms, Some(14.75));
        let metrics = reply
            .require_ok_metrics(&BenchCommand::Switch(2))
            .expect("metrics should be present");
        assert_eq!(metrics.active_docs, 1);
        assert_eq!(metrics.warm_docs, 1);
        assert_eq!(metrics.cold_tabs, 4);
        assert_eq!(metrics.stale_replies_dropped, 2);
        assert_eq!(metrics.decoded_live_bytes, Some(1024));
    }

    #[test]
    fn parses_error_reply_and_rejects_malformed_json() {
        let err_line = r#"HTMLBENCH {"metrics":null,"error":"ScriptUnavailable","state":"Cold","elapsed_ms":1.2}"#;
        let reply = BenchReply::parse_line(err_line)
            .expect("valid error JSON should parse")
            .expect("prefix should match");
        assert_eq!(reply.error.as_deref(), Some("ScriptUnavailable"));
        assert!(
            reply
                .require_ok_metrics(&BenchCommand::Interactive)
                .is_err()
        );

        assert!(BenchReply::parse_line("HTMLBENCH {not-json").is_err());
        assert!(
            BenchReply::parse_line(r#"HTMLBENCH {"metrics":null,"error":null,"elapsed_ms":-5.0}"#)
                .is_err()
        );
    }
}
