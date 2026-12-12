//! `hestia chain-signing` on the real binary against a real daemon (#339 / #1322): a LEGACY
//! (unsigned) witness chain is reported by `status`, refused without the law's quorum of
//! operator signatures, activated with it, and then `hestia chain-verify` reports the prefix as
//! `legacy_unsigned` and the suffix as signed, across a daemon restart.

#![cfg(unix)]

use std::fs::File;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const PASSPHRASE: &str = "throwaway-chain-signing-passphrase";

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

/// Kills the daemon when the test ends, however it ends.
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
            panic!("the daemon exited ({status}): {}", std::fs::read_to_string(log).unwrap_or_default());
        }
        assert!(Instant::now() < deadline, "the daemon never listened on {port}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Run one CLI command to completion: (succeeded, stdout, stderr).
fn run(cmd: &mut Command) -> (bool, String, String) {
    let out = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn operator(dir: &Path, name: &str, seed: u8) -> (PathBuf, hestia::vault::OperatorIdentity) {
    let kp = web4_core::crypto::KeyPair::from_secret_bytes(&[seed; 32]);
    let lct_id = web4_core::lct::derive_lct_id(&kp.verifying_key());
    let path = dir.join(name);
    std::fs::write(
        &path,
        json!({ "lct_id": lct_id, "secret_key_hex": hex::encode([seed; 32]) }).to_string(),
    )
    .unwrap();
    let identity = hestia::vault::OperatorIdentity {
        lct_id,
        public_key_hex: hex::encode(kp.public_key_bytes()),
        label: name.into(),
    };
    (path, identity)
}

struct Seat {
    home: PathBuf,
    endpoint: String,
    key: PathBuf,
}

impl Seat {
    fn chain_signing(&self) -> Command {
        let mut cmd = hestia(&self.home);
        cmd.args(["chain-signing", "--endpoint", &self.endpoint, "--key"]).arg(&self.key);
        cmd
    }

    fn status(&self) -> Value {
        let (ok, out, err) = run(self.chain_signing().args(["status", "--json"]));
        assert!(ok, "status failed: {err}");
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"))
    }

    fn activate(&self, chain_id: &str, min_prefix_len: u64, extra: &[&str]) -> (bool, String, String) {
        run(self
            .chain_signing()
            .args(["activate", "--confirm-chain-id", chain_id, "--min-prefix-len"])
            .arg(min_prefix_len.to_string())
            .args(["--reason", "keep the prefix, sign from here"])
            .args(extra))
    }

    /// `hestia chain-verify` over the whole chain: its JSON, and whether it exited zero.
    fn verify(&self) -> (bool, Value) {
        let (ok, out, err) = run(hestia(&self.home).arg("chain-verify"));
        let report = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}\n{err}"));
        (ok, report)
    }
}

#[test]
fn a_legacy_chain_is_activated_by_the_cli_and_verifies_across_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("h");
    let (ok, _, err) = run(hestia(&home).arg("init"));
    assert!(ok, "init failed: {err}");

    // A chain that predates signing: three unsigned rows, written before any daemon ran.
    {
        let key = hestia::storage::storage_key(&home, PASSPHRASE).unwrap();
        let legacy = hestia::storage::SqliteChainStore::open(home.join("witness.db"), key).unwrap();
        for n in 0..3 {
            legacy.append("evt", json!({ "n": n }), "lct:old").unwrap();
        }
    }
    // Two operators in law; the law's default irreversible quorum is two.
    let (key_a, op_a) = operator(dir.path(), "op-a.json", 61);
    let (key_b, op_b) = operator(dir.path(), "op-b.json", 62);
    {
        let mut vault =
            hestia::vault::Vault::open(home.join("vault.enc"), PASSPHRASE.to_string()).unwrap();
        let mut policy = vault.policy().clone();
        policy.operator_access = vec![op_a, op_b];
        vault.set_policy(policy).unwrap();
    }

    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let log = dir.path().join("daemon.log");
    let daemon = serve(&home, port, &log);
    let seat = Seat { home: home.clone(), endpoint: format!("http://127.0.0.1:{port}"), key: key_a };
    let cosign = key_b.to_str().unwrap();

    // The dry run: a legacy chain, nothing signed, an activation would proceed.
    let status = seat.status();
    assert_eq!(status["state"], "legacy_unsigned", "{status}");
    assert_eq!(status["would_activate"], true, "{status}");
    assert_eq!(status["signer_installed"], false);
    assert_eq!(status["quorum_need"], 2);
    let chain_id = status["chain_id"].as_str().unwrap().to_string();
    let seen = status["length"].as_u64().unwrap();
    assert!(seen >= 3, "{status}");
    let (ok, before) = seat.verify();
    assert!(ok, "{before}");
    assert_eq!(before["report"]["signed_valid"], 0);
    assert_eq!(before["report"]["recorded_signed_from"], Value::Null);

    // Refused: no statement of a verified backup; one operator of the two the law requires
    // (stopped by the client, then by the daemon when the client is told there are two);
    // another chain than the one confirmed. None of them activates anything.
    let (ok, _, err) = seat.activate(&chain_id, seen, &["--cosign-key", cosign]);
    assert!(!ok && err.contains("--backup-verified"), "{err}");
    let (ok, _, err) = seat.activate(&chain_id, seen, &["--backup-verified"]);
    assert!(!ok && err.contains("requires 2 distinct operator signatures"), "{err}");
    let (ok, _, err) =
        seat.activate("hestia-chain:not-this-one", seen, &["--backup-verified", "--cosign-key", cosign]);
    assert!(!ok && err.contains("not the chain you confirmed"), "{err}");
    let (ok, _, err) =
        seat.activate(&chain_id, seen + 10_000, &["--backup-verified", "--cosign-key", cosign]);
    assert!(!ok && err.contains("fewer than"), "{err}");
    let (ok, still) = seat.verify();
    assert!(ok, "{still}");
    assert_eq!(still["report"]["signed_valid"], 0, "a refusal signed nothing: {still}");
    assert_eq!(still["report"]["recorded_signed_from"], Value::Null);
    assert_eq!(seat.status()["state"], "legacy_unsigned");

    // The act.
    let (ok, out, err) = seat.activate(&chain_id, seen, &["--backup-verified", "--cosign-key", cosign]);
    assert!(ok, "activation failed: {err}\n{}", std::fs::read_to_string(&log).unwrap_or_default());
    assert!(out.contains("chain signing ACTIVATED"), "{out}");

    let status = seat.status();
    assert_eq!(status["state"], "signed", "{status}");
    assert_eq!(status["signer_installed"], true);
    assert_eq!(status["would_activate"], false);
    let boundary = status["signed_from_position"].as_u64().unwrap();
    assert!(boundary >= seen, "the boundary is past every row seen at the dry run");

    // chain-verify: the prefix is legacy_unsigned, everything from the boundary on verifies.
    let (ok, v) = seat.verify();
    assert!(ok, "{v}");
    assert_eq!(v["link_intact"], true);
    assert_eq!(v["signatures_authentic"], true);
    let report = &v["report"];
    assert_eq!(report["legacy_unsigned"], boundary, "{report}");
    assert_eq!(report["first_signed_position"], boundary);
    assert_eq!(report["recorded_signed_from"], boundary);
    assert_eq!(report["signature_failures"], 0);
    let length = report["length"].as_u64().unwrap();
    assert_eq!(report["signed_valid"].as_u64().unwrap(), length - boundary, "{report}");
    assert_eq!(report["witnesses"].as_object().unwrap().len(), 1);
    assert_eq!(
        report["witnesses"].as_object().unwrap().values().next().unwrap()["witness_lct"],
        v["current_sovereign_lct"]
    );

    // A second activation is refused; the boundary does not move.
    let (ok, _, err) = seat.activate(&chain_id, seen, &["--backup-verified", "--cosign-key", cosign]);
    assert!(!ok && err.contains("already active"), "{err}");
    assert_eq!(seat.status()["signed_from_position"], boundary);

    // Restart: the daemon comes up on an already-signed chain and keeps signing.
    drop(daemon);
    let _daemon = serve(&home, port, &dir.path().join("daemon-2.log"));
    let status = seat.status();
    assert_eq!(status["state"], "signed", "{status}");
    assert_eq!(status["signer_installed"], true);
    assert_eq!(status["signed_from_position"], boundary);
    let (ok, v) = seat.verify();
    assert!(ok, "{v}");
    let report = &v["report"];
    assert_eq!(report["legacy_unsigned"], boundary, "{report}");
    assert_eq!(report["recorded_signed_from"], boundary);
    let grown = report["length"].as_u64().unwrap();
    assert!(grown > length, "the restarted daemon appended rows: {report}");
    assert_eq!(report["signed_valid"].as_u64().unwrap(), grown - boundary, "{report}");
    assert_eq!(report["witnesses"].as_object().unwrap().len(), 1);
}
