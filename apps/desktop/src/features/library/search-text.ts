/** Text as the library's search compares it: accents and case aside. */
export function fold(text: string): string {
  return text.normalize('NFD').replace(/\p{M}/gu, '').toLowerCase()
}

/** How many characters `text` has once folded: the search starts at 2. */
export const foldedLength = (text: string) => fold(text).match(/./gsu)?.length ?? 0

const MARK = /^\p{M}/u

/**
 * Where `query` is in `text`, accents and case aside: `[start, end)` in `text`'s own UTF-16
 * indices, or null. A combining accent after the match stays with it.
 */
export function findFolded(text: string, query: string): [number, number] | null {
  const wanted = fold(query)
  if (!wanted) return null
  let folded = ''
  // For each UTF-16 unit of `folded`, where the character it came from starts and ends in `text`.
  const starts: number[] = []
  const ends: number[] = []
  let index = 0
  for (const char of text) {
    const part = fold(char)
    starts.push(...Array<number>(part.length).fill(index))
    ends.push(...Array<number>(part.length).fill(index + char.length))
    folded += part
    index += char.length
  }
  const at = folded.indexOf(wanted)
  const start = starts[at]
  let end = ends[at + wanted.length - 1]
  if (at < 0 || start === undefined || end === undefined) return null
  while (end < text.length && MARK.test(text.slice(end))) end += 1
  return [start, end]
}
