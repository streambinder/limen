# Implementation Plan: Per-Token Scoping of Model and Session Choice

**Feature Branch**: `feat/scoped-api-keys-001`

**Created**: 2026-12-06

**Status**: Draft

## Scope syntax

Each `SHIM_API_KEYS` item is a key, or a key with a scope:
`key` keeps full access, `key:session1;session2` limits the key
to the named sessions, `key:` authorizes nothing. Scope names are
session alias names, matched case-insensitively, resolved to
session UUIDs at startup. A scope name that is not a configured
session alias fails startup, as does a duplicate key-value. Key
values must not contain `,` or `:`. The scope check applies to
the resolved session ID, not to the spelling of the request: the
main chat (no session ID) sits outside every scope, and a session
source value that is a session alias name maps to the label UUID,
not to the alias UUID, so it does not address the alias session.

## Phase 1: Scope parsing in `crates/shim/src/config.rs`

- Add `ApiKey { key: String, scope: Option<HashSet<String>> }`:
  `None` is full access, `Some` holds the session UUIDs in scope.
- Add `parse_api_keys(raw: &str, session_aliases: &HashMap<String,
String>) -> Result<Vec<ApiKey>, String>`: split the value on
  `,`, trim items, skip empties; split each item on the first
  `:` into key and scope; split the scope on `;`, lowercase each
  name, resolve it through `session_aliases`, and reject an
  unknown name; reject a duplicate key-value.
- Change `Config.api_keys` from `Vec<String>` to `Vec<ApiKey>`.
- Call `parse_api_keys` from `Config::from_env`, after the
  session aliases parse. A parse error fails startup, as other
  configuration errors do.
- Add unit tests: empty value, plain key, one-session scope,
  multi-session scope, empty scope, unknown session name,
  duplicate key-value, scope name case-insensitivity, items
  with surrounding whitespace.

## Phase 2: Enforcement in `crates/shim/src/http.rs` and `crates/shim/src/model.rs`

- Replace `authorized` with `authorize`, returning `Open` when
  no keys are configured, `Allowed(scope)` for a matching key,
  and `Denied` otherwise. The comparison stays constant-time.
- In `get_models`, pass the matched scope to `model_list`, so a
  scoped key sees only the model aliases and its in-scope
  session entries.
- Change `model_list` to take the allowed scope and list only
  the session entries whose UUID is in scope. A `None` scope
  lists everything, as today.
- In `post_completions`, check the scope right after
  `resolve_model` succeeds and before any gadget interaction:
  a scoped key allows the turn only when the resolved session
  ID is in scope. A denied turn answers 403 with code
  `invalid_api_key` through the existing `deny` response, and
  logs no message contents.
- Update the existing `authorized` and `model_list` unit tests
  to the new signatures, and add tests: scoped key to its
  session succeeds, scoped key to another session gets 403,
  scoped key to the session UUID succeeds, scoped key to
  another UUID gets 403, scoped key with a bare alias gets 403,
  scoped key with `<alias>/main` gets 403, scoped key with a
  bare alias and a session source naming the scoped session
  gets 403 (the label maps to a different UUID), scoped key
  with the model naming the scoped session and a session source
  naming another session succeeds, scoped key lists only its
  session in `GET /v1/models`, full-access keys behave as
  today, and no keys configured stays open.

## Phase 3: Documentation in `docs/configuration.md` and `docs/authentication.md`

- Document the scope syntax in the `SHIM_API_KEYS` row and in
  the paragraph below the table: `key`, `key:session`,
  `key:session1;session2`, `key:` for no session, the startup
  validation, and the rule that the scope check applies to the
  resolved session ID.
- Note in `docs/authentication.md` that a key may carry a scope
  and that a scoped key never reaches the main chat.

## Phase 4: Verification

- `cargo fmt --check`, `cargo clippy --all-targets -- -D
warnings`, `cargo test`, all green locally.
- Push the branch and open the implementation pull request.
  Merge only on CI green on the exact head.
- The merge deploys the new image on the host through the
  `deploy` job; the existing flat key parses as full access,
  so the restart is safe. Check the deploy job result.
