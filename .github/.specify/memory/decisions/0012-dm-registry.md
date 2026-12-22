# 0012. Decision models declared beside models

**Status**: Accepted. Ratified by the owner with
spec 016 on 2026-12-22.

## Context

Cycle 015 authorizes decisions through model scope:
every token that reaches a model reaches the
classifier, and one global `SHIM_DM_CHANNEL` binds
every caller to one session. The operator cannot
withhold DM access from a guest token, and a
gadget-only deployment cannot bind different caller
classes to different sessions. Models already carry
the needed shape: declared flat names, channel
bindings, prompts, and token scope validated at
startup.

## Decision

The operator declares a decision model with
`SHIM_DM_<NAME>=<channel>` plus an optional
`SHIM_DM_<NAME>_PROMPT`, the same structure as
`SHIM_MODEL_<NAME>` and its prompt companion, with the
same semantic rules: flat lowercase suffix, prompt
declared, non-empty, and single, duplicate and invalid
declarations refusing startup, channel grammar as the
model value grammar plus `main`, and token scope
applied over the union namespace exactly as over
models. Decision state stays deleted: `volatile`
never archives and never inherits the global volatile
strategy. DM
names, declared model names, and the discovered
default model name are pairwise disjoint; a collision
refuses startup. Token scope names models and DMs in
one set over the union namespace; an unscoped token
reaches all. While DMs are declared, decisions
accepts DM names in the `model` field and authorizes
against DM scope; a model-only token receives 403
before any session starts. With no DM declared, one
implicit volatile DM serves decisions as cycle 015.
`SHIM_DM_CHANNEL` refuses startup; declarations are
the only configuration. Shared-session turns
serialize per session identity.

## Consequences

DM access becomes a grant the operator scopes per
token, and each DM binds its own session, so a
gadget-only deployment classifies on configured
sessions per caller class. The cost is one more
declaration surface mirroring models, kept from
drifting by a shared declaration parser, and a clean
cutover from the single channel variable. The
classifier turn, validation, and derivation do not
change.
