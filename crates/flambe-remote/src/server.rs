//! The socket server. One task accepts; each connection gets a task of its own.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::{Renderer, Request};

/// Where to listen when the user names no path: `$TMPDIR/flambe-<pid>.sock`.
///
/// NOTE: on macOS `$TMPDIR` is a per-user directory, mode `0700`, so nobody
/// else can reach the socket even in the moment between `bind` and `chmod`.
pub fn default_socket_path() -> PathBuf {
    std::env::temp_dir().join(format!("flambe-{}.sock", std::process::id()))
}

/// A listening server. Dropping it stops accepting and removes the socket.
pub struct Server {
    path: PathBuf,
    accept: tokio::task::JoinHandle<()>,
}

impl Server {
    /// Listen on `path`. Must be called inside a tokio runtime.
    ///
    /// SAFETY: whoever can connect can attach to and instrument processes as
    /// this user, so the socket is made `0600` before anything is accepted.
    ///
    /// A socket file nothing listens on, as a crashed Flambé leaves behind, is
    /// replaced. One that something does listen on is refused with
    /// `AddrInUse`. Dropping the server removes the socket.
    pub fn bind<S, I, D>(
        path: &Path,
        state: uniflow::Reader<S>,
        intents: uniflow::Context<I, D>,
        render: Renderer<S>,
    ) -> std::io::Result<Server>
    where
        S: uniflow::Value + serde::Serialize,
        I: uniflow::Action + serde::de::DeserializeOwned + std::fmt::Debug,
        D: uniflow::Deps,
    {
        remove_stale(path)?;
        let listener = tokio::net::UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        tracing::info!(socket = %path.display(), "remote control listening");

        let state = Arc::new(state);
        let accept = tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        tracing::debug!("remote client connected");
                        tokio::spawn(connection(
                            stream,
                            state.clone(),
                            intents.clone(),
                            render.clone(),
                        ));
                    }
                    Err(e) => tracing::warn!("accepting a remote client failed: {e}"),
                }
            }
        });
        Ok(Server {
            path: path.to_owned(),
            accept,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.accept.abort();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Remove a socket left behind by a Flambé that did not exit cleanly, but
/// refuse to take over one that something is still listening on.
fn remove_stale(path: &Path) -> std::io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    if std::os::unix::net::UnixStream::connect(path).is_ok() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AddrInUse,
            format!("{} is in use by another Flambé", path.display()),
        ));
    }
    tracing::warn!(socket = %path.display(), "removing a stale socket");
    std::fs::remove_file(path)
}

async fn connection<S, I, D>(
    stream: tokio::net::UnixStream,
    state: Arc<uniflow::Reader<S>>,
    intents: uniflow::Context<I, D>,
    render: Renderer<S>,
) where
    S: uniflow::Value + serde::Serialize,
    I: uniflow::Action + serde::de::DeserializeOwned + std::fmt::Debug,
    D: uniflow::Deps,
{
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    let (read, mut write) = stream.into_split();
    let mut lines = tokio::io::BufReader::new(read).lines();
    loop {
        let line = match lines.next_line().await {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(e) => {
                tracing::warn!("reading from a remote client failed: {e}");
                break;
            }
        };
        let reply = match serde_json::from_str::<Request<I>>(&line) {
            Ok(request) => answer(request, &state, &intents, &render),
            Err(e) => {
                tracing::warn!("malformed remote request: {e}");
                serde_json::json!({ "error": format!("malformed request: {e}") })
            }
        };
        let mut out = reply.to_string();
        out.push('\n');
        if let Err(e) = write.write_all(out.as_bytes()).await {
            tracing::warn!("writing to a remote client failed: {e}");
            break;
        }
    }
    tracing::debug!("remote client disconnected");
}

fn answer<S, I, D>(
    request: Request<I>,
    state: &uniflow::Reader<S>,
    intents: &uniflow::Context<I, D>,
    render: &Renderer<S>,
) -> serde_json::Value
where
    S: uniflow::Value + serde::Serialize,
    I: uniflow::Action + std::fmt::Debug,
    D: uniflow::Deps,
{
    use uniflow::Read;

    let ok = match request {
        Request::Intent { intent } => {
            tracing::debug!(?intent, "remote intent");
            intents.dispatch(intent);
            Ok(serde_json::Value::Null)
        }
        Request::State => serde_json::to_value(state.get()),
        Request::Screen { width, height } => {
            serde_json::to_value(render(&state.get(), width, height))
        }
    };
    match ok {
        Ok(value) => serde_json::json!({ "ok": value }),
        Err(e) => serde_json::json!({ "error": format!("could not serialise the reply: {e}") }),
    }
}
