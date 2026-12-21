// `react-native-safe-area-context` for vitest (see reactNative.tsx).

export function useSafeAreaInsets() {
  return { top: 0, bottom: 0, left: 0, right: 0 };
}

export { View as SafeAreaView } from "./reactNative";
