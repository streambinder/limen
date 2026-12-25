# Implementation Plan: Streaming Resume

**Branch**: `feat/streaming-resume` | **Spec**: spec.md

## Summary

Bounded resume inside the web subscription task was
the gated design. The live probe of 2026-12-25 did
not prove replay after any cursor (evidence in
spec.md), so the cycle lands Q-006 only: a
per-subscription sequence summary logged when the
web subscription ends. No parser, no reconnect, no
cursor sent, no behavior change.

## Technical Context

- Rust shim. `crates/shim/src/noise.rs` owns the web
  subscription (`subscribe_task`, `normalize_row`,
  `forward_rows`); `translator.rs` owns text assembly;
  `client.rs` owns pre-first-byte retry, unchanged.
- Today `normalize_row` drops sequence fields,
  `subscribe_task` breaks on frame error or reset
  after the head, and the translator dedupes by text
  only. Replayed appends would duplicate.
- Third-party shape, code-called but semantics
  unexercised: `POST /chat/subscribe` body gains
  `after_stream_seq` and `after_chat_event_seq`.
  Census: subscribe rows carry `seq`; history events
  carry `seq` in the baseline numbering.
- Production volume is low (4 web subscribes,
  2026-12-19 to 2026-12-25, no mid-turn loss logged).
  Complexity budget is one loop change, no store, no
  config, no client surface.
- No new dependency. No constitution amendment: cursor
  state is per-subscription memory, deleted with it.

## Probe Gate (before parser code)

Live probe, root on the deployment host, kit pattern
of earlier probes: derive the web credential, write
the rotated jar back, fake values only in output,
session deleted at the end. One fresh session, one
long streaming turn (numbered lines, so gaps and
duplicates are countable), raw rows captured with
field names and sequence values, text redacted to
lengths.

1. Baseline subscribe, current body. Record which
   fields each row kind carries (`seq`, `stream_seq`,
   `chat_event_seq`, nested or top level), monotonicity
   per kind, and the done row shape.
2. Drop mid-turn after N appends, resubscribe with
   `after_stream_seq` = last seen, `after_chat_event_seq`
   = 0. Record first replayed row: exact continuation,
   overlap, gap, or full replay.
3. Repeat with the cursors swapped, then both set.
   Record which cursor the server honors.
4. Stale cursor (far past the end), zero cursor after
   completion, and unknown session. Record status and
   first row for each: error, empty stream, or replay.
5. Main chat subscribe with cursor, if reachable, and
   gadget credential subscribe: record scope answers.
   Gadget stays out of scope either way (Q-005).

Pass bar: one cursor kind replays exactly the rows
after it, bounded, with sequence fields present on
delta rows. Anything else stops the cycle at Q-006.

Result: NOT PROVEN. Resubscribe after completion
(zero, stream-only, chat-only, and both cursors)
answered a snapshot with `delta.message_done` and no
append replay; a stale cursor answered no delta row.
Field paths are recorded in spec.md.

## Design (Q-006 outcome)

- `SequenceSummary` in `noise.rs` observes accepted
  rows in `forward_rows`: counts, top-level `seq`
  first, last, maximum, and regressions, delta ordinal
  and `message_seq` on delta rows, and
  `chat_event_seq` in both proven nestings.
- `subscribe_task` logs one summary line when a
  subscription that reached its head ends, for any
  reason. No per-row logging, no row text.
- Nothing else changes: subscribe body, translator,
  gadget adapter, retry policy, docs, and client
  surface are untouched.

## Verification

- Unit test over fixture rows in the proven shapes:
  empty summary, delta ordinals, both `chat_event_seq`
  nestings, and a sequence regression.
- Full suite, clippy, coverage gate as usual.
- Live after deploy: a web-adapter streaming turn
  logs the sequence summary at subscription end.
  Generic terms in the PR body.
