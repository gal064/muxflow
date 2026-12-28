import type { ReactNode } from "react";
import { StyleSheet, Text, View } from "react-native";
import { SafeAreaView } from "react-native-safe-area-context";

import { colors, fixedChromeText, stateColors, typeScale, themedStyles, useMobileTheme } from "../../ui/tokens";
import { useAnimationsAllowed } from "../../ui/useAnimationsAllowed";
import { Spinner } from "../agents/ui/Spinner";
import { elapsed } from "../chat/steps";
import { useRan } from "../chat/ui/useRan";

/**
 * Voice mode's talk pane over the whole screen (mobile-driving-voice-mock.html).
 * It is drawn over the screen rather than in its place, so the terminal or the
 * conversation under it keeps its size. Over the pane: while the agent works, a
 * line saying so and for how long, or that it waits for the user, whose
 * question or permission full screen covers; and always the newest reply's
 * player, to hear it again.
 */
export function VoiceFullScreen({ working, waiting, workingSince, reply, children }: {
  working: boolean;
  /** The agent waits for an answer that only the screen under this one can give. */
  waiting: boolean;
  /** When this phone saw the agent start working. */
  workingSince: number | undefined;
  /** The newest reply's player; none before the first reply. */
  reply: ReactNode;
  /** The talk pane. */
  children: ReactNode;
}) {
  useMobileTheme();
  return (
    // The safe area is taken where the screen draws under the system bars, and only there.
    <SafeAreaView accessibilityViewIsModal edges={["top", "bottom"]} style={styles.root}>
      <View style={styles.top}>
        {waiting ? (
          <Text {...fixedChromeText} accessibilityLiveRegion="polite" style={styles.waiting}>Waiting for you · minimize to answer</Text>
        ) : working ? <WorkingLine since={workingSince} /> : null}
        <Text {...fixedChromeText} style={styles.caption}>{reply ? "Latest reply" : "No reply yet"}</Text>
        {reply}
      </View>
      {children}
    </SafeAreaView>
  );
}

function WorkingLine({ since }: { since: number | undefined }) {
  useMobileTheme();
  const animate = useAnimationsAllowed();
  const ran = useRan(since);
  return (
    <View style={styles.working}>
      <Spinner animate={animate} ink={stateColors.working} ring={colors.chromeBg} size={14} />
      <Text {...fixedChromeText} accessibilityLiveRegion="polite" style={styles.workingLabel}>Working</Text>
      {ran !== undefined ? <Text {...fixedChromeText} style={styles.time}>{elapsed(ran)}</Text> : null}
    </View>
  );
}

const styles = themedStyles(() => StyleSheet.create({
  // Over everything the screen drew before it; elevation too, as Android draws an elevated sibling above a later one.
  root: { bottom: 0, left: 0, position: "absolute", right: 0, top: 0, backgroundColor: colors.chromeBg, elevation: 10, zIndex: 10 },
  top: { gap: 6, paddingBottom: 10, paddingHorizontal: 12, paddingTop: 10 },
  working: { alignItems: "center", flexDirection: "row", gap: 8, minHeight: 22 },
  workingLabel: { color: stateColors.working, fontSize: typeScale.rowSecondary, fontWeight: "600" },
  waiting: { color: stateColors.blocked, fontSize: typeScale.rowSecondary, fontWeight: "600", minHeight: 22 },
  time: { color: colors.chromeDim, fontSize: typeScale.rowSecondary, fontVariant: ["tabular-nums"] },
  caption: { color: colors.chromeDim, fontSize: typeScale.meta },
}));
