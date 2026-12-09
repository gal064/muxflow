// Where a pane opens: straight to its chat when the phone already knows it is
// one, else its terminal, which still turns into the chat when the pane
// becomes one while it is open. A chat the person switched to its terminal is
// pinned there (paneViewPin), so this opens its terminal instead.

import type { SessionState } from "../store/sessionStore";
import { isTerminalPinned } from "./paneViewPin";
import { toRouteParam } from "./routeParams";

export function paneRoute(state: Pick<SessionState, "panes">, paneId: string, sessionId: string, voice = false) {
  const chat = (state.panes[paneId]?.chatAdapterId ?? "") !== "" && !isTerminalPinned(paneId);
  return {
    pathname: chat ? "/chat/[paneId]" : "/terminal/[paneId]",
    params: { paneId: toRouteParam(paneId), sessionId: toRouteParam(sessionId), ...(voice ? { voice: "1" } : {}) },
  };
}
