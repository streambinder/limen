# Implementation Plan: Anthropic Messages

**Feature Branch**: `feat/011-anthropic-messages`

**Created**: 2026-12-20

**Status**: Ratified with the specification on
2026-12-20, with every settled question.

## Summary

`POST /v1/messages` joins the shim as a translation
layer over the completion pipeline. A new `anthropic`
module turns the Anthropic body into the internal
OpenAI-shaped body (messages, tools, tool choice) and
builds the message object, error shape, and SSE event
frames. The HTTP handler gains a surface parameter: the
shared turn pipeline runs once, and the surface selects
auth headers, error shapes, the non-streaming object,
the buffered tool stream, and the SSE sink framing.
No generic-client operation changes, so the capabilities
matrix is unchanged.

## Phase 1: Translation module

- `crates/shim/src/anthropic.rs`: request validation
  and translation (system, content blocks, image,
  tool history, tools, tool choice), message object
  builders, error shape, SSE frame builders. Pure
  functions with tests beside the code.
- `tools.rs`: `ToolChoice::Required` for the Anthropic
  `any` choice and the OpenAI `required` string, with
  a must-use-a-tool appendix line.

## Phase 2: HTTP surface

- `http.rs`: a `Surface` enum threaded through the
  completion handler; `/v1/messages` route; `x-api-key`
  auth beside Bearer; surface-shaped errors at every
  return point of the shared pipeline.
- `SseSink` gains the surface: Anthropic framing emits
  `message_start` and `content_block_start` before the
  first delta, `text_delta` events per delta, and the
  closing block, delta, and stop events. A mid-stream
  failure is an `error` event. The buffered tool stream
  emits the full sequence with one `tool_use` block and
  an `input_json_delta` per call.
- `resolve_model` and `auth_scope` take the surface so
  denials and unknown models answer in shape.

## Phase 3: Documentation

- `docs/capabilities.md`: an Anthropic Messages section
  with an example, the auth headers, and the mapping
  losses. `docs/overview.md` and
  `docs/authentication.md` name the endpoint and the
  `x-api-key` header. Matrix unchanged.

## Verification

- Unit tests: translation shapes and validation, error
  shapes, SSE frame sequence, tool round trip, auth
  headers, model resolution parity, streaming order.
- Local fmt, clippy, and the Rust test suite; branch CI
  green on the exact head before the pull request.
