//! The `serve` listener: a TCP address, or a Unix domain socket file that this
//! process creates, clears when stale, and removes on graceful shutdown
//! (`docs/adr/drafts/unix-socket-listener-and-transport-peer-trust.md`).
//!
//! The socket's mode and group are the ordinary `bind(2)` result (process umask
//! and group, or a setgid parent directory's group); the service manager owns
//! who may connect.

use std::{
    fmt, fs, io,
    net::SocketAddr,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    str::FromStr,
};

use anyhow::{Context, Result, bail};
use axum::Router;
use host::error;
use tokio::net::{TcpListener, UnixListener, UnixStream};

use crate::trusted_proxy::TransportPeer;

const UNIX_PREFIX: &str = "unix:";
/// `sun_path` holds 108 bytes, including the terminating NUL.
const MAX_SOCKET_PATH_BYTES: usize = 107;

/// Where `serve` listens, as configured, or as bound once a TCP port is known.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BindAddress {
    /// A TCP address and port.
    Tcp(SocketAddr),
    /// An absolute Unix domain socket path that fits `sun_path`.
    Unix(PathBuf),
}

impl FromStr for BindAddress {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let Some(path) = value.strip_prefix(UNIX_PREFIX) else {
            return value
                .parse()
                .map(Self::Tcp)
                .map_err(|error| format!("invalid bind address {value:?}: {error}"));
        };
        // A relative path would resolve against the working directory, so the
        // proxy configuration and the runtime file could name different files.
        if !path.starts_with('/') {
            return Err(format!("Unix socket path must be absolute: {path:?}"));
        }
        if path.len() > MAX_SOCKET_PATH_BYTES {
            return Err(format!(
                "Unix socket path is longer than {MAX_SOCKET_PATH_BYTES} bytes: {path:?}"
            ));
        }
        Ok(Self::Unix(PathBuf::from(path)))
    }
}

impl fmt::Display for BindAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tcp(address) => write!(f, "{address}"),
            Self::Unix(path) => write!(f, "{UNIX_PREFIX}{}", path.display()),
        }
    }
}

/// A bound listener ready for [`ServeListener::serve`].
pub enum ServeListener {
    /// A TCP listener.
    Tcp(TcpListener),
    /// A Unix domain socket listener.
    Unix(UnixListener),
}

/// The result of [`bind`]: the listener, its bound address, and, for a Unix
/// socket, the guard that removes the socket file when dropped.
pub struct BoundListener {
    /// The listener to serve on.
    pub listener: ServeListener,
    /// The bound address, with an ephemeral TCP port resolved.
    pub address: BindAddress,
    /// Removes the socket file on drop; held past the serve loop so the file
    /// disappears only once admitted work has drained.
    pub socket_file: Option<SocketFile>,
}

/// Binds `address`, first clearing a stale socket file left by an unclean exit.
///
/// # Errors
///
/// Returns an error when the address cannot be bound, when a Unix socket path
/// holds something other than a socket, or when a live server answers there.
pub async fn bind(address: &BindAddress) -> Result<BoundListener> {
    match address {
        BindAddress::Tcp(requested) => {
            let listener = TcpListener::bind(requested)
                .await
                .with_context(|| format!("cannot bind {requested}"))?;
            // `local_addr` cannot fail on a just-bound listener; fall back to
            // the requested address rather than add a never-taken error branch.
            let bound = listener.local_addr().unwrap_or(*requested);
            Ok(BoundListener {
                listener: ServeListener::Tcp(listener),
                address: BindAddress::Tcp(bound),
                socket_file: None,
            })
        }
        BindAddress::Unix(path) => {
            clear_stale_socket(path).await?;
            let listener = UnixListener::bind(path)
                .with_context(|| format!("cannot bind Unix socket {}", path.display()))?;
            let metadata = fs::symlink_metadata(path)
                .with_context(|| format!("cannot inspect bound socket {}", path.display()))?;
            Ok(BoundListener {
                listener: ServeListener::Unix(listener),
                address: BindAddress::Unix(path.clone()),
                socket_file: Some(SocketFile {
                    path: path.clone(),
                    identity: (metadata.dev(), metadata.ino()),
                }),
            })
        }
    }
}

/// Removes a socket file nobody is listening on. The storage lock cannot do
/// this: two instances on different data directories may name one path.
async fn clear_stale_socket(path: &Path) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        metadata => {
            metadata.with_context(|| format!("cannot inspect socket path {}", path.display()))?
        }
    };
    if !metadata.file_type().is_socket() {
        bail!(
            "{} exists and is not a socket; refusing to replace it",
            path.display()
        );
    }
    // Tokio connects without blocking: a live listener whose backlog is full
    // reports `WouldBlock` instead of stalling startup, and counts as live.
    match UnixStream::connect(path).await {
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => fs::remove_file(path)
            .with_context(|| format!("cannot remove stale socket {}", path.display())),
        Ok(_) => bail!("another server is listening on {}", path.display()),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            bail!("another server is listening on {}", path.display())
        }
        Err(error) => {
            Err(error).with_context(|| format!("cannot probe existing socket {}", path.display()))
        }
    }
}

impl ServeListener {
    /// Serves `router` until `shutdown` resolves and in-flight requests drain.
    /// Every request carries its [`TransportPeer`] as connect info.
    ///
    /// # Errors
    ///
    /// Returns an error if the server exits with an error.
    pub async fn serve(
        self,
        router: Router,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> Result<()> {
        let service = router.into_make_service_with_connect_info::<TransportPeer>();
        match self {
            Self::Tcp(listener) => {
                axum::serve(listener, service)
                    .with_graceful_shutdown(shutdown)
                    .await?;
            }
            Self::Unix(listener) => {
                axum::serve(listener, service)
                    .with_graceful_shutdown(shutdown)
                    .await?;
            }
        }
        Ok(())
    }
}

/// The socket file this process bound, removed on drop.
pub struct SocketFile {
    path: PathBuf,
    identity: (u64, u64),
}

impl Drop for SocketFile {
    fn drop(&mut self) {
        // Remove only the socket this process bound: a successor that already
        // replaced the path owns what is there now.
        let ours = fs::symlink_metadata(&self.path).map(|metadata| {
            metadata.file_type().is_socket() && (metadata.dev(), metadata.ino()) == self.identity
        });
        match ours.and_then(|ours| {
            if ours {
                fs::remove_file(&self.path)
            } else {
                Ok(())
            }
        }) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => error::report_swallowed(
                host::error::ErrorKind::Internal,
                host::error::ErrorClass::Transient,
                "server.listener.socket_remove",
                host::error::SwallowedSource::Error(&error),
            ),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
