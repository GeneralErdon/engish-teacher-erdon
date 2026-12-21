import { isTauri } from '@tauri-apps/api/core'
import { afterEach, describe, expect, it, vi } from 'vitest'

import {
  ANDROID_UA,
  ANOTHER_SERVER,
  DESKTOP_UA,
  FAILED,
  PHONE_ON_ANOTHER_SERVER,
  READY,
  STARTING,
  THIS_PHONE,
  withUserAgent,
  withoutToken,
} from '@/test/fake-tauri'

import {
  type BackendContext,
  backendToken,
  backendUrl,
  inApp,
  localBackend,
  normalizeServer,
  onPhone,
  onThisPhone,
  resolveBackendUrl,
  saveServer,
  savedServer,
  setLocalBackend,
} from './platform'

// Only `isTauri` is faked: the local backend's module still finds the real `invoke`.
vi.mock('@tauri-apps/api/core', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@tauri-apps/api/core')>()),
  isTauri: vi.fn(() => false),
}))

afterEach(() => {
  setLocalBackend(null)
})

const browser: BackendContext = {
  saved: undefined,
  configured: undefined,
  inTauri: false,
  origin: 'https://tutor.home.lan',
  local: null,
}

describe('resolveBackendUrl', () => {
  it("uses the page's origin in a browser: the api or the dev server's proxy serves it", () => {
    expect(resolveBackendUrl(browser)).toBe('https://tutor.home.lan')
  })

  it('talks to the local api from the app', () => {
    expect(resolveBackendUrl({ ...browser, inTauri: true })).toBe('http://localhost:8080')
  })

  it('lets VITE_BACKEND_URL override the defaults, without a trailing slash', () => {
    const ctx = { ...browser, inTauri: true, configured: 'http://192.168.1.10:8080/' }

    expect(resolveBackendUrl(ctx)).toBe('http://192.168.1.10:8080')
  })

  it('puts the server saved in the app above everything', () => {
    const ctx = {
      ...browser,
      inTauri: true,
      configured: 'http://homelab:8080',
      saved: 'http://192.168.0.111:8080',
    }

    expect(resolveBackendUrl(ctx)).toBe('http://192.168.0.111:8080')
  })
})

describe('resolveBackendUrl in the all-in-one app', () => {
  const app: BackendContext = { ...browser, inTauri: true }

  it('talks to the api Tauri started, on the port Tauri picked', () => {
    expect(resolveBackendUrl({ ...app, local: READY })).toBe('http://127.0.0.1:43123')
  })

  it('talks to the other server chosen in Settings → Backend', () => {
    expect(resolveBackendUrl({ ...app, local: ANOTHER_SERVER })).toBe('http://192.168.0.111:8080')
  })

  it('drops a trailing slash from the address Tauri reports', () => {
    const server = { ...ANOTHER_SERVER, server: 'http://192.168.0.111:8080/' }

    expect(resolveBackendUrl({ ...app, local: server })).toBe('http://192.168.0.111:8080')
  })

  it.each([STARTING, FAILED])(
    'falls back to the local api while there is no URL ($state)',
    (local) => {
      expect(resolveBackendUrl({ ...app, local })).toBe('http://localhost:8080')
    },
  )

  it("follows Tauri's choice over a server saved on this device or set at build time", () => {
    const ctx: BackendContext = {
      ...app,
      saved: 'http://192.168.0.50:8080',
      configured: 'http://homelab:8080',
      local: READY,
    }

    expect(resolveBackendUrl(ctx)).toBe('http://127.0.0.1:43123')
    expect(resolveBackendUrl({ ...ctx, local: ANOTHER_SERVER })).toBe('http://192.168.0.111:8080')
  })
})

describe('backendUrl', () => {
  it('reads the build-time configuration and the runtime', () => {
    vi.stubEnv('VITE_BACKEND_URL', 'http://homelab:8080/')

    expect(backendUrl()).toBe('http://homelab:8080')
  })

  it('uses the local api inside the app', () => {
    vi.mocked(isTauri).mockReturnValueOnce(true)

    expect(backendUrl()).toBe('http://localhost:8080')
  })

  it("uses the page's origin in a browser", () => {
    expect(backendUrl()).toBe(window.location.origin)
  })

  it('uses the server saved on this device', () => {
    saveServer('http://192.168.0.111:8080')

    expect(backendUrl()).toBe('http://192.168.0.111:8080')
    saveServer(null)
    expect(savedServer()).toBeUndefined()
  })

  it('knows when it runs as the installed app', () => {
    vi.mocked(isTauri).mockReturnValueOnce(true)

    expect(inApp()).toBe(true)
    expect(inApp()).toBe(false)
  })
})

describe('the local backend', () => {
  it('is unknown until main.tsx reads it from Tauri', () => {
    expect(localBackend()).toBeNull()
  })

  it('is what main.tsx read from Tauri, and gives the api its URL', () => {
    vi.mocked(isTauri).mockReturnValue(true)
    saveServer('http://192.168.0.50:8080')

    setLocalBackend(READY)

    expect(localBackend()).toEqual(READY)
    expect(backendUrl()).toBe('http://127.0.0.1:43123')
    expect(inApp()).toBe(true)
  })

  it('gives the other server once it is the choice', () => {
    vi.mocked(isTauri).mockReturnValue(true)

    setLocalBackend(ANOTHER_SERVER)

    expect(backendUrl()).toBe('http://192.168.0.111:8080')
  })

  it("leaves the client and phone apps to today's rules", () => {
    vi.mocked(isTauri).mockReturnValue(true)

    setLocalBackend(null)

    expect(localBackend()).toBeNull()
    expect(backendUrl()).toBe('http://localhost:8080')
    saveServer('http://192.168.0.111:8080')
    expect(backendUrl()).toBe('http://192.168.0.111:8080')
  })
})

describe('the saved server', () => {
  it('survives storage that is unavailable', () => {
    const blocked = () => {
      throw new DOMException('blocked', 'SecurityError')
    }
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(blocked)
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(blocked)

    saveServer('http://192.168.0.111:8080')

    expect(savedServer()).toBeUndefined()
  })
})

describe('normalizeServer', () => {
  it.each([
    ['192.168.0.111:8080', 'http://192.168.0.111:8080'],
    ['  http://tutor.lan:8080/  ', 'http://tutor.lan:8080'],
    ['https://tutor.example/voice/', 'https://tutor.example/voice'],
    ['HTTP://Tutor.LAN', 'http://tutor.lan'],
  ])('%s → %s', (input, url) => {
    expect(normalizeServer(input)).toBe(url)
  })

  it.each(['', '   ', 'ftp://tutor.lan', 'http://', 'not a server at all'])(
    'rejects %j',
    (input) => {
      expect(normalizeServer(input)).toBeUndefined()
    },
  )
})

describe('resolveBackendUrl in the phone app', () => {
  const app: BackendContext = { ...browser, inTauri: true }

  it("talks to the api inside the app, on the port it picked, like this computer's", () => {
    expect(resolveBackendUrl({ ...app, local: THIS_PHONE })).toBe('http://127.0.0.1:43123')
  })

  it('never to a server saved by an older client app on this phone', () => {
    const ctx = { ...app, local: THIS_PHONE, saved: 'http://192.168.0.111:8080' }

    expect(resolveBackendUrl(ctx)).toBe('http://127.0.0.1:43123')
  })

  it('waits on the default address while its api has none yet', () => {
    const starting = { ...THIS_PHONE, state: 'starting' as const, url: null, token: null }

    expect(resolveBackendUrl({ ...app, local: starting })).toBe('http://localhost:8080')
  })

  it('talks to the other server chosen on the phone', () => {
    expect(resolveBackendUrl({ ...app, local: PHONE_ON_ANOTHER_SERVER })).toBe(
      'http://192.168.0.111:8080',
    )
  })
})

describe('onPhone: the phone app, whichever backend it uses', () => {
  it('is the phone app: the Android web view, with a backend Tauri reports', () => {
    withUserAgent(ANDROID_UA)
    setLocalBackend(THIS_PHONE)
    expect(onPhone()).toBe(true)

    setLocalBackend(PHONE_ON_ANOTHER_SERVER)
    expect(onPhone()).toBe(true)
  })

  it('is not the client app on Android, which has no backend of its own', () => {
    withUserAgent(ANDROID_UA)
    setLocalBackend(null)

    expect(onPhone()).toBe(false)
  })

  it('is not the desktop app', () => {
    withUserAgent(DESKTOP_UA)
    setLocalBackend(READY)

    expect(onPhone()).toBe(false)
  })
})

describe('onThisPhone: the api inside the phone app is in use', () => {
  it('is true on "This phone" only', () => {
    withUserAgent(ANDROID_UA)
    setLocalBackend(THIS_PHONE)
    expect(onThisPhone()).toBe(true)

    setLocalBackend(PHONE_ON_ANOTHER_SERVER)
    expect(onThisPhone()).toBe(false)
  })

  it('is false on desktop, in the client app and in a browser', () => {
    for (const backend of [READY, ANOTHER_SERVER, null]) {
      setLocalBackend(backend)
      expect(onThisPhone()).toBe(false)
    }
  })
})

describe('backendToken', () => {
  it("is this launch's token on the phone", () => {
    setLocalBackend(THIS_PHONE)

    expect(backendToken()).toBe('fake-token-0123')
  })

  it('is null on desktop, on another server, in a browser, and when the backend omits it', () => {
    for (const backend of [READY, PHONE_ON_ANOTHER_SERVER, null, withoutToken(READY)]) {
      setLocalBackend(backend)
      expect(backendToken()).toBeNull()
    }
  })
})
