import * as Clipboard from "expo-clipboard";
import { useKeepAwake } from "expo-keep-awake";
import { Stack } from "expo-router";
import { useEffect, useRef, useState } from "react";
import { Pressable, ScrollView, StyleSheet, Text, View } from "react-native";

import { talkNative, type TalkEvent } from "../../src/features/talk/native";
import { talkActive } from "../../src/features/talk/talkRuntime";
import { log } from "../../src/session/log";

/** Colours from design doc §10.1, hardcoded: this screen is a bench tool, not product UI. */
const C = { bg: "#282c34", raised: "#2c313a", border: "#3e4451", ink: "#c4c8c6", inkStrong: "#ffffff", dim: "#8f96a1", accent: "#7aa6da", accentInk: "#282c34", warn: "#e5c07b" };

/** The tests, in the order of the parked checklist. `music`: what Spotify should be doing when it starts. */
const TESTS: readonly { id: string; title: string; music: string; time: string }[] = [
  { id: "routes", title: "1  Routes", music: "any", time: "instant" },
  { id: "timing", title: "2  Timing", music: "PLAYING", time: "2 min" },
  { id: "routing", title: "3  Routing", music: "PLAYING", time: "2 min" },
  { id: "call", title: "4  Call link", music: "PLAYING", time: "2 min" },
  { id: "musicSilent", title: "6a Music, silent", music: "PLAYING", time: "3 min" },
  { id: "musicSpeak", title: "6b Music, speak", music: "PLAYING", time: "2 min" },
  { id: "check", title: "7  Quick check", music: "PLAYING", time: "25 s" },
  { id: "screen", title: "8  Screening NEW", music: "PLAYING", time: "2.5 min" },
  { id: "echoAssistant", title: "9  Echo: assistant NEW", music: "PAUSED", time: "1 min" },
  { id: "echoCall", title: "10 Echo: call link NEW", music: "PAUSED", time: "1 min" },
  { id: "echoMedia", title: "11 Echo: music channel NEW", music: "PAUSED 10 s", time: "1 min" },
];

/**
 * DIAGNOSTIC BUILD ONLY (branch diag/talk-exchange). Runs the audio lab's tests and shows their
 * results, which also go to the app log. Nothing here changes how voice mode or Talk behave.
 */
export default function AudioLabScreen() {
  useKeepAwake();
  const [lines, setLines] = useState<string[]>([]);
  const [status, setStatus] = useState("");
  const [running, setRunning] = useState<string | undefined>();
  const [note, setNote] = useState("");
  const all = useRef<string[]>([]);

  useEffect(() => {
    const native = talkNative();
    if (!native) return undefined;
    const subscription = native.addListener("onTalkEvent", (event: TalkEvent) => {
      if (event.type !== "lab") return;
      if (event.line !== undefined) {
        const line = `lab ${event.line}`;
        log(line);
        all.current = [...all.current, `${new Date().toISOString().slice(11, 23)} ${line}`];
        setLines(all.current.slice(-60));
      }
      if (event.status !== undefined) setStatus(event.status);
      if (event.done) setRunning(undefined);
    });
    return () => {
      subscription.remove();
      native.labStop?.();
    };
  }, []);

  const run = async (id: string): Promise<void> => {
    const native = talkNative();
    if (!native) {
      setNote("The audio lab is Android only.");
      return;
    }
    if (talkActive()) {
      setNote("End the talk first.");
      return;
    }
    try {
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const audio = require("expo-audio") as typeof import("expo-audio");
      const permission = await audio.getRecordingPermissionsAsync();
      if (!permission.granted && !(await audio.requestRecordingPermissionsAsync()).granted) {
        setNote("The lab needs the microphone permission.");
        return;
      }
      setNote("");
      setStatus("");
      setRunning(id);
      native.labRun?.(id);
    } catch (error) {
      setRunning(undefined);
      setNote(error instanceof Error ? error.message : "The test could not start.");
    }
  };

  return (
    <View style={styles.root}>
      <Stack.Screen options={{ title: "Audio lab (diagnostic)" }} />
      <View style={styles.tests}>
        {TESTS.map((test) => (
          <Pressable
            accessibilityLabel={`Lab test ${test.id}`}
            accessibilityRole="button"
            disabled={running !== undefined}
            key={test.id}
            onPress={() => void run(test.id)}
            style={[styles.test, running === test.id && styles.testRunning, running !== undefined && running !== test.id && styles.testOff]}
          >
            <Text style={styles.testTitle}>{test.title}</Text>
            <Text style={styles.testHelp}>music {test.music} · {test.time}</Text>
          </Pressable>
        ))}
      </View>
      <View style={styles.bar}>
        <Pressable accessibilityLabel="Lab stop" accessibilityRole="button" onPress={() => talkNative()?.labStop?.()} style={styles.action}>
          <Text style={styles.actionText}>Stop</Text>
        </Pressable>
        <Pressable
          accessibilityLabel="Lab copy results"
          accessibilityRole="button"
          onPress={() => void Clipboard.setStringAsync(all.current.join("\n")).then(() => setNote(`Copied ${all.current.length} lines.`))}
          style={styles.action}
        >
          <Text style={styles.actionText}>Copy results</Text>
        </Pressable>
        <Pressable
          accessibilityLabel="Lab clear"
          accessibilityRole="button"
          onPress={() => {
            all.current = [];
            setLines([]);
            setNote("");
          }}
          style={styles.action}
        >
          <Text style={styles.actionText}>Clear</Text>
        </Pressable>
      </View>
      {status !== "" || running !== undefined ? <Text style={styles.status}>{status || "Running…"}</Text> : null}
      {note !== "" ? <Text style={styles.note}>{note}</Text> : null}
      <ScrollView style={styles.log}>
        {lines.map((line, index) => (
          <Text key={`${index}-${line.slice(0, 24)}`} selectable style={styles.line}>{line}</Text>
        ))}
      </ScrollView>
    </View>
  );
}

const styles = StyleSheet.create({
  root: { backgroundColor: C.bg, flex: 1, padding: 12 },
  tests: { flexDirection: "row", flexWrap: "wrap", gap: 8 },
  test: { backgroundColor: C.raised, borderColor: C.border, borderRadius: 8, borderWidth: 1, minHeight: 56, paddingHorizontal: 10, paddingVertical: 8, width: "31.5%" },
  testRunning: { borderColor: C.accent, borderWidth: 2 },
  testOff: { opacity: 0.4 },
  testTitle: { color: C.inkStrong, fontSize: 14, fontWeight: "700" },
  testHelp: { color: C.dim, fontSize: 11, marginTop: 2 },
  bar: { flexDirection: "row", gap: 8, marginTop: 10 },
  action: { backgroundColor: C.accent, borderRadius: 8, minHeight: 44, justifyContent: "center", paddingHorizontal: 14 },
  actionText: { color: C.accentInk, fontSize: 14, fontWeight: "700" },
  status: { color: C.warn, fontSize: 20, fontWeight: "700", lineHeight: 26, marginTop: 12 },
  note: { color: C.inkStrong, fontSize: 14, marginTop: 8 },
  log: { borderColor: C.border, borderRadius: 8, borderWidth: 1, flex: 1, marginTop: 10, padding: 8 },
  line: { color: C.ink, fontFamily: "monospace", fontSize: 11, lineHeight: 15, marginBottom: 6 },
});
