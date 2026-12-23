import { useQuery, useQueryClient } from '@tanstack/react-query'

import { api, type Schemas } from '@/lib/api/client'
import { onThisPhone } from '@/lib/platform'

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

/**
 * The settings without the api's environment provider (`VT_LLM_*`): a phone has no environment to
 * set it in, and nothing listens at its default address. The tasks it ran are left unassigned.
 */
function withoutEnvironment(settings: LlmSettings): LlmSettings {
  const dropped = new Set(
    settings.providers.filter((provider) => provider.from_environment).map(({ id }) => id),
  )
  return {
    ...settings,
    providers: settings.providers.filter(({ id }) => !dropped.has(id)),
    tasks: settings.tasks.map((task) =>
      task.provider_id && dropped.has(task.provider_id)
        ? { ...task, provider_id: null, model: null }
        : task,
    ),
  }
}

/** The settings as the screens show them; the cache keeps the api's own view. */
export function useLlmSettings({ enabled = true } = {}) {
  return useQuery({
    ...settingsQuery,
    enabled,
    ...(onThisPhone() && { select: withoutEnvironment }),
  })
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

/** What the conversation runs on (Home, Practice); no provider until one is chosen on a phone. */
export function conversationOf(settings: LlmSettings) {
  const task = settings.tasks.find((candidate) => candidate.task === 'conversation')
  const provider = settings.providers.find((candidate) => candidate.id === task?.provider_id)
  return { provider, model: task?.model ?? undefined }
}
