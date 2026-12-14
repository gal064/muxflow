## Faster SSH recovery after desktop wake

Muxflow checks whether your existing session still works when you open your
laptop. If the link has dropped, Muxflow retries a stalled first SSH connection
after four seconds instead of ten. Your workspaces stay visible while Muxflow
reconnects. The banner shows progress through repeated connection timeouts
and still reports sign-in failures.

## Chat and History

- If you send a message while its files are uploading, the composer shows
  upload progress. Cancel the queued send to keep editing the draft.
- Messages sent to Claude Code while it was working stay in the chat when
  you reopen it.
- History groups sessions under Snoozed, Running and Recent on desktop and
  mobile.

## On your phone

- Voice mode retries transcription once if the connection drops. Spoken
  replies use less bandwidth.
- Long lines of prose in Markdown code blocks wrap to fit the screen.

## Install

Download the [installer](https://github.com/gal064/muxflow/releases/download/{{TAG}}/install.sh)
on macOS or Linux. To install this version, run
`MUXFLOW_VERSION={{TAG}} bash install.sh` from the download directory.

Make sure [tmux](https://github.com/tmux/tmux/wiki/Installing) is installed on
your machine and on every machine you connect to.

For Android, install `muxflow-{{VERSION}}-android.apk` below.
