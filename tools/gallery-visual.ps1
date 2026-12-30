#Requires -Version 7.0
# Run from the workspace root. Requires Python with Pillow, NumPy, Playwright
# and its local headless Chromium. The diagnostic performs no installations.
param(
    [string]$Bin = 'target/release',
    [string]$OutDir = "target/gallery-visual-$(Get-Date -Format yyyyMMdd-HHmmss)"
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/gallery-host.ps1"
$out = (New-Item -ItemType Directory -Path $OutDir).FullName

function Compare-GalleryPages([string]$Fixtures, [string[]]$Pages, [string]$Prefix) {
    $proc = Start-GalleryCheck $Bin $Fixtures
    $previousHash = $null
    try {
        for ($i = 0; $i -lt $Pages.Count; $i++) {
            $reply = Invoke-GalleryBatch $proc "open $($i + 1)"
            $m = $reply.metrics
            $proc.Refresh()
            if ($proc.MainWindowHandle -eq [IntPtr]::Zero -or $m.active_docs -ne 1 -or !$m.viewport_physical_px -or
                !$m.device_scale_milli -or $m.helper_starts -ne 0 -or $m.full_viewport_readbacks -ne 0) {
                throw "Missing static preview for $($Pages[$i])."
            }
            $path = Join-Path $Fixtures $Pages[$i]
            $dir = (New-Item -ItemType Directory -Path (Join-Path $out "$Prefix$($i + 1)")).FullName
            $nativeWindow = $proc.MainWindowHandle.ToInt64()
            $comparison = & python "$PSScriptRoot/gallery_capture.py" $path $dir $proc.Id $nativeWindow @($m.viewport_physical_px) $m.device_scale_milli
            if ($LASTEXITCODE -ne 0) { throw "Screenshot comparison failed for $path." }
            $row = $comparison | ConvertFrom-Json
            if ($row.gallery_sha256 -eq $previousHash) { throw "Unchanged gallery capture for $path." }
            $previousHash = $row.gallery_sha256
            $row
        }
        $null = Close-GalleryCheck $proc
    } finally {
        Stop-GalleryCheck $proc
    }
}

# Use the exact script-free entry for page 6 selected by the static benchmark.
$pages = @('01-report/index.html','02-table/index.html','03-layout/index.html',
           '04-images/index.html','05-code/index.html','06-interactive/static.html')
$fixtureRows = @(Compare-GalleryPages 'fixtures/html' $pages '0')
$cssRows = @(Compare-GalleryPages 'tools/gallery-visual-cases' @('01/index.html') 'css-')
$summary = [ordered]@{
    mode='first-viewport'; capture='PrintWindow client only'; reference='offline headless Chromium'
    host_sha256=(Get-FileHash -LiteralPath (Join-Path $Bin 'html-gallery.exe')).Hash
    manifest_sha256=(Get-FileHash -LiteralPath 'fixtures/html/manifest.json').Hash
    corpus=$fixtureRows; css_cases=$cssRows; official_eligible=$false
}
$summary | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath (Join-Path $out 'summary.json')
Write-Output "Saved raw Gallery and Chromium screenshots and RGB differences to $out. Measurements have no pass threshold."
