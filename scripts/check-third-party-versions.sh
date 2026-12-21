#!/bin/bash
# SessionStart hook: flags when an installed AI-tool CLI has moved past the
# version its on-disk session/config format was last verified against
# (baselines in .local/third-party-versions.json). A version bump doesn't
# always mean a schema change, but it's the only observable signal we have
# for tools with no public changelog we can script against — so it's cheap
# to check every session and expensive to miss (see
# .local/THIRD_PARTY_DEPENDENCIES.md for what a drift means and how to
# re-verify).
set -euo pipefail

PROJECT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BASELINE_FILE="$PROJECT_DIR/.local/third-party-versions.json"

[ -f "$BASELINE_FILE" ] || exit 0
command -v python3 >/dev/null 2>&1 || exit 0

python3 - "$BASELINE_FILE" <<'PY'
import json
import shlex
import subprocess
import sys

path = sys.argv[1]
try:
    with open(path) as f:
        baselines = json.load(f)
except (OSError, json.JSONDecodeError):
    sys.exit(0)

drift = []
for tool, meta in baselines.items():
    baseline = meta.get("last_verified_output")
    cmd = meta.get("check_cmd")
    if not baseline or not cmd:
        continue  # never verified yet — nothing to diff against
    try:
        result = subprocess.run(
            shlex.split(cmd), capture_output=True, text=True, timeout=3
        )
    except (OSError, subprocess.TimeoutExpired):
        continue  # tool not installed on this machine — not our problem here
    current = (result.stdout or result.stderr or "").strip()
    if current and current != baseline:
        drift.append((tool, baseline, current))

if drift:
    print("THIRD-PARTY VERSION DRIFT DETECTED")
    for tool, baseline, current in drift:
        print(f"  {tool}: verified against \"{baseline}\", now \"{current}\"")
    print(
        "  Session/config parsing for these tools may be stale — re-verify "
        "against .local/THIRD_PARTY_DEPENDENCIES.md before trusting their data, "
        "then update .local/third-party-versions.json."
    )
PY
