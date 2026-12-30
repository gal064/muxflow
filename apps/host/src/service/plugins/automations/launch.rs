//! Starting one run: the automation workspace, a new tab in it, and the
//! command typed into that tab's shell.

use std::{path::Path, process::Command, thread::sleep, time::Duration};

use anyhow::{Context, bail};
use tmux_agent_protocol::v1;

use super::store::{Agent, Definition};
use crate::service::{
    terminal::{InputDelivery, send_input_batch},
    tmux_actions::{
        APP_SHELL, configure_new_session, escaped_format_literal, resolved_start_directory, run,
        run_for_ids, validate_name,
    },
    tmux_config::NAME_LOCK_OPTION,
};

pub(super) type Tmux = dyn Fn() -> anyhow::Result<Command>;

/// Unattended defaults that keep each agent's own safety review: Claude Code's
/// auto mode, and Codex's automatic approval reviewer inside its workspace
/// sandbox. Anything else is a custom command.
const CLAUDE_COMMAND: &str = "claude --permission-mode auto";
const CODEX_COMMAND: &str = "codex --approve-for-me";

/// Marks the one session runs open in. A tag rather than a name, so renaming
/// the workspace does not make the helper create another.
pub(in crate::service::plugins) const WORKSPACE_TAG: &str = "@muxflow-automation-workspace";
pub(super) const RUN_SESSION_TAG: &str = "@muxflow-automation-run-session";
const WORKSPACE_NAME: &str = "automation";
pub(super) const AUTOMATION_TAG: &str = "@muxflow-automation";
pub(super) const RUN_TAG: &str = "@muxflow-automation-run";

const PROMPT_WAIT_STEP: Duration = Duration::from_millis(100);
const PROMPT_WAIT_STEPS: u32 = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Launched {
    pub session_id: String,
    pub window_id: String,
    pub pane_id: String,
}

/// The line typed into the tab: the command, then the prompt as one argument.
/// The default agents get `--` before it, so a prompt that starts with `-` is
/// not read as an option.
///
/// The prompt is read from a file rather than quoted inline, so a multi-line
/// prompt full of quotes reaches the command intact in bash, zsh and fish
/// alike. The path is single-quoted; fish treats `\` inside single quotes as
/// an escape, so a path with `'` or `\` is refused rather than escaped.
pub(super) fn command_line(definition: &Definition, prompt_file: &Path) -> anyhow::Result<String> {
    let path = quoted(prompt_file)?;
    let program = match definition.agent {
        Agent::Claude => format!("{CLAUDE_COMMAND} --"),
        Agent::Codex => format!("{CODEX_COMMAND} --"),
        Agent::Existing => anyhow::bail!("an existing chat has no launch command"),
        Agent::Custom => definition.command.clone(),
    };
    Ok(format!("{program} \"$(cat {path})\""))
}

/// The line typed into a checked run's tab: the wrapper, by `/bin/sh` in every
/// login shell.
pub(super) fn check_line(wrapper: &Path) -> anyhow::Result<String> {
    Ok(format!("/bin/sh {}", quoted(wrapper)?))
}

/// The wrapper a check runs in. The script is a file of its own, run by its
/// own `/bin/sh`, so the wrapper is fixed text that always parses: a script
/// that does not parse exits 2 like any failing one, and its `exit` ends only
/// itself. Its output goes to the tab and to `log`, which `tee` creates as the
/// wrapper starts. The status lands in `exit` only after `tee` has written
/// everything, so whoever sees `exit` sees the whole log.
pub(super) fn check_wrapper(script_file: &Path, log: &Path, exit: &Path) -> anyhow::Result<String> {
    let partial = exit.with_extension("exit.tmp");
    let (script, log, exit, partial) = (
        quoted(script_file)?,
        quoted(log)?,
        quoted(exit)?,
        quoted(&partial)?,
    );
    Ok(format!(
        "# Written by the Muxflow helper for one automation run.\n\
         {{ /bin/sh {script} 2>&1; echo $? > {partial}; }} | tee {log}\n\
         mv {partial} {exit}\n"
    ))
}

/// A path in single quotes. fish treats `\` inside single quotes as an
/// escape, so a path with `'` or `\` is refused rather than escaped.
fn quoted(path: &Path) -> anyhow::Result<String> {
    let text = path.to_str().context("a helper file path is not UTF-8")?;
    if text.contains(['\'', '\\']) || text.chars().any(char::is_control) {
        bail!("the helper file path {text:?} cannot be quoted for every shell");
    }
    Ok(format!("'{text}'"))
}

/// Opens the run's tab and types `line` into it. The tab opens in the
/// background, so whoever is looking at the workspace keeps their focus.
pub(super) fn launch(
    tmux: &Tmux,
    definition: &Definition,
    number: u32,
    line: &str,
    embedded_codex: bool,
) -> anyhow::Result<Launched> {
    let cwd = resolved_start_directory(&definition.cwd)?;
    let name = format!("{} #{number}", definition.name);
    validate_name(&name)?;

    let (session_id, fresh) = ensure_workspace(tmux, &definition.cwd, embedded_codex)?;
    let (window_id, pane_id) = match fresh {
        // A workspace created just now already has a tab in the run's
        // directory; use it rather than leave an idle shell behind.
        Some(ids) => ids,
        None => {
            let mut command = tmux()?;
            // After the last tab, not in the first gap a closed run left, so
            // the tabs stay in run order.
            command.args([
                "new-window",
                "-d",
                "-a",
                "-P",
                "-F",
                "#{window_id} #{pane_id}",
                "-t",
                &format!("{session_id}:{{end}}"),
                "-c",
                &escaped_format_literal(&cwd),
            ]);
            command.args(APP_SHELL);
            let ids = run_for_ids(command, &['@', '%'])?;
            (ids[0].clone(), ids[1].clone())
        }
    };

    // A tab that cannot be named and typed into would sit idle and untagged,
    // where retention never finds it.
    let launched = Launched {
        session_id,
        window_id,
        pane_id,
    };
    if let Err(error) = tag_and_type(tmux, definition, &launched, &name, number, line) {
        if let Ok(mut kill) = tmux() {
            let _ = kill
                .args(["kill-window", "-t", &launched.window_id])
                .output();
        }
        return Err(error);
    }
    Ok(launched)
}

fn tag_and_type(
    tmux: &Tmux,
    definition: &Definition,
    launched: &Launched,
    name: &str,
    number: u32,
    line: &str,
) -> anyhow::Result<()> {
    let number = number.to_string();
    let escaped_name = escaped_format_literal(name);
    let mut tag = tmux()?;
    let window_id = launched.window_id.as_str();
    let pane_id = launched.pane_id.as_str();
    tag.args(["rename-window", "-t", window_id, &escaped_name]);
    for (option, value) in [
        (RUN_SESSION_TAG, launched.session_id.as_str()),
        (AUTOMATION_TAG, definition.id.as_str()),
        (RUN_TAG, number.as_str()),
        (NAME_LOCK_OPTION, "1"),
        ("automatic-rename", "off"),
        ("allow-rename", "off"),
    ] {
        tag.args([";", "set-option", "-w", "-t", window_id, option, value]);
    }
    run(tag)?;

    wait_for_prompt(tmux, pane_id);
    type_line(tmux, pane_id, line)
}

/// Types `line` into the pane's shell and presses Enter.
pub(super) fn type_line(tmux: &Tmux, pane_id: &str, line: &str) -> anyhow::Result<()> {
    send_input_batch(tmux, pane_id, line.as_bytes(), InputDelivery::Paste)
        .map_err(anyhow::Error::msg)?;
    let mut enter = tmux()?;
    enter.args(["send-keys", "-t", pane_id, "Enter"]);
    run(enter)
}

/// Interrupts whatever runs in the pane, as Ctrl-C would.
pub(super) fn interrupt(tmux: &Tmux, pane_id: &str) -> anyhow::Result<()> {
    let mut keys = tmux()?;
    keys.args(["send-keys", "-t", pane_id, "C-c"]);
    run(keys)
}

/// Reuse the named workspace, or the tagged workspace after a rename.
/// A new workspace also returns its first tab.
fn ensure_workspace(
    tmux: &Tmux,
    cwd: &str,
    embedded_codex: bool,
) -> anyhow::Result<(String, Option<(String, String)>)> {
    let mut list = tmux()?;
    list.args([
        "list-sessions",
        "-F",
        &format!("#{{session_id}}\t#{{{WORKSPACE_TAG}}}\t#{{session_name}}"),
    ]);
    // No server yet lists nothing; creating the session below starts it.
    let listed = list
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default();
    let mut named = None;
    let mut tagged = None;
    for line in listed.lines() {
        let mut fields = line.splitn(3, '\t');
        let (Some(id), Some(tag), Some(name)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if name == WORKSPACE_NAME {
            named = Some(id);
        }
        if tag == "1" || tag == id {
            tagged = Some(id);
        }
    }
    if let Some(id) = named {
        if tagged != Some(id) {
            let mut tag = tmux()?;
            // Only runs launched here may be pruned from an adopted workspace.
            tag.args(["set-option", "-t", id, WORKSPACE_TAG, id]);
            if let Some(previous) = tagged {
                tag.args([";", "set-option", "-u", "-t", previous, WORKSPACE_TAG]);
            }
            run(tag)?;
        }
        return Ok((id.to_owned(), None));
    }
    if let Some(id) = tagged {
        return Ok((id.to_owned(), None));
    }
    let mut create = tmux()?;
    configure_new_session(
        &mut create,
        &v1::TmuxAction {
            name: WORKSPACE_NAME.to_owned(),
            directory: cwd.to_owned(),
            ..Default::default()
        },
        embedded_codex,
    )?;
    let ids = run_for_ids(create, &['$', '@', '%'])?;
    let mut tag = tmux()?;
    tag.args(["set-option", "-t", &ids[0], WORKSPACE_TAG, "1"]);
    run(tag)?;
    Ok((ids[0].clone(), Some((ids[1].clone(), ids[2].clone()))))
}

/// Waits, briefly, for the shell to draw anything: some shells drop typeahead
/// that arrives while they start. A shell that never draws gets the command
/// anyway.
fn wait_for_prompt(tmux: &Tmux, pane_id: &str) {
    for _ in 0..PROMPT_WAIT_STEPS {
        let Ok(mut capture) = tmux() else {
            return;
        };
        let drawn = capture
            .args(["capture-pane", "-p", "-t", pane_id])
            .output()
            .is_ok_and(|output| {
                output.status.success()
                    && !String::from_utf8_lossy(&output.stdout).trim().is_empty()
            });
        if drawn {
            return;
        }
        sleep(PROMPT_WAIT_STEP);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::plugins::automations::test_support::{TmuxFixture, definition};

    #[test]
    fn the_command_line_appends_the_prompt_file_as_one_argument() {
        let file = Path::new("/home/me/Library/Application Support/x/ci-3.txt");
        assert_eq!(
            command_line(&definition(Agent::Claude, ""), file).unwrap(),
            "claude --permission-mode auto -- \"$(cat '/home/me/Library/Application Support/x/ci-3.txt')\""
        );
        assert!(
            command_line(&definition(Agent::Codex, ""), file)
                .unwrap()
                .starts_with("codex --approve-for-me -- \"$(cat '")
        );
        assert!(
            command_line(&definition(Agent::Custom, "cx --print"), file)
                .unwrap()
                .starts_with("cx --print \"$(cat '")
        );
        for unquotable in ["/tmp/it's/p.txt", "/tmp/back\\slash/p.txt"] {
            assert!(command_line(&definition(Agent::Claude, ""), Path::new(unquotable)).is_err());
        }
    }

    #[test]
    fn a_check_wrapper_logs_everything_and_records_the_status_last() {
        let dir = tempfile::tempdir().unwrap();
        for (script, status) in [
            ("echo out; echo err >&2; exit 3", "3"),
            ("echo fine", "0"),
            ("exit 0; echo never", "0"),
            ("echo 'unclosed", "2"),
            ("echo )", "2"),
            (
                "printf 'a b\\n' | grep -q \"a b\" && echo \"$((1 + 1))\"",
                "0",
            ),
        ] {
            let (wrapper, cmd, log, exit) = (
                dir.path().join("w.sh"),
                dir.path().join("w.cmd"),
                dir.path().join("w.log"),
                dir.path().join("w.exit"),
            );
            let _ = std::fs::remove_file(&exit);
            std::fs::write(&cmd, format!("{script}\n")).unwrap();
            std::fs::write(&wrapper, check_wrapper(&cmd, &log, &exit).unwrap()).unwrap();
            let line = check_line(&wrapper).unwrap();
            assert!(line.starts_with("/bin/sh '"), "{line}");
            let ran = Command::new("/bin/sh").arg(&wrapper).output().unwrap();
            assert!(ran.status.success(), "the wrapper itself succeeds");
            assert_eq!(std::fs::read_to_string(&exit).unwrap().trim(), status);
            assert!(!dir.path().join("w.exit.tmp").exists());
            let logged = std::fs::read_to_string(&log).unwrap();
            assert_eq!(
                String::from_utf8_lossy(&ran.stdout),
                logged,
                "the tab shows what the log keeps"
            );
            if status == "3" {
                assert_eq!(logged, "out\nerr\n");
            }
        }
        assert!(
            check_wrapper(
                Path::new("/tmp/c"),
                Path::new("/tmp/it's.log"),
                Path::new("/tmp/x")
            )
            .is_err()
        );
    }

    fn custom_in(dir: &Path, command: &str) -> Definition {
        Definition {
            cwd: dir.display().to_string(),
            ..definition(Agent::Custom, command)
        }
    }

    #[test]
    fn a_run_opens_a_tagged_tab_and_types_its_command() {
        let fixture = TmuxFixture::new();
        let dir = tempfile::tempdir().unwrap();
        let prompt = dir.path().join("ci-1.txt");
        std::fs::write(&prompt, "line one $HOME \"double\"\nline 'two'").unwrap();
        let out = dir.path().join("out.txt");
        let custom = custom_in(dir.path(), &format!("printf '%s' >'{}'", out.display()));

        let line = command_line(&custom, &prompt).unwrap();
        let first = launch(&fixture.factory(), &custom, 1, &line, false).unwrap();
        let second = launch(&fixture.factory(), &custom, 2, &line, false).unwrap();
        assert_eq!(first.session_id, second.session_id, "one workspace");
        assert_ne!(first.window_id, second.window_id, "a tab per run");
        assert_eq!(
            fixture.display(&first.window_id, "#{session_name}"),
            "automation"
        );
        assert_eq!(
            fixture.display(&second.window_id, "#{window_name}"),
            "Fix CI #2"
        );
        assert_eq!(
            fixture.display(&second.window_id, "#{@muxflow-automation}"),
            "ci"
        );
        assert_eq!(
            fixture.display(&second.window_id, "#{@muxflow-automation-run}"),
            "2"
        );
        assert_eq!(
            fixture.display(&second.window_id, "#{@muxflow-name-locked}"),
            "1"
        );

        fixture.wait_until(|| std::fs::read_to_string(&out).is_ok_and(|text| !text.is_empty()));
        assert_eq!(
            std::fs::read_to_string(&out).unwrap(),
            "line one $HOME \"double\"\nline 'two'"
        );

        // A program that sets its title cannot rename the tab.
        fixture.run(&["select-pane", "-t", &second.pane_id, "-T", "RENAMED"]);
        fixture.run(&[
            "send-keys",
            "-t",
            &second.pane_id,
            "printf '\\033kRENAMED\\033\\\\'",
            "Enter",
        ]);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(
            fixture.display(&second.window_id, "#{window_name}"),
            "Fix CI #2"
        );

        // Renaming the workspace does not make the next run create another.
        fixture.run(&["rename-session", "-t", &first.session_id, "mine"]);
        let third = launch(&fixture.factory(), &custom, 3, &line, false).unwrap();
        assert_eq!(third.session_id, first.session_id);
    }

    #[test]
    fn runs_append_to_an_existing_automation_workspace() {
        let fixture = TmuxFixture::new();
        fixture.run(&["new-session", "-d", "-s", "automation"]);
        let original = fixture.display("=automation:", "#{window_id}");
        let dir = tempfile::tempdir().unwrap();
        let prompt = dir.path().join("ci-1.txt");
        std::fs::write(&prompt, "hello").unwrap();
        let custom = custom_in(dir.path(), "true");
        let launched = launch(
            &fixture.factory(),
            &custom,
            1,
            &command_line(&custom, &prompt).unwrap(),
            false,
        )
        .unwrap();
        assert_eq!(
            fixture.display(&launched.window_id, "#{session_name}"),
            "automation"
        );
        assert_ne!(launched.window_id, original);
        assert_eq!(fixture.display("=automation:", "#{window_id}"), original);
        assert_eq!(fixture.display("=automation:", "#{session_windows}"), "2");
        assert_eq!(
            fixture.display("=automation:", "#{@muxflow-automation-workspace}"),
            launched.session_id
        );
    }

    #[test]
    fn an_existing_numbered_workspace_yields_to_automation() {
        let fixture = TmuxFixture::new();
        fixture.run(&["new-session", "-d", "-s", "automation-2"]);
        fixture.run(&["set-option", "-t", "automation-2:", WORKSPACE_TAG, "1"]);
        fixture.run(&["new-session", "-d", "-s", "automation"]);
        let named = fixture.display("=automation:", "#{session_id}");
        let workspace = || ensure_workspace(&fixture.factory(), "/tmp", false).unwrap();
        assert_eq!(workspace(), (named.clone(), None));
        assert!(
            fixture
                .display("=automation-2:", "#{@muxflow-automation-workspace}")
                .is_empty()
        );
        fixture.run(&["rename-session", "-t", &named, "scheduled"]);
        assert_eq!(workspace(), (named, None));
    }

    #[test]
    fn a_missing_directory_fails_before_anything_opens() {
        let fixture = TmuxFixture::new();
        let missing = Definition {
            cwd: "/definitely/not/here".into(),
            ..definition(Agent::Custom, "true")
        };
        let error = launch(&fixture.factory(), &missing, 1, "true", false).unwrap_err();
        assert!(error.to_string().contains("does not exist"), "{error:#}");
        assert!(!fixture.server_running(), "no workspace was created");
    }
}
