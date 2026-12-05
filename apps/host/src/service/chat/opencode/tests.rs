use std::path::Path;

use serde_json::{Value, json};

use super::super::tests::replay::{Replay, Wire};
use super::*;

/// One conversation over two links to the agent, each after the line that
/// marks a new one.
const STREAM: &str = include_str!("../fixtures/opencode-session.stream.jsonl");
const NEW_LINK: &str = "{\"muxflow_fixture\":\"reconnect\"}\n";
const SESSION: &str = "ses_1";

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
    // A server, a subcommand, or a directory of the terminal's own: not a chat.
    for words in [
        &["acp"][..],
        &["serve"],
        &["auth", "login"],
        &["--bogus"],
        &["/work"],
    ] {
        assert!(launch(words).is_none(), "{words:?} stays a terminal");
    }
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

// --- the recorded conversation ----------------------------------------------

#[test]
fn the_recorded_conversation_holds_together() {
    let mut links = STREAM.split(NEW_LINK);
    let mut lines = links.next().unwrap().lines();
    let mut replay = replay();

    // The handshake asks for the child updates and the questions the host can
    // show, and the session opens with the models it offers.
    replay.connect(&tag("", launch(&[]).expect("a bare opencode is a chat")));
    assert_eq!(
        replay.client.state.connection,
        i32::from(Connection::Connecting)
    );
    assert_eq!(replay.written[0]["method"], "initialize");
    assert_eq!(
        replay.written[0]["params"]["clientCapabilities"]["_meta"]["opencode/child-session-updates"],
        json!(true)
    );
    replay.play(&mut lines, "@session/new");
    assert_eq!(replay.written[2]["method"], "session/new");
    replay.play(&mut lines, "available_commands_update");
    replay.client.assert_settled();
    let commands: Vec<&str> = replay
        .client
        .catalog
        .commands
        .iter()
        .map(|command| command.name.as_str())
        .collect();
    assert!(commands.contains(&"init"), "{commands:?}");

    // A plain answer with a command that waits for leave.
    replay.send("u1", "What is 2+2?");
    assert_eq!(
        replay.last_asked("session/prompt")["params"]["prompt"][0]["text"],
        "What is 2+2?"
    );
    replay.play(&mut lines, "\"id\":\"perm-1\"");
    let answer = replay.client.assert_asks_leave("echo four");
    replay.command(answer).unwrap();
    replay.play(&mut lines, "end_turn");
    replay.client.assert_answered("u1", "What is 2+2?", "4");
    replay.client.assert_ran("u1", "echo four");

    // A message sent mid-turn joins the turn that runs, and is read when the
    // turn ends.
    replay.send("u2", "First message");
    replay.send("u3", "Second message");
    assert_eq!(
        replay.last_asked("_session/steering")["params"]["prompt"][0]["text"],
        "Second message"
    );
    replay.play(&mut lines, "injected");
    replay.play(&mut lines, "end_turn");
    replay.client.assert_settled();
    let steered = replay.client.item("u3").expect("the steered message");
    assert!(!steered.queued, "the turn read it");

    // A subagent's run moves its row, and the row outlives nothing it has not
    // said ended.
    replay.send("u4", "Spawn an explorer");
    replay.play(&mut lines, "found nothing");
    replay.play(&mut lines, "end_turn");
    replay.client.assert_settled();
    let row = replay
        .client
        .item("ses_child1")
        .expect("the subagent's row");
    let tool = row.tool.as_ref().expect("a tool row");
    assert_eq!(i32::from(ToolKind::Subagent), tool.kind);
    assert_eq!(i32::from(Status::Ok), tool.status);
    assert_eq!(tool.detail, "Explore the uploads");
    assert_eq!(tool.tool_uses, 1);
    assert!(replay.client.state.background.is_empty());

    // A question the agent asks, answered "Blue".
    replay.send("u5", "What color?");
    replay.play(&mut lines, "elicit-1");
    let answer = replay.client.assert_asks("Blue");
    replay.command(answer).unwrap();
    replay.play(&mut lines, "end_turn");
    replay.client.assert_answered("u5", "What color?", "blue");

    // A long answer that is stopped.
    replay.send("u6", "Count slowly");
    replay.play(&mut lines, "1\\n2\\n3");
    replay.command(SessionCommand::Interrupt).unwrap();
    replay.play(&mut lines, "cancelled");
    replay.client.assert_stopped("u6");
}

#[test]
fn a_reconnect_reopens_the_session_it_was_on() {
    let mut links = STREAM.split(NEW_LINK);
    let mut first = links.next().unwrap().lines();
    let mut replay = replay();
    replay.connect(&tag("", launch(&[]).expect("a bare opencode is a chat")));
    replay.play(&mut first, "@session/new");

    replay.disconnect();
    assert_eq!(
        replay.client.state.connection,
        i32::from(Connection::Connecting)
    );

    let second = links.next().expect("the recording has a second link");
    let mut second = second.lines().peekable();
    replay.connect(&tag(
        SESSION,
        launch(&["--session", SESSION]).expect("the session is named"),
    ));
    assert_eq!(
        replay.written.last().expect("a request")["method"],
        "initialize"
    );
    replay.play_before(&mut second, "@session/load");
    assert_eq!(
        replay.written.last().expect("a request")["method"],
        "session/load"
    );
    replay.play(&mut second, "@session/load");
    replay.client.assert_settled();
    assert_eq!(replay.client.state.native_session_id, SESSION);
}
