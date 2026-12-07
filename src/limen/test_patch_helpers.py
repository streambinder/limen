"""Shared scaffolding for the patch-script tests.

The patch scripts are tested the same way: a fake package built from
the patch needles, and the real upstream SDK tree copied to a scratch
directory with the patch applied. The helpers live here once so the
test files do not duplicate them.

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


def check_patch_file_applies(
    patch_file: Callable[[str, list[tuple[str, str]]], None], tmp_path: Path
) -> None:
    """Run a patch_file with two replacements and expect both applied."""
    target = tmp_path / "mod.py"
    target.write_text("alpha\nbeta\n", encoding="utf-8")
    patch_file(str(target), [("alpha", "gamma"), ("beta", "delta")])
    assert target.read_text(encoding="utf-8") == "gamma\ndelta\n"


def check_patch_file_rejects_needle_not_exactly_once(
    patch_file: Callable[[str, list[tuple[str, str]]], None], tmp_path: Path, text: str
) -> None:
    """Run a patch_file with a missing or doubled needle and expect it to exit."""
    target = tmp_path / "mod.py"
    target.write_text(text, encoding="utf-8")
    with pytest.raises(SystemExit, match="expected line exactly once"):
        patch_file(str(target), [("alpha", "x")])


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
