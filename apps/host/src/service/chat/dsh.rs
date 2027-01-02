//! The DeepSeek Harness chat: `dsh --profile acp` speaking ACP v1 on its own
//! stdin and stdout, which `chat-pipe` carries to the pane's socket, one
//! JSON-RPC 2.0 message per line.
//!
//! The host asks (`session/new`, `session/resume`, `session/list`,
//! `session/prompt`, `session/cancel`, `session/set_config_option`), the server
//! tells (`session/update`), and now and then asks back
//! (`session/request_permission`).
//!
//! dsh's ACP profile is automation-only: it has no `session/load` replay, no
//! forks, no steering and no elicitation. muxflow injects a small Cordis
//! plugin into the ACP process with `--patch`; it writes the session's
//! committed events to the runtime directory and reports lifecycle edges. A
//! resumed conversation reads that snapshot back as its timeline.

use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tmux_agent_protocol::v1::{
    self, ChatConnection as Connection, ChatItemKind as Kind, ChatToolKind as ToolKind,
    ChatToolStatus as Status, ChatTurnState as Turn,
};

use super::{
    attach::Attached,
    convert::{Arguments, Takes},
    items,
    pane::{self, Tag},
    provider::{
        Change, ChatError, ChatProvider, ChatSession, ChatSink, Launch, PaneCommand, Resume,
        SessionCommand,
    },
    session::{Dialect, Framing, Out, Session},
};

pub(super) const ADAPTER_ID: &str = "dsh";
/// User messages waiting for the session to be ready for them.
const MAX_HELD: usize = 32;
/// The plugin muxflow injects into the dsh ACP process.
const DSH_PLUGIN: &str = include_str!("dsh_plugin.mjs");
/// How long a resumed chat waits for the plugin's history snapshot.
const HISTORY_WAIT: Duration = Duration::from_secs(2);
const HISTORY_POLL: Duration = Duration::from_millis(50);
/// The largest history snapshot the host will read.
const MAX_HISTORY_BYTES: u64 = 64 * 1024 * 1024;
/// The directory the plugin writes history snapshots into, beside the chat
/// sockets under the host's runtime directory.
fn history_dir(socket: &Path) -> PathBuf {
    socket
        .parent()
        .and_then(Path::parent)
        .map(|runtime| runtime.join("dsh-history"))
        .unwrap_or_else(|| crate::paths::runtime_dir().join("dsh-history"))
}

/// Writes the managed plugin and the `--patch` overlay that inserts it, and
/// answers the overlay's path. `None` when the runtime directory cannot be
/// written, in which case the pane still starts without the plugin.
fn install_plugin(socket: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    let runtime = socket.parent().and_then(Path::parent)?;
    let directory = runtime.join("dsh");
    fs::create_dir_all(&directory).ok()?;
    let _ = fs::set_permissions(&directory, fs::Permissions::from_mode(0o700));
    let helper = std::env::current_exe().ok()?;
    let history = history_dir(socket);
    let helper_json = serde_json::to_string(&helper.to_string_lossy()).ok()?;
    let history_json = serde_json::to_string(&history.to_string_lossy()).ok()?;
    let plugin = DSH_PLUGIN
        .replace("__MUXFLOW_HELPER__", &helper_json)
        .replace("__MUXFLOW_HISTORY_DIR__", &history_json)
        .replace(
            "__MUXFLOW_MANAGED_OWNER__",
            crate::service::agents::adapters::MANAGED_OWNER,
        )
        .replace(
            "__MUXFLOW_MANAGED_VERSION__",
            &crate::service::agents::adapters::MANAGED_VERSION.to_string(),
        );
    let plugin_path = directory.join("muxflow-agent-status.mjs");
    let overlay_path = directory.join("muxflow-patch.yml");
    let quoted = serde_json::to_string(&plugin_path.to_string_lossy()).ok()?;
    let overlay = format!("- insert:\n    - id: muxflow-dsh-agent-status\n      name: {quoted}\n");
    for (path, content) in [(&plugin_path, plugin), (&overlay_path, overlay)] {
        let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
        fs::write(&temporary, content).ok()?;
        let _ = fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600));
        fs::rename(&temporary, path).ok()?;
    }
    Some(overlay_path)
}

/// The launcher flags this reads. Anything else makes the command line
/// unreadable, and its pane stays a terminal.
const OPTIONS: &[(&[&str], Takes)] = &[
    (&["--profile"], Takes::One),
    (&["--from-default-profile"], Takes::One),
    (&["--patch"], Takes::One),
    (&["--dump-config"], Takes::Nothing),
    (&["--dump-config-schema"], Takes::Nothing),
    (&["--dump-default-config"], Takes::Nothing),
    (&["-V", "--version"], Takes::Nothing),
    (&["-h", "--help"], Takes::Nothing),
];

pub(super) struct DshProvider;

impl ChatProvider for DshProvider {
    fn adapter_id(&self) -> &'static str {
        ADAPTER_ID
    }

    fn capabilities(&self) -> v1::ChatCapabilities {
        v1::ChatCapabilities {
            // No session/load or rewind: a conversation only goes forward.
            rewind: false,
            // ACP has no steering request; a follow-up waits for the turn.
            send_mid_turn: false,
            // The session's config options name the model and reasoning effort.
            model: true,
            effort: true,
            speed: false,
            // No settable permission option; approvals arrive at run time as
            // `session/request_permission`, which the chat shows as a card.
            permission: false,
            // ACP exposes no fork.
            fork: false,
            // The automation profile carries no elicitation.
            questions: false,
            attachments: true,
        }
    }

    fn load_history(&self, _pane_id: &str) -> Vec<v1::ChatItem> {
        Vec::new()
    }

    fn connect(&self, _pane_id: &str, sink: ChatSink) -> Box<dyn ChatSession> {
        Box::new(Session::start(ADAPTER_ID, Dsh::default(), sink))
    }

    fn launch(&self, arguments: &[String], resumed: Option<&str>) -> Option<Launch> {
        let read = Arguments::read(arguments, OPTIONS)?;
        if read.has("--help")
            || read.has("-h")
            || read.has("--version")
            || read.has("-V")
            || read.has("--dump-config")
            || read.has("--dump-config-schema")
            || read.has("--dump-default-config")
            || read.has("--from-default-profile")
        {
            return None;
        }
        let profile = match read.value("--profile") {
            Some(profile) => {
                if !read.positional.is_empty() {
                    return None;
                }
                profile
            }
            None => match read.positional.as_slice() {
                [profile] => profile.as_str(),
                _ => return None,
            },
        };
        if profile != "acp" {
            return None;
        }
        let mut passthrough = Vec::new();
        for patch in read.values("--patch") {
            passthrough.push("--patch".to_owned());
            passthrough.push(patch.clone());
        }
        let resume = resumed
            .filter(|id| !id.is_empty())
            .map(|id| Resume::Session {
                id: id.to_owned(),
                fork: false,
            })
            .unwrap_or_default();
        Some(Launch {
            passthrough,
            resume,
            ..Default::default()
        })
    }

    fn pane_command(&self, launch: &Launch, socket: &std::path::Path) -> Option<PaneCommand> {
        let mut argv = launch.program.clone();
        argv.extend(["--profile".to_owned(), "acp".to_owned()]);
        argv.extend(launch.passthrough.iter().cloned());
        if let Some(overlay) = install_plugin(socket) {
            argv.extend(["--patch".to_owned(), overlay.to_string_lossy().into_owned()]);
        }
        Some(PaneCommand {
            argv,
            piped: true,
            // The session is opened over the link; the pane notes its id when
            // the agent has one.
            session: String::new(),
        })
    }

    fn terminal_options(&self, _options: &v1::ChatOptions) -> Vec<String> {
        // The ACP profile takes no model or effort flag.
        Vec::new()
    }
}

/// A message held for the session that is not ready for it yet.
#[derive(Clone)]
struct Held {
    text: String,
    item_id: String,
    attachments: Vec<Attached>,
}

impl Held {
    fn item(&self, queued: bool) -> v1::ChatItem {
        let mut item = items::text(self.item_id.clone(), Kind::User, self.text.clone());
        item.attachments = self.attachments.iter().map(Attached::wire).collect();
        item.at_unix_millis = super::now_unix_millis();
        item.queued = queued;
        item
    }
}

/// A request of the host's, waiting for its answer.
enum Asked {
    Initialize,
    /// `session/new`, `session/resume` or `session/list`.
    Session,
    /// The newest session of the folder, to resume.
    Latest,
    /// `session/prompt`: its answer ends the turn.
    Prompt,
    /// `session/set_config_option`.
    ConfigOption(ConfigField),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConfigField {
    Model,
    Effort,
}

impl ConfigField {
    fn id(self) -> &'static str {
        match self {
            ConfigField::Model => "model",
            ConfigField::Effort => "reasoning_effort",
        }
    }

    fn value(self, options: &v1::ChatOptions) -> &str {
        match self {
            ConfigField::Model => &options.model,
            ConfigField::Effort => &options.effort,
        }
    }
}

/// A model or effort change the user asked for, applied one config option at a
/// time because each answer carries the complete resulting state.
struct Setting {
    wanted: v1::ChatOptions,
    before: v1::ChatOptions,
    queue: VecDeque<ConfigField>,
    current: ConfigField,
}

/// A request of the server's, waiting for the user.
struct Pending {
    id: Value,
    params: Value,
}

#[derive(Default)]
pub(super) struct Dsh {
    launch: Launch,
    cwd: String,
    /// The ACP session the chat speaks on.
    session: String,
    ready: bool,
    noted: bool,
    ended: bool,
    asked: BTreeMap<String, Asked>,
    held: VecDeque<Held>,
    /// The prompt is running, including while it waits for permission.
    turn: bool,
    /// This turn was already running when the link reconnected.
    recovered: bool,
    /// The link reconnected to the same live ACP session, which stays open.
    reconnected: bool,
    /// The session being opened is a resume rather than a fresh one.
    resuming: bool,
    stop_wanted: bool,
    state: v1::ChatState,
    pending: VecDeque<Pending>,
    models: Vec<v1::ChatModel>,
    efforts: Vec<String>,
    setting: Option<Setting>,
    /// Where the injected plugin writes history snapshots.
    history_dir: PathBuf,
    /// A history snapshot is being read; hold prompts until it lands.
    history_pending: bool,
    /// Tools still running and text still streaming, by item id.
    open: BTreeMap<String, v1::ChatItem>,
    next_item: u64,
}

pub(super) enum Job {
    /// Note the session's id on the pane, for the daemon that comes next.
    Tag { pane_id: String, session: String },
    /// Read the session's history snapshot the injected plugin wrote.
    History { session: String, dir: PathBuf },
}

pub(super) enum Done {
    Tagged,
    History {
        session: String,
        items: Vec<v1::ChatItem>,
        complete: bool,
    },
}

impl Dialect for Dsh {
    const FRAMING: Framing = Framing::Lines;
    type Job = Job;
    type Done = Done;

    fn run(job: Job) -> Done {
        match job {
            Job::Tag { pane_id, session } => {
                let _ = pane::set(&pane_id, &[(pane::SESSION, &session)]);
                Done::Tagged
            }
            Job::History { session, dir } => {
                let (items, complete) = read_history(&dir, &session);
                Done::History {
                    session,
                    items,
                    complete,
                }
            }
        }
    }

    fn done(&mut self, done: Done, out: &mut Out<Job>) {
        if let Done::History {
            session,
            items,
            complete,
        } = done
        {
            if self.session != session {
                return;
            }
            self.history_pending = false;
            if !items.is_empty() {
                out.reset(items, complete);
            }
            self.state.history_complete = complete;
            self.publish_state(out);
            self.advance(out);
        }
    }

    fn connected(&mut self, tag: &Tag, out: &mut Out<Job>) -> Option<Job> {
        if self.ended {
            return None;
        }
        self.launch = tag.launch.clone();
        self.cwd.clone_from(&tag.cwd);
        self.history_dir = history_dir(&tag.socket);
        // A link can drop without restarting either endpoint. The pipe keeps
        // the same ACP process and its session stays active; resuming it would
        // be refused as already active, so reuse it.
        let same_session = !self.session.is_empty() && self.session == tag.session;
        self.reconnected = same_session;
        self.resuming = false;
        if same_session {
            self.asked.retain(|_, asked| matches!(asked, Asked::Prompt));
        } else {
            self.asked.clear();
            self.pending.clear();
            self.turn = false;
            self.recovered = false;
        }
        self.session.clone_from(&tag.session);
        self.noted = !self.session.is_empty();
        self.ready = false;
        self.stop_wanted = false;
        self.setting = None;
        self.history_pending = false;
        self.state.history_complete = false;
        self.state.connection = Connection::Connecting.into();
        self.state.native_session_id.clone_from(&self.session);
        self.publish_state(out);
        self.request(
            "initialize",
            json!({"protocolVersion": 1, "clientCapabilities": {}}),
            Asked::Initialize,
            out,
        );
        None
    }

    fn message(&mut self, message: &str, out: &mut Out<Job>) {
        let Ok(payload) = serde_json::from_str::<Value>(message) else {
            return;
        };
        let method = payload.get("method").and_then(Value::as_str);
        match (method, payload.get("id")) {
            (Some(method), Some(id)) if id.is_number() || id.is_string() => {
                self.asked_by_server(
                    method,
                    id.clone(),
                    payload.get("params").cloned().unwrap_or(Value::Null),
                    out,
                );
            }
            (Some(method), None) => {
                self.notification(
                    method,
                    payload.get("params").cloned().unwrap_or(Value::Null),
                    out,
                );
            }
            (None, Some(_)) => self.answered(&payload, out),
            _ => {}
        }
    }

    fn command(&mut self, command: SessionCommand, out: &mut Out<Job>) -> Result<(), ChatError> {
        if self.ended {
            return Err(ChatError::new("chat_unavailable", "The agent has exited."));
        }
        if !self.ready
            && matches!(
                command,
                SessionCommand::Interrupt | SessionCommand::Answer { .. }
            )
        {
            return Err(ChatError::new(
                "chat_not_ready",
                "The chat is still connecting. Try again.",
            ));
        }
        match command {
            SessionCommand::Send {
                text,
                item_id,
                attachments,
            } => self.send(text, item_id, attachments, out),
            SessionCommand::Interrupt => {
                if !self.turn {
                    return Err(ChatError::new(
                        "chat_turn_busy",
                        "There is no turn running to stop.",
                    ));
                }
                self.stop_wanted = true;
                self.notify("session/cancel", json!({"sessionId": self.session}), out);
                self.cancel_pending(out);
                Ok(())
            }
            SessionCommand::SendNow => Err(ChatError::new(
                "chat_turn_busy",
                "DeepSeek Harness can take follow-ups only after its current turn finishes.",
            )),
            SessionCommand::Answer { request_id, answer } => self.answer(request_id, answer, out),
            SessionCommand::Rewind { .. } => Err(ChatError::new(
                "chat_item_not_rewindable",
                "DeepSeek Harness conversations only go forward.",
            )),
            SessionCommand::SetOptions(options) => self.set_options(options, out),
            SessionCommand::StopTask { task_id } => Err(ChatError::new(
                "chat_task_not_stoppable",
                format!("The subagent {task_id} cannot be stopped from here."),
            )),
            SessionCommand::Rename { item_id, name } => {
                out.publish(Change::Item(super::naming::notice(item_id, &name)));
                out.name(&name);
                Ok(())
            }
        }
    }

    fn disconnected(&mut self, out: &mut Out<Job>) {
        if self.ended {
            return;
        }
        self.ready = false;
        self.state.history_complete = false;
        self.state.connection = Connection::Connecting.into();
        self.publish_state(out);
    }

    fn ended(&mut self, failure: &str, out: &mut Out<Job>) {
        if self.ended {
            return;
        }
        self.ended = true;
        self.ready = false;
        self.turn = false;
        self.pending.clear();
        self.setting = None;
        self.finalize_open(out);
        let queued = self.held.len();
        super::session::end_state(&mut self.state, failure, queued);
        self.publish_state(out);
    }
}

impl Dsh {
    fn request(&mut self, method: &str, params: Value, asked: Asked, out: &mut Out<Job>) {
        let id = format!("{method}:{}", uuid::Uuid::new_v4());
        self.asked.insert(id.clone(), asked);
        out.send(
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string(),
        );
    }

    fn notify(&mut self, method: &str, params: Value, out: &mut Out<Job>) {
        out.send(json!({"jsonrpc": "2.0", "method": method, "params": params}).to_string());
    }

    /// One of the host's requests was answered.
    fn answered(&mut self, payload: &Value, out: &mut Out<Job>) {
        let Some(id) = payload.get("id").and_then(Value::as_str) else {
            return;
        };
        let asked = match self.asked.remove(id) {
            Some(asked) => asked,
            None if self.recovered && id.starts_with("session/prompt:") => Asked::Prompt,
            None => return,
        };
        if let Some(error) = payload.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("the request failed");
            match asked {
                Asked::Initialize => self.ended(message, out),
                Asked::Session => {
                    // The process kept the session active across a daemon
                    // restart: reuse it rather than failing the chat.
                    if !self.session.is_empty() && message.contains("already active") {
                        self.session_opened(json!({"sessionId": self.session}), out, true);
                    } else {
                        self.notice(out, "The conversation could not be opened.");
                        self.ended(message, out);
                    }
                }
                Asked::Latest => {
                    self.notice(out, "The conversation could not be opened.");
                    self.ended(message, out);
                }
                Asked::Prompt => self.finish_turn(Some(message), out),
                Asked::ConfigOption(_) => self.setting_refused(message, out),
            }
            return;
        }
        let result = payload.get("result").cloned().unwrap_or(Value::Null);
        match asked {
            Asked::Initialize => {
                self.notify("initialized", json!({}), out);
                self.open_session(out);
            }
            Asked::Session => self.session_opened(result, out, self.resuming),
            Asked::Latest => self.latest_opened(result, out),
            Asked::Prompt => {
                let interrupted = result["stopReason"] == "cancelled";
                self.finish_turn(interrupted.then_some("Interrupted"), out);
            }
            Asked::ConfigOption(field) => self.config_set(field, result, out),
        }
    }

    /// The conversation to open: the one the launch names, else the one the
    /// pane already carries, else a new one.
    fn open_session(&mut self, out: &mut Out<Job>) {
        // A link that dropped without restarting the process still has its
        // session open on the server. There is no `session/load` to replay it,
        // and `session/resume` refuses an active session, so keep it.
        if self.reconnected {
            self.reconnected = false;
            self.ready = true;
            self.state.history_complete = true;
            self.state.connection = Connection::Ready.into();
            self.publish_state(out);
            self.advance(out);
            return;
        }
        let to_resume = match &self.launch.resume {
            Resume::Session { id, .. } if !id.is_empty() => Some(id.clone()),
            Resume::Latest => {
                self.request("session/list", json!({"cwd": self.cwd}), Asked::Latest, out);
                return;
            }
            _ if !self.session.is_empty() => Some(self.session.clone()),
            _ => None,
        };
        match to_resume {
            Some(id) => self.resume_session(id, out),
            None => self.new_session(out),
        }
    }

    fn new_session(&mut self, out: &mut Out<Job>) {
        self.resuming = false;
        self.request(
            "session/new",
            json!({"cwd": self.cwd, "mcpServers": []}),
            Asked::Session,
            out,
        );
    }

    fn resume_session(&mut self, id: String, out: &mut Out<Job>) {
        self.session = id.clone();
        self.resuming = true;
        self.request(
            "session/resume",
            json!({"sessionId": id, "cwd": self.cwd, "mcpServers": []}),
            Asked::Session,
            out,
        );
    }

    /// `session/list` answered: the newest session of the folder.
    fn latest_opened(&mut self, result: Value, out: &mut Out<Job>) {
        let Some(first) = result
            .get("sessions")
            .and_then(Value::as_array)
            .and_then(|sessions| sessions.first())
        else {
            self.launch.resume = Resume::Fresh;
            self.new_session(out);
            return;
        };
        let id = first
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if id.is_empty() {
            self.launch.resume = Resume::Fresh;
            self.new_session(out);
            return;
        }
        self.resume_session(id.to_owned(), out);
    }

    /// `session/new` or `session/resume` answered.
    fn session_opened(&mut self, result: Value, out: &mut Out<Job>, resumed: bool) {
        if let Some(id) = result.get("sessionId").and_then(Value::as_str) {
            self.session = id.to_owned();
        }
        if let Some(options) = result.get("configOptions").and_then(Value::as_array) {
            self.apply_config_options(options, out);
        }
        self.ready = true;
        // ACP's resume restores the session without replaying its history.
        // The injected plugin writes the committed events to the runtime
        // directory; the job reads them and replaces the timeline.
        self.state.history_complete = !resumed;
        self.state.connection = Connection::Ready.into();
        if !self.noted && !self.session.is_empty() {
            self.noted = true;
            out.job(Job::Tag {
                pane_id: out.pane_id().to_owned(),
                session: self.session.clone(),
            });
        }
        if resumed && !self.session.is_empty() {
            self.history_pending = true;
            out.job(Job::History {
                session: self.session.clone(),
                dir: self.history_dir.clone(),
            });
        }
        self.publish_state(out);
        self.advance(out);
    }

    fn config_options_opened(&mut self, result: Value, out: &mut Out<Job>) {
        if let Some(options) = result.get("configOptions").and_then(Value::as_array) {
            self.apply_config_options(options, out);
        }
    }

    /// The session changed its own options mid-conversation.
    fn config_option_update(&mut self, update: &Value, out: &mut Out<Job>) {
        let Some(options) = update.get("configOptions").and_then(Value::as_array) else {
            return;
        };
        self.apply_config_options(options, out);
        self.publish_state(out);
    }

    /// Takes the session's word on its options: the model and effort lists,
    /// and the shown values, follow it.
    fn apply_config_options(&mut self, options: &[Value], out: &mut Out<Job>) {
        let mut model_current = None;
        let mut model_choices: Vec<(String, String)> = Vec::new();
        let mut effort_current = None;
        let mut effort_choices: Vec<String> = Vec::new();
        for option in options {
            match option.get("id").and_then(Value::as_str) {
                Some("model") => {
                    model_current = option
                        .get("currentValue")
                        .and_then(Value::as_str)
                        .filter(|value| !value.is_empty())
                        .map(str::to_owned);
                    model_choices = flatten_model_choices(option.get("options"));
                }
                Some("reasoning_effort") => {
                    effort_current = option
                        .get("currentValue")
                        .and_then(Value::as_str)
                        .filter(|value| !value.is_empty())
                        .map(str::to_owned);
                    effort_choices = option
                        .get("options")
                        .and_then(Value::as_array)
                        .map(|choices| {
                            choices
                                .iter()
                                .filter_map(|choice| {
                                    choice
                                        .get("value")
                                        .and_then(Value::as_str)
                                        .map(str::to_owned)
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                }
                _ => {}
            }
        }
        let options = self.state.options.get_or_insert_with(Default::default);
        if let Some(model) = model_current {
            options.model = model;
        }
        if let Some(effort) = effort_current {
            options.effort = effort;
        }
        if !effort_choices.is_empty() {
            self.efforts = effort_choices;
        }
        if !model_choices.is_empty() {
            self.models = model_choices
                .into_iter()
                .map(|(id, label)| v1::ChatModel {
                    id,
                    label,
                    efforts: self.efforts.clone(),
                    ..Default::default()
                })
                .collect();
        } else if !self.efforts.is_empty() {
            for model in &mut self.models {
                model.efforts.clone_from(&self.efforts);
            }
        }
        self.publish_catalog(out);
    }

    fn publish_catalog(&mut self, out: &mut Out<Job>) {
        out.publish(Change::Catalog(v1::ChatCatalog {
            capabilities: Some(self.provider_capabilities()),
            models: self.models.clone(),
            commands: Vec::new(),
        }));
    }

    fn provider_capabilities(&self) -> v1::ChatCapabilities {
        DshProvider.capabilities()
    }

    /// A message the user sent: now, behind the turn that runs, or held for
    /// the session that is not ready yet.
    fn send(
        &mut self,
        text: String,
        item_id: String,
        attachments: Vec<Attached>,
        out: &mut Out<Job>,
    ) -> Result<(), ChatError> {
        if text.is_empty() && attachments.is_empty() {
            return Err(ChatError::new(
                "chat_invalid_request",
                "The message is empty.",
            ));
        }
        if self.setting.is_some() {
            return Err(ChatError::new(
                "chat_not_ready",
                "Wait for DeepSeek Harness to confirm the model, then send your message.",
            ));
        }
        let held = Held {
            text,
            item_id,
            attachments,
        };
        if self.held.len() >= MAX_HELD {
            return Err(ChatError::new(
                "chat_queue_full",
                "Too many messages are waiting.",
            ));
        }
        let first = self.held.is_empty();
        if !self.ready || self.turn || !first || self.history_pending {
            out.publish(Change::Item(held.item(true)));
        }
        self.held.push_back(held);
        if first {
            self.advance(out);
        }
        Ok(())
    }

    fn advance(&mut self, out: &mut Out<Job>) {
        if !self.ready
            || self.stop_wanted
            || self.setting.is_some()
            || self.turn
            || self.history_pending
        {
            return;
        }
        let Some(held) = self.held.pop_front() else {
            return;
        };
        let params = json!({"sessionId": self.session, "prompt": self.prompt_parts(&held)});
        out.publish(Change::Item(held.item(false)));
        self.turn = true;
        self.request("session/prompt", params, Asked::Prompt, out);
        self.publish_state(out);
    }

    /// The message as ACP content blocks.
    fn prompt_parts(&self, held: &Held) -> Vec<Value> {
        let mut parts = Vec::new();
        if !held.text.is_empty() {
            parts.push(json!({"type": "text", "text": held.text}));
        }
        for attachment in &held.attachments {
            match attachment.inline.as_deref() {
                Some(data) if attachment.media_type.starts_with("image/") => parts.push(json!({
                    "type": "image",
                    "data": data,
                    "mimeType": attachment.media_type,
                })),
                _ => {
                    if attachment.path.is_empty() {
                        continue;
                    }
                    parts.push(json!({"type": "text", "text": attachment.path}));
                }
            }
        }
        parts
    }

    fn finish_turn(&mut self, notice: Option<&str>, out: &mut Out<Job>) {
        self.turn = false;
        self.pending.clear();
        self.stop_wanted = false;
        self.finalize_open(out);
        self.state.turns_ended += 1;
        if let Some(message) = notice {
            self.notice(out, message);
        }
        self.publish_state(out);
        self.advance(out);
    }

    /// Answers the requests the agent still waits on with the ACP's cancelled
    /// outcome and takes their cards back.
    fn cancel_pending(&mut self, out: &mut Out<Job>) {
        if self.pending.is_empty() {
            return;
        }
        for pending in self.pending.drain(..) {
            out.send(
                json!({"jsonrpc": "2.0", "id": pending.id, "result": {"outcome": {"outcome": "cancelled"}}})
                    .to_string(),
            );
        }
        self.publish_state(out);
    }

    /// One of the server's requests.
    fn asked_by_server(&mut self, method: &str, id: Value, params: Value, out: &mut Out<Job>) {
        match method {
            "session/request_permission" => {
                self.pending.push_back(Pending { id, params });
                self.publish_state(out);
            }
            _ => {
                out.send(
                    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("The method {method} is not served.")}})
                        .to_string(),
                );
            }
        }
    }

    /// The user answered the request that waits.
    fn answer(
        &mut self,
        request_id: String,
        answer: v1::ChatAnswer,
        out: &mut Out<Job>,
    ) -> Result<(), ChatError> {
        let Some(position) = self.pending.iter().position(|pending| {
            pending.id.as_u64().map(|id| id.to_string()) == Some(request_id.clone())
                || pending.id.as_str() == Some(request_id.as_str())
        }) else {
            return Err(ChatError::new(
                "chat_request_not_pending",
                "That request is not waiting.",
            ));
        };
        let pending = self.pending.remove(position).expect("just found");
        let kind = if answer.allow {
            "allow_once"
        } else {
            "reject_once"
        };
        let option = pending.params["options"]
            .as_array()
            .and_then(|options| options.iter().find(|option| option["kind"] == kind))
            .and_then(|option| option["optionId"].as_str());
        let result = match option {
            Some(id) => json!({"outcome": {"outcome": "selected", "optionId": id}}),
            None => json!({"outcome": {"outcome": "cancelled"}}),
        };
        out.send(json!({"jsonrpc": "2.0", "id": pending.id, "result": result}).to_string());
        self.publish_state(out);
        Ok(())
    }

    fn set_options(
        &mut self,
        options: v1::ChatOptions,
        out: &mut Out<Job>,
    ) -> Result<(), ChatError> {
        if !self.ready {
            return Err(ChatError::new(
                "chat_not_ready",
                "The conversation is not open yet.",
            ));
        }
        if self.setting.is_some() || !self.held.is_empty() {
            return Err(ChatError::new(
                "chat_not_ready",
                "Wait for pending messages and model changes to finish.",
            ));
        }
        let before = self.state.options.clone().unwrap_or_default();
        let mut queue = VecDeque::new();
        if options.model != before.model {
            queue.push_back(ConfigField::Model);
        }
        if options.effort != before.effort {
            queue.push_back(ConfigField::Effort);
        }
        if queue.is_empty() {
            self.publish_state(out);
            return Ok(());
        }
        self.state.options = Some(options.clone());
        self.publish_state(out);
        let current = queue.pop_front().expect("queue is not empty");
        self.setting = Some(Setting {
            wanted: options,
            before,
            queue,
            current,
        });
        self.send_config(current, out);
        Ok(())
    }

    fn send_config(&mut self, field: ConfigField, out: &mut Out<Job>) {
        let Some(setting) = self.setting.as_ref() else {
            return;
        };
        let value = field.value(&setting.wanted).to_owned();
        self.request(
            "session/set_config_option",
            json!({"sessionId": self.session, "configId": field.id(), "value": value}),
            Asked::ConfigOption(field),
            out,
        );
    }

    /// One config option was accepted: send the next, or settle on the state
    /// the session reported.
    fn config_set(&mut self, field: ConfigField, result: Value, out: &mut Out<Job>) {
        let next = {
            let Some(setting) = self.setting.as_mut() else {
                return;
            };
            if setting.current != field {
                return;
            }
            if let Some(next) = setting.queue.pop_front() {
                setting.current = next;
                Some(next)
            } else {
                None
            }
        };
        match next {
            Some(next) => self.send_config(next, out),
            None => {
                self.setting = None;
                self.config_options_opened(result, out);
                self.publish_state(out);
                self.advance(out);
            }
        }
    }

    /// The session refused one config option: put the previous options back.
    fn setting_refused(&mut self, message: &str, out: &mut Out<Job>) {
        let Some(setting) = self.setting.take() else {
            return;
        };
        self.state.options = Some(setting.before);
        if !self.held.is_empty() {
            for held in self.held.drain(..) {
                out.publish(Change::Updated(held.item(false)));
            }
            self.notice(
                out,
                "DeepSeek Harness refused the selected option. Check it and resend your queued messages.",
            );
        } else {
            self.notice(out, message);
        }
        self.publish_state(out);
    }

    /// One notification of the server's.
    fn notification(&mut self, method: &str, params: Value, out: &mut Out<Job>) {
        match method {
            "session/update" => self.session_update(&params, out),
            "$/cancel_request" => {
                let Some(id) = params.get("requestId") else {
                    return;
                };
                if let Some(position) = self.pending.iter().position(|pending| &pending.id == id) {
                    self.pending.remove(position);
                    self.publish_state(out);
                }
            }
            _ => {}
        }
    }

    /// One ACP session update.
    fn session_update(&mut self, params: &Value, out: &mut Out<Job>) {
        let Some(update) = params.get("update") else {
            return;
        };
        let kind = update
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if self.ready
            && !self.turn
            && matches!(
                kind,
                "agent_message_chunk" | "agent_thought_chunk" | "tool_call"
            )
        {
            self.turn = true;
            self.recovered = true;
            self.publish_state(out);
        }
        match kind {
            "usage_update" => {
                self.state.usage = Some(v1::ChatUsage {
                    used_tokens: update["used"].as_u64().unwrap_or(0),
                    window_tokens: update["size"].as_u64().unwrap_or(0),
                });
                self.publish_state(out);
            }
            "agent_message_chunk" => self.stream(update, Kind::Assistant, out),
            "agent_thought_chunk" => self.stream(update, Kind::Reasoning, out),
            "tool_call" => self.tool_call(update, out),
            "tool_call_update" => self.tool_call_update(update, out),
            "config_option_update" => self.config_option_update(update, out),
            _ => {}
        }
    }

    /// One streamed text update, joined into the item its `messageId` names.
    fn stream(&mut self, update: &Value, kind: Kind, out: &mut Out<Job>) {
        let Some(message_id) = update.get("messageId").and_then(Value::as_str) else {
            return;
        };
        let text = update
            .pointer("/content/text")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if text.is_empty() {
            return;
        }
        // dsh's ACP bridge names both reasoning and answer chunks with the
        // assistant message id. Reasoning gets its own item so the two do not
        // join one bubble.
        let item_id = match kind {
            Kind::Reasoning => format!("{message_id}:reasoning"),
            _ => message_id.to_owned(),
        };
        match self.open.get_mut(&item_id) {
            Some(item) => {
                item.text.push_str(text);
                out.publish(Change::Delta(v1::ChatItemDelta {
                    item_id,
                    text_append: text.to_owned(),
                }));
            }
            None => {
                let mut item = items::text(item_id.clone(), kind, text.to_owned());
                item.streaming = true;
                item.at_unix_millis = super::now_unix_millis();
                self.open.insert(item_id, item.clone());
                out.publish(Change::Item(item));
            }
        }
    }

    /// A tool call the agent starts: one row, as ACP names it.
    fn tool_call(&mut self, update: &Value, out: &mut Out<Job>) {
        let Some(item) = build_tool(update) else {
            return;
        };
        self.track(&item);
        out.publish(Change::Item(item));
    }

    /// A tool call the agent moves on: its row changes, whole.
    fn tool_call_update(&mut self, update: &Value, out: &mut Out<Job>) {
        let Some(tool_call_id) = update.get("toolCallId").and_then(Value::as_str) else {
            return;
        };
        let Some(mut item) = self.open.get(tool_call_id).cloned() else {
            return;
        };
        if apply_tool_update(&mut item, update) {
            self.track(&item);
            out.publish(Change::Updated(item));
        }
    }

    /// Keeps `item` among the open ones while it streams or runs.
    fn track(&mut self, item: &v1::ChatItem) {
        if item.streaming || items::is_running(item) {
            self.open.insert(item.id.clone(), item.clone());
        } else {
            self.open.remove(&item.id);
        }
    }

    /// Ends everything still streaming or running: the turn is over.
    fn finalize_open(&mut self, out: &mut Out<Job>) {
        let open = std::mem::take(&mut self.open);
        for (_, mut item) in open {
            items::stop(&mut item);
            out.publish(Change::Updated(item));
        }
    }

    fn notice(&mut self, out: &mut Out<Job>, text: &str) {
        self.next_item += 1;
        let mut item = items::text(format!("dsh-n{}", self.next_item), Kind::Notice, text);
        item.at_unix_millis = super::now_unix_millis();
        out.publish(Change::Item(item));
    }

    fn publish_state(&mut self, out: &mut Out<Job>) {
        let turn = if self.pending.front().is_some() {
            Turn::Waiting
        } else if self.turn {
            Turn::Working
        } else {
            Turn::Idle
        };
        self.state.turn = turn.into();
        let pending = self
            .pending
            .front()
            .map(|pending| self.pending_request(pending));
        self.state.pending = pending;
        self.state.native_session_id.clone_from(&self.session);
        self.state.pane_id = out.pane_id().to_owned();
        self.state.adapter_id = ADAPTER_ID.to_owned();
        out.publish(Change::State(self.state.clone()));
    }

    /// One of the server's requests as the chat's pending request. dsh names
    /// only the tool call's id in a permission request, so the title and
    /// detail come from the row the call opened.
    fn pending_request(&self, pending: &Pending) -> v1::ChatPendingRequest {
        let request_id = pending
            .id
            .as_u64()
            .map(|id| id.to_string())
            .unwrap_or_else(|| pending.id.as_str().unwrap_or_default().to_owned());
        let tool_call = pending.params.get("toolCall").unwrap_or(&Value::Null);
        let call_id = tool_call.get("toolCallId").and_then(Value::as_str);
        let row = call_id.and_then(|id| self.open.get(id));
        let title = tool_call
            .get("title")
            .and_then(Value::as_str)
            .filter(|title| !title.is_empty())
            .or_else(|| tool_call.get("name").and_then(Value::as_str))
            .or_else(|| {
                row.and_then(|item| item.tool.as_ref())
                    .map(|tool| tool.title.as_str())
            })
            .unwrap_or("An action");
        let mut detail = tool_call
            .get("rawInput")
            .map(Value::to_string)
            .unwrap_or_default();
        if detail.is_empty() {
            detail = row
                .and_then(|item| item.tool.as_ref())
                .map(|tool| tool.detail.clone())
                .unwrap_or_default();
        }
        const CUT: &str = "… [truncated]";
        if super::cut(&mut detail, super::MAX_DETAIL_BYTES - CUT.len()) {
            detail.push_str(CUT);
        }
        v1::ChatPendingRequest {
            request_id,
            kind: v1::ChatRequestKind::Permission.into(),
            title: title.to_owned(),
            detail,
            ..Default::default()
        }
    }
}

/// The choices of a model option, flattening the grouped shape dsh sends:
/// `[{group, name, options: [{value, name}]}]` or a flat `[{value, name}]`.
fn flatten_model_choices(options: Option<&Value>) -> Vec<(String, String)> {
    fn walk(entries: &[Value], group: &str, out: &mut Vec<(String, String)>) {
        for entry in entries {
            if let Some(children) = entry.get("options").and_then(Value::as_array) {
                let name = entry
                    .get("name")
                    .and_then(Value::as_str)
                    .or_else(|| entry.get("group").and_then(Value::as_str))
                    .unwrap_or(group);
                walk(children, name, out);
            } else if let Some(value) = entry.get("value").and_then(Value::as_str) {
                let name = entry.get("name").and_then(Value::as_str).unwrap_or(value);
                let label = if group.is_empty() {
                    name.to_owned()
                } else {
                    format!("{group} / {name}")
                };
                out.push((value.to_owned(), label));
            }
        }
    }
    let mut out = Vec::new();
    if let Some(entries) = options.and_then(Value::as_array) {
        walk(entries, "", &mut out);
    }
    out
}

/// ACP's tool kinds as the chat's rows.
fn tool_kind(kind: &str) -> ToolKind {
    match kind {
        "read" => ToolKind::Read,
        "edit" | "delete" | "move" => ToolKind::Edit,
        "execute" => ToolKind::Command,
        "fetch" => ToolKind::Web,
        "search" => ToolKind::Search,
        _ => ToolKind::Other,
    }
}

fn tool_verb(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Read => "read",
        ToolKind::Edit => "edit",
        ToolKind::Command => "run",
        ToolKind::Web => "fetch",
        ToolKind::Search => "search",
        _ => "tool",
    }
}

/// dsh sends every tool as `kind: "other"` with its own name in `title`. Map
/// the common names onto the chat's kinds so the row reads as what it did.
fn kind_for_name(name: &str) -> ToolKind {
    let lower = name.to_ascii_lowercase();
    if lower.contains("bash") || lower.contains("shell") || lower.contains("exec") {
        ToolKind::Command
    } else if lower.contains("read") {
        ToolKind::Read
    } else if lower.contains("edit") || lower.contains("write") || lower.contains("patch") {
        ToolKind::Edit
    } else if lower.contains("search") || lower.contains("grep") || lower.contains("glob") {
        ToolKind::Search
    } else if lower.contains("fetch") || lower.contains("web") {
        ToolKind::Web
    } else {
        ToolKind::Other
    }
}

/// What the row acted on: the call's input, in a line.
fn detail_from_value(input: &Value) -> Option<String> {
    if let Some(object) = input.as_object() {
        for key in [
            "command",
            "cmd",
            "path",
            "file_path",
            "filePath",
            "pattern",
            "query",
            "url",
        ] {
            if let Some(text) = object.get(key).and_then(Value::as_str) {
                let one_line = text.lines().next().unwrap_or_default().trim().to_owned();
                if !one_line.is_empty() {
                    return Some(one_line.chars().take(200).collect());
                }
            }
        }
    }
    let text = match input {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    let one_line = text.lines().next().unwrap_or_default().trim().to_owned();
    if one_line.is_empty() {
        None
    } else {
        Some(one_line.chars().take(200).collect())
    }
}

fn tool_detail(update: &Value) -> Option<String> {
    update.get("rawInput").and_then(detail_from_value)
}

fn status_of(status: &str) -> Status {
    match status {
        "completed" => Status::Ok,
        "failed" => Status::Failed,
        _ => Status::Running,
    }
}

/// A `tool_call` as a fresh row.
fn build_tool(update: &Value) -> Option<v1::ChatItem> {
    let tool_call_id = update.get("toolCallId").and_then(Value::as_str)?;
    let name = update
        .get("title")
        .and_then(Value::as_str)
        .filter(|title| !title.is_empty())
        .unwrap_or_default();
    let kind = match update.get("kind").and_then(Value::as_str) {
        Some("other") | None => kind_for_name(name),
        Some(kind) => tool_kind(kind),
    };
    let title = if kind == ToolKind::Other && !name.is_empty() {
        name.to_owned()
    } else {
        tool_verb(kind).to_owned()
    };
    let detail = tool_detail(update)
        .or_else(|| (!name.is_empty()).then(|| name.to_owned()))
        .unwrap_or_default();
    let mut item = items::tool(tool_call_id, kind, &title, detail);
    item.at_unix_millis = super::now_unix_millis();
    item.tool.as_mut().expect("a tool item").status = status_of(
        update
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )
    .into();
    Some(item)
}

/// Folds a `tool_call_update` into an existing row.
fn apply_tool_update(item: &mut v1::ChatItem, update: &Value) -> bool {
    let Some(tool) = item.tool.as_mut() else {
        return false;
    };
    let mut changed = false;
    if let Some(status) = update.get("status").and_then(Value::as_str) {
        tool.status = status_of(status).into();
        changed = true;
    }
    let named = update
        .get("title")
        .and_then(Value::as_str)
        .filter(|title| !title.is_empty())
        .map(str::to_owned)
        .or_else(|| tool_detail(update));
    if let Some(detail) = named {
        tool.detail = detail.chars().take(200).collect();
        changed = true;
    }
    if let Some(output) = update
        .pointer("/content/0/content/text")
        .and_then(Value::as_str)
    {
        let bounded: String = output.chars().take(16 * 1024).collect();
        tool.output_truncated = output.chars().count() > 16 * 1024;
        tool.output_preview = bounded;
        changed = true;
    } else if update.get("status").and_then(Value::as_str) == Some("failed")
        && let Some(error) = update.pointer("/rawOutput/error").and_then(Value::as_str)
    {
        let bounded: String = error.chars().take(16 * 1024).collect();
        tool.output_truncated = error.chars().count() > 16 * 1024;
        tool.output_preview = bounded;
        changed = true;
    }
    changed
}

/// Reads the history snapshot the injected plugin wrote for `session`.
/// Polls briefly because the plugin writes it asynchronously when a session
/// is restored.
fn read_history(dir: &Path, session: &str) -> (Vec<v1::ChatItem>, bool) {
    if session.is_empty()
        || !session
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return (Vec::new(), false);
    }
    let path = dir.join(format!("{session}.json"));
    let deadline = Instant::now() + HISTORY_WAIT;
    let bytes = loop {
        match fs::metadata(&path) {
            Ok(metadata) if metadata.len() > MAX_HISTORY_BYTES => return (Vec::new(), false),
            Ok(_) => match fs::read(&path) {
                Ok(bytes) => break Some(bytes),
                Err(_) => return (Vec::new(), false),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if Instant::now() >= deadline {
                    return (Vec::new(), false);
                }
                std::thread::sleep(HISTORY_POLL);
            }
            Err(_) => return (Vec::new(), false),
        }
    };
    let Some(bytes) = bytes else {
        return (Vec::new(), false);
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return (Vec::new(), false);
    };
    let Some(events) = value.get("events").and_then(Value::as_array) else {
        return (Vec::new(), false);
    };
    match history_items(events) {
        Some(items) => (items, true),
        None => (Vec::new(), false),
    }
}

/// Turns dsh's committed session events into the chat's timeline. Only append
/// surface events are shown, as dsh's own transcript export does, so a
/// compaction replacement never erases what the user already saw.
fn history_items(events: &[Value]) -> Option<Vec<v1::ChatItem>> {
    let mut items = Vec::new();
    let mut tools: BTreeMap<String, usize> = BTreeMap::new();
    for event in events {
        let kind = event
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let time = event
            .get("time")
            .and_then(Value::as_i64)
            .unwrap_or_default();
        let data = event.get("data").unwrap_or(&Value::Null);
        let append = event.get("surfaceOp").and_then(Value::as_str) == Some("append");
        match kind {
            "user/message" if append => history_user(data, time, &mut items),
            "assistant/message" if append => history_assistant(data, time, &mut items),
            "tool/call" => history_tool_call(data, time, &mut items, &mut tools),
            "tool/result" if append => history_tool_result(data, &mut items, &tools),
            _ => {}
        }
    }
    Some(items)
}

fn history_user(data: &Value, time: i64, items: &mut Vec<v1::ChatItem>) {
    let Some(message) = data.as_object() else {
        return;
    };
    if message
        .get("source")
        .and_then(|source| source.get("kind"))
        .and_then(Value::as_str)
        != Some("user")
    {
        return;
    }
    let id = message
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if id.is_empty() {
        return;
    }
    let mut text = String::new();
    let mut attachments = Vec::new();
    if let Some(blocks) = message.get("content").and_then(Value::as_array) {
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => text.push_str(
                    block
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                ),
                Some("image") => {
                    let reference = block.get("attachment").unwrap_or(&Value::Null);
                    attachments.push(v1::ChatAttachment {
                        path: String::new(),
                        name: reference
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("Image")
                            .to_owned(),
                        media_type: reference
                            .get("mediaType")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        size_bytes: reference
                            .get("bytes")
                            .and_then(Value::as_u64)
                            .unwrap_or_default(),
                    });
                }
                Some("file") => {
                    let reference = block.get("attachment").unwrap_or(&Value::Null);
                    attachments.push(v1::ChatAttachment {
                        path: String::new(),
                        name: reference
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("File")
                            .to_owned(),
                        media_type: String::new(),
                        size_bytes: reference
                            .get("bytes")
                            .and_then(Value::as_u64)
                            .unwrap_or_default(),
                    });
                }
                _ => {}
            }
        }
    }
    if text.is_empty() && attachments.is_empty() {
        return;
    }
    let mut item = items::text(id, Kind::User, text);
    item.attachments = attachments;
    item.at_unix_millis = time;
    items.push(item);
}

fn history_assistant(data: &Value, time: i64, items: &mut Vec<v1::ChatItem>) {
    let Some(message) = data.get("message").and_then(Value::as_object) else {
        return;
    };
    let id = message
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if id.is_empty() {
        return;
    }
    let mut text = String::new();
    let mut reasoning = String::new();
    if let Some(blocks) = message.get("content").and_then(Value::as_array) {
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => text.push_str(
                    block
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                ),
                Some("reasoning") => reasoning.push_str(
                    block
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                ),
                _ => {}
            }
        }
    }
    if !reasoning.is_empty() {
        let mut item = items::text(format!("{id}:reasoning"), Kind::Reasoning, reasoning);
        item.at_unix_millis = time;
        items.push(item);
    }
    if !text.is_empty() {
        let mut item = items::text(id, Kind::Assistant, text);
        item.at_unix_millis = time;
        items.push(item);
    }
}

fn history_tool_item(call_id: &str, name: &str, input: &Value, time: i64) -> v1::ChatItem {
    let kind = kind_for_name(name);
    let title = if kind == ToolKind::Other && !name.is_empty() {
        name.to_owned()
    } else {
        tool_verb(kind).to_owned()
    };
    let detail = detail_from_value(input)
        .or_else(|| (!name.is_empty()).then(|| name.to_owned()))
        .unwrap_or_default();
    let mut item = items::tool(call_id, kind, &title, detail);
    item.at_unix_millis = time;
    item
}

fn history_tool_call(
    data: &Value,
    time: i64,
    items: &mut Vec<v1::ChatItem>,
    tools: &mut BTreeMap<String, usize>,
) {
    let call_id = data
        .get("callId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if call_id.is_empty() {
        return;
    }
    let name = data.get("name").and_then(Value::as_str).unwrap_or_default();
    let arguments = data
        .get("arguments")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let input =
        serde_json::from_str(arguments).unwrap_or_else(|_| Value::String(arguments.to_owned()));
    let item = history_tool_item(call_id, name, &input, time);
    tools.insert(call_id.to_owned(), items.len());
    items.push(item);
}

fn history_tool_result(
    data: &Value,
    items: &mut Vec<v1::ChatItem>,
    tools: &BTreeMap<String, usize>,
) {
    let Some(message) = data.get("message").and_then(Value::as_object) else {
        return;
    };
    let call_id = message
        .get("toolCallId")
        .and_then(Value::as_str)
        .or_else(|| {
            message
                .get("source")
                .and_then(|source| source.get("callId"))
                .and_then(Value::as_str)
        })
        .or_else(|| data.get("toolCallId").and_then(Value::as_str))
        .unwrap_or_default();
    if call_id.is_empty() {
        return;
    }
    let is_error = message
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut output = String::new();
    if let Some(blocks) = message.get("content").and_then(Value::as_array) {
        for block in blocks {
            if block.get("type").and_then(Value::as_str) == Some("text") {
                output.push_str(
                    block
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                );
            }
        }
    }
    let reason = data
        .get("error")
        .and_then(|error| error.get("reason"))
        .and_then(Value::as_str);
    let preview = if is_error && output.is_empty() {
        reason.unwrap_or_default()
    } else {
        &output
    };
    let bounded: String = preview.chars().take(16 * 1024).collect();
    let truncated = preview.chars().count() > 16 * 1024;
    let status = if is_error { Status::Failed } else { Status::Ok };
    let item = match tools.get(call_id).and_then(|index| items.get_mut(*index)) {
        Some(item) => item,
        None => {
            let mut item = items::tool(call_id, ToolKind::Other, "tool", "");
            item.at_unix_millis = 0;
            items.push(item);
            items.last_mut().expect("just pushed")
        }
    };
    if let Some(tool) = item.tool.as_mut() {
        tool.status = status.into();
        tool.output_preview = bounded;
        tool.output_truncated = truncated;
    }
}

#[cfg(test)]
mod tests;
