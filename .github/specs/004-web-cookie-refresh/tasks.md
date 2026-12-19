# Tasks: Web Cookie with Auto-Refresh and Token Derivation

**Feature Branch**: `feat/004-web-cookie-refresh`

**Created**: 2026-12-19

**Status**: Ratified 2026-12-19 with the two amendments:
`SHIM_WEB_TOKEN` removed in this cycle, `SHIM_VM_ID`
optional override only.

## Phase 1: Specification artifacts

- [x] T001 Amend the specification with the ratification
      amendments: token removal in this cycle, VM ID
      derivation primary with optional override
- [x] T002 Amend decision record 0005 to accepted, with the
      same amendments
- [x] T003 Write the plan and this task list

## Phase 2: Configuration surface

- [x] T004 Replace `web_token` with `web_cookie` in
      `config.rs`; add the derivation base and the state
      directory; keep `vm_id` as the optional override
- [x] T005 Update `docs/configuration.md` and
      `docs/authentication.md`; remove every
      `SHIM_WEB_TOKEN` mention

## Phase 3: The web credential module

- [x] T006 Cookie jar keyed by name, domain, and path,
      with `Max-Age=0` deletion of the exact variant
- [x] T007 State persistence: seed hash, mode 600, atomic
      write, seed-change reset, corrupt-state fallback
- [x] T008 Derivation chain with browser headers:
      `auth/check`, `GET /api/session`, `POST /api/hatch/token`
- [x] T009 Refresh loop: startup derivation, 12-hour
      cadence, backoff on failure, web-only degradation

## Phase 4: Token cell consumers

- [x] T010 `WebClient` reads the token at call time; a 401
      re-derives once and retries once
- [x] T011 `NoiseClient` reads token and VM ID at connect
      time; remove the `fetch_vms` resolution
- [x] T012 The shim builds the credential once, spawns the
      refresh loop, and gates web operations on the cookie

## Phase 5: Verification

- [x] T013 Unit tests beside the code against a fake
      upstream; fake credential values only
- [x] T014 `cargo fmt`, clippy with warnings denied, full
      test suite, coverage gate
- [ ] T015 Squash the cycle into one signed commit; branch
      CI green on the exact head; open the pull request
- [ ] T016 Live verification after merge and deployment,
      then retire any external probe the same day
