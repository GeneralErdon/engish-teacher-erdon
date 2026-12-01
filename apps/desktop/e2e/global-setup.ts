import { type ChildProcess, spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { createWriteStream, existsSync } from 'node:fs'
import { mkdir, mkdtemp, readFile, rm } from 'node:fs/promises'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import path from 'node:path'

import type { FullConfig } from '@playwright/test'
import { GenericContainer, type StartedTestContainer, Wait } from 'testcontainers'

/**
 * Starts the stack the end-to-end tests run against, and returns its teardown:
 *
 * - WireMock in a container (testcontainers), standing in for every model server. Its URL is
 *   `process.env.VT_E2E_WIREMOCK`: stub with `POST /__admin/mappings`, read what the api sent
 *   with `GET /__admin/requests`. The api's environment provider is `<wiremock>/env/v1`, model
 *   `env-model`; speech is under `/stt/v1`, `/tts/v1` and `/stt-gpu/v1`, pronunciation under
 *   `/pron`.
 * - The api (`uv run python -m vt_api`) on a free port, with a new encrypted database in a
 *   temporary directory, serving the built UI (`apps/desktop/dist`). Its origin is
 *   `process.env.VT_E2E_BASE_URL`, Playwright's `baseURL`. Its log is `test-results/api.log`.
 *
 * The api runs from the temporary directory and gets none of the caller's `VT_*` variables, so
 * the developer's `.env` (which `just` also loads) never reaches it: no real key goes to the mock.
 */

const WIREMOCK_IMAGE = 'wiremock/wiremock:3.13.2-alpine'
const WIREMOCK_PORT = 8080
const API_START_TIMEOUT_MS = 60_000
const API_STOP_TIMEOUT_MS = 10_000

const desktopDir = path.resolve(import.meta.dirname, '..')
const repoRoot = path.resolve(desktopDir, '..', '..')
const uiDir = path.join(desktopDir, 'dist')

export default async function globalSetup(config: FullConfig): Promise<() => Promise<void>> {
  if (!existsSync(path.join(uiDir, 'index.html'))) {
    throw new Error(`No built UI in ${uiDir}: run \`just e2e\`, which builds it first.`)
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

    const port = await freePort()
    const baseUrl = `http://127.0.0.1:${String(port)}`
    const logDir = config.projects[0]?.outputDir ?? path.join(desktopDir, 'test-results')
    await mkdir(logDir, { recursive: true })
    const logFile = path.join(logDir, 'api.log')
    const api = await startApi(apiEnvironment({ port, workDir, wiremockUrl }), workDir, logFile)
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

function apiEnvironment({
  port,
  workDir,
  wiremockUrl,
}: {
  port: number
  workDir: string
  wiremockUrl: string
}): NodeJS.ProcessEnv {
  const inherited = Object.entries(process.env).filter(([name]) => !name.startsWith('VT_'))
  return {
    ...Object.fromEntries(inherited),
    // Never touch the developer's keyring, whatever VT_KEYRING says.
    PYTHON_KEYRING_BACKEND: 'keyring.backends.null.Keyring',
    VT_HOST: '127.0.0.1',
    VT_PORT: String(port),
    VT_UI_DIR: uiDir,
    VT_DATABASE_URL: `sqlite:///${path.join(workDir, 'e2e.db')}`,
    VT_SECRET_KEY: randomBytes(32).toString('base64'),
    VT_SECRET_KEY_FILE: path.join(workDir, 'secret.key'),
    VT_KEYRING: 'false',
    VT_NOTES_DIR: path.join(workDir, 'notes'),
    VT_LLM_PROVIDER: 'openai_compatible',
    VT_LLM_BASE_URL: `${wiremockUrl}/env/v1`,
    VT_LLM_MODEL: 'env-model',
    VT_STT_BASE_URL: `${wiremockUrl}/stt/v1`,
    VT_TTS_BASE_URL: `${wiremockUrl}/tts/v1`,
    VT_STT_GPU_BASE_URL: `${wiremockUrl}/stt-gpu/v1`,
    VT_PRON_BASE_URL: `${wiremockUrl}/pron`,
  }
}

async function startApi(
  env: NodeJS.ProcessEnv,
  cwd: string,
  logFile: string,
): Promise<ChildProcess> {
  const log = createWriteStream(logFile)
  const api = spawn('uv', ['run', '--project', repoRoot, 'python', '-m', 'vt_api'], {
    cwd,
    env,
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  api.stdout.pipe(log)
  api.stderr.pipe(log)
  // Fails here when `uv` cannot be run at all, e.g. when it is not on PATH.
  await new Promise((resolve, reject) => {
    api.once('spawn', resolve)
    api.once('error', reject)
  })
  return api
}

async function waitForHealth(baseUrl: string, api: ChildProcess, logFile: string): Promise<void> {
  const deadline = Date.now() + API_START_TIMEOUT_MS
  while (Date.now() < deadline) {
    if (api.exitCode !== null || api.signalCode !== null) {
      throw new Error(`The api exited before it answered:\n${await tail(logFile)}`)
    }
    try {
      const response = await fetch(`${baseUrl}/healthz`, { signal: AbortSignal.timeout(2_000) })
      if (response.ok) return
    } catch {
      // Not listening yet.
    }
    await new Promise((resolve) => setTimeout(resolve, 250))
  }
  throw new Error(
    `The api did not answer ${baseUrl}/healthz within ${String(API_START_TIMEOUT_MS / 1000)} s:\n${await tail(logFile)}`,
  )
}

async function stopProcess(child: ChildProcess): Promise<void> {
  if (child.exitCode !== null || child.signalCode !== null) return
  const exited = new Promise<void>((resolve) => {
    child.once('exit', () => {
      resolve()
    })
  })
  child.kill('SIGTERM') // `uv run` passes it on to the api, which shuts down cleanly
  const timer = setTimeout(() => {
    child.kill('SIGKILL')
  }, API_STOP_TIMEOUT_MS)
  await exited
  clearTimeout(timer)
}

function freePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const server = createServer()
    server.once('error', reject)
    server.listen(0, '127.0.0.1', () => {
      const address = server.address()
      server.close(() => {
        if (address !== null && typeof address === 'object') resolve(address.port)
        else reject(new Error('No free port'))
      })
    })
  })
}

async function tail(file: string, lines = 40): Promise<string> {
  try {
    return (await readFile(file, 'utf8')).split('\n').slice(-lines).join('\n')
  } catch {
    return '(no api log)'
  }
}
