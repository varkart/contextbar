import type { Skill } from '../types'

export interface SkillProvenance {
  distribution?: string | null
  packageName?: string | null
  packageVersion?: string | null
  declaredPublisher?: string | null
  declaredAuthor?: string | null
  manifestRepositoryUrl?: string | null
  installSourceUrl?: string | null
  checkoutRemoteUrl?: string | null
  userProvidedSourceUrl?: string | null
  resolvedPath?: string | null
}

export function skillOrigin(skill: Skill, sourceUrl?: string, provenance?: SkillProvenance | null) {
  const rows: { label: string; value: string }[] = []
  const plugin = skill.path.match(/\/\.codex\/plugins\/cache\/([^/]+)\/([^/]+)\/([^/]+)(?:\/|$)/)
  if (plugin) {
    const [, registry, name, version] = plugin
    const distributions: Record<string, string> = {
      'openai-primary-runtime': 'OpenAI runtime plugins',
      'openai-curated-remote': 'OpenAI curated plugins',
      'openai-bundled': 'OpenAI bundled plugins',
    }
    rows.push({ label: 'Distribution', value: distributions[registry] ?? registry })
    rows.push({ label: 'Plugin', value: name }, { label: 'Version', value: version })
  } else if ((skill.path.match(/\/\.claude\/plugins\/cache\/([^/]+)\/([^/]+)\/([^/]+)(?:\/|$)/))) {
    const [, registry, name, version] = skill.path.match(/\/\.claude\/plugins\/cache\/([^/]+)\/([^/]+)\/([^/]+)(?:\/|$)/)!
    rows.push({ label: 'Distribution', value: registry }, { label: 'Plugin', value: name }, { label: 'Version', value: version })
  } else if (skill.path.includes('/.gemini/extensions/')) {
    rows.push({ label: 'Distribution', value: 'Gemini extension skills' })
  } else if (skill.path.includes('/.kiro/skills/')) {
    rows.push({ label: 'Distribution', value: 'Kiro skills' })
  } else if (skill.path.includes('/.codex/skills/.system/')) {
    rows.push({ label: 'Distribution', value: 'Codex built-in skills' })
  } else if (skill.path.includes('/.agents/skills/')) {
    rows.push({ label: 'Storage', value: 'Local shared skills folder' })
  } else {
    rows.push({ label: 'Storage', value: 'Local skill folder or file' })
  }
  if (provenance?.distribution) rows.push({ label: 'Package source', value: provenance.distribution })
  if (provenance?.packageName && !rows.some(row => row.label === 'Plugin' && row.value === provenance.packageName)) rows.push({ label: 'Package', value: provenance.packageName })
  if (provenance?.packageVersion && !rows.some(row => row.label === 'Version' && row.value === provenance.packageVersion)) rows.push({ label: 'Package version', value: provenance.packageVersion })
  if (provenance?.declaredPublisher) rows.push({ label: 'Declared publisher', value: provenance.declaredPublisher })
  if (provenance?.declaredAuthor) rows.push({ label: 'Declared author', value: provenance.declaredAuthor })
  if (provenance?.resolvedPath && provenance.resolvedPath !== skill.path) rows.push({ label: 'Resolved path', value: provenance.resolvedPath })
  const repositoryUrl = sourceUrl ?? provenance?.userProvidedSourceUrl
  if (repositoryUrl) {
    try {
      const url = new URL(repositoryUrl)
      if (url.protocol === 'https:' || url.protocol === 'http:') {
        const parts = url.pathname.split('/').filter(Boolean)
        if (url.hostname.toLowerCase() === 'github.com' && parts.length >= 2) {
          rows.push({ label: 'GitHub owner', value: parts[0] })
          rows.push({ label: 'Repository', value: parts.slice(0, 2).join('/') })
        } else {
          rows.push({ label: 'Source website', value: url.hostname })
        }
      }
    } catch { /* An unrecognized source is shown by the existing source link. */ }
  }
  return rows
}
