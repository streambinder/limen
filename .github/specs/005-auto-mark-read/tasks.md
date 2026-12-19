# Tasks: Opt-Out for Automatic Mark-as-Read

**Feature Branch**: `feat/005-auto-mark-read`

**Created**: 2026-12-19

**Status**: Ratified 2026-12-19 with every recommendation.

## Phase 1: Specification artifacts

- [x] T001 Record the ratification in the specification
- [x] T002 Write the plan and this task list

## Phase 2: Configuration surface

- [x] T003 Add `auto_mark_read` to `Config` with
      `parse_auto_mark_read`: default `true`, strict
      `true`/`false`, named startup error
- [x] T004 Document the variable and the opt-out in
      `docs/configuration.md` and `docs/capabilities.md`;
      add the one-time-seed wording to the cookie row

## Phase 3: The gate

- [x] T005 Gate `mark_seen` in `http.rs` before the channel
      choice, covering both channels and every completion
      path

## Phase 4: Verification

- [x] T006 Parser tests and both-channel gate tests beside
      the code, fake fixtures only; existing mark-seen
      tests unchanged
- [x] T007 `cargo fmt`, clippy with warnings denied, full
      test suite, coverage gate
- [ ] T008 Squash the cycle into one signed commit; branch
      CI green on the exact head; open the pull request
- [ ] T009 Live verification after merge and deployment:
      default marking unchanged
