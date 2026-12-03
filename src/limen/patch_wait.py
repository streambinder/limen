#!/usr/bin/env python3
"""Build-time patch for musegadget: carry option widgets in the wait reply.

The Muse app renders an option widget from the message's ``widgets``
array, but the Linux service drops that array: ``MuseTurn`` keeps
only the reply text, so a client on the OpenAI-compatible API sees
the raw ``[[hatch_widget:...]]`` token as text. This patch carries
the widgets through the wait path only:

* ``muse_turn.Reply`` gains a ``widgets`` field, and ``_update_reply``
  fills it from the message event with ``_option_widgets`` (only
  ``kind == "option"`` widgets with a list of at most eight string
  options survive, as ``{"id", "kind", "options"}`` dicts).
* ``service.send_and_wait`` returns the turn's widgets in ``"widgets"``
  on the settled and the partial replies.

The service never rewrites the reply text: the app still renders
the widgets natively from token plus array, and only the shim
renders them as plain text for API clients.

Fails the build loudly if upstream changes an expected line. An
optional first argument overrides the musegadget package directory
(for tests).
"""

import glob
import sys

TURN_PATCHES = [
    (
        """    message_id: str
    text: str = ""
    streamed: str = ""
    done: bool = False
    bound: bool = False
""",
        """    message_id: str
    text: str = ""
    streamed: str = ""
    done: bool = False
    bound: bool = False
    widgets: tuple[dict, ...] = ()
""",
    ),
    (
        """def _update_reply(reply: Reply, name: str, payload: dict) -> Reply:
    text, streamed, done = reply.text, reply.streamed, reply.done
""",
        '''def _option_widgets(payload: dict) -> tuple[dict, ...]:
    """Option widgets of a message event, normalised for the wait reply.

    Only ``kind == "option"`` widgets with a list of string options
    (at most eight) survive. Each becomes ``{"id", "kind", "options"}``;
    the id comes from ``id`` or ``widget_id`` when it is a string, else
    None. The service carries the widgets only: the shim renders them
    as plain text for API clients.
    """
    widgets = payload.get("widgets")
    if not isinstance(widgets, list):
        return ()
    kept = []
    for widget in widgets:
        if not isinstance(widget, dict) or widget.get("kind") != "option":
            continue
        data = widget.get("data")
        if not isinstance(data, dict):
            continue
        options = data.get("options")
        if not isinstance(options, list) or len(options) > 8:
            continue
        if not all(isinstance(option, str) for option in options):
            continue
        widget_id = widget.get("id") or widget.get("widget_id")
        kept.append({
            "id": widget_id if isinstance(widget_id, str) else None,
            "kind": "option",
            "options": list(options),
        })
    return tuple(kept)


def _update_reply(reply: Reply, name: str, payload: dict) -> Reply:
    text, streamed, done = reply.text, reply.streamed, reply.done
    widgets = reply.widgets
''',
    ),
    (
        """        if name == "delta.message_done" or payload.get("display_text_ready") is not False:
            done = True
""",
        """        if name == "delta.message_done" or payload.get("display_text_ready") is not False:
            done = True
        widgets = _option_widgets(payload) or widgets
""",
    ),
    (
        "    reply = Reply(reply.message_id, text, streamed, done, reply.bound)",
        "    reply = Reply(reply.message_id, text, streamed, done, reply.bound, widgets)",
    ),
]

SERVICE_PATCHES = [
    (
        '                return {**result, "reply": _reply_text(turn)}',
        '                return {**result, "reply": _reply_text(turn), "widgets": _reply_widgets(turn)}',
    ),
    (
        '                    return {**result, "reply": text, "partial": True, "detail": detail}',
        (
            '                    return {**result, "reply": text, "partial": True, "detail": detail,'
            ' "widgets": _reply_widgets(turn)}'
        ),
    ),
    (
        "def _stream_problem(follower: asyncio.Future) -> str:",
        '''def _reply_widgets(turn: MuseTurn) -> list[dict]:
    """Option widgets of the turn's replies, in message order."""
    widgets: list[dict] = []
    for reply in turn.replies.values():
        widgets.extend(reply.widgets)
    return widgets


def _stream_problem(follower: asyncio.Future) -> str:''',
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
    patch_file(f"{package_dirs[0]}/muse_turn.py", TURN_PATCHES)
    patch_file(f"{package_dirs[0]}/service.py", SERVICE_PATCHES)


if __name__ == "__main__":
    main()
