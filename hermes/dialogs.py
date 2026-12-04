"""Dialogs: search, station editor, preferences and small prompts."""

from gi.repository import Adw, GLib, Gtk

from . import APP_ID, __version__
from .pandora import SORT_ORDERS

QUALITIES = ("high", "medium", "low")


def confirm(parent, heading, body, action, on_confirm):
    dialog = Adw.AlertDialog(heading=heading, body=body)
    dialog.add_response("cancel", "Cancel")
    dialog.add_response("confirm", action)
    dialog.set_response_appearance("confirm", Adw.ResponseAppearance.DESTRUCTIVE)
    dialog.set_default_response("cancel")
    dialog.set_close_response("cancel")
    dialog.connect("response", lambda _d, r: on_confirm() if r == "confirm" else None)
    dialog.present(parent)


def rename(parent, current, on_rename):
    entry = Gtk.Entry(text=current, activates_default=True)
    dialog = Adw.AlertDialog(heading="Rename Station", extra_child=entry)
    dialog.add_response("cancel", "Cancel")
    dialog.add_response("rename", "Rename")
    dialog.set_response_appearance("rename", Adw.ResponseAppearance.SUGGESTED)
    dialog.set_default_response("rename")
    dialog.set_close_response("cancel")

    def response(_dialog, name):
        text = entry.get_text().strip()
        if name == "rename" and text and text != current:
            on_rename(text)

    dialog.connect("response", response)
    dialog.present(parent)
    entry.grab_focus()


def _result_row(title, on_activate):
    row = Adw.ActionRow(title=title, use_markup=False, activatable=True)
    row.add_suffix(Gtk.Image(icon_name="go-next-symbolic"))
    row.connect("activated", lambda *_: on_activate())
    return row


class SearchDialog(Adw.Dialog):
    """Search Pandora for an artist or song and hand its music token to
    `on_pick`.  With `genres`, Pandora's genre stations are listed while
    the search field is empty."""

    def __init__(self, app, title, on_pick, genres=False):
        super().__init__(title=title, content_width=440, content_height=560)
        self._app = app
        self._on_pick = on_pick
        self._genres = genres

        self._entry = Gtk.SearchEntry(placeholder_text="Artist or song",
                                      margin_start=12, margin_end=12, margin_bottom=6)
        self._entry.connect("search-changed", lambda *_: self._search())
        self._group = Adw.PreferencesGroup()
        self._rows = []
        self._message = Adw.StatusPage(vexpand=True)
        self._message.add_css_class("compact")
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12,
                      margin_start=12, margin_end=12, margin_top=6, margin_bottom=12)
        box.append(self._group)
        box.append(self._message)
        view = Adw.ToolbarView(content=Gtk.ScrolledWindow(
            child=Adw.Clamp(child=box), hscrollbar_policy=Gtk.PolicyType.NEVER))
        view.add_top_bar(Adw.HeaderBar())
        view.add_top_bar(self._entry)
        self.set_child(view)
        self.set_focus(self._entry)
        self._search()

    def _show(self, group_title, rows, message=""):
        for row in self._rows:
            self._group.remove(row)
        self._rows = rows
        for row in rows:
            self._group.add(row)
        self._group.set_title(group_title)
        self._group.set_visible(bool(rows))
        self._message.set_title(message)
        self._message.set_visible(bool(message))

    def _pick(self, token):
        self.close()
        self._on_pick(token)

    def _search(self):
        text = self._entry.get_text().strip()
        if not text:
            self._show_genres()
            return

        def current():
            return self._entry.get_text().strip() == text

        def ok(results):
            if current():
                rows = [_result_row(name, lambda token=token: self._pick(token))
                        for name, token in results]
                self._show("Results", rows, "" if rows else "No Results")

        def error(err):
            if current():
                self._show("", [], str(err))

        self._app.pandora.search(text, ok, error)

    def _show_genres(self):
        if not self._genres:
            self._show("", [], "Search Pandora")
            return

        def ok(categories):
            self._app.genres = categories
            if not self._entry.get_text().strip():
                self._show_genres()

        if self._app.genres is None:
            self._show("", [], "Loading Genres…")
            self._app.pandora.fetch_genre_stations(
                ok, lambda err: self._show("", [], str(err)))
            return
        rows = []
        for category in self._app.genres:
            expander = Adw.ExpanderRow(title=category.get("categoryName", ""),
                                       use_markup=False)
            stations = sorted(category.get("stations", []),
                              key=lambda s: s.get("stationName", "").casefold())
            for station in stations:
                expander.add_row(_result_row(
                    station.get("stationName", ""),
                    lambda token=station.get("stationToken"): self._pick(token)))
            rows.append(expander)
        self._show("Genre Stations", rows)


class StationDialog(Adw.PreferencesDialog):
    """A station's seeds and song ratings, with the means to remove them
    and to add seeds."""

    def __init__(self, app, station, on_feedback_deleted):
        super().__init__(title=station.name, content_width=480, content_height=600)
        self._app = app
        self._pandora = app.pandora
        self._station = station
        self._on_feedback_deleted = on_feedback_deleted

        add = Gtk.Button(icon_name="list-add-symbolic", tooltip_text="Add Seed",
                         valign=Gtk.Align.CENTER)
        add.add_css_class("flat")
        add.connect("clicked", lambda *_: self._add_seed())
        self._seeds = Adw.PreferencesGroup(
            title="Seeds", description="The artists and songs this station is built from.",
            header_suffix=add)
        self._likes = Adw.PreferencesGroup(title="Liked Songs", visible=False)
        self._dislikes = Adw.PreferencesGroup(title="Disliked Songs", visible=False)
        self._status = Adw.PreferencesGroup(title="Loading…")
        page = Adw.PreferencesPage()
        for group in (self._status, self._seeds, self._likes, self._dislikes):
            page.add(group)
        self._seeds.set_visible(False)
        self.add(page)

        self._pandora.fetch_station_info(station, self._loaded, self._load_failed)

    def _error(self, err):
        self.add_toast(Adw.Toast(title=GLib.markup_escape_text(str(err))))

    def _load_failed(self, err):
        self._status.set_title(GLib.markup_escape_text(str(err)))

    def _loaded(self, info):
        self._status.set_visible(False)
        self._seeds.set_visible(True)
        for seed in info["seeds"]:
            self._add_seed_row(seed)
        for group, entries in ((self._likes, info["likes"]),
                               (self._dislikes, info["dislikes"])):
            group.set_visible(bool(entries))
            for feedback in entries:
                self._add_feedback_row(group, feedback)

    def _row(self, group, entry, tooltip, on_remove):
        """A row for a seed or feedback entry: song and artist, or artist."""
        song = entry.get("songName")
        row = Adw.ActionRow(title=song or entry.get("artistName", ""),
                            subtitle=entry.get("artistName", "") if song else "",
                            use_markup=False)
        button = Gtk.Button(icon_name="user-trash-symbolic", tooltip_text=tooltip,
                            valign=Gtk.Align.CENTER)
        button.add_css_class("flat")

        def clicked(_button):
            button.set_sensitive(False)
            on_remove(lambda: group.remove(row),
                      lambda err: (button.set_sensitive(True), self._error(err)))

        button.connect("clicked", clicked)
        row.add_suffix(button)
        group.add(row)

    def _add_seed_row(self, seed):
        self._row(self._seeds, seed, "Remove Seed",
                  lambda ok, error: self._pandora.remove_seed(seed["seedId"], ok, error))

    def _add_feedback_row(self, group, feedback):
        def remove(ok, error):
            def done():
                ok()
                self._on_feedback_deleted(feedback)
            self._pandora.delete_feedback(feedback["feedbackId"], done, error)
        self._row(group, feedback, "Remove Rating", remove)

    def _add_seed(self):
        def add(token):
            self._pandora.add_seed(self._station, token, self._add_seed_row, self._error)
        SearchDialog(self._app, "Add Seed", add).present(self)


def preferences(parent, app):
    settings = app.settings

    def combo(title, labels, values, key, changed=None, subtitle=""):
        row = Adw.ComboRow(title=title, subtitle=subtitle,
                           model=Gtk.StringList.new(labels))
        row.set_selected(values.index(settings[key]) if settings[key] in values else 0)

        def selected(*_):
            settings[key] = values[row.get_selected()]
            if changed:
                changed()

        row.connect("notify::selected", selected)
        return row

    playback = Adw.PreferencesGroup(title="Playback")
    playback.add(combo("Audio Quality", ["High", "Medium", "Low"], QUALITIES, "quality",
                       subtitle="Takes effect with the next song"))
    notify = Adw.SwitchRow(title="Song Notifications",
                           subtitle="Announce new songs while the window is in the background",
                           active=settings["notify"])
    notify.connect("notify::active",
                   lambda *_: settings.__setitem__("notify", notify.get_active()))
    playback.add(notify)

    stations = Adw.PreferencesGroup(title="Stations")
    stations.add(combo("Sort By", ["Date Created, Oldest First", "Date Created, Newest First",
                                   "Name, A to Z", "Name, Z to A"],
                       SORT_ORDERS, "sort", changed=parent.refresh_sort))

    page = Adw.PreferencesPage()
    page.add(playback)
    page.add(stations)
    dialog = Adw.PreferencesDialog(title="Preferences")
    dialog.add(page)
    dialog.present(parent)


def about(parent):
    Adw.AboutDialog(
        application_name="Hermes",
        application_icon=APP_ID,
        version=__version__,
        comments="A Pandora client for Linux.\n\nAn unofficial port of Hermes for macOS. "
                 "Not affiliated with or endorsed by Pandora.",
        website="https://github.com/HermesApp/Hermes",
        license_type=Gtk.License.MIT_X11,
        developers=["Alex Crichton (Hermes for macOS)", "Nicholas Riley (Hermes for macOS)",
                    "Winston Weinert (Hermes for macOS)"],
    ).present(parent)
