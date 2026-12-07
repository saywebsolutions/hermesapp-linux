//! Preferences and saved state.
//!
//! Preferences live in `$XDG_CONFIG_HOME/hermes/config.json` and the song history in
//! `$XDG_STATE_HOME/hermes/history.json`. Both are the files the Python version wrote, read as
//! they are; its one `username` and `last_station` become a list of one account. Passwords are
//! never in these files, only in the keyring. The song playing when Hermes quit is in `$XDG_STATE_HOME/hermes/now-playing.json`,
//! and when each station was last played in `$XDG_STATE_HOME/hermes/last-played.json`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::{env, fs, io};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::pandora::Song;

/// An account that has signed in: its password is in the keyring, under its username.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Account {
    pub username: String,
    /// The station it played last; "" for none.
    pub last_station: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Values {
    /// Every account that has signed in, each once, in the order they first did.
    pub accounts: Vec<Account>,
    /// The username of the account in use; "" for none.
    pub account: String,
    /// high | medium | low
    pub quality: String,
    /// See [`crate::pandora::SORT_ORDERS`].
    pub sort: String,
    /// Desktop notification for each new song.
    pub notify: bool,
    pub volume: f64,
    /// Start the last station playing when Hermes opens; when off it is only selected.
    pub play_on_launch: bool,
    /// Pause when the screen locks, and play again on unlock if the lock paused it.
    pub pause_on_lock: bool,
    /// Block suspend while music plays; the screen may still switch off.
    pub keep_awake: bool,
    /// Skip a song heard among the last few in the history.
    pub skip_recent: bool,
    /// One of [`PROXY_KINDS`]; "none" uses the system proxy configuration.
    pub proxy_kind: String,
    pub proxy_host: String,
    pub proxy_port: Option<u16>,
    /// Send the audio through the proxy too, not only the Pandora calls.
    pub proxy_audio: bool,
    /// Keep the window above others; X11 only.
    pub always_on_top: bool,
    /// The small window that shows only the player.
    pub compact: bool,
}

impl Default for Values {
    fn default() -> Self {
        Values {
            accounts: Vec::new(),
            account: String::new(),
            quality: "medium".to_string(),
            sort: "date-asc".to_string(),
            notify: true,
            volume: 1.0,
            play_on_launch: true,
            pause_on_lock: false,
            keep_awake: false,
            skip_recent: false,
            proxy_kind: "none".to_string(),
            proxy_host: String::new(),
            proxy_port: None,
            proxy_audio: false,
            always_on_top: false,
            compact: false,
        }
    }
}

impl Values {
    /// The defaults, with every saved value of the right type over them: one bad value does not
    /// lose the others.
    fn from_saved(saved: &Value) -> Values {
        let mut values = Values::default();
        let text = |key: &str, into: &mut String| {
            if let Some(text) = saved[key].as_str() {
                *into = text.to_string();
            }
        };
        values.read_accounts(saved);
        text("quality", &mut values.quality);
        text("sort", &mut values.sort);
        values.notify = saved["notify"].as_bool().unwrap_or(values.notify);
        values.volume = saved["volume"].as_f64().unwrap_or(values.volume);
        values.play_on_launch = saved["play_on_launch"].as_bool().unwrap_or(values.play_on_launch);
        values.pause_on_lock = saved["pause_on_lock"].as_bool().unwrap_or(values.pause_on_lock);
        values.keep_awake = saved["keep_awake"].as_bool().unwrap_or(values.keep_awake);
        values.skip_recent = saved["skip_recent"].as_bool().unwrap_or(values.skip_recent);
        text("proxy_kind", &mut values.proxy_kind);
        text("proxy_host", &mut values.proxy_host);
        values.proxy_port = saved["proxy_port"]
            .as_u64()
            .and_then(|port| u16::try_from(port).ok())
            .filter(|port| *port != 0);
        values.proxy_audio = saved["proxy_audio"].as_bool().unwrap_or(values.proxy_audio);
        values.always_on_top = saved["always_on_top"].as_bool().unwrap_or(values.always_on_top);
        values.compact = saved["compact"].as_bool().unwrap_or(values.compact);
        values
    }

    /// The saved accounts: each with a username, once. Without any, the one `username` and
    /// `last_station` of older versions, in use.
    fn read_accounts(&mut self, saved: &Value) {
        let read = |entry: &Value| {
            let username = entry["username"].as_str().filter(|name| !name.is_empty())?;
            let last_station = entry["last_station"].as_str().unwrap_or_default();
            Some((username.to_string(), last_station.to_string()))
        };
        for entry in saved["accounts"].as_array().into_iter().flatten() {
            if let Some((username, last_station)) = read(entry)
                && !self.has_account(&username)
            {
                self.accounts.push(Account { username, last_station });
            }
        }
        if let Some(account) = saved["account"].as_str().filter(|name| self.has_account(name)) {
            self.account = account.to_string();
        }
        if self.accounts.is_empty()
            && let Some((username, last_station)) = read(saved)
        {
            self.account = username.clone();
            self.accounts.push(Account { username, last_station });
        }
    }

    /// Whether `username` is a saved account.
    pub fn has_account(&self, username: &str) -> bool {
        self.accounts.iter().any(|account| account.username == username)
    }

    /// The last station of the account in use; "" for none.
    pub fn last_station(&self) -> &str {
        self.accounts
            .iter()
            .find(|account| account.username == self.account)
            .map_or("", |account| &account.last_station)
    }

    /// Makes `station_id` the last station of the account in use only.
    pub fn set_last_station(&mut self, station_id: &str) {
        if let Some(account) = self
            .accounts
            .iter_mut()
            .find(|account| account.username == self.account)
        {
            account.last_station = station_id.to_string();
        }
    }

    /// Makes `username` the account in use, adding it to the list if it is not there.
    pub fn add_account(&mut self, username: &str) {
        if !self.has_account(username) {
            self.accounts.push(Account {
                username: username.to_string(),
                last_station: String::new(),
            });
        }
        self.account = username.to_string();
    }

    /// Takes `username` off the list; if it was in use, no account is.
    pub fn forget_account(&mut self, username: &str) {
        self.accounts.retain(|account| account.username != username);
        if self.account == username {
            self.account.clear();
        }
    }

    /// The saved proxy as a URI. `None` for no proxy of our own, so the system one applies; that
    /// includes a hand-edited proxy that does not pass [`proxy_uri`].
    pub fn proxy(&self) -> Option<String> {
        let port = self.proxy_port.map(|port| port.to_string()).unwrap_or_default();
        proxy_uri(&self.proxy_kind, &self.proxy_host, &port).ok().flatten()
    }

    /// The proxy for the audio: [`Values::proxy`] when "audio too" is on.
    pub fn audio_proxy(&self) -> Option<String> {
        self.proxy().filter(|_| self.proxy_audio)
    }
}

/// The values of [`Values::proxy_kind`].
pub const PROXY_KINDS: [&str; 3] = ["none", "http", "socks"];

/// The proxy URI for a kind, host and port as entered, or why they do not make one. "none" is
/// `Ok(None)`: no proxy of our own.
pub fn proxy_uri(kind: &str, host: &str, port: &str) -> Result<Option<String>, String> {
    let scheme = match kind {
        "none" => return Ok(None),
        "http" => "http",
        "socks" => "socks5",
        _ => return Err(format!("Unknown proxy kind \"{kind}\".")),
    };
    let host = host.trim();
    let host = if let Ok(address) = host.parse::<std::net::Ipv6Addr>() {
        format!("[{address}]")
    } else if host.is_empty() {
        return Err("The proxy host is empty.".to_string());
    } else if host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') {
        host.to_string()
    } else {
        return Err(
            "The proxy host may hold only letters, digits, dots and dashes, or be an IPv6 address.".to_string(),
        );
    };
    match port.trim().parse::<u16>() {
        Ok(port) if port != 0 => Ok(Some(format!("{scheme}://{host}:{port}"))),
        _ => Err("The proxy port must be a number from 1 to 65535.".to_string()),
    }
}

/// Whether a display of this GType ("GdkX11Display", ...) can keep a window above others. Only X11
/// can: Wayland gives programs no way to do it.
pub fn offers_always_on_top(display_type: &str) -> bool {
    display_type == "GdkX11Display"
}

/// The preferences, written to disk on every change.
pub struct Settings {
    path: PathBuf,
    values: RefCell<Values>,
}

impl Settings {
    /// The preferences in `path`; the defaults if it is missing or unreadable.
    pub fn load(path: PathBuf) -> Settings {
        let values = RefCell::new(Values::from_saved(&read(&path)));
        Settings { path, values }
    }

    pub fn get(&self) -> Values {
        self.values.borrow().clone()
    }

    /// Changes the preferences and saves them if anything is different. A failure to save is
    /// reported on standard error: the change still holds until the app quits.
    pub fn update(&self, change: impl FnOnce(&mut Values)) {
        let mut values = self.get();
        change(&mut values);
        if values != self.get() {
            self.values.replace(values);
            if let Err(error) = write(&self.path, &*self.values.borrow()) {
                eprintln!("hermes: cannot save {}: {error}", self.path.display());
            }
        }
    }
}

/// The saved songs, oldest entry format included; an entry that is not a song is left out.
pub fn load_history(path: &Path) -> Vec<Song> {
    let entries = match read(path) {
        Value::Array(entries) => entries,
        _ => Vec::new(),
    };
    entries
        .into_iter()
        .filter(Value::is_object)
        .filter_map(|entry| serde_json::from_value(entry).ok())
        .collect()
}

pub fn save_history(path: &Path, songs: &[Song]) -> io::Result<()> {
    write(path, &songs)
}

/// The song playing when Hermes quit, where it was in it, and on which station.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NowPlaying {
    /// The station played, not the song's own: a QuickMix song names the station it came from.
    pub station_id: String,
    pub song: Song,
    /// Seconds into the song.
    pub position: f64,
}

/// `None` leaves `null`, which reads back as nothing saved.
pub fn save_now_playing(path: &Path, now_playing: Option<&NowPlaying>) -> io::Result<()> {
    write(path, &now_playing)
}

/// What [`save_now_playing`] saved; `None` for anything unusable.
pub fn load_now_playing(path: &Path) -> Option<NowPlaying> {
    serde_json::from_value::<NowPlaying>(read(path))
        .ok()
        .filter(|saved| saved.position >= 0.0)
}

/// When each station was last played, in seconds since the epoch, by station id; empty for a
/// missing or broken file.
pub fn load_last_played(path: &Path) -> HashMap<String, i64> {
    serde_json::from_value(read(path)).unwrap_or_default()
}

pub fn save_last_played(path: &Path, played: &HashMap<String, i64>) -> io::Result<()> {
    write(path, played)
}

pub fn config_path() -> PathBuf {
    base_dir("XDG_CONFIG_HOME", ".config").join("hermes/config.json")
}

/// The folder of the history, the song playing at quit and the stations last played.
pub fn state_dir() -> PathBuf {
    base_dir("XDG_STATE_HOME", ".local/state").join("hermes")
}

/// An XDG base directory: the variable when it holds an absolute path, else its default under the
/// home directory.
pub(crate) fn base_dir(variable: &str, default: &str) -> PathBuf {
    pick_dir(
        env::var_os(variable).map(PathBuf::from),
        env::var_os("HOME").map(PathBuf::from),
        default,
    )
}

fn pick_dir(set: Option<PathBuf>, home: Option<PathBuf>, default: &str) -> PathBuf {
    set.filter(|dir| dir.is_absolute())
        .unwrap_or_else(|| home.unwrap_or_default().join(default))
}

fn read(path: &Path) -> Value {
    fs::read(path)
        .ok()
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or(Value::Null)
}

fn write(path: &Path, value: &impl Serialize) -> io::Result<()> {
    write_whole(path, &serde_json::to_vec_pretty(value)?)
}

/// Writes through a temporary file, so a crash leaves the old file or the new one, never half.
pub(crate) fn write_whole(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    fs::write(&temporary, data)?;
    fs::rename(&temporary, path)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A directory of its own for one test, removed afterwards.
    pub(crate) struct Dir(pub(crate) PathBuf);

    impl Dir {
        pub(crate) fn new(name: &str) -> Dir {
            let dir = env::temp_dir().join(format!("hermes-test-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Dir(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// What the Python version wrote (json.dump with indent=2).
    const PYTHON_CONFIG: &str = r#"{
  "username": "me@example.com",
  "quality": "high",
  "sort": "name-desc",
  "notify": false,
  "volume": 0.35,
  "last_station": "4242"
}"#;

    #[test]
    fn reads_what_the_python_version_wrote_as_one_account() {
        let dir = Dir::new("config");
        let path = dir.0.join("hermes/config.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, PYTHON_CONFIG).unwrap();
        let settings = Settings::load(path.clone());
        let expected = Values {
            accounts: vec![account("me@example.com", "4242")],
            account: "me@example.com".into(),
            quality: "high".into(),
            sort: "name-desc".into(),
            notify: false,
            volume: 0.35,
            play_on_launch: true,
            pause_on_lock: false,
            keep_awake: false,
            skip_recent: false,
            proxy_kind: "none".into(),
            proxy_host: String::new(),
            proxy_port: None,
            proxy_audio: false,
            always_on_top: false,
            compact: false,
        };
        assert_eq!(settings.get(), expected);
        assert_eq!(settings.get().last_station(), "4242");

        // A change is on disk at once, with the account in the list.
        settings.update(|values| values.set_last_station("7"));
        let saved = fs::read_to_string(&path).unwrap();
        let written = r#"{
  "accounts": [
    {
      "username": "me@example.com",
      "last_station": "7"
    }
  ],
  "account": "me@example.com",
  "quality": "high",
  "sort": "name-desc",
  "notify": false,
  "volume": 0.35,
  "play_on_launch": true,
  "pause_on_lock": false,
  "keep_awake": false,
  "skip_recent": false,
  "proxy_kind": "none",
  "proxy_host": "",
  "proxy_port": null,
  "proxy_audio": false,
  "always_on_top": false,
  "compact": false
}"#;
        assert_eq!(saved, written);
        assert!(!dir.0.join("hermes/config.json.tmp").exists());
        assert_eq!(Settings::load(path).get().last_station(), "7");
    }

    fn account(username: &str, last_station: &str) -> Account {
        Account {
            username: username.into(),
            last_station: last_station.into(),
        }
    }

    #[test]
    fn the_accounts_are_read_and_remembered() {
        let dir = Dir::new("accounts");
        let path = dir.0.join("config.json");
        let read = |content: &str| {
            fs::write(&path, content).unwrap();
            Settings::load(path.clone()).get()
        };
        // Entries without a username are left out, and a username seen before.
        let values = read(
            r#"{"accounts": [{"username": "a", "last_station": "1"}, {"username": ""}, {"last_station": "2"}, 7,
                {"username": "b", "last_station": 3}, {"username": "a", "last_station": "4"}],
                "account": "b", "username": "old", "last_station": "9"}"#,
        );
        assert_eq!(values.accounts, [account("a", "1"), account("b", "")]);
        assert_eq!(values.account, "b");
        // The account in use must be on the list.
        let values = read(r#"{"accounts": [{"username": "a"}], "account": "c"}"#);
        assert_eq!(
            (values.accounts, values.account),
            (vec![account("a", "")], String::new())
        );
        // Without usable accounts, the old username is the one; without either, none.
        let values = read(r#"{"accounts": [{"username": ""}], "account": "", "username": "old"}"#);
        assert_eq!(
            (values.accounts, values.account),
            (vec![account("old", "")], "old".into())
        );
        for nothing in [r#"{"username": ""}"#, r#"{"username": 5, "last_station": "1"}"#, "{}"] {
            let values = read(nothing);
            assert_eq!((values.accounts, values.account), (vec![], String::new()), "{nothing}");
        }

        let settings = Settings::load(dir.0.join("saved.json"));
        settings.update(|values| {
            values.add_account("a");
            values.add_account("b");
        });
        let values = Settings::load(dir.0.join("saved.json")).get();
        assert_eq!(
            (values.accounts, values.account),
            (vec![account("a", ""), account("b", "")], "b".into())
        );
    }

    #[test]
    fn adding_an_account_makes_it_the_one_in_use_once() {
        let mut values = Values::default();
        values.add_account("a");
        values.set_last_station("1");
        values.add_account("b");
        assert_eq!(values.accounts, [account("a", "1"), account("b", "")]);
        assert_eq!(values.account, "b");
        values.add_account("a");
        assert_eq!(values.accounts, [account("a", "1"), account("b", "")]);
        assert_eq!(values.account, "a");
        assert!(values.has_account("b"));
        assert!(!values.has_account("c"));
    }

    #[test]
    fn each_account_has_its_own_last_station() {
        let mut values = Values::default();
        values.set_last_station("1"); // no account in use: nowhere to keep it
        assert_eq!(values.last_station(), "");
        assert!(values.accounts.is_empty());
        values.add_account("a");
        values.set_last_station("1");
        values.add_account("b");
        assert_eq!(values.last_station(), "");
        values.set_last_station("2");
        assert_eq!(values.last_station(), "2");
        assert_eq!(values.accounts, [account("a", "1"), account("b", "2")]);
        values.account.clear();
        assert_eq!(values.last_station(), "");
    }

    #[test]
    fn forgetting_an_account_leaves_the_others() {
        let mut values = Values::default();
        values.add_account("a");
        values.add_account("b");
        values.forget_account("a");
        assert_eq!(
            (values.accounts.clone(), values.account.as_str()),
            (vec![account("b", "")], "b")
        );
        values.add_account("a");
        values.forget_account("a");
        assert_eq!(
            (values.accounts.clone(), values.account.as_str()),
            (vec![account("b", "")], "")
        );
    }

    #[test]
    fn nothing_is_written_when_nothing_changes() {
        let dir = Dir::new("unchanged");
        let path = dir.0.join("deep/down/config.json");
        let settings = Settings::load(path.clone());
        assert_eq!(settings.get(), Values::default());
        settings.update(|values| values.volume = 1.0);
        assert!(!path.exists());
        settings.update(|values| values.volume = 0.5);
        assert_eq!(Settings::load(path).get().volume, 0.5); // the folders were made
    }

    #[test]
    fn a_bad_value_does_not_lose_the_others() {
        let dir = Dir::new("bad");
        let path = dir.0.join("config.json");
        let read = |content: &str| {
            fs::write(&path, content).unwrap();
            Settings::load(path.clone()).get()
        };
        let values = read(
            r#"{"username": 5, "accounts": {"username": "a"}, "account": "a", "quality": "low", "notify": "yes", "volume": 1, "play_on_launch": "no", "pause_on_lock": 1, "keep_awake": 1, "skip_recent": "yes", "future": true,
                "proxy_kind": 1, "proxy_host": ["h"], "proxy_port": "8080", "proxy_audio": "on", "always_on_top": "yes", "compact": "yes"}"#,
        );
        let expected = Values {
            quality: "low".into(),
            ..Values::default()
        };
        assert_eq!(values, expected);
        for garbage in ["", "not json", "[1, 2]", "null"] {
            assert_eq!(read(garbage), Values::default(), "{garbage}");
        }
    }

    #[test]
    fn play_on_launch_is_on_by_default_and_remembered() {
        assert!(Values::default().play_on_launch);
        let dir = Dir::new("launch");
        let path = dir.0.join("config.json");
        Settings::load(path.clone()).update(|values| values.play_on_launch = false);
        assert!(!Settings::load(path).get().play_on_launch);
    }

    #[test]
    fn pause_on_lock_is_off_by_default_and_remembered() {
        assert!(!Values::default().pause_on_lock);
        let dir = Dir::new("lock");
        let path = dir.0.join("config.json");
        Settings::load(path.clone()).update(|values| values.pause_on_lock = true);
        assert!(Settings::load(path).get().pause_on_lock);
    }

    #[test]
    fn keep_awake_is_off_by_default_and_remembered() {
        assert!(!Values::default().keep_awake);
        let dir = Dir::new("awake");
        let path = dir.0.join("config.json");
        Settings::load(path.clone()).update(|values| values.keep_awake = true);
        assert!(Settings::load(path).get().keep_awake);
    }

    #[test]
    fn skip_recent_is_off_by_default_and_remembered() {
        assert!(!Values::default().skip_recent);
        let dir = Dir::new("skip-recent");
        let path = dir.0.join("config.json");
        Settings::load(path.clone()).update(|values| values.skip_recent = true);
        assert!(Settings::load(path).get().skip_recent);
    }

    #[test]
    fn always_on_top_is_off_by_default_and_remembered() {
        assert!(!Values::default().always_on_top);
        let dir = Dir::new("on-top");
        let path = dir.0.join("config.json");
        fs::write(&path, r#"{"quality": "low"}"#).unwrap();
        assert!(!Settings::load(path.clone()).get().always_on_top);
        Settings::load(path.clone()).update(|values| values.always_on_top = true);
        assert!(Settings::load(path).get().always_on_top);
    }

    #[test]
    fn compact_is_off_by_default_and_remembered() {
        assert!(!Values::default().compact);
        let dir = Dir::new("compact");
        let path = dir.0.join("config.json");
        fs::write(&path, r#"{"quality": "low"}"#).unwrap();
        assert!(!Settings::load(path.clone()).get().compact);
        Settings::load(path.clone()).update(|values| values.compact = true);
        assert!(Settings::load(path).get().compact);
    }

    #[test]
    fn offers_always_on_top_only_on_x11() {
        assert!(offers_always_on_top("GdkX11Display"));
        for other in ["GdkWaylandDisplay", "GdkBroadwayDisplay", ""] {
            assert!(!offers_always_on_top(other), "{other}");
        }
    }

    #[test]
    fn the_proxy_is_read_and_remembered() {
        let dir = Dir::new("proxy");
        let path = dir.0.join("config.json");
        let read = |content: &str| {
            fs::write(&path, content).unwrap();
            Settings::load(path.clone()).get()
        };
        let values = read(
            r#"{"quality": "low", "proxy_kind": "socks", "proxy_host": "p.example", "proxy_port": 1080, "proxy_audio": true}"#,
        );
        assert_eq!(values.quality, "low");
        assert_eq!(values.proxy(), Some("socks5://p.example:1080".to_string()));
        assert_eq!(values.audio_proxy(), values.proxy());
        // A port out of range is no port.
        for port in ["0", "65536", "-1", "80.5"] {
            let values = read(&format!(r#"{{"proxy_port": {port}}}"#));
            assert_eq!(values.proxy_port, None, "{port}");
        }
        assert_eq!(read(r#"{"proxy_port": 65535}"#).proxy_port, Some(65535));
        assert_eq!(read(r#"{"proxy_port": 1}"#).proxy_port, Some(1));

        let settings = Settings::load(dir.0.join("saved.json"));
        settings.update(|values| {
            values.proxy_kind = "http".into();
            values.proxy_host = "10.0.0.1".into();
            values.proxy_port = Some(3128);
        });
        let values = Settings::load(dir.0.join("saved.json")).get();
        assert_eq!(values.proxy(), Some("http://10.0.0.1:3128".to_string()));
        // Audio goes through it only when asked.
        assert_eq!(values.audio_proxy(), None);
    }

    #[test]
    fn a_proxy_that_does_not_check_out_is_no_proxy() {
        let values = Values {
            proxy_kind: "http".into(),
            proxy_host: "bad host".into(),
            proxy_port: Some(8080),
            proxy_audio: true,
            ..Values::default()
        };
        assert_eq!(values.proxy(), None);
        assert_eq!(values.audio_proxy(), None);
        let values = Values {
            proxy_host: "ok".into(),
            proxy_port: None,
            ..values
        };
        assert_eq!(values.proxy(), None);
        assert_eq!(Values::default().proxy(), None);
    }

    #[test]
    fn proxy_uris() {
        let uri = |kind, host, port| proxy_uri(kind, host, port);
        assert_eq!(uri("none", "", ""), Ok(None));
        assert_eq!(uri("none", "bad host", "x"), Ok(None));
        assert_eq!(
            uri("http", " proxy.example.com ", " 8080 "),
            Ok(Some("http://proxy.example.com:8080".into()))
        );
        assert_eq!(
            uri("socks", "127.0.0.1", "1080"),
            Ok(Some("socks5://127.0.0.1:1080".into()))
        );
        assert_eq!(uri("http", "my-proxy", "1"), Ok(Some("http://my-proxy:1".into())));
        assert_eq!(uri("socks", "::1", "65535"), Ok(Some("socks5://[::1]:65535".into())));
        assert_eq!(uri("http", "fe80::1", "80"), Ok(Some("http://[fe80::1]:80".into())));

        let error = |kind, host, port| uri(kind, host, port).unwrap_err();
        assert_eq!(error("ftp", "h", "1"), "Unknown proxy kind \"ftp\".");
        for host in ["", "  "] {
            assert_eq!(error("http", host, "8080"), "The proxy host is empty.", "{host:?}");
        }
        for host in ["a b", "a/b", "http://a", "a:80", "[::1]", "ä.example", "a_b"] {
            assert!(
                error("socks", host, "8080").starts_with("The proxy host may hold only"),
                "{host}"
            );
        }
        for port in ["", " ", "x", "8o", "0", "65536", "-1", "80.0"] {
            assert_eq!(
                error("http", "h", port),
                "The proxy port must be a number from 1 to 65535.",
                "{port:?}"
            );
        }
    }

    #[test]
    fn history_round_trip() {
        let dir = Dir::new("history");
        let path = dir.0.join("hermes/history.json");
        assert_eq!(load_history(&path), []);
        let songs = [
            Song {
                token: "a".into(),
                title: "Ä".into(),
                rating: 1,
                play_date: 1764000000.25,
                ..Default::default()
            },
            Song {
                token: "b".into(),
                ..Default::default()
            },
        ];
        save_history(&path, &songs).unwrap();
        assert_eq!(load_history(&path), songs);

        // Entries that are not songs are left out; the rest is kept.
        fs::write(
            &path,
            r#"[{"token": "a", "album": "L"}, 7, [], "x", {"rating": "wrong"}, {"token": "b", "new": 1}]"#,
        )
        .unwrap();
        let tokens: Vec<String> = load_history(&path).into_iter().map(|song| song.token).collect();
        assert_eq!(tokens, ["a", "b"]);
        fs::write(&path, r#"{"token": "a"}"#).unwrap();
        assert_eq!(load_history(&path), []);
    }

    #[test]
    fn now_playing_round_trip() {
        let dir = Dir::new("now-playing");
        let path = dir.0.join("hermes/now-playing.json");
        assert_eq!(load_now_playing(&path), None);
        let saved = NowPlaying {
            station_id: "42".into(),
            song: Song {
                token: "a".into(),
                med_url: "https://example.com/a".into(),
                ..Default::default()
            },
            position: 61.5,
        };
        save_now_playing(&path, Some(&saved)).unwrap();
        assert_eq!(load_now_playing(&path), Some(saved.clone()));
        let start = NowPlaying { position: 0.0, ..saved };
        save_now_playing(&path, Some(&start)).unwrap();
        assert_eq!(load_now_playing(&path), Some(start));

        // Saving nothing leaves nothing usable.
        save_now_playing(&path, None).unwrap();
        assert_eq!(load_now_playing(&path), None);
    }

    #[test]
    fn unusable_now_playing_is_nothing_saved() {
        let dir = Dir::new("now-playing-bad");
        let path = dir.0.join("now-playing.json");
        for content in [
            "",
            "not json",
            "null",
            "[]",
            r#"{"station_id": "1", "song": {}, "position": "12"}"#,
            r#"{"station_id": "1", "song": 7, "position": 12}"#,
            r#"{"station_id": 1, "song": {}, "position": 12}"#,
            r#"{"song": {}, "position": 12}"#,
            r#"{"station_id": "1", "song": {}, "position": -1}"#,
        ] {
            fs::write(&path, content).unwrap();
            assert_eq!(load_now_playing(&path), None, "{content}");
        }
        fs::write(&path, r#"{"station_id": "1", "song": {}, "position": 12}"#).unwrap();
        assert_eq!(load_now_playing(&path).map(|saved| saved.position), Some(12.0));
    }

    #[test]
    fn last_played_round_trip() {
        let dir = Dir::new("last-played");
        let path = dir.0.join("hermes/last-played.json");
        assert_eq!(load_last_played(&path), HashMap::new());
        let played = HashMap::from([("1".to_string(), 1764000000), ("2".to_string(), 7)]);
        save_last_played(&path, &played).unwrap();
        assert_eq!(load_last_played(&path), played);

        for broken in ["", "not json", "null", "[]", r#"{"1": "soon"}"#, r#"{"1": 1.5}"#] {
            fs::write(&path, broken).unwrap();
            assert_eq!(load_last_played(&path), HashMap::new(), "{broken}");
        }
    }

    #[test]
    fn base_directories() {
        let home = || Some(PathBuf::from("/home/me"));
        assert_eq!(pick_dir(None, home(), ".config"), PathBuf::from("/home/me/.config"));
        assert_eq!(pick_dir(Some("/x/y".into()), home(), ".config"), PathBuf::from("/x/y"));
        // The specification says to ignore a relative path.
        assert_eq!(
            pick_dir(Some("relative".into()), home(), ".local/state"),
            PathBuf::from("/home/me/.local/state")
        );
        assert!(config_path().ends_with("hermes/config.json"));
        assert!(state_dir().ends_with("hermes"));
    }
}
