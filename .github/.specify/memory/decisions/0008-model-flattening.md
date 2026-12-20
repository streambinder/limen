# Flatten model names and expose a default model

## Status

Accepted on 2026-12-20. The repository owner ratified
this decision with specification
`009-model-flattening`. It supersedes the legacy
retention in decision 0007: alias configuration and
session-scoped keys no longer keep working.

## Context and Problem Statement

Cycle 008 declares models through environment keys,
but the older addressing still sits beside it: a bare
agent alias, prefixed forms naming a session by UUID
or alias name, a session alias map, and colon-scoped
keys naming sessions. Two addressing schemes mean two
places for a client and an operator to disagree, and
the exposed name of the agent keeps its configured
case while declared names are lowercase.

The operator model set is three flat volatile models,
two of them reached by single-model tokens. No caller
needs a prefixed form: the main chat, a session by
header, and a declared model cover every route.

## Considered Options

1. Keep the prefixed forms as a compatibility layer
   beside the flat names.
2. Flatten the declared names only, keep the agent
   alias and its prefixed forms for the main session.
3. One flat lowercase surface: a default model named
   with the agent name lowercased, declared models
   flat beside it, prefixed forms and alias
   configuration removed, token scope by model name
   only, and a single-model token supplying an
   omitted model.

## Decision Outcome

Chosen option: option 3, ratified by the owner on
2026-12-20 with specification `009-model-flattening`.

Zero configuration exposes exactly one model bound to
the main session, named with the discovered agent name
lowercased. Declared models add to it, flat and
lowercase, and a declared name equal to the default
wins. Requests are lowercased and matched
case-insensitively. A model name with a slash does not
exist. The session source header keeps routing the
default model to a session. A prompt is declared
beside its model as `SHIM_MODEL_<NAME>_PROMPT`; the
JSON prompt map keeps working at runtime and loses to
the per-model key. Volatile stays a declared variant
with its per-model purge suffix; the global strategy
is the default only. `key=model1+model2` is the only
scoped key form, and a scope can name or block the
default model. An omitted model resolves by
precedence: explicit, single reachable model of the
token, the default when reachable, else a named
error.

Justification: option 1 keeps two schemes to document,
test, and scope. Option 2 leaves the most-used model
on the old scheme and the case rule split. Option 3
gives one name rule, one scope rule, and one list,
and lets a single-model client carry only its token.

## Consequences

- Positive: the models list is the whole surface,
  lowercase, filtered by scope. A client with a
  single-model token sets no model at all.
- Positive: prompt, binding, and purge of one model
  read as adjacent environment lines.
- Negative: clients on prefixed addresses break at
  deploy and move to a flat name or a session header.
  The owner accepted the break with no migration
  procedure.
- Negative: the default model name depends on
  identity discovery. Without it the default is
  absent and only declared models serve.
- Neutral: one shim instance still manages exactly
  one agent. Model configuration carries no agent
  selection.
