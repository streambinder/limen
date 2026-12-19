# Own the web credential as a self-renewing cookie

## Status

Accepted on 2026-12-19. The repository owner ratified it
with specification `004-web-cookie-refresh`, with two
amendments: `SHIM_WEB_TOKEN` is removed in the same cycle,
and `SHIM_VM_ID` stays only as an optional override, never
a requirement.

## Context and Problem Statement

Decision 0003 gives the shim a web credential: a static hatch
token the operator provisions through `SHIM_WEB_TOKEN`. The
token lives about 23 hours and has no refresh. The operator
re-provisions it by hand or the web channel dies. The
reference deployment never wired the variable, so the web
channel stays down there.

Measurement on 2026-12-17 to 2026-12-19 shows a durable
path. A web session cookie derives a fresh token through
`auth/check`, `GET /api/session`, and `POST /api/hatch/token`.
`auth/check` rotates the cookie with a 30-day `Max-Age`, so a
call every 12 hours renews the session without operator
action. The shim HTTP stack (hyper, hyper-rustls, HTTP/1.1)
passes the service edge with browser headers: the full chain
answers 200. No TLS impersonation is necessary.

## Considered Options

1. Keep the static token. The operator re-provisions it
   about daily.
2. A sidecar process with TLS impersonation owns the cookie
   and writes a fresh token for the shim.
3. The shim derives the token from a cookie, and the
   operator renews the cookie by hand every 30 days.
4. The shim owns the cookie, the 12-hour refresh, and the
   token derivation. `SHIM_WEB_TOKEN` is removed in the
   same cycle.

## Decision Outcome

Chosen option: option 4, ratified 2026-12-19.

The operator seeds the cookie once through `SHIM_WEB_COOKIE`.
The shim persists the rotated cookie in the state directory,
refreshes every 12 hours, and derives the web token on the
same cadence. Web operations read the current token at call
time. A rejected cookie degrades only the web channel; chat
keeps working through the gadget channel. Credential values
never appear in code, docs, fixtures, or logs. Exactly one
process owns a cookie at a time.

Justification: option 1 keeps a daily manual task and a dead
web channel between provisions. Option 2 adds a second
deployable and a second credential owner for an impersonation
the measurement shows is unnecessary. Option 3 keeps a
monthly manual task the rotation evidence makes pointless.
Option 4 is the only one with no recurring operator action
and no new process.

## Consequences

- Positive: the web channel stays up without operator
  action. The seed is a one-time provisioning step.
- Positive: the token derivation also resolves the VM ID, so
  `SHIM_VM_ID` becomes a pure override.
- Positive: no new dependency. The refresh uses the HTTP
  stack the web channel already carries.
- Negative: the shim holds a broader, longer-lived
  credential. The state file needs mode 600 and the same
  handling as the gadget state.
- Negative: the derivation endpoints are not a public
  contract. A service change can break them; the failure
  mode is a degraded web channel, never broken chat.
- Negative: two refreshers on one cookie can rotate against
  each other. Deployment retires any external probe when the
  shim takes ownership.
