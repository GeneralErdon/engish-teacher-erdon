/** "1 correction", "2 corrections": for the stamp on a correction and the call's summary. */
export function correctionCount(count: number): string {
  return count === 1 ? '1 correction' : `${String(count)} corrections`
}
