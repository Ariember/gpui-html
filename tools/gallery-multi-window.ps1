#Requires -Version 7.0
# Stress independent native gallery windows. This does not test a shared process budget.
param(
    [string]$Bin = 'target/release',
    [ValidateRange(2,8)][int]$Windows = 2,
    [ValidateRange(1,10000)][int]$Switches = 100,
    [string]$OutDir = "target/gallery-multi-window-$(Get-Date -Format yyyyMMdd-HHmmss)"
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/gallery-host.ps1"
$out = (New-Item -ItemType Directory -Path $OutDir).FullName
$log = [IO.StreamWriter]::new((Join-Path $out 'events.jsonl'))
$hostsUnderTest = @()
$previous = @{}
try {
    for ($index = 0; $index -lt $Windows; $index++) {
        $hostsUnderTest += Start-GalleryCheck $Bin 'fixtures/html'
    }
    for ($step = 0; $step -lt (6 + $Switches); $step++) {
        $commands = @(for ($index = 0; $index -lt $Windows; $index++) {
            if ($step -lt 6) { "open $($step + 1)" }
            else { "switch $((($step - 6 + ($index % 5)) % 6) + 1)" }
        })
        $replies = @(Invoke-GalleryBatch $hostsUnderTest $commands)
        for ($index = 0; $index -lt $Windows; $index++) {
            $proc = $hostsUnderTest[$index]
            $proc.Refresh()
            $reply = $replies[$index]
            $m = $reply.metrics
            $log.WriteLine((@{ pid=$proc.Id; command=$commands[$index]; reply=$reply } |
                ConvertTo-Json -Depth 12 -Compress))
            if ($proc.HasExited -or $proc.MainWindowHandle -eq [IntPtr]::Zero -or $m.active_docs -ne 1 -or $m.warm_docs -gt 1 -or
                ($m.active_docs + $m.warm_docs + $m.cold_tabs) -ne [Math]::Min($step + 1, 6) -or
                $m.pending_scenes -gt 1 -or $m.full_viewport_readbacks -ne 0 -or $m.helper_processes -ne 0 -or
                $m.helper_starts -ne 0 -or $m.js_runtimes -ne 0 -or !$m.viewport_physical_px) {
                throw "Window ownership or static resource check failed for PID $($proc.Id), $($commands[$index])."
            }
            $prior = $previous[$proc.Id]
            if ($m.paints -lt 1 -or $m.frames -lt 1 -or
                ($prior -and ($m.paints -le $prior.paints -or $m.frames -le $prior.frames))) {
                throw "No new painted scene for PID $($proc.Id), $($commands[$index])."
            }
            $previous[$proc.Id] = $m
        }
    }
    $closed = @(Close-GalleryCheck $hostsUnderTest)
    $summary = [ordered]@{
        mode='independent-hosts'; windows=$Windows; pids=$hostsUnderTest.Id
        switches_per_window=$Switches; release=$closed.metrics; exit_codes=$hostsUnderTest.ExitCode
        host_sha256=(Get-FileHash -LiteralPath (Join-Path $Bin 'html-gallery.exe')).Hash
        official_eligible=$false
    }
    $summary | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath (Join-Path $out 'summary.json')
    Write-Output "$Windows host windows each painted six pages and $Switches switches, then released and exited. $out"
} finally {
    $log.Dispose()
    Stop-GalleryCheck $hostsUnderTest
}
