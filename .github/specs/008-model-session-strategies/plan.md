# Implementation Plan: Model Session Strategies

**Feature Branch**: `feat/008-model-session-strategies`

**Created**: 2026-12-20

**Status**: Ratified with the specification on 2026-12-20,
with every settled question: the orphan age bound is one
hour, the volatile title carries a prefix, the model name,
and a short random suffix, and legacy configuration logs
one deprecation line at startup.

## Summary

The operator declares models through `SHIM_MODEL_<NAME>`
environment keys. The value is a tagged union: `volatile`
with an optional close suffix, `session:<uuid>` or a bare
uuid, and `title:<session title>`. Five session lifecycle
operations join the generic client registry as web-adapter
operations: session start, rename, archive, delete, and
list, over the proven tunnel routes. A volatile request
creates its session, runs the established turn flow in it,
and closes it before the response completes. A title model
resolves the newest non-archived exact-title match from
the session list, or creates and renames a session. Token
scope gains a model form, `key=model1+model2`, beside the
legacy session form. An orphan sweep removes active
volatile sessions older than one hour. Legacy alias
configuration keeps working and logs one deprecation line.

## Phase 1: Configuration

- `config.rs`: `CloseStrategy`, `ModelKind`, and
  `ModelDecl` types. `parse_model_declarations` reads the
  `SHIM_MODEL_` pattern from an environment iterator, so
  tests stay pure. `SHIM_MODEL_ALIASES` is the legacy
  alias variable, never a declaration. The exposed name is
  the suffix in lowercase; letters, digits, and
  underscores only. A duplicate name or an invalid value
  refuses startup with a named error (FR-001, FR-002).
- `parse_volatile_strategy` reads `SHIM_VOLATILE_STRATEGY`:
  `archive` or `delete`, strict lowercase, archive when
  unset. A per-model suffix overrides it at parse time, so
  a declaration carries its final close strategy (FR-003).
- `ApiKey.scope` becomes a `KeyScope`: sessions for the
  legacy `key:session1;session2` form, models for the
  `key=model1+model2` form. A model scope naming an
  undeclared model refuses startup (FR-009, FR-013).
- `SHIM_SESSION_PROMPTS` accepts a name that matches a
  declared model beside a session alias. The prompt
  applies to that model exactly as it applies to the
  alias: prepended as a system line. One prompt surface
  serves both configuration forms; no second variable.
- Startup warnings are a pure function: one deprecation
  line when legacy alias or session-scope configuration is
  present, and one line per declared model name that
  collides with a legacy alias. The model wins (FR-013).

## Phase 2: Lifecycle operations on the web adapter

- `noise.rs`: `session_start`, `session_rename`,
  `session_archive`, `session_delete`, and `sessions_list`
  over the tunnel, on the proven routes and body shapes:
  `POST /session/start`, `POST /session/rename`,
  `POST /session/archive`, `POST /session/delete`, and
  `GET /api/session/list`. A denied or refused call is an
  error with the status; lifecycle operations never
  degrade to a silent miss.
- `client.rs`: the five operations join the registry with
  the web adapter as the only candidate. With no web
  credential each fails with one explicit
  missing-credential error and logs the failure line.
  No gadget candidate exists, so no unclosable session
  can start (FR-010).
- `client.rs`: `resolve_title` lists sessions, picks the
  most recently updated non-archived exact-title match,
  logs a duplicate choice, and creates plus renames when
  no match exists (FR-006). `create_volatile` starts a
  session and renames it to the volatile title; a rename
  failure closes the session and fails the request, so
  every live volatile session carries its title (FR-005).
- `client.rs`: `close_volatile` archives or deletes per
  strategy. A failure logs one line with operation,
  adapter, and cause, and never fails a completed reply
  (FR-011).

## Phase 3: Request routing

- A request model that matches a declared name, case
  insensitively and without a conversation part, routes
  through the declaration. The session source does not
  apply: the declaration owns the session. A declared
  name wins over a legacy alias of the same name. Every
  other model keeps the established alias addressing
  (FR-007, FR-013, FR-015).
- Scope checks follow the key form. A model-scoped key
  reaches only its declared models. A legacy
  session-scoped key reaches a session-bound declared
  model by uuid, and never a volatile or title model,
  whose session is dynamic. An unscoped key reaches
  everything (FR-009).
- A volatile request sends the full request history, not
  the incremental tail: the created session is empty, so
  the tail alone would lose the conversation. Streaming,
  tool calls with correction turns, and image input run
  the established flow inside the created session. A
  guard closes the session on every exit: success, turn
  failure, buffered tool answer, stream end, and client
  disconnect. The guard drop is the backstop when a flow
  ends without its explicit close (FR-004).
- A title request resolves its session before the turn
  flow starts; a resolution failure answers before any
  response byte. Listen-only on a volatile model is a
  400: a fresh session holds no turn to observe.
- Mark seen skips volatile sessions: the session closes
  with the request, so no unread state survives to clear.
  Title and session models mark as before.
- `GET /v1/models` lists exactly the declared models,
  filtered by token scope, when declarations exist. With
  none, the legacy alias list answers unchanged (FR-008).
- Startup refuses only when no alias, no web cookie, and
  no declared model exist. Declared session models serve
  through the gadget adapter with no web credential;
  volatile and title models then fail explicitly per
  request (FR-010, FR-015).

## Phase 4: Orphan sweep

- The client spawns the sweep beside the credential
  refresh loop when a web credential is configured: a
  first run shortly after startup, once derivation has
  settled, then hourly. Without a web credential no task
  spawns and no error repeats (FR-012).
- One sweep lists sessions and removes active sessions
  under the volatile title prefix whose last update is
  older than one hour, with the global close strategy.
  Each removal logs one line. Younger sessions and every
  session outside the prefix stay untouched. The
  selection is a pure function over the list entries.

## Phase 5: Documentation

- `docs/capabilities.md`: the routing table lists exactly
  the registry operations, lifecycle rows included. The
  model addressing section declares the model forms,
  volatile semantics, title resolution, and the sweep.
- `docs/configuration.md`: the `SHIM_MODEL_<NAME>` and
  `SHIM_VOLATILE_STRATEGY` variables, the model scope
  syntax, and the legacy deprecation.
- `docs/authentication.md` and `docs/limitations.md`:
  scope by model, and the archived-volatile limit.

## Phase 6: Verification

- Unit tests beside the code, fake fixtures only:
  declaration parsing, strategy override, scope parsing,
  collision and undeclared-scope refusal, lifecycle route
  shapes on the fake tunnel, title resolution, volatile
  close on success, failure, and disconnect, close
  failure beside a completed reply, sweep selection,
  models list filtering, and legacy regression
  (SC-001 to SC-007).
- The registry test reads the documentation routing
  table and checks the operation set matches.
- Coverage stays at or above 90 percent where the gate
  applies; branch CI green on the exact head before the
  pull request opens (SC-008).
- Live verification on the reference deployment follows
  merge and deploy: volatile memory isolation, delete
  leaves nothing, title create, reuse, and recreate,
  scoped token refusal, missing-credential error, sweep
  on a planted orphan, and legacy alias regression.
