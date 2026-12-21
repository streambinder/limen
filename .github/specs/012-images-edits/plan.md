# Implementation Plan: Images Edits

**Feature Branch**: `feat/012-images-edits`

**Created**: 2026-12-21

**Status**: Ratified with the specification on
2026-12-21, with every settled question: mask conveyed
as a named reference, direct unique staging path with
no rename, always a volatile session deleted after the
harvest, no new decision record, and the prompt, file,
body, chunk, poll, page, and image bounds.

## Summary

`POST /v1/images/edits` joins the shim in the OpenAI
multipart shape and answers a `data` array of
`b64_json` images. The handler shares auth and model
resolution with generations, parses the multipart body
with named errors, stages each reference and the mask
through `fs.write` chunks with an `fs.stat` size
check, creates a volatile session through the generic
client, sends one edit turn on the wait path citing
the staged sandbox paths, harvests the media
references from the session history excluding the
staged paths, fetches the bytes through `fs.read`
paging, deletes the staged files and the session, and
answers. The generic client registry gains the media
upload operation with the web adapter as its only
candidate, on the probe-proven routes. The harvest
reference extraction gains the `imagine_media` file
form the edit result carries.

## Phase 1: Media module extensions

- `crates/shim/src/images.rs`: pure functions with
  tests beside the code and generic fixtures.
- Reference extraction also keeps
  `workspace/imagine_media/<name>` image paths (the
  `sandbox://` prefix stripped, safe filename charset,
  image extension), deduplicated by path beside the
  blob form. Remote URLs and non-image references
  stay skipped (FR-012).
- The edit prompt builder renders the instruction
  from `prompt`, `n`, `size`, the staged paths, and
  the optional mask path: exactly `n` edited images,
  the dimension request when a size is given, every
  reference cited by sandbox path, the mask named as
  the mask, then the prompt text verbatim (FR-005,
  FR-008, FR-009).
- The multipart parser reads the boundary from the
  content type and splits the body into fields with
  name, filename, and bytes. It is a small bounded
  helper: no new dependency for one form shape, and
  every malformed shape is a named error (FR-001,
  FR-007).
- The image sniffer names PNG, JPEG, GIF, and WebP by
  magic bytes and gives the staging extension
  (FR-007).
- The `fs.write` chunk builder renders the proven
  body shapes for one file: 512 KiB chunks,
  `overwrite` on the first, `append` after,
  `create_parent` set, offsets cumulative (FR-004).

## Phase 2: Noise upload routes

- `noise.rs`: `NoiseClient::fs_write(path, offset,
data_base64, overwrite, append)` posts the proven
  body to `/fs/write`, `fs_stat(path)` posts `{path}`
  to `/fs/stat`, and `fs_delete(path)` posts
  `{path, recursive: false}` to `/fs/delete`, all
  through the same exchange and envelope unwrap the
  lifecycle calls use, with the operation name in log
  and error lines. The routes and body shapes are the
  probe-proven ones (FR-004).

## Phase 3: Generic client

- `client.rs`: `Operation::MediaUpload`, log name
  `media_upload`, doc name "Media upload", one
  registry row with the web candidate and the
  explicit-failure degradation (FR-013).
- `Client::stage_reference(bytes, extension)` writes
  one file under a unique per-request path in chunks,
  verifies the `fs.stat` size, and returns the path.
  A failure deletes the partial file and names the
  cause. `Client::delete_staged(path)` deletes one
  staged file, best-effort with a registry-shape log
  line (FR-004, FR-014).
- `Client::harvest_images` gains an exclusion list:
  the staged paths never count as results, so a
  history carrying only the references polls to the
  bound and fails named (FR-012). The chunk size is a
  client field so tests shrink it to script multi-chunk
  uploads.

## Phase 4: HTTP surface

- `http.rs`: routing gains `POST /v1/images/edits`.
- The handler reads the body under the 52 MiB bound,
  parses the multipart form, and validates `prompt`
  (required, non-empty, 4000 characters), `image`
  (one to four files, supported format, 10 MiB each),
  `mask` (at most one file, same rules), `n` (integer
  1 to 4, default 1), `size` (string, at most 32
  characters), and `response_format` (`b64_json`
  only, the default) before model resolution,
  mirroring generations. Ignored fields are not read
  (FR-006 to FR-011).
- Model resolution is the shared helper, unchanged,
  fed a synthetic body map carrying the form `model`
  field (FR-002, FR-003). The declared model prompt,
  when configured, precedes the edit instruction.
- The handler stages the references and the mask,
  creates the volatile session with the delete
  strategy whatever the model channel, sends the edit
  turn on the wait path bounded by the reply wait
  bound, harvests at most `n` images excluding the
  staged paths, and deletes the staged files and the
  session on every exit. A missing web credential
  fails at staging with the explicit error and no
  turn is sent (FR-004, FR-005, FR-014).
- Success answers `created` and `data` with one
  `b64_json` entry per harvested image. Failure
  answers 502 with the named cause. The log line
  carries model, `n`, size, and lengths only
  (FR-001, FR-015).

## Phase 5: Documentation

- `docs/capabilities.md`: the matrix gains the media
  upload row (gadget Unavailable, web Supported, both
  Supported through the web), and an image edits
  section states the endpoint with a cURL example,
  the `b64_json` contract, the volatile-delete
  session, the staged-file deletion, the honest `n`,
  `size`, and `mask` mapping, the ignored fields, the
  file bounds, and the web credential requirement
  (FR-013, FR-016).
- `docs/overview.md`: the endpoint list names edits
  beside generations. Current surface only.

## Phase 6: Verification

- Module tests: extraction with the `imagine_media`
  form beside the blob form, edit prompt cases with
  and without mask, multipart fixture parsing and
  malformed shapes, image sniffing, chunk body shapes
  (SC-001, SC-002, SC-004).
- Client tests: registry order and rows, staging over
  the fake Noise server with scripted chunk writes and
  stat, size mismatch, harvest exclusion of staged
  paths (SC-005, SC-006).
- HTTP tests: edit success with staging, session
  create, harvest, staged delete, and session delete
  recorded; denial, scope, unknown model, omitted
  model; format, field, file count, file format, and
  file size errors; mask conveyed; no-image 502 with
  deletes still recorded; missing web credential
  (SC-001 to SC-005).
- The docs matrix test passes with the new row
  (SC-006). Coverage stays at or above 90 percent
  where the gate applies; branch CI green on the
  exact head before the pull request opens (SC-007).
- Live verification after merge and deploy: one edit
  through a scoped token with no model field,
  `b64_json` decodes to an image, no volatile session
  or staged file left, URL format and file errors
  named, a normal completion on the same image.
