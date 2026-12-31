// Starts §13. Called once, from `session/appWiring.ts::wireApp`.
//
// This is the only file in the feature that touches expo-notifications,
// expo-router or react-native; everything it wires together is testable
// without them.

import { router } from "expo-router";
import { AppState, Platform } from "react-native";

import { createExpoNotificationHost, installForegroundPresentation } from "./expoHost";
import { notificationAttention } from "./attention";
import { createAgentNotifier } from "./notifier";
import { createPermissionFlow } from "./permissionFlow";
import { notificationsUiStore } from "./permissionStore";
import { connectionMarkSeenSink, createTapMarkSeen, createTapNavigator, type TerminalRoute } from "./taps";
import { backgroundSleep } from "../../session/backgroundTimer";
import { onAgentTransition } from "../../session/connectionManager";
import { log } from "../../session/log";
import { sessionStore } from "../../store/sessionStore";
import { talkingWith, talkStore } from "../talk/talkRuntime";

let started = false;
const tapNavigator = createTapNavigator({
  navigate: openTerminal,
  serverIdentity: () => sessionStore.getState().serverIdentity,
  log,
});

/** Called by the root layout once it has mounted: a launch tap opens its pane now. */
export function notificationsNavigatorReady(): void {
  tapNavigator.ready();
}

export function startNotifications(): void {
  if (started) return;
  started = true;
  const platform = Platform.OS === "ios" ? "ios" : "android";
  const host = createExpoNotificationHost(platform);
  notificationAttention.setAppActive(AppState.currentState === "active");
  installForegroundPresentation(platform);
  // §13: the channel exists from first launch, whether or not a host is added.
  void host.ensureChannel().catch(reportFailure("channel"));

  createAgentNotifier({
    host,
    getState: () => sessionStore.getState(),
    subscribe: (listener) => sessionStore.subscribe(listener),
    onAgentTransition,
    appInForeground: () => AppState.currentState === "active",
    viewedAgentId: () => notificationAttention.viewedAgentId(),
    talkingWith: (paneId) => talkingWith(talkStore.getState().active, sessionStore.getState().serverIdentity, paneId),
    // Android uses native background wakes. iOS uses JS timers while active;
    // suspended delivery needs the separate push milestone.
    sleep: backgroundSleep,
    log,
  }).start();

  const markSeen = createTapMarkSeen(connectionMarkSeenSink);
  host.onTap((target) => {
    tapNavigator.open(target);
    // Held, not dropped, when there is no connection or it is another host's:
    // it flushes if that host comes back.
    markSeen.request(target);
  });

  const permission = createPermissionFlow({
    host,
    setPermission: (outcome) => {
      log(`notifications permission=${outcome}`);
      notificationsUiStore.getState().setPermission(outcome);
    },
  });
  let wasConnected = false;
  sessionStore.subscribe((state) => {
    const connected = state.connection.state === "connected";
    if (connected === wasConnected) return;
    wasConnected = connected;
    if (!connected) return;
    // A tap that cold-started the app had no connection to acknowledge on,
    // and no host to check its pane against.
    markSeen.flush();
    tapNavigator.connected();
    void permission.onConnected().catch(reportFailure("permission"));
  });
  AppState.addEventListener("change", (next) => {
    notificationAttention.setAppActive(next === "active");
    if (next === "active") void permission.onAppActive().catch(reportFailure("permission"));
  });
}

function openTerminal(route: TerminalRoute): void {
  try {
    router.navigate(route);
  } catch (error: unknown) {
    log(`notifications tap.navigate.failed ${error instanceof Error ? error.message : String(error)}`);
  }
}

function reportFailure(what: string): (error: unknown) => void {
  return (error) => log(`notifications ${what}.failed ${error instanceof Error ? error.message : String(error)}`);
}
