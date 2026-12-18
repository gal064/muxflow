## Voice messages arrive even if you leave the chat

Once you let go of the mic, your voice message now reaches the agent even if
you go back, open another chat or switch apps while it is still being
transcribed or sent. It waits for a lost connection to come back. If it can't
be sent within 3 minutes, you are told, and the text is put in the chat's
reply field. A message you are still holding is discarded when you leave, as
before.

## Check for updates from Settings

- On desktop, Settings → Connection shows the installed version and lets you
  check for an update.
- On your phone, the new Settings → About does the same. Android installs the
  update; iOS opens TestFlight.

## Other fixes

- On your phone, relative links in a Markdown file (`./notes.md`) open the
  linked file.

## Install

Download the [installer](https://github.com/gal064/muxflow/releases/download/{{TAG}}/install.sh)
on macOS or Linux. To install this version, run
`MUXFLOW_VERSION={{TAG}} bash install.sh` from the download directory.

Make sure [tmux](https://github.com/tmux/tmux/wiki/Installing) is installed on
your machine and on every machine you connect to.

For Android, install `muxflow-{{VERSION}}-android.apk` below.
