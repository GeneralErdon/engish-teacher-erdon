import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Link, useNavigate, useSearch } from '@tanstack/react-router'
import { BookOpen, ChevronRight, PencilLine } from 'lucide-react'
import { useEffect, useId, useRef, useState } from 'react'

import { LoadError } from '@/components/load-error'
import { SegmentedControl } from '@/components/segmented-control'
import { Skeleton } from '@/components/ui/skeleton'
import { api, type Schemas } from '@/lib/api/client'
import { ApiError, errorMessage } from '@/lib/api/errors'

import { CheckAnswers } from './check-answers'
import { EditingView } from './editor/editing-view'
import { EntryActions, TrashDialog } from './entry-menu'
import { ReadingView } from './markdown/reading-view'
import { NameInput } from './name-input'
import { joinPath, withMd } from './names'
import { afterWrites, flushNote } from './note-writes'
import { parentOf, type TreeNode } from './tree-model'
import { displayName } from './tree-storage'
import { NOTE_POLL_MS, fileQuery, treeQuery } from './use-library'
import { useOpenPath } from './use-open-path'

type LibraryFile = Schemas['LibraryFile']
type Mode = 'read' | 'edit'

const MODES = [
  { value: 'read', label: 'Reading', icon: BookOpen },
  { value: 'edit', label: 'Editing', icon: PencilLine },
] as const

/**
 * Switches the note between reading and editing. An answer still in its field is handed over
 * first (leaving the field saves it), and the switch waits for the note's queued writes, so the
 * editor opens on the text with them.
 */
function useSwitchMode(path: string) {
  const navigate = useNavigate()
  return async (next: Mode) => {
    if (document.activeElement instanceof HTMLElement) document.activeElement.blur()
    await afterWrites(path)
    await navigate({
      to: '/library/$',
      params: { _splat: path },
      search: { mode: next === 'edit' ? 'edit' : undefined },
      replace: true,
    })
  }
}

/** The open note's folders, outermost first, under the library. */
function Breadcrumbs({ path }: { path: string }) {
  const folders = parentOf(path).split('/').filter(Boolean)
  return (
    <nav aria-label="Breadcrumb">
      <ol className="text-muted-foreground flex flex-wrap items-center gap-1 text-xs">
        <li>
          <Link to="/library" className="hover:text-foreground underline-offset-4 hover:underline">
            Library
          </Link>
        </li>
        {folders.map((folder, index) => (
          <li key={`${String(index)}:${folder}`} className="flex items-center gap-1">
            <ChevronRight aria-hidden="true" className="size-3" />
            <span className="break-all">{folder}</span>
          </li>
        ))}
      </ol>
    </nav>
  )
}

/** "This note does not exist": the URL's note is not in the learning folder (any more). */
function Missing() {
  return (
    <section aria-labelledby="note-missing" className="flex flex-col gap-3">
      <h1 id="note-missing" className="text-2xl font-extrabold tracking-tight">
        This note does not exist
      </h1>
      <p className="text-muted-foreground">It may have been renamed, moved or deleted.</p>
      <Link to="/library" className="text-primary self-start underline underline-offset-4">
        Back to your notebook
      </Link>
    </section>
  )
}

/** The note's header: where it is, its title, Reading | Editing, and its actions. */
function NoteHeader({ file, mode, titleId }: { file: LibraryFile; mode: Mode; titleId: string }) {
  const navigate = useNavigate()
  const switchMode = useSwitchMode(file.path)
  const queryClient = useQueryClient()
  const actions = useRef<HTMLButtonElement>(null)
  const [menu, setMenu] = useState(false)
  const [renaming, setRenaming] = useState(false)
  const [unsaved, setUnsaved] = useState(false)
  const [trashing, setTrashing] = useState(false)
  const node: TreeNode = {
    path: file.path,
    name: file.path.slice(file.path.lastIndexOf('/') + 1),
    kind: 'file',
    children: [],
    protection: file.protection,
  }
  const name = displayName(node)
  const move = api.useMutation('post', '/v1/library/move', {
    onSuccess: (result) => {
      setRenaming(false)
      void queryClient.invalidateQueries({ queryKey: treeQuery.queryKey })
      void navigate({
        to: '/library/$',
        params: { _splat: result.path },
        search: (previous) => previous,
        replace: true,
      })
    },
  })

  const focusActions = () => {
    actions.current?.focus()
  }

  return (
    <header className="flex flex-col gap-3">
      <Breadcrumbs path={file.path} />
      <div className="flex flex-wrap items-start justify-between gap-3">
        <h1
          id={titleId}
          className="min-w-0 flex-1 text-3xl font-extrabold tracking-tight break-words"
        >
          {file.title}
        </h1>
        <div className="flex items-center gap-2">
          <SegmentedControl<Mode>
            label="Mode"
            options={MODES}
            value={mode}
            onChange={(next) => {
              void switchMode(next)
            }}
          />
          <EntryActions
            variant="header"
            triggerRef={actions}
            node={node}
            open={menu}
            onOpenChange={setMenu}
            onRename={() => {
              move.reset()
              setUnsaved(false)
              setRenaming(true)
            }}
            onDelete={() => {
              setTrashing(true)
            }}
            onDismiss={focusActions}
          />
        </div>
      </div>
      {renaming && (
        <NameInput
          label={`New name for ${name}`}
          kind="file"
          initial={name}
          className="max-w-md"
          error={
            unsaved
              ? 'The note’s last changes are not saved yet: save them first.'
              : move.isError
                ? errorMessage(move.error)
                : null
          }
          pending={move.isPending}
          onCommit={(next) => {
            const target = joinPath(parentOf(file.path), withMd(next))
            if (next === name || target === file.path) {
              setRenaming(false)
              focusActions()
              return
            }
            // What the editor holds is saved first, where the note is now.
            void flushNote(file.path).then((saved) => {
              if (saved) move.mutate({ body: { source: file.path, target } })
              else setUnsaved(true)
            })
          }}
          onCancel={() => {
            setRenaming(false)
            focusActions()
          }}
        />
      )}
      {trashing && (
        <TrashDialog
          node={node}
          onCancel={() => {
            setTrashing(false)
          }}
          onTrashed={() => {
            setTrashing(false)
            void queryClient.invalidateQueries({ queryKey: treeQuery.queryKey })
            void navigate({ to: '/library' })
          }}
          onClosed={focusActions}
        />
      )}
    </header>
  )
}

/**
 * A note of the learning folder, by its path in the URL: its header and its content, in reading
 * mode unless the URL says `mode=edit`. Read again when the window comes back, and every few
 * seconds while the note-taker is writing its notes or checking its answers.
 */
export function NotePage() {
  const path = useOpenPath() ?? ''
  const search = useSearch({ from: '/library/$' })
  const mode: Mode = search.mode === 'edit' ? 'edit' : 'read'
  const titleId = useId()

  // Ctrl/Cmd+E switches between reading and editing, as in Obsidian (editing saves first: the
  // editing view holds the way out until what is pending is saved).
  const switchMode = useSwitchMode(path)
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (!(event.ctrlKey || event.metaKey) || event.altKey || event.shiftKey) return
      if (event.key.toLowerCase() !== 'e' || !path) return
      event.preventDefault()
      void switchMode(mode === 'edit' ? 'read' : 'edit')
    }
    document.addEventListener('keydown', onKeyDown)
    return () => {
      document.removeEventListener('keydown', onKeyDown)
    }
  }, [switchMode, path, mode])

  const file = useQuery({
    ...fileQuery(path),
    refetchOnWindowFocus: 'always',
    refetchInterval: (query) => {
      const data = query.state.data
      return data && (data.notes_pending || data.checking) ? NOTE_POLL_MS : false
    },
  })

  // Gone (deleted or renamed elsewhere): that wins over the note as it was last read.
  // While editing, the editor stays: what is typed is not lost, and its next save says the
  // note was deleted (Save it again, or Close).
  const gone = file.error instanceof ApiError && file.error.status === 404
  if (gone && !(mode === 'edit' && file.data)) return <Missing />
  if (!file.data) {
    return file.isError ? (
      <LoadError error={file.error} onRetry={() => void file.refetch()} />
    ) : (
      <Skeleton aria-label="Loading" className="h-64 rounded-xl" />
    )
  }
  return (
    <section aria-labelledby={titleId} className="flex flex-col gap-6">
      {/* Keyed by the note: a rename or a message never carries over to the next note. */}
      <NoteHeader key={file.data.path} file={file.data} mode={mode} titleId={titleId} />
      {mode === 'read' ? (
        <>
          {file.data.kind === 'exercises' && <CheckAnswers file={file.data} />}
          <ReadingView key={file.data.path} file={file.data} />
        </>
      ) : (
        <EditingView key={file.data.path} file={file.data} />
      )}
    </section>
  )
}
