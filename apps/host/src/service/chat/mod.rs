//! Chat mode's host runtime (docs/design/chat-plan.md §3).
//!
//! One process-global `ChatRuntime` holds a session per chat pane: its state,
//! its catalog and a bounded timeline. A provider reports changes through a
//! `ChatSink`; the runtime applies each one, numbers it with the pane's next
//! revision, and sends it to the connections that opened that pane and to no
//! others. Every string and list that crosses the wire is cut to a bound here,
//! so no provider has to remember to.
//!
//! A chat pane is a tmux pane tagged with its adapter (`pane.rs`). The agent
//! in it talks to the daemon over a unix socket (`session.rs`), and what it
//! says is turned into the wire's items by its provider (`claude.rs`,
//! `codex.rs`). `convert.rs` is how a pane becomes one: in Chat mode, an
//! agent started in a terminal is started again in its pane as a chat.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
    time::Duration,
};

use prost::Message as _;
use serde::{Deserialize, Serialize};
use tmux_agent_protocol::v1;

use super::events::{Delivery, send_control_event_to, send_required_control_event_to};
use super::snapshot::{load_sidecar, save_sidecar};
use super::{agents::adapters::fork_name, topology::agent_title_suffix};

mod attach;
mod claude;
mod codex;
mod convert;
mod delegate;
mod items;
mod naming;
mod opencode;
pub(crate) mod pane;
mod processes;
mod provider;
mod scripted;
mod session;
mod sync;
mod terminal_commands;
#[cfg(test)]
mod tests;
mod websocket;

pub(crate) use attach::{Attached, admit as admit_attachments};
pub(crate) use convert::{
    agent_hooked, agent_program, agents_detected, open_delegate, open_delegate_cross, open_fork,
};
pub(crate) use delegate::{
    cancel_children, claude_mcp_config_path, delegate, stop_task, task_cancel, task_status,
};
pub(crate) use pane::{ADAPTER as CHAT_OPTION, SIDE as SIDE_OPTION};
use provider::{Change, ChatProvider, ChatSession, ChatSink};
pub(crate) use provider::{ChatError, SessionCommand};
pub(crate) use terminal_commands::terminal_commands;

/// The most items one older page carries.
const MAX_PAGE_ITEMS: usize = 200;
/// How long an ended chat's agent has to go: `chat-pipe` gives it three
/// seconds before it kills it.
const END_WAIT: Duration = Duration::from_secs(5);
/// The most a page's items weigh, so the frame that carries them stays far
/// under `MAX_FRAME_BYTES`. One item always fits.
// Leave room for a maximum-size message and its immediate context while
// staying within the request timeout on a 256 kbit/s connection.
const MAX_PAGE_BYTES: usize = MAX_ITEM_TEXT_BYTES + MAX_SNAPSHOT_BYTES;
/// Compact initial window. Preserve active turn controls within a page.
/// A single long reply always fits.
const MAX_SNAPSHOT_ITEMS: usize = 50;
const MAX_SNAPSHOT_BYTES: usize = 32 * 1024;
/// The most text one item holds; text past it is dropped.
const MAX_ITEM_TEXT_BYTES: usize = 256 * 1024;
/// The most of a tool's output an item carries.
const MAX_OUTPUT_PREVIEW_BYTES: usize = 16 * 1024;
/// The most a tool's or a pending request's `detail` holds: a command line can
/// be a whole heredoc.
const MAX_DETAIL_BYTES: usize = 16 * 1024;
const MAX_PATH_BYTES: usize = 4096;
/// The most any other string holds: a title, a label, a description, an id.
const MAX_LABEL_BYTES: usize = 1024;
/// The longest item id. An item with a longer one is dropped, since a cut id
/// would name a different item.
const MAX_ID_BYTES: usize = 128;
const MAX_QUESTIONS: usize = 8;
const MAX_QUESTION_OPTIONS: usize = 16;
const MAX_MODELS: usize = 64;
const MAX_MODEL_EFFORTS: usize = 16;
const MAX_COMMANDS: usize = 256;
/// The background tasks a state lists.
const MAX_BACKGROUND_TASKS: usize = 64;
/// The most an ANSWER's payload weighs.
const MAX_ANSWER_BYTES: usize = 64 * 1024;
/// The most items a pane's timeline holds, and the most their text weighs; the
/// oldest are dropped past either.
const MAX_TIMELINE_ITEMS: usize = 2_000;
const MAX_TIMELINE_BYTES: usize = 32 * 1024 * 1024;
/// The longest title a chat takes from a message, in characters.
const MAX_TITLE_CHARS: usize = 60;
/// The longest name of the provider's own it takes: a fork's is its source's
/// title and a suffix, and is not to be cut back to that title.
const MAX_NAME_CHARS: usize = 120;

const SETTINGS_LABEL: &str = "settings";

/// The host state directory's `settings.json`.
#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Settings {
    /// "chat", or anything else for the terminal.
    agent_mode: String,
}

type SharedSession = Arc<Mutex<Box<dyn ChatSession>>>;

struct Pane {
    sync: sync::SyncState,
    revision: u64,
    state: v1::ChatState,
    catalog: v1::ChatCatalog,
    /// Oldest first.
    items: Vec<v1::ChatItem>,
    /// The timeline has dropped its oldest items.
    trimmed: bool,
    /// The provider's own name for the conversation, when it has one.
    name: String,
    /// What the pane was last titled.
    title: String,
    /// The connections that opened this pane.
    subscribers: BTreeSet<u64>,
    /// Absent only while the provider is connecting.
    session: Option<SharedSession>,
}

/// What a fork of a chat's conversation starts from.
pub(crate) struct Conversation {
    pub(crate) adapter_id: String,
    /// The agent's own id for the conversation.
    pub(crate) native_session_id: String,
    /// The folder the agent works in.
    pub(crate) folder: String,
    /// The agent's own options for the model and permissions the chat is
    /// set to, so that a fork starts as its source is.
    pub(crate) arguments: Vec<String>,
}

/// One pane of one tmux server. A pane id is only unique within its server.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct PaneKey {
    pub(crate) server_identity: String,
    pub(crate) pane_id: String,
}

/// Every chat pane.
#[derive(Default)]
pub(super) struct Panes(BTreeMap<PaneKey, Pane>);

pub(crate) struct ChatRuntime {
    providers: BTreeMap<&'static str, Arc<dyn ChatProvider>>,
    panes: Arc<Mutex<Panes>>,
    delegates: Arc<Mutex<delegate::Delegates>>,
    settings_path: PathBuf,
    /// The stored agent mode, read from `settings_path` on first use.
    mode: Mutex<Option<v1::ChatAgentMode>>,
    /// When this daemon was last told to turn Chat mode on. An agent older
    /// than that was started in a terminal on purpose, and stays one.
    chat_since: Mutex<Option<std::time::Instant>>,
}

static GLOBAL: OnceLock<ChatRuntime> = OnceLock::new();

impl ChatRuntime {
    pub(crate) fn global() -> &'static Self {
        GLOBAL.get_or_init(|| {
            // Tests share this one runtime: they get the scripted provider
            // without its pauses, and a state directory that is not the real
            // one.
            let (state_dir, step) = if cfg!(test) {
                let name = format!("muxflow-host-test-{}", std::process::id());
                (std::env::temp_dir().join(name), Duration::ZERO)
            } else {
                (crate::paths::state_dir(), scripted::STEP)
            };
            let switch = std::env::var_os(scripted::SWITCH);
            let providers = registered_providers(cfg!(test), switch.as_deref(), step);
            Self::new(state_dir.join("settings.json"), providers)
        })
    }

    fn new(settings_path: PathBuf, providers: Vec<Arc<dyn ChatProvider>>) -> Self {
        Self {
            providers: providers
                .into_iter()
                .map(|provider| (provider.adapter_id(), provider))
                .collect(),
            panes: Arc::default(),
            delegates: Arc::default(),
            settings_path,
            mode: Mutex::new(None),
            chat_since: Mutex::new(None),
        }
    }

    fn provider(&self, adapter_id: &str) -> Option<&Arc<dyn ChatProvider>> {
        self.providers.get(adapter_id)
    }

    /// How long Chat mode has been on, when this daemon is what turned it on.
    fn chat_mode_age(&self) -> Option<Duration> {
        let since = *self
            .chat_since
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        since.map(|since| since.elapsed())
    }

    /// Starts the chat of every pane that is tagged as one and has none yet,
    /// so that a chat nobody has open still reports what its agent waits on,
    /// and a daemon that restarts picks its chats up where they are.
    pub(crate) fn adopt(&self, server_identity: &str, panes: &[tmux_control::Pane]) {
        {
            let mut delegates = self
                .delegates
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            delegates.adopt(server_identity, panes);
        }
        for pane in panes {
            if pane.chat_adapter_id.is_empty() || self.provider(&pane.chat_adapter_id).is_none() {
                continue;
            }
            let key = PaneKey {
                server_identity: server_identity.to_owned(),
                pane_id: pane.id.clone(),
            };
            let _ = self.ensure_session(&key, &pane.chat_adapter_id);
        }
    }

    /// Starts the pane's chat anew with `adapter_id`'s provider, for a pane
    /// whose agent was just replaced. The connections that had the old chat
    /// open get the new one's snapshot.
    fn restart(&self, key: &PaneKey, adapter_id: &str) {
        let old = self.panes().0.remove(key);
        let subscribers = old
            .as_ref()
            .map(|pane| pane.subscribers.clone())
            .unwrap_or_default();
        // Dropped outside the lock: a session may publish as it ends.
        drop(old);
        if self.ensure_session(key, adapter_id).is_ok() {
            for connection_id in subscribers {
                let _ = self.open(connection_id, key, adapter_id, None);
            }
        }
    }

    /// What a fork of the pane's conversation starts from. `None` until the
    /// agent has said which conversation it is, and while nothing has been
    /// said in it: an agent keeps no record of a conversation until then, so
    /// there is nothing to fork.
    pub(crate) fn conversation(&self, key: &PaneKey, adapter_id: &str) -> Option<Conversation> {
        let (state, empty) = self
            .with_pane(key, adapter_id, |pane| {
                Ok((pane.state.clone(), pane.items.is_empty()))
            })
            .ok()?;
        if state.native_session_id.is_empty() || empty {
            return None;
        }
        let options = state.options.unwrap_or_default();
        Some(Conversation {
            arguments: self.provider(&state.adapter_id)?.terminal_options(&options),
            folder: pane::read(&key.pane_id)?.cwd,
            adapter_id: state.adapter_id,
            native_session_id: state.native_session_id,
        })
    }

    fn panes(&self) -> MutexGuard<'_, Panes> {
        self.panes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The chat adapter a pane is reported with, given the one it is tagged
    /// with. The scripted provider has no pane process to tag, so while it is
    /// registered every untagged pane is its chat.
    pub(crate) fn adapter_for(&self, tagged: &str) -> String {
        if tagged.is_empty() && self.providers.contains_key(scripted::ADAPTER_ID) {
            scripted::ADAPTER_ID.to_owned()
        } else {
            tagged.to_owned()
        }
    }

    /// Makes sure the pane has a session, starting one with the provider
    /// registered as `adapter_id`.
    fn ensure_session(&self, key: &PaneKey, adapter_id: &str) -> Result<(), ChatError> {
        if self.panes().0.contains_key(key) {
            return Ok(());
        }
        let provider = self.providers.get(adapter_id).ok_or_else(unavailable)?;
        let pane_id = key.pane_id.as_str();
        // Read outside the lock: a provider's history is a file on disk.
        let mut items = provider.load_history(pane_id);
        items.retain_mut(bound_item);
        {
            let mut panes = self.panes();
            if panes.0.contains_key(key) {
                return Ok(());
            }
            let mut catalog = v1::ChatCatalog {
                capabilities: Some(provider.capabilities()),
                ..Default::default()
            };
            bound_catalog(&mut catalog);
            let mut pane = Pane {
                sync: sync::SyncState::new(),
                revision: 0,
                state: v1::ChatState {
                    pane_id: pane_id.to_owned(),
                    adapter_id: provider.adapter_id().to_owned(),
                    turn: v1::ChatTurnState::Idle.into(),
                    connection: v1::ChatConnection::Connecting.into(),
                    history_complete: true,
                    ..Default::default()
                },
                catalog,
                items,
                trimmed: false,
                name: String::new(),
                title: String::new(),
                subscribers: BTreeSet::new(),
                session: None,
            };
            if pane.trim() {
                pane.state.history_complete = false;
            }
            panes.0.insert(key.clone(), pane);
        }
        // Connected outside the lock, with the pane already in place: the
        // provider may publish from inside `connect`.
        let session = provider.connect(
            pane_id,
            ChatSink {
                panes: Arc::downgrade(&self.panes),
                delegates: Arc::downgrade(&self.delegates),
                key: key.clone(),
            },
        );
        // The pane may have been forgotten meanwhile, and even opened again.
        // A session nothing took is dropped outside the lock: it may publish
        // as it ends.
        let unused = match self.panes().0.get_mut(key) {
            Some(pane) if pane.session.is_none() => {
                pane.session = Some(Arc::new(Mutex::new(session)));
                None
            }
            _ => Some(session),
        };
        drop(unused);
        Ok(())
    }

    /// Runs `use_pane` on the pane's chat, under the runtime's lock, starting
    /// the chat first if there is none.
    ///
    /// A chat nobody has open can be forgotten between its start and its
    /// first use, by a look at tmux taken before the pane existed. It is
    /// then started again.
    fn with_pane<T>(
        &self,
        key: &PaneKey,
        adapter_id: &str,
        use_pane: impl FnOnce(&mut Pane) -> Result<T, ChatError>,
    ) -> Result<T, ChatError> {
        loop {
            self.ensure_session(key, adapter_id)?;
            if let Some(pane) = self.panes().0.get_mut(key) {
                return use_pane(pane);
            }
        }
    }

    /// Subscribes `connection_id` to the pane and queues the pane's snapshot
    /// for it, as a chat event. Queued under the runtime's lock, so no later
    /// change can reach the connection ahead of it.
    pub(crate) fn open(
        &self,
        connection_id: u64,
        key: &PaneKey,
        adapter_id: &str,
        resume: Option<&v1::ChatResume>,
    ) -> Result<(), ChatError> {
        self.with_pane(key, adapter_id, |pane| {
            let snapshot = pane.event(Change::Snapshot(pane.snapshot(resume)));
            if send_control_event_to(connection_id, snapshot) != Delivery::Sent {
                return Err(ChatError::new(
                    "chat_queue_full",
                    "The connection is too busy to open this chat. Try again.",
                ));
            }
            pane.subscribers.insert(connection_id);
            Ok(())
        })
    }

    /// Ends `connection_id`'s subscription to one pane.
    pub(crate) fn close(&self, connection_id: u64, key: &PaneKey) {
        if let Some(pane) = self.panes().0.get_mut(key) {
            pane.subscribers.remove(&connection_id);
        }
    }

    /// Forgets chats whose pane is gone: every chat that is not of a pane
    /// `is_live` finds on `server_identity`, the tmux server as `viewer` sees
    /// it.
    ///
    /// A connection's view may be the stale one, so it only speaks for the
    /// chats it has open: it stops hearing from them, and one nobody else has
    /// open is forgotten. `None` is the host's own fresh look at tmux, which
    /// forgets every such chat nobody has open.
    pub(crate) fn forget_closed(
        &self,
        viewer: Option<u64>,
        server_identity: &str,
        is_live: impl Fn(&str) -> bool,
    ) {
        let forgotten: Vec<Pane> = {
            let mut panes = self.panes();
            let mut closed = Vec::new();
            for (key, pane) in &mut panes.0 {
                if key.server_identity == server_identity && is_live(&key.pane_id) {
                    continue;
                }
                let let_go = match viewer {
                    Some(connection_id) => pane.subscribers.remove(&connection_id),
                    None => true,
                };
                if let_go && pane.subscribers.is_empty() {
                    closed.push(key.clone());
                }
            }
            closed
                .iter()
                .filter_map(|key| panes.0.remove(key))
                .collect()
        };
        // Dropped outside the lock: a session may publish as it ends.
        drop(forgotten);
    }

    /// Ends every subscription of a connection that has gone.
    pub(crate) fn disconnect(&self, connection_id: u64) {
        for pane in self.panes().0.values_mut() {
            pane.subscribers.remove(&connection_id);
        }
    }

    /// Deliver to a live conversation. Never create or resume a provider for a
    /// scheduled message, even if the pane disappears during dispatch.
    pub(crate) fn send_to_session(
        &self,
        server: &str,
        adapter: &str,
        native: &str,
        text: String,
    ) -> Result<(), String> {
        send_to_session_in(&self.panes, server, adapter, native, text)
    }

    /// The pane whose chat is the agent session `native` of `adapter`.
    pub(crate) fn find_session(&self, adapter: &str, native: &str) -> Result<PaneKey, ChatError> {
        let panes = self.panes();
        let mut found: Option<PaneKey> = None;
        for (key, pane) in &panes.0 {
            if pane.state.adapter_id == adapter && pane.state.native_session_id == native {
                if found.is_some() {
                    return Err(ChatError::new(
                        "chat_unavailable",
                        "This session is open in more than one chat.",
                    ));
                }
                found = Some(key.clone());
            }
        }
        found.ok_or_else(|| {
            ChatError::new(
                "chat_unavailable",
                "This session is not open in a Muxflow chat.",
            )
        })
    }

    /// Re-publishes the parent's state with its delegated background tasks
    /// as they now stand.
    pub(crate) fn refresh_delegates(&self, key: &PaneKey) {
        delegate::refresh_delegates(&self.panes, &self.delegates, key);
    }

    /// Checks one command against the pane's state and hands it to the provider.
    pub(crate) fn command(
        &self,
        key: &PaneKey,
        adapter_id: &str,
        command: SessionCommand,
    ) -> Result<(), ChatError> {
        self.checked_command(key, adapter_id, None, command)
    }

    fn checked_command(
        &self,
        key: &PaneKey,
        adapter_id: &str,
        expected_session: Option<&str>,
        mut command: SessionCommand,
    ) -> Result<(), ChatError> {
        loop {
            let session = if expected_session.is_some() {
                self.panes()
                    .0
                    .get(key)
                    .ok_or_else(unavailable)?
                    .session
                    .clone()
            } else {
                self.with_pane(key, adapter_id, |pane| Ok(pane.session.clone()))?
            }
            .ok_or_else(|| {
                ChatError::new("chat_not_ready", "The chat is still connecting. Try again.")
            })?;
            // One command at a time per pane, from its check to its last
            // effect: two connections may have the pane open. The session's
            // lock is taken before the runtime's, the order a session
            // publishes in.
            let mut running = session.lock().unwrap_or_else(PoisonError::into_inner);
            match self.panes().0.get_mut(key) {
                Some(pane)
                    if pane
                        .session
                        .as_ref()
                        .is_some_and(|its| Arc::ptr_eq(its, &session)) =>
                {
                    if let Some(native) = expected_session
                        && (pane.state.adapter_id != adapter_id
                            || pane.state.native_session_id != native
                            || pane.state.connection() != v1::ChatConnection::Ready)
                    {
                        return Err(ChatError::new(
                            "chat_unavailable",
                            "The target chat changed or is no longer ready.",
                        ));
                    }
                    pane.admit(&mut command)?;
                }
                // Forgotten while the lock was waited for, and perhaps
                // started again: the command is for the chat as it is now.
                _ => continue,
            }
            // Called without the runtime's lock: the session publishes from
            // here.
            return running.command(command);
        }
    }

    /// Ends the agent in `key`'s pane, which becomes a terminal running the
    /// user's shell (`CHAT_ACTION_END`). Blocks until the agent has gone.
    pub(crate) fn end(&self, key: &PaneKey) -> Result<(), ChatError> {
        pane::end(&key.pane_id, &processes::system(), END_WAIT)?;
        topology_changed();
        Ok(())
    }

    /// Forks the pane's conversation through the end of the reply `item_id`
    /// is part of (D6), as a chat in a new pane `open` starts beside it.
    /// Answers that pane. `title` is the source's, which the fork is named
    /// after. The source is left as it is, and goes on.
    ///
    /// Unlike a side question's fork, this one is a conversation of its own
    /// and is listed in History (D12): its pane is not marked as a side's.
    pub(crate) fn fork(
        &self,
        key: &PaneKey,
        adapter_id: &str,
        item_id: &str,
        title: &str,
        open: impl FnOnce(&str, &dyn ChatProvider, &provider::Launch) -> anyhow::Result<String>,
    ) -> Result<String, ChatError> {
        let plan = loop {
            let session = self
                .with_pane(key, adapter_id, |pane| Ok(pane.session.clone()))?
                .ok_or_else(|| {
                    ChatError::new("chat_not_ready", "The chat is still connecting. Try again.")
                })?;
            // Checked and asked under the session's lock, as a command is:
            // nothing the agent says can come between the two.
            let mut running = session.lock().unwrap_or_else(PoisonError::into_inner);
            let at = match self.panes().0.get_mut(key) {
                Some(pane)
                    if pane
                        .session
                        .as_ref()
                        .is_some_and(|its| Arc::ptr_eq(its, &session)) =>
                {
                    pane.fork_at(item_id)?
                }
                _ => continue,
            };
            break running.fork(&at)?;
        };
        // Off every lock: the plan may read the agent's record.
        let mut launch = plan()?;
        let provider = self.provider(adapter_id).ok_or_else(unavailable)?;
        let source = match agent_title_suffix(title).unwrap_or(title) {
            "" => launch.name.clone(),
            title => title.to_owned(),
        };
        launch.name = fork_name(&source);
        // It starts where its source's agent works, whatever folder that
        // agent was first told to work in.
        launch.cwd.clear();
        launch.prompt.clear();
        open(&key.pane_id, provider.as_ref(), &launch)
            .map_err(|_| ChatError::new("chat_fork_unavailable", "The fork could not be opened."))
    }

    /// The page of items before `cursor`, oldest first, with the cursor for
    /// the page before that and the revision the page is current to.
    pub(crate) fn load_older(
        &self,
        key: &PaneKey,
        adapter_id: &str,
        cursor: &str,
    ) -> Result<v1::ChatResponse, ChatError> {
        self.with_pane(key, adapter_id, |pane| {
            let end = pane
                .items
                .iter()
                .position(|item| !cursor.is_empty() && item.id == cursor)
                .ok_or_else(|| {
                    ChatError::new(
                        "chat_cursor_invalid",
                        "Those messages are no longer available. Reopen the chat.",
                    )
                })?;
            let (older, older_cursor) = pane.page(end, false);
            Ok(v1::ChatResponse {
                older,
                older_cursor,
                revision: pane.revision,
                ..Default::default()
            })
        })
    }

    pub(crate) fn agent_mode(&self) -> v1::ChatAgentMode {
        *self
            .mode
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_with(|| {
                // A file that cannot be read is the default, Terminal.
                let settings: Settings =
                    load_sidecar(&self.settings_path, SETTINGS_LABEL).unwrap_or_default();
                if settings.agent_mode == "chat" {
                    v1::ChatAgentMode::Chat
                } else {
                    v1::ChatAgentMode::Terminal
                }
            })
    }

    /// Stores the host's agent mode. Re-selecting it leaves the conversion epoch intact.
    pub(crate) fn set_agent_mode(&self, mode: v1::ChatAgentMode) -> Result<(), ChatError> {
        self.configure_agent_mode(mode, false).map(|_| ())
    }

    /// The first desktop initializes a genuinely new host; a saved choice wins.
    /// Read and write share the explicit setter's lock, so concurrent clients
    /// cannot overwrite one another's successful initialization.
    pub(crate) fn configure_agent_mode(
        &self,
        mode: v1::ChatAgentMode,
        initialize_if_unset: bool,
    ) -> Result<v1::ChatAgentMode, ChatError> {
        let agent_mode = match mode {
            v1::ChatAgentMode::Terminal => "terminal",
            v1::ChatAgentMode::Chat => "chat",
            v1::ChatAgentMode::Unspecified => {
                return Err(ChatError::new(
                    "chat_invalid_request",
                    "The agent mode must be Terminal or Chat.",
                ));
            }
        };
        let mut stored = self.mode.lock().unwrap_or_else(PoisonError::into_inner);
        if initialize_if_unset {
            match std::fs::read(&self.settings_path) {
                Ok(bytes) => {
                    let settings: Settings = serde_json::from_slice(&bytes).map_err(|error| {
                        ChatError::new(
                            "chat_mode_not_loaded",
                            format!("The saved agent mode could not be read: {error}"),
                        )
                    })?;
                    let saved = match settings.agent_mode.as_str() {
                        "terminal" => v1::ChatAgentMode::Terminal,
                        "chat" => v1::ChatAgentMode::Chat,
                        _ => {
                            return Err(ChatError::new(
                                "chat_mode_not_loaded",
                                "The saved agent mode is invalid.",
                            ));
                        }
                    };
                    *stored = Some(saved);
                    return Ok(saved);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(ChatError::new(
                        "chat_mode_not_loaded",
                        format!("The saved agent mode could not be read: {error}"),
                    ));
                }
            }
        }
        let previous = (*stored).or_else(|| {
            load_sidecar::<Settings>(&self.settings_path, SETTINGS_LABEL)
                .ok()
                .map(|settings| {
                    if settings.agent_mode == "chat" {
                        v1::ChatAgentMode::Chat
                    } else {
                        v1::ChatAgentMode::Terminal
                    }
                })
        });
        save_sidecar(
            &self.settings_path,
            SETTINGS_LABEL,
            &Settings {
                agent_mode: agent_mode.to_owned(),
            },
        )
        .map_err(|error| {
            ChatError::new(
                "chat_mode_not_saved",
                format!("The agent mode could not be saved: {error}"),
            )
        })?;
        *stored = Some(mode);
        if previous != Some(mode) {
            *self
                .chat_since
                .lock()
                .unwrap_or_else(PoisonError::into_inner) =
                (mode == v1::ChatAgentMode::Chat).then(std::time::Instant::now);
        }
        Ok(mode)
    }
}

/// Adopts the chats of the tmux server as it is now: what a daemon does once
/// when it starts, with nobody connected to make it look. Blocks on tmux.
pub(crate) fn adopt_running() {
    let Ok((snapshot, identity)) = super::snapshot::discover_authoritative() else {
        return;
    };
    pane::sweep(&snapshot.panes);
    ChatRuntime::global().adopt(&identity, &snapshot.panes);
}

/// Has every connection look at tmux again: a pane has become a chat, or
/// stopped being one, which tmux itself tells nobody.
fn topology_changed() {
    super::broadcast_control_event(v1::HostEvent {
        kind: v1::EventKind::TopologyDirty.into(),
        scope: "topology".into(),
        ..Default::default()
    });
}

/// A STOP_TASK for a task its agent cannot stop.
fn cannot_stop() -> ChatError {
    ChatError::new(
        "chat_task_not_stoppable",
        "This agent cannot stop that task.",
    )
}

fn now_unix_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

/// Delivers `text` to the live chat whose agent session is `native` of
/// `adapter` on `server`, without starting a provider for it.
pub(super) fn send_to_session_in(
    panes: &Arc<Mutex<Panes>>,
    server: &str,
    adapter: &str,
    native: &str,
    text: String,
) -> Result<(), String> {
    let closed = || format!("Chat closed or unavailable · {adapter} {native}");
    let candidates: Vec<_> = panes
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .0
        .iter()
        .filter(|(key, pane)| {
            key.server_identity == server
                && pane.state.adapter_id == adapter
                && pane.state.native_session_id == native
        })
        .map(|(key, _)| key.clone())
        .collect();
    let mut live = candidates.into_iter().filter(|key| {
        pane::read(&key.pane_id).is_some_and(|tag| tag.adapter == adapter && tag.session == native)
    });
    let key = live.next().ok_or_else(closed)?;
    if live.next().is_some() {
        return Err(format!("Chat open in multiple panes · {adapter} {native}"));
    }
    let mut command = SessionCommand::Send {
        text,
        item_id: String::new(),
        attachments: Vec::new(),
    };
    loop {
        let session = panes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .0
            .get(&key)
            .ok_or_else(|| ChatError::new("chat_unavailable", "That chat has closed."))
            .map_err(|error| error.message)?
            .session
            .clone()
            .ok_or_else(|| {
                ChatError::new("chat_not_ready", "The chat is still connecting. Try again.")
            })
            .map_err(|error| error.message)?;
        let mut running = session.lock().unwrap_or_else(PoisonError::into_inner);
        {
            let mut guard = panes.lock().unwrap_or_else(PoisonError::into_inner);
            match guard.0.get_mut(&key) {
                Some(pane)
                    if pane
                        .session
                        .as_ref()
                        .is_some_and(|its| Arc::ptr_eq(its, &session)) =>
                {
                    if pane.state.adapter_id != adapter
                        || pane.state.native_session_id != native
                        || pane.state.connection() != v1::ChatConnection::Ready
                    {
                        return Err(ChatError::new(
                            "chat_unavailable",
                            "The target chat changed or is no longer ready.",
                        )
                        .message);
                    }
                    pane.admit(&mut command).map_err(|error| error.message)?;
                }
                _ => continue,
            }
        }
        return running.command(command).map_err(|error| error.message);
    }
}

impl Panes {
    /// Applies one change and sends it to the pane's subscribers. Answers
    /// the title the pane is to have from now on, when the change gives it
    /// another.
    pub(super) fn publish(&mut self, key: &PaneKey, change: Change) -> Option<String> {
        let pane = self.0.get_mut(key)?;
        let streamed = matches!(change, Change::Delta(_));
        let change = pane.apply(change)?;
        pane.emit(change);
        if pane.trim() {
            pane.state.history_complete = false;
            pane.emit(Change::State(pane.state.clone()));
        }
        // Text that streams in is never a title's.
        if streamed { None } else { pane.retitle() }
    }

    /// Takes back `item`, published earlier, that turned out to have nothing
    /// to show. While it is still the newest item it is cut off the end, as a
    /// rewind cuts; behind a newer one, or alone, it stays, ended, and the
    /// clients draw no row for its empty text.
    pub(super) fn withdraw(&mut self, key: &PaneKey, mut item: v1::ChatItem) -> Option<String> {
        let pane = self.0.get_mut(key)?;
        let at = pane.items.iter().rposition(|held| held.id == item.id)?;
        let change = match at.checked_sub(1) {
            Some(before) if at + 1 == pane.items.len() => Change::Truncate(v1::ChatTruncate {
                after_item_id: pane.items[before].id.clone(),
            }),
            _ => {
                item.streaming = false;
                Change::Updated(item)
            }
        };
        self.publish(key, change)
    }

    /// Takes the provider's own name for the pane's conversation, empty when
    /// it has none. Answers the pane's new title, when that changes it.
    pub(super) fn name(&mut self, key: &PaneKey, name: &str) -> Option<String> {
        let pane = self.0.get_mut(key)?;
        pane.name = title_line(name, MAX_NAME_CHARS).unwrap_or_default();
        pane.retitle()
    }

    /// Replaces the pane's timeline, and sends its subscribers the snapshot
    /// that replaces what they hold. Nothing happens when the timeline is
    /// already that. Answers the pane's new title, when that changes it.
    pub(super) fn reset(
        &mut self,
        key: &PaneKey,
        mut items: Vec<v1::ChatItem>,
        complete: bool,
    ) -> Option<String> {
        let pane = self.0.get_mut(key)?;
        items.retain_mut(bound_item);
        // One item per id: the first stays.
        let mut ids = BTreeSet::new();
        items.retain(|item| ids.insert(item.id.clone()));
        if pane.items == items && pane.state.history_complete == complete {
            return None;
        }
        pane.sync = sync::SyncState::new();
        pane.items = items;
        pane.trimmed = false;
        pane.trim();
        pane.state.history_complete = complete && !pane.trimmed;
        pane.revision += 1;
        let snapshot = pane.event(Change::Snapshot(pane.snapshot(None)));
        pane.subscribers.retain(|connection_id| {
            send_required_control_event_to(*connection_id, snapshot.clone()) != Delivery::Gone
        });
        pane.retitle()
    }
}

impl Pane {
    /// The title the pane is to have, when it is not the one it was last
    /// given: the provider's name for the conversation, else the first line
    /// of its first message. That is how the tab, the agent's row and the
    /// session history come to name the conversation: a chat's agent writes
    /// no title of its own to the pane. Until there is either, the pane
    /// keeps the title it has, which is the agent's name from when it became
    /// a chat. The first line stands in until the provider has a name: one
    /// it is asked for (`naming.rs`) takes a few seconds to come.
    fn retitle(&mut self) -> Option<String> {
        let title = if !self.name.is_empty() {
            self.name.clone()
        } else {
            title_line(self.first_message()?, MAX_TITLE_CHARS)?
        };
        if title == self.title {
            return None;
        }
        self.title.clone_from(&title);
        Some(title)
    }

    /// The text of the conversation's first message. A message of files
    /// alone names nothing, and once the timeline has dropped its oldest
    /// items the first message is no longer held.
    fn first_message(&self) -> Option<&str> {
        if self.trimmed {
            return None;
        }
        let user = i32::from(v1::ChatItemKind::User);
        self.items
            .iter()
            .find(|item| item.kind == user && !item.text.trim().is_empty())
            .map(|item| item.text.as_str())
    }

    /// Numbers a change that has been applied and sends it to every
    /// subscriber. A connection that has gone is forgotten; one whose queue is
    /// full is told to resync, and opens the chat again when it has.
    fn emit(&mut self, mut change: Change) {
        self.revision += 1;
        self.sync.record(&mut change, self.revision);
        let event = self.event(change);
        self.subscribers.retain(|connection_id| {
            send_required_control_event_to(*connection_id, event.clone()) != Delivery::Gone
        });
    }

    /// A chat event for this pane at its current revision.
    fn event(&self, change: Change) -> v1::HostEvent {
        v1::HostEvent {
            kind: v1::EventKind::Chat.into(),
            scope: self.state.pane_id.clone(),
            chat: Some(v1::ChatEvent {
                pane_id: self.state.pane_id.clone(),
                revision: self.revision,
                change: Some(change),
            }),
            ..Default::default()
        }
    }

    /// Applies a provider's change to the pane, bounded. Returns what
    /// subscribers are told, or nothing when the change changes nothing.
    fn apply(&mut self, change: Change) -> Option<Change> {
        match change {
            Change::Item(mut item) => {
                if !bound_item(&mut item) {
                    return None;
                }
                if self.items.iter().any(|held| held.id == item.id) {
                    // Published as new under an id the timeline holds: it is
                    // a change to that item after all.
                    return self.apply(Change::Updated(item));
                }
                self.items.push(item.clone());
                Some(Change::Item(item))
            }
            Change::Updated(mut item) => {
                if !bound_item(&mut item) {
                    return None;
                }
                // An item the timeline no longer holds was rewound or trimmed
                // away, and does not come back as a new one.
                let held = self
                    .items
                    .iter_mut()
                    .rev()
                    .find(|held| held.id == item.id)?;
                // An item never changes kind, so another kind is a second
                // item under the first one's id. The first stays: it may be
                // a message whose id a client chose.
                if held.kind != item.kind || *held == item {
                    return None;
                }
                *held = item.clone();
                Some(Change::Updated(item))
            }
            Change::Delta(mut delta) => {
                let item = self
                    .items
                    .iter_mut()
                    .rev()
                    .find(|held| held.id == delta.item_id && held.streaming)?;
                cut(
                    &mut delta.text_append,
                    MAX_ITEM_TEXT_BYTES.saturating_sub(item.text.len()),
                );
                if delta.text_append.is_empty() {
                    return None;
                }
                item.text.push_str(&delta.text_append);
                Some(Change::Delta(delta))
            }
            Change::State(mut state) => {
                // The pane's identity is the runtime's, not the provider's.
                state.pane_id.clone_from(&self.state.pane_id);
                state.adapter_id.clone_from(&self.state.adapter_id);
                state.history_complete &= !self.trimmed;
                // A request is pending exactly while the turn waits on it.
                if state.turn != i32::from(v1::ChatTurnState::Waiting) {
                    state.pending = None;
                }
                bound_state(&mut state);
                if state == self.state {
                    return None;
                }
                self.state = state.clone();
                Some(Change::State(state))
            }
            Change::Catalog(mut catalog) => {
                // A catalog that leaves the capabilities out keeps them.
                if catalog.capabilities.is_none() {
                    catalog.capabilities = self.catalog.capabilities;
                }
                bound_catalog(&mut catalog);
                if catalog == self.catalog {
                    return None;
                }
                self.catalog = catalog.clone();
                Some(Change::Catalog(catalog))
            }
            Change::Truncate(truncate) => {
                let keep = if truncate.after_item_id.is_empty() {
                    0
                } else {
                    let after = |item: &v1::ChatItem| item.id == truncate.after_item_id;
                    self.items.iter().position(after)? + 1
                };
                if keep == self.items.len() {
                    return None;
                }
                self.items.truncate(keep);
                Some(Change::Truncate(truncate))
            }
            // Only the runtime makes one, for OPEN.
            Change::Snapshot(_) => None,
        }
    }

    /// Drops the oldest items past the timeline's bounds. True the first time
    /// it drops any.
    fn trim(&mut self) -> bool {
        let weight = |item: &v1::ChatItem| {
            let tool = item.tool.as_ref();
            item.text.len() + tool.map_or(0, |tool| tool.detail.len() + tool.output_preview.len())
        };
        let mut bytes: usize = self.items.iter().map(weight).sum();
        let mut excess = 0;
        while excess < self.items.len()
            && (self.items.len() - excess > MAX_TIMELINE_ITEMS || bytes > MAX_TIMELINE_BYTES)
        {
            bytes -= weight(&self.items[excess]);
            excess += 1;
        }
        if excess == 0 {
            return false;
        }
        for item in self.items.drain(..excess) {
            self.sync.forget(&item);
        }
        !std::mem::replace(&mut self.trimmed, true)
    }

    /// Checks what does not depend on the provider, and completes the command.
    fn admit(&self, command: &mut SessionCommand) -> Result<(), ChatError> {
        let capabilities = self.catalog.capabilities.unwrap_or_default();
        match command {
            SessionCommand::Send {
                text,
                item_id,
                attachments,
            } => {
                if text.trim().is_empty() && attachments.is_empty() {
                    return Err(invalid("A message needs some text."));
                }
                if text.len() > MAX_ITEM_TEXT_BYTES {
                    return Err(ChatError::new(
                        "chat_message_too_large",
                        "That message is too long to send.",
                    ));
                }
                self.admit_item_id(item_id)?;
                // Not the agent's, so it may come whatever the agent does.
                if let Some(name) = naming::rename(text) {
                    let rename = self.admit_rename(name, attachments)?;
                    *command = SessionCommand::Rename {
                        item_id: std::mem::take(item_id),
                        name: rename,
                    };
                    return Ok(());
                }
                if self.state.turn != i32::from(v1::ChatTurnState::Idle)
                    && !capabilities.send_mid_turn
                {
                    return Err(ChatError::new(
                        "chat_turn_busy",
                        "The agent is still working. Stop it, or wait for it to finish.",
                    ));
                }
            }
            // Made here, from a SEND.
            SessionCommand::Rename { .. } => {}
            SessionCommand::Answer { request_id, answer } => {
                let pending = self.state.pending.as_ref();
                if !pending.is_some_and(|pending| pending.request_id == *request_id) {
                    return Err(ChatError::new(
                        "chat_request_not_pending",
                        "The agent is no longer waiting for that answer.",
                    ));
                }
                if answer.encoded_len() > MAX_ANSWER_BYTES {
                    return Err(ChatError::new(
                        "chat_message_too_large",
                        "That answer is too long to send.",
                    ));
                }
            }
            SessionCommand::Rewind {
                item_id,
                after_item_id,
            } => {
                let rewound = self.items.iter().position(|item| {
                    item.id == *item_id
                        && item.kind == i32::from(v1::ChatItemKind::User)
                        && item.rewindable
                });
                let Some(index) = rewound.filter(|_| capabilities.rewind) else {
                    return Err(ChatError::new(
                        "chat_item_not_rewindable",
                        "That message cannot be edited.",
                    ));
                };
                if let Some(previous) = index.checked_sub(1) {
                    after_item_id.clone_from(&self.items[previous].id);
                }
            }
            SessionCommand::SetOptions(options) => *options = self.merged_options(options)?,
            SessionCommand::Interrupt | SessionCommand::SendNow => {}
            SessionCommand::StopTask { task_id } => {
                let listed = self
                    .state
                    .background
                    .iter()
                    .find(|task| !task_id.is_empty() && task.id == *task_id);
                match listed {
                    None => {
                        return Err(ChatError::new(
                            "chat_task_not_found",
                            "That task is no longer running.",
                        ));
                    }
                    Some(task) if !task.stoppable => return Err(cannot_stop()),
                    Some(_) => {}
                }
            }
        }
        Ok(())
    }

    /// Gives a message with no id one, and refuses one the timeline holds.
    fn admit_item_id(&self, item_id: &mut String) -> Result<(), ChatError> {
        if item_id.is_empty() {
            *item_id = format!("user-{}", uuid::Uuid::new_v4());
        } else if item_id.len() > MAX_ID_BYTES {
            return Err(invalid("That message id is too long."));
        } else if self.items.iter().any(|item| item.id == *item_id) {
            // Its own code: a client that lost the answer to a SEND and sends
            // it again learns the first one arrived.
            return Err(ChatError::new(
                "chat_message_duplicate",
                "That message was already sent.",
            ));
        }
        Ok(())
    }

    /// The name a `/rename` gives the chat, as it is to be shown: empty for
    /// one that names it again from its first message.
    fn admit_rename(&self, name: &str, attachments: &[Attached]) -> Result<String, ChatError> {
        if !attachments.is_empty() {
            return Err(invalid("A rename takes no files."));
        }
        if !name.is_empty() {
            return naming::typed(name, MAX_NAME_CHARS)
                .ok_or_else(|| invalid("That name cannot be used."));
        }
        if self.first_message().is_none() {
            return Err(ChatError::new(
                "chat_rename_unavailable",
                "There is no message to name this chat from yet. Give it a name: /rename <name>.",
            ));
        }
        // The first message held is not the conversation's.
        if !self.state.history_complete {
            return Err(ChatError::new(
                "chat_rename_unavailable",
                "Only the end of this chat could be read. Give it a name: /rename <name>.",
            ));
        }
        Ok(String::new())
    }

    /// Where a fork of the reply `item_id` is part of is cut: after the last
    /// item before the user's next message, or after the newest item when
    /// there is none and the turn is over.
    fn fork_at(&self, item_id: &str) -> Result<provider::ForkAt, ChatError> {
        if !self.catalog.capabilities.unwrap_or_default().fork {
            return Err(provider::cannot_fork());
        }
        let index = self
            .items
            .iter()
            .position(|item| !item_id.is_empty() && item.id == item_id)
            .ok_or_else(|| {
                ChatError::new(
                    "chat_item_not_found",
                    "That reply is no longer in this chat.",
                )
            })?;
        let user = |item: &&v1::ChatItem| item.kind == i32::from(v1::ChatItemKind::User);
        let after = &self.items[index + 1..];
        let next = after.iter().position(|item| user(&item));
        // The newest reply is the one a turn that runs is adding to.
        if next.is_none() && self.state.turn != i32::from(v1::ChatTurnState::Idle) {
            return Err(provider::still_writing());
        }
        let through = match next {
            Some(0) => &self.items[index],
            Some(next) => &after[next - 1],
            None => self.items.last().unwrap_or(&self.items[index]),
        };
        Ok(provider::ForkAt {
            before: self.items[..=index]
                .iter()
                .rev()
                .filter(user)
                .map(|item| item.id.clone())
                .collect(),
            next: next.map(|next| after[next].id.clone()).unwrap_or_default(),
            through: through.id.clone(),
        })
    }

    /// The options a SET_OPTIONS asks the provider for. An empty string or an
    /// unspecified enum keeps the current value; what is asked for must be
    /// something the provider can change and the catalog's model offers.
    /// What becomes of a kept effort or speed that a new model does not
    /// offer is the provider's to say.
    fn merged_options(&self, requested: &v1::ChatOptions) -> Result<v1::ChatOptions, ChatError> {
        let permission = v1::ChatPermissionMode::try_from(requested.permission)
            .map_err(|_| invalid("That permission mode is not available."))?;
        let speed = v1::ChatSpeed::try_from(requested.speed)
            .map_err(|_| invalid("That speed is not available."))?;
        let capabilities = self.catalog.capabilities.unwrap_or_default();
        let asked = [
            (!requested.model.is_empty(), capabilities.model),
            (!requested.effort.is_empty(), capabilities.effort),
            (
                permission != v1::ChatPermissionMode::Unspecified,
                capabilities.permission,
            ),
            (speed != v1::ChatSpeed::Unspecified, capabilities.speed),
        ];
        if asked.iter().any(|(asked, able)| *asked && !able) {
            return Err(invalid("This chat cannot change that."));
        }

        let mut options = self.state.options.clone().unwrap_or_default();
        if permission != v1::ChatPermissionMode::Unspecified {
            options.permission = permission.into();
        }
        if !requested.model.is_empty() {
            options.model.clone_from(&requested.model);
        }
        let listed = |model: &&v1::ChatModel| model.id == options.model;
        let Some(model) = self.catalog.models.iter().find(listed) else {
            // The catalog does not list the model: asked for, that is a
            // refusal. Kept, there is nothing to check an effort or a speed
            // against, so those stay as they are.
            let unchecked = !requested.model.is_empty()
                || !requested.effort.is_empty()
                || speed != v1::ChatSpeed::Unspecified;
            return if unchecked {
                Err(invalid("That model is not available."))
            } else {
                Ok(options)
            };
        };
        if !requested.effort.is_empty() {
            if !model.efforts.contains(&requested.effort) {
                return Err(invalid("That effort is not available for this model."));
            }
            options.effort.clone_from(&requested.effort);
        }
        if speed == v1::ChatSpeed::Fast && !model.supports_fast {
            return Err(invalid("This model has no fast mode."));
        }
        if speed != v1::ChatSpeed::Unspecified {
            options.speed = speed.into();
        }
        Ok(options)
    }
}

/// The providers a build registers. The scripted one is for this crate's
/// tests and for whoever sets its switch; nothing else registers it.
fn registered_providers(
    test_build: bool,
    scripted_switch: Option<&std::ffi::OsStr>,
    step: Duration,
) -> Vec<Arc<dyn ChatProvider>> {
    let mut providers: Vec<Arc<dyn ChatProvider>> = Vec::new();
    // The real ones start agents, which no test of this crate may do.
    if !test_build {
        providers.push(Arc::new(claude::ClaudeProvider));
        providers.push(Arc::new(codex::CodexProvider));
        providers.push(Arc::new(opencode::OpenCodeProvider));
    }
    if test_build || scripted::enabled(scripted_switch) {
        providers.push(Arc::new(scripted::ScriptedProvider::new(step)));
    }
    providers
}

/// The slash commands Muxflow answers itself, for a provider whose
/// conversations can be forked.
fn muxflow_commands() -> [v1::ChatCommand; 2] {
    ["btw", "side"].map(|name| v1::ChatCommand {
        name: name.to_owned(),
        description: "Ask a side question in a fork".to_owned(),
        argument_hint: "<question>".to_owned(),
        kind: v1::ChatCommandKind::Muxflow.into(),
    })
}

fn invalid(message: &str) -> ChatError {
    ChatError::new("chat_invalid_request", message)
}

fn unavailable() -> ChatError {
    ChatError::new("chat_unavailable", "This pane is not running a chat.")
}

/// Check output is context, never an explicit request to invoke a skill.
pub(crate) const CHECK_CONTEXT: &str = "\n\n---\nThis run's check, ";

/// The names `text` gives with a `$`, in order: not one inside a word, as
/// `a$name` or `$$name`, and not the sentence's own punctuation after one.
/// Which of them are skills only the agent knows.
fn dollar_names(text: &str) -> impl Iterator<Item = &str> {
    let text = text
        .split_once(CHECK_CONTEXT)
        .map_or(text, |(prompt, _)| prompt);
    text.match_indices('$').filter_map(move |(at, _)| {
        let inside = text[..at]
            .chars()
            .next_back()
            .is_some_and(|before| before.is_alphanumeric() || before == '$');
        let rest = &text[at + 1..];
        let end = rest
            .find(|c: char| !(c.is_alphanumeric() || "-_:.".contains(c)))
            .unwrap_or(rest.len());
        (!inside).then(|| rest[..end].trim_end_matches(['.', ':']))
    })
}

/// The first line of `text` that says anything, as a title: without control
/// characters, and cut to `max_chars`.
fn title_line(text: &str, max_chars: usize) -> Option<String> {
    let line = text
        .lines()
        .map(|line| line.replace(char::is_control, " "))
        .find(|line| !line.trim().is_empty())?;
    let line = line.trim();
    Some(match line.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}…", line[..end].trim_end()),
        None => line.to_owned(),
    })
}

/// Cuts `text` to at most `limit` bytes, on a character boundary. True when it
/// cut anything. What was cut off is freed: a history's items go into the pane's
/// timeline as they were cut, and a 1 MB tool result cut to its preview would
/// otherwise hold the whole megabyte for as long as the pane lives.
fn cut(text: &mut String, limit: usize) -> bool {
    if text.len() <= limit {
        return false;
    }
    text.truncate(text.floor_char_boundary(limit));
    text.shrink_to_fit();
    true
}

fn cut_labels<const N: usize>(labels: [&mut String; N]) {
    for label in labels {
        cut(label, MAX_LABEL_BYTES);
    }
}

/// Cuts an item to its bounds. False for an item with no usable id.
fn bound_item(item: &mut v1::ChatItem) -> bool {
    if item.id.is_empty() || item.id.len() > MAX_ID_BYTES {
        return false;
    }
    cut(&mut item.text, MAX_ITEM_TEXT_BYTES);
    item.attachments.truncate(attach::MAX_ATTACHMENTS);
    for attachment in &mut item.attachments {
        cut_labels([&mut attachment.name, &mut attachment.media_type]);
        cut(&mut attachment.path, MAX_PATH_BYTES);
    }
    if let Some(tool) = &mut item.tool {
        cut_labels([
            &mut tool.title,
            &mut tool.result_summary,
            &mut tool.agent_type,
            &mut tool.activity,
        ]);
        tool.details_key.clear();
        tool.has_output = false;
        tool.detail_truncated = false;
        cut(&mut tool.detail, MAX_DETAIL_BYTES);
        cut(&mut tool.path, MAX_PATH_BYTES);
        tool.output_truncated |= cut(&mut tool.output_preview, MAX_OUTPUT_PREVIEW_BYTES);
    }
    true
}

fn bound_state(state: &mut v1::ChatState) {
    cut_labels([&mut state.native_session_id, &mut state.failure]);
    state
        .background
        .retain(|task| task.id.len() <= MAX_ID_BYTES);
    state.background.truncate(MAX_BACKGROUND_TASKS);
    for task in &mut state.background {
        cut(&mut task.description, MAX_LABEL_BYTES);
    }
    if let Some(options) = &mut state.options {
        cut_labels([&mut options.model, &mut options.effort]);
    }
    let Some(pending) = &mut state.pending else {
        return;
    };
    cut_labels([&mut pending.request_id, &mut pending.title]);
    cut(&mut pending.detail, MAX_DETAIL_BYTES);
    pending.questions.truncate(MAX_QUESTIONS);
    for question in &mut pending.questions {
        cut_labels([&mut question.id, &mut question.header, &mut question.prompt]);
        question.options.truncate(MAX_QUESTION_OPTIONS);
        for option in &mut question.options {
            cut_labels([&mut option.id, &mut option.label, &mut option.description]);
        }
    }
}

fn bound_catalog(catalog: &mut v1::ChatCatalog) {
    catalog.models.truncate(MAX_MODELS);
    for model in &mut catalog.models {
        cut_labels([&mut model.id, &mut model.label]);
        model.efforts.truncate(MAX_MODEL_EFFORTS);
        for effort in &mut model.efforts {
            cut(effort, MAX_LABEL_BYTES);
        }
    }
    bound_commands(&mut catalog.commands);
}

fn bound_commands(commands: &mut Vec<v1::ChatCommand>) {
    commands.truncate(MAX_COMMANDS);
    for command in commands {
        cut_labels([
            &mut command.name,
            &mut command.description,
            &mut command.argument_hint,
        ]);
    }
}
