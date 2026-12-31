## /goal in Codex chats

`/goal <objective>` now works in a Codex chat, on desktop and phone: Codex
keeps working, turn after turn, until the objective is met.

- `/goal` shows the goal and how it stands. `/goal pause`, `/goal resume` and
  `/goal clear` work at any time, also while Codex is working.
- Stop pauses the goal, so it does not start again by itself. Going back to an
  earlier message pauses it too.
- A model, effort, speed or permission change does not reach a goal that is
  already running. Press Stop, then send `/goal resume` to apply it.

To get it on an SSH host, use Settings → Check helper → Upgrade helper after
updating the desktop.

## Other changes

- On desktop, fields in the automation editor no longer lose their right
  border or their focus ring at the edge of the dialog.
- Security: `zbus`, the Linux D-Bus library, is updated for
  RUSTSEC-2026-0724 and RUSTSEC-2026-0740.

## Updating from 0.1.57 or older

Version 0.1.58 changed the protocol (major 7). Update the desktop, your hosts
and your phone together: older phone apps cannot connect to this version. A
0.1.58 phone app works with it.

## Install

Download the [installer](https://github.com/gal064/muxflow/releases/download/{{TAG}}/install.sh)
on macOS or Linux. To install this version, run
`MUXFLOW_VERSION={{TAG}} bash install.sh` from the download directory.

Make sure [tmux](https://github.com/tmux/tmux/wiki/Installing) is installed on
your machine and on every machine you connect to.

For Android, install `muxflow-{{VERSION}}-android.apk` below.
