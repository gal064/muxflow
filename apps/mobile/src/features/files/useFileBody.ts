// Loading one file for the viewer (design doc §9.7, §11.1).
//
// The root capability comes from the Files screen that pushed this one; the
// body comes from the **bulk** connection, which is the only lane the host
// serves file bodies on.

import { useCallback, useRef, useState } from "react";
import { useFocusEffect } from "expo-router";
import { useStore } from "zustand";
import { getConnection, openBulkConnection } from "../../session/connectionManager";
import { sessionStore } from "../../store/sessionStore";
import { resolveRoot, rooted, type ResolvedRoot } from "./activeRoot";
import { displayMessageFor } from "./errors";
import { readFile } from "./fileStream";
import { filesStore, terminalFileKey } from "./filesStore";
import { filePresentation, FILE_VIEWER_COPY, type FilePresentation } from "./presentation";

export type FileView =
  | { status: "loading" }
  | { status: "ready"; root: ResolvedRoot; presentation: FilePresentation }
  | { status: "error"; message: string };

export interface FileBodyResult {
  view: FileView;
  /** The `Retry` button in §9.7 step 3. */
  reload: () => void;
}

export function useFileBody(paneId: string, path: string, name: string): FileBodyResult {
  const [view, setView] = useState<FileView>({ status: "loading" });
  const connectionState = useStore(sessionStore, (state) => state.connection.state);
  const attempt = useRef<AbortController | undefined>(undefined);

  const load = useCallback(async () => {
    attempt.current?.abort();
    const controller = new AbortController();
    attempt.current = controller;
    const { signal } = controller;
    const connection = getConnection();
    if (!connection || connectionState !== "connected") {
      setView((previous) => (previous.status === "loading" ? previous : { status: "loading" }));
      return;
    }
    const identity = connection.serverIdentity;
    try {
      const state = filesStore.getState();
      const exact = state.terminalFileRoots[terminalFileKey(paneId, path)];
      const known = state.roots[paneId];
      const root = exact ?? await resolveRoot((query) => connection.request(query, { signal }), paneId, identity, known);
      if (signal.aborted) return;
      if (!exact) filesStore.getState().setRoot(root);
      const bulk = await openBulkConnection();
      if (signal.aborted) return;
      const body = await readFile(bulk.request.bind(bulk), rooted(root, path), identity, { signal });
      if (signal.aborted) return;
      finished.current = load;
      setView({ status: "ready", root, presentation: filePresentation(body, name) });
    } catch (error) {
      if (signal.aborted) return;
      setView({ status: "error", message: FILE_VIEWER_COPY.error(displayMessageFor(error)) });
    }
  }, [connectionState, name, paneId, path]);

  // Returning from a link keeps the finished viewer. Restart an interrupted read.
  const finished = useRef<typeof load | undefined>(undefined);
  useFocusEffect(useCallback(() => {
    if (finished.current !== load) void load();
    return () => attempt.current?.abort();
  }, [load]));

  const reload = useCallback(() => {
    finished.current = undefined;
    setView({ status: "loading" });
    void load();
  }, [load]);

  return { view, reload };
}
