//! The OpenCode chat: `opencode acp` speaking its own stdin and stdout, which
//! `chat-pipe` carries to the pane's socket, one JSON-RPC 2.0 message per line.
//!
//! The host asks (`session/new`, `session/load`, `session/list`,
//! `session/prompt`, `session/cancel`, `session/set_config_option`, and the
//! interim `_session/steering`), the server tells (`session/update` and the
//! `opencode/session/child_update` extension), and now and then asks back
//! (`session/request_permission`, `elicitation/create`).
//!
//! The session keeps the conversation: what a chat opens on is what
//! `session/load` replays, and a turn goes on while nobody is connected.

use std::collections::{BTreeMap, VecDeque};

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

pub(super) const ADAPTER_ID: &str = "opencode";
/// User messages waiting for the session to be ready for them.
const MAX_HELD: usize = 32;

/// The options of `opencode` this reads. An option that is not here makes the
/// command line unreadable, and its pane stays a terminal.
const OPTIONS: &[(&[&str], Takes)] = &[
    (&["--session", "-s"], Takes::One),
    (&["--model"], Takes::One),
    (&["--continue", "-c"], Takes::Nothing),
];

pub(super) struct OpenCodeProvider;

impl ChatProvider for OpenCodeProvider {
    fn adapter_id(&self) -> &'static str {
        ADAPTER_ID
    }

    fn capabilities(&self) -> v1::ChatCapabilities {
        v1::ChatCapabilities {
            // The agent has no revert: a conversation only goes forward.
            rewind: false,
            // `_session/steering` injects into the turn that runs.
            send_mid_turn: true,
            // The session's config options name the models.
            model: true,
            effort: false,
            speed: false,
            // The session offers no settable permission: its `configOptions`
            // name only the model and the mode. Approval still arrives at run
            // time as `session/request_permission`; there is just no mode to
            // pick up front, so the chat shows no picker.
            permission: false,
            // `session/fork` copies the whole session, not a point in it.
            fork: false,
            questions: true,
            attachments: true,
        }
    }

    /// The server's to give, once the session has reached it.
    fn load_history(&self, _pane_id: &str) -> Vec<v1::ChatItem> {
        Vec::new()
    }

    fn connect(&self, _pane_id: &str, sink: ChatSink) -> Box<dyn ChatSession> {
        Box::new(Session::start(ADAPTER_ID, OpenCode::default(), sink))
    }

    fn launch(&self, arguments: &[String], _resumed: Option<&str>) -> Option<Launch> {
        let read = Arguments::read(arguments, OPTIONS)?;
        // Any positional is the terminal's own: a subcommand, or a project
        // directory. The chat reads none of them.
        if !read.positional.is_empty() {
            return None;
        }
        let resume = match read.value("--session") {
            Some(id) => Resume::Session {
                id: id.to_owned(),
                fork: false,
            },
            None if read.has("--continue") => Resume::Latest,
            None => Resume::Fresh,
        };
        Some(Launch {
            model: read.value("--model").unwrap_or_default().to_owned(),
            resume,
            ..Default::default()
        })
    }

    fn pane_command(&self, launch: &Launch, _socket: &std::path::Path) -> Option<PaneCommand> {
        let mut argv = launch.program.clone();
        argv.push("acp".to_owned());
        Some(PaneCommand {
            argv,
            piped: true,
            // The session is opened over the link; the pane notes its id when
            // the agent has one.
            session: String::new(),
        })
    }

    fn terminal_options(&self, _options: &v1::ChatOptions) -> Vec<String> {
        // The TUI takes no model flag (unlike `opencode run`): it carries
        // the model through its session, so a `--model` here is rejected and
        // the program prints its help instead of starting. Nothing to pass.
        Vec::new()
    }
}

/// A request of the host's, waiting for its answer.
enum Asked {
    Initialize,
    /// `session/new`, `session/load` or `session/list`.
    Session,
    /// The newest session of the folder, to load.
    Latest,
    /// `session/prompt`: its answer ends the turn.
    Prompt,
    /// `_session/steering`, with the message it carried.
    Steer(Held),
    /// `session/set_config_option`.
    ConfigOption,
}

/// A request of the server's, waiting for the user.
struct Pending {
    /// The JSON-RPC id, which the answer repeats as it came.
    id: Value,
    method: String,
    params: Value,
}

/// A message held for the session that is not ready for it yet.
#[derive(Clone)]
struct Held {
    text: String,
    item_id: String,
    attachments: Vec<Attached>,
}

impl Held {
    /// The message as the chat shows it. `queued` when it waits behind a turn.
    fn item(&self, queued: bool) -> v1::ChatItem {
        let mut item = items::text(self.item_id.clone(), Kind::User, self.text.clone());
        item.attachments = self.attachments.iter().map(Attached::wire).collect();
        item.at_unix_millis = super::now_unix_millis();
        item.queued = queued;
        // Not `rewindable`: the capabilities say the agent has no revert, so
        // marking a message rewound-able would offer what cannot be done.
        item
    }
}

/// One subagent's row, as the child updates describe it.
#[derive(Default)]
struct AgentRow {
    /// The child session's id, which is the row's item id.
    ended: bool,
    /// The child's last word on its own state: `completed`, `failed`, or
    /// `interrupted`, and empty while it runs.
    status: String,
    tool_uses: u32,
}

#[derive(Default)]
pub(super) struct OpenCode {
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
    /// OpenCode accepted follow-ups but may not have read them yet.
    injected: bool,
    stop_wanted: bool,
    state: v1::ChatState,
    pending: VecDeque<Pending>,
    /// The lifecycle hook last reported for this session, so each phase
    /// change is reported once, on the edge.
    reported_hook: Option<&'static str>,
    commands: Vec<v1::ChatCommand>,
    models: Vec<v1::ChatModel>,
    /// The model chosen while a `--model` waits to be applied to the session.
    /// Held so a `session/set_config_option` that fails can put it back.
    model_before_set: Option<String>,
    /// A `session/load` replays its history before the answer arrives. The
    /// replay is collected here rather than published, then set as the whole
    /// timeline by `out.reset` when the load answers.
    loading: bool,
    finished_during_load: bool,
    replayed: Vec<v1::ChatItem>,
    /// The plan item, as the agent's plan updates replace it.
    plan: Option<String>,
    /// Tools still running and text still streaming, by item id.
    open: BTreeMap<String, v1::ChatItem>,
    next_item: u64,
    agents: BTreeMap<String, AgentRow>,
}

pub(super) enum Job {
    /// Note the session's id on the pane, for the daemon that comes next.
    Tag { pane_id: String, session: String },
}

pub(super) enum Done {
    Tagged,
}

impl Dialect for OpenCode {
    const FRAMING: Framing = Framing::Lines;
    type Job = Job;
    type Done = Done;

    fn run(job: Job) -> Done {
        match job {
            Job::Tag { pane_id, session } => {
                let _ = pane::set(&pane_id, &[(pane::SESSION, &session)]);
                Done::Tagged
            }
        }
    }

    fn done(&mut self, _done: Done, _out: &mut Out<Job>) {}

    fn connected(&mut self, tag: &Tag, out: &mut Out<Job>) -> Option<Job> {
        if self.ended {
            return None;
        }
        let unconfirmed_launch = !self.held.is_empty() && self.setting_model();
        self.launch = tag.launch.clone();
        self.cwd.clone_from(&tag.cwd);
        // A link can drop without restarting either endpoint. The pipe
        // keeps the same ACP process and won't repeat an outstanding card.
        if !self.session.is_empty() && self.session == tag.session {
            self.asked
                .retain(|_, asked| matches!(asked, Asked::Prompt | Asked::Steer(_)));
        } else {
            self.asked.clear();
            self.pending.clear();
            self.injected = false;
            self.turn = false;
            self.recovered = false;
        }
        self.session.clone_from(&tag.session);
        // Tagging and selecting the launch model are separate operations.
        // Retry an unconfirmed launch before sending its waiting messages.
        self.noted = !self.session.is_empty() && !unconfirmed_launch;
        self.ready = false;
        self.stop_wanted = false;
        self.loading = false;
        self.finished_during_load = false;
        self.replayed.clear();
        self.reported_hook = None;
        self.state.history_complete = false;
        self.state.connection = Connection::Connecting.into();
        self.state.native_session_id.clone_from(&self.session);
        self.publish_state(out);
        // The client's word for what it can do: form elicitation for the
        // agent's questions, compaction notices, and the child-session
        // updates that draw the subagent rows. The file system is the agent's
        // own; the host serves none of it.
        let capabilities = json!({
            "elicitation": {"form": {}},
            "session": {"compaction": {}},
            "_meta": {"opencode/child-session-updates": true},
        });
        self.request(
            "initialize",
            json!({"protocolVersion": 1, "clientCapabilities": capabilities}),
            Asked::Initialize,
            out,
        );
        // The history comes back over this link as a `session/load` replay, so
        // unlike Claude there is no transcript file for a host-side job to read.
        None
    }

    fn message(&mut self, message: &str, out: &mut Out<Job>) {
        let Ok(payload) = serde_json::from_str::<Value>(message) else {
            return;
        };
        let method = payload.get("method").and_then(Value::as_str);
        match (method, payload.get("id")) {
            // A request of the server's: it waits for the user, or is refused.
            (Some(method), Some(id)) if id.is_number() || id.is_string() => {
                self.asked_by_server(
                    method,
                    id.clone(),
                    payload.get("params").cloned().unwrap_or(Value::Null),
                    out,
                );
            }
            // A notification: `session/update` and the child extension.
            (Some(method), None) => {
                self.notification(
                    method,
                    payload.get("params").cloned().unwrap_or(Value::Null),
                    out,
                );
            }
            // An answer to one of the host's requests.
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
            // OpenCode has no way to move a running command to the
            // background. Cancelling would end that work and could also
            // discard a message already accepted by steering.
            SessionCommand::SendNow => Err(ChatError::new(
                "chat_turn_busy",
                "OpenCode can take follow-ups only after its current step finishes.",
            )),
            SessionCommand::Answer { request_id, answer } => self.answer(request_id, answer, out),
            SessionCommand::Rewind { .. } => Err(ChatError::new(
                "chat_item_not_rewindable",
                "OpenCode conversations only go forward.",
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
        self.reported_hook = None;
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
        self.finalize_open(out);
        let queued = self.held.len() + usize::from(self.steering());
        super::session::end_state(&mut self.state, failure, queued);
        self.publish_state(out);
    }
}

impl OpenCode {
    fn request(&mut self, method: &str, params: Value, asked: Asked, out: &mut Out<Job>) {
        // Keep request ids distinct across daemon restarts. The method
        // identifies a surviving prompt even when it answers with an error.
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
        if self.loading && id.starts_with("session/prompt:") {
            self.finished_during_load = true;
            self.asked.remove(id);
            self.finish_turn(None, out);
            return;
        }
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
                Asked::Session | Asked::Latest => {
                    self.notice(out, "The conversation could not be opened.");
                    self.ended(message, out);
                }
                Asked::Prompt => self.finish_turn(Some(message), out),
                Asked::Steer(held) => self.steer_answered(held, false, out),
                Asked::ConfigOption => {
                    // The session refused the model; the chat stops showing a
                    // choice it does not actually have.
                    if let Some(previous) = self.model_before_set.take() {
                        self.state
                            .options
                            .get_or_insert_with(Default::default)
                            .model = previous;
                    }
                    if !self.held.is_empty() {
                        for held in self.held.drain(..) {
                            out.publish(Change::Updated(held.item(false)));
                        }
                        self.notice(out, "OpenCode refused the selected model. Check the model and resend your queued messages.");
                    } else {
                        self.notice(out, message);
                    }
                    self.publish_state(out);
                }
            }
            return;
        }
        let result = payload.get("result").cloned().unwrap_or(Value::Null);
        match asked {
            Asked::Initialize => {
                self.notify("initialized", json!({}), out);
                self.open_session(out);
            }
            Asked::Session => self.session_opened(result, out),
            Asked::Latest => self.latest_opened(result, out),
            Asked::Prompt => {
                let interrupted = result["stopReason"] == "cancelled";
                self.finish_turn(interrupted.then_some("Interrupted"), out);
            }
            Asked::Steer(held) => self.steer_answered(held, result["outcome"] == "injected", out),
            Asked::ConfigOption => {
                self.config_options_opened(result, out);
                self.publish_state(out);
                self.advance(out);
            }
        }
    }

    /// The conversation to open: the one the launch names, else the one the
    /// pane already carries, else a new one.
    fn open_session(&mut self, out: &mut Out<Job>) {
        let mcp = json!({"cwd": self.cwd, "mcpServers": []});
        // A reconnect arrives on a bare launch with a session the pane tagged
        // when it first opened. That id is what to reload; starting fresh here
        // would show an empty conversation over a session that has history.
        let to_load = match &self.launch.resume {
            Resume::Session { id, .. } if !id.is_empty() => Some(id.clone()),
            _ if !self.session.is_empty() => Some(self.session.clone()),
            _ => None,
        };
        match to_load {
            Some(id) => {
                self.session = id.clone();
                self.loading = true;
                let mut params = mcp;
                params["sessionId"] = Value::String(id);
                self.request("session/load", params, Asked::Session, out);
            }
            None if matches!(self.launch.resume, Resume::Latest) => {
                self.request("session/list", mcp, Asked::Latest, out);
            }
            None => {
                self.request("session/new", mcp, Asked::Session, out);
            }
        }
    }

    /// `session/list` answered: the newest session of the folder.
    fn latest_opened(&mut self, result: Value, out: &mut Out<Job>) {
        let Some(first) = result
            .get("sessions")
            .and_then(Value::as_array)
            .and_then(|sessions| sessions.first())
        else {
            // No conversation yet: a new one is the newest.
            self.launch.resume = Resume::Fresh;
            self.open_session(out);
            return;
        };
        let id = first
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if id.is_empty() {
            self.launch.resume = Resume::Fresh;
            self.open_session(out);
            return;
        }
        self.session = id.to_owned();
        self.loading = true;
        let mut params = json!({"cwd": self.cwd, "mcpServers": []});
        params["sessionId"] = Value::String(id.to_owned());
        self.request("session/load", params, Asked::Session, out);
    }

    /// `session/new` or `session/load` answered. The load's history arrived
    /// already, as `session/update` notifications before this answer.
    fn session_opened(&mut self, result: Value, out: &mut Out<Job>) {
        if let Some(id) = result.get("sessionId").and_then(Value::as_str) {
            self.session = id.to_owned();
        }
        // A `session/load` replays its history before this answer. That replay
        // is the conversation as the session holds it, so it replaces the
        // timeline whole rather than being appended to a partial one.
        let was_loading = std::mem::replace(&mut self.loading, false);
        let replayed = std::mem::take(&mut self.replayed);
        if was_loading {
            // The snapshot predates the final response. Read the committed
            // reply instead of treating its placeholder as a running turn.
            if std::mem::take(&mut self.finished_during_load) {
                self.open_session(out);
                return;
            }
            let mut items = replayed;
            self.open.clear();
            // A live ACP child replays unfinished tools and a placeholder
            // for text it is still generating. A fresh daemon can still
            // steer or stop that turn even without its original request id.
            let running = items.iter().any(items::is_running);
            let streaming = items.last().is_some_and(|item| {
                item.kind == i32::from(Kind::Assistant) && item.text.is_empty()
            });
            if self.noted && (self.turn || running || streaming || !self.pending.is_empty()) {
                self.turn = true;
                self.recovered = true;
            }
            items.retain(|item| !item.text.is_empty() || item.tool.is_some());
            for item in &mut items {
                if self.turn && items::is_running(item) {
                    self.track(item);
                } else {
                    items::stop(item);
                }
            }
            items.extend(self.held.iter().map(|held| held.item(true)));
            out.reset(items, true);
            if self.recovered && running && self.pending.is_empty() {
                self.notice(out, "OpenCode is still working. If a permission or question is missing, stop this turn and try again.");
            }
        }
        self.config_options_opened(result, out);
        self.ready = true;
        self.state.history_complete = true;
        self.state.connection = Connection::Ready.into();
        if !self.noted && !self.session.is_empty() {
            self.noted = true;
            out.job(Job::Tag {
                pane_id: out.pane_id().to_owned(),
                session: self.session.clone(),
            });
            // A tagged reconnect keeps later changes from the picker.
            self.apply_launch_model(out);
        }
        self.publish_state(out);
        self.advance(out);
    }

    /// Applies the `--model` the launch named, once a session exists to set it
    /// on. Held so a refused set can be rolled back.
    fn apply_launch_model(&mut self, out: &mut Out<Job>) {
        if self.launch.model.is_empty() {
            return;
        }
        let current = self
            .state
            .options
            .as_ref()
            .map(|options| options.model.clone())
            .unwrap_or_default();
        if current == self.launch.model {
            return;
        }
        let model = self.launch.model.clone();
        self.model_before_set = Some(current);
        self.state
            .options
            .get_or_insert_with(Default::default)
            .model = model.clone();
        self.request(
            "session/set_config_option",
            json!({"sessionId": self.session, "configId": "model", "value": model}),
            Asked::ConfigOption,
            out,
        );
    }

    fn config_options_opened(&mut self, result: Value, out: &mut Out<Job>) {
        let options = result
            .get("configOptions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        self.apply_config_options(&options, out);
    }

    /// The session changed its own options mid-conversation. OpenCode
    /// rewrites the list on its own (a cold `session/new` names models the
    /// warm cache drops), so the catalog follows the newest word instead of
    /// offering a model the session no longer has.
    fn config_option_update(&mut self, update: &Value, out: &mut Out<Job>) {
        let Some(options) = update.get("configOptions").and_then(Value::as_array) else {
            return;
        };
        self.apply_config_options(options, out);
        // The shown model may have moved with the list, and the state is
        // where the chat reads it from.
        self.publish_state(out);
    }

    /// Takes the session's word on its options: the model list and the shown
    /// model follow it, settling any optimistic change.
    fn apply_config_options(&mut self, options: &[Value], out: &mut Out<Job>) {
        self.models.clear();
        let mut model = String::new();
        for option in options {
            if option.get("id").and_then(Value::as_str) != Some("model") {
                continue;
            }
            model = option
                .get("currentValue")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if let Some(choices) = option.get("options").and_then(Value::as_array) {
                for choice in choices {
                    let Some(id) = choice.get("value").and_then(Value::as_str) else {
                        continue;
                    };
                    self.models.push(v1::ChatModel {
                        id: id.to_owned(),
                        label: choice
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or(id)
                            .to_owned(),
                        ..Default::default()
                    });
                }
            }
        }
        if !model.is_empty() {
            self.state
                .options
                .get_or_insert_with(Default::default)
                .model = model;
        }
        // The session's own word on its model settles any optimistic change.
        self.model_before_set = None;
        self.publish_catalog(out);
    }

    fn publish_catalog(&mut self, out: &mut Out<Job>) {
        out.publish(Change::Catalog(v1::ChatCatalog {
            capabilities: Some(self.provider_capabilities()),
            models: self.models.clone(),
            commands: self.commands.clone(),
        }));
    }

    fn provider_capabilities(&self) -> v1::ChatCapabilities {
        OpenCodeProvider.capabilities()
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
        if self.setting_model() {
            return Err(ChatError::new(
                "chat_not_ready",
                "Wait for OpenCode to confirm the model, then send your message.",
            ));
        }
        let held = Held {
            text,
            item_id,
            attachments,
        };
        if self.held.len() + usize::from(self.steering()) >= MAX_HELD {
            return Err(ChatError::new(
                "chat_queue_full",
                "Too many messages are waiting.",
            ));
        }
        let first = self.held.is_empty();
        if !self.ready || self.turn || !first || self.steering() {
            out.publish(Change::Item(held.item(true)));
        }
        self.held.push_back(held);
        if first {
            self.advance(out);
        }
        Ok(())
    }

    fn setting_model(&self) -> bool {
        self.asked
            .values()
            .any(|asked| matches!(asked, Asked::ConfigOption))
    }

    fn steering(&self) -> bool {
        self.asked
            .values()
            .any(|asked| matches!(asked, Asked::Steer(_)))
    }

    /// Send in submission order. A steering reply can arrive after the
    /// prompt reply, so wait for it before sending anything else.
    fn advance(&mut self, out: &mut Out<Job>) {
        if !self.ready || self.stop_wanted || self.steering() || self.setting_model() {
            return;
        }
        let Some(held) = self.held.pop_front() else {
            return;
        };
        let params = json!({"sessionId": self.session, "prompt": self.prompt_parts(&held)});
        if self.turn {
            self.request("_session/steering", params, Asked::Steer(held), out);
        } else {
            out.publish(Change::Item(held.item(false)));
            self.plan = None;
            self.turn = true;
            self.request("session/prompt", params, Asked::Prompt, out);
            self.publish_state(out);
        }
    }

    fn steer_answered(&mut self, held: Held, injected: bool, out: &mut Out<Job>) {
        if injected {
            // OpenCode owns the message now. Replaying it on interrupt may
            // execute the same instruction twice.
            self.injected = self.turn;
            out.publish(Change::Updated(held.item(false)));
        } else {
            // promptRequired or refused. Keep this message ahead of all
            // later arrivals and wait for the running turn to end.
            self.held.push_front(held);
            if self.turn {
                return;
            }
        }
        self.advance(out);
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
                    // As with the other providers, non-inline files are
                    // paths for the agent to read, including URL delimiters.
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
            if self.injected || self.steering() {
                self.notice(out, "OpenCode may have stopped before reading your follow-ups. Check the conversation before resending.");
            }
        }
        self.injected = false;
        self.publish_state(out);
        // ACP replays an empty placeholder for in-progress text. Once the
        // old turn finishes, read its committed reply including any prefix
        // delivered to the previous daemon.
        if std::mem::take(&mut self.recovered) && notice.is_none() && self.ready {
            self.ready = false;
            self.open_session(out);
        } else {
            self.advance(out);
        }
    }

    /// Answers the requests the agent still waits on with the ACP's cancelled
    /// outcome and takes their cards back: a turn being cancelled has no
    /// question left to put to the user.
    fn cancel_pending(&mut self, out: &mut Out<Job>) {
        if self.pending.is_empty() {
            return;
        }
        for pending in self.pending.drain(..) {
            let result = if pending.method == "elicitation/create" {
                json!({"action": "cancel"})
            } else {
                json!({"outcome": {"outcome": "cancelled"}})
            };
            out.send(json!({"jsonrpc": "2.0", "id": pending.id, "result": result}).to_string());
        }
        self.publish_state(out);
    }

    /// One of the server's requests.
    fn asked_by_server(&mut self, method: &str, id: Value, params: Value, out: &mut Out<Job>) {
        match method {
            "session/request_permission" | "elicitation/create" => {
                let pending = Pending {
                    id,
                    method: method.to_owned(),
                    params,
                };
                // Both clients display an empty question card as an approval.
                // Decline forms we cannot present instead.
                if method == "elicitation/create"
                    && (pending.params["mode"]
                        .as_str()
                        .is_some_and(|mode| mode != "form")
                        || pending_request(&pending).questions.is_empty())
                {
                    out.send(
                        json!({"jsonrpc":"2.0", "id":pending.id, "result":{"action":"cancel"}})
                            .to_string(),
                    );
                    return;
                }
                self.pending.push_back(pending);
                self.publish_state(out);
            }
            // The host serves no file system and no terminal of the agent's.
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
        let result = if pending.method == "session/request_permission" {
            let kind = if answer.allow {
                "allow_once"
            } else {
                "reject_once"
            };
            let option = pending.params["options"]
                .as_array()
                .and_then(|options| options.iter().find(|option| option["kind"] == kind))
                .and_then(|option| option["optionId"].as_str());
            match option {
                Some(id) => json!({"outcome": {"outcome": "selected", "optionId": id}}),
                None => json!({"outcome": {"outcome": "cancelled"}}),
            }
        } else if answer.skipped {
            json!({"action": "cancel"})
        } else {
            let mut content = serde_json::Map::new();
            let properties = &pending.params["requestedSchema"]["properties"];
            for given in &answer.answers {
                let key = &given.question_id;
                let schema = &properties[key];
                if schema.is_null() {
                    continue;
                }
                if let Some(first) = given.option_ids.first() {
                    let value = if schema["type"] == "array" {
                        json!(given.option_ids)
                    } else {
                        json!(first)
                    };
                    content.insert(key.clone(), value);
                }
                if !given.other_text.is_empty() {
                    let custom = format!("{key}_custom");
                    if properties.get(&custom).is_some() {
                        content.insert(custom, json!(given.other_text));
                    } else if schema["type"] == "string" && choice_options(schema).is_empty() {
                        content.insert(key.clone(), json!(given.other_text));
                    }
                }
            }
            if content.is_empty() {
                json!({"action":"cancel"})
            } else {
                json!({"action": "accept", "content": Value::Object(content)})
            }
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
        if self.setting_model() || self.steering() || !self.held.is_empty() {
            return Err(ChatError::new(
                "chat_not_ready",
                "Wait for pending messages and model changes to finish.",
            ));
        }
        if options.model.is_empty() {
            return Err(ChatError::new(
                "chat_invalid_request",
                "OpenCode's session offers no option but its model.",
            ));
        }
        let model = options.model.clone();
        let previous = self
            .state
            .options
            .as_ref()
            .map(|options| options.model.clone())
            .unwrap_or_default();
        self.model_before_set = Some(previous);
        self.state
            .options
            .get_or_insert_with(Default::default)
            .model = model.clone();
        self.request(
            "session/set_config_option",
            json!({"sessionId": self.session, "configId": "model", "value": model}),
            Asked::ConfigOption,
            out,
        );
        self.publish_state(out);
        Ok(())
    }

    /// One notification of the server's.
    fn notification(&mut self, method: &str, params: Value, out: &mut Out<Job>) {
        match method {
            "session/update" => self.session_update(&params, out),
            "opencode/session/child_update" => self.child_update(&params, out),
            // The server withdrew a request it had put to the user: the card it
            // raised is no longer the agent's question to answer, so it is
            // taken back. An interrupt arrives this way, with the server's own
            // request id (a namespace apart from the chat's turn ids).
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
        // A `session/load` replays before its answer: its updates fill the
        // collected timeline rather than streaming live.
        if self.loading {
            self.replay_update(kind, update);
            return;
        }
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
            "plan" => self.plan_update(update, out),
            "config_option_update" => self.config_option_update(update, out),
            "available_commands_update" => {
                let Some(commands) = update.get("availableCommands").and_then(Value::as_array)
                else {
                    return;
                };
                self.commands = commands
                    .iter()
                    .filter_map(|command| {
                        let name = command.get("name").and_then(Value::as_str)?;
                        Some(v1::ChatCommand {
                            name: name.to_owned(),
                            description: command
                                .get("description")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                            kind: v1::ChatCommandKind::Command.into(),
                            ..Default::default()
                        })
                    })
                    .collect();
                self.publish_catalog(out);
            }
            "session_info_update" => {
                if let Some(title) = update.get("title").and_then(Value::as_str)
                    && !title.is_empty()
                {
                    out.name(title);
                }
            }
            _ => {}
        }
    }

    /// One streamed text update, joined into the item its `messageId` names: an
    /// ACP message is one chat item, and every chunk that shares the id joins
    /// the same item rather than opening a new bubble.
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
        match self.open.get_mut(message_id) {
            Some(item) => {
                item.text.push_str(text);
                out.publish(Change::Delta(v1::ChatItemDelta {
                    item_id: message_id.to_owned(),
                    text_append: text.to_owned(),
                }));
            }
            None => {
                let mut item = items::text(message_id.to_owned(), kind, text.to_owned());
                item.streaming = true;
                item.at_unix_millis = super::now_unix_millis();
                self.open.insert(message_id.to_owned(), item.clone());
                out.publish(Change::Item(item));
            }
        }
    }

    /// One update from a `session/load` replay, folded into the timeline being
    /// collected. A replay re-tells the whole conversation, user messages
    /// included, which a live turn never sends back.
    fn replay_update(&mut self, kind: &str, update: &Value) {
        match kind {
            "user_message_chunk" | "agent_message_chunk" | "agent_thought_chunk" => {
                let Some(id) = update.get("messageId").and_then(Value::as_str) else {
                    return;
                };
                let item_kind = match kind {
                    "user_message_chunk" => Kind::User,
                    "agent_thought_chunk" => Kind::Reasoning,
                    _ => Kind::Assistant,
                };
                let text = update
                    .pointer("/content/text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                replay_text(&mut self.replayed, id, item_kind, text);
            }
            "tool_call" => {
                if let Some(item) = build_tool(update) {
                    self.replayed.push(item);
                }
            }
            "tool_call_update" => {
                let Some(id) = update.get("toolCallId").and_then(Value::as_str) else {
                    return;
                };
                if let Some(item) = self.replayed.iter_mut().find(|item| item.id == id) {
                    apply_tool_update(item, update);
                }
            }
            _ => {}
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

    /// A tool call the agent moves on: its row changes, whole. The command it
    /// runs and the text it returns arrive here, not in the call that opened it.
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

    /// The agent's plan: one row, replaced by each update.
    fn plan_update(&mut self, update: &Value, out: &mut Out<Job>) {
        let Some(entries) = update.get("entries").and_then(Value::as_array) else {
            return;
        };
        let mut text = String::new();
        for entry in entries {
            let Some(content) = entry.get("content").and_then(Value::as_str) else {
                continue;
            };
            let mark = match entry.get("status").and_then(Value::as_str) {
                Some("completed") => "x",
                _ => " ",
            };
            text.push_str(&format!("- [{mark}] {content}\n"));
        }
        if text.is_empty() {
            return;
        }
        let fresh = self.plan.is_none();
        let id = self
            .plan
            .get_or_insert_with(|| {
                self.next_item += 1;
                format!("oc-p{}", self.next_item)
            })
            .clone();
        let mut item = items::text(id, Kind::Assistant, text);
        item.at_unix_millis = super::now_unix_millis();
        if fresh {
            out.publish(Change::Item(item));
        } else {
            out.publish(Change::Updated(item));
        }
    }

    /// One child-session update: the subagent rows.
    fn child_update(&mut self, params: &Value, out: &mut Out<Job>) {
        let Some(child) = params.get("childSessionId").and_then(Value::as_str) else {
            return;
        };
        let title = params
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match params
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
        {
            "status" => {
                let status = params
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let ended = matches!(status, "completed" | "failed" | "interrupted");
                let fresh = !self.agents.contains_key(child);
                let row = self.agents.entry(child.to_owned()).or_default();
                if ended {
                    row.ended = true;
                }
                row.status = status.to_owned();
                let mut item = agent_row(child, title, status, row.tool_uses);
                item.at_unix_millis = super::now_unix_millis();
                if fresh {
                    out.publish(Change::Item(item));
                } else {
                    out.publish(Change::Updated(item));
                }
                self.sync_agents(out);
            }
            "update" => {
                // The child's own tool calls and text, projected into the
                // parent's stream: they move the row, not the timeline.
                let Some(row) = self.agents.get_mut(child) else {
                    return;
                };
                if let Some(inner) = params.get("update")
                    && inner.get("sessionUpdate").and_then(Value::as_str) == Some("tool_call")
                {
                    row.tool_uses += 1;
                }
                let mut item = agent_row(child, title, &row.status, row.tool_uses);
                item.at_unix_millis = super::now_unix_millis();
                out.publish(Change::Updated(item));
            }
            _ => {}
        }
    }

    /// The running subagents as the state's background tasks.
    fn sync_agents(&mut self, out: &mut Out<Job>) {
        let running: Vec<v1::ChatBackgroundTask> = self
            .agents
            .iter()
            .filter(|(_, row)| !row.ended)
            .map(|(id, _)| v1::ChatBackgroundTask {
                id: id.clone(),
                kind: v1::ChatTaskKind::Subagent.into(),
                description: String::new(),
                stoppable: false,
                ..Default::default()
            })
            .collect();
        self.state.background = running;
        self.publish_state(out);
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
        let mut item = items::text(format!("oc-n{}", self.next_item), Kind::Notice, text);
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
        self.state.pending = self.pending.front().map(pending_request);
        self.state.native_session_id.clone_from(&self.session);
        self.state.pane_id = out.pane_id().to_owned();
        self.state.adapter_id = ADAPTER_ID.to_owned();
        out.publish(Change::State(self.state.clone()));
        // The pane runs `opencode acp`, which loads no TUI plugin: these
        // synthetic hooks are the only thing the agents sidebar and History
        // hear. Each phase change is reported once, on the edge, under a name
        // the adapter's table maps (anything else lands as Unknown), carrying
        // the session id History lists agents by. `PermissionRequest` is the
        // one read as Blocked; `Stop` closes the turn.
        if self.ready && !self.session.is_empty() {
            let event = match turn {
                Turn::Waiting => Some("PermissionRequest"),
                Turn::Working => Some(
                    if matches!(
                        self.reported_hook,
                        Some("PermissionRequest" | "PostToolUse")
                    ) {
                        // The card was answered or withdrawn: the turn goes
                        // on with the work it stopped for.
                        "PostToolUse"
                    } else {
                        "UserPromptSubmit"
                    },
                ),
                Turn::Idle => Some(
                    if matches!(self.reported_hook, None | Some("SessionStart")) {
                        "SessionStart"
                    } else {
                        "Stop"
                    },
                ),
                // The three phases above are all the dialect publishes.
                _ => None,
            };
            if let Some(event) = event.filter(|event| Some(*event) != self.reported_hook) {
                self.reported_hook = Some(event);
                out.report(json!({
                    "hook_event_name": event,
                    "session_id": self.session,
                }));
            }
        }
    }
}

/// One subagent's row, whole. `status` is the child's own last word: empty
/// while it runs, then `completed`, `failed`, or `interrupted`. A child the
/// interrupt caught shows as failed: it did not finish, and a row that reads
/// as success would claim it did.
fn agent_row(child: &str, title: &str, status: &str, tool_uses: u32) -> v1::ChatItem {
    let ended = matches!(status, "completed" | "failed" | "interrupted");
    let tool_status = match status {
        "completed" => Status::Ok,
        "failed" | "interrupted" => Status::Failed,
        _ => Status::Running,
    };
    v1::ChatItem {
        id: child.to_owned(),
        kind: Kind::Tool.into(),
        tool: Some(v1::ChatTool {
            kind: ToolKind::Subagent.into(),
            title: "agent".to_owned(),
            detail: title.to_owned(),
            status: tool_status.into(),
            activity: if ended {
                "done".to_owned()
            } else {
                "running".to_owned()
            },
            tool_uses,
            ..Default::default()
        }),
        at_unix_millis: super::now_unix_millis(),
        ..Default::default()
    }
}

/// A form field's preset choices, wherever its schema puts them: an `enum` of
/// strings, or `oneOf`/`anyOf` entries that each name a `const` (with an
/// optional `title` to show in its place).
fn choice_options(schema: &Value) -> Vec<v1::ChatOption> {
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        return values
            .iter()
            .filter_map(Value::as_str)
            .map(|value| v1::ChatOption {
                id: value.to_owned(),
                label: value.to_owned(),
                ..Default::default()
            })
            .collect();
    }
    for combinator in ["oneOf", "anyOf"] {
        if let Some(entries) = schema.get(combinator).and_then(Value::as_array) {
            let options: Vec<v1::ChatOption> = entries
                .iter()
                .filter_map(|entry| {
                    let value = entry.get("const").and_then(Value::as_str)?;
                    let label = entry
                        .get("title")
                        .and_then(Value::as_str)
                        .filter(|title| !title.is_empty())
                        .unwrap_or(value);
                    Some(v1::ChatOption {
                        id: value.to_owned(),
                        label: label.to_owned(),
                        description: entry["description"].as_str().unwrap_or_default().to_owned(),
                    })
                })
                .collect();
            if !options.is_empty() {
                return options;
            }
        }
    }
    Vec::new()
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

/// What the row acted on: the call's input, in a line.
fn tool_detail(update: &Value) -> Option<String> {
    for field in ["rawInput", "input"] {
        if let Some(value) = update.get(field) {
            let text = match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            let one_line = text.lines().next().unwrap_or_default().trim().to_owned();
            if !one_line.is_empty() {
                return Some(one_line.chars().take(200).collect());
            }
        }
    }
    None
}

fn apply_status(item: &mut v1::ChatItem, status: &str) {
    item.tool.as_mut().expect("a tool item").status = status_of(status).into();
}

fn status_of(status: &str) -> Status {
    match status {
        "completed" => Status::Ok,
        "failed" => Status::Failed,
        _ => Status::Running,
    }
}

/// A `tool_call` as a fresh row. The call names only the tool and its folder;
/// the command itself arrives later, on the first `tool_call_update`.
fn build_tool(update: &Value) -> Option<v1::ChatItem> {
    let tool_call_id = update.get("toolCallId").and_then(Value::as_str)?;
    let named = update
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let (kind, title, detail) = if named == "delegate_task" {
        (
            ToolKind::Subagent,
            "agent".to_owned(),
            delegate_detail(update),
        )
    } else {
        let kind = tool_kind(
            update
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
        (
            kind,
            tool_verb(kind).to_owned(),
            tool_detail(update).unwrap_or_default(),
        )
    };
    let mut item = items::tool(tool_call_id, kind, &title, detail);
    if kind == ToolKind::Subagent
        && let Some(tool) = item.tool.as_mut()
    {
        tool.agent_type = "OpenCode".to_owned();
    }
    item.at_unix_millis = super::now_unix_millis();
    apply_status(
        &mut item,
        update
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    Some(item)
}

/// What a delegated task row says it was asked: the title when one was
/// given, else the first line of the task.
fn delegate_detail(update: &Value) -> String {
    for field in ["rawInput", "input"] {
        let Some(value) = update.get(field) else {
            continue;
        };
        let value = match value {
            Value::String(text) => serde_json::from_str::<Value>(text).unwrap_or(Value::Null),
            other => other.clone(),
        };
        let title = value
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        if !title.is_empty() {
            return title.chars().take(200).collect();
        }
        let task = value
            .get("task")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let line = task.lines().next().unwrap_or_default().trim();
        if !line.is_empty() {
            return line.chars().take(200).collect();
        }
    }
    tool_detail(update).unwrap_or_default()
}

/// Folds a `tool_call_update` into an existing row: its status, the command it
/// runs (the update's `title`, which the call left bare), and its output.
/// Output sits under `content[0].content.text`, not one level higher. Returns
/// whether the row moved, so an unchanged one is not republished.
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
        tool.output_preview = bounded.clone();
        changed = true;
        if tool.kind == i32::from(ToolKind::Subagent)
            && let Ok(parsed) = serde_json::from_str::<Value>(&bounded)
        {
            if let Some(child) = parsed.get("childPaneId").and_then(Value::as_str) {
                tool.child_pane_id = child.to_owned();
                tool.result_summary = "delegated".to_owned();
            }
            if let Some(task) = parsed.get("taskId").and_then(Value::as_str) {
                tool.task_id = task.to_owned();
            }
        }
    } else if update.get("status").and_then(Value::as_str) == Some("failed") {
        // A failed call says why under `rawOutput.error`, where its
        // `content` can be bare: the row shows the reason, not nothing.
        if let Some(error) = update.pointer("/rawOutput/error").and_then(Value::as_str) {
            let bounded: String = error.chars().take(16 * 1024).collect();
            tool.output_truncated = error.chars().count() > 16 * 1024;
            tool.output_preview = bounded;
            changed = true;
        }
    }
    changed
}

/// Joins a replayed text chunk into the timeline: an item the id already seen
/// grows, one not yet seen begins the run.
fn replay_text(items: &mut Vec<v1::ChatItem>, id: &str, kind: Kind, text: &str) {
    if text.is_empty() && kind != Kind::Assistant {
        return;
    }
    match items.iter_mut().find(|item| item.id == id) {
        Some(item) => item.text.push_str(text),
        None => {
            let mut item = items::text(id.to_owned(), kind, text.to_owned());
            item.streaming = true;
            item.at_unix_millis = super::now_unix_millis();
            items.push(item);
        }
    }
}

/// One of the server's requests as the chat's pending request.
fn pending_request(pending: &Pending) -> v1::ChatPendingRequest {
    let request_id = pending
        .id
        .as_u64()
        .map(|id| id.to_string())
        .unwrap_or_else(|| pending.id.as_str().unwrap_or_default().to_owned());
    if pending.method == "session/request_permission" {
        let tool_call = pending.params.get("toolCall").unwrap_or(&Value::Null);
        let title = tool_call
            .get("title")
            .and_then(Value::as_str)
            .filter(|title| !title.is_empty())
            .or_else(|| tool_call.get("name").and_then(Value::as_str))
            .unwrap_or("An action");
        let mut detail = tool_call
            .get("rawInput")
            .map(Value::to_string)
            .unwrap_or_default();
        const CUT: &str = "… [truncated]";
        if super::cut(&mut detail, super::MAX_DETAIL_BYTES - CUT.len()) {
            detail.push_str(CUT);
        }
        return v1::ChatPendingRequest {
            request_id,
            kind: v1::ChatRequestKind::Permission.into(),
            title: title.to_owned(),
            detail,
            ..Default::default()
        };
    }
    // An elicitation: its schema's properties are the questions.
    let message = pending
        .params
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let mut questions = Vec::new();
    if let Some(properties) = pending
        .params
        .pointer("/requestedSchema/properties")
        .and_then(Value::as_object)
    {
        for (key, property) in properties {
            // A `<key>_custom` sibling is not a question of its own: it is the
            // free-text escape the agent left beside `<key>`. It is dropped
            // here and read as that question's `allow_other` below.
            if let Some(base) = key.strip_suffix("_custom")
                && properties.contains_key(base)
            {
                continue;
            }
            // A single answer names its choices beside the field; an array
            // carries them one level down, under `items`.
            let source = match property.get("type").and_then(Value::as_str) {
                Some("array") => property.get("items").unwrap_or(property),
                _ => property,
            };
            let options = choice_options(source);
            let plain_text = options.is_empty() && property["type"] == "string";
            let allow_other = plain_text || properties.contains_key(&format!("{key}_custom"));
            if options.is_empty() && !allow_other {
                questions.clear();
                break;
            }
            questions.push(v1::ChatQuestion {
                id: key.clone(),
                header: property["title"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(key)
                    .chars()
                    .take(24)
                    .collect(),
                prompt: property
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or(key)
                    .to_owned(),
                options,
                multi_select: property.get("type").and_then(Value::as_str) == Some("array"),
                allow_other,
            });
        }
    }
    v1::ChatPendingRequest {
        request_id,
        kind: v1::ChatRequestKind::Question.into(),
        title: if message.is_empty() {
            "A question".to_owned()
        } else {
            message
        },
        questions,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests;
