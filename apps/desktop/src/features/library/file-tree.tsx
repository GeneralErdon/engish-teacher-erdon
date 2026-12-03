import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { ChevronRight, FileText, Folder, FolderOpen } from 'lucide-react'
import { useMemo, useRef, useState, type KeyboardEvent } from 'react'

import { LoadError } from '@/components/load-error'
import { Skeleton } from '@/components/ui/skeleton'
import { api, type Schemas } from '@/lib/api/client'
import { errorMessage } from '@/lib/api/errors'
import { cn } from '@/lib/utils'

import { EntryActions, EntryContextMenu, TrashDialog } from './entry-menu'
import { NameInput } from './name-input'
import { joinPath, withMd } from './names'
import { flushNote } from './note-writes'
import { displayName, readExpanded, storeExpanded, withAncestors } from './tree-storage'
import { buildTree, isWithin, movedPath, parentOf, type TreeNode } from './tree-model'
import { treeQuery } from './use-library'

type Tree = Schemas['LibraryTree']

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
 *
 * Each entry has a menu (its "⋯", a right click, Shift+F10 or the menu key) with Rename, in
 * place, and Delete, to the trash once confirmed; F2 and Delete do the same. The open note
 * follows a rename, and the library goes back to its panel when the open note is deleted.
 */
export function FileTree({
  openPath,
  onOpenNote,
}: {
  /** The note shown now, if any. */
  openPath?: string | undefined
  /** After a note is opened from the tree (the phone's drawer closes). */
  onOpenNote?: (() => void) | undefined
}) {
  const tree = useQuery(treeQuery)
  const queryClient = useQueryClient()
  const navigate = useNavigate()
  const nodes = useMemo(() => buildTree(tree.data?.entries ?? []), [tree.data])
  const [expanded, setExpandedState] = useState(() => withAncestors(readExpanded(), openPath))
  const [shownPath, setShownPath] = useState(openPath)
  const [active, setActive] = useState<string>()
  const [renaming, setRenaming] = useState<string | null>(null)
  const [unsavedRename, setUnsavedRename] = useState(false)
  const [trashing, setTrashing] = useState<TreeNode | null>(null)
  const [menuFor, setMenuFor] = useState<string | null>(null)
  const items = useRef(new Map<string, HTMLLIElement>())
  const treeElement = useRef<HTMLUListElement>(null)
  /** The entry to focus once it is shown (renamed, or back from its name field). */
  const focusNext = useRef<string | null>(null)
  const move = api.useMutation('post', '/v1/library/move', {
    onSuccess: (result, { body }) => {
      afterMove(body.source, result.path)
    },
  })

  // A note opened elsewhere (a link, the panel) shows with its folders open.
  if (openPath !== shownPath) {
    setShownPath(openPath)
    setExpandedState((current) => withAncestors(current, openPath))
  }

  const setExpanded = (next: Set<string>) => {
    setExpandedState(next)
    storeExpanded(next)
  }

  const reread = () => {
    void queryClient.invalidateQueries({ queryKey: treeQuery.queryKey })
  }

  /** `source` is `target` now: the tree, the open folders and the open note follow it. */
  function afterMove(source: string, target: string) {
    queryClient.setQueryData<Tree>(treeQuery.queryKey, (current) =>
      current
        ? {
            entries: current.entries.map((entry) => ({
              ...entry,
              path: movedPath(entry.path, source, target) ?? entry.path,
            })),
          }
        : current,
    )
    reread()
    setExpanded(new Set([...expanded].map((path) => movedPath(path, source, target) ?? path)))
    focusNext.current = target
    setActive(target)
    setRenaming(null)
    const followed = openPath ? movedPath(openPath, source, target) : null
    if (followed) {
      void navigate({
        to: '/library/$',
        params: { _splat: followed },
        search: (previous) => previous,
        replace: true,
      })
    }
  }

  /** `path` went to the trash: the tree drops it, and the open note is left if it went too. */
  const afterTrash = (path: string) => {
    queryClient.setQueryData<Tree>(treeQuery.queryKey, (current) =>
      current
        ? { entries: current.entries.filter((entry) => !isWithin(entry.path, path)) }
        : current,
    )
    reread()
    setTrashing(null)
    if (openPath && isWithin(openPath, path)) void navigate({ to: '/library' })
  }

  /** Focus on `path`'s entry, or its folder's, or the first one when both are gone. */
  const refocus = (path: string) => {
    const element =
      items.current.get(path) ??
      items.current.get(parentOf(path)) ??
      // The first entry shown, in the page's order (not the order the entries mounted in).
      treeElement.current?.querySelector<HTMLElement>('[role="treeitem"]')
    element?.focus()
  }

  const startRename = (node: TreeNode) => {
    if (node.protection.rename) return
    move.reset()
    setUnsavedRename(false)
    setRenaming(node.path)
  }

  const askToTrash = (node: TreeNode) => {
    if (!node.protection.delete) setTrashing(node)
  }

  const rename = (node: TreeNode, name: string) => {
    const target = joinPath(parentOf(node.path), node.kind === 'file' ? withMd(name) : name)
    // The name as the field showed it ("Draft.md" for "Draft.md.md") is no change either.
    if (name === displayName(node) || target === node.path) {
      focusNext.current = node.path
      setRenaming(null)
      return
    }
    // The open note moves with it: what its editor holds is saved first, where it is now.
    const open = openPath && isWithin(openPath, node.path) ? openPath : null
    void (open ? flushNote(open) : Promise.resolve(true)).then((saved) => {
      if (saved) move.mutate({ body: { source: node.path, target } })
      else setUnsavedRename(true)
    })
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
    // Not modified keys: Alt+arrows and the like are the browser's.
    if (event.altKey || event.ctrlKey || event.metaKey) return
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
        case 'F2':
          startRename(node)
          return true
        case 'Delete':
          askToTrash(node)
          return true
        case 'ContextMenu':
          setMenuFor(node.path)
          return true
        case 'F10':
          if (!event.shiftKey) return false
          setMenuFor(node.path)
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
            if (element && focusNext.current === node.path) {
              focusNext.current = null
              element.focus()
            }
          }}
          role="treeitem"
          aria-label={name}
          aria-level={depth + 1}
          aria-expanded={isFolder ? isOpen : undefined}
          aria-selected={node.path === openPath}
          tabIndex={node.path === tabStop ? 0 : -1}
          onKeyDown={(event) => {
            // The entry's own keys only: not those of its name field or of an entry inside it.
            if (event.target !== event.currentTarget) return
            onKeyDown(event, index)
          }}
          onFocus={(event) => {
            if (event.target === event.currentTarget) setActive(node.path)
          }}
          className="outline-none [&:focus-visible>div]:ring-2 [&:focus-visible>div]:ring-ring/60"
        >
          {renaming === node.path ? (
            <div
              style={{ paddingLeft: `${String(depth * 0.875 + 0.375)}rem` }}
              className="flex items-start gap-1.5 py-0.5 pr-2"
            >
              <ChevronRight aria-hidden="true" className="invisible mt-1.5 size-3.5 shrink-0" />
              <Icon aria-hidden="true" className="text-muted-foreground mt-1.5 size-4 shrink-0" />
              <NameInput
                label={`New name for ${name}`}
                kind={node.kind}
                initial={name}
                error={
                  unsavedRename
                    ? 'The open note’s last changes are not saved yet: save them first.'
                    : move.isError && move.variables.body.source === node.path
                      ? errorMessage(move.error)
                      : null
                }
                pending={move.isPending}
                onCommit={(next) => {
                  rename(node, next)
                }}
                onCancel={() => {
                  focusNext.current = node.path
                  setRenaming(null)
                }}
              />
            </div>
          ) : (
            <EntryContextMenu
              node={node}
              onRename={() => {
                startRename(node)
              }}
              onDelete={() => {
                askToTrash(node)
              }}
              onDismiss={() => {
                refocus(node.path)
              }}
            >
              <div
                onClick={(event) => {
                  // A click in the entry's menu reaches here through React's tree (the menu is
                  // in a portal): only a click on the row itself opens the entry.
                  if (
                    !(event.target instanceof Node) ||
                    !event.currentTarget.contains(event.target)
                  ) {
                    return
                  }
                  setActive(node.path)
                  if (isFolder) toggle(node.path)
                  else open(node)
                }}
                style={{ paddingLeft: `${String(depth * 0.875 + 0.375)}rem` }}
                className={cn(
                  'group/row hover:bg-accent/70 flex cursor-pointer items-center gap-1.5 rounded-md py-1 pr-1 text-sm select-none',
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
                <span className="min-w-0 flex-1 truncate" title={name}>
                  {name}
                </span>
                <EntryActions
                  node={node}
                  open={menuFor === node.path}
                  onOpenChange={(next) => {
                    // Another entry's menu may open as this one closes: close only this one.
                    setMenuFor((current) =>
                      next ? node.path : current === node.path ? null : current,
                    )
                  }}
                  onRename={() => {
                    startRename(node)
                  }}
                  onDelete={() => {
                    askToTrash(node)
                  }}
                  onDismiss={() => {
                    refocus(node.path)
                  }}
                />
              </div>
            </EntryContextMenu>
          )}
          {isOpen && node.children.length > 0 && (
            <ul role="group">{render(node.children, depth + 1)}</ul>
          )}
        </li>
      )
    })

  return (
    <>
      <ul ref={treeElement} role="tree" aria-label="Learning folder" className="flex flex-col">
        {render(nodes, 0)}
      </ul>
      {trashing && (
        <TrashDialog
          node={trashing}
          onCancel={() => {
            setTrashing(null)
          }}
          onTrashed={afterTrash}
          onClosed={() => {
            refocus(trashing.path)
          }}
        />
      )}
    </>
  )
}
