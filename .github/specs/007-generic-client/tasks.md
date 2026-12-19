# Tasks: Generic Client over Web and Gadget Adapters

**Feature Branch**: `feat/007-generic-client`

**Created**: 2026-12-19

**Status**: Ratified 2026-12-19 with every settled
question.

## Phase 1: Specification artifacts

- [x] T001 Record the ratification in the specification
- [x] T002 Accept decision 0006 and amend the constitution
      Dual Credentials constraint
- [x] T003 Write the plan and this task list

## Phase 2: Registry and client shell

- [x] T004 Add `client.rs`: adapter and operation enums,
      the static registry table, candidate ordering, and
      the failure log line
- [x] T005 Move gadget, web channel, tunnel base, and mark
      state behind the client; handlers call operations

## Phase 3: Web adapter over the tunnel

- [x] T006 Tunnel exchange keeps the response body;
      `history` reads `chat.history` over the tunnel
- [x] T007 Remove the plain-HTTPS history client; the
      reply poll reads tunnel history
- [x] T008 Add per-session `subscribe`: NDJSON rows,
      session filter, event normalization, ready signal
- [x] T009 Split the web send into send-only and
      send-with-history-poll

## Phase 4: Routing

- [x] T010 Turn send falls back gadget to web on a
      transport failure, logged; a rejected turn does not
- [x] T011 Turn events in registry order: web subscription
      ready before the send, fallback before the first
      byte, wait text when no deltas arrive
- [x] T012 Mid-stream failure ends the stream with an
      error frame, no adapter switch
- [x] T013 Cancel and mark seen through the client, gate
      and debounce unchanged

## Phase 5: Documentation

- [x] T014 Routing table lists exactly the registry
      operations; streaming section states the order
- [x] T015 Limitations, overview, configuration, and
      authentication routing text matches the registry

## Phase 6: Verification

- [x] T016 Unit tests: registry, log shape, subscription,
      history, fallbacks, web-only turns, degraded paths
- [x] T017 Formatters, linters, coverage at or above
      90 percent where the gate applies
- [ ] T018 Branch CI green on the exact head; report for
      pull request verification
- [ ] T019 Live verification after merge and deploy
      (SC-001 to SC-006)
