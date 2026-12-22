# Implementation Plan: Videos API

**Branch**: `feat/videos-api` | **Date**: 2026-12-22 |
**Spec**: `.github/specs/014-videos-api/spec.md`

**Status**: Ratified by the owner on 2026-12-22,
with the recommendation on Q-001 to Q-010.

## Summary

Add `POST /v1/videos`, `GET /v1/videos/{id}`, and
`GET /v1/videos/{id}/content` to the shim, plus list
and delete if Q-003 ratifies them. Create validates
the form, records a job in a bounded in-memory store,
and spawns the job task. The task runs one turn in a
fresh volatile session, harvests the video reference
from history through the web adapter, pages the bytes
through `fs.read`, stores them on the job, and
deletes the session on every exit. Poll and content
read the store, scoped by ownership hash.

## Technical Context

**Language/Version**: Rust, current toolchain in CI.

**Primary Dependencies**: existing set only. No new
crate is planned: multipart parsing reuses `multer`
through the cycle 012 parser, IDs come from the
`uuid` crate already present, JSON from `serde_json`,
locks, timers, and task spawn from `tokio`. Library
delegation stays the rule; nothing here is a
specialized-library problem.

**Storage**: in-memory job store only (Q-001, Q-005).
The store holds the prompt and the finished bytes
until retention expiry, eviction, or delete. No disk
state. A restart loses every job.

**Testing**: unit tests beside each module,
fake-gateway integration tests in the existing HTTP
test harness, coverage gate unchanged. The live probe
runs before the harvest parser is written.

**Target Platform**: the existing container image,
linux/arm64, deployed by the existing pipeline.

**Constraints**: constitution, including the Pull Only
amendment this cycle requires (see Constitution
Check). Background queue and retry classification
untouched: session start and turn send stay
foreground, rename and close stay on the background
FIFO queue, harvest reads stay idempotent. Logs carry
no content.

**Scale/Scope**: one new module, route additions in
the HTTP layer, harvest extension in the media
module, docs. Estimated 900 to 1,300 lines including
tests.

## Constitution Check

- I. One deployable unit: pass. Same shim, same
  image.
- II. CI source of truth: pass. Branch CI green
  before the pull request opens, per standing rule.
- III. One linting system: pass. Canonical
  formatters.
- IV. Tests and coverage: pass. Tests beside the
  code, coverage gate holds.
- V. Minimal owned surface: pass with note. The job
  store is product logic; no new dependency. The
  multipart parser, staging upload, volatile
  lifecycle, and `fs.read` paging are reused, not
  rebuilt.
- VI. Commits and pull requests: pass. One cycle,
  one pull request, one signed commit.
- VII. Containers and releases: pass. Unchanged.
- VIII. Writing: pass. ASD-STE100, docs for humans,
  what and how only.
- Credentials constraint: pass. Token ownership keys
  by hash; no key logged or stored.
- Logs constraint: pass. Job IDs, counts, lengths,
  timings, and state names only.
- One Agent per Shim: pass. Jobs name models of the
  one agent.
- Pull Only: **amendment required**. The constraint
  records one exception, the Responses routing map,
  and states the shim holds no conversation content
  state. This cycle holds job state: the prompt, the
  requested fields, the status, and the finished
  bytes, bounded by caps and retention. Each turn
  still carries only the new input, and the backend
  session is deleted after the harvest. The amendment
  records the job store as the second exception with
  its bounds. Decision 0010 records the reasoning.
  Ratification of Q-001 settles both.
- Dual Credentials: pass. Session lifecycle, staging,
  history, and `fs.read` are web-credential
  operations through the generic client, as image
  generation already is. Without a web credential,
  create fails with the existing explicit
  missing-credential error and no job exists.
- Specification Cycle: pass. This plan follows the
  draft spec; implementation waits for ratification.

## Project Structure

```text
.github/specs/014-videos-api/
├── spec.md
├── plan.md
└── tasks.md
.github/.specify/memory/
├── constitution.md          (Pull Only amendment)
└── decisions/
    └── 0010-video-job-store.md
crates/shim/src/
├── videos.rs    (new: job store, job object, prompt)
├── images.rs    (video reference extraction)
├── client.rs    (video harvest on the registry row)
├── http.rs      (routes, handlers, job task)
└── translator.rs (only if Q-010 folds the log line)
docs/
├── capabilities.md  (matrix row, endpoints, example)
└── limitations.md   (retention, restart, honesty)
```

**Structure Decision**: one new module owns the job
store and the job object shape, mirroring how
`responses.rs` owns the routing map and `images.rs`
owns the image surfaces. Reference extraction extends
`images.rs`, because the history walk, the path
validation, and the deduplication already live there.
The video walk is a sibling function with its own
path classes and MIME rule, so the image harvest
keeps its proven behavior byte for byte.

## Design Notes

- **Job task**: create spawns one tokio task per job.
  The task owns the volatile guard, so session delete
  runs on success, failure, deadline, and panic-free
  early return. Client delete marks the record
  removed and requests cancel; the task still closes
  the session. The store never holds a session ID
  after the task ends.
- **Deadline**: one deadline from creation (Q-004).
  The turn wait uses the reply wait bound. The
  harvest then polls history at a fixed interval
  until a reference appears or the deadline passes.
  The image harvest poll bound of 30 seconds stays
  as it is for images; the video harvest takes its
  deadline as a parameter.
- **Harvest shape**: the probe settles the widget
  field names first. The parser accepts the widget
  entry, the presentation resource, and the text
  path forms, deduplicated by path, first video
  wins. Path validation is strict: plain segments,
  no escape, video extension, or blob ID with video
  MIME.
- **Byte bound**: 64 MiB per video, paged at 8 MiB.
  The observed live file is 4.19 MB. The bound fails
  the job named and drops partial bytes.
- **Store bounds**: active cap per token and in
  total, record cap, byte cap, retention expiry
  (Q-005). Expiry is lazy on access plus a sweep on
  create, so no new background task is needed beyond
  the job tasks. Eviction removes oldest finished
  first and never touches a running job.
- **Ownership**: the ownership hash of cycle 013,
  shared open-mode owner included. Unknown ID and
  another token's ID answer the same 404.
- **Errors**: validation errors use the OpenAI error
  shape with stable codes, as image fields do. Job
  failures land on the job object, not on the create
  answer, because create already returned. The one
  synchronous backend failure is the missing web
  credential, checked before the record exists.
- **Registry**: no new operation row. The harvest
  reuses `MediaHarvest`; staging reuses
  `MediaUpload`; lifecycle rows are unchanged. The
  docs matrix gains the videos surface line and the
  registry test stays green.
- **text_replace**: no translator change in this
  cycle unless Q-010 folds in the unknown-event log
  line. That line logs the event name and lengths
  only.

## Risks

- The widget shape is third-party evidence. The probe
  task runs first; a different shape changes the
  parser and the fixtures, not the surface.
- Video generation time is unmeasured. The deadline
  in Q-004 is a bound, not a promise. The live check
  after deploy measures one real job.
- Stored bytes raise memory use. The byte cap in
  Q-005 bounds it; content answers clone no more
  than the response body needs.
