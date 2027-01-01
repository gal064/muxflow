use serde_json::Value;
use tmux_agent_protocol::v1;

use super::{AgentAdapter, LaunchSpec, ParsedHook};

/// DeepSeek Harness (`dsh`). The shipped harness has no interactive terminal
/// profile and no managed lifecycle hook yet: its chat runs the automation-only
/// ACP profile (`dsh --profile acp`), and the chat provider reports the
/// lifecycle names below from the session it follows. There is no hook file to
/// install, so this adapter stays out of the hook installer.
pub(crate) struct DshAdapter;

impl AgentAdapter for DshAdapter {
    fn kind(&self) -> &'static str {
        "dsh"
    }

    fn legacy_kind(&self) -> v1::AgentAdapterKind {
        v1::AgentAdapterKind::Dsh
    }

    fn id(&self) -> &'static str {
        "dsh"
    }

    fn display_name(&self) -> &'static str {
        "DeepSeek Harness"
    }

    fn executable(&self) -> &'static str {
        "dsh"
    }

    /// The home-level patch layer is where a future managed plugin would be
    /// wired. Nothing is installed there today; [`Self::supports_hooks`] is
    /// false so the installer never treats this path as a JSON config.
    fn hook_relative_path(&self) -> &'static str {
        ".dsh/cordis.patch.yml"
    }

    /// The lifecycle names the chat provider reports, mapped by
    /// [`Self::parse_hook`] through the generic table.
    fn hook_events(&self) -> &'static [&'static str] {
        &[
            "SessionStart",
            "UserPromptSubmit",
            "PermissionRequest",
            "PostToolUse",
            "Stop",
            "StopFailure",
            "SessionEnd",
        ]
    }

    fn hook_trust_guidance(&self) -> &'static str {
        "DeepSeek Harness reports lifecycle state through its ACP chat link. No hook file is installed."
    }

    fn supports_hooks(&self) -> bool {
        false
    }

    /// `dsh` is an npm-installed Node launcher: its process is either `dsh`
    /// itself or `node` with the installed `bin.js` or the `dsh` symlink.
    fn identifies_process(&self, command: &str) -> bool {
        let executable = command.split_ascii_whitespace().next().unwrap_or_default();
        let basename = executable.rsplit('/').next().unwrap_or_default();
        basename == "dsh"
            || executable.ends_with("/@deepseek-ai/dsh/lib/bin.js")
            || executable.ends_with("/dsh/lib/bin.js")
    }

    /// The ACP profile is the shipped automation surface. It takes no session
    /// flag; a resumed conversation is chosen over ACP itself.
    fn launch(&self, _native_session_id: Option<&str>) -> LaunchSpec {
        LaunchSpec {
            program: self.executable(),
            arguments: vec!["--profile".to_owned(), "acp".to_owned()],
        }
    }

    /// The ACP profile has no fork. A branch starts another ACP pane; the
    /// conversation it opens is fresh unless the pane already carries one.
    fn branch(&self, _native_session_id: &str, _source_title: &str) -> LaunchSpec {
        self.launch(None)
    }

    fn parse_hook(&self, payload: &Value) -> Result<ParsedHook, &'static str> {
        super::parse_common_hook(
            payload,
            &[
                ("SessionStart", v1::AgentLifecycleState::Idle),
                ("UserPromptSubmit", v1::AgentLifecycleState::Working),
                ("PermissionRequest", v1::AgentLifecycleState::Blocked),
                ("PostToolUse", v1::AgentLifecycleState::Working),
                ("Stop", v1::AgentLifecycleState::Idle),
                ("StopFailure", v1::AgentLifecycleState::Idle),
                ("SessionEnd", v1::AgentLifecycleState::Idle),
            ],
        )
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn dsh_events_map_to_lifecycle_states() {
        for (event, expected) in [
            ("SessionStart", v1::AgentLifecycleState::Idle),
            ("UserPromptSubmit", v1::AgentLifecycleState::Working),
            ("PermissionRequest", v1::AgentLifecycleState::Blocked),
            ("PostToolUse", v1::AgentLifecycleState::Working),
            ("Stop", v1::AgentLifecycleState::Idle),
            ("StopFailure", v1::AgentLifecycleState::Idle),
            ("SessionEnd", v1::AgentLifecycleState::Idle),
            ("session/update", v1::AgentLifecycleState::Unknown),
        ] {
            let parsed = DshAdapter
                .parse_hook(&serde_json::json!({
                    "hook_event_name": event,
                    "session_id": "dsh-session",
                }))
                .unwrap();
            assert_eq!(parsed.lifecycle, expected, "{event}");
            assert_eq!(parsed.native_session_id, "dsh-session");
        }
    }

    #[test]
    fn dsh_process_detection_covers_the_launcher_and_node_entry_points() {
        for command in [
            "dsh",
            "/home/user/.local/bin/dsh --profile acp",
            "/usr/lib/node_modules/@deepseek-ai/dsh/lib/bin.js",
            "/opt/dsh/lib/bin.js",
        ] {
            assert!(DshAdapter.identifies_process(command), "{command}");
        }
        for command in [
            "dshd",
            "/usr/bin/dash",
            "/usr/bin/deepseek",
            "node /srv/dsh-tui.js",
        ] {
            assert!(!DshAdapter.identifies_process(command), "{command}");
        }
        assert_eq!(
            super::super::detect_argv(&[
                "node".into(),
                "/home/user/.local/bin/dsh".into(),
                "--profile".into(),
                "acp".into(),
            ])
            .map(|adapter| adapter.id()),
            Some("dsh")
        );
    }

    #[test]
    fn dsh_launches_the_acp_profile_and_has_no_managed_hook() {
        assert_eq!(DshAdapter.launch(None).arguments, ["--profile", "acp"]);
        assert_eq!(
            DshAdapter.branch("session-1", "Fix tests").arguments,
            ["--profile", "acp"]
        );
        assert!(!DshAdapter.supports_hooks());
        assert!(
            DshAdapter
                .managed_file(Path::new("/opt/muxflow-host"))
                .is_none()
        );
        assert!(
            DshAdapter
                .managed_files(Path::new("/opt/muxflow-host"))
                .is_none()
        );
    }
}
