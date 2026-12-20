#!/usr/bin/env python3
"""Build-time patch for musegadget: speak text on the local socket.

The Gadget API speaks text with `POST /api/gadget/voice/speak` on
the Noise service "gadget" (proven live: body
`{"text": ..., "format": "mp3"|"pcm16", "stream": true}` answers
an audio stream, and the text reaches no chat). The SDK cannot
call it today: `LinkSession.request` buffers and JSON-decodes, so
binary audio does not survive it, and `stream_http` has no service
parameter, so it always addresses the daemon service. This patch:

* Gives `stream_http` a `service` parameter, passed to
  `encrypt_http_request` and to the reset frame when the consumer
  closes early. The default stays "daemon", so existing callers
  keep their exact behaviour.
* Adds a socket op `{"op": "speak", "text": ..., "format":
  "mp3"|"pcm16"}` to the service. It streams the speak route on
  the gadget service, collects the audio bounded, and answers one
  line: `{"ok": true, "audio_base64": ..., "content_type": ...}`.
  A gateway refusal carries its status, a failure its error; the
  op never raises.

Applied after patch_mark_seen in the image build. The dispatch
anchor is the `_local_request` head, which both the pristine and
the mark_seen-patched service carry exactly once, so the patch
also applies on its own. Fails the build loudly if upstream
changes an expected line. An optional first argument overrides
the musegadget package directory (for tests).
"""

import glob
import sys

LINK_CLIENT_PATCHES = [
    (
        """        self, method: str, path: str, body: bytes = b"", *, headers: Sequence[Header] = (),
        max_buffer_bytes: int = MAX_STREAM_BUFFER_BYTES,
""",
        """        self, method: str, path: str, body: bytes = b"", *, headers: Sequence[Header] = (),
        max_buffer_bytes: int = MAX_STREAM_BUFFER_BYTES, service: str = "daemon",
""",
    ),
    (
        """            encrypted = self._transport.encrypt_http_request(
                method, path, body, headers=self._http_headers(headers),
            )
""",
        """            encrypted = self._transport.encrypt_http_request(
                method, path, body, service=service, headers=self._http_headers(headers),
            )
""",
    ),
    (
        "                    await self._reset_stream(stream_id)\n",
        "                    await self._reset_stream(stream_id, service)\n",
    ),
    (
        "    async def _reset_stream(self, stream_id: int) -> None:\n",
        '    async def _reset_stream(self, stream_id: int, service: str = "daemon") -> None:\n',
    ),
    (
        '                lambda: self._transport.encrypt_reset(stream_id, reason="consumer closed"),\n',
        (
            "                lambda: self._transport.encrypt_reset(\n"
            '                    stream_id, service=service, reason="consumer closed"),\n'
        ),
    ),
]

SERVICE_PATCHES = [
    (
        "MAX_LOCAL_REQUEST = 4 * 1024 * 1024  # room for a 2 MiB image in base64\n",
        (
            "MAX_LOCAL_REQUEST = 4 * 1024 * 1024  # room for a 2 MiB image in base64\n"
            "MAX_SPEAK_AUDIO_BYTES = 16 * 1024 * 1024  # collected speak audio cap\n"
        ),
    ),
    (
        """    async def _local_request(self, line: bytes) -> dict:
        request = json.loads(line)
""",
        '''    async def _local_speak(self, request: dict) -> dict:
        """Speak text: POST /api/gadget/voice/speak on the gadget service.

        The text reaches no chat. The audio stream is collected
        bounded and returned base64 in the one-line reply. A
        gateway refusal carries its status and a failure its
        error; the op never raises.
        """
        from musegadget.noise import Header

        text = request.get("text")
        if not isinstance(text, str) or not text.strip():
            return {"ok": False, "error": "text must be a non-empty string"}
        audio_format = request.get("format", "mp3")
        if audio_format not in ("mp3", "pcm16"):
            return {"ok": False, "error": "format must be mp3 or pcm16"}
        session = self._routable()
        if session is None:
            return {"ok": False, "error": "not connected to the Muse"}
        body = json.dumps(
            {"text": text, "format": audio_format, "stream": True}).encode()

        async def collect() -> dict:
            async with session.stream_http(
                    "POST", "/api/gadget/voice/speak", body,
                    headers=[Header("Content-Type", "application/json")],
                    max_buffer_bytes=MAX_SPEAK_AUDIO_BYTES,
                    service="gadget") as stream:
                if not 200 <= stream.status < 300:
                    return {"ok": False, "status": stream.status,
                            "error": f"speak refused with status {stream.status}"}
                audio = bytearray()
                async for chunk in stream:
                    audio.extend(chunk)
                    if len(audio) > MAX_SPEAK_AUDIO_BYTES:
                        return {"ok": False,
                                "error": "speak audio exceeds "
                                         f"{MAX_SPEAK_AUDIO_BYTES // (1024 * 1024)} MiB"}
                if not audio:
                    return {"ok": False, "error": "speak returned no audio"}
                content_type = next(
                    (header.value for header in stream.headers
                     if header.key.lower() == "content-type"),
                    "audio/mpeg" if audio_format == "mp3"
                    else "audio/L16;rate=24000;channels=1")
                return {"ok": True,
                        "audio_base64": base64.b64encode(bytes(audio)).decode(),
                        "content_type": content_type}

        try:
            return await asyncio.wait_for(collect(), MAX_WAIT_S)
        except Exception as exc:
            return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}

    async def _local_request(self, line: bytes) -> dict:
        request = json.loads(line)
        if isinstance(request, dict) and request.get("op") == "speak":
            return await self._local_speak(request)
''',
    ),
]


def patch_file(path: str, patches: list[tuple[str, str]]) -> None:
    with open(path, encoding="utf-8") as handle:
        text = handle.read()
    for needle, replacement in patches:
        if text.count(needle) != 1:
            sys.exit(
                f"{path}: expected line exactly once, found {text.count(needle)}; "
                "upstream changed, patch needs review"
            )
        text = text.replace(needle, replacement, 1)
    with open(path, "w", encoding="utf-8") as handle:
        handle.write(text)
    print(f"patched {path}")


def main() -> None:
    if len(sys.argv) > 1:
        package_dirs = [sys.argv[1]]
    else:
        package_dirs = glob.glob("/opt/musegadget/venv/lib/python3.*/site-packages/musegadget")
    if len(package_dirs) != 1:
        sys.exit(f"musegadget package dir not found uniquely: {package_dirs}")
    patch_file(f"{package_dirs[0]}/link_client.py", LINK_CLIENT_PATCHES)
    patch_file(f"{package_dirs[0]}/service.py", SERVICE_PATCHES)


if __name__ == "__main__":
    main()
