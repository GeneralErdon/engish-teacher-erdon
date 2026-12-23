import { afterEach, describe, expect, it, vi } from 'vitest'

import { deferred } from '@/test/fake-tauri'

import { askForMicrophone, microphonePrompt, openMicrophone } from './permission'

/** A microphone stream of one track whose `stop` is recorded. */
function stream() {
  const track = { stop: vi.fn() }
  return { track, stream: { getTracks: () => [track] } as unknown as MediaStream }
}

/** `navigator.mediaDevices.getUserMedia`, answering each call with the next of `answers`. */
function fakeMediaDevices(...answers: Promise<MediaStream>[]) {
  const getUserMedia = vi.fn(
    () => answers.shift() ?? Promise.reject(new Error('asked once too often')),
  )
  Object.defineProperty(navigator, 'mediaDevices', {
    configurable: true,
    value: { getUserMedia },
  })
  return getUserMedia
}

afterEach(() => {
  Reflect.deleteProperty(navigator, 'mediaDevices')
})

describe('openMicrophone', () => {
  it('asks for one channel, cleaned up as a call wants it', async () => {
    const { stream: microphone } = stream()
    const getUserMedia = fakeMediaDevices(Promise.resolve(microphone))

    await expect(openMicrophone()).resolves.toBe(microphone)
    expect(getUserMedia).toHaveBeenCalledWith({
      audio: {
        channelCount: 1,
        echoCancellation: true,
        noiseSuppression: true,
        autoGainControl: true,
      },
    })
  })

  it('shows the prompt as up while the system asks, and gone once answered', async () => {
    const asking = deferred<MediaStream>()
    fakeMediaDevices(asking.promise)
    expect(microphonePrompt()).toBeNull()

    const opening = openMicrophone()
    const prompt = microphonePrompt()

    expect(prompt).not.toBeNull()
    asking.resolve(stream().stream)
    await opening
    // Whoever waited on the prompt hears that it closed.
    await expect(prompt).resolves.toBeUndefined()
    expect(microphonePrompt()).toBeNull()
  })

  it('a refusal closes the prompt too, and is the caller’s to show', async () => {
    const asking = deferred<MediaStream>()
    fakeMediaDevices(asking.promise)

    const opening = openMicrophone()
    const prompt = microphonePrompt()
    const denied = new DOMException('Permission denied', 'NotAllowedError')
    asking.reject(denied)

    await expect(opening).rejects.toBe(denied)
    // The prompt itself never fails: waiting on it is safe.
    await expect(prompt).resolves.toBeUndefined()
    expect(microphonePrompt()).toBeNull()
  })

  it('with two asks at once, the prompt stays up until the last is answered', async () => {
    const first = deferred<MediaStream>()
    const second = deferred<MediaStream>()
    fakeMediaDevices(first.promise, second.promise)

    const one = openMicrophone()
    const two = openMicrophone()
    first.resolve(stream().stream)
    await one

    expect(microphonePrompt()).not.toBeNull()
    second.resolve(stream().stream)
    await two
    expect(microphonePrompt()).toBeNull()
  })

  it('says why outside a secure context, where there is no microphone to ask for', async () => {
    Reflect.deleteProperty(navigator, 'mediaDevices')

    await expect(openMicrophone()).rejects.toThrow('the microphone needs HTTPS or localhost')
    expect(microphonePrompt()).toBeNull()
  })
})

describe('askForMicrophone', () => {
  it('asks, then lets every track go: the call opens its own', async () => {
    const one = stream()
    const two = { stop: vi.fn() }
    const microphone = { getTracks: () => [one.track, two] } as unknown as MediaStream
    fakeMediaDevices(Promise.resolve(microphone))

    await askForMicrophone()

    expect(one.track.stop).toHaveBeenCalledTimes(1)
    expect(two.stop).toHaveBeenCalledTimes(1)
    expect(microphonePrompt()).toBeNull()
  })

  it('fails as the system answered: the learner refused', async () => {
    const denied = new DOMException('Permission denied', 'NotAllowedError')
    fakeMediaDevices(Promise.reject(denied))

    await expect(askForMicrophone()).rejects.toBe(denied)
  })
})
