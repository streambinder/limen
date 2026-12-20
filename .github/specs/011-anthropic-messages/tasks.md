# Tasks: Anthropic Messages

**Feature Branch**: `feat/011-anthropic-messages`

**Created**: 2026-12-20

**Status**: Ratified 2026-12-20 with every settled
question.

## Phase 1: Specification artifacts

- [x] T001 Record the ratification and mapping losses
- [x] T002 Record why no decision record is needed
- [x] T003 Write the plan and this task list

## Phase 2: Translation module

- [x] T004 Request translation: system, text, image,
      tool history blocks, validation with named errors
- [x] T005 Tools and tool choice translation;
      `ToolChoice::Required` in the appendix
- [x] T006 Message object, error shape, SSE frames

## Phase 3: HTTP surface

- [x] T007 Surface parameter through the shared turn
      pipeline; `/v1/messages` route
- [x] T008 `x-api-key` auth; surface-shaped errors
- [x] T009 Anthropic SSE sink framing; buffered tool
      stream sequence

## Phase 4: Documentation and verification

- [x] T010 Capabilities, overview, authentication docs
- [x] T011 Tests green, fmt and clippy clean, branch CI
      green on the exact head, pull request opened
