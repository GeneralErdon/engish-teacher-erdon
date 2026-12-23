import { vi, type Mock } from 'vitest'

import type { Schemas } from '@/lib/api/client'

type Settings = Schemas['LlmSettingsView']
type Provider = Schemas['RegisteredProviderView']
type Kind = Schemas['ProviderKind']
type Task = Schemas['LlmTask']
type TaskView = Schemas['TaskView']
type Issue = Schemas['ValidationIssue']
type Notebook = Schemas['NotebookView']
type EntryKind = Schemas['EntryKind']
type Protection = Schemas['Protection']
type LibraryFile = Schemas['LibraryFile']
type SearchSnippet = Schemas['SearchSnippet']

/** Every preset, in display order, as `GET /v1/llm/presets` lists them. */
export const PRESETS: Schemas['ProviderInfo'][] = [
  {
    kind: 'ollama',
    label: 'Ollama',
    description: 'Open models running on this computer with Ollama. Free and private.',
    protocol: 'ollama',
    default_base_url: 'http://localhost:11434',
    base_url_hint: 'From the Docker api, use http://host.docker.internal:11434',
    api_key: 'optional',
    api_key_url: null,
    suggested_model: '',
  },
  {
    kind: 'ollama_cloud',
    label: 'Ollama Cloud',
    description: 'Large open models hosted by Ollama. Free tier with usage limits.',
    protocol: 'ollama',
    default_base_url: 'https://ollama.com',
    base_url_hint: 'https://ollama.com',
    api_key: 'required',
    api_key_url: 'https://ollama.com/settings/keys',
    suggested_model: '',
  },
  {
    kind: 'openai',
    label: 'OpenAI',
    description: 'GPT models through the OpenAI API. Paid per token.',
    protocol: 'openai',
    default_base_url: 'https://api.openai.com/v1',
    base_url_hint: 'Ends in /v1',
    api_key: 'required',
    api_key_url: 'https://platform.openai.com/api-keys',
    suggested_model: '',
  },
  {
    kind: 'anthropic',
    label: 'Anthropic',
    description: 'Claude models through the Anthropic API. Paid per token.',
    protocol: 'anthropic',
    default_base_url: 'https://api.anthropic.com',
    base_url_hint: 'Without /v1',
    api_key: 'required',
    api_key_url: 'https://platform.claude.com/settings/keys',
    suggested_model: 'claude-opus-5-5',
  },
  {
    kind: 'gemini',
    label: 'Google Gemini',
    description: 'Gemini models through Google AI Studio. Free tier with usage limits.',
    protocol: 'openai',
    default_base_url: 'https://generativelanguage.googleapis.com/v1beta/openai',
    base_url_hint: "Gemini's OpenAI-compatible endpoint",
    api_key: 'required',
    api_key_url: 'https://aistudio.google.com/apikey',
    suggested_model: 'gemini-3.8-flash',
  },
  {
    kind: 'openai_compatible',
    label: 'OpenAI-compatible',
    description:
      'Any server that speaks the OpenAI Chat Completions API: llama.cpp, LM Studio, vLLM, OpenRouter, Groq...',
    protocol: 'openai',
    default_base_url: '',
    base_url_hint: 'Usually ends in /v1, e.g. http://localhost:1234/v1 for LM Studio',
    api_key: 'optional',
    api_key_url: null,
    suggested_model: '',
  },
  {
    kind: 'anthropic_compatible',
    label: 'Anthropic-compatible',
    description: 'Any server that speaks the Anthropic Messages API.',
    protocol: 'anthropic',
    default_base_url: '',
    base_url_hint: 'The base URL the provider gives for Anthropic clients, without /v1',
    api_key: 'optional',
    api_key_url: null,
    suggested_model: '',
  },
]

const TASKS: readonly Task[] = ['conversation', 'corrections', 'notes', 'material']
const TASK_LABELS: Record<Task, string> = {
  conversation: 'Conversation',
  corrections: 'Corrections',
  notes: 'Notes',
  material: 'Material',
}

/** The api's exact refusal to edit or delete the environment's provider. */
export const READ_ONLY_MESSAGE =
  "The environment's provider comes from the VT_LLM_* variables and cannot be changed here."
/** What a provider that needs a key answers without one (as `provider_errors.from_status`). */
export const REJECTED_KEY = 'The provider rejected the API key (HTTP 401).'
/** Shorter keys get no hint, as in the api. */
const KEY_HINT_MIN_LENGTH = 12

/** The `VT_LLM_*` provider: built in, read-only, without a key in the Compose defaults. */
export const ENVIRONMENT_PROVIDER: Provider = {
  id: 'environment',
  name: 'OpenAI-compatible (environment)',
  kind: 'openai_compatible',
  base_url: 'http://llm:8080/v1',
  api_key_set: false,
  api_key_hint: null,
  from_environment: true,
}

const followsConversation = (task: Task): TaskView => ({
  task,
  provider_id: null,
  model: null,
  same_as_conversation: true,
})

const assigned = (task: Task, providerId: string, model: string): TaskView => ({
  task,
  provider_id: providerId,
  model,
  same_as_conversation: false,
})

/** Nothing saved yet: the environment's provider runs the conversation, the other tasks follow it. */
export const ENVIRONMENT: Settings = {
  source: 'environment',
  providers: [ENVIRONMENT_PROVIDER],
  tasks: [
    assigned('conversation', 'environment', 'gemma-3-4b-it-q4'),
    followsConversation('corrections'),
    followsConversation('notes'),
    followsConversation('material'),
  ],
}

/** A registered hosted provider with a saved key. */
export const ANTHROPIC_AT_WORK: Provider = {
  id: 'anthropic-work',
  name: 'Anthropic at work',
  kind: 'anthropic',
  base_url: 'https://api.anthropic.com',
  api_key_set: true,
  api_key_hint: '…a1b2',
  from_environment: false,
}

/** A registered local server, without a key. */
export const LLAMA_AT_HOME: Provider = {
  id: 'llama-home',
  name: 'llama.cpp at home',
  kind: 'openai_compatible',
  base_url: 'http://localhost:8080/v1',
  api_key_set: false,
  api_key_hint: null,
  from_environment: false,
}

type Assignment = readonly [providerId: string, model: string]

/**
 * Settings saved from the UI: the environment's provider first, then `providers` in creation
 * order. Every task but the conversation follows it unless given its own assignment.
 */
export function savedSettings(
  providers: Provider[],
  tasks: { conversation: Assignment } & Partial<Record<Exclude<Task, 'conversation'>, Assignment>>,
): Settings {
  return {
    source: 'saved',
    providers: [ENVIRONMENT_PROVIDER, ...providers].map((provider) => ({ ...provider })),
    tasks: TASKS.map((task) => {
      const assignment = task === 'conversation' ? tasks.conversation : tasks[task]
      return assignment ? assigned(task, ...assignment) : followsConversation(task)
    }),
  }
}

/** What a server lists when `SERVER_MODELS` does not name it. */
export const MODELS = ['gemma4:31b', 'gpt-oss:120b', 'qwen3:8b']

/** What each server lists, by base URL. */
export const SERVER_MODELS: Record<string, string[]> = {
  'http://llm:8080/v1': ['gemma-3-4b-it-q4', 'qwen3:8b'],
  'https://api.anthropic.com': ['claude-haiku-4-5', 'claude-opus-5-5', 'claude-sonnet-4-5'],
}

/** The answer to every connection test the fake runs. */
export const TEST_REPLY: Schemas['ConnectionTestResult'] = {
  ok: true,
  latency_ms: 842,
  reply: 'Hello! Ready to practise?',
  error: null,
}

// ------------------------------------------------------------ the all-in-one app (local mode)

type SetupItem = Schemas['SetupItem']
type SetupState = Schemas['SetupState']

/** A chat tier "This computer" serves, as `GET /v1/llm/local-models` lists it before a download. */
const localChat = (
  tier: Schemas['LocalTier'],
  alias: string,
  label: string,
  approxMb: number,
): Schemas['LocalChatModel'] => ({
  key: `chat-${tier}`,
  tier,
  alias,
  label,
  approx_mb: approxMb,
  state: 'available',
  done_bytes: null,
  total_bytes: null,
  in_use_by: [],
})

/** The chat tiers (`vt_api.domain.local_models.LOCAL_CHAT`), none installed. */
export const LOCAL_CHAT: Schemas['LocalChatModel'][] = [
  localChat('small', 'gemma-3-1b-it', 'Gemma 3 1B (small)', 769),
  localChat('medium', 'gemma-3-4b-it', 'Gemma 3 4B (medium)', 2374),
  localChat('large', 'gemma-3-12b-it', 'Gemma 3 12B (large)', 6962),
]

/** A model the first run still needs, as `GET /v1/setup` lists it (`SetupService._view`). */
const setupItem = (key: string, label: string, approxMb: number): SetupItem => ({
  key,
  label,
  approx_mb: approxMb,
  state: 'needed',
  done_bytes: 0,
  total_bytes: null,
  error: null,
})

/** whisper.cpp's default recognition model, the first the queue downloads. */
export const RECOGNITION_ITEM = setupItem(
  'whispercpp-small-en-q8',
  'Whisper small (English, 8-bit)',
  264,
)

/** Kokoro on llama.cpp (`LOCAL_VOICE`): the tutor's voice. */
export const VOICE_ITEM = setupItem('kokoro', 'Kokoro', 258)

/** The first-run item of a chat tier, as the queue lists it once a local choice started it. */
export function chatItem(tier: Schemas['LocalTier']): SetupItem {
  const model = LOCAL_CHAT.find((candidate) => candidate.tier === tier) as Schemas['LocalChatModel']
  return setupItem(model.key, model.label, model.approx_mb)
}

/** Everything is there: the app opens as usual. */
export const SETUP_READY: SetupState = {
  voice_ready: true,
  chat_ready: true,
  ready: true,
  running: false,
  items: [],
}

/**
 * A fresh install: no voice and no chat model. Before a start, the api lists only the voice it
 * misses; the chat tier joins the queue when the learner picks "On this computer".
 */
export const FIRST_RUN: SetupState = {
  voice_ready: false,
  chat_ready: false,
  ready: false,
  running: false,
  items: [RECOGNITION_ITEM, VOICE_ITEM],
}

/** An integrated GPU (Lunar Lake), as the api's probe reports it, in MiB. */
export const LUNAR_LAKE: Schemas['GpuInfo'] = {
  name: 'Intel(R) Graphics (LNL)',
  total_mb: 18432,
  free_mb: 10240,
  integrated: true,
}

/** `GET /v1/system`: a laptop fit for the medium tier. Memory and disk in MiB. */
export const SYSTEM: Schemas['SystemReport'] = {
  gpus: [LUNAR_LAKE],
  ram_total_mb: 32768,
  ram_available_mb: 21504,
  disk_free_mb: 122880,
  recommendation: { choice: 'local', tier: 'medium' },
  engines: [
    { engine: 'recognition', state: 'running', message: null },
    { engine: 'router', state: 'running', message: null },
  ],
}

const LOCAL_TIERS: readonly Schemas['LocalTier'][] = ['small', 'medium', 'large']

const STT_DEFAULT = 'Systran/faster-distil-whisper-small.en'
const STT_GPU_DEFAULT = 'ggerganov/whisper.cpp/ggml-small.en-q8_0.bin'
const TTS_DEFAULT = 'speaches-ai/Kokoro-82M-v1.0-ONNX'

const entry = (
  fields: Pick<Schemas['SpeechModel'], 'key' | 'kind' | 'model_id' | 'label' | 'approx_mb'> &
    Partial<Schemas['SpeechModel']>,
): Schemas['SpeechModel'] => ({
  engine: 'openai',
  hint: 'A good balance.',
  english_only: true,
  state: 'available',
  download: null,
  default: false,
  selected: false,
  from_configuration: false,
  ms_per_audio_s: null,
  ...fields,
})

/** The catalogue as a fresh install sees it: the defaults installed and in use. */
export const SPEECH_MODELS: Schemas['SpeechModels'] = {
  mode: 'services',
  recognition_manageable: true,
  voice_manageable: true,
  engines: [
    { engine: 'openai', running: true, manageable: true },
    { engine: 'whispercpp', running: false, manageable: true },
  ],
  last_error: null,
  models: [
    entry({
      key: 'whisper-small-en',
      kind: 'recognition',
      model_id: STT_DEFAULT,
      label: 'Whisper small (English)',
      approx_mb: 250,
      state: 'installed',
      default: true,
      selected: true,
    }),
    entry({
      key: 'whisper-base',
      kind: 'recognition',
      model_id: 'Systran/faster-whisper-base',
      label: 'Whisper base',
      approx_mb: 145,
      english_only: false,
      state: 'installed',
    }),
    entry({
      key: 'whisper-tiny-en',
      kind: 'recognition',
      model_id: 'Systran/faster-whisper-tiny.en',
      label: 'Whisper tiny (English)',
      approx_mb: 75,
    }),
    entry({
      key: 'ggml-small-en-q8',
      kind: 'recognition',
      engine: 'whispercpp',
      model_id: STT_GPU_DEFAULT,
      label: 'whisper.cpp small (English, q8)',
      approx_mb: 250,
      state: 'installed',
      default: true,
      selected: true,
    }),
    entry({
      key: 'ggml-base-en-q5',
      kind: 'recognition',
      engine: 'whispercpp',
      model_id: 'ggerganov/whisper.cpp/ggml-base.en-q5_1.bin',
      label: 'whisper.cpp base (English, q5)',
      approx_mb: 60,
      state: 'installed',
    }),
    entry({
      key: 'kokoro',
      kind: 'voice',
      model_id: TTS_DEFAULT,
      label: 'Kokoro',
      approx_mb: 330,
      state: 'installed',
      default: true,
      selected: true,
    }),
    entry({
      key: 'piper-lessac',
      kind: 'voice',
      model_id: 'speaches-ai/piper-en_US-lessac-medium',
      label: 'Piper Lessac',
      approx_mb: 60,
    }),
  ],
}

export const VOICES: Schemas['Voice'][] = [
  { id: 'af_heart', name: 'Heart', accent: 'american', gender: 'female' },
  { id: 'am_michael', name: 'Michael', accent: 'american', gender: 'male' },
  { id: 'bf_emma', name: 'Emma', accent: 'british', gender: 'female' },
  { id: 'bm_george', name: 'George', accent: 'british', gender: 'male' },
]

/** whisper.cpp's model in local mode until another is chosen (`DEFAULT_GPU_MODEL`). */
const LOCAL_STT_DEFAULT = 'ggerganov/whisper.cpp/ggml-small.en-q8_0.bin'
/** Kokoro on the local llama.cpp router (`LOCAL_VOICE`): one entry of two GGUF files. */
const LOCAL_TTS = 'ggml-org/Kokoro-82M-GGUF'

/** A whisper.cpp model as local mode lists it (`catalog(..., local=True)`, its local hints). */
const localRecognition = (
  key: string,
  file: string,
  label: string,
  hint: string,
  approxMb: number,
  englishOnly = true,
): Schemas['SpeechModel'] =>
  entry({
    key,
    kind: 'recognition',
    engine: 'whispercpp',
    model_id: `ggerganov/whisper.cpp/${file}`,
    label,
    hint,
    approx_mb: approxMb,
    english_only: englishOnly,
  })

/**
 * `GET /v1/speech/models` in local mode (the all-in-one app, `SpeechService._local_models`):
 * whisper.cpp is the only recognition engine, and the voice is Kokoro on the router. A fresh
 * install after its first run: the defaults installed and in use.
 */
export const LOCAL_SPEECH_MODELS: Schemas['SpeechModels'] = {
  mode: 'local',
  recognition_manageable: true,
  voice_manageable: true,
  engines: [{ engine: 'whispercpp', running: true, manageable: true }],
  last_error: null,
  models: [
    localRecognition(
      'whispercpp-base-en',
      'ggml-base.en.bin',
      'Whisper base (English)',
      'Fastest, least accurate',
      148,
    ),
    {
      ...localRecognition(
        'whispercpp-small-en-q8',
        'ggml-small.en-q8_0.bin',
        'Whisper small (English, 8-bit)',
        'Fast and accurate',
        264,
      ),
      state: 'installed',
      default: true,
      selected: true,
    },
    localRecognition(
      'whispercpp-medium-en-q5',
      'ggml-medium.en-q5_0.bin',
      'Whisper medium (English, 5-bit)',
      'More accurate',
      539,
    ),
    localRecognition(
      'whispercpp-large-v3-turbo-q5',
      'ggml-large-v3-turbo-q5_0.bin',
      'Whisper large v3 turbo (5-bit)',
      'The accurate choice (multilingual)',
      574,
      false,
    ),
    localRecognition(
      'whispercpp-large-v3-turbo-q8',
      'ggml-large-v3-turbo-q8_0.bin',
      'Whisper large v3 turbo (8-bit)',
      'Most accurate; needs more memory (multilingual)',
      874,
      false,
    ),
    localRecognition(
      'whispercpp-large-v3-turbo',
      'ggml-large-v3-turbo.bin',
      'Whisper large v3 turbo (full)',
      'Full precision; needs the most memory (multilingual)',
      1625,
      false,
    ),
    localRecognition(
      'whispercpp-base-en-q8',
      'ggml-base.en-q8_0.bin',
      'Whisper base (English, q8)',
      'Lightest, for slow computers',
      78,
    ),
    entry({
      key: 'kokoro',
      kind: 'voice',
      model_id: LOCAL_TTS,
      label: 'Kokoro',
      hint: "The tutor's voice, on this computer",
      approx_mb: 258,
      state: 'installed',
      default: true,
      selected: true,
    }),
  ],
}

/** `GET /v1/speech/settings` in local mode before anything is saved (the local defaults). */
export const LOCAL_SPEECH_SETTINGS: Schemas['SpeechSettingsView'] = {
  stt_model: STT_DEFAULT,
  stt_engine: 'whispercpp',
  stt_gpu_model: LOCAL_STT_DEFAULT,
  tts_model: LOCAL_TTS,
  tts_voice: 'af_heart',
  tts_speed: 0.95,
  max_turn_s: 120,
  source: 'environment',
  missing: [],
  pending: [],
}

/**
 * `GET /v1/speech/voices?model=ggml-org/Kokoro-82M-GGUF` in local mode: Kokoro's English voices,
 * as the router's `/props` lists them (`LlamaRouter.voices`). Their name is their id.
 */
export const KOKORO_VOICES: Schemas['Voice'][] = [
  { id: 'af_bella', name: 'af_bella', accent: 'american', gender: 'female' },
  { id: 'af_heart', name: 'af_heart', accent: 'american', gender: 'female' },
  { id: 'am_michael', name: 'am_michael', accent: 'american', gender: 'male' },
  { id: 'bf_emma', name: 'bf_emma', accent: 'british', gender: 'female' },
  { id: 'bm_george', name: 'bm_george', accent: 'british', gender: 'male' },
]

// ------------------------------------------------------------ the phone app (device mode)

/** The phone's recognizer, inside the api (`vt_device_speech::hearing::RECOGNIZER_ID`). */
export const DEVICE_RECOGNIZER = 'device/moonshine-base'
/** The phone's voice, inside the api (`vt_device_speech::voice::KOKORO_ID`). */
export const DEVICE_VOICE = 'device/kokoro'

/**
 * `GET /v1/speech/models` on the phone (`SpeechMode::Device`): its two models, which come with the
 * app, installed and in use; no engines, nothing to download or remove.
 */
export const DEVICE_SPEECH_MODELS: Schemas['SpeechModels'] = {
  mode: 'device',
  recognition_manageable: false,
  voice_manageable: false,
  engines: [],
  last_error: null,
  models: [
    entry({
      key: 'moonshine-base',
      kind: 'recognition',
      model_id: DEVICE_RECOGNIZER,
      label: 'Moonshine base (English)',
      hint: 'Your voice never leaves this phone',
      approx_mb: 63,
      state: 'installed',
      default: true,
      selected: true,
    }),
    entry({
      key: 'kokoro',
      kind: 'voice',
      model_id: DEVICE_VOICE,
      label: 'Kokoro',
      hint: 'Natural; American and British voices, on this phone',
      approx_mb: 86,
      state: 'installed',
      default: true,
      selected: true,
    }),
  ],
}

/** `GET /v1/speech/settings` on the phone before anything is saved. */
export const DEVICE_SPEECH_SETTINGS: Schemas['SpeechSettingsView'] = {
  stt_model: DEVICE_RECOGNIZER,
  stt_engine: 'openai',
  stt_gpu_model: STT_GPU_DEFAULT,
  tts_model: DEVICE_VOICE,
  tts_voice: 'af_heart',
  tts_speed: 0.95,
  max_turn_s: 120,
  source: 'environment',
  missing: [],
  pending: [],
}

/** `GET /v1/speech/status` on the phone: both ready, at no address (they run inside the api). */
export const DEVICE_SPEECH_STATUS: Schemas['SpeechStatus'] = {
  recognition: {
    base_url: '',
    model: DEVICE_RECOGNIZER,
    reachable: true,
    model_ready: true,
    detail: null,
  },
  recognition_engine: 'openai',
  synthesis: {
    base_url: '',
    model: DEVICE_VOICE,
    reachable: true,
    model_ready: true,
    detail: null,
  },
}

/** `POST /v1/speech/check`: what the phone's speed check measured. */
export const SPEECH_CHECK: Schemas['SpeechCheck'] = {
  voice_load_ms: 1840,
  first_audio_ms: 730,
  voice_real_time_factor: 0.42,
  recognition_load_ms: 960,
  recognition_ms: 1270,
  clip_s: 5.2,
  heard: 'The quick brown fox jumps over the lazy dog.',
  resident_mb: 412,
}

/** The api's speech on the phone: `api` with the phone's models, settings, status and voices. */
export function onDeviceSpeech(api: FakeApi): FakeApi {
  api.speechModels = structuredClone(DEVICE_SPEECH_MODELS)
  api.speechSettings = structuredClone(DEVICE_SPEECH_SETTINGS)
  api.speech = structuredClone(DEVICE_SPEECH_STATUS)
  api.voices = structuredClone(VOICES)
  return api
}

/** `VT_NOTES_DIR` in the Compose defaults: the learning folder until another one is saved. */
export const NOTES_DIR = '/data/notes'

/** The home of the user the api runs as: where `~` in a saved folder points. */
export const API_HOME = '/home/learner'

/** A fresh install: the environment's folder, nothing waiting, nothing failed. */
export const NOTEBOOK: Notebook = {
  folder: NOTES_DIR,
  folder_source: 'environment',
  auto_material: false,
  pending_notes: 0,
  pending_requests: 0,
  failed_requests: [],
  last_error: null,
  state_rebuilt: false,
}

/** The api's 422 for a folder it cannot create or write (`LocalFolderStore.ensure`). */
export const unusableFolder = (reason = 'Permission denied') =>
  `The learning folder could not be used: ${reason}.`

// ------------------------------------------------------------ the folder browser

/** The api's working folder (the image's `WORKDIR`): where a relative folder to list starts. */
export const API_WORKDIR = '/app'

/**
 * Folders on the computer that runs the api, as `GET /v1/notebook/folders` browses them:
 * absolute, and the folders holding them exist too (`/`, `/home`, …). Dot-folders are there, but
 * never listed.
 */
export const COMPUTER_FOLDERS: readonly string[] = [
  API_WORKDIR,
  `${NOTES_DIR}/.tutor`,
  `${NOTES_DIR}/exercises`,
  `${NOTES_DIR}/guides`,
  `${NOTES_DIR}/sessions`,
  `${API_HOME}/.cache`,
  `${API_HOME}/Documents`,
  `${API_HOME}/english`,
  `${API_HOME}/notes/Spanish`,
]

/** The api's 422 for a folder the browser cannot list (`FolderNotListableError`). */
export const notListable = (path: string, reason = 'Permission denied') =>
  `${path} is not a folder that can be read (${reason.replace(/[. ]+$/, '')}).`

/** How many folders one listing holds at most (`LISTED_MAX`). */
const FOLDERS_LISTED_MAX = 500

// ------------------------------------------------------------ library

/** Why the note-taker's fixed places cannot be renamed or deleted (`domain.library.paths`). */
export const PROTECTED_REASON = 'The note-taker keeps this here.'
/** The api's 422 for a rename that would move an entry to another folder (`services.library`). */
export const SAME_FOLDER = 'Rename keeps an entry in its folder.'
/** Characters a name given now may have: new notes and folders, renames (`NAME_MAX`). */
export const NAME_MAX = 120
/** The folder deleted entries go to, inside the learning folder (`TRASH_DIR`). */
export const TRASH = '.trash'

const LIBRARY_PATH_MAX = 1024
/** Characters a note written through the library may hold (`FILE_TEXT_MAX`). */
const FILE_TEXT_MAX = 1_000_000

/** When every note and folder of the fake's learning folder last changed, as the api sends it. */
export const LIBRARY_MODIFIED = '2026-12-02T15:32:00Z'
/** The same instant in nanoseconds: where every note's version starts from. */
const LIBRARY_MTIME_NS = 1764689520000000000n

/**
 * A learning folder as the `/v1/library` routes read it: its folders, and its notes' text by
 * path. Paths are relative and POSIX (`guides/grammar/past-simple.md`).
 */
export interface LibraryFolder {
  folders: string[]
  notes: Record<string, string>
}

/** A learning folder as the api reads it once it is in use: its notes and the panel's figures. */
export interface LearningFolder {
  library: LibraryFolder
  dashboard: Schemas['Dashboard']
}

const sessionNote = (started: string, ended: string, title: string, said: string) =>
  [
    '---',
    'type: session',
    `title: ${title}`,
    `started: '${started}'`,
    `ended: '${ended}'`,
    'level: B1',
    'notes: done',
    '---',
    '',
    '## Conversation',
    '',
    `**You:** ${said}`,
    '',
  ].join('\n')

/** A note named with spaces, an accent, a capital, `#`, `%` and `?` (Review Focus 3). */
export const ODD_NOTE = 'guides/Guía #2 100%?.md'
/** `ODD_NOTE` as its `#/library/…` URL: every segment `encodeURIComponent`'d. */
export const ODD_NOTE_URL = '/library/guides/Gu%C3%ADa%20%232%20100%25%3F.md'

/**
 * A learning folder after a few weeks: the note-taker's places (sessions, exercises, guides in a
 * category, `progress.md`), the learner's own folder and notes, and `ODD_NOTE`.
 *
 * Listed in no particular order, notes before the folders that hold them: the api walks the
 * folder, so the UI sorts. Shown sorted, folders first, sessions newest first:
 *
 *     exercises/        past-simple-irregular.md
 *     guides/           grammar/ (past-simple.md), Guía #2 100%?.md
 *     sessions/         2026-12-02-1532.md, 2026-12-01-1810.md, 2026-11-30-0900.md
 *     Travel/           Airport phrases.md
 *     progress.md
 *     Weekly plan.md
 */
export const LIBRARY: LibraryFolder = {
  notes: {
    'sessions/2026-11-30-0900.md': sessionNote(
      '2026-11-30T09:00:00+01:00',
      '2026-11-30T09:12:00+01:00',
      'At the doctor',
      'I have pain in my back since two days.',
    ),
    'Weekly plan.md': '# Weekly plan\n\n- Monday: phrasal verbs\n- Friday: a call with the tutor\n',
    'sessions/2026-12-02-1532.md': sessionNote(
      '2026-12-02T15:32:00+01:00',
      '2026-12-02T15:47:00+01:00',
      'A job interview',
      'Yesterday I goed to an interview.',
    ),
    [ODD_NOTE]: '# Guía número 2\n\nI am 100% sure: the past simple of "go" is "went".\n',
    'progress.md': '# Progress\n\n## Goals\n\n- Order food at a restaurant\n- Talk about my work\n',
    'exercises/past-simple-irregular.md':
      '# Past simple: irregular verbs\n\n## Set 1\n\n1. Yesterday I ____ (go) to the cinema.\n',
    'sessions/2026-12-01-1810.md': sessionNote(
      '2026-12-01T18:10:00+01:00',
      '2026-12-01T18:31:00+01:00',
      'Weekend plans',
      'On Saturday I will go to the beach with my friends.',
    ),
    'guides/grammar/past-simple.md':
      '# The past simple\n\nUse it for finished actions: "I went to the cinema yesterday."\n',
    'Travel/Airport phrases.md': '# Airport phrases\n\nWhere is the gate for the flight to Lima?\n',
  },
  folders: ['sessions', 'Travel', 'guides/grammar', 'guides', 'exercises'],
}

/**
 * The progress panel's figures for `LIBRARY` on Wednesday 2 December 2026, as
 * `GET /v1/library/dashboard` sends them: three sessions since Monday, 12 + 21 + 15 minutes.
 */
export const DASHBOARD: Schemas['Dashboard'] = {
  streak_days: 3,
  practised_today: true,
  week_sessions: 3,
  week_minutes: 48,
  exercises: { judged: 4, right: 3, to_do: 2 },
  goals: [
    { id: null, title: 'Order food at a restaurant' },
    { id: null, title: 'Talk about my work' },
  ],
  goals_error: null,
  mistakes: [
    {
      key: 'past-simple-irregular',
      label: 'Past simple: irregular verbs',
      sessions: 3,
      exercises_path: 'exercises/past-simple-irregular.md',
    },
  ],
  recent: [
    {
      path: 'sessions/2026-12-02-1532.md',
      kind: 'session',
      title: 'A job interview',
      modified: LIBRARY_MODIFIED,
    },
    {
      path: 'sessions/2026-12-01-1810.md',
      kind: 'session',
      title: 'Weekend plans',
      modified: LIBRARY_MODIFIED,
    },
  ],
}

/**
 * Whether the learner may rename or delete an entry, as `domain.library.paths.protection` says:
 * the note-taker finds its material by `sessions/`, `exercises/`, `guides/` and `progress.md`, and
 * an exercise file's name is its mistake key.
 */
export function protectionOf(path: string, kind: EntryKind): Protection {
  const fixedFolder = kind === 'folder' && ['sessions', 'exercises', 'guides'].includes(path)
  if (fixedFolder || (kind === 'file' && path === 'progress.md')) {
    return { rename: PROTECTED_REASON, delete: PROTECTED_REASON }
  }
  if (kind === 'file' && /^exercises\/[^/]+$/.test(path)) {
    return { rename: PROTECTED_REASON, delete: null }
  }
  return { rename: null, delete: null }
}

/**
 * What a route answers instead of the fake's own answer. A function gets the request and the
 * JSON body the UI sent (if any); returning `undefined` lets the fake answer after all (say, once
 * the api is back, or for every other provider).
 */
type Reply =
  Response | ((request: Request, body: unknown) => Response | Promise<Response> | undefined)

interface Overrides {
  health?: Reply
  speech?: Reply
  learner?: Reply
  saveLearner?: Reply
  /** `GET /v1/llm/presets` */
  presets?: Reply
  /** `GET /v1/llm/settings` */
  settings?: Reply
  /** `DELETE /v1/llm/settings` */
  reset?: Reply
  /** `POST /v1/llm/providers` */
  addProvider?: Reply
  /** `PUT /v1/llm/providers/{id}` */
  updateProvider?: Reply
  /** `DELETE /v1/llm/providers/{id}` */
  removeProvider?: Reply
  /** `GET /v1/llm/providers/{id}/models` */
  providerModels?: Reply
  /** `POST /v1/llm/models` (an unsaved connection) */
  models?: Reply
  /** `PUT /v1/llm/tasks/{task}` */
  assignTask?: Reply
  /** `POST /v1/llm/test` */
  test?: Reply
  speechSettings?: Reply
  speechModels?: Reply
  voices?: Reply
  preview?: Reply
  /** `POST /v1/speech/check` (the phone's speed check) */
  speechCheck?: Reply
  /** `POST /v1/speech/heard` (the phone's "Read these 5 sentences") */
  heard?: Reply
  /** `GET /v1/notebook` */
  notebook?: Reply
  /** `PUT /v1/notebook` */
  saveNotebook?: Reply
  /** `POST /v1/notebook/requests` */
  requestMaterial?: Reply
  /** `DELETE /v1/notebook/requests/{id}` */
  dismissRequest?: Reply
  /** `GET /v1/notebook/folders` (the folder browser) */
  folders?: Reply
  /** `GET /v1/library/tree` */
  libraryTree?: Reply
  /** `GET /v1/library/file` */
  libraryFile?: Reply
  /** `GET /v1/library/dashboard` */
  dashboard?: Reply
  /** `GET /v1/library/search` */
  search?: Reply
  /** `PUT /v1/library/file` */
  writeFile?: Reply
  /** `POST /v1/library/folders` */
  newFolder?: Reply
  /** `POST /v1/library/move` */
  moveEntry?: Reply
  /** `DELETE /v1/library/entries` */
  trashEntry?: Reply
  /** `POST /v1/library/check` */
  check?: Reply
  /** `GET /v1/system` (local mode) */
  system?: Reply
  /** `GET /v1/setup` (local mode) */
  setup?: Reply
  /** `POST /v1/setup` (local mode) */
  startSetup?: Reply
  /** `DELETE /v1/setup` (local mode) */
  cancelSetup?: Reply
  /** `GET /v1/llm/local-models` (local mode) */
  localModels?: Reply
  /** `POST /v1/llm/local-models/{key}/download` (local mode) */
  downloadLocalModel?: Reply
  /** `DELETE /v1/llm/local-models/{key}/download` (local mode) */
  cancelLocalModel?: Reply
  /** `DELETE /v1/llm/local-models/{key}` (local mode) */
  uninstallLocalModel?: Reply
}

export interface FakeApi {
  fetch: Mock<(request: Request) => Promise<Response>>
  learner: Schemas['LearnerProfileView']
  speech: Schemas['SpeechStatus']
  /** Bodies the UI sent, by "METHOD /path". */
  sent: Map<string, unknown[]>
  /** Every request, reads included, as "METHOD /path", in order. */
  requests: string[]
  /** How many requests went to `route` ("METHOD /path"). */
  calls: (route: string) => number
  settings: Settings
  /** The models each server lists, by base URL; any other server lists `MODELS`. */
  models: Record<string, string[]>
  speechSettings: Schemas['SpeechSettingsView']
  speechModels: Schemas['SpeechModels']
  voices: Schemas['Voice'][]
  /** What `POST /v1/speech/check` answers on the phone. */
  speechCheck: Schemas['SpeechCheck']
  /** What `POST /v1/speech/heard` answers on the phone, one recording after another. */
  heard: string[]
  /** Each recording `POST /v1/speech/heard` got: its content type and its bytes. */
  recordings: { type: string | null; bytes: Uint8Array }[]
  /** Keys of downloads the fake moves on with every poll of the catalogue. */
  advancing: Set<string>
  /** What `GET /v1/notebook` answers; saving and dismissing change it as the api would. */
  notebook: Notebook
  /** Absolute folders the api cannot create or write: saving one answers `unusableFolder()`. */
  unusableFolders: Set<string>
  /**
   * The computer's folders the folder browser lists (`COMPUTER_FOLDERS` to start with): add one
   * to make it exist. Saving a folder creates it, as the api does.
   */
  computerFolders: string[]
  /** Folders there the api's user cannot read: listed in their parent, refused when opened. */
  unreadableFolders: Set<string>
  /**
   * The learning folder the `/v1/library` routes read. Change it between requests to stand for
   * the note-taker (or the learner, in Obsidian) writing to the folder.
   */
  library: LibraryFolder
  /** What `GET /v1/library/dashboard` answers. */
  dashboard: Schemas['Dashboard']
  /**
   * Learning folders other than the one in use, by absolute folder: saving one in Settings (or
   * going back to `NOTES_DIR`) makes its notes and figures `library` and `dashboard`, and keeps
   * those of the folder left here, to come back to. A folder not here reads as the one before.
   */
  learningFolders: Map<string, LearningFolder>
  /**
   * The note-taker's records of the exercise items it wrote (`state.json`'s `items`). A note's
   * `items` and `checkable` come from them and its text, as the api derives them.
   */
  exercises: ExerciseRecord[]
  /** Exercise files with a check queued or running: each one's `checking`. */
  checking: Set<string>
  /** The last failed check of each exercise file (`check_error`), until its next check starts. */
  checkErrors: Map<string, string>
  /** What `GET /v1/system` answers (the all-in-one app's api). */
  system: Schemas['SystemReport']
  /**
   * What `GET /v1/setup` answers: `SETUP_READY` unless a test sets another state. Start and
   * Cancel change it as the api does; tests move the downloads on by assigning it.
   */
  setup: Schemas['SetupState']
  /**
   * What `GET /v1/llm/local-models` answers: `LOCAL_CHAT`, none installed. Download, Cancel and
   * Uninstall change it as the api does; tests move a download on by assigning it.
   */
  localModels: Schemas['LocalChatModels']
}

const json = (body: unknown, status = 200) => Response.json(body, { status })

/** `{"detail": "..."}`, as the api's `HTTPException`s render. */
const problem = (status: number, detail: string) =>
  json({ detail } satisfies Schemas['ProblemDetail'], status)

/** The api's 422 for a malformed request: where and why, never the input. */
const malformed = (issues: Issue[]) =>
  json({ detail: issues } satisfies Schemas['ValidationProblem'], 422)

const issue = (loc: (string | number)[], msg: string, type: string): Issue => ({ loc, msg, type })

const presetOf = (kind: Kind) => PRESETS.find((preset) => preset.kind === kind)
const needsKey = (kind: Kind) => presetOf(kind)?.api_key === 'required'
const isTask = (value: string): value is Task => (TASKS as readonly string[]).includes(value)

/**
 * Unicode's White_Space: what pydantic strips from a name (`strip_whitespace`, Rust's `trim`) and
 * what `\s` means in a field's pattern (Rust's regex). JavaScript's `trim()` and `\s` differ: they
 * also take U+FEFF, and leave U+0085.
 */
const WHITE_SPACE =
  '\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000'
/** What Python's `str.strip()` takes from a key (`ApiKey`): White_Space and U+001C–U+001F. */
const PYTHON_SPACE = `${WHITE_SPACE}\\u001c-\\u001f`
const stripping = (chars: string) => new RegExp(`^[${chars}]+|[${chars}]+$`, 'gu')
const STRIP_NAME = stripping(WHITE_SPACE)
const STRIP_KEY = stripping(PYTHON_SPACE)
/** `ModelName`'s `^\S+$`, with Rust's `\s`. */
const NO_SPACE = new RegExp(`^[^${WHITE_SPACE}]+$`, 'u')
const PROVIDER_ID = /^[A-Za-z0-9_-]+$/

/** A length as Python counts it: code points, not UTF-16 units ("🦙" is one). */
const codePoints = (value: string) => Array.from(value).length

/** Close to Python's `str.casefold()`, which the api compares names with: "Straße" is "STRASSE". */
const fold = (name: string) => name.toUpperCase().toLowerCase()

/** Pydantic's message for a value outside a `Literal`: "'a', 'b' or 'c'". */
function literal(values: readonly string[]) {
  const quoted = values.map((value) => `'${value}'`)
  return `Input should be ${quoted.slice(0, -1).join(', ')} or ${quoted.at(-1) ?? ''}`
}

type KeyState = Pick<Provider, 'api_key_set' | 'api_key_hint'>

/** What the view says about a key: never the key itself. */
const keyState = (key: string): KeyState => ({
  api_key_set: key !== '',
  api_key_hint: key.length >= KEY_HINT_MIN_LENGTH ? `…${key.slice(-4)}` : null,
})

/** `ProviderInUseError`'s message: the tasks in display order. */
function inUseMessage(name: string, tasks: readonly Task[]) {
  const labels = tasks.map((task) => TASK_LABELS[task])
  const listed =
    labels.length === 1
      ? labels.join('')
      : `${labels.slice(0, -1).join(', ')} and ${labels.slice(-1).join('')}`
  return `${name} is used by ${listed}: choose another provider for ${labels.length === 1 ? 'it' : 'them'} first.`
}

/**
 * Checks a request body the way the api's Pydantic contracts do (`extra="forbid"`, required
 * fields, the field rules), collecting every issue in pydantic's order: each field's own, in the
 * contract's field order, then the extra fields. A check returns `undefined` when it failed.
 *
 * It is stricter than pydantic in one way: a boolean must be a JSON boolean (pydantic also takes
 * `"true"` or `1`), as the generated types require.
 */
class Contract {
  private readonly issues: Issue[] = []
  private readonly extras: Issue[] = []
  /** The body itself was refused (missing, or not an object): no field is checked. */
  private readonly refused: boolean = false
  private readonly body: Record<string, unknown>

  constructor(raw: unknown, fields: readonly string[]) {
    if (raw === undefined) {
      this.body = {}
      this.refused = true
      this.issues.push(issue(['body'], 'Field required', 'missing'))
      return
    }
    if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) {
      this.body = {}
      this.refused = true
      this.issues.push(
        issue(
          ['body'],
          'Input should be a valid dictionary or object to extract fields from',
          'model_attributes_type',
        ),
      )
      return
    }
    this.body = raw as Record<string, unknown>
    for (const key of Object.keys(this.body)) {
      if (!fields.includes(key)) {
        this.extras.push(issue(['body', key], 'Extra inputs are not permitted', 'extra_forbidden'))
      }
    }
  }

  /** Whether any check failed, or the body has fields the contract does not know. */
  get failed() {
    return this.issues.length > 0 || this.extras.length > 0
  }

  /** The 422 for this body, with `rule` (a model-level rule) added when given. */
  refusal(rule?: string) {
    const issues = [...this.issues, ...this.extras]
    if (rule) issues.push(issue(['body'], `Value error, ${rule}`, 'value_error'))
    return malformed(issues)
  }

  /** Records why `field` was refused; the check then answers `undefined`. */
  private fail(field: string, msg: string, type: string) {
    if (!this.refused) this.issues.push(issue(['body', field], msg, type))
  }

  /** Whether the body has `field`, even as `null`. */
  has(field: string) {
    return this.body[field] !== undefined
  }

  /** `null` when the field is missing or null, otherwise what `check` makes of it. */
  optional<T>(field: string, check: () => T | undefined): T | null | undefined {
    const value = this.body[field]
    return value === undefined || value === null ? null : check()
  }

  string(field: string): string | undefined {
    const value = this.body[field]
    if (typeof value === 'string') return value
    if (value === undefined) this.fail(field, 'Field required', 'missing')
    else this.fail(field, 'Input should be a valid string', 'string_type')
    return undefined
  }

  boolean(field: string): boolean | undefined {
    const value = this.body[field]
    if (typeof value === 'boolean') return value
    this.fail(field, 'Input should be a valid boolean', 'bool_type')
    return undefined
  }

  /** A `Literal[...]` field: one of `values`. */
  choice<T extends string>(field: string, values: readonly T[]): T | undefined {
    const value = this.body[field]
    if (value === undefined) {
      this.fail(field, 'Field required', 'missing')
      return undefined
    }
    const known = values.find((candidate) => candidate === value)
    if (known === undefined) this.fail(field, literal(values), 'literal_error')
    return known
  }

  /** A constrained string, as pydantic checks one: its length in code points, then its pattern. */
  private constrained(
    field: string,
    value: string,
    { min, max, pattern }: { min: number; max: number; pattern?: [RegExp, string] },
  ): string | undefined {
    const size = codePoints(value)
    if (size < min) {
      this.fail(field, `String should have at least ${String(min)} character`, 'string_too_short')
      return undefined
    }
    if (size > max) {
      this.fail(field, `String should have at most ${String(max)} characters`, 'string_too_long')
      return undefined
    }
    if (pattern && !pattern[0].test(value)) {
      this.fail(field, `String should match pattern '${pattern[1]}'`, 'string_pattern_mismatch')
      return undefined
    }
    return value
  }

  /** `ProviderName`: White_Space stripped, then 1–60 characters. */
  name(): string | undefined {
    const value = this.string('name')
    if (value === undefined) return undefined
    return this.constrained('name', value.replace(STRIP_NAME, ''), { min: 1, max: 60 })
  }

  kind(): Kind | undefined {
    const value = this.string('kind')
    if (value === undefined) return undefined
    const preset = PRESETS.find((candidate) => candidate.kind === value)
    if (!preset) {
      this.fail('kind', literal(PRESETS.map((candidate) => candidate.kind)), 'literal_error')
      return undefined
    }
    return preset.kind
  }

  /**
   * `BaseUrl`: an http(s) URL as the WHATWG URL standard normalizes it (pydantic's `AnyHttpUrl`
   * follows it too: `HTTP://Host:80/v1/` is `http://host/v1`), stored without a trailing slash.
   * Every unparsable URL gets one message here; pydantic's names the reason ("empty host"...).
   */
  baseUrl(): string | undefined {
    const value = this.string('base_url')
    if (value === undefined) return undefined
    if (value === '') {
      this.fail('base_url', 'Input should be a valid URL, input is empty', 'url_parsing')
      return undefined
    }
    if (!URL.canParse(value)) {
      this.fail(
        'base_url',
        'Input should be a valid URL, relative URL without a base',
        'url_parsing',
      )
      return undefined
    }
    const url = new URL(value)
    if (!/^https?:$/.test(url.protocol)) {
      this.fail('base_url', "URL scheme should be 'http' or 'https'", 'url_scheme')
      return undefined
    }
    return url.href.replace(/\/+$/, '')
  }

  /**
   * `ApiKey`: `null` keeps (or reuses) the saved key, `""` removes it. Surrounding whitespace, as
   * Python's `str.strip()` sees it, goes first.
   */
  apiKey(): string | null | undefined {
    const value = this.body['api_key']
    if (value === undefined || value === null) return null
    if (typeof value !== 'string') {
      this.fail('api_key', 'Input should be a valid string', 'string_type')
      return undefined
    }
    const key = value.replace(STRIP_KEY, '')
    const size = codePoints(key)
    if (size > 500) {
      this.fail(
        'api_key',
        `Value should have at most 500 items after validation, not ${String(size)}`,
        'too_long',
      )
      return undefined
    }
    // Printable ASCII only: a key goes into an HTTP header.
    if (/[^!-~]/.test(key)) {
      this.fail(
        'api_key',
        'Value error, An API key has no spaces or special characters inside: paste it again.',
        'value_error',
      )
      return undefined
    }
    return key
  }

  /** `ModelName`: 1–200 characters, no whitespace. */
  model(): string | undefined {
    const value = this.string('model')
    if (value === undefined) return undefined
    return this.constrained('model', value, {
      min: 1,
      max: 200,
      pattern: [NO_SPACE, '^\\S+$'],
    })
  }

  /** `ProviderId`: 1–40 letters, digits, `_` or `-`. */
  providerId(): string | undefined {
    const value = this.string('provider_id')
    if (value === undefined) return undefined
    return this.constrained('provider_id', value, {
      min: 1,
      max: 40,
      pattern: [PROVIDER_ID, '^[A-Za-z0-9_-]+$'],
    })
  }

  /**
   * `NotebookSettings.folder`: stripped as Python's `str.strip()` does (`_blank_is_none`), blank
   * is `null`, then at most 1024 characters.
   */
  folder(): string | null | undefined {
    const value = this.string('folder')
    if (value === undefined) return undefined
    const folder = value.replace(STRIP_KEY, '')
    if (folder === '') return null
    return this.constrained('folder', folder, { min: 0, max: 1024 })
  }

  /** `MaterialRequest.text`: White_Space stripped (`strip_whitespace`), then 1–500 characters. */
  text(): string | undefined {
    const value = this.string('text')
    if (value === undefined) return undefined
    return this.constrained('text', value.replace(STRIP_NAME, ''), { min: 1, max: 500 })
  }

  /**
   * `_LibraryPath`: 1–1024 characters, kept as sent. The path's own rules (`library_path`) come
   * after the contract, as a `ProblemDetail`.
   */
  libraryPath(field: string): string | undefined {
    const value = this.string(field)
    if (value === undefined) return undefined
    return this.constrained(field, value, { min: 1, max: LIBRARY_PATH_MAX })
  }

  /** `FileWrite.text`: at most 1,000,000 characters, kept as sent (empty is a note too). */
  noteText(): string | undefined {
    const value = this.string('text')
    if (value === undefined) return undefined
    return this.constrained('text', value, { min: 0, max: FILE_TEXT_MAX })
  }

  /** `FileWrite.version`: required, but `null` (create, only if absent) is a value. */
  version(): string | null | undefined {
    return this.body['version'] === null ? null : this.string('version')
  }
}

function parseProviderCreate(raw: unknown) {
  const body = new Contract(raw, ['name', 'kind', 'base_url', 'api_key'])
  const name = body.name()
  const kind = body.kind()
  const baseUrl = body.baseUrl()
  const apiKey = body.apiKey()
  if (name === undefined || kind === undefined || baseUrl === undefined || apiKey === undefined) {
    return body.refusal()
  }
  if (body.failed) return body.refusal()
  return { name, kind, baseUrl, apiKey }
}

function parseProviderUpdate(raw: unknown) {
  const body = new Contract(raw, ['name', 'base_url', 'api_key'])
  const name = body.name()
  const baseUrl = body.baseUrl()
  const apiKey = body.apiKey()
  if (name === undefined || baseUrl === undefined || apiKey === undefined) return body.refusal()
  if (body.failed) return body.refusal()
  return { name, baseUrl, apiKey }
}

function parseConnection(raw: unknown) {
  const body = new Contract(raw, ['kind', 'base_url', 'api_key', 'provider_id'])
  const kind = body.kind()
  const baseUrl = body.baseUrl()
  const apiKey = body.apiKey()
  const providerId = body.optional('provider_id', () => body.providerId())
  if (
    kind === undefined ||
    baseUrl === undefined ||
    apiKey === undefined ||
    providerId === undefined
  ) {
    return body.refusal()
  }
  if (body.failed) return body.refusal()
  return { kind, baseUrl, apiKey, providerId }
}

function parseTaskInput(raw: unknown) {
  const body = new Contract(raw, ['provider_id', 'model', 'same_as_conversation'])
  const providerId = body.optional('provider_id', () => body.providerId())
  const model = body.optional('model', () => body.model())
  // `bool = False`: it may be left out, but `null` is not a boolean.
  const same = body.has('same_as_conversation') ? body.boolean('same_as_conversation') : false
  if (providerId === undefined || model === undefined || same === undefined) return body.refusal()
  if (body.failed) return body.refusal()
  if (same) {
    if (providerId !== null || model !== null) {
      return body.refusal('same_as_conversation takes no provider_id or model')
    }
    return { same: true } as const
  }
  if (providerId === null || model === null) {
    return body.refusal('give both provider_id and model, or same_as_conversation')
  }
  return { same: false, providerId, model } as const
}

function parseTestRequest(raw: unknown) {
  const body = new Contract(raw, ['provider_id', 'model'])
  const providerId = body.providerId()
  const model = body.model()
  if (providerId === undefined || model === undefined) return body.refusal()
  if (body.failed) return body.refusal()
  return { providerId, model }
}

/** `SetupChoice`: `chat` is "local" or "api"; `tier` is optional (a 422 for local comes after). */
function parseSetupChoice(raw: unknown) {
  const body = new Contract(raw, ['chat', 'tier'])
  const chat = body.choice('chat', ['local', 'api'] as const)
  const tier = body.optional('tier', () => body.choice('tier', LOCAL_TIERS))
  if (chat === undefined || tier === undefined || body.failed) return body.refusal()
  return { chat, tier }
}

function parseNotebookSettings(raw: unknown) {
  const body = new Contract(raw, ['folder', 'auto_material'])
  const folder = body.optional('folder', () => body.folder())
  // `bool = False`: it may be left out, but `null` is not a boolean.
  const autoMaterial = body.has('auto_material') ? body.boolean('auto_material') : false
  if (folder === undefined || autoMaterial === undefined) return body.refusal()
  if (body.failed) return body.refusal()
  return { folder, autoMaterial }
}

function parseMaterialRequest(raw: unknown) {
  const body = new Contract(raw, ['text'])
  const text = body.text()
  if (text === undefined || body.failed) return body.refusal()
  return { text }
}

function parseFileWrite(raw: unknown) {
  const body = new Contract(raw, ['path', 'text', 'version'])
  const path = body.libraryPath('path')
  const text = body.noteText()
  const version = body.version()
  if (path === undefined || text === undefined || version === undefined || body.failed) {
    return body.refusal()
  }
  return { path, text, version }
}

function parseNewFolder(raw: unknown) {
  const body = new Contract(raw, ['path'])
  const path = body.libraryPath('path')
  if (path === undefined || body.failed) return body.refusal()
  return { path }
}

function parseMoveRequest(raw: unknown) {
  const body = new Contract(raw, ['source', 'target'])
  const source = body.libraryPath('source')
  const target = body.libraryPath('target')
  if (source === undefined || target === undefined || body.failed) return body.refusal()
  return { source, target }
}

function parseCheckRequest(raw: unknown) {
  const body = new Contract(raw, ['path'])
  const path = body.libraryPath('path')
  if (path === undefined || body.failed) return body.refusal()
  return { path }
}

/**
 * A saved folder as the api resolves it (`_absolute_folder`, `Path(folder).expanduser()`): `~` is
 * the api user's home, repeated `/`, `.` parts and a trailing `/` go, and anything still relative
 * is refused. Unlike the api, every `~name` is an unknown user here.
 */
function absoluteFolder(folder: string): string | Response {
  let path = folder
  if (path === '~' || path.startsWith('~/')) path = API_HOME + path.slice(1)
  else if (path.startsWith('~')) {
    return problem(422, 'The folder cannot be used: Could not determine home directory.')
  }
  if (!path.startsWith('/')) return problem(422, 'The folder must be an absolute path.')
  // POSIX keeps exactly two leading slashes, as `pathlib` does.
  const root = /^\/\/(?!\/)/.test(path) ? '//' : '/'
  return (
    root +
    path
      .split('/')
      .filter((part) => part !== '' && part !== '.')
      .join('/')
  )
}

/**
 * A folder to list as the api takes it (`_browsable`, `Path(path).expanduser().absolute()`): `~`
 * is the api user's home, a relative folder starts at `API_WORKDIR` (`""` is that folder), and
 * repeated `/`, `.` parts and a trailing `/` go. `..` is kept, as pathlib keeps it, and not
 * followed here: such a folder does not exist in the fake. Every `~name` is an unknown user.
 */
function browsable(path: string): string | Response {
  if (path.startsWith('~') && path !== '~' && !path.startsWith('~/')) {
    const shown = path
      .split('/')
      .filter((part) => part !== '' && part !== '.')
      .join('/')
    return problem(422, notListable(shown, 'Could not determine home directory.'))
  }
  const home = path === '~' || path.startsWith('~/')
  return absoluteFolder(home || path.startsWith('/') ? path : `${API_WORKDIR}/${path}`)
}

/** `repr()` of a Python `str`, as the api quotes a path in its messages: `'a/b.md'`. */
function pythonRepr(text: string): string {
  const quote = text.includes("'") && !text.includes('"') ? '"' : "'"
  const escapes: Record<string, string> = { '\\': '\\\\', '\n': '\\n', '\r': '\\r', '\t': '\\t' }
  const body = Array.from(text, (char) => {
    if (char === quote) return `\\${quote}`
    const escaped = escapes[char]
    if (escaped !== undefined) return escaped
    const code = char.codePointAt(0) ?? 0
    return code < 0x20 || code === 0x7f ? `\\x${code.toString(16).padStart(2, '0')}` : char
  })
  return `${quote}${body.join('')}${quote}`
}

/** A C0 control character or DEL, which `_has_control` refuses in a path. */
const hasControl = (text: string) =>
  Array.from(text).some((char) => {
    const code = char.codePointAt(0) ?? 0
    return code < 0x20 || code === 0x7f
  })

/**
 * `raw` as `domain.library.paths.library_path` takes it: a relative POSIX path that stays in the
 * folder and reaches no hidden entry (`note`: a Markdown file too). Else the api's 422.
 */
function libraryPath(raw: string, { note }: { note: boolean }): string | Response {
  const shown = pythonRepr(raw)
  if (!raw) return problem(422, 'The path is empty.')
  if (codePoints(raw) > LIBRARY_PATH_MAX) {
    return problem(422, `The path is longer than ${String(LIBRARY_PATH_MAX)} characters.`)
  }
  if (raw.includes('\\') || hasControl(raw)) {
    return problem(422, `${shown} holds a character a path cannot have.`)
  }
  if (raw.startsWith('/')) return problem(422, `${shown} must be relative to the learning folder.`)
  for (const segment of raw.split('/')) {
    if (!segment.replaceAll(' ', '')) return problem(422, `${shown} has an empty part.`)
    if (segment === '..') return problem(422, `${shown} leads out of the learning folder.`)
    if (segment.startsWith('.')) {
      return problem(422, `${shown} names a hidden entry; names cannot start with a dot.`)
    }
  }
  if (note && !raw.endsWith('.md')) return problem(422, `${shown} is not a Markdown note (.md).`)
  return raw
}

/** Listed by the api: no segment starting with a dot (`.tutor/`, `.trash/`, `.obsidian/`). */
const visibleInLibrary = (path: string) => !path.split('/').some((part) => part.startsWith('.'))

/** The folder that holds `path` (`''`: the learning folder itself). */
const parentOf = (path: string) => path.slice(0, Math.max(0, path.lastIndexOf('/')))
/** The last segment of `path`. */
const nameOf = (path: string) => path.slice(path.lastIndexOf('/') + 1)

/** The folders that hold `path`, outermost first. */
function foldersHolding(path: string): string[] {
  const parts = path.split('/').slice(0, -1)
  return parts.map((_, index) => parts.slice(0, index + 1).join('/'))
}

/** `_check_new_name`: a name given now (a new note or folder, a rename) has at most 120 characters. */
const longName = (path: string) =>
  codePoints(nameOf(path)) > NAME_MAX
    ? problem(422, `The name is longer than ${String(NAME_MAX)} characters.`)
    : undefined

/** `PurePosixPath.stem` and `.suffix` on Python 3.14: `a.tar.gz` is `a.tar` and `.gz`. */
function splitSuffix(name: string): [stem: string, suffix: string] {
  const dot = name.lastIndexOf('.')
  return dot > 0 ? [name.slice(0, dot), name.slice(dot)] : [name, '']
}

/**
 * `domain.library.paths.trash_target`: `.trash/<path>`, numbered ` 2`, ` 3`… before a note's
 * extension (at the end of a folder's name) while that place is `taken`.
 */
function trashTarget(path: string, kind: EntryKind, taken: ReadonlySet<string>): string {
  const target = `${TRASH}/${path}`
  if (!taken.has(target)) return target
  const [stem, suffix] = kind === 'file' ? splitSuffix(nameOf(target)) : [nameOf(target), '']
  for (let number = 2; ; number += 1) {
    const candidate = `${parentOf(target)}/${stem} ${String(number)}${suffix}`
    if (!taken.has(candidate)) return candidate
  }
}

/**
 * What a note's version is built from on disk (`mtime_ns`, `size`): any change to the text gives
 * another version, as a write gives the file a new mtime. The fake's "mtime" is the folder's
 * instant plus a hash of the text (FNV-1a), so the same text always has the same version.
 */
function versionOf(text: string): string {
  let hash = 0x811c9dc5
  for (let index = 0; index < text.length; index += 1) {
    hash = Math.imul(hash ^ text.charCodeAt(index), 0x01000193) >>> 0
  }
  const size = new TextEncoder().encode(text).length
  return `${String(LIBRARY_MTIME_NS + BigInt(hash))}-${String(size)}`
}

/** A YAML scalar as the fake reads front matter: enough for `key: value` lines. */
function scalar(value: string): Schemas['JsonValue'] {
  if (value === 'null' || value === '~' || value === '') return null
  if (value === 'true' || value === 'false') return value === 'true'
  if (/^-?\d+(\.\d+)?$/.test(value)) return Number(value)
  const quoted = /^'(.*)'$|^"(.*)"$/.exec(value)
  return quoted ? (quoted[1] ?? quoted[2] ?? '') : value
}

/** A note's front matter (`null` without one) and its body, split as the api splits them. */
function frontMatter(text: string): {
  properties: Record<string, Schemas['JsonValue']> | null
  body: string
} {
  const block = /^---\n([\s\S]*?)\n---(?:\n|$)/.exec(text)
  if (!block) return { properties: null, body: text }
  const properties: Record<string, Schemas['JsonValue']> = {}
  for (const line of (block[1] ?? '').split('\n')) {
    const pair = /^([^:#\s][^:]*):\s*(.*)$/.exec(line)
    if (pair) properties[pair[1] ?? ''] = scalar((pair[2] ?? '').trim())
  }
  return { properties, body: text.slice(block[0].length) }
}

const stem = (path: string) => (path.split('/').at(-1) ?? path).replace(/\.[^.]*$/, '')

/** `domain.library.notes.note_title`: the front matter's title, the first `# ` heading, the name. */
function noteTitle(path: string, text: string): string {
  const { properties, body } = frontMatter(text)
  const title = properties?.['title']
  if (typeof title === 'string' && title.trim()) return title.trim()
  for (const line of body.split('\n')) {
    const heading = line.startsWith('# ') ? line.slice(2).trim() : ''
    if (heading) return heading
  }
  return stem(path)
}

/** `domain.library.notes.note_kind`. */
function noteKind(path: string, properties: Record<string, Schemas['JsonValue']> | null) {
  if (path === 'progress.md') return 'progress'
  const declared = properties?.['type']
  if (declared === 'session' || declared === 'exercises' || declared === 'guide') return declared
  if (path.startsWith('exercises/')) return 'exercises'
  if (path.startsWith('guides/')) return 'guide'
  return 'note'
}

/** A note as `GET /v1/library/file` answers it; its version changes whenever its text does. */
function libraryFile(path: string, text: string): LibraryFile {
  const { properties } = frontMatter(text)
  const kind = noteKind(path, properties)
  return {
    path,
    text,
    version: versionOf(text),
    title: noteTitle(path, text),
    kind,
    properties,
    properties_error: null,
    items: [],
    checkable: 0,
    checking: false,
    check_error: null,
    notes_pending: kind === 'session' && properties?.['notes'] === 'pending',
    protection: protectionOf(path, 'file'),
  }
}

// ------------------------------------------------------------ exercises (`domain.notebook.exercises`)

/**
 * An exercise item the note-taker wrote and keeps a record of (`state.json`'s `items`): where it
 * is (its file, its `## Set N` and its number), its prompt with one `____`, the answers accepted,
 * and its verdict once judged.
 */
export interface ExerciseRecord {
  id: string
  path: string
  set: number
  number: number
  prompt: string
  answers: string[]
  verdict: Schemas['ExerciseItemView']['verdict']
}

/** One verdict for the note-taker to write under its item (`write_verdicts`). */
export interface ExerciseVerdict {
  record: ExerciseRecord
  correct: boolean
  explanation: string
}

const BLANK = '____'
const VERDICT_RIGHT = '✓'
const VERDICT_WRONG = '✗'

/** Python's `str.splitlines(keepends=True)`, which the api finds an item's line with. */
const PY_BREAKS = '\\n\\r\\v\\f\\x1c-\\x1e\\x85\\u2028\\u2029'
const PY_LINE = new RegExp(`[^${PY_BREAKS}]*(?:\\r\\n|[${PY_BREAKS}]|$)`, 'gu')
const pyLines = (text: string) => (text.match(PY_LINE) ?? []).filter((line) => line !== '')
/** `line.rstrip("\r\n")` */
const withoutBreak = (line: string) => line.replace(/[\r\n]+$/, '')
/** Python's `str.strip()` */
const pyStrip = (text: string) => text.replace(STRIP_KEY, '')
/** `" ".join(text.split())` */
const oneLine = (text: string) =>
  text
    .split(new RegExp(`[${PYTHON_SPACE}]+`, 'u'))
    .filter((word) => word !== '')
    .join(' ')

/** `_item_line`: item `number`'s line inside `## Set <set>` (`## Set <set> <anything>`). */
function itemLine(lines: readonly string[], set: number, number: number): number | undefined {
  let inSet = false
  for (const [index, line] of lines.entries()) {
    if (line.startsWith('## ')) {
      const heading = withoutBreak(line)
      inSet = heading === `## Set ${String(set)}` || heading.startsWith(`## Set ${String(set)} `)
      continue
    }
    if (inSet && line.startsWith(`${String(number)}. `)) return index
  }
  return undefined
}

/** `_answer`: what the learner wrote in place of the blank, if the line still reads as the prompt. */
function writtenAnswer(line: string, number: number, prompt: string): string | null {
  const content = withoutBreak(line).slice(`${String(number)}. `.length)
  if (content.includes(BLANK)) return null
  const at = prompt.indexOf(BLANK)
  const before = pyStrip(prompt.slice(0, at))
  const after = pyStrip(prompt.slice(at + BLANK.length))
  const written = pyStrip(content)
  if (written.length < before.length + after.length) return null
  if (!(written.startsWith(before) && written.endsWith(after))) return null
  const answer = pyStrip(written.slice(before.length, written.length - after.length))
  return answer || null
}

/** `_judged`: the item's next line is already a verdict, whoever wrote it. */
function judgedLine(lines: readonly string[], index: number): boolean {
  const following = pyStrip(lines[index + 1] ?? '')
  return following.startsWith(VERDICT_RIGHT) || following.startsWith(VERDICT_WRONG)
}

/** `filled_items`: the unjudged items whose blank the learner replaced, with what they wrote. */
function filledItems(text: string, records: readonly ExerciseRecord[]) {
  const lines = pyLines(text)
  const filled: { record: ExerciseRecord; answer: string }[] = []
  for (const record of records) {
    if (record.verdict !== null) continue
    const index = itemLine(lines, record.set, record.number)
    if (index === undefined || judgedLine(lines, index)) continue
    const answer = writtenAnswer(lines[index] ?? '', record.number, record.prompt)
    if (answer !== null) filled.push({ record, answer })
  }
  return filled
}

/** `answer_matches`: equal to an accepted answer, ignoring case, spacing and final punctuation. */
function answerMatches(answer: string, accepted: readonly string[]): boolean {
  const normal = (text: string) => oneLine(fold(text)).replace(/[.!? ]+$/, '')
  return accepted.some((candidate) => normal(candidate) === normal(answer))
}

/** `write_verdicts`: one line under each item, before its callout: `✓`, or `✗ <answer>: <why>`. */
export function writeVerdicts(text: string, verdicts: readonly ExerciseVerdict[]): string {
  const lines = pyLines(text)
  const inserts: [number, string][] = []
  for (const { record, correct, explanation } of verdicts) {
    const index = itemLine(lines, record.set, record.number)
    if (index === undefined) continue
    const expected = oneLine(record.answers[0] ?? '')
    const mark = correct
      ? `   ${VERDICT_RIGHT}`
      : `   ${VERDICT_WRONG} ${expected}: ${oneLine(explanation)}`
    inserts.push([index, mark])
  }
  for (const [index, mark] of inserts.toSorted(([a], [b]) => b - a)) {
    if (!(lines[index] ?? '').endsWith('\n')) lines[index] = `${lines[index] ?? ''}\n`
    lines.splice(index + 1, 0, `${mark}\n`)
  }
  return lines.join('')
}

const SEARCH_MIN = 2
const SEARCH_LIMIT = 50
const SNIPPETS_PER_NOTE = 2
const SNIPPET_SIDE = 60

/** One character without case or accents (`domain.library.search`): "Í" is "i". */
const foldChar = (char: string) => fold(char.normalize('NFKD').replace(/\p{M}/gu, ''))
const foldText = (text: string) => Array.from(text, foldChar).join('')

/** Where `needle` starts in `haystack` at or after `from`, by code points; -1 if nowhere. */
function findFrom(haystack: string[], needle: string[], from: number) {
  for (let start = from; start + needle.length <= haystack.length; start += 1) {
    if (needle.every((char, offset) => haystack[start + offset] === char)) return start
  }
  return -1
}

/** Up to two `(before, match, after)` snippets around `query` in `text`, as the note wrote it. */
function snippetsOf(query: string, text: string): SearchSnippet[] {
  const chars = Array.from(text)
  const folded: string[] = []
  const origins: number[] = []
  chars.forEach((char, index) => {
    for (const piece of Array.from(foldChar(char))) {
      folded.push(piece)
      origins.push(index)
    }
  })
  const wanted = Array.from(query)
  const found: SearchSnippet[] = []
  let start = findFrom(folded, wanted, 0)
  while (start !== -1 && found.length < SNIPPETS_PER_NOTE) {
    const first = origins[start] ?? 0
    let last = (origins[start + wanted.length - 1] ?? 0) + 1
    while (last < chars.length && !foldChar(chars[last] ?? '')) last += 1
    found.push({
      before: chars.slice(Math.max(0, first - SNIPPET_SIDE), first).join(''),
      match: chars.slice(first, last).join(''),
      after: chars.slice(last, last + SNIPPET_SIDE).join(''),
    })
    const next = origins.findIndex((origin) => origin >= last + SNIPPET_SIDE)
    start = next === -1 ? -1 : findFrom(folded, wanted, next)
  }
  return found
}

/**
 * A stand-in for the api: `fetch` answers like the real routes, with state for the settings.
 *
 * The language model routes follow the api's rules (`vt_api.domain.llm`): provider names are
 * unique without regard to case, the environment's provider is read-only, a provider in use
 * cannot be deleted (409 `ProviderInUse`), a preset that requires a key gets one, a key is only
 * reused by the same provider at the same URL, and a new URL without a new key drops the key.
 * Malformed bodies get the api's 422 `ValidationProblem`; refused settings a `ProblemDetail`.
 */
export function fakeApi(overrides: Overrides = {}): FakeApi {
  const sent = new Map<string, unknown[]>()
  const requests: string[] = []
  let created = 0
  const api: FakeApi = {
    fetch: vi.fn<(request: Request) => Promise<Response>>(),
    sent,
    requests,
    calls: (route) => requests.filter((request) => request === route).length,
    settings: structuredClone(ENVIRONMENT),
    models: structuredClone(SERVER_MODELS),
    speechSettings: {
      stt_model: STT_DEFAULT,
      stt_engine: 'openai',
      stt_gpu_model: STT_GPU_DEFAULT,
      tts_model: TTS_DEFAULT,
      tts_voice: 'af_heart',
      tts_speed: 0.95,
      max_turn_s: 120,
      source: 'environment',
      missing: [],
      pending: [],
    },
    speechModels: structuredClone(SPEECH_MODELS),
    voices: structuredClone(VOICES),
    speechCheck: structuredClone(SPEECH_CHECK),
    heard: [],
    recordings: [],
    advancing: new Set(),
    notebook: structuredClone(NOTEBOOK),
    unusableFolders: new Set(),
    computerFolders: [...COMPUTER_FOLDERS],
    unreadableFolders: new Set(),
    library: structuredClone(LIBRARY),
    dashboard: structuredClone(DASHBOARD),
    learningFolders: new Map(),
    exercises: [],
    checking: new Set(),
    checkErrors: new Map(),
    system: structuredClone(SYSTEM),
    setup: structuredClone(SETUP_READY),
    localModels: { models: structuredClone(LOCAL_CHAT), last_error: null },
    learner: { level: 'B1', explanations: 'native', native_language: 'es', source: 'environment' },
    speech: {
      recognition: {
        base_url: 'http://localhost:8000/v1',
        model: 'Systran/faster-distil-whisper-small.en',
        reachable: true,
        model_ready: true,
        detail: null,
      },
      recognition_engine: 'openai',
      synthesis: {
        base_url: 'http://localhost:8000/v1',
        model: 'speaches-ai/Kokoro-82M-v1.0-ONNX',
        reachable: true,
        model_ready: true,
        detail: null,
      },
    },
  }

  const reply = (
    request: Request,
    body: unknown,
    override: Reply | undefined,
    fallback: () => Response | Promise<Response>,
  ) => {
    if (override === undefined) return fallback()
    return typeof override === 'function'
      ? (override(request, body) ?? fallback())
      : override.clone()
  }

  // ------------------------------------------------------------ language model

  /** Every change answers with the whole view, now saved. */
  const store = (change: Partial<Pick<Settings, 'providers' | 'tasks'>>) => {
    api.settings = { ...api.settings, ...change, source: 'saved' }
    return json(api.settings)
  }
  const registered = (id: string) => api.settings.providers.find((p) => p.id === id)
  const unknown = (id: string) => problem(404, `No provider with id ${id}.`)
  const duplicate = (name: string, except?: string) =>
    api.settings.providers.some((p) => p.id !== except && fold(p.name) === fold(name))
  const refuseName = (name: string) => problem(422, `A provider named ${name} already exists.`)
  const refuseKey = (kind: Kind) =>
    problem(422, `${presetOf(kind)?.label ?? kind} needs an API key.`)

  /** A server's model list; one that needs a key and gets none rejects the request. */
  const listing = (kind: Kind, baseUrl: string, hasKey: boolean) =>
    needsKey(kind) && !hasKey
      ? problem(502, REJECTED_KEY)
      : json({ models: api.models[baseUrl] ?? MODELS } satisfies Schemas['ModelList'])

  const addProvider = (raw: unknown) => {
    const create = parseProviderCreate(raw)
    if (create instanceof Response) return create
    if (duplicate(create.name)) return refuseName(create.name)
    const key = keyState(create.apiKey ?? '')
    if (needsKey(create.kind) && !key.api_key_set) return refuseKey(create.kind)
    created += 1
    const provider: Provider = {
      id: `provider-${String(created)}`,
      name: create.name,
      kind: create.kind,
      base_url: create.baseUrl,
      ...key,
      from_environment: false,
    }
    return store({ providers: [...api.settings.providers, provider] })
  }

  const updateProvider = (id: string, raw: unknown) => {
    const update = parseProviderUpdate(raw)
    if (update instanceof Response) return update
    const current = registered(id)
    if (!current) return unknown(id)
    if (current.from_environment) return problem(422, READ_ONLY_MESSAGE)
    if (duplicate(update.name, id)) return refuseName(update.name)
    // A key is never sent to a server it was not entered for.
    const key: KeyState =
      update.apiKey !== null
        ? keyState(update.apiKey)
        : update.baseUrl === current.base_url
          ? { api_key_set: current.api_key_set, api_key_hint: current.api_key_hint }
          : keyState('')
    if (needsKey(current.kind) && !key.api_key_set) return refuseKey(current.kind)
    const changed: Provider = { ...current, name: update.name, base_url: update.baseUrl, ...key }
    return store({ providers: api.settings.providers.map((p) => (p.id === id ? changed : p)) })
  }

  const removeProvider = (id: string) => {
    const current = registered(id)
    if (!current) return unknown(id)
    // Read-only comes before in use: deleting the environment's provider is never a 409.
    if (current.from_environment) return problem(422, READ_ONLY_MESSAGE)
    // Only tasks assigned to it directly use it; "Same as conversation" does not count.
    const users = TASKS.filter((task) =>
      api.settings.tasks.some((view) => view.task === task && view.provider_id === id),
    )
    if (users.length > 0) {
      const body: Schemas['ProviderInUse'] = {
        detail: inUseMessage(current.name, users),
        tasks: users,
      }
      return json(body, 409)
    }
    return store({ providers: api.settings.providers.filter((p) => p.id !== id) })
  }

  const providerModels = (id: string) => {
    const current = registered(id)
    if (!current) return unknown(id)
    return listing(current.kind, current.base_url, current.api_key_set)
  }

  const connectionModels = (raw: unknown) => {
    const connection = parseConnection(raw)
    if (connection instanceof Response) return connection
    // With no key, only the same provider, preset and URL lend their saved key; an unknown
    // provider id lends nothing and is not an error.
    const saved = connection.providerId === null ? undefined : registered(connection.providerId)
    const hasKey =
      connection.apiKey !== null
        ? connection.apiKey !== ''
        : saved?.kind === connection.kind &&
          saved.base_url === connection.baseUrl &&
          saved.api_key_set
    return listing(connection.kind, connection.baseUrl, hasKey)
  }

  const assignTask = (task: string, raw: unknown) => {
    if (!isTask(task)) {
      return malformed([issue(['path', 'task'], literal(TASKS), 'literal_error')])
    }
    const input = parseTaskInput(raw)
    if (input instanceof Response) return input
    if (input.same) {
      if (task === 'conversation') {
        return problem(422, 'Conversation needs its own provider and model.')
      }
      return store({
        tasks: api.settings.tasks.map((view) =>
          view.task === task ? followsConversation(task) : view,
        ),
      })
    }
    if (!registered(input.providerId)) return unknown(input.providerId)
    return store({
      tasks: api.settings.tasks.map((view) =>
        view.task === task ? assigned(task, input.providerId, input.model) : view,
      ),
    })
  }

  const runTest = (raw: unknown) => {
    const test = parseTestRequest(raw)
    if (test instanceof Response) return test
    const current = registered(test.providerId)
    if (!current) return unknown(test.providerId)
    if (needsKey(current.kind) && !current.api_key_set) {
      return json({
        ok: false,
        latency_ms: null,
        reply: null,
        error: REJECTED_KEY,
      } satisfies Schemas['ConnectionTestResult'])
    }
    return json(TEST_REPLY)
  }

  // ------------------------------------------------------------ the first run (local mode)

  /**
   * `POST /v1/setup` (`SetupService.start`): 422 for a local choice without a tier, 409 while the
   * queue runs; else the queue of what is missing (the voice the state lists, then the chosen
   * tier), every item waiting, and the answer is the state before the first download starts.
   * What is installed (`done`) is not queued again.
   */
  const startSetup = (raw: unknown) => {
    const choice = parseSetupChoice(raw)
    if (choice instanceof Response) return choice
    if (choice.chat === 'local' && choice.tier === null) {
      return problem(422, 'Choose the size of the local chat model.')
    }
    if (api.setup.running) return problem(409, 'The first-run downloads are running already.')
    const isChat = (key: string) => api.localModels.models.some((model) => model.key === key)
    const installed = (key: string) =>
      api.setup.items.some((item) => item.key === key && item.state === 'done')
    const voice = api.setup.items.filter((item) => !isChat(item.key) && item.state !== 'done')
    const model = api.localModels.models.find((candidate) => candidate.tier === choice.tier)
    const chat =
      choice.chat === 'local' && model && model.state !== 'installed' && !installed(model.key)
        ? [chatItem(model.tier)]
        : []
    const queue = [...voice, ...chat].map((item): Schemas['SetupItem'] => ({
      ...item,
      state: 'waiting',
      done_bytes: 0,
      total_bytes: null,
      error: null,
    }))
    api.setup = { ...api.setup, ready: false, running: queue.length > 0, items: queue }
    return json(api.setup, 202)
  }

  /** `DELETE /v1/setup` (`SetupService.cancel`): what waited or downloaded is needed again. */
  const cancelSetup = () => {
    if (api.setup.running) {
      api.setup = {
        ...api.setup,
        running: false,
        items: api.setup.items.map((item) =>
          item.state === 'waiting' || item.state === 'downloading'
            ? { ...item, state: 'needed', done_bytes: 0, total_bytes: null }
            : item,
        ),
      }
    }
    return json(api.setup)
  }

  // ------------------------------------------------------------ local chat models (local mode)

  const localModel = (key: string) => api.localModels.models.find((model) => model.key === key)
  const setLocalModel = (key: string, change: Partial<Schemas['LocalChatModel']>) => {
    api.localModels = {
      ...api.localModels,
      models: api.localModels.models.map((model) =>
        model.key === key ? { ...model, ...change } : model,
      ),
    }
  }
  /** `LocalModelsService._entry`: Python's `repr` of the key. */
  const noLocalModel = (key: string) => problem(404, `There is no local chat model '${key}'.`)
  /**
   * One download at a time through the one models folder (Task 8 ruling): a local chat model,
   * a model of Settings → Voice, or the first-run queue.
   */
  const downloadsBusy = () =>
    api.localModels.models.some((model) => model.state === 'downloading') ||
    api.speechModels.models.some((model) => model.state === 'downloading') ||
    api.setup.running

  /**
   * `POST /v1/llm/local-models/{key}/download` (`LocalModelsService.download`): 404 for a model it
   * does not know, 409 while any download runs; else the list with the model downloading and no
   * bytes yet (the files report none until the worker starts).
   */
  const downloadLocalModel = (key: string) => {
    if (!localModel(key)) return noLocalModel(key)
    if (downloadsBusy()) {
      return problem(409, 'Another model is downloading: wait for it, or cancel it first.')
    }
    setLocalModel(key, { state: 'downloading', done_bytes: null, total_bytes: null })
    api.localModels = { ...api.localModels, last_error: null }
    return json(api.localModels, 202)
  }

  /**
   * `DELETE /v1/llm/local-models/{key}/download` (`LocalModelsService.cancel`): the download
   * stops and its partial file goes. A model that is not downloading: nothing to do, still 204.
   */
  const cancelLocalModel = (key: string) => {
    const model = localModel(key)
    if (!model) return noLocalModel(key)
    if (model.state === 'downloading') {
      setLocalModel(key, { state: 'available', done_bytes: null, total_bytes: null })
    }
    return new Response(null, { status: 204 })
  }

  /**
   * `DELETE /v1/llm/local-models/{key}` (`LocalModelsService.uninstall`): 409 while a task uses it
   * (the tasks as `in_use_by` lists them) or while it downloads; else its file goes.
   */
  const uninstallLocalModel = (key: string) => {
    const model = localModel(key)
    if (!model) return noLocalModel(key)
    const tasks = model.in_use_by
    if (tasks.length > 0) {
      return problem(
        409,
        `${model.label} is in use by ${tasks.join(', ')}: choose another model for ` +
          `${tasks.length > 1 ? 'them' : 'it'} first.`,
      )
    }
    if (model.state === 'downloading') {
      return problem(409, `${model.label} is downloading: cancel it first.`)
    }
    setLocalModel(key, { state: 'available', done_bytes: null, total_bytes: null })
    return new Response(null, { status: 204 })
  }

  // ------------------------------------------------------------ notebook

  /**
   * `PUT /v1/notebook`: the folder must be absolute and usable, `null` goes back to `NOTES_DIR`.
   * Changing the folder moves nothing, so the counts stay as they are.
   */
  const saveNotebook = (raw: unknown) => {
    const settings = parseNotebookSettings(raw)
    if (settings instanceof Response) return settings
    let folder: string | null = null
    if (settings.folder !== null) {
      const path = absoluteFolder(settings.folder)
      if (path instanceof Response) return path
      if (path.includes('\0')) return problem(422, unusableFolder('embedded null byte'))
      if (api.unusableFolders.has(path)) return problem(422, unusableFolder())
      folder = path
      // Saving makes the folder (`ensure`): the folder browser finds it from now on.
      if (!api.computerFolders.includes(path)) api.computerFolders.push(path)
    }
    // The `/v1/library` routes read the folder in use from now on; the one left keeps its notes.
    const next = folder ?? NOTES_DIR
    const contents = api.learningFolders.get(next)
    if (contents && next !== api.notebook.folder) {
      api.learningFolders.set(api.notebook.folder, {
        library: api.library,
        dashboard: api.dashboard,
      })
      api.learningFolders.delete(next)
      api.library = contents.library
      api.dashboard = contents.dashboard
    }
    api.notebook = {
      ...api.notebook,
      folder: folder ?? NOTES_DIR,
      folder_source: folder === null ? 'environment' : 'saved',
      auto_material: settings.autoMaterial,
    }
    return json(api.notebook)
  }

  /** `POST /v1/notebook/requests`: queued for the note-taker, `202` with the view. */
  const requestMaterial = (raw: unknown) => {
    const request = parseMaterialRequest(raw)
    if (request instanceof Response) return request
    api.notebook = { ...api.notebook, pending_requests: api.notebook.pending_requests + 1 }
    return json(api.notebook, 202)
  }

  /** `DELETE /v1/notebook/requests/{id}`: forgets a failed request. */
  const dismissRequest = (id: string) => {
    const failed = api.notebook.failed_requests
    if (!failed.some((request) => request.id === id)) {
      return problem(404, `No failed request with id ${id}.`)
    }
    api.notebook = {
      ...api.notebook,
      failed_requests: failed.filter((request) => request.id !== id),
    }
    return json(api.notebook)
  }

  /** Every folder on the computer: those in `computerFolders`, the folders holding them, `/`. */
  const everyComputerFolder = () => {
    const all = new Set(['/'])
    for (const folder of api.computerFolders) {
      const parts = folder.split('/').filter(Boolean)
      for (let end = 1; end <= parts.length; end++) all.add(`/${parts.slice(0, end).join('/')}`)
    }
    return all
  }

  /**
   * `LocalFolderBrowser.listing`: the folders directly in `path` (no dot-folders, sorted ignoring
   * case, at most 500) and its parent (`null` at the root), or why it cannot be read.
   */
  const foldersIn = (path: string): Schemas['FolderListing'] | string => {
    const all = everyComputerFolder()
    if (!all.has(path)) return notListable(path, 'it does not exist')
    if (api.unreadableFolders.has(path)) return notListable(path)
    const prefix = path === '/' ? '/' : `${path}/`
    const names = [...all]
      .filter((folder) => folder.startsWith(prefix) && folder !== prefix)
      .map((folder) => folder.slice(prefix.length))
      .filter((name) => !name.includes('/') && !name.startsWith('.'))
      .sort((a, b) => (fold(a) < fold(b) ? -1 : fold(a) > fold(b) ? 1 : 0))
    const parent = path === '/' ? null : path.slice(0, path.lastIndexOf('/')) || '/'
    return { path, parent, folders: names.slice(0, FOLDERS_LISTED_MAX) }
  }

  /**
   * `GET /v1/notebook/folders`: inside `path`, or, with no `path` at all, the folder in use, else
   * the api user's home. An empty `path` is the api's working folder, as for the api.
   */
  const listFolders = (path: string | null) => {
    let listed: Schemas['FolderListing'] | string
    if (path === null) {
      listed = foldersIn(api.notebook.folder)
      if (typeof listed === 'string') listed = foldersIn(API_HOME)
    } else {
      const where = browsable(path)
      if (where instanceof Response) return where
      listed = foldersIn(where)
    }
    return typeof listed === 'string' ? problem(422, listed) : json(listed)
  }

  // ------------------------------------------------------------ library

  /** The notes the api lists: Markdown files outside hidden folders. */
  const listedNotes = () =>
    Object.entries(api.library.notes).filter(
      ([path]) => visibleInLibrary(path) && path.endsWith('.md'),
    )

  /**
   * A note as `LibraryService._view` answers it: with its recorded exercise items, the filled
   * ones not judged yet (`checkable`), and its check (`checking`, `check_error`).
   */
  const fileView = (path: string, text: string): LibraryFile => {
    const records = api.exercises.filter((record) => record.path === path)
    return {
      ...libraryFile(path, text),
      items: records.map(({ id, set, number, verdict }) => ({ id, set, number, verdict })),
      checkable: filledItems(text, records).length,
      checking: api.checking.has(path),
      check_error: api.checkErrors.get(path) ?? null,
    }
  }

  /** `GET /v1/library/tree`: every folder and note, flat, in the folder's own order. */
  const libraryTree = () => {
    const entry = (path: string, kind: EntryKind): Schemas['TreeEntry'] => ({
      path,
      kind,
      modified: LIBRARY_MODIFIED,
      protection: protectionOf(path, kind),
    })
    return json({
      entries: [
        ...listedNotes().map(([path]) => entry(path, 'file')),
        ...api.library.folders.filter(visibleInLibrary).map((path) => entry(path, 'folder')),
      ],
    } satisfies Schemas['LibraryTree'])
  }

  /** `GET /v1/library/file?path=`: the note as it is now, 404 when it is not there. */
  const readNote = (raw: string | null) => {
    if (raw === null) return malformed([issue(['query', 'path'], 'Field required', 'missing')])
    const path = libraryPath(raw, { note: true })
    if (path instanceof Response) return path
    const text = api.library.notes[path]
    if (text === undefined) return problem(404, `${path} does not exist.`)
    return json(fileView(path, text))
  }

  /** `GET /v1/library/search?q=`: name matches first, then content matches, at most 50. */
  const searchNotes = (raw: string | null) => {
    if (raw === null) return malformed([issue(['query', 'q'], 'Field required', 'missing')])
    const wanted = foldText(raw.trim())
    const byName: Schemas['SearchResult'][] = []
    const byText: Schemas['SearchResult'][] = []
    if (codePoints(wanted) >= SEARCH_MIN) {
      for (const [path, text] of listedNotes()) {
        const title = noteTitle(path, text)
        const nameMatch = foldText(title).includes(wanted) || foldText(stem(path)).includes(wanted)
        const snippets = snippetsOf(wanted, text)
        if (nameMatch) byName.push({ path, title, name_match: true, snippets })
        else if (snippets.length > 0) byText.push({ path, title, name_match: false, snippets })
      }
    }
    return json({
      results: [...byName, ...byText].slice(0, SEARCH_LIMIT),
    } satisfies Schemas['SearchResults'])
  }

  /** Every path on the fake's disk: files of any kind, folders, and the folders holding them. */
  const onDisk = () => {
    const paths = new Set(api.library.folders)
    for (const path of Object.keys(api.library.notes)) {
      paths.add(path)
      for (const folder of foldersHolding(path)) paths.add(folder)
    }
    return paths
  }

  /** What the api's scan finds at `path`: a folder, a note (`.md` only), or nothing. */
  const kindAt = (path: string): EntryKind | undefined => {
    const paths = onDisk()
    if (!paths.has(path)) return undefined
    if (api.library.notes[path] === undefined) return 'folder'
    return path.endsWith('.md') ? 'file' : undefined
  }

  /** `path` and the folders holding it exist afterwards, as `mkdir(parents=True)` leaves them. */
  const makeFolders = (path: string) => {
    for (const folder of [...foldersHolding(path), path]) {
      if (folder && !api.library.folders.includes(folder)) api.library.folders.push(folder)
    }
  }

  /** A file (not a folder) on the way to `path`: the disk cannot make folders through it. */
  const fileOnTheWay = (path: string) =>
    foldersHolding(path).some((folder) => api.library.notes[folder] !== undefined)

  /** `os.rename`: `source` and everything inside it go to `target`. */
  const relocate = (source: string, target: string) => {
    const moved = (path: string) =>
      path === source
        ? target
        : path.startsWith(`${source}/`)
          ? target + path.slice(source.length)
          : path
    makeFolders(parentOf(target))
    api.library.notes = Object.fromEntries(
      Object.entries(api.library.notes).map(([path, text]) => [moved(path), text]),
    )
    api.library.folders = api.library.folders.map(moved)
  }

  /**
   * `PUT /v1/library/file`: written only over the version it was based on; `version: null`
   * creates the note, only if nothing is there. Otherwise 409 `LibraryConflict` with the note as
   * it is now (`null`: gone), and nothing is written.
   */
  const writeNote = (raw: unknown) => {
    const write = parseFileWrite(raw)
    if (write instanceof Response) return write
    const path = libraryPath(write.path, { note: true })
    if (path instanceof Response) return path
    if (write.version === null) {
      const refused = longName(path)
      if (refused) return refused
    }
    const text = api.library.notes[path]
    if (text === undefined && kindAt(path) === 'folder') {
      return problem(422, 'The learning folder could not be read: Is a directory.')
    }
    const current = text === undefined ? null : fileView(path, text)
    if ((current?.version ?? null) !== write.version) {
      return json({ current } satisfies Schemas['LibraryConflict'], 409)
    }
    if (fileOnTheWay(path)) {
      return problem(422, 'The learning folder could not be written: File exists.')
    }
    makeFolders(parentOf(path))
    api.library.notes[path] = write.text
    return json(fileView(path, write.text))
  }

  /** `POST /v1/library/folders`: 201 with no content, 409 when anything is there already. */
  const makeFolder = (raw: unknown) => {
    const folder = parseNewFolder(raw)
    if (folder instanceof Response) return folder
    const path = libraryPath(folder.path, { note: false })
    if (path instanceof Response) return path
    const refused = longName(path)
    if (refused) return refused
    if (onDisk().has(path)) return problem(409, `${path} already exists.`)
    if (fileOnTheWay(path)) {
      return problem(422, 'The learning folder could not be written: Not a directory.')
    }
    makeFolders(path)
    return json(null, 201)
  }

  /**
   * `POST /v1/library/move`: a rename within the entry's folder, refused in `LibraryService.move`'s
   * order: the paths, the same folder, the source there, a note stays a note, the new name's
   * length, the note-taker's places, then nothing at the target.
   */
  const moveEntry = (raw: unknown) => {
    const move = parseMoveRequest(raw)
    if (move instanceof Response) return move
    const source = libraryPath(move.source, { note: false })
    if (source instanceof Response) return source
    const target = libraryPath(move.target, { note: false })
    if (target instanceof Response) return target
    if (parentOf(source) !== parentOf(target)) return problem(422, SAME_FOLDER)
    const kind = kindAt(source)
    if (kind === undefined) return problem(404, `${source} does not exist.`)
    if (kind === 'file') {
      const note = libraryPath(target, { note: true })
      if (note instanceof Response) return note
    }
    const tooLong = longName(target)
    if (tooLong) return tooLong
    const kept = protectionOf(source, kind).rename
    if (kept) return problem(409, kept)
    if (onDisk().has(target)) return problem(409, `${target} already exists.`)
    relocate(source, target)
    return json({ path: target } satisfies Schemas['MoveResult'])
  }

  /**
   * `DELETE /v1/library/entries?path=`: the entry moves to `.trash/<its path>`, numbered when
   * that place is taken. Nothing is erased; the trash is hidden from every listing.
   */
  const trashEntry = (raw: string | null) => {
    if (raw === null) return malformed([issue(['query', 'path'], 'Field required', 'missing')])
    const path = libraryPath(raw, { note: false })
    if (path instanceof Response) return path
    const kind = kindAt(path)
    if (kind === undefined) return problem(404, `${path} does not exist.`)
    const kept = protectionOf(path, kind).delete
    if (kept) return problem(409, kept)
    const place = parentOf(`${TRASH}/${path}`)
    const taken = new Set([...onDisk()].filter((entry) => parentOf(entry) === place))
    const destination = trashTarget(path, kind, taken)
    relocate(path, destination)
    return json({ trashed_to: destination } satisfies Schemas['TrashResult'])
  }

  /**
   * `POST /v1/library/check` (`LibraryService.check`): the exact answers are graded at once, a
   * `✓` under each; the rest go to the note-taker, whose check stays queued (`checking`) until
   * the test ends it. 202 with the note as it is then.
   */
  const checkAnswers = (raw: unknown) => {
    const check = parseCheckRequest(raw)
    if (check instanceof Response) return check
    const path = libraryPath(check.path, { note: true })
    if (path instanceof Response) return path
    const text = api.library.notes[path]
    if (text === undefined) return problem(404, `${path} does not exist.`)
    const filled = filledItems(
      text,
      api.exercises.filter((record) => record.path === path),
    )
    const exact = filled.filter(({ record, answer }) => answerMatches(answer, record.answers))
    let checked = text
    if (exact.length > 0) {
      checked = writeVerdicts(
        text,
        exact.map(({ record }) => ({ record, correct: true, explanation: '' })),
      )
      api.library.notes[path] = checked
      const right = new Set(exact.map(({ record }) => record.id))
      api.exercises = api.exercises.map((record) =>
        right.has(record.id) ? { ...record, verdict: 'right' } : record,
      )
    }
    if (filled.length > exact.length) api.checking.add(path)
    return json(fileView(path, checked), 202)
  }

  // ------------------------------------------------------------ speech

  const setModel = (key: string, change: Partial<Schemas['SpeechModel']>) => {
    api.speechModels.models = api.speechModels.models.map((m) =>
      m.key === key ? { ...m, ...change } : m,
    )
  }
  /** Each engine keeps its own selected recognition model, so only the target's engine moves. */
  const select = (kind: Schemas['SpeechKind'], modelId: string) => {
    const engine = api.speechModels.models.find((m) => m.model_id === modelId)?.engine
    api.speechModels.models = api.speechModels.models.map((m) =>
      m.kind === kind && m.engine === engine ? { ...m, selected: m.model_id === modelId } : m,
    )
  }
  /** Each poll of the catalogue moves a running download on; the second one finishes it. */
  const advanceDownloads = () => {
    for (const model of api.speechModels.models) {
      if (!api.advancing.has(model.key)) continue
      const total = model.download?.total_bytes ?? 100
      const done = (model.download?.done_bytes ?? 0) + total / 2
      if (done < total) {
        setModel(model.key, { download: { done_bytes: done, total_bytes: total } })
        continue
      }
      api.advancing.delete(model.key)
      setModel(model.key, { state: 'installed', download: null })
      const wanted = api.speechSettings.pending.includes(model.model_id)
      if (wanted) {
        api.speechSettings.pending = api.speechSettings.pending.filter(
          (id) => id !== model.model_id,
        )
        const field =
          model.kind === 'voice'
            ? 'tts_model'
            : model.engine === 'whispercpp'
              ? 'stt_gpu_model'
              : 'stt_model'
        api.speechSettings[field] = model.model_id
        select(model.kind, model.model_id)
      }
    }
  }

  api.fetch.mockImplementation(async (request: Request) => {
    const { pathname, searchParams } = new URL(request.url)
    const route = `${request.method} ${pathname}`
    requests.push(route)
    let body: unknown = undefined
    if (request.method !== 'GET') {
      // A clone, so an override can still read the request.
      body = await request
        .clone()
        .json()
        .catch(() => undefined)
      sent.set(route, [...(sent.get(route) ?? []), body])
    }
    switch (route) {
      case 'GET /healthz':
        return reply(request, body, overrides.health, () =>
          json({ status: 'ok', service: 'api', version: '0.1.0' }),
        )
      case 'GET /v1/speech/status':
        return reply(request, body, overrides.speech, () => json(api.speech))
      case 'GET /v1/learner':
        return reply(request, body, overrides.learner, () => json(api.learner))
      case 'PUT /v1/learner':
        return reply(request, body, overrides.saveLearner, () => {
          api.learner = { ...api.learner, ...(body as Schemas['LearnerProfile']), source: 'saved' }
          return json(api.learner)
        })
      case 'GET /v1/llm/presets':
        return reply(request, body, overrides.presets, () => json(PRESETS))
      case 'GET /v1/llm/settings':
        return reply(request, body, overrides.settings, () => json(api.settings))
      case 'DELETE /v1/llm/settings':
        return reply(request, body, overrides.reset, () => {
          api.settings = structuredClone(ENVIRONMENT)
          return json(api.settings)
        })
      case 'GET /v1/llm/providers':
        // The preset catalogue moved to /v1/llm/presets; this path only registers now.
        return json({ detail: 'Method Not Allowed' }, 405)
      case 'POST /v1/llm/providers':
        return reply(request, body, overrides.addProvider, () => addProvider(body))
      case 'POST /v1/llm/models':
        return reply(request, body, overrides.models, () => connectionModels(body))
      case 'POST /v1/llm/test':
        return reply(request, body, overrides.test, () => runTest(body))
      case 'GET /v1/speech/settings':
        return reply(request, body, overrides.speechSettings, () => json(api.speechSettings))
      case 'PUT /v1/speech/settings': {
        const settings = body as Schemas['SpeechSettings']
        api.speechSettings = { ...api.speechSettings, ...settings, source: 'saved' }
        select('recognition', settings.stt_model)
        select('recognition', settings.stt_gpu_model)
        select('voice', settings.tts_model)
        return json(api.speechSettings)
      }
      case 'GET /v1/speech/models':
        return reply(request, body, overrides.speechModels, () => {
          advanceDownloads()
          return json(api.speechModels)
        })
      case 'GET /v1/speech/voices':
        return reply(request, body, overrides.voices, () => json(api.voices))
      case 'POST /v1/speech/preview':
        return reply(
          request,
          body,
          overrides.preview,
          () => new Response(new Blob(['RIFF']), { headers: { 'Content-Type': 'audio/wav' } }),
        )
      case 'POST /v1/speech/check':
        return reply(request, body, overrides.speechCheck, () =>
          // Only the phone's api has the route.
          api.speechModels.mode === 'device' ? json(api.speechCheck) : problem(404, 'Not Found'),
        )
      case 'POST /v1/speech/heard': {
        const bytes = new Uint8Array(await request.clone().arrayBuffer())
        api.recordings.push({ type: request.headers.get('Content-Type'), bytes })
        return reply(request, body, overrides.heard, () =>
          api.speechModels.mode === 'device'
            ? json({ text: api.heard.shift() ?? '' } satisfies Schemas['HeardSpeech'])
            : problem(404, 'Not Found'),
        )
      }
      case 'GET /v1/notebook':
        return reply(request, body, overrides.notebook, () => json(api.notebook))
      case 'PUT /v1/notebook':
        return reply(request, body, overrides.saveNotebook, () => saveNotebook(body))
      case 'POST /v1/notebook/requests':
        return reply(request, body, overrides.requestMaterial, () => requestMaterial(body))
      case 'GET /v1/notebook/folders':
        return reply(request, body, overrides.folders, () => listFolders(searchParams.get('path')))
      case 'GET /v1/library/tree':
        return reply(request, body, overrides.libraryTree, libraryTree)
      case 'GET /v1/library/file':
        return reply(request, body, overrides.libraryFile, () => readNote(searchParams.get('path')))
      case 'GET /v1/library/dashboard':
        return reply(request, body, overrides.dashboard, () => json(api.dashboard))
      case 'GET /v1/library/search':
        return reply(request, body, overrides.search, () => searchNotes(searchParams.get('q')))
      case 'PUT /v1/library/file':
        return reply(request, body, overrides.writeFile, () => writeNote(body))
      case 'POST /v1/library/folders':
        return reply(request, body, overrides.newFolder, () => makeFolder(body))
      case 'POST /v1/library/move':
        return reply(request, body, overrides.moveEntry, () => moveEntry(body))
      case 'DELETE /v1/library/entries':
        return reply(request, body, overrides.trashEntry, () =>
          trashEntry(searchParams.get('path')),
        )
      case 'POST /v1/library/check':
        return reply(request, body, overrides.check, () => checkAnswers(body))
      case 'GET /v1/system':
        return reply(request, body, overrides.system, () => json(api.system))
      case 'GET /v1/setup':
        return reply(request, body, overrides.setup, () => json(api.setup))
      case 'POST /v1/setup':
        return reply(request, body, overrides.startSetup, () => startSetup(body))
      case 'DELETE /v1/setup':
        return reply(request, body, overrides.cancelSetup, cancelSetup)
      case 'GET /v1/llm/local-models':
        return reply(request, body, overrides.localModels, () => json(api.localModels))
      default: {
        const failedRequest = /^\/v1\/notebook\/requests\/([^/]+)$/.exec(pathname)
        if (failedRequest && request.method === 'DELETE') {
          const id = decodeURIComponent(failedRequest[1] ?? '')
          return reply(request, body, overrides.dismissRequest, () => dismissRequest(id))
        }

        const provider = /^\/v1\/llm\/providers\/([^/]+)$/.exec(pathname)
        const models = /^\/v1\/llm\/providers\/([^/]+)\/models$/.exec(pathname)
        const task = /^\/v1\/llm\/tasks\/([^/]+)$/.exec(pathname)
        const id = decodeURIComponent(provider?.[1] ?? models?.[1] ?? '')
        if (provider && request.method === 'PUT') {
          return reply(request, body, overrides.updateProvider, () => updateProvider(id, body))
        }
        if (provider && request.method === 'DELETE') {
          return reply(request, body, overrides.removeProvider, () => removeProvider(id))
        }
        if (models && request.method === 'GET') {
          return reply(request, body, overrides.providerModels, () => providerModels(id))
        }
        if (task && request.method === 'PUT') {
          const name = decodeURIComponent(task[1] ?? '')
          return reply(request, body, overrides.assignTask, () => assignTask(name, body))
        }

        const download = /^\/v1\/speech\/models\/([^/]+)\/download$/.exec(pathname)
        const uninstall = /^\/v1\/speech\/models\/([^/]+)$/.exec(pathname)
        if (download && request.method === 'POST') {
          const model = api.speechModels.models.find((m) => m.key === download[1])
          if (!model) return json({ detail: 'Unknown model' }, 404)
          const { activate } = body as { activate: boolean }
          setModel(model.key, {
            state: 'downloading',
            download: { done_bytes: 0, total_bytes: 100 },
          })
          api.advancing.add(model.key)
          if (activate) api.speechSettings.pending = [model.model_id]
          return json(api.speechModels, 202)
        }
        if (download && request.method === 'DELETE') {
          api.advancing.delete(download[1] ?? '')
          setModel(download[1] ?? '', { state: 'available', download: null })
          api.speechSettings.pending = []
          return new Response(null, { status: 204 })
        }
        if (uninstall && request.method === 'DELETE') {
          setModel(uninstall[1] ?? '', { state: 'available' })
          return new Response(null, { status: 204 })
        }

        const localDownload = /^\/v1\/llm\/local-models\/([^/]+)\/download$/.exec(pathname)
        const localUninstall = /^\/v1\/llm\/local-models\/([^/]+)$/.exec(pathname)
        const localKey = decodeURIComponent(localDownload?.[1] ?? localUninstall?.[1] ?? '')
        if (localDownload && request.method === 'POST') {
          return reply(request, body, overrides.downloadLocalModel, () =>
            downloadLocalModel(localKey),
          )
        }
        if (localDownload && request.method === 'DELETE') {
          return reply(request, body, overrides.cancelLocalModel, () => cancelLocalModel(localKey))
        }
        if (localUninstall && request.method === 'DELETE') {
          return reply(request, body, overrides.uninstallLocalModel, () =>
            uninstallLocalModel(localKey),
          )
        }
        return json({ detail: 'Not Found' }, 404)
      }
    }
  })
  return api
}

/** `fetch` rejects like it does when nothing listens on the port. */
export const unreachable = (): Promise<Response> => Promise.reject(new TypeError('Failed to fetch'))

/** Never answers: the UI stays in its loading state. */
export const pending = (): Promise<Response> => new Promise(() => undefined)

/** Never answers, like a stuck api: only the UI giving up (aborting the request) ends it. */
export const silent = (request: Request): Promise<Response> =>
  new Promise((_resolve, reject) => {
    request.signal.addEventListener('abort', () => {
      reject(request.signal.reason as Error)
    })
  })
