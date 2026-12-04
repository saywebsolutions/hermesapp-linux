"""Preferences, saved state and the password.

Preferences live in $XDG_CONFIG_HOME/hermes/config.json, song history in
$XDG_STATE_HOME/hermes/history.json and the password in the desktop
keyring (Secret Service).
"""

import json
import os

import gi

gi.require_version("Secret", "1")
from gi.repository import GLib, Secret

from . import APP_ID

DEFAULTS = {
    "username": "",
    "quality": "medium",  # high | medium | low
    "sort": "date-asc",   # see pandora.SORT_ORDERS
    "notify": True,       # desktop notification for each new song
    "volume": 1.0,
    "last_station": "",
}

_SCHEMA = Secret.Schema.new(APP_ID, Secret.SchemaFlags.NONE,
                            {"username": Secret.SchemaAttributeType.STRING})


def _read(path, fallback):
    try:
        with open(path, encoding="utf-8") as f:
            return json.load(f)
    except (OSError, ValueError):
        return fallback


def _write(path, value):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(value, f, indent=2)
    os.replace(tmp, path)


class Settings:
    """Dict-like preferences, written to disk on every change."""

    def __init__(self):
        self._path = os.path.join(GLib.get_user_config_dir(), "hermes", "config.json")
        saved = _read(self._path, {})
        self._values = dict(DEFAULTS)
        if isinstance(saved, dict):
            self._values.update({k: v for k, v in saved.items()
                                 if k in DEFAULTS and type(v) is type(DEFAULTS[k])})

    def __getitem__(self, key):
        return self._values[key]

    def __setitem__(self, key, value):
        if self._values[key] != value:
            self._values[key] = value
            _write(self._path, self._values)


def history_path():
    return os.path.join(GLib.get_user_state_dir(), "hermes", "history.json")


def load_history():
    saved = _read(history_path(), [])
    return [d for d in saved if isinstance(d, dict)] if isinstance(saved, list) else []


def save_history(songs):
    _write(history_path(), songs)


# The keyring calls are synchronous: they are quick, and the app cannot do
# anything useful before it has the password anyway.  Each returns False
# (or None) when no keyring is available.

def load_password(username):
    try:
        return Secret.password_lookup_sync(_SCHEMA, {"username": username}, None)
    except GLib.Error:
        return None


def save_password(username, password):
    try:
        return Secret.password_store_sync(
            _SCHEMA, {"username": username}, Secret.COLLECTION_DEFAULT,
            f"Pandora password for {username} (Hermes)", password, None)
    except GLib.Error:
        return False


def clear_password(username):
    try:
        return Secret.password_clear_sync(_SCHEMA, {"username": username}, None)
    except GLib.Error:
        return False
