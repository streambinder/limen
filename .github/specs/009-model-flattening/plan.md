# Implementation Plan: Model Flattening

**Feature Branch**: `feat/009-model-flattening`

**Created**: 2026-12-20

**Status**: Ratified with the specification on
2026-12-20, with every settled question: the session
UUID leaves the model name, a declared name equal to
the default wins with a logged collision, and the
per-model prompt key wins over the JSON prompt map.

## Summary

The exposed surface becomes flat and lowercase. Startup
discovery names the default model, the agent name
lowercased, bound to the main session. Declared models
from cycle 008 add to it unchanged: volatile with a
per-model purge suffix, session-bound, title-resolved.
Prefixed addressing, session aliases, and colon-scoped
keys leave the runtime. A prompt key sits beside each
model key. An omitted model resolves by precedence:
explicit, single reachable model of the token, the
default when reachable, else a named error. The models
list shows the default plus the declared models,
filtered by scope.

## Phase 1: Configuration

- `config.rs`: `Config` loses the model alias list and
  the session alias map. It gains `default_model`, set
  by startup discovery, and the JSON prompt map stays
  as the runtime prompt surface beside the new key.
- `ModelDecl` gains an optional prompt.
  `parse_model_declarations` reads
  `SHIM_MODEL_<NAME>_PROMPT` keys in the same pass: the
  base name must be declared, the prompt must be
  non-empty, and a duplicate refuses startup
  (FR-006). `SHIM_MODEL_ALIASES` is no longer a
  declaration guard: the pattern reads it as a model
  named `aliases` like any other suffix, so no
  special case remains.
- `ApiKey.scope` becomes a plain set of model names.
  `parse_api_keys` accepts the unscoped form and
  `key=model1+model2`; a colon scope refuses startup
  with a named error. Scope names are lowercased.
  Validation against the exposed set runs after
  discovery, because a scope may name the default
  model (FR-008).
- The session alias parser and the startup warnings
  for alias configuration are removed. The collision
  warning for a declared name equal to the default
  lives in startup, where the name is known (FR-002).

## Phase 2: Addressing

- `model.rs`: the prefixed resolver and the alias
  models list are removed. What stays is the session
  source resolution, the UUID check, a flat models
  list over names, and the omitted-model selection as
  a pure function over the reachable set and the
  default name (FR-004, FR-005, FR-009, FR-010).
- Reachable set computation is shared by the models
  list, the explicit-model scope check, and the
  omitted-model selection: default plus declared,
  narrowed by scope, declared winning a name
  collision.

## Phase 3: Request routing

- `http.rs`: the request model is trimmed and
  lowercased. An empty model resolves through the
  omitted-model precedence. An explicit name matches
  a declared model or the default; anything else,
  slash forms included, is 404 `model_not_found`
  (FR-003, FR-004).
- The default model routes through the session
  source, exactly as the bare alias did: header, body
  session field, body user field, label to UUIDv5,
  `main` to the main chat. Declared models keep
  owning their session (FR-005, FR-013).
- Scope checks read the reachable set. A token
  scoped away from the default is refused on it and
  never lists it (FR-008, FR-010).
- The prompt of a declared model comes from its
  prompt key first, then the JSON prompt map, and is
  prepended as a system line as before (FR-006).
- The response and the log line name the resolved
  model in lowercase (FR-003).

## Phase 4: Startup

- `server.rs`: discovery sets `default_model` to the
  agent name lowercased and logs it. A declared name
  equal to it logs the collision. Scope validation
  runs here: every scope name must be declared or
  the default, else startup refuses (FR-001, FR-002,
  FR-008).
- Startup refuses only when no default was
  discovered, no model is declared, and no web
  credential is configured. Declared models alone
  and a web credential alone still start, with the
  default absent (FR-013).

## Phase 5: Documentation

- `docs/capabilities.md`: the models section states
  the default model, the flat names, the omitted
  model precedence, and the prompt key. The declared
  model semantics from cycle 008 stay.
- `docs/configuration.md`: the prompt key variable,
  the scope form naming the default, and the
  omitted-model rule. The JSON prompt map row goes.
- `docs/authentication.md` and `docs/overview.md`:
  scope and model wording matches the flat surface.
  No removed configuration is described.

## Phase 6: Verification

- Unit tests beside the code, fake fixtures only:
  prompt key parsing and refusal, colon scope
  refusal, scope naming the default, flat list
  filtering, omitted-model precedence over every
  token shape, prefixed address refusal, default
  routing with a session source, collision handling,
  and the cycle 008 suite unchanged (SC-001 to
  SC-006).
- Coverage stays at or above 90 percent where the
  gate applies; branch CI green on the exact head
  before the pull request opens (SC-007).
- Live verification after merge and deploy: models
  list flat with the default, single-model token
  with no model field, scoped token blocked from
  the default, prefixed address refused, prompt
  key leading a guest turn, volatile isolation.
