import { nativeApplicationVersion } from "expo-application";
import { useState } from "react";
import { AccessibilityInfo, Image, Platform, ScrollView, StyleSheet, Text, View } from "react-native";
import { useStore } from "zustand";

import { checkAppUpdate, installAppUpdate, openAppUpdates, updateStore } from "../src/features/update";
import { Button } from "../src/ui/components/Button";
import { colors, radii, typeScale, themedStyles, useMobileTheme } from "../src/ui/tokens";

const appIcon = require("../assets/icon.png");

export default function AboutScreen() {
  useMobileTheme();
  return (
    <ScrollView style={styles.root} contentContainerStyle={styles.content}>
      <View style={styles.identity}>
        <Image accessible={false} source={appIcon} style={styles.icon} />
        <View style={styles.identityText}>
          <Text accessibilityRole="header" style={styles.title}>Muxflow</Text>
          <Text style={styles.detail}>Version {nativeApplicationVersion ?? "unknown"}</Text>
        </View>
      </View>
      <View style={styles.updates}>
        <Text accessibilityRole="header" style={styles.heading}>App updates</Text>
        {Platform.OS === "ios" ? <TestFlightUpdates /> : <AndroidUpdates />}
      </View>
    </ScrollView>
  );
}

function AndroidUpdates() {
  useMobileTheme();
  const { update, checkStatus, downloading } = useStore(updateStore);
  const [installError, setInstallError] = useState(false);
  const checking = checkStatus === "checking";
  const failed = checkStatus === "failed";
  const showInstall = downloading || (update !== null && !checking);
  const checkLabel = checking ? "Checking…" : failed ? "Try again" : showInstall ? "Check again" : "Check for updates";
  let message = "Check for a newer version.";
  if (downloading) message = "Keep Muxflow open while the update downloads.";
  else if (installError) message = "Couldn’t open the update. Try again.";
  else if (checking) message = "Checking for the latest version…";
  else if (failed) message = update
    ? `Couldn’t check for updates. Version ${update.version} was available at the last check.`
    : "Couldn’t check for updates. Check your connection and try again.";
  else if (update) message = `Version ${update.version} is available.`;
  else if (checkStatus === "checked") message = "You’re up to date.";

  return (
    <>
      <Text accessibilityLiveRegion="polite" style={[styles.detail, (failed || installError) && styles.error]}>
        {message}
      </Text>
      {showInstall && (
        <Button
          label={downloading ? "Downloading…" : "Download update"}
          disabled={downloading}
          onPress={() => {
            setInstallError(false);
            void installAppUpdate().catch(() => setInstallError(true));
          }}
        />
      )}
      {!downloading && (
        <Button
          label={checkLabel}
          disabled={checking}
          variant={showInstall ? "secondary" : "primary"}
          onPress={() => {
            setInstallError(false);
            checkAppUpdate();
          }}
        />
      )}
    </>
  );
}

function TestFlightUpdates() {
  useMobileTheme();
  const [failed, setFailed] = useState(false);
  const error = "Couldn’t open TestFlight. Try again.";
  return (
    <>
      <Text style={[styles.detail, failed && styles.error]}>
        {failed ? error : "Check for beta updates in TestFlight."}
      </Text>
      <Button label="Open TestFlight" onPress={() => {
        setFailed(false);
        void openAppUpdates().catch(() => {
          setFailed(true);
          AccessibilityInfo.announceForAccessibility(error);
        });
      }} />
    </>
  );
}

const styles = themedStyles(() => StyleSheet.create({
  root: { backgroundColor: colors.chromeBg, flex: 1 },
  content: { gap: 24, padding: 16, paddingTop: 24 },
  identity: { alignItems: "center", flexDirection: "row", gap: 14 },
  identityText: { flexShrink: 1, gap: 3 },
  icon: { borderRadius: 12, height: 52, width: 52 },
  title: { color: colors.chromeInkStrong, fontSize: 19, fontWeight: "700" },
  detail: { color: colors.chromeDim, fontSize: typeScale.rowSecondary, lineHeight: 19 },
  heading: { color: colors.chromeInkStrong, fontSize: typeScale.body, fontWeight: "600" },
  updates: {
    backgroundColor: colors.chromeRaised,
    borderColor: colors.chromeBorder,
    borderRadius: radii.card,
    borderWidth: StyleSheet.hairlineWidth,
    gap: 10,
    padding: 14,
  },
  error: { color: colors.dangerInk },
}));
