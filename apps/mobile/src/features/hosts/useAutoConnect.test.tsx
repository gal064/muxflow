// The cold start's own reconnect to the last host, and where it leaves the user.

import { beforeEach, describe, expect, it, vi } from "vitest";

import { render } from "../../testing/render";
import type { SavedHost } from "../../store/hostsStore";

const mocks = vi.hoisted(() => ({
  focused: true,
  pushes: [] as string[],
  dials: [] as string[],
  /** Whether a dial gets as far as `sshConnecting`, as one in the foreground does. */
  starts: true,
}));
vi.mock("expo-router", () => ({
  router: { push: (href: string) => mocks.pushes.push(href) },
  useIsFocused: () => mocks.focused,
}));
vi.mock("../../session/connectionManager", async () => {
  const { sessionStore } = await import("../../store/sessionStore");
  return {
    connectHost: async (host: SavedHost) => {
      mocks.dials.push(host.id);
      if (!mocks.starts) throw new Error("app is in the background");
      sessionStore.getState().setConnection({ state: "sshConnecting" });
    },
  };
});

const HOST: SavedHost = { id: "h1", label: "Dev box", host: "dev.local", port: 22, user: "dev", trustedHostKeyFingerprint: null, connectionEpoch: 0, lastConnectedAtMs: null };

/** A fresh process: the once-per-process flag and the stores start over. */
async function launch(lastHostId: string | null = HOST.id): Promise<void> {
  vi.resetModules();
  const { hostsStore } = await import("../../store/hostsStore");
  hostsStore.setState({ hosts: [HOST], lastHostId, hydrated: true });
  const { useAutoConnect } = await import("./useAutoConnect");
  function Screen() {
    useAutoConnect(true);
    return null;
  }
  render(<Screen />);
}

describe("useAutoConnect", () => {
  beforeEach(() => {
    mocks.focused = true;
    mocks.pushes.length = 0;
    mocks.dials.length = 0;
    mocks.starts = true;
  });

  it("reconnects to the last host and goes to /home, as a tap on its row does", async () => {
    await launch();
    expect(mocks.dials).toEqual([HOST.id]);
    expect(mocks.pushes).toEqual(["/home"]);
  });

  it("stays on Hosts with no last host, a dial refused at once, or another screen in front", async () => {
    await launch(null);
    expect(mocks.dials).toEqual([]);
    mocks.starts = false;
    await launch();
    expect(mocks.dials).toEqual([HOST.id]);
    // A screen already opened over Hosts keeps its place.
    mocks.starts = true;
    mocks.focused = false;
    await launch();
    expect(mocks.dials).toEqual([HOST.id, HOST.id]);
    expect(mocks.pushes).toEqual([]);
  });
});
