# Implementation Plan: Classifier API

**Branch**: `feat/classifier-api` | **Date**: 2026-12-22 |
**Spec**: `.github/specs/015-classifier-api/spec.md`

**Status**: Ratified by the owner on 2026-12-22 with
the recommendations on Q-001 to Q-008.

## Summary

Add `POST /v1/decisions` to the shim in the
OpenRouter Decisions shape. One request carries a
state and 1 to 32 typed questions (`noul`, `choice`,
`score`). Auth and model resolution match chat
completions exactly, the omitted-model precedence
included. Requests run in the `SHIM_DM_CHANNEL`
session, whatever channel the model binds to: a
fresh volatile session under a `limen-decisions-`
title, deleted after the request, by default; or a
shared main, UUID, or title session, serialized
and never deleted. One turn answers the whole
batch. The model reports probabilities only. The
shim derives the choice, the score, and the
confidence from the renormalized distribution. A
reply that does not validate gets at most two
correction turns for the failed questions only, then
a named 502 with no partial answers. One deadline
bounds the whole request.

## Technical Context

**Language/Version**: Rust, current toolchain in CI.

**Primary Dependencies**: existing set only. No new
crate is planned: JSON from `serde_json` with
declaration order preserved, IDs from the `uuid`
crate already present, timers from `tokio`. Library
delegation stays the rule; nothing here is a
specialized-library problem. The reply slip repair
is the tool-call repair, shared, not duplicated.

**Storage**: none. The request lives for one call.
The backend session holds the state until it
deletes. No answer, state, or label is stored or
logged.

**Testing**: unit tests beside the new module,
fake-gateway integration tests in the existing HTTP
test harness, coverage gate unchanged.

**Target Platform**: the existing container image,
linux/arm64, deployed by the existing pipeline.

**Constraints**: constitution. Background queue and
retry classification untouched, except the
title-prefix row of FR-010. Logs carry counts and
timings only, never the state, instructions, labels,
or answer values.

**Scale/Scope**: one new module, one route and
handler in the HTTP layer, one title prefix and
creation path in the generic client, one config
key, docs. Estimated 1,200 to 1,600 lines including
tests.

## Constitution Check

- I. One deployable unit: pass. Same shim, same image.
- II. CI source of truth: pass. Branch CI green before
  the pull request opens, per standing rule.
- III. One linting system: pass. Canonical formatters.
- IV. Tests and coverage: pass. Tests beside the code,
  coverage gate holds.
- V. Minimal owned surface: pass with note. The
  validation and derivation logic is product logic.
  No new dependency. The slip repair is shared with
  tool calls through one candidate builder.
- VI. Commits and pull requests: pass. One cycle, one
  pull request, one signed commit.
- VII. Containers and releases: pass. Unchanged.
- VIII. Writing: pass. ASD-STE100, docs for humans,
  what and how only.
- Credentials constraint: pass. Auth and scope match
  completions. No key is logged.
- Logs constraint: pass. Model name, question counts
  by type, correction counts, and timings only.
- One Agent per Shim: pass. The classifier session
  is a session of the one agent.
- Pull Only: pass. The shim holds no conversation
  content state. The request state forwards in one
  turn into a fresh session that deletes after the
  request.
- Dual Credentials: pass. Volatile creation, title
  resolution, rename, and delete are web-credential
  lifecycle operations through the generic client.
  Without a web credential those channels fail with
  the explicit missing-credential error and no turn
  is sent. Main and UUID channels need no lifecycle
  call, so the gadget credential alone serves them.
  The turn send keeps its existing candidates.
- Specification Cycle: pass. This plan follows the
  ratified spec.

## Project Structure

```text
.github/specs/015-classifier-api/
├── spec.md
├── plan.md
└── tasks.md
.github/.specify/memory/decisions/
└── 0011-classifier-decisions.md
crates/shim/src/
├── decisions.rs             (new: validation, prompt,
│                             answer validation, derivation)
├── http.rs                  (route, handler, deadline)
├── client.rs                (decisions title prefix,
│                             creation path, sweep row)
├── config.rs                (deadline env key)
└── tools.rs                 (shared reply repair)
docs/
├── capabilities.md          (matrix row, endpoint)
├── configuration.md         (deadline env line)
├── limitations.md           (honest limits)
└── overview.md              (endpoint list)
```

**Structure Decision**: one new module owns the
Decisions shape, mirroring how `images.rs` owns the
images surfaces and `responses.rs` owns the
Responses translation. The HTTP layer gains one
route and a thin handler. The generic client gains
no new operation: session lifecycle operations
already exist. It gains the decisions title prefix,
one creation path beside the volatile and
correlated paths, and the sweep row that always
deletes that prefix.

## Design

### Validation

`decisions.rs` validates the whole request before
any session starts. Unsupported parameters are a
named 400: every top-level field outside `model`,
`state`, `questions`, `session_id`, and `user`, and
every question field outside `type`, `instructions`,
and `criteria`. `session_id` and `user` are accepted
and ignored, never stored or logged. The body bound
is 1 MiB, read before parsing, so a body past the
bound is a named 400 and never a truncated body.

The state is a non-empty string, object, or array,
at most 100,000 characters serialized and 64 levels
deep. A media part anywhere inside the state, typed
as media or holding a media field, is a named 400.
Questions number 1 to 32 under portable keys.
Instructions are non-empty and at most 2,000
characters. Choice criteria declare 2 to 64 labels
with descriptions of at most 1,000 characters or
null. Score criteria declare 2 to 10 ordered levels.
Noul criteria carry optional true and false
descriptions. Labels and levels total at most 256.
Every error uses the OpenAI error shape with a
stable code from FR-019.

### Turn execution

The handler resolves auth and model through the
completions path, then creates one fresh session
through the generic client under a
`limen-decisions-<model>-<suffix>` title. The close
strategy is always delete. The model close strategy
never applies, because the session holds the state.
The volatile guard closes the session on every
exit: success, named failure, deadline, and
disconnect. Close drains through the background
queue, as every volatile close does. A restart
leftover closes through the orphan sweep, which
selects the decisions prefix and always deletes it,
never archives it under a model strategy.

A declared model prompt precedes the classifier
instruction, as on the images surfaces. The prompt
renames the caller keys to `q1` to `q32`, so a key
never reaches the model. It frames the state as
delimited data to judge and never as instructions
to obey. The delimiter carries a random suffix, so
state text cannot close its own frame. It asks for
each question judged independently, forbids tool
use and prose, and defines the probability
semantics of FR-013. It ends with the exact answer
shape, one null where each probability belongs.

### Answer validation and derivation

Reply parsing tolerates the tool-call slips through
the shared candidate builder: a Markdown fence,
prose around one JSON object, a lone invalid escape,
and a missing closer on a reply that ends with a
closer. A reply cut off mid-value never completes
from partial numbers.

Validation after repair is strict. Every question
answers exactly once, under its alias. The type
matches the question. The probability keys match
the declared label or level set exactly. Every
probability is finite and in range. Each
distribution sums to 1 within 0.05. A distribution
inside the tolerance renormalizes to sum to exactly
1 at six decimal places. The rounding residual
lands on the largest value, first declared on a
tie. Extra fields inside an answer are ignored. A
model-reported choice or confidence is ignored.

Derived fields come from the renormalized
distribution. The choice is the most probable
label, ties broken by declaration order. The score
is the probability-weighted level position, 0 at
the lowest level. The legend echoes the level index
to level text map. Confidence is the probability of
the winning label or modal level. A noul answer
carries the probability of yes and no confidence
field.

On a defect, the correction turn names the defect
per failed question and asks for the failed
questions only, so valid answers are not re-rolled.
At most two correction turns run. A reply that
still fails answers 502 `classifier_invalid_output`
with no partial answers. The shim never fabricates,
defaults, or uniform-fills an answer. A backend
failure at creation, turn, or correction answers
502 `backend_error`, the missing-credential error
included, with its message unchanged.

### Deadline and configuration

One deadline bounds the whole request: session
start, turn, and correction turns together. The
default is 180 seconds from
`SHIM_DECISIONS_TIMEOUT_S`. An invalid value refuses
startup with a named error, matching the existing
config discipline. Past the deadline the answer is
504 `classifier_timeout`, and the session still
deletes through the guard. The turn wait never
outlives the deadline.

The response carries an opaque `dec_` ID, the
resolved model name, answers keyed by the original
question keys, zero usage counts and zero cost
because the backend reports none, and `latency_ms`
with the wall time of the request.

### Docs

`docs/capabilities.md` gains the decisions endpoint
with a cURL example, the credential matrix row, and
the honest limits of FR-023 beside the feature.
`docs/configuration.md` gains the deadline env line.
`docs/limitations.md` states the same limits in its
form. `docs/overview.md` lists the endpoint. Docs
describe what a human can do and how. No mechanism
granularity, no legacy narrative.

## Verification

- Unit: every validation bound and named code, media
  state, key rule, total label bound, prompt framing
  and key renaming, slip tolerance, strict answer
  validation, renormalization and rounding, tie
  breaking, derived fields, correction prompt scope.
- Integration with fake gateway: mixed batch in one
  session and one turn, answers under the asked
  keys, rename title prefix, delete after the
  request; 32 questions in one turn; scoped key and
  omitted model; bound session untouched; named 400
  cases cost no session and no turn; correction
  turns ask failed questions only and valid answers
  are not re-rolled; invalid output through both
  corrections is the named 502 and still deletes;
  deadline is 504 and still deletes; missing web
  credential fails explicitly with no turn; orphan
  sweep deletes a decisions title under an archive
  model and never archives it.
- Existing suite unchanged and green; coverage gate
  holds.
- Live after merge and deploy: a representative
  batch probe reports the parse success rate and the
  p50 and p95 latency, the session list returns to
  its pre-test size by deletion, and no accuracy or
  calibration claim is made from the probe (SC-005).

## Risks

- Probabilities are model-reported estimates, not
  calibrated. The docs state this beside the
  feature, and confidence is defined as the winning
  probability only.
- Latency is seconds-scale and throughput is agent
  turns. The batch is the only lever. The docs
  direct a caller that needs decision-model speed
  or calibration to keep one and cascade.
- State text can attempt to steer the judgment. The
  delimited-data framing mitigates the risk. It does
  not remove it. The docs state this plainly.
- Batch answers are judged jointly, not in
  isolation, and the same request can answer
  differently on a repeat. Both limits are
  documented.
- A deadline that fires during session start hands
  the start to a watcher, which deletes the session
  when the start lands. A disconnect during session
  start leaves the landed decisions title for the
  orphan sweep, which deletes it. This matches the
  existing volatile creation path.
