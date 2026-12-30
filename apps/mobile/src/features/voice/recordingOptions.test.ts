import { describe, expect, it, vi } from "vitest";

import { RECORDING_PRESET } from "./recorder";
import { nativeRecordingOptions } from "./recordingOptions";

vi.mock("expo-audio", () => import("expo-audio/build/RecordingConstants"));
vi.mock("expo-file-system", () => ({}));

describe("nativeRecordingOptions", () => {
  const common = { extension: ".m4a", sampleRate: 16_000, numberOfChannels: 1, bitRate: 32_000 };

  it("lifts the Android block to the top level, where the native constructor reads it", () => {
    const flat = nativeRecordingOptions(RECORDING_PRESET, "android") as Record<string, unknown>;
    expect(flat).toMatchObject({ ...common, outputFormat: "mpeg4", audioEncoder: "aac" });
    expect(flat.audioQuality).toBeUndefined();
  });

  it("lifts the iOS block on iOS", () => {
    const flat = nativeRecordingOptions(RECORDING_PRESET, "ios") as Record<string, unknown>;
    expect(flat).toMatchObject({ ...common, outputFormat: "aac ", audioQuality: 64 });
    expect(flat.audioEncoder).toBeUndefined();
  });
});
