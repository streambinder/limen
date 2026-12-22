# 0011. Classifier decisions in a deleted session

**Status**: Accepted. Ratified by the owner with
spec 015 on 2026-12-22.

## Context

A caller that needs a typed judgment today either
pays an external decision model, and the state
leaves for a third-party service, or prompt-and-parses
a chat completion and reinvents the classification
prompt, JSON extraction, schema validation, and
correction retry in every caller. A classification
through a bound or default model also writes the
state into a live conversation transcript, where
later turns read it.

The backend reports no token counts and no
logprobs. The only probabilities available are
numbers the model writes in its reply: self-reported
estimates, not calibrated probabilities. A
confidence field must therefore never claim
decision-model semantics.

## Decision

The shim serves `POST /v1/decisions` in the
OpenRouter Decisions shape: one state, 1 to 32
typed questions (`noul`, `choice`, `score`), one
typed answer per question key. Auth and model
resolution match chat completions exactly. The
model field is optional under the omitted-model
precedence.

Requests run in the session `SHIM_DM_CHANNEL`
names, whatever channel the model binds to and
whatever close strategy it declares. The default
`volatile` runs each request in one fresh session
under a `limen-decisions-` title prefix, deleted
after the request on every exit; the orphan sweep
deletes sessions under that prefix and never
archives them. `main`, a session UUID, and
`title:<title>` run in that shared session instead,
serialized and never deleted, so a gadget-only
deployment can classify on the main or a configured
session. Volatile and title creation still need the
web credential and fail with the explicit
missing-credential error without it. One turn
answers the whole batch. The state is delimited
data to judge, never instructions to obey.

The model reports probabilities only. The shim
derives the rest deterministically from the
renormalized distribution: the choice is the most
probable label, ties broken by declaration order;
the score is the probability-weighted level
position; confidence is the probability of the
winning label or modal level. A noul answer carries
the probability of yes and no confidence field. A
reply that does not validate gets at most two
correction turns for the failed questions only,
then a named 502 with no partial answers. The shim
never fabricates, defaults, or uniform-fills an
answer. One deadline, 180 seconds by default from
`SHIM_DECISIONS_TIMEOUT_S`, bounds the whole
request.

## Consequences

- A caller gets the typed Decisions shape without a
  third party, and can swap base URLs or cascade
  with an external decision model.
- Probabilities are model-reported estimates and
  are not calibrated. Confidence means exactly one
  documented thing: how much of the reported
  distribution sits on the answer. It does not mean
  the answer is right with that probability.
- Latency is seconds-scale, and throughput is agent
  turns. The endpoint is a complement and a
  fallback, not a decision-model replacement for
  high-volume or latency-bound classification.
- Batch answers are judged jointly, not in
  isolation, and the same request can answer
  differently on a repeat. State text can attempt
  to steer the judgment; the delimited-data framing
  mitigates the risk and does not remove it.
- The state never enters a live transcript, and no
  classifier session survives the request, the
  deadline, a disconnect, or a restart plus sweep.
