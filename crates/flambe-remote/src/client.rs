//! A client for tests, scripts and the MCP adapter.

use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::{Request, Screen};

/// How often [`Client::wait_until`] asks again. The state changes at most
/// once a poll interval (33 ms), so faster gains nothing.
const POLL: Duration = Duration::from_millis(10);

/// One connection to a running Flambé. Requests are answered in order.
pub struct Client {
    lines: tokio::io::Lines<tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>>,
    write: tokio::net::unix::OwnedWriteHalf,
}

impl Client {
    /// Connect, retrying until the socket appears or `timeout` passes. A Flambé
    /// that was just started needs a moment to bind.
    pub async fn connect(path: &Path, timeout: Duration) -> std::io::Result<Client> {
        use tokio::io::AsyncBufReadExt;

        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            match tokio::net::UnixStream::connect(path).await {
                Ok(stream) => {
                    let (read, write) = stream.into_split();
                    return Ok(Client {
                        lines: tokio::io::BufReader::new(read).lines(),
                        write,
                    });
                }
                Err(e) if tokio::time::Instant::now() >= deadline => return Err(e),
                Err(_) => tokio::time::sleep(POLL).await,
            }
        }
    }

    /// Send one raw request line and read its reply, unparsed. For the MCP
    /// adapter and for testing malformed input.
    pub async fn raw(&mut self, line: &str) -> std::io::Result<Value> {
        use tokio::io::AsyncWriteExt;

        self.write.write_all(line.as_bytes()).await?;
        self.write.write_all(b"\n").await?;
        let reply = self.lines.next_line().await?.ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "Flambé hung up")
        })?;
        serde_json::from_str(&reply).map_err(std::io::Error::other)
    }

    /// Send a request; the `ok` value of its reply, or the `error` as an
    /// error.
    pub async fn request<I: serde::Serialize>(
        &mut self,
        request: &Request<I>,
    ) -> std::io::Result<Value> {
        let line = serde_json::to_string(request).map_err(std::io::Error::other)?;
        let mut reply = self.raw(&line).await?;
        if let Some(error) = reply.get("error") {
            return Err(std::io::Error::other(error.to_string()));
        }
        Ok(reply.get_mut("ok").map(Value::take).unwrap_or(Value::Null))
    }

    /// Send an intent, of whatever type the server takes.
    pub async fn intent(&mut self, intent: impl serde::Serialize) -> std::io::Result<()> {
        self.request(&Request::Intent { intent }).await.map(drop)
    }

    /// The state, as JSON.
    pub async fn state(&mut self) -> std::io::Result<Value> {
        self.request(&Request::<()>::State).await
    }

    pub async fn screen(&mut self, width: u16, height: u16) -> std::io::Result<Screen> {
        let value = self
            .request(&Request::<()>::Screen { width, height })
            .await?;
        serde_json::from_value(value).map_err(std::io::Error::other)
    }

    /// Poll the state until `pred` holds, and return it. Times out with the
    /// last state seen in the error, so a failure says what it looked like.
    pub async fn wait_until(
        &mut self,
        timeout: Duration,
        pred: impl Fn(&Value) -> bool,
    ) -> std::io::Result<Value> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let state = self.state().await?;
            if pred(&state) {
                return Ok(state);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("timed out; the state is {state}"),
                ));
            }
            tokio::time::sleep(POLL).await;
        }
    }
}
