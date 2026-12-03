const FENCE = '---'

/** The line breaks of Python's `str.splitlines`: the api splits front matter with it. */
const BREAKS = '\\n\\r\\v\\f\\x1c-\\x1e\\x85\\u2028\\u2029'
const LINE = new RegExp(`[^${BREAKS}]*(?:\\r\\n|[${BREAKS}]|$)`, 'gu')
const LINE_END = new RegExp(`(?:\\r\\n|[${BREAKS}])$`, 'u')

/** `text`'s lines, each with its line break, as `str.splitlines(keepends=True)` gives them. */
export const linesOf = (text: string) =>
  Array.from(text.matchAll(LINE), (match) => match[0]).filter((line) => line !== '')

/** A line without its line break. */
export const bare = (line: string) => line.replace(LINE_END, '')

/**
 * A note's front matter and its body, by the api's rule: a first line that is exactly `---`,
 * closed by the next line that is exactly `---`. `frontMatter` is the text between the fences
 * (null when there are none); `bodyStart` is where the body starts in `text`, in UTF-16 units.
 */
export function splitFrontMatter(text: string): {
  frontMatter: string | null
  body: string
  bodyStart: number
} {
  const none = { frontMatter: null, body: text, bodyStart: 0 }
  const [first, ...rest] = linesOf(text)
  if (first === undefined || bare(first) !== FENCE) return none
  let offset = first.length
  for (const line of rest) {
    if (bare(line) === FENCE) {
      const bodyStart = offset + line.length
      return {
        frontMatter: text.slice(first.length, offset),
        body: text.slice(bodyStart),
        bodyStart,
      }
    }
    offset += line.length
  }
  return none
}
