# Implementation Plan: DM Registry

**Branch**: `feat/dm-registry` | **Spec**: spec.md

## Summary

Declare decision models beside models. `SHIM_DM_<NAME>`
binds a flat name to a channel and
`SHIM_DM_<NAME>_PROMPT` carries its prompt, the same
structure as `SHIM_MODEL_<NAME>` and its prompt
companion, with the same semantic rules and token-scope
application. Token scope covers the union namespace,
and decisions authorizes against DM scope. No
classifier behavior changes.

## Technical Context

- Rust shim, `crates/shim/src/config.rs` owns env
  parsing, `crates/shim/src/http.rs` owns auth and
  resolution, `crates/shim/src/decisions.rs` owns the
  classifier turn.
- `parse_model_declarations` is the pattern to mirror
  exactly: suffix name lowercase flat, underscores
  preserved, `_PROMPT` companion key with declared,
  non-empty, single-prompt refusal, duplicate in any
  case and invalid refusal, sorted output. One shared
  declaration parser parameterized by prefix and value
  parser is preferred over two copies, so the grammar
  cannot drift.
- `parse_dm_channel` already parses the channel
  grammar; it generalizes to a per-declaration value
  parser with the key named in errors.
- `validate_scopes` already runs after discovery and
  refuses unknown scope names; it gains DM names and
  the default-collision check. Scope parsing is
  unchanged: names trimmed and lowercased, unscoped
  reaches all, empty scope authorizes nothing.
  `reachable_names` filtering and the omitted-name
  precedence generalize over the reachable DM set,
  minus the default step, which has no DM counterpart.
- No new dependency. No constitution amendment: the
  registry is operator configuration, no stored state.

## Design

- `DmDecl { name, channel: DmChannel, prompt }` beside
  `ModelDecl`. `Config.dms: Vec<DmDecl>` replaces
  `Config.dm_channel`. Empty means the implicit
  volatile DM.
- `parse_dm_declarations` mirrors the model parser,
  prompt companion included, ideally through the shared
  parser above. Channel values match the model grammar
  plus `main`; `volatile:archive` and inheritance of
  `SHIM_VOLATILE_STRATEGY` stay refused, decision state
  is deleted.
  `SHIM_DM_CHANNEL` set to a non-empty value refuses
  startup naming `SHIM_DM_<NAME>` (Q-003). The key
  `SHIM_DM_CHANNEL` itself must not parse as a DM named
  `channel`: the refusal checks it first.
- Collision check in two places: declared model names
  against DM names at parse time, and both against the
  discovered default name in `validate_scopes`.
- Decisions resolution: with DMs declared, resolve the
  `model` field against DM names and token scope;
  omitted field follows Q-002 precedence. With no DMs,
  the cycle 015 `resolve_model` path runs unchanged
  and the implicit DM is volatile with the model
  prompt.
- Shared-session locks keyed by session identity
  (`main`, UUID, resolved title session ID) in one map,
  replacing the single DM lock. Volatile DMs take no
  lock.
- Docs: configuration gains the DM declaration table
  beside models; capabilities and limitations state
  scope behavior in plain sentences. No legacy
  narrative.

## Verification

- Unit tests: parser matrix, prompt companion,
  collisions, scope validation, resolution precedence,
  denial before session start, per-session locking.
- Existing suite unchanged for zero-configuration.
- Live after deploy: guest token 403 on decisions,
  DM-scoped batch 200, session baseline restored.
