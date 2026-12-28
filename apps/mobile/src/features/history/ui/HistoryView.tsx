import { ActivityIndicator, Pressable, ScrollView, StyleSheet, Text, TextInput, View } from "react-native";

import type { HistoryEntry } from "../../../protocol/gen/history_pb";
import { EmptyState } from "../../../ui/components/EmptyState";
import { colors, fixedChromeText, typeScale, themedStyles, useMobileTheme } from "../../../ui/tokens";
import { AgentIcon } from "../../agents/ui/AgentIcon";
import { historyMeta, historySections } from "../historyModel";

export interface HistoryViewProps {
  rows: HistoryEntry[];
  /** Before the first LIST answers. */
  loading: boolean;
  error: string;
  /** Every recorded session, before the search. */
  total: number;
  query: string;
  onQuery: (query: string) => void;
  /** The session being resumed. */
  busyKey: string | undefined;
  now: number;
  onOpen: (entry: HistoryEntry) => void;
}

export function entryKey(entry: Pick<HistoryEntry, "adapterId" | "nativeSessionId">): string {
  return `${entry.adapterId}\u0000${entry.nativeSessionId}`;
}

/**
 * History (chat-mock.html, "Phone"): a search field and one row per session,
 * grouped as the desktop does: Snoozed, Running, Recent. Opening a snoozed
 * one wakes and resumes it.
 */
export function HistoryView({ rows, loading, error, total, query, onQuery, busyKey, now, onOpen }: HistoryViewProps) {
  useMobileTheme();
  const sections = historySections(rows, query);
  return (
    <View style={styles.root}>
      <View style={styles.top}>
        <TextInput
          accessibilityLabel="Search sessions"
          autoCapitalize="none"
          autoCorrect={false}
          clearButtonMode="while-editing"
          onChangeText={onQuery}
          placeholder="Search sessions"
          placeholderTextColor={colors.chromeFaint}
          returnKeyType="search"
          style={styles.search}
          value={query}
        />
      </View>
      <ScrollView contentContainerStyle={styles.list} keyboardShouldPersistTaps="handled">
        {loading && total === 0 ? <ActivityIndicator color={colors.accent} style={styles.spinner} /> : null}
        {!loading && error ? <EmptyState heading="History isn't available" lines={[error]} /> : null}
        {!loading && !error && rows.length === 0 ? (
          <EmptyState
            heading={query ? "No matching sessions" : "No sessions yet"}
            lines={query ? ["Search matches titles, workspaces and providers."] : ["Agent sessions the host sees show up here."]}
          />
        ) : null}
        {sections.map((section) => (
          <View key={section.key} style={styles.section}>
            <Text {...fixedChromeText} accessibilityLabel={section.title} accessibilityRole="header" style={styles.heading}>{section.title.toUpperCase()}</Text>
            {section.rows.map((entry) => (
              <HistoryRow busy={busyKey === entryKey(entry)} entry={entry} key={entryKey(entry)} now={now} onOpen={onOpen} />
            ))}
          </View>
        ))}
      </ScrollView>
    </View>
  );
}

function HistoryRow({ entry, now, busy, onOpen }: { entry: HistoryEntry; now: number; busy: boolean; onOpen: (entry: HistoryEntry) => void }) {
  useMobileTheme();
  const meta = historyMeta(entry, now);
  const title = entry.title || "Untitled session";
  const snoozed = entry.snoozedUntilUnixMillis > 0n && !entry.woke;
  return (
    <Pressable
      accessibilityHint={entry.running && !snoozed ? "Opens it" : snoozed ? "Wakes and resumes it" : "Resumes it"}
      accessibilityLabel={`${title}, ${entry.workspaceName ? `${entry.workspaceName}, ` : ""}${snoozed ? `snoozed until ${meta}` : meta}`}
      accessibilityRole="button"
      disabled={busy}
      onPress={() => onOpen(entry)}
      style={({ pressed }) => [styles.row, entry.woke && styles.rowWoke, pressed && styles.pressed]}
    >
      <View style={styles.chip}>
        <AgentIcon adapterId={entry.adapterId} color={colors.chromeDim} size={14} />
      </View>
      {snoozed || entry.woke ? <View style={styles.sleep} /> : null}
      <Text numberOfLines={1} style={styles.name}>{title}</Text>
      {/* A running row sits under Running, so it shows no word; its label still says it. */}
      {busy ? <ActivityIndicator color={colors.accent} size="small" /> : entry.running && !snoozed ? null : (
        <Text {...fixedChromeText} numberOfLines={1} style={[styles.meta, entry.woke && styles.metaWoke]}>{meta}</Text>
      )}
    </Pressable>
  );
}

const styles = themedStyles(() => StyleSheet.create({
  root: { backgroundColor: colors.chromeBg, flex: 1 },
  top: { alignItems: "center", flexDirection: "row", gap: 8, paddingBottom: 6, paddingHorizontal: 12, paddingTop: 8 },
  search: { borderColor: colors.chromeBorder, borderRadius: 16, borderWidth: 1, color: colors.chromeInkStrong, flex: 1, fontSize: typeScale.body, minHeight: 40, paddingHorizontal: 12 },
  list: { gap: 2, paddingBottom: 16, paddingHorizontal: 8 },
  section: { gap: 2 },
  heading: { color: colors.chromeFaint, fontSize: typeScale.meta, fontWeight: "600", letterSpacing: 0.5, paddingBottom: 2, paddingHorizontal: 8, paddingTop: 10 },
  spinner: { paddingTop: 24 },
  row: { alignItems: "center", borderRadius: 7, flexDirection: "row", gap: 8, minHeight: 48, paddingHorizontal: 8 },
  rowWoke: { backgroundColor: colors.accentWash, borderColor: colors.accent, borderWidth: 1 },
  pressed: { backgroundColor: colors.chromeHover },
  chip: { alignItems: "center", backgroundColor: colors.chromeRaised, borderColor: colors.chromeBorder, borderRadius: 5, borderWidth: 1, height: 22, justifyContent: "center", width: 22 },
  sleep: { borderColor: colors.chromeFaint, borderRadius: 4, borderStyle: "dashed", borderWidth: 1.5, height: 8, width: 8 },
  name: { color: colors.chromeInk, flex: 1, fontSize: typeScale.body, minWidth: 0 },
  meta: { color: colors.chromeDim, flexShrink: 0, fontSize: 11.5 },
  metaWoke: { color: colors.accent, fontWeight: "600" },
}));
