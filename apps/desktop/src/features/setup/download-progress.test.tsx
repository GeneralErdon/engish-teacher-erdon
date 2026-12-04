import { screen, waitFor } from '@testing-library/react'
import type { UserEvent } from '@testing-library/user-event'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { RECOGNITION_ITEM, VOICE_ITEM, chatItem, pending, type FakeApi } from '@/test/fake-api'
import { resetTauri } from '@/test/fake-tauri'
import {
  MESSAGES,
  OFFLINE,
  addAnthropic,
  alertWith,
  done,
  downloading,
  failed,
  findLocalOption,
  firstRunApi,
  localOption,
  progressOf,
  renderLocal,
  running,
  startButton,
  stopped,
  testModel,
  textMatching,
  waiting,
  welcome,
} from '@/test/first-run'

import { FirstRun } from './first-run'

afterEach(resetTauri)

const LOCAL_MEDIUM = { chat: 'local', tier: 'medium' }

const chatModelGroup = () => screen.queryByRole('radiogroup', { name: 'Chat model' })
const cancelButton = () => screen.getByRole('button', { name: 'Cancel' })
const tryAgainButton = () => screen.getByRole('button', { name: 'Try again' })

/** The first-run screen, Start pressed on the recommended local model, its rows showing. */
async function started(api = firstRunApi()) {
  const view = renderLocal(<FirstRun />, { api })
  await welcome()
  await findLocalOption()
  await waitFor(() => {
    expect(localOption()).toBeChecked()
  })
  await view.user.click(startButton())
  await waitFor(() => {
    expect(screen.getAllByRole('progressbar')).toHaveLength(3)
  })
  return view
}

/** Whisper is in and Kokoro half-way (120 of 240 MB), then Kokoro fails with `error`. */
async function kokoroStopsWith(api: FakeApi, error: string) {
  api.setup = running([
    done(RECOGNITION_ITEM),
    downloading(VOICE_ITEM, 120, 240),
    waiting(chatItem('medium')),
  ])
  await waitFor(() => {
    expect(progressOf(/Kokoro/)).toHaveAttribute('aria-valuenow', '50')
  })
  api.setup = stopped([done(RECOGNITION_ITEM), failed(VOICE_ITEM, error), chatItem('medium')])
}

/** Try again: the same choice again, and the api continues Kokoro from its partial file. */
async function tryAgainResumes(api: FakeApi, user: UserEvent) {
  await user.click(tryAgainButton())

  await waitFor(() => {
    expect(api.sent.get('POST /v1/setup')).toEqual([LOCAL_MEDIUM, LOCAL_MEDIUM])
  })
  // The api queues only what is missing; Kokoro picks up where it stopped.
  api.setup = running([downloading(VOICE_ITEM, 180, 240), waiting(chatItem('medium'))])
  await waitFor(() => {
    expect(progressOf(/Kokoro/)).toHaveAttribute('aria-valuenow', '75')
  })
  expect(screen.getByText(textMatching(/180 of 240 MB/))).toBeInTheDocument()
}

describe('DownloadProgress', () => {
  it('shows a row per model with its progress, and no choice, while the queue runs', async () => {
    // A queue the api was already running (the page reloaded on the same api).
    const api = firstRunApi()
    api.setup = running([
      downloading(RECOGNITION_ITEM, 132, 264),
      waiting(VOICE_ITEM),
      waiting(chatItem('medium')),
    ])
    renderLocal(<FirstRun />, { api })
    await welcome()

    await waitFor(() => {
      expect(screen.getAllByRole('progressbar')).toHaveLength(3)
    })
    const whisper = progressOf(/Whisper small \(English, 8-bit\)/)
    expect(whisper).toHaveAttribute('aria-valuenow', '50')
    expect(screen.getByText(textMatching(/132 of 264 MB/))).toBeInTheDocument()
    expect(progressOf(/Kokoro/)).toBeInTheDocument()
    expect(progressOf(/Gemma 3 4B \(medium\)/)).toBeInTheDocument()
    expect(chatModelGroup()).not.toBeInTheDocument()
    expect(cancelButton()).toBeEnabled()
  })

  it('cancels: DELETE /v1/setup, the choice comes back, and Start begins again', async () => {
    const { api, user } = await started()
    api.setup = running([
      downloading(RECOGNITION_ITEM, 132, 264),
      waiting(VOICE_ITEM),
      waiting(chatItem('medium')),
    ])
    await waitFor(() => {
      expect(progressOf(/Whisper small/)).toHaveAttribute('aria-valuenow', '50')
    })
    expect(chatModelGroup()).not.toBeInTheDocument()

    await user.click(cancelButton())

    await waitFor(() => {
      expect(chatModelGroup()).toBeInTheDocument()
    })
    expect(api.calls('DELETE /v1/setup')).toBe(1)
    expect(api.setup.running).toBe(false)
    expect(localOption()).toBeChecked()
    expect(startButton()).toBeEnabled()

    await user.click(startButton())

    await waitFor(() => {
      expect(api.sent.get('POST /v1/setup')).toEqual([LOCAL_MEDIUM, LOCAL_MEDIUM])
    })
  })

  it('shows a failed item with its error; Try again posts the same choice and resumes', async () => {
    const { api, user } = await started()

    await kokoroStopsWith(api, MESSAGES.failed)

    await waitFor(() => {
      expect(alertWith(MESSAGES.failed)).toBeInTheDocument()
    })
    expect(screen.queryByText(textMatching(OFFLINE))).not.toBeInTheDocument()
    await tryAgainResumes(api, user)
    expect(screen.queryByText(textMatching(/Connection reset by peer/))).not.toBeInTheDocument()
  })

  it('offline: says the internet is needed once, and Try again starts over', async () => {
    vi.spyOn(navigator, 'onLine', 'get').mockReturnValue(false)
    const { api, user } = await started()

    // The very first request to Hugging Face failed: nothing was downloaded.
    api.setup = stopped([
      failed(RECOGNITION_ITEM, MESSAGES.offline),
      VOICE_ITEM,
      chatItem('medium'),
    ])

    expect(await screen.findByText(textMatching(OFFLINE))).toBeInTheDocument()
    expect(tryAgainButton()).toBeEnabled()

    await user.click(tryAgainButton())

    await waitFor(() => {
      expect(api.sent.get('POST /v1/setup')).toEqual([LOCAL_MEDIUM, LOCAL_MEDIUM])
    })
  })
})

describe('DownloadProgress: not enough disk space (Review Focus 4)', () => {
  it('the disk fills up midway: the message, the free disk now, and Try again resumes', async () => {
    const { api, user } = await started()

    // The up-front check passed with 120 GB free; then something else filled the disk.
    api.system = { ...api.system, disk_free_mb: 100 }
    await kokoroStopsWith(api, MESSAGES.diskFull)

    await waitFor(() => {
      expect(alertWith(MESSAGES.diskFull)).toBeInTheDocument()
    })
    // The free disk as it is now, not as it was when the screen opened.
    await waitFor(() => {
      expect(document.body).toHaveTextContent(/\b(0\.1 GB|100 MB)\b/)
    })
    expect(screen.queryByText(textMatching(OFFLINE))).not.toBeInTheDocument()

    // Space freed: Try again continues Kokoro from its partial file.
    api.system = { ...api.system, disk_free_mb: 51200 }
    await tryAgainResumes(api, user)
  })

  it('the models do not fit before any download (507): the message, and the screen stays usable', async () => {
    const noSpace = Response.json({ detail: MESSAGES.noSpace }, { status: 507 })
    const api = firstRunApi({ startSetup: noSpace })
    api.system = { ...api.system, disk_free_mb: 2048 }
    const { user } = renderLocal(<FirstRun />, { api })
    await welcome()
    await waitFor(() => {
      expect(localOption()).toBeChecked()
    })

    await user.click(startButton())

    await waitFor(() => {
      expect(alertWith(MESSAGES.noSpace)).toBeInTheDocument()
    })
    // 2048 MiB free: the free disk shows with the message.
    expect(document.body).toHaveTextContent(/\b2(\.0)? GB\b/)
    expect(screen.queryAllByRole('progressbar')).toHaveLength(0)
    expect(localOption()).toBeChecked()
    expect(startButton()).toBeEnabled()
  })
})

describe('DownloadProgress: the details', () => {
  it('a download that has not got its size yet says it is starting', async () => {
    const api = firstRunApi()
    api.setup = running([
      { ...RECOGNITION_ITEM, state: 'downloading', done_bytes: 0, total_bytes: null },
      waiting(VOICE_ITEM),
    ])
    renderLocal(<FirstRun />, { api })
    await welcome()

    await waitFor(() => {
      expect(progressOf(/Whisper small/)).toHaveAttribute('aria-valuenow', '0')
    })
    expect(screen.getByText(textMatching('Starting…'))).toBeInTheDocument()
  })

  it("shows the error under the failed model's own row", async () => {
    const { api } = await started()

    await kokoroStopsWith(api, MESSAGES.failed)

    await waitFor(() => {
      expect(alertWith(MESSAGES.failed)).toBeInTheDocument()
    })
    const row = alertWith(MESSAGES.failed).closest('li')
    expect(row).toHaveTextContent('Kokoro')
    expect(row).not.toHaveTextContent('Whisper')
  })

  it('says why Cancel did not work, and keeps the downloads and Cancel', async () => {
    const stuck = 'The download could not be stopped.'
    const api = firstRunApi({
      cancelSetup: Response.json({ detail: stuck }, { status: 500 }),
    })
    const { user } = await started(api)

    await user.click(cancelButton())

    await waitFor(() => {
      expect(alertWith(stuck)).toBeInTheDocument()
    })
    expect(screen.getAllByRole('progressbar')).toHaveLength(3)
    expect(cancelButton()).toBeEnabled()
    expect(chatModelGroup()).not.toBeInTheDocument()
  })

  it('sends one start for a double click on Start', async () => {
    const { api, user } = renderLocal(<FirstRun />, {
      api: firstRunApi({ startSetup: pending }),
    })
    await welcome()
    await waitFor(() => {
      expect(localOption()).toBeChecked()
    })

    await user.dblClick(startButton())

    await waitFor(() => {
      expect(api.calls('POST /v1/setup')).toBe(1)
    })
    expect(startButton()).toBeDisabled()
  })

  it('a failure while online, before anything downloaded, is not called offline', async () => {
    // Hugging Face unreachable, but the computer has a network: the error itself says why.
    const { api } = await started()

    api.setup = stopped([
      failed(RECOGNITION_ITEM, MESSAGES.offline),
      VOICE_ITEM,
      chatItem('medium'),
    ])

    await waitFor(() => {
      expect(alertWith(MESSAGES.offline)).toBeInTheDocument()
    })
    expect(screen.queryByText(textMatching(OFFLINE))).not.toBeInTheDocument()
    expect(tryAgainButton()).toBeEnabled()
  })

  it('after a failure the learner may choose an API instead; Try again starts that', async () => {
    const { api, user } = await started()
    await kokoroStopsWith(api, MESSAGES.diskFull)
    await waitFor(() => {
      expect(alertWith(MESSAGES.diskFull)).toBeInTheDocument()
    })

    await addAnthropic(user)
    expect(tryAgainButton()).toBeDisabled()
    await testModel(user)

    await waitFor(() => {
      expect(tryAgainButton()).toBeEnabled()
    })
    await user.click(tryAgainButton())
    await waitFor(() => {
      expect(api.sent.get('POST /v1/setup')).toEqual([LOCAL_MEDIUM, { chat: 'api' }])
    })
  })
})

describe('FirstRun: what it cannot read', () => {
  it('still offers this computer when the local models cannot be listed', async () => {
    const api = firstRunApi({
      localModels: Response.json({ detail: 'Not Found' }, { status: 404 }),
    })
    const { user } = renderLocal(<FirstRun />, { api })
    await welcome()

    const local = await findLocalOption()
    await waitFor(() => {
      expect(local).toBeChecked()
    })
    expect(local).toHaveAccessibleName(/^On this computer: .*medium/)
    await user.click(startButton())
    await waitFor(() => {
      expect(api.sent.get('POST /v1/setup')).toEqual([LOCAL_MEDIUM])
    })
  })

  it('says so when this computer cannot be read, instead of waiting forever', async () => {
    // `GET /v1/system` failing (a 500, a timeout) leaves no recommendation: the learner must not
    // be left on "looking…" with Start disabled and no word of why (spec: never on a spinner).
    const api = firstRunApi({
      system: () => new Response('Internal Server Error', { status: 500 }),
    })
    renderLocal(<FirstRun />, { api })
    await welcome()

    expect(await screen.findByRole('alert')).toBeInTheDocument()
  })

  it('shows the voice as there when only the chat model is missing', async () => {
    const api = firstRunApi()
    api.setup = { ...api.setup, voice_ready: true, items: [] }
    renderLocal(<FirstRun />, { api })
    await welcome()
    await findLocalOption()

    expect(
      screen.getByText(
        textMatching(/Voice \(always on this computer\): Whisper \+ Kokoro · ready/),
      ),
    ).toBeInTheDocument()
  })
})

describe('DownloadProgress: not enough disk space, the free disk now', () => {
  it('a refused start shows the free disk as it is now, not as the screen opened', async () => {
    const api = firstRunApi({
      startSetup: Response.json({ detail: MESSAGES.noSpace }, { status: 507 }),
    })
    const { user } = renderLocal(<FirstRun />, { api })
    await welcome()
    await waitFor(() => {
      expect(localOption()).toBeChecked()
    })
    expect(document.body).toHaveTextContent(/\b120 GB free disk/)

    // Something else filled the disk while the screen was open.
    api.system = { ...api.system, disk_free_mb: 2048 }
    await user.click(startButton())

    await waitFor(() => {
      expect(alertWith(MESSAGES.noSpace)).toBeInTheDocument()
    })
    await waitFor(() => {
      expect(document.body).toHaveTextContent(/\b2 GB free disk/)
    })
  })
})
