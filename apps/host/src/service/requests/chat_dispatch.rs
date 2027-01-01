//! `OPERATION_CHAT` (docs/design/chat-plan.md §4).
//!
//! Thin: the timeline, the subscriptions and every bound live in
//! `service::chat`; this maps a `ChatRequest` to a `ChatRuntime` call and its
//! outcome to a `Response`.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use tmux_agent_protocol::v1;

use super::super::SequencerControl;
use super::super::chat::{
    Attached, ChatError, ChatRuntime, PaneKey, SessionCommand, admit_attachments, agent_program,
    cancel_children, delegate, open_delegate, open_delegate_cross, open_fork, pane, stop_task,
    task_cancel, task_status, terminal_commands as commands_of,
};
use super::super::snapshot::tmux_command;
use super::super::terminal::validate_tmux_id;
use super::super::tmux_actions::escaped_format_literal;
use super::agent_dispatch::agent_launch_argv;
use super::{response_error, send_response};

/// "%" and the digits of a u32.
const MAX_PANE_ID_BYTES: usize = 11;
const MAX_SERVER_IDENTITY_BYTES: usize = 1024;
/// The longest side question. It starts its fork on the agent's command
/// line, and tmux takes no command much longer than this.
const MAX_SIDE_QUESTION_BYTES: usize = 8 * 1024;

/// The topology a connection last saw, and the identity of its server.
type Baseline = Option<(tmux_control::TmuxSnapshot, String)>;
/// A connection's requests that are not answered yet.
type Pending = Mutex<HashMap<u64, Arc<AtomicBool>>>;

/// The last outstanding task for each pane on this connection. Only the
/// ordered lane registers work, so a later request can take its predecessor
/// before spawning. Finished tasks are discarded on the next chat request.
pub(in crate::service) type ChatTasks = Mutex<BTreeMap<PaneKey, tokio::task::JoinHandle<()>>>;

pub(super) async fn handle(
    request_id: u64,
    request: v1::Request,
    control_tx: &tokio::sync::mpsc::Sender<SequencerControl>,
    connection_id: u64,
    topology_baseline: &Arc<Mutex<Baseline>>,
    pending: &Arc<Pending>,
    tasks: &ChatTasks,
) {
    use v1::ChatAction as Action;
    let chat = request.chat.as_ref();
    let action = chat.and_then(|chat| Action::try_from(chat.action).ok());
    let key = chat
        .filter(|_| {
            !matches!(
                action,
                Some(
                    Action::TerminalCommands
                        | Action::SetMode
                        | Action::Delegate
                        | Action::TaskStatus
                        | Action::TaskCancel
                )
            )
        })
        .map(|chat| PaneKey {
            server_identity: chat.expected_server_identity.clone(),
            pane_id: chat.pane_id.clone(),
        });
    let mut previous = None;
    let slow = matches!(
        action,
        Some(Action::Fork | Action::SideFork | Action::End | Action::Delegate)
    );
    if let Some(key) = &key {
        let mut tasks = tasks.lock().unwrap();
        tasks.retain(|_, task| !task.is_finished());
        previous = tasks.remove(key);
    }
    if !slow && previous.is_none() && action != Some(Action::TerminalCommands) {
        answer(
            request_id,
            request,
            control_tx,
            connection_id,
            topology_baseline,
        )
        .await;
        pending.lock().unwrap().remove(&request_id);
        return;
    }
    // Bound the work that can collect beside the ordered lane as well.
    if pending.lock().unwrap().len() > super::super::ORDERED_REQUEST_QUEUE {
        if let (Some(previous), Some(key)) = (previous, key) {
            tasks.lock().unwrap().insert(key, previous);
        }
        respond(
            control_tx,
            request_id,
            Err(ChatError::new(
                "chat_queue_full",
                "The connection is too busy. Try again.",
            )),
        )
        .await;
        pending.lock().unwrap().remove(&request_id);
        return;
    }
    let control_tx = control_tx.clone();
    let topology_baseline = Arc::clone(topology_baseline);
    let pending = Arc::clone(pending);
    let task = tokio::spawn(async move {
        if let Some(previous) = previous {
            let _ = previous.await;
            // Cancel and disconnect may have arrived during the wait.
            let cancelled = pending
                .lock()
                .unwrap()
                .get(&request_id)
                .is_none_or(|token| token.load(Ordering::Acquire));
            if cancelled {
                send_response(
                    &control_tx,
                    request_id,
                    response_error("cancelled", "request was cancelled before execution"),
                )
                .await;
                pending.lock().unwrap().remove(&request_id);
                return;
            }
        }
        if action == Some(Action::TerminalCommands) {
            terminal_commands(request_id, request, &control_tx, topology_baseline).await;
        } else {
            answer(
                request_id,
                request,
                &control_tx,
                connection_id,
                &topology_baseline,
            )
            .await;
        }
        pending.lock().unwrap().remove(&request_id);
    });
    if let Some(key) = key {
        tasks.lock().unwrap().insert(key, task);
    }
}

async fn answer(
    request_id: u64,
    request: v1::Request,
    control_tx: &tokio::sync::mpsc::Sender<SequencerControl>,
    connection_id: u64,
    topology_baseline: &Arc<Mutex<Baseline>>,
) {
    let outcome = match request.chat {
        None => Err(invalid("A chat operation needs a chat payload.")),
        Some(mut chat) => {
            // The files a message names are checked, and its inline images
            // read, before anything else of it: off the runtime, and with no
            // lock held.
            let wanted = std::mem::take(&mut chat.attachments);
            let sends = chat.action == i32::from(v1::ChatAction::Send);
            let attached = match wanted.is_empty() || !sends {
                true => Ok(Vec::new()),
                false => tokio::task::spawn_blocking(move || admit_attachments(wanted))
                    .await
                    .unwrap_or_else(|_| {
                        Err(ChatError::new(
                            "chat_attachment_missing",
                            "The attachments could not be read.",
                        ))
                    }),
            };
            let blocks = [
                v1::ChatAction::Fork,
                v1::ChatAction::SideFork,
                v1::ChatAction::SetMode,
                v1::ChatAction::End,
                v1::ChatAction::Delegate,
            ]
            .iter()
            .any(|action| chat.action == i32::from(*action));
            match attached {
                // A fork reads the agent's record, runs tmux and reads the
                // agent's process, an end waits for the agent to go, and a
                // change of mode is synced to disk:
                // off the runtime's workers, as an agent operation is, so a
                // stalled disk parks only the blocking pool.
                Ok(attached) if blocks => {
                    let baseline = Arc::clone(topology_baseline);
                    tokio::task::spawn_blocking(move || {
                        dispatch(chat, attached, connection_id, &baseline)
                    })
                    .await
                    .unwrap_or_else(|_| {
                        Err(ChatError::new(
                            "chat_request_failed",
                            "The request could not be run.",
                        ))
                    })
                }
                Ok(attached) => dispatch(chat, attached, connection_id, topology_baseline),
                Err(error) => Err(error),
            }
        }
    };
    respond(control_tx, request_id, outcome).await;
}

async fn respond(
    control_tx: &tokio::sync::mpsc::Sender<SequencerControl>,
    request_id: u64,
    outcome: Result<v1::ChatResponse, ChatError>,
) {
    let response = match outcome {
        Ok(chat) => v1::Response {
            ok: true,
            chat: Some(chat),
            ..Default::default()
        },
        Err(error) => response_error(error.code, &error.message),
    };
    send_response(control_tx, request_id, response).await;
}

/// Answers TERMINAL_COMMANDS, on the blocking pool: the pane's agent may be
/// started to ask it.
async fn terminal_commands(
    request_id: u64,
    request: v1::Request,
    control_tx: &tokio::sync::mpsc::Sender<SequencerControl>,
    topology_baseline: Arc<Mutex<Baseline>>,
) {
    let outcome = match request.chat {
        None => Err(invalid("A chat operation needs a chat payload.")),
        Some(chat) => {
            tokio::task::spawn_blocking(move || terminal_commands_of(&chat, &topology_baseline))
                .await
                .unwrap_or_else(|_| {
                    Err(ChatError::new(
                        "chat_request_failed",
                        "The request could not be run.",
                    ))
                })
        }
    };
    let outcome = outcome.map(|commands| v1::ChatResponse {
        commands,
        ..Default::default()
    });
    respond(control_tx, request_id, outcome).await;
}

/// The commands of the agent in the terminal pane `request` names, which is
/// checked as any pane action's is. Blocks for as long as asking the agent
/// takes.
fn terminal_commands_of(
    request: &v1::ChatRequest,
    topology_baseline: &Mutex<Baseline>,
) -> Result<Vec<v1::ChatCommand>, ChatError> {
    check_pane(request)?;
    let (pane_pid, current_path) = match topology_baseline.lock().unwrap().as_ref() {
        Some((_, identity)) if *identity != request.expected_server_identity => {
            return Err(server_changed());
        }
        Some((snapshot, _)) => {
            let pane = snapshot
                .panes
                .iter()
                .find(|pane| pane.id == request.pane_id)
                .ok_or_else(pane_closed)?;
            (pane.pane_pid, pane.current_path.clone())
        }
        // A connection with no topology has no pane to look in.
        None => return Ok(Vec::new()),
    };
    Ok(commands_of(pane_pid, &current_path))
}

/// Every action but SET_MODE names a pane of the tmux server the caller saw
/// it on. Both name the chat, so neither is taken at any length.
fn check_pane(request: &v1::ChatRequest) -> Result<(), ChatError> {
    if validate_tmux_id(&request.pane_id, '%').is_err() || request.pane_id.len() > MAX_PANE_ID_BYTES
    {
        return Err(invalid("A chat action needs a pane."));
    }
    if request.expected_server_identity.len() > MAX_SERVER_IDENTITY_BYTES {
        return Err(invalid("That is not a tmux server."));
    }
    Ok(())
}

fn server_changed() -> ChatError {
    ChatError::new(
        "chat_server_changed",
        "The tmux server changed. Reopen the chat.",
    )
}

fn pane_closed() -> ChatError {
    ChatError::new("chat_unavailable", "That pane has closed.")
}

fn dispatch(
    request: v1::ChatRequest,
    attachments: Vec<Attached>,
    connection_id: u64,
    topology_baseline: &Mutex<Baseline>,
) -> Result<v1::ChatResponse, ChatError> {
    use v1::ChatAction as Action;
    let runtime = ChatRuntime::global();
    let action = Action::try_from(request.action).unwrap_or_default();
    match action {
        Action::Unspecified => return Err(invalid("Unknown chat action.")),
        // Answered by `terminal_commands`, off the ordered lane.
        Action::TerminalCommands => return Err(invalid("That is not a chat action.")),
        Action::SetMode => {
            let mode = v1::ChatAgentMode::try_from(request.mode).unwrap_or_default();
            let mode = if request.initialize_if_unset {
                runtime.configure_agent_mode(mode, true)?
            } else {
                runtime.set_agent_mode(mode)?;
                mode
            };
            return Ok(v1::ChatResponse {
                mode: mode.into(),
                ..Default::default()
            });
        }
        Action::Delegate => {
            let response = delegate(
                runtime,
                &request,
                |parent_key, task_id| {
                    let tag = pane::read(&parent_key.pane_id).ok_or_else(|| {
                        ChatError::new("chat_unavailable", "The parent pane has closed.")
                    })?;
                    crate::service::git::create_delegate_worktree(&tag.cwd, task_id).map_err(
                        |error| {
                            ChatError::new(
                                "chat_delegate_unavailable",
                                format!("The worktree could not be made: {error}"),
                            )
                        },
                    )
                },
                |parent_key, provider, launch, spec| {
                    let parent_tag = pane::read(&parent_key.pane_id).ok_or_else(|| {
                        ChatError::new("chat_unavailable", "The parent pane has closed.")
                    })?;
                    let same = parent_tag.adapter == provider.adapter_id();
                    if same {
                        let program = agent_program(&parent_key.pane_id, provider.adapter_id())
                            .ok_or_else(|| {
                                ChatError::new(
                                    "chat_delegate_unavailable",
                                    "The parent agent is not running.",
                                )
                            })?;
                        launch.program = program;
                        open_delegate(&parent_key.pane_id, provider.as_ref(), launch, spec)
                    } else {
                        let adapter =
                            crate::service::agents::adapters::by_id(provider.adapter_id())
                                .ok_or_else(|| {
                                    ChatError::new(
                                        "chat_delegate_unavailable",
                                        "That provider cannot start a chat.",
                                    )
                                })?;
                        launch.program = vec![adapter.executable().to_owned()];
                        launch.delegate = provider.adapter_id() == "claude-code";
                        open_delegate_cross(&parent_key.pane_id, provider.as_ref(), launch, spec)
                    }
                    .map_err(|_| {
                        ChatError::new(
                            "chat_delegate_unavailable",
                            "The delegated chat could not be opened.",
                        )
                    })
                },
                |made| {
                    let _ = crate::service::git::remove_delegate_worktree(made);
                },
            )?;
            *topology_baseline.lock().unwrap() = None;
            return Ok(response);
        }
        Action::TaskStatus => return task_status(runtime, &request),
        Action::TaskCancel => return task_cancel(runtime, &request),
        _ => {}
    }

    check_pane(&request)?;
    let key = PaneKey {
        server_identity: request.expected_server_identity,
        pane_id: request.pane_id,
    };
    let baseline = topology_baseline.lock().unwrap();
    let pane = |pane_id: &str| {
        let (snapshot, _) = baseline.as_ref()?;
        snapshot.panes.iter().find(|pane| pane.id == pane_id)
    };
    if let Some((_, identity)) = baseline.as_ref() {
        runtime.forget_closed(Some(connection_id), identity, |pane_id| {
            pane(pane_id).is_some()
        });
    }
    // Whatever else is wrong with the request, a connection can let go.
    if action == Action::Close {
        runtime.close(connection_id, &key);
        return Ok(v1::ChatResponse::default());
    }
    // The pane must be one of the server this connection last saw. A
    // connection with no topology has nothing to compare against and is taken
    // at its word, with its pane untagged: one that never asked for it, or
    // one that has just launched an agent and not yet heard the result.
    let (tagged, title) = match baseline.as_ref() {
        Some((_, identity)) if *identity != key.server_identity => {
            return Err(server_changed());
        }
        Some((snapshot, _)) => {
            let pane = pane(&key.pane_id).ok_or_else(pane_closed)?;
            // A tab with a locked name publishes no pane title: that name is
            // the one its agent goes by.
            let title = if pane.title.is_empty() {
                let tab = |window: &&tmux_control::Window| window.id == pane.window_id;
                snapshot
                    .windows
                    .iter()
                    .find(tab)
                    .map_or("", |window| window.name.as_str())
            } else {
                pane.title.as_str()
            };
            (pane.chat_adapter_id.clone(), title.to_owned())
        }
        None => (String::new(), String::new()),
    };
    drop(baseline);
    let adapter_id = runtime.adapter_for(&tagged);
    let command = |command| {
        runtime
            .command(&key, &adapter_id, command)
            .map(|()| v1::ChatResponse::default())
    };
    match action {
        Action::Open => {
            runtime.open(connection_id, &key, &adapter_id, request.resume.as_ref())?;
            Ok(v1::ChatResponse::default())
        }
        Action::Send => command(SessionCommand::Send {
            text: request.text,
            item_id: request.client_message_id,
            attachments,
        }),
        Action::Interrupt => {
            let result = command(SessionCommand::Interrupt);
            cancel_children(runtime, &key);
            result
        }
        Action::SendNow => command(SessionCommand::SendNow),
        // A missing answer is not a denial.
        Action::Answer => command(SessionCommand::Answer {
            request_id: request.request_id,
            answer: request
                .answer
                .ok_or_else(|| invalid("Answering needs the answer."))?,
        }),
        Action::Rewind => command(SessionCommand::Rewind {
            item_id: request.item_id,
            // Filled in by the runtime, which holds the timeline.
            after_item_id: String::new(),
        }),
        Action::SetOptions => {
            command(SessionCommand::SetOptions(request.options.ok_or_else(
                || invalid("Changing options needs the options."),
            )?))
        }
        // The runtime checks that the state lists it as one that can be stopped.
        Action::StopTask => {
            if let Some(result) = stop_task(runtime, &key, &request.task_id) {
                result.map(|()| v1::ChatResponse::default())
            } else {
                command(SessionCommand::StopTask {
                    task_id: request.task_id,
                })
            }
        }
        Action::GetToolDetails => {
            runtime.tool_details(&key, &adapter_id, &request.item_id, &request.details_key)
        }
        Action::LoadOlder => runtime.load_older(&key, &adapter_id, &request.older_cursor),
        // The pane's own tag says whether it is a chat: the topology this
        // connection saw may be from before it became one.
        Action::End => {
            cancel_children(runtime, &key);
            runtime.end(&key).map(|()| v1::ChatResponse::default())
        }
        Action::SideFork => {
            let forked_pane_id = side_fork(runtime, &key, &adapter_id, &request.text, &title)?;
            // The topology actor publishes the server as it is with the fork.
            *topology_baseline.lock().unwrap() = None;
            Ok(v1::ChatResponse {
                forked_pane_id,
                ..Default::default()
            })
        }
        // A reply's fork: the chat starts it itself, beside its source.
        Action::Fork => {
            let forked_pane_id =
                runtime.fork(&key, &adapter_id, &request.item_id, &title, open_fork)?;
            *topology_baseline.lock().unwrap() = None;
            Ok(v1::ChatResponse {
                forked_pane_id,
                ..Default::default()
            })
        }
        Action::Unspecified
        | Action::SetMode
        | Action::Close
        | Action::TerminalCommands
        | Action::Delegate
        | Action::TaskStatus
        | Action::TaskCancel => unreachable!("answered above"),
    }
}

/// Opens a copy of the pane's conversation in a split beside it, with
/// `text` as the copy's first message: the agent's own branch command, the
/// way the Agents list starts a branch, and the question after it. In Chat
/// mode the copy becomes a chat like any agent that starts.
fn side_fork(
    runtime: &ChatRuntime,
    key: &PaneKey,
    adapter_id: &str,
    text: &str,
    title: &str,
) -> Result<String, ChatError> {
    let unavailable = |message: &str| ChatError::new("chat_side_fork_unavailable", message);
    if text.trim().is_empty() {
        return Err(invalid("A side question needs some text."));
    }
    if text.len() > MAX_SIDE_QUESTION_BYTES {
        return Err(ChatError::new(
            "chat_message_too_large",
            "That side question is too long. Ask it in a shorter message.",
        ));
    }
    let source = runtime
        .conversation(key, adapter_id)
        .ok_or_else(|| unavailable("This chat has no conversation to fork yet."))?;
    let adapter = super::super::agents::adapters::by_id(&source.adapter_id)
        .ok_or_else(|| unavailable("This chat's agent cannot be forked."))?;
    let mut launch = adapter.branch(&source.native_session_id, title);
    // The fork has its source's model and permissions.
    launch.arguments.extend(source.arguments);
    launch.arguments.extend(["--".to_owned(), text.to_owned()]);
    let failed = |_| unavailable("The fork could not be opened.");
    let output = tmux_command()
        .map_err(failed)?
        .args(["split-window", "-h", "-P", "-F", "#{pane_id}", "-t"])
        .arg(&key.pane_id)
        .arg("-c")
        // tmux reads a start directory as a format.
        .arg(escaped_format_literal(&source.folder))
        .args(agent_launch_argv(launch))
        // Marked in the same step, on the pane the split made: the chat the
        // fork becomes reads the mark, and may be starting already.
        .args([
            ";",
            "set-option",
            "-p",
            super::super::chat::SIDE_OPTION,
            "1",
        ])
        .output()
        .map_err(|_| unavailable("The fork could not be opened."))?;
    let forked = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !output.status.success() || validate_tmux_id(&forked, '%').is_err() {
        return Err(unavailable("The fork could not be opened."));
    }
    // So that the fork is never listed as a session of its own.
    super::super::history::History::global().hide_pane(&forked);
    Ok(forked)
}

fn invalid(message: &str) -> ChatError {
    ChatError::new("chat_invalid_request", message)
}

#[cfg(test)]
mod tests {
    use tmux_agent_protocol::v1::{ChatAction as Action, chat_event::Change};

    use super::*;
    use crate::service::events::register_control_event_sink;

    fn baseline(server_identity: &str, pane_ids: &[&str]) -> Baseline {
        let pane = |id: &&str| tmux_control::Pane {
            id: (*id).to_owned(),
            session_id: "$1".into(),
            window_id: "@1".into(),
            index: 0,
            active: false,
            width: 80,
            height: 24,
            left: 0,
            top: 0,
            current_path: String::new(),
            current_command: String::new(),
            pane_pid: 0,
            start_command: String::new(),
            title: String::new(),
            chat_adapter_id: String::new(),
        };
        let snapshot = tmux_control::TmuxSnapshot {
            panes: pane_ids.iter().map(pane).collect(),
            ..Default::default()
        };
        Some((snapshot, server_identity.to_owned()))
    }

    fn request(action: Action, server_identity: &str, pane_id: &str) -> v1::ChatRequest {
        v1::ChatRequest {
            action: action.into(),
            pane_id: pane_id.into(),
            expected_server_identity: server_identity.into(),
            ..Default::default()
        }
    }

    /// The ids here are this test's own: the runtime is the process's.
    #[tokio::test]
    async fn a_pane_action_is_for_a_pane_of_the_server_the_connection_last_saw() {
        const OLD: &str = "dispatch-test-old-server";
        const NEW: &str = "dispatch-test-new-server";
        const PANE: &str = "%9101";
        let (sender, mut queue) = tokio::sync::mpsc::channel(64);
        let connection = register_control_event_sink(sender);
        let seen = Mutex::new(baseline(OLD, &[PANE]));
        let outcome = |request: v1::ChatRequest| {
            dispatch(request, Vec::new(), connection.id, &seen)
                .map(|_| ())
                .map_err(|error| error.code)
        };
        let mut snapshot = || loop {
            let SequencerControl::OrderedEvent(event) = queue.try_recv().expect("no snapshot")
            else {
                continue;
            };
            if let Some(Change::Snapshot(snapshot)) = event.chat.and_then(|chat| chat.change) {
                return snapshot;
            }
        };
        let send = |server_identity: &str, pane_id: &str| v1::ChatRequest {
            text: "go".into(),
            client_message_id: "m1".into(),
            ..request(Action::Send, server_identity, pane_id)
        };

        assert_eq!(outcome(request(Action::Open, OLD, PANE)), Ok(()));
        assert_eq!(snapshot().items.len(), 50);
        assert_eq!(outcome(send(OLD, PANE)), Ok(()));
        // Another server's pane, and a pane this server does not have.
        assert_eq!(outcome(send(NEW, PANE)), Err("chat_server_changed"));
        assert_eq!(outcome(send(OLD, "%9102")), Err("chat_unavailable"));

        // The server is replaced. Its chat can no longer be acted on, but it
        // can always be let go.
        *seen.lock().unwrap() = baseline(NEW, &[PANE]);
        assert_eq!(
            outcome(request(Action::Interrupt, OLD, PANE)),
            Err("chat_server_changed")
        );
        assert_eq!(outcome(request(Action::Close, OLD, PANE)), Ok(()));
        // The same pane id on the new server is a new chat, without the
        // message sent to the old one.
        assert_eq!(outcome(request(Action::Open, NEW, PANE)), Ok(()));
        let reopened = snapshot();
        assert_eq!(reopened.items.len(), 50);
        assert!(reopened.items.iter().all(|item| item.id != "m1"));
        assert_eq!(outcome(send(NEW, PANE)), Ok(()));

        // Once the pane closes, its chat is forgotten with it.
        *seen.lock().unwrap() = baseline(NEW, &[]);
        assert_eq!(outcome(request(Action::Close, NEW, PANE)), Ok(()));
        assert_eq!(
            outcome(request(Action::Open, NEW, PANE)),
            Err("chat_unavailable")
        );
        *seen.lock().unwrap() = baseline(NEW, &[PANE]);
        assert_eq!(outcome(send(NEW, PANE)), Ok(()));
    }

    /// The refusals come before anything is opened: no pane is made here.
    #[tokio::test]
    async fn a_fork_of_a_reply_names_the_reply_and_is_refused_mid_turn() {
        const SERVER: &str = "dispatch-test-fork-server";
        const PANE: &str = "%9111";
        let (sender, _queue) = tokio::sync::mpsc::channel(4096);
        let connection = register_control_event_sink(sender);
        let seen = Mutex::new(baseline(SERVER, &[PANE]));
        let outcome = |request: v1::ChatRequest| {
            dispatch(request, Vec::new(), connection.id, &seen).map_err(|error| error.code)
        };
        let fork = |item_id: &str| v1::ChatRequest {
            item_id: item_id.into(),
            ..request(Action::Fork, SERVER, PANE)
        };
        assert!(outcome(request(Action::Open, SERVER, PANE)).is_ok());
        assert_eq!(
            outcome(fork("no-such-item")).unwrap_err(),
            "chat_item_not_found"
        );
        assert_eq!(outcome(fork("")).unwrap_err(), "chat_item_not_found");
        // The scripted chat starts a turn, whose reply is not over.
        let send = v1::ChatRequest {
            text: "go".into(),
            client_message_id: "m1".into(),
            ..request(Action::Send, SERVER, PANE)
        };
        assert!(outcome(send).is_ok());
        assert_eq!(outcome(fork("m1")).unwrap_err(), "chat_turn_busy");
        assert!(seen.lock().unwrap().is_some(), "nothing was opened");
    }

    /// A fork, which runs beside the ordered lane, is answered as any other
    /// request is, and its id is let go once it is.
    #[tokio::test]
    async fn a_fork_is_answered_from_beside_the_ordered_lane() {
        const SERVER: &str = "dispatch-test-fork-lane-server";
        const PANE: &str = "%9121";
        let (sender, _queue) = tokio::sync::mpsc::channel(4096);
        let connection = register_control_event_sink(sender);
        let seen = Arc::new(Mutex::new(baseline(SERVER, &[PANE])));
        assert!(
            dispatch(
                request(Action::Open, SERVER, PANE),
                Vec::new(),
                connection.id,
                &seen
            )
            .is_ok()
        );
        let (control_tx, mut control_rx) = tokio::sync::mpsc::channel(4);
        for action in [Action::Fork, Action::SideFork] {
            let chat = v1::ChatRequest {
                item_id: "no-such-item".into(),
                ..request(action, SERVER, PANE)
            };
            let request = v1::Request {
                chat: Some(chat),
                ..Default::default()
            };
            let pending = Arc::new(Mutex::new(HashMap::from([(7, Arc::default())])));
            handle(
                7,
                request,
                &control_tx,
                connection.id,
                &seen,
                &pending,
                &ChatTasks::default(),
            )
            .await;
            let Some(SequencerControl::Response {
                request_id,
                response,
                ..
            }) = control_rx.recv().await
            else {
                panic!("no response");
            };
            assert_eq!(request_id, 7);
            assert!(!response.ok);
            tokio::task::yield_now().await;
            assert!(pending.lock().unwrap().is_empty());
            // The reply is not in the chat; a side question needs its text.
            let expected = match action {
                Action::Fork => "chat_item_not_found",
                _ => "chat_invalid_request",
            };
            assert_eq!(response.error_code, expected);
        }
        assert!(seen.lock().unwrap().is_some(), "nothing was opened");
    }

    /// An end or a fork can take seconds, and what the connection sends after
    /// one is answered meanwhile. Here each waits on the connection's
    /// topology, which is held, as an end waits for its agent to go.
    #[tokio::test]
    async fn what_follows_a_slow_end_or_fork_is_answered_before_it() {
        const SERVER: &str = "dispatch-test-beside-server";
        const PANE: &str = "%9141";
        let seen = Arc::new(Mutex::new(baseline(SERVER, &[PANE])));
        let (release, released) = std::sync::mpsc::channel::<()>();
        let (held, holding) = std::sync::mpsc::channel();
        let holder = {
            let seen = Arc::clone(&seen);
            std::thread::spawn(move || {
                let _held = seen.lock().unwrap();
                held.send(()).unwrap();
                let _ = released.recv();
            })
        };
        holding.recv().unwrap();

        let pending = Arc::new(Mutex::new(HashMap::new()));
        let (control_tx, mut control_rx) = tokio::sync::mpsc::channel(8);
        let chat = |chat| v1::Request {
            chat: Some(chat),
            ..Default::default()
        };
        let fork = v1::ChatRequest {
            item_id: "no-such-item".into(),
            ..request(Action::Fork, SERVER, PANE)
        };
        let tasks = ChatTasks::default();
        let lane = [
            (1, request(Action::End, SERVER, "%9142")),
            (2, fork),
            (3, request(Action::SideFork, SERVER, PANE)),
            (5, request(Action::Rewind, SERVER, PANE)),
            // Refused before anything the ones above wait on.
            (4, request(Action::Interrupt, SERVER, "")),
        ];
        // One after another, as the lane runs them.
        for (request_id, request) in lane {
            pending.lock().unwrap().insert(request_id, Arc::default());
            let handled = handle(
                request_id,
                chat(request),
                &control_tx,
                0,
                &seen,
                &pending,
                &tasks,
            );
            tokio::time::timeout(std::time::Duration::from_secs(5), handled)
                .await
                .expect("the lane waited for the request");
        }
        async fn answered(
            control_rx: &mut tokio::sync::mpsc::Receiver<SequencerControl>,
        ) -> (u64, bool) {
            match control_rx.recv().await {
                Some(SequencerControl::Response {
                    request_id,
                    response,
                    ..
                }) => (request_id, response.ok),
                _ => panic!("no response"),
            }
        }
        assert_eq!(answered(&mut control_rx).await, (4, false));
        assert_eq!(pending.lock().unwrap().len(), 4);

        release.send(()).unwrap();
        holder.join().unwrap();
        let mut rest = Vec::new();
        for _ in 0..4 {
            rest.push(answered(&mut control_rx).await);
        }
        rest.retain(|(id, _)| *id != 1);
        assert_eq!(rest, [(2, false), (3, false), (5, false)]);
        tokio::task::yield_now().await;
        assert!(pending.lock().unwrap().is_empty());
    }

    /// The pane is checked as a chat's is; one with no agent in it, here
    /// one with no process at all, lists nothing.
    #[tokio::test]
    async fn a_terminals_commands_are_for_a_pane_of_the_server_the_connection_saw() {
        const SERVER: &str = "dispatch-test-terminal-commands-server";
        const PANE: &str = "%9131";
        let seen = Arc::new(Mutex::new(baseline(SERVER, &[PANE])));
        let commands = |server_identity: &str, pane_id: &str| {
            terminal_commands_of(
                &request(Action::TerminalCommands, server_identity, pane_id),
                &seen,
            )
            .map_err(|error| error.code)
        };
        assert_eq!(commands(SERVER, PANE), Ok(Vec::new()));
        assert_eq!(commands("another-server", PANE), Err("chat_server_changed"));
        assert_eq!(commands(SERVER, "%9132"), Err("chat_unavailable"));
        assert_eq!(commands(SERVER, ""), Err("chat_invalid_request"));
        // Not a chat's action.
        assert_eq!(
            dispatch(
                request(Action::TerminalCommands, SERVER, PANE),
                Vec::new(),
                0,
                &seen
            )
            .map_err(|error| error.code),
            Err("chat_invalid_request")
        );

        let wanted = v1::Request {
            chat: Some(request(Action::TerminalCommands, SERVER, PANE)),
            ..Default::default()
        };
        let (control_tx, mut control_rx) = tokio::sync::mpsc::channel(4);
        handle(
            9,
            wanted,
            &control_tx,
            0,
            &seen,
            &Arc::default(),
            &ChatTasks::default(),
        )
        .await;
        let Some(SequencerControl::Response {
            request_id,
            response,
            ..
        }) = control_rx.recv().await
        else {
            panic!("no response");
        };
        assert_eq!(request_id, 9);
        assert!(response.ok);
        assert!(response.chat.unwrap().commands.is_empty());
    }
}
