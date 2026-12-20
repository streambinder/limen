# Declare models through environment keys with session strategies

## Status

Accepted on 2026-12-20. The repository owner ratified
this decision with specification
`008-model-session-strategies`.

## Context and Problem Statement

Cycle 007 gives the shim a generic client over web and
gadget adapters. Models are still declared indirectly:
session aliases map names to session IDs, model aliases
name the agent, and scoped keys name a session. The owner
rule from cycle 007 stands: the models list is populated
only by explicit operator configuration.

The web credential now proves the full session lifecycle:
start, rename, archive, and delete all answer through the
tunnel, duplicate titles are allowed, and the session list
excludes archived sessions. That makes three model kinds
possible: bound to a configured session, resolved by title
at runtime, and volatile per request with a close at the
end of the request.

The encoding question is how the operator declares these
models and which tokens reach them. An alias layer between
model and session adds a second indirection with no
capability gain. A single JSON document admits any model
name but is painful to write by hand in container and
automation configuration.

## Considered Options

1. Extend the alias map values with strategy objects.
2. One `SHIM_MODELS` JSON document declaring every model.
3. Pattern-matched `SHIM_MODEL_<NAME>` keys, one model per
   key, tagged-union values, token scope by model name.

## Decision Outcome

Chosen option: option 3, ratified by the owner on
2026-12-20 with specification
`008-model-session-strategies`.

Each `SHIM_MODEL_<NAME>` key declares one exposed model;
the exposed name is the suffix in lowercase. The value is
`volatile`, `volatile:archive`, `volatile:delete`,
`session:<uuid>`, a bare uuid, or `title:<session title>`.
`SHIM_VOLATILE_STRATEGY` sets the global close default,
archive unless set to delete. Access tokens stay on
`SHIM_API_KEYS`; a scoped token names its models as
`key=model1+model2`, and an unscoped token reaches every
declared model. Legacy alias and session-scope
configuration keeps working when no model keys are
declared.

Justification: option 1 keeps the alias indirection the
owner review removed and cannot express token scope by
model. Option 2 trades hand-writability for name freedom
the deployment does not need. Option 3 declares one model
per line in any environment surface, keeps the model name
as the only alias, and puts the close strategy next to the
model it governs.

## Consequences

- Positive: volatile and title models need no session IDs
  in configuration. Token scope reads as model names an
  operator recognizes. Legacy deployments keep working.
- Positive: session lifecycle operations join the generic
  client registry as web-adapter operations, so failure
  logging and degradation stay uniform.
- Negative: model names hold letters, digits, and
  underscores only. A name with a slash or dash needs a
  rename at declaration time.
- Negative: archived volatile sessions cannot be
  enumerated later. The delete strategy is the auditable
  close; archive is the invisible one. The operator picks
  per model.
- Neutral: one shim instance still manages exactly one
  agent. Model configuration carries no agent selection.
