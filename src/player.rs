//! Station playback: a song queue fed by Pandora, played through GStreamer.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use gst::prelude::*;
use gtk::glib;

use crate::net::Http;
use crate::pandora::{Pandora, Song, Station, system_clock};
use crate::settings::Settings;

const RETRIES_PER_SONG: u32 = 2;
/// Stop instead of asking Pandora for playlist after playlist when nothing plays; excessive
/// station.getPlaylist calls get an account blocked.
const MAX_FAILED_SONGS: u32 = 4;

/// What to do when a stream fails.
#[derive(Debug, PartialEq)]
enum Recovery {
    /// The same song again, from where it was.
    Retry,
    /// The next song.
    Skip,
    /// Tell the user.
    GiveUp,
}

/// `tries` of this song so far, and `failed_songs` in a row before this one.
fn recovery(tries: u32, failed_songs: u32) -> Recovery {
    if tries < RETRIES_PER_SONG {
        Recovery::Retry
    } else if failed_songs + 1 < MAX_FAILED_SONGS {
        Recovery::Skip
    } else {
        Recovery::GiveUp
    }
}

/// What a click or drag on the progress bar does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Seek {
    /// Go to this many seconds into the song.
    To(f64),
    /// Go on to the next song.
    Next,
    /// Nothing: the song's length is not known yet.
    Nothing,
}

/// Where `fraction` of the bar is in a song of `duration` seconds. Left of the bar is the start; the
/// end, or past it, is the next song.
pub fn seek_target(fraction: f64, duration: Option<f64>) -> Seek {
    match duration {
        None => Seek::Nothing,
        Some(_) if fraction >= 1.0 => Seek::Next,
        Some(duration) => Seek::To(fraction.max(0.0) * duration),
    }
}

pub enum Event {
    /// A new song started, or playback stopped.
    Song,
    /// Playing/paused/loading changed.
    State,
    /// The song played to its end. Nothing follows until the app calls `next` or `pause`; after
    /// `pause`, `play` goes on with the next song.
    Ended,
    /// Playback gave up: a message, and Pandora's error code if there was one. `play()` tries
    /// again.
    Failed(String, Option<i64>),
}

/// What the application asks of a player. [`Player`] plays through GStreamer; tests use a stand-in.
pub trait Playback {
    /// Who hears what happens; one listener, the application.
    fn listen(&self, listener: impl Fn(Event) + 'static);
    /// Switch stations, and start playing if `play`. `None` stops playback.
    fn set_station(self: &Rc<Self>, station: Option<Station>, play: bool);
    /// Switch to `station` with `song` at `position` seconds, playing if `play`, else paused there.
    fn resume(self: &Rc<Self>, station: Station, song: Song, position: f64, play: bool);
    fn play(self: &Rc<Self>);
    fn pause(&self);
    /// Skip to the next song, fetching more from Pandora as needed.
    fn next(self: &Rc<Self>);
    /// Play `song` now from its start; the queued songs stay and follow it.
    fn play_song(self: &Rc<Self>, song: Song);
    /// Go to `position` seconds into the current song.
    fn seek(&self, position: f64);
    /// Drop queued songs, e.g. after a dislike: they are probably related to the disliked one.
    fn clear_queue(&self);
    fn stop(self: &Rc<Self>);
    fn station(&self) -> Option<Station>;
    fn song(&self) -> Option<Song>;
    /// Records a rating on the current song, if `token` is its.
    fn set_rating(&self, token: &str, rating: i64);
    /// 0.0 to 1.0 on a perceptual (cubic) scale.
    fn volume(&self) -> f64;
    fn set_volume(&self, volume: f64);
}

#[derive(Default)]
struct State {
    station: Option<Station>,
    song: Option<Song>,
    /// What the user asked for, not the pipeline state.
    playing: bool,
    /// Waiting for Pandora or for the stream to start.
    loading: bool,
    queue: VecDeque<Song>,
    /// Token of the station a playlist is on its way for.
    fetching: Option<String>,
    tries: u32,
    failed_songs: u32,
    /// The song played to its end.
    ended: bool,
    /// Where to seek to after a retry.
    resume_at: Option<gst::ClockTime>,
    volume: f64,
}

pub struct Player {
    pandora: Rc<Pandora<Http>>,
    settings: Rc<Settings>,
    bin: gst::Element,
    state: RefCell<State>,
    listener: RefCell<Option<Rc<dyn Fn(Event)>>>,
    watch: RefCell<Option<gst::bus::BusWatchGuard>>,
    /// The proxy for the audio, read by the source-setup handler on a GStreamer thread.
    audio_proxy: Arc<Mutex<Option<String>>>,
}

impl Player {
    pub fn new(pandora: Rc<Pandora<Http>>, settings: Rc<Settings>) -> Result<Rc<Player>, String> {
        let missing = |_| "GStreamer element 'playbin' is missing (install gstreamer1.0-plugins-base)".to_string();
        gst::init().map_err(|error| error.to_string())?;
        let bin = gst::ElementFactory::make("playbin").build().map_err(missing)?;
        // Audio only.
        bin.set_property(
            "video-sink",
            gst::ElementFactory::make("fakesink").build().map_err(missing)?,
        );
        // With no proxy of its own the source uses the system one, as before.
        let audio_proxy = Arc::new(Mutex::new(None::<String>));
        let proxy = audio_proxy.clone();
        bin.connect("source-setup", false, move |args| {
            let source = args[1].get::<gst::Element>().ok()?;
            let proxy = proxy.lock().ok()?.clone()?;
            if source.has_property("proxy") {
                source.set_property("proxy", proxy);
            }
            None
        });
        let state = RefCell::new(State {
            volume: 1.0,
            ..Default::default()
        });
        let player = Rc::new(Player {
            pandora,
            settings,
            bin,
            state,
            listener: RefCell::default(),
            watch: RefCell::default(),
            audio_proxy,
        });

        let weak = Rc::downgrade(&player);
        let bus = player.bin.bus().expect("a pipeline has a bus");
        let watch = bus.add_watch_local(move |_, message| {
            if let Some(player) = weak.upgrade() {
                match message.view() {
                    gst::MessageView::Eos(_) => player.on_end(),
                    gst::MessageView::Error(error) => player.on_error(error.error().message()),
                    gst::MessageView::Buffering(buffering) => player.on_buffering(buffering.percent()),
                    gst::MessageView::AsyncDone(_) => player.on_async_done(),
                    _ => {}
                }
            }
            glib::ControlFlow::Continue
        });
        player.watch.replace(Some(watch.map_err(|error| error.to_string())?));
        Ok(player)
    }

    fn emit(&self, event: Event) {
        let listener = self.listener.borrow().clone();
        if let Some(listener) = listener {
            listener(event);
        }
    }

    // -- control --------------------------------------------------------------------------------

    pub fn toggle(self: &Rc<Self>) {
        if self.playing() { self.pause() } else { self.play() }
    }

    // -- status ---------------------------------------------------------------------------------

    pub fn playing(&self) -> bool {
        self.state.borrow().playing
    }

    pub fn loading(&self) -> bool {
        self.state.borrow().loading
    }

    /// Seconds into the current song.
    pub fn position(&self) -> Option<f64> {
        let position = self.bin.query_position::<gst::ClockTime>()?;
        self.song().map(|_| position.nseconds() as f64 / 1e9)
    }

    pub fn duration(&self) -> Option<f64> {
        let duration = self
            .bin
            .query_duration::<gst::ClockTime>()
            .filter(|duration| duration.nseconds() > 0)?;
        self.song().map(|_| duration.nseconds() as f64 / 1e9)
    }

    // -- internals ------------------------------------------------------------------------------

    fn halt(&self) {
        let _ = self.bin.set_state(gst::State::Null);
        self.state.borrow_mut().resume_at = None;
    }

    fn set_song(&self, mut song: Option<Song>) {
        if let Some(song) = &mut song {
            song.play_date = system_clock() as f64;
        }
        self.state.borrow_mut().song = song;
        self.emit(Event::Song);
    }

    fn start(&self) {
        let Some(song) = self.song() else { return };
        let _ = self.bin.set_state(gst::State::Null);
        let settings = self.settings.get();
        if let Ok(mut proxy) = self.audio_proxy.lock() {
            *proxy = settings.audio_proxy();
        }
        self.state.borrow_mut().ended = false;
        self.bin.set_property("uri", song.url(&settings.quality));
        self.bin.set_property("volume", self.volume().powi(3));
        let _ = self.bin.set_state(if self.playing() {
            gst::State::Playing
        } else {
            gst::State::Paused
        });
    }

    fn fetch(self: &Rc<Self>) {
        let Some(station) = self.station() else { return };
        if self.state.borrow().fetching.as_ref() == Some(&station.token) {
            return;
        }
        self.state.borrow_mut().fetching = Some(station.token.clone());
        let player = self.clone();
        glib::spawn_future_local(async move {
            let fetched = player.pandora.fetch_playlist(&station.token).await;
            // Once the user has moved on to another station, that station has its own request, so
            // this reply is dropped.
            if player.station().is_none_or(|current| current.token != station.token) {
                return;
            }
            player.state.borrow_mut().fetching = None;
            let waiting = player.song().is_none();
            match fetched {
                Ok(songs) => {
                    let quality = player.settings.get().quality;
                    let playable = songs.into_iter().filter(|song| !song.url(&quality).is_empty());
                    player.state.borrow_mut().queue.extend(playable);
                    if waiting && player.playing() {
                        if player.state.borrow().queue.is_empty() {
                            player.give_up("Pandora returned no playable songs.".to_string(), None);
                        } else {
                            player.next();
                        }
                    }
                }
                Err(error) if waiting => player.give_up(error.to_string(), error.code),
                Err(_) => {}
            }
        });
    }

    fn give_up(&self, message: String, code: Option<i64>) {
        self.halt();
        {
            let mut state = self.state.borrow_mut();
            state.playing = false;
            state.loading = false;
        }
        self.emit(Event::State);
        self.emit(Event::Failed(message, code));
    }

    /// The stream is prerolled: it works.
    fn on_async_done(self: &Rc<Self>) {
        let resume_at = self.state.borrow_mut().resume_at.take();
        if let Some(position) = resume_at {
            let _ = self
                .bin
                .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT, position);
            return;
        }
        let top_up = {
            let mut state = self.state.borrow_mut();
            state.failed_songs = 0;
            state.queue.len() < 2
        };
        if top_up {
            self.fetch(); // now that we know streams play
        }
        if self.loading() {
            self.state.borrow_mut().loading = false;
            self.emit(Event::State);
        }
    }

    fn on_end(&self) {
        self.state.borrow_mut().ended = true;
        self.emit(Event::Ended);
    }

    fn on_buffering(&self, percent: i32) {
        if self.playing() && self.song().is_some() {
            let _ = self.bin.set_state(if percent >= 100 {
                gst::State::Playing
            } else {
                gst::State::Paused
            });
        }
    }

    fn on_error(self: &Rc<Self>, message: &str) {
        if self.song().is_none() {
            return;
        }
        // Retry the same song first, keeping our place in it. A stream that died while paused for
        // a long time recovers this way.
        let (tries, failed_songs) = (self.state.borrow().tries, self.state.borrow().failed_songs);
        let recovery = recovery(tries, failed_songs);
        if recovery == Recovery::Retry {
            let position = self
                .bin
                .query_position::<gst::ClockTime>()
                .filter(|position| position.nseconds() > 0);
            let resume = self.state.borrow().resume_at.or(position);
            self.state.borrow_mut().tries += 1;
            self.start();
            self.state.borrow_mut().resume_at = resume;
            return;
        }
        // Still failing: move on. Stream URLs expire, so after a long pause the rest of the queue
        // may fail the same way before a fresh playlist works; MAX_FAILED_SONGS allows for that.
        if recovery == Recovery::GiveUp {
            self.state.borrow_mut().failed_songs = 0;
            self.set_song(None);
            self.give_up(format!("Could not play audio: {message}"), None);
        } else {
            self.state.borrow_mut().failed_songs += 1;
            if self.playing() {
                self.next();
            } else {
                // Paused (a saved song with Play on launch off): wait for Play to fetch another.
                self.halt();
                self.state.borrow_mut().loading = false;
                self.set_song(None);
                self.emit(Event::State);
            }
        }
    }
}

impl Playback for Player {
    fn listen(&self, listener: impl Fn(Event) + 'static) {
        self.listener.replace(Some(Rc::new(listener)));
    }

    fn set_station(self: &Rc<Self>, station: Option<Station>, play: bool) {
        if let (Some(new), Some(old)) = (&station, self.station())
            && new.token == old.token
        {
            return;
        }
        self.halt();
        let playing = play && station.is_some();
        {
            let mut state = self.state.borrow_mut();
            state.station = station;
            state.fetching = None;
            state.queue.clear();
            state.failed_songs = 0;
            state.playing = playing;
            state.loading = false;
        }
        self.set_song(None);
        if playing { self.next() } else { self.emit(Event::State) }
    }

    fn resume(self: &Rc<Self>, station: Station, song: Song, position: f64, play: bool) {
        self.halt();
        {
            let mut state = self.state.borrow_mut();
            state.station = Some(station);
            state.fetching = None;
            state.queue.clear();
            state.failed_songs = 0;
            state.tries = 0;
            state.playing = play;
            state.loading = true;
        }
        self.set_song(Some(song));
        self.start();
        // Seeks once the stream is ready; a failure goes through on_error like any song's.
        self.state.borrow_mut().resume_at = Some(gst::ClockTime::from_nseconds((position * 1e9) as u64));
        self.emit(Event::State);
    }

    fn play(self: &Rc<Self>) {
        if self.station().is_none() || self.playing() {
            return;
        }
        self.state.borrow_mut().playing = true;
        if self.song().is_none() || self.state.borrow().ended {
            self.next();
        } else {
            let _ = self.bin.set_state(gst::State::Playing);
            self.emit(Event::State);
        }
    }

    fn pause(&self) {
        if !self.playing() {
            return;
        }
        self.state.borrow_mut().playing = false;
        let _ = self.bin.set_state(gst::State::Paused);
        self.emit(Event::State);
    }

    fn next(self: &Rc<Self>) {
        if self.station().is_none() {
            return;
        }
        let next = self.state.borrow_mut().queue.pop_front();
        if let Some(song) = next {
            return self.play_song(song);
        }
        self.halt();
        {
            let mut state = self.state.borrow_mut();
            state.playing = true;
            state.loading = true;
        }
        self.set_song(None);
        self.fetch();
        self.emit(Event::State);
    }

    fn play_song(self: &Rc<Self>, song: Song) {
        self.halt();
        {
            let mut state = self.state.borrow_mut();
            state.playing = true;
            state.loading = true;
            state.tries = 0;
        }
        self.set_song(Some(song));
        self.start();
        self.emit(Event::State);
    }

    fn seek(&self, position: f64) {
        let position = gst::ClockTime::from_nseconds((position * 1e9) as u64);
        let _ = self
            .bin
            .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT, position);
    }

    fn clear_queue(&self) {
        self.state.borrow_mut().queue.clear();
    }

    fn stop(self: &Rc<Self>) {
        self.set_station(None, false);
    }

    fn station(&self) -> Option<Station> {
        self.state.borrow().station.clone()
    }

    fn song(&self) -> Option<Song> {
        self.state.borrow().song.clone()
    }

    fn set_rating(&self, token: &str, rating: i64) {
        if let Some(song) = self.state.borrow_mut().song.as_mut().filter(|song| song.token == token) {
            song.rating = rating;
        }
    }

    fn volume(&self) -> f64 {
        self.state.borrow().volume
    }

    fn set_volume(&self, volume: f64) {
        let volume = volume.clamp(0.0, 1.0);
        self.state.borrow_mut().volume = volume;
        self.bin.set_property("volume", volume.powi(3));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failing_song_is_tried_again_before_it_is_skipped() {
        for tries in 0..RETRIES_PER_SONG {
            assert_eq!(recovery(tries, 0), Recovery::Retry);
        }
        assert_eq!(recovery(RETRIES_PER_SONG, 0), Recovery::Skip);
    }

    #[test]
    fn gives_up_when_too_many_songs_in_a_row_fail() {
        assert_eq!(recovery(RETRIES_PER_SONG, MAX_FAILED_SONGS - 2), Recovery::Skip);
        assert_eq!(recovery(RETRIES_PER_SONG, MAX_FAILED_SONGS - 1), Recovery::GiveUp);
        // Even then, a song gets its tries first.
        assert_eq!(recovery(0, MAX_FAILED_SONGS - 1), Recovery::Retry);
    }

    #[test]
    fn a_place_on_the_bar_is_a_place_in_the_song() {
        assert_eq!(seek_target(0.0, Some(200.0)), Seek::To(0.0));
        assert_eq!(seek_target(0.5, Some(200.0)), Seek::To(100.0));
        assert_eq!(seek_target(-0.2, Some(200.0)), Seek::To(0.0));
    }

    #[test]
    fn the_end_of_the_bar_or_past_it_is_the_next_song() {
        assert_eq!(seek_target(1.0, Some(200.0)), Seek::Next);
        assert_eq!(seek_target(1.3, Some(200.0)), Seek::Next);
    }

    #[test]
    fn the_bar_does_nothing_before_the_length_is_known() {
        assert_eq!(seek_target(0.5, None), Seek::Nothing);
        assert_eq!(seek_target(1.0, None), Seek::Nothing);
    }
}
