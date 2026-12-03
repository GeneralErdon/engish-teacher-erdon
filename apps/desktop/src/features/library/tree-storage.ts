import { ancestors, type TreeNode } from './tree-model'

/** Where the open folders are kept on this device. */
export const EXPANDED_KEY = 'vt.library.expanded'

export function readExpanded(): Set<string> {
  try {
    const stored: unknown = JSON.parse(localStorage.getItem(EXPANDED_KEY) ?? '[]')
    return new Set(
      Array.isArray(stored)
        ? stored.filter((item): item is string => typeof item === 'string')
        : [],
    )
  } catch {
    return new Set() // blocked storage, or a value it cannot read
  }
}

export function storeExpanded(expanded: ReadonlySet<string>) {
  try {
    localStorage.setItem(EXPANDED_KEY, JSON.stringify([...expanded]))
  } catch {
    // Storage blocked (private window, site data off): the tree still works for this visit.
  }
}

export const withAncestors = (expanded: ReadonlySet<string>, path: string | undefined) =>
  path ? new Set([...expanded, ...ancestors(path)]) : new Set(expanded)

/** A note's name without `.md`, as Obsidian shows it. */
export const displayName = (node: Pick<TreeNode, 'name' | 'kind'>) =>
  node.kind === 'file' ? node.name.replace(/\.md$/, '') : node.name
