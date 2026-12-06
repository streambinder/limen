# Scope API keys to sessions

## Status

Accepted on 2026-12-06.

## Context and Problem Statement

The shim checks an API key as a flat value: the check answers only
"known" or "unknown". Any valid key reaches any session, and
`GET /v1/models` enumerates every session to any valid key. The
owner hands a key to another person and needs the key to reach one
named session only. A convention that a key is used for one session
enforces nothing: a misconfigured client or a leaked key reaches
every session.

## Considered Options

1. A separate shim instance per person. It works, but it doubles
   the deployed surface (a second container, a second port, a
   second proxy entry, a second pairing) for one extra key, and it
   scales with the number of keys instead of with the number of
   sessions.
2. A second proxy entry with its own key to the same shim. It does
   not solve the problem: the shim still grants the key every
   session. It labels the key without enforcing anything.
3. Flat keys plus a convention that a key is used for one session
   only. It enforces nothing, so it fails the goal.
4. Per-token scoping in the shim. The scope is enforced where the
   session is resolved, so every way of naming a session (name,
   UUID, label, session source) passes the same check. The proxy
   keeps its key gate unchanged, and keys without a scope keep full
   access, so existing clients do not change.

## Decision Outcome

Chosen option: option 4.

A key MAY carry a scope: the set of sessions the key may use. The
scope is configured together with its key, where keys are
configured today. A key without a scope keeps full access. The
scope check applies to the resolved session, not to the spelling
of the request: `POST /v1/chat/completions` allows the turn only
when the resolved session is within the key scope, and
`GET /v1/models` lists only the model aliases plus the in-scope
session entries. The main chat sits outside every scope, so a
scoped key never reaches it. A scoped key creates no session: a
session address that resolves to no session in scope is denied. A
denied turn answers 403 with code `invalid_api_key`, the same shape
as a wrong key today, and logs no message contents. Key values
never appear in code, docs, fixtures, or logs.

## Consequences

- Positive: a key handed to another person reaches only its
  session, and the model list leaks no other session name.
- Positive: existing clients keep working unchanged, because a
  scope is opt-in per key.
- Negative: the key configuration gains a scope syntax that every
  operator must learn.
- Neutral: the reverse proxy keeps its key gate unchanged, so the
  deployment changes only where the key list lives.
