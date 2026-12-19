# Route operations through a generic client over web and gadget adapters

## Status

Accepted on 2026-12-19. The repository owner ratified it
with specification `007-generic-client`.

## Context and Problem Statement

Decision 0003 gives the shim two credentials and routes
each operation to the credential that applies best. The
constitution constraint "Dual Credentials" fixes one
routing fact in text: "Chat turns use the gadget
credential: the gadget channel owns the wait path and the
subscription."

Evidence from 2026-12-19 breaks that fact. An endpoint
census (457 gateway routes graded by evidence, third-party
clients read in source) and three live probes on the
reference deployment prove:

- A per-session `chat.subscribe` under the web credential
  delivers live deltas for a side chat, including for a
  gadget-initiated turn. The gadget subscription delivers
  deltas only for the main session. The subscription half
  of the constitution sentence is now wrong for side
  chats.
- `chat.cancel`, `sessions.list`, and `chat.history` all
  answer over the Noise tunnel under the web credential,
  with the shapes the census recorded. The web credential
  is the stronger one for most operations; the gadget
  credential keeps the proven send path, the wait path,
  widget distillation, image input, and device identity.
- Routing decided at each call site does not scale to the
  operation set the census proves. Degradation rules live
  nowhere, and the hand-maintained documentation routing
  table has already drifted false once (cycle 006).

The owner direction of 2026-12-19 names the shape: one
generic client above a web adapter and a gadget adapter.
The adapter name is "web", not the token name. The client
exposes the union of both adapters' operations. Each
operation tries its adapters in order of power for that
operation, degrades gracefully to the weaker adapter, and
fails only when every configured adapter fails. Adapter
failures are logged.

## Considered Options

1. Keep call-site routing. Add streaming, session list,
   and history wiring as three more hand-routed paths.
2. A generic client with an operation registry. Each
   operation declares ordered adapter candidates and a
   degradation. The HTTP layer calls operations, never
   adapters.
3. A web-only client. Drop the gadget adapter and serve
   every operation through the web credential.

## Decision Outcome

Chosen option: option 2, ratified 2026-12-19 with
specification `007-generic-client`.

The shim holds one generic client. Two adapters sit under
it: the web adapter (cookie derivation, Noise tunnel) and
the gadget adapter (local socket to the SDK service). The
operation registry declares, per operation, the ordered
candidates and the capability each provides. The client
tries candidates in order, skips unconfigured adapters,
logs every failure with operation, adapter, and cause, and
fails only when no configured candidate succeeds. No
fallback happens after response bytes reach the client.

The constitution constraint "Dual Credentials" is amended
with this decision. The sentence "Chat turns use the gadget
credential: the gadget channel owns the wait path and the
subscription" is replaced by: "Operations route through a
generic client over a web adapter and a gadget adapter.
Each operation declares its adapters in order of power for
that operation. The client degrades to the weaker adapter
and fails only when every configured adapter fails." The
rest of the constraint stands: either credential alone
keeps its operations working, and an absent credential
degrades only the operations that need it.

Justification: option 1 repeats the cycle 006 failure
mode at larger scale: routing facts scattered across call
sites, degradation rules unwritten, documentation drifting
from code. Option 3 discards proven behavior (wait path,
widget distillation, image input, device identity) and
the least-privilege gadget credential for no capability
gain; the census shows the union is strictly stronger
than either half. Option 2 states each routing fact once,
makes degradation a declared property, and gives later
cycles (media, speech, session management) a registry to
extend instead of new call-site logic.

## Consequences

- Positive: side-chat streaming and a working web-only
  deployment land on one mechanism.
  A broken web credential degrades instead of breaking.
  The documentation routing table checks against the
  registry.
- Positive: the gadget adapter absorbs the upstream
  Gadget API when it merges, behind unchanged operation
  shapes.
- Negative: the client is a new abstraction layer in a
  codebase that values minimal owned surface. The registry
  must stay a table, not a framework: no dynamic dispatch
  machinery beyond ordered candidates.
- Negative: two live paths per operation double the
  verification surface. Each operation needs a degraded
  test, not only a happy-path test.
- Neutral: decision 0003 stands. This decision refines
  how its routing is implemented and amends one
  constitution sentence that evidence refuted.
