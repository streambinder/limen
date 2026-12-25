# 0013. Streaming resume inside the web subscription

**Status**: Accepted 2026-12-25 with spec 017. The
live probe did not prove replay, so the Q-006 branch
of the decision applies.

## Context

The web subscription drops mid-turn lose deltas: the
task breaks on frame error or reset, row sequences are
dropped in normalization, and the translator dedupes
by text only, so replay would duplicate appends.
Client events retry only pre-first-byte. A third-party
client calls `POST /chat/subscribe` with
`after_stream_seq` and `after_chat_event_seq` cursors,
always zero in its callers, so the shape exists and
the semantics are unproven. Production logs show low
web-subscribe volume and no observed mid-turn loss;
the gadget control-stream reset is a separate link.

## Decision

Probe the cursor semantics live before writing a
parser. If replay after a cursor is exact and bounded,
resume inside the web subscription task. If the probe
fails, land sequence observability only and close the
cycle. The probe failed: resubscribe after completion
with zero, stream-only, chat-only, and both cursors
answered a snapshot with the done row and no append
replay, and a stale cursor answered no delta row. The
cycle therefore logs one per-subscription sequence
summary (counts, top-level and delta sequences,
regressions, no text) when a web subscription ends,
and changes no streaming behavior. Reopening resume
needs a mid-turn drop probe first.

## Consequences

A dropped web subscription still ends the stream as
today, but the journal then carries the cursor state
at the loss, so the next design starts from measured
sequences instead of a third-party shape whose
semantics nobody exercised. No client surface, no
configuration, and no persisted cursor are added.
