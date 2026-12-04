import { afterEach, describe, expect, it, vi } from 'vitest'

import { ANOTHER_SERVER, FAILED, READY, STARTING, fakeTauri, resetTauri } from '@/test/fake-tauri'

import {
  type LocalBackend,
  onLocalBackend,
  openLogs,
  readLocalBackend,
  restartLocalBackend,
  switchToAnotherServer,
  switchToThisComputer,
} from './local-backend'

afterEach(resetTauri)

/** Inside a Tauri app: `isTauri()` reads this global, which Tauri sets on the page. */
function inTauri() {
  vi.stubGlobal('isTauri', true)
}

/** The commands the UI invoked, by name, in order. */
const commands = (tauri: ReturnType<typeof fakeTauri>) => tauri.calls.map((call) => call.cmd)

describe('readLocalBackend', () => {
  it('is null in a browser, where there is no Tauri to ask', async () => {
    await expect(readLocalBackend()).resolves.toBeNull()
  })

  it('is null in the client and phone apps, which have no local backend command', async () => {
    inTauri()
    const tauri = fakeTauri(null)

    await expect(readLocalBackend()).resolves.toBeNull()
    expect(commands(tauri)).toEqual(['local_backend'])
  })

  it.each([READY, STARTING, FAILED, ANOTHER_SERVER])(
    "reports the all-in-one app's local backend: $choice, $state",
    async (backend) => {
      inTauri()
      const tauri = fakeTauri(backend)

      await expect(readLocalBackend()).resolves.toEqual(backend)
      expect(commands(tauri)).toEqual(['local_backend'])
    },
  )
})

describe('switching and restarting', () => {
  it('restarts the local backend', async () => {
    inTauri()
    const tauri = fakeTauri(FAILED)

    await expect(restartLocalBackend()).resolves.toEqual(STARTING)
    expect(commands(tauri)).toEqual(['restart_local_backend'])
  })

  it('uses this computer', async () => {
    inTauri()
    const tauri = fakeTauri(ANOTHER_SERVER)

    await expect(switchToThisComputer()).resolves.toMatchObject({
      choice: 'this_computer',
      state: 'starting',
      server: null,
    })
    expect(commands(tauri)).toEqual(['use_this_computer'])
  })

  it('uses another server, by its address', async () => {
    inTauri()
    const tauri = fakeTauri(READY)

    await expect(switchToAnotherServer('http://192.168.0.111:8080')).resolves.toEqual(
      ANOTHER_SERVER,
    )
    expect(tauri.calls).toEqual([
      { cmd: 'use_another_server', args: { server: 'http://192.168.0.111:8080' } },
    ])
  })

  it('passes on a switch Tauri refuses, such as a choice it could not save', async () => {
    inTauri()
    fakeTauri(READY, {
      // Tauri rejects with the command's error string.
      // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors
      use_another_server: () => Promise.reject('Permission denied (os error 13)'),
    })

    await expect(switchToAnotherServer('http://192.168.0.111:8080')).rejects.toBe(
      'Permission denied (os error 13)',
    )
  })

  it('opens the logs folder', async () => {
    inTauri()
    const tauri = fakeTauri(FAILED)

    await openLogs()

    expect(commands(tauri)).toEqual(['open_logs'])
  })
})

describe('onLocalBackend', () => {
  it('delivers every change Tauri announces, until it stops listening', async () => {
    inTauri()
    const tauri = fakeTauri(STARTING)
    const heard: LocalBackend[] = []

    const stop = await onLocalBackend((backend) => {
      heard.push(backend)
    })
    expect(tauri.listeners('local-backend')).toBe(1)

    await tauri.announce(READY)
    await tauri.announce(FAILED)
    expect(heard).toEqual([READY, FAILED])

    stop()
    await vi.waitFor(() => {
      expect(tauri.listeners('local-backend')).toBe(0)
    })
    expect(heard).toEqual([READY, FAILED])
  })
})
