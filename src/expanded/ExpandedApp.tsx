import { useState, useEffect, useCallback, useMemo, useRef } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { getCurrentWebviewWindow } from '@tauri-apps/api/webviewWindow'
import { useTheme } from '../useTheme'
import { useAgents } from '../useAgents'
import type { RepoWorktrees, SessionEntry } from '../types'
import SessionList from '../components/history/SessionList'
import SessionDetail from '../components/history/SessionDetail'
import WorktreesSection from './WorktreesSection'
import MyWorkSection from './MyWorkSection'
import ToolsPanel, { type ToolsSection } from './ToolsPanel'
import { Tile, TileRow } from './InsightTiles'
import TokenBreakdownPanel from './TokenBreakdownPanel'
import { formatTokens } from '../components/history/SessionStats'
import { RefreshButton } from './InsightWidgets'
import CommandPalette, { buildPaletteItems } from './CommandPalette'
import { useToasts, ToastStack } from './Toast'
import { useCoachmark, Coachmark } from './Coachmark'
import KbSection from './KbSection'

export type Section =
  | 'work'
  | 'sessions'
  | 'worktrees'
  | 'kb'
  | 'agents'
  | 'skills'
  | 'mcps'
  | 'settings'
  | 'notifications'

const TOOLS_SECTIONS: ToolsSection[] = ['agents', 'skills', 'mcps', 'settings', 'notifications']

function isToolsSection(s: Section): s is ToolsSection {
  return (TOOLS_SECTIONS as string[]).includes(s)
}

const WORK_SECTIONS: { id: Section; label: string }[] = [
  { id: 'work', label: 'My Work' },
  { id: 'sessions', label: 'Sessions' },
  { id: 'worktrees', label: 'Repos' },
  { id: 'kb', label: 'Notes & Todos' },
]

const CONFIGURE_SECTIONS: { id: Section; label: string }[] = [
  { id: 'agents', label: 'Agents' },
  { id: 'skills', label: 'Skills' },
  { id: 'mcps', label: 'MCPs' },
]

/** Uniform 16px stroke icons — mixed unicode glyphs rendered at odd sizes. */
function NavIcon({ name }: { name: Section }) {
  const paths: Record<Section, React.ReactNode> = {
    work: (
      <>
        <rect x="3" y="3" width="7" height="9" rx="1" /><rect x="14" y="3" width="7" height="5" rx="1" />
        <rect x="14" y="12" width="7" height="9" rx="1" /><rect x="3" y="16" width="7" height="5" rx="1" />
      </>
    ),
    sessions: (
      <>
        <circle cx="12" cy="12" r="9" /><polyline points="12 7 12 12 15.5 14" />
      </>
    ),
    worktrees: (
      <>
        <line x1="6" y1="3" x2="6" y2="15" /><circle cx="18" cy="6" r="3" />
        <circle cx="6" cy="18" r="3" /><path d="M18 9a9 9 0 0 1-9 9" />
      </>
    ),
    kb: (
      <>
        <rect x="4" y="4" width="16" height="16" rx="2" /><polyline points="8 12 11 15 16 9" />
      </>
    ),
    agents: (
      <>
        <rect x="5" y="5" width="14" height="14" rx="2" /><rect x="10" y="10" width="4" height="4" />
        <line x1="9" y1="2" x2="9" y2="5" /><line x1="15" y1="2" x2="15" y2="5" />
        <line x1="9" y1="19" x2="9" y2="22" /><line x1="15" y1="19" x2="15" y2="22" />
        <line x1="19" y1="9" x2="22" y2="9" /><line x1="19" y1="15" x2="22" y2="15" />
        <line x1="2" y1="9" x2="5" y2="9" /><line x1="2" y1="15" x2="5" y2="15" />
      </>
    ),
    skills: (
      <>
        <path d="M12 3l2 5.6L20 10l-6 1.4L12 17l-2-5.6L4 10l6-1.4z" />
        <path d="M19 15l.9 2.1L22 18l-2.1.9L19 21l-.9-2.1L16 18l2.1-.9z" />
      </>
    ),
    mcps: (
      <>
        <path d="M9 7V2" /><path d="M15 7V2" />
        <path d="M6 7h12v5a6 6 0 0 1-12 0z" /><path d="M12 18v4" />
      </>
    ),
    notifications: (
      <>
        <path d="M18 8A6 6 0 0 0 6 8c0 7-3 9-3 9h18s-3-2-3-9" />
        <path d="M13.73 21a2 2 0 0 1-3.46 0" />
      </>
    ),
    settings: (
      <>
        <circle cx="12" cy="12" r="3" />
        <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 0 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 0 1-2.83-2.83l.06-.06A1.65 1.65 0 0 0 4.68 15a1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 0 1 2.83-2.83l.06.06A1.65 1.65 0 0 0 9 4.68a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 0 1 2.83 2.83l-.06.06A1.65 1.65 0 0 0 19.4 9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" />
      </>
    ),
  }
  return (
    <svg
      xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"
      stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round"
      className="w-4 h-4 flex-shrink-0"
    >
      {paths[name]}
    </svg>
  )
}

const ALL_SECTION_IDS: Section[] = [
  ...WORK_SECTIONS.map(s => s.id),
  ...CONFIGURE_SECTIONS.map(s => s.id),
  'settings',
  'notifications',
]

function sectionFromHash(hash: string): Section {
  const h = hash.replace(/^#\/?/, '')
  return ALL_SECTION_IDS.includes(h as Section) ? (h as Section) : 'work'
}

const SECTION_STORAGE_KEY = 'contextbar:expanded:section'
// Repo scanning reads project folders, which usually live under ~/Documents
// and trigger a macOS privacy prompt — so it's opt-in, started by the user
// from My Work or by opening Repos, then remembered.
const REPO_SCAN_STORAGE_KEY = 'contextbar:expanded:repo-scan-enabled'
const REPO_FOCUS_REFRESH_MS = 5 * 60_000

/** Deep-link hash wins; otherwise restore the last visited section. */
function initialSection(): Section {
  const h = window.location.hash.replace(/^#\/?/, '')
  if (ALL_SECTION_IDS.includes(h as Section)) return h as Section
  const saved = localStorage.getItem(SECTION_STORAGE_KEY)
  if (saved && ALL_SECTION_IDS.includes(saved as Section)) return saved as Section
  return 'work'
}

export default function ExpandedApp() {
  const { theme, setTheme } = useTheme()
  const [section, setSection] = useState<Section>(initialSection)

  useEffect(() => {
    localStorage.setItem(SECTION_STORAGE_KEY, section)
  }, [section])
  const { agents, loading, cloudSyncing, lastUpdated, fetchAgents } = useAgents()
  const [sessions, setSessions] = useState<SessionEntry[]>([])
  const [sessionsLoading, setSessionsLoading] = useState(true)
  const [sessionsError, setSessionsError] = useState(false)
  const [sessionsUpdatedAt, setSessionsUpdatedAt] = useState<Date | null>(null)
  const [selectedSession, setSelectedSession] = useState<SessionEntry | null>(null)
  const [repos, setRepos] = useState<RepoWorktrees[]>([])
  const [repoScanEnabled, setRepoScanEnabled] = useState(() => !!localStorage.getItem(REPO_SCAN_STORAGE_KEY))
  const [reposLoading, setReposLoading] = useState(repoScanEnabled)
  const reposFetchedAt = useRef(0)

  // The static #splash overlay in index.html renders in every window;
  // this window has no SplashScreen flow, so clear it immediately.
  useEffect(() => {
    document.getElementById('splash')?.remove()
  }, [])

  const [sessionLimit, setSessionLimit] = useState(300)
  const { toasts, showToast, dismissToast } = useToasts()

  const fetchSessions = useCallback((limit: number) => {
    return invoke<SessionEntry[]>('list_sessions', { limit, offset: 0 })
      .then(s => { setSessions(s); setSessionsError(false); setSessionsUpdatedAt(new Date()); setSessionsLoading(false); return true })
      .catch(() => { setSessionsError(true); setSessionsLoading(false); return false })
  }, [])

  useEffect(() => { fetchSessions(300) }, [fetchSessions])

  const loadMoreSessions = useCallback(() => {
    setSessionLimit(prev => {
      const next = prev + 300
      fetchSessions(next)
      return next
    })
  }, [fetchSessions])

  const fetchWorktrees = useCallback(() => {
    reposFetchedAt.current = Date.now()
    return invoke<RepoWorktrees[]>('list_worktrees')
      .then(r => { setRepos(r); setReposLoading(false); return true })
      .catch(() => { setReposLoading(false); return false })
  }, [])

  const enableRepoScan = useCallback(() => {
    localStorage.setItem(REPO_SCAN_STORAGE_KEY, '1')
    setReposLoading(true)
    setRepoScanEnabled(true)
  }, [])

  useEffect(() => { if (repoScanEnabled) fetchWorktrees() }, [repoScanEnabled, fetchWorktrees])

  // Opening Repos is itself the request to scan.
  useEffect(() => { if (section === 'worktrees' && !repoScanEnabled) enableRepoScan() }, [section, repoScanEnabled, enableRepoScan])

  const refreshAll = useCallback(async () => {
    const [sessionsOk, worktreesOk] = await Promise.all([
      fetchSessions(sessionLimit),
      repoScanEnabled ? fetchWorktrees() : Promise.resolve(true),
    ])
    invoke('warm_session_stats').catch(() => {})
    if (!sessionsOk || !worktreesOk) showToast('error', 'Refresh failed — check your connection')
  }, [fetchSessions, fetchWorktrees, repoScanEnabled, sessionLimit, showToast])

  // Freshness, three layers:
  // 1. FSEvents push — the backend watcher emits sessions-changed the moment
  //    any agent writes a session file.
  // 2. Focus refetch — catch anything missed while the window was backgrounded.
  //    Repos are rescanned at most every few minutes: each scan walks every
  //    project folder, and focus fires on every click back into the window.
  // 3. Slow 60s tick — only to EXPIRE live dots (a session going quiet emits
  //    no fs event, so nothing else would ever flip isLive off).
  useEffect(() => {
    const onFocus = () => {
      fetchSessions(sessionLimit)
      invoke('warm_session_stats').catch(() => {})
      if (repoScanEnabled && Date.now() - reposFetchedAt.current > REPO_FOCUS_REFRESH_MS) fetchWorktrees()
    }
    window.addEventListener('focus', onFocus)
    const unlisten = listen('sessions-changed', () => fetchSessions(sessionLimit))
    const interval = setInterval(() => {
      if (document.visibilityState === 'visible') fetchSessions(sessionLimit)
    }, 60_000)
    return () => {
      window.removeEventListener('focus', onFocus)
      unlisten.then(fn => fn())
      clearInterval(interval)
    }
  }, [fetchSessions, fetchWorktrees, repoScanEnabled, sessionLimit])

  // Keep hash in sync both ways — Rust deep-links by setting the hash.
  useEffect(() => {
    const onHash = () => setSection(sectionFromHash(window.location.hash))
    window.addEventListener('hashchange', onHash)
    return () => window.removeEventListener('hashchange', onHash)
  }, [])

  // Sessions can be scoped to one repo's worktree paths (via "View sessions"
  // on a repo card). Plain navigation — sidebar, hotkeys, breadcrumbs — always
  // clears it; only the repo-driven entry point sets it.
  const [sessionsScope, setSessionsScope] = useState<{ name: string; paths: string[] } | null>(null)
  // Preselected agent filter for the Sessions list (via agent chips on My Work).
  const [sessionsAgentPreset, setSessionsAgentPreset] = useState<string | null>(null)
  // Worktree to auto-expand and scroll to on the Repos section (via "Needs
  // attention" on My Work). Plain navigation always clears it.
  const [worktreeFocusPath, setWorktreeFocusPath] = useState<string | null>(null)

  const goTo = useCallback((s: Section, scope?: { name: string; paths: string[] }, agent?: string, worktreePath?: string) => {
    setSection(s)
    setSessionsScope(scope ?? null)
    setSessionsAgentPreset(agent ?? null)
    setWorktreeFocusPath(worktreePath ?? null)
    window.location.hash = s === 'work' ? '' : s
  }, [])

  const viewSessionsForRepo = useCallback((repo: RepoWorktrees) => {
    goTo('sessions', { name: repo.repoName, paths: repo.worktrees.map(w => w.path) })
  }, [goTo])

  const viewSessionsForProject = useCallback((name: string, path: string) => {
    goTo('sessions', { name, paths: [path] })
  }, [goTo])

  const focusWorktree = useCallback((path: string) => {
    goTo('worktrees', undefined, undefined, path)
  }, [goTo])

  const goHome = useCallback(() => goTo('work'), [goTo])

  // Jump to the Sessions section with a transcript open — used by
  // worktree rows, My Work cards and the Claude usage strip.
  const openSession = useCallback((entry: SessionEntry) => {
    setSelectedSession(entry)
    goTo('sessions')
  }, [goTo])

  const openSessionById = useCallback((sessionId: string) => {
    const entry = sessions.find(s => s.sessionId === sessionId)
    if (entry) setSelectedSession(entry)
    goTo('sessions')
  }, [sessions, goTo])

  // ⌘1–⌘7 jump directly to a section, from anywhere in the window.
  useEffect(() => {
    const order: Section[] = ['work', 'sessions', 'worktrees', 'kb', 'agents', 'skills', 'mcps']
    const handler = (e: KeyboardEvent) => {
      if (e.defaultPrevented || !e.metaKey || e.shiftKey || e.altKey || e.ctrlKey) return
      const n = Number(e.key)
      if (n >= 1 && n <= order.length) {
        e.preventDefault()
        goTo(order[n - 1])
      }
    }
    window.addEventListener('keydown', handler)
    return () => window.removeEventListener('keydown', handler)
  }, [goTo])

  // ⌘K opens the command palette from anywhere in the window.
  const [paletteOpen, setPaletteOpen] = useState(false)
  useEffect(() => {
    const handler = (e: KeyboardEvent) => {
      if (e.defaultPrevented || !e.metaKey || e.shiftKey || e.altKey || e.ctrlKey) return
      if (e.key.toLowerCase() !== 'k') return
      e.preventDefault()
      setPaletteOpen(o => !o)
    }
    window.addEventListener('keydown', handler)
    return () => window.removeEventListener('keydown', handler)
  }, [])

  // First-run nudge toward ⌘K — dismissed permanently the moment the
  // palette is opened by any means (button, hotkey, or the "×").
  const { visible: coachmarkVisible, dismiss: dismissCoachmark } = useCoachmark('contextbar:expanded:coachmark:palette')
  useEffect(() => {
    if (paletteOpen) dismissCoachmark()
  }, [paletteOpen, dismissCoachmark])

  const paletteItems = useMemo(
    () => buildPaletteItems(sessions, repos, { goTo, openSession, viewSessionsForRepo }),
    [sessions, repos, goTo, openSession, viewSessionsForRepo]
  )

  // Escape inside tools sections is owned by ToolsPanel (it unwinds the
  // embedded view stack first); here we only handle the custom sections.
  // The command palette owns Escape while open (guarded below) so it can
  // close itself without also closing the window or navigating home.
  useEffect(() => {
    if (isToolsSection(section)) return
    const handler = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || paletteOpen || e.defaultPrevented) return
      // Escape in a text field cancels or leaves the field, not the section.
      const t = e.target as HTMLElement | null
      if (t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.isContentEditable)) return
      if (section === 'work') {
        getCurrentWebviewWindow().close().catch(() => {})
      } else {
        goTo('work')
      }
    }
    window.addEventListener('keydown', handler)
    return () => window.removeEventListener('keydown', handler)
  }, [section, goTo, paletteOpen])

  // Tag suggestions (repo:<name>) from projects that have agent sessions.
  const repoNames = useMemo(
    () => [...new Set(sessions.map(s => s.project.split('/').filter(Boolean).pop() ?? '').filter(Boolean))].sort(),
    [sessions]
  )

  const installedAgents = useMemo(() => agents.filter(a => a.installed), [agents])
  const counts = useMemo(() => ({
    agents: installedAgents.length,
    skills: installedAgents.reduce((n, a) => n + a.skills.length, 0),
    mcps: installedAgents.reduce((n, a) => n + a.mcps.length, 0),
    sessions: sessions.length,
    worktrees: repoScanEnabled ? repos.reduce((n, r) => n + r.worktrees.length, 0) : null,
  }), [installedAgents, sessions, repos, repoScanEnabled])

  return (
    <div className="w-screen h-screen bg-[var(--c-bg)] text-[var(--c-text)] flex overflow-hidden">
      <CommandPalette open={paletteOpen} onClose={() => setPaletteOpen(false)} items={paletteItems} />
      <ToastStack toasts={toasts} onDismiss={dismissToast} />
      <Sidebar
        section={section}
        goTo={goTo}
        counts={counts}
        onOpenPalette={() => setPaletteOpen(true)}
        coachmarkVisible={coachmarkVisible}
        onDismissCoachmark={dismissCoachmark}
      />
      <div className="flex-1 min-w-0 flex flex-col overflow-hidden">
        {section === 'work' && (
          <MyWorkSection
            sessions={sessions}
            repos={repos}
            repoScanEnabled={repoScanEnabled}
            onEnableRepoScan={enableRepoScan}
            reposLoading={reposLoading}
            loading={sessionsLoading}
            goTo={goTo}
            onRefresh={refreshAll}
            onOpenSession={openSession}
            onOpenSessionById={openSessionById}
            onOpenSessionsForProject={viewSessionsForProject}
            onFocusWorktree={focusWorktree}
            showToast={showToast}
          />
        )}
        {section === 'sessions' && (
          <SessionsSection
            sessions={sessions}
            loading={sessionsLoading}
            loadError={sessionsError}
            updatedAt={sessionsUpdatedAt}
            selected={selectedSession}
            onSelect={setSelectedSession}
            onRefresh={refreshAll}
            onLoadMore={loadMoreSessions}
            hasMore={sessions.length >= sessionLimit}
            scope={sessionsScope}
            onClearScope={() => setSessionsScope(null)}
            agentPreset={sessionsAgentPreset}
          />
        )}
        {section === 'worktrees' && (
          <WorktreesSection
            repos={repos}
            loading={reposLoading}
            sessions={sessions}
            onRemoved={fetchWorktrees}
            onRefresh={refreshAll}
            onOpenSession={openSession}
            onViewSessions={viewSessionsForRepo}
            focusPath={worktreeFocusPath}
            showToast={showToast}
          />
        )}
        {section === 'kb' && (
          <KbSection agents={agents} repoNames={repoNames} showToast={showToast} />
        )}
        {isToolsSection(section) && (
          <ToolsPanel
            section={section}
            goHome={goHome}
            agents={agents}
            installedAgents={installedAgents}
            loading={loading}
            cloudSyncing={cloudSyncing}
            lastUpdated={lastUpdated}
            fetchAgents={fetchAgents}
            theme={theme}
            setTheme={setTheme}
            onOpenSession={openSessionById}
            sessions={sessions}
          />
        )}
      </div>
    </div>
  )
}

// ── Sidebar ──────────────────────────────────────────────────────────────────

interface SectionCounts {
  agents: number
  skills: number
  mcps: number
  sessions: number
  worktrees: number | null
}

function countFor(id: Section, counts: SectionCounts): number | null {
  if (id === 'agents') return counts.agents
  if (id === 'skills') return counts.skills
  if (id === 'mcps') return counts.mcps
  if (id === 'sessions') return counts.sessions
  if (id === 'worktrees') return counts.worktrees
  return null
}

function Sidebar({ section, goTo, counts, onOpenPalette, coachmarkVisible, onDismissCoachmark }: {
  section: Section
  goTo: (s: Section) => void
  counts: SectionCounts
  onOpenPalette: () => void
  coachmarkVisible: boolean
  onDismissCoachmark: () => void
}) {
  const [collapsed, setCollapsed] = useState(
    () => !!localStorage.getItem('contextbar:expanded:sidebar-collapsed')
  )
  const toggleCollapsed = () => {
    setCollapsed(v => {
      const next = !v
      if (next) localStorage.setItem('contextbar:expanded:sidebar-collapsed', '1')
      else localStorage.removeItem('contextbar:expanded:sidebar-collapsed')
      return next
    })
  }

  const navItem = (id: Section, label: string, hotkey?: number) => {
    const active = section === id
    const count = countFor(id, counts)
    return (
      <button
        key={id}
        onClick={() => goTo(id)}
        aria-current={active ? 'page' : undefined}
        title={collapsed ? `${label}${count !== null ? ` · ${count}` : ''}` : undefined}
        className={`group w-[calc(100%-16px)] mx-2 mb-0.5 flex items-center rounded-lg transition-colors ${collapsed ? 'justify-center px-0 py-2' : 'gap-2.5 px-2.5 py-2 text-left'} ${active ? 'bg-[var(--c-accent)]/15 text-[var(--c-accent)] font-semibold' : 'text-[var(--c-text-2)] hover:bg-[var(--c-surface-2)] hover:text-[var(--c-text)]'}`}
      >
        <span className={active ? 'text-[var(--c-accent)]' : 'text-[var(--c-text-3)] group-hover:text-[var(--c-text-2)]'}>
          <NavIcon name={id} />
        </span>
        {!collapsed && (
          <>
            <span className="text-[14.5px] flex-1">{label}</span>
            {count !== null && <span className={`text-[12.5px] tabular-nums group-hover:hidden ${active ? 'text-[var(--c-accent)]/80' : 'text-[var(--c-text-3)]'}`}>{count}</span>}
            {hotkey !== undefined && (
              <span className={`text-[9.5px] font-mono text-[var(--c-text-3)] opacity-60 ${count !== null ? 'hidden group-hover:inline' : ''}`}>⌘{hotkey}</span>
            )}
          </>
        )}
      </button>
    )
  }

  const group = (label: string, items: { id: Section; label: string }[], startIndex: number) => (
    <div className="mb-1">
      {!collapsed && (
        <div className="px-4 pt-3 pb-1.5 text-[12px] font-mono font-semibold uppercase tracking-wider text-[var(--c-text-3)]">
          {label}
        </div>
      )}
      {collapsed && <div className="mx-3 my-2 border-t border-[var(--c-border)]/60" />}
      {items.map((s, i) => navItem(s.id, s.label, startIndex + i))}
    </div>
  )

  return (
    <div className={`${collapsed ? 'w-12' : 'w-52'} shrink-0 border-r border-[var(--c-border)] flex flex-col bg-[var(--c-surface-2)]/30 transition-[width] duration-150`}>
      <button
        onClick={() => goTo('work')}
        className={`flex items-center h-12 border-b border-[var(--c-border)] hover:opacity-80 transition-opacity ${collapsed ? 'justify-center' : 'gap-2 px-4'}`}
        title="My Work"
      >
        <span className="w-3.5 h-3.5 rounded flex-shrink-0" style={{ background: 'linear-gradient(135deg, #a5b4fc, #6366f1)' }} />
        {!collapsed && <span className="text-[15.5px] font-bold tracking-tight">Context Bar</span>}
      </button>
      <div className="relative">
        <button
          onClick={onOpenPalette}
          title={collapsed ? 'Jump to anything (⌘K)' : undefined}
          className={`flex items-center mx-2 mt-2 rounded-lg border border-[var(--c-border)] text-[13.5px] text-[var(--c-text-3)] hover:text-[var(--c-text-2)] hover:border-[var(--c-text-3)] transition-colors w-[calc(100%-16px)] ${collapsed ? 'justify-center py-1.5' : 'gap-2 px-2.5 py-1.5'}`}
        >
          <svg
            xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"
            stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round"
            className="w-3.5 h-3.5 flex-shrink-0"
          >
            <circle cx="11" cy="11" r="7" /><line x1="21" y1="21" x2="16.65" y2="16.65" />
          </svg>
          {!collapsed && (
            <>
              <span className="flex-1 text-left">Jump to anything…</span>
              <span className="text-[9.5px] font-mono opacity-70">⌘K</span>
            </>
          )}
        </button>
        {coachmarkVisible && !collapsed && (
          <Coachmark title="💡 Try ⌘K" onDismiss={onDismissCoachmark}>
            Jump to any session, repo, or section instantly — no more clicking through menus.
          </Coachmark>
        )}
      </div>
      <nav className="flex-1 overflow-y-auto pb-2">
        {group('Work', WORK_SECTIONS, 1)}
        {group('Configure', CONFIGURE_SECTIONS, WORK_SECTIONS.length + 1)}
      </nav>
      <div className="border-t border-[var(--c-border)] py-2">
        {navItem('notifications', 'Notifications')}
        {navItem('settings', 'Settings')}
        <button
          onClick={toggleCollapsed}
          title={collapsed ? 'Expand sidebar' : 'Collapse sidebar'}
          aria-label={collapsed ? 'Expand sidebar' : 'Collapse sidebar'}
          className={`w-[calc(100%-16px)] mx-2 mt-0.5 flex items-center rounded-lg text-[var(--c-text-3)] hover:bg-[var(--c-surface-2)] hover:text-[var(--c-text-2)] transition-colors ${collapsed ? 'justify-center py-2' : 'gap-2.5 px-2.5 py-2'}`}
        >
          <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"
            stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round"
            className={`w-3.5 h-3.5 transition-transform ${collapsed ? 'rotate-180' : ''}`}>
            <polyline points="11 17 6 12 11 7" /><polyline points="18 17 13 12 18 7" />
          </svg>
          {!collapsed && <span className="text-[14.5px]">Collapse</span>}
        </button>
      </div>
    </div>
  )
}

// ── Sessions ─────────────────────────────────────────────────────────────────

type SessionTimeFilter = 'all' | 'today' | 'week' | 'last7'

const SESSION_TIME_FILTERS: { id: SessionTimeFilter; label: string }[] = [
  { id: 'all', label: 'All' },
  { id: 'today', label: 'Today' },
  { id: 'week', label: 'This Week' },
  { id: 'last7', label: 'Last 7 Days' },
]

function sessionTimeCutoff(f: SessionTimeFilter): number {
  if (f === 'all') return 0
  const midnight = new Date()
  midnight.setHours(0, 0, 0, 0)
  if (f === 'today') return midnight.getTime()
  if (f === 'week') {
    const day = (midnight.getDay() + 6) % 7 // Monday = 0
    return midnight.getTime() - day * 86_400_000
  }
  return Date.now() - 7 * 86_400_000
}

function SessionsSection({ sessions, loading, loadError, updatedAt, selected, onSelect, onRefresh, onLoadMore, hasMore, scope, onClearScope, agentPreset }: {
  sessions: SessionEntry[]
  loading: boolean
  loadError: boolean
  updatedAt: Date | null
  selected: SessionEntry | null
  onSelect: (s: SessionEntry) => void
  onRefresh: () => void | Promise<unknown>
  onLoadMore: () => void
  hasMore: boolean
  scope: { name: string; paths: string[] } | null
  onClearScope: () => void
  agentPreset: string | null
}) {
  const [timeFilter, setTimeFilter] = useState<SessionTimeFilter>('all')
  const [tokenBreakdownOpen, setTokenBreakdownOpen] = useState(false)
  const scoped = useMemo(() => {
    let result = scope ? sessions.filter(s => scope.paths.includes(s.project)) : sessions
    const cutoff = sessionTimeCutoff(timeFilter)
    // Live sessions always stay visible regardless of the time window.
    if (cutoff > 0) result = result.filter(s => s.isLive || s.timestamp >= cutoff)
    return result
  }, [sessions, scope, timeFilter])
  const insights = useMemo(() => ({
    total: scoped.length,
    live: scoped.filter(s => s.isLive).length,
    prompts: scoped.reduce((n, s) => n + s.promptCount, 0),
    // total_tokens is overlaid onto each entry from the stats warm pass
    // (Rust-side, in list_sessions) — same per-session number the row badge
    // and the session detail show, so the tile is their exact sum.
    tokens: scoped.reduce((n, s) => n + (s.totalTokens ?? 0), 0),
  }), [scoped])

  return (
    <div className="flex-1 flex flex-col overflow-hidden">
      <div className="px-6 pt-5 pb-3 flex-shrink-0 flex items-start justify-between gap-3">
        <div>
          <h2 className="text-[17px] font-semibold tracking-tight">Sessions</h2>
          <p className="text-[13px] text-[var(--c-text-3)] mt-0.5">
            Claude, Codex, Gemini and Antigravity conversation history across your projects
          </p>
          <p className={`text-[11px] mt-1 ${loadError ? 'text-rose-400' : 'text-[var(--c-text-3)]'}`} role={loadError ? 'alert' : undefined}>
            {loadError ? (sessions.length ? 'Refresh failed; showing previously loaded sessions.' : 'Could not load sessions. Try refreshing.') : updatedAt ? `Updated ${updatedAt.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })}` : 'Loading session history…'}
          </p>
        </div>
        <RefreshButton onClick={onRefresh} busy={loading} />
      </div>
      <div className="px-6 pb-2 flex-shrink-0 flex items-center gap-2 flex-wrap">
        {SESSION_TIME_FILTERS.map(f => (
          <button
            key={f.id}
            onClick={() => setTimeFilter(f.id)}
            className={`text-[12px] px-3 py-1 rounded-full border transition-colors ${timeFilter === f.id ? 'border-[var(--c-accent)]/50 bg-[var(--c-accent)]/10 text-[var(--c-accent)]' : 'border-[var(--c-border)] text-[var(--c-text-3)] hover:text-[var(--c-text-2)]'}`}
          >
            {f.label}
          </button>
        ))}
        {scope && (
          <span className="inline-flex items-center gap-1.5 text-[12px] px-2.5 py-1 rounded-full border border-[var(--c-accent)]/50 bg-[var(--c-accent)]/10 text-[var(--c-accent)]">
            Repo: {scope.name}
            <button onClick={onClearScope} className="hover:text-[var(--c-text)] transition-colors" aria-label="Clear repo filter">✕</button>
          </span>
        )}
      </div>
      {!loading && scoped.length > 0 && (
        <div className="px-4 pb-1 flex-shrink-0">
          <TileRow>
            <Tile value={insights.total} label="Sessions" />
            <Tile value={insights.live} label="Live" color={insights.live > 0 ? 'text-emerald-400' : 'text-[var(--c-text-3)]'} />
            <Tile value={insights.prompts} label="Prompts" />
            <Tile
              value={formatTokens(insights.tokens)}
              label="Tokens"
              hint="Break down by month, repo, session, tool or skill"
              selected={tokenBreakdownOpen}
              onClick={() => setTokenBreakdownOpen(o => !o)}
            />
          </TileRow>
          {tokenBreakdownOpen && (
            <TokenBreakdownPanel
              onOpenSession={id => {
                const s = sessions.find(x => x.sessionId === id)
                if (s) onSelect(s)
              }}
            />
          )}
        </div>
      )}
      <div className="flex-1 flex overflow-hidden">
        <div className="w-80 shrink-0 border-r border-[var(--c-border)] flex flex-col overflow-hidden">
          <SessionList key={agentPreset ?? 'all'} sessions={scoped} onSelect={onSelect} loading={loading} onLoadMore={onLoadMore} hasMore={hasMore} selectedId={selected?.sessionId} initialAgentFilter={agentPreset} />
        </div>
        <div className="flex-1 min-w-0 flex flex-col overflow-hidden">
          {selected ? (
            <SessionDetail key={selected.sessionId} session={selected} />
          ) : (
            <div className="flex-1 flex items-center justify-center">
              <p className="text-[13px] text-[var(--c-text-3)]">Select a session to view its transcript</p>
            </div>
          )}
        </div>
      </div>
    </div>
  )
}
