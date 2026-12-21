#!/usr/bin/env bash
# Bump the patch version, open + merge the bump PR, then trigger and wait
# for the release workflow (bot-pushed tags don't auto-fire it in this
# repo — see tag-on-version-bump.yml vs release.yml).
#
# Usage: release.sh
# Run after the feature PR is already merged. Safe to run from a plain
# checkout OR a `.claude/worktrees/*` worktree — it never touches the
# local `main` ref (reads/branches from `origin/main` directly), since a
# worktree can't check out `main` if another worktree already has it.
#
# Only run this AFTER the user has approved cutting this release — this
# script does not ask.
set -euo pipefail

repo_root=$(git rev-parse --show-toplevel)
cd "$repo_root"

if [ -n "$(git status --porcelain)" ]; then
  echo "Working tree not clean. Commit or stash first." >&2
  exit 1
fi
git fetch origin main

current=$(git show origin/main:package.json | grep -m1 '"version"' | sed -E 's/.*"version": *"([^"]+)".*/\1/')
IFS=. read -r major minor patch <<< "$current"
next="$major.$minor.$((patch + 1))"
echo "Bumping $current -> $next"

git checkout -b "chore/bump-version-$next" origin/main
sed -i '' "s/\"version\": \"$current\"/\"version\": \"$next\"/" package.json src-tauri/tauri.conf.json
sed -i '' "3s/version = \"$current\"/version = \"$next\"/" src-tauri/Cargo.toml
(cd src-tauri && cargo update -p contextbar --precise "$next")

(cd src-tauri && cargo check)
npx tsc --noEmit -p .

git add package.json src-tauri/Cargo.toml src-tauri/Cargo.lock src-tauri/tauri.conf.json
git commit -m "chore(release): bump version to $next"
CI=true git push -u origin "chore/bump-version-$next"
gh pr create --title "chore(release): bump version to $next" --body "Version bump for release."

pr=$(gh pr list --head "chore/bump-version-$next" --json number -q '.[0].number')
skill_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
"$skill_dir/wait-checks.sh" "$pr"
"$skill_dir/merge-pr.sh" "$pr"

echo "Waiting for v$next tag..."
until git ls-remote --tags origin | grep -q "v$next"; do sleep 5; done

echo "Triggering release.yml for v$next..."
gh workflow run release.yml -f "tag=v$next"
sleep 8
run=$(gh run list --workflow=release.yml --limit 1 --json databaseId -q '.[0].databaseId')

until [ "$(gh run view "$run" --json status --jq .status)" = "completed" ]; do
  sleep 30
done

conclusion=$(gh run view "$run" --json conclusion --jq .conclusion)
echo "release.yml conclusion: $conclusion"
if [ "$conclusion" != "success" ]; then
  echo "Release build failed — see: https://github.com/varkart/contextbar/actions/runs/$run" >&2
  exit 1
fi

gh release view "v$next" --json name,tagName,assets,url \
  -q '{name,tagName,url,assets:[.assets[].name]}'
