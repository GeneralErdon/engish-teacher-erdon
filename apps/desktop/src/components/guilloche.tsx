import { cn } from '@/lib/utils'

import { rosettePath } from './rosette'

/** Each layer: its lathe settings and the radius it is scaled to inside the -100..100 box. */
const LAYERS = [
  { R: 90, r: 30, d: 60, radius: 96 },
  { R: 90, r: 18, d: 45, radius: 88 },
  { R: 84, r: 21, d: 70, radius: 78 },
  { R: 60, r: 12, d: 36, radius: 56 },
].map(({ R, r, d, radius }) => ({
  path: rosettePath(R, r, d),
  scale: (radius / (R - r + d)).toFixed(4),
}))

/**
 * The security-print rosette behind the Home hero, the Practice empty state and the call. Pure
 * decoration in `--guilloche-ink`; the paths are computed once, when the module loads.
 */
export function Guilloche({ className }: { className?: string }) {
  return (
    <svg
      viewBox="-100 -100 200 200"
      aria-hidden="true"
      focusable="false"
      fill="none"
      stroke="currentColor"
      className={cn('pointer-events-none text-(--guilloche-ink)', className)}
    >
      {LAYERS.map(({ path, scale }, index) => (
        <path
          key={index}
          d={path}
          transform={`scale(${scale})`}
          strokeWidth={0.6}
          vectorEffect="non-scaling-stroke"
        />
      ))}
    </svg>
  )
}
