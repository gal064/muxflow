//! Workspace restore: the host remembers the tmux sessions it has seen, with
//! the directory of every window, and recreates them when a new server comes
//! up after the old one died — a reboot, a crash, a `kill-server`. It does
//! not start tmux itself: the layout comes back once something does.
//!
//! It lives on the host, not the desktop, for two reasons the desktop version
//! could not answer. The record outlives every client: a desktop only sees
//! what happened while it was connected, while the host watches sessions
//! close and knows the difference between "the user killed it" (the same
//! server is still here, so the record follows the live view) and "the server
//! died" (the socket's identity changed, so the record is the layout to
//! recreate). And the phone gets the same recovery as every desktop, from one
//! implementation.
//!
//! The server's identity is the whole oracle: the dev:ino of its socket, as
//! [`crate::service::snapshot::server_identity`], and the server's pid. The
//! pid is there because a filesystem may hand a new socket the inode number
//! the old one just freed (ext4 does). So a changed identity means a new
//! server, and an unchanged one the same server no matter what was killed
//! on it.
//!
//! The live view is only looked at every [`TICK`], and tmux exits the moment
//! its last session closes, so a look alone would keep a session the user
//! closed just before the server went — the last one always. tmux's own
//! `session-closed` hook closes that gap: it writes each close down as it
//! happens, and the next tick drops it from the record before anything is
//! recreated (see [`hook_command`] and [`Tracker::forget_closed`]).
//!
//! Off until asked, per host, through `OPERATION_WORKSPACE_RESTORE`. While
//! off nothing is recorded, so a person who turned it off can trust that no
//! new paths are written. Enabling starts the record from what is open then.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    process::Command,
    sync::{Mutex, MutexGuard, OnceLock, PoisonError},
    time::Duration,
};

use anyhow::{Context, bail};
use tmux_agent_protocol::v1;

mod store;
#[cfg(test)]
mod tests;

use store::{Paths, Record, RememberedSession, RememberedWindow};

/// How often the live view is looked at. Structural truth is worth one
/// `list-panes` per quarter-minute, and the file is only written when the
/// layout actually moved.
const TICK: Duration = Duration::from_secs(15);

/// What `server_identity` answers when no server is up.
const NO_SERVER: &str = "tmux:none";

/// This plugin's entry in tmux's `session-closed` hook array. An index of its
/// own, so a hook the user keeps at the default index stays theirs; a
/// `set-hook -g session-closed` of theirs replaces the whole array, and the
/// next tick puts this entry back.
const CLOSED_HOOK: &str = "session-closed[7310]";

static STATE: OnceLock<Mutex<Tracker>> = OnceLock::new();

/// The tmux calls a tick makes. Injected so the state machine can be tested
/// without a server: the recorder in `tests` answers instead.
pub(super) struct Env<'a> {
    /// The socket identity of the server that answers now; [`NO_SERVER`]
    /// when no server is up.
    pub server_identity: &'a dyn Fn() -> String,
    /// Every pane on every session, or an error when tmux could not answer.
    /// An error changes nothing: the record waits for the next look.
    pub panes: &'a dyn Fn() -> anyhow::Result<Vec<Pane>>,
    /// A tmux command with the socket arguments, ready for its subcommand.
    pub tmux: &'a dyn Fn() -> anyhow::Result<Command>,
    /// Runs a built command and answers what it printed. Separated from the
    /// factory so a test can record what the restore would run without
    /// running it.
    pub exec: &'a dyn Fn(Command) -> anyhow::Result<String>,
}

/// One live pane, as the record's grouping needs it.
#[derive(Clone)]
pub(super) struct Pane {
    pub session: String,
    pub window: u32,
    pub pane: u32,
    pub path: String,
    /// The session is the automations plugin's workspace. Its runs are that
    /// plugin's to open and prune, so it is never remembered or recreated.
    pub automation: bool,
}

pub(super) fn start() -> tokio::task::JoinHandle<()> {
    tokio::spawn(async {
        let mut interval = tokio::time::interval(TICK);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            // A tick that panics poisons the lock; `tracker` takes the record
            // back as it stood, and the next tick carries on with it.
            let _ = tokio::task::spawn_blocking(|| {
                with_env(&crate::service::snapshot::tmux_command, |env| {
                    tracker().tick(env)
                })
            })
            .await;
        }
    })
}

/// `OPERATION_WORKSPACE_RESTORE`. Blocking on the record file, like every
/// detached handler.
pub(super) fn handle(request: v1::WorkspaceRestoreRequest) -> v1::Response {
    match v1::WorkspaceRestoreAction::try_from(request.action)
        .unwrap_or(v1::WorkspaceRestoreAction::Unspecified)
    {
        v1::WorkspaceRestoreAction::Get => tracker().response(),
        v1::WorkspaceRestoreAction::SetEnabled => {
            let mut tracker = tracker();
            with_env(&crate::service::snapshot::tmux_command, |env| {
                tracker.set_enabled(request.enabled, env)
            });
            tracker.response()
        }
        v1::WorkspaceRestoreAction::Unspecified => response_error(
            "invalid_workspace_restore",
            "a workspace restore request needs an action",
        ),
    }
}

fn response_error(code: &str, message: &str) -> v1::Response {
    v1::Response {
        ok: false,
        error_code: code.into(),
        display_message: message.into(),
        ..Default::default()
    }
}

/// The record, and where it and the hook's notes live.
pub(super) struct Tracker {
    paths: Paths,
    record: Record,
}

impl Tracker {
    fn new(paths: Paths) -> Self {
        let record = Record::load(&paths).unwrap_or_else(|_| {
            // A record that cannot be parsed is not a layout to recreate, and
            // it must not be parsed again every start: the file moves aside,
            // the same way history moves an unreadable sessions file.
            let _ = std::fs::rename(
                &paths.record,
                paths.record.with_extension("json.unreadable"),
            );
            Record::default()
        });
        Self { paths, record }
    }

    fn tick(&mut self, env: &Env) {
        if !self.record.enabled {
            // Off remembers nothing: no paths, no baselines.
            return;
        }
        let before = self.record.clone();
        // Asked before the hook's notes are taken: tmux waits for the hook
        // before it exits, so a server found gone or replaced here has
        // already written down the sessions the user closed on it.
        let identity = (env.server_identity)();
        self.forget_closed();
        if identity == NO_SERVER {
            // No server. The record holds the layout the last server had, and
            // noting the loss here is what makes the next server — even one
            // reborn on the same socket path — a new one to this record.
            self.record.server_identity = identity;
            self.save_if_moved(&before);
            return;
        }
        // Re-asserted every look: it lives in the server, so a new server
        // starts without it, and a user's `set-hook` may have replaced it.
        let _ = self.install_closed_hook(env);
        let Some(live) = live_of(env, &identity) else {
            // A tmux that will not answer is not evidence of anything: the
            // record waits for the next look.
            self.save_if_moved(&before);
            return;
        };
        let watched = &self.record.server_identity;
        if !watched.is_empty() && *watched != identity {
            // A different server than the record was watching: the old one
            // is gone, and the record is the layout to recreate.
            let present: BTreeSet<&str> = live.iter().map(|pane| pane.session.as_str()).collect();
            for session in &self.record.sessions {
                if present.contains(session.name.as_str()) {
                    // Already open: the user or a respawn beat us to it.
                    continue;
                }
                // One session that tmux refused must not stop the rest; the
                // next line of the record still gets its chance. It leaves
                // the record with the re-baseline below, so a refusal that
                // will not heal is not retried forever.
                let _ = recreate(env, session);
            }
            // Re-read with the recreates in. A listing that fails now keeps
            // the old record, old identity included, so the next tick tries
            // again — and finds the sessions just made already open.
            let Some(live) = live_of(env, &identity) else {
                self.save_if_moved(&before);
                return;
            };
            self.record = record_from_live(identity, &live);
        } else {
            // The same server, or the first one watched: the live view is the
            // whole truth. Sessions the user closed leave the record here.
            self.record = record_from_live(identity, &live);
        }
        self.save_if_moved(&before);
    }

    /// Drops from the record every session the `session-closed` hook wrote
    /// down since the last tick.
    fn forget_closed(&mut self) {
        // Moved aside before reading, so a line the hook appends meanwhile
        // lands in a new file for the next tick instead of being deleted.
        let taken = self.paths.closed.with_extension("closed.taken");
        if std::fs::rename(&self.paths.closed, &taken).is_err() {
            return;
        }
        let notes = std::fs::read_to_string(&taken).unwrap_or_default();
        let _ = std::fs::remove_file(&taken);
        // Each name has the hook's `_` in front: see `hook_command`.
        for name in notes.lines().filter_map(|line| line.strip_prefix('_')) {
            self.record.sessions.retain(|session| session.name != name);
        }
    }

    fn install_closed_hook(&self, env: &Env) -> anyhow::Result<()> {
        let mut command = (env.tmux)()?;
        let hook = hook_command(Path::new(command.get_program()), &self.paths.closed)?;
        command.args(["set-hook", "-g", CLOSED_HOOK, &hook]);
        (env.exec)(command).map(drop)
    }

    fn save_if_moved(&self, before: &Record) {
        if self.record != *before {
            let _ = self.record.save(&self.paths);
        }
    }

    /// Turns the feature on or off, saving only when the answer changes.
    /// Enabling starts from nothing: the layout right now, looked at at once
    /// so the answer already holds it, and no old record resurrected for a
    /// server that died while the feature was off. Disabling forgets the
    /// remembered directories and takes the hook off the server: a person
    /// who turned it off can trust that no paths of theirs are kept.
    fn set_enabled(&mut self, enabled: bool, env: &Env) {
        if enabled == self.record.enabled {
            return;
        }
        if enabled {
            // Notes from before are about a record that no longer exists.
            let _ = std::fs::remove_file(&self.paths.closed);
            // The server running now, so the first look sees a match unless
            // the server really is new.
            self.record = Record::current(true, (env.server_identity)(), Vec::new());
            let _ = self.record.save(&self.paths);
            self.tick(env);
        } else {
            if let Ok(mut command) = (env.tmux)() {
                command.args(["set-hook", "-gu", CLOSED_HOOK]);
                let _ = (env.exec)(command);
            }
            let _ = std::fs::remove_file(&self.paths.closed);
            self.record = Record::current(false, String::new(), Vec::new());
            let _ = self.record.save(&self.paths);
        }
    }

    fn response(&self) -> v1::Response {
        v1::Response {
            ok: true,
            workspace_restore: Some(v1::WorkspaceRestoreResponse {
                enabled: self.record.enabled,
                sessions: self
                    .record
                    .sessions
                    .iter()
                    .map(|session| v1::WorkspaceRestoreSession {
                        name: session.name.clone(),
                        windows: session
                            .windows
                            .iter()
                            .map(|window| v1::WorkspaceRestoreWindow {
                                directory: window.directory.clone(),
                            })
                            .collect(),
                    })
                    .collect(),
            }),
            ..Default::default()
        }
    }
}

/// The live view, if the server that answered is still the one looked at:
/// a server on its way down can answer `list-panes` with nothing, and that
/// is no layout to remember.
fn live_of(env: &Env, identity: &str) -> Option<Vec<Pane>> {
    let live = (env.panes)().ok()?;
    ((env.server_identity)() == identity).then_some(live)
}

fn tracker() -> MutexGuard<'static, Tracker> {
    STATE
        .get_or_init(|| Mutex::new(Tracker::new(Paths::under(&crate::paths::state_dir()))))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// The hook's command: the closed session's name, appended to `file` as a
/// line — but only while the server still takes new clients.
///
/// tmux runs `session-closed` for a session the user closes, and also while
/// it is being taken down: `kill-server`, or a SIGTERM (a reboot) with a
/// client attached, run it for one of the sessions going with it. A server
/// that is exiting refuses every new client, so a `display-message` back to
/// it tells the two apart: it answers for the user's close — the last one
/// included, because tmux waits for the hook's job before it exits (unless
/// no client at all is connected, see the docs) — and fails for a dying
/// server, whose sessions stay remembered. `-N` keeps the
/// probe from starting a server. The name goes behind a `_` so the shell
/// cannot read a leading `~` as a home directory. A failed write says
/// nothing in the panes.
fn hook_command(tmux: &Path, file: &Path) -> anyhow::Result<String> {
    let quotable = |path: &Path| -> anyhow::Result<String> {
        let text = path
            .to_str()
            .context("a workspace restore hook path is not UTF-8")?;
        // Inside sh single quotes inside a tmux double-quoted string, run
        // through tmux's format expansion: a path that would need escaping
        // at any of the three is refused rather than escaped.
        if text.contains(['\'', '"', '\\', '$', '#', '`']) || text.chars().any(char::is_control) {
            bail!("the workspace restore hook path {text:?} cannot be quoted for the hook");
        }
        Ok(text.to_owned())
    };
    let (tmux, path) = (quotable(tmux)?, quotable(file)?);
    Ok(format!(
        r#"run-shell "'{tmux}' -S #{{q:socket_path}} -N display-message -p ok >/dev/null 2>&1 && printf '%s\\n' _#{{q:hook_session_name}} 2>/dev/null >>'{path}'; true""#
    ))
}

/// The record the live view writes: sessions in name order (the order a
/// person reading `GET` expects), each holding its windows in strip order,
/// each window keeping the directory of its first pane.
fn record_from_live(identity: String, live: &[Pane]) -> Record {
    let mut grouped: BTreeMap<&str, BTreeMap<u32, &Pane>> = BTreeMap::new();
    for pane in live.iter().filter(|pane| !pane.automation) {
        let windows = grouped.entry(&pane.session).or_default();
        // The first pane of a window owns its directory: `pane_current_path`
        // of a split's second pane is wherever that split was made, which is
        // usually the same but is not what the window means.
        match windows.get(&pane.window) {
            Some(seen) if seen.pane <= pane.pane => {}
            _ => {
                windows.insert(pane.window, pane);
            }
        }
    }
    Record::current(
        true,
        identity,
        grouped
            .into_iter()
            .map(|(name, windows)| RememberedSession {
                name: name.to_owned(),
                windows: windows
                    .into_values()
                    .map(|pane| RememberedWindow {
                        directory: pane.path.clone(),
                    })
                    .collect(),
            })
            .collect(),
    )
}

/// Recreate one remembered session on a new server: `new-session` for its
/// first window, `new-window` for the rest, each at the directory it was
/// last in. A directory that no longer exists starts that window at tmux's
/// own choice instead — the session coming back is worth more than the
/// exact starting point, and the agent that lives there will say so.
fn recreate(env: &Env, session: &RememberedSession) -> anyhow::Result<()> {
    let action = v1::TmuxAction {
        name: session.name.clone(),
        directory: usable_directory(session.windows.first()),
        ..Default::default()
    };
    // The same builder a desktop's create goes through: name validation,
    // directory resolution, a detached session running the login shell.
    // `-N`: if the server went away since the look, this must not start one.
    let mut command = (env.tmux)()?;
    command.arg("-N");
    crate::service::tmux_actions::configure_new_session(&mut command, &action, false)?;
    let printed = (env.exec)(command)?;
    // The windows go to the session's id, which the create printed first. Its
    // name is no target: tmux reads `-t 0` — or the name of the command its
    // first window runs — as that window, not the session.
    let session_id = printed.split_whitespace().next().unwrap_or_default();
    crate::service::terminal::validate_tmux_id(session_id, '$')?;
    for window in session.windows.iter().skip(1) {
        let mut command = (env.tmux)()?;
        command.args(["-N", "new-window", "-d", "-t", session_id]);
        let directory = usable_directory(Some(window));
        if !directory.is_empty() {
            command.args(["-c", &escaped(&directory)]);
        }
        command.args(crate::service::tmux_actions::APP_SHELL);
        // A window tmux refused leaves the rest of the session to come back.
        let _ = (env.exec)(command);
    }
    Ok(())
}

/// The remembered directory if the host's own judge would accept it, empty
/// (tmux's own choice) otherwise. The same `resolved_start_directory` a
/// desktop's create passes through, run now so one gone directory cannot
/// make tmux refuse the whole `new-session`.
fn usable_directory(window: Option<&RememberedWindow>) -> String {
    let Some(window) = window else {
        return String::new();
    };
    crate::service::tmux_actions::resolved_start_directory(&window.directory).unwrap_or_default()
}

fn escaped(value: &str) -> String {
    crate::service::tmux_actions::escaped_format_literal(value)
}

/// Runs `body` against the tmux server `tmux` reaches: the daemon's own, or
/// a test's private socket.
fn with_env<R>(tmux: &dyn Fn() -> anyhow::Result<Command>, body: impl FnOnce(&Env) -> R) -> R {
    body(&Env {
        server_identity: &|| {
            let socket = tmux()
                .map(crate::service::snapshot::server_identity_from_command)
                .unwrap_or_else(|_| NO_SERVER.into());
            let pid = tmux().and_then(|mut command| {
                command.args(["display-message", "-p", "#{pid}"]);
                output_of(command)
            });
            match pid {
                Ok(pid) if socket != NO_SERVER => format!("{socket}:{}", pid.trim()),
                _ => NO_SERVER.into(),
            }
        },
        panes: &|| live_panes(tmux),
        tmux,
        exec: &output_of,
    })
}

/// Runs a tmux command and answers what it printed, or tmux's refusal.
fn output_of(mut command: Command) -> anyhow::Result<String> {
    let output = command.output().context("run tmux")?;
    if !output.status.success() {
        bail!(
            "tmux refused: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Every pane on every session, one `list-panes` away. The record groups
/// this into sessions and windows; a pane whose line tmux explained
/// differently than the format promises is skipped rather than guessed at.
fn live_panes(tmux: &dyn Fn() -> anyhow::Result<Command>) -> anyhow::Result<Vec<Pane>> {
    let mut command = tmux()?;
    // Tabs between the columns, as the automations plugin lists panes: tmux
    // 3.4 prints other control characters escaped (`\037`), and tmux keeps
    // tabs out of session names. A path can hold one, so it goes last.
    command.args([
        "list-panes",
        "-a",
        "-F",
        &format!(
            "#{{session_name}}\t#{{window_index}}\t#{{pane_index}}\t#{{{}}}\t#{{pane_current_path}}",
            super::automations::WORKSPACE_TAG
        ),
    ]);
    let output = command.output()?;
    if !output.status.success() {
        anyhow::bail!(
            "tmux rejected list-panes: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let mut panes = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        // The path is last and taken whole, separators included.
        let mut fields = line.splitn(5, '\t');
        let (Some(session), Some(window), Some(pane), Some(tag), Some(path)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            continue;
        };
        let (Ok(window), Ok(pane)) = (window.parse::<u32>(), pane.parse::<u32>()) else {
            continue;
        };
        panes.push(Pane {
            session: session.to_owned(),
            window,
            pane,
            path: path.to_owned(),
            automation: !tag.is_empty(),
        });
    }
    Ok(panes)
}
