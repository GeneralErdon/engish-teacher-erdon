import { screen, waitFor } from '@testing-library/react'
import { StrictMode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'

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
import { ANOTHER_SERVER, READY, THIS_PHONE, fakeTauri, resetTauri } from '@/test/fake-tauri'
import { installFakeSocket } from '@/test/fake-socket'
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

// Practice, where the app lands after the first run, plays the tutor's voice.
vi.mock('@/lib/audio/player', async () => {
  const { FakePlayer } = await import('@/test/fake-audio')
  return {
    createVoicePlayer: (onPlayingChange: (playing: boolean) => void) =>
      new FakePlayer(onPlayingChange),
  }
})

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

  it('shows the app at once on the phone: no first-run screen, nothing to download', async () => {
    // The api inside the phone app runs no local model: it has nothing to set up first.
    const api = fakeApi()
    api.setup = structuredClone(FIRST_RUN)
    renderLocal(gate(), { backend: THIS_PHONE, api })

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

describe('SetupGate: when the first run is done', () => {
  /** The gate, with `done` as what the app does once the first run is over. */
  const gateCalling = (done: () => void) => (
    <SetupGate onFirstRunDone={done}>
      <p>{THE_APP}</p>
    </SetupGate>
  )

  function downloadingApi() {
    const api = firstRunApi()
    api.setup = running([
      done(RECOGNITION_ITEM),
      downloading(VOICE_ITEM, 129, 258),
      waiting(chatItem('medium')),
    ])
    return api
  }

  it('tells the app once, when it opens after the first-run screen', async () => {
    const firstRunDone = vi.fn()
    const api = downloadingApi()
    const { queryClient } = renderLocal(gateCalling(firstRunDone), { api })
    expect(await welcome()).toBeInTheDocument()
    expect(firstRunDone).not.toHaveBeenCalled()

    api.setup = finished([RECOGNITION_ITEM, VOICE_ITEM, chatItem('medium')])
    expect(await screen.findByText(THE_APP)).toBeInTheDocument()
    await waitFor(() => {
      expect(firstRunDone).toHaveBeenCalledOnce()
    })

    // Later reads (on focus) that change what the gate holds: it renders again, and the first
    // run is still over. One says ready with nothing listed, one says a model went missing.
    api.setup = structuredClone(SETUP_READY)
    await queryClient.refetchQueries()
    await settle()
    api.setup = structuredClone(FIRST_RUN)
    await queryClient.refetchQueries()
    await settle()
    expect(api.calls('GET /v1/setup')).toBeGreaterThanOrEqual(4)
    expect(theApp()).toBeInTheDocument()
    expect(firstRunDone).toHaveBeenCalledOnce()
  })

  it('tells the app once in StrictMode too, as main.tsx renders it', async () => {
    const firstRunDone = vi.fn()
    const api = downloadingApi()
    renderLocal(<StrictMode>{gateCalling(firstRunDone)}</StrictMode>, { api })
    expect(await welcome()).toBeInTheDocument()

    api.setup = finished([RECOGNITION_ITEM, VOICE_ITEM, chatItem('medium')])
    expect(await screen.findByText(THE_APP)).toBeInTheDocument()
    await settle()

    expect(firstRunDone).toHaveBeenCalledOnce()
  })

  it('tells it nothing when the setup was ready at once', async () => {
    const firstRunDone = vi.fn()
    const { queryClient } = renderLocal(gateCalling(firstRunDone), { api: fakeApi() })

    expect(await screen.findByText(THE_APP)).toBeInTheDocument()
    await queryClient.refetchQueries()
    await settle()

    expect(firstRunDone).not.toHaveBeenCalled()
  })

  it('tells it nothing when the first read failed, even once a later read says ready', async () => {
    const firstRunDone = vi.fn()
    let asked = 0
    const broken = () =>
      Response.json({ detail: 'The settings database is locked.' }, { status: 500 })
    const api = fakeApi({ setup: () => (++asked === 1 ? broken() : undefined) })
    const { queryClient } = renderLocal(gateCalling(firstRunDone), { api })

    expect(await screen.findByText(THE_APP)).toBeInTheDocument()
    await queryClient.refetchQueries()
    await settle()

    expect(api.calls('GET /v1/setup')).toBe(2)
    expect(firstRunDone).not.toHaveBeenCalled()
  })

  it.each([
    ['the client app', null],
    ['another server', ANOTHER_SERVER],
  ])('never tells it in %s, which has no first run', async (_, backend) => {
    const firstRunDone = vi.fn()

    renderLocal(gateCalling(firstRunDone), { api: firstRunApi(), backend })

    expect(theApp()).toBeInTheDocument()
    await settle()
    expect(firstRunDone).not.toHaveBeenCalled()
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

  it('opens on the page it was opened at when the setup is ready, without going anywhere', async () => {
    asAllInOne()
    const api = fakeApi()
    const { router } = renderApp('/', api)

    expect(await screen.findByRole('heading', HOME)).toBeInTheDocument()
    expect(api.calls('GET /v1/setup')).toBeGreaterThan(0)
    expect(firstRunScreen()).not.toBeInTheDocument()
    await settle()
    expect(router.state.location.pathname).toBe('/')
    expect(router.history.length).toBe(1)
  })

  it('keeps any page it was opened at when the setup is ready: Library stays Library', async () => {
    asAllInOne()
    const { router } = renderApp('/library', fakeApi())

    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/library')
    })
    expect(await screen.findByRole('heading', { level: 1, name: 'Progress' })).toBeInTheDocument()
    await settle()
    expect(router.state.location.pathname).toBe('/library')
  })

  it('opens on the page in the client app, without asking for the setup', async () => {
    const api = fakeApi()
    renderApp('/', api)

    expect(await screen.findByRole('heading', HOME)).toBeInTheDocument()
    expect(api.calls('GET /v1/setup')).toBe(0)
  })

  it('lands in Practice once the downloads finish (spec: "done: into Practice")', async () => {
    installFakeSocket()
    asAllInOne()
    const api = firstRunApi()
    const chat = chatItem('medium')
    api.setup = running([done(RECOGNITION_ITEM), done(VOICE_ITEM), downloading(chat, 2000, 2374)])
    const { router } = renderApp('/', api)
    expect(await welcome()).toBeInTheDocument()

    api.setup = finished([RECOGNITION_ITEM, VOICE_ITEM, chat])

    expect(
      await screen.findByRole('heading', { name: 'Practice' }, { timeout: 5_000 }),
    ).toBeInTheDocument()
    expect(router.state.location.pathname).toBe('/practice')
    expect(screen.queryByRole('heading', HOME)).not.toBeInTheDocument()
    expect(firstRunScreen()).not.toBeInTheDocument()
  })

  it('stays where the learner goes after landing in Practice, through later reads', async () => {
    installFakeSocket()
    asAllInOne()
    const api = firstRunApi()
    const chat = chatItem('medium')
    api.setup = running([done(RECOGNITION_ITEM), done(VOICE_ITEM), downloading(chat, 2000, 2374)])
    const { router, queryClient } = renderApp('/', api)
    expect(await welcome()).toBeInTheDocument()
    api.setup = finished([RECOGNITION_ITEM, VOICE_ITEM, chat])
    await waitFor(
      () => {
        expect(router.state.location.pathname).toBe('/practice')
      },
      { timeout: 5_000 },
    )

    await router.navigate({ to: '/library' })
    await queryClient.refetchQueries()
    await settle()

    // Landing in Practice happens once: a later read of the setup never sends the learner back.
    expect(router.state.location.pathname).toBe('/library')
  })
})
