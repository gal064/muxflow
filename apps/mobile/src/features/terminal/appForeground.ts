// The app's foreground state as the terminal controller reads it (design doc
// §7.6 step 5, D6). Kept out of the controller so its tests run in node.

import { AppState, Platform } from "react-native";
import type { AppForeground } from "./TerminalController";

export const appForeground: AppForeground = {
  // Android retains the control connection for notifications. iOS suspends it.
  hideTerminal: Platform.OS === "android",
  // Not `=== "active"`: before the first native read `currentState` can be
  // `unknown`, and a screen that attaches then must still be sized.
  inForeground: () => AppState.currentState !== "background" && AppState.currentState !== "inactive",
  onForeground: (listener) => {
    const subscription = AppState.addEventListener("change", (next) => {
      if (next === "active") listener();
    });
    return () => subscription.remove();
  },
  onBackground: (listener) => {
    const subscription = AppState.addEventListener("change", (next) => {
      if (next === "inactive" || next === "background") listener();
    });
    return () => subscription.remove();
  },
};
