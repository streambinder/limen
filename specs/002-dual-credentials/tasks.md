# Tasks: Dual Credentials with Per-Operation Routing

**Feature Branch**: `feat/dual-credentials`

**Created**: 2026-12-07

**Status**: Draft

## Phase 0: Configuration in `crates/shim/src/config.rs`

- [ ] T001 Add `web_token: Option<String>` to `Config`, read from `SHIM_WEB_TOKEN`, trim, empty means absent, never logged
- [ ] T002 Add `web_api_base: String` to `Config`, read from `SHIM_WEB_API_BASE`, default `https://api.muse.ai`, trim trailing slash
- [ ] T003 Change the startup rule in `server.rs::startup`: refuse only when gadget discovery fails AND no web token is configured
- [ ] T004 Unit tests: web token present, absent, empty; web base default, override, trailing slash

## Phase 1: Plain-HTTPS web client in `crates/shim/src/web.rs`

- [ ] T005 Add `WebClient` in new module `crates/shim/src/web.rs` (hyper client feature plus `hyper-rustls` with native roots); confirm CA certificates in the container image (the Dockerfile already installs `ca-certificates`)
- [ ] T006 Add generic `call(method, path, body)` helper: `Authorization: Bearer <token>`, returns status and parsed JSON, never logs token or bodies
- [ ] T007 Add `mark_seen(thread_id)`: `POST /api/chat/{thread_id}/seen`, body `{"thread_id": ...}`; 403/401 is a best-effort miss
- [ ] T008 Add `sessions_list()`: `GET /api/session/list`; 403/401 is a best-effort miss
- [ ] T009 Add `history(thread_id)`: `GET /chat/history` (poll primitive for Phase 3); 403/401 is a best-effort miss
- [ ] T010 Unit tests with a local test HTTP server: method, path, `Authorization` header, body per method; 403 returns a miss, not an error; no log line carries the token

## Phase 2: Route mark seen through the web channel — BLOCKED

Blocked on limen#35 (mark-seen helper and socket op) merging to master. Do not implement before the rebase onto the new master.

- [ ] T011 Change the `mark_seen` helper in `crates/shim/src/http.rs`: web token configured, call `WebClient::mark_seen`; otherwise keep the gadget socket op exactly as #35 ships it
- [ ] T012 Keep the call fire-and-forget, after the turn, non-main sessions only, at the existing call sites
- [ ] T013 Extend the mark-seen tests with a web-token variant (fake web server records the call, no `mark_seen` op reaches the fake gadget); gadget-only tests unchanged

## Phase 3: Noise tunnel in `crates/shim/src/web.rs` (tier 2)

- [ ] T014 Prove the `vm_id` source with a probe first (candidates: `fetch_vms` with the web credential, or the hatch-token response); record the proven source in a code comment
- [ ] T015 Port the tunnel framing from muse-cli `gateway.py`: `wss://hatch.metaaivm.com/v1/noise?vm_id=<vm_id>&auth_token=<hatch_token>`, Noise_XX_25519_AESGCM_SHA256, protobuf ServiceFrame envelopes (`tokio-tungstenite`, `snow`, `prost`)
- [ ] T016 Add `stream_turn(thread_id, text, image)`: send the turn through `chat.stream` over the tunnel, collect the reply by polling `chat.history` until the turn completes
- [ ] T017 Add `cancel_turn(thread_id)`: `POST /chat/cancel` over the tunnel; 403/401 is a best-effort miss
- [ ] T018 Degradation: expired web token degrades the web channel (web-only operations fail, chat falls back to gadget when configured; web-only deployment answers completions with a clear error, not a hang)
- [ ] T019 Unit tests for the framing: encode/decode frame round-trip; replay a captured handshake frame from the Python gateway when one is available

## Phase 4: Cancel on disconnect in `crates/shim/src/http.rs`

- [ ] T020 Wire the cancel into the client-abort path (the `abort` watch channel and the `was_aborted` branches): web token configured, call `WebClient::cancel_turn` for the turn thread ID, then stop the wait and drop the subscription as today
- [ ] T021 No web token: keep the current behavior (stop the wait, drop the subscription, no cancel)
- [ ] T022 Cancel is best-effort and fire-and-forget; it never delays disconnect handling
- [ ] T023 Unit tests: disconnect during a gadget-channel stream with a web token calls the web cancel; without a web token calls no cancel; a cancel failure is ignored

## Phase 5: Documentation

- [ ] T024 Document `SHIM_WEB_TOKEN` and `SHIM_WEB_API_BASE` in `docs/configuration.md` (default base, never log a credential value)
- [ ] T025 Document the web credential in `docs/authentication.md` (hatch token, what it reaches, provisioning outside the repository, no refresh by the shim)
- [ ] T026 Document the routing table in `docs/capabilities.md` with the degradation rule
- [ ] T027 Document that the gadget credential keeps its scope and the derived web-channel token keeps the gadget scope and unlocks nothing new

## Phase 6: Verification

- [ ] T028 Full gate green locally: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, coverage at or above 90%
- [ ] T029 Implementation pull request open (base `chore/sdd-onboarding`), CI green on the exact head
- [ ] T030 Live probe (PENDING, operator-run, needs a real web credential): completion through the gadget channel with both credentials, mark-seen call succeeding through the web channel, completion through the web channel with the web credential only, cancel on disconnect with a web credential; record the outcome in the pull request
