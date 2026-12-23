import { renderHook } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import {
  DESKTOP_UA,
  PHONE_ON_ANOTHER_SERVER,
  READY,
  THIS_PHONE,
  asPhone,
  fakeTauri,
  resetTauri,
  settle,
  unhandledRejections,
  withUserAgent,
} from '@/test/fake-tauri'
import { setVisibility } from '@/test/visibility'

import { setLocalBackend } from './platform'
import { useKeepAwake } from './keep-awake'

/** The browser's Screen Wake Lock: each request gets a sentinel whose release is recorded. */
function fakeWakeLock(refuse = false) {
  const sentinels: { release: ReturnType<typeof vi.fn> }[] = []
  const request = vi.fn((type: WakeLockType) => {
    expect(type).toBe('screen')
    if (refuse) return Promise.reject(new DOMException('Low battery', 'NotAllowedError'))
    const sentinel = { release: vi.fn(() => Promise.resolve()) }
    sentinels.push(sentinel)
    return Promise.resolve(sentinel)
  })
  Object.defineProperty(navigator, 'wakeLock', { configurable: true, value: { request } })
  return { request, sentinels }
}

afterEach(async () => {
  Reflect.deleteProperty(navigator, 'wakeLock')
  await resetTauri()
})

describe('useKeepAwake on the phone app', () => {
  it.each([
    ['this phone', THIS_PHONE],
    ['another server', PHONE_ON_ANOTHER_SERVER],
  ])('asks Android to keep the screen on (%s), and lets it go', async (_case, backend) => {
    const tauri = asPhone(backend, { keep_awake: () => null })
    const wakeLock = fakeWakeLock()

    const { unmount } = renderHook(() => {
      useKeepAwake()
    })
    await settle()

    expect(tauri.invoked('keep_awake')).toEqual([{ on: true }])
    unmount()
    await settle()
    expect(tauri.invoked('keep_awake')).toEqual([{ on: true }, { on: false }])
    // Android's web view has no wake lock for pages: the browser's is not asked.
    expect(wakeLock.request).not.toHaveBeenCalled()
  })

  it('a refused command ends nothing: the call goes on, unhandled rejections none', async () => {
    const rejections = unhandledRejections()
    asPhone(THIS_PHONE, { keep_awake: () => Promise.reject(new Error('no window')) })

    const { unmount } = renderHook(() => {
      useKeepAwake()
    })
    unmount()
    await settle()

    expect(rejections).toEqual([])
  })
})

describe('useKeepAwake elsewhere: the Screen Wake Lock', () => {
  it.each([
    ['the desktop app', READY],
    ['a browser', null],
  ])('holds the screen on in %s while shown, and releases it', async (_case, backend) => {
    const tauri = fakeTauri(backend, { keep_awake: () => null })
    withUserAgent(DESKTOP_UA)
    setLocalBackend(backend)
    const wakeLock = fakeWakeLock()

    const { unmount } = renderHook(() => {
      useKeepAwake()
    })
    await settle()

    expect(wakeLock.request).toHaveBeenCalledTimes(1)
    expect(wakeLock.sentinels[0]?.release).not.toHaveBeenCalled()
    unmount()
    await settle()
    expect(wakeLock.sentinels[0]?.release).toHaveBeenCalledTimes(1)
    expect(tauri.invoked('keep_awake')).toEqual([])
  })

  it('asks again when the page comes back: the browser drops the lock when it is hidden', async () => {
    withUserAgent(DESKTOP_UA)
    const wakeLock = fakeWakeLock()
    renderHook(() => {
      useKeepAwake()
    })
    await settle()

    setVisibility('hidden')
    await settle()
    expect(wakeLock.request).toHaveBeenCalledTimes(1)
    setVisibility('visible')
    await settle()

    expect(wakeLock.request).toHaveBeenCalledTimes(2)
  })

  it('stops asking once it is no longer shown', async () => {
    withUserAgent(DESKTOP_UA)
    const wakeLock = fakeWakeLock()
    const { unmount } = renderHook(() => {
      useKeepAwake()
    })
    await settle()
    unmount()

    setVisibility('hidden')
    setVisibility('visible')
    await settle()

    expect(wakeLock.request).toHaveBeenCalledTimes(1)
  })

  it('a lock granted after the call ended is released at once', async () => {
    withUserAgent(DESKTOP_UA)
    let grant: (sentinel: { release: () => Promise<void> }) => void = () => undefined
    const release = vi.fn(() => Promise.resolve())
    Object.defineProperty(navigator, 'wakeLock', {
      configurable: true,
      value: {
        request: () =>
          new Promise((resolve) => {
            grant = resolve
          }),
      },
    })
    const { unmount } = renderHook(() => {
      useKeepAwake()
    })
    unmount()

    grant({ release })
    await settle()

    expect(release).toHaveBeenCalledTimes(1)
  })

  it('a refused lock, or none at all, is no error', async () => {
    const rejections = unhandledRejections()
    withUserAgent(DESKTOP_UA)
    const refused = fakeWakeLock(true)
    const first = renderHook(() => {
      useKeepAwake()
    })
    await settle()
    first.unmount()
    expect(refused.request).toHaveBeenCalledTimes(1)

    Reflect.deleteProperty(navigator, 'wakeLock')
    const second = renderHook(() => {
      useKeepAwake()
    })
    await settle()
    second.unmount()
    await settle()

    expect(rejections).toEqual([])
  })
})
