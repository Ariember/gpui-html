#Requires -Version 7.0
# Shared process ownership and the HTMLBENCH wire protocol for desktop checks.
function Start-GalleryCheck([string]$Bin, [string]$Fixtures) {
    $exe = (Resolve-Path -LiteralPath (Join-Path $Bin 'html-gallery.exe')).Path
    $info = [Diagnostics.ProcessStartInfo]::new($exe)
    $info.UseShellExecute = $false
    $info.RedirectStandardInput = $true
    $info.RedirectStandardOutput = $true
    foreach ($argValue in '--bench','--fixtures',(Resolve-Path -LiteralPath $Fixtures).Path) {
        $info.ArgumentList.Add($argValue)
    }
    return [Diagnostics.Process]::Start($info)
}

function Invoke-GalleryBatch([Diagnostics.Process[]]$Hosts, [string[]]$Commands) {
    if (!$Hosts.Count -or $Hosts.Count -ne $Commands.Count) { throw 'Expected one command per host.' }
    # Start every operation before waiting for a reply, including during teardown.
    $timer = [Diagnostics.Stopwatch]::StartNew()
    for ($i = 0; $i -lt $Hosts.Count; $i++) {
        $Hosts[$i].StandardInput.WriteLine($Commands[$i])
        $Hosts[$i].StandardInput.Flush()
    }
    for ($i = 0; $i -lt $Hosts.Count; $i++) {
        $context = "PID $($Hosts[$i].Id), $($Commands[$i])"
        do {
            $remaining = 35000 - [int]$timer.ElapsedMilliseconds
            if ($remaining -le 0) { throw "Timed out waiting for $context" }
            $read = $Hosts[$i].StandardOutput.ReadLineAsync()
            if (!$read.Wait([int]$remaining)) { throw "Timed out waiting for $context" }
            $line = $read.Result
            if ($null -eq $line) { throw "Host exited during $context" }
        } until ($line.StartsWith('HTMLBENCH '))
        $result = $line.Substring(10) | ConvertFrom-Json
        if ($result.error -or !$result.metrics) { throw "$context failed ($($result.error))" }
        $result
    }
}

function Close-GalleryCheck([Diagnostics.Process[]]$Hosts) {
    $closed = @(Invoke-GalleryBatch $Hosts (@('close-all') * $Hosts.Count))
    for ($i = 0; $i -lt $Hosts.Count; $i++) {
        foreach ($counter in 'active_docs','warm_docs','cold_tabs','pending_scenes','js_runtimes',
                 'helper_processes','decoded_live_bytes','scene_live_bytes','full_viewport_readbacks') {
            $value = $closed[$i].metrics.$counter
            if ($value -ne 0) { throw "PID $($Hosts[$i].Id) reported $counter=$value after close-all." }
        }
    }
    $null = Invoke-GalleryBatch $Hosts (@('quit') * $Hosts.Count)
    foreach ($proc in $Hosts) {
        $proc.StandardInput.Close()
        if (!$proc.WaitForExit(5000)) { throw "PID $($proc.Id) did not exit after quit." }
        if ($proc.ExitCode -ne 0) { throw "PID $($proc.Id) exited with code $($proc.ExitCode)." }
    }
    $closed
}

function Stop-GalleryCheck([Diagnostics.Process[]]$Hosts) {
    foreach ($proc in $Hosts) {
        try {
            if (!$proc.HasExited) {
                $proc.Kill($true)
                if (!$proc.WaitForExit(5000)) { throw "PID $($proc.Id) did not terminate." }
            }
        } finally {
            $proc.Dispose()
        }
    }
}
