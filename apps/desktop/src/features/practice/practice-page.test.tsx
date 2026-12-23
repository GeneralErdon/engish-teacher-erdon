import { act, screen, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import {
  ANTHROPIC_AT_WORK,
  ENVIRONMENT_PROVIDER,
  LLAMA_AT_HOME,
  fakeApi,
  onDeviceSpeech,
  savedSettings,
} from '@/test/fake-api'
import { FakeSocket, installFakeSocket } from '@/test/fake-socket'
import { PHONE_ON_ANOTHER_SERVER, THIS_PHONE, asPhone, resetTauri, settle } from '@/test/fake-tauri'
import { setVisibility } from '@/test/visibility'
import { renderApp } from '@/test/render-app'

import { reducer, sessionUrl } from './use-conversation'

vi.mock('@/lib/audio/player', async () => {
  const { FakePlayer } = await import('@/test/fake-audio')
  return {
    createVoicePlayer: (onPlayingChange: (playing: boolean) => void) =>
      new FakePlayer(onPlayingChange),
  }
})

const READY = {
  type: 'session.ready',
  v: 1,
  level: 'B1',
  provider: 'Ollama Cloud',
  model: 'gpt-oss:120b',
} as const

const turn = (text = 'Yesterday I have went to the beach') =>
  ({
    type: 'transcript.final',
    v: 1,
    turn_id: 't1',
    text,
    source: 'text',
    stt_ms: null,
    cut: false,
  }) as const

async function openPractice() {
  const view = renderApp('/practice')
  await screen.findByRole('heading', { name: 'Practice' })
  const socket = FakeSocket.last
  socket.open()
  socket.emit(READY)
  return { ...view, socket }
}

beforeEach(() => {
  installFakeSocket()
})

describe('Practice', () => {
  it('connects to the session socket and starts a conversation', async () => {
    const { socket } = await openPractice()

    expect(socket.url).toBe(`${window.location.origin.replace('http', 'ws')}/ws/session`)
    expect(socket.sent).toEqual([{ type: 'session.start', v: 1, topic: null, speak: true }])
    expect(screen.getByText('Level B1')).toBeInTheDocument()
    expect(screen.getByText('Ollama Cloud · gpt-oss:120b')).toBeInTheDocument()
  })

  it('sends a message, streams the reply and marks the mistakes', async () => {
    const { socket, user } = await openPractice()

    await user.type(screen.getByLabelText('Message'), 'Yesterday I have went to the beach{Enter}')
    expect(socket.sent.at(-1)).toEqual({
      type: 'input.text',
      v: 1,
      text: 'Yesterday I have went to the beach',
    })

    socket.emit(turn(), { type: 'assistant.text.delta', v: 1, turn_id: 't1', text: 'Nice!' })
    expect(screen.getByText('Checking your English…')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Stop' }))
    expect(socket.sent.at(-1)).toEqual({ type: 'input.interrupt', v: 1 })

    socket.emit(
      { type: 'assistant.text.delta', v: 1, turn_id: 't1', text: ' What did you do?' },
      {
        type: 'assistant.text.done',
        v: 1,
        turn_id: 't1',
        text: 'Nice! What did you do?',
        interrupted: false,
      },
      {
        type: 'turn.metrics',
        v: 1,
        turn_id: 't1',
        first_token_ms: 820,
        reply_ms: 2140,
        first_audio_ms: null,
      },
      {
        type: 'correction',
        v: 1,
        turn_id: 't1',
        corrected: 'Yesterday I went to the beach',
        latency_ms: 1500,
        items: [
          {
            original: 'have went',
            suggestion: 'went',
            kind: 'grammar',
            explanation: 'Pasado simple: "went".',
          },
        ],
      },
    )

    const conversation = screen.getByRole('list', { name: 'Conversation' })
    expect(within(conversation).getByText('Nice! What did you do?')).toBeInTheDocument()
    expect(within(conversation).getByText('first word 0.8 s · reply 2.1 s')).toBeInTheDocument()
    const correction = screen.getByLabelText('Correction')
    expect(within(correction).getByText('have')).toHaveClass('line-through')
    expect(within(correction).getByText('have went → went')).toBeInTheDocument()
    expect(within(correction).getByText('Pasado simple: "went".')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
  })

  it('says when a message has no mistakes, and shows interruptions and spoken turns', async () => {
    const { socket } = await openPractice()

    socket.emit(
      { ...turn('I went to the beach'), source: 'voice', stt_ms: 640 },
      { type: 'assistant.text.done', v: 1, turn_id: 't1', text: 'Nice', interrupted: true },
      {
        type: 'turn.metrics',
        v: 1,
        turn_id: 't1',
        first_token_ms: null,
        reply_ms: 300,
        first_audio_ms: null,
      },
      {
        type: 'correction',
        v: 1,
        turn_id: 't1',
        corrected: 'I went to the beach',
        items: [],
        latency_ms: 900,
      },
    )

    expect(screen.getByText('Looks good')).toBeInTheDocument()
    expect(screen.getByText('Interrupted')).toBeInTheDocument()
    expect(screen.getByLabelText('Spoken')).toBeInTheDocument()
    expect(screen.getByText('heard 0.6 s · reply 0.3 s')).toBeInTheDocument()
  })

  it('shows a failed reply on its turn, and other errors above', async () => {
    const { socket } = await openPractice()

    socket.emit(turn(), {
      type: 'error',
      v: 1,
      code: 'llm_failed',
      message: 'The provider rejected the API key (HTTP 401).',
      retryable: true,
    })
    expect(screen.getByText('The provider rejected the API key (HTTP 401).')).toBeInTheDocument()

    socket.emit({ type: 'error', v: 1, code: 'bad_event', message: 'Bad event.', retryable: false })
    expect(screen.getByText('Bad event.')).toBeInTheDocument()
  })

  it('shows corrections_failed as a session alert', async () => {
    const { socket } = await openPractice()
    const message =
      'Corrections are unavailable: The provider rejected the API key (HTTP 401). ' +
      'Check the Corrections task in Settings → Language model.'

    // Corrections run beside the reply, so their failure may arrive while it streams.
    socket.emit(turn(), { type: 'assistant.text.delta', v: 1, turn_id: 't1', text: 'Nice!' })
    socket.emit({ type: 'error', v: 1, code: 'corrections_failed', message, retryable: true })
    socket.emit({
      type: 'assistant.text.done',
      v: 1,
      turn_id: 't1',
      text: 'Nice! What did you do?',
      interrupted: false,
    })

    expect(screen.getAllByRole('alert').map((alert) => alert.textContent)).toContain(message)
    // The reply did not fail: it still arrives on its turn.
    const conversation = screen.getByRole('list', { name: 'Conversation' })
    expect(within(conversation).getByText('Nice! What did you do?')).toBeInTheDocument()
    expect(within(conversation).queryByText(message)).not.toBeInTheDocument()
  })

  it('a new session replaces the corrections_failed alert', async () => {
    const { socket, user } = await openPractice()
    const message =
      'Corrections are unavailable: The provider rejected the API key (HTTP 401). ' +
      'Check the Corrections task in Settings → Language model.'
    socket.emit({ type: 'error', v: 1, code: 'corrections_failed', message, retryable: true })
    expect(screen.getAllByRole('alert').map((alert) => alert.textContent)).toContain(message)

    // The learner fixes the task in Settings, comes back and reconnects: a new session starts.
    socket.drop()
    await user.click(screen.getByRole('button', { name: /reconnect/i }))
    const next = FakeSocket.last
    expect(next).not.toBe(socket)
    next.open()
    next.emit({ ...READY, provider: 'Anthropic at work', model: 'claude-haiku-4-5' })

    expect(screen.queryByText(message)).not.toBeInTheDocument()
    expect(screen.getByText('Anthropic at work · claude-haiku-4-5')).toBeInTheDocument()
    expect(screen.getByLabelText('Message')).toBeEnabled()
  })

  it('sends with the button too, and corrects messages with missing words', async () => {
    const { socket, user } = await openPractice()

    await user.type(screen.getByLabelText('Message'), 'I went beach')
    await user.click(screen.getByRole('button', { name: 'Send' }))
    expect(socket.sent.at(-1)).toEqual({ type: 'input.text', v: 1, text: 'I went beach' })

    socket.emit(turn('Hello'), { ...turn('I went beach'), turn_id: 't2' })
    socket.emit({
      type: 'correction',
      v: 1,
      turn_id: 't2',
      corrected: 'I went to the beach',
      latency_ms: 700,
      items: [
        {
          original: 'beach',
          suggestion: 'to the beach',
          kind: 'grammar',
          explanation: 'Go to a place.',
        },
      ],
    })

    const correction = screen.getByLabelText('Correction')
    expect(within(correction).getByText('to the')).toHaveClass('text-success')
    expect(screen.getAllByText('Checking your English…')).toHaveLength(1)
  })

  it('offers conversation starters', async () => {
    const { socket, user } = await openPractice()

    await user.click(screen.getByRole('button', { name: /job interview/ }))

    expect(socket.sent.at(-1)).toEqual({
      type: 'input.text',
      v: 1,
      text: 'Can you help me prepare for a job interview?',
    })
  })

  it('keeps Shift+Enter for new lines and ignores empty messages', async () => {
    const { socket, user } = await openPractice()
    const box = screen.getByLabelText('Message')

    await user.type(box, '   {Enter}')
    await user.type(box, 'Line one{Shift>}{Enter}{/Shift}line two')

    expect(socket.sent).toHaveLength(1)
    expect(box).toHaveValue('   Line one\nline two')
  })

  it('waits for the session before letting the learner write', async () => {
    renderApp('/practice')

    expect(await screen.findByPlaceholderText('Connecting…')).toBeDisabled()
  })

  it('gives up when the tutor has not started the conversation within 30 s', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const { user } = renderApp('/practice')
      await screen.findByRole('heading', { name: 'Practice' })
      const socket = FakeSocket.last
      socket.open()

      // The clock also runs on its own (`shouldAdvanceTime`): leave it a margin.
      await act(() => vi.advanceTimersByTimeAsync(25_000))
      expect(screen.queryByText('The tutor did not answer')).not.toBeInTheDocument()
      await act(() => vi.advanceTimersByTimeAsync(5_000))

      expect(screen.getByText('The tutor did not answer')).toBeInTheDocument()
      expect(socket.closed).toBe(true)
      expect(screen.getByPlaceholderText('Not connected')).toBeDisabled()

      await user.click(screen.getByRole('button', { name: /reconnect/i }))
      FakeSocket.last.open()
      FakeSocket.last.emit(READY)
      expect(FakeSocket.instances).toHaveLength(2)
      expect(screen.queryByText('The tutor did not answer')).not.toBeInTheDocument()
      expect(screen.getByLabelText('Message')).toBeEnabled()
    } finally {
      vi.useRealTimers()
    }
  })

  it('gives up too when the socket never opens', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      renderApp('/practice')
      await screen.findByRole('heading', { name: 'Practice' })

      await act(() => vi.advanceTimersByTimeAsync(30_000))

      expect(screen.getByText('The tutor did not answer')).toBeInTheDocument()
      expect(FakeSocket.last.closed).toBe(true)
    } finally {
      vi.useRealTimers()
    }
  })

  it('stops counting once the conversation has started', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const { socket } = await openPractice()

      await act(() => vi.advanceTimersByTimeAsync(60_000))

      expect(screen.queryByText('The tutor did not answer')).not.toBeInTheDocument()
      expect(socket.closed).toBe(false)
    } finally {
      vi.useRealTimers()
    }
  })

  it('in the app, says where to point it at another computer', async () => {
    vi.stubGlobal('isTauri', true)
    const { socket } = await openPractice()

    socket.drop()

    expect(screen.getByRole('link', { name: 'Settings → Backend' })).toHaveAttribute(
      'href',
      '/settings',
    )
  })

  it('reconnects after losing the backend', async () => {
    const { socket, user } = await openPractice()

    socket.drop()
    expect(screen.getByText('Disconnected from the tutor')).toBeInTheDocument()
    expect(screen.getByPlaceholderText('Not connected')).toBeDisabled()

    await user.click(screen.getByRole('button', { name: /reconnect/i }))

    expect(FakeSocket.instances).toHaveLength(2)
    expect(socket.closed).toBe(true)
  })

  it('is reachable from the navigation and from Home', async () => {
    const { user } = renderApp('/')

    await user.click(await screen.findByRole('link', { name: /start a conversation/i }))

    expect(await screen.findByRole('heading', { name: 'Practice' })).toBeInTheDocument()
  })
})

describe('conversation state', () => {
  it('ignores events for turns it does not know', () => {
    const state = { status: 'open' as const, turns: [], transcribing: false }

    expect(
      reducer(state, { type: 'assistant.text.delta', v: 1, turn_id: 'tx', text: 'x' }),
    ).toEqual(state)
  })

  it('builds the socket URL from the backend URL', () => {
    expect(sessionUrl('https://tutor.example')).toBe('wss://tutor.example/ws/session')
  })
})

const NO_KEY = "Add your AI provider's key in Settings to start practising."

/** The api with a conversation provider whose key is saved. */
function withKey() {
  const api = fakeApi()
  api.settings = savedSettings([ANTHROPIC_AT_WORK], {
    conversation: ['anthropic-work', 'claude-opus-5-5'],
  })
  return api
}

/** The innermost element whose text, with spaces collapsed, is `text` (links inside included). */
function wholeText(text: string) {
  const matches = (element: Element) => element.textContent.replace(/\s+/g, ' ').trim() === text
  return (_content: string, element: Element | null) =>
    element !== null && matches(element) && Array.from(element.children).every((c) => !matches(c))
}

describe('Practice in the phone app', () => {
  afterEach(resetTauri)

  it('on this phone, Practice offers the call, the microphone and the voice, and asks for the speech status', async () => {
    asPhone(THIS_PHONE)
    // Voice replies were left on (the default), and the phone's own voice is ready.
    const api = onDeviceSpeech(withKey())
    renderApp('/practice', api)
    await screen.findByRole('heading', { name: 'Practice' })
    const socket = FakeSocket.last
    socket.open()
    socket.emit(READY)
    await act(settle)

    expect(socket.url).toBe('ws://127.0.0.1:43123/ws/session?token=fake-token-0123')
    expect(socket.sent).toEqual([{ type: 'session.start', v: 1, topic: null, speak: true }])
    expect(await screen.findByRole('button', { name: 'Call' })).toBeEnabled()
    expect(await screen.findByRole('button', { name: /start a call/i })).toBeEnabled()
    expect(screen.getByRole('button', { name: 'Speak' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Voice on' })).toBeInTheDocument()
    expect(screen.queryByRole('link', { name: /set up the tutor/i })).not.toBeInTheDocument()
    expect(screen.getByLabelText('Message')).toBeEnabled()
    expect(api.calls('GET /v1/speech/status')).toBeGreaterThan(0)
  })

  it("on this phone, the voice switch turns the tutor's voice off for the next reply", async () => {
    asPhone(THIS_PHONE)
    const { user } = renderApp('/practice', onDeviceSpeech(withKey()))
    await screen.findByRole('heading', { name: 'Practice' })
    const socket = FakeSocket.last
    socket.open()
    socket.emit(READY)

    await user.click(await screen.findByRole('button', { name: 'Voice on' }))

    expect(socket.sent.at(-1)).toEqual({ type: 'session.update', v: 1, speak: false })
    expect(screen.getByRole('button', { name: 'Voice off' })).toBeInTheDocument()
  })

  it('on this phone without a key, the call waits for the key too', async () => {
    asPhone(THIS_PHONE)
    // The environment's provider runs the conversation, and has no key (`ENVIRONMENT`).
    await practiseWith(onDeviceSpeech(fakeApi()))

    expect(await screen.findByText(wholeText(NO_KEY))).toBeInTheDocument()
    expect(await screen.findByRole('button', { name: /start a call/i })).toBeDisabled()
    expect(screen.getByRole('button', { name: 'Call' })).toBeDisabled()
  })

  it('on this phone without a model for the conversation, the call waits for it too', async () => {
    asPhone(THIS_PHONE)
    const api = onDeviceSpeech(fakeApi())
    api.settings = savedSettings([ANTHROPIC_AT_WORK], {
      conversation: ['environment', 'gemma-3-4b-it-q4'],
    })
    await practiseWith(api)

    expect(await screen.findByText(wholeText(CHOOSE_MODEL))).toBeInTheDocument()
    expect(await screen.findByRole('button', { name: /start a call/i })).toBeDisabled()
    expect(screen.getByRole('button', { name: 'Call' })).toBeDisabled()
  })

  it('the phone sends what is typed, and the tutor answers in text', async () => {
    asPhone(THIS_PHONE)
    const { user } = renderApp('/practice', withKey())
    await screen.findByRole('heading', { name: 'Practice' })
    const socket = FakeSocket.last
    socket.open()
    socket.emit(READY)

    await user.type(await screen.findByLabelText('Message'), 'I like tea.{Enter}')

    expect(socket.sent.at(-1)).toEqual({ type: 'input.text', v: 1, text: 'I like tea.' })
  })

  it('the phone without a key says so and links to the setting', async () => {
    asPhone(THIS_PHONE)
    // The environment's provider runs the conversation, and has no key (`ENVIRONMENT`).
    const api = fakeApi()
    renderApp('/practice', api)
    await screen.findByRole('heading', { name: 'Practice' })

    const notice = await screen.findByText(wholeText(NO_KEY))
    const links = within(notice).getAllByRole('link')
    expect(links.some((link) => link.getAttribute('href')?.startsWith('/settings'))).toBe(true)
    expect(screen.getByLabelText('Message')).toBeDisabled()
  })

  it('the phone counts a provider without a saved key as no key', async () => {
    asPhone(THIS_PHONE)
    const api = fakeApi()
    api.settings = savedSettings([LLAMA_AT_HOME], { conversation: ['llama-home', 'qwen3:8b'] })
    renderApp('/practice', api)
    await screen.findByRole('heading', { name: 'Practice' })

    expect(await screen.findByText(wholeText(NO_KEY))).toBeInTheDocument()
    expect(screen.getByLabelText('Message')).toBeDisabled()
  })

  it('the phone with its key shows no notice', async () => {
    asPhone(THIS_PHONE)
    renderApp('/practice', withKey())
    await screen.findByRole('heading', { name: 'Practice' })
    await act(settle)

    expect(screen.queryByText(wholeText(NO_KEY))).not.toBeInTheDocument()
  })

  it('the phone on another server practises as the client app does: voice and all', async () => {
    asPhone(PHONE_ON_ANOTHER_SERVER)
    const api = fakeApi()
    renderApp('/practice', api)
    await screen.findByRole('heading', { name: 'Practice' })
    const socket = FakeSocket.last
    socket.open()
    socket.emit(READY)

    expect(socket.url).toBe('ws://192.168.0.111:8080/ws/session')
    expect(socket.sent).toEqual([{ type: 'session.start', v: 1, topic: null, speak: true }])
    expect(screen.getByRole('button', { name: 'Call' })).toBeInTheDocument()
    expect(screen.queryByText(wholeText(NO_KEY))).not.toBeInTheDocument()
    await vi.waitFor(() => {
      expect(api.calls('GET /v1/speech/status')).toBe(1)
    })
  })
})

describe('Practice: a reply cut by a closed socket', () => {
  afterEach(resetTauri)

  it('on the phone, back from the background mid-reply: a fresh conversation, and Send', async () => {
    asPhone(THIS_PHONE)
    const { user } = renderApp('/practice', withKey())
    await screen.findByRole('heading', { name: 'Practice' })
    const socket = FakeSocket.last
    socket.open()
    socket.emit(READY)
    await user.type(await screen.findByLabelText('Message'), 'I like tea.{Enter}')
    socket.emit(turn('I like tea.'), {
      type: 'assistant.text.delta',
      v: 1,
      turn_id: 't1',
      text: 'Tea is',
    })
    expect(screen.getByRole('button', { name: 'Stop' })).toBeInTheDocument()

    setVisibility('hidden')
    setVisibility('visible')
    const fresh = FakeSocket.last
    expect(fresh).not.toBe(socket)
    fresh.open()
    fresh.emit(READY)

    expect(await screen.findByRole('button', { name: 'Send' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Stop' })).not.toBeInTheDocument()
    // What came of the reply stays in the conversation.
    expect(
      within(screen.getByRole('list', { name: 'Conversation' })).getByText('Tea is'),
    ).toBeInTheDocument()
    await user.type(screen.getByLabelText('Message'), 'And coffee?{Enter}')
    expect(fresh.sent.at(-1)).toEqual({ type: 'input.text', v: 1, text: 'And coffee?' })
  })

  it('on desktop, the connection lost mid-reply: after Reconnect, Send', async () => {
    const { socket, user } = await openPractice()
    await user.type(screen.getByLabelText('Message'), 'I like tea.{Enter}')
    socket.emit(turn('I like tea.'), {
      type: 'assistant.text.delta',
      v: 1,
      turn_id: 't1',
      text: 'Tea is',
    })
    expect(screen.getByRole('button', { name: 'Stop' })).toBeInTheDocument()

    socket.drop()
    expect(await screen.findByText('Disconnected from the tutor')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Stop' })).not.toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Reconnect' }))
    const fresh = FakeSocket.last
    fresh.open()
    fresh.emit(READY)

    expect(screen.getByRole('button', { name: 'Send' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Stop' })).not.toBeInTheDocument()
  })
})

const CHOOSE_MODEL = "Choose your tutor's model in Settings to start practising."

/** Practice with `api` behind it, the conversation started: only a notice can hold it back. */
async function practiseWith(api: ReturnType<typeof fakeApi>) {
  const view = renderApp('/practice', api)
  await screen.findByRole('heading', { name: 'Practice' })
  const socket = FakeSocket.last
  socket.open()
  socket.emit(READY)
  await act(settle)
  return { ...view, socket }
}

/** Neither a typed message nor a starter can go. */
function expectHeldBack() {
  expect(screen.getByLabelText('Message')).toBeDisabled()
  expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
  for (const starter of screen.getAllByRole('button', { name: /weekend|restaurant|interview/ })) {
    expect(starter).toBeDisabled()
  }
}

describe("Practice on this phone: the api's environment provider is no provider", () => {
  afterEach(resetTauri)

  it('with only the environment provider: add a key first, and nothing can be sent', async () => {
    asPhone(THIS_PHONE)
    await practiseWith(fakeApi())

    expect(await screen.findByText(wholeText(NO_KEY))).toBeInTheDocument()
    expect(screen.queryByText(wholeText(CHOOSE_MODEL))).not.toBeInTheDocument()
    expectHeldBack()
  })

  it('with only a provider without a key, the conversation unassigned: add a key first', async () => {
    asPhone(THIS_PHONE)
    const api = fakeApi()
    api.settings = savedSettings([LLAMA_AT_HOME], {
      conversation: ['environment', 'gemma-3-4b-it-q4'],
    })
    await practiseWith(api)

    expect(await screen.findByText(wholeText(NO_KEY))).toBeInTheDocument()
    expect(screen.queryByText(wholeText(CHOOSE_MODEL))).not.toBeInTheDocument()
    expectHeldBack()
  })

  it('with a key saved but the conversation on no provider: choose the model, in Settings', async () => {
    asPhone(THIS_PHONE)
    const api = fakeApi()
    api.settings = savedSettings([ANTHROPIC_AT_WORK], {
      conversation: ['environment', 'gemma-3-4b-it-q4'],
    })
    await practiseWith(api)

    const notice = await screen.findByText(wholeText(CHOOSE_MODEL))
    expect(within(notice).getByRole('link', { name: 'Settings' })).toHaveAttribute(
      'href',
      '/settings#language-model',
    )
    expect(screen.queryByText(wholeText(NO_KEY))).not.toBeInTheDocument()
    expectHeldBack()
  })

  it('with the conversation on the provider with the key: no notice, and the learner can write', async () => {
    asPhone(THIS_PHONE)
    await practiseWith(withKey())

    expect(screen.queryByText(wholeText(NO_KEY))).not.toBeInTheDocument()
    expect(screen.queryByText(wholeText(CHOOSE_MODEL))).not.toBeInTheDocument()
    expect(screen.getByLabelText('Message')).toBeEnabled()
    expect(screen.getByRole('button', { name: /job interview/ })).toBeEnabled()
  })
})

describe('Practice on this phone: the header while no provider is chosen', () => {
  afterEach(resetTauri)

  /** The api starts the session on what it runs the conversation on: the environment's. */
  const ON_THE_ENVIRONMENT = {
    ...READY,
    provider: ENVIRONMENT_PROVIDER.name,
    model: 'gemma-3-4b-it-q4',
  } as const

  it.each<[string, string, () => ReturnType<typeof fakeApi>]>([
    ['with only the environment provider', NO_KEY, () => fakeApi()],
    [
      'with a key saved but the conversation on no provider',
      CHOOSE_MODEL,
      () => {
        const api = fakeApi()
        api.settings = savedSettings([ANTHROPIC_AT_WORK], {
          conversation: ['environment', 'gemma-3-4b-it-q4'],
        })
        return api
      },
    ],
  ])('%s, it names no provider nor model', async (_case, notice, arrange) => {
    asPhone(THIS_PHONE)
    renderApp('/practice', arrange())
    await screen.findByRole('heading', { name: 'Practice' })
    const socket = FakeSocket.last
    socket.open()
    socket.emit(ON_THE_ENVIRONMENT)

    expect(await screen.findByText(wholeText(notice))).toBeInTheDocument()
    await act(settle)
    expect(document.body).not.toHaveTextContent(ENVIRONMENT_PROVIDER.name)
    expect(document.body).not.toHaveTextContent('gemma-3-4b-it-q4')
  })

  it('once the conversation runs on the provider with the key, the header names it', async () => {
    asPhone(THIS_PHONE)
    renderApp('/practice', withKey())
    await screen.findByRole('heading', { name: 'Practice' })
    const socket = FakeSocket.last
    socket.open()
    socket.emit({ ...READY, provider: ANTHROPIC_AT_WORK.name, model: 'claude-opus-5-5' })

    expect(await screen.findByText('Anthropic at work · claude-opus-5-5')).toBeInTheDocument()
  })
})

describe("Practice elsewhere: the server's environment provider runs the conversation", () => {
  afterEach(resetTauri)

  it.each<[string, () => void]>([
    ['the phone on another server', () => asPhone(PHONE_ON_ANOTHER_SERVER)],
    ['the browser and the client app', () => undefined],
  ])('%s: no notice, and the learner can write', async (_where, arrange) => {
    arrange()
    const api = fakeApi()
    api.settings = savedSettings([ANTHROPIC_AT_WORK], {
      conversation: ['environment', 'gemma-3-4b-it-q4'],
    })
    await practiseWith(api)

    expect(screen.queryByText(wholeText(NO_KEY))).not.toBeInTheDocument()
    expect(screen.queryByText(wholeText(CHOOSE_MODEL))).not.toBeInTheDocument()
    expect(screen.getByLabelText('Message')).toBeEnabled()
    expect(screen.getByRole('button', { name: /job interview/ })).toBeEnabled()
  })

  it('the phone on another server: the header names the environment provider it runs on', async () => {
    asPhone(PHONE_ON_ANOTHER_SERVER)
    renderApp('/practice', fakeApi())
    await screen.findByRole('heading', { name: 'Practice' })
    const socket = FakeSocket.last
    socket.open()
    socket.emit({ ...READY, provider: ENVIRONMENT_PROVIDER.name, model: 'gemma-3-4b-it-q4' })

    expect(
      await screen.findByText(`${ENVIRONMENT_PROVIDER.name} · gemma-3-4b-it-q4`),
    ).toBeInTheDocument()
  })
})
