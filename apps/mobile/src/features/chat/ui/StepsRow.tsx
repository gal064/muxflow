import { memo, useContext } from "react";
import { Pressable, StyleSheet, Text, View } from "react-native";

import { chatText, colors, fonts, themedStyles, useMobileTheme } from "../../../ui/tokens";
import { ChatFilesContext } from "../markdown/ChatMarkdown";
import { liveSteps, stepsChips, stepsLine } from "../steps";
import type { StepsRow as StepsRowModel } from "../timelineRows";
import { ChevronDownIcon, ChevronRightIcon } from "./ChatIcons";
import { useHeldOpen } from "./timelineOpen";
import { StepRow, ThoughtTimesContext, thoughtTook } from "./ToolRow";

/**
 * A run of tool calls and thinking as one line (mobile-chat-mock.html, S2):
 * how many steps, what kinds, and whether any failed. Tapping it shows every
 * step as a plain row under it. While its turn still works the line reads
 * "N steps so far" and, until it is opened, shows only the subagents that
 * run and the newest other step. Closed, the files its edits changed stay in
 * sight as chips, each opening its diff, as on the desktop.
 */
export const StepsRow = memo(function StepsRow({ row }: { row: StepsRowModel }) {
  useMobileTheme();
  const [open, toggle] = useHeldOpen("groups", row.key);
  const thoughts = useContext(ThoughtTimesContext);
  const line = stepsLine(row.items, row.live, (item) => thoughtTook(thoughts, item.id));
  const shown = open ? row.items : row.live ? liveSteps(row.items) : [];
  const Chevron = open ? ChevronDownIcon : ChevronRightIcon;
  const files = useContext(ChatFilesContext);
  const chips = !open && files ? stepsChips(line.files) : undefined;
  return (
    <View>
      {/* The chips sit beside the line's button, not in it: a screen reader reaches each one. */}
      <View style={styles.lineRow}>
        <Pressable
          accessibilityHint={open ? "Hides the steps" : "Shows every step"}
          accessibilityLabel={line.label}
          accessibilityRole="button"
          accessibilityState={{ expanded: open }}
          hitSlop={LINE_SLOP}
          onPress={toggle}
          style={({ pressed }) => [styles.line, pressed && styles.pressed]}
        >
          <Chevron color={colors.chromeDim} size={15} />
          <Text numberOfLines={1} style={styles.title}>{line.title}</Text>
          {/* The counts give way first: the title, a failure, the chips and the line counts stay whole. */}
          {line.counts ? <Text numberOfLines={1} style={styles.counts}>· {line.counts}</Text> : null}
          {line.failed ? <Text numberOfLines={1} style={styles.failed}>· {line.failed}</Text> : null}
        </Pressable>
        {chips?.names.map((name, at) => (
          <Chip key={at} label={name} onPress={() => files?.edit(line.files[at]!)} style={styles.fileChip} />
        ))}
        {chips?.rest !== undefined ? <Chip label={`+${chips.rest}`} onPress={toggle} style={styles.moreChip} /> : null}
        {line.added > 0 || line.removed > 0 ? (
          // Part of the line to a finger; the screen reader has the line's button.
          <Pressable accessibilityElementsHidden accessible={false} focusable={false} hitSlop={LINE_SLOP} importantForAccessibility="no-hide-descendants" onPress={toggle} style={styles.linesBox}>
            <Text numberOfLines={1} style={styles.lines}>
              <Text style={styles.added}>+{line.added}</Text> <Text style={styles.removed}>−{line.removed}</Text>
            </Text>
          </Pressable>
        ) : null}
      </View>
      {shown.length > 0 ? (
        <View style={styles.rows}>
          {shown.map((item) => <StepRow item={item} key={item.id} />)}
        </View>
      ) : null}
    </View>
  );
});

/** One edited file on a closed line, or how many more there are. */
function Chip({ label, onPress, style }: { label: string; onPress: () => void; style: object }) {
  useMobileTheme();
  return (
    <Pressable
      accessibilityLabel={label}
      accessibilityRole="button"
      hitSlop={LINE_SLOP}
      onPress={onPress}
      style={({ pressed }) => [styles.chip, style, pressed && styles.chipPressed]}
    >
      <Text ellipsizeMode="middle" numberOfLines={1} style={styles.chipLabel}>{label}</Text>
    </Pressable>
  );
}

const LINE_HEIGHT = 30;
// The line is slimmer than a touch target; the slop makes it 44 dp tall.
const LINE_SLOP = { bottom: (44 - LINE_HEIGHT) / 2, top: (44 - LINE_HEIGHT) / 2 } as const;

const styles = themedStyles(() => StyleSheet.create({
  lineRow: { alignItems: "center", flexDirection: "row", gap: 6 },
  // It fills what the chips and the line counts leave, as the desktop's counts
  // do, and gives way before the chips when there is not room for all.
  line: { alignItems: "center", flexDirection: "row", flexGrow: 1, flexShrink: 100, gap: 6, minHeight: LINE_HEIGHT, minWidth: 0 },
  linesBox: { flexShrink: 0, justifyContent: "center", minHeight: LINE_HEIGHT },
  pressed: { opacity: 0.6 },
  title: { color: colors.chromeDim, flexShrink: 0, fontSize: chatText.secondary },
  counts: { color: colors.chromeDim, flexShrink: 1, fontSize: chatText.secondary, minWidth: 0 },
  chip: { backgroundColor: colors.chromeRaised, borderColor: colors.chromeHairline, borderRadius: 4, borderWidth: 1, paddingHorizontal: 5 },
  chipPressed: { borderColor: colors.accent },
  fileChip: { flexShrink: 1, minWidth: 40 },
  moreChip: { flexShrink: 0 },
  chipLabel: { color: colors.chromeInk, fontFamily: fonts.mono, fontSize: 12, lineHeight: 19 },
  failed: { color: colors.dangerInk, flexShrink: 0, fontSize: chatText.secondary },
  lines: { flexShrink: 0, fontSize: chatText.meta },
  added: { color: colors.okInk },
  removed: { color: colors.dangerInk },
  // The steps hang from a rule under the chevron.
  rows: { borderLeftColor: colors.chromeHairline, borderLeftWidth: 2, marginLeft: 6, paddingLeft: 11 },
}));
