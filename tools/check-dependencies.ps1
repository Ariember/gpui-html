$ErrorActionPreference = 'Stop'
foreach ($mode in 'static','script-client') {
    $options = @('--no-default-features')
    if ($mode -eq 'script-client') { $options += @('--features', 'script-client') }
    $packages = cargo tree --locked -p gpui-html -e normal,build --prefix none --format '{p}' @options
    if ($LASTEXITCODE -ne 0) { throw "cargo tree failed ($mode)" }
    $forbidden = $packages | Select-String '^(rquickjs(-sys|-core)?|servo|libservo|webview2(-com|-com-sys|-sys)?|winit|anyrender|blitz-paint) v'
    if ($forbidden) { throw "Unexpected runtime in $mode $forbidden" }
    foreach ($package in 'gpui','gpui-kit','blitz-dom') {
        $versions = @($packages | Where-Object { $_ -match "^$package v" } | ForEach-Object { ($_ -split ' ')[1] } | Sort-Object -Unique)
        if ($versions.Count -ne 1) { throw "Expected one $package in $mode, found $versions" }
    }
    Write-Output "$mode dependency isolation OK"
}
$features = cargo tree --locked -p gpui-html-script-host -e features --prefix none
if ($LASTEXITCODE -ne 0) { throw 'Could not resolve helper dependencies' }
if ($features | Select-String '^gpui v|^rquickjs(-core)? feature "(allocator|rust-alloc)"') {
    throw 'Helper must use native allocation limits and have no GPUI dependencies'
}
Write-Output 'Helper dependency isolation OK'
