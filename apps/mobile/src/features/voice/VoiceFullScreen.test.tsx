// Voice mode over the whole screen (mobile-driving-voice-mock.html): the talk
// pane's toggle, and the strip over the pane with the working line and the
// newest reply's player.

import { Text, View } from "react-native";
import { describe, expect, it } from "vitest";

import { textOf, writeRender } from "../../testing/renderTree";
import { allByLabel, byLabel, press, render } from "../../testing/render";
import { ChatVoicePane } from "../chat/ui/ChatVoiceParts";
import type { VoiceController } from "./VoiceController";
import { VoiceFullScreen } from "./VoiceFullScreen";
import type { VoicePhase } from "./voiceStore";

// The pane only hands the controller to the hold surface, which nothing here presses.
const controller = {} as VoiceController;

function pane(fields: { fullScreen: boolean; phase?: VoicePhase; working?: boolean; calls?: string[] }) {
  return (
    <ChatVoicePane
      controller={controller}
      fullScreen={fields.fullScreen}
      hint=""
      onFullScreen={() => fields.calls?.push("toggle")}
      onKeyboard={() => undefined}
      onStop={() => undefined}
      onTipDone={() => undefined}
      phase={fields.phase ?? "idle"}
      stopping={false}
      tip={false}
      working={fields.working ?? false}
    />
  );
}

describe("full-screen voice mode", () => {
  it("the controls row's toggle says which way it goes, and keeps the word Speed while the agent is idle", () => {
    const calls: string[] = [];
    const view = render(pane({ fullScreen: false, calls }));
    expect(textOf(view.toJSON())).toContain("Speed");
    press(byLabel(view, "Full screen voice mode"));
    const full = render(pane({ fullScreen: true, calls }));
    press(byLabel(full, "Minimize voice mode"));
    expect(calls).toEqual(["toggle", "toggle"]);
    expect(allByLabel(full, "Full screen voice mode")).toHaveLength(0);
  });

  it("the toggle is off while a finger holds the surface, and on again for a locked take", () => {
    const holding = render(pane({ fullScreen: false, phase: "recording" }));
    expect(byLabel(holding, "Full screen voice mode").props.accessibilityState).toMatchObject({ disabled: true });
    const locked = render(pane({ fullScreen: true, phase: "recordingLocked" }));
    expect(byLabel(locked, "Minimize voice mode").props.accessibilityState).toMatchObject({ disabled: false });
  });

  it("over the pane: the working line while the agent works, and the newest reply's player", () => {
    const view = render(
      <VoiceFullScreen reply={<View accessibilityLabel="Reply read aloud" />} waiting={false} working workingSince={Date.now()}>
        {pane({ fullScreen: true, working: true })}
      </VoiceFullScreen>,
    );
    const shown = textOf(view.toJSON());
    expect(shown).toContain("Working");
    expect(shown).toContain("0s");
    expect(shown).toContain("Latest reply");
    byLabel(view, "Reply read aloud");
    // The talk pane is still all there: Stop, the toggle and the hold surface.
    byLabel(view, "Stop the agent");
    byLabel(view, "Minimize voice mode");
    expect(shown).toContain("Hold anywhere here to talk");
    writeRender("voice-full-screen-working", view.toJSON());
  });

  it("before the first reply, and with the agent idle: no working line, and the strip says there is no reply yet", () => {
    const view = render(
      <VoiceFullScreen reply={null} waiting={false} working={false} workingSince={undefined}>
        <Text>pane</Text>
      </VoiceFullScreen>,
    );
    const shown = textOf(view.toJSON());
    expect(shown).not.toContain("Working");
    expect(shown).toContain("No reply yet");
  });

  it("an agent that waits for the user says so, as the question or permission it waits on is under full screen", () => {
    const view = render(
      <VoiceFullScreen reply={null} waiting working={false} workingSince={undefined}>
        <Text>pane</Text>
      </VoiceFullScreen>,
    );
    const shown = textOf(view.toJSON());
    expect(shown).toContain("Waiting for you · minimize to answer");
    expect(shown).not.toContain("Working");
  });
});
