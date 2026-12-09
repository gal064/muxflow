import { describe, expect, it } from "vitest";

import type { SessionState } from "../store/sessionStore";
import { paneIsTerminal, paneRoute } from "./paneRoute";
import { toRouteParam } from "./routeParams";

const state = { panes: { "%1": { chatAdapterId: "claude" }, "%2": { chatAdapterId: "" } } } as unknown as Pick<SessionState, "panes">;

describe("paneRoute", () => {
  it("opens a known chat pane as its chat, and any other pane as its terminal", () => {
    expect(paneRoute(state, "%1", "$1", true)).toEqual({ pathname: "/chat/[paneId]", params: { paneId: toRouteParam("%1"), sessionId: toRouteParam("$1"), voice: "1" } });
    expect(paneRoute(state, "%2", "$1")).toEqual({ pathname: "/terminal/[paneId]", params: { paneId: toRouteParam("%2"), sessionId: toRouteParam("$1") } });
    expect(paneRoute(state, "%3", "$1").pathname).toBe("/terminal/[paneId]");
  });
});

describe("paneIsTerminal", () => {
  it("is true only for a present pane with no chat adapter", () => {
    expect(paneIsTerminal(state, "%2")).toBe(true);
    expect(paneIsTerminal(state, "%1")).toBe(false);
  });
  it("is false for a pane absent from the snapshot, so an open chat does not chase a gap between snapshots", () => {
    expect(paneIsTerminal(state, "%3")).toBe(false);
  });
});
