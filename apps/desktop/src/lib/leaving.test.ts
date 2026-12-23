import { act } from '@testing-library/react'
import { afterEach, describe, expect, it, onTestFinished, vi } from 'vitest'

import { openMicrophone } from '@/lib/audio/permission'
import { deferred } from '@/test/fake-tauri'
import { setVisibility } from '@/test/visibility'

import { watchLeaving } from './leaving'

/** `watchLeaving`, with what it calls recorded; it stops watching when the test ends. */
function watch() {
  const onLeave = vi.fn()
  const onReturn = vi.fn()
  const stop = watchLeaving(onLeave, onReturn)
  onTestFinished(stop)
  return { onLeave, onReturn, stop }
}

/** Android's microphone prompt, up until the test answers it. */
function microphonePromptUp() {
  const asking = deferred<MediaStream>()
  Object.defineProperty(navigator, 'mediaDevices', {
    configurable: true,
    value: { getUserMedia: () => asking.promise },
  })
  const opening = openMicrophone().catch(() => undefined)
  return {
    allow: async () => {
      asking.resolve({ getTracks: () => [] } as unknown as MediaStream)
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

const advance = (ms: number) => {
  act(() => {
    vi.advanceTimersByTime(ms)
  })
}

afterEach(() => {
  Reflect.deleteProperty(navigator, 'mediaDevices')
  vi.useRealTimers()
})

describe('watchLeaving', () => {
  it('tells of each leave once, and of a return only after a leave', () => {
    const { onLeave, onReturn } = watch()

    // Shown without having been hidden: nothing.
    setVisibility('visible')
    expect(onReturn).not.toHaveBeenCalled()

    setVisibility('hidden')
    // Android may tell it twice: still one leave.
    setVisibility('hidden')
    expect(onLeave).toHaveBeenCalledTimes(1)
    expect(onReturn).not.toHaveBeenCalled()

    setVisibility('visible')
    setVisibility('visible')
    expect(onReturn).toHaveBeenCalledTimes(1)

    setVisibility('hidden')
    setVisibility('visible')
    expect(onLeave).toHaveBeenCalledTimes(2)
    expect(onReturn).toHaveBeenCalledTimes(2)
  })

  it('needs no onReturn', () => {
    const onLeave = vi.fn()
    onTestFinished(watchLeaving(onLeave))

    setVisibility('hidden')
    setVisibility('visible')

    expect(onLeave).toHaveBeenCalledTimes(1)
  })

  it('stops watching when told to', () => {
    const { onLeave, onReturn, stop } = watch()

    stop()
    setVisibility('hidden')
    setVisibility('visible')

    expect(onLeave).not.toHaveBeenCalled()
    expect(onReturn).not.toHaveBeenCalled()
  })
})

describe('watchLeaving and Android’s microphone prompt', () => {
  it('the prompt hiding the app is not a leave, when the app is back within a second', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    const { onLeave, onReturn } = watch()
    const prompt = microphonePromptUp()

    setVisibility('hidden')
    expect(onLeave).not.toHaveBeenCalled()
    await prompt.allow()
    setVisibility('visible')
    advance(1_500)

    expect(onLeave).not.toHaveBeenCalled()
    expect(onReturn).not.toHaveBeenCalled()
  })

  it('still hidden 1 s after the prompt is answered: left, once', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    const { onLeave, onReturn } = watch()
    const prompt = microphonePromptUp()
    setVisibility('hidden')

    await prompt.allow()
    advance(900)
    expect(onLeave).not.toHaveBeenCalled()
    advance(200)
    expect(onLeave).toHaveBeenCalledTimes(1)
    advance(5_000)
    expect(onLeave).toHaveBeenCalledTimes(1)

    setVisibility('visible')
    expect(onReturn).toHaveBeenCalledTimes(1)
  })

  it('a refused prompt is answered too', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    const { onLeave } = watch()
    const prompt = microphonePromptUp()
    setVisibility('hidden')

    await prompt.refuse()
    advance(1_100)

    expect(onLeave).toHaveBeenCalledTimes(1)
  })

  it('a leave just after the prompt counts once, then and not a second later', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    const { onLeave } = watch()
    const prompt = microphonePromptUp()
    setVisibility('hidden')
    await prompt.allow()
    advance(300)
    setVisibility('visible')
    advance(200)

    setVisibility('hidden')
    expect(onLeave).toHaveBeenCalledTimes(1)
    advance(1_500)

    expect(onLeave).toHaveBeenCalledTimes(1)
  })

  it('stopped while the prompt is up: nothing is checked afterwards', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    const { onLeave, stop } = watch()
    const prompt = microphonePromptUp()
    setVisibility('hidden')

    stop()
    await prompt.allow()
    advance(1_500)

    expect(onLeave).not.toHaveBeenCalled()
  })

  it('stopped during the second after the prompt: nothing is checked afterwards', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    const { onLeave, stop } = watch()
    const prompt = microphonePromptUp()
    setVisibility('hidden')
    await prompt.allow()
    advance(500)

    stop()
    advance(1_000)

    expect(onLeave).not.toHaveBeenCalled()
  })
})
