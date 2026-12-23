let prompt: Promise<unknown> | null = null

/**
 * The prompt for the microphone, while it is up. Android covers the app with it, which may look
 * as if the learner had left.
 */
export function microphonePrompt(): Promise<unknown> | null {
  return prompt
}

/** `getUserMedia` for the microphone, as a call and push-to-talk want it. */
export async function openMicrophone(): Promise<MediaStream> {
  // Undefined outside secure contexts: the microphone needs HTTPS or localhost.
  if (!(navigator.mediaDevices as MediaDevices | undefined)) {
    throw new Error('the microphone needs HTTPS or localhost')
  }
  const asking = navigator.mediaDevices.getUserMedia({
    audio: {
      channelCount: 1,
      echoCancellation: true,
      noiseSuppression: true,
      autoGainControl: true,
    },
  })
  const settled = asking.then(
    () => undefined,
    () => undefined,
  )
  prompt = settled
  try {
    return await asking
  } finally {
    if (prompt === settled) prompt = null
  }
}

/** Asks for the microphone and lets it go: the next `openMicrophone` finds it allowed. */
export async function askForMicrophone(): Promise<void> {
  const stream = await openMicrophone()
  for (const track of stream.getTracks()) track.stop()
}
