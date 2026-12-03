import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { BookOpen, FileText, MessagesSquare, PencilLine, type LucideIcon } from 'lucide-react'
import { useEffect, useId, useRef, useState, type ReactNode } from 'react'

import { LoadError } from '@/components/load-error'
import { Skeleton } from '@/components/ui/skeleton'
import { NOTEBOOK_POLL_MS, notebookQuery } from '@/features/settings/use-notebook'
import { api, type Schemas } from '@/lib/api/client'
import { errorMessage } from '@/lib/api/errors'

import { GenerateMaterialDialog } from './generate-material-dialog'
import { NoteTakerStatus } from './note-taker-status'
import { dashboardQuery, treeQuery } from './use-library'

type Dashboard = Schemas['Dashboard']
type NoteKind = Schemas['RecentNote']['kind']

const count = (n: number, one: string, many: string) => `${String(n)} ${n === 1 ? one : many}`

const KINDS: Record<NoteKind, { label: string; icon: LucideIcon }> = {
  session: { label: 'Session', icon: MessagesSquare },
  exercises: { label: 'Exercises', icon: PencilLine },
  guide: { label: 'Guide', icon: BookOpen },
  progress: { label: 'Note', icon: FileText },
  note: { label: 'Note', icon: FileText },
}

const DAY_MS = 86_400_000

/** Midnight of `date`'s calendar day, on this computer's clock. */
const midnight = (date: Date) =>
  new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime()

/**
 * "yesterday", "5 days ago", "2 hours ago": how long ago `when` was, from now. Days are calendar
 * days (a note from this morning is never "yesterday"); within today, hours, then minutes.
 */
function ago(when: string): string {
  const format = new Intl.RelativeTimeFormat('en', { numeric: 'auto' })
  const then = new Date(when)
  const now = new Date()
  // Rounded: a day across a daylight-saving change is 23 or 25 hours long.
  const days = Math.round((midnight(then) - midnight(now)) / DAY_MS)
  if (days !== 0) return format.format(days, 'day')
  const elapsed = then.getTime() - now.getTime()
  const hours = Math.round(elapsed / 3_600_000)
  if (hours !== 0) return format.format(hours, 'hour')
  return format.format(Math.round(elapsed / 60_000), 'minute')
}

/** A figure of the panel: a group named by its label. */
function Tile({ label, children }: { label: string; children: ReactNode }) {
  const id = useId()
  return (
    <div
      role="group"
      aria-labelledby={id}
      className="bg-card flex flex-col gap-1 rounded-xl border px-4 py-3"
    >
      <span
        id={id}
        className="text-muted-foreground text-[0.6875rem] font-semibold tracking-[0.14em] uppercase"
      >
        {label}
      </span>
      {children}
    </div>
  )
}

const Figure = ({ children }: { children: ReactNode }) => (
  <span className="text-2xl font-extrabold tracking-tight">{children}</span>
)
const Caption = ({ children }: { children: ReactNode }) => (
  <span className="text-muted-foreground text-xs">{children}</span>
)

/** A list of the panel (Active goals, Frequent mistakes, Recent), a region named by its title. */
function Section({ title, children }: { title: string; children: ReactNode }) {
  const id = useId()
  return (
    <section
      aria-labelledby={id}
      className="bg-card flex min-w-0 flex-col gap-3 rounded-xl border px-4 py-3"
    >
      <h2
        id={id}
        className="text-muted-foreground text-[0.6875rem] font-semibold tracking-[0.14em] uppercase"
      >
        {title}
      </h2>
      {children}
    </section>
  )
}

function NoteLink({ path, children }: { path: string; children: ReactNode }) {
  return (
    <Link
      to="/library/$"
      params={{ _splat: path }}
      className="hover:text-primary underline-offset-4 hover:underline"
    >
      {children}
    </Link>
  )
}

function Figures({ dashboard }: { dashboard: Dashboard }) {
  const { streak_days: streak, practised_today: today, exercises } = dashboard
  const percent =
    exercises.judged > 0 ? Math.round((exercises.right / exercises.judged) * 100) : null
  return (
    <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
      <Tile label="Streak">
        {streak > 0 ? (
          <>
            <Figure>{count(streak, 'day', 'days')}</Figure>
            {!today && <Caption>Practise today to keep it</Caption>}
          </>
        ) : (
          <>
            <Figure>0</Figure>
            <Caption>Start one today</Caption>
          </>
        )}
      </Tile>
      <Tile label="This week">
        <Figure>{dashboard.week_sessions}</Figure>
        <Caption>{dashboard.week_sessions === 1 ? 'conversation' : 'conversations'}</Caption>
      </Tile>
      <Tile label="Practice time">
        <Figure>{dashboard.week_minutes} min</Figure>
        <Caption>this week</Caption>
      </Tile>
      <Tile label="Exercises">
        {percent !== null ? (
          <>
            <Figure>{percent}%</Figure>
            <Caption>{exercises.to_do} to do</Caption>
          </>
        ) : exercises.to_do > 0 ? (
          <>
            <Figure>{exercises.to_do} to do</Figure>
            <Caption>none checked yet</Caption>
          </>
        ) : (
          <>
            <Figure>—</Figure>
            <Caption>No exercises yet</Caption>
          </>
        )}
      </Tile>
    </div>
  )
}

function Goals({ dashboard }: { dashboard: Dashboard }) {
  return (
    <Section title="Active goals">
      {dashboard.goals_error ? (
        <p className="text-destructive text-sm">
          progress.md cannot be read: {dashboard.goals_error}{' '}
          <NoteLink path="progress.md">Open progress.md</NoteLink>
        </p>
      ) : dashboard.goals.length > 0 ? (
        <ul className="flex flex-col gap-1.5 text-sm">
          {dashboard.goals.map((goal, index) => (
            // Goals written by hand may repeat a title, and have no id.
            <li key={`${String(index)}:${goal.id ?? goal.title}`}>{goal.title}</li>
          ))}
        </ul>
      ) : (
        <p className="text-muted-foreground text-sm">No goals yet.</p>
      )}
      {!dashboard.goals_error && <NoteLink path="progress.md">All goals →</NoteLink>}
    </Section>
  )
}

/**
 * "Exercises →" for a mistake with none yet: asks the note-taker for them. The button stays where
 * it is (a keyboard user keeps their place) and reads "Requested" until the panel shows them; when
 * the request fails it says why and can be pressed again.
 */
function AskForExercises({ label }: { label: string }) {
  const queryClient = useQueryClient()
  const request = api.useMutation('post', '/v1/notebook/requests', {
    onSuccess: (view) => {
      queryClient.setQueryData(notebookQuery.queryKey, view)
    },
  })
  const requested = request.isPending || request.isSuccess
  return (
    <span className="flex flex-col items-end gap-0.5">
      <button
        type="button"
        aria-disabled={requested || undefined}
        className={
          requested
            ? 'text-muted-foreground cursor-default'
            : 'text-primary underline-offset-4 hover:underline'
        }
        onClick={() => {
          if (!requested) request.mutate({ body: { text: `Exercises on ${label}` } })
        }}
      >
        {requested ? 'Requested' : 'Exercises →'}
      </button>
      {request.isError && (
        <span role="alert" className="text-destructive text-xs">
          {errorMessage(request.error)}
        </span>
      )}
    </span>
  )
}

function Mistakes({ dashboard }: { dashboard: Dashboard }) {
  return (
    <Section title="Frequent mistakes">
      {dashboard.mistakes.length > 0 ? (
        <ul className="flex flex-col gap-2 text-sm">
          {dashboard.mistakes.map((mistake) => (
            <li key={mistake.key} className="flex flex-wrap items-baseline justify-between gap-x-3">
              <span className="min-w-0">
                {mistake.label}{' '}
                <span className="text-muted-foreground">
                  · {count(mistake.sessions, 'conversation', 'conversations')}
                </span>
              </span>
              {mistake.exercises_path ? (
                <NoteLink path={mistake.exercises_path}>Exercises →</NoteLink>
              ) : (
                <AskForExercises label={mistake.label} />
              )}
            </li>
          ))}
        </ul>
      ) : (
        <p className="text-muted-foreground text-sm">No mistakes noted yet.</p>
      )}
    </Section>
  )
}

function Recent({ dashboard }: { dashboard: Dashboard }) {
  return (
    <Section title="Recent">
      {dashboard.recent.length > 0 ? (
        <ul className="flex flex-col gap-2 text-sm">
          {dashboard.recent.map((note) => {
            const kind = KINDS[note.kind]
            const Icon = kind.icon
            return (
              <li key={note.path} className="flex items-baseline gap-2">
                <Icon
                  role="img"
                  aria-label={kind.label}
                  className="text-muted-foreground size-4 shrink-0 self-center"
                />
                <span className="min-w-0 flex-1 truncate">
                  <NoteLink path={note.path}>{note.title}</NoteLink>
                </span>
                <span className="text-muted-foreground shrink-0 text-xs">{ago(note.modified)}</span>
              </li>
            )
          })}
        </ul>
      ) : (
        <p className="text-muted-foreground text-sm">Nothing yet.</p>
      )}
    </Section>
  )
}

/**
 * The library's first screen: the learner's progress, computed by the api from the folder
 * (the streak, this week, practice time, exercises, goals, frequent mistakes) and an index of
 * the latest notes. Read again whenever it opens, and every few seconds while the note-taker
 * is working.
 */
export function ProgressPanel() {
  const notebook = useQuery(notebookQuery)
  const busy = notebook.data
    ? notebook.data.pending_notes > 0 || notebook.data.pending_requests > 0
    : false
  const dashboard = useQuery({
    ...dashboardQuery,
    refetchInterval: busy ? NOTEBOOK_POLL_MS : false,
  })
  const queryClient = useQueryClient()
  const wasBusy = useRef(busy)
  // The note-taker just finished: what it wrote last may have landed after the last read, so
  // the figures and the tree are read once more.
  useEffect(() => {
    if (wasBusy.current && !busy) {
      void queryClient.invalidateQueries({ queryKey: dashboardQuery.queryKey })
      void queryClient.invalidateQueries({ queryKey: treeQuery.queryKey })
    }
    wasBusy.current = busy
  }, [busy, queryClient])
  const tree = useQuery(treeQuery)
  // Counted, so a second request with the same words still changes the live region (and is heard).
  const [announcement, setAnnouncement] = useState({ text: '', count: 0 })
  const announce = (text: string) => {
    setAnnouncement((current) => ({ text, count: current.count + 1 }))
  }
  const empty = tree.data ? !tree.data.entries.some((entry) => entry.kind === 'file') : false

  return (
    <section aria-labelledby="library-title" className="flex flex-col gap-6">
      <header className="flex flex-wrap items-end justify-between gap-4">
        <div className="flex flex-col gap-1">
          <p className="text-muted-foreground text-[0.6875rem] font-semibold tracking-[0.14em] uppercase">
            Your notebook
          </p>
          <h1 id="library-title" className="text-3xl font-extrabold tracking-tight">
            Progress
          </h1>
        </div>
        <GenerateMaterialDialog onRequested={announce} />
      </header>
      <p role="status" className="sr-only">
        {announcement.text}
        {announcement.count % 2 === 0 ? '' : '\u00a0'}
      </p>
      <NoteTakerStatus />
      {empty ? (
        <p className="text-muted-foreground">
          Your notebook is empty. Practise a conversation and its note will appear here.{' '}
          <Link to="/practice" className="text-primary underline underline-offset-4">
            Go to Practice
          </Link>
        </p>
      ) : dashboard.data ? (
        <>
          <Figures dashboard={dashboard.data} />
          <div className="grid gap-3 lg:grid-cols-2">
            <Goals dashboard={dashboard.data} />
            <Mistakes dashboard={dashboard.data} />
          </div>
          <Recent dashboard={dashboard.data} />
        </>
      ) : dashboard.isError ? (
        <LoadError error={dashboard.error} onRetry={() => void dashboard.refetch()} />
      ) : (
        <Skeleton aria-label="Loading" className="h-48 rounded-xl" />
      )}
    </section>
  )
}
