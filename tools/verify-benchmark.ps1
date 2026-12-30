#Requires -Version 7.0
<#
.SYNOPSIS
    Verify a pair of html-bench B/C/D output directories without modifying them.
.EXAMPLE
    ./tools/verify-benchmark.ps1 -Main target/win-1080p -Stress target/win-4k
.DESCRIPTION
    Run html-bench.exe --scenario all --runs 5 --out <dir> separately at
    1920x1080 / 100% DPI and 3840x2160 / 200% DPI, with the same Release build.
    This checks recorded samples and gates. Product and manual tests remain separate.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Main,
    [Parameter(Mandatory)][string]$Stress
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Read-BenchmarkReport([string]$Directory, [int]$Scale) {
    $report = Get-Content -LiteralPath (Join-Path $Directory 'summary.json') -Raw | ConvertFrom-Json
    if ($report.official_eligible -isnot [bool] -or !$report.official_eligible -or
        $report.run_mode -ne 'Formal' -or $report.disqualification_reasons.Count -ne 0) {
        throw "$Directory is not an eligible formal run. $($report.disqualification_reasons -join ' / ')"
    }
    if ($report.scenario_selector -ne 'all' -or $report.runs_per_group -lt 5 -or
        $report.runs.Count -ne 3 * $report.runs_per_group -or ($report.groups.group_code -join '') -ne 'BCD') {
        throw "$Directory requires at least five complete interleaved B/C/D runs."
    }
    foreach ($file in 'samples.jsonl','switches.jsonl','summary.csv','runs.csv','report.md','anomalies.log') {
        if (!(Test-Path -LiteralPath (Join-Path $Directory $file) -PathType Leaf)) {
            throw "$Directory is missing $file."
        }
    }
    for ($index = 0; $index -lt $report.runs.Count; $index++) {
        $run = $report.runs[$index]
        $group = 'BCD'[$index % 3]
        $round = [Math]::Floor($index / 3) + 1
        if (!$run.valid -or $run.group -ne $group -or $run.run -ne $round -or
            $run.unattributed_processes.Count -ne 0 -or $run.reclaim_rounds.Count -ne 10 -or
            $null -eq $run.reclaim_drift_6_10_vs_2_5_bytes) {
            throw "$Directory has invalid or incomplete evidence for $group#$round."
        }
        if ($run.preview.scale_milli -ne $Scale * 1000 -or
            $run.preview.physical_px[0] -ne 1920 * $Scale -or $run.preview.physical_px[1] -ne 1080 * $Scale) {
            throw "$Directory has incorrect preview dimensions or DPI for $group#$round."
        }
    }
    foreach ($group in $report.groups) {
        if ($group.valid_runs -ne $report.runs_per_group -or $group.gates.Count -eq 0) {
            throw "$Directory has incomplete $($group.group_code) group results."
        }
        foreach ($gate in $group.gates) {
            if ($gate.status -notin 'Pass', 'NotApplicable') {
                throw "$Directory $($group.group_code) $($gate.name) $($gate.status) $($gate.observed)"
            }
        }
    }
    return $report
}

$primary = Read-BenchmarkReport $Main 1
$pressure = Read-BenchmarkReport $Stress 2
foreach ($key in 'git_commit','host_sha256','script_host_sha256','cpu_model','logical_cores','total_ram_bytes',
                 'os_version','architecture','rust_allocator','gpu_info') {
    $a = $primary.machine.$key
    $b = $pressure.machine.$key
    if ($key -eq 'gpu_info') {
        # The Windows CIM probe includes the current display mode after the driver version.
        $a = $a -replace ', \d*x\d*\)', ')'
        $b = $b -replace ', \d*x\d*\)', ')'
    }
    if (!$a -or $a -eq 'unknown' -or $a -ne $b) {
        throw "Missing or mismatched build or machine metadata for $key."
    }
}
if (!$primary.corpus.manifest_sha256 -or $primary.corpus.manifest_sha256 -ne $pressure.corpus.manifest_sha256) {
    throw 'Corpus manifests differ or are missing.'
}
Write-Output "Both B/C/D profiles passed automated gates for Git HEAD $($primary.machine.git_commit)."
Write-Output 'Manual checks, product integration, and rollback verification remain separate.'
