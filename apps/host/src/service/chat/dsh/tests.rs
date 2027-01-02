use std::path::Path;

use serde_json::{Value, json};

use crate::service::agents::adapters::MANAGED_VERSION;

use super::super::tests::replay::{Replay, Wire};
use super::*;

const FLASH: &str = r#"["deepseek-official","deepseek-v4-flash"]"#;
const PRO: &str = r#"["deepseek-official","deepseek-v4-pro"]"#;

impl Wire for Dsh {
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
    DshProvider.launch(&strings(words), None)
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

fn tag_with_socket(session: &str, launch: Launch, socket: &Path) -> Tag {
    Tag {
        socket: socket.to_path_buf(),
        ..tag(session, launch)
    }
}

fn replay() -> Replay<Dsh> {
    Replay::new(Dsh::default(), DshProvider.capabilities())
}

/// The real `session/new` config options from dsh 0.4.0-rc.2: a grouped model
/// list and a flat reasoning-effort list.
fn config_options(model: &str, effort: &str) -> Value {
    json!([
        {
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": model,
            "options": [
                {
                    "group": "deepseek-official",
                    "name": "DeepSeek API",
                    "options": [
                        {"value": FLASH, "name": "deepseek-v4-flash"},
                        {"value": PRO, "name": "deepseek-v4-pro"}
                    ]
                }
            ]
        },
        {
            "id": "reasoning_effort",
            "name": "Reasoning effort",
            "category": "thought_level",
            "type": "select",
            "currentValue": effort,
            "options": [
                {"value": "off", "name": "Off"},
                {"value": "low", "name": "Low"},
                {"value": "high", "name": "High"},
                {"value": "max", "name": "Max"}
            ]
        }
    ])
}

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

fn initialize(replay: &mut Replay<Dsh>) {
    replay.agent(
        &json!({
            "jsonrpc": "2.0",
            "id": "@initialize",
            "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": "deepseek-harness-acp", "version": "0.0.1"},
                "agentCapabilities": {
                    "mcpCapabilities": {"http": true},
                    "promptCapabilities": {"image": false, "audio": false, "embeddedContext": false},
                    "sessionCapabilities": {"close": {}, "list": {}, "resume": {}}
                },
                "authMethods": []
            }
        })
        .to_string(),
    );
}

fn open(replay: &mut Replay<Dsh>, session: &str, model: &str, effort: &str) {
    initialize(replay);
    replay.agent(
        &json!({
            "jsonrpc": "2.0",
            "id": "@session/new",
            "result": {"sessionId": session, "configOptions": config_options(model, effort)}
        })
        .to_string(),
    );
}

fn open_bare(replay: &mut Replay<Dsh>) {
    replay.connect(&tag(
        "",
        launch(&["--profile", "acp"]).expect("acp is a chat"),
    ));
    open(replay, "ses_t", FLASH, "high");
}

fn prompts(replay: &Replay<Dsh>) -> Vec<&str> {
    replay
        .written
        .iter()
        .filter(|written| written["method"] == "session/prompt")
        .map(|written| written["params"]["prompt"][0]["text"].as_str().unwrap())
        .collect()
}

// --- the command line -------------------------------------------------------

#[test]
fn a_terminal_start_is_read_into_what_its_chat_starts_with() {
    assert_eq!(
        launch(&["--profile", "acp"]).expect("acp is a chat").resume,
        Resume::Fresh
    );
    assert_eq!(
        launch(&["acp"]).expect("the profile name is a chat").resume,
        Resume::Fresh
    );
    assert_eq!(
        launch(&["--profile=acp"]).expect("attached value").resume,
        Resume::Fresh
    );
    assert_eq!(
        launch(&["--profile", "acp", "--patch", "extra.yml"])
            .expect("a patch is passed through")
            .passthrough,
        ["--patch", "extra.yml"]
    );
    for words in [
        &[][..],
        &["--profile", "web"],
        &["web"],
        &["--profile", "acp", "--help"],
        &["--profile", "acp", "--version"],
        &["--profile", "acp", "--dump-config"],
        &["--profile", "acp", "extra"],
        &["--bogus"],
    ] {
        assert!(launch(words).is_none(), "{words:?} stays a terminal");
    }
}

#[test]
fn the_pane_command_injects_the_managed_plugin() {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("chat").join("pane.sock");
    let launch = Launch {
        program: vec!["dsh".to_owned()],
        ..Default::default()
    };
    let command = DshProvider
        .pane_command(&launch, &socket)
        .expect("the pane has a command");
    assert!(command.piped);
    let patch = command.argv.last().expect("the overlay path");
    assert_eq!(command.argv[command.argv.len() - 2], "--patch");
    let overlay = std::fs::read_to_string(patch).unwrap();
    assert!(overlay.contains("id: muxflow-dsh-agent-status"));
    let plugin_path = directory.path().join("dsh/muxflow-agent-status.mjs");
    assert!(overlay.contains(&plugin_path.to_string_lossy().to_string()));
    let plugin = std::fs::read_to_string(&plugin_path).unwrap();
    assert!(plugin.starts_with("// muxflow-managed owner=muxflow adapter=dsh\n"));
    assert!(plugin.contains(r#""--adapter", "dsh""#));
    assert!(plugin.contains(&format!(r#""--managed-version", "{MANAGED_VERSION}""#)));
    assert!(
        plugin.contains(
            &directory
                .path()
                .join("dsh-history")
                .to_string_lossy()
                .to_string()
        )
    );
    assert!(!plugin.contains("__MUXFLOW_"));
}

#[test]
fn the_pane_runs_dsh_acp_on_its_own_stdin_and_stdout() {
    let launch = Launch {
        program: vec!["node".to_owned(), "/home/user/.local/bin/dsh".to_owned()],
        passthrough: vec!["--patch".to_owned(), "extra.yml".to_owned()],
        ..Default::default()
    };
    let command = DshProvider
        .pane_command(&launch, Path::new("/run/muxflow/host.sock"))
        .expect("the pane has a command");
    assert!(command.piped);
    assert_eq!(
        command.argv,
        vec![
            "node",
            "/home/user/.local/bin/dsh",
            "--profile",
            "acp",
            "--patch",
            "extra.yml"
        ]
    );
    assert_eq!(command.session, "");
}

// --- a fresh session --------------------------------------------------------

#[test]
fn a_fresh_session_opens_with_its_model_and_effort() {
    let mut replay = replay();
    replay.connect(&tag("", launch(&["--profile", "acp"]).unwrap()));
    initialize(&mut replay);
    assert_eq!(replay.written.last().unwrap()["method"], "session/new");
    assert_eq!(replay.last_asked("session/new")["params"]["cwd"], "/work");
    assert_eq!(
        replay.last_asked("session/new")["params"]["mcpServers"],
        json!([])
    );

    replay.agent(
        &json!({
            "jsonrpc": "2.0",
            "id": "@session/new",
            "result": {"sessionId": "ses_t", "configOptions": config_options(FLASH, "high")}
        })
        .to_string(),
    );
    assert_eq!(replay.client.state.native_session_id, "ses_t");
    assert!(replay.client.state.history_complete);
    let options = replay.client.state.options.clone().expect("options");
    assert_eq!(options.model, FLASH);
    assert_eq!(options.effort, "high");
    let models = &replay.client.catalog.models;
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].id, FLASH);
    assert_eq!(models[0].label, "DeepSeek API / deepseek-v4-flash");
    assert_eq!(models[0].efforts, ["off", "low", "high", "max"]);
    assert!(replay.client.catalog.capabilities.unwrap().model);
    assert!(replay.client.catalog.capabilities.unwrap().effort);
    assert!(!replay.client.catalog.capabilities.unwrap().permission);
    assert!(
        replay
            .jobs
            .iter()
            .any(|job| matches!(job, Job::Tag { session, .. } if session == "ses_t"))
    );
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
                "result": {"stopReason": "end_turn"}})
        .to_string(),
    );

    replay.client.assert_answered("u1", "What is 2+2?", "4");
    assert_eq!(replay.client.state.usage.unwrap().used_tokens, 9656);
}

#[test]
fn a_thought_is_its_own_row_apart_from_the_answer() {
    let mut replay = replay();
    open_bare(&mut replay);

    replay.send("u1", "Think then answer");
    // dsh names both chunks with the assistant message id; reasoning gets its
    // own row so the two do not join one bubble.
    replay.agent(
        &chunk(
            "agent_thought_chunk",
            "msg_a",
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
        .item("msg_a:reasoning")
        .expect("the reasoning is its own item");
    assert_eq!(thought.kind, i32::from(Kind::Reasoning));
    let answer = replay.client.item("msg_a").expect("the answer");
    assert_eq!(answer.kind, i32::from(Kind::Assistant));
}

#[test]
fn a_command_runs_and_shows_what_it_returned() {
    let mut replay = replay();
    open_bare(&mut replay);

    replay.send("u1", "Run echo hello-muxflow");
    // dsh sends every tool as `kind: "other"` with its own name in `title`.
    replay.agent(
        &update(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call_1",
            "title": "bash",
            "kind": "other",
            "status": "in_progress",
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
    replay.agent(
        &json!({"jsonrpc": "2.0", "id": "@session/prompt", "result": {"stopReason": "end_turn"}})
            .to_string(),
    );

    replay.client.assert_ran("u1", "echo hello-muxflow");
    let ran = replay.client.item("call_1").expect("the tool row");
    let tool = ran.tool.as_ref().expect("a tool row");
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
            "title": "bash",
            "kind": "other",
            "status": "in_progress",
            "rawInput": {"command": "the-thing"}
        }))
        .to_string(),
    );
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
        &update(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call_1",
            "title": "bash",
            "kind": "other",
            "status": "in_progress",
            "rawInput": {"command": "echo hello-muxflow", "cwd": "/work"}
        }))
        .to_string(),
    );
    // dsh names only the tool call's id in a permission request; the card
    // takes its title and detail from the row the call opened.
    replay.agent(
        &json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "session/request_permission",
            "params": {
                "sessionId": "ses_t",
                "toolCall": {"toolCallId": "call_1"},
                "options": [
                    {"optionId": "allow-once", "kind": "allow_once", "name": "Allow once"},
                    {"optionId": "reject-once", "kind": "reject_once", "name": "Reject"}
                ]
            }
        })
        .to_string(),
    );

    let answer = replay.client.assert_asks_leave("echo hello-muxflow");
    assert_eq!(replay.client.state.pending.as_ref().unwrap().title, "run");
    assert!(
        replay
            .client
            .state
            .pending
            .as_ref()
            .unwrap()
            .detail
            .contains("echo hello-muxflow")
    );
    replay.command(answer).expect("leave is granted");
    assert_eq!(
        replay.written.last().unwrap()["result"]["outcome"]["optionId"],
        "allow-once"
    );
    replay.agent(
        &json!({"jsonrpc": "2.0", "id": "@session/prompt", "result": {"stopReason": "end_turn"}})
            .to_string(),
    );
    replay.client.assert_settled();
}

#[test]
fn a_withdrawn_permission_takes_the_card_back() {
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
                "toolCall": {"toolCallId": "call_1"},
                "options": [{"optionId": "allow-once", "kind": "allow_once", "name": "Allow once"}]
            }
        })
        .to_string(),
    );
    assert_eq!(replay.client.state.turn, i32::from(Turn::Waiting));
    replay.agent(
        &json!({"jsonrpc": "2.0", "method": "$/cancel_request", "params": {"requestId": 0}})
            .to_string(),
    );
    assert!(replay.client.state.pending.is_none());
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
                "toolCall": {"toolCallId": "call_1"},
                "options": [{"optionId": "allow-once", "kind": "allow_once", "name": "Allow once"}]
            }
        })
        .to_string(),
    );
    assert!(replay.client.state.pending.is_some());
    replay.command(SessionCommand::Interrupt).unwrap();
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
    replay.agent(
        &json!({"jsonrpc": "2.0", "id": "@session/prompt", "result": {"stopReason": "cancelled"}})
            .to_string(),
    );
    replay.client.assert_settled();
}

// --- the model and effort ---------------------------------------------------

#[test]
fn a_model_and_effort_change_is_applied_one_option_at_a_time() {
    let mut replay = replay();
    open_bare(&mut replay);

    replay
        .command(SessionCommand::SetOptions(v1::ChatOptions {
            model: PRO.to_owned(),
            effort: "max".to_owned(),
            ..Default::default()
        }))
        .expect("options are set");
    assert_eq!(
        replay.last_asked("session/set_config_option")["params"]["configId"],
        "model"
    );
    assert_eq!(
        replay.last_asked("session/set_config_option")["params"]["value"],
        PRO
    );
    assert_eq!(
        replay.client.state.options.clone().unwrap().model,
        PRO,
        "the optimistic change is shown"
    );
    replay.agent(
        &json!({
            "jsonrpc": "2.0",
            "id": "@session/set_config_option",
            "result": {"configOptions": config_options(PRO, "high")}
        })
        .to_string(),
    );
    assert_eq!(
        replay.last_asked("session/set_config_option")["params"]["configId"],
        "reasoning_effort"
    );
    assert_eq!(
        replay.last_asked("session/set_config_option")["params"]["value"],
        "max"
    );
    replay.agent(
        &json!({
            "jsonrpc": "2.0",
            "id": "@session/set_config_option",
            "result": {"configOptions": config_options(PRO, "max")}
        })
        .to_string(),
    );
    let options = replay.client.state.options.clone().unwrap();
    assert_eq!(options.model, PRO);
    assert_eq!(options.effort, "max");
}

#[test]
fn a_refused_model_set_is_rolled_back() {
    let mut replay = replay();
    open_bare(&mut replay);

    replay
        .command(SessionCommand::SetOptions(v1::ChatOptions {
            model: PRO.to_owned(),
            ..Default::default()
        }))
        .expect("a model is set");
    replay.agent(
        &json!({"jsonrpc": "2.0", "id": "@session/set_config_option",
                "error": {"code": -32000, "message": "that model is not available"}})
        .to_string(),
    );
    let options = replay.client.state.options.clone().unwrap();
    assert_eq!(options.model, FLASH);
    assert!(
        replay
            .client
            .items
            .last()
            .unwrap()
            .text
            .contains("not available")
    );
}

#[test]
fn a_config_option_update_replaces_the_model_list() {
    let mut replay = replay();
    open_bare(&mut replay);

    replay.agent(
        &update(json!({
            "sessionUpdate": "config_option_update",
            "configOptions": [
                {
                    "id": "model",
                    "name": "Model",
                    "category": "model",
                    "type": "select",
                    "currentValue": PRO,
                    "options": [
                        {"value": PRO, "name": "deepseek-v4-pro"}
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
        [PRO]
    );
    assert_eq!(replay.client.state.options.clone().unwrap().model, PRO);
}

// --- opening a conversation that already has one ----------------------------

#[test]
fn a_tagged_session_is_resumed_and_queues_its_history() {
    let mut replay = replay();
    replay.connect(&tag("ses_keep", launch(&["--profile", "acp"]).unwrap()));
    initialize(&mut replay);
    assert_eq!(replay.written.last().unwrap()["method"], "session/resume");
    assert_eq!(
        replay.last_asked("session/resume")["params"]["sessionId"],
        "ses_keep"
    );
    replay.agent(
        &json!({
            "jsonrpc": "2.0",
            "id": "@session/resume",
            "result": {"configOptions": config_options(FLASH, "high")}
        })
        .to_string(),
    );
    assert_eq!(replay.client.state.native_session_id, "ses_keep");
    assert!(!replay.client.state.history_complete);
    assert_eq!(replay.client.state.connection, i32::from(Connection::Ready));
}

#[test]
fn a_resume_of_an_active_session_is_reused() {
    let mut replay = replay();
    replay.connect(&tag("ses_keep", launch(&["--profile", "acp"]).unwrap()));
    initialize(&mut replay);
    replay.agent(
        &json!({"jsonrpc": "2.0", "id": "@session/resume",
                "error": {"message": "session is already active: ses_keep"}})
        .to_string(),
    );
    assert_eq!(replay.client.state.native_session_id, "ses_keep");
    assert_eq!(replay.client.state.connection, i32::from(Connection::Ready));
    assert!(!replay.client.state.history_complete);
}

#[test]
fn a_reconnect_to_the_same_session_does_not_resume_it_again() {
    let mut replay = replay();
    open_bare(&mut replay);
    let before = replay.written.len();
    replay.disconnect();
    replay.connect(&tag("ses_t", Launch::default()));
    initialize(&mut replay);
    assert!(
        !replay.written[before..]
            .iter()
            .any(|written| written["method"] == "session/resume"
                || written["method"] == "session/new"),
        "{:?}",
        &replay.written[before..]
    );
    assert_eq!(replay.client.state.connection, i32::from(Connection::Ready));
    assert!(replay.client.state.history_complete);
    assert_eq!(replay.client.state.options.clone().unwrap().model, FLASH);
}

#[test]
fn the_newest_session_of_the_folder_is_resumed() {
    let mut replay = replay();
    let launch = Launch {
        resume: Resume::Latest,
        ..Default::default()
    };
    replay.connect(&tag("", launch));
    initialize(&mut replay);
    assert_eq!(replay.written.last().unwrap()["method"], "session/list");
    assert_eq!(replay.last_asked("session/list")["params"]["cwd"], "/work");
    replay.agent(
        &json!({
            "jsonrpc": "2.0",
            "id": "@session/list",
            "result": {"sessions": [{"sessionId": "ses_old", "cwd": "/work"}]}
        })
        .to_string(),
    );
    assert_eq!(replay.written.last().unwrap()["method"], "session/resume");
    replay.agent(
        &json!({
            "jsonrpc": "2.0",
            "id": "@session/resume",
            "result": {"configOptions": config_options(FLASH, "high")}
        })
        .to_string(),
    );
    assert_eq!(replay.client.state.native_session_id, "ses_old");
    assert!(!replay.client.state.history_complete);
}

// --- history from the injected plugin ---------------------------------------

fn history_fixture() -> Value {
    json!({
        "session_id": "ses_keep",
        "events": [
            {
                "type": "user/message", "seq": 0, "time": 100, "surfaceOp": "append",
                "data": {
                    "id": "u1", "role": "user", "source": {"kind": "user"},
                    "content": [
                        {"type": "text", "text": "Hello"},
                        {"type": "image", "attachment": {
                            "attachmentId": "att1", "mediaType": "image/png",
                            "bytes": 12, "name": "shot.png"
                        }}
                    ]
                }
            },
            {
                "type": "assistant/message", "seq": 1, "time": 200, "surfaceOp": "append",
                "data": {
                    "turn": 1, "step": 1, "stream": [],
                    "message": {
                        "id": "a1", "role": "assistant",
                        "source": {"kind": "model", "provider": "p", "model": "m"},
                        "content": [
                            {"type": "reasoning", "text": "thinking"},
                            {"type": "text", "text": "Answer"}
                        ]
                    }
                }
            },
            {
                "type": "tool/call", "seq": 2, "time": 300,
                "data": {
                    "turn": 1, "step": 1, "callId": "c1", "name": "bash",
                    "arguments": "{\"command\":\"echo hi\"}"
                }
            },
            {
                "type": "tool/result", "seq": 3, "time": 400, "surfaceOp": "append",
                "data": {
                    "turn": 1, "step": 1,
                    "message": {
                        "id": "t1", "role": "tool",
                        "source": {"kind": "tool", "callId": "c1"},
                        "toolCallId": "c1",
                        "content": [{"type": "text", "text": "hi\n"}]
                    }
                }
            },
            {
                "type": "user/message", "seq": 4, "time": 500,
                "surfaceOp": {"op": "replace", "startSeq": 0, "endSeq": 0},
                "data": {
                    "id": "u2", "role": "user", "source": {"kind": "user"},
                    "content": [{"type": "text", "text": "replaced"}]
                }
            },
            {
                "type": "user/message", "seq": 5, "time": 600, "surfaceOp": "append",
                "data": {
                    "id": "u3", "role": "user", "source": {"kind": "plugin"},
                    "content": [{"type": "text", "text": "injected"}]
                }
            }
        ]
    })
}

#[test]
fn a_history_snapshot_maps_dsh_events_to_chat_items() {
    let directory = tempfile::tempdir().unwrap();
    let history = directory.path().join("dsh-history");
    std::fs::create_dir_all(&history).unwrap();
    std::fs::write(history.join("ses_keep.json"), history_fixture().to_string()).unwrap();

    let (items, complete) = read_history(&history, "ses_keep");
    assert!(complete);
    let ids: Vec<&str> = items.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(ids, ["u1", "a1:reasoning", "a1", "c1"]);
    let user = &items[0];
    assert_eq!(user.kind, i32::from(Kind::User));
    assert_eq!(user.text, "Hello");
    assert_eq!(user.attachments.len(), 1);
    assert_eq!(user.attachments[0].name, "shot.png");
    assert_eq!(user.attachments[0].path, "");
    assert_eq!(items[1].kind, i32::from(Kind::Reasoning));
    assert_eq!(items[1].text, "thinking");
    assert_eq!(items[2].kind, i32::from(Kind::Assistant));
    assert_eq!(items[2].text, "Answer");
    let tool = items[3].tool.as_ref().expect("the tool row");
    assert_eq!(tool.kind, i32::from(ToolKind::Command));
    assert_eq!(tool.title, "run");
    assert_eq!(tool.detail, "echo hi");
    assert_eq!(tool.status, i32::from(Status::Ok));
    assert!(tool.output_preview.contains("hi"));
    // The replacement and the injected user-role context are not transcript.
    assert!(items.iter().all(|item| item.id != "u2" && item.id != "u3"));
}

#[test]
fn a_history_read_refuses_an_unsafe_session_id() {
    let directory = tempfile::tempdir().unwrap();
    assert_eq!(read_history(directory.path(), "../escape").0.len(), 0);
    assert!(!read_history(directory.path(), "../escape").1);
}

#[test]
fn a_resumed_session_reads_the_plugin_history_snapshot() {
    let directory = tempfile::tempdir().unwrap();
    let history = directory.path().join("dsh-history");
    std::fs::create_dir_all(&history).unwrap();
    std::fs::write(history.join("ses_keep.json"), history_fixture().to_string()).unwrap();
    let socket = directory.path().join("chat").join("pane.sock");
    let mut replay = replay();
    replay.connect(&tag_with_socket(
        "ses_keep",
        launch(&["--profile", "acp"]).unwrap(),
        &socket,
    ));
    initialize(&mut replay);
    replay.agent(
        &json!({
            "jsonrpc": "2.0",
            "id": "@session/resume",
            "result": {"configOptions": config_options(FLASH, "high")}
        })
        .to_string(),
    );
    assert!(
        replay.jobs.iter().any(|job| matches!(
            job,
            Job::History { session, dir } if session == "ses_keep" && dir == &history
        )),
        "{:?}",
        replay.jobs.len()
    );
    // A message sent while the snapshot is still being read waits behind it.
    replay.send("u2", "Next");
    assert!(replay.client.item("u2").unwrap().queued);
    assert!(prompts(&replay).is_empty());
    let (items, complete) = read_history(&history, "ses_keep");
    assert!(complete);
    replay.done(Done::History {
        session: "ses_keep".into(),
        items,
        complete: true,
    });
    assert_eq!(replay.client.item("u1").unwrap().text, "Hello");
    assert_eq!(replay.client.item("a1").unwrap().text, "Answer");
    assert!(replay.client.state.history_complete);
    assert_eq!(prompts(&replay), ["Next"]);
    assert!(!replay.client.item("u2").unwrap().queued);
}

// --- refusals ---------------------------------------------------------------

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
fn send_now_is_refused_while_a_turn_runs() {
    let mut replay = replay();
    open_bare(&mut replay);
    replay.send("u1", "First");
    let error = replay.command(SessionCommand::SendNow).unwrap_err();
    assert_eq!(error.code, "chat_turn_busy");
    replay.agent(
        &json!({"jsonrpc": "2.0", "id": "@session/prompt", "result": {"stopReason": "end_turn"}})
            .to_string(),
    );
    replay.client.assert_settled();
    assert_eq!(prompts(&replay), ["First"]);
}
