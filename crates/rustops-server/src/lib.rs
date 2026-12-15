pub mod agent_client;
pub mod api;
pub mod auth;
pub mod backup;
pub mod config;
pub mod cron;
pub mod crypto;
pub mod db;
pub mod deploy;
pub mod discovery;
pub mod events;
pub mod jobs;
pub mod observability;
pub mod redact;
pub mod supervisor_rpc;
pub mod ui;

use std::fs;
use std::io;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::connect_info::Connected;
use axum::extract::{ConnectInfo, Request};
use axum::middleware::Next;
use axum::response::Response;
use axum::serve::{IncomingStream, Listener};
use tokio::net::{TcpListener, UnixListener, UnixStream};
use tokio_util::sync::CancellationToken;

use crate::api::AppState;
use crate::auth::PeerInfo;

#[derive(Debug, Clone, Copy)]
pub struct UdsConnectInfo {
    pub uid: u32,
}

impl Connected<IncomingStream<'_, AuthorizedUnixListener>> for UdsConnectInfo {
    fn connect_info(stream: IncomingStream<'_, AuthorizedUnixListener>) -> Self {
        *stream.remote_addr()
    }
}

#[derive(Debug)]
pub struct AuthorizedUnixListener {
    inner: UnixListener,
    socket_path: PathBuf,
    allowed_uids: Vec<u32>,
}

impl AuthorizedUnixListener {
    pub fn bind(socket_path: &Path, allowed_uids: Vec<u32>) -> io::Result<Self> {
        if let Some(parent) = socket_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        if fs::symlink_metadata(socket_path).is_ok() {
            fs::remove_file(socket_path)?;
        }

        let inner = UnixListener::bind(socket_path)?;
        fs::set_permissions(socket_path, fs::Permissions::from_mode(0o660))?;

        Ok(Self {
            inner,
            socket_path: socket_path.to_path_buf(),
            allowed_uids,
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

impl Listener for AuthorizedUnixListener {
    type Io = UnixStream;
    type Addr = UdsConnectInfo;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.inner.accept().await {
                Ok((stream, _)) => match stream.peer_cred() {
                    Ok(cred) => {
                        let uid = cred.uid();
                        if self.allowed_uids.contains(&uid) {
                            return (stream, UdsConnectInfo { uid });
                        }
                        tracing::warn!(
                            uid,
                            pid = ?cred.pid(),
                            "rejected unauthorized peer on CLI unix socket"
                        );
                        drop(stream);
                    }
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            "failed to read SO_PEERCRED on CLI unix socket; dropping connection"
                        );
                        drop(stream);
                    }
                },
                Err(err) => {
                    tracing::error!(error = %err, "error accepting CLI unix socket connection");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(UdsConnectInfo {
            uid: unsafe { libc::geteuid() },
        })
    }
}

pub async fn serve_with_listeners(
    state: Arc<AppState>,
    tcp_listener: TcpListener,
    unix_listener: AuthorizedUnixListener,
    shutdown: CancellationToken,
) -> io::Result<()> {
    let unix_socket_path = unix_listener.socket_path().to_path_buf();
    let events_for_shutdown = Arc::clone(&state.events);
    let base_router = api::build_router(state);

    let tcp_router = base_router
        .clone()
        .layer(axum::middleware::from_fn(inject_tcp_peer_info));
    let unix_router = base_router.layer(axum::middleware::from_fn(inject_unix_peer_info));

    let tcp_svc = tcp_router.into_make_service_with_connect_info::<SocketAddr>();
    let unix_svc = unix_router.into_make_service_with_connect_info::<UdsConnectInfo>();

    let tcp_shutdown = shutdown.clone();
    let unix_shutdown = shutdown;

    let tcp_fut = axum::serve(tcp_listener, tcp_svc).with_graceful_shutdown(async move {
        tcp_shutdown.cancelled().await;
        events_for_shutdown.close();
    });
    let unix_fut = axum::serve(unix_listener, unix_svc).with_graceful_shutdown(async move {
        unix_shutdown.cancelled().await;
    });

    let res = tokio::try_join!(tcp_fut, unix_fut);
    let _ = fs::remove_file(&unix_socket_path);
    res.map(|_| ())
}

async fn inject_tcp_peer_info(mut req: Request, next: Next) -> Response {
    if let Some(ConnectInfo(addr)) = req.extensions().get::<ConnectInfo<SocketAddr>>().copied() {
        req.extensions_mut().insert(PeerInfo::Tcp(addr));
    }
    next.run(req).await
}

async fn inject_unix_peer_info(mut req: Request, next: Next) -> Response {
    if let Some(ConnectInfo(info)) = req
        .extensions()
        .get::<ConnectInfo<UdsConnectInfo>>()
        .copied()
    {
        req.extensions_mut()
            .insert(PeerInfo::UnixCli { uid: info.uid });
    }
    next.run(req).await
}
