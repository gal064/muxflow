// Voice mode's full-screen toggle as a screen gets it from `useVoiceMode`
// (mobile-driving-voice-mock.html): on and off, Android's Back, leaving voice
// mode, and the screen kept awake. The controller is a stand-in; the hook's
// own state is what is under test.

import { View } from "react-native";
import { act } from "react-test-renderer";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { pressHardwareBack } from "../../testing/stubs/reactNative";
import { textOf } from "../../testing/renderTree";
import { allByLabel, byLabel, press, render, rerender } from "../../testing/render";
import { useVoiceMode, type VoiceRouting } from "./useVoiceMode";
import { voiceStore } from "./voiceStore";

const awake = vi.hoisted(() => ({ tags: new Set<string>() }));
vi.mock("expo-keep-awake", async () => {
  const { useEffect } = await import("react");
  return {
    activateKeepAwakeAsync: async () => undefined,
    deactivateKeepAwake: async () => undefined,
    useKeepAwake: (tag: string) => {
      useEffect(() => {
        awake.tags.add(tag);
        return () => void awake.tags.delete(tag);
      }, [tag]);
    },
  };
});
vi.mock("./sharedAudio", () => ({ sharedAudio: () => ({}) }));
vi.mock("../../session/AndroidConnectionServices", () => ({ androidConnectionServices: () => ({ isScreenOffOrLocked: () => false }) }));
vi.mock("../../session/backgroundTimer", () => ({ backgroundTimer: () => ({}) }));
vi.mock("../../ssh/MuxflowSsh", () => ({ muxflowSsh: () => ({ keepAlive: () => undefined }) }));
vi.mock("../../session/connectionManager", () => ({ getConnection: () => undefined, toast: () => undefined }));
vi.mock("./voiceRegistry", () => ({
  voiceRegistry: {
    get: () => undefined,
    end: async () => undefined,
    release: async () => undefined,
    open: () => ({
      sessionKey: "full-screen-test",
      isDisposed: false,
      forChat: true,
      setPlaybackRate: () => undefined,
      setAutoPlay: () => undefined,
      setTalkElsewhere: () => undefined,
      refreshStatus: async () => undefined,
      focus: () => undefined,
      blur: () => undefined,
    }),
  },
}));

const routing: VoiceRouting = {
  chat: true,
  inVoiceMode: () => true,
  send: async () => true,
  orphan: async () => true,
  canSubmit: () => true,
};

function Screen({ voiceMode, working = false, gone = false }: { voiceMode: boolean; working?: boolean; gone?: boolean }) {
  const { parts } = useVoiceMode({
    paneId: "p1",
    sessionId: "s1",
    serverIdentity: "server",
    voiceMode,
    connected: true,
    gone,
    screenHint: "",
    working,
    waiting: false,
    stopping: false,
    onStop: () => undefined,
    onKeyboard: () => undefined,
    dictate: async () => undefined,
    routing,
  });
  return <View>{voiceMode && parts?.ready ? parts.pane : null}</View>;
}

describe("useVoiceMode: full screen", () => {
  beforeEach(() => {
    voiceStore.getState().setReadiness("ready", "");
    awake.tags.clear();
  });
  afterEach(() => {
    voiceStore.getState().resetHostStatus();
  });

  it("the toggle fills the screen with the pane and its strip, and Minimize puts it back", () => {
    const view = render(<Screen voiceMode />);
    expect(textOf(view.toJSON())).not.toContain("No reply yet");
    press(byLabel(view, "Full screen voice mode"));
    expect(textOf(view.toJSON())).toContain("No reply yet");
    // The screen stays on in full screen, whatever the preference says.
    expect(awake.tags.has("muxflow-voice-mode")).toBe(true);
    press(byLabel(view, "Minimize voice mode"));
    expect(textOf(view.toJSON())).not.toContain("No reply yet");
    byLabel(view, "Full screen voice mode");
  });

  it("Android's Back minimizes, and then leaves the screen as before", () => {
    const view = render(<Screen voiceMode />);
    press(byLabel(view, "Full screen voice mode"));
    let took = false;
    act(() => {
      took = pressHardwareBack();
    });
    expect(took).toBe(true);
    byLabel(view, "Full screen voice mode");
    expect(pressHardwareBack()).toBe(false);
  });

  it("leaving voice mode ends full screen: back in voice mode, the pane is in its place", () => {
    const view = render(<Screen voiceMode />);
    press(byLabel(view, "Full screen voice mode"));
    rerender(view, <Screen voiceMode={false} />);
    rerender(view, <Screen voiceMode />);
    byLabel(view, "Full screen voice mode");
    expect(allByLabel(view, "Minimize voice mode")).toHaveLength(0);
  });

  it("a pane that went takes full screen with it, so Back leaves the screen at once", () => {
    const view = render(<Screen voiceMode />);
    press(byLabel(view, "Full screen voice mode"));
    rerender(view, <Screen gone voiceMode />);
    expect(pressHardwareBack()).toBe(false);
  });

  it("while the agent works, the strip says so", () => {
    const view = render(<Screen voiceMode working />);
    press(byLabel(view, "Full screen voice mode"));
    expect(textOf(view.toJSON())).toContain("Working");
  });
});
