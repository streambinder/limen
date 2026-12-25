# Feature Specification: Streaming Resume

**Feature Branch**: `feat/streaming-resume`

**Created**: 2026-12-25

**Status**: Ratified 2026-12-25 (Q-001 to Q-006 as
recommended). The live probe did not prove replay, so
Q-006 applies: sequence observability only, no resume
parser or reconnect loop. The resume requirements
below record the gated design that the probe stopped;
they are not implemented.

**Input**: Owner direction, 2026-12-25, after the
upstream watch reported a subscribe resume shape in a
third-party Muse client: proceed with a cycle.
Hypothesis first, probe live before any parser.

## Hypothesis Challenge

Problem hypothesis: a web-adapter subscription that
drops mid-turn loses deltas. The client stream then
ends truncated or in error, although the turn itself
completes server-side. A resume cursor on
`POST /chat/subscribe` would let the shim reconnect
and replay only the missed rows.

Evidence, code first (master at cycle 016):

- `noise.rs` `subscribe_task` opens one tunnel and one
  `POST /chat/subscribe` with body
  `{capabilities: [delta_stream, chat_cancel],
session_id?}`. A frame error or reset after the head
  logs `noise subscribe stream ended` or
  `noise subscribe reset` and breaks. No reconnect, no
  cursor. The receiver simply closes.
- `normalize_row` keeps only event name and text. Any
  sequence field on the row is dropped, so no cursor
  exists to resume from, and replayed rows cannot be
  deduplicated by sequence.
- `translator.rs` deduplicates by text shape only: a
  repeated `delta.message_done` repeating accumulated
  text is dropped, but a replayed `delta.text_append`
  appends again. Replay without sequence dedupe
  corrupts the stream it meant to repair.
- `client.rs` turn events retry only pre-first-byte:
  once an item lands, failures pass through and the
  stream never replays. Mid-stream loss is terminal
  for the SSE client today, by design of cycle 007.
- History is the existing repair path for non-streaming
  turns (`wait_reply` polls `chat.history` past a `seq`
  baseline). Streaming has no equivalent: after bytes
  reach the client, only delta replay can continue the
  same stream without duplicating text.

Evidence, logs (deployment journal, 2026-12-19 to
2026-12-25, read 2026-12-25):

- Web subscribe is rare in production: 4
  `noise subscribe status=200` lines in the window.
  Most streaming rides the gadget adapter (main chat).
  No `noise subscribe stream ended` or reset line in
  the window: mid-turn web subscribe loss is not an
  observed production failure yet.
- The gadget control stream resets roughly every two
  hours (`control stream reset: response body error`,
  about 30 lines in the window). That is the gadget
  service link, not the web subscribe; a web resume
  cursor does not repair it.
- Conclusion: the defect is real in code and unproven
  in production volume. The cycle value is resilience
  for side-chat streaming and long turns, not a fix
  for an observed outage. That caps the acceptable
  complexity: a bounded reconnect in the web adapter,
  no new client surface, no state store.

Evidence, third party (upstream watch 2026-12-25,
verified by code search the same day):

- `andrew-babo/muse4ai`, `desktop/src/shared/gateway/
client.ts`: `subscribe(sessionId, afterStreamSeq = 0)`
  posts `{after_stream_seq, after_chat_event_seq: 0,
capabilities, session_id}` to `/chat/subscribe`.
- Every caller found passes 0
  (`gatewayPage.ts` subscribes with 0; no caller tracks
  a sequence). The shape is called in code; the resume
  semantics are not exercised by that client. Which
  rows carry which sequence, whether replay is bounded,
  and what an unknown or stale cursor answers are all
  unproven.
- The endpoint census records subscribe rows carrying
  `seq` (muse-cli watch reads `event|type, seq,
payload.*`), and history events carry `seq` in the
  same numbering the shim already baselines on. Two
  cursor names suggest two sequences: stream deltas
  and chat events. Which one a delta row advances is a
  probe question, not a design assumption.

Alternatives considered:

- History-poll repair mid-stream: on subscribe loss,
  poll history and emit the missing tail. History
  carries completed messages, not delta granularity;
  the tail diff against accumulated text is guesswork
  when the reply is still growing, and a second reply
  joining breaks the diff. Rejected as primary;
  retained as terminal fallback question Q-004.
- Reconnect with `after_stream_seq: 0` and text dedupe:
  replay from the start, skip text already emitted.
  Append replay is indistinguishable from new text
  when the reply repeats itself; the translator
  already documents this ambiguity for done events.
  Rejected without sequence dedupe.
- Do nothing, keep pre-first-byte retry only. Honest
  given log volume, but side-chat streaming is a
  shipped surface and a dropped tunnel mid-turn is a
  matter of time. Rejected by owner direction to
  proceed; the probe gate keeps the cost honest.
- Client-visible resume (SSE IDs, Last-Event-ID):
  OpenAI chat completions streaming has no resume
  contract. Rejected: repair stays inside the shim.

Verdict: build narrow, gated on the live probe. If
the probe shows no replay, unbounded replay, or
cursors the server ignores, the cycle stops at the
probe report and only observability (sequence logging)
lands, if anything.

## Probe Result (2026-12-25)

Live probe on a fresh session, one long numbered turn,
text redacted to lengths, session deleted after:

- Baseline subscription: 109 delta rows (one start,
  107 appends, one done). Delta rows carry a top-level
  `seq` advancing per row, `payload.seq` as the delta
  ordinal, and `payload.message_seq` constant for the
  reply. The user row carries `chat_event_seq` nested
  under its payload; the resubscribe snapshot carries
  it directly on the payload.
- Resubscribe after completion with a zero cursor, a
  mid-turn stream cursor only, a mid-turn chat cursor
  only, and both cursors: each answered a snapshot
  with the user row and `delta.message_done`, and no
  `delta.text_append` replay.
- A stale cursor past the end answered a snapshot
  with no delta row at all. An unknown session
  answered no delta row.
- Verdict: NOT PROVEN. No cursor kind replayed the
  appends after it, so the pass bar in plan.md failed
  and Q-006 governs the cycle. The probe resubscribed
  after completion; a mid-turn drop remains untested
  and a future cycle needs that evidence first.

## Outcome

Sequence observability only. The web subscription
tracks the proven sequence fields on accepted rows
and logs one summary line when the subscription ends:
row and delta counts, first, last, and maximum
top-level `seq`, sequence regressions, last and
maximum delta ordinal, last `message_seq`, and maximum
`chat_event_seq`. No row text is logged, no cursor is
sent, and streaming behavior is unchanged. A future
mid-turn loss is then measurable against real cursor
state before any resume design is reopened.

## User Scenarios & Testing

### User Story 1 - Dropped subscription resumes (Priority: P1)

A streaming completion on a side session loses its
web subscription mid-turn. The shim reconnects with
the last seen cursor, replays the missed deltas once,
and the client receives the full reply with no
duplicated or missing text and a normal finish.

**Independent Test**: fake gateway drops the first
subscription after two appends, answers the resume
with the remaining rows; emitted SSE text equals the
full reply exactly once. Live: probe-verified shape
only.

### User Story 2 - Unrecoverable loss fails named (Priority: P1)

The subscription drops and resume is refused, the
cursor is stale, or reconnects exhaust their bound.
The stream ends with the existing SSE error shape,
never a silent truncation presented as complete.

**Independent Test**: fake gateway refuses resume;
client sees one error event, no `[DONE]` success
finish, log names the cause and cursor.

### User Story 3 - Gadget path unchanged (Priority: P2)

Main-chat streaming over the gadget adapter behaves
exactly as today, including control-stream resets.
Resume applies to the web adapter only, where the
cursor shape exists.

**Independent Test**: existing gadget streaming tests
pass unchanged; no cursor field reaches the gadget
socket.

### Edge Cases

- Replay overlaps rows already emitted: sequence
  dedupe drops them; text dedupe stays as backstop.
- Replay includes `message.user` or history rows from
  before the turn: the translator gate on the turn
  user event must not reset accumulated text on
  resume. Resume is not a new turn.
- Cursor fields absent on some rows (global rows,
  presentation deltas): rows without sequence pass
  through unsequenced, never advance the cursor.
- `delta.text_replace` or unknown delta names during
  replay: unchanged handling, observability log only
  (open point from cycle 014, not this cycle).
- Client disconnect during reconnect backoff: stop
  signal ends the task, no further reconnect, cancel
  path unchanged.
- Turn completes while disconnected: resume replays
  through `delta.message_done`; stream finishes
  normally. If replay ends without done, Q-004
  fallback decides.
- Two concurrent streams on one session: each
  subscription carries its own cursor; no shared
  state.
- Restart mid-stream: no persisted cursor, stream
  dies with the process, as today. No store.

## Requirements

### Functional Requirements

- FR-001: The live probe in plan.md MUST run and pass
  before any parser or reconnect code lands. Probe
  results (row sequence fields, replay bounds, stale
  cursor behavior) MUST be recorded in this spec or
  the PR body, in generic terms, no session content.
- FR-002: `normalize_row` MUST preserve the sequence
  fields the probe proves, and the subscription MUST
  track the last seen cursor per sequence kind.
- FR-003: On subscription loss after the head, the web
  adapter MUST reconnect with the last seen cursor,
  bounded attempts with the shared backoff, and MUST
  NOT resend the turn.
- FR-004: Replayed rows at or below the cursor MUST be
  dropped by sequence before the translator. Emitted
  text MUST equal the reply exactly once.
- FR-005: Resume MUST NOT reset translator state: no
  synthesized `message.user`, no accumulated-text
  clear, on reconnect.
- FR-006: Exhausted or refused resume MUST end the
  stream with the existing error shape and a log line
  naming cause, attempt count, and cursor. Silent
  truncation is forbidden.
- FR-007: Pre-first-byte retry in `client.rs` and the
  gadget adapter MUST NOT change behavior. Resume
  lives inside the web subscription task.
- FR-008: No client-visible surface change: same SSE
  shapes, no new fields, no configuration unless
  Q-003 decides otherwise. Docs state the resilience
  in one plain sentence, no mechanism detail.
- FR-009: Logs MUST name resume attempts and outcomes
  with cursor values, never row text.

## Key Entities

- **Cursor**: last seen sequence per kind
  (`stream_seq`, `chat_event_seq`, as probe proves),
  held in memory per subscription.
- **Subscription task**: the web adapter loop owning
  connect, forward, and now bounded resume.

## Success Criteria

- SC-001: Probe proves replay semantics or the cycle
  stops with a written verdict.
- SC-002: Fake-gateway drop-and-resume test emits the
  full reply exactly once; refused-resume test errors
  named.
- SC-003: Existing streaming suite passes unchanged;
  coverage stays at or above the repository gate.
- SC-004: Live after deploy: a forced-drop streaming
  turn on a side session completes whole, log shows
  resume with cursor, session list at baseline.

## Questions Ratified 2026-12-25

- Q-001: Cursor source. Recommendation: track both
  sequence kinds the probe proves and send both
  `after_*` fields; if only one advances on delta
  rows, send that one and 0 for the other, mirroring
  the third-party shape.
- Q-002: Reconnect bound. Recommendation: reuse the
  foreground backoff ladder, max 5 attempts, then
  FR-006 error. No new tuning surface.
- Q-003: Configuration. Recommendation: none. Resume
  is always on for the web adapter; an operator kill
  switch is a second surface for an unobserved
  failure mode.
- Q-004: Terminal fallback when replay ends without
  done. Recommendation: history poll for the completed
  reply past the pre-send baseline, emit only the
  unemitted tail when it is a strict extension of
  accumulated text, else FR-006 error. Bounded by the
  existing reply wait.
- Q-005: Gadget adapter. Recommendation: out of
  scope. The two-hour control-stream reset is a
  gadget service behavior; its repair, if wanted, is
  a separate investigation.
- Q-006: Observability first. Recommendation: if the
  probe fails, land only sequence-field logging on
  subscribe rows (names and cursors, no text) so the
  next occurrence is measurable, and close the cycle.
