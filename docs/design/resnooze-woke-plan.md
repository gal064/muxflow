# Woke sessions on the phone, and re-snooze

Mock: `resnooze-woke-mock.html`.

## Problem

1. When a snooze ends, desktop shows the session as a headless card above the
   Agents list. The phone shows only a toast, and lists history only while
   History is open.
2. A woke session can't be snoozed again without resuming it first.
3. History carries a Wake now button and, on the phone, an All / Snoozed
   filter. Neither is needed.

## Decisions (agreed)

- **Woke section** at the top of the Agents view on both apps, headed and
  counted like "Needs you", in every ordering. It holds woke sessions only;
  sessions still snoozed stay in History.
- **Snooze button on Woke rows** on both apps: a new bell-with-z's icon
  (`Glyph::Snooze` on desktop, `SnoozeIcon` on the phone, the same 16-unit
  SVG). The phone's opens the Snooze sheet, and the desktop's opens the Snooze
  menu. Tapping or clicking the row itself resumes the session.
- **History:** remove Wake now on both apps. Tapping or clicking a snoozed
  row already resumes it, and the resume clears the snooze. Also remove the
  phone's All / Snoozed filter. History gets no snooze button.

## Host and protocol

Snoozing a woke session needs no host change. `history_dispatch::snooze`
handles a session that isn't running: it validates the time, skips the scope
check and the pane close, and sets `snoozed_until` while clearing `woke`. Add
a host test that pins this: snoozing a woke entry works without a topology.

Removing Wake now deletes its path, per the repo rule:
`HISTORY_ACTION_WAKE` (`reserved 4;` in `history.proto`), `History::wake`, the
`Action::Wake` arm in `history_dispatch.rs`, the desktop's `history::wake`, and
the phone's `historyWake` / `HistoryClient.wake`. It ships in one release with
both apps. `PROTOCOL_MAJOR` stays the same: a phone that hasn't updated only
loses Wake now, which the host refuses as an unknown action.

## Phone (`apps/mobile`)

1. **Keep history listed while connected,** as desktop does (it lists on
   connect and on every event with a new generation). `connectionManager`
   holds a `HistoryClient.watch()` for as long as it is connected.
   - Cost: the host bumps `generation` on every activity change, so this
     means one LIST per change. Desktop already pays this. If it shows on a
     busy host, coalesce to one LIST per ~1 s in `HistoryClient.list()`.
2. **`historyModel.ts`**:
   - Add `wokeEntries(entries)`, which returns
     `entries.filter(e => e.woke && !e.running)`.
   - Remove `HistoryFilter`, `historyRows`' filter parameter and `isSnoozed`.
3. **Shared resume:** move resume out of `HistoryScreen` into a
   `useResumeSession()` hook (resume, `waitForPane`, `paneRoute`, toasts, busy
   key). History and the Agents tab both use it.
4. **Agents tab** (`AgentList` `ListHeaderComponent`, `app/home/agents.tsx`):
   - Section: a "Woke" heading and count first.
   - Rows: ordinary agent rows with a dashed sleep mark in place of the
     status dot, and "<workspace> · tap to resume" with the last part in
     accent. There's no wake time, because the host zeroes it when the snooze
     ends.
   - Tapping a row resumes it.
   - A 40 dp bell button sits where the Talk button goes and opens the
     existing `SnoozeSheet`.
   - Accessibility: the label is "<title>, woke, tap to resume", with a
     "Snooze" action; the button is labelled "Snooze <title>".
   - When there are no running agents, the Woke section still shows above the
     empty state.
5. **`SnoozeSheet`**: a `running` prop picks the help line. It stays
   "Closes the session now…" for a running agent and becomes "Sets a new wake
   time. It comes back in History when it wakes." for a woke one. On a pick,
   call `historyClient.snooze`, then toast "Snoozed until X." (existing copy).
6. **History** (`HistoryView.tsx`, `HistoryScreen.tsx`):
   - Remove the Wake now button and its accessibility action, the
     All / Snoozed segment, and the "Nothing is snoozed" empty state.
   - A snoozed row's accessibility hint becomes "Wakes and resumes it".
7. **Woke toast:** "Resume it from History." becomes "It's at the top of
   Agents."
8. **Tests:**
   - `history.test.ts`: `wokeEntries`.
   - `HistoryView.test.tsx`: no Wake now, no segment.
   - Agents tab: the Woke section, the bell opening the sheet, and the
     snooze request.
   - `HistoryClient`: the connection-level watch lists on connect and on
     events.

## Desktop (`apps/desktop-gpui`)

1. **Woke section** (`agents/view.rs`, `history_view::woke_rows`):
   - Replace the bordered cards with a "Woke" heading and count, using the
     list's own `heading()` / `list_divider`, above the other groups in every
     sort mode.
   - Rows use the agent-row layout with a dashed sleep mark and an accent
     "click to resume". Clicking resumes.
   - A 22 px ghost bell button (new `Glyph::Snooze` in `ui/icons.rs`, with a
     "Snooze" tooltip and accessibility label) opens the Snooze menu as a
     popover and stops propagation, so the click doesn't resume.
2. **Snooze by entry:**
   - `agents/history.rs`: add `snooze_entry(profile_id, entry, until, label,
     cx)`, which needs no `AgentRecord`. The existing `snooze(agent, …)` and
     it share one private helper.
   - `history_view.rs`: split the menu builder so the agent row and the woke
     row share it. `pick_time` takes a target enum, `Agent(AgentRecord)` or
     `Entry(profile, HistoryEntry)`.
3. **History overlay:** remove the Wake now button. A snoozed row's
   accessibility label says "wakes and resumes".
4. **Tests:**
   - Unit: the woke rows and the menu target.
   - One `--test it` integration test: with a woke entry, click the bell →
     In 1 hour, and assert the SNOOZE request has the right target and time.

## QA (gdev_cycle)

- Snooze an idle agent for 1 minute. When it wakes, it appears under Woke on
  both apps. Tap it on the phone: it resumes, its terminal opens, and the row
  leaves Woke on both.
- On both apps, snooze a woke row again to Tomorrow 09:00 with the bell. It
  leaves Woke, appears under Snoozed in History with the new time, and no pane
  opens or closes.
- History: tapping or clicking a snoozed row resumes it. There's no Wake now,
  and the phone has no filter.
- Disconnect the phone while a session is woke, then reconnect: Woke shows it
  without opening History.
- Check the new rows and buttons with VoiceOver and TalkBack.

## Risk, confidence, complexity

- Confidence 85: the host path already exists, and the UI is settled in the
  mock.
- Risk 25: the phone now lists history all the time, which means more
  traffic; check it on a busy host. Removing the WAKE action is a wire change,
  so it needs the phone, the desktop and the host in one release.
- Complexity 15: one hook extracted, one model helper, a Woke section and an
  icon on each app, and one shared menu builder. Removing Wake now and the
  filter takes code out.
