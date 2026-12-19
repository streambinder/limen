# Feature Specification: Web Cookie with Auto-Refresh and Token Derivation

**Feature Branch**: `feat/004-web-cookie-refresh`

**Created**: 2026-12-19

**Status**: Ratified

**Ratification**: Ratified by the repository owner on
2026-12-19, with two amendments. First, `SHIM_WEB_TOKEN` is
removed in this cycle, not deprecated into a follow-up.
Second, `SHIM_VM_ID` is never required: the derivation
resolves the VM ID from the cookie, and the variable stays
only as an optional override for a hypothetical multi-VM or
multi-Muse user. The ratified forks: the environment format
is the `Cookie` header form, a dead cookie alerts through the
log only, and the refresh cadence is a fixed 12 hours.

**Input**: User description: "Set up a web cookie environment
variable on Limen, and adapt the code for auto-refresh and web
token derivation. Then deprecate the web token environment
variable."

## Hypothesis Challenge

The feature rests on one hypothesis: the shim can own the web
credential end-to-end. The operator seeds one session cookie
through the environment. The shim derives the web token from
the cookie, renews the cookie before it expires, and derives a
fresh token on a fixed cadence. No operator action recurs. The
static token variable `SHIM_WEB_TOKEN` then has no reason to
exist.

Evidence, measured against the live service on 2026-12-17 to
2026-12-19:

- The derivation chain works. `POST /api/auth/check` with the
  session cookie and browser headers answers 200 and returns
  an access token. `GET /api/session` with the cookie and the
  access token answers 200 and returns the VM ID.
  `POST /api/hatch/token` with the cookie, the access token,
  and the VM ID answers 200 and returns the web token (the
  hatch token, 926 characters, opaque). The empty body on
  `auth/check` and the browser headers are mandatory: without
  them the edge answers 403.
- The derived web token lives between about 22 hours 45
  minutes and 23 hours 45 minutes. No refresh exists for the
  token itself. A re-mint every 12 hours keeps a valid token
  with margin.
- The cookie renews itself. `auth/check` rotates the session
  cookie with `Max-Age=2592000` (30 days). A call before the
  expiry extends the expiry by 30 days from the call. A call
  every 12 hours keeps the session alive without operator
  action. Browser use alone does not extend the expiry: the
  extension comes from the `auth/check` rotation.
- Rotation is not per call. A call about 12 hours after the
  previous one rotates. An immediate second call answers 200
  with no rotation. The response sets two cookies with the
  session name: a deletion cookie (`Max-Age=0`, no `Domain`)
  and the new cookie (`Max-Age=2592000`, `Domain` set). A
  correct jar keys cookies by name, domain, and path, so the
  deletion does not erase the new value.
- The session cookie alone suffices. The full chain answers
  200 with only the session cookie in the `Cookie` header. No
  other cookie is required today.
- The shim HTTP stack passes the edge. A test binary built on
  the exact shim stack (hyper, hyper-rustls with the ring
  provider, HTTP/1.1, native roots) ran the full chain on
  2026-12-19: `auth/check` 200, `session` 200,
  `hatch/token` 200. The browser headers carry the request.
  No TLS impersonation and no sidecar process are necessary.
  The earlier impersonation requirement applied to the
  websocket handshake of a measurement probe, not to these
  HTTPS calls.
- The static token path is unwired in the reference
  deployment. The deployment role sets no `SHIM_WEB_TOKEN`
  and no `SHIM_VM_ID`. Removal therefore touches code and
  docs only; no live deployment loses its credential.

Alternatives considered:

- Keep the static token (status quo). The token dies in about
  23 hours and the operator re-provisions it by hand. The web
  channel cannot stay up. The goal fails.
- A sidecar process with TLS impersonation owns the cookie
  and writes a fresh token where the shim reads it. The
  measurement shows the shim stack passes without
  impersonation. The sidecar adds a second deployable, a
  second credential owner, and a file contract. The cost has
  no benefit. Rejected by evidence.
- The shim derives the token but the operator renews the
  cookie by hand every 30 days. The rotation evidence shows
  the renewal is automatic. Manual renewal keeps a recurring
  operator task for no gain. Rejected by evidence.
- The shim owns the cookie, the refresh, and the derivation
  (proposed). One credential owner, no new process, no
  recurring operator action. The static token variable is
  removed in this cycle, by ratification amendment.

Outcome: specify the feature as proposed. The problem exists,
the assumed cause holds, and the simpler alternatives fail or
cost more.

## User Scenarios & Testing _(mandatory)_

### User Story 1 - The operator seeds a cookie, the web channel stays up (Priority: P1)

The operator sets `SHIM_WEB_COOKIE` once. The shim derives
the web token at startup, serves web operations, renews the
cookie, and re-derives the token every 12 hours. Weeks pass
with no operator action and the web channel keeps working.

**Why this priority**: This is the feature. A web credential
that expires in a day is not a credential a deployment can
hold.

**Independent Test**: With only `SHIM_WEB_COOKIE` set, a
web-only operation succeeds after startup. A forced refresh
cycle succeeds and persists the rotated cookie. The test
suite proves both against a fake upstream.

**Acceptance Scenarios**:

1. **Given** `SHIM_WEB_COOKIE` set and no state file, **When**
   the shim starts, **Then** it derives a web token and a
   web-only operation succeeds.
2. **Given** a derived token, **When** 12 hours pass,
   **Then** the shim calls `auth/check`, persists any rotated
   cookie, and derives a fresh token.
3. **Given** a rotated cookie in the state file, **When** the
   shim restarts, **Then** it uses the persisted cookie, not
   the environment seed.
4. **Given** a web operation answers 401, **When** the shim
   sees the denial, **Then** it re-derives the token once and
   retries the operation once.

---

### User Story 2 - The cookie dies, only the web channel degrades (Priority: P1)

The cookie expires or the service invalidates it.
`auth/check` answers 401 or 403. The shim logs the failure
with the status only, keeps serving chat through the gadget
channel, and retries the refresh with backoff. The operator
re-seeds the cookie through the environment and restarts.

**Why this priority**: A dead web credential must never take
chat down. Degradation stays inside the web channel, as the
constitution requires.

**Independent Test**: With a cookie the fake upstream
rejects, chat still succeeds, the log carries the status and
no credential value, and the refresh retries with backoff.

**Acceptance Scenarios**:

1. **Given** a rejected cookie, **When** the refresh runs,
   **Then** the web channel degrades and chat turns keep
   working through the gadget channel.
2. **Given** a transient network failure, **When** the
   refresh runs, **Then** the shim retries with backoff and
   keeps the last derived token until it expires.
3. **Given** a re-seeded environment cookie, **When** the
   shim restarts, **Then** the new seed replaces the dead
   state and derivation succeeds again.

---

### User Story 3 - The static token is removed (Priority: P2)

`SHIM_WEB_TOKEN` is removed in this cycle: configuration,
code, and docs. The cookie is the only web credential. With
no cookie configured, the web channel stays down and chat
behavior is unchanged. `SHIM_VM_ID` stays only as an
optional override; the derivation resolves the VM ID from
`GET /api/session`, so no deployment needs to set it.

**Why this priority**: Two credential paths mean two
behaviors to test and document. The static token dies in
about 23 hours; keeping it invites a deployment that breaks
daily. The reference deployment never wired it, so removal
breaks nothing live.

**Independent Test**: The configuration surface carries no
`SHIM_WEB_TOKEN`. With only `SHIM_WEB_COOKIE` set and no
`SHIM_VM_ID`, derivation resolves the VM ID and a web
operation succeeds. With `SHIM_VM_ID` set, the override wins
over the derived ID.

**Acceptance Scenarios**:

1. **Given** `SHIM_WEB_TOKEN` set in the environment, **When**
   the shim starts, **Then** the variable has no effect: the
   web channel follows the cookie configuration only.
2. **Given** a cookie and no `SHIM_VM_ID`, **When** the shim
   derives the credential, **Then** the VM ID comes from
   `GET /api/session`.
3. **Given** a cookie and `SHIM_VM_ID` set, **When** the shim
   derives the credential, **Then** the override VM ID wins.
4. **Given** no cookie configured, **When** the shim starts,
   **Then** the web channel stays down and chat behavior is
   unchanged.

### Edge Cases

- What happens when the environment seed changes while a
  state file exists? The shim compares a hash of the seed
  with the hash stored beside the state. A different seed
  means the operator re-seeded: the state resets to the new
  seed. The same seed means the persisted cookie wins.
- What happens when the state file is corrupt or unreadable?
  The shim falls back to the environment seed and logs the
  fallback. A corrupt state never blocks startup.
- What happens when two refreshers own the same cookie? They
  can rotate against each other: each rotation may invalidate
  the value the other holds. Exactly one process owns a
  cookie. The deployment retires any external probe when the
  shim takes ownership.
- What happens when `auth/check` answers 200 with no
  rotation? The cookie stays as stored. The token derivation
  proceeds. No state write is necessary.
- What happens when the response sets a deletion cookie and
  a new cookie with the same name? The jar keys by name,
  domain, and path. The deletion removes the host-only
  variant. The new value persists.
- What happens when the derived token expires mid-operation?
  The operation answers 401. The shim re-derives once and
  retries once. A second denial degrades the operation.
- What happens to `SHIM_VM_ID`? It stays as an optional
  override for a hypothetical multi-VM or multi-Muse user.
  It is never required: the derivation resolves the VM ID
  from `GET /api/session`. The `fetch_vms` resolution of the
  static-token path is removed with the token.
- What happens when the cookie is present but malformed? The
  shim logs a configuration error without the value, the web
  channel stays down, and chat keeps working.

## Requirements _(mandatory)_

### Functional Requirements

- **FR-001**: The shim MUST accept a web session cookie
  through `SHIM_WEB_COOKIE`, in `Cookie` header form
  (`name=value; name=value`). An empty value means absent.
  The value MUST never appear in logs, docs, or fixtures.
- **FR-002**: With a cookie configured, the shim MUST derive
  the web token at startup: `auth/check`, then
  `GET /api/session` for the VM ID, then `POST /api/hatch/token`.
  Every call MUST carry the browser headers the edge
  requires.
- **FR-003**: The shim MUST refresh every 12 hours: one
  `auth/check` call, persistence of any rotated cookie, and
  a fresh token derivation.
- **FR-004**: The rotated cookie MUST persist in the state
  directory, mode 600, with an atomic write. A restart MUST
  prefer the persisted cookie over the environment seed when
  the seed is unchanged.
- **FR-005**: A changed environment seed MUST reset the
  persisted state. The comparison MUST use a hash; the seed
  value MUST NOT be stored twice.
- **FR-006**: The cookie jar MUST key cookies by name,
  domain, and path, and MUST honor `Max-Age=0` deletions for
  the exact variant they name.
- **FR-007**: Web operations MUST read the current derived
  token at call time. A token swap MUST NOT require a
  restart and MUST NOT drop in-flight operations.
- **FR-008**: A 401 on a web operation MUST trigger one
  re-derivation and one retry. A second denial MUST degrade
  the operation without breaking chat.
- **FR-009**: Refresh failures MUST retry with backoff. A
  rejected cookie (401 or 403 on `auth/check`) MUST degrade
  only the web channel. Chat MUST keep working.
- **FR-010**: Logs MUST carry at most the operation, the
  channel, and the status. Logs MUST NOT carry cookie,
  token, or VM ID values.
- **FR-011**: `SHIM_WEB_TOKEN` MUST be removed in this
  cycle: configuration, code, and docs. The cookie MUST be
  the only web credential.
- **FR-012**: With no cookie configured, behavior MUST match
  today: the web channel stays down, chat is unchanged.
- **FR-015**: `SHIM_VM_ID` MUST stay optional. The derivation
  MUST resolve the VM ID from `GET /api/session`; a set
  `SHIM_VM_ID` MUST win as an override.
- **FR-013**: The OpenAI-compatible surface MUST NOT change:
  `POST /v1/chat/completions`, `GET /v1/models`, and
  `GET /healthz` keep their shapes.
- **FR-014**: The refresh cadence MUST be configurable only
  if evidence demands it. The default is 12 hours, half the
  measured token lifetime, far inside the 30-day cookie
  renewal window.

### Key Entities

- **Web cookie**: The operator-seeded session cookie. The
  long-lived web credential. It renews itself through
  `auth/check` rotation.
- **Derived web token**: The hatch token the shim mints from
  the cookie. It lives about 23 hours. It replaces the
  static token the operator used to provision by hand.
- **Cookie state**: The persisted jar in the state directory,
  with the seed hash. It survives restarts and container
  replacement on the state volume.
- **Refresh loop**: The background task that renews the
  cookie and re-derives the token every 12 hours, with
  backoff on failure.
- **Token cell**: The shared holder web operations read at
  call time, so a refresh swaps the token without a restart.

## Success Criteria _(mandatory)_

### Measurable Outcomes

- **SC-001**: With only `SHIM_WEB_COOKIE` set, a web-only
  operation succeeds after startup, and again after a forced
  refresh cycle. The automated test suite proves both
  against a fake upstream.
- **SC-002**: A rotated cookie persists across a restart and
  the next derivation uses it. The test suite proves the
  persistence and the seed-change reset.
- **SC-003**: With a rejected cookie, chat succeeds and the
  web channel degrades with a status-only log line.
- **SC-004**: No `SHIM_WEB_TOKEN` remains in configuration,
  code, or docs. With a cookie and no `SHIM_VM_ID`, the
  derived VM ID serves the tunnel; with the override set,
  the override wins. The test suite proves both.
- **SC-005**: Live verification: the reference deployment
  derives a token from the seeded cookie, a web operation
  succeeds, and the first scheduled refresh rotates or
  confirms the cookie. The external probe retires at that
  point, so one owner holds the cookie.
- **SC-006**: The change ships with the coverage gate green,
  and the new refresh paths have tests.

## Assumptions

- The derivation endpoints and header requirements stay as
  measured on 2026-12-19. A service change that breaks them
  degrades the web channel; it does not break chat.
- The operator seeds the cookie once, from a browser session
  export filtered to the service hosts. Provisioning the
  seed into the deployment (vault, environment) stays outside
  this repository.
- Exactly one process owns a cookie at a time. The
  deployment sequence retires any other refresher when the
  shim takes ownership.
- `SHIM_WEB_TOKEN` removal is part of this cycle, by
  ratification amendment. No live deployment wires the
  variable, so removal breaks nothing live.
- The state directory is writable by the shim and persists
  on the deployment volume, as the gadget state does today.
