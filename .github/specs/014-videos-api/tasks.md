# Tasks: Videos API

**Status**: Ratified 2026-12-22. One cycle, one
pull request, one signed commit. T002 ran before
the harvest parser was written. The live check
runs after merge and deploy.

## Phase 1: Specification

- [x] T001 Owner ratifies spec.md, plan.md, Q-001 to
      Q-010, decision 0010, and the constitution Pull
      Only amendment.

## Phase 2: Probe

- [x] T002 Live probe: one video turn in a volatile
      session. Confirm the widget shape, the
      `data.videos[]` field names, the path form,
      `fs.read` paging on the video path, and the
      generation time. Record the shape in the spec
      hypothesis section. Delete the probe session.

## Phase 3: Store and harvest

- [x] T003 Add `crates/shim/src/videos.rs` with the
      job store: opaque IDs, ownership-hash scoping,
      status and progress, active, record, and byte
      caps, retention expiry, oldest-finished
      eviction, and the job object shape. Unit tests
      beside the code.
- [x] T004 Extend `crates/shim/src/images.rs` with
      video reference extraction from the probe
      shape: widget entries, presentation resources,
      text paths, strict path classes, audio and
      remote URLs skipped, deduplication by path.
      Unit tests beside the code.
- [x] T005 Add the video harvest to
      `crates/shim/src/client.rs` on the media
      harvest registry row: history poll to the job
      deadline, `fs.read` paging, 64 MiB bound,
      named failures. Reuse the image paging code
      where the shape is shared.

## Phase 4: Endpoints

- [x] T006 Serve `POST /v1/videos` in the HTTP
      layer: multipart form and the JSON form if
      Q-002 ratifies it, field validation with named
      400s, auth and model resolution matching
      completions, reference staging, missing web
      credential failing before a record exists, and
      the spawned job task with volatile delete on
      every exit.
- [x] T007 Serve `GET /v1/videos/{id}` and
      `GET /v1/videos/{id}/content` with ownership
      scoping, the not-ready and failed answers of
      Q-006, and the variant rule.
- [x] T008 Serve list and delete if Q-003 ratifies
      them: token-scoped list newest first, delete
      removing the record with best-effort cancel
      and session close.
- [x] T009 Register the surface in the capabilities
      matrix; keep the docs matrix test green. Fold
      the unknown `delta.*` event log line only if
      Q-010 ratifies it here.

## Phase 5: Docs

- [x] T010 Document the endpoints and a cURL example
      in `docs/capabilities.md` and the retention,
      restart, and honesty limits in
      `docs/limitations.md`. Human what and how only.
- [x] T011 Record decision 0010 and the constitution
      Pull Only amendment as ratified in T001.

## Phase 6: Verification

- [ ] T012 Full local suite, formatters, clippy,
      coverage. Branch CI green on the exact head
      before the pull request opens.
- [ ] T013 After merge and deploy: one live job
      end-to-end. Create, poll to completed,
      download the MP4, confirm the session list
      returns to baseline and the job expires or
      deletes clean.
