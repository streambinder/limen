# Feature Specification: Per-Token Scoping of Model and Session Choice

**Feature Branch**: `feat/scoped-api-keys-001-spec`

**Created**: 2026-12-06

**Status**: Complete

**Input**: User description: "Give the shim per-token permissions on
model and session choice, and limit a new key to a single named
session."

## Hypothesis Challenge

The feature rests on one hypothesis: a key that the owner hands to
another person can reach every session today, so only a scope on the
key enforces the intended limit.

Evidence, read in the current code on 2026-12-06:

- The reverse proxy in front of the shim checks the presented key
  before proxying, and the shim checks the key again
  (`crates/shim/src/http.rs:56`, `authorized`). A key is a flat
  value: the check answers only "known" or "unknown". No scope
  concept exists anywhere in the code. The key list comes from a
  comma-separated environment value (`crates/shim/src/config.rs:190`).
  The documentation states the same rule: with keys set, every
  `/v1/*` request needs a matching `Authorization: Bearer` header,
  and a missing or wrong key gets a 403 (`docs/configuration.md`).
- Any valid key reaches any session. The model resolver accepts a
  bare alias, `<alias>/main`, `<alias>/<uuid>`, and `<alias>/<name>`
  (`crates/shim/src/model.rs`, `resolve_model`). Any UUID passes
  through as a session address, and a label session source maps
  deterministically to a stable session ID (`resolve_session_source`),
  so a client can address an existing session or mint a stable new
  one. The session source is the `X-Session-Id` header, then the
  `session_id` body field, then the `user` body field
  (`crates/shim/src/http.rs`, `post_completions`). The model in the
  body wins over the session source; a bare alias with no session
  source reaches the main chat.
- Any valid key enumerates every session. `GET /v1/models` returns
  all model aliases plus one `<alias>/<name>` entry per session
  alias (`crates/shim/src/model.rs`, `model_list`), with no
  per-key filtering.

Alternatives considered:

- A separate shim instance per person. It works, but it doubles the
  deployed surface (a second container, a second port, a second
  proxy entry, a second pairing) for one extra key, and it scales
  with the number of keys instead of with the number of sessions.
- A second proxy entry with its own key to the same shim. It does
  not solve the problem: the shim still grants the key every
  session. It labels the key without enforcing anything.
- Flat keys plus a convention that a key is used for one session
  only. It enforces nothing: a misconfigured client or a leaked key
  reaches every session. The goal of the feature is enforcement,
  so the convention fails the goal.
- Per-token scoping in the shim (proposed). The scope is enforced
  where the session is resolved, so every way of naming a session
  (name, UUID, label, session source) passes the same check. The
  proxy keeps its key gate unchanged, and keys without a scope keep
  full access, so existing clients do not change.

Outcome: specify the feature as proposed. The problem exists, the
assumed cause holds, and no simpler alternative enforces the limit.

## User Scenarios & Testing _(mandatory)_

### User Story 1 - A restricted key talks to one named session (Priority: P1)

The owner issues a key that is bound to one named session. The
holder of that key sends a completion to the named session and gets
a reply.

**Why this priority**: This is the feature. Without it, the key has
no limit.

**Independent Test**: With a key scoped to one named session, a
completion addressed to that session succeeds, and the same key
addressed to any other session gets a 403.

**Acceptance Scenarios**:

1. **Given** a key scoped to one named session, **When** the holder
   sends a completion with the model `<alias>/<name>` for that
   session, **Then** the shim forwards the turn to that session.
2. **Given** a key scoped to one named session, **When** the holder
   sends a completion with the model `<alias>/<other-name>` for a
   different named session, **Then** the shim answers 403 with code
   `invalid_api_key`.
3. **Given** a key scoped to one named session, **When** the holder
   sends a completion with the model `<alias>/<uuid>` where the UUID
   is the scoped session, **Then** the shim forwards the turn to
   that session.
4. **Given** a key scoped to one named session, **When** the holder
   sends a completion with the model `<alias>/<uuid>` where the UUID
   is a different session, **Then** the shim answers 403 with code
   `invalid_api_key`.

---

### User Story 2 - A restricted key cannot see other sessions (Priority: P2)

The holder of a restricted key lists the models and sees only the
sessions the key may use. Other sessions stay invisible.

**Why this priority**: A limit that leaks the names of the other
sessions is half a limit. The listing is the enumeration surface.

**Independent Test**: With a key scoped to one named session, the
model list contains only the aliases and the in-scope session
entry.

**Acceptance Scenarios**:

1. **Given** a key scoped to one named session, **When** the holder
   calls `GET /v1/models`, **Then** the list holds the model
   aliases and the `<alias>/<name>` entry for the scoped session
   only.
2. **Given** a key scoped to one named session, **When** the holder
   calls `GET /v1/models`, **Then** no entry names any other
   session.

---

### User Story 3 - Full-access keys keep working unchanged (Priority: P2)

A key without a scope behaves exactly as today: it reaches every
session, and the model list shows everything.

**Why this priority**: Existing clients must not change. A scope is
opt-in per key.

**Independent Test**: With a key without a scope, the existing
test suite passes unchanged, and a completion to any session
succeeds.

**Acceptance Scenarios**:

1. **Given** a key without a scope, **When** the holder sends a
   completion to any named session, **Then** the shim forwards the
   turn.
2. **Given** a key without a scope, **When** the holder calls
   `GET /v1/models`, **Then** the list holds every alias and every
   session entry.
3. **Given** no keys are configured, **When** any caller sends a
   request, **Then** the shim stays open, as today.

---

### Edge Cases

- What happens when a restricted key sends a bare alias with no
  session source? The turn addresses the main chat, which is
  outside every scope, so the shim denies it with 403.
- What happens when a restricted key sends `<alias>/main`? The
  turn addresses the main chat, so the shim denies it with 403.
- What happens when a restricted key names a session through the
  session source (header or body field) while the model names the
  scoped session? The model wins, as today, and the turn goes to
  the scoped session.
- What happens when a restricted key sends a bare alias with a
  session source that names another session? The resolved session
  is outside the scope, so the shim denies it with 403.
- What happens when a restricted key sends a label that is not a
  configured session alias? Today the label would mint a stable
  new session. Under a restricted key the shim denies it with 403:
  a restricted key creates no session.
- What happens when a restricted key sends an unknown alias? The
  shim answers 404 `model_not_found`, as today.
- What happens when a restricted key sends an unknown session name
  in the model? The shim answers 400 `invalid_model`, as today.
- What happens when a key carries an empty scope? The key
  authorizes nothing: every `/v1/*` call gets a 403.

## Requirements _(mandatory)_

### Functional Requirements

- **FR-001**: A key MAY carry a scope: the set of sessions the key
  may use. A key without a scope MAY use every session.
- **FR-002**: `POST /v1/chat/completions` MUST allow the turn only
  when the resolved session is within the key scope. Otherwise the
  shim MUST answer 403 with code `invalid_api_key`.
- **FR-003**: A scoped key MUST NOT reach the main chat. A bare
  alias with no session source and `<alias>/main` are denied for
  scoped keys.
- **FR-004**: A scoped key MUST NOT reach a session outside its
  scope through any address: session name, session UUID, session
  label, or session source field.
- **FR-005**: A scoped key MUST NOT create a session. A session
  address that resolves to no session in scope is denied.
- **FR-006**: `GET /v1/models` MUST list only the models the key
  may use: the model aliases plus the in-scope `<alias>/<name>`
  entries. Out-of-scope session entries MUST NOT appear.
- **FR-007**: A key without a scope MUST behave exactly as today:
  full listing and any session.
- **FR-008**: With no keys configured, the shim MUST stay open, as
  today.
- **FR-009**: A denied turn MUST return 403 with code
  `invalid_api_key`, the same shape as a wrong key today, and MUST
  NOT log message contents.
- **FR-010**: A scope is configured together with its key, where
  keys are configured today. Key values never appear in code,
  docs, fixtures, or logs.

### Key Entities

- **API key**: A bearer credential. It optionally carries a scope.
- **Scope**: The set of sessions a key may use. An absent scope
  means every session. An empty scope means no session.
- **Session**: A conversation, addressed by alias name, UUID, or
  label. The main chat is a session with no ID.
- **Resolved session**: The session a request addresses after
  model and session-source resolution. The scope check applies to
  the resolved session, not to the spelling of the request.

## Success Criteria _(mandatory)_

### Measurable Outcomes

- **SC-001**: With a key scoped to one named session, a completion
  to that session succeeds, and the same key to any other session
  gets a 403. The automated test suite proves both.
- **SC-002**: With a key scoped to one named session, the model
  list holds only the aliases and the in-scope session entry.
- **SC-003**: All existing tests pass unchanged, and keys without
  a scope behave exactly as before.
- **SC-004**: The change ships with the coverage gate green, and
  the new authorization paths have tests.

## Assumptions

- Key values and their deployment stay outside this repository.
  This feature defines how a scope is expressed and enforced, not
  how a key is issued or stored.
- The reverse proxy keeps its own key gate unchanged. Scoping is
  enforced in the shim only.
- One agent instance per shim. Sessions are the unit of scope.
- The main chat counts as a session outside every scope. A
  restricted key never reaches it.
