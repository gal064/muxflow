//! A prompt from the user marks what the agent last said as seen, so a phone
//! that still shows its "done" takes it off. A background task reporting in
//! is not the user.

use super::lifecycle::{claude_hook, wakeup_turn};
use super::*;

fn claude(runtime: &AgentRuntime, id: &str, name: &str) -> v1::AgentRecord {
    claude_hook(
        runtime,
        &topology("claude"),
        id,
        serde_json::json!({"hook_event_name": name}),
    )
    .agent
    .unwrap()
}

#[test]
fn the_users_next_prompt_marks_an_unread_done_seen() {
    let runtime = runtime("seen-on-prompt");
    claude(&runtime, "prompt", "UserPromptSubmit");
    let done = claude(&runtime, "stop", "Stop");
    assert_eq!(done.attention_generation, 1);
    assert_eq!(
        done.seen_generation, 0,
        "unread until the user does something"
    );

    let next = claude(&runtime, "next-prompt", "UserPromptSubmit");
    assert_eq!(next.lifecycle, v1::AgentLifecycleState::Working as i32);
    assert_eq!(next.seen_generation, 1);
    assert!(next.attention_kind.is_empty());

    let next_done = claude(&runtime, "next-stop", "Stop");
    assert_eq!(next_done.attention_generation, 2);
    assert_eq!(next_done.seen_generation, 1, "the new done is unread");
}

#[test]
fn a_background_task_reporting_in_leaves_the_done_unread() {
    let runtime = runtime("seen-on-wakeup");
    claude(&runtime, "prompt", "UserPromptSubmit");
    claude(&runtime, "stop", "Stop");
    let woken = wakeup_turn(&runtime, &topology("claude"), "wakeup")
        .agent
        .unwrap();
    assert_eq!(woken.attention_generation, 1);
    assert_eq!(woken.seen_generation, 0);
    assert_eq!(woken.attention_kind, "completed");
}

#[test]
fn the_users_prompt_marks_an_unanswered_codex_block_seen() {
    let runtime = runtime("seen-block-on-prompt");
    let topology = topology("codex");
    let blocked = runtime
        .ingest_hook_with_context(
            &event("permission", 0, "PermissionRequest"),
            "server-a",
            Some(&topology),
        )
        .unwrap()
        .agent
        .unwrap();
    assert_eq!(blocked.attention_kind, "blocked");
    assert_eq!(blocked.seen_generation, 0);
    let prompted = runtime
        .ingest_hook_with_context(
            &event("prompt", 0, "UserPromptSubmit"),
            "server-a",
            Some(&topology),
        )
        .unwrap()
        .agent
        .unwrap();
    assert_eq!(prompted.seen_generation, blocked.attention_generation);
}
