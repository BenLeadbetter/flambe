//! Remote control of a running Flambé.
//!
//! A second source of intents next to the keyboard, and a second reader of the
//! store's state next to the TUI. It adds no new path into the reducer:
//! everything it dispatches is an intent, exactly what a keypress can produce.
//!
//! This crate knows neither the state nor the intents: a [`Server`] serves any
//! state that serialises and takes any intent that deserialises. The binary
//! serves the TUI's `State` (the application's model and the TUI's own,
//! side by side) and takes its `Request`s (an application intent or a TUI
//! one), so a client drives Flambé exactly as a user at its terminal would.
//!
//! # The wire is derived, never maintained
//!
//! Newline-delimited JSON over a Unix socket, one request per line and one
//! reply per line. There are three requests and no protocol types beyond them:
//!
//! | `op`     | sends                  | replies                          |
//! | -------- | ---------------------- | -------------------------------- |
//! | `intent` | an intent              | `null`                           |
//! | `state`  |                        | the state, serialised            |
//! | `screen` | `width`, `height`      | a [`Screen`]: what a user sees   |
//!
//! A failure replies `{"error":"…"}`, and the connection stays open. Talking to
//! a server, request lines and their replies:
//!
//! ```
//! # use std::{sync::Arc, time::Duration};
//! # use flambe_app::{Acquisition, Action, Deps, store};
//! # use flambe_core::Intent;
//! # use flambe_acquisition::testing::session_with;
//! # use flambe_remote::{Client, Screen, Server};
//! # use serde_json::json;
//! # #[tokio::main]
//! # async fn main() -> std::io::Result<()> {
//! # let _ = uniflow::any_spawner::Executor::init_tokio();
//! # let connect = Arc::new(|_| Ok(session_with(vec![], 0)));
//! # let store = store(Deps::new(Acquisition::spawn(connect)?));
//! # let render = Arc::new(|_: &_, _, _| Screen { text: String::new() });
//! # let path = std::env::temp_dir().join(format!("fl-doc-wire-{}.sock", std::process::id()));
//! # let intents = store.context().map(Action::from);
//! # let _server = Server::bind::<_, Intent, _>(&path, store.reader(), intents, render)?;
//! let mut client = Client::connect(&path, Duration::from_secs(5)).await?;
//!
//! let reply = client.raw(r#"{"op":"intent","intent":"ToggleRecording"}"#).await?;
//! assert_eq!(reply, json!({"ok": null}));
//!
//! // The reply comes at once; what the intent does lands on the model later.
//! let model = client
//!     .wait_until(Duration::from_secs(5), |m| m["notice"].is_object())
//!     .await?;
//! assert_eq!(model["phase"], "Detached");
//! assert_eq!(
//!     model["notice"]["message"],
//!     "nothing to record: attach to a process, or choose a program to launch"
//! );
//!
//! let reply = client.raw(r#"{"op":"nonsense"}"#).await?;
//! assert!(reply["error"].is_string());
//! // An effect's result is not an intent, so a client cannot send one.
//! let reply = client.raw(r#"{"op":"intent","intent":"Detached"}"#).await?;
//! assert!(reply["error"].is_string());
//!
//! let reply = client.raw(r#"{"op":"state"}"#).await?;
//! assert_eq!(reply["ok"]["phase"], "Detached");
//! # Ok(())
//! # }
//! ```
//!
//! The intents and the state derive their serde forms, so a new key binding or
//! a new model field reaches remote clients with no change here. The flip side is
//! that the format is **not a stable API**: it changes whenever the model does.
//! It is for tests and agents in step with this repository.
//!
//! Clients wait by polling `state` against a deadline ([`Client::wait_until`]),
//! never by sleeping and hoping.

mod client;
mod server;

pub use client::Client;
pub use server::{Server, default_socket_path};

use std::sync::Arc;

/// One request line, carrying an intent of type `I`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Request<I> {
    Intent { intent: I },
    State,
    Screen { width: u16, height: u16 },
}

/// The TUI drawn off-screen: what a user at that terminal size would see.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Screen {
    /// The screen, one line per row.
    pub text: String,
}

/// Draws a state `S` at a size. The binary supplies it from `flambe-tui`, which
/// this crate does not depend on.
pub type Renderer<S> = Arc<dyn Fn(&S, u16, u16) -> Screen + Send + Sync>;
