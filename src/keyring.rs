//! The password, in the desktop keyring (Secret Service), under the entry the Python version
//! made.
//!
//! The calls are synchronous: they are quick, and the app cannot do anything useful before it has
//! the password anyway. Each answers `None` or `false` when no keyring is available.

use std::collections::HashMap;

use gtk::gio::Cancellable;

use crate::APP_ID;

fn schema() -> secret::Schema {
    let attributes = HashMap::from([("username", secret::SchemaAttributeType::String)]);
    secret::Schema::new(APP_ID, secret::SchemaFlags::NONE, attributes)
}

pub fn load(username: &str) -> Option<String> {
    let found = secret::password_lookup_sync(
        Some(&schema()),
        HashMap::from([("username", username)]),
        Cancellable::NONE,
    );
    found.ok().flatten().map(Into::into)
}

pub fn save(username: &str, password: &str) -> bool {
    secret::password_store_sync(
        Some(&schema()),
        HashMap::from([("username", username)]),
        Some(secret::COLLECTION_DEFAULT),
        &format!("Pandora password for {username} (Hermes)"),
        password,
        Cancellable::NONE,
    )
    .is_ok()
}

pub fn clear(username: &str) -> bool {
    secret::password_clear_sync(
        Some(&schema()),
        HashMap::from([("username", username)]),
        Cancellable::NONE,
    )
    .is_ok()
}
