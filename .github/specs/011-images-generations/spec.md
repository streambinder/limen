# Feature Specification: Images Generations

**Feature Branch**: `feat/011-images-generations`

**Created**: 2026-12-21

**Status**: Ratified by the owner on 2026-12-21, under the
direction that Limen becomes a standard-API shim layer on
top of Muse, one surface per cycle. The b64_json-only
answer, the volatile-delete session, and the honest
`n` and `size` mapping are settled with it. An earlier
cycle 011 attempt on another surface was abandoned by
the owner; this cycle reuses the number.

**Input**: Owner direction, 2026-12-21. Add
`POST /v1/images/generations` in the OpenAI shape:
`model`, `prompt`, `n`, `size`, `response_format` in,
a `data` array of `b64_json` images out. Auth and model
resolution match completions exactly. Generation runs
in a volatile session per request, whatever channel the
model binds to, and the session is deleted after the
harvest.

## Hypothesis Challenge

The request rests on three hypotheses. A live probe on
2026-12-21 (probe P5 of the endpoint census) confirms
all three.

Hypothesis 1: an image turn leaves a media reference the
shim can find. Confirmed live.

- A fresh session image turn answers text only through
  the completions surface: the generated image is not in
  the reply text.
- The session history carries it instead: events
  `message.user`, two `message.assistant`, and
  `delta.presentation`. The reference appears as
  `sandbox://workspace/blob:<uuid>` with a media type,
  `width`, `height`, and `byte_len`, and as the plain
  path form `workspace/blob:<uuid>`.

Hypothesis 2: the bytes are fetchable with the web
credential. Confirmed live, three routes.

- `POST /fs/read` with `{path, offset, len}` answers
  `data_base64`, `eof`, `len`, `offset`, `path`, and
  `read_only`, with the full image bytes. The offset
  and `eof` fields give a paging contract.
- `GET /media/raw/<path>` answers the same bytes, and
  `GET /fs/thumbnail/<path>` answers a smaller JPEG.
  The harvest uses `fs.read`: it pages, it needs no
  path escaping, and its reply shape is explicit.
- The gadget credential cannot run `fs.read` (scope
  denial, census). The harvest is a web-only operation,
  like the session lifecycle it rides beside.

Hypothesis 3: OpenAI image fields map onto the backend
without lying. Confirmed with honest exceptions.

- `prompt` maps directly: it becomes the generation
  instruction of one turn.
- `n` and `size` cannot be enforced. The backend
  generates what it generates. Both are conveyed in the
  prompt text, `n` as an exact count request and `size`
  as a dimension request, and the documentation states
  they are requests, not guarantees. The answer carries
  the images actually harvested, at most `n`, at least
  one or the request fails named.
- `response_format: "url"` cannot map without a
  retention store and a serving surface of its own. That
  is more surface than this cycle earns: bytes in the
  answer need no store, no expiry, and no second auth
  decision. `b64_json` is the only format; an omitted
  format defaults to it, and an explicit `url` is a
  named 400. The deviation from the OpenAI default is
  documented plainly.
- `quality`, `style`, `background`, `output_format`,
  `moderation`, and `user` have no backend counterpart.
  They are accepted with any value and ignored, as
  `voice` is on speech, and the documentation states
  that the returned bytes are in the backend format.

## User Scenarios & Testing

### User Story 1 - Generate one image (Priority: P1)

A client posts `{"model": ..., "prompt": "a red
bicycle"}` to `/v1/images/generations` and receives
`{"created": ..., "data": [{"b64_json": ...}]}`. The
generation ran in a fresh volatile session that no
longer exists when the answer returns.

**Why this priority**: image generation is the surface
this cycle exists for.

**Independent Test**: post one generation request per
model kind and confirm image bytes out, the volatile
session created and deleted, and no turn in the bound
session of a session or title model.

**Acceptance Scenarios**:

1. **Given** a valid request, **When** generation runs,
   **Then** the answer is 200 with one `b64_json` entry
   holding the harvested bytes.
2. **Given** a default, session, title, or volatile
   model, **When** generation runs, **Then** it always
   runs in a fresh volatile session, deleted after the
   harvest, and the bound session sees no turn.
3. **Given** a turn that produces no image, **When**
   generation runs, **Then** the answer is 502 with a
   named cause, never an empty `data` array.

---

### User Story 2 - Count, size, and format honesty (Priority: P1)

A client asks for `n: 2` and a `size`; the prompt
carries both requests and the answer carries the
images harvested, at most two. A client asking for
`response_format: "url"` gets a named 400 that states
`b64_json` is the supported format.

**Why this priority**: a standard client must learn
the real contract from the answer, not from a silent
substitution.

**Independent Test**: request `n` values in and out of
bound, a size, and each response format; confirm the
prompt text, the data length cap, and the named
errors.

**Acceptance Scenarios**:

1. **Given** `n` between 1 and 4, **When** generation
   runs, **Then** the prompt asks for exactly that many
   images and the answer holds at most that many.
2. **Given** `n` outside 1 to 4 or not an integer,
   **When** generation runs, **Then** the answer is a
   named 400 and nothing reaches the service.
3. **Given** a `size` string, **When** generation runs,
   **Then** the prompt carries the dimension request;
   the documentation states the result size is not
   guaranteed.
4. **Given** `response_format: "url"` or any value but
   `b64_json`, **When** generation runs, **Then** the
   answer is a named 400; an omitted format defaults to
   `b64_json`.

---

### User Story 3 - Auth and model resolution match completions (Priority: P1)

The endpoint reads the same keys and the same model
rules as completions: explicit names match
case-insensitively, an omitted model resolves by the
single-reachable then default precedence, a model
outside the token scope is denied, and an unknown name
is 404 `model_not_found`. A declared model prompt, when
configured, precedes the generation instruction as on
completions.

**Why this priority**: one addressing scheme across
surfaces is the point of the generic client.

**Independent Test**: run the completions auth and
model cases against the images endpoint and compare
answers.

**Acceptance Scenarios**:

1. **Given** no key where keys are configured, **When**
   generation runs, **Then** the answer is the same
   denial completions gives.
2. **Given** a token scoped to one model and no model
   field, **When** generation runs, **Then** that model
   serves it.
3. **Given** a model outside the token scope, **When**
   generation runs, **Then** the answer is 403; given
   an unknown model, 404 `model_not_found`.

---

### User Story 4 - Bounds and failure names (Priority: P2)

`prompt` is a required non-empty string of at most
4000 characters. The generation turn waits at most the
reply wait bound, 600 seconds at most. The harvest
polls history for at most 30 seconds past the turn and
pages `fs.read` at 8 MiB per page, at most 32 MiB per
image. Every bound fails named, never truncated.

**Why this priority**: one request must not hold the
service or the shim without a bound, and a client must
tell a timeout from a refusal.

**Independent Test**: post empty, missing, and
oversized prompts; script a history with no reference,
a multi-page `fs.read`, and an oversized image;
confirm each named answer.

**Acceptance Scenarios**:

1. **Given** a missing, empty, or non-string `prompt`,
   **When** generation runs, **Then** the answer is 400
   `invalid_prompt`; past 4000 characters, 400
   `prompt_too_long`.
2. **Given** no media reference in history after the
   poll bound, **When** generation runs, **Then** the
   answer is 502 naming the missing image.
3. **Given** an image past 32 MiB, **When** the harvest
   pages it, **Then** the answer is 502 naming the
   bound, and the session is still deleted.
4. **Given** no web credential, **When** generation
   runs, **Then** the answer is the explicit
   missing-credential error and no turn is sent.

### Edge Cases

- The history carries the same image under several
  reference forms. The harvest deduplicates by blob ID
  and fetches each image once.
- The history carries a non-image reference, or a
  remote URL reference. Both are skipped: only
  `workspace/blob:` paths with an image media type, when a
  media type is present, are harvested.
- The presentation event lands after the reply text.
  The harvest polls history until a reference appears
  or the 30-second bound passes.
- The turn fails or the harvest fails. The volatile
  session is deleted either way; a close failure logs
  and never replaces the answer.
- The request body is not a JSON object. The answer is
  the same invalid-JSON 400 completions gives.

## Requirements

### Functional Requirements

- **FR-001**: `POST /v1/images/generations` MUST accept
  the OpenAI body shape (`model`, `prompt`, `n`,
  `size`, `response_format`) and answer `created` plus
  a `data` array of `b64_json` entries on success.
- **FR-002**: Auth MUST match completions exactly: the
  same bearer keys, the same denial, the same scopes.
- **FR-003**: Model resolution MUST match completions
  exactly: explicit lowercase case-insensitive matching,
  omitted-model precedence (single reachable, then
  default), scoped-out denial, unknown name 404
  `model_not_found`.
- **FR-004**: Generation MUST run in a fresh volatile
  session per request, whatever channel the model binds
  to, and the session MUST be deleted after the harvest
  on every exit. A declared model prompt MUST precede
  the generation instruction.
- **FR-005**: `prompt` MUST be a required non-empty
  string of at most 4000 characters. Violations MUST
  answer named 400 errors in the OpenAI error shape.
- **FR-006**: `n` MUST default to 1 and accept integers
  1 to 4. The prompt MUST ask for exactly `n` images.
  The answer MUST hold at most `n` images and at least
  one, else a named 502. Other `n` values MUST answer
  a named 400.
- **FR-007**: `size` MUST be accepted as a string of at
  most 32 characters and conveyed in the prompt as a
  dimension request. Documentation MUST state the
  result size is not guaranteed.
- **FR-008**: `response_format` MUST default to
  `b64_json` and accept only `b64_json`. Every other
  value, `url` included, MUST answer a named 400
  `unsupported_response_format`.
- **FR-009**: `quality`, `style`, `background`,
  `output_format`, `moderation`, and `user` MUST be
  accepted with any value and ignored. Documentation
  MUST state the bytes are in the backend format.
- **FR-010**: The harvest MUST read the volatile
  session history over the web adapter, extract
  `workspace/blob:` media references deduplicated by
  blob ID, and fetch bytes through `POST /fs/read`
  paging by offset until `eof`. Pages are 8 MiB; one
  image is at most 32 MiB.
- **FR-011**: The operation MUST join the generic client
  registry as media harvest with the web adapter as its
  only candidate. The capabilities matrix MUST list it:
  gadget Unavailable, web Supported, both Supported
  through the web.
- **FR-012**: Bounds MUST fail named: the turn wait
  bound (the reply wait bound, 600 seconds at most),
  the 30-second history poll, the per-image byte bound.
  Backend and transport failures MUST answer 502 with a
  named cause. An empty `data` array MUST never answer
  as success.
- **FR-013**: Logs MUST carry model, `n`, size, and
  lengths only, never the prompt text.
- **FR-014**: Documentation MUST describe the current
  surface only: the endpoint, the `b64_json` contract,
  the volatile-delete session, the honest `n` and
  `size` mapping, the ignored fields, and the web
  credential requirement.

### Key Entities

- **Media harvest operation**: one registry row, web
  candidate only, degradation stated as explicit
  failure.
- **Media reference**: a `workspace/blob:<uuid>` path
  extracted from history, with a media type and dimensions when
  the event carries them.
- **Generation prompt**: the instruction text built
  from `prompt`, `n`, and `size`, behind the declared
  model prompt when one is configured.

## Success Criteria

### Measurable Outcomes

- **SC-001**: A generation request returns `b64_json`
  bytes that decode to the harvested image, and the
  volatile session is created and deleted around it.
- **SC-002**: `n` bounds the answer length and rides
  the prompt; `size` rides the prompt; `url` and every
  other format is the named 400 and reaches nothing.
- **SC-003**: Auth, scope, omitted-model, unknown-model,
  and scoped-out answers match completions case for
  case.
- **SC-004**: Prompt violations are named 400s; the
  4000-character bound is exact; ignored fields change
  nothing.
- **SC-005**: No reference, an oversized image, a
  backend refusal, and a missing web credential each
  fail named, and the session is deleted on every exit
  past creation.
- **SC-006**: The registry and the capabilities matrix
  agree, checked by the existing docs test.
- **SC-007**: Unit coverage stays at or above the
  constitution gate, and CI is green on the exact
  branch head before the pull request opens.

## Settled Questions

- **Q-001, URL format**: not served. A URL answer needs
  a retention store, an expiry rule, and a serving
  surface with its own auth decision. `b64_json` needs
  none of it. An explicit URL value is a named 400 and an
  omitted format defaults to `b64_json`, a documented
  deviation from the OpenAI default. Ratified
  2026-12-21.
- **Q-002, session channel**: always volatile, always
  deleted. The bound session of a session or title
  model never sees generation turns, and no generated
  session survives the request. Ratified 2026-12-21.
- **Q-003, decision record**: no new MADR. The registry
  pattern is decision 0006; the candidate choice is
  forced by the live evidence, not a new architecture
  decision. This specification records it.
- **Q-004, bounds**: prompt 4000 characters, `n` 1 to
  4, history poll 30 seconds, `fs.read` page 8 MiB,
  image 32 MiB. All fail named, never truncated.

## Out of Scope

- Image edits and variations. Later cycles; they need
  the reference upload path proven first.
- A URL response format and any retention store. See
  Q-001.
- Video generation. A later cycle on the same harvest.
- Guaranteed `n`, `size`, or output format. The backend
  decides; the shim conveys and reports honestly.
