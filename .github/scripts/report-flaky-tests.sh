#!/usr/bin/env bash
# Names every test that failed and then passed on nextest's retry.
#
# The ci profile retries a failed test once (.config/nextest.toml), so a flaky
# test passes the gate and only nextest's summary counts it. This adds a
# warning annotation per flaky test to the run and its pull request, and lists
# them in the job summary, so a flake is fixed instead of retried forever.
#
#   report-flaky-tests.sh target/nextest/ci/junit.xml
#
# It never fails the job: a missing report means nextest never ran, and the
# step that ran it has already failed.
set -euo pipefail

junit=${1:?usage: report-flaky-tests.sh <junit.xml>}
[ -f "$junit" ] || { echo "no JUnit report at $junit"; exit 0; }

# nextest's JUnit writer (quick-junit) opens each test case on its own line as
# <testcase name="..." classname="...">, and nests one <flakyFailure> per
# failed attempt of a test that then passed.
flaky=$(awk '
  /<testcase / { testcase = $0; reported = 0 }
  /<flakyFailure/ && !reported {
    name = testcase; sub(/.*<testcase name="/, "", name); sub(/".*/, "", name)
    binary = testcase; sub(/.*classname="/, "", binary); sub(/".*/, "", binary)
    print binary " " name
    reported = 1
  }
' "$junit")

if [ -z "$flaky" ]; then
  echo 'no flaky tests'
  exit 0
fi

{
  echo '### Flaky tests'
  echo
  echo 'These failed, then passed on the retry. Fix them; the retry hides them.'
  echo
  printf '%s\n' "$flaky" | sed 's/^/- `/; s/$/`/'
} >> "${GITHUB_STEP_SUMMARY:-/dev/null}"

while read -r binary name; do
  echo "::warning title=Flaky test::$binary $name failed, then passed on the retry"
done <<< "$flaky"
