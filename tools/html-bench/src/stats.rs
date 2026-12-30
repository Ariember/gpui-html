//! Statistical computations, per-run / per-group aggregations, and Round-1 acceptance gates.
//!
//! Formulas follow `docs/verification/windows-benchmark.md`:
//! - `C0`   = median of `C(t)` in the baseline idle window
//! - `Δ1`   = median of `C(t)` in the single-page settled window − `C0`
//! - `Δ6`   = median of `C(t)` in the six-tab settled window − `C0` (plus separate warm window)
//! - `增量` = `(Δ6 − Δ1) / 5`
//! - `峰值` = `max(C(t)) − C0`
//! - `P95`  = nearest-rank 95th percentile (`ceil(0.95 * N) - 1`), Warm and Cold strictly separate
//! - `CPU`  = single logical core = 100%, alongside whole-machine %
//! - `回收` = median post-close commit of rounds 6–10 minus median of rounds 2–5 (`<= 16 MiB`)

use crate::protocol::TargetTabState;
use crate::sampler::{ProcessKey, SampleRecord, UnattributedProcess};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Decimal megabyte (`1,000,000` bytes) used for the `Δ1` requirement threshold.
pub const BYTES_PER_DECIMAL_MB: f64 = 1_000_000.0;
/// Binary mebibyte (`1,048,576` bytes) used for all other engineering budgets.
pub const BYTES_PER_MIB: f64 = 1_048_576.0;

// Round-1 pass thresholds from `docs/verification/windows-benchmark.md` §4.
pub const THRESHOLD_DELTA1_TARGET_BYTES: i64 = 50_000_000;
pub const THRESHOLD_DELTA1_LIMIT_BYTES: i64 = 100_000_000;
pub const THRESHOLD_DELTA6_1080P_BYTES: i64 = 200 * 1_048_576;
pub const THRESHOLD_DELTA6_4K_BYTES: i64 = 300 * 1_048_576;
pub const THRESHOLD_WARM_SWITCH_P95_MS: f64 = 100.0;
pub const THRESHOLD_COLD_SWITCH_P95_MS: f64 = 500.0;
pub const THRESHOLD_RECLAIM_DRIFT_BYTES: i64 = 16 * 1_048_576;
pub const THRESHOLD_SCRIPT_CLEANUP_MS: f64 = 2_000.0;

/// Exact median of `f64` values (filtering non-finite numbers). Returns `None` if empty.
pub fn median_f64(values: &[f64]) -> Option<f64> {
    let mut sorted: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if sorted.is_empty() {
        return None;
    }
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len();
    if n & 1 == 1 {
        Some(sorted[n / 2])
    } else {
        Some((sorted[n / 2 - 1] + sorted[n / 2]) / 2.0)
    }
}

/// Exact median of `u64` values (rounded half-up when even count). Returns `None` if empty.
pub fn median_u64(values: &[u64]) -> Option<u64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let n = sorted.len();
    if n & 1 == 1 {
        Some(sorted[n / 2])
    } else {
        let a = sorted[n / 2 - 1] as u128;
        let b = sorted[n / 2] as u128;
        Some(((a + b) / 2) as u64)
    }
}

/// Exact median of `i64` values. Returns `None` if empty.
pub fn median_i64(values: &[i64]) -> Option<i64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let n = sorted.len();
    if n & 1 == 1 {
        Some(sorted[n / 2])
    } else {
        let a = sorted[n / 2 - 1] as i128;
        let b = sorted[n / 2] as i128;
        Some(((a + b) / 2) as i64)
    }
}

/// Nearest-rank percentile `p_num / p_den` (e.g., `95 / 100` for P95) over finite values.
///
/// Exact formula: `rank = ceil(n * p_num / p_den)`, 0-based index `= (rank - 1).clamp(0, n - 1)`.
pub fn nearest_rank_percentile(values: &[f64], p_num: usize, p_den: usize) -> Option<f64> {
    if p_den == 0 {
        return None;
    }
    let mut sorted: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if sorted.is_empty() {
        return None;
    }
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len();
    let rank = (n * p_num).div_ceil(p_den).max(1);
    let idx = (rank - 1).min(n - 1);
    Some(sorted[idx])
}

/// Nearest-rank 95th percentile (`P95`).
pub fn nearest_rank_p95(values: &[f64]) -> Option<f64> {
    nearest_rank_percentile(values, 95, 100)
}

/// Computes CPU utilization `(single_logical_core_pct, whole_machine_pct)` from a CPU time delta
/// (in 100-nanosecond ticks) and wall-clock elapsed milliseconds.
pub fn compute_cpu_percentages(
    delta_cpu_100ns: u64,
    wall_ms: u64,
    logical_cores: u32,
) -> Option<(f64, f64)> {
    if wall_ms == 0 {
        return None;
    }
    let cpu_secs = delta_cpu_100ns as f64 * 1e-7;
    let wall_secs = wall_ms as f64 / 1_000.0;
    let single_core_pct = (cpu_secs / wall_secs) * 100.0;
    let machine_pct = single_core_pct / (logical_cores.max(1) as f64);
    Some((single_core_pct, machine_pct))
}

/// Computes signed `a - b` in bytes safely.
pub fn signed_delta(a: u64, b: u64) -> i64 {
    let diff = (a as i128) - (b as i128);
    diff.clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

/// Converts bytes to binary MiB.
pub fn bytes_to_mib(bytes: i64) -> f64 {
    bytes as f64 / BYTES_PER_MIB
}

/// Converts unsigned bytes to binary MiB.
pub fn u64_to_mib(bytes: u64) -> f64 {
    bytes as f64 / BYTES_PER_MIB
}

/// Converts bytes to decimal MB.
pub fn bytes_to_decimal_mb(bytes: i64) -> f64 {
    bytes as f64 / BYTES_PER_DECIMAL_MB
}

/// Distribution summary across signed integer byte values (e.g., per-run deltas).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SummaryI64 {
    pub count: usize,
    pub min: Option<i64>,
    pub median: Option<i64>,
    pub worst: Option<i64>,
    pub raw: Vec<i64>,
}

impl SummaryI64 {
    pub fn from_values(raw: Vec<i64>) -> Self {
        let count = raw.len();
        let min = raw.iter().copied().min();
        let worst = raw.iter().copied().max();
        let median = median_i64(&raw);
        Self {
            count,
            min,
            median,
            worst,
            raw,
        }
    }
}

/// Distribution summary across unsigned integer byte values.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SummaryU64 {
    pub count: usize,
    pub min: Option<u64>,
    pub median: Option<u64>,
    pub worst: Option<u64>,
    pub raw: Vec<u64>,
}

impl SummaryU64 {
    pub fn from_values(raw: Vec<u64>) -> Self {
        let count = raw.len();
        let min = raw.iter().copied().min();
        let worst = raw.iter().copied().max();
        let median = median_u64(&raw);
        Self {
            count,
            min,
            median,
            worst,
            raw,
        }
    }
}

/// Distribution summary across floating-point metrics (latencies in ms, CPU %, etc.).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SummaryF64 {
    pub count: usize,
    pub min: Option<f64>,
    pub median: Option<f64>,
    pub p95: Option<f64>,
    pub worst: Option<f64>,
    pub raw: Vec<f64>,
}

impl SummaryF64 {
    pub fn from_values(values: Vec<f64>) -> Self {
        let raw: Vec<f64> = values.into_iter().filter(|v| v.is_finite()).collect();
        let count = raw.len();
        let min = raw.iter().copied().reduce(f64::min);
        let worst = raw.iter().copied().reduce(f64::max);
        let median = median_f64(&raw);
        let p95 = nearest_rank_p95(&raw);
        Self {
            count,
            min,
            median,
            p95,
            worst,
            raw,
        }
    }
}

/// Single switch/open latency event written to `switches.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwitchEvent {
    pub run_mode: String,
    pub group: String,
    pub scenario: String,
    pub run: usize,
    pub phase: String,
    pub step: usize,
    pub target_tab: usize,
    pub pre_state: TargetTabState,
    pub pre_state_raw: Option<String>,
    /// Host-reported monotonic render/paint latency (`elapsed_ms`).
    pub host_elapsed_ms: Option<f64>,
    /// External wall-clock roundtrip latency in ms.
    pub wall_elapsed_ms: f64,
    /// Canonical latency used for P95 (`host_elapsed_ms` if provided, otherwise `wall_elapsed_ms`).
    pub effective_ms: f64,
    pub is_fast: bool,
    pub error: Option<String>,
}

/// Per-page open telemetry collected sequentially when opening tabs 01–06.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageOpenStep {
    pub page_index: usize,
    pub pre_state: TargetTabState,
    pub effective_ms: f64,
    pub commit_bytes: Option<u64>,
    pub delta_from_c0_bytes: Option<i64>,
    pub active_docs: usize,
    pub warm_docs: usize,
    pub cold_tabs: usize,
}

/// Result of the settled idle zero-overhead check (30s in formal mode).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdleZeroCheck {
    pub duration_ms: u64,
    pub delta_frames: u64,
    pub delta_layouts: u64,
    pub delta_paints: u64,
    pub delta_full_viewport_readbacks: u64,
    pub idle_cpu_single_core_pct: Option<f64>,
    pub idle_cpu_machine_pct: Option<f64>,
    pub passed: bool,
}

/// Result of one Group-D interactive lifecycle cycle (authorize -> click/input -> pause -> resume -> stop).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InteractiveCycleResult {
    pub cycle: usize,
    pub cold_start_ms: Option<f64>,
    pub running_helper_commit_bytes: Option<u64>,
    pub stop_cleanup_ms: Option<f64>,
    pub post_stop_js_runtimes: usize,
    pub post_stop_helper_host: usize,
    pub post_stop_helper_os: usize,
    pub error: Option<String>,
}

/// Result of the Group-D forced helper termination and manual retry fault-recovery test.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HelperKillRecoveryResult {
    pub attempted: bool,
    pub killed_helper_pid: Option<u32>,
    pub host_survived: bool,
    pub recovered_to_static: bool,
    pub manual_retry_succeeded: bool,
    pub final_cleanup_zero: bool,
    pub detail: String,
}

/// Result of one close-all / reopen reclaim round (Step 5).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReclaimRoundResult {
    pub round: usize,
    pub post_close_commit_bytes: Option<u64>,
    pub post_close_delta_from_c0_bytes: Option<i64>,
    pub post_close_working_set_bytes: Option<u64>,
    pub active_docs: usize,
    pub warm_docs: usize,
    pub cold_tabs: usize,
    pub pending_scenes: usize,
    pub js_runtimes: usize,
    pub helper_processes_host: usize,
    pub helper_processes_os: usize,
    pub decoded_live_bytes: Option<u64>,
    pub scene_live_bytes: Option<u64>,
}

/// Physical client area reported by the component, independent of desktop resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preview {
    pub physical_px: [u32; 2],
    pub scale_milli: u32,
}

impl Preview {
    pub const MAIN: Self = Self {
        physical_px: [1920, 1080],
        scale_milli: 1000,
    };
    pub const STRESS: Self = Self {
        physical_px: [3840, 2160],
        scale_milli: 2000,
    };

    /// An absent viewport is normal before opening pages and after close-all.
    /// Never infer the DPI from a cached snapshot or the size of the monitor.
    pub fn measure(samples: &[SampleRecord]) -> Option<Self> {
        let mut measured = None;
        for s in samples
            .iter()
            .filter(|s| s.host_metrics_fresh && s.snapshot.active_docs > 0)
        {
            let current = Self {
                physical_px: s.snapshot.viewport_physical_px?,
                scale_milli: s.snapshot.device_scale_milli?,
            };
            if measured.is_some_and(|previous| previous != current) {
                return None;
            }
            measured = Some(current);
        }
        measured
    }

    pub fn common<'a>(mut runs: impl Iterator<Item = &'a RunSummary>) -> Option<Self> {
        let first = runs.next()?.preview?;
        runs.all(|r| r.preview == Some(first)).then_some(first)
    }
}

impl std::fmt::Display for Preview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [w, h] = self.physical_px;
        write!(f, "{w}×{h} @ {}% DPI", f64::from(self.scale_milli) / 10.)
    }
}

/// Complete telemetry and computed metrics for a single independent run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunSummary {
    pub run_mode: String,
    pub group: String,
    pub scenario: String,
    pub run: usize,
    pub retain_all: bool,
    pub interactive_flag: bool,
    pub valid: bool,
    pub failure_reason: Option<String>,
    pub total_duration_ms: u64,
    pub sample_count: usize,
    pub preview: Option<Preview>,
    pub image_scroll_duration_ms: Option<u64>,

    // Core memory formulas (PrivateUsage)
    pub c0_bytes: Option<u64>,
    pub delta1_bytes: Option<i64>,
    pub delta6_warm_bytes: Option<i64>,
    pub delta6_settled_bytes: Option<i64>,
    pub incremental_per_tab_bytes: Option<f64>,
    pub peak_commit_bytes: Option<u64>,
    pub peak_delta_bytes: Option<i64>,

    // Separate non-summable memory dimensions
    pub private_working_set_settled_bytes: Option<u64>,
    pub private_working_set_peak_bytes: Option<u64>,
    pub gpu_dedicated_settled_bytes: Option<u64>,
    pub gpu_dedicated_peak_bytes: Option<u64>,
    pub gpu_shared_settled_bytes: Option<u64>,
    pub gpu_shared_peak_bytes: Option<u64>,

    // CPU & idle checks
    pub run_cpu_single_core_pct: Option<f64>,
    pub run_cpu_machine_pct: Option<f64>,
    pub idle_check: Option<IdleZeroCheck>,

    // Runtime object & safety bounds
    pub max_pending_scenes: usize,
    pub max_full_viewport_readbacks: u64,
    pub static_helper_starts: u64,
    pub static_max_helper_processes_host: usize,
    pub static_max_helper_processes_os: usize,
    pub static_max_js_runtimes: usize,
    pub warm_phase_active_docs: Option<usize>,
    pub warm_phase_warm_docs: Option<usize>,
    pub warm_phase_cold_tabs: Option<usize>,
    pub settled_phase_active_docs: Option<usize>,
    pub settled_phase_warm_docs: Option<usize>,
    pub settled_phase_cold_tabs: Option<usize>,
    pub fast_switch_stale_dropped_delta: u64,

    // Step details
    pub page_open_steps: Vec<PageOpenStep>,
    pub switch_events: Vec<SwitchEvent>,
    pub interactive_cycles: Vec<InteractiveCycleResult>,
    pub helper_kill_recovery: Option<HelperKillRecoveryResult>,
    pub reclaim_rounds: Vec<ReclaimRoundResult>,
    /// Official 10-round reclaim drift: median(rounds 6..=10) - median(rounds 2..=5).
    /// Strictly `None` when fewer than 10 rounds were executed (e.g., `--quick`).
    pub reclaim_drift_6_10_vs_2_5_bytes: Option<i64>,
    /// Informational drift when `< 10` rounds (e.g., last round vs round 2 in `--quick`).
    pub reclaim_drift_short_bytes: Option<i64>,

    // Auditability
    pub assertion_failures: Vec<String>,
    #[serde(with = "process_list")]
    pub observed_processes: BTreeMap<ProcessKey, String>,
    pub unattributed_processes: Vec<UnattributedProcess>,
    pub notes: Vec<String>,
}

/// Computes `median(rounds 6..=10) - median(rounds 2..=5)` if all 10 rounds exist and have
/// measured post-close private commit bytes.
pub fn compute_reclaim_drift_6_10_vs_2_5(rounds: &[ReclaimRoundResult]) -> Option<i64> {
    if rounds.len() != 10
        || rounds.iter().enumerate().any(|(index, round)| {
            round.round != index + 1 || round.post_close_commit_bytes.is_none()
        })
    {
        return None;
    }
    let commits: Vec<_> = rounds
        .iter()
        .filter_map(|r| r.post_close_commit_bytes)
        .collect();
    let early_med = median_u64(&commits[1..5])?;
    let late_med = median_u64(&commits[5..10])?;
    Some(signed_delta(late_med, early_med))
}

/// Computes informational short-curve drift (`last - round_2`) for `< 10` rounds (`--quick`).
pub fn compute_reclaim_drift_short(rounds: &[ReclaimRoundResult]) -> Option<i64> {
    if rounds.len() < 3 || rounds.len() >= 10 {
        return None;
    }
    let r2 = rounds
        .iter()
        .find(|r| r.round == 2)
        .and_then(|r| r.post_close_commit_bytes)?;
    let last = rounds.last().and_then(|r| r.post_close_commit_bytes)?;
    Some(signed_delta(last, r2))
}

/// Gate evaluation outcome for a single Round-1 acceptance item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GateStatus {
    Pass,
    Fail,
    QuickOnly,
    NotApplicable,
    Unmeasured,
}

impl GateStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::QuickOnly => "NON-OFFICIAL (非正式成绩)",
            Self::NotApplicable => "N/A",
            Self::Unmeasured => "UNMEASURED (待测)",
        }
    }
}

/// Evaluation of one Round-1 acceptance criterion from `docs/verification/windows-benchmark.md` §4.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GateEvaluation {
    pub name: String,
    pub threshold: String,
    pub observed: String,
    pub status: GateStatus,
    pub note: String,
}

/// Cross-run aggregate metrics for one benchmark group (e.g., B, C, D, SixBlank, SixIdentical).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupSummary {
    pub group_code: String,
    pub group_label: String,
    pub scenario: String,
    pub retain_all: bool,
    pub interactive_flag: bool,
    pub total_runs: usize,
    pub valid_runs: usize,
    pub failed_runs: usize,

    pub c0: SummaryU64,
    pub delta1: SummaryI64,
    pub delta6_warm: SummaryI64,
    pub delta6_settled: SummaryI64,
    pub incremental_per_tab: SummaryF64,
    pub peak_delta: SummaryI64,
    pub private_working_set_settled: SummaryU64,
    pub private_working_set_peak: SummaryU64,
    pub gpu_dedicated_settled: SummaryU64,
    pub gpu_dedicated_peak: SummaryU64,
    pub gpu_shared_settled: SummaryU64,
    pub gpu_shared_peak: SummaryU64,

    // Pooled switch latencies across all valid runs (Warm and Cold strictly separate).
    pub warm_switch_ms: SummaryF64,
    pub cold_switch_ms: SummaryF64,
    pub active_switch_ms: SummaryF64,
    pub other_switch_ms: SummaryF64,

    // CPU & idle zero-overhead summary
    pub idle_cpu_single_core_pct: SummaryF64,
    pub idle_cpu_machine_pct: SummaryF64,
    pub run_cpu_single_core_pct: SummaryF64,
    pub run_cpu_machine_pct: SummaryF64,
    pub idle_zero_all_passed: Option<bool>,
    pub idle_max_delta_frames: Option<u64>,
    pub idle_max_delta_layouts: Option<u64>,
    pub idle_max_delta_readbacks: Option<u64>,

    // Reclaim & bounds
    pub reclaim_drift_6_10_vs_2_5: SummaryI64,
    pub reclaim_drift_short: SummaryI64,
    pub max_pending_scenes: usize,
    pub max_full_viewport_readbacks: u64,
    pub static_max_helper_starts: u64,
    pub static_max_helper_processes: usize,
    pub static_max_js_runtimes: usize,

    // Interactive D-group metrics
    pub helper_cold_start_ms: SummaryF64,
    pub helper_running_commit_bytes: SummaryU64,
    pub helper_stop_cleanup_ms: SummaryF64,
    pub helper_stop_all_zero: Option<bool>,

    pub assertion_failure_count: usize,
    pub unattributed_process_count: usize,
    pub gates: Vec<GateEvaluation>,
}

/// Aggregates all runs belonging to a single group and evaluates Round-1 gates honestly.
pub fn aggregate_group(
    group_code: &str,
    group_label: &str,
    scenario: &str,
    retain_all: bool,
    interactive_flag: bool,
    official_eligible: bool,
    runs: &[&RunSummary],
) -> GroupSummary {
    let total_runs = runs.len();
    let valid: Vec<&RunSummary> = runs.iter().copied().filter(|r| r.valid).collect();
    let valid_runs = valid.len();
    let failed_runs = total_runs.saturating_sub(valid_runs);

    let c0 = SummaryU64::from_values(valid.iter().filter_map(|r| r.c0_bytes).collect());
    let delta1 = SummaryI64::from_values(valid.iter().filter_map(|r| r.delta1_bytes).collect());
    let delta6_warm =
        SummaryI64::from_values(valid.iter().filter_map(|r| r.delta6_warm_bytes).collect());
    let delta6_settled = SummaryI64::from_values(
        valid
            .iter()
            .filter_map(|r| r.delta6_settled_bytes)
            .collect(),
    );
    let incremental_per_tab = SummaryF64::from_values(
        valid
            .iter()
            .filter_map(|r| r.incremental_per_tab_bytes)
            .collect(),
    );
    let peak_delta =
        SummaryI64::from_values(valid.iter().filter_map(|r| r.peak_delta_bytes).collect());
    let private_working_set_settled = SummaryU64::from_values(
        valid
            .iter()
            .filter_map(|r| r.private_working_set_settled_bytes)
            .collect(),
    );
    let private_working_set_peak = SummaryU64::from_values(
        valid
            .iter()
            .filter_map(|r| r.private_working_set_peak_bytes)
            .collect(),
    );
    let gpu_dedicated_settled = SummaryU64::from_values(
        valid
            .iter()
            .filter_map(|r| r.gpu_dedicated_settled_bytes)
            .collect(),
    );
    let gpu_dedicated_peak = SummaryU64::from_values(
        valid
            .iter()
            .filter_map(|r| r.gpu_dedicated_peak_bytes)
            .collect(),
    );
    let gpu_shared_settled = SummaryU64::from_values(
        valid
            .iter()
            .filter_map(|r| r.gpu_shared_settled_bytes)
            .collect(),
    );
    let gpu_shared_peak = SummaryU64::from_values(
        valid
            .iter()
            .filter_map(|r| r.gpu_shared_peak_bytes)
            .collect(),
    );

    let mut warm_ms = Vec::new();
    let mut cold_ms = Vec::new();
    let mut active_ms = Vec::new();
    let mut other_ms = Vec::new();
    for run in &valid {
        for ev in &run.switch_events {
            if ev.is_fast || ev.error.is_some() {
                continue;
            }
            match ev.pre_state {
                TargetTabState::Warm => warm_ms.push(ev.effective_ms),
                TargetTabState::Cold => cold_ms.push(ev.effective_ms),
                TargetTabState::Active => active_ms.push(ev.effective_ms),
                _ => other_ms.push(ev.effective_ms),
            }
        }
    }
    let warm_switch_ms = SummaryF64::from_values(warm_ms);
    let cold_switch_ms = SummaryF64::from_values(cold_ms);
    let active_switch_ms = SummaryF64::from_values(active_ms);
    let other_switch_ms = SummaryF64::from_values(other_ms);

    let idle_cpu_single_core_pct = SummaryF64::from_values(
        valid
            .iter()
            .filter_map(|r| r.idle_check.as_ref()?.idle_cpu_single_core_pct)
            .collect(),
    );
    let idle_cpu_machine_pct = SummaryF64::from_values(
        valid
            .iter()
            .filter_map(|r| r.idle_check.as_ref()?.idle_cpu_machine_pct)
            .collect(),
    );
    let run_cpu_single_core_pct = SummaryF64::from_values(
        valid
            .iter()
            .filter_map(|r| r.run_cpu_single_core_pct)
            .collect(),
    );
    let run_cpu_machine_pct =
        SummaryF64::from_values(valid.iter().filter_map(|r| r.run_cpu_machine_pct).collect());

    let idle_checks: Vec<&IdleZeroCheck> =
        valid.iter().filter_map(|r| r.idle_check.as_ref()).collect();
    let idle_zero_all_passed = if idle_checks.is_empty() {
        None
    } else {
        Some(idle_checks.iter().all(|c| c.passed))
    };
    let idle_max_delta_frames = idle_checks.iter().map(|c| c.delta_frames).max();
    let idle_max_delta_layouts = idle_checks.iter().map(|c| c.delta_layouts).max();
    let idle_max_delta_readbacks = idle_checks
        .iter()
        .map(|c| c.delta_full_viewport_readbacks)
        .max();

    let reclaim_drift_6_10_vs_2_5 = SummaryI64::from_values(
        valid
            .iter()
            .filter_map(|r| r.reclaim_drift_6_10_vs_2_5_bytes)
            .collect(),
    );
    let reclaim_drift_short = SummaryI64::from_values(
        valid
            .iter()
            .filter_map(|r| r.reclaim_drift_short_bytes)
            .collect(),
    );

    let max_pending_scenes = valid
        .iter()
        .map(|r| r.max_pending_scenes)
        .max()
        .unwrap_or(0);
    let max_full_viewport_readbacks = valid
        .iter()
        .map(|r| r.max_full_viewport_readbacks)
        .max()
        .unwrap_or(0);
    let static_max_helper_starts = valid
        .iter()
        .map(|r| r.static_helper_starts)
        .max()
        .unwrap_or(0);
    let static_max_helper_processes = valid
        .iter()
        .map(|r| {
            r.static_max_helper_processes_host
                .max(r.static_max_helper_processes_os)
        })
        .max()
        .unwrap_or(0);
    let static_max_js_runtimes = valid
        .iter()
        .map(|r| r.static_max_js_runtimes)
        .max()
        .unwrap_or(0);

    let mut cold_starts = Vec::new();
    let mut running_commits = Vec::new();
    let mut stop_cleanups = Vec::new();
    let mut stop_zeros = Vec::new();
    for run in &valid {
        for cyc in &run.interactive_cycles {
            if let Some(ms) = cyc.cold_start_ms {
                cold_starts.push(ms);
            }
            if let Some(bytes) = cyc.running_helper_commit_bytes {
                running_commits.push(bytes);
            }
            if let Some(ms) = cyc.stop_cleanup_ms {
                stop_cleanups.push(ms);
            }
            stop_zeros.push(
                cyc.error.is_none()
                    && cyc.post_stop_js_runtimes == 0
                    && cyc.post_stop_helper_host == 0
                    && cyc.post_stop_helper_os == 0
                    && cyc
                        .stop_cleanup_ms
                        .is_some_and(|ms| ms <= THRESHOLD_SCRIPT_CLEANUP_MS),
            );
        }
    }
    let helper_cold_start_ms = SummaryF64::from_values(cold_starts);
    let helper_running_commit_bytes = SummaryU64::from_values(running_commits);
    let helper_stop_cleanup_ms = SummaryF64::from_values(stop_cleanups);
    let helper_stop_all_zero = if stop_zeros.is_empty() {
        None
    } else {
        Some(stop_zeros.iter().all(|&ok| ok))
    };

    let assertion_failure_count = runs.iter().map(|r| r.assertion_failures.len()).sum();
    let unattributed_process_count = runs.iter().map(|r| r.unattributed_processes.len()).sum();

    let mut summary = GroupSummary {
        group_code: group_code.to_owned(),
        group_label: group_label.to_owned(),
        scenario: scenario.to_owned(),
        retain_all,
        interactive_flag,
        total_runs,
        valid_runs,
        failed_runs,
        c0,
        delta1,
        delta6_warm,
        delta6_settled,
        incremental_per_tab,
        peak_delta,
        private_working_set_settled,
        private_working_set_peak,
        gpu_dedicated_settled,
        gpu_dedicated_peak,
        gpu_shared_settled,
        gpu_shared_peak,
        warm_switch_ms,
        cold_switch_ms,
        active_switch_ms,
        other_switch_ms,
        idle_cpu_single_core_pct,
        idle_cpu_machine_pct,
        run_cpu_single_core_pct,
        run_cpu_machine_pct,
        idle_zero_all_passed,
        idle_max_delta_frames,
        idle_max_delta_layouts,
        idle_max_delta_readbacks,
        reclaim_drift_6_10_vs_2_5,
        reclaim_drift_short,
        max_pending_scenes,
        max_full_viewport_readbacks,
        static_max_helper_starts,
        static_max_helper_processes,
        static_max_js_runtimes,
        helper_cold_start_ms,
        helper_running_commit_bytes,
        helper_stop_cleanup_ms,
        helper_stop_all_zero,
        assertion_failure_count,
        unattributed_process_count,
        gates: Vec::new(),
    };
    summary.gates = evaluate_gates(
        &summary,
        official_eligible,
        Preview::common(valid.into_iter()),
    );
    summary
}

fn qualify_status(raw_pass: bool, official_eligible: bool) -> GateStatus {
    if !raw_pass {
        GateStatus::Fail
    } else if official_eligible {
        GateStatus::Pass
    } else {
        GateStatus::QuickOnly
    }
}

fn evaluate_gates(
    s: &GroupSummary,
    official_eligible: bool,
    preview: Option<Preview>,
) -> Vec<GateEvaluation> {
    let mut gates = Vec::new();

    // 1. Δ1 single-page static delta
    let d1_gate = match s.delta1.median {
        Some(med) => {
            let pass = med <= THRESHOLD_DELTA1_LIMIT_BYTES;
            let hit_target = med <= THRESHOLD_DELTA1_TARGET_BYTES;
            let note = if !pass {
                format!(
                    "超出上限 {:+.2} MB ({:+} B)",
                    bytes_to_decimal_mb(med - THRESHOLD_DELTA1_LIMIT_BYTES),
                    med - THRESHOLD_DELTA1_LIMIT_BYTES
                )
            } else if hit_target {
                "达成 <= 50 MB 理想目标".to_owned()
            } else {
                "低于 100 MB 上限，但高于 50 MB 理想目标".to_owned()
            };
            GateEvaluation {
                name: "01 单页静态增量 (Δ1)".to_owned(),
                threshold: "目标 <= 50 MB，上限 <= 100,000,000 B".to_owned(),
                observed: format!("{:.2} MB ({} B)", bytes_to_decimal_mb(med), med),
                status: qualify_status(pass, official_eligible),
                note,
            }
        }
        None => GateEvaluation {
            name: "01 单页静态增量 (Δ1)".to_owned(),
            threshold: "目标 <= 50 MB，上限 <= 100,000,000 B".to_owned(),
            observed: "待测".to_owned(),
            status: GateStatus::Unmeasured,
            note: "无有效 Δ1 样本".to_owned(),
        },
    };
    gates.push(d1_gate);

    // 2. Δ6 depends on the measured viewport, not the GPU mode or a command-line hint.
    let limit = match preview {
        Some(Preview::MAIN) => Some(("1080p", THRESHOLD_DELTA6_1080P_BYTES)),
        Some(Preview::STRESS) => Some(("4K", THRESHOLD_DELTA6_4K_BYTES)),
        _ => None,
    };
    let d6_gate = if s.group_code == "C" {
        match (s.delta6_settled.median, limit) {
            (Some(med), Some((label, threshold))) => {
                let pass = med <= threshold;
                let diff_mib = bytes_to_mib(med - threshold);
                GateEvaluation {
                    name: "六页静态日常策略稳定增量 (Δ6)".to_owned(),
                    threshold: format!("{label} <= {:.0} MiB", bytes_to_mib(threshold)),
                    observed: format!("{:.2} MiB ({} B)", bytes_to_mib(med), med),
                    status: qualify_status(pass, official_eligible),
                    note: if pass {
                        format!("距 {label} 上限 {:.2} MiB", -diff_mib)
                    } else {
                        format!("超出 {label} 门槛 +{diff_mib:.2} MiB")
                    },
                }
            }
            (measured, _) => GateEvaluation {
                name: "六页静态日常策略稳定增量 (Δ6)".to_owned(),
                threshold: "1080p <= 200 MiB (4K <= 300 MiB)".to_owned(),
                observed: measured.map_or_else(
                    || "待测".to_owned(),
                    |m| format!("{:.2} MiB", bytes_to_mib(m)),
                ),
                status: GateStatus::Unmeasured,
                note: "缺少指定物理预览区与 DPI 下的有效 Δ6 稳定窗口样本".to_owned(),
            },
        }
    } else {
        let obs = s
            .delta6_settled
            .median
            .map(|med| format!("{:.2} MiB ({} B)", bytes_to_mib(med), med))
            .unwrap_or_else(|| "待测".to_owned());
        GateEvaluation {
            name: "六标签稳定增量 Δ6 记录".to_owned(),
            threshold: "完整记录并独立对照，仅 C 组判定静态日常策略门槛".to_owned(),
            observed: obs,
            status: if s.delta6_settled.median.is_some() {
                if official_eligible {
                    GateStatus::Pass
                } else {
                    GateStatus::QuickOnly
                }
            } else {
                GateStatus::Unmeasured
            },
            note: "常驻、交互和控制组独立汇报".to_owned(),
        }
    };
    gates.push(d6_gate);

    // 3. Idle 30s zero overhead
    let idle_gate = match s.idle_zero_all_passed {
        Some(passed) => GateEvaluation {
            name: "空闲零开销（稳定期主动帧/无变化布局/全视口回读）".to_owned(),
            threshold: "30s 内 frames=0, layouts=0, readbacks=0".to_owned(),
            observed: format!(
                "max Δframes={}, Δlayouts={}, Δreadbacks={}",
                s.idle_max_delta_frames.unwrap_or(0),
                s.idle_max_delta_layouts.unwrap_or(0),
                s.idle_max_delta_readbacks.unwrap_or(0)
            ),
            status: qualify_status(passed, official_eligible),
            note: if passed {
                "空闲期零主动绘制与零像素回读".to_owned()
            } else {
                "检测到空闲期多余帧、布局或像素回读".to_owned()
            },
        },
        None => GateEvaluation {
            name: "空闲零开销（稳定期主动帧/无变化布局/全视口回读）".to_owned(),
            threshold: "30s 内 frames=0, layouts=0, readbacks=0".to_owned(),
            observed: "待测".to_owned(),
            status: GateStatus::Unmeasured,
            note: "未完成空闲稳定窗口采样".to_owned(),
        },
    };
    gates.push(idle_gate);

    // 4. Script on-demand & cleanup
    let static_clean = s.static_max_helper_starts == 0
        && s.static_max_helper_processes == 0
        && s.static_max_js_runtimes == 0;
    let script_gate = if s.interactive_flag {
        match s.helper_stop_all_zero {
            Some(stop_ok) => {
                let pass = static_clean && stop_ok;
                GateEvaluation {
                    name: "脚本按需与彻底清理".to_owned(),
                    threshold: "静态零 helper；交互停止后 <= 2000 ms 归 0".to_owned(),
                    observed: format!(
                        "静态 helper_starts={}, 停止最坏 {:.1} ms, 全部归零={}",
                        s.static_max_helper_starts,
                        s.helper_stop_cleanup_ms.worst.unwrap_or(f64::NAN),
                        stop_ok
                    ),
                    status: qualify_status(pass, official_eligible),
                    note: if pass {
                        "静态阶段零启动，交互停止后进程与运行时均归零".to_owned()
                    } else {
                        "静态泄露或停止后未在 2s 内彻底归零".to_owned()
                    },
                }
            }
            None => GateEvaluation {
                name: "脚本按需与彻底清理".to_owned(),
                threshold: "静态零 helper；交互停止后 <= 2000 ms 归 0".to_owned(),
                observed: "待测".to_owned(),
                status: GateStatus::Unmeasured,
                note: "缺少有效交互周期样本".to_owned(),
            },
        }
    } else {
        GateEvaluation {
            name: "静态路径脚本零开销隔离".to_owned(),
            threshold: "helper_starts=0, helper_processes=0, js_runtimes=0".to_owned(),
            observed: format!(
                "starts={}, procs={}, runtimes={}",
                s.static_max_helper_starts, s.static_max_helper_processes, s.static_max_js_runtimes
            ),
            status: qualify_status(static_clean && s.valid_runs > 0, official_eligible),
            note: if static_clean {
                "静态路径零 helper 与零 JS VM 创建".to_owned()
            } else {
                "静态路径意外创建了 helper 或 JS VM".to_owned()
            },
        }
    };
    gates.push(script_gate);

    // 5. Switch P95 (Warm & Cold separately)
    let warm_gate = match s.warm_switch_ms.p95 {
        Some(p95) => GateEvaluation {
            name: "导航切换响应（温存切回 P95）".to_owned(),
            threshold: "1080p P95 <= 100 ms".to_owned(),
            observed: format!("{p95:.2} ms (N={})", s.warm_switch_ms.count),
            status: qualify_status(p95 <= THRESHOLD_WARM_SWITCH_P95_MS, official_eligible),
            note: format!(
                "median={:.2} ms, max={:.2} ms",
                s.warm_switch_ms.median.unwrap_or(0.0),
                s.warm_switch_ms.worst.unwrap_or(0.0)
            ),
        },
        None => GateEvaluation {
            name: "导航切换响应（温存切回 P95）".to_owned(),
            threshold: "1080p P95 <= 100 ms".to_owned(),
            observed: "待测 (N=0)".to_owned(),
            status: GateStatus::Unmeasured,
            note: "无 Warm 态切回事件".to_owned(),
        },
    };

    let cold_gate = if s.retain_all {
        GateEvaluation {
            name: "导航切换响应（冷存重建 P95）".to_owned(),
            threshold: "1080p P95 <= 500 ms".to_owned(),
            observed: format!("N/A (--retain-all, N={})", s.cold_switch_ms.count),
            status: GateStatus::NotApplicable,
            note: "B 组常驻所有文档，不触发冷存淘汰".to_owned(),
        }
    } else {
        match s.cold_switch_ms.p95 {
            Some(p95) => GateEvaluation {
                name: "导航切换响应（冷存重建 P95）".to_owned(),
                threshold: "1080p P95 <= 500 ms".to_owned(),
                observed: format!("{p95:.2} ms (N={})", s.cold_switch_ms.count),
                status: qualify_status(p95 <= THRESHOLD_COLD_SWITCH_P95_MS, official_eligible),
                note: format!(
                    "median={:.2} ms, max={:.2} ms",
                    s.cold_switch_ms.median.unwrap_or(0.0),
                    s.cold_switch_ms.worst.unwrap_or(0.0)
                ),
            },
            None => GateEvaluation {
                name: "导航切换响应（冷存重建 P95）".to_owned(),
                threshold: "1080p P95 <= 500 ms".to_owned(),
                observed: "待测 (N=0)".to_owned(),
                status: GateStatus::Unmeasured,
                note: "无 Cold 态重建事件".to_owned(),
            },
        }
    };
    for mut gate in [warm_gate, cold_gate] {
        if preview != Some(Preview::MAIN) && gate.status != GateStatus::NotApplicable {
            gate.status = if preview == Some(Preview::STRESS) {
                GateStatus::NotApplicable
            } else {
                GateStatus::Unmeasured
            };
            gate.note = "仅在 1080p / 100% DPI 下判定响应门槛".to_owned();
        }
        gates.push(gate);
    }

    // 6. 10-round close reclaim drift
    let reclaim_gate = match s.reclaim_drift_6_10_vs_2_5.median {
        Some(drift) => {
            let pass = drift <= THRESHOLD_RECLAIM_DRIFT_BYTES;
            GateEvaluation {
                name: "多轮关闭回收（第 6–10 轮 vs 第 2–5 轮）".to_owned(),
                threshold: "增长 <= 16 MiB".to_owned(),
                observed: format!("{:+.2} MiB ({:+} B)", bytes_to_mib(drift), drift),
                status: qualify_status(pass, official_eligible),
                note: if pass {
                    "多轮关闭后私有提交稳定收敛".to_owned()
                } else {
                    format!(
                        "超出 16 MiB 门槛 {:+.2} MiB",
                        bytes_to_mib(drift - THRESHOLD_RECLAIM_DRIFT_BYTES)
                    )
                },
            }
        }
        None => GateEvaluation {
            name: "多轮关闭回收（第 6–10 轮 vs 第 2–5 轮）".to_owned(),
            threshold: "增长 <= 16 MiB (需 >= 10 轮)".to_owned(),
            observed: s
                .reclaim_drift_short
                .median
                .map(|d| format!("待测 (快速模式短曲线 {:+.2} MiB)", bytes_to_mib(d)))
                .unwrap_or_else(|| "待测".to_owned()),
            status: GateStatus::Unmeasured,
            note: "不足 10 轮关闭/重开循环，不能替代正式 10 轮回收门槛".to_owned(),
        },
    };
    gates.push(reclaim_gate);

    // 7. Bounded queues & zero full-viewport readbacks
    let bounds_pass = s.valid_runs > 0
        && s.max_pending_scenes <= 1
        && s.max_full_viewport_readbacks == 0
        && s.assertion_failure_count == 0;
    gates.push(GateEvaluation {
        name: "资源有界上界与零全视口回读".to_owned(),
        threshold: "pending_scenes <= 1, full_viewport_readbacks = 0, 断言失败 = 0".to_owned(),
        observed: format!(
            "max_pending_scenes={}, max_readbacks={}, assertion_failures={}",
            s.max_pending_scenes, s.max_full_viewport_readbacks, s.assertion_failure_count
        ),
        status: if s.valid_runs == 0 {
            GateStatus::Unmeasured
        } else {
            qualify_status(bounds_pass, official_eligible)
        },
        note: if bounds_pass {
            "覆盖槽上限与零像素回读全部满足".to_owned()
        } else {
            "存在待显示场景积压、全视口回读或生命周期断言失败".to_owned()
        },
    });

    gates
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank_p95_matches_exact_definition() {
        let one_to_hundred: Vec<f64> = (1..=100).map(|x| x as f64).collect();
        assert_eq!(nearest_rank_p95(&one_to_hundred), Some(95.0));

        let fifty: Vec<f64> = (1..=50).map(|x| x as f64).collect();
        // ceil(0.95 * 50) = 48 -> 48.0
        assert_eq!(nearest_rank_p95(&fifty), Some(48.0));

        let twenty: Vec<f64> = (1..=20).map(|x| x as f64).collect();
        // ceil(0.95 * 20) = 19 -> 19.0
        assert_eq!(nearest_rank_p95(&twenty), Some(19.0));

        assert_eq!(nearest_rank_p95(&[42.5]), Some(42.5));
        assert_eq!(nearest_rank_p95(&[]), None);
    }

    #[test]
    fn median_and_cpu_formulas_are_exact() {
        assert_eq!(median_u64(&[30, 10, 20]), Some(20));
        assert_eq!(median_u64(&[10, 20, 30, 40]), Some(25));
        assert_eq!(median_i64(&[-10, 30, 0, 20]), Some(10));
        assert_eq!(median_f64(&[4.0, 1.0, 2.0, 3.0]), Some(2.5));

        // 2.0 CPU seconds over 1000 ms wall on 8 logical cores = 200% single-core / 25% machine.
        let (single, machine) =
            compute_cpu_percentages(20_000_000, 1_000, 8).expect("non-zero wall");
        assert!((single - 200.0).abs() < 1e-6);
        assert!((machine - 25.0).abs() < 1e-6);
    }

    #[test]
    fn reclaim_drift_uses_rounds_6_to_10_vs_2_to_5_and_skips_round_1() {
        // Round 1 has huge warmup spike (500 MiB) that must be ignored.
        // Rounds 2..=5: 100, 102, 104, 106 MiB -> median = 103 MiB.
        // Rounds 6..=10: 108, 110, 112, 114, 116 MiB -> median = 112 MiB.
        // Drift = +9 MiB.
        let values_mib = [500, 100, 102, 104, 106, 108, 110, 112, 114, 116];
        let rounds: Vec<ReclaimRoundResult> = values_mib
            .iter()
            .enumerate()
            .map(|(i, &mib)| ReclaimRoundResult {
                round: i + 1,
                post_close_commit_bytes: Some(mib * 1_048_576),
                post_close_delta_from_c0_bytes: Some((mib as i64 - 80) * 1_048_576),
                post_close_working_set_bytes: None,
                active_docs: 0,
                warm_docs: 0,
                cold_tabs: 0,
                pending_scenes: 0,
                js_runtimes: 0,
                helper_processes_host: 0,
                helper_processes_os: 0,
                decoded_live_bytes: None,
                scene_live_bytes: None,
            })
            .collect();

        let drift = compute_reclaim_drift_6_10_vs_2_5(&rounds).expect("10 rounds present");
        assert_eq!(drift, 9 * 1_048_576);
        assert_eq!(compute_reclaim_drift_short(&rounds), None);

        // Fewer than 10 rounds must return None for the formal 6-10 vs 2-5 metric.
        assert_eq!(compute_reclaim_drift_6_10_vs_2_5(&rounds[..3]), None);
        let mut partial = rounds.clone();
        partial[2].post_close_commit_bytes = None;
        assert_eq!(compute_reclaim_drift_6_10_vs_2_5(&partial), None);
        let mut duplicate = rounds.clone();
        duplicate[8].round = 10;
        assert_eq!(compute_reclaim_drift_6_10_vs_2_5(&duplicate), None);
        assert_eq!(
            compute_reclaim_drift_short(&rounds[..3]),
            Some(2 * 1_048_576)
        );
    }
}

// JSON object keys cannot encode a PID plus a 64-bit process creation time.
// Store both fields as numbers in each entry and preserve map order.
mod process_list {
    use super::*;
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        map: &BTreeMap<ProcessKey, String>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        s.collect_seq(map.iter())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<BTreeMap<ProcessKey, String>, D::Error> {
        Ok(Vec::<(ProcessKey, String)>::deserialize(d)?
            .into_iter()
            .collect())
    }
    #[test]
    fn process_identity_survives_json_and_pid_reuse() {
        #[derive(Serialize, Deserialize)]
        struct Inventory(#[serde(with = "super::process_list")] BTreeMap<ProcessKey, String>);
        let original = Inventory(
            [1, 2]
                .into_iter()
                .map(|creation_time_100ns| {
                    (
                        ProcessKey {
                            pid: 100,
                            creation_time_100ns,
                        },
                        String::from("host"),
                    )
                })
                .collect(),
        );
        let data = serde_json::to_vec(&original).unwrap();
        assert_eq!(
            original.0,
            serde_json::from_slice::<Inventory>(&data).unwrap().0
        );
    }
}
