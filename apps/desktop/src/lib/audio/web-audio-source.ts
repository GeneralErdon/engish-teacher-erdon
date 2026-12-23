import { openMicrophone } from './permission'
import type { AudioSource } from './source'

const WORKLET_URL = '/pcm-recorder.worklet.js'

/** `getUserMedia` + an AudioWorklet that turns the microphone into PCM16 frames. */
export function createWebAudioSource(workletUrl = WORKLET_URL): AudioSource {
  let stream: MediaStream | undefined
  let context: AudioContext | undefined

  const stop = async () => {
    for (const track of stream?.getTracks() ?? []) track.stop()
    const open = context
    stream = undefined
    context = undefined
    await open?.close()
  }

  return {
    async start(onFrame) {
      try {
        stream = await openMicrophone()
        context = new AudioContext()
        await context.audioWorklet.addModule(workletUrl)
        const recorder = new AudioWorkletNode(context, 'pcm-recorder')
        recorder.port.onmessage = (event: MessageEvent<ArrayBuffer>) => {
          onFrame(event.data)
        }
        context.createMediaStreamSource(stream).connect(recorder)
      } catch (error) {
        await stop()
        throw error
      }
    },
    stop,
  }
}
