//! What Hermes does, apart from how it is shown: signing in, the stations, ratings, the history
//! and recovery from errors. The window, the tray and MPRIS are three views of this one state;
//! each listens for [`Event`]s and calls the methods here.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::glib;

use crate::keyring;
use crate::net::Http;
use crate::pandora::{
    Entry, Error, Genre, INVALID_AUTH_TOKEN, INVALID_SYNC_TIME, LOGIN_ERRORS, PLAYLIST_EXCEEDED, Pandora, Song,
    Station, system_clock,
};
use crate::player::{self, Player};
use crate::settings::{self, Settings};

const HISTORY_LIMIT: usize = 20;
const AUTO_RETRY_SECONDS: u32 = 20;

/// Errors that mean "sign in again" once automatic re-login has failed.
fn sign_in_error(code: Option<i64>) -> bool {
    code.is_some_and(|code| LOGIN_ERRORS.contains(&code) || code == INVALID_AUTH_TOKEN || code == INVALID_SYNC_TIME)
}

/// Pandora blocks accounts that ask for playlists too often; that error (and its generic internal
/// error) clears on its own time, so trying again automatically would only make it worse.
fn retries_alone(code: Option<i64>) -> bool {
    !matches!(code, Some(0 | PLAYLIST_EXCEEDED))
}

/// The rating a song has after a press of like or dislike: the same again removes it.
fn rating_after(rating: i64, liked: bool) -> i64 {
    let wanted = if liked { 1 } else { -1 };
    if rating == wanted { 0 } else { wanted }
}

/// Puts `song` first in the history, once.
fn remember(history: &mut Vec<Song>, song: Song) {
    history.retain(|played| played.token != song.token);
    history.insert(0, song);
    history.truncate(HISTORY_LIMIT);
}

/// The title and body of the notification for a new song.
pub fn notification(song: &Song) -> (String, String) {
    let mut body = format!("{} — {}", song.artist, song.album);
    if song.rating == 1 {
        body.push_str(" · Liked");
    }
    (song.title.clone(), body)
}

/// What happens to the last station when Hermes opens.
#[derive(Debug, PartialEq)]
enum Launch {
    Play(Station),
    /// Made the current station, waiting for Play.
    Select(Station),
    Nothing,
}

fn launch(last: Option<Station>, play_on_launch: bool) -> Launch {
    match last {
        Some(station) if play_on_launch => Launch::Play(station),
        Some(station) => Launch::Select(station),
        None => Launch::Nothing,
    }
}

/// What the whole window shows.
#[derive(Debug, Clone, PartialEq)]
pub enum Screen {
    Loading,
    /// The sign-in form, with what went wrong if something did.
    Login(Option<String>),
    Main,
}

/// What a failure can be retried with.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Retry {
    LoadStations,
    Play,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// The screen or the failure shown on it changed.
    Screen,
    /// The station list changed.
    Stations,
    /// Another song, or none.
    Song,
    /// Playing, paused or loading changed.
    State,
    /// A rating or the history changed.
    Ratings,
    Volume,
    /// Something to tell the user in passing.
    Toast(String),
}

pub struct App {
    pub settings: Rc<Settings>,
    pub pandora: Rc<Pandora<Http>>,
    pub player: Rc<Player>,
    pub http: Http,
    /// Kept in memory in case there is no keyring.
    password: Rc<RefCell<Option<String>>>,
    history: RefCell<Vec<Song>>,
    /// The genre stations, fetched once.
    pub genres: RefCell<Option<Vec<Genre>>>,
    screen: RefCell<Screen>,
    /// What went wrong, while the main screen shows a failure in place of the player.
    failure: RefCell<Option<String>>,
    retry: Cell<Option<Retry>>,
    retry_timer: RefCell<Option<glib::SourceId>>,
    /// The last station was resumed, which happens once per launch.
    started: Cell<bool>,
    listeners: RefCell<Vec<Rc<dyn Fn(&Event)>>>,
}

impl App {
    pub fn new() -> Result<Rc<App>, String> {
        let settings = Rc::new(Settings::load(settings::config_path()));
        let password = Rc::new(RefCell::new(None::<String>));
        let http = Http::default();
        let credentials = {
            let (settings, password) = (settings.clone(), password.clone());
            move || {
                let username = settings.get().username;
                password
                    .borrow()
                    .clone()
                    .filter(|_| !username.is_empty())
                    .map(|password| (username, password))
            }
        };
        let pandora = Rc::new(Pandora::new(http.clone(), credentials, system_clock));
        let player = Player::new(pandora.clone(), settings.clone())?;
        player.set_volume(settings.get().volume);
        let app = Rc::new(App {
            settings,
            pandora,
            player,
            http,
            password,
            history: RefCell::new(settings::load_history(&settings::history_path())),
            genres: RefCell::default(),
            screen: RefCell::new(Screen::Loading),
            failure: RefCell::default(),
            retry: Cell::default(),
            retry_timer: RefCell::default(),
            started: Cell::default(),
            listeners: RefCell::default(),
        });
        let weak = Rc::downgrade(&app);
        app.player.listen(move |event| {
            if let Some(app) = weak.upgrade() {
                app.on_player(event);
            }
        });
        Ok(app)
    }

    pub fn listen(&self, listener: impl Fn(&Event) + 'static) {
        self.listeners.borrow_mut().push(Rc::new(listener));
    }

    pub fn emit(&self, event: Event) {
        let listeners = self.listeners.borrow().clone();
        for listener in listeners {
            listener(&event);
        }
    }

    /// Runs `work` on the main loop; it keeps the application alive until it ends.
    fn spawn<F: Future<Output = ()> + 'static>(self: &Rc<Self>, work: impl FnOnce(Rc<App>) -> F) {
        glib::spawn_future_local(work(self.clone()));
    }

    // -- state ----------------------------------------------------------------------------------

    pub fn screen(&self) -> Screen {
        self.screen.borrow().clone()
    }

    pub fn failure(&self) -> Option<String> {
        self.failure.borrow().clone()
    }

    pub fn history(&self) -> Vec<Song> {
        self.history.borrow().clone()
    }

    fn show(&self, screen: Screen) {
        self.screen.replace(screen);
        self.emit(Event::Screen);
    }

    pub fn toast(&self, message: impl Into<String>) {
        self.emit(Event::Toast(message.into()));
    }

    // -- signing in -----------------------------------------------------------------------------

    /// Signs in with the saved password, or shows the sign-in form.
    pub fn start(self: &Rc<Self>) {
        let username = self.settings.get().username;
        let known = self.password.borrow().clone();
        let password = known.or_else(|| {
            Some(&username)
                .filter(|name| !name.is_empty())
                .and_then(|name| keyring::load(name))
        });
        let Some(password) = password else {
            return self.show_login(None);
        };
        self.password.replace(Some(password.clone()));
        self.show(Screen::Loading);
        self.spawn(|app| async move {
            match app.pandora.login(&username, &password).await {
                Ok(()) => app.load_stations(),
                Err(error) => app.show_login(Some(error.to_string())),
            }
        });
    }

    fn show_login(&self, error: Option<String>) {
        self.cancel_retry();
        self.show(Screen::Login(error));
    }

    pub fn sign_in(self: &Rc<Self>, username: String, password: String) {
        self.spawn(|app| async move {
            match app.pandora.login(&username, &password).await {
                Ok(()) => {
                    app.settings.update(|values| values.username = username.clone());
                    app.password.replace(Some(password.clone()));
                    if !keyring::save(&username, &password) {
                        app.toast("No keyring available: the password was not saved.");
                    }
                    app.load_stations();
                }
                Err(error) => app.show_login(Some(error.to_string())),
            }
        });
    }

    pub fn sign_out(self: &Rc<Self>) {
        self.player.stop();
        keyring::clear(&self.settings.get().username);
        self.password.replace(None);
        self.pandora.logout();
        self.started.set(false);
        self.emit(Event::Stations);
        self.show_login(None);
    }

    // -- errors ---------------------------------------------------------------------------------

    /// A user action failed (rename, rating, ...).
    fn report(&self, error: &Error) {
        if sign_in_error(error.code) {
            self.player.pause();
            self.show_login(Some(error.to_string()));
        } else {
            self.toast(error.to_string());
        }
    }

    /// Something the app cannot work without failed: say so in place, with a way to retry.
    fn show_failure(self: &Rc<Self>, message: String, code: Option<i64>, retry: Retry) {
        if sign_in_error(code) {
            return self.show_login(Some(message));
        }
        self.cancel_retry();
        self.retry.set(Some(retry));
        self.failure.replace(Some(message));
        if retries_alone(code) {
            let weak = Rc::downgrade(self);
            let timer = glib::timeout_add_seconds_local_once(AUTO_RETRY_SECONDS, move || {
                if let Some(app) = weak.upgrade() {
                    app.retry_timer.replace(None); // it has fired: nothing to remove
                    app.retry();
                }
            });
            self.retry_timer.replace(Some(timer));
        }
        self.show(Screen::Main);
    }

    fn cancel_retry(&self) {
        if let Some(timer) = self.retry_timer.take() {
            timer.remove();
        }
        self.retry.set(None);
        self.failure.replace(None);
    }

    /// Tries again what failed.
    pub fn retry(self: &Rc<Self>) {
        let retry = self.retry.get();
        self.cancel_retry();
        self.emit(Event::Screen);
        match retry {
            Some(Retry::LoadStations) => self.load_stations(),
            Some(Retry::Play) => self.player.play(),
            None => {}
        }
    }

    // -- stations -------------------------------------------------------------------------------

    fn load_stations(self: &Rc<Self>) {
        self.show(Screen::Loading);
        self.spawn(|app| async move {
            match app.pandora.fetch_stations().await {
                Ok(_) => {
                    app.emit(Event::Stations);
                    app.show(Screen::Main);
                    // Like the original, resume the last station on launch, unless only selecting
                    // it was asked for.
                    if !app.started.replace(true) {
                        let values = app.settings.get();
                        match launch(app.pandora.station_for_id(&values.last_station), values.play_on_launch) {
                            Launch::Play(station) => app.play(station),
                            Launch::Select(station) => app.player.set_station(Some(station), false),
                            Launch::Nothing => {}
                        }
                    }
                }
                Err(error) => app.show_failure(error.to_string(), error.code, Retry::LoadStations),
            }
        });
    }

    pub fn play(self: &Rc<Self>, station: Station) {
        self.cancel_retry();
        self.settings
            .update(|values| values.last_station = station.station_id.clone());
        self.player.set_station(Some(station), true);
        self.player.play(); // same station again: just make sure it plays
        self.emit(Event::Screen);
    }

    pub fn create_station(self: &Rc<Self>, music_token: String) {
        self.spawn(|app| async move {
            match app.pandora.create_station(&music_token).await {
                Ok(station) => {
                    app.emit(Event::Stations);
                    app.play(station);
                }
                Err(error) => app.report(&error),
            }
        });
    }

    pub fn rename_station(self: &Rc<Self>, station: Station, name: String) {
        self.spawn(|app| async move {
            match app.pandora.rename_station(&station.token, &name).await {
                Ok(()) => app.emit(Event::Stations),
                Err(error) => app.report(&error),
            }
        });
    }

    pub fn delete_station(self: &Rc<Self>, station: Station) {
        self.spawn(|app| async move {
            match app.pandora.remove_station(&station.token).await {
                Ok(()) => {
                    if app
                        .player
                        .station()
                        .is_some_and(|playing| playing.token == station.token)
                    {
                        app.player.stop();
                        app.settings.update(|values| values.last_station.clear());
                    }
                    app.emit(Event::Stations);
                    app.emit(Event::Screen);
                }
                Err(error) => app.report(&error),
            }
        });
    }

    // -- songs ----------------------------------------------------------------------------------

    pub fn like(self: &Rc<Self>) {
        if let Some(song) = self.player.song() {
            self.rate(song, true);
        }
    }

    pub fn dislike(self: &Rc<Self>) {
        if let Some(song) = self.player.song() {
            self.rate(song, false);
        }
    }

    /// Shelve the current song for a month, and move on.
    pub fn tired(self: &Rc<Self>) {
        let Some(song) = self.player.song() else { return };
        self.spawn(|app| async move {
            if let Err(error) = app.pandora.tired_of_song(&song.token).await {
                app.report(&error);
            }
        });
        self.player.next();
    }

    /// Like or dislike; doing the same again removes the rating.
    pub fn rate(self: &Rc<Self>, song: Song, liked: bool) {
        self.emit(Event::Ratings); // undo a toggled button until Pandora confirms
        let rating = rating_after(song.rating, liked);
        let Some(station) = self.pandora.station_for_id(&song.station_id) else {
            return self.toast("This song's station no longer exists.");
        };
        if station.shared {
            return self.toast("Songs on shared stations cannot be rated.");
        }
        let current = self.player.song().is_some_and(|playing| playing.token == song.token);
        let skip = rating == -1 && current;
        self.spawn(|app| async move {
            let done = if rating == 0 {
                app.pandora.delete_rating(&song).await
            } else {
                app.pandora.rate_song(&song, liked).await
            };
            match done {
                Ok(()) => app.set_rating(|rated| rated.token == song.token, rating),
                Err(error) => app.report(&error),
            }
        });
        if skip {
            self.player.clear_queue();
            self.player.next();
        }
    }

    /// Records `rating` on the current song and the history songs that `which` picks.
    fn set_rating(&self, which: impl Fn(&Song) -> bool, rating: i64) {
        if let Some(song) = self.player.song().filter(&which) {
            self.player.set_rating(&song.token, rating);
        }
        for song in self.history.borrow_mut().iter_mut().filter(|song| which(song)) {
            song.rating = rating;
        }
        self.save_history();
        self.emit(Event::Ratings);
    }

    /// A rating was removed in the station editor: forget it on the songs it was for.
    pub fn feedback_deleted(&self, station: &Station, feedback: &Entry) {
        let rated = |song: &Song| {
            song.station_id == station.station_id && song.title == feedback.song && song.artist == feedback.artist
        };
        self.set_rating(rated, 0);
    }

    pub fn set_volume(&self, volume: f64) {
        self.player.set_volume(volume);
        self.settings.update(|values| values.volume = self.player.volume());
        self.emit(Event::Volume);
    }

    /// History is a convenience; playing music matters more, so a failure to save is only
    /// reported on standard error.
    pub fn save_history(&self) {
        if let Err(error) = settings::save_history(&settings::history_path(), &self.history.borrow()) {
            eprintln!("hermes: cannot save the history: {error}");
        }
    }

    fn on_player(self: &Rc<Self>, event: player::Event) {
        match event {
            player::Event::Song => {
                if let Some(song) = self.player.song() {
                    remember(&mut self.history.borrow_mut(), song);
                    self.save_history();
                }
                self.emit(Event::Song);
            }
            player::Event::State => self.emit(Event::State),
            player::Event::Failed(message, code) => self.show_failure(message, code, Retry::Play),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pandora::{INVALID_PASSWORD, INVALID_USERNAME};

    fn song(token: &str) -> Song {
        Song {
            token: token.to_string(),
            ..Default::default()
        }
    }

    fn station(token: &str) -> Station {
        Station {
            token: token.to_string(),
            station_id: token.to_string(),
            name: String::new(),
            created: 0,
            shared: false,
            allow_rename: false,
            is_quickmix: false,
        }
    }

    #[test]
    fn launch_plays_or_selects_the_last_station() {
        assert_eq!(launch(None, true), Launch::Nothing);
        assert_eq!(launch(None, false), Launch::Nothing);
        assert_eq!(launch(Some(station("a")), true), Launch::Play(station("a")));
        assert_eq!(launch(Some(station("a")), false), Launch::Select(station("a")));
    }

    #[test]
    fn the_notification_says_when_the_song_is_liked() {
        let text = |rating| {
            notification(&Song {
                title: "Song".to_string(),
                artist: "Artist".to_string(),
                album: "Album".to_string(),
                rating,
                ..Default::default()
            })
        };
        let title = "Song".to_string();
        assert_eq!(text(1), (title.clone(), "Artist — Album · Liked".to_string()));
        assert_eq!(text(0), (title.clone(), "Artist — Album".to_string()));
        assert_eq!(text(-1), (title, "Artist — Album".to_string()));
    }

    #[test]
    fn only_errors_that_a_new_sign_in_can_fix_ask_for_one() {
        for code in [
            INVALID_USERNAME,
            INVALID_PASSWORD,
            INVALID_AUTH_TOKEN,
            INVALID_SYNC_TIME,
        ] {
            assert!(sign_in_error(Some(code)), "{code}");
        }
        for code in [None, Some(0), Some(PLAYLIST_EXCEEDED)] {
            assert!(!sign_in_error(code), "{code:?}");
        }
    }

    #[test]
    fn does_not_retry_alone_what_pandora_blocks_accounts_for() {
        assert!(!retries_alone(Some(PLAYLIST_EXCEEDED)));
        assert!(!retries_alone(Some(0)));
        assert!(retries_alone(None)); // the network
        assert!(retries_alone(Some(1)));
    }

    #[test]
    fn the_same_rating_again_removes_it() {
        assert_eq!(rating_after(0, true), 1);
        assert_eq!(rating_after(0, false), -1);
        assert_eq!(rating_after(1, true), 0);
        assert_eq!(rating_after(-1, false), 0);
        assert_eq!(rating_after(1, false), -1);
        assert_eq!(rating_after(-1, true), 1);
    }

    #[test]
    fn history_has_the_newest_song_first_and_each_song_once() {
        let mut history = vec![song("a"), song("b")];
        remember(&mut history, song("b"));
        remember(&mut history, song("c"));
        let tokens: Vec<_> = history.iter().map(|song| song.token.as_str()).collect();
        assert_eq!(tokens, ["c", "b", "a"]);
    }

    #[test]
    fn history_keeps_the_last_songs_only() {
        let mut history = Vec::new();
        for number in 0..HISTORY_LIMIT + 3 {
            remember(&mut history, song(&number.to_string()));
        }
        assert_eq!(history.len(), HISTORY_LIMIT);
        assert_eq!(history[0].token, (HISTORY_LIMIT + 2).to_string());
        assert_eq!(history[HISTORY_LIMIT - 1].token, "3");
    }
}
