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
    ///
    /// ```
    /// # use std::{os::unix::fs::PermissionsExt, sync::Arc};
    /// # use flambe_app::{Acquisition, Action, Deps, store};
    /// # use flambe_aquisition::testing::session_with;
    /// # use flambe_remote::{Renderer, Screen, Server};
    /// # #[tokio::main]
    /// # async fn main() -> std::io::Result<()> {
    /// # let _ = uniflow::any_spawner::Executor::init_tokio();
    /// # let connect = Arc::new(|_| Ok(session_with(vec![], 0)));
    /// # let store = store(Deps::new(Acquisition::spawn(connect)?));
    /// # let render: Renderer = Arc::new(|_, _, _| Screen { text: String::new() });
    /// # let path = std::env::temp_dir().join(format!("fl-doc-bind-{}.sock", std::process::id()));
    /// let bind = || {
    ///     let intents = store.context().map(Action::from);
    ///     Server::bind(&path, store.reader(), intents, render.clone())
    /// };
    /// // A stale socket file.
    /// drop(std::os::unix::net::UnixListener::bind(&path)?);
    ///
    /// let server = bind()?;
    /// let mode = std::fs::metadata(&path)?.permissions().mode();
    /// assert_eq!(mode & 0o777, 0o600);
    ///
    /// let in_use = bind().err().expect("a second server");
    /// assert_eq!(in_use.kind(), std::io::ErrorKind::AddrInUse);
    ///
    /// drop(server);
    /// assert!(!path.exists());
    /// # Ok(())
    /// # }
    /// ```
    pub fn bind<D: uniflow::Deps>(
        path: &Path,
        model: uniflow::Reader<flambe_app::Model>,
        intents: uniflow::Context<flambe_app::Intent, D>,
        render: Renderer,
    ) -> std::io::Result<Server> {
        remove_stale(path)?;
        let listener = tokio::net::UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        tracing::info!(socket = %path.display(), "remote control listening");

        let model = Arc::new(model);
        let accept = tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        tracing::debug!("remote client connected");
                        tokio::spawn(connection(
                            stream,
                            model.clone(),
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

async fn connection<D: uniflow::Deps>(
    stream: tokio::net::UnixStream,
    model: Arc<uniflow::Reader<flambe_app::Model>>,
    intents: uniflow::Context<flambe_app::Intent, D>,
    render: Renderer,
) {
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
        let reply = match serde_json::from_str::<Request>(&line) {
            Ok(request) => answer(request, &model, &intents, &render),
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

fn answer<D: uniflow::Deps>(
    request: Request,
    model: &uniflow::Reader<flambe_app::Model>,
    intents: &uniflow::Context<flambe_app::Intent, D>,
    render: &Renderer,
) -> serde_json::Value {
    use uniflow::Read;

    let ok = match request {
        Request::Intent { intent } => {
            tracing::debug!(?intent, "remote intent");
            intents.dispatch(intent);
            Ok(serde_json::Value::Null)
        }
        Request::State => serde_json::to_value(model.get()),
        Request::Screen { width, height } => {
            serde_json::to_value(render(&model.get(), width, height))
        }
    };
    match ok {
        Ok(value) => serde_json::json!({ "ok": value }),
        Err(e) => serde_json::json!({ "error": format!("could not serialise the reply: {e}") }),
    }
}
