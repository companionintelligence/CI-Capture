#!/usr/bin/env bash
# Tests for the release workflows and their scripts. They run offline: GitHub is replaced by local
# stand-ins. Needs bash, git, jq, node and ruby.
set -euo pipefail
cd "$(dirname "$0")"

failed=0
for test in *_test.sh; do
  [[ -e "$test" ]] || continue
  bash "$test" || failed=1
done
for test in *_test.rb; do
  ruby "$test" || failed=1
done
exit "$failed"
