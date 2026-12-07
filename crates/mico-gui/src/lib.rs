//! The Mico desktop window (egui). The binary is `mico-gui`; the library exists so the UI can
//! be tested with a mock daemon connection.

pub mod app;
pub mod desktop;
pub mod diagnostics;
pub mod effects;
pub mod link;
pub mod shell;
pub mod theme;

pub use app::MicoApp;
pub use link::{DaemonLink, Incoming, LinkState, SocketLink};

mod board;
mod emoji;
mod icons;
mod now_playing;
mod patch;
mod settings;
mod soundboard;
mod widgets;
