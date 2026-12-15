#!/usr/bin/env python3
"""Regression checks for release workflow source pinning and runner labels."""
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
workflow = (ROOT / ".github/workflows/release.yml").read_text()
resolver = (ROOT / "scripts/resolve-release.sh").read_text()

assert "macos-14" not in workflow
assert workflow.count("runner: macos-latest") == 2
assert workflow.count("ref: ${{ needs.validate.outputs.commit }}") == 2
assert "target_commitish: ${{ needs.validate.outputs.commit }}" in workflow
assert workflow.count("bash scripts/resolve-release.sh") == 1
assert "commit=$COMMIT" in resolver and "refs/tags/$TAG^{commit}" in resolver
assert "scripts/tests/test-release-metadata.sh" in workflow
print("release workflow tests passed")
