// One file's changes, read only: what an edit in the chat opens, as the
// desktop's opens its Git diff tab. Drawn like the file viewer's plain text
// (features/files/ui/FileViewer.tsx), with added and removed lines coloured.

import { Stack } from "expo-router";
import { ScrollView, StyleSheet, Text, View } from "react-native";

import type { GitDiffTarget } from "../../../protocol/gen/envelope_pb";
import { colors, fonts, terminalTheme, themedStyles, useMobileTheme } from "../../../ui/tokens";
import { subtitleFor } from "../../files/activeRoot";
import { CentredMessage, CentredSpinner, ErrorState, StreamingBar, TitleBlock } from "../../files/ui/parts";
import type { DiffLine } from "../chatDiff";
import { useGitDiff } from "../useGitDiff";

export interface DiffViewerProps {
  paneId: string;
  repositoryId: string;
  /** Relative to the worktree root. */
  path: string;
  target: GitDiffTarget;
}

export function DiffViewer({ paneId, repositoryId, path, target }: DiffViewerProps) {
  useMobileTheme();
  const { view, reload } = useGitDiff(paneId, repositoryId, path, target);
  const name = path.slice(path.lastIndexOf("/") + 1);
  return (
    <View style={styles.root}>
      <Stack.Screen options={{ headerTitle: () => <TitleBlock title={name} subtitle={subtitleFor(name, path)} /> }} />
      {view.status === "loading" ? (
        <>
          <StreamingBar />
          <CentredSpinner />
        </>
      ) : null}
      {view.status === "error" ? <ErrorState message={view.message} onRetry={reload} /> : null}
      {view.status === "ready" ? (view.shown.kind === "lines" ? <DiffLines lines={view.shown.lines} /> : <CentredMessage message={view.shown.message} />) : null}
    </View>
  );
}

/** Monospace, unwrapped, panned sideways as the file viewer's plain text is. */
function DiffLines({ lines }: { lines: DiffLine[] }) {
  useMobileTheme();
  const ink: Record<DiffLine["kind"], string> = {
    added: colors.okInk,
    removed: colors.dangerInk,
    context: colors.chromeInk,
    hunk: colors.chromeFaint,
  };
  return (
    <ScrollView style={styles.plainRoot} contentContainerStyle={styles.plainContent}>
      <ScrollView horizontal showsHorizontalScrollIndicator contentContainerStyle={styles.plainRow}>
        <Text allowFontScaling={false} selectable style={styles.plainText}>
          {lines.map((line, index) => (
            <Text key={index} style={{ color: ink[line.kind] }}>
              {index > 0 ? "\n" : ""}
              {line.text}
            </Text>
          ))}
        </Text>
      </ScrollView>
    </ScrollView>
  );
}

const styles = themedStyles(() => StyleSheet.create({
  root: { backgroundColor: colors.chromeBg, flex: 1 },
  plainRoot: { backgroundColor: terminalTheme.background, flex: 1 },
  plainContent: { paddingVertical: 12 },
  plainRow: { paddingHorizontal: 16 },
  plainText: { color: colors.chromeInk, fontFamily: fonts.mono, fontSize: 12, lineHeight: 17 },
}));
