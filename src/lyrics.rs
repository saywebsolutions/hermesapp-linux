//! Song lyrics from [LRCLIB](https://lrclib.net), a free service that needs no key or account. Only
//! the artist, the title and the album of the song asked for are sent.
//!
//! No GTK dependency: the request goes through a [`Fetch`], so tests can answer it themselves.

use serde_json::Value;

use crate::pandora::{Song, quote};

const SEARCH_URL: &str = "https://lrclib.net/api/search";

/// How a GET request is made: the body at `url`, or a readable reason.
pub trait Fetch {
    fn get(&self, url: &str) -> impl Future<Output = Result<Vec<u8>, String>>;
}

/// The LRCLIB search for `song`: its artist, title and album, nothing else.
pub fn search_url(song: &Song) -> String {
    format!(
        "{SEARCH_URL}?artist_name={}&track_name={}&album_name={}",
        quote(&song.artist),
        quote(&song.title),
        quote(&song.album)
    )
}

/// The lyrics in a search answer: the plain lyrics of the first result that has some, or `None`
/// (for example an instrumental). An answer that is not a JSON list is an error.
pub fn read(body: &[u8]) -> Result<Option<String>, String> {
    let results: Vec<Value> = serde_json::from_slice(body).map_err(|_| "Unreadable answer from LRCLIB".to_string())?;
    Ok(results
        .iter()
        .filter_map(|result| result["plainLyrics"].as_str())
        .find(|lyrics| !lyrics.is_empty())
        .map(str::to_string))
}

/// Looks up the lyrics of `song`.
pub async fn lookup(http: &impl Fetch, song: &Song) -> Result<Option<String>, String> {
    read(&http.get(&search_url(song)).await?)
}

/// What the lyrics dialog shows for the answer of [`lookup`].
pub fn shown(answer: Result<Option<String>, String>) -> String {
    match answer {
        Ok(Some(lyrics)) => lyrics,
        Ok(None) => "No lyrics found for this song.".to_string(),
        Err(reason) => format!("Could not look up lyrics: {reason}"),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    use super::*;

    /// A stand-in for LRCLIB: answers every request with `answer` and keeps the URLs asked for.
    struct FakeServer {
        answer: Result<&'static str, &'static str>,
        urls: RefCell<Vec<String>>,
    }

    impl Fetch for FakeServer {
        async fn get(&self, url: &str) -> Result<Vec<u8>, String> {
            self.urls.borrow_mut().push(url.to_string());
            self.answer.map(|body| body.as_bytes().to_vec()).map_err(str::to_string)
        }
    }

    fn song() -> Song {
        Song {
            title: "Café & Bar".to_string(),
            artist: "Sigur Rós".to_string(),
            album: "Ágætis byrjun".to_string(),
            ..Song::default()
        }
    }

    /// What the dialog shows when the server answers `answer`, and the URLs it was asked for.
    fn look_up(answer: Result<&'static str, &'static str>) -> (String, Vec<String>) {
        let server = FakeServer {
            answer,
            urls: RefCell::default(),
        };
        let Poll::Ready(result) = pin!(lookup(&server, &song())).poll(&mut Context::from_waker(Waker::noop())) else {
            panic!("the fake server never makes a call wait");
        };
        (shown(result), server.urls.take())
    }

    #[test]
    fn the_url_holds_only_artist_title_and_album_encoded() {
        assert_eq!(
            search_url(&song()),
            "https://lrclib.net/api/search?artist_name=Sigur%20R%C3%B3s\
             &track_name=Caf%C3%A9%20%26%20Bar&album_name=%C3%81g%C3%A6tis%20byrjun"
        );
    }

    #[test]
    fn the_first_result_with_lyrics_is_shown() {
        let body = r#"[{"plainLyrics":null},{"plainLyrics":""},{"plainLyrics":"Line one\nLine two"},
            {"plainLyrics":"Other"}]"#;
        let (text, urls) = look_up(Ok(body));
        assert_eq!(text, "Line one\nLine two");
        assert_eq!(urls, [search_url(&song())]);
    }

    #[test]
    fn no_results_or_only_empty_lyrics_is_not_found() {
        for body in [
            "[]",
            r#"[{"plainLyrics":null,"instrumental":true},{"plainLyrics":""},{}]"#,
        ] {
            assert_eq!(look_up(Ok(body)).0, "No lyrics found for this song.", "{body}");
        }
    }

    #[test]
    fn a_broken_answer_is_a_failed_lookup() {
        for body in ["<html>", r#"{"plainLyrics":"Not a list"}"#] {
            assert_eq!(
                look_up(Ok(body)).0,
                "Could not look up lyrics: Unreadable answer from LRCLIB",
                "{body}"
            );
        }
    }

    #[test]
    fn a_network_or_http_error_is_a_failed_lookup_with_the_reason() {
        let (text, urls) = look_up(Err("Server answered HTTP 500"));
        assert_eq!(text, "Could not look up lyrics: Server answered HTTP 500");
        assert_eq!(urls.len(), 1);
    }
}
