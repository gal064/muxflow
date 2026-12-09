// §12's last row: after Android kills the process, `lastHostId` is still set,
// so a cold start reconnects on its own, once per process. Like a tap on the
// host's row (§9.1) it then goes to /home, so the user lands where they were
// going while the connection comes up; a connection that fails for good pops
// back to Hosts as a tap's does (`ConnectionChrome`'s `returnOnFailure`).
// A notification tap that launched the app waits for this connection
// (`createTapNavigator`), so its pane opens over /home, not under it: keep the
// push here, when the dial starts.

import { router, useIsFocused } from "expo-router";
import { useEffect } from "react";

import { connectHost } from "../../session/connectionManager";
import { hostsStore } from "../../store/hostsStore";
import { sessionStore } from "../../store/sessionStore";

let autoConnected = false;

export function useAutoConnect(hydrated: boolean): void {
  // Only from Hosts in front: a screen already opened over it keeps its place.
  const focused = useIsFocused();
  useEffect(() => {
    if (!hydrated || autoConnected) return;
    autoConnected = true;
    const { hosts, lastHostId } = hostsStore.getState();
    const host = hosts.find((candidate) => candidate.id === lastHostId);
    if (!host || sessionStore.getState().connection.state !== "idle") return;
    void connectHost(host).catch(() => undefined);
    // The dial starts synchronously; one refused at once (the app in the background) leaves Hosts in front.
    if (focused && sessionStore.getState().connection.state !== "idle") router.push("/home");
  }, [focused, hydrated]);
}
