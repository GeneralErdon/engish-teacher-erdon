import type { Page } from '@playwright/test'

/**
 * Tauri, as the all-in-one app's page sees it, for a page served by the api in a browser.
 *
 * It injects (`page.addInitScript`) what `@tauri-apps/api` calls into: `window.isTauri`,
 * `window.__TAURI_INTERNALS__` (`invoke`, `transformCallback`…) and the event plugin's internals,
 * so `listen('local-backend')` works. Every command reaches this side (`page.exposeBinding`),
 * which answers the local backend's commands (`src-tauri/src/local/mod.rs`) and records each
 * one with its arguments, in order.
 *
 * The local backend starts ready on the api's address (`local_backend`). The state lives here,
 * not in the page, so it outlasts the reload that follows a switch: `use_another_server` makes it
 * "another server" (the api here is "off", as Tauri reports it once it stopped its api), and
 * `use_this_computer` makes it ready on the api again. The api itself keeps running: the flows
 * share it.
 */

export type LocalState = 'off' | 'starting' | 'ready' | 'failed'

/** `LocalBackend` of `src/lib/local-backend.ts`, as Tauri serialises it. */
export interface LocalBackend {
  choice: 'this_computer' | 'another_server'
  state: LocalState
  url: string | null
  server: string | null
  message: string | null
  logDir: string
}

export interface BridgeCall {
  cmd: string
  args: Record<string, unknown>
}

/** The local backend's own commands: what the app asks Tauri to do. */
const COMMANDS = new Set([
  'local_backend',
  'restart_local_backend',
  'use_this_computer',
  'use_another_server',
  'open_logs',
])

export class TauriBridge {
  /** Every `invoke`, in order, the event plugin's included. */
  readonly calls: BridgeCall[] = []
  private backend: LocalBackend
  private readonly page: Page
  private readonly api: string

  private constructor(page: Page, api: string, logDir: string) {
    this.page = page
    this.api = api
    this.backend = {
      choice: 'this_computer',
      state: 'ready',
      url: api,
      server: null,
      message: null,
      logDir,
    }
  }

  /** Install it on `page` before its first navigation: the api at `api`, ready. */
  static async install(page: Page, { api, logDir }: { api: string; logDir: string }) {
    const bridge = new TauriBridge(page, api, logDir)
    await page.exposeBinding(
      '__vtTauriInvoke',
      (_source, cmd: string, args: Record<string, unknown> | undefined) =>
        bridge.invoke(cmd, args ?? {}),
    )
    await page.addInitScript(injectTauri)
    return bridge
  }

  /** The local backend as `local_backend` answers now. */
  get state(): LocalBackend {
    return { ...this.backend }
  }

  /** The local backend's commands the app sent, in order: `invoke`s minus the event plugin's. */
  commands(): BridgeCall[] {
    return this.calls.filter((call) => COMMANDS.has(call.cmd))
  }

  /** Tauri announces a change of the local backend (the `local-backend` event). */
  async emit(backend: Partial<LocalBackend>): Promise<void> {
    this.backend = { ...this.backend, ...backend }
    const payload = this.state
    await this.page.evaluate(
      ([event, data]) => {
        ;(window as unknown as BridgeWindow).__vtTauriEmit(event, data)
      },
      ['local-backend', payload] as const,
    )
  }

  private invoke(cmd: string, args: Record<string, unknown>): Answer {
    this.calls.push({ cmd, args })
    switch (cmd) {
      case 'local_backend':
      case 'restart_local_backend':
        return { value: this.state }
      case 'use_this_computer':
        this.backend = { ...this.backend, choice: 'this_computer', state: 'ready', url: this.api }
        return { value: this.state }
      case 'use_another_server': {
        const { server } = args
        if (typeof server !== 'string') return { error: 'invalid args `server`' }
        this.backend = {
          ...this.backend,
          choice: 'another_server',
          state: 'off',
          url: null,
          server,
        }
        return { value: this.state }
      }
      case 'open_logs':
        return { value: null }
      default:
        // The event plugin is answered in the page; this only records it.
        if (cmd.startsWith('plugin:event|')) return { value: null }
        return { error: `Command ${cmd} not found` }
    }
  }
}

/** What reaches the page: a value, or Tauri's error (a string) for `invoke` to reject with. */
type Answer = { value: unknown } | { error: string }

interface BridgeWindow {
  __vtTauriInvoke: (cmd: string, args: unknown) => Promise<Answer>
  __vtTauriEmit: (event: string, payload: unknown) => void
}

/**
 * Runs in the page before its own scripts (on every load). Self-contained: Playwright sends its
 * source, not its closure.
 */
function injectTauri() {
  type Callback = (data: unknown) => unknown
  const callbacks = new Map<number, Callback>()
  const listeners = new Map<string, Set<number>>()
  let nextId = 1
  const page = window as unknown as Record<string, unknown> & {
    __vtTauriInvoke: (cmd: string, args: unknown) => Promise<{ value?: unknown; error?: string }>
  }

  const transformCallback = (callback?: Callback, once = false) => {
    const id = nextId++
    callbacks.set(id, (data) => {
      if (once) callbacks.delete(id)
      return callback?.(data)
    })
    return id
  }
  const unregisterListener = (event: string, id: number) => {
    listeners.get(event)?.delete(id)
    callbacks.delete(id)
  }

  page.isTauri = true
  page.__TAURI_INTERNALS__ = {
    metadata: {
      currentWindow: { label: 'main' },
      currentWebview: { windowLabel: 'main', label: 'main' },
    },
    callbacks,
    transformCallback,
    unregisterCallback: (id: number) => callbacks.delete(id),
    runCallback: (id: number, data: unknown) => callbacks.get(id)?.(data),
    convertFileSrc: (file: string, protocol = 'asset') =>
      `${protocol}://localhost/${encodeURIComponent(file)}`,
    invoke: async (cmd: string, args: Record<string, unknown> = {}) => {
      // The event plugin lives in the page: its handlers are this page's callbacks.
      if (cmd === 'plugin:event|listen') {
        const event = String(args.event)
        const handler = Number(args.handler)
        const ids = listeners.get(event) ?? new Set<number>()
        ids.add(handler)
        listeners.set(event, ids)
        void page.__vtTauriInvoke(cmd, { event, handler })
        return handler // the event id `unlisten` gets back
      }
      if (cmd === 'plugin:event|unlisten') {
        unregisterListener(String(args.event), Number(args.eventId))
        void page.__vtTauriInvoke(cmd, args)
        return null
      }
      const answer = await page.__vtTauriInvoke(cmd, args)
      // Tauri rejects with the command's error as it is: a string.
      // eslint-disable-next-line @typescript-eslint/only-throw-error
      if ('error' in answer) throw answer.error
      return answer.value
    },
  }
  page.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener }
  page.__vtTauriEmit = (event: string, payload: unknown) => {
    for (const id of listeners.get(event) ?? []) callbacks.get(id)?.({ event, id, payload })
  }
}
