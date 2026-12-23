import { act, screen, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { ANTHROPIC_AT_WORK, fakeApi, onDeviceSpeech, savedSettings } from '@/test/fake-api'
import { FakeMicrophone, FakePlayer } from '@/test/fake-audio'
import { installBrowserAudio, type BrowserAudio } from '@/test/fake-browser-audio'
import { FakeSocket, installFakeSocket } from '@/test/fake-socket'
import { THIS_PHONE, asPhone, resetTauri, settle, unhandledRejections } from '@/test/fake-tauri'
import { setVisibility } from '@/test/visibility'
import { renderApp } from '@/test/render-app'

// The call's real voice detector and vad-web's real MicVAD, over a fake browser
// (`installBrowserAudio`): what a call leaves on is decided down there.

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

const READY = {
  type: 'session.ready',
  v: 1,
  level: 'B1',
  provider: 'Anthropic at work',
  model: 'claude-opus-5-5',
} as const

/** A call on this phone, still starting: allowed, and the call's own microphone opening. */
async function callStarting(audio: BrowserAudio) {
  asPhone(THIS_PHONE, { keep_awake: () => null })
  const api = onDeviceSpeech(fakeApi())
  api.settings = savedSettings([ANTHROPIC_AT_WORK], {
    conversation: ['anthropic-work', 'claude-opus-5-5'],
  })
  const view = renderApp('/practice', api)
  await screen.findByRole('heading', { name: 'Practice' })
  const socket = FakeSocket.last
  socket.open()
  socket.emit(READY)
  await act(settle)

  await view.user.click(await screen.findByRole('button', { name: 'Call' }))
  // Android's question, before the call.
  await act(async () => {
    audio.allow()
    await settle()
  })
  const dialog = await screen.findByRole('dialog', { name: 'Call with your tutor' })
  // The call opens the microphone for itself.
  await vi.waitFor(
    () => {
      expect(audio.pending()).toHaveLength(1)
    },
    { timeout: 5_000 },
  )
  expect(within(dialog).getByText('Connecting…')).toBeInTheDocument()
  return { ...view, socket, dialog: within(dialog) }
}

/** Everything the call took is let go, and none of it reached the conversation. */
function expectNothingLeft(audio: BrowserAudio, socket: FakeSocket, rejections: unknown[]) {
  expect.soft(audio.liveTracks()).toEqual([])
  expect.soft(audio.openContexts()).toEqual([])
  expect.soft(socket.audio).toHaveLength(0)
  expect.soft(socket.sent.filter((event) => event.type === 'input.commit')).toEqual([])
  expect.soft(rejections).toEqual([])
}

beforeEach(() => {
  installFakeSocket()
  FakeMicrophone.reset()
  FakePlayer.reset()
})

afterEach(resetTauri)

describe('A call ended while it starts', () => {
  it('leaves no microphone on and sends no audio, even once the microphone answers', async () => {
    const audio = installBrowserAudio()
    const rejections = unhandledRejections()
    const { user, socket } = await callStarting(audio)

    await user.click(screen.getByRole('button', { name: 'End call' }))
    await act(async () => {
      audio.allow()
      await settle()
    })
    // If anything still listened, it would hear this.
    await audio.utterance()
    await act(settle)

    expect(screen.queryByRole('dialog', { name: 'Call with your tutor' })).not.toBeInTheDocument()
    expectNothingLeft(audio, socket, rejections)
  })

  it('by leaving the app while the detector still loads: nothing left on, nothing sent', async () => {
    const audio = installBrowserAudio()
    const rejections = unhandledRejections()
    audio.holdWorklet()
    const { socket } = await callStarting(audio)
    await act(async () => {
      audio.allow()
      await settle()
    })
    await vi.waitFor(() => {
      expect(audio.addModule).toHaveBeenCalledOnce()
    })

    setVisibility('hidden')
    await act(settle)
    await act(async () => {
      audio.loadWorklet()
      await settle()
    })
    await audio.utterance()
    await act(settle)

    expect(screen.queryByRole('dialog', { name: 'Call with your tutor' })).not.toBeInTheDocument()
    expect(socket.sent.filter((event) => event.type === 'session.end')).toHaveLength(1)
    expectNothingLeft(audio, socket, rejections)
  })
})
