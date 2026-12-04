import { type ChildProcess, spawn } from 'node:child_process'
import { createWriteStream } from 'node:fs'
import { mkdir, symlink } from 'node:fs/promises'
import { homedir } from 'node:os'
import path from 'node:path'
import { createInterface } from 'node:readline'
import { finished } from 'node:stream/promises'

import { repoRoot, tail } from '../stack.js'

/**
 * The models of the local-mode flows: a small Hugging Face Hub on 127.0.0.1
 * (`services/api/tests/hub_mirror.py`, in its script mode) that serves tiny test models under the
 * names of the api's real catalog. The api downloads from it as from huggingface.co
 * (`HF_ENDPOINT`), through its own worker, with its progress and its resume.
 *
 * - The recognition default (`DEFAULT_GPU_MODEL`, `ggml-small.en-q8_0.bin`, 252 MiB) is
 *   `ggml-tiny.en-q8_0.bin` (42 MiB): a real whisper.cpp model, which whisper-server loads.
 * - The voice (`ggml-org/Kokoro-82M-GGUF`) is Kokoro's real model and `mmproj` (258 MiB).
 * - Every chat tier (`LOCAL_CHAT`: small, medium, large) is SmolLM2 135M Instruct, Q4_K_M
 *   (101 MiB), a real chat model with a chat template. All three, because the tier the first-run
 *   screen offers depends on the computer: the medium one on a laptop with an integrated GPU, the
 *   small one on a CI runner without a GPU.
 *
 * The served names come from the api's catalog itself (`vt_api.domain`), so the flows follow it
 * when a file changes there. The test models are downloaded once, at pinned revisions (the
 * real-engine suite's pins, `services/api/tests/engines/conftest.py`), into its cache:
 * `VT_TEST_MODELS_DIR`, by default `~/.cache/voice-tutor-test-models`. A cached file needs no
 * network.
 */

const MODELS_TIMEOUT_MS = 20 * 60_000
/** Reading and hashing ~700 MiB of files on a loaded machine. */
const MIRROR_START_TIMEOUT_MS = 180_000
const MIRROR_STOP_TIMEOUT_MS = 10_000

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

/**
 * Downloads the test models (once) and prints what the mirror serves: `{"org/name/file": path}`,
 * keyed by the catalog's own model ids.
 */
const SERVED = `
import json, sys
from huggingface_hub import hf_hub_download
from vt_api.domain.local_models import LOCAL_CHAT
from vt_api.domain.speech import DEFAULT_GPU_MODEL, KOKORO_MMPROJ_FILE, KOKORO_MODEL_FILE, LOCAL_VOICE

cache, pins = sys.argv[1], json.loads(sys.argv[2])

def get(repo, revision, file):
    return hf_hub_download(repo, file, revision=revision, cache_dir=cache)

whisper, chat = pins["whisper"], pins["chat"]
served = {DEFAULT_GPU_MODEL: get(whisper["repo"], whisper["revision"], whisper["file"])}
for file in (KOKORO_MODEL_FILE, KOKORO_MMPROJ_FILE):
    served[f"{LOCAL_VOICE.model_id}/{file}"] = get(
        LOCAL_VOICE.model_id, pins["kokoro"]["revision"], file
    )
chat_file = get(chat["repo"], chat["revision"], chat["file"])
for entry in LOCAL_CHAT:
    served[entry.model_id] = chat_file
print(json.dumps(served))
`

/** The environment of a process that talks to huggingface.co itself, without the mirror. */
function realHubEnvironment(): NodeJS.ProcessEnv {
  const offline = new Set(['HF_ENDPOINT', 'HF_HUB_OFFLINE', 'TRANSFORMERS_OFFLINE'])
  return {
    ...Object.fromEntries(Object.entries(ownEnvironment()).filter(([name]) => !offline.has(name))),
    HF_HUB_DISABLE_IMPLICIT_TOKEN: '1',
  }
}

/** This environment without the developer's `VT_*` (the `.env` that `just` loads): no key of
 * theirs goes to a helper that has no use for it. */
function ownEnvironment(): NodeJS.ProcessEnv {
  return Object.fromEntries(
    Object.entries(process.env).filter(([name]) => !name.toUpperCase().startsWith('VT_')),
  )
}

/**
 * Lays out `folder` as the mirror serves it (`<org>/<name>/<file>`, each a link to a test model)
 * and returns the catalog's model ids it serves.
 */
export async function prepareMirrorFolder(folder: string, logFile: string): Promise<string[]> {
  const output = await run(
    ['run', '--project', repoRoot, 'python', '-c', SERVED, testModelsDir, JSON.stringify(PINS)],
    { env: realHubEnvironment(), logFile, timeoutMs: MODELS_TIMEOUT_MS },
  )
  const served = JSON.parse(output.trim().split('\n').at(-1) ?? '{}') as Record<string, string>
  for (const [modelId, source] of Object.entries(served)) {
    const target = path.join(folder, ...modelId.split('/'))
    await mkdir(path.dirname(target), { recursive: true })
    await symlink(source, target)
  }
  return Object.keys(served)
}

export interface HfMirror {
  /** Its root, for `HF_ENDPOINT`. */
  url: string
  stop: () => Promise<void>
}

/** Serves `folder` until stopped: `hub_mirror.py` stops when its stdin closes. */
export async function startHfMirror(folder: string, logFile: string): Promise<HfMirror> {
  const log = createWriteStream(logFile)
  const script = path.join(repoRoot, 'services', 'api', 'tests', 'hub_mirror.py')
  const mirror = spawn('uv', ['run', '--project', repoRoot, 'python', script, folder], {
    cwd: repoRoot,
    env: ownEnvironment(),
    stdio: ['pipe', 'pipe', 'pipe'],
    detached: true, // its own process group: `uv` and the mirror are killed together if need be
  })
  mirror.stderr.pipe(log)
  await new Promise((resolve, reject) => {
    mirror.once('spawn', resolve)
    mirror.once('error', reject)
  })
  const stop = () => stopMirror(mirror)
  try {
    const url = await firstLine(mirror, MIRROR_START_TIMEOUT_MS)
    if (!/^http:\/\/127\.0\.0\.1:\d+$/.test(url)) throw new Error(`Not a mirror URL: ${url}`)
    return { url, stop }
  } catch (error) {
    await stop()
    throw new Error(
      `The Hugging Face mirror did not start (${String(error)}):\n${await tail(logFile)}`,
      { cause: error },
    )
  }
}

async function stopMirror(mirror: ChildProcess): Promise<void> {
  if (mirror.exitCode !== null || mirror.signalCode !== null) return
  const exited = new Promise<void>((resolve) => {
    mirror.once('exit', () => {
      resolve()
    })
  })
  mirror.stdin?.end()
  const timer = setTimeout(() => {
    try {
      if (mirror.pid !== undefined) process.kill(-mirror.pid, 'SIGKILL')
    } catch {
      mirror.kill('SIGKILL')
    }
  }, MIRROR_STOP_TIMEOUT_MS)
  await exited
  clearTimeout(timer)
}

function firstLine(child: ChildProcess, timeoutMs: number): Promise<string> {
  return new Promise((resolve, reject) => {
    if (!child.stdout) {
      reject(new Error('no stdout'))
      return
    }
    const lines = createInterface({ input: child.stdout })
    const timer = setTimeout(() => {
      reject(new Error(`no URL within ${String(timeoutMs / 1000)} s`))
    }, timeoutMs)
    lines.once('line', (line) => {
      clearTimeout(timer)
      resolve(line.trim())
    })
    child.once('exit', (code) => {
      clearTimeout(timer)
      reject(new Error(`exited with ${String(code)}`))
    })
  })
}

/** `uv <args>`: its stdout, its stderr in `logFile`; fails on a non-zero exit or a timeout. */
async function run(
  args: string[],
  { env, logFile, timeoutMs }: { env: NodeJS.ProcessEnv; logFile: string; timeoutMs: number },
): Promise<string> {
  const log = createWriteStream(logFile)
  const child = spawn('uv', args, { cwd: repoRoot, env, stdio: ['ignore', 'pipe', 'pipe'] })
  const output: Buffer[] = []
  child.stdout.on('data', (chunk: Buffer) => output.push(chunk))
  child.stderr.pipe(log)
  const timer = setTimeout(() => {
    child.kill('SIGKILL')
  }, timeoutMs)
  const code = await new Promise<number | null>((resolve, reject) => {
    child.once('error', reject)
    child.once('close', resolve)
  })
  clearTimeout(timer)
  await finished(log) // its stderr is all in the file
  if (code !== 0) {
    throw new Error(
      `uv ${args.slice(0, 4).join(' ')} … exited with ${String(code)}:\n${await tail(logFile)}`,
    )
  }
  return Buffer.concat(output).toString('utf8')
}
