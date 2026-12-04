import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'

/**
 * The all-in-one app's local backend: the api it runs on this computer (Rust `src/local`).
 * The client and the phone apps have none: their Tauri knows none of these commands.
 */
export type LocalState = 'off' | 'starting' | 'ready' | 'failed'

export interface LocalBackend {
  choice: 'this_computer' | 'another_server'
  state: LocalState
  /** The api's address once it answers (`ready`). */
  url: string | null
  /** The other server, when that is the choice. */
  server: string | null
  /** Why it failed: what happened and the end of its log. */
  message: string | null
  logDir: string
}

const EVENT = 'local-backend'

/** The local backend, or `null` in a browser, the client app and the phone app. */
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
