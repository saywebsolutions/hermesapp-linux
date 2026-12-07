//! The rules behind the volume and station shortcuts, the song notification, the song link, the
//! screen lock, the suspend block, the compact window and the account line of the main menu.

use crate::pandora::{Song, Station};

/// How much one step (a shortcut, a turn of the tray's scroll wheel) changes the volume.
pub const VOLUME_STEP: f64 = 0.05;

/// The volume one step up or down from `volume`, kept between 0.0 and 1.0.
pub fn step_volume(volume: f64, up: bool) -> f64 {
    let step = if up { VOLUME_STEP } else { -VOLUME_STEP };
    (volume + step).clamp(0.0, 1.0)
}

/// Mute or unmute: the new volume, and the level to remember for the next unmute. Above silence
/// it mutes and remembers the level; at silence it goes back to the remembered level, or to full.
pub fn mute(volume: f64, remembered: Option<f64>) -> (f64, Option<f64>) {
    if volume > 0.0 {
        (0.0, Some(volume))
    } else {
        (remembered.unwrap_or(1.0), None)
    }
}

/// The station after (`forward`) or before the playing one in `shown`, the list as it is shown.
/// Without a playing station in the list, the first or the last. Nothing past either end.
pub fn neighbour<'a>(shown: &'a [Station], playing: Option<&str>, forward: bool) -> Option<&'a Station> {
    let index = playing.and_then(|token| shown.iter().position(|station| station.token == token));
    match (index, forward) {
        (None, true) => shown.first(),
        (None, false) => shown.last(),
        (Some(index), true) => shown.get(index + 1),
        (Some(index), false) => index.checked_sub(1).and_then(|index| shown.get(index)),
    }
}

/// The title and body of the song notification: the song, then artist and album, and whether it is
/// liked.
pub fn notification(song: &Song) -> (String, String) {
    let mut body = format!("{} — {}", song.artist, song.album);
    if song.rating == 1 {
        body.push_str("\n♥ Liked");
    }
    (song.title.clone(), body)
}

/// The link to the song on Pandora, to copy; none when Pandora gave none.
pub fn link(song: &Song) -> Option<&str> {
    Some(song.title_url.as_str()).filter(|url| !url.is_empty())
}

/// What to do when the screen locks (`locked`) or unlocks, with pausing on lock switched on
/// (`enabled`) or off: the playing state to set (`Some(false)` pauses, `Some(true)` plays, `None`
/// does nothing), and the new mark of whether the lock paused the music. Only music the lock
/// paused plays again on unlock, and the mark is cleared once it is used.
pub fn screen_lock(locked: bool, enabled: bool, playing: bool, paused_by_lock: bool) -> (Option<bool>, bool) {
    if locked {
        if enabled && playing {
            (Some(false), true)
        } else {
            (None, paused_by_lock)
        }
    } else if enabled && paused_by_lock {
        (Some(true), false)
    } else {
        (None, false)
    }
}

/// Whether to ask the desktop not to suspend (`Some(true)`), take that back (`Some(false)`) or do
/// nothing (`None`). The block is wanted while music plays with the setting on (`enabled`), and
/// not once Hermes is quitting; `inhibited` says whether it is held now.
pub fn keep_awake(enabled: bool, playing: bool, quitting: bool, inhibited: bool) -> Option<bool> {
    let want = enabled && playing && !quitting;
    (want != inhibited).then_some(want)
}

/// The window's size when it opens, and when compact mode ends with no size to go back to.
pub const FULL_SIZE: (i32, i32) = (880, 660);
/// The window's size in compact mode.
pub const COMPACT_SIZE: (i32, i32) = (360, 400);

/// What the window shows.
#[derive(Debug, PartialEq)]
pub struct Layout {
    /// The station and history sidebar, and its toggle button.
    pub sidebar: bool,
    /// The album line, the progress bar and the time.
    pub details: bool,
    /// The width and height of the album art.
    pub art_size: i32,
}

/// What the window shows in compact mode, or in the full window.
pub fn layout(compact: bool) -> Layout {
    if compact {
        Layout {
            sidebar: false,
            details: false,
            art_size: 128,
        }
    } else {
        Layout {
            sidebar: true,
            details: true,
            art_size: 256,
        }
    }
}

/// The window's size in compact mode, or out of it: the size it had `before`, or the full size.
pub fn window_size(compact: bool, before: Option<(i32, i32)>) -> (i32, i32) {
    if compact {
        COMPACT_SIZE
    } else {
        before.unwrap_or(FULL_SIZE)
    }
}

/// The account line of the main menu: the signed-in user name, and whether the account is a
/// subscriber, as Pandora said at sign-in.
pub fn account(username: &str, subscriber: bool) -> String {
    let kind = if subscriber { "Subscriber" } else { "Free account" };
    format!("{username} · {kind}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn a_volume_step_is_a_twentieth() {
        assert!(close(step_volume(0.5, true), 0.55));
        assert!(close(step_volume(0.5, false), 0.45));
    }

    #[test]
    fn the_volume_stays_between_silence_and_full() {
        assert_eq!(step_volume(1.0, true), 1.0);
        assert_eq!(step_volume(0.0, false), 0.0);
        assert_eq!(step_volume(0.98, true), 1.0);
        assert_eq!(step_volume(0.02, false), 0.0);
    }

    #[test]
    fn mute_remembers_the_level_and_unmute_brings_it_back() {
        assert_eq!(mute(0.4, None), (0.0, Some(0.4)));
        assert_eq!(mute(0.4, Some(0.7)), (0.0, Some(0.4)));
        assert_eq!(mute(0.0, Some(0.4)), (0.4, None));
    }

    #[test]
    fn unmute_without_a_remembered_level_is_full_volume() {
        assert_eq!(mute(0.0, None), (1.0, None));
    }

    fn stations(tokens: &[&str]) -> Vec<Station> {
        tokens
            .iter()
            .map(|token| Station {
                token: token.to_string(),
                station_id: String::new(),
                name: token.to_string(),
                created: 0,
                shared: false,
                allow_rename: true,
                is_quickmix: false,
                quickmix_ids: Vec::new(),
            })
            .collect()
    }

    fn token(station: Option<&Station>) -> Option<&str> {
        station.map(|station| station.token.as_str())
    }

    #[test]
    fn next_and_previous_are_the_neighbours_in_the_list() {
        let shown = stations(&["a", "b", "c"]);
        assert_eq!(token(neighbour(&shown, Some("b"), true)), Some("c"));
        assert_eq!(token(neighbour(&shown, Some("b"), false)), Some("a"));
    }

    #[test]
    fn nothing_past_either_end() {
        let shown = stations(&["a", "b", "c"]);
        assert_eq!(token(neighbour(&shown, Some("c"), true)), None);
        assert_eq!(token(neighbour(&shown, Some("a"), false)), None);
    }

    #[test]
    fn without_a_playing_station_in_the_list_the_first_or_the_last() {
        let shown = stations(&["a", "b", "c"]);
        for playing in [None, Some("x")] {
            assert_eq!(token(neighbour(&shown, playing, true)), Some("a"));
            assert_eq!(token(neighbour(&shown, playing, false)), Some("c"));
        }
    }

    #[test]
    fn an_empty_list_gives_nothing() {
        for playing in [None, Some("a")] {
            assert_eq!(token(neighbour(&[], playing, true)), None);
            assert_eq!(token(neighbour(&[], playing, false)), None);
        }
    }

    fn song(rating: i64) -> Song {
        Song {
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            rating,
            ..Song::default()
        }
    }

    #[test]
    fn a_notification_names_the_song_artist_and_album() {
        for rating in [0, -1, 2] {
            assert_eq!(notification(&song(rating)), ("Song".into(), "Artist — Album".into()));
        }
    }

    #[test]
    fn a_notification_says_when_the_song_is_liked() {
        assert_eq!(
            notification(&song(1)),
            ("Song".into(), "Artist — Album\n♥ Liked".into())
        );
    }

    #[test]
    fn a_song_with_a_link_gives_that_link() {
        let song = Song {
            title_url: "https://www.pandora.com/song".into(),
            ..Song::default()
        };
        assert_eq!(link(&song), Some("https://www.pandora.com/song"));
    }

    #[test]
    fn a_song_without_a_link_gives_none() {
        assert_eq!(link(&Song::default()), None);
    }

    #[test]
    fn the_lock_pauses_playing_music_and_the_unlock_plays_it_again() {
        assert_eq!(screen_lock(true, true, true, false), (Some(false), true));
        assert_eq!(screen_lock(false, true, false, true), (Some(true), false));
    }

    #[test]
    fn music_paused_before_the_lock_stays_paused() {
        assert_eq!(screen_lock(true, true, false, false), (None, false));
        assert_eq!(screen_lock(false, true, false, false), (None, false));
    }

    #[test]
    fn with_the_setting_off_the_lock_and_unlock_do_nothing() {
        assert_eq!(screen_lock(true, false, true, false), (None, false));
        assert_eq!(screen_lock(false, false, false, true), (None, false));
    }

    #[test]
    fn a_second_unlock_does_not_play() {
        let (_, mark) = screen_lock(false, true, false, true);
        assert_eq!(screen_lock(false, true, false, mark), (None, false));
    }

    #[test]
    fn a_repeated_lock_keeps_the_mark() {
        assert_eq!(screen_lock(true, true, false, true), (None, true));
    }

    #[test]
    fn playing_with_the_setting_on_asks_for_the_block() {
        assert_eq!(keep_awake(true, true, false, false), Some(true));
    }

    #[test]
    fn paused_or_stopped_releases_the_block() {
        assert_eq!(keep_awake(true, false, false, true), Some(false));
    }

    #[test]
    fn with_the_setting_off_nothing_is_asked_and_a_block_is_released() {
        assert_eq!(keep_awake(false, true, false, false), None);
        assert_eq!(keep_awake(false, true, false, true), Some(false));
    }

    #[test]
    fn quitting_releases_the_block() {
        assert_eq!(keep_awake(true, true, true, true), Some(false));
        assert_eq!(keep_awake(true, true, true, false), None);
    }

    #[test]
    fn nothing_changes_nothing_is_done() {
        assert_eq!(keep_awake(true, true, false, true), None);
        assert_eq!(keep_awake(true, false, false, false), None);
    }

    #[test]
    fn compact_mode_shows_only_the_player_with_smaller_art() {
        assert_eq!(
            layout(false),
            Layout {
                sidebar: true,
                details: true,
                art_size: 256
            }
        );
        assert_eq!(
            layout(true),
            Layout {
                sidebar: false,
                details: false,
                art_size: 128
            }
        );
    }

    #[test]
    fn compact_mode_makes_the_window_small_and_gives_back_its_size() {
        assert_eq!(window_size(true, Some((1000, 800))), (360, 400));
        assert_eq!(window_size(false, Some((1000, 800))), (1000, 800));
        assert_eq!(window_size(false, None), (880, 660));
    }

    #[test]
    fn the_account_line_names_the_user_and_the_kind_of_account() {
        assert_eq!(account("me@example.com", true), "me@example.com · Subscriber");
        assert_eq!(account("me@example.com", false), "me@example.com · Free account");
    }
}
