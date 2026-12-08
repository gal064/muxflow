import { expect, it, vi } from "vitest";
import { ChatTurnState } from "../../protocol/gen/chat_pb";
import { render, rerender } from "../../testing/render";
import type { ChatPane } from "./chatModel";
import { chatItems, paneFrom, PANE, SERVER, snapshotEvent, state } from "./testing";
import { useChatVoice } from "./useChatVoice";

const controller = vi.hoisted(() => ({ speakReply: vi.fn() }));
vi.mock("../voice/useVoiceMode", () => ({ useVoiceMode: () => ({ controller }) }));
vi.mock("./chatRuntime", () => ({}));
vi.mock("../../session/connectionManager", () => ({}));

function Screen({ pane, focused = true, connected = true }: { pane: ChatPane; focused?: boolean; connected?: boolean }) {
  useChatVoice({
    pane, focused, paneId: PANE, sessionId: "$1", serverIdentity: SERVER,
    voiceMode: true, connected, stopping: false,
    onStop() {}, onKeyboard() {}, dictate: async () => {},
  });
  return null;
}

it("speaks only a turn seen working on this visit, including across a reconnect", () => {
  const working = paneFrom([snapshotEvent(1n, chatItems(), { state: state({ turn: ChatTurnState.WORKING }) })]);
  const idle = { ...working, state: state({ turn: ChatTurnState.IDLE }) };
  const kept = { ...working, resyncing: true };
  const view = render(<Screen pane={kept} />);
  rerender(view, <Screen pane={{ ...working, status: "error" }} />);
  rerender(view, <Screen pane={{ ...working, status: "opening" }} />);
  rerender(view, <Screen pane={idle} />);
  expect(controller.speakReply).not.toHaveBeenCalled();

  rerender(view, <Screen pane={working} />);
  rerender(view, <Screen focused={false} pane={working} />);
  rerender(view, <Screen focused={false} pane={idle} />);
  rerender(view, <Screen pane={idle} />);
  expect(controller.speakReply).not.toHaveBeenCalled();

  rerender(view, <Screen pane={working} />);
  rerender(view, <Screen focused={false} connected={false} pane={working} />);
  rerender(view, <Screen connected={false} pane={working} />);
  rerender(view, <Screen pane={kept} />);
  rerender(view, <Screen pane={idle} />);
  expect(controller.speakReply).not.toHaveBeenCalled();

  rerender(view, <Screen pane={working} />);
  rerender(view, <Screen pane={kept} />);
  rerender(view, <Screen pane={idle} />);
  expect(controller.speakReply).toHaveBeenCalledTimes(1);
});
