param(
    [string]$Source = $PSScriptRoot,
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\Muxflow'),
    [switch]$Startup,
    [switch]$Uninstall,
    [switch]$PurgeData
)

$ErrorActionPreference = 'Stop'

$installRoot = [System.IO.Path]::GetFullPath($InstallDir).TrimEnd('\', '/')
$installPrefix = "$installRoot\"
$markerFile = Join-Path $installRoot '.muxflow-install'
$startMenu = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Muxflow.lnk'
$desktop = Join-Path ([Environment]::GetFolderPath('Desktop')) 'Muxflow.lnk'
$startupLink = Join-Path ([Environment]::GetFolderPath('Startup')) 'Muxflow.lnk'
$exe = Join-Path $installRoot 'bin\muxflow.exe'

function Stop-InstalledMuxflow {
    # Only the copy under this exact install directory: a sibling folder like
    # `Muxflow-dev` or an app running from somewhere else is left alone.
    Get-Process muxflow -ErrorAction SilentlyContinue |
        Where-Object {
            $_.Path -and ([System.IO.Path]::GetFullPath($_.Path)).StartsWith($installPrefix, 'OrdinalIgnoreCase')
        } |
        Stop-Process -Force -ErrorAction SilentlyContinue
}

function Test-ProtectedDirectory([string]$path) {
    $root = [System.IO.Path]::GetPathRoot($path).TrimEnd('\', '/')
    if ($path.Equals($root, 'OrdinalIgnoreCase')) { return $true }
    $protected = @(
        $env:USERPROFILE,
        $env:LOCALAPPDATA,
        $env:APPDATA,
        $env:ProgramFiles,
        ${env:ProgramFiles(x86)},
        $env:SystemRoot,
        (Join-Path $env:LOCALAPPDATA 'Programs')
    ) | Where-Object { $_ } | ForEach-Object { [System.IO.Path]::GetFullPath($_).TrimEnd('\', '/') }
    foreach ($dir in $protected) {
        if ($path.Equals($dir, 'OrdinalIgnoreCase')) { return $true }
    }
    return $false
}

function Remove-OwnedShortcut([string]$path) {
    if (-not (Test-Path -LiteralPath $path)) { return }
    try {
        $shell = New-Object -ComObject WScript.Shell
        $shortcut = $shell.CreateShortcut($path)
        $target = $shortcut.TargetPath
        if ($target -and -not ([System.IO.Path]::GetFullPath($target)).Equals($exe, 'OrdinalIgnoreCase')) {
            return
        }
    } catch {
        return
    }
    Remove-Item -LiteralPath $path -Force
}

function Remove-DirectoryIfEmpty([string]$path) {
    if (-not (Test-Path -LiteralPath $path)) { return }
    $item = Get-Item -LiteralPath $path -Force
    if ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) { return }
    if (-not (Get-ChildItem -LiteralPath $path -Force | Select-Object -First 1)) {
        Remove-Item -LiteralPath $path -Force
    }
}

function New-Shortcut([string]$path) {
    $shell = New-Object -ComObject WScript.Shell
    $shortcut = $shell.CreateShortcut($path)
    $shortcut.TargetPath = $exe
    $shortcut.WorkingDirectory = $installRoot
    $shortcut.IconLocation = "$exe,0"
    $shortcut.Description = 'Muxflow'
    $shortcut.Save()
}

if ($Uninstall) {
    if (Test-ProtectedDirectory $installRoot) {
        throw "Refusing to uninstall from protected directory: $installRoot"
    }
    if (Test-Path -LiteralPath $installRoot) {
        $dirItem = Get-Item -LiteralPath $installRoot -Force
        if ($dirItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
            throw "Refusing to uninstall from symlink or junction: $installRoot"
        }
        $hasMarker = (Test-Path -LiteralPath $markerFile) -or (Test-Path -LiteralPath (Join-Path $installRoot 'install.ps1'))
        if (-not ((Test-Path -LiteralPath $exe) -and $hasMarker)) {
            throw "Refusing to remove ${installRoot}: it does not look like a Muxflow installation created by this installer"
        }
    }

    Stop-InstalledMuxflow
    Remove-OwnedShortcut $startMenu
    Remove-OwnedShortcut $desktop
    Remove-OwnedShortcut $startupLink

    if (Test-Path -LiteralPath $installRoot) {
        foreach ($rel in @(
            'bin\muxflow.exe',
            'docs\windows.md',
            'LICENSE',
            'README.md',
            'install.ps1',
            'install.cmd',
            '.muxflow-install'
        )) {
            $candidate = Join-Path $installRoot $rel
            if (Test-Path -LiteralPath $candidate) {
                Remove-Item -LiteralPath $candidate -Force
            }
        }
        Remove-DirectoryIfEmpty (Join-Path $installRoot 'bin')
        Remove-DirectoryIfEmpty (Join-Path $installRoot 'docs')
        Remove-DirectoryIfEmpty $installRoot
    }

    if ($PurgeData) {
        foreach ($dir in @(
            (Join-Path $env:APPDATA 'dev.muxflow.desktop'),
            (Join-Path $env:LOCALAPPDATA 'dev.muxflow.desktop'),
            (Join-Path $env:LOCALAPPDATA 'muxflow')
        )) {
            if (Test-Path -LiteralPath $dir) {
                $item = Get-Item -LiteralPath $dir -Force
                if (-not ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint)) {
                    Remove-Item -LiteralPath $dir -Recurse -Force
                }
            }
        }
    }
    Write-Output "Muxflow was removed from $installRoot"
    exit 0
}

if (Test-ProtectedDirectory $installRoot) {
    throw "Refusing to install directly into protected directory: $installRoot"
}

$sourceExe = Join-Path $Source 'bin\muxflow.exe'
if (-not (Test-Path -LiteralPath $sourceExe)) {
    throw "muxflow.exe was not found at $sourceExe; extract the release zip and run this script from its folder"
}

# Upgrade in place: stop the copy this installer owns if it is still running,
# so the executable can be replaced.
Stop-InstalledMuxflow

New-Item -ItemType Directory -Force -Path (Join-Path $installRoot 'bin'), (Join-Path $installRoot 'docs') | Out-Null
Copy-Item -LiteralPath $sourceExe -Destination $exe -Force
foreach ($file in @('LICENSE', 'README.md', 'install.ps1', 'install.cmd')) {
    $from = Join-Path $Source $file
    if (Test-Path -LiteralPath $from) { Copy-Item -LiteralPath $from -Destination (Join-Path $installRoot $file) -Force }
}
$docs = Join-Path $Source 'docs\windows.md'
if (Test-Path -LiteralPath $docs) { Copy-Item -LiteralPath $docs -Destination (Join-Path $installRoot 'docs\windows.md') -Force }
Set-Content -LiteralPath $markerFile -Value 'muxflow-windows-install' -NoNewline

New-Shortcut $startMenu
New-Shortcut $desktop
if ($Startup) { New-Shortcut $startupLink }

Write-Output "Installed Muxflow at $installRoot"
Write-Output "Start Menu shortcut: $startMenu"
Write-Output "Desktop shortcut:    $desktop"
if ($Startup) { Write-Output "Starts at sign-in:   $startupLink" }
