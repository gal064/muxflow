import { StyleSheet, Text, View } from "react-native";

import type { AgentDisplayState } from "../../store/selectors";
import { colors, fixedChromeText, radii, terminalTheme, typeScale, themedStyles, useMobileTheme } from "../tokens";

export type PillState = AgentDisplayState | "gone";

/** The agent status pill (design.md §9.3.1), 12 sp, exact labels and colours. */
export function StatusPill({ state }: { state: PillState }) {
  useMobileTheme();
  const pills: Record<PillState, { background: string; ink: string; label: string }> = {
    blocked: { background: colors.danger, ink: colors.accentInk, label: "Needs you" },
    done: { background: terminalTheme.green, ink: colors.accentInk, label: "Done" },
    working: { background: colors.accentWash, ink: colors.accent, label: "Working" },
    idle: { background: colors.chromeSelected, ink: colors.chromeDim, label: "Idle" },
    unknown: { background: colors.chromeSelected, ink: colors.chromeDim, label: "Unknown" },
    gone: { background: colors.chromeSelected, ink: colors.chromeDim, label: "Gone" },
  };
  const { background, ink, label } = pills[state];
  return (
    <View style={[styles.pill, { backgroundColor: background }]}>
      <Text {...fixedChromeText} numberOfLines={1} style={[styles.label, { color: ink }]}>{label}</Text>
    </View>
  );
}

const styles = themedStyles(() => StyleSheet.create({
  pill: {
    borderRadius: radii.pill,
    paddingHorizontal: 8,
    paddingVertical: 3,
  },
  label: {
    fontSize: typeScale.meta,
    fontWeight: "600",
  },
}));
