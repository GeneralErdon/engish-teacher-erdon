function gcd(a: number, b: number): number {
  return b === 0 ? a : gcd(b, a % b)
}

/**
 * One hypotrochoid, the curve of a guilloché lathe: a circle of radius `r` rolling inside one of
 * radius `R`, drawn by a pen `d` from its centre. Integer radii close the curve after
 * `r / gcd(R, r)` turns; `perTurn` samples per turn keep it smooth without a heavy path.
 */
export function rosettePath(R: number, r: number, d: number, perTurn = 64): string {
  const turns = r / gcd(R, r)
  const steps = perTurn * turns
  const end = 2 * Math.PI * turns
  const ratio = (R - r) / r
  const points: string[] = []
  for (let i = 0; i < steps; i++) {
    const t = (end * i) / steps
    const x = (R - r) * Math.cos(t) + d * Math.cos(ratio * t)
    const y = (R - r) * Math.sin(t) - d * Math.sin(ratio * t)
    points.push(`${x.toFixed(1)} ${y.toFixed(1)}`)
  }
  return `M${points.join('L')}Z`
}
