---
name: muxflow
description: Use when starting, reading, or messaging Claude Code, Codex, pi, OpenCode or other CLI agents running in tmux on a Muxflow host, or when asked to create, edit, pause, or check a Muxflow automation (a scheduled agent run).
---

# Muxflow

Muxflow runs agents as tmux panes. Its helper tracks the agents it has adapters
for (Claude Code, Codex, pi, OpenCode) in `agents.json` in the state directory:

- Linux: `~/.local/state/muxflow/`
- macOS: `~/Library/Application Support/dev.muxflow.desktop/`

## Find an agent

Query `agents.json` for the record you need, not the whole file. Each entry in
`.agents` has `adapter_id` (`claude-code`, `codex`, `pi`, `opencode`), `native_session_id`,
`lifecycle` (1 working, 2 blocked on the user, 3 idle, 4 unknown: no hooks) and `route.pane_id`.

```sh
jq '.agents[] | {adapter_id, native_session_id, lifecycle, pane: .route.pane_id, session: .route.session_name_fallback, window: .route.window_name_fallback}' ~/.local/state/muxflow/agents.json
```

Then check the pane's mode. `tmux show-options -pqv -t <pane> @muxflow-chat` is
empty for a terminal pane and names the adapter for a chat pane. pi
always runs in a terminal pane.

Any other CLI agent is not in `agents.json`. It is an ordinary terminal pane:
find it with `tmux list-panes -a -F '#{pane_id} #{pane_current_command} #{pane_title}'`,
and read and message it as a terminal pane.

## Read an agent

Its transcript is the reliable source in both modes.

- Claude Code: `~/.claude/projects/*/<session-id>.jsonl`
- Codex: `ls -tr $(find ~/.codex/sessions -name "*<session-id>*.jsonl")`.
  A long session continues in `…_<segment-id>.jsonl` files, each holding only
  what came after the one before: the last one listed has the latest turns.
- pi: `ls ~/.pi/agent/sessions/*/*_<session-id>.jsonl`
- OpenCode: `opencode session export <session-id>` prints the session as JSON
  (`.messages`); its store is a database, not files.

Read only the latest user and assistant turns. In a terminal pane,
`tmux capture-pane -p -t <pane> -S -60` shows live state. An idle prompt does not
mean the task is done.

## Start an agent

For OpenCode in Chat mode, start bare `opencode`. Once the pane's
`@muxflow-chat` reads `opencode`, send the task through the helper below.
Using `--prompt` keeps OpenCode in the terminal.

For the other agents, pass the task on the command line. In chat mode it is sent as the first message,
and the terminal session it replaces may have begun on it too, so keep a
task that has side effects safe to start twice.

```sh
tmux new-window -d -P -F '#{pane_id}' -n <name> -c <dir> "claude 'TASK'"   # also: codex 'TASK', pi 'TASK', opencode --prompt 'TASK'
```

In chat mode, `@muxflow-chat-session` on the pane holds the session id once the
first turn starts.

## Resume a past session

`sessions.json` in the state directory lists the sessions Muxflow has seen,
closed ones included. Search it by title, workspace, or folder, newest first:

```sh
jq -r '.entries | sort_by(-.lastActiveAt)[] | select((.title + " " + .workspaceName + " " + .cwd) | test("QUERY"; "i")) | [(.lastActiveAt/1000 | strflocaltime("%F %R")), .adapterId, .nativeSessionId, .cwd, .title] | @tsv' ~/.local/state/muxflow/sessions.json | head
```

If the title does not settle it, grep the transcripts (see Read an agent) and
read the latest turns to confirm. If its id is in `agents.json` it is still
running: read or message that pane instead. Otherwise resume it in its folder:

```sh
tmux new-window -d -P -F '#{pane_id}' -n <name> -c <cwd> "claude --resume <id>"   # also: codex resume <id>, pi --session <id>, opencode --session <id>
```

## Message an agent

**Terminal pane** (pi and any agent in Terminal mode): `tmux send-keys -t <pane> -l 'MESSAGE'`, then
`tmux send-keys -t <pane> Enter`. Wait 5 seconds, capture the pane, and confirm
it was submitted.

**Chat pane:** the pane shows "Muxflow chat session". Anything typed into it is
discarded. Send through the helper, which works for Claude Code, Codex, and OpenCode.

```sh
muxflow-host chat send <pane> 'MESSAGE'    # or pass - and pipe the message in
```

On a Mac the helper is `/Applications/Muxflow.app/Contents/MacOS/muxflow-host`.
It returns once the message is accepted. Read the reply from the transcript.
Never connect to the pane's `@muxflow-chat-socket` yourself: a new connection
takes the agent over from Muxflow.

## Answer an agent's question

An agent that asks a question or asks for permission stops until it gets an
answer (`lifecycle` 2). A message sent to it meanwhile waits behind the
question, and `chat send` warns when it does. In a chat pane, answer through
the helper instead:

```sh
muxflow-host chat pending <pane>    # the question as JSON, or null
muxflow-host chat answer <pane> <request_id> '[{"question_id":"0","option_ids":["1"]},{"question_id":"1","other_text":"In your own words"}]'
muxflow-host chat answer <pane> <request_id> --skip
```

Take the `request_id`, question ids and option ids from `pending`, and answer
every question once. Give each one an option, or `other_text` when
`allow_other` is true. When `multi_select` is true, give it several options,
and text too if you like. Pass `-` to pipe the answers in. When the agent asks
again, run `pending` again. `--skip` declines a question and denies a
permission request. The helper never allows a permission request: leave that
to the user.

## Automations

An automation runs on a cron schedule. Create one by editing
`automations.json` in the state directory. There is no CLI. The helper picks up
changes within 15 seconds. Keep any entries already in the file.

```json
{
  "version": 1,
  "automations": [
    {
      "id": "review-prs",
      "name": "Review open PRs",
      "schedule": "0 9 * * 1-5",
      "cwd": "~/dev/project",
      "agent": "claude",
      "prompt": "Review open PRs and comment on real problems. If there are none, say so and stop."
    }
  ]
}
```

- `id` must match `[a-z0-9-]{1,64}` and be unique. `agent` is `claude`, `codex`,
  `existing` or `custom` (custom also needs `command`; the prompt is added as its last
  argument). For pi, use `"agent": "custom", "command": "pi"`; for OpenCode,
  `"agent": "custom", "command": "opencode --auto --prompt"`.
- For `"agent": "existing"`, copy `adapter_id` and `native_session_id` from a live chat
  into `adapterId` and `nativeSessionId`. A closed chat fails. Only checks need `cwd`.
- Optional `maxRuns` caps attempts (1 for once), including manual runs, passed checks
  and failures. Skipped runs don't count. Clear completed removes jobs at their limit.
- Optional fields: `enabled` (default true), `keepTabs` (1–50, default 5),
  `maxRuntimeMinutes` (5–1440, default 120), `script` and
  `scriptTimeoutMinutes` (default 10, below `maxRuntimeMinutes`).
- `script` is a one-line shell command run in the tab before the agent. Exit 0
  ends the run as `passed`. Failure or timeout sends the prompt and output
  tail to the existing chat or starts a new agent with that message. With
  a script, `prompt` may be empty: a failed check then marks the run `failed`.
  Use one to skip runs with nothing to do, or for a job that needs no agent.
- Cron has five fields in the host's local time. There are no `@hourly` macros.
  Cron has no year, so a job pinned to dates (`0 9 23 12 *`) runs again next
  year. For a one-time or date-bound job, set `maxRuns` to the number of runs
  it should make.
- New agents run unattended: Claude in auto mode, Codex with `--approve-for-me`.
  Without a script, write the prompt so that a run with nothing to do stops.
- Run history and errors in the file are in `automations/runs.json`. Check it
  after you edit.
- The agent must already trust `cwd`; otherwise the run waits on the trust
  prompt. Missed runs are skipped, not caught up.

Prefer a script for routine work (checks, syncs, git, polling). Put the
predictable steps in a script file and let the agent handle only the failures:
it is cheaper, faster and gives the same result every run. Make the script exit
non-zero, with a clear message, on anything that needs judgment, and say in the
prompt what the agent should do about each failure.

If an automation has a script, run the exact `script` command once in `cwd`
before you report it done, and fix it until a healthy run exits 0. If it has
side effects, test a dry run first, then do one real run.
