//! `muxflow-host chat`: drives an agent in Chat mode through the running
//! daemon, as the desktop does, so that a script or another agent can.
//!
//! - `send <pane> <message>` sends a user message, as the composer does.
//! - `pending <pane>` prints what the agent is stopped on, a question or a
//!   permission request, as JSON, or `null`.
//! - `answer <pane> <request-id> <answers | - | --skip>` answers that question,
//!   or skips it. Skipping a permission request denies it. Nothing here allows
//!   one: that stays with a person.
//! - `delegate`, `task-status` and `task-cancel` take one JSON object on
//!   stdin and print one on stdout, for an agent's delegation tool.
//!
//! A chat pane's agent reads only what the daemon writes to it: typing into
//! the pane is thrown away, and connecting to the agent's socket takes it
//! from the daemon. A terminal pane is refused; `tmux send-keys` reaches it.

use std::{
    io::{BufReader, Read},
    os::unix::net::UnixStream,
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context, bail};
use serde_json::{Value, json};
use tmux_agent_protocol::{
    envelope, read_frame_sync,
    v1::{self, envelope::Payload},
    write_frame_sync,
};

use crate::paths;

const USAGE: &str = "usage: muxflow-host chat <send [--socket PATH] <pane-id> <message | -> \
                     | pending [--socket PATH] <pane-id> \
                     | answer [--socket PATH] <pane-id> <request-id> <answers | - | --skip> \
                     | delegate [--socket PATH] \
                     | task-status [--socket PATH] \
                     | task-cancel [--socket PATH]>";
/// How long the daemon may take to answer one request.
const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, PartialEq)]
enum Command {
    Send {
        pane_id: String,
        text: String,
    },
    Pending {
        pane_id: String,
    },
    /// `answers` is `None` to skip.
    Answer {
        pane_id: String,
        request_id: String,
        answers: Option<String>,
    },
    Delegate,
    TaskStatus,
    TaskCancel,
}

/// What `delegate` takes on stdin.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DelegateInput {
    session_id: String,
    task: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    isolation: String,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    env: std::collections::HashMap<String, String>,
}

/// What `task-status` and `task-cancel` take on stdin.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskInput {
    session_id: String,
    task_id: String,
}

/// One entry of `answer`'s JSON list.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Given {
    question_id: String,
    #[serde(default)]
    option_ids: Vec<String>,
    #[serde(default)]
    other_text: String,
}

pub(crate) fn run(arguments: Vec<String>) -> anyhow::Result<()> {
    let (socket, command) = parse(arguments)?;
    match command {
        Command::Send { pane_id, text } => {
            let text = from_stdin(text, "message")?;
            if text.trim().is_empty() {
                bail!("the message is empty");
            }
            send(&socket, &pane_id, text)
        }
        Command::Pending { pane_id } => {
            let mut daemon = Daemon::connect(&socket)?;
            let identity = daemon.chat_pane(&pane_id)?;
            let pending = daemon.open(&pane_id, &identity)?.pending;
            println!("{}", pending.as_ref().map_or(Value::Null, describe));
            Ok(())
        }
        Command::Answer {
            pane_id,
            request_id,
            answers,
        } => {
            let answers = answers
                .map(|answers| from_stdin(answers, "answers"))
                .transpose()?;
            answer(&socket, &pane_id, &request_id, answers)
        }
        Command::Delegate => {
            let mut input = String::new();
            std::io::stdin()
                .read_to_string(&mut input)
                .context("read the delegate request from stdin")?;
            let given: DelegateInput = serde_json::from_str(&input)
                .context("the delegate request is not a JSON object")?;
            delegate(&socket, given)
        }
        Command::TaskStatus => task(&socket, TaskVerb::Status),
        Command::TaskCancel => task(&socket, TaskVerb::Cancel),
    }
}

enum TaskVerb {
    Status,
    Cancel,
}

fn delegate(socket: &std::path::Path, given: DelegateInput) -> anyhow::Result<()> {
    let mut daemon = Daemon::connect(socket)?;
    let options = (!given.model.is_empty()).then(|| v1::ChatOptions {
        model: given.model,
        ..Default::default()
    });
    let response = daemon.chat_response(v1::ChatRequest {
        action: v1::ChatAction::Delegate.into(),
        native_session_id: given.session_id,
        adapter_id: "opencode".to_owned(),
        text: given.task,
        title: given.title,
        options,
        isolation: given.isolation,
        target_adapter: given.provider,
        env: given.env,
        ..Default::default()
    })?;
    println!(
        "{}",
        json!({
            "taskId": response.task_id,
            "childPaneId": response.child_pane_id,
            "status": response.status,
            "worktree": response.worktree,
            "branch": response.branch,
        })
    );
    Ok(())
}

fn task(socket: &std::path::Path, verb: TaskVerb) -> anyhow::Result<()> {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .context("read the task request from stdin")?;
    let given: TaskInput =
        serde_json::from_str(&input).context("the task request is not a JSON object")?;
    let mut daemon = Daemon::connect(socket)?;
    let action = match verb {
        TaskVerb::Status => v1::ChatAction::TaskStatus,
        TaskVerb::Cancel => v1::ChatAction::TaskCancel,
    };
    let response = daemon.chat_response(v1::ChatRequest {
        action: action.into(),
        native_session_id: given.session_id,
        adapter_id: "opencode".to_owned(),
        task_id: given.task_id,
        ..Default::default()
    })?;
    println!(
        "{}",
        json!({
            "taskId": response.task_id,
            "childPaneId": response.child_pane_id,
            "status": response.status,
            "summary": response.summary,
            "worktree": response.worktree,
            "branch": response.branch,
        })
    );
    Ok(())
}

fn from_stdin(value: String, what: &str) -> anyhow::Result<String> {
    if value != "-" {
        return Ok(value);
    }
    let mut read = String::new();
    std::io::stdin()
        .read_to_string(&mut read)
        .with_context(|| format!("read the {what} from stdin"))?;
    Ok(read)
}

/// The socket and the command. A message or the answers are `-` to read them
/// from stdin.
fn parse(arguments: Vec<String>) -> anyhow::Result<(PathBuf, Command)> {
    let mut rest = arguments.into_iter();
    let verb = rest.next().unwrap_or_default();
    let mut socket = paths::default_socket_path();
    let mut positional = Vec::new();
    while let Some(argument) = rest.next() {
        match argument.as_str() {
            "--socket" => socket = PathBuf::from(rest.next().context(USAGE)?),
            _ => positional.push(argument),
        }
    }
    let command = match (verb.as_str(), <[String]>::as_ref(&positional)) {
        ("send", [pane_id, text]) => Command::Send {
            pane_id: pane_id.clone(),
            text: text.clone(),
        },
        ("pending", [pane_id]) => Command::Pending {
            pane_id: pane_id.clone(),
        },
        ("answer", [pane_id, request_id, answers]) => Command::Answer {
            pane_id: pane_id.clone(),
            request_id: request_id.clone(),
            answers: (answers != "--skip").then(|| answers.clone()),
        },
        ("delegate", []) => Command::Delegate,
        ("task-status", []) => Command::TaskStatus,
        ("task-cancel", []) => Command::TaskCancel,
        _ => bail!(USAGE),
    };
    Ok((socket, command))
}

fn send(socket: &std::path::Path, pane_id: &str, text: String) -> anyhow::Result<()> {
    let mut daemon = Daemon::connect(socket)?;
    let identity = daemon.chat_pane(pane_id)?;
    // A message sent while the agent waits on the user is read only once that
    // is answered. Not knowing is no reason to hold the message back.
    if let Ok(v1::ChatState {
        pending: Some(pending),
        ..
    }) = daemon.open(pane_id, &identity)
    {
        let kind = match pending.kind() {
            v1::ChatRequestKind::Question => "question",
            _ => "permission request",
        };
        eprintln!(
            "The agent is waiting on a {kind} (request {}), so it reads this message only \
             after that is answered. See `muxflow-host chat pending {pane_id}`.",
            pending.request_id
        );
    }
    daemon.chat(v1::ChatRequest {
        action: v1::ChatAction::Send.into(),
        pane_id: pane_id.to_owned(),
        expected_server_identity: identity,
        text,
        ..Default::default()
    })
}

fn answer(
    socket: &std::path::Path,
    pane_id: &str,
    request_id: &str,
    answers: Option<String>,
) -> anyhow::Result<()> {
    let mut daemon = Daemon::connect(socket)?;
    let identity = daemon.chat_pane(pane_id)?;
    let pending = daemon
        .open(pane_id, &identity)?
        .pending
        .filter(|pending| pending.request_id == request_id)
        .with_context(|| {
            format!(
                "the agent is not waiting on request {request_id}; see `muxflow-host chat \
                 pending {pane_id}`"
            )
        })?;
    let answer = match answers {
        None => v1::ChatAnswer {
            skipped: true,
            ..Default::default()
        },
        Some(answers) => v1::ChatAnswer {
            answers: checked(&pending, &answers)?,
            ..Default::default()
        },
    };
    daemon.chat(v1::ChatRequest {
        action: v1::ChatAction::Answer.into(),
        pane_id: pane_id.to_owned(),
        expected_server_identity: identity,
        request_id: request_id.to_owned(),
        answer: Some(answer),
        ..Default::default()
    })
}

/// The answers to `pending`, one for each of its questions, as its answer
/// card would give them. An agent drops what it cannot match and takes a
/// missing answer as none, so a mistake would otherwise go through silently.
fn checked(
    pending: &v1::ChatPendingRequest,
    answers: &str,
) -> anyhow::Result<Vec<v1::ChatQuestionAnswer>> {
    if pending.kind() != v1::ChatRequestKind::Question {
        bail!(
            "request {} asks for permission; --skip denies it",
            pending.request_id
        );
    }
    let given: Vec<Given> = serde_json::from_str(answers).context(
        "the answers are not a JSON list of {\"question_id\", \"option_ids\", \"other_text\"}",
    )?;
    if let Some(missing) = pending
        .questions
        .iter()
        .find(|question| !given.iter().any(|given| given.question_id == question.id))
    {
        bail!(
            "question {} has no answer; answer every question, or --skip them all",
            missing.id
        );
    }
    if let Some((_, twice)) = given.iter().enumerate().find(|(index, answer)| {
        given[..*index]
            .iter()
            .any(|earlier| earlier.question_id == answer.question_id)
    }) {
        bail!("question {} is answered twice", twice.question_id);
    }
    given
        .into_iter()
        .map(|given| {
            let question = pending
                .questions
                .iter()
                .find(|question| question.id == given.question_id)
                .with_context(|| format!("there is no question {}", given.question_id))?;
            let typed = !given.other_text.trim().is_empty();
            if typed && !question.allow_other {
                bail!("question {} takes only its options", question.id);
            }
            if typed && !given.option_ids.is_empty() && !question.multi_select {
                bail!("question {} takes an option or text, not both", question.id);
            }
            if let Some(unknown) = given
                .option_ids
                .iter()
                .find(|id| !question.options.iter().any(|option| option.id == **id))
            {
                bail!("question {} has no option {unknown}", question.id);
            }
            if given.option_ids.len() > 1 && !question.multi_select {
                bail!("question {} takes one option", question.id);
            }
            if given.option_ids.is_empty() && !typed {
                bail!("question {} has no option or text", question.id);
            }
            Ok(v1::ChatQuestionAnswer {
                question_id: given.question_id,
                option_ids: given.option_ids,
                other_text: given.other_text,
            })
        })
        .collect()
}

/// What `pending` prints for a request.
fn describe(pending: &v1::ChatPendingRequest) -> Value {
    if pending.kind() != v1::ChatRequestKind::Question {
        return json!({
            "request_id": pending.request_id,
            "kind": "permission",
            "title": pending.title,
            "detail": pending.detail,
        });
    }
    let questions: Vec<Value> = pending
        .questions
        .iter()
        .map(|question| {
            let options: Vec<Value> = question
                .options
                .iter()
                .map(|option| {
                    json!({
                        "id": option.id,
                        "label": option.label,
                        "description": option.description,
                    })
                })
                .collect();
            json!({
                "id": question.id,
                "header": question.header,
                "prompt": question.prompt,
                "multi_select": question.multi_select,
                "allow_other": question.allow_other,
                "options": options,
            })
        })
        .collect();
    json!({
        "request_id": pending.request_id,
        "kind": "question",
        "questions": questions,
    })
}

/// A connection to the daemon.
pub(crate) struct Daemon {
    writer: UnixStream,
    reader: BufReader<UnixStream>,
    next_request_id: u64,
    /// The state in the last chat snapshot that came, which is how OPEN
    /// answers.
    opened: Option<v1::ChatState>,
}

impl Daemon {
    pub(crate) fn connect(socket: &std::path::Path) -> anyhow::Result<Self> {
        let stream = UnixStream::connect(socket).with_context(|| {
            format!(
                "the Muxflow helper is not running at {}; open Muxflow to start it",
                socket.display()
            )
        })?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        let mut writer = stream.try_clone()?;
        let mut reader = BufReader::new(stream);
        write_frame_sync(
            &mut writer,
            &envelope(1, 0, Payload::ClientHello(v1::ClientHello::default())),
        )?;
        let hello = read_frame_sync(&mut reader)?.context("the helper closed the connection")?;
        let Some(Payload::ServerHello(_)) = hello.payload else {
            bail!("the helper refused the connection; is it the same version as this command?");
        };
        Ok(Self {
            writer,
            reader,
            next_request_id: 2,
            opened: None,
        })
    }

    /// The identity of the tmux server `pane_id` is a chat on.
    pub(crate) fn chat_pane(&mut self, pane_id: &str) -> anyhow::Result<String> {
        // A full snapshot tells the daemon which panes this connection has
        // seen, which is how it learns that the pane is a chat and which agent
        // runs it.
        let snapshot = self
            .request(v1::Operation::FullSnapshot, None)?
            .snapshot
            .context("the helper sent no snapshot")?;
        let pane = snapshot
            .panes
            .iter()
            .find(|pane| pane.id == pane_id)
            .with_context(|| format!("no pane {pane_id} on this host's tmux server"))?;
        if pane.chat_adapter_id.is_empty() {
            bail!("{pane_id} is a terminal pane, not a chat; send to it with tmux send-keys");
        }
        Ok(snapshot.server_identity)
    }

    /// The chat's state. This connection follows the chat until it closes.
    /// Until the daemon is connected to the agent, it does not know what the
    /// agent waits on.
    fn open(&mut self, pane_id: &str, identity: &str) -> anyhow::Result<v1::ChatState> {
        self.opened = None;
        self.chat(v1::ChatRequest {
            action: v1::ChatAction::Open.into(),
            pane_id: pane_id.to_owned(),
            expected_server_identity: identity.to_owned(),
            ..Default::default()
        })?;
        let state = self
            .opened
            .take()
            .context("the helper sent no chat snapshot")?;
        match state.connection() {
            v1::ChatConnection::Ready => Ok(state),
            v1::ChatConnection::Connecting => {
                bail!("the chat is still connecting to its agent; try again in a few seconds")
            }
            v1::ChatConnection::Failed => bail!("the chat failed: {}", state.failure),
            _ => bail!("the chat's agent is not running"),
        }
    }

    fn chat(&mut self, chat: v1::ChatRequest) -> anyhow::Result<()> {
        self.request(v1::Operation::Chat, Some(chat)).map(drop)
    }

    /// Sends one chat request and answers its `ChatResponse`.
    pub(crate) fn chat_response(
        &mut self,
        chat: v1::ChatRequest,
    ) -> anyhow::Result<v1::ChatResponse> {
        self.request(v1::Operation::Chat, Some(chat))?
            .chat
            .context("the helper sent no chat response")
    }

    /// Sends one request and waits for its answer, keeping the state of any
    /// chat snapshot on the way and skipping anything else.
    fn request(
        &mut self,
        operation: v1::Operation,
        chat: Option<v1::ChatRequest>,
    ) -> anyhow::Result<v1::Response> {
        let request_id = self.next_request_id;
        self.next_request_id += 1;
        let request = v1::Request {
            operation: operation.into(),
            chat,
            ..Default::default()
        };
        write_frame_sync(
            &mut self.writer,
            &envelope(request_id, 0, Payload::Request(request)),
        )?;
        loop {
            let frame =
                read_frame_sync(&mut self.reader)?.context("the helper closed the connection")?;
            let response = match frame.payload {
                Some(Payload::Event(v1::HostEvent {
                    chat:
                        Some(v1::ChatEvent {
                            change: Some(v1::chat_event::Change::Snapshot(snapshot)),
                            ..
                        }),
                    ..
                })) => {
                    self.opened = snapshot.state;
                    continue;
                }
                Some(Payload::Response(response)) if frame.request_id == request_id => response,
                _ => continue,
            };
            if !response.ok {
                bail!("{} ({})", response.display_message, response.error_code);
            }
            return Ok(response);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|argument| (*argument).to_owned()).collect()
    }

    #[test]
    fn parses_a_pane_and_a_message() {
        let (socket, command) = parse(args(&["send", "%3", "hello there"])).unwrap();
        assert_eq!(socket, paths::default_socket_path());
        assert_eq!(
            command,
            Command::Send {
                pane_id: "%3".into(),
                text: "hello there".into()
            }
        );
    }

    #[test]
    fn takes_a_socket_anywhere() {
        let (socket, command) =
            parse(args(&["send", "%3", "--socket", "/tmp/x.sock", "-"])).unwrap();
        assert_eq!(socket, PathBuf::from("/tmp/x.sock"));
        assert_eq!(
            command,
            Command::Send {
                pane_id: "%3".into(),
                text: "-".into()
            }
        );
    }

    #[test]
    fn parses_pending_and_answer() {
        let (_, command) = parse(args(&["pending", "%3"])).unwrap();
        assert_eq!(
            command,
            Command::Pending {
                pane_id: "%3".into()
            }
        );
        let (_, command) = parse(args(&["answer", "%3", "r1", "--skip"])).unwrap();
        assert_eq!(
            command,
            Command::Answer {
                pane_id: "%3".into(),
                request_id: "r1".into(),
                answers: None
            }
        );
        let (_, command) = parse(args(&["answer", "%3", "r1", "-"])).unwrap();
        assert_eq!(
            command,
            Command::Answer {
                pane_id: "%3".into(),
                request_id: "r1".into(),
                answers: Some("-".into())
            }
        );
    }

    #[test]
    fn refuses_anything_else() {
        for list in [
            &[][..],
            &["post", "%3", "hi"],
            &["send", "%3"],
            &["send", "%3", "hi", "extra"],
            &["send", "%3", "hi", "--socket"],
            &["pending"],
            &["pending", "%3", "extra"],
            &["answer", "%3", "r1"],
            &["answer", "%3", "r1", "--skip", "extra"],
        ] {
            assert!(parse(args(list)).is_err(), "{list:?}");
        }
    }

    fn question() -> v1::ChatPendingRequest {
        let option = |id: &str| v1::ChatOption {
            id: id.into(),
            label: format!("label {id}"),
            description: String::new(),
        };
        v1::ChatPendingRequest {
            request_id: "r1".into(),
            kind: v1::ChatRequestKind::Question.into(),
            title: "Question".into(),
            detail: String::new(),
            questions: vec![
                v1::ChatQuestion {
                    id: "0".into(),
                    header: "Domain".into(),
                    prompt: "Which domain?".into(),
                    options: vec![option("0"), option("1")],
                    multi_select: false,
                    allow_other: true,
                },
                v1::ChatQuestion {
                    id: "1".into(),
                    header: "Assets".into(),
                    prompt: "Which assets?".into(),
                    options: vec![option("0"), option("1")],
                    multi_select: true,
                    allow_other: true,
                },
                // As Codex asks a question that takes no typed answer.
                v1::ChatQuestion {
                    id: "plan".into(),
                    header: "Plan".into(),
                    prompt: "Which plan?".into(),
                    options: vec![option("0"), option("1")],
                    multi_select: false,
                    allow_other: false,
                },
            ],
        }
    }

    #[test]
    fn takes_an_answer_to_every_question() {
        let answers = checked(
            &question(),
            r#"[{"question_id": "0", "other_text": "in my own words"},
                {"question_id": "1", "option_ids": ["0", "1"], "other_text": "and more"},
                {"question_id": "plan", "option_ids": ["1"]}]"#,
        )
        .unwrap();
        assert_eq!(answers.len(), 3);
        assert!(answers[0].option_ids.is_empty());
        assert_eq!(answers[1].option_ids, ["0", "1"]);
        assert_eq!(answers[1].other_text, "and more");
        assert_eq!(answers[2].question_id, "plan");
    }

    #[test]
    fn refuses_answers_an_agent_would_drop() {
        // Each is the answers above with one thing wrong.
        let rest = r#"{"question_id": "1", "option_ids": ["0"]},
                      {"question_id": "plan", "option_ids": ["0"]}"#;
        for first in [
            r#"{"question_id": "7", "other_text": "x"}"#,
            r#"{"question_id": "0", "option_ids": ["9"]}"#,
            r#"{"question_id": "0", "option_ids": ["0", "1"]}"#,
            r#"{"question_id": "0", "option_ids": ["0"], "other_text": "and"}"#,
            r#"{"question_id": "0", "other_text": "  "}"#,
            r#"{"question_id": "0", "option": "0"}"#,
            // Question 0 answered twice.
            r#"{"question_id": "0", "option_ids": ["0"]}, {"question_id": "0", "option_ids": ["1"]}"#,
        ] {
            let answers = format!("[{first}, {rest}]");
            assert!(checked(&question(), &answers).is_err(), "{answers}");
        }
        for answers in [
            "not json",
            "[]",
            // A question left out.
            r#"[{"question_id": "0", "option_ids": ["0"]},
                {"question_id": "1", "option_ids": ["0"]}]"#,
            // Text for a question that takes only its options.
            r#"[{"question_id": "0", "option_ids": ["0"]},
                {"question_id": "1", "option_ids": ["0"]},
                {"question_id": "plan", "other_text": "neither"}]"#,
        ] {
            assert!(checked(&question(), answers).is_err(), "{answers}");
        }
    }

    #[test]
    fn answers_no_permission_request() {
        let permission = v1::ChatPendingRequest {
            request_id: "r2".into(),
            kind: v1::ChatRequestKind::Permission.into(),
            title: "Bash".into(),
            detail: "rm -rf build".into(),
            questions: Vec::new(),
        };
        let error = checked(
            &permission,
            r#"[{"question_id": "0", "other_text": "yes"}]"#,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("--skip denies it"), "{error}");
        assert_eq!(
            describe(&permission),
            json!({"request_id": "r2", "kind": "permission", "title": "Bash", "detail": "rm -rf build"})
        );
    }

    #[test]
    fn describes_a_question_with_its_ids() {
        let described = describe(&question());
        assert_eq!(described["request_id"], "r1");
        assert_eq!(described["kind"], "question");
        assert_eq!(described["questions"][1]["multi_select"], true);
        assert_eq!(described["questions"][2]["allow_other"], false);
        assert_eq!(described["questions"][0]["options"][1]["id"], "1");
        assert_eq!(described["questions"][0]["options"][1]["label"], "label 1");
    }
}
