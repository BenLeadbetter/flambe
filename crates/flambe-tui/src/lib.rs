//! Flambé's terminal frontend.
//!
//! Widgets here see the application through two things only: a
//! [`Reader<Model>`](uniflow::Reader) going down, and a
//! [`Context<Action>`](uniflow::Context) going up. They never touch a store, a
//! session or a backend, so each one can be driven from a plain
//! `uniflow::State` in a test and drawn into ratatui's `TestBackend`.
//!
//! The [`Shell`] holds a status header, the views, a notice line and a key bar.
//! The only view so far is the thread [`lanes`]; the flame graph and the call
//! tree arrive in later M3 slices.

pub mod keys;
pub mod lanes;
pub mod shell;

pub use keys::action_for;
pub use shell::{Shell, screen_text};
