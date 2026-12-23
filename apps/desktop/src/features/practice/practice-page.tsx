import { Link } from '@tanstack/react-router'
import {
  KeyRound,
  MessagesSquare,
  MicOff,
  Phone,
  RotateCw,
  TriangleAlert,
  Volume2,
  VolumeOff,
  WifiOff,
} from 'lucide-react'
import { useCallback, useEffect, useRef, useState } from 'react'

import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Guilloche } from '@/components/guilloche'
import { Button } from '@/components/ui/button'
import { conversationOf, useLlmSettings, type LlmSettings } from '@/features/settings/use-llm'
import { useSpeechStatus } from '@/features/settings/use-speech'
import { askForMicrophone } from '@/lib/audio/permission'
import { microphoneError } from '@/lib/audio/source'
import { inApp, onThisPhone } from '@/lib/platform'

import { CallView } from './call-view'
import { Composer } from './composer'
import { LevelStamp } from './level-stamp'
import { TurnView } from './turn-view'
import { SESSION_START_TIMEOUT_MS, useConversation } from './use-conversation'
import { useRecorder } from './use-recorder'
import { useVoiceReplies } from './use-voice-replies'

const STARTERS = [
  'Hi! Can we talk about my weekend?',
  "I'd like to practise ordering food in a restaurant.",
  'Can you help me prepare for a job interview?',
]

/** What the learner still has to set up before talking through their own AI provider. */
function missingSetup(settings: LlmSettings): 'key' | 'model' | undefined {
  const { provider } = conversationOf(settings)
  if (provider) return provider.api_key_set ? undefined : 'key'
  return settings.providers.some((candidate) => candidate.api_key_set) ? 'model' : 'key'
}

export function PracticePage() {
  // The page reloads on every backend switch, so this holds for the page's life.
  const phone = onThisPhone()
  const [voiceReplies, setVoiceReplies] = useVoiceReplies()
  const [inCall, setInCall] = useState(false)
  const [callError, setCallError] = useState<string>()
  const speech = useSpeechStatus()
  const voiceReady = speech.data?.synthesis.model_ready
  const callReady = speech.data
    ? speech.data.recognition.model_ready && speech.data.synthesis.model_ready
    : true
  // On the phone the conversation needs the learner's own key: say so before they type.
  const llm = useLlmSettings({ enabled: phone })
  const missing = phone && llm.data ? missingSetup(llm.data) : undefined
  const stopRecording = useRef<(() => Promise<void>) | null>(null)
  // Until the status arrives, assume the voice works: if it does not, the server says so.
  const conversation = useConversation({
    speak: (voiceReplies || inCall) && voiceReady !== false,
    // Coming back starts a new conversation in the chat, with the microphone off.
    onLeave: () => {
      setInCall(false)
      void stopRecording.current?.()
    },
  })
  const recorder = useRecorder(conversation.sendAudio)
  const { stop } = recorder
  useEffect(() => {
    stopRecording.current = stop
  }, [stop])
  const end = useRef<HTMLDivElement>(null)
  const { turns, session, status } = conversation
  const lastReply = turns.at(-1)?.reply
  const busy = conversation.replying || conversation.speaking

  const toggleMic = async () => {
    setCallError(undefined)
    conversation.unlockAudio()
    if (recorder.state === 'recording') {
      await recorder.stop()
      conversation.commit()
      return
    }
    // Speaking over the tutor interrupts it, like in a real conversation.
    if (busy) conversation.interrupt()
    await recorder.start()
  }

  const startCall = async () => {
    // The click is the gesture browsers want before playing audio.
    conversation.unlockAudio()
    setCallError(undefined)
    if (recorder.state !== 'idle') await recorder.stop()
    if (phone) {
      // Android's question comes before the call, not over it.
      try {
        await askForMicrophone()
      } catch (failure) {
        setCallError(microphoneError(failure))
        return
      }
    }
    setInCall(true)
  }

  const { interrupt, replying, speaking } = conversation
  const endCall = useCallback(() => {
    if (replying || speaking) interrupt()
    setInCall(false)
  }, [interrupt, replying, speaking])

  // Follow the conversation as it grows, including while a reply streams in.
  useEffect(() => {
    end.current?.scrollIntoView({ block: 'end' })
  }, [turns.length, lastReply])

  return (
    <div className="flex min-h-[calc(100dvh-12rem)] flex-col gap-4">
      <header className="flex flex-wrap items-center gap-x-5 gap-y-3">
        <h1 className="text-4xl font-extrabold sm:text-6xl">Practice</h1>
        {session && (
          <div className="flex min-w-0 flex-wrap items-center gap-3">
            <LevelStamp level={session.level} />
            {/* On the phone, until a provider is chosen, the session names one that cannot work. */}
            {!missing && (
              <Badge variant="outline" className="max-w-full font-mono break-all whitespace-normal">
                {session.provider} · {session.model}
              </Badge>
            )}
          </div>
        )}
        <div className="ml-auto flex items-center gap-2">
          <Button
            size="sm"
            disabled={!session || status !== 'open' || !callReady || missing !== undefined}
            title={
              callReady ? 'Talk hands-free, like a phone call' : 'Set up voice in Settings first'
            }
            onClick={() => void startCall()}
          >
            <Phone /> Call
          </Button>
          {voiceReady === false ? (
            <Button size="sm" variant="ghost" asChild>
              <Link to="/settings">
                <VolumeOff /> Set up the tutor&apos;s voice
              </Link>
            </Button>
          ) : (
            <Button
              size="sm"
              variant="ghost"
              aria-pressed={voiceReplies}
              onClick={() => {
                setVoiceReplies(!voiceReplies)
              }}
            >
              {voiceReplies ? <Volume2 /> : <VolumeOff />} Voice {voiceReplies ? 'on' : 'off'}
            </Button>
          )}
        </div>
      </header>

      {missing && (
        <Alert>
          <KeyRound />
          <AlertDescription>
            <span>
              {missing === 'key' ? "Add your AI provider's key in" : "Choose your tutor's model in"}{' '}
              <Link to="/settings" hash="language-model" className="underline underline-offset-4">
                Settings
              </Link>{' '}
              to start practising.
            </span>
          </AlertDescription>
        </Alert>
      )}

      {status === 'closed' && (
        <Alert variant="destructive">
          <WifiOff />
          <AlertTitle>
            {conversation.timedOut ? 'The tutor did not answer' : 'Disconnected from the tutor'}
          </AlertTitle>
          <AlertDescription className="flex flex-col items-start gap-3">
            <span>
              {conversation.timedOut ? (
                <>
                  The conversation did not start within {String(SESSION_START_TIMEOUT_MS / 1000)}{' '}
                  seconds. Try again; if it keeps happening, restart the backend (
                  <code>just dev-api</code>).
                </>
              ) : (
                <>
                  Is the backend running? Start it with <code>just dev-api</code>.
                </>
              )}
              {inApp() && (
                <>
                  {' '}
                  On another computer? Set its address in{' '}
                  <Link to="/settings" className="underline underline-offset-4">
                    Settings → Backend
                  </Link>
                  .
                </>
              )}
            </span>
            <Button
              size="sm"
              variant="outline"
              onClick={() => {
                // The call ended with the connection: the new conversation starts in the chat.
                setInCall(false)
                conversation.reconnect()
              }}
            >
              <RotateCw /> Reconnect
            </Button>
          </AlertDescription>
        </Alert>
      )}
      {conversation.notice && (
        <Alert>
          <TriangleAlert className="text-warning" />
          <AlertDescription>{conversation.notice}</AlertDescription>
        </Alert>
      )}
      {conversation.error && (
        <Alert variant="destructive">
          <AlertTitle>{conversation.error}</AlertTitle>
        </Alert>
      )}

      {turns.length === 0 ? (
        <div className="relative isolate flex flex-1 flex-col items-center justify-center gap-5 overflow-hidden py-10 text-center">
          <span className="relative grid size-14 place-items-center">
            {/* The security-print rosette, centred on the icon, as on a passport's first page. */}
            <Guilloche className="absolute top-1/2 left-1/2 -z-10 size-72 -translate-1/2" />
            <span className="bg-primary text-primary-foreground grid size-14 place-items-center rounded-2xl shadow-md">
              <MessagesSquare className="size-7" aria-hidden="true" />
            </span>
          </span>
          <div className="flex max-w-md flex-col gap-1.5">
            <h2 className="text-xl font-semibold">Say anything, in English</h2>
            <p className="text-muted-foreground text-sm">
              Your tutor answers and keeps the conversation going. Mistakes are marked under your
              message, explained in the language you chose in{' '}
              <Link to="/settings" className="text-primary underline-offset-4 hover:underline">
                Settings
              </Link>
              .
            </p>
          </div>
          {callReady && (
            <Button
              size="lg"
              disabled={!session || missing !== undefined}
              onClick={() => void startCall()}
            >
              <Phone /> Start a call
            </Button>
          )}
          <div className="flex flex-wrap justify-center gap-2">
            {STARTERS.map((starter) => (
              <Button
                key={starter}
                variant="outline"
                size="sm"
                disabled={!session || missing !== undefined}
                onClick={() => {
                  conversation.say(starter)
                }}
              >
                {starter}
              </Button>
            ))}
          </div>
        </div>
      ) : (
        <ol
          aria-label="Conversation"
          aria-live="polite"
          className="@container/conversation flex flex-1 flex-col gap-6"
        >
          {turns.map((turn) => (
            <TurnView
              key={turn.id}
              turn={turn}
              speaking={conversation.speaking && turn.id === conversation.voiceTurn}
            />
          ))}
        </ol>
      )}
      <div ref={end} />

      <div className="to-background sticky bottom-[calc(3.95rem+max(0.5rem,env(safe-area-inset-bottom)))] -mx-4 flex flex-col gap-2 bg-linear-to-b from-transparent to-35% px-4 pt-6 pb-3 sm:-mx-6 sm:px-6 md:bottom-6 md:mx-0 md:bg-none md:px-0 md:pt-0 md:pb-0">
        {(callError ?? recorder.error) && (
          <Alert variant="destructive">
            <MicOff />
            <AlertTitle>{callError ?? recorder.error}</AlertTitle>
          </Alert>
        )}
        <Composer
          disabled={!session || status !== 'open' || missing !== undefined}
          offline={status === 'closed'}
          replying={busy}
          recorder={recorder.state}
          meter={recorder.meter}
          onSend={conversation.say}
          onStop={conversation.interrupt}
          onMic={() => void toggleMic()}
        />
      </div>

      {/* A call cannot go on without the connection: the page offers to reconnect instead. */}
      {inCall && status !== 'closed' && <CallView conversation={conversation} onEnd={endCall} />}
    </div>
  )
}
