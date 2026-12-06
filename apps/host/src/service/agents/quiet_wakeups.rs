/// EXPERIMENT: stay quiet on background wakeup turns. We are using this and
/// evaluating whether it works, so it may be changed or removed.
///
/// Why this exists: Claude Code fires `Stop` at the end of every turn, including
/// turns started by a background shell or Monitor reporting in. OpenCode does the
/// same when a background shell finishes. Treating each of those as finished sent
/// a "done" notification on every wakeup, so one long job produced a stream of
/// false ones. Codex and pi do not wake on background work.
///
/// Both adapters report the same two facts: Claude Code in its own hook payload
/// (reduced to booleans in `hook.rs`), OpenCode through muxflow's plugin
/// (`adapters/opencode_tui.ts`). The rule below is shared.
///
/// The rule: a turn the user started always notifies when it ends. A turn started
/// by a background wakeup goes Idle when it ends, like any other turn, but sends
/// no notification while background work is still running. The wakeup turn that
/// ends with nothing left running sends the real "done".
///
/// Only the prompt that opens a turn decides who started it. Claude delivers a
/// background task's report into a turn that is still running as one more
/// prompt, and that must not turn the user's turn into a wakeup turn.
///
/// Why it looks at who started the turn: a running background shell can be a job
/// the agent is waiting for or a dev server it forgot to stop, and Claude's hook
/// data does not tell them apart. Holding on every shell would lose notifications
/// to forgotten servers, and guessing from the command text is fragile.
///
/// Known costs to weigh while evaluating:
/// - A turn that launches long work notifies once early, then again at the real
///   end.
/// - If the last wakeup turn leaves only a forgotten server running, its "done"
///   never comes. The agent still shows Idle.
/// - A user's turn whose "done" was still settling when a wakeup started is
///   announced the next time the agent is seen Idle after the wakeups, without
///   waiting out the settle time again.
///
/// How to evaluate: every notification held back is recorded in the lifecycle
/// diagnostics with the reason `quiet_wakeup_held`. Compare those against real
/// completions you missed.
///
/// `ENABLED` is the off switch. Set it to `false` and Muxflow behaves as it did
/// before this experiment. Callers must go through the functions below and not
/// read their inputs directly, so that this stays the only line to change.
const ENABLED: bool = true;

/// The adapters whose hooks say who started a turn and whether background work
/// is left: Claude Code from its own hook payload, OpenCode from muxflow's
/// plugin.
pub(super) fn applies(adapter_id: &str) -> bool {
    matches!(adapter_id, "claude-code" | "opencode")
}

pub(super) fn hold_completion(turn_started_by_wakeup: bool, background_work_left: bool) -> bool {
    ENABLED && turn_started_by_wakeup && background_work_left
}

/// A user's turn whose "done" was still settling when a background task woke
/// the agent keeps that "done" through the wakeup turn: the wakeup's own end
/// may be held, and the user's completion would otherwise never be announced.
pub(super) fn keeps_pending_completion(turn_started_by_wakeup: bool) -> bool {
    ENABLED && turn_started_by_wakeup
}

/// Claude's routine idle notice is not the agent asking anything, and it can
/// arrive while a wakeup turn is still open.
pub(super) fn ignore_idle_notice(turn_started_by_wakeup: bool) -> bool {
    ENABLED && turn_started_by_wakeup
}

#[cfg(test)]
mod tests {
    use super::{applies, hold_completion};

    #[test]
    fn only_a_wakeup_turn_with_work_left_holds_its_completion() {
        assert!(hold_completion(true, true));
        assert!(!hold_completion(true, false));
        assert!(!hold_completion(false, true));
        assert!(!hold_completion(false, false));
    }

    #[test]
    fn only_adapters_that_wake_on_background_work_are_covered() {
        assert!(applies("claude-code"));
        assert!(applies("opencode"));
        assert!(!applies("codex"));
        assert!(!applies("pi"));
    }
}
