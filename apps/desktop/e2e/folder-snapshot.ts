import type { Dirent } from 'node:fs'
import { readdir, readFile, stat } from 'node:fs/promises'
import path from 'node:path'

import { parse, type ScalarTag, type Tags } from 'yaml'

/**
 * Everything in a learning folder, read independently of the api's own code, as the learner's
 * editor would. It keeps the contract of the Python flows'
 * `6f457fd:services/api/tests/folder_snapshot.py`:
 *
 * - each file by its relative path, with `/`, in sorted order; a file whose own name starts with
 *   a dot is left out (the api's temporary files, which a rename turns into the real one), so
 *   `.tutor/state.json` stays. A folder that does not exist is `{}`;
 * - `text`: the file read as UTF-8 with replacement characters, its line ends made `\n` as
 *   Python's `Path.read_text` makes them (universal newlines);
 * - for a `.md` file, `meta` (its front matter as YAML, read as PyYAML's `safe_load` reads it:
 *   `null` when there is none, it does not parse, or it is not a mapping) and `body` (everything
 *   after the closing `---`);
 * - for a `.json` file, `json` (`null` when it does not parse).
 */

/** A file as {@link snapshot} reads it. */
export interface FolderFile {
  text: string
  meta?: Record<string, unknown> | null
  body?: string
  json?: unknown
}

/** Every file of a folder, by relative path. */
export type Folder = Partial<Record<string, FolderFile>>

const FENCE = '---'

/** Python's `str.splitlines` line breaks; `\r\n` is one. */
const LINE_BREAKS = new Set([
  '\n',
  '\r',
  '\v',
  '\f',
  '\x1c',
  '\x1d',
  '\x1e',
  '\x85',
  '\u2028',
  '\u2029',
])

const BOOL = 'tag:yaml.org,2002:bool'
const TIMESTAMP = 'tag:yaml.org,2002:timestamp'

/**
 * PyYAML's booleans. yaml's YAML 1.1 schema also reads `y`, `Y`, `n` and `N` as booleans, which
 * PyYAML keeps as strings.
 */
const PY_TRUE: ScalarTag = {
  identify: (value) => value === true,
  default: true,
  tag: BOOL,
  test: /^(?:yes|Yes|YES|true|True|TRUE|on|On|ON)$/,
  resolve: () => true,
}
const PY_FALSE: ScalarTag = {
  identify: (value) => value === false,
  default: true,
  tag: BOOL,
  test: /^(?:no|No|NO|false|False|FALSE|off|Off|OFF)$/,
  resolve: () => false,
}

/**
 * yaml's YAML 1.1 schema, adjusted to read as PyYAML's `safe_load`: its booleans are PyYAML's,
 * and without its timestamps a date stays its text, as `folder_snapshot.py` printed it. The
 * sexagesimal numbers (`intTime`, `floatTime`) stay, as PyYAML reads them too.
 */
function pyYamlTags(tags: Tags): Tags {
  const adjusted: Tags = []
  for (const tag of tags) {
    if (typeof tag === 'string') adjusted.push(tag)
    else if (tag.tag === BOOL) {
      if (!adjusted.includes(PY_TRUE)) adjusted.push(PY_TRUE, PY_FALSE)
    } else if (tag.tag !== TIMESTAMP) adjusted.push(tag)
  }
  return adjusted
}

/** A YAML mapping, as `isinstance(meta, dict)` tells it: not a list, a set, an omap or a scalar. */
function isMapping(value: unknown): value is Record<string, unknown> {
  return (
    typeof value === 'object' && value !== null && Object.getPrototypeOf(value) === Object.prototype
  )
}

function readYaml(source: string): Record<string, unknown> | null {
  try {
    // PyYAML lets a later duplicate key win; `logLevel: 'error'` throws on errors, warns of nothing.
    const value: unknown = parse(source, {
      version: '1.1',
      customTags: pyYamlTags,
      uniqueKeys: false,
      logLevel: 'error',
    })
    return isMapping(value) ? value : null
  } catch {
    return null
  }
}

/** `text.splitlines(keepends=True)`. */
function splitLines(text: string): string[] {
  const lines: string[] = []
  let start = 0
  for (let index = 0; index < text.length; index++) {
    if (!LINE_BREAKS.has(text.charAt(index))) continue
    if (text.startsWith('\r\n', index)) index++
    lines.push(text.slice(start, index + 1))
    start = index + 1
  }
  if (start < text.length) lines.push(text.slice(start))
  return lines
}

/** `line.rstrip("\r\n") == "---"`. */
const isFence = (line: string) => line.replace(/[\r\n]+$/, '') === FENCE

/** The front matter (or `null`) and the body. */
function frontMatter(text: string): { meta: Record<string, unknown> | null; body: string } {
  const lines = splitLines(text)
  if (lines.length === 0 || !isFence(lines[0] ?? '')) return { meta: null, body: text }
  const closing = lines.findIndex((line, index) => index > 0 && isFence(line))
  if (closing === -1) return { meta: null, body: text }
  return {
    meta: readYaml(lines.slice(1, closing).join('')),
    body: lines.slice(closing + 1).join(''),
  }
}

function readJson(text: string): unknown {
  try {
    return JSON.parse(text) as unknown
  } catch {
    return null
  }
}

/** Python's code-point order on paths, part by part (`sorted` of `Path`s). */
function byParts(a: string[], b: string[]): number {
  for (let index = 0; index < Math.min(a.length, b.length); index++) {
    const [left = '', right = ''] = [a[index], b[index]]
    if (left !== right) return left < right ? -1 : 1
  }
  return a.length - b.length
}

/**
 * The relative paths, as parts, of every file under `root` whose own name has no leading dot. A
 * folder that cannot be listed (gone since its parent was) is empty, as `Path.rglob` skips it.
 */
async function filesUnder(root: string, parts: string[] = []): Promise<string[][]> {
  let entries: Dirent[]
  try {
    entries = await readdir(path.join(root, ...parts), { withFileTypes: true })
  } catch {
    return []
  }
  const found: string[][] = []
  for (const entry of entries) {
    const file = [...parts, entry.name]
    if (entry.isDirectory()) found.push(...(await filesUnder(root, file)))
    else if (!entry.name.startsWith('.') && (await isFile(path.join(root, ...file)))) {
      found.push(file)
    }
  }
  return found
}

/** A regular file, or a link to one (`Path.is_file`). */
async function isFile(file: string): Promise<boolean> {
  try {
    return (await stat(file)).isFile()
  } catch {
    return false
  }
}

const UTF8 = new TextDecoder('utf-8', { ignoreBOM: true }) // Python's "utf-8" keeps a BOM

/** The file's text, as Python's `read_text(encoding="utf-8", errors="replace")`; none if gone. */
async function readText(file: string): Promise<string | undefined> {
  try {
    return UTF8.decode(await readFile(file)).replace(/\r\n?/g, '\n')
  } catch (error) {
    // Removed since the folder was listed (a move to another folder, say): the editor's view.
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') return undefined
    throw error
  }
}

/** Every file of `folder` (see the file's header). */
export async function snapshot(folder: string): Promise<Folder> {
  const files: Folder = {}
  try {
    if (!(await stat(folder)).isDirectory()) return files
  } catch {
    return files
  }
  for (const parts of (await filesUnder(folder)).sort(byParts)) {
    const text = await readText(path.join(folder, ...parts))
    if (text === undefined) continue
    const entry: FolderFile = { text }
    const extension = path.extname(parts.at(-1) ?? '')
    if (extension === '.md') Object.assign(entry, frontMatter(text))
    else if (extension === '.json') entry.json = readJson(text)
    files[parts.join('/')] = entry
  }
  return files
}
