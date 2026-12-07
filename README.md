# Hermes for Linux

A [Pandora](https://www.pandora.com/) client for the Linux desktop: an
unofficial port of [Hermes](https://github.com/HermesApp/Hermes), the macOS
Pandora client. Not affiliated with or endorsed by Pandora.

Written in Rust with GTK 4, libadwaita and GStreamer. Pandora itself only
works from the United States, and you need a Pandora account.

## Download

Each [release](https://github.com/saywebsolutions/hermesapp-linux/releases)
has a build for x86_64 Linux, made on Ubuntu 24.04. It runs on Ubuntu 24.04
or newer, and on other systems whose libraries are at least as new. It
needs (Debian/Ubuntu names):

    sudo apt install libgtk-4-1 libadwaita-1-0 libsoup-3.0-0 libsecret-1-0 \
        gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-libav

Download `hermes-<version>-linux-x86_64.tar.gz` and `SHA256SUMS` into one
folder, then check and unpack it:

    sha256sum -c SHA256SUMS
    tar -xzf hermes-*-linux-x86_64.tar.gz

Run it in place with `hermes-*-linux-x86_64/bin/hermes`, or install it into
`~/.local` (binary, desktop entry, icons):

    tar -xzf hermes-*-linux-x86_64.tar.gz -C ~/.local --strip-components=1

## Build and run

To build (Debian/Ubuntu names), a Rust toolchain (`cargo`) and:

    sudo apt install libgtk-4-dev libadwaita-1-dev libgstreamer1.0-dev \
        libsoup-3.0-dev libsecret-1-dev

To play, the GStreamer plugins:

    sudo apt install gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
        gstreamer1.0-libav

Needs GTK 4.12+ and libadwaita 1.5+. Developed with Rust 1.100 on GTK 4.18 /
libadwaita 1.7; older versions are untested.

    make run        # or: cargo run
    make install    # into ~/.local (binary, desktop entry, icons)
    make check      # formatting, clippy and the tests

## What it does

- Sign in; the password is kept in the desktop keyring (Secret Service)
- Several accounts: the Accounts menu (in the main menu and on the sign-in
  page) lists every account that has signed in. Picking one signs in as it
  and plays its own last station; Add Account… shows the sign-in form;
  Forget removes an account and its password from the keyring. Sign Out
  forgets the account in use
- Stations: list, filter, sort (by name, date created or last played),
  play, create (search or genre), rename, delete
- Edit a station's seeds and remove its liked/disliked songs, sorted by name or date
- Play, pause, skip, like, dislike, "tired of this song" (with Undo for
  5 seconds before Pandora is told), volume
- Play Again: the current song from the start (in the More menu), or the
  previous song once more, after which the station carries on (in its
  history row's menu). A song whose stream link has run out (after an
  hour) cannot be played again; Hermes says so
- Ads (on a free account) play, shown as "Advertisement" with the
  advertiser's name in place of the song. An ad cannot be rated, skipped,
  sought in, played again, bookmarked or marked as tired, and is not kept
  in the history. An ad whose sound Pandora does not give is left out
- Stop or quit after the current song, in the More menu; choosing it again,
  or skipping the song, takes it back
- History of the last 20 songs, with ratings and links to Pandora
- Lyrics of a song in the history, from [LRCLIB](https://lrclib.net), a
  free service that needs no key or account. Only the song's artist, title
  and album are sent to it
- Resumes the last station on launch, with the song and position it was
  at when Hermes quit (or only selects it, paused there, with Play on
  launch off in Preferences); pauses when the computer suspends, and, if
  switched on in Preferences, when the screen locks, playing again on unlock
- If switched on in Preferences, skips a song with the same title and
  artist as one of the last 10 played (at most 3 in a row)
- If switched on in Preferences, keeps the computer from suspending while
  music plays (the screen may still switch off)
- Desktop notifications for new songs
- A tray (StatusNotifier) item with the current song, play/pause, skip,
  ratings and volume by scroll wheel. With a tray, closing the window keeps
  the music playing; without one, it quits
- Start at login, hidden in the tray (a switch in Preferences, or
  `hermes --hidden`)
- MPRIS: media keys, desktop media controls, `playerctl`
- An HTTP or SOCKS proxy in Preferences for the Pandora calls, album art
  and lyrics, and optionally the audio; without one the system proxy
  applies
- Always on top, in the main menu (X11 only; Wayland does not allow it)
- Compact mode, in the main menu or Ctrl+K: a small window with only the
  album art, the song, the ratings and the play controls
- The main menu shows the signed-in account, and whether it is a
  subscriber or a free account, as Pandora says at sign-in

Settings are in `~/.config/hermes/config.json`, history in
`~/.local/state/hermes/history.json`, and the song playing when Hermes quit
(with its station and position) in `~/.local/state/hermes/now-playing.json`.
When each station was last played is in
`~/.local/state/hermes/last-played.json`.
Album art is kept in `~/.cache/hermes/art`, up to 50 MB; past that the
oldest pictures go.

### Scripting

MPRIS covers play/pause/next and volume. Everything else is an application
action:

    gapplication action org.hermesapp.Hermes like
    gapplication action org.hermesapp.Hermes dislike
    gapplication action org.hermesapp.Hermes tired

Actions: `playpause`, `play`, `pause`, `next`, `like`, `dislike`, `tired`,
`stop-after`, `quit-after`, `volume-up`, `volume-down`, `mute`, `next-station`, `previous-station`,
`new-station`, `preferences`, `sign-out`, `about`, `show`, `quit`.

Shortcuts: Ctrl+Space play/pause, Ctrl+Right next, Ctrl+L like, Ctrl+D
dislike, Ctrl+T tired, Ctrl+Up volume up, Ctrl+Down volume down, Ctrl+M
mute, Ctrl+Page Down next station, Ctrl+Page Up previous station, Ctrl+N
new station, Ctrl+, preferences, Ctrl+K compact mode, Ctrl+Q quit.

Scripts can also read the song and the stations, and switch station, over
D-Bus: the interface `org.hermesapp.Hermes` at `/org/hermesapp/Hermes`, on
the application's bus name `org.hermesapp.Hermes`.

    gdbus call --session --dest org.hermesapp.Hermes \
        --object-path /org/hermesapp/Hermes --method org.hermesapp.Hermes.CurrentSong
    gdbus call --session --dest org.hermesapp.Hermes \
        --object-path /org/hermesapp/Hermes --method org.hermesapp.Hermes.Stations
    gdbus call --session --dest org.hermesapp.Hermes \
        --object-path /org/hermesapp/Hermes --method org.hermesapp.Hermes.PlayStation 'Jazz Radio'

- `CurrentSong` gives `title`, `artist`, `album`, `station` and `rating`
  (`liked`, `disliked` or `none`) of the song playing or paused; nothing
  with no song.
- `Stations` gives (id, name) of each station, in the window's order;
  nothing before sign-in.
- `PlayStation` plays the station with that id, else with exactly that
  name. With neither, it answers the error
  `org.hermesapp.Hermes.Error.UnknownStation` and playback does not change.

## Differences from the macOS app

Not ported:

- Last.fm scrobbling
- AppleScript and Growl, replaced by MPRIS, application actions, the
  `org.hermesapp.Hermes` D-Bus interface and desktop notifications

Changed:

- All API requests use HTTPS (the original sent most over plain HTTP)
- An expired session is renewed once per request rather than indefinitely
- Playback stops with an error after several songs in a row fail, instead
  of requesting playlists without limit

## Testing status

- `make test` runs the API client against an in-process fake server, and
  the settings, history and autostart files and the album art cache
  (found, not found, over its size limit, a broken file) against a
  temporary folder.
  The decisions of the player and the session (when to retry, skip or give
  up; what a rating does; the history; volume steps, mute and moving between
  stations; what follows the end of a song; skipping songs heard recently; what Play
  Again plays (the current song, the previous one, one whose link has run
  out, nothing); what the song notification says; pausing on screen lock;
  when to block suspend while playing and when to release it;
  checking the proxy settings; the account line of the main menu; what the D-Bus scripting methods answer;
  what a station export file holds; where a click or drag on the progress
  bar seeks to) are
  tested as functions. The lyrics lookup (the request, and the answers
  found, not found, broken and failed) is tested against a stand-in
  server. The app logic is tested with a stand-in player, keyring and
  Pandora server: start-up (the last station and the saved
  song), signing in and out, the accounts (adding, switching to one with
  and without a last station, a missing or refused password, forgetting
  one, forgetting the one in use, and that no password is written to a
  file), ratings, tired and its undo (what is sent
  to Pandora and when: no undo, undo, a second tired while the first waits,
  quitting while one waits), bookmarking a song or its artist, stop or
  quit after the current song, ads (what is sent to Pandora, that nothing
  but play and pause acts during one, and that none goes into the history
  or is resumed), skipping songs heard recently, Play Again
  (what the player is told for the current, previous and run-out song), the
  station actions (choosing which stations Shuffle draws from included), switching
  station by script, failures and retry (the automatic retry only as far as
  whether it is pending), the history, the stations last played, the volume and seeking.
  Saving and reading the Always on Top setting, and offering it only on
  X11, are tested. Saving and reading the Compact Mode setting, and what
  compact mode shows and at what size, are tested. GStreamer, the window (the toast's Undo button
  included), the tray, MPRIS, the suspend block itself, the D-Bus wiring
  of the scripting interface, and the Always on Top menu item and its X11
  effect (_NET_WM_STATE_ABOVE), the Compact Mode menu item, its Ctrl+K
  shortcut and the window's layout and size in compact mode, and the Stop and Quit After This Song menu
  items (their check marks, and quitting), the Copy Link to Song menu
  items and the clipboard, the Bookmark Song and Bookmark Artist menu
  items, the Play Again menu items and the replay in GStreamer itself
  (starting a song again, then going on with the queue), the station
  editor's Export button and its file dialog, clicking and dragging
  the progress bar, the Shuffle check boxes in the station list, the
  Accounts menu (its items, radio mark and the sign-in page's button), the
  account line in the main menu (shown while signed in, gone after Sign
  Out), and how an ad shows in the window, the tray, notifications and
  MPRIS (its controls switched off) have no automated tests.
- With a real account, on KDE Plasma (X11): sign-in from the keyring, the
  station list, album art, playback, MPRIS and the tray item were seen to
  work.
- Not yet exercised: the dialogs (the proxy settings and the lyrics
  included), ratings, the shared-station mark, notifications, pause on
  suspend, pause on screen lock, the suspend block while playing (asked
  of the desktop, and released), start at login, Play on launch switched
  off, resuming the saved song and its position (or falling back to a new
  song when its stream has expired), recovery from errors, the D-Bus
  scripting interface on a real bus, the Accounts menu and switching
  between real accounts, Always on Top (on X11, and its
  absence on Wayland), Stop or Quit After This Song, bookmarks, Play Again, the Skip Songs Heard Recently switch in Preferences, seeking within a song, and choosing the stations
  Shuffle draws from (user.setQuickMix has not been sent to the real
  Pandora), the account line in the main menu (the `isSubscriber`
  answer of the real Pandora has not been seen), and ads: ad.getAdMetadata
  and ad.registerAd have not been sent to the real Pandora. That a playlist
  item with an `adToken` is an ad, and the fields of its answer, are taken
  from the unofficial API documentation, not checked against Pandora
  itself. LRCLIB itself has never been called. No traffic has
  gone through a real HTTP or SOCKS proxy, for the Pandora calls, the
  lyrics or the audio.
- The release workflow ran once, for v0.2.0. Its download passed the
  checksum, and on a clean Ubuntu 24.04 with only the packages above every
  library was found and the program started. It has not been used there
  with a screen: no sign-in, no playing.

## TODO

Drawn from a review of all 308 issues and 66 pull requests of the
[macOS app](https://github.com/HermesApp/Hermes) and its README. Numbers
refer to that repository (`#n` issue, `PR n` pull request).

### First

- [ ] Use every dialog, rating and notification once with a real account.
- [x] Publish the binary on GitHub Releases, so nobody has to build it.
- [x] Make the app logic testable: let a test build an `App` with a
      stand-in player and a stand-in Pandora. Found on pull request 6: no
      test could notice its start-up code breaking.
- [x] Take `src/app.rs` off the list in `.cargo/mutants.toml`, so a change
      to the app logic must come with tests that notice it breaking.
- [x] Tests for the rest of the app logic. Measured 2026-12-06: tests
      notice all 65 breaks in `src/app.rs` that compile (2 more do not
      compile); none are left unnoticed.
- [ ] Tests for the window, dialogs, tray, media keys, keyring, network and
      player that run without a screen or sound, so those files come off
      that list too. Measured 2026-12-05: tests notice 139 of 473 breaks in
      all; 94 of 100 in the Pandora protocol, 16 of 63 in the app logic,
      10 of 285 in those files.

### Parity with the macOS app

- [x] Option not to start playing on launch (#153, #353)
- [x] Pause on screen lock or screensaver, resume on unlock
      (#135, #154, PR 141, PR 155)
- [ ] Last.fm scrobbling: scrobble, "now playing", love liked tracks,
      only-scrobble-liked option (#1, #40, #49, PR 39, PR 45)
- [x] Proxy preferences: HTTP and SOCKS, optionally for audio too
      (#48, #94, #192, PR 290)
- [x] Resume the same song and position after a restart
- [x] Notifications: Skip button, show whether the song is liked
      (#86, PR 93, PR 273)
- [x] Keyboard: volume up/down/mute shortcuts, move between stations
      (#138, PR 29, PR 30, PR 139)
- [x] Mark shared stations in the list (#84)
- [x] Station editor: sort seeds and ratings by name or date
      (#266, #305, #310, #333)
- [x] Station editor: refuse duplicate seeds (#320, PR 324)
- [x] Lyrics lookup for a history song (#77)
- [x] Larger view of the album art (PR 142, PR 360)
- [x] Scripting: read the current song and station list, and switch
      station, over D-Bus (#23, #157, #174)
- [x] Always on top (#105); X11 only, Wayland does not allow it

### Requested upstream, never built

- [x] Replay the current or previous song (#295, #318, PR 325)
- [ ] Station modes ("tuning": crowd faves, deep cuts, ...) (#359)
- [x] Choose which stations Shuffle draws from (#101, #201)
- [x] Stop or quit after the current song (#338)
- [x] Sort stations by last played (#238, #329)
- [x] Bookmark a song or artist (#344)
- [ ] Move a song's rating to another station (#152); needs API research
- [x] Seeking within a song (#163)
- [x] Recognise ads and show them as such rather than dropping them
      (#189, #206)
- [x] Cache album art on disk (#179)
- [x] Skip songs heard within the last few plays (#356)
- [x] Make "tired of this song" harder to trigger by accident: undo
      toast or no default shortcut (#352)
- [x] Compact window mode (#323)
- [x] Quick switch between several accounts (#313)
- [x] Copy a link to the song (#46)
- [ ] Find the song on other services (#217, PR 248)
- [x] Keep the computer awake while playing (#219, #331)
- [x] Show subscriber status (#235)
- [x] Export a station's seeds and ratings to a file (#346)

### Upstream bugs to watch for here

These were reported against the macOS audio and session code, which this
port does not share. Confirm each is absent rather than assume it.

- [ ] Song ends but the next never starts (#186)
- [ ] Songs cut off part way (#177), stutter (#271, #285), or start loud
      for a second (#309)
- [ ] Playback dead after a long pause (#176)
- [ ] Two stations playing at once after fast switching (#173, #297, #363)
- [ ] Stream URLs answering 403 (#214)
- [ ] "Streaming on multiple devices" for subscribers (#162)
- [ ] Persistent "Internal Pandora error" (#337, #340, #368)
- [ ] Shuffle station missing (#364); Premium collection stations not
      listed (#367)
- [ ] Cannot paste into the sign-in fields (#286, #335)

### Already handled

Playback continues with the window closed, with a tray item showing the
play state and the current song (#104, #115, #128, #208). Notifications are
suppressed while the window is focused (#328), Shuffle
cannot be deleted (#240), a new station plays as soon as it is created
(#53), stations can be filtered and sorted (#87, #209, #371), and signing
out to change account is in the menu (#200, #272, #347).

### Not planned

AirPlay, Chromecast and output device selection (#116, #222, #282) belong
to the system's sound settings; pausing for calls (#183, #239) and a
network remote (#100, PR 75) are covered well enough by MPRIS.

## Credits

Hermes was written by Alex Crichton, Nicholas Riley and Winston Weinert. The
API details come from their work and from the
[unofficial Pandora API documentation](https://6xq.net/pandora-apidoc/json/).
MIT licensed; see `LICENSE`.
