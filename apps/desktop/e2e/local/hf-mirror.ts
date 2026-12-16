import { execFile } from 'node:child_process'
import { createHash } from 'node:crypto'
import { createWriteStream, existsSync } from 'node:fs'
import { type FileHandle, mkdir, open, rename, rm, stat, symlink } from 'node:fs/promises'
import { homedir } from 'node:os'
import path from 'node:path'
import { promisify } from 'node:util'

import { repoRoot, tail, targetDirectory } from '../stack.js'
import { startHubMirror } from './hub-mirror.js'

/**
 * The models of the local-mode flows: a small Hugging Face Hub on 127.0.0.1 (`hub-mirror.ts`)
 * that serves tiny test models under the names of the api's real catalog. The api downloads from
 * it as from huggingface.co (`HF_ENDPOINT`), with its own progress, resume and checksum.
 *
 * - The recognition default (`DEFAULT_GPU_MODEL`, `ggml-small.en-q8_0.bin`, 252 MiB) is
 *   `ggml-tiny.en-q8_0.bin` (42 MiB): a real whisper.cpp model, which whisper-server loads.
 * - The voice (`ggml-org/Kokoro-82M-GGUF`) is Kokoro's real model and `mmproj` (258 MiB).
 * - Every chat tier (`LOCAL_CHAT`: small, medium, large) is SmolLM2 135M Instruct, Q4_K_M
 *   (101 MiB), a real chat model with a chat template. All three, because the tier the first-run
 *   screen offers depends on the computer: the medium one on a laptop with an integrated GPU, the
 *   small one on a CI runner without a GPU.
 *
 * The served names come from the api's catalog itself: `VT_FAKE_ENGINE=catalog vt-fake-engine`
 * prints them from `vt_api::domain` (`services/api/tests/fake_engine/fake_engine.rs`), so the
 * flows follow the catalog when a file changes there. The program is `VT_E2E_FAKE_ENGINE_BIN`
 * (a relative path is from the repository's root), else Cargo's debug build, which
 * `cargo build -p vt-api` makes.
 *
 * The test models are the real-engine suite's, at its pins (`services/api/tests/engines_support`),
 * in its cache: `VT_TEST_MODELS_DIR`, by default `~/.cache/voice-tutor-test-models`, a Hugging
 * Face cache (`models--org--name/snapshots/<revision>/<file>`, linked to `blobs/<sha256>`). A
 * cached file needs no network; a missing one is fetched once from huggingface.co, without a
 * token, into the same layout, so one download serves both suites.
 */

const MODELS_TIMEOUT_MS = 20 * 60_000
const CATALOG_TIMEOUT_MS = 30_000
/** Redirects a download follows: the Hub's own, then its storage's signed URL. */
const MAX_REDIRECTS = 10
const HUB = 'https://huggingface.co'
const EXE = process.platform === 'win32' ? '.exe' : ''

/** The real-engine suite's cache: one download serves both. */
export const testModelsDir =
  process.env.VT_TEST_MODELS_DIR ?? path.join(homedir(), '.cache', 'voice-tutor-test-models')

/** The test models at the real-engine suite's pins: the same files on every run. */
const PINS = {
  whisper: {
    repo: 'ggerganov/whisper.cpp',
    revision: '5359861c739e955e79d9a303bcbc70fb988958b1',
    file: 'ggml-tiny.en-q8_0.bin',
  },
  kokoro: { revision: 'ed4a98eab16351c7d803ff011e88267a5b036666' },
  chat: {
    repo: 'bartowski/SmolLM2-135M-Instruct-GGUF',
    revision: '09816acd5d99df7be770d85ea30822623dab342c',
    file: 'SmolLM2-135M-Instruct-Q4_K_M.gguf',
  },
} as const

/** What `VT_FAKE_ENGINE=catalog vt-fake-engine` prints: the models a first run downloads. */
interface Catalog {
  /** `org/name/file`. */
  recognition: string
  /** One repository (`org/name`) of two files. */
  voice: { model_id: string; files: string[] }
  /** Each `org/name/file`, in the tiers' order. */
  chat: string[]
}

function fakeEngineBinary(): string {
  const binary = process.env.VT_E2E_FAKE_ENGINE_BIN
  if (binary) return path.resolve(repoRoot, binary)
  return path.join(targetDirectory(), 'debug', `vt-fake-engine${EXE}`)
}

/** The api's catalog, from the fake engine's `catalog` mode. */
async function catalog(): Promise<Catalog> {
  const binary = fakeEngineBinary()
  if (!existsSync(binary)) {
    throw new Error(`${binary} is missing: run \`just e2e-local\`, which builds it.`)
  }
  // This environment without the developer's `VT_*` (the `.env` that `just` loads): no key of
  // theirs goes to a helper that has no use for it.
  const env = Object.fromEntries(
    Object.entries(process.env).filter(([name]) => !name.toUpperCase().startsWith('VT_')),
  )
  const { stdout } = await promisify(execFile)(binary, [], {
    env: { ...env, VT_FAKE_ENGINE: 'catalog' },
    timeout: CATALOG_TIMEOUT_MS,
  })
  const lines = stdout.trim().split('\n')
  if (lines.length !== 1) throw new Error(`${binary}'s catalog is not one line:\n${stdout}`)
  return JSON.parse(lines[0] ?? '') as Catalog
}

/**
 * Lays out `folder` as the mirror serves it (`<org>/<name>/<file>`, each a link to a test model)
 * and returns the catalog's model ids it serves.
 */
export async function prepareMirrorFolder(folder: string, logFile: string): Promise<string[]> {
  const log = createWriteStream(logFile)
  const write = (line: string) => log.write(`${line}\n`)
  try {
    const { recognition, voice, chat } = await catalog()
    write(`catalog: ${JSON.stringify({ recognition, voice, chat })}`)
    const signal = AbortSignal.timeout(MODELS_TIMEOUT_MS)
    const get = (repo: string, revision: string, file: string) =>
      testModel(repo, revision, file, write, signal)
    const { whisper, kokoro, chat: smol } = PINS
    const served = new Map<string, string>([
      [recognition, await get(whisper.repo, whisper.revision, whisper.file)],
    ])
    for (const file of voice.files) {
      served.set(`${voice.model_id}/${file}`, await get(voice.model_id, kokoro.revision, file))
    }
    const chatFile = await get(smol.repo, smol.revision, smol.file)
    for (const modelId of chat) served.set(modelId, chatFile)
    for (const [modelId, source] of served) {
      const target = path.join(folder, ...modelId.split('/'))
      await mkdir(path.dirname(target), { recursive: true })
      await symlink(source, target)
      write(`${modelId} -> ${source}`)
    }
    return [...served.keys()]
  } catch (error) {
    write(String(error))
    throw error
  } finally {
    await new Promise<void>((resolve) => {
      log.end(() => {
        resolve()
      })
    })
  }
}

/** `models--org--name` in the cache. */
function repoFolder(repo: string): string {
  return path.join(testModelsDir, `models--${repo.replaceAll('/', '--')}`)
}

/** The file in the cache (`snapshots/<revision>/<file>`), fetched the first time. */
async function testModel(
  repo: string,
  revision: string,
  file: string,
  log: (line: string) => void,
  signal: AbortSignal,
): Promise<string> {
  const cached = path.join(repoFolder(repo), 'snapshots', revision, file)
  if (await isFile(cached)) return cached
  await download(`${HUB}/${repo}/resolve/${revision}/${file}`, repo, cached, file, log, signal)
  return cached
}

async function isFile(file: string): Promise<boolean> {
  try {
    return (await stat(file)).isFile() // through the link
  } catch {
    return false
  }
}

/**
 * Fetches `url` into `blobs/<sha256>` (written to `blobs/<file>.part`, renamed when complete),
 * then links `snapshot` to it, or moves it there where no link can be made. The bytes are
 * checked against the answer's `X-Linked-Etag` when it is a SHA-256. No token is sent: the
 * repositories are public.
 */
async function download(
  url: string,
  repo: string,
  snapshot: string,
  file: string,
  log: (line: string) => void,
  signal: AbortSignal,
): Promise<void> {
  log(`fetching ${url} into ${testModelsDir}`)
  let location = url
  let expected: string | undefined
  let response: Response | undefined
  // By hand, not `redirect: 'follow'`: the Hub's own answer, the redirect, carries the checksum.
  for (let hop = 0; hop <= MAX_REDIRECTS && !response; hop += 1) {
    const answer = await fetch(location, { redirect: 'manual', signal })
    expected ??= sha256Of(answer.headers.get('x-linked-etag'))
    const next = answer.headers.get('location')
    if (answer.status >= 300 && answer.status < 400 && next !== null) {
      await answer.body?.cancel()
      location = new URL(next, location).toString()
    } else {
      response = answer
    }
  }
  if (!response?.ok || !response.body) {
    throw new Error(`${url} answered ${response ? String(response.status) : 'too many redirects'}`)
  }
  const blobs = path.join(repoFolder(repo), 'blobs')
  await mkdir(blobs, { recursive: true })
  const partial = path.join(blobs, `${file}.part`)
  const hasher = createHash('sha256')
  const out: FileHandle = await open(partial, 'w')
  try {
    const reader = response.body.getReader()
    for (;;) {
      const { done, value } = await reader.read()
      if (done) break
      hasher.update(value)
      await out.write(value)
    }
    await out.sync()
  } finally {
    await out.close()
  }
  const sha256 = hasher.digest('hex')
  if (expected !== undefined && sha256 !== expected) {
    await rm(partial, { force: true })
    throw new Error(`${url}: its bytes' SHA-256 is ${sha256}, not ${expected}`)
  }
  const blob = path.join(blobs, sha256)
  await rename(partial, blob)
  await mkdir(path.dirname(snapshot), { recursive: true })
  try {
    await symlink(path.join('..', '..', 'blobs', sha256), snapshot)
  } catch {
    await rename(blob, snapshot)
  }
  const check = expected === undefined ? 'no SHA-256 given to check' : 'its SHA-256 checked'
  log(`fetched ${snapshot} (${sha256}, ${check})`)
}

/** An `X-Linked-Etag` that names a SHA-256 (64 hex digits, quoted): the Hub's LFS files. */
function sha256Of(etag: string | null): string | undefined {
  const value = etag?.replace(/^W\//, '').replaceAll('"', '').toLowerCase()
  return value !== undefined && /^[0-9a-f]{64}$/.test(value) ? value : undefined
}

export interface HfMirror {
  /** Its root, for `HF_ENDPOINT`. */
  url: string
  stop: () => Promise<void>
}

/** Serves `folder` until stopped, every request logged to `logFile`. */
export async function startHfMirror(folder: string, logFile: string): Promise<HfMirror> {
  const log = createWriteStream(logFile)
  const closeLog = () =>
    new Promise<void>((resolve) => {
      log.end(() => {
        resolve()
      })
    })
  try {
    const mirror = await startHubMirror(folder, (line) => log.write(`${line}\n`))
    return {
      url: mirror.url,
      stop: async () => {
        try {
          await mirror.stop()
        } finally {
          await closeLog()
        }
      },
    }
  } catch (error) {
    log.write(`${String(error)}\n`)
    await closeLog()
    throw new Error(
      `The Hugging Face mirror did not start (${String(error)}):\n${await tail(logFile)}`,
      { cause: error },
    )
  }
}
