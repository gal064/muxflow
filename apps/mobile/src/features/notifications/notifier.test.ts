import { beforeEach, describe, expect, it } from "vitest";

import type { AgentNotification, NotificationHost } from "./host";
import { createNotificationAttention } from "./attention";
import { createAgentNotifier, type AgentNotifier } from "./notifier";
import { initialSessionState, type Agent, type AgentTransition, type SessionState } from "../../store/sessionStore";

function agent(overrides: Partial<Agent> = {}): Agent {
  return {
    id: "a1",
    adapterId: "claude-code",
    nativeSessionId: "",
    displayName: "Claude",
    lifecycle: "working",
    attentionKind: "",
    stateGeneration: 1n,
    attentionGeneration: 0n,
    seenGeneration: 0n,
    updatedAtMs: 0,
    lifecycleChangedAtMs: 0,
    attentionSeenAtMs: 0,
    present: true,
    route: { sessionId: "$1", sessionNameFallback: "", windowId: "@1", windowNameFallback: "", paneId: "%1", paneIndexFallback: 0, paneTitleFallback: "" },
    ...overrides,
  };
}

const blocked = (overrides: Partial<Agent> = {}) =>
  agent({ lifecycle: "blocked", attentionKind: "blocked", attentionGeneration: 2n, ...overrides });
const completed = (overrides: Partial<Agent> = {}) =>
  agent({ lifecycle: "idle", attentionKind: "completed", attentionGeneration: 2n, ...overrides });

/** A tray keyed by tag, the way Android keys notifications by tag. */
function fakeHost() {
  const presented: AgentNotification[] = [];
  const cancelled: string[] = [];
  const tray = new Map<string, AgentNotification>();
  const host: NotificationHost = {
    ensureChannel: async () => {},
    getPermission: async () => "granted",
    requestPermission: async () => "granted",
    present: async (notification) => {
      presented.push(notification);
      tray.set(notification.tag, notification);
    },
    cancel: async (tag) => {
      cancelled.push(tag);
      tray.delete(tag);
    },
    onTap: () => () => {},
  };
  return { host, presented, cancelled, tray };
}

/** A store stand-in: the state is set outright and `emit()` is the subscription. */
function harness(options: { foreground?: boolean; viewedAgentId?: string | (() => string | undefined); talkPaneId?: string; log?: (line: string) => void } = {}) {
  const platform = fakeHost();
  let state: SessionState = { ...initialSessionState(), connection: { state: "connected", attempt: 0 }, serverIdentity: "tmux:/s:1" };
  // A virtual clock: the post-settle guard is asserted, never waited on.
  let clock = 1_000;
  const slept: number[] = [];
  const storeListeners = new Set<() => void>();
  const transitionListeners = new Set<(transition: AgentTransition) => void>();
  const notifier: AgentNotifier = createAgentNotifier({
    host: platform.host,
    getState: () => state,
    subscribe: (listener) => {
      storeListeners.add(listener);
      return () => storeListeners.delete(listener);
    },
    onAgentTransition: (listener) => {
      transitionListeners.add(listener);
      return () => transitionListeners.delete(listener);
    },
    appInForeground: () => options.foreground ?? false,
    talkingWith: (paneId) => paneId === options.talkPaneId,
    viewedAgentId: () => typeof options.viewedAgentId === "function" ? options.viewedAgentId() : options.viewedAgentId,
    now: () => clock,
    log: options.log,
    sleep: async (ms) => {
      slept.push(ms);
      clock += ms;
    },
  });
  notifier.start();

  const setState = (patch: Partial<SessionState>): void => {
    state = { ...state, ...patch };
    for (const listener of storeListeners) listener();
  };
  const put = (...agents: Agent[]): void => {
    setState({ agents: { ...state.agents, ...Object.fromEntries(agents.map((a) => [a.id, a])) } });
  };
  const transition = async (prev: Agent | undefined, next: Agent): Promise<void> => {
    state = { ...state, agents: { ...state.agents, [next.id]: next } };
    for (const listener of transitionListeners) listener({ prev, next });
    for (const listener of storeListeners) listener();
    await notifier.settled();
  };
  const settle = async (): Promise<void> => {
    await notifier.settled();
  };
  const advance = (ms: number): void => {
    clock += ms;
  };
  return { ...platform, notifier, setState, put, transition, settle, slept, advance, state: () => state };
}

describe("agent notifier (§13)", () => {
  let h: ReturnType<typeof harness>;
  beforeEach(() => {
    h = harness();
  });

  it("posts §13's exact title and body when an agent becomes blocked", async () => {
    h.setState({
      sessions: { $1: { id: "$1", name: "dev-app", windowCount: 1, order: 0, pinned: false } },
      windows: { "@1": { id: "@1", sessionId: "$1", index: 0, name: "⠦ Fix tests", active: true, pinned: false } },
    });
    await h.transition(agent(), blocked());
    expect(h.presented).toEqual([{
      tag: "a1",
      title: "dev-app · Fix tests",
      body: "Needs your input",
      data: { agentId: "a1", paneId: "%1", sessionId: "$1", attentionGeneration: "2", serverIdentity: "tmux:/s:1" },
    }]);
  });

  it("falls back to the route's workspace name when the topology has no session", async () => {
    await h.transition(agent(), blocked({ route: { ...agent().route, sessionNameFallback: "muxflow", windowNameFallback: "Review rollout" } }));
    expect(h.presented[0]?.title).toBe("muxflow · Review rollout");
  });

  it("posts `Finished` for the working → idle completion", async () => {
    await h.transition(agent({ lifecycle: "working", attentionGeneration: 1n }), completed());
    expect(h.presented).toHaveLength(1);
    expect(h.presented[0]?.body).toBe("Finished");
  });

  it("does not fill diagnostics with routine non-notification transitions", async () => {
    const lines: string[] = [];
    const quiet = harness({ log: (line) => lines.push(line) });

    await quiet.transition(agent(), agent({ stateGeneration: 2n }));

    expect(lines).toEqual([]);
  });

  it("retains diagnostics for actionable notification suppression", async () => {
    const lines: string[] = [];
    const focused = harness({ foreground: true, log: (line) => lines.push(line) });
    focused.setState({ focusedPaneId: "%1" });

    await focused.transition(agent(), blocked());

    expect(lines).toEqual(["notifications skip agent=a1 reason=focused"]);
  });

  describe("step 4, what was already waiting when we arrived", () => {
    // The floor is per agent and comes from a snapshot, because the host's
    // `notification_watermark` is a global store generation and its
    // `attention_generation` is a per-agent counter — see `reconcileBaseline`.
    const snapshot = (agents: Agent[], watermark: bigint) => ({
      agents: Object.fromEntries(agents.map((a) => [a.id, a])),
      notificationWatermark: watermark,
    });

    it("stays quiet for attention that was already there on the first snapshot", async () => {
      const already = blocked({ attentionGeneration: 2n });
      h.setState(snapshot([already], 47n));
      await h.transition(undefined, already);
      expect(h.presented).toHaveLength(0);
    });

    it("posts when that agent's attention advances afterwards", async () => {
      h.setState(snapshot([blocked({ attentionGeneration: 2n })], 47n));
      await h.transition(undefined, blocked({ attentionGeneration: 2n }));
      await h.transition(blocked({ attentionGeneration: 2n }), blocked({ attentionGeneration: 3n }));
      expect(h.presented).toHaveLength(1);
    });

    it("is not raised by a later snapshot, so a disconnect does not swallow attention", async () => {
      h.setState(snapshot([agent({ attentionGeneration: 2n })], 47n));
      await h.transition(undefined, agent({ attentionGeneration: 2n }));
      // Offline; the agent blocked meanwhile. The reconnect snapshot carries a
      // much larger global watermark and a per-agent generation of 3.
      const now = blocked({ attentionGeneration: 3n });
      h.setState(snapshot([now], 91n));
      await h.transition(undefined, now);
      expect(h.presented).toHaveLength(1);
      expect(h.presented[0]?.body).toBe("Needs your input");
    });

    it("gives an agent first seen in an event no floor at all", async () => {
      h.setState(snapshot([], 47n));
      await h.transition(undefined, blocked({ attentionGeneration: 1n }));
      expect(h.presented).toHaveLength(1);
    });
  });

  it("posts once per (agent, generation), even when the same state is replayed (step 5)", async () => {
    const first = blocked();
    await h.transition(agent(), first);
    // A reconciling snapshot re-delivers the same record with a stale `prev`.
    await h.transition(agent(), blocked());
    expect(h.presented).toHaveLength(1);
  });

  it("coalesces: a newer generation replaces the older notification under one tag", async () => {
    await h.transition(agent(), blocked({ attentionGeneration: 2n }));
    // Answered on the desktop, then blocked again.
    await h.transition(blocked({ attentionGeneration: 2n, seenGeneration: 2n }), blocked({ attentionGeneration: 3n, seenGeneration: 2n }));
    expect(h.presented.map((n) => n.tag)).toEqual(["a1", "a1"]);
    expect(h.presented.map((n) => n.data.attentionGeneration)).toEqual(["2", "3"]);
    expect([...h.tray.keys()]).toEqual(["a1"]);
    expect(h.tray.get("a1")?.data.attentionGeneration).toBe("3");
  });

  it("keeps agents apart: one tag each", async () => {
    await h.transition(agent(), blocked());
    await h.transition(agent({ id: "a2" }), blocked({ id: "a2", displayName: "Codex" }));
    expect([...h.tray.keys()].sort()).toEqual(["a1", "a2"]);
  });

  describe("step 6, the focused pane", () => {
    it("stays quiet for the pane on screen while the app is in the foreground", async () => {
      const front = harness({ foreground: true });
      front.setState({ focusedPaneId: "%1" });
      await front.transition(agent(), blocked());
      expect(front.presented).toHaveLength(0);
    });

    it("still posts for that pane when the app is in the background", async () => {
      const back = harness({ foreground: false });
      back.setState({ focusedPaneId: "%1" });
      await back.transition(agent(), blocked());
      expect(back.presented).toHaveLength(1);
    });

    it("posts for another pane even in the foreground", async () => {
      const front = harness({ foreground: true });
      front.setState({ focusedPaneId: "%9" });
      await front.transition(agent(), blocked());
      expect(front.presented).toHaveLength(1);
    });
  });

  describe("step 6, a viewed agent outside its Terminal", () => {
    it.each([blocked(), completed()])("stays quiet for the exact agent on its Voice screen", async (next) => {
      const voice = harness({ foreground: true, viewedAgentId: "a1" });
      await voice.transition(agent({ attentionGeneration: 1n }), next);
      expect(voice.presented).toHaveLength(0);
    });

    it("still posts for every other agent", async () => {
      const voice = harness({ foreground: true, viewedAgentId: "a1" });
      await voice.transition(agent({ id: "a2", attentionGeneration: 1n }), blocked({ id: "a2" }));
      expect(voice.presented).toHaveLength(1);
      expect(voice.presented[0]?.tag).toBe("a2");
    });

    it("still posts for the viewed agent when the app is in the background", async () => {
      const voice = harness({ foreground: false, viewedAgentId: "a1" });
      await voice.transition(agent(), blocked());
      expect(voice.presented).toHaveLength(1);
    });

    it("posts again after the Voice focus cleanup runs on blur or unmount", async () => {
      const attention = createNotificationAttention();
      const clearVoiceFocus = attention.focusAgent("a1");
      const voice = harness({ foreground: true, viewedAgentId: () => attention.viewedAgentId() });

      await voice.transition(agent({ attentionGeneration: 1n }), blocked({ attentionGeneration: 2n }));
      clearVoiceFocus();
      await voice.transition(blocked({ attentionGeneration: 2n }), completed({ attentionGeneration: 3n }));

      expect(voice.presented).toHaveLength(1);
      expect(voice.presented[0]?.body).toBe("Finished");
    });
  });

  describe("step 6, the agent a talk is with", () => {
    it("does not post Finished for it, with the phone locked or the app in front", async () => {
      for (const foreground of [false, true]) {
        const talk = harness({ foreground, talkPaneId: "%1" });
        await talk.transition(agent({ attentionGeneration: 1n }), completed({ attentionGeneration: 2n }));
        expect(talk.presented).toHaveLength(0);
      }
    });

    it("still posts when it needs the user's input", async () => {
      const talk = harness({ talkPaneId: "%1" });
      await talk.transition(agent(), blocked());
      expect(talk.presented.map((posted) => posted.body)).toEqual(["Needs your input"]);
    });

    it("still posts Finished for every other agent", async () => {
      const talk = harness({ talkPaneId: "%9" });
      await talk.transition(agent({ attentionGeneration: 1n }), completed({ attentionGeneration: 2n }));
      expect(talk.presented.map((posted) => posted.body)).toEqual(["Finished"]);
    });

    it("posts the next Finished once the talk has ended", async () => {
      let talkPaneId: string | undefined = "%1";
      const talk = harness({ get talkPaneId() { return talkPaneId; } });
      await talk.transition(agent({ attentionGeneration: 1n }), completed({ attentionGeneration: 2n }));
      talkPaneId = undefined;
      await talk.transition(completed({ attentionGeneration: 2n }), completed({ attentionGeneration: 3n }));
      expect(talk.presented.map((posted) => posted.body)).toEqual(["Finished"]);
    });
  });

  describe("cancelling", () => {
    it("cancels by tag once the agent is marked seen", async () => {
      await h.transition(agent(), blocked());
      expect(h.cancelled).toEqual([]);
      h.put(blocked({ seenGeneration: 2n }));
      await h.settle();
      expect(h.cancelled).toEqual(["a1"]);
      expect(h.tray.size).toBe(0);
    });

    it("lets a post reach the status bar before cancelling it", async () => {
      // `present()` resolves before `notify` runs natively; a cancel that
      // overtook it would leave the notification up with no way to re-post.
      await h.transition(agent(), blocked());
      h.put(blocked({ seenGeneration: 2n }));
      await h.settle();
      expect(h.slept).toEqual([750]);
      expect(h.cancelled).toEqual(["a1"]);
    });

    it("does not delay a cancel for a notification that has been up a while", async () => {
      await h.transition(agent(), blocked());
      h.advance(5_000);
      h.put(blocked({ seenGeneration: 2n }));
      await h.settle();
      expect(h.slept).toEqual([]);
      expect(h.cancelled).toEqual(["a1"]);
    });

    it("cancels when a blocked agent goes back to work without being seen", async () => {
      await h.transition(agent(), blocked());
      h.put(blocked({ lifecycle: "working" }));
      await h.settle();
      expect(h.cancelled).toEqual(["a1"]);
    });

    it("cancels when a connected host retires the agent", async () => {
      await h.transition(agent(), blocked());
      h.setState({ agents: {} });
      await h.settle();
      expect(h.cancelled).toEqual(["a1"]);

      const gone = harness();
      await gone.transition(agent(), blocked());
      gone.put(blocked({ present: false }));
      await gone.settle();
      expect(gone.cancelled).toEqual(["a1"]);
    });

    it("survives a reconnect: an unread notification is neither cancelled nor lost", async () => {
      await h.transition(agent(), blocked());
      expect(h.presented).toHaveLength(1);

      // §7.2 reconnect, exactly as HostConnection drives it: the map is cleared
      // while the connection is down, then the snapshot refills it.
      h.setState({ connection: { state: "reconnecting", attempt: 1 } });
      h.setState({ agents: {} });
      await h.settle();
      expect(h.cancelled).toEqual([]);
      expect(h.tray.has("a1")).toBe(true);

      h.setState({ agents: { a1: blocked() }, connection: { state: "connected", attempt: 0 } });
      await h.transition(undefined, blocked());
      await h.settle();
      // Step 5 keeps it from being posted twice, and the sweep leaves it alone.
      expect(h.presented).toHaveLength(1);
      expect(h.cancelled).toEqual([]);
      expect(h.tray.has("a1")).toBe(true);

      // The agent is still cancellable once the reconnected host says so.
      h.put(blocked({ seenGeneration: 2n }));
      await h.settle();
      expect(h.cancelled).toEqual(["a1"]);
    });

    it("leaves the notification alone while the host is disconnected", async () => {
      await h.transition(agent(), blocked());
      h.setState({ connection: { state: "idle", attempt: 0 }, agents: {} });
      await h.settle();
      expect(h.cancelled).toEqual([]);
    });

    it("keeps a `Finished` notification while the agent sits idle, and drops it when seen", async () => {
      await h.transition(agent({ attentionGeneration: 1n }), completed());
      h.put(completed());
      await h.settle();
      expect(h.cancelled).toEqual([]);
      h.put(completed({ seenGeneration: 2n }));
      await h.settle();
      expect(h.cancelled).toEqual(["a1"]);
    });

    it("cancels once, not on every later store change", async () => {
      await h.transition(agent(), blocked());
      h.put(blocked({ seenGeneration: 2n }));
      h.put(blocked({ seenGeneration: 2n }));
      await h.settle();
      expect(h.cancelled).toEqual(["a1"]);
      expect(h.notifier.outstandingTags()).toEqual([]);
    });

    it("does not cancel a blocked notification that had nothing unseen behind it", async () => {
      // §13 step 3's second branch: a fresh `blocked` lifecycle with no
      // attention advance. `needsAttention` is already false, and the
      // notification must survive its own posting.
      const seen = blocked({ attentionGeneration: 4n, seenGeneration: 4n });
      await h.transition(agent({ attentionGeneration: 4n, seenGeneration: 4n }), seen);
      expect(h.presented).toHaveLength(1);
      h.put(seen);
      await h.settle();
      expect(h.cancelled).toEqual([]);
    });
  });

  it("re-arms after a post fails, rather than swallowing the generation", async () => {
    const failing = harness();
    let fail = true;
    const present = failing.host.present.bind(failing.host);
    failing.host.present = async (notification) => {
      if (fail) throw new Error("no permission");
      await present(notification);
    };
    await failing.transition(agent(), blocked());
    expect(failing.presented).toHaveLength(0);
    expect(failing.notifier.outstandingTags()).toEqual([]);

    fail = false;
    await failing.transition(agent(), blocked());
    expect(failing.presented).toHaveLength(1);
  });

  it("suppresses a replayed older generation (step 5)", async () => {
    await h.transition(agent(), blocked({ attentionGeneration: 5n }));
    await h.transition(agent(), blocked({ attentionGeneration: 3n }));
    expect(h.presented).toHaveLength(1);
  });

  it("stops listening after stop()", async () => {
    h.notifier.stop();
    await h.transition(agent(), blocked());
    expect(h.presented).toHaveLength(0);
  });
});
