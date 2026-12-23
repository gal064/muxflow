import { Stack } from "expo-router";
import { StatusBar } from "expo-status-bar";
import { useEffect } from "react";
import { KeyboardProvider } from "react-native-keyboard-controller";

import { ConnectionModals } from "../src/features/hosts/ConnectionModals";
import { notificationsNavigatorReady } from "../src/features/notifications";
import { TalkFrame } from "../src/features/talk/TalkBar";
import { wireApp } from "../src/session/appWiring";
import { colors, typeScale } from "../src/ui/tokens";

wireApp();

/**
 * Root navigator. Global chrome per design.md §9: the status bar and every
 * app bar sit on `--chrome-bg`, titles are 17 sp semibold `--chrome-ink-strong`.
 * The Terminal screen is the one screen without a standard app bar (§9.5).
 */
export default function RootLayout() {
  // expo-router binds `router` in a layout effect of this first commit, so by
  // this effect a notification tap that launched the app can be routed.
  useEffect(notificationsNavigatorReady, []);
  return (
    <KeyboardProvider>
      <StatusBar style="light" />
      <TalkFrame>
      <Stack
        screenOptions={{
          headerStyle: { backgroundColor: colors.chromeBg },
          headerTintColor: colors.chromeInkStrong,
          headerTitleStyle: {
            color: colors.chromeInkStrong,
            fontSize: typeScale.appBarTitle,
            fontWeight: "600",
          },
          headerShadowVisible: false,
          contentStyle: { backgroundColor: colors.chromeBg },
        }}
      >
        <Stack.Screen name="index" options={{ title: "Muxflow" }} />
        <Stack.Screen name="hosts/[id]" options={{ title: "Add host" }} />
        <Stack.Screen name="home" options={{ headerShown: false }} />
        <Stack.Screen name="workspace/[sessionId]" options={{ title: "Workspace" }} />
        <Stack.Screen name="terminal/[paneId]" options={{ headerShown: false }} />
        <Stack.Screen name="chat/[paneId]" options={{ headerShown: false }} />
        <Stack.Screen name="history" options={{ title: "History" }} />
        <Stack.Screen name="files/[paneId]/index" options={{ title: "Files" }} />
        <Stack.Screen name="files/[paneId]/dir" options={{ title: "Files" }} />
        <Stack.Screen name="file/[paneId]" options={{ title: "File" }} />
        <Stack.Screen name="diff/[paneId]" options={{ title: "Changes" }} />
        <Stack.Screen name="key" options={{ title: "Your SSH key" }} />
        <Stack.Screen name="settings" options={{ title: "Settings" }} />
        <Stack.Screen name="about" options={{ title: "About" }} />
      </Stack>
      </TalkFrame>
      {/* §9.8 and §9.10 are raised over whatever screen is on top (§9 global chrome). */}
      <ConnectionModals />
    </KeyboardProvider>
  );
}
