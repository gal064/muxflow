import { describe, expect, it, vi } from "vitest";

import { HostError, RequestTimeoutError } from "../../protocol/HostConnection";
import { ChatFileLinks, couldNotTell, MAX_PROBES, OFFLINE_RETRY_MS, PROBE_ATTEMPTS, PROBES_AT_ONCE, type ProbeAnswer } from "./chatFileLinks";

function deferred() {
  let settle!: (answer: ProbeAnswer) => void;
  const promise = new Promise<ProbeAnswer>((resolve) => { settle = resolve; });
  return { promise, settle };
}

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

describe("chat file links", () => {
  it("asks about each path once, four at a time as the desktop does, and tells who is drawing it", async () => {
    expect(PROBES_AT_ONCE).toBe(4);
    const answers = new Map<string, ReturnType<typeof deferred>>();
    const probe = vi.fn((path: string) => {
      const answer = deferred();
      answers.set(path, answer);
      return answer.promise;
    });
    const links = new ChatFileLinks(probe, vi.fn(), vi.fn());
    const changed = vi.fn();
    links.subscribe("src/b.rs", changed);
    for (const name of ["a", "b", "c", "d", "e", "f", "a"]) links.ask(`src/${name}.rs`);
    const asked = () => probe.mock.calls.map(([path]) => path);
    expect(asked()).toEqual(["src/a.rs", "src/b.rs", "src/c.rs", "src/d.rs"]);
    expect(links.get("src/e.rs")).toBe("pending");
    // An answer out of order links its own path and lets the next one go.
    answers.get("src/b.rs")!.settle("exists");
    await flush();
    expect(links.get("src/b.rs")).toBe("exists");
    expect(links.get("src/a.rs")).toBe("pending");
    expect(changed).toHaveBeenCalledTimes(1);
    expect(asked()).toEqual(["src/a.rs", "src/b.rs", "src/c.rs", "src/d.rs", "src/e.rs"]);
    answers.get("src/a.rs")!.settle("missing");
    await flush();
    expect(links.get("src/a.rs")).toBe("missing");
    expect(asked()).toHaveLength(6);
  });

  it("opens an edit's changes through its own opener, and a later tap stands instead", () => {
    const opener = vi.fn();
    const editOpener = vi.fn();
    const links = new ChatFileLinks(async () => "exists", opener, editOpener);
    links.edit("src/a.rs");
    expect(opener).not.toHaveBeenCalled();
    expect(editOpener.mock.calls[0]![0]).toBe("src/a.rs");
    const first = editOpener.mock.calls[0]![1] as () => boolean;
    expect(first()).toBe(true);
    links.open("src/b.rs");
    expect(first()).toBe(false);
  });

  it("asks again a little later what it could not ask, and not once the conversation is left", async () => {
    vi.useFakeTimers();
    try {
      let online = false;
      const probe = vi.fn(async () => (online ? "exists" : "offline") as ProbeAnswer);
      const links = new ChatFileLinks(probe, vi.fn(), vi.fn());
      links.ask("src/a.rs");
      await vi.advanceTimersByTimeAsync(0);
      online = true;
      await vi.advanceTimersByTimeAsync(OFFLINE_RETRY_MS);
      expect(links.get("src/a.rs")).toBe("exists");

      online = false;
      links.ask("src/b.rs");
      await vi.advanceTimersByTimeAsync(0);
      links.hide();
      online = true;
      const asked = probe.mock.calls.length;
      await vi.advanceTimersByTimeAsync(OFFLINE_RETRY_MS * 2);
      expect(probe.mock.calls.length).toBe(asked);
    } finally {
      vi.useRealTimers();
    }
  });

  it("asks again on reconnecting what it could not ask offline", async () => {
    let online = false;
    const probe = vi.fn(async () => (online ? "exists" : "offline") as ProbeAnswer);
    const links = new ChatFileLinks(probe, vi.fn(), vi.fn());
    links.ask("src/a.rs");
    await flush();
    expect(links.get("src/a.rs")).toBe("pending");
    online = true;
    links.resume();
    await flush();
    expect(links.get("src/a.rs")).toBe("exists");
  });

  it("stops asking after as many paths as a conversation may ask about", () => {
    const probe = vi.fn(() => new Promise<ProbeAnswer>(() => undefined));
    const links = new ChatFileLinks(probe, vi.fn(), vi.fn());
    for (let index = 0; index <= MAX_PROBES; index += 1) links.ask(`src/${index}.rs`);
    expect(links.get(`src/${MAX_PROBES - 1}.rs`)).toBe("pending");
    expect(links.get(`src/${MAX_PROBES}.rs`)).toBeUndefined();
  });

  it("asks again when the host could not tell, a few times at most", async () => {
    const probe = vi.fn(async (path: string) => (path === "src/a.rs" && probe.mock.calls.length < 2 ? "retry" : path === "src/b.rs" ? "retry" : "exists") as ProbeAnswer);
    const links = new ChatFileLinks(probe, vi.fn(), vi.fn());
    links.ask("src/a.rs");
    links.ask("src/b.rs");
    await flush();
    await flush();
    expect(links.get("src/a.rs")).toBe("exists");
    expect(links.get("src/b.rs")).toBe("missing");
    expect(probe.mock.calls.filter(([path]) => path === "src/b.rs")).toHaveLength(PROBE_ATTEMPTS);
  });

  it("asks nothing while the conversation is not on screen, and lets a tap from before it was left open nothing", async () => {
    const probe = vi.fn(async () => "exists" as ProbeAnswer);
    const opener = vi.fn();
    const links = new ChatFileLinks(probe, opener, vi.fn());
    links.hide();
    links.ask("src/a.rs");
    await flush();
    expect(probe).not.toHaveBeenCalled();
    links.show();
    await flush();
    expect(links.get("src/a.rs")).toBe("exists");

    links.open("src/a.rs");
    const first = opener.mock.calls[0]![1] as () => boolean;
    expect(first()).toBe(true);
    links.open("src/b.rs");
    // A later tap stands instead.
    expect(first()).toBe(false);
    const second = opener.mock.calls[1]![1] as () => boolean;
    links.hide();
    expect(second()).toBe(false);
  });

  it("tells a slow or moved host from a file that is not there", () => {
    expect(couldNotTell(new RequestTimeoutError(1n))).toBe(true);
    expect(couldNotTell(new HostError("bad_request", "stale terminal file path request: pane changed during resolution"))).toBe(true);
    expect(couldNotTell(new HostError("bad_request", "/x/a.rs does not exist"))).toBe(false);
  });
});
