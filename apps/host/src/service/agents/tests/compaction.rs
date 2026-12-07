//! Claude Code and Codex report a compacted context as a `SessionStart` with
//! the source `compact`. It is the same agent carrying on and changes nothing.

use super::lifecycle::claude_hook;
use super::*;

fn claude(runtime: &AgentRuntime, id: &str, payload: serde_json::Value) -> v1::AgentEvent {
    claude_hook(runtime, &topology("claude"), id, payload)
}

fn compacted() -> serde_json::Value {
    serde_json::json!({"hook_event_name": "SessionStart", "source": "compact"})
}

fn hook(name: &str) -> serde_json::Value {
    serde_json::json!({"hook_event_name": name})
}

/// The sequence that sent a false "done": an automatic compaction in the
/// middle of a turn, the agent carrying on a few seconds later.
#[test]
fn an_automatic_compaction_mid_turn_leaves_the_agent_working() {
    let runtime = runtime("compaction-mid-turn");
    claude(&runtime, "prompt", hook("UserPromptSubmit"));
    claude(&runtime, "tool", hook("PreToolUse"));
    claude(&runtime, "subagent-stop", hook("SubagentStop"));
    let compaction = claude(&runtime, "compact", compacted());
    assert!(!compaction.notify);
    let record = compaction.agent.unwrap();
    assert_eq!(record.lifecycle, v1::AgentLifecycleState::Working as i32);
    assert_eq!(record.attention_generation, 0);

    claude(&runtime, "tool-after", hook("PreToolUse"));
    let done = claude(&runtime, "stop", hook("Stop"));
    assert!(done.notify, "the turn's real end is its only done");
    assert_eq!(done.agent.unwrap().attention_generation, 1);
}

/// `/compact` from an idle agent fires no prompt and no `Stop`, and a
/// message queued behind it arrives as a prompt right after.
#[test]
fn a_manual_compaction_then_a_queued_message_notifies_only_when_that_turn_ends() {
    let runtime = runtime("compaction-manual");
    claude(&runtime, "prompt", hook("UserPromptSubmit"));
    claude(&runtime, "stop", hook("Stop"));
    let compaction = claude(&runtime, "compact", compacted());
    assert!(!compaction.notify);
    let record = compaction.agent.unwrap();
    assert_eq!(record.lifecycle, v1::AgentLifecycleState::Idle as i32);
    assert_eq!(record.attention_generation, 1);

    claude(&runtime, "queued", hook("UserPromptSubmit"));
    let done = claude(&runtime, "queued-stop", hook("Stop"));
    assert!(done.notify);
    assert_eq!(done.agent.unwrap().attention_generation, 2);
}

/// A compaction keeps what the turn knows about its background subagents;
/// a real new session clears it.
#[test]
fn a_compaction_keeps_a_claude_background_subagent() {
    let runtime = runtime("compaction-subagent");
    claude(&runtime, "prompt", hook("UserPromptSubmit"));
    let parked = claude(
        &runtime,
        "stop",
        serde_json::json!({
            "hook_event_name": "Stop",
            adapters::CLAUDE_HAS_RUNNING_SUBAGENT_FIELD: true
        }),
    );
    assert_eq!(
        parked.agent.unwrap().lifecycle,
        v1::AgentLifecycleState::Working as i32
    );
    let compaction = claude(&runtime, "compact", compacted());
    assert_eq!(
        compaction.agent.unwrap().lifecycle,
        v1::AgentLifecycleState::Working as i32
    );
    let record = runtime
        .state
        .lock()
        .unwrap()
        .agents
        .values()
        .next()
        .unwrap()
        .clone();
    assert!(record.claude_has_running_subagent);

    let cleared = claude(
        &runtime,
        "clear",
        serde_json::json!({"hook_event_name": "SessionStart", "source": "clear"}),
    );
    assert_eq!(
        cleared.agent.unwrap().lifecycle,
        v1::AgentLifecycleState::Idle as i32
    );
    let record = runtime
        .state
        .lock()
        .unwrap()
        .agents
        .values()
        .next()
        .unwrap()
        .clone();
    assert!(!record.claude_has_running_subagent);
}

/// Codex: a compaction mid-turn neither ends the turn nor forgets the
/// subagents still running under it.
#[test]
fn a_codex_compaction_keeps_the_turn_and_its_running_subagents() {
    let runtime = runtime("compaction-codex");
    let topology = topology("codex");
    let ingest = |event: v1::AgentHookEvent| {
        runtime
            .ingest_hook_with_context(&event, "server-a", Some(&topology))
            .unwrap()
    };
    let turn = root_turn(1);
    ingest(event_for_turn("prompt", "UserPromptSubmit", &turn));
    ingest(child_event_for_turn(
        "child",
        "SubagentStart",
        "child-1",
        "child-turn",
    ));
    let mut compaction = event("compact", 0, "SessionStart");
    compaction.payload_json = serde_json::to_vec(&compacted()).unwrap();
    let compaction = ingest(compaction);
    assert!(!compaction.notify);
    assert_eq!(
        compaction.agent.unwrap().lifecycle,
        v1::AgentLifecycleState::Working as i32
    );
    let record = runtime
        .state
        .lock()
        .unwrap()
        .agents
        .values()
        .next()
        .unwrap()
        .clone();
    assert!(record.codex_running_subagents.contains_key("child-1"));
    assert_eq!(record.codex_active_root_turn_id, turn);
}
