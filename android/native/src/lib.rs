// Shared modules also contain desktop-only helpers which are not used by this crate.
#![allow(dead_code)]

mod bridge;
mod session;
mod settings;

#[path = "../../../src/backend.rs"]
mod backend;
#[path = "../../../src/config.rs"]
mod config;
#[path = "../../../src/diagnostics.rs"]
mod diagnostics;

pub(crate) use session::Session;
