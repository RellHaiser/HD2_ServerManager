//! The client end of one management connection (`docs/10-management-protocol.md` §1): requests with ids,
//! their responses, and the notifications that arrive in between.
//!
//! No reader task: the backend makes one call at a time, so a call writes its request and reads lines
//! until its own response comes, keeping any notification it passes. Notifications that arrive between
//! calls wait in the socket until [`Connection::poll`] or the next call.

use std::collections::VecDeque;
use std::fmt;
use std::net::SocketAddr;
use std::time::Duration;

use hd2sm_core::management::{MAX_LINE, Request, Response, event};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout_at};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RpcError {
    /// The connection could not be made or broke, or no answer came in time.
    Transport(String),
    /// The server ended the connection.
    Closed,
    /// The server answered with an error.
    Remote { code: i64, message: String },
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(message) => f.write_str(message),
            Self::Closed => f.write_str("the server closed the management connection"),
            Self::Remote { code, message } => write!(f, "{message} (error {code})"),
        }
    }
}

impl RpcError {
    /// Whether the connection can still be used after this error.
    pub fn connection_usable(&self) -> bool {
        matches!(self, Self::Remote { .. })
    }
}

/// An event the server pushed: its name without the `event.` prefix, and its params.
#[derive(Debug, Clone, PartialEq)]
pub struct Notification {
    pub event: String,
    pub params: Value,
}

pub struct Connection {
    stream: TcpStream,
    /// Bytes read and not yet used: at most one unfinished line once the complete ones are taken.
    inbox: Vec<u8>,
    next_id: u64,
    notifications: VecDeque<Notification>,
}

impl Connection {
    pub async fn connect(address: SocketAddr, deadline: Instant) -> Result<Self, RpcError> {
        let stream = timeout_at(deadline, TcpStream::connect(address))
            .await
            .map_err(|_| RpcError::Transport(format!("connecting to {address} timed out")))?
            .map_err(|error| {
                RpcError::Transport(format!("cannot connect to {address}: {error}"))
            })?;
        // Small messages, each wanted at once.
        let _ = stream.set_nodelay(true);
        Ok(Self {
            stream,
            inbox: Vec::new(),
            next_id: 1,
            notifications: VecDeque::new(),
        })
    }

    /// Sends a request and waits for its response, at most `wait`.
    pub async fn call<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: impl Serialize,
        wait: Duration,
    ) -> Result<T, RpcError> {
        let deadline = Instant::now() + wait;
        let id = self.next_id;
        self.next_id += 1;
        let params = serde_json::to_value(params)
            .map_err(|error| RpcError::Transport(format!("cannot encode {method}: {error}")))?;
        let mut line = serde_json::to_vec(&Request::new(id, method, params))
            .map_err(|error| RpcError::Transport(format!("cannot encode {method}: {error}")))?;
        line.push(b'\n');
        let late = || RpcError::Transport(format!("no answer to {method} within {wait:?}"));
        timeout_at(deadline, self.stream.write_all(&line))
            .await
            .map_err(|_| late())?
            .map_err(|error| RpcError::Transport(format!("sending {method} failed: {error}")))?;
        loop {
            while let Some(line) = self.take_line()? {
                if let Some(answer) = self.sort(&line, id) {
                    let value = answer?;
                    return serde_json::from_value(value).map_err(|error| {
                        RpcError::Transport(format!(
                            "the answer to {method} is not understood: {error}"
                        ))
                    });
                }
            }
            let read = timeout_at(deadline, self.stream.read_buf(&mut self.inbox))
                .await
                .map_err(|_| late())?
                .map_err(|error| RpcError::Transport(format!("reading failed: {error}")))?;
            if read == 0 {
                return Err(RpcError::Closed);
            }
        }
    }

    /// Takes in what has arrived without waiting. `Err` when the connection has ended.
    pub fn poll(&mut self) -> Result<(), RpcError> {
        loop {
            let mut chunk = [0u8; 4096];
            match self.stream.try_read(&mut chunk) {
                Ok(0) => return Err(RpcError::Closed),
                Ok(read) => {
                    self.inbox.extend_from_slice(&chunk[..read]);
                    while let Some(line) = self.take_line()? {
                        // No call is waiting: a response here answers a call that gave up.
                        let _ = self.sort(&line, 0);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) => {
                    return Err(RpcError::Transport(format!("reading failed: {error}")));
                }
            }
        }
    }

    /// The events received since the last call of this, oldest first.
    pub fn take_notifications(&mut self) -> Vec<Notification> {
        self.notifications.drain(..).collect()
    }

    /// The next complete line of the inbox, without its line end.
    fn take_line(&mut self) -> Result<Option<Vec<u8>>, RpcError> {
        match self.inbox.iter().position(|&byte| byte == b'\n') {
            Some(end) if end < MAX_LINE => {
                let mut line: Vec<u8> = self.inbox.drain(..=end).collect();
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                Ok(Some(line))
            }
            None if self.inbox.len() < MAX_LINE => Ok(None),
            _ => Err(RpcError::Transport(format!(
                "the server sent a line longer than {MAX_LINE} bytes"
            ))),
        }
    }

    /// Keeps a notification; gives the outcome if the line is the response to request `id`. Anything
    /// else (a response to a call that gave up, something that is not a message) is dropped.
    fn sort(&mut self, line: &[u8], id: u64) -> Option<Result<Value, RpcError>> {
        let value: Value = serde_json::from_slice(line).ok()?;
        if value.get("method").is_some() {
            if let Ok(request) = serde_json::from_value::<Request>(value)
                && request.id.is_none()
                && let Some(name) = request.method.strip_prefix(event::PREFIX)
            {
                self.notifications.push_back(Notification {
                    event: name.to_owned(),
                    params: request.params,
                });
            }
            return None;
        }
        let response: Response = serde_json::from_value(value).ok()?;
        if response.id.as_u64() != Some(id) {
            return None;
        }
        Some(match response.error {
            Some(error) => Err(RpcError::Remote {
                code: error.code,
                message: error.message,
            }),
            None => Ok(response.result.unwrap_or(Value::Null)),
        })
    }
}
