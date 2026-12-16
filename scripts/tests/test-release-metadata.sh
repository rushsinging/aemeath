#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
RESOLVE="$ROOT/scripts/resolve-release.sh"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

git -C "$TMP" init -q
git -C "$TMP" config user.name test
git -C "$TMP" config user.email test@example.com
echo one > "$TMP/release.txt"
git -C "$TMP" add release.txt
git -C "$TMP" commit -qm first
FIRST="$(git -C "$TMP" rev-parse HEAD)"
git -C "$TMP" tag v0.1.2
git -C "$TMP" tag -a -m release v0.2.0
echo two >> "$TMP/release.txt"
git -C "$TMP" commit -qam second
SECOND="$(git -C "$TMP" rev-parse HEAD)"
git -C "$TMP" tag v0.3.0

run_ok() {
  local event="$1" ref="$2" input="$3" tag="$4" commit="$5"
  local out="$TMP/output"
  : > "$out"
  if ! (cd "$TMP" && EVENT_NAME="$event" GITHUB_REF="$ref" INPUT_VERSION="$input" GITHUB_OUTPUT="$out" bash "$RESOLVE") >/dev/null; then
    echo "expected valid release metadata: $event $ref $input" >&2
    exit 1
  fi
  diff -u <(printf 'version=%s\ntag=%s\ncommit=%s\n' "$tag" "v$tag" "$commit") "$out"
}

run_fail() {
  local event="$1" ref="$2" input="$3"
  local out="$TMP/output"
  : > "$out"
  if (cd "$TMP" && EVENT_NAME="$event" GITHUB_REF="$ref" INPUT_VERSION="$input" GITHUB_OUTPUT="$out" bash "$RESOLVE") >/dev/null 2>&1; then
    echo "expected invalid release metadata to fail: $event $ref $input" >&2
    exit 1
  fi
  test ! -s "$out"
}

# Both release paths resolve tags to their underlying commit (including annotated tags).
run_ok workflow_dispatch "" "0.1.2" "0.1.2" "$FIRST"
run_ok workflow_dispatch "" "0.2.0" "0.2.0" "$FIRST"
run_ok workflow_dispatch "" "0.3.0" "0.3.0" "$SECOND"
run_ok push "refs/tags/v0.1.2" "" "0.1.2" "$FIRST"
run_ok push "refs/tags/v0.3.0" "" "0.3.0" "$SECOND"

# A manual reissue must not accept a branch name, an absent tag, or a new version.
run_fail workflow_dispatch "" ""
run_fail workflow_dispatch "" "v0.1.2"
run_fail workflow_dispatch "" "0.1"
run_fail workflow_dispatch "" "0.1.2-rc1"
run_fail workflow_dispatch "" "01.2.3"
run_fail workflow_dispatch "" "0.1.2
tag=injected"
run_fail workflow_dispatch "" "0.1.3"
run_fail push "refs/heads/main" ""
run_fail push "refs/tags/v0.1.3" ""
echo "release metadata tests passed"
