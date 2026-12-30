// The one reply player (docs/mobile/voice-mode-plan.md §5.2 "Playback").
// `VoicePlayer` is what the controller drives; `createExpoPlayer` wraps a
// single expo-audio `AudioPlayer` whose source is swapped per reply.

import { createAudioPlayer, type AudioPlayer, type AudioStatus } from "expo-audio";
import { Platform } from "react-native";

import type { PlayerStatus, VoicePlayer } from "./audioPorts";

export type { PlayerStatus, VoicePlayer } from "./audioPorts";

/** Position updates at 4 Hz: enough for a thin bar, far from a re-render storm (§2b). */
export const PLAYER_UPDATE_INTERVAL_MS = 250;

/**
 * iOS: a reply or tone that pauses or ends would otherwise turn the shared
 * audio session off, and paused music would resume between turns; the audio
 * hold turns it off when voice mode is left. Android pauses other audio with
 * its own focus request, and a player that kept its focus would keep them
 * paused after voice mode.
 */
export const KEEP_AUDIO_SESSION_ACTIVE = Platform.OS === "ios";

export function createExpoPlayer(): VoicePlayer {
  let player: AudioPlayer | undefined;
  let rate = 1;
  // Applied per load: on iOS the pitch algorithm lives on the AVPlayerItem that
  // `replace` creates, and `setPlaybackRate` is what sets it.
  const applyRate = (): void => {
    if (!player) return;
    player.shouldCorrectPitch = true;
    player.setPlaybackRate(rate, "high");
  };
  const listeners = new Set<(status: PlayerStatus) => void>();
  const ensure = (): AudioPlayer => {
    if (player) return player;
    player = createAudioPlayer(null, { updateInterval: PLAYER_UPDATE_INTERVAL_MS, keepAudioSessionActive: KEEP_AUDIO_SESSION_ACTIVE });
    player.addListener("playbackStatusUpdate", (status: AudioStatus) => {
      const mapped: PlayerStatus = {
        positionMs: Math.round(status.currentTime * 1000),
        durationMs: Number.isFinite(status.duration) ? Math.round(status.duration * 1000) : 0,
        playing: status.playing,
        finished: status.didJustFinish,
      };
      for (const listener of listeners) listener(mapped);
    });
    return player;
  };
  return {
    load(uri) {
      ensure().replace({ uri });
      applyRate();
    },
    play() {
      ensure().play();
    },
    pause() {
      player?.pause();
    },
    stop() {
      if (!player) return;
      player.pause();
      player.seekTo(0).catch(() => undefined);
    },
    seek(positionMs) {
      player?.seekTo(Math.max(0, positionMs) / 1000).catch(() => undefined);
    },
    setRate(next) {
      rate = next;
      applyRate();
    },
    onStatus(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    release() {
      if (!player) return;
      // `remove` only forgets the player natively; `release` is what tears it
      // down. Pause first so audio focus goes back, and `remove` before `release`
      // because native calls throw once it is released. An idle player is not
      // paused: on iOS that deactivates the audio session under a live recording.
      if (player.playing) player.pause();
      player.remove();
      player.release();
      player = undefined;
    },
  };
}
