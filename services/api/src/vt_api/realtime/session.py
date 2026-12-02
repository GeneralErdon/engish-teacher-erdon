"""One conversation over `/ws/session`: the learner's turns (typed, or spoken and transcribed),
the tutor's streamed replies, spoken sentence by sentence when the learner wants a voice, and
the corrections, which run alongside each reply.

A new message interrupts the reply in progress (barge-in), its voice included, but not the
correction of the previous message: that feedback is still useful. Everything stops when the
session closes.
"""

import asyncio
import logging
import time
from collections.abc import Awaitable, Callable
from contextlib import suppress
from dataclasses import dataclass
from datetime import datetime
from typing import Final, Literal, assert_never

from vt_api.domain.audio import duration_s, to_wav
from vt_api.domain.llm import ChatMessage, ProviderError
from vt_api.domain.notebook.session import SessionRecord
from vt_api.domain.speech import (
    EngineUnreachable,
    GpuProblem,
    Recognition,
    SessionSpeech,
    VoiceChoice,
)
from vt_api.ports.llm import ChatModel
from vt_api.realtime.sentences import SentenceSplitter, speakable
from vt_api.services.learner import LearnerService
from vt_api.services.llm import LlmService
from vt_api.services.notebook import NotebookService
from vt_api.services.speech import SpeechService
from vt_api.teacher.conversation import correction_messages, reply_messages
from vt_api.teacher.corrections import CorrectionParseError, parse_correction
from vt_contracts.audio import INPUT_SAMPLE_RATE_HZ, OUTPUT_SAMPLE_RATE_HZ, SAMPLE_WIDTH_BYTES
from vt_contracts.learner import LearnerProfile
from vt_contracts.speech import SpeechKind
from vt_contracts.ws import (
    AssistantAudioDone,
    AssistantAudioStarted,
    AssistantTextDelta,
    AssistantTextDone,
    ClientEvent,
    Correction,
    ErrorCode,
    ErrorEvent,
    InputCommit,
    InputInterrupt,
    InputText,
    ServerEvent,
    SessionEnd,
    SessionReady,
    SessionStart,
    SessionUpdate,
    TranscriptFinal,
    TurnMetrics,
)

logger = logging.getLogger(__name__)

type Send = Callable[[ServerEvent], Awaitable[None]]
type SendAudio = Callable[[bytes], Awaitable[None]]

HISTORY_LIMIT = 20
"""Messages sent to the model with each reply: enough context, bounded cost."""

MIN_SPEECH_S = 0.3
"""Shorter recordings are accidental clicks, not speech."""

MEMORY_TIMEOUT_S: Final = 5.0
"""How long a conversation's start waits for the learning folder's memory (a hung drive must
not hold up `session.ready`); past it, the tutor starts without."""

CLOSE_GRACE_S: Final = 10.0
"""When the conversation ends, corrections still running get this long to finish before its
note is written."""

_MISSING: dict[SpeechKind, str] = {
    "recognition": "speech recognition",
    "voice": "the tutor's voice",
}
_GPU_STOPPED = (
    "whisper.cpp (GPU) stopped answering: Speaches transcribes the rest of this conversation."
)


@dataclass(frozen=True, slots=True)
class _Started:
    model: ChatModel
    """The conversation's: it writes the replies."""
    corrections_model: ChatModel
    report_corrections: bool
    """Corrections run on another provider or model than the replies, so their failures are
    reported on their own (once): the replies' errors would not show them."""
    profile: LearnerProfile
    topic: str | None
    speech: SessionSpeech
    memory: str
    """What the learning folder remembers, read once: the tutor's prompt never changes."""
    record: SessionRecord
    """The conversation as it goes, for its note."""
    gate_providers: tuple[str, ...]
    """The providers the note-taker keeps off while this conversation is open: the
    conversation's and the corrections' (a local GPU serves both during a turn)."""


class ConversationSession:
    def __init__(
        self,
        *,
        send: Send,
        send_audio: SendAudio,
        llm: LlmService,
        learner: LearnerService,
        speech: SpeechService,
        notebook: NotebookService,
        clock: Callable[[], float] = time.perf_counter,
        now: Callable[[], datetime] = lambda: datetime.now().astimezone(),
    ) -> None:
        self._send = send
        self._send_audio = send_audio
        self._llm = llm
        self._learner = learner
        self._speech = speech
        self._notebook = notebook
        self._clock = clock
        self._now = now
        self._closing = False
        self._corrections: set[asyncio.Task[None]] = set()
        """The corrections in flight: the only work a closing conversation waits for."""
        self._started: _Started | None = None
        self._recognition: Recognition | None = None
        """The engine and model transcribing: the session's, until its fallback takes over."""
        self._speak = False
        self._history: list[ChatMessage] = []
        self._turns = 0
        self._reply: asyncio.Task[None] | None = None
        self._background: set[asyncio.Task[None]] = set()
        """Corrections and transcriptions: they outlive interruptions, not the session."""
        self._audio = bytearray()
        self._audio_cut = False
        self._corrections_reported = False

    async def handle(self, event: ClientEvent) -> bool:
        """Apply one client event. `False` once the session is over."""
        match event:
            case SessionStart():
                self._speak = event.speak
                await self._start(event.topic)
            case SessionUpdate():
                self._speak = event.speak
            case InputText():
                await self.learner_said(event.text, "text")
            case InputCommit():
                await self._commit_audio()
            case InputInterrupt():
                await self.interrupt()
            case SessionEnd():
                await self.close()
                return False
            case _:
                assert_never(event)
        return True

    async def _start(self, topic: str | None) -> None:
        models = await self._llm.session_models()
        profile = await self._learner.profile()
        speech = await self._speech.for_session()
        conversation = models.conversation_task
        if (earlier := self._started) is not None:
            # Started again: the same conversation, its note and its hold on the provider.
            memory, record, gate_providers = earlier.memory, earlier.record, earlier.gate_providers
        else:
            memory = await self._memory()
            record = SessionRecord(
                started=self._now(),
                level=profile.level,
                conversation_model=f"{conversation.provider_name} · {conversation.config.model}",
            )
            gate_providers = tuple(
                dict.fromkeys([conversation.provider_id, models.corrections_task.provider_id])
            )
            for provider in gate_providers:
                self._notebook.conversation_opened(provider)
        self._started = _Started(
            model=models.conversation,
            corrections_model=models.corrections,
            report_corrections=models.corrections_differs,
            profile=profile,
            topic=topic,
            speech=speech,
            memory=memory,
            record=record,
            gate_providers=gate_providers,
        )
        self._recognition = speech.recognition
        await self._send(
            SessionReady(
                level=profile.level,
                provider=conversation.provider_name,
                model=conversation.config.model,
            )
        )
        if speech.gpu_problem is not None:
            await self._error(
                "speech_engine_unavailable",
                _gpu_unavailable(speech.gpu_problem, speech.gpu_model_label),
            )
        for kind in speech.missing:
            await self._error(
                "speech_model_missing",
                f"The chosen model for {_MISSING[kind]} is not installed: the default is used "
                "meanwhile. Download it, or pick another, in Settings → Voice.",
            )

    async def _memory(self) -> str:
        try:
            async with asyncio.timeout(MEMORY_TIMEOUT_S):
                return await self._notebook.memory()
        except TimeoutError:
            logger.warning("The learning folder's memory took too long: the tutor starts without")
            return ""

    def audio(self, chunk: bytes) -> None:
        """Buffer microphone audio until `input.commit`, up to the longest turn; the rest is
        dropped and the turn is reported as cut."""
        limit_s = (
            self._started.speech.max_turn_s
            if self._started is not None
            else self._speech.default_max_turn_s
        )
        room = int(limit_s * INPUT_SAMPLE_RATE_HZ) * SAMPLE_WIDTH_BYTES - len(self._audio)
        if len(chunk) > room:
            # The limit in bytes is whole samples: trimming to it ends the turn on one.
            self._audio_cut = True
            chunk = chunk[: max(room, 0)]
        self._audio.extend(chunk)

    async def _commit_audio(self) -> None:
        pcm, cut = bytes(self._audio), self._audio_cut
        self._audio.clear()
        self._audio_cut = False
        if self._started is None:
            await self._not_started()
            return
        if duration_s(len(pcm)) < MIN_SPEECH_S:
            await self._error(
                "audio_too_short", "Too short: press the mic, speak, then press it again."
            )
        else:
            self._track(asyncio.create_task(self._run_voice(self._started, pcm, cut)))

    async def _run_voice(self, started: _Started, pcm: bytes, cut: bool) -> None:
        since = self._clock()
        try:
            text = await self._transcribe(started.speech, to_wav(pcm), duration_s(len(pcm)))
        except ProviderError as error:
            if not self._closing:
                await self._error("stt_failed", f"Speech recognition failed. {error.message}")
            return
        if not text:
            if not self._closing:
                await self._error(
                    "no_speech", "I did not catch that. Try again, closer to the mic."
                )
            return
        await self.learner_said(text, "voice", stt_ms=self._elapsed_ms(since), cut=cut)

    async def _transcribe(self, speech: SessionSpeech, wav: bytes, audio_s: float) -> str:
        """With the session's engine. The first turn to find the GPU server gone switches the
        rest of the conversation to the fallback, warns once, and is transcribed there itself.
        Raises `ProviderError`: a slow or failing server that still answers is `stt_failed`."""
        recognition = self._recognition or speech.recognition  # `_start` sets both
        fallback = speech.fallback
        try:
            return await self._speech.transcribe(wav, audio_s, recognition)
        except EngineUnreachable:
            if fallback is None:
                raise
        # No await between this check and the switch: of turns failing together, one warns.
        if self._recognition != fallback:
            self._recognition = fallback
            await self._error("speech_engine_unavailable", _GPU_STOPPED)
        return await self._speech.transcribe(wav, audio_s, fallback)

    async def _not_started(self) -> None:
        await self._send(
            ErrorEvent(code="not_started", message="Send session.start first.", retryable=False)
        )

    async def _error(self, code: ErrorCode, message: str) -> None:
        await self._send(ErrorEvent(code=code, message=message, retryable=True))

    def _closed_meanwhile(self) -> bool:
        """`close()` began during an await (a method, so the type checker reads it afresh)."""
        return self._closing

    def _track(self, task: asyncio.Task[None], *, correction: bool = False) -> None:
        self._background.add(task)
        task.add_done_callback(self._background.discard)
        task.add_done_callback(_retrieved)
        if correction:
            self._corrections.add(task)
            task.add_done_callback(self._corrections.discard)

    async def learner_said(
        self,
        text: str,
        source: Literal["text", "voice"],
        stt_ms: int | None = None,
        cut: bool = False,
    ) -> None:
        """Start a turn: interrupt the tutor, then reply and correct in parallel."""
        if self._closing:
            return  # the conversation is over: a late transcription starts nothing
        if self._started is None:
            await self._not_started()
            return
        await self.interrupt()
        self._turns += 1
        turn_id = f"t{self._turns}"
        started_at = self._clock()
        self._history.append(ChatMessage("user", text))
        self._started.record.learner(turn_id, text, source)
        await self._send(
            TranscriptFinal(turn_id=turn_id, text=text, source=source, stt_ms=stt_ms, cut=cut)
        )

        if self._closed_meanwhile():
            return  # it closed while this turn was being announced: no reply, no correction
        # Swapped, not awaited: a turn landing together with this one must not leave a reply
        # running that nothing would cancel.
        previous, self._reply = (
            self._reply,
            asyncio.create_task(self._run_reply(self._started, turn_id, started_at)),
        )
        if previous is not None:
            previous.cancel()
        self._track(
            asyncio.create_task(self._run_correction(self._started, turn_id, text, started_at)),
            correction=True,
        )

    async def interrupt(self) -> None:
        """Stop the reply in progress and its voice, if any; its partial text stays in the
        history."""
        if self._reply is not None:
            await _cancel(self._reply)
            self._reply = None

    async def close(self) -> None:
        """End the conversation: stop the reply and any transcription, give corrections in
        flight `CLOSE_GRACE_S` to finish, then save its note. Safe to call twice
        (`session.end`, then the socket). Even when cancelled (the api shutting down) it still
        saves the note, and the cancellation goes on afterwards."""
        if self._closing:
            return
        self._closing = True
        try:
            await self.interrupt()
            for task in list(self._background - self._corrections):
                task.cancel()  # transcriptions: whatever they hear now is dropped anyway
            if self._corrections:
                await asyncio.wait(list(self._corrections), timeout=CLOSE_GRACE_S)
        finally:
            if self._reply is not None:
                self._reply.cancel()
            for task in list(self._background):
                task.cancel()
            started = self._started
            if started is not None:
                try:
                    await _shielded(self._notebook.save_session(started.record))
                finally:
                    for provider in started.gate_providers:
                        self._notebook.conversation_closed(provider)

    def _elapsed_ms(self, since: float) -> int:
        return round((self._clock() - since) * 1000)

    async def _run_reply(self, started: _Started, turn_id: str, since: float) -> None:
        messages = reply_messages(
            self._history[-HISTORY_LIMIT:], started.profile, started.topic, started.memory
        )
        speaker = (
            _Speaker(
                self._speech,
                started.speech.voice,
                self._send,
                self._send_audio,
                turn_id,
                lambda: self._elapsed_ms(since),
            )
            if self._speak
            else None
        )
        parts: list[str] = []
        first_token_ms: int | None = None
        try:
            try:
                async for chunk in started.model.stream(messages):
                    if first_token_ms is None:
                        first_token_ms = self._elapsed_ms(since)
                    parts.append(chunk)
                    await self._send(AssistantTextDelta(turn_id=turn_id, text=chunk))
                    if speaker:
                        speaker.add(chunk)
            except ProviderError as error:
                await self._error("llm_failed", error.message)
                return
            except asyncio.CancelledError:
                self._remember_reply(started, turn_id, parts, interrupted=True)
                with suppress(Exception):  # the socket may already be gone
                    await self._send(
                        AssistantTextDone(turn_id=turn_id, text="".join(parts), interrupted=True)
                    )
                raise
            except Exception:
                # The socket went away mid-reply: what the tutor said so far is still the
                # conversation's.
                self._remember_reply(started, turn_id, parts, interrupted=True)
                raise
            reply_ms = self._elapsed_ms(since)
            self._remember_reply(started, turn_id, parts, interrupted=False)
            await self._send(AssistantTextDone(turn_id=turn_id, text="".join(parts)))
            first_audio_ms = await speaker.finish() if speaker else None
            await self._send(
                TurnMetrics(
                    turn_id=turn_id,
                    first_token_ms=first_token_ms,
                    reply_ms=reply_ms,
                    first_audio_ms=first_audio_ms,
                )
            )
        finally:
            if speaker:
                await speaker.stop()

    def _remember_reply(
        self, started: _Started, turn_id: str, parts: list[str], *, interrupted: bool
    ) -> None:
        if reply := "".join(parts):
            self._history.append(ChatMessage("assistant", reply))
            started.record.tutor(turn_id, reply, interrupted=interrupted)

    async def _run_correction(
        self, started: _Started, turn_id: str, text: str, since: float
    ) -> None:
        messages = correction_messages(text, started.profile, self._learner.native_language)
        try:
            raw = "".join([chunk async for chunk in started.corrections_model.stream(messages)])
            corrected, items = parse_correction(raw, text)
        except ProviderError as error:
            # The conversation goes on without feedback for this message.
            logger.warning("No correction for turn %s: %s", turn_id, error)
            await self._corrections_failed(started, error)
            return
        except CorrectionParseError as error:
            # The model's answer, not the settings: nothing for the learner to fix.
            logger.warning("No correction for turn %s: %s", turn_id, error)
            return
        started.record.correction(turn_id, corrected, items)
        await self._send(
            Correction(
                turn_id=turn_id,
                corrected=corrected,
                items=items,
                latency_ms=self._elapsed_ms(since),
            )
        )

    async def _corrections_failed(self, started: _Started, error: ProviderError) -> None:
        """Tell the learner once per conversation that corrections are off, and where to fix
        it, when they run on their own provider or model."""
        if not started.report_corrections or self._corrections_reported:
            return
        self._corrections_reported = True  # before sending: two failures at once report once
        await self._error(
            "corrections_failed",
            f"Corrections are unavailable: {error.message} Check the Corrections task in "
            "Settings → Language model.",
        )


class _Speaker:
    """Speaks one reply while it streams in: each complete sentence goes to text-to-speech, one
    at a time and in order, and its audio to the client as soon as it is produced."""

    def __init__(
        self,
        speech: SpeechService,
        voice: VoiceChoice,
        send: Send,
        send_audio: SendAudio,
        turn_id: str,
        elapsed_ms: Callable[[], int],
    ) -> None:
        self._speech = speech
        self._voice = voice
        self._send = send
        self._send_audio = send_audio
        self._turn_id = turn_id
        self._elapsed_ms = elapsed_ms
        self._sentences = SentenceSplitter()
        self._queue: asyncio.Queue[str | None] = asyncio.Queue()
        self._first_audio_ms: int | None = None
        self._task = asyncio.create_task(self._run())

    def add(self, text: str) -> None:
        for sentence in self._sentences.feed(text):
            self._queue.put_nowait(sentence)

    async def finish(self) -> int | None:
        """Speak the rest of the reply; return when the tutor's first audio was sent."""
        for sentence in self._sentences.flush():
            self._queue.put_nowait(sentence)
        self._queue.put_nowait(None)
        await asyncio.wait([self._task])
        return self._first_audio_ms

    async def stop(self) -> None:
        """Stop speaking (a no-op once finished)."""
        await _cancel(self._task)

    async def _run(self) -> None:
        try:
            while (sentence := await self._queue.get()) is not None:
                if text := speakable(sentence):
                    async for pcm in self._speech.synthesize(text, self._voice):
                        await self._audio(pcm)
        except ProviderError as error:
            # The reply goes on as text only.
            await self._send(
                ErrorEvent(
                    code="tts_failed",
                    message=f"The tutor's voice failed. {error.message}",
                    retryable=True,
                )
            )
        except asyncio.CancelledError:
            if self._first_audio_ms is not None:
                with suppress(Exception):  # the socket may already be gone
                    await self._send(AssistantAudioDone(turn_id=self._turn_id, interrupted=True))
            raise
        if self._first_audio_ms is not None:
            await self._send(AssistantAudioDone(turn_id=self._turn_id))

    async def _audio(self, pcm: bytes) -> None:
        if self._first_audio_ms is None:
            self._first_audio_ms = self._elapsed_ms()
            await self._send(
                AssistantAudioStarted(turn_id=self._turn_id, sample_rate=OUTPUT_SAMPLE_RATE_HZ)
            )
        await self._send_audio(pcm)


def _gpu_unavailable(problem: GpuProblem, model_label: str | None) -> str:
    """Why whisper.cpp (GPU), the chosen engine, does not transcribe the conversation that
    starts, and what to do. Only it can be unavailable: Speaches is what stands in for it."""
    match problem:
        case "stopped":
            return (
                "whisper.cpp (GPU) is not running: Speaches transcribes this conversation. Start "
                "it with `just voice gpu`, or choose Speaches in Settings → Voice."
            )
        case "no_models_dir":
            return (
                "whisper.cpp (GPU) needs VT_SPEECH_MODELS_DIR, the models folder it shares with "
                "the api: Speaches transcribes this conversation (see docs/configuration.md)."
            )
        case "no_model":
            return (
                "No whisper.cpp (GPU) model is downloaded: Speaches transcribes this "
                "conversation. Download one in Settings → Voice, or run `just voice gpu`."
            )
        case "load_failed":
            return (
                f"whisper.cpp (GPU) could not load {model_label}, perhaps for lack of GPU "
                "memory: Speaches transcribes this conversation. Choose a smaller GPU model in "
                "Settings → Voice."
            )
        case _:
            assert_never(problem)


async def _cancel(task: asyncio.Task[None]) -> None:
    task.cancel()
    # `wait` does not re-raise the task's CancelledError into the caller.
    await asyncio.wait([task])


_SAVING: set[asyncio.Task[None]] = set()
"""Notes being written after their conversation was cancelled: kept so they are not collected."""


async def _shielded(save: Awaitable[None]) -> None:
    """`save` runs to the end even if the caller is cancelled meanwhile."""
    task = asyncio.ensure_future(save)
    _SAVING.add(task)
    task.add_done_callback(_SAVING.discard)
    await asyncio.shield(task)


def _retrieved(task: asyncio.Task[None]) -> None:
    """A background task that failed after the socket went away has no one to tell: note it
    quietly instead of asyncio's "exception was never retrieved"."""
    if not task.cancelled() and (error := task.exception()) is not None:
        logger.debug("A background task ended with %r", error)
