//! Activating chain signing on a LEGACY witness chain: the operator path #339 / #1322 left open.
//!
//! A chain that already holds unsigned rows is never signed as a side effect of startup
//! (`SqliteChainStore::install_witness_signer` returns `LegacyDeferred`). Starting to sign it
//! records a boundary after an unsigned prefix, forever, so it is its own act with its own
//! evidence. This module is that act, on the running daemon (which holds the store, the witness
//! key and the cached chain length):
//!
//! - `GET /api/chain/signing` (operator session): the status / dry run. Reads only.
//! - `POST /api/chain/signing/activate`: the act. It is NOT admitted by an operator session.
//!   A session is one strong-evidence event reused for reversible acts
//!   (`operator_auth::SESSION_TTL_SECS`); this act cannot be undone, so it re-collects evidence:
//!   every authorizing operator signs a statement naming THIS act (a fresh single-use
//!   challenge, the chain id, the witness key, the prefix length the decision was made on, and
//!   the reason), and the distinct valid signers are counted against the law's
//!   `irreversible_quorum`.
//!
//! The effect is one chain row, [`ACTIVATED_EVENT`], which is the first signed row: it records
//! where the unsigned prefix ended (length, last position, last hash), the chain id, the witness
//! LCT and key, the policy generation, the stated reason and the operator signatures relied on.
//! `signed_from_position` is that row's own position. The store decides and writes in one
//! transaction, so a refused activation writes nothing at all (it is not witnessed on the chain;
//! it is logged).
//!
//! WHAT THIS DOES NOT GIVE. The prefix is not authenticated. Its rows were written unsigned, and
//! anyone holding the storage key could have rewritten them, and re-linked their hashes, before
//! activation. The activation row pins the prefix as it stood at that moment (its last hash
//! commits to every earlier row through the legacy link), so a rewrite AFTER activation breaks
//! the signed row's `prev_hash`; it says nothing about what happened before.
//!
//! ```text
//! surface: POST /api/chain/signing/activate   act: start signing a legacy witness chain (records signed_from_position)
//! S: high/irreversible [construct: ACTIVATION_STAKES; no path removes a signing boundary]
//! R: pass [construct: reachability admits nothing; activate_chain_signing requires operator signatures]
//! W: pass [construct: activation_statement signed per act, verified by VaultPolicyState::authorize_operator]
//! O: pass [construct: activate_chain_signing checks, then LegacyActivationRefusal checks, before the first tx.execute in append_inner]
//! A: pass [construct: SqliteChainStore::activate_signing_with_record - row, signature and boundary in one transaction; activation_record carries the evidence]
//! V: present [construct: operator_auth::authorize(Stakes::Irreversible) - law quorum of distinct per-act signers, else 202 and nothing written]
//! verdict: PASS
//! surface: GET /api/chain/signing   act: none (read-only status)
//! S: low/reversible   R: n/a   W: pass [construct: operator_gate session]   O: n/a   A: n/a   V: n/a
//! verdict: PASS
//! ```

use axum::{extract::State, http::StatusCode, response::IntoResponse, Json};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;

use crate::server::operator_auth::{authorize, AuthzOutcome, Stakes, CHALLENGE_TTL_SECS};
use crate::server::state::{ServerState, SharedState};
use crate::storage::{
    ChainEntry, ChainWitnessSigner, LegacyActivationEvidence, LegacyActivationRefusal,
};

/// The activation row's event type. Daemon-written only (reserved in `handler`).
pub const ACTIVATED_EVENT: &str = "chain_signing_activated";
/// Domain of the statement each authorizing operator signs.
pub const ACTIVATION_STATEMENT_DOMAIN: &str = "hestia:chain-signing-activation:v1";
/// The act's stakes classification, recorded in the row.
pub const ACTIVATION_STAKES: &str = "high/irreversible";
/// What the status and the row both say about the prefix.
pub const PREFIX_NOTE: &str = "Rows before signed_from_position were written unsigned. This row \
    records what the chain held when signing began; it does not authenticate those rows.";

const MAX_REASON_BYTES: usize = 512;
const MAX_SIGNATURES: usize = 16;

/// The exact bytes an operator signs to authorize one activation. Length-delimited fields
/// (u64 big-endian length, then the UTF-8 bytes), domain first, so no field can run into the
/// next. `challenge` is the daemon's single-use nonce: a signature is good for one attempt.
pub fn activation_statement(
    challenge: &str,
    chain_id: &str,
    witness_public_key: &str,
    min_prefix_len: u64,
    reason: &str,
) -> Vec<u8> {
    let min_prefix_len = min_prefix_len.to_string();
    let mut out = Vec::new();
    for field in [
        ACTIVATION_STATEMENT_DOMAIN,
        challenge,
        chain_id,
        witness_public_key,
        min_prefix_len.as_str(),
        reason,
    ] {
        out.extend_from_slice(&(field.len() as u64).to_be_bytes());
        out.extend_from_slice(field.as_bytes());
    }
    out
}

/// One operator's signature over [`activation_statement`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActivationSignature {
    pub lct_id: String,
    /// Lowercase hex Ed25519 signature.
    pub signature: String,
}

/// The body of `POST /api/chain/signing/activate`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActivationRequest {
    /// A nonce from `POST /api/operator/challenge`, unused.
    pub challenge: String,
    /// The chain the operator decided to activate (from the status).
    pub chain_id: String,
    /// The witness key the operator saw in the status (hex).
    pub witness_public_key: String,
    /// The chain length the operator saw in the status. The chain may have grown since; it
    /// must not be shorter.
    pub min_prefix_len: u64,
    pub reason: String,
    pub signatures: Vec<ActivationSignature>,
}

/// Why an activation did not happen. None of these has written anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivationRefusal {
    /// The request is malformed.
    BadRequest(String),
    /// The evidence does not authorize the act.
    Unauthorized(String),
    /// Valid signatures, fewer distinct signers than the law requires for an irreversible act.
    RequiresQuorum { have: u32, need: u32 },
    /// The chain, or the witness key, is not in a state this act applies to.
    Conflict(String),
    /// The append itself failed; the transaction rolled back.
    Failed(String),
}

impl ActivationRefusal {
    fn status(&self) -> StatusCode {
        match self {
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            Self::RequiresQuorum { .. } => StatusCode::ACCEPTED,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::Failed(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    fn body(&self) -> serde_json::Value {
        match self {
            Self::RequiresQuorum { have, need } => json!({
                "activated": false,
                "escalate": "activating chain signing is irreversible and requires a quorum of \
                             distinct operator signatures over the activation statement",
                "have": have,
                "need": need,
            }),
            Self::BadRequest(e) | Self::Unauthorized(e) | Self::Conflict(e) | Self::Failed(e) => {
                json!({ "activated": false, "error": e })
            }
        }
    }
}

impl std::fmt::Display for ActivationRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RequiresQuorum { have, need } => {
                write!(f, "requires {need} distinct operator signatures, have {have}")
            }
            Self::BadRequest(e) | Self::Unauthorized(e) | Self::Conflict(e) | Self::Failed(e) => {
                f.write_str(e)
            }
        }
    }
}

/// A completed activation.
#[derive(Debug, Clone)]
pub struct ActivationDone {
    pub entry: ChainEntry,
    pub evidence: LegacyActivationEvidence,
    pub signers: Vec<String>,
}

/// What `GET /api/chain/signing` reports: the state of chain signing and what an activation
/// would do now. Evidence for the operator's decision, read without writing anything.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ChainSigningStatus {
    /// `empty`, `legacy_unsigned`, `signed`, or `unreadable` (malformed boundary record).
    pub state: &'static str,
    pub length: u64,
    pub chain_id: Option<String>,
    pub head_position: Option<u64>,
    pub head_hash: Option<String>,
    pub signed_from_position: Option<u64>,
    /// Whether this daemon is signing rows right now.
    pub signer_installed: bool,
    pub witness_lct: Option<String>,
    pub witness_public_key: Option<String>,
    /// Why the witness key cannot be used, when it cannot.
    pub witness_unavailable: Option<String>,
    /// Distinct operator signatures the law requires for an irreversible act.
    pub quorum_need: u32,
    pub operators_listed: usize,
    /// Whether an activation carrying a full quorum would proceed now.
    pub would_activate: bool,
    /// Why it would not.
    pub refusal: Option<String>,
    /// The position the activation row would take if nothing else is appended first.
    pub would_sign_from_position: Option<u64>,
    pub statement_domain: &'static str,
    pub prefix_note: &'static str,
}

impl ServerState {
    /// The witness signer an activation would install: the persisted Society key, and only if
    /// it is the sovereign this daemon loaded (the same rule startup applies).
    fn activation_witness(&self) -> Result<ChainWitnessSigner, String> {
        match crate::sovereign::Sovereign::chain_witness_signer(&self.vault) {
            Ok(signer) if signer.witness_lct() == self.sovereign.lct_id() => Ok(signer),
            Ok(signer) => Err(format!(
                "persisted witness LCT {} is not the loaded sovereign {}",
                signer.witness_lct(),
                self.sovereign.lct_id()
            )),
            Err(e) => Err(format!("{e:#}")),
        }
    }

    /// The status / dry run. Reads the chain and the vault; writes nothing.
    pub fn chain_signing_status(&self) -> ChainSigningStatus {
        let head = self.chain_store.read_recent(1).ok().and_then(|mut rows| rows.pop());
        let length = head.as_ref().map(|e| e.chain_position + 1).unwrap_or(0);
        let boundary = self.chain_store.signed_from();
        let witness = self.activation_witness();
        let law = self.vault.policy();
        let (quorum_need, operators_listed) = (law.irreversible_quorum(), law.operator_access.len());
        let state = match (&boundary, length) {
            (Err(_), _) => "unreadable",
            (Ok(Some(_)), _) => "signed",
            (Ok(None), 0) => "empty",
            (Ok(None), _) => "legacy_unsigned",
        };
        let refusal = match (&boundary, length) {
            (Err(e), _) => Some(format!("the signing boundary record cannot be read: {e:#}")),
            (Ok(Some(signed_from)), _) => Some(
                LegacyActivationRefusal::AlreadySigned { signed_from: *signed_from }.to_string(),
            ),
            (Ok(None), 0) => Some(LegacyActivationRefusal::EmptyChain.to_string()),
            (Ok(None), _) => match &witness {
                Err(why) => Some(format!("no chain witness key is available: {why}")),
                Ok(_) if (operators_listed as u64) < u64::from(quorum_need) => Some(format!(
                    "the law requires {quorum_need} distinct operator signatures for an \
                     irreversible act and lists {operators_listed} operator(s)"
                )),
                Ok(_) => None,
            },
        };
        ChainSigningStatus {
            state,
            length,
            chain_id: self.chain_store.chain_id(),
            head_position: head.as_ref().map(|e| e.chain_position),
            head_hash: head.as_ref().map(|e| e.hash.clone()),
            signed_from_position: boundary.ok().flatten(),
            signer_installed: self.chain_store.witness_signer().is_some(),
            witness_lct: witness.as_ref().ok().map(|w| w.witness_lct().to_string()),
            witness_public_key: witness.as_ref().ok().map(|w| w.public_key_hex().to_string()),
            witness_unavailable: witness.as_ref().err().cloned(),
            quorum_need,
            operators_listed,
            would_activate: refusal.is_none(),
            would_sign_from_position: refusal.is_none().then_some(length),
            refusal,
            statement_domain: ACTIVATION_STATEMENT_DOMAIN,
            prefix_note: PREFIX_NOTE,
        }
    }

    /// Activate chain signing on a legacy chain. Every check precedes the one write, and the
    /// write is one transaction (`SqliteChainStore::activate_signing_with_record`), so `Err`
    /// means the chain, its metadata and the installed signer are exactly as they were. The
    /// only thing a refused attempt changes is in memory: its challenge is spent.
    pub fn activate_chain_signing(
        &mut self,
        req: &ActivationRequest,
        now: u64,
    ) -> Result<ActivationDone, ActivationRefusal> {
        use ActivationRefusal::{BadRequest, Conflict, Failed, RequiresQuorum, Unauthorized};

        let reason = req.reason.trim();
        if reason.is_empty() {
            return Err(BadRequest("a reason is required: an irreversible act must say why".into()));
        }
        if reason.len() > MAX_REASON_BYTES {
            return Err(BadRequest(format!("the reason exceeds {MAX_REASON_BYTES} bytes")));
        }
        if req.signatures.is_empty() || req.signatures.len() > MAX_SIGNATURES {
            return Err(BadRequest(format!(
                "between 1 and {MAX_SIGNATURES} operator signatures are required"
            )));
        }
        if req.chain_id.is_empty() || req.witness_public_key.is_empty() {
            return Err(BadRequest("chain_id and witness_public_key are required".into()));
        }

        // W: the challenge is spent first, so a captured request cannot be replayed and a bad
        // attempt cannot be ground against one nonce.
        if !self.operator_challenges.consume(&req.challenge, now, CHALLENGE_TTL_SECS) {
            return Err(Unauthorized("the challenge is unknown, expired or already used".into()));
        }
        let statement = activation_statement(
            &req.challenge,
            &req.chain_id,
            &req.witness_public_key,
            req.min_prefix_len,
            reason,
        );
        let law = self.vault.policy();
        let mut signers: Vec<(String, String, String)> = Vec::new();
        for presented in &req.signatures {
            if signers.iter().any(|(lct, _, _)| lct == &presented.lct_id) {
                return Err(BadRequest(format!("{} signed more than once", presented.lct_id)));
            }
            let signature: Option<[u8; 64]> = hex::decode(presented.signature.trim())
                .ok()
                .and_then(|raw| raw.try_into().ok());
            let operator = signature.and_then(|bytes| {
                law.authorize_operator(
                    &presented.lct_id,
                    &statement,
                    &web4_core::crypto::SignatureBytes::from_bytes(bytes),
                )
            });
            let Some(operator) = operator else {
                // One bad signature refuses the act: the evidence presented is not what it claims.
                return Err(Unauthorized(format!(
                    "{} is not a law-listed operator, or its signature does not verify over \
                     this activation statement",
                    presented.lct_id
                )));
            };
            signers.push((
                operator.lct_id.clone(),
                operator.public_key_hex.trim().to_string(),
                presented.signature.trim().to_string(),
            ));
        }
        let signer_ids: Vec<String> = signers.iter().map(|(lct, _, _)| lct.clone()).collect();
        // V: the law's quorum for the irreversible tail, over fresh per-act signers.
        let quorum_need = law.irreversible_quorum();
        match authorize(law, Stakes::Irreversible, &signer_ids) {
            AuthzOutcome::Authorized { .. } => {}
            AuthzOutcome::RequiresQuorum { have, need, .. } => {
                return Err(RequiresQuorum { have, need });
            }
            AuthzOutcome::Denied { reason, .. } => return Err(Unauthorized(reason)),
        }

        let witness = self
            .activation_witness()
            .map_err(|why| Conflict(format!("no chain witness key is available: {why}")))?;
        if witness.public_key_hex() != req.witness_public_key {
            return Err(Conflict(format!(
                "the chain witness key is {}, not the key this activation names ({})",
                witness.public_key_hex(),
                req.witness_public_key
            )));
        }
        // The activation row is witnessed under the law in force, like every later row.
        witness.set_policy_generation(&self.build_publication().policy_generation());

        let challenge = req.challenge.clone();
        let min_prefix_len = req.min_prefix_len;
        let build = move |evidence: &LegacyActivationEvidence| {
            Ok(activation_record(evidence, reason, &challenge, min_prefix_len, quorum_need, &signers))
        };
        let (entry, evidence) = self
            .chain_store
            .activate_signing_with_record(
                Arc::new(witness),
                &req.chain_id,
                req.min_prefix_len,
                ACTIVATED_EVENT,
                &self.sovereign_lct,
                &build,
            )
            .map_err(|e| match e.downcast_ref::<LegacyActivationRefusal>() {
                Some(refusal) => Conflict(refusal.to_string()),
                None => Failed(format!("chain signing was NOT activated: {e:#}")),
            })?;
        Ok(ActivationDone { entry, evidence, signers: signer_ids })
    }
}

/// The activation row's event data: the act, its stakes, and the evidence relied on.
fn activation_record(
    evidence: &LegacyActivationEvidence,
    reason: &str,
    challenge: &str,
    min_prefix_len: u64,
    quorum_need: u32,
    signers: &[(String, String, String)],
) -> serde_json::Value {
    json!({
        "version": 1,
        "stakes": ACTIVATION_STAKES,
        "chain_id": evidence.chain_id,
        "prefix_len": evidence.prefix_len,
        "last_unsigned_position": evidence.last_unsigned_position,
        "last_unsigned_hash": evidence.last_unsigned_hash,
        "signed_from_position": evidence.signed_from_position,
        "witness_lct": evidence.witness_lct,
        "witness_public_key": evidence.witness_public_key,
        "policy_generation": evidence.policy_generation,
        "reason": reason,
        "authorization": {
            "verdict": "authorized",
            "evidence": "operator-lct-signature-per-act",
            "statement_domain": ACTIVATION_STATEMENT_DOMAIN,
            "challenge": challenge,
            "min_prefix_len": min_prefix_len,
            "quorum_need": quorum_need,
            "signers": signers.iter().map(|(lct_id, public_key, signature)| json!({
                "lct_id": lct_id,
                "public_key": public_key,
                "signature": signature,
            })).collect::<Vec<_>>(),
        },
        "prefix_authenticated": false,
        "note": PREFIX_NOTE,
    })
}

/// Re-check an activation row's operator signatures from the row alone: rebuild the statement
/// from the recorded fields and verify each recorded signature under the key recorded beside
/// it. Returns the LCT ids whose signatures verify. Evidence, not a verdict: whether those keys
/// were operators the reader accepts is the reader's to decide.
pub fn verify_activation_record(event_data: &serde_json::Value) -> Result<Vec<String>, String> {
    let text = |v: &serde_json::Value, k: &str| {
        v.get(k).and_then(|x| x.as_str()).map(str::to_string).ok_or(format!("missing {k}"))
    };
    let auth = event_data.get("authorization").ok_or("missing authorization")?;
    if text(auth, "statement_domain")? != ACTIVATION_STATEMENT_DOMAIN {
        return Err("unknown statement domain".into());
    }
    let min_prefix_len =
        auth.get("min_prefix_len").and_then(|v| v.as_u64()).ok_or("missing min_prefix_len")?;
    let statement = activation_statement(
        &text(auth, "challenge")?,
        &text(event_data, "chain_id")?,
        &text(event_data, "witness_public_key")?,
        min_prefix_len,
        &text(event_data, "reason")?,
    );
    let signers = auth.get("signers").and_then(|v| v.as_array()).ok_or("missing signers")?;
    let mut verified = Vec::new();
    for signer in signers {
        let lct_id = text(signer, "lct_id")?;
        let key: [u8; 32] = hex::decode(text(signer, "public_key")?)
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or(format!("{lct_id}: public_key is not 32 hex bytes"))?;
        let signature: [u8; 64] = hex::decode(text(signer, "signature")?)
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or(format!("{lct_id}: signature is not 64 hex bytes"))?;
        web4_core::crypto::PublicKey::from_bytes(&key)
            .map_err(|e| format!("{lct_id}: {e}"))?
            .verify(&statement, &web4_core::crypto::SignatureBytes::from_bytes(signature))
            .map_err(|_| format!("{lct_id}: signature does not verify over the statement"))?;
        verified.push(lct_id);
    }
    Ok(verified)
}

/// `GET /api/chain/signing` (behind the operator gate): the status / dry run.
pub async fn chain_signing_status(State(state): State<SharedState>) -> impl IntoResponse {
    let s = state.lock().await;
    Json(s.chain_signing_status())
}

/// `POST /api/chain/signing/activate`: the act. Mounted outside the session gate on purpose:
/// a session token is not evidence for an irreversible act, and this handler admits nothing
/// without per-act operator signatures (see the module docs). An unsigned or under-signed
/// request reaches no write.
pub async fn chain_signing_activate(
    State(state): State<SharedState>,
    Json(req): Json<ActivationRequest>,
) -> impl IntoResponse {
    let now = super::state::unix_now();
    let mut s = state.lock().await;
    match s.activate_chain_signing(&req, now) {
        Ok(done) => {
            eprintln!(
                "[hestia] chain signing ACTIVATED at position {} ({} legacy unsigned rows \
                 before it) by {}",
                done.entry.chain_position,
                done.evidence.prefix_len,
                done.signers.join(", ")
            );
            (
                StatusCode::OK,
                Json(json!({
                    "activated": true,
                    "witnessEntryHash": done.entry.hash,
                    "position": done.entry.chain_position,
                    "evidence": done.evidence,
                    "signers": done.signers,
                    "note": PREFIX_NOTE,
                })),
            )
        }
        Err(refusal) => {
            eprintln!("[hestia] chain signing activation REFUSED, nothing written: {refusal}");
            (refusal.status(), Json(refusal.body()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{SqliteChainStore, WitnessInstall};
    use crate::vault::{OperatorIdentity, Vault};
    use tempfile::TempDir;
    use web4_core::crypto::KeyPair;

    /// A daemon state opened on a chain that already holds `rows` unsigned rows.
    fn legacy_state(rows: u64) -> (TempDir, ServerState) {
        let dir = TempDir::new().unwrap();
        let vault = Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        {
            let key = crate::storage::storage_key(dir.path(), "p").unwrap();
            let legacy = SqliteChainStore::open(dir.path().join("witness.db"), key).unwrap();
            for n in 0..rows {
                legacy.append("evt", json!({"n": n}), "lct:old").unwrap();
            }
        }
        let state = ServerState::open(vault, dir.path(), "p").unwrap();
        (dir, state)
    }

    fn reopen(dir: &TempDir) -> ServerState {
        let vault = Vault::open(dir.path().join("v.enc"), "p".into()).unwrap();
        ServerState::open(vault, dir.path(), "p").unwrap()
    }

    /// List `n` operators in law, with the given irreversible quorum.
    fn operators(state: &mut ServerState, n: u8, quorum: Option<u32>) -> Vec<(String, KeyPair)> {
        let ops: Vec<(String, KeyPair)> = (0..n)
            .map(|i| {
                let kp = KeyPair::from_secret_bytes(&[40 + i; 32]);
                (web4_core::lct::derive_lct_id(&kp.verifying_key()), kp)
            })
            .collect();
        let mut policy = state.vault.policy().clone();
        policy.operator_access = ops
            .iter()
            .map(|(lct_id, kp)| OperatorIdentity {
                lct_id: lct_id.clone(),
                public_key_hex: hex::encode(kp.public_key_bytes()),
                label: "test operator".into(),
            })
            .collect();
        policy.operator_irreversible_quorum = quorum;
        state.vault.set_policy(policy).unwrap();
        ops
    }

    /// A request for the chain as the status reports it now, signed by `signers`.
    fn request(state: &mut ServerState, signers: &[&(String, KeyPair)]) -> ActivationRequest {
        request_at(state, signers, 1_000)
    }

    fn request_at(state: &mut ServerState, signers: &[&(String, KeyPair)], now: u64) -> ActivationRequest {
        let status = state.chain_signing_status();
        let challenge = state.operator_challenges.issue(now);
        let chain_id = status.chain_id.unwrap_or_else(|| "hestia-chain:none".into());
        let witness_public_key = status.witness_public_key.unwrap_or_else(|| "00".repeat(32));
        let reason = "keep the prefix, sign from here";
        let statement =
            activation_statement(&challenge, &chain_id, &witness_public_key, status.length, reason);
        ActivationRequest {
            challenge,
            chain_id,
            witness_public_key,
            min_prefix_len: status.length,
            reason: reason.into(),
            signatures: signers
                .iter()
                .map(|(lct_id, kp)| ActivationSignature {
                    lct_id: lct_id.clone(),
                    signature: kp.sign(&statement).to_hex(),
                })
                .collect(),
        }
    }

    /// Everything a refusal must leave alone, as one comparable value.
    fn fingerprint(state: &ServerState) -> (crate::storage::ChainVerification, Option<u64>, bool, u64) {
        (
            state.chain_store.verify_chain().unwrap(),
            state.chain_store.signed_from().unwrap(),
            state.chain_store.witness_signer().is_some(),
            state.chain_store.len().unwrap(),
        )
    }

    #[test]
    fn the_statement_is_length_delimited_and_binds_every_field() {
        let base = activation_statement("c", "chain", "key", 7, "why");
        assert!(base.starts_with(&(ACTIVATION_STATEMENT_DOMAIN.len() as u64).to_be_bytes()));
        for other in [
            activation_statement("d", "chain", "key", 7, "why"),
            activation_statement("c", "chain2", "key", 7, "why"),
            activation_statement("c", "chain", "key2", 7, "why"),
            activation_statement("c", "chain", "key", 8, "why"),
            activation_statement("c", "chain", "key", 7, "why not"),
            // A boundary moved between two fields is a different statement.
            activation_statement("c", "chai", "nkey", 7, "why"),
        ] {
            assert_ne!(base, other);
        }
    }

    /// The whole act: a legacy chain is activated by one signed request, the activation row is
    /// the first signed row and carries the evidence, the prefix stays legacy_unsigned, and
    /// the daemon signs from then on.
    #[test]
    fn a_legacy_chain_activates_and_the_activation_row_is_the_first_signed_row() {
        let (_dir, mut state) = legacy_state(3);
        let ops = operators(&mut state, 1, Some(1));
        assert!(state.chain_store.witness_signer().is_none(), "startup left the chain legacy");
        let before = state.chain_signing_status();
        assert_eq!((before.state, before.length, before.would_activate), ("legacy_unsigned", 3, true));
        assert_eq!(before.would_sign_from_position, Some(3));
        let prefix: Vec<String> =
            state.chain_store.read_from(0, 3).unwrap().into_iter().map(|e| e.hash).collect();

        let req = request(&mut state, &[&ops[0]]);
        let done = state.activate_chain_signing(&req, 1_000).unwrap();
        assert_eq!(done.entry.event_type, ACTIVATED_EVENT);
        assert_eq!(done.entry.chain_position, 3);
        assert_eq!(done.entry.prev_hash, prefix[2]);
        assert_eq!(done.entry.signer_lct, state.sovereign.lct_id());
        assert_eq!(done.signers, vec![ops[0].0.clone()]);

        let data = &done.entry.event_data;
        assert_eq!(data["stakes"], ACTIVATION_STAKES);
        assert_eq!(data["prefix_len"], 3);
        assert_eq!(data["last_unsigned_position"], 2);
        assert_eq!(data["last_unsigned_hash"], prefix[2].as_str());
        assert_eq!(data["signed_from_position"], 3);
        assert_eq!(data["chain_id"], before.chain_id.clone().unwrap().as_str());
        assert_eq!(data["witness_lct"], state.sovereign.lct_id().as_str());
        assert_eq!(data["witness_public_key"], before.witness_public_key.clone().unwrap().as_str());
        assert!(data["policy_generation"].as_str().unwrap().starts_with("policy:sha256:"), "{data}");
        assert_eq!(data["prefix_authenticated"], false);
        assert_eq!(data["authorization"]["signers"][0]["lct_id"], ops[0].0.as_str());
        assert_eq!(data["authorization"]["quorum_need"], 1);
        // The operator evidence re-verifies from the row alone.
        assert_eq!(verify_activation_record(data).unwrap(), vec![ops[0].0.clone()]);
        let mut forged = data.clone();
        forged["reason"] = json!("another reason");
        assert!(verify_activation_record(&forged).is_err());

        assert_eq!(state.chain_store.signed_from().unwrap(), Some(3));
        let rec = state.chain_store.signature_for(3).unwrap().unwrap();
        assert_eq!(rec.row_hash, done.entry.hash);
        assert_eq!(rec.policy_generation, data["policy_generation"].as_str().unwrap());

        // The daemon signs from here on, with no restart.
        let next = state.append_chain("evt", json!({"n": 4})).unwrap();
        assert!(state.chain_store.signature_for(next.chain_position).unwrap().is_some());
        let v = state.chain_store.verify_chain().unwrap();
        assert!(v.link_intact() && v.signatures_authentic(), "{v:?}");
        assert_eq!((v.length, v.legacy_unsigned, v.signed_valid), (5, 3, 2));
        assert_eq!((v.first_signed_position, v.recorded_signed_from), (Some(3), Some(3)));
        let now: Vec<String> =
            state.chain_store.read_from(0, 3).unwrap().into_iter().map(|e| e.hash).collect();
        assert_eq!(now, prefix, "no prefix row was rewritten");

        let after = state.chain_signing_status();
        assert_eq!((after.state, after.signed_from_position, after.signer_installed), ("signed", Some(3), true));
        assert!(!after.would_activate);
    }

    /// The status is a dry run: it changes nothing, however often it is read.
    #[test]
    fn the_status_changes_nothing() {
        let (_dir, mut state) = legacy_state(2);
        operators(&mut state, 1, Some(1));
        let before = fingerprint(&state);
        let first = state.chain_signing_status();
        assert_eq!(first, state.chain_signing_status());
        assert_eq!(fingerprint(&state), before);
        assert_eq!(first.head_position, Some(1));
        assert_eq!(first.head_hash, Some(state.chain_store.read_recent(1).unwrap()[0].hash.clone()));
        assert_eq!(first.witness_lct.as_deref(), Some(state.sovereign.lct_id().as_str()));
    }

    /// Refused on a chain that is already signed (here: by a first activation), and the
    /// refusal leaves the chain as it was.
    #[test]
    fn a_second_activation_is_refused_and_changes_nothing() {
        let (_dir, mut state) = legacy_state(2);
        let ops = operators(&mut state, 1, Some(1));
        let req = request(&mut state, &[&ops[0]]);
        state.activate_chain_signing(&req, 1_000).unwrap();
        let before = fingerprint(&state);

        let status = state.chain_signing_status();
        assert!(status.refusal.as_deref().unwrap().contains("already active"), "{status:?}");
        let again = request(&mut state, &[&ops[0]]);
        match state.activate_chain_signing(&again, 1_000) {
            Err(ActivationRefusal::Conflict(why)) => assert!(why.contains("already active"), "{why}"),
            other => panic!("expected a conflict, got {other:?}"),
        }
        assert_eq!(fingerprint(&state), before);
        // A spent challenge cannot carry the first request again either.
        assert!(matches!(
            state.activate_chain_signing(&req, 1_000),
            Err(ActivationRefusal::Unauthorized(_))
        ));
        assert_eq!(fingerprint(&state), before);
    }

    /// A chain signed from genesis was never legacy: refused.
    #[test]
    fn a_chain_signed_from_genesis_is_refused() {
        let (_dir, mut state) = legacy_state(0);
        let ops = operators(&mut state, 1, Some(1));
        state.append_chain("evt", json!({"n": 0})).unwrap();
        let before = fingerprint(&state);
        assert_eq!(before.1, Some(0));
        let req = request(&mut state, &[&ops[0]]);
        assert!(matches!(
            state.activate_chain_signing(&req, 1_000),
            Err(ActivationRefusal::Conflict(_))
        ));
        assert_eq!(fingerprint(&state), before);
    }

    /// Nothing to activate on an empty chain; it stays empty and unsigned-from-nowhere.
    #[test]
    fn an_empty_chain_is_refused_and_stays_empty() {
        let (_dir, mut state) = legacy_state(0);
        let ops = operators(&mut state, 1, Some(1));
        let before = fingerprint(&state);
        assert_eq!(before.3, 0);
        let status = state.chain_signing_status();
        assert_eq!((status.state, status.would_activate), ("empty", false));
        let req = request(&mut state, &[&ops[0]]);
        match state.activate_chain_signing(&req, 1_000) {
            Err(ActivationRefusal::Conflict(why)) => assert!(why.contains("empty"), "{why}"),
            other => panic!("expected a conflict, got {other:?}"),
        }
        assert_eq!(fingerprint(&state), before);
    }

    /// No witness key, no activation: the status says so and the act is refused untouched.
    #[test]
    fn a_missing_witness_key_is_refused_and_changes_nothing() {
        let (_dir, mut state) = legacy_state(2);
        let ops = operators(&mut state, 1, Some(1));
        let mut req = request(&mut state, &[&ops[0]]);
        state.vault.remove_document("sovereign", "identity").unwrap();
        let before = fingerprint(&state);
        let status = state.chain_signing_status();
        assert!(!status.would_activate);
        assert!(status.witness_unavailable.is_some(), "{status:?}");
        assert!(status.refusal.as_deref().unwrap().contains("no chain witness key"), "{status:?}");
        match state.activate_chain_signing(&req, 1_000) {
            Err(ActivationRefusal::Conflict(why)) => assert!(why.contains("no chain witness key"), "{why}"),
            other => panic!("expected a conflict, got {other:?}"),
        }
        assert_eq!(fingerprint(&state), before);

        // A request naming some other witness key than the daemon's is refused too.
        let (_dir, mut state) = legacy_state(2);
        let ops = operators(&mut state, 1, Some(1));
        req = request(&mut state, &[&ops[0]]);
        req.witness_public_key = "11".repeat(32);
        let statement = activation_statement(
            &req.challenge, &req.chain_id, &req.witness_public_key, req.min_prefix_len, &req.reason);
        req.signatures[0].signature = ops[0].1.sign(&statement).to_hex();
        let before = fingerprint(&state);
        assert!(matches!(
            state.activate_chain_signing(&req, 1_000),
            Err(ActivationRefusal::Conflict(_))
        ));
        assert_eq!(fingerprint(&state), before);
    }

    /// The evidence gate: no valid signature, a signature over other terms, an unlisted key, a
    /// stale challenge and a short quorum are each refused before any write.
    #[test]
    fn insufficient_evidence_is_refused_and_changes_nothing() {
        let (_dir, mut state) = legacy_state(2);
        let ops = operators(&mut state, 2, None); // law default: quorum of 2
        let outsider = {
            let kp = KeyPair::from_secret_bytes(&[90; 32]);
            (web4_core::lct::derive_lct_id(&kp.verifying_key()), kp)
        };
        let before = fingerprint(&state);
        assert_eq!(state.chain_signing_status().quorum_need, 2);

        // One of two required signers: escalates, writes nothing.
        let req = request(&mut state, &[&ops[0]]);
        assert_eq!(
            state.activate_chain_signing(&req, 1_000).unwrap_err(),
            ActivationRefusal::RequiresQuorum { have: 1, need: 2 }
        );
        // The same operator twice is not two operators.
        let mut req = request(&mut state, &[&ops[0]]);
        req.signatures.push(req.signatures[0].clone());
        assert!(matches!(state.activate_chain_signing(&req, 1_000), Err(ActivationRefusal::BadRequest(_))));
        // An unlisted key.
        let req = request(&mut state, &[&ops[0], &outsider]);
        assert!(matches!(state.activate_chain_signing(&req, 1_000), Err(ActivationRefusal::Unauthorized(_))));
        // Signatures over a statement whose terms were then changed.
        let mut req = request(&mut state, &[&ops[0], &ops[1]]);
        req.min_prefix_len = 0;
        assert!(matches!(state.activate_chain_signing(&req, 1_000), Err(ActivationRefusal::Unauthorized(_))));
        let mut req = request(&mut state, &[&ops[0], &ops[1]]);
        req.reason = "something else".into();
        assert!(matches!(state.activate_chain_signing(&req, 1_000), Err(ActivationRefusal::Unauthorized(_))));
        // A challenge the daemon never issued, and one that expired.
        let mut req = request(&mut state, &[&ops[0], &ops[1]]);
        req.challenge = "ab".repeat(32);
        assert!(matches!(state.activate_chain_signing(&req, 1_000), Err(ActivationRefusal::Unauthorized(_))));
        let req = request(&mut state, &[&ops[0], &ops[1]]);
        assert!(matches!(
            state.activate_chain_signing(&req, 1_000 + CHALLENGE_TTL_SECS + 1),
            Err(ActivationRefusal::Unauthorized(_))
        ));
        // No reason, no signatures.
        let mut req = request(&mut state, &[&ops[0], &ops[1]]);
        req.reason = "  ".into();
        assert!(matches!(state.activate_chain_signing(&req, 1_000), Err(ActivationRefusal::BadRequest(_))));
        let req = request(&mut state, &[]);
        assert!(matches!(state.activate_chain_signing(&req, 1_000), Err(ActivationRefusal::BadRequest(_))));
        // The chain is shorter than the one the operators decided on.
        let mut req = request(&mut state, &[&ops[0], &ops[1]]);
        req.min_prefix_len = 99;
        let statement = activation_statement(
            &req.challenge, &req.chain_id, &req.witness_public_key, 99, &req.reason);
        for (sig, op) in req.signatures.iter_mut().zip(&ops) {
            sig.signature = op.1.sign(&statement).to_hex();
        }
        assert!(matches!(state.activate_chain_signing(&req, 1_000), Err(ActivationRefusal::Conflict(_))));

        assert_eq!(fingerprint(&state), before, "no refusal wrote anything");
        assert!(state.recent_chain(10).iter().all(|e| e.event_type == "evt"));

        // With the quorum the law asks for, the same chain activates.
        let req = request(&mut state, &[&ops[0], &ops[1]]);
        let done = state.activate_chain_signing(&req, 1_000).unwrap();
        assert_eq!(done.signers.len(), 2);
        assert_eq!(verify_activation_record(&done.entry.event_data).unwrap().len(), 2);
    }

    /// With no operator listed at all, nothing can authorize the act.
    #[test]
    fn an_unbootstrapped_operator_surface_cannot_activate() {
        let (_dir, mut state) = legacy_state(2);
        let ops = operators(&mut state, 1, Some(1));
        let req = request(&mut state, &[&ops[0]]);
        let mut policy = state.vault.policy().clone();
        policy.operator_access.clear();
        state.vault.set_policy(policy).unwrap();
        let before = fingerprint(&state);
        assert!(matches!(state.activate_chain_signing(&req, 1_000), Err(ActivationRefusal::Unauthorized(_))));
        assert_eq!(fingerprint(&state), before);
    }

    /// After activation a restart comes up AlreadySigned and keeps signing; a restart without
    /// the witness key refuses to start rather than downgrade.
    #[test]
    fn a_restart_after_activation_keeps_signing() {
        let (dir, mut state) = legacy_state(3);
        let ops = operators(&mut state, 1, Some(1));
        let req = request(&mut state, &[&ops[0]]);
        let done = state.activate_chain_signing(&req, 1_000).unwrap();
        state.append_chain("evt", json!({"n": 4})).unwrap();
        drop(state);

        let state = reopen(&dir);
        assert!(state.chain_store.witness_signer().is_some(), "startup installed the witness");
        let status = state.chain_signing_status();
        assert_eq!((status.state, status.signed_from_position), ("signed", Some(3)));
        let e = state.append_chain("evt", json!({"n": 5})).unwrap();
        assert!(state.chain_store.signature_for(e.chain_position).unwrap().is_some());
        let v = state.chain_store.verify_chain().unwrap();
        assert!(v.link_intact() && v.signatures_authentic(), "{v:?}");
        assert_eq!((v.length, v.legacy_unsigned, v.signed_valid), (6, 3, 3));
        assert_eq!(v.recorded_signed_from, Some(done.entry.chain_position));
        assert_eq!(v.witnesses.len(), 1);
        drop(state);

        // The store-level view a restart takes.
        let key = crate::storage::storage_key(dir.path(), "p").unwrap();
        let store = SqliteChainStore::open(dir.path().join("witness.db"), key).unwrap();
        let vault = Vault::open(dir.path().join("v.enc"), "p".into()).unwrap();
        let signer = crate::sovereign::Sovereign::chain_witness_signer(&vault).unwrap();
        assert_eq!(store.install_witness_signer(Arc::new(signer)).unwrap(), WitnessInstall::AlreadySigned);
        // A handle without the witness key can no longer extend the chain.
        drop(store);
        let unsigned = SqliteChainStore::open(dir.path().join("witness.db"), key).unwrap();
        let err = unsigned.append("evt", json!({"n": 6}), "lct:old").unwrap_err().to_string();
        assert!(err.contains("refuses an unsigned append"), "{err}");
    }

    /// The two HTTP handlers, driven directly: the status reports, a refusal answers with its
    /// status and writes nothing, and the act answers with the activation row.
    #[tokio::test]
    async fn the_handlers_report_refuse_and_activate() {
        let dir = TempDir::new().unwrap();
        let vault = Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        {
            let key = crate::storage::storage_key(dir.path(), "p").unwrap();
            let legacy = SqliteChainStore::open(dir.path().join("witness.db"), key).unwrap();
            legacy.append("evt", json!({"n": 0}), "lct:old").unwrap();
        }
        let state = crate::server::build_state(vault, dir.path(), "p").unwrap();
        async fn body(r: axum::response::Response) -> serde_json::Value {
            let b = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
            serde_json::from_slice(&b).unwrap()
        }
        let (ops, unsigned, signed) = {
            let mut s = state.lock().await;
            let ops = operators(&mut s, 1, Some(1));
            let now = crate::server::state::unix_now();
            let mut unsigned = request_at(&mut s, &[&ops[0]], now);
            unsigned.signatures[0].signature = "00".repeat(64);
            let signed = request_at(&mut s, &[&ops[0]], now);
            (ops, unsigned, signed)
        };
        let status = body(chain_signing_status(State(state.clone())).await.into_response()).await;
        assert_eq!(status["state"], "legacy_unsigned");
        assert_eq!(status["would_activate"], true);
        let length = status["length"].as_u64().unwrap();

        let refused = chain_signing_activate(State(state.clone()), Json(unsigned)).await.into_response();
        assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(body(refused).await["activated"], false);
        assert_eq!(state.lock().await.chain_len(), length, "a refusal appends nothing");

        let done = chain_signing_activate(State(state.clone()), Json(signed)).await.into_response();
        assert_eq!(done.status(), StatusCode::OK);
        let done = body(done).await;
        assert_eq!(done["activated"], true);
        assert_eq!(done["position"], length);
        assert_eq!(done["evidence"]["prefix_len"], length);
        assert_eq!(done["signers"][0], ops[0].0.as_str());
        let status = body(chain_signing_status(State(state.clone())).await.into_response()).await;
        assert_eq!(status["state"], "signed");
        assert_eq!(status["signed_from_position"], length);
    }
}
