import { describe, expect, it } from 'vitest'
import { skillOrigin, type SkillProvenance } from '../skillOrigin'
import type { Skill } from '../../types'

const skill = (path: string): Skill => ({ name: 'example', path, active: true, sourceId: '', hasFullDescription: true })

describe('skill provenance', () => {
  it('identifies the plugin distribution and version from its cache path', () => {
    expect(skillOrigin(skill('/home/user/.codex/plugins/cache/openai-primary-runtime/documents/26.1/skills/documents')))
      .toContainEqual({ label: 'Distribution', value: 'OpenAI runtime plugins' })
  })
  it('identifies system skills without inventing an author', () => {
    expect(skillOrigin(skill('/home/user/.codex/skills/.system/pdf')))
      .toEqual([{ label: 'Distribution', value: 'Codex built-in skills' }])
  })
  it('shows a recorded GitHub owner and repository', () => {
    expect(skillOrigin(skill('/skills/foo'), 'https://github.com/acme/tools/tree/main/skills/foo'))
      .toContainEqual({ label: 'Repository', value: 'acme/tools' })
  })
  it('does not mistake a lookalike domain for GitHub', () => {
    expect(skillOrigin(skill('/skills/foo'), 'https://github.com.example.org/acme/tools'))
      .not.toContainEqual({ label: 'Repository', value: 'acme/tools' })
  })
  it('recognizes Claude plugin caches with registry, plugin, and version', () => {
    expect(skillOrigin(skill('/Users/me/.claude/plugins/cache/acme/formatter/2.1/skills/format'))).toEqual([
      { label: 'Distribution', value: 'acme' }, { label: 'Plugin', value: 'formatter' }, { label: 'Version', value: '2.1' },
    ])
  })
  it('recognizes Gemini extensions, Kiro skills, and shared skills', () => {
    expect(skillOrigin(skill('/Users/me/.gemini/extensions/foo/skills/bar'))[0]).toEqual({ label: 'Distribution', value: 'Gemini extension skills' })
    expect(skillOrigin(skill('/Users/me/.kiro/skills/foo'))[0]).toEqual({ label: 'Distribution', value: 'Kiro skills' })
    expect(skillOrigin(skill('/Users/me/.agents/skills/foo'))[0]).toEqual({ label: 'Storage', value: 'Local shared skills folder' })
  })
  it('includes declared provenance and avoids repeating plugin package identity', () => {
    const metadata: SkillProvenance = { packageName: 'formatter', packageVersion: '2.1', declaredPublisher: 'Acme', declaredAuthor: 'A. Dev', manifestRepositoryUrl: 'https://github.com/acme/formatter' }
    const rows = skillOrigin(skill('/Users/me/.claude/plugins/cache/acme/formatter/2.1/skills/format'), undefined, metadata)
    expect(rows.filter(row => row.label === 'Plugin')).toHaveLength(1)
    expect(rows).toContainEqual({ label: 'Declared publisher', value: 'Acme' })
    expect(rows).toContainEqual({ label: 'Declared author', value: 'A. Dev' })
    expect(rows).not.toContainEqual({ label: 'Repository', value: 'acme/formatter' })
  })
})
