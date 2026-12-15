#!/usr/bin/env bash
set -euo pipefail

# Resolve an existing release tag to the immutable commit used by every job.
# Push-triggered runs use the pushed tag; manual runs reissue that same tag.
if [[ "${EVENT_NAME:-}" == "workflow_dispatch" ]]; then
  VERSION="${INPUT_VERSION:-}"
  [[ "$VERSION" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]] || {
    echo "Invalid release version: $VERSION" >&2
    exit 1
  }
  TAG="v${VERSION}"
else
  TAG="${GITHUB_REF:-}"
  [[ "$TAG" == refs/tags/v* ]] || {
    echo "Release must be triggered by a tag: $TAG" >&2
    exit 1
  }
  TAG="${TAG#refs/tags/}"
  VERSION="${TAG#v}"
  [[ "$VERSION" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]] || {
    echo "Invalid release version: $VERSION" >&2
    exit 1
  }
fi

git show-ref --verify --quiet "refs/tags/$TAG" || {
  echo "Release tag does not exist: $TAG" >&2
  exit 1
}
COMMIT="$(git rev-parse --verify "refs/tags/$TAG^{commit}")"
[[ "$COMMIT" =~ ^[0-9a-f]{40}$ ]] || {
  echo "Cannot resolve release commit for tag: $TAG" >&2
  exit 1
}

OUTPUT="version=$VERSION
tag=$TAG
commit=$COMMIT"
if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
  printf '%s\n' "$OUTPUT" >> "$GITHUB_OUTPUT"
else
  printf '%s\n' "$OUTPUT"
fi
