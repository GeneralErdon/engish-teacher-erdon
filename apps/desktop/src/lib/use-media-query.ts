import { useCallback, useSyncExternalStore } from 'react'

/** The `md` breakpoint: from here up the app has a sidebar, below it a phone layout. */
export const WIDE_QUERY = '(min-width: 48rem)'

function subscribe(query: string) {
  return (onChange: () => void) => {
    const list = window.matchMedia(query)
    list.addEventListener('change', onChange)
    window.addEventListener('resize', onChange)
    return () => {
      list.removeEventListener('change', onChange)
      window.removeEventListener('resize', onChange)
    }
  }
}

/** Whether `query` matches now, following the window as it changes. */
export function useMediaQuery(query: string): boolean {
  const onSubscribe = useCallback((onChange: () => void) => subscribe(query)(onChange), [query])
  return useSyncExternalStore(onSubscribe, () => window.matchMedia(query).matches)
}
