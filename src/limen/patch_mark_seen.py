#!/usr/bin/env python3
"""Build-time patch for musegadget: mark a thread seen on the local socket.

The Muse app notifies on every new message in a conversation, so a
session driven through the shim (for example by Pi) buzzes the
user's phone for each tool-call reply, even though the conversation
is watched elsewhere. The gateway has a mark-seen route
(`POST /api/chat/{thread_id}/seen`, `chat.mark_seen`), but the
service exposes no socket op for it. This patch adds one:

* A socket request with `{"op": "mark_seen", "thread_id": "<uuid>"}
  calls `LinkSession.request` on that route (thread id in the path
  and in the body, as the scope probe calls it) and returns the
  gateway reply (`{"ok": ..., "status": ...}`).
* The op never raises: a bad thread id, a missing session, or a
  gateway failure (notably a 403 when the credential lacks the
  scope) returns `{"ok": false, ...}` instead. The shim calls it
  best-effort after every turn and ignores the outcome.

Fails the build loudly if upstream changes an expected line. An
optional first argument overrides the musegadget package directory
(for tests).
"""

import glob
import sys

SERVICE_PATCHES = [
    (
        """from musegadget.link_client import (
    DEFAULT_MODEL_ID, DEFAULT_MODEL_NAME, MAX_CONCURRENT_INVOKES, DeviceDescription, HttpStreamError,
    LinkSession, Outcome, acknowledgement, check_image, check_model,
)
""",
        """from musegadget.link_client import (
    DEFAULT_MODEL_ID, DEFAULT_MODEL_NAME, MAX_CONCURRENT_INVOKES, DeviceDescription, HttpStreamError,
    LinkSession, Outcome, acknowledgement, check_image, check_model,
)
from musegadget.noise import Header
""",
    ),
    (
        """    async def _local_request(self, line: bytes) -> dict:
        request = json.loads(line)
        message = request.get("message") if isinstance(request, dict) else None
""",
        '''    async def _local_mark_seen(self, request: dict) -> dict:
        """Mark a thread seen: POST /api/chat/{thread_id}/seen.

        Best-effort: any failure (notably a 403 when the credential
        lacks the scope) returns ok False and never raises, so the
        shim can call it after every turn and ignore the outcome.
        """
        thread_id = request.get("thread_id")
        if not isinstance(thread_id, str) or not _SESSION_ID_RE.fullmatch(thread_id):
            return {"ok": False, "error": "thread_id must be letters, digits and dashes"}
        session = self._current
        if session is None or session.registered_at is None:
            return {"ok": False, "error": "not connected to the Muse"}
        try:
            return await session.request(
                "POST",
                f"/api/chat/{thread_id}/seen",
                json.dumps({"thread_id": thread_id}).encode(),
                headers=[Header("Content-Type", "application/json")],
                timeout=30,
            )
        except Exception as exc:
            return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}

    async def _local_request(self, line: bytes) -> dict:
        request = json.loads(line)
        if isinstance(request, dict) and request.get("op") == "mark_seen":
            return await self._local_mark_seen(request)
        message = request.get("message") if isinstance(request, dict) else None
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
    patch_file(f"{package_dirs[0]}/service.py", SERVICE_PATCHES)


if __name__ == "__main__":
    main()
