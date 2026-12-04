"""Station playback: a song queue fed by Pandora, played through GStreamer."""

import time

import gi

gi.require_version("Gst", "1.0")
from gi.repository import GObject, Gst

Gst.init(None)

RETRIES_PER_SONG = 2
# Stop instead of asking Pandora for playlist after playlist when nothing
# plays; excessive station.getPlaylist calls get an account blocked.
MAX_FAILED_SONGS = 4


class Player(GObject.Object):
    __gsignals__ = {
        # A new song started (or None when playback stopped).
        "song-changed": (GObject.SignalFlags.RUN_FIRST, None, (object,)),
        # Playing/paused/loading changed.
        "state-changed": (GObject.SignalFlags.RUN_FIRST, None, ()),
        # Playback gave up: a message, and the PandoraError if there was
        # one.  play() tries again.
        "failed": (GObject.SignalFlags.RUN_FIRST, None, (str, object)),
    }

    def __init__(self, pandora, settings):
        super().__init__()
        self._pandora = pandora
        self._settings = settings
        self.station = None
        self.song = None
        self.playing = False  # what the user asked for, not the pipeline state
        self.loading = False  # waiting for Pandora or for the stream to start
        self._queue = []
        self._fetching = None  # token of the station a playlist is on its way for
        self._tries = 0
        self._failed_songs = 0
        self._resume_at = None  # nanoseconds to seek to after a retry
        self._volume = 1.0

        self._bin = Gst.ElementFactory.make("playbin", None)
        if self._bin is None:
            raise RuntimeError("GStreamer element 'playbin' is missing "
                               "(install gstreamer1.0-plugins-base)")
        # Audio only.
        self._bin.set_property("video-sink", Gst.ElementFactory.make("fakesink", None))
        bus = self._bin.get_bus()
        bus.add_signal_watch()
        bus.connect("message::eos", lambda *_: self.next())
        bus.connect("message::error", self._on_error)
        bus.connect("message::buffering", self._on_buffering)
        bus.connect("message::async-done", self._on_async_done)

    # -- control -----------------------------------------------------------

    def play_station(self, station, autoplay=True):
        """Switch stations.  None stops playback."""
        if station is not None and self.station is not None \
                and station.token == self.station.token:
            return
        self._halt()
        self.station = station
        self._fetching = None
        self._queue = []
        self._failed_songs = 0
        self.playing = station is not None and autoplay
        self.loading = False
        self._set_song(None)
        if self.playing:
            self.next()
        else:
            self.emit("state-changed")

    def play(self):
        if self.station is None or self.playing:
            return
        self.playing = True
        if self.song is None:
            self.next()
        else:
            self._bin.set_state(Gst.State.PLAYING)
            self.emit("state-changed")

    def pause(self):
        if not self.playing:
            return
        self.playing = False
        self._bin.set_state(Gst.State.PAUSED)
        self.emit("state-changed")

    def toggle(self):
        self.pause() if self.playing else self.play()

    def next(self):
        """Skip to the next song, fetching more from Pandora as needed."""
        if self.station is None:
            return
        self._halt()
        self.playing = True
        self.loading = True
        if not self._queue:
            self._set_song(None)
            self._fetch()
        else:
            self._tries = 0
            self._set_song(self._queue.pop(0))
            self._start()
        self.emit("state-changed")

    def clear_queue(self):
        """Drop queued songs, e.g. after a dislike: they are probably
        related to the disliked one."""
        self._queue = []

    def stop(self):
        self.play_station(None)

    # -- status ------------------------------------------------------------

    def position(self):
        """Seconds into the current song, or None."""
        ok, value = self._bin.query_position(Gst.Format.TIME)
        return value / Gst.SECOND if ok and self.song else None

    def duration(self):
        ok, value = self._bin.query_duration(Gst.Format.TIME)
        return value / Gst.SECOND if ok and value > 0 and self.song else None

    @property
    def volume(self):
        """0.0 to 1.0 on a perceptual (cubic) scale."""
        return self._volume

    @volume.setter
    def volume(self, value):
        self._volume = min(1.0, max(0.0, value))
        self._bin.set_property("volume", self._volume ** 3)

    # -- internals ---------------------------------------------------------

    def _halt(self):
        self._bin.set_state(Gst.State.NULL)
        self._resume_at = None

    def _set_song(self, song):
        self.song = song
        if song is not None:
            song.play_date = time.time()
        self.emit("song-changed", song)

    def _start(self):
        self._bin.set_state(Gst.State.NULL)
        self._bin.set_property("uri", self.song.url(self._settings["quality"]))
        self._bin.set_property("volume", self._volume ** 3)
        self._bin.set_state(Gst.State.PLAYING if self.playing else Gst.State.PAUSED)

    def _fetch(self):
        station = self.station
        if self._fetching == station.token:
            return
        self._fetching = station.token

        def current():
            """False once the user has moved on to another station; that
            station has its own request, so this reply is dropped."""
            if self.station is None or self.station.token != station.token:
                return False
            self._fetching = None
            return True

        def ok(songs):
            if not current():
                return
            self._queue += [s for s in songs if s.url(self._settings["quality"])]
            if self.song is None and self.playing:
                if self._queue:
                    self.next()
                else:
                    self._give_up("Pandora returned no playable songs.")

        def error(err):
            if current() and self.song is None:
                self._give_up(str(err), err)

        self._pandora.fetch_playlist(station, ok, error)

    def _give_up(self, message, error=None):
        self._halt()
        self.playing = False
        self.loading = False
        self.emit("state-changed")
        self.emit("failed", message, error)

    def _on_async_done(self, _bus, _message):
        # The stream is prerolled: it works.
        if self._resume_at:
            position, self._resume_at = self._resume_at, None
            self._bin.seek_simple(Gst.Format.TIME,
                                  Gst.SeekFlags.FLUSH | Gst.SeekFlags.KEY_UNIT, position)
            return
        self._failed_songs = 0
        if len(self._queue) < 2:
            self._fetch()  # top up, now that we know streams play
        if self.loading:
            self.loading = False
            self.emit("state-changed")

    def _on_buffering(self, _bus, message):
        if self.playing and self.song is not None:
            done = message.parse_buffering() >= 100
            self._bin.set_state(Gst.State.PLAYING if done else Gst.State.PAUSED)

    def _on_error(self, _bus, message):
        error, _debug = message.parse_error()
        if self.song is None:
            return
        # Retry the same song first, keeping our place in it.  A stream
        # that died while paused for a long time recovers this way.
        if self._tries < RETRIES_PER_SONG:
            self._tries += 1
            ok, position = self._bin.query_position(Gst.Format.TIME)
            resume = self._resume_at or (position if ok and position > 0 else None)
            self._start()
            self._resume_at = resume
            return
        # Still failing: move on.  Stream URLs expire, so after a long
        # pause the rest of the queue may fail the same way before a fresh
        # playlist works; MAX_FAILED_SONGS allows for that.
        self._failed_songs += 1
        if self._failed_songs >= MAX_FAILED_SONGS:
            self._failed_songs = 0
            self._set_song(None)
            self._give_up(f"Could not play audio: {error.message}")
        else:
            self.next()

