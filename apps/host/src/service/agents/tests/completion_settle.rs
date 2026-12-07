//! A finished turn's "done" waits until the agent has stayed Idle for
//! `COMPLETION_SETTLE_MILLIS`; see `AgentRuntime::settle_completions`.

use super::*;

fn settling_runtime(name: &str) -> AgentRuntime {
    let mut runtime = runtime(name);
    runtime.completion_settle_millis = COMPLETION_SETTLE_MILLIS;
    runtime
}

fn ingest(runtime: &AgentRuntime, id: &str, name: &str) -> v1::AgentEvent {
    runtime
        .ingest_hook_with_context(&event(id, 0, name), "server-a", Some(&topology("codex")))
        .unwrap()
}

#[test]
fn a_finished_turn_is_announced_only_after_it_stays_idle() {
    let runtime = settling_runtime("settle-announces");
    ingest(&runtime, "prompt", "UserPromptSubmit");
    let stopped_at = now_millis();
    let stop = ingest(&runtime, "stop", "Stop");
    let record = stop.agent.unwrap();
    assert!(!stop.notify, "the stop itself must not notify");
    assert_eq!(
        record.lifecycle,
        v1::AgentLifecycleState::Idle as i32,
        "Idle shows at once"
    );
    assert_eq!(record.attention_generation, 0);

    assert!(
        runtime
            .settle_completions(stopped_at + COMPLETION_SETTLE_MILLIS - 1_000)
            .is_empty()
    );
    let settled = runtime.settle_completions(now_millis() + COMPLETION_SETTLE_MILLIS);
    assert_eq!(settled.len(), 1);
    assert!(settled[0].notify);
    assert!(settled[0].generation > stop.generation);
    let record = settled[0].agent.as_ref().unwrap();
    assert_eq!(record.attention_generation, 1);
    assert_eq!(record.attention_kind, "completed");
    assert_eq!(record.lifecycle, v1::AgentLifecycleState::Idle as i32);
    assert!(
        runtime
            .settle_completions(now_millis() + 10 * COMPLETION_SETTLE_MILLIS)
            .is_empty(),
        "a completion is announced once"
    );
}

#[test]
fn work_resuming_before_the_settle_time_withdraws_the_completion() {
    let runtime = settling_runtime("settle-withdrawn");
    ingest(&runtime, "prompt", "UserPromptSubmit");
    ingest(&runtime, "stop", "Stop");
    // A queued message, or the agent carrying on after compacting.
    ingest(&runtime, "queued", "UserPromptSubmit");
    assert!(
        runtime
            .settle_completions(now_millis() + 10 * COMPLETION_SETTLE_MILLIS)
            .is_empty()
    );
    let attention = runtime
        .state
        .lock()
        .unwrap()
        .agents
        .values()
        .next()
        .unwrap()
        .attention_generation;
    assert_eq!(attention, 0);

    ingest(&runtime, "final-stop", "Stop");
    let settled = runtime.settle_completions(now_millis() + COMPLETION_SETTLE_MILLIS);
    assert_eq!(settled.len(), 1, "the turn that really ended is announced");
    assert_eq!(settled[0].agent.as_ref().unwrap().attention_generation, 1);
}

#[test]
fn a_block_is_announced_at_once() {
    let runtime = settling_runtime("settle-block");
    let topology = topology("codex");
    // `event` makes a user-reviewed Codex permission request.
    let permission = event("permission", 0, "PermissionRequest");
    let blocked = runtime
        .ingest_hook_with_context(&permission, "server-a", Some(&topology))
        .unwrap();
    assert!(blocked.notify);
    let record = blocked.agent.unwrap();
    assert_eq!(record.lifecycle, v1::AgentLifecycleState::Blocked as i32);
    assert_eq!(record.attention_kind, "blocked");
    assert_eq!(record.attention_generation, 1);
}

#[test]
fn a_pending_completion_survives_a_daemon_restart() {
    let runtime = settling_runtime("settle-restart");
    ingest(&runtime, "prompt", "UserPromptSubmit");
    ingest(&runtime, "stop", "Stop");
    let path = runtime.state_path.clone();
    drop(runtime);

    let mut restarted = AgentRuntime::isolated(path);
    restarted.completion_settle_millis = COMPLETION_SETTLE_MILLIS;
    let settled = restarted.settle_completions(now_millis() + COMPLETION_SETTLE_MILLIS);
    assert_eq!(settled.len(), 1);
    assert!(settled[0].notify);
}

/// The user's turn ends with background work running and a wakeup turn starts
/// before its "done" settles. The wakeup's own end is held, so the user's
/// "done" must survive the wakeup turn or it is never announced.
#[test]
fn a_wakeup_turn_keeps_the_users_pending_completion() {
    use super::lifecycle::{claude_hook, claude_stop_with_work_left, wakeup_turn};

    let runtime = settling_runtime("settle-wakeup");
    let topology = topology("claude");
    claude_hook(
        &runtime,
        &topology,
        "user-prompt",
        serde_json::json!({"hook_event_name": "UserPromptSubmit"}),
    );
    assert!(!claude_stop_with_work_left(&runtime, &topology, "user-stop").notify);
    wakeup_turn(&runtime, &topology, "wakeup");
    assert!(
        runtime
            .settle_completions(now_millis() + COMPLETION_SETTLE_MILLIS)
            .is_empty(),
        "nothing is announced while the wakeup turn works"
    );
    assert!(!claude_stop_with_work_left(&runtime, &topology, "wakeup-stop").notify);
    let settled = runtime.settle_completions(now_millis() + COMPLETION_SETTLE_MILLIS);
    assert_eq!(settled.len(), 1, "the user's turn is announced once");
    assert_eq!(settled[0].agent.as_ref().unwrap().attention_generation, 1);
}

/// A user's own next prompt withdraws the completion even mid-wakeup.
#[test]
fn a_user_prompt_after_a_wakeup_withdraws_the_pending_completion() {
    use super::lifecycle::{claude_hook, claude_stop_with_work_left, wakeup_turn};

    let runtime = settling_runtime("settle-wakeup-user");
    let topology = topology("claude");
    let prompt = serde_json::json!({"hook_event_name": "UserPromptSubmit"});
    claude_hook(&runtime, &topology, "user-prompt", prompt.clone());
    claude_stop_with_work_left(&runtime, &topology, "user-stop");
    wakeup_turn(&runtime, &topology, "wakeup");
    claude_stop_with_work_left(&runtime, &topology, "wakeup-stop");
    claude_hook(&runtime, &topology, "next-prompt", prompt);
    assert!(
        runtime
            .settle_completions(now_millis() + 10 * COMPLETION_SETTLE_MILLIS)
            .is_empty()
    );
}

/// A one-shot run exits right after its last `Stop`: its "done" goes out
/// before the agent is retired.
#[test]
fn an_agent_that_exits_at_once_is_announced_before_it_is_retired() {
    let runtime = settling_runtime("settle-exit");
    ingest(&runtime, "prompt", "UserPromptSubmit");
    ingest(&runtime, "stop", "Stop");
    let mut exited = topology("codex");
    exited.panes[0].current_command = "bash".into();
    for _ in 0..DEPARTURE_MISSES_REQUIRED + 1 {
        assert!(runtime.retire_departed_from(&exited, "server-a").is_empty());
    }
    let settled = runtime.settle_completions(now_millis() + COMPLETION_SETTLE_MILLIS);
    assert_eq!(settled.len(), 1);
    assert!(settled[0].notify);
    let retired = (0..DEPARTURE_MISSES_REQUIRED)
        .flat_map(|_| runtime.retire_departed_from(&exited, "server-a"))
        .collect::<Vec<_>>();
    assert_eq!(retired.len(), 1, "retired once the done is out");
}
