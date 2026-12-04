import { QueryClient, QueryObserver } from '@tanstack/react-query'
import { afterEach, describe, expect, it, vi } from 'vitest'

import {
  FIRST_RUN,
  RECOGNITION_ITEM,
  SETUP_READY,
  SYSTEM,
  VOICE_ITEM,
  chatItem,
  fakeApi,
} from '@/test/fake-api'
import { MESSAGES, done, downloading, failed, running, stopped, waiting } from '@/test/first-run'

import { gigabytes, setupQuery, systemQuery } from './use-setup'

afterEach(() => {
  vi.useRealTimers()
})

function fetching(api = fakeApi()) {
  vi.stubGlobal('fetch', api.fetch)
  return api
}

/** `setupQuery` observed, as a mounted component would; time is the test's to move. */
async function watching(api: ReturnType<typeof fakeApi>) {
  vi.useFakeTimers()
  const observer = new QueryObserver(new QueryClient(), setupQuery)
  const unsubscribe = observer.subscribe(() => undefined)
  await vi.advanceTimersByTimeAsync(0)
  return {
    reads: () => api.calls('GET /v1/setup'),
    after: (ms: number) => vi.advanceTimersByTimeAsync(ms),
    unsubscribe,
  }
}

describe('setupQuery', () => {
  it('reads GET /v1/setup', async () => {
    const api = fetching()
    api.setup = structuredClone(FIRST_RUN)

    expect(await new QueryClient().query(setupQuery)).toEqual(FIRST_RUN)
    expect(api.requests).toEqual(['GET /v1/setup'])
  })

  it('asks again every second while the downloads run, and stops once they stopped', async () => {
    const api = fetching()
    api.setup = running([
      done(RECOGNITION_ITEM),
      downloading(VOICE_ITEM, 129, 258),
      waiting(chatItem('medium')),
    ])
    const setup = await watching(api)
    expect(setup.reads()).toBe(1)

    await setup.after(1000)
    expect(setup.reads()).toBe(2)
    // Between two downloads (the engines restart) nothing downloads, but the queue still runs.
    api.setup = running([done(RECOGNITION_ITEM), waiting(VOICE_ITEM), waiting(chatItem('medium'))])
    await setup.after(1000)
    expect(setup.reads()).toBe(3)

    // Kokoro failed: the queue stopped, and nothing changes by itself any more.
    api.setup = stopped([
      done(RECOGNITION_ITEM),
      failed(VOICE_ITEM, MESSAGES.diskFull),
      chatItem('medium'),
    ])
    await setup.after(1000)
    expect(setup.reads()).toBe(4)
    await setup.after(5000)
    expect(setup.reads()).toBe(4)
    setup.unsubscribe()
  })

  it.each([
    ['a fresh install, before Start', FIRST_RUN],
    ['everything there', SETUP_READY],
  ])('does not ask again when the queue is not running: %s', async (_, state) => {
    const api = fetching()
    api.setup = structuredClone(state)

    const setup = await watching(api)
    await setup.after(5000)

    expect(setup.reads()).toBe(1)
    setup.unsubscribe()
  })
})

describe('systemQuery', () => {
  it('reads GET /v1/system', async () => {
    const api = fetching()

    expect(await new QueryClient().query(systemQuery)).toEqual(SYSTEM)
    expect(api.requests).toEqual(['GET /v1/system'])
  })
})

describe('gigabytes', () => {
  it.each([
    [122880, '120 GB'],
    [32768, '32 GB'],
    [10240, '10 GB'],
    [10239, '10 GB'], // rounds up to ten: no "10.0 GB"
    [7680, '7.5 GB'],
    [2374, '2.3 GB'],
    [2048, '2 GB'],
    [522, '0.5 GB'],
    [100, '0.1 GB'],
    [0, '0 GB'],
  ])('shows %i MiB as %s', (mib, shown) => {
    expect(gigabytes(mib)).toBe(shown)
  })
})
