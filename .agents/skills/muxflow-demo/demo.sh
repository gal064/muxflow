#!/usr/bin/env bash
# Muxflow demo on macOS: a separate tmux server and helper state, so a recording
# never shows (or disturbs) real sessions. Only the desktop's profiles.json is
# changed, and it is backed up and restored.
#   demo.sh up      create the demo tmux sessions
#   demo.sh launch  start Muxflow.app against the demo (quit the app first)
#   demo.sh agents  start read-only agents so the sidebar has live activity
#   demo.sh down    stop demo daemon, kill demo tmux, restore profiles
set -euo pipefail

export ADE_HOST_RUNTIME_DIR=/tmp/mxdemo ADE_TMUX_SOCKET_NAME=demo
APP=/Applications/Muxflow.app
HOST="$APP/Contents/MacOS/muxflow-host"
REAL="$HOME/Library/Application Support/dev.muxflow.desktop"
DEMO="${MUXFLOW_DEMO_DIR:-$HOME/dev/muxflow-demo}"
t() { tmux -L demo "$@"; }
dir() { [ -d "$DEMO/$1" ] && echo "$DEMO/$1" || echo "$HOME"; }

case "${1:-}" in
up)
  mkdir -p "$ADE_HOST_RUNTIME_DIR" && chmod 700 "$ADE_HOST_RUNTIME_DIR"
  cp "$REAL/settings.json" "$ADE_HOST_RUNTIME_DIR/" 2>/dev/null || true # keeps chat/terminal mode
  t has-session 2>/dev/null && { echo "demo tmux server already running"; t ls; exit 0; }
  # The server starts with ADE_HOST_RUNTIME_DIR in its environment, so every
  # pane, and every agent hook in it, reports to the demo daemon. Setting it
  # with set-environment after the first session would miss existing panes.
  t new-session -d -s orders-api   -n api   -c "$(dir orders-api)"
  t new-window     -t orders-api:   -n tests -c "$(dir orders-api)"
  t new-session -d -s kanban-board -n app   -c "$(dir kanban-board)"
  t new-window     -t kanban-board: -n e2e   -c "$(dir kanban-board)"
  t new-session -d -s httpx        -n httpx -c "$(dir httpx)"
  t new-session -d -s muxflow      -n muxflow -c "$HOME/dev/muxflow"
  t new-session -d -s personal     -n notes -c "$HOME"
  t ls
  ;;
launch)
  pgrep -xq muxflow && { echo "Quit Muxflow first (Cmd+Q)"; exit 1; }
  t has-session 2>/dev/null || { echo "Run: $0 up"; exit 1; }
  [ -f "$REAL/profiles.json.demo-bak" ] || cp "$REAL/profiles.json" "$REAL/profiles.json.demo-bak"
  # Show "Local", hide every SSH host, open on Local.
  jq '.profiles |= map(.shown = (.id == "local")) | .lastProfileId = "local"' \
    "$REAL/profiles.json.demo-bak" > "$REAL/profiles.json"
  open -n "$APP" --env ADE_HOST_RUNTIME_DIR="$ADE_HOST_RUNTIME_DIR" --env ADE_TMUX_SOCKET_NAME="$ADE_TMUX_SOCKET_NAME"
  ;;
agents)
  ro='Read only, do not edit anything.'
  a() { t new-window -d -t "$1:" -n "$2" -c "$3" "$4"; }
  a orders-api   review     "$(dir orders-api)"   "claude 'Give me a 3-bullet overview of this repo and the riskiest area to change. $ro'"
  a orders-api   validation "$(dir orders-api)"   "codex 'Find API endpoints that are missing input validation and list them with file references. $ro'"
  a kanban-board audit      "$(dir kanban-board)" "claude 'List the 3 biggest accessibility gaps in this app with file references. $ro'"
  a kanban-board tests      "$(dir kanban-board)" "codex 'Which components have no test coverage? Rank them by how risky they are. $ro'"
  a httpx        triage     "$(dir httpx)"        "codex 'Which tests cover connection pooling? Summarize them briefly. $ro'"
  a httpx        retries    "$(dir httpx)"        "claude 'Explain how timeouts and retries interact in this library, with file references. $ro'"
  a muxflow      changes    "$HOME/dev/muxflow"   "claude 'Summarize what changed in the last 10 commits on main, grouped by area. $ro'"
  a muxflow      tests      "$HOME/dev/muxflow"   "codex 'Which crates have the thinnest test coverage relative to their size? $ro'"
  a personal     trip       "$HOME"               "claude 'Draft a packing list for a 3-day work trip to Berlin in January. Just reply, do not create files.'"
  ;;
down)
  pgrep -xq muxflow && { echo "Quit Muxflow first (Cmd+Q)"; exit 1; }
  "$HOST" daemon-stop || true
  t kill-server 2>/dev/null || true
  rm -rf "$ADE_HOST_RUNTIME_DIR"
  [ -f "$REAL/profiles.json.demo-bak" ] && mv "$REAL/profiles.json.demo-bak" "$REAL/profiles.json"
  echo "Demo torn down. Relaunch Muxflow normally."
  ;;
*) sed -n 2,9p "$0"; exit 1 ;;
esac
