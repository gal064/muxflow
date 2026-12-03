#!/usr/bin/env bash
# Compare the installer's upload transport using two Linux helper files, such as
# a release's published helper and a local build. Never invokes install/daemon-stop.
set -euo pipefail
if [[ $# -lt 3 || $# -gt 4 ]]; then
  echo "usage: $0 SSH_TARGET BEFORE_HELPER AFTER_HELPER [SSH_CONFIG]" >&2
  exit 2
fi
target=$1
before=$2
after=$3
[[ -n "$target" && "$target" != -* && "$target" != *[[:space:]]* ]] || exit 2
ssh_args=()
if [[ $# == 4 ]]; then ssh_args+=(-F "$4"); fi
# Match SshControl::base_command and upload_independent; do not tune away a failure.
ssh_args+=(-T -o BatchMode=yes -o ServerAliveInterval=15 -o ServerAliveCountMax=3 -o ControlMaster=no -o ControlPath=none)
evidence=$(mktemp -d "${TMPDIR:-/tmp}/muxflow-upload-evidence.XXXXXXXX")
echo "Evidence: $evidence"
architecture=$(ssh "${ssh_args[@]}" "$target" 'uname -m')
case "$architecture" in x86_64|aarch64) ;; *) echo "Unsupported remote architecture: $architecture" >&2; exit 1 ;; esac
for artifact in "$before" "$after"; do
  [[ -f "$artifact" ]] || { echo "No helper file at $artifact" >&2; exit 2; }
done
remote_dir=$(ssh "${ssh_args[@]}" "$target" 'mktemp -d /tmp/muxflow-upload-check.XXXXXXXX')
[[ "$remote_dir" =~ ^/tmp/muxflow-upload-check\.[a-zA-Z0-9]+$ ]] || { echo 'Unexpected temporary path' >&2; exit 1; }
cleanup() {
  ssh "${ssh_args[@]}" "$target" "rm -f '$remote_dir/before' '$remote_dir/after'; rmdir '$remote_dir'" >/dev/null 2>&1 || echo "Temporary upload files remain at $remote_dir" >&2
}
trap cleanup EXIT
failed=0
for label in before after; do
  artifact=$before
  if [[ "$label" == after ]]; then artifact=$after; fi
  bytes=$(wc -c < "$artifact" | tr -d ' ')
  if command -v sha256sum >/dev/null; then digest=$(sha256sum "$artifact" | cut -d' ' -f1)
  else digest=$(shasum -a 256 "$artifact" | cut -d' ' -f1); fi
  started=$SECONDS
  echo "$label: $bytes bytes, sha256=$digest" | tee "$evidence/$label.txt"
  # Verbose stderr is saved even if SSH closes its input during the upload.
  if ssh -v "${ssh_args[@]}" "$target" "cat > '$remote_dir/$label'" < "$artifact" 2>"$evidence/$label.ssh.log"; then
    remote_digest=$(ssh "${ssh_args[@]}" "$target" "sha256sum '$remote_dir/$label'" | cut -d' ' -f1)
    if [[ "$remote_digest" == "$digest" ]]; then
      echo "$label: upload verified in $((SECONDS - started))s" | tee -a "$evidence/$label.txt"
    else
      echo "$label: digest mismatch" | tee -a "$evidence/$label.txt"
      failed=1
    fi
  else
    result=$?
    echo "$label: SSH exited $result after $((SECONDS - started))s" | tee -a "$evidence/$label.txt"
    tail -20 "$evidence/$label.ssh.log"
    failed=1
  fi
done
exit "$failed"
