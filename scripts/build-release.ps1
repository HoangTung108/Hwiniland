[CmdletBinding()]
param([switch]$SkipTests)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$target = 'x86_64-pc-windows-msvc'
$dist = Join-Path $root 'dist'
$stage = Join-Path $root 'target\distribution\portable'
$oldFlags = $env:RUSTFLAGS
$oldTarget = $env:CARGO_TARGET_DIR
function Invoke-Cargo([string[]]$CargoArgs) {
    & cargo @CargoArgs
    if ($LASTEXITCODE -ne 0) { throw "Cargo failed: $($CargoArgs -join ' ')" }
}
Push-Location $root
try {
    if (-not (Test-Path 'Cargo.toml')) { throw 'Run from the Hwiniland project.' }
    & rustup target add $target
    if ($LASTEXITCODE -ne 0) { throw 'Rust target installation failed.' }
    $env:RUSTFLAGS = (($oldFlags, '-C target-feature=+crt-static') -join ' ').Trim()
    $env:CARGO_TARGET_DIR = Join-Path $root 'target'
    if (-not (Test-Path 'Cargo.lock')) { Invoke-Cargo -CargoArgs @('generate-lockfile') }
    Invoke-Cargo -CargoArgs @('check','--locked','--all-targets','--target',$target)
    if (-not $SkipTests) { Invoke-Cargo -CargoArgs @('test','--locked','--target',$target) }
    Invoke-Cargo -CargoArgs @('build','--locked','--release','--target',$target)
    $exe = Join-Path $root "target\$target\release\Hwiniland.exe"
    if (-not (Test-Path $exe -PathType Leaf)) { throw 'Release executable not found.' }
    New-Item -ItemType Directory -Force -Path $dist,$stage | Out-Null
    $setup = Join-Path $dist 'Hwiniland-Setup-x64.exe'
    $portable = Join-Path $dist 'Hwiniland-Portable-x64.zip'
    Copy-Item $exe $setup -Force
    Copy-Item $exe (Join-Path $stage 'Hwiniland.exe') -Force
    Compress-Archive -LiteralPath (Join-Path $stage 'Hwiniland.exe') -DestinationPath $portable -Force
    @($setup,$portable) | ForEach-Object {
        $hash = Get-FileHash -LiteralPath $_ -Algorithm SHA256
        '{0}  {1}' -f $hash.Hash.ToLowerInvariant(), (Split-Path -Leaf $_)
    } | Set-Content -LiteralPath (Join-Path $dist 'SHA256SUMS.txt') -Encoding ASCII
    Write-Host "Release artifacts: $dist"
} finally {
    $env:RUSTFLAGS = $oldFlags
    $env:CARGO_TARGET_DIR = $oldTarget
    Pop-Location
}
