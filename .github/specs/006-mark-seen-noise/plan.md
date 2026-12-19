# Implementation Plan: Mark Seen Through the Noise Tunnel

**Feature Branch**: `feat/006-mark-seen-noise`

**Created**: 2026-12-19

**Status**: Ratified with the specification on 2026-12-19,
with every recommendation: per-session debounce with a
trailing mark, mark-only audit scope, connect per mark
window, full documentation correction, and deployment as
the live probe.

## Summary

The mark moves from plain HTTPS, which answers 404 because
the seen route is VM-local, to the Noise tunnel that
`cancel_turn` already uses. `NoiseClient::mark_seen` sends
one exchange `POST /api/chat/{id}/seen` with no body,
mirroring the reference client. `http.rs` keeps the cycle
005 gate and the main-chat exclusion, routes the web mark
to the tunnel, and coalesces repeated marks per session:
the first mark of a window sends at once, marks inside
the window collapse into one trailing mark, so tunnel
connects stay bounded at integration-test cadence. The
plain-HTTPS `mark_seen` and `sessions_list` methods leave
the web client; `history` stays for the unwired reply poll
and is documented as broken transport. No new dependency,
no new configuration surface.

## Phase 1: Tunnel mark

- `noise.rs`: `mark_seen` mirrors `cancel_turn`: connect
  from the credential cell, one exchange, close. A 401 or
  403 on the upgrade or the exchange is a best-effort miss
  (`Ok(false)`); any other failure is an error the caller
  logs. The outcome logs one line with operation, channel,
  and status (FR-001, FR-002, FR-003, FR-008, FR-009).
- Module documentation records the plain-HTTPS defect and
  the live-probe status of the tunnel (FR-010, FR-011).

## Phase 2: Routing and coalescing

- `http.rs`: the web mark builds the Noise client and
  calls `mark_seen`; the gadget fallback, the opt-out
  gate, and the main-chat exclusion do not change
  (FR-004, FR-005, FR-006).
- Per-session debounce state on the shim: a short window
  (10 seconds) bounds tunnel connects. The first mark
  sends immediately; further marks in the window schedule
  exactly one trailing mark at the window end. Sessions
  coalesce independently (FR-007).
- `web.rs`: remove the plain-HTTPS `mark_seen` and
  `sessions_list` methods and their tests; the 401
  re-derivation test moves to `history`. The module
  documentation states the transport defect (FR-010).

## Phase 3: Documentation

- `docs/capabilities.md`: the routing table names the
  Noise tunnel for mark seen; the session-list row states
  not wired with no working transport; the marking-seen
  section states the tunnel route, the coalescing, and
  the delivered-push limit (FR-010, FR-011).
- `docs/configuration.md`: the web-channel text names the
  tunnel route for marking (FR-011).

## Phase 4: Verification

- Unit tests beside the code, fake fixtures only: tunnel
  mark verb, path, empty body, 401/403 miss, denied
  upgrade miss, error status, timeout; debounce burst
  coalescing and two-session independence; opt-out opens
  no tunnel; main chat never marked (SC-001, SC-002).
- Coverage stays at or above 90 percent (SC-004).
- Branch CI green on the exact head before the pull
  request opens. The deployment is the live probe: the
  journal verdict is recorded before the cycle closes
  (FR-013, SC-005).
