# Workspace restore: the host recreates its tmux sessions after the server dies

Status: implemented.

## Summary

A tmux server does not survive a reboot, a crash, or a `kill-server`, and
everything inside it — sessions, windows, the agents running in them — is
gone. Workspace restore is the host remembering the sessions it has seen,
with the directory of every window, and recreating them when a new server
starts. Muxflow does not start tmux itself: after a reboot the sessions come
back once something starts a tmux server again — you, a login script, or a
create from a Muxflow client. It lives on the host, not on any client, for
two reasons:

- The record outlives every client. A desktop only sees what happened while
  it was connected; the host watches sessions close and knows the difference
  between "the user killed it" and "the server died".
- One implementation serves the phone and every desktop.

Off until asked, per host. While off the host remembers nothing, so a person
who turned it off can trust that no paths of theirs are kept.

## Using it

Switch it on in **Settings → Workspace → Reopen after a tmux loss**, for the
host on screen. The switch belongs to the host — the same answer shows from
every device that asks — and enabling starts the record from what is open
then. The row also shows what the host remembered when Settings was opened.

## How it works

The host's `workspace_restore` plugin looks at the live view every 15 seconds
(one `list-panes -a`) and keeps a record in the state directory:

- Linux: `~/.local/state/muxflow/workspace-restore.json`
- macOS: `~/Library/Application Support/dev.muxflow.desktop/workspace-restore.json`

The record holds the sessions and, per window, the directory of its first
pane. Window names are deliberately not stored: recreating one would take
`new-window -n`, which switches tmux's automatic renaming off for that window
forever.

The server's identity — the dev:ino of its socket, the same string the
topology publishes, plus the server's pid, because a filesystem may give a
new socket the inode number the old one freed — decides everything:

- **Same identity, changed sessions.** The live view is the whole truth. A
  session the user closed leaves the record here; it stays closed.
- **A close between two looks.** tmux exits the moment its last session
  closes, so a look alone would keep that session. The plugin keeps its own
  entry in tmux's `session-closed` hook (index 7310, re-asserted every
  look), which appends the closed session's name to
  `workspace-restore.closed` beside the record; the next look drops those
  sessions before anything is recreated. A dying server runs the hook too —
  `kill-server`, or a SIGTERM with a client attached, for one of its
  sessions — so the hook first connects back to the server and writes only
  if it answers: an exiting tmux refuses new clients, so a dying server's
  sessions stay remembered. A few rare gaps remain, in each of which the
  session comes back once: sessions closed by one tmux command
  (`kill-session -t a \; kill-session -t b`) or by a script within
  milliseconds can lose the last close; a last session whose program exits
  on its own with no client attached at all is not waited for; a session
  renamed and then closed within one look is noted under its new name; and
  a `set-hook -g session-closed` of the user's removes the entry until the
  next look. The automation workspace is
  never remembered: its runs belong to the automations plugin.
- **A different identity.** The old server is gone and another is here. Every
  remembered session that is not already open is recreated: `new-session -c`
  for its first window, `new-window -c` for the rest, each at the directory
  it was last in. A directory that no longer exists starts that window at
  tmux's own choice instead — the session coming back is worth more than the
  exact starting point. The new server's live view becomes the record.
- **No server at all.** The record holds the layout the last server had, and
  the loss is noted, so the next server is a new one even if it reuses the
  socket path.

Everything is capped and re-checked on read (session and window counts, name
and directory shape), and a record written by a future version is refused
rather than half-trusted.

## Wire

`OPERATION_WORKSPACE_RESTORE` (`workspace_restore.proto`) with two actions:
`GET` reads the switch and the remembered layout, `SET_ENABLED` moves the
switch and answers with the layout that follows. The desktop Settings is the
only caller; there are no events, and older clients never send the operation,
so it is additive and `PROTOCOL_MAJOR` stays.

## Removal

The host half is `apps/host/src/service/plugins/workspace_restore/` and its
lines in `plugins/mod.rs`; the desktop half is `apps/desktop-gpui/src/
host_restore/`, its Workspace-tab section, and its lines in `connection_ui/
mod.rs` and `connection_ui/backend.rs`. The proto file is separate;
`envelope.proto` names it in three places.
