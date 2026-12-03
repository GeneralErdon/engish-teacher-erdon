import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, renderHook, waitFor } from '@testing-library/react'
import type { ReactNode } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import {
  AUTOSAVE_MS as SPEC_AUTOSAVE_MS,
  UNWRITABLE,
  elapse,
  fileAt,
  oneByOne,
  refuseWrites,
  versionFor,
  writeStatuses,
  writeTimes,
} from '@/test/editor'
import { fakeApi, type FakeApi } from '@/test/fake-api'
import { WRITE_ROUTE, writes } from '@/test/note'
import { holding, pause } from '@/test/panel'

import { AUTOSAVE_MS, useAutosave } from './use-autosave'

const PATH = 'Weekly plan.md'
const ORIGINAL = '# Weekly plan\n\n- Monday: phrasal verbs\n- Friday: a call with the tutor\n'
/** What the learner has typed, step by step. */
const FIRST = `${ORIGINAL}- Sunday: rest\n`
const SECOND = `${FIRST}- Saturday: films\n`
const THIRD = `${SECOND}- Tuesday: podcasts\n`
/** The note as another app (the note-taker, Obsidian) wrote it meanwhile. */
const THEIRS = `${ORIGINAL}- Thursday: the note-taker's guide\n`

/**
 * `useAutosave` on the note `PATH` as the api has it, with the fake api behind `fetch` and a
 * query client of its own.
 */
async function autosave(api: FakeApi = fakeApi()) {
  const file = await fileAt(api, PATH)
  vi.stubGlobal('fetch', api.fetch)
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  })
  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
  )
  const hook = renderHook(() => useAutosave(file), { wrapper })
  const change = (text: string) => {
    act(() => {
      hook.result.current.change(text)
    })
  }
  const flush = async () => {
    let saved: boolean | undefined
    await act(async () => {
      saved = await hook.result.current.flush()
    })
    return saved
  }
  const state = () => hook.result.current.state
  return { ...hook, api, file, change, flush, state }
}

beforeEach(() => {
  vi.useFakeTimers({ shouldAdvanceTime: true })
})

afterEach(() => {
  vi.useRealTimers()
})

describe('useAutosave: when it saves', () => {
  it('waits for 1 s of quiet', () => {
    expect(AUTOSAVE_MS).toBe(SPEC_AUTOSAVE_MS)
    expect(AUTOSAVE_MS).toBe(1000)
  })

  it('starts saved, and writes nothing on its own', async () => {
    const { api, state } = await autosave()

    expect(state()).toEqual({ kind: 'saved' })
    await elapse(AUTOSAVE_MS * 3)
    expect(writes(api)).toEqual([])
  })

  it('marks a change unsaved, and saves it 1 s later, not before', async () => {
    const { api, file, change, state } = await autosave()

    change(FIRST)

    expect(state()).toEqual({ kind: 'dirty' })
    await elapse(AUTOSAVE_MS - 100)
    expect(writes(api)).toEqual([])
    expect(state()).toEqual({ kind: 'dirty' })

    await elapse(200)

    await waitFor(() => {
      expect(state()).toEqual({ kind: 'saved' })
    })
    expect(writes(api)).toEqual([{ path: PATH, text: FIRST, version: file.version }])
    expect(api.library.notes[PATH]).toBe(FIRST)
  })

  it('starts the second over while typing goes on, then saves the last text once', async () => {
    const { api, change, state } = await autosave()

    change(FIRST)
    await elapse(AUTOSAVE_MS - 300)
    change(SECOND)
    await elapse(AUTOSAVE_MS - 300)

    // 1.4 s after the first change, but only 0.7 s after the last one.
    expect(writes(api)).toEqual([])

    await elapse(400)

    await waitFor(() => {
      expect(state()).toEqual({ kind: 'saved' })
    })
    expect(writes(api).map((write) => write.text)).toEqual([SECOND])
  })

  it('says "saving" while the save is on its way', async () => {
    const api = fakeApi()
    const held = holding(api, WRITE_ROUTE)
    const { change, state } = await autosave(api)

    change(FIRST)
    await elapse(AUTOSAVE_MS)

    await waitFor(() => {
      expect(held.arrived).toHaveLength(1)
    })
    await waitFor(() => {
      expect(state()).toEqual({ kind: 'saving' })
    })

    held.release()

    await waitFor(() => {
      expect(state()).toEqual({ kind: 'saved' })
    })
  })

  it('saves at once on flush, says true, and does not save the same change again', async () => {
    const api = fakeApi()
    const times = writeTimes(api)
    const { change, flush, state } = await autosave(api)
    const changedAt = Date.now()

    change(FIRST)
    const saved = await flush()

    expect(saved).toBe(true)
    expect(state()).toEqual({ kind: 'saved' })
    expect(writes(api).map((write) => write.text)).toEqual([FIRST])
    expect((times[0] ?? Infinity) - changedAt).toBeLessThan(AUTOSAVE_MS)

    await elapse(AUTOSAVE_MS * 3)
    expect(writes(api)).toHaveLength(1)
  })

  it('writes nothing on flush when nothing changed, and says true', async () => {
    const { api, flush } = await autosave()

    expect(await flush()).toBe(true)
    expect(writes(api)).toEqual([])
  })
})

describe('useAutosave: typing while a save is in flight (Review Focus 1)', () => {
  it('saves the text typed meanwhile right after, on the version the first save returned', async () => {
    const api = fakeApi()
    const statuses = writeStatuses(api)
    const held = holding(api, WRITE_ROUTE)
    const { file, change, state } = await autosave(api)

    change(FIRST)
    await elapse(AUTOSAVE_MS)
    await waitFor(() => {
      expect(held.arrived).toHaveLength(1)
    })

    // The learner keeps typing while the first save is held at the api.
    change(SECOND)
    await elapse(AUTOSAVE_MS * 3)

    // At most one save in flight: the second waits for the first.
    expect(held.arrived).toHaveLength(1)

    held.release()
    await elapse(AUTOSAVE_MS)

    await waitFor(() => {
      expect(writes(api)).toHaveLength(2)
    })
    expect(writes(api)).toEqual([
      { path: PATH, text: FIRST, version: file.version },
      { path: PATH, text: SECOND, version: await versionFor(PATH, FIRST) },
    ])
    await waitFor(() => {
      expect(state()).toEqual({ kind: 'saved' })
    })
    expect(statuses).toEqual([200, 200])
    expect(api.library.notes[PATH]).toBe(SECOND)
  })

  it('on flush during a save in flight, waits for it, then saves the rest, one at a time', async () => {
    const api = fakeApi()
    const statuses = writeStatuses(api)
    const held = holding(api, WRITE_ROUTE)
    const { change, result, state } = await autosave(api)

    change(FIRST)
    await elapse(AUTOSAVE_MS)
    await waitFor(() => {
      expect(held.arrived).toHaveLength(1)
    })
    change(SECOND)

    let saved: boolean | undefined
    let flushing: Promise<void> = Promise.resolve()
    act(() => {
      flushing = result.current.flush().then((value: boolean) => {
        saved = value
      })
    })
    await pause(100)

    expect(held.arrived).toHaveLength(1)
    expect(saved).toBeUndefined()

    held.release()
    await act(() => flushing)

    expect(saved).toBe(true)
    expect(writes(api).map((write) => write.text)).toEqual([FIRST, SECOND])
    expect(writes(api)[1]?.version).toBe(await versionFor(PATH, FIRST))
    expect(statuses).toEqual([200, 200])
    expect(state()).toEqual({ kind: 'saved' })
    expect(api.library.notes[PATH]).toBe(SECOND)
  })
})

describe('useAutosave: a conflict', () => {
  /** The note changed elsewhere since it was loaded, then the learner typed: a 409. */
  async function conflicted(api: FakeApi = fakeApi()) {
    const hook = await autosave(api)
    api.library.notes[PATH] = THEIRS
    hook.change(FIRST)
    await elapse(AUTOSAVE_MS)
    await waitFor(() => {
      expect(hook.state().kind).toBe('conflict')
    })
    return hook
  }

  it('holds the note as it is now, and writes nothing over it', async () => {
    const { api, state } = await conflicted()

    expect(state()).toMatchObject({
      kind: 'conflict',
      current: { path: PATH, text: THEIRS, version: await versionFor(PATH, THEIRS) },
    })
    expect(api.library.notes[PATH]).toBe(THEIRS)
  })

  it('pauses autosave: no save while the conflict is open, and flush says false', async () => {
    const { api, change, flush, state } = await conflicted()

    change(SECOND)
    await elapse(AUTOSAVE_MS * 5)

    expect(writes(api)).toHaveLength(1)
    expect(await flush()).toBe(false)
    expect(writes(api)).toHaveLength(1)
    expect(state().kind).toBe('conflict')
    expect(api.library.notes[PATH]).toBe(THEIRS)
  })

  it("keeps mine: writes the editor's text over the version that is there now", async () => {
    const { api, change, result, state } = await conflicted()
    change(SECOND)

    await act(() => result.current.keepMine())

    expect(writes(api)[1]).toEqual({
      path: PATH,
      text: SECOND,
      version: await versionFor(PATH, THEIRS),
    })
    expect(state()).toEqual({ kind: 'saved' })
    expect(api.library.notes[PATH]).toBe(SECOND)

    // Autosave is back, on the version that write returned.
    change(THIRD)
    await elapse(AUTOSAVE_MS + 100)
    await waitFor(() => {
      expect(writes(api)).toHaveLength(3)
    })
    expect(writes(api)[2]).toEqual({
      path: PATH,
      text: THIRD,
      version: await versionFor(PATH, SECOND),
    })
    await waitFor(() => {
      expect(state()).toEqual({ kind: 'saved' })
    })
  })

  it("uses theirs: drops the editor's text without writing, and saves on their version after", async () => {
    const api = fakeApi()
    const statuses = writeStatuses(api)
    const { change, result, state } = await conflicted(api)

    act(() => {
      result.current.useTheirs()
    })

    expect(state()).toEqual({ kind: 'saved' })
    await elapse(AUTOSAVE_MS * 3)
    expect(writes(api)).toHaveLength(1)
    expect(api.library.notes[PATH]).toBe(THEIRS)

    const next = `${THEIRS}- Sunday: rest\n`
    change(next)
    await elapse(AUTOSAVE_MS + 100)

    await waitFor(() => {
      expect(state()).toEqual({ kind: 'saved' })
    })
    expect(writes(api)[1]).toEqual({
      path: PATH,
      text: next,
      version: await versionFor(PATH, THEIRS),
    })
    expect(statuses).toEqual([409, 200])
  })

  it('a note deleted elsewhere: a conflict with nothing current; keeping mine creates it again', async () => {
    const hook = await autosave()
    const { api, change, result, state } = hook
    Reflect.deleteProperty(api.library.notes, PATH)

    change(FIRST)
    await elapse(AUTOSAVE_MS)

    await waitFor(() => {
      expect(state()).toEqual({ kind: 'conflict', current: null })
    })
    expect(api.library.notes[PATH]).toBeUndefined()

    await act(() => result.current.keepMine())

    expect(writes(api)[1]).toEqual({ path: PATH, text: FIRST, version: null })
    expect(state()).toEqual({ kind: 'saved' })
    expect(api.library.notes[PATH]).toBe(FIRST)
  })
})

describe('useAutosave: a save that fails', () => {
  it("says why, with the api's reason, and flush says false", async () => {
    const { api, change, flush, state } = await autosave(fakeApi({ writeFile: refuseWrites }))

    change(FIRST)
    await elapse(AUTOSAVE_MS)

    await waitFor(() => {
      expect(state()).toEqual({ kind: 'failed', reason: UNWRITABLE })
    })
    expect(await flush()).toBe(false)
    expect(api.library.notes[PATH]).toBe(ORIGINAL)
  })

  it('tries again with the next change, and saves it once the api takes it', async () => {
    const refusing = { now: true }
    const api = fakeApi({ writeFile: () => (refusing.now ? refuseWrites() : undefined) })
    const { file, change, state } = await autosave(api)

    change(FIRST)
    await elapse(AUTOSAVE_MS)
    await waitFor(() => {
      expect(state().kind).toBe('failed')
    })

    refusing.now = false
    change(SECOND)
    expect(state()).toEqual({ kind: 'dirty' })
    await elapse(AUTOSAVE_MS + 100)

    await waitFor(() => {
      expect(state()).toEqual({ kind: 'saved' })
    })
    expect(writes(api).at(-1)).toEqual({ path: PATH, text: SECOND, version: file.version })
    expect(api.library.notes[PATH]).toBe(SECOND)
  })
})

/** `hook.flush()` started now, not awaited: its answer lands in `result.saved` once it settles. */
function flushing(hook: Awaited<ReturnType<typeof autosave>>) {
  const result: { saved?: boolean; done: Promise<void> } = { done: Promise.resolve() }
  act(() => {
    result.done = hook.result.current.flush().then((value: boolean) => {
      result.saved = value
    })
  })
  return result
}

describe('useAutosave: heavier interleavings (Review Focus 1)', () => {
  const FOURTH = `${THIRD}- Wednesday: shadowing\n`

  it('three saves in a row, typing during each: each save uses the version the one before returned', async () => {
    const api = fakeApi()
    const statuses = writeStatuses(api)
    const gate = oneByOne(api, WRITE_ROUTE)
    const { file, change, state } = await autosave(api)

    change(FIRST)
    await elapse(AUTOSAVE_MS)
    await waitFor(() => {
      expect(gate.arrived).toHaveLength(1)
    })

    // Typing during the first save; the second starts right after it, on its answer.
    change(SECOND)
    gate.release()
    await waitFor(() => {
      expect(gate.arrived).toHaveLength(2)
    })

    // Typing during the second save.
    change(THIRD)
    await elapse(AUTOSAVE_MS * 2)
    expect(gate.arrived).toHaveLength(2)
    gate.release()
    await waitFor(() => {
      expect(gate.arrived).toHaveLength(3)
    })

    // Typing during the third save.
    change(FOURTH)
    gate.release()
    await waitFor(() => {
      expect(gate.arrived).toHaveLength(4)
    })
    gate.release()

    await waitFor(() => {
      expect(state()).toEqual({ kind: 'saved' })
    })
    expect(writes(api)).toEqual([
      { path: PATH, text: FIRST, version: file.version },
      { path: PATH, text: SECOND, version: await versionFor(PATH, FIRST) },
      { path: PATH, text: THIRD, version: await versionFor(PATH, SECOND) },
      { path: PATH, text: FOURTH, version: await versionFor(PATH, THIRD) },
    ])
    expect(statuses).toEqual([200, 200, 200, 200])
    expect(api.library.notes[PATH]).toBe(FOURTH)
    await elapse(AUTOSAVE_MS * 3)
    expect(writes(api)).toHaveLength(4)
  })

  it('a flush during the second save waits for it and for the third, then says true', async () => {
    const api = fakeApi()
    const statuses = writeStatuses(api)
    const gate = oneByOne(api, WRITE_ROUTE)
    const hook = await autosave(api)
    const { change, state } = hook

    change(FIRST)
    await elapse(AUTOSAVE_MS)
    await waitFor(() => {
      expect(gate.arrived).toHaveLength(1)
    })
    change(SECOND)
    gate.release()
    await waitFor(() => {
      expect(gate.arrived).toHaveLength(2)
    })

    // The second save is on its way; the learner types once more and flushes (Ctrl+S, leaving).
    change(THIRD)
    const flush = flushing(hook)
    await pause(100)
    expect(flush.saved).toBeUndefined()

    gate.release()
    await waitFor(() => {
      expect(gate.arrived).toHaveLength(3)
    })
    await pause(100)
    // THIRD is still on its way: the flush has not answered yet.
    expect(flush.saved).toBeUndefined()

    gate.release()
    await act(() => flush.done)

    expect(flush.saved).toBe(true)
    expect(writes(api).map((write) => write.text)).toEqual([FIRST, SECOND, THIRD])
    expect(writes(api)[2]?.version).toBe(await versionFor(PATH, SECOND))
    expect(statuses).toEqual([200, 200, 200])
    expect(state()).toEqual({ kind: 'saved' })
    await elapse(AUTOSAVE_MS * 3)
    expect(writes(api)).toHaveLength(3)
  })

  it('a save in flight answered 409: the timer set by typing meanwhile writes nothing over theirs', async () => {
    const api = fakeApi()
    const held = holding(api, WRITE_ROUTE)
    const { change, state } = await autosave(api)

    change(FIRST)
    await elapse(AUTOSAVE_MS)
    await waitFor(() => {
      expect(held.arrived).toHaveLength(1)
    })
    // The learner keeps typing (a new 1 s timer), and another app writes the note meanwhile.
    change(SECOND)
    api.library.notes[PATH] = THEIRS

    held.release()
    await waitFor(() => {
      expect(state().kind).toBe('conflict')
    })
    await elapse(AUTOSAVE_MS * 3)

    expect(writes(api)).toHaveLength(1)
    expect(state()).toMatchObject({ kind: 'conflict', current: { text: THEIRS } })
    expect(api.library.notes[PATH]).toBe(THEIRS)
  })
})

describe('useAutosave: keeping mine when it goes wrong', () => {
  const NEWER = `${THEIRS}- Friday: the note-taker again\n`

  /** The note changed elsewhere since it was loaded, then the learner typed: a 409. */
  async function conflicted(api: FakeApi = fakeApi()) {
    const hook = await autosave(api)
    api.library.notes[PATH] = THEIRS
    hook.change(FIRST)
    await elapse(AUTOSAVE_MS)
    await waitFor(() => {
      expect(hook.state().kind).toBe('conflict')
    })
    return hook
  }

  it('changed again meanwhile: a new conflict with the newer note, and keeping mine after writes over that', async () => {
    const api = fakeApi()
    const statuses = writeStatuses(api)
    const { change, result, state } = await conflicted(api)
    change(SECOND)

    // Another app writes the note again before the learner chooses.
    api.library.notes[PATH] = NEWER
    await act(() => result.current.keepMine())

    expect(state()).toMatchObject({
      kind: 'conflict',
      current: { text: NEWER, version: await versionFor(PATH, NEWER) },
    })
    expect(writes(api)[1]).toEqual({
      path: PATH,
      text: SECOND,
      version: await versionFor(PATH, THEIRS),
    })
    expect(api.library.notes[PATH]).toBe(NEWER)

    // Still paused: nothing more is written on its own.
    await elapse(AUTOSAVE_MS * 3)
    expect(writes(api)).toHaveLength(2)

    await act(() => result.current.keepMine())

    expect(writes(api)[2]).toEqual({
      path: PATH,
      text: SECOND,
      version: await versionFor(PATH, NEWER),
    })
    expect(state()).toEqual({ kind: 'saved' })
    expect(api.library.notes[PATH]).toBe(SECOND)
    expect(statuses).toEqual([409, 409, 200])
  })

  it('refused (422): still the same conflict, the text kept, and keeping mine again works once the api takes it', async () => {
    const refusing = { now: false }
    const api = fakeApi({ writeFile: () => (refusing.now ? refuseWrites() : undefined) })
    const { change, flush, result, state } = await conflicted(api)
    change(SECOND)
    const theirs = state()

    refusing.now = true
    await act(() => result.current.keepMine())

    expect(state()).toEqual(theirs)
    expect(api.library.notes[PATH]).toBe(THEIRS)
    await elapse(AUTOSAVE_MS * 3)
    expect(writes(api)).toHaveLength(2)
    expect(await flush()).toBe(false)

    refusing.now = false
    await act(() => result.current.keepMine())

    expect(writes(api).at(-1)).toEqual({
      path: PATH,
      text: SECOND,
      version: await versionFor(PATH, THEIRS),
    })
    expect(state()).toEqual({ kind: 'saved' })
    expect(api.library.notes[PATH]).toBe(SECOND)
  })

  it('typing while keeping mine is on its way: saved right after, on the version keeping mine returned', async () => {
    const api = fakeApi()
    const { change, result, state } = await conflicted(api)
    const held = holding(api, WRITE_ROUTE)

    let keeping: Promise<void> = Promise.resolve()
    act(() => {
      keeping = result.current.keepMine()
    })
    await waitFor(() => {
      expect(held.arrived).toHaveLength(1)
    })
    change(SECOND)

    held.release()
    await act(() => keeping)

    await waitFor(() => {
      expect(writes(api)).toHaveLength(3)
    })
    expect(writes(api).slice(1)).toEqual([
      { path: PATH, text: FIRST, version: await versionFor(PATH, THEIRS) },
      { path: PATH, text: SECOND, version: await versionFor(PATH, FIRST) },
    ])
    await waitFor(() => {
      expect(state()).toEqual({ kind: 'saved' })
    })
    expect(api.library.notes[PATH]).toBe(SECOND)
  })

  it('keeping mine or using theirs without a conflict does nothing', async () => {
    const { api, change, flush, result, state } = await autosave()
    change(FIRST)
    expect(await flush()).toBe(true)

    await act(() => result.current.keepMine())
    act(() => {
      result.current.useTheirs()
    })

    expect(writes(api)).toHaveLength(1)
    expect(state()).toEqual({ kind: 'saved' })
    expect(api.library.notes[PATH]).toBe(FIRST)
  })
})

describe('useAutosave: using theirs', () => {
  it('drops what was typed during the save that conflicted: no stray save of it, then or on flush', async () => {
    const api = fakeApi()
    const held = holding(api, WRITE_ROUTE)
    const hook = await autosave(api)
    const { change, flush, result, state } = hook

    change(FIRST)
    await elapse(AUTOSAVE_MS)
    await waitFor(() => {
      expect(held.arrived).toHaveLength(1)
    })
    change(SECOND) // a 1 s timer, set before the conflict
    api.library.notes[PATH] = THEIRS
    held.release()
    await waitFor(() => {
      expect(state().kind).toBe('conflict')
    })

    act(() => {
      result.current.useTheirs()
    })
    await elapse(AUTOSAVE_MS * 3)

    expect(writes(api)).toHaveLength(1)
    expect(await flush()).toBe(true)
    expect(writes(api)).toHaveLength(1)
    expect(api.library.notes[PATH]).toBe(THEIRS)
    expect(state()).toEqual({ kind: 'saved' })
  })

  it('on a note deleted elsewhere: drops the text without writing, and never creates the note again unasked', async () => {
    const api = fakeApi()
    const statuses = writeStatuses(api)
    const { change, flush, result, state } = await autosave(api)
    Reflect.deleteProperty(api.library.notes, PATH)
    change(FIRST)
    await elapse(AUTOSAVE_MS)
    await waitFor(() => {
      expect(state()).toEqual({ kind: 'conflict', current: null })
    })

    act(() => {
      result.current.useTheirs()
    })

    expect(state()).toEqual({ kind: 'saved' })
    expect(await flush()).toBe(true)
    await elapse(AUTOSAVE_MS * 3)
    expect(writes(api)).toHaveLength(1)
    expect(api.library.notes[PATH]).toBeUndefined()

    // The next change finds the note still deleted: a conflict again, not a new note.
    change(SECOND)
    await elapse(AUTOSAVE_MS)

    await waitFor(() => {
      expect(state()).toEqual({ kind: 'conflict', current: null })
    })
    expect(statuses).toEqual([409, 409])
    expect(api.library.notes[PATH]).toBeUndefined()
  })
})

describe('useAutosave: odd answers from the api', () => {
  it('a 409 without a readable body: a conflict all the same, and nothing is written', async () => {
    const api = fakeApi({
      writeFile: () => new Response('<html>Conflict</html>', { status: 409 }),
    })
    const { change, flush, state } = await autosave(api)

    change(FIRST)
    await elapse(AUTOSAVE_MS)

    await waitFor(() => {
      expect(state().kind).toBe('conflict')
    })
    expect(await flush()).toBe(false)
    await elapse(AUTOSAVE_MS * 3)
    expect(writes(api)).toHaveLength(1)
    expect(api.library.notes[PATH]).toBe(ORIGINAL)
  })

  it('a save answered without the note: not saved, with a reason, and tried again with the next change', async () => {
    const answering = { empty: true }
    const api = fakeApi({
      writeFile: () => (answering.empty ? new Response(null, { status: 204 }) : undefined),
    })
    const { change, flush, state } = await autosave(api)

    change(FIRST)
    await elapse(AUTOSAVE_MS)

    await waitFor(() => {
      expect(state().kind).toBe('failed')
    })
    const failed = state()
    expect(failed.kind === 'failed' && failed.reason.length > 0).toBe(true)
    expect(await flush()).toBe(false)

    answering.empty = false
    change(SECOND)
    expect(await flush()).toBe(true)
    expect(api.library.notes[PATH]).toBe(SECOND)
  })
})
