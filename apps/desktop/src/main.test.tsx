import { act, screen, waitFor } from '@testing-library/react'
import type { Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { fakeApi } from '@/test/fake-api'
import { ANOTHER_SERVER, READY, STARTING, fakeTauri, resetTauri, settle } from '@/test/fake-tauri'

/**
 * main.tsx's start: read the local backend from Tauri, then load the app. The api client fixes
 * its address when it loads (`lib/api/client.ts`), so it must load after the read. Each test runs
 * main.tsx again, as a page load does.
 *
 * Only the first load of this file can check where requests go: the router's code-split route
 * chunks survive `vi.resetModules()`, and keep the api client they were first loaded with. The
 * address for each choice is `resolveBackendUrl`'s, tested in `lib/platform.test.ts`.
 */

/** The React roots main.tsx creates, to unmount after each test. */
const roots = vi.hoisted(() => [] as Root[])

vi.mock('react-dom/client', async (importOriginal) => {
  const actual = await importOriginal<typeof import('react-dom/client')>()
  return {
    ...actual,
    createRoot: (...args: Parameters<typeof actual.createRoot>) => {
      const root = actual.createRoot(...args)
      roots.push(root)
      return root
    },
  }
})

beforeEach(() => {
  vi.resetModules()
  document.body.innerHTML = '<div id="root"></div>'
})

afterEach(async () => {
  act(() => {
    for (const root of roots.splice(0)) root.unmount()
  })
  await resetTauri()
})

/** Loads the page: main.tsx, against `api`. */
async function load(api = fakeApi()) {
  vi.stubGlobal('fetch', api.fetch)
  await import('./main')
  return api
}

/** The origins the page sent requests to. */
function origins(api: ReturnType<typeof fakeApi>) {
  return [...new Set(api.fetch.mock.calls.map(([request]) => new URL(request.url).origin))]
}

const home = () => screen.findByRole('heading', { name: /speak english with confidence/i })

describe('main.tsx', () => {
  // First: the only test that may look at request origins (see above).
  it('the all-in-one app: the api client talks to the api Tauri started', async () => {
    fakeTauri(READY)

    const api = await load()

    expect(await home()).toBeInTheDocument()
    await waitFor(() => {
      expect(api.requests).not.toEqual([])
    })
    expect(origins(api)).toEqual(['http://127.0.0.1:43123'])
  })

  it('the all-in-one app while its api starts: Starting, and no request anywhere', async () => {
    const tauri = fakeTauri(STARTING)

    const api = await load()

    expect(await screen.findByRole('status')).toHaveTextContent('Starting voice-tutor…')
    await waitFor(() => {
      expect(tauri.listeners('local-backend')).toBe(1)
    })
    await settle()
    expect(api.requests).toEqual([])
  })

  it('the all-in-one app on another server: the app, without waiting', async () => {
    const tauri = fakeTauri(ANOTHER_SERVER)

    await load()

    expect(await home()).toBeInTheDocument()
    // Reads only (the gate may read again once it listens): nothing switched or restarted.
    expect(new Set(tauri.calls.map((call) => call.cmd))).toEqual(new Set(['local_backend']))
  })

  it('the client app: the app, after one question to Tauri it cannot answer', async () => {
    vi.stubGlobal('isTauri', true)
    const tauri = fakeTauri(null)

    await load()

    expect(await home()).toBeInTheDocument()
    await settle()
    expect(tauri.calls.map((call) => call.cmd)).toEqual(['local_backend'])
    expect(tauri.listeners('local-backend')).toBe(0)
  })

  it('a browser, without Tauri: the app', async () => {
    await load()

    expect(await home()).toBeInTheDocument()
  })
})
