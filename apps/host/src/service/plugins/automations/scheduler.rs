//! The tick: reload the definitions, follow running runs, start the ones that
//! came due, and close old tabs.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use tmux_agent_protocol::v1;

use super::{
    cron::LocalMinute,
    launch::{self, Tmux},
    store::{
        Agent, Definition, Definitions, LAST_MESSAGE_MAX_BYTES, Paths, Reload, Run, RunsFile,
        Status,
    },
    track::{self, CheckStep, Pane, Reply, Tab},
};

/// A gap this long between ticks means the host slept or the helper stalled.
/// The minutes in it are skipped: automations only run while the helper does.
const MAX_TICK_GAP_SECS: i64 = 120;
/// A run this young is left alone: its command may not have started yet, and
/// the shell still in the foreground would read as the command having exited.
const SETTLE_MS: i64 = 5_000;
const ORPHAN_PROMPT_SECS: u64 = 600;
/// How much of a check's output a run keeps, and hands a woken agent.
const CHECK_TAIL_LINES: usize = 40;
const CHECK_TAIL_BYTES: usize = 8 * 1024;
/// How much of a check's log is read to find its tail.
const CHECK_READ_BYTES: u64 = 16 * 1024;

/// Which minutes have started since the last tick.
pub(super) struct Cursor {
    last_minute: i64,
    last_tick_end: i64,
}

impl Cursor {
    /// Starts at the current minute, so nothing that came due before the
    /// helper started ever fires.
    pub(super) fn new(now_secs: i64) -> Self {
        Self {
            last_minute: now_secs.div_euclid(60),
            last_tick_end: now_secs,
        }
    }

    /// The Unix minutes (seconds / 60) that began since the previous tick.
    /// Unix minutes, not local ones: the hour daylight saving time repeats is
    /// two sets of Unix minutes with the same local keys, and the caller's
    /// per-key check fires it once.
    pub(super) fn due(&mut self, now_secs: i64) -> std::ops::Range<i64> {
        let current = now_secs.div_euclid(60);
        let previous = self.last_minute;
        self.last_minute = self.last_minute.max(current);
        if now_secs - self.last_tick_end > MAX_TICK_GAP_SECS {
            return 0..0;
        }
        previous + 1..current + 1
    }

    /// Measured from the end of a tick, so a slow tick is never mistaken for
    /// the host having slept.
    pub(super) fn finish(&mut self, now_secs: i64) {
        self.last_tick_end = now_secs;
    }
}

/// Everything a tick reaches outside its own state, so tests can supply it.
pub(super) struct Env<'a> {
    pub tmux: &'a Tmux,
    pub now_ms: &'a dyn Fn() -> i64,
    pub local: &'a dyn Fn(i64) -> Option<LocalMinute>,
    pub server_identity: &'a dyn Fn() -> String,
    pub agents: &'a dyn Fn(&str) -> Vec<v1::AgentRecord>,
    /// Whether a session created now should carry the embedded Codex marker:
    /// only when it would be what starts the tmux server.
    pub embedded_codex: &'a dyn Fn() -> bool,
    pub send: &'a dyn Fn(&Definition, String) -> Result<(), String>,
    pub replies: &'a dyn Fn() -> Vec<Reply>,
}

pub(super) struct State {
    paths: Paths,
    definitions: Definitions,
    runs: RunsFile,
    pub(super) history_error: Option<String>,
    cursor: Cursor,
}

impl State {
    pub(super) fn new(paths: Paths, now_ms: i64) -> Self {
        let runs = RunsFile::load(&paths.runs);
        if let Ok(history) = &runs {
            remove_orphan_prompts(&paths, history);
        }
        Self {
            definitions: Definitions::default(),
            history_error: runs.as_ref().err().map(|error| {
                format!(
                    "Automations paused. Cannot read {}: {error:#}",
                    paths.runs.display()
                )
            }),
            paths,
            runs: runs.unwrap_or_default(),
            cursor: Cursor::new(now_ms.div_euclid(1000)),
        }
    }

    pub(super) fn paths(&self) -> &Paths {
        &self.paths
    }

    pub(super) fn definitions(&self) -> &Definitions {
        &self.definitions
    }

    pub(super) fn runs(&self, id: &str) -> &[Run] {
        self.runs
            .automations
            .get(id)
            .map_or(&[], |history| history.runs.as_slice())
    }

    pub(super) fn run_count(&self, id: &str) -> u32 {
        self.runs
            .automations
            .get(id)
            .map_or(0, |history| history.run_count)
    }

    pub(super) fn exhausted(&self, definition: &Definition) -> bool {
        definition
            .max_runs
            .is_some_and(|max| self.run_count(&definition.id) >= max)
    }

    pub(super) fn can_clear(&self, definition: &Definition) -> bool {
        self.exhausted(definition)
            && self
                .runs(&definition.id)
                .iter()
                .all(|run| run.status.is_final())
    }

    /// Re-reads `automations.json` if it changed. Returns whether anything a
    /// viewer shows changed, and saves history that did.
    pub(super) fn reload(&mut self, this_year: i32) -> bool {
        if self.history_error.is_some() {
            let Ok(history) = RunsFile::load(&self.paths.runs) else {
                return false;
            };
            self.runs = history;
            self.history_error = None;
        }
        let reload = self
            .definitions
            .reload_if_changed(&self.paths.definitions, this_year);
        let mut dirty = reload == Reload::Loaded && self.runs.sync_definitions(&self.definitions);
        if self.runs.file_error != self.definitions.file_error {
            self.runs.file_error = self.definitions.file_error.clone();
            dirty = true;
        }
        if dirty {
            let _ = self.runs.save(&self.paths.runs);
        }
        dirty || reload != Reload::Unchanged
    }

    /// One tick. Returns whether anything a viewer shows changed.
    pub(super) fn tick(&mut self, env: &Env) -> bool {
        let now_ms = (env.now_ms)();
        let now_secs = now_ms.div_euclid(1000);
        let this_year = (env.local)(now_secs).map_or(1970, |minute| minute.year);
        let changed = self.reload(this_year);

        if self.history_error.is_some() {
            self.cursor = Cursor::new(now_secs);
            return changed;
        }
        let mut dirty = self.follow_runs(env, now_ms);

        let mut due = Vec::new();
        for minute in self.cursor.due(now_secs) {
            let Some(local) = (env.local)(minute * 60) else {
                continue;
            };
            let key = local.key();
            for definition in &self.definitions.good {
                // Per local minute, so the hour daylight saving time repeats
                // runs once.
                let already = self
                    .runs
                    .automations
                    .get(&definition.id)
                    .is_some_and(|history| history.runs.iter().any(|run| run.scheduled_for == key));
                if definition.enabled
                    && definition.schedule.matches(&local)
                    && !already
                    && !self.exhausted(definition)
                {
                    due.push((definition.clone(), key.clone()));
                }
            }
        }
        if !due.is_empty() {
            // Run numbers continue past the open tabs too, so a lost history
            // never repeats a number retention would then sort wrongly.
            let tabs = track::observe(env.tmux).unwrap_or_default();
            let mut started = BTreeSet::new();
            for (definition, key) in due {
                let highest_tab = tabs
                    .iter()
                    .filter(|pane| pane.automation_id == definition.id)
                    .filter_map(|pane| pane.run_number)
                    .max()
                    .unwrap_or(0);
                // Several minutes may be due in this tick.
                if self.exhausted(&definition) {
                    continue;
                }
                self.start_run(env, &definition, key, highest_tab, now_ms, true);
                if definition.agent != Agent::Existing || !definition.script.is_empty() {
                    started.insert(definition.id.clone());
                }
            }
            if !started.is_empty() {
                self.close_old_tabs(env, &started, now_ms);
            }
            dirty = true;
        }

        if dirty {
            self.runs.prune();
            let _ = self.runs.save(&self.paths.runs);
        }
        // Every tick, not only at start: a check that outlived its run (one
        // that ignored Ctrl-C) writes its status after its files were removed.
        remove_orphan_prompts(&self.paths, &self.runs);
        self.cursor.finish((env.now_ms)().div_euclid(1000));
        changed || dirty
    }

    /// Starts a run of `id` now, whether or not an earlier one is still
    /// working. Its `scheduledFor` is empty, so it never stands in for a
    /// scheduled minute.
    pub(super) fn run_now(&mut self, env: &Env, id: &str) -> Result<(), String> {
        if let Some(error) = &self.history_error {
            return Err(error.clone());
        }
        let Some(definition) = self
            .definitions
            .good
            .iter()
            .find(|definition| definition.id == id)
            .cloned()
        else {
            return Err(format!("no runnable automation {id:?}"));
        };
        if self.exhausted(&definition) {
            return Err("This automation has reached its maximum runs.".into());
        }
        let now_ms = (env.now_ms)();
        let highest_tab = track::observe(env.tmux)
            .unwrap_or_default()
            .iter()
            .filter(|pane| pane.automation_id == id)
            .filter_map(|pane| pane.run_number)
            .max()
            .unwrap_or(0);
        self.start_run(env, &definition, String::new(), highest_tab, now_ms, false);
        if definition.agent != Agent::Existing || !definition.script.is_empty() {
            self.close_old_tabs(env, &BTreeSet::from([id.to_owned()]), now_ms);
        }
        self.runs.prune();
        let _ = self.runs.save(&self.paths.runs);
        match self.runs(id).iter().max_by_key(|run| run.number) {
            Some(run) if run.status == Status::Failed => Err(run.error.clone()),
            _ => Ok(()),
        }
    }

    /// Updates every unfinished run from its pane, and files final messages.
    /// No tmux fork happens when nothing is unfinished.
    fn follow_runs(&mut self, env: &Env, now_ms: i64) -> bool {
        let mut changed = false;
        let unfinished = self
            .runs
            .automations
            .values()
            .flat_map(|history| &history.runs)
            .any(|run| !run.status.is_final());
        let observed = if unfinished {
            track::observe(env.tmux).map(|panes| (panes, (env.server_identity)()))
        } else {
            None
        };
        // Panes without a server identity mean tmux answered one question and
        // not the other; nothing can be told about the runs this time.
        if let Some((panes, identity)) =
            observed.filter(|(panes, identity)| panes.is_empty() || identity != "tmux:none")
        {
            let agents = (env.agents)(&identity);
            let (paths, definitions) = (&self.paths, &self.definitions.good);
            for (id, history) in &mut self.runs.automations {
                for run in &mut history.runs {
                    if run.status.is_final() || now_ms - run.started_at < SETTLE_MS {
                        continue;
                    }
                    // Launched while tmux would not say which server it was.
                    if run.server_identity == "tmux:none" {
                        run.server_identity.clone_from(&identity);
                    }
                    let pane = panes.iter().find(|pane| pane.pane_id == run.pane_id);
                    if run.status == Status::Checking {
                        let definition = definitions.iter().find(|definition| &definition.id == id);
                        let pane = pane.filter(|_| run.server_identity == identity);
                        changed |= follow_check(env, paths, id, definition, run, pane, now_ms);
                        continue;
                    }
                    let agent = agents
                        .iter()
                        .filter(|agent| {
                            agent
                                .route
                                .as_ref()
                                .is_some_and(|route| route.pane_id == run.pane_id)
                        })
                        .max_by_key(|agent| agent.updated_at_unix_millis);
                    let next = track::next_status(
                        run,
                        pane,
                        agent,
                        run.server_identity == identity,
                        track::shell_in_foreground,
                    );
                    if next != run.status {
                        run.status = next;
                        if next.is_final() {
                            run.finished_at = now_ms;
                            // The command read them long ago.
                            remove_run_files(paths, id, run.number);
                        }
                        changed = true;
                    }
                }
            }
        }
        let replies = (env.replies)();
        if !replies.is_empty() {
            changed |= track::file_replies(&replies, self.all_runs_mut());
        }
        changed
    }

    fn all_runs_mut(&mut self) -> impl Iterator<Item = &mut Run> {
        self.runs
            .automations
            .values_mut()
            .flat_map(|history| history.runs.iter_mut())
    }

    /// Starts one run, or records why it did not start.
    fn start_run(
        &mut self,
        env: &Env,
        definition: &Definition,
        scheduled_for: String,
        highest_tab: u32,
        now_ms: i64,
        check_overlap: bool,
    ) {
        let number = self.runs.next_number(&definition.id).max(highest_tab + 1);
        let history = self
            .runs
            .automations
            .entry(definition.id.clone())
            .or_default();
        let mut run = Run {
            number,
            scheduled_for,
            started_at: now_ms,
            finished_at: 0,
            status: Status::Launched,
            session_id: String::new(),
            window_id: String::new(),
            pane_id: String::new(),
            server_identity: String::new(),
            last_message: String::new(),
            error: String::new(),
            check: String::new(),
            interrupted_at: 0,
            target: definition.target(),
        };
        if let Some(active) = history
            .runs
            .iter()
            .filter(|_| check_overlap)
            .filter(|run| track::is_active(run, now_ms, definition.max_runtime_minutes))
            .max_by_key(|run| run.number)
        {
            run.status = Status::Skipped;
            run.finished_at = now_ms;
            run.error = format!("#{} was still working", active.number);
            // One record stands for a row of skips behind the same run, so a
            // long run does not use up numbers or crowd the history.
            match history.runs.iter_mut().max_by_key(|run| run.number) {
                Some(latest) if latest.status == Status::Skipped => {
                    run.number = latest.number;
                    *latest = run;
                }
                _ => history.runs.push(run),
            }
            return;
        }
        history.run_count = history.run_count.saturating_add(1);
        // Reserve limited attempts before launch. If the daemon stops before
        // the outcome lands, leave a visible record and never replay the run.
        if definition.max_runs.is_some() {
            history.runs.push(Run {
                status: Status::Failed,
                error: "Interrupted during launch. Outcome unknown.".into(),
                finished_at: now_ms,
                ..run.clone()
            });
            let saved = self.runs.save(&self.paths.runs);
            let reserved = &mut self.runs.automations.get_mut(&definition.id).unwrap().runs;
            if let Err(error) = saved {
                reserved.last_mut().unwrap().error =
                    format!("Could not save the run count: {error:#}");
                return;
            }
            reserved.pop();
        }
        let history = self.runs.automations.get_mut(&definition.id).unwrap();
        if definition.agent == Agent::Existing && definition.script.is_empty() {
            send_message(env, definition, &mut run, definition.prompt.clone());
            history.runs.push(run);
            return;
        }
        let embedded_codex = (env.embedded_codex)();
        let paths = &self.paths;
        let (id, script) = (definition.id.as_str(), definition.script.as_str());
        let line = if script.is_empty() {
            let prompt_file = paths.prompt(id, number);
            write_private(&paths.prompts, &prompt_file, &definition.prompt)
                .and_then(|()| launch::command_line(definition, &prompt_file))
        } else {
            // The agent starts only if the check fails; see `follow_check`.
            run.status = Status::Checking;
            let (cmd, wrapper) = (
                paths.check(id, number, "cmd"),
                paths.check(id, number, "sh"),
            );
            write_private(&paths.checks, &cmd, &format!("{script}\n"))
                .and_then(|()| {
                    launch::check_wrapper(
                        &cmd,
                        &paths.check(id, number, "log"),
                        &paths.check(id, number, "exit"),
                    )
                })
                .and_then(|text| write_private(&paths.checks, &wrapper, &text))
                .and_then(|()| launch::check_line(&wrapper))
        };
        let launched = line
            .and_then(|line| launch::launch(env.tmux, definition, number, &line, embedded_codex));
        match launched {
            Ok(launched) => {
                // From when the command was typed, so a slow tick never cuts
                // into the settle time.
                run.started_at = (env.now_ms)();
                run.session_id = launched.session_id;
                run.window_id = launched.window_id;
                run.pane_id = launched.pane_id;
                run.server_identity = (env.server_identity)();
            }
            Err(error) => {
                run.status = Status::Failed;
                run.finished_at = now_ms;
                run.error = format!("{error:#}");
                remove_run_files(paths, id, number);
            }
        }
        history.runs.push(run);
    }

    /// Closes each started automation's tabs beyond its newest `keepTabs`.
    fn close_old_tabs(&mut self, env: &Env, started: &BTreeSet<String>, now_ms: i64) {
        let Some(panes) = track::observe(env.tmux) else {
            return;
        };
        // Without the server's identity no agent can be told busy.
        let identity = (env.server_identity)();
        if identity == "tmux:none" {
            return;
        }
        let agents = (env.agents)(&identity);
        let busy = |pane_id: &str| {
            agents.iter().any(|agent| {
                agent
                    .route
                    .as_ref()
                    .is_some_and(|route| route.pane_id == pane_id)
                    && track::agent_busy(agent)
            })
        };
        for id in started {
            let (Some(definition), Some(history)) = (
                self.definitions
                    .good
                    .iter()
                    .find(|definition| &definition.id == id),
                self.runs.automations.get(id),
            ) else {
                continue;
            };
            let mut tabs: BTreeMap<String, Tab> = BTreeMap::new();
            for pane in panes
                .iter()
                .filter(|pane| &pane.automation_id == id && pane.untouched)
            {
                let Some(run_number) = pane.run_number else {
                    continue;
                };
                let tab = tabs.entry(pane.window_id.clone()).or_insert(Tab {
                    window_id: pane.window_id.clone(),
                    run_number,
                    busy: false,
                });
                tab.busy |= busy(&pane.pane_id)
                    || pane.chat.as_ref().is_some_and(|chat| {
                        self.definitions.good.iter().any(|target| {
                            target.agent == Agent::Existing
                                && target.adapter_id == chat.adapter_id
                                && target.native_session_id == chat.native_session_id
                        })
                    });
            }
            let tabs: Vec<Tab> = tabs.into_values().collect();
            for window_id in track::windows_to_close(
                &history.runs,
                &tabs,
                definition.keep_tabs,
                now_ms,
                definition.max_runtime_minutes,
            ) {
                if let Ok(mut kill) = (env.tmux)() {
                    let _ = kill.args(["kill-window", "-t", &window_id]).output();
                }
            }
        }
    }
}

fn send_message(env: &Env, definition: &Definition, run: &mut Run, prompt: String) {
    run.status = match (env.send)(definition, prompt) {
        Ok(()) => Status::Sent,
        Err(message) => {
            run.error = message;
            Status::Failed
        }
    };
    run.finished_at = (env.now_ms)();
}

/// Follows a run whose script is running. A check that passes ends the run;
/// one that fails, or runs past its timeout, starts the agent in the same tab
/// with a note about the check after the prompt. Without a prompt, a failed
/// check ends the run as failed. Returns whether the run changed.
fn follow_check(
    env: &Env,
    paths: &Paths,
    id: &str,
    definition: Option<&Definition>,
    run: &mut Run,
    pane: Option<&Pane>,
    now_ms: i64,
) -> bool {
    let finish = |run: &mut Run, status| {
        run.status = status;
        run.finished_at = now_ms;
        remove_run_files(paths, id, run.number);
    };
    let Some(pane) = pane else {
        finish(run, Status::Closed);
        return true;
    };
    // A checked message consumes its script file before sending. If the
    // daemon stopped before saving the result, never send the same ping twice.
    let script_file = paths.check(id, run.number, "cmd");
    if run.target.is_some() && !script_file.exists() {
        run.error = "Check state lost. Delivery unknown, message not retried.".into();
        finish(run, Status::Failed);
        return true;
    }
    // The shell first: once it is back the wrapper has exited, so the status
    // and the log read after it are final.
    let shell_back = track::shell_in_foreground(pane.pane_pid);
    let exit = std::fs::read_to_string(paths.check(id, run.number, "exit"))
        .ok()
        .and_then(|text| text.trim().parse().ok());
    let timeout = definition.map_or(10, |definition| definition.script_timeout_minutes);
    let log_path = paths.check(id, run.number, "log");
    let step = track::check_step(run, exit, log_path.exists(), shell_back, now_ms, timeout);
    let status = match step {
        CheckStep::Wait => return false,
        // A check that finished since the status was read is left to end
        // on the next tick rather than be reported as timed out.
        CheckStep::Interrupt if paths.check(id, run.number, "exit").exists() => return false,
        CheckStep::Interrupt => {
            // Not delivered: try again next tick.
            if launch::interrupt(env.tmux, &pane.pane_id).is_err() {
                return false;
            }
            run.check = format!("timed out after {timeout} min");
            run.interrupted_at = now_ms;
            return true;
        }
        CheckStep::Stuck => {
            run.error = "the check kept running after Ctrl-C".into();
            finish(run, Status::Failed);
            return true;
        }
        CheckStep::Vanished => {
            run.check = "stopped before it reported a status".into();
            -1
        }
        CheckStep::Ended(status) => status,
    };
    let tail = tail(&String::from_utf8_lossy(&read_end(
        &log_path,
        CHECK_READ_BYTES,
    )));
    if status == 0 && run.check.is_empty() {
        run.last_message = ending(&tail, LAST_MESSAGE_MAX_BYTES).to_owned();
        finish(run, Status::Passed);
        return true;
    }
    if run.check.is_empty() {
        run.check = format!("exited {status}");
    }
    let Some(definition) = definition.filter(|definition| !definition.prompt.is_empty()) else {
        run.error = format!("the check {}", run.check);
        run.last_message = ending(&tail, LAST_MESSAGE_MAX_BYTES).to_owned();
        finish(run, Status::Failed);
        return true;
    };
    if run.target != definition.target() {
        run.error = "The target changed while the check was running.".into();
        finish(run, Status::Failed);
        return true;
    }
    // An existing chat gets the tail inline. Its check log is removed as
    // soon as the chat accepts the message.
    let log = if definition.agent == Agent::Existing {
        String::new()
    } else {
        format!(" Its whole output is in {}.", log_path.display())
    };
    let prompt = format!(
        "{}{}`{}`, {}.{log} It ended:\n\n```\n{tail}\n```\n",
        definition.prompt,
        crate::service::chat::CHECK_CONTEXT,
        definition.script,
        run.check,
    );
    if definition.agent == Agent::Existing {
        if let Err(error) = std::fs::remove_file(script_file) {
            run.error = format!("Could not record message delivery attempt: {error}");
            finish(run, Status::Failed);
            return true;
        }
        send_message(env, definition, run, prompt);
        remove_run_files(paths, id, run.number);
        return true;
    }
    let prompt_file = paths.prompt(id, run.number);
    let woken = write_private(&paths.prompts, &prompt_file, &prompt)
        .and_then(|()| launch::command_line(definition, &prompt_file))
        .and_then(|line| launch::type_line(env.tmux, &pane.pane_id, &line));
    match woken {
        Ok(()) => {
            run.status = Status::Launched;
            // The agent's own start, for the settle time and its hooks.
            run.started_at = (env.now_ms)();
        }
        Err(error) => {
            run.error = format!("{error:#}");
            finish(run, Status::Failed);
        }
    }
    true
}

/// The end of a check's output: its last lines, at most `CHECK_TAIL_BYTES`,
/// without trailing blank lines. Bounded in bytes too, so a prompt with the
/// tail added stays well inside one command-line argument.
fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    let joined = lines[lines.len().saturating_sub(CHECK_TAIL_LINES)..].join("\n");
    ending(&joined, CHECK_TAIL_BYTES).to_owned()
}

/// The last `max` bytes of a file, or nothing when it cannot be read.
fn read_end(path: &Path, max: u64) -> Vec<u8> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut bytes = Vec::new();
    if let Ok(mut file) = std::fs::File::open(path) {
        let length = file.metadata().map_or(0, |metadata| metadata.len());
        if file
            .seek(SeekFrom::Start(length.saturating_sub(max)))
            .is_ok()
        {
            let _ = file.read_to_end(&mut bytes);
        }
    }
    bytes
}

/// The longest suffix of `text` within `max` bytes, cut on a char boundary.
fn ending(text: &str, max: usize) -> &str {
    let mut start = text.len().saturating_sub(max);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

fn remove_run_files(paths: &Paths, id: &str, number: u32) {
    for file in paths.run_files(id, number) {
        let _ = std::fs::remove_file(file);
    }
}

fn write_private(directory: &Path, file: &Path, contents: &str) -> anyhow::Result<()> {
    use std::{io::Write as _, os::unix::fs::OpenOptionsExt as _};
    crate::paths::prepare_runtime_dir(directory)?;
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(file)?;
    output.write_all(contents.as_bytes())?;
    Ok(())
}

/// Prompt and check files are kept only while their run is unfinished; the
/// rest are leftovers. A recent one may belong to a run a helper being
/// replaced is still starting, so only files older than ten minutes go.
/// Runs at start and on every tick.
fn remove_orphan_prompts(paths: &Paths, runs: &RunsFile) {
    let wanted: BTreeSet<_> = runs
        .automations
        .iter()
        .flat_map(|(id, history)| {
            history
                .runs
                .iter()
                .filter(|run| !run.status.is_final())
                .flat_map(move |run| paths.run_files(id, run.number))
        })
        .collect();
    let old = |entry: &std::fs::DirEntry| {
        entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|modified| {
                modified
                    .elapsed()
                    .is_ok_and(|age| age.as_secs() > ORPHAN_PROMPT_SECS)
            })
    };
    let entries = [&paths.prompts, &paths.checks]
        .into_iter()
        .filter_map(|directory| std::fs::read_dir(directory).ok())
        .flatten()
        .flatten();
    for entry in entries {
        if !wanted.contains(&entry.path()) && old(&entry) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests;
