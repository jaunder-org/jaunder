use std::{
    fs,
    os::unix::{fs::PermissionsExt, net::UnixListener as StdUnixListener},
    path::Path,
};

use tempfile::TempDir;
use tokio::net::UnixStream;

use super::{BindAddress, SocketFile, bind, clear_stale_socket};
use crate::test_support::{trace_capture, trace_text};

/// A socket directory short enough for `sun_path`; session temp paths are not.
fn short_dir() -> TempDir {
    tempfile::Builder::new()
        .prefix("jl")
        .tempdir_in("/tmp")
        .expect("short socket directory")
}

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
    let taken = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = BindAddress::Tcp(taken.local_addr().unwrap());
    let error = bind(&address).await.err().expect("address in use");
    assert!(
        error.to_string().starts_with("cannot bind 127.0.0.1:"),
        "{error:#}"
    );
}

#[tokio::test]
async fn unix_bind_into_a_missing_directory_fails_with_context() {
    let dir = short_dir();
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
    let dir = short_dir();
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
    let dir = short_dir();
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

#[tokio::test]
async fn stale_probe_counts_a_full_backlog_as_live() {
    let dir = short_dir();
    let path = dir.path().join("j.sock");
    let _live = StdUnixListener::bind(&path).unwrap();
    // Fill the never-accepted backlog until a non-blocking connect would block.
    let mut held = Vec::new();
    loop {
        match UnixStream::connect(&path).await {
            Ok(stream) => held.push(stream),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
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
    let dir = short_dir();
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
    let dir = short_dir();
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
