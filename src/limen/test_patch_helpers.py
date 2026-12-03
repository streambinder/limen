"""Shared scaffolding for the patch-script tests.

Both patch scripts are tested the same way: a fake package built from
the patch needles, and the real upstream SDK tree copied to a scratch
directory with the patch applied. The helpers live here once so the
two test files do not duplicate them.

The SDK tests need the pinned upstream sources: set MUSEGADGET_SDK_SRC
to the extracted SDK tree (the directory holding linux/src/musegadget)
and they apply the patch to a scratch copy before importing the
patched modules.
"""

import glob
import os
import shutil
import subprocess
import sys
from collections.abc import Callable
from pathlib import Path

import pytest


def evict_musegadget() -> None:
    """Drop imported musegadget modules so a patched copy imports fresh."""
    for name in [
        name for name in sys.modules if name == "musegadget" or name.startswith("musegadget.")
    ]:
        del sys.modules[name]


def patch_sdk_tree(tmp_path_factory: pytest.TempPathFactory, script_name: str) -> None:
    """Copy the SDK tree to a scratch dir and run one patch script on it."""
    sdk_src = os.environ.get("MUSEGADGET_SDK_SRC")
    if not sdk_src:
        pytest.skip("MUSEGADGET_SDK_SRC not set; SDK patch tests skipped")
    root = tmp_path_factory.mktemp("sdk")
    package = root / "musegadget"
    shutil.copytree(Path(sdk_src) / "linux" / "src" / "musegadget", package)
    subprocess.run(
        [sys.executable, str(Path(__file__).resolve().parent / script_name), str(package)],
        check=True,
        capture_output=True,
        text=True,
    )
    sys.path.insert(0, str(root))
    evict_musegadget()


def check_main_rejects_ambiguous(
    monkeypatch: pytest.MonkeyPatch,
    found: list[str],
    argv0: str,
    main: Callable[[], None],
) -> None:
    """Run a patch main() with an ambiguous package dir and expect it to exit."""
    monkeypatch.setattr(sys, "argv", [argv0])
    monkeypatch.setattr(glob, "glob", lambda pattern: found)
    with pytest.raises(SystemExit, match="not found uniquely"):
        main()
