#!/usr/bin/env bash
# Poll a PR's CI checks until none are pending, then print the result table
# and exit 0 only if every check passed.
#
# `gh pr checks <n> --watch | tail` lies about success — piping swallows
# gh's real exit code. This polls gh's own JSON status instead.
#
# Usage: wait-checks.sh <pr-number>
set -euo pipefail

pr=$1

until gh pr checks "$pr" --json state --jq \
  'all(.[]; .state != "PENDING" and .state != "IN_PROGRESS" and .state != "QUEUED")' \
  2>/dev/null | grep -q true; do
  sleep 15
done

gh pr checks "$pr"
gh pr checks "$pr" --json state --jq 'all(.[]; .state == "SUCCESS")' | grep -q true
