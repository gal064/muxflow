import { useLocalSearchParams } from "expo-router";
import { StyleSheet, View } from "react-native";

import { targetFromParam } from "../../src/features/chat/chatDiff";
import { DiffViewer } from "../../src/features/chat/ui/DiffViewer";
import { FILE_VIEWER_COPY } from "../../src/features/files/presentation";
import { CentredMessage } from "../../src/features/files/ui/parts";
import { fromRouteParam } from "../../src/navigation/routeParams";
import { colors, themedStyles, useMobileTheme } from "../../src/ui/tokens";

/** One file's changes, opened from an edit in the chat (`?repo=&path=&target=`). */
export default function DiffScreen() {
  useMobileTheme();
  const params = useLocalSearchParams<{ paneId: string; repo?: string; path?: string; target?: string }>();
  const paneId = fromRouteParam(params.paneId);
  const repositoryId = fromRouteParam(params.repo);
  const path = fromRouteParam(params.path);
  // Every route is deep-linkable under the `muxflow` scheme, so the pushes
  // inside the app are not the only way here.
  if (!repositoryId || !path) {
    return (
      <View style={styles.root}>
        <CentredMessage message={FILE_VIEWER_COPY.unavailable} />
      </View>
    );
  }
  return <DiffViewer paneId={paneId} path={path} repositoryId={repositoryId} target={targetFromParam(fromRouteParam(params.target))} />;
}

const styles = themedStyles(() => StyleSheet.create({
  root: { backgroundColor: colors.chromeBg, flex: 1 },
}));
