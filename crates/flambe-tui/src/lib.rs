//! Flambé's terminal frontend.
//!
//! The UI is built from [components](component::Component). Each one sees the
//! application through its props, zoomed from a [`Reader<Model>`](uniflow::Reader)
//! going down, and its own actions, mapped onto a
//! [`Context<Action>`](uniflow::Context) going up. It never touches a store, a
//! session or a backend, so everything it does is tested from a props value
//! and drawn into ratatui's `TestBackend`. The policy, and why, is in this
//! crate's README.
//!
//! The [`Shell`] lays out the [`timeline`] (thread lanes over the flame graph
//! over the time axis), with the [`inspector`] over the symbol [`browser`]
//! down the right, or the [`callstack`] tab in the browser's place, and a footer of the [`notice`]
//! line, the [`status`] line and the [`keybar`], and routes keys to them.

pub mod browser;
pub mod callstack;
pub mod component;
pub mod inspector;
pub mod keybar;
pub mod launch;
pub mod notice;
pub mod shell;
pub mod status;
pub mod timeline;

pub use component::{Component, Mounted, draw_props};
pub use shell::{Shell, screen_text};
