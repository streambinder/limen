# Feature Specification: Responses API

**Feature Branch**: `feat/responses-api`

**Created**: 2026-12-22

**Status**: Ratified by the owner on 2026-12-22 with
the recommendations on Q-001 to Q-008. Implemented
in the same cycle. The client-side conversation ID
references and reuses the same live volatile session
before its closure, so chained turns pay session
creation once per conversation.

**Input**: Owner direction, 2026-12-22. Add the OpenAI
Responses surface to the standard-API shim layer:
`POST /v1/responses` and `POST /v1/conversations`, with
`previous_response_id` chaining. A conversation ID the
shim issues maps to one live Muse session, so a
multi-turn client pays session creation once per
conversation instead of once per request. Auth and
model resolution match chat completions exactly.

## Hypothesis Challenge

The request rests on one problem hypothesis and three
solution hypotheses. Log evidence from a production
deployment on 2026-12-21 and 2026-12-22, and the
published OpenAI reference, test all four.

Problem hypothesis: per-request volatile session
creation is the residual failure surface under parallel
load, after the background lifecycle queue removed
rename, archive, and delete from the foreground path.

- In the 14 hours after that queue deployed, the shim
  started 2,165 volatile sessions and closed 2,160
  inline. Retry volume collapsed to 43 scheduled
  retries in total, against thousands in the hours
  before. Queue overload errors: zero.
- One burst remains: 19 `session_start` failures with
  gateway status 502 inside 12 seconds during a
  parallel client run, about 0.9% of starts in the
  window. Every other lifecycle operation in the
  window succeeded.
- Session start is a duplicating operation. The retry
  policy retries it only on proven pre-send failures,
  because a blind retry can create a second session.
  A 502 answer after the request reached the gateway
  therefore fails the client request. The foreground
  retry ladder cannot close this gap without risking
  duplicate sessions.
- Alternatives considered. A more patient start retry
  trades client failures for orphan sessions. A
  foreground concurrency cap serializes unrelated
  clients and still fails inside a gateway burst. A
  pre-warmed session pool hides start latency but
  holds idle sessions and still starts sessions at
  pool refill time. A correlated conversation removes
  the start from every turn after the first, which is
  the only option that shrinks the failure surface
  itself. It also matches a standard client surface,
  so clients need no shim-specific protocol.

Solution hypothesis 1: the Responses shape maps onto
one live session per conversation.

- OpenAI defines `POST /v1/responses` with `model`,
  `input` as a string or an array of typed items,
  `instructions`, `previous_response_id`,
  `conversation`, `store`, `stream`, `tools`, and
  `metadata`. A stored response chains through
  `previous_response_id`; the client sends only the
  new input. `conversation` and `previous_response_id`
  are mutually exclusive.
- OpenAI defines `POST /v1/conversations` returning
  `{id, object: "conversation", created_at, metadata}`,
  with optional initial `items` (at most 20) and
  `metadata` (at most 16 pairs, key at most 64 chars,
  value at most 512 chars). A response bound to a
  conversation appends its input and output items to
  that conversation.
- The backend session already holds the transcript.
  The shim therefore stores no message content: it
  stores only the routing map from its own
  conversation and response IDs to a session ID, a
  model name, and the owning token scope. Each turn
  sends only the new input items, as completions
  already sends only the new tail.
- `store: false` maps onto the current volatile
  behavior: one session per request, closed after the
  turn, nothing chainable afterwards.

Solution hypothesis 2: streaming and tools reuse the
completions machinery.

- Responses streaming is typed server-sent events:
  `response.created`, `response.in_progress`,
  `response.output_item.added`,
  `response.content_part.added`,
  `response.output_text.delta`,
  `response.output_text.done`,
  `response.content_part.done`,
  `response.output_item.done`, and
  `response.completed`, each with a `sequence_number`.
  The generic client already delivers per-session text
  deltas, so the event sequence is a translation, not
  a new transport.
- Function tools map onto the existing prompt-injected
  tool protocol: a `function` tool definition in, a
  `function_call` output item out, a
  `function_call_output` input item on the next turn.
  Hosted tools (web search, file search, code
  interpreter, computer use, MCP) have no backend
  counterpart and are a named 400, never silently
  dropped.

Solution hypothesis 3: correlated sessions stay bounded
and clean up through the existing machinery.

- Rename, archive, and delete already drain through
  the background FIFO queue with patient retry. A
  correlated session closes through that queue on
  explicit delete, on idle expiry, and on cap
  eviction. The foreground path gains no queue.
- The volatile registry and the hourly orphan sweep
  already guarantee eventual closure by session ID
  and by title prefix. A correlated session registers
  the same way, under a `limen-responses-` title
  prefix that carries the model name, so the sweep
  applies the model purge strategy even after a shim
  restart loses the routing map.

Research sources, read 2026-12-22:

- OpenAI API reference, create a conversation:
  [reference](https://developers.openai.com/api/reference/python/resources/conversations/methods/create)
- OpenAI API reference, Responses streaming events:
  [reference](https://developers.openai.com/api/reference/resources/responses/streaming-events)
- OpenAI guide, streaming API responses:
  [reference](https://developers.openai.com/api/docs/guides/streaming-responses)
- OpenAI API reference, create conversation items:
  [reference](https://developers.openai.com/api/reference/python/resources/conversations/subresources/items/methods/create)

## User Scenarios & Testing

### User Story 1 - Chain turns without resending history (Priority: P1)

A client posts `{"model": ..., "input": "..."}` to
`/v1/responses`, receives a response object with an
`id` and an `output` array, then posts the next turn
with `previous_response_id` set to that ID and only
the new input. Both turns run in one backend session.
The second turn starts no session.

**Why this priority**: removing per-turn session
creation is the point of the cycle.

**Independent Test**: two chained turns against a fake
gateway show one session start, two turn sends to the
same session, and the second request body forwarded
without the first turn text.

### User Story 2 - Explicit conversation object (Priority: P1)

A client posts to `/v1/conversations`, receives a
`conv_` ID, and binds responses to it with
`conversation: {"id": ...}` or the bare ID string.
Deleting the conversation closes the backend session
through the background queue.

**Why this priority**: multi-turn clients that manage
their own conversation lifecycle need an explicit
handle and an explicit close.

**Independent Test**: create, two bound responses,
delete; the fake gateway shows one start, two sends,
one background delete, and a later bound response
fails named.

### User Story 3 - Streaming typed events (Priority: P2)

A client posts with `stream: true` and receives the
typed event sequence in order, with monotonically
increasing `sequence_number`, ending in
`response.completed` carrying the full response
object.

**Why this priority**: standard clients stream by
default; the delta source already exists.

**Independent Test**: a scripted delta stream produces
the exact event type sequence, and the concatenated
deltas equal the completed output text.

### User Story 4 - Function tools round trip (Priority: P2)

A client declares a `function` tool. The model answer
comes back as a `function_call` output item. The
client posts a `function_call_output` item chained by
`previous_response_id`, and the next turn continues in
the same session.

**Why this priority**: agent clients are the main
Responses consumers, and they call tools.

**Independent Test**: scripted tool-call reply maps to
a `function_call` item with name, arguments, and call
ID; the follow-up turn forwards the tool output.

### Edge Cases

- `conversation` and `previous_response_id` together:
  named 400, mutual exclusion, matching OpenAI.
- Unknown, expired, deleted, or foreign-token
  conversation or response ID: the same named 404,
  so IDs leak nothing across token scopes.
- Model mismatch: a chained turn naming a different
  model than the conversation bound model is a named 400. An omitted model inherits the bound model.
- Two concurrent turns on one conversation serialize;
  neither interleaves into the session transcript.
- A turn on a session the backend has archived or
  deleted fails named and drops the routing entry.
- Shim restart loses the routing map. IDs issued
  before the restart answer the named 404. Sessions
  left behind close through the orphan sweep by title
  prefix after the idle bound.
- `store: false` with `previous_response_id` or
  `conversation` is a named 400: nothing is stored, so
  nothing chains.

## Requirements

### Functional Requirements

- FR-001: The shim MUST serve `POST /v1/responses`
  in the OpenAI shape: `model`, `input` (string or
  item array), `instructions`, `previous_response_id`,
  `conversation`, `store`, `stream`, `tools`,
  `tool_choice`, and `metadata` in; a response object
  with `id`, `object: "response"`, `created_at`,
  `status`, `model`, `output`, `parallel_tool_calls`,
  `tool_choice`, `tools`, and `metadata` out.
- FR-002: Auth and model resolution MUST match chat
  completions exactly: token scope filtering, flat
  lowercase model names, omitted-model precedence,
  and the same named errors. A conversation binds the
  resolved model at creation.
- FR-003: A stored response (`store` true or omitted)
  without `conversation` or `previous_response_id`
  MUST create one backend session and one routing
  entry, and MUST return a `resp_` ID that chains.
- FR-004: `previous_response_id` MUST resolve through
  the routing map to the same session, under the same
  token scope, and MUST forward only the new input.
- FR-005: `POST /v1/conversations` MUST create a
  conversation object and its backend session, accept
  optional initial `items` (at most 20) and `metadata`
  (at most 16 pairs, bounded lengths), and return the
  OpenAI conversation shape. Initial items forward as
  the first turn input only when a response binds;
  creating a conversation alone sends no turn.
  (Q-004 decides the exact initial-items semantics.)
- FR-006: `GET /v1/conversations/{id}` MUST return
  the conversation object. `DELETE
/v1/conversations/{id}` MUST drop the routing entry
  and close the backend session through the background
  queue under the model purge strategy, then return
  the OpenAI deleted shape. A session-bound, title, or
  default model conversation MUST only unmap on
  delete: the bound session is not the shim's to close.
- FR-007: Routing IDs MUST be opaque and unguessable:
  `conv_` and `resp_` plus at least 128 bits of
  randomness. The map MUST key ownership by a hash of
  the presenting token, never the token itself, and
  MUST store no message content.
- FR-008: Concurrent turns on one conversation MUST
  serialize per conversation. A turn that waits past
  the reply wait bound MUST fail with a named 429.
  Turns on different conversations stay parallel.
  (Q-002 ratifies serialize over immediate 409.)
- FR-009: Live correlated sessions MUST be capped per
  token scope, default 32, configurable by
  environment. Past the cap, creating a conversation
  MUST fail with a named 429. Evicting a live
  conversation silently is prohibited. (Q-003.)
- FR-010: A correlated session idle past the TTL,
  default one hour, configurable by environment, MUST
  close through the background queue under the model
  purge strategy and drop its routing entries. The
  TTL aligns with the orphan sweep age bound.
  (Q-003.)
- FR-011: For a volatile model, the correlated
  session lives until delete, expiry, or cap refusal,
  and the model purge strategy (archive or delete)
  applies at close. The declared model prompt applies
  on the first turn of the conversation only.
  `instructions` applies per request and is not
  inherited through chaining, matching OpenAI.
  (Q-005.)
- FR-012: For a session-bound, title, or default
  model, a conversation MUST bind the model session
  without creating or closing it. Two conversations
  on one bound session serialize against each other,
  because the transcript is shared. (Q-006.)
- FR-013: `store: false` MUST run one volatile
  session per request under the model purge strategy,
  MUST return an ID that does not chain, and MUST
  reject `conversation` and `previous_response_id`.
- FR-014: Streaming MUST emit the typed event
  sequence of hypothesis 2 with increasing
  `sequence_number`, SSE framing, and a terminal
  `response.completed` or `response.failed` event. A
  mid-stream backend failure MUST emit `response.failed`
  with the named error, never a truncated silent close.
- FR-015: Input items MUST accept `message` items with
  `system`, `developer`, `user`, and `assistant`
  roles, `input_text` and `input_image` content parts
  under the existing image bounds, and
  `function_call_output` items. Unsupported item types
  and hosted tool types MUST be a named 400 naming the
  type.
- FR-016: Output MUST carry a `message` item with
  `output_text` content, or `function_call` items from
  the existing tool protocol. `usage` MUST report zero
  token counts, because the backend reports none; the
  documentation states this plainly. (Q-007.)
- FR-017: Errors MUST use the OpenAI error shape
  `{error: {message, type, param, code}}` with stable
  codes: `conversation_not_found`,
  `previous_response_not_found`,
  `mutually_exclusive_parameters`, `model_mismatch`,
  `conversation_busy`, `conversation_limit`, and the
  existing auth and model codes unchanged.
- FR-018: The background lifecycle queue, the retry
  classification, and the volatile registry behavior
  MUST NOT change. Correlated session rename and close
  drain through the background queue. Session start
  stays foreground and direct.
- FR-019: The routing map MUST live in memory only in
  this cycle. A restart drops it; pre-restart IDs
  answer `conversation_not_found` or
  `previous_response_not_found`; leftover sessions
  close through the orphan sweep by the
  `limen-responses-` title prefix. (Q-001 decides
  whether persistence is required instead.)
- FR-020: Logs MUST carry only IDs, model names,
  counts, and timings, never message content, per the
  constitution. Conversation and response IDs are
  safe to log; session IDs already log today.

### Key Entities

- **Conversation**: a shim-issued `conv_` ID, the
  bound model name, the backend session ID, the owning
  token hash, metadata, creation and last-turn times,
  and a per-conversation turn lock.
- **Response record**: a shim-issued `resp_` ID
  pointing at its conversation, so chaining resolves
  to the same session. The record holds no content.
- **Routing map**: the in-memory index of
  conversations and response records, with cap and
  TTL enforcement.

## Success Criteria

- SC-001: A chained multi-turn client starts one
  backend session per conversation, measured in logs
  as one `session_start` per conversation across at
  least ten turns.
- SC-002: Under a parallel run comparable to the
  2026-12-21 burst, foreground `session_start`
  failures per client request fall by at least the
  turns-per-conversation factor, and no new error
  class appears.
- SC-003: Standard OpenAI SDK calls for create
  response, chain by `previous_response_id`, create
  conversation, bind, stream, and delete succeed
  unmodified against the shim.
- SC-004: No correlated session survives delete,
  expiry, or restart plus sweep: the session list
  returns to its pre-test size.
- SC-005: Completions, audio, and images behavior is
  unchanged: the existing test suite passes without
  modification to its assertions.

## Ratified Questions

- Q-001: In-memory routing map with restart loss
  (FR-019), or persisted map in the state directory?
  Recommendation: in-memory this cycle. Persistence
  adds a state file holding session IDs and token
  hashes, a migration surface, and stale-entry
  reconciliation, for a restart window the sweep
  already cleans. Clients re-create conversations
  after a named 404.
- Q-002: Serialize concurrent turns per conversation
  with a bounded wait (FR-008), or immediate 409?
  Recommendation: serialize. OpenAI conversation
  semantics are sequential; a 409 pushes retry logic
  into every client, and parallel distinct
  conversations keep full throughput.
- Q-003: Cap 32 live conversations per token and idle
  TTL one hour, both environment-configurable
  (FR-009, FR-010)? Recommendation: yes. The cap
  bounds session sprawl from a leaking client; the
  TTL matches the sweep bound, so expiry and sweep
  agree.
- Q-004: Initial `items` on conversation creation:
  hold them and prepend to the first bound response,
  or send them as an immediate first turn at creation?
  Recommendation: hold and prepend. Creation then
  costs no turn, and a conversation created but never
  used closes empty at expiry. Holding items means
  the map stores input content until first use, which
  Q-001 and the constitution amendment must cover; the
  alternative stores nothing but spends a turn.
- Q-005: Declared model prompt on the first turn only
  (FR-011), or repeated every turn as completions
  does per request? Recommendation: first turn only.
  The session transcript retains it; repeating it
  pollutes every turn and grows the transcript.
- Q-006: Session-bound, title, and default models
  accept conversations bound to the shared session
  (FR-012), or refuse with a named 400 because the
  transcript is shared with other surfaces?
  Recommendation: accept and serialize. Refusing
  breaks the default model, which is the zero-config
  surface standard clients reach first.
- Q-007: `usage` zero counts (FR-016), or omit the
  field? Recommendation: zero counts with documented
  meaning. SDKs type the field as present; omitting
  it breaks strict parsers.
- Q-008: Scope of conversation item endpoints
  (`GET/POST /v1/conversations/{id}/items`, item
  delete) and response retrieval
  (`GET/DELETE /v1/responses/{id}`): in this cycle, or
  deferred? Recommendation: defer. The map holds no
  content, so item listing would need backend history
  translation; no known client in the rollout needs
  it. Create, get, delete conversation and create
  response cover the chaining contract.
