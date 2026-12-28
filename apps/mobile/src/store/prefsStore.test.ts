import { describe, expect, it, vi } from "vitest";

import { createPrefsStore, parsePersistedPrefs, PREFS_STORAGE_KEY } from "./prefsStore";
import type { KeyValueStorage } from "./secureStorage";

function fakeStore(initial: Record<string, string> = {}, options: { failRead?: boolean; failWrite?: boolean; gate?: Promise<void> } = {}) {
  const values = new Map(Object.entries(initial));
  const setItem = vi.fn(async (key: string, value: string) => {
    if (options.failWrite) throw new Error("write failed");
    values.set(key, value);
  });
  const storage: KeyValueStorage = {
    getItem: async (key) => {
      await options.gate;
      if (options.failRead) throw new Error("read failed");
      return values.get(key) ?? null;
    },
    setItem,
  };
  return { storage, values, setItem };
}

describe("parsePersistedPrefs", () => {
  it.each<[string | null, string]>([
    [null, "priority"],
    ["", "priority"],
    ["not json", "priority"],
    ["[]", "priority"],
    ["{}", "priority"],
    ['{"agentListMode":"status"}', "priority"],
    ['{"agentListMode":"workspace"}', "workspace"],
    ['{"agentListMode":"pinned"}', "pinned"],
    ['{"agentListMode":"Pinned"}', "priority"],
    ['{"agentListMode":"priority"}', "priority"],
  ])("%j → %s", (raw, mode) => {
    expect(parsePersistedPrefs(raw)).toEqual({ agentListMode: mode, agentCommand: "codex", voicePlaybackRate: 1, voiceAutoPlay: true, voiceKeepAwake: false, voicePlayScreenOff: true, terminalFontSize: 13, theme: "dark", chatMicTipDone: false });
  });

  it.each<[string, number, boolean]>([
    ['{"voicePlaybackRate":1.5,"voiceKeepAwake":true}', 1.5, true],
    ['{"voicePlaybackRate":2}', 2, false],
    // Unknown speeds and non-boolean flags fall back.
    ['{"voicePlaybackRate":3,"voiceKeepAwake":"yes"}', 1, false],
    ['{"voicePlaybackRate":"1.5","voiceKeepAwake":1}', 1, false],
  ])("voice fields %j → %s× awake=%s", (raw, rate, awake) => {
    expect(parsePersistedPrefs(raw)).toMatchObject({ voicePlaybackRate: rate, voiceAutoPlay: true, voiceKeepAwake: awake });
  });

  it("accepts only a boolean autoplay preference and defaults to the existing on behavior", () => {
    expect(parsePersistedPrefs('{"voiceAutoPlay":false}').voiceAutoPlay).toBe(false);
    expect(parsePersistedPrefs('{"voiceAutoPlay":"false"}').voiceAutoPlay).toBe(true);
  });

  it("accepts only a boolean Voice wake-lock preference and defaults it off", () => {
    expect(parsePersistedPrefs('{"voiceKeepAwake":true}').voiceKeepAwake).toBe(true);
    expect(parsePersistedPrefs('{"voiceKeepAwake":"true"}').voiceKeepAwake).toBe(false);
    expect(parsePersistedPrefs('{"voicePlayScreenOff":false}').voicePlayScreenOff).toBe(false);
    expect(parsePersistedPrefs('{"voicePlayScreenOff":"false"}').voicePlayScreenOff).toBe(true);
  });

  it("accepts only an offered terminal font size and defaults to 13", () => {
    expect(parsePersistedPrefs('{"terminalFontSize":15}').terminalFontSize).toBe(15);
    expect(parsePersistedPrefs('{"terminalFontSize":14}').terminalFontSize).toBe(13);
    expect(parsePersistedPrefs('{"terminalFontSize":"15"}').terminalFontSize).toBe(13);
  });

  it("defaults missing or unknown themes to dark and accepts Black", () => {
    expect(parsePersistedPrefs('{}').theme).toBe("dark");
    expect(parsePersistedPrefs('{"theme":"light"}').theme).toBe("dark");
    expect(parsePersistedPrefs('{"theme":"black"}').theme).toBe("black");
  });
});

describe("prefsStore", () => {
  it("defaults to priority before hydration and reads the persisted mode", async () => {
    const { storage } = fakeStore({ [PREFS_STORAGE_KEY]: '{"agentListMode":"workspace"}' });
    const store = createPrefsStore(storage);
    expect(store.getState()).toMatchObject({ agentListMode: "priority", hydrated: false });
    await store.getState().hydrate();
    expect(store.getState()).toMatchObject({ agentListMode: "workspace", hydrated: true });
  });

  it("persists a change so a fresh store on the same storage restores it", async () => {
    const { storage, values, setItem } = fakeStore();
    const store = createPrefsStore(storage);
    await store.getState().hydrate();
    store.getState().setAgentListMode("workspace");
    expect(store.getState().agentListMode).toBe("workspace");
    await vi.waitFor(() => expect(setItem).toHaveBeenCalledTimes(1));
    expect(JSON.parse(values.get(PREFS_STORAGE_KEY)!)).toEqual({ agentListMode: "workspace", agentCommand: "codex", voicePlaybackRate: 1, voiceAutoPlay: true, voiceKeepAwake: false, voicePlayScreenOff: true, terminalFontSize: 13, theme: "dark", chatMicTipDone: false });

    const restarted = createPrefsStore(storage);
    await restarted.getState().hydrate();
    expect(restarted.getState().agentListMode).toBe("workspace");

    restarted.getState().setAgentListMode("pinned");
    await vi.waitFor(() => expect(setItem).toHaveBeenCalledTimes(2));
    const again = createPrefsStore(storage);
    await again.getState().hydrate();
    expect(again.getState().agentListMode).toBe("pinned");
  });

  it("persists voice speed, autoplay, pane size and wake lock alongside the list mode", async () => {
    const { storage, values, setItem } = fakeStore({ [PREFS_STORAGE_KEY]: '{"agentListMode":"pinned"}' });
    const store = createPrefsStore(storage);
    await store.getState().hydrate();
    store.getState().setVoicePlaybackRate(2);
    store.getState().setVoiceAutoPlay(false);
    store.getState().setVoiceKeepAwake(true);
    store.getState().setVoicePlayScreenOff(false);
    // Setting the value already held writes nothing.
    store.getState().setVoiceKeepAwake(true);
    await vi.waitFor(() => expect(setItem).toHaveBeenCalledTimes(4));
    expect(JSON.parse(values.get(PREFS_STORAGE_KEY)!)).toEqual({ agentListMode: "pinned", agentCommand: "codex", voicePlaybackRate: 2, voiceAutoPlay: false, voiceKeepAwake: true, voicePlayScreenOff: false, terminalFontSize: 13, theme: "dark", chatMicTipDone: false });
    const restarted = createPrefsStore(storage);
    await restarted.getState().hydrate();
    expect(restarted.getState()).toMatchObject({ agentListMode: "pinned", voicePlaybackRate: 2, voiceAutoPlay: false, voiceKeepAwake: true, voicePlayScreenOff: false });
  });

  it("restores the terminal font size after a restart", async () => {
    const { storage, setItem } = fakeStore({});
    const store = createPrefsStore(storage);
    await store.getState().hydrate();
    store.getState().setTerminalFontSize(17);
    await vi.waitFor(() => expect(setItem).toHaveBeenCalledTimes(1));
    const restarted = createPrefsStore(storage);
    await restarted.getState().hydrate();
    expect(restarted.getState().terminalFontSize).toBe(17);
  });

  it("persists Black without changing the other preferences", async () => {
    const { storage, values, setItem } = fakeStore();
    const store = createPrefsStore(storage);
    await store.getState().hydrate();
    store.getState().setTheme("black");
    await vi.waitFor(() => expect(setItem).toHaveBeenCalledTimes(1));
    expect(JSON.parse(values.get(PREFS_STORAGE_KEY)!)).toEqual({
      agentListMode: "priority",
      agentCommand: "codex",
      voicePlaybackRate: 1,
      voiceAutoPlay: true,
      voiceKeepAwake: false,
      voicePlayScreenOff: true,
      terminalFontSize: 13,
      theme: "black",
      chatMicTipDone: false,
    });
    const restarted = createPrefsStore(storage);
    await restarted.getState().hydrate();
    expect(restarted.getState().theme).toBe("black");
  });

  it("persists the command used by the New agent shortcut", async () => {
    const { storage, values, setItem } = fakeStore();
    const store = createPrefsStore(storage);
    await store.getState().hydrate();
    store.getState().setAgentCommand("claude --dangerously-skip-permissions");
    await vi.waitFor(() => expect(setItem).toHaveBeenCalledTimes(1));
    expect(JSON.parse(values.get(PREFS_STORAGE_KEY)!).agentCommand).toBe("claude --dangerously-skip-permissions");

    const restarted = createPrefsStore(storage);
    await restarted.getState().hydrate();
    expect(restarted.getState().agentCommand).toBe("claude --dangerously-skip-permissions");
  });

  it("hydrates once: repeated calls share the read", async () => {
    const { storage } = fakeStore();
    const getItem = vi.spyOn(storage, "getItem");
    const store = createPrefsStore(storage);
    await Promise.all([store.getState().hydrate(), store.getState().hydrate()]);
    await store.getState().hydrate();
    expect(getItem).toHaveBeenCalledTimes(1);
  });

  it("lets a choice made during the read win over the disk", async () => {
    let release!: () => void;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const { storage } = fakeStore({ [PREFS_STORAGE_KEY]: '{"agentListMode":"priority"}' }, { gate });
    const store = createPrefsStore(storage);
    const hydration = store.getState().hydrate();
    store.getState().setAgentListMode("workspace");
    release();
    await hydration;
    expect(store.getState()).toMatchObject({ agentListMode: "workspace", hydrated: true });
  });

  it("falls back to the default when the read fails, and survives a failed write", async () => {
    const log = vi.spyOn(console, "log").mockImplementation(() => undefined);
    const { storage } = fakeStore({}, { failRead: true, failWrite: true });
    const store = createPrefsStore(storage);
    await store.getState().hydrate();
    expect(store.getState()).toMatchObject({ agentListMode: "priority", hydrated: true });
    store.getState().setAgentListMode("workspace");
    store.getState().setAgentListMode("priority");
    await vi.waitFor(() => expect(log).toHaveBeenCalledWith(expect.stringContaining("prefs.store.write.failed")));
    expect(store.getState().agentListMode).toBe("priority");
    log.mockRestore();
  });

  it("does not write when the mode is already what was asked for", async () => {
    const { storage, setItem } = fakeStore();
    const store = createPrefsStore(storage);
    await store.getState().hydrate();
    store.getState().setAgentListMode("priority");
    await Promise.resolve();
    expect(setItem).not.toHaveBeenCalled();
  });
});
