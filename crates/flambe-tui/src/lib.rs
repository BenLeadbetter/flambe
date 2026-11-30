//! Flambé's terminal frontend.
//!
//! The UI is built from [components](component::Component). Each one sees the
//! application through the [`Reader`](uniflow::Reader) of its props it is
//! mounted on going down, and its own actions, mapped onto a
//! [`Context<Action>`](uniflow::Context) going up. It never touches a store, a
//! session or a backend, so everything it does is tested from a props value
//! and drawn into ratatui's `TestBackend`. The policy, and why, is in this
//! crate's README.
//!
//! The props are a tree of values: the binary maps the model to the
//! [`Shell`]'s, and each composite mounts its children on zooms of its own.
//! This crate never sees the model, and asks for what it wants only as
//! [`Intent`](flambe_app::Intent)s.
//! The [`Shell`] lays out the [`timeline`] (thread lanes over the flame graph
//! over the time axis), with the [`inspector`] over the [`tab`] down the right
//! (the [`tabbar`] over the [`launch`] panel, the symbol [`browser`] or the
//! [`callstack`] tab), and
//! a footer of the [`notice`] line, the [`status`] line and the [`keybar`], and
//! routes keys to them.

pub mod browser;
pub mod callstack;
pub mod component;
pub mod inspector;
pub mod keybar;
pub mod launch;
pub mod notice;
pub mod shell;
pub mod status;
pub mod tab;
pub mod tabbar;
pub mod timeline;

pub use component::{Component, Mounted, draw_props};
pub use shell::{Shell, screen_text};
