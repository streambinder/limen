# Limen: the Muse Gadget (Linux Device SDK) service from
# facebookincubator/muse-gadget-sdk, packaged as a container image.
# Built and published to GHCR by the limen push workflow; hosts
# consume the published image and never build it locally.
# The image carries org.opencontainers.image.source, set by the
# workflow from the repository URL, so the package links back here.
# In run mode the entrypoint also starts limen-shim, the Rust
# OpenAI-compatible API on port 8001 in front of the gadget socket.
# The service must run as root inside the container: it owns the command
# socket and drops to the unprivileged gadget account per command via
# --run-as, like the upstream installer (trivy DS-0002, waived in
# /.trivyignore).
# checkov:skip=CKV_DOCKER_3: Must run as root; privileges are dropped to the gadget account per command via --run-as.

# Build stage: compile the Rust shim (native on each arch's builder).
FROM docker.io/library/rust:1-bookworm AS rust-shim
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY crates/shim ./crates/shim
RUN cargo build --release --locked

FROM docker.io/library/debian:bookworm-slim

# Pinned upstream commit of facebookincubator/muse-gadget-sdk.
ARG MUSEGADGET_COMMIT=6a1630e38ee1444b648beea70b02a2ef10bc9ac1

# python3-dbus / python3-gi / python3-cryptography come from the distro,
# exactly like the upstream installer does on Debian/Raspberry Pi OS.
# hadolint ignore=DL3008
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        python3 python3-venv python3-dbus python3-gi python3-cryptography \
        curl ca-certificates \
    && rm -rf /var/lib/apt/lists/*

RUN curl -fsSL "https://github.com/facebookincubator/muse-gadget-sdk/archive/${MUSEGADGET_COMMIT}.tar.gz" -o /tmp/sdk.tgz \
    && mkdir -p /opt/src \
    && tar -xzf /tmp/sdk.tgz -C /opt/src --strip-components=1 \
    && python3 -m venv --system-site-packages /opt/musegadget/venv \
    && /opt/musegadget/venv/bin/pip install --no-cache-dir /opt/src/linux \
    && rm /tmp/sdk.tgz

# Patch: the stock 60s chat timeout (REQUEST_TIMEOUT_S) is far too short
# for real Muse turns; raise it to 30 minutes inside our own image.
# The 256 KiB per-event cap (MAX_CHAT_EVENT_BYTES) is too small too:
# the replay of a long session delivers bigger event lines, and the
# wait dies on them; raise it to 4 MiB inside our own image.
RUN sed -i 's/^REQUEST_TIMEOUT_S = 60$/REQUEST_TIMEOUT_S = 1800/' \
        /opt/musegadget/venv/lib/python3.11/site-packages/musegadget/link_client.py \
    && sed -i 's/^MAX_CHAT_EVENT_BYTES = 256 \* 1024$/MAX_CHAT_EVENT_BYTES = 4 * 1024 * 1024/' \
        /opt/musegadget/venv/lib/python3.11/site-packages/musegadget/link_client.py \
    && grep -n '^REQUEST_TIMEOUT_S' \
        /opt/musegadget/venv/lib/python3.11/site-packages/musegadget/link_client.py \
    && grep -n '^MAX_CHAT_EVENT_BYTES' \
        /opt/musegadget/venv/lib/python3.11/site-packages/musegadget/link_client.py

# Commands Muse runs on this device execute as this unprivileged account.
RUN useradd --create-home --uid 10001 gadget \
    && mkdir -p /run/musegadget /workspace \
    && ln -s /opt/musegadget/venv/bin/musegadget /usr/local/bin/musegadget

# Patch: allow reporting a fixed SSID via MUSEGADGET_REPORT_SSID
# (wired-only hosts have no real SSID; upstream issue 79).
COPY src/limen/patch_network.py /tmp/patch_network.py
RUN python3 /tmp/patch_network.py && rm /tmp/patch_network.py

# Patch: stream replies over POST /chat/subscribe on the local socket
# (the SDK speaks the subscription itself; its socket stays one-shot).
COPY src/limen/patch_subscribe.py /tmp/patch_subscribe.py
RUN python3 /tmp/patch_subscribe.py \
    && grep -n '_local_stream_request\|subscribe_chat' \
        /opt/musegadget/venv/lib/python3.11/site-packages/musegadget/service.py \
    && rm /tmp/patch_subscribe.py

# Patch: carry option widgets through the wait reply, so the shim
# can render them as plain text for API clients (the service never
# rewrites the reply text itself).
COPY src/limen/patch_wait.py /tmp/patch_wait.py
RUN python3 /tmp/patch_wait.py \
    && grep -n '_reply_widgets' \
        /opt/musegadget/venv/lib/python3.11/site-packages/musegadget/service.py \
    && grep -n '_option_widgets' \
        /opt/musegadget/venv/lib/python3.11/site-packages/musegadget/muse_turn.py \
    && rm /tmp/patch_wait.py

# Patch: mark a thread seen on the local socket, so the shim can
# clear the unread state after a turn (best-effort; a 403 when the
# credential lacks the scope is ignored).
COPY src/limen/patch_mark_seen.py /tmp/patch_mark_seen.py
RUN python3 /tmp/patch_mark_seen.py \
    && grep -n '_local_mark_seen' \
        /opt/musegadget/venv/lib/python3.11/site-packages/musegadget/service.py \
    && rm /tmp/patch_mark_seen.py

# Patch: speak text on the local socket, so the shim can serve
# POST /v1/audio/speech. stream_http gains the service parameter
# the gadget voice route needs; the speak op collects the audio.
COPY src/limen/patch_speak.py /tmp/patch_speak.py
RUN python3 /tmp/patch_speak.py \
    && grep -n '_local_speak' \
        /opt/musegadget/venv/lib/python3.11/site-packages/musegadget/service.py \
    && grep -n 'service: str = "daemon"' \
        /opt/musegadget/venv/lib/python3.11/site-packages/musegadget/link_client.py \
    && rm /tmp/patch_speak.py

# Patch: let the phone bond during BLE setup (limen#42). Upstream sets
# the adapter Pairable to False and registers no pairing agent, so the
# iPhone's SMP bonding request dies with "Pairing not supported".
COPY src/limen/patch_ble_pairing.py /tmp/patch_ble_pairing.py
RUN python3 /tmp/patch_ble_pairing.py \
    && grep -n 'class PairingAgent\|"Pairable", dbus.Boolean(True)' \
        /opt/musegadget/venv/lib/python3.11/site-packages/musegadget/ble_server.py \
    && rm /tmp/patch_ble_pairing.py

COPY docker/entrypoint.sh /usr/local/bin/entrypoint.sh
COPY --from=rust-shim /build/target/release/limen-shim /usr/local/bin/limen-shim
RUN chmod +x /usr/local/bin/entrypoint.sh

ENV MUSEGADGET_RUN_AS=gadget \
    PYTHONUNBUFFERED=1

HEALTHCHECK --interval=60s --timeout=10s \
    CMD ["test", "-S", "/run/musegadget/musegadget.sock"]

EXPOSE 8001

VOLUME ["/var/lib/musegadget"]
ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]
CMD ["run"]
