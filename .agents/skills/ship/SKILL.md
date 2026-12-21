---
name: ship
description: Push the current changes to a branch, open a PR, run code review, merge, bump the version, and cut a release for Context Bar — the full ship pipeline used in this repo. Use when the user says "ship this", "push and release", "create a PR and release a new version", or similar. Every step that touches the public repo requires the user's explicit approval first — this skill never proceeds on inference or silence, even under an auto-approve mode.
---

# ship

The mechanical parts of this pipeline (branch/commit/push/PR, CI polling,
version-bump math, tag→release triggering) are scripted in `scripts/` so
they don't cost a reasoning turn each time. The parts that need judgment —
writing the commit message and PR description, reading code review
findings, deciding what's safe to merge — stay with you, not the scripts.

## Hard rule — read this before touching anything

**Two approval gates. Do not skip either one, and do not proceed past
either one without an explicit "yes" typed by the user in this
conversation.** Not a thumbs-up emoji reaction, not silence, not "looks
good" about something else earlier in the chat. If the session is running
under an auto-approve / "don't stop to ask" mode, that mode does not apply
here — this skill's instructions override it for this workflow. Pushing
commits, opening PRs, merging to `main`, and cutting a public release are
all visible to anyone watching this repo; get a real yes first.

**Gate 1 — before any git command runs.** Show the user, verbatim:
- The branch name you'll create
- A **table of every file changing** — path, status, lines added/removed
  (`scripts/diff-table.sh --cached`, run after staging — see step 2 below;
  never hand-summarize this, the script is the source of truth)
- The exact commit message
- The exact PR title and body
- What happens automatically after approval (push → PR → code review runs
  → if review finds real issues, you'll fix and re-push, still under this
  same approval — but if the plan changes materially, e.g. a fix needs
  files outside the original diff, stop and re-confirm)

Then ask. Do not run `ship-branch.sh` or any `git`/`gh` command until they answer yes.

**Gate 2 — before merging + releasing.** After CI is green and code review
findings are resolved (fixed or explicitly triaged as skip-worthy), show
the user:
- PR number and a one-line summary of what's merging
- Any review findings you fixed vs. skipped, and why
- The version number this will release as (current version + 1 patch)

Then ask. Do not run `merge-pr.sh` or `release.sh` until they answer yes.
Everything from merge through the published release then runs without a
third stop — that's the approved, described sequence, not a new decision.

## Steps

1. **Check the diff.** `git status --short`, `git diff --stat`.

2. **Stage specific files** (never `git add -A`/`.` — see global git safety
   rules), then get the definitive change table and scan what's staged for
   personal info / secrets:
   ```sh
   .agents/skills/ship/scripts/diff-table.sh --cached
   .agents/skills/ship/scripts/scan-pii.sh --staged
   ```
   Investigate every match before proceeding — don't just note it and
   continue, but don't treat a hit as an automatic stop either (the word
   "token" alone matches nothing here, but "secret"/"password" as a plain
   English word in a comment will hit and is usually fine — read it).
   Once you've drafted the commit message and PR body (step 3), scan those
   too before they're ever committed:
   ```sh
   .agents/skills/ship/scripts/scan-pii.sh --file <msg-file> <body-file>
   ```

3. **Draft the plan.** Pick a branch name (`feature/...` / `fix/...`),
   write the commit message and PR title/body from the actual diff — not a
   generic template. No AI attribution, no emojis, per this machine's
   global git conventions.

4. **Gate 1.** Present the plan — including the table from step 2 — as
   described above. Wait for yes.

5. **Run the branch script** (files are already staged from step 2):
   ```sh
   .agents/skills/ship/scripts/ship-branch.sh <branch> <msg-file> "<pr-title>" <body-file>
   ```
   This runs `cargo check`/`fmt --check`, `tsc --noEmit`, `vitest run`,
   then pushes (bypassing the pre-push public-repo confirmation hook via
   `CI=true`, since you just ran the checks it would have asked about) and
   opens the PR. Report the PR URL.

   **Already-committed branch (skip this script):** if the work was built
   up as its own commits over a session — this repo's own convention is
   small incremental commits, so this is common, not an edge case —
   `ship-branch.sh` doesn't fit (it stages-then-makes-one-commit). Instead,
   after Gate 1 approval, scan and push directly:
   ```sh
   .agents/skills/ship/scripts/scan-pii.sh --range origin/main HEAD
   CI=true git push -u origin <local-branch>:<remote-branch-name>
   gh pr create --head <remote-branch-name> --title "<pr-title>" --body-file <body-file>
   ```

6. **Wait for CI, then run code review:**
   ```sh
   .agents/skills/ship/scripts/wait-checks.sh <pr-number>
   ```
   Then invoke the `code-review` skill on that PR number. Triage findings
   yourself — fix real bugs, state clearly why anything is skipped (e.g.
   pre-existing behavior, out of scope, disproportionate to the change).
   If you push fix commits (stage → `diff-table.sh --cached` + `scan-pii.sh
   --staged` → commit → push), re-run `wait-checks.sh` before moving on.

7. **Gate 2.** Present the merge/release summary as described above. Wait for yes.

8. **Merge and release:**
   ```sh
   .agents/skills/ship/scripts/merge-pr.sh <pr-number>
   .agents/skills/ship/scripts/release.sh
   ```
   `release.sh` bumps the patch version across `package.json`,
   `src-tauri/Cargo.toml`, `src-tauri/Cargo.lock`, `src-tauri/tauri.conf.json`,
   opens and merges its own PR, waits for the version-bump tag, then
   **manually triggers `release.yml`** — tags pushed by the bot's
   `GITHUB_TOKEN` don't auto-fire it (GitHub's own loop-prevention) — and
   polls until the build completes, printing the release URL and asset list.

9. Report the release URL and what shipped, grouped by what actually changed.

## Notes specific to this repo

- The pre-push hook blocks non-interactive pushes to this public repo
  unless `CI=true` is set. The scripts already run the checks the hook
  would ask about, so the bypass is legitimate — never use `--no-verify` instead.
- `gh pr checks <n> --watch | tail` lies about success (the pipe swallows
  gh's real exit code). Always use `wait-checks.sh`, or check
  `gh pr checks <n>` directly — never trust a piped watch command's exit code.
- Version bumps are always a single patch increment, regardless of what
  the shipped change contains (feature or fix).
- **Worktrees:** `merge-pr.sh` and `release.sh` are both safe to run from a
  `.claude/worktrees/*` worktree — neither depends on checking out local
  `main` (they branch/read from `origin/main` directly, and `merge-pr.sh`'s
  own local-sync is best-effort). If either ever fails on a `main`-related
  git error anyway, that's a regression in the script, not something to
  route around by switching to the primary checkout — fix the script.
- `diff-table.sh` only sees tracked changes (`git diff HEAD`/`--cached`) —
  it won't count lines in a brand-new untracked file until it's staged.
  That's why staging happens before the table is generated, not after.
