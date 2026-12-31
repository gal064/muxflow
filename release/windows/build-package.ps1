param(
    [string]$ReleaseTag = $env:MUXFLOW_RELEASE_TAG
)

$ErrorActionPreference = 'Stop'

$repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
Set-Location $repo

$version = (Select-String -Path 'apps\desktop-gpui\Cargo.toml' -Pattern '^version = "(.+)"$').Matches[0].Groups[1].Value
$output = if ($env:MUXFLOW_RELEASE_OUTPUT_DIR) { $env:MUXFLOW_RELEASE_OUTPUT_DIR } else { Join-Path $repo 'tmp\release' }
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $repo 'tmp\target\windows' }

# The Windows package has no local helper. Check helper and Install helper
# download the remote host's helper from the upstream release this package was
# built from, so the release tag must be baked in at compile time. Use an
# explicit tag when building offline or from an unreleased commit.
if (-not $ReleaseTag) {
    try {
        $latest = Invoke-RestMethod -Uri 'https://github.com/gal064/muxflow/releases/latest/download/latest.json' -TimeoutSec 20
        if ($latest.version -eq $version -and $latest.tag) {
            $ReleaseTag = [string]$latest.tag
        }
    } catch {
        Write-Warning "Could not read the latest release manifest: $($_.Exception.Message)"
    }
}
# Offline builds fall back to the tag this tree's helpers were published
# under, so a network failure cannot bake a tag that has no helpers.
if (-not $ReleaseTag) {
    $pinned = Join-Path $PSScriptRoot 'helper-release-tag.txt'
    if (Test-Path $pinned) {
        $ReleaseTag = (Get-Content $pinned -Raw).Trim()
        Write-Warning "Using the pinned helper release tag $ReleaseTag"
    }
}
if (-not $ReleaseTag) { $ReleaseTag = "v$version" }
$env:MUXFLOW_RELEASE_TAG = $ReleaseTag
Write-Host "Building Muxflow $version for Windows (helper release tag: $ReleaseTag)"

New-Item -ItemType Directory -Force -Path $output, $target | Out-Null
$env:CARGO_TARGET_DIR = $target

cargo build --locked --release -p muxflow-gpui

$binary = Join-Path $target 'release\muxflow-gpui.exe'
if (-not (Test-Path $binary)) {
    throw "Windows desktop binary was not produced at $binary"
}

$packageName = "muxflow-$version-windows-x86_64"
# Stage outside tmp/release so a previously extracted copy that is still
# running never locks the folder out of a rebuild.
$stagingRoot = Join-Path ([IO.Path]::GetTempPath()) ("muxflow-package-" + [guid]::NewGuid().ToString('N'))
$package = Join-Path $stagingRoot $packageName
try {
    New-Item -ItemType Directory -Force -Path (Join-Path $package 'bin'), (Join-Path $package 'docs') | Out-Null
    Copy-Item $binary (Join-Path $package 'bin\muxflow.exe')
    Copy-Item 'LICENSE' (Join-Path $package 'LICENSE')
    Copy-Item 'README.md' (Join-Path $package 'README.md')
    Copy-Item 'docs\windows.md' (Join-Path $package 'docs\windows.md')
    Copy-Item 'release\windows\install.ps1' (Join-Path $package 'install.ps1')
    Copy-Item 'release\windows\install.cmd' (Join-Path $package 'install.cmd')

    $archive = Join-Path $output "$packageName.zip"
    if (Test-Path $archive) { Remove-Item -Force $archive }
    Compress-Archive -Path $package -DestinationPath $archive
} finally {
    Remove-Item -Recurse -Force $stagingRoot -ErrorAction SilentlyContinue
}
$sha256 = [System.Security.Cryptography.SHA256]::Create()
try {
    $digest = [BitConverter]::ToString($sha256.ComputeHash([IO.File]::ReadAllBytes($archive))).Replace('-', '').ToLowerInvariant()
} finally {
    $sha256.Dispose()
}
"$digest  $([IO.Path]::GetFileName($archive))" | Set-Content "$archive.sha256"
Write-Output $archive
