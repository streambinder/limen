#!/usr/bin/env python3
"""Build-time patch for musegadget: let the phone bond during BLE setup.

Upstream's BleServer sets the adapter ``Pairable`` to False while setup
is open. The iPhone Muse app then fails to pair: the host reads the
phone's Battery Level characteristic, iOS requires SMP bonding, and
BlueZ refuses the bond with "Pairing not supported" (limen#42). The
fix has two halves, and neither works alone:

* set ``Pairable`` to True while setup is open. _teardown already
  restores the saved value, so the window ends with setup.
* register a NoInputNoOutput agent for the same window. BlueZ needs
  an agent to answer a pairing request at all; the SDK registers
  none, so even a pairable adapter leaves the request unanswered.
  NoInputNoOutput means Just Works: no PIN, no confirmation. The
  bond only encrypts the setup link; the app-level ECDH exchange
  still gates the credentials. This matches the ESP32 side, which
  already bonds Just Works.

Registration failure fails the build of the pairing flow loudly:
without an agent the setup window cannot pair, so opening it
anyway would waste the user's ten minutes.

Fails the build loudly if upstream changes an expected line. An
optional first argument overrides the musegadget package directory
(for tests).
"""

import glob
import sys

AGENT_CLASS = '''class Rejected(dbus.exceptions.DBusException):
    """A pairing step the NoInputNoOutput agent cannot answer."""

    _dbus_error_name = "org.bluez.Error.Rejected"


class PairingAgent(dbus.service.Object):
    """BlueZ agent for setup pairing: Just Works, no input, no output.

    BlueZ needs a registered agent to answer a pairing request at all.
    With NoInputNoOutput the pairing method is Just Works, so the phone
    never asks for a PIN or a confirmation; the methods that would need
    input reject, the ones that only authorize accept. The agent lives
    only while BleServer runs: it is registered in run() and removed in
    _teardown(), so no pairing stays possible after setup closes.
    """

    def __init__(self, bus: dbus.SystemBus) -> None:
        super().__init__(bus, AGENT_PATH)

    @dbus.service.method(AGENT_IFACE, in_signature="", out_signature="")
    def Release(self):
        log.info("pairing agent released by BlueZ")

    @dbus.service.method(AGENT_IFACE, in_signature="o", out_signature="s")
    def RequestPinCode(self, device):
        raise Rejected("NoInputNoOutput agent has no PIN to offer")

    @dbus.service.method(AGENT_IFACE, in_signature="os", out_signature="")
    def DisplayPinCode(self, device, pincode):
        pass

    @dbus.service.method(AGENT_IFACE, in_signature="o", out_signature="u")
    def RequestPasskey(self, device):
        raise Rejected("NoInputNoOutput agent has no passkey to offer")

    @dbus.service.method(AGENT_IFACE, in_signature="ouu", out_signature="")
    def DisplayPasskey(self, device, passkey, entered):
        pass

    @dbus.service.method(AGENT_IFACE, in_signature="ou", out_signature="")
    def RequestConfirmation(self, device, passkey):
        log.info("pairing confirmation accepted for %s", device)

    @dbus.service.method(AGENT_IFACE, in_signature="o", out_signature="")
    def RequestAuthorization(self, device):
        log.info("pairing authorization accepted for %s", device)

    @dbus.service.method(AGENT_IFACE, in_signature="os", out_signature="")
    def AuthorizeService(self, device, uuid):
        log.info("pairing service %s authorized for %s", uuid, device)

    @dbus.service.method(AGENT_IFACE, in_signature="", out_signature="")
    def Cancel(self):
        log.info("pairing cancelled by BlueZ")


'''

BLE_PATCHES = [
    (
        'DEVICE_IFACE = "org.bluez.Device1"\n',
        (
            'DEVICE_IFACE = "org.bluez.Device1"\n'
            'AGENT_MANAGER_IFACE = "org.bluez.AgentManager1"\n'
            'AGENT_IFACE = "org.bluez.Agent1"\n'
        ),
    ),
    (
        'ADV_PATH = "/org/musegadget/advertisement0"\n',
        'ADV_PATH = "/org/musegadget/advertisement0"\nAGENT_PATH = "/org/musegadget/agent0"\n',
    ),
    (
        "class BleServer:\n",
        AGENT_CLASS + "class BleServer:\n",
    ),
    (
        "        self._tx: Characteristic | None = None\n",
        (
            "        self._tx: Characteristic | None = None\n"
            "        self._agent: PairingAgent | None = None\n"
        ),
    ),
    (
        '        adapter.Set(ADAPTER_IFACE, "Pairable", dbus.Boolean(False))\n',
        (
            "        # Pairing must stay possible while setup is open: the phone\n"
            "        # reads the Battery Level characteristic, iOS then requires\n"
            "        # SMP bonding, and BlueZ refuses the bond when the adapter\n"
            "        # is not pairable (limen#42). _teardown restores the saved\n"
            "        # value below.\n"
            '        adapter.Set(ADAPTER_IFACE, "Pairable", dbus.Boolean(True))\n'
        ),
    ),
    (
        (
            "        dbus.Interface(adapter_obj, LE_ADV_MANAGER_IFACE).RegisterAdvertisement(\n"
            "            ADV_PATH, {},\n"
            '            reply_handler=lambda: log.info("advertising as %s", self._local_name),\n'
            '            error_handler=lambda e: self._fatal("advertising failed", e),\n'
            "        )\n"
        ),
        (
            "        dbus.Interface(adapter_obj, LE_ADV_MANAGER_IFACE).RegisterAdvertisement(\n"
            "            ADV_PATH, {},\n"
            '            reply_handler=lambda: log.info("advertising as %s", self._local_name),\n'
            '            error_handler=lambda e: self._fatal("advertising failed", e),\n'
            "        )\n"
            "        # A pairing agent must answer the bond request: with no agent\n"
            "        # BlueZ cannot complete SMP pairing even when the adapter is\n"
            "        # pairable (limen#42). Registration runs before the GLib loop\n"
            "        # starts, so no pairing request can arrive before the agent\n"
            "        # exists. Failure raises: without an agent the setup window\n"
            "        # cannot pair.\n"
            "        self._agent = PairingAgent(bus)\n"
            "        agent_manager = dbus.Interface(\n"
            '            bus.get_object(BLUEZ_SERVICE, "/org/bluez"), AGENT_MANAGER_IFACE\n'
            "        )\n"
            '        agent_manager.RegisterAgent(AGENT_PATH, "NoInputNoOutput")\n'
            "        agent_manager.RequestDefaultAgent(AGENT_PATH)\n"
        ),
    ),
    (
        (
            "    def _teardown(self) -> None:\n"
            "        bus = self._bus\n"
            "        adapter_obj = bus.get_object(BLUEZ_SERVICE, self._adapter_path)\n"
        ),
        (
            "    def _teardown(self) -> None:\n"
            "        bus = self._bus\n"
            "        if self._agent is not None:\n"
            "            try:\n"
            "                agent_manager = dbus.Interface(\n"
            '                    bus.get_object(BLUEZ_SERVICE, "/org/bluez"), AGENT_MANAGER_IFACE\n'
            "                )\n"
            "                agent_manager.UnregisterAgent(AGENT_PATH)\n"
            "            except dbus.exceptions.DBusException:\n"
            "                pass\n"
            "            self._agent = None\n"
            "        adapter_obj = bus.get_object(BLUEZ_SERVICE, self._adapter_path)\n"
        ),
    ),
]


def patch_file(path: str, patches: list[tuple[str, str]]) -> None:
    with open(path, encoding="utf-8") as handle:
        text = handle.read()
    for needle, replacement in patches:
        if needle not in text:
            sys.exit(f"{path}: expected line not found; upstream changed, patch needs review")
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
    patch_file(f"{package_dirs[0]}/ble_server.py", BLE_PATCHES)


if __name__ == "__main__":
    main()
