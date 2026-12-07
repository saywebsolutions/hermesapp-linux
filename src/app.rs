//! What Hermes does, apart from how it is shown: signing in, the stations, ratings, the history
//! and recovery from errors. The window, the tray and MPRIS are three views of this one state;
//! each listens for [`Event`]s and calls the methods here.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;

use gtk::glib;

use crate::keyring::Keyring;
use crate::net::Http;
use crate::pandora::{
    Entry, Error, Genre, INVALID_AUTH_TOKEN, INVALID_SYNC_TIME, LOGIN_ERRORS, PLAYLIST_EXCEEDED, Pandora, Song,
    Station, Transport, quickmix_choice, system_clock, toggle_quickmix,
};
use crate::player::{self, Playback, Player};
use crate::scripting;
use crate::settings::{self, NowPlaying, Settings};

const HISTORY_LIMIT: usize = 20;
const AUTO_RETRY_SECONDS: u32 = 20;
/// How long "tired of this song" can be taken back before Pandora is told.
pub const TIRED_UNDO_SECONDS: u32 = 5;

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

/// How many of the newest history songs count as heard recently.
pub const RECENT_SONGS: usize = 10;
/// After this many songs skipped in a row as heard recently, the next one plays.
const SKIPS_IN_A_ROW: u32 = 3;

/// Whether to skip `song` without playing it: `on` is the setting, `skipped` the songs skipped
/// this way in a row so far. A song is heard recently when one of the newest [`RECENT_SONGS`] in
/// `history` has the same title and artist, in any case.
fn skip_heard(on: bool, song: &Song, history: &[Song], skipped: u32) -> bool {
    let same = |played: &Song| {
        played.title.to_lowercase() == song.title.to_lowercase()
            && played.artist.to_lowercase() == song.artist.to_lowercase()
    };
    on && skipped < SKIPS_IN_A_ROW && history.iter().take(RECENT_SONGS).any(same)
}

/// What to do when the current song ends, in place of playing the next.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum After {
    Stop,
    Quit,
}

/// What of a song to bookmark in the user's Pandora account.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Bookmark {
    Song,
    Artist,
}

/// What follows the end of a song.
#[derive(Debug, PartialEq)]
enum End {
    Next,
    Pause,
    Quit,
}

/// What follows the end of a song with `after` chosen.
fn at_end(after: Option<After>) -> End {
    match after {
        None => End::Next,
        Some(After::Stop) => End::Pause,
        Some(After::Quit) => End::Quit,
    }
}

/// The choice once `chosen` is chosen: choosing the one in place takes it back.
fn choose(current: Option<After>, chosen: After) -> Option<After> {
    if current == Some(chosen) { None } else { Some(chosen) }
}

/// How long after a song started its stream link is taken to still work. Pandora's links run
/// out; when exactly was not measured, and one hour is a guess on the safe side.
const LINK_SECONDS: f64 = 3600.0;

/// Which song to play again.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Again {
    Current,
    Previous,
}

/// What Play Again does.
#[derive(Debug, PartialEq)]
enum Replay {
    /// Start the current song again from the beginning.
    Restart(Song),
    /// Play this earlier song now.
    Earlier(Song),
    /// Its stream link has run out.
    Expired,
    Nothing,
}

/// The newest history song that is not `current`: while a song plays, it is first in `history`.
fn previous<'a>(current: Option<&Song>, history: &'a [Song]) -> Option<&'a Song> {
    history
        .iter()
        .find(|song| current.is_none_or(|current| current.token != song.token))
}

/// What Play Again on `chosen` does at `now` (seconds since 1970), with the stream `quality`.
fn replay(current: Option<&Song>, history: &[Song], chosen: Again, quality: &str, now: i64) -> Replay {
    let song = match chosen {
        Again::Current => current,
        Again::Previous => previous(current, history),
    };
    let Some(song) = song.cloned() else {
        return Replay::Nothing;
    };
    if song.url(quality).is_empty() || now as f64 - song.play_date > LINK_SECONDS {
        Replay::Expired
    } else if chosen == Again::Current {
        Replay::Restart(song)
    } else {
        Replay::Earlier(song)
    }
}

/// What happens to the last station when Hermes opens.
#[derive(Debug, PartialEq)]
enum Launch {
    Play(Station),
    /// Made the current station, waiting for Play.
    Select(Station),
    /// The song playing when Hermes quit, at `position` seconds; paused there unless `play`.
    Resume {
        station: Station,
        song: Box<Song>,
        position: f64,
        play: bool,
    },
    Nothing,
}

/// The saved song carries on only on the station it was saved with, and only if it has a stream.
fn launch(last: Option<Station>, play_on_launch: bool, saved: Option<NowPlaying>, quality: &str) -> Launch {
    let Some(station) = last else { return Launch::Nothing };
    match saved {
        Some(saved) if saved.station_id == station.station_id && !saved.song.url(quality).is_empty() => {
            Launch::Resume {
                station,
                song: Box::new(saved.song),
                position: saved.position,
                play: play_on_launch,
            }
        }
        _ if play_on_launch => Launch::Play(station),
        _ => Launch::Select(station),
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
    /// The saved accounts, or the one in use, changed.
    Accounts,
    /// Another song, or none.
    Song,
    /// Playing, paused or loading changed, or Keep awake was switched in Preferences.
    State,
    /// A rating or the history changed.
    Ratings,
    Volume,
    /// Something to tell the user in passing.
    Toast(String),
    /// The song was skipped as tired; [`App::undo_tired`] can take that back for a while.
    Tired(Box<Song>),
    /// What happens after this song changed.
    After,
    /// The song ended with Quit chosen: Hermes quits.
    Quit,
}

/// The player and the way to Pandora are type parameters so that tests can use stand-ins; the
/// defaults are the real ones.
pub struct App<P: Playback = Player, T: Transport = Http> {
    pub settings: Rc<Settings>,
    pub pandora: Rc<Pandora<T>>,
    pub player: Rc<P>,
    keyring: Box<dyn Keyring>,
    /// Kept in memory in case there is no keyring.
    password: Rc<RefCell<Option<String>>>,
    history_path: PathBuf,
    now_playing_path: PathBuf,
    history: RefCell<Vec<Song>>,
    last_played_path: PathBuf,
    /// When each station was last played, by station id; see [`settings::load_last_played`].
    last_played: RefCell<HashMap<String, i64>>,
    /// The genre stations, fetched once.
    pub genres: RefCell<Option<Vec<Genre>>>,
    screen: RefCell<Screen>,
    /// What went wrong, while the main screen shows a failure in place of the player.
    failure: RefCell<Option<String>>,
    retry: Cell<Option<Retry>>,
    retry_timer: RefCell<Option<glib::SourceId>>,
    /// The song waiting to be reported as tired, and the timer that reports it.
    tired: RefCell<Option<(Song, glib::JoinHandle<()>)>>,
    /// Waits the given seconds; see [`App::new`].
    wait: Box<dyn Fn(u32) -> Pin<Box<dyn Future<Output = ()>>>>,
    /// The last station was resumed, which happens once per launch.
    started: Cell<bool>,
    /// What happens when this song ends; any other song clears it.
    after: Cell<Option<After>>,
    /// Songs skipped in a row as heard recently; see [`skip_heard`].
    skipped: Cell<u32>,
    /// The song the player tells of next was chosen (resumed on launch, or played again), so it is
    /// never skipped.
    chosen: Cell<bool>,
    listeners: RefCell<Vec<Rc<dyn Fn(&Event)>>>,
}

impl<P: Playback + 'static, T: Transport + 'static> App<P, T> {
    /// `player` makes the player once Pandora and the settings exist. `state_dir` holds the
    /// history, the song playing at quit and when each station was last played. `wait` waits the
    /// given seconds, as [`glib::timeout_future_seconds`] does; tests move it forward at once.
    pub fn new(
        settings: Settings,
        transport: T,
        state_dir: PathBuf,
        keyring: Box<dyn Keyring>,
        player: impl FnOnce(Rc<Pandora<T>>, Rc<Settings>) -> Result<Rc<P>, String>,
        wait: impl Fn(u32) -> Pin<Box<dyn Future<Output = ()>>> + 'static,
    ) -> Result<Rc<Self>, String> {
        let settings = Rc::new(settings);
        let password = Rc::new(RefCell::new(None::<String>));
        let credentials = {
            let (settings, password) = (settings.clone(), password.clone());
            move || {
                let username = settings.get().account;
                password
                    .borrow()
                    .clone()
                    .filter(|_| !username.is_empty())
                    .map(|password| (username, password))
            }
        };
        let pandora = Rc::new(Pandora::new(transport, credentials, system_clock));
        let player = player(pandora.clone(), settings.clone())?;
        player.set_volume(settings.get().volume);
        let history_path = state_dir.join("history.json");
        let last_played_path = state_dir.join("last-played.json");
        let app = Rc::new(App {
            settings,
            pandora,
            player,
            keyring,
            password,
            history: RefCell::new(settings::load_history(&history_path)),
            history_path,
            now_playing_path: state_dir.join("now-playing.json"),
            last_played: RefCell::new(settings::load_last_played(&last_played_path)),
            last_played_path,
            genres: RefCell::default(),
            screen: RefCell::new(Screen::Loading),
            failure: RefCell::default(),
            retry: Cell::default(),
            retry_timer: RefCell::default(),
            tired: RefCell::default(),
            wait: Box::new(wait),
            started: Cell::default(),
            after: Cell::default(),
            skipped: Cell::default(),
            chosen: Cell::default(),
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
    fn spawn<F: Future<Output = ()> + 'static>(self: &Rc<Self>, work: impl FnOnce(Rc<Self>) -> F) {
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

    pub fn last_played(&self) -> HashMap<String, i64> {
        self.last_played.borrow().clone()
    }

    pub fn after(&self) -> Option<After> {
        self.after.get()
    }

    /// An ad plays: it cannot be rated, skipped, sought in, played again or marked as tired.
    fn in_ad(&self) -> bool {
        self.player.song().is_some_and(|song| song.is_ad())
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
        let username = self.settings.get().account;
        let known = self.password.borrow().clone();
        let password = known.or_else(|| {
            Some(&username)
                .filter(|name| !name.is_empty())
                .and_then(|name| self.keyring.load(name))
        });
        let Some(password) = password else {
            return self.show_login(None);
        };
        self.log_in(username, password);
    }

    /// Signs in as the account in use with `password`, then loads the stations; refused, shows
    /// the form with the reason.
    fn log_in(self: &Rc<Self>, username: String, password: String) {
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
                    app.change_accounts(|values| values.add_account(&username));
                    app.password.replace(Some(password.clone()));
                    if !app.keyring.save(&username, &password) {
                        app.toast("No keyring available: the password was not saved.");
                    }
                    app.load_stations();
                }
                Err(error) => app.show_login(Some(error.to_string())),
            }
        });
    }

    /// Forgets the account in use.
    pub fn sign_out(self: &Rc<Self>) {
        self.forget_account(&self.settings.get().account);
    }

    /// Signs in as the saved account `username` and plays its last station. Without its password
    /// in the keyring, or refused, shows the form with the reason.
    pub fn switch_account(self: &Rc<Self>, username: &str) {
        let values = self.settings.get();
        if !values.has_account(username) || values.account == username && self.pandora.authenticated() {
            return;
        }
        self.leave();
        self.change_accounts(|values| values.account = username.to_string());
        match self.keyring.load(username) {
            Some(password) => self.log_in(username.to_string(), password),
            None => self.show_login(Some(format!("The password for {username} is not in the keyring."))),
        }
    }

    /// Signs out to show an empty sign-in form; every account stays saved.
    pub fn add_account(self: &Rc<Self>) {
        self.leave();
        self.change_accounts(|values| values.account.clear());
        self.show_login(None);
    }

    /// Takes `username` off the list and its password out of the keyring. If it is in use, signs
    /// out and shows the sign-in form; otherwise playback goes on.
    pub fn forget_account(self: &Rc<Self>, username: &str) {
        self.keyring.clear(username);
        let in_use = self.settings.get().account == username;
        self.change_accounts(|values| values.forget_account(username));
        if in_use {
            self.leave();
            self.show_login(None);
        }
    }

    /// Changes the saved accounts, and tells the views.
    fn change_accounts(&self, change: impl FnOnce(&mut settings::Values)) {
        self.settings.update(change);
        self.emit(Event::Accounts);
    }

    /// Stops playing and signs out of Pandora, so that another account can sign in. The song saved
    /// for the next launch goes: it belongs to the account that played it.
    fn leave(&self) {
        self.player.stop();
        self.pandora.logout();
        self.password.replace(None);
        self.started.set(false);
        if let Err(error) = settings::save_now_playing(&self.now_playing_path, None) {
            eprintln!("hermes: cannot save the song playing: {error}");
        }
        self.emit(Event::Stations);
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
                        let last = app.pandora.station_for_id(values.last_station());
                        let saved = settings::load_now_playing(&app.now_playing_path);
                        match launch(last, values.play_on_launch, saved, &values.quality) {
                            Launch::Play(station) => app.play(station),
                            Launch::Select(station) => app.player.set_station(Some(station), false),
                            Launch::Resume {
                                station,
                                song,
                                position,
                                play,
                            } => {
                                app.cancel_retry();
                                app.chosen.set(true);
                                app.player.resume(station.clone(), *song, position, play);
                                if play {
                                    app.played(&station);
                                }
                                app.emit(Event::Screen);
                            }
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
            .update(|values| values.set_last_station(&station.station_id));
        self.player.set_station(Some(station.clone()), true);
        self.player.play(); // same station again: just make sure it plays
        self.played(&station);
        self.emit(Event::Screen);
    }

    /// Plays the station with id or name `wanted` (see [`scripting::find_station`]). With none,
    /// changes nothing and says what was asked for.
    pub fn switch_station(self: &Rc<Self>, wanted: &str) -> Result<(), String> {
        let station = scripting::find_station(&self.pandora.stations(), wanted);
        self.play(station.ok_or_else(|| format!("No station {wanted:?}"))?);
        Ok(())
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

    /// Turns `station` on or off in Shuffle. The list is shown again either way, so that after a
    /// refusal it shows the choice Pandora kept.
    pub fn shuffle_station(self: &Rc<Self>, station: Station, on: bool) {
        let chosen = toggle_quickmix(&quickmix_choice(&self.pandora.stations()), &station.station_id, on);
        self.spawn(|app| async move {
            if let Err(error) = app.pandora.set_quickmix(&chosen).await {
                app.report(&error);
            }
            app.emit(Event::Stations);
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
                        app.settings.update(|values| values.set_last_station(""));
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

    /// Shelve the current song for a month, and move on. Pandora is told only after
    /// [`TIRED_UNDO_SECONDS`], so that [`Self::undo_tired`] can take it back; a song still waiting
    /// from before is sent at once.
    pub fn tired(self: &Rc<Self>) {
        let Some(song) = self.player.song().filter(|song| !song.is_ad()) else {
            return;
        };
        glib::spawn_future_local(self.send_tired());
        let wait = (self.wait)(TIRED_UNDO_SECONDS);
        let weak = Rc::downgrade(self);
        let token = song.token.clone();
        let timer = glib::spawn_future_local(async move {
            wait.await;
            let Some(app) = weak.upgrade() else { return };
            // This timer is the one running: nothing to cancel.
            if let Some((song, _)) = app.take_tired(&token) {
                app.tell_tired(&song).await;
            }
        });
        self.tired.replace(Some((song.clone(), timer)));
        self.player.next();
        self.emit(Event::Tired(Box::new(song)));
    }

    /// Takes back "tired" for the song with `token`, if it still waits. It stays skipped.
    pub fn undo_tired(&self, token: &str) {
        if let Some((_, timer)) = self.take_tired(token) {
            timer.abort();
        }
    }

    /// Sends the song waiting to be reported as tired, if any, at once: for a second "tired", and
    /// before quitting.
    pub fn send_tired(self: &Rc<Self>) -> impl Future<Output = ()> + 'static {
        let waiting = self.tired.take().map(|(song, timer)| {
            timer.abort();
            song
        });
        let app = self.clone();
        async move {
            if let Some(song) = waiting {
                app.tell_tired(&song).await;
            }
        }
    }

    /// The waiting song and its timer, if the song has `token`.
    fn take_tired(&self, token: &str) -> Option<(Song, glib::JoinHandle<()>)> {
        self.tired.borrow_mut().take_if(|(song, _)| song.token == token)
    }

    /// Tells Pandora that `song` is shelved for a month (`user.sleepSong`).
    async fn tell_tired(&self, song: &Song) {
        if let Err(error) = self.pandora.tired_of_song(&song.token).await {
            self.report(&error);
        }
    }

    /// The song Play Again on the previous song would play, if any.
    pub fn previous(&self) -> Option<Song> {
        previous(self.player.song().as_ref(), &self.history.borrow()).cloned()
    }

    /// Plays the current song from the start, or the previous one now; the queue stays as it is.
    pub fn play_again(self: &Rc<Self>, chosen: Again) {
        if self.in_ad() {
            return;
        }
        let current = self.player.song();
        let quality = self.settings.get().quality;
        let replay = replay(
            current.as_ref(),
            &self.history.borrow(),
            chosen,
            &quality,
            system_clock(),
        );
        match replay {
            Replay::Restart(song) | Replay::Earlier(song) => {
                self.chosen.set(true);
                self.player.play_song(song);
            }
            Replay::Expired => self.toast("This song can no longer be played."),
            Replay::Nothing => {}
        }
    }

    /// Stop or quit when this song ends; choosing the same again takes it back.
    pub fn choose_after(&self, chosen: After) {
        self.set_after(choose(self.after.get(), chosen));
    }

    fn set_after(&self, after: Option<After>) {
        if self.after.replace(after) != after {
            self.emit(Event::After);
        }
    }

    /// Like or dislike; doing the same again removes the rating.
    pub fn rate(self: &Rc<Self>, song: Song, liked: bool) {
        self.emit(Event::Ratings); // undo a toggled button until Pandora confirms
        if song.is_ad() {
            return;
        }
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

    /// Bookmarks `song` or its artist, and says so.
    pub fn bookmark(self: &Rc<Self>, song: Song, kind: Bookmark) {
        if song.is_ad() {
            return;
        }
        self.spawn(|app| async move {
            let (done, told) = match kind {
                Bookmark::Song => (
                    app.pandora.bookmark_song(&song.token).await,
                    format!("Bookmarked “{}”", song.title),
                ),
                Bookmark::Artist => (
                    app.pandora.bookmark_artist(&song.token).await,
                    format!("Bookmarked {}", song.artist),
                ),
            };
            match done {
                Ok(()) => app.toast(told),
                Err(error) => app.report(&error),
            }
        });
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

    /// Does what a click or drag on the progress bar asks; the next song as the Next button does.
    pub fn seek(self: &Rc<Self>, target: player::Seek) {
        match target {
            player::Seek::To(position) if !self.in_ad() => self.player.seek(position),
            player::Seek::Next => self.next(),
            _ => {}
        }
    }

    /// The next song, as the Next button asks; an ad plays to its end.
    pub fn next(self: &Rc<Self>) {
        if !self.in_ad() {
            self.player.next();
        }
    }

    pub fn set_volume(&self, volume: f64) {
        self.player.set_volume(volume);
        self.settings.update(|values| values.volume = self.player.volume());
        self.emit(Event::Volume);
    }

    /// History is a convenience; playing music matters more, so a failure to save is only
    /// reported on standard error.
    pub fn save_history(&self) {
        if let Err(error) = settings::save_history(&self.history_path, &self.history.borrow()) {
            eprintln!("hermes: cannot save the history: {error}");
        }
    }

    /// Records that `station` plays now, for the "last played" order, and shows the stations again
    /// once the player has it, so the playing row stays selected. Like the history, a failure
    /// to save is only reported on standard error.
    fn played(&self, station: &Station) {
        self.last_played
            .borrow_mut()
            .insert(station.station_id.clone(), system_clock());
        if let Err(error) = settings::save_last_played(&self.last_played_path, &self.last_played.borrow()) {
            eprintln!("hermes: cannot save the stations played: {error}");
        }
        self.emit(Event::Stations);
    }

    /// Saves the current song at `position` seconds, or that there is none, for the next launch.
    /// Like the history, a failure is only reported on standard error.
    pub fn save_now_playing(&self, position: f64) {
        let now_playing = self
            .player
            .station()
            .zip(self.player.song().filter(|song| !song.is_ad()))
            .map(|(station, song)| NowPlaying {
                station_id: station.station_id,
                song,
                position,
            });
        if let Err(error) = settings::save_now_playing(&self.now_playing_path, now_playing.as_ref()) {
            eprintln!("hermes: cannot save the song playing: {error}");
        }
    }

    /// Tells Pandora that an ad started. It plays all the same if that fails.
    fn register_ad(self: &Rc<Self>, tracking: Vec<String>) {
        let station_id = self
            .player
            .station()
            .map(|station| station.station_id)
            .unwrap_or_default();
        self.spawn(|app| async move {
            if let Err(error) = app.pandora.register_ad(&station_id, &tracking).await {
                eprintln!("hermes: cannot register the ad: {error}");
            }
        });
    }

    fn on_player(self: &Rc<Self>, event: player::Event) {
        match event {
            player::Event::Song => {
                // A song that did not end was skipped; the choice was for it.
                self.set_after(None);
                match self.player.song() {
                    // An ad is never skipped, nor kept in the history.
                    Some(Song { ad: Some(ad), .. }) => self.register_ad(ad.tracking),
                    Some(song) => {
                        let on = self.settings.get().skip_recent;
                        let skipped = self.skipped.get();
                        if !self.chosen.replace(false) && skip_heard(on, &song, &self.history.borrow(), skipped) {
                            self.skipped.set(skipped + 1);
                            self.player.next();
                            return;
                        }
                        self.skipped.set(0);
                        remember(&mut self.history.borrow_mut(), song);
                        self.save_history();
                    }
                    None => {}
                }
                self.emit(Event::Song);
            }
            player::Event::State => self.emit(Event::State),
            player::Event::Ended => {
                let end = at_end(self.after.get());
                self.set_after(None);
                match end {
                    End::Next => self.player.next(),
                    End::Pause => self.player.pause(),
                    End::Quit => self.emit(Event::Quit),
                }
            }
            player::Event::Failed(message, code) => self.show_failure(message, code, Retry::Play),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::pandora::tests::{FakeServer, server};
    use crate::pandora::{INVALID_PASSWORD, INVALID_USERNAME};
    use crate::settings::tests::Dir;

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
            quickmix_ids: Vec::new(),
        }
    }

    /// A song saved at 42 seconds on `station_id`, with a stream only in high quality.
    fn saved(station_id: &str) -> NowPlaying {
        NowPlaying {
            station_id: station_id.to_string(),
            song: Song {
                high_url: "https://example.com/s".to_string(),
                ..song("s")
            },
            position: 42.0,
        }
    }

    #[test]
    fn launch_plays_or_selects_the_last_station() {
        assert_eq!(launch(None, true, None, "high"), Launch::Nothing);
        assert_eq!(launch(None, false, None, "high"), Launch::Nothing);
        assert_eq!(
            launch(Some(station("a")), true, None, "high"),
            Launch::Play(station("a"))
        );
        assert_eq!(
            launch(Some(station("a")), false, None, "high"),
            Launch::Select(station("a"))
        );
    }

    #[test]
    fn launch_resumes_the_saved_song_on_its_station_only() {
        for play in [true, false] {
            let resume = Launch::Resume {
                station: station("a"),
                song: Box::new(saved("a").song),
                position: 42.0,
                play,
            };
            assert_eq!(launch(Some(station("a")), play, Some(saved("a")), "high"), resume);
        }
        // Another station, or none.
        assert_eq!(
            launch(Some(station("a")), true, Some(saved("b")), "high"),
            Launch::Play(station("a"))
        );
        assert_eq!(
            launch(Some(station("a")), false, Some(saved("b")), "high"),
            Launch::Select(station("a"))
        );
        assert_eq!(launch(None, true, Some(saved("a")), "high"), Launch::Nothing);
        // A song without a stream.
        let mut silent = saved("a");
        silent.song.high_url.clear();
        assert_eq!(
            launch(Some(station("a")), true, Some(silent), "high"),
            Launch::Play(station("a"))
        );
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
    fn the_end_of_a_song_plays_the_next_or_does_what_was_chosen() {
        assert_eq!(at_end(None), End::Next);
        assert_eq!(at_end(Some(After::Stop)), End::Pause);
        assert_eq!(at_end(Some(After::Quit)), End::Quit);
    }

    #[test]
    fn choosing_again_takes_it_back_and_the_other_replaces_it() {
        assert_eq!(choose(None, After::Stop), Some(After::Stop));
        assert_eq!(choose(Some(After::Stop), After::Stop), None);
        assert_eq!(choose(Some(After::Quit), After::Quit), None);
        assert_eq!(choose(Some(After::Stop), After::Quit), Some(After::Quit));
        assert_eq!(choose(Some(After::Quit), After::Stop), Some(After::Stop));
    }

    /// A song with `title` by `artist`.
    fn by(token: &str, title: &str, artist: &str) -> Song {
        Song {
            title: title.to_string(),
            artist: artist.to_string(),
            ..song(token)
        }
    }

    #[test]
    fn skips_a_song_heard_recently_only_when_asked() {
        let heard = by("new", "Song", "Band");
        let history = vec![by("old", "song", "BAND")];
        assert!(skip_heard(true, &heard, &history, 0));
        assert!(!skip_heard(false, &heard, &history, 0));
        assert!(!skip_heard(true, &heard, &[], 0));
        assert!(!skip_heard(true, &heard, &[by("old", "Song", "Other")], 0));
        assert!(!skip_heard(true, &heard, &[by("old", "Other", "Band")], 0));
    }

    #[test]
    fn only_the_newest_history_songs_count_as_heard_recently() {
        let heard = by("new", "Song", "Band");
        let mut history: Vec<_> = (0..RECENT_SONGS).map(|n| by(&n.to_string(), "x", "y")).collect();
        history.push(by("old", "Song", "Band"));
        assert!(!skip_heard(true, &heard, &history, 0));
        history.remove(0);
        assert!(skip_heard(true, &heard, &history, 0));
    }

    #[test]
    fn after_a_few_skips_in_a_row_the_next_song_plays() {
        let heard = by("new", "Song", "Band");
        let history = vec![by("old", "Song", "Band")];
        assert!(skip_heard(true, &heard, &history, SKIPS_IN_A_ROW - 1));
        assert!(!skip_heard(true, &heard, &history, SKIPS_IN_A_ROW));
    }

    const NOW: i64 = 1_000_000;

    /// A song with a stream in high quality, started `ago` seconds before [`NOW`].
    fn started(token: &str, ago: f64) -> Song {
        Song {
            high_url: "https://example.com/s".to_string(),
            play_date: NOW as f64 - ago,
            ..song(token)
        }
    }

    #[test]
    fn play_again_restarts_the_current_song() {
        let current = started("c", 60.0);
        let history = [current.clone(), started("p", 300.0)];
        let again = replay(Some(&current), &history, Again::Current, "high", NOW);
        assert_eq!(again, Replay::Restart(current.clone()));
        // Also before the current song is in the history.
        assert_eq!(
            replay(Some(&current), &[], Again::Current, "high", NOW),
            Replay::Restart(current)
        );
    }

    #[test]
    fn play_again_plays_the_newest_song_before_the_current_one() {
        let current = started("c", 60.0);
        let history = [current.clone(), started("p", 300.0), started("q", 600.0)];
        let again = replay(Some(&current), &history, Again::Previous, "high", NOW);
        assert_eq!(again, Replay::Earlier(started("p", 300.0)));
        // With no song playing, the newest one is the previous.
        let again = replay(None, &history[1..], Again::Previous, "high", NOW);
        assert_eq!(again, Replay::Earlier(started("p", 300.0)));
    }

    #[test]
    fn play_again_refuses_a_song_whose_link_has_run_out() {
        let old = started("p", LINK_SECONDS + 1.0);
        let current = started("c", 60.0);
        let history = [current.clone(), old.clone()];
        assert_eq!(
            replay(Some(&current), &history, Again::Previous, "high", NOW),
            Replay::Expired
        );
        assert_eq!(replay(Some(&old), &[], Again::Current, "high", NOW), Replay::Expired);
        // Right at the limit it still plays.
        let last = started("p", LINK_SECONDS);
        assert_eq!(
            replay(Some(&last), &[], Again::Current, "high", NOW),
            Replay::Restart(last)
        );
        // No link at the chosen quality.
        let silent = Song {
            high_url: String::new(),
            ..started("p", 60.0)
        };
        assert_eq!(replay(Some(&silent), &[], Again::Current, "high", NOW), Replay::Expired);
    }

    #[test]
    fn play_again_with_nothing_to_replay_does_nothing() {
        let current = started("c", 60.0);
        assert_eq!(replay(None, &[], Again::Current, "high", NOW), Replay::Nothing);
        assert_eq!(
            replay(None, std::slice::from_ref(&current), Again::Current, "high", NOW),
            Replay::Nothing
        );
        assert_eq!(
            replay(
                Some(&current),
                std::slice::from_ref(&current),
                Again::Previous,
                "high",
                NOW
            ),
            Replay::Nothing
        );
        assert_eq!(replay(None, &[], Again::Previous, "high", NOW), Replay::Nothing);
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

    // -- the app with stand-ins -----------------------------------------------------------------

    /// What the stand-in player was told.
    #[derive(Debug, PartialEq)]
    enum Call {
        /// A station token and whether to play it.
        SetStation(Option<String>, bool),
        /// Station token, song token, position and whether to play.
        Resume(String, String, f64, bool),
        Play,
        Pause,
        Next,
        /// A song token.
        PlaySong(String),
        Seek(f64),
        ClearQueue,
        Stop,
        SetRating(String, i64),
    }

    #[derive(Default)]
    struct FakePlayer {
        calls: RefCell<Vec<Call>>,
        station: RefCell<Option<Station>>,
        song: RefCell<Option<Song>>,
        volume: Cell<f64>,
        listener: RefCell<Option<Box<dyn Fn(player::Event)>>>,
    }

    impl FakePlayer {
        fn call(&self, call: Call) {
            self.calls.borrow_mut().push(call);
        }

        /// Tells the app what happened, as the real player does.
        fn tell(&self, event: player::Event) {
            (self.listener.borrow().as_ref().unwrap())(event);
        }

        /// Starts playing `song`.
        fn sing(&self, song: Song) {
            self.song.replace(Some(song));
            self.tell(player::Event::Song);
        }
    }

    impl Playback for FakePlayer {
        fn listen(&self, listener: impl Fn(player::Event) + 'static) {
            self.listener.replace(Some(Box::new(listener)));
        }
        fn set_station(self: &Rc<Self>, station: Option<Station>, play: bool) {
            let token = station.as_ref().map(|station| station.token.clone());
            self.call(Call::SetStation(token, play));
            self.station.replace(station);
        }
        fn resume(self: &Rc<Self>, station: Station, song: Song, position: f64, play: bool) {
            let call = Call::Resume(station.token.clone(), song.token.clone(), position, play);
            self.call(call);
            self.station.replace(Some(station));
            self.song.replace(Some(song));
            self.tell(player::Event::Song); // as the real player does
        }
        fn play(self: &Rc<Self>) {
            self.call(Call::Play);
        }
        fn pause(&self) {
            self.call(Call::Pause);
        }
        fn next(self: &Rc<Self>) {
            self.call(Call::Next);
        }
        fn play_song(self: &Rc<Self>, song: Song) {
            self.call(Call::PlaySong(song.token.clone()));
            self.sing(song);
        }
        fn seek(&self, position: f64) {
            self.call(Call::Seek(position));
        }
        fn clear_queue(&self) {
            self.call(Call::ClearQueue);
        }
        fn stop(self: &Rc<Self>) {
            self.call(Call::Stop);
        }
        fn station(&self) -> Option<Station> {
            self.station.borrow().clone()
        }
        fn song(&self) -> Option<Song> {
            self.song.borrow().clone()
        }
        fn set_rating(&self, token: &str, rating: i64) {
            self.call(Call::SetRating(token.to_string(), rating));
            if let Some(song) = self.song.borrow_mut().as_mut().filter(|song| song.token == token) {
                song.rating = rating;
            }
        }
        fn volume(&self) -> f64 {
            self.volume.get()
        }
        fn set_volume(&self, volume: f64) {
            self.volume.set(volume.clamp(0.0, 1.0)); // as the real player does
        }
    }

    /// Passwords by username; a broken one saves nothing, as when there is no keyring.
    #[derive(Default)]
    struct FakeKeyring {
        passwords: RefCell<std::collections::HashMap<String, String>>,
        broken: bool,
    }

    impl FakeKeyring {
        /// Holds the one password the fake server takes.
        fn with_password() -> FakeKeyring {
            let keyring = FakeKeyring::default();
            keyring.save(USERNAME, "secret");
            keyring
        }

        fn password(&self, username: &str) -> Option<String> {
            self.passwords.borrow().get(username).cloned()
        }
    }

    impl Keyring for FakeKeyring {
        fn load(&self, username: &str) -> Option<String> {
            self.password(username)
        }
        fn save(&self, username: &str, password: &str) -> bool {
            if !self.broken {
                self.passwords.borrow_mut().insert(username.into(), password.into());
            }
            !self.broken
        }
        fn clear(&self, username: &str) -> bool {
            self.passwords.borrow_mut().remove(username).is_some()
        }
    }

    impl Keyring for Rc<FakeKeyring> {
        fn load(&self, username: &str) -> Option<String> {
            (**self).load(username)
        }
        fn save(&self, username: &str, password: &str) -> bool {
            (**self).save(username, password)
        }
        fn clear(&self, username: &str) -> bool {
            (**self).clear(username)
        }
    }

    const USERNAME: &str = "me@example.com";

    type TestApp = App<FakePlayer, Rc<FakeServer>>;

    /// The app with what it was given and what it said.
    struct Fixture {
        app: Rc<TestApp>,
        server: Rc<FakeServer>,
        keyring: Rc<FakeKeyring>,
        events: Rc<RefCell<Vec<Event>>>,
        history_path: PathBuf,
        context: glib::MainContext,
        clock: Rc<FakeClock>,
    }

    /// Time that passes only when a test says so.
    #[derive(Default)]
    struct FakeClock {
        seconds: Cell<u32>,
        waiting: RefCell<Vec<std::task::Waker>>,
    }

    impl FakeClock {
        /// Waits until `seconds` from now have passed on this clock.
        fn wait(self: &Rc<Self>, seconds: u32) -> Pin<Box<dyn Future<Output = ()>>> {
            let (clock, due) = (self.clone(), self.seconds.get() + seconds);
            Box::pin(std::future::poll_fn(move |cx| {
                if clock.seconds.get() >= due {
                    return std::task::Poll::Ready(());
                }
                clock.waiting.borrow_mut().push(cx.waker().clone());
                std::task::Poll::Pending
            }))
        }
    }

    impl Fixture {
        /// Lets the app work until it waits for nothing.
        fn settle(&self) {
            while self.context.iteration(false) {}
        }

        /// Lets the app work for `seconds` on the fake clock, its waits included.
        fn wait(&self, seconds: u32) {
            self.settle();
            self.clock.seconds.set(self.clock.seconds.get() + seconds);
            self.clock.waiting.take().into_iter().for_each(std::task::Waker::wake);
            self.settle();
        }

        /// The songs reported as tired, in order.
        fn slept(&self) -> Vec<String> {
            let calls = self.server.calls.borrow();
            let slept = calls.iter().filter(|(method, _)| method == "user.sleepSong");
            slept
                .map(|(_, sent)| sent["trackToken"].as_str().unwrap().to_string())
                .collect()
        }

        fn player(&self) -> &FakePlayer {
            &self.app.player
        }

        /// Forgets what was sent, told and said so far.
        fn forget(&self) {
            self.server.calls.borrow_mut().clear();
            self.player().calls.borrow_mut().clear();
            self.events.borrow_mut().clear();
        }

        fn emitted(&self, event: Event) -> bool {
            self.events.borrow().contains(&event)
        }

        fn toasts(&self) -> Vec<String> {
            let toast = |event: &Event| match event {
                Event::Toast(message) => Some(message.clone()),
                _ => None,
            };
            self.events.borrow().iter().filter_map(toast).collect()
        }

        /// The usernames signed in with, in order.
        fn signed_in_as(&self) -> Vec<String> {
            let calls = self.server.calls.borrow();
            let logins = calls.iter().filter(|(method, _)| method == "auth.userLogin");
            logins
                .map(|(_, sent)| sent["username"].as_str().unwrap().to_string())
                .collect()
        }

        /// The usernames of the saved accounts, and the one in use.
        fn accounts(&self) -> (Vec<String>, String) {
            let values = self.app.settings.get();
            let names = values.accounts.into_iter().map(|account| account.username);
            (names.collect(), values.account)
        }

        /// The ratings of the history songs, newest first, as saved.
        fn saved_ratings(&self) -> Vec<(String, i64)> {
            let history = settings::load_history(&self.history_path);
            history.into_iter().map(|song| (song.token, song.rating)).collect()
        }
    }

    /// Opens the app with `keyring` and the settings `values` makes, on a Pandora with the
    /// stations 1, 2 and the shared 3, then runs `test`. The app runs on a main loop of its own,
    /// with files in a folder of its own.
    fn opened(
        name: &str,
        keyring: FakeKeyring,
        values: impl FnOnce(&mut settings::Values),
        test: impl FnOnce(&Fixture),
    ) {
        let dir = Dir::new(&format!("app-{name}"));
        let settings = Settings::load(dir.0.join("config.json"));
        settings.update(values);
        let server = server();
        server.result(
            "user.getStationList",
            json!({ "stations": [
                { "stationToken": "1", "stationId": "1", "stationName": "Beta" },
                { "stationToken": "2", "stationId": "2", "stationName": "Alpha" },
                { "stationToken": "3", "stationId": "3", "stationName": "Theirs", "isShared": true },
            ] }),
        );
        let keyring = Rc::new(keyring);
        let history_path = dir.0.join("history.json");
        let clock = Rc::new(FakeClock::default());
        let waits = clock.clone();
        let app = App::new(
            settings,
            server.clone(),
            dir.0.clone(),
            Box::new(keyring.clone()),
            |_, _| Ok(Rc::new(FakePlayer::default())),
            move |seconds| waits.wait(seconds),
        )
        .unwrap();
        let events = Rc::new(RefCell::new(Vec::new()));
        let heard = events.clone();
        app.listen(move |event| heard.borrow_mut().push(event.clone()));
        let fixture = Fixture {
            app,
            server,
            keyring,
            events,
            history_path,
            context: glib::MainContext::new(),
            clock,
        };
        fixture.context.with_thread_default(|| test(&fixture)).unwrap();
    }

    /// Opens the app with `last_station`, Play on launch `play_on_launch` and the song playing at
    /// quit `saved`, lets it sign in with the saved password and load the stations, then runs
    /// `test`.
    fn launched(
        name: &str,
        last_station: &str,
        play_on_launch: bool,
        saved: Option<NowPlaying>,
        test: impl FnOnce(&Fixture),
    ) {
        let values = |values: &mut settings::Values| {
            values.add_account(USERNAME);
            values.set_last_station(last_station);
            values.play_on_launch = play_on_launch;
            values.quality = "high".to_string();
        };
        opened(name, FakeKeyring::with_password(), values, |fixture| {
            settings::save_now_playing(&fixture.app.now_playing_path, saved.as_ref()).unwrap();
            fixture.app.start();
            fixture.settle();
            test(fixture);
        });
    }

    /// The automatic retry runs on the default main loop, which one thread at a time may hold:
    /// tests that set it take turns.
    fn retry_timer_turn() -> std::sync::MutexGuard<'static, ()> {
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn retry_pending(app: &TestApp) -> bool {
        app.retry_timer.borrow().is_some()
    }

    /// A song called "S" by "A", on `station_id`.
    fn rated(token: &str, station_id: &str, rating: i64) -> Song {
        Song {
            title: "S".to_string(),
            artist: "A".to_string(),
            station_id: station_id.to_string(),
            rating,
            ..song(token)
        }
    }

    // start-up

    #[test]
    fn plays_the_last_station_on_launch() {
        launched("play-on-launch", "1", true, None, |f| {
            assert!(f.app.pandora.authenticated());
            assert_eq!(
                *f.player().calls.borrow(),
                [Call::SetStation(Some("1".to_string()), true), Call::Play]
            );
            assert_eq!(f.app.screen(), Screen::Main);
            assert!(f.emitted(Event::Stations));
        });
    }

    #[test]
    fn only_selects_the_last_station_with_play_on_launch_off() {
        launched("select-on-launch", "1", false, None, |f| {
            assert_eq!(
                *f.player().calls.borrow(),
                [Call::SetStation(Some("1".to_string()), false)]
            );
            assert_eq!(f.app.screen(), Screen::Main);
        });
    }

    #[test]
    fn an_unknown_or_no_last_station_is_left_alone() {
        for (name, last_station) in [("unknown-station", "9"), ("no-station", "")] {
            launched(name, last_station, true, None, |f| {
                assert!(f.app.pandora.authenticated());
                assert!(f.player().calls.borrow().is_empty(), "{last_station:?}");
                assert_eq!(f.app.screen(), Screen::Main);
            });
        }
    }

    #[test]
    fn the_last_station_is_resumed_once_per_launch() {
        for play_on_launch in [true, false] {
            launched("resumed-once", "1", play_on_launch, None, |f| {
                let calls = f.player().calls.borrow().len();
                f.app.load_stations();
                f.settle();
                assert_eq!(f.app.screen(), Screen::Main);
                assert_eq!(f.player().calls.borrow().len(), calls, "{play_on_launch}");
            });
        }
    }

    #[test]
    fn resumes_the_saved_song_on_launch() {
        for play_on_launch in [true, false] {
            launched("resume-song", "1", play_on_launch, Some(saved("1")), |f| {
                assert_eq!(
                    *f.player().calls.borrow(),
                    [Call::Resume("1".to_string(), "s".to_string(), 42.0, play_on_launch)]
                );
                assert_eq!(f.app.screen(), Screen::Main);
            });
        }
    }

    #[test]
    fn playing_a_station_records_when() {
        launched("played", "", true, None, |f| {
            assert!(f.app.last_played().is_empty());
            f.forget();
            let before = system_clock();
            f.app.play(station("2"));
            let after = system_clock();
            let time = f.app.last_played()["2"];
            assert!(before <= time && time <= after, "{time}");
            assert_eq!(f.app.last_played().len(), 1);
            assert_eq!(settings::load_last_played(&f.app.last_played_path), f.app.last_played());
            assert!(f.emitted(Event::Stations));

            // Read back at the next start.
            let state_dir = f.app.last_played_path.parent().unwrap().to_path_buf();
            let settings = Settings::load(state_dir.join("config.json"));
            let keyring = Box::new(FakeKeyring::default());
            let player = |_: Rc<_>, _: Rc<_>| Ok(Rc::new(FakePlayer::default()));
            let clock = f.clock.clone();
            let again: Rc<TestApp> = App::new(settings, server(), state_dir, keyring, player, move |seconds| {
                clock.wait(seconds)
            })
            .unwrap();
            assert_eq!(again.last_played(), f.app.last_played());
        });
    }

    #[test]
    fn a_station_is_recorded_on_launch_only_when_it_plays() {
        let ids = |f: &Fixture| -> Vec<String> { f.app.last_played().into_keys().collect() };
        launched("played-launch", "1", true, None, |f| assert_eq!(ids(f), ["1"]));
        launched("played-select", "1", false, None, |f| assert!(ids(f).is_empty()));
        launched("played-resume", "1", true, Some(saved("1")), |f| {
            assert_eq!(ids(f), ["1"])
        });
        launched("played-paused", "1", false, Some(saved("1")), |f| {
            assert!(ids(f).is_empty())
        });
    }

    #[test]
    fn a_song_saved_on_another_station_is_not_resumed() {
        launched("resume-other", "1", true, Some(saved("2")), |f| {
            assert_eq!(
                *f.player().calls.borrow(),
                [Call::SetStation(Some("1".to_string()), true), Call::Play]
            );
        });
    }

    #[test]
    fn saves_the_song_playing_or_that_there_is_none() {
        launched("save-now-playing", "", true, None, |f| {
            let path = f.app.now_playing_path.clone();
            f.app.save_now_playing(12.5);
            assert!(path.exists());
            assert_eq!(settings::load_now_playing(&path), None);

            f.app.player.resume(station("1"), saved("1").song, 0.0, true);
            f.app.save_now_playing(12.5);
            let expected = NowPlaying {
                station_id: "1".to_string(),
                position: 12.5,
                ..saved("1")
            };
            assert_eq!(settings::load_now_playing(&path), Some(expected));
        });
    }

    #[test]
    fn without_a_username_or_a_saved_password_start_asks_for_them() {
        let no_username = |_: &mut settings::Values| {};
        let username = |values: &mut settings::Values| values.add_account(USERNAME);
        opened("no-username", FakeKeyring::with_password(), no_username, |f| {
            f.app.start();
            f.settle();
            assert_eq!(f.app.screen(), Screen::Login(None));
            assert!(f.server.methods().is_empty());
        });
        opened("no-password", FakeKeyring::default(), username, |f| {
            f.app.start();
            f.settle();
            assert_eq!(f.app.screen(), Screen::Login(None));
            assert!(f.server.methods().is_empty());
        });
    }

    // signing in and out

    #[test]
    fn signing_in_keeps_the_name_and_password_and_loads_the_stations() {
        opened(
            "sign-in",
            FakeKeyring::default(),
            |_| {},
            |f| {
                f.app.sign_in(USERNAME.to_string(), "secret".to_string());
                f.settle();
                assert_eq!(f.app.settings.get().account, USERNAME);
                assert_eq!(f.keyring.password(USERNAME).as_deref(), Some("secret"));
                assert_eq!(f.app.pandora.stations().len(), 3);
                assert!(f.emitted(Event::Stations));
                assert_eq!(f.app.screen(), Screen::Main);
                assert!(f.toasts().is_empty());
            },
        );
    }

    #[test]
    fn signing_in_without_a_keyring_says_the_password_was_not_saved() {
        let keyring = FakeKeyring {
            broken: true,
            ..FakeKeyring::default()
        };
        opened(
            "sign-in-no-keyring",
            keyring,
            |_| {},
            |f| {
                f.app.sign_in(USERNAME.to_string(), "secret".to_string());
                f.settle();
                assert_eq!(f.toasts(), ["No keyring available: the password was not saved."]);
                assert_eq!(f.app.screen(), Screen::Main);
            },
        );
    }

    #[test]
    fn a_refused_sign_in_shows_the_form_with_the_reason() {
        opened(
            "sign-in-refused",
            FakeKeyring::default(),
            |_| {},
            |f| {
                f.server.fail("auth.userLogin", INVALID_PASSWORD);
                f.app.sign_in(USERNAME.to_string(), "secret".to_string());
                f.settle();
                assert_eq!(f.app.screen(), Screen::Login(Some("Invalid password".to_string())));
                assert_eq!(f.app.settings.get().account, "");
                assert_eq!(f.keyring.password(USERNAME), None);
            },
        );
    }

    #[test]
    fn signing_out_forgets_the_password_and_the_session() {
        launched("sign-out", "1", true, None, |f| {
            f.forget();
            f.app.sign_out();
            assert_eq!(*f.player().calls.borrow(), [Call::Stop]);
            assert_eq!(f.keyring.password(USERNAME), None);
            assert!(!f.app.pandora.authenticated());
            assert!(f.emitted(Event::Stations));
            assert_eq!(f.app.screen(), Screen::Login(None));

            // The account was forgotten with its last station: signing in again adds it anew.
            f.forget();
            f.app.sign_in(USERNAME.to_string(), "secret".to_string());
            f.settle();
            assert!(f.player().calls.borrow().is_empty());
            assert_eq!(f.app.settings.get().last_station(), "");
            assert_eq!(f.app.screen(), Screen::Main);
        });
    }

    // accounts

    const OTHER: &str = "other@example.com";

    /// Signed in as [`USERNAME`] and playing its last station 1, with [`OTHER`] saved too: its
    /// last station is `other_station`, and its password is in the keyring if `other_password`.
    /// Runs `test` with everything so far forgotten.
    fn two_accounts(name: &str, other_station: &str, other_password: bool, test: impl FnOnce(&Fixture)) {
        let keyring = FakeKeyring::with_password();
        if other_password {
            keyring.save(OTHER, "secret");
        }
        let values = |values: &mut settings::Values| {
            values.add_account(OTHER);
            values.set_last_station(other_station);
            values.add_account(USERNAME);
            values.set_last_station("1");
            values.quality = "high".to_string();
        };
        opened(name, keyring, values, |f| {
            f.app.start();
            f.settle();
            assert_eq!(f.app.screen(), Screen::Main);
            f.forget();
            test(f);
        });
    }

    /// Both accounts are listed and their passwords kept.
    fn both_kept(f: &Fixture, in_use: &str) {
        assert_eq!(
            f.accounts(),
            (vec![OTHER.to_string(), USERNAME.to_string()], in_use.to_string())
        );
        assert_eq!(f.keyring.password(USERNAME).as_deref(), Some("secret"));
        assert_eq!(f.keyring.password(OTHER).as_deref(), Some("secret"));
    }

    #[test]
    fn signing_in_adds_the_account_once_and_writes_no_password() {
        opened(
            "accounts-add",
            FakeKeyring::default(),
            |_| {},
            |f| {
                f.app.sign_in(USERNAME.to_string(), "secret".to_string());
                f.settle();
                assert!(f.emitted(Event::Accounts));
                f.app.play(station("2"));
                f.app.add_account();
                f.app.sign_in(OTHER.to_string(), "secret".to_string());
                f.settle();
                f.app.add_account();
                f.app.sign_in(USERNAME.to_string(), "secret".to_string());
                f.settle();
                assert_eq!(
                    f.accounts(),
                    (vec![USERNAME.to_string(), OTHER.to_string()], USERNAME.to_string())
                );
                assert_eq!(f.keyring.password(OTHER).as_deref(), Some("secret"));
                // No file holds the password.
                let dir = f.history_path.parent().unwrap();
                for file in std::fs::read_dir(dir).unwrap() {
                    let path = file.unwrap().path();
                    let text = std::fs::read_to_string(&path).unwrap();
                    assert!(!text.contains("secret"), "{}", path.display());
                }
                let config = std::fs::read_to_string(dir.join("config.json")).unwrap();
                assert!(config.contains(OTHER));
            },
        );
    }

    #[test]
    fn switching_account_plays_its_last_station_not_the_saved_song() {
        two_accounts("accounts-switch", "2", true, |f| {
            settings::save_now_playing(&f.app.now_playing_path, Some(&saved("2"))).unwrap();
            f.app.switch_account(OTHER);
            assert!(!f.app.pandora.authenticated()); // signed out before signing in
            f.settle();
            assert_eq!(f.signed_in_as(), [OTHER]);
            assert_eq!(
                *f.player().calls.borrow(),
                [Call::Stop, Call::SetStation(Some("2".to_string()), true), Call::Play]
            );
            assert_eq!(settings::load_now_playing(&f.app.now_playing_path), None);
            assert_eq!(f.app.screen(), Screen::Main);
            assert!(f.emitted(Event::Accounts));
            both_kept(f, OTHER);

            // Playing a station changes this account's last station only.
            f.app.play(station("3"));
            let last: Vec<_> = f
                .app
                .settings
                .get()
                .accounts
                .into_iter()
                .map(|a| a.last_station)
                .collect();
            assert_eq!(last, ["3", "1"]);
        });
    }

    #[test]
    fn switching_to_an_account_without_a_last_station_shows_the_stations() {
        two_accounts("accounts-switch-none", "", true, |f| {
            f.app.switch_account(OTHER);
            f.settle();
            assert_eq!(f.signed_in_as(), [OTHER]);
            assert_eq!(*f.player().calls.borrow(), [Call::Stop]);
            assert_eq!(f.app.screen(), Screen::Main);
            assert_eq!(f.app.pandora.stations().len(), 3);
        });
    }

    #[test]
    fn switching_to_the_account_in_use_or_an_unknown_one_does_nothing() {
        two_accounts("accounts-switch-same", "2", true, |f| {
            for name in [USERNAME, "nobody@example.com"] {
                f.app.switch_account(name);
                f.settle();
                assert!(f.server.calls.borrow().is_empty(), "{name}");
                assert!(f.player().calls.borrow().is_empty(), "{name}");
                assert!(f.events.borrow().is_empty(), "{name}");
                both_kept(f, USERNAME);
            }
        });
    }

    #[test]
    fn switching_to_an_account_without_its_password_asks_for_it() {
        two_accounts("accounts-switch-no-password", "2", false, |f| {
            f.app.switch_account(OTHER);
            f.settle();
            let reason = format!("The password for {OTHER} is not in the keyring.");
            assert_eq!(f.app.screen(), Screen::Login(Some(reason)));
            assert!(f.server.calls.borrow().is_empty());
            assert_eq!(*f.player().calls.borrow(), [Call::Stop]);
            assert!(!f.app.pandora.authenticated());
            assert!(f.app.pandora.stations().is_empty());
            assert!(f.emitted(Event::Stations));
            assert_eq!(
                f.accounts(),
                (vec![OTHER.to_string(), USERNAME.to_string()], OTHER.to_string())
            );
            assert_eq!(f.keyring.password(USERNAME).as_deref(), Some("secret"));
            // The password of the account before is not used for this one.
            f.app.start();
            f.settle();
            assert_eq!(f.app.screen(), Screen::Login(None));
            assert!(f.server.calls.borrow().is_empty());
        });
    }

    #[test]
    fn a_refused_switch_shows_the_form_with_the_reason() {
        two_accounts("accounts-switch-refused", "2", true, |f| {
            f.server.fail("auth.userLogin", INVALID_PASSWORD);
            f.app.switch_account(OTHER);
            f.settle();
            assert_eq!(f.app.screen(), Screen::Login(Some("Invalid password".to_string())));
            both_kept(f, OTHER);
            // Asked again, it tries again.
            f.forget();
            f.app.switch_account(OTHER);
            f.settle();
            assert_eq!(f.signed_in_as(), [OTHER]);
            assert_eq!(f.app.screen(), Screen::Main);
        });
    }

    #[test]
    fn adding_an_account_shows_an_empty_form_and_keeps_every_account() {
        two_accounts("accounts-add-form", "2", true, |f| {
            f.app.add_account();
            assert_eq!(*f.player().calls.borrow(), [Call::Stop]);
            assert!(!f.app.pandora.authenticated());
            assert_eq!(f.app.screen(), Screen::Login(None));
            assert!(f.emitted(Event::Accounts));
            both_kept(f, "");
        });
    }

    #[test]
    fn forgetting_another_account_leaves_playback_alone() {
        two_accounts("accounts-forget-other", "2", true, |f| {
            f.app.forget_account(OTHER);
            assert_eq!(f.accounts(), (vec![USERNAME.to_string()], USERNAME.to_string()));
            assert_eq!(f.keyring.password(OTHER), None);
            assert_eq!(f.keyring.password(USERNAME).as_deref(), Some("secret"));
            assert!(f.player().calls.borrow().is_empty());
            assert!(f.app.pandora.authenticated());
            assert_eq!(f.app.screen(), Screen::Main);
            assert!(f.emitted(Event::Accounts));
        });
    }

    #[test]
    fn forgetting_the_account_in_use_or_signing_out_shows_the_form() {
        for sign_out in [false, true] {
            two_accounts("accounts-forget-in-use", "2", true, |f| {
                if sign_out {
                    f.app.sign_out();
                } else {
                    f.app.forget_account(USERNAME);
                }
                assert_eq!(f.accounts(), (vec![OTHER.to_string()], String::new()));
                assert_eq!(f.keyring.password(USERNAME), None);
                assert_eq!(f.keyring.password(OTHER).as_deref(), Some("secret"));
                assert_eq!(*f.player().calls.borrow(), [Call::Stop]);
                assert!(!f.app.pandora.authenticated());
                assert_eq!(f.app.screen(), Screen::Login(None));
            });
        }
    }

    // ratings

    #[test]
    fn liking_sends_a_like_and_marks_the_song_and_its_history() {
        launched("like", "1", true, None, |f| {
            f.player().sing(rated("old", "1", 0));
            f.player().sing(rated("t", "1", 0));
            f.forget();
            f.app.like();
            f.settle();
            let (method, sent) = f.server.last();
            assert_eq!(
                (method.as_str(), &sent["trackToken"], &sent["isPositive"]),
                ("station.addFeedback", &json!("t"), &json!(true))
            );
            assert_eq!(*f.player().calls.borrow(), [Call::SetRating("t".to_string(), 1)]);
            assert_eq!(f.saved_ratings(), [("t".to_string(), 1), ("old".to_string(), 0)]);
            assert_eq!(f.app.history()[0].rating, 1);
            assert!(f.emitted(Event::Ratings));

            // The same again takes the like back.
            f.server.result(
                "station.getStation",
                json!({ "feedback": { "thumbsUp": [{ "songName": "S", "artistName": "A", "feedbackId": "f" }] } }),
            );
            f.forget();
            f.app.like();
            f.settle();
            assert_eq!(f.server.methods(), ["station.getStation", "station.deleteFeedback"]);
            assert_eq!(f.server.last().1["feedbackId"], "f");
            assert_eq!(*f.player().calls.borrow(), [Call::SetRating("t".to_string(), 0)]);
            assert_eq!(f.saved_ratings()[0], ("t".to_string(), 0));
        });
    }

    #[test]
    fn disliking_the_current_song_skips_it() {
        launched("dislike", "1", true, None, |f| {
            f.player().sing(rated("t", "1", 0));
            f.forget();
            f.app.dislike();
            f.settle();
            let (method, sent) = f.server.last();
            assert_eq!(
                (method.as_str(), &sent["trackToken"], &sent["isPositive"]),
                ("station.addFeedback", &json!("t"), &json!(false))
            );
            assert_eq!(
                *f.player().calls.borrow(),
                [Call::ClearQueue, Call::Next, Call::SetRating("t".to_string(), -1)]
            );
            assert_eq!(f.app.history()[0].rating, -1);
        });
    }

    #[test]
    fn disliking_a_song_from_the_history_does_not_skip() {
        launched("dislike-history", "1", true, None, |f| {
            f.player().sing(rated("old", "1", 0));
            f.player().sing(rated("t", "1", 0));
            f.forget();
            f.app.rate(rated("old", "1", 0), false);
            f.settle();
            assert_eq!(f.server.last().1["trackToken"], "old");
            assert!(f.player().calls.borrow().is_empty());
            assert_eq!(f.saved_ratings(), [("t".to_string(), 0), ("old".to_string(), -1)]);
        });
    }

    #[test]
    fn songs_of_shared_or_unknown_stations_are_not_rated() {
        for (station, toast) in [
            ("3", "Songs on shared stations cannot be rated."),
            ("9", "This song's station no longer exists."),
        ] {
            launched("rate-refused", "1", true, None, |f| {
                f.player().sing(rated("t", station, 0));
                f.forget();
                f.app.like();
                f.settle();
                assert_eq!(f.toasts(), [toast]);
                assert!(f.server.methods().is_empty());
            });
        }
    }

    #[test]
    fn a_failed_rating_is_told_and_changes_nothing() {
        launched("rate-failed", "1", true, None, |f| {
            f.player().sing(rated("t", "1", 0));
            f.server.fail("station.addFeedback", 1000);
            f.forget();
            f.app.like();
            f.settle();
            assert_eq!(f.toasts(), ["Read only mode"]);
            assert_eq!(f.app.history()[0].rating, 0);
            assert!(f.player().calls.borrow().is_empty());
        });
    }

    #[test]
    fn bookmarks_a_song_or_its_artist_and_says_so() {
        let cases = [
            (Bookmark::Song, "bookmark.addSongBookmark", "Bookmarked “S”"),
            (Bookmark::Artist, "bookmark.addArtistBookmark", "Bookmarked A"),
        ];
        for (kind, method, toast) in cases {
            launched("bookmark", "1", true, None, |f| {
                f.forget();
                f.app.bookmark(rated("old", "1", 0), kind);
                f.settle();
                assert_eq!(f.server.methods(), [method]);
                assert_eq!(f.server.last().1["trackToken"], "old");
                assert_eq!(f.toasts(), [toast]);

                f.forget();
                f.server.fail(method, 1000);
                f.app.bookmark(rated("old", "1", 0), kind);
                f.settle();
                assert_eq!(f.server.methods(), [method]);
                assert_eq!(f.toasts(), ["Read only mode"]);
            });
        }
    }

    #[test]
    fn tired_skips_at_once_and_tells_pandora_only_when_not_undone() {
        launched("tired", "1", true, None, |f| {
            f.forget();
            f.app.tired(); // nothing playing
            f.settle();
            assert!(f.player().calls.borrow().is_empty());
            assert!(f.events.borrow().is_empty());

            f.player().sing(rated("t", "1", 0));
            f.app.tired();
            f.settle();
            assert_eq!(*f.player().calls.borrow(), [Call::Next]);
            assert!(f.emitted(Event::Tired(Box::new(rated("t", "1", 0)))));
            f.wait(TIRED_UNDO_SECONDS - 1);
            assert!(f.server.methods().is_empty());
            f.wait(3);
            assert_eq!(f.slept(), ["t"]);
        });
    }

    #[test]
    fn undo_sends_nothing_and_the_song_stays_skipped() {
        launched("tired-undo", "1", true, None, |f| {
            f.player().sing(rated("t", "1", 0));
            f.forget();
            f.app.tired();
            f.app.undo_tired("other"); // not the waiting song
            f.app.undo_tired("t");
            f.wait(TIRED_UNDO_SECONDS + 2);
            assert!(f.server.methods().is_empty());
            assert_eq!(*f.player().calls.borrow(), [Call::Next]);
            f.context.block_on(f.app.send_tired());
            assert!(f.server.methods().is_empty());
        });
    }

    #[test]
    fn a_second_tired_sends_the_first_at_once_and_each_once() {
        launched("tired-twice", "1", true, None, |f| {
            f.player().sing(rated("a", "1", 0));
            f.forget();
            f.app.tired();
            f.player().sing(rated("b", "1", 0));
            f.app.tired();
            f.settle();
            assert_eq!(f.slept(), ["a"]);
            assert_eq!(*f.player().calls.borrow(), [Call::Next, Call::Next]);
            f.app.undo_tired("a"); // its toast, too late: changes nothing
            f.wait(TIRED_UNDO_SECONDS + 2);
            assert_eq!(f.slept(), ["a", "b"]);
        });
    }

    #[test]
    fn quitting_sends_the_waiting_song_first() {
        launched("tired-quit", "1", true, None, |f| {
            f.player().sing(rated("t", "1", 0));
            f.forget();
            f.app.tired();
            f.settle();
            assert!(f.server.methods().is_empty());
            f.context.block_on(f.app.send_tired());
            assert_eq!(f.slept(), ["t"]);
            f.wait(TIRED_UNDO_SECONDS + 2);
            assert_eq!(f.slept(), ["t"]);
        });
    }

    /// The tests of this module wait on no real clock: run on their own, they are done in well
    /// under a second, timers included.
    #[test]
    fn the_tests_wait_on_no_real_clock() {
        let start = std::time::Instant::now();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["app::tests::", "--skip", "the_tests_wait_on_no_real_clock"])
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        let took = start.elapsed();
        assert!(took < std::time::Duration::from_secs(1), "the tests took {took:?}");
    }

    // stations

    #[test]
    fn a_new_station_plays() {
        launched("create", "", true, None, |f| {
            f.server.result(
                "station.createStation",
                json!({ "stationToken": "4", "stationId": "4", "stationName": "New" }),
            );
            f.app.create_station("m".to_string());
            f.settle();
            assert_eq!(f.server.last().1["musicToken"], "m");
            assert_eq!(
                *f.player().calls.borrow(),
                [Call::SetStation(Some("4".to_string()), true), Call::Play]
            );
            assert_eq!(f.app.settings.get().last_station(), "4");
            assert!(f.emitted(Event::Stations));
        });
    }

    #[test]
    fn renaming_sends_the_new_name() {
        launched("rename", "1", true, None, |f| {
            f.forget();
            f.app.rename_station(station("2"), "Gamma".to_string());
            f.settle();
            let (method, sent) = f.server.last();
            assert_eq!(
                (method.as_str(), &sent["stationToken"], &sent["stationName"]),
                ("station.renameStation", &json!("2"), &json!("Gamma"))
            );
            assert!(f.emitted(Event::Stations));
        });
    }

    /// Gives the stations a Shuffle that draws from station 1, and fetches them again.
    fn with_shuffle(f: &Fixture) {
        f.server.result(
            "user.getStationList",
            json!({ "stations": [
                { "stationToken": "q", "stationId": "q", "isQuickMix": true, "quickMixStationIds": ["1"] },
                { "stationToken": "1", "stationId": "1", "stationName": "Beta" },
                { "stationToken": "2", "stationId": "2", "stationName": "Alpha" },
            ] }),
        );
        let pandora = f.app.pandora.clone();
        f.context
            .block_on(async move { pandora.fetch_stations().await.unwrap() });
        f.forget();
    }

    fn shuffle_choice(f: &Fixture) -> Vec<String> {
        quickmix_choice(&f.app.pandora.stations())
    }

    #[test]
    fn shuffle_sends_the_whole_choice() {
        launched("shuffle", "1", true, None, |f| {
            with_shuffle(f);
            f.app.shuffle_station(station("2"), true);
            f.settle();
            let (method, sent) = f.server.last();
            assert_eq!(
                (method.as_str(), &sent["quickMixStationIds"]),
                ("user.setQuickMix", &json!(["1", "2"]))
            );
            assert_eq!(shuffle_choice(f), ["1", "2"]);
            assert!(f.emitted(Event::Stations));

            f.forget();
            f.app.shuffle_station(station("1"), false);
            f.settle();
            assert_eq!(f.server.last().1["quickMixStationIds"], json!(["2"]));
            assert_eq!(shuffle_choice(f), ["2"]);
            assert!(f.emitted(Event::Stations));
        });
    }

    #[test]
    fn a_refused_shuffle_choice_is_reported_and_shown_as_it_was() {
        launched("shuffle-refused", "1", true, None, |f| {
            with_shuffle(f);
            f.server.fail("user.setQuickMix", 1006);
            f.app.shuffle_station(station("1"), false);
            f.settle();
            assert_eq!(f.server.methods(), ["user.setQuickMix"]);
            assert_eq!(f.toasts(), ["Station does not exist"]);
            assert_eq!(shuffle_choice(f), ["1"]);
            assert!(f.emitted(Event::Stations));
        });
    }

    #[test]
    fn deleting_the_playing_station_stops_it() {
        launched("delete-playing", "1", true, None, |f| {
            f.forget();
            f.app.delete_station(station("1"));
            f.settle();
            assert_eq!(f.server.last().1["stationToken"], "1");
            assert_eq!(*f.player().calls.borrow(), [Call::Stop]);
            assert_eq!(f.app.settings.get().last_station(), "");
            assert!(f.emitted(Event::Stations));
        });
    }

    #[test]
    fn deleting_another_station_leaves_the_playing_one_alone() {
        launched("delete-other", "1", true, None, |f| {
            f.forget();
            f.app.delete_station(station("2"));
            f.settle();
            assert_eq!(f.server.last().1["stationToken"], "2");
            assert!(f.player().calls.borrow().is_empty());
            assert_eq!(f.app.settings.get().last_station(), "1");
            assert!(f.emitted(Event::Stations));
        });
    }

    #[test]
    fn switches_to_a_station_by_id_or_name_and_saves_it_as_the_last() {
        for wanted in ["1", "Beta"] {
            launched("switch-station", "", true, None, |f| {
                assert_eq!(f.app.switch_station(wanted), Ok(()));
                assert_eq!(
                    *f.player().calls.borrow(),
                    [Call::SetStation(Some("1".to_string()), true), Call::Play],
                    "{wanted}"
                );
                assert_eq!(
                    f.player().station().map(|station| station.station_id),
                    Some("1".to_string())
                );
                assert_eq!(f.app.settings.get().last_station(), "1");
            });
        }
    }

    #[test]
    fn an_unknown_station_changes_nothing() {
        launched("switch-unknown", "", true, None, |f| {
            assert_eq!(f.app.switch_station("Blues"), Err("No station \"Blues\"".to_string()));
            assert!(f.player().calls.borrow().is_empty());
            assert_eq!(f.player().station(), None);
            assert_eq!(f.app.settings.get().last_station(), "");
        });
    }

    // failures

    #[test]
    fn a_failed_action_asks_to_sign_in_again_only_when_that_helps() {
        launched("action-sign-in", "1", true, None, |f| {
            f.server.fail("station.renameStation", INVALID_USERNAME);
            f.forget();
            f.app.rename_station(station("1"), "Gamma".to_string());
            f.settle();
            assert_eq!(*f.player().calls.borrow(), [Call::Pause]);
            assert_eq!(f.app.screen(), Screen::Login(Some("Invalid username".to_string())));
            assert!(f.toasts().is_empty());
        });
        launched("action-toast", "1", true, None, |f| {
            f.server.fail("station.renameStation", 1006);
            f.forget();
            f.app.rename_station(station("1"), "Gamma".to_string());
            f.settle();
            assert!(f.player().calls.borrow().is_empty());
            assert_eq!(f.app.screen(), Screen::Main);
            assert_eq!(f.toasts(), ["Station does not exist"]);
        });
    }

    #[test]
    fn stations_that_failed_to_load_are_retried() {
        let _turn = retry_timer_turn();
        let username = |values: &mut settings::Values| {
            values.add_account(USERNAME);
            values.set_last_station("1");
        };
        opened("load-failed", FakeKeyring::with_password(), username, |f| {
            f.server.fail("user.getStationList", 1);
            f.app.start();
            f.settle();
            assert_eq!(f.app.screen(), Screen::Main);
            assert_eq!(f.app.failure().as_deref(), Some("Pandora is in Maintenance Mode"));
            assert!(retry_pending(&f.app));
            assert!(f.player().calls.borrow().is_empty());

            f.forget();
            f.app.retry();
            f.settle();
            assert_eq!(f.app.failure(), None);
            assert!(!retry_pending(&f.app));
            assert_eq!(f.server.methods(), ["user.getStationList"]);
            assert_eq!(f.app.screen(), Screen::Main);
            assert_eq!(
                *f.player().calls.borrow(),
                [Call::SetStation(Some("1".to_string()), true), Call::Play]
            );
        });
    }

    #[test]
    fn a_player_failure_is_retried_with_play() {
        launched("player-failed", "1", true, None, |f| {
            f.player().tell(player::Event::Failed(
                "Stream failed".to_string(),
                Some(PLAYLIST_EXCEEDED),
            ));
            assert_eq!(f.app.screen(), Screen::Main);
            assert_eq!(f.app.failure().as_deref(), Some("Stream failed"));
            assert!(!retry_pending(&f.app)); // Pandora would block the account

            f.forget();
            f.app.retry();
            assert_eq!(*f.player().calls.borrow(), [Call::Play]);
            assert_eq!(f.app.failure(), None);
            assert!(f.emitted(Event::Screen));
        });
    }

    #[test]
    fn playing_or_signing_out_drops_the_pending_retry() {
        let _turn = retry_timer_turn();
        launched("retry-play", "1", true, None, |f| {
            f.player()
                .tell(player::Event::Failed("Stream failed".to_string(), None));
            assert!(retry_pending(&f.app));
            f.app.play(station("2"));
            assert!(!retry_pending(&f.app));
            assert_eq!(f.app.failure(), None);
        });
        launched("retry-sign-out", "1", true, None, |f| {
            f.player()
                .tell(player::Event::Failed("Stream failed".to_string(), None));
            f.app.sign_out();
            assert!(!retry_pending(&f.app));
            assert_eq!(f.app.failure(), None);
        });
    }

    #[test]
    fn a_player_failure_that_needs_a_sign_in_shows_the_form() {
        launched("player-sign-in", "1", true, None, |f| {
            f.player().tell(player::Event::Failed(
                "Invalid username".to_string(),
                Some(INVALID_USERNAME),
            ));
            assert_eq!(f.app.screen(), Screen::Login(Some("Invalid username".to_string())));
            assert_eq!(f.app.failure(), None);
        });
    }

    // history and volume

    #[test]
    fn each_new_song_goes_first_in_the_saved_history() {
        launched("history", "1", true, None, |f| {
            f.player().sing(rated("a", "1", 0));
            f.player().sing(rated("b", "1", 1));
            let tokens: Vec<_> = f.app.history().into_iter().map(|song| song.token).collect();
            assert_eq!(tokens, ["b", "a"]);
            assert_eq!(f.saved_ratings(), [("b".to_string(), 1), ("a".to_string(), 0)]);
            assert!(f.emitted(Event::Song));

            f.forget();
            f.player().tell(player::Event::State);
            assert_eq!(*f.events.borrow(), [Event::State]);
        });
    }

    #[test]
    fn a_song_heard_recently_is_skipped_unseen_a_few_times_in_a_row() {
        launched("skip-recent", "1", true, None, |f| {
            f.app.settings.update(|values| values.skip_recent = true);
            f.player().sing(rated("a", "1", 0));
            let tokens = |f: &Fixture| -> Vec<String> { f.app.history().into_iter().map(|song| song.token).collect() };
            let saved =
                |f: &Fixture| -> Vec<String> { f.saved_ratings().into_iter().map(|(token, _)| token).collect() };
            for skip in 1..=SKIPS_IN_A_ROW {
                f.forget();
                f.player().sing(by(&format!("b{skip}"), "s", "a"));
                assert_eq!(*f.player().calls.borrow(), [Call::Next], "{skip}");
                assert_eq!(tokens(f), ["a"]);
                assert_eq!(saved(f), ["a"]);
                assert!(f.events.borrow().is_empty());
            }
            // The limit is reached: this one plays, and the count starts again.
            f.forget();
            f.player().sing(by("c", "s", "a"));
            assert!(f.player().calls.borrow().is_empty());
            assert_eq!(tokens(f), ["c", "a"]);
            assert!(f.emitted(Event::Song));
            f.forget();
            f.player().sing(by("d", "S", "A"));
            assert_eq!(*f.player().calls.borrow(), [Call::Next]);
            assert_eq!(tokens(f), ["c", "a"]);
        });
    }

    #[test]
    fn the_song_resumed_on_launch_is_never_skipped() {
        let values = |values: &mut settings::Values| {
            values.add_account(USERNAME);
            values.set_last_station("1");
            values.quality = "high".to_string();
            values.skip_recent = true;
        };
        opened("skip-resume", FakeKeyring::with_password(), values, |f| {
            let resumed = saved("1");
            f.app.history.borrow_mut().push(resumed.song.clone());
            settings::save_now_playing(&f.app.now_playing_path, Some(&resumed)).unwrap();
            f.app.start();
            f.settle();
            assert_eq!(
                *f.player().calls.borrow(),
                [Call::Resume("1".to_string(), "s".to_string(), 42.0, true)]
            );
            assert!(f.emitted(Event::Song));
            // Only that song: the next one heard recently is skipped.
            f.forget();
            f.player().sing(song("t"));
            assert_eq!(*f.player().calls.borrow(), [Call::Next]);
        });
    }

    #[test]
    fn a_rating_removed_in_the_editor_is_forgotten_on_its_songs_only() {
        launched("feedback-deleted", "1", true, None, |f| {
            let other_title = Song {
                title: "Other".to_string(),
                ..rated("title", "1", 1)
            };
            let other_artist = Song {
                artist: "Other".to_string(),
                ..rated("artist", "1", 1)
            };
            for song in [other_title, other_artist, rated("station", "2", 1), rated("t", "1", 1)] {
                f.player().sing(song);
            }
            f.forget();
            let feedback = Entry {
                id: "f".to_string(),
                song: "S".to_string(),
                artist: "A".to_string(),
                music_token: String::new(),
                created: 0,
            };
            f.app.feedback_deleted(&station("1"), &feedback);
            assert_eq!(*f.player().calls.borrow(), [Call::SetRating("t".to_string(), 0)]);
            let ratings = |which: Vec<(String, i64)>| which.into_iter().map(|(_, rating)| rating).collect::<Vec<_>>();
            assert_eq!(ratings(f.saved_ratings()), [0, 1, 1, 1]);
            assert!(f.emitted(Event::Ratings));
        });
    }

    #[test]
    fn the_volume_is_the_players_and_is_kept() {
        launched("volume", "1", true, None, |f| {
            f.app.set_volume(0.5);
            assert_eq!(f.player().volume(), 0.5);
            assert_eq!(f.app.settings.get().volume, 0.5);
            assert!(f.emitted(Event::Volume));
            f.app.set_volume(-1.0);
            assert_eq!(f.app.settings.get().volume, 0.0);
        });
    }

    #[test]
    fn the_bar_seeks_in_the_song_or_goes_to_the_next() {
        launched("seek", "1", true, None, |f| {
            f.forget();
            f.app.seek(player::Seek::To(100.0));
            f.app.seek(player::Seek::Nothing);
            f.app.seek(player::Seek::Next);
            assert_eq!(*f.player().calls.borrow(), [Call::Seek(100.0), Call::Next]);
        });
    }

    // ads

    /// An ad by "Acme" that started just now, with the tracking token "x".
    fn advert(token: &str) -> Song {
        Song {
            title: crate::pandora::AD_TITLE.to_string(),
            artist: "Acme".to_string(),
            ad: Some(crate::pandora::Ad {
                tracking: vec!["x".to_string()],
            }),
            ..fresh(token)
        }
    }

    #[test]
    fn during_an_ad_nothing_rates_skips_seeks_bookmarks_or_plays_again() {
        launched("ad-actions", "1", true, None, |f| {
            f.player().sing(fresh("old"));
            f.player().sing(advert("ad"));
            f.settle();
            f.forget();
            f.app.like();
            f.app.dislike();
            f.app.tired();
            f.app.bookmark(advert("ad"), Bookmark::Song);
            f.app.bookmark(advert("ad"), Bookmark::Artist);
            f.app.play_again(Again::Current);
            f.app.play_again(Again::Previous);
            f.app.seek(player::Seek::To(5.0));
            f.app.seek(player::Seek::Next);
            f.app.next();
            f.wait(TIRED_UNDO_SECONDS);
            assert!(f.server.methods().is_empty());
            assert!(f.player().calls.borrow().is_empty());
            assert!(f.toasts().is_empty());
            assert!(f.events.borrow().iter().all(|event| *event == Event::Ratings));

            // At its end the next song plays, and then Next works again.
            f.player().tell(player::Event::Ended);
            f.player().sing(fresh("new"));
            f.app.next();
            assert_eq!(*f.player().calls.borrow(), [Call::Next, Call::Next]);
        });
    }

    #[test]
    fn an_ad_is_registered_never_skipped_and_kept_out_of_the_history() {
        for refused in [false, true] {
            launched("ad-start", "1", true, None, |f| {
                f.app.settings.update(|values| values.skip_recent = true);
                // A song with the same title and artist was heard just now.
                f.player().sing(Song {
                    ad: None,
                    ..advert("a")
                });
                f.forget();
                if refused {
                    f.server.fail("ad.registerAd", 0);
                }
                f.player().sing(advert("ad"));
                f.settle();
                let sent = f.server.last();
                assert_eq!(
                    (sent.0.as_str(), &sent.1["stationId"], &sent.1["adTrackingTokens"]),
                    ("ad.registerAd", &json!("1"), &json!(["x"]))
                );
                assert_eq!(f.server.methods().len(), 1);
                assert!(f.player().calls.borrow().is_empty());
                assert_eq!(*f.events.borrow(), [Event::Song]);
                assert_eq!(f.app.failure(), None);
                let tokens: Vec<_> = f.app.history().into_iter().map(|song| song.token).collect();
                assert_eq!(tokens, ["a"]);
                assert_eq!(f.saved_ratings(), [("a".to_string(), 0)]);

                // No ad is resumed on the next launch.
                f.app.save_now_playing(3.0);
                assert_eq!(settings::load_now_playing(&f.app.now_playing_path), None);
            });
        }
    }

    // play again

    /// A song with a stream in high quality that started just now.
    fn fresh(token: &str) -> Song {
        Song {
            high_url: "https://example.com/s".to_string(),
            play_date: system_clock() as f64,
            ..song(token)
        }
    }

    #[test]
    fn play_again_plays_the_current_or_previous_song_unskipped() {
        for (chosen, token, history) in [(Again::Current, "b", ["b", "a"]), (Again::Previous, "a", ["a", "b"])] {
            launched("play-again", "1", true, None, |f| {
                f.player().sing(fresh("a"));
                f.player().sing(fresh("b"));
                // Every song here has the same title and artist: each is heard recently.
                f.app.settings.update(|values| values.skip_recent = true);
                f.forget();
                f.app.play_again(chosen);
                assert_eq!(*f.player().calls.borrow(), [Call::PlaySong(token.to_string())]);
                let tokens: Vec<_> = f.app.history().into_iter().map(|song| song.token).collect();
                assert_eq!(tokens, history, "{chosen:?}");
                assert!(f.toasts().is_empty());
                // Only that song: the next one heard recently is skipped.
                f.forget();
                f.player().sing(fresh("c"));
                assert_eq!(*f.player().calls.borrow(), [Call::Next]);
            });
        }
    }

    #[test]
    fn play_again_on_a_song_whose_link_has_run_out_says_so_and_carries_on() {
        launched("play-again-expired", "1", true, None, |f| {
            f.player().sing(song("a"));
            f.player().sing(fresh("b"));
            f.forget();
            f.app.play_again(Again::Previous);
            assert!(f.player().calls.borrow().is_empty());
            assert_eq!(f.toasts(), ["This song can no longer be played."]);
            assert_eq!(f.app.previous().map(|song| song.token).as_deref(), Some("a"));
        });
    }

    #[test]
    fn play_again_with_no_song_does_nothing() {
        launched("play-again-nothing", "", true, None, |f| {
            f.forget();
            f.app.play_again(Again::Current);
            f.app.play_again(Again::Previous);
            assert!(f.player().calls.borrow().is_empty());
            assert!(f.events.borrow().is_empty());
        });
    }

    // after this song

    #[test]
    fn a_chosen_stop_or_quit_is_told_and_can_be_taken_back() {
        launched("after-choose", "1", true, None, |f| {
            f.player().sing(rated("t", "1", 0));
            f.forget();
            f.app.choose_after(After::Stop);
            assert_eq!(f.app.after(), Some(After::Stop));
            assert!(f.emitted(Event::After));
            f.app.choose_after(After::Quit);
            assert_eq!(f.app.after(), Some(After::Quit));
            f.app.choose_after(After::Quit);
            assert_eq!(f.app.after(), None);
            f.forget();
            f.player().sing(rated("u", "1", 0));
            assert!(!f.emitted(Event::After)); // nothing changed
        });
    }

    #[test]
    fn a_song_that_starts_without_the_last_ending_clears_the_choice() {
        // Next, tired, a dislike and a failed song bring another song; a station change, none.
        for next in [Some(rated("u", "1", 0)), None] {
            launched("after-skip", "1", true, None, |f| {
                f.player().sing(rated("t", "1", 0));
                f.app.choose_after(After::Stop);
                f.forget();
                f.player().song.replace(next.clone());
                f.player().tell(player::Event::Song);
                assert_eq!(f.app.after(), None);
                assert!(f.emitted(Event::After));
            });
        }
    }

    #[test]
    fn a_song_that_ends_plays_the_next_or_stops_or_quits_once() {
        for (after, call, quits) in [
            (None, Some(Call::Next), false),
            (Some(After::Stop), Some(Call::Pause), false),
            (Some(After::Quit), None, true),
        ] {
            launched("after-end", "1", true, None, |f| {
                f.player().sing(rated("t", "1", 0));
                if let Some(after) = after {
                    f.app.choose_after(after);
                }
                f.forget();
                f.player().tell(player::Event::Ended);
                assert_eq!(f.player().calls.borrow().first(), call.as_ref());
                assert_eq!(f.emitted(Event::Quit), quits);
                assert_eq!(f.app.after(), None);
                assert_eq!(f.emitted(Event::After), after.is_some());
            });
        }
    }
}
