import { useQuery, useQueryClient } from '@tanstack/react-query'

import { api, type Schemas } from '@/lib/api/client'

export type Preset = Schemas['ProviderInfo']
export type ProviderKind = Schemas['ProviderKind']
export type LlmSettings = Schemas['LlmSettingsView']
export type RegisteredProvider = Schemas['RegisteredProviderView']
export type TaskView = Schemas['TaskView']
export type LlmTask = Schemas['LlmTask']

/** The preset catalogue never changes while the api runs. */
export const presetsQuery = api.queryOptions('get', '/v1/llm/presets', undefined, {
  staleTime: Infinity,
})
export const settingsQuery = api.queryOptions('get', '/v1/llm/settings')

/**
 * A registered provider's models, asked with its saved key. Kept for a while per provider, so
 * several tasks picking it, or typing to filter, ask once.
 */
export function providerModelsQuery(providerId: string) {
  return api.queryOptions(
    'get',
    '/v1/llm/providers/{provider_id}/models',
    { params: { path: { provider_id: providerId } } },
    { staleTime: 5 * 60_000, retry: false },
  )
}

export function usePresets({ enabled = true } = {}) {
  return useQuery({ ...presetsQuery, enabled })
}

export function useLlmSettings({ enabled = true } = {}) {
  return useQuery({ ...settingsQuery, enabled })
}

/** Replace the cached settings with what a change returned (no refetch needed). */
export function useSetLlmSettings() {
  const queryClient = useQueryClient()
  return (settings: LlmSettings) => {
    queryClient.setQueryData(settingsQuery.queryKey, settings)
  }
}

const TASK_LABELS: Record<LlmTask, string> = {
  conversation: 'Conversation',
  corrections: 'Corrections',
  notes: 'Notes',
  material: 'Material',
}

/** A task's name as the screen shows it. */
export function taskLabel(task: LlmTask) {
  return TASK_LABELS[task]
}

/** The provider and model the conversation runs on (the Home card, the Practice header). */
export function conversationOf(settings: LlmSettings) {
  const task = settings.tasks.find((candidate) => candidate.task === 'conversation')
  const provider = settings.providers.find((candidate) => candidate.id === task?.provider_id)
  return { provider, model: task?.model ?? undefined }
}
