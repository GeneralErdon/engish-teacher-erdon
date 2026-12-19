import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { StrictMode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import type { LocalBackend } from '@/lib/local-backend'
import { reloadApp, setLocalBackend } from '@/lib/platform'
import { fakeApi } from '@/test/fake-api'
import {
  ANOTHER_SERVER,
  FAILED,
  LOG_DIR,
  READY,
  STARTING,
  THIS_PHONE,
  deferred,
  fakeTauri,
  resetTauri,
  settle,
  unhandledRejections,
  withoutToken,
} from '@/test/fake-tauri'
import { renderApp } from '@/test/render-app'

import { LocalBackendGate } from './local-backend-gate'

vi.mock('@/lib/platform', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/lib/platform')>()),
  reloadApp: vi.fn(),
}))

afterEach(resetTauri)

/**
 * The gate around a stand-in for the app, in the all-in-one app whose local backend main.tsx
 * read as `backend` before the app loaded. `now` is what Tauri holds by the time the gate
 * listens, when it changed in between; `commands` replaces some of Tauri's commands.
 */
function renderGate(
  backend: LocalBackend,
  { now = backend, commands = {} }: { now?: LocalBackend; commands?: Commands } = {},
) {
  setLocalBackend(backend)
  const tauri = fakeTauri(now, commands)
  const user = userEvent.setup()
  const view = render(
    <LocalBackendGate>
      <p>The app</p>
    </LocalBackendGate>,
  )
  return { ...view, tauri, user }
}

type Commands = NonNullable<Parameters<typeof fakeTauri>[1]>

const theApp = () => screen.queryByText('The app')

describe('LocalBackendGate', () => {
  it('shows the app at once without a local backend: a browser, the client and phone apps', () => {
    // No Tauri at all here: the gate must not ask it anything.
    render(
      <LocalBackendGate>
        <p>The app</p>
      </LocalBackendGate>,
    )

    expect(theApp()).toBeInTheDocument()
    expect(screen.queryByRole('status')).not.toBeInTheDocument()
  })

  it('shows the app at once when it uses another server', () => {
    renderGate(ANOTHER_SERVER)

    expect(theApp()).toBeInTheDocument()
    expect(screen.queryByRole('status')).not.toBeInTheDocument()
  })

  it('shows the app at once when the api is ready', () => {
    renderGate(READY)

    expect(theApp()).toBeInTheDocument()
  })

  it('says it is starting, instead of the app, while the api starts', () => {
    renderGate(STARTING)

    expect(screen.getByRole('status')).toHaveTextContent('Starting voice-tutor…')
    expect(theApp()).not.toBeInTheDocument()
  })

  it('shows why the api failed, restarts it, and opens the logs folder', async () => {
    const { tauri, user } = renderGate(FAILED)

    expect(screen.getByRole('alert')).toHaveTextContent(
      "The api stopped 3 times in 2 minutes. The end of its log: ModuleNotFoundError: No module named 'uvicorn'",
    )
    expect(theApp()).not.toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: 'Open logs folder' }))
    expect(tauri.invoked('open_logs')).toHaveLength(1)

    await user.click(screen.getByRole('button', { name: 'Restart' }))
    expect(tauri.invoked('restart_local_backend')).toHaveLength(1)

    await tauri.announce(STARTING)
    expect(screen.getByRole('status')).toHaveTextContent('Starting voice-tutor…')
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
  })

  it('goes back to the app when the api is ready again on the same address', async () => {
    const { tauri } = renderGate(READY)

    await tauri.announce(STARTING)
    expect(screen.getByRole('status')).toHaveTextContent('Starting voice-tutor…')
    expect(theApp()).not.toBeInTheDocument()

    await tauri.announce(READY)
    expect(theApp()).toBeInTheDocument()
    expect(reloadApp).not.toHaveBeenCalled()
  })

  it('shows the Failed screen when the api gives up while the app runs', async () => {
    const { tauri } = renderGate(READY)

    await tauri.announce(FAILED)

    expect(screen.getByRole('alert')).toHaveTextContent('The api stopped 3 times in 2 minutes.')
    expect(screen.getByRole('button', { name: 'Restart' })).toBeInTheDocument()
    expect(theApp()).not.toBeInTheDocument()
  })

  it('reloads when the api comes back on another port, so every client uses the new one', async () => {
    const { tauri } = renderGate(READY)

    await tauri.announce(STARTING)
    await tauri.announce({ ...READY, url: 'http://127.0.0.1:51234' })

    await waitFor(() => {
      expect(reloadApp).toHaveBeenCalledOnce()
    })
  })

  it('reloads when the api it waited for is ready: the api client was made without its URL', async () => {
    // The usual launch: the window opens while the api starts, so main.tsx read no URL, and the
    // api client was built with the default one. Only a reload gives it the URL Tauri picked.
    const { tauri } = renderGate(STARTING)

    await tauri.announce(READY)

    await waitFor(() => {
      expect(reloadApp).toHaveBeenCalledOnce()
    })
    // Never the app against the wrong address (another api may answer on the default port).
    expect(theApp()).not.toBeInTheDocument()
  })

  it('stops listening when it goes away', async () => {
    const { tauri, unmount } = renderGate(STARTING)
    await waitFor(() => {
      expect(tauri.listeners('local-backend')).toBe(1)
    })

    unmount()

    await waitFor(() => {
      expect(tauri.listeners('local-backend')).toBe(0)
    })
  })
})

describe('the app behind the gate', () => {
  it('in the client app, never asks Tauri about a local backend', async () => {
    vi.stubGlobal('isTauri', true)
    const tauri = fakeTauri(null)

    renderApp('/')

    expect(
      await screen.findByRole('heading', { name: /speak english with confidence/i }),
    ).toBeInTheDocument()
    await settle()
    expect(tauri.calls).toEqual([])
    expect(tauri.listeners('local-backend')).toBe(0)
  })

  it('waits for the api before its router loads any page', async () => {
    setLocalBackend(STARTING)
    fakeTauri(STARTING)
    const api = fakeApi()

    renderApp('/settings', api)

    expect(await screen.findByRole('status')).toHaveTextContent('Starting voice-tutor…')
    expect(screen.queryByRole('heading', { name: 'Backend' })).not.toBeInTheDocument()
    expect(api.requests).toEqual([])
  })
})

describe('the gate and what Tauri announced before it listened', () => {
  // main.tsx reads the state, then loads the app, which only then listens: a change announced in
  // between reaches nobody. The gate must catch up with what Tauri holds once it listens.

  it('does not wait forever for a ready announced while the app loaded', async () => {
    renderGate(STARTING, { now: READY })

    await waitFor(() => {
      expect(reloadApp).toHaveBeenCalledOnce()
    })
    expect(theApp()).not.toBeInTheDocument()
  })

  it('does not show the app against an address the api left while the app loaded', async () => {
    // The api restarted on another port in between: the page's api client has the old one.
    renderGate(READY, { now: { ...READY, url: 'http://127.0.0.1:51234' } })

    await waitFor(() => {
      expect(reloadApp).toHaveBeenCalledOnce()
    })
  })

  it('shows a failure announced while the app loaded', async () => {
    renderGate(READY, { now: FAILED })

    expect(await screen.findByRole('alert')).toHaveTextContent(
      'The api stopped 3 times in 2 minutes.',
    )
    expect(theApp()).not.toBeInTheDocument()
  })
})

describe('the gate, edge cases', () => {
  it('shows the app when this computer is chosen but stopped, as Tauri saves the choice', async () => {
    // `use_this_computer` saves the choice (announced while the api is still off), then starts
    // the api. The page keeps the other server meanwhile, and Settings reloads it after.
    const { tauri } = renderGate(ANOTHER_SERVER)
    const stopped: LocalBackend = { ...ANOTHER_SERVER, choice: 'this_computer', server: null }

    await tauri.announce(stopped)
    expect(theApp()).toBeInTheDocument()
    expect(reloadApp).not.toHaveBeenCalled()

    await tauri.announce(STARTING)
    expect(screen.getByRole('status')).toHaveTextContent('Starting voice-tutor…')
  })

  it("shows the app for this computer chosen but stopped at load ('off' is never waited on)", () => {
    renderGate({ ...STARTING, state: 'off' })

    expect(theApp()).toBeInTheDocument()
    expect(screen.queryByRole('status')).not.toBeInTheDocument()
  })

  it('shows Starting as soon as Tauri answers Restart, before any event', async () => {
    const { user } = renderGate(FAILED)

    await user.click(screen.getByRole('button', { name: 'Restart' }))

    expect(await screen.findByRole('status')).toHaveTextContent('Starting voice-tutor…')
  })

  it('restarts once, however often Restart is pressed while Tauri restarts', async () => {
    const restart = deferred<LocalBackend>()
    const { tauri, user } = renderGate(FAILED, {
      commands: { restart_local_backend: () => restart.promise },
    })

    const button = screen.getByRole('button', { name: 'Restart' })
    await user.click(button)
    expect(button).toBeDisabled()
    await user.click(button)
    await user.dblClick(button)

    expect(tauri.invoked('restart_local_backend')).toHaveLength(1)
    await act(async () => {
      restart.resolve(STARTING)
      await settle()
    })
    expect(screen.getByRole('status')).toHaveTextContent('Starting voice-tutor…')
  })

  it('keeps the Failed screen, and Restart, when Tauri refuses to restart', async () => {
    const rejections = unhandledRejections()
    const { user } = renderGate(FAILED, {
      commands: {
        // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors
        restart_local_backend: () => Promise.reject('The api is already being stopped'),
      },
    })

    await user.click(screen.getByRole('button', { name: 'Restart' }))
    await act(settle)

    expect(screen.getByRole('alert')).toHaveTextContent('The api stopped 3 times in 2 minutes.')
    expect(screen.getByRole('button', { name: 'Restart' })).toBeEnabled()
    // The refusal is handled, not dropped as an unhandled rejection.
    expect(rejections).toEqual([])
  })

  it('stops listening even when it goes away before its listener is in place', async () => {
    const { tauri, unmount } = renderGate(STARTING)

    unmount()
    await settle()

    expect(tauri.listeners('local-backend')).toBe(0)
  })

  it('listens once under StrictMode, so a ready reloads once', async () => {
    setLocalBackend(STARTING)
    const tauri = fakeTauri(STARTING)
    render(
      <StrictMode>
        <LocalBackendGate>
          <p>The app</p>
        </LocalBackendGate>
      </StrictMode>,
    )
    await waitFor(() => {
      expect(tauri.listeners('local-backend')).toBe(1)
    })

    await tauri.announce(READY)

    await waitFor(() => {
      expect(reloadApp).toHaveBeenCalledOnce()
    })
    await settle()
    expect(reloadApp).toHaveBeenCalledOnce()
  })
})

describe('the Starting and Failed screens: copy and roles', () => {
  it('says it is starting inside the main landmark, and nothing else', () => {
    renderGate(STARTING)

    const main = screen.getByRole('main')
    expect(within(main).getByRole('status')).toHaveTextContent(/^Starting voice-tutor…$/)
    expect(screen.queryByRole('button')).not.toBeInTheDocument()
  })

  it('names the failure, gives its message and the log folder', () => {
    renderGate(FAILED)

    const alert = within(screen.getByRole('alert'))
    expect(alert.getByRole('heading', { name: 'voice-tutor could not start' })).toBeInTheDocument()
    expect(alert.getByText(/ModuleNotFoundError: No module named 'uvicorn'/)).toBeInTheDocument()
    expect(screen.getByText(LOG_DIR)).toBeInTheDocument()
    expect(screen.getAllByRole('button')).toEqual([
      screen.getByRole('button', { name: 'Restart' }),
      screen.getByRole('button', { name: 'Open logs folder' }),
    ])
  })
})

/** What Rust says when the phone's master key was replaced (`embedded/manager.rs`). */
const REPLACED =
  "This phone's saved settings could not be unlocked, so they were reset: enter your AI provider's key again. Your notes are kept."

describe('the gate and a message from a ready backend', () => {
  it('shows the reset message above the app, verbatim, and Dismiss hides it', async () => {
    const { user } = renderGate({ ...THIS_PHONE, message: REPLACED })

    expect(theApp()).toBeInTheDocument()
    const alert = screen.getByRole('alert')
    expect(alert).toHaveTextContent(REPLACED)
    // Above the app: the alert comes first in the page.
    const app = theApp()
    expect(app).not.toBeNull()
    expect(
      alert.compareDocumentPosition(app as Node) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy()

    await user.click(screen.getByRole('button', { name: 'Dismiss' }))

    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
    expect(screen.queryByText(REPLACED)).not.toBeInTheDocument()
    expect(theApp()).toBeInTheDocument()
    expect(reloadApp).not.toHaveBeenCalled()
  })

  it('shows no alert when the message is null', async () => {
    renderGate(THIS_PHONE)
    await act(settle)

    expect(theApp()).toBeInTheDocument()
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Dismiss' })).not.toBeInTheDocument()
  })

  it('follows the same rule for any ready backend, desktop included', () => {
    renderGate({ ...READY, message: 'Something the learner should know.' })

    expect(theApp()).toBeInTheDocument()
    expect(screen.getByRole('alert')).toHaveTextContent('Something the learner should know.')
  })

  it('shows a message Tauri announces on the address the page loaded with', async () => {
    const { tauri } = renderGate(READY)

    await tauri.announce({ ...READY, message: 'Something the learner should know.' })

    expect(theApp()).toBeInTheDocument()
    expect(screen.getByRole('alert')).toHaveTextContent('Something the learner should know.')
    expect(reloadApp).not.toHaveBeenCalled()
  })
})

describe('the gate and the per-launch token', () => {
  it('reloads when the api comes back on the same port with a new token', async () => {
    // A restart of the phone's api may land on the same port: the page's token is the old one,
    // and every request would get 401.
    const { tauri } = renderGate(THIS_PHONE)

    await tauri.announce({ ...THIS_PHONE, state: 'starting', url: null, token: null })
    await tauri.announce({ ...THIS_PHONE, token: 'fake-token-next' })

    await waitFor(() => {
      expect(reloadApp).toHaveBeenCalledOnce()
    })
    // Never the app with a token the api no longer takes.
    expect(theApp()).not.toBeInTheDocument()
  })

  it('reloads once, however often the new token is announced', async () => {
    const { tauri } = renderGate(THIS_PHONE)

    await tauri.announce({ ...THIS_PHONE, token: 'fake-token-next' })
    await tauri.announce({ ...THIS_PHONE, token: 'fake-token-next' })
    await act(settle)

    expect(reloadApp).toHaveBeenCalledOnce()
  })

  it('catches up with a token that changed while the app loaded', async () => {
    renderGate(THIS_PHONE, { now: { ...THIS_PHONE, token: 'fake-token-next' } })

    await waitFor(() => {
      expect(reloadApp).toHaveBeenCalledOnce()
    })
    expect(theApp()).not.toBeInTheDocument()
  })

  it('treats a missing token as no token: no reload on desktop', async () => {
    const { tauri } = renderGate(READY) // token: null

    await tauri.announce(withoutToken(READY))
    await act(settle)

    expect(reloadApp).not.toHaveBeenCalled()
    expect(theApp()).toBeInTheDocument()
  })

  it('does not reload when the same token comes back', async () => {
    const { tauri } = renderGate(THIS_PHONE)

    await tauri.announce({ ...THIS_PHONE })
    await act(settle)

    expect(reloadApp).not.toHaveBeenCalled()
    expect(theApp()).toBeInTheDocument()
  })
})
