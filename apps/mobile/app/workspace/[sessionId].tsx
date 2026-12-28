import { Stack, useIsFocused, useLocalSearchParams, useRouter } from "expo-router";
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { ActivityIndicator, FlatList, Pressable, StyleSheet, Text, View } from "react-native";

import { agentDisplayName, agentsInWindow, loudestPill, windowSubtitle } from "../../src/features/agents/agentViews";
import { stripAgentStatusGlyphs } from "../../src/features/agents/agentLabels";
import { createTerminalWindow } from "../../src/features/terminal/createWindow";
import { activePaneForWindow } from "../../src/features/terminal/panes";
import { WorkspaceActionsSheet } from "../../src/features/terminal/WorkspaceActionsSheet";
import { paneRoute } from "../../src/navigation/paneRoute";
import { fromRouteParam, toRouteParam } from "../../src/navigation/routeParams";
import { getConnection, toast } from "../../src/session/connectionManager";
import { sessionStore, type Window } from "../../src/store/sessionStore";
import { ConnectionStrip } from "../../src/features/hosts/ConnectionStrip";
import { ListRow } from "../../src/ui/components/ListRow";
import { ChatIcon, FolderIcon, TerminalIcon } from "../../src/ui/components/MediaIcons";
import { StatusPill } from "../../src/ui/components/StatusPill";
import { useSession } from "../../src/ui/hooks";
import { colors, fixedChromeText, metrics, typeScale, themedStyles, useMobileTheme } from "../../src/ui/tokens";

/** How long the New-terminal row waits for the created pane to reach the topology before navigating. */
const NEW_PANE_TOPOLOGY_WAIT_MS = 3_000;

/** Workspace — design.md §9.4. */
export default function WorkspaceScreen() {
  useMobileTheme();
  const params = useLocalSearchParams<{ sessionId: string }>();
  const sessionId = fromRouteParam(params.sessionId);
  const router = useRouter();
  const state = useSession((s) => s);
  const session = sessionId ? state.sessions[sessionId] : undefined;
  const windows = Object.values(state.windows).filter((w) => w.sessionId === sessionId).sort((a, b) => a.index - b.index);
  const connected = state.connection.state === "connected";
  const [creating, setCreating] = useState(false);
  const [actionsFor, setActionsFor] = useState<Window | null>(null);
  // A chat's mark takes room at the row's left; with one in the list, every row keeps that room so the names line up.
  const anyChat = windows.some((w) => (activePaneForWindow(state, w.id)?.chatAdapterId ?? "") !== "");

  // Closing the last window closes the workspace with it; leave the empty
  // screen rather than show a workspace that no longer exists.
  // Only while focused: this screen stays mounted under a terminal or files
  // screen, and `back()` pops whichever screen is on top.
  const focused = useIsFocused();
  const sessionSeen = useRef(false);
  useEffect(() => {
    if (session) sessionSeen.current = true;
    else if (sessionSeen.current && connected && focused && router.canGoBack()) router.back();
  }, [connected, focused, router, session]);

  const openPane = useCallback((paneId: string) => {
    router.push(paneRoute(sessionStore.getState(), paneId, sessionId ?? ""));
  }, [router, sessionId]);

  const browseFiles = useCallback(() => {
    if (!sessionId) return;
    const activeWindow = windows.find((w) => w.active) ?? windows[0];
    const pane = activeWindow ? activePaneForWindow(sessionStore.getState(), activeWindow.id) : undefined;
    if (!pane) return;
    router.push({ pathname: "/files/[paneId]", params: { paneId: toRouteParam(pane.id) } });
  }, [router, sessionId, windows]);

  const newTerminal = useCallback(async () => {
    const connection = getConnection();
    if (!sessionId || !connection || creating) return;
    setCreating(true);
    try {
      const created = await createTerminalWindow(connection, sessionStore, sessionId);
      await waitForPane(created.paneId);
      openPane(created.paneId);
    } catch (error) {
      toast(`Couldn't open a terminal: ${error instanceof Error ? error.message : String(error)}`);
    } finally {
      setCreating(false);
    }
  }, [creating, openPane, sessionId]);

  return (
    <View style={styles.root}>
      <Stack.Screen options={{ title: session ? stripAgentStatusGlyphs(session.name) : "Workspace" }} />
      <ConnectionStrip />
      <ActionRow disabled={!connected} icon={<FolderIcon color={colors.accent} size={18} />} label="Browse files" onPress={browseFiles} />
      <ActionRow busy={creating} disabled={!connected || creating} icon={<TerminalIcon color={colors.accent} size={18} />} label="New terminal" onPress={() => void newTerminal()} />
      <FlatList
        data={windows}
        keyExtractor={(w) => w.id}
        renderItem={({ item }) => {
          const agents = agentsInWindow(state, item.id);
          const pane = activePaneForWindow(state, item.id);
          const chat = (pane?.chatAdapterId ?? "") !== "";
          const subtitle = windowSubtitle(chat, agents.map((a) => agentDisplayName(state, a)), pane?.currentCommand ?? "");
          const pill = loudestPill(agents);
          return (
            <ListRow
              height={metrics.windowRowHeight}
              leading={anyChat ? <View style={[styles.mark, chat && styles.chatMark]}>{chat ? <ChatIcon color={colors.accent} size={16} /> : null}</View> : undefined}
              onPress={pane ? () => openPane(pane.id) : undefined}
              onLongPress={() => setActionsFor(item)}
              subtitle={subtitle}
              title={`${item.index}: ${stripAgentStatusGlyphs(item.name)}`}
              trailing={pill ? <StatusPill state={pill} /> : undefined}
            />
          );
        }}
        style={styles.list}
      />
      <WorkspaceActionsSheet
        pin={actionsFor ? { label: actionsFor.pinned ? "Unpin terminal" : "Pin terminal", target: { kind: "window", sessionId: actionsFor.sessionId, windowId: actionsFor.id }, pinned: !actionsFor.pinned } : undefined}
        close={actionsFor ? { label: "Close terminal", target: { kind: "window", sessionId: actionsFor.sessionId, windowId: actionsFor.id } } : undefined}
        onDismiss={() => setActionsFor(null)}
        sessionId={sessionId}
        title={actionsFor ? `${actionsFor.index}: ${stripAgentStatusGlyphs(actionsFor.name)}` : undefined}
        visible={actionsFor !== null}
      />
    </View>
  );
}

function waitForPane(paneId: string): Promise<void> {
  return new Promise((resolve) => {
    if (sessionStore.getState().panes[paneId]) return resolve();
    const timer = setTimeout(() => {
      unsubscribe();
      resolve();
    }, NEW_PANE_TOPOLOGY_WAIT_MS);
    const unsubscribe = sessionStore.subscribe((s) => {
      if (s.panes[paneId]) {
        clearTimeout(timer);
        unsubscribe();
        resolve();
      }
    });
  });
}

/** 48 dp action row on `--chrome-raised` (§9.4). */
function ActionRow({ icon, label, onPress, disabled, busy }: { icon: ReactNode; label: string; onPress: () => void; disabled?: boolean; busy?: boolean }) {
  useMobileTheme();
  return (
    <Pressable accessibilityRole="button" disabled={disabled} onPress={onPress} style={({ pressed }) => [styles.action, pressed && styles.pressed, disabled && !busy && styles.disabled]}>
      <View style={styles.mark}>{icon}</View>
      <Text {...fixedChromeText} numberOfLines={1} style={styles.actionLabel}>{label}</Text>
      {busy ? <ActivityIndicator color={colors.accent} size="small" /> : null}
    </Pressable>
  );
}

const styles = themedStyles(() => StyleSheet.create({
  root: { backgroundColor: colors.chromeBg, flex: 1 },
  list: { flex: 1 },
  action: {
    alignItems: "center",
    backgroundColor: colors.chromeRaised,
    borderBottomColor: colors.chromeHairline,
    borderBottomWidth: metrics.hairlineWidth,
    flexDirection: "row",
    gap: 12,
    height: metrics.actionRowHeight,
    paddingHorizontal: 16,
  },
  pressed: { backgroundColor: colors.chromeHover },
  disabled: { opacity: 0.5 },
  /** The room a row's mark takes, the same on action and window rows. */
  mark: { alignItems: "center", height: 28, justifyContent: "center", width: 28 },
  chatMark: { backgroundColor: colors.chromeRaised, borderRadius: 7 },
  actionLabel: { color: colors.chromeInkStrong, flex: 1, fontSize: typeScale.rowTitle },
}));
