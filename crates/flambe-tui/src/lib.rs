//! Flambé's terminal frontend.
//!
//! The UI is built from [components](component::Component). Each one sees the
//! application through the [`Reader`](uniflow::Reader) of its props it is
//! mounted on going down, and its own actions, mapped onto a
//! [`Context<Request>`](uniflow::Context) going up. It never touches a store, a
//! session or a backend, so everything it does is tested from a props value
//! and drawn into ratatui's `TestBackend`. The policy, and why, is in this
//! crate's README.
//!
//! The props are a tree of values: the binary maps the store's [`State`] to
//! the [`Shell`]'s, and each composite mounts its children on zooms of its
//! own. No component sees the state, and each asks for what it wants only as
//! a [`Request`].
//!
//! This crate depends on `flambe-core` alone, for the values its props are
//! made of and the application [`Intent`](flambe_core::Intent)s it sends. It
//! knows nothing of the application's reducer or of acquisition. What is the
//! TUI's own, such as which pane has the keys, is its [`Model`], changed by
//! its own [`Intent`]s through a reducer it wraps around the application's
//! (see [`store`]).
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
pub mod intent;
pub mod keybar;
pub mod launch;
pub mod model;
pub mod notice;
pub mod shell;
pub mod status;
pub mod store;
pub mod tab;
pub mod tabbar;
pub mod timeline;

pub use component::{Component, Mounted, draw_props};
pub use intent::{Intent, Request};
pub use model::Model;
pub use shell::{Shell, screen_text};
pub use store::State;
