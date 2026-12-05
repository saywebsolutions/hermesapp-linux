//! The system tray item (StatusNotifierItem, as KDE Plasma and others show it).
//!
//! The item lives on a thread of its own; what the user does with it comes back to the main loop
//! as a [`Command`].

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use gtk::glib;
use ksni::blocking::TrayMethods;

use crate::APP_ID;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Command {
    /// Show the window, or hide it if it is in front.
    ToggleWindow,
    ShowWindow,
    PlayPause,
    Next,
    Like,
    Dislike,
    Tired,
    Quit,
    /// Turn the volume up or down by this much.
    Volume(f64),
    /// A tray appeared or went away.
    Online(bool),
}

/// What the item shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Status {
    pub title: String,
    pub artist: String,
    pub station: String,
    pub playing: bool,
    pub liked: bool,
}

thread_local! {
    /// Who hears the commands, on the main thread.
    static HANDLER: RefCell<Option<Rc<dyn Fn(Command)>>> = RefCell::default();
}

/// Hands a command from the tray's thread to the main loop.
fn send(command: Command) {
    glib::MainContext::default().invoke(move || {
        let handler = HANDLER.with(|handler| handler.borrow().clone());
        if let Some(handler) = handler {
            handler(command);
        }
    });
}

struct Item {
    status: Status,
    /// The folder of the icon theme that has the Hermes icon, for when it is not installed.
    icons: String,
}

impl Item {
    fn has_station(&self) -> bool {
        !self.status.station.is_empty()
    }

    fn has_song(&self) -> bool {
        !self.status.title.is_empty()
    }
}

impl ksni::Tray for Item {
    fn id(&self) -> String {
        APP_ID.to_string()
    }

    fn title(&self) -> String {
        "Hermes".to_string()
    }

    fn icon_name(&self) -> String {
        APP_ID.to_string()
    }

    fn icon_theme_path(&self) -> String {
        self.icons.clone()
    }

    fn overlay_icon_name(&self) -> String {
        if self.has_song() && !self.status.playing {
            "media-playback-paused".to_string()
        } else {
            String::new()
        }
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let status = &self.status;
        let (title, description) = if self.has_song() {
            let paused = if status.playing { "" } else { " (paused)" };
            (
                format!("{}{paused}", status.title),
                format!("{} · {}", status.artist, status.station),
            )
        } else {
            ("Hermes".to_string(), status.station.clone())
        };
        ksni::ToolTip {
            title,
            description,
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        send(Command::ToggleWindow);
    }

    fn secondary_activate(&mut self, _x: i32, _y: i32) {
        send(Command::PlayPause);
    }

    fn scroll(&mut self, delta: i32, orientation: ksni::Orientation) {
        if matches!(orientation, ksni::Orientation::Vertical) && delta != 0 {
            send(Command::Volume(0.05 * f64::from(delta.signum())));
        }
    }

    fn watcher_online(&self) {
        send(Command::Online(true));
    }

    fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
        send(Command::Online(false));
        true // keep the item, for when a tray comes back
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::{CheckmarkItem, StandardItem};
        let item = |label: &str, icon: &str, enabled: bool, command: Command| -> ksni::MenuItem<Self> {
            StandardItem {
                label: label.to_string(),
                icon_name: icon.to_string(),
                enabled,
                activate: Box::new(move |_| send(command)),
                ..Default::default()
            }
            .into()
        };
        let status = &self.status;
        let song = if self.has_song() {
            format!("{} – {}", status.title, status.artist)
        } else {
            "Nothing Playing".to_string()
        };
        let (toggle, toggle_icon) = if status.playing {
            ("Pause", "media-playback-pause")
        } else {
            ("Play", "media-playback-start")
        };
        vec![
            StandardItem {
                label: song,
                enabled: false,
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            item(toggle, toggle_icon, self.has_station(), Command::PlayPause),
            item("Next Song", "media-skip-forward", self.has_station(), Command::Next),
            CheckmarkItem {
                label: "Like".to_string(),
                enabled: self.has_song(),
                checked: status.liked,
                activate: Box::new(|_| send(Command::Like)),
                ..Default::default()
            }
            .into(),
            item("Dislike", "", self.has_song(), Command::Dislike),
            item("Tired of This Song", "", self.has_song(), Command::Tired),
            ksni::MenuItem::Separator,
            item("Show Hermes", "", true, Command::ShowWindow),
            item("Quit", "application-exit", true, Command::Quit),
        ]
    }
}

pub struct Tray {
    handle: ksni::blocking::Handle<Item>,
    shown: RefCell<Status>,
}

impl Tray {
    /// Puts the item in the tray, now or when a tray appears. `None` without a session bus.
    pub fn spawn(icons: &Path, handler: impl Fn(Command) + 'static) -> Option<Tray> {
        HANDLER.with(|slot| slot.replace(Some(Rc::new(handler))));
        let item = Item {
            status: Status::default(),
            icons: icons.to_string_lossy().into_owned(),
        };
        match item.assume_sni_available(true).spawn() {
            Ok(handle) => Some(Tray {
                handle,
                shown: RefCell::default(),
            }),
            Err(error) => {
                eprintln!("hermes: no tray item: {error}");
                None
            }
        }
    }

    pub fn update(&self, status: Status) {
        if *self.shown.borrow() != status {
            self.shown.replace(status.clone());
            self.handle.update(move |item| item.status = status);
        }
    }
}
