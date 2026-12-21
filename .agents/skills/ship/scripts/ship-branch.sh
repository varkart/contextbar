#!/usr/bin/env bash
# Create a branch, commit whatever is ALREADY STAGED, run the local checks
# the pre-push hook would run anyway, push, and open a PR.
#
# Usage: ship-branch.sh <branch> <commit-msg-file> <pr-title> <pr-body-file>
#
# Caller must `git add <specific files>` before running this — never `-A`/`.`
# (see repo's git safety rules). This script deliberately does not stage
# anything itself, so nothing unintended ends up in the commit.
#
# Only run this AFTER the user has approved the branch name, commit message,
# and PR title/body shown to them — this script does not ask.
set -euo pipefail

branch=$1
msg_file=$2
pr_title=$3
body_file=$4

repo_root=$(git rev-parse --show-toplevel)
cd "$repo_root"

if git diff --cached --quiet; then
  echo "Nothing staged. git add the specific files first, then re-run this." >&2
  exit 1
fi

git checkout -b "$branch"
git commit -F "$msg_file"

echo "== cargo check + fmt =="
(cd src-tauri && cargo check && cargo fmt -- --check)

echo "== tsc + vitest =="
npx tsc --noEmit -p .
npx vitest run

echo "== push =="
CI=true git push -u origin "$branch"

echo "== create PR =="
gh pr create --title "$pr_title" --body-file "$body_file"
