//! Process, memory, CPU, GPU, and machine environment sampling abstractions.
//!
//! Follows the measurement rules in `docs/verification/windows-benchmark.md`:
//! - Deduplicate processes by `(pid, creation_time_100ns)`.
//! - Exclude `html-bench` itself from all process totals.
//! - Include host + exclusive descendant processes (e.g., `gpui-html-script-host.exe`).
//! - Keep `PrivateUsage`, `PrivateWorkingSetSize`, `GPU Dedicated`, and `GPU Shared` strictly
//!   separate; never fabricate `0` when a counter is unmeasured (`None` -> JSON `null`).
//! - Track exited child processes so cumulative CPU time is never lost on helper exit, while
//!   immediately stopping memory accounting for exited children.

use anyhow::Result;
use gpui_html_protocol::HtmlMetricsSnapshot;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[cfg(windows)]
pub mod windows;

/// Unique OS-level process identity deduplicated across PID reuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ProcessKey {
    pub pid: u32,
    /// Windows `FILETIME` creation time in 100-nanosecond intervals since 1601-01-01 UTC.
    pub creation_time_100ns: u64,
}

/// Role of an included process within the benchmarked process tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProcessRole {
    Host,
    Helper,
    Child,
}

/// Per-process point-in-time OS telemetry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessSample {
    pub key: ProcessKey,
    pub parent_pid: u32,
    pub exe_name: String,
    pub image_path: Option<String>,
    pub role: ProcessRole,
    pub alive: bool,
    pub private_commit_bytes: Option<u64>,
    pub private_working_set_bytes: Option<u64>,
    pub working_set_bytes: Option<u64>,
    pub gpu_dedicated_bytes: Option<u64>,
    pub gpu_shared_bytes: Option<u64>,
    /// Cumulative kernel + user CPU time in 100ns units since process creation.
    pub total_cpu_100ns: u64,
}

/// Running host/helper-named process detected outside the owned process tree.
///
/// Reported explicitly in anomalies and the Markdown report rather than treated as zero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnattributedProcess {
    pub pid: u32,
    pub parent_pid: u32,
    pub exe_name: String,
    pub reason: String,
}

/// Point-in-time aggregated OS telemetry across the benchmarked process tree.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OsSample {
    /// Elapsed milliseconds since the benchmark run started (monotonic clock).
    pub elapsed_ms: u64,
    pub host_alive: bool,
    pub host_private_commit_bytes: Option<u64>,
    pub helper_private_commit_bytes: Option<u64>,
    /// `C(t)` = sum of `PrivateUsage` across all live included processes when every live process
    /// was sampled honestly; `None` if any live process could not be measured.
    pub total_private_commit_bytes: Option<u64>,
    pub private_working_set_bytes: Option<u64>,
    pub working_set_bytes: Option<u64>,
    pub gpu_dedicated_bytes: Option<u64>,
    pub gpu_shared_bytes: Option<u64>,
    /// Number of live child processes in the tree whose executable looks like a script helper.
    pub live_helper_processes: usize,
    /// Number of all live child processes in the tree (excluding the root host).
    pub live_child_processes: usize,
    /// Cumulative CPU time (kernel + user, 100ns units) across ALL processes ever included in this
    /// run (both currently alive and already exited).
    pub cumulative_cpu_100ns: u64,
    /// Detailed per-process breakdown for auditability and process-scope reporting.
    pub processes: Vec<ProcessSample>,
    /// Processes matching host/helper names that could not be attributed to our tree.
    pub unattributed: Vec<UnattributedProcess>,
    /// Diagnostic notes explaining any `None` metric (e.g., PDH unavailable on older OS).
    pub notes: Vec<String>,
}

/// Single raw JSONL sample emitted during a benchmark run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SampleRecord {
    pub run_mode: String,
    pub group: String,
    pub scenario: String,
    pub run: usize,
    pub phase: String,
    pub elapsed_ms: u64,
    /// Merged `HtmlMetricsSnapshot` with OS-measured byte metrics filled in honestly.
    pub snapshot: HtmlMetricsSnapshot,
    pub host_alive: bool,
    pub total_private_commit_bytes: Option<u64>,
    pub working_set_bytes: Option<u64>,
    pub live_helper_processes_os: usize,
    pub live_child_processes_os: usize,
    pub cumulative_cpu_100ns: u64,
    pub host_metrics_fresh: bool,
    pub process_count: usize,
    pub unattributed_count: usize,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub notes: Vec<String>,
}

impl SampleRecord {
    /// Combines an OS sample with the latest host-reported `HtmlMetricsSnapshot`.
    pub fn from_os_and_host(
        (run_mode, group, scenario, run): (&str, &str, &str, usize),
        phase: &str,
        os: &OsSample,
        host_snapshot: Option<&HtmlMetricsSnapshot>,
        host_metrics_fresh: bool,
    ) -> Self {
        let mut snapshot = host_snapshot
            .cloned()
            .unwrap_or_else(|| HtmlMetricsSnapshot::new(scenario, phase, run, os.elapsed_ms));
        snapshot.scenario = scenario.to_owned();
        snapshot.phase = phase.to_owned();
        snapshot.run = run;
        snapshot.sample_ms = os.elapsed_ms;
        snapshot.host_private_commit_bytes = os.host_private_commit_bytes;
        snapshot.helper_private_commit_bytes = os.helper_private_commit_bytes;
        snapshot.private_working_set_bytes = os.private_working_set_bytes;
        snapshot.gpu_dedicated_bytes = os.gpu_dedicated_bytes;
        snapshot.gpu_shared_bytes = os.gpu_shared_bytes;

        Self {
            run_mode: run_mode.to_owned(),
            group: group.to_owned(),
            scenario: scenario.to_owned(),
            run,
            phase: phase.to_owned(),
            elapsed_ms: os.elapsed_ms,
            snapshot,
            host_alive: os.host_alive,
            total_private_commit_bytes: os.total_private_commit_bytes,
            working_set_bytes: os.working_set_bytes,
            live_helper_processes_os: os.live_helper_processes,
            live_child_processes_os: os.live_child_processes,
            cumulative_cpu_100ns: os.cumulative_cpu_100ns,
            host_metrics_fresh,
            process_count: os.processes.len(),
            unattributed_count: os.unattributed.len(),
            notes: os.notes.clone(),
        }
    }
}

/// Hardware, OS, and build environment metadata recorded in Section 1 of the benchmark report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachineInfo {
    pub os_version: String,
    pub architecture: String,
    pub cpu_model: String,
    pub logical_cores: u32,
    pub total_ram_bytes: Option<u64>,
    pub gpu_info: String,
    pub rust_allocator: String,
    pub git_commit: String,
    pub build_inputs_clean: Option<bool>,
    pub host_sha256: Option<String>,
    pub script_host_sha256: Option<String>,
    pub host_binary_path: String,
    pub host_build_profile: String,
    pub script_host_present: bool,
    pub script_host_path: Option<String>,
    pub display_info: String,
    pub collected_at_utc: String,
}

impl Default for MachineInfo {
    fn default() -> Self {
        Self {
            os_version: "unknown".to_owned(),
            architecture: std::env::consts::ARCH.to_owned(),
            cpu_model: "unknown".to_owned(),
            logical_cores: std::thread::available_parallelism()
                .map(|n| n.get() as u32)
                .unwrap_or(1),
            total_ram_bytes: None,
            gpu_info: "unknown".to_owned(),
            rust_allocator: "system (default Rust allocator)".to_owned(),
            git_commit: "unknown".to_owned(),
            build_inputs_clean: None,
            host_sha256: None,
            script_host_sha256: None,
            host_binary_path: String::new(),
            host_build_profile: "unknown".to_owned(),
            script_host_present: false,
            script_host_path: None,
            display_info: "unknown".to_owned(),
            collected_at_utc: current_utc_timestamp(),
        }
    }
}

/// Process-tree sampler bound to a single spawned host root PID.
pub trait ProcessSampler {
    /// Captures an OS-level sample for the root host and its exclusive descendant tree.
    fn sample(&mut self, elapsed_ms: u64) -> Result<OsSample>;

    /// Returns PIDs of currently live script-helper descendant processes.
    fn live_helper_pids(&mut self) -> Vec<u32>;

    /// Force-terminates a specific child process PID (used for Group D fault-recovery test).
    fn force_kill_pid(&mut self, pid: u32) -> Result<()>;

    /// Returns every unique process `(ProcessKey -> exe_name)` ever observed in the tree.
    fn observed_processes(&self) -> BTreeMap<ProcessKey, String>;
}

/// Creates the platform-native `ProcessSampler` for a spawned host process PID.
pub fn create_sampler(host_pid: u32) -> Result<Box<dyn ProcessSampler>> {
    #[cfg(windows)]
    {
        Ok(Box::new(windows::WindowsProcessSampler::new(host_pid)?))
    }
    #[cfg(not(windows))]
    {
        let _ = host_pid;
        Err(anyhow::anyhow!(
            "html-bench process sampler is only implemented for Windows x64"
        ))
    }
}

/// Probes current machine environment metadata (OS, CPU, RAM, GPU, display, Git hash).
pub fn collect_machine_info(host_binary: &std::path::Path) -> MachineInfo {
    #[cfg(windows)]
    {
        windows::collect_machine_info(host_binary)
    }
    #[cfg(not(windows))]
    {
        MachineInfo {
            host_binary_path: host_binary.display().to_string(),
            host_build_profile: infer_build_profile(host_binary),
            ..MachineInfo::default()
        }
    }
}

/// Infers whether a host executable path came from a Release or Debug cargo build.
pub fn infer_build_profile(path: &std::path::Path) -> String {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    match lower.rsplit(['/', '\\']).nth(1) {
        Some("release") => "release",
        Some("debug") => "debug",
        _ => "custom (verify release optimization)",
    }
    .to_owned()
}

/// Classifies whether an executable name is the `gpui-html-script-host` helper.
pub fn is_helper_exe_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "gpui-html-script-host.exe" || lower == "gpui-html-script-host"
}

/// Classifies whether an executable name could belong to our benchmarked host or helper.
pub fn is_bench_related_exe_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    is_helper_exe_name(&lower) || lower == "html-gallery.exe" || lower == "html-gallery"
}

/// Formats current UTC timestamp as ISO-8601 (`YYYY-MM-DDTHH:MM:SSZ`) without extra crates.
pub fn current_utc_timestamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_unix_secs_utc(secs)
}

/// Converts Unix epoch seconds into an ISO-8601 UTC string using Howard Hinnant's civil algorithm.
pub fn format_unix_secs_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_known_unix_timestamps_correctly() {
        assert_eq!(format_unix_secs_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_unix_secs_utc(1_704_067_200), "2024-01-01T00:00:00Z");
        assert_eq!(format_unix_secs_utc(1_774_915_200), "2026-03-31T00:00:00Z");
    }

    #[test]
    fn classifies_exe_names_and_build_profiles() {
        assert!(is_helper_exe_name("gpui-html-script-host.exe"));
        assert!(is_helper_exe_name("GPUI-HTML-SCRIPT-HOST.EXE"));
        assert!(!is_helper_exe_name("html-gallery.exe"));
        assert!(is_bench_related_exe_name("html-gallery.exe"));

        assert_eq!(
            infer_build_profile(std::path::Path::new(
                r"E:\repo\target\release\html-gallery.exe"
            )),
            "release"
        );
        assert_eq!(
            infer_build_profile(std::path::Path::new(
                r"E:\repo\target\debug\html-gallery.exe"
            )),
            "debug"
        );
    }

    #[test]
    fn merges_os_and_host_metrics_honestly() {
        let os = OsSample {
            elapsed_ms: 12_500,
            host_alive: true,
            host_private_commit_bytes: Some(50_000_000),
            helper_private_commit_bytes: Some(12_000_000),
            total_private_commit_bytes: Some(62_000_000),
            private_working_set_bytes: Some(45_000_000),
            working_set_bytes: Some(55_000_000),
            gpu_dedicated_bytes: Some(8_000_000),
            gpu_shared_bytes: None,
            live_helper_processes: 1,
            live_child_processes: 1,
            cumulative_cpu_100ns: 4_500_000,
            processes: Vec::new(),
            unattributed: Vec::new(),
            notes: vec!["gpu shared unavailable".to_owned()],
        };
        let mut host = HtmlMetricsSnapshot::new("interactive-cycle", "running", 2, 12_000);
        host.active_docs = 1;
        host.js_runtimes = 1;
        host.helper_processes = 1;

        let rec = SampleRecord::from_os_and_host(
            ("formal", "D", "interactive-cycle", 2),
            "interactive_run",
            &os,
            Some(&host),
            true,
        );
        assert_eq!(rec.snapshot.host_private_commit_bytes, Some(50_000_000));
        assert_eq!(rec.snapshot.helper_private_commit_bytes, Some(12_000_000));
        assert_eq!(rec.snapshot.total_private_commit_bytes(), Some(62_000_000));
        assert_eq!(rec.snapshot.gpu_dedicated_bytes, Some(8_000_000));
        assert_eq!(rec.snapshot.gpu_shared_bytes, None);
        assert_eq!(rec.snapshot.active_docs, 1);
        assert_eq!(rec.snapshot.js_runtimes, 1);
    }
}
