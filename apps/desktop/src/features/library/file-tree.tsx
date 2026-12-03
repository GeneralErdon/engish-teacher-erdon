import { useQuery } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { ChevronRight, FileText, Folder, FolderOpen } from 'lucide-react'
import { useMemo, useRef, useState, type KeyboardEvent } from 'react'

import { LoadError } from '@/components/load-error'
import { Skeleton } from '@/components/ui/skeleton'
import { cn } from '@/lib/utils'

import { displayName, readExpanded, storeExpanded, withAncestors } from './tree-storage'
import { buildTree, type TreeNode } from './tree-model'
import { treeQuery } from './use-library'

interface Row {
  node: TreeNode
  parent: string | null
}

function visibleRows(nodes: readonly TreeNode[], expanded: ReadonlySet<string>): Row[] {
  const rows: Row[] = []
  const walk = (level: readonly TreeNode[], parent: string | null) => {
    for (const node of level) {
      rows.push({ node, parent })
      if (node.kind === 'folder' && expanded.has(node.path)) walk(node.children, node.path)
    }
  }
  walk(nodes, null)
  return rows
}

/**
 * The learning folder as a tree (the WAI-ARIA tree pattern): arrow keys move, Right opens or
 * enters a folder, Left closes it or goes up, Enter opens a note. The open note is selected and
 * its folders open; the folders the learner opens are remembered on this device.
 */
export function FileTree({
  openPath,
  onOpenNote,
}: {
  /** The note shown now, if any. */
  openPath?: string | undefined
  /** After a note is opened from the tree (the phone's drawer closes). */
  onOpenNote?: () => void
}) {
  const tree = useQuery(treeQuery)
  const navigate = useNavigate()
  const nodes = useMemo(() => buildTree(tree.data?.entries ?? []), [tree.data])
  const [expanded, setExpandedState] = useState(() => withAncestors(readExpanded(), openPath))
  const [shownPath, setShownPath] = useState(openPath)
  const [active, setActive] = useState<string>()
  const items = useRef(new Map<string, HTMLLIElement>())

  // A note opened elsewhere (a link, the panel) shows with its folders open.
  if (openPath !== shownPath) {
    setShownPath(openPath)
    setExpandedState((current) => withAncestors(current, openPath))
  }

  const setExpanded = (next: Set<string>) => {
    setExpandedState(next)
    storeExpanded(next)
  }

  const rows = visibleRows(nodes, expanded)
  const tabStop =
    rows.find((row) => row.node.path === active)?.node.path ??
    rows.find((row) => row.node.path === openPath)?.node.path ??
    rows[0]?.node.path

  if (!tree.data) {
    return tree.isError ? (
      <div className="flex flex-col gap-2 px-2">
        <p className="text-muted-foreground text-sm">The learning folder could not be listed.</p>
        <LoadError error={tree.error} onRetry={() => void tree.refetch()} />
      </div>
    ) : (
      <Skeleton aria-label="Loading" className="h-40 rounded-lg" />
    )
  }
  if (rows.length === 0) {
    return <p className="text-muted-foreground px-2 text-sm">No notes yet.</p>
  }

  const focus = (path: string | null | undefined) => {
    if (!path) return
    setActive(path)
    items.current.get(path)?.focus()
  }

  const toggle = (path: string) => {
    const next = new Set(expanded)
    if (next.has(path)) next.delete(path)
    else next.add(path)
    setExpanded(next)
  }

  const open = (node: TreeNode) => {
    setActive(node.path)
    void navigate({ to: '/library/$', params: { _splat: node.path } })
    onOpenNote?.()
  }

  const onKeyDown = (event: KeyboardEvent, index: number) => {
    const row = rows[index]
    if (!row) return
    const { node } = row
    const isOpen = node.kind === 'folder' && expanded.has(node.path)
    const handled = (() => {
      switch (event.key) {
        case 'ArrowDown':
          focus(rows[index + 1]?.node.path)
          return true
        case 'ArrowUp':
          focus(rows[index - 1]?.node.path)
          return true
        case 'Home':
          focus(rows[0]?.node.path)
          return true
        case 'End':
          focus(rows.at(-1)?.node.path)
          return true
        case 'ArrowRight':
          if (node.kind !== 'folder') return true
          if (!isOpen) toggle(node.path)
          else focus(node.children[0]?.path)
          return true
        case 'ArrowLeft':
          if (isOpen) toggle(node.path)
          else focus(row.parent)
          return true
        case 'Enter':
          if (node.kind === 'folder') toggle(node.path)
          else open(node)
          return true
        default:
          return false
      }
    })()
    if (handled) event.preventDefault()
  }

  const render = (level: readonly TreeNode[], depth: number) =>
    level.map((node) => {
      const index = rows.findIndex((row) => row.node.path === node.path)
      const isFolder = node.kind === 'folder'
      const isOpen = isFolder && expanded.has(node.path)
      const Icon = isFolder ? (isOpen ? FolderOpen : Folder) : FileText
      const name = displayName(node)
      return (
        <li
          key={node.path}
          ref={(element) => {
            if (element) items.current.set(node.path, element)
            else items.current.delete(node.path)
          }}
          role="treeitem"
          aria-label={name}
          aria-level={depth + 1}
          aria-expanded={isFolder ? isOpen : undefined}
          aria-selected={node.path === openPath}
          tabIndex={node.path === tabStop ? 0 : -1}
          onKeyDown={(event) => {
            event.stopPropagation()
            onKeyDown(event, index)
          }}
          onFocus={(event) => {
            if (event.target === event.currentTarget) setActive(node.path)
          }}
          className="outline-none [&:focus-visible>div]:ring-2 [&:focus-visible>div]:ring-ring/60"
        >
          <div
            onClick={() => {
              setActive(node.path)
              if (isFolder) toggle(node.path)
              else open(node)
            }}
            style={{ paddingLeft: `${String(depth * 0.875 + 0.375)}rem` }}
            className={cn(
              'hover:bg-accent/70 flex cursor-pointer items-center gap-1.5 rounded-md py-1 pr-2 text-sm select-none',
              node.path === openPath && 'bg-accent text-accent-foreground font-medium',
            )}
          >
            <ChevronRight
              aria-hidden="true"
              className={cn(
                'size-3.5 shrink-0 transition-transform motion-reduce:transition-none',
                isFolder ? 'text-muted-foreground' : 'invisible',
                isOpen && 'rotate-90',
              )}
            />
            <Icon aria-hidden="true" className="text-muted-foreground size-4 shrink-0" />
            <span className="truncate">{name}</span>
          </div>
          {isOpen && node.children.length > 0 && (
            <ul role="group">{render(node.children, depth + 1)}</ul>
          )}
        </li>
      )
    })

  return (
    <ul role="tree" aria-label="Learning folder" className="flex flex-col">
      {render(nodes, 0)}
    </ul>
  )
}
