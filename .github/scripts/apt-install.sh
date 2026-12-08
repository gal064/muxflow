#!/usr/bin/env bash
# A stalled mirror keeps apt alive without progress, so apt's own timeouts never
# fire. Bound each attempt and go again rather than wait out the step's limit.
set -uo pipefail
# A runner is thrown away after the job, so skip what only a lasting machine
# needs: needrestart's scan for services to restart after the upgrade (about
# 8 s) and man-db's index rebuild.
sudo rm -f /var/lib/man-db/auto-update
options=(-o Acquire::Retries=3 -o Acquire::http::Timeout=30 -o Acquire::https::Timeout=30)
install() {
  sudo NEEDRESTART_SUSPEND=1 timeout 240 apt-get "${options[@]}" install -y "$@"
}
# The runner image ships package lists. Installing from them skips the update
# (about 16 s) and the upgrades a newer list pulls in. A list too old for the
# mirror fails at once (a missing package or a 404), and then the loop below
# updates and installs as before.
if install "$@"; then
  exit 0
fi
echo "::notice::the image's package lists did not serve; updating them"
for attempt in 1 2 3; do
  if sudo timeout 240 apt-get "${options[@]}" update --error-on=any \
    && install "$@"; then
    exit 0
  fi
  echo "::warning::apt attempt $attempt did not finish"
  sudo dpkg --configure -a || true
  sleep 5
done
exit 1
