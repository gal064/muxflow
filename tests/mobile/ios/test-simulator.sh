#!/usr/bin/env bash
set -euo pipefail
repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
cd "$repo_root"
evidence="$repo_root/tmp/ios-evidence"
mkdir -p "$evidence"
# A short scratch path is required by the host daemon's Unix-domain socket.
fixture_root=$(mktemp -d /tmp/mxi-XXXXXX)
export ADE_HOST_RUNTIME_DIR="$fixture_root/runtime"
export ADE_TMUX_SOCKET_NAME="ios-${fixture_root##*/}"
mkdir -p "$ADE_HOST_RUNTIME_DIR" "$fixture_root/work"
git -C "$fixture_root/work" init -q
printf '# iOS fixture document\n\nRendered over the bulk SSH channel.\n' > "$fixture_root/work/README.md"
tmux -L "$ADE_TMUX_SOCKET_NAME" -f /dev/null new-session -d -s primary -n shell -c "$fixture_root/work" 'exec bash --norc --noprofile'
uv run --with paramiko==4.0.0 --no-project tests/mobile/ios/ssh-fixture.py \
  --directory "$fixture_root" --host-binary "$repo_root/target/debug/muxflow-host" > "$evidence/fixture.log" 2>&1 &
fixture_pid=$!
cleanup() {
  kill "${watch_pid:-}" "${app_log_pid:-}" 2>/dev/null || true
  # The fixture's directories go below, so keep what a failure needs first.
  tmux -L "$ADE_TMUX_SOCKET_NAME" capture-pane -p -t primary > "$evidence/final-terminal.txt" 2>&1 || true
  mkdir -p "$evidence/host"
  find "$ADE_HOST_RUNTIME_DIR" -type f \( -name '*.log' -o -name '*.jsonl' \) -exec cp {} "$evidence/host/" \; 2>/dev/null || true
  if [ -n "${device_id:-}" ]; then
    # WebKit's content process renders the Markdown viewer apart from the app.
    xcrun simctl spawn "$device_id" log show --last 10m --style compact --info --debug \
      --predicate 'process == "Muxflow" OR process BEGINSWITH "com.apple.WebKit"' > "$evidence/app.log" || true
  fi
  kill "$fixture_pid" 2>/dev/null || true
  wait "$fixture_pid" 2>/dev/null || true
  "$repo_root/target/debug/muxflow-host" daemon-stop || true
  # Shutdown acknowledges before the daemon flushes diagnostics and removes
  # its metadata. Let that finish before deleting this fixture's runtime.
  for attempt in $(seq 1 50); do
    if [ ! -f "$ADE_HOST_RUNTIME_DIR/daemon.json" ]; then break; fi
    sleep 0.1
  done
  tmux -L "$ADE_TMUX_SOCKET_NAME" kill-server || true
  rm -rf "$fixture_root"
}
trap cleanup EXIT
for attempt in $(seq 1 60); do
  if [ -f "$fixture_root/fixture.json" ]; then break; fi
  sleep 1
done
# Send returns when the app has taken the tap; the shell runs the command after
# that, over SSH and tmux.
wait_for_marker() {
  local file="$fixture_root/work/$1"
  for attempt in $(seq 1 75); do
    if [ "$(cat "$file" 2>/dev/null)" = "$2" ]; then return 0; fi
    sleep 0.2
  done
  echo "$1 never held '$2'; see final-terminal.txt and the flow's screenshots." >&2
  return 1
}
fixture_value() { node -e 'process.stdout.write(String(require(process.argv[1])[process.argv[2]]))' "$fixture_root/fixture.json" "$1"; }
# Maestro text selectors are regular expressions. Escape the base64 '+' so
# this asserts the exact key even when a disposable fingerprint contains it.
fingerprint=$(node -e 'const f=require(process.argv[1]);const hash=Buffer.from(f.fingerprint,"hex").toString("base64").replace(/=+$/, "");process.stdout.write("^SHA256:"+hash.replace(/\+/g,"\\+")+"$")' "$fixture_root/fixture.json")
device_id=$(cat "$evidence/device-id.txt")
# `log show` at the end only finds what macOS kept on disk, and it drops the
# app's info-level lines: the start of a failing flow went missing that way.
xcrun simctl spawn "$device_id" log stream --style compact --level info \
  --predicate 'process == "Muxflow" AND subsystem == "com.facebook.react.log"' > "$evidence/app-js.log" 2>&1 &
app_log_pid=$!
daemon_pid() { sed -n 's/.*"pid":\([0-9]*\).*/\1/p' "$ADE_HOST_RUNTIME_DIR/daemon.json" 2>/dev/null; }
# Keep the machine's load and the daemon's threads over time, so a slow or
# stuck flow can be placed on the phone, the fixture or the host.
(
  # A closed pipe from `head` must not end the watch.
  set +e +o pipefail
  while sleep 5; do
    {
      echo "== $(date -u +%H:%M:%S) load $(sysctl -n vm.loadavg)"
      ps -A -r -o pid=,pcpu=,rss=,state=,comm= | head -8
      pid=$(daemon_pid)
      if [ -n "$pid" ]; then ps -M -p "$pid" | head -40; fi
    } >> "$evidence/load.log" 2>&1
  done
) &
watch_pid=$!
# When a flow fails, sample the daemon's and the bridges' threads before
# anything else moves on: an idle host clears it of a stall.
#
# On a loaded hosted runner Maestro's XCTest driver can stop answering
# (a screenshot request that never returns); Maestro then waits minutes per
# command and the job times out with no evidence. A flow normally takes under
# four minutes, so stop it after FLOW_LIMIT_SECONDS. A driver that stopped
# answering is recorded in driver-hang.txt, which lets the workflow tell it
# apart from a failed assertion.
FLOW_LIMIT_SECONDS=${FLOW_LIMIT_SECONDS:-720}
flow() {
  local name=$1; shift
  local status=0 maestro_pid watchdog_pid
  echo "$(date -u +%H:%M:%S) flow $name started"
  maestro --device "$device_id" test --format junit --output "$evidence/$name.xml" --test-output-dir "$evidence/$name" "$@" &
  maestro_pid=$!
  (
    # A cancelled watchdog takes its sleep with it.
    trap 'kill "$sleep_pid" 2>/dev/null; exit 0' TERM
    sleep "$FLOW_LIMIT_SECONDS" & sleep_pid=$!
    wait "$sleep_pid"
    echo "$name: stopped after ${FLOW_LIMIT_SECONDS}s" >> "$evidence/driver-hang.txt"
    pkill -TERM -P "$maestro_pid" 2>/dev/null; kill -TERM "$maestro_pid" 2>/dev/null
    sleep 10 & sleep_pid=$!
    wait "$sleep_pid"
    pkill -KILL -P "$maestro_pid" 2>/dev/null; kill -KILL "$maestro_pid" 2>/dev/null
  ) > /dev/null 2>&1 &
  watchdog_pid=$!
  wait "$maestro_pid" || status=$?
  kill "$watchdog_pid" 2>/dev/null || true
  wait "$watchdog_pid" 2>/dev/null || true
  echo "$(date -u +%H:%M:%S) flow $name ended with status $status"
  [ "$status" -eq 0 ] && return 0
  if grep -qs 'DeviceUnreachable' "$evidence/$name.xml"; then
    echo "$name: the XCTest driver became unreachable" >> "$evidence/driver-hang.txt"
  fi
  local pid
  pid=$(daemon_pid)
  if [ -n "$pid" ]; then sample "$pid" 3 -file "$evidence/$name-daemon-sample.txt" > /dev/null 2>&1 || true; fi
  for pid in $(pgrep -f 'muxflow-host bridge' || true); do
    sample "$pid" 1 -file "$evidence/$name-bridge-$pid-sample.txt" > /dev/null 2>&1 || true
  done
  return 1
}
flow none-auth -e "SSH_PORT=$(fixture_value none)" -e "HOST_FINGERPRINT=$fingerprint" tests/mobile/ios/none-auth.yaml
# xterm paints on a canvas. Confirm submitted commands independently at tmux,
# alongside the terminal screenshot and real host file contents.
wait_for_marker ios-e2e.marker ran
tmux -L "$ADE_TMUX_SOCKET_NAME" capture-pane -p -t primary > "$evidence/none-terminal.txt"
rg 'ios-e2e-ok' "$evidence/none-terminal.txt"
rm "$fixture_root/work/ios-e2e.marker"
flow key-generation tests/mobile/ios/generate-key.yaml
# Copy exports only the public key through the product UI.
# Retain the observed clipboard value and command error for diagnosis. iOS
# pasteboard writes are asynchronous; poll the read without repeating Copy.
for attempt in $(seq 1 20); do
  if xcrun simctl pbpaste "$device_id" > "$evidence/public-key.txt" 2> "$evidence/public-key-error.txt" \
    && rg '^ssh-ed25519 [A-Za-z0-9+/]+=* muxflow-mobile$' "$evidence/public-key.txt" > /dev/null; then
    break
  fi
  sleep 0.5
done
if ! rg '^ssh-ed25519 [A-Za-z0-9+/]+=* muxflow-mobile$' "$evidence/public-key.txt" > /dev/null; then
  echo 'Public key clipboard export failed; see public-key.txt and public-key-error.txt.' >&2
  exit 1
fi
cp "$evidence/public-key.txt" "$fixture_root/authorized_keys"
flow key-auth -e "SSH_PORT=$(fixture_value publickey)" -e "HOST_FINGERPRINT=$fingerprint" tests/mobile/ios/key-auth.yaml
wait_for_marker ios-e2e.marker ran
tmux -L "$ADE_TMUX_SOCKET_NAME" capture-pane -p -t primary > "$evidence/key-terminal.txt"
rg 'ios-e2e-ok' "$evidence/key-terminal.txt"
flow quick-create tests/mobile/ios/quick-create.yaml
# The bar created the workspace on the host, not only in the app's list.
tmux -L "$ADE_TMUX_SOCKET_NAME" has-session -t "=random"
xcrun simctl io "$device_id" screenshot "$evidence/final.png"
