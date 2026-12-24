"""One-shot Avahi lookup for devices already paired with Reefora Drop's ADB."""

import json
import re
import sys

from gi.repository import Gio, GLib


SERVICE = "_adb-tls-connect._tcp"
AVAHI = "org.freedesktop.Avahi"
BROWSER = f"{AVAHI}.ServiceBrowser"


def discover(paired):
    bus = Gio.bus_get_sync(Gio.BusType.SYSTEM, None)
    loop = GLib.MainLoop()
    announcements = set()

    def call(path, interface, method, args):
        return bus.call_sync(
            AVAHI, path, interface, method, args, None, Gio.DBusCallFlags.NONE, 1000, None
        ).unpack()

    def added(_bus, _sender, _path, _interface, member, args):
        if member not in ("ItemNew", "ItemRemove"):
            return
        item = args.unpack()[:5]
        name = item[2]
        guid, _, suffix = name.rpartition("-")
        if name not in paired and (guid not in paired or not re.fullmatch(r"[A-Za-z0-9]{1,16}", suffix)):
            return
        if member == "ItemNew":
            announcements.add(item)
        else:
            announcements.discard(item)

    browser, = call(
        "/", f"{AVAHI}.Server", "ServiceBrowserNew",
        GLib.Variant("(iissu)", (-1, 0, SERVICE, "local", 0)),
    )
    subscription = bus.signal_subscribe(
        AVAHI, BROWSER, None, browser, None, Gio.DBusSignalFlags.NONE, added
    )
    try:
        def finished():
            loop.quit()
            return False

        GLib.timeout_add(1600, finished)
        loop.run()
        results = []
        for item in sorted(announcements):
            try:
                resolved = call(
                    "/", f"{AVAHI}.Server", "ResolveService",
                    GLib.Variant("(iisssiu)", (*item, 0, 0)),
                )
            except GLib.Error:
                continue
            results.append({"name": item[2], "address": resolved[7], "port": resolved[8]})
        return results
    finally:
        bus.signal_unsubscribe(subscription)
        try:
            call(browser, BROWSER, "Free", None)
        except GLib.Error:
            pass


if __name__ == "__main__":
    print(json.dumps(discover(set(json.load(sys.stdin)))))
