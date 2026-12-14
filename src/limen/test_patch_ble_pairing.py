"""Tests for the limen BLE pairing patch script."""

import glob
import sys

import pytest

from limen import patch_ble_pairing, test_patch_helpers


def test_patch_file_applies_every_replacement(tmp_path):
    test_patch_helpers.check_patch_file_applies(patch_ble_pairing.patch_file, tmp_path)


def test_patch_file_missing_needle_exits(tmp_path):
    target = tmp_path / "mod.py"
    target.write_text("alpha\n", encoding="utf-8")
    with pytest.raises(SystemExit, match="expected line not found"):
        patch_ble_pairing.patch_file(str(target), [("absent", "x")])


def _fake_package(tmp_path):
    package = tmp_path / "musegadget"
    package.mkdir()
    ble_server = "\n".join(needle for needle, _ in patch_ble_pairing.BLE_PATCHES)
    (package / "ble_server.py").write_text(ble_server + "\n", encoding="utf-8")
    return package


def test_main_patches_package_dir_from_argv(monkeypatch, tmp_path):
    package = _fake_package(tmp_path)
    monkeypatch.setattr(sys, "argv", ["patch_ble_pairing.py", str(package)])
    patch_ble_pairing.main()
    ble_text = (package / "ble_server.py").read_text(encoding="utf-8")
    assert "class PairingAgent" in ble_text
    assert "class Rejected" in ble_text
    assert '"Pairable", dbus.Boolean(True)' in ble_text
    assert 'RegisterAgent(AGENT_PATH, "NoInputNoOutput")' in ble_text
    assert "RequestDefaultAgent(AGENT_PATH)" in ble_text
    assert "UnregisterAgent(AGENT_PATH)" in ble_text
    assert "dbus.Boolean(False)" not in ble_text


def test_main_patches_package_dir_from_glob(monkeypatch, tmp_path):
    package = _fake_package(tmp_path)
    monkeypatch.setattr(sys, "argv", ["patch_ble_pairing.py"])
    monkeypatch.setattr(glob, "glob", lambda pattern: [str(package)])
    patch_ble_pairing.main()
    assert "class PairingAgent" in (package / "ble_server.py").read_text(encoding="utf-8")


@pytest.mark.parametrize("found", [[], ["one", "two"]])
def test_main_rejects_ambiguous_package_dir(monkeypatch, found):
    test_patch_helpers.check_main_rejects_ambiguous(
        monkeypatch, found, "patch_ble_pairing.py", patch_ble_pairing.main
    )


# upstream SDK tests


@pytest.fixture(scope="module")
def patched_sdk(tmp_path_factory):
    test_patch_helpers.patch_sdk_tree(tmp_path_factory, "patch_ble_pairing.py")
    from musegadget import ble_server

    return ble_server


def test_patched_agent_implements_agent1_methods(patched_sdk):
    methods = dir(patched_sdk.PairingAgent)
    for expected in (
        "Release",
        "RequestPinCode",
        "DisplayPinCode",
        "RequestPasskey",
        "DisplayPasskey",
        "RequestConfirmation",
        "RequestAuthorization",
        "AuthorizeService",
        "Cancel",
    ):
        assert expected in methods


def test_patched_agent_rejects_input_methods(patched_sdk):
    agent = patched_sdk.PairingAgent.__new__(patched_sdk.PairingAgent)
    with pytest.raises(patched_sdk.Rejected):
        agent.RequestPinCode("/org/bluez/hci0/dev_AA_BB")
    with pytest.raises(patched_sdk.Rejected):
        agent.RequestPasskey("/org/bluez/hci0/dev_AA_BB")


def test_patched_server_starts_unpaired(patched_sdk):
    server = patched_sdk.BleServer("MuseGadget000000", lambda packet: None, lambda: None)
    assert server._agent is None
