# Feature Specification: Images Edits

**Feature Branch**: `feat/012-images-edits`

**Created**: 2026-12-21

**Status**: Ratified by the owner on 2026-12-21, under the
direction that Limen becomes a standard-API shim layer on
top of Muse, one surface per cycle. The owner chose
images edits before videos. The b64_json-only answer, the
volatile-delete session, the staged-reference upload, and
the honest `n`, `size`, and `mask` mapping are settled
with it.

**Input**: Owner direction, 2026-12-21. Add
`POST /v1/images/edits` in the OpenAI multipart shape:
`image` file parts (one or more), `prompt`, `model`,
`n`, `size`, `response_format`, and an optional `mask`
file part in, a `data` array of `b64_json` images out.
Auth and model resolution match generations exactly.
The edit runs in a volatile session per request,
whatever channel the model binds to, and the session is
deleted after the harvest. Staged reference files are
deleted after the request.

## Hypothesis Challenge

The request rests on three hypotheses. A live probe on
2026-12-21 (probe P10 of the endpoint census) confirms
all three.

Hypothesis 1: the web credential can stage a reference
image. Confirmed live.

- `POST /fs/write` over the Noise tunnel accepts
  `{path, offset, data_base64, overwrite, append,
create_parent}`. Every field but `offset` is required:
  the gateway names each missing field in turn. The
  answer is `{path, bytes_written, append}`.
- `POST /fs/stat` with `{path}` answers `path`, `kind`,
  `size`, `modified_ms`, and `read_only`, so the staged
  size verifies before the turn.
- `POST /fs/delete` with `{path, recursive}` removes
  the staged file. The gadget credential cannot run
  these routes (scope denial, census). The upload is a
  web-only operation, like the harvest it feeds.
- Third-party clients stage uploads in 256 to 512 KiB
  chunks, `overwrite` on the first chunk and `append`
  after, verify `fs.stat` size, and rename a `.part`
  staging file. The rename route is not probe-proven
  here, so this cycle stages directly under a unique
  per-request path and deletes it after: no rename
  surface is invented.

Hypothesis 2: an edit turn citing the staged path
produces a harvestable image. Confirmed live.

- A fresh session turn citing
  `sandbox://workspace/user/files/<staged>` produced a
  new media reference in history metadata:
  `workspace/imagine_media/<name>.webp` with
  `mime_type`, `width`, `height`, and `size_bytes`, plus
  the `sandbox://` form of the same path.
- The edited bytes fetch through `POST /fs/read`
  paging, the cycle 011 harvest route.
- The reference form differs from generations: an edit
  result is an `imagine_media` file path, not a
  `workspace/blob:` reference. The harvest therefore
  accepts both forms and excludes the staged reference
  paths, which also appear in history.

Hypothesis 3: OpenAI edit fields map onto the backend
without lying. Confirmed with honest exceptions.

- `image` parts map directly: each stages through
  `fs.write` and the prompt cites its sandbox path.
- `prompt` maps directly: it becomes the edit
  instruction of one turn.
- `n` and `size` cannot be enforced, as on
  generations. Both are conveyed in the prompt text,
  and the answer carries the images actually
  harvested, at most `n`, at least one or the request
  fails named.
- `mask` has no alpha-mask counterpart in the backend.
  It stages like a reference and the prompt names it
  as the mask that marks the area to edit. The
  documentation states the mask is a conveyed request,
  not a pixel-exact constraint. Refusing the field
  would break standard clients that always send it;
  conveying it keeps the request whole and honest.
- `response_format: "url"` cannot map without a
  retention store, as on generations. `b64_json` is
  the only format; an omitted format defaults to it,
  and an explicit `url` is a named 400.
- `quality`, `background`, `output_format`,
  `input_fidelity`, `moderation`, and `user` have no
  backend counterpart. They are accepted with any
  value and ignored, and the documentation states
  that the returned bytes are in the backend format.

## User Scenarios & Testing

### User Story 1 - Edit one image (Priority: P1)

A client posts a multipart form with one `image` file
and a `prompt` to `/v1/images/edits` and receives
`{"created": ..., "data": [{"b64_json": ...}]}`. The
reference staged through `fs.write`, the edit ran in a
fresh volatile session, and neither the session nor
the staged file exists when the answer returns.

**Why this priority**: image editing is the surface
this cycle exists for.

**Independent Test**: post one edit request per model
kind and confirm image bytes out, the staged file
written in chunks and deleted, the volatile session
created and deleted, and no turn in the bound session
of a session or title model.

**Acceptance Scenarios**:

1. **Given** a valid multipart request, **When** the
   edit runs, **Then** the answer is 200 with one
   `b64_json` entry holding the harvested bytes.
2. **Given** a default, session, title, or volatile
   model, **When** the edit runs, **Then** it always
   runs in a fresh volatile session, deleted after
   the harvest, and the bound session sees no turn.
3. **Given** a turn that produces no image, **When**
   the edit runs, **Then** the answer is 502 with a
   named cause, never an empty `data` array, and the
   staged files and session are still deleted.
4. **Given** several `image` parts, **When** the edit
   runs, **Then** each stages and the prompt cites
   every staged path.

---

### User Story 2 - Count, size, mask, and format honesty (Priority: P1)

A client asks for `n: 2`, a `size`, and a `mask`; the
prompt carries all three requests and the answer
carries the images harvested, at most two. A client
asking for `response_format: "url"` gets a named 400
that states `b64_json` is the supported format.

**Why this priority**: a standard client must learn
the real contract from the answer, not from a silent
substitution.

**Independent Test**: request `n` values in and out of
bound, a size, a mask, and each response format;
confirm the prompt text, the data length cap, and the
named errors.

**Acceptance Scenarios**:

1. **Given** `n` between 1 and 4, **When** the edit
   runs, **Then** the prompt asks for exactly that
   many images and the answer holds at most that many.
2. **Given** `n` outside 1 to 4 or not an integer,
   **When** the edit runs, **Then** the answer is a
   named 400 and nothing reaches the service.
3. **Given** a `mask` file, **When** the edit runs,
   **Then** the mask stages and the prompt names it
   as the mask; the documentation states it is not a
   pixel-exact constraint.
4. **Given** `response_format: "url"` or any value but
   `b64_json`, **When** the edit runs, **Then** the
   answer is a named 400; an omitted format defaults
   to `b64_json`.

---

### User Story 3 - Auth and model resolution match generations (Priority: P1)

The endpoint reads the same keys and the same model
rules as generations: explicit names match
case-insensitively, an omitted model resolves by the
single-reachable then default precedence, a model
outside the token scope is denied, and an unknown name
is 404 `model_not_found`. A declared model prompt,
when configured, precedes the edit instruction as on
generations.

**Why this priority**: one addressing scheme across
surfaces is the point of the generic client.

**Independent Test**: run the generations auth and
model cases against the edits endpoint and compare
answers.

**Acceptance Scenarios**:

1. **Given** no key where keys are configured, **When**
   the edit runs, **Then** the answer is the same
   denial generations gives.
2. **Given** a token scoped to one model and no model
   field, **When** the edit runs, **Then** that model
   serves it.
3. **Given** a model outside the token scope, **When**
   the edit runs, **Then** the answer is 403; given
   an unknown model, 404 `model_not_found`.

---

### User Story 4 - Bounds and failure names (Priority: P2)

`prompt` is a required non-empty field of at most
4000 characters. At least one and at most four
`image` files, each a PNG, JPEG, GIF, or WebP of at
most 10 MiB; at most one `mask` file under the same
file rules. The whole multipart body is at most
52 MiB. The edit turn waits at most the reply wait
bound, 600 seconds at most. The harvest polls history
for at most 30 seconds past the turn and pages
`fs.read` at 8 MiB per page, at most 32 MiB per
image. Every bound fails named, never truncated.

**Why this priority**: one request must not hold the
service or the shim without a bound, and a client must
tell a timeout from a refusal.

**Independent Test**: post missing, empty, and
oversized prompts; no image, too many images, a
non-image file, and an oversized file; script a
history with no reference and an oversized result;
confirm each named answer.

**Acceptance Scenarios**:

1. **Given** a missing, empty, or oversized `prompt`,
   **When** the edit runs, **Then** the answer is 400
   `invalid_prompt` or `prompt_too_long`.
2. **Given** no `image` part, more than four, a file
   that is not a supported image, or a file past
   10 MiB, **When** the edit runs, **Then** the
   answer is a named 400 and nothing stages.
3. **Given** no media reference in history after the
   poll bound, **When** the edit runs, **Then** the
   answer is 502 naming the missing image.
4. **Given** no web credential, **When** the edit
   runs, **Then** the answer is the explicit
   missing-credential error and nothing stages or
   sends.

### Edge Cases

- The history carries the staged reference path beside
  the edited result. The harvest excludes every staged
  path and fetches only new references.
- The history carries the same edited image under
  several reference forms. The harvest deduplicates by
  path and fetches each image once.
- The history carries a non-image reference, or a
  remote URL reference. Both are skipped: only
  `workspace/blob:` and `workspace/imagine_media/`
  image paths are harvested.
- The upload fails partway through a chunk sequence.
  The staged files delete and the answer is 502
  naming the upload failure; no turn is sent.
- The staged size from `fs.stat` differs from the
  uploaded size. The answer is 502 naming the
  mismatch; no turn is sent.
- The turn fails or the harvest fails. The volatile
  session and the staged files delete either way; a
  delete failure logs and never replaces the answer.
- The body is not multipart form data, or the boundary
  does not parse. The answer is a named 400
  `invalid_multipart`.
- A client names the file field `image[]`. It reads
  as `image`, the array form standard clients send.

## Requirements

### Functional Requirements

- **FR-001**: `POST /v1/images/edits` MUST accept the
  OpenAI multipart shape (`image` file parts, `mask`
  file part, `prompt`, `model`, `n`, `size`,
  `response_format`) and answer `created` plus a
  `data` array of `b64_json` entries on success.
- **FR-002**: Auth MUST match generations exactly: the
  same bearer keys, the same denial, the same scopes.
- **FR-003**: Model resolution MUST match generations
  exactly: explicit lowercase case-insensitive
  matching, omitted-model precedence (single
  reachable, then default), scoped-out denial,
  unknown name 404 `model_not_found`.
- **FR-004**: Each reference and the mask MUST stage
  through `POST /fs/write` in chunks of at most
  512 KiB under a unique per-request path, `overwrite`
  on the first chunk and `append` after, with the
  staged size verified through `POST /fs/stat`. The
  staged files MUST delete through `POST /fs/delete`
  on every exit.
- **FR-005**: The edit MUST run in a fresh volatile
  session per request, whatever channel the model
  binds to, and the session MUST be deleted after the
  harvest on every exit. A declared model prompt MUST
  precede the edit instruction. The instruction MUST
  cite every staged sandbox path and name the mask
  path as the mask when one is present.
- **FR-006**: `prompt` MUST be a required non-empty
  field of at most 4000 characters. Violations MUST
  answer named 400 errors in the OpenAI error shape.
- **FR-007**: `image` MUST carry one to four files,
  each PNG, JPEG, GIF, or WebP by magic bytes and at
  most 10 MiB. `mask` MUST carry at most one file
  under the same rules. The multipart body MUST be at
  most 52 MiB. Violations MUST answer named 400
  errors and stage nothing.
- **FR-008**: `n` MUST default to 1 and accept
  integers 1 to 4. The prompt MUST ask for exactly
  `n` images. The answer MUST hold at most `n` images
  and at least one, else a named 502. Other `n`
  values MUST answer a named 400.
- **FR-009**: `size` MUST be accepted as a string of
  at most 32 characters and conveyed in the prompt as
  a dimension request. Documentation MUST state the
  result size is not guaranteed.
- **FR-010**: `response_format` MUST default to
  `b64_json` and accept only `b64_json`. Every other
  value, `url` included, MUST answer a named 400
  `unsupported_response_format`.
- **FR-011**: `quality`, `background`,
  `output_format`, `input_fidelity`, `moderation`,
  and `user` MUST be accepted with any value and
  ignored. Documentation MUST state the bytes are in
  the backend format and the mask is not pixel-exact.
- **FR-012**: The harvest MUST read the volatile
  session history over the web adapter, extract
  `workspace/blob:` and `workspace/imagine_media/`
  image references deduplicated by path and excluding
  the staged paths, and fetch bytes through
  `POST /fs/read` paging by offset until `eof`. Pages
  are 8 MiB; one image is at most 32 MiB.
- **FR-013**: The upload MUST join the generic client
  registry as media upload with the web adapter as
  its only candidate. The capabilities matrix MUST
  list it: gadget Unavailable, web Supported, both
  Supported through the web.
- **FR-014**: Bounds MUST fail named: the turn wait
  bound (the reply wait bound, 600 seconds at most),
  the 30-second history poll, the per-image byte
  bound. Backend and transport failures MUST answer
  502 with a named cause. An empty `data` array MUST
  never answer as success.
- **FR-015**: Logs MUST carry model, `n`, size, and
  lengths only, never the prompt text or filenames.
- **FR-016**: Documentation MUST describe the current
  surface only: the endpoint with a cURL example, the
  `b64_json` contract, the volatile-delete session,
  the staged-file deletion, the honest `n`, `size`,
  and `mask` mapping, the ignored fields, the file
  bounds, and the web credential requirement.

### Key Entities

- **Media upload operation**: one registry row, web
  candidate only, degradation stated as explicit
  failure.
- **Staged reference**: one uploaded file under a
  unique per-request path, cited in the prompt by its
  sandbox path and deleted after the request.
- **Media reference**: a `workspace/blob:<uuid>` or
  `workspace/imagine_media/<name>` path extracted from
  history, with a media type and dimensions when the
  event carries them.
- **Edit prompt**: the instruction text built from
  `prompt`, `n`, `size`, the staged paths, and the
  mask path, behind the declared model prompt when
  one is configured.

## Success Criteria

### Measurable Outcomes

- **SC-001**: An edit request returns `b64_json` bytes
  that decode to the harvested image, the reference
  stages in chunks and deletes, and the volatile
  session is created and deleted around it.
- **SC-002**: `n` bounds the answer length and rides
  the prompt; `size` and the mask ride the prompt;
  `url` and every other format is the named 400 and
  reaches nothing.
- **SC-003**: Auth, scope, omitted-model, unknown-model,
  and scoped-out answers match generations case for
  case.
- **SC-004**: Prompt, image count, image format, and
  file size violations are named 400s; the bounds are
  exact; ignored fields change nothing.
- **SC-005**: No reference, an upload failure, a size
  mismatch, a backend refusal, and a missing web
  credential each fail named, and the session and
  staged files delete on every exit past staging.
- **SC-006**: The registry and the capabilities matrix
  agree, checked by the existing docs test.
- **SC-007**: Unit coverage stays at or above the
  constitution gate, and CI is green on the exact
  branch head before the pull request opens.

## Settled Questions

- **Q-001, mask**: conveyed, not refused and not
  pixel-exact. The mask stages as a reference and the
  prompt names it as the mask marking the area to
  edit. The documentation states the honest mapping.
  Ratified 2026-12-21.
- **Q-002, staging**: direct unique path, no `.part`
  rename. The rename route is not probe-proven here;
  a unique per-request path plus delete after the
  request gives the same isolation on proven routes.
  Ratified 2026-12-21.
- **Q-003, session channel**: always volatile, always
  deleted, as on generations. The bound session of a
  session or title model never sees edit turns.
  Ratified 2026-12-21.
- **Q-004, decision record**: no new MADR. The registry
  pattern is decision 0006; the candidate choice is
  forced by the live evidence, not a new architecture
  decision. This specification records it.
- **Q-005, bounds**: prompt 4000 characters, `n` 1 to
  4, one to four reference files and one mask at
  10 MiB each, body 52 MiB, upload chunk 512 KiB,
  history poll 30 seconds, `fs.read` page 8 MiB,
  image 32 MiB. All fail named, never truncated.

## Out of Scope

- Image variations. A later cycle if wanted; edits
  with a prompt cover the common client shape.
- A URL response format and any retention store. See
  cycle 011 Q-001.
- Video generation. A later cycle on the same harvest.
- Guaranteed `n`, `size`, mask adherence, or output
  format. The backend decides; the shim conveys and
  reports honestly.
