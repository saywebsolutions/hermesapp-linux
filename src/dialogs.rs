//! Dialogs: search, station editor, preferences, the album art, lyrics and small prompts.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, glib};

use crate::app::{App, Event, RECENT_SONGS};
use crate::lyrics::{lookup, shown};
use crate::net::Http;
use crate::pandora::{Entry, SORT_ORDERS, Song, Station, StationInfo, export_station, has_seed, sort_entries};
use crate::settings::{PROXY_KINDS, proxy_uri};
use crate::{APP_ID, autostart};

const QUALITIES: [&str; 3] = ["high", "medium", "low"];
/// The labels of `SORT_ORDERS`, in the same order. The station editor offers the first four only:
/// seeds and ratings are not played.
const SORT_LABELS: [&str; 5] = [
    "Date Created, Oldest First",
    "Date Created, Newest First",
    "Name, A to Z",
    "Name, Z to A",
    "Last Played, Newest First",
];

fn combo(title: &str, subtitle: &str, labels: &[&str], selected: usize) -> adw::ComboRow {
    let row = adw::ComboRow::builder()
        .title(title)
        .subtitle(subtitle)
        .model(&gtk::StringList::new(labels))
        .build();
    row.set_selected(selected as u32);
    row
}

pub fn confirm(
    parent: &impl IsA<gtk::Widget>,
    heading: &str,
    body: &str,
    action: &str,
    on_confirm: impl Fn() + 'static,
) {
    let dialog = adw::AlertDialog::new(Some(heading), Some(body));
    dialog.add_responses(&[("cancel", "Cancel"), ("confirm", action)]);
    dialog.set_response_appearance("confirm", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.connect_response(Some("confirm"), move |_, _| on_confirm());
    dialog.present(Some(parent));
}

pub fn rename(parent: &impl IsA<gtk::Widget>, current: &str, on_rename: impl Fn(String) + 'static) {
    let entry = gtk::Entry::builder().text(current).activates_default(true).build();
    let dialog = adw::AlertDialog::new(Some("Rename Station"), None);
    dialog.set_extra_child(Some(&entry));
    dialog.add_responses(&[("cancel", "Cancel"), ("rename", "Rename")]);
    dialog.set_response_appearance("rename", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("rename"));
    dialog.set_close_response("cancel");
    let (field, current) = (entry.clone(), current.to_string());
    dialog.connect_response(Some("rename"), move |_, _| {
        let name = field.text().trim().to_string();
        if !name.is_empty() && name != current {
            on_rename(name);
        }
    });
    dialog.present(Some(parent));
    entry.grab_focus();
}

fn result_row(title: &str, on_activate: impl Fn() + 'static) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .use_markup(false)
        .title(title)
        .activatable(true)
        .build();
    row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    row.connect_activated(move |_| on_activate());
    row
}

/// Search Pandora for an artist or song and hand its music token to `on_pick`. With `genres`,
/// Pandora's genre stations are listed while the search field is empty.
struct Search {
    app: Rc<App>,
    dialog: adw::Dialog,
    entry: gtk::SearchEntry,
    group: adw::PreferencesGroup,
    rows: RefCell<Vec<gtk::Widget>>,
    message: adw::StatusPage,
    genres: bool,
    on_pick: Box<dyn Fn(String)>,
}

pub fn search(
    parent: &impl IsA<gtk::Widget>,
    app: &Rc<App>,
    title: &str,
    genres: bool,
    on_pick: impl Fn(String) + 'static,
) {
    let entry = gtk::SearchEntry::builder()
        .placeholder_text("Artist or song")
        .margin_start(12)
        .margin_end(12)
        .margin_bottom(6)
        .build();
    let group = adw::PreferencesGroup::new();
    let message = adw::StatusPage::builder()
        .vexpand(true)
        .css_classes(["compact"])
        .build();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_start(12)
        .margin_end(12)
        .margin_top(6)
        .margin_bottom(12)
        .build();
    content.append(&group);
    content.append(&message);
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&adw::Clamp::builder().child(&content).build())
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    let view = adw::ToolbarView::builder().content(&scrolled).build();
    view.add_top_bar(&adw::HeaderBar::new());
    view.add_top_bar(&entry);
    let dialog = adw::Dialog::builder()
        .title(title)
        .content_width(440)
        .content_height(560)
        .child(&view)
        .build();
    dialog.set_focus(Some(&entry));

    let search = Rc::new(Search {
        app: app.clone(),
        dialog,
        entry,
        group,
        rows: RefCell::default(),
        message,
        genres,
        on_pick: Box::new(on_pick),
    });
    let this = search.clone();
    search.entry.connect_search_changed(move |_| this.search());
    search.search();
    search.dialog.present(Some(parent));
}

impl Search {
    fn show(&self, group_title: &str, rows: Vec<gtk::Widget>, message: &str) {
        for row in self.rows.replace(rows).iter() {
            self.group.remove(row);
        }
        for row in self.rows.borrow().iter() {
            self.group.add(row);
        }
        self.group.set_title(group_title);
        self.group.set_visible(!self.rows.borrow().is_empty());
        self.message.set_title(message);
        self.message.set_visible(!message.is_empty());
    }

    fn pick_row(self: &Rc<Self>, title: &str, token: &str) -> adw::ActionRow {
        let (this, token) = (self.clone(), token.to_string());
        result_row(title, move || {
            this.dialog.close();
            (this.on_pick)(token.clone());
        })
    }

    fn text(&self) -> String {
        self.entry.text().trim().to_string()
    }

    fn search(self: &Rc<Self>) {
        let text = self.text();
        if text.is_empty() {
            return self.show_genres();
        }
        let this = self.clone();
        glib::spawn_future_local(async move {
            let found = this.app.pandora.search(&text).await;
            if this.text() != text {
                return; // the user typed on; that text has its own search
            }
            match found {
                Ok(results) => {
                    let rows: Vec<gtk::Widget> = results
                        .iter()
                        .map(|(name, token)| this.pick_row(name, token).upcast())
                        .collect();
                    let message = if rows.is_empty() { "No Results" } else { "" };
                    this.show("Results", rows, message);
                }
                Err(error) => this.show("", Vec::new(), &error.to_string()),
            }
        });
    }

    fn show_genres(self: &Rc<Self>) {
        if !self.genres {
            return self.show("", Vec::new(), "Search Pandora");
        }
        let Some(genres) = self.app.genres.borrow().clone() else {
            self.show("", Vec::new(), "Loading Genres…");
            let this = self.clone();
            glib::spawn_future_local(async move {
                match this.app.pandora.fetch_genre_stations().await {
                    Ok(genres) => {
                        this.app.genres.replace(Some(genres));
                        if this.text().is_empty() {
                            this.show_genres();
                        }
                    }
                    Err(error) => this.show("", Vec::new(), &error.to_string()),
                }
            });
            return;
        };
        let mut rows = Vec::new();
        for genre in genres {
            let expander = adw::ExpanderRow::builder().use_markup(false).title(&genre.name).build();
            let mut stations = genre.stations;
            stations.sort_by_key(|(name, _)| name.to_lowercase());
            for (name, token) in &stations {
                expander.add_row(&self.pick_row(name, token));
            }
            rows.push(expander.upcast());
        }
        self.show("Genre Stations", rows, "");
    }
}

/// A station's seeds and song ratings, with the means to remove them and to add seeds.
struct Editor {
    app: Rc<App>,
    station: Station,
    dialog: adw::PreferencesDialog,
    seeds: adw::PreferencesGroup,
    likes: adw::PreferencesGroup,
    dislikes: adw::PreferencesGroup,
    status: adw::PreferencesGroup,
    sort: adw::PreferencesGroup,
    /// The station's seeds and ratings as they are now: loaded, plus added, minus removed.
    info: RefCell<StationInfo>,
    /// The index in `SORT_ORDERS` the rows are shown in; not saved.
    order: Cell<usize>,
    /// The rows shown, to take away when they are built again.
    rows: RefCell<Vec<(Kind, adw::ActionRow)>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Seed,
    Like,
    Dislike,
}

/// The list of the station's entries that rows of this kind show.
fn entries(info: &mut StationInfo, kind: Kind) -> &mut Vec<Entry> {
    match kind {
        Kind::Seed => &mut info.seeds,
        Kind::Like => &mut info.likes,
        Kind::Dislike => &mut info.dislikes,
    }
}

pub fn station(parent: &impl IsA<gtk::Widget>, app: &Rc<App>, station: &Station) {
    let add = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text("Add Seed")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    let seeds = adw::PreferencesGroup::builder()
        .title("Seeds")
        .description("The artists and songs this station is built from.")
        .header_suffix(&add)
        .visible(false)
        .build();
    let order = combo("Sort By", "", &SORT_LABELS[..4], 0);
    // In the group that shows once the seeds and ratings have loaded, so it waits for them.
    let export = gtk::Button::builder()
        .label("Export…")
        .valign(gtk::Align::Center)
        .build();
    let sort = adw::PreferencesGroup::builder()
        .header_suffix(&export)
        .visible(false)
        .build();
    sort.add(&order);
    let editor = Rc::new(Editor {
        app: app.clone(),
        station: station.clone(),
        dialog: adw::PreferencesDialog::builder()
            .title(&station.name)
            .content_width(480)
            .content_height(600)
            .build(),
        seeds,
        likes: adw::PreferencesGroup::builder()
            .title("Liked Songs")
            .visible(false)
            .build(),
        dislikes: adw::PreferencesGroup::builder()
            .title("Disliked Songs")
            .visible(false)
            .build(),
        status: adw::PreferencesGroup::builder().title("Loading…").build(),
        sort,
        info: RefCell::default(),
        order: Cell::new(0),
        rows: RefCell::default(),
    });
    let page = adw::PreferencesPage::new();
    for group in [
        &editor.status,
        &editor.sort,
        &editor.seeds,
        &editor.likes,
        &editor.dislikes,
    ] {
        page.add(group);
    }
    editor.dialog.add(&page);

    let this = editor.clone();
    add.connect_clicked(move |button| {
        let editor = this.clone();
        search(button, &this.app, "Add Seed", false, move |token| {
            editor.add_seed(token)
        });
    });
    let this = editor.clone();
    export.connect_clicked(move |_| this.export());
    let this = editor.clone();
    order.connect_selected_notify(move |row| {
        this.order.set(row.selected() as usize);
        this.rebuild();
    });
    let this = editor.clone();
    glib::spawn_future_local(async move {
        match this.app.pandora.fetch_station_info(&this.station.token).await {
            Ok(info) => {
                this.status.set_visible(false);
                this.sort.set_visible(true);
                this.info.replace(info);
                this.rebuild();
            }
            Err(error) => this.status.set_title(&glib::markup_escape_text(&error.to_string())),
        }
    });
    editor.dialog.present(Some(parent));
}

impl Editor {
    fn group(&self, kind: Kind) -> &adw::PreferencesGroup {
        match kind {
            Kind::Seed => &self.seeds,
            Kind::Like => &self.likes,
            Kind::Dislike => &self.dislikes,
        }
    }

    /// Shows the seeds and ratings again, in the chosen order.
    fn rebuild(self: &Rc<Self>) {
        for (kind, row) in self.rows.take() {
            self.group(kind).remove(&row);
        }
        let order = SORT_ORDERS[self.order.get()];
        let mut info = self.info.borrow_mut();
        for kind in [Kind::Seed, Kind::Like, Kind::Dislike] {
            let sorted = sort_entries(entries(&mut info, kind), order);
            self.group(kind).set_visible(kind == Kind::Seed || !sorted.is_empty());
            for entry in sorted {
                self.add_row(kind, entry);
            }
        }
    }

    fn error(&self, error: &crate::pandora::Error) {
        self.dialog
            .add_toast(adw::Toast::new(&glib::markup_escape_text(&error.to_string())));
    }

    /// A row for a seed or a rating: song and artist, or artist, with a button that removes it.
    fn add_row(self: &Rc<Self>, kind: Kind, entry: Entry) {
        let subtitle = if entry.song.is_empty() { "" } else { &entry.artist };
        let row = adw::ActionRow::builder()
            .use_markup(false)
            .title(entry.title())
            .subtitle(subtitle)
            .build();
        let button = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text(if kind == Kind::Seed {
                "Remove Seed"
            } else {
                "Remove Rating"
            })
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        row.add_suffix(&button);
        self.group(kind).add(&row);
        self.rows.borrow_mut().push((kind, row.clone()));

        let this = self.clone();
        button.connect_clicked(move |button| {
            button.set_sensitive(false);
            let (this, entry, button) = (this.clone(), entry.clone(), button.clone());
            glib::spawn_future_local(async move {
                let removed = match kind {
                    Kind::Seed => this.app.pandora.remove_seed(&entry.id).await,
                    _ => this.app.pandora.delete_feedback(&entry.id).await,
                };
                match removed {
                    Ok(()) => {
                        entries(&mut this.info.borrow_mut(), kind).retain(|kept| kept.id != entry.id);
                        if kind != Kind::Seed {
                            this.app.feedback_deleted(&this.station, &entry);
                        }
                        this.rebuild();
                    }
                    Err(error) => {
                        button.set_sensitive(true);
                        this.error(&error);
                    }
                }
            });
        });
    }

    /// Writes what the editor shows to a file the user picks.
    fn export(self: &Rc<Self>) {
        let file_dialog = gtk::FileDialog::builder()
            .initial_name(format!("{}.json", self.station.name))
            .build();
        let parent = self.dialog.root().and_downcast::<gtk::Window>();
        let this = self.clone();
        glib::spawn_future_local(async move {
            // An error here is the dialog cancelled: nothing to write.
            let Ok(file) = file_dialog.save_future(parent.as_ref()).await else {
                return;
            };
            let Some(path) = file.path() else {
                return this.dialog.add_toast(adw::Toast::new("Cannot write to this place"));
            };
            let text = export_station(&this.station.name, &this.info.borrow());
            let toast = match std::fs::write(&path, text) {
                Ok(()) => "Station exported".to_string(),
                Err(error) => format!("Could not export: {error}"),
            };
            this.dialog
                .add_toast(adw::Toast::new(&glib::markup_escape_text(&toast)));
        });
    }

    fn add_seed(self: &Rc<Self>, music_token: String) {
        if has_seed(&self.info.borrow().seeds, &music_token) {
            return self.dialog.add_toast(adw::Toast::new("Already a seed of this station"));
        }
        let this = self.clone();
        glib::spawn_future_local(async move {
            match this.app.pandora.add_seed(&this.station.token, &music_token).await {
                Ok(seed) => {
                    this.info.borrow_mut().seeds.push(seed);
                    this.rebuild();
                }
                Err(error) => this.error(&error),
            }
        });
    }
}

pub fn preferences(parent: &impl IsA<gtk::Widget>, app: &Rc<App>, http: &Http) {
    let values = app.settings.get();
    let position = |values: &[&str], current: &str| values.iter().position(|value| *value == current).unwrap_or(0);

    let playback = adw::PreferencesGroup::builder().title("Playback").build();
    let quality = combo(
        "Audio Quality",
        "Takes effect with the next song",
        &["High", "Medium", "Low"],
        position(&QUALITIES, &values.quality),
    );
    let settings = app.settings.clone();
    quality.connect_selected_notify(move |row| {
        settings.update(|values| values.quality = QUALITIES[row.selected() as usize].to_string());
    });
    playback.add(&quality);
    let notify = adw::SwitchRow::builder()
        .title("Song Notifications")
        .subtitle("Announce new songs while the window is in the background")
        .active(values.notify)
        .build();
    let settings = app.settings.clone();
    notify.connect_active_notify(move |row| settings.update(|values| values.notify = row.is_active()));
    playback.add(&notify);
    let launch = adw::SwitchRow::builder()
        .title("Play on launch")
        .subtitle("Start the last station when Hermes opens")
        .active(values.play_on_launch)
        .build();
    let settings = app.settings.clone();
    launch.connect_active_notify(move |row| settings.update(|values| values.play_on_launch = row.is_active()));
    playback.add(&launch);
    let lock = adw::SwitchRow::builder()
        .title("Pause on screen lock")
        .subtitle("Pause when the screen locks and play again on unlock")
        .active(values.pause_on_lock)
        .build();
    let settings = app.settings.clone();
    lock.connect_active_notify(move |row| settings.update(|values| values.pause_on_lock = row.is_active()));
    playback.add(&lock);
    let skip = adw::SwitchRow::builder()
        .title("Skip songs heard recently")
        .subtitle(format!("Skip a song that is among the last {RECENT_SONGS} played"))
        .active(values.skip_recent)
        .build();
    let settings = app.settings.clone();
    skip.connect_active_notify(move |row| settings.update(|values| values.skip_recent = row.is_active()));
    playback.add(&skip);
    let awake = adw::SwitchRow::builder()
        .title("Keep the computer awake while playing")
        .subtitle("The screen may still switch off")
        .active(values.keep_awake)
        .build();
    let this = app.clone();
    awake.connect_active_notify(move |row| {
        this.settings.update(|values| values.keep_awake = row.is_active());
        this.emit(Event::State);
    });
    playback.add(&awake);

    let stations = adw::PreferencesGroup::builder().title("Stations").build();
    let sort = combo("Sort By", "", &SORT_LABELS, position(&SORT_ORDERS, &values.sort));
    let this = app.clone();
    sort.connect_selected_notify(move |row| {
        this.settings
            .update(|values| values.sort = SORT_ORDERS[row.selected() as usize].to_string());
        this.emit(Event::Stations);
    });
    stations.add(&sort);

    let system = adw::PreferencesGroup::builder().title("System").build();
    let login = adw::SwitchRow::builder()
        .title("Start at Login")
        .subtitle("Starts in the tray and resumes the last station")
        .active(autostart::enabled())
        .build();
    let dialog = adw::PreferencesDialog::builder().title("Preferences").build();
    let toasts = dialog.clone();
    login.connect_active_notify(move |row| {
        if let Err(error) = autostart::set(row.is_active()) {
            toasts.add_toast(adw::Toast::new(&glib::markup_escape_text(&format!(
                "Start at login: {error}"
            ))));
        }
    });
    system.add(&login);

    let proxy = adw::PreferencesGroup::builder()
        .title("Proxy")
        .description("Without one, the system proxy settings apply")
        .build();
    let kind = combo(
        "Kind",
        "",
        &["None", "HTTP", "SOCKS"],
        position(&PROXY_KINDS, &values.proxy_kind),
    );
    let host = adw::EntryRow::builder().title("Host").text(&values.proxy_host).build();
    let port = adw::EntryRow::builder()
        .title("Port")
        .text(values.proxy_port.map(|port| port.to_string()).unwrap_or_default())
        .build();
    let audio = adw::SwitchRow::builder()
        .title("Audio too")
        .subtitle("Takes effect with the next song")
        .active(values.proxy_audio)
        .build();
    let apply = gtk::Button::builder()
        .label("Apply")
        .valign(gtk::Align::Center)
        .css_classes(["suggested-action"])
        .build();
    let (settings, http, toasts) = (app.settings.clone(), http.clone(), dialog.clone());
    let fields = (kind.clone(), host.clone(), port.clone(), audio.clone());
    apply.connect_clicked(move |_| {
        let (kind, host, port, audio) = &fields;
        let kind = PROXY_KINDS[kind.selected() as usize];
        let uri = match proxy_uri(kind, &host.text(), &port.text()) {
            Ok(uri) => uri,
            Err(error) => return toasts.add_toast(adw::Toast::new(&glib::markup_escape_text(&error))),
        };
        settings.update(|values| {
            values.proxy_kind = kind.to_string();
            values.proxy_host = host.text().trim().to_string();
            values.proxy_port = port.text().trim().parse().ok();
            values.proxy_audio = audio.is_active();
        });
        http.set_proxy(uri.as_deref());
        toasts.add_toast(adw::Toast::new("Proxy saved"));
    });
    proxy.add(&kind);
    proxy.add(&host);
    proxy.add(&port);
    proxy.add(&audio);
    proxy.set_header_suffix(Some(&apply));

    let page = adw::PreferencesPage::new();
    page.add(&playback);
    page.add(&stations);
    page.add(&system);
    page.add(&proxy);
    dialog.add(&page);
    dialog.present(Some(parent));
}

/// The album art, as large as the window allows. A click anywhere or Escape closes it.
pub fn art(parent: &impl IsA<gtk::Widget>, art: &gdk::Paintable) {
    let picture = gtk::Picture::builder()
        .paintable(art)
        .content_fit(gtk::ContentFit::Contain)
        .can_shrink(true)
        .build();
    let dialog = adw::Dialog::builder()
        .title("Album Art")
        .content_width(art.intrinsic_width())
        .content_height(art.intrinsic_height())
        .child(&picture)
        .build();
    let click = gtk::GestureClick::new();
    let weak = dialog.downgrade();
    click.connect_released(move |_, _, _, _| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    picture.add_controller(click);
    dialog.present(Some(parent));
}

/// The lyrics of `song`, looked up when the dialog opens, as plain text that can be selected.
pub fn lyrics(parent: &impl IsA<gtk::Widget>, http: &Http, song: &Song) {
    let text = gtk::TextView::builder()
        .editable(false)
        .cursor_visible(false)
        .wrap_mode(gtk::WrapMode::WordChar)
        .left_margin(18)
        .right_margin(18)
        .top_margin(12)
        .bottom_margin(18)
        .build();
    text.buffer().set_text("Looking up lyrics…");
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&text)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    let view = adw::ToolbarView::builder().content(&scrolled).build();
    view.add_top_bar(&adw::HeaderBar::new());
    adw::Dialog::builder()
        .title(format!("{} – {}", song.title, song.artist))
        .content_width(440)
        .content_height(560)
        .child(&view)
        .build()
        .present(Some(parent));
    let (http, song) = (http.clone(), song.clone());
    glib::spawn_future_local(async move {
        text.buffer().set_text(&shown(lookup(&http, &song).await));
    });
}

pub fn about(parent: &impl IsA<gtk::Widget>) {
    adw::AboutDialog::builder()
        .application_name("Hermes")
        .application_icon(APP_ID)
        .version(env!("CARGO_PKG_VERSION"))
        .comments(
            "A Pandora client for Linux.\n\nAn unofficial port of Hermes for macOS. \
             Not affiliated with or endorsed by Pandora.",
        )
        .website("https://github.com/HermesApp/Hermes")
        .license_type(gtk::License::MitX11)
        .developers([
            "Alex Crichton (Hermes for macOS)",
            "Nicholas Riley (Hermes for macOS)",
            "Winston Weinert (Hermes for macOS)",
        ])
        .build()
        .present(Some(parent));
}
