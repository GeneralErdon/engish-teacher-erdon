import { microphonePrompt } from '@/lib/audio/permission'

/**
 * How long the app has to be back in front once the microphone's prompt closes, before it counts
 * as left.
 */
const BACK_FROM_PROMPT_MS = 1000

/**
 * Calls `onLeave` when the learner leaves the app, and `onReturn` when they come back. Android's
 * own question for the microphone hides the app too: that is not leaving.
 *
 * Returns the function that stops watching.
 */
export function watchLeaving(onLeave: () => void, onReturn?: () => void): () => void {
  let left = false
  let stopped = false
  let check: ReturnType<typeof setTimeout> | undefined
  const look = () => {
    clearTimeout(check)
    if (document.visibilityState === 'hidden') {
      if (left) return
      const prompt = microphonePrompt()
      if (prompt) {
        // Looked at again once it is answered.
        void prompt.then(() => {
          if (stopped) return
          clearTimeout(check)
          check = setTimeout(look, BACK_FROM_PROMPT_MS)
        })
        return
      }
      left = true
      onLeave()
    } else if (left) {
      left = false
      onReturn?.()
    }
  }
  document.addEventListener('visibilitychange', look)
  return () => {
    stopped = true
    clearTimeout(check)
    document.removeEventListener('visibilitychange', look)
  }
}
