//! One HTTP/1.1 call to the running gateway over its admin socket.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper::header::{CONTENT_TYPE, HOST};
use hyper::{Method, Request};
use hyper_util::rt::TokioIo;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::net::UnixStream;
use zeroize::Zeroizing;

use super::ErrorBody;

/// For a body, from the start: growing would leave copies of a secret behind.
const ROOM: usize = 16 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);
/// For the replies that hold a report, which the gateway gives the database
/// 60 s for, so that it is the gateway that says when that runs out.
const REPORT_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("gateway is not running (no socket at {})", .0.display())]
    NotRunning(PathBuf),
    #[error("gateway is not answering on the socket at {}: {reason}", path.display())]
    NotAnswering { path: PathBuf, reason: String },
    /// The gateway's own message.
    #[error("{0}")]
    Refused(String),
}

/// The admin socket of one gateway home.
pub struct Client {
    socket: PathBuf,
}

impl Client {
    /// Fails when there is no socket, so nothing is asked of the operator for a
    /// gateway that is not there.
    pub fn connect_to(socket: &Path) -> Result<Client, ClientError> {
        match std::fs::symlink_metadata(socket) {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                Err(ClientError::NotRunning(socket.to_path_buf()))
            }
            _ => Ok(Client {
                socket: socket.to_path_buf(),
            }),
        }
    }

    pub async fn get<T: DeserializeOwned>(&self, target: &str) -> Result<T, ClientError> {
        self.call(Method::GET, target, Bytes::new(), TIMEOUT).await
    }

    /// `get` for a reply that holds a report, which may take far longer.
    pub async fn get_report<T: DeserializeOwned>(&self, target: &str) -> Result<T, ClientError> {
        self.call(Method::GET, target, Bytes::new(), REPORT_TIMEOUT)
            .await
    }

    pub async fn post<T: DeserializeOwned>(&self, target: &str) -> Result<T, ClientError> {
        self.call(Method::POST, target, Bytes::new(), TIMEOUT).await
    }

    pub async fn delete<T: DeserializeOwned>(&self, target: &str) -> Result<T, ClientError> {
        self.call(Method::DELETE, target, Bytes::new(), TIMEOUT)
            .await
    }

    pub async fn send<T: DeserializeOwned>(
        &self,
        method: Method,
        target: &str,
        body: &impl Serialize,
    ) -> Result<T, ClientError> {
        // It may hold a secret, so it is wiped when sent.
        let mut json = Zeroizing::new(Vec::with_capacity(ROOM));
        serde_json::to_writer(&mut *json, body).map_err(|error| self.not_answering(error))?;
        self.call(method, target, Bytes::from_owner(json), TIMEOUT)
            .await
    }

    fn not_answering(&self, reason: impl ToString) -> ClientError {
        ClientError::NotAnswering {
            path: self.socket.clone(),
            reason: reason.to_string(),
        }
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        target: &str,
        body: Bytes,
        within: Duration,
    ) -> Result<T, ClientError> {
        tokio::time::timeout(within, self.exchange(method, target, body))
            .await
            .map_err(|_| self.not_answering("timed out"))?
    }

    async fn exchange<T: DeserializeOwned>(
        &self,
        method: Method,
        target: &str,
        body: Bytes,
    ) -> Result<T, ClientError> {
        let stream = UnixStream::connect(&self.socket)
            .await
            .map_err(|error| self.not_answering(error))?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|error| self.not_answering(error))?;
        // A failure of the connection shows up in the request below.
        tokio::spawn(connection);
        let request = Request::builder()
            .method(method)
            .uri(target)
            .header(HOST, "torii")
            .header(CONTENT_TYPE, "application/json")
            .body(Full::new(body))
            .map_err(|error| self.not_answering(error))?;
        let reply = sender
            .send_request(request)
            .await
            .map_err(|error| self.not_answering(error))?;
        let status = reply.status();
        let body = reply
            .into_body()
            .collect()
            .await
            .map_err(|error| self.not_answering(error))?
            .to_bytes();
        if status.is_success() {
            return serde_json::from_slice(&body).map_err(|error| self.not_answering(error));
        }
        let refused: ErrorBody =
            serde_json::from_slice(&body).map_err(|error| self.not_answering(error))?;
        Err(ClientError::Refused(refused.error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::READ_TIMEOUT;
    use crate::store::{CALL_TIME, FLUSH_WAIT, REPORT_TIME, TURN_WAIT};

    #[test]
    fn a_report_is_waited_for_longer_than_the_gateway_gives_it() {
        // What the gateway may take: the rows still waiting, the report, and
        // a few calls beside it for `status`.
        assert!(REPORT_TIMEOUT > FLUSH_WAIT + REPORT_TIME + CALL_TIME * 3);
        // Before that, a report may wait for its turn.
        assert!(REPORT_TIMEOUT > TURN_WAIT + FLUSH_WAIT + REPORT_TIME + CALL_TIME);
    }

    #[test]
    fn a_reload_is_waited_for_longer_than_the_gateway_reads_the_file() {
        assert!(TIMEOUT > READ_TIMEOUT * 2);
    }
}
