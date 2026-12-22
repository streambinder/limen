# 0009. Correlated sessions behind Responses IDs

**Status**: Accepted. Ratified by the owner with
spec 013 on 2026-12-22.

## Context

Volatile models start one backend session per request.
Under parallel load on 2026-12-21, session start was
the residual foreground failure: 19 gateway 502
answers in 12 seconds, about 0.9% of starts in the
measured window, after the background lifecycle queue
removed rename, archive, and delete failures. Session
start is a duplicating operation, so retry covers only
proven pre-send failures; a patient retry trades
client failures for duplicate sessions.

The constitution Pull Only constraint states the shim
holds no conversation state. Chat completions honors
it by forwarding the new tail each turn, or the full
history into a fresh volatile session.

## Decision

The shim serves the OpenAI Responses and Conversations
surfaces. A shim-issued conversation or response ID
maps to one live backend session through an in-memory
routing map. The map holds IDs, the bound model, a
hash of the owning token, metadata, and timestamps.
It holds no transcript; the backend session holds the
content, and each turn forwards only the new input.

The Pull Only constraint narrows from no conversation
state to no conversation content state, with the
routing map as the one bounded exception: per-token
cap, idle TTL, explicit delete, and closure through
the existing background queue and orphan sweep.

## Consequences

- A multi-turn client pays session creation once per
  conversation. The foreground start failure surface
  shrinks by the turns-per-conversation factor.
- A shim restart drops the map. Issued IDs answer a
  named 404; leftover sessions close through the
  orphan sweep by title prefix.
- Correlated sessions are visible backend sessions
  until delete or expiry. Cap and TTL bound the
  count; the purge strategy of the model applies at
  close.
- Clients gain a standard surface; no shim-specific
  protocol is invented.
