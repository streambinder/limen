# Feature Specification: Opt-Out for Automatic Mark-as-Read

**Feature Branch**: `feat/005-auto-mark-read`

**Created**: 2026-12-19

**Status**: Ratified 2026-12-19 with every recommendation:
`SHIM_AUTO_MARK_READ`, gate on both channels, timing after
the completed turn, non-main sessions only with the main
chat never marked, strict `true`/`false` parsing with a
named startup error, the cookie one-time-seed wording folded
into the configuration table, and no deployment wiring.

**Input**: User description: "Set up an environment variable
for automatically marking shim conversations as read, default
true. Users can set it to false to disable it. Use the web
token to mark the conversations read automatically."

## Hypothesis Challenge

The request rests on one hypothesis: the shim does not mark
its conversations read today, and the web token is the missing
piece that lets it start. The code disproves the first half
and confirms the second.

Evidence, read from the code on `master` at the cycle 004
merge (`9c2bdf9`) on 2026-12-19:

- Marking already exists and is unconditional. Since
  `d624a38` ("mark sessions seen after each turn") the shim
  marks the session seen after every completed turn in a
  non-main session: the plain path, the tool-calls path, the
  streaming tools path, and the streaming finish all call the
  same `mark_seen`. Listen-only flows send no turn and mark
  nothing. No environment variable gates the behavior.
- The web route already exists. With a web credential
  configured, a detached task calls
  `POST /api/chat/{id}/seen` with the web token as a bearer
  credential (`web.rs`). A 401 re-derives the token once and
  retries once (cycle 004). Without a web credential, the
  shim sends `{"op": "mark_seen"}` on the gadget socket; the
  gadget credential lacks the scope and the service answers
  403, which the shim logs and ignores. The routing table in
  `docs/capabilities.md` records exactly this.
- Cycle 004 made the web route effective in practice. Before
  it, the reference deployment configured no web credential,
  so every mark went to the gadget socket and failed with
  403: the behavior existed but had no effect. With the
  cookie seed and the derived token, the same call now
  succeeds and the app stops showing shim conversations as
  unread. The visible change came from the credential, not
  from new marking code.
- The failure semantics are already the right ones. The mark
  runs on its own task, fire-and-forget. A failure logs the
  session and the cause and never delays or fails the turn.
  Tests cover the web success, the web failure, the 403 and
  401 misses, and the main-chat exclusion.
- The main chat is never marked. It is the user's direct
  chat with the Muse, and marking it seen would clear unread
  messages the user has not seen in the app. The exclusion
  is deliberate and tested on both channels.
- The configuration has no boolean precedent. Every `SHIM_*`
  variable is a string, a number, a list, or a JSON object.
  Parse errors in the structured variables fail startup with
  a named error. A boolean variable sets the convention.

The real gap is therefore narrower than the request: marking
works, and the operator cannot turn it off. An operator who
reads shim conversations in the app, or who wants the unread
state as a signal, has no opt-out. This cycle adds the
opt-out and nothing else. Build the gate; do not rebuild the
marking.

Alternatives considered:

- Build marking from scratch on the web token. Rejected: it
  duplicates `mark_seen`, the web route, and their tests.
- Gate only the web route and keep the gadget op. Rejected
  as the default reading: the operator intent is "do not
  mark my conversations read", not "mark them through the
  other channel". The gadget op has no effect today, but a
  future scope grant would silently re-enable marking
  against the opt-out. Recorded as a fork for ratification.
- Mark on inbound message instead of after the completed
  turn. Rejected: the unread state clears when the turn
  completes and the reply exists; marking earlier clears it
  while the Muse is still working, and a failed turn would
  leave a read conversation with no reply. Recorded as a
  fork for ratification.
- Include the main chat. Rejected: it clears unread state
  in the user's direct chat for turns the user did not send
  from the app. The exclusion stays. Recorded as a fork for
  ratification.

## User Scenarios & Testing _(mandatory)_

### User Story 1 - The operator disables automatic marking (Priority: P1)

The operator sets the new variable to `false`. Shim turns
complete as before. No mark-as-read call leaves the shim on
either channel, and shim conversations stay unread in the
app until the operator reads them.

**Why this priority**: The opt-out is the whole feature.
Without it the cycle delivers nothing.

**Independent Test**: Run the shim test suite with the
variable unset, `true`, and `false` against the fake web
server and the fake gadget. Assert the seen call is present
in the first two cases and absent in the third, on both
channels, with the turn answer unchanged.

**Acceptance Scenarios**:

1. **Given** the variable is unset, **When** a turn
   completes in a non-main session, **Then** the shim marks
   the session seen exactly as today.
2. **Given** the variable is `false`, **When** a turn
   completes in a non-main session, **Then** no seen call
   reaches the web channel or the gadget socket, and the
   response is unchanged.
3. **Given** the variable is `false`, **When** a streaming
   turn finishes, **Then** no seen call is sent, and the
   stream closes as today.

---

### User Story 2 - The default keeps today's behavior (Priority: P1)

An existing deployment upgrades without touching its
configuration. Marking behaves exactly as before the upgrade:
after each completed non-main turn, best-effort, web channel
preferred, gadget op otherwise, main chat excluded.

**Why this priority**: The default is `true` by owner
decision. An upgrade must not change behavior silently in
either direction.

**Independent Test**: The existing mark-seen tests pass
unchanged with no new variable in the environment.

**Acceptance Scenarios**:

1. **Given** no new variable and a web cookie configured,
   **When** a turn completes, **Then** the web seen call
   carries the derived token as today.
2. **Given** no new variable and no web cookie, **When** a
   turn completes, **Then** the gadget mark-seen op is sent
   and its failure is logged and ignored as today.
3. **Given** any value of the variable, **When** a turn
   completes in the main chat, **Then** nothing is marked.

---

### User Story 3 - A bad value fails loudly at startup (Priority: P2)

The operator mistypes the value. The shim refuses to start
and names the variable, instead of guessing. A silent guess
in either direction surprises the operator: marking against
an intended opt-out, or not marking against an intended
opt-in.

**Why this priority**: The structured `SHIM_*` variables
already fail startup on a parse error. The boolean follows
the same convention.

**Independent Test**: Start the configuration parser with an
invalid value and assert a named startup error; with an
empty value and assert the default.

**Acceptance Scenarios**:

1. **Given** the variable holds a value that is neither
   `true` nor `false`, **When** the shim starts, **Then**
   startup fails with an error naming the variable.
2. **Given** the variable is empty, **When** the shim
   starts, **Then** the default `true` applies, as an empty
   value means absent for the other optional variables.

### Edge Cases

- What happens when the variable is `false` and no web
  cookie is configured? Nothing is sent on either channel.
  The gate sits before the channel choice, so the opt-out
  covers the gadget op too.
- What happens when the web credential is absent or dead
  and the variable is `true`? Today's behavior: the gadget
  op goes out and its 403 is logged and ignored, or the web
  call fails and is logged. The feature degrades silently;
  chat never blocks or fails on a mark.
- What happens on a failed or aborted turn? Today's
  behavior stands: the mark follows a completed turn. An
  error response marks nothing, and a disconnect cancel
  marks nothing.
- What happens in listen-only mode? No turn is sent, so
  nothing is marked, for any value of the variable.
- What happens with surrounding whitespace or upper case in
  the value? The parser trims whitespace, as the other
  optional variables do. Case handling is a ratification
  fork: strict lowercase, or case-insensitive.
- What happens when the operator flips the variable? The
  value reads at startup, like every `SHIM_*` variable. A
  restart applies the change. No live reload exists.

## Requirements _(mandatory)_

### Functional Requirements

- **FR-001**: The shim MUST read a new boolean environment
  variable at startup. The proposed name is
  `SHIM_AUTO_MARK_READ`, consistent with the `SHIM_*`
  prefix. The internal operation keeps its `mark_seen`
  name; the documentation cross-references the two terms.
- **FR-002**: The default MUST be `true`. An unset or empty
  variable MUST behave exactly as the shim behaves today.
- **FR-003**: With the variable `false`, the shim MUST NOT
  send any mark-as-read call: no web
  `POST /api/chat/{id}/seen` and no gadget `mark_seen` op,
  on any completion path (plain, tool calls, streaming,
  streaming tools).
- **FR-004**: With the variable `true`, marking MUST keep
  today's semantics unchanged: after a completed turn in a
  non-main session, best-effort and fire-and-forget on its
  own task, web channel preferred with the derived token,
  gadget op without a web credential, failure logged and
  never delaying or failing the turn.
- **FR-005**: The main chat MUST never be marked, for any
  value of the variable.
- **FR-006**: A value that is neither `true` nor `false`
  (after trimming) MUST fail startup with an error naming
  the variable. The parser MUST NOT guess.
- **FR-007**: The gate MUST sit at the single `mark_seen`
  entry point, so every current and future call site
  inherits it. Call sites MUST NOT re-implement the check.
- **FR-008**: The documentation MUST gain the variable in
  the configuration table, the opt-out in the web-channel
  and marking-seen sections, and the routing table MUST
  stay accurate. The cookie documentation already states
  the seed is a one-time provisioning step with automatic
  renewal; this cycle MUST NOT weaken that statement.
- **FR-009**: No new dependency. No change to the marking
  endpoint, payload, timing, or channel routing.

### Key Entities

- **Auto-mark-read setting**: One boolean, read once at
  startup from the environment, default `true`. It gates
  the existing mark-seen behavior as a whole.

## Success Criteria _(mandatory)_

### Measurable Outcomes

- **SC-001**: With the variable unset, the existing
  mark-seen test set passes unchanged: web success, web
  failure ignored, 403 and 401 misses, main-chat exclusion
  on both channels.
- **SC-002**: With the variable `false`, tests prove zero
  seen calls on both channels across the plain, tool-calls,
  and streaming completion paths, with turn answers
  unchanged.
- **SC-003**: An invalid value fails startup with a named
  error; an empty value yields the default.
- **SC-004**: Unit coverage stays at or above 90 percent,
  with the parser and the gate covered by tests beside the
  code on fake fixtures.
- **SC-005**: The documentation names the variable, its
  default, and the opt-out effect in the configuration
  table and the marking-seen section.

## Assumptions

- The owner decision fixes the default at `true` and the
  opt-out value at `false`. Ratification on 2026-12-19
  resolved every fork for the recommendation: the variable
  name is `SHIM_AUTO_MARK_READ`, the gate covers both
  channels, the timing stays after the completed turn, the
  main-chat exclusion stays, and parsing is strict
  `true`/`false` with a startup error on anything else.
- Marking already works through the derived web token since
  cycle 004. No live test marks a real conversation: the
  fake web server and fake gadget fixtures prove the gate.
- The deployment role needs no change for the default. An
  operator who wants the opt-out sets the variable in the
  deployment environment; wiring it through the reference
  deployment is out of scope unless ratification adds it.
