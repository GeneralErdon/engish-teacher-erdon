import { act } from '@testing-library/react'
import { onTestFinished } from 'vitest'

/**
 * The page is shown or hidden (the app goes to the background), as the browser tells it:
 * `visibilityState`, `hidden`, then `visibilitychange`. jsdom's own (visible) document comes back
 * when the test ends.
 */
export function setVisibility(state: DocumentVisibilityState) {
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => state })
  Object.defineProperty(document, 'hidden', { configurable: true, get: () => state === 'hidden' })
  onTestFinished(() => {
    Reflect.deleteProperty(document, 'visibilityState')
    Reflect.deleteProperty(document, 'hidden')
  })
  act(() => {
    document.dispatchEvent(new Event('visibilitychange'))
  })
}
