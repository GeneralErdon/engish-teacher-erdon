import { invoke } from '@tauri-apps/api/core'
import { useEffect } from 'react'

import { onPhone } from './platform'

/** The browser's screen wake lock. The browser drops it whenever the page is hidden. */
function lockScreen(): () => void {
  let released = false
  let lock: WakeLockSentinel | undefined
  const acquire = async () => {
    // Undefined in older browsers and outside secure contexts.
    if (document.visibilityState === 'hidden' || !('wakeLock' in navigator)) return
    const acquired = await navigator.wakeLock.request('screen')
    if (released) await acquired.release()
    else lock = acquired
  }
  const tryAcquire = () => {
    // Refused on a low battery, say: the call goes on, the screen may turn off.
    acquire().catch(() => undefined)
  }
  tryAcquire()
  document.addEventListener('visibilitychange', tryAcquire)
  return () => {
    released = true
    document.removeEventListener('visibilitychange', tryAcquire)
    lock?.release().catch(() => undefined)
  }
}

/** The phone app asks Android: its web view has no wake lock for pages. */
function keepPhoneAwake(on: boolean) {
  invoke('keep_awake', { on }).catch(() => undefined)
}

/** The screen stays on while the component is shown. */
export function useKeepAwake() {
  useEffect(() => {
    if (!onPhone()) return lockScreen()
    keepPhoneAwake(true)
    return () => {
      keepPhoneAwake(false)
    }
  }, [])
}
