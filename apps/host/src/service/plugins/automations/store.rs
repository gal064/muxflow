//! The two files automations live in.
//!
//! `automations.json` holds the definitions. People and agents write it; the
//! helper only reads it, so nothing here can race an edit. `automations/
//! runs.json` holds run history and the errors found in the definitions, and
//! only the helper writes it.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::cron::{self, Schedule};

pub(super) const DEFINITIONS_VERSION: u64 = 1;
const RUNS_VERSION: u32 = 1;
const RUNS_KEPT: usize = 100;
pub(super) const LAST_MESSAGE_MAX_BYTES: usize = 4096;
const PROMPT_MAX_BYTES: usize = 64 * 1024;
const SCRIPT_MAX_BYTES: usize = 4096;
const NAME_MAX_BYTES: usize = 100;
const ID_MAX_BYTES: usize = 64;

#[derive(Clone, Debug)]
pub(super) struct Paths {
    pub definitions: PathBuf,
    pub runs: PathBuf,
    pub prompts: PathBuf,
    pub checks: PathBuf,
}

impl Paths {
    pub(super) fn under(state_dir: &Path) -> Self {
        let own = state_dir.join("automations");
        Self {
            definitions: state_dir.join("automations.json"),
            runs: own.join("runs.json"),
            prompts: own.join("prompts"),
            checks: own.join("checks"),
        }
    }

    pub(super) fn prompt(&self, id: &str, number: u32) -> PathBuf {
        self.prompts.join(format!("{id}-{number}.txt"))
    }

    /// One of a run's check files: `cmd` the script, `sh` the wrapper typed
    /// into the tab, `log` its output, `exit` its status once it has finished.
    pub(super) fn check(&self, id: &str, number: u32, kind: &str) -> PathBuf {
        self.checks.join(format!("{id}-{number}.{kind}"))
    }

    /// Every file a run may have left, for removal once it is final.
    pub(super) fn run_files(&self, id: &str, number: u32) -> [PathBuf; 6] {
        [
            self.prompt(id, number),
            self.check(id, number, "cmd"),
            self.check(id, number, "sh"),
            self.check(id, number, "log"),
            self.check(id, number, "exit"),
            self.check(id, number, "exit.tmp"),
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Agent {
    Claude,
    Codex,
    Custom,
    Existing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Definition {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub schedule: Schedule,
    pub cwd: String,
    pub agent: Agent,
    pub adapter_id: String,
    pub native_session_id: String,
    pub max_runs: Option<u32>,
    pub command: String,
    /// Empty only when there is a script: a failed check then ends the run.
    pub prompt: String,
    /// A check run in the tab first; the agent starts only if it fails.
    pub script: String,
    pub script_timeout_minutes: u32,
    pub keep_tabs: u32,
    pub max_runtime_minutes: u32,
}

impl Definition {
    pub(super) fn target(&self) -> Option<(String, String)> {
        (self.agent == Agent::Existing)
            .then(|| (self.adapter_id.clone(), self.native_session_id.clone()))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDefinition {
    id: String,
    name: String,
    #[serde(default = "enabled_by_default")]
    enabled: bool,
    schedule: String,
    #[serde(default)]
    cwd: String,
    agent: String,
    #[serde(default)]
    adapter_id: String,
    #[serde(default)]
    native_session_id: String,
    max_runs: Option<u32>,
    #[serde(default)]
    command: String,
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    script: String,
    #[serde(default)]
    script_timeout_minutes: Option<u32>,
    #[serde(default)]
    keep_tabs: Option<u32>,
    #[serde(default)]
    max_runtime_minutes: Option<u32>,
}

fn enabled_by_default() -> bool {
    true
}

/// The definitions as last loaded, plus what was wrong with the file.
///
/// A file that cannot be read keeps the last set that loaded, so an agent
/// halfway through an edit never stops automations that were already running.
#[derive(Default)]
pub(super) struct Definitions {
    /// `None` until the first check; then the file's stamp, `None` if absent.
    stamp: Option<Option<Stamp>>,
    pub good: Vec<Definition>,
    /// Per-automation errors, keyed by id (or `#<index>` when there is none).
    pub invalid: BTreeMap<String, String>,
    pub file_error: String,
    /// The entries of the last file that loaded, as written, for a viewer to
    /// show while the file on disk cannot be read.
    pub entries: Vec<serde_json::Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    dev: u64,
    ino: u64,
    size: u64,
    mtime_ns: i128,
}

/// What a reload found, for the caller deciding whether history may be pruned.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Reload {
    Unchanged,
    Loaded,
    Unreadable,
}

impl Definitions {
    /// Re-reads the file when its identity, size or mtime changed. A missing
    /// file is an empty set: the feature is idle. One that cannot be looked at
    /// is unreadable, not missing.
    pub(super) fn reload_if_changed(&mut self, path: &Path, this_year: i32) -> Reload {
        let stamp = match std::fs::metadata(path) {
            Ok(metadata) => Some(stamp(&metadata)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                let error = format!("cannot read automations.json: {error}");
                // Forget the stamp, so the file is read again once it can be.
                self.stamp = None;
                if self.file_error == error {
                    return Reload::Unchanged;
                }
                self.file_error = error;
                return Reload::Unreadable;
            }
        };
        if self.stamp == Some(stamp) {
            return Reload::Unchanged;
        }
        self.stamp = Some(stamp);
        if stamp.is_none() {
            self.good.clear();
            self.invalid.clear();
            self.file_error.clear();
            self.entries.clear();
            return Reload::Loaded;
        }
        match std::fs::read(path)
            .map_err(|error| format!("cannot read automations.json: {error}"))
            .and_then(|bytes| parse_file(&bytes, this_year))
        {
            Ok((good, invalid, entries)) => {
                self.good = good;
                self.invalid = invalid;
                self.entries = entries;
                self.file_error.clear();
                Reload::Loaded
            }
            Err(error) => {
                self.file_error = error;
                Reload::Unreadable
            }
        }
    }

    /// Every id the file mentions, valid or not, so history survives a typo.
    pub(super) fn known_ids(&self) -> BTreeSet<String> {
        self.good
            .iter()
            .map(|definition| definition.id.clone())
            .chain(self.invalid.keys().cloned())
            .collect()
    }
}

fn stamp(metadata: &std::fs::Metadata) -> Stamp {
    use std::os::unix::fs::MetadataExt as _;
    Stamp {
        dev: metadata.dev(),
        ino: metadata.ino(),
        size: metadata.size(),
        mtime_ns: i128::from(metadata.mtime()) * 1_000_000_000 + i128::from(metadata.mtime_nsec()),
    }
}

type Parsed = (
    Vec<Definition>,
    BTreeMap<String, String>,
    Vec<serde_json::Value>,
);

/// The whole file, or why none of it can be trusted. Problems confined to one
/// automation leave the others running.
fn parse_file(bytes: &[u8], this_year: i32) -> Result<Parsed, String> {
    let file: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|error| format!("automations.json is not valid JSON: {error}"))?;
    let version = file.get("version").and_then(serde_json::Value::as_u64);
    if version != Some(DEFINITIONS_VERSION) {
        return Err(format!(
            "automations.json needs \"version\": {DEFINITIONS_VERSION}"
        ));
    }
    let entries = match file.get("automations") {
        None => &[][..],
        Some(serde_json::Value::Array(entries)) => entries.as_slice(),
        Some(_) => return Err("automations.json: \"automations\" must be a list".into()),
    };
    let mut good: Vec<Definition> = Vec::new();
    let mut invalid = BTreeMap::new();
    for (index, entry) in entries.iter().enumerate() {
        let key = entry
            .get("id")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.is_empty())
            .map_or_else(|| format!("#{index}"), str::to_owned);
        if good.iter().any(|definition| definition.id == key) || invalid.contains_key(&key) {
            invalid.insert(key, "another automation already uses this id".into());
            continue;
        }
        match definition(entry, this_year) {
            Ok(definition) => good.push(definition),
            Err(error) => {
                invalid.insert(key, error);
            }
        }
    }
    // A duplicate makes both ambiguous; neither runs.
    good.retain(|definition| !invalid.contains_key(&definition.id));
    Ok((good, invalid, entries.to_vec()))
}

pub(super) fn definition(entry: &serde_json::Value, this_year: i32) -> Result<Definition, String> {
    let raw: RawDefinition =
        serde_json::from_value(entry.clone()).map_err(|error| error.to_string())?;
    if raw.id.is_empty()
        || raw.id.len() > ID_MAX_BYTES
        || !raw
            .id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err(format!(
            "id must be 1 to {ID_MAX_BYTES} lowercase letters, digits or dashes"
        ));
    }
    if raw.name.trim().is_empty()
        || raw.name.len() > NAME_MAX_BYTES
        || raw.name.chars().any(char::is_control)
    {
        return Err(format!(
            "name must be 1 to {NAME_MAX_BYTES} bytes without control characters"
        ));
    }
    let schedule = cron::parse(&raw.schedule, this_year)?;
    let direct = raw.agent == "existing" && raw.script.trim().is_empty();
    if !direct && !(raw.cwd.starts_with('/') || raw.cwd == "~" || raw.cwd.starts_with("~/")) {
        return Err("cwd must be an absolute path or start with ~/".into());
    }
    if raw.max_runs == Some(0) {
        return Err("maxRuns must be a positive integer".into());
    }
    let agent = match raw.agent.as_str() {
        "existing" => {
            if !matches!(
                raw.adapter_id.as_str(),
                "claude-code" | "codex" | "opencode"
            ) || raw.native_session_id.trim().is_empty()
                || raw.native_session_id.chars().any(char::is_control)
            {
                return Err("Choose a chat session (adapterId and nativeSessionId).".into());
            }
            Agent::Existing
        }
        "claude" => Agent::Claude,
        "codex" => Agent::Codex,
        "custom" => Agent::Custom,
        other => {
            return Err(format!(
                "agent must be claude, codex, existing or custom, not {other:?}"
            ));
        }
    };
    if agent == Agent::Custom
        && (raw.command.trim().is_empty() || raw.command.chars().any(char::is_control))
    {
        return Err("a custom agent needs a one-line command".into());
    }
    let script = raw.script.trim();
    if script.len() > SCRIPT_MAX_BYTES || script.chars().any(char::is_control) {
        return Err(format!(
            "script must be one line of at most {SCRIPT_MAX_BYTES} bytes"
        ));
    }
    if (raw.prompt.trim().is_empty() && script.is_empty()) || raw.prompt.len() > PROMPT_MAX_BYTES {
        return Err(format!(
            "prompt must be 1 to {PROMPT_MAX_BYTES} bytes, or empty with a script"
        ));
    }
    let script_timeout_minutes = raw.script_timeout_minutes.unwrap_or(10);
    if !(1..=1440).contains(&script_timeout_minutes) {
        return Err("scriptTimeoutMinutes must be 1 to 1440".into());
    }
    let keep_tabs = raw.keep_tabs.unwrap_or(5);
    if !direct && !(1..=50).contains(&keep_tabs) {
        return Err("keepTabs must be 1 to 50".into());
    }
    let max_runtime_minutes = raw.max_runtime_minutes.unwrap_or(120);
    if !direct && !(5..=1440).contains(&max_runtime_minutes) {
        return Err("maxRuntimeMinutes must be 5 to 1440".into());
    }
    // A check past the overlap limit would no longer hold off the next run.
    if !script.is_empty() && script_timeout_minutes >= max_runtime_minutes {
        return Err(format!(
            "with a check, the overlap limit (maxRuntimeMinutes) must be more than the check's {script_timeout_minutes}-minute time limit (scriptTimeoutMinutes)"
        ));
    }
    Ok(Definition {
        id: raw.id,
        name: raw.name,
        enabled: raw.enabled,
        schedule,
        cwd: raw.cwd,
        agent,
        adapter_id: raw.adapter_id,
        native_session_id: raw.native_session_id,
        max_runs: raw.max_runs,
        command: if agent == Agent::Custom {
            raw.command.trim().to_owned()
        } else {
            String::new()
        },
        prompt: if raw.prompt.trim().is_empty() {
            String::new()
        } else {
            raw.prompt
        },
        script: script.to_owned(),
        script_timeout_minutes,
        keep_tabs,
        max_runtime_minutes,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Status {
    /// The script is running; the agent has not started.
    Checking,
    /// The script exited 0, so the agent never started.
    Passed,
    Launched,
    Working,
    NeedsAttention,
    Done,
    Sent,
    Closed,
    Failed,
    Skipped,
}

impl Status {
    pub(super) fn is_final(self) -> bool {
        matches!(
            self,
            Self::Passed | Self::Sent | Self::Done | Self::Closed | Self::Failed | Self::Skipped
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Run {
    pub number: u32,
    /// The local minute this run was due, as `LocalMinute::key` spells it.
    pub scheduled_for: String,
    pub started_at: i64,
    #[serde(default)]
    pub finished_at: i64,
    pub status: Status,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub window_id: String,
    #[serde(default)]
    pub pane_id: String,
    #[serde(default)]
    pub server_identity: String,
    #[serde(default)]
    pub last_message: String,
    #[serde(default)]
    pub error: String,
    /// How the script ended when it did not pass: `exited 3`, or `timed out
    /// after 10 min` from the moment the helper interrupted it.
    #[serde(default)]
    pub check: String,
    /// When the helper sent a timed-out check its Ctrl-C; 0 if it has not.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub interrupted_at: i64,
    /// Keep check output from being redirected by an edit while it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<(String, String)>,
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AutomationRuns {
    /// Started attempts, independent of compacted history and skipped minutes.
    #[serde(default)]
    pub run_count: u32,
    #[serde(default)]
    pub definition_error: String,
    #[serde(default)]
    pub runs: Vec<Run>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RunsFile {
    pub version: u32,
    #[serde(default)]
    pub file_error: String,
    #[serde(default)]
    pub automations: BTreeMap<String, AutomationRuns>,
}

impl Default for RunsFile {
    fn default() -> Self {
        Self {
            version: RUNS_VERSION,
            file_error: String::new(),
            automations: BTreeMap::new(),
        }
    }
}

impl RunsFile {
    /// A missing file is new history. Never reset spent limits on a read error.
    pub(super) fn load(path: &Path) -> anyhow::Result<Self> {
        let runs = crate::service::snapshot::load_sidecar::<Self>(path, "automation runs")?;
        anyhow::ensure!(
            runs.version == RUNS_VERSION,
            "unsupported run history version"
        );
        Ok(runs)
    }

    pub(super) fn save(&self, path: &Path) -> anyhow::Result<()> {
        crate::service::snapshot::save_sidecar(path, "automation runs", self)
    }

    pub(super) fn next_number(&self, id: &str) -> u32 {
        self.automations
            .get(id)
            .and_then(|history| history.runs.iter().map(|run| run.number).max())
            .unwrap_or(0)
            + 1
    }

    /// Copies the definition errors in, and forgets automations the file no
    /// longer mentions once none of their runs is unfinished. Called only
    /// after a successful load, so an unreadable file never erases history.
    /// Returns whether anything changed.
    pub(super) fn sync_definitions(&mut self, definitions: &Definitions) -> bool {
        let before = self.clone();
        let known = definitions.known_ids();
        self.automations.retain(|id, history| {
            known.contains(id) || history.runs.iter().any(|run| !run.status.is_final())
        });
        for id in known {
            let entry = self.automations.entry(id.clone()).or_default();
            entry.definition_error = definitions.invalid.get(&id).cloned().unwrap_or_default();
        }
        self.automations.retain(|_, history| {
            history.run_count > 0
                || !history.runs.is_empty()
                || !history.definition_error.is_empty()
        });
        *self != before
    }

    /// Keeps the newest runs of each automation. Unfinished runs are never
    /// dropped: their outcome may land long after newer runs. A row of passed
    /// checks keeps only its newest record, as a row of skips does, so
    /// frequent checks do not push out the runs that did something.
    pub(super) fn prune(&mut self) {
        for history in self.automations.values_mut() {
            history.runs.sort_by_key(|run| run.number);
            let passed = |run: Option<&Run>| run.is_some_and(|run| run.status == Status::Passed);
            let superseded: Vec<bool> = (0..history.runs.len())
                .map(|index| passed(history.runs.get(index)) && passed(history.runs.get(index + 1)))
                .collect();
            let mut index = 0;
            history.runs.retain(|_| {
                index += 1;
                !superseded[index - 1]
            });
            let finished = history
                .runs
                .iter()
                .filter(|run| run.status.is_final())
                .count();
            let mut excess = finished.saturating_sub(RUNS_KEPT);
            history.runs.retain(|run| {
                if excess > 0 && run.status.is_final() {
                    excess -= 1;
                    return false;
                }
                true
            });
        }
    }
}

/// The longest prefix of `text` within `max` bytes, cut on a char boundary.
pub(super) fn truncated(text: &str, max: usize) -> String {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const YEAR: i32 = 2026;

    fn write(path: &Path, value: serde_json::Value) {
        std::fs::write(path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
    }

    fn entry(id: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "name": format!("Automation {id}"),
            "schedule": "0 9 * * 1-5",
            "cwd": "~/dev",
            "agent": "claude",
            "prompt": "Check CI.",
        })
    }

    fn run(number: u32, status: Status) -> Run {
        Run {
            number,
            scheduled_for: format!("2026-10-13T09:{number:02}"),
            started_at: i64::from(number),
            finished_at: 0,
            status,
            session_id: String::new(),
            window_id: String::new(),
            pane_id: String::new(),
            server_identity: String::new(),
            last_message: String::new(),
            error: String::new(),
            check: String::new(),
            interrupted_at: 0,
            target: None,
        }
    }

    #[test]
    fn a_valid_file_loads_with_defaults_and_ignores_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("automations.json");
        let mut custom = entry("custom");
        custom["agent"] = "custom".into();
        custom["command"] = "  cx --print  ".into();
        custom["futureField"] = true.into();
        write(
            &path,
            serde_json::json!({"version": 1, "automations": [entry("ci"), custom]}),
        );
        let mut definitions = Definitions::default();
        assert_eq!(definitions.reload_if_changed(&path, YEAR), Reload::Loaded);
        assert!(definitions.invalid.is_empty(), "{:?}", definitions.invalid);
        let ci = &definitions.good[0];
        assert!(ci.enabled);
        assert_eq!((ci.keep_tabs, ci.max_runtime_minutes), (5, 120));
        assert_eq!(ci.command, "", "a preset ignores command");
        assert_eq!(definitions.good[1].command, "cx --print");
        assert_eq!(
            definitions.reload_if_changed(&path, YEAR),
            Reload::Unchanged
        );
    }

    #[test]
    fn an_unreadable_file_keeps_the_last_good_set() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("automations.json");
        write(
            &path,
            serde_json::json!({"version": 1, "automations": [entry("ci")]}),
        );
        let mut definitions = Definitions::default();
        definitions.reload_if_changed(&path, YEAR);

        std::fs::write(&path, b"{\"version\": 1, \"automations\": [").unwrap();
        assert_eq!(
            definitions.reload_if_changed(&path, YEAR),
            Reload::Unreadable
        );
        assert!(
            definitions.file_error.contains("not valid JSON"),
            "{}",
            definitions.file_error
        );
        assert_eq!(definitions.good.len(), 1);

        write(&path, serde_json::json!({"version": 2, "automations": []}));
        assert_eq!(
            definitions.reload_if_changed(&path, YEAR),
            Reload::Unreadable
        );
        assert!(definitions.file_error.contains("version"));
        assert_eq!(definitions.good.len(), 1);
        assert_eq!(
            definitions.entries.len(),
            1,
            "a viewer still sees what runs"
        );

        std::fs::remove_file(&path).unwrap();
        assert_eq!(definitions.reload_if_changed(&path, YEAR), Reload::Loaded);
        assert!(definitions.good.is_empty() && definitions.file_error.is_empty());
    }

    #[test]
    fn a_path_that_cannot_be_looked_at_is_one_change_not_one_per_look() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("state");
        std::fs::write(&blocker, b"").unwrap();
        // A directory that is a file: every stat fails with ENOTDIR.
        let path = blocker.join("automations.json");
        let mut definitions = Definitions::default();
        assert_eq!(
            definitions.reload_if_changed(&path, YEAR),
            Reload::Unreadable
        );
        assert_eq!(
            definitions.reload_if_changed(&path, YEAR),
            Reload::Unchanged
        );
        assert!(!definitions.file_error.is_empty());
    }

    #[test]
    fn one_bad_automation_does_not_stop_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("automations.json");
        let mut bad_schedule = entry("bad-schedule");
        bad_schedule["schedule"] = "61 * * * *".into();
        let mut no_command = entry("no-command");
        no_command["agent"] = "custom".into();
        let mut relative = entry("relative");
        relative["cwd"] = "dev".into();
        let mut too_many_tabs = entry("tabs");
        too_many_tabs["keepTabs"] = 51.into();
        let mut no_id = entry("x");
        no_id.as_object_mut().unwrap().remove("id");
        write(
            &path,
            serde_json::json!({"version": 1, "automations": [
                entry("ok"), bad_schedule, no_command, relative, too_many_tabs, no_id,
                entry("Upper"), entry("twice"), entry("twice"),
            ]}),
        );
        let mut definitions = Definitions::default();
        definitions.reload_if_changed(&path, YEAR);
        let good: Vec<_> = definitions.good.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(good, ["ok"]);
        let invalid: Vec<_> = definitions.invalid.keys().map(String::as_str).collect();
        assert_eq!(
            invalid,
            [
                "#5",
                "Upper",
                "bad-schedule",
                "no-command",
                "relative",
                "tabs",
                "twice"
            ]
        );
        assert!(definitions.invalid["#5"].contains("id"));
        assert!(definitions.invalid["twice"].contains("already uses"));
    }

    #[test]
    fn a_script_makes_the_prompt_optional_and_must_be_one_line() {
        let mut checked = entry("checked");
        checked["prompt"] = "".into();
        checked["script"] = "  test -z \"$(ls)\"  ".into();
        let checked = definition(&checked, YEAR).unwrap();
        assert_eq!(
            (
                checked.script.as_str(),
                checked.prompt.as_str(),
                checked.script_timeout_minutes
            ),
            ("test -z \"$(ls)\"", "", 10)
        );

        let mut two_lines = entry("two-lines");
        two_lines["script"] = "true\nfalse".into();
        assert!(definition(&two_lines, YEAR).unwrap_err().contains("script"));
        let mut nothing_to_do = entry("nothing");
        nothing_to_do["prompt"] = " ".into();
        assert!(
            definition(&nothing_to_do, YEAR)
                .unwrap_err()
                .contains("prompt")
        );
        let mut no_time = entry("no-time");
        no_time["script"] = "true".into();
        no_time["scriptTimeoutMinutes"] = 0.into();
        assert!(
            definition(&no_time, YEAR)
                .unwrap_err()
                .contains("scriptTimeoutMinutes")
        );
        let mut outlasts = entry("outlasts");
        outlasts["script"] = "true".into();
        outlasts["maxRuntimeMinutes"] = 10.into();
        assert!(
            definition(&outlasts, YEAR)
                .unwrap_err()
                .contains("must be more than the check's 10-minute time limit")
        );
    }

    #[test]
    fn history_follows_the_file_but_survives_an_unreadable_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("automations.json");
        let mut broken = entry("broken");
        broken["agent"] = "nope".into();
        write(
            &path,
            serde_json::json!({"version": 1, "automations": [entry("ci"), broken]}),
        );
        let mut definitions = Definitions::default();
        definitions.reload_if_changed(&path, YEAR);
        let mut runs = RunsFile::default();
        runs.automations
            .entry("ci".into())
            .or_default()
            .runs
            .push(run(1, Status::Done));
        runs.automations
            .entry("gone".into())
            .or_default()
            .runs
            .push(run(1, Status::Done));
        runs.automations
            .entry("removed-mid-run".into())
            .or_default()
            .runs
            .push(run(1, Status::Working));
        assert!(runs.sync_definitions(&definitions));
        assert!(!runs.automations.contains_key("gone"));
        assert!(
            runs.automations.contains_key("removed-mid-run"),
            "a run still going keeps its history"
        );
        assert!(
            runs.automations["broken"]
                .definition_error
                .contains("agent")
        );
        assert_eq!(runs.next_number("ci"), 2);
        assert_eq!(runs.next_number("broken"), 1);
        assert!(
            !runs.sync_definitions(&definitions),
            "a second sync changes nothing"
        );
    }

    #[test]
    fn pruning_keeps_the_newest_finished_runs_and_every_unfinished_one() {
        let mut runs = RunsFile::default();
        let history = &mut runs.automations.entry("ci".into()).or_default().runs;
        history.push(run(1, Status::Working));
        for number in 2..=(RUNS_KEPT as u32 + 11) {
            history.push(run(number, Status::Done));
        }
        runs.prune();
        let kept = &runs.automations["ci"].runs;
        assert_eq!(kept.len(), RUNS_KEPT + 1);
        assert_eq!(kept[0].number, 1, "the unfinished run stays");
        assert_eq!(kept[1].number, 12);
    }

    #[test]
    fn a_row_of_passed_checks_keeps_its_newest_record() {
        let mut runs = RunsFile::default();
        let history = &mut runs.automations.entry("ci".into()).or_default().runs;
        for (number, status) in [
            (1, Status::Passed),
            (2, Status::Passed),
            (3, Status::Done),
            (4, Status::Passed),
            (5, Status::Passed),
            (6, Status::Passed),
            (7, Status::Checking),
        ] {
            history.push(run(number, status));
        }
        runs.prune();
        let kept: Vec<u32> = runs.automations["ci"]
            .runs
            .iter()
            .map(|run| run.number)
            .collect();
        assert_eq!(kept, [2, 3, 6, 7]);
    }

    #[test]
    fn runs_round_trip_through_the_private_file() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let mut runs = RunsFile::default();
        runs.automations
            .entry("ci".into())
            .or_default()
            .runs
            .push(run(3, Status::NeedsAttention));
        runs.save(&paths.runs).unwrap();
        assert_eq!(RunsFile::load(&paths.runs).unwrap(), runs);
        let text = std::fs::read_to_string(&paths.runs).unwrap();
        assert!(text.contains("\"needs_attention\"") && text.contains("\"scheduledFor\""));

        std::fs::write(&paths.runs, b"not json").unwrap();
        assert!(RunsFile::load(&paths.runs).is_err());
    }

    #[test]
    fn truncation_respects_char_boundaries() {
        assert_eq!(truncated("héllo", 2), "h");
        assert_eq!(truncated("hello", 10), "hello");
    }
}
