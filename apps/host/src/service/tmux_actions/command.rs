use anyhow::{Context, bail};
use tmux_agent_protocol::v1;

use super::super::terminal::validate_tmux_id;

const MAX_NAME_BYTES: usize = 200;
// Pass a real argv to tmux: the user's default shell may be Fish, which cannot
// parse the Bourne-shell expansion. Login initialization matches ordinary SSH
// and loads profile-managed CLI paths before the interactive pane is ready.
pub(in crate::service) const APP_SHELL: [&str; 3] =
    ["/bin/sh", "-c", "exec \"${SHELL:-/bin/sh}\" -l"];

/// The whole `new-session` argv, built and judged before a session exists.
///
/// One thing rides here that the desktop cannot do for itself: the start
/// directory is resolved and checked *on the host that owns the filesystem*,
/// before `new-session` is spawned, so a path that is missing, relative, or not
/// a directory refuses the create outright instead of leaving a workspace
/// sitting in the wrong place.
///
/// The name is the session's and only the session's. The first window is left
/// to tmux, which names it after the command running in it and keeps renaming
/// it as that changes — an explicit `-n` would have turned that off, and the
/// name it froze would not have survived anyway: Claude Code and Codex rename
/// the window through the `pane-title-changed` hook the moment they start.
///
/// `embedded_codex` gives the session `CODEX_EXEC_SERVER_URL=` from its first
/// pane on. The first session is what starts a tmux server, so its first pane
/// is spawned before the desktop can put that variable on the new server.
/// tmux keeps it as the session's own value, so it outlives an uninstall and
/// wins over a global one for that session until the server restarts.
pub(in crate::service) fn configure_new_session(
    command: &mut std::process::Command,
    action: &v1::TmuxAction,
    embedded_codex: bool,
) -> anyhow::Result<()> {
    // The window id rides along so the desktop can retire the pending
    // placeholder the moment the snapshot names this window — without it, a
    // session-create placeholder had no window to wait for and sat in the strip
    // forever.
    command.args([
        "new-session",
        "-d",
        "-P",
        "-F",
        "#{session_id} #{window_id} #{pane_id}",
    ]);
    if !action.directory.is_empty() {
        command.arg("-c");
        command.arg(escaped_format_literal(&resolved_start_directory(
            &action.directory,
        )?));
    }
    if !action.name.is_empty() {
        validate_name(&action.name)?;
        command.args(["-s", &escaped_format_literal(&action.name)]);
    }
    if embedded_codex {
        command.args([
            "-e",
            &format!("{}=", crate::service::tmux_config::CODEX_EMBEDDED_ENV),
        ]);
    }
    command.args(APP_SHELL);
    Ok(())
}

/// Text tmux must take literally, in the one place tmux would not.
///
/// tmux runs the name and start-directory arguments of `new-session`,
/// `new-window`, `rename-session` and `rename-window` through its *format*
/// parser, so an argument is protected from the shell by being an argument and
/// protected from tmux by nothing. That is not academic in either direction: a
/// directory legitimately named `#Session-notes` would start the pane somewhere
/// else than the path this file just stood behind, and `#(…)` is tmux's
/// run-a-command substitution — on an SSH profile, a command that runs on the
/// remote machine. `##` is tmux's own escape for a literal `#`, so doubling
/// every one of them makes the value mean itself.
///
/// Applied at every one of those sites rather than only the new ones: a
/// workspace name that is safe to create and unsafe to rename to is the worst
/// of both, and the whole point is that a name means the characters in it.
pub(in crate::service) fn escaped_format_literal(value: &str) -> String {
    value.replace('#', "##")
}

/// The configured start directory, or the reason nothing is created there.
///
/// Judged here, on the machine that owns the path, and before anything is
/// spawned. `~` is expanded against this host process's environment because
/// that is the home directory the session would have started in anyway; a
/// relative path has no meaning at the point tmux runs, so it is refused rather
/// than resolved against whatever this process's cwd happens to be.
pub(in crate::service) fn resolved_start_directory(directory: &str) -> anyhow::Result<String> {
    if directory.contains('\0') || directory.chars().any(char::is_control) {
        bail!("start directory must not contain control characters");
    }
    let expanded = if directory == "~" || directory.starts_with("~/") {
        let home = std::env::var("HOME").unwrap_or_default();
        if home.is_empty() {
            bail!("start directory uses ~ but the home directory is unknown");
        }
        format!("{home}{}", &directory[1..])
    } else {
        directory.to_owned()
    };
    let path = std::path::Path::new(&expanded);
    if !path.is_absolute() {
        bail!("start directory {expanded} must be an absolute path");
    }
    if !std::fs::metadata(path).is_ok_and(|metadata| metadata.is_dir()) {
        bail!("start directory {expanded} does not exist or is not a directory");
    }
    // Existing is not the same as enterable, and the difference is the failure
    // this check exists to prevent: `metadata` needs only search permission on
    // the *parent*, so a directory this process cannot enter reports itself as
    // a directory, `new-session` succeeds anyway, and tmux quietly starts the
    // pane in $HOME instead — a workspace created somewhere the user did not
    // ask for, with nothing said about it.
    if !searchable(path) {
        bail!("start directory {expanded} cannot be entered");
    }
    Ok(expanded)
}

/// Whether this process could `chdir` into the path — the exact thing tmux is
/// about to try. `access(2)` asks the kernel the question directly; reading the
/// directory would answer a stricter one and refuse a legitimate `--x` path.
fn searchable(path: &std::path::Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c_path` is a valid NUL-terminated string for the call's duration.
    unsafe { libc::access(c_path.as_ptr(), libc::X_OK) == 0 }
}

pub(super) fn configure_new_window(
    command: &mut std::process::Command,
    action: &v1::TmuxAction,
) -> anyhow::Result<()> {
    // A requested directory is judged as `new-session` judges one. Without one,
    // tmux resolves the target session's active pane path at execution time.
    let directory = if action.directory.is_empty() {
        "#{pane_current_path}".to_owned()
    } else {
        escaped_format_literal(&resolved_start_directory(&action.directory)?)
    };
    command.args([
        "new-window",
        "-P",
        "-F",
        "#{window_id}",
        "-c",
        &directory,
        "-t",
        &action.session_id,
    ]);
    if !action.name.is_empty() {
        validate_name(&action.name)?;
        command.args(["-n", &escaped_format_literal(&action.name)]);
    }
    command.args(APP_SHELL);
    Ok(())
}

pub(super) fn configure_split(
    command: &mut std::process::Command,
    kind: v1::TmuxActionKind,
    action: &v1::TmuxAction,
) -> anyhow::Result<()> {
    // Deliberately omit tmux's `-d`: a user-created split becomes the active
    // pane, matching create-window and making the keyboard shortcut land where
    // it just created work.
    command.args(["split-window", "-P", "-F", "#{pane_id}"]);
    if kind == v1::TmuxActionKind::SplitPaneRight {
        command.arg("-h");
    }
    if action.split_size != 0 {
        if !(1..=99).contains(&action.split_size) {
            bail!("split size must be between 1 and 99 percent");
        }
        command.args(["-p", &action.split_size.to_string()]);
    }
    // Let tmux resolve the target pane's live path. Passing a discovered path
    // back through `-c` would allow tmux format syntax in a directory name to
    // be reinterpreted and would race a cwd change between discovery/action.
    command.args(["-c", "#{pane_current_path}", "-t", &action.pane_id]);
    command.args(APP_SHELL);
    Ok(())
}

/// `select-pane` alone leaves the pane's workspace on whatever window it was
/// showing. Selecting the current window redraws attached clients' status
/// lines, so include that command only when switching tabs.
pub(super) fn configure_focus_pane(
    command: &mut std::process::Command,
    snapshot: &tmux_control::TmuxSnapshot,
    pane: &tmux_control::Pane,
) {
    if !snapshot.windows.iter().any(|window| {
        window.id == pane.window_id && window.session_id == pane.session_id && window.active
    }) {
        command.args([
            "select-window",
            "-t",
            &format!("{}:{}", pane.session_id, pane.window_id),
            ";",
        ]);
    }
    command.args(["select-pane", "-t", &pane.id]);
}

/// `-d` keeps the destination workspace on whatever tab it was showing: the
/// tab arrives there, it does not drag the other workspace's view along.
/// The empty index after `:` lets tmux append at the next free index.
pub(super) fn configure_move_window(command: &mut std::process::Command, action: &v1::TmuxAction) {
    command.args([
        "move-window",
        "-d",
        "-s",
        &action.window_id,
        "-t",
        &format!("{}:", action.target_session_id),
    ]);
}

/// A join never moves focus. `-d` leaves the destination's active pane, and
/// its session's current window, where they were; without it tmux would also
/// select the window. When the pane being moved *is* that active pane,
/// rearranged inside its own window, it is selected again where it lands.
///
/// Within one window `-l 50%` is measured before the pane leaves, so the
/// split comes out lopsided; `select-layout -E` evens the moved pane with the
/// panes in its own row or column.
pub(super) fn configure_join_pane(
    command: &mut std::process::Command,
    edge: v1::PaneEdge,
    action: &v1::TmuxAction,
    placement: JoinPlacement,
) -> anyhow::Result<()> {
    let (orientation, before) = match edge {
        v1::PaneEdge::Left => ("-h", true),
        v1::PaneEdge::Right => ("-h", false),
        v1::PaneEdge::Top => ("-v", true),
        v1::PaneEdge::Bottom => ("-v", false),
        v1::PaneEdge::Unspecified => bail!("pane join requires an explicit edge"),
    };
    command.args(["join-pane", orientation]);
    if before {
        command.arg("-b");
    }
    command.args([
        "-d",
        "-l",
        "50%",
        "-s",
        &action.pane_id,
        "-t",
        &action.target_pane_id,
    ]);
    if placement.same_window {
        command.args([";", "select-layout", "-E", "-t", &action.pane_id]);
    }
    if placement.keeps_focus {
        command.args([";", "select-pane", "-t", &action.pane_id]);
    }
    Ok(())
}

/// Where a join's pane comes from, relative to where it lands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct JoinPlacement {
    /// Rearranged inside the window it already sits in.
    pub same_window: bool,
    /// It is that window's active pane, so focus goes with it.
    pub keeps_focus: bool,
}

/// Never run for a window's only pane: tmux moves such a window rather than
/// breaking it, which is MOVE_WINDOW's job. `validate_targets` refuses that
/// case, and the desktop sends MOVE_WINDOW for it instead.
pub(super) fn configure_break_pane(command: &mut std::process::Command, action: &v1::TmuxAction) {
    command.args([
        "break-pane",
        "-d",
        "-P",
        "-F",
        "#{window_id}",
        "-s",
        &action.pane_id,
        "-t",
        &format!("{}:", action.target_session_id),
    ]);
}

pub(in crate::service) fn validate_name(name: &str) -> anyhow::Result<()> {
    if name.is_empty() || name.len() > MAX_NAME_BYTES || name.chars().any(char::is_control) {
        bail!("tmux name must be 1 to {MAX_NAME_BYTES} bytes without control characters");
    }
    Ok(())
}

pub(in crate::service) fn run(mut command: std::process::Command) -> anyhow::Result<()> {
    let output = command.output().context("run tmux action")?;
    if !output.status.success() {
        bail!(
            "tmux rejected action: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

pub(super) fn run_for_id(
    mut command: std::process::Command,
    prefix: char,
) -> anyhow::Result<String> {
    let output = command.output().context("run tmux action")?;
    if !output.status.success() {
        bail!(
            "tmux rejected action: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let id = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    validate_tmux_id(&id, prefix)?;
    Ok(id)
}

pub(in crate::service) fn run_for_ids(
    mut command: std::process::Command,
    prefixes: &[char],
) -> anyhow::Result<Vec<String>> {
    let output = command.output().context("run tmux action")?;
    if !output.status.success() {
        bail!(
            "tmux rejected action: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let ids = String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if ids.len() != prefixes.len() {
        bail!("tmux action returned an incomplete identity tuple");
    }
    for (id, prefix) in ids.iter().zip(prefixes) {
        validate_tmux_id(id, *prefix)?;
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_reject_command_record_boundaries() {
        assert!(validate_name("normal name").is_ok());
        assert!(validate_name("bad\nkill-server").is_err());
    }

    /// Use the same minimal environment as an SSH-started helper. Every pane
    /// creation path must load login-only CLI paths, preserve cwd and ignore a
    /// user's tmux default-command. The argv envelope also works with Fish.
    #[test]
    fn created_panes_load_the_users_login_environment() {
        use std::{
            os::unix::fs::PermissionsExt,
            process::Command,
            time::{Duration, Instant},
        };

        struct Server(std::path::PathBuf);
        impl Drop for Server {
            fn drop(&mut self) {
                let _ = Command::new("tmux")
                    .args(["-S"])
                    .arg(&self.0)
                    .arg("kill-server")
                    .output();
            }
        }
        let tmux_path = Command::new("which").arg("tmux").output().unwrap();
        assert!(tmux_path.status.success(), "tmux must be installed");
        let tmux_path = String::from_utf8(tmux_path.stdout)
            .unwrap()
            .trim()
            .to_owned();
        let mut tested = 0;
        for shell in [
            "/bin/bash",
            "/bin/zsh",
            "/usr/bin/zsh",
            "/usr/bin/fish",
            "/opt/homebrew/bin/fish",
            "/usr/local/bin/fish",
            "/bin/sh",
        ] {
            if !std::path::Path::new(shell).is_file() {
                continue;
            }
            tested += 1;
            let home = tempfile::tempdir().unwrap();
            let cwd = home.path().join("folder with ' quotes");
            let bin = home.path().join("bin");
            std::fs::create_dir(&cwd).unwrap();
            std::fs::create_dir(&bin).unwrap();
            let agent = bin.join("muxflow-test-agent");
            std::fs::write(
                &agent,
                "#!/bin/sh\nprintf '%s\\n' \"$PWD\" \"$1\" > \"$HOME/$2\"\n",
            )
            .unwrap();
            std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
            for file in [".profile", ".bash_profile", ".zprofile"] {
                std::fs::write(home.path().join(file), "export PATH=\"$HOME/bin:$PATH\"\n")
                    .unwrap();
            }
            let fish_dir = home.path().join(".config/fish");
            std::fs::create_dir_all(&fish_dir).unwrap();
            std::fs::write(
                fish_dir.join("config.fish"),
                "if status is-login\n set -gx PATH $HOME/bin $PATH\nend\n",
            )
            .unwrap();
            let server = Server(home.path().join("tmux.sock"));
            let tmux = || {
                let mut command = Command::new(&tmux_path);
                command
                    .env_remove("TMUX")
                    .env_remove("ZDOTDIR")
                    .env("HOME", home.path())
                    .env("XDG_CONFIG_HOME", home.path().join(".config"))
                    .env("XDG_DATA_HOME", home.path().join(".local/share"))
                    .env("SHELL", shell)
                    .env("PATH", "/usr/bin:/bin")
                    .args(["-S"])
                    .arg(&server.0)
                    .args(["-f", "/dev/null"]);
                command
            };
            let mut create = tmux();
            configure_new_session(
                &mut create,
                &v1::TmuxAction {
                    directory: cwd.to_string_lossy().into_owned(),
                    ..Default::default()
                },
                false,
            )
            .unwrap();
            let ids = run_for_ids(create, &['$', '@', '%']).unwrap();
            let configured = tmux()
                .args(["set-option", "-g", "default-command", "exit 42"])
                .output()
                .unwrap();
            assert!(configured.status.success(), "{configured:?}");
            let mut window = tmux();
            configure_new_window(
                &mut window,
                &v1::TmuxAction {
                    session_id: ids[0].clone(),
                    ..Default::default()
                },
            )
            .unwrap();
            let window_id = run_for_id(window, '@').unwrap();
            let window_pane = tmux()
                .args(["display-message", "-p", "-t", &window_id, "#{pane_id}"])
                .output()
                .unwrap();
            assert!(window_pane.status.success(), "{window_pane:?}");
            let window_pane = String::from_utf8(window_pane.stdout)
                .unwrap()
                .trim()
                .to_owned();
            let mut split = tmux();
            configure_split(
                &mut split,
                v1::TmuxActionKind::SplitPaneRight,
                &v1::TmuxAction {
                    pane_id: window_pane.clone(),
                    ..Default::default()
                },
            )
            .unwrap();
            let split_id = run_for_id(split, '%').unwrap();
            for (index, pane) in [ids[2].as_str(), &window_pane, &split_id]
                .into_iter()
                .enumerate()
            {
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    let pane_text = tmux()
                        .args(["capture-pane", "-p", "-t", pane])
                        .output()
                        .unwrap();
                    if !String::from_utf8_lossy(&pane_text.stdout).trim().is_empty() {
                        break;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "{shell} pane {pane} never showed a prompt"
                    );
                    std::thread::sleep(Duration::from_millis(25));
                }
                let marker = format!("launched-{index}");
                let line = format!("muxflow-test-agent 'spaces $literal ; text' {marker}");
                let sent = tmux()
                    .args(["send-keys", "-t", pane, "-l", &line])
                    .output()
                    .unwrap();
                assert!(sent.status.success(), "{sent:?}");
                let sent = tmux()
                    .args(["send-keys", "-t", pane, "Enter"])
                    .output()
                    .unwrap();
                assert!(sent.status.success(), "{sent:?}");
                let result = home.path().join(marker);
                let deadline = Instant::now() + Duration::from_secs(10);
                while !result.exists() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(25));
                }
                let result = std::fs::read_to_string(&result)
                    .unwrap_or_else(|error| panic!("{shell} pane {pane}: {error}"));
                let (actual_cwd, argument) = result.split_once('\n').unwrap();
                assert_eq!(
                    std::fs::canonicalize(actual_cwd).unwrap(),
                    std::fs::canonicalize(&cwd).unwrap()
                );
                assert_eq!(argument, "spaces $literal ; text\n");
            }
        }
        assert!(tested >= 2, "expected at least Bash and /bin/sh");
    }

    #[test]
    fn split_inherits_the_live_target_pane_path_without_rediscovering_it() {
        let action = v1::TmuxAction {
            pane_id: "%1".into(),
            split_size: 50,
            ..Default::default()
        };
        let mut command = std::process::Command::new("tmux");
        configure_split(&mut command, v1::TmuxActionKind::SplitPaneRight, &action).unwrap();
        let args = command
            .get_args()
            .map(|value| value.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            args,
            [
                "split-window",
                "-P",
                "-F",
                "#{pane_id}",
                "-h",
                "-p",
                "50",
                "-c",
                "#{pane_current_path}",
                "-t",
                "%1",
                APP_SHELL[0],
                APP_SHELL[1],
                APP_SHELL[2],
            ]
        );
    }

    fn args_of(command: &std::process::Command) -> Vec<String> {
        command
            .get_args()
            .map(|value| value.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn move_window_appends_to_the_target_session_without_selecting_it() {
        let action = v1::TmuxAction {
            window_id: "@4".into(),
            target_session_id: "$2".into(),
            ..Default::default()
        };
        let mut command = std::process::Command::new("tmux");
        configure_move_window(&mut command, &action);
        assert_eq!(
            args_of(&command),
            ["move-window", "-d", "-s", "@4", "-t", "$2:"]
        );
    }

    #[test]
    fn join_pane_maps_each_edge_to_orientation_and_side() {
        let action = v1::TmuxAction {
            pane_id: "%7".into(),
            target_pane_id: "%1".into(),
            ..Default::default()
        };
        for (edge, expected) in [
            (v1::PaneEdge::Left, vec!["join-pane", "-h", "-b"]),
            (v1::PaneEdge::Right, vec!["join-pane", "-h"]),
            (v1::PaneEdge::Top, vec!["join-pane", "-v", "-b"]),
            (v1::PaneEdge::Bottom, vec!["join-pane", "-v"]),
        ] {
            let mut command = std::process::Command::new("tmux");
            configure_join_pane(&mut command, edge, &action, JoinPlacement::default()).unwrap();
            let mut expected = expected;
            expected.extend(["-d", "-l", "50%", "-s", "%7", "-t", "%1"]);
            assert_eq!(args_of(&command), expected, "{edge:?}");
        }
        let mut command = std::process::Command::new("tmux");
        assert!(
            configure_join_pane(
                &mut command,
                v1::PaneEdge::Unspecified,
                &action,
                JoinPlacement::default()
            )
            .is_err()
        );
    }

    #[test]
    fn join_pane_rearranging_its_own_window_evens_it_and_keeps_focus_only_if_it_had_it() {
        let action = v1::TmuxAction {
            pane_id: "%7".into(),
            target_pane_id: "%1".into(),
            ..Default::default()
        };
        let args = |placement| {
            let mut command = std::process::Command::new("tmux");
            configure_join_pane(&mut command, v1::PaneEdge::Bottom, &action, placement).unwrap();
            args_of(&command)
        };
        assert_eq!(
            args(JoinPlacement {
                same_window: true,
                keeps_focus: true
            }),
            [
                "join-pane",
                "-v",
                "-d",
                "-l",
                "50%",
                "-s",
                "%7",
                "-t",
                "%1",
                ";",
                "select-layout",
                "-E",
                "-t",
                "%7",
                ";",
                "select-pane",
                "-t",
                "%7"
            ]
        );
        let unfocused = args(JoinPlacement {
            same_window: true,
            keeps_focus: false,
        });
        assert_eq!(unfocused[..3], ["join-pane", "-v", "-d"]);
        assert!(!unfocused.iter().any(|arg| arg == "select-pane"));
    }

    #[test]
    fn break_pane_prints_the_new_window_in_the_target_session() {
        let action = v1::TmuxAction {
            pane_id: "%7".into(),
            target_session_id: "$2".into(),
            ..Default::default()
        };
        let mut command = std::process::Command::new("tmux");
        configure_break_pane(&mut command, &action);
        assert_eq!(
            args_of(&command),
            [
                "break-pane",
                "-d",
                "-P",
                "-F",
                "#{window_id}",
                "-s",
                "%7",
                "-t",
                "$2:"
            ]
        );
    }

    fn session_args(action: &v1::TmuxAction) -> anyhow::Result<Vec<String>> {
        let mut command = std::process::Command::new("tmux");
        configure_new_session(&mut command, action, false)?;
        Ok(command
            .get_args()
            .map(|value| value.to_string_lossy().into_owned())
            .collect())
    }

    /// The name names the session. The first window is tmux's to name: an
    /// explicit `-n` would turn its automatic renaming off, and the agents that
    /// rename the window a second later would take the name anyway.
    #[test]
    fn new_session_names_the_session_and_leaves_its_window_to_tmux() {
        let action = v1::TmuxAction {
            name: "checkout".into(),
            ..Default::default()
        };
        assert_eq!(
            session_args(&action).unwrap(),
            [
                "new-session",
                "-d",
                "-P",
                "-F",
                "#{session_id} #{window_id} #{pane_id}",
                "-s",
                "checkout",
                APP_SHELL[0],
                APP_SHELL[1],
                APP_SHELL[2],
            ]
        );
    }

    /// The server-starting create carries the Codex variable into its first
    /// pane, placed before the shell command it applies to.
    #[test]
    fn a_consented_bootstrap_session_starts_with_the_codex_variable() {
        let action = v1::TmuxAction::default();
        let mut command = std::process::Command::new("tmux");
        configure_new_session(&mut command, &action, true).unwrap();
        let args: Vec<String> = command
            .get_args()
            .map(|value| value.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args[args.len() - 5..],
            [
                "-e",
                "CODEX_EXEC_SERVER_URL=",
                APP_SHELL[0],
                APP_SHELL[1],
                APP_SHELL[2]
            ]
        );
    }

    /// tmux runs `-c` and `-s` through its format parser, so an argument is
    /// safe from the shell and not from tmux. `#Session-notes` is a legal
    /// directory name that would otherwise start the pane at `` — and `#(…)` is
    /// tmux's run-a-command substitution, which on an SSH profile runs there.
    #[test]
    fn new_session_hands_tmux_a_literal_directory_and_name() {
        let directory = std::env::temp_dir().join("muxflow-#test");
        std::fs::create_dir_all(&directory).unwrap();
        let action = v1::TmuxAction {
            directory: directory.to_string_lossy().into_owned(),
            name: "build #(id)".into(),
            ..Default::default()
        };
        let args = session_args(&action).unwrap();
        let after = |flag: &str| {
            args[args.iter().position(|argument| argument == flag).unwrap() + 1].clone()
        };
        assert_eq!(
            after("-c"),
            format!("{}", directory.to_string_lossy()).replace('#', "##")
        );
        assert_eq!(after("-s"), "build ##(id)");
        std::fs::remove_dir_all(&directory).unwrap();
    }

    /// Existing is not enterable. `metadata` needs only search permission on the
    /// parent, so without this the create succeeds and tmux silently starts the
    /// pane in $HOME — a workspace somewhere the user never asked for.
    #[test]
    fn new_session_refuses_a_directory_it_could_not_enter() {
        use std::os::unix::fs::PermissionsExt;
        let directory = std::env::temp_dir().join(format!("muxflow-sealed-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o000)).unwrap();
        let refusal = session_args(&v1::TmuxAction {
            directory: directory.to_string_lossy().into_owned(),
            ..Default::default()
        })
        .map(|_| String::new())
        .unwrap_or_else(|error| error.to_string());
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(&directory).unwrap();
        // Root ignores the permission bits, so there is nothing to assert there.
        if unsafe { libc::geteuid() } != 0 {
            assert!(refusal.contains("cannot be entered"), "{refusal}");
        }
    }

    /// A workspace name that is safe to create with and unsafe to rename to
    /// would be the worst of both. Every path that hands tmux a name escapes it.
    #[test]
    fn every_name_path_hands_tmux_a_literal() {
        assert_eq!(escaped_format_literal("build #(id)"), "build ##(id)");
        assert_eq!(escaped_format_literal("plain"), "plain");
        let action = v1::TmuxAction {
            session_id: "$1".into(),
            name: "tab #(id)".into(),
            ..Default::default()
        };
        let mut command = std::process::Command::new("tmux");
        configure_new_window(&mut command, &action).unwrap();
        let args = command
            .get_args()
            .map(|value| value.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(args.contains(&"tab ##(id)".to_owned()), "{args:?}");
    }

    #[test]
    fn new_session_without_a_configured_directory_leaves_tmuxs_own_choice_alone() {
        let args = session_args(&v1::TmuxAction::default()).unwrap();
        assert!(
            !args[..args.len() - APP_SHELL.len()]
                .iter()
                .any(|argument| argument == "-c"),
            "{args:?}"
        );
    }

    /// `~` is the shape people type, and tmux does not expand it: without this
    /// the create fails on a literal directory named `~`.
    ///
    /// Read from the live environment rather than by setting `HOME`, because
    /// mutating the process environment from one test races every other test in
    /// the binary. A host with no usable home has nothing to assert about here.
    #[test]
    fn new_session_expands_a_home_relative_directory_against_this_hosts_home() {
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        if !std::path::Path::new(&home).is_dir() {
            return;
        }
        let args = session_args(&v1::TmuxAction {
            directory: "~".into(),
            ..Default::default()
        })
        .unwrap();
        let index = args.iter().position(|argument| argument == "-c").unwrap();
        assert_eq!(args[index + 1], home.to_string_lossy());
    }

    /// Every refusal happens while building the argv, which is before
    /// `new-session` runs: a bad path cannot leave a half-placed workspace
    /// behind, because there is no workspace yet.
    #[test]
    fn new_session_refuses_a_directory_it_cannot_stand_behind() {
        let refused = |directory: &str| {
            session_args(&v1::TmuxAction {
                directory: directory.into(),
                ..Default::default()
            })
            .unwrap_err()
            .to_string()
        };
        assert!(refused("relative/path").contains("absolute"));
        assert!(refused("/nonexistent-muxflow-start-directory").contains("does not exist"));
        // A path that exists and is not a directory is refused for the same
        // reason a missing one is: tmux would fail after the session existed.
        let file = std::env::current_exe().unwrap();
        assert!(refused(&file.to_string_lossy()).contains("does not exist or is not a directory"));
        assert!(refused("/tmp\nkill-server").contains("control characters"));
    }

    #[test]
    fn new_session_passes_an_existing_directory_through_verbatim() {
        let directory = std::env::temp_dir();
        let action = v1::TmuxAction {
            directory: directory.to_string_lossy().into_owned(),
            name: "work".into(),
            ..Default::default()
        };
        let args = session_args(&action).unwrap();
        let index = args.iter().position(|argument| argument == "-c").unwrap();
        assert_eq!(args[index + 1], directory.to_string_lossy());
        // Before the name, and long before the shell: the whole argv is one
        // command, so the directory and the session name land together.
        assert!(index < args.iter().position(|argument| argument == "-s").unwrap());
    }

    fn window_args(action: &v1::TmuxAction) -> anyhow::Result<Vec<String>> {
        let mut command = std::process::Command::new("tmux");
        configure_new_window(&mut command, action)?;
        Ok(command
            .get_args()
            .map(|value| value.to_string_lossy().into_owned())
            .collect())
    }

    #[test]
    fn new_window_starts_in_a_requested_directory() {
        let directory = std::env::temp_dir();
        let args = window_args(&v1::TmuxAction {
            session_id: "$1".into(),
            directory: directory.to_string_lossy().into_owned(),
            ..Default::default()
        })
        .unwrap();
        let index = args.iter().position(|argument| argument == "-c").unwrap();
        assert_eq!(args[index + 1], directory.to_string_lossy());
        assert!(
            !args
                .iter()
                .any(|argument| argument == "#{pane_current_path}")
        );
    }

    /// The same checks as `new-session`, before anything runs: a window is
    /// never opened somewhere other than where it was asked for.
    #[test]
    fn new_window_refuses_a_directory_it_cannot_stand_behind() {
        let refused = |directory: &str| {
            window_args(&v1::TmuxAction {
                session_id: "$1".into(),
                directory: directory.into(),
                ..Default::default()
            })
            .unwrap_err()
            .to_string()
        };
        assert!(refused("relative/path").contains("absolute"));
        assert!(refused("/nonexistent-muxflow-start-directory").contains("does not exist"));
    }

    #[test]
    fn new_window_inherits_the_target_sessions_live_active_pane_path() {
        let action = v1::TmuxAction {
            session_id: "$1".into(),
            name: "new tab".into(),
            ..Default::default()
        };
        let mut command = std::process::Command::new("tmux");
        configure_new_window(&mut command, &action).unwrap();
        let args = command
            .get_args()
            .map(|value| value.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            args,
            [
                "new-window",
                "-P",
                "-F",
                "#{window_id}",
                "-c",
                "#{pane_current_path}",
                "-t",
                "$1",
                "-n",
                "new tab",
                APP_SHELL[0],
                APP_SHELL[1],
                APP_SHELL[2],
            ]
        );
    }
}
