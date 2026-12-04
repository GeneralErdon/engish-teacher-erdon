import { isTauri } from '@tauri-apps/api/core'
import { act, screen, waitFor, within } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import type { Schemas } from '@/lib/api/client'
import type { LocalBackend } from '@/lib/local-backend'
import { setLocalBackend } from '@/lib/platform'
import { fakeApi, type FakeApi } from '@/test/fake-api'
import { ANOTHER_SERVER, READY, fakeTauri, resetTauri, settle } from '@/test/fake-tauri'
import { holding } from '@/test/panel'
import { renderApp } from '@/test/render-app'

// Only `isTauri` is faked: the local backend's commands go through the real `invoke`, to mockIPC.
vi.mock('@tauri-apps/api/core', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@tauri-apps/api/core')>()),
  isTauri: vi.fn(() => false),
}))

afterEach(resetTauri)

/** Bytes in a megabyte, as the download rows count them. */
const MB = 1_000_000

/** The tiers' labels, as `GET /v1/llm/local-models` lists them (`LOCAL_CHAT`). */
const SMALL = 'Gemma 3 1B (small)'
const MEDIUM = 'Gemma 3 4B (medium)'
const LARGE = 'Gemma 3 12B (large)'

/** `LocalModelsService.download`: any other download runs in the one models folder (409). */
const BUSY = 'Another model is downloading: wait for it, or cancel it first.'

/** `LocalModelsService.uninstall`: the conversation, and the tasks that follow it, use it (409). */
const IN_USE =
  'Gemma 3 4B (medium) is in use by conversation, corrections, notes, material: ' +
  'choose another model for them first.'

const EVERY_TASK: Schemas['LlmTask'][] = ['conversation', 'corrections', 'notes', 'material']

type LocalChatModel = Schemas['LocalChatModel']

const installed: Partial<LocalChatModel> = { state: 'installed' }

/** A download the files report bytes for. */
const downloading = (doneMb: number, totalMb: number): Partial<LocalChatModel> => ({
  state: 'downloading',
  done_bytes: doneMb * MB,
  total_bytes: totalMb * MB,
})

/** Change one tier of what `GET /v1/llm/local-models` answers. */
function setTier(api: FakeApi, key: string, change: Partial<LocalChatModel>) {
  api.localModels = {
    ...api.localModels,
    models: api.localModels.models.map((model) =>
      model.key === key ? { ...model, ...change } : model,
    ),
  }
}

/**
 * Settings in the app whose local backend main.tsx read as `backend`: the all-in-one app on this
 * computer (`READY`), on another server (`ANOTHER_SERVER`), or the client app (`null`).
 */
function renderSettings(api: FakeApi, backend: LocalBackend | null = READY) {
  vi.mocked(isTauri).mockReturnValue(true)
  setLocalBackend(backend)
  fakeTauri(backend)
  return renderApp('/settings', api)
}

/** Settings → Language model. */
function languageModel() {
  const heading = screen.getByRole('heading', { name: 'Language model' })
  const card = heading.closest('[data-slot="card"]')
  if (!(card instanceof HTMLElement)) throw new Error('no card')
  return card
}

/** The "Local models" list, once the api has listed the tiers. */
async function findLocalModels() {
  await screen.findByRole('heading', { name: 'Language model' })
  return within(languageModel()).findByRole('list', { name: 'Local models' })
}

/** The list's own rows (not those of a list nested in a row). */
function rowsOf(list: HTMLElement) {
  return within(list)
    .getAllByRole('listitem')
    .filter((item) => item.parentElement?.closest('ul, ol, [role="list"]') === list)
}

/** The row of the tier labelled `label`. */
function row(label: string) {
  const list = within(languageModel()).getByRole('list', { name: 'Local models' })
  const found = rowsOf(list).find((item) => item.textContent.includes(label))
  if (!found) throw new Error(`no row for ${label}`)
  return found
}

const button = (label: string, name: string) => within(row(label)).getByRole('button', { name })
const noButton = (label: string, name: string) => within(row(label)).queryByRole('button', { name })

/** The alert in Settings → Language model that says `text`. */
function alertSaying(text: string) {
  const found = within(languageModel())
    .queryAllByRole('alert')
    .find((alert) => alert.textContent.includes(text))
  if (!found) throw new Error(`no alert says: ${text}`)
  return found
}

/** The same, once it shows. */
function findAlertSaying(text: string) {
  return waitFor(() => alertSaying(text))
}

describe('Local models', () => {
  it('lists the three tiers, each with its label, tier and size', async () => {
    renderSettings(fakeApi())

    const list = await findLocalModels()

    expect(rowsOf(list)).toHaveLength(3)
    expect(row(SMALL)).toHaveTextContent('Small')
    expect(row(SMALL)).toHaveTextContent('769 MB')
    expect(row(MEDIUM)).toHaveTextContent('Medium')
    expect(row(MEDIUM)).toHaveTextContent('2374 MB')
    expect(row(LARGE)).toHaveTextContent('Large')
    expect(row(LARGE)).toHaveTextContent('6962 MB')
  })

  it('shows each state with its action: installed, downloading, or neither', async () => {
    const api = fakeApi()
    setTier(api, 'chat-small', installed)
    setTier(api, 'chat-medium', downloading(120, 2374))
    renderSettings(api)
    await findLocalModels()

    expect(row(SMALL)).toHaveTextContent('Installed')
    expect(button(SMALL, 'Uninstall')).toBeEnabled()
    expect(noButton(SMALL, 'Download')).not.toBeInTheDocument()
    expect(within(row(SMALL)).queryByRole('progressbar')).not.toBeInTheDocument()

    expect(row(MEDIUM)).toHaveTextContent('Downloading 120 of 2374 MB')
    const progress = within(row(MEDIUM)).getByRole('progressbar', { name: /Gemma 3 4B \(medium\)/ })
    // 120 of 2374 MB is 5 %.
    expect(progress).toHaveAttribute('aria-valuenow', '5')
    expect(button(MEDIUM, 'Cancel')).toBeEnabled()
    expect(noButton(MEDIUM, 'Download')).not.toBeInTheDocument()
    expect(noButton(MEDIUM, 'Uninstall')).not.toBeInTheDocument()

    expect(row(LARGE)).not.toHaveTextContent(/Installed|Downloading/)
    expect(button(LARGE, 'Download')).toBeEnabled()
    expect(noButton(LARGE, 'Uninstall')).not.toBeInTheDocument()
    expect(within(row(LARGE)).queryByRole('progressbar')).not.toBeInTheDocument()
  })

  it('downloads a tier: Download posts, and the row turns to its download', async () => {
    const api = fakeApi()
    const { user } = renderSettings(api)
    await findLocalModels()

    await user.click(button(MEDIUM, 'Download'))

    await waitFor(() => {
      expect(button(MEDIUM, 'Cancel')).toBeInTheDocument()
    })
    expect(api.calls('POST /v1/llm/local-models/chat-medium/download')).toBe(1)
    expect(
      api.requests.filter((request) => request.startsWith('POST /v1/llm/local-models')),
    ).toEqual(['POST /v1/llm/local-models/chat-medium/download'])
  })

  it('cancels a download: Cancel deletes the download, and the tier can be downloaded again', async () => {
    const api = fakeApi()
    setTier(api, 'chat-medium', downloading(120, 2374))
    const { user } = renderSettings(api)
    await findLocalModels()

    await user.click(button(MEDIUM, 'Cancel'))

    await waitFor(() => {
      expect(button(MEDIUM, 'Download')).toBeInTheDocument()
    })
    expect(api.calls('DELETE /v1/llm/local-models/chat-medium/download')).toBe(1)
    expect(api.calls('DELETE /v1/llm/local-models/chat-medium')).toBe(0)
    expect(row(MEDIUM)).not.toHaveTextContent('Downloading')
  })

  it('uninstalls a tier: Uninstall deletes it, and it can be downloaded again', async () => {
    const api = fakeApi()
    setTier(api, 'chat-small', installed)
    const { user } = renderSettings(api)
    await findLocalModels()

    await user.click(button(SMALL, 'Uninstall'))

    await waitFor(() => {
      expect(button(SMALL, 'Download')).toBeInTheDocument()
    })
    expect(api.calls('DELETE /v1/llm/local-models/chat-small')).toBe(1)
    expect(row(SMALL)).not.toHaveTextContent('Installed')
  })

  it('says why a tier in use cannot be uninstalled, and keeps it', async () => {
    const api = fakeApi()
    setTier(api, 'chat-medium', { ...installed, in_use_by: EVERY_TASK })
    const { user } = renderSettings(api)
    await findLocalModels()

    await user.click(button(MEDIUM, 'Uninstall'))

    expect(await findAlertSaying(IN_USE)).toBeVisible()
    expect(api.calls('DELETE /v1/llm/local-models/chat-medium')).toBe(1)
    expect(row(MEDIUM)).toHaveTextContent('Installed')
  })

  it('says why a download cannot start while another model downloads', async () => {
    const api = fakeApi()
    // Settings → Voice downloads a recognition model through the same models folder.
    api.speechModels.models = api.speechModels.models.map((model) =>
      model.key === 'whisper-tiny-en'
        ? {
            ...model,
            state: 'downloading',
            download: { done_bytes: 10 * MB, total_bytes: 75 * MB },
          }
        : model,
    )
    const { user } = renderSettings(api)
    await findLocalModels()

    await user.click(button(LARGE, 'Download'))

    expect(await findAlertSaying(BUSY)).toBeVisible()
    expect(api.calls('POST /v1/llm/local-models/chat-large/download')).toBe(1)
    expect(button(LARGE, 'Download')).toBeInTheDocument()
    expect(row(LARGE)).not.toHaveTextContent('Downloading')
  })

  it('asks for the list every second while a tier downloads, and stops once it ended', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const api = fakeApi()
      setTier(api, 'chat-medium', downloading(120, 2374))
      renderSettings(api)
      await findLocalModels()
      const reads = () => api.calls('GET /v1/llm/local-models')

      // Each second brings a read, and the row follows the bytes.
      let before = reads()
      setTier(api, 'chat-medium', downloading(1200, 2374))
      await act(() => vi.advanceTimersByTimeAsync(1000))
      expect(reads()).toBeGreaterThan(before)
      before = reads()
      await act(() => vi.advanceTimersByTimeAsync(1000))
      expect(reads()).toBeGreaterThan(before)
      await waitFor(() => {
        expect(row(MEDIUM)).toHaveTextContent('Downloading 1200 of 2374 MB')
      })

      // The download ended: the next read says so, and nothing is asked any more.
      setTier(api, 'chat-medium', { ...installed, done_bytes: null, total_bytes: null })
      await act(() => vi.advanceTimersByTimeAsync(1000))
      await waitFor(() => {
        expect(row(MEDIUM)).toHaveTextContent('Installed')
      })
      const after = reads()
      await act(() => vi.advanceTimersByTimeAsync(5000))
      expect(reads()).toBe(after)
    } finally {
      vi.useRealTimers()
    }
  })

  it('does not ask again while nothing downloads', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const api = fakeApi()
      setTier(api, 'chat-small', installed)
      renderSettings(api)
      await findLocalModels()
      const reads = api.calls('GET /v1/llm/local-models')

      await act(() => vi.advanceTimersByTimeAsync(5000))

      expect(api.calls('GET /v1/llm/local-models')).toBe(reads)
    } finally {
      vi.useRealTimers()
    }
  })

  it.each([
    ['the client app, with no local backend', null],
    ['the all-in-one app on another server', ANOTHER_SERVER],
  ])('is absent in %s, which never asks for the local models', async (_, backend) => {
    const api = fakeApi()
    renderSettings(api, backend)

    // The language model settings have loaded.
    await screen.findByRole('button', { name: /Reset to defaults/ })
    await act(settle)

    expect(screen.queryByRole('list', { name: 'Local models' })).not.toBeInTheDocument()
    expect(api.calls('GET /v1/llm/local-models')).toBe(0)
  })
})

/** The large tier's file, as `HfModelFiles` names it in its messages. */
const LARGE_FILE = 'ggml-org/gemma-3-12b-it-GGUF/gemma-3-12b-it-Q4_K_M.gguf'

/** `HfModelFiles._run_worker`: the disk filled up midway, with resume (507, Review Focus 4). */
const DISK_FULL =
  `Not enough disk space to finish ${LARGE_FILE}: free some space, then try again to ` +
  'continue it.'

/** `HfModelFiles._check_space`: the up-front check, in the background download (507). */
const NO_SPACE = `Not enough disk space to download ${LARGE_FILE}: it needs 7659 MB and 2048 MB are free.`

describe('Local models: audit', () => {
  it("says why the last download failed (the api's last_error), until another one starts", async () => {
    // `LocalModelsService` keeps the failure in `last_error`; the tier is available again.
    const api = fakeApi()
    api.localModels.last_error = DISK_FULL
    const { user } = renderSettings(api)
    await findLocalModels()

    expect(await findAlertSaying(DISK_FULL)).toBeVisible()
    expect(button(LARGE, 'Download')).toBeEnabled()

    // Download again: the api clears the failure (and resumes the partial file).
    await user.click(button(LARGE, 'Download'))

    await waitFor(() => {
      expect(button(LARGE, 'Cancel')).toBeInTheDocument()
    })
    expect(within(languageModel()).queryByText(DISK_FULL)).not.toBeInTheDocument()
  })

  it('says why a download stopped while the list is open', async () => {
    // The POST answers 202 at once; the download fails in the background (here the up-front
    // space check), and only the next read of the list says so.
    const api = fakeApi()
    const { user } = renderSettings(api)
    await findLocalModels()
    await user.click(button(LARGE, 'Download'))
    await waitFor(() => {
      expect(button(LARGE, 'Cancel')).toBeInTheDocument()
    })

    api.localModels = { ...api.localModels, last_error: NO_SPACE }
    setTier(api, 'chat-large', { state: 'available', done_bytes: null, total_bytes: null })

    // The next poll (every second while it downloaded) brings the failure, in the same answer.
    await waitFor(() => {
      expect(button(LARGE, 'Download')).toBeInTheDocument()
    })
    expect(alertSaying(NO_SPACE)).toBeVisible()
  })

  it('says why the tier the conversation runs on cannot be uninstalled, then clears it', async () => {
    const api = fakeApi()
    setTier(api, 'chat-medium', { ...installed, in_use_by: ['conversation'] })
    const { user } = renderSettings(api)
    await findLocalModels()

    await user.click(button(MEDIUM, 'Uninstall'))

    expect(
      await findAlertSaying(
        'Gemma 3 4B (medium) is in use by conversation: choose another model for it first.',
      ),
    ).toBeVisible()
    expect(row(MEDIUM)).toHaveTextContent('Installed')

    // The next action starts afresh: the old refusal goes.
    await user.click(button(SMALL, 'Download'))

    await waitFor(() => {
      expect(button(SMALL, 'Cancel')).toBeInTheDocument()
    })
    expect(within(languageModel()).queryByText(/is in use by/)).not.toBeInTheDocument()
  })

  it('says why the list could not be loaded, and the rest of the section still works', async () => {
    const api = fakeApi({
      localModels: () =>
        Response.json({ detail: 'The models folder cannot be read.' }, { status: 500 }),
    })
    renderSettings(api)
    await screen.findByRole('heading', { name: 'Language model' })

    expect(await findAlertSaying('The models folder cannot be read.')).toBeVisible()
    expect(
      within(languageModel()).queryByRole('list', { name: 'Local models' }),
    ).not.toBeInTheDocument()
    // The providers and the tasks still show.
    expect(within(languageModel()).getAllByText('OpenAI-compatible (environment)')[0]).toBeVisible()
    expect(
      within(languageModel()).getByRole('combobox', { name: 'Conversation provider' }),
    ).toBeEnabled()
  })

  it('posts one download for a double click, with no refusal to show', async () => {
    const api = fakeApi()
    const { user } = renderSettings(api)
    await findLocalModels()

    await user.dblClick(button(MEDIUM, 'Download'))

    await waitFor(() => {
      expect(button(MEDIUM, 'Cancel')).toBeInTheDocument()
    })
    expect(api.calls('POST /v1/llm/local-models/chat-medium/download')).toBe(1)
    expect(within(languageModel()).queryByRole('alert')).not.toBeInTheDocument()
  })

  it('takes no other action while one is on its way', async () => {
    const api = fakeApi()
    setTier(api, 'chat-small', installed)
    const posts = holding(api, 'POST /v1/llm/local-models/chat-medium/download')
    const { user } = renderSettings(api)
    await findLocalModels()

    await user.click(button(MEDIUM, 'Download'))
    await waitFor(() => {
      expect(posts.arrived).toHaveLength(1)
    })
    await waitFor(() => {
      expect(button(LARGE, 'Download')).toBeDisabled()
    })
    expect(button(SMALL, 'Uninstall')).toBeDisabled()
    await user.click(button(LARGE, 'Download'))
    await user.click(button(SMALL, 'Uninstall'))

    posts.release()
    await waitFor(() => {
      expect(button(MEDIUM, 'Cancel')).toBeInTheDocument()
    })
    expect(api.requests.filter((request) => !request.startsWith('GET '))).toEqual([
      'POST /v1/llm/local-models/chat-medium/download',
    ])
  })

  it('takes a Cancel that reaches a finished download in its stride', async () => {
    // The download ends on the api while the row still shows Cancel (the next poll has not
    // answered): the api has nothing to stop and answers 204, and the row turns Installed.
    const api = fakeApi()
    setTier(api, 'chat-medium', downloading(2300, 2374))
    const { user } = renderSettings(api)
    await findLocalModels()
    const reads = holding(api, 'GET /v1/llm/local-models')
    setTier(api, 'chat-medium', { ...installed, done_bytes: null, total_bytes: null })

    await user.click(button(MEDIUM, 'Cancel'))
    await waitFor(() => {
      expect(api.calls('DELETE /v1/llm/local-models/chat-medium/download')).toBe(1)
    })
    reads.release()

    await waitFor(() => {
      expect(row(MEDIUM)).toHaveTextContent('Installed')
    })
    expect(button(MEDIUM, 'Uninstall')).toBeEnabled()
    expect(within(languageModel()).queryByRole('alert')).not.toBeInTheDocument()
  })

  it.each([
    ['the client app, with no local backend', null],
    ['the all-in-one app on another server', ANOTHER_SERVER],
  ])('in %s, Settings asks for neither the local models nor the engines', async (_, backend) => {
    const api = fakeApi()
    renderSettings(api, backend)
    await screen.findByRole('button', { name: /Reset to defaults/ })
    await screen.findByRole('heading', { name: 'Backend' })
    await act(settle)

    expect(api.calls('GET /v1/llm/local-models')).toBe(0)
    expect(api.calls('GET /v1/system')).toBe(0)
    expect(api.requests.filter((request) => request.includes('/v1/llm/local-models'))).toEqual([])
  })
})
