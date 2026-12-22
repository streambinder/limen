# Feature Specification: Classifier API

**Feature Branch**: `feat/classifier-api`

**Created**: 2026-12-22

**Status**: Ratified by the owner on 2026-12-22 with
the recommendations on Q-001 to Q-008.

**Input**: Owner idea, 2026-12-22. Add a classifier
endpoint in the decision-model style: typed questions
(`choice`, `noul`, with confidence) about one state,
answered by wrapping the language model behind the
shim. Auth and model resolution match chat completions
exactly.

## Hypothesis Challenge

The idea rests on one problem hypothesis and three
solution hypotheses. The published decision-model
contracts, the shim code at the base of this cycle,
and a production decision-model client known to the
owner test all four.

Problem hypothesis: a caller that needs a typed
judgment today either pays an external decision model
or prompt-and-parses a chat completion, and both
routes cost something the shim can remove.

- The external route is Jev, the TypeSafe decision
  model, served by the OpenRouter Decisions API at
  `POST /api/v1/decisions` and by TypeSafe directly at
  `POST /v1/systemone`. One request carries a `state`
  and a map of typed `questions`. Each answer returns
  under its question key, with probabilities. Jev does
  not generate text. Published price: 0.042 USD per
  million input tokens, output free. Published
  latency: about 0.1 to 0.5 seconds per request. The
  cost of one small request is about 0.00002 USD. The
  route needs an external account and key, and the
  state leaves for a third-party service.
- The chat route makes every caller reinvent the same
  machinery: a classification prompt, JSON extraction
  from prose, schema validation, and a correction
  retry. The shim already owns that machinery for tool
  calls, where a prompt-injected JSON protocol, slip
  repair, and up to two correction turns are proven
  live. A caller that classifies through a bound or
  default model also writes the state into a live
  conversation transcript, where later turns read it.
- Alternatives considered. Do nothing and document a
  prompt recipe over completions: the parse, validate,
  and retry logic still duplicates in every caller, and
  the transcript pollution stays. Keep the external
  decision model only: cheapest and fastest, but the
  state leaves and the key stays. Build the endpoint:
  one typed surface in the shim, no new external
  service, no per-call price, and the same request
  shape as the external route, so a caller can swap
  base URLs or cascade the two.

Solution hypothesis 1: the OpenRouter Decisions shape
is the standard to mirror, not a new protocol.

- OpenRouter now serves decisions as a multi-provider
  surface, not a Jev-only one. The request is
  `{model, state, questions}`. `state` is a string, an
  object, or an array. Each question has a `type`
  (`noul`, `choice`, `score`, `box`, `multi_choice`),
  `instructions`, and `criteria`: a label-to-description
  map for `choice`, an ordered level list for `score`,
  optional true/false descriptions for `noul`. The
  response is `{id, model, answers, usage}`, with one
  typed answer per question key. `noul` answers carry
  the probability of yes and no confidence field.
  `choice` and `score` answers carry a probability
  distribution and a confidence value.
- A production decision-model client confirms the
  shape in use: the three text types, at most 32
  questions per call with larger sets chunked by the
  caller, answer validation that requires the chosen
  option to be the most probable one within a near-tie
  tolerance, distributions that sum to 1 within 0.05,
  and a 0.5 threshold where code turns a `noul`
  probability into a fact. The same client uses all
  three types, `score` included. A `choice` and `noul`
  only surface is therefore not a drop-in replacement
  for it. Q-002 decides the type scope.
- Naming follows the shape. `/v1/decisions` mirrors
  the OpenRouter path under the shim `/v1` base, so a
  caller swaps the base URL and the model name.
  `/v1/classifications` names no living standard and
  describes the surface worse: a `noul` probability and
  a `score` position are judgments, not classes.
  `/v1/systemone` mirrors the TypeSafe SDK path, which
  one known client uses, but names one vendor product.
  Q-001 decides the path and any alias.

Solution hypothesis 2: one fresh volatile session and
one turn answer the whole batch.

- The images surfaces set the precedent. Generation
  and edits always run in a fresh volatile session,
  deleted after the request, whatever channel the
  model binds to. The bound session never sees the
  turn. A declared model prompt precedes the
  instruction. Without a web credential the request
  fails with the explicit missing-credential error and
  no turn is sent. Classification wants the same
  isolation, for a stronger reason: the state is data
  to judge, not conversation, and a bound transcript
  would bias later judgments and leak the state into
  later turns.
- One turn for all questions amortizes the two fixed
  costs: session creation, which is the residual
  foreground failure surface under parallel load, and
  the language model turn itself, which takes seconds
  where Jev takes a fraction of a second. The batch
  is the only latency and throughput lever this
  surface has. The cost is independence: Jev evaluates
  each question in isolation, while one language model
  turn answers jointly and can anchor later answers on
  earlier ones. One turn per question in one session
  contaminates more and costs more. One session per
  question multiplies the session-start failure
  surface. Q-005 ratifies the batch.
- The state is untrusted input. A state can carry text
  that instructs the model to answer a fixed label.
  Jev, a discriminative model, has no instruction
  channel to hijack. A language model does. Delimiting
  the state as data and instructing the model to judge
  it, never obey it, mitigates the risk. It does not
  remove it. The documentation states this plainly.

Solution hypothesis 3: probabilities come from the
model, and every other field is derived by the shim,
because nothing here is calibrated.

- The backend reports no token counts and no logprobs.
  The shim has no measured distribution to read. The
  only probabilities available are numbers the model
  writes in its reply: self-reported estimates, shaped
  by the prompt, with a known pull toward round and
  peaked values. Jev is trained for calibrated
  probabilities, and even there the published
  confidence is not a calibrated probability. A shim
  confidence field must therefore never claim Jev
  semantics.
- The honest construction asks the model for one
  thing per question: a probability distribution for
  `choice` and `score`, one probability for `noul`.
  The shim derives the rest deterministically: the
  choice is the most probable label, the score is the
  probability-weighted level position, and confidence
  is the probability of the winning label or level.
  Derived fields cannot contradict the distribution,
  which removes the near-tie validation a
  model-reported choice needs. Confidence then means
  exactly one documented thing: how much of the
  reported distribution sits on the answer. It does
  not mean the answer is right with that probability.
  Callers set thresholds from their own labeled data,
  as they must with any classifier. Q-003 decides the
  confidence derivation.
- Latency and cost stay asymmetric, and the spec
  names the asymmetry instead of hiding it. Jev
  answers in about 0.1 to 0.5 seconds at about
  0.00002 USD for a small request. This endpoint
  answers in seconds, at zero marginal price, and
  consumes one agent turn plus one session lifecycle
  per request. Throughput is agent turns, not a
  decision-model rate limit. The endpoint is a
  complement and a fallback, and a route for states
  that must not leave for a third party or that need
  language-model judgment. It is not a Jev
  replacement for high-volume or latency-bound
  classification. A caller that needs Jev speed or
  calibration keeps Jev, and can cascade: Jev first,
  this endpoint on low confidence, or the reverse.

Verdict: build, narrow. One endpoint, the Decisions
shape, the text question types, one volatile turn per
request, derived fields, and documentation that states
the calibration, latency, and injection limits in the
same breath as the feature. Abandon the framing that
this replaces a decision model. The value is the typed
shape without a third party, not speed and not
calibration.

Research sources, read 2026-12-22:

- OpenRouter Decisions API guide:
  [reference](https://openrouter.ai/docs/guides/features/decisions.md)
- OpenRouter Decisions schema reference:
  [reference](https://openrouter.ai/docs/guides/features/decisions-schema.md)
- OpenRouter Jev model page, price and latency:
  [reference](https://openrouter.ai/typesafe/jev-1.13)

## User Scenarios & Testing

### User Story 1 - Typed judgment without a third party (Priority: P1)

A client posts a `state` and one `choice` question to
`/v1/decisions`, with a shim model name, and receives
the chosen label, a probability per label, and a
confidence value. The state reaches no external
decision provider and no live conversation.

**Why this priority**: the typed shape with local
execution is the point of the cycle.

**Independent Test**: one scripted reply against a fake
gateway shows one session start, one turn, one
background delete, and an answer whose choice is the
most probable label of the scripted distribution.

### User Story 2 - Batch questions in one turn (Priority: P1)

A client posts 20 questions of mixed types about one
state. One session and one turn answer all 20. Each
answer returns under its own question key.

**Why this priority**: the batch is the only lever
against turn latency and session-start cost.

**Independent Test**: a 20-question request against a
fake gateway shows one session start and one turn
send, and 20 answers keyed as asked.

### User Story 3 - Yes/no probability for a code threshold (Priority: P1)

A client posts a `noul` question and receives one
probability of yes, with no confidence field. The
client thresholds it in code, for example at 0.5, or
escalates near 0.5.

**Why this priority**: gating and routing callers
threshold a probability; they do not want prose.

**Independent Test**: a scripted probability returns
unchanged, in range, under the question key.

### User Story 4 - Invalid model output fails named (Priority: P2)

The model reply is prose, or JSON with a missing
question, an undeclared label, or a distribution that
does not sum to 1. The shim sends correction turns
that name the defect. When correction fails, the
client receives a named 502 and no partial answers.

**Why this priority**: a classifier that fabricates or
defaults an answer is worse than one that fails.

**Independent Test**: scripted invalid replies show at
most two correction turns, then the named error, and
the session still deletes.

### User Story 5 - Scoped key, bound session untouched (Priority: P2)

A key scoped to one declared model classifies with
that model, with the model field omitted. A session,
title, or default model serves the same way. No bound
or main session receives a turn.

**Why this priority**: auth and model resolution match
every other surface, and isolation is a safety
property, not a preference.

**Independent Test**: scoped and omitted-model requests
succeed against a fake gateway; the turn lands only in
the fresh volatile session.

### Edge Cases

- A question type outside the supported set, such as
  `box` or `multi_choice`: named 400 naming the type,
  never a silent drop or a coerced question.
- A distribution that sums to 1 within 0.05 is
  renormalized to sum to exactly 1. A distribution
  outside the tolerance is a defect for the correction
  turn, never silently rescaled into shape.
- Two labels tie for the highest probability: the
  label declared first in `criteria` wins. The answer
  is deterministic for a given distribution.
- The model adds its own `choice` or `confidence`
  field: the shim ignores it. Derived fields are
  authoritative, so a contradiction cannot reach the
  client.
- The model refuses or answers prose through both
  correction turns: named 502, all-or-nothing, no
  uniform distribution and no default label.
- The state contains instructions to the model: the
  prompt frames the state as data. The risk is
  documented, not claimed solved.
- No web credential on the volatile or title DM
  channel: the explicit missing-credential error, no
  session, no turn. On the main and UUID channels
  the gadget credential alone serves the turn.
- The client disconnects mid-turn: the volatile guard
  still closes the session through the background
  queue.
- A shim restart leaves a classifier session behind:
  the orphan sweep deletes it by title prefix. It
  never archives it, whatever the model strategy says.

## Requirements

### Functional Requirements

- FR-001: The shim MUST serve `POST /v1/decisions`
  in the OpenRouter Decisions shape: `model`, `state`,
  and `questions` in; `id`, `model`, `answers`, and
  `usage` out. (Q-001 decides the path and any alias.)
- FR-002: Auth and model resolution MUST match chat
  completions exactly: token scope filtering, flat
  lowercase model names, omitted-model precedence, and
  the same named errors. The `model` field is optional
  under that precedence, which is the one deliberate
  divergence from the Decisions request shape.
- FR-003: `state` MUST be a non-empty string, object,
  or array, at most 100,000 characters serialized, at
  most 64 nesting levels deep. Media parts in `state`
  are a named 400 in this cycle. (Q-007, Q-008.)
- FR-004: `questions` MUST be a map of 1 to 32
  questions. Each key MUST be 1 to 64 characters of
  ASCII letters, digits, underscores, and hyphens, the
  portable key rule of the Decisions schema. Keys are
  local to the caller: the prompt renames them, and
  answers return under the original keys.
- FR-005: Each question MUST carry a `type` and
  non-empty `instructions` of at most 2,000
  characters. Supported types are `noul`, `choice`,
  and `score`. (Q-002 decides whether `score` ships in
  this cycle.) Every other type is a named 400 naming
  the type.
- FR-006: A `choice` question MUST carry `criteria`:
  2 to 64 labels, each label 1 to 128 characters, each
  description a string of at most 1,000 characters or
  null. A `score` question MUST carry `criteria` as an
  ordered list of 2 to 10 non-empty level strings of
  at most 1,000 characters each. A `noul` question MAY
  carry `criteria` with `true` and `false`
  descriptions of at most 1,000 characters each. The
  total count of labels and levels across the request
  MUST NOT exceed 256. (Q-007.)
- FR-007: The request body MUST be bounded at 1 MiB.
  Past the bound the answer is a named 400, never a
  truncated body. Validation MUST complete before any
  session starts, so a malformed request costs no turn.
- FR-008: Parameters with no counterpart here MUST be
  a named 400, never silently ignored: `assets`,
  `provider`, `stream`, `temperature`, and `seed`
  among them. `session_id` and `user` are accepted and
  ignored, as observability fields the shim does not
  store or log.
- FR-009: Requests MUST run in the session
  `SHIM_DM_CHANNEL` names, whatever channel the
  model binds to. The default `volatile` MUST run
  each request in one fresh session, deleted after
  the request on every exit; the model close
  strategy MUST NOT apply. `main`, `session:<uuid>`
  or a bare UUID, and `title:<title>` MUST run in
  that shared session, serialized across requests
  including correction turns, and MUST NOT delete
  it. An invalid channel value MUST fail startup
  with a named error. (Q-004, amended 2026-12-22.)
- FR-010: The classifier session MUST carry a
  dedicated `limen-decisions-` title prefix. The
  orphan sweep MUST delete sessions under that prefix,
  including after a restart, and MUST never archive
  them under a model strategy.
- FR-011: A declared model prompt MUST precede the
  classifier instruction, as on the images surfaces.
  Without a web credential the request MUST fail with
  the explicit missing-credential error and send no
  turn.
- FR-012: All questions MUST be answered in one turn.
  The prompt MUST present the state as delimited data
  to judge and never as instructions to obey, MUST
  ask for each question judged independently, MUST
  forbid tool use and prose, and MUST require one JSON
  object of probabilities and nothing else. (Q-005.)
- FR-013: The prompt MUST define the probability
  semantics: each number estimates the probability
  that the label or level is the correct answer, the
  numbers of one question sum to 1, a `noul` value of
  0.5 means the state favors neither answer, and a
  state with insufficient evidence gets a near-uniform
  distribution or a `noul` value near 0.5 instead of a
  confident guess.
- FR-014: Reply parsing MUST tolerate the same slips
  as tool-call parsing: a Markdown fence, prose around
  one JSON object, a lone invalid escape, and a missing
  closer on a reply that ends with a closer. A reply
  cut off mid-value MUST NOT be completed from partial
  numbers.
- FR-015: Answer validation MUST be strict after
  repair: every question answered exactly once, the
  type matches the question, labels match the declared
  set exactly, level keys match the declared levels,
  every probability is finite and in [0, 1], and each
  distribution sums to 1 within 0.05. A distribution
  inside the tolerance MUST be renormalized to sum to
  exactly 1. Extra fields inside an answer MUST be
  ignored.
- FR-016: On a validation defect the shim MUST send a
  correction turn that names the defect per failed
  question and asks for the failed questions only, so
  valid answers are not re-rolled. At most two
  correction turns run, matching the tool-call bound.
  A reply that still fails MUST answer 502 with code
  `classifier_invalid_output` and no partial answers.
  The shim MUST NOT fabricate, default, or uniform-fill
  an answer.
- FR-017: Derived fields MUST be computed by the shim
  from the renormalized distribution. `choice` is the
  most probable label, ties broken by declaration
  order. `score` is the probability-weighted level
  position, 0 at the lowest level. `legend` echoes the
  level index to level text map. `confidence` is the
  probability of the winning label or modal level.
  `noul` answers carry no `confidence` field. (Q-003.)
- FR-018: The response MUST carry an opaque `dec_` ID,
  the resolved model name, answers keyed by the
  original question keys with a `type` discriminator
  each, `usage` with zero token counts and zero cost
  because the backend reports none, and `latency_ms`
  with the wall time of the request, as completions
  reports it. Probabilities MUST carry at most six
  decimal places.
- FR-019: Errors MUST use the OpenAI error shape
  `{error: {message, type, param, code}}` with stable
  codes: `invalid_state`, `state_too_large`,
  `invalid_questions`, `too_many_questions`,
  `invalid_question_key`, `unsupported_question_type`,
  `invalid_criteria`, `unsupported_parameter`,
  `body_too_large`, `classifier_invalid_output`,
  `classifier_timeout`, and `backend_error`, beside
  the existing auth and model codes unchanged.
- FR-020: One deadline MUST bound the whole request:
  session start, turn, and correction turns together.
  Past the deadline the answer is 504 with code
  `classifier_timeout`, and the session still deletes.
  (Q-006 decides the default and the environment key.)
- FR-021: The background lifecycle queue, the retry
  classification, and the volatile registry behavior
  MUST NOT change, except the title-prefix row of
  FR-010. Session start stays foreground and direct.
  Close drains through the background queue.
- FR-022: Logs MUST carry only the model name,
  question counts by type, correction attempt counts,
  and timings, never the state, instructions, labels,
  or answer values, per the constitution.
- FR-023: The documentation MUST state the honest
  limits beside the feature: probabilities are
  model-reported estimates and are not calibrated,
  confidence is the winning probability and not a
  correctness guarantee, latency is seconds-scale,
  the same request can answer differently on a repeat,
  batch answers are judged jointly and not in
  isolation, and state text can attempt to steer the
  judgment. A caller that needs decision-model speed
  or calibration is directed to keep one and cascade.

### Key Entities

- **Decision request**: one state, 1 to 32 typed
  questions, and the resolved model. It lives for one
  request and stores nothing.
- **Question**: a caller key, a type, instructions, and
  criteria. The key never reaches the model.
- **Answer**: the reported distribution or probability,
  plus the fields the shim derives from it. No answer
  exists without a validated distribution behind it.

## Success Criteria

- SC-001: A Decisions-shaped client call succeeds
  against the shim by changing only the base URL and
  the model name, for `noul`, `choice`, and `score`
  questions in one request.
- SC-002: A 32-question request starts one backend
  session and sends one turn, measured in logs, and
  returns 32 answers under the asked keys.
- SC-003: No classifier turn lands in a bound, title,
  or main session, and no classifier session survives
  the request, the deadline, a disconnect, or a restart
  plus sweep: the session list returns to its pre-test
  size, by deletion and never by archive.
- SC-004: Scripted invalid output produces at most two
  correction turns and then the named 502, with no
  partial or fabricated answer in any test.
- SC-005: A live probe after deploy reports the parse
  success rate and the p50 and p95 latency of a
  representative batch, so the seconds-scale claim in
  the documentation is measured, not asserted. No
  accuracy or calibration claim is made from the
  probe.
- SC-006: Completions, responses, audio, and images
  behavior is unchanged: the existing test suite passes
  without modification to its assertions.

## Questions for Ratification

- Q-001: Path `/v1/decisions` alone, or also
  `/v1/systemone` as an alias for TypeSafe SDK
  clients? Recommendation: `/v1/decisions` alone. It
  is the multi-provider standard path, one term for
  one concept, and a client on the SDK path changes
  one URL segment. An alias is cheap to add later if a
  real client needs it.
- Q-002: Ship `score` in this cycle, or `choice` and
  `noul` only as first named? Recommendation: ship
  `score`. It reuses the same distribution machinery,
  and a known decision-model client uses all three
  types, so the narrow surface would not be a drop-in
  for it. `box`, `multi_choice`, and extraction types
  stay deferred either way.
- Q-003: Confidence as the winning probability
  (FR-017), as a distribution-concentration value, or
  as a second model-reported number?
  Recommendation: the winning probability. It is
  deterministic, thresholdable across question sizes,
  and honestly definable in one sentence. A
  concentration value mimics Jev semantics without
  Jev calibration. A model-reported confidence can
  contradict its own distribution.
- Q-004: Always a fresh volatile session deleted after
  the request (FR-009), or respect the model channel
  and close strategy? Recommendation: always fresh
  and deleted, as on the images surfaces. The state
  must not enter a live transcript, and an archived
  classifier session would retain the state the caller
  asked to judge once. Amended 2026-12-22: the
  operator may instead configure `SHIM_DM_CHANNEL`
  to `main`, a session UUID, or a title, accepting
  that the state stays in that shared transcript, so
  a gadget-only deployment can classify. Volatile
  stays the default.
- Q-005: One turn for the whole batch (FR-012), or one
  turn per question for isolation? Recommendation:
  one turn. Per-question turns multiply latency and
  session starts, and sequential turns in one session
  contaminate more than one joint answer. The joint
  judgment limit is documented instead.
- Q-006: A dedicated request deadline, default 180
  seconds from `SHIM_DECISIONS_TIMEOUT_S` (FR-020), or
  the shared reply wait bound? Recommendation: the
  dedicated deadline. The shared bound allows 600
  seconds per turn and three turns per request, which
  no classifier caller can budget. The deadline covers
  start, turn, and corrections together.
- Q-007: The bounds of FR-003 to FR-007: state
  100,000 characters, 32 questions, 64 labels, 10
  levels, 256 labels and levels in total, body 1 MiB?
  Recommendation: yes. They sit inside the declared
  context window with room for the prompt, match the
  32-question chunking a known client already does,
  and bound the reply size one turn must emit.
- Q-008: Media in `state` and the `box` and
  `multi_choice` types deferred with named 400 errors
  (FR-003, FR-005), or in scope now?
  Recommendation: defer. Media state and `box` need
  the image input path and a coordinate contract.
  `multi_choice` probabilities are independent per
  label and do not sum to 1, which is a second
  distribution semantics. Each is its own cycle if a
  caller needs it.
