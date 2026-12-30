//! Standardized 6-step benchmark scenarios (Groups B, C, D, and control groups) with formal
//! and `--quick` execution profiles.

#[cfg(test)]
use crate::protocol::TargetTabState;
use crate::protocol::{BenchCommand, BenchReply};
use crate::runner::HostSession;
use crate::sampler::{OsSample, ProcessSampler, SampleRecord, UnattributedProcess};
use crate::stats::{
    HelperKillRecoveryResult, IdleZeroCheck, InteractiveCycleResult, PageOpenStep, Preview,
    ReclaimRoundResult, RunSummary, SwitchEvent, THRESHOLD_SCRIPT_CLEANUP_MS,
    compute_cpu_percentages, compute_reclaim_drift_6_10_vs_2_5, compute_reclaim_drift_short,
    median_u64, signed_delta,
};
use anyhow::{Result, anyhow};
use gpui_html_protocol::HtmlMetricsSnapshot;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

/// Formal vs quick verification mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunMode {
    Formal,
    Quick,
}

impl RunMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Formal => "formal",
            Self::Quick => "quick",
        }
    }
}

/// CLI `--scenario` selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScenarioSelector {
    /// `six-static` (Group C by default, or Group B when `--retain-all` is set).
    SixStatic,
    /// `interactive-cycle` (Group D: Group C base + page 06 QuickJS interactive lifecycle).
    InteractiveCycle,
    /// `six-blank` (Control group 1: 6 blank pages under `controls/six-blank`).
    SixBlank,
    /// `six-identical` (Control group 2: 6 identical pages with independent scroll targets).
    SixIdentical,
    /// `controls` (Interleaved `six-blank` + `six-identical`).
    Controls,
    /// `all` (Interleaved Groups B, C, and D).
    All,
}

impl ScenarioSelector {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "six-static" | "static" | "c" | "b" => Ok(Self::SixStatic),
            "interactive-cycle" | "interactive" | "d" => Ok(Self::InteractiveCycle),
            "six-blank" | "blank" => Ok(Self::SixBlank),
            "six-identical" | "identical" => Ok(Self::SixIdentical),
            "controls" => Ok(Self::Controls),
            "all" | "bcd" => Ok(Self::All),
            other => Err(anyhow!(
                "unknown --scenario `{other}`; expected one of: six-static, interactive-cycle, six-blank, six-identical, controls, all"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::SixStatic => "six-static",
            Self::InteractiveCycle => "interactive-cycle",
            Self::SixBlank => "six-blank",
            Self::SixIdentical => "six-identical",
            Self::Controls => "controls",
            Self::All => "all",
        }
    }
}

/// Concrete benchmark group executed in each scheduled run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BenchGroup {
    /// Group B: `gpui-html` with `--retain-all` (6 documents retained).
    GroupB,
    /// Group C: `gpui-html` daily strategy (1 active, 1 warm, rest cold).
    GroupC,
    /// Group D: Group C + interactive lifecycle on page 06 (`benchmark.html`).
    GroupD,
    /// Control group 1: 6 blank HTML pages.
    ControlSixBlank,
    /// Control group 2: 6 identical HTML instances with independent scroll positions.
    ControlSixIdentical,
}

impl BenchGroup {
    pub fn code(self) -> &'static str {
        match self {
            Self::GroupB => "B",
            Self::GroupC => "C",
            Self::GroupD => "D",
            Self::ControlSixBlank => "CTRL-BLANK",
            Self::ControlSixIdentical => "CTRL-IDENTICAL",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::GroupB => "B 六文档常驻（--retain-all）",
            Self::GroupC => "C 日常策略（一热一温冷存）",
            Self::GroupD => "D 单交互会话（含 06 页 QuickJS）",
            Self::ControlSixBlank => "控制组 1：six-blank（六份空白页）",
            Self::ControlSixIdentical => "控制组 2：six-identical（六份同页独立滚动）",
        }
    }

    pub fn scenario_name(self) -> &'static str {
        match self {
            Self::GroupB | Self::GroupC => "six-static",
            Self::GroupD => "interactive-cycle",
            Self::ControlSixBlank => "six-blank",
            Self::ControlSixIdentical => "six-identical",
        }
    }

    pub fn retain_all(self) -> bool {
        matches!(self, Self::GroupB)
    }

    pub fn interactive_flag(self) -> bool {
        matches!(self, Self::GroupD)
    }

    pub fn is_control(self) -> bool {
        matches!(self, Self::ControlSixBlank | Self::ControlSixIdentical)
    }

    /// Resolves the `--fixtures` directory passed to `html-gallery` for this group.
    pub fn resolve_fixtures_dir(self, base_fixtures: &Path) -> PathBuf {
        match self {
            Self::ControlSixBlank => base_fixtures.join("controls").join("six-blank"),
            Self::ControlSixIdentical => base_fixtures.join("controls").join("six-identical"),
            Self::GroupB | Self::GroupC | Self::GroupD => base_fixtures.to_path_buf(),
        }
    }
}

/// One scheduled run entry (group + 1-based run number within that group).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledRun {
    pub group: BenchGroup,
    pub run_index: usize,
    pub retain_all: bool,
    pub interactive: bool,
}

impl ScheduledRun {
    pub fn label(&self) -> String {
        format!("{}#{}", self.group.code(), self.run_index)
    }
}

/// Builds the interleaved execution schedule for the requested scenario and run count.
pub fn build_schedule(
    selector: ScenarioSelector,
    retain_all: bool,
    force_interactive: bool,
    runs_per_group: usize,
) -> Vec<ScheduledRun> {
    let groups: Vec<BenchGroup> = match selector {
        ScenarioSelector::SixStatic => {
            if retain_all {
                vec![BenchGroup::GroupB]
            } else {
                vec![BenchGroup::GroupC]
            }
        }
        ScenarioSelector::InteractiveCycle => vec![BenchGroup::GroupD],
        ScenarioSelector::SixBlank => vec![BenchGroup::ControlSixBlank],
        ScenarioSelector::SixIdentical => vec![BenchGroup::ControlSixIdentical],
        ScenarioSelector::Controls => {
            vec![BenchGroup::ControlSixBlank, BenchGroup::ControlSixIdentical]
        }
        ScenarioSelector::All => vec![BenchGroup::GroupB, BenchGroup::GroupC, BenchGroup::GroupD],
    };

    let mut schedule = Vec::with_capacity(groups.len() * runs_per_group);
    // Interleave across groups (`B#1, C#1, D#1, B#2, C#2, D#2, ...`) to reduce drift bias.
    for run_index in 1..=runs_per_group {
        for &group in &groups {
            let eff_retain =
                group.retain_all() || (retain_all && !matches!(selector, ScenarioSelector::All));
            let eff_interactive = group.interactive_flag()
                || (force_interactive && !matches!(selector, ScenarioSelector::All));
            schedule.push(ScheduledRun {
                group,
                run_index,
                retain_all: eff_retain,
                interactive: eff_interactive,
            });
        }
    }
    schedule
}

/// Duration and repetition knobs differentiating formal acceptance runs from `--quick` runs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimingProfile {
    pub mode: RunMode,
    pub sample_interval_ms: u64,
    pub command_timeout_ms: u64,
    pub baseline_wait_ms: u64,
    pub baseline_measure_ms: u64,
    pub single_page_wait_ms: u64,
    pub single_page_measure_ms: u64,
    pub warm_window_start_ms: u64,
    pub warm_window_end_ms: u64,
    pub settled_window_start_ms: u64,
    pub settled_window_end_ms: u64,
    pub idle_zero_check_ms: u64,
    pub switch_count: usize,
    pub fast_switch_count: usize,
    pub fast_switch_interval_ms: u64,
    pub image_scroll_duration_ms: u64,
    pub image_scroll_step_ms: u64,
    pub interactive_cycles: usize,
    pub interactive_hold_ms: u64,
    pub interactive_pause_ms: u64,
    pub run_helper_kill_test: bool,
    pub reclaim_rounds: usize,
    pub reclaim_wait_ms: u64,
    pub reclaim_measure_ms: u64,
    pub reclaim_open_hold_ms: u64,
}

impl TimingProfile {
    /// Full durations and counts mandated by `docs/verification/windows-benchmark.md`.
    pub fn formal(sample_interval_ms: u64, command_timeout_ms: u64) -> Self {
        Self {
            mode: RunMode::Formal,
            sample_interval_ms: sample_interval_ms.max(50),
            command_timeout_ms: command_timeout_ms.max(1_000),
            baseline_wait_ms: 20_000,
            baseline_measure_ms: 10_000,
            single_page_wait_ms: 20_000,
            single_page_measure_ms: 10_000,
            warm_window_start_ms: 2_000,
            warm_window_end_ms: 10_000,
            settled_window_start_ms: 20_000,
            settled_window_end_ms: 30_000,
            idle_zero_check_ms: 30_000,
            switch_count: 100,
            fast_switch_count: 60,
            fast_switch_interval_ms: 100,
            image_scroll_duration_ms: 60_000,
            image_scroll_step_ms: 100,
            interactive_cycles: 20,
            interactive_hold_ms: 500,
            interactive_pause_ms: 500,
            run_helper_kill_test: true,
            reclaim_rounds: 10,
            reclaim_wait_ms: 30_000,
            reclaim_measure_ms: 10_000,
            reclaim_open_hold_ms: 1_000,
        }
    }

    /// Compressed durations and counts for `--quick` fast end-to-end verification.
    ///
    /// Results are explicitly tagged `run_mode = "quick"` and `official_eligible = false`.
    pub fn quick(sample_interval_ms: u64, command_timeout_ms: u64) -> Self {
        Self {
            mode: RunMode::Quick,
            sample_interval_ms: sample_interval_ms.max(50),
            command_timeout_ms: command_timeout_ms.max(1_000),
            baseline_wait_ms: 2_000,
            baseline_measure_ms: 1_000,
            single_page_wait_ms: 2_000,
            single_page_measure_ms: 1_000,
            warm_window_start_ms: 500,
            warm_window_end_ms: 2_000,
            settled_window_start_ms: 2_500,
            settled_window_end_ms: 4_000,
            idle_zero_check_ms: 3_000,
            switch_count: 12,
            fast_switch_count: 12,
            fast_switch_interval_ms: 40,
            image_scroll_duration_ms: 3_000,
            image_scroll_step_ms: 100,
            interactive_cycles: 3,
            interactive_hold_ms: 200,
            interactive_pause_ms: 200,
            run_helper_kill_test: true,
            reclaim_rounds: 3,
            reclaim_wait_ms: 2_000,
            reclaim_measure_ms: 1_000,
            reclaim_open_hold_ms: 200,
        }
    }
}

/// Complete artifacts returned from executing one independent benchmark run.
pub struct RunArtifacts {
    pub summary: RunSummary,
    pub samples: Vec<SampleRecord>,
    pub host_logs: Vec<String>,
}

/// 12-hop switching cycle covering all 6 pages `01→06→01` with a 50/50 mix of Warm and Cold
/// restores under `max_warm_tabs = 1` (starting from active tab 1).
const SWITCH_CYCLE_12: [usize; 12] = [2, 1, 2, 3, 4, 3, 4, 5, 6, 5, 6, 1];

/// Independent scroll targets (CSS px) for `controls/six-identical` from `expected/controls.json`.
const SIX_IDENTICAL_SCROLL_TARGETS: [f32; 6] = [0.0, 720.0, 1440.0, 2160.0, 2880.0, 3360.0];

struct RunCtx<'a> {
    scheduled: ScheduledRun,
    timing: &'a TimingProfile,
    logical_cores: u32,
    host: &'a mut dyn HostSession,
    sampler: &'a mut dyn ProcessSampler,
    run_start: Instant,
    samples: Vec<SampleRecord>,
    switches: Vec<SwitchEvent>,
    page_open_steps: Vec<PageOpenStep>,
    interactive_cycles: Vec<InteractiveCycleResult>,
    helper_kill_recovery: Option<HelperKillRecoveryResult>,
    reclaim_rounds: Vec<ReclaimRoundResult>,
    assertion_failures: Vec<String>,
    notes: Vec<String>,
    unattributed_seen: BTreeSet<(u32, u32, String)>,
    unattributed_list: Vec<UnattributedProcess>,
    last_host_snapshot: Option<HtmlMetricsSnapshot>,
    in_interactive_phase: bool,
    max_pending_scenes: usize,
    max_full_viewport_readbacks: u64,
    static_helper_starts: u64,
    static_max_helper_processes_host: usize,
    static_max_helper_processes_os: usize,
    static_max_js_runtimes: usize,
    peak_commit_bytes: Option<u64>,
    peak_pws_bytes: Option<u64>,
    peak_gpu_ded_bytes: Option<u64>,
    peak_gpu_shared_bytes: Option<u64>,
    first_cpu_100ns: Option<u64>,
    last_cpu_100ns: Option<u64>,
}

impl<'a> RunCtx<'a> {
    fn elapsed_ms(&self) -> u64 {
        self.run_start.elapsed().as_millis() as u64
    }

    fn cmd_timeout(&self) -> Duration {
        Duration::from_millis(self.timing.command_timeout_ms)
    }

    fn sample_interval(&self) -> Duration {
        Duration::from_millis(self.timing.sample_interval_ms)
    }

    fn record_host_metrics(&mut self, metrics: &HtmlMetricsSnapshot) {
        self.max_pending_scenes = self.max_pending_scenes.max(metrics.pending_scenes);
        self.max_full_viewport_readbacks = self
            .max_full_viewport_readbacks
            .max(metrics.full_viewport_readbacks);
        if !self.in_interactive_phase {
            // helper_starts is a cumulative host counter. Interactive grants,
            // including retries after a forced exit, must not reappear as
            // static launches when the reclaim phase starts.
            let previous = self
                .last_host_snapshot
                .as_ref()
                .map_or(0, |m| m.helper_starts);
            let starts = metrics
                .helper_starts
                .checked_sub(previous)
                .unwrap_or_else(|| {
                    self.assertion_failures.push(format!(
                        "helper_starts counter decreased from {previous} to {}",
                        metrics.helper_starts
                    ));
                    metrics.helper_starts
                });
            self.static_helper_starts += starts;
            self.static_max_helper_processes_host = self
                .static_max_helper_processes_host
                .max(metrics.helper_processes);
            self.static_max_js_runtimes = self.static_max_js_runtimes.max(metrics.js_runtimes);
        }
        self.last_host_snapshot = Some(metrics.clone());
    }

    fn record_os_sample(&mut self, phase: &str, host_metrics_fresh: bool) -> Result<OsSample> {
        let elapsed_ms = self.elapsed_ms();
        let os = self.sampler.sample(elapsed_ms)?;
        if self.first_cpu_100ns.is_none() {
            self.first_cpu_100ns = Some(os.cumulative_cpu_100ns);
        }
        self.last_cpu_100ns = Some(os.cumulative_cpu_100ns);

        if let Some(c) = os.total_private_commit_bytes {
            self.peak_commit_bytes = Some(self.peak_commit_bytes.map_or(c, |p| p.max(c)));
        }
        if let Some(pws) = os.private_working_set_bytes {
            self.peak_pws_bytes = Some(self.peak_pws_bytes.map_or(pws, |p| p.max(pws)));
        }
        if let Some(gd) = os.gpu_dedicated_bytes {
            self.peak_gpu_ded_bytes = Some(self.peak_gpu_ded_bytes.map_or(gd, |p| p.max(gd)));
        }
        if let Some(gs) = os.gpu_shared_bytes {
            self.peak_gpu_shared_bytes = Some(self.peak_gpu_shared_bytes.map_or(gs, |p| p.max(gs)));
        }
        if !self.in_interactive_phase {
            self.static_max_helper_processes_os = self
                .static_max_helper_processes_os
                .max(os.live_helper_processes);
        }

        for u in &os.unattributed {
            let key = (u.pid, u.parent_pid, u.exe_name.clone());
            if self.unattributed_seen.insert(key) {
                self.unattributed_list.push(u.clone());
            }
        }

        let rec = SampleRecord::from_os_and_host(
            (
                self.timing.mode.as_str(),
                self.scheduled.group.code(),
                self.scheduled.group.scenario_name(),
                self.scheduled.run_index,
            ),
            phase,
            &os,
            self.last_host_snapshot.as_ref(),
            host_metrics_fresh,
        );
        self.samples.push(rec);
        Ok(os)
    }

    fn send_cmd(&mut self, cmd: &BenchCommand) -> Result<(BenchReply, f64)> {
        let t0 = Instant::now();
        let reply = self.host.send(cmd, self.cmd_timeout())?;
        let wall_ms = t0.elapsed().as_secs_f64() * 1_000.0;
        if let Some(metrics) = reply.metrics.as_ref() {
            self.record_host_metrics(metrics);
        }
        Ok((reply, wall_ms))
    }

    fn send_require_ok(&mut self, cmd: &BenchCommand, phase: &str) -> Result<(BenchReply, f64)> {
        let (reply, wall_ms) = self.send_cmd(cmd)?;
        let _ = reply.require_ok_metrics(cmd)?;
        let _ = self.record_os_sample(phase, true)?;
        Ok((reply, wall_ms))
    }

    /// Samples OS telemetry periodically over `duration_ms` without disturbing the host event loop.
    /// Returns all `OsSample`s collected along with their local offset (ms) from window start.
    fn sample_window_undisturbed(
        &mut self,
        phase: &str,
        duration_ms: u64,
    ) -> Result<Vec<(u64, OsSample)>> {
        let start = Instant::now();
        let total = Duration::from_millis(duration_ms);
        let interval = self.sample_interval();
        let mut collected = Vec::new();

        loop {
            let local_ms = start.elapsed().as_millis() as u64;
            let os = self.record_os_sample(phase, false)?;
            if !os.host_alive && !self.host.is_alive() {
                return Err(anyhow!(
                    "host process exited unexpectedly during `{phase}` at +{local_ms} ms"
                ));
            }
            collected.push((local_ms, os));
            let elapsed = start.elapsed();
            if elapsed >= total {
                break;
            }
            let remaining = total.saturating_sub(elapsed);
            thread::sleep(remaining.min(interval));
        }
        Ok(collected)
    }

    fn assert_cond(&mut self, cond: bool, msg: impl Into<String>) {
        if !cond {
            self.assertion_failures.push(msg.into());
        }
    }
}

fn window_median_commit(
    samples: &[(u64, OsSample)],
    min_local_ms: u64,
    max_local_ms: u64,
) -> Option<u64> {
    let vals: Vec<u64> = samples
        .iter()
        .filter(|(t, _)| *t >= min_local_ms && *t <= max_local_ms)
        .filter_map(|(_, os)| os.total_private_commit_bytes)
        .collect();
    median_u64(&vals)
}

fn window_median_opt<F>(
    samples: &[(u64, OsSample)],
    min_local_ms: u64,
    max_local_ms: u64,
    f: F,
) -> Option<u64>
where
    F: Fn(&OsSample) -> Option<u64>,
{
    let vals: Vec<u64> = samples
        .iter()
        .filter(|(t, _)| *t >= min_local_ms && *t <= max_local_ms)
        .filter_map(|(_, os)| f(os))
        .collect();
    median_u64(&vals)
}

/// Executes a single full benchmark run against a live `HostSession` and `ProcessSampler`.
pub fn execute_run(
    scheduled: ScheduledRun,
    timing: &TimingProfile,
    logical_cores: u32,
    host: &mut dyn HostSession,
    sampler: &mut dyn ProcessSampler,
) -> RunArtifacts {
    let run_start = Instant::now();
    let mut ctx = RunCtx {
        scheduled,
        timing,
        logical_cores,
        host,
        sampler,
        run_start,
        samples: Vec::with_capacity(1024),
        switches: Vec::with_capacity(256),
        page_open_steps: Vec::with_capacity(6),
        interactive_cycles: Vec::new(),
        helper_kill_recovery: None,
        reclaim_rounds: Vec::with_capacity(timing.reclaim_rounds),
        assertion_failures: Vec::new(),
        notes: Vec::new(),
        unattributed_seen: BTreeSet::new(),
        unattributed_list: Vec::new(),
        last_host_snapshot: None,
        in_interactive_phase: false,
        max_pending_scenes: 0,
        max_full_viewport_readbacks: 0,
        static_helper_starts: 0,
        static_max_helper_processes_host: 0,
        static_max_helper_processes_os: 0,
        static_max_js_runtimes: 0,
        peak_commit_bytes: None,
        peak_pws_bytes: None,
        peak_gpu_ded_bytes: None,
        peak_gpu_shared_bytes: None,
        first_cpu_100ns: None,
        last_cpu_100ns: None,
    };

    let outcome = execute_steps(&mut ctx);
    let shutdown = ctx.host.shutdown(Duration::from_secs(5));
    let host_logs = ctx.host.drain_logs();
    let observed_processes = ctx.sampler.observed_processes();
    let total_duration_ms = ctx.elapsed_ms();

    let run_cpu = match (ctx.first_cpu_100ns, ctx.last_cpu_100ns) {
        (Some(start_cpu), Some(end_cpu)) => compute_cpu_percentages(
            end_cpu.saturating_sub(start_cpu),
            total_duration_ms,
            ctx.logical_cores,
        ),
        _ => None,
    };

    let reclaim_drift_6_10_vs_2_5_bytes = compute_reclaim_drift_6_10_vs_2_5(&ctx.reclaim_rounds);
    let reclaim_drift_short_bytes = compute_reclaim_drift_short(&ctx.reclaim_rounds);

    let (valid, failure_reason, fields) = match outcome {
        Ok(f) => match shutdown {
            Ok(()) => (true, None, f),
            Err(e) => (false, Some(format!("host shutdown: {e}")), f),
        },
        Err(err) => (false, Some(err.to_string()), StepOutputs::default()),
    };

    let peak_delta_bytes = match (ctx.peak_commit_bytes, fields.c0_bytes) {
        (Some(peak), Some(c0)) => Some(signed_delta(peak, c0)),
        _ => None,
    };

    let summary = RunSummary {
        run_mode: timing.mode.as_str().to_owned(),
        group: scheduled.group.code().to_owned(),
        scenario: scheduled.group.scenario_name().to_owned(),
        run: scheduled.run_index,
        retain_all: scheduled.retain_all,
        interactive_flag: scheduled.interactive,
        valid,
        failure_reason,
        total_duration_ms,
        sample_count: ctx.samples.len(),
        preview: Preview::measure(&ctx.samples),
        image_scroll_duration_ms: fields.image_scroll_duration_ms,
        c0_bytes: fields.c0_bytes,
        delta1_bytes: fields.delta1_bytes,
        delta6_warm_bytes: fields.delta6_warm_bytes,
        delta6_settled_bytes: fields.delta6_settled_bytes,
        incremental_per_tab_bytes: fields.incremental_per_tab_bytes,
        peak_commit_bytes: ctx.peak_commit_bytes,
        peak_delta_bytes,
        private_working_set_settled_bytes: fields.pws_settled_bytes,
        private_working_set_peak_bytes: ctx.peak_pws_bytes,
        gpu_dedicated_settled_bytes: fields.gpu_ded_settled_bytes,
        gpu_dedicated_peak_bytes: ctx.peak_gpu_ded_bytes,
        gpu_shared_settled_bytes: fields.gpu_shared_settled_bytes,
        gpu_shared_peak_bytes: ctx.peak_gpu_shared_bytes,
        run_cpu_single_core_pct: run_cpu.map(|(s, _)| s),
        run_cpu_machine_pct: run_cpu.map(|(_, m)| m),
        idle_check: fields.idle_check,
        max_pending_scenes: ctx.max_pending_scenes,
        max_full_viewport_readbacks: ctx.max_full_viewport_readbacks,
        static_helper_starts: ctx.static_helper_starts,
        static_max_helper_processes_host: ctx.static_max_helper_processes_host,
        static_max_helper_processes_os: ctx.static_max_helper_processes_os,
        static_max_js_runtimes: ctx.static_max_js_runtimes,
        warm_phase_active_docs: fields.warm_active_docs,
        warm_phase_warm_docs: fields.warm_warm_docs,
        warm_phase_cold_tabs: fields.warm_cold_tabs,
        settled_phase_active_docs: fields.settled_active_docs,
        settled_phase_warm_docs: fields.settled_warm_docs,
        settled_phase_cold_tabs: fields.settled_cold_tabs,
        fast_switch_stale_dropped_delta: fields.fast_switch_stale_dropped_delta,
        page_open_steps: ctx.page_open_steps,
        switch_events: ctx.switches,
        interactive_cycles: ctx.interactive_cycles,
        helper_kill_recovery: ctx.helper_kill_recovery,
        reclaim_rounds: ctx.reclaim_rounds,
        reclaim_drift_6_10_vs_2_5_bytes,
        reclaim_drift_short_bytes,
        assertion_failures: ctx.assertion_failures,
        observed_processes,
        unattributed_processes: ctx.unattributed_list,
        notes: ctx.notes,
    };

    RunArtifacts {
        summary,
        samples: ctx.samples,
        host_logs,
    }
}

#[derive(Default)]
struct StepOutputs {
    image_scroll_duration_ms: Option<u64>,
    c0_bytes: Option<u64>,
    delta1_bytes: Option<i64>,
    delta6_warm_bytes: Option<i64>,
    delta6_settled_bytes: Option<i64>,
    incremental_per_tab_bytes: Option<f64>,
    pws_settled_bytes: Option<u64>,
    gpu_ded_settled_bytes: Option<u64>,
    gpu_shared_settled_bytes: Option<u64>,
    idle_check: Option<IdleZeroCheck>,
    warm_active_docs: Option<usize>,
    warm_warm_docs: Option<usize>,
    warm_cold_tabs: Option<usize>,
    settled_active_docs: Option<usize>,
    settled_warm_docs: Option<usize>,
    settled_cold_tabs: Option<usize>,
    fast_switch_stale_dropped_delta: u64,
}

fn execute_steps(ctx: &mut RunCtx<'_>) -> Result<StepOutputs> {
    let mut out = StepOutputs::default();
    let group = ctx.scheduled.group;

    // -------------------------------------------------------------------------
    // Step 1: Baseline (C0) and Single Page 01 (Δ1)
    // -------------------------------------------------------------------------
    let (init_reply, _) = ctx.send_require_ok(&BenchCommand::Status, "baseline_init")?;
    let init_metrics = init_reply.require_ok_metrics(&BenchCommand::Status)?;
    ctx.assert_cond(
        init_metrics.total_tabs() == 0,
        format!(
            "baseline expected 0 tabs before opening page 01, got {}",
            init_metrics.total_tabs()
        ),
    );
    ctx.assert_cond(
        init_metrics.helper_processes == 0 && init_metrics.js_runtimes == 0,
        format!(
            "baseline expected 0 helper/JS runtimes, got helper={} js={}",
            init_metrics.helper_processes, init_metrics.js_runtimes
        ),
    );

    let baseline_samples =
        ctx.sample_window_undisturbed("baseline_idle", ctx.timing.baseline_wait_ms)?;
    let baseline_min = ctx
        .timing
        .baseline_wait_ms
        .saturating_sub(ctx.timing.baseline_measure_ms);
    out.c0_bytes =
        window_median_commit(&baseline_samples, baseline_min, ctx.timing.baseline_wait_ms);
    let _ = ctx.send_require_ok(&BenchCommand::Status, "baseline_end")?;

    // Open page 01 and settle for Δ1
    let (open1_reply, open1_wall) = ctx.send_require_ok(&BenchCommand::Open(1), "open_page_01")?;
    let open1_metrics = open1_reply
        .require_ok_metrics(&BenchCommand::Open(1))?
        .clone();
    let open1_commit = ctx
        .samples
        .last()
        .and_then(|s| s.total_private_commit_bytes);
    ctx.page_open_steps.push(PageOpenStep {
        page_index: 1,
        pre_state: open1_reply.parsed_state(),
        effective_ms: open1_reply.elapsed_ms.unwrap_or(open1_wall),
        commit_bytes: open1_commit,
        delta_from_c0_bytes: match (open1_commit, out.c0_bytes) {
            (Some(c), Some(c0)) => Some(signed_delta(c, c0)),
            _ => None,
        },
        active_docs: open1_metrics.active_docs,
        warm_docs: open1_metrics.warm_docs,
        cold_tabs: open1_metrics.cold_tabs,
    });

    let single_samples =
        ctx.sample_window_undisturbed("single_page_settle", ctx.timing.single_page_wait_ms)?;
    let single_min = ctx
        .timing
        .single_page_wait_ms
        .saturating_sub(ctx.timing.single_page_measure_ms);
    let single_med =
        window_median_commit(&single_samples, single_min, ctx.timing.single_page_wait_ms);
    out.delta1_bytes = match (single_med, out.c0_bytes) {
        (Some(s1), Some(c0)) => Some(signed_delta(s1, c0)),
        _ => None,
    };
    let _ = ctx.send_require_ok(&BenchCommand::Status, "single_page_end")?;

    // -------------------------------------------------------------------------
    // Step 2: Expand Tabs 02–06, Scroll Each, Return to 01, Warm & Settled Windows + Idle Check
    // -------------------------------------------------------------------------
    for page_idx in 2..=6 {
        let phase = format!("open_page_{page_idx:02}");
        let cmd = BenchCommand::Open(page_idx);
        let (reply, wall_ms) = ctx.send_require_ok(&cmd, &phase)?;
        let metrics = reply.require_ok_metrics(&cmd)?.clone();
        let commit_bytes = ctx
            .samples
            .last()
            .and_then(|s| s.total_private_commit_bytes);
        ctx.page_open_steps.push(PageOpenStep {
            page_index: page_idx,
            pre_state: reply.parsed_state(),
            effective_ms: reply.elapsed_ms.unwrap_or(wall_ms),
            commit_bytes,
            delta_from_c0_bytes: match (commit_bytes, out.c0_bytes) {
                (Some(c), Some(c0)) => Some(signed_delta(c, c0)),
                _ => None,
            },
            active_docs: metrics.active_docs,
            warm_docs: metrics.warm_docs,
            cold_tabs: metrics.cold_tabs,
        });

        let scroll_px = if group == BenchGroup::ControlSixIdentical {
            SIX_IDENTICAL_SCROLL_TARGETS[page_idx - 1]
        } else {
            240.0
        };
        if scroll_px.abs() > f32::EPSILON {
            let _ = ctx.send_require_ok(
                &BenchCommand::Scroll(scroll_px),
                &format!("scroll_page_{page_idx:02}"),
            )?;
        }
    }

    // Verify static isolation right after opening page 06 (before any interactive grant).
    if let Some(m) = ctx.last_host_snapshot.clone() {
        ctx.assert_cond(
            m.js_runtimes == 0 && m.helper_processes == 0 && m.helper_starts == 0,
            format!(
                "static 6-tab open must have 0 JS/helper activity, got js={} helper={} starts={}",
                m.js_runtimes, m.helper_processes, m.helper_starts
            ),
        );
    }

    // Return to page 01.
    let _ = ctx.send_require_ok(&BenchCommand::Switch(1), "six_tab_return_01")?;

    // Warm window (`[2s, 10s]` formal / `[0.5s, 2.0s]` quick).
    let warm_samples =
        ctx.sample_window_undisturbed("six_tab_warm_window", ctx.timing.warm_window_end_ms)?;
    let warm_med = window_median_commit(
        &warm_samples,
        ctx.timing.warm_window_start_ms,
        ctx.timing.warm_window_end_ms,
    );
    out.delta6_warm_bytes = match (warm_med, out.c0_bytes) {
        (Some(w), Some(c0)) => Some(signed_delta(w, c0)),
        _ => None,
    };

    let (warm_status, _) = ctx.send_require_ok(&BenchCommand::Status, "six_tab_warm_status")?;
    let warm_m = warm_status
        .require_ok_metrics(&BenchCommand::Status)?
        .clone();
    out.warm_active_docs = Some(warm_m.active_docs);
    out.warm_warm_docs = Some(warm_m.warm_docs);
    out.warm_cold_tabs = Some(warm_m.cold_tabs);

    if ctx.scheduled.retain_all {
        ctx.assert_cond(
            warm_m.live_docs() == 6,
            format!(
                "Group B (--retain-all) expected active_docs + warm_docs == 6 in warm window, got {} + {} = {}",
                warm_m.active_docs,
                warm_m.warm_docs,
                warm_m.live_docs()
            ),
        );
    } else {
        ctx.assert_cond(
            warm_m.active_docs == 1 && warm_m.warm_docs <= 1 && warm_m.total_tabs() == 6,
            format!(
                "daily strategy warm window expected active=1, warm<=1, total=6, got active={} warm={} cold={}",
                warm_m.active_docs, warm_m.warm_docs, warm_m.cold_tabs
            ),
        );
    }

    // Wait gap between end of warm window and start of settled window (`10s -> 20s` formal).
    let settle_gap_ms = ctx
        .timing
        .settled_window_start_ms
        .saturating_sub(ctx.timing.warm_window_end_ms);
    if settle_gap_ms > 0 {
        let _ = ctx.sample_window_undisturbed("six_tab_ttl_wait", settle_gap_ms)?;
    }

    // Start of settled + idle zero-overhead window.
    let (idle_start_reply, _) =
        ctx.send_require_ok(&BenchCommand::Status, "six_tab_settled_start")?;
    let idle_start_m = idle_start_reply
        .require_ok_metrics(&BenchCommand::Status)?
        .clone();
    out.settled_active_docs = Some(idle_start_m.active_docs);
    out.settled_warm_docs = Some(idle_start_m.warm_docs);
    out.settled_cold_tabs = Some(idle_start_m.cold_tabs);

    if ctx.scheduled.retain_all {
        ctx.assert_cond(
            idle_start_m.live_docs() == 6,
            format!(
                "Group B (--retain-all) expected live_docs == 6 after settle, got {}",
                idle_start_m.live_docs()
            ),
        );
    } else if ctx.timing.mode == RunMode::Formal {
        ctx.assert_cond(
            idle_start_m.active_docs == 1
                && idle_start_m.warm_docs == 0
                && idle_start_m.cold_tabs == 5,
            format!(
                "daily strategy post-TTL (20s > 15s warm_ttl_ms) expected active=1, warm=0, cold=5, got active={} warm={} cold={}",
                idle_start_m.active_docs, idle_start_m.warm_docs, idle_start_m.cold_tabs
            ),
        );
    } else if idle_start_m.warm_docs > 0 {
        ctx.notes.push(format!(
            "--quick compressed settle wait ({} ms) < warm_ttl_ms (15000 ms); warm_docs={} remained warm",
            ctx.timing.settled_window_start_ms, idle_start_m.warm_docs
        ));
    }

    let idle_start_cpu = ctx
        .samples
        .last()
        .map(|s| s.cumulative_cpu_100ns)
        .unwrap_or(0);
    let settled_span_ms = ctx
        .timing
        .settled_window_end_ms
        .saturating_sub(ctx.timing.settled_window_start_ms);
    let total_idle_ms = ctx.timing.idle_zero_check_ms.max(settled_span_ms);
    let idle_wall_start = Instant::now();
    let idle_samples = ctx.sample_window_undisturbed("six_tab_settled_idle", total_idle_ms)?;
    let idle_wall_ms = idle_wall_start.elapsed().as_millis() as u64;
    let idle_end_cpu = idle_samples
        .last()
        .map(|(_, os)| os.cumulative_cpu_100ns)
        .unwrap_or(idle_start_cpu);

    let (idle_end_reply, _) = ctx.send_require_ok(&BenchCommand::Status, "six_tab_settled_end")?;
    let idle_end_m = idle_end_reply
        .require_ok_metrics(&BenchCommand::Status)?
        .clone();

    let settled_med = window_median_commit(&idle_samples, 0, settled_span_ms);
    out.delta6_settled_bytes = match (settled_med, out.c0_bytes) {
        (Some(s6), Some(c0)) => Some(signed_delta(s6, c0)),
        _ => None,
    };
    out.incremental_per_tab_bytes = match (out.delta6_settled_bytes, out.delta1_bytes) {
        (Some(d6), Some(d1)) => Some((d6 - d1) as f64 / 5.0),
        _ => None,
    };
    out.pws_settled_bytes = window_median_opt(&idle_samples, 0, settled_span_ms, |os| {
        os.private_working_set_bytes
    });
    out.gpu_ded_settled_bytes = window_median_opt(&idle_samples, 0, settled_span_ms, |os| {
        os.gpu_dedicated_bytes
    });
    out.gpu_shared_settled_bytes =
        window_median_opt(&idle_samples, 0, settled_span_ms, |os| os.gpu_shared_bytes);

    let delta_frames = idle_end_m.frames.saturating_sub(idle_start_m.frames);
    let delta_layouts = idle_end_m.layouts.saturating_sub(idle_start_m.layouts);
    let delta_paints = idle_end_m.paints.saturating_sub(idle_start_m.paints);
    let delta_readbacks = idle_end_m
        .full_viewport_readbacks
        .saturating_sub(idle_start_m.full_viewport_readbacks);
    let idle_cpu = compute_cpu_percentages(
        idle_end_cpu.saturating_sub(idle_start_cpu),
        idle_wall_ms,
        ctx.logical_cores,
    );
    let idle_passed = delta_frames == 0 && delta_layouts == 0 && delta_readbacks == 0;
    ctx.assert_cond(
        idle_passed,
        format!(
            "idle zero-overhead check failed over {idle_wall_ms} ms: Δframes={delta_frames}, Δlayouts={delta_layouts}, Δreadbacks={delta_readbacks}"
        ),
    );
    out.idle_check = Some(IdleZeroCheck {
        duration_ms: idle_wall_ms,
        delta_frames,
        delta_layouts,
        delta_paints,
        delta_full_viewport_readbacks: delta_readbacks,
        idle_cpu_single_core_pct: idle_cpu.map(|(s, _)| s),
        idle_cpu_machine_pct: idle_cpu.map(|(_, m)| m),
        passed: idle_passed,
    });

    // -------------------------------------------------------------------------
    // Step 3: High-Frequency Switches (100x), Fast Switches (60x @ 100ms),
    //         Image Scroll Stress (60s), Zoom & Theme Toggles
    // -------------------------------------------------------------------------
    if group != BenchGroup::ControlSixBlank {
        let mut last_os_sample = Instant::now();
        for step in 0..ctx.timing.switch_count {
            let target = SWITCH_CYCLE_12[step % SWITCH_CYCLE_12.len()];
            let cmd = BenchCommand::Switch(target);
            let (reply, wall_ms) = ctx.send_cmd(&cmd)?;
            let pre_state = reply.parsed_state();
            let effective_ms = reply.elapsed_ms.unwrap_or(wall_ms);
            if let Some(err) = reply.error.as_deref() {
                ctx.assertion_failures.push(format!(
                    "switch step {} (`{cmd}`) returned error: {err}",
                    step + 1
                ));
            }
            ctx.switches.push(SwitchEvent {
                run_mode: ctx.timing.mode.as_str().to_owned(),
                group: group.code().to_owned(),
                scenario: group.scenario_name().to_owned(),
                run: ctx.scheduled.run_index,
                phase: "switch_100".to_owned(),
                step: step + 1,
                target_tab: target,
                pre_state,
                pre_state_raw: reply.state.clone(),
                host_elapsed_ms: reply.elapsed_ms,
                wall_elapsed_ms: wall_ms,
                effective_ms,
                is_fast: false,
                error: reply.error.clone(),
            });
            if last_os_sample.elapsed() >= ctx.sample_interval() {
                let _ = ctx.record_os_sample("switch_100", true)?;
                last_os_sample = Instant::now();
            }
        }
        let _ = ctx.record_os_sample("switch_100_end", true)?;
    }

    if !group.is_control() {
        // 60x rapid `fast <n>` switches at 100ms cadence
        let stale_before = ctx
            .last_host_snapshot
            .as_ref()
            .map(|m| m.stale_replies_dropped)
            .unwrap_or(0);
        let fast_interval = Duration::from_millis(ctx.timing.fast_switch_interval_ms);
        let mut last_os_sample = Instant::now();
        for step in 0..ctx.timing.fast_switch_count {
            let tick = Instant::now();
            let target = (step % 6) + 1;
            let cmd = BenchCommand::Fast(target);
            let (reply, wall_ms) = ctx.send_cmd(&cmd)?;
            let pre_state = reply.parsed_state();
            if let Some(err) = reply.error.as_deref() {
                ctx.assertion_failures.push(format!(
                    "fast switch step {} (`{cmd}`) returned error: {err}",
                    step + 1
                ));
            }
            ctx.switches.push(SwitchEvent {
                run_mode: ctx.timing.mode.as_str().to_owned(),
                group: group.code().to_owned(),
                scenario: group.scenario_name().to_owned(),
                run: ctx.scheduled.run_index,
                phase: "fast_switch_60".to_owned(),
                step: step + 1,
                target_tab: target,
                pre_state,
                pre_state_raw: reply.state.clone(),
                host_elapsed_ms: reply.elapsed_ms,
                wall_elapsed_ms: wall_ms,
                effective_ms: reply.elapsed_ms.unwrap_or(wall_ms),
                is_fast: true,
                error: reply.error.clone(),
            });
            if last_os_sample.elapsed() >= ctx.sample_interval() {
                let _ = ctx.record_os_sample("fast_switch_60", true)?;
                last_os_sample = Instant::now();
            }
            let spent = tick.elapsed();
            if spent < fast_interval {
                thread::sleep(fast_interval - spent);
            }
        }
        // Synchronize after rapid switches and capture stale replies dropped.
        let (post_fast, _) = ctx.send_require_ok(&BenchCommand::Switch(1), "fast_switch_sync")?;
        let post_fast_m = post_fast.require_ok_metrics(&BenchCommand::Switch(1))?;
        out.fast_switch_stale_dropped_delta = post_fast_m
            .stale_replies_dropped
            .saturating_sub(stale_before);

        // Continuous scroll stress on 04-images (`60s` formal / `3s` quick).
        let _ = ctx.send_require_ok(&BenchCommand::Switch(4), "image_scroll_open")?;
        let scroll_start = Instant::now();
        let scroll_total = Duration::from_millis(ctx.timing.image_scroll_duration_ms);
        let scroll_step = Duration::from_millis(ctx.timing.image_scroll_step_ms);
        let mut last_os_sample = Instant::now();
        let mut scroll_idx: usize = 0;
        while scroll_start.elapsed() < scroll_total {
            let tick = Instant::now();
            let dir = if (scroll_idx / 10) & 1 == 0 {
                180.0
            } else {
                -180.0
            };
            scroll_idx += 1;
            let (reply, _) = ctx.send_cmd(&BenchCommand::Scroll(dir))?;
            if let Some(err) = reply.error.as_deref() {
                ctx.assertion_failures
                    .push(format!("image scroll step {scroll_idx} failed: {err}"));
                break;
            }
            if last_os_sample.elapsed() >= ctx.sample_interval() {
                let _ = ctx.record_os_sample("image_scroll_stress", true)?;
                last_os_sample = Instant::now();
            }
            let spent = tick.elapsed();
            if spent < scroll_step {
                let rem = scroll_total.saturating_sub(scroll_start.elapsed());
                thread::sleep((scroll_step - spent).min(rem));
            }
        }
        out.image_scroll_duration_ms = Some(scroll_start.elapsed().as_millis() as u64);
        let _ = ctx.record_os_sample("image_scroll_end", true)?;

        // Zoom & dark/light theme toggles.
        for factor in [1.25_f32, 1.50, 0.85, 1.00] {
            let _ = ctx.send_require_ok(&BenchCommand::Zoom(factor), "zoom_stress")?;
        }
        let _ = ctx.send_require_ok(&BenchCommand::Theme, "theme_dark")?;
        let _ = ctx.send_require_ok(&BenchCommand::Switch(2), "theme_dark_table")?;
        let _ = ctx.send_require_ok(&BenchCommand::Theme, "theme_light")?;
        let _ = ctx.send_require_ok(&BenchCommand::Switch(1), "theme_light_report")?;
    }

    // -------------------------------------------------------------------------
    // Step 4: Interactive Lifecycle (Group D only)
    // -------------------------------------------------------------------------
    if ctx.scheduled.interactive {
        ctx.in_interactive_phase = true;
        run_interactive_phase(ctx)?;
        ctx.in_interactive_phase = false;
    }

    // -------------------------------------------------------------------------
    // Step 5: Multi-Round Close & Reopen Reclaim Stability (10 rounds formal / 3 quick)
    // -------------------------------------------------------------------------
    let reclaim_rounds = if group == BenchGroup::ControlSixBlank {
        ctx.timing.reclaim_rounds.min(3)
    } else {
        ctx.timing.reclaim_rounds
    };
    for round in 1..=reclaim_rounds {
        if round > 1 {
            for page_idx in 1..=6 {
                let _ = ctx.send_require_ok(
                    &BenchCommand::Open(page_idx),
                    &format!("reclaim_r{round:02}_open_{page_idx:02}"),
                )?;
            }
            let _ = ctx.send_require_ok(
                &BenchCommand::Switch(1),
                &format!("reclaim_r{round:02}_active_01"),
            )?;
            if ctx.timing.reclaim_open_hold_ms > 0 {
                let _ = ctx.sample_window_undisturbed(
                    &format!("reclaim_r{round:02}_open_hold"),
                    ctx.timing.reclaim_open_hold_ms,
                )?;
            }
        }

        let (close_reply, _) = ctx.send_require_ok(
            &BenchCommand::CloseAll,
            &format!("reclaim_r{round:02}_close_all"),
        )?;
        let close_m = close_reply
            .require_ok_metrics(&BenchCommand::CloseAll)?
            .clone();
        ctx.assert_cond(
            close_m.total_tabs() == 0 && close_m.js_runtimes == 0 && close_m.helper_processes == 0,
            format!(
                "reclaim round {round} after close-all expected 0 tabs/js/helper, got tabs={} js={} helper={}",
                close_m.total_tabs(),
                close_m.js_runtimes,
                close_m.helper_processes
            ),
        );

        let wait_samples = ctx.sample_window_undisturbed(
            &format!("reclaim_r{round:02}_wait"),
            ctx.timing.reclaim_wait_ms,
        )?;
        let measure_min = ctx
            .timing
            .reclaim_wait_ms
            .saturating_sub(ctx.timing.reclaim_measure_ms);
        let plateau_commit =
            window_median_commit(&wait_samples, measure_min, ctx.timing.reclaim_wait_ms);
        let plateau_pws = window_median_opt(
            &wait_samples,
            measure_min,
            ctx.timing.reclaim_wait_ms,
            |os| os.private_working_set_bytes,
        );

        let (end_reply, _) = ctx.send_require_ok(
            &BenchCommand::Status,
            &format!("reclaim_r{round:02}_settled"),
        )?;
        let end_m = end_reply.require_ok_metrics(&BenchCommand::Status)?.clone();
        let helper_os = ctx
            .samples
            .last()
            .map(|s| s.live_helper_processes_os)
            .unwrap_or(0);

        ctx.assert_cond(
            end_m.total_tabs() == 0
                && end_m.pending_scenes == 0
                && end_m.js_runtimes == 0
                && end_m.helper_processes == 0
                && helper_os == 0
                && end_m.decoded_live_bytes.is_none_or(|v| v == 0)
                && end_m.scene_live_bytes.is_none_or(|v| v == 0),
            format!(
                "reclaim round {round} retained resources: tabs={} pending={} js={} helpers={}/{} decoded={:?} scene={:?}",
                end_m.total_tabs(), end_m.pending_scenes, end_m.js_runtimes,
                end_m.helper_processes, helper_os, end_m.decoded_live_bytes, end_m.scene_live_bytes
            ),
        );
        ctx.reclaim_rounds.push(ReclaimRoundResult {
            round,
            post_close_commit_bytes: plateau_commit,
            post_close_delta_from_c0_bytes: match (plateau_commit, out.c0_bytes) {
                (Some(p), Some(c0)) => Some(signed_delta(p, c0)),
                _ => None,
            },
            post_close_working_set_bytes: plateau_pws,
            active_docs: end_m.active_docs,
            warm_docs: end_m.warm_docs,
            cold_tabs: end_m.cold_tabs,
            pending_scenes: end_m.pending_scenes,
            js_runtimes: end_m.js_runtimes,
            helper_processes_host: end_m.helper_processes,
            helper_processes_os: helper_os,
            decoded_live_bytes: end_m.decoded_live_bytes,
            scene_live_bytes: end_m.scene_live_bytes,
        });
    }

    Ok(out)
}

fn run_interactive_phase(ctx: &mut RunCtx<'_>) -> Result<()> {
    for cycle in 1..=ctx.timing.interactive_cycles {
        let phase_prefix = format!("interactive_c{cycle:02}");
        let _ =
            ctx.send_require_ok(&BenchCommand::Switch(6), &format!("{phase_prefix}_switch6"))?;

        let (grant_reply, grant_wall) = ctx.send_cmd(&BenchCommand::Interactive)?;
        let cold_start_ms = grant_reply.elapsed_ms.unwrap_or(grant_wall);
        if let Some(err) = grant_reply.error.clone() {
            ctx.assertion_failures.push(format!(
                "interactive cycle {cycle}: `interactive` command failed: {err}"
            ));
            ctx.interactive_cycles.push(InteractiveCycleResult {
                cycle,
                cold_start_ms: Some(cold_start_ms),
                running_helper_commit_bytes: None,
                stop_cleanup_ms: None,
                post_stop_js_runtimes: 0,
                post_stop_helper_host: 0,
                post_stop_helper_os: ctx.sampler.live_helper_pids().len(),
                error: Some(err),
            });
            continue;
        }
        let grant_os = ctx.record_os_sample(&format!("{phase_prefix}_granted"), true)?;
        let mut helper_commit = grant_os.helper_private_commit_bytes.filter(|&b| b > 0);
        if let Some(m) = grant_reply.metrics.as_ref() {
            ctx.assert_cond(
                m.js_runtimes == 1,
                format!(
                    "interactive cycle {cycle}: expected js_runtimes == 1 after grant, got {}",
                    m.js_runtimes
                ),
            );
        }

        // Click `#inc` 3 times, enter Chinese text, then run the Promise chain.
        let mut cycle_err: Option<String> = None;
        for click_i in 1..=3 {
            let (r, _) = ctx.send_cmd(&BenchCommand::Click)?;
            if let Some(err) = r.error {
                cycle_err = Some(format!("click #{click_i} failed: {err}"));
                break;
            }
        }
        if cycle_err.is_none() {
            let (r, _) = ctx.send_cmd(&BenchCommand::Input)?;
            if let Some(err) = r.error {
                cycle_err = Some(format!("input failed: {err}"));
            }
        }
        if cycle_err.is_none() {
            let (r, _) = ctx.send_cmd(&BenchCommand::Promise)?;
            if let Some(err) = r.error {
                cycle_err = Some(format!("click #trigger-promise failed: {err}"));
            } else {
                ctx.record_os_sample(&format!("{phase_prefix}_promise"), true)?;
            }
        }

        // Sample steady-state interactive helper memory.
        let hold_samples = ctx.sample_window_undisturbed(
            &format!("{phase_prefix}_running"),
            ctx.timing.interactive_hold_ms,
        )?;
        let hold_helper_vals: Vec<u64> = hold_samples
            .iter()
            .filter_map(|(_, os)| os.helper_private_commit_bytes)
            .filter(|&b| b > 0)
            .collect();
        if let Some(med) = median_u64(&hold_helper_vals) {
            helper_commit = Some(med);
        }

        // Background pause (`switch 1`) -> resume (`switch 6`) -> one more `click`.
        if cycle_err.is_none() {
            let (r1, _) = ctx.send_cmd(&BenchCommand::Switch(1))?;
            if let Some(err) = r1.error {
                cycle_err = Some(format!("background switch 1 failed: {err}"));
            } else {
                let _ = ctx.sample_window_undisturbed(
                    &format!("{phase_prefix}_paused"),
                    ctx.timing.interactive_pause_ms,
                )?;
                let (r6, _) = ctx.send_cmd(&BenchCommand::Switch(6))?;
                if let Some(err) = r6.error {
                    cycle_err = Some(format!("foreground switch 6 failed: {err}"));
                } else {
                    let (rc, _) = ctx.send_cmd(&BenchCommand::Click)?;
                    if let Some(err) = rc.error {
                        cycle_err = Some(format!("post-resume click failed: {err}"));
                    }
                }
            }
        }

        // Stop/revoke and measure total cleanup time until BOTH host counters and OS process tree
        // report 0 helper processes and 0 JS runtimes.
        let stop_started = Instant::now();
        let (stop_reply, _) = ctx.send_cmd(&BenchCommand::Stop)?;
        if let Some(err) = stop_reply.error.as_deref()
            && cycle_err.is_none()
        {
            cycle_err = Some(format!("stop failed: {err}"));
        }

        let mut post_js = stop_reply
            .metrics
            .as_ref()
            .map(|m| m.js_runtimes)
            .unwrap_or(0);
        let mut post_helper_host = stop_reply
            .metrics
            .as_ref()
            .map(|m| m.helper_processes)
            .unwrap_or(0);
        let mut post_helper_os = ctx.sampler.live_helper_pids().len();

        let poll_deadline = stop_started + Duration::from_millis(2_500);
        while (post_js > 0 || post_helper_host > 0 || post_helper_os > 0)
            && Instant::now() < poll_deadline
        {
            thread::sleep(Duration::from_millis(25));
            post_helper_os = ctx.sampler.live_helper_pids().len();
            if (post_js > 0 || post_helper_host > 0)
                && let Ok((st, _)) = ctx.send_cmd(&BenchCommand::Status)
                && let Some(m) = st.metrics
            {
                post_js = m.js_runtimes;
                post_helper_host = m.helper_processes;
            }
        }
        let stop_cleanup_ms = stop_started.elapsed().as_secs_f64() * 1_000.0;
        let _ = ctx.record_os_sample(&format!("{phase_prefix}_stopped"), true)?;

        if let Some(err) = cycle_err.as_deref() {
            ctx.assertion_failures
                .push(format!("interactive cycle {cycle}: {err}"));
        }
        ctx.assert_cond(
            post_js == 0 && post_helper_host == 0 && post_helper_os == 0,
            format!(
                "interactive cycle {cycle}: post-stop leak (js={post_js}, host_helper={post_helper_host}, os_helper={post_helper_os})"
            ),
        );
        ctx.assert_cond(
            stop_cleanup_ms <= THRESHOLD_SCRIPT_CLEANUP_MS,
            format!(
                "interactive cycle {cycle}: stop cleanup took {stop_cleanup_ms:.1} ms (> {THRESHOLD_SCRIPT_CLEANUP_MS} ms)"
            ),
        );

        ctx.interactive_cycles.push(InteractiveCycleResult {
            cycle,
            cold_start_ms: Some(cold_start_ms),
            running_helper_commit_bytes: helper_commit,
            stop_cleanup_ms: Some(stop_cleanup_ms),
            post_stop_js_runtimes: post_js,
            post_stop_helper_host: post_helper_host,
            post_stop_helper_os: post_helper_os,
            error: cycle_err,
        });
    }

    // Optional fault-injection test: force-kill live helper PID, verify host survives, falls back
    // to static, and succeeds on manual retry (`interactive` -> `click` -> `stop`).
    if ctx.timing.run_helper_kill_test {
        ctx.helper_kill_recovery = Some(run_helper_kill_recovery(ctx));
    }

    Ok(())
}

fn run_helper_kill_recovery(ctx: &mut RunCtx<'_>) -> HelperKillRecoveryResult {
    if let Err(err) = ctx.send_require_ok(&BenchCommand::Switch(6), "fault_switch6") {
        return HelperKillRecoveryResult {
            attempted: false,
            killed_helper_pid: None,
            host_survived: ctx.host.is_alive(),
            recovered_to_static: false,
            manual_retry_succeeded: false,
            final_cleanup_zero: false,
            detail: format!("failed switching to tab 6 before fault test: {err}"),
        };
    }

    match ctx.send_cmd(&BenchCommand::Interactive) {
        Ok((reply, _)) if reply.error.is_none() => {}
        Ok((reply, _)) => {
            return HelperKillRecoveryResult {
                attempted: false,
                killed_helper_pid: None,
                host_survived: ctx.host.is_alive(),
                recovered_to_static: false,
                manual_retry_succeeded: false,
                final_cleanup_zero: false,
                detail: format!(
                    "could not start interactive session for fault test: {}",
                    reply.error.unwrap_or_else(|| "unknown error".to_owned())
                ),
            };
        }
        Err(err) => {
            return HelperKillRecoveryResult {
                attempted: false,
                killed_helper_pid: None,
                host_survived: ctx.host.is_alive(),
                recovered_to_static: false,
                manual_retry_succeeded: false,
                final_cleanup_zero: false,
                detail: format!("interactive transport error before fault test: {err}"),
            };
        }
    }
    let _ = ctx.record_os_sample("fault_helper_started", true);

    let pids = ctx.sampler.live_helper_pids();
    let Some(&victim_pid) = pids.first() else {
        let _ = ctx.send_cmd(&BenchCommand::Stop);
        return HelperKillRecoveryResult {
            attempted: false,
            killed_helper_pid: None,
            host_survived: ctx.host.is_alive(),
            recovered_to_static: false,
            manual_retry_succeeded: false,
            final_cleanup_zero: ctx.sampler.live_helper_pids().is_empty(),
            detail: "no OS child helper PID observed to force-kill (in-process or mock helper)"
                .to_owned(),
        };
    };

    if let Err(err) = ctx.sampler.force_kill_pid(victim_pid) {
        let _ = ctx.send_cmd(&BenchCommand::Stop);
        return HelperKillRecoveryResult {
            attempted: false,
            killed_helper_pid: Some(victim_pid),
            host_survived: ctx.host.is_alive(),
            recovered_to_static: false,
            manual_retry_succeeded: false,
            final_cleanup_zero: ctx.sampler.live_helper_pids().is_empty(),
            detail: format!("TerminateProcess on helper PID {victim_pid} failed: {err}"),
        };
    }

    // Give the host a brief moment to observe pipe disconnect, then probe with `click` + `status`.
    thread::sleep(Duration::from_millis(200));
    let _ = ctx.send_cmd(&BenchCommand::Click);
    let status_res = ctx.send_cmd(&BenchCommand::Status);
    let host_survived = status_res.is_ok() && ctx.host.is_alive();
    let recovered_to_static = status_res.as_ref().ok().is_some_and(|(r, _)| {
        r.metrics
            .as_ref()
            .is_some_and(|m| m.js_runtimes == 0 && m.helper_processes == 0)
    });

    // Manual retry: authorize `interactive` again, click, then `stop`.
    let mut manual_retry_succeeded = false;
    if host_survived
        && let Ok((retry_reply, _)) = ctx.send_cmd(&BenchCommand::Interactive)
        && retry_reply.error.is_none()
        && let Ok((click_reply, _)) = ctx.send_cmd(&BenchCommand::Click)
        && click_reply.error.is_none()
    {
        manual_retry_succeeded = true;
    }

    let _ = ctx.send_cmd(&BenchCommand::Stop);
    let poll_deadline = Instant::now() + Duration::from_millis(2_000);
    while !ctx.sampler.live_helper_pids().is_empty() && Instant::now() < poll_deadline {
        thread::sleep(Duration::from_millis(25));
    }
    let final_os_helpers = ctx.sampler.live_helper_pids().len();
    let final_host_zero = ctx
        .send_cmd(&BenchCommand::Status)
        .ok()
        .is_some_and(|(r, _)| {
            r.metrics
                .as_ref()
                .is_some_and(|m| m.js_runtimes == 0 && m.helper_processes == 0)
        });
    let final_cleanup_zero = final_os_helpers == 0 && final_host_zero;

    if !(host_survived && recovered_to_static && manual_retry_succeeded && final_cleanup_zero) {
        ctx.assertion_failures.push(format!(
            "helper kill recovery incomplete (pid={victim_pid}, survived={host_survived}, static={recovered_to_static}, retry={manual_retry_succeeded}, zero={final_cleanup_zero})"
        ));
    }

    HelperKillRecoveryResult {
        attempted: true,
        killed_helper_pid: Some(victim_pid),
        host_survived,
        recovered_to_static,
        manual_retry_succeeded,
        final_cleanup_zero,
        detail: format!(
            "killed helper PID {victim_pid}; host_survived={host_survived}, recovered_to_static={recovered_to_static}, manual_retry={manual_retry_succeeded}, final_zero={final_cleanup_zero}"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sampler::{ProcessKey, ProcessRole, ProcessSample};
    use std::collections::{BTreeMap, HashMap};

    struct FakeHost {
        retain_all: bool,
        tabs: HashMap<usize, TargetTabState>,
        active: Option<usize>,
        warm: Option<usize>,
        interactive_active: bool,
        helper_starts: u64,
        promise_clicks: usize,
        start_helper_on_close: bool,
        stale_dropped: u64,
        frames: u64,
        layouts: u64,
        paints: u64,
        helper_alive_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    impl FakeHost {
        fn new(
            retain_all: bool,
            helper_alive_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
        ) -> Self {
            Self {
                retain_all,
                tabs: HashMap::new(),
                active: None,
                warm: None,
                interactive_active: false,
                helper_starts: 0,
                promise_clicks: 0,
                start_helper_on_close: false,
                stale_dropped: 0,
                frames: 0,
                layouts: 0,
                paints: 0,
                helper_alive_flag,
            }
        }

        fn snapshot(&self) -> HtmlMetricsSnapshot {
            let mut active_docs = 0;
            let mut warm_docs = 0;
            let mut cold_tabs = 0;
            for &st in self.tabs.values() {
                match st {
                    TargetTabState::Active => active_docs += 1,
                    TargetTabState::Warm | TargetTabState::PausedScript => warm_docs += 1,
                    TargetTabState::Cold => cold_tabs += 1,
                    _ => {}
                }
            }
            let helper_live = self.interactive_active
                && self
                    .helper_alive_flag
                    .load(std::sync::atomic::Ordering::Relaxed);
            HtmlMetricsSnapshot {
                scenario: "test".to_owned(),
                phase: "active".to_owned(),
                run: 1,
                active_docs,
                warm_docs,
                cold_tabs,
                js_runtimes: usize::from(helper_live),
                pending_scenes: 0,
                full_viewport_readbacks: 0,
                decoded_live_bytes: Some(if self.active.is_some() {
                    4 * 1_048_576
                } else {
                    0
                }),
                scene_live_bytes: Some(if self.active.is_some() { 1_048_576 } else { 0 }),
                stale_replies_dropped: self.stale_dropped,
                helper_processes: usize::from(helper_live),
                helper_starts: self.helper_starts,
                layouts: self.layouts,
                frames: self.frames,
                paints: self.paints,
                viewport_physical_px: self.active.map(|_| [1920, 1080]),
                device_scale_milli: self.active.map(|_| 1000),
                ..HtmlMetricsSnapshot::default()
            }
        }

        fn activate(&mut self, tab: usize) -> (TargetTabState, f64) {
            let pre_state = *self.tabs.get(&tab).unwrap_or(&TargetTabState::Cold);
            if let Some(prev) = self.active
                && prev != tab
            {
                if self.retain_all {
                    self.tabs.insert(prev, TargetTabState::Warm);
                } else {
                    if let Some(old_warm) = self.warm.take()
                        && old_warm != tab
                    {
                        self.tabs.insert(old_warm, TargetTabState::Cold);
                    }
                    self.tabs.insert(prev, TargetTabState::Warm);
                    self.warm = Some(prev);
                }
            }
            if self.warm == Some(tab) {
                self.warm = None;
            }
            self.tabs.insert(tab, TargetTabState::Active);
            self.active = Some(tab);
            self.frames += 1;
            self.layouts += 1;
            self.paints += 1;
            let ms = match pre_state {
                TargetTabState::Warm => 18.0,
                TargetTabState::Cold => 95.0,
                _ => 2.0,
            };
            (pre_state, ms)
        }
    }

    impl HostSession for FakeHost {
        fn pid(&self) -> u32 {
            4242
        }

        fn send(&mut self, cmd: &BenchCommand, _timeout: Duration) -> Result<BenchReply> {
            let mut state_str: Option<String> = None;
            let mut elapsed_ms = 1.0;
            let mut error: Option<String> = None;

            if self.interactive_active
                && !self
                    .helper_alive_flag
                    .load(std::sync::atomic::Ordering::Relaxed)
            {
                // Detect killed helper and recover cleanly to static.
                self.interactive_active = false;
            }

            match cmd {
                BenchCommand::Status => {}
                BenchCommand::Open(n) | BenchCommand::Switch(n) => {
                    let (st, ms) = self.activate(*n);
                    state_str = Some(st.as_str().to_owned());
                    elapsed_ms = ms;
                }
                BenchCommand::Fast(n) => {
                    let pre = *self.tabs.get(n).unwrap_or(&TargetTabState::Cold);
                    state_str = Some(pre.as_str().to_owned());
                    self.stale_dropped += 1;
                    elapsed_ms = 0.5;
                }
                BenchCommand::Scroll(_) | BenchCommand::Zoom(_) | BenchCommand::Theme => {
                    self.frames += 1;
                    self.paints += 1;
                    elapsed_ms = 4.0;
                }
                BenchCommand::CloseAll => {
                    if self.start_helper_on_close {
                        self.helper_starts += 1;
                    }
                    self.tabs.clear();
                    self.active = None;
                    self.warm = None;
                    self.interactive_active = false;
                    self.helper_alive_flag
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                    elapsed_ms = 6.0;
                }
                BenchCommand::Interactive => {
                    self.interactive_active = true;
                    self.helper_starts += 1;
                    self.helper_alive_flag
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    elapsed_ms = 32.0;
                }
                BenchCommand::Click | BenchCommand::Input | BenchCommand::Promise => {
                    if !self.interactive_active {
                        error = Some("ScriptUnavailable".to_owned());
                    } else if cmd == &BenchCommand::Promise {
                        self.promise_clicks += 1;
                    }
                    elapsed_ms = 2.0;
                }
                BenchCommand::Stop => {
                    self.interactive_active = false;
                    self.helper_alive_flag
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                    elapsed_ms = 8.0;
                }
                BenchCommand::Quit => {}
            }

            Ok(BenchReply {
                metrics: Some(self.snapshot()),
                error,
                state: state_str,
                elapsed_ms: Some(elapsed_ms),
            })
        }

        fn is_alive(&mut self) -> bool {
            true
        }

        fn drain_logs(&mut self) -> Vec<String> {
            Vec::new()
        }

        fn shutdown(&mut self, _timeout: Duration) -> Result<()> {
            Ok(())
        }
    }

    struct FakeSampler {
        helper_alive_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
        cpu_ticks: u64,
    }

    impl ProcessSampler for FakeSampler {
        fn sample(&mut self, elapsed_ms: u64) -> Result<OsSample> {
            self.cpu_ticks += 10_000;
            let helper_live = self
                .helper_alive_flag
                .load(std::sync::atomic::Ordering::Relaxed);
            let host_commit = 40 * 1_048_576;
            let helper_commit = if helper_live { 14 * 1_048_576 } else { 0 };
            let total = host_commit + helper_commit;
            let host_key = ProcessKey {
                pid: 4242,
                creation_time_100ns: 1_000,
            };
            let mut processes = vec![ProcessSample {
                key: host_key,
                parent_pid: 1,
                exe_name: "html-gallery.exe".to_owned(),
                image_path: None,
                role: ProcessRole::Host,
                alive: true,
                private_commit_bytes: Some(host_commit),
                private_working_set_bytes: Some(32 * 1_048_576),
                working_set_bytes: Some(42 * 1_048_576),
                gpu_dedicated_bytes: Some(8 * 1_048_576),
                gpu_shared_bytes: Some(2 * 1_048_576),
                total_cpu_100ns: self.cpu_ticks,
            }];
            if helper_live {
                processes.push(ProcessSample {
                    key: ProcessKey {
                        pid: 9999,
                        creation_time_100ns: 2_000,
                    },
                    parent_pid: 4242,
                    exe_name: "gpui-html-script-host.exe".to_owned(),
                    image_path: None,
                    role: ProcessRole::Helper,
                    alive: true,
                    private_commit_bytes: Some(helper_commit),
                    private_working_set_bytes: Some(10 * 1_048_576),
                    working_set_bytes: Some(12 * 1_048_576),
                    gpu_dedicated_bytes: Some(0),
                    gpu_shared_bytes: Some(0),
                    total_cpu_100ns: 5_000,
                });
            }
            Ok(OsSample {
                elapsed_ms,
                host_alive: true,
                host_private_commit_bytes: Some(host_commit),
                helper_private_commit_bytes: Some(helper_commit),
                total_private_commit_bytes: Some(total),
                private_working_set_bytes: Some(32 * 1_048_576),
                working_set_bytes: Some(42 * 1_048_576),
                gpu_dedicated_bytes: Some(8 * 1_048_576),
                gpu_shared_bytes: Some(2 * 1_048_576),
                live_helper_processes: usize::from(helper_live),
                live_child_processes: usize::from(helper_live),
                cumulative_cpu_100ns: self.cpu_ticks,
                processes,
                unattributed: Vec::new(),
                notes: Vec::new(),
            })
        }

        fn live_helper_pids(&mut self) -> Vec<u32> {
            if self
                .helper_alive_flag
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                vec![9999]
            } else {
                Vec::new()
            }
        }

        fn force_kill_pid(&mut self, pid: u32) -> Result<()> {
            assert_eq!(pid, 9999);
            self.helper_alive_flag
                .store(false, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        }

        fn observed_processes(&self) -> BTreeMap<ProcessKey, String> {
            let mut m = BTreeMap::new();
            m.insert(
                ProcessKey {
                    pid: 4242,
                    creation_time_100ns: 1_000,
                },
                "html-gallery.exe".to_owned(),
            );
            m
        }
    }

    fn tiny_quick_timing() -> TimingProfile {
        TimingProfile {
            mode: RunMode::Quick,
            sample_interval_ms: 50,
            command_timeout_ms: 2_000,
            baseline_wait_ms: 10,
            baseline_measure_ms: 5,
            single_page_wait_ms: 10,
            single_page_measure_ms: 5,
            warm_window_start_ms: 0,
            warm_window_end_ms: 10,
            settled_window_start_ms: 10,
            settled_window_end_ms: 20,
            idle_zero_check_ms: 10,
            switch_count: 12,
            fast_switch_count: 6,
            fast_switch_interval_ms: 1,
            image_scroll_duration_ms: 15,
            image_scroll_step_ms: 5,
            interactive_cycles: 2,
            interactive_hold_ms: 10,
            interactive_pause_ms: 10,
            run_helper_kill_test: true,
            reclaim_rounds: 3,
            reclaim_wait_ms: 10,
            reclaim_measure_ms: 5,
            reclaim_open_hold_ms: 5,
        }
    }

    #[test]
    fn missing_control_corpus_never_substitutes_the_main_pages() {
        let base = Path::new("unpopulated-fixtures");
        for group in [BenchGroup::ControlSixBlank, BenchGroup::ControlSixIdentical] {
            assert_eq!(
                group.resolve_fixtures_dir(base),
                base.join("controls").join(group.scenario_name())
            );
        }
    }

    #[test]
    fn schedule_interleaves_b_c_d_groups() {
        let sched = build_schedule(ScenarioSelector::All, false, false, 2);
        let labels: Vec<String> = sched.iter().map(ScheduledRun::label).collect();
        assert_eq!(labels, vec!["B#1", "C#1", "D#1", "B#2", "C#2", "D#2"]);
        assert!(sched[0].retain_all);
        assert!(!sched[1].retain_all);
        assert!(sched[2].interactive);
    }

    #[test]
    fn detects_static_launch_after_interactive_stop() {
        let helper_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut host = FakeHost::new(false, std::sync::Arc::clone(&helper_flag));
        host.start_helper_on_close = true;
        let mut sampler = FakeSampler {
            helper_alive_flag: helper_flag,
            cpu_ticks: 0,
        };
        let timing = TimingProfile {
            run_helper_kill_test: false,
            interactive_cycles: 1,
            reclaim_rounds: 1,
            ..tiny_quick_timing()
        };
        let scheduled = build_schedule(ScenarioSelector::InteractiveCycle, false, false, 1)[0];
        let artifacts = execute_run(scheduled, &timing, 8, &mut host, &mut sampler);
        assert!(artifacts.summary.valid);
        assert_eq!(host.helper_starts, 2);
        assert_eq!(artifacts.summary.static_helper_starts, 1);
    }

    #[test]
    fn executes_full_group_d_quick_run_and_fault_recovery() {
        let helper_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut host = FakeHost::new(false, std::sync::Arc::clone(&helper_flag));
        let mut sampler = FakeSampler {
            helper_alive_flag: helper_flag,
            cpu_ticks: 0,
        };
        let timing = tiny_quick_timing();
        let scheduled = ScheduledRun {
            group: BenchGroup::GroupD,
            run_index: 1,
            retain_all: false,
            interactive: true,
        };

        let artifacts = execute_run(scheduled, &timing, 8, &mut host, &mut sampler);
        assert!(
            artifacts.summary.valid,
            "run failed: {:?}",
            artifacts.summary.failure_reason
        );
        assert!(
            artifacts.summary.assertion_failures.is_empty(),
            "unexpected assertion failures: {:?}",
            artifacts.summary.assertion_failures
        );
        assert_eq!(artifacts.summary.page_open_steps.len(), 6);
        assert_eq!(artifacts.summary.preview, Some(Preview::MAIN));
        let mut samples = artifacts.samples.clone();
        let active = samples
            .iter()
            .position(|s| s.host_metrics_fresh && s.snapshot.active_docs > 0)
            .unwrap();
        samples[active].snapshot.device_scale_milli = Some(1250);
        assert_eq!(Preview::measure(&samples), None, "mixed DPI");
        samples[active].snapshot.device_scale_milli = None;
        assert_eq!(Preview::measure(&samples), None, "missing DPI");
        assert!(
            artifacts.summary.image_scroll_duration_ms.unwrap() >= timing.image_scroll_duration_ms
        );
        assert_eq!(artifacts.summary.interactive_cycles.len(), 2);
        assert_eq!(artifacts.summary.reclaim_rounds.len(), 3);
        assert_eq!(artifacts.summary.static_helper_starts, 0);
        assert_eq!(host.helper_starts, 4);
        assert_eq!(host.promise_clicks, timing.interactive_cycles);
        let recovery = artifacts
            .summary
            .helper_kill_recovery
            .expect("helper kill test should run");
        assert!(recovery.attempted);
        assert!(recovery.host_survived);
        assert!(recovery.recovered_to_static);
        assert!(recovery.manual_retry_succeeded);
        assert!(recovery.final_cleanup_zero);

        // Verify warm and cold switches were both captured in the 12-hop cycle.
        let warm_cnt = artifacts
            .summary
            .switch_events
            .iter()
            .filter(|e| !e.is_fast && e.pre_state == TargetTabState::Warm)
            .count();
        let cold_cnt = artifacts
            .summary
            .switch_events
            .iter()
            .filter(|e| !e.is_fast && e.pre_state == TargetTabState::Cold)
            .count();
        assert!(
            warm_cnt > 0 && cold_cnt > 0,
            "warm={warm_cnt} cold={cold_cnt}"
        );
    }
}
