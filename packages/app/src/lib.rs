#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The `bmodal` full-screen terminal UI, built on bmux's TUI kit and runtime.
//!
//! * [`state`]: what the TUI knows ([`App`]).
//! * `update`: input and messages → state changes and background work.
//! * `tasks`: that work; the UI never awaits the network.
//! * `view`: drawing; pure but for layout facts it notes in the state.
//! * `panes`: where everything is, and moving it around.
//! * `assistant`: the assistant's pane, and what it may ask of the TUI.
//! * `keymap`: every key, configurable.
//! * `program`: the runtime loop and terminal.

// For its `tokio` feature: bmux runs on switchy_async, which then uses the
// Tokio runtime the Modal client needs instead of one of its own.
use switchy_async as _;

mod assistant;
mod field;
mod keymap;
mod logs_view;
mod msg;
mod output;
mod outside;
mod panes;
mod program;
mod state;
mod tasks;
mod ui;
mod update;
mod view;

pub use keymap::{Action, Keymap, KeymapError, Match, Scope};
pub use program::{TuiError, run};
pub use state::{App, Overrides};

/// Stop the built-in Bcode, if the assistant started it. Call it once the
/// TUI is gone.
pub async fn shutdown() {
    assistant::shutdown().await;
}

#[cfg(test)]
mod tests;
