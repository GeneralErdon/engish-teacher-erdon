import { QueryClientProvider } from '@tanstack/react-query'
import { render, screen, within } from '@testing-library/react'
import userEvent, { type UserEvent } from '@testing-library/user-event'
import type { ReactNode } from 'react'
import { vi } from 'vitest'

import { createAppQueryClient } from '@/app/query-client'
import type { Schemas } from '@/lib/api/client'
import type { LocalBackend } from '@/lib/local-backend'
import { setLocalBackend } from '@/lib/platform'

import { FIRST_RUN, fakeApi, type FakeApi } from './fake-api'
import { READY, fakeTauri } from './fake-tauri'
import { TEST_KEY } from './language-model'

type SetupItem = Schemas['SetupItem']
type SetupState = Schemas['SetupState']

/** Bytes in a megabyte, as the UI counts download progress (`speech-models.tsx`). */
export const MB = 1_000_000

/** What stands for the app behind the gate. */
export const THE_APP = 'The app'

/** The first-run screen's copy that the spec and the brief fix. */
export const WELCOME = 'Welcome to voice-tutor'
export const OFFLINE = 'voice-tutor needs the internet once, to download the models.'

/**
 * The api's own messages (`services/api/src`), as a failed item or a refused start carries
 * them. The Python names in the notes below, such as `HfModelFiles._size`, are the Python api's
 * at commit 6f457fd.
 */
export const MESSAGES = {
  /** `HfModelFiles._size`: Hugging Face could not be reached before any byte came. */
  offline:
    'Could not get the size of ggerganov/whisper.cpp/ggml-small.en-q8_0.bin from Hugging Face: ' +
    '[Errno -3] Temporary failure in name resolution',
  /** `HfModelFiles._run_worker`: the worker failed midway (502). */
  failed:
    'Downloading ggml-org/Kokoro-82M-GGUF failed: ConnectionResetError: [Errno 104] Connection ' +
    'reset by peer',
  /** `HfModelFiles._run_worker`: the disk filled up midway, with resume (507, Review Focus 4). */
  diskFull:
    'Not enough disk space to finish ggml-org/Kokoro-82M-GGUF: free some space, then try again ' +
    'to continue it.',
  /** `SetupService._check_space`: the up-front check of `POST /v1/setup` (507). */
  noSpace: 'Not enough disk space: the models need about 3186 MB and 2048 MB are free.',
  /** `SetupService.start`: another download runs (409). */
  busy: 'Another model is downloading: wait for it, or cancel it first.',
} as const

/** A fake api on a fresh install: the first run has the voice and the chat model to download. */
export function firstRunApi(overrides?: Parameters<typeof fakeApi>[0]): FakeApi {
  const api = fakeApi(overrides)
  api.setup = structuredClone(FIRST_RUN)
  return api
}

/**
 * `ui` in the all-in-one app whose local backend main.tsx read as `backend` (`null`: the client
 * app or a browser, with no local backend), against `api`, with retries off.
 */
export function renderLocal(
  ui: ReactNode,
  { api = firstRunApi(), backend = READY }: { api?: FakeApi; backend?: LocalBackend | null } = {},
) {
  vi.stubGlobal('fetch', api.fetch)
  setLocalBackend(backend)
  const tauri = fakeTauri(backend)
  const queryClient = createAppQueryClient()
  queryClient.setDefaultOptions({
    queries: { retry: false, staleTime: 30_000 },
    mutations: { retry: false },
  })
  const user = userEvent.setup()
  const view = render(<QueryClientProvider client={queryClient}>{ui}</QueryClientProvider>)
  return { ...view, api, tauri, queryClient, user }
}

// ------------------------------------------------------------ the queue, as GET /v1/setup lists it

/** Only the item downloading has bytes; the others show 0 and no total (`SetupService._view`). */
export const waiting = (item: SetupItem): SetupItem => ({ ...item, state: 'waiting' })
export const done = (item: SetupItem): SetupItem => ({ ...item, state: 'done' })
export const downloading = (item: SetupItem, doneMb: number, totalMb: number): SetupItem => ({
  ...item,
  state: 'downloading',
  done_bytes: doneMb * MB,
  total_bytes: totalMb * MB,
})
export const failed = (item: SetupItem, error: string): SetupItem => ({
  ...item,
  state: 'failed',
  error,
})

/** The queue runs. */
export const running = (items: SetupItem[]): SetupState => ({ ...FIRST_RUN, running: true, items })

/** The queue stopped on a failure: what waited is needed again (`_not_waiting`). */
export const stopped = (items: SetupItem[]): SetupState => ({
  ...FIRST_RUN,
  running: false,
  items,
})

/** Every model is there and the conversation has its provider: the app can open. */
export const finished = (items: SetupItem[]): SetupState => ({
  voice_ready: true,
  chat_ready: true,
  ready: true,
  running: false,
  items: items.map(done),
})

// ------------------------------------------------------------ the screen

/** The first-run screen, once it shows. */
export const welcome = () => screen.findByRole('heading', { name: WELCOME })

/** The chat choice: a radio group labelled "Chat model". */
export const chatModel = () => within(screen.getByRole('radiogroup', { name: 'Chat model' }))

/** "On this computer: <label> · <size>", with "(recommended)" or "may be slow on this computer". */
export const localOption = () => chatModel().getByRole('radio', { name: /^On this computer/ })

/** "An API", which opens the provider form inline. */
export const apiOption = () => chatModel().getByRole('radio', { name: /^An API/ })

/** The options, once `/v1/system` (the recommendation) has answered. */
export const findLocalOption = () => screen.findByRole('radio', { name: /^On this computer/ })

export const startButton = () => screen.getByRole('button', { name: 'Start' })

/** An item's progress row: a progressbar named after the item's label. */
export const progressOf = (label: RegExp) => screen.getByRole('progressbar', { name: label })

/**
 * Matches the innermost element whose text, across its children, matches `pattern` (a string: that
 * contains it). The text may span several elements ("<b>129</b> of 258 MB").
 */
export const textMatching = (pattern: RegExp | string) => {
  const matches = (element: Element) => {
    const text = element.textContent
    return typeof pattern === 'string' ? text.includes(pattern) : pattern.test(text)
  }
  return (_content: string, element: Element | null) =>
    element !== null && matches(element) && Array.from(element.children).every((c) => !matches(c))
}

/** The alert (`role="alert"`) whose text contains `text`. */
export const alertWith = (text: string) => {
  const found = screen.getAllByRole('alert').find((alert) => alert.textContent.includes(text))
  if (!found) throw new Error(`no alert says: ${text}`)
  return found
}

// ------------------------------------------------------------ the API path

/** The model the API path tests and gives the conversation. */
export const API_MODEL = 'claude-sonnet-4-5'

/** "An API", then the existing provider form: Anthropic with a key, saved (as `provider-1`). */
export async function addAnthropic(user: UserEvent) {
  await user.click(apiOption())
  const form = within(await screen.findByRole('form', { name: 'Add a provider' }))
  await user.click(form.getByRole('radio', { name: /^Anthropic(?!-)/ }))
  await user.type(form.getByLabelText(/^API key/), TEST_KEY)
  await user.click(form.getByRole('button', { name: 'Save' }))
}

/** The saved provider's model, typed, then its Test. */
export async function testModel(user: UserEvent, model = API_MODEL) {
  const field = await screen.findByRole('textbox', { name: /^Model/ })
  await user.clear(field)
  await user.type(field, model)
  await user.click(screen.getByRole('button', { name: /^Test/ }))
}
