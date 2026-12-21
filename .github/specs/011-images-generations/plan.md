# Implementation Plan: Images Generations

**Feature Branch**: `feat/011-images-generations`

**Created**: 2026-12-21

**Status**: Ratified with the specification on
2026-12-21, with every settled question: `b64_json`
only, always a volatile session deleted after the
harvest, no new decision record, and the prompt, `n`,
poll, page, and image bounds.

## Summary

`POST /v1/images/generations` joins the shim in the
OpenAI shape and answers a `data` array of `b64_json`
images. The handler shares auth and model resolution
with completions, validates the fields with named
errors, creates a volatile session through the generic
client, sends one generation turn on the wait path,
harvests the media references from the session history,
fetches the bytes through `fs.read` paging, deletes
the session, and answers. The generic client registry
gains the media harvest operation with the web adapter
as its only candidate, on the probe-proven routes.

## Phase 1: Media extraction module

- New `crates/shim/src/images.rs`, pure functions with
  tests beside the code and generic fixtures.
- Reference extraction walks a history value
  recursively: dict `path` and `uri` fields, string
  values, and JSON-string `metadata` subtrees. It skips
  `data_base64` and `request` subtrees, keeps only
  `workspace/blob:` paths (the `sandbox://` prefix
  stripped), skips remote URLs, and deduplicates by
  blob ID in first-seen order. A reference with a
  non-image media type is dropped (FR-010).
- The generation prompt builder renders the instruction
  from `prompt`, `n`, and `size`: exactly `n` images,
  the dimension request when a size is given, and the
  prompt text verbatim (FR-006, FR-007).
- The `fs.read` page decoder reads `data_base64` and
  `eof` from one page value and fails named on a
  missing or undecodable field (FR-010, FR-012).

## Phase 2: Noise harvest route

- `noise.rs`: `NoiseClient::fs_read(path, offset, len)`
  posts `{path, offset, len}` to `/fs/read` through the
  same exchange and envelope unwrap the lifecycle calls
  use, with the operation name `fs.read` in log and
  error lines. The route and body shape are the
  probe-proven ones.

## Phase 3: Generic client

- `client.rs`: `Operation::MediaHarvest`, log name
  `media_harvest`, doc name "Media harvest", one
  registry row with the web candidate and the
  explicit-failure degradation (FR-011).
- `Client::harvest_images(session_id, limit)` polls
  the session history through the web adapter until a
  media reference appears or the 30-second bound
  passes, then pages `fs.read` per reference, at most
  `limit` images, 8 MiB pages, 32 MiB per image, and
  returns the byte vectors. Failures log in the
  registry shape and name the cause: no reference,
  oversized image, refused or undecodable page. The
  poll interval and bound are client fields so tests
  shorten them (FR-010, FR-012).

## Phase 4: HTTP surface

- `http.rs`: routing gains
  `POST /v1/images/generations`.
- The handler validates `prompt` (required, non-empty,
  4000 characters), `n` (integer 1 to 4, default 1),
  `size` (string, at most 32 characters), and
  `response_format` (`b64_json` only, the default)
  before model resolution, mirroring how speech
  validates before the model. Ignored fields are not
  read (FR-005 to FR-009).
- Model resolution is the shared helper, unchanged
  (FR-002, FR-003). The declared model prompt, when
  configured, precedes the generation instruction.
- The handler creates the volatile session with the
  delete strategy whatever the model channel, sends
  the generation turn on the wait path bounded by the
  reply wait bound, harvests at most `n` images, and
  deletes the session on every exit through the
  existing volatile guard. A missing web credential
  fails at creation with the explicit error and no
  turn is sent (FR-004, FR-012).
- Success answers `created` and `data` with one
  `b64_json` entry per harvested image. Failure
  answers 502 with the named cause. The log line
  carries model, `n`, size, and lengths only
  (FR-001, FR-013).

## Phase 5: Documentation

- `docs/capabilities.md`: the matrix gains the media
  harvest row (gadget Unavailable, web Supported, both
  Supported through the web), and an images section
  states the endpoint with an example, the `b64_json`
  contract, the volatile-delete session, the honest
  `n` and `size` mapping, the ignored fields, and the
  web credential requirement (FR-011, FR-014).
- `docs/overview.md`: the endpoint list names images
  beside completions, speech, and models. Current
  surface only.

## Phase 6: Verification

- Extraction tests: fixture history events in the
  proven shapes (presentation reference with a media type and
  dimensions, path form, metadata JSON string, remote
  URL, non-image media type, duplicate forms), prompt
  builder cases, page decoder cases (SC-001, SC-002,
  SC-005).
- Client tests: registry order and rows, harvest over
  the fake Noise server with scripted history and
  multi-page `fs.read`, no-reference bound, oversized
  image (SC-005, SC-006).
- HTTP tests: generation success with session create
  and delete recorded, denial, scope, unknown model,
  omitted model, format and field errors, prompt bound
  exact at 4000, no-image 502 with the delete still
  recorded, missing web credential (SC-001 to SC-005).
- The docs matrix test passes with the new row
  (SC-006). Coverage stays at or above 90 percent where
  the gate applies; branch CI green on the exact head
  before the pull request opens (SC-007).
- Live verification after merge and deploy: one
  generation through a scoped token with no model
  field, `b64_json` decodes to an image, no volatile
  session left active, URL format and prompt errors
  named, a normal completion on the same image.
