//! The application: shared services, actions and startup.

use std::cell::{Cell, OnceCell};
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use hermes::app::{After, App, Event};
use hermes::mpris::Mpris;
use hermes::net::Http;
use hermes::player::{Playback, Player};
use hermes::settings::{self, Settings};
use hermes::tray::{self, Tray};
use hermes::window::Window;
use hermes::{APP_ID, controls, dialogs, keyring, scripting};

const CSS: &str = ".hermes-play { min-width: 48px; min-height: 48px; }";

/// (name, accelerator). Every action is also reachable from outside the app:
/// `gapplication action org.hermesapp.Hermes next`.
const ACTIONS: [(&str, &str); 20] = [
    ("playpause", "<Primary>space"),
    ("play", ""),
    ("pause", ""),
    ("next", "<Primary>Right"),
    ("like", "<Primary>l"),
    ("dislike", "<Primary>d"),
    ("tired", "<Primary>t"),
    ("stop-after", ""),
    ("quit-after", ""),
    ("volume-up", "<Primary>Up"),
    ("volume-down", "<Primary>Down"),
    ("mute", "<Primary>m"),
    ("next-station", "<Primary>Page_Down"),
    ("previous-station", "<Primary>Page_Up"),
    ("new-station", "<Primary>n"),
    ("preferences", "<Primary>comma"),
    ("sign-out", ""),
    ("about", ""),
    ("show", ""),
    ("quit", "<Primary>q"),
];

/// The choice an action makes for the end of the song, if it is one of those.
fn after(name: &str) -> Option<After> {
    match name {
        "stop-after" => Some(After::Stop),
        "quit-after" => Some(After::Quit),
        _ => None,
    }
}

/// How long a hidden start waits for a tray before it shows the window after all.
const TRAY_WAIT_SECONDS: u32 = 5;

struct Ui {
    application: adw::Application,
    app: Rc<App>,
    window: Rc<Window>,
    tray: OnceCell<Tray>,
    /// A tray shows the item, so the window can be closed and found again.
    tray_online: Cell<bool>,
    /// The volume before mute, for unmute. Not saved across restarts.
    unmuted: Cell<Option<f64>>,
    /// The screen lock paused the music, so the unlock plays it again. Not saved across restarts.
    paused_by_lock: Cell<bool>,
    /// The cookie of the suspend block while it is held.
    inhibit_cookie: Cell<Option<u32>>,
    _mpris: Rc<Mpris>,
    /// Keeps the application running while the window is hidden.
    _hold: gio::ApplicationHoldGuard,
}

fn main() -> glib::ExitCode {
    let mut arguments: Vec<String> = std::env::args().collect();
    let hidden = arguments.iter().any(|argument| argument == "--hidden");
    arguments.retain(|argument| argument != "--hidden");

    let application = adw::Application::builder().application_id(APP_ID).build();
    let ui: Rc<OnceCell<Rc<Ui>>> = Rc::default();
    let failed = Rc::new(Cell::new(false));

    let (started, failure) = (ui.clone(), failed.clone());
    application.connect_startup(move |application| match Ui::start(application) {
        Ok(ui) => drop(started.set(ui)),
        Err(message) => {
            eprintln!("hermes: {message}");
            failure.set(true);
            application.quit();
        }
    });

    // The first activation of a hidden start shows nothing; a later one (the launcher, a second
    // `hermes`) shows the window.
    let (activated, stay_hidden) = (ui.clone(), Cell::new(hidden));
    application.connect_activate(move |_| {
        let Some(ui) = activated.get() else { return };
        if stay_hidden.replace(false) {
            let ui = ui.clone();
            glib::timeout_add_seconds_local_once(TRAY_WAIT_SECONDS, move || {
                if !ui.tray_online.get() {
                    ui.window.window.present();
                }
            });
        } else {
            ui.window.window.present();
        }
    });

    application.connect_shutdown(move |_| {
        if let Some(ui) = ui.get() {
            glib::MainContext::default().block_on(ui.app.send_tired());
            ui.app.save_history();
            ui.app.save_now_playing(ui.app.player.position().unwrap_or(0.0));
            ui.keep_awake(true);
            ui.app.player.stop();
        }
    });

    let code = application.run_with_args(&arguments);
    if failed.get() { glib::ExitCode::FAILURE } else { code }
}

/// The folder with the icons that are Hermes's own: next to an installed binary, else in the
/// source tree it was built from.
fn icons_dir() -> PathBuf {
    let installed = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.join("share/hermes/icons")));
    installed
        .filter(|dir| dir.is_dir())
        .unwrap_or_else(|| concat!(env!("CARGO_MANIFEST_DIR"), "/data/icons").into())
}

impl Ui {
    fn start(application: &adw::Application) -> Result<Rc<Ui>, String> {
        let http = Http::default();
        let config = Settings::load(settings::config_path());
        http.set_proxy(config.get().proxy().as_deref());
        let app = App::new(
            config,
            http.clone(),
            settings::state_dir(),
            Box::new(keyring::SecretService),
            Player::new,
            |seconds| glib::timeout_future_seconds(seconds),
        )?;
        let display = gdk::Display::default().ok_or("no display")?;
        gtk::IconTheme::for_display(&display).add_search_path(icons_dir());
        gtk::Window::set_default_icon_name(APP_ID);
        let provider = gtk::CssProvider::new();
        provider.load_from_string(CSS);
        gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);

        let ui = Rc::new(Ui {
            application: application.clone(),
            window: Window::new(application, app.clone(), http),
            _mpris: Mpris::new(application, app.clone()),
            app,
            tray: OnceCell::new(),
            tray_online: Cell::new(false),
            unmuted: Cell::new(None),
            paused_by_lock: Cell::new(false),
            inhibit_cookie: Cell::new(None),
            _hold: application.hold(),
        });

        for (name, accelerator) in ACTIONS {
            // A choice for the end of the song shows a check mark while it holds.
            let action = match after(name) {
                Some(_) => gio::SimpleAction::new_stateful(name, None, &false.to_variant()),
                None => gio::SimpleAction::new(name, None),
            };
            let weak = Rc::downgrade(&ui);
            action.connect_activate(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.act(name);
                }
            });
            application.add_action(&action);
            if !accelerator.is_empty() {
                application.set_accels_for_action(&format!("app.{name}"), &[accelerator]);
            }
        }

        // Closing the window hides it while a tray shows the item; without one, it quits.
        let weak = Rc::downgrade(&ui);
        ui.window.window.connect_close_request(move |window| {
            match weak.upgrade() {
                Some(ui) if ui.tray_online.get() => window.set_visible(false),
                Some(ui) => ui.application.quit(),
                None => {}
            }
            glib::Propagation::Stop
        });

        let weak = Rc::downgrade(&ui);
        let tray = Tray::spawn(&icons_dir(), move |command| {
            if let Some(ui) = weak.upgrade() {
                ui.on_tray(command);
            }
        });
        if let Some(tray) = tray {
            let _ = ui.tray.set(tray);
        }

        let weak = Rc::downgrade(&ui);
        ui.app.listen(move |event| {
            if let Some(ui) = weak.upgrade() {
                ui.on_event(event);
            }
        });
        ui.pause_on_suspend();
        ui.export_scripting();
        ui.pause_on_lock();
        ui.app.start();
        Ok(ui)
    }

    fn act(&self, name: &str) {
        let (app, window) = (&self.app, &self.window);
        // Before sign-in only these make sense.
        if !app.pandora.authenticated() && !matches!(name, "about" | "show" | "quit") {
            return;
        }
        match name {
            "playpause" => app.player.toggle(),
            "play" => app.player.play(),
            "pause" => app.player.pause(),
            "next" => app.next(),
            "like" => app.like(),
            "dislike" => app.dislike(),
            "tired" => app.tired(),
            "stop-after" | "quit-after" => app.choose_after(after(name).expect("a choice")),
            "volume-up" => app.set_volume(controls::step_volume(app.player.volume(), true)),
            "volume-down" => app.set_volume(controls::step_volume(app.player.volume(), false)),
            "mute" => {
                let (volume, unmuted) = controls::mute(app.player.volume(), self.unmuted.get());
                self.unmuted.set(unmuted);
                app.set_volume(volume);
            }
            "next-station" => window.step_station(true),
            "previous-station" => window.step_station(false),
            "new-station" => window.new_station(),
            "preferences" => dialogs::preferences(&window.window, app, &window.http),
            "sign-out" => app.sign_out(),
            "about" => dialogs::about(&window.window),
            "show" => window.window.present(),
            "quit" => self.application.quit(),
            _ => unreachable!("an action that is not in ACTIONS"),
        }
    }

    fn on_tray(&self, command: tray::Command) {
        use tray::Command::*;
        let window = &self.window.window;
        match command {
            ToggleWindow if window.is_visible() && window.is_active() => window.set_visible(false),
            ToggleWindow | ShowWindow => window.present(),
            PlayPause => self.act("playpause"),
            Next => self.act("next"),
            Like => self.act("like"),
            Dislike => self.act("dislike"),
            Tired => self.act("tired"),
            Quit => self.application.quit(),
            Volume(up) => self.app.set_volume(controls::step_volume(self.app.player.volume(), up)),
            Online(online) => self.tray_online.set(online),
        }
    }

    /// Asks the desktop not to suspend while music plays, with the setting on, and takes it back
    /// otherwise. The screen may still switch off.
    fn keep_awake(&self, quitting: bool) {
        let enabled = self.app.settings.get().keep_awake;
        let inhibited = self.inhibit_cookie.get().is_some();
        match controls::keep_awake(enabled, self.app.player.playing(), quitting, inhibited) {
            Some(true) => {
                let cookie = self.application.inhibit(
                    None::<&gtk::Window>,
                    gtk::ApplicationInhibitFlags::SUSPEND,
                    Some("Playing music"),
                );
                self.inhibit_cookie.set((cookie != 0).then_some(cookie));
            }
            Some(false) => {
                if let Some(cookie) = self.inhibit_cookie.take() {
                    self.application.uninhibit(cookie);
                }
            }
            None => {}
        }
    }

    fn on_event(&self, event: &Event) {
        match event {
            Event::Quit => return self.application.quit(),
            Event::After => {
                for (name, _) in ACTIONS {
                    if let Some(choice) = after(name)
                        && let Some(action) = self.application.lookup_action(name)
                    {
                        action.change_state(&(self.app.after() == Some(choice)).to_variant());
                    }
                }
            }
            _ => {}
        }
        self.keep_awake(false);
        let player = &self.app.player;
        let song = player.song();
        // An ad plays to its end and cannot be marked as tired.
        let ad = song.as_ref().is_some_and(|song| song.is_ad());
        for name in ["next", "tired"] {
            if let Some(action) = self.application.lookup_action(name).and_downcast::<gio::SimpleAction>() {
                action.set_enabled(!ad);
            }
        }
        if let Some(tray) = self.tray.get() {
            let song = song.clone().unwrap_or_default();
            tray.update(tray::Status {
                liked: song.rating == 1,
                title: song.title,
                artist: song.artist,
                station: player.station().map(|station| station.name).unwrap_or_default(),
                playing: player.playing(),
            });
        }
        if *event == Event::Song
            && let Some(song) = song
            && self.app.settings.get().notify
            && !(self.window.window.is_visible() && self.window.window.is_active())
        {
            let (title, body) = controls::notification(&song);
            let notification = gio::Notification::new(&title);
            notification.set_body(Some(&body));
            if !ad {
                notification.add_button("Skip", "app.next");
            }
            self.application.send_notification(Some("song"), &notification);
        }
    }

    /// The `org.hermesapp.Hermes` interface for scripts, beside the application's own on its bus
    /// name and path. What it answers is decided in `scripting`.
    fn export_scripting(self: &Rc<Self>) {
        let Some(connection) = self.application.dbus_connection() else {
            return;
        };
        let node = gio::DBusNodeInfo::for_xml(scripting::XML).expect("the interface description is valid");
        let interface = node.interfaces().first().expect("one interface").clone();
        let weak = Rc::downgrade(self);
        let registered = connection
            .register_object(scripting::PATH, &interface)
            .method_call(move |_, _, _, _, method, parameters, invocation| {
                let Some(ui) = weak.upgrade() else { return };
                let app = &ui.app;
                match method {
                    "CurrentSong" => {
                        let reply = scripting::song_reply(app.player.song().as_ref(), app.player.station().as_ref());
                        invocation.return_value(Some(&(reply,).to_variant()));
                    }
                    "Stations" => {
                        let list = scripting::station_list(
                            &app.pandora.stations(),
                            &app.settings.get().sort,
                            &app.last_played(),
                        );
                        invocation.return_value(Some(&(list,).to_variant()));
                    }
                    "PlayStation" => {
                        let (wanted,) = parameters.get::<(String,)>().unwrap_or_default();
                        match app.switch_station(&wanted) {
                            Ok(()) => invocation.return_value(None),
                            Err(message) => invocation.return_dbus_error(scripting::UNKNOWN_STATION, &message),
                        }
                    }
                    _ => unreachable!("a method that is not in scripting::XML"),
                }
            })
            .build();
        // It stays registered as long as the connection: nothing to keep.
        if let Err(error) = registered {
            eprintln!("hermes: no scripting interface: {error}");
        }
    }

    /// Pause before the computer sleeps, so music does not blare out when it wakes up.
    fn pause_on_suspend(self: &Rc<Self>) {
        self.on_signal(
            gio::BusType::System,
            Some("org.freedesktop.login1"),
            "org.freedesktop.login1.Manager",
            "PrepareForSleep",
            Some("/org/freedesktop/login1"),
            |ui, sleeping| {
                if sleeping {
                    ui.app.player.pause();
                }
            },
        );
    }

    /// Pause when the screen locks and play again on unlock, if switched on in Preferences. Each
    /// desktop has its own object path, so any path matches.
    fn pause_on_lock(self: &Rc<Self>) {
        for interface in ["org.freedesktop.ScreenSaver", "org.gnome.ScreenSaver"] {
            self.on_signal(
                gio::BusType::Session,
                None,
                interface,
                "ActiveChanged",
                None,
                |ui, locked| {
                    let player = &ui.app.player;
                    let enabled = ui.app.settings.get().pause_on_lock;
                    let (set, paused_by_lock) =
                        controls::screen_lock(locked, enabled, player.playing(), ui.paused_by_lock.get());
                    ui.paused_by_lock.set(paused_by_lock);
                    match set {
                        Some(true) => player.play(),
                        Some(false) => player.pause(),
                        None => {}
                    }
                },
            );
        }
    }

    /// Calls `handler` with the one bool of each D-Bus signal that matches. Without the bus (e.g.
    /// in a container) nothing happens.
    fn on_signal(
        self: &Rc<Self>,
        bus: gio::BusType,
        sender: Option<&str>,
        interface: &str,
        member: &str,
        path: Option<&str>,
        handler: fn(&Rc<Ui>, bool),
    ) {
        let Ok(bus) = gio::bus_get_sync(bus, gio::Cancellable::NONE) else {
            return;
        };
        let weak = Rc::downgrade(self);
        let subscription = bus.subscribe_to_signal(
            sender,
            Some(interface),
            Some(member),
            path,
            None,
            gio::DBusSignalFlags::NONE,
            move |signal| {
                if let (Some(ui), Some((value,))) = (weak.upgrade(), signal.parameters.get::<(bool,)>()) {
                    handler(&ui, value);
                }
            },
        );
        // The subscription lasts as long as the process: it is leaked on purpose.
        std::mem::forget(subscription);
    }
}
