# Run from the workspace root after the Release build. Uses the real visible host.
param([string]$Bin = "target/release", [switch]$NoHelper, [switch]$CheckIdle)
$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path -LiteralPath (Join-Path $Bin "html-gallery.exe")).Path
if ($NoHelper) {
    $dir = New-Item -ItemType Directory -Path (Join-Path (Resolve-Path target) ("static-" + [guid]::NewGuid()))
    Copy-Item -LiteralPath $exe -Destination $dir.FullName
    $exe = Join-Path $dir.FullName "html-gallery.exe"
}
$info = [Diagnostics.ProcessStartInfo]::new($exe)
$info.UseShellExecute = $false
$info.RedirectStandardInput = $true
$info.RedirectStandardOutput = $true
foreach ($argValue in @('--bench','--fixtures','fixtures/html','--interactive')) { $info.ArgumentList.Add($argValue) }
$proc = [Diagnostics.Process]::Start($info)
function Invoke-GalleryStep([string]$Command, [switch]$AllowFailure) {
    $proc.StandardInput.WriteLine($Command)
    $proc.StandardInput.Flush()
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        $read = $proc.StandardOutput.ReadLineAsync()
        $wait = [Math]::Max(1, 35000 - [int]$timer.ElapsedMilliseconds)
        if (!$read.Wait([int]$wait)) { throw "Gallery timeout during $Command" }
        $line = $read.Result
        if ($null -eq $line) { throw "Gallery exited during $Command" }
    } until ($line.StartsWith('HTMLBENCH '))
    $reply = $line.Substring(10) | ConvertFrom-Json
    $line | Write-Host
    if ($reply.error -and !$AllowFailure) { throw "$Command failed ($($reply.error))" }
    return $reply
}
function Assert-GalleryMetrics($Metrics) {
    foreach ($stage in 'parse','style_layout','extract','paint','first_visible','ready_for_input') {
        if ($null -eq $Metrics.timings.$stage -or $Metrics.timings.$stage -lt 0) {
            throw "Missing or invalid $stage timing"
        }
    }
    if ($null -eq $Metrics.longest_ui_task_ms -or $null -eq $Metrics.activation_frame -or
        $Metrics.activation_frame -gt $Metrics.frames -or
        $Metrics.timings.first_visible -gt $Metrics.timings.ready_for_input) {
        throw 'Invalid first-frame or UI callback timings'
    }
    if ($Metrics.pools.sources.used_bytes -le 0 -or
        $Metrics.pools.scenes.used_bytes -ne $Metrics.scene_live_bytes -or
        $Metrics.pools.decoded.used_bytes -ne $Metrics.decoded_live_bytes) {
        throw 'Pool accounting does not match the single visible gallery'
    }
}
try {
    foreach ($index in 1..6) {
        $reply = Invoke-GalleryStep "open $index"
        $m = $reply.metrics
        Assert-GalleryMetrics $m
        if ($index -eq 4 -and ($m.decoded_live_bytes -le 0 -or $null -eq $m.timings.upload)) {
            throw 'Image fixture did not record texture preparation'
        }
        if ($m.active_docs -ne 1 -or $m.helper_starts -ne 0 -or $m.warm_docs -gt 1 -or $m.full_viewport_readbacks -ne 0) { throw "Unexpected static ownership on $index" }
        if ($index -eq 1) {
            # A small scroll in the plain report must repaint from coverage.
            # No new worker scene or layout should be produced.
            $scrolled = (Invoke-GalleryStep 'scroll 32').metrics
            if ($scrolled.frames -ne $m.frames -or $scrolled.layouts -ne $m.layouts -or $scrolled.paints -le $m.paints) {
                throw 'Expected local repaint without worker extraction'
            }
            $null = Invoke-GalleryStep 'scroll -32'
        }
    }
    if ($CheckIdle) {
        $null = Invoke-GalleryStep 'switch 1'
        Start-Sleep -Milliseconds 500
        $before = (Invoke-GalleryStep 'status').metrics
        if ($before.warm_docs -ne 1 -or $before.cold_tabs -ne 4) { throw 'Expected one warm document before expiry' }
        Start-Sleep -Seconds 30
        $after = (Invoke-GalleryStep 'status').metrics
        if ($after.active_docs -ne 1 -or $after.warm_docs -ne 0 -or $after.cold_tabs -ne 5) { throw 'Warm document did not expire' }
        foreach ($field in 'layouts','frames','full_viewport_readbacks','helper_starts') {
            if ($before.$field -ne $after.$field) { throw "$field changed during a static idle interval" }
        }
        $reply = Invoke-GalleryStep 'switch 6'
    }
    if ($NoHelper) {
        $failure = Invoke-GalleryStep interactive -AllowFailure
        if ($failure.error -notmatch 'ScriptUnavailable') { throw 'Missing helper was not reported' }
        $reply = Invoke-GalleryStep "switch 1"
        if ($reply.metrics.active_docs -ne 1 -or $reply.metrics.js_runtimes -ne 0) { throw 'Static recovery failed' }
    } else {
        $reply = Invoke-GalleryStep interactive
        Assert-GalleryMetrics $reply.metrics
        if ($reply.metrics.js_runtimes -ne 1) { throw 'Expected one runtime' }
        foreach ($command in @('click','click','click','input','switch 1','switch 6')) { $reply = Invoke-GalleryStep $command }
        $reply = Invoke-GalleryStep stop
        if ($reply.metrics.helper_processes -ne 0 -or $reply.metrics.js_runtimes -ne 0) { throw 'Script still alive after stop' }
    }
    $null = Invoke-GalleryStep 'split on'
    $null = Invoke-GalleryStep 'split off'
    $reply = Invoke-GalleryStep close-all
    if ($reply.metrics.pools.scenes.used_bytes -ne 0 -or
        $reply.metrics.pools.thumbnails.used_bytes -ne 0 -or
        $reply.metrics.pools.scenes.reserved_bytes -ne 0 -or
        $reply.metrics.pools.decoded.reserved_bytes -ne 0 -or
        $reply.metrics.pools.scratch_reserved_bytes -ne 0 -or
        $null -ne $reply.metrics.timings.first_visible) {
        throw 'Scene charges, reservations or stale first-frame timings survived close-all'
    }
    if ($reply.metrics.active_docs -ne 0 -or $reply.metrics.warm_docs -ne 0 -or $reply.metrics.pending_scenes -ne 0) { throw 'Documents pending after release' }
    $reply = Invoke-GalleryStep 'quit'
    $proc.StandardInput.Close()
    if (!$proc.WaitForExit(5000)) { throw 'Host still running 5s after quit acknowledgement' }
    if ($proc.ExitCode -ne 0) { throw "Host exited with code $($proc.ExitCode)" }
} finally {
    if (!$proc.HasExited) { $proc.Kill($true) ; $proc.WaitForExit() }
    $proc.Dispose()
    if ($NoHelper) {
        Remove-Item -LiteralPath $exe
        Remove-Item -LiteralPath $dir.FullName
    }
}
