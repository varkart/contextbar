#!/usr/bin/env bash
# Render changes as a markdown table: file, status, lines added, lines
# removed. Used at Gate 1 so the user sees exactly what's shipping without
# you re-deriving it by eye each time.
#
# Usage:
#   diff-table.sh            # everything not yet committed (staged + unstaged), vs HEAD
#   diff-table.sh --cached   # staged only — use right after `git add` to verify exactly what's about to be committed
set -euo pipefail

scope="HEAD"
[ "${1:-}" = "--cached" ] && scope="--cached"

repo_root=$(git rev-parse --show-toplevel)
cd "$repo_root"

printf '| File | Status | + | - |\n|---|---|---|---|\n'

git diff $scope --numstat | while IFS=$'\t' read -r added removed file; do
  status=$(git diff $scope --name-status -- "$file" | cut -f1)
  case "$status" in
    A) status="added" ;;
    D) status="removed" ;;
    M) status="modified" ;;
    R*) status="renamed" ;;
    *) status="${status:-modified}" ;;
  esac
  [ "$added" = "-" ] && added="binary"
  [ "$removed" = "-" ] && removed="binary"
  printf '| `%s` | %s | %s | %s |\n' "$file" "$status" "$added" "$removed"
done

total=$(git diff $scope --shortstat)
echo
echo "${total# }"
