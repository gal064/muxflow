import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { createAudioHold } from "./audioHold";

function driver() {
  const calls: string[] = [];
  return {
    calls,
    activate: () => { calls.push("activate"); },
    deactivate: () => { calls.push("deactivate"); },
  };
}

describe("createAudioHold", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("pauses for the first holder and gives it back after the last", async () => {
    const d = driver();
    const hold = createAudioHold(d);
    hold.acquire();
    hold.acquire();
    await vi.advanceTimersByTimeAsync(0);
    expect(d.calls).toEqual(["activate"]);
    expect(hold.held).toBe(true);

    hold.release();
    await vi.advanceTimersByTimeAsync(0);
    expect(d.calls).toEqual(["activate"]);

    hold.release();
    hold.release();
    await vi.advanceTimersByTimeAsync(0);
    expect(d.calls).toEqual(["activate", "deactivate"]);
    expect(hold.held).toBe(false);
  });

  it("waits out the grace before giving it back, and an acquire meanwhile keeps it", async () => {
    const d = driver();
    const hold = createAudioHold(d, { graceMs: () => 400 });
    hold.acquire();
    await vi.advanceTimersByTimeAsync(0);
    hold.release();
    hold.acquire();
    await vi.advanceTimersByTimeAsync(1_000);
    expect(d.calls).toEqual(["activate"]);

    hold.release();
    await vi.advanceTimersByTimeAsync(399);
    expect(d.calls).toEqual(["activate"]);
    await vi.advanceTimersByTimeAsync(1);
    expect(d.calls).toEqual(["activate", "deactivate"]);
  });

  it("flush applies a release still in its grace", async () => {
    const d = driver();
    const hold = createAudioHold(d, { graceMs: () => 400 });
    hold.acquire();
    await vi.advanceTimersByTimeAsync(0);
    hold.release();
    hold.flush();
    await vi.advanceTimersByTimeAsync(0);
    expect(d.calls).toEqual(["activate", "deactivate"]);
  });

  it("waits for a running driver call, then applies the latest wish", async () => {
    const calls: string[] = [];
    let finish: () => void = () => undefined;
    const hold = createAudioHold({
      activate: () => new Promise<void>((resolve) => {
        calls.push("activate");
        finish = resolve;
      }),
      deactivate: () => { calls.push("deactivate"); },
    });
    hold.acquire();
    expect(calls).toEqual(["activate"]);
    hold.release();
    expect(calls).toEqual(["activate"]);

    finish();
    await vi.advanceTimersByTimeAsync(0);
    expect(calls).toEqual(["activate", "deactivate"]);
  });

  it("refresh takes the pause again only while held", () => {
    const d = driver();
    const hold = createAudioHold(d);
    hold.refresh();
    hold.acquire();
    hold.refresh();
    hold.release();
    hold.refresh();
    expect(d.calls).toEqual(["activate", "activate", "deactivate"]);
  });

  it("takes the pause synchronously when the driver does", () => {
    const d = driver();
    const hold = createAudioHold(d);
    hold.acquire();
    expect(d.calls).toEqual(["activate"]);
  });

  it("asks again at the next acquire after the OS refused, without looping", async () => {
    const calls: string[] = [];
    const logs: string[] = [];
    let refuse = true;
    const hold = createAudioHold({
      activate: async () => {
        calls.push("activate");
        if (refuse) throw new Error("refused by the OS");
      },
      deactivate: () => { calls.push("deactivate"); },
    }, { log: (line) => logs.push(line) });
    hold.acquire();
    await vi.advanceTimersByTimeAsync(1_000);
    expect(calls).toEqual(["activate"]);
    expect(logs).toEqual(["voice.audio.hold.failed refused by the OS"]);

    refuse = false;
    hold.acquire();
    await vi.advanceTimersByTimeAsync(0);
    expect(calls).toEqual(["activate", "activate"]);

    hold.release();
    hold.release();
    await vi.advanceTimersByTimeAsync(0);
    expect(calls).toEqual(["activate", "activate", "deactivate"]);
  });
});
