import { useRouter } from "expo-router";
import { useCallback, useState } from "react";

import type { HistoryEntry } from "../../../protocol/gen/history_pb";
import { paneRoute } from "../../../navigation/paneRoute";
import { toast } from "../../../session/connectionManager";
import { sessionStore } from "../../../store/sessionStore";
import { refusalText } from "../../chat/refusals";
import { waitForPane } from "../../terminal/WorkspaceActionsSheet";
import { historyClient } from "../historyRuntime";
import { entryKey } from "./HistoryView";

const RESUMED_PANE_WAIT_MS = 3_000;

/**
 * Opening a recorded session, from History or the Agents tab's Woke section:
 * a running one's pane, else a resume (which also ends a snooze) and then its
 * new pane. `busyKey` names the session being resumed.
 */
export function useResumeSession(): { busyKey: string | undefined; open: (entry: HistoryEntry) => Promise<void> } {
  const router = useRouter();
  const [busyKey, setBusyKey] = useState<string | undefined>(undefined);

  const openPane = useCallback((paneId: string, sessionId: string) => {
    router.push(paneRoute(sessionStore.getState(), paneId, sessionId));
  }, [router]);

  const open = useCallback(async (entry: HistoryEntry) => {
    if (busyKey) return;
    if (entry.running) {
      const agent = sessionStore.getState().agents[entry.agentId];
      if (agent?.present && agent.route.paneId) {
        openPane(agent.route.paneId, agent.route.sessionId);
        return;
      }
    }
    setBusyKey(entryKey(entry));
    try {
      const at = await historyClient.resume({ adapterId: entry.adapterId, nativeSessionId: entry.nativeSessionId });
      if (!at.paneId) throw new Error("The host didn't say where the session opened.");
      await waitForPane(at.paneId, RESUMED_PANE_WAIT_MS);
      openPane(at.paneId, at.sessionId);
    } catch (failure) {
      toast(`Couldn't resume: ${refusalText(failure)}`);
    } finally {
      setBusyKey(undefined);
    }
  }, [busyKey, openPane]);

  return { busyKey, open };
}
