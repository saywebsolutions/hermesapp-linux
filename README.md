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

## Credits

Hermes was written by Alex Crichton, Nicholas Riley and Winston Weinert. The
API details come from their work and from the
[unofficial Pandora API documentation](https://6xq.net/pandora-apidoc/json/).
MIT licensed; see `LICENSE`.
