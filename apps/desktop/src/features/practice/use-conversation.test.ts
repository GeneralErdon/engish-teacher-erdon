import { act, renderHook } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { openMicrophone } from '@/lib/audio/permission'
import { setLocalBackend } from '@/lib/platform'
import { FakePlayer } from '@/test/fake-audio'
import { FakeSocket, installFakeSocket } from '@/test/fake-socket'
import {
  ANDROID_UA,
  DESKTOP_UA,
  PHONE_ON_ANOTHER_SERVER,
  READY,
  THIS_PHONE,
  deferred,
  withUserAgent,
} from '@/test/fake-tauri'
import { setVisibility } from '@/test/visibility'

import { type ConversationState, reducer, sessionUrl, useConversation } from './use-conversation'

vi.mock('@/lib/audio/player', async () => {
  const { FakePlayer } = await import('@/test/fake-audio')
  return {
    createVoicePlayer: (onPlayingChange: (playing: boolean) => void) =>
      new FakePlayer(onPlayingChange),
  }
})

const SESSION_READY = {
  type: 'session.ready',
  v: 1,
  level: 'B1',
  provider: 'Anthropic at work',
  model: 'claude-opus-5-5',
} as const

/** The conversation's hook, connected and started. */
function openConversation() {
  const view = renderHook(() => useConversation())
  const socket = FakeSocket.last
  socket.open()
  socket.emit(SESSION_READY)
  return { ...view, socket }
}

const ends = (socket: FakeSocket) => socket.sent.filter((event) => event.type === 'session.end')

beforeEach(() => {
  installFakeSocket()
})

afterEach(() => {
  setLocalBackend(null)
})

describe('sessionUrl', () => {
  it('the session URL carries the token on the phone', () => {
    setLocalBackend({ ...THIS_PHONE, token: 'fake-token' })

    expect(sessionUrl('http://127.0.0.1:43123')).toBe(
      'ws://127.0.0.1:43123/ws/session?token=fake-token',
    )
  })

  it('URL-encodes the token', () => {
    setLocalBackend({ ...THIS_PHONE, token: 'fake-token+/=&' })

    expect(sessionUrl('http://127.0.0.1:43123')).toBe(
      'ws://127.0.0.1:43123/ws/session?token=fake-token%2B%2F%3D%26',
    )
  })

  it('has no token without one: desktop, another server, a browser', () => {
    for (const backend of [READY, PHONE_ON_ANOTHER_SERVER, null]) {
      setLocalBackend(backend)
      expect(sessionUrl('https://tutor.home.lan')).toBe('wss://tutor.home.lan/ws/session')
    }
  })

  it('is the URL the conversation opens on the phone', () => {
    withUserAgent(ANDROID_UA)
    setLocalBackend(THIS_PHONE)

    openConversation()

    expect(FakeSocket.last.url).toBe('ws://127.0.0.1:43123/ws/session?token=fake-token-0123')
  })
})

describe('useConversation in the background', () => {
  it('going to the background ends the conversation once on the phone', () => {
    withUserAgent(ANDROID_UA)
    setLocalBackend(THIS_PHONE)
    const { socket } = openConversation()

    setVisibility('hidden')

    // The conversation ends properly (its note is written), then the socket closes.
    expect(ends(socket)).toEqual([{ type: 'session.end', v: 1 }])
    expect(socket.closed).toBe(true)

    // Android may tell it twice: still one end, and no new socket while hidden.
    setVisibility('hidden')
    expect(ends(socket)).toHaveLength(1)
    expect(FakeSocket.instances).toHaveLength(1)

    // Back on the practice page: one fresh conversation.
    setVisibility('visible')
    expect(FakeSocket.instances).toHaveLength(2)
    const fresh = FakeSocket.last
    expect(fresh).not.toBe(socket)
    expect(fresh.url).toBe('ws://127.0.0.1:43123/ws/session?token=fake-token-0123')
    fresh.open()
    expect(fresh.sent).toEqual([{ type: 'session.start', v: 1, topic: null, speak: false }])

    // Shown again without having been hidden: nothing more.
    setVisibility('visible')
    expect(FakeSocket.instances).toHaveLength(2)
  })

  it('sends session.end before closing', () => {
    withUserAgent(ANDROID_UA)
    setLocalBackend(THIS_PHONE)
    const { socket } = openConversation()
    const order: string[] = []
    const send = socket.send.bind(socket)
    socket.send = (data: string | ArrayBuffer) => {
      order.push(typeof data === 'string' ? (JSON.parse(data) as { type: string }).type : 'audio')
      send(data)
    }
    const close = socket.close.bind(socket)
    socket.close = () => {
      order.push('close')
      close()
    }

    setVisibility('hidden')

    expect(order).toEqual(['session.end', 'close'])
  })

  it('does nothing on desktop', () => {
    withUserAgent(DESKTOP_UA)
    setLocalBackend(READY)
    const { socket } = openConversation()

    setVisibility('hidden')
    setVisibility('visible')

    expect(ends(socket)).toEqual([])
    expect(socket.closed).toBe(false)
    expect(FakeSocket.instances).toHaveLength(1)
  })

  it('does nothing on the phone with another server: that api keeps running', () => {
    withUserAgent(ANDROID_UA)
    setLocalBackend(PHONE_ON_ANOTHER_SERVER)
    const { socket } = openConversation()

    setVisibility('hidden')
    setVisibility('visible')

    expect(ends(socket)).toEqual([])
    expect(socket.closed).toBe(false)
    expect(FakeSocket.instances).toHaveLength(1)
  })

  it('stops listening once the page is left', () => {
    withUserAgent(ANDROID_UA)
    setLocalBackend(THIS_PHONE)
    const { socket, unmount } = openConversation()
    unmount()
    const sentBefore = socket.sent.length

    setVisibility('hidden')
    setVisibility('visible')

    expect(socket.sent).toHaveLength(sentBefore)
    expect(FakeSocket.instances).toHaveLength(1)
  })
})

// ------------------------------------------------------------ a reply cut by a closed socket

/** A conversation whose last turn's reply was still streaming: "Tea is" so far. */
function midReply(): ConversationState {
  return {
    status: 'open',
    transcribing: true,
    turns: [
      {
        id: 't1',
        text: 'Hello',
        source: 'text',
        sttMs: null,
        cut: false,
        reply: 'Hi there!',
        replyDone: true,
        interrupted: false,
      },
      {
        id: 't2',
        text: 'I like tea.',
        source: 'text',
        sttMs: null,
        cut: false,
        reply: 'Tea is',
        replyDone: false,
        interrupted: false,
      },
    ],
  }
}

describe('reducer: the socket closes mid-reply', () => {
  it.each([
    ['closed', { type: 'status', status: 'closed' } as const],
    ['timed out', { type: 'timeout' } as const],
  ])('%s: the unfinished reply ends, interrupted, with what came so far', (_, action) => {
    const state = reducer(midReply(), action)

    expect(state.turns.at(-1)).toMatchObject({
      reply: 'Tea is',
      replyDone: true,
      interrupted: true,
    })
    // The finished turn before it is left as it was.
    expect(state.turns[0]).toEqual(midReply().turns[0])
    expect(state.transcribing).toBe(false)
  })

  it('leaves a finished last turn as it was', () => {
    const done = midReply()
    done.turns = done.turns.slice(0, 1)
    done.transcribing = false

    const state = reducer(done, { type: 'status', status: 'closed' })

    expect(state.turns).toEqual(done.turns)
  })

  it('does not end a reply while connecting or open', () => {
    for (const status of ['connecting', 'open'] as const) {
      const state = reducer(midReply(), { type: 'status', status })
      expect(state.turns.at(-1)).toMatchObject({ replyDone: false, interrupted: false })
    }
  })
})

describe('useConversation: a reply cut by the background', () => {
  it('is no longer replying once back on the phone, on a fresh socket', () => {
    withUserAgent(ANDROID_UA)
    setLocalBackend(THIS_PHONE)
    const { result, socket } = openConversation()
    act(() => {
      result.current.say('I like tea.')
    })
    socket.emit(
      {
        type: 'transcript.final',
        v: 1,
        turn_id: 't1',
        text: 'I like tea.',
        source: 'text',
        stt_ms: null,
        cut: false,
      },
      { type: 'assistant.text.delta', v: 1, turn_id: 't1', text: 'Tea is' },
    )
    expect(result.current.replying).toBe(true)

    setVisibility('hidden')
    setVisibility('visible')
    const fresh = FakeSocket.last
    fresh.open()
    fresh.emit(SESSION_READY)

    expect(fresh).not.toBe(socket)
    expect(result.current.replying).toBe(false)
    expect(result.current.turns.at(-1)).toMatchObject({
      reply: 'Tea is',
      replyDone: true,
      interrupted: true,
    })
  })

  it('is no longer replying, nor transcribing, once the connection is lost on desktop', () => {
    withUserAgent(DESKTOP_UA)
    setLocalBackend(READY)
    const { result, socket } = openConversation()
    act(() => {
      result.current.commit()
    })
    socket.emit(
      {
        type: 'transcript.final',
        v: 1,
        turn_id: 't1',
        text: 'I like tea.',
        source: 'voice',
        stt_ms: 400,
        cut: false,
      },
      { type: 'assistant.text.delta', v: 1, turn_id: 't1', text: 'Tea is' },
    )
    act(() => {
      result.current.commit() // a second spoken turn on its way when the line drops
    })
    expect(result.current.transcribing).toBe(true)

    socket.drop()

    expect(result.current.status).toBe('closed')
    expect(result.current.replying).toBe(false)
    expect(result.current.transcribing).toBe(false)
  })
})

// ------------------------------------------------------------ leaving the app, and Android's prompt

/** The conversation's hook on this phone, connected and started, with `onLeave` recorded. */
function onThisPhone(speak = false) {
  withUserAgent(ANDROID_UA)
  setLocalBackend(THIS_PHONE)
  const onLeave = vi.fn()
  const view = renderHook(() => useConversation({ speak, onLeave }))
  const socket = FakeSocket.last
  socket.open()
  socket.emit(SESSION_READY)
  return { ...view, socket, onLeave }
}

/** Android's microphone prompt, up until the test answers it. */
function microphonePromptUp() {
  const asking = deferred<MediaStream>()
  Object.defineProperty(navigator, 'mediaDevices', {
    configurable: true,
    value: { getUserMedia: () => asking.promise },
  })
  const opening = openMicrophone().catch(() => undefined)
  const stream = { getTracks: () => [] } as unknown as MediaStream
  return {
    allow: async () => {
      asking.resolve(stream)
      await act(async () => {
        await opening
      })
    },
    refuse: async () => {
      asking.reject(new DOMException('Permission denied', 'NotAllowedError'))
      await act(async () => {
        await opening
      })
    },
  }
}

describe('useConversation: leaving the app on this phone', () => {
  afterEach(() => {
    Reflect.deleteProperty(navigator, 'mediaDevices')
    vi.useRealTimers()
  })

  it('tells the page once that the learner left, as the conversation ends', () => {
    const { socket, onLeave } = onThisPhone()

    setVisibility('hidden')
    setVisibility('hidden')

    expect(onLeave).toHaveBeenCalledTimes(1)
    expect(ends(socket)).toHaveLength(1)
    // Back: a fresh conversation, and nobody told of a leave that did not happen.
    setVisibility('visible')
    expect(FakeSocket.instances).toHaveLength(2)
    expect(onLeave).toHaveBeenCalledTimes(1)
  })

  it('stops the tutor’s voice at once when the learner leaves', () => {
    const { socket } = onThisPhone(true)
    socket.emit(
      {
        type: 'transcript.final',
        v: 1,
        turn_id: 't1',
        text: 'Hello',
        source: 'voice',
        stt_ms: 300,
        cut: false,
      },
      { type: 'assistant.audio.started', v: 1, turn_id: 't1', sample_rate: 24_000 },
    )
    socket.emitAudio(new Int16Array(2_400).buffer)
    const player = FakePlayer.current
    if (!player) throw new Error('no player')
    const stopsBefore = player.stops

    setVisibility('hidden')

    expect(player.stops).toBeGreaterThan(stopsBefore)
  })

  it('tells nobody on desktop or on another server: the conversation goes on', () => {
    for (const [ua, backend] of [
      [DESKTOP_UA, READY],
      [ANDROID_UA, PHONE_ON_ANOTHER_SERVER],
    ] as const) {
      withUserAgent(ua)
      setLocalBackend(backend)
      const onLeave = vi.fn()
      const { unmount } = renderHook(() => useConversation({ onLeave }))

      setVisibility('hidden')
      setVisibility('visible')

      expect(onLeave).not.toHaveBeenCalled()
      unmount()
    }
  })

  it('the microphone prompt hides the app: that is not leaving, and nothing ends', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    const { socket, onLeave } = onThisPhone()
    const prompt = microphonePromptUp()

    setVisibility('hidden')

    expect(onLeave).not.toHaveBeenCalled()
    expect(ends(socket)).toEqual([])
    expect(socket.closed).toBe(false)
    // Allowed; the app is back in front within the second it has.
    await prompt.allow()
    setVisibility('visible')
    act(() => {
      vi.advanceTimersByTime(1_500)
    })

    expect(onLeave).not.toHaveBeenCalled()
    expect(ends(socket)).toEqual([])
    expect(socket.closed).toBe(false)
    expect(FakeSocket.instances).toHaveLength(1)
  })

  it('still hidden 1 s after the prompt is answered: the learner did leave, once', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    const { socket, onLeave } = onThisPhone()
    const prompt = microphonePromptUp()
    setVisibility('hidden')

    await prompt.allow()
    act(() => {
      vi.advanceTimersByTime(900)
    })
    expect(onLeave).not.toHaveBeenCalled()
    act(() => {
      vi.advanceTimersByTime(200)
    })

    expect(onLeave).toHaveBeenCalledTimes(1)
    expect(ends(socket)).toEqual([{ type: 'session.end', v: 1 }])
    expect(socket.closed).toBe(true)
    // Back later: one fresh conversation.
    setVisibility('visible')
    expect(FakeSocket.instances).toHaveLength(2)
  })

  it('a refused prompt is answered too: still hidden a second later is leaving', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    const { socket, onLeave } = onThisPhone()
    const prompt = microphonePromptUp()
    setVisibility('hidden')

    await prompt.refuse()
    act(() => {
      vi.advanceTimersByTime(1_100)
    })

    expect(onLeave).toHaveBeenCalledTimes(1)
    expect(ends(socket)).toHaveLength(1)
  })

  it('a page left while the prompt is up checks nothing afterwards', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    const { socket, onLeave, unmount } = onThisPhone()
    const prompt = microphonePromptUp()
    setVisibility('hidden')
    unmount()

    await prompt.allow()
    act(() => {
      vi.advanceTimersByTime(1_500)
    })

    expect(onLeave).not.toHaveBeenCalled()
    expect(ends(socket)).toEqual([])
  })
})
