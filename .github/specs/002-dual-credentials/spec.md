# Feature Specification: Dual Credentials with Per-Operation Routing

**Feature Branch**: `chore/sdd-onboarding`

**Created**: 2026-12-07

**Status**: Ratified

**Ratification**: Ratified by the repository owner on 2026-12-07. The plan step can start.

**Input**: User description: "Limen provides a generic API that, based on the configured downstream token or tokens, calls the web API or the SDK with the most powerful and applicable token for the specific use case."

## Hypothesis Challenge

The feature rests on one hypothesis: the shim reaches every
gateway operation only when it accepts both credentials and
routes each operation to the credential that applies best to
that operation.

Evidence, read in the current code and docs on 2026-12-07:

- The shim authenticates with a gadget credential only. The
  constitution v1.0.0 forbids web credentials ("No Web
  Credentials"). `docs/authentication.md` states the gadget
  credential reaches the chat routes only: history, stream,
  subscribe, and stream events. It does not reach session
  management routes. `docs/overview.md` states the web
  channel "is not wired into the shim" and "stays open for
  future use if a distinction is found that justifies it".
- A scope probe run on 2026-11-22 with the device credential
  confirms the limit: `chat.mark_seen`, `chat.cancel`,
  `chat.search`, `chat.unread_count`, `chat.delete_turn`,
  `chat.poke`, and every `session.*` route answer 403. The
  device credential reaches exactly four routes:
  `chat.history`, `chat.stream`, `chat.subscribe`, and
  `chat.stream_events`.
- The token derived from the gadget access token keeps the
  gadget scope. The probe used that derived token and got the
  same 403 answers on mark seen and cancel. The derived token
  does not unlock web capabilities.
- A user (web) credential reaches the session management
  routes. `docs/authentication.md` states it: "A user
  credential reaches the session management routes. The web
  client uses a user credential, so it lists sessions by name.
  The shim cannot list sessions by name."
- The gadget channel owns the wait path and the subscription.
  `docs/capabilities.md` states a non-streaming call uses the
  upstream wait path (cap 600 seconds) and a streaming call
  opens a subscription. The web channel has no wait: the
  gateway offers no wait, so a web client polls
  `chat.history` instead.
- The best-effort mark-seen call after each turn is the first
  consumer. It is a separate change, in flight on its own
  branch. With the gadget credential it returns 403 and is
  ignored; with a web credential it marks the session seen.
  The call proves the need: the operation exists, the route
  exists, and only the credential is missing.

Alternatives considered:

- Gadget credential only (status quo). It works for chat, but
  every web-only operation stays unreachable. The goal is to
  reach every operation, so the status quo fails the goal.
- Web credential only. The shim would serve chat through the
  web channel by polling, without the wait path and the
  subscription. Chat loses the delivery guarantee the wait
  path gives, and the gadget pairing goes unused. The goal
  fails for chat.
- Both credentials, fixed priority (prefer web, fall back to
  gadget). Chat would move to the web channel whenever a web
  credential exists, and lose the wait path for no gain. The
  priority ignores what each channel does best. The goal
  fails.
- Both credentials, per-operation routing (proposed). Each
  operation names the credential that applies best to it.
  Chat stays on the gadget channel. Web-only operations use
  the web credential when one is configured. A missing
  credential degrades only the operations that need it.

Outcome: specify the feature as proposed. The problem exists,
the assumed cause holds, and no simpler alternative reaches
every operation while keeping chat on its best channel.

## User Scenarios & Testing _(mandatory)_

### User Story 1 - Both credentials, each operation on its best channel (Priority: P1)

The operator configures a gadget credential and a web
credential. A chat turn goes through the gadget channel. A
mark-seen call goes through the web channel and succeeds.

**Why this priority**: This is the feature. Without
per-operation routing, one side of the surface stays
unreachable.

**Independent Test**: With both credentials configured, a
completion succeeds through the gadget channel and a
mark-seen call succeeds through the web channel. The test
suite proves both.

**Acceptance Scenarios**:

1. **Given** both credentials configured, **When** the client
   sends a completion, **Then** the shim forwards the turn
   through the gadget channel.
2. **Given** both credentials configured, **When** the turn
   completes in a non-main session, **Then** the shim marks
   the session seen through the web channel.
3. **Given** both credentials configured, **When** the client
   calls `GET /v1/models`, **Then** the list holds the same
   entries as today: the aliases plus the session entries.
4. **Given** both credentials configured, **When** the client
   disconnects mid-stream, **Then** the shim cancels the turn
   through the web channel instead of leaving it running.

---

### User Story 2 - Gadget credential only, behavior unchanged (Priority: P1)

The operator configures only the gadget credential. Chat
works exactly as today. Web-only operations degrade without
breaking the reply: mark seen is ignored on 403, cancel is
unavailable, and session listing by name stays impossible.

**Why this priority**: Existing deployments must not change.
A credential is opt-in.

**Independent Test**: With only the gadget credential, the
existing test suite passes unchanged, and a completion
succeeds.

**Acceptance Scenarios**:

1. **Given** only the gadget credential, **When** the client
   sends a completion, **Then** the shim forwards the turn
   through the gadget channel.
2. **Given** only the gadget credential, **When** the turn
   completes, **Then** the shim attempts mark seen and ignores
   the 403 without delaying or failing the response.
3. **Given** only the gadget credential, **When** the client
   calls `GET /v1/models`, **Then** the list holds the same
   entries as today.
4. **Given** only the gadget credential, **When** the client
   disconnects mid-stream, **Then** the shim stops waiting and
   drops the subscription, as today, with no cancel.

---

### User Story 3 - Web credential only, chat through the web channel (Priority: P2)

The operator configures only the web credential. The shim
serves completions through the web channel (polling, no wait)
and serves web-only operations (mark seen, cancel, session
list).

**Why this priority**: A web-only deployment is a supported
configuration, but the gadget channel serves chat better, so
it is not the primary path.

**Independent Test**: With only a web credential, a completion
succeeds and a mark-seen call succeeds.

**Acceptance Scenarios**:

1. **Given** only the web credential, **When** the client sends
   a completion, **Then** the shim forwards the turn through
   the web channel and returns the reply.
2. **Given** only the web credential, **When** the turn
   completes in a non-main session, **Then** the shim marks
   the session seen through the web channel.
3. **Given** only the web credential, **When** the client calls
   `GET /v1/models`, **Then** the list holds the aliases and
   the session entries.
4. **Given** only the web credential, **When** the client
   disconnects mid-stream, **Then** the shim cancels the turn
   through the web channel.

---

### User Story 4 - A credential is absent, only its operations degrade (Priority: P2)

The operator configures one credential or none. The shim
refuses to start with neither credential, as today. With one
credential, the operations that need the other degrade
gracefully and never break the operations that work.

**Why this priority**: A missing credential must not turn
into a broken shim. Degradation is silent for best-effort
calls and explicit for required ones.

**Independent Test**: With each configuration (gadget only,
web only, neither), the shim starts or refuses as specified,
and a completion behaves as specified.

**Acceptance Scenarios**:

1. **Given** neither credential, **When** the operator starts
   the shim, **Then** the shim refuses to start, as today.
2. **Given** only the gadget credential, **When** a web-only
   operation is attempted, **Then** the shim skips it or
   ignores the 403, and the client response is unaffected.
3. **Given** only the web credential, **When** the gadget
   channel is needed for the wait path, **Then** the shim
   serves the turn through the web channel by polling, and
   the reply still arrives.
4. **Given** a web credential that is invalid or expired,
   **When** a web-only operation runs, **Then** the operation
   fails without breaking chat turns, and the log carries no
   credential value.

---

### Edge Cases

- What happens when the web credential is present but invalid
  or expired? The web-only operation fails. Chat turns keep
  working through the gadget channel. The log carries no
  credential value.
- What happens when the web channel is unreachable but the
  gadget channel works? Web-only operations fail or are
  skipped. Chat keeps working.
- What happens when both credentials are present and the
  client sends an image? The image travels with the turn
  through the gadget channel, as today. The web channel is
  not used for the turn.
- What happens when only the web credential is present and
  the client sends an image? The turn goes through the web
  channel. The gateway accepts image items on `chat.stream`,
  so the image travels with the turn.
- What happens to the derived web-channel token when a real
  web credential is configured? The configured web credential
  takes precedence for web operations. The derived token stays
  available, but it keeps the gadget scope, so it unlocks
  nothing new.
- What happens when the client sends a tool-calling request
  with only the web credential? Tool calling is prompt
  injection in the shim, independent of the channel, so it
  works through the web channel as through the gadget
  channel.
- What happens when a web-only operation returns 403 even
  though a web credential is configured? The shim treats it
  as a scope denial for that credential and ignores it: every
  web-only operation is best-effort, so a denial never fails
  the client response.
- What happens to the shim API key gate when a web credential
  is configured? Nothing changes. The shim API keys guard the
  shim, the downstream credentials guard the gateway. The two
  hops keep separate keys.

## Requirements _(mandatory)_

### Functional Requirements

- **FR-001**: The shim MUST accept a gadget credential, a web
  credential, or both, configured through the environment.
- **FR-002**: For each operation the shim MUST use the
  credential that applies best to that operation.
- **FR-003**: Chat turns MUST use the gadget channel when a
  gadget credential is configured.
- **FR-004**: Operations outside the gadget scope (mark seen,
  turn cancel, session list) MUST use the web channel when a
  web credential is configured.
- **FR-005**: When the credential an operation needs is absent,
  the operation MUST degrade without breaking other
  operations. Best-effort calls are ignored on failure. A
  missing gadget credential means no chat turns.
- **FR-006**: With only a gadget credential the shim MUST
  behave exactly as today.
- **FR-007**: With only a web credential the shim MUST serve
  chat through the web channel and MUST serve web-only
  operations.
- **FR-008**: With neither credential the shim MUST refuse to
  start, as today.
- **FR-009**: A web credential MUST never appear in code, docs,
  fixtures, or logs. The same rule binds the gadget
  credential today.
- **FR-010**: The routing decision MUST appear in logs at most
  as operation plus channel. Logs MUST NOT carry credential
  values or message contents.
- **FR-011**: The OpenAI-compatible surface MUST NOT change:
  `POST /v1/chat/completions`, `GET /v1/models`, and
  `GET /healthz` keep their shapes.
- **FR-012**: The mark-seen call MUST use the web channel when
  a web credential is configured, and MUST have no effect
  with the gadget credential only.
- **FR-013**: On client disconnect mid-stream, the shim MUST
  cancel the turn through the web channel (`chat.cancel`)
  when a web credential is configured, and MUST fall back to
  stop-wait-and-drop-subscription when it is not.
- **FR-014**: A configured web credential MUST take precedence
  over the derived web-channel token for web operations. The
  derived token keeps the gadget scope and unlocks nothing
  new.

### Key Entities

- **Gadget credential**: The credential that pairing creates
  (SDK token plus device token pair). It reaches the chat
  routes only.
- **Web credential**: A user credential for the gateway (web
  session). It reaches the session management routes and the
  chat routes.
- **Derived web token**: The `vm_auth_token` that the service
  derives from the gadget access token. It keeps the gadget
  scope. It is not a web credential.
- **Transport**: A channel to the gateway. The gadget channel
  speaks to the gadget service over the local socket. The web
  channel speaks the gateway protocol directly.
- **Operation**: A unit of work the shim performs. A chat turn,
  a mark-seen call, a turn cancel, a session list. Each
  operation names the credential it needs.
- **Routing rule**: The mapping from an operation to a
  credential and a transport. The rule prefers the credential
  that applies best to the operation.
- **Downstream token**: A token that the shim uses toward the
  gateway (gadget or web). The operator configures it through
  the environment.

## Success Criteria _(mandatory)_

### Measurable Outcomes

- **SC-001**: With both credentials configured, a chat turn
  uses the gadget channel and a mark-seen call succeeds
  through the web channel. The automated test suite proves
  both.
- **SC-002**: With only the gadget credential, all existing
  tests pass unchanged and behavior is identical to today.
- **SC-003**: With only the web credential, a completion
  succeeds and a web-only operation succeeds.
- **SC-004**: With neither credential, the shim refuses to
  start.
- **SC-005**: The change ships with the coverage gate green,
  and the new routing paths have tests.

## Assumptions

- Credential values and their deployment stay outside this
  repository. This feature defines how credentials are
  expressed and routed, not how they are issued or stored.
- The web credential is a user credential with the
  session-management scope, as the web client uses today.
- The gadget channel keeps the wait path and the subscription.
  The web channel polls `chat.history`; it has no wait.
- One agent instance per shim. Sessions are the unit of
  routing only through the credential they need.
- The reverse proxy keeps its key gate unchanged. The shim API
  keys guard the shim only.
- The mark-seen call is a separate change. This specification
  makes it effective; it does not define it.
- The exact environment names for the credentials are an
  implementation decision. The plan step names them.
