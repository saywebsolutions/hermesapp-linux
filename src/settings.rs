//! Preferences and saved state.
//!
//! Preferences live in `$XDG_CONFIG_HOME/hermes/config.json` and the song history in
//! `$XDG_STATE_HOME/hermes/history.json`. Both are the files the Python version wrote, read as
//! they are. The song playing when Hermes quit is in `$XDG_STATE_HOME/hermes/now-playing.json`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::{env, fs, io};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::pandora::Song;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Values {
    pub username: String,
    /// high | medium | low
    pub quality: String,
    /// See [`crate::pandora::SORT_ORDERS`].
    pub sort: String,
    /// Desktop notification for each new song.
    pub notify: bool,
    pub volume: f64,
    pub last_station: String,
    /// Start the last station playing when Hermes opens; when off it is only selected.
    pub play_on_launch: bool,
    /// Pause when the screen locks, and play again on unlock if the lock paused it.
    pub pause_on_lock: bool,
}

impl Default for Values {
    fn default() -> Self {
        Values {
            username: String::new(),
            quality: "medium".to_string(),
            sort: "date-asc".to_string(),
            notify: true,
            volume: 1.0,
            last_station: String::new(),
            play_on_launch: true,
            pause_on_lock: false,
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
        text("username", &mut values.username);
        text("quality", &mut values.quality);
        text("sort", &mut values.sort);
        text("last_station", &mut values.last_station);
        values.notify = saved["notify"].as_bool().unwrap_or(values.notify);
        values.volume = saved["volume"].as_f64().unwrap_or(values.volume);
        values.play_on_launch = saved["play_on_launch"].as_bool().unwrap_or(values.play_on_launch);
        values.pause_on_lock = saved["pause_on_lock"].as_bool().unwrap_or(values.pause_on_lock);
        values
    }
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

pub fn config_path() -> PathBuf {
    base_dir("XDG_CONFIG_HOME", ".config").join("hermes/config.json")
}

/// The folder of the history and the song playing at quit.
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

/// Writes through a temporary file, so a crash leaves the old file or the new one, never half.
fn write(path: &Path, value: &impl Serialize) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    fs::write(&temporary, serde_json::to_vec_pretty(value)?)?;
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
    fn reads_what_the_python_version_wrote_and_writes_the_same() {
        let dir = Dir::new("config");
        let path = dir.0.join("hermes/config.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, PYTHON_CONFIG).unwrap();
        let settings = Settings::load(path.clone());
        let expected = Values {
            username: "me@example.com".into(),
            quality: "high".into(),
            sort: "name-desc".into(),
            notify: false,
            volume: 0.35,
            last_station: "4242".into(),
            play_on_launch: true,
            pause_on_lock: false,
        };
        assert_eq!(settings.get(), expected);

        // A change is on disk at once, in the same layout.
        settings.update(|values| values.last_station = "7".into());
        let saved = fs::read_to_string(&path).unwrap();
        let written = PYTHON_CONFIG.replace(
            "\"4242\"\n}",
            "\"7\",\n  \"play_on_launch\": true,\n  \"pause_on_lock\": false\n}",
        );
        assert_eq!(saved, written);
        assert!(!dir.0.join("hermes/config.json.tmp").exists());
        assert_eq!(Settings::load(path).get().last_station, "7");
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
            r#"{"username": 5, "quality": "low", "notify": "yes", "volume": 1, "play_on_launch": "no", "pause_on_lock": 1, "future": true}"#,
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
