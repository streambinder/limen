"""Tests for the limen mark_seen patch script."""

import asyncio
import glob
import json
import sys

import pytest

from limen import patch_mark_seen, test_patch_helpers


def test_patch_file_applies_every_replacement(tmp_path):
    test_patch_helpers.check_patch_file_applies(patch_mark_seen.patch_file, tmp_path)


@pytest.mark.parametrize("text", ["beta\n", "alpha\nalpha\n"])
def test_patch_file_rejects_needle_not_exactly_once(tmp_path, text):
    test_patch_helpers.check_patch_file_rejects_needle_not_exactly_once(
        patch_mark_seen.patch_file, tmp_path, text
    )


def _fake_package(tmp_path):
    package = tmp_path / "musegadget"
    package.mkdir()
    service = "\n".join(needle for needle, _ in patch_mark_seen.SERVICE_PATCHES)
    (package / "service.py").write_text(service + "\n", encoding="utf-8")
    return package


def test_main_patches_package_dir_from_argv(monkeypatch, tmp_path):
    package = _fake_package(tmp_path)
    monkeypatch.setattr(sys, "argv", ["patch_mark_seen.py", str(package)])
    patch_mark_seen.main()
    service_text = (package / "service.py").read_text(encoding="utf-8")
    assert "def _local_mark_seen" in service_text
    assert '"mark_seen"' in service_text
    assert "from musegadget.noise import Header" in service_text
    assert "/api/chat/{thread_id}/seen" in service_text


def test_main_patches_package_dir_from_glob(monkeypatch, tmp_path):
    package = _fake_package(tmp_path)
    monkeypatch.setattr(sys, "argv", ["patch_mark_seen.py"])
    monkeypatch.setattr(glob, "glob", lambda pattern: [str(package)])
    patch_mark_seen.main()
    assert "_local_mark_seen" in (package / "service.py").read_text(encoding="utf-8")


@pytest.mark.parametrize("found", [[], ["one", "two"]])
def test_main_rejects_ambiguous_package_dir(monkeypatch, found):
    test_patch_helpers.check_main_rejects_ambiguous(
        monkeypatch, found, "patch_mark_seen.py", patch_mark_seen.main
    )


# upstream SDK tests


@pytest.fixture(scope="module")
def patched_sdk(tmp_path_factory):
    test_patch_helpers.patch_sdk_tree(tmp_path_factory, "patch_mark_seen.py")
    from musegadget import service

    return service


class _FakeSession:
    registered_at = 1.0

    def __init__(self, reply=None, error=None):
        self.reply = reply if reply is not None else {"ok": True, "status": 200, "response": {}}
        self.error = error
        self.calls = []

    async def request(
        self, method, path, body=b"", *, headers=None, timeout=None, service="daemon"
    ):
        self.calls.append((method, path, body, headers, timeout))
        if self.error is not None:
            raise self.error
        return self.reply

    async def send_chat(self, message, session_id=None):
        return {"ok": True, "status": 200, "response": {"message_id": "note-1"}}


def test_local_mark_seen_posts_thread_id(patched_sdk):
    svc = object.__new__(patched_sdk.Service)
    session = _FakeSession()
    svc._current = session
    result = asyncio.run(svc._local_mark_seen({"op": "mark_seen", "thread_id": "abc-123"}))
    assert result == {"ok": True, "status": 200, "response": {}}
    assert len(session.calls) == 1
    method, path, body, headers, timeout = session.calls[0]
    assert method == "POST"
    assert path == "/api/chat/abc-123/seen"
    assert json.loads(body) == {"thread_id": "abc-123"}
    assert any(h.key == "Content-Type" and h.value == "application/json" for h in headers)
    assert timeout == 30


def test_local_mark_seen_surfaces_denied_status(patched_sdk):
    # A 403 is a reply, not an exception: ok False carries the status.
    svc = object.__new__(patched_sdk.Service)
    session = _FakeSession(reply={"ok": False, "status": 403, "response": "denied"})
    svc._current = session
    result = asyncio.run(svc._local_mark_seen({"op": "mark_seen", "thread_id": "abc-123"}))
    assert result == {"ok": False, "status": 403, "response": "denied"}


def test_local_mark_seen_never_raises(patched_sdk):
    svc = object.__new__(patched_sdk.Service)
    session = _FakeSession(error=ConnectionError("down"))
    svc._current = session
    result = asyncio.run(svc._local_mark_seen({"op": "mark_seen", "thread_id": "abc-123"}))
    assert result["ok"] is False
    assert "ConnectionError" in result["error"]


@pytest.mark.parametrize("thread_id", ["bad id!", "", 7, None])
def test_local_mark_seen_rejects_bad_thread_id(patched_sdk, thread_id):
    svc = object.__new__(patched_sdk.Service)
    session = _FakeSession()
    svc._current = session
    result = asyncio.run(svc._local_mark_seen({"op": "mark_seen", "thread_id": thread_id}))
    assert result == {
        "ok": False,
        "error": "thread_id must be letters, digits and dashes",
    }
    assert session.calls == []


def test_local_mark_seen_needs_a_session(patched_sdk):
    svc = object.__new__(patched_sdk.Service)
    svc._current = None
    result = asyncio.run(svc._local_mark_seen({"op": "mark_seen", "thread_id": "abc-123"}))
    assert result == {"ok": False, "error": "not connected to the Muse"}


def test_local_request_routes_mark_seen_op(patched_sdk):
    svc = object.__new__(patched_sdk.Service)
    session = _FakeSession()
    svc._current = session
    line = json.dumps({"op": "mark_seen", "thread_id": "abc-123"}).encode()
    result = asyncio.run(svc._local_request(line))
    assert result == {"ok": True, "status": 200, "response": {}}
    assert len(session.calls) == 1


def test_local_request_still_sends_plain_messages(patched_sdk):
    # The mark_seen hook must not break the normal turn path.
    svc = object.__new__(patched_sdk.Service)
    session = _FakeSession()
    svc._current = session
    line = json.dumps({"message": "hello", "session_id": "chat-1"}).encode()
    result = asyncio.run(svc._local_request(line))
    assert result == {"ok": True, "status": 200, "response": {"message_id": "note-1"}}
    assert session.calls == []
