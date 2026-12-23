import { act, renderHook } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import type { AudioSource } from '@/lib/audio/source'
import { deferred } from '@/test/fake-tauri'

import { useRecorder } from './use-recorder'

/**
 * A microphone that opens when the test says (Android's prompt is up meanwhile), and records
 * what happened to it in order.
 */
class SlowMicrophone implements AudioSource {
  static current: SlowMicrophone | undefined
  readonly events: string[] = []
  readonly opening = deferred<undefined>()
  private onFrame: ((pcm: ArrayBuffer) => void) | undefined
  open = false

  constructor() {
    SlowMicrophone.current = this
  }

  async start(onFrame: (pcm: ArrayBuffer) => void) {
    this.events.push('start')
    this.onFrame = onFrame
    await this.opening.promise
    this.open = true
    this.events.push('opened')
  }

  stop() {
    this.events.push('stop')
    this.open = false
    return Promise.resolve()
  }

  /** A frame, if the microphone is open. */
  speak() {
    if (this.open) this.onFrame?.(new Int16Array(320).buffer)
  }
}

vi.mock('@/lib/audio/web-audio-source', () => ({
  createWebAudioSource: () => new SlowMicrophone(),
}))

function microphone() {
  const made = SlowMicrophone.current
  if (!made) throw new Error('no microphone was made')
  return made
}

beforeEach(() => {
  SlowMicrophone.current = undefined
})

describe('useRecorder while the microphone opens', () => {
  it('records once the microphone is open', async () => {
    const frames: ArrayBuffer[] = []
    const { result } = renderHook(() => useRecorder((pcm) => frames.push(pcm)))

    let starting: Promise<void> = Promise.resolve()
    act(() => {
      starting = result.current.start()
    })
    expect(result.current.state).toBe('starting')
    await act(async () => {
      microphone().opening.resolve(undefined)
      await starting
    })

    expect(result.current.state).toBe('recording')
    microphone().speak()
    expect(frames).toHaveLength(1)
  })

  it('stopped while still opening (the learner left the app): it closes as soon as it opens', async () => {
    const frames: ArrayBuffer[] = []
    const { result } = renderHook(() => useRecorder((pcm) => frames.push(pcm)))
    let starting: Promise<void> = Promise.resolve()
    act(() => {
      starting = result.current.start()
    })

    await act(async () => {
      await result.current.stop()
    })
    await act(async () => {
      microphone().opening.resolve(undefined)
      await starting
    })

    expect(microphone().events.at(-1)).toBe('stop')
    expect(microphone().events.indexOf('opened')).toBeLessThan(
      microphone().events.lastIndexOf('stop'),
    )
    expect(microphone().open).toBe(false)
    expect(result.current.state).toBe('idle')
    microphone().speak()
    expect(frames).toEqual([])
  })

  it('stopped while still opening, then refused: no error shown, it is over', async () => {
    const { result } = renderHook(() => useRecorder(() => undefined))
    let starting: Promise<void> = Promise.resolve()
    act(() => {
      starting = result.current.start()
    })

    await act(async () => {
      await result.current.stop()
    })
    await act(async () => {
      microphone().opening.reject(new DOMException('Permission denied', 'NotAllowedError'))
      await starting
    })

    expect(result.current.state).toBe('idle')
    expect(result.current.error).toBeUndefined()
  })

  it('a new start after a stop mid-opening records with the new microphone only', async () => {
    const { result } = renderHook(() => useRecorder(() => undefined))
    let first: Promise<void> = Promise.resolve()
    act(() => {
      first = result.current.start()
    })
    const old = microphone()
    await act(async () => {
      await result.current.stop()
    })
    let second: Promise<void> = Promise.resolve()
    act(() => {
      second = result.current.start()
    })
    const current = microphone()

    await act(async () => {
      current.opening.resolve(undefined)
      await second
      old.opening.resolve(undefined)
      await first
    })

    expect(result.current.state).toBe('recording')
    expect(current.open).toBe(true)
    expect(old.open).toBe(false)
  })

  it('the page left while the microphone opens: it closes as soon as it opens', async () => {
    const { result, unmount } = renderHook(() => useRecorder(() => undefined))
    let starting: Promise<void> = Promise.resolve()
    act(() => {
      starting = result.current.start()
    })

    unmount()
    await act(async () => {
      microphone().opening.resolve(undefined)
      await starting
    })

    // The real source's stop does nothing before it has a stream: only a stop after it opened
    // turns the microphone off.
    expect(microphone().events.indexOf('opened')).toBeLessThan(
      microphone().events.lastIndexOf('stop'),
    )
    expect(microphone().open).toBe(false)
  })
})
