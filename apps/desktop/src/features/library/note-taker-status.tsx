import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { Loader2 } from 'lucide-react'

import { notebookQuery } from '@/features/settings/use-notebook'

const count = (n: number, one: string, many: string) => `${String(n)} ${n === 1 ? one : many}`

/** "2 notes and 1 request", leaving out a part that is zero. */
function working(notes: number, requests: number): string {
  const parts = [
    notes > 0 ? count(notes, 'note', 'notes') : null,
    requests > 0 ? count(requests, 'request', 'requests') : null,
  ].filter((part): part is string => part !== null)
  return parts.join(' and ')
}

/**
 * What the note-taker is doing (`GET /v1/notebook`): the notes and requests it is working on,
 * and requests that failed (Settings lists them). Nothing when it is idle.
 */
export function NoteTakerStatus() {
  const notebook = useQuery(notebookQuery)
  const view = notebook.data
  if (!view) return null
  const busy = working(view.pending_notes, view.pending_requests)
  const failed = view.failed_requests.length
  if (!busy && failed === 0) return null
  return (
    <div className="flex flex-col gap-1 text-sm">
      {busy && (
        <p className="text-muted-foreground flex items-center gap-2">
          <Loader2 aria-hidden="true" className="size-4 animate-spin motion-reduce:animate-none" />
          The note-taker is working on {busy}
        </p>
      )}
      {failed > 0 && (
        <p className="text-destructive">
          {count(failed, 'request', 'requests')} failed:{' '}
          <Link to="/settings" className="underline underline-offset-4">
            see Settings
          </Link>
        </p>
      )}
    </div>
  )
}
