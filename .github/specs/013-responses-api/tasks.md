# Tasks: Responses API

**Status**: Ratified 2026-12-22. One cycle, one pull
request, one signed commit. T010 runs after merge
and deploy.

## Phase 1: Specification

- [x] T001 Owner ratifies spec.md, plan.md, Q-001 to
      Q-008, decision 0009, and the constitution Pull
      Only amendment.

## Phase 2: Routing store

- [x] T002 Add `crates/shim/src/responses.rs` with the
      conversation store: opaque IDs, token-hash
      scoping, cap, TTL expiry task, per-conversation
      lock. Unit tests beside the code.
- [x] T003 Add cap and TTL config parsing with named
      startup errors in `crates/shim/src/config.rs`,
      with tests.

## Phase 3: Endpoints

- [x] T004 Serve `POST /v1/conversations`,
      `GET /v1/conversations/{id}`, and
      `DELETE /v1/conversations/{id}` in the HTTP
      layer, closing through the background queue.
- [x] T005 Serve `POST /v1/responses` non-streaming:
      input item translation, chaining by
      `previous_response_id` and `conversation`,
      `store: false` volatile path, output items,
      function tools, OpenAI error shapes.
- [x] T006 Serve streaming typed events with sequence
      numbers and terminal completed or failed events.
- [x] T007 Register the surface in the generic client
      capability matrix if a row is needed; keep the
      docs matrix test green.

## Phase 4: Docs

- [x] T008 Document endpoints and cURL examples in
      `docs/capabilities.md`, env lines in
      `docs/configuration.md`, limits in
      `docs/limitations.md`. Human what and how only.

## Phase 5: Verification

- [x] T009 Full local suite, formatters, clippy,
      coverage. Branch CI green on the exact head
      before the pull request opens.
- [ ] T010 After merge and deploy: live ten-turn chain
      shows one session start; delete closes the
      session; session list returns to baseline;
      parallel run measures start failures per request
      against the 2026-12-21 baseline.
