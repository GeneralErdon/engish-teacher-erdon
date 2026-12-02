import { api } from '@/lib/api/client'

/** How often Settings asks again while notes or requests are waiting for the note-taker. */
export const NOTEBOOK_POLL_MS = 5000

/**
 * The learning folder's settings and status (`GET /v1/notebook`). The note-taker works after
 * conversations, so the status changes on its own: it is read again whenever Settings opens,
 * and every few seconds while something is waiting.
 */
export const notebookQuery = {
  ...api.queryOptions('get', '/v1/notebook'),
  staleTime: 0,
  refetchOnMount: 'always' as const,
  refetchInterval: (query: {
    state: { data?: { pending_notes: number; pending_requests: number } | undefined }
  }) => {
    const view = query.state.data
    return view && (view.pending_notes > 0 || view.pending_requests > 0) ? NOTEBOOK_POLL_MS : false
  },
}
