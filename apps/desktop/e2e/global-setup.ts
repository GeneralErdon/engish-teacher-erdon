import { existsSync } from 'node:fs'
import { cp, mkdir, mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import path from 'node:path'

import type { FullConfig } from '@playwright/test'
import { GenericContainer, type StartedTestContainer, Wait } from 'testcontainers'

import {
  apiEnvironment,
  desktopDir,
  distDir,
  freePort,
  startApi,
  stopProcess,
  waitForHealth,
} from './stack.js'

/**
 * Starts the stack the end-to-end tests run against, and returns its teardown:
 *
 * - WireMock in a container (testcontainers), standing in for every model server. Its URL is
 *   `process.env.VT_E2E_WIREMOCK`: stub with `POST /__admin/mappings`, read what the api sent
 *   with `GET /__admin/requests`. The api's environment provider is `<wiremock>/env/v1`, model
 *   `env-model`; speech is under `/stt/v1`, `/tts/v1` and `/stt-gpu/v1`, pronunciation under
 *   `/pron`.
 * - The api (the Rust binary: `VT_E2E_API_BIN`, else Cargo's `debug/vt-api`, which `just e2e`
 *   builds; `stack.ts`'s `startApi`) on a free port, with a new database in a temporary
 *   directory, serving a copy of the built UI (`apps/desktop/dist`), at
 *   `process.env.VT_E2E_UI_DIR`. Its origin is `process.env.VT_E2E_BASE_URL`, Playwright's
 *   `baseURL`. Its log is `test-results/api.log`, at `process.env.VT_E2E_API_LOG`.
 *
 * The api runs from the temporary directory and gets none of the caller's `VT_*` variables, so
 * the developer's `.env` (which `just` also loads) never reaches it: no real key goes to the mock.
 */

const WIREMOCK_IMAGE = 'wiremock/wiremock:3.13.2-alpine'
const WIREMOCK_PORT = 8080

export default async function globalSetup(config: FullConfig): Promise<() => Promise<void>> {
  if (!existsSync(path.join(distDir, 'index.html'))) {
    throw new Error(`No built UI in ${distDir}: run \`just e2e\`, which builds it first.`)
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
    if (errors.length > 0) throw new AggregateError(errors, 'The e2e teardown failed')
  }
  try {
    const wiremock = await startWireMock()
    cleanups.push(() => wiremock.stop())
    const wiremockUrl = `http://${wiremock.getHost()}:${String(wiremock.getMappedPort(WIREMOCK_PORT))}`
    process.env.VT_E2E_WIREMOCK = wiremockUrl

    const workDir = await mkdtemp(path.join(tmpdir(), 'vt-e2e-'))
    cleanups.push(() => rm(workDir, { recursive: true, force: true }))
    // The run's own copy of the UI: a build started meanwhile (another `just e2e`, say) empties
    // `dist/` while it writes, and the api would serve nothing for that moment.
    const ui = path.join(workDir, 'ui')
    await cp(distDir, ui, { recursive: true })
    process.env.VT_E2E_UI_DIR = ui

    const port = await freePort()
    const baseUrl = `http://127.0.0.1:${String(port)}`
    const logDir = config.projects[0]?.outputDir ?? path.join(desktopDir, 'test-results')
    await mkdir(logDir, { recursive: true })
    const logFile = path.join(logDir, 'api.log')
    process.env.VT_E2E_API_LOG = logFile
    const env = apiEnvironment({ port, workDir, wiremockUrl, uiDir: ui })
    const api = await startApi(env, workDir, logFile)
    cleanups.push(() => stopProcess(api))

    await waitForHealth(baseUrl, api, logFile)
    process.env.VT_E2E_BASE_URL = baseUrl
  } catch (error) {
    await teardown().catch(() => undefined) // the setup's own error says more
    throw error
  }
  return teardown
}

function startWireMock(): Promise<StartedTestContainer> {
  return new GenericContainer(WIREMOCK_IMAGE)
    .withExposedPorts(WIREMOCK_PORT)
    .withWaitStrategy(Wait.forHttp('/__admin/health', WIREMOCK_PORT))
    .start()
}
