# Context Bar — Product and UX Implementation Plan

**Created:** 2026-12-18  
**Source:** Repository review of `PRODUCT.md`, `README.md`, current expanded-window components, and `context-bar-ideas/RELEASE_PLAN.md` plus feature specs.

## Product goal

Make Context Bar a trustworthy glance-and-go view of multi-agent work: show what needs attention, keep session and repo state fresh, and make the next useful action easy to reach. Keep the menu bar popover compact; put filters, review, and configuration detail in the expanded window.

## Principles and constraints

- Follow `AGENTS.md`: put section controls after the content they act on, visibly hint at hover-only information, and use stroked SVG icons for clickable icon-only controls.
- Preserve the `PRODUCT.md` priorities: state over decoration, glance-first navigation, accurate state, restrained styling, and keyboard access.
- Do not claim that an agent is waiting unless the local session format gives reliable evidence. Label inferred states as inferred and expose the source/freshness.
- Keep Git-changing operations explicit and guarded. Merge-back requires a clean, revalidated preflight and leaves conflicts for manual resolution.
- Reuse existing IPC and expanded-window components where possible; avoid maintaining duplicate feature implementations.

## Milestones

### 1. My Work discovery and worktree summaries (first implementation slice)

1. Add search and practical repo/status filters to My Work, retaining existing date-window tabs and attention prioritization.
2. Add worktree diff summaries against the appropriate base/reference where it can be computed safely. Show additions, deletions, and changed-file count; distinguish unavailable/unknown from zero changes.
3. Keep My Work and Repos in sync: clicking a work item should preserve the existing navigation/focus behavior, and filters should have clear reset and empty-result states.
4. Add or update focused component tests for filter behavior and summary formatting if the implementation touches testable logic.

**Acceptance:** Users can locate a repo/branch/session quickly; status filters accurately narrow results; empty results explain how to clear filters; worktree cards show a compact diff summary only when available; existing notes, sorting, actions, and attention links remain usable.

### 2. Sessions freshness and scale

1. Provide a visible refresh action and last-updated state in Sessions.
2. Reuse existing focus refresh, polling, load-more, and watcher mechanisms; confirm behavior from current code before adding a second refresh path.
3. Make loading, stale, empty, and read-error states distinct.
4. Verify pagination beyond the initial batch and avoid reloading the full transcript when only the list refreshes.

**Acceptance:** A long-lived expanded window can refresh sessions on demand, communicate freshness, and reach older sessions without silently stopping at the current cap.

### 3. Actionable, evidence-based attention

1. Inspect each supported agent's persisted session format and identify reliable signals for a completed turn awaiting user input.
2. Implement detection only where evidence is reliable; include provider and observation time, and avoid interpreting mere recent file writes as “waiting.”
3. Surface detected items at the top of My Work and link directly to the session. Keep Git-derived attention visibly distinct from live-agent state.
4. Add focused tests with fixtures for waiting, active, stale, and ambiguous sessions.

**Acceptance:** My Work only labels a session “Needs you” when the underlying provider signal supports it; ambiguous or unsupported providers retain an honest unknown/in-progress state.

### 4. Worktree review loop

1. Add a read-only changed-file list and unified diff view for a selected worktree.
2. Keep the target/base branch visible and handle missing merge base, detached HEAD, and dirty/untracked files explicitly.
3. Add create-worktree flow only after path permissions, branch naming, command failures, and cleanup are clear.
4. Design merge-back separately: show exact destination, preflight conflicts, and never auto-resolve or silently mutate branches.

**Acceptance:** Review works without mutating Git state; destructive actions remain server-validated and require explicit user action.

### 5. Configuration and usability polish

1. Make Doctor findings actionable with affected tool/path, concise cause, and safe next step; distinguish missing, unreadable, and empty configuration.
2. Audit focus order, keyboard navigation/⌘K, visible focus indicators, VoiceOver names, contrast, and reduced-motion support across expanded pages.
3. Improve expanded-window detail layouts and persist size/position/last section where supported by the Tauri window APIs.
4. Add privacy controls for analytics and document local indexing/retention boundaries before expanding session-content features.

## Later value-add explorations

- Copyable standup summary based on session and repo activity (build on the existing My Work summary affordance).
- Session bookmarks and Markdown export.
- Cross-agent full-text search with repo/provider/date/tool-error filters.
- Optional Context Bar MCP for searching the user's local notes/session history from an agent, with clear scope controls.
- Repo setup checks for missing tools/dependencies before starting work in a worktree.

Treat semantic search, cost estimates, and cross-device sync as later research. Cost estimates require trustworthy provider/model pricing and should be labeled as estimates; sync introduces privacy and infrastructure costs.

## Delivery order

Ship Milestone 1 first, then Milestones 2 and 3. Start Milestone 4 with the read-only review surface before any Git mutation flow. Run the repository's focused tests and build checks after implementation; manually inspect both light and dark themes and verify menu-bar versus expanded-window behavior.

## Initial implementation handoff

Implement **Milestone 1 only** as the first slice. Before coding, inspect current interfaces and existing behavior; adjust details to fit the code rather than duplicating existing controls. Keep changes focused and report files changed, behavior added, checks run, and any deferred cases. Do not implement merge-back or assert unsupported live-agent state.

## Implementation update — 2026-12-19

The implementation grew beyond the initial slice at the user's request to cover the remaining practical recommendations. Current code changes include:

- My Work project search and status filters; a separate, evidence-labeled Claude **Needs you** signal for a recent unanswered `AskUserQuestion` only.
- Repos committed diff stats, a bounded read-only review for committed/tracked/untracked changes, a read-only project setup check, and explicit create/merge worktree flows.
- Sessions last-successful-refresh and error states, plus Markdown export. Pinning, transcript search across providers, pagination, polling, file-watch refresh, and a copyable standup summary were already present.
- A persistent transcript-index preference and clear-index action, plus privacy disclosure in Settings. Turning indexing off clears only the local search index; source session files remain untouched.
- An opt-in local MCP server over stdio. Settings provides copyable client configuration; globally shared notes are the default scope, while indexed session search is an explicit opt-in and respects the transcript-index preference. It performs bounded, read-only local queries and does not launch the tray UI.
- Global visible focus treatment and reduced-motion CSS.

The repo's existing Doctor findings already included affected configuration details and fix hints. Analytics collection is disabled in this build.

The implementation is compile-checked through the running Tauri dev build and `npm run build`; no automated test suite was run. Manual UI coverage remains incomplete: computer use could inspect the Settings disclosure via the browser-hosted popover, but could not open the tray-only app's expanded window, so My Work and Repos flows still need visual verification in the native app.

Semantic/vector search and cross-device sync remain research items; they need separate quality, privacy, and infrastructure decisions.
