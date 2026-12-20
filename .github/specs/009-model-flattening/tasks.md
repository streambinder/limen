# Tasks: Model Flattening

**Feature Branch**: `feat/009-model-flattening`

**Created**: 2026-12-20

**Status**: Ratified 2026-12-20 with every settled
question.

## Phase 1: Specification artifacts

- [x] T001 Record the ratification in the specification
- [x] T002 Accept decision 0008
- [x] T003 Write the plan and this task list

## Phase 2: Configuration

- [x] T004 Remove the model alias list and the session
      alias map from `Config`; add `default_model`
- [x] T005 Prompt on `ModelDecl`;
      `SHIM_MODEL_<NAME>_PROMPT` parsing with refusal
      for an undeclared base or an empty prompt
- [x] T006 Token scope as a plain model name set;
      colon scope refuses startup with a named error
- [x] T007 Remove the session alias parser and the
      alias startup warnings

## Phase 3: Addressing

- [x] T008 Remove the prefixed resolver and the alias
      models list; flat list over names
- [x] T009 Omitted-model selection as a pure function
      over the reachable set and the default name
- [x] T010 Reachable set shared by list, scope check,
      and omitted-model selection

## Phase 4: Request routing

- [x] T011 Lowercase matching, flat explicit model,
      slash and unknown names answer 404
- [x] T012 Default model routing through the session
      source; declared models own their session
- [x] T013 Omitted model precedence in the handler
      with the named error
- [x] T014 Prompt key first, JSON prompt map second,
      prepended as a system line
- [x] T015 Response and log name the resolved model
      in lowercase

## Phase 5: Startup

- [x] T016 Discovery sets the default model name;
      declared collision logs and wins
- [x] T017 Scope validation after discovery; a scope
      may name the default model
- [x] T018 Startup gate: refuse only with no default,
      no declared model, and no web credential

## Phase 6: Documentation

- [x] T019 Capabilities and configuration text states
      the flat surface, the default, the prompt key,
      and the omitted-model precedence
- [x] T020 Authentication and overview wording
      matches; no removed configuration described

## Phase 7: Verification

- [x] T021 Unit tests: prompt keys, colon scope,
      scope naming the default, flat filtering,
      omitted-model precedence, prefixed refusal,
      default session routing, collision, cycle 008
      regression
- [x] T022 Formatters, linters, coverage at or above
      90 percent where the gate applies
- [ ] T023 Branch CI green on the exact head; report
      for pull request verification
- [ ] T024 Live verification after merge and deploy
      (SC-001 to SC-006)
