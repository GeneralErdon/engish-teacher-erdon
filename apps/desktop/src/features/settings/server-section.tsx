import { useQuery } from '@tanstack/react-query'
import { RotateCcw, XCircle } from 'lucide-react'
import { RadioGroup as RadioGroupPrimitive } from 'radix-ui'
import { useState } from 'react'

import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { systemQuery } from '@/features/setup/use-setup'
import { BackendStatus } from '@/features/status/backend-status'
import {
  switchToAnotherServer,
  switchToThisComputer,
  type LocalBackend,
  type LocalState,
} from '@/lib/local-backend'
import {
  backendUrl,
  inApp,
  localBackend,
  normalizeServer,
  onPhone,
  reloadApp,
  saveServer,
  savedServer,
} from '@/lib/platform'
import { cn } from '@/lib/utils'

const CHECK_TIMEOUT_MS = 5_000

/**
 * Where the app finds the tutor. In a browser, the page's own server. In the installed app
 * (desktop or Android), any computer on the network: checked, saved on this device, then the app
 * reloads to use it. The all-in-one and phone apps choose between their own api (on this
 * computer, or inside the phone app) and another server.
 */
export function ServerSection() {
  const local = localBackend()
  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center gap-3 text-sm">
        <code className="bg-muted rounded-md px-2 py-1">{backendUrl()}</code>
        <BackendStatus />
      </div>
      {local ? <BackendChoice local={local} /> : inApp() && <ServerForm />}
    </div>
  )
}

const STATES: Record<LocalState, string> = {
  ready: 'Running',
  starting: 'Starting…',
  failed: 'Failed',
  off: 'Stopped',
}

type Choice = LocalBackend['choice']

/**
 * The all-in-one or phone app: its own api, or another server. Switching goes through Tauri,
 * which stops or starts the api here, then the app reloads on the new address. The phone's own
 * api is started by the same command as the computer's.
 */
function BackendChoice({ local }: { local: LocalBackend }) {
  const own = onPhone()
    ? ({ value: 'this_phone', title: 'This phone', name: 'this phone' } as const)
    : ({ value: 'this_computer', title: 'This computer', name: 'this computer' } as const)
  const [choice, setChoice] = useState<Choice>(local.choice)
  const [switching, setSwitching] = useState(false)
  // Another server being checked or switched to: one switch at a time, or two race in Tauri.
  const [checking, setChecking] = useState(false)
  const [error, setError] = useState<string>()

  const chooseThisComputer = () => {
    setSwitching(true)
    setError(undefined)
    // On success the page reloads: the choice stays disabled until then.
    void switchToThisComputer().then(reloadApp, (failure: unknown) => {
      setChoice(local.choice)
      setSwitching(false)
      setError(`Could not switch to ${own.name}: ${String(failure)}`)
    })
  }

  return (
    <div className="flex flex-col gap-3">
      <RadioGroupPrimitive.Root
        aria-label="Backend"
        value={choice}
        disabled={switching || checking}
        onValueChange={(next) => {
          const picked = next as Choice
          setChoice(picked)
          // The app's own api has nothing to check: switch at once. Another server needs an
          // address.
          if (picked === own.value && local.choice !== own.value) chooseThisComputer()
        }}
        className="grid gap-2 sm:grid-cols-2"
      >
        <Option value={own.value} title={own.title} hint={STATES[local.state]} />
        <Option
          value="another_server"
          title="Another server"
          hint="A computer on your network running the tutor"
        />
      </RadioGroupPrimitive.Root>
      {error && (
        <p role="alert" className="text-destructive text-sm">
          {error}
        </p>
      )}
      {local.choice === 'this_computer' && <Engines />}
      {choice === 'another_server' && (
        <ServerForm
          initial={local.server ?? ''}
          onUse={switchToAnotherServer}
          onBusy={setChecking}
        />
      )}
    </div>
  )
}

const ENGINE_NAMES = { recognition: 'Speech recognition', router: 'Voice and local chat' } as const

/** While an engine starts (a broken one fails after its backoff), its state is read again. */
const STARTING_POLL_MS = 5_000

/**
 * The engines the api runs on this computer (`GET /v1/system`). Read when Settings opens, and
 * every 5 s only while one starts: each read runs llama-server once to list the GPUs. An engine
 * the api gave up on says why: its binary and its log.
 */
function Engines() {
  const system = useQuery({
    ...systemQuery,
    refetchInterval: ({ state }) =>
      state.data?.engines.some((engine) => engine.state === 'starting') ? STARTING_POLL_MS : false,
  })
  if (!system.data) return null
  const failed = system.data.engines.filter((engine) => engine.state === 'failed')
  return (
    <div className="flex flex-col gap-2">
      <ul className="text-muted-foreground flex flex-col gap-1 text-sm">
        {system.data.engines.map((engine) => (
          <li key={engine.engine}>
            {ENGINE_NAMES[engine.engine]}:{' '}
            <span className={cn(engine.state === 'failed' && 'text-destructive font-medium')}>
              {engine.state}
            </span>
          </li>
        ))}
      </ul>
      {failed.map((engine) => (
        <Alert key={engine.engine} variant="destructive">
          <XCircle />
          <AlertTitle>{ENGINE_NAMES[engine.engine]} stopped</AlertTitle>
          <AlertDescription>{engine.message ?? 'It could not start.'}</AlertDescription>
        </Alert>
      ))}
    </div>
  )
}

function Option({ value, title, hint }: { value: Choice; title: string; hint: string }) {
  const titleId = `backend-${value}`
  return (
    <RadioGroupPrimitive.Item
      value={value}
      aria-labelledby={titleId}
      aria-describedby={`${titleId}-hint`}
      className={cn(
        'focus-visible:ring-ring/50 flex flex-col gap-1 rounded-lg border p-3 text-left text-sm outline-none focus-visible:ring-[3px] disabled:opacity-60',
        'data-[state=checked]:border-primary',
      )}
    >
      <span id={titleId} className="font-medium">
        {title}
      </span>
      <span id={`${titleId}-hint`} className="text-muted-foreground text-xs">
        {hint}
      </span>
    </RadioGroupPrimitive.Item>
  )
}

function ServerForm({
  initial,
  onUse,
  onBusy,
}: {
  /** The all-in-one app: the other server it uses, if any. */
  initial?: string
  /** The all-in-one app: switch through Tauri. Else the address is saved on this device. */
  onUse?: (url: string) => Promise<unknown>
  /** Told when a check (and switch) starts and ends. */
  onBusy?: (busy: boolean) => void
}) {
  const saved = onUse ? undefined : savedServer()
  const [address, setAddress] = useState(initial ?? saved ?? '')
  const [checking, setCheckingState] = useState(false)
  const [error, setError] = useState<string>()

  const setChecking = (busy: boolean) => {
    setCheckingState(busy)
    onBusy?.(busy)
  }

  const save = async () => {
    const url = normalizeServer(address)
    if (!url) {
      setError('Enter the address of the computer running the tutor, like 192.168.0.10:8080.')
      return
    }
    setError(undefined)
    setChecking(true)
    try {
      const response = await fetch(
        new Request(`${url}/healthz`, { signal: AbortSignal.timeout(CHECK_TIMEOUT_MS) }),
      )
      if (!response.ok) throw new Error(`HTTP ${String(response.status)}`)
    } catch {
      setChecking(false)
      setError(
        `No tutor answered at ${url}. Is the api running there, listening on the network (just dev-api 0.0.0.0), and is this device on the same network?`,
      )
      return
    }
    if (onUse) {
      try {
        await onUse(url)
      } catch (failure) {
        setChecking(false)
        setError(`Could not switch to ${url}: ${String(failure)}`)
        return
      }
    } else {
      saveServer(url)
    }
    reloadApp()
  }

  return (
    <form
      onSubmit={(event) => {
        event.preventDefault()
        void save()
      }}
      className="flex flex-col gap-2"
    >
      <label htmlFor="server" className="text-sm font-medium">
        Server address
      </label>
      <div className="flex flex-wrap gap-2">
        <input
          id="server"
          inputMode="url"
          autoCapitalize="off"
          autoCorrect="off"
          spellCheck={false}
          placeholder="192.168.0.10:8080"
          value={address}
          onChange={(event) => {
            setAddress(event.target.value)
          }}
          aria-invalid={error !== undefined}
          aria-describedby="server-hint"
          className="border-input bg-background focus-visible:ring-ring/50 h-9 min-w-0 flex-1 rounded-md border px-3 font-mono text-sm outline-none focus-visible:ring-[3px]"
        />
        <Button type="submit" disabled={checking}>
          {checking ? 'Checking…' : 'Check and use'}
        </Button>
        {saved && (
          <Button
            type="button"
            variant="outline"
            onClick={() => {
              saveServer(null)
              reloadApp()
            }}
          >
            <RotateCcw /> This computer
          </Button>
        )}
      </div>
      <p
        id="server-hint"
        role={error ? 'alert' : undefined}
        className={error ? 'text-destructive text-sm' : 'text-muted-foreground text-sm'}
      >
        {error ??
          (onUse
            ? 'The address of a computer running the tutor, like 192.168.0.10:8080.'
            : 'Empty means this computer. To use the tutor from your phone, run the api on your computer with just dev-api 0.0.0.0 and enter its address here.')}
      </p>
    </form>
  )
}
