// A talk message never waits in the queue behind a running turn: once the
// host shows it queued, the chat's own Send now is asked for (what the chat
// screen's Stop does while a message waits), which has the agent take it at
// once and moves what the turn is running to the background. Nothing here
// knows how a provider does that.

import type { BackgroundTimer, BackgroundTimerHandle } from "../../protocol/backgroundTimer";

export interface TalkSendNowDeps {
  /** What the chat's Stop would do now: "sendNow" while a message waits behind the turn (`stopAction`). */
  action(): "none" | "sendNow" | "interrupt";
  /** A turn is running that Stop can act on (the chat screen's `canStop`). */
  working(): boolean;
  /** The chat changed. */
  subscribe(listener: () => void): () => void;
  sendNow(): Promise<void>;
  timer: () => BackgroundTimer;
  /** How long a sent message is watched for in the queue. */
  watchMs: number;
  /** After Send now is asked: how long until it may be asked again whatever the chat shows. */
  answerMs: number;
  /** And how long after the queue was read. */
  settleMs: number;
  log?(line: string): void;
}

export interface TalkSendNow {
  /** A talk message reached the host. */
  sent(): void;
  dispose(): void;
}

export function createTalkSendNow(deps: TalkSendNowDeps): TalkSendNow {
  /** A message of the talk's may be waiting behind the turn. */
  let watching: BackgroundTimerHandle | undefined;
  /**
   * Send now was asked and the queue is not known to be read yet. On Codex a
   * second one would stop the turn that answers the first, so it is not asked
   * again until the queue was read and a moment passed, the host refused, or
   * no answer came (the chat screen's rule).
   */
  let asked: BackgroundTimerHandle | undefined;
  let settling: BackgroundTimerHandle | undefined;
  let disposed = false;
  const clear = (handle: BackgroundTimerHandle | undefined): undefined => {
    if (handle !== undefined) deps.timer().clear(handle);
    return undefined;
  };
  const answered = (): void => {
    asked = clear(asked);
    settling = clear(settling);
    check();
  };
  function check(): void {
    if (disposed) return;
    const action = deps.action();
    if (asked !== undefined) {
      if (action !== "sendNow" && settling === undefined) settling = deps.timer().set(deps.settleMs, answered);
      return;
    }
    if (watching === undefined) return;
    const working = deps.working();
    // Only a running turn is cut short, as on the chat screen: one waiting for an answer keeps the message until it goes on.
    if (action === "sendNow" && working) {
      watching = clear(watching);
      asked = deps.timer().set(deps.answerMs, answered);
      deps.log?.("talk send now");
      deps.sendNow().catch(() => {
        // Refused (the step cannot be cut short, or the queue was read first): the message is answered when the step ends.
        deps.log?.("talk send now refused");
        answered();
      });
      return;
    }
    // No turn and nothing waiting: the message began a turn of its own.
    if (action !== "sendNow" && !working) watching = clear(watching);
  }
  const unsubscribe = deps.subscribe(check);
  return {
    sent() {
      if (disposed) return;
      watching = clear(watching);
      watching = deps.timer().set(deps.watchMs, () => {
        watching = undefined;
      });
      check();
    },
    dispose() {
      disposed = true;
      unsubscribe();
      watching = clear(watching);
      asked = clear(asked);
      settling = clear(settling);
    },
  };
}
