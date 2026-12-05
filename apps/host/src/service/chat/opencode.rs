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
    (&["--session"], Takes::One),
    (&["--model"], Takes::One),
    // Of the terminal alone.
    (&["--port"], Takes::One),
    (&["--hostname"], Takes::One),
    (&["--continue"], Takes::Nothing),
    (&["--help"], Takes::Nothing),
    (&["--version"], Takes::Nothing),
];

/// First words that make `opencode` something other than the TUI this chats
/// with: a server, a subcommand, or the minimal interface.
const SUBCOMMANDS: &[&str] = &[
    "acp", "serve", "auth", "upgrade", "unstable", "models", "agent", "mcp", "db", "export",
    "import", "stats", "web", "help",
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
            permission: true,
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
        let mut words = read.positional.iter().map(String::as_str);
        if words.any(|word| SUBCOMMANDS.contains(&word)) {
            return None;
        }
        // A project directory as the first word is the terminal's own; the
        // chat reads no positionals.
        if words.next().is_some() {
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

    fn terminal_options(&self, options: &v1::ChatOptions) -> Vec<String> {
        let mut arguments = Vec::new();
        if !options.model.is_empty() {
            arguments.extend(["--model".to_owned(), options.model.clone()]);
        }
        arguments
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
    Steer(Steered),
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
        item.rewindable = !queued;
        item
    }
}

/// A message steered into the turn that runs.
struct Steered {
    held: Held,
    /// OpenCode took it into the turn.
    taken: bool,
}

/// One subagent's row, as the child updates describe it.
#[derive(Default)]
struct AgentRow {
    /// The child session's id, which is the row's item id.
    ended: bool,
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
    next_request: u64,
    asked: BTreeMap<u64, Asked>,
    held: VecDeque<Held>,
    steered: Vec<Steered>,
    /// The prompt that runs, when one runs.
    turn: Option<Value>,
    stop_wanted: bool,
    state: v1::ChatState,
    pending: VecDeque<Pending>,
    reported_blocked: bool,
    config_options: Vec<Value>,
    commands: Vec<v1::ChatCommand>,
    models: Vec<v1::ChatModel>,
    /// The assistant item the current turn's text is streaming into.
    assistant: Option<String>,
    /// The reasoning item the current turn's thoughts are streaming into.
    reasoning: Option<String>,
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

    fn connected(&mut self, tag: &Tag, out: &mut Out<Job>) {
        self.launch = tag.launch.clone();
        self.cwd.clone_from(&tag.cwd);
        self.session.clone_from(&tag.session);
        self.noted = !self.session.is_empty();
        self.ready = false;
        self.asked.clear();
        self.pending.clear();
        // What was sent over the link that is gone, the session's record says
        // again. What is still held has not been sent, and waits on.
        self.steered.clear();
        self.turn = None;
        self.stop_wanted = false;
        self.assistant = None;
        self.reasoning = None;
        self.reported_blocked = false;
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
        match command {
            SessionCommand::Send {
                text,
                item_id,
                attachments,
            } => self.send(text, item_id, attachments, out),
            SessionCommand::Interrupt => {
                if self.turn.is_none() {
                    return Err(ChatError::new(
                        "chat_turn_busy",
                        "There is no turn running to stop.",
                    ));
                }
                self.stop_wanted = true;
                self.notify("session/cancel", json!({"sessionId": self.session}), out);
                Ok(())
            }
            SessionCommand::SendNow => {
                // The queued messages are answered by the turn that ends:
                // cancel what runs, and the replay of held messages follows
                // its answer.
                if self.turn.is_some() {
                    self.stop_wanted = true;
                    self.notify("session/cancel", json!({"sessionId": self.session}), out);
                    Ok(())
                } else if let Some(held) = self.held.front().cloned() {
                    self.held.pop_front();
                    self.prompt(held, false, out);
                    Ok(())
                } else {
                    Err(ChatError::new(
                        "chat_turn_busy",
                        "There is nothing queued to answer now.",
                    ))
                }
            }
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
        self.ready = false;
        self.turn = None;
        self.finalize_open(out);
        self.reported_blocked = false;
        self.state.connection = Connection::Connecting.into();
        self.publish_state(out);
    }

    fn ended(&mut self, failure: &str, out: &mut Out<Job>) {
        if self.ended {
            return;
        }
        self.ended = true;
        self.ready = false;
        self.turn = None;
        self.state.connection = if failure.is_empty() {
            Connection::Ended
        } else {
            Connection::Failed
        }
        .into();
        self.state.failure = failure.to_owned();
        self.publish_state(out);
    }
}

impl OpenCode {
    fn request(&mut self, method: &str, params: Value, asked: Asked, out: &mut Out<Job>) {
        self.next_request += 1;
        let id = Value::from(self.next_request);
        self.asked.insert(self.next_request, asked);
        out.send(
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string(),
        );
    }

    fn notify(&mut self, method: &str, params: Value, out: &mut Out<Job>) {
        out.send(json!({"jsonrpc": "2.0", "method": method, "params": params}).to_string());
    }

    /// One of the host's requests was answered.
    fn answered(&mut self, payload: &Value, out: &mut Out<Job>) {
        let Some(id) = payload.get("id").and_then(Value::as_u64) else {
            return;
        };
        let Some(asked) = self.asked.remove(&id) else {
            return;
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
                Asked::Prompt => {
                    self.turn = None;
                    self.finalize_open(out);
                    self.notice(out, message);
                    self.after_turn(false, out);
                }
                Asked::Steer(steered) => {
                    // The message could not join the turn: it waits again.
                    self.held.push_front(steered.held);
                    self.replay_held(out);
                }
                _ => {}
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
            Asked::Prompt => self.prompt_answered(result, out),
            Asked::Steer(mut steered) => {
                steered.taken = result.get("outcome").and_then(Value::as_str) == Some("injected");
                if steered.taken {
                    self.steered.push(steered);
                } else {
                    // `promptRequired`: no turn runs; the message opens one.
                    self.held.push_front(steered.held);
                    self.replay_held(out);
                }
            }
            Asked::ConfigOption => self.config_options_opened(result, out),
        }
    }

    /// The conversation the pane's launch names, or a new one.
    fn open_session(&mut self, out: &mut Out<Job>) {
        let mcp = json!({"cwd": self.cwd, "mcpServers": []});
        match &self.launch.resume {
            Resume::Session { id, .. } if !id.is_empty() => {
                self.session = id.to_owned();
                let mut params = mcp.clone();
                params["sessionId"] = Value::String(id.clone());
                self.request("session/load", params, Asked::Session, out);
            }
            Resume::Latest => {
                self.request("session/list", mcp, Asked::Latest, out);
            }
            _ => {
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
        self.config_options_opened(result, out);
        self.ready = true;
        self.state.connection = Connection::Ready.into();
        if !self.noted && !self.session.is_empty() {
            self.noted = true;
            out.job(Job::Tag {
                pane_id: out.pane_id().to_owned(),
                session: self.session.clone(),
            });
        }
        self.publish_state(out);
        self.replay_held(out);
    }

    fn config_options_opened(&mut self, result: Value, out: &mut Out<Job>) {
        self.config_options = result
            .get("configOptions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        self.models.clear();
        let mut model = String::new();
        for option in &self.config_options {
            if option.get("id").and_then(Value::as_str) != Some("model") {
                continue;
            }
            model = option
                .get("currentValue")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if let Some(options) = option.get("options").and_then(Value::as_array) {
                for choice in options {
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
        self.publish_catalog(out);
    }

    fn publish_catalog(&mut self, out: &mut Out<Job>) {
        out.publish(Change::Catalog(v1::ChatCatalog {
            capabilities: Some(self.provider_capabilities()),
            models: self.models.clone(),
            commands: self.commands.clone(),
            ..Default::default()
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
                "chat_message_duplicate",
                "The message is empty.",
            ));
        }
        let held = Held {
            text,
            item_id,
            attachments,
        };
        if !self.ready {
            if self.held.len() >= MAX_HELD {
                return Err(ChatError::new(
                    "chat_queue_full",
                    "Too many messages are waiting.",
                ));
            }
            out.publish(Change::Item(held.item(true)));
            self.held.push_back(held);
            return Ok(());
        }
        if self.turn.is_some() {
            // A turn runs: steer it, which never starts one of its own.
            if self.held.len() + self.steered.len() >= MAX_HELD {
                return Err(ChatError::new(
                    "chat_queue_full",
                    "Too many messages are waiting.",
                ));
            }
            out.publish(Change::Item(held.item(true)));
            let steered = held.clone();
            self.request(
                "_session/steering",
                json!({"sessionId": self.session, "prompt": self.prompt_parts(&held)}),
                Asked::Steer(Steered {
                    held: steered,
                    taken: false,
                }),
                out,
            );
            return Ok(());
        }
        self.prompt(held, false, out);
        Ok(())
    }

    /// Send one held message as the turn that opens.
    fn prompt(&mut self, held: Held, queued: bool, out: &mut Out<Job>) {
        out.publish(Change::Item(held.item(queued)));
        self.assistant = None;
        self.reasoning = None;
        self.plan = None;
        self.turn = Some(Value::Null);
        self.request(
            "session/prompt",
            json!({
                "sessionId": self.session,
                "prompt": self.prompt_parts(&held),
            }),
            Asked::Prompt,
            out,
        );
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
                    parts.push(json!({
                        "type": "resource_link",
                        "uri": format!("file://{}", attachment.path),
                        "name": attachment.name,
                    }));
                }
            }
        }
        parts
    }

    /// `session/prompt` answered: the turn ended.
    fn prompt_answered(&mut self, result: Value, out: &mut Out<Job>) {
        self.turn = None;
        let stopped = self.stop_wanted;
        self.stop_wanted = false;
        self.finalize_open(out);
        self.state.turns_ended += 1;
        if result.get("stopReason").and_then(Value::as_str) == Some("cancelled") {
            self.notice(out, "Interrupted");
        }
        self.after_turn(stopped, out);
    }

    /// What follows the turn that ended: the steered message that never joined
    /// it goes back to the front, and the held messages open the next turn.
    fn after_turn(&mut self, stopped: bool, out: &mut Out<Job>) {
        for steered in self.steered.drain(..) {
            if steered.taken && stopped {
                self.held.push_front(steered.held);
            } else {
                // The turn read it: the message is no longer waiting.
                let mut item = steered.held.item(false);
                item.queued = false;
                out.publish(Change::Updated(item));
            }
        }
        self.replay_held(out);
        self.publish_state(out);
    }

    /// Send what waits, one message per turn.
    fn replay_held(&mut self, out: &mut Out<Job>) {
        if !self.ready || self.turn.is_some() {
            return;
        }
        if let Some(held) = self.held.pop_front() {
            self.prompt(held, false, out);
        }
    }

    /// One of the server's requests.
    fn asked_by_server(&mut self, method: &str, id: Value, params: Value, out: &mut Out<Job>) {
        match method {
            "session/request_permission" | "elicitation/create" => {
                self.pending.push_back(Pending {
                    id: id.clone(),
                    method: method.to_owned(),
                    params: params.clone(),
                });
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
            let option_id = if answer.allow { "once" } else { "reject" };
            json!({"outcome": {"outcome": "selected", "optionId": option_id}})
        } else if answer.skipped {
            json!({"action": "cancel"})
        } else {
            let mut content = serde_json::Map::new();
            for given in &answer.answers {
                let values: Vec<Value> = given
                    .option_ids
                    .iter()
                    .map(|id| Value::String(id.clone()))
                    .collect();
                let value = if values.len() == 1 {
                    values.into_iter().next().expect("one")
                } else {
                    Value::Array(values)
                };
                content.insert(given.question_id.clone(), value);
            }
            if !given_other(&answer).is_empty() {
                // A typed answer beside the options joins the content as text.
                content.insert(
                    "other".to_owned(),
                    Value::String(given_other(&answer).to_owned()),
                );
            }
            json!({"action": "accept", "content": Value::Object(content)})
        };
        out.send(json!({"jsonrpc": "2.0", "id": pending.id, "result": result}).to_string());
        if self.pending.is_empty() {
            self.reported_blocked = false;
        }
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
        if options.model.is_empty() {
            return Err(ChatError::new(
                "chat_invalid_request",
                "OpenCode's session offers no option but its model.",
            ));
        }
        let model = options.model.clone();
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
        match kind {
            "agent_message_chunk" => {
                let text = update
                    .pointer("/content/text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if text.is_empty() {
                    return;
                }
                let id = self.assistant_item(out);
                self.stream_delta(&id, text, out);
            }
            "thought_chunk" => {
                let text = update
                    .pointer("/content/text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if text.is_empty() {
                    return;
                }
                let id = self.reasoning_item(out);
                self.stream_delta(&id, text, out);
            }
            "tool_call" => self.tool_call(update, out),
            "tool_call_update" => self.tool_call_update(update, out),
            "plan" => self.plan_update(update, out),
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
                if let Some(title) = update.get("title").and_then(Value::as_str) {
                    if !title.is_empty() {
                        out.name(title);
                    }
                }
            }
            _ => {}
        }
    }

    /// The assistant item the turn's text streams into, created on first use.
    fn assistant_item(&mut self, out: &mut Out<Job>) -> String {
        if let Some(id) = &self.assistant {
            return id.clone();
        }
        self.streaming_item(Kind::Assistant, "oc-a", out)
    }

    fn reasoning_item(&mut self, out: &mut Out<Job>) -> String {
        if let Some(id) = &self.reasoning {
            return id.clone();
        }
        self.streaming_item(Kind::Reasoning, "oc-r", out)
    }

    fn streaming_item(&mut self, kind: Kind, prefix: &str, out: &mut Out<Job>) -> String {
        self.next_item += 1;
        let id = format!("{prefix}{}", self.next_item);
        let mut item = items::text(id.clone(), kind, String::new());
        item.streaming = true;
        item.at_unix_millis = super::now_unix_millis();
        self.open.insert(id.clone(), item.clone());
        out.publish(Change::Item(item));
        id
    }

    /// One streamed text delta, kept in the open copy so the turn can end it.
    fn stream_delta(&mut self, id: &str, text: &str, out: &mut Out<Job>) {
        if let Some(item) = self.open.get_mut(id) {
            item.text.push_str(text);
        }
        out.publish(Change::Delta(v1::ChatItemDelta {
            item_id: id.to_owned(),
            text_append: text.to_owned(),
        }));
    }

    /// A tool call the agent starts: one row, as ACP names it.
    fn tool_call(&mut self, update: &Value, out: &mut Out<Job>) {
        let Some(tool_call_id) = update.get("toolCallId").and_then(Value::as_str) else {
            return;
        };
        let kind = tool_kind(
            update
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
        let title = update
            .get("title")
            .and_then(Value::as_str)
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| tool_verb(kind));
        let detail = tool_detail(update);
        let mut item = items::tool(tool_call_id, kind, title, detail);
        item.at_unix_millis = super::now_unix_millis();
        apply_status(
            &mut item,
            update
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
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
        let mut changed = false;
        if let Some(status) = update.get("status").and_then(Value::as_str) {
            apply_status(&mut item, status);
            changed = true;
        }
        if let Some(title) = update
            .get("title")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
        {
            item.tool.as_mut().expect("set").title = title.to_owned();
            changed = true;
        }
        if let Some(output) = update
            .get("rawOutput")
            .and_then(Value::as_str)
            .or_else(|| update.pointer("/content/0/text").and_then(Value::as_str))
        {
            let tool = item.tool.as_mut().expect("set");
            let bounded: String = output.chars().take(16 * 1024).collect();
            tool.output_preview = bounded;
            tool.output_truncated = output.len() > 16 * 1024;
            changed = true;
        }
        if changed {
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
                let mut item = agent_row(child, title, ended, row.tool_uses);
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
                if let Some(inner) = params.get("update") {
                    if inner.get("sessionUpdate").and_then(Value::as_str) == Some("tool_call") {
                        row.tool_uses += 1;
                    }
                }
                let mut item = agent_row(child, title, row.ended, row.tool_uses);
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
        self.assistant = None;
        self.reasoning = None;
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
        } else if self.turn.is_some() {
            Turn::Working
        } else {
            Turn::Idle
        };
        self.state.turn = turn.into();
        self.state.pending = self.pending.front().map(|pending| pending_request(pending));
        self.state.native_session_id.clone_from(&self.session);
        self.state.pane_id = out.pane_id().to_owned();
        self.state.adapter_id = ADAPTER_ID.to_owned();
        out.publish(Change::State(self.state.clone()));
        // The pane runs `opencode acp`, which loads no TUI plugin: the
        // synthetic hooks are what the agents sidebar hears.
        let blocked = turn == Turn::Waiting;
        if blocked != self.reported_blocked && !self.session.is_empty() {
            self.reported_blocked = blocked;
            let payload = if blocked {
                json!({"hook_event_name": "PreToolUse", "tool_name": "request_user_input"})
            } else if turn == Turn::Idle {
                json!({"hook_event_name": "Stop"})
            } else {
                json!({"hook_event_name": "PostToolUse"})
            };
            let mut payload = payload;
            payload["session_id"] = Value::String(self.session.clone());
            out.report(payload);
        }
    }
}

/// One subagent's row, whole.
fn agent_row(child: &str, title: &str, ended: bool, tool_uses: u32) -> v1::ChatItem {
    let status = if ended { Status::Ok } else { Status::Running };
    v1::ChatItem {
        id: child.to_owned(),
        kind: Kind::Tool.into(),
        tool: Some(v1::ChatTool {
            kind: ToolKind::Subagent.into(),
            title: "agent".to_owned(),
            detail: title.to_owned(),
            status: status.into(),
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

/// The first typed answer, when one was given beside the options.
fn given_other(answer: &v1::ChatAnswer) -> &str {
    answer
        .answers
        .iter()
        .filter_map(|given| (!given.other_text.is_empty()).then_some(given.other_text.as_str()))
        .next()
        .unwrap_or_default()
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
fn tool_detail(update: &Value) -> String {
    for field in ["rawInput", "input"] {
        if let Some(value) = update.get(field) {
            let text = match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            let one_line = text.lines().next().unwrap_or_default().trim().to_owned();
            if !one_line.is_empty() {
                return one_line.chars().take(200).collect();
            }
        }
    }
    String::new()
}

fn apply_status(item: &mut v1::ChatItem, status: &str) {
    let tool = item.tool.as_mut().expect("a tool item");
    tool.status = match status {
        "completed" => Status::Ok,
        "failed" => Status::Failed,
        _ => Status::Running,
    }
    .into();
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
        return v1::ChatPendingRequest {
            request_id,
            kind: v1::ChatRequestKind::Permission.into(),
            title: title.to_owned(),
            detail: tool_call
                .get("rawInput")
                .map(|input| input.to_string())
                .unwrap_or_default()
                .chars()
                .take(400)
                .collect(),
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
            let options: Vec<v1::ChatOption> = property
                .get("enum")
                .and_then(Value::as_array)
                .map(|values| {
                    values
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|value| v1::ChatOption {
                            id: value.to_owned(),
                            label: value.to_owned(),
                            ..Default::default()
                        })
                        .collect()
                })
                .unwrap_or_default();
            questions.push(v1::ChatQuestion {
                id: key.clone(),
                header: key.chars().take(24).collect(),
                prompt: property
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or(key)
                    .to_owned(),
                options,
                multi_select: property.get("type").and_then(Value::as_str) == Some("array"),
                allow_other: true,
                ..Default::default()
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
