//! Scripting over D-Bus: the `org.hermesapp.Hermes` interface, next to the application's own on
//! its bus name. `CurrentSong` answers the song playing or paused (empty with none), `Stations`
//! the stations in the window's order, and `PlayStation` plays a station named by id or by name.
//! What each answers is decided here; the D-Bus wiring is in `main.rs`.

use std::collections::HashMap;

use crate::pandora::{Song, Station, sort_stations};

pub const PATH: &str = "/org/hermesapp/Hermes";
pub const UNKNOWN_STATION: &str = "org.hermesapp.Hermes.Error.UnknownStation";

pub const XML: &str = r#"
<node>
  <interface name="org.hermesapp.Hermes">
    <method name="CurrentSong"><arg name="song" type="a{ss}" direction="out"/></method>
    <method name="Stations"><arg name="stations" type="a(ss)" direction="out"/></method>
    <method name="PlayStation"><arg name="station" type="s" direction="in"/></method>
  </interface>
</node>
"#;

/// The answer to `CurrentSong`: title, artist, album, station name and rating; empty with no song.
pub fn song_reply(song: Option<&Song>, station: Option<&Station>) -> HashMap<String, String> {
    let Some(song) = song else { return HashMap::new() };
    let rating = match song.rating {
        1 => "liked",
        -1 => "disliked",
        _ => "none",
    };
    let station = station.map(|station| station.name.clone()).unwrap_or_default();
    [
        ("title", song.title.clone()),
        ("artist", song.artist.clone()),
        ("album", song.album.clone()),
        ("station", station),
        ("rating", rating.to_string()),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect()
}

/// The answer to `Stations`: (id, name) of each station, in the window's `order`, with `played`
/// as in [`sort_stations`].
pub fn station_list(stations: &[Station], order: &str, played: &HashMap<String, i64>) -> Vec<(String, String)> {
    sort_stations(stations, order, played)
        .into_iter()
        .map(|station| (station.station_id, station.name))
        .collect()
}

/// The station `PlayStation` asks for: the one with id `wanted`, else the one named exactly that.
pub fn find_station(stations: &[Station], wanted: &str) -> Option<Station> {
    let by_id = stations.iter().find(|station| station.station_id == wanted);
    by_id
        .or_else(|| stations.iter().find(|station| station.name == wanted))
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pandora::LAST_PLAYED;

    fn station(id: &str, name: &str, created: i64) -> Station {
        Station {
            token: format!("token {id}"),
            station_id: id.to_string(),
            name: name.to_string(),
            created,
            shared: false,
            allow_rename: false,
            is_quickmix: false,
            quickmix_ids: Vec::new(),
        }
    }

    fn reply(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn the_current_song_with_its_station_and_rating() {
        let mut song = Song {
            title: "Song".to_string(),
            artist: "Artist".to_string(),
            album: "Album".to_string(),
            rating: 1,
            ..Default::default()
        };
        let radio = station("1", "Radio", 0);
        let expected = |station: &str, rating: &str| {
            reply(&[
                ("title", "Song"),
                ("artist", "Artist"),
                ("album", "Album"),
                ("station", station),
                ("rating", rating),
            ])
        };
        assert_eq!(song_reply(Some(&song), Some(&radio)), expected("Radio", "liked"));
        song.rating = -1;
        assert_eq!(song_reply(Some(&song), Some(&radio)), expected("Radio", "disliked"));
        song.rating = 0;
        assert_eq!(song_reply(Some(&song), None), expected("", "none"));
    }

    #[test]
    fn an_ad_is_called_one() {
        let ad = Song::ad("a", &serde_json::json!({ "companyName": "Acme" }));
        let answer = song_reply(Some(&ad), None);
        assert_eq!(
            (answer["title"].as_str(), answer["artist"].as_str()),
            ("Advertisement", "Acme")
        );
    }

    #[test]
    fn no_song_is_an_empty_answer() {
        assert!(song_reply(None, Some(&station("1", "Radio", 0))).is_empty());
    }

    #[test]
    fn stations_come_in_the_window_order() {
        let stations = [station("1", "Beta", 1), station("2", "Alpha", 2)];
        let pairs = |list: &[(&str, &str)]| -> Vec<(String, String)> {
            list.iter()
                .map(|(id, name)| (id.to_string(), name.to_string()))
                .collect()
        };
        let none = HashMap::new();
        assert_eq!(
            station_list(&stations, "name-asc", &none),
            pairs(&[("2", "Alpha"), ("1", "Beta")])
        );
        assert_eq!(
            station_list(&stations, "date-asc", &none),
            pairs(&[("1", "Beta"), ("2", "Alpha")])
        );
        let played = HashMap::from([("1".to_string(), 10)]);
        assert_eq!(
            station_list(&stations, LAST_PLAYED, &played),
            pairs(&[("1", "Beta"), ("2", "Alpha")])
        );
        assert!(station_list(&[], "name-asc", &none).is_empty());
    }

    #[test]
    fn a_station_is_found_by_id_first_then_by_exact_name() {
        // "2" is the id of one station and the name of the other.
        let stations = [station("1", "2", 0), station("2", "Jazz", 0)];
        assert_eq!(find_station(&stations, "1"), Some(stations[0].clone()));
        assert_eq!(find_station(&stations, "Jazz"), Some(stations[1].clone()));
        assert_eq!(find_station(&stations, "2"), Some(stations[1].clone()));
        assert_eq!(find_station(&stations, "jazz"), None);
        assert_eq!(find_station(&stations, "Blues"), None);
        assert_eq!(find_station(&[], "1"), None);
    }
}
