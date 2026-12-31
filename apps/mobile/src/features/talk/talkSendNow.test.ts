import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { jsBackgroundTimer } from "../../protocol/backgroundTimer";
import { createTalkSendNow } from "./talkSendNow";

/** A chat as the watcher sees it: whether a message waits behind the turn, and whether a turn runs. */
function chat() {
  const listeners = new Set<() => void>();
  const state = { queued: false, working: false, opencode: false, refuse: false };
  const asked: number[] = [];
  const watcher = createTalkSendNow({
    action: () => (state.opencode ? "interrupt" : state.queued ? "sendNow" : "interrupt"),
    working: () => state.working,
    subscribe: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    sendNow: () => {
      asked.push(Date.now());
      return state.refuse ? Promise.reject(new Error("chat_turn_busy")) : Promise.resolve();
    },
    timer: () => jsBackgroundTimer,
    watchMs: 10_000,
    answerMs: 10_000,
    settleMs: 1_000,
  });
  const change = (next: Partial<typeof state>): void => {
    Object.assign(state, next);
    for (const listener of [...listeners]) listener();
  };
  return { watcher, state, asked, change, listeners };
}

describe("createTalkSendNow", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("asks for Send now once the host shows the talk's message queued behind the turn", () => {
    const made = chat();
    made.change({ working: true });
    made.watcher.sent();
    expect(made.asked).toHaveLength(0);
    // The host's queued item arrives after its answer to the send.
    made.change({ queued: true });
    expect(made.asked).toHaveLength(1);
  });

  it("does not cut short a turn that waits for an answer, and asks once it runs again", () => {
    const made = chat();
    // The agent asked for a permission: the turn is not running.
    made.change({ queued: true });
    made.watcher.sent();
    expect(made.asked).toHaveLength(0);
    made.change({ working: true });
    expect(made.asked).toHaveLength(1);
  });

  it("asks at once when the message is already shown queued", () => {
    const made = chat();
    made.change({ working: true, queued: true });
    // Somebody else's message waits: it is not the talk's to hurry.
    expect(made.asked).toHaveLength(0);
    made.watcher.sent();
    expect(made.asked).toHaveLength(1);
  });

  it("asks nothing when the agent was idle: the message begins its own turn", () => {
    const made = chat();
    made.watcher.sent();
    made.change({ working: true });
    // A message queued later, from the desktop, is not the talk's.
    made.change({ queued: true });
    expect(made.asked).toHaveLength(0);
  });

  it("does not ask a second time until the queue was read and a moment passed", () => {
    const made = chat();
    made.change({ working: true });
    made.watcher.sent();
    made.change({ queued: true });
    // A second talk message lands while the first Send now is being answered.
    made.watcher.sent();
    made.change({ queued: true });
    expect(made.asked).toHaveLength(1);
    // The agent read the queue; the second message is queued behind the turn that answers the first.
    made.change({ queued: false });
    vi.advanceTimersByTime(999);
    made.change({ queued: true });
    expect(made.asked).toHaveLength(1);
    vi.advanceTimersByTime(1);
    expect(made.asked).toHaveLength(2);
  });

  it("asks again after a host that never showed the queue read", () => {
    const made = chat();
    made.change({ working: true, queued: true });
    made.watcher.sent();
    made.watcher.sent();
    expect(made.asked).toHaveLength(1);
    vi.advanceTimersByTime(10_000);
    expect(made.asked).toHaveLength(2);
  });

  it("gives up on a refusal and can ask for the next message", async () => {
    const made = chat();
    made.state.refuse = true;
    made.change({ working: true, queued: true });
    made.watcher.sent();
    await Promise.resolve();
    await Promise.resolve();
    expect(made.asked).toHaveLength(1);
    made.state.refuse = false;
    made.watcher.sent();
    expect(made.asked).toHaveLength(2);
  });

  it("stops watching for a message that never shows as queued", () => {
    const made = chat();
    made.change({ working: true });
    made.watcher.sent();
    vi.advanceTimersByTime(10_000);
    made.change({ queued: true });
    expect(made.asked).toHaveLength(0);
  });

  it("never asks OpenCode, which can only stop the step", () => {
    const made = chat();
    made.change({ working: true, queued: true, opencode: true });
    made.watcher.sent();
    expect(made.asked).toHaveLength(0);
  });

  it("lets go of the chat when the talk ends", () => {
    const made = chat();
    made.change({ working: true });
    made.watcher.sent();
    made.watcher.dispose();
    expect(made.listeners.size).toBe(0);
    made.change({ queued: true });
    made.watcher.sent();
    expect(made.asked).toHaveLength(0);
  });
});
