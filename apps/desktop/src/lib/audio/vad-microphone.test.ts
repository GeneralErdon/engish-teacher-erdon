import { MicVAD } from '@ricky0123/vad-web'
import { describe, expect, it, vi } from 'vitest'

import { installBrowserAudio, type BrowserAudio } from '@/test/fake-browser-audio'

import { microphonePrompt } from './permission'
import { createVoiceDetector, type VoiceDetectorEvents } from './vad'

// vad-web's real MicVAD here, not a mock: the leaks live in how it starts, pauses and stops.
// Only the browser under it is fake (`installBrowserAudio`).

function events() {
  return {
    onSpeechStart: vi.fn<VoiceDetectorEvents['onSpeechStart']>(),
    onSpeechConfirmed: vi.fn<VoiceDetectorEvents['onSpeechConfirmed']>(),
    onSpeechEnd: vi.fn<VoiceDetectorEvents['onSpeechEnd']>(),
    onMisfire: vi.fn<VoiceDetectorEvents['onMisfire']>(),
    onLevel: vi.fn<VoiceDetectorEvents['onLevel']>(),
  }
}

/** A promise whose failure the test reads later: no unhandled rejection meanwhile. */
function later<T>(promise: Promise<T>): Promise<T> {
  promise.catch(() => undefined)
  return promise
}

/** Waits until the detector asks for the microphone for the `count`th time. */
async function asked(audio: BrowserAudio, count: number) {
  await vi.waitFor(() => {
    expect(audio.asks).toHaveLength(count)
  })
}

/** A detector listening: the microphone allowed, the worklet loaded. */
async function listening(audio: BrowserAudio, handlers = events()) {
  const detector = await createVoiceDetector(handlers)
  const starting = detector.start()
  await asked(audio, 1)
  const track = audio.allow()
  await starting
  return { detector, handlers, track }
}

/** Everything the detector took is let go: tracks stopped, model released, context closed. */
function expectAllLetGo(audio: BrowserAudio) {
  expect(audio.liveTracks()).toEqual([])
  expect(audio.model.release).toHaveBeenCalledOnce()
  expect(audio.openContexts()).toEqual([])
}

describe('A voice detector that started', () => {
  it('lets go of everything when destroyed', async () => {
    const audio = installBrowserAudio()
    const { detector, track } = await listening(audio)
    expect(track.readyState).toBe('live')

    await detector.destroy()

    expectAllLetGo(audio)
  })

  it('hears an utterance through the real MicVAD, as 20 ms PCM16 frames', async () => {
    const audio = installBrowserAudio()
    const { handlers } = await listening(audio)

    await audio.utterance()

    expect(handlers.onSpeechStart).toHaveBeenCalledOnce()
    expect(handlers.onSpeechConfirmed).toHaveBeenCalledOnce()
    // 40 frames of 512 samples (12 of speech, 28 of the silence that ends it), in 320s.
    expect(handlers.onSpeechEnd).toHaveBeenCalledOnce()
    expect(handlers.onSpeechEnd.mock.calls[0]?.[0]).toHaveLength(Math.ceil((40 * 512) / 320))
    expect(handlers.onLevel).toHaveBeenCalledTimes(40)
  })
})

describe('Destroying a voice detector while it starts', () => {
  it('while the microphone is being asked for: the stream that comes is stopped', async () => {
    const audio = installBrowserAudio()
    const detector = await createVoiceDetector(events())
    const starting = later(detector.start())
    await asked(audio, 1)

    const destroying = later(detector.destroy())
    const track = audio.allow()

    await expect(destroying).resolves.toBeUndefined()
    await vi.waitFor(() => {
      expect(track.readyState).toBe('ended')
    })
    await starting.catch(() => undefined)
    expectAllLetGo(audio)
  })

  it('while the worklet loads: the microphone stops at once, and destroy ends once it loaded', async () => {
    const audio = installBrowserAudio()
    audio.holdWorklet()
    const detector = await createVoiceDetector(events())
    const starting = later(detector.start())
    await asked(audio, 1)
    const track = audio.allow()
    await vi.waitFor(() => {
      expect(audio.addModule).toHaveBeenCalledOnce()
    })

    const destroying = later(detector.destroy())

    // Without waiting for the worklet.
    await vi.waitFor(() => {
      expect(track.readyState).toBe('ended')
    })
    audio.loadWorklet()
    await expect(destroying).resolves.toBeUndefined()
    await starting.catch(() => undefined)
    expectAllLetGo(audio)
    expect(audio.sources.filter((source) => source.connected)).toEqual([])
  })

  it('after the microphone was refused: destroy ends, and start still says why', async () => {
    const audio = installBrowserAudio()
    const detector = await createVoiceDetector(events())
    const starting = later(detector.start())
    await asked(audio, 1)
    const refusal = new DOMException('Permission denied', 'NotAllowedError')

    audio.refuse(refusal)

    await expect(starting).rejects.toBe(refusal)
    await expect(detector.destroy()).resolves.toBeUndefined()
    expect(audio.openContexts()).toEqual([])
  })

  it('while the prompt is up, then refused: destroy ends', async () => {
    const audio = installBrowserAudio()
    const detector = await createVoiceDetector(events())
    const starting = later(detector.start())
    await asked(audio, 1)

    const destroying = later(detector.destroy())
    audio.refuse()

    await expect(destroying).resolves.toBeUndefined()
    await starting.catch(() => undefined)
    expect(audio.openContexts()).toEqual([])
  })
})

describe('Muting and unmuting a voice detector', () => {
  it('unmuting opens the microphone as everything else does, prompt included', async () => {
    const audio = installBrowserAudio()
    const { detector, track } = await listening(audio)
    await detector.pause()
    expect(track.readyState).toBe('ended')

    const resuming = detector.start()
    await asked(audio, 2)

    expect(microphonePrompt()).not.toBeNull()
    expect(audio.asks[1]?.constraints.audio).toMatchObject({
      channelCount: 1,
      echoCancellation: true,
      noiseSuppression: true,
      autoGainControl: true,
    })
    audio.allow()
    await resuming
    expect(microphonePrompt()).toBeNull()
  })

  it('destroyed while unmuting: the stream that comes late is stopped', async () => {
    const audio = installBrowserAudio()
    const { detector } = await listening(audio)
    await detector.pause()
    const resuming = later(detector.start())
    await asked(audio, 2)

    const destroying = later(detector.destroy())
    const late = audio.allow()

    await expect(destroying).resolves.toBeUndefined()
    await resuming.catch(() => undefined)
    await vi.waitFor(() => {
      expect(late.readyState).toBe('ended')
    })
    expectAllLetGo(audio)
  })

  it('muted again while unmuting: the late stream is stopped and the detector stays muted', async () => {
    const audio = installBrowserAudio()
    const { detector, handlers } = await listening(audio)
    await detector.pause()

    // Mute, unmute, mute, quickly: the second mute comes while the microphone opens.
    const resuming = detector.start()
    await asked(audio, 2)
    const pausing = detector.pause()
    const late = audio.allow()
    await Promise.all([resuming, pausing])

    await vi.waitFor(() => {
      expect(late.readyState).toBe('ended')
    })
    expect(audio.liveTracks()).toEqual([])
    // Muted: nothing is heard, and unmuting opens the microphone again.
    handlers.onLevel.mockClear()
    await audio.utterance()
    expect(handlers.onLevel).not.toHaveBeenCalled()
    expect(handlers.onSpeechEnd).not.toHaveBeenCalled()
    const again = detector.start()
    await asked(audio, 3)
    audio.allow()
    await again
    expect(audio.liveTracks()).toHaveLength(1)
  })
})

describe('A destroyed voice detector', () => {
  it('passes on nothing more, not even an utterance the model was finishing', async () => {
    const audio = installBrowserAudio()
    const { detector, handlers } = await listening(audio)
    await audio.speak(12, 0.9)
    await audio.speak(27, 0.1)
    expect(handlers.onSpeechConfirmed).toHaveBeenCalledOnce()
    const heard = handlers.onLevel.mock.calls.length

    // The 28th frame of silence ends the utterance. Silero is still on it as the call ends.
    audio.holdNextFrame()
    const framing = audio.frame()
    audio.model.held?.resolve({ isSpeech: 0.1, notSpeech: 0.9 })
    const destroying = detector.destroy()
    await framing
    await destroying

    expect(handlers.onSpeechEnd).not.toHaveBeenCalled()
    expect(handlers.onMisfire).not.toHaveBeenCalled()
    expect(handlers.onLevel).toHaveBeenCalledTimes(heard)
  })

  it('passes on none of MicVAD’s events, from the moment destroy is called', async () => {
    const audio = installBrowserAudio()
    const created = vi.spyOn(MicVAD, 'new')
    const { detector, handlers } = await listening(audio)
    const vad: unknown = await created.mock.results[0]?.value
    if (!(vad instanceof MicVAD)) throw new Error('no MicVAD was made')
    const emitAll = async () => {
      await vad.options.onFrameProcessed({ isSpeech: 0.9, notSpeech: 0.1 }, new Float32Array(512))
      await vad.options.onSpeechStart()
      await vad.options.onSpeechRealStart()
      await vad.options.onVADMisfire()
      await vad.options.onSpeechEnd(new Float32Array(16_000))
    }

    const destroying = detector.destroy()
    await emitAll()
    await destroying
    await emitAll()

    const calls = Object.fromEntries(
      Object.entries(handlers).map(([name, handler]) => [name, handler.mock.calls.length]),
    )
    expect(calls).toEqual({
      onSpeechStart: 0,
      onSpeechConfirmed: 0,
      onSpeechEnd: 0,
      onMisfire: 0,
      onLevel: 0,
    })
  })
})
