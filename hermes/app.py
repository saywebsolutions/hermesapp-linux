"""The application: shared services, actions and startup."""

import os
import sys

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Adw", "1")
gi.require_version("Soup", "3.0")
from gi.repository import Adw, Gdk, Gio, GLib, Gtk, Soup

from . import APP_ID, __version__, dialogs
from .mpris import Mpris
from .pandora import Pandora
from .player import Player
from .settings import Settings
from .window import Window

CSS = ".hermes-play { min-width: 48px; min-height: 48px; }"

# (name, accelerator, description).  Every action is also reachable from
# outside the app: `gapplication action org.hermesapp.Hermes next`.
ACTIONS = (
    ("playpause", "<Primary>space", "Play or pause"),
    ("play", None, "Resume playback"),
    ("pause", None, "Pause playback"),
    ("next", "<Primary>Right", "Skip to the next song"),
    ("like", "<Primary>l", "Like the current song"),
    ("dislike", "<Primary>d", "Dislike the current song"),
    ("tired", "<Primary>t", "Shelve the current song for a month"),
    ("new-station", "<Primary>n", "Create a station"),
    ("preferences", "<Primary>comma", "Show preferences"),
    ("sign-out", None, "Sign out of Pandora"),
    ("about", None, "About Hermes"),
    ("quit", "<Primary>q", "Quit"),
)


class Application(Adw.Application):
    def __init__(self):
        super().__init__(application_id=APP_ID)
        self.window = None
        self.password = None  # kept in memory in case there is no keyring
        self.genres = None    # genre station list, fetched once

    def do_startup(self):
        Adw.Application.do_startup(self)
        self.settings = Settings()
        self.session = Soup.Session(timeout=30, user_agent=f"Hermes-Linux/{__version__}")
        self.pandora = Pandora(self._transport, self._credentials)
        self.player = Player(self.pandora, self.settings)
        self.player.volume = self.settings["volume"]
        self.mpris = Mpris(self, self.player, self.set_volume)

        display = Gdk.Display.get_default()
        Gtk.IconTheme.get_for_display(display).add_search_path(
            os.path.join(os.path.dirname(__file__), "icons"))
        Gtk.Window.set_default_icon_name(APP_ID)
        provider = Gtk.CssProvider()
        provider.load_from_string(CSS)
        Gtk.StyleContext.add_provider_for_display(
            display, provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION)

        for name, accel, _description in ACTIONS:
            action = Gio.SimpleAction.new(name, None)
            action.connect("activate", self._on_action)
            self.add_action(action)
            if accel:
                self.set_accels_for_action(f"app.{name}", [accel])
        self._pause_on_suspend()

    def do_activate(self):
        if self.window is None:
            self.window = Window(self)
        self.window.present()

    def do_shutdown(self):
        if self.window is not None:
            self.window.save_history()
        self.player.stop()
        Adw.Application.do_shutdown(self)

    def _on_action(self, action, _parameter):
        window = self.window
        if window is None:
            return
        handlers = {
            "playpause": self.player.toggle,
            "play": self.player.play,
            "pause": self.player.pause,
            "next": self.player.next,
            "like": window.like,
            "dislike": window.dislike,
            "tired": window.tired,
            "new-station": window.new_station,
            "preferences": lambda: dialogs.preferences(window, self),
            "sign-out": window.sign_out,
            "about": lambda: dialogs.about(window),
            "quit": self.quit,
        }
        # Before sign-in only these make sense.
        if self.pandora.authenticated or action.get_name() in ("about", "quit"):
            handlers[action.get_name()]()

    def set_volume(self, value):
        self.player.volume = value
        self.settings["volume"] = self.player.volume
        self.mpris.update()
        if self.window is not None:
            self.window.refresh_volume()

    # -- networking --------------------------------------------------------

    def _credentials(self):
        username = self.settings["username"]
        return (username, self.password) if username and self.password else None

    def _request(self, message, done):
        def finished(session, result):
            try:
                data = session.send_and_read_finish(result).get_data() or b""
            except GLib.Error as error:
                done(None, error.message)
                return
            status = message.get_status()
            if status == Soup.Status.OK:
                done(data, None)
            else:
                done(None, f"Server answered HTTP {int(status)}")

        self.session.send_and_read_async(message, GLib.PRIORITY_DEFAULT, None, finished)

    def _transport(self, url, body, done):
        """POST for the Pandora client; see pandora.py."""
        message = Soup.Message.new("POST", url)
        message.set_request_body_from_bytes("application/json", GLib.Bytes.new(body))
        self._request(message, done)

    def fetch(self, url, done):
        """GET `url`; `done` receives the bytes, or None on failure."""
        message = Soup.Message.new("GET", url)
        if message is None:
            done(None)
        else:
            self._request(message, lambda data, _error: done(data))

    # -- system ------------------------------------------------------------

    def _pause_on_suspend(self):
        """Pause before the computer sleeps, so music does not blare out
        when it wakes up."""
        def on_signal(_conn, _sender, _path, _iface, _signal, parameters):
            if parameters.unpack()[0]:
                self.player.pause()

        try:
            self._system_bus = Gio.bus_get_sync(Gio.BusType.SYSTEM, None)
        except GLib.Error:
            return  # no system bus (e.g. in a container): nothing to do
        self._system_bus.signal_subscribe(
            "org.freedesktop.login1", "org.freedesktop.login1.Manager",
            "PrepareForSleep", "/org/freedesktop/login1", None,
            Gio.DBusSignalFlags.NONE, on_signal)


def main():
    return Application().run(sys.argv)
