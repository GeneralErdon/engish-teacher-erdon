import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { FilePlus, FolderPlus } from 'lucide-react'
import { useRef, useState } from 'react'

import { Button } from '@/components/ui/button'
import { api } from '@/lib/api/client'
import { ApiError, errorMessage } from '@/lib/api/errors'

import { NameInput } from './name-input'
import { joinPath, withMd } from './names'
import { folderOf } from './tree-model'
import { treeQuery } from './use-library'

type Kind = 'file' | 'folder'

/**
 * "New note" and "New folder", above the tree. They create in the open note's folder (the root
 * when nothing is open), named in a field that opens under them. A new note opens in editing
 * mode.
 */
export function TreeActions({
  openPath,
  onOpenNote,
}: {
  openPath?: string | undefined
  /** After the new note is opened (the phone's drawer closes). */
  onOpenNote?: (() => void) | undefined
}) {
  const tree = useQuery(treeQuery)
  const queryClient = useQueryClient()
  const navigate = useNavigate()
  const [creating, setCreating] = useState<Kind | null>(null)
  const noteButton = useRef<HTMLButtonElement>(null)
  const folderButton = useRef<HTMLButtonElement>(null)
  const folder = folderOf(openPath, tree.data?.entries ?? [])
  const write = api.useMutation('put', '/v1/library/file')
  const makeFolder = api.useMutation('post', '/v1/library/folders')

  const start = (kind: Kind) => {
    write.reset()
    makeFolder.reset()
    setCreating(kind)
  }

  const stop = (kind: Kind) => {
    setCreating(null)
    const button = kind === 'file' ? noteButton : folderButton
    button.current?.focus()
  }

  const commit = (kind: Kind, name: string) => {
    if (kind === 'file') {
      const path = joinPath(folder, withMd(name))
      write.mutate(
        { body: { path, text: '', version: null } },
        {
          onSuccess: () => {
            setCreating(null)
            void queryClient.invalidateQueries({ queryKey: treeQuery.queryKey })
            void navigate({ to: '/library/$', params: { _splat: path }, search: { mode: 'edit' } })
            onOpenNote?.()
          },
        },
      )
    } else {
      makeFolder.mutate(
        { body: { path: joinPath(folder, name) } },
        {
          onSuccess: () => {
            void queryClient.invalidateQueries({ queryKey: treeQuery.queryKey })
            stop('folder')
          },
        },
      )
    }
  }

  // A new note over one that exists is a 409 carrying that note, not a message.
  const writeError = write.isError
    ? write.error instanceof ApiError && write.error.status === 409
      ? `${write.variables.body.path} already exists.`
      : errorMessage(write.error)
    : null
  const folderError = makeFolder.isError ? errorMessage(makeFolder.error) : null

  return (
    <div className="flex flex-col gap-2">
      <div className="flex flex-wrap gap-1">
        <Button
          ref={noteButton}
          variant="ghost"
          size="sm"
          onClick={() => {
            start('file')
          }}
        >
          <FilePlus aria-hidden="true" />
          New note
        </Button>
        <Button
          ref={folderButton}
          variant="ghost"
          size="sm"
          onClick={() => {
            start('folder')
          }}
        >
          <FolderPlus aria-hidden="true" />
          New folder
        </Button>
      </div>
      {creating && (
        <div className="flex flex-col gap-1 px-1">
          <NameInput
            key={creating}
            label={creating === 'file' ? 'Name of the new note' : 'Name of the new folder'}
            kind={creating}
            error={creating === 'file' ? writeError : folderError}
            pending={write.isPending || makeFolder.isPending}
            onCommit={(name) => {
              commit(creating, name)
            }}
            onCancel={() => {
              stop(creating)
            }}
          />
          <p className="text-muted-foreground text-xs break-words">
            {folder ? `In ${folder}` : 'In your learning folder'}
          </p>
        </div>
      )}
    </div>
  )
}
