# Configuration

## Image and ports

Pull the published image `ghcr.io/streambinder/limen`. The image is
built from `docker/Dockerfile` in this repository. It pins the upstream
SDK commit. It runs on `linux/arm64`.

The container mounts two volumes.

- The state directory maps to `/var/lib/musegadget` inside the
  container. It holds the pairing data and the SDK token.
- The workspace directory maps to `/workspace` inside the container.
  It holds the reply drop directory (`/workspace/replies`).

The shim listens on port 8001 inside the container. The image
exposes that port. Publish it in the way your setup needs.

The container runs as root. The gadget service drops privileges to
the unprivileged `gadget` account for each command it runs. The
container health check tests for the gadget socket.

## Environment variables

| Variable                           | Default                           | Meaning                                                                                                                                                                      |
| ---------------------------------- | --------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `MUSEGADGET_SOCKET`                | `/run/musegadget/musegadget.sock` | Unix socket of the gadget service                                                                                                                                            |
| `SHIM_PORT`                        | `8001`                            | Port of the shim HTTP server                                                                                                                                                 |
| `SHIM_TIMEOUT_S`                   | `1800`                            | Socket timeout for one turn                                                                                                                                                  |
| `SHIM_CLIENT_MAX_CONCURRENCY`      | `2`                               | Background session cleanup calls the shim runs at once; further cleanup waits in line                                                                                        |
| `SHIM_CLIENT_QUEUE`                | `4096`                            | Background cleanup calls that may wait in line before new cleanup fails as overloaded                                                                                        |
| `SHIM_CLIENT_PACE_MS`              | `100`                             | Minimum spacing between background cleanup starts, in milliseconds                                                                                                           |
| `SHIM_MODEL_<NAME>`                | (none)                            | One declared model per key; see [Models](capabilities.md#models)                                                                                                             |
| `SHIM_MODEL_<NAME>_PROMPT`         | (none)                            | Prompt of the named declared model; see [Models](capabilities.md#models)                                                                                                     |
| `SHIM_VOLATILE_STRATEGY`           | `archive`                         | Global volatile close default, `archive` or `delete`; a per-model suffix overrides it                                                                                        |
| `SHIM_RESPONSES_MAX_CONVERSATIONS` | `32`                              | Live Responses conversations one token may hold; past the bound creation fails as `conversation_limit`                                                                       |
| `SHIM_RESPONSES_IDLE_TTL_S`        | `3600`                            | Idle seconds before a Responses conversation closes under the model strategy                                                                                                 |
| `SHIM_DECISIONS_TIMEOUT_S`         | `180`                             | Seconds one classifier decision request may take; past it the answer is 504 `classifier_timeout`                                                                             |
| `SHIM_DM_CHANNEL`                  | `volatile`                        | Session classifier decisions run in: `volatile`, `main`, `session:<uuid>`, a bare UUID, or `title:<title>`; see [Classifier decisions](capabilities.md#classifier-decisions) |
| `SHIM_REPLIES_DIR`                 | `/workspace/replies`              | Reply drop directory                                                                                                                                                         |
| `SHIM_REPLY_WAIT_S`                | `600`                             | Seconds to wait for a reply                                                                                                                                                  |
| `SHIM_API_KEYS`                    | (empty)                           | Comma-separated API keys, each optionally scoped                                                                                                                             |
| `SHIM_WEB_COOKIE`                  | (none)                            | Web session cookie seed for the web channel, `Cookie` header form; one-time seed, the shim renews it; empty means absent                                                     |
| `SHIM_AUTO_MARK_READ`              | `true`                            | Mark shim conversations read after each completed turn; `false` disables marking on both channels                                                                            |
| `SHIM_WEB_API_BASE`                | `https://api.muse.ai`             | Plain-HTTPS gateway base for the web channel                                                                                                                                 |
| `SHIM_WEB_COOKIE_BASE`             | `https://muse.ai`                 | Web session base the cookie derivation talks to                                                                                                                              |
| `SHIM_VM_ID`                       | (none)                            | Optional VM ID override for the Noise tunnel; derived from the session when unset                                                                                            |
| `MUSEGADGET_SDK_TOKEN`             | (none)                            | SDK token, written to the state directory at start                                                                                                                           |
| `MUSEGADGET_STATE_DIR`             | `/var/lib/musegadget`             | State directory                                                                                                                                                              |
| `MUSEGADGET_RUN_AS`                | `gadget`                          | Account that runs gadget commands                                                                                                                                            |

With no `SHIM_API_KEYS` set, the shim is open. Use that mode on
trusted networks only. With keys set, every `/v1/*` request needs a
matching `Authorization: Bearer` header. A missing or wrong key gets
a 403 with `invalid_api_key`. `/healthz` stays open.

A key may carry a scope: `key=model1+model2` limits the key
to those models, and `key=` authorizes nothing. The
default model is named in a scope like any other model;
a scope that excludes it blocks it. A scope name that is
not an exposed model fails startup, as does a duplicate
key-value. A scoped key never reaches a model outside
its scope. A token may contain only letters, digits, and
`-._~/`; whitespace or any other character fails startup.
A client that sends no model gets the single
model its key reaches, or the default model when the key
reaches it.

Example: one key with full access and one key limited to a
declared model. The model name must be declared:

```sh
SHIM_MODEL_SCRATCH=volatile
SHIM_API_KEYS=EXAMPLE-KEY-1,EXAMPLE-KEY-2=scratch
```

### Web channel

`SHIM_WEB_COOKIE` seeds the web credential: the session
cookie of a signed-in web session, in `Cookie` header form.
The shim derives the web token from the cookie at startup,
renews the cookie, and re-derives the token every 12 hours.
The rotated cookie persists in the state directory
(`MUSEGADGET_STATE_DIR`, mode 600), so the seed is a one-time
provisioning step: restarts and container replacement keep
the session alive with no operator action. A changed seed
resets the persisted state, which is the re-seed path when a
cookie dies.

With a cookie set, the web adapter streams thread sessions
live, cancels aborted turns in thread sessions, and marks
sessions seen through its Noise tunnel (the seen route is
VM-local; plain HTTPS answers 404 for it). Marking is on by default
(`SHIM_AUTO_MARK_READ=true`): after each completed turn in
a non-main session, the conversation stops showing as
unread in the app. Set `SHIM_AUTO_MARK_READ=false` to
disable marking entirely, on the web channel and the gadget
channel alike; shim conversations then stay unread until
read in the app. The value is strict: `true` or `false`,
empty means `true`, anything else fails startup naming the
variable. The main chat is never marked, for any value.

A cookie alone also lets the shim start and serve
completions through the web adapter. Without it, chat works
through the gadget adapter and a disconnect only stops the
wait and drops the subscription, as before. See
[Routing](capabilities.md#routing).

`SHIM_WEB_API_BASE` overrides the plain-HTTPS gateway base;
the default is `https://api.muse.ai`. `SHIM_WEB_COOKIE_BASE`
overrides the web session base the derivation talks to; the
default is `https://muse.ai`. `SHIM_VM_ID` is an optional
override for the Noise tunnel VM ID: the derivation resolves
it from the session, so no deployment needs to set it. The
override exists for a hypothetical multi-VM or multi-Muse
user. The shim never logs a credential value. A dead cookie
degrades only the web channel; chat keeps working through
the gadget channel. See
[Authentication](authentication.md#the-web-channel).

Exactly one process owns a cookie at a time. Two refreshers
on the same cookie can rotate against each other and
invalidate the value the other holds. Retire any other
refresher when the shim takes ownership, and never seed the
same cookie into two deployments.

#### Extract the cookie from the browser

The cookie is a credential: anyone holding it holds the web
session. Treat the value like a password. Store it in a
secret manager or a vault, pass it through the environment,
and never commit it, paste it into an issue, or share a
screenshot that shows it.

The session cookie is named `hatch_sess` and lives on the
`.muse.ai` domain. Only that cookie is needed.

1. Sign in to the web app in a desktop browser.
2. Open the developer tools: `F12` or `Ctrl+Shift+I`
   (`Cmd+Option+I` on macOS).
3. Open the cookie store for the site:
   - Chrome and Edge: **Application** tab, then
     **Storage → Cookies**, then the site origin.
   - Firefox: **Storage** tab, then **Cookies**, then the
     site origin.
   - Safari: enable the Develop menu first
     (**Settings → Advanced → Show features for web
     developers**), then **Develop → Show Web Inspector**,
     **Storage** tab, **Cookies**.
4. Find the row named `hatch_sess` on the `.muse.ai`
   domain and copy its value. The cookie is `HttpOnly`, so
   `document.cookie` in the console does not show it; the
   cookie store does.
5. Pass the value to Limen in `Cookie` header form:

   ```sh
   SHIM_WEB_COOKIE='hatch_sess=<value>'
   ```

   Replace `<value>` with the copied value, with no quotes
   or spaces inside it. In a compose or quadlet environment
   block, set the same name and value pair.

The seed only has to be valid once. From the first
derivation on, the shim renews the cookie itself and
persists the rotated value in the state volume. If the
session is revoked or the cookie dies, extract a fresh
value, update `SHIM_WEB_COOKIE`, and restart: the changed
seed resets the persisted state.

## Pairing

Pairing is a one-time step. It registers this container as a Linux
gadget with its own SDK token. The container entrypoint offers a
`pair` mode for this step:

```sh
docker run --rm -it \
  -v /run/dbus:/run/dbus \
  -v limen-state:/var/lib/musegadget \
  -e MUSEGADGET_SDK_TOKEN=mgst_… \
  ghcr.io/streambinder/limen pair
```

The D-Bus mount gives the container the host Bluetooth stack:
pairing happens over Bluetooth LE. If pairing fails, cap the GATT
MTU on the host (`ExchangeMTU = 256` under `[GATT]` in
`/etc/bluetooth/main.conf`) and restart Bluetooth, as the upstream
installer does. On iPhone, pairing needs one more thing the stock
SDK does not provide: the phone reads the Battery Level
characteristic and iOS then requires SMP bonding, which the stock
SDK refuses. The image patches the SDK for the setup window only
(limen#42): the adapter stays pairable and a NoInputNoOutput agent
answers the bond, both removed when setup closes. No separate
`bluetoothctl` agent is needed. Tap "Use current connection" on
the Wi-Fi picker promptly: it times out in about 20 seconds. The SDK token is mandatory and has no default. It
arrives through the environment and the entrypoint stores it in the
state directory with mode 600. Pairing data stays in the state
volume across restarts. Re-pairing is not needed after a redeploy.

For the official pairing guide, read the Linux SDK readme:
<https://github.com/facebookincubator/muse-gadget-sdk/blob/main/linux/README.md>.
Get an SDK token first. Every gadget needs one to pair.

## Client configuration

A client needs three values.

- `baseUrl`: the URL where you expose the shim, with the `/v1`
  path.
- `model`: an exposed model name, or omitted when the
  key reaches one model or the default model. See
  [Models](capabilities.md#models).
- The API key, when `SHIM_API_KEYS` is set, as an
  `Authorization: Bearer` header.
