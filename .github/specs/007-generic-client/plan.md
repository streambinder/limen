# Implementation Plan: Generic Client over Web and Gadget Adapters

**Feature Branch**: `feat/007-generic-client`

**Created**: 2026-12-19

**Status**: Ratified with the specification on 2026-12-19,
with every settled question: separate send and events
operations, neither credential excluded, events web first
for side sessions and gadget first for the main session, a
narrow operation set, the models list from explicit
configuration only, and one log line per adapter failure.

## Summary

One generic client (`crates/shim/src/client.rs`) sits
between the HTTP layer and the two adapters. The client
holds the operation registry as a static table: turn send,
turn events, history, cancel, and mark seen, each with
ordered adapter candidates, the capability each candidate
provides, and the declared degradation. The HTTP layer
calls operations on the client and never touches an
adapter. Send prefers the gadget adapter and falls back
to the web adapter on a transport failure. Events prefer
the web adapter for side sessions, through a per-session
`chat.subscribe` over the Noise tunnel, and the gadget
adapter for the main session. History moves from the
broken plain-HTTPS transport to `chat.history` over the
tunnel, which wires the web-only chat path end-to-end.
Cancel and mark seen keep their established behavior,
routed through the client. Every adapter failure logs one
line with operation, adapter, and cause. No new
dependency, no new configuration surface.

## Phase 1: Registry and client shell

- `client.rs`: the `Adapter` and `Operation` enums, the
  static registry table, candidate ordering per session
  kind, and the failure log line. The registry stays a
  table: no dynamic dispatch machinery (FR-002, FR-003,
  FR-006).
- The client owns the gadget client, the web credential
  channel, the tunnel gateway base, and the mark
  coalescing state. The shim holds the client and the
  reply drop; handlers call client operations only
  (FR-001).

## Phase 2: Web adapter operations over the tunnel

- `noise.rs`: the exchange keeps its response body, so
  `history` reads `chat.history` over the tunnel with the
  session scope the probes proved. The reply poll and the
  baseline read the tunnel history; the plain-HTTPS
  history method and its client leave the tree, because
  the transport is proven broken for VM-local routes
  (FR-011).
- `noise.rs`: `subscribe` opens `POST /chat/subscribe`
  with the session scope and the `delta_stream` and
  `chat_cancel` capabilities, reads NDJSON rows from the
  response body, filters rows by session, and normalizes
  each row to the event shape the translator already
  consumes. A denied or unknown session fails before the
  subscription is ready, so the caller falls back before
  any byte reaches the client (FR-004, FR-005, FR-007).
- `noise.rs`: the web send splits into send-only and
  send-with-history-poll, so a no-wait turn degrades to a
  send and a wait turn collects the reply (FR-011).

## Phase 3: Routing in the HTTP layer

- Turn send: the gadget candidate first; a transport
  failure logs and falls back to the web candidate when a
  web credential is configured. A rejected turn never
  falls back: the turn may already be delivered (FR-004,
  FR-015).
- Turn events: candidates in registry order. The web
  subscription opens and proves ready before the send; a
  failure logs and the next candidate serves. The hybrid
  flow drains the chosen events while the send worker
  waits; no deltas degrades to the wait text, joined
  equal to the non-streaming reply (FR-007, FR-008).
- Tool turns keep the buffered shape; widget distillation
  keeps its shape on every path that carries widgets
  (FR-009, FR-015).
- A mid-stream failure after chunks reached the client
  ends the stream with an error frame and no adapter
  switch (FR-005).
- Cancel on disconnect and automatic mark seen route
  through the client with the cycle 005 gate and the
  cycle 006 debounce unchanged (FR-012, FR-013).
- The models list stays explicit operator configuration;
  no session list call feeds it (FR-010).

## Phase 4: Documentation

- `docs/capabilities.md`: the routing table lists exactly
  the registry operations; the streaming section states
  per-session web deltas and the degradation order
  (FR-014).
- `docs/limitations.md`, `docs/overview.md`,
  `docs/configuration.md`, and `docs/authentication.md`:
  the routing text matches the registry and the wired
  web chat path (FR-014).

## Phase 5: Verification

- Unit tests beside the code, fake fixtures only:
  registry order per operation and session kind, failure
  log shape, subscription row filtering and
  normalization, tunnel history, send fallback, events
  fallback before the first byte, web-only streaming and
  non-streaming turns, mid-stream error, cancel and mark
  seen through the client (SC-001 to SC-006).
- A registry test reads the documentation routing table
  and checks the operation set matches (FR-014).
- Coverage stays at or above 90 percent where the gate
  applies; branch CI green on the exact head before the
  pull request opens (SC-007).
- Live verification on the reference deployment follows
  merge and deploy: streaming alias deltas, gadget-only
  wait reply, broken-cookie degradation, web-only turn,
  and disconnect cancel with `interrupted` history status.
