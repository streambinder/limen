# Implementation Plan: Responses API

**Branch**: `feat/responses-api` | **Date**: 2026-12-22 |
**Spec**: `.github/specs/013-responses-api/spec.md`

**Status**: Ratified by the owner on 2026-12-22 with
the recommendations on Q-001 to Q-008.

## Summary

Add `POST /v1/responses`, `POST /v1/conversations`,
`GET /v1/conversations/{id}`, and
`DELETE /v1/conversations/{id}` to the shim. A
shim-issued conversation or response ID routes to one
live backend session through an in-memory map keyed by
token hash. Turns reuse the generic client operations
exactly as completions does: foreground session start
once per conversation, turn send and events direct,
rename and close through the background FIFO queue.
Streaming translates existing per-session deltas into
typed Responses events. Function tools reuse the
prompt-injected tool protocol.

## Technical Context

**Language/Version**: Rust, current toolchain in CI.

**Primary Dependencies**: existing set only. No new
crate is planned: IDs come from the `uuid` crate
already present, JSON from `serde_json`, locks and
timers from `tokio`. Library delegation stays the
rule; nothing here is a specialized-library problem.

**Storage**: in-memory routing map only (Q-001). No
message content stored, except held initial items if
Q-004 ratifies hold-and-prepend.

**Testing**: unit tests beside each module,
fake-gateway integration tests in the existing HTTP
test harness, coverage gate unchanged.

**Target Platform**: the existing container image,
linux/arm64, deployed by the existing pipeline.

**Constraints**: constitution, including the Pull Only
amendment this cycle requires (see Constitution
Check). Background queue and retry classification
untouched. Logs carry no content.

**Scale/Scope**: one new module, route additions in
the HTTP layer, config additions, docs. Estimated
800 to 1,200 lines including tests.

## Constitution Check

- I. One deployable unit: pass. Same shim, same image.
- II. CI source of truth: pass. Branch CI green before
  the pull request opens, per standing rule.
- III. One linting system: pass. Canonical formatters.
- IV. Tests and coverage: pass. Tests beside the code,
  coverage gate holds.
- V. Minimal owned surface: pass with note. The
  routing map is product logic; no new dependency.
- VI. Commits and pull requests: pass. One cycle, one
  pull request, one signed commit.
- VII. Containers and releases: pass. Unchanged.
- VIII. Writing: pass. ASD-STE100, docs for humans,
  what and how only.
- Credentials constraint: pass. Token ownership keys
  by hash; no key logged or stored.
- Logs constraint: pass. IDs, counts, timings only.
- One Agent per Shim: pass. Conversations name
  sessions of the one agent.
- Pull Only: **amendment required**. The constraint
  states the shim holds no conversation state. This
  cycle holds routing state: ID to session, model,
  token hash, timestamps. It holds no transcript; the
  backend session holds the content, and each turn
  still carries only the new input. The amendment
  narrows the sentence to content state and records
  the routing map as the one exception, bounded by
  cap and TTL. Decision 0009 records the reasoning.
  The owner ratified the amendment with the spec on
  2026-12-22.
- Dual Credentials: pass. Session start, rename, and
  close are web-credential lifecycle operations
  through the generic client, as volatile sessions
  already are. Without a web credential, stored
  responses and conversations fail with the existing
  explicit missing-credential error; `store: false`
  on a session-bound model keeps working.
- Specification Cycle: pass. This plan follows the
  draft spec; implementation waits for ratification.

## Project Structure

```text
.github/specs/013-responses-api/
├── spec.md
├── plan.md
└── tasks.md
.github/.specify/memory/
├── constitution.md          (Pull Only amendment)
└── decisions/
    └── 0009-correlated-sessions.md
crates/shim/src/
├── responses.rs             (new: map, IDs, translation)
├── http.rs                  (routes, handlers)
├── config.rs                (cap and TTL env)
├── client.rs                (registry rows if needed)
└── translator.rs            (item translation reuse)
docs/
├── capabilities.md          (matrix row, endpoint)
├── configuration.md         (cap and TTL env lines)
└── limitations.md           (restart, usage, hosted tools)
```

**Structure Decision**: one new module owns the
routing map and the Responses translation, mirroring
how `images.rs` owns the images surfaces. The HTTP
layer gains routes and thin handlers. The generic
client gains no new operation unless the capability
matrix needs a row; session lifecycle operations
already exist.

## Design

### Routing map

`responses.rs` holds a `ConversationStore` behind a
tokio mutex: conversation ID to record, response ID
to conversation ID. A record holds the session ID,
model name, token hash, metadata, created and
last-turn instants, held initial items (Q-004), and a
per-conversation async lock handle. Cap checks count
records per token hash. A background expiry task,
started beside the orphan sweep, closes idle records
through the same background queue path the volatile
close uses, under the model purge strategy.

### Turn execution

A response turn resolves auth and model through the
completions path, resolves or creates the
conversation, takes the per-conversation lock, builds
the turn prompt from instructions, held items, and new
input items, and sends through the generic client to
the bound session. The declared model prompt joins
the first turn only (Q-005). Tool definitions join
every turn that declares them, as completions does,
because the client may change tools per request.

For a volatile model the session starts at
conversation creation or first stored response,
registers in the volatile registry under a
`limen-responses-<model>-<suffix>` title, and closes
on delete or expiry. For a bound model the session is
the model session; delete only unmaps (FR-006,
FR-012), and the per-conversation lock is keyed by
session ID so two conversations on one bound session
serialize.

`store: false` bypasses the store entirely and runs
the existing volatile per-request path, translating
input and output shapes only.

### Streaming

The handler subscribes to session deltas through the
generic client before sending, as completions
streaming does, and translates: created, in progress,
output item added, content part added, text deltas,
text done, content part done, output item done,
completed. Tool-call answers buffer to one
`function_call` item sequence, mirroring the buffered
tool shape in completions streaming. A failure after
the first event emits `response.failed`; a failure
before it answers the named HTTP error instead.

### Errors and validation

One error builder emits the OpenAI shape with stable
codes (FR-017). Validation bounds: input items at
most 100 per request, metadata per OpenAI bounds,
initial items at most 20, image parts under the
existing image bounds, request body under the
existing body bound. Unsupported item and hosted tool
types name the type in a 400.

### Configuration

Two environment variables with defaults, documented
in one line each: `SHIM_RESPONSES_MAX_CONVERSATIONS`
(default 32, per token) and
`SHIM_RESPONSES_IDLE_TTL_S` (default 3600). Invalid
values refuse startup with a named error, matching
the existing config discipline.

### Docs

`docs/capabilities.md` gains the Responses and
Conversations endpoints with a cURL example each and
the capability matrix row. `docs/configuration.md`
gains the two env lines. `docs/limitations.md` states
restart ID loss, zero usage counts, hosted tools
refused, and deferred item endpoints (Q-008). Docs
describe what a human can do and how; no mechanism
granularity.

## Verification

- Unit: ID shape and uniqueness, token-hash scoping,
  cap and TTL enforcement, mutual exclusion, model
  mismatch, item translation both ways, event sequence
  order and numbering, error shapes.
- Integration with fake gateway: chained turns start
  one session; conversation create, bind, delete;
  concurrent turns serialize; foreign-token ID 404;
  `store: false` closes its session; streaming event
  order; tool round trip.
- Existing suite unchanged and green; coverage gate
  holds.
- Live after merge and deploy: SDK-shaped cURL chain
  of ten turns on a volatile model shows one session
  start in logs; delete closes it; session list
  returns to baseline. Then the parallel client run
  measures start failures per request against the
  2026-12-21 burst baseline (SC-002).

## Risks

- Session transcript growth on long conversations:
  the backend compacts its own sessions; the TTL and
  cap bound shim-side exposure. Documented.
- A leaking client holds cap slots until TTL: the
  named 429 makes the leak visible to that client
  only, never to other tokens.
- Restart ID loss surprises clients: named 404 with a
  clear message, documented, sweep cleans sessions.
- Bound-model conversations share a transcript with
  other surfaces: documented plainly (Q-006).
