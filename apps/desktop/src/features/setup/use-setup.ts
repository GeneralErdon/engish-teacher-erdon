import { useQueryClient } from '@tanstack/react-query'

import { api, type Schemas } from '@/lib/api/client'

export type SetupState = Schemas['SetupState']
export type SetupItem = Schemas['SetupItem']
export type SetupChoice = Schemas['SetupChoice']
export type SystemReport = Schemas['SystemReport']

/** While the first-run downloads run, their progress is asked for every second. */
const POLL_MS = 1000

/** `GET /v1/setup`: what the first run still needs, and its downloads (all-in-one app only). */
export const setupQuery = api.queryOptions('get', '/v1/setup', undefined, {
  refetchInterval: ({ state }) => (state.data?.running ? POLL_MS : false),
})

/** `GET /v1/system`: this computer's GPUs, memory and free disk, and the chat recommendation. */
export const systemQuery = api.queryOptions('get', '/v1/system')

/** `GET /v1/llm/local-models`: the chat tiers "This computer" can run, with label and size. */
export const localModelsQuery = api.queryOptions('get', '/v1/llm/local-models')

/** `POST /v1/setup`: start (or resume) the downloads; the queue's state replaces the cached one. */
export function useStartSetup() {
  const queryClient = useQueryClient()
  return api.useMutation('post', '/v1/setup', {
    onSuccess: (state) => {
      queryClient.setQueryData(setupQuery.queryKey, state)
    },
  })
}

/** `DELETE /v1/setup`: the learner's Cancel. */
export function useCancelSetup() {
  const queryClient = useQueryClient()
  return api.useMutation('delete', '/v1/setup', {
    onSuccess: (state) => {
      queryClient.setQueryData(setupQuery.queryKey, state)
    },
  })
}

/** Memory and disk as the api reports them (MiB), for a person: "10 GB", "2.3 GB", "0.1 GB". */
export function gigabytes(mib: number): string {
  const gb = mib / 1024
  return `${String(Number(gb.toFixed(gb >= 10 ? 0 : 1)))} GB`
}
