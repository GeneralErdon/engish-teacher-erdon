import { existsSync } from 'node:fs'
import { cp, mkdir, mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import path from 'node:path'

import type { FullConfig } from '@playwright/test'
import { GenericContainer, Wait } from 'testcontainers'

import { apiBinary, distDir, repoRoot } from '../stack.js'
import { prepareMirrorFolder, startHfMirror } from './hf-mirror.js'
import { startLocalApi } from './local-api.js'

/**
 * Starts what the local-mode flows share, and returns its teardown:
 *
 * - **The Hugging Face mirror** (`hf-mirror.ts`), served by this process: tiny test models under
 *   the catalog's names. Its root is `process.env.VT_E2E_HF_MIRROR`, every api's `HF_ENDPOINT`.
 * - **WireMock** in a container (testcontainers), for the "An API" flow: `VT_E2E_WIREMOCK`, with
 *   the helpers of `../wiremock.ts`.
 * - **The app's api** in local mode (`local-api.ts`), the Rust binary that `cargo build -p vt-api`
 *   makes, on a fresh data folder: the pinned engines
 *   (`VT_E2E_ENGINES_DIR`: `VT_TEST_ENGINES_DIR` or the repository's `.engines`, which
 *   `just engines` lays out), serving a copy of the built UI. Its address is
 *   `VT_E2E_LOCAL_BASE_URL`, Playwright's `baseURL`; its logs are in `test-results/local/app/`.
 *   Flows that need a first run of their own start another api on another fresh folder.
 *
 * Everything the run writes but its logs lives in a temporary folder (`VT_E2E_WORK_DIR`), removed
 * at the end. The test models stay in their cache between runs (`hf-mirror.ts`).
 */

const WIREMOCK_IMAGE = 'wiremock/wiremock:3.13.2-alpine'
const WIREMOCK_PORT = 8080
const EXE = process.platform === 'win32' ? '.exe' : ''

export default async function globalSetup(config: FullConfig): Promise<() => Promise<void>> {
  if (!existsSync(path.join(distDir, 'index.html'))) {
    throw new Error(`No built UI in ${distDir}: run \`just e2e-local\`, which builds it first.`)
  }
  const engines = process.env.VT_TEST_ENGINES_DIR ?? path.join(repoRoot, '.engines')
  for (const engine of ['llama', 'whisper']) {
    const binary = path.join(engines, engine, `${engine}-server${EXE}`)
    if (!existsSync(binary)) {
      throw new Error(`${binary} is missing: run \`just e2e-local\`, which runs \`just engines\`.`)
    }
  }
  process.env.VT_E2E_ENGINES_DIR = engines
  if (!existsSync(apiBinary())) {
    throw new Error(`${apiBinary()} is missing: run \`just e2e-local\`, which builds it.`)
  }

  const cleanups: (() => Promise<unknown>)[] = []
  // Last started, first stopped. Every step runs, even after one fails.
  const teardown = async () => {
    const errors: unknown[] = []
    for (const cleanup of cleanups.reverse()) {
      try {
        await cleanup()
      } catch (error) {
        errors.push(error)
      }
    }
    if (errors.length > 0) throw new AggregateError(errors, 'The local e2e teardown failed')
  }
  try {
    const outputDir = config.projects[0]?.outputDir ?? path.join(import.meta.dirname, 'results')
    const logs = path.join(outputDir, 'logs')
    await mkdir(logs, { recursive: true })

    const workDir = await mkdtemp(path.join(tmpdir(), 'vt-e2e-local-'))
    cleanups.push(() => rm(workDir, { recursive: true, force: true }))
    process.env.VT_E2E_WORK_DIR = workDir
    // The run's own copy of the UI: a build started meanwhile empties `dist/` while it writes.
    const ui = path.join(workDir, 'ui')
    await cp(distDir, ui, { recursive: true })
    process.env.VT_E2E_UI_DIR = ui

    const served = path.join(workDir, 'mirror')
    await prepareMirrorFolder(served, path.join(logs, 'test-models.log'))
    const mirror = await startHfMirror(served, path.join(logs, 'hf-mirror.log'))
    cleanups.push(() => mirror.stop())
    process.env.VT_E2E_HF_MIRROR = mirror.url

    const wiremock = await new GenericContainer(WIREMOCK_IMAGE)
      .withExposedPorts(WIREMOCK_PORT)
      .withWaitStrategy(Wait.forHttp('/__admin/health', WIREMOCK_PORT))
      .start()
    cleanups.push(() => wiremock.stop())
    process.env.VT_E2E_WIREMOCK = `http://${wiremock.getHost()}:${String(wiremock.getMappedPort(WIREMOCK_PORT))}`

    const api = await startLocalApi('app', path.join(outputDir, 'app'))
    cleanups.push(() => api.stop())
    process.env.VT_E2E_LOCAL_BASE_URL = api.url
    process.env.VT_E2E_LOCAL_LOG_DIR = api.logDir
  } catch (error) {
    await teardown().catch(() => undefined) // the setup's own error says more
    throw error
  }
  return teardown
}
