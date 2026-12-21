#!/usr/bin/env bash
# Squash-merge a PR, delete its branch, and sync local main if possible.
#
# Usage: merge-pr.sh <pr-number>
#
# Only run this AFTER the user has approved merging (checks green, review
# clean/fixed) — this script does not ask.
set -euo pipefail

pr=$1
repo_root=$(git rev-parse --show-toplevel)
cd "$repo_root"

gh pr merge "$pr" --squash --delete-branch

# Best-effort local sync — the merge above already succeeded on GitHub
# regardless of this. Fails harmlessly when `main` is checked out in
# another worktree (this can be run from inside a `.claude/worktrees/*`
# worktree, where checking out `main` locally isn't possible).
if git checkout main 2>/dev/null; then
  git pull origin main
else
  echo "Note: couldn't check out local 'main' (likely checked out in another worktree) — skipping local sync. The merge itself already succeeded on GitHub." >&2
fi
