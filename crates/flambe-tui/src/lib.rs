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
//! The [`Shell`] lays out the [`header`], the thread [`lanes`], the flame
//! graph's slot ([`calls`]), the symbol [`browser`], the [`notice`] line and
//! the [`keybar`], and routes keys to them.

pub mod browser;
pub mod calls;
pub mod component;
pub mod header;
pub mod keybar;
pub mod lanes;
pub mod notice;
pub mod shell;

pub use component::{Component, Mounted};
pub use shell::{Shell, screen_text};
