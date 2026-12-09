// §13: "Tap on a notification: open the app to `/terminal/{paneId}` and call
// `agentMarkSeen(agentId, attentionGeneration)`."
//
// Both halves have to survive a cold start, where the tap is what launched the
// process: the route is pushed once the navigator exists and the host is
// known (`createTapNavigator`), and the mark-seen waits for a connection
// rather than being dropped on the floor.

import type { TapTarget } from "./payload";
import { toRouteParam } from "../../navigation/routeParams";
import { agentMarkSeen } from "../../protocol/requests";
import { getConnection } from "../../session/connectionManager";
import { log } from "../../session/log";

export interface TerminalRoute {
  pathname: "/terminal/[paneId]";
  /** `sessionId` travels too: on a cold start the topology has not arrived yet
   * and the route would otherwise have no session to attach to (§9.5).
   * Both are `toRouteParam`-encoded, like every pushed param. */
  params: { paneId: string; sessionId: string };
}

export function terminalRoute(target: TapTarget): TerminalRoute {
  return { pathname: "/terminal/[paneId]", params: { paneId: toRouteParam(target.paneId), sessionId: toRouteParam(target.sessionId) } };
}

export interface TapNavigator {
  open(target: TapTarget): void;
  /** Called once the root layout has mounted and `router` can navigate. */
  ready(): void;
  /** Called when a connection reaches `connected`. */
  connected(): void;
}

export interface TapNavigatorOptions {
  navigate: (route: TerminalRoute) => void;
  /** The tmux server this app last connected to; empty before the first connection. */
  serverIdentity: () => string;
  log: (line: string) => void;
}

/**
 * A tap that cold-started the app is read while `app/_layout.tsx` is still
 * loading: expo-router's `router` throws until the root layout's first commit
 * binds it, and no host has said which tmux server it is. `%12` exists on every
 * server, and the launch connect dials the last host, which need not be the
 * one that posted the notification. So the newest such tap waits for both,
 * then opens only if its host is the one connected. A warm tap on a known host
 * opens at once; its terminal attaches when the connection is up.
 */
export function createTapNavigator(options: TapNavigatorOptions): TapNavigator {
  let routerReady = false;
  let held: TapTarget | undefined;
  const tryOpen = (): void => {
    const target = held;
    const identity = options.serverIdentity();
    if (!target || !routerReady || !identity) return;
    held = undefined;
    const sameHost = !target.serverIdentity || target.serverIdentity === identity;
    options.log(`notifications tap agent=${target.agentId} pane=${target.paneId} outcome=${sameHost ? "navigate" : "ignored-other-host"}`);
    if (sameHost) options.navigate(terminalRoute(target));
  };
  return {
    open(target) {
      held = target;
      tryOpen();
      if (held === target) options.log(`notifications tap agent=${target.agentId} pane=${target.paneId} outcome=held`);
    },
    ready() {
      routerReady = true;
      tryOpen();
    },
    connected: tryOpen,
  };
}

/** Sends one mark-seen. `false` means "no connection to send it on, hold it". */
export type MarkSeenSink = (target: TapTarget) => boolean;

export interface TapMarkSeen {
  request(target: TapTarget): void;
  /** Called when a connection reaches `connected`. */
  flush(): void;
  pending(): number;
}

/**
 * Deliberately not `agents/markSeen.ts::markSeenIfNeeded`: that one needs the
 * `Agent` record and gives up when there is no connection, and a tap has
 * neither — the store may not have the agent yet, and the generation to
 * acknowledge is the one the notification was posted for, not whatever the
 * store later holds.
 */
export function createTapMarkSeen(send: MarkSeenSink): TapMarkSeen {
  // Keyed by agent: only the newest generation per agent is worth sending.
  const held = new Map<string, TapTarget>();
  return {
    request(target) {
      if (!send(target)) held.set(target.agentId, target);
    },
    flush() {
      for (const [agentId, target] of [...held]) {
        if (send(target)) held.delete(agentId);
      }
    },
    pending() {
      return held.size;
    },
  };
}

export const connectionMarkSeenSink: MarkSeenSink = (target) => {
  const connection = getConnection();
  if (!connection || connection.state !== "connected") return false;
  // A held tap must not be flushed at whichever host happens to be connected
  // next: agent ids are hashed with the server identity, so it would be a
  // no-op there and stay unacknowledged here.
  if (target.serverIdentity && connection.serverIdentity !== target.serverIdentity) return false;
  connection
    .request(agentMarkSeen(target.agentId, target.attentionGeneration, connection.serverIdentity))
    .catch((error: unknown) => {
      log(`notifications markSeen.failed agent=${target.agentId} pane=${target.paneId} ${error instanceof Error ? error.message : String(error)}`);
    });
  return true;
};
