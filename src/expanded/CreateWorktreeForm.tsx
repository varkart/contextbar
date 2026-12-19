import { useState, type FormEvent } from 'react'
import { invoke } from '@tauri-apps/api/core'
import type { RepoWorktrees } from '../types'

const fieldClass = 'w-full rounded-md border border-[var(--c-border)] bg-[var(--c-surface-2)] px-2 py-1.5 font-mono text-[13px]'
const buttonClass = 'rounded-md border border-[var(--c-border)] px-3 py-1.5 text-[13px] text-[var(--c-text-2)] hover:border-[var(--c-accent)]/50 disabled:opacity-60'

export default function CreateWorktreeForm({ repo, onCreated }: {
  repo: RepoWorktrees
  onCreated: (path: string) => void
}) {
  const bases = [...new Set([
    ...repo.worktrees.flatMap(w => w.branch ? [w.branch] : []),
    ...repo.bareBranches.map(b => b.name),
  ])].sort()
  const defaultBase = bases.includes(repo.baseBranch) ? repo.baseBranch : ''
  const [open, setOpen] = useState(false)
  const [branch, setBranch] = useState('')
  const [base, setBase] = useState(defaultBase)
  const selectedBase = bases.includes(base) ? base : ''
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const close = () => {
    setOpen(false)
    setBranch('')
    setBase(defaultBase)
    setError(null)
  }

  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const name = branch.trim()
    if (busy || !name) return
    setBusy(true)
    setError(null)
    try {
      const path = await invoke<string>('create_worktree', {
        repoPath: repo.repoPath, branch: name, baseBranch: selectedBase || null,
      })
      close()
      onCreated(path)
    } catch (err) {
      setError(String(err))
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="my-2">
      {!open ? (
        <button type="button" onClick={() => setOpen(true)} className={buttonClass}>New worktree</button>
      ) : (
        <form onSubmit={submit} className="space-y-2 rounded-lg border border-[var(--c-border)] p-3">
          <div className="grid gap-2 sm:grid-cols-2">
            <label className="text-[12px] text-[var(--c-text-2)]">
              New branch
              <input autoFocus required value={branch} onChange={e => setBranch(e.target.value)} maxLength={100}
                placeholder="feature/short-name" spellCheck={false} disabled={busy} className={fieldClass} />
            </label>
            <label className="text-[12px] text-[var(--c-text-2)]">
              Start from
              <select value={selectedBase} onChange={e => setBase(e.target.value)} disabled={busy} className={fieldClass}>
                <option value="">Current committed checkout (HEAD)</option>
                {bases.map(name => <option key={name} value={name}>{name}</option>)}
              </select>
            </label>
          </div>
          <p className="text-[12px] text-[var(--c-text-3)]">
            The new checkout goes in <code>.context-bar-worktrees</code> beside this repo.
          </p>
          {error && <p role="alert" className="break-words text-[12px] text-rose-400">{error}</p>}
          <div className="flex gap-2">
            <button type="submit" disabled={busy || !branch.trim()} className={buttonClass}>
              {busy ? 'Creating worktree…' : 'Create worktree'}
            </button>
            <button type="button" disabled={busy} onClick={close} className={buttonClass}>Cancel</button>
          </div>
        </form>
      )}
    </div>
  )
}
