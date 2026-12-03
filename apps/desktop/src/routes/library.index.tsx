import { createFileRoute } from '@tanstack/react-router'

import { ProgressPanel } from '@/features/library/progress-panel'

export const Route = createFileRoute('/library/')({
  component: ProgressPanel,
})
