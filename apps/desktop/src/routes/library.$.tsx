import { createFileRoute } from '@tanstack/react-router'

import { NotePage } from '@/features/library/note-page'

/** `?mode=edit` opens the note in editing mode; anything else, in reading mode. */
interface NoteSearch {
  mode?: 'edit' | undefined
}

export const Route = createFileRoute('/library/$')({
  // The router keeps the URL's own keys beside these: `mode` is always set, to drop any other.
  validateSearch: (search: Record<string, unknown>): NoteSearch => ({
    mode: search['mode'] === 'edit' ? 'edit' : undefined,
  }),
  component: NotePage,
})
