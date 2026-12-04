import { useQueryClient } from '@tanstack/react-query'
import { ListChecks, Loader2 } from 'lucide-react'
import { useRef } from 'react'

import { Button } from '@/components/ui/button'
import { api, type Schemas } from '@/lib/api/client'
import { errorMessage } from '@/lib/api/errors'

import { inOrder } from './note-writes'
import { fileQuery } from './use-library'

type LibraryFile = Schemas['LibraryFile']

/**
 * "Check answers (N)" on an exercise file: exact answers are graded at once, the rest by the
 * Notes model when it is free (the page reads the note again meanwhile). Says when it is
 * checking, or why it could not.
 */
export function CheckAnswers({ file }: { file: LibraryFile }) {
  const queryClient = useQueryClient()
  const button = useRef<HTMLButtonElement>(null)
  const statusLine = useRef<HTMLParagraphElement>(null)
  /** Pressed, and not answered yet (it may wait for an answer being saved). */
  const sending = useRef(false)
  const check = api.useMutation('post', '/v1/library/check', {
    onSuccess: async (view) => {
      await queryClient.cancelQueries({ queryKey: fileQuery(file.path).queryKey })
      // Nothing left to check: the button turns off, so focus moves to what it says now.
      if (view.checkable === 0 && document.activeElement === button.current) {
        statusLine.current?.focus()
      }
      queryClient.setQueryData(fileQuery(file.path).queryKey, view)
    },
  })
  const status = file.checking
    ? 'Checking…'
    : file.check_error
      ? `Could not check: ${file.check_error}`
      : ''

  return (
    <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
      <Button
        ref={button}
        variant="outline"
        disabled={file.checkable === 0}
        aria-disabled={check.isPending || undefined}
        onClick={() => {
          if (sending.current) return
          sending.current = true
          // After any answer still being saved (left as its field lost focus): it is checked too.
          void inOrder(file.path, () =>
            check.mutateAsync({ body: { path: file.path } }).catch(() => undefined),
          ).finally(() => {
            sending.current = false
          })
        }}
      >
        <ListChecks aria-hidden="true" />
        Check answers ({file.checkable})
      </Button>
      <p
        ref={statusLine}
        role="status"
        tabIndex={-1}
        className={
          file.checking
            ? 'text-muted-foreground flex items-center gap-1.5 text-sm'
            : 'text-destructive text-sm'
        }
      >
        {file.checking && (
          <Loader2 aria-hidden="true" className="size-4 animate-spin motion-reduce:animate-none" />
        )}
        {status}
      </p>
      {check.isError && (
        <p role="alert" className="text-destructive text-sm">
          {errorMessage(check.error)}
        </p>
      )}
    </div>
  )
}
