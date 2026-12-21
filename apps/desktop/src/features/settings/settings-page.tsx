import { AlertTriangle, AudioLines, Bot, GraduationCap, Palette, Server } from 'lucide-react'
import type { ReactNode } from 'react'

import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { INK_TEXT } from '@/components/ink'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { errorMessage } from '@/lib/api/errors'
import { onThisPhone } from '@/lib/platform'
import { cn } from '@/lib/utils'

import { AppearanceSection } from './appearance-section'
import { LanguageModelSettings } from './language-model-section'
import { LearningSection } from './learning-section'
import { SectionIndex } from './section-index'
import { SETTINGS_SECTIONS } from './sections'
import { ServerSection } from './server-section'
import { SpeechSection } from './speech-section'
import { useLlmSettings, usePresets } from './use-llm'

export function SettingsPage() {
  return (
    <div className="flex flex-col gap-8">
      <header className="flex flex-col gap-2">
        <h1 className="text-4xl font-extrabold sm:text-6xl">Settings</h1>
        <p className="text-muted-foreground max-w-2xl">
          The model your tutor thinks with, its voice, how you learn, and how the app looks.
        </p>
      </header>

      <div className="flex flex-col gap-6 xl:grid xl:grid-cols-[12rem_minmax(0,1fr)] xl:items-start xl:gap-10">
        <SectionIndex sections={SETTINGS_SECTIONS} />
        <div className="flex min-w-0 flex-col gap-10">
          <Section
            id="language-model"
            icon={<Bot />}
            description="Pick who answers: a model on this computer, a free cloud tier, or your own API key. Keys stay in the backend and are never shown again."
          >
            <LanguageModelSection />
          </Section>

          <Section
            id="voice"
            icon={<AudioLines />}
            description="Turns what you say into text, and the tutor's replies into speech, on your own machine: your voice never leaves it."
          >
            {onThisPhone() ? (
              <p className="text-muted-foreground text-sm">
                The tutor&apos;s voice comes to this phone in the next update.
              </p>
            ) : (
              <SpeechSection />
            )}
          </Section>

          <Section
            id="learning"
            icon={<GraduationCap />}
            description="Your level, and the language your mistakes are explained in."
          >
            <LearningSection />
          </Section>

          <Section
            id="appearance"
            icon={<Palette />}
            description="Follow the system, or pick a theme."
          >
            <AppearanceSection />
          </Section>

          <Section id="backend" icon={<Server />} description="Where this app finds the tutor.">
            <ServerSection />
          </Section>
        </div>
      </div>
    </div>
  )
}

function LanguageModelSection() {
  const presets = usePresets()
  const settings = useLlmSettings()

  if (presets.isError || settings.isError) {
    return (
      <Alert variant="destructive">
        <AlertTriangle />
        <AlertTitle>Could not load the model settings</AlertTitle>
        <AlertDescription className="flex flex-col items-start gap-3">
          {errorMessage(presets.isError ? presets.error : settings.error)}
          <Button
            size="sm"
            variant="outline"
            onClick={() => {
              void presets.refetch()
              void settings.refetch()
            }}
          >
            Try again
          </Button>
        </AlertDescription>
      </Alert>
    )
  }

  if (!presets.data || !settings.data) {
    return (
      <div aria-label="Loading" className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
        {Array.from({ length: 6 }, (_, index) => (
          <Skeleton key={index} className="h-28 rounded-xl" />
        ))}
      </div>
    )
  }

  return <LanguageModelSettings presets={presets.data} settings={settings.data} />
}

/**
 * One section of Settings: a card whose heading carries the section's ink mark, as the index
 * does. The heading takes focus when the index jumps to it.
 */
function Section({
  id,
  icon,
  description,
  children,
}: {
  id: string
  icon: ReactNode
  description: string
  children: ReactNode
}) {
  const section = SETTINGS_SECTIONS.find((candidate) => candidate.id === id)
  if (!section) throw new Error(`Unknown settings section: ${id}`)

  return (
    <section id={id} className="scroll-mt-20 md:scroll-mt-6">
      {/* Still the section's card for its forms, but open on the page: a rule above, no box, so
          the provider tiles are the only cards. */}
      <Card className="gap-5 rounded-none border-0 border-t bg-transparent pt-8 pb-0 shadow-none">
        <CardHeader className="px-0">
          <CardTitle className="flex items-center gap-3 text-xl">
            <span
              aria-hidden="true"
              className={cn(
                'grid size-8 shrink-0 place-items-center rounded-md border-[1.5px] border-current [&_svg]:size-4',
                INK_TEXT[section.ink],
              )}
            >
              {icon}
            </span>
            <h2 id={`${id}-title`} tabIndex={-1} className="outline-none">
              {section.title}
            </h2>
          </CardTitle>
          <CardDescription>{description}</CardDescription>
        </CardHeader>
        <CardContent className="px-0">{children}</CardContent>
      </Card>
    </section>
  )
}
