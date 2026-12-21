# Tasks: Images Edits

**Feature Branch**: `feat/012-images-edits`

**Created**: 2026-12-21

## Phase 1: Media module extensions

- [x] T001 `images.rs`: extraction keeps the
      `imagine_media` image path form beside the blob
      form, deduplicated by path (FR-012).
- [x] T002 Edit prompt builder from `prompt`, `n`,
      `size`, staged paths, and mask path (FR-005,
      FR-008, FR-009).
- [x] T003 Multipart form parser with named errors
      (FR-001, FR-007).
- [x] T004 Image magic-byte sniffer and staging
      extension (FR-007).
- [x] T005 `fs.write` chunk body builder, 512 KiB,
      overwrite first and append after (FR-004).
- [x] T006 Tests beside the code with fixture history
      events and a fixture multipart body.

## Phase 2: Noise upload routes

- [x] T007 `NoiseClient::fs_write`, `fs_stat`, and
      `fs_delete` on the proven routes through the
      lifecycle exchange and envelope unwrap (FR-004).

## Phase 3: Generic client

- [x] T008 `Operation::MediaUpload` registry row,
      web candidate only (FR-013).
- [x] T009 `Client::stage_reference`: chunked write,
      `fs.stat` size verify, partial delete on failure;
      `Client::delete_staged` best-effort (FR-004).
- [x] T010 Harvest exclusion list for staged paths
      (FR-012).
- [x] T011 Registry and docs matrix tests updated
      with the media upload row.

## Phase 4: HTTP surface

- [x] T012 Route `POST /v1/images/edits` with shared
      auth and model resolution (FR-001 to FR-003).
- [x] T013 Field and file validation with named 400
      errors: prompt, image count, format, and size,
      mask, `n`, `size`, `response_format`; ignored
      fields unread (FR-006 to FR-011).
- [x] T014 Staging, volatile-delete session, wait
      turn, harvest excluding staged paths, staged and
      session delete on every exit, `created` and
      `data` answer, named 502 failures, lengths-only
      log (FR-004, FR-005, FR-014, FR-015).
- [x] T015 HTTP tests: success with staging and
      deletes recorded, auth and model cases, field
      and file errors, mask conveyed, no-image and
      missing-credential failures.

## Phase 5: Documentation

- [x] T016 Capabilities matrix row and image edits
      section with a cURL example (FR-013, FR-016).
- [x] T017 Overview endpoint list names edits.

## Phase 6: Verification

- [x] T018 Format, clippy, and the full test suite
      green locally; coverage at or above the gate.
- [x] T019 Branch pushed, CI green on the exact head,
      pull request opened with one signed commit.
- [ ] T020 Live verification after merge and deploy:
      scoped-token edit, decoded image bytes, no
      volatile session or staged file left, named
      errors, normal completion on the same image.
