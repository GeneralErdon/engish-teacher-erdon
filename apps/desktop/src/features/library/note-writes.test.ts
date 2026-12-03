import { describe, expect, it, onTestFinished, vi } from 'vitest'

import { flushNote, inOrder, registerFlush } from './note-writes'

/** A promise that settles when `open()` is called. */
function gate() {
  let open: () => void = () => undefined
  const closed = new Promise<void>((resolve) => {
    open = resolve
  })
  return {
    closed,
    open: () => {
      open()
    },
  }
}

/** `flush` registered for the note at `path`, unregistered once the test ends. */
function editorOn(path: string, flush: () => Promise<boolean>) {
  const stop = registerFlush(path, flush)
  onTestFinished(stop)
  return stop
}

describe('inOrder: the writes to one note', () => {
  it('runs them one at a time, in the order they were asked for', async () => {
    const done: string[] = []
    const disk = gate()
    const first = inOrder('a.md', async () => {
      await disk.closed
      done.push('first')
    })
    const second = inOrder('a.md', () => {
      done.push('second')
      return Promise.resolve()
    })
    // The second waits while the first is held, however long that is.
    await new Promise((resolve) => setTimeout(resolve, 10))
    expect(done).toEqual([])

    disk.open()
    await Promise.all([first, second])

    expect(done).toEqual(['first', 'second'])
  })

  it('runs the next one after one that failed, and hands each its own answer', async () => {
    const failed = inOrder('b.md', () => Promise.reject(new Error('The disk is full.')))
    const next = inOrder('b.md', () => Promise.resolve('saved'))

    await expect(failed).rejects.toThrow('The disk is full.')
    await expect(next).resolves.toBe('saved')
  })

  it('does not hold the writes to another note', async () => {
    const disk = gate()
    const held = inOrder('c.md', () => disk.closed)

    await expect(inOrder('d.md', () => Promise.resolve('other'))).resolves.toBe('other')

    disk.open()
    await held
  })
})

describe('flushNote: saving the open editor before a note moves', () => {
  it('says true at once when no editor has the note open', async () => {
    await expect(flushNote('Nowhere.md')).resolves.toBe(true)
  })

  it("asks the note's editor to save, and says what it says", async () => {
    const flush = vi.fn(() => Promise.resolve(false))
    editorOn('Weekly plan.md', flush)

    await expect(flushNote('Weekly plan.md')).resolves.toBe(false)
    expect(flush).toHaveBeenCalledOnce()
    await expect(flushNote('progress.md')).resolves.toBe(true)
    expect(flush).toHaveBeenCalledOnce()
  })

  it('forgets an editor once it stops', async () => {
    const flush = vi.fn(() => Promise.resolve(false))
    const stop = editorOn('Weekly plan.md', flush)

    stop()

    await expect(flushNote('Weekly plan.md')).resolves.toBe(true)
    expect(flush).not.toHaveBeenCalled()
  })

  it('an editor that stops after another took the note leaves the newer one in place', async () => {
    const older = vi.fn(() => Promise.resolve(true))
    const newer = vi.fn(() => Promise.resolve(false))
    const stopOlder = editorOn('Weekly plan.md', older)
    editorOn('Weekly plan.md', newer)

    stopOlder()

    await expect(flushNote('Weekly plan.md')).resolves.toBe(false)
    expect(newer).toHaveBeenCalledOnce()
    expect(older).not.toHaveBeenCalled()
  })
})
