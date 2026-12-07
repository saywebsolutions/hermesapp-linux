//! The main window: sign-in, station list, history and the player.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, gio, glib, pango};

use crate::app::{Again, App, Bookmark, Event, Screen, TIRED_UNDO_SECONDS};
use crate::lyrics::Fetch;
use crate::net::Http;
use crate::pandora::{Song, Station, quickmix_choice, sort_stations};
use crate::player::{Playback, Seek, seek_target};
use crate::{controls, dialogs, settings};

fn clock(seconds: Option<f64>) -> String {
    match seconds {
        None => "-:--".to_string(),
        Some(seconds) => format!("{}:{:02}", seconds as u64 / 60, seconds as u64 % 60),
    }
}

fn icon_button(icon: &str, tooltip: &str, css: &[&str]) -> gtk::Button {
    gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .valign(gtk::Align::Center)
        .css_classes(css.to_vec())
        .build()
}

fn label(css: &[&str]) -> gtk::Label {
    gtk::Label::builder()
        .ellipsize(pango::EllipsizeMode::End)
        .css_classes(css.to_vec())
        .build()
}

fn menu_item(text: &str, action: &str, target: &glib::Variant) -> gio::MenuItem {
    let item = gio::MenuItem::new(Some(text), None);
    item.set_action_and_target_value(Some(action), Some(target));
    item
}

pub struct Window {
    app: Rc<App>,
    /// Fetches the album art. It shares its session, and so its proxy, with the Pandora client.
    pub http: Http,
    pub window: adw::ApplicationWindow,
    root: gtk::Stack,
    toasts: adw::ToastOverlay,
    /// The toast of the last song skipped as tired.
    tired_toast: RefCell<Option<adw::Toast>>,
    // Sign-in.
    username: adw::EntryRow,
    password: adw::PasswordEntryRow,
    login_error: gtk::Label,
    sign_in_button: gtk::Button,
    /// The Accounts menu, in the main menu and on the sign-in page.
    accounts: gio::Menu,
    // Sidebar.
    filter: gtk::SearchEntry,
    stations: gtk::ListBox,
    /// The stations of the list's rows, in the same order.
    rows: RefCell<Vec<Station>>,
    history: gtk::ListBox,
    split: adw::OverlaySplitView,
    /// The button that shows and hides the sidebar.
    toggle: gtk::ToggleButton,
    /// The window's size before compact mode, to go back to.
    size_before_compact: Cell<Option<(i32, i32)>>,
    // Content.
    title: adw::WindowTitle,
    content: gtk::Stack,
    status: adw::StatusPage,
    status_button: gtk::Button,
    // Player.
    art: gtk::Picture,
    art_stack: gtk::Stack,
    /// The address of the art that is shown or on its way.
    art_url: Rc<RefCell<String>>,
    song_title: gtk::Label,
    song_artist: gtk::Label,
    song_album: gtk::Label,
    progress: gtk::ProgressBar,
    /// The progress bar is being dragged: the timer leaves it alone.
    dragging: Cell<bool>,
    time: gtk::Label,
    like: gtk::ToggleButton,
    dislike: gtk::Button,
    playpause: gtk::Button,
    more: gtk::MenuButton,
    volume: gtk::ScaleButton,
    /// The main menu's section with the account line and Sign Out.
    account: gio::Menu,
}

impl Window {
    pub fn new(application: &adw::Application, app: Rc<App>, http: Http) -> Rc<Window> {
        // -- sign-in ----------------------------------------------------------------------------
        let username = adw::EntryRow::builder().title("Email").build();
        let password = adw::PasswordEntryRow::builder().title("Password").build();
        let fields = adw::PreferencesGroup::new();
        fields.add(&username);
        fields.add(&password);
        let login_error = gtk::Label::builder()
            .wrap(true)
            .visible(false)
            .css_classes(["error"])
            .build();
        let sign_in_button = gtk::Button::builder()
            .label("Sign In")
            .halign(gtk::Align::Center)
            .css_classes(["suggested-action", "pill"])
            .build();
        let form = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .valign(gtk::Align::Center)
            .margin_start(24)
            .margin_end(24)
            .build();
        let heading = label(&["title-1"]);
        heading.set_label("Sign in to Pandora");
        form.append(&heading);
        form.append(&fields);
        form.append(&login_error);
        form.append(&sign_in_button);
        let login = adw::ToolbarView::builder()
            .content(&adw::Clamp::builder().child(&form).maximum_size(380).build())
            .build();
        let accounts = gio::Menu::new();
        let login_bar = adw::HeaderBar::builder().show_title(false).build();
        login_bar.pack_end(
            &gtk::MenuButton::builder()
                .icon_name("system-users-symbolic")
                .menu_model(&accounts)
                .tooltip_text("Accounts")
                .build(),
        );
        login.add_top_bar(&login_bar);

        // -- sidebar: stations and history ------------------------------------------------------
        let filter = gtk::SearchEntry::builder()
            .placeholder_text("Filter stations")
            .margin_start(8)
            .margin_end(8)
            .margin_top(4)
            .build();
        let stations = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Single)
            .css_classes(["navigation-sidebar"])
            .build();
        let station_page = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .build();
        station_page.append(&filter);
        let scrolled = |child: &gtk::ListBox| {
            gtk::ScrolledWindow::builder()
                .child(child)
                .vexpand(true)
                .hscrollbar_policy(gtk::PolicyType::Never)
                .build()
        };
        station_page.append(&scrolled(&stations));

        let history = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["navigation-sidebar"])
            .build();
        history.set_placeholder(Some(
            &adw::StatusPage::builder()
                .title("No History")
                .description("Songs you play appear here.")
                .build(),
        ));

        let pages = adw::ViewStack::new();
        pages.add_titled_with_icon(&station_page, Some("stations"), "Stations", "audio-x-generic-symbolic");
        pages.add_titled_with_icon(
            &scrolled(&history),
            Some("history"),
            "History",
            "document-open-recent-symbolic",
        );
        let new_station = icon_button("list-add-symbolic", "New Station", &[]);
        new_station.set_action_name(Some("app.new-station"));
        let switcher = adw::ViewSwitcher::builder()
            .stack(&pages)
            .policy(adw::ViewSwitcherPolicy::Wide)
            .build();
        let sidebar_bar = adw::HeaderBar::builder().title_widget(&switcher).build();
        sidebar_bar.pack_start(&new_station);
        let sidebar = adw::ToolbarView::builder().content(&pages).build();
        sidebar.add_top_bar(&sidebar_bar);

        // -- content: the player, or a status page when there is nothing to play ----------------
        let status_button = gtk::Button::builder()
            .label("Retry")
            .halign(gtk::Align::Center)
            .css_classes(["pill"])
            .build();
        let status = adw::StatusPage::builder().child(&status_button).build();

        let art = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Cover)
            .can_shrink(true)
            .build();
        art.set_cursor_from_name(Some("pointer"));
        let placeholder = gtk::Image::builder()
            .icon_name("audio-x-generic-symbolic")
            .pixel_size(96)
            .css_classes(["dim-label"])
            .build();
        let art_stack = gtk::Stack::builder()
            .overflow(gtk::Overflow::Hidden)
            .halign(gtk::Align::Center)
            .width_request(controls::layout(false).art_size)
            .height_request(controls::layout(false).art_size)
            .css_classes(["card"])
            .build();
        art_stack.add_named(&placeholder, Some("none"));
        art_stack.add_named(&art, Some("art"));

        let song_title = label(&["title-2"]);
        let song_artist = label(&[]);
        let song_album = label(&["dim-label"]);
        let progress = gtk::ProgressBar::builder().margin_top(6).build();
        let time = label(&["caption", "numeric", "dim-label"]);

        let like = gtk::ToggleButton::builder()
            .icon_name("hermes-thumbs-up-symbolic")
            .tooltip_text("Like")
            .valign(gtk::Align::Center)
            .css_classes(["circular"])
            .build();
        let dislike = icon_button("hermes-thumbs-down-symbolic", "Dislike", &["circular"]);
        let playpause = icon_button(
            "media-playback-start-symbolic",
            "Play",
            &["circular", "suggested-action", "hermes-play"],
        );
        let next = icon_button("media-skip-forward-symbolic", "Next Song", &["circular"]);
        next.set_action_name(Some("app.next"));
        playpause.set_action_name(Some("app.playpause"));

        let more_menu = gio::Menu::new();
        let section = gio::Menu::new();
        section.append(Some("Play Again"), Some("win.play-again"));
        section.append(Some("Tired of This Song"), Some("app.tired"));
        section.append(Some("Bookmark Song"), Some("win.bookmark-song"));
        section.append(Some("Bookmark Artist"), Some("win.bookmark-artist"));
        more_menu.append_section(None, &section);
        let section = gio::Menu::new();
        section.append(Some("Stop After This Song"), Some("app.stop-after"));
        section.append(Some("Quit After This Song"), Some("app.quit-after"));
        more_menu.append_section(None, &section);
        let section = gio::Menu::new();
        for (text, kind) in [("Song", "title"), ("Artist", "artist"), ("Album", "album")] {
            section.append(
                Some(&format!("Open {text} on Pandora")),
                Some(&format!("win.open-{kind}")),
            );
        }
        section.append(Some("Copy Link to Song"), Some("win.copy-link"));
        more_menu.append_section(None, &section);
        let more = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .menu_model(&more_menu)
            .tooltip_text("More")
            .valign(gtk::Align::Center)
            .css_classes(["circular"])
            .build();

        let volume = gtk::ScaleButton::new(
            0.0,
            1.0,
            0.05,
            &[
                "audio-volume-muted-symbolic",
                "audio-volume-high-symbolic",
                "audio-volume-low-symbolic",
                "audio-volume-medium-symbolic",
            ],
        );
        volume.set_value(app.player.volume());
        volume.set_tooltip_text(Some("Volume"));
        volume.set_valign(gtk::Align::Center);
        volume.add_css_class("circular");

        let controls = gtk::Box::builder()
            .spacing(12)
            .halign(gtk::Align::Center)
            .margin_top(6)
            .build();
        controls.append(&like);
        controls.append(&dislike);
        controls.append(&playpause);
        controls.append(&next);
        controls.append(&more);
        controls.append(&volume);

        let player = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .valign(gtk::Align::Center)
            .margin_top(18)
            .margin_bottom(18)
            .margin_start(18)
            .margin_end(18)
            .build();
        player.append(&art_stack);
        player.append(&gtk::Box::builder().height_request(6).build());
        player.append(&song_title);
        player.append(&song_artist);
        player.append(&song_album);
        player.append(&progress);
        player.append(&time);
        player.append(&controls);

        let content = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .build();
        content.add_named(&status, Some("status"));
        content.add_named(
            &adw::Clamp::builder().child(&player).maximum_size(360).build(),
            Some("player"),
        );

        let menu = gio::Menu::new();
        let section = gio::Menu::new();
        section.append(Some("Preferences"), Some("app.preferences"));
        let on_x11 =
            gdk::Display::default().is_some_and(|display| settings::offers_always_on_top(display.type_().name()));
        if on_x11 {
            section.append(Some("Always on Top"), Some("win.always-on-top"));
        }
        section.append(Some("Compact Mode"), Some("win.compact-mode"));
        section.append_submenu(Some("Accounts"), &accounts);
        menu.append_section(None, &section);
        // The account line and Sign Out; filled in by refresh_account.
        let account = gio::Menu::new();
        menu.append_section(None, &account);
        let section = gio::Menu::new();
        section.append(Some("About Hermes"), Some("app.about"));
        section.append(Some("Quit"), Some("app.quit"));
        menu.append_section(None, &section);

        let title = adw::WindowTitle::new("Hermes", "");
        let split = adw::OverlaySplitView::builder()
            .sidebar(&sidebar)
            .min_sidebar_width(280.0)
            .max_sidebar_width(320.0)
            .build();
        let toggle = gtk::ToggleButton::builder()
            .icon_name("sidebar-show-symbolic")
            .tooltip_text("Toggle Sidebar")
            .valign(gtk::Align::Center)
            .build();
        split
            .bind_property("show-sidebar", &toggle, "active")
            .bidirectional()
            .sync_create()
            .build();
        let content_bar = adw::HeaderBar::builder().title_widget(&title).build();
        content_bar.pack_start(&toggle);
        content_bar.pack_end(
            &gtk::MenuButton::builder()
                .icon_name("open-menu-symbolic")
                .menu_model(&menu)
                .tooltip_text("Main Menu")
                .primary(true)
                .build(),
        );
        let content_view = adw::ToolbarView::builder().content(&content).build();
        content_view.add_top_bar(&content_bar);
        split.set_content(Some(&content_view));

        // -- the window -------------------------------------------------------------------------
        let root = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .build();
        let spinner = gtk::Spinner::builder()
            .spinning(true)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .width_request(32)
            .height_request(32)
            .build();
        root.add_named(&spinner, Some("loading"));
        root.add_named(&login, Some("login"));
        root.add_named(&split, Some("main"));
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&root));
        let window = adw::ApplicationWindow::builder()
            .application(application)
            .title("Hermes")
            .default_width(controls::FULL_SIZE.0)
            .default_height(controls::FULL_SIZE.1)
            .content(&toasts)
            .build();
        let narrow =
            adw::Breakpoint::new(adw::BreakpointCondition::parse("max-width: 600sp").expect("a valid condition"));
        narrow.add_setter(&split, "collapsed", Some(&true.to_value()));
        window.add_breakpoint(narrow);

        let this = Rc::new(Window {
            app,
            http,
            window,
            root,
            toasts,
            tired_toast: RefCell::default(),
            username,
            password,
            login_error,
            sign_in_button,
            accounts,
            filter,
            stations,
            rows: RefCell::default(),
            history,
            split,
            toggle,
            size_before_compact: Cell::default(),
            title,
            content,
            status,
            status_button,
            art,
            art_stack,
            art_url: Rc::default(),
            song_title,
            song_artist,
            song_album,
            progress,
            dragging: Cell::default(),
            time,
            like,
            dislike,
            playpause,
            more,
            volume,
            account,
        });
        this.connect();
        this.add_actions();
        if on_x11 {
            this.add_always_on_top();
        }
        this.add_compact_mode(application);
        this.add_accounts();
        this.refresh_accounts();
        this.refresh_stations();
        this.refresh_history();
        this.refresh_song();
        this.refresh_screen();
        this
    }

    /// Wires the widgets and the application's events to the methods below. Every closure holds
    /// the window weakly, so the widgets do not keep it alive.
    fn connect(self: &Rc<Self>) {
        /// A closure that runs its body with the window, as long as there is one.
        macro_rules! on {
            (|$this:ident $(, $argument:pat_param)*| $body:expr) => {{
                let weak = Rc::downgrade(self);
                move |$($argument),*| {
                    if let Some($this) = weak.upgrade() {
                        $body
                    }
                }
            }};
        }
        self.password.connect_entry_activated(on!(|this, _| this.sign_in()));
        self.sign_in_button.connect_clicked(on!(|this, _| this.sign_in()));
        self.status_button.connect_clicked(on!(|this, _| this.app.retry()));
        self.like.connect_clicked(on!(|this, _| this.app.like()));
        self.dislike.connect_clicked(on!(|this, _| this.app.dislike()));
        // The picture is only shown, and so only clicked, when there is art; the placeholder is not.
        let click = gtk::GestureClick::new();
        click.connect_released(on!(|this, _, _, _, _| {
            if let Some(art) = this.art.paintable() {
                dialogs::art(&this.window, &art);
            }
        }));
        self.art.add_controller(click);
        self.filter
            .connect_search_changed(on!(|this, _| this.stations.invalidate_filter()));
        self.volume.connect_value_changed(on!(|this, _, value| {
            if (value - this.app.player.volume()).abs() > 0.001 {
                this.app.set_volume(value);
            }
        }));
        self.stations.connect_row_activated(on!(|this, _, row| {
            let station = this.rows.borrow().get(row.index() as usize).cloned();
            if let Some(station) = station {
                this.play(station);
            }
        }));
        let weak = Rc::downgrade(self);
        self.stations.set_filter_func(move |row| {
            let Some(this) = weak.upgrade() else { return true };
            let rows = this.rows.borrow();
            rows.get(row.index() as usize).is_none_or(|station| this.shows(station))
        });
        // A click seeks at once; a drag shows where it is and seeks when the button is let go.
        let drag = gtk::GestureDrag::new();
        drag.connect_drag_begin(on!(|this, _, x, _| this.drag_to(x, false)));
        let moved = |gesture: &gtk::GestureDrag, dx: f64| gesture.start_point().map_or(dx, |(x, _)| x + dx);
        drag.connect_drag_update(on!(|this, gesture, dx, _| this.drag_to(moved(gesture, dx), false)));
        drag.connect_drag_end(on!(|this, gesture, dx, _| this.drag_to(moved(gesture, dx), true)));
        self.progress.add_controller(drag);
        self.app.listen(on!(|this, event| this.on_event(event)));
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(500), move || match weak.upgrade() {
            Some(this) => {
                this.tick();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
    }

    fn add_actions(self: &Rc<Self>) {
        let add =
            |name: &str, parameter: Option<&glib::VariantTy>, run: Box<dyn Fn(&Rc<Window>, Option<&glib::Variant>)>| {
                let action = gio::SimpleAction::new(name, parameter);
                let weak = Rc::downgrade(self);
                action.connect_activate(move |_, parameter| {
                    if let Some(this) = weak.upgrade() {
                        run(&this, parameter);
                    }
                });
                self.window.add_action(&action);
            };
        // An action on the station with the token it is given, if that station still exists.
        let station = |run: fn(&Rc<Window>, Station)| -> Box<dyn Fn(&Rc<Window>, Option<&glib::Variant>)> {
            Box::new(move |this, token| {
                let token = token.and_then(|token| token.str().map(str::to_string));
                let found = this
                    .app
                    .pandora
                    .stations()
                    .into_iter()
                    .find(|station| Some(&station.token) == token.as_ref());
                if let Some(found) = found {
                    run(this, found);
                }
            })
        };
        // An action on the history song at the index it is given, if there is one.
        let history = |run: Box<dyn Fn(&Rc<Window>, Song)>| -> Box<dyn Fn(&Rc<Window>, Option<&glib::Variant>)> {
            Box::new(move |this, index| {
                let index = index.and_then(|index| index.get::<i32>()).unwrap_or(-1);
                if let Some(song) = this.app.history().get(index as usize) {
                    run(this, song.clone());
                }
            })
        };
        let rate = |liked: bool| history(Box::new(move |this, song| this.app.rate(song, liked)));
        let text = Some(glib::VariantTy::STRING);
        add(
            "station-rename",
            text,
            station(|this, station| this.rename_station(station)),
        );
        add(
            "station-edit",
            text,
            station(|this, station| dialogs::station(&this.window, &this.app, &station)),
        );
        add(
            "station-delete",
            text,
            station(|this, station| this.delete_station(station)),
        );
        add("history-like", Some(glib::VariantTy::INT32), rate(true));
        add("history-dislike", Some(glib::VariantTy::INT32), rate(false));
        add(
            "history-lyrics",
            Some(glib::VariantTy::INT32),
            history(Box::new(|this, song| dialogs::lyrics(&this.window, &this.http, &song))),
        );
        add(
            "history-copy-link",
            Some(glib::VariantTy::INT32),
            history(Box::new(|this, song| this.copy_link(&song))),
        );
        for (name, chosen) in [("play-again", Again::Current), ("play-again-previous", Again::Previous)] {
            add(name, None, Box::new(move |this, _| this.app.play_again(chosen)));
        }
        add(
            "copy-link",
            None,
            Box::new(|this, _| {
                if let Some(song) = this.app.player.song() {
                    this.copy_link(&song);
                }
            }),
        );
        for (name, kind) in [("song", Bookmark::Song), ("artist", Bookmark::Artist)] {
            add(
                &format!("history-bookmark-{name}"),
                Some(glib::VariantTy::INT32),
                history(Box::new(move |this, song| this.app.bookmark(song, kind))),
            );
            add(
                &format!("bookmark-{name}"),
                None,
                Box::new(move |this, _| {
                    if let Some(song) = this.app.player.song() {
                        this.app.bookmark(song, kind);
                    }
                }),
            );
        }
        add(
            "open-url",
            text,
            Box::new(|_, url| open(url.and_then(|url| url.str()).unwrap_or_default())),
        );
        let urls: [(&str, fn(&Song) -> &String); 3] = [
            ("title", |song| &song.title_url),
            ("artist", |song| &song.artist_url),
            ("album", |song| &song.album_url),
        ];
        for (kind, url) in urls {
            let run = move |this: &Rc<Window>, _: Option<&glib::Variant>| {
                if let Some(song) = this.app.player.song() {
                    open(url(&song));
                }
            };
            add(&format!("open-{kind}"), None, Box::new(run));
        }
    }

    /// The Accounts menu's actions: switch to an account (the one in use has the radio mark), add
    /// one, forget one.
    fn add_accounts(self: &Rc<Self>) {
        let text = Some(glib::VariantTy::STRING);
        let in_use = self.app.settings.get().account.to_variant();
        let switch = gio::SimpleAction::new_stateful("account", text, &in_use);
        let forget = gio::SimpleAction::new("account-forget", text);
        let add = gio::SimpleAction::new("account-add", None);
        let weak = Rc::downgrade(self);
        switch.connect_activate(move |_, name| {
            if let (Some(this), Some(name)) = (weak.upgrade(), name.and_then(|name| name.str())) {
                this.username.set_text(name); // for the form, if its password is missing
                this.app.switch_account(name);
            }
        });
        let weak = Rc::downgrade(self);
        forget.connect_activate(move |_, name| {
            if let (Some(this), Some(name)) = (weak.upgrade(), name.and_then(|name| name.str())) {
                if this.username.text() == name {
                    this.username.set_text("");
                }
                this.app.forget_account(name);
            }
        });
        let weak = Rc::downgrade(self);
        add.connect_activate(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.username.set_text("");
                this.app.add_account();
            }
        });
        for action in [switch, forget, add] {
            self.window.add_action(&action);
        }
    }

    /// Fills the Accounts menu from the saved accounts, and marks the one in use.
    fn refresh_accounts(&self) {
        let values = self.app.settings.get();
        let (switch, add, forget) = (gio::Menu::new(), gio::Menu::new(), gio::Menu::new());
        for account in &values.accounts {
            let name = account.username.to_variant();
            let label = account.username.replace('_', "__"); // not a mnemonic
            switch.append_item(&menu_item(&label, "win.account", &name));
            forget.append_item(&menu_item(&format!("Forget {label}"), "win.account-forget", &name));
        }
        add.append(Some("Add Account…"), Some("win.account-add"));
        self.accounts.remove_all();
        for section in [switch, add, forget] {
            self.accounts.append_section(None, &section);
        }
        if let Some(action) = self.window.lookup_action("account").and_downcast::<gio::SimpleAction>() {
            action.set_state(&values.account.to_variant());
        }
    }

    /// The "Always on Top" check item: saved at once, and applied each time the window is shown,
    /// since the window manager forgets it when the window is hidden.
    fn add_always_on_top(self: &Rc<Self>) {
        let saved = self.app.settings.get().always_on_top;
        let action = gio::SimpleAction::new_stateful("always-on-top", None, &saved.to_variant());
        let weak = Rc::downgrade(self);
        action.connect_change_state(move |action, state| {
            let (Some(this), Some(on)) = (weak.upgrade(), state.and_then(bool::from_variant)) else {
                return;
            };
            action.set_state(&on.to_variant());
            this.app.settings.update(|values| values.always_on_top = on);
            keep_above(this.window.upcast_ref(), on);
        });
        self.window.add_action(&action);
        self.window.connect_map(move |window| {
            keep_above(
                window.upcast_ref(),
                action.state().and_then(|state| state.get()).unwrap_or(false),
            );
        });
    }

    /// The "Compact Mode" check item and its shortcut: saved at once, and the window opens in the
    /// saved mode.
    fn add_compact_mode(self: &Rc<Self>, application: &adw::Application) {
        let saved = self.app.settings.get().compact;
        let action = gio::SimpleAction::new_stateful("compact-mode", None, &saved.to_variant());
        let weak = Rc::downgrade(self);
        action.connect_change_state(move |action, state| {
            let (Some(this), Some(on)) = (weak.upgrade(), state.and_then(bool::from_variant)) else {
                return;
            };
            action.set_state(&on.to_variant());
            this.app.settings.update(|values| values.compact = on);
            this.apply_compact(on);
        });
        self.window.add_action(&action);
        application.set_accels_for_action("win.compact-mode", &["<Primary>k"]);
        self.apply_compact(saved);
    }

    /// Shows the full window, or only the player in a small one.
    fn apply_compact(&self, on: bool) {
        let layout = controls::layout(on);
        self.toggle.set_visible(layout.sidebar);
        self.split.set_show_sidebar(layout.sidebar);
        self.split.set_enable_show_gesture(layout.sidebar);
        for widget in [
            self.song_album.upcast_ref::<gtk::Widget>(),
            self.progress.upcast_ref(),
            self.time.upcast_ref(),
        ] {
            widget.set_visible(layout.details);
        }
        self.art_stack.set_size_request(layout.art_size, layout.art_size);
        let before = if on {
            self.size_before_compact.set(Some(self.window.default_size()));
            None
        } else {
            self.size_before_compact.take()
        };
        let (width, height) = controls::window_size(on, before);
        self.window.unmaximize();
        self.window.set_default_size(width, height);
    }

    fn on_event(self: &Rc<Self>, event: &Event) {
        match event {
            Event::Screen => self.refresh_screen(),
            Event::Stations => self.refresh_stations(),
            Event::Accounts => self.refresh_accounts(),
            Event::Song => self.refresh_song(),
            Event::State => self.refresh_state(),
            Event::Ratings => self.refresh_ratings(),
            Event::Volume => {
                if (self.volume.value() - self.app.player.volume()).abs() > 0.001 {
                    self.volume.set_value(self.app.player.volume());
                }
            }
            Event::Toast(message) => self
                .toasts
                .add_toast(adw::Toast::new(&glib::markup_escape_text(message))),
            Event::Tired(song) => self.tired_toast(song),
            Event::After | Event::Quit => {}
        }
    }

    /// Says the song was skipped as tired, with Undo for as long as Pandora is not told. It
    /// replaces the toast of a song before, whose report has just been sent.
    fn tired_toast(&self, song: &Song) {
        let toast = adw::Toast::builder()
            .title(glib::markup_escape_text(&format!("Tired of “{}”", song.title)))
            .button_label("Undo")
            .timeout(TIRED_UNDO_SECONDS)
            .build();
        let (app, token) = (self.app.clone(), song.token.clone());
        toast.connect_button_clicked(move |_| app.undo_tired(&token));
        if let Some(before) = self.tired_toast.replace(Some(toast.clone())) {
            before.dismiss();
        }
        self.toasts.add_toast(toast);
    }

    /// Puts the song's link on the clipboard, and says so.
    fn copy_link(&self, song: &Song) {
        if let Some(link) = controls::link(song) {
            self.window.clipboard().set_text(link);
            self.app.toast("Link copied");
        }
    }

    // -- signing in -----------------------------------------------------------------------------

    fn sign_in(&self) {
        let username = self.username.text().trim().to_string();
        let password = self.password.text().to_string();
        if username.is_empty() || password.is_empty() || !self.sign_in_button.is_sensitive() {
            return;
        }
        self.sign_in_button.set_sensitive(false);
        self.login_error.set_visible(false);
        self.app.sign_in(username, password);
    }

    fn show_login(&self, error: Option<&str>) {
        if self.username.text().is_empty() {
            self.username.set_text(&self.app.settings.get().account); // else keep what the user typed
        }
        self.password.set_text("");
        self.login_error.set_label(error.unwrap_or_default());
        self.login_error.set_visible(error.is_some());
        self.sign_in_button.set_sensitive(true);
        self.root.set_visible_child_name("login");
        if self.username.text().is_empty() {
            self.username.grab_focus();
        } else {
            self.password.grab_focus();
        }
    }

    // -- the screen -----------------------------------------------------------------------------

    fn refresh_screen(&self) {
        self.refresh_account();
        match self.app.screen() {
            Screen::Loading => self.root.set_visible_child_name("loading"),
            Screen::Login(error) => self.show_login(error.as_deref()),
            Screen::Main => {
                self.root.set_visible_child_name("main");
                self.refresh_content();
            }
        }
    }

    /// The account line of the main menu while signed in, as text that cannot be clicked (it has no
    /// action), above Sign Out. It is built again on each screen change, so each sign-in updates it
    /// and Sign Out removes it.
    fn refresh_account(&self) {
        self.account.remove_all();
        if self.app.pandora.authenticated() {
            let line = controls::account(&self.app.settings.get().account, self.app.pandora.is_subscriber());
            self.account.append(Some(&line), None);
        }
        self.account.append(Some("Sign Out"), Some("app.sign-out"));
    }

    /// The content area: what failed, the player, or a hint when there is nothing to play.
    fn refresh_content(&self) {
        self.select_playing();
        if let Some(message) = self.app.failure() {
            self.status.set_icon_name(Some("dialog-warning-symbolic"));
            self.status.set_title("Something Went Wrong");
            self.status.set_description(Some(&glib::markup_escape_text(&message)));
            self.status_button.set_visible(true);
            self.content.set_visible_child_name("status");
        } else if self.app.player.station().is_some() {
            self.content.set_visible_child_name("player");
        } else {
            self.status.set_icon_name(Some("audio-x-generic-symbolic"));
            self.status.set_title("Choose a Station");
            self.status.set_description(Some(
                "Pick a station from the sidebar, or create one with the + button.",
            ));
            self.status_button.set_visible(false);
            self.content.set_visible_child_name("status");
        }
    }

    // -- stations -------------------------------------------------------------------------------

    fn refresh_stations(&self) {
        self.stations.remove_all();
        let stations = self.app.pandora.stations();
        let has_shuffle = stations.iter().any(|station| station.is_quickmix);
        let chosen = quickmix_choice(&stations);
        let sorted = sort_stations(&stations, &self.app.settings.get().sort, &self.app.last_played());
        for station in &sorted {
            let row = gtk::Box::builder().spacing(6).build();
            let name = label(&[]);
            name.set_label(&station.name);
            name.set_xalign(0.0);
            name.set_hexpand(true);
            name.set_tooltip_text(Some(&station.name));
            row.append(&name);
            if station.shared {
                row.append(
                    &gtk::Image::builder()
                        .icon_name("emblem-shared-symbolic")
                        .tooltip_text("Shared station")
                        .build(),
                );
            }
            if has_shuffle && !station.is_quickmix {
                let include = gtk::CheckButton::builder()
                    .active(chosen.contains(&station.station_id))
                    .tooltip_text("Include in Shuffle")
                    .valign(gtk::Align::Center)
                    .build();
                let (app, station) = (self.app.clone(), station.clone());
                include.connect_toggled(move |button| app.shuffle_station(station.clone(), button.is_active()));
                row.append(&include);
            }
            if !station.is_quickmix {
                let menu = gio::Menu::new();
                let token = station.token.to_variant();
                if station.allow_rename {
                    menu.append_item(&menu_item("Rename…", "win.station-rename", &token));
                }
                menu.append_item(&menu_item("Edit Seeds and Ratings…", "win.station-edit", &token));
                menu.append_item(&menu_item("Delete…", "win.station-delete", &token));
                row.append(
                    &gtk::MenuButton::builder()
                        .icon_name("view-more-symbolic")
                        .menu_model(&menu)
                        .tooltip_text("Station Options")
                        .css_classes(["flat"])
                        .build(),
                );
            }
            self.stations.append(&row);
        }
        self.rows.replace(sorted);
        self.stations.invalidate_filter();
        self.select_playing();
    }

    fn select_playing(&self) {
        let playing = self.app.player.station();
        let index = self
            .rows
            .borrow()
            .iter()
            .position(|station| playing.as_ref().is_some_and(|p| p.token == station.token));
        let row = index.and_then(|index| self.stations.row_at_index(index as i32));
        self.stations.select_row(row.as_ref()); // None clears the selection
    }

    /// Whether the filter lets the station's row show.
    fn shows(&self, station: &Station) -> bool {
        let wanted = self.filter.text().trim().to_lowercase();
        station.name.to_lowercase().contains(&wanted)
    }

    /// Plays the station after (`forward`) or before the playing one, among the rows shown.
    pub fn step_station(&self, forward: bool) {
        let shown: Vec<Station> = self
            .rows
            .borrow()
            .iter()
            .filter(|station| self.shows(station))
            .cloned()
            .collect();
        let playing = self.app.player.station().map(|station| station.token);
        if let Some(station) = controls::neighbour(&shown, playing.as_deref(), forward) {
            self.play(station.clone());
        }
    }

    fn play(&self, station: Station) {
        self.app.play(station);
        if self.split.is_collapsed() {
            self.split.set_show_sidebar(false);
        }
    }

    pub fn new_station(self: &Rc<Self>) {
        let app = self.app.clone();
        dialogs::search(&self.window, &self.app, "New Station", true, move |token| {
            app.create_station(token)
        });
    }

    fn rename_station(&self, station: Station) {
        let app = self.app.clone();
        let name = station.name.clone();
        dialogs::rename(&self.window, &name, move |name| {
            app.rename_station(station.clone(), name)
        });
    }

    fn delete_station(&self, station: Station) {
        let app = self.app.clone();
        dialogs::confirm(
            &self.window,
            &format!("Delete “{}”?", station.name),
            "The station is removed from your Pandora account.",
            "Delete",
            move || app.delete_station(station.clone()),
        );
    }

    // -- songs ----------------------------------------------------------------------------------

    fn refresh_song(&self) {
        let song = self.app.player.song();
        let station = self.app.player.station();
        self.title
            .set_title(station.as_ref().map_or("Hermes", |station| &station.name));
        let texts: [(&gtk::Label, fn(&Song) -> &String); 3] = [
            (&self.song_title, |song| &song.title),
            (&self.song_artist, |song| &song.artist),
            (&self.song_album, |song| &song.album),
        ];
        for (widget, text) in texts {
            let text = song.as_ref().map(text);
            widget.set_label(text.map_or("", String::as_str));
            widget.set_tooltip_text(text.map(String::as_str));
        }
        self.progress.set_fraction(0.0);
        self.time.set_label("");
        self.enable("copy-link", song.as_ref().and_then(controls::link).is_some());
        self.load_art(song.map(|song| song.art).unwrap_or_default());
        self.refresh_ratings();
        self.refresh_state();
        self.refresh_content();
    }

    /// Makes the window action `name` usable or not.
    fn enable(&self, name: &str, enabled: bool) {
        if let Some(action) = self.window.lookup_action(name).and_downcast::<gio::SimpleAction>() {
            action.set_enabled(enabled);
        }
    }

    fn load_art(&self, url: String) {
        if url == *self.art_url.borrow() {
            return;
        }
        self.art_url.replace(url.clone());
        self.art_stack.set_visible_child_name("none");
        if url.is_empty() {
            return;
        }
        let (http, art, stack, shown) = (
            self.http.clone(),
            self.art.clone(),
            self.art_stack.clone(),
            self.art_url.clone(),
        );
        let cache = crate::art::dir();
        let decode = |data: Vec<u8>| {
            let bytes = glib::Bytes::from_owned(data);
            gdk::Texture::from_bytes(&bytes).ok().map(|texture| (texture, bytes))
        };
        glib::spawn_future_local(async move {
            let texture = match crate::art::find(&cache, &url).map(decode) {
                Some(Some((texture, _))) => texture,
                found => {
                    if found.is_some() {
                        crate::art::forget(&cache, &url); // stored, but not a picture GDK can read
                    }
                    let Ok(data) = http.get(&url).await else { return };
                    let Some((texture, bytes)) = decode(data) else { return };
                    let _ = crate::art::store(&cache, &url, &bytes); // the art shows all the same
                    texture
                }
            };
            if *shown.borrow() != url {
                return; // another song has started meanwhile
            }
            art.set_paintable(Some(&texture));
            stack.set_visible_child_name("art");
        });
    }

    fn refresh_ratings(&self) {
        let liked = self.app.player.song().is_some_and(|song| song.rating == 1);
        self.like.set_active(liked);
        self.refresh_history();
    }

    fn refresh_state(&self) {
        let player = &self.app.player;
        let (song, playing) = (player.song(), player.playing());
        self.playpause.set_icon_name(if playing {
            "media-playback-pause-symbolic"
        } else {
            "media-playback-start-symbolic"
        });
        self.playpause
            .set_tooltip_text(Some(if playing { "Pause" } else { "Play" }));
        // An ad cannot be rated, sought in, played again or bookmarked.
        let ad = song.as_ref().is_some_and(Song::is_ad);
        let rateable = song.is_some() && !ad;
        self.like.set_sensitive(rateable);
        self.dislike.set_sensitive(rateable);
        self.progress.set_sensitive(!ad);
        for name in ["play-again", "bookmark-song", "bookmark-artist"] {
            self.enable(name, rateable);
        }
        self.more.set_sensitive(song.is_some());
        if song.is_none() {
            self.song_title
                .set_label(if player.loading() { "Loading…" } else { "" });
        }
        self.title
            .set_subtitle(if song.is_some() && !playing { "Paused" } else { "" });
    }

    fn refresh_history(&self) {
        self.history.remove_all();
        let previous = self.app.previous().map(|song| song.token);
        for (index, song) in self.app.history().iter().enumerate() {
            let row = adw::ActionRow::builder()
                .use_markup(false)
                .title(&song.title)
                .subtitle(&song.artist)
                .title_lines(1)
                .subtitle_lines(1)
                .build();
            if song.rating != 0 {
                let icon = if song.rating > 0 {
                    "hermes-thumbs-up-symbolic"
                } else {
                    "hermes-thumbs-down-symbolic"
                };
                row.add_suffix(&gtk::Image::from_icon_name(icon));
            }
            let menu = gio::Menu::new();
            let section = gio::Menu::new();
            if previous.as_ref() == Some(&song.token) {
                section.append(Some("Play Again"), Some("win.play-again-previous"));
            }
            let index = (index as i32).to_variant();
            section.append_item(&menu_item(
                if song.rating > 0 { "Remove Like" } else { "Like" },
                "win.history-like",
                &index,
            ));
            section.append_item(&menu_item(
                if song.rating < 0 { "Remove Dislike" } else { "Dislike" },
                "win.history-dislike",
                &index,
            ));
            section.append_item(&menu_item("Lyrics", "win.history-lyrics", &index));
            section.append_item(&menu_item("Bookmark Song", "win.history-bookmark-song", &index));
            section.append_item(&menu_item("Bookmark Artist", "win.history-bookmark-artist", &index));
            menu.append_section(None, &section);
            let section = gio::Menu::new();
            for (text, url) in [
                ("Song", &song.title_url),
                ("Artist", &song.artist_url),
                ("Album", &song.album_url),
            ] {
                if !url.is_empty() {
                    section.append_item(&menu_item(
                        &format!("Open {text} on Pandora"),
                        "win.open-url",
                        &url.to_variant(),
                    ));
                }
            }
            if controls::link(song).is_some() {
                section.append_item(&menu_item("Copy Link to Song", "win.history-copy-link", &index));
            }
            menu.append_section(None, &section);
            row.add_suffix(
                &gtk::MenuButton::builder()
                    .icon_name("view-more-symbolic")
                    .menu_model(&menu)
                    .valign(gtk::Align::Center)
                    .tooltip_text("Song Options")
                    .css_classes(["flat"])
                    .build(),
            );
            self.history.append(&row);
        }
    }

    fn tick(&self) {
        let player = &self.app.player;
        if player.song().is_none() || player.loading() || self.dragging.get() || !self.window.is_visible() {
            return;
        }
        self.show_time(player.position(), player.duration());
    }

    fn show_time(&self, position: Option<f64>, duration: Option<f64>) {
        self.time
            .set_label(&format!("{} / {}", clock(position), clock(duration)));
        let fraction = match (position, duration) {
            (Some(position), Some(duration)) => (position / duration).min(1.0),
            _ => 0.0,
        };
        self.progress.set_fraction(fraction);
    }

    /// The pointer is at `x` on the progress bar; `release` when the button is let go.
    fn drag_to(self: &Rc<Self>, x: f64, release: bool) {
        let duration = self.app.player.duration();
        let target = seek_target(x / f64::from(self.progress.width().max(1)), duration);
        self.dragging.set(!release && target != Seek::Nothing);
        let shown = match target {
            Seek::To(position) => Some(position),
            Seek::Next => duration,
            Seek::Nothing => return,
        };
        self.show_time(shown, duration);
        if release {
            self.app.seek(target);
        }
    }
}

/// Asks the X11 window manager to keep the window above others, or to stop (EWMH
/// _NET_WM_STATE). Does nothing off X11 or before the window has a surface.
fn keep_above(window: &gtk::Window, on: bool) {
    use gdk4_x11::x11::xlib;
    use std::ffi::c_long;
    let Ok(display) = WidgetExt::display(window).downcast::<gdk4_x11::X11Display>() else {
        return;
    };
    let Some(surface) = window.surface().and_downcast::<gdk4_x11::X11Surface>() else {
        return;
    };
    let Ok(xlib) = xlib::Xlib::open() else { return };
    let atom = |name: &str| gdk4_x11::x11_get_xatom_by_name_for_display(&display, name);
    // SAFETY: the display pointer comes from a live GDK X11 display, and the event is a fully
    // filled client message that Xlib only reads.
    unsafe {
        let xdisplay = display.xdisplay();
        let mut event = xlib::XEvent::from(xlib::XClientMessageEvent {
            type_: xlib::ClientMessage,
            serial: 0,
            send_event: xlib::True,
            display: xdisplay,
            window: surface.xid(),
            message_type: atom("_NET_WM_STATE"),
            format: 32,
            // 1 add or 0 remove, the state, no second state, 1 for a normal application.
            data: xlib::ClientMessageData::from([c_long::from(on), atom("_NET_WM_STATE_ABOVE") as c_long, 0, 1, 0]),
        });
        let mask = xlib::SubstructureRedirectMask | xlib::SubstructureNotifyMask;
        (xlib.XSendEvent)(xdisplay, display.xrootwindow(), xlib::False, mask, &mut event);
        (xlib.XFlush)(xdisplay);
    }
}

fn open(url: &str) {
    if !url.is_empty()
        && let Err(error) = gio::AppInfo::launch_default_for_uri(url, gio::AppLaunchContext::NONE)
    {
        eprintln!("hermes: cannot open {url}: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::clock;

    #[test]
    fn clock_reads_as_minutes_and_seconds() {
        assert_eq!(clock(None), "-:--");
        assert_eq!(clock(Some(0.4)), "0:00");
        assert_eq!(clock(Some(59.9)), "0:59");
        assert_eq!(clock(Some(605.0)), "10:05");
    }
}
