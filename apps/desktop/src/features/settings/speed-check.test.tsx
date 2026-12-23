import { act, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest'

import { openMicrophone } from '@/lib/audio/permission'
import {
  ANTHROPIC_AT_WORK,
  SPEECH_CHECK,
  fakeApi,
  onDeviceSpeech,
  savedSettings,
  type FakeApi,
} from '@/test/fake-api'
import { FakeMicrophone } from '@/test/fake-audio'
import {
  PHONE_LOG_DIR,
  PHONE_ON_ANOTHER_SERVER,
  PHONE_TOKEN,
  THIS_PHONE,
  asPhone,
  deferred,
  resetTauri,
  settle,
} from '@/test/fake-tauri'
import { renderApp } from '@/test/render-app'
import { setVisibility } from '@/test/visibility'

vi.mock('@/lib/audio/web-audio-source', async () => {
  const { FakeMicrophone: Microphone } = await import('@/test/fake-audio')
  return { createWebAudioSource: () => new Microphone() }
})

/** What the phone app says of the phone (`phone_info`). */
const PHONE_INFO = { model: 'Poco X7 Pro', android: '15', ram_mb: 12_288, app_version: '0.3.0' }

/** The five sentences, as the learner reads them (Task 8 Step 3). */
const GOED = 'Yesterday I goed to the park with my sister.'
const DONT = 'She don’t like coffee in the morning.'

/** The phone's api with the learner's key saved, as the speed check finds it. */
function phoneApi() {
  const api = onDeviceSpeech(fakeApi())
  api.settings = savedSettings([ANTHROPIC_AT_WORK], {
    conversation: ['anthropic-work', 'claude-opus-5-5'],
  })
  return api
}

/** Settings on this phone, scrolled to the speed check. */
async function openSpeedCheck(api: FakeApi = phoneApi()) {
  const tauri = asPhone(THIS_PHONE, { phone_info: () => PHONE_INFO })
  const view = renderApp('/settings', api)
  const section = await screen.findByRole('region', { name: 'Speed check' })
  return { ...view, tauri, section: within(section) }
}

async function runCheck(view: Awaited<ReturnType<typeof openSpeedCheck>>) {
  await view.user.click(view.section.getByRole('button', { name: 'Check the speed' }))
  await view.section.findByText('Voice, loading')
}

/** What Copy put on the clipboard (user-event's own clipboard). */
async function copied(view: Awaited<ReturnType<typeof openSpeedCheck>>) {
  await view.user.click(view.section.getByRole('button', { name: /copy the result/i }))
  await view.section.findByRole('button', { name: /copied/i })
  return navigator.clipboard.readText()
}

beforeEach(() => {
  FakeMicrophone.reset()
})

afterEach(resetTauri)

describe('The speed check on this phone', () => {
  it('shows what the phone measured, from its own api, with the phone it ran on', async () => {
    const view = await openSpeedCheck()

    await runCheck(view)

    expect(view.api.calls('POST /v1/speech/check')).toBe(1)
    const shown = view.section
    for (const [name, value] of [
      ['Voice, loading', '1.8 s'],
      ['Voice, first sound', '0.7 s'],
      ['Voice, time per second spoken', '0.42 s'],
      ['Recognition, loading', '1.0 s'],
      ['Recognition of 5.2 s', '1.3 s'],
      ['Memory', '412 MB'],
    ]) {
      const term = shown.getByText(name ?? '')
      expect(term.nextElementSibling).toHaveTextContent(value ?? '')
    }
    expect(shown.getByText(new RegExp(SPEECH_CHECK.heard.replace('.', '\\.')))).toBeInTheDocument()
    // The spec: it shows, and copies, the device model, Android version, RAM and app version.
    expect(shown.getByText(/Poco X7 Pro/)).toBeInTheDocument()
    expect(shown.getByText(/Android 15/)).toBeInTheDocument()
    expect(shown.getByText(/12288 MB of memory/)).toBeInTheDocument()
    expect(shown.getByText(/0\.3\.0/)).toBeInTheDocument()
  })

  it('says when the system does not tell the memory', async () => {
    const api = phoneApi()
    api.speechCheck = { ...SPEECH_CHECK, resident_mb: null }
    const view = await openSpeedCheck(api)

    await runCheck(view)

    expect(view.section.getByText('Memory').nextElementSibling).toHaveTextContent('unknown')
  })

  it('while it runs, says so, and a second check cannot start', async () => {
    const answer = deferred<Response>()
    const view = await openSpeedCheckWith(phoneApi(), (request) =>
      new URL(request.url).pathname === '/v1/speech/check' ? answer.promise : undefined,
    )

    await view.user.click(view.section.getByRole('button', { name: 'Check the speed' }))

    const running = await view.section.findByRole('button', { name: /checking/i })
    expect(running).toBeDisabled()
    await view.user.click(running)
    expect(view.api.calls('POST /v1/speech/check')).toBe(1)
    answer.resolve(Response.json(SPEECH_CHECK))
    expect(await view.section.findByText('Voice, loading')).toBeInTheDocument()
    expect(view.section.getByRole('button', { name: 'Check the speed' })).toBeEnabled()
  })

  it.each([
    [409, 'End the conversation first, then check the speed.'],
    [409, 'The speed check is already running.'],
    [502, 'The voice could not be loaded: model_q8f16.onnx is missing.'],
  ])('a %i says why, in words the learner can act on', async (status, detail) => {
    const view = await openSpeedCheckWith(phoneApi(), (request) =>
      new URL(request.url).pathname === '/v1/speech/check'
        ? Promise.resolve(Response.json({ detail }, { status }))
        : undefined,
    )

    await view.user.click(view.section.getByRole('button', { name: 'Check the speed' }))

    expect(await view.section.findByRole('alert')).toHaveTextContent(detail)
    expect(view.section.queryByText('Voice, loading')).not.toBeInTheDocument()
    expect(view.section.getByRole('button', { name: 'Check the speed' })).toBeEnabled()
  })
})

/** [`openSpeedCheck`] with `answer` standing in for the api where it gives a response. */
async function openSpeedCheckWith(
  api: FakeApi,
  answer: (request: Request) => Promise<Response> | undefined,
) {
  const view = await openSpeedCheck(api)
  vi.stubGlobal('fetch', (request: Request) => {
    const given = answer(request)
    if (given) {
      api.requests.push(`${request.method} ${new URL(request.url).pathname}`)
      return given
    }
    return api.fetch(request)
  })
  return view
}

describe('The speed check’s result, copied', () => {
  it('holds every value, and no token, address or key', async () => {
    const view = await openSpeedCheck()
    await runCheck(view)

    const text = await copied(view)

    for (const value of [
      PHONE_INFO.model,
      `Android ${PHONE_INFO.android}`,
      String(PHONE_INFO.ram_mb),
      PHONE_INFO.app_version,
      '1.8 s',
      '0.7 s',
      '0.42',
      '1.0 s',
      '5.2 s',
      '1.3 s',
      '412 MB',
      SPEECH_CHECK.heard,
    ]) {
      expect(text).toContain(value)
    }
    for (const secret of [
      PHONE_TOKEN,
      '127.0.0.1',
      '43123',
      'http',
      PHONE_LOG_DIR,
      ANTHROPIC_AT_WORK.api_key_hint ?? '…a1b2',
      'a1b2',
      'sk-',
    ]) {
      expect(text).not.toContain(secret)
    }
    // Before any sentence is read, nothing of them.
    expect(text).not.toContain(GOED)
  })

  it('a clipboard that refuses gives a box with the same text, selected to copy by hand', async () => {
    const view = await openSpeedCheck()
    await runCheck(view)
    const writeText = vi
      .spyOn(navigator.clipboard, 'writeText')
      .mockRejectedValue(new DOMException('Denied', 'NotAllowedError'))

    await view.user.click(view.section.getByRole('button', { name: /copy the result/i }))

    const box = await view.section.findByRole('textbox', { name: 'The result, to copy by hand' })
    expect(writeText).toHaveBeenCalledTimes(1)
    expect(box).toHaveAttribute('readonly')
    const text = (box as HTMLTextAreaElement).value
    expect(text).toContain(PHONE_INFO.model)
    expect(text).toContain('412 MB')
    expect(text).not.toContain(PHONE_TOKEN)
    await view.user.click(box)
    const textarea = box as HTMLTextAreaElement
    expect([textarea.selectionStart, textarea.selectionEnd]).toEqual([0, text.length])
  })
})

/** The learner reads sentence `name` aloud, `frames` frames of 20 ms, and stops. */
async function read(
  view: Awaited<ReturnType<typeof openSpeedCheck>>,
  sentence: string,
  frames = 50,
) {
  await view.user.click(view.section.getByRole('button', { name: `Read: ${sentence}` }))
  const microphone = FakeMicrophone.current
  if (!microphone) throw new Error('no microphone')
  await waitFor(() => {
    expect(microphone.recording).toBe(true)
  })
  microphone.speak(frames)
  await view.user.click(view.section.getByRole('button', { name: `Stop reading: ${sentence}` }))
  await act(settle)
}

describe('Read these 5 sentences', () => {
  it('sends what was recorded as raw PCM16, and shows what was heard and whether the mistake was kept', async () => {
    const api = phoneApi()
    api.heard = [GOED, 'She doesn’t like coffee in the morning.']
    const view = await openSpeedCheck(api)
    await runCheck(view)

    await read(view, GOED, 50)
    await read(view, DONT, 30)

    expect(api.recordings.map((recording) => recording.type)).toEqual([
      'application/octet-stream',
      'application/octet-stream',
    ])
    // 20 ms frames of 16 kHz PCM16: 640 bytes each, nothing added (no WAV header).
    expect(api.recordings.map((recording) => recording.bytes.length)).toEqual([50 * 640, 30 * 640])
    expect(view.section.getByText(`Mistake kept: ${GOED}`)).toBeInTheDocument()
    expect(
      view.section.getByText('Mistake lost: She doesn’t like coffee in the morning.'),
    ).toBeInTheDocument()

    const text = await copied(view)
    expect(text).toContain(`Read: ${GOED}`)
    expect(text).toContain(`Heard (kept): ${GOED}`)
    expect(text).toContain(`Read: ${DONT}`)
    expect(text).toContain('Heard (lost): She doesn’t like coffee in the morning.')
    // Only what the learner read.
    expect(text).not.toContain('He have two brothers')
  })

  it('a recording stops and is sent by itself at 30 s', async () => {
    const api = phoneApi()
    api.heard = [GOED]
    const view = await openSpeedCheck(api)
    await runCheck(view)
    await view.user.click(view.section.getByRole('button', { name: `Read: ${GOED}` }))
    const microphone = FakeMicrophone.current
    if (!microphone) throw new Error('no microphone')
    await waitFor(() => {
      expect(microphone.recording).toBe(true)
    })

    // 1499 frames of 20 ms: still recording, nothing sent.
    microphone.speak(1_499)
    await act(settle)
    expect(microphone.recording).toBe(true)
    expect(api.recordings).toHaveLength(0)
    // The 1500th: 30 s, sent with no Stop pressed.
    microphone.speak(1)
    await act(settle)

    expect(microphone.recording).toBe(false)
    expect(api.recordings.map((recording) => recording.bytes.length)).toEqual([30 * 16_000 * 2])
    expect(view.section.getByText(`Mistake kept: ${GOED}`)).toBeInTheDocument()
    expect(
      view.section.queryByRole('button', { name: `Stop reading: ${GOED}` }),
    ).not.toBeInTheDocument()
    // A frame late from the microphone sends nothing more.
    microphone.speak(5)
    await act(settle)
    expect(api.recordings).toHaveLength(1)
  })

  it('nothing heard shows as nothing, and a refused recording says why', async () => {
    const api = fakeApi({
      heard: () => Response.json({ detail: 'Nothing was recorded.' }, { status: 400 }),
    })
    onDeviceSpeech(api)
    api.settings = phoneApi().settings
    const view = await openSpeedCheck(api)
    await runCheck(view)

    await read(view, GOED, 1)

    expect(await view.section.findByRole('alert')).toHaveTextContent('Nothing was recorded.')
    const text = await copied(view)
    expect(text).not.toContain(`Read: ${GOED}`)
  })

  it('an empty transcript reads as nothing heard, the mistake lost', async () => {
    const api = phoneApi()
    api.heard = ['']
    const view = await openSpeedCheck(api)
    await runCheck(view)

    await read(view, GOED)

    expect(view.section.getByText('Mistake lost: (nothing)')).toBeInTheDocument()
  })
})

/**
 * Android's microphone prompt, up until the test answers it: the recording's microphone waits for
 * it, as `getUserMedia` does on the phone.
 */
function microphonePromptUp() {
  const asking = deferred<MediaStream>()
  Object.defineProperty(navigator, 'mediaDevices', {
    configurable: true,
    value: { getUserMedia: () => asking.promise },
  })
  onTestFinished(() => {
    Reflect.deleteProperty(navigator, 'mediaDevices')
  })
  const opening = openMicrophone()
  FakeMicrophone.opening = opening
  return {
    allow: async () => {
      asking.resolve({ getTracks: () => [] } as unknown as MediaStream)
      await act(settle)
    },
  }
}

const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms))

/** The learner starts reading `sentence`; the microphone that records it. */
async function startReading(view: Awaited<ReturnType<typeof openSpeedCheck>>, sentence: string) {
  await view.user.click(view.section.getByRole('button', { name: `Read: ${sentence}` }))
  const microphone = FakeMicrophone.current
  if (!microphone) throw new Error('no microphone')
  return microphone
}

describe('Leaving the app while reading a sentence', () => {
  it('stops the recording at once and sends nothing; back, the sentence reads again', async () => {
    const api = phoneApi()
    api.heard = [GOED]
    const view = await openSpeedCheck(api)
    await runCheck(view)
    const microphone = await startReading(view, GOED)
    await waitFor(() => {
      expect(microphone.recording).toBe(true)
    })
    microphone.speak(50)

    setVisibility('hidden')

    expect(microphone.recording).toBe(false)
    await act(settle)
    // Frames late from the microphone send nothing either.
    microphone.speak(5)
    await act(settle)
    expect(api.calls('POST /v1/speech/heard')).toBe(0)
    expect(api.recordings).toEqual([])

    setVisibility('visible')
    await act(settle)
    expect(view.section.getByRole('button', { name: `Read: ${GOED}` })).toBeEnabled()
    expect(
      view.section.queryByRole('button', { name: `Stop reading: ${GOED}` }),
    ).not.toBeInTheDocument()
    expect(view.section.queryByRole('alert')).not.toBeInTheDocument()
    expect(api.recordings).toEqual([])

    // Read again: only the new recording is sent.
    await read(view, GOED, 30)
    expect(api.recordings.map((recording) => recording.bytes.length)).toEqual([30 * 640])
    expect(view.section.getByText(`Mistake kept: ${GOED}`)).toBeInTheDocument()
  })

  it('Android’s microphone prompt hiding the app is not leaving: once allowed, reading goes on', async () => {
    const api = phoneApi()
    api.heard = [GOED]
    const view = await openSpeedCheck(api)
    await runCheck(view)
    const prompt = microphonePromptUp()
    const microphone = await startReading(view, GOED)

    setVisibility('hidden')
    await prompt.allow()
    setVisibility('visible')
    await waitFor(() => {
      expect(microphone.recording).toBe(true)
    })
    // Past the second the app has to come back.
    await act(() => wait(1_200))

    expect(microphone.recording).toBe(true)
    microphone.speak(40)
    await view.user.click(view.section.getByRole('button', { name: `Stop reading: ${GOED}` }))
    await act(settle)
    expect(api.recordings.map((recording) => recording.bytes.length)).toEqual([40 * 640])
  })

  it('still hidden 1 s after the prompt is answered: the learner left, and nothing is sent', async () => {
    const api = phoneApi()
    api.heard = [GOED]
    const view = await openSpeedCheck(api)
    await runCheck(view)
    const prompt = microphonePromptUp()
    const microphone = await startReading(view, GOED)
    setVisibility('hidden')

    await prompt.allow()
    await waitFor(() => {
      expect(microphone.recording).toBe(true)
    })
    microphone.speak(20)
    await act(() => wait(1_200))

    expect(microphone.recording).toBe(false)
    expect(api.calls('POST /v1/speech/heard')).toBe(0)
    setVisibility('visible')
    await act(settle)
    expect(view.section.getByRole('button', { name: `Read: ${GOED}` })).toBeEnabled()
    expect(api.recordings).toEqual([])
  })
})

describe('The speed check elsewhere', () => {
  it('is not offered with a server’s speech, on the phone or the desktop', async () => {
    asPhone(PHONE_ON_ANOTHER_SERVER, { phone_info: () => PHONE_INFO })
    const api = fakeApi()
    renderApp('/settings', api)

    await screen.findByRole('radiogroup', { name: 'Speech recognition model' })
    await act(settle)

    expect(screen.queryByRole('region', { name: 'Speed check' })).not.toBeInTheDocument()
    expect(api.calls('POST /v1/speech/check')).toBe(0)
  })
})
