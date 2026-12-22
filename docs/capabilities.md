# Capabilities

## Non-streaming completions

A non-streaming call uses the upstream wait path. The shim sends the
plain prompt with a `wait` field. The service waits for the finished
reply and returns its text in `reply`. The wait cap is 600 seconds.
The service also returns `partial` when the wait runs out mid-answer.
The shim accepts a partial reply as the delivered text and logs it.

When the wait yields no text, the shim falls back to the receipt
payload. The receipt carries a delivery confirmation, not the
assistant text. The shim extracts text from the receipt when it can.
A client opts out of the wait per request with
`"wait_reply": false`. The call then returns the receipt immediately.

## Incremental turns

The Muse keeps the session history, so the shim sends only the
new tail of each request: everything after the last assistant
message. A first turn sends the whole request. A follow-up turn
sends only the new user message, or the new tool results. No
state is kept on the shim: the tail is the part of the request
the Muse has not seen yet. A turn whose tail renders empty, for
example an empty tool result, falls back to the full history.

## Streaming completions

A call with `stream: true` opens a subscription on the session. The
shim translates subscription events into OpenAI SSE chunks as they
arrive. A `delta.text_append` event becomes one chunk. A
`delta.message_done` event carries the full authoritative text. The
shim checks the full text against the accumulated deltas. SSE cannot
retract text, so on a mismatch the streamed text stands and the shim
logs the lengths only. Status events (`agent.status`,
`task.status`) are dropped by design. The client shows its own
working indicator.

Live deltas arrive for every session when a web credential is
configured: a thread session streams through a per-session web
subscription, and the primary session streams through the gadget
subscription. See [Routing](#routing). Without a web credential a
thread turn gets no live deltas: the shim sends the turn with the
wait field in a worker while it drains the subscription, and the
wait text becomes the reply when no deltas arrive. The reply drop
stays only as a last resort: the shim appends a note to the
forwarded prompt that asks the agent to write its complete reply,
verbatim, to `/workspace/replies/<correlation-id>.txt` on the
gadget, and waits for that file when the wait yields nothing. Fake
streaming (a typewriter rendering of a complete reply) is not used.
Only real server tokens are streamed.

When the Muse sends more than one reply in a turn, the shim joins
them with an empty line into a single message. This holds for
non-streaming turns and for streaming turns alike.

When the client disconnects mid-stream, the shim stops waiting and
drops the subscription instead of holding the turn until the
timeout. In a thread session with a web credential configured, the
shim also cancels the turn through the web adapter, so the turn
does not keep running in the Muse. Without a web credential, or
in the main session, the turn itself may still complete in the
Muse: only the shim stops waiting for it. See
[Routing](#routing).

## Routing

One generic client routes every operation over two adapters: the
web adapter (cookie derivation and Noise tunnel) and the gadget
adapter (local socket to the SDK service). Each operation declares
its adapters in order of power for that operation. The client tries
candidates in order, skips unconfigured adapters, and degrades to
the weaker adapter: a completion without streaming is still a
completion. The client fails an operation only when every
configured adapter fails or none is configured. A fallback never
happens after response bytes reached the client: a mid-stream
failure ends the stream with an error. Every adapter failure logs
one line with the operation, the adapter, and the cause.

The gadget token is the credential from pairing. It serves the
gadget adapter. The web token is derived from the configured web
session cookie. It serves the web adapter. See
[Authentication](authentication.md#credential-scopes).

### Credential capabilities matrix

Each cell starts with one status. **Supported** means the
credential serves the full operation. **Fallback** means a weaker
form serves. **Unavailable** means no candidate serves.

| Operation                    | Gadget token only                                                                                        | Web token only                                                               | Both credentials                                                                        |
| ---------------------------- | -------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------- | --------------------------------------------------------------------------------------- |
| Turn send                    | Supported: wait path, widget distillation, image input, device identity                                  | Fallback: `chat.stream` send, reply by history poll                          | Supported: gadget first, web after a gadget transport failure                           |
| Turn events (main session)   | Supported: live deltas from the gadget subscription                                                      | Fallback: unscoped web subscription deltas                                   | Supported: gadget first, web if gadget events fail before the first byte                |
| Turn events (side session)   | Fallback: no side deltas, the wait text is the reply                                                     | Supported: live deltas from a per-session web subscription                   | Supported: web first, gadget if web events fail before the first byte                   |
| History                      | Unavailable: no history candidate                                                                        | Supported: `chat.history` over the tunnel                                    | Supported: web `chat.history` over the tunnel                                           |
| Cancel on disconnect         | Fallback: local stop only, the turn may still complete                                                   | Supported for side sessions: `chat.cancel` over the tunnel                   | Supported for side sessions: web `chat.cancel`; main session is a local stop only       |
| Mark seen                    | Fallback: socket op sent, scope denial ignored, session stays unread                                     | Supported for side sessions: seen route over the tunnel                      | Supported for side sessions: web seen route, no gadget fallback on web failure          |
| Session start                | Unavailable                                                                                              | Supported: `session.start` over the tunnel                                   | Supported: web `session.start` over the tunnel                                          |
| Session rename               | Unavailable                                                                                              | Supported: `session.rename` over the tunnel                                  | Supported: web `session.rename` over the tunnel                                         |
| Session archive              | Unavailable                                                                                              | Supported: `session.archive` over the tunnel                                 | Supported: web `session.archive` over the tunnel                                        |
| Session delete               | Unavailable                                                                                              | Supported: `session.delete` over the tunnel                                  | Supported: web `session.delete` over the tunnel                                         |
| Session list                 | Unavailable                                                                                              | Supported: `sessions.list` over the tunnel                                   | Supported: web `sessions.list` over the tunnel                                          |
| Title resolution             | Unavailable: resolution needs the web session list, start, and rename                                    | Supported: newest non-archived exact-title match, or create and rename       | Supported: web resolves the title, gadget stays first for turn send                     |
| Volatile models              | Unavailable: explicit missing-credential error, no session starts                                        | Supported: start and rename per request, archive or delete at close, sweep   | Supported: web owns the lifecycle, gadget stays first for turn send                     |
| Classifier decisions         | Supported on `main` and UUID decision models; volatile and title decision models need the web credential | Supported: every decision model, web owns the lifecycle where one is needed  | Supported: web owns the lifecycle where one is needed, gadget stays first for turn send |
| Identity and model discovery | Supported: identity query names the default model, declared models add to the list                       | Fallback: no identity query and no discovered default, declared models serve | Supported: gadget identity names the default model, declared models add to the list     |
| Audio speech                 | Supported: voice speak route, configured Muse voice                                                      | Unavailable: no speech candidate                                             | Supported: gadget voice speak route                                                     |
| Media harvest                | Unavailable: no harvest candidate                                                                        | Supported: history media references, `fs.read` paging over the tunnel        | Supported: web history references and `fs.read` paging                                  |
| Media upload                 | Unavailable: no upload candidate                                                                         | Supported: `fs.write` chunk staging, `fs.stat` verify, `fs.delete`           | Supported: web `fs.write` staging and `fs.delete` cleanup                               |

A deployment with one credential keeps each operation in the form
its column states. Both credentials give the strongest candidate
for each operation. An image turn rides the send operation on
either adapter.

The main session has no thread ID the shim can address, so a
disconnect in the main session never cancels the turn, even with
a web credential configured. The cancel is best-effort and
fire-and-forget: a failure never delays the disconnect handling.

The session lifecycle operations serve the declared models:
volatile creation and close, title resolution, and the orphan
sweep. They declare the web adapter as the only candidate. The
gadget credential cannot run them, so with no web credential a
volatile or title request fails with an explicit
missing-credential error and no session starts. The
`chat.cancel` body, the per-session subscription, and the
tunnel history are proven live. The image item of `chat.stream`
is not proven live. The seen route is VM-local: plain HTTPS
answers 404 for it (proven live, cycle 006), so the mark rides
the tunnel like the cancel. The models list comes from identity
discovery and explicit operator configuration. No session list
call feeds it.

## Widget distillation

An option widget in a reply becomes a numbered list in plain text
for API clients: each option is one line, `1) label`, in place of
the widget token. A client answers with the number or the label, as
a normal message. The Muse app still shows the native widget: the
service carries the widget data alongside the reply text and never
rewrites the text itself. Only option widgets are distilled; other
widget kinds stay untouched. Distillation covers non-streaming
turns, streaming turns with tools, and streaming turns whose reply
comes from the wait path. Live deltas are never rewritten: a token
already streamed stays as it is.

## Listen-only mode

A streaming call with `"listen_only": true` opens the subscription
without sending anything. It observes a turn that started
elsewhere. Each `message.user` event restarts the correlation. The
mode requires `stream: true`.

## Marking sessions seen

After a completed turn in a non-main session, the shim marks that
conversation seen on the Muse (`chat.mark_seen`), so the app stops
showing it as unread. With a web cookie the mark rides the Noise
tunnel: the seen route is VM-local and plain HTTPS answers 404
for it. Without a cookie the shim sends the gadget socket op,
which the service answers 403, and the mark has no effect.
The mark is best-effort: the shim sends it on its own task, logs
the outcome status, and never lets it delay or fail the response.
Repeated marks for one session coalesce: the first mark of a
10-second window sends at once, marks inside the window collapse
into one trailing mark, so tunnel connects stay bounded when a
client drives turns every few seconds. The main chat is never
marked: it is the user's direct chat with the Muse.

One limit stands: a push notification dispatched when the
assistant message is created can arrive before the post-turn
mark. The unread dot clears; a delivered push cannot be
retracted. Marking fixes read state, not notification dispatch.

Marking is on by default. `SHIM_AUTO_MARK_READ=false` disables
it entirely: no tunnel opens and no `mark_seen` op goes to the
gadget socket, so shim conversations stay unread until read in
the app. See [Configuration](configuration.md#web-channel).

## Models and health

`GET /v1/models` lists the default model plus the
declared models, flat and lowercase, filtered by the
key scope. Each entry also reports
`context_window`, from `SHIM_CONTEXT_WINDOW` (default
1000000). See [Models](#models).
`GET /healthz` returns 200 when the gadget socket exists
and 503 when it does not. The health endpoint needs no key.

## Tool calling

The Muse cannot emit native tool calls. The shim implements OpenAI function
calling by prompt injection: it appends the `tools` schemas to
the prompt and asks the Muse to answer with a
`{"tool_calls": [...]}` JSON object when it wants a tool. A reply
in that shape becomes a real OpenAI response with `tool_calls`
and `finish_reason: tool_calls`; any other reply comes back as
plain text. Tools execute on the client, never in the shim.

A follow-up turn sends only the new tool results, rendered as
prompt lines with the result labelled by its tool name. The
assistant call that named the tool stays in the session history
and is not re-sent. `tool_choice: "none"` skips the injection; a
`{"type": "function", "function": {"name": ...}}` choice requires
that tool. A streaming request with tools is answered as one
buffered SSE chunk plus `[DONE]`, never as live deltas: the
tool_calls JSON would otherwise leak out as text first.

The Muse sometimes slips a character when it emits the JSON: a
lone invalid escape such as `\d` in a regular expression, a missing closing
brace, or a closer dropped before the comma between two calls. The
shim repairs those slips and parses the call. When a reply still
does not parse, the shim sends up to two correction turns naming
what is broken in the JSON and asking the Muse to re-emit the call;
the hint tells it not to send the same reply again, and, when the
reply used a tool the request does not define, names that tool with
the tools that are available. Only when both turns fail does the
reply come back as plain text. A reply cut off mid-value is never
completed from partial arguments: it goes straight to the
correction turn.

## Image input

A completion request may carry one image in the latest user
message, as an `image_url` content part. The shim forwards it
with the turn, so the Muse sees the image and can analyse it.
Video and audio input are not supported.

Rules, enforced by the shim before the turn is sent:

- The URL must be a base64 data URL (`data:image/...;base64,...`).
  Remote URLs are rejected: the client sends the bytes.
- The format must be JPEG, PNG, GIF or WebP.
- The decoded image must be 2 MiB or less.
- One image per request. A second image in the same message is
  a 400; images in earlier messages are not sent again, because
  the session already holds them.
- An image with no text still works: the shim sends the turn with
  the minimal text `Image uploaded`, because the service needs
  non-empty text.

A request that breaks a rule gets a 400 with the reason in the
error message. The `detail` field, when present, is ignored.

## Audio speech

`POST /v1/audio/speech` speaks text and answers raw audio
bytes. The body takes the OpenAI shape: `model`, `input`,
`voice`, `response_format`, and `speed`. Auth and model
resolution match completions exactly, the omitted-model
precedence included: a key scoped to one model needs no
model field, and a model outside the key scope is refused.

`input` is required, non-empty, and at most 4096
characters. `response_format` defaults to `mp3` and also
accepts `pcm`, answered as `audio/L16;rate=24000;channels=1`;
every other format is a named 400. `voice` is accepted and
ignored, any value: the backend speaks with the configured
Muse voice. `speed` is accepted and ignored the same way.

The speak text reaches no chat. The model choice starts no
session and changes nothing: volatile, title, and session
models all serve identically, and no turn lands in any
conversation. Speech rides the gadget credential only; a
web credential alone cannot serve it. See
[Routing](#routing).

## Image generation

`POST /v1/images/generations` generates images and
answers them inline. The body takes the OpenAI shape:
`model`, `prompt`, `n`, `size`, and `response_format`.
Auth and model resolution match completions exactly,
the omitted-model precedence included: a key scoped to
one model needs no model field, and a model outside
the key scope is refused.

```bash
curl https://<host>/v1/images/generations \
  -H "Authorization: Bearer <key>" \
  -H "Content-Type: application/json" \
  -d '{"prompt": "a red bicycle on a white background"}'
```

The answer is `{"created": ..., "data": [{"b64_json":
...}]}`. `b64_json` is the only response format, and
the default when `response_format` is omitted. An
explicit `url`, and every other format value, is a
named 400: no retention store stands behind this
surface, so there is no URL to hand out. The returned
bytes are in the backend image format; decode the
base64 and read the format from the bytes.

`prompt` is required, non-empty, and at most 4000
characters. `n` defaults to 1 and accepts 1 to 4. `n`
and `size` are conveyed to the Muse in the generation
prompt as requests: the answer carries the images
actually generated, at most `n`, and the result size
is not guaranteed. `quality`, `style`, `background`,
`output_format`, `moderation`, and `user` are accepted
and ignored, any value.

Generation always runs in a fresh volatile session,
whatever channel the model binds to, and the session
is deleted after the images are harvested. The bound
session of a session or title model never sees a
generation turn. A declared model prompt, when
configured, precedes the generation instruction.

Image generation needs the web credential: the session
lifecycle and the media harvest ride the web adapter.
Without a web credential the request fails with an
explicit missing-credential error and no turn is sent.
See [Routing](#routing).

## Image edits

`POST /v1/images/edits` edits reference images and
answers the results inline. The body is multipart form
data in the OpenAI shape: one or more `image` file
parts, an optional `mask` file part, `prompt`,
`model`, `n`, `size`, and `response_format`. Auth and
model resolution match generations exactly, the
omitted-model precedence included: a key scoped to one
model needs no model field, and a model outside the
key scope is refused.

```bash
curl https://<host>/v1/images/edits \
  -H "Authorization: Bearer <key>" \
  -F image=@reference.png \
  -F prompt="make the bicycle blue"
```

The answer is `{"created": ..., "data": [{"b64_json":
...}]}`. `b64_json` is the only response format, and
the default when `response_format` is omitted. An
explicit `url`, and every other format value, is a
named 400: no retention store stands behind this
surface, so there is no URL to hand out. The returned
bytes are in the backend image format; decode the
base64 and read the format from the bytes.

`prompt` is required, non-empty, and at most 4000
characters. `image` carries one to four files, each a
PNG, JPEG, GIF, or WebP of at most 10 MiB; `mask`
carries at most one file under the same rules. The
whole form is at most 52 MiB. `n` defaults to 1 and
accepts 1 to 4. `n` and `size` are conveyed to the
Muse in the edit prompt as requests: the answer
carries the images actually edited, at most `n`, and
the result size is not guaranteed. The `mask` stages
like a reference and the prompt names it as the mask
that marks the area to edit: it is a conveyed
request, not a pixel-exact constraint. `quality`,
`background`, `output_format`, `input_fidelity`,
`moderation`, and `user` are accepted and ignored,
any value.

Each reference and the mask stage through the web
adapter under a unique path and delete after the
request. The edit always runs in a fresh volatile
session, whatever channel the model binds to, and
the session is deleted after the images are
harvested. The bound session of a session or title
model never sees an edit turn. A declared model
prompt, when configured, precedes the edit
instruction.

Image edits need the web credential: the upload, the
session lifecycle, and the media harvest ride the web
adapter. Without a web credential the request fails
with an explicit missing-credential error and nothing
stages or sends. See [Routing](#routing).

## Videos

`POST /v1/videos` creates an asynchronous video job
in the Sora form and answers the job object with
status `queued`. Send multipart form data with
`prompt`, and optionally `model`, `seconds`, `size`,
and one `input_reference` image file. A JSON body
carries the same fields minus the reference file.
Auth and model resolution match completions exactly,
the omitted-model precedence included.

```bash
curl https://<host>/v1/videos \
  -H "Authorization: Bearer <key>" \
  -F prompt="a paper boat on a calm pond" \
  -F seconds=4 \
  -F size=720x1280
```

Poll `GET /v1/videos/{id}` until the status is
`completed`, then download the video from
`GET /v1/videos/{id}/content`. `GET /v1/videos`
lists your jobs, newest first. `DELETE
/v1/videos/{id}` removes a job and its bytes, and
stops a running job. A job belongs to the key that
created it: another key reads it as not found.
Content before completion answers 409
`video_not_ready`; a failed job answers 409
`video_failed` and its job object names the cause.
Only the `video` content variant is served.

`prompt` is required, non-empty, and at most 4000
characters. `seconds` defaults to `4` and accepts
`4`, `8`, `12`, `16`, and `20`. `size` defaults to
`720x1280` and accepts `720x1280`, `1280x720`,
`1024x1792`, `1792x1024`, `1920x1080`, and
`1080x1920`. Both values are conveyed to the Muse
in the generation prompt as requests: the result
duration and size are not guaranteed, and the job
echoes the requested values. `progress` is coarse:
0 while queued, 50 while running, 100 when
completed. `input_reference` carries one PNG, JPEG,
GIF, or WebP file of at most 10 MiB; it stages for
the turn, the prompt cites it as the starting
frame, and it deletes after the job. Unknown fields
are accepted and ignored.

Generation always runs in a fresh volatile session,
whatever channel the model binds to, and the
session is deleted after the video is harvested.
The bound session of a session or title model never
sees a generation turn. A declared model prompt,
when configured, precedes the generation
instruction. At most 2 jobs run at once per key and
4 in total; past the cap create answers 429
`video_limit`. A job keeps its record and bytes for
48 hours from creation, then answers as not found.
Jobs live in memory: a restart drops every job.

Videos need the web credential: the session
lifecycle, the reference staging, and the media
harvest ride the web adapter. Without a web
credential create fails with an explicit
missing-credential error and no job exists. See
[Routing](#routing).

## Responses and conversations

`POST /v1/responses` creates a response in the OpenAI
shape. Send `model` and `input`, as a string or as
typed input items. The answer carries an `id`, an
`output` array, and zero usage counts: the backend
reports no token counts, so zero means unreported.

```bash
curl https://<host>/v1/responses \
  -H "Authorization: Bearer <key>" \
  -H "Content-Type: application/json" \
  -d '{"model": "scratch", "input": "Summarize this batch"}'
```

A stored response chains. Send the next turn with
`previous_response_id` set to the earlier response ID
and only the new input. The same live session serves
every chained turn, so session creation happens once
per conversation. A client that manages its own
lifecycle creates a conversation first and binds
responses to it:

```bash
curl https://<host>/v1/conversations \
  -H "Authorization: Bearer <key>" \
  -H "Content-Type: application/json" \
  -d '{"model": "scratch", "metadata": {"job": "batch-1"}}'
curl https://<host>/v1/responses \
  -H "Authorization: Bearer <key>" \
  -H "Content-Type: application/json" \
  -d '{"conversation": "conv_...", "input": "Next item"}'
```

`GET /v1/conversations/{id}` reads the conversation.
`DELETE /v1/conversations/{id}` ends it. A volatile
model session then closes under the model archive or
delete strategy. A session, title, or default model
conversation only unmaps: the bound session stays.
Initial `items` on conversation creation, at most
20, forward with the first bound response. Creating
a conversation alone sends no turn.

Auth and model resolution match completions. A
conversation binds its model at creation. A chained
turn may omit the model; a different model is a
named 400. Conversation and response IDs belong to
the token that created them: another token reads
them as not found. At most 32 live conversations
per token serve by default, and a conversation idle
for one hour closes. Both bounds are configurable;
see [Configuration](configuration.md#environment-variables).
Concurrent turns on one conversation run one at a
time.

`store: false` runs one volatile session for the
request and closes it after the turn. Its response
ID does not chain. `instructions` applies to the
request that carries it. Function tools work as on
completions, with `function_call` output items and
`function_call_output` input items. Hosted tool
types, such as web search, are a named 400.

With `stream: true` the answer is typed
server-sent events: `response.created`,
`response.output_text.delta`, and
`response.completed` among them, each with a
sequence number. A failure mid-stream ends with
`response.failed`.

## Classifier decisions

`POST /v1/decisions` answers typed questions about
one state, in the OpenRouter Decisions shape. Send a
`state` and a `questions` object. Each question has
a `type`, `instructions`, and `criteria`. The answer
carries one typed answer per question key, with
probabilities.

```bash
curl https://<host>/v1/decisions \
  -H "Authorization: Bearer <key>" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "triage",
    "state": {"ticket": "the printer on floor two is jammed"},
    "questions": {
      "urgent": {"type": "noul", "instructions": "Is this urgent?"},
      "team": {
        "type": "choice",
        "instructions": "Which team owns this?",
        "criteria": {"hardware": "physical devices", "network": null}
      },
      "severity": {
        "type": "score",
        "instructions": "How severe is this?",
        "criteria": ["low", "medium", "high"]
      }
    }
  }'
```

Three question types serve. A `noul` question
answers the probability of yes, with no confidence
field: threshold it in code, for example at 0.5. A
`choice` question declares 2 to 64 labels and
answers the most probable label, a probability per
label, and a confidence value. A `score` question
declares 2 to 10 ordered levels, lowest first, and
answers the probability-weighted level position, a
probability per level, the level legend, and a
confidence value. Confidence is the probability of
the winning label or level: how much of the reported
distribution sits on the answer.

Declare a decision model with `SHIM_DM_<NAME>`, one
key per decision model. The exposed name is the
suffix in lowercase. A name holds letters, digits,
and underscores. A decision model name never equals
a model name. A collision refuses startup. Name the
decision model in the `model` field. Matching is
case-insensitive. The answer echoes the name in
lowercase. A key scoped with `key=name1+name2`
reaches only those models and decision models. A
decision model outside the key scope is refused with 403. A key that reaches no decision model is refused
with 403. A client that sends no model gets the
single decision model its key reaches. A key that
reaches several decision models must name one. The
answer is otherwise a 400 with code `model_required`.
A model name in the `model` field is a 400 with code
`model_not_found`. An unknown name is a 404 with the
same code. Decision models do not appear in
`GET /v1/models`. A decision model name on another
surface is a 404, as any unknown model.
`SHIM_DM_<NAME>_PROMPT` declares the prompt of one
decision model, beside its decision model key. The
prompt precedes the classifier instruction on every
request. A prompt key with no decision model key is
a startup error, and the shim refuses to start.
With no decision model declared, decisions resolve
the `model` field as completions does. One implicit
volatile decision model serves every request. The
declared model prompt, when configured, precedes the
classifier instruction. The state is a
string, an object, or an array, at most 100,000
characters serialized. One request carries 1 to 32
questions, and 256 labels and levels in total.
Question keys are 1 to 64 characters of ASCII
letters, digits, underscores, and hyphens.
Instructions are at most 2,000 characters. Media in
the state, the `box` and `multi_choice` types, and
parameters with no counterpart here, such as
`stream` and `temperature`, are a named 400.
`session_id` and `user` are accepted and ignored.
Usage counts and cost report zero: the backend
reports no token counts, so zero means unreported.
`latency_ms` reports the wall time of the request.

The value of `SHIM_DM_<NAME>` says what the decision
model binds to. `volatile` runs each request in a
fresh session. The shim deletes the session after
the request, so no live transcript receives the
state. `volatile:delete` means the same. Decision
sessions are deleted, never archived.
`SHIM_VOLATILE_STRATEGY` never applies to them.
`main`, `session:<uuid>` or a bare UUID, and
`title:<title>` run in that shared session instead.
Turns on one session serialize. Turns on different
sessions run in parallel. The session is never
deleted. The state stays in its transcript, where
later turns and the session owner can see it. Choose
a shared session only when that visibility is
acceptable. One request answers in 180 seconds by
default.
Past the bound the answer is a named 504, and a
volatile session still deletes. See
[Configuration](configuration.md#environment-variables).

Volatile and title decision models need the web
credential: session creation and title resolution
ride the web adapter. Without a web credential
those requests fail with an explicit
missing-credential error and no turn is sent. `main`
and UUID decision models need no lifecycle call, so
the gadget credential alone serves them. See
[Routing](#routing).

The limits are part of the feature. Probabilities
are model-reported estimates. They are not
calibrated, and confidence is not a correctness
guarantee. Set thresholds from your own labeled
data, as with any classifier. Latency is
seconds-scale, not the fraction of a second a
decision model answers in. The same request can
answer differently on a repeat. Questions in one
request are judged jointly, not in isolation. State
text can attempt to steer the judgment: the state
is framed as data to judge, and that framing
mitigates the risk without removing it. A caller
that needs decision-model speed or calibration
keeps a decision model and cascades: the decision
model first, this endpoint on low confidence, or
the reverse. The value here is the typed shape
without a third party, and judgment on states that
must not leave.

## Models

With no model configuration, the shim exposes one model
bound to the main session, named with the agent name
lowercased. The operator declares more models explicitly,
one environment key per model: `SHIM_MODEL_<NAME>`. The
exposed name is the suffix in lowercase, so a name holds
letters, digits, and underscores. Declared models add to
the default model. The value says what the model binds
to:

- `volatile`: a fresh session per request. The shim creates
  the session, runs the turn with the full request history,
  and closes the session at the end of the request.
  `volatile:archive` and `volatile:delete` pick the close
  per model; `SHIM_VOLATILE_STRATEGY` sets the global
  default, `archive` unless set to `delete`.
- `session:<uuid>`, or a bare uuid: that conversation, every
  turn.
- `title:<session title>`: the session with that exact
  title, resolved at request time through the session list.
  Titles are not unique: the most recently updated
  non-archived match wins, and the choice logs. With no
  match the shim creates the session and renames it to the
  title, so the next request reuses it. An archived session
  never resolves: the list excludes archived sessions, so
  archiving the session by hand makes the next request
  create a fresh one.

Volatile sessions carry a `limen-volatile-` title prefix,
so they are easy to recognise, and any left behind by a
crash are cleaned up automatically. Session cleanup runs
in the background: under load a rename or close may lag
behind the request, but it is not dropped, and requests
never wait on it. Transient upstream failures are
retried automatically where safe.

Streaming, tool calls, and image input work on every
declared model. A volatile turn sends the full request
history, because the created session is empty. Listen-only
on a volatile model is a 400: a fresh session holds no turn
to observe.

Model matching is case-insensitive: `scratch` and
`Scratch` name the same model, and every exposed name is
lowercase. An unknown model gets a 404 with code
`model_not_found`. A key scoped with `key=name1+name2`
reaches only those models and decision models; a scope
that excludes the default model blocks it. A client
that sends no model gets the single model its key
reaches, or the default model when the key reaches it;
otherwise the answer is a 400. See
[Configuration](configuration.md#environment-variables).

`SHIM_MODEL_<NAME>_PROMPT` declares the prompt of one
model, beside its model key. The prompt is prepended to
the turn as a system line, ahead of the request's own
messages and of the tools appendix. A prompt key with
no model key is a startup error, and the shim refuses
to start.

The default model routes through a session source: the
`X-Session-Id` header, then the `session_id` body
field, then the `user` body field. A UUID names that
session, `main` names the main chat, and any other
value is a label mapped to a stable session. Declared
models own their session and ignore the source.

To find a session UUID, create a conversation in the Muse
app and ask the Muse in that conversation for its session
ID.
