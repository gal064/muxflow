import { describe, expect, it } from "vitest";

import type { SessionState } from "../store/sessionStore";
import { paneRoute } from "./paneRoute";
import { isTerminalPinned, pinTerminal, unpinTerminal } from "./paneViewPin";
import { toRouteParam } from "./routeParams";

const state = { panes: { "%1": { chatAdapterId: "claude" }, "%2": { chatAdapterId: "" } } } as unknown as Pick<SessionState, "panes">;

describe("paneRoute", () => {
  it("opens a known chat pane as its chat, and any other pane as its terminal", () => {
    expect(paneRoute(state, "%1", "$1", true)).toEqual({ pathname: "/chat/[paneId]", params: { paneId: toRouteParam("%1"), sessionId: toRouteParam("$1"), voice: "1" } });
    expect(paneRoute(state, "%2", "$1")).toEqual({ pathname: "/terminal/[paneId]", params: { paneId: toRouteParam("%2"), sessionId: toRouteParam("$1") } });
    expect(paneRoute(state, "%3", "$1").pathname).toBe("/terminal/[paneId]");
  });

  it("opens a chat pinned to its terminal as that terminal, until the chat unpins it", () => {
    pinTerminal("%1");
    expect(isTerminalPinned("%1")).toBe(true);
    expect(paneRoute(state, "%1", "$1").pathname).toBe("/terminal/[paneId]");
    unpinTerminal("%1");
    expect(isTerminalPinned("%1")).toBe(false);
    expect(paneRoute(state, "%1", "$1").pathname).toBe("/chat/[paneId]");
  });
});
