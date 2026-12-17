# Makes a release: raises the version, tests, builds the one file people
# download and signs it for the updater.
#
#   powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -Version 1.0.1 -Notes "What is new"
#   ... the same with -Publish: commits, tags, pushes and puts it on GitHub
#
# Needs the private key made by make-keys.ps1, and for -Publish the GitHub
# CLI (gh), signed in. Installed copies find the release within ten minutes.
param(
    [Parameter(Mandatory = $true)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version,
    [string]$Notes = '',
    [string]$Keys,
    [string]$Gh = 'gh',
    [switch]$Publish
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
if (-not $Keys) { $Keys = Join-Path (Split-Path $root) 'PixelPerch-Keys' }
# The owner's Rust; elsewhere the usual one is used.
if (Test-Path 'E:\Rust\cargo\bin') {
    $env:RUSTUP_HOME = 'E:\Rust\rustup'; $env:CARGO_HOME = 'E:\Rust\cargo'
    $env:Path = "E:\Rust\cargo\bin;$env:Path"
    $env:TEMP = Join-Path $root '.tmp'; $env:TMP = $env:TEMP
}
function Step([string]$what, [scriptblock]$do) {
    Write-Host "== $what"
    & $do
    if ($LASTEXITCODE -ne 0) { throw "$what failed" }
}
# A test feed must never end up in a release.
Remove-Item Env:PIXELPERCH_FEED -ErrorAction SilentlyContinue
Push-Location $root
try {
    if ($Publish) {
        if (git status --porcelain) { throw 'There are changes that are not committed' }
        if (git tag --list "v$Version") { throw "v$Version is there already" }
        Step 'GitHub' { & $Gh auth status }
    }
    # Only the package's own version, the first in the file.
    $toml = [IO.File]::ReadAllText("$root\Cargo.toml")
    $new = ([regex]'(?m)^version = "[^"]*"').Replace($toml, "version = `"$Version`"", 1)
    if ($new -ne $toml) { [IO.File]::WriteAllText("$root\Cargo.toml", $new) }
    Step 'Tests' { cargo test --quiet }
    Step 'Build' { cargo build --release }

    $dist = Join-Path $root 'dist'
    New-Item -ItemType Directory -Force $dist | Out-Null
    $setup = Join-Path $dist 'PixelPerch-Setup.exe'
    $offer = Join-Path $dist 'update.json'
    Copy-Item 'target\release\pixelperch.exe' $setup -Force
    & (Join-Path $PSScriptRoot 'sign-update.ps1') -File $setup -Version $Version -Out $offer -Keys $Keys
    # The portable copy (#31): the app in a folder of its own. Its settings
    # stay in a data folder beside it, and updates replace it where it is.
    $zip = Join-Path $dist 'PixelPerch-portable-x64.zip'
    $box = Join-Path $dist 'portable'
    Remove-Item -Recurse -Force $box -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force "$box\PixelPerch" | Out-Null
    Copy-Item 'target\release\pixelperch.exe' "$box\PixelPerch\pixelperch.exe"
    Compress-Archive -Path "$box\PixelPerch" -DestinationPath $zip -Force
    Remove-Item -Recurse -Force $box
    Write-Host "Ready: $setup, $zip"

    if (-not $Publish) { return }
    if (git status --porcelain) {
        Step 'Commit' { git commit -q -m "chore: release $Version" -- Cargo.toml Cargo.lock }
    }
    Step 'Tag' { git tag "v$Version" }
    Step 'Push' { git push origin HEAD "v$Version" }
    # Both files at once: "latest" must never have one without the other.
    $text = Join-Path $dist 'notes.md'
    [IO.File]::WriteAllText($text, $(if ($Notes) { $Notes } else { "PixelPerch $Version" }))
    Step 'Release' { & $Gh release create "v$Version" $setup $zip $offer --title "PixelPerch $Version" --notes-file $text --latest }
} finally { Pop-Location }
