import { screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'

import { setLocalBackend } from '@/lib/platform'
import {
  FIRST_RUN,
  RECOGNITION_ITEM,
  SETUP_READY,
  VOICE_ITEM,
  chatItem,
  fakeApi,
  pending,
} from '@/test/fake-api'
import { ANOTHER_SERVER, READY, fakeTauri, resetTauri } from '@/test/fake-tauri'
import {
  THE_APP,
  WELCOME,
  done,
  downloading,
  finished,
  firstRunApi,
  renderLocal,
  running,
  waiting,
  welcome,
} from '@/test/first-run'
import { renderApp } from '@/test/render-app'

import { SetupGate } from './setup-gate'

afterEach(resetTauri)

const gate = () => (
  <SetupGate>
    <p>{THE_APP}</p>
  </SetupGate>
)

const theApp = () => screen.queryByText(THE_APP)
const firstRunScreen = () => screen.queryByRole('heading', { name: WELCOME })

/** Lets any query the gate might start reach the fake. */
const settle = () => new Promise((resolve) => setTimeout(resolve, 50))

describe('SetupGate', () => {
  it('shows the app at once in the client app, without asking for the setup', async () => {
    // No local backend: a browser, the client and phone apps. The api there has no /v1/setup.
    const { api } = renderLocal(gate(), { backend: null })

    expect(theApp()).toBeInTheDocument()
    await settle()
    expect(api.calls('GET /v1/setup')).toBe(0)
    expect(api.calls('GET /v1/system')).toBe(0)
  })

  it('shows the app at once when the all-in-one app uses another server', async () => {
    // The other server is a Docker api: it has no /v1/setup, and nothing here downloads.
    const { api } = renderLocal(gate(), { backend: ANOTHER_SERVER })

    expect(theApp()).toBeInTheDocument()
    await settle()
    expect(api.calls('GET /v1/setup')).toBe(0)
    expect(firstRunScreen()).not.toBeInTheDocument()
  })

  it('shows the app when the setup is ready', async () => {
    const api = fakeApi()
    api.setup = structuredClone(SETUP_READY)
    renderLocal(gate(), { api })

    expect(await screen.findByText(THE_APP)).toBeInTheDocument()
    expect(firstRunScreen()).not.toBeInTheDocument()
    expect(api.calls('GET /v1/setup')).toBeGreaterThan(0)
  })

  it('shows the first-run screen, not the app, when something is missing', async () => {
    renderLocal(gate())

    expect(await welcome()).toBeInTheDocument()
    expect(theApp()).not.toBeInTheDocument()
  })

  it('keeps the app back while it asks: the app must not load against a missing model', async () => {
    renderLocal(gate(), { api: firstRunApi({ setup: pending }) })

    await settle()
    expect(theApp()).not.toBeInTheDocument()
  })

  it('shows the app once the setup turns ready', async () => {
    const api = firstRunApi()
    const chat = chatItem('medium')
    api.setup = running([done(RECOGNITION_ITEM), downloading(VOICE_ITEM, 129, 258), waiting(chat)])
    renderLocal(gate(), { api })
    expect(await welcome()).toBeInTheDocument()

    api.setup = finished([RECOGNITION_ITEM, VOICE_ITEM, chat])

    expect(await screen.findByText(THE_APP)).toBeInTheDocument()
    expect(firstRunScreen()).not.toBeInTheDocument()
  })
})

describe('SetupGate: never stuck, never taken back', () => {
  const broken = () =>
    Response.json({ detail: 'The settings database is locked.' }, { status: 500 })

  /** `GET /v1/setup` answers `first` once, then the fake's state. */
  function answeringFirst(first: () => Response) {
    let asked = 0
    return firstRunApi({ setup: () => (++asked === 1 ? first() : undefined) })
  }

  it('opens the app when the api cannot say what the setup needs: its status says why', async () => {
    renderLocal(gate(), { api: firstRunApi({ setup: broken }) })

    expect(await screen.findByText(THE_APP)).toBeInTheDocument()
    expect(firstRunScreen()).not.toBeInTheDocument()
  })

  it('keeps the app once open, even when a later read says something is missing', async () => {
    const api = fakeApi()
    const { queryClient } = renderLocal(gate(), { api })
    expect(await screen.findByText(THE_APP)).toBeInTheDocument()

    // Say, a voice model removed in Settings; the window regains focus and the gate reads again.
    api.setup = structuredClone(FIRST_RUN)
    await queryClient.refetchQueries()
    await settle()

    expect(api.calls('GET /v1/setup')).toBeGreaterThan(1)
    expect(theApp()).toBeInTheDocument()
    expect(firstRunScreen()).not.toBeInTheDocument()
  })

  it('keeps the app it opened on an error, when a later read says something is missing', async () => {
    // The first read failed, so the learner is in the app; a focus refetch must not pull the
    // first-run screen over a conversation.
    const api = answeringFirst(broken)
    const { queryClient } = renderLocal(gate(), { api })
    expect(await screen.findByText(THE_APP)).toBeInTheDocument()

    await queryClient.refetchQueries()
    await settle()

    expect(api.calls('GET /v1/setup')).toBe(2)
    expect(theApp()).toBeInTheDocument()
    expect(firstRunScreen()).not.toBeInTheDocument()
  })

  it('keeps the first-run screen when one poll fails during the downloads', async () => {
    // A poll that fails (a 500, a timeout under load) is not a ready setup: opening the app now
    // would run it without its models, and the next poll would take it back.
    let asked = 0
    const api = firstRunApi({ setup: () => (++asked === 2 ? broken() : undefined) })
    api.setup = running([
      done(RECOGNITION_ITEM),
      downloading(VOICE_ITEM, 129, 258),
      waiting(chatItem('medium')),
    ])
    renderLocal(gate(), { api })
    expect(await welcome()).toBeInTheDocument()

    await waitFor(() => {
      expect(api.calls('GET /v1/setup')).toBeGreaterThanOrEqual(2)
    })
    await settle()

    expect(theApp()).not.toBeInTheDocument()
    expect(firstRunScreen()).toBeInTheDocument()
  })
})

describe('SetupGate in the app', () => {
  const HOME = { name: /speak english with confidence/i }

  /** The all-in-one app whose api is ready, as main.tsx read it before the app loaded. */
  function asAllInOne() {
    setLocalBackend(READY)
    fakeTauri(READY)
  }

  it('shows the first-run screen instead of the page, which loads nothing meanwhile', async () => {
    asAllInOne()
    const api = firstRunApi()
    renderApp('/', api)

    expect(await welcome()).toBeInTheDocument()
    await settle()
    expect(screen.queryByRole('heading', HOME)).not.toBeInTheDocument()
    // The router waits behind the gate: none of the page's (or the shell's) calls went out.
    expect(api.calls('GET /healthz')).toBe(0)
    expect(api.calls('GET /v1/speech/status')).toBe(0)
  })

  it('opens on the page when the setup is ready', async () => {
    asAllInOne()
    const api = fakeApi()
    renderApp('/', api)

    expect(await screen.findByRole('heading', HOME)).toBeInTheDocument()
    expect(api.calls('GET /v1/setup')).toBeGreaterThan(0)
    expect(firstRunScreen()).not.toBeInTheDocument()
  })

  it('opens on the page in the client app, without asking for the setup', async () => {
    const api = fakeApi()
    renderApp('/', api)

    expect(await screen.findByRole('heading', HOME)).toBeInTheDocument()
    expect(api.calls('GET /v1/setup')).toBe(0)
  })

  it('opens on the page once the downloads finish', async () => {
    asAllInOne()
    const api = firstRunApi()
    const chat = chatItem('medium')
    api.setup = running([done(RECOGNITION_ITEM), done(VOICE_ITEM), downloading(chat, 2000, 2374)])
    renderApp('/', api)
    expect(await welcome()).toBeInTheDocument()

    api.setup = finished([RECOGNITION_ITEM, VOICE_ITEM, chat])

    expect(await screen.findByRole('heading', HOME, { timeout: 5_000 })).toBeInTheDocument()
  })
})
