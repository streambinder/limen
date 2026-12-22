# 0010. Bounded job store behind the Videos API

**Status**: Accepted. Ratified by the owner with
spec 014 on 2026-12-22.

## Context

The Sora video form is asynchronous: create answers
a job, the client polls, and content downloads after
completion. Generation runs as one turn in a fresh
volatile session, deleted after the harvest, as
image generation does. The finished bytes must live
somewhere between create and download, and the
session that produced them no longer exists.

The constitution Pull Only constraint records one
exception, the Responses routing map, and states the
shim holds no conversation content state. A job
store holds request fields and finished bytes, so
it needs its own bounded exception.

A local live probe on 2026-12-22 confirmed the
generation shape: one turn produced a video file
under `workspace/video-projects/<project>/<file>.mp4`
with a `video/mp4` MIME type, about 4.8 MB for a
4-second clip, in about one minute. The reply text
carries no reference; the harvest reads history,
as image generation does.

## Decision

The shim serves the Videos surface with an
in-memory job store. One record holds the job ID, a
hash of the owning token, the model, the prompt,
the requested `seconds` and `size`, the status,
timestamps, the error when failed, and the finished
bytes with their MIME type when completed.

The bounds are the exception terms: at most 2
active jobs per token and 4 in total, at most 64
records, at most 512 MiB of stored bytes, retention
48 hours from creation, explicit delete. Record and
byte caps evict the oldest finished record; a
running job is never evicted. A restart drops every
job; issued IDs answer the named 404 and leftover
sessions close through the orphan sweep.

## Consequences

- Standard Sora clients create, poll, and download
  without a shim-specific protocol.
- `seconds`, `size`, and `progress` are honest:
  duration and size ride the prompt as requests,
  progress reports coarse steps only.
- Stored bytes raise memory use within the byte
  cap. Content answers clone no more than the
  response body needs.
- Persistence stays out. A restart loses jobs, and
  the documentation says so.
