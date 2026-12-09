// Where a pane opens: straight to its chat when the phone already knows it is
// one, else its terminal, which turns into the chat when the pane becomes one
// while it is open. The Chat and Terminal header toggles swap the pane at the
// host, so the wire's truth is all this needs.

import type { SessionState } from "../store/sessionStore";
import { toRouteParam } from "./routeParams";

export function paneRoute(state: Pick<SessionState, "panes">, paneId: string, sessionId: string, voice = false) {
  const chat = (state.panes[paneId]?.chatAdapterId ?? "") !== "";
  return {
    pathname: chat ? "/chat/[paneId]" : "/terminal/[paneId]",
    params: { paneId: toRouteParam(paneId), sessionId: toRouteParam(sessionId), ...(voice ? { voice: "1" } : {}) },
  };
}
