param([switch]$DeleteWallpaperData)
$ErrorActionPreference = 'Stop'
$root = Join-Path $env:LOCALAPPDATA 'Programs\Hwiniland'
$data = Join-Path $root 'data'
if (!(Test-Path -LiteralPath $data)) { throw "Installed data folder not found: $data" }
if (Get-Process hwiniland -ErrorAction SilentlyContinue) { throw 'Exit Hwiniland from its tray menu first.' }
if ($DeleteWallpaperData) {
    $wall = Join-Path $data 'wallpapers'
    if (Test-Path -LiteralPath $wall) {
        $item = Get-Item -LiteralPath $wall -Force
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Wallpaper directory is a reparse point; refusing deletion.' }
        Remove-Item -LiteralPath $wall -Recurse -Force
    }
}
Write-Host 'In data/config.toml, set [taskbar] autohide = true and hide = "always"; then restart Hwiniland.'
