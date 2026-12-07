//! Client for Pandora's JSON API, version 5.
//!
//! Protocol notes: <https://6xq.net/pandora-apidoc/json/>
//!
//! This module has no GTK dependency. Networking is injected as a [`Transport`], so the client runs
//! on the application's main loop and against a fake server in the tests. It is made for one thread:
//! calls may overlap, but nothing here is `Send`.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use blowfish::Blowfish;
use blowfish::cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

const API_PATH: &str = "/services/json/";
const API_VERSION: &str = "5";
const AUDIO_FORMATS: &str = "HTTP_32_AACPLUS_ADTS,HTTP_64_AACPLUS_ADTS,HTTP_128_MP3";

pub const INVALID_SYNC_TIME: i64 = 13;
pub const INVALID_AUTH_TOKEN: i64 = 1001;
pub const INVALID_PARTNER_LOGIN: i64 = 1002;
pub const INVALID_USERNAME: i64 = 1011;
pub const INVALID_PASSWORD: i64 = 1012;
pub const NO_SEEDS_LEFT: i64 = 1032;
pub const PLAYLIST_EXCEEDED: i64 = 1039;

/// The codes that mean the user's name or password is wrong.
pub const LOGIN_ERRORS: [i64; 3] = [INVALID_PARTNER_LOGIN, INVALID_USERNAME, INVALID_PASSWORD];

const ERRORS: &[(i64, &str)] = &[
    (0, "Internal Pandora error"),
    (1, "Pandora is in Maintenance Mode"),
    (2, "URL is missing method parameter"),
    (3, "URL is missing auth token"),
    (4, "URL is missing partner ID"),
    (5, "URL is missing user ID"),
    (6, "A secure protocol is required for this request"),
    (7, "A certificate is required for the request"),
    (8, "Parameter type mismatch"),
    (9, "Parameter is missing"),
    (10, "Parameter value is invalid"),
    (11, "API version is not supported"),
    (12, "Pandora is not available in this country"),
    (13, "Bad sync time"),
    (14, "Unknown method name"),
    (15, "Wrong protocol used"),
    (1000, "Read only mode"),
    (1001, "Invalid authentication token"),
    (1002, "Wrong user credentials"),
    (1003, "Listener not authorized"),
    (1004, "User not authorized"),
    (1005, "Station limit reached"),
    (1006, "Station does not exist"),
    (1007, "Complimentary period already in use"),
    (1008, "Call not allowed"),
    (1009, "Device not found"),
    (1010, "Partner not authorized"),
    (1011, "Invalid username"),
    (1012, "Invalid password"),
    (1013, "Username already exists"),
    (1014, "Device already associated to account"),
    (1015, "Upgrade, device model is invalid"),
    (1018, "Explicit PIN incorrect"),
    (1020, "Explicit PIN malformed"),
    (1023, "Device model invalid"),
    (1024, "ZIP code invalid"),
    (1025, "Birth year invalid"),
    (1026, "Birth year too young"),
    (1027, "Invalid country code"),
    (1028, "Invalid gender"),
    (1032, "Cannot remove all seeds"),
    (1034, "Device disabled"),
    (1035, "Daily trial limit reached"),
    (1036, "Invalid sponsor"),
    (1037, "User already used trial"),
    (1039, "Too many playlist requests; try again later"),
];

/// A failed request. `code` is Pandora's error code, or `None` for network and protocol failures.
#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    pub code: Option<i64>,
    message: String,
}

impl Error {
    fn new(message: impl Into<String>) -> Self {
        Error {
            code: None,
            message: message.into(),
        }
    }

    /// Pandora's own wording is used only for a code this client does not know.
    fn coded(code: i64, message: &str) -> Self {
        let known = ERRORS.iter().find(|(known, _)| *known == code).map(|(_, text)| *text);
        Error {
            code: Some(code),
            message: known.unwrap_or(message).to_string(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// How requests reach Pandora: POST `body` to `url`, and answer with the response body or a
/// readable reason.
pub trait Transport {
    fn post(&self, url: &str, body: Vec<u8>) -> impl Future<Output = std::result::Result<Vec<u8>, String>>;
}

#[derive(Debug, PartialEq)]
pub struct Device {
    pub username: &'static str,
    pub password: &'static str,
    pub model: &'static str,
    pub encrypt_key: &'static str,
    pub decrypt_key: &'static str,
    pub host: &'static str,
}

/// Partner credentials are public constants shared by all unofficial clients.
pub static ANDROID: Device = Device {
    username: "android",
    password: "AC7IBG09A3DTSYM4R41UJWL07VLN8JI7",
    model: "android-generic",
    encrypt_key: "6#26FRL$ZWD",
    decrypt_key: "R=U!LH$O2B#",
    host: "tuner.pandora.com",
};

/// Used for subscribers; gives access to higher quality audio.
pub static DESKTOP: Device = Device {
    username: "pandora one",
    password: "TVCKIBGS9AO9TSYLNNFUML0743LH82D",
    model: "D01",
    encrypt_key: "2%3WCL*JU$MP]4",
    decrypt_key: "U#IO$RZPAB%VX2",
    host: "internal-tuner.pandora.com",
};

fn cipher(key: &str) -> Blowfish {
    Blowfish::new_from_slice(key.as_bytes()).expect("a Blowfish key is 4 to 56 bytes")
}

/// Blowfish/ECB, zero padded, hex encoded.
pub fn encrypt(data: &[u8], key: &str) -> String {
    let cipher = cipher(key);
    let mut data = data.to_vec();
    data.resize(data.len().next_multiple_of(8), 0);
    for block in data.as_chunks_mut::<8>().0 {
        cipher.encrypt_block(block.into());
    }
    data.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The reverse of [`encrypt`], padding included. `None` if `hex` is not whole blocks of hex digits.
pub fn decrypt(hex: &str, key: &str) -> Option<Vec<u8>> {
    if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) || !hex.len().is_multiple_of(16) {
        return None;
    }
    let mut data = (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    let cipher = cipher(key);
    for block in data.as_chunks_mut::<8>().0 {
        cipher.decrypt_block(block.into());
    }
    Some(data)
}

/// Percent-encodes everything but the unreserved characters, for a query value.
pub(crate) fn quote(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// A text field of an API object; missing, null or not text is the empty string.
fn text(object: &Value, key: &str) -> String {
    object[key].as_str().unwrap_or_default().to_string()
}

/// An identifier that Pandora sends as text or as a number.
fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// A whole number that Pandora sends as a number or as text; anything else is 0.
fn integer(value: &Value) -> i64 {
    match value {
        Value::Number(number) => number.as_i64().unwrap_or(0),
        Value::String(text) => text.parse().unwrap_or(0),
        _ => 0,
    }
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// A song. The field names are those of the history file, which the Python version wrote too.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Song {
    pub token: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub art: String,
    pub station_id: String,
    /// 1 liked, -1 disliked, 0 unrated.
    pub rating: i64,
    pub title_url: String,
    pub artist_url: String,
    pub album_url: String,
    pub low_url: String,
    pub med_url: String,
    pub high_url: String,
    /// Unix time; 0 if never played.
    pub play_date: f64,
    /// Set when this is an ad; never saved, so the files hold songs only.
    #[serde(skip)]
    pub ad: Option<Ad>,
}

/// What an ad has that a song does not.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ad {
    /// What `ad.registerAd` sends back once the ad plays.
    pub tracking: Vec<String>,
}

/// What an ad shows in place of a song title.
pub const AD_TITLE: &str = "Advertisement";

impl Song {
    pub fn from_api(s: &Value) -> Song {
        // additionalAudioUrl is ordered as requested in AUDIO_FORMATS. A single format comes back
        // as a bare string rather than a list.
        let extra: Vec<String> = match &s["additionalAudioUrl"] {
            Value::String(url) => vec![url.clone()],
            urls => list(urls)
                .iter()
                .map(|url| url.as_str().unwrap_or_default().to_string())
                .collect(),
        };
        let fixed = |at: usize| extra.get(at).cloned().unwrap_or_default();
        // audioUrlMap may offer better streams than the fixed formats above (e.g. 192 kbps MP3 for
        // subscribers).
        let better = |current: String, key: &str, floor: i64| {
            let offer = &s["audioUrlMap"][key];
            match offer["audioUrl"].as_str() {
                Some(url) if !url.is_empty() && (current.is_empty() || integer(&offer["bitrate"]) > floor) => {
                    url.to_string()
                }
                _ => current,
            }
        };
        let high = better(fixed(2), "highQuality", 128);
        let med = better(fixed(1), "mediumQuality", 64);
        let low = better(fixed(0), "lowQuality", 32);
        let med = if med.is_empty() { low.clone() } else { med };
        let high = if high.is_empty() { med.clone() } else { high };
        Song {
            token: text(s, "trackToken"),
            title: text(s, "songName"),
            artist: text(s, "artistName"),
            album: text(s, "albumName"),
            art: text(s, "albumArtUrl"),
            station_id: text(s, "stationId"),
            rating: integer(&s["songRating"]),
            title_url: text(s, "songDetailUrl"),
            artist_url: text(s, "artistDetailUrl"),
            album_url: text(s, "albumDetailUrl"),
            low_url: low,
            med_url: med,
            high_url: high,
            play_date: 0.0,
            ad: None,
        }
    }

    /// The ad with `token`, from what `ad.getAdMetadata` answers: its streams, the advertiser in
    /// place of the artist, its picture and its tracking tokens.
    pub fn ad(token: &str, metadata: &Value) -> Song {
        Song {
            token: token.to_string(),
            title: AD_TITLE.to_string(),
            artist: text(metadata, "companyName"),
            art: text(metadata, "imageUrl"),
            ad: Some(Ad {
                tracking: list(&metadata["adTrackingTokens"]).iter().filter_map(scalar).collect(),
            }),
            ..Song::from_api(metadata)
        }
    }

    pub fn is_ad(&self) -> bool {
        self.ad.is_some()
    }

    /// Stream URL for "high", "medium" or "low", falling back to any quality that exists.
    pub fn url(&self, quality: &str) -> &str {
        let order = match quality {
            "high" => [&self.high_url, &self.med_url, &self.low_url],
            "low" => [&self.low_url, &self.med_url, &self.high_url],
            _ => [&self.med_url, &self.high_url, &self.low_url],
        };
        order.into_iter().find(|url| !url.is_empty()).map_or("", String::as_str)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Station {
    pub token: String,
    pub station_id: String,
    pub name: String,
    /// Milliseconds since the epoch.
    pub created: i64,
    pub shared: bool,
    pub allow_rename: bool,
    pub is_quickmix: bool,
    /// The station ids Shuffle draws from; filled only for the Shuffle entry.
    pub quickmix_ids: Vec<String>,
}

impl Station {
    /// `None` for an entry without a station token, which nothing could be done with.
    pub fn from_api(s: &Value) -> Option<Station> {
        let token = scalar(&s["stationToken"])?;
        let is_quickmix = s["isQuickMix"].as_bool().unwrap_or(false);
        Some(Station {
            station_id: scalar(&s["stationId"])
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| token.clone()),
            token,
            name: if is_quickmix {
                "Shuffle".to_string()
            } else {
                text(s, "stationName")
            },
            created: integer(&s["dateCreated"]["time"]),
            shared: s["isShared"].as_bool().unwrap_or(false),
            allow_rename: s["allowRename"].as_bool().unwrap_or(false),
            is_quickmix,
            quickmix_ids: list(&s["quickMixStationIds"]).iter().filter_map(scalar).collect(),
        })
    }
}

/// Stations by when they were last played, newest first; only for stations, see [`sort_stations`].
pub const LAST_PLAYED: &str = "played-desc";

pub const SORT_ORDERS: [&str; 5] = ["date-asc", "date-desc", "name-asc", "name-desc", LAST_PLAYED];

/// Sorts in place by one of the first four `SORT_ORDERS`; `key` gives an item's name and date.
fn sort_in<T>(items: &mut [T], order: &str, key: impl Fn(&T) -> (&str, i64)) {
    items.sort_by(|a, b| {
        let ((a_name, a_date), (b_name, b_date)) = (key(a), key(b));
        let ordering = if order.starts_with("name") {
            a_name.to_lowercase().cmp(&b_name.to_lowercase())
        } else {
            a_date.cmp(&b_date)
        };
        if order.ends_with("desc") {
            ordering.reverse()
        } else {
            ordering
        }
    });
}

/// Sorted copy; Shuffle (QuickMix) always stays on top. `played` holds when each station id was
/// last played; with [`LAST_PLAYED`], stations never played come after the others, by name.
pub fn sort_stations(stations: &[Station], order: &str, played: &HashMap<String, i64>) -> Vec<Station> {
    let (mut sorted, mut rest): (Vec<Station>, Vec<Station>) =
        stations.iter().cloned().partition(|station| station.is_quickmix);
    if order == LAST_PLAYED {
        rest.sort_by_cached_key(|station| {
            let time = played.get(&station.station_id).copied();
            (Reverse(time), station.name.to_lowercase())
        });
    } else {
        sort_in(&mut rest, order, |station| (&station.name, station.created));
    }
    sorted.append(&mut rest);
    sorted
}

/// The station ids Shuffle draws from; none when there is no Shuffle station.
pub fn quickmix_choice(stations: &[Station]) -> Vec<String> {
    stations
        .iter()
        .find(|station| station.is_quickmix)
        .map(|station| station.quickmix_ids.clone())
        .unwrap_or_default()
}

/// `chosen` with `station_id` turned on (added at the end if missing) or off (removed).
pub fn toggle_quickmix(chosen: &[String], station_id: &str, on: bool) -> Vec<String> {
    let mut ids: Vec<String> = chosen.iter().filter(|id| on || *id != station_id).cloned().collect();
    if on && !ids.iter().any(|id| id == station_id) {
        ids.push(station_id.to_string());
    }
    ids
}

/// Sorted copy of seeds or ratings, by title or by date added.
pub fn sort_entries(entries: &[Entry], order: &str) -> Vec<Entry> {
    let mut sorted = entries.to_vec();
    sort_in(&mut sorted, order, |entry| (entry.title(), entry.created));
    sorted
}

/// A seed of a station, or a rating given on it: a song with its artist, or (a seed only) an artist.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// The seed id or the feedback id: what removes it.
    pub id: String,
    /// Empty for an artist seed.
    pub song: String,
    pub artist: String,
    /// The token that made the seed; empty for likes and dislikes, or when Pandora leaves it out.
    pub music_token: String,
    /// When it was added, in milliseconds since the epoch; 0 when Pandora leaves it out.
    pub created: i64,
}

/// Whether a music token is already one of these seeds. An empty token never matches.
pub fn has_seed(seeds: &[Entry], music_token: &str) -> bool {
    !music_token.is_empty() && seeds.iter().any(|seed| seed.music_token == music_token)
}

impl Entry {
    fn from_api(entry: &Value, id: &str) -> Entry {
        Entry {
            id: text(entry, id),
            song: text(entry, "songName"),
            artist: text(entry, "artistName"),
            music_token: text(entry, "musicToken"),
            created: integer(&entry["dateCreated"]["time"]),
        }
    }

    /// What its row shows as the title: the song, or the artist for an artist seed.
    pub fn title(&self) -> &str {
        if self.song.is_empty() { &self.artist } else { &self.song }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct StationInfo {
    /// Songs, then artists.
    pub seeds: Vec<Entry>,
    pub likes: Vec<Entry>,
    pub dislikes: Vec<Entry>,
}

/// What "Export…" writes: the station's name, seeds and ratings as JSON, in the order given.
/// Ids, music tokens and dates are left out; an artist seed has no "song".
pub fn export_station(name: &str, info: &StationInfo) -> String {
    #[derive(Serialize)]
    struct Item<'a> {
        artist: &'a str,
        #[serde(skip_serializing_if = "str::is_empty")]
        song: &'a str,
    }
    fn items(entries: &[Entry]) -> Vec<Item<'_>> {
        entries
            .iter()
            .map(|entry| Item {
                artist: &entry.artist,
                song: &entry.song,
            })
            .collect()
    }
    #[derive(Serialize)]
    struct Export<'a> {
        name: &'a str,
        seeds: Vec<Item<'a>>,
        likes: Vec<Item<'a>>,
        dislikes: Vec<Item<'a>>,
    }
    let export = Export {
        name,
        seeds: items(&info.seeds),
        likes: items(&info.likes),
        dislikes: items(&info.dislikes),
    };
    serde_json::to_string_pretty(&export).expect("text always serializes")
}

/// A category of genre stations; each station is a name and the music token that creates it.
#[derive(Debug, Clone, PartialEq)]
pub struct Genre {
    pub name: String,
    pub stations: Vec<(String, String)>,
}

/// One login's worth of session data. It is replaced as a whole, so overlapping logins cannot mix.
#[derive(Clone)]
struct Session {
    device: &'static Device,
    is_subscriber: bool,
    partner_id: String,
    partner_token: String,
    user_id: String,
    /// `None` until the user is logged in.
    user_token: Option<String>,
    sync_time: i64,
    start_time: i64,
}

impl Session {
    fn new(device: &'static Device) -> Session {
        Session {
            device,
            is_subscriber: false,
            partner_id: String::new(),
            partner_token: String::new(),
            user_id: String::new(),
            user_token: None,
            sync_time: 0,
            start_time: 0,
        }
    }

    /// Pandora's clock, as it must be sent with every request.
    fn sync(&self, now: i64) -> i64 {
        self.sync_time + now - self.start_time
    }
}

/// Seconds since the epoch, from the system clock.
pub fn system_clock() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

/// Asynchronous Pandora client.
///
/// An expired session (error 13 or 1001) is renewed transparently, once per call, with what
/// `credentials` answers.
pub struct Pandora<T> {
    transport: T,
    credentials: Box<dyn Fn() -> Option<(String, String)>>,
    clock: Box<dyn Fn() -> i64>,
    session: RefCell<Session>,
    stations: RefCell<Vec<Station>>,
}

impl<T: Transport> Pandora<T> {
    pub fn new(
        transport: T,
        credentials: impl Fn() -> Option<(String, String)> + 'static,
        clock: impl Fn() -> i64 + 'static,
    ) -> Self {
        Pandora {
            transport,
            credentials: Box::new(credentials),
            clock: Box::new(clock),
            session: RefCell::new(Session::new(&ANDROID)),
            stations: RefCell::new(Vec::new()),
        }
    }

    // -- authentication -------------------------------------------------------------------------

    pub fn authenticated(&self) -> bool {
        self.session.borrow().user_token.is_some()
    }

    pub fn is_subscriber(&self) -> bool {
        self.session.borrow().is_subscriber
    }

    pub fn device(&self) -> &'static Device {
        self.session.borrow().device
    }

    pub fn logout(&self) {
        self.session.replace(Session::new(&ANDROID));
        self.stations.borrow_mut().clear();
    }

    /// Partner login, then user login. Subscribers are logged in a second time through the desktop
    /// partner, as Pandora requires. A failed login leaves the client logged out.
    pub async fn login(&self, username: &str, password: &str) -> Result<()> {
        self.session.replace(Session::new(&ANDROID));
        let mut session = self.sign_in(&ANDROID, username, password).await?;
        if session.is_subscriber {
            session = self.sign_in(&DESKTOP, username, password).await?;
        }
        self.session.replace(session);
        Ok(())
    }

    async fn sign_in(&self, device: &'static Device, username: &str, password: &str) -> Result<Session> {
        let malformed = || Error::new("Unreadable login response from Pandora");
        let mut session = Session::new(device);
        session.start_time = (self.clock)();
        let partner = self
            .send(
                &session,
                "auth.partnerLogin",
                json!({
                    "username": device.username,
                    "password": device.password,
                    "deviceModel": device.model,
                    "version": API_VERSION,
                    "includeUrls": true,
                }),
                false,
            )
            .await?;
        session.partner_id = scalar(&partner["partnerId"]).ok_or_else(malformed)?;
        session.partner_token = scalar(&partner["partnerAuthToken"]).ok_or_else(malformed)?;
        // Decrypted sync time: 4 bytes of garbage, then ASCII digits.
        let plain = partner["syncTime"]
            .as_str()
            .and_then(|hex| decrypt(hex, device.decrypt_key));
        let digits: String = plain
            .iter()
            .flatten()
            .skip(4)
            .filter(|byte| byte.is_ascii_digit())
            .map(|byte| *byte as char)
            .collect();
        session.sync_time = digits.parse().map_err(|_| malformed())?;

        let user = self
            .send(
                &session,
                "auth.userLogin",
                json!({
                    "loginType": "user",
                    "username": username,
                    "password": password,
                    "partnerAuthToken": session.partner_token,
                    "returnIsSubscriber": true,
                    "syncTime": session.sync((self.clock)()),
                }),
                true,
            )
            .await?;
        session.is_subscriber = user["isSubscriber"].as_bool().unwrap_or(false);
        session.user_id = scalar(&user["userId"]).ok_or_else(malformed)?;
        session.user_token = Some(scalar(&user["userAuthToken"]).ok_or_else(malformed)?);
        Ok(session)
    }

    // -- stations -------------------------------------------------------------------------------

    /// The stations as last fetched, with what was created, renamed and removed since.
    pub fn stations(&self) -> Vec<Station> {
        self.stations.borrow().clone()
    }

    pub fn station_for_id(&self, station_id: &str) -> Option<Station> {
        self.stations
            .borrow()
            .iter()
            .find(|station| station.station_id == station_id)
            .cloned()
    }

    pub async fn fetch_stations(&self) -> Result<Vec<Station>> {
        let result = self.call("user.getStationList", json!({})).await?;
        let stations: Vec<Station> = list(&result["stations"]).iter().filter_map(Station::from_api).collect();
        self.stations.replace(stations.clone());
        Ok(stations)
    }

    /// Create a station from a search result or genre station token.
    pub async fn create_station(&self, music_token: &str) -> Result<Station> {
        let result = self
            .call("station.createStation", json!({ "musicToken": music_token }))
            .await?;
        let station = Station::from_api(&result).ok_or_else(|| Error::new("Unreadable response from Pandora"))?;
        // Pandora returns the existing station if one already matches.
        if let Some(existing) = self.station_for_id(&station.station_id) {
            return Ok(existing);
        }
        self.stations.borrow_mut().push(station.clone());
        Ok(station)
    }

    pub async fn remove_station(&self, station_token: &str) -> Result<()> {
        self.call("station.deleteStation", json!({ "stationToken": station_token }))
            .await?;
        self.stations
            .borrow_mut()
            .retain(|station| station.token != station_token);
        Ok(())
    }

    pub async fn rename_station(&self, station_token: &str, name: &str) -> Result<()> {
        self.call(
            "station.renameStation",
            json!({ "stationToken": station_token, "stationName": name }),
        )
        .await?;
        for station in self
            .stations
            .borrow_mut()
            .iter_mut()
            .filter(|station| station.token == station_token)
        {
            station.name = name.to_string();
        }
        Ok(())
    }

    /// Makes Shuffle draw from `station_ids`, the whole choice.
    pub async fn set_quickmix(&self, station_ids: &[String]) -> Result<()> {
        self.call("user.setQuickMix", json!({ "quickMixStationIds": station_ids }))
            .await?;
        for station in self
            .stations
            .borrow_mut()
            .iter_mut()
            .filter(|station| station.is_quickmix)
        {
            station.quickmix_ids = station_ids.to_vec();
        }
        Ok(())
    }

    /// Fetch the next few songs of a station, in order. An item with an `adToken` is an ad, whose
    /// streams are asked for at once; an ad without them is left out, so the songs still play.
    pub async fn fetch_playlist(&self, station_token: &str) -> Result<Vec<Song>> {
        let params = json!({ "stationToken": station_token, "additionalAudioUrl": AUDIO_FORMATS });
        let result = self.call("station.getPlaylist", params).await?;
        let mut songs = Vec::new();
        for item in list(&result["items"]) {
            let song = match item["adToken"].as_str() {
                Some(token) => match self.ad_metadata(token).await {
                    Ok(ad) if !ad.url("medium").is_empty() => ad,
                    _ => continue, // an ad that cannot play is left out; the songs still play
                },
                None => Song::from_api(item),
            };
            if !song.token.is_empty() {
                songs.push(song);
            }
        }
        Ok(songs)
    }

    async fn ad_metadata(&self, token: &str) -> Result<Song> {
        let params = json!({ "adToken": token, "supportAudioAds": true, "returnAdTrackingTokens": true });
        let metadata = self.call("ad.getAdMetadata", params).await?;
        Ok(Song::ad(token, &metadata))
    }

    /// Tells Pandora that an ad on the station with `station_id` has started playing.
    pub async fn register_ad(&self, station_id: &str, tracking: &[String]) -> Result<()> {
        let params = json!({ "stationId": station_id, "adTrackingTokens": tracking });
        self.call("ad.registerAd", params).await.map(drop)
    }

    pub async fn fetch_genre_stations(&self) -> Result<Vec<Genre>> {
        let result = self.call("station.getGenreStations", json!({})).await?;
        let genre = |category: &Value| Genre {
            name: text(category, "categoryName"),
            stations: list(&category["stations"])
                .iter()
                .map(|station| (text(station, "stationName"), text(station, "stationToken")))
                .collect(),
        };
        Ok(list(&result["categories"]).iter().map(genre).collect())
    }

    pub async fn fetch_station_info(&self, station_token: &str) -> Result<StationInfo> {
        let params = json!({ "stationToken": station_token, "includeExtendedAttributes": true });
        let result = self.call("station.getStation", params).await?;
        let entries = |values: &Value, id: &str| -> Vec<Entry> {
            list(values).iter().map(|entry| Entry::from_api(entry, id)).collect()
        };
        let mut seeds = entries(&result["music"]["songs"], "seedId");
        seeds.extend(entries(&result["music"]["artists"], "seedId"));
        Ok(StationInfo {
            seeds,
            likes: entries(&result["feedback"]["thumbsUp"], "feedbackId"),
            dislikes: entries(&result["feedback"]["thumbsDown"], "feedbackId"),
        })
    }

    // -- seeds and feedback ---------------------------------------------------------------------

    /// Answers with the new seed.
    pub async fn add_seed(&self, station_token: &str, music_token: &str) -> Result<Entry> {
        let params = json!({ "stationToken": station_token, "musicToken": music_token });
        Ok(Entry::from_api(&self.call("station.addMusic", params).await?, "seedId"))
    }

    pub async fn remove_seed(&self, seed_id: &str) -> Result<()> {
        self.call("station.deleteMusic", json!({ "seedId": seed_id }))
            .await
            .map(drop)
    }

    pub async fn delete_feedback(&self, feedback_id: &str) -> Result<()> {
        self.call("station.deleteFeedback", json!({ "feedbackId": feedback_id }))
            .await
            .map(drop)
    }

    /// Like or dislike a song. The caller records the new rating on its copy of the song.
    pub async fn rate_song(&self, song: &Song, liked: bool) -> Result<()> {
        let mut params = json!({ "trackToken": song.token, "isPositive": liked });
        if let Some(station) = self.station_for_id(&song.station_id) {
            params["stationToken"] = json!(station.token);
        }
        self.call("station.addFeedback", params).await.map(drop)
    }

    /// Remove a song's rating. The API has no direct call for this, so look the feedback up by name
    /// in the song's station, then delete it.
    pub async fn delete_rating(&self, song: &Song) -> Result<()> {
        let station = self
            .station_for_id(&song.station_id)
            .ok_or_else(|| Error::new("The song's station is unknown"))?;
        let info = self.fetch_station_info(&station.token).await?;
        let rated = |entry: &&Entry| entry.song == song.title && entry.artist == song.artist;
        match info.likes.iter().chain(&info.dislikes).find(rated) {
            Some(feedback) => self.delete_feedback(&feedback.id).await,
            None => Ok(()), // nothing recorded on the server
        }
    }

    /// Ask Pandora not to play this song for a month.
    pub async fn tired_of_song(&self, track_token: &str) -> Result<()> {
        self.call("user.sleepSong", json!({ "trackToken": track_token }))
            .await
            .map(drop)
    }

    /// Bookmark the song in the user's Pandora account.
    pub async fn bookmark_song(&self, track_token: &str) -> Result<()> {
        self.call("bookmark.addSongBookmark", json!({ "trackToken": track_token }))
            .await
            .map(drop)
    }

    /// Bookmark the song's artist in the user's Pandora account.
    pub async fn bookmark_artist(&self, track_token: &str) -> Result<()> {
        self.call("bookmark.addArtistBookmark", json!({ "trackToken": track_token }))
            .await
            .map(drop)
    }

    // -- search ---------------------------------------------------------------------------------

    /// Answers with `(label, music token)` pairs, artists first.
    pub async fn search(&self, query: &str) -> Result<Vec<(String, String)>> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let result = self.call("music.search", json!({ "searchText": query })).await?;
        let artists = list(&result["artists"])
            .iter()
            .map(|a| (text(a, "artistName"), text(a, "musicToken")));
        let songs = list(&result["songs"]).iter().map(|s| {
            (
                format!("{} – {}", text(s, "songName"), text(s, "artistName")),
                text(s, "musicToken"),
            )
        });
        Ok(artists.chain(songs).collect())
    }

    // -- requests -------------------------------------------------------------------------------

    /// A call as the logged-in user. Logs in again, once, when the session is missing or expired.
    async fn call(&self, method: &str, params: Value) -> Result<Value> {
        let mut renewed = false;
        loop {
            let session = self.session.borrow().clone();
            let error = match &session.user_token {
                None => Error::coded(INVALID_AUTH_TOKEN, "Not logged in"),
                Some(token) => {
                    let mut body = params.clone();
                    body["userAuthToken"] = json!(token);
                    body["syncTime"] = json!(session.sync((self.clock)()));
                    match self.send(&session, method, body, true).await {
                        Err(error) if matches!(error.code, Some(INVALID_SYNC_TIME | INVALID_AUTH_TOKEN)) => error,
                        answer => return answer,
                    }
                }
            };
            let Some((username, password)) = (self.credentials)().filter(|_| !renewed) else {
                return Err(error);
            };
            renewed = true;
            self.login(&username, &password).await?;
        }
    }

    /// One request. The authentication in the URL is the user's once there is one, else the
    /// partner's.
    async fn send(&self, session: &Session, method: &str, body: Value, encrypted: bool) -> Result<Value> {
        let (token, user_id) = match &session.user_token {
            Some(token) => (token.as_str(), session.user_id.as_str()),
            None => (session.partner_token.as_str(), ""),
        };
        let url = format!(
            "https://{}{API_PATH}?method={method}&partner_id={}&auth_token={}&user_id={user_id}",
            session.device.host,
            quote(&session.partner_id),
            quote(token),
        );
        let mut data = body.to_string().into_bytes();
        if encrypted {
            data = encrypt(&data, session.device.encrypt_key).into_bytes();
        }
        let response = self.transport.post(&url, data).await.map_err(Error::new)?;
        let reply: Map<String, Value> =
            serde_json::from_slice(&response).map_err(|_| Error::new("Unreadable response from Pandora"))?;
        match reply.get("stat").and_then(Value::as_str) {
            Some("ok") => Ok(reply
                .get("result")
                .filter(|result| result.is_object())
                .cloned()
                .unwrap_or(json!({}))),
            Some(_) => {
                let message = reply
                    .get("message")
                    .and_then(Value::as_str)
                    .filter(|m| !m.is_empty())
                    .unwrap_or("Unknown Pandora error");
                Err(match reply.get("code").and_then(Value::as_i64) {
                    Some(code) => Error::coded(code, message),
                    None => Error::new(message),
                })
            }
            None => Err(Error::new("Unreadable response from Pandora")),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
