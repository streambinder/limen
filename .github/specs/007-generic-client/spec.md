# Feature Specification: Generic Client over Web and Gadget Adapters

**Feature Branch**: `feat/007-generic-client`

**Created**: 2026-12-19

**Status**: Ratified by the repository owner on
2026-12-19, with every question settled as recorded
below. Decision 0006 is accepted with it.

**Input**: Owner direction, 2026-12-19: build one generic
client above two adapters, a web adapter and a gadget
adapter. The adapter name is "web", not the token name,
because "web" is clearer. The client exposes the union of
the operations both adapters can serve. The consumer of
the client does not know which adapter serves an operation.
Behind the client, each operation tries its adapters in
order of power for that operation: the web adapter first
where the web credential is stronger, for example streaming
completions, then the gadget adapter. The client fails only
when no adapter is configured or every adapter fails. A
fallback to the weaker adapter degrades capability and
keeps the request working: a completion without streaming
is still a completion. Every adapter failure is logged.

## Hypothesis Challenge

The request rests on four hypotheses. The evidence of
2026-12-19 confirms the first two, narrows the third, and
leaves the fourth as a ratification fork.

Hypothesis 1: side-chat streaming is impossible, so a
completion on a session alias can never stream. Refuted.

- The endpoint census of 2026-12-19 (457 gateway routes
  graded by evidence, third-party clients read in source)
  found per-session subscription in active clients: a
  `chat.subscribe` call with a `session_id` and the
  `delta_stream` capability delivers live deltas for that
  session under the web credential.
- Probe P1 proved the shape live on the reference
  deployment, 2026-12-19: a gadget-initiated turn in an
  existing side chat delivered `delta.message_start`,
  five `delta.text_append` rows, and `delta.message_done`
  on a per-session web subscription. A web-initiated turn
  in the same session streamed the same way.
- The subscription rejects a session that does not exist
  yet (`not_found`). Alias sessions exist, so the
  production shape is unaffected. The stream also carries
  global rows (`sessions.updated` and peers); the consumer
  filters by `session_id`.
- The proven fact from November stands for the gadget
  credential: its subscription delivers deltas only for
  the main session. The gap is credential and subscription
  shape, not a server limit. The parked streaming work
  un-parks.

Hypothesis 2: the web credential serves the operations the
gadget credential cannot, over the tunnel the shim already
owns. Confirmed by probes P2 to P4, 2026-12-19:

- `chat.cancel` with body `{"session_id": ...}` answered
  `{"cancelled": true, "message_id": ...}`. The last delta
  arrived 0.2 seconds after the cancel. The final reply in
  history carries status `interrupted`, truncated
  mid-sentence. The body the shim already sends is right;
  only the end-to-end shim path is unverified live.
- `sessions.list` over the tunnel returns entries with
  `title`, `unread_count`, `snippet`, `status`,
  `is_primary`, `is_thread`, `pinned`, and `archived`.
  The owner ruled on 2026-12-19 that `/v1/models` stays
  populated only by explicit operator configuration, so
  this cycle does not wire the session list. The proven
  route stays available to later cycles.
- `chat.history` over the tunnel returns `chat_events`
  for a side chat. The web-only chat path can be wired:
  its reply poll stops being dead code.
- `chat.mark_seen` already rides the tunnel since cycle
  006, with a live 200 verdict. The tunnel, the
  derivation, and the credential are production-proven
  parts. This cycle routes operations through them; it
  builds no new transport.

Hypothesis 3: per-operation routing decided at each call
site scales to the operation set. Narrowed to false.

- Today four operations route by hand: mark seen, cancel,
  and the unwired session list and history. Each call site
  re-decides credential, transport, fallback, and logging.
  The census counts about 105 routes with proven web
  usability. Even the small subset this cycle wires
  doubles the call-site decisions.
- The degradation rules differ per operation and live
  nowhere: mark seen fails silent, cancel degrades to a
  local stop, streaming degrades to the wait path. A registry states each rule
  once, next to the operation.
- The documentation routing table is maintained by hand
  and has already drifted false once (cycle 006). A
  registry the docs are checked against ends that class
  of drift.

Hypothesis 4: the web adapter should serve a chat turn
end-to-end before the gadget adapter is tried. Unproven,
and the evidence cuts both ways. The owner settled the
fork on 2026-12-19: neither credential is excluded. A
deployment with only the gadget credential works, a
deployment with only the web credential works, and a
deployment with both gets the best combination of the
two. Capability degrades per operation to what the
configured credentials provide.

- For web-first: the web credential is stronger for the
  turn as a whole. It streams every session, cancels,
  marks seen, and reads history. One adapter owns the
  turn lifecycle. A web-only deployment needs no second
  path.
- Against web-first: the gadget send path carries proven
  behavior the web send does not. The wait path, widget
  distillation, image input, tool-call correction turns,
  and the device identity of the turn all live on the
  gadget channel. Probe P1 proved the hybrid shape: send
  through the gadget, stream events through the web
  subscription. The hybrid streams and keeps every proven
  behavior. Web send stays the fallback for a deployment
  with no gadget credential.
- The owner direction orders adapters by power per
  operation, and the settled reading is separate send and
  events operations, each with its own order: send
  prefers gadget, events prefer web. That is the best
  combination when both credentials are configured, and
  each single-credential deployment degrades along the
  same registry: gadget-only sends and waits, web-only
  sends and streams through the web adapter.

One collision needs a recorded decision. The constitution
constraint "Dual Credentials" states: "Chat turns use the
gadget credential: the gadget channel owns the wait path
and the subscription." The generic client replaces that
sentence: operations declare ordered adapters, and the
subscription for a side chat moves to the web adapter.
Decision 0006 records the amendment. Ratifying this
specification ratified the amendment; the constitution
text carries it from this cycle.

## User Scenarios & Testing

### User Story 1 - Streaming completion on a session alias (Priority: P1)

An OpenAI client sends a streaming completion to a session
alias. The web credential is configured. Reply text arrives
as live chunks while the agent writes, then the stream
closes with the finish reason. The same request with no web
credential returns the complete reply through the wait
path, on the same endpoint, with no client change.

**Why this priority**: streaming alias sessions is the
capability the census and probe P1 unlock. It is the
reason the cycle exists.

**Independent Test**: point a streaming client at an alias
model on a deployment with both credentials and watch
chunks arrive before the reply completes. Remove the web
credential, restart, repeat: one complete reply, no error.

**Acceptance Scenarios**:

1. **Given** both credentials configured, **When** a
   streaming completion targets a session alias, **Then**
   delta chunks arrive live and the joined chunks equal
   the final reply text.
2. **Given** only the gadget credential, **When** the same
   request runs, **Then** the reply arrives complete
   through the wait path and the journal records the
   degradation once per request.
3. **Given** a streaming request with tool definitions,
   **When** the reply is a tool call, **Then** the client
   receives the tool call in the established buffered
   shape, unchanged from today.

---

### User Story 2 - Graceful fallback with logged failures (Priority: P1)

The web adapter fails: the cookie is rejected, the tunnel
drops, or the derivation is down. Requests keep working
through the gadget adapter with reduced capability. The
journal names the operation, the adapter, and the cause of
each failure. A request fails to the client only when every
configured adapter fails or none is configured.

**Why this priority**: the owner direction makes graceful
degradation the client contract. A stronger adapter that
can break the weaker path is a regression.

**Independent Test**: configure a web credential that
derives, then break it (revoke the session), and run a
completion, a models list, and a disconnect-cancel. All
three succeed degraded; the journal shows each web failure
and each fallback.

**Acceptance Scenarios**:

1. **Given** a web adapter failure before the first byte
   reaches the client, **When** an operation runs, **Then**
   the next adapter serves it and the failure is logged.
2. **Given** a failure after streaming chunks reached the
   client, **When** the stream breaks, **Then** the stream
   ends with an error and no adapter switch happens
   mid-stream; the failure is logged.
3. **Given** no credential configured for an operation,
   **When** the operation runs, **Then** the client
   receives the established error shape for an unavailable
   channel and the journal states the cause.

---

### User Story 3 - Web-only deployment serves chat (Priority: P2)

A deployment with only the web credential serves
completions: send, live events, and history poll as the
reply source of last resort. Today that path is
implemented and unwired, and its history poll rides a dead
transport.

**Why this priority**: the generic client promise is the
union of both adapters. A union with a dead half is the
defect cycle 006 documented.

**Independent Test**: start the shim with a web credential
and no gadget credential. A non-streaming and a streaming
completion on a fresh session ID both return the reply.

**Acceptance Scenarios**:

1. **Given** only the web credential, **When** a completion
   runs, **Then** the reply returns through web send and
   events, or the history poll when events deliver nothing.
2. **Given** only the web credential, **When** the client
   disconnects mid-turn, **Then** the turn is cancelled
   through the web adapter.

---

### User Story 4 - Cancel and mark seen through the client (Priority: P3)

Client disconnect cancels the turn through the client
operation, web first, gadget degradation ignored as today.
Automatic mark seen keeps the cycle 005 gate and the cycle
006 debounce, routed through the client. Both behaviors
verify live end-to-end through the shim, closing the
unverified cancel path.

**Why this priority**: behavior exists; the cycle moves it
behind the client and proves it. No user-visible change is
the success criterion.

**Independent Test**: start a long alias turn, disconnect
the client, watch the reply stop in the session history
with status `interrupted`. Complete a turn and watch the
unread state clear.

**Acceptance Scenarios**:

1. **Given** both credentials, **When** the client
   disconnects mid-turn, **Then** the turn stops and the
   journal records the cancel outcome.
2. **Given** automatic mark read on, **When** a turn
   completes, **Then** the session is marked seen with the
   established debounce and no duplicate marks.

---

### Edge Cases

- The session does not exist yet and a streaming request
  targets its ID. The web subscription rejects unknown
  sessions. The client sends first or subscribes after the
  send creates the session, and degrades to the wait path
  when neither order yields events. No request fails for
  this reason alone.
- Two streaming requests target the same session at once.
  Each holds its own subscription and filters rows by
  session and message identity; neither receives the
  other's chunks as its own reply.
- The web token expires mid-stream. The stream fails
  logged; the next request re-derives through the
  established refresh and succeeds.
- The reply carries widgets or media references. Delta
  distillation keeps the established text shape; widget
  options still arrive as the numbered list.
- The main session streams. Its adapter order is Q-002;
  whichever order ratification picks, the main session
  never regresses below today's live deltas.

## Requirements

### Functional Requirements

- **FR-001**: The shim MUST expose one generic client to
  its HTTP layer. The HTTP layer MUST NOT call an adapter
  directly.
- **FR-002**: The client MUST hold an operation registry.
  Each operation declares its ordered adapter candidates,
  the capability each candidate provides, and the
  degradation when a weaker candidate serves.
- **FR-003**: The adapters are named web and gadget in
  code, logs, and documentation. The token name appears
  only where the wire protocol itself is described.
- **FR-004**: For each operation the client MUST try
  candidates in declared order, skipping unconfigured
  adapters. It MUST fail the operation only when every
  configured candidate fails or none is configured.
- **FR-005**: A fallback MUST NOT happen after response
  bytes reached the client. A mid-stream failure ends the
  stream with an error.
- **FR-006**: Every adapter failure MUST be logged with
  the operation, the adapter, and the cause class or
  status. Logs MUST NOT carry message contents, cookies,
  tokens, or keys (constitution, Logs).
- **FR-007**: A streaming completion on an existing
  session MUST deliver live delta chunks when the web
  adapter is configured, for gadget-initiated and
  web-initiated turns alike.
- **FR-008**: A streaming completion MUST degrade to the
  wait path when no candidate delivers deltas, and the
  joined reply MUST equal the non-streaming reply.
- **FR-009**: Tool-call replies MUST keep the established
  buffered shape in streaming and non-streaming modes.
- **FR-010**: `GET /v1/models` MUST list exactly the
  models the operator configured explicitly (aliases and
  scoped sessions), as today. The client MUST NOT populate
  the models list from a session list call. Scoped-key
  visibility is unchanged.
- **FR-011**: A web-only deployment MUST serve streaming
  and non-streaming completions end-to-end.
- **FR-012**: Client disconnect MUST cancel the turn
  through the client when a candidate supports cancel,
  and MUST degrade to a local stop otherwise.
- **FR-013**: Automatic mark seen MUST keep the cycle 005
  gate and cycle 006 debounce, routed through the client.
- **FR-014**: The documentation routing table MUST match
  the registry. A table row with no registry operation, or
  the reverse, is a defect the cycle removes.
- **FR-015**: Existing behavior with only the gadget
  credential MUST NOT regress: wait path, widget
  distillation, image input, tool calling, scoped keys,
  and session aliases keep their established shapes.

### Key Entities

- **Operation**: a named capability the HTTP layer asks
  for (turn send, turn events, history, cancel,
  mark seen), with ordered adapter candidates and
  a declared degradation.
- **Adapter**: one credential and transport pair. The web
  adapter owns the cookie derivation and the Noise tunnel.
  The gadget adapter owns the local socket to the SDK
  service.
- **Candidate**: one adapter's way to serve one operation,
  with the capability it provides (live deltas, buffered
  reply) and its failure modes.

## Success Criteria

### Measurable Outcomes

- **SC-001**: A streaming alias completion on the reference
  deployment delivers its first chunk before the reply
  completes, verified live in the deployment journal and
  the client transcript.
- **SC-002**: With the web credential removed, every
  established behavior passes its existing tests and a
  live alias completion returns through the wait path.
- **SC-003**: A broken web credential degrades completions,
  models, and cancel without a client-visible error, and
  each failure appears in the journal with operation,
  adapter, and cause.
- **SC-004**: The models list shows exactly the
  operator-configured aliases with and without the web
  credential; a scoped key sees only its session.
- **SC-005**: A web-only deployment answers a streaming
  and a non-streaming completion live.
- **SC-006**: Disconnect-cancel through the shim stops a
  long turn live; the history reply status reads
  `interrupted`.
- **SC-007**: Unit coverage stays at or above the
  constitution gate, and CI is green on the exact branch
  head before the pull request opens.

## Open Questions for Ratification

- **Q-001, turn operation shape**: settled by the owner
  on 2026-12-19. Separate send and events operations,
  send preferring gadget and events preferring web. A
  gadget-only deployment and a web-only deployment both
  serve turns; both credentials together give the best
  combination. Neither credential is excluded.
- **Q-002, main session order**: the gadget subscription
  already streams the main session, and per-session web
  subscription on the primary session is unproven. The
  events operation declares its candidate order per
  session kind: web first for side sessions, gadget first
  for the main session. A web-only deployment streams the
  main session through the web candidate or degrades to
  the history poll, logged.
- **Q-003, operation set boundary**: settled by the owner
  on 2026-12-19. This cycle wires turn send, turn events,
  history, cancel, and mark seen. Search, unread count,
  delete turn, and session rename/archive/delete stay out
  for later cycles on the same registry.
- **Q-004, models list population**: settled by the owner
  on 2026-12-19. `/v1/models` is populated explicitly by
  operator configuration only, as today with aliases and
  explicit per-session keys. No session list call feeds
  it, so no titles cache exists to decide.
- **Q-005, failure log shape**: settled by the owner on
  2026-12-19. One line per adapter failure at attempt
  time, same shape as the established mark-seen failure
  line.

## Out of Scope

- Media harvest and upload, speech synthesis, and session
  management endpoints. The census ranks them next; each
  is a later cycle on the same registry.
- Approval decisions, credential and wallet operations,
  and account automation. These never enter the registry.
- Gadget API adoption and the SDK pin bump. That stack is
  upstream draft work; the gadget adapter absorbs it when
  it merges, behind the same operation shapes.
- A second agent instance. One shim, one agent
  (constitution).
- Model session strategies (static, volatile, and
  resolve-or-create models configured through environment
  keys). The owner ordered this as the follow-up cycle
  after this cycle merges and deploys, 2026-12-19. It
  builds on the session operations the web adapter proves
  here.
