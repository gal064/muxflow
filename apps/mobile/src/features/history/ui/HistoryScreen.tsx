import { useFocusEffect } from "expo-router";
import { useCallback, useEffect, useMemo, useState } from "react";
import { useStore } from "zustand";

import { useSession } from "../../../ui/hooks";
import { historyRows } from "../historyModel";
import { historyClient, historyStore } from "../historyRuntime";
import { HistoryView } from "./HistoryView";
import { useResumeSession } from "./useResumeSession";

/** History: every session the host has seen; a tap opens a running one or resumes the rest. */
export function HistoryScreen() {
  const entries = useStore(historyStore, (s) => s.entries);
  const loaded = useStore(historyStore, (s) => s.loaded);
  const error = useStore(historyStore, (s) => s.error);
  const adapters = useSession((s) => s.adapters);
  const connected = useSession((s) => s.connection.state === "connected");
  const [query, setQuery] = useState("");
  const [now, setNow] = useState(() => Date.now());
  const { busyKey, open } = useResumeSession();

  // Lists again on open, so the screen never starts from a stale list.
  useFocusEffect(useCallback(() => historyClient.watch(), []));
  // Relative times ("14:05", "yesterday") move on while the screen stays open.
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 60_000);
    return () => clearInterval(timer);
  }, []);

  const providerName = useCallback((adapterId: string) => adapters.find((adapter) => adapter.id === adapterId)?.displayName ?? adapterId, [adapters]);
  const rows = useMemo(() => historyRows(entries, query, providerName), [entries, providerName, query]);

  return (
    <HistoryView
      busyKey={busyKey}
      error={connected ? error : "Not connected. History comes back when the phone reconnects."}
      loading={connected && !loaded}
      now={now}
      onOpen={(entry) => void open(entry)}
      onQuery={setQuery}
      query={query}
      rows={connected ? rows : []}
      total={connected ? entries.length : 0}
    />
  );
}
