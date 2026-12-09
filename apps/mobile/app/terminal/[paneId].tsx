import { Redirect, useLocalSearchParams } from "expo-router";

import { TerminalScreen } from "../../src/features/terminal/TerminalScreen";
import { fromRouteParam, toRouteParam } from "../../src/navigation/routeParams";
import { isTerminalPinned } from "../../src/navigation/paneViewPin";
import { useSession } from "../../src/ui/hooks";

/** Terminal — design.md §9.5. The agent screens' own header. A chat pane opens as its chat, unless it is pinned to this view. `voice=1` opens in voice mode. */
export default function TerminalRoute() {
  const params = useLocalSearchParams<{ paneId: string; sessionId?: string; voice?: string }>();
  const paneId = fromRouteParam(params.paneId);
  const sessionId = fromRouteParam(params.sessionId);
  const fromTopology = useSession((s) => (paneId ? s.panes[paneId]?.sessionId : undefined));
  const chat = useSession((s) => (paneId ? (s.panes[paneId]?.chatAdapterId ?? "") !== "" && !isTerminalPinned(paneId) : false));
  const resolvedSession = sessionId || fromTopology || "";
  if (!paneId) return null;
  const voice = params.voice === "1";
  if (chat) return <Redirect href={{ pathname: "/chat/[paneId]", params: { paneId: toRouteParam(paneId), sessionId: toRouteParam(resolvedSession), ...(voice ? { voice: "1" } : {}) } }} />;
  return <TerminalScreen key={`${paneId}:${resolvedSession}`} paneId={paneId} sessionId={resolvedSession} startInVoice={voice} />;
}
