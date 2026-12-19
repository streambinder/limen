# Implementation Plan: Opt-Out for Automatic Mark-as-Read

**Feature Branch**: `feat/005-auto-mark-read`

**Created**: 2026-12-19

**Status**: Ratified with the specification on 2026-12-19,
with every recommendation: `SHIM_AUTO_MARK_READ`, both
channels gated, after-turn timing, main chat excluded,
strict parsing, cookie wording folded in, no deployment
wiring.

## Summary

Marking already exists and is unconditional; this cycle adds
only the opt-out gate. `config.rs` gains the boolean
convention for `SHIM_*` variables: `SHIM_AUTO_MARK_READ`,
default `true`, strict lowercase `true`/`false`, empty means
the default, anything else fails startup naming the
variable. The gate sits at the single `mark_seen` entry
point in `http.rs`, before the channel choice, so the plain,
tool-calls, streaming, and streaming-tools completion paths
all inherit it and neither the web seen call nor the gadget
op leaves the shim when the operator opts out. No new
dependency, no endpoint, payload, timing, or routing change.

## Phase 1: Configuration surface

- `config.rs`: `auto_mark_read: bool` on `Config`, default
  `true`; `parse_auto_mark_read` sets the boolean
  convention (FR-001, FR-002, FR-006). `from_env` reads
  `SHIM_AUTO_MARK_READ` and propagates the named error.
- Docs: `docs/configuration.md` gains the variable in the
  environment table and the opt-out in the web-channel
  section; the `SHIM_WEB_COOKIE` table row gains the
  one-time-seed wording. `docs/capabilities.md` records the
  opt-out in the marking-seen section; the routing table
  stays accurate as the default behavior (FR-008).

## Phase 2: The gate

- `http.rs`: `mark_seen` returns immediately when
  `auto_mark_read` is `false`, before the main-chat check
  and the channel choice (FR-003, FR-005, FR-007). Call
  sites do not change. With `true`, semantics are untouched
  (FR-004).

## Phase 3: Verification

- Unit tests beside the code, fake fixtures only: parser
  cases (unset, empty, `true`, `false`, whitespace, invalid
  naming the variable) in `config.rs`; gate cases in
  `http.rs` proving zero seen calls on both channels across
  the plain, tool-calls, and streaming paths with answers
  unchanged. The existing mark-seen test set passes
  unchanged (SC-001, SC-002, SC-003).
- `cargo fmt`, `cargo clippy --all-targets -- -D warnings`,
  the full test suite, and the coverage gate (SC-004).
- One signed commit for the cycle: specification, plan,
  tasks, implementation. Branch CI green on the exact head
  before the pull request opens.
- Live verification after merge and deployment: default
  behavior unchanged; the opt-out needs no deployment
  wiring, so no live check beyond the default.
