import { mkdir, utimes, writeFile } from 'node:fs/promises'
import path from 'node:path'

/**
 * The learning folder as the library's end-to-end flows seed it: written straight to disk, as
 * the note-taker leaves its files (session notes, exercises with their records in
 * `.tutor/state.json`, `progress.md`) and as the learner writes their own notes.
 *
 * Dates are on this computer's clock, which the api (started by `global-setup.ts`) and the
 * browser share: a session's day is the one of its own `started`, written with this offset.
 */

const pad = (n: number) => String(n).padStart(2, '0')

/** JSON strings are YAML strings. */
const q = (text: string) => JSON.stringify(text)

/** `date`'s calendar day here: `2026-12-03`. */
export function localDay(date: Date): string {
  return `${String(date.getFullYear())}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`
}

/** `date` in ISO 8601 with this computer's offset: `2026-12-03T09:00:00+01:00`. */
export function localIso(date: Date): string {
  const offset = -date.getTimezoneOffset()
  const sign = offset >= 0 ? '+' : '-'
  const hours = pad(Math.floor(Math.abs(offset) / 60))
  const minutes = pad(Math.abs(offset) % 60)
  const time = `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`
  return `${localDay(date)}T${time}${sign}${hours}:${minutes}`
}

/** `hours:minutes` on the day `daysAgo` days before today, on this computer's clock. */
export function daysAgoAt(daysAgo: number, hours: number, minutes = 0): Date {
  const now = new Date()
  return new Date(now.getFullYear(), now.getMonth(), now.getDate() - daysAgo, hours, minutes)
}

/** Monday 00:00 of this week, here: where the panel's "This week" starts. */
export function startOfWeek(): Date {
  const now = new Date()
  return new Date(now.getFullYear(), now.getMonth(), now.getDate() - ((now.getDay() + 6) % 7))
}

/** A note of the folder: where it is, its text, and its name as the tree shows it. */
export interface Seeded {
  path: string
  text: string
  name: string
}

/** A mistake as the Notes pass records it in a session note. */
export interface Mistake {
  key: string
  label: string
  examples: string[]
}

export interface SessionSeed {
  started: Date
  /** How long it lasted: `ended` is this much after `started`. */
  minutes: number
  title: string
  mistakes?: Mistake[]
}

/** A session note whose Notes pass is done, as the api leaves one (`sessions/<day>-<hhmm>.md`). */
export function sessionNote({ started, minutes, title, mistakes = [] }: SessionSeed): Seeded {
  const ended = new Date(started.getTime() + minutes * 60_000)
  const name = `${localDay(started)}-${pad(started.getHours())}${pad(started.getMinutes())}`
  const text = [
    '---',
    'type: session',
    `started: ${q(localIso(started))}`,
    `ended: ${q(localIso(ended))}`,
    'level: B1',
    'conversation_model: "OpenAI-compatible (environment) · env-model"',
    'notes: done',
    'notes_attempts: 0',
    'notes_error: null',
    `title: ${q(title)}`,
    `summary: ${q(`The learner talked about ${title.toLowerCase()}.`)}`,
    `topic: ${q(title.toLowerCase().replaceAll(' ', '-'))}`,
    ...(mistakes.length === 0
      ? ['mistakes: []']
      : [
          'mistakes:',
          ...mistakes.flatMap((mistake) => [
            `- key: ${q(mistake.key)}`,
            `  label: ${q(mistake.label)}`,
            '  examples:',
            ...mistake.examples.map((example) => `  - ${q(example)}`),
          ]),
        ]),
    'vocabulary: []',
    'requests: []',
    '---',
    '',
    '## Conversation',
    '',
    `**You:** Let me tell you about ${title.toLowerCase()}.`,
    '',
    '**Tutor:** Please do!',
    '',
  ].join('\n')
  return { path: `sessions/${name}.md`, name, text }
}

/** An exercise item: what the model wrote, and what the learner and the note-taker did since. */
export interface ItemSeed {
  /** One line with one `____`. */
  prompt: string
  answers: string[]
  /** What the learner wrote in the blank. */
  answer?: string
  /** The verdict line under it, as the note-taker writes it; `why` for a wrong answer. */
  verdict?: { correct: true } | { correct: false; why: string }
}

/** An item's record in `.tutor/state.json` (the api's `ExerciseItemRecord`). */
export interface ItemRecord {
  id: string
  path: string
  set: number
  number: number
  prompt: string
  answers: string[]
  verdict: 'right' | 'wrong' | null
}

export interface ExercisesSeed {
  key: string
  title: string
  /** Its one set's day. */
  created: Date
  items: ItemSeed[]
}

/**
 * `exercises/<key>.md` with one set, as the note-taker's `append_set` writes it (then the
 * learner's answers and the verdicts under them), and the records it keeps for its items.
 */
export function exercisesNote({ key, title, created, items }: ExercisesSeed): Seeded & {
  key: string
  created: string
  records: ItemRecord[]
} {
  const file = `exercises/${key}.md`
  const day = localDay(created)
  const lines = [
    '---',
    'type: exercises',
    `key: ${q(key)}`,
    `title: ${q(title)}`,
    `created: ${q(day)}`,
    '---',
    '',
    `# ${title}`,
    '',
    `## Set 1 · ${day}`,
    '',
  ]
  for (const [index, item] of items.entries()) {
    const shown = item.answer === undefined ? item.prompt : item.prompt.replace('____', item.answer)
    lines.push(`${String(index + 1)}. ${shown}`)
    if (item.verdict) {
      lines.push(
        item.verdict.correct ? '   ✓' : `   ✗ ${item.answers[0] ?? ''}: ${item.verdict.why}`,
      )
    }
    lines.push('   > [!success]- Solution', `   > ${item.answers.join(' / ')}`)
  }
  const records = items.map((item, index): ItemRecord => ({
    id: `${key}/1/${String(index + 1)}`,
    path: file,
    set: 1,
    number: index + 1,
    prompt: item.prompt,
    answers: item.answers,
    verdict: item.verdict ? (item.verdict.correct ? 'right' : 'wrong') : null,
  }))
  return { path: file, name: key, text: `${lines.join('\n')}\n`, key, created: day, records }
}

/** `.tutor/state.json` (the api's `NotebookState`) after the note-taker made `files`. */
export function stateJson(
  files: readonly { path: string; key: string; created: string; records: ItemRecord[] }[],
): string {
  const state = {
    version: 1,
    created: files.map((file) => ({
      path: file.path,
      kind: 'exercises',
      key: file.key,
      created: file.created,
    })),
    deleted: [],
    items: files.flatMap((file) => file.records),
    requests: [],
    failed: [],
    agent_focus: null,
    agent_advice: null,
  }
  return `${JSON.stringify(state, null, 2)}\n`
}

export interface GoalSeed {
  id: string
  title: string
  status: 'active' | 'done' | 'dropped'
}

/** `progress.md` with these goals, a focus and the learner's own paragraph. */
export function progressNote(goals: readonly GoalSeed[], since: Date): string {
  return [
    '---',
    'type: progress',
    'goals:',
    ...goals.flatMap((goal) => [
      `- id: ${q(goal.id)}`,
      `  title: ${q(goal.title)}`,
      `  status: ${goal.status}`,
      `  since: ${q(localDay(since))}`,
    ]),
    'focus: "Irregular past forms when telling stories."',
    'advice: []',
    '---',
    '',
    'My own plan: one short story every evening.',
    '',
  ].join('\n')
}

/** Writes `file` (relative, POSIX) in `folder`; `modified` sets its modification time. */
export async function writeNote(
  folder: string,
  file: string,
  text: string,
  modified?: Date,
): Promise<void> {
  const target = path.join(folder, ...file.split('/'))
  await mkdir(path.dirname(target), { recursive: true })
  await writeFile(target, text, 'utf8')
  if (modified) await utimes(target, modified, modified)
}
