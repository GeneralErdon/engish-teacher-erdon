import { cn } from '@/lib/utils'

import { rosettePath } from './rosette'

/**
 * Three concentric layers of one 25-petal lathe setting (R 100, r 36: nine turns), the pen moved
 * in for each, scaled to nest inside the -100..100 box with an open centre.
 */
const LAYERS = [
  { R: 100, r: 36, d: 48, radius: 96 },
  { R: 100, r: 36, d: 40, radius: 86 },
  { R: 100, r: 36, d: 32, radius: 76 },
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
