# Windows remote client

Muxflow for Windows is a desktop client for remote hosts. The Windows process
does not provide a local tmux server or a Windows `muxflow-host`. Each host
entry connects over OpenSSH to Linux, macOS, or WSL2 and starts the helper on
that machine.

## Requirements

- Windows 10 or Windows 11 x64
- The Windows OpenSSH Client feature (`ssh.exe` in PowerShell)
- tmux 3.3 or newer on the remote host
- Internet access to GitHub releases for the first helper install, unless the
  helper path is supplied locally (see below)
- An SSH key, agent, or other OpenSSH authentication method that already works
  with `ssh <host>`

WSL2 can be used as the host by adding its SSH endpoint or a configured SSH
alias. The host still needs tmux and the helper installed inside the WSL2
distribution.

## Install for the current user

The release zip is portable, but Windows works best with an installed copy and
a shortcut. Extract the zip and run `install.cmd` (or `install.ps1` from a
PowerShell prompt). It copies the app to `%LOCALAPPDATA%\Programs\Muxflow`,
which is on the system drive, and creates Start Menu and Desktop shortcuts
that use the app icon:

```powershell
powershell -ExecutionPolicy Bypass -File install.ps1
```

Add `-Startup` to also start Muxflow when you sign in, and
`-InstallDir <path>` to install elsewhere. To remove the installed copy and
its shortcuts, run `install.ps1 -Uninstall`; add `-PurgeData` to also remove
saved profiles, state, and the helper cache.

## First connection

1. Verify the connection in PowerShell with `ssh <host>`.
2. Open Muxflow and choose **Connection settings**.
3. Add an **SSH** host and enter the host name or OpenSSH config alias.
4. Use **Check helper**, then **Install helper** when the helper is missing.
5. Connect and select the session, window, and pane to manage.

The Windows client runs helper probes and installs directly over plain `ssh`
processes: it checks tmux, the remote OS and architecture, verifies digests,
replaces the helper with a rollback-safe transaction, and restarts the daemon
at `~/.local/bin/muxflow-host`. A release package embeds the tag of the
upstream release it was built from, and downloads that release's matching
`linux-x86_64`, `linux-aarch64`, or `macos-aarch64` helper into
`%LOCALAPPDATA%\muxflow\helpers` on first use.

For offline installs or a helper built locally, point
`ADE_HOST_HELPER_LINUX_X86_64_PATH`, `ADE_HOST_HELPER_LINUX_AARCH64_PATH`, or
`ADE_HOST_HELPER_MACOS_AARCH64_PATH` at a helper executable and set
`MUXFLOW_HELPER_RELEASE_URL` to a local mirror of a release's `helpers.json`
and `.gz` assets when testing a published tag.

The client keeps interactive and file-transfer bridges as independent SSH
processes. Windows does not use Unix SSH ControlMaster sockets. This keeps
connections compatible with the built-in OpenSSH client and with hosts reached
through WSL2 or a jump host.

## Build a portable package

Run this command from the repository in a PowerShell prompt with the Rust
MSVC toolchain and Visual Studio C++ Build Tools installed.

```powershell
powershell -ExecutionPolicy Bypass -File release/windows/build-package.ps1
```

The script bakes a helper release tag into the binary (`MUXFLOW_RELEASE_TAG`).
When it is not set explicitly, the script uses the tag of the latest published
release if that release has the same version as the tree. If the manifest
cannot be read, it uses the tag pinned in
`release/windows/helper-release-tag.txt`, so an offline build still downloads
helpers from a real release. Override it for offline or unreleased builds:

```powershell
powershell -ExecutionPolicy Bypass -File release/windows/build-package.ps1 -ReleaseTag v0.1.53-ios
```

The script writes a portable zip and a SHA-256 file under `tmp/release`. The
package contains `bin/muxflow.exe`, `README.md`, `LICENSE`, `docs/windows.md`,
`install.ps1`, and `install.cmd`. It does not include a remote helper because
helpers must match the target host's operating system and architecture; the
binary downloads and verifies the matching helper from the embedded release
tag. The executable embeds the Muxflow icon (`assets/app-icon.ico`, generated
from the shared icon) as Windows resource ID 1, which GPUI's Windows backend
loads for the window, taskbar, and shortcuts.

## Windows-specific behavior

- `muxflow.exe` is built as a GUI-subsystem executable. It starts without a
  console window, and the `ssh`, PowerShell toast, and `taskkill` child
  processes are created with `CREATE_NO_WINDOW`, so closing a terminal cannot
  end the app and background children do not flash console windows.
- The custom title bar draws minimize, maximize/restore, and close buttons on
  the right, matching the Linux client. Double-clicking the bar toggles
  maximize.
- Links in Markdown, chat, and terminal output open in the default browser
  through `ShellExecuteW`.
- Downloads open with their registered Windows application through
  `ShellExecuteW` and can be revealed and selected in File Explorer.
- Text clipboard integration uses the Windows clipboard. Remote clipboard
  transfers continue over the SSH bulk bridge.
- The remote desktop viewer is not available in the Windows client yet; the
  Desktop button reports that clearly instead of failing to start a viewer.
- Agent notifications use the Windows toast API through the system PowerShell
  and support tag-based withdrawal. Portable notifications do not provide
  click-to-focus activation until an installed AppUserModelID and COM
  activator are available.
- Update checks still notice new releases. Automatic installation is disabled
  in the portable Windows build; the update action opens the release page so
  the new zip can be downloaded and replaced manually.
- A Windows profile list starts empty. Add an SSH profile before connecting.
