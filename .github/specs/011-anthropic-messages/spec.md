# Feature Specification: Anthropic Messages

**Feature Branch**: `feat/011-anthropic-messages`

**Created**: 2026-12-20

**Status**: Ratified by the owner on 2026-12-20, under the
direction that Limen becomes a standard-API shim layer on
top of Muse, one surface per cycle. The mapping
decisions below are settled with it.

**Input**: Owner direction, 2026-12-20. Add
`POST /v1/messages` in the Anthropic Messages shape on
the same model resolution, token scope, session
strategies, prompt injection, and generic client as chat
completions.

## Hypothesis Challenge

The request rests on one hypothesis: the Anthropic shape
is a translation layer over the existing completion
pipeline, not a second pipeline. The code confirms it
with named losses.

What maps losslessly:

- `system` (string or text blocks) becomes the leading
  system line of the flattened prompt, exactly where an
  OpenAI system message lands.
- User and assistant text blocks become the same
  `role: text` lines. The incremental tail rule (only
  what follows the last assistant message) and the
  volatile full-history rule apply unchanged, because
  translation produces the internal message list first.
- `tool_use` blocks in assistant history and
  `tool_result` blocks in user history become the same
  internal tool-call and tool-result lines the OpenAI
  surface renders, labelled by tool name.
- A base64 image block in the latest user message
  becomes the same validated image input (JPEG, PNG,
  GIF, WebP, 2 MiB, one per request).
- Tools (`name`, `description`, `input_schema`) become
  the same prompt-injected tool definitions;
  `tool_choice` auto, any, tool, and none map to auto,
  required, named, and none. A parsed call becomes a
  `tool_use` content block with `stop_reason: tool_use`.
- Streaming text deltas are real subscription deltas,
  re-framed as Anthropic SSE events. Tool streaming
  stays buffered, like the OpenAI path: live deltas
  would leak the tool_calls JSON as text.
- Model resolution, token scope, declared-model prompt
  injection, volatile creation and close, title
  resolution, and mark-seen are the shared code paths.

What does not map, stated plainly:

- Usage numbers: the backend reports no token counts.
  `usage` answers zeros, as the OpenAI surface does.
  Inventing counts would be a lie clients bill against.
- `max_tokens` is required by the Anthropic shape and
  validated, but nothing enforces it: the backend has
  no output bound to pass it to. `temperature`, `top_p`,
  `top_k`, and `stop_sequences` are accepted and
  ignored for the same reason. Documentation says so.
- Stop reasons: only `end_turn` and `tool_use` exist.
  There is no `max_tokens` or `stop_sequence` signal
  from the backend to report.
- Remote image URLs: the image path takes bytes only.
  A `url` image source is a named 400, like the OpenAI
  surface. Document sources and other block types are
  named 400s, never silently dropped.
- Thinking blocks, citations, and cache control have no
  backend counterpart. Cache control fields are ignored;
  thinking content in history is a named 400.

## User Scenarios & Testing

### User Story 1 - One message turn (Priority: P1)

An Anthropic client posts `model`, `max_tokens`, and
`messages` to `/v1/messages` and receives a message
object: `id`, `type: message`, `role: assistant`, the
lowercase model, one text content block,
`stop_reason: end_turn`, and zero usage.

**Independent Test**: post one turn per model kind and
confirm the object shape and the prompt the turn
carries, system line first.

### User Story 2 - Streaming events (Priority: P1)

With `stream: true` the client receives the Anthropic
SSE sequence: `message_start`, `content_block_start`,
`content_block_delta` with `text_delta` events,
`content_block_stop`, `message_delta` with the stop
reason, `message_stop`. A mid-stream failure after
events reached the client is an `error` event.

**Independent Test**: stream one turn over the fake
subscription and confirm the event order and payloads;
stream a tool turn and confirm the buffered sequence
carries a `tool_use` block with an `input_json_delta`.

### User Story 3 - Tools round trip (Priority: P1)

Tools and `tool_choice` inject as on the OpenAI
surface. A tool reply returns `tool_use` blocks and
`stop_reason: tool_use`. The follow-up request carries
`tool_result` blocks, rendered as labelled prompt lines
in the incremental tail.

**Independent Test**: one tool turn, then the result
turn; confirm both prompt shapes and both responses.

### User Story 4 - Auth and errors in Anthropic shape (Priority: P1)

`x-api-key` and `Authorization: Bearer` both
authenticate against the same tokens and scopes.
`anthropic-version` is accepted with any value.
Failures answer the Anthropic error shape with named
types: `authentication_error`, `permission_error`,
`not_found_error`, `invalid_request_error`, `api_error`.

**Independent Test**: run the completions auth and model
cases against `/v1/messages` and compare statuses and
error types.

### Edge Cases

- Missing or non-positive `max_tokens`: named 400.
- Missing or empty `messages`, a role other than user
  or assistant, an unknown content block type: named
  400, nothing reaches the service.
- An image block outside the latest user message is
  history text only; the image is not re-sent, matching
  the OpenAI surface.
- An omitted model resolves by the shared precedence:
  single reachable model, then default.
- A failure before the first stream event is a JSON
  error response, never a half-open event stream.

## Requirements

### Functional Requirements

- **FR-001**: `POST /v1/messages` MUST accept the
  Anthropic body shape and answer a message object.
- **FR-002**: Auth MUST accept `x-api-key` and Bearer
  against the same tokens and scopes as completions.
- **FR-003**: Model resolution MUST match completions:
  explicit lowercase case-insensitive, omitted-model
  precedence, scoped-out denial, unknown name 404.
- **FR-004**: Session strategies, declared-model prompt
  injection, incremental tail, and volatile full
  history MUST be the shared completion behaviour.
- **FR-005**: `system`, text blocks, `tool_use` and
  `tool_result` history, and base64 image blocks MUST
  translate to the internal message list. Unknown block
  types and remote image URLs MUST be named 400s.
- **FR-006**: Tools and `tool_choice` (auto, any, tool,
  none) MUST inject as on the OpenAI surface; parsed
  calls MUST answer as `tool_use` blocks with
  `stop_reason: tool_use`.
- **FR-007**: Streaming MUST emit the Anthropic SSE
  event sequence with real text deltas; tool streaming
  MUST stay buffered with an `input_json_delta`.
- **FR-008**: Errors MUST use the Anthropic error shape
  with named types. `anthropic-version` MUST be
  accepted with any value.
- **FR-009**: `max_tokens` MUST be required and
  positive, and documented as unenforced. Sampling
  fields MUST be accepted and ignored, documented.
  Usage MUST answer zeros.
- **FR-010**: Documentation MUST describe the current
  surface only, with an example request and the mapping
  losses stated. The capabilities matrix is unchanged:
  no operation row changes.

### Key Entities

- **Translated request**: the internal OpenAI-shaped
  body the shared pipeline runs, built from the
  Anthropic body before any session work.
- **Surface**: which response and error shape the shared
  turn pipeline answers in.

## Success Criteria

- **SC-001**: A message turn returns the message object
  with text block, `end_turn`, lowercase model, zero
  usage; the prompt carries system first.
- **SC-002**: Streaming emits the six-event sequence in
  order; a tool stream carries the buffered `tool_use`
  block; a pre-event failure is a JSON error.
- **SC-003**: The tool round trip works: `tool_use`
  out, `tool_result` back as a labelled tail line.
- **SC-004**: Auth, scope, omitted-model, unknown-model,
  and validation answers match the named shapes.
- **SC-005**: Coverage stays at or above the gate and
  CI is green on the exact branch head before the pull
  request opens.

## Settled Questions

- **Q-001, usage**: zeros. No counts exist to report.
- **Q-002, max_tokens and sampling**: validated or
  accepted, never enforced, documented as such.
- **Q-003, decision record**: no new MADR. The surface
  is a translation over decision 0006 routing; this
  specification records the mapping.
- **Q-004, auth failure status**: 401
  `authentication_error` for a bad or missing key, 403
  `permission_error` for a model outside the scope,
  matching Anthropic client expectations.

## Out of Scope

- The count-tokens endpoint. No counts exist.
- Batches, files, and model retrieve endpoints.
- Thinking, citations, prompt caching semantics.
