import { act } from '@testing-library/react'
import { Silero } from '@ricky0123/vad-web/dist/models/silero'
import { onTestFinished, vi } from 'vitest'

import { deferred } from './fake-tauri'

type Deferred<T> = ReturnType<typeof deferred<T>>

/** The worklet's message for a frame of audio (vad-web's `Message.AudioFrame`). */
const AUDIO_FRAME = 'AUDIO_FRAME'
/** Silero v5 reads 512 samples at a time. */
const FRAME_SAMPLES = 512

/** A microphone track: live until something stops it. */
export class FakeTrack {
  readyState: MediaStreamTrackState = 'live'
  readonly stop = vi.fn(() => {
    this.readyState = 'ended'
  })
}

/** A stream of one fresh track, as `getUserMedia` gives it. */
export function fakeStream(): { stream: MediaStream; track: FakeTrack } {
  const track = new FakeTrack()
  const stream = { active: true, getTracks: () => [track], getAudioTracks: () => [track] }
  return { stream: stream as unknown as MediaStream, track }
}

interface Ask {
  constraints: MediaStreamConstraints
  answer: Deferred<MediaStream>
  answered: boolean
}

type PortListener = (event: { data: unknown }) => unknown

/** Silero's verdict on a frame. */
interface Verdict {
  isSpeech: number
  notSpeech: number
}

/**
 * The browser under vad-web's real `MicVAD`: `getUserMedia` answers when the test says, the
 * worklet loads when the test says, and Silero is a stand-in whose verdict the test sets. Every
 * track, audio context and node made is kept, to check what was let go.
 */
export function installBrowserAudio() {
  const asks: Ask[] = []
  const tracks: FakeTrack[] = []
  const contexts: FakeAudioContext[] = []
  const workletNodes: FakeWorkletNode[] = []
  const sources: FakeSourceNode[] = []
  const heldWorklets: Deferred<undefined>[] = []
  let holdWorklet = false

  const getUserMedia = vi.fn((constraints: MediaStreamConstraints) => {
    const answer = deferred<MediaStream>()
    asks.push({ constraints, answer, answered: false })
    return answer.promise
  })
  Object.defineProperty(navigator, 'mediaDevices', {
    configurable: true,
    value: { getUserMedia },
  })
  onTestFinished(() => {
    Reflect.deleteProperty(navigator, 'mediaDevices')
  })

  const addModule = vi.fn<(url: string) => Promise<undefined>>(() => {
    if (!holdWorklet) return Promise.resolve(undefined)
    holdWorklet = false
    const loading = deferred<undefined>()
    heldWorklets.push(loading)
    return loading.promise
  })

  class FakeAudioContext {
    state: AudioContextState = 'running'
    readonly sampleRate = 48_000
    readonly destination = {}
    readonly audioWorklet = { addModule }
    readonly close = vi.fn(() => {
      this.state = 'closed'
      return Promise.resolve()
    })

    constructor() {
      contexts.push(this)
    }
  }

  class FakeWorkletNode {
    readonly port: { postMessage: ReturnType<typeof vi.fn>; onmessage: PortListener | null } = {
      postMessage: vi.fn(),
      onmessage: null,
    }
    readonly connect = vi.fn()
    readonly disconnect = vi.fn()

    constructor() {
      workletNodes.push(this)
    }
  }

  class FakeSourceNode {
    connected = false
    readonly mediaStream: MediaStream
    readonly connect = vi.fn(() => {
      this.connected = true
    })
    readonly disconnect = vi.fn(() => {
      this.connected = false
    })

    constructor(_context: unknown, options: { mediaStream: MediaStream }) {
      this.mediaStream = options.mediaStream
      sources.push(this)
    }
  }

  vi.stubGlobal('AudioContext', FakeAudioContext)
  vi.stubGlobal('AudioWorkletNode', FakeWorkletNode)
  vi.stubGlobal('MediaStreamAudioSourceNode', FakeSourceNode)

  // Silero, without ONNX Runtime: each frame gets the verdict `speech` holds.
  const model = {
    /** Silero's verdict for the next frames: 0.9 is speech, 0.1 is silence. */
    speech: 0.1,
    /** The frame `holdNextFrame` held: `resolve` gives Silero's verdict on it. */
    held: undefined as Deferred<Verdict> | undefined,
    holding: false,
    process: vi.fn<(frame: Float32Array) => Promise<Verdict>>((): Promise<Verdict> => {
      const verdict: Verdict = { isSpeech: model.speech, notSpeech: 1 - model.speech }
      if (!model.holding) return Promise.resolve(verdict)
      model.holding = false
      const waiting = deferred<Verdict>()
      model.held = waiting
      return waiting.promise
    }),
    reset_state: vi.fn(),
    release: vi.fn(() => Promise.resolve()),
  }
  vi.spyOn(Silero, 'new').mockImplementation(() => Promise.resolve(model))
  // vad-web logs every step with console.log.
  vi.spyOn(console, 'log').mockImplementation(() => undefined)

  /** One frame through the newest worklet, as the microphone would send it. */
  function frame(): Promise<unknown> {
    const node = workletNodes.at(-1)
    const listener = node?.port.onmessage
    if (!listener) return Promise.resolve()
    const data = new Float32Array(FRAME_SAMPLES).fill(0.25).buffer
    return Promise.resolve(listener({ data: { message: AUDIO_FRAME, data } }))
  }

  const pending = () => asks.filter((ask) => !ask.answered)

  return {
    getUserMedia,
    asks,
    tracks,
    contexts,
    workletNodes,
    sources,
    model,
    addModule,
    /** `getUserMedia` calls still waiting for an answer. */
    pending,
    /** The oldest waiting `getUserMedia` gets a stream; its track comes back. */
    allow(): FakeTrack {
      const ask = pending()[0]
      if (!ask) throw new Error('nobody asked for the microphone')
      const { stream, track } = fakeStream()
      tracks.push(track)
      ask.answered = true
      ask.answer.resolve(stream)
      return track
    },
    /** The oldest waiting `getUserMedia` is refused. */
    refuse(reason: unknown = new DOMException('Permission denied', 'NotAllowedError')) {
      const ask = pending()[0]
      if (!ask) throw new Error('nobody asked for the microphone')
      ask.answered = true
      ask.answer.reject(reason)
    },
    /** The next worklet `addModule` waits for `loadWorklet`. */
    holdWorklet() {
      holdWorklet = true
    },
    /** The worklet held by `holdWorklet` finishes loading. */
    loadWorklet() {
      const loading = heldWorklets.shift()
      if (!loading) throw new Error('no worklet is loading')
      loading.resolve(undefined)
    },
    /** The next frame waits in Silero, until `model.held.resolve` gives its verdict. */
    holdNextFrame() {
      model.holding = true
    },
    frame,
    /** `count` frames, one after another, at Silero's verdict `speech`. */
    async speak(count: number, speech: number) {
      model.speech = speech
      for (let i = 0; i < count; i++) await frame()
    },
    /**
     * A whole utterance, if anything still listens: enough speech to be real, then the silence
     * that ends it (12 frames of speech, 28 of silence, at 32 ms a frame).
     */
    async utterance() {
      await act(async () => {
        model.speech = 0.9
        for (let i = 0; i < 12; i++) await frame()
        model.speech = 0.1
        for (let i = 0; i < 28; i++) await frame()
      })
    },
    /** Tracks nobody stopped. */
    liveTracks: () => tracks.filter((track) => track.readyState === 'live'),
    /** Audio contexts nobody closed. */
    openContexts: () => contexts.filter((context) => context.state !== 'closed'),
  }
}

export type BrowserAudio = ReturnType<typeof installBrowserAudio>
