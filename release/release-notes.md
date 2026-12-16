## OpenCode chat on desktop and mobile

Start `opencode` in Chat mode to see replies as they stream in, send
follow-ups while OpenCode is working, answer questions and approve or deny
commands. Reopen the chat to pick up where you left off.

If the host restarts while OpenCode is waiting for permission, the prompt
may disappear. Stop the turn and try again.

## Agents and History

- When a snooze ends, the session appears under **Woke** at the top of
  Agents. Open it to resume, or use the bell to snooze it again.
- History keeps shell prompts out of session titles.
- You can answer or skip a chat question from the command line with
  `muxflow-host chat answer`.

## Other fixes

- Terminal backgrounds now fill the desktop pane to the edges.
- Keeping a closed pane in tmux no longer disrupts discovery of other panes
  or leaves the agent listed as running.
- On your phone, SSH setup explains whether you need to create a key or
  the host rejected an existing one.
- Android switches back to media playback after recording with a Bluetooth
  headset.

## Install

Download the [installer](https://github.com/gal064/muxflow/releases/download/{{TAG}}/install.sh)
on macOS or Linux. To install this version, run
`MUXFLOW_VERSION={{TAG}} bash install.sh` from the download directory.

Make sure [tmux](https://github.com/tmux/tmux/wiki/Installing) is installed on
your machine and on every machine you connect to.

For Android, install `muxflow-{{VERSION}}-android.apk` below.
