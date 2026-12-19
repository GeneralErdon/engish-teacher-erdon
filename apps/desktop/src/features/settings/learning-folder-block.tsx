import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Loader2, Save, XCircle } from 'lucide-react'
import { useEffect, useId, useRef, useState, type RefObject } from 'react'

import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Skeleton } from '@/components/ui/skeleton'
import { Switch } from '@/components/ui/switch'
import { api, type Schemas } from '@/lib/api/client'
import { ApiError, errorMessage } from '@/lib/api/errors'
import { onThisPhone } from '@/lib/platform'

import { Field } from './field'
import { FolderBrowserDialog } from './folder-browser-dialog'
import { LoadError } from '@/components/load-error'
import { isLibraryQuery } from '@/features/library/use-library'

import { notebookQuery } from './use-notebook'

type NotebookView = Schemas['NotebookView']

function waiting(count: number, one: string, many: string) {
  return `${String(count)} ${count === 1 ? one : many}`
}

/**
 * Where the learning folder is, whether the note-taker also makes material by itself, and what
 * it is waiting on or could not do. Conversations and notes land there as plain text.
 */
export function LearningFolderBlock() {
  const notebook = useQuery(notebookQuery)

  return (
    <section aria-labelledby="learning-folder-title" className="flex flex-col gap-5 border-t pt-5">
      <h3 id="learning-folder-title" className="font-display text-lg font-semibold">
        Learning folder
      </h3>
      {notebook.data ? (
        <FolderSettings view={notebook.data} />
      ) : notebook.isError ? (
        <LoadError error={notebook.error} onRetry={() => void notebook.refetch()} />
      ) : (
        <Skeleton aria-label="Loading" className="h-24 rounded-xl" />
      )}
    </section>
  )
}

/** Where focus goes once a save or a dismissal settles (the control it started from may have
 * been disabled meanwhile, or gone). */
type FocusTarget = ({ on: 'field' } | { on: 'switch' } | { on: 'dismissed'; index: number }) & {
  /** The view when it started: after a success, focus waits for the new one (the form is
   * started again with it, and a dismissed request leaves the list). */
  from: NotebookView
}

function FolderSettings({ view }: { view: NotebookView }) {
  const queryClient = useQueryClient()
  const switchLabel = useId()
  const switchDescription = useId()
  const failedTitle = useId()
  const [announcement, setAnnouncement] = useState<string>()
  const pendingFocus = useRef<FocusTarget>(undefined)
  const field = useRef<HTMLInputElement>(null)
  const automatic = useRef<HTMLButtonElement>(null)
  const dismissButtons = useRef(new Map<string, HTMLButtonElement>())
  const setView = (next: NotebookView) => {
    queryClient.setQueryData(notebookQuery.queryKey, next)
  }
  const save = api.useMutation('put', '/v1/notebook', {
    onSuccess: (next) => {
      const switched = next.folder !== view.folder
      setView(next)
      // Another folder: nothing the library read from the last one may show again.
      if (switched) {
        queryClient.removeQueries({ predicate: (query) => isLibraryQuery(query.queryKey) })
      }
    },
  })
  const dismiss = api.useMutation('delete', '/v1/notebook/requests/{request_id}', {
    onSuccess: (next) => {
      setView(next)
      setAnnouncement('Dismissed.')
    },
    onError: (error) => {
      // Dismissed elsewhere already: show what the api has now.
      if (error instanceof ApiError && error.status === 404) {
        void queryClient.invalidateQueries({ queryKey: notebookQuery.queryKey })
      }
    },
  })

  const savedFolder = view.folder_source === 'saved' ? view.folder : null
  const busy = save.isPending
  // Only the api refusing the folder (422) is the folder's fault; anything else is said apart.
  const folderRefused = save.error instanceof ApiError && save.error.status === 422
  const saveFailed = save.isError && !folderRefused ? errorMessage(save.error) : undefined

  useEffect(() => {
    const target = pendingFocus.current
    if (!target || save.isPending || dismiss.isPending) return
    const succeeded = target.on === 'dismissed' ? dismiss.isSuccess : save.isSuccess
    if (succeeded && view === target.from) return
    pendingFocus.current = undefined
    if (target.on === 'field') field.current?.focus()
    else if (target.on === 'switch') automatic.current?.focus()
    else {
      const buttons = view.failed_requests
        .map((failed) => dismissButtons.current.get(failed.id))
        .filter((button) => button !== undefined)
      const next = buttons[Math.min(target.index, buttons.length - 1)]
      if (next) next.focus()
      else field.current?.focus()
    }
  })

  const saveFolder = (folder: string | null) => {
    setAnnouncement(undefined)
    pendingFocus.current = { on: 'field', from: view }
    save.mutate({ body: { folder, auto_material: view.auto_material } })
  }

  return (
    <>
      {/* Started again whenever the saved folder changes, so it shows it as the api saved it
          (`~` expanded, slashes tidied); a refused folder stays as typed. */}
      <FolderForm
        key={savedFolder ?? ''}
        view={view}
        busy={busy}
        error={folderRefused ? errorMessage(save.error) : undefined}
        inputRef={field}
        onSave={saveFolder}
      />

      <div className="flex items-start justify-between gap-4">
        <div className="flex min-w-0 flex-col gap-1">
          <span id={switchLabel} className="text-sm font-medium">
            Automatic material
          </span>
          <p id={switchDescription} className="text-muted-foreground text-xs">
            Also create exercises when a mistake keeps coming back, and a guide for each new goal.
            Off: only what you ask for.
          </p>
        </div>
        <Switch
          ref={automatic}
          checked={view.auto_material}
          disabled={busy}
          aria-labelledby={switchLabel}
          aria-describedby={switchDescription}
          onCheckedChange={(on) => {
            setAnnouncement(undefined)
            pendingFocus.current = { on: 'switch', from: view }
            save.mutate({ body: { folder: savedFolder, auto_material: on } })
          }}
        />
      </div>
      {saveFailed && (
        <p role="alert" className="text-destructive text-xs font-medium wrap-anywhere">
          {saveFailed}
        </p>
      )}

      <p className="text-muted-foreground text-sm">
        Conversations and notes are saved in this folder as plain text, not encrypted like your
        settings.
      </p>

      <Status view={view} announcement={announcement} />

      {view.last_error && (
        <Alert variant="destructive">
          <XCircle />
          <AlertTitle>The note-taker could not finish</AlertTitle>
          <AlertDescription className="min-w-0 wrap-anywhere">
            <p>{view.last_error}</p>
            <p>Check the Notes and Material tasks under Language model.</p>
          </AlertDescription>
        </Alert>
      )}

      {view.failed_requests.length > 0 && (
        <div className="flex flex-col gap-2">
          <h4 id={failedTitle} className="text-sm font-medium">
            Requests that failed
          </h4>
          <ul aria-labelledby={failedTitle} className="divide-y border-y">
            {view.failed_requests.map((failed, index) => (
              <li key={failed.id} className="flex flex-col gap-2 py-3 sm:flex-row sm:items-center">
                <div className="flex min-w-0 flex-1 flex-col gap-1">
                  <span className="wrap-anywhere">{`“${failed.text}”`}</span>
                  <span className="text-muted-foreground text-xs wrap-anywhere">
                    {failed.error}
                  </span>
                </div>
                <Button
                  ref={(button) => {
                    if (button) dismissButtons.current.set(failed.id, button)
                    else dismissButtons.current.delete(failed.id)
                  }}
                  type="button"
                  variant="ghost"
                  size="sm"
                  aria-label={`Dismiss “${failed.text}”`}
                  disabled={dismiss.isPending}
                  onClick={() => {
                    setAnnouncement(undefined)
                    pendingFocus.current = { on: 'dismissed', index, from: view }
                    dismiss.mutate({ params: { path: { request_id: failed.id } } })
                  }}
                >
                  Dismiss
                </Button>
              </li>
            ))}
          </ul>
          {dismiss.isError && (
            <p role="alert" className="text-destructive text-xs font-medium">
              {errorMessage(dismiss.error)}
            </p>
          )}
        </div>
      )}

      {view.state_rebuilt && (
        <p className="text-muted-foreground text-xs">
          The agent&apos;s records in .tutor/ were rebuilt: files already in the folder now count as
          yours.
        </p>
      )}
    </>
  )
}

function FolderForm({
  view,
  busy,
  error,
  inputRef,
  onSave,
}: {
  view: NotebookView
  busy: boolean
  error: string | undefined
  inputRef: RefObject<HTMLInputElement | null>
  onSave: (folder: string | null) => void
}) {
  const [draft, setDraft] = useState(view.folder_source === 'saved' ? view.folder : '')

  return (
    <form
      noValidate
      className="flex flex-col gap-3"
      onSubmit={(event) => {
        event.preventDefault()
        onSave(draft.trim() || null)
      }}
    >
      <Field
        label="Folder"
        hint="Where conversations, notes and study material are saved, on the machine that runs the api."
        error={error}
      >
        {(control) => (
          <div className="flex gap-2">
            <Input
              {...control}
              ref={inputRef}
              value={draft}
              onChange={(event) => {
                setDraft(event.target.value)
              }}
              placeholder={view.folder_source === 'environment' ? view.folder : undefined}
              autoComplete="off"
              spellCheck={false}
              className="font-mono"
            />
            {/* Fills the field; saving stays the learner's choice. The phone's own api keeps the
                notes in the app's private folder: there is nothing to browse there. */}
            {!onThisPhone() && (
              <FolderBrowserDialog
                start={draft}
                onPick={(path) => {
                  setDraft(path)
                  inputRef.current?.focus()
                }}
              />
            )}
          </div>
        )}
      </Field>
      <div className="flex flex-col-reverse gap-3 sm:flex-row sm:justify-end">
        {view.folder_source === 'saved' && (
          <Button
            type="button"
            variant="ghost"
            disabled={busy}
            onClick={() => {
              onSave(null)
            }}
          >
            Use default
          </Button>
        )}
        <Button type="submit" disabled={busy}>
          {busy ? <Loader2 className="animate-spin" /> : <Save />}
          Save
        </Button>
      </div>
    </form>
  )
}

function Status({ view, announcement }: { view: NotebookView; announcement: string | undefined }) {
  const parts = [
    view.pending_notes > 0 &&
      `${waiting(view.pending_notes, 'conversation', 'conversations')} waiting for notes.`,
    view.pending_requests > 0 &&
      `${waiting(view.pending_requests, 'request', 'requests')} waiting.`,
    announcement,
  ].filter(Boolean)
  return (
    <p role="status" className="text-muted-foreground min-h-5 text-sm">
      {parts.join(' ')}
    </p>
  )
}
