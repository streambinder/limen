# Support gadget and web credentials, with per-operation routing

## Status

Accepted on 2026-12-07.

## Context and Problem Statement

The shim takes one credential only: the gadget credential that
pairing creates. The constitution (v1.0.0) forbids web
credentials. The gadget credential reaches four chat routes
only: history, stream, subscribe, and stream events. A scope
probe run on 2026-11-22 with the device credential confirms the
limit: `chat.mark_seen`, `chat.cancel`, `chat.search`,
`chat.unread_count`, `chat.delete_turn`, `chat.poke`, and every
`session.*` route answer 403, "route not allowed for this
credential's scopes". The token that the pairing derives for the
web channel keeps the same narrow scope: the probe used that
derived token and got the same 403 answers. So the derived token
does not unlock web capabilities.

The owner wants the shim to accept a gadget credential, a web
credential, or both, and to route each operation to the
credential that applies best to that operation. Chat turns stay
on the gadget channel, which owns the wait path and the
subscription. Operations outside the gadget scope use the web
credential when one is configured. A best-effort call that marks
a session seen after each turn is the first consumer: it returns
403 with the gadget credential and succeeds with a web
credential. The direction lifts the "No Web Credentials" ban
and un-parks the second transport, which the earlier research
had set aside for lack of a decisive capability.

## Considered Options

1. Gadget credential only (status quo). Chat works as today.
   Every web-only operation stays unreachable: mark seen,
   cancel, session list, session rename, session archive.
   The goal fails.
2. Web credential only. The shim serves chat through the web
   channel, which has no wait path: the channel polls
   `chat.history` instead of waiting on the service. The
   gadget pairing and its wait and subscription path go
   unused. Chat loses the delivery guarantee the wait path
   gives. The goal fails for chat.
3. Both credentials, fixed priority: prefer the web credential
   when present, fall back to the gadget credential. Chat
   would move to the web channel whenever a web credential
   exists, and lose the wait path for no gain. The priority
   ignores what each channel does best. The goal fails.
4. Both credentials, per-operation routing. Each operation
   names the credential that applies best to it. Chat turns
   use the gadget credential. Operations outside the gadget
   scope use the web credential when one is configured. A
   missing credential degrades only the operations that need
   it. Every other operation keeps working.

## Decision Outcome

Chosen option: option 4.

The shim accepts a gadget credential, a web credential, or
both, configured through the environment. The routing rule is
per operation: chat turns use the gadget channel when a gadget
credential is configured; operations outside the gadget scope
use the web channel when a web credential is configured. When
a credential is absent, only the operations that need it
degrade. The OpenAI-compatible surface does not change: clients
keep calling the same `/v1/chat/completions` and `/v1/models`.
Credential values never appear in code, docs, fixtures, or
logs. The routing decision appears in logs at most as
operation plus channel.

This decision supersedes the "No Web Credentials" constraint
of the constitution v1.0.0. The constitution amendment to
v2.0.0 records the replacement. The first feature under this
decision is `specs/002-dual-credentials`.

Justification: options 1 and 2 each leave one side of the
surface unreachable. Option 3 routes by a fixed order instead
of by fitness, and moves chat onto the weaker channel whenever
a web credential exists. Option 4 is the only one that reaches
every operation and keeps chat on the channel that serves it
best.

## Consequences

- Positive: every operation the gateway offers becomes
  reachable when its credential is configured, and chat keeps
  the wait path and the subscription.
- Positive: existing deployments keep working unchanged: a
  gadget-only configuration behaves exactly as today.
- Positive: the best-effort mark-seen call becomes effective
  for operators who configure a web credential.
- Negative: the shim gains a second transport and a routing
  rule that every operator must understand. A web credential
  is broader than a gadget credential, so its handling needs
  the same care as any user credential.
- Negative: the web channel has no wait path, so a
  web-only deployment serves chat by polling, with weaker
  delivery guarantees.
- Neutral: the reverse proxy keeps its key gate unchanged.
  The shim API keys guard the shim, as today, and stay
  separate from the downstream credentials.
