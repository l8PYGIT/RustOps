use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper::{Method, Request, StatusCode, header};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use thiserror::Error;
use tokio::net::UnixStream;

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Error)]
pub enum ClientError {
    #[error(
        "CLI socket '{path}' does not exist; is rustops.service running? (try: sudo systemctl status rustops.service)"
    )]
    SocketMissing { path: PathBuf },

    #[error(
        "permission denied connecting to CLI socket '{path}'; run as root or via `sudo -u rustops rustops ...`"
    )]
    PermissionDenied { path: PathBuf },

    #[error(
        "connection refused on CLI socket '{path}'; rustops-server may have stopped or left a stale socket (check: sudo systemctl status rustops.service)"
    )]
    ConnectionRefused { path: PathBuf },

    #[error("timed out communicating with CLI socket '{path}'")]
    Timeout { path: PathBuf },

    #[error("I/O error on CLI socket '{path}': {source}")]
    Io { path: PathBuf, source: io::Error },

    #[error("server returned HTTP {status}: {message}")]
    Http {
        status: u16,
        code: Option<String>,
        message: String,
        request_id: Option<String>,
    },

    #[error("protocol error: {0}")]
    Protocol(String),
}

#[derive(Debug, Deserialize)]
struct ApiErrorEnvelope {
    error: ApiErrorBody,
}

#[derive(Debug, Deserialize)]
struct ApiErrorBody {
    code: Option<String>,
    message: String,
    request_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CliClient {
    socket_path: PathBuf,
}

impl CliClient {
    pub fn new(socket_path: impl Into<PathBuf>) -> Self {
        Self {
            socket_path: socket_path.into(),
        }
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub async fn get_json<T: DeserializeOwned>(
        &self,
        path_and_query: &str,
    ) -> Result<T, ClientError> {
        let (_, body) = self.request(Method::GET, path_and_query, None).await?;
        serde_json::from_slice(&body)
            .map_err(|e| ClientError::Protocol(format!("invalid JSON response from server: {e}")))
    }

    pub async fn post_json<T: DeserializeOwned>(
        &self,
        path_and_query: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<T, ClientError> {
        let (_, resp_body) = self.request(Method::POST, path_and_query, body).await?;
        serde_json::from_slice(&resp_body)
            .map_err(|e| ClientError::Protocol(format!("invalid JSON response from server: {e}")))
    }

    pub async fn request(
        &self,
        method: Method,
        path_and_query: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<(StatusCode, Vec<u8>), ClientError> {
        let stream = match tokio::time::timeout(
            DEFAULT_CONNECT_TIMEOUT,
            UnixStream::connect(&self.socket_path),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(err)) => return Err(self.map_io_error(err)),
            Err(_) => {
                return Err(ClientError::Timeout {
                    path: self.socket_path.clone(),
                });
            }
        };

        let (mut sender, conn) = http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|e| ClientError::Protocol(format!("HTTP/1.1 handshake failed: {e}")))?;

        tokio::spawn(async move {
            let _ = conn.await;
        });

        let payload_bytes = match body {
            Some(val) => serde_json::to_vec(val).map_err(|e| {
                ClientError::Protocol(format!("failed to serialize request body: {e}"))
            })?,
            None => Vec::new(),
        };

        let mut builder = Request::builder()
            .method(method)
            .uri(path_and_query)
            .header(header::HOST, "localhost")
            .header(header::ACCEPT, "application/json");

        if body.is_some() {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
        }

        let req = builder
            .body(Full::new(Bytes::from(payload_bytes)))
            .map_err(|e| ClientError::Protocol(format!("failed to build HTTP request: {e}")))?;

        let response = tokio::time::timeout(DEFAULT_REQUEST_TIMEOUT, sender.send_request(req))
            .await
            .map_err(|_| ClientError::Timeout {
                path: self.socket_path.clone(),
            })?
            .map_err(|e| ClientError::Protocol(format!("HTTP request failed: {e}")))?;

        let status = response.status();
        let collected =
            tokio::time::timeout(DEFAULT_REQUEST_TIMEOUT, response.into_body().collect())
                .await
                .map_err(|_| ClientError::Timeout {
                    path: self.socket_path.clone(),
                })?
                .map_err(|e| ClientError::Protocol(format!("failed reading response body: {e}")))?;
        let bytes = collected.to_bytes().to_vec();

        if !status.is_success() {
            if let Ok(env) = serde_json::from_slice::<ApiErrorEnvelope>(&bytes) {
                return Err(ClientError::Http {
                    status: status.as_u16(),
                    code: env.error.code,
                    message: env.error.message,
                    request_id: env.error.request_id,
                });
            }
            let text = String::from_utf8_lossy(&bytes).trim().to_owned();
            return Err(ClientError::Http {
                status: status.as_u16(),
                code: None,
                message: if text.is_empty() {
                    status
                        .canonical_reason()
                        .unwrap_or("unknown error")
                        .to_owned()
                } else {
                    text
                },
                request_id: None,
            });
        }

        Ok((status, bytes))
    }

    fn map_io_error(&self, err: io::Error) -> ClientError {
        match err.kind() {
            io::ErrorKind::NotFound => ClientError::SocketMissing {
                path: self.socket_path.clone(),
            },
            io::ErrorKind::PermissionDenied => ClientError::PermissionDenied {
                path: self.socket_path.clone(),
            },
            io::ErrorKind::ConnectionRefused => ClientError::ConnectionRefused {
                path: self.socket_path.clone(),
            },
            _ => ClientError::Io {
                path: self.socket_path.clone(),
                source: err,
            },
        }
    }
}
