import { useKeyboardHandler, useReanimatedKeyboardAnimation } from "react-native-keyboard-controller";
import { useAnimatedStyle } from "react-native-reanimated";
import { useSafeAreaInsets } from "react-native-safe-area-context";
import { runOnJS } from "react-native-worklets";

import { log } from "../session/log";

function logKeyboard(paneId: string, height: number): void {
  log(`[muxflow] ime pane=${paneId} height=${Math.round(height)}`);
}

/**
 * Bottom padding that keeps a screen's reply field above the soft keyboard, or
 * clear of the system bars when the keyboard is down. Android draws edge to
 * edge, so the window does not resize for the keyboard; keyboard-controller
 * reports its height (as a negative translation) from the window's insets.
 */
export function useKeyboardPadding(paneId: string) {
  const insets = useSafeAreaInsets();
  const { height } = useReanimatedKeyboardAnimation();
  useKeyboardHandler({
    onEnd: (event) => {
      "worklet";
      runOnJS(logKeyboard)(paneId, event.height);
    },
  }, [paneId]);
  return useAnimatedStyle(() => ({
    paddingBottom: Math.max(insets.bottom, -height.value),
  }), [insets.bottom]);
}
