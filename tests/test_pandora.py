"""Tests for the Pandora client, run against an in-process fake server.

    python3 -m unittest discover tests
"""

import json
import unittest
from urllib.parse import parse_qs, urlparse

from hermes import pandora
from hermes.pandora import ANDROID, DESKTOP, Pandora, PandoraError, Song, Station

DEVICES = {d.host: d for d in (ANDROID, DESKTOP)}


class FakeServer:
    """Speaks enough of the protocol to check what the client sends."""

    def __init__(self, subscriber=False):
        self.subscriber = subscriber
        self.calls = []          # (method, body dict)
        self.hosts = []
        self.fail_next = {}      # method -> error code, consumed once
        self.results = {}        # method -> result dict
        self.network_down = False
        self.sessions = 0

    def __call__(self, url, body, done):
        if self.network_down:
            done(None, "Network is unreachable")
            return
        parts = urlparse(url)
        assert parts.scheme == "https", url
        query = parse_qs(parts.query, keep_blank_values=True)
        method = query["method"][0]
        device = DEVICES[parts.hostname]
        if method == "auth.partnerLogin":
            request = json.loads(body)  # the only unencrypted call
        else:
            plain = pandora.decrypt(body.decode(), device.encrypt_key)
            request = json.loads(plain.rstrip(b"\0"))
        self.calls.append((method, request))
        self.hosts.append(parts.hostname)

        if method in self.fail_next:
            code = self.fail_next.pop(method)
            done(json.dumps({"stat": "fail", "code": code, "message": "x"}).encode(), None)
            return
        done(json.dumps({"stat": "ok", "result": self.respond(
            method, request, query, device)}).encode(), None)

    def respond(self, method, request, query, device):
        if method == "auth.partnerLogin":
            assert request["username"] == device.username
            # Encrypted with the key the client decrypts with.
            sync = pandora.encrypt(b"\x01\x02\x03\x041700000000", device.decrypt_key)
            return {"partnerId": "42", "partnerAuthToken": "partner+tok/en",
                    "syncTime": sync.decode()}
        if method == "auth.userLogin":
            assert query["auth_token"] == ["partner+tok/en"]  # survived URL encoding
            assert query["partner_id"] == ["42"]
            assert request["partnerAuthToken"] == "partner+tok/en"
            if request["password"] != "secret":
                raise AssertionError("tests always use the right password")
            self.sessions += 1
            return {"userId": "7", "userAuthToken": f"user-token-{self.sessions}",
                    "isSubscriber": self.subscriber}
        assert request["userAuthToken"] == f"user-token-{self.sessions}", method
        assert query["user_id"] == ["7"]
        assert isinstance(request["syncTime"], int)
        return self.results.get(method, {})

    def methods(self):
        return [m for m, _ in self.calls]


def logged_in(server, **kwargs):
    client = Pandora(server, lambda: ("me@example.com", "secret"), **kwargs)
    done = []
    client.login("me@example.com", "secret", lambda: done.append(True), done.append)
    assert done == [True], done
    return client


class CryptoTest(unittest.TestCase):
    def test_known_vector(self):
        # From Schneier's Blowfish test vectors:
        # key 1111111111111111, clear 0123456789ABCDEF, cipher 7D0CC630AFDA1EC7.
        self.assertEqual(
            pandora.encrypt(bytes.fromhex("0123456789abcdef"), "\x11" * 8),
            b"7d0cc630afda1ec7")

    def test_round_trip_pads_with_zeros(self):
        encrypted = pandora.encrypt(b'{"a":1}', ANDROID.encrypt_key)
        self.assertEqual(len(encrypted), 16)  # 7 bytes -> one 8 byte block, hex
        self.assertEqual(pandora.decrypt(encrypted.decode(), ANDROID.encrypt_key),
                         b'{"a":1}\0')


class LoginTest(unittest.TestCase):
    def test_login_and_sync_time(self):
        now = [1000.0]
        server = FakeServer()
        client = logged_in(server, clock=lambda: now[0])
        self.assertTrue(client.authenticated)
        self.assertFalse(client.is_subscriber)
        self.assertEqual(server.methods(), ["auth.partnerLogin", "auth.userLogin"])
        # Server time advances with the local clock.
        now[0] += 25
        client.fetch_stations(lambda s: None)
        self.assertEqual(server.calls[-1][1]["syncTime"], 1700000025)

    def test_subscriber_logs_in_again_as_desktop_client(self):
        server = FakeServer(subscriber=True)
        client = logged_in(server)
        self.assertTrue(client.is_subscriber)
        self.assertIs(client.device, DESKTOP)
        self.assertEqual(server.hosts, [ANDROID.host] * 2 + [DESKTOP.host] * 2)

    def test_wrong_password(self):
        server = FakeServer()
        server.fail_next["auth.userLogin"] = pandora.INVALID_PASSWORD
        client = Pandora(server)
        errors = []
        client.login("me@example.com", "secret", self.fail, errors.append)
        self.assertEqual(errors[0].code, pandora.INVALID_PASSWORD)
        self.assertEqual(str(errors[0]), "Invalid password")
        self.assertFalse(client.authenticated)

    def test_network_error(self):
        server = FakeServer()
        server.network_down = True
        errors = []
        Pandora(server).login("a", "b", self.fail, errors.append)
        self.assertIsNone(errors[0].code)
        self.assertEqual(str(errors[0]), "Network is unreachable")

    def test_garbage_response(self):
        errors = []
        Pandora(lambda url, body, done: done(b"<html>", None)).login(
            "a", "b", self.fail, errors.append)
        self.assertIsInstance(errors[0], PandoraError)


class SessionTest(unittest.TestCase):
    def test_expired_token_is_renewed_once(self):
        server = FakeServer()
        client = logged_in(server)
        server.fail_next["user.getStationList"] = pandora.INVALID_AUTH_TOKEN
        got = []
        client.fetch_stations(got.append)
        self.assertEqual(got, [[]])
        self.assertEqual(server.methods()[2:], [
            "user.getStationList", "auth.partnerLogin", "auth.userLogin",
            "user.getStationList"])

    def test_renewal_does_not_loop(self):
        class AlwaysExpired(FakeServer):
            def __call__(self, url, body, done):
                self.fail_next["user.getStationList"] = pandora.INVALID_AUTH_TOKEN
                super().__call__(url, body, done)

        server = AlwaysExpired()
        client = logged_in(server)
        errors = []
        client.fetch_stations(self.fail, errors.append)
        self.assertEqual(errors[0].code, pandora.INVALID_AUTH_TOKEN)
        self.assertEqual(server.methods().count("user.getStationList"), 2)

    def test_default_error_handler_can_retry(self):
        server = FakeServer()
        client = logged_in(server)
        reported = []
        client.on_error = lambda error, retry: reported.append((error, retry))
        server.fail_next["user.getStationList"] = 0
        got = []
        client.fetch_stations(got.append)
        self.assertEqual(str(reported[0][0]), "Internal Pandora error")
        self.assertEqual(got, [])
        reported[0][1]()
        self.assertEqual(got, [[]])

    def test_without_credentials_reports_instead_of_sending(self):
        server = FakeServer()
        client = Pandora(server)
        errors = []
        client.fetch_stations(self.fail, errors.append)
        self.assertEqual(errors[0].code, pandora.INVALID_AUTH_TOKEN)
        self.assertEqual(server.calls, [])


class StationTest(unittest.TestCase):
    def setUp(self):
        self.server = FakeServer()
        self.client = logged_in(self.server)

    def load(self):
        self.server.results["user.getStationList"] = {"stations": [
            {"stationToken": "1", "stationId": "1", "stationName": "beta",
             "dateCreated": {"time": 300}, "allowRename": True},
            {"stationToken": "2", "stationId": "2", "stationName": "QuickMix",
             "dateCreated": {"time": 100}, "isQuickMix": True},
            {"stationToken": "3", "stationId": "3", "stationName": "Alpha",
             "dateCreated": {"time": 200}, "isShared": True},
        ]}
        self.client.fetch_stations(lambda s: None)

    def test_stations_and_sorting(self):
        self.load()
        names = lambda order: [
            s.name for s in pandora.sort_stations(self.client.stations, order)]
        self.assertEqual(names("name-asc"), ["Shuffle", "Alpha", "beta"])
        self.assertEqual(names("name-desc"), ["Shuffle", "beta", "Alpha"])
        self.assertEqual(names("date-asc"), ["Shuffle", "Alpha", "beta"])
        self.assertEqual(names("date-desc"), ["Shuffle", "beta", "Alpha"])
        self.assertTrue(self.client.station_for_id("3").shared)

    def test_create_rename_remove(self):
        self.load()
        self.server.results["station.createStation"] = {
            "stationToken": "9", "stationId": "9", "stationName": "New"}
        made = []
        self.client.create_station("M123", made.append)
        self.assertEqual(self.server.calls[-1][1]["musicToken"], "M123")
        self.assertEqual(len(self.client.stations), 4)
        # Creating it again returns the station we already have.
        self.client.create_station("M123", made.append)
        self.assertIs(made[0], made[1])
        self.assertEqual(len(self.client.stations), 4)

        self.client.rename_station(made[0], "Newer", lambda: None)
        self.assertEqual(made[0].name, "Newer")
        self.assertEqual(self.server.calls[-1][1]["stationName"], "Newer")

        self.client.remove_station(made[0], lambda: None)
        self.assertIsNone(self.client.station_for_id("9"))

    def test_playlist_skips_ads(self):
        self.load()
        self.server.results["station.getPlaylist"] = {"items": [
            {"adToken": "ad"},
            {"trackToken": "t", "songName": "S", "artistName": "A", "albumName": "L",
             "stationId": "1", "songRating": 1,
             "additionalAudioUrl": ["low", "med", "high"]},
        ]}
        songs = []
        self.client.fetch_playlist(self.client.stations[0], songs.extend)
        self.assertEqual([s.title for s in songs], ["S"])
        self.assertEqual(songs[0].rating, 1)
        self.assertEqual(self.server.calls[-1][1]["stationToken"], "1")

    def test_rating_and_unrating(self):
        self.load()
        song = Song(token="t", title="S", artist="A", station_id="1")
        self.client.rate_song(song, False, lambda: None)
        self.assertEqual(song.rating, -1)
        sent = self.server.calls[-1][1]
        self.assertEqual((sent["trackToken"], sent["isPositive"], sent["stationToken"]),
                         ("t", False, "1"))

        self.server.results["station.getStation"] = {"feedback": {
            "thumbsUp": [{"songName": "S", "artistName": "Other", "feedbackId": "no"}],
            "thumbsDown": [{"songName": "S", "artistName": "A", "feedbackId": "yes"}]}}
        self.client.delete_rating(song, lambda: None)
        self.assertEqual(song.rating, 0)
        self.assertEqual(self.server.calls[-1],
                         ("station.deleteFeedback", self.server.calls[-1][1]))
        self.assertEqual(self.server.calls[-1][1]["feedbackId"], "yes")

    def test_failed_rating_leaves_song_unchanged(self):
        self.load()
        song = Song(token="t", station_id="1")
        self.server.fail_next["station.addFeedback"] = 1000
        errors = []
        self.client.rate_song(song, True, self.fail, errors.append)
        self.assertEqual(song.rating, 0)
        self.assertEqual(str(errors[0]), "Read only mode")

    def test_search(self):
        found = []
        self.client.search("   ", found.append)
        self.assertEqual(found, [[]])
        self.assertNotIn("music.search", self.server.methods())
        self.server.results["music.search"] = {
            "songs": [{"songName": "S", "artistName": "A", "musicToken": "S1"}],
            "artists": [{"artistName": "A", "musicToken": "R1"}]}
        self.client.search(" a ", found.append)
        self.assertEqual(found[1], [("A", "R1"), ("S – A", "S1")])
        self.assertEqual(self.server.calls[-1][1]["searchText"], "a")

    def test_station_info(self):
        self.load()
        self.server.results["station.getStation"] = {
            "music": {"songs": [{"seedId": "s"}], "artists": [{"seedId": "a"}]},
            "feedback": {"thumbsUp": [{"feedbackId": "u"}]}}
        info = []
        self.client.fetch_station_info(self.client.stations[0], info.append)
        self.assertEqual(info[0], {"seeds": [{"seedId": "s"}, {"seedId": "a"}],
                                   "likes": [{"feedbackId": "u"}], "dislikes": []})


class SongTest(unittest.TestCase):
    def test_quality_fallbacks(self):
        song = Song.from_api({"trackToken": "t", "additionalAudioUrl": "only"})
        self.assertEqual((song.low_url, song.med_url, song.high_url),
                         ("only", "only", "only"))
        self.assertEqual(Song(high_url="h").url("low"), "h")
        self.assertEqual(Song().url("high"), "")

    def test_url_map_upgrades_high_quality(self):
        song = Song.from_api({
            "trackToken": "t",
            "additionalAudioUrl": ["l32", "m64", "h128"],
            "audioUrlMap": {
                "highQuality": {"bitrate": "192", "audioUrl": "h192"},
                "mediumQuality": {"bitrate": "64", "audioUrl": "other64"},
            }})
        self.assertEqual((song.url("low"), song.url("medium"), song.url("high")),
                         ("l32", "m64", "h192"))

    def test_dict_round_trip_ignores_unknown_keys(self):
        song = Song(token="t", title="S", rating=-1, play_date=5.0)
        self.assertEqual(Song.from_dict({**song.to_dict(), "future": 1}), song)

    def test_station_without_id_uses_token(self):
        self.assertEqual(Station.from_api({"stationToken": "5"}).station_id, "5")


if __name__ == "__main__":
    unittest.main()
