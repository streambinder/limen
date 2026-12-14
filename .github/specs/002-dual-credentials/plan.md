# Implementation Plan: Dual Credentials with Per-Operation Routing

**Feature Branch**: `chore/sdd-onboarding`

**Created**: 2026-12-07

**Status**: Draft

## Routing rule

Each operation names the credential that applies best to it.
The table is the whole rule. The phases below implement it.

| Operation            | Gadget only                     | Web only                                              | Both                           |
| -------------------- | ------------------------------- | ----------------------------------------------------- | ------------------------------ |
| Chat turn            | Gadget socket (wait, subscribe) | Web Noise `chat.stream`, reply by `chat.history` poll | Gadget socket                  |
| Mark seen            | Gadget socket op (403, ignored) | Web `POST /api/chat/{id}/seen`                        | Web `POST /api/chat/{id}/seen` |
| Cancel on disconnect | Stop wait, drop subscription    | Web Noise `POST /chat/cancel`                         | Web Noise `POST /chat/cancel`  |
| Session list         | Unavailable                     | Web `GET /api/session/list`                           | Web `GET /api/session/list`    |
| Image turn           | Gadget socket (with image)      | Web Noise `chat.stream` (image items)                 | Gadget socket                  |

The OpenAI-compatible surface does not change. `GET /v1/models`
keeps the same entries in every configuration. The session list
method exists in the web client, but this cycle does not wire it
into the models endpoint.

## Environment names

The specification defers the exact environment names to this
plan. The plan names two variables.

- `SHIM_WEB_TOKEN`: the web credential (hatch token). The value
  comes from `POST https://muse.ai/api/hatch/token` with the web
  session cookies. Provisioning stays outside this repository.
  The variable is optional. An empty value means no web
  credential.
- `SHIM_WEB_API_BASE`: the plain-HTTPS gateway base. Default
  `https://api.muse.ai`. The variable is optional. It exists so
  tests and a future base change do not need a code change.

The gadget credential keeps its current name,
`MUSEGADGET_SDK_TOKEN`. The shim never reads it. The service
holds it. The shim detects a gadget credential by the socket:
the startup discovery (`muse_name`) succeeds.

## Phase 0: Configuration in `crates/shim/src/config.rs`

- Add `web_token: Option<String>` to `Config`. Read it from
  `SHIM_WEB_TOKEN`. Trim the value. Treat an empty value as
  absent. Never log the value.
- Add `web_api_base: String` to `Config`. Read it from
  `SHIM_WEB_API_BASE`. Default `https://api.muse.ai`. Trim a
  trailing slash.
- Change the startup rule. The shim refuses to start when the
  gadget discovery fails AND no web token is configured. A web
  token alone lets the shim start. This keeps the current
  refusal (no gadget, no web token) and opens the web-only
  configuration.
- Add unit tests: web token present, web token absent, web
  token empty, web base default, web base override, web base
  trailing slash.

## Phase 1: Plain-HTTPS web client in `crates/shim/src/web.rs`

The web channel has two tiers. This phase builds tier 1:
plain HTTPS. Tier 2 (Noise tunnel) is Phase 3.

- Add a new module `crates/shim/src/web.rs` with a `WebClient`
  struct. It holds a hyper client, the base URL, and the web
  token. The shim has no outbound HTTP client today: hyper is
  a dependency with server features only. Add the hyper client
  feature and `hyper-rustls` (rustls native roots) as the TLS
  connector. Confirm the container image carries CA
  certificates; if it does not, add them in the Dockerfile.
- Add a generic `call(method, path, body)` helper. It sends
  `Authorization: Bearer <token>`. It returns the status and
  the parsed JSON body. It never logs the token, the request
  body, or the response body.
- Add `mark_seen(thread_id)`: `POST /api/chat/{thread_id}/seen`
  with body `{"thread_id": thread_id}`. A 403 or 401 means the
  credential lacks the scope. Treat it as a best-effort miss.
- Add `sessions_list()`: `GET /api/session/list`. Return the
  parsed list. A 403 or 401 means the credential lacks the
  scope. Treat it as a best-effort miss.
- Add `history(thread_id)`: `GET /chat/history`. This is the
  poll primitive for the web-only chat path in Phase 3. A 403
  or 401 means the credential lacks the scope.
- Every web-only operation is best-effort. A failure never
  fails the client response. The log carries at most the
  operation, the channel, and the status.
- Add unit tests with a local test HTTP server. Assert the
  method, the path, the `Authorization` header, and the body
  for each method. Assert that a 403 response is ignored and
  returns a miss, not an error. Assert that no log line
  carries the token.

## Phase 2: Route mark seen through the web channel

Phase 2 builds on limen#35 (the mark-seen helper and the
socket op). Implement Phase 2 after #35 merges to master,
and rebase the implementation branch onto the new master.

- Change the `mark_seen` helper in `crates/shim/src/http.rs`
  (limen#35). When a web token is configured, call
  `WebClient::mark_seen` instead of the gadget socket op.
  When no web token is configured, keep the gadget socket op
  exactly as #35 ships it.
- Keep the call fire-and-forget, after the turn completes, in
  non-main sessions only. Keep the existing call sites: the
  non-streaming tool and text branches, `stream_tools_once`,
  and `finish_stream`.
- Extend the existing mark-seen tests. Add a web-token
  variant: the fake web server records the call, and no
  `mark_seen` op reaches the fake gadget. Keep the
  gadget-only tests unchanged: the fake gadget records the
  op, and the main session is never marked.

## Phase 3: Noise tunnel in `crates/shim/src/web.rs` (tier 2)

This is the largest phase. It serves web-only chat (FR-007)
and turn cancel (FR-013). The chat routes are Noise-only in
`routes.json`: `chat.stream`, `chat.subscribe`, and
`chat.cancel` carry `noiseOnly: true`. Plain HTTPS cannot
carry them.

- Port the tunnel framing from the muse-cli gateway
  (`gateway.py`). The tunnel is
  `wss://hatch.metaaivm.com/v1/noise?vm_id=<vm_id>&auth_token=<hatch_token>`,
  Noise_XX_25519_AESGCM_SHA256, with protobuf ServiceFrame
  envelopes. Use `tokio-tungstenite` for the WebSocket,
  `snow` for Noise, and `prost` for protobuf. All three are
  established crates with wide adoption. Confirm the exact
  versions against the lockfile and CI.
- Resolve the `vm_id` first. Candidates: `fetch_vms` with the
  web credential, or the hatch-token response. The implementer
  proves the source with a probe before building the tunnel
  around it. Record the proven source in the code comment.
- Add `stream_turn(thread_id, text, image)` to the web
  client. It sends the turn through `chat.stream` over the
  tunnel, then collects the reply by polling `chat.history`
  until the turn completes, mirroring the muse-cli
  collection loop. The poll uses the Phase 1 `history` method.
- Add `cancel_turn(thread_id)` to the web client. It calls
  `POST /chat/cancel` over the tunnel. A 403 or 401 means the
  credential lacks the scope. Treat it as a best-effort miss.
- The web token is not refreshed by the shim. The operator
  re-provisions it when it expires. An expired token degrades
  the web channel: web-only operations fail, and chat falls
  back to the gadget channel when one is configured. A
  web-only deployment with an expired token answers
  completions with a clear error, not a hang.
- Add unit tests for the framing: encode and decode a frame
  round-trip, and replay a captured handshake frame from the
  Python gateway when one is available. Add a live probe (see
  Phase 6) for the tunnel against the real gateway.

## Phase 4: Cancel on disconnect in `crates/shim/src/http.rs`

- Wire the cancel into the client-abort path: the `abort`
  watch channel and the `was_aborted` branches in the
  streaming flow (limen#28). When the client disconnects
  mid-stream and a web token is configured, call
  `WebClient::cancel_turn` for the turn thread ID, then stop
  the wait and drop the subscription as today.
- When no web token is configured, keep the current behavior:
  stop the wait and drop the subscription, with no cancel.
- The cancel is best-effort and fire-and-forget. It never
  delays the disconnect handling.
- Add unit tests: disconnect during a gadget-channel stream
  with a web token calls the web cancel; disconnect without a
  web token calls no cancel; a cancel failure is ignored.

## Phase 5: Documentation in `docs/authentication.md`, `docs/capabilities.md`, and `docs/configuration.md`

- Document `SHIM_WEB_TOKEN` and `SHIM_WEB_API_BASE` in the
  configuration table, with the default base and the rule
  that the shim never logs a credential value.
- Document the web credential in `docs/authentication.md`:
  what it is (hatch token), what it reaches (session
  management routes and the chat routes), that provisioning
  stays outside the repository, and that the shim does not
  refresh it.
- Document the routing table in `docs/capabilities.md`, with
  the degradation rule: a missing credential degrades only
  the operations that need it.
- Document that the gadget credential keeps its scope, and
  that the derived web-channel token keeps the gadget scope
  and unlocks nothing new.

## Phase 6: Verification

- `cargo fmt --check`, `cargo clippy --all-targets -- -D
warnings`, `cargo test`, all green locally. The coverage gate
  stays green (90% minimum). New routing paths have tests.
- Run the live probe with a real web credential
  (operator-run, the operator configures `SHIM_WEB_TOKEN`):
  a completion through the gadget channel with both
  credentials, a mark-seen call that succeeds through the
  web channel, a completion through the web channel with the
  web credential only, and a cancel on disconnect with a web
  credential. Record the probe outcome in the pull request.
  The implementer cannot run this probe without a web
  credential; the operator provides it.
- Push the implementation branch and open the pull request.
  Merge only on CI green on the exact head.
- The merge deploys the new image through the `deploy` job.
  A deployment without `SHIM_WEB_TOKEN` behaves exactly as
  today, so the restart is safe.

## Out of scope

- Wiring `SHIM_WEB_TOKEN` into the deployment (Imperium role
  passing the variable into the container). The repository
  plan defines the variable; the deployment change is a
  separate Imperium change, after the repository change
  merges.
- Web token refresh. The shim does not refresh the token.
  Refresh needs a refresh credential or cookies, which this
  cycle does not define.
- The models endpoint. `GET /v1/models` keeps the same
  entries. The session list method exists for future use.
