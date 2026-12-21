## Update the desktop, your hosts and your phone together

This release changes the protocol (major 7). A phone app older than 0.1.57
cannot connect to a 0.1.57 host, and a 0.1.57 phone cannot connect to an
older host: the phone says the helper is not compatible and offers **Update
app** and **Update desktop**. Update the desktop, then use Settings → Check helper →
Upgrade helper for each SSH host. On Android, install the APK below or tap
**Update app**; on iOS, update from TestFlight.

## Chats reopen at once, even on a slow connection

Desktop and phone now keep a chat's timeline when you leave it. Reopening a
chat or reconnecting shows it straight away and fetches only what changed.
Long tool output is loaded when you expand it or copy it.

## Voice mode on your phone

- A toggle beside Keyboard makes voice mode fill the screen. A strip at the
  top replays the latest reply and says when the agent is working or waiting
  for you. Android's Back makes it small again.
- Music and other audio now pause for the whole of voice mode instead of
  getting quieter, and come back when you leave it.
- Spoken replies are louder, close to music at the same volume.

## Other changes

- On your phone, Details has a **Pin** button next to Snooze and Close agent.
- The phone uses much less data: the connection is compressed, Git diffs and
  file previews send less, and slow file transfers keep going instead of
  timing out.
- Desktop and phone load Git diffs and download folders faster.
- On desktop, closing an editor tab waits for the last save to finish. If a
  save fails, the draft is kept, and you can save it as a new local copy.

## Install

Download the [installer](https://github.com/gal064/muxflow/releases/download/{{TAG}}/install.sh)
on macOS or Linux. To install this version, run
`MUXFLOW_VERSION={{TAG}} bash install.sh` from the download directory.

Make sure [tmux](https://github.com/tmux/tmux/wiki/Installing) is installed on
your machine and on every machine you connect to.

For Android, install `muxflow-{{VERSION}}-android.apk` below.
