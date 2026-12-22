# Tasks: Classifier API

**Status**: Ratified 2026-12-22. One cycle, one pull
request, one signed commit. T009 runs after merge
and deploy.

## Phase 1: Specification

- [x] T001 Owner ratifies spec.md, plan.md, Q-001 to
      Q-008, and decision 0011.

## Phase 2: Decisions module

- [x] T002 Add `crates/shim/src/decisions.rs`:
      request validation with every bound and named
      code, the classifier prompt with delimited
      state and renamed keys, strict answer
      validation with renormalization, derived
      fields, and the correction prompt. Unit tests
      beside the code.
- [x] T003 Share the tool-call reply slip repair
      with the decisions parser in
      `crates/shim/src/tools.rs`, with the existing
      tool-call tests unchanged and green.

## Phase 3: Endpoint

- [x] T004 Add the decisions title prefix, creation
      path, and delete-only sweep row in
      `crates/shim/src/client.rs`, with tests.
- [x] T005 Add the deadline config key
      `SHIM_DECISIONS_TIMEOUT_S` in
      `crates/shim/src/config.rs`, with tests.
- [x] T006 Serve `POST /v1/decisions` in the HTTP
      layer: auth and model resolution as
      completions, body bound, one fresh session
      deleted on every exit, one batch turn, at most
      two correction turns for failed questions only,
      named 502 and 504 errors, counts-and-timings
      logs. Fake-gateway integration tests.

## Phase 4: Docs

- [x] T007 Document the endpoint and its honest
      limits in `docs/capabilities.md`, the env line
      in `docs/configuration.md`, the limits in
      `docs/limitations.md`, and the endpoint list
      in `docs/overview.md`. Human what and how only.

## Phase 5: Verification

- [x] T008 Full local suite, formatters, clippy,
      coverage. Branch CI green on the exact head
      before the pull request opens.
- [ ] T009 After merge and deploy: live probe of a
      representative batch reports the parse success
      rate and the p50 and p95 latency. The session
      list returns to its pre-test size, by deletion
      and never by archive. No accuracy or
      calibration claim is made from the probe.
