/** The stamp inks, by meaning: green good, blue the level, violet corrections, red errors. */
export type Ink = 'green' | 'blue' | 'violet' | 'red' | 'ochre' | 'black'

// Whole class names, so Tailwind finds them.

/** Text (and `currentColor` borders) in an ink. */
export const INK_TEXT: Record<Ink, string> = {
  green: 'text-ink-green',
  blue: 'text-ink-blue',
  violet: 'text-ink-violet',
  red: 'text-ink-red',
  ochre: 'text-ink-ochre',
  black: 'text-ink-black',
}

/** A solid fill in an ink. */
export const INK_FILL: Record<Ink, string> = {
  green: 'bg-ink-green',
  blue: 'bg-ink-blue',
  violet: 'bg-ink-violet',
  red: 'bg-ink-red',
  ochre: 'bg-ink-ochre',
  black: 'bg-ink-black',
}
