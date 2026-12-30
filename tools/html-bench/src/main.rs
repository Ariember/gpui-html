//! Windows six-tab benchmark harness for `gpui-html` (`tools/html-bench`).
//!
//! Drives a real Release host (`html-gallery --bench` or custom `--host`), samples Windows
//! `PrivateUsage`, `PrivateWorkingSetSize`, PDH GPU Dedicated/Shared memory, and cumulative CPU
//! (including exited child helper processes), executes the standardized 6-step script from
//! `docs/verification/windows-benchmark.md`, and exports JSONL / CSV / JSON / Markdown / anomaly
//! artifacts.

mod protocol;
mod report;
mod runner;
mod sampler;
mod scenarios;
mod stats;

use anyhow::{Context, Result, anyhow};
use gpui_html_protocol::BENCHMARK_SAMPLE_INTERVAL_MS;
use report::{
    BenchmarkReport, CorpusVerification, format_schedule, verify_corpus_manifest,
    write_all_artifacts,
};
use runner::{HostLaunchConfig, HostSession, ProcessHostSession, resolve_host_binary};
use sampler::{MachineInfo, SampleRecord, collect_machine_info, create_sampler};
use scenarios::{
    BenchGroup, RunMode, ScenarioSelector, ScheduledRun, TimingProfile, build_schedule, execute_run,
};
use stats::{
    GroupSummary, RunSummary, SwitchEvent, aggregate_group, bytes_to_decimal_mb, bytes_to_mib,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const DEFAULT_FORMAL_RUNS: usize = 5;
const DEFAULT_QUICK_RUNS: usize = 1;
const DEFAULT_COMMAND_TIMEOUT_MS: u64 = 30_000;

#[derive(Debug, Clone, PartialEq, Eq)]
struct CliArgs {
    scenario: ScenarioSelector,
    scenario_explicit: bool,
    retain_all: bool,
    interactive: bool,
    runs: Option<usize>,
    out_dir: PathBuf,
    host: Option<PathBuf>,
    fixtures: Option<PathBuf>,
    quick: bool,
    sample_ms: u64,
    command_timeout_ms: u64,
    extra_host_args: Vec<String>,
    verify_manifest: bool,
    show_help: bool,
}

impl Default for CliArgs {
    fn default() -> Self {
        Self {
            scenario: ScenarioSelector::SixStatic,
            scenario_explicit: false,
            retain_all: false,
            interactive: false,
            runs: None,
            out_dir: PathBuf::from("target/html-report"),
            host: None,
            fixtures: None,
            quick: false,
            sample_ms: BENCHMARK_SAMPLE_INTERVAL_MS,
            command_timeout_ms: DEFAULT_COMMAND_TIMEOUT_MS,
            extra_host_args: Vec::new(),
            verify_manifest: true,
            show_help: false,
        }
    }
}

impl CliArgs {
    fn effective_runs(&self) -> usize {
        self.runs.unwrap_or(if self.quick {
            DEFAULT_QUICK_RUNS
        } else {
            DEFAULT_FORMAL_RUNS
        })
    }

    fn effective_mode(&self) -> RunMode {
        if self.quick {
            RunMode::Quick
        } else {
            RunMode::Formal
        }
    }
}

fn parse_cli_args<I, S>(iter: I) -> Result<CliArgs>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let raw: Vec<String> = iter.into_iter().map(|s| s.as_ref().to_owned()).collect();
    let mut cfg = CliArgs::default();
    let mut i = 0usize;

    while i < raw.len() {
        let arg = &raw[i];
        let (flag, inline_val) = match arg.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k, Some(v)),
            _ => (arg.as_str(), None),
        };

        let next_value = |idx: &mut usize, inline: Option<&str>, name: &str| -> Result<String> {
            if let Some(v) = inline {
                return Ok(v.to_owned());
            }
            *idx += 1;
            raw.get(*idx)
                .cloned()
                .ok_or_else(|| anyhow!("missing value for `{name}`"))
        };

        match flag {
            "-h" | "--help" => {
                cfg.show_help = true;
                return Ok(cfg);
            }
            "--scenario" => {
                let val = next_value(&mut i, inline_val, "--scenario")?;
                cfg.scenario = ScenarioSelector::parse(&val)?;
                cfg.scenario_explicit = true;
            }
            "--retain-all" => {
                cfg.retain_all = true;
            }
            "--interactive" => {
                cfg.interactive = true;
            }
            "--quick" => {
                cfg.quick = true;
            }
            "--no-verify-manifest" => {
                cfg.verify_manifest = false;
            }
            "--runs" => {
                let val = next_value(&mut i, inline_val, "--runs")?;
                let parsed: usize = val
                    .parse()
                    .with_context(|| format!("invalid integer for --runs: `{val}`"))?;
                if parsed == 0 {
                    return Err(anyhow!("--runs must be >= 1"));
                }
                cfg.runs = Some(parsed);
            }
            "--out" => {
                let val = next_value(&mut i, inline_val, "--out")?;
                cfg.out_dir = PathBuf::from(val);
            }
            "--host" => {
                let val = next_value(&mut i, inline_val, "--host")?;
                cfg.host = Some(PathBuf::from(val));
            }
            "--fixtures" => {
                let val = next_value(&mut i, inline_val, "--fixtures")?;
                cfg.fixtures = Some(PathBuf::from(val));
            }
            "--sample-ms" => {
                let val = next_value(&mut i, inline_val, "--sample-ms")?;
                let parsed: u64 = val
                    .parse()
                    .with_context(|| format!("invalid integer for --sample-ms: `{val}`"))?;
                if parsed < 50 {
                    return Err(anyhow!("--sample-ms must be >= 50"));
                }
                cfg.sample_ms = parsed;
            }
            "--command-timeout-ms" => {
                let val = next_value(&mut i, inline_val, "--command-timeout-ms")?;
                let parsed: u64 = val.parse().with_context(|| {
                    format!("invalid integer for --command-timeout-ms: `{val}`")
                })?;
                if parsed < 1_000 {
                    return Err(anyhow!("--command-timeout-ms must be >= 1000"));
                }
                cfg.command_timeout_ms = parsed;
            }
            "--extra-host-arg" => {
                let val = next_value(&mut i, inline_val, "--extra-host-arg")?;
                cfg.extra_host_args.push(val);
            }
            unknown => {
                return Err(anyhow!(
                    "unknown argument `{unknown}` (pass `--help` for usage)"
                ));
            }
        }
        i += 1;
    }

    if cfg.interactive && !cfg.scenario_explicit {
        cfg.scenario = ScenarioSelector::InteractiveCycle;
    }
    Ok(cfg)
}

fn print_usage() {
    println!(
        r#"html-bench — Windows six-tab benchmark & verification harness for gpui-html

USAGE:
  html-bench [OPTIONS]

OPTIONS:
  --scenario <NAME>          Scenario: six-static (default), interactive-cycle,
                             six-blank, six-identical, controls, all (interleaved B/C/D)
  --retain-all               Pass --retain-all to host (switches six-static to Group B)
  --interactive              Pass --interactive to host (loads 06-interactive/benchmark.html)
  --runs <N>                 Independent runs per group (default: 5 formal, 1 --quick)
  --out <DIR>                Output directory for JSONL/CSV/JSON/Markdown/logs
                             (default: target/html-report)
  --host <PATH>              Path to host executable (default: auto-resolve html-gallery)
  --fixtures <DIR>           Path to offline fixtures directory (default: fixtures/html)
  --quick                    Compress waits/switches/rounds for fast verification
                             (explicitly tagged non-official in all outputs)
  --sample-ms <MS>           OS sampling interval in ms (default: 250, min: 50)
  --command-timeout-ms <MS>  Per-command timeout in ms (default: 30000)
  --extra-host-arg <ARG>     Extra argument forwarded to the host (repeatable)
  --no-verify-manifest       Skip per-file SHA-256 verification of manifest.json
  -h, --help                 Show this help message

EXAMPLES:
  cargo run --locked --release -p html-bench -- --scenario six-static --runs 5 --out target/html-report
  cargo run --locked --release -p html-bench -- --scenario six-static --retain-all --runs 5 --out target/html-retain-all
  cargo run --locked --release -p html-bench -- --scenario interactive-cycle --runs 5 --out target/html-interactive
  cargo run --locked --release -p html-bench -- --scenario all --quick --out target/html-quick"#
    );
}

fn resolve_fixtures_dir(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        if !p.is_dir() {
            return Err(anyhow!(
                "explicit --fixtures directory does not exist: {}",
                p.display()
            ));
        }
        return Ok(p.canonicalize().unwrap_or_else(|_| p.to_path_buf()));
    }

    let cwd = std::env::current_dir().context("failed reading current working directory")?;
    let mut cursor: Option<&Path> = Some(cwd.as_path());
    for _ in 0..4 {
        let Some(dir) = cursor else { break };
        let candidate = dir.join("fixtures").join("html");
        if candidate.is_dir() {
            return Ok(candidate.canonicalize().unwrap_or(candidate));
        }
        cursor = dir.parent();
    }

    Err(anyhow!(
        "could not locate `fixtures/html` from `{}` or its parent directories; pass `--fixtures <dir>`",
        cwd.display()
    ))
}

fn evaluate_official_eligibility(
    mode: RunMode,
    runs_per_group: usize,
    machine: &MachineInfo,
    corpus: &CorpusVerification,
) -> (bool, Vec<String>) {
    let mut reasons = Vec::new();
    if mode == RunMode::Quick {
        reasons.push(
            "--quick 模式压缩了等待时长、切换次数与回收轮数（仅用于快速验证，不可替代正式成绩）"
                .to_owned(),
        );
    }
    if runs_per_group < DEFAULT_FORMAL_RUNS {
        reasons.push(format!(
            "每组仅运行 {runs_per_group} 轮，低于正式验收要求的至少 {DEFAULT_FORMAL_RUNS} 轮"
        ));
    }
    if machine.host_build_profile == "debug" {
        reasons.push(
            "宿主二进制位于 debug 构建目录（规范严禁比较 Debug 与 Release，正式验收必须使用 Release）"
                .to_owned(),
        );
    }
    if !corpus.is_clean() {
        reasons.push(format!(
            "语料清单 SHA-256 校验存在 {} 处不匹配",
            corpus.mismatches.len()
        ));
    }
    (reasons.is_empty(), reasons)
}

fn failed_run_summary(scheduled: ScheduledRun, mode: RunMode, reason: String) -> RunSummary {
    RunSummary {
        run_mode: mode.as_str().to_owned(),
        group: scheduled.group.code().to_owned(),
        scenario: scheduled.group.scenario_name().to_owned(),
        run: scheduled.run_index,
        retain_all: scheduled.retain_all,
        interactive_flag: scheduled.interactive,
        valid: false,
        failure_reason: Some(reason),
        total_duration_ms: 0,
        sample_count: 0,
        c0_bytes: None,
        delta1_bytes: None,
        delta6_warm_bytes: None,
        delta6_settled_bytes: None,
        incremental_per_tab_bytes: None,
        peak_commit_bytes: None,
        peak_delta_bytes: None,
        private_working_set_settled_bytes: None,
        private_working_set_peak_bytes: None,
        gpu_dedicated_settled_bytes: None,
        gpu_dedicated_peak_bytes: None,
        gpu_shared_settled_bytes: None,
        gpu_shared_peak_bytes: None,
        run_cpu_single_core_pct: None,
        run_cpu_machine_pct: None,
        idle_check: None,
        max_pending_scenes: 0,
        max_full_viewport_readbacks: 0,
        static_helper_starts: 0,
        static_max_helper_processes_host: 0,
        static_max_helper_processes_os: 0,
        static_max_js_runtimes: 0,
        warm_phase_active_docs: None,
        warm_phase_warm_docs: None,
        warm_phase_cold_tabs: None,
        settled_phase_active_docs: None,
        settled_phase_warm_docs: None,
        settled_phase_cold_tabs: None,
        fast_switch_stale_dropped_delta: 0,
        page_open_steps: Vec::new(),
        switch_events: Vec::new(),
        interactive_cycles: Vec::new(),
        helper_kill_recovery: None,
        reclaim_rounds: Vec::new(),
        reclaim_drift_6_10_vs_2_5_bytes: None,
        reclaim_drift_short_bytes: None,
        assertion_failures: Vec::new(),
        observed_processes: BTreeMap::new(),
        unattributed_processes: Vec::new(),
        notes: Vec::new(),
    }
}

fn run_single_scheduled(
    scheduled: ScheduledRun,
    host_binary: &Path,
    base_fixtures: &Path,
    extra_host_args: &[String],
    timing: &TimingProfile,
    logical_cores: u32,
) -> (RunSummary, Vec<SampleRecord>, Vec<String>) {
    let fixtures_dir = scheduled.group.resolve_fixtures_dir(base_fixtures);
    let launch = HostLaunchConfig {
        host_binary: host_binary.to_path_buf(),
        fixtures_dir,
        retain_all: scheduled.retain_all,
        interactive: scheduled.interactive,
        extra_args: extra_host_args.to_vec(),
        working_dir: None,
    };

    let mut host = match ProcessHostSession::spawn(&launch) {
        Ok(h) => h,
        Err(err) => {
            let msg = format!("host spawn failed: {err:#}");
            return (
                failed_run_summary(scheduled, timing.mode, msg.clone()),
                Vec::new(),
                vec![format!("[{}] {msg}", scheduled.label())],
            );
        }
    };

    let mut sampler = match create_sampler(host.pid()) {
        Ok(s) => s,
        Err(err) => {
            let _ = host.shutdown(std::time::Duration::from_secs(2));
            let msg = format!(
                "process sampler init failed for PID {}: {err:#}",
                host.pid()
            );
            return (
                failed_run_summary(scheduled, timing.mode, msg.clone()),
                Vec::new(),
                vec![format!("[{}] {msg}", scheduled.label())],
            );
        }
    };

    let artifacts = execute_run(scheduled, timing, logical_cores, &mut host, &mut *sampler);
    (artifacts.summary, artifacts.samples, artifacts.host_logs)
}

fn main() -> Result<()> {
    let raw_cmdline: Vec<String> = std::env::args().collect();
    let cli = parse_cli_args(raw_cmdline.iter().skip(1))?;
    if cli.show_help {
        print_usage();
        return Ok(());
    }

    let mode = cli.effective_mode();
    let runs_per_group = cli.effective_runs();
    let timing = match mode {
        RunMode::Formal => TimingProfile::formal(cli.sample_ms, cli.command_timeout_ms),
        RunMode::Quick => TimingProfile::quick(cli.sample_ms, cli.command_timeout_ms),
    };

    let host_binary = resolve_host_binary(cli.host.as_deref())?;
    let fixtures_dir = resolve_fixtures_dir(cli.fixtures.as_deref())?;
    let machine = collect_machine_info(&host_binary);
    let corpus = verify_corpus_manifest(&fixtures_dir, cli.verify_manifest)?;
    let (official_eligible, disqualification_reasons) =
        evaluate_official_eligibility(mode, runs_per_group, &machine, &corpus);

    let schedule = build_schedule(
        cli.scenario,
        cli.retain_all,
        cli.interactive,
        runs_per_group,
    );
    let execution_order = format_schedule(&schedule);

    println!(
        "[html-bench] mode={} official_eligible={} scenario={} runs_per_group={}",
        mode.as_str(),
        official_eligible,
        cli.scenario.as_str(),
        runs_per_group
    );
    println!(
        "[html-bench] host={} (profile={}, script_host_present={})",
        machine.host_binary_path, machine.host_build_profile, machine.script_host_present
    );
    println!(
        "[html-bench] fixtures={} (corpus_id={}, verified={}/{})",
        corpus.fixtures_dir, corpus.corpus_id, corpus.verified_files, corpus.total_files
    );
    if !disqualification_reasons.is_empty() {
        for r in &disqualification_reasons {
            println!("[html-bench] NOTE (non-official): {r}");
        }
    }

    let mut all_samples: Vec<SampleRecord> = Vec::new();
    let mut all_switches: Vec<SwitchEvent> = Vec::new();
    let mut all_runs: Vec<RunSummary> = Vec::with_capacity(schedule.len());
    let mut anomalies: Vec<String> = Vec::new();

    for m in &corpus.mismatches {
        anomalies.push(format!("[corpus] manifest mismatch: {m}"));
    }

    for scheduled in &schedule {
        println!(
            "[html-bench] starting {} (scenario={}, retain_all={}, interactive={})...",
            scheduled.label(),
            scheduled.group.scenario_name(),
            scheduled.retain_all,
            scheduled.interactive
        );

        let (summary, samples, host_logs) = run_single_scheduled(
            *scheduled,
            &host_binary,
            &fixtures_dir,
            &cli.extra_host_args,
            &timing,
            machine.logical_cores,
        );

        if let Some(reason) = &summary.failure_reason {
            anomalies.push(format!("[{}] RUN FAILED: {reason}", scheduled.label()));
        }
        for af in &summary.assertion_failures {
            anomalies.push(format!("[{}] ASSERTION: {af}", scheduled.label()));
        }
        for u in &summary.unattributed_processes {
            anomalies.push(format!(
                "[{}] UNATTRIBUTED PROCESS: pid={} ppid={} exe={} ({})",
                scheduled.label(),
                u.pid,
                u.parent_pid,
                u.exe_name,
                u.reason
            ));
        }
        for line in &host_logs {
            anomalies.push(format!("[{}] {line}", scheduled.label()));
        }

        println!(
            "[html-bench] finished {}: valid={} duration={}ms samples={} Δ1={} Δ6_settled={} peak_Δ={} assertions_failed={}",
            scheduled.label(),
            summary.valid,
            summary.total_duration_ms,
            summary.sample_count,
            summary
                .delta1_bytes
                .map(|b| format!("{:.2} MB", bytes_to_decimal_mb(b)))
                .unwrap_or_else(|| "null".to_owned()),
            summary
                .delta6_settled_bytes
                .map(|b| format!("{:.2} MiB", bytes_to_mib(b)))
                .unwrap_or_else(|| "null".to_owned()),
            summary
                .peak_delta_bytes
                .map(|b| format!("{:.2} MiB", bytes_to_mib(b)))
                .unwrap_or_else(|| "null".to_owned()),
            summary.assertion_failures.len(),
        );

        all_switches.extend(summary.switch_events.iter().cloned());
        all_samples.extend(samples);
        all_runs.push(summary);
    }

    // Preserve unique group ordering from the schedule.
    let mut distinct_groups: Vec<(BenchGroup, bool, bool)> = Vec::new();
    for s in &schedule {
        if !distinct_groups.iter().any(|(g, _, _)| *g == s.group) {
            distinct_groups.push((s.group, s.retain_all, s.interactive));
        }
    }

    let mut group_summaries: Vec<GroupSummary> = Vec::with_capacity(distinct_groups.len());
    for (group, retain_all, interactive) in distinct_groups {
        let code = group.code();
        let matching: Vec<&RunSummary> = all_runs.iter().filter(|r| r.group == code).collect();
        group_summaries.push(aggregate_group(
            code,
            group.label(),
            group.scenario_name(),
            retain_all,
            interactive,
            official_eligible,
            &matching,
        ));
    }

    let report = BenchmarkReport {
        run_mode: mode,
        official_eligible,
        disqualification_reasons,
        command_line: raw_cmdline.join(" "),
        scenario_selector: cli.scenario.as_str().to_owned(),
        runs_per_group,
        execution_order,
        out_dir: cli.out_dir.display().to_string(),
        machine,
        corpus,
        groups: group_summaries,
        runs: all_runs,
        anomalies,
    };

    let exported = write_all_artifacts(&cli.out_dir, &report, &all_samples, &all_switches)?;
    println!("[html-bench] artifacts written:");
    println!("  - {}", exported.report_md.display());
    println!("  - {}", exported.summary_csv.display());
    println!("  - {}", exported.runs_csv.display());
    println!("  - {}", exported.summary_json.display());
    println!("  - {}", exported.samples_jsonl.display());
    println!("  - {}", exported.switches_jsonl.display());
    println!("  - {}", exported.anomalies_log.display());

    let failed_total: usize = report.groups.iter().map(|g| g.failed_runs).sum();
    let assertion_count: usize = report
        .runs
        .iter()
        .map(|run| run.assertion_failures.len())
        .sum();
    if assertion_count > 0 {
        return Err(anyhow!(
            "{assertion_count} runtime assertions failed, inspect anomalies and report"
        ));
    }
    if failed_total > 0 {
        return Err(anyhow!(
            "{failed_total} benchmark run(s) failed; inspect {} and {}",
            exported.anomalies_log.display(),
            exported.report_md.display()
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_contract_cli_commands() {
        let c = parse_cli_args([
            "--scenario",
            "six-static",
            "--runs",
            "5",
            "--out",
            "target/html-report",
        ])
        .expect("C group CLI should parse");
        assert_eq!(c.scenario, ScenarioSelector::SixStatic);
        assert!(!c.retain_all);
        assert!(!c.quick);
        assert_eq!(c.effective_runs(), 5);
        assert_eq!(c.out_dir, PathBuf::from("target/html-report"));

        let b = parse_cli_args([
            "--scenario=six-static",
            "--retain-all",
            "--runs=5",
            "--out=target/html-retain-all",
        ])
        .expect("B group CLI should parse");
        assert_eq!(b.scenario, ScenarioSelector::SixStatic);
        assert!(b.retain_all);
        assert_eq!(b.effective_runs(), 5);

        let d = parse_cli_args([
            "--scenario",
            "interactive-cycle",
            "--runs",
            "5",
            "--out",
            "target/html-interactive",
        ])
        .expect("D group CLI should parse");
        assert_eq!(d.scenario, ScenarioSelector::InteractiveCycle);
        assert_eq!(d.effective_runs(), 5);

        let q = parse_cli_args(["--scenario", "all", "--quick"]).expect("quick CLI should parse");
        assert!(q.quick);
        assert_eq!(q.effective_mode(), RunMode::Quick);
        assert_eq!(q.effective_runs(), 1);

        let q_override = parse_cli_args(["--quick", "--runs", "2"])
            .expect("quick CLI with explicit runs should parse");
        assert!(q_override.quick);
        assert_eq!(q_override.effective_runs(), 2);
    }

    #[test]
    fn rejects_invalid_cli_arguments() {
        assert!(parse_cli_args(["--runs", "0"]).is_err());
        assert!(parse_cli_args(["--sample-ms", "10"]).is_err());
        assert!(parse_cli_args(["--scenario", "nonexistent"]).is_err());
        assert!(parse_cli_args(["--unknown-flag"]).is_err());
    }

    #[test]
    fn official_eligibility_rejects_quick_debug_and_low_runs() {
        let mut machine = MachineInfo {
            host_build_profile: "release".to_owned(),
            ..MachineInfo::default()
        };
        let corpus = CorpusVerification {
            fixtures_dir: "fixtures/html".to_owned(),
            manifest_path: None,
            manifest_sha256: None,
            corpus_id: "gpui-html-win-6tab-v1".to_owned(),
            corpus_kind: "synthetic".to_owned(),
            seed: Some(20260401),
            corpus_tree_sha256: None,
            computed_tree_sha256: "ab".repeat(32),
            total_files: 1,
            verified_files: 1,
            mismatches: Vec::new(),
        };

        let (ok, reasons) = evaluate_official_eligibility(RunMode::Formal, 5, &machine, &corpus);
        assert!(ok, "formal 5-run release should be eligible: {reasons:?}");

        let (ok_quick, reasons_quick) =
            evaluate_official_eligibility(RunMode::Quick, 5, &machine, &corpus);
        assert!(!ok_quick);
        assert!(reasons_quick.iter().any(|r| r.contains("--quick")));

        machine.host_build_profile = "debug".to_owned();
        let (ok_dbg, reasons_dbg) =
            evaluate_official_eligibility(RunMode::Formal, 5, &machine, &corpus);
        assert!(!ok_dbg);
        assert!(reasons_dbg.iter().any(|r| r.contains("debug")));
    }
}
