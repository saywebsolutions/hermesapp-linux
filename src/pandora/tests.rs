//! The client against an in-process fake server.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use super::*;

/// Runs a future that never waits: the fake server answers at once.
fn run<F: Future>(future: F) -> F::Output {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the fake server never makes a call wait"),
    }
}

/// Speaks enough of the protocol to check what the client sends.
#[derive(Default)]
pub(crate) struct FakeServer {
    subscriber: bool,
    /// (method, body)
    pub(crate) calls: RefCell<Vec<(String, Value)>>,
    hosts: RefCell<Vec<String>>,
    /// method -> error code, consumed once
    fail_next: RefCell<HashMap<&'static str, i64>>,
    /// Every station list is answered with an expired token.
    always_expired: bool,
    /// method -> result
    results: RefCell<HashMap<&'static str, Value>>,
    network_down: bool,
    garbage: bool,
    sessions: Cell<u32>,
}

fn unquote(text: &str) -> String {
    let mut bytes = Vec::new();
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        if *first == b'%' {
            bytes.push(u8::from_str_radix(std::str::from_utf8(&tail[..2]).unwrap(), 16).unwrap());
            rest = &tail[2..];
        } else {
            bytes.push(if *first == b'+' { b' ' } else { *first }); // as a web server reads a query
            rest = tail;
        }
    }
    String::from_utf8(bytes).unwrap()
}

impl FakeServer {
    pub(crate) fn methods(&self) -> Vec<String> {
        self.calls.borrow().iter().map(|(method, _)| method.clone()).collect()
    }

    pub(crate) fn last(&self) -> (String, Value) {
        self.calls.borrow().last().cloned().unwrap()
    }

    pub(crate) fn result(&self, method: &'static str, result: Value) {
        self.results.borrow_mut().insert(method, result);
    }

    pub(crate) fn fail(&self, method: &'static str, code: i64) {
        self.fail_next.borrow_mut().insert(method, code);
    }

    fn answer(&self, url: &str, body: &[u8]) -> std::result::Result<Vec<u8>, String> {
        if self.network_down {
            return Err("Network is unreachable".to_string());
        }
        if self.garbage {
            return Ok(b"<html>".to_vec());
        }
        let (address, query) = url.split_once('?').unwrap();
        let host = address
            .strip_prefix("https://")
            .expect(url)
            .strip_suffix(API_PATH)
            .expect(url);
        let query: HashMap<&str, String> = query
            .split('&')
            .map(|pair| pair.split_once('=').unwrap())
            .map(|(k, v)| (k, unquote(v)))
            .collect();
        let method = query["method"].as_str();
        let device = [&ANDROID, &DESKTOP]
            .into_iter()
            .find(|device| device.host == host)
            .expect(host);
        let request: Value = if method == "auth.partnerLogin" {
            serde_json::from_slice(body).unwrap() // the only unencrypted call
        } else {
            let plain = decrypt(std::str::from_utf8(body).unwrap(), device.encrypt_key).unwrap();
            let end = plain.iter().rposition(|byte| *byte != 0).map_or(0, |at| at + 1);
            serde_json::from_slice(&plain[..end]).unwrap()
        };
        self.calls.borrow_mut().push((method.to_string(), request.clone()));
        self.hosts.borrow_mut().push(host.to_string());

        let expired = self.always_expired && method == "user.getStationList";
        let failure = self
            .fail_next
            .borrow_mut()
            .remove(method)
            .or(expired.then_some(INVALID_AUTH_TOKEN));
        let reply = match failure {
            Some(code) => json!({ "stat": "fail", "code": code, "message": "x" }),
            None => json!({ "stat": "ok", "result": self.respond(method, &request, &query, device) }),
        };
        Ok(reply.to_string().into_bytes())
    }

    fn respond(&self, method: &str, request: &Value, query: &HashMap<&str, String>, device: &Device) -> Value {
        if method == "auth.partnerLogin" {
            assert_eq!(request["username"], device.username);
            // Encrypted with the key the client decrypts with.
            let sync = encrypt(b"\x019\x03\x041700000000", device.decrypt_key);
            return json!({ "partnerId": "42", "partnerAuthToken": "partner+tok/en", "syncTime": sync });
        }
        if method == "auth.userLogin" {
            assert_eq!(query["auth_token"], "partner+tok/en"); // survived URL encoding
            assert_eq!(query["partner_id"], "42");
            assert_eq!(request["partnerAuthToken"], "partner+tok/en");
            assert_eq!(request["password"], "secret", "tests always use the right password");
            if let Some(canned) = self.results.borrow().get(method) {
                return canned.clone();
            }
            self.sessions.set(self.sessions.get() + 1);
            let token = format!("user-token-{}", self.sessions.get());
            return json!({ "userId": "7", "userAuthToken": token, "isSubscriber": self.subscriber });
        }
        let token = format!("user-token-{}", self.sessions.get());
        assert_eq!(request["userAuthToken"], token, "{method}");
        assert_eq!(query["auth_token"], token, "{method}");
        assert_eq!(query["user_id"], "7");
        assert!(request["syncTime"].is_i64());
        self.results.borrow().get(method).cloned().unwrap_or(json!({}))
    }
}

impl Transport for Rc<FakeServer> {
    async fn post(&self, url: &str, body: Vec<u8>) -> std::result::Result<Vec<u8>, String> {
        self.answer(url, &body)
    }
}

type Client = Pandora<Rc<FakeServer>>;

fn credentials() -> Option<(String, String)> {
    Some(("me@example.com".to_string(), "secret".to_string()))
}

/// A client that knows no password, so it cannot log in again by itself.
fn client(server: &Rc<FakeServer>) -> Client {
    Pandora::new(server.clone(), || None, || 0)
}

fn logged_in(server: &Rc<FakeServer>) -> Client {
    let client = Pandora::new(server.clone(), credentials, || 0);
    run(client.login("me@example.com", "secret")).unwrap();
    client
}

pub(crate) fn server() -> Rc<FakeServer> {
    Rc::new(FakeServer::default())
}

// -- crypto -------------------------------------------------------------------------------------

#[test]
fn known_vector() {
    // From Schneier's Blowfish test vectors:
    // key 1111111111111111, clear 0123456789ABCDEF, cipher 7D0CC630AFDA1EC7.
    let clear = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef];
    assert_eq!(encrypt(&clear, "\x11\x11\x11\x11\x11\x11\x11\x11"), "7d0cc630afda1ec7");
}

#[test]
fn round_trip_pads_with_zeros() {
    let encrypted = encrypt(br#"{"a":1}"#, ANDROID.encrypt_key);
    assert_eq!(encrypted.len(), 16); // 7 bytes -> one 8 byte block, hex
    assert_eq!(decrypt(&encrypted, ANDROID.encrypt_key).unwrap(), b"{\"a\":1}\0");
}

#[test]
fn encrypts_as_the_python_client_did() {
    // The output of the Python version's encrypt() for the same text and key.
    let clear = "{\"syncTime\":1700000000,\"x\":\"café\"}";
    let python = "d2ba357eb0653b723571d528848612ab3056d8c5ad3392daa8430ff2217781eb146c41fe5a7192f8";
    assert_eq!(encrypt(clear.as_bytes(), DESKTOP.encrypt_key), python);
    assert_eq!(
        decrypt(python, DESKTOP.encrypt_key).unwrap()[..clear.len()],
        *clear.as_bytes()
    );
}

#[test]
fn decrypt_refuses_what_is_not_hex_blocks() {
    for bad in ["7d0c", "zz0cc630afda1ec7", "+d0cc630afda1ec7", "7d0cc630afda1ec7é0"] {
        assert_eq!(decrypt(bad, ANDROID.decrypt_key), None, "{bad}");
    }
}

// -- login --------------------------------------------------------------------------------------

#[test]
fn login_and_sync_time() {
    let now = Rc::new(Cell::new(1000));
    let server = server();
    let clock = now.clone();
    let client = Pandora::new(server.clone(), credentials, move || clock.get());
    run(client.login("me@example.com", "secret")).unwrap();
    assert!(client.authenticated());
    assert!(!client.is_subscriber());
    assert_eq!(server.methods(), ["auth.partnerLogin", "auth.userLogin"]);
    // Server time advances with the local clock.
    now.set(1025);
    run(client.fetch_stations()).unwrap();
    assert_eq!(server.last().1["syncTime"], 1700000025);
}

#[test]
fn subscriber_logs_in_again_as_desktop_client() {
    let server = Rc::new(FakeServer {
        subscriber: true,
        ..Default::default()
    });
    let client = logged_in(&server);
    assert!(client.is_subscriber());
    assert_eq!(client.device(), &DESKTOP);
    assert_eq!(
        *server.hosts.borrow(),
        [ANDROID.host, ANDROID.host, DESKTOP.host, DESKTOP.host]
    );
    // Later calls go to the desktop host with the session of the second login.
    run(client.fetch_stations()).unwrap();
    assert_eq!(server.hosts.borrow().last().unwrap(), DESKTOP.host);
}

#[test]
fn not_a_subscriber_when_pandora_says_so() {
    let server = server();
    server.result(
        "auth.userLogin",
        json!({ "userId": "7", "userAuthToken": "user-token-0", "isSubscriber": false }),
    );
    let client = logged_in(&server);
    assert!(!client.is_subscriber());
    assert_eq!(server.last().1["returnIsSubscriber"], true);
}

#[test]
fn not_a_subscriber_when_pandora_does_not_say() {
    let server = server();
    server.result(
        "auth.userLogin",
        json!({ "userId": "7", "userAuthToken": "user-token-0" }),
    );
    let client = logged_in(&server);
    assert!(client.authenticated());
    assert!(!client.is_subscriber());
    assert_eq!(client.device(), &ANDROID);
}

#[test]
fn wrong_password() {
    let server = server();
    server.fail("auth.userLogin", INVALID_PASSWORD);
    let client = client(&server);
    let error = run(client.login("me@example.com", "secret")).unwrap_err();
    assert_eq!(error.code, Some(INVALID_PASSWORD));
    assert_eq!(error.to_string(), "Invalid password");
    assert!(!client.authenticated());
}

#[test]
fn a_failed_login_logs_out() {
    let server = server();
    let client = logged_in(&server);
    server.fail("auth.partnerLogin", 0);
    run(client.login("me@example.com", "secret")).unwrap_err();
    assert!(!client.authenticated());
}

#[test]
fn network_error() {
    let server = Rc::new(FakeServer {
        network_down: true,
        ..Default::default()
    });
    let error = run(client(&server).login("a", "b")).unwrap_err();
    assert_eq!(error.code, None);
    assert_eq!(error.to_string(), "Network is unreachable");
}

#[test]
fn garbage_response() {
    let server = Rc::new(FakeServer {
        garbage: true,
        ..Default::default()
    });
    let error = run(client(&server).login("a", "b")).unwrap_err();
    assert_eq!(error.to_string(), "Unreadable response from Pandora");
}

#[test]
fn unreadable_login_answers() {
    for result in [
        json!({ "partnerId": "42", "partnerAuthToken": "t", "syncTime": "nothex" }),
        json!({ "partnerId": "42", "partnerAuthToken": "t", "syncTime": encrypt(b"abcdnodigits", ANDROID.decrypt_key) }),
        json!({ "partnerAuthToken": "t" }),
        json!({ "partnerId": "42" }),
    ] {
        let reply = json!({ "stat": "ok", "result": result });
        let client = Pandora::new(Rc::new(Canned(reply.to_string())), || None, || 0);
        let error = run(client.login("a", "b")).unwrap_err();
        assert_eq!(error.to_string(), "Unreadable login response from Pandora", "{result}");
    }
}

#[test]
fn unreadable_user_login_answers() {
    for result in [json!({ "userId": "7" }), json!({ "userAuthToken": "t" })] {
        let server = server();
        server.result("auth.userLogin", result);
        let client = client(&server);
        let error = run(client.login("me@example.com", "secret")).unwrap_err();
        assert_eq!(error.to_string(), "Unreadable login response from Pandora");
        assert!(!client.authenticated());
    }
}

/// Answers every request with the same body.
struct Canned(String);

impl Transport for Rc<Canned> {
    async fn post(&self, _url: &str, _body: Vec<u8>) -> std::result::Result<Vec<u8>, String> {
        Ok(self.0.clone().into_bytes())
    }
}

#[test]
fn errors_are_worded() {
    let failure = |reply: Value| {
        let client = Pandora::new(Rc::new(Canned(reply.to_string())), || None, || 0);
        run(client.login("a", "b")).unwrap_err()
    };
    // A known code has this client's wording, an unknown one Pandora's.
    assert_eq!(
        failure(json!({ "stat": "fail", "code": 12, "message": "x" })).to_string(),
        "Pandora is not available in this country"
    );
    let unknown = failure(json!({ "stat": "fail", "code": 4242, "message": "Something new" }));
    assert_eq!(
        (unknown.code, unknown.to_string()),
        (Some(4242), "Something new".to_string())
    );
    let empty = failure(json!({ "stat": "fail", "message": "" }));
    assert_eq!(empty.to_string(), "Unknown Pandora error");
    let bare = failure(json!({ "stat": "fail" }));
    assert_eq!(
        (bare.code, bare.to_string()),
        (None, "Unknown Pandora error".to_string())
    );
    assert_eq!(
        failure(json!({ "result": {} })).to_string(),
        "Unreadable response from Pandora"
    );
}

// -- session ------------------------------------------------------------------------------------

#[test]
fn expired_token_is_renewed_once() {
    for code in [INVALID_AUTH_TOKEN, INVALID_SYNC_TIME] {
        let server = server();
        let client = logged_in(&server);
        server.fail("user.getStationList", code);
        assert_eq!(run(client.fetch_stations()).unwrap(), []);
        assert_eq!(
            server.methods()[2..],
            [
                "user.getStationList",
                "auth.partnerLogin",
                "auth.userLogin",
                "user.getStationList"
            ]
        );
    }
}

#[test]
fn renewal_does_not_loop() {
    let server = Rc::new(FakeServer {
        always_expired: true,
        ..Default::default()
    });
    let client = logged_in(&server);
    let error = run(client.fetch_stations()).unwrap_err();
    assert_eq!(error.code, Some(INVALID_AUTH_TOKEN));
    assert_eq!(
        server
            .methods()
            .iter()
            .filter(|method| *method == "user.getStationList")
            .count(),
        2
    );
}

#[test]
fn another_failure_is_not_renewed_and_the_call_can_be_made_again() {
    let server = server();
    let client = logged_in(&server);
    server.fail("user.getStationList", 0);
    assert_eq!(
        run(client.fetch_stations()).unwrap_err().to_string(),
        "Internal Pandora error"
    );
    assert_eq!(server.methods().len(), 3);
    assert_eq!(run(client.fetch_stations()).unwrap(), []);
}

#[test]
fn without_credentials_reports_instead_of_sending() {
    let server = server();
    let error = run(client(&server).fetch_stations()).unwrap_err();
    assert_eq!(error.code, Some(INVALID_AUTH_TOKEN));
    assert!(server.calls.borrow().is_empty());
}

#[test]
fn logout_forgets_the_session_and_the_stations() {
    let (server, client) = loaded();
    client.logout();
    assert!(!client.authenticated());
    assert!(client.stations().is_empty());
    // With a password at hand the next call logs in again.
    run(client.fetch_stations()).unwrap();
    assert_eq!(
        server.methods()[3..],
        ["auth.partnerLogin", "auth.userLogin", "user.getStationList"]
    );
}

// -- stations -----------------------------------------------------------------------------------

fn loaded() -> (Rc<FakeServer>, Client) {
    let server = server();
    let client = logged_in(&server);
    server.result(
        "user.getStationList",
        json!({ "stations": [
            { "stationToken": "1", "stationId": "1", "stationName": "Beta", "dateCreated": { "time": 300 }, "allowRename": true },
            { "stationToken": "2", "stationId": "2", "stationName": "QuickMix", "dateCreated": { "time": 100 }, "isQuickMix": true,
              "quickMixStationIds": ["1", 3] },
            { "stationToken": "3", "stationId": "3", "stationName": "alpha", "dateCreated": { "time": 200 }, "isShared": true },
            { "stationName": "no token" },
        ]}),
    );
    run(client.fetch_stations()).unwrap();
    (server, client)
}

#[test]
fn stations_and_sorting() {
    let (_server, client) = loaded();
    let names = |order: &str| -> Vec<String> {
        sort_stations(&client.stations(), order, &HashMap::new())
            .into_iter()
            .map(|station| station.name)
            .collect()
    };
    assert_eq!(names("name-asc"), ["Shuffle", "alpha", "Beta"]);
    assert_eq!(names("name-desc"), ["Shuffle", "Beta", "alpha"]);
    assert_eq!(names("date-asc"), ["Shuffle", "alpha", "Beta"]);
    assert_eq!(names("date-desc"), ["Shuffle", "Beta", "alpha"]);
    assert!(client.station_for_id("3").unwrap().shared);
    assert!(!client.station_for_id("1").unwrap().shared);
    assert!(client.station_for_id("1").unwrap().allow_rename);
}

#[test]
fn sorting_by_last_played() {
    let station = |id: &str, name: &str, created: i64| Station {
        token: id.to_string(),
        station_id: id.to_string(),
        name: name.to_string(),
        created,
        shared: false,
        allow_rename: true,
        is_quickmix: id == "q",
        quickmix_ids: Vec::new(),
    };
    let stations = [
        station("1", "Old", 4),
        station("2", "beta", 3),
        station("q", "Shuffle", 5),
        station("3", "New", 2),
        station("4", "Alpha", 1),
        station("5", "Gamma", 6),
    ];
    // Shuffle and "beta" were never played.
    let played = HashMap::from([("1".to_string(), 100), ("3".to_string(), 300), ("5".to_string(), 200)]);
    let names = |order: &str, played: &HashMap<String, i64>| -> Vec<String> {
        sort_stations(&stations, order, played)
            .into_iter()
            .map(|station| station.name)
            .collect()
    };
    assert_eq!(
        names(LAST_PLAYED, &played),
        ["Shuffle", "New", "Gamma", "Old", "Alpha", "beta"]
    );
    // Never played at all: by name, A to Z, whatever the case.
    assert_eq!(
        names(LAST_PLAYED, &HashMap::new()),
        ["Shuffle", "Alpha", "beta", "Gamma", "New", "Old"]
    );
    // The other orders do not look at the times.
    assert_eq!(
        names("date-asc", &played),
        ["Shuffle", "Alpha", "New", "beta", "Old", "Gamma"]
    );
    assert_eq!(
        names("name-desc", &played),
        ["Shuffle", "Old", "New", "Gamma", "beta", "Alpha"]
    );
}

#[test]
fn create_rename_remove() {
    let (server, client) = loaded();
    server.result(
        "station.createStation",
        json!({ "stationToken": "9", "stationId": "9", "stationName": "New" }),
    );
    let made = run(client.create_station("M123")).unwrap();
    assert_eq!(server.last().1["musicToken"], "M123");
    assert_eq!(client.stations().len(), 4);
    // Creating it again returns the station we already have.
    run(client.rename_station("9", "Newer")).unwrap();
    assert_eq!(server.last().1["stationName"], "Newer");
    assert_eq!(server.last().1["stationToken"], "9");
    assert_eq!(run(client.create_station("M123")).unwrap().name, "Newer");
    assert_eq!(client.stations().len(), 4);

    run(client.remove_station(&made.token)).unwrap();
    assert_eq!(server.last().1["stationToken"], "9");
    assert_eq!(client.station_for_id("9"), None);
    assert_eq!(client.stations().len(), 3);
}

#[test]
fn a_failed_change_leaves_the_stations_as_they_were() {
    let (server, client) = loaded();
    server.fail("station.renameStation", 1000);
    run(client.rename_station("1", "other")).unwrap_err();
    server.fail("station.deleteStation", 1000);
    run(client.remove_station("1")).unwrap_err();
    assert_eq!(client.station_for_id("1").unwrap().name, "Beta");
}

#[test]
fn shuffle_reads_the_stations_it_draws_from() {
    let (_server, client) = loaded();
    assert_eq!(client.station_for_id("2").unwrap().quickmix_ids, ["1", "3"]); // 3 sent as a number
    assert!(client.station_for_id("1").unwrap().quickmix_ids.is_empty()); // no list
    assert_eq!(quickmix_choice(&client.stations()), ["1", "3"]);
}

#[test]
fn without_shuffle_nothing_is_chosen() {
    let (_server, client) = loaded();
    let others: Vec<Station> = client.stations().into_iter().filter(|s| !s.is_quickmix).collect();
    assert!(quickmix_choice(&others).is_empty());
}

#[test]
fn a_changed_shuffle_choice_is_sent_and_kept() {
    let (server, client) = loaded();
    run(client.set_quickmix(&["3".to_string()])).unwrap();
    let (method, sent) = server.last();
    assert_eq!(method, "user.setQuickMix");
    assert_eq!(sent["quickMixStationIds"], json!(["3"]));
    assert_eq!(quickmix_choice(&client.stations()), ["3"]);
    assert!(client.station_for_id("1").unwrap().quickmix_ids.is_empty());
}

#[test]
fn a_refused_shuffle_choice_changes_nothing() {
    let (server, client) = loaded();
    server.fail("user.setQuickMix", 1006);
    let error = run(client.set_quickmix(&["3".to_string()])).unwrap_err();
    assert_eq!(error.code, Some(1006));
    assert_eq!(quickmix_choice(&client.stations()), ["1", "3"]);
}

#[test]
fn toggling_a_station_in_shuffle() {
    let chosen = ["1".to_string(), "3".to_string()];
    assert_eq!(toggle_quickmix(&chosen, "2", true), ["1", "3", "2"]);
    assert_eq!(toggle_quickmix(&chosen, "1", false), ["3"]);
    assert_eq!(toggle_quickmix(&chosen, "1", true), ["1", "3"]); // already there: no twin
    assert_eq!(toggle_quickmix(&chosen, "2", false), ["1", "3"]); // not there
    assert_eq!(toggle_quickmix(&[], "2", true), ["2"]);
}

/// A playlist of an ad, an item without a track token and a song, in that order.
fn mixed_playlist(server: &FakeServer) {
    server.result(
        "station.getPlaylist",
        json!({ "items": [
            { "adToken": "ad" },
            { "songName": "no token" },
            { "trackToken": "t", "songName": "S", "artistName": "A", "albumName": "L", "stationId": "1",
              "songRating": 1, "additionalAudioUrl": ["low", "med", "high"] },
        ]}),
    );
}

/// The body of the one call of `method`.
fn sent(server: &FakeServer, method: &str) -> Value {
    let calls = server.calls.borrow();
    let mut found = calls.iter().filter(|(called, _)| called == method);
    let (_, body) = found.next().unwrap_or_else(|| panic!("no {method}"));
    assert!(found.next().is_none(), "{method} more than once");
    body.clone()
}

#[test]
fn playlist_keeps_ads_in_order_with_their_streams() {
    let (server, client) = loaded();
    mixed_playlist(&server);
    server.result(
        "ad.getAdMetadata",
        json!({
            "companyName": "Acme",
            "imageUrl": "https://example.com/ad.jpg",
            "audioUrlMap": {
                "lowQuality": { "bitrate": "32", "audioUrl": "ad-low" },
                "highQuality": { "bitrate": "128", "audioUrl": "ad-high" },
            },
            "adTrackingTokens": ["x", "y"],
        }),
    );
    let songs = run(client.fetch_playlist("1")).unwrap();
    assert_eq!(songs.len(), 2);
    let (ad, song) = (&songs[0], &songs[1]);
    assert!(ad.is_ad());
    assert_eq!(
        (
            ad.token.as_str(),
            ad.title.as_str(),
            ad.artist.as_str(),
            ad.art.as_str()
        ),
        ("ad", AD_TITLE, "Acme", "https://example.com/ad.jpg")
    );
    assert_eq!((ad.url("low"), ad.url("high")), ("ad-low", "ad-high"));
    assert_eq!(ad.ad.as_ref().unwrap().tracking, ["x", "y"]);
    assert!(!song.is_ad());
    assert_eq!((song.title.as_str(), song.album.as_str(), song.rating), ("S", "L", 1));

    assert!(
        server
            .methods()
            .ends_with(&["station.getPlaylist".into(), "ad.getAdMetadata".into()])
    );
    let asked = sent(&server, "ad.getAdMetadata");
    assert_eq!(
        (
            &asked["adToken"],
            &asked["supportAudioAds"],
            &asked["returnAdTrackingTokens"]
        ),
        (&json!("ad"), &json!(true), &json!(true))
    );
    let asked = sent(&server, "station.getPlaylist");
    assert_eq!(asked["stationToken"], "1");
    assert_eq!(asked["additionalAudioUrl"], AUDIO_FORMATS);
}

#[test]
fn an_ad_without_a_stream_is_left_out_and_the_songs_play() {
    for failed in [true, false] {
        let (server, client) = loaded();
        mixed_playlist(&server);
        if failed {
            server.fail("ad.getAdMetadata", 0);
        } else {
            server.result("ad.getAdMetadata", json!({ "companyName": "Acme", "audioUrlMap": {} }));
        }
        let songs = run(client.fetch_playlist("1")).unwrap();
        let tokens: Vec<_> = songs.iter().map(|song| song.token.as_str()).collect();
        assert_eq!(tokens, ["t"], "{failed}");
    }
}

#[test]
fn an_ad_shows_as_one_and_is_never_saved_as_such() {
    let ad = Song::ad("a", &json!({ "audioUrlMap": { "lowQuality": { "audioUrl": "l" } } }));
    assert_eq!(
        (ad.title.as_str(), ad.artist.as_str(), ad.art.as_str()),
        (AD_TITLE, "", "")
    );
    assert_eq!(ad.ad, Some(Ad::default()));
    let saved: Song = serde_json::from_value(serde_json::to_value(&ad).unwrap()).unwrap();
    assert!(!saved.is_ad());
}

#[test]
fn a_started_ad_is_registered() {
    let (server, client) = loaded();
    run(client.register_ad("s1", &["x".to_string(), "y".to_string()])).unwrap();
    let (method, body) = server.last();
    assert_eq!(
        (method.as_str(), &body["stationId"], &body["adTrackingTokens"]),
        ("ad.registerAd", &json!("s1"), &json!(["x", "y"]))
    );
    server.fail("ad.registerAd", 0);
    assert!(run(client.register_ad("s1", &[])).is_err());
}

#[test]
fn rating_and_unrating() {
    let (server, client) = loaded();
    let song = Song {
        token: "t".into(),
        title: "S".into(),
        artist: "A".into(),
        station_id: "1".into(),
        ..Default::default()
    };
    run(client.rate_song(&song, false)).unwrap();
    let (method, sent) = server.last();
    assert_eq!(method, "station.addFeedback");
    assert_eq!(
        (&sent["trackToken"], &sent["isPositive"], &sent["stationToken"]),
        (&json!("t"), &json!(false), &json!("1"))
    );

    server.result(
        "station.getStation",
        json!({ "feedback": {
            "thumbsUp": [{ "songName": "S", "artistName": "Other", "feedbackId": "no" }],
            "thumbsDown": [{ "songName": "S", "artistName": "A", "feedbackId": "yes" }] }}),
    );
    run(client.delete_rating(&song)).unwrap();
    let (method, sent) = server.last();
    assert_eq!(
        (method.as_str(), &sent["feedbackId"]),
        ("station.deleteFeedback", &json!("yes"))
    );

    // Nothing recorded on the server: nothing to delete, and no error.
    server.result("station.getStation", json!({}));
    run(client.delete_rating(&song)).unwrap();
    assert_eq!(server.last().0, "station.getStation");
}

#[test]
fn rating_a_song_of_an_unknown_station() {
    let (server, client) = loaded();
    let song = Song {
        token: "t".into(),
        station_id: "gone".into(),
        ..Default::default()
    };
    run(client.rate_song(&song, true)).unwrap();
    assert_eq!(server.last().1["isPositive"], true);
    assert_eq!(server.last().1.get("stationToken"), None);
    let calls = server.calls.borrow().len();
    assert_eq!(
        run(client.delete_rating(&song)).unwrap_err().to_string(),
        "The song's station is unknown"
    );
    assert_eq!(server.calls.borrow().len(), calls);
}

#[test]
fn failed_rating_is_reported() {
    let (server, client) = loaded();
    server.fail("station.addFeedback", 1000);
    let song = Song {
        token: "t".into(),
        station_id: "1".into(),
        ..Default::default()
    };
    assert_eq!(
        run(client.rate_song(&song, true)).unwrap_err().to_string(),
        "Read only mode"
    );
}

#[test]
fn search() {
    let server = server();
    let client = logged_in(&server);
    assert_eq!(run(client.search("   ")).unwrap(), []);
    assert!(!server.methods().contains(&"music.search".to_string()));
    server.result(
        "music.search",
        json!({ "songs": [{ "songName": "S", "artistName": "A", "musicToken": "S1" }],
                "artists": [{ "artistName": "A", "musicToken": "R1" }] }),
    );
    let found = run(client.search(" a ")).unwrap();
    assert_eq!(
        found,
        [
            ("A".to_string(), "R1".to_string()),
            ("S – A".to_string(), "S1".to_string())
        ]
    );
    assert_eq!(server.last().1["searchText"], "a");
}

#[test]
fn station_info() {
    let (server, client) = loaded();
    server.result(
        "station.getStation",
        json!({ "music": { "songs": [{ "seedId": "s", "songName": "S", "artistName": "A", "musicToken": "S1", "dateCreated": { "time": 500 } }],
                           "artists": [{ "seedId": "a", "artistName": "B", "musicToken": "R1" }] },
                "feedback": { "thumbsUp": [{ "feedbackId": "u", "songName": "L", "artistName": "C", "dateCreated": { "time": 700 } }] } }),
    );
    let entry = |id: &str, song: &str, artist: &str, music_token: &str, created: i64| Entry {
        id: id.into(),
        song: song.into(),
        artist: artist.into(),
        music_token: music_token.into(),
        created,
    };
    let info = run(client.fetch_station_info("1")).unwrap();
    assert_eq!(
        info.seeds,
        [entry("s", "S", "A", "S1", 500), entry("a", "", "B", "R1", 0)]
    );
    assert_eq!(info.likes, [entry("u", "L", "C", "", 700)]);
    assert_eq!(info.dislikes, []);
    assert_eq!(server.last().1["stationToken"], "1");
}

#[test]
fn seeds_feedback_and_tired() {
    let (server, client) = loaded();
    server.result(
        "station.addMusic",
        json!({ "seedId": "new", "artistName": "B", "musicToken": "M9", "dateCreated": { "time": 900 } }),
    );
    let seed = run(client.add_seed("1", "M9")).unwrap();
    assert_eq!(
        (
            seed.id.as_str(),
            seed.song.as_str(),
            seed.artist.as_str(),
            seed.music_token.as_str()
        ),
        ("new", "", "B", "M9")
    );
    assert_eq!(seed.created, 900);
    assert_eq!(server.last(), ("station.addMusic".to_string(), server.last().1));
    assert_eq!(
        (&server.last().1["stationToken"], &server.last().1["musicToken"]),
        (&json!("1"), &json!("M9"))
    );

    run(client.remove_seed("new")).unwrap();
    assert_eq!(
        (server.last().0.as_str(), &server.last().1["seedId"]),
        ("station.deleteMusic", &json!("new"))
    );
    run(client.delete_feedback("f")).unwrap();
    assert_eq!(
        (server.last().0.as_str(), &server.last().1["feedbackId"]),
        ("station.deleteFeedback", &json!("f"))
    );
    run(client.tired_of_song("t")).unwrap();
    assert_eq!(
        (server.last().0.as_str(), &server.last().1["trackToken"]),
        ("user.sleepSong", &json!("t"))
    );
}

#[test]
fn bookmarks() {
    let (server, client) = loaded();
    run(client.bookmark_song("t")).unwrap();
    assert_eq!(
        (server.last().0.as_str(), &server.last().1["trackToken"]),
        ("bookmark.addSongBookmark", &json!("t"))
    );
    run(client.bookmark_artist("u")).unwrap();
    assert_eq!(
        (server.last().0.as_str(), &server.last().1["trackToken"]),
        ("bookmark.addArtistBookmark", &json!("u"))
    );

    server.fail("bookmark.addSongBookmark", 1000);
    assert_eq!(
        run(client.bookmark_song("t")).unwrap_err().to_string(),
        "Read only mode"
    );
    server.fail("bookmark.addArtistBookmark", 1008);
    assert_eq!(
        run(client.bookmark_artist("u")).unwrap_err().to_string(),
        "Call not allowed"
    );
}

#[test]
fn has_seed_matches_token() {
    let seed = |id: &str, music_token: &str| Entry {
        id: id.into(),
        song: String::new(),
        artist: "A".into(),
        music_token: music_token.into(),
        created: 0,
    };
    let seeds = [seed("a", "R1"), seed("b", "")];
    assert!(has_seed(&seeds, "R1"));
    assert!(!has_seed(&seeds, "R2"));
    assert!(!has_seed(&seeds, ""));
}

#[test]
fn sort_entries_orders() {
    let entry = |id: &str, song: &str, artist: &str, created: i64| Entry {
        id: id.into(),
        song: song.into(),
        artist: artist.into(),
        music_token: String::new(),
        created,
    };
    // By title "beta", "Alpha" (an artist seed), "Charlie"; by artist the order would differ,
    // and so would a case-sensitive one or the order given.
    let entries = [
        entry("x", "beta", "Zed", 100),
        entry("y", "", "Alpha", 300),
        entry("z", "Charlie", "Able", 200),
    ];
    let ids = |order: &str| -> Vec<String> {
        sort_entries(&entries, order)
            .into_iter()
            .map(|entry| entry.id)
            .collect()
    };
    assert_eq!(ids("name-asc"), ["y", "x", "z"]);
    assert_eq!(ids("name-desc"), ["z", "x", "y"]);
    assert_eq!(ids("date-asc"), ["x", "z", "y"]);
    assert_eq!(ids("date-desc"), ["y", "z", "x"]);
}

#[test]
fn genre_stations() {
    let (server, client) = loaded();
    server.result(
        "station.getGenreStations",
        json!({ "categories": [{ "categoryName": "Rock", "stations": [{ "stationName": "Indie", "stationToken": "G1" }] }] }),
    );
    let genres = run(client.fetch_genre_stations()).unwrap();
    assert_eq!(
        genres,
        [Genre {
            name: "Rock".into(),
            stations: vec![("Indie".into(), "G1".into())]
        }]
    );
}

// -- songs --------------------------------------------------------------------------------------

#[test]
fn quality_fallbacks() {
    let song = Song::from_api(&json!({ "trackToken": "t", "additionalAudioUrl": "only" }));
    assert_eq!(
        (song.low_url.as_str(), song.med_url.as_str(), song.high_url.as_str()),
        ("only", "only", "only")
    );
    assert_eq!(
        Song {
            high_url: "h".into(),
            ..Default::default()
        }
        .url("low"),
        "h"
    );
    assert_eq!(
        Song {
            low_url: "l".into(),
            ..Default::default()
        }
        .url("medium"),
        "l"
    );
    assert_eq!(Song::default().url("high"), "");
}

#[test]
fn url_map_upgrades_high_quality() {
    let song = Song::from_api(&json!({
        "trackToken": "t",
        "additionalAudioUrl": ["l32", "m64", "h128"],
        "audioUrlMap": {
            "highQuality": { "bitrate": "192", "audioUrl": "h192" },
            "mediumQuality": { "bitrate": "64", "audioUrl": "other64" },
        }
    }));
    assert_eq!(
        (song.url("low"), song.url("medium"), song.url("high")),
        ("l32", "m64", "h192")
    );
    // With no fixed formats at all, the map is all there is.
    let song = Song::from_api(&json!({ "audioUrlMap": { "lowQuality": { "bitrate": 32, "audioUrl": "l" } } }));
    assert_eq!((song.url("low"), song.url("high")), ("l", "l"));
}

#[test]
fn history_round_trip_ignores_unknown_keys() {
    let song = Song {
        token: "t".into(),
        title: "S".into(),
        rating: -1,
        play_date: 5.0,
        ..Default::default()
    };
    let mut saved = serde_json::to_value(&song).unwrap();
    assert_eq!(saved.as_object().unwrap().len(), 14);
    saved["future"] = json!(1);
    assert_eq!(serde_json::from_value::<Song>(saved).unwrap(), song);
    // A song the Python version wrote, with a key missing.
    let old: Song = serde_json::from_str(r#"{"token": "t", "rating": 1, "play_date": 1764000000.5}"#).unwrap();
    assert_eq!((old.rating, old.play_date, old.title.as_str()), (1, 1764000000.5, ""));
}

#[test]
fn station_without_id_uses_token() {
    assert_eq!(
        Station::from_api(&json!({ "stationToken": "5" })).unwrap().station_id,
        "5"
    );
    assert_eq!(Station::from_api(&json!({ "stationName": "x" })), None);
}

fn exported(song: &str, artist: &str) -> Entry {
    Entry {
        id: "id".into(),
        song: song.into(),
        artist: artist.into(),
        music_token: "R1".into(),
        created: 100,
    }
}

#[test]
fn export_full_station() {
    let info = StationInfo {
        seeds: vec![exported("Song B", "Artist B"), exported("", "Artist A")],
        likes: vec![exported("Liked Z", "Artist Z"), exported("Liked A", "Artist A")],
        dislikes: vec![exported("Disliked", "Artist D")],
    };
    let text = export_station("My Station", &info);
    let expected = r#"{
  "name": "My Station",
  "seeds": [
    {
      "artist": "Artist B",
      "song": "Song B"
    },
    {
      "artist": "Artist A"
    }
  ],
  "likes": [
    {
      "artist": "Artist Z",
      "song": "Liked Z"
    },
    {
      "artist": "Artist A",
      "song": "Liked A"
    }
  ],
  "dislikes": [
    {
      "artist": "Artist D",
      "song": "Disliked"
    }
  ]
}"#;
    assert_eq!(text, expected);
    let parsed: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(parsed["name"], "My Station");
    assert_eq!(parsed["seeds"][0]["song"], "Song B");
    assert_eq!(parsed["seeds"][1]["artist"], "Artist A");
    assert!(parsed["seeds"][1].get("song").is_none());
    assert_eq!(parsed["likes"][1]["song"], "Liked A");
    assert_eq!(parsed["dislikes"][0]["artist"], "Artist D");
}

#[test]
fn export_empty_station() {
    let text = export_station("Empty", &StationInfo::default());
    let parsed: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        parsed,
        json!({ "name": "Empty", "seeds": [], "likes": [], "dislikes": [] })
    );
}

#[test]
fn export_keeps_quotes_and_letters() {
    let name = r#"Say "Hi" \ Sigur Rós"#;
    let info = StationInfo {
        seeds: vec![exported("", "坂本龍一")],
        likes: vec![exported(r#"A "Song" \ Two"#, "Beyoncé")],
        dislikes: vec![exported("Hoppípolla", "Sigur Rós")],
    };
    let text = export_station(name, &info);
    assert!(text.contains("Beyoncé") && text.contains("坂本龍一") && !text.contains("\\u"));
    let parsed: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(parsed["name"], name);
    assert_eq!(parsed["seeds"][0]["artist"], "坂本龍一");
    assert_eq!(parsed["likes"][0]["song"], r#"A "Song" \ Two"#);
    assert_eq!(parsed["likes"][0]["artist"], "Beyoncé");
    assert_eq!(parsed["dislikes"][0]["song"], "Hoppípolla");
}
