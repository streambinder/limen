# Feature Specification: Mark Seen Through the Noise Tunnel

**Feature Branch**: `feat/006-mark-seen-noise`

**Created**: 2026-12-19

**Status**: Ratified 2026-12-19 with every recommendation:
per-session debounce with a trailing mark, mark-only audit
scope, connect per mark window, full documentation
correction, and deployment as the live probe.

**Input**: Owner report, 2026-12-19: push notifications and
the unread dot keep arriving for a shim session driven by
integration tests, although automatic mark-as-read is on by
default since cycle 005. Root-cause report, same day: every
mark fails live with status 404, because the route is
VM-local and plain HTTPS cannot reach it. Owner decision:
route the mark through the Noise tunnel.

## Hypothesis Challenge

The request rests on three hypotheses. The evidence
confirms the first, narrows the second, and leaves the
third unproven.

Hypothesis 1: the mark fails because the transport is
wrong, not because the route, the credential, or the gate
is wrong. Confirmed by live evidence from the reference
deployment on 2026-12-19:

- Since the web credential went live at 08:58 CET, the
  journal holds 505 lines `web mark_seen status=404 Not
Found` and zero successes, one per completed test turn
  in the affected session (count read again at 10:30 CET;
  an earlier count the same morning read 336). The session
  identity is correct.
- The only other web operations in the journal are the
  credential derivation and one cookie rotation. No Noise
  tunnel activity exists: the tunnel client has never run
  live.
- The path is right: the reference client route table
  lists `chat.mark_seen` as `POST /api/chat/{thread_id}/seen`.
  In that client every gateway method rides the Noise
  tunnel to the VM. The route is VM-local; the plain-HTTPS
  gateway does not serve it.
- Unauthenticated probes from the deployment host return
  404 on the plain-HTTPS gateway for the seen route, the
  session list route, and the history route alike. The
  defect covers the whole plain-HTTPS tier, not the mark
  alone.
- History explains the late discovery. The plain-HTTPS
  mark shipped with the dual-credentials cycle and was
  never proven live: the reference deployment held no web
  credential, so marks went to the gadget socket and
  failed with 403. Cycle 004 supplied the credential and
  swapped 403 for 404. The cycle 005 gate works as
  specified; the call it gates is ineffective.
- The documentation claims otherwise. The capabilities
  routing table and the marking-seen section state that a
  web credential marks the session seen. That claim is
  false today and this cycle corrects it.

Hypothesis 2: the other plain-HTTPS operations share the
defect and need the same fix. Narrowed by a code audit on
`master` at the cycle 005 merge (`d0458c0`):

- `mark_seen` is the only plain-HTTPS operation wired into
  a live path (`http.rs`, after every completed non-main
  turn).
- `sessions_list` exists on the web client and no endpoint
  calls it. The routing table already says "not wired".
- `history` exists on the web client and only the Noise
  client's reply poll calls it. No endpoint calls
  `stream_turn`, so the poll is also unwired. The web-only
  chat path is not live.
- `cancel_turn` already rides the tunnel and is wired on
  client disconnect. Its body shape is inferred, not
  proven live, as the `noise.rs` module documentation
  states.

So one operation is live-broken, two are unwired and
broken by the same transport defect, and one is wired on
the right transport with an unproven body. The audit
scope is a ratification fork: fix the mark only and
document the rest, or route every operation now. Routing
`sessions_list` and `history` needs a tunnel exchange that
returns the response body; the current exchange drains the
body and returns the status only.

Hypothesis 3: the tunnel works live from the deployment
host with the shim TLS stack. Unproven, and the gating
probe could not run on 2026-12-19:

- The reference client connects with a Chrome TLS
  fingerprint. The shim uses rustls through
  `tokio-tungstenite`. Whether the gateway edge accepts a
  rustls WebSocket upgrade is not proven live; the module
  documentation already records this open point.
- The probe needs the derived credential. The shim owns
  it: the cookie state directory on the deployment host
  is root-only, the agent account cannot read it, cannot
  execute into the container, and holds no shim API key.
  The vaulted seed is stale by design (single owner,
  cycle 004) and must not seed a second derivation.
- The probe therefore needs one of: the owner runs a
  probe binary as root on the deployment host; the owner
  grants a temporary read on the state; or this cycle
  implements first and the deployment itself is the probe,
  with the journal status line as the verdict and a
  rollback that only loses the mark again.

Even with a working mark, one limit stands: a push
notification dispatched at assistant-message creation can
arrive before the post-turn mark. The unread dot clears;
a delivered push cannot be retracted. This cycle does not
promise notification suppression, only correct read state.

Alternatives considered:

- Plain HTTPS to the web origin with cookie and browser
  headers. Rejected as the primary route: no evidence the
  seen route exists on that edge, and the reference client
  proves the tunnel route. Kept as a fallback if the
  tunnel probe fails on TLS fingerprint.
- Mark earlier, on the inbound message, to beat the push.
  Rejected: it clears unread state while the Muse still
  works, a failed turn leaves a read conversation with no
  reply, and it does not fix the transport. The timing
  stays after the completed turn, as ratified in cycle 005.
- Accept and document, with the opt-out set in the
  deployment to stop the failure log lines. Rejected by
  owner decision on 2026-12-19.
- One tunnel connect per mark, no coalescing. Viable but
  wasteful at integration-test cadence (a turn every few
  seconds): each mark pays a WebSocket upgrade and a
  Noise handshake. Recorded as a fork against per-session
  debounce and a pooled tunnel.

## User Scenarios & Testing _(mandatory)_

### User Story 1 - Shim sessions stop showing as unread (Priority: P1)

A client drives a non-main session through the shim. Each
turn completes. The shim marks the session seen through
the Noise tunnel, and the app clears the unread state for
that conversation.

**Why this priority**: The mark is the feature. Today it
fails on every turn and the operator gets notifications
for machine-driven sessions.

**Independent Test**: Against the fake Noise server, a
completed non-main turn produces one tunnel exchange
`POST /api/chat/{id}/seen` for that session, and no
plain-HTTPS seen call. Live, the deployment journal shows
a success status line for the mark instead of 404.

**Acceptance Scenarios**:

1. **Given** a web cookie configured and marking on,
   **When** a turn completes in a non-main session,
   **Then** the shim sends the seen call through the
   Noise tunnel and logs the outcome status.
2. **Given** the same setup, **When** many turns complete
   in one session within a short window, **Then** the
   marks coalesce under the ratified design and the last
   mark still lands after the last turn.
3. **Given** any setup, **When** a turn completes in the
   main chat, **Then** nothing is marked, as today.

---

### User Story 2 - A tunnel failure never harms the turn (Priority: P1)

The gateway refuses the tunnel, the handshake fails, or
the exchange times out. The turn answer is unchanged, the
failure is logged with operation, channel, and status,
and chat keeps working on the gadget channel.

**Why this priority**: The mark is best-effort by design
since before cycle 005. A new transport must not weaken
that contract.

**Independent Test**: Fake Noise server variants (upgrade
refused 401/403, handshake failure, reset, timeout, error
status) each leave the turn answer at 200 and produce one
log line, with no retry storm.

**Acceptance Scenarios**:

1. **Given** the gateway refuses the tunnel upgrade with
   401 or 403, **When** a turn completes, **Then** the
   mark is a best-effort miss, logged, never an error to
   the client.
2. **Given** the tunnel exchange times out, **When** the
   mark task ends, **Then** the turn already returned and
   no further mark attempt follows for that turn.
3. **Given** `SHIM_AUTO_MARK_READ=false`, **When** a turn
   completes, **Then** no tunnel opens and no gadget op
   is sent, exactly as cycle 005 specifies.

---

### User Story 3 - The documentation states the true routing (Priority: P2)

An operator reads the capabilities documentation. The
routing table and the marking-seen section describe the
tunnel route, the unwired operations as unwired, and the
push-notification limit. No page claims a plain-HTTPS
mark works.

**Why this priority**: The false claim hid this defect
for two cycles. The correction is part of the fix.

**Independent Test**: Read the rendered documentation
against the code routing; every row matches a wired path
or says "not wired".

**Acceptance Scenarios**:

1. **Given** the merged cycle, **When** an operator reads
   the routing table, **Then** the mark row names the
   Noise tunnel and the session-list row stays honest.
2. **Given** the marking-seen section, **When** an
   operator reads it, **Then** it states the best-effort
   semantics and the delivered-push limit.

### Edge Cases

- What happens without a web cookie? Today's behavior
  stands: the gadget `mark_seen` op goes out, the service
  answers 403, the shim logs and ignores. The tunnel
  needs the derived credential and stays closed.
- What happens when the credential is dead or derivation
  fails? The mark degrades alone: logged miss, chat
  intact, refresh loop unchanged.
- What happens on a 401 or 403 from the seen exchange
  itself? A best-effort miss, as `cancel_turn` treats it
  today. No re-derivation retry inside the mark: the
  12-hour refresh owns credential renewal, and the next
  turn marks again. Ratification may add one re-derive
  and retry, mirroring the plain-HTTPS client.
- What happens at integration-test cadence, a turn every
  few seconds for minutes? The ratified coalescing design
  bounds tunnel connects; marks never queue unboundedly
  and never block a turn.
- What happens when two sessions complete turns at once?
  Marks are per session; coalescing one session never
  drops the mark of another.
- What happens on shutdown with a pending coalesced mark?
  The mark is best-effort: a lost final mark leaves the
  session unread until the next turn or a manual read.
  No shutdown flush is promised unless ratification adds
  one.
- What happens to the plain-HTTPS `mark_seen` method?
  It leaves the web client, or stays only if ratification
  keeps a fallback. Dead code with a false claim is what
  hid the defect; the default is removal.
- What body does the seen exchange carry? The reference
  client sends no body. The plain-HTTPS call sent a
  `thread_id` JSON body. The tunnel exchange mirrors the
  reference client unless the live probe proves otherwise.

## Requirements _(mandatory)_

### Functional Requirements

- **FR-001**: With a web credential configured, the shim
  MUST mark a completed non-main turn seen through the
  Noise tunnel: one exchange `POST /api/chat/{id}/seen`
  on the daemon service, mirroring `cancel_turn`. The
  plain-HTTPS seen call MUST NOT remain on the live path.
- **FR-002**: The mark MUST stay best-effort and
  fire-and-forget on its own task: failure logged with
  operation, channel, and status, never delaying or
  failing the turn, never retrying without bound.
- **FR-003**: A 401 or 403 on the tunnel upgrade or on
  the seen exchange MUST be a best-effort miss, as
  `cancel_turn` treats it today.
- **FR-004**: `SHIM_AUTO_MARK_READ=false` MUST open no
  tunnel and send no gadget op. The cycle 005 gate, its
  parsing, and its default MUST NOT change.
- **FR-005**: The main chat MUST never be marked, on any
  transport, for any value of the opt-out.
- **FR-006**: Without a web cookie, marking MUST keep
  today's gadget-op behavior and its logged 403 miss.
- **FR-007**: Tunnel connects for marks MUST be bounded
  under sustained turn cadence by the ratified design:
  per-session debounce/coalescing, a pooled tunnel, or a
  recorded decision to connect per mark. Marks for
  distinct sessions MUST NOT coalesce into one.
- **FR-008**: The tunnel exchange MUST have a bounded
  timeout, as `cancel_turn` does today. A timeout ends
  the mark task; it never hangs and never blocks a turn.
- **FR-009**: The credential MUST come from the shared
  cell at connect time, as `cancel_turn` does today, so
  the 12-hour refresh swaps it without a restart. No new
  credential source, no second cookie owner.
- **FR-010**: The audit of the plain-HTTPS tier MUST be
  recorded in the documentation: `sessions_list` and
  `history` are unwired today and their plain-HTTPS
  transport is broken by the same defect. Ratification
  decides whether this cycle also routes them through
  the tunnel (which needs a body-returning exchange) or
  documents them as not wired.
- **FR-011**: The documentation MUST correct every claim
  that a plain-HTTPS mark works: the capabilities routing
  table, the marking-seen section, and any configuration
  text that names the seen route. The marking section
  MUST state the delivered-push limit.
- **FR-012**: No new dependency. The tunnel client, the
  credential cell, and the fake Noise server fixtures
  already exist.
- **FR-013**: The live verdict MUST be recorded before
  the cycle closes: journal evidence of a successful
  mark status from the reference deployment, or the
  recorded failure that sends the design to the fallback
  route. A green test suite alone does not close the
  cycle, because green tests hid this defect.

### Key Entities

- **Mark task**: One best-effort seen call for one
  session, spawned after a completed non-main turn,
  gated by `SHIM_AUTO_MARK_READ`, routed to the tunnel
  with a web credential and to the gadget op without one.
- **Coalescing window**: The ratified bound that merges
  repeated marks for one session under sustained cadence
  while still landing a final mark after the last turn.

## Success Criteria _(mandatory)_

### Measurable Outcomes

- **SC-001**: Against the fake Noise server, tests prove
  the seen exchange verb, path, and session, the
  401/403 miss, the timeout miss, and the opt-out opening
  no tunnel, across the plain and streaming completion
  paths.
- **SC-002**: Coalescing tests prove the connect bound
  under a burst of turns in one session and independent
  marks for two sessions, under the ratified design.
- **SC-003**: No plain-HTTPS seen call remains on the
  live path; a search of the code shows the seen route
  only on the tunnel exchange and in tests.
- **SC-004**: Unit coverage stays at or above 90 percent,
  with the new code covered beside the code on fake
  fixtures.
- **SC-005**: The reference deployment journal shows a
  successful mark status after deployment and no further
  404 mark lines, recorded in the cycle artifacts.
- **SC-006**: The documentation routing table matches
  the code: every row wired as stated or marked not
  wired, and the marking section states the push limit.

## Assumptions

- The owner ratified the tunnel route and every fork
  recommendation on 2026-12-19. The forks below record
  the ratified design.
- Fork 1, coalescing design. Recommendation: per-session
  debounce with a short window and a trailing mark, one
  tunnel connect per window. A pooled long-lived tunnel
  adds lifecycle and reconnect state the shim does not
  have today; connect-per-mark is simplest and wasteful
  at test cadence.
- Fork 2, audit scope. Recommendation: fix the mark in
  this cycle; document `sessions_list` and `history` as
  not wired with a broken plain-HTTPS transport, and
  remove or quarantine the dead plain-HTTPS methods so
  no false claim survives. Routing them needs a
  body-returning exchange and a caller that does not
  exist yet.
- Fork 3, tunnel lifecycle. Recommendation: connect per
  mark window and close, mirroring `cancel_turn`. A
  pooled tunnel is a separate design with keepalive,
  reconnect, and credential-rotation handling.
- Fork 4, documentation scope. Recommendation: correct
  the routing table, the marking-seen section, and the
  configuration web-channel text in this cycle, including
  the delivered-push limit. Memory files outside the
  repository get the same correction at deployment.
- Fork 5, live probe order. Recommendation: implement
  behind the existing gate, deploy, and read the journal
  verdict; the failure mode is the status quo (marks
  fail, chat intact), so the deployment is a safe probe.
  The alternative is an owner-run root probe binary
  before implementation, which proves the handshake
  earlier at the cost of a throwaway harness that reads
  credential state outside the shim.
- The seen exchange body mirrors the reference client:
  no body. The live verdict confirms or corrects it.
- Push notifications already delivered stay delivered.
  This cycle fixes read state, not notification dispatch.
