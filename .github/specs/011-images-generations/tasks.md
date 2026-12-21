# Tasks: Images Generations

**Feature Branch**: `feat/011-images-generations`

**Created**: 2026-12-21

## Phase 1: Media extraction module

- [x] T001 `images.rs`: reference extraction from a
      history value, deduplicated by blob ID, remote and
      non-image references skipped (FR-010).
- [x] T002 Generation prompt builder from `prompt`,
      `n`, and `size` (FR-006, FR-007).
- [x] T003 `fs.read` page decoder with named errors
      (FR-010, FR-012).
- [x] T004 Tests beside the code with fixture history
      events in the proven shapes.

## Phase 2: Noise harvest route

- [x] T005 `NoiseClient::fs_read` on `POST /fs/read`
      through the lifecycle exchange and envelope unwrap.

## Phase 3: Generic client

- [x] T006 `Operation::MediaHarvest` registry row,
      web candidate only (FR-011).
- [x] T007 `Client::harvest_images`: history poll
      bound, `fs.read` paging, per-image byte bound,
      registry-shape failure logs (FR-010, FR-012).
- [x] T008 Registry and docs matrix tests updated
      with the media harvest row.

## Phase 4: HTTP surface

- [x] T009 Route `POST /v1/images/generations` with
      shared auth and model resolution (FR-001 to FR-003).
- [x] T010 Field validation with named 400 errors:
      prompt, `n`, `size`, `response_format`; ignored
      fields unread (FR-005 to FR-009).
- [x] T011 Volatile-delete session, wait turn,
      harvest, `created` and `data` answer, named 502
      failures, lengths-only log (FR-004, FR-012, FR-013).
- [x] T012 HTTP tests: success with create and delete
      recorded, auth and model cases, field errors, bound
      exactness, no-image and missing-credential failures.

## Phase 5: Documentation

- [x] T013 Capabilities matrix row and images section
      with an example (FR-011, FR-014).
- [x] T014 Overview endpoint list names images.

## Phase 6: Verification

- [x] T015 Format, clippy, and the full test suite
      green locally; coverage at or above the gate.
- [x] T016 Branch pushed, CI green on the exact head,
      pull request opened with one signed commit.
- [ ] T017 Live verification after merge and deploy:
      scoped-token generation, decoded image bytes, no
      volatile session left, named errors, normal
      completion on the same image.
