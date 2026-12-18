import { type ChildProcess, execFileSync, spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { createWriteStream, existsSync } from 'node:fs'
import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { createServer } from 'node:net'
import path from 'node:path'

/**
 * The api the end-to-end tests run against, the Rust binary: `global-setup.ts` starts the shared
 * one, and a test that needs its own database (the upgrade from a v0.2 one) starts another with
 * the same helpers, on a free port.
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

const DATABASE_URL_PREFIX = 'sqlite:///'

/**
 * The api's whole environment: a new database in `workDir`, its API keys sealed under a new master
 * key (`VT_SECRET_KEY`), with every model server at WireMock, serving the built UI from `uiDir`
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
    VT_HOST: '127.0.0.1',
    VT_PORT: String(port),
    VT_UI_DIR: uiDir,
    VT_DATABASE_URL: `${DATABASE_URL_PREFIX}${path.join(workDir, 'e2e.db')}`,
    VT_SECRET_KEY: randomBytes(32).toString('base64'),
    VT_SECRET_KEY_FILE: path.join(workDir, 'secret.key'),
    // Never touch the developer's keyring.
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

let cargoTarget: string | undefined

/**
 * Cargo's target directory (`target_directory` of `cargo metadata`), so that a `CARGO_TARGET_DIR`
 * works. Asked once per process.
 */
export function targetDirectory(): string {
  cargoTarget ??= (
    JSON.parse(
      execFileSync('cargo', ['metadata', '--no-deps', '--format-version', '1'], {
        cwd: repoRoot,
        encoding: 'utf8',
        maxBuffer: 64 * 1024 * 1024,
      }),
    ) as { target_directory: string }
  ).target_directory
  return cargoTarget
}

/**
 * The api's binary: `VT_E2E_API_BIN` when it is set (a relative path is from the repository's
 * root), else the debug build `cargo build -p vt-api` makes, `<target>/debug/vt-api`. The
 * caller's `VT_*` variables never reach the api, so this one is read here, from the runner's own
 * environment.
 */
export function apiBinary(): string {
  const binary = process.env.VT_E2E_API_BIN
  if (binary) return path.resolve(repoRoot, binary)
  const exe = process.platform === 'win32' ? '.exe' : ''
  return path.join(targetDirectory(), 'debug', `vt-api${exe}`)
}

/** The api ({@link apiBinary}) from `cwd`, with no arguments, its output in `logFile`. */
export async function startApi(
  env: NodeJS.ProcessEnv,
  cwd: string,
  logFile: string,
): Promise<ChildProcess> {
  const binary = apiBinary()
  if (!existsSync(binary)) {
    throw new Error(`The api's binary ${binary} is missing: run \`just e2e\`, which builds it.`)
  }
  const log = createWriteStream(logFile)
  const api = spawn(binary, [], {
    cwd,
    env,
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  api.stdout.pipe(log)
  api.stderr.pipe(log)
  // Fails here when the binary cannot be run at all (not a program, say).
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
  // The api shuts down cleanly on it.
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

/** The settings database's file, from `env.VT_DATABASE_URL` ({@link apiEnvironment}'s). */
export function databasePath(env: NodeJS.ProcessEnv): string {
  const url = env.VT_DATABASE_URL ?? ''
  if (!url.startsWith(DATABASE_URL_PREFIX)) {
    throw new Error(`VT_DATABASE_URL is not a ${DATABASE_URL_PREFIX}<file> URL: ${url}`)
  }
  return url.slice(DATABASE_URL_PREFIX.length)
}

/**
 * A stand-in for voice-tutor 0.2's settings database, encrypted whole with SQLCipher: 8192
 * random bytes at `env.VT_DATABASE_URL`'s file, returned. Pass the environment the api will start
 * with, so it finds this file.
 */
export async function seedV02Database(env: NodeJS.ProcessEnv): Promise<Buffer> {
  const file = databasePath(env)
  const bytes = randomBytes(8192)
  await mkdir(path.dirname(file), { recursive: true })
  await writeFile(file, bytes)
  return bytes
}

export async function tail(file: string, lines = 40): Promise<string> {
  try {
    return (await readFile(file, 'utf8')).split('\n').slice(-lines).join('\n')
  } catch {
    return '(no api log)'
  }
}
