// Pin, Snooze and Close from inside an agent's chat or terminal (the foot of Details).

import { Platform } from "react-native";
import { act } from "react-test-renderer";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { allByLabel, byLabel, isHost, press, render, rerender } from "../../../testing/render";
import { sessionStore, type Agent, type ConnectionState, type Pane, type Window } from "../../../store/sessionStore";
import { usePaneActions } from "./PaneActions";

const mocks = vi.hoisted(() => ({
  backs: 0,
  focused: true,
  closes: [] as { target: unknown; serverIdentity: string }[],
  snoozes: [] as { target: unknown; untilMs: number }[],
  toasts: [] as string[],
  closeError: undefined as Error | undefined,
  pins: [] as { target: unknown; pinned: boolean; serverIdentity: string }[],
  pinError: undefined as Error | undefined,
}));
vi.mock("expo-router", () => ({
  useRouter: () => ({ back: () => { mocks.backs += 1; }, canGoBack: () => true }),
  useIsFocused: () => mocks.focused,
}));
vi.mock("../../../session/connectionManager", () => ({ getConnection: () => ({}), toast: (text: string) => mocks.toasts.push(text) }));
vi.mock("../../terminal/closeTarget", () => ({
  closeTarget: async (_connection: unknown, target: unknown, serverIdentity: string) => {
    if (mocks.closeError) throw mocks.closeError;
    mocks.closes.push({ target, serverIdentity });
  },
  pinTarget: async (_connection: unknown, target: unknown, pinned: boolean, serverIdentity: string) => {
    if (mocks.pinError) throw mocks.pinError;
    mocks.pins.push({ target, pinned, serverIdentity });
  },
}));
vi.mock("../../history/historyRuntime", () => ({
  historyClient: { snooze: async (target: unknown, untilMs: number) => { mocks.snoozes.push({ target, untilMs }); } },
}));

const PANE: Pane = { id: "%7", sessionId: "$1", windowId: "@3", index: 0, active: true, width: 80, height: 24, left: 0, top: 0, currentPath: "/src", currentCommand: "claude", chatAdapterId: "" };

function agent(overrides: Partial<Agent> = {}): Agent {
  return {
    id: "a1", adapterId: "claude", nativeSessionId: "native-1", displayName: "a1", lifecycle: "idle", attentionKind: "",
    stateGeneration: 1n, attentionGeneration: 0n, seenGeneration: 0n, updatedAtMs: 0, lifecycleChangedAtMs: 0, attentionSeenAtMs: 0, present: true,
    route: { sessionId: "$1", sessionNameFallback: "", windowId: "@3", windowNameFallback: "", paneId: "%7", paneIndexFallback: 0, paneTitleFallback: "" },
    ...overrides,
  };
}

const WINDOW: Window = { id: "@3", sessionId: "$1", index: 0, name: "fix", active: true, pinned: false };

function seed(agents: Record<string, Agent>, window: Partial<Window> = {}, state: ConnectionState = "connected") {
  sessionStore.setState({ connection: { ...sessionStore.getState().connection, state }, serverIdentity: "server-1", panes: { "%7": PANE }, windows: { "@3": { ...WINDOW, ...window } }, agents });
}

let detailsClosed = 0;
let detailsDone: () => void = () => undefined;
function Harness() {
  const actions = usePaneActions({ paneId: "%7", title: "Fix the retry", closeDetails: () => { detailsClosed += 1; } });
  detailsDone = actions.onDetailsClosed;
  return <>{actions.footer}{actions.sheet}</>;
}

/** Lets the awaited host call and what follows it run. */
async function settle() {
  await act(async () => { await Promise.resolve(); await Promise.resolve(); });
}

beforeEach(() => {
  Object.assign(mocks, { backs: 0, focused: true, closes: [], snoozes: [], toasts: [], closeError: undefined, pins: [], pinError: undefined });
  detailsClosed = 0;
});

describe("Pin, Snooze and Close at the foot of Details", () => {
  it("pins the agent's tab against the server on screen, and stays on the screen with Details open", async () => {
    seed({ a1: agent() });
    const view = render(<Harness />);
    const pin = byLabel(view, "Pin agent");
    expect(pin.props.accessibilityState).toEqual({ disabled: false, selected: false });
    press(pin);
    await settle();
    expect(mocks.pins).toEqual([{ target: { kind: "window", sessionId: "$1", windowId: "@3" }, pinned: true, serverIdentity: "server-1" }]);
    expect(detailsClosed).toBe(0);
    expect(mocks.backs).toBe(0);
    expect(mocks.toasts).toEqual([]);
  });

  it("unpins a pinned agent's tab, drawn selected", async () => {
    seed({ a1: agent() }, { pinned: true });
    const view = render(<Harness />);
    const unpin = byLabel(view, "Unpin agent");
    expect(unpin.props.accessibilityState).toEqual({ disabled: false, selected: true });
    press(unpin);
    await settle();
    expect(mocks.pins).toEqual([{ target: { kind: "window", sessionId: "$1", windowId: "@3" }, pinned: false, serverIdentity: "server-1" }]);
  });

  it("follows the host's pin: the button flips when the window's pin changes", () => {
    seed({ a1: agent() });
    const view = render(<Harness />);
    expect(allByLabel(view, "Pin agent")).toHaveLength(1);
    act(() => sessionStore.setState({ windows: { "@3": { ...WINDOW, pinned: true } } }));
    expect(allByLabel(view, "Unpin agent")).toHaveLength(1);
  });

  it("says why a pin failed", async () => {
    seed({ a1: agent() });
    mocks.pinError = new Error("stale topology");
    const view = render(<Harness />);
    press(byLabel(view, "Pin agent"));
    await settle();
    expect(mocks.toasts).toEqual(["Couldn't pin: stale topology"]);
  });

  it("disables Pin while disconnected", () => {
    seed({ a1: agent() }, {}, "reconnecting");
    const view = render(<Harness />);
    expect(byLabel(view, "Pin agent").props.disabled).toBe(true);
  });

  it("closes the agent's pane against the server on screen, with no dialog, and goes back", async () => {
    seed({ a1: agent() });
    const view = render(<Harness />);
    press(byLabel(view, "Close agent"));
    await settle();
    expect(detailsClosed).toBe(1);
    expect(mocks.closes).toEqual([{ target: { kind: "pane", sessionId: "$1", windowId: "@3", paneId: "%7" }, serverIdentity: "server-1" }]);
    expect(mocks.backs).toBe(1);
  });

  it("stays on a screen the close failed on, and says why", async () => {
    seed({ a1: agent() });
    mocks.closeError = new Error("stale topology");
    const view = render(<Harness />);
    press(byLabel(view, "Close agent"));
    await settle();
    expect(mocks.backs).toBe(0);
    expect(mocks.toasts).toEqual(["Couldn't close: stale topology"]);
  });

  it("opens the Snooze sheet, snoozes the agent's session for the time picked, and goes back", async () => {
    seed({ a1: agent() });
    const view = render(<Harness />);
    expect(view.root.findAll((node) => isHost(node, "Modal"))).toHaveLength(0);
    press(byLabel(view, "Snooze…"));
    expect(detailsClosed).toBe(1);
    const choice = view.root.findAll((node) => isHost(node, "Pressable") && node.findAll((text) => isHost(text, "Text") && text.props.children === "In 1 hour").length > 0)[0]!;
    press(choice);
    await settle();
    expect(mocks.snoozes).toHaveLength(1);
    expect(mocks.snoozes[0]!.target).toEqual({ adapterId: "claude", nativeSessionId: "native-1" });
    expect(mocks.toasts[0]).toMatch(/^Snoozed until /);
    expect(mocks.backs).toBe(1);
  });

  it("on iOS, opens the Snooze sheet only once Details has finished closing", () => {
    seed({ a1: agent() });
    const os = Platform.OS;
    Platform.OS = "ios";
    try {
      const view = render(<Harness />);
      press(byLabel(view, "Snooze…"));
      expect(detailsClosed).toBe(1);
      expect(view.root.findAll((node) => isHost(node, "Modal"))).toHaveLength(0);
      act(() => detailsDone());
      expect(view.root.findAll((node) => isHost(node, "Modal"))).toHaveLength(1);
    } finally {
      Platform.OS = os;
    }
  });

  it("does not go back from a screen the user has already left", async () => {
    seed({ a1: agent() });
    const view = render(<Harness />);
    mocks.focused = false;
    rerender(view, <Harness />);
    press(byLabel(view, "Close agent"));
    await settle();
    expect(mocks.closes).toHaveLength(1);
    expect(mocks.backs).toBe(0);
  });

  it("offers Snooze but says why it can't while the agent works", () => {
    seed({ a1: agent({ lifecycle: "working" }) });
    const view = render(<Harness />);
    const snooze = byLabel(view, "Snooze…");
    expect(snooze.props.disabled).toBe(true);
    expect(snooze.props.accessibilityHint).toBe("It can't be snoozed while it's working.");
    expect(view.root.findAll((node) => isHost(node, "Text") && node.props.children === "It can't be snoozed while it's working.")).toHaveLength(1);
  });

  it("offers only Close terminal for a pane with no agent", () => {
    seed({});
    const view = render(<Harness />);
    expect(allByLabel(view, "Snooze…")).toHaveLength(0);
    expect(allByLabel(view, "Pin agent")).toHaveLength(0);
    expect(allByLabel(view, "Close terminal")).toHaveLength(1);
  });
});
