# Tasks: Audio Speech

**Feature Branch**: `feat/010-audio-speech`

**Created**: 2026-12-20

**Status**: Ratified 2026-12-20 with every settled
question.

## Phase 1: Specification artifacts

- [x] T001 Record the ratification in the specification
- [x] T002 Record why no decision record is needed
      (Q-003)
- [x] T003 Write the plan and this task list

## Phase 2: Service patch

- [x] T004 `stream_http` service parameter threaded to
      `encrypt_http_request` and the reset frame,
      daemon by default
- [x] T005 `speak` socket op: validation, gadget voice
      route, bounded collection, base64 reply, refusal
      status, never raises
- [x] T006 Wire the patch into `docker/Dockerfile`
      after `patch_mark_seen`; mypy file list entry
- [x] T007 Patch tests: fake package, SDK speak cases,
      service threading, composition anchors

## Phase 3: Generic client

- [x] T008 `Operation::AudioSpeech` registry row,
      gadget candidate only, doc name "Audio speech"
- [x] T009 `Client::speak` over the gadget raw op with
      base64 decode and named errors

## Phase 4: HTTP surface

- [x] T010 Shared auth scope and model resolution
      helpers for models, completions, and speech
- [x] T011 `POST /v1/audio/speech` handler: input bound,
      format mapping and named errors, voice and speed
      ignored, raw bytes out, 502 on backend failure
- [x] T012 No session code on the speech path; log
      lengths only

## Phase 5: Documentation

- [x] T013 Capabilities matrix audio speech row and
      audio speech section
- [x] T014 Overview endpoint list names speech

## Phase 6: Verification

- [x] T015 Unit tests: patch, client decode and raw op,
      HTTP auth, scope, model omission, unknown model,
      format errors, input bound, mp3 and pcm answers
- [x] T016 Formatters, linters, coverage at or above
      90 percent where the gate applies
- [ ] T017 Branch CI green on the exact head; report
      for pull request verification
- [ ] T018 Live verification after merge and deploy
      (SC-001 to SC-006)
