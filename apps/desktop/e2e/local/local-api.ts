import { type ChildProcess, spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { openSync, closeSync } from 'node:fs'
import { mkdir } from 'node:fs/promises'
import path from 'node:path'

import { expect } from '@playwright/test'

import type { components } from '../../src/generated/api.js'
import { apiBinary, freePort, repoRoot, tail } from '../stack.js'

/**
 * The api in local mode, as the all-in-one app starts it (`src-tauri/src/local/env.rs`): loopback
 * on a free port, the pinned engines, every path under a data folder of its own, and its stdin
 * held open (the lifeline: it exits when its stdin closes). Two differences from the app:
 *
 * - `HF_ENDPOINT` is the run's Hugging Face mirror (`hf-mirror.ts`), so the first run downloads
 *   tiny models under the catalog's names;
 * - `VT_UI_DIR` is the run's copy of the built UI, so the page is served by the api itself, at
 *   the address the Tauri bridge reports (`tauri-bridge.ts`).
 *
 * It gets none of the caller's `VT_*`, `LLAMA_*` or Hugging Face variables, runs from a folder
 * without a `.env`, and never touches the developer's keyring.
 *
 * It is `uv run python -m vt_api`, or the Rust api's binary at `VT_E2E_API_BIN` when it is set
 * (`apiBinary` of `../stack.ts`), with the same environment, working folder and logs.
 */

export type SetupState = components['schemas']['SetupState']
export type SystemReport = components['schemas']['SystemReport']
export type LocalChatModels = components['schemas']['LocalChatModels']
export type LlmSettings = components['schemas']['LlmSettingsView']

/** The api's start until `/healthz` answers: `python -m vt_api` imports slowly on a loaded machine. */
const API_START_TIMEOUT_MS = 120_000
/**
 * The app's grace after closing the api's stdin, before it kills the process tree: the desktop's
 * `STOP_GRACE` (`src-tauri/src/local/mod.rs`), which the api's shutdown fits inside.
 */
const API_STOP_TIMEOUT_MS = 15_000
/** The first run's downloads from the loopback mirror, and the engines' restart after each. */
const SETUP_TIMEOUT_MS = 300_000
/** The engines' start, model loads included, on a CI runner's CPU (the real-engine suite's). */
const ENGINES_TIMEOUT_MS = 240_000

export interface LocalApi {
  /** `http://127.0.0.1:<port>`: the api, and the page it serves. */
  readonly url: string
  /** Tauri's `app_data_dir`: `models/`, `logs/`, `notes/`, the database. */
  readonly dataDir: string
  /** api.log, router.log and recognition.log (`VT_LOG_DIR`), and the api's console. */
  readonly logDir: string
  /** The api's stdout and stderr. */
  readonly consoleLog: string
  /** Closes its stdin, as the app does on exit; kills it if it outlives the app's grace. */
  stop: () => Promise<void>
}

function required(name: string): string {
  const value = process.env[name]
  if (!value) throw new Error(`${name} is not set: run the flows with \`just e2e-local\`.`)
  return value
}

/** The run's engines folder, laid out by `just engines` (`global-setup.local.ts` checks it). */
export function enginesDir(): string {
  return required('VT_E2E_ENGINES_DIR')
}

/** The app's api that `global-setup.local.ts` started: its address and its logs folder. */
export function appApi(): { url: string; logDir: string } {
  return { url: required('VT_E2E_LOCAL_BASE_URL'), logDir: required('VT_E2E_LOCAL_LOG_DIR') }
}

/**
 * A new api on a fresh data folder named `name` under the run's work folder, its logs in
 * `logDir`. Returns once `/healthz` answers: the engines start in the background.
 */
export async function startLocalApi(name: string, logDir: string): Promise<LocalApi> {
  const dataDir = path.join(
    required('VT_E2E_WORK_DIR'),
    `${name}-${randomBytes(3).toString('hex')}`,
  )
  await mkdir(dataDir, { recursive: true })
  await mkdir(logDir, { recursive: true })
  const port = await freePort()
  const url = `http://127.0.0.1:${String(port)}`
  const consoleLog = path.join(logDir, 'console.log')
  const environment = Object.fromEntries(
    Object.entries(process.env).filter(
      ([variable]) => !/^(VT_|LLAMA_|HF_|HUGGING_FACE_|TRANSFORMERS_)/i.test(variable),
    ),
  )
  const env: NodeJS.ProcessEnv = {
    ...environment,
    PYTHON_KEYRING_BACKEND: 'keyring.backends.null.Keyring',
    PYTHONUTF8: '1',
    PYTHONDONTWRITEBYTECODE: '1',
    VT_HOST: '127.0.0.1',
    VT_PORT: String(port),
    VT_UI_DIR: required('VT_E2E_UI_DIR'),
    VT_LOCAL_ENGINES_DIR: enginesDir(),
    VT_SPEECH_MODELS_DIR: path.join(dataDir, 'models'),
    VT_LOG_DIR: logDir,
    VT_NOTES_DIR: path.join(dataDir, 'notes'),
    VT_DATABASE_URL: `sqlite:///${path.join(dataDir, 'voice-tutor.db')}`,
    VT_SECRET_KEY_FILE: path.join(dataDir, 'secret.key'),
    VT_KEYRING: 'false',
    HF_ENDPOINT: required('VT_E2E_HF_MIRROR'),
    HF_HUB_DISABLE_IMPLICIT_TOKEN: '1',
    NO_PROXY: '127.0.0.1,localhost',
  }
  const binary = apiBinary()
  const [command, args]: [string, string[]] = binary
    ? [binary, []]
    : ['uv', ['run', '--project', repoRoot, 'python', '-m', 'vt_api']]
  const output = openSync(consoleLog, 'a')
  let api: ChildProcess
  try {
    api = spawn(command, args, {
      cwd: dataDir, // no `.env` here
      env,
      stdio: ['pipe', output, output],
      // Its own process group: a teardown that has to kill it kills the api and its `uv` together.
      detached: true,
    })
  } finally {
    closeSync(output)
  }
  // Fails here when the api cannot be run at all, e.g. when `uv` is not on PATH or
  // `VT_E2E_API_BIN` names no program.
  await new Promise((resolve, reject) => {
    api.once('spawn', resolve)
    api.once('error', reject)
  })
  const stop = () => stopApi(api)
  try {
    await waitForHealth(url, api, consoleLog)
  } catch (error) {
    await stop()
    throw error
  }
  return { url, dataDir, logDir, consoleLog, stop }
}

async function waitForHealth(url: string, api: ChildProcess, consoleLog: string): Promise<void> {
  const deadline = Date.now() + API_START_TIMEOUT_MS
  while (Date.now() < deadline) {
    if (api.exitCode !== null || api.signalCode !== null) {
      throw new Error(`The api exited before it answered:\n${await tail(consoleLog)}`)
    }
    try {
      const response = await fetch(`${url}/healthz`, { signal: AbortSignal.timeout(2_000) })
      if (response.ok) return
    } catch {
      // Not listening yet.
    }
    await new Promise((resolve) => setTimeout(resolve, 250))
  }
  throw new Error(
    `The api did not answer ${url}/healthz within ${String(API_START_TIMEOUT_MS / 1000)} s:\n${await tail(consoleLog)}`,
  )
}

async function stopApi(api: ChildProcess): Promise<void> {
  if (api.exitCode !== null || api.signalCode !== null) return
  const exited = new Promise<void>((resolve) => {
    api.once('exit', () => {
      resolve()
    })
  })
  api.stdin?.end() // the lifeline: the api stops its engines and exits
  const timer = setTimeout(() => {
    // `uv`, the api and whatever is left in the group; the engines die with the api (Linux).
    if (api.pid !== undefined) {
      try {
        process.kill(-api.pid, 'SIGKILL')
      } catch {
        api.kill('SIGKILL')
      }
    }
  }, API_STOP_TIMEOUT_MS)
  await exited
  clearTimeout(timer)
}

/** `GET` a JSON route of the api, failing with its answer when it is not a 2xx. */
export async function getJson<T>(api: string, route: string): Promise<T> {
  return json<T>(await fetch(`${api}${route}`), route)
}

async function json<T>(response: Response, route: string): Promise<T> {
  if (!response.ok) {
    throw new Error(`${route}: HTTP ${String(response.status)} ${await response.text()}`)
  }
  return (await response.json()) as T
}

/**
 * What the first-run screen offers "on this computer": the recommended tier, or the smallest
 * when the recommendation is an API (no GPU where a tier fits, as on a CI runner).
 */
export async function offeredTier(
  api: string,
): Promise<{ tier: string; key: string; label: string; alias: string }> {
  const system = await getJson<SystemReport>(api, '/v1/system')
  const { models } = await getJson<LocalChatModels>(api, '/v1/llm/local-models')
  const model = models.find((candidate) => candidate.tier === system.recommendation.tier)
  if (!model) throw new Error(`No local model for tier ${system.recommendation.tier}`)
  return { tier: model.tier, key: model.key, label: model.label, alias: model.alias }
}

/**
 * The api after its first run "on this computer", both engines running: what a flow that starts
 * in the app needs. A first run is made through the api, as the first-run screen makes it, unless
 * it was made already. Idempotent, so a spec file runs alone as well as after the others.
 */
export async function ensureSetUp(api: string): Promise<void> {
  let state = await getJson<SetupState>(api, '/v1/setup')
  if (!state.ready && !state.running) {
    const { tier } = await offeredTier(api)
    const response = await fetch(`${api}/v1/setup`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ chat: 'local', tier }),
    })
    state = await json<SetupState>(response, 'POST /v1/setup')
  }
  await expect
    .poll(async () => (state = await getJson<SetupState>(api, '/v1/setup')).running, {
      timeout: SETUP_TIMEOUT_MS,
      message: 'the first run downloads',
    })
    .toBe(false)
  expect(state, 'the first run made through the api').toMatchObject({ ready: true })
  await enginesRunning(api)
}

/** Both engines running: whisper.cpp, and llama.cpp's router (the voice and the chat model). */
export async function enginesRunning(api: string): Promise<void> {
  await expect
    .poll(
      async () => {
        const { engines } = await getJson<SystemReport>(api, '/v1/system')
        return Object.fromEntries(engines.map((engine) => [engine.engine, engine.state]))
      },
      { timeout: ENGINES_TIMEOUT_MS, intervals: [1_000], message: 'the engines start' },
    )
    .toEqual({ recognition: 'running', router: 'running' })
}
