import { useEffect, useRef } from "react";
import { Pressable, StyleSheet, Text, View } from "react-native";
import Svg, { Circle, Path } from "react-native-svg";
import { useStore } from "zustand";

import { MicIcon } from "../../ui/components/MediaIcons";
import { colors, fixedChromeText, stateColors, typeScale } from "../../ui/tokens";
import { talkPhase, type TalkPhase } from "./talkDriver";
import { talkDriver, talkLiveStore } from "./talkRuntime";
import { setTalkMuted } from "./talkSession";

/** How long after a reply ends a tap is still taken as meant for it. */
const TAP_AFTER_REPLY_MS = 700;

/**
 * A talk's surface, in hold-to-talk's place (mobile-talk-mode-mock.html): what
 * the talk is doing now, in words big enough to read at a glance. There is
 * nothing to hold. A tap stops a reply that is playing; otherwise it mutes or
 * unmutes the microphone.
 */
export function TalkSurface({ hint, working, fill }: {
  /** Why the agent takes no message now; empty when it does. */
  hint: string;
  working: boolean;
  /** Full screen: the surface takes the room it is given. */
  fill: boolean;
}) {
  const phase = useStore(talkLiveStore, talkPhase);
  const lastSent = useStore(talkLiveStore, (s) => s.lastSent);
  // Only when another app was playing: "Music paused" over silence would be a lie.
  const music = useStore(talkLiveStore, (s) => (s.status?.otherAudio ? (s.status.music === "paused" ? "Music paused" : "Music is playing") : ""));
  // TEMPORARY RC 4: on a car's speakers, heard by the phone's own microphone, a voice cannot interrupt a reply.
  const voiceInterrupt = useStore(talkLiveStore, (s) => s.status?.voiceInterrupt !== false);
  const { title, detail } = hint !== "" && phase !== "muted" ? { title: hint, detail: hint === "Not connected" ? "What you say is sent when the connection is back." : "" } : copy(phase, working, voiceInterrupt);
  const tap = phase === "speaking" ? "Stops the reply" : phase === "muted" ? "Turns the microphone on" : "Turns the microphone off";
  // A tap meant to stop a reply that lands just after it ended must not mute instead.
  const spokeAt = useRef(0);
  useEffect(() => {
    if (phase !== "speaking") return undefined;
    return () => {
      spokeAt.current = Date.now();
    };
  }, [phase]);
  const onPress = (): void => {
    if (phase === "speaking") talkDriver.interrupt();
    else if (Date.now() - spokeAt.current < TAP_AFTER_REPLY_MS) return;
    else if (phase === "muted") setTalkMuted(false);
    else if (phase !== "off" && phase !== "starting") setTalkMuted(true);
  };
  return (
    <Pressable
      accessibilityHint={tap}
      accessibilityLabel={`Talk. ${title}`}
      accessibilityRole="button"
      onPress={onPress}
      style={({ pressed }) => [styles.surface, fill && styles.fill, phase === "hearing" && styles.hearing, phase === "speaking" && styles.speaking, pressed && styles.pressed]}
    >
      {/* What the host heard, so a wrong transcript is seen before the agent acts on it. */}
      <Text numberOfLines={1} style={styles.sent}>
        {lastSent ? <><Text style={styles.sentWord}>Sent </Text>“{lastSent}”</> : " "}
      </Text>
      <View style={[styles.ring, ringStyle(phase)]}>
        {phase === "speaking" ? <WaveIcon color={stateColors.working} /> : <MicIcon color={phase === "hearing" ? colors.accentInk : phase === "muted" ? colors.chromeInk : colors.accent} size={30} />}
        {phase === "muted" ? <View style={styles.slash} /> : null}
      </View>
      <TalkMeter phase={phase} />
      <Text {...fixedChromeText} accessibilityLiveRegion="polite" numberOfLines={2} style={[styles.title, fill && styles.titleBig]}>{title}</Text>
      <Text {...fixedChromeText} numberOfLines={2} style={styles.detail}>{detail || " "}</Text>
      <View style={styles.music}>
        {music ? <MusicIcon color={colors.chromeFaint} /> : null}
        <Text {...fixedChromeText} numberOfLines={1} style={styles.musicLabel}>{music || " "}</Text>
      </View>
    </Pressable>
  );
}

const BARS = [0.5, 0.8, 1, 0.6, 0.9, 1, 0.7, 0.85, 0.45];

/** The detector's answer for the last frames as a row of bars. Its own component: it updates several times a second. */
function TalkMeter({ phase }: { phase: TalkPhase }) {
  const level = useStore(talkLiveStore, (s) => s.level);
  const listening = phase === "listening" || phase === "hearing" || phase === "transcribing" || phase === "sending";
  // The reply has no meter of its own: its bars say that it plays, not how loud.
  const height = phase === "speaking" ? 0.8 : listening ? level : 0;
  const color = phase === "speaking" ? stateColors.working : phase === "hearing" ? colors.accent : colors.chromeBorder;
  return (
    <View accessibilityElementsHidden importantForAccessibility="no-hide-descendants" style={styles.meter}>
      {BARS.map((scale, index) => <View key={index} style={[styles.bar, { backgroundColor: color, height: 4 + Math.round(height * scale * 12) }]} />)}
    </View>
  );
}

function copy(phase: TalkPhase, working: boolean, voiceInterrupt: boolean): { title: string; detail: string } {
  switch (phase) {
    case "off":
    case "starting":
      return { title: "Starting…", detail: "" };
    case "muted":
      return { title: "Microphone off", detail: "Tap to turn it on. Replies still play." };
    case "hearing":
      return { title: "Hearing you", detail: "Stop talking and it is sent." };
    case "transcribing":
    case "sending":
      return { title: "Sending…", detail: "" };
    case "speaking":
      return { title: "Agent is talking", detail: voiceInterrupt ? "Talk over it to interrupt, or tap to stop it." : "Tap to stop it. On car speakers a voice cannot interrupt." };
    case "listening":
      return { title: "Listening", detail: working ? "Say more and the agent gets it at once." : "Just talk. Tap here to mute." };
  }
}

function ringStyle(phase: TalkPhase) {
  switch (phase) {
    case "hearing":
      return styles.ringHearing;
    case "speaking":
      return styles.ringSpeaking;
    case "muted":
    case "off":
    case "starting":
      return styles.ringOff;
    default:
      return undefined;
  }
}

function WaveIcon({ color }: { color: string }) {
  return (
    <Svg height={30} viewBox="0 0 24 24" width={30}>
      <Path d="M4 10v4M8 6v12M12 3v18M16 7v10M20 10v4" fill="none" stroke={color} strokeLinecap="round" strokeWidth="2" />
    </Svg>
  );
}

function MusicIcon({ color }: { color: string }) {
  return (
    <Svg height={12} viewBox="0 0 24 24" width={12}>
      <Path d="M9 18V5l11-2v13" fill="none" stroke={color} strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" />
      <Circle cx="6" cy="18" fill={color} r="3" />
      <Circle cx="17" cy="16" fill={color} r="3" />
    </Svg>
  );
}

const styles = StyleSheet.create({
  // The hold surface's slab, so switching Talk on does not move the pane's edge.
  surface: { alignItems: "center", alignSelf: "stretch", backgroundColor: colors.chromeRaised, flexGrow: 1, flexShrink: 0, gap: 5, justifyContent: "center", paddingBottom: 8, paddingHorizontal: 16, paddingTop: 8 },
  fill: { flex: 1 },
  hearing: { backgroundColor: colors.accentWash },
  speaking: { backgroundColor: "rgba(240, 198, 116, 0.07)" },
  pressed: { opacity: 0.8 },
  sent: { alignSelf: "stretch", color: colors.chromeInk, fontSize: typeScale.meta, textAlign: "center" },
  sentWord: { color: colors.accent, fontWeight: "600" },
  ring: { alignItems: "center", borderColor: colors.accent, borderRadius: 36, borderWidth: 2, height: 72, justifyContent: "center", marginBottom: 2, marginTop: 4, width: 72 },
  ringHearing: { backgroundColor: colors.accent },
  ringSpeaking: { borderColor: stateColors.working },
  ringOff: { borderColor: colors.chromeFaint },
  // The microphone crossed out.
  slash: { backgroundColor: colors.chromeInk, borderRadius: 1, height: 42, position: "absolute", transform: [{ rotate: "-45deg" }], width: 2.5 },
  meter: { alignItems: "center", flexDirection: "row", gap: 3, height: 16 },
  bar: { borderRadius: 2, width: 3 },
  title: { color: colors.chromeInkStrong, fontSize: typeScale.rowTitle, fontWeight: "600", textAlign: "center" },
  titleBig: { fontSize: 24 },
  detail: { color: colors.chromeDim, fontSize: typeScale.rowSecondary, textAlign: "center" },
  music: { alignItems: "center", flexDirection: "row", gap: 5, marginTop: 2 },
  musicLabel: { color: colors.chromeFaint, fontSize: typeScale.meta },
});
