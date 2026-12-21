import { afterEach, describe, expect, it, vi } from 'vitest'

import { setLocalBackend } from '@/lib/platform'
import { READY, THIS_PHONE, withoutToken } from '@/test/fake-tauri'

import { fetchClient } from './client'
import { ApiError, RequestTimeout } from './errors'

/** `fetch` against an api that never answers: like the real one, it gives up when aborted. */
const silentApi = () =>
  vi.fn(
    (request: Request) =>
      new Promise<Response>((_resolve, reject) => {
        request.signal.addEventListener('abort', () => {
          reject(new DOMException('The operation was aborted.', 'AbortError'))
        })
      }),
  )

/** Whether `promise` has settled, without waiting for it. */
async function settled(promise: Promise<unknown>) {
  let done = false
  promise.then(
    () => (done = true),
    () => (done = true),
  )
  await Promise.resolve()
  await Promise.resolve()
  return done
}

describe('fetchClient', () => {
  afterEach(() => {
    vi.useRealTimers()
  })

  it('throws ApiError for non-2xx answers, even without a JSON body', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(new Response('<html>', { status: 503 })))

    await expect(fetchClient.GET('/healthz')).rejects.toEqual(
      new ApiError(503, 'Request failed with HTTP 503'),
    )
  })

  it('returns data for 2xx answers', async () => {
    const health = { status: 'ok', service: 'api', version: '0.1.0' }
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(Response.json(health)))

    const { data } = await fetchClient.GET('/healthz')

    expect(data).toEqual(health)
  })

  it('gives up on a read the api has not answered within 20 s', async () => {
    vi.useFakeTimers()
    vi.stubGlobal('fetch', silentApi())

    const read = fetchClient.GET('/healthz')
    const failure = expect(read).rejects.toThrow('The api did not answer within 20 s.')
    await vi.advanceTimersByTimeAsync(19_999)
    expect(await settled(read)).toBe(false)
    await vi.advanceTimersByTimeAsync(1)

    await failure
    await expect(read).rejects.toBeInstanceOf(RequestTimeout)
  })

  it('waits up to 90 s for anything but a read: the model test alone may take 60 s', async () => {
    vi.useFakeTimers()
    vi.stubGlobal('fetch', silentApi())

    const test = fetchClient.POST('/v1/llm/test', {
      body: { provider_id: 'environment', model: 'm' },
    })
    const failure = expect(test).rejects.toThrow('The api did not answer within 90 s.')
    await vi.advanceTimersByTimeAsync(89_999)
    expect(await settled(test)).toBe(false)
    await vi.advanceTimersByTimeAsync(1)

    await failure
  })

  it('still lets the caller cancel: that is not a timeout', async () => {
    vi.stubGlobal('fetch', silentApi())
    const caller = new AbortController()

    const read = fetchClient.GET('/healthz', { signal: caller.signal })
    caller.abort()

    await expect(read).rejects.toMatchObject({ name: 'AbortError' })
  })
})

describe("fetchClient and the phone's token", () => {
  afterEach(() => {
    setLocalBackend(null)
  })

  /** `fetch` answering every request with `{}`; the requests it got. */
  function recording() {
    const fetch = vi.fn<(request: Request) => Promise<Response>>(() =>
      Promise.resolve(Response.json({})),
    )
    vi.stubGlobal('fetch', fetch)
    return () => fetch.mock.calls.map(([request]) => request)
  }

  it('adds the bearer token on the phone', async () => {
    const requests = recording()
    setLocalBackend({ ...THIS_PHONE, token: 'fake-token' })

    await fetchClient.GET('/healthz')
    await fetchClient.POST('/v1/llm/test', { body: { provider_id: 'environment', model: 'm' } })

    expect(requests().map((request) => request.headers.get('Authorization'))).toEqual([
      'Bearer fake-token',
      'Bearer fake-token',
    ])
  })

  it('sends no Authorization header on desktop, where the api has no token', async () => {
    const requests = recording()
    setLocalBackend(READY) // token: null

    await fetchClient.GET('/healthz')

    expect(requests()[0]?.headers.has('Authorization')).toBe(false)
  })

  it('sends none when the backend says nothing of a token, nor in a browser', async () => {
    const requests = recording()
    // The Rust side leaves `token` out when it has none.
    setLocalBackend(withoutToken(READY))
    await fetchClient.GET('/healthz')
    setLocalBackend(null)
    await fetchClient.GET('/healthz')

    expect(requests().map((request) => request.headers.has('Authorization'))).toEqual([
      false,
      false,
    ])
  })

  it("reads the token at each request: the next launch's token, not the first one", async () => {
    const requests = recording()
    setLocalBackend({ ...THIS_PHONE, token: 'fake-token' })
    await fetchClient.GET('/healthz')
    setLocalBackend({ ...THIS_PHONE, token: 'fake-token-0123' })
    await fetchClient.GET('/healthz')

    expect(requests().map((request) => request.headers.get('Authorization'))).toEqual([
      'Bearer fake-token',
      'Bearer fake-token-0123',
    ])
  })
})
