use std::path::Path;

use serde_json::{Value, json};

use super::super::tests::replay::{Replay, Wire};
use super::*;

impl Wire for OpenCode {
    fn asked(written: &Value) -> Option<(String, Value)> {
        let method = written["method"].as_str()?;
        Some((method.to_owned(), written.get("id")?.clone()))
    }

    fn answers(inbound: &mut Value) -> Option<&mut Value> {
        if inbound.get("method").is_some() {
            return None;
        }
        inbound.get_mut("id")
    }
}

fn strings(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}

fn launch(words: &[&str]) -> Option<Launch> {
    OpenCodeProvider.launch(&strings(words), None)
}

fn tag(session: &str, launch: Launch) -> Tag {
    Tag {
        adapter: ADAPTER_ID.into(),
        session: session.into(),
        cwd: "/work".into(),
        launch,
        ..Default::default()
    }
}

fn replay() -> Replay<OpenCode> {
    Replay::new(OpenCode::default(), OpenCodeProvider.capabilities())
}

// --- the wire, as `opencode acp` 2.4.4 actually wrote it ---------------------
//
// The shapes below are taken from a live 2.4.4 session, trimmed to what each
// test turns on: the real message ids, the real `tool_call` /
// `tool_call_update` pair with output under `content[0].content.text`, the real
// `session/request_permission` and `session/set_config_option`, and the real
// `session/load` replay that re-tells the conversation before its answer. The
// one place no live capture was available, the elicitation's form schema, is
// built to ACP's elicitation spec and named as such where it is used.

/// A `session/new` or `session/load` answer: the session and its real
/// `configOptions`, a `model` and a `mode` select. There is no permission or
/// speed option, which is why the dialect sets `permission: false`.
fn config_options(current: &str) -> Value {
    json!([
        {
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": current,
            "options": [
                {"value": "opencode/flint-v1.1-free", "name": "OpenCode / Flint 1.1 Free"},
                {"value": "archpro/Qwen3.8-Flash-Next", "name": "archpro / Qwen3.8 Flash Next"}
            ]
        },
        {
            "id": "mode",
            "name": "Session Mode",
            "category": "mode",
            "type": "select",
            "currentValue": "build",
            "options": [
                {"value": "build", "name": "Build"},
                {"value": "plan", "name": "Plan"}
            ]
        }
    ])
}

/// One of the agent's text chunks. A live assistant message shares one
/// `messageId`; its reasoning runs under a `<id>:reasoning:<n>` id.
fn chunk(update: &str, message_id: &str, text: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "ses_t",
            "update": {
                "sessionUpdate": update,
                "messageId": message_id,
                "content": {"type": "text", "text": text}
            }
        }
    })
}

fn update(body: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {"sessionId": "ses_t", "update": body}
    })
}

/// The handshake a fresh pane runs: connect, answer `initialize`, then answer
/// the `session/new` that opens a fresh conversation on `current`.
fn open(replay: &mut Replay<OpenCode>, session: &str, current: &str) {
    replay.agent(&json!({"jsonrpc": "2.0", "id": "@initialize", "result": {}}).to_string());
    replay.agent(
        &json!({
            "jsonrpc": "2.0",
            "id": "@session/new",
            "result": {"sessionId": session, "configOptions": config_options(current)}
        })
        .to_string(),
    );
}

/// Connects to a fresh session and drives one turn to a plain answer.
fn open_bare(replay: &mut Replay<OpenCode>) {
    replay.connect(&tag("", launch(&[]).expect("a bare opencode is a chat")));
    open(replay, "ses_t", "opencode/flint-v1.1-free");
}

/// The lifecycle hook names reported so far, in order: the one thread the
/// agents sidebar and History hear.
fn reported(replay: &Replay<OpenCode>) -> Vec<&str> {
    replay
        .reports
        .iter()
        .map(|report| report["hook_event_name"].as_str().expect("a hook name"))
        .collect()
}

// --- the command line -------------------------------------------------------

#[test]
fn a_terminal_start_is_read_into_what_its_chat_starts_with() {
    let bare = launch(&[]).expect("a bare opencode is a chat");
    assert_eq!(bare.resume, Resume::Fresh);
    assert_eq!(
        launch(&["--session", "ses_1"])
            .expect("a session is resumed")
            .resume,
        Resume::Session {
            id: "ses_1".to_owned(),
            fork: false,
        }
    );
    assert_eq!(
        launch(&["--continue"]).expect("the newest is").resume,
        Resume::Latest
    );
    assert_eq!(
        launch(&["--model", "x"]).expect("a model is kept").model,
        "x"
    );
    // A server, a subcommand, help, or a directory of the terminal's own:
    // not a chat. `--help` and `--version` are the terminal's, not the
    // chat's: reading them as a launch would turn `opencode --help` into a
    // conversation that never was.
    for words in [
        &["acp"][..],
        &["serve"],
        &["auth", "login"],
        &["--bogus"],
        &["--help"],
        &["--version"],
        &["/work"],
    ] {
        assert!(launch(words).is_none(), "{words:?} stays a terminal");
    }
}

#[test]
fn a_terminal_resume_offers_no_model_flag() {
    // The TUI takes no `--model` (its help lists none): a resume that
    // carries one is rejected, and the program prints its help instead of
    // starting. The model rides in the session, not the command line.
    let options = v1::ChatOptions {
        model: "opencode/flint-v1.1-free".to_owned(),
        ..Default::default()
    };
    assert!(OpenCodeProvider.terminal_options(&options).is_empty());
}

#[test]
fn the_pane_runs_opencode_acp_on_its_own_stdin_and_stdout() {
    let launch = Launch {
        program: vec!["opencode".to_owned()],
        ..Default::default()
    };
    let command = OpenCodeProvider
        .pane_command(&launch, Path::new("/run/muxflow/host.sock"))
        .expect("the pane has a command");
    assert!(command.piped);
    assert_eq!(command.argv, vec!["opencode".to_owned(), "acp".to_owned()]);
    assert_eq!(command.session, "");
}

// --- a turn -----------------------------------------------------------------

#[test]
fn a_turn_says_what_it_said_in_one_answer() {
    let mut replay = replay();
    open_bare(&mut replay);

    replay.send("u1", "What is 2+2?");
    assert_eq!(
        replay.last_asked("session/prompt")["params"]["prompt"][0]["text"],
        "What is 2+2?"
    );
    // The answer arrives in chunks that share one messageId: one item, not a
    // new bubble per chunk.
    replay.agent(&chunk("agent_message_chunk", "msg_a", "Two plus two").to_string());
    replay.agent(&chunk("agent_message_chunk", "msg_a", " is 4.").to_string());
    replay.agent(
        &json!({"jsonrpc": "2.0", "method": "session/update",
                "params": {"sessionId": "ses_t", "update": {"sessionUpdate": "usage_update",
                "used": 9656, "size": 262144}}})
        .to_string(),
    );
    replay.agent(
        &json!({"jsonrpc": "2.0", "id": "@session/prompt",
                "result": {"stopReason": "end_turn", "usage": {"totalTokens": 9656}}})
        .to_string(),
    );

    replay.client.assert_answered("u1", "What is 2+2?", "4");
}

#[test]
fn a_thought_is_its_own_row_apart_from_the_answer() {
    let mut replay = replay();
    open_bare(&mut replay);

    replay.send("u1", "Think then answer");
    // The reasoning runs under a `:reasoning:` id, apart from the assistant's.
    replay.agent(
        &chunk(
            "agent_thought_chunk",
            "msg_a:reasoning:0",
            "The user wants me to think.",
        )
        .to_string(),
    );
    replay.agent(&chunk("agent_message_chunk", "msg_a", "Done.").to_string());
    replay.agent(
        &json!({"jsonrpc": "2.0", "id": "@session/prompt", "result": {"stopReason": "end_turn"}})
            .to_string(),
    );

    let thought = replay
        .client
        .item("msg_a:reasoning:0")
        .expect("the reasoning is its own item");
    assert_eq!(thought.kind, i32::from(Kind::Reasoning));
    let answer = replay.client.item("msg_a").expect("the answer");
    assert_eq!(answer.kind, i32::from(Kind::Assistant));
    assert_ne!(thought.id, answer.id);
}

#[test]
fn a_command_runs_and_shows_what_it_returned() {
    let mut replay = replay();
    open_bare(&mut replay);

    replay.send("u1", "Run echo hello-muxflow");
    // The `tool_call` names only the tool and its folder; the command line and
    // its output arrive later, on the `tool_call_update`s.
    replay.agent(
        &update(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call_1",
            "name": "shell",
            "title": "shell",
            "kind": "execute",
            "status": "pending",
            "locations": [{"path": "/work"}],
            "rawInput": {"cwd": "/work"}
        }))
        .to_string(),
    );
    replay.agent(
        &update(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call_1",
            "status": "in_progress",
            "kind": "execute",
            "title": "echo hello-muxflow",
            "rawInput": {"command": "echo hello-muxflow"}
        }))
        .to_string(),
    );
    replay.agent(
        &update(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call_1",
            "status": "completed",
            "content": [{"type": "content", "content": {"type": "text", "text": "hello-muxflow\n"}}],
            "rawOutput": {"metadata": {"status": "completed", "exit": 0}}
        }))
        .to_string(),
    );
    replay.agent(
        &json!({"jsonrpc": "2.0", "id": "@session/prompt", "result": {"stopReason": "end_turn"}})
            .to_string(),
    );

    replay.client.assert_ran("u1", "echo hello-muxflow");
    let ran = replay.client.item("call_1").expect("the tool row");
    let tool = ran.tool.as_ref().expect("a tool row");
    // Output is read from `content[0].content.text`, not one level higher.
    assert!(tool.output_preview.contains("hello-muxflow"));
}

#[test]
fn a_failed_call_shows_why_under_its_own_word() {
    let mut replay = replay();
    open_bare(&mut replay);

    replay.send("u1", "Run the thing");
    replay.agent(
        &update(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call_1",
            "name": "shell",
            "title": "shell",
            "kind": "execute",
            "status": "pending",
            "rawInput": {"command": "the-thing"}
        }))
        .to_string(),
    );
    // A failed call's reason sits under `rawOutput.error`, where its
    // `content` can be bare.
    replay.agent(
        &update(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call_1",
            "status": "failed",
            "rawOutput": {"error": "The user dismissed this question"}
        }))
        .to_string(),
    );

    let row = replay.client.item("call_1").expect("the tool row");
    let tool = row.tool.as_ref().expect("a tool row");
    assert_eq!(tool.status, i32::from(Status::Failed));
    assert_eq!(tool.output_preview, "The user dismissed this question");
}

#[test]
fn a_stopped_turn_leaves_what_it_said() {
    let mut replay = replay();
    open_bare(&mut replay);

    replay.send("u1", "Count slowly");
    replay.agent(&chunk("agent_message_chunk", "msg_a", "1\n").to_string());
    replay.agent(&chunk("agent_message_chunk", "msg_a", "2\n").to_string());
    replay.agent(&chunk("agent_message_chunk", "msg_a", "3\n").to_string());
    replay
        .command(SessionCommand::Interrupt)
        .expect("a turn runs to stop");
    assert!(
        replay
            .written
            .iter()
            .any(|w| w["method"] == "session/cancel"),
        "the running turn is cancelled"
    );
    replay.agent(
        &json!({"jsonrpc": "2.0", "id": "@session/prompt", "result": {"stopReason": "cancelled"}})
            .to_string(),
    );

    replay.client.assert_stopped("u1");
}

// --- what the agent asks back -----------------------------------------------

#[test]
fn a_permission_card_blocks_the_turn_and_names_the_command() {
    let mut replay = replay();
    open_bare(&mut replay);

    replay.send("u1", "Run echo hello-muxflow");
    replay.agent(
        &json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "session/request_permission",
            "params": {
                "sessionId": "ses_t",
                "toolCall": {
                    "toolCallId": "call_1",
                    "name": "shell",
                    "title": "echo hello-muxflow",
                    "kind": "execute",
                    "status": "pending",
                    "rawInput": {"command": "echo hello-muxflow", "cwd": "/work"}
                },
                "options": [
                    {"optionId": "once", "kind": "allow_once", "name": "Allow once"},
                    {"optionId": "always", "kind": "allow_always", "name": "Always allow"},
                    {"optionId": "reject", "kind": "reject_once", "name": "Reject"}
                ]
            }
        })
        .to_string(),
    );

    let answer = replay.client.assert_asks_leave("echo hello-muxflow");
    // Blocked reaches the agents sidebar through a hook name the adapter maps:
    // `PermissionRequest`, which reads as Blocked. A `PreToolUse` name would
    // land as Unknown and the card would never show there.
    assert!(
        replay
            .reports
            .iter()
            .any(|report| report["hook_event_name"] == "PermissionRequest"),
        "{:?}",
        replay.reports
    );

    replay.command(answer).expect("leave is granted");
    replay.agent(
        &json!({"jsonrpc": "2.0", "id": "@session/prompt", "result": {"stopReason": "end_turn"}})
            .to_string(),
    );
    replay.client.assert_settled();
    // The whole arc is heard, not just the card: the session opening, the
    // prompt, the card, the work going on once it was granted, and the
    // turn's end. Reporting only the card left the record without a turn
    // state and History without its stop.
    assert_eq!(
        reported(&replay),
        [
            "SessionStart",
            "UserPromptSubmit",
            "PermissionRequest",
            "PostToolUse",
            "Stop"
        ]
    );
}

#[test]
fn a_withdrawn_permission_takes_the_card_back() {
    let mut replay = replay();
    open_bare(&mut replay);

    replay.send("u1", "Run sleep 30; echo late");
    replay.agent(
        &json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "session/request_permission",
            "params": {
                "sessionId": "ses_t",
                "toolCall": {
                    "toolCallId": "call_1",
                    "name": "shell",
                    "title": "sleep 30; echo late",
                    "kind": "execute",
                    "status": "pending",
                    "rawInput": {"command": "sleep 30; echo late"}
                },
                "options": [{"optionId": "once", "kind": "allow_once", "name": "Allow once"}]
            }
        })
        .to_string(),
    );
    assert_eq!(replay.client.state.turn, i32::from(Turn::Waiting));
    assert!(replay.client.state.pending.is_some());

    // The server withdrew the request it had put to the user, naming the
    // request by its own id: the card is no longer the agent's to wait on.
    replay.agent(
        &json!({"jsonrpc": "2.0", "method": "$/cancel_request",
                "params": {"requestId": 0}})
        .to_string(),
    );
    assert!(
        replay.client.state.pending.is_none(),
        "the card is taken back"
    );
    // The turn was running and still is: withdrawing a card does not end it.
    assert_eq!(replay.client.state.turn, i32::from(Turn::Working));
}

#[test]
fn an_interrupt_answers_the_card_and_clears_it() {
    let mut replay = replay();
    open_bare(&mut replay);

    replay.send("u1", "Run sleep 30");
    replay.agent(
        &json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "session/request_permission",
            "params": {
                "sessionId": "ses_t",
                "toolCall": {
                    "toolCallId": "call_1",
                    "name": "shell",
                    "title": "sleep 30",
                    "kind": "execute",
                    "status": "pending",
                    "rawInput": {"command": "sleep 30"}
                },
                "options": [{"optionId": "once", "kind": "allow_once", "name": "Allow once"}]
            }
        })
        .to_string(),
    );
    assert!(replay.client.state.pending.is_some());

    replay
        .command(SessionCommand::Interrupt)
        .expect("the running turn is stopped");
    // ACP: the cancel answers the request the agent still waits on with a
    // cancelled outcome, and the card goes with it. No answer is left to
    // send against a request that is already dead.
    assert!(
        replay
            .written
            .iter()
            .any(|written| written["id"] == json!(0)
                && written["result"]["outcome"]["outcome"] == "cancelled"),
        "{:?}",
        replay.written
    );
    assert!(replay.client.state.pending.is_none());

    // The agent concedes the cancel: the turn ends interrupted.
    replay.agent(
        &json!({"jsonrpc": "2.0", "id": "@session/prompt", "result": {"stopReason": "cancelled"}})
            .to_string(),
    );
    replay.client.assert_settled();
    assert!(replay.client.state.pending.is_none());
}

#[test]
fn a_turn_that_ends_takes_its_card_with_it() {
    let mut replay = replay();
    open_bare(&mut replay);

    replay.send("u1", "Run sleep 30");
    replay.agent(
        &json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "session/request_permission",
            "params": {
                "sessionId": "ses_t",
                "toolCall": {
                    "toolCallId": "call_1",
                    "name": "shell",
                    "title": "sleep 30",
                    "kind": "execute",
                    "status": "pending",
                    "rawInput": {"command": "sleep 30"}
                },
                "options": [{"optionId": "once", "kind": "allow_once", "name": "Allow once"}]
            }
        })
        .to_string(),
    );

    // The turn ends without the agent withdrawing its request: the card
    // still goes, rather than outliving the turn it belongs to.
    replay.agent(
        &json!({"jsonrpc": "2.0", "id": "@session/prompt", "result": {"stopReason": "end_turn"}})
            .to_string(),
    );
    replay.client.assert_settled();
    assert!(replay.client.state.pending.is_none());
}

#[test]
fn a_plain_turn_reports_the_lifecycle_the_sidebar_hears() {
    let mut replay = replay();
    open_bare(&mut replay);
    // The session opening is reported with the id History lists agents by:
    // without a report carrying it, the record has no native session and
    // History never lists the conversation.
    assert_eq!(reported(&replay), ["SessionStart"]);
    assert_eq!(replay.reports[0]["session_id"], "ses_t");

    replay.send("u1", "What are teas, if not leaves?");
    assert_eq!(reported(&replay), ["SessionStart", "UserPromptSubmit"]);

    replay.agent(
        &json!({"jsonrpc": "2.0", "id": "@session/prompt", "result": {"stopReason": "end_turn"}})
            .to_string(),
    );
    replay.client.assert_settled();
    // The turn's end closes the record, and a second turn opens new edges.
    assert_eq!(
        reported(&replay),
        ["SessionStart", "UserPromptSubmit", "Stop"]
    );

    replay.send("u2", "And coffee?");
    replay.agent(
        &json!({"jsonrpc": "2.0", "id": "@session/prompt", "result": {"stopReason": "end_turn"}})
            .to_string(),
    );
    replay.client.assert_settled();
    assert_eq!(
        reported(&replay),
        [
            "SessionStart",
            "UserPromptSubmit",
            "Stop",
            "UserPromptSubmit",
            "Stop"
        ]
    );
}

#[test]
fn an_empty_message_is_refused_as_invalid() {
    let mut replay = replay();
    open_bare(&mut replay);
    let error = replay
        .command(SessionCommand::Send {
            text: String::new(),
            item_id: "u1".to_owned(),
            attachments: Vec::new(),
        })
        .expect_err("an empty message is refused");
    assert_eq!(error.code, "chat_invalid_request");
}

#[test]
fn a_question_is_answered_from_its_schema() {
    let mut replay = replay();
    open_bare(&mut replay);

    replay.send("u1", "Pick a color");
    // Spec-derived: built to ACP's elicitation form schema. A `<key>_custom`
    // sibling is the free-text escape the agent left beside `<key>`.
    replay.agent(
        &json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "elicitation/create",
            "params": {
                "sessionId": "ses_t",
                "message": "Pick a color",
                "requestedSchema": {
                    "type": "object",
                    "properties": {
                        "color": {
                            "type": "string",
                            "description": "Which color?",
                            "enum": ["red", "blue", "green"]
                        },
                        "color_custom": {"type": "string", "description": "Another color"}
                    },
                    "required": ["color"]
                }
            }
        })
        .to_string(),
    );

    let pending = replay.client.state.pending.clone().expect("a question");
    let [question] = pending.questions.as_slice() else {
        panic!("one question, not {}", pending.questions.len());
    };
    // The `<key>_custom` sibling is read as `allow_other`, not a second question.
    assert_eq!(question.id, "color");
    assert_eq!(question.prompt, "Which color?");
    assert!(question.allow_other);
    let labels: Vec<&str> = question.options.iter().map(|o| o.label.as_str()).collect();
    assert_eq!(labels, vec!["red", "blue", "green"]);

    let answer = replay.client.assert_asks("blue");
    replay.command(answer).expect("the color is answered");

    let reply = replay
        .written
        .iter()
        .rev()
        .find(|w| w["result"]["action"] == "accept")
        .expect("the answer was sent back");
    assert_eq!(reply["result"]["content"]["color"], "blue");
}

#[test]
fn a_typed_answer_goes_to_the_custom_field() {
    let mut replay = replay();
    open_bare(&mut replay);

    replay.send("u1", "Pick a color");
    replay.agent(
        &json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "elicitation/create",
            "params": {
                "sessionId": "ses_t",
                "message": "Pick a color",
                "requestedSchema": {
                    "type": "object",
                    "properties": {
                        "color": {
                            "type": "string",
                            "description": "Which color?",
                            "enum": ["red", "blue", "green"]
                        },
                        "color_custom": {"type": "string", "description": "Another color"}
                    },
                    "required": ["color"]
                }
            }
        })
        .to_string(),
    );
    let pending = replay.client.state.pending.clone().expect("a question");
    let command = SessionCommand::Answer {
        request_id: pending.request_id,
        answer: v1::ChatAnswer {
            answers: vec![v1::ChatQuestionAnswer {
                question_id: "color".to_owned(),
                option_ids: Vec::new(),
                other_text: "violet".to_owned(),
            }],
            ..Default::default()
        },
    };
    replay
        .command(command)
        .expect("the typed color is answered");

    let reply = replay
        .written
        .iter()
        .rev()
        .find(|w| w["result"]["action"] == "accept")
        .expect("the answer was sent back");
    // A typed answer is encoded under the `<question_id>_custom` sibling, and
    // the choice key is left out rather than set to a phantom value.
    assert_eq!(reply["result"]["content"]["color_custom"], "violet");
    assert!(reply["result"]["content"].get("color").is_none());
}

// --- the model --------------------------------------------------------------

#[test]
fn a_launch_model_is_applied_after_the_session_opens() {
    let mut replay = replay();
    // A `--model` on a fresh launch: `session/new` opens on the agent's default,
    // so the chosen model has to be set right after.
    replay.connect(&tag(
        "",
        launch(&["--model", "archpro/Qwen3.8-Flash-Next"]).expect("a model is kept"),
    ));
    open(&mut replay, "ses_t", "opencode/flint-v1.1-free");

    let set = replay.last_asked("session/set_config_option");
    assert_eq!(set["params"]["configId"], "model");
    assert_eq!(set["params"]["value"], "archpro/Qwen3.8-Flash-Next");

    // The session's own word settles the optimistic change.
    replay.agent(
        &json!({
            "jsonrpc": "2.0",
            "id": "@session/set_config_option",
            "result": {"configOptions": config_options("archpro/Qwen3.8-Flash-Next")}
        })
        .to_string(),
    );
    let options = replay.client.state.options.clone().expect("options");
    assert_eq!(options.model, "archpro/Qwen3.8-Flash-Next");
}

#[test]
fn a_refused_model_set_is_rolled_back() {
    let mut replay = replay();
    open_bare(&mut replay);
    assert_eq!(
        replay.client.state.options.clone().expect("options").model,
        "opencode/flint-v1.1-free"
    );

    // The user picks the other listed model: the chat shows it at once.
    replay
        .command(SessionCommand::SetOptions(v1::ChatOptions {
            model: "archpro/Qwen3.8-Flash-Next".to_owned(),
            ..Default::default()
        }))
        .expect("a model is set");
    assert_eq!(
        replay.client.state.options.clone().expect("options").model,
        "archpro/Qwen3.8-Flash-Next"
    );
    replay.last_asked("session/set_config_option");

    // The session refuses it: the chat stops showing a model it does not have.
    replay.agent(
        &json!({"jsonrpc": "2.0", "id": "@session/set_config_option",
                "error": {"code": -32000, "message": "that model is not available"}})
        .to_string(),
    );
    let options = replay.client.state.options.clone().expect("options");
    assert_eq!(options.model, "opencode/flint-v1.1-free");
}

#[test]
fn a_model_list_update_replaces_what_the_chat_offers() {
    let mut replay = replay();
    open_bare(&mut replay);
    assert_eq!(
        replay
            .client
            .catalog
            .models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        ["opencode/flint-v1.1-free", "archpro/Qwen3.8-Flash-Next"]
    );

    // OpenCode rewrites the list on its own: a cold `session/new` names
    // models the warm cache drops. The catalog follows the newest word
    // instead of offering a model the session no longer has.
    replay.agent(
        &update(json!({
            "sessionUpdate": "config_option_update",
            "configOptions": [
                {
                    "id": "model",
                    "name": "Model",
                    "category": "model",
                    "type": "select",
                    "currentValue": "archpro/Qwen3.8-Flash-Next",
                    "options": [
                        {"value": "archpro/Qwen3.8-Flash-Next", "name": "archpro / Qwen3.8 Flash Next"}
                    ]
                }
            ]
        }))
        .to_string(),
    );
    assert_eq!(
        replay
            .client
            .catalog
            .models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        ["archpro/Qwen3.8-Flash-Next"]
    );
    // The shown model moved with the list, and the state is where the chat
    // reads it from.
    assert_eq!(
        replay.client.state.options.clone().expect("options").model,
        "archpro/Qwen3.8-Flash-Next"
    );
}

// --- opening a conversation that already has one ----------------------------

#[test]
fn a_reconnect_on_a_bare_launch_reloads_the_tagged_session() {
    let mut replay = replay();
    // A reconnect arrives on a bare launch carrying the session id the pane
    // tagged when it first opened. That id is what to reload: starting fresh
    // would show an empty conversation over a session that has history.
    replay.connect(&tag(
        "ses_keep",
        launch(&[]).expect("a bare opencode is a chat"),
    ));
    replay.agent(&json!({"jsonrpc": "2.0", "id": "@initialize", "result": {}}).to_string());
    assert_eq!(
        replay.written.last().expect("a request")["method"],
        "session/load",
        "a tagged session is reloaded, not started fresh"
    );

    replay.agent(
        &json!({
            "jsonrpc": "2.0",
            "id": "@session/load",
            "result": {"sessionId": "ses_keep", "configOptions": config_options("opencode/flint-v1.1-free")}
        })
        .to_string(),
    );
    replay.client.assert_settled();
    assert_eq!(replay.client.state.native_session_id, "ses_keep");
}

#[test]
fn a_loaded_session_shows_the_history_it_replays() {
    let mut replay = replay();
    replay.connect(&tag(
        "ses_keep",
        launch(&["--session", "ses_keep"]).expect("the session is named"),
    ));
    replay.agent(&json!({"jsonrpc": "2.0", "id": "@initialize", "result": {}}).to_string());
    assert_eq!(
        replay.written.last().expect("a request")["method"],
        "session/load"
    );

    // `session/load` re-tells the conversation, user messages included, before
    // its answer. A live turn never sends the user's words back.
    replay.agent(&chunk("user_message_chunk", "msg_u", "Run echo hello-muxflow").to_string());
    replay.agent(
        &chunk(
            "agent_thought_chunk",
            "msg_r:reasoning:0",
            "I will run the command.",
        )
        .to_string(),
    );
    replay.agent(
        &update(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call_1",
            "name": "shell",
            "title": "echo hello-muxflow",
            "kind": "execute",
            "status": "pending",
            "rawInput": {"command": "echo hello-muxflow"}
        }))
        .to_string(),
    );
    replay.agent(
        &update(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call_1",
            "status": "completed",
            "content": [{"type": "content", "content": {"type": "text", "text": "hello-muxflow\n"}}]
        }))
        .to_string(),
    );
    replay.agent(&chunk("agent_message_chunk", "msg_a", "Blue").to_string());

    // The replay is the conversation as the session holds it, so it replaces
    // the timeline whole rather than streaming into a partial one.
    replay.agent(
        &json!({
            "jsonrpc": "2.0",
            "id": "@session/load",
            "result": {"sessionId": "ses_keep", "configOptions": config_options("opencode/flint-v1.1-free")}
        })
        .to_string(),
    );
    replay.client.assert_settled();

    assert!(replay.client.snapshots >= 1, "the replay is a snapshot");
    let user = replay.client.item("msg_u").expect("the replayed question");
    assert_eq!(user.kind, i32::from(Kind::User));
    assert_eq!(user.text, "Run echo hello-muxflow");
    let answer = replay.client.item("msg_a").expect("the replayed answer");
    assert_eq!(answer.text, "Blue");
    let tool = replay.client.item("call_1").expect("the replayed tool");
    assert_eq!(
        tool.tool.as_ref().expect("a tool row").status,
        i32::from(Status::Ok)
    );
    // Nothing the replay carried is left streaming or running.
    replay.client.assert_settled();
}

// --- the subagent rows -------------------------------------------------------

#[test]
fn a_child_row_shows_how_its_child_ended() {
    let mut replay = replay();
    open_bare(&mut replay);

    replay.agent(
        &json!({"jsonrpc": "2.0", "method": "opencode/session/child_update",
                "params": {"childSessionId": "child_run", "title": "general",
                           "type": "status", "status": "running"}})
        .to_string(),
    );
    let row = replay.client.item("child_run").expect("the running child");
    assert_eq!(
        row.tool.as_ref().expect("a tool row").status,
        i32::from(Status::Running)
    );

    // A child the interrupt caught did not finish: a row that read as
    // success would claim it did.
    replay.agent(
        &json!({"jsonrpc": "2.0", "method": "opencode/session/child_update",
                "params": {"childSessionId": "child_run", "title": "general",
                           "type": "status", "status": "interrupted"}})
        .to_string(),
    );
    let row = replay.client.item("child_run").expect("the stopped child");
    assert_eq!(
        row.tool.as_ref().expect("a tool row").status,
        i32::from(Status::Failed)
    );

    replay.agent(
        &json!({"jsonrpc": "2.0", "method": "opencode/session/child_update",
                "params": {"childSessionId": "child_done", "title": "general",
                           "type": "status", "status": "completed"}})
        .to_string(),
    );
    let row = replay
        .client
        .item("child_done")
        .expect("the finished child");
    assert_eq!(
        row.tool.as_ref().expect("a tool row").status,
        i32::from(Status::Ok)
    );
}
