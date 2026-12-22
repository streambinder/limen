# Feature Specification: Videos API

**Feature Branch**: `feat/videos-api`

**Created**: 2026-12-22

**Status**: Ratified by the owner on 2026-12-22,
with the recommendation on every open question.

**Input**: Owner direction, 2026-12-22. Add the async
video job surface in the Sora form: `POST /v1/videos`
creates a job, `GET /v1/videos/{id}` polls it, and
`GET /v1/videos/{id}/content` downloads the finished
video. Generation runs as one turn in a fresh volatile
session, deleted after the harvest, as image generation
does. The harvest reads the video reference the turn
leaves in session history and fetches the bytes through
the web adapter.

## Hypothesis Challenge

The request rests on four hypotheses. The evidence
states what is proven and what is not.

Hypothesis 1: a video turn leaves a harvestable
reference. Confirmed by a local live probe on
2026-12-22, beside the third-party evidence.

- A third-party client observed a video widget in
  history: `data.videos[]` and `data.audios[]` entries
  carry a `sandbox://workspace/video-projects/<project>/<file>.mp4`
  path with MIME type, label, size, and duration. The
  same client downloaded a live MP4 of 4.19 MB.
- No local code reads that shape today. The image
  harvest in `images.rs` skips non-image MIME types
  and knows only `workspace/blob:` and
  `workspace/imagine_media/` image paths. A video
  reference in a volatile session is therefore
  invisible to the current harvest.
- The endpoint census (2026-12-19) holds for video as
  for images: no media generation endpoint exists.
  Generation is a chat turn plus a history harvest.
- The local probe ran before the parser was
  written: two volatile turns each produced a video
  in about one minute, and the session reported the
  file as `workspace/video-projects/<project>/<file>.mp4`
  with MIME type `video/mp4`, about 4.8 MB and
  4 seconds for the measured clip. The reply text
  carries no reference, so the harvest reads
  history. The widget entry shape stays third-party
  evidence; the parser accepts the widget entry,
  the presentation resource, and the text path
  forms, so no single unproven shape is load
  bearing. Fixtures in tests come from these
  shapes, never from production data.

Hypothesis 2: the bytes are fetchable with the web
credential. Confirmed for images, inferred for video.

- `POST /fs/read` paging is probe-proven for image
  bytes (cycle 011) and the route is path-based, so a
  `workspace/video-projects/...` path pages the same
  way. The observed 4.19 MB file fits one 8 MiB page.
- `GET /media/raw/<path>` is proven for the web
  credential by third-party code in the census. The
  gadget credential cannot run either route. The
  harvest is a web-only operation, like the image
  harvest.
- The live check after deploy confirms `fs.read`
  on a video path end-to-end. If `fs.read` refuses
  the path class, `media.raw` is the fallback route
  of a follow-up fix, not a silent substitution.

Hypothesis 3: the Sora job form maps onto a turn
without lying. Confirmed with honest exceptions.

- `prompt` maps directly: it becomes the generation
  instruction of one turn.
- `seconds` and `size` cannot be enforced. The
  backend generates what it generates. Both ride the
  prompt as requests, as `n` and `size` do for
  images, and the documentation states they are
  requests, not guarantees. The job object echoes the
  requested values, as the Sora form does.
- `progress` has no backend source. The shim reports
  coarse steps only: 0 while queued, 50 while the
  turn or the harvest runs, 100 when completed. The
  documentation states the value is coarse.
- `input_reference` maps onto the staged reference
  upload of cycle 012: stage the image through the
  web adapter, cite its sandbox path in the prompt,
  delete the staged file after the turn.
- The job store is new state. The shim must hold the
  job record and the finished bytes between create
  and download. That breaks the current Pull Only
  constraint text, which records one exception for
  the Responses routing map. This cycle needs its
  own bounded exception and a decision record, as
  cycle 013 did. See Q-001.

Hypothesis 4: `delta.text_replace` and
`invalid_session` recovery need a bugfix now. Not
confirmed. Third-party evidence only.

- A third-party client handles a `delta.text_replace`
  event and recovers from an `invalid_session` error
  by starting a fresh session.
- Local code has no occurrence of either string. The
  stream translator handles `delta.message_start`,
  `delta.text_append`, `delta.message_done`, and
  `message.assistant`; every other event name returns
  empty text. If `text_replace` arrives today, the
  streamed text keeps the pre-replacement wording and
  only the done text carries the final wording.
- Service logs on the deployment host carry no
  occurrence of `text_replace` or `invalid_session`
  (261,028 log lines from 2026-12-19, checked
  2026-12-22). The logs also carry almost no event
  names at all, so the absence proves only that the
  events are unobserved here, not that they never
  occur.
- No bugfix ships on third-party evidence alone. The
  defensive proposal sits in its own section below.
  See Q-010.

## User Scenarios & Testing

### User Story 1 - Create, poll, download (Priority: P1)

A client posts a multipart form with `model` and
`prompt` to `/v1/videos` and receives a job object
with status `queued` and an `id`. The client polls
`GET /v1/videos/{id}` until the status is `completed`,
then downloads MP4 bytes from
`GET /v1/videos/{id}/content`. The generation ran in
a fresh volatile session that no longer exists when
the job completes.

**Why this priority**: the async job surface is the
surface this cycle exists for.

**Independent Test**: create one job per model kind
with a scripted backend, poll to completion, download
the bytes, and confirm the volatile session is
created and deleted and the bound session of a
session or title model sees no turn.

**Acceptance Scenarios**:

1. **Given** a valid form, **When** the job is
   created, **Then** the answer is 200 with the job
   object: `id`, `object: "video"`, `model`,
   `status: "queued"`, `progress: 0`, `created_at`,
   `completed_at: null`, `expires_at`, `prompt`,
   `size`, `seconds`, `error: null`, and
   `remixed_from_video_id: null`.
2. **Given** a running job, **When** the client
   polls, **Then** the status is `in_progress` with
   coarse progress, and at the end `completed` with
   `progress: 100` and a `completed_at` timestamp.
3. **Given** a completed job, **When** the client
   downloads content, **Then** the answer is the
   harvested bytes with the harvested MIME type, by
   default `video/mp4`.
4. **Given** a turn that produces no video, **When**
   the job ends, **Then** the status is `failed` and
   `error` names the cause. A failed job never
   answers content as success.

---

### User Story 2 - Field honesty (Priority: P1)

A client asks for `seconds: "8"` and
`size: "1280x720"`. The prompt carries both requests.
The job echoes both values. The documentation states
the result duration and size are not guaranteed.

**Why this priority**: a standard client must learn
the real contract from the answer and the docs, not
from a silent substitution.

**Independent Test**: create jobs with each accepted
`seconds` and `size` value and with values outside
the sets; confirm the prompt text, the echo, and the
named errors.

**Acceptance Scenarios**:

1. **Given** `seconds` in `4`, `8`, `12`, `16`, `20`
   as a string or an integer, **When** the job is
   created, **Then** the prompt asks for that
   duration and the job echoes it as a string.
2. **Given** `seconds` outside the set, **When** the
   job is created, **Then** the answer is a named 400
   and no job exists.
3. **Given** `size` in the Sora set, **When** the job
   is created, **Then** the prompt carries the
   dimension request and the job echoes it.
4. **Given** `size` outside the set, **When** the job
   is created, **Then** the answer is a named 400 and
   no job exists.

---

### User Story 3 - Reference image (Priority: P2)

A client adds an `input_reference` image file to the
form. The shim stages it, cites it in the prompt, and
deletes the staged file after the turn.

**Why this priority**: the Sora form carries the
field, and cycle 012 proved the staging path. The
surface is incomplete without it, but text-only
generation is the core.

**Independent Test**: create a job with a reference
image and confirm staging, the cited sandbox path,
and staged-file deletion on success and on failure.

**Acceptance Scenarios**:

1. **Given** a PNG, JPEG, GIF, or WebP reference
   within the file bound, **When** the job runs,
   **Then** the prompt cites the staged path and the
   staged file is deleted after the turn.
2. **Given** a reference that is not a supported
   image, or past the file bound, **When** the job
   is created, **Then** the answer is a named 400
   and nothing stages.
3. **Given** more than one `input_reference` file,
   **When** the job is created, **Then** the answer
   is a named 400.

---

### User Story 4 - Auth, ownership, and model rules (Priority: P1)

The endpoints read the same keys and the same model
rules as completions. A job belongs to the token that
created it. Another token sees the job as not found,
for poll, content, and delete alike.

**Why this priority**: one addressing scheme across
surfaces, and one token never reads another token's
video.

**Independent Test**: run the completions auth and
model cases against create; poll and download with a
second token and confirm 404.

**Acceptance Scenarios**:

1. **Given** no key where keys are configured,
   **When** any videos endpoint is called, **Then**
   the answer is the same denial completions gives.
2. **Given** a model outside the token scope, **When**
   a job is created, **Then** the answer is 403;
   given an unknown model, 404 `model_not_found`.
3. **Given** a job of another token, **When** it is
   polled, downloaded, or deleted, **Then** the
   answer is 404 `video_not_found`, the same as an
   unknown ID.

---

### User Story 5 - Bounds and retention (Priority: P1)

The store holds bounded state. Jobs expire, bytes
expire with them, and the caps fail named. A restart
loses every job, and the documentation says so.

**Why this priority**: the store is the new state
this cycle adds. Its bounds are the price of the
Pull Only exception.

**Independent Test**: fill the caps with scripted
jobs, advance past expiry, and confirm the named
answers and the eviction order.

**Acceptance Scenarios**:

1. **Given** the active-job cap is full, **When** a
   job is created, **Then** the answer is 429 naming
   the cap and no turn starts.
2. **Given** a completed job past its retention,
   **When** it is polled or downloaded, **Then** the
   answer is 404 `video_not_found`.
3. **Given** a video past the byte bound, **When**
   the harvest pages it, **Then** the job fails
   named, the bytes are dropped, and the session is
   still deleted.
4. **Given** no web credential, **When** a job is
   created, **Then** the answer is the explicit
   missing-credential error before any job exists,
   and no turn is sent.

### Edge Cases

- The history carries the same video under several
  forms: widget entry, presentation resource, and a
  sandbox path in reply text. The harvest
  deduplicates by path and fetches once. The first
  video reference wins; a job produces one video.
- The history carries audio entries beside the video
  entry. Audio is ignored. A history with audio and
  no video fails the job named.
- The widget lands after the reply text. The harvest
  polls history until a video reference appears or
  the job deadline passes.
- The turn wait expires before the video exists. The
  job keeps polling history until the job deadline,
  because the backend turn may still finish. See
  Q-004.
- The client deletes a running job. The record is
  removed, the turn cancel is best effort through
  the existing cancel operation, and the volatile
  session delete still runs. A later poll answers 404.
- Content is requested before completion. The answer
  is a named error, never partial bytes. See Q-006.
- `variant=thumbnail` or `variant=spritesheet` is
  requested. No thumbnail harvest is proven. The
  answer is a named 400 until a probe proves one.
  See Q-006.
- The form is malformed, or the prompt rides as a
  file part. The answer is a named 400, as on image
  edits.
- The shim restarts with jobs in the store. Every
  job is gone. Poll answers 404. The volatile
  sessions of running jobs are closed by the
  existing orphan sweep.

## Requirements

### Functional Requirements

- **FR-001**: `POST /v1/videos` MUST accept the Sora
  multipart form (`model`, `prompt`, `seconds`,
  `size`, `input_reference`) and answer the job
  object with status `queued`. Whether a JSON body
  is also accepted is Q-002.
- **FR-002**: `GET /v1/videos/{id}` MUST answer the
  job object in its current state. `GET
/v1/videos/{id}/content` MUST answer the harvested
  bytes with their MIME type once the job is
  `completed`. `DELETE /v1/videos/{id}` is Q-003.
- **FR-003**: Auth MUST match completions exactly:
  the same bearer keys, the same denial, the same
  scopes. Jobs MUST be scoped to the creating token
  by ownership hash, as conversations are. A job of
  another token MUST answer 404 `video_not_found`.
- **FR-004**: Model resolution MUST match completions
  exactly: explicit lowercase case-insensitive
  matching, omitted-model precedence, scoped-out
  denial, unknown name 404 `model_not_found`. A
  declared model prompt MUST precede the generation
  instruction.
- **FR-005**: `prompt` MUST be a required non-empty
  text field of at most 4000 characters. Violations
  MUST answer named 400 errors in the OpenAI error
  shape.
- **FR-006**: `seconds` MUST default to `4` and
  accept `4`, `8`, `12`, `16`, `20` as a string or
  an integer. `size` MUST default to `720x1280` and
  accept `720x1280`, `1280x720`, `1024x1792`,
  `1792x1024`, `1920x1080`, `1080x1920`. Both MUST
  ride the prompt as requests. Other values MUST
  answer named 400 errors. Documentation MUST state
  neither value is guaranteed.
- **FR-007**: `input_reference` MUST accept at most
  one image file, PNG, JPEG, GIF, or WebP by magic
  bytes, at most 10 MiB, staged and deleted through
  the media upload operation of cycle 012. Unknown
  form fields MUST be accepted and ignored.
- **FR-008**: Generation MUST run in a fresh volatile
  session per job, whatever channel the model binds
  to. The session MUST be deleted after the harvest
  on every exit: success, failure, deadline, and
  client delete. A close failure logs and never
  changes the job state.
- **FR-009**: The harvest MUST read the volatile
  session history over the web adapter and extract
  the first video reference, deduplicated by path,
  from widget `data.videos[]` entries, presentation
  resources, and sandbox paths in text. Accepted
  path classes are `workspace/video-projects/<project>/<file>`
  with plain segments and a video extension, and
  `workspace/blob:<id>` with a video MIME type when
  a MIME type is present. No path segment escapes
  its prefix. Remote URLs and audio entries MUST be
  skipped.
- **FR-010**: Bytes MUST be fetched through
  `POST /fs/read` paging by offset until `eof`, at
  8 MiB per page, at most 64 MiB per video. A page
  that makes no progress before `eof` MUST fail the
  job named. Empty bytes MUST fail the job named.
  The `media.raw` fallback is Q-007.
- **FR-011**: Job states MUST be `queued`,
  `in_progress`, `completed`, and `failed` only.
  Progress MUST be 0, 50, and 100 at the coarse
  steps. A failed job MUST carry `error` with a
  stable `code` and a human `message`. The job
  deadline is Q-004.
- **FR-012**: The store MUST be in memory, bounded
  by an active-job cap, a total-record cap, a total
  byte cap, and a retention expiry per job. Cap and
  expiry values are Q-005. Eviction removes the
  oldest finished record first. A running job is
  never evicted.
- **FR-013**: Without a web credential, create MUST
  fail with the existing explicit missing-credential
  error before a job record exists. The harvest and
  the session lifecycle need the web adapter.
- **FR-014**: The operation MUST reuse the media
  harvest registry row: web candidate only, explicit
  failure without the web credential. The
  capabilities matrix MUST list the videos surface:
  gadget Unavailable, web Supported, both Supported
  through the web.
- **FR-015**: Logs MUST carry job ID, model,
  `seconds`, `size`, state changes, lengths, and
  timings only, never the prompt text and never
  bytes.
- **FR-016**: Documentation MUST describe the current
  surface only, for humans: create, poll, download,
  the honest `seconds`, `size`, and `progress`
  mapping, retention and restart loss, the web
  credential requirement, and a cURL example. No
  internal mechanism detail.

### Key Entities

- **Video job**: one record in the store. Fields:
  ID, owner hash, model, prompt, requested `seconds`
  and `size`, status, progress, created, completed,
  and expiry timestamps, error when failed, and the
  harvested bytes with MIME type when completed.
- **Video reference**: one history reference to a
  generated video: path, MIME type, label, size, and
  duration when the event carries them. The path is
  the deduplication key and the `fs.read` path.
- **Generation prompt**: the instruction text built
  from `prompt`, `seconds`, `size`, and the staged
  reference path when one is present, behind the
  declared model prompt when one is configured.

## Success Criteria

### Measurable Outcomes

- **SC-001**: A created job polls from `queued` to
  `completed`, content downloads the harvested
  bytes, and the volatile session is created and
  deleted around the job.
- **SC-002**: `seconds` and `size` ride the prompt
  and echo in the job; values outside the sets are
  named 400s and create nothing.
- **SC-003**: Auth, scope, omitted-model,
  unknown-model, and scoped-out answers match
  completions case for case. Another token's job is
  404 on poll, content, and delete.
- **SC-004**: A reference image stages, is cited,
  and is deleted on every exit. A bad reference is a
  named 400 before anything stages.
- **SC-005**: No video in history, an oversized
  video, a backend refusal, a deadline expiry, and a
  missing web credential each fail named, and the
  session is deleted on every exit past creation.
- **SC-006**: Caps and retention hold under scripted
  load: the active cap answers 429, expiry answers
  404, eviction removes oldest finished first, and
  total stored bytes never pass the byte cap.
- **SC-007**: Unit coverage stays at or above the
  constitution gate, and CI is green on the exact
  branch head before the pull request opens.
- **SC-008**: One live job after deploy completes
  end-to-end: create, poll, download, and the
  session list returns to baseline.

## Defensive Proposal: text_replace and invalid_session

This section records the proposal. It is not part of
the videos implementation unless Q-010 ratifies it.

- Observability first. Log unknown `delta.*` event
  names with lengths only. The constitution allows
  event types in logs. One occurrence in the log
  proves the event reaches this shim and names its
  exact form. No content is logged.
- `delta.text_replace`, when proven: the translator
  treats the event text as the full replacement of
  the current reply. Non-streaming answers take the
  replaced text. Streaming cannot retract emitted
  text, so the stream emits only the suffix past the
  common prefix with the accumulated text and logs
  the two lengths. The done text stays authoritative
  for the finish check, as today.
- `invalid_session`, when proven: a lifecycle or
  history call that answers that code marks the
  session dead. A volatile session is recreated once
  and the turn is resent once. A bound session is
  re-resolved once through the existing resolution
  path. A second failure answers the named backend
  error. No retry loop.
- A live probe that triggers either event settles
  the field names. Guessing the shape from
  third-party code alone is not accepted, per the
  hypothesis-first rule.

## Open Questions

Each question carries a recommendation. Ratification
settles the set.

- **Q-001, store state and constitution**: the job
  store holds the prompt and the finished bytes, so
  the Pull Only constraint needs a second bounded
  exception beside the Responses routing map, plus
  decision record 0010. Recommendation: ratify both
  with this spec, as cycle 013 ratified decision 0009. The alternative, no store, makes the async
  form impossible: content download needs the bytes
  after the session is deleted.
- **Q-002, request body forms**: Sora clients send
  multipart. Some gateways also accept JSON without
  `input_reference`. Recommendation: accept both.
  Multipart is the Sora form; JSON is the same fields
  minus the file, at low cost, and standard clients
  differ. A JSON `input_reference` is a named 400.
- **Q-003, list and delete**: the Sora form has
  `GET /v1/videos` and `DELETE /v1/videos/{id}`.
  Recommendation: serve both. Delete is the client's
  only way to drop bytes early and to stop a running
  job. List reads the store the cycle already builds,
  scoped to the token, newest first, bounded.
  Remix, edits, extensions, and characters stay out.
- **Q-004, job deadline**: the reply wait bound is
  600 seconds. Video generation may pass it.
  Recommendation: one job deadline of 1800 seconds
  from creation. The turn wait uses the reply wait
  bound; after it, the harvest polls history every
  10 seconds until a reference appears or the
  deadline passes. Deadline expiry fails the job
  named `video_timeout` and deletes the session.
- **Q-005, caps and retention**: recommendation:
  at most 2 active jobs per token and 4 active in
  total, at most 64 records in total, at most
  512 MiB of stored bytes in total, retention 48
  hours from creation, matching the Sora download
  expiry. Create past an active cap answers 429
  `video_limit`. Record and byte caps evict the
  oldest finished record. Values are constants, not
  environment settings, until an operator need
  proves otherwise.
- **Q-006, content errors and variants**:
  recommendation: content before completion answers
  409 `video_not_ready`; a failed job answers 409
  `video_failed` with the job error in the message;
  `variant` other than `video` answers 400
  `unsupported_variant`. The Sora form answers 400
  for not-ready content; 409 states the state
  conflict plainly. Ratify one.
- **Q-007, harvest route**: recommendation:
  `fs.read` only, proven for images and confirmed
  for a video path by the cycle probe. `media.raw`
  adds a binary tunnel path and path escaping for no
  proven gain. Add it only if the probe shows
  `fs.read` refuses video paths.
- **Q-008, extension fields**: the widget carries
  duration, size, label, and MIME type. Recommendation:
  keep the job object to the Sora fields only. The
  content answer carries the real MIME type and
  length as headers. Extra fields invite clients to
  depend on unproven data.
- **Q-009, seconds and size sets**: recommendation:
  accept the full Sora sets in FR-006, including
  `16`, `20`, and the 1080p sizes, conveyed as
  requests. Narrower sets reject standard clients
  for no backend gain, because neither value is
  enforced.
- **Q-010, text_replace and invalid_session**:
  recommendation: no bugfix in this cycle. Ship the
  observability log line for unknown `delta.*` event
  names as a separate small change, or fold that one
  line into this cycle. The translator and recovery
  changes wait for one proven occurrence or a probe
  that triggers the events. Ratify: separate change,
  folded line, or probe first.

## Out of Scope

- Remix, video edits, extensions, and characters.
  Later cycles, each with its own probe.
- Thumbnail and spritesheet variants. No proven
  harvest. See Q-006.
- Webhooks for job completion. Polling is the form
  this cycle serves.
- A persistent store. Restart loss is documented.
  Persistence is a new decision if an operator need
  proves it.
- Guaranteed `seconds`, `size`, duration, or output
  format. The backend decides; the shim conveys and
  reports honestly.
- Audio generation. Audio entries in history are
  ignored in this cycle.
