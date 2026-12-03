import { isTauri } from '@tauri-apps/api/core'
import { openUrl } from '@tauri-apps/plugin-opener'
import { afterEach, beforeEach, describe, expect, it, vi, type MockInstance } from 'vitest'

import { openExternal } from './open-external'

vi.mock('@tauri-apps/api/core', () => ({ isTauri: vi.fn(() => false) }))
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn(() => Promise.resolve()) }))

const ALLOWED = [
  'https://dictionary.cambridge.org/dictionary/english/went',
  'http://192.168.0.10:8080/notes/week-49',
  'mailto:tutor@example.com',
]

/** Nothing a note can link to opens outside the app but http(s) and mail. */
const REFUSED = [
  'javascript:alert(1)',
  'JavaScript:alert(1)',
  ' javascript:alert(1)',
  'java\tscript:alert(1)',
  'vbscript:msgbox(1)',
  'file:///etc/passwd',
  'data:text/html,<script>alert(1)</script>',
  'ftp://example.com/notes.md',
  'tel:+34600000000',
  'tauri://localhost/',
  'notes/plan.md',
  '../Weekly plan.md',
  '/library/Weekly%20plan.md',
  '//example.com/phish',
  '#heading',
  '',
  // Written as a web address, but not one: no host, a space in it, an unclosed IPv6 bracket.
  'http://',
  'https://exa mple.com/',
  'http://[::1/notes',
]

let browserOpen: MockInstance<typeof window.open>

type RejectionListener = (reason: unknown) => void
/** Node's `process` (under jsdom): it reports a promise rejection that nothing handled. */
const node = (
  globalThis as unknown as {
    process: {
      on: (event: 'unhandledRejection', listener: RejectionListener) => void
      off: (event: 'unhandledRejection', listener: RejectionListener) => void
    }
  }
).process

beforeEach(() => {
  vi.mocked(isTauri).mockReturnValue(false)
  vi.mocked(openUrl).mockClear()
  vi.mocked(openUrl).mockResolvedValue(undefined)
  browserOpen = vi.spyOn(window, 'open').mockReturnValue(null)
})

afterEach(() => {
  vi.mocked(isTauri).mockReturnValue(false)
})

describe('openExternal in the desktop app', () => {
  beforeEach(() => {
    vi.mocked(isTauri).mockReturnValue(true)
  })

  it.each(ALLOWED)('opens %s through the system opener', (url) => {
    openExternal(url)

    expect(openUrl).toHaveBeenCalledTimes(1)
    expect(openUrl).toHaveBeenCalledWith(url)
    expect(browserOpen).not.toHaveBeenCalled()
  })

  it.each(REFUSED)('opens nothing for %j', (url) => {
    openExternal(url)

    expect(openUrl).not.toHaveBeenCalled()
    expect(browserOpen).not.toHaveBeenCalled()
  })

  it('keeps a refusal from the opener to itself: nothing is thrown or left unhandled', async () => {
    vi.mocked(openUrl).mockRejectedValueOnce(new Error('Not allowed to open url'))
    const unhandled = vi.fn()
    node.on('unhandledRejection', unhandled)
    try {
      expect(() => {
        openExternal(ALLOWED[0] ?? '')
      }).not.toThrow()
      await new Promise((resolve) => setTimeout(resolve, 20))

      expect(openUrl).toHaveBeenCalledTimes(1)
      expect(unhandled).not.toHaveBeenCalled()
    } finally {
      node.off('unhandledRejection', unhandled)
    }
  })
})

describe('openExternal in a browser', () => {
  it.each(ALLOWED)('opens %s in a new tab, without access to this page', (url) => {
    openExternal(url)

    expect(browserOpen).toHaveBeenCalledTimes(1)
    expect(browserOpen).toHaveBeenCalledWith(url, '_blank', 'noopener')
    expect(openUrl).not.toHaveBeenCalled()
  })

  it.each(REFUSED)('opens nothing for %j', (url) => {
    openExternal(url)

    expect(browserOpen).not.toHaveBeenCalled()
    expect(openUrl).not.toHaveBeenCalled()
  })
})
