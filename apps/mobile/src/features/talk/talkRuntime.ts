// Talk mode's singletons. The native and expo imports are required lazily, so
// `talkDriver.ts` stays testable without a phone. Nothing here imports the
// chat or the voice registry: `voice/sharedAudio.ts` imports this.

import { createStore } from "zustand/vanilla";

import { backgroundTimer } from "../../session/backgroundTimer";
import { log } from "../../session/log";
import { prefsStore } from "../../store/prefsStore";
import { talkConfig, talkNative } from "./native";
import { createTalkLiveStore, TalkDriver } from "./talkDriver";

/** The agent a talk is with. */
export interface ActiveTalk {
  paneId: string;
  sessionId: string;
  serverIdentity: string;
  /** The agent's name, for the bar and the notification. */
  title: string;
  /** A chat pane (its messages can be sent now); otherwise a terminal agent. */
  chat: boolean;
}

/** One talk at a time, app-wide. `talkSession.ts` is its only writer. */
export const talkStore = createStore<{ active: ActiveTalk | undefined }>(() => ({ active: undefined }));

export const talkLiveStore = createTalkLiveStore();

/** A talk is on: the engine has the microphone and plays the replies. */
export function talkActive(): boolean {
  return talkStore.getState().active !== undefined;
}

/** `paneId` on `serverIdentity` is the agent the talk is with. */
export function talkingWith(active: ActiveTalk | undefined, serverIdentity: string, paneId: string): boolean {
  return active !== undefined && active.paneId === paneId && active.serverIdentity === serverIdentity;
}

let actionHandler: ((action: "mute" | "end") => void) | undefined;

/** `talkSession.ts` takes the notification's buttons. */
export function onTalkAction(handler: (action: "mute" | "end") => void): void {
  actionHandler = handler;
}

export const talkDriver = new TalkDriver({
  engine: talkNative,
  config: () => talkConfig(prefsStore.getState().talkCallAudio, !prefsStore.getState().talkCarStandard),
  live: talkLiveStore,
  timer: backgroundTimer,
  readClip: (uri) => {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const { File } = require("expo-file-system") as typeof import("expo-file-system");
    return new File(uri).bytes();
  },
  deleteClip: (uri) => {
    try {
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const { File } = require("expo-file-system") as typeof import("expo-file-system");
      const file = new File(uri);
      if (file.exists) file.delete();
    } catch {
      // Already gone is the outcome we wanted.
    }
  },
  micPermission: async () => {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const audio = require("expo-audio") as typeof import("expo-audio");
    const current = await audio.getRecordingPermissionsAsync();
    if (current.granted) return true;
    return (await audio.requestRecordingPermissionsAsync()).granted;
  },
  onAction: (action) => actionHandler?.(action),
  log,
});

let callAudio = prefsStore.getState().talkCallAudio;
let carStandard = prefsStore.getState().talkCarStandard;
prefsStore.subscribe((state) => {
  if (state.talkCallAudio === callAudio && state.talkCarStandard === carStandard) return;
  callAudio = state.talkCallAudio;
  carStandard = state.talkCarStandard;
  talkDriver.configChanged();
});
