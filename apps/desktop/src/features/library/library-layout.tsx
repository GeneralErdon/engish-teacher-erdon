import { Outlet, useNavigate } from '@tanstack/react-router'
import { FolderTree } from 'lucide-react'
import { useEffect, useRef, useState, type RefObject } from 'react'

import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogTitle,
  DialogTrigger,
} from '@/components/ui/dialog'
import { useMediaQuery, WIDE_QUERY } from '@/lib/use-media-query'

import { FileTree } from './file-tree'
import { SearchBox } from './search-box'
import { SearchResults } from './search-results'
import { TreeActions } from './tree-actions'
import { useLibrarySearch } from './use-library'
import { useOpenPath } from './use-open-path'

/**
 * The Files column: the search field, "New note" and "New folder", then the tree, or what the
 * search found while the field holds text.
 */
function FilesPanel({
  openPath,
  query,
  onQuery,
  searchRef,
  onOpenNote,
}: {
  openPath: string | undefined
  query: string
  onQuery: (query: string) => void
  searchRef: RefObject<HTMLInputElement | null>
  onOpenNote?: (() => void) | undefined
}) {
  const navigate = useNavigate()
  const search = useLibrarySearch(query)
  const resultsRef = useRef<HTMLUListElement>(null)

  const openResult = (path: string) => {
    void navigate({ to: '/library/$', params: { _splat: path } })
    onOpenNote?.()
  }

  return (
    <div className="flex flex-col gap-3">
      <SearchBox
        value={query}
        onChange={onQuery}
        inputRef={searchRef}
        onSubmit={() => {
          const first = search.enough ? search.results.data?.results[0] : undefined
          if (first) openResult(first.path)
        }}
        onDown={() => {
          resultsRef.current?.focus()
        }}
      />
      <TreeActions openPath={openPath} onOpenNote={onOpenNote} />
      {search.wanted ? (
        <SearchResults
          search={search}
          onOpen={openResult}
          listRef={resultsRef}
          onLeave={() => {
            searchRef.current?.focus()
          }}
        />
      ) : (
        <FileTree openPath={openPath} onOpenNote={onOpenNote} />
      )}
    </div>
  )
}

/**
 * The library: the learning folder's tree beside the content (the progress panel, or a note).
 * On a phone the tree moves into a drawer opened by a "Files" button. Ctrl/Cmd+K, anywhere in
 * the library, goes to the search field (opening the drawer on a phone).
 */
export function LibraryLayout() {
  const wide = useMediaQuery(WIDE_QUERY)
  const openPath = useOpenPath()
  const [drawer, setDrawer] = useState(false)
  const [query, setQuery] = useState('')
  const searchRef = useRef<HTMLInputElement>(null)
  const drawerRef = useRef<HTMLDivElement>(null)
  /** The drawer was opened by Ctrl/Cmd+K: it opens on the search field. */
  const toSearch = useRef(false)

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key.toLowerCase() !== 'k' || !(event.ctrlKey || event.metaKey)) return
      if (event.altKey || event.shiftKey) return
      event.preventDefault()
      if (wide) {
        searchRef.current?.focus()
        searchRef.current?.select()
      } else if (searchRef.current) {
        searchRef.current.focus()
        searchRef.current.select()
      } else {
        toSearch.current = true
        setDrawer(true)
      }
    }
    // Captured: the tree's entries keep their keys from the page, not this one.
    document.addEventListener('keydown', onKeyDown, true)
    return () => {
      document.removeEventListener('keydown', onKeyDown, true)
    }
  }, [wide])

  const panel = (onOpenNote?: () => void) => (
    <FilesPanel
      openPath={openPath}
      query={query}
      onQuery={setQuery}
      searchRef={searchRef}
      onOpenNote={onOpenNote}
    />
  )

  return (
    <div className="flex flex-col gap-6 md:grid md:grid-cols-[16rem_minmax(0,1fr)] md:items-start">
      {wide ? (
        <nav
          aria-label="Files"
          className="bg-card sticky top-10 flex max-h-[calc(100dvh-5rem)] flex-col gap-3 overflow-y-auto rounded-xl border p-3"
        >
          {panel()}
        </nav>
      ) : (
        <Dialog open={drawer} onOpenChange={setDrawer}>
          <DialogTrigger asChild>
            <Button variant="outline" size="sm" className="self-start">
              <FolderTree aria-hidden="true" />
              Files
            </Button>
          </DialogTrigger>
          <DialogContent
            ref={drawerRef}
            side="left"
            onOpenAutoFocus={(event) => {
              // Not the search field (a phone would open its keyboard), unless asked with Ctrl+K.
              event.preventDefault()
              if (toSearch.current) {
                searchRef.current?.focus()
                searchRef.current?.select()
              } else drawerRef.current?.focus()
              toSearch.current = false
            }}
            onEscapeKeyDown={(event) => {
              // Esc in a name field cancels it, and in the search field clears it: not the drawer.
              const target = event.target
              if (
                target instanceof HTMLInputElement &&
                (target.type !== 'search' || target.value !== '')
              ) {
                event.preventDefault()
              }
            }}
          >
            <DialogTitle>Files</DialogTitle>
            <DialogDescription className="sr-only">
              The notes in your learning folder.
            </DialogDescription>
            {panel(() => {
              setDrawer(false)
            })}
          </DialogContent>
        </Dialog>
      )}
      <div className="min-w-0">
        <Outlet />
      </div>
    </div>
  )
}
