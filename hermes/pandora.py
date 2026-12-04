"""Client for Pandora's JSON API, version 5.

Protocol notes: https://6xq.net/pandora-apidoc/json/

This module has no GTK dependency.  Networking is injected as a `transport`
callable so the client is asynchronous in the app and synchronous in tests:

    transport(url: str, body: bytes, done: Callable[[bytes | None, str | None], None])

`done` receives the response body, or None and a human-readable error.
"""

from __future__ import annotations

import json
import time
from dataclasses import asdict, dataclass, field
from typing import Callable
from urllib.parse import quote

try:  # cryptography >= 43
    from cryptography.hazmat.decrepit.ciphers.algorithms import Blowfish
except ImportError:  # pragma: no cover - older cryptography
    from cryptography.hazmat.primitives.ciphers.algorithms import Blowfish
from cryptography.hazmat.primitives.ciphers import Cipher, modes

API_PATH = "/services/json/"
API_VERSION = "5"
AUDIO_FORMATS = "HTTP_32_AACPLUS_ADTS,HTTP_64_AACPLUS_ADTS,HTTP_128_MP3"

INVALID_SYNC_TIME = 13
INVALID_AUTH_TOKEN = 1001
INVALID_PARTNER_LOGIN = 1002
INVALID_USERNAME = 1011
INVALID_PASSWORD = 1012
NO_SEEDS_LEFT = 1032
PLAYLIST_EXCEEDED = 1039

LOGIN_ERRORS = (INVALID_PARTNER_LOGIN, INVALID_USERNAME, INVALID_PASSWORD)

ERRORS = {
    0: "Internal Pandora error",
    1: "Pandora is in Maintenance Mode",
    2: "URL is missing method parameter",
    3: "URL is missing auth token",
    4: "URL is missing partner ID",
    5: "URL is missing user ID",
    6: "A secure protocol is required for this request",
    7: "A certificate is required for the request",
    8: "Parameter type mismatch",
    9: "Parameter is missing",
    10: "Parameter value is invalid",
    11: "API version is not supported",
    12: "Pandora is not available in this country",
    13: "Bad sync time",
    14: "Unknown method name",
    15: "Wrong protocol used",
    1000: "Read only mode",
    1001: "Invalid authentication token",
    1002: "Wrong user credentials",
    1003: "Listener not authorized",
    1004: "User not authorized",
    1005: "Station limit reached",
    1006: "Station does not exist",
    1007: "Complimentary period already in use",
    1008: "Call not allowed",
    1009: "Device not found",
    1010: "Partner not authorized",
    1011: "Invalid username",
    1012: "Invalid password",
    1013: "Username already exists",
    1014: "Device already associated to account",
    1015: "Upgrade, device model is invalid",
    1018: "Explicit PIN incorrect",
    1020: "Explicit PIN malformed",
    1023: "Device model invalid",
    1024: "ZIP code invalid",
    1025: "Birth year invalid",
    1026: "Birth year too young",
    1027: "Invalid country code",
    1028: "Invalid gender",
    1032: "Cannot remove all seeds",
    1034: "Device disabled",
    1035: "Daily trial limit reached",
    1036: "Invalid sponsor",
    1037: "User already used trial",
    1039: "Too many playlist requests; try again later",
}


@dataclass(frozen=True)
class Device:
    username: str
    password: str
    model: str
    encrypt_key: str
    decrypt_key: str
    host: str


# Partner credentials are public constants shared by all unofficial clients.
ANDROID = Device(
    "android", "AC7IBG09A3DTSYM4R41UJWL07VLN8JI7", "android-generic",
    "6#26FRL$ZWD", "R=U!LH$O2B#", "tuner.pandora.com",
)
# Used for subscribers; gives access to higher quality audio.
DESKTOP = Device(
    "pandora one", "TVCKIBGS9AO9TSYLNNFUML0743LH82D", "D01",
    "2%3WCL*JU$MP]4", "U#IO$RZPAB%VX2", "internal-tuner.pandora.com",
)


def _blowfish(key: str):
    return Cipher(Blowfish(key.encode()), modes.ECB())


def encrypt(data: bytes, key: str) -> bytes:
    """Blowfish/ECB, zero padded, hex encoded."""
    data += b"\0" * (-len(data) % 8)
    enc = _blowfish(key).encryptor()
    return (enc.update(data) + enc.finalize()).hex().encode()


def decrypt(hex_string: str, key: str) -> bytes:
    dec = _blowfish(key).decryptor()
    return dec.update(bytes.fromhex(hex_string)) + dec.finalize()


class PandoraError(Exception):
    """A failed request.  `code` is Pandora's error code, or None for
    network and protocol failures."""

    def __init__(self, message: str, code: int | None = None):
        super().__init__(ERRORS.get(code, message) if code is not None else message)
        self.code = code


@dataclass
class Song:
    token: str = ""
    title: str = ""
    artist: str = ""
    album: str = ""
    art: str = ""
    station_id: str = ""
    rating: int = 0  # 1 liked, -1 disliked, 0 unrated
    title_url: str = ""
    artist_url: str = ""
    album_url: str = ""
    low_url: str = ""
    med_url: str = ""
    high_url: str = ""
    play_date: float = 0.0  # Unix time; 0 if never played

    def to_dict(self) -> dict:
        return asdict(self)

    @classmethod
    def from_dict(cls, d: dict) -> "Song":
        known = cls.__dataclass_fields__
        return cls(**{k: v for k, v in d.items() if k in known})

    @classmethod
    def from_api(cls, s: dict) -> "Song":
        song = cls(
            token=s.get("trackToken") or "",
            title=s.get("songName") or "",
            artist=s.get("artistName") or "",
            album=s.get("albumName") or "",
            art=s.get("albumArtUrl") or "",
            station_id=s.get("stationId") or "",
            rating=int(s.get("songRating") or 0),
            title_url=s.get("songDetailUrl") or "",
            artist_url=s.get("artistDetailUrl") or "",
            album_url=s.get("albumDetailUrl") or "",
        )
        # additionalAudioUrl is ordered as requested in AUDIO_FORMATS.  A
        # single format comes back as a bare string rather than a list.
        extra = s.get("additionalAudioUrl") or []
        if isinstance(extra, str):
            extra = [extra]
        low, med, high = (list(extra) + ["", "", ""])[:3]
        # audioUrlMap may offer better streams than the fixed formats above
        # (e.g. 192 kbps MP3 for subscribers).
        url_map = s.get("audioUrlMap")
        if isinstance(url_map, dict):
            def better(current, key, floor):
                q = url_map.get(key)
                if not isinstance(q, dict) or not q.get("audioUrl"):
                    return current
                try:
                    bitrate = int(q.get("bitrate") or 0)
                except ValueError:
                    bitrate = 0
                return q["audioUrl"] if not current or bitrate > floor else current
            high = better(high, "highQuality", 128)
            med = better(med, "mediumQuality", 64)
            low = better(low, "lowQuality", 32)
        song.low_url = low
        song.med_url = med or low
        song.high_url = high or song.med_url
        return song

    def url(self, quality: str) -> str:
        """Stream URL for "high", "medium" or "low", falling back to any
        quality that exists."""
        order = {
            "high": (self.high_url, self.med_url, self.low_url),
            "low": (self.low_url, self.med_url, self.high_url),
        }.get(quality, (self.med_url, self.high_url, self.low_url))
        return next((u for u in order if u), "")


@dataclass
class Station:
    token: str
    station_id: str
    name: str
    created: int = 0  # milliseconds since the epoch
    shared: bool = False
    allow_rename: bool = False
    is_quickmix: bool = False

    @classmethod
    def from_api(cls, s: dict) -> "Station":
        quickmix = bool(s.get("isQuickMix"))
        return cls(
            token=s["stationToken"],
            station_id=s.get("stationId") or s["stationToken"],
            name="Shuffle" if quickmix else s.get("stationName") or "",
            created=int((s.get("dateCreated") or {}).get("time") or 0),
            shared=bool(s.get("isShared")),
            allow_rename=bool(s.get("allowRename")),
            is_quickmix=quickmix,
        )


SORT_ORDERS = ("date-asc", "date-desc", "name-asc", "name-desc")


def sort_stations(stations: list[Station], order: str) -> list[Station]:
    """Sorted copy; Shuffle (QuickMix) always stays on top."""
    by_name = order.startswith("name")
    key = (lambda s: s.name.casefold()) if by_name else (lambda s: s.created)
    quickmix = [s for s in stations if s.is_quickmix]
    rest = [s for s in stations if not s.is_quickmix]
    return quickmix + sorted(rest, key=key, reverse=order.endswith("desc"))


@dataclass
class _Request:
    method: str
    params: dict
    on_ok: Callable[[dict], None]
    on_error: Callable[[PandoraError], None]
    encrypted: bool = True
    user_auth: bool = True  # needs a logged-in user; re-login if expired
    reauthenticated: bool = field(default=False, compare=False)


class Pandora:
    """Asynchronous Pandora client.

    Every public call takes `on_ok` and an optional `on_error`.  Without
    `on_error`, failures go to `self.on_error(error, retry)`, where `retry`
    re-sends the failed request.

    An expired session (error 13 or 1001) is renewed transparently, once
    per request, using `credentials()`.
    """

    def __init__(self, transport, credentials=lambda: None, clock=time.time):
        self._transport = transport
        self._credentials = credentials  # () -> (username, password) | None
        self._clock = clock
        self.on_error: Callable[[PandoraError, Callable[[], None]], None] = (
            lambda error, retry: None)
        self.stations: list[Station] = []
        self._reset()

    def _reset(self):
        self.device = ANDROID
        self.is_subscriber = False
        self._partner_id = None
        self._partner_token = None
        self._user_id = None
        self._user_token = None
        self._sync_time = 0
        self._start_time = 0

    # -- authentication ----------------------------------------------------

    @property
    def authenticated(self) -> bool:
        return self._user_token is not None

    def logout(self):
        self._reset()
        self.stations = []

    def login(self, username, password, on_ok, on_error=None):
        """Partner login, then user login.  Subscribers are logged in a
        second time through the desktop partner, as Pandora requires."""
        self._reset()
        self._login(username, password, on_ok, on_error or self._report_login)

    def _report_login(self, error):
        self.on_error(error, lambda: None)

    def _login(self, username, password, on_ok, on_error):
        malformed = PandoraError("Unreadable login response from Pandora")

        def partner_ok(result):
            try:
                self._partner_id = result["partnerId"]
                self._partner_token = result["partnerAuthToken"]
                # Decrypted sync time: 4 bytes of garbage, then ASCII digits.
                plain = decrypt(result["syncTime"], self.device.decrypt_key)
                self._sync_time = int(bytes(b for b in plain[4:] if 48 <= b <= 57))
            except (KeyError, ValueError):
                on_error(malformed)
                return
            self._send(_Request("auth.userLogin", {
                "loginType": "user",
                "username": username,
                "password": password,
                "partnerAuthToken": self._partner_token,
                "returnIsSubscriber": True,
                "syncTime": self._sync(),
            }, user_ok, on_error, user_auth=False))

        def user_ok(result):
            subscriber = bool(result.get("isSubscriber"))
            if subscriber and self.device is not DESKTOP:
                self._reset()
                self.device = DESKTOP
                self._login(username, password, on_ok, on_error)
                return
            if "userId" not in result or "userAuthToken" not in result:
                on_error(malformed)
                return
            self.is_subscriber = subscriber
            self._user_id = result["userId"]
            self._user_token = result["userAuthToken"]
            on_ok()

        self._start_time = int(self._clock())
        self._send(_Request("auth.partnerLogin", {
            "username": self.device.username,
            "password": self.device.password,
            "deviceModel": self.device.model,
            "version": API_VERSION,
            "includeUrls": True,
        }, partner_ok, on_error, encrypted=False, user_auth=False))

    # -- stations ----------------------------------------------------------

    def fetch_stations(self, on_ok, on_error=None):
        def ok(result):
            self.stations = [Station.from_api(s) for s in result.get("stations", [])]
            on_ok(self.stations)
        self._call("user.getStationList", {}, ok, on_error)

    def station_for_id(self, station_id) -> Station | None:
        return next((s for s in self.stations if s.station_id == station_id), None)

    def create_station(self, music_token, on_ok, on_error=None):
        """Create a station from a search result or genre station token."""
        def ok(result):
            station = Station.from_api(result)
            # Pandora returns the existing station if one already matches.
            existing = self.station_for_id(station.station_id)
            if existing is None:
                self.stations.append(station)
            on_ok(existing or station)
        self._call("station.createStation", {"musicToken": music_token}, ok, on_error)

    def remove_station(self, station, on_ok, on_error=None):
        def ok(_result):
            self.stations = [s for s in self.stations if s.token != station.token]
            on_ok()
        self._call("station.deleteStation", {"stationToken": station.token}, ok, on_error)

    def rename_station(self, station, name, on_ok, on_error=None):
        def ok(_result):
            station.name = name
            on_ok()
        self._call("station.renameStation",
                   {"stationToken": station.token, "stationName": name}, ok, on_error)

    def fetch_playlist(self, station, on_ok, on_error=None):
        """Fetch the next few songs of a station (ads are skipped)."""
        def ok(result):
            on_ok([Song.from_api(s) for s in result.get("items", [])
                   if "adToken" not in s and s.get("trackToken")])
        self._call("station.getPlaylist", {
            "stationToken": station.token,
            "additionalAudioUrl": AUDIO_FORMATS,
        }, ok, on_error)

    def fetch_genre_stations(self, on_ok, on_error=None):
        """on_ok receives [{"categoryName", "stations": [{"stationName",
        "stationToken"}]}]."""
        self._call("station.getGenreStations", {},
                   lambda r: on_ok(r.get("categories", [])), on_error)

    def fetch_station_info(self, station, on_ok, on_error=None):
        """on_ok receives a dict with "seeds" (songs then artists) and
        "likes"/"dislikes" (feedback entries), as returned by Pandora."""
        def ok(result):
            music = result.get("music") or {}
            feedback = result.get("feedback") or {}
            on_ok({
                "seeds": list(music.get("songs") or []) + list(music.get("artists") or []),
                "likes": list(feedback.get("thumbsUp") or []),
                "dislikes": list(feedback.get("thumbsDown") or []),
            })
        self._call("station.getStation", {
            "stationToken": station.token,
            "includeExtendedAttributes": True,
        }, ok, on_error)

    # -- seeds and feedback ------------------------------------------------

    def add_seed(self, station, music_token, on_ok, on_error=None):
        """on_ok receives the new seed (seedId, artistName, maybe songName)."""
        self._call("station.addMusic",
                   {"stationToken": station.token, "musicToken": music_token},
                   on_ok, on_error)

    def remove_seed(self, seed_id, on_ok, on_error=None):
        self._call("station.deleteMusic", {"seedId": seed_id},
                   lambda _r: on_ok(), on_error)

    def delete_feedback(self, feedback_id, on_ok, on_error=None):
        self._call("station.deleteFeedback", {"feedbackId": feedback_id},
                   lambda _r: on_ok(), on_error)

    def rate_song(self, song, liked, on_ok, on_error=None):
        def ok(_result):
            song.rating = 1 if liked else -1
            on_ok()
        params = {"trackToken": song.token, "isPositive": bool(liked)}
        station = self.station_for_id(song.station_id)
        if station is not None:
            params["stationToken"] = station.token
        self._call("station.addFeedback", params, ok, on_error)

    def delete_rating(self, song, on_ok, on_error=None):
        """Remove a song's rating.  The API has no direct call for this, so
        look the feedback up by name in the song's station, then delete it."""
        station = self.station_for_id(song.station_id)
        if station is None:
            raise ValueError("song's station is unknown")

        def found(info):
            for feedback in info["likes"] + info["dislikes"]:
                if (feedback.get("songName") == song.title
                        and feedback.get("artistName") == song.artist):
                    self.delete_feedback(feedback["feedbackId"], deleted, on_error)
                    return
            deleted()  # nothing recorded on the server

        def deleted():
            song.rating = 0
            on_ok()

        self.fetch_station_info(station, found, on_error)

    def tired_of_song(self, song, on_ok, on_error=None):
        """Ask Pandora not to play this song for a month."""
        self._call("user.sleepSong", {"trackToken": song.token},
                   lambda _r: on_ok(), on_error)

    # -- search ------------------------------------------------------------

    def search(self, text, on_ok, on_error=None):
        """on_ok receives [(label, music_token)], artists first."""
        text = text.strip()
        if not text:
            on_ok([])
            return

        def ok(result):
            found = [(a["artistName"], a["musicToken"])
                     for a in result.get("artists", [])]
            found += [(f'{s["songName"]} – {s["artistName"]}', s["musicToken"])
                      for s in result.get("songs", [])]
            on_ok(found)
        self._call("music.search", {"searchText": text}, ok, on_error)

    # -- requests ----------------------------------------------------------

    def _sync(self) -> int:
        return self._sync_time + int(self._clock()) - self._start_time

    def _call(self, method, params, on_ok, on_error):
        request = _Request(method, params, on_ok, on_error or (lambda e: None))
        if on_error is None:
            request.on_error = lambda e: self.on_error(e, lambda: self._ensure_sent(request))
        self._ensure_sent(request)

    def _ensure_sent(self, request):
        if self.authenticated:
            self._send(request)
        else:
            self._reauthenticate(request, PandoraError("Not logged in", INVALID_AUTH_TOKEN))

    def _reauthenticate(self, request, error):
        credentials = self._credentials()
        if request.reauthenticated or not credentials:
            request.on_error(error)
            return
        request.reauthenticated = True
        self._reset()
        self._login(*credentials, lambda: self._send(request), request.on_error)

    def _send(self, request):
        if request.user_auth:
            token, user_id = self._user_token, self._user_id
            body = dict(request.params, userAuthToken=token, syncTime=self._sync())
        else:
            token, user_id = self._partner_token, None
            body = request.params
        url = (f"https://{self.device.host}{API_PATH}?method={request.method}"
               f"&partner_id={self._partner_id or ''}"
               f"&auth_token={quote(token or '', safe='')}"
               f"&user_id={user_id or ''}")
        data = json.dumps(body).encode()
        if request.encrypted:
            data = encrypt(data, self.device.encrypt_key)

        def done(response, error):
            if error is not None:
                request.on_error(PandoraError(error))
                return
            try:
                reply = json.loads(response)
                failed = reply["stat"] != "ok"
            except (ValueError, KeyError, TypeError):
                request.on_error(PandoraError("Unreadable response from Pandora"))
                return
            if not failed:
                result = reply.get("result")
                request.on_ok(result if isinstance(result, dict) else {})
                return
            code = reply.get("code")
            err = PandoraError(reply.get("message") or "Unknown Pandora error",
                               code if isinstance(code, int) else None)
            if request.user_auth and code in (INVALID_SYNC_TIME, INVALID_AUTH_TOKEN):
                self._reauthenticate(request, err)
            else:
                request.on_error(err)

        self._transport(url, data, done)
