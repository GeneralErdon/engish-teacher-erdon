import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'

/**
 * The app's own backend: the api the all-in-one app runs on this computer (Rust `src/local`), or
 * the one the phone app runs inside itself (Rust `src/embedded`). The client app has none: its
 * Tauri knows none of these commands.
 */
export type LocalState = 'off' | 'starting' | 'ready' | 'failed'

export interface LocalBackend {
  /** `this_phone` only in the phone app, `this_computer` only in the all-in-one app. */
  choice: 'this_computer' | 'this_phone' | 'another_server'
  state: LocalState
  /** The api's address once it answers (`ready`). */
  url: string | null
  /** The other server, when that is the choice. */
  server: string | null
  /** Why it failed: what happened and the end of its log. */
  message: string | null
  logDir: string
  /** The phone's api wants it on every request; absent (or `null`) everywhere else. */
  token?: string | null
}

const EVENT = 'local-backend'

/** The app's own backend, or `null` in a browser and the client app. */
export async function readLocalBackend(): Promise<LocalBackend | null> {
  try {
    return await invoke<LocalBackend>('local_backend')
  } catch {
    return null // not Tauri, or a Tauri without the local backend's commands
  }
}

/** Every change of the local backend; resolves to the function that stops listening. */
export function onLocalBackend(listener: (backend: LocalBackend) => void): Promise<() => void> {
  return listen<LocalBackend>(EVENT, (event) => {
    listener(event.payload)
  })
}

export function restartLocalBackend(): Promise<LocalBackend> {
  return invoke<LocalBackend>('restart_local_backend')
}

export function switchToThisComputer(): Promise<LocalBackend> {
  return invoke<LocalBackend>('use_this_computer')
}

export function switchToAnotherServer(server: string): Promise<LocalBackend> {
  return invoke<LocalBackend>('use_another_server', { server })
}

export function openLogs(): Promise<void> {
  return invoke<undefined>('open_logs')
}
