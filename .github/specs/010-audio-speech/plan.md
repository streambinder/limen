# Implementation Plan: Audio Speech

**Feature Branch**: `feat/010-audio-speech`

**Created**: 2026-12-20

**Status**: Ratified with the specification on
2026-12-20, with every settled question: no web
candidate, voice and speed accepted and ignored, no new
decision record, and the input and audio bounds.

## Summary

`POST /v1/audio/speech` joins the shim in the OpenAI
shape and answers raw audio bytes. A new build patch
gives the SDK `stream_http` a service parameter and adds
a `speak` socket op that streams the gadget voice route,
collects the audio bounded, and returns it base64 in the
one-line reply. The generic client registry gains the
audio speech operation with the gadget adapter as its
only candidate. The HTTP handler shares auth and model
resolution with completions through extracted helpers,
validates input and format with named errors, and never
touches a session: the speak text reaches no chat.

## Phase 1: Service patch

- `src/limen/patch_speak.py`, applied in
  `docker/Dockerfile` after `patch_mark_seen.py`, in the
  shape of the existing patches: exact needles, loud
  failure when upstream moves, package directory from
  argv or glob.
- `link_client.py`: `stream_http` gains
  `service: str = "daemon"`, passed to
  `encrypt_http_request`; `_reset_stream` gains the same
  parameter so an early close resets on the service the
  stream opened. Existing callers pass nothing and keep
  the daemon default (FR-009).
- `service.py`: a `MAX_SPEAK_AUDIO_BYTES` cap beside
  `MAX_LOCAL_REQUEST`, and `_local_speak` dispatched
  from the `_local_request` head. That anchor is present
  exactly once in both the pristine service and the
  mark_seen-patched service, so the patch composes in
  the image order and also applies alone in tests.
- The op validates text and format, requires a routable
  session, streams `POST /api/gadget/voice/speak` with
  `{text, format, stream: true}` and
  `service="gadget"`, collects bounded audio under the
  wait cap, and answers base64 plus content type. A
  refusal carries its status; every failure is a named
  error; the op never raises (FR-010, FR-011).
- `pyproject.toml`: the patch joins the mypy file list,
  like every other patch.

## Phase 2: Generic client

- `client.rs`: `Operation::AudioSpeech`, log name
  `audio_speech`, doc name "Audio speech", one registry
  row with the gadget candidate and the explicit-failure
  degradation (FR-008).
- `Client::speak(text, format)` sends the speak socket
  op through the gadget raw call and decodes the reply:
  base64 audio through the established base64 crate,
  content type from the reply or from the format, named
  errors for refusal, missing, empty, and undecodable
  audio. Failures log in the registry shape.

## Phase 3: HTTP surface

- `http.rs`: routing gains `POST /v1/audio/speech`.
- Auth scope and model resolution are extracted into
  helpers shared by models, completions, and speech, so
  the three endpoints cannot drift (FR-002, FR-003).
  Completions behaviour is unchanged: same answers,
  same order.
- The handler validates `input` (required, non-empty,
  4096 characters) and `response_format` (mp3 default,
  pcm to pcm16, everything else a named 400) before
  model resolution, mirroring how completions validates
  content before the model. `voice` and `speed` are not
  read (FR-005, FR-006, FR-007).
- Success answers the raw bytes with the audio content
  type; failure answers 502 with the named cause. The
  log line carries model, format, and lengths only
  (FR-011, FR-012). No session code runs (FR-004).

## Phase 4: Documentation

- `docs/capabilities.md`: the matrix gains the audio
  speech row (gadget Supported, web Unavailable, both
  Supported through the gadget), and an audio speech
  section states the endpoint, the formats, the ignored
  fields, and the no-session rule (FR-008, FR-013).
- `docs/overview.md`: the endpoint list names speech
  beside completions and models. Current surface only.

## Phase 5: Verification

- Patch tests beside the patch, in the existing shape:
  fake-package application, argv and glob, ambiguous
  directory, and SDK tests against the pinned tree:
  speak collection, pcm content type, refusal status,
  empty and oversized audio, bad text and format, no
  session, dispatch, plain messages unaffected, and
  `stream_http` service threading including the reset
  frame (SC-001, SC-002, SC-005).
- Client tests: registry order and rows, speech decode
  success and named errors, the raw op shape and the
  transport failure (SC-005, SC-006).
- HTTP tests: mp3 bytes and content type, pcm mapping,
  denial, scope, unknown model, omitted model single
  and default, format errors, input bound exact at
  4096, backend failure 502 (SC-001 to SC-004).
- The docs matrix test passes with the new row
  (SC-006). Coverage stays at or above 90 percent where
  the gate applies; branch CI green on the exact head
  before the pull request opens (SC-007).
- Live verification after merge and deploy: speech mp3
  and pcm through a scoped token with no model field,
  no turn in any conversation, format and input errors,
  and a completion still answering on the same image.
