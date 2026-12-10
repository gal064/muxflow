# Remote hosts and the managed helper

Remote connections use the system OpenSSH client. Authentication prompts,
known-host verification, agent forwarding policy, `ProxyJump`, and key choice
remain OpenSSH responsibilities. The app creates a private temporary control
socket and uses separate non-multiplexed bulk connections so transfers do not
starve terminal and notification traffic. No public or TCP listener is opened.

## Helper lifecycle

The remote `muxflow-host` binary is installed under
`~/.local/bin/muxflow-host` only after explicit confirmation. Installation:

1. probes OS and architecture;
2. chooses the helper built for that OS and architecture: the desktop's own
   helper for a host of the same kind, otherwise the one the desktop's release
   publishes (see below);
3. uploads to a private temporary path;
4. verifies SHA-256, OS and architecture;
5. atomically replaces the managed binary; and
6. restores the previous helper if the new handshake fails.

An incompatible helper makes the UI read-only until an explicit upgrade
succeeds. Mutations created before a disconnect are never replayed.

### Helpers for hosts of another kind

A package carries only the helper for its own OS and architecture. For any
other host (a Linux server from a Mac, a Mac or an ARM64 server from an x86-64
Linux desktop), the desktop downloads the helper from the GitHub release it was
built from: first `helpers.json`, which names each published helper with its
SHA-256 and size, then the gzipped helper, which must match both. Both are kept
under `~/Library/Caches/dev.muxflow.desktop/helpers/<tag>` on macOS and
`~/.cache/muxflow/helpers/<tag>` on Linux, so each is downloaded once per
release; a newer release's cache replaces the older one.

So the first install or upgrade onto such a host after updating the app needs
access to `github.com`, and checking the helper of such a host reads the
small `helpers.json` once. A development or locally built package has no
release to download from. For those, or for a machine without internet access,
set `ADE_HOST_HELPER_<TARGET>_PATH` (for example
`ADE_HOST_HELPER_LINUX_X86_64_PATH`) to a helper built from the same sources,
such as one from `release/linux/build-compatible-host.sh`.

## Open a remote desktop

In **Remote**, choose a connected SSH host and select **Open Desktop**. The
browser on your computer shows the host’s Wayland display, including other
windows on the shared screen, and can send keyboard and mouse input. Select
**Stop Sharing** or close the browser tab to end the session. The session also
ends after 15 minutes.

Install [WayVNC](https://github.com/any1/wayvnc) on the Linux host and run a
Wayland session with a WayVNC-compatible compositor, such as Hyprland or Sway,
under the SSH account. Install
[noVNC](https://github.com/novnc/noVNC) and
[websockify 0.11 or later](https://github.com/novnc/websockify) on the macOS or Linux computer
running Muxflow. If either is missing, **Open Desktop** shows a command that
installs it. To install both yourself:

```sh
mkdir -p ~/.local/share/novnc && curl -fsSL https://github.com/novnc/noVNC/archive/refs/tags/v1.7.0.tar.gz | tar -xz --strip-components=1 -C ~/.local/share/novnc
uv tool install 'websockify>=0.11'
```

Muxflow looks for noVNC in `~/.local/share/novnc`, then `/usr/share/novnc`
(Linux packages). For another location, set `MUXFLOW_NOVNC_DIR` in Muxflow’s
environment to the directory containing `vnc.html` and `core/`.
The viewer uses a temporary loopback address and the host’s private VNC socket
over SSH.

## Remote requirements

- Linux (x86-64 or ARM64), or macOS on Apple Silicon. Intel Macs are not
  supported as hosts.
- tmux 3.3 or newer. On a Mac, Homebrew (`/opt/homebrew/bin/tmux`) and
  MacPorts are found even though macOS SSH sessions do not have them on PATH.
- Git for Git features
- a writable home directory
- OpenSSH access as the normal user. On a Mac, turn on System Settings →
  General → Sharing → Remote Login (Tailscale's own SSH server does not run in
  the Tailscale Mac app), and turn on "Allow full disk access for remote users"
  under its ⓘ so the helper can read Documents, Desktop and Downloads.

The daemon socket and runtime files are user-only. A daemon restart does not
restart tmux. If remote setup fails, run the installed helper's `doctor` command
locally on that host and generate a redacted support bundle as described in
[`diagnostics-privacy-security.md`](diagnostics-privacy-security.md).

Use a UTF-8 locale when session/window names contain Unicode. tmux under a
minimal POSIX locale may normalize non-ASCII characters; names containing
spaces are supported. Session and window renames are bidirectional and
authoritative after reconnect. Pane titles remain owned by tmux/terminal apps.
