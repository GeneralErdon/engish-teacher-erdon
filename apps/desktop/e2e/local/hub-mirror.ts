import { createHash } from 'node:crypto'
import { createReadStream } from 'node:fs'
import { readdir, stat } from 'node:fs/promises'
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http'
import type { AddressInfo } from 'node:net'
import path from 'node:path'
import { pipeline } from 'node:stream/promises'

/**
 * A small Hugging Face Hub on 127.0.0.1, in the Playwright runner's own process: what
 * `6f457fd:services/api/tests/hub_mirror.py` served in its script mode, for the local-mode flows.
 * The api downloads from it as from huggingface.co (`HF_ENDPOINT`), with its own resume and
 * checksum.
 *
 * `<folder>/<org>/<name>/<file>` is file `<file>` of repository `<org>/<name>`. It answers:
 *
 * - **Repository info:** `GET /api/models/{org}/{name}` (with or without `?blobs=true`) and
 *   `GET /api/models/{org}/{name}/revision/{rev}`: `id`, `sha` and `siblings`, each with
 *   `rfilename`, `size`, `blobId` and `lfs {sha256, size}`.
 * - **Files:** `HEAD` and `GET /{org}/{name}/resolve/{rev}/{file}`, with `X-Repo-Commit`,
 *   `ETag` and `X-Linked-Etag` (the quoted SHA-256, as the Hub gives LFS files), `X-Linked-Size`,
 *   `Content-Length` and `Accept-Ranges: bytes`. A `GET` with `Range: bytes=N-` or `bytes=N-M`
 *   gets a 206 with `Content-Range`.
 * - **Revisions:** `{rev}` is `main` or the repository's commit, a SHA-1 of its sorted listing.
 *   Anything else is a 404 with the Hub's `X-Error-Code` (`RepoNotFound`, `RevisionNotFound` or
 *   `EntryNotFound`).
 *
 * Every request is logged with its `Range`, and whether it carried an `Authorization` (never its
 * value). Each file's SHA-256 is computed once, at the start; the bytes are read from the disk
 * at each request, never held in memory.
 */

/** Reading and hashing ~700 MiB of files on a loaded machine. */
const HASH_TIMEOUT_MS = 180_000

const RANGE = /^bytes=(\d+)-(\d*)$/
const RESOLVE = /^\/([^/]+\/[^/]+)\/resolve\/([^/]+)\/(.+)$/
const INFO = /^\/api\/models\/([^/]+\/[^/]+)(?:\/revision\/([^/]+))?$/

interface ServedFile {
  /** Where its bytes are (a link to a test model). */
  readonly source: string
  readonly size: number
  readonly sha256: string
  /** Its git blob id, `blobId` in the repository's info. */
  readonly gitOid: string
}

interface Repository {
  readonly commit: string
  readonly files: ReadonlyMap<string, ServedFile>
}

export interface HubMirror {
  /** `http://127.0.0.1:<port>`: its root, for `HF_ENDPOINT`. */
  url: string
  stop: () => Promise<void>
}

/** Serves `folder` until stopped, each request logged through `log`. */
export async function startHubMirror(
  folder: string,
  log: (line: string) => void,
): Promise<HubMirror> {
  const repositories = await readFolder(folder, AbortSignal.timeout(HASH_TIMEOUT_MS))
  for (const [id, repository] of repositories) {
    log(`serving ${id} at ${repository.commit}: ${[...repository.files.keys()].join(', ')}`)
  }
  const server = createServer((request, response) => {
    answer(repositories, request, response, log).catch((error: unknown) => {
      log(`${request.method ?? '?'} ${request.url ?? '?'} failed: ${String(error)}`)
      response.destroy()
    })
  })
  await new Promise<void>((resolve, reject) => {
    server.once('error', reject)
    server.listen(0, '127.0.0.1', () => {
      server.off('error', reject)
      resolve()
    })
  })
  const { port } = server.address() as AddressInfo
  const stop = () =>
    new Promise<void>((resolve, reject) => {
      server.close((error) => {
        if (error) reject(error)
        else resolve()
      })
      server.closeAllConnections() // a download midway, or an idle keep-alive connection
    })
  return { url: `http://127.0.0.1:${String(port)}`, stop }
}

/** `<folder>/<org>/<name>/<file>`, each file hashed once. */
async function readFolder(folder: string, signal: AbortSignal): Promise<Map<string, Repository>> {
  const repositories = new Map<string, Repository>()
  for (const org of await directories(folder)) {
    for (const name of await directories(path.join(folder, org))) {
      const id = `${org}/${name}`
      const files = new Map<string, ServedFile>()
      for (const entry of await readdir(path.join(folder, org, name))) {
        const source = path.join(folder, org, name, entry)
        const info = await stat(source) // through the link
        if (info.isFile()) files.set(entry, await hash(source, info.size, signal))
      }
      if (files.size > 0) repositories.set(id, { commit: commit(id, files), files })
    }
  }
  return repositories
}

async function directories(folder: string): Promise<string[]> {
  const entries = await readdir(folder, { withFileTypes: true })
  return entries
    .filter((entry) => entry.isDirectory())
    .map((entry) => entry.name)
    .sort(byCodePoint)
}

function byCodePoint(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0
}

/** Its SHA-256 and its git blob id (a SHA-1 of `blob <size>\0` and the bytes), in one read. */
async function hash(source: string, size: number, signal: AbortSignal): Promise<ServedFile> {
  const sha256 = createHash('sha256')
  const sha1 = createHash('sha1').update(`blob ${String(size)}\0`)
  for await (const chunk of createReadStream(source, { signal })) {
    sha256.update(chunk as Buffer)
    sha1.update(chunk as Buffer)
  }
  return { source, size, sha256: sha256.digest('hex'), gitOid: sha1.digest('hex') }
}

/** The repository's commit: a SHA-1 of its id and its sorted `<name> <sha256>` lines. */
function commit(id: string, files: ReadonlyMap<string, ServedFile>): string {
  const listing = [...files.entries()]
    .sort(([a], [b]) => byCodePoint(a, b))
    .map(([name, file]) => `\n${name} ${file.sha256}`)
    .join('')
  return createHash('sha1')
    .update(id + listing)
    .digest('hex')
}

async function answer(
  repositories: ReadonlyMap<string, Repository>,
  request: IncomingMessage,
  response: ServerResponse,
  log: (line: string) => void,
): Promise<void> {
  const method = request.method ?? 'GET'
  const route = unquote(new URL(request.url ?? '/', 'http://127.0.0.1').pathname)
  const range = request.headers.range
  const authorization = request.headers.authorization === undefined ? '' : ' authorization'
  log(`${method} ${route} range=${range ?? '-'}${authorization}`)
  const info = method === 'GET' ? INFO.exec(route) : null
  if (info) {
    const [, id = '', rev = 'main'] = info
    const found = served(repositories, id, rev)
    if ('status' in found) error(response, method, found.status, found.code, found.message)
    else repositoryInfo(response, id, found)
    return
  }
  const resolve = method === 'GET' || method === 'HEAD' ? RESOLVE.exec(route) : null
  if (!resolve) {
    error(response, method, 404, 'RepoNotFound', 'Not found')
    return
  }
  const [, id = '', rev = '', name = ''] = resolve
  const found = served(repositories, id, rev)
  if ('status' in found) {
    error(response, method, found.status, found.code, found.message)
    return
  }
  const file = found.files.get(name)
  if (!file) {
    error(response, method, 404, 'EntryNotFound', 'Entry not found', found.commit)
    return
  }
  await sendFile(response, method, file, found.commit, range)
}

/** Its `%XX` escapes decoded; a malformed one stays as it is. */
function unquote(route: string): string {
  try {
    return decodeURIComponent(route)
  } catch {
    return route
  }
}

interface NotServed {
  status: number
  code: string
  message: string
}

function served(
  repositories: ReadonlyMap<string, Repository>,
  id: string,
  rev: string,
): Repository | NotServed {
  const repository = repositories.get(id)
  if (!repository) {
    return { status: 404, code: 'RepoNotFound', message: `Repository ${id} not found` }
  }
  if (rev !== 'main' && rev !== repository.commit) {
    return { status: 404, code: 'RevisionNotFound', message: `Invalid rev id for ${id}` }
  }
  return repository
}

function repositoryInfo(response: ServerResponse, id: string, repository: Repository): void {
  const siblings = [...repository.files.entries()].map(([name, file]) => ({
    rfilename: name,
    size: file.size,
    blobId: file.gitOid,
    lfs: { size: file.size, sha256: file.sha256, pointerSize: 134 },
  }))
  const payload = JSON.stringify({ id, modelId: id, sha: repository.commit, siblings })
  response.writeHead(200, {
    'Content-Type': 'application/json',
    'Content-Length': Buffer.byteLength(payload),
  })
  response.end(payload)
}

async function sendFile(
  response: ServerResponse,
  method: string,
  file: ServedFile,
  repoCommit: string,
  range: string | undefined,
): Promise<void> {
  const body = method === 'GET'
  let [start, end] = [0, file.size - 1]
  let status = 200
  if (body && range !== undefined) {
    const match = RANGE.exec(range.trim())
    if (!match || Number(match[1]) >= file.size) {
      response.writeHead(416, {
        'Content-Range': `bytes */${String(file.size)}`,
        'Content-Length': 0,
      })
      response.end()
      return
    }
    start = Number(match[1])
    end = match[2] ? Math.min(Number(match[2]), file.size - 1) : file.size - 1
    status = 206
  }
  response.writeHead(status, {
    'X-Repo-Commit': repoCommit,
    ETag: `"${file.sha256}"`,
    'X-Linked-Etag': `"${file.sha256}"`,
    'X-Linked-Size': String(file.size),
    'Accept-Ranges': 'bytes',
    'Content-Type': 'application/octet-stream',
    ...(status === 206
      ? { 'Content-Range': `bytes ${String(start)}-${String(end)}/${String(file.size)}` }
      : {}),
    'Content-Length': String(body ? Math.max(end - start + 1, 0) : file.size),
  })
  if (!body || end < start) {
    response.end()
    return
  }
  try {
    await pipeline(createReadStream(file.source, { start, end }), response)
  } catch (failure) {
    // The client stopped reading (a cancelled download): nothing to answer any more.
    if ((failure as { code?: unknown }).code !== 'ERR_STREAM_PREMATURE_CLOSE') throw failure
  }
}

function error(
  response: ServerResponse,
  method: string,
  status: number,
  code: string,
  message: string,
  repoCommit?: string,
): void {
  const payload = JSON.stringify({ error: message })
  response.writeHead(status, {
    'X-Error-Code': code,
    // The message may echo the request's path: printable ASCII only, so a CR or LF cannot end
    // the header (response splitting), nor a character Node refuses in one fail the answer.
    'X-Error-Message': message.replace(/[^\x20-\x7e]/g, ' '),
    ...(repoCommit === undefined ? {} : { 'X-Repo-Commit': repoCommit }),
    'Content-Type': 'application/json',
    'Content-Length': Buffer.byteLength(payload),
  })
  response.end(method === 'HEAD' ? undefined : payload)
}
