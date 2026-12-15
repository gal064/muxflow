// The Agents tab's Woke section (docs/design/resnooze-woke-mock.html).

import { create } from "@bufbuild/protobuf";
import { describe, expect, it } from "vitest";

import { HistoryEntrySchema, type HistoryEntry } from "../../../protocol/gen/history_pb";
import { textOf } from "../../../testing/renderTree";
import { byLabel, press, render } from "../../../testing/render";
import { AgentList } from "./AgentList";

const woke = [
  create(HistoryEntrySchema, { adapterId: "claude", nativeSessionId: "w1", title: "Docs link checker", workspaceName: "site", woke: true }),
  create(HistoryEntrySchema, { adapterId: "codex", nativeSessionId: "w2", title: "Flaky e2e triage", workspaceName: "checksum", woke: true }),
];

function list(resumed: HistoryEntry[], snoozed: HistoryEntry[], busyKey?: string) {
  return render(
    <AgentList
      empty={null}
      onLongPress={() => undefined}
      onOpen={() => undefined}
      onRefresh={() => undefined}
      onResume={(entry) => resumed.push(entry)}
      onSnooze={(entry) => snoozed.push(entry)}
      onTalk={() => undefined}
      refreshing={false}
      woke={woke}
      wokeBusyKey={busyKey}
    />,
  );
}

describe("Agents tab Woke section", () => {
  it("heads the woke sessions, resumes one on tap and snoozes it from its bell", () => {
    const resumed: HistoryEntry[] = [];
    const snoozed: HistoryEntry[] = [];
    const view = list(resumed, snoozed);
    expect(textOf(view.toJSON())).toContain("Woke 2 Docs link checker site · tap to resume Flaky e2e triage checksum · tap to resume");

    press(byLabel(view, "Docs link checker, woke, site, tap to resume"));
    expect(resumed.map((entry) => entry.nativeSessionId)).toEqual(["w1"]);
    press(byLabel(view, "Snooze Flaky e2e triage"));
    expect(snoozed.map((entry) => entry.nativeSessionId)).toEqual(["w2"]);
  });

  it("hides the bell while a session resumes", () => {
    const view = list([], [], "claude\u0000w1");
    expect(() => byLabel(view, "Snooze Docs link checker")).toThrow();
    expect(byLabel(view, "Snooze Flaky e2e triage")).toBeDefined();
  });
});
