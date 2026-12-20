# Feature Specification: Audio Speech

**Feature Branch**: `feat/010-audio-speech`

**Created**: 2026-12-20

**Status**: Ratified by the owner on 2026-12-20, under the
direction that Limen becomes a standard-API shim layer on
top of Muse, one surface per cycle. The gadget-only
candidate, the accepted-and-ignored `voice` and `speed`,
and the model-as-addressing rule are settled with it.

**Input**: Owner direction, 2026-12-20. Add
`POST /v1/audio/speech` in the OpenAI shape: `model`,
`input`, `voice`, `response_format`, `speed` in, raw audio
bytes out. Auth and model resolution match completions
exactly. The operation joins the generic client registry
with the gadget adapter as its only candidate.

## Hypothesis Challenge

The request rests on four hypotheses. Live evidence and
the pinned SDK source confirm three and reject one.

Hypothesis 1: the gadget service can speak arbitrary text
without a chat turn. Confirmed live on 2026-12-19.

- `POST /api/gadget/voice/speak` on the Noise service
  "gadget", under the gadget credential, with body
  `{"text": ..., "format": "mp3"|"pcm16", "stream": true}`
  answers an audio stream: `audio/mpeg` for mp3,
  `audio/L16;rate=24000;channels=1` for pcm16.
- The text reaches no chat: no turn lands in any
  conversation. Speech is therefore not a session
  operation, and the model choice cannot change what is
  spoken.

Hypothesis 2: the pinned SDK can carry that call with a
small patch. Confirmed by the SDK source at the pinned
commit, with one bound.

- `LinkSession.request` accepts a `service` argument, but
  it buffers the whole reply and JSON-decodes it. Binary
  audio does not survive it.
- `stream_http` streams raw bytes, but it has no service
  parameter: it always addresses the daemon service. The
  transport below it, `encrypt_http_request`, already
  accepts a service, and so does the reset frame. One
  parameter threaded through `stream_http` closes the
  gap, defaulting to the daemon so existing callers keep
  their exact behaviour.
- The service socket answers one line per request, so
  the speak op collects the audio and returns it base64
  in that line. Collection is bounded: 16 MiB of audio,
  past which the op answers a named error instead of
  growing without limit. The bound sits past what the
  4096-character input limit can speak in either format
  at normal pace, and the stream buffer bound matches it.

Hypothesis 3: the web adapter can serve speech too.
Rejected as unproven.

- A daemon `voice.speak` route (`POST /api/voice/speak`)
  is listed in the endpoint census, but it was never
  proven live, and the web credential scopes for it are
  unknown.
- Building a candidate on an unproven route would put a
  silent failure behind the registry's degradation
  promise. The operation therefore declares the gadget
  adapter as its only candidate, and the capabilities
  matrix states web speech as Unavailable. A later cycle
  can add the candidate when the route is proven.

Hypothesis 4: OpenAI speech fields map onto the backend
without lying. Confirmed with two honest exceptions.

- `input` and `response_format` map directly: mp3 is
  the default, pcm maps to the gadget pcm16 stream, and
  the OpenAI 4096-character input bound applies.
- `voice` cannot map: the backend speaks with the
  configured Muse voice, and no voice selection exists
  on the route. `speed` cannot map either. Rejecting
  either field would break every standard client, which
  always sends a voice, for no gain. Both are accepted
  with any value and ignored, and the documentation
  states that plainly instead of implying a choice.

## User Scenarios & Testing

### User Story 1 - Speak text as mp3 (Priority: P1)

A client posts `{"model": ..., "input": "hello"}` to
`/v1/audio/speech` and receives mp3 bytes with content
type `audio/mpeg`. No turn appears in any conversation,
and no session starts, whatever model was named.

**Why this priority**: speech output is the surface this
cycle exists for.

**Independent Test**: post one speech request per model
kind and confirm audio bytes out, the speak socket op
sent once, and no turn sent.

**Acceptance Scenarios**:

1. **Given** a valid request with no `response_format`,
   **When** speech runs, **Then** the answer is 200,
   `audio/mpeg`, and the raw audio bytes.
2. **Given** a volatile, title, or session model,
   **When** speech runs, **Then** it serves identically
   and creates no session.
3. **Given** a backend refusal, **When** speech runs,
   **Then** the answer is 502 with the named cause, never
   empty audio.

---

### User Story 2 - PCM and format errors (Priority: P1)

A client asks for `response_format: "pcm"` and receives
raw PCM with content type
`audio/L16;rate=24000;channels=1`. A client asking for
opus, wav, or any other format gets a named 400 that
states the supported pair.

**Why this priority**: pcm is the format streaming
clients consume; the rest must fail loudly, not silently
return mp3 under a false content type.

**Independent Test**: request pcm and each unsupported
format; confirm the content type and the named errors.

**Acceptance Scenarios**:

1. **Given** `response_format: "pcm"`, **When** speech
   runs, **Then** the gadget format is pcm16 and the
   content type names rate and channels.
2. **Given** any other format value, **When** speech
   runs, **Then** the answer is 400
   `unsupported_response_format` with `param` set, and
   nothing reaches the service.

---

### User Story 3 - Auth and model resolution match completions (Priority: P1)

The endpoint reads the same keys and the same model
rules as completions: explicit names match
case-insensitively, an omitted model resolves by the
single-reachable then default precedence, a model
outside the token scope is denied, and an unknown name
is 404 `model_not_found`.

**Why this priority**: one addressing scheme across
surfaces is the point of the generic client; a second
rule set for speech would drift.

**Independent Test**: run the completions auth and model
cases against the speech endpoint and compare answers.

**Acceptance Scenarios**:

1. **Given** no key where keys are configured, **When**
   speech runs, **Then** the answer is the same denial
   completions gives.
2. **Given** a token scoped to one model and no model
   field, **When** speech runs, **Then** that model
   serves it.
3. **Given** a model outside the token scope, **When**
   speech runs, **Then** the answer is 403; given an
   unknown model, 404 `model_not_found`.

---

### User Story 4 - Input bound, voice and speed ignored (Priority: P2)

`input` must be a non-empty string of at most 4096
characters; each violation is a named 400. Any `voice`
and any `speed` value is accepted and ignored, as the
documentation states.

**Why this priority**: the bound keeps one request from
holding the service; the ignored fields keep standard
clients working.

**Independent Test**: post empty, missing, oversized,
and at-bound inputs, plus arbitrary voice and speed
values, and confirm each answer.

**Acceptance Scenarios**:

1. **Given** a missing, empty, or non-string `input`,
   **When** speech runs, **Then** the answer is 400
   `invalid_input`.
2. **Given** an input past 4096 characters, **When**
   speech runs, **Then** the answer is 400
   `input_too_long`; exactly 4096 speaks.
3. **Given** any `voice` or `speed`, **When** speech
   runs, **Then** it serves with the configured voice
   and the fields change nothing.

### Edge Cases

- The backend answers 200 with no audio, or audio past
  the 16 MiB collection bound. The socket op answers a
  named error and the endpoint answers 502; empty audio
  is never a success.
- The gadget service is not connected. The op answers
  the same not-connected error shape as other socket
  ops, and the endpoint answers 502.
- The request body is not a JSON object. The answer is
  the same invalid-JSON 400 completions gives.
- An omitted model under a token reaching several
  declared models and not the default gets the same
  named 400 as completions.
- `response_format` is absent or null: mp3. It is a
  non-string: the named unsupported-format 400.

## Requirements

### Functional Requirements

- **FR-001**: `POST /v1/audio/speech` MUST accept the
  OpenAI body shape (`model`, `input`, `voice`,
  `response_format`, `speed`) and answer raw audio
  bytes on success.
- **FR-002**: Auth MUST match completions exactly: the
  same bearer keys, the same denial, the same scopes.
- **FR-003**: Model resolution MUST match completions
  exactly: explicit lowercase case-insensitive matching,
  omitted-model precedence (single reachable, then
  default), scoped-out denial, unknown name 404
  `model_not_found`.
- **FR-004**: The model choice MUST NOT create, resolve,
  or touch a session. Volatile, title, and session
  models MUST serve speech identically, because the
  speak text reaches no chat.
- **FR-005**: `input` MUST be a required non-empty
  string of at most 4096 characters. Violations MUST
  answer named 400 errors in the OpenAI error shape.
- **FR-006**: `response_format` MUST default to mp3 and
  accept pcm, answered as
  `audio/L16;rate=24000;channels=1`. Mp3 answers
  `audio/mpeg`. Every other value MUST answer a named
  400 `unsupported_response_format`.
- **FR-007**: `voice` and `speed` MUST be accepted with
  any value and ignored. Documentation MUST state that
  the backend uses the configured Muse voice.
- **FR-008**: The operation MUST join the generic client
  registry as audio speech with the gadget adapter as
  its only candidate. The capabilities matrix MUST list
  it: gadget Supported, web Unavailable, both Supported
  through the gadget.
- **FR-009**: The service patch MUST give `stream_http`
  a `service` parameter passed to
  `encrypt_http_request` and to the reset frame,
  defaulting to the daemon service.
- **FR-010**: The service patch MUST add the `speak`
  socket op: it streams `POST /api/gadget/voice/speak`
  with `{text, format, stream: true}` on the gadget
  service, collects the audio bounded at 16 MiB, and
  answers `{ok, audio_base64, content_type}` or a named
  error with the refusal status. It MUST never raise.
- **FR-011**: Backend and transport failures MUST answer
  502 with a named cause. Empty or undecodable audio
  MUST never answer as success.
- **FR-012**: Logs MUST carry model, format, and lengths
  only, never the input text.
- **FR-013**: Documentation MUST describe the current
  surface only: the endpoint, the formats, the ignored
  fields, and the no-session rule.

### Key Entities

- **Audio speech operation**: one registry row, gadget
  candidate only, degradation stated as explicit failure.
- **Speak socket op**: `{op: "speak", text, format}` in,
  one line with base64 audio or a named error out.
- **Gadget format**: mp3 or pcm16 on the speak route;
  the OpenAI pcm name maps to pcm16 at the HTTP layer.

## Success Criteria

### Measurable Outcomes

- **SC-001**: A speech request returns mp3 bytes with
  `audio/mpeg`, and the speak op is the only socket
  traffic: no turn, no session.
- **SC-002**: pcm returns the L16 content type; every
  other format is the named 400 and reaches nothing.
- **SC-003**: Auth, scope, omitted-model, unknown-model,
  and scoped-out answers match completions case for
  case.
- **SC-004**: Input violations are named 400s; the
  4096-character bound is exact; voice and speed change
  nothing.
- **SC-005**: A backend refusal, empty audio, and
  oversized audio each fail named, never as empty
  success.
- **SC-006**: The registry and the capabilities matrix
  agree, checked by the existing docs test.
- **SC-007**: Unit coverage stays at or above the
  constitution gate, and CI is green on the exact
  branch head before the pull request opens.

## Settled Questions

- **Q-001, web candidate**: none. The daemon speak route
  is listed but unproven; speech declares the gadget
  candidate only until a live proof exists. Ratified
  2026-12-20.
- **Q-002, voice and speed**: accepted with any value
  and ignored, documented as such. Rejecting them breaks
  standard clients; honouring them is impossible on the
  route. Ratified 2026-12-20.
- **Q-003, decision record**: no new MADR. The registry
  pattern is decision 0006; the candidate choice is
  forced by the live evidence, not a new architecture
  decision. This specification records it.
- **Q-004, bounds**: input 4096 characters, collected
  audio 16 MiB. Both fail named, never truncated.

## Out of Scope

- Audio transcription and audio input. Later cycles.
- A chunked streaming speech response. The answer is
  one collected body, like the OpenAI endpoint.
- Voice selection and speed control. The route offers
  neither.
- The daemon speak route and a web candidate. Unproven;
  see Q-001.
