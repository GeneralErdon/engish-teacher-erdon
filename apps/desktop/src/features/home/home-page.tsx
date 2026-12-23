import { Link } from '@tanstack/react-router'
import {
  ArrowRight,
  Bot,
  Check,
  MessagesSquare,
  Mic,
  RotateCw,
  Server,
  ShieldCheck,
} from 'lucide-react'
import { m, type Variants } from 'motion/react'
import type { ReactNode } from 'react'

import { Guilloche } from '@/components/guilloche'
import { Stamp } from '@/components/stamp'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { conversationOf, useLlmSettings } from '@/features/settings/use-llm'
import { useSpeechStatus } from '@/features/settings/use-speech'
import { useHealth } from '@/features/status/use-health'
import { backendUrl, onThisPhone } from '@/lib/platform'
import { cn } from '@/lib/utils'

const list: Variants = { show: { transition: { staggerChildren: 0.07 } } }
const item: Variants = {
  hidden: { opacity: 0, y: 16 },
  show: { opacity: 1, y: 0, transition: { duration: 0.4, ease: [0.22, 1, 0.36, 1] } },
}

export function HomePage() {
  const health = useHealth()
  const online = health.isSuccess
  const settings = useLlmSettings({ enabled: online })
  // The phone's own api has no voice yet: nothing to ask about speech there.
  const phone = onThisPhone()
  const speech = useSpeechStatus({ enabled: online && !phone })
  const { provider, model } = settings.data ? conversationOf(settings.data) : {}
  // On the phone the api's own provider is left out: with none added there is nothing to talk with.
  const unassigned = phone && !provider
  const modelChosen = settings.data?.source === 'saved' && !unassigned
  const hearing = speech.data?.recognition.model_ready
  const speaking = speech.data?.synthesis.model_ready

  return (
    <m.div variants={list} initial="hidden" animate="show" className="flex flex-col gap-8">
      <m.section variants={item} aria-labelledby="welcome">
        <div className="relative isolate -mr-4 overflow-x-clip py-2 pr-4 sm:-mr-6 sm:py-6 sm:pr-6 md:-mr-10 md:pr-10">
          {/* The rosette fades out on its own (a radial mask), so it never ends at an edge. From
              xl it sits beside the text; narrower, a smaller one comes in from the screen's edge
              level with the actions, clear of the headline. */}
          <Guilloche className="absolute -right-24 bottom-0 -z-10 size-72 translate-y-1/4 opacity-80 [mask-image:radial-gradient(closest-side,#000_40%,transparent)] sm:size-80 xl:hidden" />
          <Guilloche className="absolute top-1/2 right-0 -z-10 hidden size-[30rem] -translate-y-1/2 [mask-image:radial-gradient(closest-side,#000_40%,transparent)] xl:block" />
          <div className="relative flex max-w-2xl flex-col items-start gap-5">
            <h1
              id="welcome"
              className="text-5xl leading-[0.98] font-extrabold lg:text-6xl xl:text-7xl"
            >
              Speak English with confidence.
            </h1>
            <p className="text-muted-foreground max-w-prose text-base sm:text-lg">
              Your personal speaking coach: real conversations, gentle corrections and honest
              pronunciation feedback, at your own pace.
            </p>
            <div className="flex flex-wrap items-center gap-3">
              <Button size="lg" asChild>
                <Link to="/practice">
                  <MessagesSquare aria-hidden="true" /> Start a conversation
                </Link>
              </Button>
              <Button size="lg" variant="outline" asChild>
                <Link to="/settings">
                  Choose a language model <ArrowRight aria-hidden="true" />
                </Link>
              </Button>
            </div>
            <p className="text-muted-foreground flex items-center gap-1.5 text-sm">
              <ShieldCheck className="text-success size-4" aria-hidden="true" /> Private · runs on
              your own machine
            </p>
          </div>
        </div>
      </m.section>

      <m.section variants={item} aria-label="Status">
        <Card className="divide-border gap-0 divide-y py-0 xl:grid xl:grid-cols-3 xl:divide-x xl:divide-y-0">
          <StatusCard
            icon={<Server />}
            title="Backend"
            badge={
              online ? (
                <Badge className="bg-success/10 text-success">Online</Badge>
              ) : health.isError ? (
                <Badge variant="destructive">Offline</Badge>
              ) : undefined
            }
          >
            {health.isPending && <Skeleton className="h-4 w-32" />}
            {online && (
              <p>
                Version {health.data.version} at <code className="text-xs">{backendUrl()}</code>
              </p>
            )}
            {health.isError && (
              <div className="flex flex-col items-start gap-3">
                <p>
                  Start it with <code className="text-xs">just dev-api</code> or{' '}
                  <code className="text-xs">just up</code>.
                </p>
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => void health.refetch()}
                  disabled={health.isFetching}
                >
                  <RotateCw
                    aria-hidden="true"
                    className={cn(health.isFetching && 'animate-spin')}
                  />
                  Retry
                </Button>
              </div>
            )}
          </StatusCard>

          <StatusCard
            icon={<Bot />}
            title="Language model"
            badge={
              settings.data &&
              !unassigned && (
                <Badge variant="secondary">{modelChosen ? 'Saved in the app' : 'From .env'}</Badge>
              )
            }
          >
            {!online && <p>Waiting for the backend.</p>}
            {online && !settings.data && <Skeleton className="h-4 w-40" />}
            {settings.data && !provider && (
              <div className="flex flex-col items-start gap-2">
                <p>No model chosen for the conversation yet.</p>
                <Button size="sm" variant="link" className="h-auto px-0" asChild>
                  <Link to="/settings">Choose one</Link>
                </Button>
              </div>
            )}
            {provider && (
              <div className="flex flex-col items-start gap-2">
                <p>
                  <span className="text-foreground font-medium">{provider.name}</span>
                  {model && (
                    <>
                      {' · '}
                      <code className="text-xs">{model}</code>
                    </>
                  )}
                </p>
                <Button size="sm" variant="link" className="h-auto px-0" asChild>
                  <Link to="/settings">Change</Link>
                </Button>
              </div>
            )}
          </StatusCard>

          <StatusCard
            icon={<Mic />}
            title="Voice"
            badge={
              speech.data &&
              (hearing && speaking ? (
                <Badge className="bg-success/10 text-success">Ready</Badge>
              ) : (
                <Badge variant="outline">
                  {hearing || speaking ? 'Half set up' : 'Not set up'}
                </Badge>
              ))
            }
          >
            {phone && <p>The tutor&apos;s voice comes to this phone in the next update.</p>}
            {!phone && !online && <p>Waiting for the backend.</p>}
            {!phone && online && !speech.data && <Skeleton className="h-4 w-40" />}
            {speech.data && (
              <div className="flex flex-col items-start gap-2">
                <p>
                  {hearing && speaking
                    ? 'Press the mic in Practice and speak: your tutor answers out loud.'
                    : hearing
                      ? 'You can speak to your tutor; its voice needs a one-time setup.'
                      : 'Speech runs on your machine; it needs a one-time setup.'}
                </p>
                {!(hearing && speaking) && (
                  <Button size="sm" variant="link" className="h-auto px-0" asChild>
                    <Link to="/settings">Set it up</Link>
                  </Button>
                )}
              </div>
            )}
          </StatusCard>
        </Card>
      </m.section>

      <m.section variants={item} aria-labelledby="getting-started" className="flex flex-col gap-4">
        <h2 id="getting-started" className="text-xl font-semibold">
          Getting started
        </h2>
        <ol aria-labelledby="getting-started" className="grid gap-x-8 gap-y-5 xl:grid-cols-3">
          <Step n={1} done={online} title="Start the backend">
            It runs the tutor on your machine.
          </Step>
          <Step n={2} done={modelChosen} title="Pick a language model">
            Ollama, Ollama Cloud, OpenAI, Anthropic, Gemini or any compatible server.
          </Step>
          <Step n={3} done={false} title="Have your first conversation">
            Write or speak to your tutor in{' '}
            <Link to="/practice" className="text-primary underline-offset-4 hover:underline">
              Practice
            </Link>
            .
          </Step>
        </ol>
      </m.section>
    </m.div>
  )
}

function StatusCard({
  icon,
  title,
  badge,
  children,
}: {
  icon: ReactNode
  title: string
  badge?: ReactNode
  children: ReactNode
}) {
  return (
    <div className="flex min-w-0 flex-col gap-3 p-5">
      <div className="flex min-h-6 items-center justify-between gap-2">
        <div className="text-muted-foreground flex items-center gap-2 font-sans text-[0.6875rem] font-semibold tracking-[0.14em] uppercase [&_svg]:size-4 [&_svg]:text-primary">
          {icon}
          {title}
        </div>
        {badge}
      </div>
      <div className="text-muted-foreground text-sm">{children}</div>
    </div>
  )
}

function Step({
  n,
  done,
  title,
  children,
}: {
  n: number
  done: boolean
  title: string
  children: ReactNode
}) {
  return (
    <li className="flex flex-col gap-2 border-t pt-4">
      <div className="flex items-center gap-3">
        {/* A seal per step, as on a visa page: solid when done, dashed while it waits. */}
        {done ? (
          <Stamp ink="green" shape="round" className="size-9 p-0">
            <Check aria-label="Done" />
          </Stamp>
        ) : (
          <Stamp ink="ochre" shape="round" pending className="size-9 p-0 text-xs tracking-normal">
            {n}
          </Stamp>
        )}
        <span className="text-sm font-semibold">{title}</span>
      </div>
      <p className="text-muted-foreground text-sm">{children}</p>
    </li>
  )
}
