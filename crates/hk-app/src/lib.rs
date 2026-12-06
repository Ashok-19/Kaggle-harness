//! hk-app: the desktop app for the Kaggle harness (docs/app-plan.md, milestones 3–4).
//!
//! A thin client of the `hk serve` control socket. The split:
//!
//! - [`backend`]: one tokio thread owns the socket ([`client`]), reconnects, does the `hello`
//!   handshake, subscribes to events with `since_seq` and resyncs, runs requests with id
//!   tracking, shells out for service control ([`service`]) and setup checks ([`checks`]), and
//!   writes persisted state with a debounce ([`persist`]).
//! - [`model`]: the reducer. Events and fetch results go in, a [`model::Vm`] (view model) comes
//!   out; the backend delivers it to the UI at most ~10 times a second (once a second while
//!   unfocused, never while minimised).
//! - [`app`] and [`ui`]: the iced 0.14 shell (title bar, sidebar, router, right pane, palette,
//!   settings, setup wizard, toasts, dialogs). The app never reads workspace files.
//!
//! Pure, tested pieces: [`settings`] (app.toml schema), [`layout`] (layout.json), [`keymap`]
//! (keymap.toml, chords, conflicts), [`palette`] (ranking), [`model`], [`tmap`] (transcript
//! items → hk-ui items), [`fmt`] (times, countdowns, chips).

pub mod app;
pub mod bench;
pub mod backend;
pub mod checks;
pub mod client;
pub mod fmt;
pub mod icons;
pub mod instance;
pub mod keymap;
pub mod layout;
pub mod model;
pub mod motion;
pub mod palette;
pub mod paths;
pub mod persist;
pub mod service;
pub mod settings;
pub mod theme;
pub mod tmap;
pub mod tree;
pub mod occupancy;
pub mod waiting;
pub mod ui;
// Results, Kaggle, compute, objective and records (milestones 8–10): models and screen state.
pub mod chart;
pub mod compset;
pub mod compute;
#[cfg(any(test, feature = "e2e"))]
pub mod e2e;
pub mod data;
pub mod ledger;
// Milestones 5–7: kickoff, competition view, inbox, ideas & directions, plan.
pub mod screens;
