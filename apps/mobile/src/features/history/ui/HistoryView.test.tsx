// The phone mock "History", and Snooze from the agent's long-press menu
// (docs/design/chat-mock.html, resnooze-woke-mock.html), rendered from
// scripted history entries.

import { create } from "@bufbuild/protobuf";
import { useState } from "react";
import { describe, expect, it } from "vitest";

import { HistoryEntrySchema, type HistoryEntry } from "../../../protocol/gen/history_pb";
import { textOf, writeRender } from "../../../testing/renderTree";
import { allByLabel, byLabel, byText, press, render, type } from "../../../testing/render";
import { historyRows } from "../historyModel";
import { at, historyEntries, NOW } from "../testing";
import { HistoryView } from "./HistoryView";
import { SnoozeSheet } from "./SnoozeSheet";

const provider = (adapterId: string) => (adapterId === "codex" ? "Codex" : "Claude Code");

function Harness({ entries, opened, error = "", loading = false }: { entries: HistoryEntry[]; opened: string[]; error?: string; loading?: boolean }) {
  const [query, setQuery] = useState("");
  return (
    <HistoryView
      busyKey={undefined}
      error={error}
      loading={loading}
      now={NOW}
      onOpen={(entry) => opened.push(entry.nativeSessionId)}
      onQuery={setQuery}
      query={query}
      rows={historyRows(entries, query, provider)}
      total={entries.length}
    />
  );
}

describe("phone history mock", () => {
  it("History: search, then one row per session with its time, snoozed first", () => {
    const opened: string[] = [];
    const view = render(<Harness entries={historyEntries()} opened={opened} />);
    const shown = textOf(view.toJSON());
    expect(shown).toContain("Search sessions");
    expect(shown).not.toContain("All Snoozed");
    expect(shown).not.toContain("Wake now");
    expect(shown).toContain("SNOOZED Docs link checker Mon 09:00 RUNNING Wrapped link bug RECENT File links on mobile yesterday Release notes Mon OSC 8 hyperlink support 12 Oct");
    // A running row shows no word, but its label still says it runs.
    expect(byLabel(view, /^Wrapped link bug,/).props.accessibilityLabel).toBe("Wrapped link bug, muxflow, running");
    // Opening a snoozed one wakes it: the resume ends the snooze.
    expect(byLabel(view, /^Docs link checker,/).props.accessibilityHint).toBe("Wakes and resumes it");
    writeRender("history", view.toJSON());

    press(byLabel(view, /^Wrapped link bug,/));
    press(byLabel(view, /^Docs link checker,/));
    expect(opened).toEqual(["s1", "s3"]);

    type(byLabel(view, "Search sessions"), "site");
    expect(textOf(view.toJSON())).not.toContain("Wrapped link bug");
    expect(allByLabel(view, /^(Docs link checker|Release notes),/)).toHaveLength(2);
  });

  it("marks a woken session, and says when nothing matches or history is unavailable", () => {
    const woke = create(HistoryEntrySchema, { adapterId: "claude", nativeSessionId: "w1", title: "Docs link checker", woke: true, workspaceName: "site" });
    const view = render(<Harness entries={[woke, ...historyEntries()]} opened={[]} />);
    expect(textOf(view.toJSON())).toContain("Docs link checker woke");
    type(byLabel(view, "Search sessions"), "zzz");
    expect(textOf(view.toJSON())).toContain("No matching sessions");

    const unavailable = render(<Harness entries={[]} error="History isn't available on this host yet." opened={[]} />);
    expect(textOf(unavailable.toJSON())).toContain("History isn't available on this host yet.");
    const empty = render(<Harness entries={[]} opened={[]} />);
    expect(textOf(empty.toJSON())).toContain("No sessions yet");
  });

  it("Snooze: the desktop's intervals, each a tap", () => {
    const picked: number[] = [];
    const view = render(<SnoozeSheet now={NOW} onDismiss={() => undefined} onPick={(untilMs) => picked.push(untilMs)} title="Docs link checker" visible />);
    const shown = textOf(view.toJSON());
    expect(shown).toContain("Snooze Docs link checker");
    expect(shown).toContain("Closes the session now.");
    for (const label of ["In 1 hour", "In 3 hours", "Tomorrow, 09:00", "Monday, 09:00"]) expect(shown).toContain(label);
    writeRender("snooze", view.toJSON());
    press(byText(view, "Tomorrow, 09:00"));
    expect(picked).toEqual([Number(at(1, 9))]);
  });

  it("Snooze for a woke session sets a new wake time and closes nothing", () => {
    const view = render(<SnoozeSheet now={NOW} onDismiss={() => undefined} onPick={() => undefined} running={false} title="Docs link checker" visible />);
    const shown = textOf(view.toJSON());
    expect(shown).toContain("Sets a new wake time.");
    expect(shown).not.toContain("Closes the session now.");
  });
});
