import { createFileRoute } from '@tanstack/react-router'

import { NotePage } from '@/features/library/note-page'

export const Route = createFileRoute('/library/$')({
  component: NotePage,
})
