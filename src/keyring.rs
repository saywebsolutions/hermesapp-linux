//! The password, in the desktop keyring (Secret Service), under the entry the Python version
//! made.
//!
//! The calls are synchronous: they are quick, and the app cannot do anything useful before it has
//! the password anyway. Each answers `None` or `false` when no keyring is available.

use std::collections::HashMap;

use gtk::gio::Cancellable;

use crate::APP_ID;

/// Where the password is kept. [`SecretService`] is the desktop keyring; tests use a stand-in.
pub trait Keyring {
    fn load(&self, username: &str) -> Option<String>;
    fn save(&self, username: &str, password: &str) -> bool;
    fn clear(&self, username: &str) -> bool;
}

pub struct SecretService;

fn schema() -> secret::Schema {
    let attributes = HashMap::from([("username", secret::SchemaAttributeType::String)]);
    secret::Schema::new(APP_ID, secret::SchemaFlags::NONE, attributes)
}

impl Keyring for SecretService {
    fn load(&self, username: &str) -> Option<String> {
        let found = secret::password_lookup_sync(
            Some(&schema()),
            HashMap::from([("username", username)]),
            Cancellable::NONE,
        );
        found.ok().flatten().map(Into::into)
    }

    fn save(&self, username: &str, password: &str) -> bool {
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

    fn clear(&self, username: &str) -> bool {
        secret::password_clear_sync(
            Some(&schema()),
            HashMap::from([("username", username)]),
            Cancellable::NONE,
        )
        .is_ok()
    }
}
