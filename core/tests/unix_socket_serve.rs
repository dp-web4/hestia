//! `hestia serve --unix <path>` on the real binary (S2a.0, hestia #1751): a socket that cannot
//! be bound fails the daemon at startup instead of leaving TCP serving without it, and a socket
//! that can be bound answers a real MCP `hestia_connect` with the caller's kernel uid.

#![cfg(unix)]

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const PASSPHRASE: &str = "throwaway-1751-passphrase";

fn hestia(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hestia"));
    cmd.arg("--home")
        .arg(home)
        .env("HOME", home.parent().unwrap())
        .env("HESTIA_HOME", home)
        .env("HESTIA_PASSPHRASE", PASSPHRASE)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

/// Kills the daemon when the test ends, however it ends.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// One JSON-RPC POST to `/mcp` on its own connection. Returns the response head and JSON body.
fn post(sock: &Path, session: Option<&str>, body: &Value) -> (String, Option<Value>) {
    let body = body.to_string();
    let sid = session.map(|s| format!("mcp-session-id: {s}\r\n")).unwrap_or_default();
    let req = format!(
        "POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\n{sid}Content-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    let mut s = UnixStream::connect(sock).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    s.write_all(req.as_bytes()).unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let (head, rest) = raw.split_once("\r\n\r\n").unwrap_or_else(|| panic!("no head: {raw}"));
    assert!(head.starts_with("HTTP/1.1 2"), "{raw}");
    let json = rest
        .find('{')
        .zip(rest.rfind('}'))
        .map(|(a, b)| serde_json::from_str(&rest[a..=b]).unwrap_or_else(|e| panic!("{e}: {raw}")));
    (head.to_string(), json)
}

#[test]
fn serve_unix_fails_fast_on_a_bad_path_and_answers_connect_on_a_good_one() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("h");
    let init = hestia(&home).arg("init").output().unwrap();
    assert!(init.status.success(), "init failed: {init:?}");

    // A regular file where the socket should go: the daemon exits, and says why.
    let occupied = dir.path().join("occupied");
    std::fs::write(&occupied, b"keep me").unwrap();
    let mut bad = Daemon(
        hestia(&home)
            .args(["serve", "--bind", "127.0.0.1:0", "--unix"])
            .arg(&occupied)
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(90);
    let status = loop {
        if let Some(status) = bad.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "the daemon kept serving although its unix socket could not be bound"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(!status.success(), "{status:?}");
    let mut stderr = String::new();
    bad.0.stderr.take().unwrap().read_to_string(&mut stderr).unwrap();
    assert!(stderr.contains("not a socket"), "{stderr}");
    assert_eq!(std::fs::read(&occupied).unwrap(), b"keep me");

    // A free path: the daemon serves it, and a connect over it is the daemon uid's.
    let sock = dir.path().join("h.sock");
    let mut good = Daemon(
        hestia(&home)
            .args(["serve", "--bind", "127.0.0.1:0", "--unix"])
            .arg(&sock)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(90);
    while UnixStream::connect(&sock).is_err() {
        assert!(good.0.try_wait().unwrap().is_none(), "the daemon exited before serving");
        assert!(Instant::now() < deadline, "the socket never came up");
        std::thread::sleep(Duration::from_millis(50));
    }

    let (head, init) = post(
        &sock,
        None,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2024-11-05", "capabilities": {},
            "clientInfo": {"name": "unix-socket-serve-test", "version": "0"}}}),
    );
    assert!(init.is_some_and(|v| v.get("result").is_some()), "initialize failed: {head}");
    let session = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("mcp-session-id").then(|| v.trim().to_string())
        })
        .unwrap_or_else(|| panic!("no mcp-session-id: {head}"));
    post(&sock, Some(&session), &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let (_, reply) = post(
        &sock,
        Some(&session),
        &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
            "name": "hestia_connect",
            "arguments": {"plugin_id": "fixture-member", "host_agent": "unix-socket-serve-test"}}}),
    );
    let out = reply.expect("tools/call returned no body")["result"]["structuredContent"].clone();
    assert_eq!(out["caller"]["basis"], "peercred:daemon-uid", "{out}");
    assert!(out["sessionId"].is_string(), "{out}");
}
