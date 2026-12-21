#!/usr/bin/env bash
# Scan for personal info / secrets before any of it leaves this machine.
#
# NOT a replacement for the repo's CI "pii-scan" job (ci.yml) — that job
# only greps tracked files' contents at HEAD for personal email domains.
# This additionally covers staged-but-uncommitted diffs, draft commit
# message/PR body files (before they're ever committed), and full commit
# ranges including their messages — none of which CI ever sees.
#
# Usage:
#   scan-pii.sh --staged                  # git diff --cached (pre-commit)
#   scan-pii.sh --diff <base> [<head>]    # git diff base..head (default head: HEAD)
#   scan-pii.sh --log <base> [<head>]     # commit messages base..head
#   scan-pii.sh --range <base> [<head>]   # both --diff and --log for the same range
#   scan-pii.sh --file <path>...          # one or more plain files (e.g. a drafted
#                                          #   commit-message or PR-body file, pre-commit)
#
# Exits 1 on any match — that does NOT mean stop. Matches are frequently
# false positives (the word "token" as in API token counts, "secret" in a
# comment about secret-scanning, etc). Read every hit and judge it; this
# script's job is to make sure nothing gets skipped, not to auto-decide.
set -euo pipefail

# Email half matches ci.yml's pii-scan job exactly, so a local pass here
# predicts the CI job's result. The rest (username, local paths, secret-
# shaped key names) covers what CI's file-only, non-diff scan can't reach.
PATTERN='[a-zA-Z0-9._%+-]+@(gmail|outlook|hotmail|live|icloud|me|mac|yahoo|protonmail|pm)\.(com|net|org)|varkart|/Users/[a-zA-Z0-9_-]+|api[_-]?key|secret|password'

mode=${1:-}
found=0

report() {
  local label=$1 text=$2
  local hits
  hits=$(printf '%s' "$text" | grep -inE "$PATTERN" || true)
  if [[ -n "$hits" ]]; then
    echo "== $label =="
    echo "$hits"
    found=1
  fi
}

case "$mode" in
  --staged)
    report "staged diff" "$(git diff --cached)"
    ;;
  --diff)
    base=$2; head=${3:-HEAD}
    report "diff ($base..$head)" "$(git diff "$base".."$head")"
    ;;
  --log)
    base=$2; head=${3:-HEAD}
    report "commit messages ($base..$head)" "$(git log "$base".."$head" --format='%H %s%n%b')"
    ;;
  --range)
    base=$2; head=${3:-HEAD}
    report "diff ($base..$head)" "$(git diff "$base".."$head")"
    report "commit messages ($base..$head)" "$(git log "$base".."$head" --format='%H %s%n%b')"
    ;;
  --file)
    shift
    for f in "$@"; do
      report "file: $f" "$(cat "$f")"
    done
    ;;
  *)
    echo "Usage: scan-pii.sh --staged | --diff <base> [<head>] | --log <base> [<head>] | --range <base> [<head>] | --file <path>..." >&2
    exit 2
    ;;
esac

if [[ "$found" -eq 1 ]]; then
  echo
  echo "Review every match above before proceeding — most are false positives, but check each one." >&2
  exit 1
fi

echo "Clean — no PII/secret patterns found."
