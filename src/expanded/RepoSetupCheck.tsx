import { useState } from 'react'
import { invoke } from '@tauri-apps/api/core'

type ToolStatus = 'available' | 'missing' | 'unknown'

interface SetupReport {
  manifests: string[]
  tools: { name: string; status: ToolStatus }[]
}

type SetupState =
  | { status: 'idle' | 'loading' }
  | { status: 'error'; message: string }
  | { status: 'done'; report: SetupReport }

const statusLabels: Record<ToolStatus, string> = {
  available: 'Found',
  missing: 'Missing from PATH',
  unknown: 'Could not check',
}

export default function RepoSetupCheck({ path }: { path: string }) {
  const [state, setState] = useState<SetupState>({ status: 'idle' })

  async function checkSetup() {
    setState({ status: 'loading' })
    try {
      const report = await invoke<SetupReport>('check_repo_setup', { worktreePath: path })
      setState({ status: 'done', report })
    } catch (error) {
      setState({ status: 'error', message: String(error) })
    }
  }

  return (
    <div className="mb-3">
      <button
        type="button"
        onClick={() => void checkSetup()}
        disabled={state.status === 'loading'}
        className="text-[13px] px-3 py-1.5 rounded-md border border-[var(--c-border)] text-[var(--c-text-2)] hover:border-[var(--c-accent)]/50 disabled:opacity-60"
      >
        {state.status === 'loading' ? 'Checking setup…' : state.status === 'done' ? 'Check setup again' : 'Check setup'}
      </button>
      <div aria-live="polite">
        {state.status === 'error' && (
          <p className="mt-2 text-[12px] text-rose-400" role="alert">
            Setup check failed. {state.message}
          </p>
        )}
        {state.status === 'done' && (
          <div className="mt-2 rounded-lg border border-[var(--c-border)] px-3 py-2 text-[12px] text-[var(--c-text-2)]">
            {state.report.manifests.length === 0 ? (
              <p>No supported project files found in this checkout root.</p>
            ) : (
              <>
                <p>Found <span className="font-mono">{state.report.manifests.join(', ')}</span></p>
                <dl className="my-2 max-w-xs space-y-1">
                  {state.report.tools.map(tool => (
                    <div key={tool.name} className="flex justify-between gap-3">
                      <dt className="font-mono">{tool.name}</dt>
                      <dd>{statusLabels[tool.status]}</dd>
                    </div>
                  ))}
                </dl>
                <p>These checks use the app's shell PATH. Check the repo's setup instructions for required tools and versions.</p>
              </>
            )}
          </div>
        )}
      </div>
    </div>
  )
}
