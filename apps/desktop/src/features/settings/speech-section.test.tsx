import { screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import {
  KOKORO_VOICES,
  LOCAL_SPEECH_MODELS,
  LOCAL_SPEECH_SETTINGS,
  fakeApi,
  pending,
  type FakeApi,
} from '@/test/fake-api'
import { holding } from '@/test/panel'
import { renderApp } from '@/test/render-app'

const STT = 'Systran/faster-distil-whisper-small.en'
const TTS = 'speaches-ai/Kokoro-82M-v1.0-ONNX'
const download = (model: string) =>
  `SPEACHES_BASE_URL=http://localhost:8000 uvx speaches-cli model download ${model}`

function section() {
  const heading = screen.getByRole('heading', { name: 'Voice' })
  const card = heading.closest('[data-slot="card"]')
  if (!(card instanceof HTMLElement)) throw new Error('no card')
  return within(card)
}

/** The "One-time setup" alert: the engine choice below it shows start commands too. */
function setup() {
  const alert = section().getByText('One-time setup').closest('[data-slot="alert"]')
  if (!(alert instanceof HTMLElement)) throw new Error('no setup alert')
  return within(alert)
}

function notReady(api: FakeApi, part: 'recognition' | 'synthesis', reachable = true) {
  const detail = reachable ? null : 'Could not connect to http://localhost:8000/v1.'
  api.speech = {
    ...api.speech,
    [part]: { ...api.speech[part], reachable, model_ready: false, detail },
  }
}

describe('Voice settings', () => {
  it('says when both are ready, with the one server they share', async () => {
    renderApp('/settings')

    expect(await screen.findByText(STT)).toBeInTheDocument()
    expect(section().getByText(TTS)).toBeInTheDocument()
    expect(section().getAllByLabelText('Ready')).toHaveLength(2)
    expect(section().getAllByText('http://localhost:8000/v1')).toHaveLength(1)
    expect(section().queryByText('One-time setup')).not.toBeInTheDocument()
  })

  it('gives one command when Speaches is not running: it also downloads the models', async () => {
    const api = fakeApi()
    notReady(api, 'recognition', false)
    notReady(api, 'synthesis', false)
    renderApp('/settings', api)

    expect(await screen.findByText('One-time setup')).toBeInTheDocument()
    expect(section().getAllByText('Could not connect to http://localhost:8000/v1.')).toHaveLength(2)
    expect(setup().getByText('just voice')).toBeInTheDocument()
    expect(setup().getByText(/first start downloads the models/)).toBeInTheDocument()
    expect(setup().queryByText(/speaches-cli/)).not.toBeInTheDocument()
  })

  it('only asks for the missing model when the server runs, and checks again', async () => {
    const api = fakeApi()
    notReady(api, 'synthesis')
    const { user } = renderApp('/settings', api)

    expect(await screen.findByText('Not ready.')).toBeInTheDocument()
    expect(setup().getByText(/downloads what is missing/)).toBeInTheDocument()
    expect(setup().getByText('just voice')).toBeInTheDocument()
    expect(setup().getByText(download(TTS))).toBeInTheDocument()
    expect(setup().queryByText(download(STT))).not.toBeInTheDocument()

    api.speech = fakeApi().speech
    await user.click(section().getByRole('button', { name: /check again/i }))

    expect(await screen.findByText(TTS)).toBeInTheDocument()
  })

  it('locks Check again, its icon turning, until the check answers', async () => {
    const api = fakeApi()
    notReady(api, 'synthesis')
    const { user } = renderApp('/settings', api)
    expect(await screen.findByText('Not ready.')).toBeInTheDocument()
    const checks = holding(api, 'GET /v1/speech/status')
    const checkAgain = () => section().getByRole('button', { name: /check again/i })

    api.speech = fakeApi().speech
    await user.click(checkAgain())

    await waitFor(() => {
      expect(checkAgain()).toBeDisabled()
    })
    expect(checkAgain().querySelector('svg')).toHaveClass('animate-spin')
    expect(checks.arrived.length).toBeGreaterThan(0)

    checks.release()
    expect(await screen.findByText(TTS)).toBeInTheDocument()
    await waitFor(() => {
      expect(checkAgain()).toBeEnabled()
    })
    expect(checkAgain().querySelector('svg')).not.toHaveClass('animate-spin')
  })

  it('names whisper.cpp and its start command when it transcribes', async () => {
    const api = fakeApi()
    api.speech.recognition_engine = 'whispercpp'
    notReady(api, 'recognition', false)
    renderApp('/settings', api)

    expect(await screen.findByText('Speech recognition · whisper.cpp (GPU)')).toBeInTheDocument()
    expect(
      setup().getByText('Start Speaches and the GPU speech recognition server:'),
    ).toBeInTheDocument()
    expect(setup().getByText('just voice gpu')).toBeInTheDocument()
    expect(setup().queryByText('just voice')).not.toBeInTheDocument()
    expect(setup().queryByText(/700 MB/)).not.toBeInTheDocument()
    expect(setup().queryByText(/speaches-cli/)).not.toBeInTheDocument()
  })

  it('says how to restart whisper.cpp when it answers but holds no model', async () => {
    const api = fakeApi()
    api.speech.recognition_engine = 'whispercpp'
    notReady(api, 'recognition')
    renderApp('/settings', api)

    expect(
      await screen.findByText(
        'The GPU speech recognition server is loading a model, or needs a restart:',
      ),
    ).toBeInTheDocument()
    expect(setup().getByText('docker compose restart stt-gpu')).toBeInTheDocument()
    // speaches-cli cannot download whisper.cpp's GGML files.
    expect(setup().queryByText(/speaches-cli/)).not.toBeInTheDocument()
    expect(setup().queryByText(/downloads what is missing/)).not.toBeInTheDocument()
  })

  it('still offers the Speaches download for the voice while whisper.cpp transcribes', async () => {
    const api = fakeApi()
    api.speech.recognition_engine = 'whispercpp'
    notReady(api, 'synthesis')
    renderApp('/settings', api)

    expect(await screen.findByText(/downloads what is missing/)).toBeInTheDocument()
    expect(setup().getByText('just voice gpu')).toBeInTheDocument()
    expect(setup().getByText(download(TTS))).toBeInTheDocument()
    expect(setup().queryByText(/loading a model/)).not.toBeInTheDocument()
  })

  it('lists each server when they differ', async () => {
    const api = fakeApi()
    api.speech.synthesis.base_url = 'http://localhost:8880/v1'
    renderApp('/settings', api)

    expect(await screen.findByText('http://localhost:8880/v1')).toBeInTheDocument()
    expect(section().getByText('http://localhost:8000/v1')).toBeInTheDocument()
  })

  it('reports a status it cannot load, and checks again', async () => {
    let down = true
    const { user } = renderApp(
      '/settings',
      fakeApi({
        speech: () => (down ? Response.json({ detail: 'boom' }, { status: 500 }) : undefined),
      }),
    )
    expect(await screen.findByText('boom')).toBeInTheDocument()

    down = false
    await user.click(section().getByRole('button', { name: 'Try again' }))

    expect(await section().findAllByLabelText('Ready')).toHaveLength(2)
    expect(section().queryByText('boom')).not.toBeInTheDocument()
  })

  it('shows a placeholder while checking', async () => {
    renderApp('/settings', fakeApi({ speech: pending }))
    await screen.findByRole('heading', { name: 'Voice' })

    expect(section().getByLabelText('Loading')).toBeInTheDocument()
  })
})

/**
 * An api in local mode (the all-in-one app's own, or another all-in-one computer's): whisper.cpp
 * is the only recognition engine, and the voice is Kokoro on the local router.
 */
function localApi() {
  const api = fakeApi()
  api.speechModels = structuredClone(LOCAL_SPEECH_MODELS)
  api.speechSettings = structuredClone(LOCAL_SPEECH_SETTINGS)
  api.voices = structuredClone(KOKORO_VOICES)
  return api
}

/** The Voice section, once the page shows it. */
async function voiceSection() {
  await screen.findByRole('heading', { name: 'Voice' })
  return section()
}

/** The voice model each `GET /v1/speech/voices` asked for. */
function voicesAskedFor(api: FakeApi) {
  return api.fetch.mock.calls
    .map(([request]) => new URL(request.url))
    .filter((url) => url.pathname === '/v1/speech/voices')
    .map((url) => url.searchParams.get('model'))
}

describe('Voice settings in local mode', () => {
  it('offers no choice of engine: whisper.cpp is the only one', async () => {
    renderApp('/settings', localApi())

    const voice = await voiceSection()
    await voice.findByRole('radiogroup', { name: 'Speech recognition model' })

    expect(
      section().queryByRole('radiogroup', { name: 'Speech recognition engine' }),
    ).not.toBeInTheDocument()
    expect(section().queryByRole('radio', { name: /Speaches/ })).not.toBeInTheDocument()
    expect(section().queryByRole('radio', { name: 'whisper.cpp · GPU' })).not.toBeInTheDocument()
  })

  it("titles the recognition list after this computer, and lists whisper.cpp's models", async () => {
    renderApp('/settings', localApi())

    const voice = await voiceSection()
    const list = await voice.findByRole('radiogroup', { name: 'Speech recognition model' })

    expect(
      section().getByRole('heading', { name: 'Speech recognition (on this computer)' }),
    ).toBeInTheDocument()
    expect(
      within(list).getByRole('radio', { name: 'Whisper small (English, 8-bit)' }),
    ).toBeChecked()
    expect(
      within(list).getByRole('radio', { name: 'Whisper base (English, q8)' }),
    ).not.toBeChecked()
    expect(within(list).getAllByRole('radio')).toHaveLength(7)
  })

  it("offers Kokoro's voices, as the api lists them for Kokoro on this computer", async () => {
    const api = localApi()
    renderApp('/settings', api)

    const voice = await voiceSection()
    const voices = await voice.findByRole('radiogroup', { name: 'Voice' })

    expect(within(voices).getByRole('radio', { name: 'af_heart' })).toBeChecked()
    expect(
      within(voices)
        .getAllByRole('radio')
        .map((radio) => radio.textContent),
    ).toEqual(expect.arrayContaining(KOKORO_VOICES.map((voice) => voice.name)))
    expect(voicesAskedFor(api)).toContain('ggml-org/Kokoro-82M-GGUF')
  })
})

/** The engines' addresses in local mode: loopback, on ports the api picked. */
const WHISPER_URL = 'http://127.0.0.1:41871/v1'
const ROUTER_URL = 'http://127.0.0.1:41872/v1'

/** `EngineSupervisor`'s message for a recognition binary it gave up (Review Focus 2). */
const GIVEN_UP =
  'recognition could not start (/usr/lib/voice-tutor/engines/whisper/whisper-server): ' +
  '[Errno 8] Exec format error. See /home/learner/.local/share/io.github.generalerdon.voicetutor/' +
  'logs/recognition.log.'

/**
 * `GET /v1/speech/status` in local mode (`SpeechService.status`): whisper.cpp and Kokoro on the
 * local router, each ready unless `change` says otherwise.
 */
function localStatus(
  api: FakeApi,
  change: {
    recognition?: Partial<FakeApi['speech']['recognition']>
    synthesis?: Partial<FakeApi['speech']['synthesis']>
  } = {},
) {
  api.speech = {
    recognition_engine: 'whispercpp',
    recognition: {
      base_url: WHISPER_URL,
      model: 'ggerganov/whisper.cpp/ggml-small.en-q8_0.bin',
      reachable: true,
      model_ready: true,
      detail: null,
      ...change.recognition,
    },
    synthesis: {
      base_url: ROUTER_URL,
      model: 'ggml-org/Kokoro-82M-GGUF',
      reachable: true,
      model_ready: true,
      detail: null,
      ...change.synthesis,
    },
  }
}

/** The Docker and Speaches commands of the "One-time setup": nothing the all-in-one app has. */
function expectNoServiceCommands() {
  const commands = section()
    .queryAllByText(/just voice|docker compose|speaches-cli|Start Speaches/)
    .map((element) => element.textContent)
  expect(commands).toEqual([])
}

describe('Voice readiness in local mode', () => {
  it('says why recognition does not run when its engine was given up, with no commands', async () => {
    // `EnsuredGpuSpeechToText.status`: the supervisor's message, the binary and its log.
    const api = localApi()
    localStatus(api, { recognition: { reachable: false, model_ready: false, detail: GIVEN_UP } })
    renderApp('/settings', api)

    expect(await (await voiceSection()).findByText(GIVEN_UP)).toBeInTheDocument()
    await section().findByRole('radiogroup', { name: 'Speech recognition model' })
    expectNoServiceCommands()
  })

  it('says whisper.cpp is loading a model, with no Docker restart to run', async () => {
    // `WhisperCppSpeechToText.status` on a 503.
    const api = localApi()
    localStatus(api, {
      recognition: {
        reachable: true,
        model_ready: false,
        detail: 'whisper.cpp is loading a model.',
      },
    })
    renderApp('/settings', api)

    expect(
      await (await voiceSection()).findByText('whisper.cpp is loading a model.'),
    ).toBeInTheDocument()
    await section().findByRole('radiogroup', { name: 'Speech recognition model' })
    expectNoServiceCommands()
  })

  it("says the tutor's voice is starting, with no Speaches download to run", async () => {
    // `EngineSupervisor.why_not_running` while the router starts.
    const api = localApi()
    localStatus(api, {
      synthesis: {
        reachable: false,
        model_ready: false,
        detail: "The tutor's voice is starting on this computer.",
      },
    })
    renderApp('/settings', api)

    expect(
      await (await voiceSection()).findByText("The tutor's voice is starting on this computer."),
    ).toBeInTheDocument()
    await section().findByRole('radiogroup', { name: 'Speech recognition model' })
    expectNoServiceCommands()
  })

  it('promises no GPU: whisper.cpp may run on the processor in the all-in-one app', async () => {
    // The api's local hints drop "on a GPU" for the same reason (`_LOCAL_HINTS`).
    const api = localApi()
    localStatus(api)
    renderApp('/settings', api)

    const voice = await voiceSection()
    await voice.findByRole('radiogroup', { name: 'Speech recognition model' })
    expect(await voice.findAllByLabelText('Ready')).toHaveLength(2)

    expect(voice.queryByText(/GPU/)).not.toBeInTheDocument()
    expectNoServiceCommands()
  })
})

describe('Voice settings with Speaches (services mode)', () => {
  it('keeps the choice of engine and the plain title', async () => {
    renderApp('/settings')

    const voice = await voiceSection()
    const engines = await voice.findByRole('radiogroup', { name: 'Speech recognition engine' })

    expect(within(engines).getByRole('radio', { name: 'Speaches · CPU' })).toBeChecked()
    expect(within(engines).getByRole('radio', { name: 'whisper.cpp · GPU' })).toBeInTheDocument()
    expect(section().getByRole('heading', { name: 'Speech recognition' })).toBeInTheDocument()
    expect(
      section().queryByRole('heading', { name: 'Speech recognition (on this computer)' }),
    ).not.toBeInTheDocument()
  })
})

describe('Voice on Home', () => {
  it('is ready, half set up, or not set up', async () => {
    const api = fakeApi()
    const first = renderApp('/', api)
    expect(
      await screen.findByText('Press the mic in Practice and speak: your tutor answers out loud.'),
    ).toBeInTheDocument()
    first.unmount()

    notReady(api, 'synthesis')
    const second = renderApp('/', api)
    expect(await screen.findByText('Half set up')).toBeInTheDocument()
    expect(screen.getByText(/its voice needs a one-time setup/)).toBeInTheDocument()
    second.unmount()

    notReady(api, 'recognition')
    renderApp('/', api)
    expect(await screen.findByText('Not set up')).toBeInTheDocument()
    expect(screen.getByText(/Speech runs on your machine/)).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Set it up' })).toBeInTheDocument()
  })
})
