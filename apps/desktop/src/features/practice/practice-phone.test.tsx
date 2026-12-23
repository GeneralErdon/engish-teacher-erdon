import { act, screen, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { ANTHROPIC_AT_WORK, fakeApi, onDeviceSpeech, savedSettings } from '@/test/fake-api'
import { FakeMicrophone, FakePlayer, FakeVoiceDetector } from '@/test/fake-audio'
import { FakeSocket, installFakeSocket } from '@/test/fake-socket'
import { THIS_PHONE, asPhone, deferred, resetTauri, settle } from '@/test/fake-tauri'
import { setVisibility } from '@/test/visibility'
import { renderApp } from '@/test/render-app'

vi.mock('@/lib/audio/web-audio-source', async () => {
  const { FakeMicrophone: Microphone } = await import('@/test/fake-audio')
  return { createWebAudioSource: () => new Microphone() }
})

vi.mock('@/lib/audio/player', async () => {
  const { FakePlayer: Player } = await import('@/test/fake-audio')
  return {
    createVoicePlayer: (onPlayingChange: (playing: boolean) => void) => new Player(onPlayingChange),
  }
})

vi.mock('@/lib/audio/vad', async () => {
  const { FakeVoiceDetector: Detector } = await import('@/test/fake-audio')
  return {
    createVoiceDetector: (...args: Parameters<typeof Detector.create>) => Detector.create(...args),
  }
})

const READY = {
  type: 'session.ready',
  v: 1,
  level: 'B1',
  provider: 'Anthropic at work',
  model: 'claude-opus-5-5',
} as const

/** The phone's api, its speech inside it, with the learner's key saved for the conversation. */
function phoneApi() {
  const api = onDeviceSpeech(fakeApi())
  api.settings = savedSettings([ANTHROPIC_AT_WORK], {
    conversation: ['anthropic-work', 'claude-opus-5-5'],
  })
  return api
}

/** Android's microphone question: `getUserMedia` answers when the test says. */
function microphonePrompt() {
  const asks: ReturnType<typeof deferred<MediaStream>>[] = []
  const tracks: { stop: ReturnType<typeof vi.fn> }[] = []
  const getUserMedia = vi.fn(() => {
    const ask = deferred<MediaStream>()
    asks.push(ask)
    return ask.promise
  })
  Object.defineProperty(navigator, 'mediaDevices', {
    configurable: true,
    value: { getUserMedia },
  })
  return {
    getUserMedia,
    tracks,
    /** The learner allows the microphone. */
    allow: async () => {
      const track = { stop: vi.fn() }
      tracks.push(track)
      await act(async () => {
        asks.at(-1)?.resolve({ getTracks: () => [track] } as unknown as MediaStream)
        await settle()
      })
    },
    /** The learner refuses it. */
    refuse: async () => {
      await act(async () => {
        asks.at(-1)?.reject(new DOMException('Permission denied', 'NotAllowedError'))
        await settle()
      })
    },
  }
}

/** Practice on this phone, the conversation started. */
async function practiseOnThisPhone() {
  const tauri = asPhone(THIS_PHONE, { keep_awake: () => null })
  const view = renderApp('/practice', phoneApi())
  await screen.findByRole('heading', { name: 'Practice' })
  const socket = FakeSocket.last
  socket.open()
  socket.emit(READY)
  await act(settle)
  return { ...view, socket, tauri }
}

const callDialog = () => screen.queryByRole('dialog', { name: 'Call with your tutor' })
const ends = (socket: FakeSocket) => socket.sent.filter((event) => event.type === 'session.end')

beforeEach(() => {
  installFakeSocket()
  FakeMicrophone.reset()
  FakePlayer.reset()
  FakeVoiceDetector.reset()
})

afterEach(async () => {
  Reflect.deleteProperty(navigator, 'mediaDevices')
  await resetTauri()
})

describe('A call on this phone', () => {
  it('asks for the microphone before the call opens, then opens it', async () => {
    const prompt = microphonePrompt()
    const { user } = await practiseOnThisPhone()

    await user.click(await screen.findByRole('button', { name: 'Call' }))

    expect(prompt.getUserMedia).toHaveBeenCalledTimes(1)
    expect(callDialog()).not.toBeInTheDocument()
    expect(FakeVoiceDetector.current).toBeUndefined()
    await prompt.allow()
    const dialog = await screen.findByRole('dialog', { name: 'Call with your tutor' })
    await within(dialog).findByText('Go ahead, I’m listening')
    expect(FakeVoiceDetector.current?.listening).toBe(true)
    // The question's microphone is let go: the call opens its own.
    expect(prompt.tracks[0]?.stop).toHaveBeenCalled()
  })

  it('a refused microphone says so, and no call opens', async () => {
    const prompt = microphonePrompt()
    const { user, socket } = await practiseOnThisPhone()

    await user.click(await screen.findByRole('button', { name: 'Call' }))
    await prompt.refuse()

    expect(
      await screen.findByText(
        'Microphone access was denied. Allow it in Android’s settings: Apps → voice-tutor → Permissions.',
      ),
    ).toBeInTheDocument()
    expect(screen.queryByText(/browser/)).not.toBeInTheDocument()
    expect(callDialog()).not.toBeInTheDocument()
    expect(FakeVoiceDetector.current).toBeUndefined()
    // The conversation is still there to type in.
    expect(ends(socket)).toEqual([])
    expect(screen.getByLabelText('Message')).toBeEnabled()
  })

  it('the prompt hides the app: the conversation goes on, and the call opens once allowed', async () => {
    const prompt = microphonePrompt()
    const { user, socket } = await practiseOnThisPhone()
    await user.click(await screen.findByRole('button', { name: 'Call' }))

    setVisibility('hidden')
    await prompt.allow()
    setVisibility('visible')

    expect(await screen.findByRole('dialog', { name: 'Call with your tutor' })).toBeInTheDocument()
    expect(ends(socket)).toEqual([])
    expect(socket.closed).toBe(false)
    expect(FakeSocket.instances).toHaveLength(1)
  })

  it('leaving the app ends the call and the conversation once; back, the microphone stays off', async () => {
    const prompt = microphonePrompt()
    const { user, socket } = await practiseOnThisPhone()
    await user.click(await screen.findByRole('button', { name: 'Call' }))
    await prompt.allow()
    await screen.findByRole('dialog', { name: 'Call with your tutor' })
    const detector = FakeVoiceDetector.current
    if (!detector) throw new Error('no voice detector')

    setVisibility('hidden')
    await act(settle)
    setVisibility('hidden')
    await act(settle)

    expect(callDialog()).not.toBeInTheDocument()
    expect(detector.listening).toBe(false)
    expect(detector.destroyed).toBe(true)
    expect(ends(socket)).toEqual([{ type: 'session.end', v: 1 }])
    expect(socket.closed).toBe(true)

    setVisibility('visible')
    const fresh = FakeSocket.last
    expect(fresh).not.toBe(socket)
    fresh.open()
    fresh.emit(READY)
    await act(settle)

    // A new conversation in the chat; nothing listens until the learner asks.
    expect(callDialog()).not.toBeInTheDocument()
    expect(FakeVoiceDetector.current).toBe(detector)
    expect(prompt.getUserMedia).toHaveBeenCalledTimes(1)
    expect(FakeMicrophone.current?.recording ?? false).toBe(false)
    expect(fresh.sent).toEqual([{ type: 'session.start', v: 1, topic: null, speak: true }])
    expect(screen.getByRole('button', { name: 'Call' })).toBeEnabled()
  })

  it('leaving while recording stops the recording, and coming back does not restart it', async () => {
    const { user, socket } = await practiseOnThisPhone()
    await user.click(screen.getByRole('button', { name: 'Speak' }))
    const microphone = FakeMicrophone.current
    if (!microphone) throw new Error('no microphone')
    expect(microphone.recording).toBe(true)

    setVisibility('hidden')
    await act(settle)

    expect(microphone.recording).toBe(false)
    expect(ends(socket)).toHaveLength(1)
    setVisibility('visible')
    FakeSocket.last.open()
    FakeSocket.last.emit(READY)
    await act(settle)
    expect(microphone.recording).toBe(false)
    expect(FakeMicrophone.current).toBe(microphone)
    expect(screen.getByRole('button', { name: 'Speak' })).toBeInTheDocument()
  })
})

describe('The screen during a call on this phone', () => {
  it('stays on during the call, and only then', async () => {
    const prompt = microphonePrompt()
    const { user, tauri } = await practiseOnThisPhone()
    expect(tauri.invoked('keep_awake')).toEqual([])

    await user.click(await screen.findByRole('button', { name: 'Call' }))
    // Not while Android asks for the microphone: the call has not opened yet.
    expect(tauri.invoked('keep_awake')).toEqual([])
    await prompt.allow()
    await screen.findByRole('dialog', { name: 'Call with your tutor' })
    await act(settle)
    expect(tauri.invoked('keep_awake')).toEqual([{ on: true }])

    await user.click(screen.getByRole('button', { name: 'End call' }))
    await act(settle)

    expect(callDialog()).not.toBeInTheDocument()
    expect(tauri.invoked('keep_awake')).toEqual([{ on: true }, { on: false }])
  })

  it('goes off when leaving the app ends the call', async () => {
    const prompt = microphonePrompt()
    const { user, tauri } = await practiseOnThisPhone()
    await user.click(await screen.findByRole('button', { name: 'Call' }))
    await prompt.allow()
    await screen.findByRole('dialog', { name: 'Call with your tutor' })
    await act(settle)

    setVisibility('hidden')
    await act(settle)

    expect(tauri.invoked('keep_awake')).toEqual([{ on: true }, { on: false }])
  })

  it('stays as it is for push-to-talk and typing', async () => {
    const { user, socket, tauri } = await practiseOnThisPhone()

    await user.click(screen.getByRole('button', { name: 'Speak' }))
    await user.click(screen.getByRole('button', { name: 'Stop and send' }))
    await user.type(screen.getByLabelText('Message'), 'I like tea.{Enter}')
    await act(settle)

    expect(socket.sent.at(-1)).toEqual({ type: 'input.text', v: 1, text: 'I like tea.' })
    expect(tauri.invoked('keep_awake')).toEqual([])
  })
})
