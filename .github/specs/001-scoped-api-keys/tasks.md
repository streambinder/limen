# Tasks: Per-Token Scoping of Model and Session Choice

**Feature Branch**: `feat/scoped-api-keys-001`

**Created**: 2026-12-06

**Status**: Draft

## Phase 1: Scope parsing in `crates/shim/src/config.rs`

- [x] T001 Add `ApiKey` with `key` and `scope` (`None` full access, `Some` session UUIDs)
- [x] T002 Add `parse_api_keys` with `,` items, `:` scope, `;` session list, startup validation
- [x] T003 Change `Config.api_keys` to `Vec<ApiKey>` and call `parse_api_keys` from `from_env`
- [x] T004 Unit tests for `parse_api_keys`: empty, plain, scoped, multi, empty scope, unknown name, duplicate key, case-insensitivity, whitespace

## Phase 2: Enforcement in `crates/shim/src/http.rs` and `crates/shim/src/model.rs`

- [x] T005 Replace `authorized` with `authorize` returning `Open`, `Allowed(scope)`, or `Denied`
- [x] T006 Filter `model_list` by scope and use it in `get_models`
- [x] T007 Check the scope in `post_completions` after `resolve_model`, deny with 403 `invalid_api_key`
- [x] T008 Update the existing `authorized` and `model_list` tests to the new signatures
- [x] T009 Tests: scoped key to its session and UUID succeeds, to another session or UUID gets 403
- [x] T010 Tests: scoped key with a bare alias and with `<alias>/main` gets 403
- [x] T011 Tests: session source naming the scoped session gets 403, model naming it with another source succeeds
- [x] T012 Tests: scoped key lists only its session, full-access keys unchanged, no keys stays open

## Phase 3: Documentation

- [x] T013 Document the scope syntax in `docs/configuration.md`
- [x] T014 Note scoped keys in `docs/authentication.md`

## Phase 4: Verification

- [x] T015 Full gate green locally: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`
- [x] T016 Implementation pull request open, CI green on the exact head, merged with rebase
- [x] T017 Deploy job result checked after the merge
