"""The main window: sign-in, station list, history and the player."""

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Adw", "1")
from gi.repository import Adw, Gdk, Gio, GLib, GObject, Gtk, Pango

from . import dialogs, settings as store
from .pandora import (INVALID_AUTH_TOKEN, INVALID_SYNC_TIME, LOGIN_ERRORS,
                      PLAYLIST_EXCEEDED, Song, sort_stations)

HISTORY_LIMIT = 20
AUTO_RETRY_SECONDS = 20
# Errors that mean "sign in again" once automatic re-login has failed.
SIGN_IN_ERRORS = LOGIN_ERRORS + (INVALID_AUTH_TOKEN, INVALID_SYNC_TIME)


def escape(text):
    return GLib.markup_escape_text(text or "")


def clock(seconds):
    return "-:--" if seconds is None else f"{int(seconds) // 60}:{int(seconds) % 60:02d}"


def icon_button(icon, tooltip, *css, toggle=False):
    button = (Gtk.ToggleButton if toggle else Gtk.Button)(
        icon_name=icon, tooltip_text=tooltip, valign=Gtk.Align.CENTER)
    for name in css:
        button.add_css_class(name)
    return button


def label(*css, **properties):
    widget = Gtk.Label(ellipsize=Pango.EllipsizeMode.END, **properties)
    for name in css:
        widget.add_css_class(name)
    return widget


class Window(Adw.ApplicationWindow):
    def __init__(self, app):
        super().__init__(application=app, title="Hermes",
                         default_width=880, default_height=660)
        self.app = app
        self.pandora = app.pandora
        self.player = app.player
        self.settings = app.settings
        self.history = [Song.from_dict(d) for d in store.load_history()]
        self._art_url = None
        self._retry = None
        self._retry_timer = 0
        self._started = False

        self._add_actions()
        self._root = Gtk.Stack(transition_type=Gtk.StackTransitionType.CROSSFADE)
        self._root.add_named(Gtk.Spinner(spinning=True, halign=Gtk.Align.CENTER,
                                         valign=Gtk.Align.CENTER, width_request=32,
                                         height_request=32), "loading")
        self._root.add_named(self._build_login(), "login")
        self._root.add_named(self._build_main(), "main")
        self._toasts = Adw.ToastOverlay(child=self._root)
        self.set_content(self._toasts)

        self.pandora.on_error = self._on_request_error
        self.player.connect("song-changed", self._on_song_changed)
        self.player.connect("state-changed", lambda *_: self._refresh_state())
        self.player.connect("failed", self._on_player_failed)
        GLib.timeout_add(500, self._tick)

        self._refresh_history()
        self._refresh_song()
        self._refresh_state()
        self._sign_in_saved()

    # -- construction ------------------------------------------------------

    def _add_actions(self):
        def add(name, callback, parameter=None):
            action = Gio.SimpleAction.new(
                name, GLib.VariantType.new(parameter) if parameter else None)
            action.connect("activate", callback)
            self.add_action(action)

        def station(callback):
            def run(_action, token):
                found = next((s for s in self.pandora.stations
                              if s.token == token.get_string()), None)
                if found is not None:
                    callback(found)
            return run

        def history(liked):
            def run(_action, index):
                if index.get_int32() < len(self.history):
                    self.rate(self.history[index.get_int32()], liked)
            return run

        add("station-rename", station(self._rename_station), "s")
        add("station-edit", station(self._edit_station), "s")
        add("station-delete", station(self._delete_station), "s")
        add("history-like", history(True), "i")
        add("history-dislike", history(False), "i")
        add("open-url", lambda _a, url: Gio.AppInfo.launch_default_for_uri(
            url.get_string(), None), "s")
        for kind in ("title", "artist", "album"):
            add(f"open-{kind}", lambda *_, kind=kind: self._open_song_url(kind))

    def _build_login(self):
        self._username = Adw.EntryRow(title="Email")
        self._password = Adw.PasswordEntryRow(title="Password")
        self._password.connect("entry-activated", lambda *_: self._sign_in())
        group = Adw.PreferencesGroup()
        group.add(self._username)
        group.add(self._password)
        self._login_error = Gtk.Label(wrap=True, visible=False)
        self._login_error.add_css_class("error")
        self._sign_in_button = Gtk.Button(label="Sign In", halign=Gtk.Align.CENTER)
        self._sign_in_button.add_css_class("suggested-action")
        self._sign_in_button.add_css_class("pill")
        self._sign_in_button.connect("clicked", lambda *_: self._sign_in())

        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=18,
                      valign=Gtk.Align.CENTER, margin_start=24, margin_end=24)
        box.append(label("title-1", label="Sign in to Pandora"))
        box.append(group)
        box.append(self._login_error)
        box.append(self._sign_in_button)
        view = Adw.ToolbarView(content=Adw.Clamp(child=box, maximum_size=380))
        view.add_top_bar(Adw.HeaderBar(show_title=False))
        return view

    def _build_main(self):
        # Sidebar: stations and history.
        self._filter = Gtk.SearchEntry(placeholder_text="Filter stations",
                                       margin_start=8, margin_end=8, margin_top=4)
        self._stations = Gtk.ListBox(selection_mode=Gtk.SelectionMode.SINGLE)
        self._stations.add_css_class("navigation-sidebar")
        self._stations.set_filter_func(
            lambda row: self._filter.get_text().strip().casefold()
            in row.station.name.casefold())
        self._stations.connect("row-activated", lambda _l, row: self._play(row.station))
        self._filter.connect("search-changed", lambda *_: self._stations.invalidate_filter())
        stations = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
        stations.append(self._filter)
        stations.append(Gtk.ScrolledWindow(child=self._stations, vexpand=True,
                                           hscrollbar_policy=Gtk.PolicyType.NEVER))

        self._history_list = Gtk.ListBox(selection_mode=Gtk.SelectionMode.NONE)
        self._history_list.add_css_class("navigation-sidebar")
        self._history_list.set_placeholder(
            Adw.StatusPage(title="No History", description="Songs you play appear here."))

        pages = Adw.ViewStack()
        pages.add_titled_with_icon(stations, "stations", "Stations",
                                   "audio-x-generic-symbolic")
        pages.add_titled_with_icon(
            Gtk.ScrolledWindow(child=self._history_list,
                               hscrollbar_policy=Gtk.PolicyType.NEVER),
            "history", "History", "document-open-recent-symbolic")

        new_station = icon_button("list-add-symbolic", "New Station")
        new_station.set_action_name("app.new-station")
        sidebar_bar = Adw.HeaderBar(title_widget=Adw.ViewSwitcher(
            stack=pages, policy=Adw.ViewSwitcherPolicy.WIDE))
        sidebar_bar.pack_start(new_station)
        sidebar = Adw.ToolbarView(content=pages)
        sidebar.add_top_bar(sidebar_bar)

        # Content: player, or a status page when there is nothing to play.
        self._status = Adw.StatusPage()
        self._status_button = Gtk.Button(label="Retry", halign=Gtk.Align.CENTER)
        self._status_button.add_css_class("pill")
        self._status_button.connect("clicked", lambda *_: self._run_retry())
        self._status.set_child(self._status_button)
        self._content = Gtk.Stack(transition_type=Gtk.StackTransitionType.CROSSFADE)
        self._content.add_named(self._status, "status")
        self._content.add_named(self._build_player(), "player")

        menu = Gio.Menu()
        section = Gio.Menu()
        section.append("Preferences", "app.preferences")
        section.append("Sign Out", "app.sign-out")
        menu.append_section(None, section)
        section = Gio.Menu()
        section.append("About Hermes", "app.about")
        section.append("Quit", "app.quit")
        menu.append_section(None, section)

        self._title = Adw.WindowTitle(title="Hermes")
        self._split = Adw.OverlaySplitView(sidebar=sidebar, min_sidebar_width=280,
                                            max_sidebar_width=320)
        toggle = icon_button("sidebar-show-symbolic", "Toggle Sidebar", toggle=True)
        self._split.bind_property(
            "show-sidebar", toggle, "active",
            GObject.BindingFlags.BIDIRECTIONAL | GObject.BindingFlags.SYNC_CREATE)
        content_bar = Adw.HeaderBar(title_widget=self._title)
        content_bar.pack_start(toggle)
        content_bar.pack_end(Gtk.MenuButton(icon_name="open-menu-symbolic",
                                            menu_model=menu, tooltip_text="Main Menu",
                                            primary=True))
        content = Adw.ToolbarView(content=self._content)
        content.add_top_bar(content_bar)
        self._split.set_content(content)

        narrow = Adw.Breakpoint.new(Adw.BreakpointCondition.parse("max-width: 600sp"))
        narrow.add_setter(self._split, "collapsed", True)
        self.add_breakpoint(narrow)
        return self._split

    def _build_player(self):
        self._art = Gtk.Picture(content_fit=Gtk.ContentFit.COVER, can_shrink=True)
        placeholder = Gtk.Image(icon_name="audio-x-generic-symbolic", pixel_size=96)
        placeholder.add_css_class("dim-label")
        self._art_stack = Gtk.Stack(overflow=Gtk.Overflow.HIDDEN, halign=Gtk.Align.CENTER,
                                    width_request=256, height_request=256)
        self._art_stack.add_css_class("card")
        self._art_stack.add_named(placeholder, "none")
        self._art_stack.add_named(self._art, "art")

        self._song_title = label("title-2")
        self._song_artist = label()
        self._song_album = label("dim-label")
        self._progress = Gtk.ProgressBar(margin_top=6)
        self._time = label("caption", "numeric", "dim-label")

        self._like = icon_button("hermes-thumbs-up-symbolic", "Like", "circular", toggle=True)
        self._dislike = icon_button("hermes-thumbs-down-symbolic", "Dislike", "circular")
        self._playpause = icon_button("media-playback-start-symbolic", "Play",
                                      "circular", "suggested-action", "hermes-play")
        self._next = icon_button("media-skip-forward-symbolic", "Next Song", "circular")
        self._like.connect("clicked", lambda *_: self.like())
        self._dislike.connect("clicked", lambda *_: self.dislike())
        self._playpause.connect("clicked", lambda *_: self.player.toggle())
        self._next.connect("clicked", lambda *_: self.player.next())

        more = Gio.Menu()
        section = Gio.Menu()
        section.append("Tired of This Song", "app.tired")
        more.append_section(None, section)
        section = Gio.Menu()
        section.append("Open Song on Pandora", "win.open-title")
        section.append("Open Artist on Pandora", "win.open-artist")
        section.append("Open Album on Pandora", "win.open-album")
        more.append_section(None, section)
        self._more = Gtk.MenuButton(icon_name="view-more-symbolic", menu_model=more,
                                    tooltip_text="More", valign=Gtk.Align.CENTER)
        self._more.add_css_class("circular")

        self._volume = Gtk.ScaleButton(
            adjustment=Gtk.Adjustment(value=self.player.volume, lower=0, upper=1,
                                      step_increment=0.05, page_increment=0.1),
            icons=["audio-volume-muted-symbolic", "audio-volume-high-symbolic",
                   "audio-volume-low-symbolic", "audio-volume-medium-symbolic"],
            tooltip_text="Volume", valign=Gtk.Align.CENTER)
        self._volume.add_css_class("circular")
        self._volume.connect("value-changed", lambda _b, value: self.app.set_volume(value))

        controls = Gtk.Box(spacing=12, halign=Gtk.Align.CENTER, margin_top=6)
        for widget in (self._like, self._dislike, self._playpause, self._next,
                       self._more, self._volume):
            controls.append(widget)

        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6,
                      valign=Gtk.Align.CENTER, margin_top=18, margin_bottom=18,
                      margin_start=18, margin_end=18)
        for widget in (self._art_stack, Gtk.Box(height_request=6), self._song_title,
                       self._song_artist, self._song_album, self._progress,
                       self._time, controls):
            box.append(widget)
        return Adw.Clamp(child=box, maximum_size=360)

    # -- signing in --------------------------------------------------------

    def _sign_in_saved(self):
        username = self.settings["username"]
        password = self.app.password or (store.load_password(username) if username else None)
        if not password:
            self._show_login()
            return
        self.app.password = password
        self._root.set_visible_child_name("loading")
        self.pandora.login(username, password, self._load_stations,
                           lambda e: self._show_login(str(e)))

    def _show_login(self, error=None):
        self._cancel_retry()
        if not self._username.get_text():  # keep what the user typed
            self._username.set_text(self.settings["username"])
        self._password.set_text("")
        self._login_error.set_label(error or "")
        self._login_error.set_visible(bool(error))
        self._sign_in_button.set_sensitive(True)
        self._root.set_visible_child_name("login")
        (self._password if self._username.get_text() else self._username).grab_focus()

    def _sign_in(self):
        username = self._username.get_text().strip()
        password = self._password.get_text()
        if not username or not password or not self._sign_in_button.get_sensitive():
            return
        self._sign_in_button.set_sensitive(False)
        self._login_error.set_visible(False)

        def ok():
            self.settings["username"] = username
            self.app.password = password
            if not store.save_password(username, password):
                self.toast("No keyring available: the password was not saved.")
            self._load_stations()

        self.pandora.login(username, password, ok, lambda e: self._show_login(str(e)))

    def sign_out(self):
        self.player.stop()
        store.clear_password(self.settings["username"])
        self.app.password = None
        self.pandora.logout()
        self._started = False
        self._refresh_stations()
        self._show_login()

    # -- errors ------------------------------------------------------------

    def toast(self, message, retry=None):
        toast = Adw.Toast(title=escape(message))
        if retry is not None:
            toast.set_button_label("Retry")
            toast.connect("button-clicked", lambda *_: retry())
        self._toasts.add_toast(toast)

    def _on_request_error(self, error, retry):
        """A user action failed (rename, rating, ...)."""
        if error.code in SIGN_IN_ERRORS:
            self.player.pause()
            self._show_login(str(error))
        else:
            self.toast(str(error), retry)

    def _show_failure(self, message, error, retry):
        """Something the window cannot work without failed: say so in
        place, with a Retry button."""
        code = error.code if error is not None else None
        if code in SIGN_IN_ERRORS:
            self._show_login(message)
            return
        self._cancel_retry()
        self._retry = retry
        self._status.set_icon_name("dialog-warning-symbolic")
        self._status.set_title("Something Went Wrong")
        self._status.set_description(escape(message))
        self._status_button.set_visible(True)
        self._content.set_visible_child_name("status")
        self._root.set_visible_child_name("main")
        # Pandora blocks accounts that ask for playlists too often; those
        # errors (and its generic internal error) clear on their own time.
        if code not in (0, PLAYLIST_EXCEEDED):
            self._retry_timer = GLib.timeout_add_seconds(
                AUTO_RETRY_SECONDS, self._on_retry_timer)

    def _on_retry_timer(self):
        self._retry_timer = 0  # removed by returning SOURCE_REMOVE
        self._run_retry()
        return GLib.SOURCE_REMOVE

    def _cancel_retry(self):
        if self._retry_timer:
            GLib.source_remove(self._retry_timer)
        self._retry_timer = 0
        self._retry = None

    def _run_retry(self):
        retry = self._retry
        self._cancel_retry()
        if retry is not None:
            self._show_idle()
            retry()

    def _on_player_failed(self, _player, message, error):
        self._show_failure(message, error, self.player.play)

    def _show_idle(self):
        """Content area for the current player state, without an error."""
        if self.player.station is not None:
            self._content.set_visible_child_name("player")
            return
        self._status.set_icon_name("audio-x-generic-symbolic")
        self._status.set_title("Choose a Station")
        self._status.set_description(
            "Pick a station from the sidebar, or create one with the + button.")
        self._status_button.set_visible(False)
        self._content.set_visible_child_name("status")

    # -- stations ----------------------------------------------------------

    def _load_stations(self):
        def ok(_stations):
            self._refresh_stations()
            self._show_idle()
            self._root.set_visible_child_name("main")
            if not self._started:
                # Like the original, resume the last station on launch.
                self._started = True
                last = self.pandora.station_for_id(self.settings["last_station"])
                if last is not None:
                    self._play(last)

        self._root.set_visible_child_name("loading")
        self.pandora.fetch_stations(
            ok, lambda e: self._show_failure(str(e), e, self._load_stations))

    def _refresh_stations(self):
        self._stations.remove_all()
        for station in sort_stations(self.pandora.stations, self.settings["sort"]):
            row = Gtk.ListBoxRow()
            row.station = station
            box = Gtk.Box(spacing=6)
            box.append(label(label=station.name, xalign=0, hexpand=True,
                             tooltip_text=station.name))
            menu = Gio.Menu()
            if not station.is_quickmix:
                if station.allow_rename:
                    menu.append("Rename…", f"win.station-rename::{station.token}")
                menu.append("Edit Seeds and Ratings…", f"win.station-edit::{station.token}")
                menu.append("Delete…", f"win.station-delete::{station.token}")
                button = Gtk.MenuButton(icon_name="view-more-symbolic", menu_model=menu,
                                        tooltip_text="Station Options")
                button.add_css_class("flat")
                box.append(button)
            row.set_child(box)
            self._stations.append(row)
        self._select_playing()

    def _select_playing(self):
        playing = self.player.station
        row = self._stations.get_first_child()
        while row is not None and (playing is None or row.station.token != playing.token):
            row = row.get_next_sibling()
        self._stations.select_row(row)  # None clears the selection

    def refresh_sort(self):
        self._refresh_stations()

    def _play(self, station):
        self._cancel_retry()
        self.settings["last_station"] = station.station_id
        self.player.play_station(station)
        self.player.play()  # same station again: just make sure it plays
        self._select_playing()
        self._show_idle()
        if self._split.get_collapsed():
            self._split.set_show_sidebar(False)

    def new_station(self):
        def create(token):
            def ok(station):
                self._refresh_stations()
                self._play(station)
            self.pandora.create_station(token, ok)
        dialogs.SearchDialog(self.app, "New Station", create, genres=True).present(self)

    def _rename_station(self, station):
        def rename(name):
            self.pandora.rename_station(station, name, self._refresh_stations)
        dialogs.rename(self, station.name, rename)

    def _edit_station(self, station):
        def feedback_deleted(feedback):
            for song in self.history + [self.player.song]:
                if song is not None and song.station_id == station.station_id \
                        and song.title == feedback.get("songName") \
                        and song.artist == feedback.get("artistName"):
                    song.rating = 0
            self._refresh_ratings()
        dialogs.StationDialog(self.app, station, feedback_deleted).present(self)

    def _delete_station(self, station):
        def delete():
            def ok():
                if self.player.station is not None \
                        and self.player.station.token == station.token:
                    self.player.stop()
                    self.settings["last_station"] = ""
                    self._show_idle()
                self._refresh_stations()
            self.pandora.remove_station(station, ok)
        dialogs.confirm(self, f"Delete “{station.name}”?",
                        "The station is removed from your Pandora account.",
                        "Delete", delete)

    # -- songs -------------------------------------------------------------

    def like(self):
        if self.player.song is not None:
            self.rate(self.player.song, True)

    def dislike(self):
        if self.player.song is not None:
            self.rate(self.player.song, False)

    def tired(self):
        song = self.player.song
        if song is not None:
            self.pandora.tired_of_song(song, lambda: None)
            self.player.next()

    def rate(self, song, liked):
        """Like or dislike; doing the same again removes the rating."""
        self._refresh_ratings()  # undo the toggle until Pandora confirms
        station = self.pandora.station_for_id(song.station_id)
        if station is None:
            self.toast("This song's station no longer exists.")
        elif station.shared:
            self.toast("Songs on shared stations cannot be rated.")
        elif song.rating == (1 if liked else -1):
            self.pandora.delete_rating(song, self._refresh_ratings)
        else:
            self.pandora.rate_song(song, liked, self._refresh_ratings)
            if not liked and song is self.player.song:
                self.player.clear_queue()
                self.player.next()

    def _open_song_url(self, kind):
        song = self.player.song
        url = getattr(song, f"{kind}_url", "") if song else ""
        if url:
            Gio.AppInfo.launch_default_for_uri(url, None)

    def _on_song_changed(self, _player, song):
        if song is not None:
            self.history = ([song] + [s for s in self.history if s is not song])[:HISTORY_LIMIT]
            self.save_history()
            self._refresh_history()
            if self.settings["notify"] and not self.is_active():
                notification = Gio.Notification.new(song.title)
                notification.set_body(f"{song.artist} — {song.album}")
                self.app.send_notification("song", notification)
        self._refresh_song()

    def save_history(self):
        try:
            store.save_history([s.to_dict() for s in self.history])
        except OSError:
            pass  # history is a convenience; playing music matters more

    # -- refreshing --------------------------------------------------------

    def _refresh_song(self):
        song = self.player.song
        station = self.player.station
        self._title.set_title(station.name if station else "Hermes")
        self._song_title.set_label(song.title if song else "")
        self._song_artist.set_label(song.artist if song else "")
        self._song_album.set_label(song.album if song else "")
        for widget, text in ((self._song_title, song.title if song else None),
                             (self._song_artist, song.artist if song else None),
                             (self._song_album, song.album if song else None)):
            widget.set_tooltip_text(text)
        self._progress.set_fraction(0)
        self._time.set_label("")
        self._load_art(song.art if song else None)
        self._refresh_ratings()
        self._refresh_state()

    def _load_art(self, url):
        if url == self._art_url:
            return
        self._art_url = url
        self._art_stack.set_visible_child_name("none")
        if not url:
            return

        def loaded(data):
            if url != self._art_url or not data:
                return
            try:
                self._art.set_paintable(Gdk.Texture.new_from_bytes(GLib.Bytes.new(data)))
            except GLib.Error:
                return
            self._art_stack.set_visible_child_name("art")

        self.app.fetch(url, loaded)

    def _refresh_ratings(self):
        song = self.player.song
        self._like.set_active(song is not None and song.rating == 1)
        self._refresh_history()

    def _refresh_state(self):
        player = self.player
        song = player.song
        playing = player.playing
        self._playpause.set_icon_name(
            "media-playback-pause-symbolic" if playing else "media-playback-start-symbolic")
        self._playpause.set_tooltip_text("Pause" if playing else "Play")
        for widget in (self._like, self._dislike, self._more):
            widget.set_sensitive(song is not None)
        if song is None:
            self._song_title.set_label("Loading…" if player.loading else "")
        self._title.set_subtitle("Paused" if song and not playing else "")

    def _refresh_history(self):
        self._history_list.remove_all()
        for index, song in enumerate(self.history):
            row = Adw.ActionRow(title=song.title, subtitle=song.artist,
                                use_markup=False, title_lines=1, subtitle_lines=1)
            if song.rating:
                icon = "hermes-thumbs-up-symbolic" if song.rating > 0 \
                    else "hermes-thumbs-down-symbolic"
                row.add_suffix(Gtk.Image(icon_name=icon))
            menu = Gio.Menu()
            section = Gio.Menu()
            for text, action in (("Remove Like" if song.rating > 0 else "Like", "like"),
                                 ("Remove Dislike" if song.rating < 0 else "Dislike",
                                  "dislike")):
                item = Gio.MenuItem.new(text, None)
                item.set_action_and_target_value(f"win.history-{action}",
                                                 GLib.Variant("i", index))
                section.append_item(item)
            menu.append_section(None, section)
            section = Gio.Menu()
            for text, url in (("Open Song on Pandora", song.title_url),
                              ("Open Artist on Pandora", song.artist_url),
                              ("Open Album on Pandora", song.album_url)):
                if url:
                    item = Gio.MenuItem.new(text, None)
                    item.set_action_and_target_value("win.open-url", GLib.Variant("s", url))
                    section.append_item(item)
            menu.append_section(None, section)
            button = Gtk.MenuButton(icon_name="view-more-symbolic", menu_model=menu,
                                    valign=Gtk.Align.CENTER, tooltip_text="Song Options")
            button.add_css_class("flat")
            row.add_suffix(button)
            self._history_list.append(row)

    def refresh_volume(self):
        if abs(self._volume.get_value() - self.player.volume) > 0.001:
            self._volume.set_value(self.player.volume)

    def _tick(self):
        position, duration = self.player.position(), self.player.duration()
        if self.player.song is not None and not self.player.loading:
            self._time.set_label(f"{clock(position)} / {clock(duration)}")
            self._progress.set_fraction(
                min(1.0, position / duration) if position is not None and duration else 0)
            self.app.mpris.update()  # the duration becomes known late
        return GLib.SOURCE_CONTINUE
