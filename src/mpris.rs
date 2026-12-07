//! MPRIS2 D-Bus interface: media keys, desktop media controls, playerctl.
//!
//! This is the Linux counterpart of the original's media-key handling, AppleScript playback
//! commands and "song changed" broadcast.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gtk::gio;
use gtk::glib::{self, Variant, prelude::*};
use gtk::prelude::*;

use crate::APP_ID;
use crate::app::{App, Event};
use crate::player::Playback;

const PATH: &str = "/org/mpris/MediaPlayer2";
const ROOT: &str = "org.mpris.MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";

const XML: &str = r#"
<node>
  <interface name="org.mpris.MediaPlayer2">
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
  <interface name="org.mpris.MediaPlayer2.Player">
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
    <property name="Metadata" type="a{sv}" access="read"/>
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
"#;

type Properties = HashMap<&'static str, Variant>;

pub struct Mpris {
    app: Rc<App>,
    application: gio::Application,
    connection: RefCell<Option<gio::DBusConnection>>,
    /// Counts the songs, for a track id of its own for each.
    track: Cell<u64>,
    /// The properties as last announced.
    last: RefCell<Properties>,
}

impl Mpris {
    pub fn new(application: &impl IsA<gio::Application>, app: Rc<App>) -> Rc<Mpris> {
        let mpris = Rc::new(Mpris {
            app,
            application: application.clone().upcast(),
            connection: RefCell::default(),
            track: Cell::default(),
            last: RefCell::default(),
        });
        let this = mpris.clone();
        gio::bus_own_name(
            gio::BusType::Session,
            "org.mpris.MediaPlayer2.hermes",
            gio::BusNameOwnerFlags::NONE,
            move |connection, _| this.on_bus(connection),
            |_, _| {},
            |_, _| {},
        );
        let weak = Rc::downgrade(&mpris);
        mpris.app.listen(move |event| {
            if let Some(this) = weak.upgrade() {
                if *event == Event::Song {
                    this.track.set(this.track.get() + 1);
                }
                this.update();
            }
        });
        mpris
    }

    fn on_bus(self: &Rc<Self>, connection: gio::DBusConnection) {
        let node = gio::DBusNodeInfo::for_xml(XML).expect("the interface description is valid");
        for interface in node.interfaces() {
            let (get, set, call) = (self.clone(), self.clone(), self.clone());
            let registered = connection
                .register_object(PATH, interface)
                .property(move |_, _, _, interface, name| get.property(interface, name))
                .set_property(move |_, _, _, _, name, value| {
                    if name == "Volume"
                        && let Some(volume) = value.get::<f64>()
                    {
                        set.app.set_volume(volume);
                    }
                    true
                })
                .method_call(move |_, _, _, _, method, _, invocation| {
                    call.call(method);
                    invocation.return_value(None);
                })
                .build();
            if let Err(error) = registered {
                eprintln!("hermes: no MPRIS interface: {error}");
            }
        }
        self.last.replace(self.player_properties());
        self.connection.replace(Some(connection));
    }

    // -- properties -----------------------------------------------------------------------------

    fn metadata(&self) -> HashMap<&'static str, Variant> {
        let mut data = HashMap::new();
        let Some(song) = self.app.player.song() else {
            return data;
        };
        let path = format!("/{}/track/{}", APP_ID.replace('.', "/"), self.track.get());
        let path = glib::variant::ObjectPath::try_from(path).expect("a valid object path");
        data.insert("mpris:trackid", path.to_variant());
        data.insert("xesam:title", song.title.to_variant());
        data.insert("xesam:artist", vec![song.artist.clone()].to_variant());
        data.insert("xesam:album", song.album.to_variant());
        data.insert("xesam:userRating", (song.rating.max(0) as f64).to_variant());
        if !song.art.is_empty() {
            data.insert("mpris:artUrl", song.art.to_variant());
        }
        if !song.title_url.is_empty() {
            data.insert("xesam:url", song.title_url.to_variant());
        }
        if let Some(duration) = self.app.player.duration() {
            data.insert("mpris:length", ((duration * 1e6) as i64).to_variant());
        }
        data
    }

    fn player_properties(&self) -> Properties {
        let player = &self.app.player;
        let has_station = player.station().is_some();
        let ad = player.song().is_some_and(|song| song.is_ad());
        let status = match (player.song().is_some(), player.playing()) {
            (false, false) => "Stopped",
            (_, true) => "Playing",
            (true, false) => "Paused",
        };
        HashMap::from([
            ("PlaybackStatus", status.to_variant()),
            ("Rate", 1.0.to_variant()),
            ("MinimumRate", 1.0.to_variant()),
            ("MaximumRate", 1.0.to_variant()),
            ("Metadata", self.metadata().to_variant()),
            ("Volume", player.volume().to_variant()),
            ("CanGoNext", (has_station && !ad).to_variant()),
            ("CanGoPrevious", false.to_variant()),
            ("CanPlay", has_station.to_variant()),
            ("CanPause", has_station.to_variant()),
            ("CanSeek", false.to_variant()),
            ("CanControl", true.to_variant()),
        ])
    }

    fn root_properties() -> Properties {
        HashMap::from([
            ("CanQuit", true.to_variant()),
            ("CanRaise", true.to_variant()),
            ("HasTrackList", false.to_variant()),
            ("Identity", "Hermes".to_variant()),
            ("DesktopEntry", APP_ID.to_variant()),
            ("SupportedUriSchemes", Vec::<String>::new().to_variant()),
            ("SupportedMimeTypes", Vec::<String>::new().to_variant()),
        ])
    }

    fn property(&self, interface: &str, name: &str) -> Variant {
        let properties = if interface == ROOT {
            Self::root_properties()
        } else {
            self.player_properties()
        };
        if name == "Position" {
            return ((self.app.player.position().unwrap_or(0.0) * 1e6) as i64).to_variant();
        }
        // Only names of the description above are asked for; a missing one would be a mistake here.
        properties.get(name).cloned().unwrap_or_else(|| false.to_variant())
    }

    /// Announce whatever changed since the last call.
    pub fn update(&self) {
        let Some(connection) = self.connection.borrow().clone() else {
            return;
        };
        let now = self.player_properties();
        let changed: Properties = now
            .iter()
            .filter(|(name, value)| self.last.borrow().get(*name) != Some(value))
            .map(|(n, v)| (*n, v.clone()))
            .collect();
        self.last.replace(now);
        if !changed.is_empty() {
            let parameters = (PLAYER, changed, Vec::<String>::new()).to_variant();
            let sent = connection.emit_signal(
                None,
                PATH,
                "org.freedesktop.DBus.Properties",
                "PropertiesChanged",
                Some(&parameters),
            );
            if let Err(error) = sent {
                eprintln!("hermes: MPRIS: {error}");
            }
        }
    }

    fn call(&self, method: &str) {
        let player = &self.app.player;
        match method {
            "Raise" => self.application.activate(),
            "Quit" => self.application.quit(),
            "Next" => self.app.next(),
            "Play" => player.play(),
            "PlayPause" => player.toggle(),
            // A radio stream has no "stopped" position.
            "Pause" | "Stop" => player.pause(),
            // Previous, Seek, SetPosition and OpenUri do not apply to Pandora radio; MPRIS says
            // to ignore them when unsupported.
            _ => {}
        }
    }
}
