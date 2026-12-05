//! HTTP through libsoup, on the GLib main loop. The system proxy configuration applies.

use gtk::glib;
use gtk::glib::translate::IntoGlib;
use soup::prelude::*;

use crate::pandora::Transport;

#[derive(Clone)]
pub struct Http(soup::Session);

impl Default for Http {
    fn default() -> Self {
        let session = soup::Session::new();
        session.set_timeout(30);
        session.set_user_agent(concat!("Hermes-Linux/", env!("CARGO_PKG_VERSION")));
        Http(session)
    }
}

impl Http {
    async fn send(&self, message: soup::Message) -> Result<Vec<u8>, String> {
        let body = self.0.send_and_read_future(&message, glib::Priority::DEFAULT).await;
        let body = body.map_err(|error| error.message().to_string())?;
        match message.status() {
            soup::Status::Ok => Ok(body.to_vec()),
            status => Err(format!("Server answered HTTP {}", status.into_glib())),
        }
    }

    /// The body at `url`, or `None` on any failure.
    pub async fn get(&self, url: &str) -> Option<Vec<u8>> {
        self.send(soup::Message::new("GET", url).ok()?).await.ok()
    }
}

impl Transport for Http {
    async fn post(&self, url: &str, body: Vec<u8>) -> Result<Vec<u8>, String> {
        let message = soup::Message::new("POST", url).map_err(|error| error.to_string())?;
        message.set_request_body_from_bytes(Some("application/json"), Some(&glib::Bytes::from_owned(body)));
        self.send(message).await
    }
}
