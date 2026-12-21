// Exercise the actual mobile client, a second subscriber and the daemon.
// No agent credentials or user tmux sessions are involved.
import { toBinary } from "@bufbuild/protobuf";
import { expect, it, vi } from "vitest";
import { liveHostAvailability, startHostHarness } from "../../../scripts/host-harness";
import { HostConnection } from "../../protocol/HostConnection";
import { chatOpen, chatSend } from "../../protocol/requests";
import { ChatSnapshotSchema, ChatTurnState, type ChatSnapshot } from "../../protocol/gen/chat_pb";
import { createSessionStore } from "../../store/sessionStore";
import { ChatClient, createChatStore } from "./ChatClient";

it.skipIf(!liveHostAvailability().available)("reopens and reconnects to the latest answer without reloading the transcript", async () => {
  vi.stubEnv("MUXFLOW_CHAT_SCRIPTED", "1");
  const host = await startHostHarness({ isolateHome: true }).finally(() => vi.unstubAllEnvs());
  const store = createSessionStore();
  let epoch = 0;
  const snapshots: ChatSnapshot[] = [];
  let reference: ChatSnapshot | undefined;
  let finished = false;
  let firstDial = true;
  const peer = new HostConnection({
    dial: async () => host.dial(), nextConnectionEpoch: () => ++epoch, store: createSessionStore(),
    onChatEvent: ({ change }) => {
      if (change.case === "snapshot") reference = change.value;
      if (change.case === "state" && change.value.turn === ChatTurnState.IDLE) finished = true;
    },
  });
  const connection = new HostConnection({
    dial: async () => {
      if (!firstDial) return host.dial();
      firstDial = false;
      return host.transport;
    },
    nextConnectionEpoch: () => ++epoch, store,
    onChatEvent: (event) => {
      if (event.change.case === "snapshot") snapshots.push(event.change.value);
      client.onEvent(event);
    },
    onConnected: () => client.onConnected(),
  });
  const client = new ChatClient({ store: createChatStore(), getConnection: () => connection, serverIdentity: () => connection.serverIdentity });
  const ready = (check: () => boolean) => vi.waitFor(() => expect(check()).toBe(true), { interval: 10, timeout: 15_000 });
  try {
    connection.connect();
    await ready(() => connection.state === "connected");
    const paneId = Object.keys(store.getState().panes)[0]!;
    const target = { paneId, expectedServerIdentity: connection.serverIdentity };
    const release = client.acquire(paneId);
    await ready(() => snapshots.length === 1);
    const first = snapshots[0]!;
    const tool = first.items.find((i) => i.tool?.hasOutput)!;
    expect(tool.tool?.outputPreview).toEqual("");
    await client.loadTool(paneId, tool);
    expect(client.pane(paneId)?.items.find((i) => i.id === tool.id)?.tool?.outputPreview).toBeTruthy();
    release();
    peer.connect();
    await ready(() => peer.state === "connected");
    await peer.request(chatOpen(target));
    client.acquire(paneId);
    await ready(() => snapshots.length === 2);
    const idle = snapshots[1]!;
    expect(idle.baseRevision).toBe(first.revision);
    expect(idle.items).toHaveLength(0);
    expect(idle.catalog).toBeUndefined();
    connection.disconnect();
    await peer.request(chatSend(target, "demo markdown", "while-away"));
    await ready(() => finished);
    await peer.request(chatOpen(target));
    connection.connect();
    await ready(() => snapshots.length === 3);
    const patch = snapshots[2]!;
    expect(patch.baseRevision).toBe(idle.revision);
    expect(patch.items.map((i) => i.id)).toEqual(reference!.items.slice(-2).map((i) => i.id));
    expect(client.pane(paneId)?.items.at(-1)).toEqual(reference!.items.at(-1));
    expect(client.pane(paneId)?.state).toEqual(reference!.state);
    console.log("chat snapshot bytes (initial, unchanged, two changed items)",
      [first, idle, patch].map((s) => toBinary(ChatSnapshotSchema, s).length));
  } finally {
    connection.disconnect();
    peer.disconnect();
    await host.stop();
  }
});
