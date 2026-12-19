# Tasks: Mark Seen Through the Noise Tunnel

**Feature Branch**: `feat/006-mark-seen-noise`

**Created**: 2026-12-19

**Status**: Ratified 2026-12-19 with every recommendation.

## Phase 1: Specification artifacts

- [x] T001 Record the ratification in the specification
- [x] T002 Write the plan and this task list

## Phase 2: Tunnel mark

- [x] T003 Add `NoiseClient::mark_seen`: one tunnel
      exchange, no body, 401/403 best-effort miss, status
      log line
- [x] T004 Remove the plain-HTTPS `mark_seen` and
      `sessions_list` methods from `web.rs`; move the 401
      re-derivation test to `history`

## Phase 3: Routing and coalescing

- [x] T005 Route the web mark in `http.rs` to the Noise
      client; gate, main-chat exclusion, and gadget
      fallback unchanged
- [x] T006 Add per-session debounce: first mark immediate,
      one trailing mark per window, sessions independent

## Phase 4: Documentation

- [x] T007 Correct `docs/capabilities.md`: routing table,
      marking-seen section, delivered-push limit
- [x] T008 Correct `docs/configuration.md` web-channel
      text

## Phase 5: Verification

- [x] T009 Unit tests: tunnel mark outcomes, debounce
      burst and independence, opt-out, main chat
- [x] T010 Formatters, linters, coverage at or above
      90 percent
- [x] T011 Branch CI green on the exact head, pull
      request, merge, deploy
- [x] T012 Record the live journal verdict (FR-013)

## Live verdict (FR-013)

Deployed 2026-12-19 10:49 CET as the probe. The journal
shows `noise mark_seen status=200` at 10:49:51, 10:50:01,
and 10:50:11 CET: one mark per 10-second window under
integration-test cadence, the trailing mark landing after
the last turn, zero failures and no further 404 lines
after the restart. The rustls tunnel handshake works live.
Chat stayed intact throughout; healthz green.
