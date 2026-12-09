# Invoked by remote_desktop.rs with a bound loopback listener on fd 2.
exec 3<&2 2>/dev/null
umask 077
origin=$1 session=$2 target=$3
shift 3

# GUI launches on macOS may omit Homebrew and user-installed commands.
export PATH="$PATH:/opt/homebrew/bin:/usr/local/bin:$HOME/.local/bin"
if [[ -n ${MUXFLOW_NOVNC_DIR:-} ]]; then
    viewer=$MUXFLOW_NOVNC_DIR
else
    # The user-owned folder is where Muxflow's install command puts noVNC;
    # distribution packages use /usr/share/novnc.
    for viewer in "$HOME/.local/share/novnc" /usr/share/novnc; do
        [[ -r "$viewer/vnc.html" && -r "$viewer/core/rfb.js" ]] && break
    done
fi
# Report every missing dependency at once so one install command covers them.
[[ -r "$viewer/vnc.html" && -r "$viewer/core/rfb.js" ]] && novnc=1 || novnc=
command -v websockify >/dev/null && websockify=1 || websockify=
[[ -n $novnc || -n $websockify ]] || exit 18
[[ -n $novnc ]] || exit 10
[[ -n $websockify ]] || exit 11
websockify --help 2>&1 | grep -q -- --file-only || exit 17

runtime=$(mktemp -d /tmp/muxflow-view.XXXXXXXX) || exit 16
cleanup() {
    for pid in ${guard_pid:-} ${proxy_pid:-} ${ssh_pid:-}; do
        kill "$pid" 2>/dev/null
    done
    wait
    rm -rf -- "$runtime"
}
trap cleanup EXIT
trap 'exit 0' HUP INT TERM

# Watch the app's pipe. A stopped app or a crashed app both close it.
owner=$$
exec 5<&0
(IFS= read -r _ <&5; kill -TERM "$owner" 2>/dev/null) 3<&- &
guard_pid=$!
exec 5<&-

# Keep SSH's stdin open while this launcher owns the session. Do not let SSH
# inherit the writer; then closing the tunnel also revokes the remote lease.
mkfifo "$runtime/lease" || exit 16
exec 4<>"$runtime/lease"
remote_dir=/tmp/muxflow-view-$session
# Not $(cat <<'REMOTE' ...): macOS's bash 3.2 cannot parse a case statement in
# a here-document inside command substitution.
IFS= read -r -d '' remote_script <<'REMOTE'
umask 077
command -v wayvnc >/dev/null || exit 12
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
if [ -z "${WAYLAND_DISPLAY:-}" ]; then
    WAYLAND_DISPLAY=$(systemctl --user show-environment 2>/dev/null | sed -n "s/^WAYLAND_DISPLAY=//p")
fi
case "${WAYLAND_DISPLAY:-}" in
    "")
        display=
        for candidate in "$XDG_RUNTIME_DIR"/wayland-*; do
            [ -S "$candidate" ] || continue
            [ -z "$display" ] || exit 13
            display=$candidate
        done
        ;;
    /*) display=$WAYLAND_DISPLAY ;;
    *) display=$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY ;;
esac
[ -S "$display" ] || exit 13
export WAYLAND_DISPLAY="$display"
runtime=$1
mkdir -- "$runtime" || exit 14
cleanup() {
    for pid in ${guard_pid:-} ${vnc_pid:-}; do
        kill "$pid" 2>/dev/null
    done
    wait
    rm -rf -- "$runtime"
}
trap cleanup EXIT
trap "exit 0" HUP INT TERM

# The timeout also bounds exposure if the SSH server cannot detect a broken
# connection. The control socket belongs to this session, too.
set --
if wayvnc --help 2>&1 | grep -q -- --disable-resizing; then
    set -- -R
fi
timeout -k 2 900 wayvnc -C /dev/null -u "$@" -S "$runtime/control" "$runtime/vnc" </dev/null >&2 &
vnc_pid=$!
owner=$$
exec 3<&0
(IFS= read -r unused <&3; kill -TERM "$owner" 2>/dev/null) &
guard_pid=$!
exec 3<&-
until [ -S "$runtime/vnc" ]; do
    kill -0 "$vnc_pid" 2>/dev/null || exit 14
    sleep 0.1
done
printf "%s\n" READY
wait "$vnc_pid"
REMOTE

# Quote the fixed script for the remote login shell. The directory suffix is
# a UUID generated locally, and the target is a separate SSH argument.
# Verify our unique socket below. A LocalForward from the user's SSH config
# can already belong to Muxflow's existing connection to this host.
# Escape outside double quotes: bash 3.2 keeps the backslashes there.
quote="'\\''"
quoted_script=${remote_script//\'/$quote}
"$@" -T -S none -o ControlMaster=no -o ExitOnForwardFailure=no \
    -L "$runtime/vnc:$remote_dir/vnc" -- "$target" \
    "exec sh -c '$quoted_script' muxflow-remote-desktop '$remote_dir'" \
    <"$runtime/lease" >"$runtime/remote" 3<&- 4<&- &
ssh_pid=$!

deadline=$((SECONDS + 30))
until [[ -S "$runtime/vnc" ]] && grep -qx READY "$runtime/remote"; do
    if ! kill -0 "$ssh_pid" 2>/dev/null; then
        wait "$ssh_pid"
        case $? in
            12) exit 12 ;;
            13) exit 13 ;;
            14) exit 14 ;;
            *) exit 15 ;;
        esac
    fi
    (( SECONDS < deadline )) || exit 15
    sleep 0.1
done

token=$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')
[[ ${#token} -eq 64 ]] || exit 16
printf '%s: unix_socket:%s/vnc\n' "$token" "$runtime" >"$runtime/tokens" || exit 16
websockify --inetd --run-once --web "$viewer" --file-only \
    --token-plugin TokenFile --token-source "$runtime/tokens" \
    --auth-plugin ExpectOrigin --auth-source "$origin" \
    --idle-timeout 90 <&3 3<&- 4<&- >/dev/null &
proxy_pid=$!
exec 3<&-

deadline=$((SECONDS + 10))
until curl --noproxy '*' -fs --max-time 0.5 "$origin/vnc.html" >/dev/null; do
    kill -0 "$proxy_pid" 2>/dev/null && (( SECONDS < deadline )) || exit 16
    sleep 0.1
done
# Desktop openers can put their argument in a process listing. Give them the
# path to a private redirect document so the viewer token stays out of argv.
printf '<!doctype html><meta charset="utf-8"><meta http-equiv="refresh" content="0;url=%s/vnc.html?autoconnect=true&amp;resize=scale&amp;reconnect=false#path=websockify%%3Ftoken%%3D%s">\n' \
    "$origin" "$token" >"$runtime/viewer.html" || exit 16
printf '%s\n' "$runtime"

# --run-once exits after the browser disconnects. Bound the whole session
# here as well since websockify's listener timeout does not cover active I/O.
deadline=$((SECONDS + 900))
while kill -0 "$ssh_pid" 2>/dev/null && kill -0 "$proxy_pid" 2>/dev/null && (( SECONDS < deadline )); do
    sleep 1
done
exit 0
