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

/** Once every write queued so far for the note at `path` has finished (whatever its outcome). */
export function afterWrites(path: string): Promise<void> {
  return (queues.get(path) ?? Promise.resolve()).then(() => undefined)
}

/** How to save each open editor's pending text now, by the note's path. */
const flushers = new Map<string, () => Promise<boolean>>()

/** The editor of the note at `path` saves through `flush`; returns how to stop. */
export function registerFlush(path: string, flush: () => Promise<boolean>): () => void {
  flushers.set(path, flush)
  return () => {
    if (flushers.get(path) === flush) flushers.delete(path)
  }
}

/**
 * Saves what an open editor holds for the note at `path`, before the note moves: true when
 * nothing is left unsaved (or no editor has it open).
 */
export function flushNote(path: string): Promise<boolean> {
  const flush = flushers.get(path)
  return flush ? flush() : Promise.resolve(true)
}
