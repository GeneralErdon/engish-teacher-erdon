import { describe, expect, it } from 'vitest'

/**
 * The two desktop flavours (spec: "Calls made while writing this up" → naming; "Tauri: the local
 * backend" → the overlay). `tauri.conf.json` is the base: Android and `just desktop` build from it
 * alone. `tauri build --config <overlay>` merges an overlay into it:
 * - `tauri.local.conf.json` makes the all-in-one app, the main download. It keeps the base name and
 *   identifier, and bundles the backend and the engines;
 * - `tauri.client.conf.json` makes "voice-tutor Client", with its own identifier and binary, so the
 *   two install side by side.
 *
 * The files are read with `fs` at run time, never imported: the Docker UI build type-checks the
 * tests without `src-tauri/` (Global Constraints).
 */

interface LinuxPackage {
  depends?: string[]
  recommends?: string[]
}

interface TauriConfig {
  productName?: string
  mainBinaryName?: string
  identifier?: string
  bundle?: {
    resources?: string[] | Record<string, string>
    linux?: { deb?: LinuxPackage; rpm?: LinuxPackage }
  }
}

/** The parts of Node's built-ins used here. */
interface NodeFs {
  readFileSync: (path: string, encoding: 'utf8') => string
}
interface NodeUrl {
  fileURLToPath: (url: string) => string
}

const IDENTIFIER = 'io.github.generalerdon.voicetutor'
// Through a variable: Vite rewrites `new URL('…', import.meta.url)` into an asset import when it
// transforms the file, which is what these files must never be.
const HERE = import.meta.url

/**
 * Node's `fs` and `url`, loaded by name: the app's type check has no Node types
 * (`tsconfig.app.json` lists only `vite/client`), and referencing them from this file would give
 * the whole app Node's globals.
 */
async function builtins(): Promise<[NodeFs, NodeUrl]> {
  const load = (specifier: string): Promise<unknown> => import(/* @vite-ignore */ specifier)
  return (await Promise.all([load('node:fs'), load('node:url')])) as [NodeFs, NodeUrl]
}

async function readConfig(name: string): Promise<TauriConfig> {
  const [{ readFileSync }, { fileURLToPath }] = await builtins()
  // As text: jsdom's URL is not the URL class Node's `fs` accepts.
  const path = fileURLToPath(new URL(`../../src-tauri/${name}`, HERE).href)
  return JSON.parse(readFileSync(path, 'utf8')) as TauriConfig
}

/** The folders a config bundles as resources, as text: either form Tauri accepts. */
function resources(config: TauriConfig): string {
  return JSON.stringify(config.bundle?.resources ?? [])
}

describe('Desktop flavours: the Tauri config and its overlays', () => {
  it('keeps the base name and identifier, so Android and `just desktop` keep them', async () => {
    const base = await readConfig('tauri.conf.json')

    expect(base.productName).toBe('voice-tutor')
    expect(base.identifier).toBe(IDENTIFIER)
    // The phone and the client build without a backend.
    expect(resources(base)).not.toMatch(/backend|engines/)
  })

  it('makes the client "voice-tutor Client", with its own identifier and binary', async () => {
    const client = await readConfig('tauri.client.conf.json')

    expect(client.productName).toBe('voice-tutor Client')
    expect(client.mainBinaryName).toBe('voice-tutor-client')
    expect(client.identifier).toBe(`${IDENTIFIER}.client`)
    expect(resources(client)).not.toMatch(/backend|engines/)
  })

  it('keeps the base identifier and name for the all-in-one app, the main download', async () => {
    const base = await readConfig('tauri.conf.json')
    const local = await readConfig('tauri.local.conf.json')

    // An overlay that leaves a key out keeps the base value.
    expect(local.identifier ?? base.identifier).toBe(IDENTIFIER)
    expect(local.productName ?? base.productName).toBe('voice-tutor')
  })

  it('bundles the backend and the engines in the all-in-one app', async () => {
    const local = await readConfig('tauri.local.conf.json')

    expect(local.bundle?.resources).toMatchObject({
      'backend/': 'backend/',
      'engines/': 'engines/',
    })
  })

  it("declares the engines' Linux libraries, and the Vulkan loader only as a recommendation", async () => {
    const linux = (await readConfig('tauri.local.conf.json')).bundle?.linux

    expect(linux?.deb?.depends).toEqual(expect.arrayContaining(['libgomp1', 'libssl3']))
    expect(linux?.rpm?.depends).toEqual(expect.arrayContaining(['libgomp', 'openssl-libs']))
    // Tauri's schema has `recommends` for both: a computer without Vulkan still installs the app,
    // whose engines then run on the CPU.
    expect(linux?.deb?.recommends).toEqual(expect.arrayContaining(['libvulkan1']))
    expect(linux?.rpm?.recommends).toEqual(expect.arrayContaining(['vulkan-loader']))
    for (const depends of [linux?.deb?.depends, linux?.rpm?.depends]) {
      expect(depends?.filter((name) => /vulkan/i.test(name))).toEqual([])
    }
  })

  it('lets the two flavours install side by side', async () => {
    const base = await readConfig('tauri.conf.json')
    const local = await readConfig('tauri.local.conf.json')
    const client = await readConfig('tauri.client.conf.json')

    // What each build gets: the overlay's value, else the base's.
    for (const key of ['identifier', 'productName', 'mainBinaryName'] as const) {
      expect(client[key] ?? base[key], key).not.toBe(local[key] ?? base[key])
    }
  })
})
