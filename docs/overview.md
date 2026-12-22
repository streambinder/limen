# Limen

![demo](assets/demo.gif)

Limen packages the Muse Gadget SDK as a container. The container runs
one registered Linux gadget and one OpenAI-compatible shim in front of
it. OpenAI clients talk to the shim. The shim talks to the gadget
service. The gadget service talks to Muse.

## What Limen is

Limen is a bridge. It exposes Muse as a plain OpenAI-compatible API.
Any OpenAI client can use it. The shim accepts
`POST /v1/chat/completions`, `POST /v1/audio/speech`,
`POST /v1/images/generations`,
`POST /v1/images/edits`, `POST /v1/decisions`, and
`GET /v1/models`. It returns standard
`chat.completion` objects, OpenAI SSE chunks, raw
speech audio bytes, generated and edited images as
`b64_json`, and typed classifier answers with
probabilities.
The OpenAI Chat API reference describes that surface:
<https://platform.openai.com/docs/api-reference/chat>.

Limen does not reimplement Muse. It wraps the upstream SDK
([facebookincubator/muse-gadget-sdk](https://github.com/facebookincubator/muse-gadget-sdk),
pinned in the Dockerfile) and adds two local patches: one raises the
chat timeout, one streams subscription events over the local socket.
The upstream SDK owns the protocol. The shim owns the HTTP surface.

Other shims for Muse reach it another way. Some proxy the web
session, with a token from a logged-in browser session. Others
reuse credentials from a gadget paired elsewhere. Limen runs the
official Muse Gadget SDK itself. The container is a registered
Linux gadget: a companion of your Muse. Run the container, pair
it once from the Muse app, and use it as a plain OpenAI-compatible
API. Limen takes no token from a browser session, and copies no
credential from another gadget.

Pairing is a one-time step. The container opens a Bluetooth setup
window. In the Muse app, turn on Developer mode under
Settings > Devices, add a device, and pick the `MuseGadgetXXXXXX`
device. The host needs Bluetooth LE for this step only. After
pairing, the gadget talks to Muse over the network.

A pairing made before the 2026-12-14 release (Muse Gadget SDK
6a1630e) does not survive that upgrade: pair again once. The SDK
now identifies each gadget by a node ID, and older pairings carry
none, so the service never connects and the shim cannot discover
the Muse. Pairings made after the upgrade keep working across
redeploys.

The gadget credential is narrower than a web credential. It
cannot list conversations or resolve them by name. The
operator declares more models explicitly beside the
default main-session model, and a web
credential adds session lifecycle operations: volatile
sessions, title resolution, and the orphan sweep. See
[Models](capabilities.md#models) and
[Credential scopes](authentication.md#credential-scopes).

The same pairing also yields a token for the web channel. The
shim derives it from the gadget access token, so it needs no
browser and no cookies. The token keeps the gadget scopes, which
are narrower than a token from a web session. It stays unused
unless a future need justifies the second transport. See
[The web channel](authentication.md#the-web-channel).

## How it works

The request path has three hops.

1. The client calls the shim HTTP server.
2. The shim sends one JSON line to the gadget service over a Unix
   socket. The service sends the turn to Muse.
3. The service answers with one result line, or with event lines and
   one result line for a streaming turn. The shim translates the
   answer into an OpenAI response.

The shim flattens each request into one user message. It joins the
request messages as `role: text` lines. Conversation continuity lives
in the Muse session the model binds to. The shim
keeps no conversation state. The shim never logs message contents. It logs
lengths, timings, and event types only.

## Routing between the two adapters

One generic client routes every operation over two adapters.

- The gadget adapter. It speaks to the gadget service over the
  local Unix socket. The SDK owns this path. It sends turns,
  waits for replies, distills widgets, and streams the main
  session live.
- The web adapter. It speaks the muse.ai gateway protocol
  directly over WebSocket and Noise, with a credential derived
  from a configured web session cookie. It streams thread
  sessions live through a per-session subscription, reads
  history, cancels turns, and marks sessions seen.

Each operation declares its adapters in order of power for that
operation. The client degrades to the weaker adapter and fails
only when every configured adapter fails. A deployment with
either credential alone keeps working; both together give the
best combination. See [Routing](capabilities.md#routing).
