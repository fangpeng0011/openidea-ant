param([switch]$SkipTests)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $MyInvocation.MyCommand.Path
Set-Location $root

$cargo = if ($env:CARGO) { $env:CARGO } else { 'cargo' }
$toolchainArgs = @()
if ($env:RUSTUP_TOOLCHAIN) { $toolchainArgs += "+$env:RUSTUP_TOOLCHAIN" }

function Invoke-Cargo([string[]]$CargoArgs) {
    $old = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $cargo @toolchainArgs @CargoArgs
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $old
    }
    if ($code -ne 0) { throw "cargo failed ($code): $($CargoArgs -join ' ')" }
}

if (-not $SkipTests) {
    Invoke-Cargo @('test')
}
Invoke-Cargo @('build', '--release', '--target', 'wasm32-wasip2')

New-Item -ItemType Directory -Force -Path (Join-Path $root 'dist') | Out-Null
Copy-Item (Join-Path $root 'target\wasm32-wasip2\release\ant_build.wasm') (Join-Path $root 'dist\plugin.wasm') -Force

# Build an unsigned development package from the manifest, component and referenced files.
$package = Join-Path $root 'dist\xbpro.ant-0.1.4-unsigned.oiplugin'
if (Test-Path $package) { Remove-Item $package -Force }
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [System.IO.Compression.ZipFile]::Open($package, 'Create')
try {
    foreach ($entry in @('plugin.toml', 'dist/plugin.wasm', 'icon.svg', 'locales/zh-CN.json', 'web/run-config.html', 'web/build-properties.html', 'LICENSE', 'README.md')) {
        $source = Join-Path $root ($entry -replace '/', '\')
        [void][System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, $source, $entry, 'Optimal')
    }
} finally {
    $zip.Dispose()
}

Write-Host "built $(Join-Path $root 'dist\plugin.wasm')"
Write-Host "packaged $package"
