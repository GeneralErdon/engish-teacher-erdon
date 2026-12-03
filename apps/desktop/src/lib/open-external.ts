import { isTauri } from '@tauri-apps/api/core'
import { openUrl } from '@tauri-apps/plugin-opener'

const PROTOCOLS = new Set(['http:', 'https:', 'mailto:'])

/** Only a web or mail address, written as one from its first character: nothing else leaves. */
function opensOutside(url: string): boolean {
  if (!/^(?:https?:\/\/|mailto:)/i.test(url)) return false
  try {
    return PROTOCOLS.has(new URL(url).protocol)
  } catch {
    return false
  }
}

/**
 * Opens a link of a note outside the app: the system browser or mail app through Tauri's opener
 * in the app (its capability allows http(s) and mailto only), a new tab in a browser. Anything
 * else (`javascript:`, `file:`, relative paths…) opens nothing.
 */
export function openExternal(url: string): void {
  if (!opensOutside(url)) return
  if (isTauri()) {
    openUrl(url).catch((error: unknown) => {
      console.warn('The link could not be opened:', error)
    })
  } else {
    window.open(url, '_blank', 'noopener')
  }
}
