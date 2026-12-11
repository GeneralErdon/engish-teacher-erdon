import { type ChildProcess, spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { createWriteStream } from 'node:fs'
import { readFile } from 'node:fs/promises'
import { createServer } from 'node:net'
import path from 'node:path'

/**
 * The api the end-to-end tests run against: `global-setup.ts` starts the shared one, and a test
 * that needs its own database (the upgrade from a v0003 one) starts another with the same
 * helpers, on a free port.
 *
 * The api runs from a temporary directory and gets none of the caller's `VT_*` variables, so the
 * developer's `.env` (which `just` also loads) never reaches it: no real key goes to the mock.
 */

const API_START_TIMEOUT_MS = 60_000
const API_STOP_TIMEOUT_MS = 10_000

export const desktopDir = path.resolve(import.meta.dirname, '..')
export const repoRoot = path.resolve(desktopDir, '..', '..')
/** The UI `just e2e` builds. */
export const distDir = path.join(desktopDir, 'dist')

/**
 * The api's whole environment: a new encrypted database in `workDir`, under a new master key
 * (`VT_SECRET_KEY`), with every model server at WireMock, serving the built UI from `uiDir`
 * (`process.env.VT_E2E_UI_DIR` in the tests: the run's copy). The environment's provider is
 * `<wiremock>/env/v1`, model `env-model`; speech is under `/stt/v1`, `/tts/v1` and
 * `/stt-gpu/v1`, pronunciation under `/pron`.
 */
export function apiEnvironment({
  port,
  workDir,
  wiremockUrl,
  uiDir,
}: {
  port: number
  workDir: string
  wiremockUrl: string
  uiDir: string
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

/**
 * The Rust api's binary to run in place of the Python api, when `VT_E2E_API_BIN` is set (e.g.
 * `target/debug/vt-api`; a relative path is from the repository's root). The caller's `VT_*`
 * variables never reach the api, so this one is read here, from the runner's own environment.
 */
export function apiBinary(): string | undefined {
  const binary = process.env.VT_E2E_API_BIN
  return binary ? path.resolve(repoRoot, binary) : undefined
}

/**
 * The api from `cwd`, its output in `logFile`: `uv run python -m vt_api`, or the binary at
 * `VT_E2E_API_BIN` when it is set ({@link apiBinary}), with the same environment.
 */
export async function startApi(
  env: NodeJS.ProcessEnv,
  cwd: string,
  logFile: string,
): Promise<ChildProcess> {
  const log = createWriteStream(logFile)
  const binary = apiBinary()
  const [command, args]: [string, string[]] = binary
    ? [binary, []]
    : ['uv', ['run', '--project', repoRoot, 'python', '-m', 'vt_api']]
  const api = spawn(command, args, {
    cwd,
    env,
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  api.stdout.pipe(log)
  api.stderr.pipe(log)
  // Fails here when the api cannot be run at all, e.g. when `uv` is not on PATH or
  // `VT_E2E_API_BIN` names no program.
  await new Promise((resolve, reject) => {
    api.once('spawn', resolve)
    api.once('error', reject)
  })
  return api
}

export async function waitForHealth(
  baseUrl: string,
  api: ChildProcess,
  logFile: string,
): Promise<void> {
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

export async function stopProcess(child: ChildProcess): Promise<void> {
  if (child.exitCode !== null || child.signalCode !== null) return
  const exited = new Promise<void>((resolve) => {
    child.once('exit', () => {
      resolve()
    })
  })
  // `uv run` passes it on to the api, which shuts down cleanly; the Rust api takes it itself.
  child.kill('SIGTERM')
  const timer = setTimeout(() => {
    child.kill('SIGKILL')
  }, API_STOP_TIMEOUT_MS)
  await exited
  clearTimeout(timer)
}

export function freePort(): Promise<number> {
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

/** One `llm_providers` row of revision 0003, as `services/api/tests/v0003_db.py` reads it. */
export interface V0003Provider {
  kind: string
  base_url: string
  model: string
  api_key?: string
}

/**
 * Builds the database at `env.VT_DATABASE_URL`, under `env.VT_SECRET_KEY`, as the api left it at
 * revision 0003, before the provider registry: `active` is the provider saved from the UI. Pass
 * the environment the api will start with, so it opens (and migrates) this database. The rows go
 * on stdin, so no key is ever on a command line.
 */
export async function seedV0003Database(
  env: NodeJS.ProcessEnv,
  cwd: string,
  rows: { active?: string; providers: V0003Provider[] },
): Promise<void> {
  const script = path.join(repoRoot, 'services', 'api', 'tests', 'v0003_db.py')
  const builder = spawn('uv', ['run', '--project', repoRoot, 'python', script], {
    cwd,
    env,
    stdio: ['pipe', 'pipe', 'pipe'],
  })
  const output: Buffer[] = []
  builder.stdout.on('data', (chunk: Buffer) => output.push(chunk))
  builder.stderr.on('data', (chunk: Buffer) => output.push(chunk))
  const exited = new Promise<number | null>((resolve, reject) => {
    builder.once('error', reject)
    builder.once('close', resolve)
  })
  builder.stdin.end(JSON.stringify(rows))
  const code = await exited
  if (code !== 0) {
    throw new Error(
      `v0003_db.py exited with ${String(code)}:\n${Buffer.concat(output).toString('utf8')}`,
    )
  }
}

export async function tail(file: string, lines = 40): Promise<string> {
  try {
    return (await readFile(file, 'utf8')).split('\n').slice(-lines).join('\n')
  } catch {
    return '(no api log)'
  }
}
