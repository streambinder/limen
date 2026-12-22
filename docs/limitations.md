# Limitations

- **Live thread deltas need the web credential.** The gadget
  subscription emits `delta.*` events only for turns in the
  primary session (upstream issue
  [#330](https://github.com/facebookincubator/muse-gadget-sdk/issues/330)
  records the discussion). A per-session web subscription emits
  live deltas for thread sessions, including gadget-sent turns.
  Without a web credential a thread turn answers through the wait
  path instead of streaming.
- **API-injected turns are obeyed unreliably.** The receiving agent
  can tell that an injected turn does not come from the owner's
  device. A turn injected through the API may be refused. Do not
  rely on injected turns for unattended work.
- **Some gateway routes refuse device credentials.** `sessions.list`
  and `session.start` return 403 for the device credential. Use a
  fresh session UUID instead. The gateway creates the session on
  first use. Volatile and title models need a configured web
  credential for the session lifecycle; without one they fail
  with an explicit missing-credential error.
- **Archived volatile sessions are invisible.** The session list
  excludes archived sessions, so an archived volatile session
  cannot be enumerated or audited later. It is clutter on the
  server and nothing else. The `delete` close strategy removes
  the session entirely. An active orphan from either strategy
  stays visible under its volatile title prefix, and the hourly
  sweep removes it after one hour.
- **One wait per session at a time.** The service holds a
  per-session lock. A second concurrent wait on the same session is
  rejected. The shim falls back to the drop path in that case.
- **The wait caps at 600 seconds.** The service limit is 600
  seconds. The shim default matches it. A turn that runs longer
  returns a partial reply or no reply. A streaming drain caps at
  the same bound: a dead or archived session ends the stream with
  an error instead of hanging.
- **An idle streaming connection can be dropped.** A proxy or load
  balancer between the client and the shim can close an idle SSE
  connection. Real turns complete well before that. A long wait on
  a thread session can still hit the limit. The client then sees a
  dropped connection, not an error payload.
- **The reply drop is a fallback only.** It requires the agent to
  write a file on the gadget. It depends on the agent reading the
  note and obeying it. The wait path is the streaming fallback;
  the drop runs only when the wait yields nothing.
- **The web protocol is reverse-engineered.** The gateway protocol
  is undocumented. The web client reimplements it from the web
  bundle. It can break silently when the bundle changes.
  Tool and function calling are unmapped. Only text chat is
  covered.
- **Docker Desktop on Windows cannot pair.** Its Linux VM has no
  system D-Bus socket and no Bluetooth radio passed through, so the
  BLE server never starts. Starting a D-Bus daemon inside the
  container creates the socket but changes nothing: there is still
  no adapter behind it. Run Docker Engine natively inside WSL2
  instead, with the Bluetooth adapter attached through usbipd-win
  and BlueZ running in the WSL distro, and mount the D-Bus socket
  as in [Pairing](configuration.md#pairing). Verified on real
  hardware in issue
  [#42](https://github.com/streambinder/limen/issues/42). After
  pairing, the state volume can move to the Docker Desktop daemon
  for normal use: the gadget re-registers and keeps working.
- **Responses IDs do not survive a restart.** The
  conversation map lives in memory. After a restart,
  an earlier conversation or response ID answers a
  named 404 and the client creates a new
  conversation. A volatile session left behind
  closes through the hourly sweep. Usage counts on
  responses report zero: the backend reports no
  token counts. Conversation item listing and
  response retrieval endpoints are not served;
  create, read, and delete conversation plus create
  response cover chaining. A conversation on a
  session, title, or default model shares that
  session transcript with other surfaces.
- **Video jobs do not survive a restart.** The job
  store lives in memory, bounded by active, record,
  and byte caps. A job keeps its bytes for 48 hours
  from creation; after a restart or past retention
  an earlier job ID answers a named 404 and the
  client creates a new job. `seconds` and `size`
  are requests conveyed in the prompt, not
  guarantees, and `progress` reports coarse steps
  only. Thumbnail and spritesheet variants, remix,
  edits, and extensions are not served.
- **Classifier probabilities are not calibrated.**
  `POST /v1/decisions` probabilities are
  model-reported estimates. Confidence is the
  probability of the winning label or level, not a
  correctness guarantee. Latency is seconds-scale.
  The same request can answer differently on a
  repeat, questions in one request are judged
  jointly and not in isolation, and state text can
  attempt to steer the judgment. Media in the state
  and the `box` and `multi_choice` question types
  are a named 400. Usage counts report zero. A
  caller that needs decision-model speed or
  calibration keeps a decision model and cascades.
  On a shared `SHIM_DM_CHANNEL` session the state
  stays in that transcript; the default volatile
  channel deletes its session after each request.
