/**
 * The model servers of the end-to-end tests, all in the WireMock container that
 * `global-setup.ts` starts (`process.env.VT_E2E_WIREMOCK`): its admin API, and stubs that answer
 * in each protocol's own streaming format, as the providers' own servers do.
 *
 * Each chat stub answers one prompt only. It tells the prompts apart by a phrase of each (see
 * `services/api/src/teacher/prompts.rs`), and checks the model the request names. A
 * request sent to the wrong server, model or prompt matches no stub: WireMock answers 404, and
 * the flow fails where it happened.
 */

export type Task = 'conversation' | 'corrections'
/**
 * What a chat request is for: a task, the connection test of Settings (`TEST_PROMPT`), one of
 * the note-taker's calls after a conversation (the Notes pass; then, for material, the plan, the
 * exercises and the guide), or its check of the answers the learner asked to have checked.
 */
export type Prompt = Task | 'test' | 'notes' | 'plan' | 'exercises' | 'guide' | 'check'

/** A phrase of each prompt, which the request body carries. */
export const PROMPT_PHRASE: Record<Prompt, string> = {
  conversation: 'English conversation partner',
  corrections: 'return the corrections as JSON',
  test: 'Say hello to an English learner in one short sentence.',
  notes: 'You take notes for an English learner',
  plan: 'You plan study material',
  exercises: 'You write fill-in-the-blank exercises',
  guide: 'You write a short guide',
  check: 'You check an English learner',
}

export interface Mapping {
  /** WireMock's: 1 wins over 5 when both match (the default is 5). */
  priority?: number
  request: Record<string, unknown>
  response: Record<string, unknown>
}

/** A request as WireMock's journal recorded it. */
export interface LoggedRequest {
  url: string
  method: string
  headers: Record<string, string | undefined>
  body: string
}

export function wiremockUrl(): string {
  const url = process.env.VT_E2E_WIREMOCK
  if (!url) throw new Error('VT_E2E_WIREMOCK is not set: run the tests with `just e2e`.')
  return url
}

async function admin(method: string, route: string, body?: unknown): Promise<Response> {
  const response = await fetch(`${wiremockUrl()}/__admin${route}`, {
    method,
    headers: { 'Content-Type': 'application/json' },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  })
  if (!response.ok) {
    throw new Error(`WireMock ${method} ${route}: HTTP ${String(response.status)}`)
  }
  return response
}

/** No stubs, an empty journal. */
export async function resetWireMock(): Promise<void> {
  await admin('POST', '/reset')
}

export async function stub(...mappings: Mapping[]): Promise<void> {
  for (const mapping of mappings) await admin('POST', '/mappings', mapping)
}

/** Every request WireMock received since the last reset, oldest first. */
export async function journal(): Promise<LoggedRequest[]> {
  const response = await admin('GET', '/requests')
  const { requests } = (await response.json()) as { requests: { request: LoggedRequest }[] }
  return requests.map((entry) => entry.request).reverse()
}

/** The JSON body of a logged request, e.g. to read the model it named. */
export function jsonBody(request: LoggedRequest): Record<string, unknown> {
  return JSON.parse(request.body) as Record<string, unknown>
}

/** What a correction model answers when the message has no mistake: the UI says "Looks good". */
export function noMistakes(text: string): string {
  return JSON.stringify({ corrected: text, items: [] })
}

function chatRequest(
  url: string,
  model: string,
  task: Prompt,
  headers?: Record<string, unknown>,
  contains: readonly string[] = [],
) {
  return {
    method: 'POST',
    urlPath: url,
    ...(headers ? { headers } : {}),
    bodyPatterns: [
      { matchesJsonPath: { expression: '$.model', equalTo: model } },
      { contains: PROMPT_PHRASE[task] },
      ...contains.map((text) => ({ contains: text })),
    ],
  }
}

function eventStream(body: string) {
  return { status: 200, headers: { 'Content-Type': 'text/event-stream' }, body }
}

/**
 * An OpenAI Chat Completions server (`root` ends in `/v1`) answering `task` with `model`, as the
 * stream `stream: true` asks for. `authorization`: the whole header the request must carry.
 * `contains`: more text the request body must carry, to answer two requests for the same prompt
 * differently (the request's own text, say; as JSON escapes it, so plain ASCII is safest).
 * `delayMs`: how long the server takes to answer.
 */
export function openaiChat({
  root,
  model,
  task,
  answer,
  authorization,
  contains,
  priority,
  delayMs,
}: {
  root: string
  model: string
  task: Prompt
  answer: string
  authorization?: string
  contains?: readonly string[]
  priority?: number
  delayMs?: number
}): Mapping {
  const chunk = (delta: Record<string, string>, finishReason: string | null) =>
    `data: ${JSON.stringify({
      id: 'chatcmpl-e2e',
      object: 'chat.completion.chunk',
      created: 0,
      model,
      choices: [{ index: 0, delta, finish_reason: finishReason }],
    })}\n\n`
  const body = [
    chunk({ role: 'assistant', content: '' }, null),
    ...pieces(answer).map((content) => chunk({ content }, null)),
    chunk({}, 'stop'),
    'data: [DONE]\n\n',
  ].join('')
  const headers = authorization ? { Authorization: { equalTo: authorization } } : undefined
  return {
    ...(priority === undefined ? {} : { priority }),
    request: chatRequest(`${pathOf(root)}/chat/completions`, model, task, headers, contains),
    response: {
      ...eventStream(body),
      ...(delayMs === undefined ? {} : { fixedDelayMilliseconds: delayMs }),
    },
  }
}

/**
 * An OpenAI Chat Completions server that refuses every chat with `status`. `message`: its error
 * message, e.g. one that repeats the key it was sent, as some servers do.
 */
export function openaiChatFails({
  root,
  status,
  message = 'Refused by the mock.',
  templated = false,
}: {
  root: string
  status: number
  message?: string
  /** `message` uses WireMock's response templates, e.g. `{{request.headers.Authorization}}`. */
  templated?: boolean
}): Mapping {
  return {
    request: { method: 'POST', urlPath: `${pathOf(root)}/chat/completions` },
    response: {
      status,
      // The api retries a 5xx unless told not to, as the SDKs did
      // (`services/api/src/adapters/http_client.rs`): one refusal, one request.
      headers: { 'Content-Type': 'application/json', 'x-should-retry': 'false' },
      jsonBody: { error: { message, type: 'invalid_request_error' } },
      ...(templated ? { transformers: ['response-template'] } : {}),
    },
  }
}

/** An Anthropic Messages server (`root` without `/v1`) answering `task` with `model`, streamed. */
export function anthropicChat({
  root,
  model,
  task,
  answer,
}: {
  root: string
  model: string
  task: Task
  answer: string
}): Mapping {
  const event = (type: string, data: Record<string, unknown>) =>
    `event: ${type}\ndata: ${JSON.stringify({ type, ...data })}\n\n`
  const texts = pieces(answer)
  const body = [
    event('message_start', {
      message: {
        id: 'msg_e2e',
        type: 'message',
        role: 'assistant',
        model,
        content: [],
        stop_reason: null,
        stop_sequence: null,
        usage: { input_tokens: 1, output_tokens: 1 },
      },
    }),
    event('content_block_start', { index: 0, content_block: { type: 'text', text: '' } }),
    ...texts.map((text) =>
      event('content_block_delta', { index: 0, delta: { type: 'text_delta', text } }),
    ),
    event('content_block_stop', { index: 0 }),
    event('message_delta', {
      delta: { stop_reason: 'end_turn', stop_sequence: null },
      usage: { output_tokens: texts.length },
    }),
    event('message_stop', {}),
  ].join('')
  return {
    request: chatRequest(`${pathOf(root)}/v1/messages`, model, task),
    response: eventStream(body),
  }
}

/** `GET <root>/models` of an OpenAI-protocol server (`root` ends in `/v1`). */
export function openaiModels(root: string, models: string[]): Mapping {
  return {
    request: { method: 'GET', urlPath: `${pathOf(root)}/models` },
    response: {
      status: 200,
      jsonBody: {
        object: 'list',
        data: models.map((id) => ({ id, object: 'model', created: 0, owned_by: 'e2e' })),
      },
    },
  }
}

/** `GET <root>/v1/models` of an Anthropic-protocol server. */
export function anthropicModels(root: string, models: string[]): Mapping {
  return {
    request: { method: 'GET', urlPath: `${pathOf(root)}/v1/models` },
    response: {
      status: 200,
      jsonBody: {
        data: models.map((id) => ({
          id,
          type: 'model',
          display_name: id,
          created_at: '2026-01-01T00:00:00Z',
        })),
        has_more: false,
        first_id: models[0] ?? null,
        last_id: models.at(-1) ?? null,
      },
    },
  }
}

/** `GET <root>/api/tags` of an Ollama server, which lists its models there. */
export function ollamaTags(root: string, models: string[]): Mapping {
  return {
    request: { method: 'GET', urlPath: `${pathOf(root)}/api/tags` },
    response: { status: 200, jsonBody: { models: models.map((name) => ({ name })) } },
  }
}

/**
 * The path WireMock matches for a server the api knows by its URL (`<wiremock>/hosted` →
 * `/hosted`). Every `root` below is such a URL, as typed in Settings.
 */
function pathOf(root: string): string {
  return new URL(root).pathname.replace(/\/+$/, '')
}

/** Split an answer in a few pieces, so it streams in more than one delta. */
function pieces(answer: string): string[] {
  const words = answer.split(/(?<= )/)
  const middle = Math.ceil(words.length / 2)
  return [words.slice(0, middle).join(''), words.slice(middle).join('')].filter(Boolean)
}
