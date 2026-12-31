use std::{
    fs,
    io::ErrorKind,
    os::unix::{fs::PermissionsExt, net::UnixListener as StdUnixListener},
    path::Path,
};

use axum::{
    Router,
    extract::{ConnectInfo, Request},
    routing::get,
};
use reqwest::{Client, StatusCode};
use tokio::{
    net::{TcpListener, UnixStream},
    sync::oneshot,
};

use super::{BindAddress, SocketFile, bind, clear_stale_socket};
use crate::create_router_with_trusted_proxies;
use crate::test_support::{short_socket_dir, trace_capture, trace_text, unix_client};
use crate::trusted_proxy::{RequestAddress, TransportPeer, TrustedProxy, TrustedProxyConfig};

#[test]
fn bind_address_round_trips_tcp_and_unix_forms() {
    for value in [
        "127.0.0.1:3000",
        "[::1]:0",
        "unix:/run/jaunder/jaunder.sock",
    ] {
        let address: BindAddress = value.parse().expect(value);
        assert_eq!(address.to_string(), value);
    }
    assert_eq!(
        "unix:/run/j.sock".parse::<BindAddress>(),
        Ok(BindAddress::Unix("/run/j.sock".into()))
    );
}

#[test]
fn bind_address_rejects_invalid_forms() {
    for (value, reason) in [
        ("localhost:3000", "invalid bind address"),
        ("unix:", "must be absolute"),
        ("unix:j.sock", "must be absolute"),
    ] {
        let error = value.parse::<BindAddress>().expect_err(value);
        assert!(error.contains(reason), "{value:?}: {error}");
    }
    let overlong = format!("unix:/{}", "s".repeat(107));
    let error = overlong.parse::<BindAddress>().expect_err("overlong");
    assert!(error.contains("longer than 107 bytes"), "{error}");
}

#[tokio::test]
async fn tcp_bind_resolves_the_ephemeral_port_without_a_socket_file() {
    let bound = bind(&"127.0.0.1:0".parse().unwrap()).await.expect("bind");
    let BindAddress::Tcp(address) = bound.address else {
        unreachable!("a TCP bind reports a TCP address")
    };
    assert_ne!(address.port(), 0);
    assert!(bound.socket_file.is_none());
}

#[tokio::test]
async fn tcp_bind_failure_names_the_address() {
    let taken = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = BindAddress::Tcp(taken.local_addr().unwrap());
    let error = bind(&address).await.err().expect("address in use");
    assert!(
        error.to_string().starts_with("cannot bind 127.0.0.1:"),
        "{error:#}"
    );
}

#[tokio::test]
async fn unix_bind_into_a_missing_directory_fails_with_context() {
    let dir = short_socket_dir().expect("short socket directory");
    let path = dir.path().join("missing").join("j.sock");
    let error = bind(&BindAddress::Unix(path))
        .await
        .err()
        .expect("no parent");
    assert!(
        error.to_string().contains("cannot bind Unix socket"),
        "{error:#}"
    );
}

#[tokio::test]
async fn socket_file_removes_only_the_socket_it_bound() {
    let dir = short_socket_dir().expect("short socket directory");
    let path = dir.path().join("j.sock");

    let bound = bind(&BindAddress::Unix(path.clone())).await.expect("bind");
    drop(bound.socket_file);
    assert!(fs::symlink_metadata(&path).is_err(), "own socket removed");

    let bound = bind(&BindAddress::Unix(path.clone()))
        .await
        .expect("rebind");
    fs::remove_file(&path).unwrap();
    let _replacement = StdUnixListener::bind(&path).unwrap();
    drop(bound.socket_file);
    assert!(
        fs::symlink_metadata(&path).is_ok(),
        "a replacement socket survives"
    );
}

fn capture_drop(socket_file: SocketFile) -> String {
    let (guard, output) = trace_capture();
    drop(socket_file);
    drop(guard);
    trace_text(&output)
}

#[tokio::test]
async fn socket_file_reports_a_failed_removal_but_not_an_absent_one() {
    let dir = short_socket_dir().expect("short socket directory");
    let path = dir.path().join("j.sock");

    let bound = bind(&BindAddress::Unix(path.clone())).await.expect("bind");
    fs::remove_file(&path).unwrap();
    let trace = capture_drop(bound.socket_file.expect("socket file"));
    assert!(trace.is_empty(), "an absent socket is expected: {trace}");

    let bound = bind(&BindAddress::Unix(path.clone()))
        .await
        .expect("rebind");
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o500)).unwrap();
    let trace = capture_drop(bound.socket_file.expect("socket file"));
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        trace.contains("server.listener.socket_remove"),
        "a denied removal is reported: {trace}"
    );
}

// Binding clears a stale socket left by an unclean exit, but refuses a path held
// by a live listener or by something other than a socket, leaving it intact.
#[tokio::test]
async fn unix_bind_replaces_only_a_stale_socket() {
    let dir = short_socket_dir().expect("short socket directory");
    let path = dir.path().join("j.sock");
    let address = BindAddress::Unix(path.clone());

    drop(StdUnixListener::bind(&path).unwrap());
    let bound = bind(&address).await.expect("a stale socket is replaced");
    drop(bound);

    let live = StdUnixListener::bind(&path).unwrap();
    let error = bind(&address).await.err().expect("a live listener refuses");
    assert!(
        error.to_string().contains("another server is listening"),
        "{error:#}"
    );
    drop(live);
    fs::remove_file(&path).unwrap();

    fs::write(&path, "not a socket").unwrap();
    let error = bind(&address).await.err().expect("a regular file refuses");
    assert!(error.to_string().contains("is not a socket"), "{error:#}");
    assert_eq!(fs::read(&path).unwrap(), b"not a socket");
}

#[tokio::test]
async fn stale_probe_counts_a_full_backlog_as_live() {
    let dir = short_socket_dir().expect("short socket directory");
    let path = dir.path().join("j.sock");
    let _live = StdUnixListener::bind(&path).unwrap();
    // Fill the never-accepted backlog until a non-blocking connect would block.
    let mut held = Vec::new();
    loop {
        match UnixStream::connect(&path).await {
            Ok(stream) => held.push(stream),
            Err(error) if error.kind() == ErrorKind::WouldBlock => break,
            Err(error) => panic!("unexpected connect failure: {error}"),
        }
    }
    let error = clear_stale_socket(&path).await.expect_err("live listener");
    assert!(
        error.to_string().contains("another server is listening"),
        "{error:#}"
    );
}

#[tokio::test]
async fn stale_probe_failure_keeps_the_socket_and_its_cause() {
    let dir = short_socket_dir().expect("short socket directory");
    let path = dir.path().join("j.sock");
    drop(StdUnixListener::bind(&path).unwrap());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();

    let error = clear_stale_socket(&path).await.expect_err("probe denied");
    assert!(
        error.to_string().contains("cannot probe existing socket"),
        "{error:#}"
    );
    assert!(fs::symlink_metadata(&path).is_ok(), "the socket is kept");
}

#[tokio::test]
async fn stale_socket_inspection_failure_has_context() {
    let dir = short_socket_dir().expect("short socket directory");
    let inner = dir.path().join("locked");
    fs::create_dir(&inner).unwrap();
    fs::set_permissions(&inner, fs::Permissions::from_mode(0o000)).unwrap();
    let error = clear_stale_socket(&Path::new(&inner).join("j.sock"))
        .await
        .expect_err("search permission denied");
    fs::set_permissions(&inner, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        error.to_string().contains("cannot inspect socket path"),
        "{error:#}"
    );
}

/// Serves a route that reports the request's Transport Peer and resolved
/// address on `bind`, sends one forwarded request through `client`, and
/// returns the route's report.
async fn live_request_address(
    bind_address: BindAddress,
    trusted: &[TrustedProxy],
    client: Client,
) -> String {
    async fn context(request: Request) -> String {
        let peer = request
            .extensions()
            .get::<ConnectInfo<TransportPeer>>()
            .map(|ConnectInfo(peer)| *peer);
        let address = request.extensions().get::<RequestAddress>().copied();
        format!("{peer:?} {address:?}")
    }

    let bound = bind(&bind_address).await.expect("bind listener");
    let trusted_proxies =
        TrustedProxyConfig::new(trusted.iter().copied()).expect("trusted proxy configuration");
    let instance_id = "123e4567-e89b-12d3-a456-426614174000"
        .parse()
        .expect("instance ID");
    let router = create_router_with_trusted_proxies(
        Router::new().route("/", get(context)),
        &instance_id,
        false,
        false,
        trusted_proxies,
    );
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let server = tokio::spawn(bound.listener.serve(router, async move {
        let _ = shutdown_rx.await;
    }));

    let host = match &bound.address {
        BindAddress::Tcp(address) => address.to_string(),
        BindAddress::Unix(_) => "localhost".to_owned(),
    };
    let response = client
        .get(format!("http://{host}/"))
        .header("x-forwarded-for", "203.0.113.10")
        .send()
        .await
        .expect("request live server");
    assert_eq!(response.status(), StatusCode::OK);
    let report = response.text().await.expect("context response");
    shutdown_tx
        .send(())
        .expect("server must still wait for shutdown");
    server
        .await
        .expect("server task")
        .expect("graceful server completion");
    report
}

fn loopback_trust() -> TrustedProxy {
    TrustedProxy::Network("127.0.0.1".parse().expect("loopback CIDR"))
}

#[tokio::test]
async fn live_tcp_server_preserves_connect_info_for_trusted_proxy_context() {
    let report = live_request_address(
        BindAddress::Tcp("127.0.0.1:0".parse().expect("loopback")),
        &[loopback_trust()],
        Client::new(),
    )
    .await;
    assert!(report.starts_with("Some(Tcp(127.0.0.1:"), "{report}");
    assert!(
        report.contains("effective_client_ip: Some(203.0.113.10), outcome: Forwarded"),
        "{report}"
    );
}

#[tokio::test]
async fn live_unix_server_ignores_forwarding_until_unix_peers_are_trusted() {
    let dir = short_socket_dir().expect("short socket directory");
    let path = dir.path().join("j.sock");

    let untrusted = live_request_address(
        BindAddress::Unix(path.clone()),
        &[loopback_trust()],
        unix_client(&path).expect("Unix socket client"),
    )
    .await;
    assert_eq!(
        untrusted,
        "Some(Unix) Some(RequestAddress { transport_peer: Some(Unix), \
         effective_client_ip: None, outcome: Socket })"
    );

    let trusted = live_request_address(
        BindAddress::Unix(path.clone()),
        &[TrustedProxy::UnixPeers],
        unix_client(&path).expect("Unix socket client"),
    )
    .await;
    assert_eq!(
        trusted,
        "Some(Unix) Some(RequestAddress { transport_peer: Some(Unix), \
         effective_client_ip: Some(203.0.113.10), outcome: Forwarded })"
    );
}
