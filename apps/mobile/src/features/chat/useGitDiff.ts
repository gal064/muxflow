// Reads one file's diff for the diff screen, the way the desktop's diff tab
// does: GIT_DIFF on the control lane, under the pane's active root. The
// repository and the side come from the edit row that opened the screen.

import { useCallback, useEffect, useRef, useState } from "react";
import { useStore } from "zustand";

import type { GitDiffTarget, Request, Response } from "../../protocol/gen/envelope_pb";
import { gitDiff, newOperationId } from "../../protocol/requests";
import { getConnection } from "../../session/connectionManager";
import { sessionStore } from "../../store/sessionStore";
import { resolveRoot, type ResolvedRoot } from "../files/activeRoot";
import { displayMessageFor } from "../files/errors";
import { filesStore } from "../files/filesStore";
import { DIFF_COPY, diffShown, type DiffPlace, type DiffShown } from "./chatDiff";

export type DiffView = { status: "loading" } | { status: "ready"; shown: DiffShown } | { status: "error"; message: string };

/** What a read needs from a connection. `HostConnection` is one. */
export interface DiffConnection {
  readonly serverIdentity: string;
  request(request: Request): Promise<Response>;
}

/** The diff at `place`, under the pane's root, as the screen shows it. */
export async function readDiff(connection: DiffConnection, paneId: string, known: ResolvedRoot | undefined, place: DiffPlace): Promise<{ root: ResolvedRoot; shown: DiffShown }> {
  const request = connection.request.bind(connection);
  const identity = connection.serverIdentity;
  const root = await resolveRoot(request, paneId, identity, known);
  const path = new TextEncoder().encode(place.path);
  const response = await request(gitDiff(newOperationId(), root.root, root.rootToken, identity, place.repositoryId, path, place.target));
  const diff = response.git?.diff;
  if (!diff) throw new Error("The host answered without a diff.");
  return { root, shown: diffShown(diff) };
}

export function useGitDiff(paneId: string, repositoryId: string, path: string, target: GitDiffTarget): { view: DiffView; reload: () => void } {
  const [view, setView] = useState<DiffView>({ status: "loading" });
  const connected = useStore(sessionStore, (state) => state.connection.state === "connected");
  const attempt = useRef(0);

  const load = useCallback(async () => {
    const token = ++attempt.current;
    const connection = getConnection();
    // Read once the phone is connected again.
    if (!connection || !connected) return;
    try {
      const read = await readDiff(connection, paneId, filesStore.getState().roots[paneId], { repositoryId, path, target });
      if (token !== attempt.current) return;
      filesStore.getState().setRoot(read.root);
      setView({ status: "ready", shown: read.shown });
    } catch (error) {
      if (token === attempt.current) setView({ status: "error", message: DIFF_COPY.error(displayMessageFor(error)) });
    }
  }, [connected, paneId, path, repositoryId, target]);

  useEffect(() => {
    void load();
  }, [load]);

  const reload = useCallback(() => {
    setView({ status: "loading" });
    void load();
  }, [load]);

  return { view, reload };
}
