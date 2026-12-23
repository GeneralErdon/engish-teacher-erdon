import { invoke } from '@tauri-apps/api/core'
import { Check, Copy, Gauge, Loader2, Mic, Square } from 'lucide-react'
import { useCallback, useEffect, useRef, useState } from 'react'

import { Button } from '@/components/ui/button'
import { useRecorder } from '@/features/practice/use-recorder'
import { api, fetchClient, type Schemas } from '@/lib/api/client'
import { errorMessage } from '@/lib/api/errors'
import { watchLeaving } from '@/lib/leaving'

type SpeechCheck = Schemas['SpeechCheck']

/** Read aloud as written: a recognizer that tidies them up hides them from the tutor. */
const SENTENCES = [
  { text: 'Yesterday I goed to the park with my sister.', mistake: 'I goed' },
  { text: 'She don’t like coffee in the morning.', mistake: 'she don’t' },
  { text: 'He have two brothers and one sister.', mistake: 'he have' },
  { text: 'I am agree with you about the film.', mistake: 'I am agree' },
  { text: 'There is many people in the street today.', mistake: 'there is many' },
] as const

/** The longest recording the api takes: 30 s, in 20 ms frames. */
const MAX_FRAMES = 30 * 50

/** What the app knows of the phone (`phone_info`, a Tauri command). */
interface PhoneInfo {
  model: string
  android: string
  ram_mb: number | null
  app_version: string
}

const words = (text: string) =>
  ` ${text
    .toLowerCase()
    .replaceAll('’', "'")
    .replace(/[^a-z' ]+/g, ' ')
    .split(/\s+/)
    .filter(Boolean)
    .join(' ')} `

/** Whether the mistake is still in what was heard, ignoring case and punctuation. */
function kept(mistake: string, heard: string) {
  return words(heard).includes(words(mistake))
}

/** "Poco X7 Pro, Android 15, 11500 MB of memory, app 0.2.0". */
function describe(phone: PhoneInfo) {
  const ram = phone.ram_mb === null ? '' : `, ${String(phone.ram_mb)} MB of memory`
  return `${phone.model}, Android ${phone.android}${ram}, app ${phone.app_version}`
}

const seconds = (ms: number) => `${(ms / 1000).toFixed(1)} s`

function rows(check: SpeechCheck): [string, string][] {
  return [
    ['Voice, loading', seconds(check.voice_load_ms)],
    ['Voice, first sound', seconds(check.first_audio_ms)],
    ['Voice, time per second spoken', `${check.voice_real_time_factor.toFixed(2)} s`],
    ['Recognition, loading', seconds(check.recognition_load_ms)],
    [`Recognition of ${check.clip_s.toFixed(1)} s`, seconds(check.recognition_ms)],
    ['Memory', check.resident_mb === null ? 'unknown' : `${String(check.resident_mb)} MB`],
  ]
}

/** The result as text to send: figures and test sentences only, nothing about the learner. */
function report(check: SpeechCheck, phone: PhoneInfo | null, heard: Record<number, string>) {
  const lines = ['voice-tutor speed check']
  if (phone) lines.push(describe(phone))
  for (const [name, value] of rows(check)) lines.push(`${name}: ${value}`)
  lines.push(`Heard: ${check.heard}`)
  SENTENCES.forEach(({ text, mistake }, index) => {
    const said = heard[index]
    if (said === undefined) return
    lines.push(`Read: ${text}`, `Heard (${kept(mistake, said) ? 'kept' : 'lost'}): ${said}`)
  })
  return lines.join('\n')
}

/** How fast this phone speaks and listens, as text the learner can send. */
export function SpeedCheck() {
  const check = api.useMutation('post', '/v1/speech/check')
  const [phone, setPhone] = useState<PhoneInfo | null>(null)
  const [heard, setHeard] = useState<Record<number, string>>({})

  useEffect(() => {
    invoke<PhoneInfo>('phone_info').then(setPhone, () => undefined)
  }, [])

  const onHeard = useCallback((index: number, text: string) => {
    setHeard((current) => ({ ...current, [index]: text }))
  }, [])

  return (
    <section aria-labelledby="speed-check" className="flex flex-col gap-3">
      <h3 id="speed-check" className="text-sm font-medium">
        Speed check
      </h3>
      <p className="text-muted-foreground text-xs">
        Measures how fast this phone speaks and listens. It takes up to a minute.
      </p>
      <Button
        size="sm"
        variant="outline"
        className="self-start"
        disabled={check.isPending}
        onClick={() => {
          check.mutate({})
        }}
      >
        {check.isPending ? <Loader2 className="animate-spin" /> : <Gauge />}
        {check.isPending ? 'Checking…' : 'Check the speed'}
      </Button>
      {check.isError && (
        <p role="alert" className="text-destructive text-xs">
          {errorMessage(check.error)}
        </p>
      )}
      {check.data && (
        <>
          {phone && <p className="text-muted-foreground text-xs">{describe(phone)}</p>}
          <dl className="grid grid-cols-[1fr_auto] gap-x-4 gap-y-1 text-sm">
            {rows(check.data).map(([name, value]) => (
              <div key={name} className="contents">
                <dt className="text-muted-foreground">{name}</dt>
                <dd className="text-right font-mono">{value}</dd>
              </div>
            ))}
          </dl>
          <p className="text-muted-foreground text-xs">Heard: {check.data.heard}</p>
          <ReadSentences heard={heard} onHeard={onHeard} />
          <CopyReport text={report(check.data, phone, heard)} />
        </>
      )}
    </section>
  )
}

/** Five sentences with a mistake each, to see which mistakes reach the tutor. */
function ReadSentences({
  heard,
  onHeard,
}: {
  heard: Record<number, string>
  onHeard: (index: number, text: string) => void
}) {
  const frames = useRef<ArrayBuffer[]>([])
  const [reading, setReading] = useState<number>()
  const recorder = useRecorder((pcm) => {
    frames.current.push(pcm)
    if (frames.current.length === MAX_FRAMES && reading !== undefined) void finish(reading)
  })
  const { stop } = recorder
  // Leaving the app turns the microphone off, and what was read so far is dropped.
  useEffect(() => watchLeaving(() => void stop()), [stop])
  const [sending, setSending] = useState(false)
  const [error, setError] = useState<string>()

  const start = async (index: number) => {
    frames.current = []
    setError(undefined)
    setReading(index)
    await recorder.start()
  }

  async function finish(index: number) {
    await recorder.stop()
    setSending(true)
    try {
      const recording = new Blob(frames.current.slice(0, MAX_FRAMES))
      const { data } = await fetchClient.POST('/v1/speech/heard', {
        // The document can only call a binary body a string.
        body: recording as unknown as string,
        bodySerializer: (body) => body,
        headers: { 'Content-Type': 'application/octet-stream' },
      })
      if (data) onHeard(index, data.text)
    } catch (failure) {
      setError(errorMessage(failure))
    } finally {
      setSending(false)
    }
  }

  const problem = error ?? recorder.error
  return (
    <div className="flex flex-col gap-2">
      <h4 className="text-sm font-medium">Read these 5 sentences (optional)</h4>
      <p className="text-muted-foreground text-xs">
        Each has a mistake on purpose. Read it as it is written: the tutor can only correct what
        this phone hears.
      </p>
      <ol className="flex flex-col gap-3">
        {SENTENCES.map(({ text, mistake }, index) => {
          const recording = reading === index && recorder.state === 'recording'
          const said = heard[index]
          return (
            <li key={text} className="flex items-start gap-3 text-sm">
              <Button
                size="icon-sm"
                variant={recording ? 'default' : 'outline'}
                aria-label={recording ? `Stop reading: ${text}` : `Read: ${text}`}
                disabled={sending || (recorder.state !== 'idle' && !recording)}
                onClick={() => void (recording ? finish(index) : start(index))}
              >
                {sending && reading === index ? (
                  <Loader2 className="animate-spin" />
                ) : recording ? (
                  <Square className="fill-current" />
                ) : (
                  <Mic />
                )}
              </Button>
              <span className="flex min-w-0 flex-col">
                <span>{text}</span>
                {said !== undefined && (
                  <span className="text-muted-foreground text-xs">
                    {kept(mistake, said) ? 'Mistake kept' : 'Mistake lost'}: {said || '(nothing)'}
                  </span>
                )}
              </span>
            </li>
          )
        })}
      </ol>
      {problem && (
        <p role="alert" className="text-destructive text-xs">
          {problem}
        </p>
      )}
    </div>
  )
}

function CopyReport({ text }: { text: string }) {
  const [state, setState] = useState<'idle' | 'copied' | 'refused'>('idle')

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(text)
      setState('copied')
    } catch {
      setState('refused')
    }
  }

  return (
    <div className="flex flex-col items-start gap-2">
      <Button size="sm" onClick={() => void copy()}>
        {state === 'copied' ? <Check /> : <Copy />}
        {state === 'copied' ? 'Copied' : 'Copy the result'}
      </Button>
      {state === 'refused' && (
        <textarea
          readOnly
          aria-label="The result, to copy by hand"
          value={text}
          rows={8}
          className="border-input bg-card w-full rounded-md border p-2 font-mono text-xs"
          onFocus={(event) => {
            event.currentTarget.select()
          }}
        />
      )}
    </div>
  )
}
