//! Corpus manifest SHA-256 verification and JSONL / CSV / JSON / Markdown / anomaly log exporters.
//!
//! Aligns output layout and units strictly with `docs/records/benchmark-report.md` and
//! `docs/verification/windows-benchmark.md`.

use crate::sampler::{MachineInfo, SampleRecord};
use crate::scenarios::{RunMode, ScheduledRun};
use crate::stats::{
    GroupSummary, Preview, RunSummary, SwitchEvent, bytes_to_decimal_mb, bytes_to_mib, u64_to_mib,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

/// Verification summary for `fixtures/html/manifest.json` (or custom corpus directory).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CorpusVerification {
    pub fixtures_dir: String,
    pub manifest_path: Option<String>,
    pub manifest_sha256: Option<String>,
    pub corpus_id: String,
    pub corpus_kind: String,
    pub seed: Option<u64>,
    pub corpus_tree_sha256: Option<String>,
    pub computed_tree_sha256: String,
    pub total_files: usize,
    pub verified_files: usize,
    pub mismatches: Vec<String>,
}

impl CorpusVerification {
    pub fn is_clean(&self) -> bool {
        self.mismatches.is_empty()
    }
}

/// Computes SHA-256 hex digest of a byte slice.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Verifies `fixtures/html/manifest.json` (when present) and hashes all tracked corpus files.
pub fn verify_corpus_manifest(
    fixtures_dir: &Path,
    verify_hashes: bool,
) -> Result<CorpusVerification> {
    let manifest_candidate = find_manifest(fixtures_dir);
    if let Some((manifest_root, manifest_path)) = manifest_candidate {
        let raw = fs::read(&manifest_path)
            .with_context(|| format!("failed reading manifest {}", manifest_path.display()))?;
        let manifest_sha256 = sha256_hex(&raw);
        let value: serde_json::Value = serde_json::from_slice(&raw)
            .with_context(|| format!("failed parsing JSON manifest {}", manifest_path.display()))?;

        let corpus_id = value
            .get("corpus_id")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_owned();
        let corpus_kind = value
            .get("corpus_kind")
            .and_then(|v| v.as_str())
            .unwrap_or("synthetic")
            .to_owned();
        let seed = value.get("seed").and_then(|v| v.as_u64());
        let corpus_tree_sha256 = value
            .get("corpus_tree_sha256")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);

        let files = value
            .get("files")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        let mut verified_files = 0usize;
        let mut mismatches = Vec::new();
        let mut tree_hasher = Sha256::new();

        for entry in &files {
            let Some(rel_path) = entry.get("path").and_then(|v| v.as_str()) else {
                continue;
            };
            let full_path = manifest_root.join(rel_path);
            if !verify_hashes {
                tree_hasher.update(rel_path.as_bytes());
                tree_hasher.update(b"\n");
                continue;
            }
            match fs::read(&full_path) {
                Ok(data) => {
                    let actual_len = data.len() as u64;
                    let actual_sha = sha256_hex(&data);
                    tree_hasher.update(rel_path.as_bytes());
                    tree_hasher.update(b":");
                    tree_hasher.update(actual_sha.as_bytes());
                    tree_hasher.update(b"\n");

                    let expected_len = entry.get("size_bytes").and_then(|v| v.as_u64());
                    let expected_sha = entry.get("sha256").and_then(|v| v.as_str());
                    let len_ok = expected_len == Some(actual_len);
                    let sha_ok = expected_sha.is_some_and(|e| e.eq_ignore_ascii_case(&actual_sha));
                    if len_ok && sha_ok {
                        verified_files += 1;
                    } else {
                        mismatches.push(format!(
                            "{rel_path}: expected size={expected_len:?} sha={expected_sha:?}, got size={actual_len} sha={actual_sha}"
                        ));
                    }
                }
                Err(err) => {
                    mismatches.push(format!("{rel_path}: missing/unreadable ({err})"));
                }
            }
        }

        let tree_digest = tree_hasher.finalize();
        let mut computed_tree_sha256 = String::with_capacity(64);
        for b in tree_digest {
            let _ = write!(&mut computed_tree_sha256, "{b:02x}");
        }

        return Ok(CorpusVerification {
            fixtures_dir: fixtures_dir.display().to_string(),
            manifest_path: Some(manifest_path.display().to_string()),
            manifest_sha256: Some(manifest_sha256),
            corpus_id,
            corpus_kind,
            seed,
            corpus_tree_sha256,
            computed_tree_sha256,
            total_files: files.len(),
            verified_files,
            mismatches,
        });
    }

    // Fallback: hash directory contents deterministically when no manifest.json exists.
    let mut paths = Vec::new();
    collect_files_recursive(fixtures_dir, &mut paths)?;
    paths.sort();
    let mut tree_hasher = Sha256::new();
    let mut verified_files = 0usize;
    let mut mismatches = Vec::new();
    for path in &paths {
        let rel = path
            .strip_prefix(fixtures_dir)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        if !verify_hashes {
            tree_hasher.update(rel.as_bytes());
            tree_hasher.update(b"\n");
            continue;
        }
        match fs::read(path) {
            Ok(data) => {
                let actual_sha = sha256_hex(&data);
                tree_hasher.update(rel.as_bytes());
                tree_hasher.update(b":");
                tree_hasher.update(actual_sha.as_bytes());
                tree_hasher.update(b"\n");
                verified_files += 1;
            }
            Err(err) => mismatches.push(format!("{rel}: unreadable ({err})")),
        }
    }
    let tree_digest = tree_hasher.finalize();
    let mut computed_tree_sha256 = String::with_capacity(64);
    for b in tree_digest {
        let _ = write!(&mut computed_tree_sha256, "{b:02x}");
    }

    Ok(CorpusVerification {
        fixtures_dir: fixtures_dir.display().to_string(),
        manifest_path: None,
        manifest_sha256: None,
        corpus_id: "custom-directory (no manifest.json)".to_owned(),
        corpus_kind: "custom".to_owned(),
        seed: None,
        corpus_tree_sha256: None,
        computed_tree_sha256,
        total_files: paths.len(),
        verified_files,
        mismatches,
    })
}

fn find_manifest(fixtures_dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let direct = fixtures_dir.join("manifest.json");
    if direct.is_file() {
        return Some((fixtures_dir.to_path_buf(), direct));
    }
    // Check up to two parent levels (e.g., `fixtures/html/controls/six-blank` -> `fixtures/html`).
    let mut cursor = fixtures_dir.parent();
    for _ in 0..2 {
        let dir = cursor?;
        let candidate = dir.join("manifest.json");
        if candidate.is_file() {
            return Some((dir.to_path_buf(), candidate));
        }
        cursor = dir.parent();
    }
    None
}

fn collect_files_recursive(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in
        fs::read_dir(dir).with_context(|| format!("failed reading directory {}", dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_files_recursive(&path, out)?;
        } else if path.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

/// Complete serializable report model exported to `summary.json`, `summary.csv`, and `report.md`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchmarkReport {
    pub run_mode: RunMode,
    pub official_eligible: bool,
    pub disqualification_reasons: Vec<String>,
    pub command_line: String,
    pub scenario_selector: String,
    pub runs_per_group: usize,
    pub execution_order: Vec<String>,
    pub out_dir: String,
    pub machine: MachineInfo,
    pub corpus: CorpusVerification,
    pub groups: Vec<GroupSummary>,
    pub runs: Vec<RunSummary>,
    pub anomalies: Vec<String>,
}

/// Paths of all generated artifact files inside `--out`.
#[derive(Debug, Clone)]
pub struct ExportedArtifacts {
    pub samples_jsonl: PathBuf,
    pub switches_jsonl: PathBuf,
    pub summary_csv: PathBuf,
    pub runs_csv: PathBuf,
    pub summary_json: PathBuf,
    pub report_md: PathBuf,
    pub anomalies_log: PathBuf,
}

/// Exports all benchmark artifacts (`samples.jsonl`, `switches.jsonl`, `summary.csv`, `runs.csv`,
/// `summary.json`, `report.md`, `anomalies.log`) to `out_dir`.
pub fn write_all_artifacts(
    out_dir: &Path,
    report: &BenchmarkReport,
    samples: &[SampleRecord],
    switches: &[SwitchEvent],
) -> Result<ExportedArtifacts> {
    fs::create_dir_all(out_dir)
        .with_context(|| format!("failed creating output directory {}", out_dir.display()))?;

    let samples_jsonl = out_dir.join("samples.jsonl");
    let switches_jsonl = out_dir.join("switches.jsonl");
    let summary_csv = out_dir.join("summary.csv");
    let runs_csv = out_dir.join("runs.csv");
    let summary_json = out_dir.join("summary.json");
    let report_md = out_dir.join("report.md");
    let anomalies_log = out_dir.join("anomalies.log");

    write_samples_jsonl(&samples_jsonl, report, samples)?;
    write_switches_jsonl(&switches_jsonl, switches)?;
    write_summary_csv(&summary_csv, report)?;
    write_runs_csv(&runs_csv, report)?;
    write_summary_json(&summary_json, report)?;
    write_anomalies_log(&anomalies_log, report)?;

    let md = render_markdown_report(report, out_dir, samples);
    fs::write(&report_md, md).with_context(|| format!("failed writing {}", report_md.display()))?;

    Ok(ExportedArtifacts {
        samples_jsonl,
        switches_jsonl,
        summary_csv,
        runs_csv,
        summary_json,
        report_md,
        anomalies_log,
    })
}

fn write_samples_jsonl(
    path: &Path,
    report: &BenchmarkReport,
    samples: &[SampleRecord],
) -> Result<()> {
    let file = File::create(path).with_context(|| format!("failed creating {}", path.display()))?;
    let mut w = BufWriter::new(file);

    let meta = serde_json::json!({
        "record_type": "metadata",
        "run_mode": report.run_mode.as_str(),
        "official_eligible": report.official_eligible,
        "disqualification_reasons": report.disqualification_reasons,
        "scenario_selector": report.scenario_selector,
        "runs_per_group": report.runs_per_group,
        "execution_order": report.execution_order,
        "preview": Preview::common(report.runs.iter()),
        "machine": report.machine,
        "corpus": report.corpus,
    });
    writeln!(w, "{}", serde_json::to_string(&meta)?)?;

    for s in samples {
        let mut val = serde_json::to_value(s)?;
        if let Some(obj) = val.as_object_mut() {
            obj.insert(
                "record_type".to_owned(),
                serde_json::Value::String("sample".to_owned()),
            );
        }
        writeln!(w, "{}", serde_json::to_string(&val)?)?;
    }
    w.flush()?;
    Ok(())
}

fn write_switches_jsonl(path: &Path, switches: &[SwitchEvent]) -> Result<()> {
    let file = File::create(path).with_context(|| format!("failed creating {}", path.display()))?;
    let mut w = BufWriter::new(file);
    for ev in switches {
        writeln!(w, "{}", serde_json::to_string(ev)?)?;
    }
    w.flush()?;
    Ok(())
}

fn write_summary_json(path: &Path, report: &BenchmarkReport) -> Result<()> {
    let text = serde_json::to_string_pretty(report)?;
    fs::write(path, text).with_context(|| format!("failed writing {}", path.display()))?;
    Ok(())
}

fn write_anomalies_log(path: &Path, report: &BenchmarkReport) -> Result<()> {
    let mut buf = String::new();
    if report.anomalies.is_empty() {
        buf.push_str("No anomalies recorded.\n");
    } else {
        for line in &report.anomalies {
            buf.push_str(line);
            buf.push('\n');
        }
    }
    fs::write(path, buf).with_context(|| format!("failed writing {}", path.display()))?;
    Ok(())
}

fn csv_escape(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_owned()
    }
}

fn opt_i64_csv(v: Option<i64>) -> String {
    v.map(|n| n.to_string()).unwrap_or_default()
}

fn opt_u64_csv(v: Option<u64>) -> String {
    v.map(|n| n.to_string()).unwrap_or_default()
}

fn opt_f64_csv(v: Option<f64>) -> String {
    v.map(|n| format!("{n:.3}")).unwrap_or_default()
}

fn write_summary_csv(path: &Path, report: &BenchmarkReport) -> Result<()> {
    let file = File::create(path).with_context(|| format!("failed creating {}", path.display()))?;
    let mut w = BufWriter::new(file);
    writeln!(
        w,
        "run_mode,official_eligible,group,scenario,retain_all,interactive,total_runs,valid_runs,failed_runs,\
c0_median_bytes,delta1_median_bytes,delta1_median_mb_dec,delta1_worst_bytes,\
delta6_settled_median_bytes,delta6_settled_median_mib,delta6_settled_worst_mib,\
delta6_warm_median_mib,incremental_per_tab_median_mib,peak_delta_median_mib,peak_delta_worst_mib,\
pws_settled_median_mib,gpu_dedicated_settled_median_mib,gpu_shared_settled_median_mib,\
warm_switch_p95_ms,warm_switch_count,cold_switch_p95_ms,cold_switch_count,\
idle_zero_all_passed,idle_cpu_single_core_median_pct,idle_cpu_machine_median_pct,\
reclaim_drift_6_10_vs_2_5_median_mib,reclaim_drift_short_median_mib,\
helper_cold_start_median_ms,helper_stop_cleanup_worst_ms,helper_stop_all_zero,\
max_pending_scenes,max_full_viewport_readbacks,static_max_helper_starts,assertion_failures"
    )?;

    for g in &report.groups {
        let row = [
            csv_escape(report.run_mode.as_str()),
            report.official_eligible.to_string(),
            csv_escape(&g.group_code),
            csv_escape(&g.scenario),
            g.retain_all.to_string(),
            g.interactive_flag.to_string(),
            g.total_runs.to_string(),
            g.valid_runs.to_string(),
            g.failed_runs.to_string(),
            opt_u64_csv(g.c0.median),
            opt_i64_csv(g.delta1.median),
            opt_f64_csv(g.delta1.median.map(bytes_to_decimal_mb)),
            opt_i64_csv(g.delta1.worst),
            opt_i64_csv(g.delta6_settled.median),
            opt_f64_csv(g.delta6_settled.median.map(bytes_to_mib)),
            opt_f64_csv(g.delta6_settled.worst.map(bytes_to_mib)),
            opt_f64_csv(g.delta6_warm.median.map(bytes_to_mib)),
            opt_f64_csv(g.incremental_per_tab.median.map(|b| b / 1_048_576.0)),
            opt_f64_csv(g.peak_delta.median.map(bytes_to_mib)),
            opt_f64_csv(g.peak_delta.worst.map(bytes_to_mib)),
            opt_f64_csv(g.private_working_set_settled.median.map(u64_to_mib)),
            opt_f64_csv(g.gpu_dedicated_settled.median.map(u64_to_mib)),
            opt_f64_csv(g.gpu_shared_settled.median.map(u64_to_mib)),
            opt_f64_csv(g.warm_switch_ms.p95),
            g.warm_switch_ms.count.to_string(),
            opt_f64_csv(g.cold_switch_ms.p95),
            g.cold_switch_ms.count.to_string(),
            g.idle_zero_all_passed
                .map(|b| b.to_string())
                .unwrap_or_default(),
            opt_f64_csv(g.idle_cpu_single_core_pct.median),
            opt_f64_csv(g.idle_cpu_machine_pct.median),
            opt_f64_csv(g.reclaim_drift_6_10_vs_2_5.median.map(bytes_to_mib)),
            opt_f64_csv(g.reclaim_drift_short.median.map(bytes_to_mib)),
            opt_f64_csv(g.helper_cold_start_ms.median),
            opt_f64_csv(g.helper_stop_cleanup_ms.worst),
            g.helper_stop_all_zero
                .map(|b| b.to_string())
                .unwrap_or_default(),
            g.max_pending_scenes.to_string(),
            g.max_full_viewport_readbacks.to_string(),
            g.static_max_helper_starts.to_string(),
            g.assertion_failure_count.to_string(),
        ];
        writeln!(w, "{}", row.join(","))?;
    }
    w.flush()?;
    Ok(())
}

fn write_runs_csv(path: &Path, report: &BenchmarkReport) -> Result<()> {
    let file = File::create(path).with_context(|| format!("failed creating {}", path.display()))?;
    let mut w = BufWriter::new(file);
    writeln!(
        w,
        "run_mode,official_eligible,group,scenario,run,valid,failure_reason,duration_ms,samples,\
c0_bytes,delta1_bytes,delta6_warm_bytes,delta6_settled_bytes,incremental_per_tab_bytes,\
peak_commit_bytes,peak_delta_bytes,pws_settled_bytes,gpu_dedicated_settled_bytes,\
gpu_shared_settled_bytes,idle_passed,idle_cpu_single_core_pct,idle_cpu_machine_pct,\
reclaim_drift_6_10_vs_2_5_bytes,reclaim_drift_short_bytes,max_pending_scenes,\
max_full_viewport_readbacks,static_helper_starts,assertion_failures,preview_width_px,preview_height_px,device_scale_milli,image_scroll_duration_ms"
    )?;
    for r in &report.runs {
        let row = [
            csv_escape(&r.run_mode),
            report.official_eligible.to_string(),
            csv_escape(&r.group),
            csv_escape(&r.scenario),
            r.run.to_string(),
            r.valid.to_string(),
            csv_escape(r.failure_reason.as_deref().unwrap_or("")),
            r.total_duration_ms.to_string(),
            r.sample_count.to_string(),
            opt_u64_csv(r.c0_bytes),
            opt_i64_csv(r.delta1_bytes),
            opt_i64_csv(r.delta6_warm_bytes),
            opt_i64_csv(r.delta6_settled_bytes),
            opt_f64_csv(r.incremental_per_tab_bytes),
            opt_u64_csv(r.peak_commit_bytes),
            opt_i64_csv(r.peak_delta_bytes),
            opt_u64_csv(r.private_working_set_settled_bytes),
            opt_u64_csv(r.gpu_dedicated_settled_bytes),
            opt_u64_csv(r.gpu_shared_settled_bytes),
            r.idle_check
                .as_ref()
                .map(|c| c.passed.to_string())
                .unwrap_or_default(),
            opt_f64_csv(
                r.idle_check
                    .as_ref()
                    .and_then(|c| c.idle_cpu_single_core_pct),
            ),
            opt_f64_csv(r.idle_check.as_ref().and_then(|c| c.idle_cpu_machine_pct)),
            opt_i64_csv(r.reclaim_drift_6_10_vs_2_5_bytes),
            opt_i64_csv(r.reclaim_drift_short_bytes),
            r.max_pending_scenes.to_string(),
            r.max_full_viewport_readbacks.to_string(),
            r.static_helper_starts.to_string(),
            r.assertion_failures.len().to_string(),
            opt_u64_csv(r.preview.map(|p| u64::from(p.physical_px[0]))),
            opt_u64_csv(r.preview.map(|p| u64::from(p.physical_px[1]))),
            opt_u64_csv(r.preview.map(|p| u64::from(p.scale_milli))),
            opt_u64_csv(r.image_scroll_duration_ms),
        ];
        writeln!(w, "{}", row.join(","))?;
    }
    w.flush()?;
    Ok(())
}

fn fmt_mib_i64(v: Option<i64>) -> String {
    v.map(|b| format!("{:.2} MiB", bytes_to_mib(b)))
        .unwrap_or_else(|| "待测".to_owned())
}

fn fmt_mib_u64(v: Option<u64>) -> String {
    v.map(|b| format!("{:.2} MiB", u64_to_mib(b)))
        .unwrap_or_else(|| "待测".to_owned())
}

fn fmt_delta1(v: Option<i64>) -> String {
    v.map(|b| format!("{:.2} MB ({b} B)", bytes_to_decimal_mb(b)))
        .unwrap_or_else(|| "待测".to_owned())
}

fn fmt_ms(v: Option<f64>) -> String {
    v.map(|ms| format!("{ms:.2} ms"))
        .unwrap_or_else(|| "待测".to_owned())
}

fn fmt_group_row(g: &GroupSummary) -> String {
    let d6 = format!(
        "{} / {}",
        fmt_mib_i64(g.delta6_settled.median),
        fmt_mib_i64(g.delta6_warm.median)
    );
    let gpu = format!(
        "{} / {}",
        fmt_mib_u64(g.gpu_dedicated_settled.median),
        fmt_mib_u64(g.gpu_shared_settled.median)
    );
    let switch_p95 = format!(
        "{} / {}",
        g.warm_switch_ms
            .p95
            .map(|v| format!("{v:.2} ms (N={})", g.warm_switch_ms.count))
            .unwrap_or_else(|| "待测".to_owned()),
        if g.retain_all {
            "N/A".to_owned()
        } else {
            g.cold_switch_ms
                .p95
                .map(|v| format!("{v:.2} ms (N={})", g.cold_switch_ms.count))
                .unwrap_or_else(|| "待测".to_owned())
        }
    );
    let reclaim = match g.reclaim_drift_6_10_vs_2_5.median {
        Some(d) => format!("{:+.2} MiB", bytes_to_mib(d)),
        None => match g.reclaim_drift_short.median {
            Some(d) => format!("待测 (短曲线 {:+.2} MiB)", bytes_to_mib(d)),
            None => "待测".to_owned(),
        },
    };
    format!(
        "| **{}** | {} / {} | {} | {} | {} | {} | {} | {} | {} |",
        g.group_label,
        g.valid_runs,
        g.failed_runs,
        fmt_delta1(g.delta1.median),
        d6,
        fmt_mib_i64(g.peak_delta.median),
        fmt_mib_u64(g.private_working_set_settled.median),
        gpu,
        switch_p95,
        reclaim,
    )
}

/// One fresh host sample per activation. OS-only samples repeat the previous
/// host snapshot and would overweight long idle windows.
fn stage_cells<'a>(samples: impl Iterator<Item = &'a SampleRecord>) -> (String, String) {
    let mut seen = std::collections::HashSet::new();
    let mut stages: [Vec<f64>; 7] = Default::default();
    let mut longest = None;
    for sample in samples.filter(|s| s.host_metrics_fresh) {
        let m = &sample.snapshot;
        longest = longest.max(m.longest_ui_task_ms);
        let Some(frame) = m.activation_frame else {
            continue;
        };
        if m.active_docs == 0 || !seen.insert((sample.run, frame)) {
            continue;
        }
        let t = m.timings;
        for (series, value) in stages.iter_mut().zip([
            t.parse,
            t.style_layout,
            t.extract,
            t.upload,
            t.paint,
            t.first_visible,
            t.ready_for_input,
        ]) {
            if let Some(ms) = value {
                series.push(ms as f64);
            }
        }
    }
    let medians = stages.map(|series| {
        crate::stats::median_f64(&series)
            .map(|ms| format!("{ms}"))
            .unwrap_or_else(|| "待测".to_owned())
    });
    (
        longest.map_or_else(|| "待测".to_owned(), |ms| ms.to_string()),
        medians.join(" / "),
    )
}

/// Renders the full Markdown benchmark report matching `docs/records/benchmark-report.md`.
pub fn render_markdown_report(
    report: &BenchmarkReport,
    out_dir: &Path,
    samples: &[SampleRecord],
) -> String {
    let mut md = String::with_capacity(8192);
    let by_code: BTreeMap<&str, &GroupSummary> = report
        .groups
        .iter()
        .map(|g| (g.group_code.as_str(), g))
        .collect();

    let status_banner = if report.official_eligible {
        "符合正式采样条件。各项成绩及未覆盖的环境另行判定。"
    } else if report.run_mode == RunMode::Quick {
        "**快速验证模式（`--quick`，时长与轮次已压缩，严禁替代正式 5 轮验收成绩）**"
    } else {
        "**非正式采样（不满足全部正式验收前提，详见下方原因）**"
    };

    let _ = writeln!(md, "# Windows 六标签基准与验收实测报告\n");
    let _ = writeln!(md, "**状态**：{status_banner}  ");
    let _ = writeln!(
        md,
        "**运行模式**：`{}`（`official_eligible = {}`）  ",
        report.run_mode.as_str(),
        report.official_eligible
    );
    if !report.disqualification_reasons.is_empty() {
        let _ = writeln!(
            md,
            "**非正式原因**：{}  ",
            report.disqualification_reasons.join("；")
        );
    }
    let _ = writeln!(
        md,
        "**测试日期（UTC）**：{}  ",
        report.machine.collected_at_utc
    );
    let _ = writeln!(
        md,
        "**采样时 Git HEAD / 宿主构建目录**：`{}` / `{}`（宿主：`{}`）\n",
        report.machine.git_commit,
        report.machine.host_build_profile,
        report.machine.host_binary_path
    );
    let _ = writeln!(md, "---\n");

    // Section 1: Machine & Monitoring Scope
    let _ = writeln!(md, "## 1. 测试机器与监控范围\n");
    let _ = writeln!(md, "| 项目 | 实测记录 |");
    let _ = writeln!(md, "|---|---|");
    let _ = writeln!(
        md,
        "| 操作系统（Windows 版本） | {} ({}) |",
        report.machine.os_version, report.machine.architecture
    );
    let ram_str = report
        .machine
        .total_ram_bytes
        .map(|b| format!("{:.2} GiB ({b} B)", b as f64 / (1024.0 * 1024.0 * 1024.0)))
        .unwrap_or_else(|| "待测".to_owned());
    let _ = writeln!(
        md,
        "| CPU / 逻辑核心数 / 内存（RAM） | {} / {} 核 / {} |",
        report.machine.cpu_model, report.machine.logical_cores, ram_str
    );
    let _ = writeln!(md, "| GPU 型号与驱动版本 | {} |", report.machine.gpu_info);
    let _ = writeln!(
        md,
        "| Rust 分配器与构建参数 | {}；宿主构建 `{}`；同目录 helper 存在=`{}` |",
        report.machine.rust_allocator,
        report.machine.host_build_profile,
        report.machine.script_host_present
    );
    let _ = writeln!(
        md,
        "| 构建输入与 HEAD 一致 | {} |",
        match report.machine.build_inputs_clean {
            Some(true) => "是",
            Some(false) => "否",
            None => "未确认",
        }
    );
    let _ = writeln!(
        md,
        "| 宿主 / helper 文件 SHA-256 | `{}` / `{}` |",
        report.machine.host_sha256.as_deref().unwrap_or("未采集"),
        report
            .machine
            .script_host_sha256
            .as_deref()
            .unwrap_or("未采集")
    );
    let preview = Preview::common(report.runs.iter());
    let remaining = match preview {
        Some(Preview::MAIN) => "本批未测 4K / 200% DPI",
        Some(Preview::STRESS) => "本批未测 1080p / 100% DPI",
        _ => "两个规定档位均无一致样本",
    };
    let measured = preview.map_or_else(
        || "尺寸缺失或不一致，详见 runs.csv".to_owned(),
        |p| p.to_string(),
    );
    let _ = writeln!(md, "| 显示器 | {} |", report.machine.display_info);
    let _ = writeln!(md, "| 实测物理预览区 | {measured}。{remaining} |");
    let corpus_str = format!(
        "corpus_id=`{}`, kind=`{}`, seed=`{}`, verified=`{}/{}`, manifest_sha256=`{}`, tree_sha256=`{}`",
        report.corpus.corpus_id,
        report.corpus.corpus_kind,
        report
            .corpus
            .seed
            .map(|s| s.to_string())
            .unwrap_or_else(|| "none".to_owned()),
        report.corpus.verified_files,
        report.corpus.total_files,
        report.corpus.manifest_sha256.as_deref().unwrap_or("none"),
        report
            .corpus
            .corpus_tree_sha256
            .as_deref()
            .unwrap_or(&report.corpus.computed_tree_sha256),
    );
    let _ = writeln!(
        md,
        "| 语料清单与内容摘要（`fixtures/html/manifest.json`） | {corpus_str} |"
    );

    // Deduplicated process scope summary across runs
    let mut exe_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for run in &report.runs {
        for exe in run.observed_processes.values() {
            *exe_counts.entry(exe.as_str()).or_insert(0) += 1;
        }
    }
    let scope_str = if exe_counts.is_empty() {
        "未观测到进程".to_owned()
    } else {
        exe_counts
            .iter()
            .map(|(exe, cnt)| format!("{exe} (观测实例 {cnt})"))
            .collect::<Vec<_>>()
            .join("；")
    };
    let _ = writeln!(
        md,
        "| 纳入内存统计的进程范围（按 PID + 创建时间去重，排除 `html-bench`） | {scope_str} |"
    );

    let unattr: std::collections::BTreeSet<String> = report
        .runs
        .iter()
        .flat_map(|r| r.unattributed_processes.iter())
        .map(|u| {
            format!(
                "PID {} ({}, ppid={}): {}",
                u.pid, u.exe_name, u.parent_pid, u.reason
            )
        })
        .collect();
    let _ = writeln!(
        md,
        "| 无法归属的异常进程说明 | {} |",
        if unattr.is_empty() {
            "无".to_owned()
        } else {
            unattr.into_iter().collect::<Vec<_>>().join("；")
        }
    );
    let _ = writeln!(
        md,
        "| 每组运行轮数与交错顺序 | 每组 {} 轮；顺序：`{}` |",
        report.runs_per_group,
        report.execution_order.join(" -> ")
    );
    let _ = writeln!(
        md,
        "| 原始产物路径 | `{}`（含 `samples.jsonl`、`switches.jsonl`、`summary.csv`、`runs.csv`、`summary.json`、`anomalies.log`） |\n",
        out_dir.display()
    );
    let _ = writeln!(md, "---\n");

    // Section 2: A-E Core Summary Table
    let _ = writeln!(md, "## 2. A–E 组核心实测汇总\n");
    let _ = writeln!(
        md,
        "> **单位约定**：`Δ1` 同时标注十进制 MB 与精确字节；`Δ6`、峰值、私有工作集、GPU 专用/共享与关闭后增量使用 `MiB`；切换 P95 使用 `ms`（温恢复与冷恢复分开列明）。未测项保留 `待测` 或 `null`，严禁混算或凭空宣称相对旧路径节省比例。\n"
    );
    let _ = writeln!(
        md,
        "| 构建与场景 | 有效轮数 / 失败次数 | Δ1 | Δ6（稳定 / 温存期） | 峰值 | 私有工作集 | GPU 专用 / 共享 | 切换 P95（温 / 冷） | 关闭后增量（第 6–10 轮 vs 第 2–5 轮） |"
    );
    let _ = writeln!(md, "|---|---|---:|---:|---:|---:|---:|---:|---:|");
    let _ = writeln!(
        md,
        "| **A 原 Servo** | 待测（缺少旧路径对照） | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 |"
    );
    for (code, default_label) in [
        ("B", "B 六文档常驻（`--retain-all`）"),
        ("C", "C 日常策略（一热一温冷存）"),
        ("D", "D 单交互会话（含 06 页 QuickJS）"),
    ] {
        if let Some(g) = by_code.get(code) {
            let _ = writeln!(md, "{}", fmt_group_row(g));
        } else {
            let _ = writeln!(
                md,
                "| **{default_label}** | 未在本次运行 | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 |"
            );
        }
    }
    let _ = writeln!(
        md,
        "| **E 可选旧路径对照（如有）** | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 |\n"
    );

    // Control groups (separate table, never mixed into main corpus!)
    let controls: Vec<&GroupSummary> = report
        .groups
        .iter()
        .filter(|g| g.group_code.starts_with("CTRL-"))
        .collect();
    if !controls.is_empty() {
        let _ = writeln!(md, "### 控制组实测汇总（与合成六页主表分表汇报）\n");
        let _ = writeln!(
            md,
            "| 控制组 | 有效轮数 / 失败次数 | Δ1 | Δ6（稳定 / 温存期） | 峰值 | 私有工作集 | GPU 专用 / 共享 | 切换 P95（温 / 冷） | 关闭后增量 |"
        );
        let _ = writeln!(md, "|---|---|---:|---:|---:|---:|---:|---:|---:|");
        for g in controls {
            let _ = writeln!(md, "{}", fmt_group_row(g));
        }
        let _ = writeln!(md);
    }

    // Per-run raw values table (required by Step 6: "报告每轮原始值、中位数、最坏值与样本量")
    let _ = writeln!(md, "### 每轮原始值明细\n");
    let _ = writeln!(
        md,
        "| 组别 | 轮次 | 有效 | C0 | Δ1 | Δ6 温存期 | Δ6 稳定期 | 增量 (Δ6-Δ1)/5 | 峰值 Δ | 失败/断言备注 |"
    );
    let _ = writeln!(md, "|---|---:|---|---:|---:|---:|---:|---:|---:|---|");
    for r in &report.runs {
        let note = if let Some(err) = &r.failure_reason {
            format!("FAIL: {err}")
        } else if !r.assertion_failures.is_empty() {
            format!("{} 项断言失败", r.assertion_failures.len())
        } else {
            "OK".to_owned()
        };
        let inc = r
            .incremental_per_tab_bytes
            .map(|b| format!("{:.2} MiB", b / 1_048_576.0))
            .unwrap_or_else(|| "待测".to_owned());
        let _ = writeln!(
            md,
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            r.group,
            r.run,
            if r.valid { "是" } else { "否" },
            fmt_mib_u64(r.c0_bytes),
            fmt_delta1(r.delta1_bytes),
            fmt_mib_i64(r.delta6_warm_bytes),
            fmt_mib_i64(r.delta6_settled_bytes),
            inc,
            fmt_mib_i64(r.peak_delta_bytes),
            note,
        );
    }
    let _ = writeln!(md, "\n---\n");

    // Section 3: CPU, Idle, Stage Timings, and Script Metrics
    let _ = writeln!(md, "## 3. CPU、帧率、阶段耗时与脚本专项指标\n");
    let _ = writeln!(md, "| 指标 | A 组 | B 组 | C 组 | D 组 | 说明 |");
    let _ = writeln!(md, "|---|---:|---:|---:|---:|---|");

    let idle_cell = |code: &str| -> String {
        by_code
            .get(code)
            .and_then(|g| {
                Some(format!(
                    "{} / {} / {}",
                    g.idle_max_delta_frames?,
                    g.idle_max_delta_layouts?,
                    g.idle_max_delta_readbacks?
                ))
            })
            .unwrap_or_else(|| "待测".to_owned())
    };
    let _ = writeln!(
        md,
        "| 静态稳定期主动帧 / 无变化布局 / 全视口回读 | 待测 | {} | {} | {} | 目标均为 `0` |",
        idle_cell("B"),
        idle_cell("C"),
        idle_cell("D")
    );
    let [b, c, d] = ["B", "C", "D"].map(|group| {
        stage_cells(samples.iter().filter(|s| {
            s.group == group
                && report
                    .runs
                    .iter()
                    .any(|r| r.group == group && r.run == s.run && r.valid)
        }))
    });
    let _ = writeln!(
        md,
        "| 组件主线程最长单次任务耗时（ms） | 待测 | {} | {} | {} | 统计场景接收、布局请求、绘制准备和绘制回调 |",
        b.0, c.0, d.0
    );
    let cpu_cell = |code: &str| -> String {
        by_code
            .get(code)
            .and_then(|g| {
                Some(format!(
                    "{:.2}% / {:.2}%",
                    g.idle_cpu_single_core_pct.median?, g.idle_cpu_machine_pct.median?
                ))
            })
            .unwrap_or_else(|| "待测".to_owned())
    };
    let _ = writeln!(
        md,
        "| 空闲 CPU（单逻辑核心 100% 口径 / 整机 %） | 待测 | {} | {} | {} | 含已退出 helper 累计 CPU 时间 |",
        cpu_cell("B"),
        cpu_cell("C"),
        cpu_cell("D")
    );
    let _ = writeln!(
        md,
        "| 关键阶段中位耗时（ms，`parse / style_layout / extract / upload / paint / first_visible / ready_for_input`） | 待测 | {} | {} | {} | 每次激活取首个新鲜快照。复用文档保留上次解析和布局耗时。上传计 CPU 纹理准备，首屏截至 GPUI 绘制指令提交，未测阶段单独排除 |",
        b.1, c.1, d.1
    );
    let d_cold = by_code
        .get("D")
        .map(|g| fmt_ms(g.helper_cold_start_ms.median))
        .unwrap_or_else(|| "待测".to_owned());
    let _ = writeln!(
        md,
        "| helper 冷启动到握手完成中位耗时（ms） | — | — | — | {d_cold} | 仅 D 组 |"
    );
    let d_stop = by_code
        .get("D")
        .map(|g| {
            format!(
                "中位 {} / 最坏 {} / 全归零={}",
                fmt_ms(g.helper_stop_cleanup_ms.median),
                fmt_ms(g.helper_stop_cleanup_ms.worst),
                g.helper_stop_all_zero
                    .map(|b| if b { "是" } else { "否" })
                    .unwrap_or("待测")
            )
        })
        .unwrap_or_else(|| "待测".to_owned());
    let _ = writeln!(
        md,
        "| 停止/撤权后 helper 退出耗时与归零校验 | — | — | — | {d_stop} | 目标 `<= 2000 ms` 归 `0` |\n"
    );

    // Helper fault recovery summary if present
    let recoveries: Vec<(&RunSummary, &crate::stats::HelperKillRecoveryResult)> = report
        .runs
        .iter()
        .filter_map(|r| Some((r, r.helper_kill_recovery.as_ref()?)))
        .collect();
    if !recoveries.is_empty() {
        let _ = writeln!(md, "### D 组强杀 helper 故障恢复与手动重试校验\n");
        let _ = writeln!(
            md,
            "| 轮次 | 已执行 | 被杀 PID | 宿主存活 | 回退静态 | 手动重试成功 | 最终归零 | 详情 |"
        );
        let _ = writeln!(md, "|---:|---|---:|---|---|---|---|---|");
        for (r, rec) in recoveries {
            let _ = writeln!(
                md,
                "| {} | {} | {} | {} | {} | {} | {} | {} |",
                r.run,
                rec.attempted,
                rec.killed_helper_pid
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "-".to_owned()),
                rec.host_survived,
                rec.recovered_to_static,
                rec.manual_retry_succeeded,
                rec.final_cleanup_zero,
                rec.detail
            );
        }
        let _ = writeln!(md);
    }

    let _ = writeln!(md, "---\n");

    // Section 4: Attribution, Reclaim Curve & Round-1 Pass Gates
    let _ = writeln!(md, "## 4. 归因分析、回收曲线与第一轮通过门槛判定\n");

    // Reclaim curves
    let has_reclaim = report.runs.iter().any(|r| !r.reclaim_rounds.is_empty());
    if has_reclaim {
        let _ = writeln!(md, "### 多轮关闭回收曲线（`close-all` 后稳定平台值）\n");
        let _ = writeln!(
            md,
            "| 组别 | 轮次 | 开关轮 | 关闭后私有提交 | 相对 C0 增量 | 存活文档 (A/W/C) | 待显示场景 | helper (宿主/OS) |"
        );
        let _ = writeln!(md, "|---|---:|---:|---:|---:|---|---:|---|");
        for r in &report.runs {
            for rr in &r.reclaim_rounds {
                let _ = writeln!(
                    md,
                    "| {} | {} | {} | {} | {} | {}/{}/{} | {} | {}/{} |",
                    r.group,
                    r.run,
                    rr.round,
                    fmt_mib_u64(rr.post_close_commit_bytes),
                    fmt_mib_i64(rr.post_close_delta_from_c0_bytes),
                    rr.active_docs,
                    rr.warm_docs,
                    rr.cold_tabs,
                    rr.pending_scenes,
                    rr.helper_processes_host,
                    rr.helper_processes_os,
                );
            }
        }
        let _ = writeln!(md);
    }

    // Round-1 gates per group
    for g in &report.groups {
        let _ = writeln!(md, "### 第一轮通过条件核查 — {}\n", g.group_label);
        let _ = writeln!(md, "| 验收项 | 门槛 | 实测值 | 判定 | 说明 |");
        let _ = writeln!(md, "|---|---|---|---|---|");
        for gate in &g.gates {
            let _ = writeln!(
                md,
                "| {} | {} | {} | **{}** | {} |",
                gate.name,
                gate.threshold,
                gate.observed,
                gate.status.label(),
                gate.note
            );
        }
        let _ = writeln!(md);
    }

    // Explicit honest attribution & limitations
    let _ = writeln!(md, "### 归因与环境限制说明\n");
    let _ = writeln!(
        md,
        "- **A 组 vs B 组差异解释**：仓库缺少旧 Servo 预览路径对照（A 组未测），**严禁凭空宣称相对旧路径的内存节省百分比**。"
    );
    match (
        by_code.get("B").and_then(|g| g.delta6_settled.median),
        by_code.get("C").and_then(|g| g.delta6_settled.median),
    ) {
        (Some(b6), Some(c6)) => {
            let diff_mib = bytes_to_mib(b6 - c6);
            let _ = writeln!(
                md,
                "- **B 组 vs C 组差异解释**：同机六页稳定期中位 Δ6：B 组 `{:.2} MiB` vs C 组 `{:.2} MiB`（差值 `{:+.2} MiB`）；冷存策略以冷重建 P95（`{}`）换取后台文档回收。",
                bytes_to_mib(b6),
                bytes_to_mib(c6),
                diff_mib,
                by_code
                    .get("C")
                    .and_then(|g| g.cold_switch_ms.p95)
                    .map(|ms| format!("{ms:.2} ms"))
                    .unwrap_or_else(|| "待测".to_owned()),
            );
        }
        _ => {
            let _ = writeln!(
                md,
                "- **B 组 vs C 组差异解释**：本次未同时测得 B 组与 C 组有效 Δ6，待并行完成两组后再对照。"
            );
        }
    }
    let _ = writeln!(
        md,
        "- **未覆盖或需桌面手工复核项**：{remaining}。窗口拖拽分隔条响应断点、跨屏 DPI 迁移、系统剪贴板拖选与本地合成页截图、交互运行中换源与旧令牌复用拦截仍需另行验收。"
    );
    let _ = writeln!(md, "- **复现命令**：`{}`", report.command_line);

    let all_formal_pass = report.official_eligible
        && !report.groups.is_empty()
        && report.groups.iter().all(|g| {
            g.valid_runs >= 5
                && g.failed_runs == 0
                && g.gates.iter().all(|gate| {
                    matches!(
                        gate.status,
                        crate::stats::GateStatus::Pass | crate::stats::GateStatus::NotApplicable
                    )
                })
        });
    let conclusion = if !report.official_eligible {
        "本次为非正式采样，请核对报告开头的原因。保持原默认路径。"
    } else if all_formal_pass {
        "本批纳入测量的组别通过对应自动化门槛。仍需核对另一显示档位、完整 B/C/D 对照、实机手工项与产品回退记录。"
    } else {
        "存在未通过、失败或未测门槛项，**保持 `preview_backend` 配置开关与原默认路径**，请先按异常日志与原始采样定位超标项。"
    };
    let _ = writeln!(md, "- **上线判定结论**：{conclusion}");

    md
}

/// Formats an interleaved schedule for display/reporting.
pub fn format_schedule(schedule: &[ScheduledRun]) -> Vec<String> {
    schedule.iter().map(ScheduledRun::label).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stats::aggregate_group;

    #[test]
    fn stage_cells_exclude_idle_copies_and_count_each_activation_once() {
        let mut first = SampleRecord::from_os_and_host(
            ("quick", "C", "six-static", 1),
            "active",
            &Default::default(),
            None,
            true,
        );
        first.snapshot.active_docs = 1;
        first.snapshot.activation_frame = Some(2);
        first.snapshot.timings.parse = Some(1);
        first.snapshot.timings.first_visible = Some(10);
        first.snapshot.longest_ui_task_ms = Some(4);
        let mut second = first.clone();
        second.run = 2;
        second.snapshot.timings.parse = Some(4);
        second.snapshot.timings.first_visible = Some(30);
        second.snapshot.longest_ui_task_ms = Some(5);
        let mut stale = first.clone();
        stale.host_metrics_fresh = false;
        stale.run = 3;
        stale.snapshot.longest_ui_task_ms = Some(99);
        let (longest, stages) = stage_cells([&first, &first, &second, &stale].into_iter());
        assert_eq!(longest, "5");
        assert_eq!(stages, "2.5 / 待测 / 待测 / 待测 / 待测 / 20 / 待测");
    }

    #[test]
    fn sha256_matches_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn quick_mode_report_clearly_marks_non_official_and_preserves_missing_a_group() {
        let group_c = aggregate_group(
            "C",
            "C 日常策略（一热一温冷存）",
            "six-static",
            false,
            false,
            false,
            &[],
        );
        let report = BenchmarkReport {
            run_mode: RunMode::Quick,
            official_eligible: false,
            disqualification_reasons: vec![
                "--quick 压缩了时长与轮次".to_owned(),
                "每组运行轮数 1 < 5".to_owned(),
            ],
            command_line: "html-bench --scenario six-static --quick".to_owned(),
            scenario_selector: "six-static".to_owned(),
            runs_per_group: 1,
            execution_order: vec!["C#1".to_owned()],
            out_dir: "target/html-quick".to_owned(),
            machine: MachineInfo::default(),
            corpus: CorpusVerification {
                fixtures_dir: "fixtures/html".to_owned(),
                manifest_path: None,
                manifest_sha256: None,
                corpus_id: "test".to_owned(),
                corpus_kind: "synthetic".to_owned(),
                seed: Some(20260401),
                corpus_tree_sha256: None,
                computed_tree_sha256: "00".repeat(32),
                total_files: 0,
                verified_files: 0,
                mismatches: Vec::new(),
            },
            groups: vec![group_c],
            runs: Vec::new(),
            anomalies: Vec::new(),
        };

        let md = render_markdown_report(&report, Path::new("target/html-quick"), &[]);
        assert!(md.contains("--quick"));
        assert!(md.contains("official_eligible = false"));
        assert!(md.contains("缺少旧路径对照"));
        assert!(md.contains("待测"));
    }

    #[test]
    fn verifies_manifest_sha256_and_exports_all_artifact_files() {
        let unique = format!(
            "html-bench-report-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let root = std::env::temp_dir().join(unique);
        let fixtures = root.join("fixtures");
        let out_dir = root.join("out");
        fs::create_dir_all(&fixtures).expect("create temp fixtures dir");

        let html_bytes = b"<!doctype html><title>ok</title>";
        let html_path = fixtures.join("page.html");
        fs::write(&html_path, html_bytes).expect("write temp html");
        let digest = sha256_hex(html_bytes);

        let manifest = serde_json::json!({
            "corpus_id": "unit-test-v1",
            "corpus_kind": "synthetic",
            "seed": 42,
            "files": [{
                "path": "page.html",
                "size_bytes": html_bytes.len(),
                "sha256": digest,
            }]
        });
        fs::write(
            fixtures.join("manifest.json"),
            serde_json::to_string_pretty(&manifest).expect("serialize manifest"),
        )
        .expect("write manifest");

        let ok_ver = verify_corpus_manifest(&fixtures, true).expect("verify manifest");
        assert!(ok_ver.is_clean(), "mismatches: {:?}", ok_ver.mismatches);
        assert_eq!(ok_ver.verified_files, 1);

        // Tamper file and verify mismatch is caught honestly.
        fs::write(&html_path, b"tampered").expect("tamper html");
        let bad_ver = verify_corpus_manifest(&fixtures, true).expect("verify tampered manifest");
        assert!(!bad_ver.is_clean());
        assert_eq!(bad_ver.mismatches.len(), 1);

        let group_c = aggregate_group(
            "C",
            "C 日常策略（一热一温冷存）",
            "six-static",
            false,
            false,
            false,
            &[],
        );
        let report = BenchmarkReport {
            run_mode: RunMode::Quick,
            official_eligible: false,
            disqualification_reasons: vec!["--quick".to_owned()],
            command_line: "html-bench --quick".to_owned(),
            scenario_selector: "six-static".to_owned(),
            runs_per_group: 1,
            execution_order: vec!["C#1".to_owned()],
            out_dir: out_dir.display().to_string(),
            machine: MachineInfo::default(),
            corpus: ok_ver,
            groups: vec![group_c],
            runs: Vec::new(),
            anomalies: vec!["[C#1] test anomaly".to_owned()],
        };

        let exported = write_all_artifacts(&out_dir, &report, &[], &[]).expect("export artifacts");
        assert!(exported.samples_jsonl.is_file());
        assert!(exported.switches_jsonl.is_file());
        assert!(exported.summary_csv.is_file());
        assert!(exported.runs_csv.is_file());
        assert!(exported.summary_json.is_file());
        assert!(exported.report_md.is_file());
        assert!(exported.anomalies_log.is_file());

        let samples_text = fs::read_to_string(&exported.samples_jsonl).expect("read samples.jsonl");
        let first_line = samples_text.lines().next().expect("metadata line");
        let meta: serde_json::Value = serde_json::from_str(first_line).expect("valid JSONL");
        assert_eq!(
            meta.get("record_type").and_then(|v| v.as_str()),
            Some("metadata")
        );
        assert_eq!(meta.get("run_mode").and_then(|v| v.as_str()), Some("quick"));

        let _ = fs::remove_dir_all(&root);
    }
}
