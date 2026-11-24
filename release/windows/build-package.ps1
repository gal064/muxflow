$ErrorActionPreference = 'Stop'

$repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
Set-Location $repo

$version = (Select-String -Path 'apps\desktop-gpui\Cargo.toml' -Pattern '^version = "(.+)"$').Matches[0].Groups[1].Value
$output = if ($env:MUXFLOW_RELEASE_OUTPUT_DIR) { $env:MUXFLOW_RELEASE_OUTPUT_DIR } else { Join-Path $repo 'tmp\release' }
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $repo 'tmp\target\windows' }

New-Item -ItemType Directory -Force -Path $output, $target | Out-Null
$env:CARGO_TARGET_DIR = $target

cargo build --locked --release -p muxflow-gpui

$binary = Join-Path $target 'release\muxflow-gpui.exe'
if (-not (Test-Path $binary)) {
    throw "Windows desktop binary was not produced at $binary"
}

$package = Join-Path $output "muxflow-$version-windows-x86_64"
if (Test-Path $package) { Remove-Item -Recurse -Force $package }
New-Item -ItemType Directory -Force -Path (Join-Path $package 'bin') | Out-Null
Copy-Item $binary (Join-Path $package 'bin\muxflow.exe')
Copy-Item 'LICENSE' (Join-Path $package 'LICENSE')
Copy-Item 'README.md' (Join-Path $package 'README.md')

$archive = Join-Path $output "muxflow-$version-windows-x86_64.zip"
if (Test-Path $archive) { Remove-Item -Force $archive }
Compress-Archive -Path $package -DestinationPath $archive
$sha256 = [System.Security.Cryptography.SHA256]::Create()
try {
    $digest = [BitConverter]::ToString($sha256.ComputeHash([IO.File]::ReadAllBytes($archive))).Replace('-', '').ToLowerInvariant()
} finally {
    $sha256.Dispose()
}
"$digest  $([IO.Path]::GetFileName($archive))" | Set-Content "$archive.sha256"
Write-Output $archive
