//! Hermes: a Pandora client for the Linux desktop.

// Callbacks are stored where they are used; naming each of their types would say less.
#![allow(clippy::type_complexity)]

pub mod app;
pub mod art;
pub mod autostart;
pub mod controls;
pub mod dialogs;
pub mod keyring;
pub mod lyrics;
pub mod mpris;
pub mod net;
pub mod pandora;
pub mod player;
pub mod scripting;
pub mod settings;
pub mod tray;
pub mod window;

pub const APP_ID: &str = "org.hermesapp.Hermes";
