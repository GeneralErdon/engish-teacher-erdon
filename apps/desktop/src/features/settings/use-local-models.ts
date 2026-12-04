import { useQuery, useQueryClient } from '@tanstack/react-query'

import { api, type Schemas } from '@/lib/api/client'

export type LocalChatModel = Schemas['LocalChatModel']

/** While a tier downloads, the list is asked for every second. */
const DOWNLOAD_POLL_MS = 1000

/** `GET /v1/llm/local-models`: the chat tiers "This computer" runs (all-in-one app only). */
export const localModelsQuery = api.queryOptions('get', '/v1/llm/local-models')

/** The tiers, asked again every second while one downloads. */
export function useLocalModels() {
  return useQuery({
    ...localModelsQuery,
    refetchInterval: ({ state }) =>
      state.data?.models.some((model) => model.state === 'downloading') ? DOWNLOAD_POLL_MS : false,
  })
}

/** Download, cancel and uninstall a tier; each reads the list again once the api answered. */
export function useLocalModelActions() {
  const queryClient = useQueryClient()
  const options = {
    onSuccess: () => void queryClient.invalidateQueries({ queryKey: localModelsQuery.queryKey }),
  }
  return {
    download: api.useMutation('post', '/v1/llm/local-models/{key}/download', options),
    cancel: api.useMutation('delete', '/v1/llm/local-models/{key}/download', options),
    uninstall: api.useMutation('delete', '/v1/llm/local-models/{key}', options),
  }
}
