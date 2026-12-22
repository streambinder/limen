# Feature Specification: DM Registry

**Feature Branch**: `feat/dm-registry`

**Created**: 2026-12-22

**Status**: Ratified by the owner on 2026-12-22 with
the recommendations on Q-001 to Q-008. Q-004 is
decided by the owner, 2026-12-22.

**Input**: Owner direction, 2026-12-22. Declare
decision models (DMs) like models: `SHIM_DM_<NAME>`
beside `SHIM_MODEL_<NAME>`. A gadget-only operator
binds a DM to a specific session. A token scope names
the models and the DMs it reaches. Model and DM
identifiers never overlap. Owner amendment, same day:
`SHIM_DM_*` has the same structure as `SHIM_MODEL_*`,
with the same semantic rules and the same token-scope
application, including `SHIM_DM_<NAME>_PROMPT`. The
actual model prefix is `SHIM_MODEL_`, singular.

## Hypothesis Challenge

Problem hypothesis: cycle 015 gives every scoped token
classifier access, and one global channel serves every
caller. The operator cannot grant DM access to one
token and withhold it from another, and cannot bind
different callers to different sessions.

Evidence from the live deployment, 2026-12-22:

- `POST /v1/decisions` runs `auth_scope` then
  `resolve_model`, the completions path. No key and a
  bad key answer 403 at nginx and at the shim. A token
  scoped to one model asking for another model answers 403. A valid scoped token with the model omitted
  answers 200. Auth exists; DM authorization does not.
  Every token that reaches any model reaches the
  classifier on that model, the guest token included.
- `SHIM_DM_CHANNEL` is one value for the whole shim:
  `volatile` default, `main`, a session UUID, or
  `title:<title>`. One shared session serializes every
  caller. A gadget-only deployment that wants two
  isolated classifier sessions, one per caller class,
  cannot express it.
- Models already solve the same shape. `SHIM_MODEL_<NAME>`
  declares a flat lowercase name bound to a channel,
  `SHIM_MODEL_<NAME>_PROMPT` adds a prompt, and
  `SHIM_API_KEYS` scopes a token with
  `key=model1+model2`, validated at startup against the
  declared names plus the discovered default model.
  The DM registry reuses that machinery instead of
  inventing a second one. Same structure means one
  declaration grammar, not two similar ones: suffix
  name lowercased, `_PROMPT` companion key, channel
  value grammar, duplicate and invalid refusal at
  startup, sorted declarations, scope names lowercased
  and validated after discovery, case-insensitive
  request names echoed lowercase, and omitted-name
  precedence by reachable set.

Alternatives considered:

- A boolean scope flag per token, DM on or off. It
  withholds access but binds no session per caller,
  and a second flag dimension grows beside names.
  Rejected: names already carry both facts.
- Keep one channel, document that every token
  classifies. The guest-token exposure stays, and the
  gadget-session-per-caller case stays impossible.
  Rejected by the owner direction.
- A separate DM token list. Two key surfaces to
  rotate, two scope grammars, and nginx duplicates the
  key check already. Rejected: one token, one scope
  set, names partitioned by the non-overlap rule.

Verdict: build. The registry is a configuration and
authorization cycle. The classifier turn, prompt,
validation, and derivation of cycle 015 do not change.

## User Scenarios & Testing

### User Story 1 - DM access is granted per token (Priority: P1)

The operator declares `SHIM_DM_TRIAGE=volatile` and
scopes one token `key=triage`, another `key=guest`.
The first token classifies. The guest token, valid for
completions, receives 403 on `/v1/decisions`.

**Independent Test**: fake-gateway requests show 200
for the DM-scoped token and 403 `invalid_api_key` for
the model-only token, with no session started for the
denied request.

### User Story 2 - Gadget-only DM on a specific session (Priority: P1)

A deployment with no web credential declares
`SHIM_DM_OPS=main` and `SHIM_DM_AUDIT=session:<uuid>`.
Each DM runs in its session, serialized per DM, never
deleted. Two DMs on two sessions classify in parallel.

**Independent Test**: scripted turns land in the two
configured sessions, a second request on one DM waits
for the first, and no delete call fires.

### User Story 3 - Names never collide (Priority: P1)

The operator declares a model and a DM with the same
name, or a DM named as the discovered default model.
Startup refuses with a named error. A token scope
naming an undeclared identifier also refuses startup.

**Independent Test**: config parsing and scope
validation tests cover model/DM collision, default
collision, duplicate DM, and unknown scope name.

### User Story 4 - Zero configuration still classifies (Priority: P2)

No `SHIM_DM_*` declared. Decisions behave as cycle
015: one implicit volatile DM, reachable by any token
that reaches a model, model field resolving as today.

**Independent Test**: the cycle 015 test suite passes
unchanged with no DM declarations.

### Edge Cases

- A DM name in a completions, responses, audio, or
  images request: 404 `model_not_found`, as any
  unknown model. DMs are not models.
- A model name in a decisions request while DMs are
  declared: Q-001 decides acceptance or 400.
- Omitted model field with several reachable DMs:
  Q-002 decides the precedence and the error.
- `SHIM_DM_CHANNEL` still set: Q-003 decides refusal
  or mapping. The documentation shows only the new
  declarations either way.
- A volatile DM without a web credential: the explicit
  missing-credential error, no turn, as cycle 015.
- A title DM without a web credential: same named
  error. Title resolution needs the web credential.
- Two DMs bound to the same session UUID: allowed,
  one serialization lock per session, not per DM name,
  so turns never interleave in one transcript.
- A DM prompt on a shared session: prepended on every
  request, as model prompts behave on bound sessions.
- `SHIM_DM_<NAME>_PROMPT` with no declared DM, an empty
  prompt, or two prompt keys for one DM in different
  cases: startup refuses, exactly as model prompts.
- A DM name ending in `_PROMPT`: the companion-key rule
  claims the suffix, as it does for models; such a DM
  cannot be declared.

## Requirements

### Functional Requirements

- FR-001: The operator MUST declare a DM with
  `SHIM_DM_<NAME>=<channel>`, the same declaration
  structure as `SHIM_MODEL_<NAME>`. The exposed name
  is the suffix in lowercase, flat, letters, digits,
  and underscores only; underscores are preserved.
  Declarations are sorted by name. A duplicate name
  in any case, an invalid name, an empty suffix, or an
  invalid channel MUST fail startup with a named
  error, as model declarations do.
- FR-002: The channel grammar MUST match the model
  value grammar: `volatile` and `volatile:delete` for
  a fresh session per request deleted on every exit,
  `session:<uuid>` or a bare UUID, and `title:<title>`
  for a shared session, plus `main`, which models
  reach through the discovered default instead. Values
  are trimmed, UUIDs lowercased, an empty title or a
  non-UUID session value fails startup named, as model
  values do. One deliberate divergence: `volatile`
  never inherits `SHIM_VOLATILE_STRATEGY` and
  `volatile:archive` MUST fail startup, because
  decision state is deleted, never archived (cycle
  015). A shared session MUST never be deleted.
- FR-003: `SHIM_DM_<NAME>_PROMPT` MUST carry the
  optional prompt of the named DM, with the model
  prompt rules exactly: the DM must be declared, the
  prompt is trimmed and non-empty, one prompt per DM,
  a duplicate prompt key in any case refuses startup,
  and a prompt without its DM refuses startup. The
  prompt precedes the classifier instruction on every
  request, volatile or shared. Decided by the owner,
  2026-12-22 (Q-004).
- FR-004: DM names, declared model names, and the
  discovered default model name MUST be pairwise
  disjoint. A collision MUST fail startup with a named
  error naming both declarations. The default-model
  check runs after discovery, where scope validation
  already runs. (Q-007.)
- FR-005: Token scope applies to DMs exactly as to
  models. A scope `key=name1+name2` MUST name models
  and DMs in one set over the union namespace; scope
  names are trimmed and lowercased. Scope validation
  runs after discovery, accepts declared models,
  declared DMs, and the discovered default model, and
  MUST refuse startup on any other name, so a typo
  cannot silently widen or narrow access. An unscoped
  token reaches every model and every DM; an empty
  scope authorizes nothing. Reachable-name filtering
  by scope is the model rule, unchanged. (Q-006.)
- FR-006: `POST /v1/decisions` MUST authorize against
  DM scope. With DMs declared, a token whose scope
  names no reachable DM for the request MUST receive
  403 `invalid_api_key` before any session starts.
  With no DM declared, the implicit volatile DM of
  FR-009 applies and cycle 015 behavior is unchanged.
- FR-007: The decisions `model` field MUST resolve in
  the union namespace, which FR-004 keeps unambiguous.
  A DM name selects that DM: its channel and its
  prompt. Whether a model name stays accepted, and
  what it selects, is Q-001. Request names match
  case-insensitively and the response `model` field
  echoes the resolved name lowercase, as model
  resolution does.
- FR-008: An omitted `model` field MUST follow the
  model omitted-name precedence over reachable DMs:
  explicit name first, then the single reachable DM
  of the token, ending in a named 400 when no rule
  selects one. Models then fall to the discovered
  default when reachable; a declared DM registry has
  no default DM, so that step has no DM counterpart.
  Q-002 fixes the final form.
- FR-009: With no `SHIM_DM_*` declaration, one implicit
  volatile DM MUST serve decisions exactly as cycle
  015, reachable through model scope as today. The
  implicit DM has no name and appears in no listing.
- FR-010: `SHIM_DM_CHANNEL` MUST NOT silently coexist
  with the registry. Q-003 fixes refusal or mapping.
  User documentation MUST show only `SHIM_DM_<NAME>`
  declarations, with no legacy narrative.
- FR-011: Shared-session serialization MUST be per
  session identity: requests on one DM, and on two DMs
  bound to one session, serialize including correction
  turns. Requests on different sessions MUST NOT block
  each other.
- FR-012: Volatile DM sessions MUST carry the
  `limen-decisions-` title prefix and the orphan sweep
  MUST delete them, never archive, as cycle 015. Logs
  MUST name the DM, question counts, and timings, and
  never the state or answers.
- FR-013: `GET /v1/models` MUST list models only.
  Whether DMs gain a listing is Q-005.
- FR-014: Completions, responses, audio, images, and
  videos resolution MUST NOT accept DM names. The
  classifier turn, validation, derivation, deadline,
  and error codes of cycle 015 MUST NOT change.

### Key Entities

- **DM declaration**: a flat lowercase name, a channel,
  and an optional prompt. Declared by the operator,
  disjoint from every model name.
- **Token scope**: one set of names over the union
  namespace. Membership grants the named model or DM.
- **Implicit DM**: the unnamed volatile DM of the
  zero-configuration deployment.

## Success Criteria

- SC-001: A token scoped to a model only receives 403
  on decisions while DMs are declared, and a token
  scoped to a DM classifies, both measured against a
  fake gateway with no session started on denial.
- SC-002: Two DMs on two sessions classify in parallel;
  two requests on one shared session serialize; no
  shared session is deleted.
- SC-003: Model/DM name collision, default-model
  collision, and unknown scope name each refuse
  startup with a named error in tests.
- SC-004: With no DM declared, the cycle 015 behavior
  and tests pass unchanged.
- SC-005: Live after deploy: the guest-scoped token
  receives 403 on decisions, a DM-scoped token answers
  a batch, and the session list returns to baseline.

## Questions for Ratification

- Q-001: In decisions, does the `model` field accept
  DM names only, or DM and model names? Recommendation:
  while DMs are declared, DM names only; a model name
  answers 400 `model_not_found` naming the DM
  requirement. The operator who wants cycle 015
  behavior declares one volatile DM and scopes it.
  Accepting model names beside DMs would keep an
  implicit-DM route that bypasses DM scope, the exact
  exposure this cycle closes. With no DMs declared,
  model names keep working through the implicit DM of
  FR-009, so zero-configuration clients never break.
- Q-002: Omitted `model` precedence. Recommendation:
  explicit name, then the single reachable DM, then a
  named 400 `model_required` listing that the token
  reaches several DMs. No default-DM concept beside
  the implicit one: a declared registry has no silent
  favorite, matching the single-reachable-model rule
  of cycle 009. With no DMs declared, cycle 015
  omitted-model precedence over models is unchanged.
- Q-003: `SHIM_DM_CHANNEL` beside the registry.
  Recommendation: startup refuses with a named error
  directing the operator to `SHIM_DM_<NAME>`. Clean
  cutover, no mapping table, no legacy behavior to
  test, and the documentation shows only declarations.
  The variable shipped one day before this cycle; the
  migration cost is one line of operator config.
- Q-004: Per-DM prompt `SHIM_DM_<NAME>_PROMPT`.
  Decided by the owner, 2026-12-22: yes, with the same
  structure and semantic rules as
  `SHIM_MODEL_<NAME>_PROMPT` (FR-003). Not open.
- Q-005: List DMs in `GET /v1/models` or a new listing.
  Recommendation: no listing. `/v1/models` stays the
  model surface clients already parse; a DM in it
  would invite completions calls that 404. Decisions
  clients are operator-configured with the DM name.
- Q-006: Unscoped token reach. Recommendation: every
  model and every DM, matching unscoped semantics on
  every other surface. Scoping is the operator opt-in
  to restriction.
- Q-007: Collision with the discovered default model
  name. Recommendation: startup refuses after
  discovery, same point as scope validation. The
  alternative, the DM shadows the default, reopens the
  ambiguity FR-004 exists to remove.
- Q-008: Imperium rendering. Recommendation: mirror
  `limen.models` with a `limen.dms` map, name to
  `{channel, prompt}`, channel holding `volatile`,
  `main`, a UUID, or a title directly, and token
  `models` lists renamed in docs to scope lists over
  the union. Rendering and asserts follow the model
  role pattern. The role change lands after the shim
  cycle, as cycle 009 sequenced it.
