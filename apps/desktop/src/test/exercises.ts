import type { QueryClient } from '@tanstack/react-query'
import { act, waitFor } from '@testing-library/react'
import { expect } from 'vitest'

import type { Schemas } from '@/lib/api/client'

import { fakeApi, writeVerdicts, type ExerciseRecord, type FakeApi } from './fake-api'
import { WRITE_ROUTE, noteView, openNote, readFile } from './note'

/** Pressing "Check answers" (`POST /v1/library/check`). */
export const CHECK_ROUTE = 'POST /v1/library/check'

/** The bodies the UI sent to `POST /v1/library/check`, in order. */
export const checks = (api: FakeApi) =>
  (api.sent.get(CHECK_ROUTE) ?? []) as Schemas['CheckRequest'][]

/**
 * The note-taker's record of item `number` of `## Set <set>` in the exercise file `path`, as
 * `append_set` makes it: its id is `<key>/<set>/<number>`, the key being the file's name.
 */
export function recordOf(
  path: string,
  set: number,
  number: number,
  prompt: string,
  answers: string[],
  verdict: ExerciseRecord['verdict'] = null,
): ExerciseRecord {
  const key = (path.split('/').at(-1) ?? path).replace(/\.md$/, '')
  return {
    id: `${key}/${String(set)}/${String(number)}`,
    path,
    set,
    number,
    prompt,
    answers,
    verdict,
  }
}

/** The exercise file `path` with `text`, the note-taker's `records` of it, opened in the app. */
export async function openExercises(
  path: string,
  text: string,
  records: readonly ExerciseRecord[],
  api: FakeApi = fakeApi(),
) {
  api.exercises.push(...records)
  return openNote(path, { text, api })
}

/**
 * An exercise file titled `title` (front matter `type: exercises`), its body `lines` joined with
 * `\n` and ending with one.
 */
export const exerciseNote = (title: string, lines: readonly string[]) =>
  ['---', 'type: exercises', `title: '${title}'`, '---', '', ...lines, ''].join('\n')

/** `element`'s text as the learner reads it, each blank field in it as `[N]` (its item's number). */
export function withFields(element: Element): string {
  const copy = element.cloneNode(true) as Element
  for (const field of copy.querySelectorAll('input[aria-label^="Answer to item "]')) {
    field.replaceWith(
      `[${(field.getAttribute('aria-label') ?? '').slice('Answer to item '.length)}]`,
    )
  }
  return copy.textContent
}

/** The list item (`<li>`) a blank field is in. */
export function itemOf(field: HTMLElement): HTMLElement {
  const item = field.closest('li')
  if (!item)
    throw new Error(`${field.getAttribute('aria-label') ?? 'The field'} is in no list item`)
  return item
}

/** The blank fields of the open note: textboxes named "Answer to item N", in the page's order. */
export const answerFields = (title: string) =>
  noteView(title).queryAllByRole('textbox', { name: /^Answer to item \d+$/ })

/**
 * The blank field of item `number`: the `index`-th of that name (from 0), when items of two sets
 * share the number.
 */
export function answerField(title: string, number: number, index = 0) {
  const fields = noteView(title).queryAllByRole('textbox', {
    name: `Answer to item ${String(number)}`,
  })
  const field = fields[index]
  if (!field) {
    throw new Error(
      `The note has no field "Answer to item ${String(number)}" number ${String(index + 1)}`,
    )
  }
  return field
}

/** The open note's "Check answers (N)" button. */
export const checkButton = (title: string) =>
  noteView(title).getByRole('button', { name: /^Check answers \(\d+\)$/ })

/** The open note's "Check answers…" button, or null when the note has none. */
export const queryCheckButton = (title: string) =>
  noteView(title).queryByRole('button', { name: /^Check answers/ })

/**
 * The note-taker's check job answers for `path`: each verdict (by item id) written under its
 * item, recorded, and the check over.
 */
export function noteTakerJudges(
  api: FakeApi,
  path: string,
  judged: Record<string, { correct: boolean; explanation?: string }>,
) {
  const verdicts = api.exercises.flatMap((record) => {
    const verdict = judged[record.id]
    return record.path === path && verdict
      ? [{ record, correct: verdict.correct, explanation: verdict.explanation ?? '' }]
      : []
  })
  api.library.notes[path] = writeVerdicts(api.library.notes[path] ?? '', verdicts)
  api.exercises = api.exercises.map((record) => {
    const verdict = record.path === path ? judged[record.id] : undefined
    return verdict ? { ...record, verdict: verdict.correct ? 'right' : 'wrong' } : record
  })
  api.checking.delete(path)
}

/** The window comes back (from Obsidian, say): the page reads the open note again. */
export function windowBack() {
  act(() => {
    window.dispatchEvent(new Event('visibilitychange'))
  })
}

/** The version the fake api gives a note whose text is `text` (it depends on the text alone). */
export async function versionOf(path: string, text: string): Promise<string> {
  const other = fakeApi()
  other.library.notes[path] = text
  return (await readFile(other, path)).version
}

/**
 * What the last keys or clicks set off has run its course: a turn of the event loop, then no
 * read and no write in flight.
 */
export async function quiet(queryClient: QueryClient) {
  await act(
    () =>
      new Promise<void>((resolve) => {
        setTimeout(resolve, 0)
      }),
  )
  await waitFor(() => {
    expect(queryClient.isFetching() + queryClient.isMutating()).toBe(0)
  })
}

/**
 * Holds every `PUT /v1/library/file` until `release()`: a write in flight. The requests still
 * reach `api.fetch` at once (`putCalls` counts them); the fake answers them on release.
 */
export function holdWrites(api: FakeApi) {
  const answer = api.fetch.getMockImplementation()
  if (!answer) throw new Error('The fake api has no fetch implementation')
  let open: () => void = () => undefined
  const gate = new Promise<void>((resolve) => {
    open = resolve
  })
  api.fetch.mockImplementation(async (request: Request) => {
    if (`${request.method} ${new URL(request.url).pathname}` === WRITE_ROUTE) await gate
    return answer(request)
  })
  return {
    release: () => {
      open()
    },
    /** How many writes the UI sent, answered or not. */
    putCalls: () =>
      api.fetch.mock.calls.filter(
        ([request]) => `${request.method} ${new URL(request.url).pathname}` === WRITE_ROUTE,
      ).length,
  }
}
