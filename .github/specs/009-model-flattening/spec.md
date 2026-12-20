# Feature Specification: Model Flattening

**Feature Branch**: `feat/009-model-flattening`

**Created**: 2026-12-20

**Status**: Ratified by the owner on 2026-12-20, with the
default model, the flat lowercase names, the prompt key
pattern, and the single-model token default settled.
Decision 0008 is accepted with it.

**Input**: Owner direction, 2026-12-20. Every exposed
model name is lowercase, the default included. Declared
models are flat, with no agent prefix, and prefixed
addressing is removed. Zero configuration exposes one
model bound to the main session, named with the agent
name lowercased. A token scope can block that model. A
model prompt is declared beside its model. A token that
reaches exactly one model supplies the model when the
client omits it.

## Hypothesis Challenge

The request rests on four hypotheses. The current code
and the operator model set confirm three and bound one.

Hypothesis 1: the agent name is known at startup, so a
zero-configuration default model can carry it. Confirmed
with a bound.

- Startup discovery already asks the gadget service for
  the agent name and registers it before serving. The
  default model name is that name lowercased.
- When discovery fails, no name exists to expose. The
  shim still starts on declared models or a web
  credential, and the default model is absent until a
  restart discovers the name. No invented placeholder
  name appears in the models list.

Hypothesis 2: flat names cover every operator caller.
Confirmed by the operator model set.

- The operator declares three volatile models: a guest
  model with a restrictive prompt and delete purge, a
  scratch model with archive purge and no prompt, and a
  product integration model with delete purge and an
  infrastructure prompt. Each is a flat name already.
- Two of the three tokens reach exactly one model. Those
  clients need only their token once the single-model
  default lands; the model field stops being a second
  place to keep in sync.
- Session-bound callers keep two routes: a declared
  session or title model, and the default model with a
  session source header. A session UUID inside the model
  name is not needed to reach a session.

Hypothesis 3: removing the prefixed forms loses no
capability. Confirmed by the addressing code.

- The prefixed forms resolve to three things: the main
  chat, one session by UUID, and one named session. The
  default model covers the main chat. The session source
  header covers a session by UUID or label. A declared
  model covers a named session, with a prompt and a
  token scope the alias form never had.
- The session-UUID-in-model form is therefore removed,
  not kept as an explicit flat form. One addressing
  scheme stays: a flat model name, plus the session
  source for the default model.

Hypothesis 4: one prompt key per model reads better than
one JSON map for every prompt. Confirmed by design
review with the owner.

- `SHIM_MODEL_<NAME>_PROMPT` sits beside
  `SHIM_MODEL_<NAME>` in any environment surface, one
  model per pair of lines, no JSON quoting.
- The JSON prompt map keeps working at runtime. The
  per-model key wins when both name the same model.
  Documentation shows the per-model key only.

## User Scenarios & Testing

### User Story 1 - Default model at zero configuration (Priority: P1)

The operator sets no model keys. A client lists models
and sees one entry: the agent name lowercased. A
completion to that name, in any case, runs in the main
session. A completion with no model field runs there
too. A session source header still routes the default
model to a named session.

**Why this priority**: the default is the surface every
simple client touches first.

**Independent Test**: start with no model configuration,
list models, complete with the name in mixed case,
complete with no model field, and confirm both turns
land in the main session.

**Acceptance Scenarios**:

1. **Given** no declared models, **When** models are
   listed, **Then** exactly the default model appears,
   lowercase.
2. **Given** the default model, **When** a request names
   it in any case, **Then** the turn runs in the main
   session and the response names the model lowercase.
3. **Given** no model field and an unscoped token,
   **When** a completion runs, **Then** the default
   model serves it.
4. **Given** a session source header, **When** the
   default model serves the turn, **Then** the turn runs
   in the sourced session.

---

### User Story 2 - Flat declared models, no prefix (Priority: P1)

The operator declares volatile models beside the
default. The models list shows the default plus the
declared names, all lowercase, filtered by token scope.
A prefixed address and an unknown name both answer 404
`model_not_found`. A token scoped to one declared model
does not see or reach the default.

**Why this priority**: flattening is the breaking change
this cycle exists for; it must be total, not layered.

**Independent Test**: declare two models, scope a token
to one, list with each token, complete on the flat
names, and watch the prefixed form refuse.

**Acceptance Scenarios**:

1. **Given** declared models, **When** models are
   listed unscoped, **Then** the default and every
   declared name appear, lowercase.
2. **Given** a token scoped to one declared model,
   **When** it lists or requests the default, **Then**
   the default is absent and the request is refused.
3. **Given** a prefixed model address, **When** a
   completion runs, **Then** the answer is 404
   `model_not_found`.

---

### User Story 3 - Single-model token supplies the model (Priority: P1)

A product client holds a token scoped to exactly one
model and sends no model field. The shim serves that
model. A token scoped to several models including the
default serves the default. A token scoped to several
declared models without the default gets a named error,
because no precedence rule can pick for it.

**Why this priority**: two of the three operator tokens
are single-model; their clients drop the model setting.

**Independent Test**: omit the model under each token
shape and confirm the served model or the named error.

**Acceptance Scenarios**:

1. **Given** a token reaching exactly one model,
   **When** the model field is absent, **Then** that
   model serves the turn.
2. **Given** a token reaching the default among others,
   **When** the model field is absent, **Then** the
   default serves the turn.
3. **Given** a token reaching several declared models
   and not the default, **When** the model field is
   absent, **Then** the answer is a named 400 error.
4. **Given** an explicit model, **When** a completion
   runs, **Then** the explicit model wins over every
   default rule.

---

### User Story 4 - Prompt beside the model (Priority: P2)

The operator declares a volatile model and its prompt
as two environment keys. The prompt is prepended to
every turn on that model as a system line. A prompt key
for an undeclared model refuses startup.

**Why this priority**: the guest and integration models
are defined by their prompts; the prompt belongs with
the declaration.

**Independent Test**: declare a model with a prompt key,
run a turn, and confirm the prompt leads the forwarded
text. Remove the model key and confirm startup refuses.

**Acceptance Scenarios**:

1. **Given** `SHIM_MODEL_<NAME>_PROMPT`, **When** a turn
   runs on the model, **Then** the prompt leads it.
2. **Given** a prompt key with no model key, **When**
   the shim starts, **Then** startup refuses with a
   named error.
3. **Given** both prompt forms for one model, **When**
   a turn runs, **Then** the per-model key wins.

### Edge Cases

- Identity discovery fails and declared models exist.
  The shim starts, the list holds the declared models,
  and the default is absent. An omitted model under an
  unscoped token then has no default to serve and gets
  the named error, unless exactly one model is
  reachable.
- A declared model name equals the discovered default
  name. The declaration wins, the name appears once,
  and the collision logs at startup.
- A token scope names the default model. The name is
  known only after discovery, so scope validation runs
  at startup after discovery: a scope name that is
  neither declared nor the default refuses startup.
- A key carries a colon scope. Startup refuses with a
  named error naming the model scope form, so a stale
  configuration fails loudly instead of silently
  changing meaning.
- The model field is present but empty. It counts as
  omitted and follows the same precedence.

## Requirements

### Functional Requirements

- **FR-001**: With no model configuration, the shim
  MUST expose exactly one model bound to the main
  session, named with the discovered agent name
  lowercased.
- **FR-002**: Declared models MUST add to the default
  model. A declared name equal to the default name
  MUST win, appear once, and log the collision.
- **FR-003**: Every exposed model name MUST be
  lowercase. Request model names MUST be lowercased
  and matched case-insensitively, and the response
  MUST name the model in its lowercase form.
- **FR-004**: Prefixed addressing MUST be removed: a
  model name containing a slash MUST answer 404
  `model_not_found`, as must any unknown name.
- **FR-005**: The session source header MUST keep
  routing the default model to a session by UUID,
  label, or the main chat. Declared models MUST keep
  owning their session.
- **FR-006**: `SHIM_MODEL_<NAME>_PROMPT` MUST declare
  the prompt of the named declared model, prepended
  as a system line. A prompt key without its model
  key MUST refuse startup. The JSON prompt map MUST
  keep working, and the per-model key MUST win.
- **FR-007**: Volatile MUST stay a declared variant
  only, never a default. The per-model purge suffix
  MUST stay; `SHIM_VOLATILE_STRATEGY` MUST stay the
  global default only.
- **FR-008**: `key=model1+model2` MUST be the only
  scoped key form. A colon scope MUST refuse startup
  with a named error. A scope MUST be able to name
  the default model, and a scope that excludes it
  MUST block it.
- **FR-009**: An omitted model MUST resolve by
  precedence: the explicit model first, then the
  single reachable model of the token, then the
  default model when the token reaches it, else a
  named 400 error.
- **FR-010**: `GET /v1/models` MUST list the default
  model plus the declared models, filtered by token
  scope, all lowercase.
- **FR-011**: Session alias configuration MUST leave
  the runtime surface. Documentation MUST describe
  the current configuration only.
- **FR-012**: One shim instance MUST manage exactly
  one agent. Model configuration carries no agent
  selection.
- **FR-013**: Cycle 008 behavior MUST NOT regress:
  volatile lifecycle, title resolution, close
  strategies, the orphan sweep, and the explicit
  missing-credential error stay as ratified.

### Key Entities

- **Default model**: the main-session model exposed at
  zero configuration, named with the agent name
  lowercased.
- **Declared model**: one `SHIM_MODEL_<NAME>` key, its
  flat lowercase name, its binding, and its optional
  prompt key.
- **Reachable set**: the models one token may use: the
  default plus the declared models, narrowed by scope.
- **Omitted-model precedence**: explicit, single
  reachable, default, named error.

## Success Criteria

### Measurable Outcomes

- **SC-001**: Zero configuration lists exactly one
  lowercase model, and completions to it in any case
  and with no model field land in the main session.
- **SC-002**: Declared models list flat beside the
  default, filtered by scope; a scoped token neither
  sees nor reaches the default.
- **SC-003**: A prefixed address answers 404
  `model_not_found`; no slash form resolves.
- **SC-004**: A single-model token with no model field
  is served by its model; a multi-model token without
  the default gets the named error.
- **SC-005**: A prompt key leads its model turns; a
  prompt key without a model refuses startup.
- **SC-006**: Volatile, title, and session declared
  models behave as in cycle 008, verified by the
  existing test suite.
- **SC-007**: Unit coverage stays at or above the
  constitution gate, and CI is green on the exact
  branch head before the pull request opens.

## Settled Questions

- **Q-001, session UUID in the model name**: removed.
  The session source header and declared models cover
  every session route. Ratified 2026-12-20.
- **Q-002, declared name equal to the default**:
  the declaration wins and the collision logs.
  Ratified 2026-12-20.
- **Q-003, prompt form precedence**: the per-model
  prompt key wins over the JSON prompt map.
  Ratified 2026-12-20.

## Out of Scope

- Standard API surfaces beyond chat completions.
  Later cycles on the generic client registry.
- A second agent instance. One shim, one agent
  (constitution).
- Renaming the JSON prompt map variable. It keeps
  working; documentation shows the per-model key.
