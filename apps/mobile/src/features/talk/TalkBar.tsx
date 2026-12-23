import { router, useGlobalSearchParams, useSegments } from "expo-router";
import { useEffect, useState, type ReactNode } from "react";
import { Keyboard, Pressable, StyleSheet, Text, View } from "react-native";
import { SafeAreaInsetsContext, useSafeAreaInsets } from "react-native-safe-area-context";
import { useStore } from "zustand";

import { paneRoute } from "../../navigation/paneRoute";
import { fromRouteParam } from "../../navigation/routeParams";
import { sessionStore } from "../../store/sessionStore";
import { colors, fixedChromeText, radii, typeScale } from "../../ui/tokens";
import { chatStore } from "../chat/chatRuntime";
import { talkPhase } from "./talkDriver";
import { talkLiveStore, talkStore, type ActiveTalk } from "./talkRuntime";
import { endTalk, talkAgentWorking, talkStatus } from "./talkSession";

/**
 * The root navigator with a talk's bar under it (mobile-talk-mode-mock.html,
 * "Away from the screen"). While a talk is on and its agent's screen is not
 * the one in front, every screen shows who the talk is with and what it is
 * doing, the way back to the agent, and End.
 *
 * The bar is under the screens, not over them: a screen with an app bar of
 * the system's takes the status bar's inset wherever it is drawn, so nothing
 * can be put above it. The screens are told they no longer reach the bottom
 * edge, so none leaves the navigation bar's inset above the bar.
 */
export function TalkFrame({ children }: { children: ReactNode }) {
  const active = useStore(talkStore, (s) => s.active);
  const insets = useSafeAreaInsets();
  const segments = useSegments() as string[];
  const params = useGlobalSearchParams<{ paneId?: string }>();
  const [typing, setTyping] = useState(false);
  useEffect(() => {
    const shown = Keyboard.addListener("keyboardDidShow", () => setTyping(true));
    const hidden = Keyboard.addListener("keyboardDidHide", () => setTyping(false));
    return () => {
      shown.remove();
      hidden.remove();
    };
  }, []);
  const onAgent = active !== undefined && (segments[0] === "chat" || segments[0] === "terminal") && fromRouteParam(params.paneId) === active.paneId;
  // Not under the keyboard either: it would hold its room there, between the keyboard and the field above it.
  const show = active !== undefined && !onAgent && !typing;
  return (
    <View style={styles.frame}>
      <SafeAreaInsetsContext.Provider value={show ? { ...insets, bottom: 0 } : insets}>
        <View style={styles.frame}>{children}</View>
      </SafeAreaInsetsContext.Provider>
      {show ? <TalkBar active={active} bottom={insets.bottom} /> : null}
    </View>
  );
}

function TalkBar({ active, bottom }: { active: ActiveTalk; bottom: number }) {
  const phase = useStore(talkLiveStore, talkPhase);
  // Read again when the agent's state changes, wherever it is kept.
  useStore(active.chat ? chatStore : sessionStore, () => talkAgentWorking(active));
  useStore(sessionStore, (s) => s.connection.state);
  const status = talkStatus(active, phase);
  return (
    <View style={[styles.bar, { paddingBottom: bottom }]}>
      {/* The wash is see-through: it lies on the chrome's own colour. */}
      <View pointerEvents="none" style={styles.wash} />
      <Pressable
        accessibilityHint="Opens the agent"
        accessibilityLabel={`Talk with ${active.title}. ${status}`}
        accessibilityRole="button"
        onPress={() => router.navigate(paneRoute(sessionStore.getState(), active.paneId, active.sessionId))}
        style={({ pressed }) => [styles.open, pressed && styles.pressed]}
      >
        <View style={[styles.dot, phase === "muted" && styles.dotOff]} />
        <Text {...fixedChromeText} numberOfLines={1} style={styles.label}>
          <Text style={styles.name}>Talk</Text> · {active.title} · {status}
        </Text>
      </Pressable>
      <Pressable accessibilityLabel="End talk" accessibilityRole="button" hitSlop={8} onPress={endTalk} style={({ pressed }) => [styles.end, pressed && styles.pressed]}>
        <Text {...fixedChromeText} style={styles.endLabel}>End</Text>
      </Pressable>
    </View>
  );
}

const styles = StyleSheet.create({
  frame: { flex: 1 },
  bar: { alignItems: "center", backgroundColor: colors.chromeRaised, borderTopColor: colors.accent, borderTopWidth: 1, flexDirection: "row", gap: 8, paddingLeft: 14, paddingRight: 10 },
  wash: { backgroundColor: colors.accentWash, bottom: 0, left: 0, position: "absolute", right: 0, top: 0 },
  open: { alignItems: "center", flex: 1, flexDirection: "row", gap: 8, minHeight: 48 },
  dot: { backgroundColor: colors.accent, borderRadius: 4, height: 8, width: 8 },
  dotOff: { backgroundColor: colors.chromeFaint },
  label: { color: colors.chromeInk, flex: 1, fontSize: typeScale.rowSecondary },
  name: { color: colors.chromeInkStrong, fontWeight: "600" },
  end: { alignItems: "center", borderColor: colors.danger, borderRadius: radii.card, borderWidth: 1, height: 34, justifyContent: "center", paddingHorizontal: 14 },
  endLabel: { color: colors.dangerInk, fontSize: typeScale.rowSecondary, fontWeight: "600" },
  pressed: { opacity: 0.75 },
});
