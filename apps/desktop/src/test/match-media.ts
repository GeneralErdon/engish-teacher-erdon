type Listener = (event: MediaQueryListEvent) => void

/** jsdom's `window.innerWidth`: a desktop window, wide enough for the `md` layout. */
const DESKTOP_WIDTH = 1024
const REM_PX = 16

let prefersDark = false
let prefersReducedMotion = false
let viewportWidth = DESKTOP_WIDTH
const listeners = new Set<{ query: string; listener: Listener }>()

/** `min-width: 48rem`, `max-width: 767px`, and the range syntax Tailwind v4 writes: `width >= 48rem`. */
const WIDTH_CONDITION =
  /(min|max)-width\s*:\s*([\d.]+)(px|r?em)|width\s*(>=|<=|>|<)\s*([\d.]+)(px|r?em)/g

const toPx = (value = '0', unit = 'px') => Number(value) * (unit === 'px' ? 1 : REM_PX)

const isColorScheme = (query: string) => query.includes('prefers-color-scheme')
const isReducedMotion = (query: string) => query.includes('prefers-reduced-motion')
const isWidth = (query: string) => [...query.matchAll(WIDTH_CONDITION)].length > 0

/** Whether every width condition in `query` holds at the current width (no condition: false). */
function widthMatches(query: string): boolean {
  const conditions = [...query.matchAll(WIDTH_CONDITION)]
  return (
    conditions.length > 0 &&
    conditions.every(([, bound, value, unit, operator, rangeValue, rangeUnit]) => {
      if (bound) {
        const limit = toPx(value, unit)
        return bound === 'min' ? viewportWidth >= limit : viewportWidth <= limit
      }
      const limit = toPx(rangeValue, rangeUnit)
      if (operator === '>=') return viewportWidth >= limit
      if (operator === '>') return viewportWidth > limit
      if (operator === '<=') return viewportWidth <= limit
      return viewportWidth < limit
    })
  )
}

function evaluate(query: string): boolean {
  if (isColorScheme(query)) return query.includes('dark') && prefersDark
  // `(prefers-reduced-motion)` and `: reduce` match when less motion is asked for.
  if (isReducedMotion(query)) {
    return query.includes('no-preference') ? !prefersReducedMotion : prefersReducedMotion
  }
  return widthMatches(query)
}

function notify(concerns: (query: string) => boolean) {
  for (const { query, listener } of [...listeners]) {
    if (concerns(query)) listener({ matches: evaluate(query), media: query } as MediaQueryListEvent)
  }
}

/**
 * A `matchMedia` that tests can drive (jsdom has none): `prefers-color-scheme` with
 * `setPrefersDark`, `prefers-reduced-motion` with `setPrefersReducedMotion`, and width queries (`min-width`, `max-width`, `width >= …`, in px or rem)
 * with `setViewportWidth`. Any other query never matches.
 */
export function installMatchMedia() {
  window.matchMedia = (query: string) => {
    const add = (listener: Listener) => listeners.add({ query, listener })
    const remove = (listener: Listener) => {
      for (const entry of listeners) {
        if (entry.query === query && entry.listener === listener) listeners.delete(entry)
      }
    }
    return {
      get matches() {
        return evaluate(query)
      },
      media: query,
      onchange: null,
      addEventListener: (_type: string, listener: Listener) => add(listener),
      removeEventListener: (_type: string, listener: Listener) => {
        remove(listener)
      },
      // The deprecated forms, which some libraries still call.
      addListener: add,
      removeListener: remove,
      dispatchEvent: () => true,
    } as unknown as MediaQueryList
  }
}

/** Simulate the OS switching between light and dark. */
export function setPrefersDark(dark: boolean) {
  prefersDark = dark
  notify(isColorScheme)
}

/** Simulate the learner asking the OS for less motion (`prefers-reduced-motion: reduce`). */
export function setPrefersReducedMotion(reduce: boolean) {
  prefersReducedMotion = reduce
  notify(isReducedMotion)
}

/**
 * Simulate a window `width` CSS pixels wide: width queries answer for it, their listeners hear
 * about it, `window.innerWidth` says it, and the window gets a `resize`. 390 is a phone.
 */
export function setViewportWidth(width: number) {
  viewportWidth = width
  Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: width })
  notify(isWidth)
  window.dispatchEvent(new Event('resize'))
}

export function resetMatchMedia() {
  prefersDark = false
  prefersReducedMotion = false
  viewportWidth = DESKTOP_WIDTH
  Object.defineProperty(window, 'innerWidth', {
    configurable: true,
    writable: true,
    value: DESKTOP_WIDTH,
  })
  listeners.clear()
}
