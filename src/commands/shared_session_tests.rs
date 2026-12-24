//! A session attached to the shared index server never builds an index of its own.

use super::{SharedSession, INDEX_BUILDS};
use crate::daemon::ipc::{
    read_frame, serve_requests, server_handshake, Handshake, IpcError, SharedIndexTransport,
    Timeouts, UnixTransport, MAX_FRAME_BYTES,
};
use serde_json::{json, Value};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

const HANG: Duration = Duration::from_secs(60);

struct Fake {
    dir: tempfile::TempDir,
    accepted: Arc<AtomicUsize>,
}

fn hello(dir: &std::path::Path) -> Handshake {
    Handshake::local_with(dir, "test-build".into())
}

fn timeouts() -> Timeouts {
    Timeouts {
        request: Duration::from_secs(20),
        status_interval: Duration::from_millis(50),
        status_wait: Duration::from_millis(500),
        ..Timeouts::default()
    }
}

/// A server whose behaviour per accepted connection is `serve(stream, connection_number)`.
fn fake(serve: impl Fn(UnixStream, usize, Handshake) + Send + Sync + 'static) -> Fake {
    // Short path: the socket path must stay under the `sun_path` limit.
    let dir = tempfile::Builder::new()
        .prefix("cxq")
        .tempdir_in("/tmp")
        .unwrap();
    let listener = UnixListener::bind(dir.path().join("s.sock")).unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&accepted);
    let hello = hello(dir.path());
    let serve = Arc::new(serve);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let n = count.fetch_add(1, Ordering::SeqCst);
            let serve = Arc::clone(&serve);
            let hello = hello.clone();
            std::thread::spawn(move || serve(stream, n, hello));
        }
    });
    Fake { dir, accepted }
}

impl Fake {
    fn session(&self, timeouts: Timeouts) -> SharedSession {
        let path = self.dir.path().join("s.sock");
        let hello = hello(self.dir.path());
        SharedSession::new(
            self.dir.path(),
            Box::new(move |_| UnixTransport { path: path.clone() }.connect(&hello, &timeouts)),
        )
    }
}

fn request(id: u64) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
           "params": {"name": "cxpak_graph", "arguments": {"op": "call_graph"}}})
}

/// The response is a tool error for `id` containing every one of `parts`, and nothing was built.
fn assert_error_without_build(response: &Value, id: u64, parts: &[&str]) {
    assert_eq!(INDEX_BUILDS.with(|c| c.get()), 0, "{response}");
    assert_eq!(response["id"], id);
    assert_eq!(response["result"]["isError"], true, "{response}");
    let text = response["result"]["content"][0]["text"].as_str().unwrap();
    for part in parts {
        assert!(text.contains(part), "missing {part:?} in {text:?}");
    }
}

/// The error tells the caller to try again, not to change the request.
fn assert_reconnect_hint(response: &Value) {
    let text = response["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("The next call connects again or starts a new server."),
        "{text}"
    );
    assert!(!text.contains("Narrow"), "{text}");
}

#[test]
fn oversized_reply_is_an_error_naming_the_limit() {
    let fake = fake(|mut s, _, hello| {
        server_handshake(&mut s, &hello, Ok(())).unwrap();
        let _ = serve_requests(
            &mut s,
            64,
            &mut |r| json!({"jsonrpc": "2.0", "id": r["id"], "result": "x".repeat(100)}),
        );
    });
    let mut session = fake.session(timeouts());
    for id in [1, 2] {
        assert_error_without_build(
            &session.tools_call(&request(id)),
            id,
            &["64 byte limit", "focus"],
        );
    }
    assert_eq!(
        fake.accepted.load(Ordering::SeqCst),
        1,
        "the session stays usable"
    );
}

#[test]
fn oversized_frame_on_the_wire_is_an_error_naming_the_limit() {
    let fake = fake(|mut s, _, hello| {
        use std::io::Write;
        server_handshake(&mut s, &hello, Ok(())).unwrap();
        let _ = read_frame(&mut s);
        let _ = s.write_all(&u32::MAX.to_be_bytes());
        std::thread::sleep(HANG);
    });
    let response = fake.session(timeouts()).tools_call(&request(1));
    let limit = format!("{MAX_FRAME_BYTES} byte limit");
    assert_error_without_build(&response, 1, &[&limit, "focus"]);
}

#[test]
fn slow_reply_from_a_live_server_is_awaited() {
    let fake = fake(|mut s, n, hello| {
        if server_handshake(&mut s, &hello, Ok(())).is_err() || n != 0 {
            return;
        }
        let _ = serve_requests(&mut s, MAX_FRAME_BYTES, &mut |r| {
            std::thread::sleep(Duration::from_millis(600));
            json!({"jsonrpc": "2.0", "id": r["id"], "result": "slow"})
        });
    });
    let response = fake.session(timeouts()).tools_call(&request(1));
    assert_eq!(response["result"], "slow", "{response}");
    assert_eq!(INDEX_BUILDS.with(|c| c.get()), 0);
    assert!(
        fake.accepted.load(Ordering::SeqCst) > 1,
        "status checks ran"
    );
}

#[test]
fn server_refusing_status_checks_at_its_client_limit_is_awaited() {
    // Over its client limit the server accepts a connection and drops it unanswered.
    let fake = fake(|mut s, n, hello| {
        if n != 0 {
            return;
        }
        server_handshake(&mut s, &hello, Ok(())).unwrap();
        let _ = serve_requests(&mut s, MAX_FRAME_BYTES, &mut |r| {
            std::thread::sleep(Duration::from_millis(600));
            json!({"jsonrpc": "2.0", "id": r["id"], "result": "slow"})
        });
    });
    let response = fake.session(timeouts()).tools_call(&request(1));
    assert_eq!(response["result"], "slow", "{response}");
    assert_eq!(INDEX_BUILDS.with(|c| c.get()), 0);
    assert!(
        fake.accepted.load(Ordering::SeqCst) > 1,
        "status checks ran"
    );
}

#[test]
fn server_that_stops_answering_is_an_error() {
    let fake = fake(|mut s, n, hello| {
        if n == 0 {
            server_handshake(&mut s, &hello, Ok(())).unwrap();
            let _ = read_frame(&mut s);
        }
        std::thread::sleep(HANG);
    });
    let started = std::time::Instant::now();
    let response = fake.session(timeouts()).tools_call(&request(1));
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_error_without_build(&response, 1, &["did not answer a status check"]);
    assert_reconnect_hint(&response);
}

#[test]
fn server_that_closes_the_connection_is_an_error_and_is_reconnected_to() {
    let fake = fake(|mut s, n, hello| {
        server_handshake(&mut s, &hello, Ok(())).unwrap();
        if n == 0 {
            let _ = read_frame(&mut s);
            return;
        }
        let _ = serve_requests(
            &mut s,
            MAX_FRAME_BYTES,
            &mut |r| json!({"jsonrpc": "2.0", "id": r["id"], "result": "back"}),
        );
    });
    let mut session = fake.session(timeouts());
    let closed = session.tools_call(&request(1));
    assert_error_without_build(&closed, 1, &["closed the connection"]);
    assert_reconnect_hint(&closed);
    assert_eq!(session.tools_call(&request(2))["result"], "back");
    assert_eq!(INDEX_BUILDS.with(|c| c.get()), 0);
}

#[test]
fn server_gone_after_attaching_is_an_error_and_not_a_fallback() {
    let fake = fake(|mut s, _, hello| {
        server_handshake(&mut s, &hello, Ok(())).unwrap();
        let _ = read_frame(&mut s);
    });
    let mut session = fake.session(timeouts());
    session.tools_call(&request(1));
    std::fs::remove_file(fake.dir.path().join("s.sock")).unwrap();
    let gone = session.tools_call(&request(2));
    assert_error_without_build(&gone, 2, &["cannot be reached"]);
    assert_reconnect_hint(&gone);
}

#[test]
fn overall_limit_is_an_error_naming_the_variable() {
    let fake = fake(|mut s, n, hello| {
        if server_handshake(&mut s, &hello, Ok(())).is_err() || n != 0 {
            return;
        }
        let _ = read_frame(&mut s);
        std::thread::sleep(HANG);
    });
    let limited = Timeouts {
        request: Duration::from_millis(300),
        ..timeouts()
    };
    let response = fake.session(limited).tools_call(&request(1));
    assert_error_without_build(
        &response,
        1,
        &[
            "0.3 s limit",
            "CXPAK_INDEX_SERVER_REQ_TIMEOUT_SECS",
            "focus",
        ],
    );
}

#[test]
fn server_absent_at_the_start_means_one_local_build() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = SharedSession::new(
        dir.path(),
        Box::new(|_| Err(IpcError::Unavailable("no server".into()))),
    );
    let response = session.tools_call(&request(1));
    assert_eq!(
        response["result"]["structuredContent"]["status"],
        "indexing"
    );
    assert_eq!(INDEX_BUILDS.with(|c| c.get()), 1);
    session.finish();
}
