# Implementation Plan: Web Cookie with Auto-Refresh and Token Derivation

**Feature Branch**: `feat/004-web-cookie-refresh`

**Created**: 2026-12-19

**Status**: Ratified with the specification on 2026-12-19,
with the two amendments recorded there: `SHIM_WEB_TOKEN`
removed in this cycle, `SHIM_VM_ID` optional override only.

## Summary

The shim owns the web credential as a self-renewing cookie.
The operator seeds `SHIM_WEB_COOKIE` once. A new `webcred`
module holds the cookie jar, the persisted state, the token
cell, and the refresh loop. The derivation chain is
`POST /api/auth/check`, `GET /api/session`,
`POST /api/hatch/token`, with the browser headers the edge
requires, on the existing hyper and hyper-rustls stack. No
new dependency. `SHIM_WEB_TOKEN` and the `fetch_vms`
resolution are removed. Web operations read the derived
token at call time; a 401 triggers one re-derivation and one
retry. The deployment role change (environment wiring from
the vault) is a separate change in the deployment
repository.

## Phase 1: Configuration surface

- `config.rs`: replace `web_token` with `web_cookie`
  (`SHIM_WEB_COOKIE`, `Cookie` header form, empty means
  absent). Keep `vm_id` as the optional override. Add the
  derivation base (`SHIM_WEB_COOKIE_BASE`, default
  `https://muse.ai`) beside the existing
  `SHIM_WEB_API_BASE`, and the state directory
  (`MUSEGADGET_STATE_DIR`, default `/var/lib/musegadget`,
  the variable the entrypoint already uses).
- Docs: `docs/configuration.md` and
  `docs/authentication.md` describe the cookie, the
  refresh, and the override; no `SHIM_WEB_TOKEN` remains.

## Phase 2: The web credential module

- New `crates/shim/src/webcred.rs`:
  - Cookie jar keyed by name, domain, and path; `Max-Age=0`
    deletes the exact variant (FR-006).
  - State persistence in the state directory: seed hash plus
    jar, mode 600, atomic write through a temporary file
    and rename. A changed seed resets the state; a corrupt
    state falls back to the seed (FR-004, FR-005).
  - Derivation: `auth/check` with an empty body and browser
    headers, rotation applied to the jar and persisted,
    access token read from the response; `GET /api/session`
    resolves the VM ID unless the override is set;
    `POST /api/hatch/token` mints the web token. The result
    lands in the token cell.
  - Refresh loop: one derivation at startup, then every 12
    hours. Failures retry with backoff capped at one hour
    and degrade only the web channel (FR-003, FR-009).
  - Logs carry operation, channel, and status only
    (FR-010).

## Phase 3: Token cell consumers

- `web.rs`: `WebClient` holds the shared credential and
  reads the token at call time (FR-007). A 401 triggers one
  re-derivation and one retry (FR-008). A missing token is
  a best-effort miss, as a scope denial is today.
- `noise.rs`: `NoiseClient` reads token and VM ID at
  connect time. The `fetch_vms` resolution is removed; the
  VM ID is the override or the derived ID (FR-015).
- `http.rs`: the shim builds the credential once from the
  configuration and spawns the refresh loop. `mark_seen`
  and the abort cancel gate on the cookie, not on a static
  token.

## Phase 4: Verification

- Unit tests beside the code, fake upstream on a local
  port, fake credential values only: jar keying and
  deletion, seed reset, corrupt-state fallback, derivation
  chain and header shape, rotation persistence, 401
  re-derivation, override precedence, degraded chat.
- `cargo fmt`, `cargo clippy --all-targets -- -D warnings`,
  the full test suite, and the coverage gate.
- One signed commit for the cycle: specification, plan,
  tasks, decision record, implementation. Branch CI green
  on the exact head before the pull request opens.
- Live verification after merge and deployment: derivation
  from the seeded cookie, one web operation, the first
  scheduled refresh, then retirement of any external probe
  the same day (SC-005). Deployment sequencing lives with
  the deployment change.
