/** As the api's `NAME_MAX`: the longest name it takes for a new entry, a note's `.md` included. */
export const NAME_MAX = 120

/** Characters as the api counts them (Python's `len`): code points, not UTF-16 units. */
export const codePoints = (text: string) => text.match(/./gsu)?.length ?? 0

/** A note's file name: `name`, with `.md` added when it lacks it. */
export const withMd = (name: string) => (name.endsWith('.md') ? name : `${name}.md`)

/** `name` inside `folder` (`''`: the root of the learning folder). */
export const joinPath = (folder: string, name: string) => (folder ? `${folder}/${name}` : name)

/**
 * Why `name` cannot name a new note or folder, before asking the api; `null` when it can. A
 * slash would make folders on the way (the api takes `Travel/a/b.md` as a path), and a leading
 * dot hides an entry from every listing.
 */
export function nameProblem(name: string, kind: 'file' | 'folder'): string | null {
  const trimmed = name.trim()
  if (!trimmed) return 'A name cannot be empty.'
  if (trimmed.includes('/')) return 'A name cannot contain a slash (/).'
  if (trimmed.includes('\\')) return 'A name cannot contain a backslash (\\).'
  if (trimmed.startsWith('.')) return 'A name cannot start with a dot.'
  if (kind === 'file' && codePoints(withMd(trimmed)) > NAME_MAX) {
    return `A name has at most ${String(NAME_MAX)} characters, .md included.`
  }
  if (kind === 'folder' && codePoints(trimmed) > NAME_MAX) {
    return `A name has at most ${String(NAME_MAX)} characters.`
  }
  return null
}
