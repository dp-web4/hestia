//! `hestia gate appeal` reaches the existing `hestia_appeal` tool on a real daemon (#1802).

#![cfg(unix)]

use std::fs::File;
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const PASSPHRASE: &str = "throwaway-gate-appeal-passphrase";
const MEMBER: &str = "kimi-code";

fn hestia(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hestia"));
    cmd.arg("--home")
        .arg(home)
        .env("HOME", home.parent().unwrap())
        .env("HESTIA_HOME", home)
        .env("HESTIA_PASSPHRASE", PASSPHRASE)
        .env_remove("HESTIA_OPERATOR_KEY")
        .env_remove("HESTIA_OPERATOR_DEV_TOKEN")
        .stdin(Stdio::null());
    cmd
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn serve(home: &Path, port: u16, log: &Path) -> Daemon {
    let out = File::create(log).unwrap();
    let mut daemon = Daemon(
        hestia(home)
            .args(["serve", "--bind", &format!("127.0.0.1:{port}")])
            .stdout(Stdio::from(out.try_clone().unwrap()))
            .stderr(Stdio::from(out))
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return daemon;
        }
        if let Some(status) = daemon.0.try_wait().unwrap() {
            panic!(
                "the daemon exited ({status}): {}",
                std::fs::read_to_string(log).unwrap_or_default()
            );
        }
        assert!(
            Instant::now() < deadline,
            "the daemon never listened on {port}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn run(cmd: &mut Command) -> (bool, String, String) {
    let out = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn appeal(home: &Path, endpoint: &str, deny_hash: &str, reason: &str) -> Command {
    let mut cmd = hestia(home);
    cmd.args([
        "gate",
        "--endpoint",
        endpoint,
        "appeal",
        deny_hash,
        "--as",
        MEMBER,
        "--reason",
        reason,
    ]);
    cmd
}

fn storage_key(home: &Path) -> [u8; 32] {
    hestia::storage::storage_key(home, PASSPHRASE).unwrap()
}

#[test]
fn gate_appeal_reaches_the_witnessed_appeal_channel() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("h");
    let (ok, _, err) = run(hestia(&home).arg("init"));
    assert!(ok, "init failed: {err}");

    let deny_hash = {
        let chain =
            hestia::storage::SqliteChainStore::open(home.join("witness.db"), storage_key(&home))
                .unwrap();
        chain
            .append(
                "policy_decision",
                json!({
                    "plugin_id": MEMBER,
                    "decision": "deny",
                    "rule_name": "test.safety",
                    "tool_name": "Bash",
                    "target": "test-only",
                }),
                "lct:test",
            )
            .unwrap()
            .hash
    };

    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let endpoint = format!("http://127.0.0.1:{port}");
    let daemon = serve(&home, port, &dir.path().join("daemon.log"));

    let (ok, _, err) = run(&mut appeal(&home, &endpoint, &deny_hash, "no"));
    assert!(
        !ok && err.contains("an appeal needs a stated reason"),
        "{err}"
    );

    let reason = "this refusal was wrong because it was only a test fixture";
    let (ok, out, err) = run(&mut appeal(&home, &endpoint, &deny_hash, reason));
    assert!(ok, "gate appeal failed: {err}");
    assert!(err.contains("identity ASSERTED as 'kimi-code'"), "{err}");
    let answer: Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
    assert_eq!(
        answer["deny_hash"].as_str(),
        Some(deny_hash.as_str()),
        "{answer}"
    );
    assert!(answer["witnessEntryHash"].as_str().is_some(), "{answer}");

    let (ok, _, err) = run(&mut appeal(&home, &endpoint, &deny_hash, reason));
    assert!(!ok && err.contains("already under appeal"), "{err}");

    drop(daemon);
    let chain =
        hestia::storage::SqliteChainStore::open(home.join("witness.db"), storage_key(&home))
            .unwrap();
    let appeals: Vec<_> = chain
        .read_recent(100)
        .unwrap()
        .into_iter()
        .filter(|e| e.event_type == "appeal")
        .collect();
    assert_eq!(appeals.len(), 1, "only the valid filing is witnessed");
    let appeal = &appeals[0];
    assert_eq!(
        appeal.event_data["deny_hash"].as_str(),
        Some(deny_hash.as_str())
    );
    assert_eq!(appeal.event_data["plugin_id"].as_str(), Some(MEMBER));
    assert_eq!(appeal.event_data["reason"].as_str(), Some(reason));
}
