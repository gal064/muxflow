# Windows remote client

Muxflow for Windows is a desktop client for remote hosts. The Windows process
does not provide a local tmux server or a Windows `muxflow-host`. Each host
entry connects over OpenSSH to Linux, macOS, or WSL2 and starts the helper on
that machine.

## Requirements

- Windows 10 or Windows 11 x64
- The Windows OpenSSH Client feature (`ssh.exe` in PowerShell)
- tmux 3.3 or newer on the remote host
- `muxflow-host` installed at `~/.local/bin/muxflow-host` on the remote host
- An SSH key, agent, or other OpenSSH authentication method that already works
  with `ssh <host>`

WSL2 can be used as the host by adding its SSH endpoint or a configured SSH
alias. The host still needs tmux and the helper installed inside the WSL2
distribution.

## First connection

1. Verify the connection in PowerShell with `ssh <host>`.
2. Open Muxflow and choose **Connection settings**.
3. Add an **SSH** host and enter the host name or OpenSSH config alias.
4. Use **Check helper**, then **Install helper** when the helper is missing.
5. Connect and select the session, window, and pane to manage.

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

The script writes a portable zip and a SHA-256 file under `tmp/release`. The
package contains `bin/muxflow.exe`, `README.md`, and `LICENSE`. It does not
include a remote helper because helpers must match the target host's operating
system and architecture.

## Windows-specific behavior

- Downloads open with Windows Explorer and can be revealed with `/select`.
- Text clipboard integration uses the Windows clipboard. Remote clipboard
  transfers continue over the SSH bulk bridge.
- Agent notifications use the Windows toast API through the system
  PowerShell. Portable notifications do not provide click-to-focus activation
  until an installed AppUserModelID and COM activator are available.
- A Windows profile list starts empty. Add an SSH profile before connecting.
