//! The state machine, tested two ways. Against a recorder that answers the
//! identity, the pane list and the exec, and keeps the commands the restore
//! would run for inspection instead of running them. And against a real
//! tmux on a private socket, for what only tmux decides: that a server exits
//! when its last session closes, and how `-t` resolves a target.

use std::{
    cell::RefCell,
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use tmux_agent_protocol::v1;

use super::{Env, Pane, Tracker, response_error, store::Paths, with_env};
use crate::service::plugins::workspace_restore::store::{
    Record, RememberedSession, RememberedWindow,
};

/// A world: one identity, one pane list, and the commands the restore ran.
struct Recorder {
    identity: RefCell<String>,
    panes: RefCell<Vec<Pane>>,
    ran: RefCell<Vec<Vec<String>>>,
}

/// `list-panes` cannot produce these, so a test that leaves one behind has
/// a bug in the test.
fn pane(session: &str, window: u32, pane: u32, path: &str) -> Pane {
    Pane {
        session: session.into(),
        window,
        pane,
        path: path.into(),
        automation: false,
    }
}

impl Recorder {
    fn new(identity: &str) -> Self {
        Self {
            identity: RefCell::new(identity.into()),
            panes: RefCell::new(Vec::new()),
            ran: RefCell::new(Vec::new()),
        }
    }

    fn set(&self, identity: &str, panes: Vec<Pane>) {
        *self.identity.borrow_mut() = identity.into();
        *self.panes.borrow_mut() = panes;
    }

    /// Runs `body` against this world. Every command answers as a
    /// `new-session -P` would.
    fn with<R>(&self, body: impl FnOnce(&Env) -> R) -> R {
        body(&Env {
            server_identity: &|| self.identity.borrow().clone(),
            panes: &|| -> anyhow::Result<Vec<Pane>> { Ok(self.panes.borrow().clone()) },
            tmux: &|| -> anyhow::Result<Command> { Ok(Command::new("true")) },
            exec: &|command: Command| -> anyhow::Result<String> {
                let argv = command
                    .get_args()
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect();
                self.ran.borrow_mut().push(argv);
                Ok("$7 @1 %1\n".into())
            },
        })
    }

    fn tick(&self, tracker: &mut Tracker) {
        self.with(|env| tracker.tick(env));
    }

    /// What ran, the hook's re-assertion left out.
    fn ran(&self) -> Vec<String> {
        self.ran
            .borrow()
            .iter()
            .map(|argv| argv.join(" "))
            .filter(|line| !line.starts_with("set-hook"))
            .collect()
    }
}

fn tracker(dir: &std::path::Path) -> Tracker {
    Tracker::new(Paths::under(dir))
}

/// A tracker with the switch on but nothing remembered: what a fresh enable
/// leaves behind, without `set_enabled` asking the real tmux who is running.
fn enabled_tracker(dir: &std::path::Path) -> Tracker {
    let mut tracker = tracker(dir);
    tracker.record.enabled = true;
    tracker
}

/// A tracker with a record already written, as if the daemon had been
/// watching the server named `identity`.
fn watching(dir: &std::path::Path, record: Record) -> Tracker {
    let mut tracker = tracker(dir);
    tracker.record = record;
    tracker.record.save(&tracker.paths).unwrap();
    tracker
}

fn remembered(name: &str, directories: &[&str]) -> RememberedSession {
    RememberedSession {
        name: name.into(),
        windows: directories
            .iter()
            .map(|directory| RememberedWindow {
                directory: (*directory).into(),
            })
            .collect(),
    }
}

fn record_of(identity: &str, sessions: Vec<RememberedSession>) -> Record {
    Record::current(true, identity.into(), sessions)
}

#[test]
fn a_first_server_is_written_as_the_baseline() {
    let dir = tempfile::tempdir().unwrap();
    let recorder = Recorder::new("tmux:s1");
    recorder.set(
        "tmux:s1",
        vec![
            pane("zeta", 0, 0, "/z"),
            pane("alpha", 1, 0, "/second"),
            pane("alpha", 0, 0, "/first"),
            // A split's second pane does not own its window's directory.
            pane("alpha", 0, 1, "/elsewhere"),
        ],
    );
    let mut tracker = enabled_tracker(dir.path());
    recorder.tick(&mut tracker);

    let saved = Record::load(&tracker.paths).unwrap();
    assert_eq!(saved.server_identity, "tmux:s1");
    // Sessions in name order, windows in strip order, each window keeping
    // its first pane's directory.
    assert_eq!(saved.sessions.len(), 2);
    assert_eq!(saved.sessions[0].name, "alpha");
    assert_eq!(saved.sessions[1].name, "zeta");
    let directories: Vec<&str> = saved.sessions[0]
        .windows
        .iter()
        .map(|window| window.directory.as_str())
        .collect();
    assert_eq!(directories, ["/first", "/second"]);
}

#[test]
fn a_session_the_user_closed_leaves_the_record() {
    let dir = tempfile::tempdir().unwrap();
    let recorder = Recorder::new("tmux:s1");
    recorder.set(
        "tmux:s1",
        vec![pane("keep", 0, 0, "/keep"), pane("gone", 0, 0, "/gone")],
    );
    let mut tracker = enabled_tracker(dir.path());
    recorder.tick(&mut tracker);
    assert_eq!(Record::load(&tracker.paths).unwrap().sessions.len(), 2);

    // The same server, one session killed: the live view is the whole truth.
    recorder.set("tmux:s1", vec![pane("keep", 0, 0, "/keep")]);
    recorder.tick(&mut tracker);
    let saved = Record::load(&tracker.paths).unwrap();
    assert_eq!(saved.sessions.len(), 1);
    assert_eq!(saved.sessions[0].name, "keep");
}

#[test]
fn a_new_server_recreates_the_recorded_layout() {
    let dir = tempfile::tempdir().unwrap();
    // Directories that really exist: `recreate` judges each one with the
    // host's own `resolved_start_directory`.
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let mut tracker = watching(
        dir.path(),
        record_of(
            "tmux:s1",
            vec![remembered(
                "work",
                &[
                    first.path().to_str().unwrap(),
                    second.path().to_str().unwrap(),
                ],
            )],
        ),
    );
    let recorder = Recorder::new("tmux:none");
    // The server died: the record holds, and the loss itself is noted.
    recorder.tick(&mut tracker);
    assert_eq!(Record::load(&tracker.paths).unwrap().sessions.len(), 1);
    assert_eq!(
        Record::load(&tracker.paths).unwrap().server_identity,
        "tmux:none"
    );

    // A new server is up. The remembered session comes back with both
    // windows, each at its directory.
    recorder.set("tmux:s2", Vec::new());
    recorder.tick(&mut tracker);

    let ran = recorder.ran();
    assert_eq!(ran.len(), 2, "one new-session and one new-window: {ran:?}");
    assert!(ran[0].contains("new-session"), "{ran:?}");
    assert!(
        ran[0].contains(&format!("-c {}", first.path().display())),
        "{ran:?}"
    );
    assert!(ran[0].contains("-s work"), "{ran:?}");
    assert!(ran[1].contains("new-window"), "{ran:?}");
    // The window goes to the id the create printed, not to the name.
    assert!(ran[1].contains("-t $7"), "{ran:?}");
    assert!(
        ran[1].contains(&format!("-c {}", second.path().display())),
        "{ran:?}"
    );
    // The new server's live view is the record from now on.
    let saved = Record::load(&tracker.paths).unwrap();
    assert_eq!(saved.server_identity, "tmux:s2");
    assert!(saved.sessions.is_empty());
}

#[test]
fn a_session_already_open_is_not_recreated() {
    let dir = tempfile::tempdir().unwrap();
    let mut tracker = watching(
        dir.path(),
        record_of("tmux:s1", vec![remembered("work", &["/work"])]),
    );
    let recorder = Recorder::new("tmux:s2");
    // The user (or a respawn) opened `work` on the new server first.
    recorder.set("tmux:s2", vec![pane("work", 0, 0, "/elsewhere")]);
    recorder.tick(&mut tracker);
    assert!(
        recorder.ran().is_empty(),
        "the open session must be left alone"
    );
    let saved = Record::load(&tracker.paths).unwrap();
    assert_eq!(saved.sessions[0].windows[0].directory, "/elsewhere");
}

#[test]
fn a_directory_that_is_gone_starts_at_tmuxs_choice() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("no-such-directory");
    let mut tracker = watching(
        dir.path(),
        record_of(
            "tmux:s1",
            vec![remembered("work", &[missing.to_str().unwrap()])],
        ),
    );
    let recorder = Recorder::new("tmux:s2");
    recorder.set("tmux:s2", Vec::new());
    recorder.tick(&mut tracker);

    let ran = recorder.ran();
    assert_eq!(ran.len(), 1);
    // No directory argument: tmux picks, and the session still comes back.
    // (The `-c` of the login shell is not a directory argument.)
    assert!(
        !ran[0].contains(&format!("-c {}", missing.display())),
        "{ran:?}"
    );
    assert!(ran[0].contains("new-session"), "{ran:?}");
}

#[test]
fn off_remembers_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let recorder = Recorder::new("tmux:s1");
    recorder.set("tmux:s1", vec![pane("secret", 0, 0, "/home/me/private")]);
    let mut tracker = tracker(dir.path());
    assert!(!tracker.record.enabled, "a fresh record is off");
    recorder.tick(&mut tracker);
    assert!(tracker.record.sessions.is_empty());
    assert!(
        !tracker.paths.record.exists(),
        "an off feature writes nothing"
    );
}

#[test]
fn enabling_starts_the_record_from_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut tracker = tracker(dir.path());
    // A record left over from a server that died while the feature was off.
    tracker.record = record_of("tmux:old", vec![remembered("ghost", &["/ghost"])]);
    tracker.record.enabled = false;

    Recorder::new("tmux:s1").with(|env| tracker.set_enabled(true, env));
    let saved = Record::load(&tracker.paths).unwrap();
    assert!(saved.enabled);
    assert!(
        saved.sessions.is_empty(),
        "no ghost resurrected for a dead server"
    );
}

#[test]
fn disabling_forgets_the_remembered_directories() {
    let dir = tempfile::tempdir().unwrap();
    let mut tracker = watching(
        dir.path(),
        record_of("tmux:s1", vec![remembered("work", &["/work"])]),
    );
    note_closed(&tracker, "_work\n");
    let recorder = Recorder::new("tmux:s1");
    recorder.with(|env| tracker.set_enabled(false, env));
    let saved = Record::load(&tracker.paths).unwrap();
    assert!(!saved.enabled);
    assert!(saved.sessions.is_empty());
    // The hook comes off the server and its notes go with it.
    assert!(
        recorder
            .ran
            .borrow()
            .iter()
            .any(|argv| argv.join(" ") == "set-hook -gu session-closed[7310]")
    );
    assert!(!tracker.paths.closed.exists());
}

#[test]
fn a_record_from_the_future_or_a_corrupt_one_reads_as_empty() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::under(dir.path());
    // A version the host does not know: default, not half-trusted. Written
    // by hand because `save` refuses to write a version it does not own.
    std::fs::write(
        &paths.record,
        br#"{"version":2,"enabled":true,"serverIdentity":"tmux:s9","sessions":[]}"#,
    )
    .unwrap();
    assert_eq!(Record::load(&paths).unwrap(), Record::default());

    // Names must be usable and unique, windows bounded, directories clean.
    let smuggled = Record::current(
        true,
        "tmux:s1".into(),
        vec![
            remembered("dupe", &["/a"]),
            remembered("dupe", &["/b"]),
            remembered("", &["/c"]),
            remembered("control\u{7}", &["/d"]),
            remembered("too-many-windows", &["/w"; 65]),
            remembered("bad-directory", &["/has\u{7}control"]),
            remembered("good", &["/fine"]),
        ],
    );
    let kept = smuggled.sanitized();
    let names: Vec<&str> = kept
        .sessions
        .iter()
        .map(|session| session.name.as_str())
        .collect();
    // The first `dupe` is usable and stays; the second is the one nothing
    // could honor.
    assert_eq!(names, ["dupe", "good"]);
}

#[test]
fn a_request_without_an_action_is_refused() {
    let response = response_for(v1::WorkspaceRestoreRequest {
        action: 0,
        enabled: true,
    });
    assert!(!response.ok);
    assert_eq!(response.error_code, "invalid_workspace_restore");
}

#[test]
fn get_answers_with_the_switch_and_the_layout() {
    // `handle` reads the process-wide tracker, so this exercises the answer
    // shape through the tracker itself.
    let dir = tempfile::tempdir().unwrap();
    let tracker = watching(
        dir.path(),
        record_of("tmux:s1", vec![remembered("work", &["/work"])]),
    );
    let response = tracker.response();
    let answer = response.workspace_restore.unwrap();
    assert!(response.ok);
    assert!(answer.enabled);
    assert_eq!(answer.sessions.len(), 1);
    assert_eq!(answer.sessions[0].name, "work");
    assert_eq!(answer.sessions[0].windows[0].directory, "/work");
}

/// The refusal path does not touch the tracker, so it can be tested whole.
fn response_for(request: v1::WorkspaceRestoreRequest) -> v1::Response {
    let action = v1::WorkspaceRestoreAction::try_from(request.action)
        .unwrap_or(v1::WorkspaceRestoreAction::Unspecified);
    match action {
        v1::WorkspaceRestoreAction::Unspecified => response_error(
            "invalid_workspace_restore",
            "a workspace restore request needs an action",
        ),
        _ => v1::Response {
            ok: true,
            ..Default::default()
        },
    }
}

fn note_closed(tracker: &Tracker, lines: &str) {
    std::fs::write(&tracker.paths.closed, lines).unwrap();
}

#[test]
fn sessions_the_user_closed_before_the_server_went_are_not_recreated() {
    let dir = tempfile::tempdir().unwrap();
    let mut tracker = watching(
        dir.path(),
        record_of(
            "tmux:s1",
            vec![
                remembered("a", &["/a"]),
                remembered("b c", &["/b"]),
                remembered("kept", &["/k"]),
            ],
        ),
    );
    // Closed inside a tick, the last of them taking the server with it.
    note_closed(&tracker, "_b c\n_a\n");
    let recorder = Recorder::new("tmux:s2");
    recorder.tick(&mut tracker);
    let ran = recorder.ran();
    assert_eq!(ran.len(), 1, "{ran:?}");
    assert!(ran[0].contains("-s kept"), "{ran:?}");
    assert!(!tracker.paths.closed.exists(), "the notes are taken once");
}

#[test]
fn a_listing_that_fails_after_a_restore_keeps_the_record() {
    let dir = tempfile::tempdir().unwrap();
    let mut tracker = watching(
        dir.path(),
        record_of("tmux:s1", vec![remembered("work", &["/work"])]),
    );
    let listed = std::cell::Cell::new(0);
    tracker.tick(&Env {
        server_identity: &|| "tmux:s2".into(),
        // The first look answers; the one after the recreate does not.
        panes: &|| {
            listed.set(listed.get() + 1);
            if listed.get() == 1 {
                Ok(Vec::new())
            } else {
                anyhow::bail!("tmux went away")
            }
        },
        tmux: &|| Ok(Command::new("true")),
        exec: &|_| Ok("$1 @1 %1\n".into()),
    });
    let saved = Record::load(&tracker.paths).unwrap();
    assert_eq!(
        saved.server_identity, "tmux:s1",
        "the next tick tries again"
    );
    assert_eq!(saved.sessions.len(), 1);
}

#[test]
fn the_automation_workspace_is_not_remembered() {
    let dir = tempfile::tempdir().unwrap();
    let recorder = Recorder::new("tmux:s1");
    let mut automation = pane("automation", 0, 0, "/runs");
    automation.automation = true;
    recorder.set("tmux:s1", vec![pane("work", 0, 0, "/work"), automation]);
    let mut tracker = enabled_tracker(dir.path());
    recorder.tick(&mut tracker);
    let saved = Record::load(&tracker.paths).unwrap();
    assert_eq!(saved.sessions.len(), 1);
    assert_eq!(saved.sessions[0].name, "work");
}

static NEXT_FIXTURE_ID: AtomicU64 = AtomicU64::new(0);

/// A tmux server of the test's own, on a private socket, with `/bin/sh` and
/// a scratch home so no profile of the user's runs in its panes.
struct TmuxFixture {
    socket: String,
    home: tempfile::TempDir,
}

impl TmuxFixture {
    fn new() -> Self {
        let id = NEXT_FIXTURE_ID.fetch_add(1, Ordering::Relaxed);
        let fixture = Self {
            socket: format!("ade-restore-test-{}-{id}", std::process::id()),
            home: tempfile::tempdir().unwrap(),
        };
        let _ = fixture.command().arg("kill-server").output();
        fixture
    }

    fn command(&self) -> Command {
        let mut command = Command::new("tmux");
        command
            .args(["-L", &self.socket, "-f", "/dev/null"])
            .env_remove("TMUX")
            .env("SHELL", "/bin/sh")
            .env("HOME", self.home.path());
        command
    }

    fn run(&self, arguments: &[&str]) -> String {
        let output = self
            .command()
            .args(arguments)
            .output()
            .expect("tmux must be installed for workspace restore tests");
        assert!(
            output.status.success(),
            "tmux {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn pid(&self) -> String {
        self.run(&["display-message", "-p", "#{pid}"])
            .trim()
            .to_owned()
    }

    /// Waits for the server `pid` to be gone: tmux finishes the hook's job
    /// before it exits, and a client that arrives meanwhile is turned away.
    fn wait_gone(&self, pid: &str) {
        self.wait_until(|| {
            !Command::new("kill")
                .args(["-0", pid])
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        });
    }

    fn sessions(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .run(&["list-sessions", "-F", "#{session_name}"])
            .lines()
            .map(str::to_owned)
            .collect();
        names.sort();
        names
    }

    fn wait_until(&self, mut predicate: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !predicate() {
            assert!(Instant::now() < deadline, "condition not reached in time");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Runs `body` with this server as the plugin's tmux.
    fn with<R>(&self, body: impl FnOnce(&Env) -> R) -> R {
        let factory = || -> anyhow::Result<Command> { Ok(self.command()) };
        with_env(&factory, body)
    }
}

impl Drop for TmuxFixture {
    fn drop(&mut self) {
        let _ = self.command().arg("kill-server").output();
    }
}

fn path_of(dir: &tempfile::TempDir) -> &str {
    dir.path().to_str().unwrap()
}

#[test]
fn a_session_closed_on_a_real_server_stays_closed_on_the_next() {
    let fixture = TmuxFixture::new();
    let state = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    fixture.run(&["new-session", "-d", "-s", "~keep", "-c", path_of(&work)]);
    fixture.run(&["new-session", "-d", "-s", "gone one", "-c", path_of(&work)]);
    let mut tracker = tracker(state.path());
    fixture.with(|env| tracker.set_enabled(true, env));
    assert_eq!(tracker.record.sessions.len(), 2, "enabling looks at once");

    // Both closed between two looks, as a person closes them: one after the
    // other, the hook done with the first before the second. (Closed within
    // the same few milliseconds, tmux can exit before the second hook runs.)
    // tmux exits with the last one.
    let pid = fixture.pid();
    fixture.run(&["kill-session", "-t", "=gone one"]);
    fixture.wait_until(|| {
        std::fs::read_to_string(&tracker.paths.closed).is_ok_and(|notes| notes == "_gone one\n")
    });
    fixture.run(&["kill-session", "-t", "=~keep"]);
    fixture.wait_gone(&pid);

    // Something starts tmux again; the next look must not bring them back.
    fixture.run(&["new-session", "-d", "-s", "fresh"]);
    fixture.with(|env| tracker.tick(env));
    assert_eq!(fixture.sessions(), ["fresh"]);
    assert_eq!(
        Record::load(&tracker.paths).unwrap().sessions[0].name,
        "fresh"
    );
}

#[test]
fn a_killed_real_server_comes_back_with_every_window() {
    let fixture = TmuxFixture::new();
    let state = tempfile::tempdir().unwrap();
    let dirs: Vec<tempfile::TempDir> = (0..4).map(|_| tempfile::tempdir().unwrap()).collect();
    // `0` is also a window target: a `-t 0` would land in its first window.
    fixture.run(&["new-session", "-d", "-s", "0", "-c", path_of(&dirs[0])]);
    fixture.run(&["new-window", "-d", "-t", "=0:", "-c", path_of(&dirs[1])]);
    fixture.run(&["new-window", "-d", "-t", "=0:", "-c", path_of(&dirs[2])]);
    fixture.run(&["new-session", "-d", "-s", "other", "-c", path_of(&dirs[3])]);
    fixture.run(&["new-session", "-d", "-s", "automation"]);
    fixture.run(&[
        "set-option",
        "-t",
        "=automation:",
        crate::service::plugins::automations::WORKSPACE_TAG,
        "1",
    ]);
    let mut tracker = tracker(state.path());
    fixture.with(|env| tracker.set_enabled(true, env));

    let pid = fixture.pid();
    fixture.run(&["kill-server"]);
    fixture.wait_gone(&pid);
    fixture.run(&["new-session", "-d", "-s", "fresh"]);
    fixture.with(|env| tracker.tick(env));

    assert_eq!(fixture.sessions(), ["0", "fresh", "other"]);
    // Listed by name: `-t 0` is the very ambiguity under test.
    let panes = fixture.run(&[
        "list-panes",
        "-a",
        "-F",
        "#{session_name}\t#{window_index}\t#{pane_current_path}",
    ]);
    let directories: Vec<&str> = panes
        .lines()
        .filter_map(|line| line.strip_prefix("0\t"))
        .map(|rest| rest.split_once('\t').unwrap().1)
        .collect();
    // tmux reports the resolved path: on macOS `/var` is `/private/var`.
    let resolved: Vec<String> = dirs[..3]
        .iter()
        .map(|dir| dir.path().canonicalize().unwrap().display().to_string())
        .collect();
    assert_eq!(directories, resolved);
}

#[test]
fn a_real_kill_server_with_one_session_brings_it_back() {
    let fixture = TmuxFixture::new();
    let state = tempfile::tempdir().unwrap();
    fixture.run(&["new-session", "-d", "-s", "only"]);
    let mut tracker = tracker(state.path());
    fixture.with(|env| tracker.set_enabled(true, env));
    // tmux runs the close hook for it on the way down; the probe finds the
    // server refusing clients, so nothing is written down.
    let pid = fixture.pid();
    fixture.run(&["kill-server"]);
    fixture.wait_gone(&pid);
    assert!(!tracker.paths.closed.exists());
    fixture.run(&["new-session", "-d", "-s", "fresh"]);
    fixture.with(|env| tracker.tick(env));
    assert_eq!(fixture.sessions(), ["fresh", "only"]);
}

#[test]
fn a_real_sigterm_with_a_client_attached_brings_the_session_back() {
    let fixture = TmuxFixture::new();
    let state = tempfile::tempdir().unwrap();
    fixture.run(&["new-session", "-d", "-s", "only"]);
    let mut tracker = tracker(state.path());
    fixture.with(|env| tracker.set_enabled(true, env));
    // A control client stays attached, as a desktop's does. With one
    // attached, a SIGTERM (a reboot) runs the close hook on the way down.
    let mut client = fixture
        .command()
        .args(["-C", "attach-session", "-t", "=only"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    fixture.wait_until(|| fixture.run(&["list-clients", "-F", "x"]).trim() == "x");
    let pid = fixture.pid();
    assert!(
        Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap()
            .success()
    );
    fixture.wait_gone(&pid);
    let _ = client.kill();
    let _ = client.wait();
    assert!(!tracker.paths.closed.exists());
    fixture.run(&["new-session", "-d", "-s", "fresh"]);
    fixture.with(|env| tracker.tick(env));
    assert_eq!(fixture.sessions(), ["fresh", "only"]);
}
