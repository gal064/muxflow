//! The app's integration tests, built as one binary. Each file used to be its
//! own test target, and each linked its own copy of GPUI and the app: fourteen
//! links per build, which stalled the disk when a few builds linked at once
//! (T070). `frames` stays separate; it needs its own harness.

mod chrome;
mod commands;
mod native;
mod paths;
mod settings;
mod shell;
mod terminal;
mod terminal_input;
mod terminal_integration;
mod terminal_reading;
