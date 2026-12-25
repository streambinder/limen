"""Tests for the limen wait patch script."""

import asyncio
import glob
import sys

import pytest

from limen import patch_wait, test_patch_helpers


def test_patch_file_applies_every_replacement(tmp_path):
    test_patch_helpers.check_patch_file_applies(patch_wait.patch_file, tmp_path)


@pytest.mark.parametrize("text", ["beta\n", "alpha\nalpha\n"])
def test_patch_file_rejects_needle_not_exactly_once(tmp_path, text):
    test_patch_helpers.check_patch_file_rejects_needle_not_exactly_once(
        patch_wait.patch_file, tmp_path, text
    )


def _fake_package(tmp_path):
    package = tmp_path / "musegadget"
    package.mkdir()
    turn = "\n".join(needle for needle, _ in patch_wait.TURN_PATCHES)
    service = "\n".join(needle for needle, _ in patch_wait.SERVICE_PATCHES)
    (package / "muse_turn.py").write_text(turn + "\n", encoding="utf-8")
    (package / "service.py").write_text(service + "\n", encoding="utf-8")
    return package


def test_main_patches_package_dir_from_argv(monkeypatch, tmp_path):
    package = _fake_package(tmp_path)
    monkeypatch.setattr(sys, "argv", ["patch_wait.py", str(package)])
    patch_wait.main()
    turn_text = (package / "muse_turn.py").read_text(encoding="utf-8")
    service_text = (package / "service.py").read_text(encoding="utf-8")
    assert "def _option_widgets" in turn_text
    assert "widgets: tuple[dict, ...] = ()" in turn_text
    assert "widgets = reply.widgets" in turn_text
    assert "def _reply_widgets" in service_text
    assert '"widgets": _reply_widgets(turn)' in service_text


def test_main_patches_package_dir_from_glob(monkeypatch, tmp_path):
    package = _fake_package(tmp_path)
    monkeypatch.setattr(sys, "argv", ["patch_wait.py"])
    monkeypatch.setattr(glob, "glob", lambda pattern: [str(package)])
    patch_wait.main()
    assert "_reply_widgets" in (package / "service.py").read_text(encoding="utf-8")


@pytest.mark.parametrize("found", [[], ["one", "two"]])
def test_main_rejects_ambiguous_package_dir(monkeypatch, found):
    test_patch_helpers.check_main_rejects_ambiguous(
        monkeypatch, found, "patch_wait.py", patch_wait.main
    )


# upstream SDK tests


@pytest.fixture(scope="module")
def patched_sdk(tmp_path_factory):
    test_patch_helpers.patch_sdk_tree(tmp_path_factory, "patch_wait.py")
    from musegadget import muse_turn, service

    return muse_turn, service


def _widget(widget_id="widget-1", options=("Yes, repair it", "Wait, talk first")):
    return {
        "id": widget_id,
        "kind": "option",
        "data": {"options": list(options)},
    }


def test_option_widgets_keeps_options_only(patched_sdk):
    muse_turn, _ = patched_sdk
    payload = {"widgets": [_widget(), {"kind": "html", "data": {}}]}
    assert muse_turn._option_widgets(payload) == (
        {"id": "widget-1", "kind": "option", "options": ["Yes, repair it", "Wait, talk first"]},
    )


def test_option_widgets_reads_widget_id_and_drops_bad_shapes(patched_sdk):
    muse_turn, _ = patched_sdk
    assert muse_turn._option_widgets(
        {"widgets": [{"widget_id": "w2", "kind": "option", "data": {"options": []}}]}
    ) == ({"id": "w2", "kind": "option", "options": []},)
    assert muse_turn._option_widgets(
        {"widgets": [{"id": 7, "kind": "option", "data": {"options": ["a"]}}]}
    ) == ({"id": None, "kind": "option", "options": ["a"]},)
    assert muse_turn._option_widgets({"widgets": "nope"}) == ()
    assert muse_turn._option_widgets({}) == ()
    assert (
        muse_turn._option_widgets({"widgets": [{"kind": "option", "data": {"options": ["a", 1]}}]})
        == ()
    )
    assert (
        muse_turn._option_widgets({"widgets": [{"kind": "option", "data": {"options": ["x"] * 9}}]})
        == ()
    )
    assert muse_turn._option_widgets({"widgets": [{"kind": "option"}]}) == ()


def test_update_reply_carries_widgets_and_keeps_them(patched_sdk):
    muse_turn, _ = patched_sdk
    reply = muse_turn.Reply("m1")
    payload = {
        "display_text": "Pick: [[hatch_widget:widget-1]]",
        "widgets": [_widget()],
    }
    reply = muse_turn._update_reply(reply, "message.assistant", payload)
    assert reply.done
    assert reply.widgets == (
        {"id": "widget-1", "kind": "option", "options": ["Yes, repair it", "Wait, talk first"]},
    )
    reply = muse_turn._update_reply(reply, "delta.text_append", {"text": "more"})
    assert reply.widgets == (
        {"id": "widget-1", "kind": "option", "options": ["Yes, repair it", "Wait, talk first"]},
    )
    stale = {"display_text": "stale", "widgets": [_widget("stale", ("No",))]}
    reply = muse_turn._update_reply(reply, "delta.message_done", stale)
    assert reply.widgets[0]["id"] == "widget-1"
    row = {"display_text": "Pick again", "widgets": [_widget("widget-2", ("Go",))]}
    reply = muse_turn._update_reply(reply, "message.assistant", row)
    assert reply.widgets == ({"id": "widget-2", "kind": "option", "options": ["Go"]},)


def test_reply_defaults_to_no_widgets(patched_sdk):
    muse_turn, _ = patched_sdk
    assert muse_turn.Reply("m1").widgets == ()


def test_reply_widgets_flattens_in_order(patched_sdk):
    _, service = patched_sdk
    from types import SimpleNamespace

    turn = SimpleNamespace(
        replies={
            "m1": SimpleNamespace(widgets=({"id": "a", "kind": "option", "options": ["x"]},)),
            "m2": SimpleNamespace(widgets=()),
        }
    )
    assert service._reply_widgets(turn) == [{"id": "a", "kind": "option", "options": ["x"]}]


class _WaitFakeSession:
    def __init__(self, settle=True):
        self.settle = settle

    async def subscribe_chat(self, session_id=None, opened=None):
        if opened is not None:
            opened.set()
        yield {
            "type": "event",
            "seq": 1,
            "event": "message.user",
            "payload": {"message_id": "note-1"},
        }
        yield {
            "type": "event",
            "seq": 2,
            "event": "message.assistant",
            "payload": {
                "message_id": "a1",
                "parent_message_id": "note-1",
                "display_text": "Pick: [[hatch_widget:widget-1]]",
                "widgets": [_widget()],
            },
        }
        if self.settle:
            await asyncio.sleep(3.5)

    async def send_chat(self, message, session_id=None):
        return {"ok": True, "status": 200, "response": {"message_id": "note-1"}}


def test_send_and_wait_returns_widgets_when_settled(patched_sdk):
    _, service = patched_sdk

    async def send():
        return {"ok": True, "status": 200, "response": {"message_id": "note-1"}}

    result = asyncio.run(service.send_and_wait(_WaitFakeSession(settle=True), send, None, 10))
    assert result["reply"] == "Pick: [[hatch_widget:widget-1]]"
    assert result["widgets"] == [
        {"id": "widget-1", "kind": "option", "options": ["Yes, repair it", "Wait, talk first"]}
    ]
    assert "partial" not in result


def test_send_and_wait_returns_widgets_when_partial(patched_sdk):
    _, service = patched_sdk

    async def send():
        return {"ok": True, "status": 200, "response": {"message_id": "note-1"}}

    result = asyncio.run(service.send_and_wait(_WaitFakeSession(settle=False), send, None, 10))
    assert result["reply"] == "Pick: [[hatch_widget:widget-1]]"
    assert result["partial"] is True
    assert result["widgets"] == [
        {"id": "widget-1", "kind": "option", "options": ["Yes, repair it", "Wait, talk first"]}
    ]
