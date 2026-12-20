# Tasks: Model Session Strategies

**Feature Branch**: `feat/008-model-session-strategies`

**Created**: 2026-12-20

**Status**: Ratified 2026-12-20 with every settled
question.

## Phase 1: Specification artifacts

- [x] T001 Record the ratification in the specification
- [x] T002 Accept decision 0007
- [x] T003 Write the plan and this task list

## Phase 2: Configuration

- [x] T004 Add model declaration types and the
      `SHIM_MODEL_<NAME>` pattern parser
- [x] T005 Add `SHIM_VOLATILE_STRATEGY` parsing with
      per-model override
- [x] T006 Add model token scope beside legacy session
      scope; refuse an undeclared model in a scope
- [x] T007 Startup warnings: legacy deprecation line and
      model-alias collision lines, model wins
- [x] T008 Session prompts accept a declared model name

## Phase 3: Lifecycle operations

- [x] T009 Tunnel lifecycle calls: start, rename,
      archive, delete, list, on the proven routes
- [x] T010 Registry rows and client operations for the
      five lifecycle operations, web adapter only,
      explicit missing-credential error
- [x] T011 Title resolution: newest non-archived match,
      duplicate choice logged, create and rename on miss
- [x] T012 Volatile creation with titled session and
      close per strategy; close failure logs one line

## Phase 4: Request routing

- [x] T013 Declared model routing with scope checks per
      key form; legacy addressing unchanged
- [x] T014 Volatile full-history prompt and close guard
      on success, failure, tools, stream, disconnect
- [x] T015 Models list from declarations filtered by
      scope; legacy list without declarations
- [x] T016 Startup gate accepts declared models alone

## Phase 5: Orphan sweep

- [x] T017 Pure orphan selection over list entries
- [x] T018 Sweep task beside the refresh loop: first run
      after startup, then hourly, silent without web

## Phase 6: Documentation

- [x] T019 Routing table lists exactly the registry
      operations; declared model semantics documented
- [x] T020 Configuration, authentication, and
      limitations text matches the implementation

## Phase 7: Verification

- [x] T021 Unit tests: parsing, scope, lifecycle shapes,
      title resolution, volatile lifecycle, sweep,
      models filtering, legacy regression
- [x] T022 Formatters, linters, coverage at or above
      90 percent where the gate applies
- [ ] T023 Branch CI green on the exact head; report for
      pull request verification
- [ ] T024 Live verification after merge and deploy
      (SC-001 to SC-007)
