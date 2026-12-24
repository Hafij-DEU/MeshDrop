#!/usr/bin/env python3
"""Expose Reefora Drop phone playback as a local Linux media player."""

from dataclasses import dataclass
from hashlib import sha256
import json
import os
import signal
import sys

from gi.repository import Gio, GLib

BUS_NAME = "org.mpris.MediaPlayer2.MeshDropPhone"
OBJECT = "/org/mpris/MediaPlayer2"
ROOT = "org.mpris.MediaPlayer2"
PLAYER = ROOT + ".Player"
CONTROLS = {
    "Next": ("next", 32), "Previous": ("previous", 16),
    "Play": ("play", 4), "Pause": ("pause", 2),
    "PlayPause": ("play-pause", 512 | 4 | 2), "Stop": ("stop", 1),
}

ROOT_TYPES = {
    "CanQuit": "b", "CanRaise": "b", "HasTrackList": "b", "Identity": "s",
    "DesktopEntry": "s", "SupportedUriSchemes": "as", "SupportedMimeTypes": "as",
}
PLAYER_TYPES = {
    "PlaybackStatus": "s", "LoopStatus": "s", "Rate": "d", "Shuffle": "b",
    "Metadata": "a{sv}", "Volume": "d", "Position": "x", "MinimumRate": "d",
    "MaximumRate": "d", "CanGoNext": "b", "CanGoPrevious": "b",
    "CanPlay": "b", "CanPause": "b", "CanSeek": "b", "CanControl": "b",
}

def interface(name, methods, properties):
    method_xml = "".join(f'<method name="{method}"/>' for method in methods)
    property_xml = "".join(
        f'<property name="{prop}" type="{kind}" access="read"/>'
        for prop, kind in properties.items()
    )
    return f'<interface name="{name}">{method_xml}{property_xml}</interface>'


@dataclass(frozen=True)
class Session:
    serial: str
    model: str
    package: str
    status: str
    title: str
    artist: str
    album: str
    actions: int


def root_properties(session):
    return {
        "CanQuit": False, "CanRaise": False, "HasTrackList": False,
        "Identity": f"Reefora Drop · {session.model}" if session else "Reefora Drop Phone",
        "DesktopEntry": "meshdrop", "SupportedUriSchemes": [], "SupportedMimeTypes": [],
    }


def player_properties(session):
    metadata = {}
    if session:
        track_id = sha256(repr((session.serial, session.package, session.title, session.artist)).encode()).hexdigest()[:24]
        metadata = {
            "mpris:trackid": GLib.Variant("o", f"{OBJECT}/track/{track_id}"),
            "xesam:title": GLib.Variant("s", session.title or "Phone audio"),
            "xesam:artist": GLib.Variant("as", [session.artist] if session.artist else []),
            "xesam:album": GLib.Variant("s", session.album),
        }
    actions = session.actions if session else 0
    return {
        "PlaybackStatus": session.status if session else "Stopped",
        "LoopStatus": "None", "Rate": 1.0, "Shuffle": False, "Metadata": metadata,
        "Volume": 1.0, "Position": 0, "MinimumRate": 1.0, "MaximumRate": 1.0,
        "CanGoNext": bool(actions & 32), "CanGoPrevious": bool(actions & 16),
        "CanPlay": bool(actions & (4 | 512)), "CanPause": bool(actions & (2 | 512)),
        "CanSeek": False, "CanControl": session is not None,
    }


class PhonePlayer:
    def __init__(self):
        self.connection = Gio.bus_get_sync(Gio.BusType.SESSION)
        xml = "<node>" + interface(ROOT, ("Raise", "Quit"), ROOT_TYPES) + interface(PLAYER, CONTROLS, PLAYER_TYPES) + "</node>"
        self.info = Gio.DBusNodeInfo.new_for_xml(xml)
        self.session = None
        self.name_id = 0
        self.pending = {}
        self.serial = 0
        self.lines = bytearray()
        self.loop = GLib.MainLoop()
        for iface in self.info.interfaces:
            self.connection.register_object(OBJECT, iface, self.method, self.property, None)

    def property(self, _conn, _sender, _path, iface, key):
        types, props = (ROOT_TYPES, root_properties(self.session)) if iface == ROOT else (PLAYER_TYPES, player_properties(self.session))
        return GLib.Variant(types[key], props[key])

    def method(self, _conn, _sender, _path, iface, name, _args, invocation):
        if iface == ROOT:
            invocation.return_value(None)
            return
        session = self.session
        if session is None or name not in CONTROLS:
            invocation.return_dbus_error("org.mpris.MediaPlayer2.Error.NoPlayer", "No phone player is connected.")
            return
        command, action = CONTROLS[name]
        if not session.actions & action:
            invocation.return_dbus_error("org.mpris.MediaPlayer2.Error.NotSupported", "The phone player does not support this action.")
            return
        self.serial += 1
        self.pending[self.serial] = invocation
        print(json.dumps({"id": self.serial, "action": name}), flush=True)

    def receive(self, fd, _condition):
        chunk = os.read(fd, 65536)
        if not chunk:
            return self.stop()
        self.lines.extend(chunk)
        while b"\n" in self.lines:
            line, _, remainder = self.lines.partition(b"\n")
            self.lines = remainder
            message = json.loads(line)
            if "session" in message:
                session = message["session"]
                self.update(Session(**session) if session else None)
            elif (invocation := self.pending.pop(message.get("id"), None)) is not None:
                if message.get("ok"):
                    invocation.return_value(None)
                else:
                    invocation.return_dbus_error("org.mpris.MediaPlayer2.Error.Unavailable", "The phone could not be reached.")
        return GLib.SOURCE_CONTINUE

    def update(self, value):
        previous, self.session = self.session, value
        if value == previous:
            return GLib.SOURCE_REMOVE
        if not value:
            Gio.bus_unown_name(self.name_id)
            self.name_id = 0
            return GLib.SOURCE_REMOVE
        if not self.name_id:
            self.name_id = Gio.bus_own_name_on_connection(self.connection, BUS_NAME, Gio.BusNameOwnerFlags.NONE, None, None)
            return GLib.SOURCE_REMOVE
        for iface, types, props in (
            (ROOT, ROOT_TYPES, root_properties(value)), (PLAYER, PLAYER_TYPES, player_properties(value)),
        ):
            changed = {name: GLib.Variant(types[name], item) for name, item in props.items()}
            self.connection.emit_signal(None, OBJECT, "org.freedesktop.DBus.Properties", "PropertiesChanged",
                                        GLib.Variant("(sa{sv}as)", (iface, changed, [])))
        return GLib.SOURCE_REMOVE

    def stop(self, *_):
        self.loop.quit()
        return GLib.SOURCE_REMOVE

    def run(self):
        GLib.unix_signal_add(GLib.PRIORITY_DEFAULT, signal.SIGTERM, self.stop)
        GLib.io_add_watch(sys.stdin.fileno(), GLib.PRIORITY_DEFAULT, GLib.IO_IN | GLib.IO_HUP | GLib.IO_ERR, self.receive)
        try:
            self.loop.run()
        finally:
            if self.name_id:
                Gio.bus_unown_name(self.name_id)


if __name__ == "__main__":
    PhonePlayer().run()
