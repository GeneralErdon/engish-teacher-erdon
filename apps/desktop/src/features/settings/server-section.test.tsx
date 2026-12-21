import { QueryClientProvider } from '@tanstack/react-query'
import { isTauri } from '@tauri-apps/api/core'
import { act, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { createAppQueryClient } from '@/app/query-client'
import type { LocalBackend } from '@/lib/local-backend'
import { reloadApp, saveServer, savedServer, setLocalBackend } from '@/lib/platform'
import { fakeApi } from '@/test/fake-api'
import {
  ANOTHER_SERVER,
  FAILED,
  LOG_DIR,
  READY,
  PHONE_ON_ANOTHER_SERVER,
  STARTING,
  THIS_PHONE,
  asPhone,
  deferred,
  fakeTauri,
  resetTauri,
  settle,
  unhandledRejections,
} from '@/test/fake-tauri'
import { renderApp } from '@/test/render-app'

import { ServerSection } from './server-section'

// Only `isTauri` is faked: the local backend's commands go through the real `invoke`, to mockIPC.
vi.mock('@tauri-apps/api/core', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@tauri-apps/api/core')>()),
  isTauri: vi.fn(() => false),
}))
vi.mock('@/lib/platform', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/lib/platform')>()),
  reloadApp: vi.fn(),
}))

afterEach(resetTauri)

async function backendSection(api = fakeApi()) {
  const view = renderApp('/settings', api)
  const heading = await screen.findByRole('heading', { name: 'Backend' })
  const card = heading.closest('[data-slot="card"]')
  if (!(card instanceof HTMLElement)) throw new Error('no card')
  return { ...view, section: within(card) }
}

function asApp() {
  vi.mocked(isTauri).mockReturnValue(true)
}

type Commands = NonNullable<Parameters<typeof fakeTauri>[1]>

/**
 * The all-in-one app, whose local backend main.tsx read as `backend` before the app loaded;
 * `commands` replaces some of Tauri's commands.
 */
function asAllInOne(backend: LocalBackend, commands: Commands = {}) {
  asApp()
  setLocalBackend(backend)
  return fakeTauri(backend, commands)
}

/** How Tauri answers a command that fails: with the error's text. */
function refused(reason: string) {
  // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors
  return () => Promise.reject(reason)
}

/**
 * The commands Tauri had been asked for when the app reloaded: a reload before the switch would
 * start the app again on the old choice.
 */
function commandsAtReload(tauri: ReturnType<typeof fakeTauri>) {
  const seen: string[] = []
  vi.mocked(reloadApp).mockImplementation(() => {
    seen.push(...tauri.calls.map((call) => call.cmd))
  })
  return seen
}

/** The URLs the page fetched, in order. */
function fetched(api: ReturnType<typeof fakeApi>) {
  return api.fetch.mock.calls.map(([request]) => request.url)
}

/** Where the all-in-one app keeps its engines (`VT_LOCAL_ENGINES_DIR`). */
const ENGINES_DIR = '/usr/lib/voice-tutor/engines'

/**
 * `EngineSupervisor`'s messages for an engine it gave up (Review Focus 2): they name the binary
 * and the log file.
 */
const ENGINE_FAILURES = {
  recognition:
    `recognition could not start (${ENGINES_DIR}/whisper/whisper-server): [Errno 8] Exec ` +
    `format error. See ${LOG_DIR}/recognition.log.`,
  router:
    `router exited with status 127 (${ENGINES_DIR}/llama/llama-server). See ` +
    `${LOG_DIR}/router.log.`,
} as const

/** How Settings → Backend names each engine of `GET /v1/system`. */
const ENGINE_NAMES = { recognition: 'Speech recognition', router: 'Voice and local chat' } as const

/** `GET /v1/system` with `engine` given up, and the other one running. */
function withFailed(engine: 'recognition' | 'router') {
  const api = fakeApi()
  api.system = {
    ...api.system,
    engines: api.system.engines.map((status) =>
      status.engine === engine
        ? { engine, state: 'failed', message: ENGINE_FAILURES[engine] }
        : status,
    ),
  }
  return api
}

/**
 * The innermost element whose text, across its children and with spaces collapsed, matches
 * `pattern` (a string: equals it). "Speech recognition: <b>running</b>" reads as one line.
 */
function line(pattern: string | RegExp) {
  const matches = (element: Element) => {
    const text = element.textContent.replace(/\s+/g, ' ').trim()
    return typeof pattern === 'string' ? text === pattern : pattern.test(text)
  }
  return (_content: string, element: Element | null) =>
    element !== null && matches(element) && Array.from(element.children).every((c) => !matches(c))
}

/** No engine state shows, and none was asked for. */
async function expectNoEngines(
  section: Pick<typeof screen, 'queryByText'>,
  api: ReturnType<typeof fakeApi>,
) {
  await act(settle)
  expect(section.queryByText(line(/^Speech recognition:/))).not.toBeInTheDocument()
  expect(section.queryByText(line(/^Voice and local chat:/))).not.toBeInTheDocument()
  expect(api.calls('GET /v1/system')).toBe(0)
}

describe('Backend settings', () => {
  it('in a browser, only shows the server the page came from', async () => {
    const { section } = await backendSection()

    expect(section.getByText(window.location.origin)).toBeInTheDocument()
    expect(section.queryByLabelText('Server address')).not.toBeInTheDocument()
  })

  it('in the app, checks a server on the network, saves it and reloads', async () => {
    asApp()
    const { section, user } = await backendSection()
    expect(section.getByText('http://localhost:8080')).toBeInTheDocument()

    await user.type(section.getByLabelText('Server address'), '192.168.0.111:8080{Enter}')

    expect(savedServer()).toBe('http://192.168.0.111:8080')
    expect(reloadApp).toHaveBeenCalledOnce()
  })

  it('says what to type when the address is not one', async () => {
    asApp()
    const { section, user } = await backendSection()

    await user.type(section.getByLabelText('Server address'), 'ftp://nope{Enter}')

    expect(section.getByRole('alert')).toHaveTextContent('like 192.168.0.10:8080')
    expect(section.getByLabelText('Server address')).toHaveAttribute('aria-invalid', 'true')
    expect(reloadApp).not.toHaveBeenCalled()
  })

  it.each([
    ['an error', () => Response.json({ detail: 'no' }, { status: 503 })],
    ['nothing', () => Promise.reject(new TypeError('Failed to fetch'))],
  ])('keeps the current server when the new one answers %s', async (_, health) => {
    asApp()
    const { section, user } = await backendSection(fakeApi({ health }))

    await user.type(section.getByLabelText('Server address'), 'http://192.168.0.111:8080')
    await user.click(section.getByRole('button', { name: 'Check and use' }))

    expect(await section.findByRole('alert')).toHaveTextContent(
      'No tutor answered at http://192.168.0.111:8080',
    )
    expect(savedServer()).toBeUndefined()
    expect(section.getByRole('button', { name: 'Check and use' })).toBeEnabled()
  })

  it('goes back to this computer', async () => {
    asApp()
    saveServer('http://192.168.0.111:8080')
    const { section, user } = await backendSection()
    expect(section.getByLabelText('Server address')).toHaveValue('http://192.168.0.111:8080')

    await user.click(section.getByRole('button', { name: /this computer/i }))

    expect(savedServer()).toBeUndefined()
    expect(reloadApp).toHaveBeenCalledOnce()
  })
})

describe('Backend settings in the all-in-one app', () => {
  it('offers this computer, running, or another server', async () => {
    asAllInOne(READY)
    const { section } = await backendSection()

    const choice = within(section.getByRole('radiogroup', { name: 'Backend' }))
    expect(choice.getByRole('radio', { name: 'This computer' })).toBeChecked()
    expect(choice.getByRole('radio', { name: 'Another server' })).not.toBeChecked()
    expect(section.getByText('Running')).toBeInTheDocument()
  })

  it('checks another server, switches to it through Tauri, then reloads', async () => {
    const tauri = asAllInOne(READY)
    const atReload = commandsAtReload(tauri)
    const api = fakeApi()
    const { section, user } = await backendSection(api)

    await user.click(section.getByRole('radio', { name: 'Another server' }))
    // Choosing it is not switching yet: there is no address to switch to.
    expect(tauri.invoked('use_another_server')).toEqual([])
    expect(reloadApp).not.toHaveBeenCalled()

    await user.type(section.getByLabelText('Server address'), '192.168.0.111:8080')
    await user.click(section.getByRole('button', { name: 'Check and use' }))

    await waitFor(() => {
      expect(reloadApp).toHaveBeenCalledOnce()
    })
    expect(fetched(api)).toContain('http://192.168.0.111:8080/healthz')
    expect(tauri.invoked('use_another_server')).toEqual([{ server: 'http://192.168.0.111:8080' }])
    expect(atReload).toContain('use_another_server')
  })

  it.each([
    ['an error', () => Response.json({ detail: 'no' }, { status: 503 })],
    ['nothing', () => Promise.reject(new TypeError('Failed to fetch'))],
  ])('stays on this computer when the other server answers %s', async (_, health) => {
    const tauri = asAllInOne(READY)
    const { section, user } = await backendSection(fakeApi({ health }))

    await user.click(section.getByRole('radio', { name: 'Another server' }))
    await user.type(section.getByLabelText('Server address'), 'http://192.168.0.111:8080')
    await user.click(section.getByRole('button', { name: 'Check and use' }))

    expect(await section.findByRole('alert')).toHaveTextContent(
      'No tutor answered at http://192.168.0.111:8080',
    )
    expect(tauri.invoked('use_another_server')).toEqual([])
    expect(reloadApp).not.toHaveBeenCalled()
    expect(section.getByRole('button', { name: 'Check and use' })).toBeEnabled()
  })

  it('shows the other server in use, and this computer stopped', async () => {
    asAllInOne(ANOTHER_SERVER)
    const { section } = await backendSection()

    expect(section.getByRole('radio', { name: 'Another server' })).toBeChecked()
    expect(section.getByRole('radio', { name: 'This computer' })).not.toBeChecked()
    expect(section.getByText('Stopped')).toBeInTheDocument()
    expect(section.getByLabelText('Server address')).toHaveValue('http://192.168.0.111:8080')
  })

  it('goes back to this computer through Tauri, then reloads', async () => {
    const tauri = asAllInOne(ANOTHER_SERVER)
    const atReload = commandsAtReload(tauri)
    const { section, user } = await backendSection()

    await user.click(section.getByRole('radio', { name: 'This computer' }))

    await waitFor(() => {
      expect(reloadApp).toHaveBeenCalledOnce()
    })
    expect(tauri.invoked('use_this_computer')).toHaveLength(1)
    expect(atReload).toContain('use_this_computer')
  })

  it.each([
    { backend: STARTING, label: 'Starting…' },
    { backend: FAILED, label: 'Failed' },
  ])("shows this computer's state: $label", ({ backend, label }) => {
    // Through the app, the Starting and Failed screens stand in front of Settings.
    asAllInOne(backend)
    vi.stubGlobal('fetch', fakeApi().fetch)

    render(
      <QueryClientProvider client={createAppQueryClient()}>
        <ServerSection />
      </QueryClientProvider>,
    )

    expect(screen.getByRole('radio', { name: 'This computer' })).toBeChecked()
    expect(screen.getByText(label)).toBeInTheDocument()
  })
})

describe("Backend settings in the all-in-one app: this computer's engines", () => {
  it('shows each engine running', async () => {
    asAllInOne(READY)
    const api = fakeApi()
    const { section } = await backendSection(api)

    expect(await section.findByText(line('Speech recognition: running'))).toBeInTheDocument()
    expect(section.getByText(line('Voice and local chat: running'))).toBeInTheDocument()
    expect(section.queryByRole('alert')).not.toBeInTheDocument()
    expect(api.calls('GET /v1/system')).toBeGreaterThan(0)
  })

  it.each(['recognition', 'router'] as const)(
    'says why the %s engine failed, as an alert',
    async (engine) => {
      asAllInOne(READY)
      const { section } = await backendSection(withFailed(engine))

      expect(await section.findByText(line(`${ENGINE_NAMES[engine]}: failed`))).toBeInTheDocument()
      const alerts = section.getAllByRole('alert')
      expect(alerts).toHaveLength(1)
      expect(alerts[0]).toHaveTextContent(ENGINE_FAILURES[engine])
      const other = engine === 'recognition' ? 'router' : 'recognition'
      expect(section.getByText(line(`${ENGINE_NAMES[other]}: running`))).toBeInTheDocument()
    },
  )

  it('shows no engines while another server is in use, and does not ask for them', async () => {
    asAllInOne(ANOTHER_SERVER)
    const api = fakeApi()
    const { section } = await backendSection(api)

    await expectNoEngines(section, api)
  })

  it('asks again while an engine starts, never every second, and stops once none starts', async () => {
    // Review Focus 2: a binary that cannot start is given up after the backoff (1, 2, 4 and
    // 8 s), so a learner who opens Settings soon after the app sees "starting". Read once, it
    // would say so until Settings opens again. Each read lists the GPUs (llama-server
    // --list-devices): it must stay rare, and end with the start.
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      asAllInOne(READY)
      const api = fakeApi()
      api.system = {
        ...api.system,
        engines: [
          { engine: 'recognition', state: 'starting', message: null },
          { engine: 'router', state: 'running', message: null },
        ],
      }
      const { section } = await backendSection(api)
      expect(await section.findByText(line('Speech recognition: starting'))).toBeInTheDocument()
      const reads = () => api.calls('GET /v1/system')
      const first = reads()

      await act(() => vi.advanceTimersByTimeAsync(1500))
      expect(reads()).toBe(first)

      api.system = withFailed('recognition').system
      await act(() => vi.advanceTimersByTimeAsync(10_000))
      expect(await section.findByText(line('Speech recognition: failed'))).toBeInTheDocument()
      expect(section.getByRole('alert')).toHaveTextContent(ENGINE_FAILURES.recognition)

      const settled = reads()
      await act(() => vi.advanceTimersByTimeAsync(60_000))
      expect(reads()).toBe(settled)
    } finally {
      vi.useRealTimers()
    }
  })

  it('reads the engines once when they are all running', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      asAllInOne(READY)
      const api = fakeApi()
      const { section } = await backendSection(api)
      await section.findByText(line('Speech recognition: running'))
      const first = api.calls('GET /v1/system')

      await act(() => vi.advanceTimersByTimeAsync(60_000))

      expect(api.calls('GET /v1/system')).toBe(first)
    } finally {
      vi.useRealTimers()
    }
  })
})

describe('Backend settings in the client app', () => {
  it('shows no engines, and does not ask for them', async () => {
    asApp()
    fakeTauri(null)
    const api = fakeApi()
    const { section } = await backendSection(api)

    await expectNoEngines(section, api)
  })

  it("keeps today's form, without a choice of backend", async () => {
    asApp()
    // The client app has no local backend: Tauri knows none of its commands.
    const tauri = fakeTauri(null)
    const { section, user } = await backendSection()

    expect(section.queryByRole('radiogroup')).not.toBeInTheDocument()
    expect(section.queryByRole('radio')).not.toBeInTheDocument()
    expect(section.getByText('http://localhost:8080')).toBeInTheDocument()

    await user.type(section.getByLabelText('Server address'), '192.168.0.111:8080{Enter}')

    expect(savedServer()).toBe('http://192.168.0.111:8080')
    expect(reloadApp).toHaveBeenCalledOnce()
    expect(tauri.invoked('use_another_server')).toEqual([])
  })
})

describe('Backend settings in the all-in-one app: copy', () => {
  it('describes each option, and shows the address in use as code', async () => {
    asAllInOne(READY)
    const { section, user } = await backendSection()

    expect(section.getByText('http://127.0.0.1:43123').tagName).toBe('CODE')
    expect(section.getByRole('radio', { name: 'This computer' })).toHaveAccessibleDescription(
      'Running',
    )
    expect(section.getByRole('radio', { name: 'Another server' })).toHaveAccessibleDescription(
      'A computer on your network running the tutor',
    )

    await user.click(section.getByRole('radio', { name: 'Another server' }))

    expect(section.getByLabelText('Server address')).toHaveAccessibleDescription(
      'The address of a computer running the tutor, like 192.168.0.10:8080.',
    )
  })

  it('takes the other server from Tauri, not from a server the client app saved here', async () => {
    asAllInOne(READY)
    saveServer('http://192.168.0.50:8080')
    const { section, user } = await backendSection()

    await user.click(section.getByRole('radio', { name: 'Another server' }))

    expect(section.getByLabelText('Server address')).toHaveValue('')
    // The client's "This computer" button would be a second, different way back.
    expect(section.queryByRole('button', { name: /this computer/i })).not.toBeInTheDocument()
  })
})

describe('Backend settings in the all-in-one app: a switch that fails', () => {
  it('says why another server could not be used, and does not reload', async () => {
    const rejections = unhandledRejections()
    asAllInOne(READY, { use_another_server: refused('Permission denied (os error 13)') })
    const { section, user } = await backendSection()

    await user.click(section.getByRole('radio', { name: 'Another server' }))
    await user.type(section.getByLabelText('Server address'), '192.168.0.111:8080{Enter}')

    expect(await section.findByRole('alert')).toHaveTextContent(
      'Could not switch to http://192.168.0.111:8080: Permission denied (os error 13)',
    )
    expect(reloadApp).not.toHaveBeenCalled()
    expect(section.getByRole('button', { name: 'Check and use' })).toBeEnabled()
    await settle()
    expect(rejections).toEqual([])
  })

  it('says why this computer could not be used, stays on the other server, and does not reload', async () => {
    const rejections = unhandledRejections()
    const tauri = asAllInOne(ANOTHER_SERVER, {
      use_this_computer: refused('Permission denied (os error 13)'),
    })
    const { section, user } = await backendSection()

    await user.click(section.getByRole('radio', { name: 'This computer' }))
    await act(settle)

    expect(tauri.invoked('use_this_computer')).toHaveLength(1)
    expect(reloadApp).not.toHaveBeenCalled()
    expect(section.getByRole('alert')).toHaveTextContent(
      /Could not switch to this computer.*Permission denied \(os error 13\)/,
    )
    // The app still uses the other server: the choice says so, and can be tried again.
    expect(section.getByRole('radio', { name: 'Another server' })).toBeChecked()
    expect(section.getByRole('radio', { name: 'This computer' })).toBeEnabled()
    // The refusal is handled, not dropped as an unhandled rejection.
    expect(rejections).toEqual([])
  })
})

describe('Backend settings in the all-in-one app: one switch at a time', () => {
  it('switches to this computer once, however often it is chosen meanwhile', async () => {
    const answer = deferred<LocalBackend>()
    const tauri = asAllInOne(ANOTHER_SERVER, { use_this_computer: () => answer.promise })
    const { section, user } = await backendSection()

    await user.click(section.getByRole('radio', { name: 'This computer' }))
    expect(section.getByRole('radio', { name: 'This computer' })).toBeDisabled()
    expect(section.getByRole('radio', { name: 'Another server' })).toBeDisabled()
    await user.click(section.getByRole('radio', { name: 'Another server' }))
    await user.click(section.getByRole('radio', { name: 'This computer' }))

    expect(tauri.invoked('use_this_computer')).toHaveLength(1)
    expect(reloadApp).not.toHaveBeenCalled()
    await act(async () => {
      answer.resolve({ ...STARTING })
      await settle()
    })
    expect(reloadApp).toHaveBeenCalledOnce()
  })

  it('checks and switches to another server once, however often it is asked meanwhile', async () => {
    const answer = deferred<LocalBackend>()
    const tauri = asAllInOne(READY, { use_another_server: () => answer.promise })
    const { section, user } = await backendSection()

    await user.click(section.getByRole('radio', { name: 'Another server' }))
    const field = section.getByLabelText('Server address')
    await user.type(field, '192.168.0.111:8080{Enter}')
    await waitFor(() => {
      expect(tauri.invoked('use_another_server')).toHaveLength(1)
    })
    expect(section.getByRole('button', { name: 'Checking…' })).toBeDisabled()
    await user.type(field, '{Enter}')
    await user.click(section.getByRole('button', { name: 'Checking…' }))

    expect(tauri.invoked('use_another_server')).toHaveLength(1)
    await act(async () => {
      answer.resolve({ ...ANOTHER_SERVER })
      await settle()
    })
    expect(reloadApp).toHaveBeenCalledOnce()
  })

  it('cannot choose this computer while another server is being checked', async () => {
    // Otherwise two switches race in Tauri, and whichever ends last wins, whatever the learner
    // clicked last; each then reloads the app.
    const health = deferred<Response>()
    const tauri = asAllInOne(ANOTHER_SERVER)
    const { section, user } = await backendSection(
      fakeApi({
        health: (request) =>
          request.url.startsWith('http://192.168.0.112:8080') ? health.promise : undefined,
      }),
    )

    const field = section.getByLabelText('Server address')
    await user.clear(field)
    await user.type(field, '192.168.0.112:8080')
    await user.click(section.getByRole('button', { name: 'Check and use' }))

    expect(section.getByRole('radio', { name: 'This computer' })).toBeDisabled()
    await user.click(section.getByRole('radio', { name: 'This computer' }))
    expect(tauri.invoked('use_this_computer')).toEqual([])

    await act(async () => {
      health.resolve(Response.json({ status: 'ok', service: 'api', version: '0.1.0' }))
      await settle()
    })
    expect(tauri.invoked('use_another_server')).toEqual([{ server: 'http://192.168.0.112:8080' }])
    expect(reloadApp).toHaveBeenCalledOnce()
  })
})

describe('Backend settings in the phone app', () => {
  it('the phone offers This phone and Another server', async () => {
    asApp()
    asPhone(THIS_PHONE)
    const api = fakeApi()
    const { section } = await backendSection(api)

    const choice = within(section.getByRole('radiogroup', { name: 'Backend' }))
    expect(choice.getAllByRole('radio')).toHaveLength(2)
    expect(choice.getByRole('radio', { name: 'This phone' })).toBeChecked()
    expect(choice.getByRole('radio', { name: 'Another server' })).not.toBeChecked()
    expect(choice.queryByRole('radio', { name: 'This computer' })).not.toBeInTheDocument()
    expect(section.getByText('Running')).toBeInTheDocument()
    // Nothing of the computer's: no logs folder to open, no engines (and none asked for).
    expect(section.queryByRole('button', { name: /logs folder/i })).not.toBeInTheDocument()
    await expectNoEngines(section, api)
  })

  it('the phone on another server still shows This phone, and no computer', async () => {
    asApp()
    asPhone(PHONE_ON_ANOTHER_SERVER)
    const api = fakeApi()
    const { section } = await backendSection(api)

    expect(section.getByRole('radio', { name: 'Another server' })).toBeChecked()
    expect(section.getByRole('radio', { name: 'This phone' })).not.toBeChecked()
    expect(section.queryByRole('radio', { name: 'This computer' })).not.toBeInTheDocument()
    expect(section.getByLabelText('Server address')).toHaveValue('http://192.168.0.111:8080')
    expect(section.queryByRole('button', { name: /logs folder/i })).not.toBeInTheDocument()
    await expectNoEngines(section, api)
  })

  it('goes back to this phone through Tauri, then reloads', async () => {
    asApp()
    const tauri = asPhone(PHONE_ON_ANOTHER_SERVER)
    const atReload = commandsAtReload(tauri)
    const { section, user } = await backendSection()

    await user.click(section.getByRole('radio', { name: 'This phone' }))

    await waitFor(() => {
      expect(reloadApp).toHaveBeenCalledOnce()
    })
    // The embedded backend keeps the desktop's command name.
    expect(tauri.invoked('use_this_computer')).toHaveLength(1)
    expect(atReload).toContain('use_this_computer')
  })

  it('says why this phone could not be used, and does not reload', async () => {
    asApp()
    asPhone(PHONE_ON_ANOTHER_SERVER, {
      use_this_computer: refused('the api inside the app did not start'),
    })
    const { section, user } = await backendSection()

    await user.click(section.getByRole('radio', { name: 'This phone' }))

    expect(await section.findByRole('alert')).toHaveTextContent(
      'the api inside the app did not start',
    )
    expect(reloadApp).not.toHaveBeenCalled()
    expect(section.getByRole('radio', { name: 'Another server' })).toBeChecked()
  })

  it('switches the phone to another server through Tauri, then reloads', async () => {
    asApp()
    const tauri = asPhone(THIS_PHONE)
    const { section, user } = await backendSection()

    await user.click(section.getByRole('radio', { name: 'Another server' }))
    await user.type(section.getByLabelText('Server address'), '192.168.0.111:8080')
    await user.click(section.getByRole('button', { name: 'Check and use' }))

    await waitFor(() => {
      expect(reloadApp).toHaveBeenCalledOnce()
    })
    expect(tauri.invoked('use_another_server')).toEqual([{ server: 'http://192.168.0.111:8080' }])
    expect(tauri.invoked('use_this_computer')).toEqual([])
  })
})
