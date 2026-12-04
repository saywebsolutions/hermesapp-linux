"""MPRIS2 D-Bus interface: media keys, desktop media controls, playerctl.

This is the Linux counterpart of the original's media-key handling,
AppleScript playback commands and "song changed" broadcast.
"""

from gi.repository import Gio, GLib

from . import APP_ID

PATH = "/org/mpris/MediaPlayer2"
ROOT = "org.mpris.MediaPlayer2"
PLAYER = "org.mpris.MediaPlayer2.Player"

XML = f"""
<node>
  <interface name="{ROOT}">
    <method name="Raise"/>
    <method name="Quit"/>
    <property name="CanQuit" type="b" access="read"/>
    <property name="CanRaise" type="b" access="read"/>
    <property name="HasTrackList" type="b" access="read"/>
    <property name="Identity" type="s" access="read"/>
    <property name="DesktopEntry" type="s" access="read"/>
    <property name="SupportedUriSchemes" type="as" access="read"/>
    <property name="SupportedMimeTypes" type="as" access="read"/>
  </interface>
  <interface name="{PLAYER}">
    <method name="Next"/>
    <method name="Previous"/>
    <method name="Pause"/>
    <method name="PlayPause"/>
    <method name="Stop"/>
    <method name="Play"/>
    <method name="Seek"><arg name="Offset" type="x" direction="in"/></method>
    <method name="SetPosition">
      <arg name="TrackId" type="o" direction="in"/>
      <arg name="Position" type="x" direction="in"/>
    </method>
    <method name="OpenUri"><arg name="Uri" type="s" direction="in"/></method>
    <signal name="Seeked"><arg name="Position" type="x"/></signal>
    <property name="PlaybackStatus" type="s" access="read"/>
    <property name="Rate" type="d" access="readwrite"/>
    <property name="Metadata" type="a{{sv}}" access="read"/>
    <property name="Volume" type="d" access="readwrite"/>
    <property name="Position" type="x" access="read"/>
    <property name="MinimumRate" type="d" access="read"/>
    <property name="MaximumRate" type="d" access="read"/>
    <property name="CanGoNext" type="b" access="read"/>
    <property name="CanGoPrevious" type="b" access="read"/>
    <property name="CanPlay" type="b" access="read"/>
    <property name="CanPause" type="b" access="read"/>
    <property name="CanSeek" type="b" access="read"/>
    <property name="CanControl" type="b" access="read"/>
  </interface>
</node>
"""


class Mpris:
    def __init__(self, app, player, set_volume):
        self._app = app
        self._player = player
        self._set_volume = set_volume
        self._connection = None
        self._track = 0
        self._last = {}
        Gio.bus_own_name(Gio.BusType.SESSION, "org.mpris.MediaPlayer2.hermes",
                         Gio.BusNameOwnerFlags.NONE, self._on_bus, None, None)
        player.connect("song-changed", self._on_song)
        player.connect("state-changed", lambda *_: self.update())

    def _on_bus(self, connection, _name):
        self._connection = connection
        for interface in Gio.DBusNodeInfo.new_for_xml(XML).interfaces:
            connection.register_object(PATH, interface, self._call, self._get, self._set)
        self._last = self._player_properties()

    def _on_song(self, *_):
        self._track += 1
        self.update()

    # -- properties --------------------------------------------------------

    def _metadata(self):
        song = self._player.song
        if song is None:
            return {}
        path = f"/{APP_ID.replace('.', '/')}/track/{self._track}"
        data = {
            "mpris:trackid": GLib.Variant("o", path),
            "xesam:title": GLib.Variant("s", song.title),
            "xesam:artist": GLib.Variant("as", [song.artist]),
            "xesam:album": GLib.Variant("s", song.album),
            "xesam:userRating": GLib.Variant("d", max(0, song.rating)),
        }
        if song.art:
            data["mpris:artUrl"] = GLib.Variant("s", song.art)
        if song.title_url:
            data["xesam:url"] = GLib.Variant("s", song.title_url)
        duration = self._player.duration()
        if duration:
            data["mpris:length"] = GLib.Variant("x", int(duration * 1e6))
        return data

    def _player_properties(self):
        player = self._player
        has_station = player.station is not None
        if player.song is None and not player.playing:
            status = "Stopped"
        else:
            status = "Playing" if player.playing else "Paused"
        return {
            "PlaybackStatus": GLib.Variant("s", status),
            "Rate": GLib.Variant("d", 1.0),
            "MinimumRate": GLib.Variant("d", 1.0),
            "MaximumRate": GLib.Variant("d", 1.0),
            "Metadata": GLib.Variant("a{sv}", self._metadata()),
            "Volume": GLib.Variant("d", player.volume),
            "CanGoNext": GLib.Variant("b", has_station),
            "CanGoPrevious": GLib.Variant("b", False),
            "CanPlay": GLib.Variant("b", has_station),
            "CanPause": GLib.Variant("b", has_station),
            "CanSeek": GLib.Variant("b", False),
            "CanControl": GLib.Variant("b", True),
        }

    def _root_properties(self):
        return {
            "CanQuit": GLib.Variant("b", True),
            "CanRaise": GLib.Variant("b", True),
            "HasTrackList": GLib.Variant("b", False),
            "Identity": GLib.Variant("s", "Hermes"),
            "DesktopEntry": GLib.Variant("s", APP_ID),
            "SupportedUriSchemes": GLib.Variant("as", []),
            "SupportedMimeTypes": GLib.Variant("as", []),
        }

    def update(self):
        """Announce whatever changed since the last call."""
        if self._connection is None:
            return
        now = self._player_properties()
        changed = {k: v for k, v in now.items() if v != self._last.get(k)}
        self._last = now
        if changed:
            self._connection.emit_signal(
                None, PATH, "org.freedesktop.DBus.Properties", "PropertiesChanged",
                GLib.Variant("(sa{sv}as)", (PLAYER, changed, [])))

    # -- D-Bus handlers ----------------------------------------------------

    def _get(self, _conn, _sender, _path, interface, name):
        if interface == ROOT:
            return self._root_properties().get(name)
        if name == "Position":
            return GLib.Variant("x", int((self._player.position() or 0) * 1e6))
        return self._player_properties().get(name)

    def _set(self, _conn, _sender, _path, _interface, name, value):
        if name == "Volume":
            self._set_volume(value.get_double())
        return True

    def _call(self, _conn, _sender, _path, _interface, method, _args, invocation):
        player = self._player
        action = {
            "Raise": self._app.activate,
            "Quit": self._app.quit,
            "Next": player.next,
            "Play": player.play,
            "Pause": player.pause,
            "PlayPause": player.toggle,
            "Stop": player.pause,  # a radio stream has no "stopped" position
        }.get(method)
        if action:
            action()
        # Previous, Seek, SetPosition and OpenUri do not apply to Pandora
        # radio; MPRIS says to ignore them when unsupported.
        invocation.return_value(None)
