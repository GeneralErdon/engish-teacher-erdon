import { act, renderHook } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { setLocalBackend } from '@/lib/platform'
import { FakeSocket, installFakeSocket } from '@/test/fake-socket'
import {
  ANDROID_UA,
  DESKTOP_UA,
  PHONE_ON_ANOTHER_SERVER,
  READY,
  THIS_PHONE,
  withUserAgent,
} from '@/test/fake-tauri'

import { sessionUrl, useConversation } from './use-conversation'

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

/** The page is shown or hidden (the app goes to the background), as the browser tells it. */
function setVisibility(state: DocumentVisibilityState) {
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => state })
  Object.defineProperty(document, 'hidden', { configurable: true, get: () => state === 'hidden' })
  act(() => {
    document.dispatchEvent(new Event('visibilitychange'))
  })
}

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
  // Back to jsdom's own (visible) document.
  Reflect.deleteProperty(document, 'visibilityState')
  Reflect.deleteProperty(document, 'hidden')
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
