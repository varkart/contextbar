import { useState } from 'react'
import { invoke } from '@tauri-apps/api/core'

type MergeResult =
  | { status: 'merged' | 'alreadyMerged' }
  | { status: 'conflicts'; paths: string[] }

const buttonClass = 'rounded-md border border-[var(--c-border)] px-3 py-1.5 text-[13px] text-[var(--c-text-2)] hover:border-[var(--c-accent)]/50 disabled:opacity-60'

export default function MergeWorktreeForm({
  repoPath, worktreePath, sourceBranch, targetBranch, eligible, onFinished,
}: {
  repoPath: string
  worktreePath: string
  sourceBranch: string
  targetBranch: string
  eligible: boolean
  onFinished: () => void
}) {
  const [confirming, setConfirming] = useState(false)
  const [busy, setBusy] = useState(false)
  const [result, setResult] = useState<MergeResult | null>(null)
  const [error, setError] = useState<string | null>(null)

  async function merge() {
    if (!confirming || busy) return
    setBusy(true)
    setError(null)
    try {
      const outcome = await invoke<MergeResult>('merge_worktree', {
        repoPath, worktreePath, sourceBranch, targetBranch,
      })
      setResult(outcome)
      setConfirming(false)
      onFinished()
    } catch (err) {
      setError(String(err))
    } finally {
      setBusy(false)
    }
  }

  if (!eligible && !confirming && !result) return null

  return (
    <div className="mb-3">
      {!confirming && !result && eligible && (
        <button type="button" className={buttonClass} onClick={() => setConfirming(true)}>Merge branch</button>
      )}
      {confirming && (
        <div className="space-y-2 rounded-lg border border-[var(--c-border)] p-3 text-[13px]">
          <p className="break-words">Merge <code>{sourceBranch}</code> into <code>{targetBranch}</code> in the primary checkout?</p>
          <p className="break-all text-[var(--c-text-3)]"><code>{repoPath}</code></p>
          {error && <p className="break-words text-rose-400" role="alert">{error}</p>}
          <div className="flex flex-wrap gap-2">
            <button type="button" disabled={busy} className={buttonClass} onClick={() => void merge()}>
              {busy ? 'Merging…' : 'Confirm merge'}
            </button>
            <button type="button" disabled={busy} className={buttonClass} onClick={() => { setConfirming(false); setError(null) }}>
              Cancel
            </button>
          </div>
        </div>
      )}
      {result?.status === 'conflicts' && (
        <div className="mt-2 space-y-2 rounded-lg border border-amber-500/40 p-3 text-[13px]" role="alert">
          <p>Resolve the merge conflicts in the primary checkout, then finish the merge in Git.</p>
          <p className="break-all"><code>{repoPath}</code></p>
          <ul className="max-h-40 list-disc overflow-auto pl-5 font-mono">
            {result.paths.map(path => <li key={path} className="break-all">{path}</li>)}
          </ul>
        </div>
      )}
      {result?.status === 'merged' && <p role="status" className="text-[13px]">Merged into <code>{targetBranch}</code>.</p>}
      {result?.status === 'alreadyMerged' && <p role="status" className="text-[13px]">Already merged into <code>{targetBranch}</code>.</p>}
    </div>
  )
}
