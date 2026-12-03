import type { Schemas } from '@/lib/api/client'

type TreeEntry = Schemas['TreeEntry']
type Protection = Schemas['Protection']

export interface TreeNode {
  path: string
  /** The last segment of `path`, as on disk (a note's `.md` included). */
  name: string
  kind: 'file' | 'folder'
  children: TreeNode[]
  protection: Protection
}

/** The folder whose notes are named by date, shown newest first. */
const SESSIONS = 'sessions'

const byName = (a: TreeNode, b: TreeNode) =>
  a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }) || a.name.localeCompare(b.name)

function sortNodes(nodes: TreeNode[], parent: string): TreeNode[] {
  const folders = nodes.filter((node) => node.kind === 'folder').sort(byName)
  const files = nodes.filter((node) => node.kind === 'file').sort(byName)
  if (parent === SESSIONS) files.reverse()
  for (const folder of folders) folder.children = sortNodes(folder.children, folder.path)
  return [...folders, ...files]
}

/** The folder holding `path` (`''`: the root). */
export const parentOf = (path: string) => path.slice(0, Math.max(0, path.lastIndexOf('/')))

/** `path` is `entry` or inside it. */
export const isWithin = (path: string, entry: string) =>
  path === entry || path.startsWith(`${entry}/`)

/** Where `path` is once `source` became `target`; null when the move did not touch it. */
export function movedPath(path: string, source: string, target: string): string | null {
  return isWithin(path, source) ? target + path.slice(source.length) : null
}

/**
 * The flat list the api gives, as a tree: folders first, then notes, A→Z ignoring case; the
 * notes directly in `sessions/` newest first (their names are dates).
 */
export function buildTree(entries: readonly TreeEntry[]): TreeNode[] {
  const nodes = new Map<string, TreeNode>()
  for (const entry of entries) {
    nodes.set(entry.path, {
      path: entry.path,
      name: entry.path.slice(entry.path.lastIndexOf('/') + 1),
      kind: entry.kind,
      children: [],
      protection: entry.protection,
    })
  }
  const roots: TreeNode[] = []
  for (const node of nodes.values()) {
    const parent = nodes.get(parentOf(node.path))
    if (parent?.kind === 'folder') parent.children.push(node)
    else roots.push(node)
  }
  return sortNodes(roots, '')
}

/** The folders that hold `path`, outermost first. */
export function ancestors(path: string): string[] {
  const parts = path.split('/').slice(0, -1)
  return parts.map((_, index) => parts.slice(0, index + 1).join('/'))
}

/**
 * Where "New note" and "New folder" create: in the open folder, or the open note's folder, or
 * the root (`''`) when that folder is not in the tree.
 */
export function folderOf(path: string | undefined, entries: readonly TreeEntry[]): string {
  if (!path) return ''
  const entry = entries.find((candidate) => candidate.path === path)
  const folder = entry?.kind === 'folder' ? path : parentOf(path)
  if (!folder) return ''
  return entries.some((candidate) => candidate.path === folder && candidate.kind === 'folder')
    ? folder
    : ''
}
