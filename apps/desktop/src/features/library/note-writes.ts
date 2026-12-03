/** The writes waiting or running for each note, by path. */
const queues = new Map<string, Promise<unknown>>()

/**
 * Runs `task` once every write already queued for the note at `path` has finished, one at a
 * time and in order: an answer saved as its field is left lands before the check that follows,
 * and each starts from the note the last one left.
 */
export function inOrder<T>(path: string, task: () => Promise<T>): Promise<T> {
  const before = queues.get(path) ?? Promise.resolve()
  const run = before.then(task, task)
  const settled = run.then(
    () => undefined,
    () => undefined,
  )
  queues.set(path, settled)
  void settled.then(() => {
    if (queues.get(path) === settled) queues.delete(path)
  })
  return run
}
