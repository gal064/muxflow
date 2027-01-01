//! Delegated child chats: an agent starts another chat beside its own, with
//! a chosen model, and is told when the child ends.
//!
//! A child is a chat pane like any other, tagged with the parent pane, the
//! task id and the task title. The tags outlive the daemon, so the mapping
//! comes back when the daemon restarts. The task id is what the parent uses
//! for status and cancel, and what the parent's background list carries.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use tmux_agent_protocol::v1;

use super::{
    ChatError, ChatRuntime, PaneKey, SessionCommand, pane,
    provider::{Change, ChatProvider, Launch, Resume},
};
use crate::service::git::DelegateWorktree;

/// How long a child's first message waits for its session to confirm a model.
const SEND_ATTEMPTS: usize = 40;
const SEND_PAUSE: Duration = Duration::from_millis(50);
/// The most of a child's final reply the parent is sent.
const MAX_SUMMARY_BYTES: usize = 8 * 1024;
/// Bounds on environment overrides a delegation request may set.
const MAX_ENV_ENTRIES: usize = 64;
const MAX_ENV_KEY_BYTES: usize = 4 * 1024;
const MAX_ENV_VALUE_BYTES: usize = 8 * 1024;
const MAX_ENV_BYTES: usize = 64 * 1024;

/// The tags a delegated child pane carries.
pub(crate) struct ChildSpec<'a> {
    pub(crate) parent_pane_id: &'a str,
    pub(crate) task_id: &'a str,
    pub(crate) title: &'a str,
    pub(crate) worktree: &'a str,
    pub(crate) branch: &'a str,
}

/// A delegated task, as the parent and the tags know it.
#[derive(Clone, Default)]
pub(super) struct Entry {
    pub(super) task_id: String,
    pub(super) child_pane_id: String,
    pub(super) title: String,
    pub(super) started_at_unix_millis: i64,
    /// The child has started a turn.
    started: bool,
    /// The parent has been told the child ended.
    notified: bool,
    /// The parent asked for the child to stop.
    cancelled: bool,
    /// The stop came from the parent itself being stopped: do not wake it.
    silent: bool,
    /// The child ended: done, failed or cancelled.
    pub(super) ended: bool,
    /// Rebuilt from pane tags after a daemon restart.
    adopted: bool,
    pub(super) status: String,
    pub(super) summary: String,
}

/// What following a child's state found.
struct ChildUpdate {
    wake: Option<Wake>,
    ended: bool,
}

/// What the parent is told when a child ends.
struct Wake {
    parent: PaneKey,
    task_id: String,
    title: String,
    cancelled: bool,
    failed: bool,
}

#[derive(Default)]
pub(super) struct Delegates {
    /// By parent pane, then task id.
    by_parent: BTreeMap<PaneKey, BTreeMap<String, Entry>>,
    /// By child pane: its parent pane and task id.
    by_child: BTreeMap<PaneKey, (PaneKey, String)>,
    /// Servers whose tags have already been read into this map.
    adopted: BTreeSet<String>,
}

impl Delegates {
    /// Rebuilds the mapping from the tags of the chat panes a fresh daemon
    /// sees. A child that already ended before the restart starts unnotified
    /// and unstarted, so it does not wake its parent a second time.
    pub(super) fn adopt(&mut self, server_identity: &str, panes: &[tmux_control::Pane]) {
        // Topology changes arrive often; the tags are read once per server.
        if !self.adopted.insert(server_identity.to_owned()) {
            return;
        }
        for pane in panes {
            if pane.chat_adapter_id.is_empty() {
                continue;
            }
            let Some(tag) = pane::read(&pane.id) else {
                continue;
            };
            if tag.parent.is_empty() || tag.task.is_empty() {
                continue;
            }
            let parent = PaneKey {
                server_identity: server_identity.to_owned(),
                pane_id: tag.parent,
            };
            let child = PaneKey {
                server_identity: server_identity.to_owned(),
                pane_id: pane.id.clone(),
            };
            // Topology changes arrive often: a child already tracked keeps its
            // live state.
            if self.by_child.contains_key(&child) {
                continue;
            }
            let entry = Entry {
                task_id: tag.task,
                child_pane_id: pane.id.clone(),
                title: tag.task_title,
                started_at_unix_millis: 0,
                adopted: true,
                status: "working".to_owned(),
                ..Default::default()
            };
            self.add(parent, child, entry);
        }
    }

    fn add(&mut self, parent: PaneKey, child: PaneKey, entry: Entry) {
        let task_id = entry.task_id.clone();
        self.by_child
            .insert(child, (parent.clone(), task_id.clone()));
        self.by_parent
            .entry(parent)
            .or_default()
            .insert(task_id, entry);
    }

    fn entry(&self, parent: &PaneKey, task_id: &str) -> Option<&Entry> {
        self.by_parent.get(parent)?.get(task_id)
    }

    fn entry_mut(&mut self, parent: &PaneKey, task_id: &str) -> Option<&mut Entry> {
        self.by_parent.get_mut(parent)?.get_mut(task_id)
    }

    fn child_for_task(&self, parent: &PaneKey, task_id: &str) -> Option<PaneKey> {
        let entry = self.entry(parent, task_id)?;
        Some(PaneKey {
            server_identity: parent.server_identity.clone(),
            pane_id: entry.child_pane_id.clone(),
        })
    }

    fn children_of(&self, parent: &PaneKey) -> Vec<(PaneKey, String)> {
        let Some(entries) = self.by_parent.get(parent) else {
            return Vec::new();
        };
        entries
            .values()
            .filter(|entry| !entry.ended)
            .map(|entry| {
                (
                    PaneKey {
                        server_identity: parent.server_identity.clone(),
                        pane_id: entry.child_pane_id.clone(),
                    },
                    entry.task_id.clone(),
                )
            })
            .collect()
    }

    fn known_ids(&self, parent: &PaneKey) -> BTreeSet<String> {
        self.by_parent
            .get(parent)
            .map(|entries| entries.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// The tasks still running, as the parent's background list shows them.
    pub(super) fn background_for(&self, parent: &PaneKey) -> Vec<v1::ChatBackgroundTask> {
        let Some(entries) = self.by_parent.get(parent) else {
            return Vec::new();
        };
        entries
            .values()
            .filter(|entry| !entry.ended)
            .map(|entry| v1::ChatBackgroundTask {
                id: entry.task_id.clone(),
                kind: v1::ChatTaskKind::Subagent.into(),
                description: entry.title.clone(),
                started_at_unix_millis: entry.started_at_unix_millis,
                stoppable: true,
            })
            .collect()
    }

    fn mark_cancelled(&mut self, parent: &PaneKey, task_id: &str, silent: bool) {
        if let Some(entry) = self.entry_mut(parent, task_id) {
            entry.cancelled = true;
            entry.silent = silent;
        }
    }

    fn set_summary(&mut self, parent: &PaneKey, task_id: &str, summary: String) {
        if let Some(entry) = self.entry_mut(parent, task_id) {
            entry.summary = summary;
        }
    }

    /// Follows a child's state: marks when it has started and, once, when it
    /// has ended, so the parent is woken once.
    fn on_child_state(&mut self, child: &PaneKey, state: &v1::ChatState) -> ChildUpdate {
        let none = ChildUpdate {
            wake: None,
            ended: false,
        };
        let Some((parent, task_id)) = self.by_child.get(child).cloned() else {
            return none;
        };
        let Some(entry) = self
            .by_parent
            .get_mut(&parent)
            .and_then(|entries| entries.get_mut(&task_id))
        else {
            return none;
        };
        let turn = state.turn();
        let connection = state.connection();
        let failed = matches!(
            connection,
            v1::ChatConnection::Failed | v1::ChatConnection::Ended
        );
        if turn != v1::ChatTurnState::Idle {
            entry.started = true;
        }
        let ended = failed || (turn == v1::ChatTurnState::Idle && (entry.started || entry.adopted));
        entry.status = match connection {
            v1::ChatConnection::Failed | v1::ChatConnection::Ended => "failed".to_owned(),
            _ => match turn {
                v1::ChatTurnState::Working => "working".to_owned(),
                v1::ChatTurnState::Waiting => "waiting".to_owned(),
                v1::ChatTurnState::Idle if ended => {
                    if entry.cancelled {
                        "cancelled".to_owned()
                    } else {
                        "done".to_owned()
                    }
                }
                _ => "starting".to_owned(),
            },
        };
        if entry.notified || !ended {
            return none;
        }
        entry.notified = true;
        entry.ended = true;
        // A child that ended before the daemon restarted is not woken again,
        // and a child stopped because its parent was stopped does not wake it.
        if entry.silent || (entry.adopted && !entry.started) {
            return ChildUpdate {
                wake: None,
                ended: true,
            };
        }
        ChildUpdate {
            wake: Some(Wake {
                parent,
                task_id,
                title: entry.title.clone(),
                cancelled: entry.cancelled && !failed,
                failed,
            }),
            ended: true,
        }
    }
}

/// Resolves the parent chat a delegation request names: by the agent's own
/// session id when given, else by pane id.
fn resolve_parent(
    runtime: &ChatRuntime,
    request: &v1::ChatRequest,
) -> Result<(PaneKey, String), ChatError> {
    if !request.native_session_id.is_empty() {
        let adapter = if request.adapter_id.is_empty() {
            "opencode"
        } else {
            request.adapter_id.as_str()
        };
        let key = runtime.find_session(adapter, &request.native_session_id)?;
        Ok((key, adapter.to_owned()))
    } else {
        let key = PaneKey {
            server_identity: request.expected_server_identity.clone(),
            pane_id: request.pane_id.clone(),
        };
        let tag = pane::read(&key.pane_id)
            .ok_or_else(|| ChatError::new("chat_unavailable", "That pane has closed."))?;
        let adapter = runtime.adapter_for(&tag.adapter);
        if adapter.is_empty() {
            return Err(ChatError::new(
                "chat_unavailable",
                "That pane is not a chat.",
            ));
        }
        Ok((key, adapter))
    }
}

fn invalid(message: &str) -> ChatError {
    ChatError::new("chat_invalid_request", message)
}

fn unavailable() -> ChatError {
    ChatError::new(
        "chat_delegate_unavailable",
        "The delegated chat could not be opened.",
    )
}

/// The environment overrides a delegation request carries, bounded.
fn checked_env(
    env: &std::collections::HashMap<String, String>,
) -> Result<BTreeMap<String, String>, ChatError> {
    if env.len() > MAX_ENV_ENTRIES {
        return Err(invalid("Too many environment overrides."));
    }
    let mut out = BTreeMap::new();
    let mut total = 0usize;
    for (name, value) in env {
        if name.is_empty()
            || name.len() > MAX_ENV_KEY_BYTES
            || value.len() > MAX_ENV_VALUE_BYTES
            || name.contains('=')
            || name.contains('\0')
            || value.contains('\0')
        {
            return Err(invalid("That environment override cannot be used."));
        }
        total += name.len() + value.len() + 2;
        if total > MAX_ENV_BYTES {
            return Err(invalid("The environment overrides are too large."));
        }
        out.insert(name.clone(), value.clone());
    }
    Ok(out)
}

/// Starts a child chat for `request`, beside the parent chat it names.
pub(crate) fn delegate(
    runtime: &ChatRuntime,
    request: &v1::ChatRequest,
    isolate: impl FnOnce(&PaneKey, &str) -> Result<DelegateWorktree, ChatError>,
    open: impl FnOnce(
        &PaneKey,
        &Arc<dyn ChatProvider>,
        &mut Launch,
        &ChildSpec,
    ) -> Result<String, ChatError>,
    remove: impl FnOnce(&DelegateWorktree),
) -> Result<v1::ChatResponse, ChatError> {
    let (parent, parent_adapter) = resolve_parent(runtime, request)?;
    let task = request.text.clone();
    if task.trim().is_empty() {
        return Err(invalid("A delegated task needs some text."));
    }
    if task.len() > super::MAX_ITEM_TEXT_BYTES {
        return Err(ChatError::new(
            "chat_message_too_large",
            "That task is too long to delegate.",
        ));
    }
    let (state, catalog) = runtime.with_pane(&parent, &parent_adapter, |pane| {
        Ok((pane.state.clone(), pane.catalog.clone()))
    })?;
    if state.connection() != v1::ChatConnection::Ready {
        return Err(ChatError::new(
            "chat_not_ready",
            "The chat is still connecting. Try again.",
        ));
    }
    let target_adapter = if request.target_adapter.trim().is_empty() {
        parent_adapter.clone()
    } else {
        request.target_adapter.trim().to_owned()
    };
    let provider = runtime
        .provider(&target_adapter)
        .ok_or_else(unavailable)?
        .clone();
    let requested_model = request
        .options
        .as_ref()
        .map(|options| options.model.clone())
        .unwrap_or_default();
    let model = if target_adapter == parent_adapter {
        if requested_model.is_empty() {
            state
                .options
                .as_ref()
                .map(|options| options.model.clone())
                .unwrap_or_default()
        } else {
            if !catalog.models.is_empty()
                && !catalog
                    .models
                    .iter()
                    .any(|model| model.id == requested_model)
            {
                return Err(invalid("That model is not available."));
            }
            requested_model
        }
    } else {
        requested_model
    };
    let title = if request.title.trim().is_empty() {
        super::title_line(&task, super::MAX_TITLE_CHARS)
            .unwrap_or_else(|| "Delegated task".to_owned())
    } else {
        super::title_line(&request.title, super::MAX_TITLE_CHARS)
            .ok_or_else(|| invalid("That title cannot be used."))?
    };
    // tmux ends an option value at a trailing semicolon.
    let title = title.trim_end_matches(';').trim().to_owned();
    let title = if title.is_empty() {
        "Delegated task".to_owned()
    } else {
        title
    };
    let env = checked_env(&request.env)?;
    let isolation = request.isolation.trim();
    if !matches!(isolation, "" | "shared" | "worktree") {
        return Err(invalid("That isolation is not available."));
    }
    let task_id = uuid::Uuid::new_v4().simple().to_string();
    let worktree = if isolation == "worktree" {
        Some(isolate(&parent, &task_id)?)
    } else {
        None
    };
    let full_access = state
        .options
        .as_ref()
        .map(|options| options.permission() == v1::ChatPermissionMode::Full)
        .unwrap_or(false);
    let mut launch = Launch {
        model,
        name: title.clone(),
        prompt: task.clone(),
        full_access,
        env,
        resume: Resume::Fresh,
        ..Default::default()
    };
    if let Some(worktree) = &worktree {
        launch.cwd = worktree.path.clone();
    }
    let spec = ChildSpec {
        parent_pane_id: &parent.pane_id,
        task_id: &task_id,
        title: &title,
        worktree: worktree.as_ref().map_or("", |made| made.path.as_str()),
        branch: worktree.as_ref().map_or("", |made| made.branch.as_str()),
    };
    let child_pane_id = match open(&parent, &provider, &mut launch, &spec) {
        Ok(child) => child,
        Err(error) => {
            if let Some(made) = worktree {
                remove(&made);
            }
            return Err(error);
        }
    };
    let child_key = PaneKey {
        server_identity: parent.server_identity.clone(),
        pane_id: child_pane_id.clone(),
    };
    let entry = Entry {
        task_id: task_id.clone(),
        child_pane_id: child_pane_id.clone(),
        title: title.clone(),
        started_at_unix_millis: super::now_unix_millis(),
        status: "starting".to_owned(),
        ..Default::default()
    };
    {
        let mut delegates = runtime
            .delegates
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        delegates.add(parent.clone(), child_key.clone(), entry);
    }
    runtime
        .ensure_session(&child_key, &target_adapter)
        .map_err(|_| unavailable())?;
    let mut sent = false;
    for _ in 0..SEND_ATTEMPTS {
        match runtime.command(
            &child_key,
            &target_adapter,
            SessionCommand::Send {
                text: task.clone(),
                item_id: String::new(),
                attachments: Vec::new(),
            },
        ) {
            Ok(()) => {
                sent = true;
                break;
            }
            Err(error) if error.code == "chat_not_ready" => {
                std::thread::sleep(SEND_PAUSE);
            }
            Err(error) => return Err(error),
        }
    }
    if !sent {
        return Err(ChatError::new(
            "chat_not_ready",
            "The delegated chat did not become ready.",
        ));
    }
    runtime.refresh_delegates(&parent);
    Ok(v1::ChatResponse {
        task_id,
        child_pane_id,
        status: "working".to_owned(),
        worktree: worktree
            .as_ref()
            .map_or("", |made| made.path.as_str())
            .to_owned(),
        branch: worktree
            .as_ref()
            .map_or("", |made| made.branch.as_str())
            .to_owned(),
        ..Default::default()
    })
}

/// Reads one delegated task's state and, once it has ended, its summary.
pub(crate) fn task_status(
    runtime: &ChatRuntime,
    request: &v1::ChatRequest,
) -> Result<v1::ChatResponse, ChatError> {
    let (parent, _) = resolve_parent(runtime, request)?;
    let task_id = request.task_id.trim();
    if task_id.is_empty() {
        return Err(invalid("A task status needs a task id."));
    }
    let entry = {
        let delegates = runtime
            .delegates
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        delegates
            .entry(&parent, task_id)
            .ok_or_else(|| {
                ChatError::new("chat_task_not_found", "That delegated task is not known.")
            })?
            .clone()
    };
    let tag = pane::read(&entry.child_pane_id);
    let (worktree, branch) = tag
        .as_ref()
        .map(|tag| (tag.worktree.clone(), tag.branch.clone()))
        .unwrap_or_default();
    if entry.ended {
        return Ok(v1::ChatResponse {
            task_id: entry.task_id,
            child_pane_id: entry.child_pane_id,
            status: entry.status,
            summary: entry.summary,
            worktree,
            branch,
            ..Default::default()
        });
    }
    let Some(tag) = tag else {
        return Ok(v1::ChatResponse {
            task_id: entry.task_id,
            child_pane_id: entry.child_pane_id,
            status: "gone".to_owned(),
            worktree,
            branch,
            ..Default::default()
        });
    };
    if tag.adapter.is_empty() {
        return Ok(v1::ChatResponse {
            task_id: entry.task_id,
            child_pane_id: entry.child_pane_id,
            status: "gone".to_owned(),
            worktree,
            branch,
            ..Default::default()
        });
    }
    let child_key = PaneKey {
        server_identity: parent.server_identity.clone(),
        pane_id: entry.child_pane_id.clone(),
    };
    let (state, items) = runtime.with_pane(&child_key, &tag.adapter, |pane| {
        Ok((pane.state.clone(), pane.items.clone()))
    })?;
    let status = match state.connection() {
        v1::ChatConnection::Failed | v1::ChatConnection::Ended => "failed",
        _ => match state.turn() {
            v1::ChatTurnState::Working => "working",
            v1::ChatTurnState::Waiting => "waiting",
            v1::ChatTurnState::Idle => "done",
            _ => "starting",
        },
    };
    let summary = if status == "done" || status == "failed" {
        summary_of_items(&items)
    } else {
        String::new()
    };
    Ok(v1::ChatResponse {
        task_id: entry.task_id,
        child_pane_id: entry.child_pane_id,
        status: status.to_owned(),
        summary,
        worktree,
        branch,
        ..Default::default()
    })
}

/// Stops one delegated task. A finished task keeps its result.
pub(crate) fn task_cancel(
    runtime: &ChatRuntime,
    request: &v1::ChatRequest,
) -> Result<v1::ChatResponse, ChatError> {
    let (parent, _) = resolve_parent(runtime, request)?;
    let task_id = request.task_id.trim();
    if task_id.is_empty() {
        return Err(invalid("Cancelling a task needs a task id."));
    }
    let entry = {
        let delegates = runtime
            .delegates
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        delegates
            .entry(&parent, task_id)
            .ok_or_else(|| {
                ChatError::new("chat_task_not_found", "That delegated task is not known.")
            })?
            .clone()
    };
    let tag = pane::read(&entry.child_pane_id);
    let (worktree, branch) = tag
        .as_ref()
        .map(|tag| (tag.worktree.clone(), tag.branch.clone()))
        .unwrap_or_default();
    if entry.ended {
        return Ok(v1::ChatResponse {
            task_id: entry.task_id,
            child_pane_id: entry.child_pane_id,
            status: entry.status,
            summary: entry.summary,
            worktree,
            branch,
            ..Default::default()
        });
    }
    let Some(tag) = tag else {
        return Ok(v1::ChatResponse {
            task_id: entry.task_id,
            child_pane_id: entry.child_pane_id,
            status: "gone".to_owned(),
            worktree,
            branch,
            ..Default::default()
        });
    };
    if tag.adapter.is_empty() {
        return Ok(v1::ChatResponse {
            task_id: entry.task_id,
            child_pane_id: entry.child_pane_id,
            status: "gone".to_owned(),
            worktree,
            branch,
            ..Default::default()
        });
    }
    let child_key = PaneKey {
        server_identity: parent.server_identity.clone(),
        pane_id: entry.child_pane_id.clone(),
    };
    runtime
        .delegates
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .mark_cancelled(&parent, task_id, false);
    match runtime.command(&child_key, &tag.adapter, SessionCommand::Interrupt) {
        Ok(()) => Ok(v1::ChatResponse {
            task_id: entry.task_id,
            child_pane_id: entry.child_pane_id,
            status: "cancel_requested".to_owned(),
            worktree,
            branch,
            ..Default::default()
        }),
        Err(error) if error.code == "chat_turn_busy" => Ok(v1::ChatResponse {
            task_id: entry.task_id,
            child_pane_id: entry.child_pane_id,
            status: "done".to_owned(),
            summary: entry.summary,
            worktree,
            branch,
            ..Default::default()
        }),
        Err(error) => Err(error),
    }
}

/// Stops every child the parent has running, when the parent is stopped.
pub(crate) fn cancel_children(runtime: &ChatRuntime, parent: &PaneKey) {
    let children = {
        let delegates = runtime
            .delegates
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        delegates.children_of(parent)
    };
    for (child_key, task_id) in children {
        let Some(tag) = pane::read(&child_key.pane_id) else {
            continue;
        };
        if tag.adapter.is_empty() {
            continue;
        }
        runtime
            .delegates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .mark_cancelled(parent, &task_id, true);
        let _ = runtime.command(&child_key, &tag.adapter, SessionCommand::Interrupt);
    }
}

/// Stops one delegated task when `task_id` names one; `None` when it is a
/// provider background task and the caller forwards it to the provider.
pub(crate) fn stop_task(
    runtime: &ChatRuntime,
    parent: &PaneKey,
    task_id: &str,
) -> Option<Result<(), ChatError>> {
    let child = {
        let delegates = runtime
            .delegates
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        delegates.child_for_task(parent, task_id)
    }?;
    let Some(tag) = pane::read(&child.pane_id) else {
        return Some(Ok(()));
    };
    if tag.adapter.is_empty() {
        return Some(Ok(()));
    }
    runtime
        .delegates
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .mark_cancelled(parent, task_id, false);
    match runtime.command(&child, &tag.adapter, SessionCommand::Interrupt) {
        Ok(()) => Some(Ok(())),
        Err(error) if error.code == "chat_turn_busy" => Some(Ok(())),
        Err(error) => Some(Err(error)),
    }
}

/// Follows a child's state after a publish, waking its parent once when the
/// child ends and refreshing the parent's background list.
pub(super) fn on_child_state(
    panes: &Arc<Mutex<super::Panes>>,
    delegates: &Arc<Mutex<Delegates>>,
    child: &PaneKey,
    state: &v1::ChatState,
) {
    let update = {
        let mut delegates = delegates.lock().unwrap_or_else(PoisonError::into_inner);
        delegates.on_child_state(child, state)
    };
    if update.wake.is_none() && !update.ended {
        return;
    }
    let parent_key = update
        .wake
        .as_ref()
        .map(|wake| wake.parent.clone())
        .or_else(|| {
            delegates
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .by_child
                .get(child)
                .map(|(parent, _)| parent.clone())
        });
    let Some(parent_key) = parent_key else {
        return;
    };
    let (summary, parent) = {
        let panes = panes.lock().unwrap_or_else(PoisonError::into_inner);
        let summary = panes
            .0
            .get(child)
            .map(|pane| summary_of_items(&pane.items))
            .unwrap_or_default();
        let parent = panes.0.get(&parent_key).map(|pane| {
            (
                pane.state.adapter_id.clone(),
                pane.state.native_session_id.clone(),
            )
        });
        (summary, parent)
    };
    if let Some(wake) = &update.wake {
        {
            let mut delegates = delegates.lock().unwrap_or_else(PoisonError::into_inner);
            delegates.set_summary(&wake.parent, &wake.task_id, summary.clone());
        }
        if let Some((adapter, native)) = parent
            && !native.is_empty()
        {
            let text = wake_text(wake, &summary);
            let _ = super::send_to_session_in(
                panes,
                &wake.parent.server_identity,
                &adapter,
                &native,
                text,
            );
        }
    } else {
        let task_id = delegates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .by_child
            .get(child)
            .map(|(_, task_id)| task_id.clone());
        if let Some(task_id) = task_id {
            let mut delegates = delegates.lock().unwrap_or_else(PoisonError::into_inner);
            delegates.set_summary(&parent_key, &task_id, summary);
        }
    }
    refresh_delegates(panes, delegates, &parent_key);
}

/// Re-publishes the parent's state with its delegated background tasks as
/// they now stand.
pub(super) fn refresh_delegates(
    panes: &Arc<Mutex<super::Panes>>,
    delegates: &Arc<Mutex<Delegates>>,
    parent: &PaneKey,
) {
    let (known, active) = {
        let delegates = delegates.lock().unwrap_or_else(PoisonError::into_inner);
        (
            delegates.known_ids(parent),
            delegates.background_for(parent),
        )
    };
    let mut panes = panes.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(pane) = panes.0.get_mut(parent) else {
        return;
    };
    let mut state = pane.state.clone();
    state.background.retain(|task| !known.contains(&task.id));
    for task in active {
        if !state.background.iter().any(|held| held.id == task.id) {
            state.background.push(task);
        }
    }
    if state != pane.state {
        panes.publish(parent, Change::State(state));
    }
}

/// The MCP config a Claude Code child is given so it can delegate too. The
/// server command reads `TMUX_PANE` from the agent's environment, so one
/// config serves every pane.
pub(crate) fn claude_mcp_config_path() -> anyhow::Result<String> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let helper = std::env::current_exe()?;
    let path = crate::paths::state_dir().join("mcp-delegate.json");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let config = serde_json::json!({
        "mcpServers": {
            "muxflow": {
                "command": helper.to_string_lossy(),
                "args": ["mcp-delegate"]
            }
        }
    });
    let bytes = serde_json::to_vec_pretty(&config)?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)?;
    file.write_all(&bytes)?;
    Ok(path.to_string_lossy().into_owned())
}

fn wake_text(wake: &Wake, summary: &str) -> String {
    let summary = summary.trim();
    let body = if summary.is_empty() {
        "No reply was recorded."
    } else {
        summary
    };
    if wake.failed {
        format!(
            "Delegated task {} ({}) failed. {}",
            wake.task_id, wake.title, body
        )
    } else if wake.cancelled {
        format!(
            "Delegated task {} ({}) was cancelled. {}",
            wake.task_id, wake.title, body
        )
    } else {
        format!(
            "Delegated task {} ({}) finished. Reply:\n\n{}",
            wake.task_id, wake.title, body
        )
    }
}

fn summary_of_items(items: &[v1::ChatItem]) -> String {
    let assistant = i32::from(v1::ChatItemKind::Assistant);
    let text = items
        .iter()
        .rev()
        .find(|item| item.kind == assistant && !item.text.trim().is_empty())
        .map(|item| item.text.as_str())
        .unwrap_or_default();
    let mut summary = text.trim().to_owned();
    super::cut(&mut summary, MAX_SUMMARY_BYTES);
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(pane_id: &str) -> PaneKey {
        PaneKey {
            server_identity: "test".into(),
            pane_id: pane_id.into(),
        }
    }

    fn state(turn: v1::ChatTurnState, connection: v1::ChatConnection) -> v1::ChatState {
        v1::ChatState {
            turn: turn.into(),
            connection: connection.into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_child_wakes_its_parent_once_when_it_ends() {
        let mut delegates = Delegates::default();
        let parent = key("%1");
        let child = key("%2");
        delegates.add(
            parent.clone(),
            child.clone(),
            Entry {
                task_id: "t1".into(),
                child_pane_id: "%2".into(),
                title: "Child".into(),
                ..Default::default()
            },
        );
        assert!(
            delegates
                .on_child_state(
                    &child,
                    &state(v1::ChatTurnState::Working, v1::ChatConnection::Ready)
                )
                .wake
                .is_none()
        );
        let wake = delegates
            .on_child_state(
                &child,
                &state(v1::ChatTurnState::Idle, v1::ChatConnection::Ready),
            )
            .wake
            .expect("a wake when the child ends");
        assert_eq!(wake.task_id, "t1");
        assert!(!wake.cancelled && !wake.failed);
        assert!(
            delegates
                .on_child_state(
                    &child,
                    &state(v1::ChatTurnState::Idle, v1::ChatConnection::Ready)
                )
                .wake
                .is_none(),
            "a second end does not wake again"
        );
        assert!(delegates.entry(&parent, "t1").unwrap().ended);
        assert!(delegates.background_for(&parent).is_empty());
    }

    #[test]
    fn a_cancelled_or_failed_child_says_so() {
        let mut delegates = Delegates::default();
        let parent = key("%1");
        let child = key("%2");
        delegates.add(
            parent.clone(),
            child.clone(),
            Entry {
                task_id: "t1".into(),
                child_pane_id: "%2".into(),
                title: "Child".into(),
                ..Default::default()
            },
        );
        delegates.on_child_state(
            &child,
            &state(v1::ChatTurnState::Working, v1::ChatConnection::Ready),
        );
        delegates.mark_cancelled(&parent, "t1", false);
        let wake = delegates
            .on_child_state(
                &child,
                &state(v1::ChatTurnState::Idle, v1::ChatConnection::Ready),
            )
            .wake
            .unwrap();
        assert!(wake.cancelled && !wake.failed);
        assert_eq!(
            wake_text(&wake, "Interrupted."),
            "Delegated task t1 (Child) was cancelled. Interrupted."
        );

        let mut failed = Delegates::default();
        failed.add(
            parent.clone(),
            child.clone(),
            Entry {
                task_id: "t2".into(),
                child_pane_id: "%2".into(),
                title: "Child".into(),
                ..Default::default()
            },
        );
        let wake = failed
            .on_child_state(
                &child,
                &state(v1::ChatTurnState::Working, v1::ChatConnection::Failed),
            )
            .wake
            .unwrap();
        assert!(wake.failed && !wake.cancelled);
        assert_eq!(
            wake_text(&wake, "the agent exited"),
            "Delegated task t2 (Child) failed. the agent exited"
        );
    }

    #[test]
    fn a_finished_child_reports_its_reply() {
        let wake = Wake {
            parent: key("%1"),
            task_id: "t1".into(),
            title: "Child".into(),
            cancelled: false,
            failed: false,
        };
        assert_eq!(
            wake_text(&wake, "  All tests passed.  "),
            "Delegated task t1 (Child) finished. Reply:\n\nAll tests passed."
        );
        assert_eq!(
            wake_text(&wake, ""),
            "Delegated task t1 (Child) finished. Reply:\n\nNo reply was recorded."
        );
    }
}
