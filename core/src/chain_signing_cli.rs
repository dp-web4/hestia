//! `hestia chain-signing` — the operator client for activating chain signing on a LEGACY
//! (unsigned) witness chain, against the running daemon. The daemon's half, and what the act
//! does and does not give, is `server::chain_activation`.
//!
//! `status` is the dry run: it reads what an activation would do now and changes nothing.
//! `activate` is irreversible. It is not carried by an operator session: each operator key
//! given (`--key`, plus `--cosign-key` for every further operator the law's irreversible quorum
//! requires) signs a statement naming this one act, over a fresh daemon challenge. This client
//! adds no authority; it can only present signatures the daemon would accept from anyone.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::member_cli::{load_operator_credential, OperatorSession};
use crate::server::chain_activation::activation_statement;

fn text<'a>(v: &'a serde_json::Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("(none)")
}

/// `hestia chain-signing status [--json]`: the state of chain signing and what `activate`
/// would do. Read-only (an operator session, low stakes).
pub fn status(endpoint: &str, key_path: &Path, as_json: bool) -> Result<()> {
    let session = OperatorSession::open(endpoint, key_path)?;
    let s = session.get("/api/chain/signing")?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&s)?);
        return Ok(());
    }
    println!("chain signing: {}", text(&s, "state"));
    println!("  chain id          {}", text(&s, "chain_id"));
    println!("  length            {}", s["length"]);
    println!("  head              #{} {}", s["head_position"], text(&s, "head_hash"));
    println!("  signed from       {}", s["signed_from_position"]);
    println!("  daemon is signing {}", s["signer_installed"]);
    println!("  witness LCT       {}", text(&s, "witness_lct"));
    println!("  witness key       {}", text(&s, "witness_public_key"));
    if let Some(why) = s["witness_unavailable"].as_str() {
        println!("  witness key UNAVAILABLE: {why}");
    }
    println!(
        "  irreversible quorum: {} distinct operator signature(s); {} operator(s) listed",
        s["quorum_need"], s["operators_listed"]
    );
    if s["would_activate"].as_bool() == Some(true) {
        println!(
            "an activation would proceed: the activation row would be the first signed row, at \
             position {} (later if other rows land first); the {} rows before it stay \
             legacy_unsigned",
            s["would_sign_from_position"], s["length"]
        );
        println!("  {}", text(&s, "prefix_note"));
        println!("to activate (IRREVERSIBLE; take a verified backup of the hestia home first):");
        println!(
            "  hestia chain-signing --key <operator-key.json> activate --confirm-chain-id {} \\\n      \
             --min-prefix-len {} --reason '<why>' --backup-verified",
            text(&s, "chain_id"),
            s["length"]
        );
    } else {
        println!("an activation would be REFUSED: {}", text(&s, "refusal"));
    }
    Ok(())
}

/// The terms of one activation, as the operator states them.
pub struct ActivateArgs<'a> {
    pub endpoint: &'a str,
    pub key_path: &'a Path,
    pub cosign_keys: &'a [PathBuf],
    pub reason: &'a str,
    /// The chain id the operator read from `status` and decided on.
    pub confirm_chain_id: &'a str,
    /// The chain length the operator read from `status`.
    pub min_prefix_len: u64,
    /// The operator's own statement that a verified backup exists. Not evidence, and not
    /// recorded: a deliberate stop before an act with no undo.
    pub backup_verified: bool,
}

/// `hestia chain-signing activate ...`: sign and present one activation. Returns the daemon's
/// answer when the chain was activated.
pub fn activate(args: &ActivateArgs<'_>) -> Result<serde_json::Value> {
    if !args.backup_verified {
        bail!(
            "refusing: activation is irreversible. Take a backup of the hestia home (vault and \
             witness.db), verify it restores, then pass --backup-verified"
        );
    }
    if args.reason.trim().is_empty() {
        bail!("a --reason is required: an irreversible act must say why");
    }
    let mut signers = vec![load_operator_credential(args.key_path)?];
    for path in args.cosign_keys {
        let cred = load_operator_credential(path)?;
        if signers.iter().any(|(lct_id, _)| lct_id == &cred.0) {
            bail!("{} is the same operator as another key given", path.display());
        }
        signers.push(cred);
    }

    // The dry run first: the operator's stated terms must match what the daemon holds NOW.
    let session = OperatorSession::open(args.endpoint, args.key_path)?;
    let status = session.get("/api/chain/signing")?;
    if status["would_activate"].as_bool() != Some(true) {
        bail!("the daemon would refuse this activation: {}", text(&status, "refusal"));
    }
    let chain_id = text(&status, "chain_id");
    if chain_id != args.confirm_chain_id {
        bail!(
            "the daemon's chain is {chain_id}, not the chain you confirmed ({})",
            args.confirm_chain_id
        );
    }
    let length = status["length"].as_u64().unwrap_or(0);
    if length < args.min_prefix_len {
        bail!(
            "the daemon's chain holds {length} rows, fewer than the {} you decided on",
            args.min_prefix_len
        );
    }
    let need = status["quorum_need"].as_u64().unwrap_or(0);
    if (signers.len() as u64) < need {
        bail!(
            "the law requires {need} distinct operator signatures for an irreversible act and \
             {} key(s) were given; add --cosign-key for each further operator",
            signers.len()
        );
    }
    let witness_public_key = status["witness_public_key"]
        .as_str()
        .ok_or_else(|| anyhow!("the status carried no witness key"))?;

    let client = reqwest::blocking::Client::builder().timeout(Duration::from_secs(60)).build()?;
    let base = args.endpoint.trim_end_matches('/');
    let challenge: serde_json::Value = client
        .post(format!("{base}/api/operator/challenge"))
        .json(&json!({}))
        .send()
        .context("POST /api/operator/challenge")?
        .error_for_status()
        .map_err(|e| anyhow!("operator challenge refused: {e}"))?
        .json()
        .context("decoding the operator challenge")?;
    let challenge = challenge["challenge"]
        .as_str()
        .ok_or_else(|| anyhow!("the challenge answer carried no 'challenge'"))?;
    let reason = args.reason.trim();
    let statement =
        activation_statement(challenge, chain_id, witness_public_key, args.min_prefix_len, reason);
    let signatures: Vec<serde_json::Value> = signers
        .iter()
        .map(|(lct_id, keypair)| json!({ "lct_id": lct_id, "signature": keypair.sign(&statement).to_hex() }))
        .collect();

    let resp = client
        .post(format!("{base}/api/chain/signing/activate"))
        .json(&json!({
            "challenge": challenge,
            "chain_id": chain_id,
            "witness_public_key": witness_public_key,
            "min_prefix_len": args.min_prefix_len,
            "reason": reason,
            "signatures": signatures,
        }))
        .send()
        .context("POST /api/chain/signing/activate")?;
    let http = resp.status();
    let bytes = resp.bytes().ok();
    let answer = bytes.as_deref().and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok());
    activation_outcome(http, answer)
}

/// What one activation answer establishes. Only the activation handler's own refusal says
/// `"activated": false`, and every such refusal is decided before the transaction, so it alone
/// proves nothing was written. Anything else (the durability middleware's 503 `hestia.not_durable`,
/// which replaces the handler's answer AFTER it ran, an unreadable body, a proxy's error page)
/// cannot say whether the chain was activated: that is reported as unknown, never as a refusal.
fn activation_outcome(
    http: reqwest::StatusCode,
    answer: Option<serde_json::Value>,
) -> Result<serde_json::Value> {
    let answer = answer.unwrap_or(serde_json::Value::Null);
    match answer["activated"].as_bool() {
        Some(true) if http.is_success() => Ok(answer),
        Some(false) => match answer["need"].as_u64() {
            Some(need) => bail!(
                "NOT activated ({http}): the law requires {need} distinct operator signatures and \
                 {} verified; nothing was written",
                answer["have"]
            ),
            None => bail!(
                "NOT activated ({http}): {}; nothing was written",
                answer["error"].as_str().unwrap_or("(no error text)")
            ),
        },
        _ => {
            let why = match (answer["code"].as_str(), answer["error"].as_str()) {
                (Some(code), Some(e)) => format!("{code}: {e}"),
                (Some(code), None) => code.to_string(),
                (None, Some(e)) => e.to_string(),
                (None, None) => "the answer did not say".to_string(),
            };
            bail!(
                "activation outcome UNKNOWN ({http}: {why}). The daemon may have activated chain \
                 signing, and an activation that did happen may not yet be durable. Do NOT retry: \
                 once the daemon is healthy, read `hestia chain-signing status` (signed from, \
                 daemon is signing) and run `hestia chain-verify`"
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::StatusCode;

    fn err(http: StatusCode, answer: Option<serde_json::Value>) -> String {
        format!("{:#}", activation_outcome(http, answer).unwrap_err())
    }

    #[test]
    fn a_handler_refusal_is_reported_as_nothing_written() {
        for (http, body) in [
            (StatusCode::UNAUTHORIZED, json!({"activated": false, "error": "stale challenge"})),
            (StatusCode::CONFLICT, json!({"activated": false, "error": "already signed"})),
            (StatusCode::INTERNAL_SERVER_ERROR, json!({"activated": false, "error": "rolled back"})),
        ] {
            let e = err(http, Some(body));
            assert!(e.starts_with("NOT activated") && e.contains("nothing was written"), "{e}");
        }
        let e = err(StatusCode::ACCEPTED, Some(json!({"activated": false, "have": 1, "need": 2})));
        assert!(e.contains("requires 2 distinct") && e.contains("nothing was written"), "{e}");
    }

    /// Nova's P2 on #1794: the middleware's 503 replaces a handler answer that may have committed.
    #[test]
    fn a_durability_failure_is_unknown_never_a_refusal() {
        let body = json!({"error": "fsync failed", "code": "hestia.not_durable"});
        let e = err(StatusCode::SERVICE_UNAVAILABLE, Some(body));
        assert!(e.contains("outcome UNKNOWN") && e.contains("hestia.not_durable"), "{e}");
        assert!(!e.contains("nothing was written") && !e.contains("NOT activated"), "{e}");
        assert!(e.contains("chain-signing status") && e.contains("chain-verify"), "{e}");
    }

    #[test]
    fn an_unreadable_or_foreign_answer_is_unknown() {
        for (http, answer) in [
            (StatusCode::OK, None),
            (StatusCode::BAD_GATEWAY, None),
            (StatusCode::INTERNAL_SERVER_ERROR, Some(json!("upstream error page"))),
            (StatusCode::INTERNAL_SERVER_ERROR, Some(json!({"error": "panic"}))),
            // a success body under a failure status is not a success
            (StatusCode::SERVICE_UNAVAILABLE, Some(json!({"activated": true}))),
        ] {
            let e = err(http, answer);
            assert!(e.contains("outcome UNKNOWN") && !e.contains("nothing was written"), "{e}");
        }
    }

    #[test]
    fn an_activation_is_returned() {
        let body = json!({"activated": true, "position": 9});
        assert_eq!(activation_outcome(StatusCode::OK, Some(body.clone())).unwrap(), body);
    }
}

/// Print a completed activation.
pub fn report(answer: &serde_json::Value) {
    let evidence = &answer["evidence"];
    println!(
        "chain signing ACTIVATED: the activation row is #{} {}",
        answer["position"],
        text(answer, "witnessEntryHash")
    );
    println!(
        "  {} legacy unsigned rows precede it (last: #{} {})",
        evidence["prefix_len"],
        evidence["last_unsigned_position"],
        text(evidence, "last_unsigned_hash")
    );
    println!("  witness {} key {}", text(evidence, "witness_lct"), text(evidence, "witness_public_key"));
    println!("  authorized by {}", answer["signers"]);
    println!("  {}", text(answer, "note"));
    println!("check it: hestia chain-verify");
}
