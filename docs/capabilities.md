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

| Operation            | Gadget only                      | Web only                                | Both                                          |
| -------------------- | -------------------------------- | --------------------------------------- | --------------------------------------------- |
| Turn send            | Gadget socket (wait, image)      | Web `chat.stream`, history poll reply   | Gadget socket, web on transport failure       |
| Turn events          | Gadget subscription, main deltas | Web per-session subscription deltas     | Web subscription for threads, gadget for main |
| History              | Unavailable                      | Web `chat.history` over the tunnel      | Web `chat.history` over the tunnel            |
| Cancel on disconnect | Stop wait, drop subscription     | Web `chat.cancel`, thread sessions only | Web `chat.cancel`, thread sessions only       |
| Mark seen            | Gadget socket op (403, ignored)  | Web seen route over the tunnel          | Web seen route over the tunnel                |

Without a web credential the shim behaves as before: chat works
through the gadget adapter, thread turns answer through the wait
path, and a disconnect only stops the wait and drops the
subscription. Without a gadget credential a web cookie serves
completions end-to-end: send, live events, and the history poll as
the reply source of last resort. With neither credential the shim
refuses to start. An image turn rides the send operation on either
adapter.

The main session has no thread ID the shim can address, so a
disconnect in the main session never cancels the turn, even with
a web credential configured. The cancel is best-effort and
fire-and-forget: a failure never delays the disconnect handling.

The `chat.cancel` body, the per-session subscription, and the
tunnel history are proven live. The image item of `chat.stream`
is not proven live. The seen route is VM-local: plain HTTPS
answers 404 for it (proven live, cycle 006), so the mark rides
the tunnel like the cancel. The models list comes from explicit
operator configuration only; no session list call feeds it.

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

`GET /v1/models` lists the discovered Muse name first, then the configured aliases.
Each entry also reports `context_window`, from `SHIM_CONTEXT_WINDOW` (default 1000000).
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

## Model addressing

The model in a completion request names a Muse and, optionally, a
conversation inside it. There is no default model: at startup the
shim learns the attached Muse's name from the gadget service and
serves it as its model. `SHIM_MODEL_ALIASES` adds further names for
the same Muse and is the fallback when discovery fails; with
neither the shim refuses to start.

Discovery asks the service for the Muse name (`{"op": "muse_name"}`)
through the local socket. The service may not be registered yet
when the shim starts, so discovery retries for up to
`SHIM_DISCOVERY_WAIT_S` seconds.

A model value has one of these forms:

- `<alias>`: that Muse, main chat.
- `<alias>/main`: that Muse, main chat, spelled out.
- `<alias>/<uuid>`: that conversation inside that Muse.
- `<alias>/<name>`: the named session inside that Muse, from
  `SHIM_SESSION_ALIASES`. See [Session aliases](#session-aliases).

`<uuid>` is a Muse session UUID. The part after the slash must be
`main`, a valid UUID, or a configured session name. Any other value
gets a 400. Alias matching is case-insensitive: `muse` and `Muse`
name the same Muse.

The conversation in the model wins over the session source. The
session source is the `X-Session-Id` header, then the `session_id`
body field, then the `user` body field. With a bare model the session
source wins. With neither the turn goes to the main chat. A client
that sends no model gets a 400. A client that sends no
session source and a bare model lands on the main chat.

A session source that is not a UUID is a label. It maps
deterministically to a UUIDv5 under the fixed namespace
`72c95acd-7e31-4346-8908-04acb3deba44`. Labels are lowercased
first, so `Alice` and `alice` name the same conversation. The
gateway refuses non-UUID session IDs with HTTP 400, so a label
sent as-is would fail every turn. The mapping is what makes the
standard `user` field usable as a session label. `main` as a
session source means the main chat.

An unknown alias gets a 404 with code `model_not_found`.

## Session aliases

A client that cannot send a session header can still reach a
specific conversation by name. `SHIM_SESSION_ALIASES` maps a
session name to a Muse session UUID, as a JSON object:

`{"alice": "12345678-1234-1234-1234-1234567890ab"}`

With that mapping the model `muse/alice` reaches that
conversation, and `GET /v1/models` lists `muse/alice` next to the
bare aliases. Names are matched case-insensitively; `main` is
reserved. An unknown name gets a 400.

`SHIM_SESSION_PROMPTS` maps a session name to a custom prompt,
as a JSON object. The prompt is prepended to the turn as a
system line, ahead of the request's own messages and of the
tools appendix. A prompt for a name with no session alias is a
startup error, and the shim refuses to start.

To find a session UUID, create a conversation in the Muse app
and ask the Muse in that conversation for its session ID.

A label needs no configuration: any session source value that is
not a UUID maps to a conversation by itself. See
[Model addressing](#model-addressing).
