"""Tests for the limen speak patch script."""

import asyncio
import base64
import glob
import json
import sys
from contextlib import asynccontextmanager
from types import SimpleNamespace

import pytest

from limen import patch_speak, test_patch_helpers


def test_patch_file_applies_every_replacement(tmp_path):
    test_patch_helpers.check_patch_file_applies(patch_speak.patch_file, tmp_path)


@pytest.mark.parametrize("text", ["beta\n", "alpha\nalpha\n"])
def test_patch_file_rejects_needle_not_exactly_once(tmp_path, text):
    test_patch_helpers.check_patch_file_rejects_needle_not_exactly_once(
        patch_speak.patch_file, tmp_path, text
    )


def _fake_package(tmp_path):
    package = tmp_path / "musegadget"
    package.mkdir()
    link_client = "\n".join(needle for needle, _ in patch_speak.LINK_CLIENT_PATCHES)
    (package / "link_client.py").write_text(link_client + "\n", encoding="utf-8")
    service = "\n".join(needle for needle, _ in patch_speak.SERVICE_PATCHES)
    (package / "service.py").write_text(service + "\n", encoding="utf-8")
    return package


def test_main_patches_package_dir_from_argv(monkeypatch, tmp_path):
    package = _fake_package(tmp_path)
    monkeypatch.setattr(sys, "argv", ["patch_speak.py", str(package)])
    patch_speak.main()
    service_text = (package / "service.py").read_text(encoding="utf-8")
    assert "def _local_speak" in service_text
    assert '"/api/gadget/voice/speak"' in service_text
    assert 'service="gadget"' in service_text
    link_text = (package / "link_client.py").read_text(encoding="utf-8")
    assert 'service: str = "daemon"' in link_text
    assert "service=service" in link_text


def test_main_patches_package_dir_from_glob(monkeypatch, tmp_path):
    package = _fake_package(tmp_path)
    monkeypatch.setattr(sys, "argv", ["patch_speak.py"])
    monkeypatch.setattr(glob, "glob", lambda pattern: [str(package)])
    patch_speak.main()
    assert "_local_speak" in (package / "service.py").read_text(encoding="utf-8")


@pytest.mark.parametrize("found", [[], ["one", "two"]])
def test_main_rejects_ambiguous_package_dir(monkeypatch, found):
    test_patch_helpers.check_main_rejects_ambiguous(
        monkeypatch, found, "patch_speak.py", patch_speak.main
    )


# upstream SDK tests


@pytest.fixture(scope="module")
def patched_sdk(tmp_path_factory):
    test_patch_helpers.patch_sdk_tree(tmp_path_factory, "patch_speak.py")
    from musegadget import service

    return service


class _FakeStream:
    def __init__(self, status=200, chunks=(b"audio-", b"bytes"), headers=()):
        self.status = status
        self.headers = list(headers)
        self._chunks = list(chunks)

    def __aiter__(self):
        return self

    async def __anext__(self):
        if not self._chunks:
            raise StopAsyncIteration
        return self._chunks.pop(0)


class _FakeSession:
    registered_at = 1.0

    def __init__(self, stream=None, error=None):
        self.stream = stream if stream is not None else _FakeStream()
        self.error = error
        self.calls = []

    @asynccontextmanager
    async def stream_http(
        self, method, path, body=b"", *, headers=(), max_buffer_bytes=None, service="daemon"
    ):
        self.calls.append((method, path, body, headers, max_buffer_bytes, service))
        if self.error is not None:
            raise self.error
        yield self.stream

    async def send_chat(self, message, session_id=None):
        return {"ok": True, "status": 200, "response": {"message_id": "note-1"}}


def _service(patched_sdk, session):
    svc = object.__new__(patched_sdk.Service)
    svc._current = session
    svc._owner_unchanged = lambda: True
    return svc


def test_local_speak_collects_mp3(patched_sdk):
    header = SimpleNamespace(key="Content-Type", value="audio/mpeg")
    session = _FakeSession(stream=_FakeStream(headers=[header]))
    svc = _service(patched_sdk, session)
    result = asyncio.run(svc._local_speak({"op": "speak", "text": "hello"}))
    assert result == {
        "ok": True,
        "audio_base64": base64.b64encode(b"audio-bytes").decode(),
        "content_type": "audio/mpeg",
    }
    assert len(session.calls) == 1
    method, path, body, headers, max_buffer, service = session.calls[0]
    assert method == "POST"
    assert path == "/api/gadget/voice/speak"
    assert json.loads(body) == {"text": "hello", "format": "mp3", "stream": True}
    assert any(h.key == "Content-Type" and h.value == "application/json" for h in headers)
    assert max_buffer == patched_sdk.MAX_SPEAK_AUDIO_BYTES
    assert service == "gadget"


def test_local_speak_pcm16_fallback_content_type(patched_sdk):
    session = _FakeSession()
    svc = _service(patched_sdk, session)
    result = asyncio.run(svc._local_speak({"op": "speak", "text": "hi", "format": "pcm16"}))
    assert result["ok"] is True
    assert result["content_type"] == "audio/L16;rate=24000;channels=1"
    assert json.loads(session.calls[0][2])["format"] == "pcm16"


def test_local_speak_surfaces_refusal_status(patched_sdk):
    session = _FakeSession(stream=_FakeStream(status=403, chunks=()))
    svc = _service(patched_sdk, session)
    result = asyncio.run(svc._local_speak({"op": "speak", "text": "hello"}))
    assert result == {"ok": False, "status": 403, "error": "speak refused with status 403"}


def test_local_speak_rejects_empty_audio(patched_sdk):
    session = _FakeSession(stream=_FakeStream(chunks=()))
    svc = _service(patched_sdk, session)
    result = asyncio.run(svc._local_speak({"op": "speak", "text": "hello"}))
    assert result == {"ok": False, "error": "speak returned no audio"}


def test_local_speak_bounds_audio(patched_sdk, monkeypatch):
    monkeypatch.setattr(patched_sdk, "MAX_SPEAK_AUDIO_BYTES", 4)
    session = _FakeSession(stream=_FakeStream(chunks=(b"12345",)))
    svc = _service(patched_sdk, session)
    result = asyncio.run(svc._local_speak({"op": "speak", "text": "hello"}))
    assert result["ok"] is False
    assert "exceeds" in result["error"]


def test_local_speak_never_raises(patched_sdk):
    session = _FakeSession(error=ConnectionError("down"))
    svc = _service(patched_sdk, session)
    result = asyncio.run(svc._local_speak({"op": "speak", "text": "hello"}))
    assert result["ok"] is False
    assert "ConnectionError" in result["error"]


@pytest.mark.parametrize("text", ["", "   ", 7, None])
def test_local_speak_rejects_bad_text(patched_sdk, text):
    session = _FakeSession()
    svc = _service(patched_sdk, session)
    result = asyncio.run(svc._local_speak({"op": "speak", "text": text}))
    assert result == {"ok": False, "error": "text must be a non-empty string"}
    assert session.calls == []


@pytest.mark.parametrize("audio_format", ["opus", "", 7, None])
def test_local_speak_rejects_bad_format(patched_sdk, audio_format):
    session = _FakeSession()
    svc = _service(patched_sdk, session)
    result = asyncio.run(svc._local_speak({"op": "speak", "text": "hello", "format": audio_format}))
    assert result == {"ok": False, "error": "format must be mp3 or pcm16"}
    assert session.calls == []


def test_local_speak_needs_a_session(patched_sdk):
    svc = object.__new__(patched_sdk.Service)
    svc._current = None
    result = asyncio.run(svc._local_speak({"op": "speak", "text": "hello"}))
    assert result == {"ok": False, "error": "not connected to the Muse"}


def test_local_request_routes_speak_op(patched_sdk):
    session = _FakeSession()
    svc = _service(patched_sdk, session)
    line = json.dumps({"op": "speak", "text": "hello"}).encode()
    result = asyncio.run(svc._local_request(line))
    assert result["ok"] is True
    assert len(session.calls) == 1


def test_local_request_still_sends_plain_messages(patched_sdk):
    # The speak hook must not break the normal turn path.
    session = _FakeSession()
    svc = _service(patched_sdk, session)
    line = json.dumps({"message": "hello", "session_id": "chat-1"}).encode()
    result = asyncio.run(svc._local_request(line))
    assert result == {"ok": True, "status": 200, "response": {"message_id": "note-1"}}
    assert session.calls == []


class _FakeTransport:
    def __init__(self):
        self.requests = []
        self.resets = []

    def encrypt_http_request(self, method, path, body, *, service="daemon", headers=()):
        self.requests.append((method, path, body, service))
        return SimpleNamespace(stream_id=7)

    def encrypt_reset(self, stream_id, *, service="daemon", reason=""):
        self.resets.append((stream_id, service, reason))
        return []


def _link_session(link_client, ended):
    session = object.__new__(link_client.LinkSession)
    session._running = True
    session._transport = _FakeTransport()
    session._streams = {}
    sends = []

    async def send_complete(encrypt):
        sends.append(encrypt())
        if len(sends) == 1:
            stream = session._streams[7]
            stream.status = 200
            stream.ended = ended
            stream.ready.set_result(None)

    session._send_complete = send_complete
    return session


def test_stream_http_passes_service_to_transport(patched_sdk):
    from musegadget import link_client

    async def run():
        session = _link_session(link_client, ended=True)
        async with session.stream_http(
            "POST", "/api/gadget/voice/speak", b"{}", service="gadget"
        ) as stream:
            assert stream.status == 200
        return session

    session = asyncio.run(run())
    assert session._transport.requests == [("POST", "/api/gadget/voice/speak", b"{}", "gadget")]
    assert session._transport.resets == []


def test_stream_http_defaults_to_daemon_and_resets_with_service(patched_sdk):
    from musegadget import link_client

    async def run():
        session = _link_session(link_client, ended=False)
        async with session.stream_http("GET", "/chat/subscribe"):
            pass
        return session

    session = asyncio.run(run())
    assert session._transport.requests == [("GET", "/chat/subscribe", b"", "daemon")]
    assert session._transport.resets == [(7, "daemon", "consumer closed")]


def test_stream_http_reset_carries_gadget_service(patched_sdk):
    from musegadget import link_client

    async def run():
        session = _link_session(link_client, ended=False)
        async with session.stream_http("POST", "/api/gadget/voice/speak", b"{}", service="gadget"):
            pass
        return session

    session = asyncio.run(run())
    assert session._transport.resets == [(7, "gadget", "consumer closed")]
