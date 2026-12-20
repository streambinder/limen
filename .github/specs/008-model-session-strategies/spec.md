# Feature Specification: Model Session Strategies

**Feature Branch**: `feat/008-model-session-strategies`

**Created**: 2026-12-20

**Status**: Ratified by the owner on 2026-12-20, with the
configuration encoding and every open question settled as
recommended. Decision 0007 is accepted with it.

**Input**: Owner direction, 2026-12-19 and 2026-12-20. One
shim instance manages exactly one agent; a second agent is
a second shim. The operator defines the exposed models
explicitly through environment keys. A model is volatile,
bound to a specific session, or resolved by session title
at runtime. A volatile model creates an ad-hoc session per
request and closes it at the end of the request. The close
strategy is archive by default and delete on request. Each
access token reaches one or more exposed models by name.

## Hypothesis Challenge

The request rests on four hypotheses. Live evidence from
2026-12-19 confirms the first three and bounds the fourth.

Hypothesis 1: the web credential can run the full session
lifecycle a volatile model needs. Confirmed by probes.

- Session start and rename are proven live (probe P1 and
  the lifecycle probe of 2026-12-19): a fresh side chat
  starts through the tunnel and takes a title.
- Archive answers `{"archived": true, "updated": true}`
  and the session leaves `sessions.list`. The list
  excludes archived sessions.
- Delete answers `{"deleted": true}` on an active session
  and on an archived session by ID. The deleted session
  leaves the list in both cases.
- The gadget credential cannot run any of this: session
  start is denied with 403. Volatile and title models are
  web-credential capabilities, and the generic client
  registry from cycle 007 is where they declare it.

Hypothesis 2: a session title identifies a session.
Refuted as stated, usable with a rule.

- The lifecycle probe created two sessions with the exact
  same title. Both appear in `sessions.list`. Titles are
  not unique keys.
- The resolution rule therefore picks the most recently
  updated non-archived match and creates the session only
  when no match exists. Creation plus rename makes the
  fall-through model work with no configured ID.
- Archived matches never resolve: the list excludes them,
  so an archived session with the title does not block
  creation of a fresh one.

Hypothesis 3: environment pattern matching can carry the
model configuration without a second indirection layer.
Confirmed by design review with the owner.

- `SHIM_MODEL_<NAME>` keys declare one model each. The
  exposed model name is the suffix in lowercase, so names
  hold letters, digits, and underscores.
- The value is a tagged union: `volatile`,
  `volatile:archive`, `volatile:delete`,
  `session:<uuid>` (a bare uuid means the same), and
  `title:<session title>`. The model name is the alias;
  no alias layer sits between model and session.
- `SHIM_VOLATILE_STRATEGY` sets the global close default,
  `archive` unless the operator sets `delete`. A
  per-model suffix overrides it.
- Access tokens keep the `SHIM_API_KEYS` surface. A scoped
  key names its models as `key=model1+model2`. An unscoped
  key reaches every exposed model.

Hypothesis 4: closing a volatile session at the end of
the request leaves no trace. Bounded by the orphan case.

- An orphan is a volatile session whose close step never
  ran: the shim process died, restarted, or lost the
  request between creation and close. The session stays
  active on the server with nobody tracking it.
- With the archive strategy, a completed close hides the
  session from the list forever. An archived volatile
  cannot be enumerated later, so it cannot be audited or
  deleted by a reaper that only knows the list. It is
  invisible clutter on the server and nothing else.
- With the delete strategy, a completed close removes
  the session entirely. An active orphan from either
  strategy stays visible in the list under its volatile
  title prefix, so a reaper can find and remove it.
- The volatile title therefore carries a recognizable
  prefix and the model name. The reaper sweep is in
  scope; enumerating archived sessions is impossible by
  the proven list behavior and stays out.

One boundary is already constitutional and needs no new
decision: one shim instance manages exactly one agent.
Model configuration never spans agents.

## User Scenarios & Testing

### User Story 1 - Volatile model, one session per request (Priority: P1)

The operator declares `SHIM_MODEL_SCRATCH=volatile`. A
client sends a completion to model `scratch` with the full
conversation in the request. The shim creates a session,
runs the turn, returns the reply, and archives the session
before the request completes. A second request starts from
an empty session. No volatile session appears in the
operator session list afterwards.

**Why this priority**: stateless completion semantics are
the capability this cycle exists for.

**Independent Test**: two requests to the volatile model,
the second asking what the first said. The second reply
shows no memory of the first. The session list holds no
active volatile session.

**Acceptance Scenarios**:

1. **Given** a volatile model and the web credential,
   **When** a completion runs, **Then** the reply returns
   and the created session is archived or deleted per
   strategy before the response completes.
2. **Given** `volatile:delete`, **When** a completion
   runs, **Then** the created session no longer exists.
3. **Given** a streaming volatile request, **When** the
   stream ends, **Then** deltas arrived live and the
   session is closed.
4. **Given** a client disconnect mid-turn, **When** the
   turn is cancelled, **Then** the volatile session is
   still closed.

---

### User Story 2 - Explicit models and token scope (Priority: P1)

The operator declares models through `SHIM_MODEL_<NAME>`
keys and scopes a token to one of them. `GET /v1/models`
lists exactly the declared models the token may reach.
The scoped token completes on its model and is refused on
every other model. An unscoped token reaches all declared
models.

**Why this priority**: explicit operator configuration is
the owner rule from cycle 007, extended from aliases to
models. Token scope by model replaces scope by session.

**Independent Test**: declare three models, scope a token
to one, list models with it, complete on the allowed
model, and watch the other two refuse.

**Acceptance Scenarios**:

1. **Given** declared models, **When** models are listed,
   **Then** exactly the declared names appear, filtered
   by token scope.
2. **Given** a token scoped to one model, **When** it
   requests another model, **Then** the shim refuses with
   the established error shape.
3. **Given** no `SHIM_MODEL_` keys, **When** the shim
   starts on legacy alias configuration, **Then** the
   established alias models keep working unchanged.

---

### User Story 3 - Title model resolves or creates (Priority: P2)

The operator declares `SHIM_MODEL_WORK=title:work`. The
first request finds no session titled `work`, creates it,
renames it, and runs the turn there. Later requests reuse
the same session and its history. When duplicate titles
exist, the most recently updated non-archived match wins.

**Why this priority**: configuration without session IDs
is the fall-through behavior the owner asked for.

**Independent Test**: declare a title model with a fresh
title, run two requests, and confirm one session holds
both turns. Archive it by hand and confirm the next
request creates a fresh session.

**Acceptance Scenarios**:

1. **Given** no matching title, **When** a request runs,
   **Then** a session is created, titled, and used.
2. **Given** duplicate titles, **When** a request runs,
   **Then** the most recently updated match is used and
   the choice is logged.
3. **Given** only an archived match, **When** a request
   runs, **Then** a fresh session is created.

---

### User Story 4 - Orphan reaper (Priority: P3)

The shim dies between volatile creation and close. On the
next start, and periodically after, the shim lists
sessions, finds active sessions under the volatile title
prefix older than a bounded age, and removes them with
the configured strategy. Sessions younger than the bound
and sessions outside the prefix are untouched.

**Why this priority**: orphans are bounded clutter, not a
correctness risk. The sweep keeps the account clean
without operator action.

**Independent Test**: create a session with the volatile
prefix by hand, age it past the bound in a fixture, run
the sweep, and watch only it disappear.

**Acceptance Scenarios**:

1. **Given** an active orphan past the age bound, **When**
   the sweep runs, **Then** the orphan is removed and the
   removal is logged.
2. **Given** an active volatile session inside the bound,
   **When** the sweep runs, **Then** it stays.
3. **Given** no web credential, **When** the shim starts,
   **Then** no sweep runs and no error repeats.

---

### Edge Cases

- A volatile or title model runs with no web credential.
  The request fails with an explicit error naming the
  missing credential. No gadget fallback creates an
  unclosable session.
- The close call fails after a successful reply. The
  reply still reaches the client, the failure logs one
  line with operation, adapter, and cause, and the orphan
  sweep owns the cleanup.
- Two requests hit the same title model at once with no
  existing session. One creation wins; the loser resolves
  the created session on its next list, or both turns land
  in duplicate-titled sessions and later requests pick the
  most recent. No request fails for the race alone.
- A model name collides with a legacy alias name. The
  explicit model declaration wins and the collision logs
  at startup.
- A scoped token names a model that is not declared.
  Startup refuses the configuration with a named error,
  so a typo cannot silently widen or narrow access.

## Requirements

### Functional Requirements

- **FR-001**: The shim MUST declare exposed models from
  `SHIM_MODEL_<NAME>` environment keys. The exposed name
  is the suffix in lowercase.
- **FR-002**: A model value MUST be one of `volatile`,
  `volatile:archive`, `volatile:delete`,
  `session:<uuid>`, a bare uuid, or `title:<title>`. Any
  other value refuses startup with a named error.
- **FR-003**: `SHIM_VOLATILE_STRATEGY` MUST accept
  `archive` or `delete` as the global close default,
  `archive` when unset. A per-model suffix overrides it.
- **FR-004**: A volatile request MUST create its session,
  run the turn, and close the session before the response
  completes, on success, on turn failure, and on client
  disconnect.
- **FR-005**: A volatile session title MUST carry a
  recognizable prefix and the model name.
- **FR-006**: A title model MUST resolve the most recently
  updated non-archived exact-title match, and MUST create
  and rename a session when no match exists.
- **FR-007**: A session model MUST run every turn in the
  configured session, with established alias behavior.
- **FR-008**: `GET /v1/models` MUST list exactly the
  declared models, filtered by token scope. Legacy alias
  configuration MUST keep its established list when no
  model keys are declared.
- **FR-009**: A scoped token MUST name its models as
  `key=model1+model2` and MUST be refused on every other
  model. An unscoped token reaches every declared model.
  Legacy session-scoped keys keep working on legacy
  configuration.
- **FR-010**: Volatile and title operations MUST route
  through the generic client registry as web-adapter
  operations. With no web credential they MUST fail with
  an explicit error and MUST NOT degrade to an unclosable
  gadget session.
- **FR-011**: A close failure MUST NOT fail a completed
  reply. It MUST log one line with operation, adapter,
  and cause, and leave the session to the orphan sweep.
- **FR-012**: The orphan sweep MUST remove active
  volatile-prefix sessions older than a bounded age, at
  startup and periodically, and MUST touch nothing else.
- **FR-013**: Startup MUST refuse a scoped token naming
  an undeclared model, and MUST log a model name that
  collides with a legacy alias while the model wins.
- **FR-014**: One shim instance MUST manage exactly one
  agent. Model configuration carries no agent selection.
- **FR-015**: Existing gadget-only and web-only behavior
  from cycle 007 MUST NOT regress for session models and
  legacy aliases.

### Key Entities

- **Model declaration**: one `SHIM_MODEL_<NAME>` key, its
  exposed name, and its tagged value.
- **Session strategy**: volatile, session-bound, or
  title-resolved, with a close strategy for volatile.
- **Volatile session**: a per-request session under the
  volatile title prefix, closed before the response
  completes.
- **Orphan**: an active volatile session whose close step
  never ran, owned by the sweep.
- **Token scope**: the set of model names one access
  token may reach, empty meaning all.

## Success Criteria

### Measurable Outcomes

- **SC-001**: Two volatile requests show no shared memory,
  and no active volatile session remains in the list.
- **SC-002**: A `volatile:delete` request leaves no
  session behind; a `volatile` request leaves none active
  and none in the list.
- **SC-003**: A scoped token lists and completes on its
  model only; every other model refuses it.
- **SC-004**: A title model creates its session on first
  use, reuses it after, and recreates it after manual
  archive, verified live.
- **SC-005**: A volatile request with no web credential
  fails with the explicit missing-credential error.
- **SC-006**: The sweep removes a planted orphan past the
  age bound and touches no other session.
- **SC-007**: Legacy alias configuration serves the same
  models and completions as before the cycle.
- **SC-008**: Unit coverage stays at or above the
  constitution gate, and CI is green on the exact branch
  head before the pull request opens.

## Settled Questions

- **Q-001, orphan age bound**: one hour, safely past any
  single request. Ratified 2026-12-20.
- **Q-002, volatile title shape**: prefix plus model name
  plus a short random suffix. Ratified 2026-12-20.
- **Q-003, legacy deprecation**: legacy alias and
  session-scope configuration logs one deprecation line at
  startup; removal comes in a later cycle. Ratified
  2026-12-20.

## Out of Scope

- Per-open-session volatile granularity. Volatile means
  per request in this cycle.
- Enumerating or deleting archived sessions beyond the
  ID the shim itself closed. The list cannot see them.
- Media, speech, search, and reaction operations. Later
  cycles on the same registry.
- A second agent instance. One shim, one agent
  (constitution).
