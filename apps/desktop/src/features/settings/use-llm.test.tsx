import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, renderHook, waitFor } from '@testing-library/react'
import type { ReactNode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import type { LocalBackend } from '@/lib/local-backend'
import { setLocalBackend } from '@/lib/platform'
import {
  ANTHROPIC_AT_WORK,
  ENVIRONMENT,
  ENVIRONMENT_PROVIDER,
  LLAMA_AT_HOME,
  fakeApi,
  savedSettings,
  type FakeApi,
} from '@/test/fake-api'
import {
  PHONE_ON_ANOTHER_SERVER,
  READY,
  THIS_PHONE,
  asPhone,
  fakeTauri,
  resetTauri,
} from '@/test/fake-tauri'

import { useLlmSettings, useSetLlmSettings, type LlmSettings, type TaskView } from './use-llm'

/**
 * `useLlmSettings` and `useSetLlmSettings` side by side, as a screen uses them, with the fake api
 * behind `fetch` and a query client of their own.
 */
function llmSettings(api: FakeApi = fakeApi()) {
  vi.stubGlobal('fetch', api.fetch)
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  })
  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
  )
  const hook = renderHook(() => ({ settings: useLlmSettings(), set: useSetLlmSettings() }), {
    wrapper,
  })
  /** The settings as the screens see them, once loaded. */
  const loaded = async () => {
    await waitFor(() => {
      expect(hook.result.current.settings.data).toBeDefined()
    })
    return hook.result.current.settings.data
  }
  return { ...hook, api, loaded }
}

/** `task` as the phone shows it: no longer on the environment's provider, nothing else changed. */
const unassigned = (task: TaskView): TaskView => ({ ...task, provider_id: null, model: null })

/** The api's view: the environment's provider runs the conversation and Notes. */
function onTheEnvironment(): LlmSettings {
  return savedSettings([ANTHROPIC_AT_WORK, LLAMA_AT_HOME], {
    conversation: ['environment', 'gemma-3-4b-it-q4'],
    corrections: ['llama-home', 'qwen3:8b'],
    notes: ['environment', 'gemma-3-4b-it-q4'],
  })
}

describe('useLlmSettings on this phone', () => {
  afterEach(resetTauri)

  it("drops the environment's provider: nothing listens at its address on a phone", async () => {
    asPhone(THIS_PHONE)
    const { loaded } = llmSettings()

    const [conversation, ...following] = ENVIRONMENT.tasks
    expect(await loaded()).toEqual({
      source: 'environment',
      providers: [],
      tasks: [unassigned(conversation as TaskView), ...following],
    })
  })

  it('unassigns only the tasks it ran, and keeps the other providers and tasks as they are', async () => {
    asPhone(THIS_PHONE)
    const api = fakeApi()
    api.settings = onTheEnvironment()
    const { loaded } = llmSettings(api)

    const [conversation, corrections, notes, material] = onTheEnvironment().tasks
    expect(await loaded()).toEqual({
      source: 'saved',
      providers: [ANTHROPIC_AT_WORK, LLAMA_AT_HOME],
      tasks: [
        unassigned(conversation as TaskView),
        corrections,
        unassigned(notes as TaskView),
        material,
      ],
    })
  })

  it('a conversation on a provider of its own is left as it is', async () => {
    asPhone(THIS_PHONE)
    const api = fakeApi()
    api.settings = savedSettings([ANTHROPIC_AT_WORK], {
      conversation: ['anthropic-work', 'claude-opus-5-5'],
    })
    const { loaded } = llmSettings(api)

    const settings = await loaded()
    expect(settings?.providers).toEqual([ANTHROPIC_AT_WORK])
    expect(settings?.tasks).toEqual(api.settings.tasks)
  })

  it("still drops it once a change's answer replaces the cached settings", async () => {
    asPhone(THIS_PHONE)
    const { result, loaded } = llmSettings()
    await loaded()

    // What a change answers (adding a provider, a reset): the whole view, the environment's
    // provider included.
    act(() => {
      result.current.set(onTheEnvironment())
    })

    const [conversation, corrections, notes, material] = onTheEnvironment().tasks
    await waitFor(() => {
      expect(result.current.settings.data).toEqual({
        source: 'saved',
        providers: [ANTHROPIC_AT_WORK, LLAMA_AT_HOME],
        tasks: [
          unassigned(conversation as TaskView),
          corrections,
          unassigned(notes as TaskView),
          material,
        ],
      })
    })
  })
})

describe("useLlmSettings elsewhere: the server's environment provider is real", () => {
  afterEach(resetTauri)

  const desktop = (backend: LocalBackend) => {
    setLocalBackend(backend)
    fakeTauri(backend)
  }

  it.each<[string, () => void]>([
    ['the phone on another server', () => asPhone(PHONE_ON_ANOTHER_SERVER)],
    [
      'the all-in-one desktop app',
      () => {
        desktop(READY)
      },
    ],
    ['the browser and the client app', () => undefined],
  ])('%s: the settings are the api view, as they are', async (_where, arrange) => {
    arrange()
    const api = fakeApi()
    api.settings = onTheEnvironment()
    const { result, loaded } = llmSettings(api)

    expect(await loaded()).toEqual(onTheEnvironment())
    expect((await loaded())?.providers).toContainEqual(ENVIRONMENT_PROVIDER)

    act(() => {
      result.current.set(structuredClone(ENVIRONMENT))
    })
    await waitFor(() => {
      expect(result.current.settings.data).toEqual(ENVIRONMENT)
    })
  })
})
