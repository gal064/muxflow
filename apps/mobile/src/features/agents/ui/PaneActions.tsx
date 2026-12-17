import { useIsFocused, useRouter } from "expo-router";
import { useCallback, useRef, useState, type ReactNode } from "react";
import { Platform, Pressable, StyleSheet, Text, View } from "react-native";
import Svg, { Circle, Path } from "react-native-svg";

import { getConnection, toast } from "../../../session/connectionManager";
import { sessionStore } from "../../../store/sessionStore";
import { SnoozeIcon } from "../../../ui/components/MediaIcons";
import { useSession } from "../../../ui/hooks";
import { colors, fixedChromeText, typeScale } from "../../../ui/tokens";
import { refusalText } from "../../chat/refusals";
import { snoozeBlocked, wakeLabel } from "../../history/historyModel";
import { historyClient } from "../../history/historyRuntime";
import { SnoozeSheet } from "../../history/ui/SnoozeSheet";
import { closeTarget } from "../../terminal/closeTarget";
import { agentForPane } from "../agentViews";

export interface PaneActions {
  /** Snooze and Close, for the foot of Details. */
  footer: ReactNode;
  /** The Snooze sheet, drawn by the screen. */
  sheet: ReactNode;
  /** Details has finished closing: iOS opens the Snooze sheet only then. */
  onDetailsClosed: () => void;
}

interface SnoozeTarget {
  adapterId: string;
  nativeSessionId: string;
}

/**
 * Snooze and Close from inside the agent's chat or terminal, at the foot of
 * its Details: the same actions as the Agents list's hold sheet. Close needs
 * no dialog there either. Either one done, the screen goes back to the list.
 */
export function usePaneActions({ paneId, title, closeDetails }: { paneId: string; title: string; closeDetails: () => void }): PaneActions {
  const router = useRouter();
  const focused = useIsFocused();
  const focusedNow = useRef(focused);
  focusedNow.current = focused;
  const connected = useSession((s) => s.connection.state === "connected");
  const pane = useSession((s) => s.panes[paneId]);
  const agent = useSession((s) => agentForPane(s, paneId));
  const [snoozeFor, setSnoozeFor] = useState<SnoozeTarget | null>(null);
  // iOS cannot present a modal while another is still sliding away.
  const snoozeAfterDetails = useRef<SnoozeTarget | null>(null);

  // Only while this screen is in front: a back after the user left would pop another one.
  const leave = useCallback(() => {
    if (focusedNow.current && router.canGoBack()) router.back();
  }, [router]);

  const snooze = useCallback(() => {
    if (!agent) return;
    const target = { adapterId: agent.adapterId, nativeSessionId: agent.nativeSessionId };
    closeDetails();
    if (Platform.OS === "ios") snoozeAfterDetails.current = target;
    else setSnoozeFor(target);
  }, [agent, closeDetails]);

  const onDetailsClosed = useCallback(() => {
    const target = snoozeAfterDetails.current;
    snoozeAfterDetails.current = null;
    if (target) setSnoozeFor(target);
  }, []);

  const pick = useCallback(async (untilMs: number) => {
    const target = snoozeFor;
    setSnoozeFor(null);
    if (!target) return;
    try {
      await historyClient.snooze(target, untilMs);
      toast(`Snoozed until ${wakeLabel(untilMs, Date.now())}.`);
      leave();
    } catch (error) {
      toast(`Couldn't snooze: ${refusalText(error)}`);
    }
  }, [leave, snoozeFor]);

  const close = useCallback(async () => {
    if (!pane) return;
    const connection = getConnection();
    // The ids on screen are this server's; a newer one can reuse them.
    const serverIdentity = sessionStore.getState().serverIdentity;
    closeDetails();
    if (!connection || !serverIdentity) return;
    try {
      await closeTarget(connection, { kind: "pane", sessionId: pane.sessionId, windowId: pane.windowId, paneId }, serverIdentity);
      leave();
    } catch (error) {
      toast(`Couldn't close: ${error instanceof Error ? error.message : String(error)}`);
    }
  }, [closeDetails, leave, pane, paneId]);

  const blocked = agent ? snoozeBlocked(agent) : undefined;
  const footer = pane ? (
    <View style={styles.footer}>
      <View style={styles.buttons}>
        {agent ? (
          <FooterButton disabled={!connected || blocked !== undefined} hint={blocked} icon={(color) => <SnoozeIcon color={color} size={18} />} label="Snooze…" onPress={snooze} />
        ) : null}
        <FooterButton danger disabled={!connected} icon={(color) => <CloseIcon color={color} />} label={agent ? "Close agent" : "Close terminal"} onPress={() => void close()} />
      </View>
      {blocked ? <Text style={styles.note}>{blocked}</Text> : null}
    </View>
  ) : null;

  const sheet = (
    <SnoozeSheet
      now={Date.now()}
      onDismiss={() => setSnoozeFor(null)}
      onPick={(untilMs) => void pick(untilMs)}
      title={title}
      visible={snoozeFor !== null}
    />
  );

  return { footer, sheet, onDetailsClosed };
}

function FooterButton({ label, hint, icon, onPress, disabled, danger }: { label: string; hint?: string | undefined; icon: (color: string) => ReactNode; onPress: () => void; disabled: boolean; danger?: boolean }) {
  const color = danger ? colors.dangerInk : colors.chromeInkStrong;
  return (
    <Pressable
      accessibilityHint={hint}
      accessibilityLabel={label}
      accessibilityRole="button"
      accessibilityState={{ disabled }}
      disabled={disabled}
      onPress={onPress}
      style={({ pressed }) => [styles.button, danger && styles.danger, disabled && styles.disabled, pressed && styles.pressed]}
    >
      {icon(color)}
      <Text {...fixedChromeText} numberOfLines={1} style={[styles.label, { color }]}>{label}</Text>
    </Pressable>
  );
}

/** A cross in a circle: Close. */
function CloseIcon({ color }: { color: string }) {
  return (
    <Svg height={18} viewBox="0 0 24 24" width={18}>
      <Circle cx="12" cy="12" fill="none" r="9" stroke={color} strokeWidth="1.8" />
      <Path d="M9 9l6 6M15 9l-6 6" fill="none" stroke={color} strokeLinecap="round" strokeWidth="1.8" />
    </Svg>
  );
}

const styles = StyleSheet.create({
  footer: { borderTopColor: colors.chromeHairline, borderTopWidth: 1, gap: 8, marginTop: 4, paddingTop: 12 },
  buttons: { flexDirection: "row", gap: 10 },
  button: { alignItems: "center", borderColor: colors.chromeBorder, borderRadius: 10, borderWidth: 1, flex: 1, flexDirection: "row", gap: 8, justifyContent: "center", minHeight: 44, paddingHorizontal: 12 },
  danger: { borderColor: colors.dangerInk },
  disabled: { opacity: 0.45 },
  pressed: { opacity: 0.75 },
  label: { fontSize: typeScale.body },
  note: { color: colors.chromeDim, fontSize: typeScale.meta, lineHeight: 16 },
});
