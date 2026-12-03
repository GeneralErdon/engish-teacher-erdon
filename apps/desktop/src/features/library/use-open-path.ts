import { useParams } from '@tanstack/react-router'

/** The note open now: the path after `/library/`, decoded by the router. */
export function useOpenPath(): string | undefined {
  const params: { _splat?: string } = useParams({ strict: false })
  return params._splat || undefined
}
