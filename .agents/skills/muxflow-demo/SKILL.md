---
name: muxflow-demo
description: Set up or tear down an isolated Muxflow demo on macOS for recording.
disable-model-invocation: true
---

# Muxflow demo for recording

`demo.sh` (beside this file) runs the Mac app against a separate tmux server
(`tmux -L demo`) and a separate helper state dir (`/tmp/mxdemo`), selected by
`ADE_TMUX_SOCKET_NAME` and `ADE_HOST_RUNTIME_DIR`. Real tmux sessions, agents,
and helper state are never touched. The app launches its local helper with its
own environment, so launching the app with these variables is enough.

1. `demo.sh up` creates the sessions `orders-api`, `kanban-board`, `httpx`,
   `muxflow` and `personal`. Project folders come from `$MUXFLOW_DEMO_DIR`
   (default `~/dev/muxflow-demo`), and any missing folder falls back to `$HOME`.
2. Quit Muxflow (Cmd+Q). It drops any SSH host views. Remote tmux sessions keep running.
3. `demo.sh launch` backs up `profiles.json`, shows only Local, hides SSH
   hosts, and opens the app with the demo variables.
4. Optional: `demo.sh agents` starts nine read-only Claude Code and Codex agents so the sidebar has
   live activity. They are real agents and use real quota.
5. Verify: the sidebar shows only the demo workspaces on Local, and
   `jq '.agents[].lifecycle' /tmp/mxdemo/agents.json` lists the demo agents,
   while `~/Library/Application Support/dev.muxflow.desktop/agents.json` does not.
6. After recording, quit the app, run `demo.sh down`, and relaunch normally.

Pitfalls:
- Set `ADE_HOST_RUNTIME_DIR` before the tmux server starts. Panes created
  earlier keep reporting hooks to the real daemon.
- `open -n --env` is required, because a plain `open` focuses a running copy
  without the variables.
- Keep the runtime dir short. macOS caps Unix socket paths at about 104 bytes.
- An SSH host cannot be isolated this way. The desktop runs a fixed
  `$HOME/.local/bin/muxflow-host bridge --stdio` over SSH, without a login shell.
