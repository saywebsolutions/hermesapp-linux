# Hermes for Linux

A [Pandora](https://www.pandora.com/) client for the Linux desktop: an
unofficial port of [Hermes](https://github.com/HermesApp/Hermes), the macOS
Pandora client. Not affiliated with or endorsed by Pandora.

Written in Python with GTK 4, libadwaita and GStreamer. Pandora itself only
works from the United States, and you need a Pandora account.

## Run

Dependencies (Debian/Ubuntu names):

    sudo apt install python3-gi python3-cryptography gir1.2-gtk-4.0 gir1.2-adw-1 \
        gir1.2-gstreamer-1.0 gir1.2-soup-3.0 gir1.2-secret-1 \
        gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-libav

Needs GTK 4.12+ and libadwaita 1.5+. Developed on GTK 4.18 / libadwaita 1.7;
older versions are untested.

    make run        # or: python3 -m hermes
    make install    # into ~/.local (launcher, desktop entry, icon)
    make test

## What it does

- Sign in; the password is kept in the desktop keyring (Secret Service)
- Stations: list, filter, sort, play, create (search or genre), rename, delete
- Edit a station's seeds and remove its liked/disliked songs
- Play, pause, skip, like, dislike, "tired of this song", volume
- History of the last 20 songs, with ratings and links to Pandora
- Resumes the last station on launch; pauses when the computer suspends
- Desktop notifications for new songs
- MPRIS: media keys, desktop media controls, `playerctl`

Settings are in `~/.config/hermes/config.json`, history in
`~/.local/state/hermes/history.json`.

### Scripting

MPRIS covers play/pause/next and volume. Everything else is an application
action:

    gapplication action org.hermesapp.Hermes like
    gapplication action org.hermesapp.Hermes dislike
    gapplication action org.hermesapp.Hermes tired

Actions: `playpause`, `play`, `pause`, `next`, `like`, `dislike`, `tired`,
`new-station`, `preferences`, `sign-out`, `quit`.

Shortcuts: Ctrl+Space play/pause, Ctrl+Right next, Ctrl+L like, Ctrl+D
dislike, Ctrl+T tired, Ctrl+N new station, Ctrl+, preferences, Ctrl+Q quit.

## Differences from the macOS app

Not ported:

- Last.fm scrobbling
- Proxy settings (the system proxy configuration is used)
- Pause on screensaver / screen lock
- Menu bar (tray) item; closing the window quits
- Resuming mid-song after a restart (the station resumes with a new song)
- AppleScript and Growl, replaced by MPRIS, application actions and
  desktop notifications

Changed:

- All API requests use HTTPS (the original sent most over plain HTTP)
- An expired session is renewed once per request rather than indefinitely
- Playback stops with an error after several songs in a row fail, instead
  of requesting playlists without limit

## Testing status

- `make test` runs the API client against an in-process fake server.
- Against the real Pandora service, only partner login and the rejection of
  a wrong password have been exercised. **Playing real stations with a real
  account has not been tested yet.**
- The interface was exercised end to end against a fake server with local
  audio (sign-in, playback, ratings, station create/edit, error recovery).
  The dialogs were checked for behaviour but not for appearance.

## TODO

Drawn from a review of all 308 issues and 66 pull requests of the
[macOS app](https://github.com/HermesApp/Hermes) and its README. Numbers
refer to that repository (`#n` issue, `PR n` pull request).

### First

- [ ] Dogfood with a real account: station list, real streams (AAC and
      MP3), ratings, seeds. Nothing below matters until this works.
- [ ] Look at every dialog once; they were tested for behaviour only.

### Parity with the macOS app

- [ ] Keep playing with the window closed, with a tray (StatusNotifier)
      item showing play state and the current song (#104, #115, #128, #208)
- [ ] Option not to start playing on launch (#153, #353)
- [ ] Pause on screen lock or screensaver, resume on unlock
      (#135, #154, PR 141, PR 155)
- [ ] Last.fm scrobbling: scrobble, "now playing", love liked tracks,
      only-scrobble-liked option (#1, #40, #49, PR 39, PR 45)
- [ ] Proxy preferences: HTTP and SOCKS, optionally for audio too
      (#48, #94, #192, PR 290)
- [ ] Resume the same song and position after a restart
- [ ] Notifications: Skip button, show whether the song is liked
      (#86, PR 93, PR 273)
- [ ] Keyboard: volume up/down/mute shortcuts, move between stations
      (#138, PR 29, PR 30, PR 139)
- [ ] Mark shared stations in the list (#84)
- [ ] Station editor: sort seeds and ratings by name or date
      (#266, #305, #310, #333)
- [ ] Station editor: refuse duplicate seeds (#320, PR 324)
- [ ] Lyrics lookup for a history song (#77)
- [ ] Larger view of the album art (PR 142, PR 360)
- [ ] Scripting: read the current song and station list, and switch
      station, over D-Bus (#23, #157, #174)
- [ ] Always on top (#105); X11 only, Wayland does not allow it

### Requested upstream, never built

- [ ] Replay the current or previous song (#295, #318, PR 325)
- [ ] Station modes ("tuning": crowd faves, deep cuts, ...) (#359)
- [ ] Choose which stations Shuffle draws from (#101, #201)
- [ ] Stop or quit after the current song (#338)
- [ ] Sort stations by last played (#238, #329)
- [ ] Bookmark a song or artist (#344)
- [ ] Move a song's rating to another station (#152); needs API research
- [ ] Seeking within a song (#163)
- [ ] Recognise ads and show them as such rather than dropping them
      (#189, #206)
- [ ] Cache album art on disk (#179)
- [ ] Skip songs heard within the last few plays (#356)
- [ ] Make "tired of this song" harder to trigger by accident: undo
      toast or no default shortcut (#352)
- [ ] Compact window mode (#323)
- [ ] Quick switch between several accounts (#313)
- [ ] Copy or share a link to the song; find it on other services
      (#217, PR 248)
- [ ] Keep the computer awake while playing (#219, #331)
- [ ] Show subscriber status (#235)
- [ ] Export a station's seeds and ratings to a file (#346)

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

Notifications are suppressed while the window is focused (#328), Shuffle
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
