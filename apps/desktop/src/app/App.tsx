import { QueryClientProvider, type QueryClient } from '@tanstack/react-query'
import { RouterProvider } from '@tanstack/react-router'
import { LazyMotion, MotionConfig } from 'motion/react'
import { useState } from 'react'

import { SetupGate } from '@/features/setup/setup-gate'

import { LocalBackendGate } from './local-backend-gate'
import { createAppQueryClient } from './query-client'
import { createAppRouter } from './router'

const loadMotionFeatures = () => import('./motion-features').then((module) => module.default)

export interface AppProps {
  /** Tests inject their own (memory history, fresh cache). */
  queryClient?: QueryClient
  router?: ReturnType<typeof createAppRouter>
}

export function App(props: AppProps) {
  const [queryClient] = useState(() => props.queryClient ?? createAppQueryClient())
  const [router] = useState(() => props.router ?? createAppRouter(queryClient))
  // The first run's models are in: the learner lands in Practice (spec: "done: into Practice").
  const [openPractice] = useState(() => () => void router.navigate({ to: '/practice' }))

  return (
    <QueryClientProvider client={queryClient}>
      {/* `strict`: only the lightweight `m.*` components may be used. `reducedMotion`: honour
          the OS setting, keeping opacity fades but dropping movement. */}
      <LazyMotion features={loadMotionFeatures} strict>
        <MotionConfig reducedMotion="user">
          {/* The all-in-one app: the router (and its api calls) wait for the api it runs, then
              for its first run's models. */}
          <LocalBackendGate>
            <SetupGate onFirstRunDone={openPractice}>
              <RouterProvider router={router} />
            </SetupGate>
          </LocalBackendGate>
        </MotionConfig>
      </LazyMotion>
    </QueryClientProvider>
  )
}
