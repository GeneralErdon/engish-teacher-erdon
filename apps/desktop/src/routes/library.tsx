import { createFileRoute } from '@tanstack/react-router'

import { LibraryLayout } from '@/features/library/library-layout'

export const Route = createFileRoute('/library')({
  component: LibraryLayout,
})
