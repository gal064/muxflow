param(
    [string]$Source = $PSScriptRoot,
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\Muxflow'),
    [switch]$Startup,
    [switch]$Uninstall,
    [switch]$PurgeData
)

$ErrorActionPreference = 'Stop'

$startMenu = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Muxflow.lnk'
$desktop = Join-Path ([Environment]::GetFolderPath('Desktop')) 'Muxflow.lnk'
$startupLink = Join-Path ([Environment]::GetFolderPath('Startup')) 'Muxflow.lnk'
$exe = Join-Path $InstallDir 'bin\muxflow.exe'

function Remove-Shortcut([string]$path) {
    if (Test-Path $path) { Remove-Item -Force $path }
}

function New-Shortcut([string]$path) {
    $shell = New-Object -ComObject WScript.Shell
    $shortcut = $shell.CreateShortcut($path)
    $shortcut.TargetPath = $exe
    $shortcut.WorkingDirectory = $InstallDir
    $shortcut.IconLocation = "$exe,0"
    $shortcut.Description = 'Muxflow'
    $shortcut.Save()
}

if ($Uninstall) {
    # Only the copy this installer owns: an app running from somewhere else is
    # left alone.
    Get-Process muxflow -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -and $_.Path.StartsWith($InstallDir, 'OrdinalIgnoreCase') } |
        Stop-Process -Force -ErrorAction SilentlyContinue
    Remove-Shortcut $startMenu
    Remove-Shortcut $desktop
    Remove-Shortcut $startupLink
    if (Test-Path $InstallDir) { Remove-Item -Recurse -Force $InstallDir }
    if ($PurgeData) {
        foreach ($dir in @(
            (Join-Path $env:APPDATA 'dev.muxflow.desktop'),
            (Join-Path $env:LOCALAPPDATA 'dev.muxflow.desktop'),
            (Join-Path $env:LOCALAPPDATA 'muxflow')
        )) {
            if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
        }
    }
    Write-Output "Muxflow was removed from $InstallDir"
    exit 0
}

$sourceExe = Join-Path $Source 'bin\muxflow.exe'
if (-not (Test-Path $sourceExe)) {
    throw "muxflow.exe was not found at $sourceExe; extract the release zip and run this script from its folder"
}

# Upgrade in place: stop the copy this installer owns if it is still running,
# so the executable can be replaced.
Get-Process muxflow -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -and $_.Path.StartsWith($InstallDir, 'OrdinalIgnoreCase') } |
    Stop-Process -Force -ErrorAction SilentlyContinue

New-Item -ItemType Directory -Force -Path (Join-Path $InstallDir 'bin'), (Join-Path $InstallDir 'docs') | Out-Null
Copy-Item $sourceExe (Join-Path $InstallDir 'bin\muxflow.exe') -Force
foreach ($file in @('LICENSE', 'README.md', 'install.ps1', 'install.cmd')) {
    $from = Join-Path $Source $file
    if (Test-Path $from) { Copy-Item $from (Join-Path $InstallDir $file) -Force }
}
$docs = Join-Path $Source 'docs\windows.md'
if (Test-Path $docs) { Copy-Item $docs (Join-Path $InstallDir 'docs\windows.md') -Force }

New-Shortcut $startMenu
New-Shortcut $desktop
if ($Startup) { New-Shortcut $startupLink }

Write-Output "Installed Muxflow at $InstallDir"
Write-Output "Start Menu shortcut: $startMenu"
Write-Output "Desktop shortcut:    $desktop"
if ($Startup) { Write-Output "Starts at sign-in:   $startupLink" }
