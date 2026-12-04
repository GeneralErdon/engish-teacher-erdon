import { screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'

import { RECOGNITION_ITEM, VOICE_ITEM, chatItem } from '@/test/fake-api'
import { resetTauri } from '@/test/fake-tauri'
import {
  MESSAGES,
  THE_APP,
  WELCOME,
  alertWith,
  chatModel,
  done,
  downloading,
  findLocalOption,
  finished,
  firstRunApi,
  localOption,
  progressOf,
  renderLocal,
  running,
  startButton,
  textMatching,
  waiting,
  welcome,
} from '@/test/first-run'

import { FirstRun } from './first-run'
import { SetupGate } from './setup-gate'

afterEach(resetTauri)

const gate = () => (
  <SetupGate>
    <p>{THE_APP}</p>
  </SetupGate>
)

describe('FirstRun', () => {
  it('welcomes the learner with this computer, the chat model and the voice', async () => {
    renderLocal(<FirstRun />)

    expect(await welcome()).toBeInTheDocument()
    await findLocalOption()
    expect(screen.getByRole('region', { name: 'This computer' })).toHaveTextContent(
      'Intel(R) Graphics (LNL)',
    )
    expect(chatModel().getAllByRole('radio')).toHaveLength(2)
    // The voice is always local: the whisper.cpp model and Kokoro, 264 + 258 MB.
    expect(
      screen.getByText(
        textMatching(/Voice \(always on this computer\): Whisper \+ Kokoro · (0\.5 GB|522 MB)/),
      ),
    ).toBeInTheDocument()
    expect(startButton()).toBeEnabled()
  })

  it('downloads the recommended local model with progress, then opens the app', async () => {
    const { api, user } = renderLocal(gate())
    await welcome()
    await waitFor(() => {
      expect(localOption()).toBeChecked()
    })

    await user.click(startButton())

    await waitFor(() => {
      expect(api.sent.get('POST /v1/setup')).toEqual([{ chat: 'local', tier: 'medium' }])
    })
    // One row per model: the recognition model, Kokoro, then the chat tier.
    await waitFor(() => {
      expect(screen.getAllByRole('progressbar')).toHaveLength(3)
    })
    expect(progressOf(/Whisper small \(English, 8-bit\)/)).toBeInTheDocument()
    expect(progressOf(/Kokoro/)).toBeInTheDocument()
    expect(progressOf(/Gemma 3 4B \(medium\)/)).toBeInTheDocument()

    // The api moves on: Whisper is in, Kokoro is half-way.
    api.setup = running([
      done(RECOGNITION_ITEM),
      downloading(VOICE_ITEM, 129, 258),
      waiting(chatItem('medium')),
    ])

    await waitFor(() => {
      expect(progressOf(/Kokoro/)).toHaveAttribute('aria-valuenow', '50')
    })
    expect(screen.getByText(textMatching(/129 of 258 MB/))).toBeInTheDocument()
    // A finished item has no bytes in the api's view: its state says it is done.
    expect(progressOf(/Whisper small/)).toHaveAttribute('aria-valuenow', '100')
    expect(screen.queryByText(THE_APP)).not.toBeInTheDocument()

    // Everything is in, and the queue gave the conversation the local model.
    api.setup = finished([RECOGNITION_ITEM, VOICE_ITEM, chatItem('medium')])

    expect(await screen.findByText(THE_APP)).toBeInTheDocument()
    expect(screen.queryByRole('heading', { name: WELCOME })).not.toBeInTheDocument()
  })

  it('shows why a start was refused, and stays usable', async () => {
    const busy = Response.json({ detail: MESSAGES.busy }, { status: 409 })
    const { api, user } = renderLocal(<FirstRun />, { api: firstRunApi({ startSetup: busy }) })
    await welcome()
    await findLocalOption()

    await user.click(startButton())

    await waitFor(() => {
      expect(alertWith(MESSAGES.busy)).toBeInTheDocument()
    })
    expect(screen.queryAllByRole('progressbar')).toHaveLength(0)
    expect(localOption()).toBeChecked()
    expect(startButton()).toBeEnabled()
    expect(api.calls('POST /v1/setup')).toBe(1)
  })
})
