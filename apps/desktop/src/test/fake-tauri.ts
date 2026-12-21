import { act, cleanup } from '@testing-library/react'
import { clearMocks, mockIPC } from '@tauri-apps/api/mocks'
import { onTestFinished, vi } from 'vitest'

import type { LocalBackend } from '@/lib/local-backend'
import { setLocalBackend } from '@/lib/platform'

type Args = Record<string, unknown>
type Command = (args: Args) => unknown

/** Where the all-in-one app keeps its logs, as `local_backend` reports it. */
export const LOG_DIR = '/home/learner/.local/share/io.github.generalerdon.voicetutor/logs'

/** The api Tauri started answers on this computer, on the port Tauri picked. */
export const READY: LocalBackend = {
  choice: 'this_computer',
  state: 'ready',
  url: 'http://127.0.0.1:43123',
  server: null,
  message: null,
  logDir: LOG_DIR,
  token: null,
}

/** Tauri started the api and waits for `/healthz`: no URL yet. */
export const STARTING: LocalBackend = { ...READY, state: 'starting', url: null }

/** The api would not stay up (3 exits in 2 minutes): what happened and the end of its log. */
export const FAILED: LocalBackend = {
  ...READY,
  state: 'failed',
  url: null,
  message:
    "The api stopped 3 times in 2 minutes. The end of its log: ModuleNotFoundError: No module named 'uvicorn'",
}

/** Another server is the saved choice: nothing runs on this computer. */
export const ANOTHER_SERVER: LocalBackend = {
  choice: 'another_server',
  state: 'off',
  url: null,
  server: 'http://192.168.0.111:8080',
  message: null,
  logDir: LOG_DIR,
  token: null,
}

/** This launch's token of the api inside the phone app: obviously fake. */
export const PHONE_TOKEN = 'fake-token-0123'

/** Where the phone app keeps the api's logs (its private data folder). */
export const PHONE_LOG_DIR = '/data/user/0/io.github.generalerdon.voicetutor/files/logs'

/** The phone app's own api, inside the app, ready on a loopback port, guarded by its token. */
export const THIS_PHONE: LocalBackend = {
  choice: 'this_phone',
  state: 'ready',
  url: 'http://127.0.0.1:43123',
  server: null,
  message: null,
  logDir: PHONE_LOG_DIR,
  token: PHONE_TOKEN,
}

/** The phone app on another server: nothing runs inside the app, so there is no token. */
export const PHONE_ON_ANOTHER_SERVER: LocalBackend = { ...ANOTHER_SERVER, logDir: PHONE_LOG_DIR }

/** `backend` as the Rust side sends it without a token: the `token` field left out. */
export function withoutToken(backend: LocalBackend): LocalBackend {
  return Object.fromEntries(
    Object.entries(backend).filter(([key]) => key !== 'token'),
  ) as unknown as LocalBackend
}

/** The phone app's web view (Android System WebView). */
export const ANDROID_UA =
  'Mozilla/5.0 (Linux; Android 15; Pixel 9 Build/AP4A; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/131.0.0.0 Mobile Safari/537.36'

/** The desktop app's web view (WebKitGTK on Linux). */
export const DESKTOP_UA =
  'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15'

/** The page runs in the web view whose user agent is `ua`, until the test ends. */
export function withUserAgent(ua: string) {
  const spy = vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue(ua)
  onTestFinished(() => {
    spy.mockRestore()
  })
}

/**
 * The phone app, with `backend` read by main.tsx before the app loaded: the Android web view, and
 * Tauri's commands as the embedded backend registers them (the desktop's names: "This phone" is
 * `use_this_computer`). `commands` replaces some of them.
 */
export function asPhone(
  backend: LocalBackend = THIS_PHONE,
  commands: Record<string, Command> = {},
): FakeTauri {
  withUserAgent(ANDROID_UA)
  setLocalBackend(backend)
  const tauri = fakeTauri(backend, {
    use_this_computer: () => {
      tauri.backend = { ...THIS_PHONE, state: 'starting', url: null, token: null }
      return tauri.backend
    },
    ...commands,
  })
  return tauri
}

export interface FakeTauri {
  /**
   * What `local_backend` answers. `null` is the client or phone app, which has none of the local
   * backend's commands: Tauri rejects them as unknown.
   */
  backend: LocalBackend | null
  /** Every command the UI invoked, in order, with its arguments; the event plumbing left out. */
  calls: { cmd: string; args: Args }[]
  /** The arguments of each call to `cmd`. */
  invoked: (cmd: string) => Args[]
  /** How many listeners the page has on `event`. */
  listeners: (event: string) => number
  /**
   * Tauri emits `event` to the page. Waits until something listens (listening is asynchronous),
   * then delivers it inside `act`.
   */
  emit: (event: string, payload: unknown) => Promise<void>
  /** The local backend changes, and Tauri announces it with the `local-backend` event. */
  announce: (backend: LocalBackend) => Promise<void>
}

/** The parts of the IPC internals `mockIPC` installs that the fake delivers events through. */
interface Internals {
  runCallback: (id: number, data: unknown) => void
}

function internals(): Internals {
  return (window as unknown as { __TAURI_INTERNALS__: Internals }).__TAURI_INTERNALS__
}

/** How Tauri answers a command the app does not register. */
function unknownCommand(cmd: string): Promise<never> {
  // Tauri rejects with this plain string, not an Error; the fake does the same.
  // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors
  return Promise.reject(`Command ${cmd} not found`)
}

/**
 * The Tauri side of the desktop app, over `mockIPC`: the local backend's commands
 * (`apps/desktop/src-tauri/src/local/mod.rs`) and the `listen`/`unlisten`/`emit` of the event
 * plugin, so tests can see who listens.
 *
 * The commands change `backend` as the Rust side does and return it, without announcing it: tests
 * announce changes themselves (`announce`), when they want the page to hear them. `commands`
 * replaces or adds commands, for instance one that never answers or one that fails.
 *
 * Pair with `resetTauri` after each test.
 */
export function fakeTauri(
  backend: LocalBackend | null = READY,
  commands: Record<string, Command> = {},
): FakeTauri {
  const listening: { event: string; handler: number }[] = []
  const ofEvent = (event: string) => listening.filter((listener) => listener.event === event)

  const fake: FakeTauri = {
    backend,
    calls: [],
    invoked: (cmd) => fake.calls.filter((call) => call.cmd === cmd).map((call) => call.args),
    listeners: (event) => ofEvent(event).length,
    async emit(event, payload) {
      await vi.waitFor(
        () => {
          if (ofEvent(event).length === 0) throw new Error(`nothing listens to ${event}`)
        },
        { timeout: 3_000 },
      )
      await act(async () => {
        for (const { handler } of ofEvent(event)) {
          internals().runCallback(handler, { event, id: handler, payload })
        }
        await Promise.resolve()
      })
    },
    async announce(next) {
      fake.backend = next
      await fake.emit('local-backend', next)
    },
  }

  const change = (patch: Partial<LocalBackend>): LocalBackend => {
    fake.backend = { ...(fake.backend as LocalBackend), ...patch }
    return fake.backend
  }

  /** The all-in-one app's commands, as `local/mod.rs` registers them. */
  const local: Record<string, Command> = {
    local_backend: () => fake.backend,
    restart_local_backend: () => change({ state: 'starting', url: null, message: null }),
    use_this_computer: () => {
      const idle = fake.backend?.state === 'off' || fake.backend?.state === 'failed'
      return change({
        choice: 'this_computer',
        server: null,
        ...(idle ? { state: 'starting' as const, message: null } : {}),
      })
    },
    use_another_server: (args) =>
      change({
        choice: 'another_server',
        server: args['server'] as string,
        state: 'off',
        url: null,
        message: null,
      }),
    open_logs: () => null,
  }

  mockIPC((cmd, payload) => {
    const args = (payload ?? {}) as Args
    switch (cmd) {
      case 'plugin:event|listen': {
        const handler = args['handler'] as number
        listening.push({ event: args['event'] as string, handler })
        // The event id `unlisten` is later called with: the handler's own id, as mockIPC does.
        return handler
      }
      case 'plugin:event|unlisten': {
        const index = listening.findIndex(
          (listener) => listener.event === args['event'] && listener.handler === args['eventId'],
        )
        if (index !== -1) listening.splice(index, 1)
        return null
      }
    }
    fake.calls.push({ cmd, args })
    const command = commands[cmd] ?? (fake.backend ? local[cmd] : undefined)
    return command ? command(args) : unknownCommand(cmd)
  })
  return fake
}

/**
 * After each test: unmount first, so components unlisten while the fake still answers (their
 * cleanup runs a tick later), then remove the fake and forget the local backend main.tsx read.
 */
export async function resetTauri() {
  cleanup()
  await new Promise((resolve) => setTimeout(resolve, 0))
  clearMocks()
  setLocalBackend(null)
}

/** An answer the test gives when it chooses: a command or request still in flight meanwhile. */
export function deferred<T>() {
  let resolve: (value: T) => void = () => undefined
  let reject: (reason: unknown) => void = () => undefined
  const promise = new Promise<T>((onResolve, onReject) => {
    resolve = onResolve
    reject = onReject
  })
  return { promise, resolve, reject }
}

/** The part of Node's `process` this file listens on (the app's types have no Node). */
interface RejectionEvents {
  on: (event: 'unhandledRejection', listener: (reason: unknown) => void) => void
  off: (event: 'unhandledRejection', listener: (reason: unknown) => void) => void
}

/**
 * The rejections nobody handled during this test: a `void promise` whose failure the UI drops.
 * Vitest reports them for the whole run; this pins them on the test that caused them. Node
 * reports them a tick after they happen: wait (`settle`) before reading.
 */
export function unhandledRejections(): unknown[] {
  const reasons: unknown[] = []
  const events = (globalThis as unknown as { process: RejectionEvents }).process
  const listener = (reason: unknown) => {
    reasons.push(reason)
  }
  events.on('unhandledRejection', listener)
  onTestFinished(() => {
    events.off('unhandledRejection', listener)
  })
  return reasons
}

/** Lets pending promises, and Node's unhandled-rejection check, run. */
export function settle(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 10))
}
