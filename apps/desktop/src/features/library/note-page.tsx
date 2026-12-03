import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Link, useNavigate, useSearch } from '@tanstack/react-router'
import { BookOpen, ChevronRight, PencilLine } from 'lucide-react'
import { useId, useRef, useState } from 'react'

import { LoadError } from '@/components/load-error'
import { SegmentedControl } from '@/components/segmented-control'
import { Skeleton } from '@/components/ui/skeleton'
import { api, type Schemas } from '@/lib/api/client'
import { ApiError, errorMessage } from '@/lib/api/errors'

import { CheckAnswers } from './check-answers'
import { EntryActions, TrashDialog } from './entry-menu'
import { ReadingView } from './markdown/reading-view'
import { NameInput } from './name-input'
import { joinPath, withMd } from './names'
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
  const queryClient = useQueryClient()
  const actions = useRef<HTMLButtonElement>(null)
  const [menu, setMenu] = useState(false)
  const [renaming, setRenaming] = useState(false)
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
              void navigate({
                to: '/library/$',
                params: { _splat: file.path },
                search: { mode: next === 'edit' ? 'edit' : undefined },
                replace: true,
              })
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
          error={move.isError ? errorMessage(move.error) : null}
          pending={move.isPending}
          onCommit={(next) => {
            const target = joinPath(parentOf(file.path), withMd(next))
            if (next === name || target === file.path) {
              setRenaming(false)
              focusActions()
            } else {
              move.mutate({ body: { source: file.path, target } })
            }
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
  const file = useQuery({
    ...fileQuery(path),
    refetchOnWindowFocus: 'always',
    refetchInterval: (query) => {
      const data = query.state.data
      return data && (data.notes_pending || data.checking) ? NOTE_POLL_MS : false
    },
  })

  // Gone (deleted or renamed elsewhere): that wins over the note as it was last read.
  if (file.error instanceof ApiError && file.error.status === 404) return <Missing />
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
        <p className="text-muted-foreground text-sm">Editing mode is on its way.</p>
      )}
    </section>
  )
}
