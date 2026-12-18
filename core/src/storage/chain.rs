//! SQLite-backed hash-linked witness chain.
//!
//! Entries are append-only. Each entry's `hash` is the sha256 of
//! `prev_hash || timestamp_rfc3339 || event_type || event_data_json`,
//! so any tamper to the JSON, timestamp, or type breaks the chain.
//! The genesis entry's `prev_hash` is `"0" * 64`.
//!
//! ## Two predicates, not one (#339, B2)
//!
//! That legacy `hash` deliberately omits `signer_lct` and `chain_position`, so **link
//! integrity** ([`SqliteChainStore::verify_integrity`]) cannot see a row whose named signer or
//! coordinate was rewritten. It is kept unchanged — every receipt, appeal pointer and
//! `deny_hash` addresses rows by it — and a second predicate is layered beside it:
//!
//! - **signature authenticity**: when a [`ChainWitnessSigner`] is installed, each new row is
//!   Ed25519-signed, in the SAME transaction as its insert, over a versioned envelope
//!   ([`hestia_wire::ChainSignatureV1Fields`]) binding chain id, position, row hash, the row's
//!   `signer_lct`, the witness LCT, the witness public key and the policy generation. The
//!   signature lives in the additive `chain_signatures` side table keyed by position; no
//!   existing row is rewritten.
//!
//! [`SqliteChainStore::verify_chain`] reports both. Rows from before signing report
//! `legacy_unsigned`. Once a chain has a signed row, an unsigned row at or after it is a
//! downgrade and fails authenticity, and this store refuses to append one.

use anyhow::{Context, Result};
use crate::server::decision_witness::{ALLOW_EVENT, DECISION_EVENT};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use hestia_wire::{
    canonical_chain_signature_preimage, ChainSignatureV1Fields, CHAIN_SIGNATURE_VERSION_V1,
};
use web4_core::crypto::{KeyPair, PublicKey, SignatureBytes};

/// One entry in the witness chain. Identical shape to the in-memory
/// `state::ChainEntry`; re-exported via the storage module.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChainEntry {
    pub hash: String,
    pub prev_hash: String,
    pub timestamp: DateTime<Utc>,
    pub event_type: String,
    pub event_data: serde_json::Value,
    pub signer_lct: String,
    pub chain_position: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryPage {
    pub entries: Vec<ChainEntry>,
    /// Exclusive cursor for the next older page; `None` means the filtered floor was reached.
    pub before_position: Option<u64>,
    pub scanned: u64,
}

/// One chain row, borrowed for the lifetime of a [`SqliteChainStore::scan_recent`]
/// projection callback.
///
/// `event_data` is deliberately the **raw JSON text**, not a parsed `serde_json::Value`.
/// The whole point of this type is that the caller decides what — if anything — to parse,
/// so a window of ten thousand rows costs ten thousand *projections* rather than ten
/// thousand documents.
#[derive(Debug, Clone, Copy)]
pub struct ChainRowRef<'a> {
    pub chain_position: u64,
    pub hash: &'a str,
    pub prev_hash: &'a str,
    pub event_type: &'a str,
    pub event_data: &'a str,
    pub signer_lct: &'a str,
    pub timestamp: &'a str,
}

impl ChainRowRef<'_> {
    /// Deserialise `event_data` into a projection struct naming only the fields wanted.
    ///
    /// Returns `None` on malformed JSON rather than failing the scan: one unparseable
    /// entry must not cost the other 9,999. A caller that needs to know the difference
    /// should project `Option`-typed fields and count the misses.
    pub fn project<T: serde::de::DeserializeOwned>(&self) -> Option<T> {
        serde_json::from_str(self.event_data).ok()
    }

    /// Materialize a full entry only for a caller that genuinely needs every field.
    pub fn to_entry(&self) -> Result<ChainEntry> {
        Ok(ChainEntry {
            hash: self.hash.to_string(),
            prev_hash: self.prev_hash.to_string(),
            timestamp: DateTime::parse_from_rfc3339(self.timestamp)?.with_timezone(&Utc),
            event_type: self.event_type.to_string(),
            event_data: serde_json::from_str(self.event_data)?,
            signer_lct: self.signer_lct.to_string(),
            chain_position: self.chain_position,
        })
    }
}

pub const ROUTINE_CHAIN_PAGE: u64 = 500;
pub const ROUTINE_CHAIN_MAX: u64 = 1_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainScanPage<T> {
    pub rows: Vec<T>,
    /// Exclusive cursor for the next older page; `None` means this page reached the floor.
    pub before_position: Option<u64>,
    /// Selected chain rows examined, before projection. Never exceeds `ROUTINE_CHAIN_MAX`.
    pub scanned: u64,
}

// ------------------------------------------------------------------ B2 signed witness (#339)

/// The policy generation recorded when no policy publication has been bound to the signer
/// (CLI receiver passes, the window before the daemon's first publication). Explicit rather
/// than empty so a reader can tell "witnessed outside any published law" from a bug.
pub const POLICY_GENERATION_NONE: &str = "none";

const CHAIN_ID_PREFIX: &str = "hestia-chain:";
const META_CHAIN_ID: &str = "chain_id";
const META_SIGNED_FROM: &str = "signed_from_position";
const META_SIGNER_ALIAS_PREFIX: &str = "signer_alias:";
/// How many individual signature failures a [`ChainVerification`] lists (all are counted).
const MAX_LISTED_FAILURES: usize = 50;

/// A chain's stable identity: derived from its genesis row's hash, so it needs no minting,
/// survives copies and restarts, cannot be lost from a side table, and is recomputable by an
/// external verifier from the chain alone. Two chains share it only if they share genesis.
pub fn chain_id_for_genesis(genesis_hash: &str) -> String {
    format!("{CHAIN_ID_PREFIX}{genesis_hash}")
}

const META_SUBJECTS_BACKFILLED_THROUGH: &str = "subjects_backfilled_through";
const META_SUBJECTS_DEFINITION_SHA256: &str = "subjects_definition_sha256";
/// Bump this on ANY change to what `derivation_subjects` extracts that the lists below do not
/// express: the digest covers the type and key lists, not the extraction logic (the `data.`
/// nesting and the `requested_by.plugin_id` paths). Without a bump, rows indexed under the old
/// logic keep a current watermark and are never re-indexed, so they silently drop out of
/// subject windows. `subject_index_definition_digest_is_a_versioned_ratchet` pins both.
const SUBJECT_INDEX_DEFINITION_VERSION: u64 = 1;
const DERIVATION_SUBJECT_KEYS: &[&str] = &["plugin_id", "subject_plugin_id"];
const DERIVATION_GLOBAL_EVENT_TYPES: &[&str] = &["identity_alias", "amnesty", "exoneration"];

fn subject_index_definition_digest() -> String {
    let definition = serde_json::to_vec(&(
        SUBJECT_INDEX_DEFINITION_VERSION,
        crate::derivation::DERIVATION_EVENT_TYPES,
        DERIVATION_SUBJECT_KEYS,
        DERIVATION_GLOBAL_EVENT_TYPES,
    ))
    .expect("static subject-index definition serializes");
    hex::encode(Sha256::digest(&definition))
}

fn derivation_subjects(event_data: &serde_json::Value) -> Vec<String> {
    let mut subjects = Vec::new();
    let mut push = |value: Option<&serde_json::Value>| {
        if let Some(id) = value.and_then(serde_json::Value::as_str).filter(|id| !id.is_empty()) {
            if !subjects.iter().any(|subject| subject == id) {
                subjects.push(id.to_string());
            }
        }
    };
    for key in DERIVATION_SUBJECT_KEYS {
        push(event_data.get(*key));
        push(event_data.get("data").and_then(|data| data.get(*key)));
    }
    push(event_data.get("requested_by").and_then(|who| who.get("plugin_id")));
    push(event_data
        .get("data")
        .and_then(|data| data.get("requested_by"))
        .and_then(|who| who.get("plugin_id")));
    subjects
}

fn index_chain_subjects(
    tx: &rusqlite::Transaction<'_>,
    chain_position: u64,
    event_type: &str,
    event_data: &serde_json::Value,
) -> Result<()> {
    if !crate::derivation::DERIVATION_EVENT_TYPES.contains(&event_type) {
        return Ok(());
    }
    for plugin_id in derivation_subjects(event_data) {
        tx.execute(
            "INSERT OR IGNORE INTO chain_subjects (chain_position, plugin_id) VALUES (?1, ?2)",
            params![chain_position as i64, plugin_id],
        )?;
    }
    Ok(())
}

fn backfill_chain_subjects(conn: &Connection) -> Result<()> {
    let definition_digest = subject_index_definition_digest();
    let previous_definition = conn
        .query_row(
            "SELECT value FROM chain_meta WHERE key = ?1",
            params![META_SUBJECTS_DEFINITION_SHA256],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    if previous_definition.as_deref() != Some(definition_digest.as_str()) {
        let tx = conn.unchecked_transaction()?;
        tx.execute("DELETE FROM chain_subjects", [])?;
        tx.execute(
            "DELETE FROM chain_meta WHERE key = ?1",
            params![META_SUBJECTS_BACKFILLED_THROUGH],
        )?;
        tx.execute(
            "INSERT INTO chain_meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![META_SUBJECTS_DEFINITION_SHA256, definition_digest],
        )?;
        tx.commit()?;
    }
    let backfilled_through = conn
        .query_row(
            "SELECT value FROM chain_meta WHERE key = ?1",
            params![META_SUBJECTS_BACKFILLED_THROUGH],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(-1);
    let latest = conn.query_row(
        "SELECT COALESCE(MAX(chain_position), -1) FROM chain_entries",
        [],
        |row| row.get::<_, i64>(0),
    )?;
    if latest <= backfilled_through {
        return Ok(());
    }

    let placeholders = vec!["?"; crate::derivation::DERIVATION_EVENT_TYPES.len()].join(",");
    let sql = format!(
        "SELECT chain_position, event_type, event_data FROM chain_entries
         WHERE chain_position > ? AND chain_position <= ? AND event_type IN ({placeholders})
         ORDER BY chain_position LIMIT 1000"
    );
    let mut through = backfilled_through;
    loop {
        let mut stmt = conn.prepare(&sql)?;
        let mut binds: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(through), Box::new(latest)];
        binds.extend(
            crate::derivation::DERIVATION_EVENT_TYPES
                .iter()
                .map(|event_type| Box::new(event_type.to_string()) as Box<dyn rusqlite::ToSql>),
        );
        let refs: Vec<&dyn rusqlite::ToSql> = binds.iter().map(std::convert::AsRef::as_ref).collect();
        let mut rows = stmt.query(refs.as_slice())?;
        let mut pending = Vec::new();
        while let Some(row) = rows.next()? {
            pending.push((
                row.get::<_, i64>(0)? as u64,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ));
        }
        drop(rows);
        drop(stmt);
        let Some(last_position) = pending.last().map(|row| row.0) else { break };

        let tx = conn.unchecked_transaction()?;
        for (chain_position, event_type, event_json) in pending {
            let event_data: serde_json::Value = serde_json::from_str(&event_json)
                .with_context(|| format!("parsing chain row {chain_position} for subject backfill"))?;
            index_chain_subjects(&tx, chain_position, &event_type, &event_data)?;
        }
        tx.execute(
            "INSERT INTO chain_meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![META_SUBJECTS_BACKFILLED_THROUGH, last_position.to_string()],
        )?;
        tx.commit()?;
        through = last_position as i64;
    }
    conn.execute(
        "INSERT INTO chain_meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![META_SUBJECTS_BACKFILLED_THROUGH, latest.to_string()],
    )?;
    Ok(())
}

/// The chain witness: who attests a row's ordering and inclusion (decision 0014 §6.1's
/// chain-witness role, distinct from an actor signature over an act).
///
/// `witness_lct` must be the key-derived LCT of `keypair` (`web4_core::derive_lct_id`), which
/// makes every signature self-certifying: a verifier checks the embedded public key derives the
/// claimed witness LCT, with no registry lookup and no "whatever key the LCT has now" — a
/// later rotation produces a new LCT and leaves old rows verifiable under the key they carry.
pub struct ChainWitnessSigner {
    keypair: KeyPair,
    witness_lct: String,
    public_key_hex: String,
    /// Legacy signer strings recorded as this witness's LCT on new rows (the sovereign's
    /// `phase1-placeholder` anchor). See [`SqliteChainStore::append`].
    signer_aliases: Vec<String>,
    policy_generation: Mutex<String>,
}

impl ChainWitnessSigner {
    /// Fails unless `witness_lct` is the LCT derived from `keypair`'s public key.
    pub fn new(keypair: KeyPair, witness_lct: &str) -> Result<Self> {
        let derived = web4_core::derive_lct_id(&keypair.verifying_key());
        anyhow::ensure!(
            derived == witness_lct,
            "chain witness LCT {witness_lct} is not derived from its signing key ({derived})"
        );
        let public_key_hex = hex::encode(keypair.public_key_bytes());
        Ok(Self {
            keypair,
            witness_lct: witness_lct.to_string(),
            public_key_hex,
            signer_aliases: Vec::new(),
            policy_generation: Mutex::new(POLICY_GENERATION_NONE.to_string()),
        })
    }

    /// Record `alias` as a legacy name for this witness: a row appended with
    /// `signer_lct == alias` is stored (and signed) under `witness_lct` instead.
    pub fn with_signer_alias(mut self, alias: &str) -> Self {
        if !alias.is_empty() && alias != self.witness_lct {
            self.signer_aliases.push(alias.to_string());
        }
        self
    }

    pub fn witness_lct(&self) -> &str {
        &self.witness_lct
    }

    pub fn public_key_hex(&self) -> &str {
        &self.public_key_hex
    }

    pub fn signer_aliases(&self) -> &[String] {
        &self.signer_aliases
    }

    /// Bind the policy generation subsequent rows are witnessed under.
    pub fn set_policy_generation(&self, generation: &str) {
        let g = if generation.is_empty() { POLICY_GENERATION_NONE } else { generation };
        *self.policy_generation.lock().unwrap() = g.to_string();
    }

    pub fn policy_generation(&self) -> String {
        self.policy_generation.lock().unwrap().clone()
    }

    fn canonical_signer(&self, signer_lct: &str) -> String {
        if self.signer_aliases.iter().any(|a| a == signer_lct) {
            self.witness_lct.clone()
        } else {
            signer_lct.to_string()
        }
    }
}

/// One row's chain-witness signature, as stored in `chain_signatures`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChainSignatureRecord {
    pub chain_position: u64,
    /// The legacy `hash` of the row this signature was made for.
    pub row_hash: String,
    pub signature_version: u32,
    pub chain_id: String,
    pub witness_lct: String,
    /// Lowercase hex Ed25519 public key (the signing-time key identity).
    pub witness_public_key: String,
    pub policy_generation: String,
    /// Lowercase hex Ed25519 signature over the v1 preimage.
    pub signature: String,
}

/// The v1 preimage for a row as it stands. Every row-side field comes from the ROW (or the
/// chain), never from the signature record, so rewriting the row breaks the signature.
fn signature_preimage(
    chain_id: &str,
    chain_position: u64,
    row_hash: &str,
    signer_lct: &str,
    witness_lct: &str,
    witness_public_key: &str,
    policy_generation: &str,
) -> Vec<u8> {
    let position = chain_position.to_string();
    canonical_chain_signature_preimage(&ChainSignatureV1Fields {
        chain_id,
        chain_position: &position,
        row_hash,
        signer_lct,
        witness_lct,
        witness_public_key,
        policy_generation,
    })
}

/// Verify one row's signature record against the row it is attached to and the chain's
/// derived id. `Err` carries a human-readable reason. Pure: no store access.
pub fn verify_row_signature(
    chain_id: &str,
    chain_position: u64,
    row_hash: &str,
    signer_lct: &str,
    rec: &ChainSignatureRecord,
) -> std::result::Result<(), String> {
    if rec.signature_version != CHAIN_SIGNATURE_VERSION_V1 {
        return Err(format!("unknown signature_version {}", rec.signature_version));
    }
    if rec.row_hash != row_hash {
        return Err("signature was made for a different row hash".into());
    }
    if rec.chain_id != chain_id {
        return Err(format!("signature names chain {} but the row is in {chain_id}", rec.chain_id));
    }
    let pk_bytes: [u8; 32] = hex::decode(&rec.witness_public_key)
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or("witness_public_key is not 32 hex bytes")?;
    let pk = PublicKey::from_bytes(&pk_bytes).map_err(|e| format!("witness_public_key: {e}"))?;
    if web4_core::derive_lct_id(&pk) != rec.witness_lct {
        return Err("witness_lct is not derived from witness_public_key".into());
    }
    let sig_bytes: [u8; 64] = hex::decode(&rec.signature)
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or("signature is not 64 hex bytes")?;
    let pre = signature_preimage(
        chain_id,
        chain_position,
        row_hash,
        signer_lct,
        &rec.witness_lct,
        &rec.witness_public_key,
        &rec.policy_generation,
    );
    pk.verify(&pre, &SignatureBytes::from_bytes(sig_bytes))
        .map_err(|_| "Ed25519 signature does not verify over the row's v1 envelope".to_string())
}

/// Per-row authenticity verdict, as [`SqliteChainStore::verify_chain`] classifies it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignatureState {
    /// Written before signing began; passes link integrity only.
    LegacyUnsigned,
    /// Carries a v1 signature that verifies.
    Valid,
    /// Carries a signature that does not verify.
    Invalid,
    /// No signature at or after the point the chain became signed: a downgrade.
    MissingAfterSigned,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignatureFailure {
    pub chain_position: u64,
    pub state: SignatureState,
    pub reason: String,
}

/// Rows attested by one witness key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WitnessKeyUse {
    pub witness_lct: String,
    pub rows: u64,
    pub first_position: u64,
    pub last_position: u64,
}

/// Both predicates over one consistent snapshot. Evidence, not a verdict: which witness keys a
/// relying party accepts is theirs to decide (`witnesses` lists every key that signed).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChainVerification {
    pub length: u64,
    /// Derived from the genesis row; `None` for an empty chain.
    pub chain_id: Option<String>,
    /// What `chain_meta` records (informational; a mismatch is reported in `meta_mismatch`).
    pub recorded_chain_id: Option<String>,
    /// Link integrity: the first break, if any (the walk continues past it for signatures).
    pub link_break: Option<String>,
    pub legacy_unsigned: u64,
    pub signed_valid: u64,
    pub signature_failures: u64,
    /// The first [`MAX_LISTED_FAILURES`] failures.
    pub failures: Vec<SignatureFailure>,
    /// First position carrying a signature row.
    pub first_signed_position: Option<u64>,
    /// What `chain_meta` records as the position signing began.
    pub recorded_signed_from: Option<u64>,
    /// Signature rows at positions with no chain row.
    pub orphan_signatures: u64,
    pub meta_mismatch: Option<String>,
    /// Keyed by witness public key hex.
    pub witnesses: BTreeMap<String, WitnessKeyUse>,
}

impl ChainVerification {
    /// Predicate 1: the legacy hash chain links from genesis to tail.
    pub fn link_intact(&self) -> bool {
        self.link_break.is_none()
    }

    /// Predicate 2: every row that should carry a signature carries a valid one.
    pub fn signatures_authentic(&self) -> bool {
        self.signature_failures == 0 && self.orphan_signatures == 0 && self.meta_mismatch.is_none()
    }
}

pub const CHAIN_SEGMENT_FORMAT: &str = "hestia-chain-segment:v1";

/// One chain row as stored. `event_data_json` preserves the exact bytes the legacy hash covers;
/// `event_data` makes the export convenient to read. Offline verification checks they agree.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChainSegmentEntry {
    pub hash: String,
    pub prev_hash: String,
    pub timestamp: String,
    pub event_type: String,
    pub event_data: serde_json::Value,
    pub event_data_json: String,
    pub signer_lct: String,
    pub chain_position: u64,
}

/// A portable proof object. Public keys ride inside each signature record; no vault or daemon is
/// needed to check them. `society_lct` is exporter context, not a replacement for key custody.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChainSegment {
    pub format: String,
    pub chain_id: String,
    pub society_lct: String,
    pub previous_hash: Option<String>,
    pub signed_from_position: Option<u64>,
    pub entries: Vec<ChainSegmentEntry>,
    pub signatures: Vec<ChainSignatureRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChainSegmentStatus {
    Valid,
    Tampered,
    Unverifiable,
}

/// The offline verdict, including cases where absence of evidence must not read as either a pass
/// or proof of tampering. Every failure string names its chain position when one is available.
#[derive(Debug, Clone, Default)]
pub struct ChainSegmentTrustAnchor {
    pub chain_id: Option<String>,
    pub previous_hash: Option<String>,
    pub end_hash: Option<String>,
    pub trusted_witness_keys: BTreeSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChainSegmentProvenance {
    Anchored,
    Unanchored,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChainSegmentVerification {
    pub status: ChainSegmentStatus,
    pub provenance: ChainSegmentProvenance,
    pub complete: bool,
    pub checked_entries: u64,
    pub signed_valid: u64,
    pub legacy_unsigned: u64,
    pub link_intact: bool,
    pub tampered: Vec<String>,
    pub unverifiable: Vec<String>,
    pub witnesses: BTreeMap<String, WitnessKeyUse>,
    pub limitations: Vec<String>,
}

impl ChainSegmentVerification {
    pub fn is_valid(&self) -> bool {
        self.status == ChainSegmentStatus::Valid
            && self.complete
            && self.provenance == ChainSegmentProvenance::Anchored
    }
}

/// What [`SqliteChainStore::install_witness_signer`] did with the chain it found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WitnessInstall {
    /// Empty chain: installed, signing starts at genesis with no unsigned prefix.
    Fresh,
    /// Chain already carries signing evidence: installed, signing continues.
    AlreadySigned,
    /// Unsigned rows and no signing evidence: NOT installed, appends stay unsigned until the
    /// operator activates signing (see `activate_signing_with_record`).
    LegacyDeferred,
}

/// What [`SqliteChainStore::activate_signing_with_record`] found and bound, read inside the
/// transaction that commits the activation row. This is the evidence the activation row
/// carries: where the unsigned prefix ends and which key signs from there.
///
/// It records what the chain HELD at activation. It does not authenticate the prefix: rows
/// before `signed_from_position` were written unsigned, and anyone holding the storage key
/// could have rewritten them (and re-linked their hashes) before this point.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LegacyActivationEvidence {
    pub chain_id: String,
    /// Number of legacy unsigned rows, which is also the activation row's position.
    pub prefix_len: u64,
    pub last_unsigned_position: u64,
    /// The legacy `hash` of the last unsigned row; the activation row's `prev_hash`.
    pub last_unsigned_hash: String,
    pub signed_from_position: u64,
    pub witness_lct: String,
    pub witness_public_key: String,
    pub policy_generation: String,
}

/// Why a legacy activation was refused. Every variant is decided before the first write of the
/// transaction, so a refused activation leaves the database untouched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegacyActivationRefusal {
    /// The chain already carries signing evidence from this position.
    AlreadySigned { signed_from: u64 },
    /// Nothing to activate: an empty chain signs from genesis with no boundary.
    EmptyChain,
    /// The chain is not the one the caller named.
    ChainIdMismatch { expected: String, found: String },
    /// The chain holds fewer rows than the caller saw when deciding.
    PrefixShorter { min_prefix_len: u64, found: u64 },
}

impl std::fmt::Display for LegacyActivationRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AlreadySigned { signed_from } => write!(
                f,
                "chain signing is already active: rows from position {signed_from} on are signed; \
                 there is no legacy activation left to perform"
            ),
            Self::EmptyChain => write!(
                f,
                "the witness chain is empty: there is no unsigned prefix to activate after; a \
                 fresh chain is signed from genesis with no boundary"
            ),
            Self::ChainIdMismatch { expected, found } => write!(
                f,
                "the witness chain is {found}, not the chain this activation names ({expected})"
            ),
            Self::PrefixShorter { min_prefix_len, found } => write!(
                f,
                "the witness chain holds {found} rows, fewer than the {min_prefix_len} this \
                 activation was decided on"
            ),
        }
    }
}

impl std::error::Error for LegacyActivationRefusal {}

/// The legacy activation riding one append (see `append_inner`).
struct ActivationArgs<'a> {
    signer: Arc<ChainWitnessSigner>,
    expect_chain_id: &'a str,
    min_prefix_len: u64,
    build: &'a dyn Fn(&LegacyActivationEvidence) -> Result<serde_json::Value>,
}

/// Witness chain persisted to SQLite. Locking is internal so the store
/// is `Send + Sync` from the caller's perspective.
pub struct SqliteChainStore {
    /// Authoritative append connection. Reads that can be long-running belong
    /// on `read_conn` so a display projection never waits on this process-local
    /// mutex before a witness write can begin.
    conn: Mutex<Connection>,
    /// Dedicated query-only connection. WAL mode lets its snapshot coexist
    /// with an append transaction; the mutex serializes display/read
    /// projections with each other, never with the writer.
    read_conn: Mutex<Connection>,
    path: PathBuf,
    /// Cached entry count, so `len()` is O(1) instead of an O(n) `COUNT(*)`.
    ///
    /// WHY THIS IS NOT A MICRO-OPTIMISATION. `len()` sits on the hot path of every
    /// governed tool call: `tool_begin_action` (handler.rs) calls `s.chain_len()` while
    /// holding the daemon's GLOBAL `state.lock()`, purely to fill in the advisory
    /// `chainPosition` echoed back to the caller. So every member's tool call paid a full
    /// index scan of an encrypted 163MB chain — with every page decrypted — before any
    /// other member could get a policy verdict.
    ///
    /// Measured on CBP 2026-08-08 against the live daemon
    /// (`tools/gate_handshake_latency_probe.py`, `tools/gate_lock_contention_test.py`,
    /// 120,789 entries): `begin_action` p50 **18ms** versus `query_policy` p50 **3.2ms** —
    /// counting the ledger cost 5.6x more than evaluating the policy that is the point of
    /// the call. Because the lock serialises members, median handshake latency scaled
    /// linearly with concurrency (29.9 / 52.2 / 101.3 / 202.4 ms at C=1/2/4/8) and at C=8
    /// **19/320 calls exceeded the harness gate's 800ms budget**, each one a fail-closed
    /// deny with `cause=timeout`. That matches the observed refusal class exactly: 73/73
    /// carried `timeout`, `refused` never once occurred.
    ///
    /// EXACT, NOT APPROXIMATE. The count is initialised from `COUNT(*)` at open and
    /// incremented only after a committed append. That is sound because the chain is
    /// strictly append-only: `chain_position` is `INTEGER PRIMARY KEY`, `append()` derives
    /// the next position from the tail row, and there is no `DELETE FROM chain_entries`,
    /// `DROP TABLE` or `VACUUM` anywhere in the crate — a hash chain that dropped rows
    /// would fail its own verification. `chain_len_cache_matches_count` pins that
    /// invariant against the real `COUNT(*)`, so the cache cannot drift silently if a
    /// deletion path is ever added.
    len: std::sync::Arc<AtomicU64>,
    /// Group commit: the fsync that used to run inside every COMMIT (under the daemon's state
    /// lock) runs here, once per group, outside it. See `storage::durability`.
    durability: std::sync::Arc<super::durability::Durability>,
    /// Cached trust derivations, invalidated HERE, on append.
    ///
    /// The store is the one path every chain write takes. An invalidation hook anywhere else
    /// — a handler, the witness helper — is one a future writer can land evidence without
    /// passing, and a cache that silently misses an invalidation shows a member a trust level
    /// its own record has already contradicted. See `derivation_cache`.
    derivations: crate::derivation_cache::DerivationCache,
    /// The highest chain length any read has observed (see `read_high_water`).
    read_high_water: AtomicU64,
    /// The chain witness (#339). `None` = this handle appends unsigned rows, which it may only
    /// do on a chain that has never been signed.
    signer: RwLock<Option<Arc<ChainWitnessSigner>>>,
    /// Set only by [`SqliteChainStore::activate_signing_on_legacy_chain`]: this handle may start
    /// signing a chain that already holds unsigned rows (establish a boundary past genesis).
    legacy_activation: AtomicBool,
    /// Cached chain id, once a genesis row exists.
    chain_id: Mutex<Option<String>>,
}

impl Drop for SqliteChainStore {
    /// A clean shutdown leaves nothing committed-but-unsynced behind.
    fn drop(&mut self) {
        let n = self.len.load(Ordering::Acquire);
        let _ = self.durability.wait_durable_blocking(n);
    }
}

/// A store connection inside one read transaction whose snapshot frontier has been registered
/// (see `SqliteChainStore::observed`). Ends the transaction on drop.
struct ObservedConn<'a> {
    guard: std::sync::MutexGuard<'a, Connection>,
}

impl std::ops::Deref for ObservedConn<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.guard
    }
}

impl Drop for ObservedConn<'_> {
    fn drop(&mut self) {
        if !self.guard.is_autocommit() && self.guard.execute_batch("COMMIT").is_err() {
            let _ = self.guard.execute_batch("ROLLBACK");
        }
    }
}

const GENESIS_PREV_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// Whether `path` is a legacy *plaintext* SQLite DB (header "SQLite format 3").
/// An encrypted SQLCipher DB has a random-looking header instead.
fn is_plaintext_sqlite(path: &Path) -> bool {
    use std::io::Read;
    let mut hdr = [0u8; 16];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut hdr))
        .map(|_| &hdr == b"SQLite format 3\0")
        .unwrap_or(false)
}

/// Migrate a plaintext SQLite witness DB to a SQLCipher-encrypted one in place,
/// preserving every row (hashes + chain order intact). Uses SQLCipher's
/// `sqlcipher_export` to copy the whole schema + data into a freshly-keyed DB,
/// then atomically replaces the original. `key_hex` is the SQLCipher key.
fn migrate_plaintext_to_encrypted(path: &Path, key_hex: &str) -> Result<()> {
    let tmp = path.with_extension("db.enc-migrating");
    let _ = std::fs::remove_file(&tmp);
    // `key_hex` is [0-9a-f] only, so single-quoting it is safe; the temp path
    // is one we control (no quotes).
    {
        let conn = Connection::open(path).context("opening plaintext witness DB for migration")?;
        conn.execute_batch(&format!(
            "ATTACH DATABASE '{}' AS enc KEY '{}'; \
             SELECT sqlcipher_export('enc'); \
             DETACH DATABASE enc;",
            tmp.display(),
            key_hex,
        ))
        .context("exporting plaintext witness chain into an encrypted copy")?;
    }
    std::fs::rename(&tmp, path).context("replacing plaintext witness DB with encrypted")?;
    Ok(())
}

/// Refuse a snapshot destination that is, or would replace, the source database or one of its
/// SQLite side files, however it is spelled (Codex review of #1322). A lexical comparison is
/// not enough: a parent-directory symlink, a symlinked destination, or a hard link may alias
/// the live chain.
fn refuse_snapshot_alias(source: &Path, destination: &Path) -> Result<()> {
    let source_real = std::fs::canonicalize(source)
        .with_context(|| format!("resolving chain snapshot source {}", source.display()))?;
    if let Ok(meta) = std::fs::symlink_metadata(destination) {
        anyhow::ensure!(
            !meta.file_type().is_symlink(),
            "chain snapshot destination {} is a symlink; refusing to replace it",
            destination.display()
        );
    }
    let name = destination
        .file_name()
        .with_context(|| format!("chain snapshot destination {} has no file name", destination.display()))?;
    let parent = match destination.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let destination_real = std::fs::canonicalize(parent)
        .with_context(|| format!("resolving chain snapshot dir {}", parent.display()))?
        .join(name);
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut side = source_real.clone().into_os_string();
        side.push(suffix);
        anyhow::ensure!(
            destination_real != Path::new(&side),
            "chain snapshot destination {} resolves to the source {}",
            destination.display(),
            Path::new(&side).display()
        );
    }
    // (dev, ino) on Unix, (volume serial, file index) on Windows: a hard link is caught on both
    // (hestia #342; this check was Unix-only).
    if destination_real.exists() {
        anyhow::ensure!(
            !crate::fsperm::same_file(&destination_real, &source_real)?,
            "chain snapshot destination {} is a hard link to the source {}",
            destination.display(),
            source_real.display()
        );
    }
    Ok(())
}

// A stale journal or WAL at the destination can be associated with a different
// database. This check is defense in depth, not a lock against a concurrent
// actor: callers must supply a fresh path in a privately owned directory.
fn refuse_snapshot_sidecars(destination: &Path) -> Result<()> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut path = destination.as_os_str().to_os_string();
        path.push(suffix);
        match std::fs::symlink_metadata(&path) {
            Ok(_) => anyhow::bail!("chain snapshot destination has an existing SQLite sidecar"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e).context("checking chain snapshot destination sidecar"),
        }
    }
    Ok(())
}

fn refuse_existing_snapshot(destination: &Path) -> Result<()> {
    match std::fs::symlink_metadata(destination) {
        Ok(_) => anyhow::bail!("REFUSED: chain snapshot destination already exists"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("checking chain snapshot destination"),
    }
}

/// Publication has begun and an error cannot establish whether a destination
/// was created. A caller must not treat this as an ordinary no-effect failure.
#[derive(Debug, thiserror::Error)]
#[error("chain snapshot publication outcome UNKNOWN; destination may exist; inspect before retry: {source}")]
pub struct SnapshotPublicationUnknown {
    #[source]
    source: std::io::Error,
}

/// Keep an owned private directory for manual inspection on an unknown
/// publication outcome. Only the outer directory is retained; the inner staging
/// directory may already be gone. A rerun with a fresh private destination is safe.
/// Neither retention nor a later reopen proves crash durability. Other errors drop
/// the directory normally. A retained encrypted snapshot needs an operator-owned
/// retention and cleanup decision.
pub fn retain_unknown_snapshot_directory(
    directory: tempfile::TempDir,
    result: Result<()>,
) -> Result<tempfile::TempDir> {
    match result {
        Ok(()) => Ok(directory),
        Err(error) if error.downcast_ref::<SnapshotPublicationUnknown>().is_some() => {
            let retained = directory.keep();
            Err(error.context(format!(
                "snapshot directory retained for operator inspection at {}; \
                 destination and staging files may or may not exist. A rerun is safe with a \
                 fresh private destination; inspect or remove the retained path under your retention policy",
                retained.display()
            )))
        }
        Err(error) => Err(error),
    }
}

fn snapshot_staging_dir(parent: &Path) -> Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(".hestia-snapshot-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.tempdir_in(parent).context("creating private chain snapshot staging directory")
}

const LATEST_POLICY_DECISION_FOR_MEMBER_SQL: &str =
    "SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
     FROM chain_entries
     WHERE chain_position >= ?4
       AND +event_type IN (?2, ?3)
       AND json_extract(event_data, '$.plugin_id') = ?1
     ORDER BY chain_position DESC";

impl SqliteChainStore {
    /// Copy one consistent encrypted chain snapshot while its live daemon may
    /// continue appending in WAL mode.
    ///
    /// A raw copy of only `witness.db` is not a snapshot once committed frames
    /// may still live in `witness.db-wal`. SQLite's online backup API reads one
    /// transactionally consistent view across both and re-encrypts it through a
    /// separately keyed destination connection. The destination must not exist,
    /// and callers must provide a fresh path in a privately owned directory.
    /// This avoids replacing an open database and sharing its journal or WAL.
    pub fn backup_encrypted(
        source_path: impl AsRef<Path>,
        destination_path: impl AsRef<Path>,
        key: [u8; 32],
    ) -> Result<()> {
        Self::backup_encrypted_after_alias_check(
            source_path.as_ref(), destination_path.as_ref(), key, || {},
        )
    }

    // The callback allows tests to exercise a filesystem change immediately
    // after path validation; normal callers always pass a no-op.
    fn backup_encrypted_after_alias_check<F: FnOnce()>(
        source_path: &Path,
        destination_path: &Path,
        key: [u8; 32],
        after_alias_check: F,
    ) -> Result<()> {
        Self::backup_encrypted_with_hooks(
            source_path, destination_path, key, after_alias_check, || {}, || Ok(()),
        )
    }

    // Deterministic failure seams are used only by the synthetic tests.
    fn backup_encrypted_with_hooks<F, G, H>(
        source_path: &Path,
        destination_path: &Path,
        key: [u8; 32],
        after_alias_check: F,
        before_publish: G,
        after_publish: H,
    ) -> Result<()>
    where
        F: FnOnce(),
        G: FnOnce(),
        H: FnOnce() -> std::io::Result<()>,
    {
        anyhow::ensure!(
            source_path != destination_path,
            "chain snapshot destination must differ from its source"
        );
        if let Some(parent) = destination_path.parent() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("creating chain snapshot dir {}", parent.display())
            })?;
        }
        refuse_snapshot_alias(source_path, destination_path)?;
        refuse_snapshot_sidecars(destination_path)?;
        refuse_existing_snapshot(destination_path)?;
        after_alias_check();
        // The alias check and open are separate operations. Do not recreate a
        // source removed between them, and do not replace a destination if
        // the source cannot be opened.
        let key_hex = hex::encode(key);
        let source = Connection::open_with_flags(
            source_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ).with_context(|| format!("opening chain snapshot source {}", source_path.display()))?;
        source
            .pragma_update(None, "key", &key_hex)
            .with_context(|| "keying chain snapshot source")?;
        source
            .pragma_update(None, "query_only", true)
            .with_context(|| "making chain snapshot source query-only")?;

        // Build in a private directory on the destination filesystem. A failed
        // open, key check, or backup must not destroy the previous snapshot.
        let parent = match destination_path.parent() {
            Some(path) if !path.as_os_str().is_empty() => path,
            _ => Path::new("."),
        };
        let staging_dir = snapshot_staging_dir(parent)?;
        let staged = tempfile::NamedTempFile::new_in(staging_dir.path())
            .context("creating private chain snapshot staging file")?;
        let mut destination = Connection::open(staged.path()).with_context(|| {
            format!(
                "opening staged chain snapshot for {}",
                destination_path.display(),
            )
        })?;
        destination
            .pragma_update(None, "key", &key_hex)
            .with_context(|| "keying chain snapshot destination")?;
        let backup = rusqlite::backup::Backup::new(&source, &mut destination)
            .with_context(|| "starting encrypted chain snapshot")?;
        backup
            .run_to_completion(256, std::time::Duration::from_millis(10), None)
            .with_context(|| "copying encrypted chain snapshot")?;
        drop(backup);
        destination.close().map_err(|(_, error)| error)
            .context("closing staged chain snapshot")?;
        staged.as_file().sync_all().context("syncing staged chain snapshot")?;
        // This is a second check, not a guarantee against uncooperative path
        // replacement between the check and rename.
        refuse_snapshot_alias(source_path, destination_path)?;
        refuse_snapshot_sidecars(destination_path)?;
        refuse_existing_snapshot(destination_path)?;
        before_publish();
        staged.persist_noclobber(destination_path)
            .map_err(|error| SnapshotPublicationUnknown { source: error.error })?;
        // Production passes a no-op here, so only persist_noclobber errors are UNKNOWN.
        // There is no parent-directory fsync after publication.
        after_publish().map_err(|source| SnapshotPublicationUnknown { source })?;
        Ok(())
    }

    /// Open or create the SQLCipher-encrypted witness chain. `key` is the stable
    /// storage key (see [`crate::storage::storage_key`]); it's applied as the
    /// SQLCipher key (hex), so the DB is encrypted at rest. A legacy plaintext
    /// `witness.db` is migrated in place on first open (chain preserved).
    pub fn open(path: impl AsRef<Path>, key: [u8; 32]) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating witness dir {}", parent.display()))?;
        }
        let key_hex = hex::encode(key);

        // One-time migration: re-encrypt a legacy plaintext DB.
        if path.exists() && is_plaintext_sqlite(&path) {
            migrate_plaintext_to_encrypted(&path, &key_hex).with_context(|| {
                format!("migrating plaintext witness chain at {}", path.display())
            })?;
        }

        let conn = Connection::open(&path)
            .with_context(|| format!("opening witness chain at {}", path.display()))?;
        // SQLCipher: key the connection before any other access.
        conn.pragma_update(None, "key", &key_hex)
            .with_context(|| "applying SQLCipher key to witness chain")?;
        // Dashboard and ledger projections must never stand between a
        // governance act and its witness append. One connection mutex cannot
        // provide that property: moving a read outside ServerState would still
        // make append() wait on the store's inner mutex. WAL gives the writer
        // and a stable reader snapshot independent file-level progress. The WAL
        // is encrypted by SQLCipher under the same database key.
        conn.pragma_update(None, "journal_mode", "WAL")
            .with_context(|| "enabling WAL mode for concurrent chain reads")?;
        // GROUP COMMIT (storage::durability). NORMAL keeps COMMIT synchronous and ordered —
        // errors still surface to the appending handler — but drops the fsync from it; the
        // flusher fsyncs the WAL once per group and a request replies only once covered.
        // Auto-checkpoint is OFF here because SQLite runs it INSIDE the commit that crosses
        // 1000 pages, i.e. under the daemon's state lock; the flusher checkpoints at idle.
        conn.pragma_update(None, "synchronous", "NORMAL")
            .with_context(|| "setting synchronous=NORMAL (group commit)")?;
        conn.pragma_update(None, "wal_autocheckpoint", 0)
            .with_context(|| "disabling inline WAL auto-checkpoint")?;
        conn.pragma_update(None, "journal_size_limit", 64 * 1024 * 1024)
            .with_context(|| "bounding the WAL file after checkpoints")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS chain_entries (
                chain_position INTEGER PRIMARY KEY,
                hash           TEXT NOT NULL UNIQUE,
                prev_hash      TEXT NOT NULL,
                event_type     TEXT NOT NULL,
                event_data     TEXT NOT NULL,
                signer_lct     TEXT NOT NULL,
                timestamp      TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_chain_event_type ON chain_entries(event_type);
             CREATE INDEX IF NOT EXISTS idx_chain_timestamp  ON chain_entries(timestamp);
             CREATE INDEX IF NOT EXISTS idx_chain_escalation_id
                 ON chain_entries(json_extract(event_data, '$.escalation_id'));

             CREATE TABLE IF NOT EXISTS chain_subjects (
                chain_position INTEGER NOT NULL,
                plugin_id      TEXT NOT NULL,
                PRIMARY KEY (chain_position, plugin_id)
             );
             CREATE INDEX IF NOT EXISTS idx_chain_subject_member_position
                 ON chain_subjects(plugin_id, chain_position);

             -- Idempotency metadata is deliberately OUTSIDE the hashed witness row.
             -- The mapping commits in the same transaction as its row, but changing
             -- this retry index cannot alter what the witness chain says happened.
             CREATE TABLE IF NOT EXISTS chain_event_keys (
                event_key      TEXT PRIMARY KEY,
                chain_position INTEGER NOT NULL,
                entry_hash     TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_chain_event_key_position
                 ON chain_event_keys(chain_position);

             -- B2 (#339): ADDITIVE. Existing rows are never rewritten; a row written before
             -- signing simply has no row here and verifies as legacy_unsigned. The signature
             -- commits in the same transaction as its row (see append_inner).
             CREATE TABLE IF NOT EXISTS chain_signatures (
                chain_position     INTEGER PRIMARY KEY,
                row_hash           TEXT NOT NULL,
                signature_version  INTEGER NOT NULL,
                chain_id           TEXT NOT NULL,
                witness_lct        TEXT NOT NULL,
                witness_public_key TEXT NOT NULL,
                policy_generation  TEXT NOT NULL,
                signature          TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS chain_meta (
                key   TEXT PRIMARY KEY,
                value TEXT NOT NULL
             );",
        )?;
        backfill_chain_subjects(&conn)?;
        let genesis: Option<String> = conn
            .query_row(
                "SELECT hash FROM chain_entries ORDER BY chain_position ASC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let chain_id = genesis.as_deref().map(chain_id_for_genesis);
        if let Some(id) = &chain_id {
            conn.execute(
                "INSERT OR IGNORE INTO chain_meta (key, value) VALUES (?1, ?2)",
                params![META_CHAIN_ID, id],
            )?;
        }
        let read_conn = Connection::open(&path).with_context(|| {
            format!(
                "opening witness-chain read connection at {}",
                path.display()
            )
        })?;
        read_conn
            .pragma_update(None, "key", &key_hex)
            .with_context(|| "applying SQLCipher key to witness-chain read connection")?;
        read_conn
            .pragma_update(None, "query_only", true)
            .with_context(|| "making witness-chain read connection query-only")?;
        // Pay the O(n) count exactly once, at open, then track it incrementally.
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM chain_entries", [], |row| row.get(0))?;
        let len = std::sync::Arc::new(AtomicU64::new(n as u64));
        let durability = super::durability::Durability::new(&path, &key_hex, len.clone());
        // What a previous run committed is made durable before anything is served from it.
        durability.wait_durable_blocking(n as u64)
            .with_context(|| "syncing the witness chain at open")?;
        Ok(Self {
            conn: Mutex::new(conn),
            read_conn: Mutex::new(read_conn),
            path,
            len,
            durability,
            derivations: crate::derivation_cache::DerivationCache::new(),
            read_high_water: AtomicU64::new(0),
            signer: RwLock::new(None),
            legacy_activation: AtomicBool::new(false),
            chain_id: Mutex::new(chain_id),
        })
    }

    /// Install the chain witness on a chain that is EMPTY (signing starts at genesis, no
    /// boundary) or ALREADY SIGNED (continue, or rotate: rows already signed keep verifying under
    /// the key they carry). Replaces any previous signer and records its aliases in `chain_meta`
    /// so a reader can resolve legacy `signer_lct` strings on older rows.
    ///
    /// A chain holding unsigned rows and no signing evidence is a LEGACY chain: the signer is NOT
    /// installed, nothing is written, and this handle keeps appending unsigned rows. Starting to
    /// sign such a chain records a boundary after an unsigned prefix, which is the per-deployment
    /// migration decision of Decision 0014 §6 (archive-and-sign-from-genesis vs keep the prefix)
    /// — so it is a separate, explicit act ([`Self::activate_signing_with_record`]), never a
    /// side effect of opening the store (Codex review of #1322).
    pub fn install_witness_signer(&self, signer: Arc<ChainWitnessSigner>) -> Result<WitnessInstall> {
        let mode = {
            let conn = self.conn.lock().unwrap();
            let mode = if signing_boundary(&conn)?.is_some() {
                WitnessInstall::AlreadySigned
            } else if conn
                .query_row("SELECT 1 FROM chain_entries LIMIT 1", [], |_| Ok(()))
                .optional()?
                .is_none()
            {
                WitnessInstall::Fresh
            } else {
                WitnessInstall::LegacyDeferred
            };
            if mode == WitnessInstall::LegacyDeferred {
                return Ok(mode);
            }
            record_signer_aliases(&conn, &signer)?;
            mode
        };
        *self.signer.write().unwrap() = Some(signer);
        Ok(mode)
    }

    /// The explicit legacy activation: install `signer` on a chain that already holds unsigned
    /// rows, so the next append records `signed_from_position` after them and everything earlier
    /// stays `legacy_unsigned`. This is the bare primitive: it checks nothing, records no
    /// evidence, and leaves the boundary to whichever row happens to be appended next. No daemon
    /// or CLI path calls it; the operator path is [`Self::activate_signing_with_record`].
    pub fn activate_signing_on_legacy_chain(&self, signer: Arc<ChainWitnessSigner>) -> Result<()> {
        {
            let conn = self.conn.lock().unwrap();
            record_signer_aliases(&conn, &signer)?;
        }
        self.legacy_activation.store(true, Ordering::Release);
        *self.signer.write().unwrap() = Some(signer);
        Ok(())
    }

    /// The operator path for the legacy activation (#339 / #1322): start signing a chain that
    /// holds unsigned rows, with the activation row itself as the first signed row.
    ///
    /// One transaction decides and acts. Inside it the store checks that the chain has no
    /// signing evidence, is not empty, is the chain `expect_chain_id` names and holds at least
    /// `min_prefix_len` rows; reads where the unsigned prefix ends; asks `build` for the row's
    /// event data given that evidence; then inserts the row, its signature and
    /// `signed_from_position` together. So `signed_from_position` is the activation row's own
    /// position, and no other row can land between the evidence and the boundary. `signer` is
    /// installed on this handle only after the commit.
    ///
    /// A refusal is a [`LegacyActivationRefusal`] (downcast the error) and writes nothing: the
    /// checks precede the first write, and any later failure rolls the transaction back.
    pub fn activate_signing_with_record(
        &self,
        signer: Arc<ChainWitnessSigner>,
        expect_chain_id: &str,
        min_prefix_len: u64,
        event_type: &str,
        signer_lct: &str,
        build: &dyn Fn(&LegacyActivationEvidence) -> Result<serde_json::Value>,
    ) -> Result<(ChainEntry, LegacyActivationEvidence)> {
        let seen = std::cell::RefCell::new(None);
        let recording = |evidence: &LegacyActivationEvidence| {
            *seen.borrow_mut() = Some(evidence.clone());
            build(evidence)
        };
        let args = ActivationArgs { signer, expect_chain_id, min_prefix_len, build: &recording };
        let (entry, _inserted) = self.append_inner(
            None,
            &[],
            event_type,
            serde_json::Value::Null,
            signer_lct,
            Some(&args),
        )?;
        let evidence = seen
            .into_inner()
            .context("legacy activation committed without reading its evidence")?;
        Ok((entry, evidence))
    }

    /// The installed chain witness, if any.
    pub fn witness_signer(&self) -> Option<Arc<ChainWitnessSigner>> {
        self.signer.read().unwrap().clone()
    }

    /// Bind the policy generation the installed witness signs subsequent rows under. A no-op
    /// without a signer.
    pub fn set_policy_generation(&self, generation: &str) {
        if let Some(s) = self.signer.read().unwrap().as_ref() {
            s.set_policy_generation(generation);
        }
    }

    /// The position from which this chain must be signed, if it has ever been signed: the
    /// earlier of the recorded boundary and the first surviving signature row (see
    /// [`signing_boundary`]). Daemon startup and the CLI opener refuse to run without the
    /// witness key when this is `Some`, so it must not trust the metadata row alone.
    pub fn signed_from(&self) -> Result<Option<u64>> {
        let conn = self.conn.lock().unwrap();
        signing_boundary(&conn)
    }

    /// The chain's stable id (`hestia-chain:<genesis hash>`), once it has a genesis row.
    pub fn chain_id(&self) -> Option<String> {
        self.chain_id.lock().unwrap().clone()
    }

    /// The chain-witness signature attached to the row at `chain_position`, if any.
    pub fn signature_for(&self, chain_position: u64) -> Result<Option<ChainSignatureRecord>> {
        let conn = self.observed(&self.read_conn)?;
        conn.query_row(
            "SELECT chain_position, row_hash, signature_version, chain_id, witness_lct,
                    witness_public_key, policy_generation, signature
               FROM chain_signatures WHERE chain_position = ?1",
            params![chain_position as i64],
            row_to_signature,
        )
        .optional()
        .map_err(Into::into)
    }

    /// DURABLE READS: a request that reads chain rows may reply with them, so it must not reply
    /// before every row its read could see is durable.
    ///
    /// The frontier is the read's OWN snapshot, not a length sampled beside it (Codex review
    /// 18933). Sampling `len` before taking the connection let a writer commit in between, and
    /// the SELECT then returned a row the scope never waited for; sampling just after taking
    /// it is not enough on `read_conn`, whose snapshot is fixed only by its first SELECT, and
    /// `len` itself trails COMMIT by an instruction. So every read runs in one read
    /// transaction whose FIRST statement fixes the snapshot and reads its frontier
    /// (`MAX(chain_position) + 1`, an O(log n) primary-key lookup); every later statement of
    /// the read sees exactly that snapshot, so nothing it returns lies beyond the frontier it
    /// registered. The transaction ends when the guard drops (after every statement borrowed
    /// from it). Registration is a no-op outside a request scope; the store-wide
    /// [`Self::read_high_water`] records it regardless, for readers with no scope.
    fn observed<'a>(&'a self, conn: &'a Mutex<Connection>) -> Result<ObservedConn<'a>> {
        let guard = conn.lock().unwrap();
        guard.execute_batch("BEGIN DEFERRED")?;
        let frontier = guard.query_row(
            "SELECT COALESCE(MAX(chain_position) + 1, 0) FROM chain_entries",
            [],
            |r| r.get::<_, i64>(0),
        );
        let frontier = match frontier {
            Ok(f) => f.max(0) as u64,
            Err(e) => {
                let _ = guard.execute_batch("ROLLBACK");
                return Err(e.into());
            }
        };
        self.read_high_water.fetch_max(frontier, Ordering::AcqRel);
        super::durability::note_observed(&self.durability, frontier);
        Ok(ObservedConn { guard })
    }

    /// The highest snapshot frontier any read of this store has observed: a reader outside a
    /// request scope (the dashboard worker, on the blocking pool) waits for this to be durable
    /// before publishing what it read.
    pub fn read_high_water(&self) -> u64 {
        self.read_high_water.load(Ordering::Acquire)
    }

    /// `read_from`, clamped to the DURABLE frontier: for projectors that act outward on what they
    /// read (the disposition lane) and must never act on a row an OS crash could still take back.
    pub fn read_from_durable(&self, from_position: u64, limit: u64) -> Result<Vec<ChainEntry>> {
        let durable = self.durability.frontier().durable;
        let mut rows = self.read_from(from_position, limit)?;
        rows.retain(|e| e.chain_position < durable);
        Ok(rows)
    }

    /// The group-commit durability frontier for this chain (see `storage::durability`).
    pub fn durability(&self) -> &std::sync::Arc<super::durability::Durability> {
        &self.durability
    }

    /// The event-triggered trust derivation cache over this chain.
    pub fn derivations(&self) -> &crate::derivation_cache::DerivationCache {
        &self.derivations
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Number of entries currently in the chain. O(1) — see [`SqliteChainStore::len`]'s
    /// field docs for why this being a `COUNT(*)` cost every member a fail-closed deny.
    ///
    /// Still returns `Result` so the 14 call sites are untouched by the change; the
    /// error arm is now unreachable, which is the point.
    pub fn len(&self) -> Result<u64> {
        Ok(self.len.load(Ordering::Acquire))
    }

    pub fn is_empty(&self) -> Result<bool> {
        Ok(self.len()? == 0)
    }

    /// Most recent entry's hash, or the genesis sentinel if empty.
    pub fn tail_hash(&self) -> Result<String> {
        let conn = self.observed(&self.read_conn)?;
        let h: Option<String> = conn
            .query_row(
                "SELECT hash FROM chain_entries ORDER BY chain_position DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(h.unwrap_or_else(|| GENESIS_PREV_HASH.to_string()))
    }

    /// Append a new entry.
    ///
    /// With a [`ChainWitnessSigner`] installed, the row is signed in the same transaction as
    /// its insert (#339), and a `signer_lct` equal to one of the signer's recorded aliases (the
    /// sovereign's legacy `phase1-placeholder` anchor) is stored as the witness's real,
    /// key-derived LCT — the alias itself is recorded in `chain_meta`. Without a signer the
    /// row is appended unsigned, which is refused once the chain has any signed row.
    pub fn append(
        &self,
        event_type: &str,
        event_data: serde_json::Value,
        signer_lct: &str,
    ) -> Result<ChainEntry> {
        self.append_inner(None, &[], event_type, event_data, signer_lct, None)
            .map(|(entry, _inserted)| entry)
    }

    /// Resolve the exact witness already bound to an idempotency key.
    ///
    /// Used when a crash landed the witness but not the queue-side operation
    /// tombstone. The caller can validate immutable application binding against
    /// the first witness instead of rebuilding it with a new session id.
    pub fn event_by_key(&self, event_key: &str) -> Result<Option<ChainEntry>> {
        let conn = self.observed(&self.read_conn)?;
        conn.query_row(
            "SELECT e.chain_position, e.hash, e.prev_hash, e.event_type, e.event_data,
                    e.signer_lct, e.timestamp
               FROM chain_event_keys k
               JOIN chain_entries e
                 ON e.chain_position = k.chain_position AND e.hash = k.entry_hash
              WHERE k.event_key = ?1",
            params![event_key],
            row_to_entry,
        )
        .optional()?
        .transpose()
    }

    /// Append one witnessed fact exactly once for a durable caller-defined key.
    ///
    /// F3 receipt routing crosses the witness DB and inbox DB, so a crash can land
    /// between them. Retrying with the same key returns the existing chain row
    /// instead of appending a duplicate transport fact.
    pub fn append_once(
        &self,
        event_key: &str,
        event_type: &str,
        event_data: serde_json::Value,
        signer_lct: &str,
    ) -> Result<(ChainEntry, bool)> {
        anyhow::ensure!(!event_key.trim().is_empty(), "witness event_key must not be empty");
        self.append_inner(Some(event_key), &[], event_type, event_data, signer_lct, None)
    }

    /// [`append_once`](Self::append_once), with MORE keys bound to the same row in the same
    /// transaction, for a fact that is looked up several ways (an action receipt: by the
    /// reporter's seq, by the reporter's own key, and by its position among the receipts
    /// about one subject).
    ///
    /// `event_key` keeps `append_once`'s replay rule, and a replay must also name only keys
    /// of that row: an alias that is unbound or bound elsewhere refuses the replay (it is
    /// never bound late). Each of `alias_keys` is a lookup only: it is bound when the row is
    /// inserted, and an alias already bound to another row refuses the append, so nothing
    /// lands. Either every key names the row or none does; a
    /// crash cannot leave a row reachable by one and not another.
    pub fn append_once_aliased(
        &self,
        event_key: &str,
        alias_keys: &[&str],
        event_type: &str,
        event_data: serde_json::Value,
        signer_lct: &str,
    ) -> Result<(ChainEntry, bool)> {
        anyhow::ensure!(!event_key.trim().is_empty(), "witness event_key must not be empty");
        for (i, alias) in alias_keys.iter().enumerate() {
            anyhow::ensure!(!alias.trim().is_empty(), "witness alias_key must not be empty");
            anyhow::ensure!(
                *alias != event_key && !alias_keys[..i].contains(alias),
                "witness alias_key '{alias}' repeats another key of the same row"
            );
        }
        self.append_inner(Some(event_key), alias_keys, event_type, event_data, signer_lct, None)
    }

    fn append_inner(
        &self,
        event_key: Option<&str>,
        alias_keys: &[&str],
        event_type: &str,
        mut event_data: serde_json::Value,
        signer_lct: &str,
        activation: Option<&ActivationArgs<'_>>,
    ) -> Result<(ChainEntry, bool)> {
        // Durability lost: nothing more may be acknowledged as witnessed until a restart
        // rebuilds memory from what the chain actually holds.
        anyhow::ensure!(
            !self.durability.poisoned(),
            "witness chain refuses appends: an fsync failed and the daemon must restart"
        );
        // The write connection is taken BEFORE the signer is read. A legacy activation installs
        // its signer while still holding this lock, so an append queued behind it reads the new
        // signer rather than a stale `None` (which the downgrade refusal below would reject).
        let mut conn = self.conn.lock().unwrap();
        let signer = match activation {
            Some(act) => Some(act.signer.clone()),
            None => self.signer.read().unwrap().clone(),
        };
        let signer_lct: String = match &signer {
            Some(s) => s.canonical_signer(signer_lct),
            None => signer_lct.to_string(),
        };
        let signer_lct = signer_lct.as_str();
        let same_signer = |recorded: &str| match &signer {
            Some(s) => s.canonical_signer(recorded) == signer_lct,
            None => recorded == signer_lct,
        };
        let tx = conn.transaction()?;

        if let Some(key) = event_key {
            let existing = tx
                .query_row(
                    "SELECT e.chain_position, e.hash, e.prev_hash, e.event_type, e.event_data,
                            e.signer_lct, e.timestamp
                       FROM chain_event_keys k
                       JOIN chain_entries e
                         ON e.chain_position = k.chain_position AND e.hash = k.entry_hash
                      WHERE k.event_key = ?1",
                    params![key],
                    row_to_entry,
                )
                .optional()?;
            if let Some(entry) = existing {
                let entry = entry?;
                anyhow::ensure!(
                    entry.event_type == event_type
                        && entry.event_data == event_data
                        && same_signer(&entry.signer_lct),
                    "witness event_key '{key}' was replayed with a different fact"
                );
                // A replay names the same keys too: an alias the first append bound to this
                // row must still name it, and a new alias is refused rather than bound late.
                for alias in alias_keys {
                    let bound: Option<i64> = tx
                        .query_row(
                            "SELECT chain_position FROM chain_event_keys WHERE event_key = ?1",
                            params![alias],
                            |row| row.get(0),
                        )
                        .optional()?;
                    anyhow::ensure!(
                        bound == Some(entry.chain_position as i64),
                        "witness event_key '{key}' was replayed with alias_key '{alias}', \
                         which does not name that row"
                    );
                }
                // A replay answers with a row that may be committed but not yet fsynced: the
                // retrying request must wait for it exactly as the first one does.
                super::durability::note_appended(&self.durability, entry.chain_position + 1);
                return Ok((entry, false));
            }
        }
        for alias in alias_keys {
            let bound: Option<i64> = tx
                .query_row(
                    "SELECT chain_position FROM chain_event_keys WHERE event_key = ?1",
                    params![alias],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(pos) = bound {
                anyhow::bail!(
                    "witness alias_key '{alias}' is already bound to the row at position {pos}"
                );
            }
        }

        let (prev_hash, chain_position): (String, u64) = {
            let prev: Option<(String, i64)> = tx
                .query_row(
                    "SELECT hash, chain_position FROM chain_entries \
                     ORDER BY chain_position DESC LIMIT 1",
                    [],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
                )
                .optional()?;
            match prev {
                Some((h, pos)) => (h, (pos + 1) as u64),
                None => (GENESIS_PREV_HASH.to_string(), 0),
            }
        };

        // Downgrade refusal: a handle without the witness key must not extend a signed chain
        // with an unsigned row (verification would report it as tampering, correctly). The
        // boundary is read inside this transaction from both evidence sources, so neither a
        // deleted metadata row nor a concurrent writer can slip an unsigned row past it. It is
        // read for signed appends too: a malformed record refuses every append.
        let boundary = signing_boundary(&tx)?;
        if let Some(act) = activation {
            // The legacy activation. Every refusal is decided here, before the first write.
            if let Some(signed_from) = boundary {
                return Err(LegacyActivationRefusal::AlreadySigned { signed_from }.into());
            }
            if chain_position == 0 {
                return Err(LegacyActivationRefusal::EmptyChain.into());
            }
            let genesis: String = tx.query_row(
                "SELECT hash FROM chain_entries ORDER BY chain_position ASC LIMIT 1",
                [],
                |r| r.get(0),
            )?;
            let chain_id = chain_id_for_genesis(&genesis);
            if chain_id != act.expect_chain_id {
                return Err(LegacyActivationRefusal::ChainIdMismatch {
                    expected: act.expect_chain_id.to_string(),
                    found: chain_id,
                }
                .into());
            }
            if chain_position < act.min_prefix_len {
                return Err(LegacyActivationRefusal::PrefixShorter {
                    min_prefix_len: act.min_prefix_len,
                    found: chain_position,
                }
                .into());
            }
            let evidence = LegacyActivationEvidence {
                chain_id,
                prefix_len: chain_position,
                last_unsigned_position: chain_position - 1,
                last_unsigned_hash: prev_hash.clone(),
                signed_from_position: chain_position,
                witness_lct: act.signer.witness_lct().to_string(),
                witness_public_key: act.signer.public_key_hex().to_string(),
                policy_generation: act.signer.policy_generation(),
            };
            event_data = (act.build)(&evidence)?;
            record_signer_aliases(&tx, &act.signer)?;
        } else if signer.is_none() {
            if let Some(from) = boundary {
                anyhow::bail!(
                    "witness chain refuses an unsigned append: rows from position {from} on are \
                     signed (#339), and this handle has no chain witness signer installed"
                );
            }
        } else if boundary.is_none()
            && chain_position > 0
            && !self.legacy_activation.load(Ordering::Acquire)
        {
            // The signer was installed on an empty chain, and another handle has since appended
            // unsigned rows. Signing now would establish a boundary after an unsigned prefix —
            // the legacy activation — as a side effect of a race. Refuse instead.
            anyhow::bail!(
                "witness chain refuses to start signing at position {chain_position}: the chain \
                 holds unsigned rows and no signing boundary, and starting one there is the \
                 explicit legacy activation (activate_signing_on_legacy_chain), not an append"
            );
        }

        let timestamp = Utc::now();
        let event_json = serde_json::to_string(&event_data)?;
        let hash = compute_hash(&prev_hash, &timestamp, event_type, &event_json);
        let mut new_chain_id: Option<String> = None;

        tx.execute(
            "INSERT INTO chain_entries
                (chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                chain_position as i64,
                hash,
                prev_hash,
                event_type,
                event_json,
                signer_lct,
                timestamp.to_rfc3339(),
            ],
        )?;
        index_chain_subjects(&tx, chain_position, event_type, &event_data)?;
        if let Some(key) = event_key {
            tx.execute(
                "INSERT INTO chain_event_keys (event_key, chain_position, entry_hash)
                 VALUES (?1, ?2, ?3)",
                params![key, chain_position as i64, hash],
            )?;
        }
        for alias in alias_keys {
            tx.execute(
                "INSERT INTO chain_event_keys (event_key, chain_position, entry_hash)
                 VALUES (?1, ?2, ?3)",
                params![alias, chain_position as i64, hash],
            )?;
        }
        if let Some(signer) = &signer {
            // The chain id is the genesis hash: this row's own when it IS genesis. Read inside
            // the transaction when not cached, so another handle's genesis is seen.
            let cached = self.chain_id.lock().unwrap().clone();
            let chain_id = match cached {
                Some(id) => id,
                None if chain_position == 0 => chain_id_for_genesis(&hash),
                None => {
                    let g: String = tx.query_row(
                        "SELECT hash FROM chain_entries ORDER BY chain_position ASC LIMIT 1",
                        [],
                        |r| r.get(0),
                    )?;
                    chain_id_for_genesis(&g)
                }
            };
            let policy_generation = signer.policy_generation();
            let pre = signature_preimage(
                &chain_id,
                chain_position,
                &hash,
                signer_lct,
                signer.witness_lct(),
                signer.public_key_hex(),
                &policy_generation,
            );
            let signature = signer.keypair.sign(&pre).to_hex();
            tx.execute(
                "INSERT INTO chain_signatures
                    (chain_position, row_hash, signature_version, chain_id, witness_lct,
                     witness_public_key, policy_generation, signature)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    chain_position as i64,
                    hash,
                    CHAIN_SIGNATURE_VERSION_V1,
                    chain_id,
                    signer.witness_lct(),
                    signer.public_key_hex(),
                    policy_generation,
                    signature,
                ],
            )?;
            // The boundary is recorded only when this row STARTS signing. If signatures already
            // exist but the record is gone, writing this position would forge a later boundary
            // and erase the verifier's evidence of the deletion; leave it missing instead.
            if boundary.is_none() {
                tx.execute(
                    "INSERT OR IGNORE INTO chain_meta (key, value) VALUES (?1, ?2)",
                    params![META_SIGNED_FROM, chain_position.to_string()],
                )?;
            }
            tx.execute(
                "INSERT OR IGNORE INTO chain_meta (key, value) VALUES (?1, ?2)",
                params![META_CHAIN_ID, chain_id],
            )?;
            new_chain_id = Some(chain_id);
        }
        tx.commit()?;
        if let Some(act) = activation {
            // Installed only now that the boundary is committed, and while the write connection
            // is still held: the next append on this handle signs.
            *self.signer.write().unwrap() = Some(act.signer.clone());
        }
        if let Some(id) = new_chain_id {
            let mut cached = self.chain_id.lock().unwrap();
            if cached.is_none() {
                *cached = Some(id);
            }
        } else if chain_position == 0 {
            let mut cached = self.chain_id.lock().unwrap();
            if cached.is_none() {
                *cached = Some(chain_id_for_genesis(&hash));
            }
        }
        self.len.fetch_add(1, Ordering::Release);
        self.durability.note_commit();
        super::durability::note_appended(&self.durability, chain_position + 1);

        let entry = ChainEntry {
            hash,
            prev_hash,
            timestamp,
            event_type: event_type.to_string(),
            event_data,
            signer_lct: signer_lct.to_string(),
            chain_position,
        };
        self.derivations.observe(&entry);
        Ok((entry, true))
    }
    /// Most recent `limit` entries in descending chain_position order.
    pub fn read_recent(&self, limit: u64) -> Result<Vec<ChainEntry>> {
        let conn = self.observed(&self.conn)?;
        let mut stmt = conn.prepare(
            "SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
             FROM chain_entries
             ORDER BY chain_position DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], row_to_entry)?;
        let mut out = Vec::with_capacity(limit as usize);
        for r in rows {
            out.push(r??);
        }
        Ok(out)
    }

    /// Up to `limit` entries AT-or-after `from_position`, ascending — the
    /// cursor-page read a projector makes (#480 revised review: a work queue is
    /// paged by position, never an absence-inference sweep over the tail).
    ///
    /// `from_position` is the NEXT UNREAD position, not the last processed one:
    /// `chain_position` starts at 0 (`append` genesises at 0), so "last
    /// processed + 1" is the only watermark that has a representation for an
    /// empty chain. The position is the table's INTEGER PRIMARY KEY, so the page
    /// is an index walk, not a scan, and no filter state lives anywhere but the
    /// caller's cursor. Ascending order matters — a projector that walks
    /// newest-first could skip rows forever if appends outpace the page.
    pub fn read_from(&self, from_position: u64, limit: u64) -> Result<Vec<ChainEntry>> {
        let conn = self.observed(&self.conn)?;
        let mut stmt = conn.prepare(
            "SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
             FROM chain_entries
             WHERE chain_position >= ?1
             ORDER BY chain_position ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![from_position as i64, limit as i64], row_to_entry)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r??);
        }
        Ok(out)
    }

    /// Up to `limit` entries strictly BEFORE `before_position`, newest first —
    /// the backward page for a bounded lookup walking toward a floor (#480
    /// review, defect 3: the pointer resolvers' fallback used to materialize a
    /// 20,000-entry window under the shared-state read path; a lookup by
    /// event_data id has no index, so it pages instead). `before_position` is
    /// EXCLUSIVE; pass a value past the tail to start at the newest entry.
    pub fn read_before(&self, before_position: u64, limit: u64) -> Result<Vec<ChainEntry>> {
        let conn = self.observed(&self.conn)?;
        // u64::MAX as i64 would wrap negative — clamp into range.
        let before = i64::try_from(before_position).unwrap_or(i64::MAX);
        let mut stmt = conn.prepare(
            "SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
             FROM chain_entries
             WHERE chain_position < ?1
             ORDER BY chain_position DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![before, limit as i64], row_to_entry)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r??);
        }
        Ok(out)
    }

    /// Most recent entries at-or-after `cutoff_rfc3339` (a calendar window),
    /// descending chain_position, capped at `limit`. `None` = no calendar
    /// filter (plain `read_recent`).
    ///
    /// Why this exists: a count-limited window (`read_recent(50)`) silently
    /// evicts a quiet signer's entries whenever busier signers churn — a
    /// filtered view then reads as "emptied" while the chain is intact (the
    /// filtered-window illusion). A calendar window keeps every signer's
    /// entries for the period, so filters shrink only when time passes.
    /// Timestamps are RFC3339 UTC text written by one code path, so the
    /// lexicographic `>=` matches chronological order for this data.
    pub fn read_recent_window(
        &self,
        cutoff_rfc3339: Option<&str>,
        limit: u64,
    ) -> Result<Vec<ChainEntry>> {
        let Some(cutoff) = cutoff_rfc3339 else {
            return self.read_recent(limit);
        };
        let conn = self.observed(&self.conn)?;
        let mut stmt = conn.prepare(
            "SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
             FROM chain_entries
             WHERE timestamp >= ?1
             ORDER BY chain_position DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![cutoff, limit as i64], row_to_entry)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r??);
        }
        Ok(out)
    }

    /// Most-recent entries of specific event types, newest first.
    ///
    /// Exists so the governance ledger can find admin acts without pulling every member act into
    /// memory to throw away. Admin events are rare — a handful a day against thousands of
    /// outcomes — so a scan-then-filter would have to materialise ~100k entries to surface ~50,
    /// and that is the exact bulk-read-retention shape measured on 2026-08-04: RSS 60MB → 526MB
    /// inside one five-minute interval, then flat. Filtering in SQL makes `limit` mean "how many
    /// admin acts", so a wide time range costs what its ANSWER costs rather than what the chain
    /// weighs.
    ///
    /// An empty `event_types` returns no rows rather than everything: a caller that computed an
    /// empty type list is asking for nothing, and widening that to the whole chain would be the
    /// same silent-widening failure the ledger's status filter refuses.
    /// Stream a window and let the caller PROJECT each row, without ever building a
    /// `Vec<ChainEntry>` — which is to say, without holding N parsed `serde_json::Value`
    /// trees alive at once.
    ///
    /// # Why this exists
    ///
    /// `ChainEntry.event_data` is a fully parsed `serde_json::Value`. `row_to_entry`
    /// parses it for every row, so a caller that wants three scalars out of ten thousand
    /// entries pays for ten thousand JSON trees and keeps them all until it drops the Vec.
    ///
    /// Measured on this fleet, 2026-08-06: a single dashboard poll issued
    /// `read_recent(10_000)` for stats plus a windowed read for the feed, and the stats
    /// loop's entire use of `event_data` was `.get("plugin_id")`, `.get("decision")` and
    /// two siblings — top-level scalars. The daemon grew 164 MB → 1.35 GB in twenty-one
    /// minutes of ordinary use, `Anonymous: 1364 MB` of `Rss: 1382 MB`, flat at idle and
    /// stepping on every heavy read. Not a leak by reference: retention by allocator,
    /// driven by materialising trees nobody wanted.
    ///
    /// # What the caller gets
    ///
    /// `event_data` arrives as `&str`, borrowed from the sqlite row and valid only for
    /// the duration of the closure. Deserialise it into a **small struct naming just the
    /// fields you need** — serde skips unknown keys without allocating them, so peak
    /// memory becomes O(projection) per row instead of O(whole document). Returning
    /// `None` drops the row entirely, so a filter costs nothing downstream.
    ///
    /// Prefer this over `read_recent*` for anything windowed. The eager readers remain
    /// for callers that genuinely need whole entries (chain replay, derivation), where
    /// the parse is the point rather than an accident.
    pub fn scan_recent<T>(
        &self,
        cutoff_rfc3339: Option<&str>,
        event_types: Option<&[&str]>,
        limit: u64,
        mut project: impl FnMut(ChainRowRef<'_>) -> Option<T>,
    ) -> Result<Vec<T>> {
        // An empty type list asks for nothing. Same rule as `read_recent_by_types`:
        // widening it to the whole chain would answer a question nobody posed.
        if matches!(event_types, Some(t) if t.is_empty()) {
            return Ok(Vec::new());
        }
        let conn = self.observed(&self.read_conn)?;
        let mut where_parts: Vec<String> = Vec::new();
        if let Some(types) = event_types {
            where_parts.push(format!("event_type IN ({})", vec!["?"; types.len()].join(",")));
        }
        if cutoff_rfc3339.is_some() {
            where_parts.push("timestamp >= ?".to_string());
        }
        let where_sql = if where_parts.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", where_parts.join(" AND "))
        };
        let sql = format!(
            "SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
             FROM chain_entries {where_sql}
             ORDER BY chain_position DESC LIMIT ?"
        );
        let mut stmt = conn.prepare(&sql)?;

        let mut binds: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        if let Some(types) = event_types {
            for t in types {
                binds.push(Box::new(t.to_string()));
            }
        }
        if let Some(c) = cutoff_rfc3339 {
            binds.push(Box::new(c.to_string()));
        }
        binds.push(Box::new(limit as i64));
        let refs: Vec<&dyn rusqlite::ToSql> = binds.iter().map(std::convert::AsRef::as_ref).collect();

        let mut rows = stmt.query(refs.as_slice())?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let row_ref = ChainRowRef {
                chain_position: row.get::<_, i64>(0)? as u64,
                hash: row.get_ref(1)?.as_str()?,
                prev_hash: row.get_ref(2)?.as_str()?,
                event_type: row.get_ref(3)?.as_str()?,
                event_data: row.get_ref(4)?.as_str()?,
                signer_lct: row.get_ref(5)?.as_str()?,
                timestamp: row.get_ref(6)?.as_str()?,
            };
            if let Some(v) = project(row_ref) {
                out.push(v);
            }
        }
        Ok(out)
    }

    /// Read derivation rows addressed to any of `subject_plugin_ids`, plus the global
    /// records that can change how those rows are interpreted.
    pub fn scan_subjects_recent<T>(
        &self,
        subject_plugin_ids: &[&str],
        cutoff_rfc3339: Option<&str>,
        event_types: &[&str],
        limit: u64,
        mut project: impl FnMut(ChainRowRef<'_>) -> Option<T>,
    ) -> Result<Vec<T>> {
        if subject_plugin_ids.is_empty() || event_types.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.observed(&self.read_conn)?;
        let type_placeholders = vec!["?"; event_types.len()].join(",");
        let subject_placeholders = vec!["?"; subject_plugin_ids.len()].join(",");
        let global_placeholders = vec!["?"; DERIVATION_GLOBAL_EVENT_TYPES.len()].join(",");
        let mut sql = format!(
            "SELECT e.chain_position, e.hash, e.prev_hash, e.event_type, e.event_data,
                    e.signer_lct, e.timestamp
               FROM chain_entries e
              WHERE e.event_type IN ({type_placeholders})
                AND (e.chain_position IN (
                        SELECT chain_position FROM chain_subjects
                         WHERE plugin_id IN ({subject_placeholders})
                    )
                    OR e.event_type IN ({global_placeholders}))"
        );
        if cutoff_rfc3339.is_some() {
            sql.push_str(" AND e.timestamp >= ?");
        }
        sql.push_str(" ORDER BY e.chain_position DESC LIMIT ?");
        let mut stmt = conn.prepare(&sql)?;
        let mut binds: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        for event_type in event_types {
            binds.push(Box::new(event_type.to_string()));
        }
        for plugin_id in subject_plugin_ids {
            binds.push(Box::new(plugin_id.to_string()));
        }
        for event_type in DERIVATION_GLOBAL_EVENT_TYPES {
            binds.push(Box::new(event_type.to_string()));
        }
        if let Some(cutoff) = cutoff_rfc3339 {
            binds.push(Box::new(cutoff.to_string()));
        }
        binds.push(Box::new(limit as i64));
        let refs: Vec<&dyn rusqlite::ToSql> = binds.iter().map(std::convert::AsRef::as_ref).collect();
        let mut rows = stmt.query(refs.as_slice())?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let row_ref = ChainRowRef {
                chain_position: row.get::<_, i64>(0)? as u64,
                hash: row.get_ref(1)?.as_str()?,
                prev_hash: row.get_ref(2)?.as_str()?,
                event_type: row.get_ref(3)?.as_str()?,
                event_data: row.get_ref(4)?.as_str()?,
                signer_lct: row.get_ref(5)?.as_str()?,
                timestamp: row.get_ref(6)?.as_str()?,
            };
            if let Some(value) = project(row_ref) {
                out.push(value);
            }
        }
        Ok(out)
    }

    /// One bounded backward page over a timeframe and optional event-type set (#488).
    /// The timestamp predicate uses `idx_chain_timestamp`; `before_position` is exclusive.
    /// Continuation is measured from selected rows, before projection, so dropping every
    /// projected row cannot make older matches look absent.
    pub fn scan_recent_page<T>(
        &self,
        cutoff_rfc3339: Option<&str>,
        event_types: Option<&[&str]>,
        before_position: Option<u64>,
        limit: u64,
        mut project: impl FnMut(ChainRowRef<'_>) -> Option<T>,
    ) -> Result<ChainScanPage<T>> {
        if matches!(event_types, Some(t) if t.is_empty()) {
            return Ok(ChainScanPage { rows: Vec::new(), before_position: None, scanned: 0 });
        }
        let limit = limit.clamp(1, ROUTINE_CHAIN_MAX);
        let conn = self.observed(&self.read_conn)?;
        let mut where_parts: Vec<String> = Vec::new();
        if let Some(types) = event_types {
            where_parts.push(format!("event_type IN ({})", vec!["?"; types.len()].join(",")));
        }
        if cutoff_rfc3339.is_some() {
            where_parts.push("timestamp >= ?".to_string());
        }
        where_parts.push("chain_position < ?".to_string());
        let from_sql = if cutoff_rfc3339.is_some() {
            "chain_entries INDEXED BY idx_chain_timestamp"
        } else {
            "chain_entries"
        };
        let sql = format!(
            "SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
             FROM {from_sql} WHERE {}
             ORDER BY chain_position DESC LIMIT ?",
            where_parts.join(" AND ")
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut binds: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        if let Some(types) = event_types {
            for t in types {
                binds.push(Box::new(t.to_string()));
            }
        }
        if let Some(c) = cutoff_rfc3339 {
            binds.push(Box::new(c.to_string()));
        }
        let before = before_position.unwrap_or(u64::MAX);
        binds.push(Box::new(i64::try_from(before).unwrap_or(i64::MAX)));
        binds.push(Box::new((limit + 1) as i64));
        let refs: Vec<&dyn rusqlite::ToSql> = binds.iter().map(std::convert::AsRef::as_ref).collect();

        let mut rows = stmt.query(refs.as_slice())?;
        let mut out = Vec::new();
        let mut scanned = 0u64;
        let mut oldest_scanned = None;
        let mut continuation = None;
        while let Some(row) = rows.next()? {
            let position = row.get::<_, i64>(0)? as u64;
            if scanned == limit {
                continuation = oldest_scanned;
                break;
            }
            scanned += 1;
            oldest_scanned = Some(position);
            let row_ref = ChainRowRef {
                chain_position: position,
                hash: row.get_ref(1)?.as_str()?,
                prev_hash: row.get_ref(2)?.as_str()?,
                event_type: row.get_ref(3)?.as_str()?,
                event_data: row.get_ref(4)?.as_str()?,
                signer_lct: row.get_ref(5)?.as_str()?,
                timestamp: row.get_ref(6)?.as_str()?,
            };
            if let Some(v) = project(row_ref) {
                out.push(v);
            }
        }
        Ok(ChainScanPage { rows: out, before_position: continuation, scanned })
    }

    pub fn read_recent_by_types(
        &self,
        cutoff_rfc3339: Option<&str>,
        event_types: &[&str],
        limit: u64,
    ) -> Result<Vec<ChainEntry>> {
        if event_types.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.observed(&self.conn)?;
        let placeholders = vec!["?"; event_types.len()].join(",");
        let (sql, has_cutoff) = match cutoff_rfc3339 {
            Some(_) => (
                format!(
                    "SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
                     FROM chain_entries
                     WHERE event_type IN ({placeholders}) AND timestamp >= ?
                     ORDER BY chain_position DESC LIMIT ?"
                ),
                true,
            ),
            None => (
                format!(
                    "SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
                     FROM chain_entries
                     WHERE event_type IN ({placeholders})
                     ORDER BY chain_position DESC LIMIT ?"
                ),
                false,
            ),
        };
        let mut stmt = conn.prepare(&sql)?;
        let mut binds: Vec<Box<dyn rusqlite::ToSql>> = event_types
            .iter()
            .map(|t| Box::new(t.to_string()) as Box<dyn rusqlite::ToSql>)
            .collect();
        if has_cutoff {
            binds.push(Box::new(cutoff_rfc3339.unwrap().to_string()));
        }
        binds.push(Box::new(limit as i64));
        let refs: Vec<&dyn rusqlite::ToSql> = binds.iter().map(std::convert::AsRef::as_ref).collect();
        let rows = stmt.query_map(refs.as_slice(), row_to_entry)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r??);
        }
        Ok(out)
    }

    /// The newest row of one of `event_types` for exactly this agent, without a global activity
    /// window. Recovery decisions must not depend on how often other members have acted.
    pub fn read_latest_by_types_for_agent(
        &self,
        event_types: &[&str],
        agent: &str,
    ) -> Result<Option<ChainEntry>> {
        if event_types.is_empty() {
            return Ok(None);
        }
        let conn = self.observed(&self.conn)?;
        let placeholders = vec!["?"; event_types.len()].join(",");
        let sql = format!(
            "SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
             FROM chain_entries
             WHERE event_type IN ({placeholders}) AND json_extract(event_data, '$.agent') = ?
             ORDER BY chain_position DESC LIMIT 1"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut binds: Vec<Box<dyn rusqlite::ToSql>> = event_types
            .iter()
            .map(|t| Box::new(t.to_string()) as Box<dyn rusqlite::ToSql>)
            .collect();
        binds.push(Box::new(agent.to_string()));
        let refs: Vec<&dyn rusqlite::ToSql> = binds.iter().map(std::convert::AsRef::as_ref).collect();
        stmt.query_row(refs.as_slice(), row_to_entry).optional()?.transpose()
    }

    /// Most recent D2 live-shadow parity rows, newest first.
    ///
    /// Uses the event-type index plus JSON presence rather than a global tail
    /// window: fleet chain churn must not make quiet routing evidence disappear
    /// from the report merely because unrelated acts were busy.
    pub fn read_recent_route_shadow(&self, limit: u64) -> Result<Vec<ChainEntry>> {
        let conn = self.observed(&self.conn)?;
        // First choose exactly N parity samples. Then pull the legacy transport
        // disposition for successful samples by durable egress row id. Forward
        // events do not consume the sample limit.
        let mut stmt = conn.prepare(
            "WITH shadow AS (
                SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
                  FROM chain_entries
                 WHERE event_type IN ('member_notice_route_shadow', 'member_notice_refused')
                   AND json_type(event_data, '$.f3_shadow') IS NOT NULL
                 ORDER BY chain_position DESC
                 LIMIT ?1
             ),
             routed_rows AS (
                SELECT DISTINCT CAST(json_extract(event_data, '$.legacy_egress_row_id') AS INTEGER) AS row_id
                  FROM shadow
                 WHERE event_type = 'member_notice_route_shadow'
                   AND json_type(event_data, '$.legacy_egress_row_id') IS NOT NULL
             )
             SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
               FROM shadow
             UNION ALL
             SELECT c.chain_position, c.hash, c.prev_hash, c.event_type, c.event_data,
                    c.signer_lct, c.timestamp
               FROM chain_entries c
              WHERE c.event_type = 'egress_forwarded'
                AND CAST(json_extract(c.event_data, '$.row_id') AS INTEGER)
                    IN (SELECT row_id FROM routed_rows)
             ORDER BY chain_position DESC",
        )?;
        let rows = stmt.query_map(params![limit as i64], row_to_entry)?;
        let mut out = Vec::with_capacity((limit as usize).saturating_mul(2));
        for r in rows {
            out.push(r??);
        }
        Ok(out)
    }

    /// Most-recent "didn't succeed" entries (descending). Includes both
    /// failed outcomes (`event_type='outcome'`, success=false) and
    /// policy denials (`event_type='policy_decision'`, decision='deny').
    /// From an operator's standpoint these are the same category — the
    /// tool call didn't go through, whether because it ran and failed
    /// or because the gate blocked it.
    /// Fetch one entry by its hash (the chain's stable public identifier —
    /// receipts, claim_refs, and supersedes links all address entries this way).
    pub fn read_by_hash(&self, hash: &str) -> Result<Option<ChainEntry>> {
        let conn = self.observed(&self.conn)?;
        let mut stmt = conn.prepare(
            "SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
             FROM chain_entries WHERE hash = ?1 LIMIT 1",
        )?;
        let mut rows = stmt.query_map(params![hash], row_to_entry)?;
        match rows.next() {
            Some(r) => Ok(Some(r??)),
            None => Ok(None),
        }
    }

    /// Find the newest decision or allow at or after `since_position` for which `matches` holds.
    pub fn find_latest_policy_decision_for_member(
        &self,
        plugin_id: &str,
        since_position: u64,
        mut matches: impl FnMut(&ChainEntry) -> bool,
    ) -> Result<Option<ChainEntry>> {
        let conn = self.observed(&self.conn)?;
        let mut stmt = conn.prepare(LATEST_POLICY_DECISION_FOR_MEMBER_SQL)?;
        let rows = stmt.query_map(
            params![plugin_id, DECISION_EVENT, ALLOW_EVENT, since_position as i64],
            row_to_entry,
        )?;
        for row in rows {
            let entry = row??;
            if matches(&entry) {
                return Ok(Some(entry));
            }
        }
        Ok(None)
    }

    /// Resolve a hash PREFIX to at most `cap` entries (ascending by position so
    /// the report is stable). Exists because the only place most members ever
    /// see an entry id is prose that abbreviates it — the operating law cites
    /// "adjudication 62cfdffe", eight characters, and a member who wants to read
    /// the ruling behind the rule it is bound by has exactly that. A lookup that
    /// only accepts the full 64 makes the law's own citation undereferenceable.
    ///
    /// Returns every match up to `cap` rather than the first: a prefix collision
    /// must be REPORTED as ambiguous, never silently resolved to whichever row
    /// SQLite reached first. Same discipline as the rest of this store — say what
    /// is known, do not pick for the caller.
    ///
    /// Errors on a non-hex prefix rather than returning empty: `LIKE ?1 || '%'`
    /// treats `%` and `_` in the bound value as wildcards, so a malformed
    /// pointer would otherwise become a scan that reports a real-looking
    /// "ambiguous" or a wrong single hit. Empty would also conflate
    /// *you typed garbage* with *no such entry*, which is the distinction the
    /// caller most needs.
    /// The newest act timestamp for one member, without materializing a chain window (#488).
    /// This is the liveness projection: the actor may be flat or nested by adjudicator shape.
    pub fn latest_actor_act(&self, plugin_id: &str) -> Result<Option<String>> {
        let conn = self.observed(&self.read_conn)?;
        let mut stmt = conn.prepare(
            "SELECT timestamp FROM chain_entries
             WHERE event_type IN ('outcome', 'policy_decision', 'adjudication', 'appeal')
               AND (json_extract(event_data, '$.plugin_id') = ?1
                    OR json_extract(event_data, '$.adjudicator') = ?1
                    OR json_extract(event_data, '$.adjudicated_by.plugin_id') = ?1)
             ORDER BY chain_position DESC LIMIT 1",
        )?;
        Ok(stmt.query_row(params![plugin_id], |row| row.get(0)).optional()?)
    }

    /// How many rows of `event_types` name `plugin_id` as `$.plugin_id` at or after `since` (#1748).
    ///
    /// The retire guard's count. It replaces one global page of `ROUTINE_CHAIN_MAX` rows that was
    /// filtered afterwards: once a machine had more acts than that in the window, every id came
    /// back unmeasurable, phantoms included, and the refusal called each of them LIVE. The count
    /// is per member, and bounded like [`Self::latest_actor_act_since`]: the window's lowest
    /// position comes from `idx_chain_timestamp`, then the rowid range from there is read, with
    /// `timestamp` re-checked so the count stays exact if the clock ever stepped backwards.
    pub fn count_member_acts_since(
        &self,
        plugin_id: &str,
        since: &str,
        event_types: &[&str],
    ) -> Result<u64> {
        if event_types.is_empty() {
            return Ok(0);
        }
        let conn = self.observed(&self.read_conn)?;
        // The floor is the LOWEST POSITION of any in-window row, not the position of the
        // earliest in-window timestamp, and the count re-checks `timestamp`. That is exact
        // whatever the clock did. "Earliest timestamp" assumes timestamps rise with position:
        // after a backward step (an NTP correction, a restored VM) a row written before the step
        // sits at a lower position than the earliest timestamp, and was skipped. An uncounted
        // act is the unsafe direction for a retire guard (mcnugget-claude, #1749). MIN over the
        // index range is index-only, and the count below reads that same range of rows anyway.
        // INDEXED BY: without it the planner may walk rowids from 0 looking for the first match.
        let floor: Option<i64> = conn.query_row(
            "SELECT MIN(chain_position) FROM chain_entries INDEXED BY idx_chain_timestamp
             WHERE timestamp >= ?1",
            params![since],
            |row| row.get(0),
        )?;
        let Some(floor) = floor else {
            return Ok(0);
        };
        let placeholders = (0..event_types.len())
            .map(|i| format!("?{}", i + 4))
            .collect::<Vec<_>>()
            .join(",");
        // `+event_type` keeps the planner on the rowid range, as in `latest_actor_act_since`.
        let sql = format!(
            "SELECT COUNT(*) FROM chain_entries
             WHERE chain_position >= ?2
               AND timestamp >= ?3
               AND +event_type IN ({placeholders})
               AND json_extract(event_data, '$.plugin_id') = ?1"
        );
        let mut binds: Vec<Box<dyn rusqlite::ToSql>> =
            vec![Box::new(plugin_id.to_string()), Box::new(floor), Box::new(since.to_string())];
        for t in event_types {
            binds.push(Box::new(t.to_string()));
        }
        let refs: Vec<&dyn rusqlite::ToSql> = binds.iter().map(std::convert::AsRef::as_ref).collect();
        let mut stmt = conn.prepare(&sql)?;
        let n: i64 = stmt.query_row(refs.as_slice(), |row| row.get(0))?;
        Ok(u64::try_from(n).unwrap_or(0))
    }

    /// The newest actor act of `plugin_id` at or after `since` (an RFC 3339 timestamp in the
    /// chain's own format), or `None` if there is none in that window.
    ///
    /// BOUNDED (#1555). [`Self::latest_actor_act`] walks back from the head until it finds a
    /// match, so for a member that has not acted it decrypts and JSON-parses every actor row
    /// the chain has ever held. Escalation open/claim run it for every eligible peer under
    /// the daemon's state lock, and on cbp on 2026-11-10 that held the lock 2-3.5 minutes per
    /// escalation: every gate call on the box timed out behind it. Liveness only
    /// distinguishes the last hour, the last day, and older, so nothing before the window can
    /// change its answer. Positions grow with time, so the window's first position is one
    /// seek on `idx_chain_timestamp`, and the scan stops there.
    pub fn latest_actor_act_since(&self, plugin_id: &str, since: &str) -> Result<Option<String>> {
        let conn = self.observed(&self.read_conn)?;
        let floor: Option<i64> = conn
            .query_row(
                "SELECT chain_position FROM chain_entries WHERE timestamp >= ?1
                 ORDER BY timestamp ASC LIMIT 1",
                params![since],
                |row| row.get(0),
            )
            .optional()?;
        let Some(floor) = floor else {
            return Ok(None);
        };
        // `+event_type` keeps the planner on the rowid range: the event_type index would
        // visit every actor row in the chain again.
        let mut stmt = conn.prepare(
            "SELECT timestamp FROM chain_entries
             WHERE chain_position >= ?2
               AND +event_type IN ('outcome', 'policy_decision', 'adjudication', 'appeal')
               AND (json_extract(event_data, '$.plugin_id') = ?1
                    OR json_extract(event_data, '$.adjudicator') = ?1
                    OR json_extract(event_data, '$.adjudicated_by.plugin_id') = ?1)
             ORDER BY chain_position DESC LIMIT 1",
        )?;
        Ok(stmt.query_row(params![plugin_id, floor], |row| row.get(0)).optional()?)
    }

    /// Unruled appeals across the whole chain, newest first (#488, #610). The anti-join
    /// projects only the open queue rather than parsing every appeal and ruling.
    /// Only a later adjudication closes an appeal; an earlier ruling must not hide a new one.
    /// Both the "is it rulable" filter and the "is it ruled" join are the one deny-reference
    /// rule (`deny_ref_rulable_sql`, `deny_refs_agree_sql`), so the queue cannot list what
    /// arbitration cannot find, nor close what the Rust readers still call open (#610 review).
    pub fn open_appeal_rows(&self) -> Result<Vec<ChainEntry>> {
        let conn = self.observed(&self.read_conn)?;
        let a_ref = "json_extract(a.event_data, '$.deny_hash')";
        let j_ref = "json_extract(j.event_data, '$.about_deny_hash')";
        let sql = format!(
            "SELECT a.chain_position, a.hash, a.prev_hash, a.event_type,
                    a.event_data, a.signer_lct, a.timestamp
             FROM chain_entries a
             WHERE a.event_type = 'appeal'
               AND {rulable}
               AND NOT EXISTS (
                   SELECT 1 FROM chain_entries j
                   WHERE j.event_type = 'adjudication'
                     AND j.chain_position > a.chain_position
                     AND {agree}
               )
             ORDER BY a.chain_position DESC",
            rulable = deny_ref_rulable_sql(a_ref),
            agree = deny_refs_agree_sql(j_ref, a_ref),
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], |row| {
            row_to_entry(row)
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// One backward page of member-readable history (#497). All filters apply in SQL,
    /// before the cap, so `hasMore` describes the filtered set rather than the raw tail.
    pub fn scan_history_before(
        &self,
        before_position: Option<u64>,
        event_types: Option<&[&str]>,
        tool_name: Option<&str>,
        plugin_id: Option<&str>,
        limit: u64,
    ) -> Result<HistoryPage> {
        if matches!(event_types, Some(types) if types.is_empty()) {
            return Ok(HistoryPage { entries: Vec::new(), before_position: None, scanned: 0 });
        }
        let limit = limit.clamp(1, 500);
        let conn = self.observed(&self.read_conn)?;
        let mut where_parts = vec!["chain_position < ?".to_string()];
        if let Some(types) = event_types {
            where_parts.push(format!("event_type IN ({})", vec!["?"; types.len()].join(",")));
        }
        if tool_name.is_some() {
            where_parts.push("json_extract(event_data, '$.tool_name') = ?".to_string());
        }
        if plugin_id.is_some() {
            where_parts.push(
                "COALESCE(json_extract(event_data, '$.plugin_id'),
                          json_extract(event_data, '$.from_plugin_id'),
                          json_extract(event_data, '$.requested_by.plugin_id')) = ?".to_string(),
            );
        }
        let from_sql = if event_types.is_some() {
            "chain_entries INDEXED BY idx_chain_event_type"
        } else {
            "chain_entries"
        };
        let sql = format!(
            "SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
             FROM {from_sql} WHERE {}
             ORDER BY chain_position DESC LIMIT ?",
            where_parts.join(" AND ")
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut binds: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        let before = before_position.unwrap_or(u64::MAX);
        binds.push(Box::new(i64::try_from(before).unwrap_or(i64::MAX)));
        if let Some(types) = event_types {
            for event_type in types {
                binds.push(Box::new(event_type.to_string()));
            }
        }
        if let Some(tool) = tool_name {
            binds.push(Box::new(tool.to_string()));
        }
        if let Some(member) = plugin_id {
            binds.push(Box::new(member.to_string()));
        }
        binds.push(Box::new((limit + 1) as i64));
        let refs: Vec<&dyn rusqlite::ToSql> = binds.iter().map(std::convert::AsRef::as_ref).collect();
        let mut rows = stmt.query_map(refs.as_slice(), row_to_entry)?;
        let mut entries = Vec::new();
        let mut oldest_scanned = None;
        let mut scanned = 0u64;
        let mut continuation = None;
        while let Some(row) = rows.next() {
            if scanned == limit {
                continuation = oldest_scanned;
                break;
            }
            let entry = row??;
            scanned += 1;
            oldest_scanned = Some(entry.chain_position);
            entries.push(entry);
        }
        Ok(HistoryPage { entries, before_position: continuation, scanned })
    }

    /// Every `appeal` and `adjudication` row about one deny, with no recency window (#164).
    ///
    /// `ptr` is a deny hash or an appeal entry hash, whole or as a prefix of at least 8 hex
    /// characters (the convention `resolve_appeal_pointer` already accepts). The query goes
    /// through `idx_chain_event_type`, so it touches only the appeal-typed rows and parses
    /// only those — not the 20,000-entry window `APPEAL_CHAIN_WINDOW` used to materialise.
    ///
    /// Why the window had to go for READS. Measured 2026-09-17: cbp-being's nine appeals
    /// were ruled at 04:38Z on 09-16, and by the next evening ~40,000 entries had been
    /// appended after them. `hestia://appeal/<hash>` then answered `appeal_pointer_not_found`
    /// for appeals that WERE ruled, so the appellant's only reader reported its rulings as
    /// nonexistent. A ruling does not stop being true because the fleet was busy (#610).
    /// Since #610 the filing, discovery and ruling paths are windowless too. Rows come back
    /// in ascending `chain_position` (pinned by `appeal_row_reads_are_chain_ordered`), but
    /// the ruling path picks its appeal by position explicitly rather than by this order.
    ///
    /// A recorded `deny_hash` / `about_deny_hash` matches by the one deny-reference rule
    /// (`deny_refs_agree_sql`) in BOTH directions, so a full hash finds a legacy prefix of at
    /// least `MIN_LEGACY_DENY_PREFIX` recorded in any case. It used to be a one-way `LIKE` on
    /// the pointer, which a caller could only feed the first eight characters, and a shorter
    /// legacy prefix was then queued but unfindable (NOVA, #610 review).
    pub fn appeal_rows_for_pointer(&self, ptr: &str) -> Result<Vec<ChainEntry>> {
        let ptr = validate_hash_pointer(ptr)?;
        // Hex only (validated), so `%` cannot occur in `ptr` and needs no escaping.
        let pattern = if ptr.len() >= 8 { format!("{ptr}%") } else { ptr.clone() };
        let conn = self.observed(&self.conn)?;
        let sql = format!(
            "SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
             FROM chain_entries
             WHERE event_type IN ('appeal', 'adjudication')
               AND ({deny} OR {about}
                    OR (event_type = 'appeal' AND hash LIKE ?2))
             ORDER BY chain_position ASC",
            deny = deny_refs_agree_sql("json_extract(event_data, '$.deny_hash')", "?1"),
            about = deny_refs_agree_sql("json_extract(event_data, '$.about_deny_hash')", "?1"),
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![ptr, pattern], row_to_entry)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r??);
        }
        Ok(out)
    }

    pub const ESCALATION_HISTORY_MAX_ROWS: i64 = 256;

    /// The open and terminal rows about ONE gate escalation, plus only its newest spend,
    /// oldest first (#1014, #1725). The exact id index keeps lookup proportional to this
    /// escalation's history rather than the whole chain. More than 256 matching rows is an
    /// error, never a partial answer that could omit the open or newest ruling. Spend-heavy
    /// approvals do not overflow the bound: recovery needs only the latest claim.
    pub fn escalation_rows(&self, escalation_id: &str) -> Result<Vec<ChainEntry>> {
        let conn = self.observed(&self.read_conn)?;
        let mut stmt = conn.prepare(
            "SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
             FROM (
                 SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
                 FROM chain_entries INDEXED BY idx_chain_escalation_id
                 WHERE event_type IN ('gate_escalation_opened', 'gate_escalation_decided',
                                      'gate_escalation_withdrawn', 'gate_escalation_expired')
                   AND json_extract(event_data, '$.escalation_id') = ?1
                 UNION ALL
                 SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
                 FROM (
                     SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
                     FROM chain_entries INDEXED BY idx_chain_escalation_id
                     WHERE event_type = 'gate_escalation_claimed'
                       AND json_extract(event_data, '$.escalation_id') = ?1
                     ORDER BY chain_position DESC LIMIT 1
                 )
             )
             ORDER BY chain_position ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(
            params![escalation_id, Self::ESCALATION_HISTORY_MAX_ROWS + 1],
            row_to_entry,
        )?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r??);
        }
        if out.len() as i64 > Self::ESCALATION_HISTORY_MAX_ROWS {
            anyhow::bail!(
                "escalation '{}' exceeds {} history rows; refusing a partial or unbounded recovery",
                escalation_id,
                Self::ESCALATION_HISTORY_MAX_ROWS
            );
        }
        Ok(out)
    }

    /// One member's appeals and the rulings on them, oldest first, with no recency window
    /// (#164): `appeal` rows whose `plugin_id` is the member and `adjudication` rows whose
    /// `subject_plugin_id` is. Index-restricted to the two event types, like
    /// `appeal_rows_for_pointer`. `cap` bounds the rows returned (newest kept) so a member with
    /// a long appeal history cannot drag it all into memory in one read.
    pub fn appeal_rows_for_member(&self, plugin_id: &str, cap: u64) -> Result<Vec<ChainEntry>> {
        let conn = self.observed(&self.conn)?;
        let mut stmt = conn.prepare(
            "SELECT * FROM (
                SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
                FROM chain_entries
                WHERE (event_type = 'appeal' AND json_extract(event_data, '$.plugin_id') = ?1)
                   OR (event_type = 'adjudication' AND json_extract(event_data, '$.subject_plugin_id') = ?1)
                ORDER BY chain_position DESC
                LIMIT ?2
             ) ORDER BY chain_position ASC",
        )?;
        let rows = stmt.query_map(params![plugin_id, cap as i64], row_to_entry)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r??);
        }
        Ok(out)
    }

    pub fn read_by_hash_prefix(&self, prefix: &str, cap: u64) -> Result<Vec<ChainEntry>> {
        validate_hash_pointer(prefix)?;
        let conn = self.observed(&self.conn)?;
        let mut stmt = conn.prepare(
            "SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
             FROM chain_entries WHERE hash LIKE ?1 || '%'
             ORDER BY chain_position ASC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![prefix, cap as i64], row_to_entry)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r??);
        }
        Ok(out)
    }

    /// How many entries a prefix ACTUALLY matches, uncapped.
    ///
    /// `read_by_hash_prefix` is capped so an over-short prefix cannot drag the
    /// chain into memory — but the cap then lands in the ambiguity report, where
    /// `matches.len()` is a count of what we chose to fetch, not a count of what
    /// matched. A member told "matches 8 entries" over a true 40 lengthens the
    /// prefix by one character, gets told 8 again, and has no way to see it is
    /// converging; the number is doing the opposite of what an ambiguity report
    /// is for. Kimi's review of #60 (mesh notice 181) named this; it is the same
    /// class as the bug the resolver exists to fix — a saturated count and a real
    /// count render identically — one level in from the pointer itself.
    ///
    /// Separate query rather than fetching `cap + 1`: a boolean "there are more"
    /// still cannot tell 9 from 900, and COUNT over the `hash` index never
    /// materializes a row.
    pub fn count_by_hash_prefix(&self, prefix: &str) -> Result<u64> {
        validate_hash_pointer(prefix)?;
        let conn = self.observed(&self.conn)?;
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM chain_entries WHERE hash LIKE ?1 || '%'",
            params![prefix],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as u64)
    }

    /// Every escalation row for one (member, marker), oldest first, with NO recency window.
    ///
    /// The prior-decisions half of `PRD_ADJUDICATOR_LADDER` §3.3 — "escalations on the same
    /// marker, with their outcomes", listed there as *"the thing a human cannot hold in their
    /// head"*. It is also the thing a WINDOW cannot hold: a marker's history is exactly what
    /// scrolls out of a tail first, and #610 is what that costs (a member told "no entry in
    /// the last 20000" concluded, in writing, that its own filings had never happened).
    ///
    /// Restricted to the escalation event types so the `idx_chain_event_type` index does the
    /// work and only those rows are parsed. `cap` keeps the NEWEST rows for a marker with a
    /// long history, then returns them oldest-first, because a decider reads a history
    /// forwards but cares most about its recent end.
    pub fn escalation_rows_for_marker(
        &self,
        plugin_id: &str,
        marker: &str,
        cap: u64,
    ) -> Result<Vec<ChainEntry>> {
        let conn = self.observed(&self.conn)?;
        let mut stmt = conn.prepare(
            "SELECT * FROM (
               SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
               FROM chain_entries
               WHERE event_type IN ('gate_escalation_opened', 'gate_escalation_decided',
                                    'gate_escalation_claimed', 'gate_escalation_withdrawn')
                 AND json_extract(event_data, '$.plugin_id') = ?1
                 AND json_extract(event_data, '$.marker') = ?2
               ORDER BY chain_position DESC
               LIMIT ?3
             ) ORDER BY chain_position ASC",
        )?;
        let rows = stmt.query_map(params![plugin_id, marker, cap as i64], row_to_entry)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r??);
        }
        Ok(out)
    }

    /// One member's refusals, newest first — §3.3's "the member's history … including prior
    /// denies and their rules".
    ///
    /// `policy_decision` rows only. A deny is the record of a refusal that ALREADY happened,
    /// so this is history, never a prediction: the bundle presents it as what the member has
    /// been refused for, and leaves the inference to whoever is deciding.
    pub fn denies_for_member(&self, plugin_id: &str, cap: u64) -> Result<Vec<ChainEntry>> {
        let conn = self.observed(&self.conn)?;
        let mut stmt = conn.prepare(
            "SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
             FROM chain_entries
             WHERE event_type = 'policy_decision'
               AND json_extract(event_data, '$.decision') = 'deny'
               AND json_extract(event_data, '$.plugin_id') = ?1
             ORDER BY chain_position DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![plugin_id, cap as i64], row_to_entry)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r??);
        }
        Ok(out)
    }

    pub fn read_failures(&self, limit: u64) -> Result<Vec<ChainEntry>> {
        let conn = self.observed(&self.conn)?;
        let mut stmt = conn.prepare(
            "SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
             FROM chain_entries
             WHERE (event_type = 'outcome' AND json_extract(event_data, '$.success') = 0)
                OR (event_type = 'policy_decision' AND json_extract(event_data, '$.decision') = 'deny')
             ORDER BY chain_position DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], row_to_entry)?;
        let mut out = Vec::with_capacity(limit as usize);
        for r in rows {
            out.push(r??);
        }
        Ok(out)
    }

    /// Entries since (exclusive of) `chain_position`, ascending.
    pub fn read_since(&self, chain_position: u64, limit: u64) -> Result<Vec<ChainEntry>> {
        let conn = self.observed(&self.conn)?;
        let mut stmt = conn.prepare(
            "SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
             FROM chain_entries
             WHERE chain_position > ?1
             ORDER BY chain_position ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![chain_position as i64, limit as i64], row_to_entry)?;
        let mut out = Vec::with_capacity(limit as usize);
        for r in rows {
            out.push(r??);
        }
        Ok(out)
    }

    /// Verify hash linkage walks correctly from genesis to tail.
    /// Returns the chain length on success, or an error describing the break.
    pub fn verify_integrity(&self) -> Result<u64> {
        let conn = self.observed(&self.conn)?;
        let mut stmt = conn.prepare(
            "SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp
             FROM chain_entries ORDER BY chain_position ASC",
        )?;
        let rows = stmt.query_map([], row_to_entry)?;
        let mut prev = GENESIS_PREV_HASH.to_string();
        let mut count: u64 = 0;
        for r in rows {
            let entry = r??;
            anyhow::ensure!(
                entry.prev_hash == prev,
                "chain integrity broken at position {}: prev_hash mismatch",
                entry.chain_position
            );
            let recomputed = compute_hash(
                &entry.prev_hash,
                &entry.timestamp,
                &entry.event_type,
                &serde_json::to_string(&entry.event_data)?,
            );
            anyhow::ensure!(
                recomputed == entry.hash,
                "chain integrity broken at position {}: hash mismatch",
                entry.chain_position
            );
            prev = entry.hash;
            count += 1;
        }
        Ok(count)
    }

    /// Export one inclusive range and its signature evidence from a single read snapshot.
    /// `from == 0` anchors at the genesis sentinel; any other range anchors at the preceding
    /// row's hash, so an offline reader can check the first link too.
    pub fn export_segment(&self, from: u64, to: u64, society_lct: &str) -> Result<ChainSegment> {
        anyhow::ensure!(from <= to, "segment start {from} is after end {to}");
        anyhow::ensure!(!society_lct.trim().is_empty(), "segment society LCT is empty");
        let conn = self.observed(&self.read_conn)?;
        let previous_hash = if from == 0 {
            GENESIS_PREV_HASH.to_string()
        } else {
            conn.query_row(
                "SELECT hash FROM chain_entries WHERE chain_position = ?1",
                params![(from - 1) as i64],
                |row| row.get(0),
            )
            .optional()?
            .with_context(|| format!("segment anchor at position {} is absent", from - 1))?
        };
        let signed_from_position = signing_boundary(&conn)?;
        let mut stmt = conn.prepare(
            "SELECT e.chain_position, e.hash, e.prev_hash, e.event_type, e.event_data,
                    e.signer_lct, e.timestamp,
                    s.chain_position, s.row_hash, s.signature_version, s.chain_id, s.witness_lct,
                    s.witness_public_key, s.policy_generation, s.signature
               FROM chain_entries e
               LEFT JOIN chain_signatures s ON s.chain_position = e.chain_position
              WHERE e.chain_position BETWEEN ?1 AND ?2
              ORDER BY e.chain_position ASC",
        )?;
        let mut rows = stmt.query(params![from as i64, to as i64])?;
        let mut entries = Vec::new();
        let mut signatures = Vec::new();
        while let Some(row) = rows.next()? {
            let chain_position = row.get::<_, i64>(0)? as u64;
            let event_data_json: String = row.get(4)?;
            let event_data = serde_json::from_str(&event_data_json)
                .with_context(|| format!("position {chain_position}: malformed stored event JSON"))?;
            entries.push(ChainSegmentEntry {
                hash: row.get(1)?,
                prev_hash: row.get(2)?,
                event_type: row.get(3)?,
                event_data,
                event_data_json,
                signer_lct: row.get(5)?,
                timestamp: row.get(6)?,
                chain_position,
            });
            if row.get::<_, Option<i64>>(7)?.is_some() {
                signatures.push(ChainSignatureRecord {
                    chain_position,
                    row_hash: row.get(8)?,
                    signature_version: row.get::<_, i64>(9)?.try_into().unwrap_or(u32::MAX),
                    chain_id: row.get(10)?,
                    witness_lct: row.get(11)?,
                    witness_public_key: row.get(12)?,
                    policy_generation: row.get(13)?,
                    signature: row.get(14)?,
                });
            }
        }
        let expected = to - from + 1;
        anyhow::ensure!(
            entries.len() as u64 == expected,
            "segment range {from}..={to} is not fully present (expected {expected} rows, got {})",
            entries.len()
        );
        let chain_id = self.chain_id().context("cannot identify a segment without a genesis row")?;
        Ok(ChainSegment {
            format: CHAIN_SEGMENT_FORMAT.to_string(),
            chain_id,
            society_lct: society_lct.to_string(),
            previous_hash: Some(previous_hash),
            signed_from_position,
            entries,
            signatures,
        })
    }

    /// Both predicates — link integrity and signature authenticity (#339) — over one read
    /// snapshot, streamed (no `event_data` is parsed). Unlike [`Self::verify_integrity`] it does
    /// not stop at the first problem: a link break is recorded and the signature walk
    /// continues, so a report says everything wrong with the chain, not only the first thing.
    ///
    /// Downgrade rule: once a row carrying a signature has been seen — or from the position
    /// `chain_meta` records signing began, whichever is earlier — every later row must carry a
    /// valid signature. Stripping signatures from the TAIL together with the meta record is
    /// not detectable from inside the chain; that needs an external checkpoint of a signed
    /// head (#328).
    pub fn verify_chain(&self) -> Result<ChainVerification> {
        let conn = self.observed(&self.read_conn)?;
        let recorded_chain_id = meta_string(&conn, META_CHAIN_ID)?;
        let recorded_signed_from = meta_u64(&conn, META_SIGNED_FROM)?;
        let orphan_signatures: i64 = conn.query_row(
            "SELECT COUNT(*) FROM chain_signatures s
              WHERE NOT EXISTS (SELECT 1 FROM chain_entries e
                                 WHERE e.chain_position = s.chain_position)",
            [],
            |r| r.get(0),
        )?;
        let mut stmt = conn.prepare(
            "SELECT e.chain_position, e.hash, e.prev_hash, e.event_type, e.event_data,
                    e.signer_lct, e.timestamp,
                    s.chain_position, s.row_hash, s.signature_version, s.chain_id, s.witness_lct,
                    s.witness_public_key, s.policy_generation, s.signature
               FROM chain_entries e
               LEFT JOIN chain_signatures s ON s.chain_position = e.chain_position
              ORDER BY e.chain_position ASC",
        )?;
        let mut rows = stmt.query([])?;
        let mut v = ChainVerification {
            length: 0,
            chain_id: None,
            recorded_chain_id,
            link_break: None,
            legacy_unsigned: 0,
            signed_valid: 0,
            signature_failures: 0,
            failures: Vec::new(),
            first_signed_position: None,
            recorded_signed_from,
            orphan_signatures: orphan_signatures.max(0) as u64,
            meta_mismatch: None,
            witnesses: BTreeMap::new(),
        };
        let fail = |v: &mut ChainVerification, pos: u64, state: SignatureState, reason: String| {
            v.signature_failures += 1;
            if v.failures.len() < MAX_LISTED_FAILURES {
                v.failures.push(SignatureFailure { chain_position: pos, state, reason });
            }
        };
        let mut prev = GENESIS_PREV_HASH.to_string();
        let mut seen_signed = false;
        while let Some(row) = rows.next()? {
            let pos = row.get::<_, i64>(0)? as u64;
            let hash: String = row.get(1)?;
            let prev_hash: String = row.get(2)?;
            let event_type: String = row.get(3)?;
            let event_data: String = row.get(4)?;
            let signer_lct: String = row.get(5)?;
            let timestamp: String = row.get(6)?;
            if v.chain_id.is_none() {
                v.chain_id = Some(chain_id_for_genesis(&hash));
            }
            v.length += 1;

            // Predicate 1: link integrity (the legacy formula, unchanged).
            if v.link_break.is_none() {
                if prev_hash != prev {
                    v.link_break = Some(format!("position {pos}: prev_hash mismatch"));
                } else {
                    match DateTime::parse_from_rfc3339(&timestamp) {
                        Ok(ts) => {
                            let recomputed = compute_hash(
                                &prev_hash,
                                &ts.with_timezone(&Utc),
                                &event_type,
                                &event_data,
                            );
                            if recomputed != hash {
                                v.link_break = Some(format!("position {pos}: hash mismatch"));
                            }
                        }
                        Err(e) => {
                            v.link_break = Some(format!("position {pos}: bad timestamp: {e}"));
                        }
                    }
                }
            }
            prev = hash.clone();

            // Predicate 2: signature authenticity.
            let sig_pos: Option<i64> = row.get(7)?;
            if sig_pos.is_some() {
                let rec = ChainSignatureRecord {
                    chain_position: pos,
                    row_hash: row.get(8)?,
                    signature_version: row.get::<_, i64>(9)?.try_into().unwrap_or(u32::MAX),
                    chain_id: row.get(10)?,
                    witness_lct: row.get(11)?,
                    witness_public_key: row.get(12)?,
                    policy_generation: row.get(13)?,
                    signature: row.get(14)?,
                };
                seen_signed = true;
                v.first_signed_position.get_or_insert(pos);
                let chain_id = v.chain_id.clone().unwrap_or_default();
                match verify_row_signature(&chain_id, pos, &hash, &signer_lct, &rec) {
                    Ok(()) => {
                        v.signed_valid += 1;
                        let w = v
                            .witnesses
                            .entry(rec.witness_public_key.clone())
                            .or_insert_with(|| WitnessKeyUse {
                                witness_lct: rec.witness_lct.clone(),
                                rows: 0,
                                first_position: pos,
                                last_position: pos,
                            });
                        w.rows += 1;
                        w.last_position = pos;
                    }
                    Err(reason) => fail(&mut v, pos, SignatureState::Invalid, reason),
                }
            } else if seen_signed || recorded_signed_from.is_some_and(|from| pos >= from) {
                fail(
                    &mut v,
                    pos,
                    SignatureState::MissingAfterSigned,
                    "unsigned row at or after the point this chain became signed (downgrade)"
                        .into(),
                );
            } else {
                v.legacy_unsigned += 1;
            }
        }
        if let (Some(derived), Some(recorded)) = (&v.chain_id, &v.recorded_chain_id) {
            if derived != recorded {
                v.meta_mismatch = Some(format!(
                    "chain_meta records chain id {recorded}, genesis derives {derived}"
                ));
            }
        }
        if v.meta_mismatch.is_none() {
            match (v.first_signed_position, v.recorded_signed_from) {
                (Some(first), Some(recorded)) if first != recorded => {
                    v.meta_mismatch = Some(format!(
                        "chain_meta records signing from position {recorded}, first signature is at {first}"
                    ));
                }
                // The record is written in the same transaction as the first signature, so
                // signatures without it mean the record was removed.
                (Some(first), None) => {
                    v.meta_mismatch = Some(format!(
                        "chain_meta has no signed_from_position, but signatures begin at {first}"
                    ));
                }
                _ => {}
            }
        }
        Ok(v)
    }
}

fn meta_string(conn: &Connection, key: &str) -> Result<Option<String>> {
    conn.query_row("SELECT value FROM chain_meta WHERE key = ?1", params![key], |r| r.get(0))
        .optional()
        .map_err(Into::into)
}

fn meta_u64(conn: &Connection, key: &str) -> Result<Option<u64>> {
    match meta_string(conn, key)? {
        None => Ok(None),
        Some(v) => v
            .parse::<u64>()
            .map(Some)
            .with_context(|| format!("chain_meta {key} is not a u64: {v:?}")),
    }
}

/// The position from which this chain must be signed, derived from BOTH persisted sources of
/// evidence: the `signed_from_position` record and the signature rows themselves (Codex review
/// of #1322). Either one alone is enough to make signing mandatory, so losing the metadata row
/// while signatures survive (or the reverse) cannot reopen unsigned appends. The earlier of the
/// two wins, because that is the conservative answer when they disagree. A malformed record is
/// an error, never "unsigned".
fn record_signer_aliases(conn: &Connection, signer: &ChainWitnessSigner) -> Result<()> {
    for alias in signer.signer_aliases() {
        conn.execute(
            "INSERT OR REPLACE INTO chain_meta (key, value) VALUES (?1, ?2)",
            params![format!("{META_SIGNER_ALIAS_PREFIX}{alias}"), signer.witness_lct()],
        )?;
    }
    Ok(())
}

fn signing_boundary(conn: &Connection) -> Result<Option<u64>> {
    let recorded = meta_u64(conn, META_SIGNED_FROM)?;
    let first_signature: Option<i64> =
        conn.query_row("SELECT MIN(chain_position) FROM chain_signatures", [], |r| r.get(0))?;
    let first_signature = first_signature
        .map(|p| u64::try_from(p).context("chain_signatures holds a negative position"))
        .transpose()?;
    Ok(match (recorded, first_signature) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    })
}

fn row_to_signature(row: &rusqlite::Row) -> rusqlite::Result<ChainSignatureRecord> {
    Ok(ChainSignatureRecord {
        chain_position: row.get::<_, i64>(0)? as u64,
        row_hash: row.get(1)?,
        signature_version: row.get::<_, i64>(2)?.try_into().unwrap_or(u32::MAX),
        chain_id: row.get(3)?,
        witness_lct: row.get(4)?,
        witness_public_key: row.get(5)?,
        policy_generation: row.get(6)?,
        signature: row.get(7)?,
    })
}

fn row_to_entry(row: &rusqlite::Row) -> rusqlite::Result<Result<ChainEntry>> {
    let chain_position: i64 = row.get(0)?;
    let hash: String = row.get(1)?;
    let prev_hash: String = row.get(2)?;
    let event_type: String = row.get(3)?;
    let event_data: String = row.get(4)?;
    let signer_lct: String = row.get(5)?;
    let timestamp: String = row.get(6)?;
    Ok((|| -> Result<ChainEntry> {
        let ts = DateTime::parse_from_rfc3339(&timestamp)?.with_timezone(&Utc);
        let data: serde_json::Value = serde_json::from_str(&event_data)?;
        Ok(ChainEntry {
            hash,
            prev_hash,
            timestamp: ts,
            event_type,
            event_data: data,
            signer_lct,
            chain_position: chain_position as u64,
        })
    })())
}

/// The single gate every hash-pointer lookup passes, full-length or abbreviated.
///
/// It exists because the two paths disagreed. `read_by_hash_prefix` checked hex;
/// `read_by_hash` is an equality match and checked nothing, so a 64-character
/// pointer that was not a hash at all — `"z" * 64`, a base64 blob, a truncated
/// UUID — matched no row and came back **not found**. That reads as *this entry
/// is not on the chain*, and a member holding a garbled pointer would go looking
/// for a ruling that was in fact sitting right there under the real hash. It is
/// the resolver's own defect class turned inward: a malformed input and a real
/// absence rendering identically. Kimi's review of #60 (mesh notice 181) found
/// it by feeding the resolver a 64-char non-hex string.
///
/// Case is normalized here for the same reason and not one level up: SQLite's
/// `LIKE` is ASCII-case-insensitive by default while `=` is not, so before this
/// an UPPERCASE 8-char prefix resolved and the UPPERCASE full hash of the very
/// same entry reported not-found. Hashes are written lowercase (`compute_hash`),
/// so lowercasing an all-hex pointer is lossless.
pub(crate) fn validate_hash_pointer(pointer: &str) -> Result<String> {
    if pointer.is_empty() || !pointer.bytes().all(|b| b.is_ascii_hexdigit()) {
        anyhow::bail!("chain hash pointer must be non-empty ASCII hex: {pointer:?}");
    }
    if pointer.len() > 64 {
        anyhow::bail!(
            "chain hash pointer is {} chars; a chain hash is 64 (sha256): {pointer:?}",
            pointer.len()
        );
    }
    Ok(pointer.to_ascii_lowercase())
}

/// Shortest recorded deny reference honoured as a PREFIX of another (#610 review).
///
/// Before canonical filing, `hestia_appeal` and `hestia_arbitrate_appeal` recorded the raw
/// pointer they were given, at any length `chain_by_pointer` resolved uniquely and in either
/// case. NOVA's 2026-11-25 SQLite probe showed four readers applying four rules to those rows.
/// Eight hex characters is the same floor `appeal_rows_for_pointer` and the appeal resolver
/// already apply to a typed prefix: below it a prefix stops identifying one entry with any
/// confidence on a chain of this size (a 6-character prefix has 16.7M values; a chain of ~1M
/// entries gives a ~6% chance per prefix of a second match). A legacy reference shorter than
/// this is NOT honoured: it is not queued, not rulable, credits nothing, and does not block a
/// canonical re-file, which is the migration path for such an appeal.
pub const MIN_LEGACY_DENY_PREFIX: usize = 8;

fn is_deny_ref_hex(r: &str) -> bool {
    r.len() <= 64 && r.bytes().all(|b| b.is_ascii_hexdigit())
}

/// THE ONE deny-reference rule, shared by filing, arbitration, the open queue (as SQL, see
/// [`deny_refs_agree_sql`]), the appeal readers, `derivation.rs` and `appeal_floor`.
///
/// Two recorded references (`appeal.deny_hash`, `adjudication.about_deny_hash`, or a resolved
/// full hash) agree when they are byte-equal and non-empty (the canonical path), or when both
/// are ASCII hex of at most 64 characters, the shorter is at least
/// [`MIN_LEGACY_DENY_PREFIX`] long, and it is a prefix of the longer ignoring ASCII case.
/// Case is ignored because hex is case-free and `validate_hash_pointer` lowercases every
/// pointer, while legacy rows kept whatever case the caller typed.
pub fn deny_refs_agree(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    let n = a.len().min(b.len());
    n >= MIN_LEGACY_DENY_PREFIX
        && is_deny_ref_hex(a)
        && is_deny_ref_hex(b)
        && a[..n].eq_ignore_ascii_case(&b[..n])
}

/// Can an appeal recording `r` be reached by the ruling path? Arbitration resolves its pointer
/// to a full 64-hex deny hash and then matches appeals with [`deny_refs_agree`], so only a hex
/// reference of [`MIN_LEGACY_DENY_PREFIX`]..=64 characters can ever be ruled. The open queue
/// lists exactly these, so "listed" and "rulable" stay one predicate.
pub fn deny_ref_rulable(r: &str) -> bool {
    r.len() >= MIN_LEGACY_DENY_PREFIX && is_deny_ref_hex(r)
}

/// [`deny_refs_agree`] as a SQLite boolean over two SQL expressions. Pinned to the Rust form
/// by `deny_ref_rule_is_one_rule_in_rust_and_sql`.
pub fn deny_refs_agree_sql(a: &str, b: &str) -> String {
    let m = MIN_LEGACY_DENY_PREFIX;
    format!(
        "(typeof({a}) = 'text' AND typeof({b}) = 'text' AND {a} <> '' AND {b} <> '' AND (
            {a} = {b}
            OR (min(length({a}), length({b})) >= {m}
                AND length({a}) <= 64 AND length({b}) <= 64
                AND {a} NOT GLOB '*[^0-9A-Fa-f]*' AND {b} NOT GLOB '*[^0-9A-Fa-f]*'
                AND lower(substr({a}, 1, min(length({a}), length({b}))))
                    = lower(substr({b}, 1, min(length({a}), length({b})))))))"
    )
}

/// [`deny_ref_rulable`] as a SQLite boolean.
pub fn deny_ref_rulable_sql(r: &str) -> String {
    let m = MIN_LEGACY_DENY_PREFIX;
    format!(
        "(typeof({r}) = 'text' AND length({r}) BETWEEN {m} AND 64 \
         AND {r} NOT GLOB '*[^0-9A-Fa-f]*')"
    )
}

fn compute_hash(
    prev_hash: &str,
    timestamp: &DateTime<Utc>,
    event_type: &str,
    event_data_json: &str,
) -> String {
    compute_hash_stored(prev_hash, &timestamp.to_rfc3339(), event_type, event_data_json)
}

fn compute_hash_stored(
    prev_hash: &str,
    timestamp: &str,
    event_type: &str,
    event_data_json: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prev_hash.as_bytes());
    hasher.update(timestamp.as_bytes());
    hasher.update(event_type.as_bytes());
    hasher.update(event_data_json.as_bytes());
    let digest = hasher.finalize();
    digest.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Verify a portable segment without opening a vault, database or daemon. Absent anchors,
/// signatures or keys are UNVERIFIABLE; altered rows, ordering and invalid signatures are TAMPERED.
pub fn verify_chain_segment(segment: &ChainSegment) -> ChainSegmentVerification {
    verify_chain_segment_with_anchor(segment, None)
}

pub fn verify_chain_segment_with_anchor<'a>(
    segment: &ChainSegment,
    anchor: impl Into<Option<&'a ChainSegmentTrustAnchor>>,
) -> ChainSegmentVerification {
    let anchor = anchor.into();
    let mut out = ChainSegmentVerification {
        status: ChainSegmentStatus::Valid,
        provenance: ChainSegmentProvenance::Unanchored,
        complete: false,
        checked_entries: 0,
        signed_valid: 0,
        legacy_unsigned: 0,
        link_intact: true,
        tampered: Vec::new(),
        unverifiable: Vec::new(),
        witnesses: BTreeMap::new(),
        limitations: vec![
            "complete capture and non-bypass of the gate are not established".into(),
            "truthful event semantics and key custody are not established (A1)".into(),
            "the society LCT is context; it does not prove this witness was authorised".into(),
        ],
    };
    if let Some(anchor) = anchor {
        out.provenance = ChainSegmentProvenance::Anchored;
        if anchor.chain_id.as_deref() != Some(segment.chain_id.as_str()) {
            out.unverifiable.push("external chain-id anchor does not match the segment".into());
        }
        if segment.entries.first().is_some_and(|e| e.chain_position != 0)
            && anchor.previous_hash != segment.previous_hash
        {
            out.unverifiable.push(
                "a non-genesis segment needs an external pre-segment hash anchor".into(),
            );
        }
        if anchor.end_hash.as_deref() != segment.entries.last().map(|e| e.hash.as_str()) {
            out.unverifiable.push("external terminal hash does not match the segment".into());
        }
        if anchor.trusted_witness_keys.is_empty() {
            out.unverifiable.push("external anchor names no trusted witness keys".into());
        }
    }
    if segment.format != CHAIN_SEGMENT_FORMAT {
        out.unverifiable.push(format!("unsupported segment format {:?}", segment.format));
    }
    if segment.chain_id.is_empty() {
        out.unverifiable.push("segment chain_id is absent".into());
    }
    if segment.society_lct.trim().is_empty() {
        out.unverifiable.push("segment society_lct is absent".into());
    }
    if segment.entries.is_empty() {
        out.unverifiable.push("segment contains no entries".into());
    }
    if !segment.entries.iter().any(|e| e.chain_position == 0) {
        out.limitations.push(
            "a non-genesis segment cannot recompute its chain id or prove pre-segment history".into(),
        );
    }

    let mut signatures: BTreeMap<u64, Vec<&ChainSignatureRecord>> = BTreeMap::new();
    for rec in &segment.signatures {
        let pos = rec.chain_position;
        let records = signatures.entry(pos).or_default();
        if !records.is_empty() {
            out.tampered.push(format!("position {pos}: duplicate signature records"));
        }
        records.push(rec);
        if rec.witness_public_key.trim().is_empty() {
            out.unverifiable.push(format!("position {pos}: signing key is absent"));
        }
    }

    let mut expected_position = segment.entries.first().map(|e| e.chain_position);
    let mut previous_hash = segment.previous_hash.clone();
    let mut seen_signed = false;
    for entry in &segment.entries {
        let pos = entry.chain_position;
        out.checked_entries += 1;
        if expected_position != Some(pos) {
            out.tampered.push(format!(
                "position {pos}: ordering mismatch (expected {})",
                expected_position.map(|p| p.to_string()).unwrap_or_else(|| "none".into())
            ));
        }
        expected_position = Some(pos.saturating_add(1));
        match previous_hash.as_deref() {
            Some(expected) if entry.prev_hash != expected => {
                out.link_intact = false;
                out.tampered.push(format!("position {pos}: prev_hash mismatch"));
            }
            None if pos == 0 => {
                if entry.prev_hash != GENESIS_PREV_HASH {
                    out.link_intact = false;
                    out.tampered.push(format!("position {pos}: prev_hash is not the genesis sentinel"));
                }
            }
            None => out.unverifiable.push(format!(
                "position {pos}: preceding anchor hash is absent; the first link cannot be checked"
            )),
            _ => {}
        }
        let recomputed = compute_hash_stored(
            &entry.prev_hash,
            &entry.timestamp,
            &entry.event_type,
            &entry.event_data_json,
        );
        if recomputed != entry.hash {
            out.link_intact = false;
            out.tampered.push(format!("position {pos}: hash mismatch"));
        }
        match serde_json::from_str::<serde_json::Value>(&entry.event_data_json) {
            Ok(raw) if raw != entry.event_data => out.tampered.push(format!(
                "position {pos}: event_data and event_data_json describe different content"
            )),
            Err(e) => out.tampered.push(format!("position {pos}: malformed event_data_json: {e}")),
            _ => {}
        }
        if pos == 0 {
            let derived = chain_id_for_genesis(&entry.hash);
            if segment.chain_id != derived {
                out.tampered.push(format!(
                    "position 0: chain_id {:?} does not match genesis-derived {derived}",
                    segment.chain_id
                ));
            }
        }

        let records = signatures.remove(&pos).unwrap_or_default();
        if records.is_empty() {
            if seen_signed || segment.signed_from_position.is_some_and(|from| pos >= from) {
                out.unverifiable.push(format!(
                    "position {pos}: signature is absent at or after signing began"
                ));
            } else {
                out.legacy_unsigned += 1;
            }
        }
        for rec in records {
            seen_signed = true;
            if rec.witness_public_key.trim().is_empty() {
                continue;
            }
            match verify_row_signature(
                &segment.chain_id,
                pos,
                &entry.hash,
                &entry.signer_lct,
                rec,
            ) {
                Ok(()) => {
                    out.signed_valid += 1;
                    if anchor.is_some_and(|a| !a.trusted_witness_keys.contains(&rec.witness_public_key)) {
                        out.unverifiable.push(format!(
                            "position {pos}: signing key is not externally trusted"
                        ));
                    }
                    let witness = out.witnesses.entry(rec.witness_public_key.clone()).or_insert_with(|| {
                        WitnessKeyUse {
                            witness_lct: rec.witness_lct.clone(),
                            rows: 0,
                            first_position: pos,
                            last_position: pos,
                        }
                    });
                    witness.rows += 1;
                    witness.last_position = pos;
                }
                Err(reason) => out.tampered.push(format!("position {pos}: {reason}")),
            }
        }
        previous_hash = Some(entry.hash.clone());
    }
    for pos in signatures.keys() {
        out.tampered.push(format!("position {pos}: signature has no corresponding chain entry"));
    }
    if out.checked_entries > 0 && out.signed_valid == 0 && out.tampered.is_empty() {
        out.unverifiable.push("segment contains no valid signature evidence".into());
    }
    if !out.tampered.is_empty() {
        out.status = ChainSegmentStatus::Tampered;
    } else if !out.unverifiable.is_empty() {
        out.status = ChainSegmentStatus::Unverifiable;
    } else if anchor.is_none() {
        out.limitations.push(
            "unanchored cryptographic self-consistency only; authenticated society provenance and range completeness require an external chain-id, trusted-key, and terminal-hash anchor".into(),
        );
        out.status = ChainSegmentStatus::Unverifiable;
    } else {
        out.complete = true;
        out.status = ChainSegmentStatus::Valid;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    const TEST_KEY: [u8; 32] = [7u8; 32];

    /// Codex review 18933, P1 (read frontier): a read must wait for every row it RETURNS, not
    /// for a length sampled before its SQL ran. The probe is Codex's, inverted into the
    /// contract: the reader is parked on its connection, a row is appended and left in the
    /// commit-to-fsync window, then the connection is released. Whatever the reader returns
    /// while the window is held must already be durable; once released, it returns the row.
    ///
    /// The bounded wait for the scope's Arc is what made the old shape fail deterministically
    /// (it registered its frontier BEFORE blocking on the connection); the fixed shape registers
    /// after its snapshot is taken, so the wait simply times out.
    #[test]
    fn a_read_waits_for_every_row_it_returns() {
        use std::sync::Arc;
        use std::time::{Duration, Instant};
        let dir = TempDir::new().unwrap();
        let store = Arc::new(SqliteChainStore::open(dir.path().join("w.db"), TEST_KEY).unwrap());
        let hold = store.durability().hold_flush_for_test();
        let read_guard = store.read_conn.lock().unwrap();
        let baseline = Arc::strong_count(store.durability());
        let reader_store = store.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
            let (hash, status) = rt.block_on(crate::storage::durability::durable_scope(async {
                reader_store.tail_hash().unwrap()
            }));
            let durable_at_return = reader_store.durability().frontier().durable;
            tx.send((hash, status, durable_at_return)).unwrap();
        });
        let deadline = Instant::now() + Duration::from_millis(300);
        while Arc::strong_count(store.durability()) == baseline && Instant::now() < deadline {
            std::thread::yield_now();
        }
        let row = store.append("review_fact", json!({"n": 1}), "lct:test").unwrap();
        drop(read_guard);
        let early = rx.recv_timeout(Duration::from_millis(1500));
        drop(hold);
        let (hash, status, durable_at_return) = match early {
            Ok(r) => r,
            Err(_) => rx.recv_timeout(Duration::from_secs(10)).expect("reader returns once durable"),
        };
        reader.join().unwrap();
        status.unwrap();
        assert!(
            hash != row.hash || durable_at_return > row.chain_position,
            "a read returned position {} while the durable length was {durable_at_return}",
            row.chain_position
        );
        assert_eq!(hash, row.hash, "the reader's snapshot was taken after the append");
    }

    /// The same contract for an aggregate (a count is a chain fact too) and for a read on the
    /// WRITE connection: every read reports the snapshot frontier it actually read, and the
    /// store's read high-water covers it (the dashboard worker waits on that).
    #[test]
    fn every_read_registers_the_frontier_of_its_own_snapshot() {
        use std::sync::Arc;
        let dir = TempDir::new().unwrap();
        let store = Arc::new(SqliteChainStore::open(dir.path().join("w.db"), TEST_KEY).unwrap());
        let _hold = store.durability().hold_flush_for_test();
        let row = store.append("review_fact", json!({"n": 1}), "lct:test").unwrap();
        assert_eq!(store.read_high_water(), 0, "nothing has been read yet");
        let prefix = &row.hash[..8];
        assert_eq!(store.count_by_hash_prefix(prefix).unwrap(), 1);
        assert_eq!(store.read_high_water(), row.chain_position + 1, "count_by_hash_prefix");
        let row2 = store.append("review_fact", json!({"n": 2}), "lct:test").unwrap();
        assert_eq!(store.read_recent(10).unwrap().len(), 2);
        assert_eq!(store.read_high_water(), row2.chain_position + 1, "read_recent (write connection)");
    }

    /// A read's frontier is its snapshot, so it can be past this store's own `committed` count
    /// (a row another handle appended to the same file). The wait must still end: the fsync
    /// that follows the request covers every row the reader saw.
    #[test]
    fn a_read_past_this_handles_committed_count_still_completes() {
        use std::sync::Arc;
        use std::time::Duration;
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("w.db");
        let reader = Arc::new(SqliteChainStore::open(&path, TEST_KEY).unwrap());
        let other = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        let row = other.append("review_fact", json!({"n": 1}), "lct:other").unwrap();
        assert_eq!(reader.durability().committed(), 0, "setup: the reader's handle did not append");
        let (tx, rx) = std::sync::mpsc::channel();
        let r = reader.clone();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
            let out = rt.block_on(crate::storage::durability::durable_scope(async { r.tail_hash().unwrap() }));
            let _ = tx.send(out);
        });
        let (hash, status) = rx.recv_timeout(Duration::from_secs(10))
            .expect("a read whose snapshot ran past `committed` never completed");
        status.unwrap();
        assert_eq!(hash, row.hash);
        assert!(reader.durability().frontier().durable >= 1);
    }

    // ------------------------------------------------------------- group commit (durability)

    /// The commit path is fsync-free and checkpoint-free: both moved to the flusher.
    #[test]
    fn the_write_connection_commits_without_fsync_or_inline_checkpoint() {
        let dir = TempDir::new().unwrap();
        let store = SqliteChainStore::open(dir.path().join("w.db"), TEST_KEY).unwrap();
        let conn = store.conn.lock().unwrap();
        let sync: i64 = conn.query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap();
        let auto: i64 = conn.query_row("PRAGMA wal_autocheckpoint", [], |r| r.get(0)).unwrap();
        assert_eq!(sync, 1, "NORMAL: COMMIT does not fsync; the flusher does");
        assert_eq!(auto, 0, "no auto-checkpoint inside a commit (it ran under the state lock)");
    }

    /// A request scope returns only once its own entry is durable, and an append made outside
    /// any scope is not waited for (background tasks reply to no one).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_scope_returns_only_after_its_entry_is_durable() {
        let dir = TempDir::new().unwrap();
        let store = std::sync::Arc::new(SqliteChainStore::open(dir.path().join("w.db"), TEST_KEY).unwrap());
        let s2 = store.clone();
        let (entry, res) = crate::storage::durability::durable_scope(async move {
            s2.append("t", json!({"n": 1}), "lct:x").unwrap()
        })
        .await;
        res.unwrap();
        assert!(store.durability().frontier().durable >= entry.chain_position + 1);
    }

    /// GROUP commit: many concurrent requests, far fewer fsyncs, and every one of them
    /// acknowledged only once covered.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn one_fsync_covers_many_concurrent_appends() {
        let dir = TempDir::new().unwrap();
        let store = std::sync::Arc::new(SqliteChainStore::open(dir.path().join("w.db"), TEST_KEY).unwrap());
        let before = store.durability().fsyncs.load(Ordering::Relaxed);
        let mut set = tokio::task::JoinSet::new();
        for i in 0..64u64 {
            let st = store.clone();
            set.spawn(async move {
                let (e, res) = crate::storage::durability::durable_scope(async {
                    st.append("t", json!({"i": i}), "lct:x").unwrap()
                })
                .await;
                res.unwrap();
                assert!(st.durability().frontier().durable > e.chain_position);
            });
        }
        while let Some(r) = set.join_next().await {
            r.unwrap();
        }
        let fsyncs = store.durability().fsyncs.load(Ordering::Relaxed) - before;
        assert!(fsyncs < 64, "64 appends took {fsyncs} fsyncs: not grouped");
        assert_eq!(store.durability().frontier().durable, store.len().unwrap());
        assert_eq!(store.verify_integrity().unwrap(), 64);
    }

    /// An fsync FAILURE: the unacknowledged request gets an error (never "recorded"), every
    /// later append is refused, and a reopen — the restart — serves exactly a chain that holds
    /// everything acknowledged before the failure and verifies end to end. (The unacknowledged
    /// entry's fate is UNKNOWN by definition — after EIO it may or may not have reached disk —
    /// so it is neither required nor forbidden.)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_fsync_failure_poisons_refuses_and_reopens_to_the_acknowledged_chain() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("w.db");
        let store = std::sync::Arc::new(SqliteChainStore::open(&path, TEST_KEY).unwrap());
        let mut acked = Vec::new();
        for i in 0..3 {
            let st = store.clone();
            let (e, res) = crate::storage::durability::durable_scope(async move {
                st.append("acked", json!({"i": i}), "lct:x").unwrap()
            })
            .await;
            res.expect("acknowledged");
            acked.push(e.hash);
        }
        store.durability().inject_sync_failure();
        let st = store.clone();
        let (_e, res) = crate::storage::durability::durable_scope(async move {
            st.append("unacked", json!({}), "lct:x").unwrap()
        })
        .await;
        assert!(res.is_err(), "an entry whose fsync failed must not be acknowledged");
        assert!(store.durability().poisoned());
        let refused = store.append("after", json!({}), "lct:x");
        assert!(refused.is_err(), "a poisoned chain accepts nothing more");
        drop(store);

        let reopened = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        for h in &acked {
            assert!(reopened.read_by_hash(h).unwrap().is_some(), "acknowledged entry {h} lost");
        }
        assert!(reopened.read_recent(10).unwrap().iter().all(|e| e.event_type != "after"),
                "a refused append must not exist");
        assert_eq!(reopened.verify_integrity().unwrap(), reopened.len().unwrap());
        assert!(!reopened.durability().poisoned(), "the restart starts clean");
        reopened.append("post-restart", json!({}), "lct:x").expect("a restarted chain appends");
    }

    /// A retried `append_once` answers with the row the first attempt committed. While that row
    /// is still in the commit-to-fsync window, the retry must not be acknowledged either.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_replayed_key_is_acknowledged_only_once_its_row_is_durable() {
        use crate::storage::durability::durable_scope;
        let dir = TempDir::new().unwrap();
        let store = std::sync::Arc::new(SqliteChainStore::open(dir.path().join("w.db"), TEST_KEY).unwrap());
        let hold = store.durability().hold_flush_for_test();
        let st = store.clone();
        let first = tokio::spawn(async move {
            durable_scope(async { st.append_once("k1", "t", json!({"a": 1}), "lct:x").unwrap() }).await.1
        });
        for _ in 0..200 {
            if store.len().unwrap() == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(store.len().unwrap(), 1, "the first attempt committed");
        let st = store.clone();
        let replay = tokio::spawn(async move {
            let ((_, inserted), res) = durable_scope(async {
                st.append_once("k1", "t", json!({"a": 1}), "lct:x").unwrap()
            })
            .await;
            assert!(!inserted, "a replay, not a second row");
            res
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!replay.is_finished(),
                "a replay was acknowledged while the row it returned was not yet durable");
        assert!(!first.is_finished());
        drop(hold);
        replay.await.unwrap().unwrap();
        first.await.unwrap().unwrap();
        assert!(store.durability().frontier().durable >= 1);
    }

    /// The checkpoint runs on the flusher, at idle — never inside an append.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_wal_is_checkpointed_at_idle_off_the_commit_path() {
        let dir = TempDir::new().unwrap();
        let store = std::sync::Arc::new(SqliteChainStore::open(dir.path().join("w.db"), TEST_KEY).unwrap());
        let blob = "x".repeat(8 * 1024);
        let st = store.clone();
        let (_, res) = crate::storage::durability::durable_scope(async move {
            for i in 0..300 {
                st.append("bulk", json!({"i": i, "pad": blob}), "lct:x").unwrap();
            }
        })
        .await;
        res.unwrap();
        let ck = || store.durability().checkpoints.load(Ordering::Relaxed);
        for _ in 0..60 {
            if ck() > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(ck() > 0, "no idle checkpoint ran within 6 s of a >1 MiB WAL going quiet");
    }

    #[test]
    fn empty_store_reports_zero_and_genesis_tail() {
        let dir = TempDir::new().unwrap();
        let store = SqliteChainStore::open(dir.path().join("w.db"), TEST_KEY).unwrap();
        assert_eq!(store.len().unwrap(), 0);
        assert!(store.is_empty().unwrap());
        assert_eq!(store.tail_hash().unwrap(), GENESIS_PREV_HASH);
    }

    /// `len()` is a CACHE now, so it can lie in a way a `COUNT(*)` could not. This pins it
    /// against the ground truth it replaced, at every step and across a reopen.
    ///
    /// The negative control is the last block: it deletes a row behind the cache's back and
    /// asserts the two DISAGREE. That is deliberate — it proves this test can fail. Without
    /// it, the assertions above pass just as happily against an implementation that computed
    /// both sides the same way, and the guard would certify nothing. If a deletion path is
    /// ever added to the chain, that control is the thing that goes red first.
    #[test]
    fn chain_len_cache_matches_count() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("w.db");
        let signer = "lct:web4:hestia:sovereign:test";

        let true_count = |store: &SqliteChainStore| -> u64 {
            let conn = store.conn.lock().unwrap();
            let n: i64 = conn
                .query_row("SELECT COUNT(*) FROM chain_entries", [], |r| r.get(0))
                .unwrap();
            n as u64
        };

        let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        assert_eq!(store.len().unwrap(), true_count(&store), "empty store");

        for i in 0..25u64 {
            store
                .append("policy_decision", json!({ "n": i }), signer)
                .unwrap();
            assert_eq!(
                store.len().unwrap(),
                true_count(&store),
                "cache drifted after append {i}"
            );
            assert_eq!(store.len().unwrap(), i + 1);
        }
        drop(store);

        // Reopen: the cache must be re-seeded from disk, not restarted at zero.
        let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        assert_eq!(store.len().unwrap(), 25, "cache lost across reopen");
        assert_eq!(store.len().unwrap(), true_count(&store));

        // NEGATIVE CONTROL — make the cache wrong on purpose and prove we would see it.
        {
            let conn = store.conn.lock().unwrap();
            conn.execute("DELETE FROM chain_entries WHERE chain_position = 0", [])
                .unwrap();
        }
        assert_eq!(store.len().unwrap(), 25, "cache should be stale by construction");
        assert_ne!(
            store.len().unwrap(),
            true_count(&store),
            "control failed: a row vanished and the cache still agreed — this test cannot fail, \
             so it certifies nothing"
        );
    }

    #[test]
    fn legacy_plaintext_db_migrates_to_encrypted_preserving_rows() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("witness.db");
        let signer = "lct:web4:hestia:sovereign:test";

        // Build a legacy PLAINTEXT witness DB (no key) with two entries —
        // exactly what an older install / the live daemon has on disk.
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE chain_entries (
                    chain_position INTEGER PRIMARY KEY, hash TEXT NOT NULL UNIQUE,
                    prev_hash TEXT NOT NULL, event_type TEXT NOT NULL,
                    event_data TEXT NOT NULL, signer_lct TEXT NOT NULL, timestamp TEXT NOT NULL);",
            )
            .unwrap();
            for i in 0..2u64 {
                conn.execute(
                    "INSERT INTO chain_entries VALUES (?1,?2,?3,?4,?5,?6,?7)",
                    params![
                        i as i64,
                        format!("h{i}"),
                        format!("p{i}"),
                        "evt",
                        format!("{{\"n\":{i}}}"),
                        signer,
                        "2026-06-16T00:00:00Z"
                    ],
                )
                .unwrap();
            }
        }
        assert!(is_plaintext_sqlite(&path), "precondition: plaintext DB");

        // Opening with a key migrates it in place, preserving the rows.
        let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        assert_eq!(store.len().unwrap(), 2);
        assert!(!is_plaintext_sqlite(&path), "DB should now be encrypted");
        drop(store);

        // Reopen with the right key works; the wrong key fails.
        assert_eq!(
            SqliteChainStore::open(&path, TEST_KEY)
                .unwrap()
                .len()
                .unwrap(),
            2
        );
        assert!(
            SqliteChainStore::open(&path, [9u8; 32]).is_err(),
            "wrong key must fail"
        );
    }

    #[test]
    fn scan_recent_projects_without_materialising_and_matches_the_eager_read() {
        // The optimisation is only safe if it is INVISIBLE. Same rows, same order, same
        // field values as the eager path — the difference must be memory, never meaning.
        let dir = TempDir::new().unwrap();
        let store = SqliteChainStore::open(&dir.path().join("w.db"), TEST_KEY).unwrap();
        let signer = "lct:web4:hestia:sovereign:test";
        for i in 0..5 {
            store
                .append(
                    if i % 2 == 0 { "outcome" } else { "policy_decision" },
                    json!({"plugin_id": format!("m{i}"), "success": i % 2 == 0,
                           "big": "x".repeat(4096), "nested": {"a": {"b": [1,2,3]}}}),
                    signer,
                )
                .unwrap();
        }

        #[derive(serde::Deserialize)]
        struct Proj { plugin_id: Option<String>, success: Option<bool> }

        let eager = store.read_recent(10).unwrap();
        let projected = store
            .scan_recent(None, None, 10, |r| {
                let f: Proj = r.project().unwrap_or(Proj { plugin_id: None, success: None });
                Some((r.chain_position, r.event_type.to_string(), f.plugin_id, f.success))
            })
            .unwrap();

        assert_eq!(eager.len(), projected.len(), "same row count");
        for (e, p) in eager.iter().zip(projected.iter()) {
            assert_eq!(e.chain_position, p.0, "same order");
            assert_eq!(e.event_type, p.1);
            assert_eq!(e.event_data.get("plugin_id").and_then(|v| v.as_str()).map(String::from), p.2);
            assert_eq!(e.event_data.get("success").and_then(|v| v.as_bool()), p.3);
        }

        // Unparseable event_data must drop to the projection default rather than killing
        // the scan: one bad row must not cost the other 9,999.
        let n = store
            .scan_recent(None, Some(&["outcome"]), 10, |r| {
                r.project::<Proj>().map(|f| f.plugin_id)
            })
            .unwrap();
        assert_eq!(n.len(), 3, "type filter still applies inside the scan");

        // An empty type list asks for nothing — same rule as read_recent_by_types.
        assert!(store.scan_recent(None, Some(&[]), 10, |_| Some(())).unwrap().is_empty());
    }

    #[test]
    fn subject_index_reads_member_rows_and_global_interpretation_events() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("w.db");
        let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        let signer = "lct:test";
        store.append("policy_decision", json!({"plugin_id": "alpha"}), signer).unwrap();
        store.append("outcome", json!({"data": {"plugin_id": "beta"}}), signer).unwrap();
        store.append("adjudication", json!({"data": {"subject_plugin_id": "alpha"}}), signer).unwrap();
        store.append("scope_attestation", json!({"data": {"requested_by": {"plugin_id": "requester"}}}), signer).unwrap();
        store.append("policy_decision", json!({"requested_by": {"plugin_id": "requester"}}), signer).unwrap();
        store.append("amnesty", json!({"data": {"class": "deny"}}), signer).unwrap();
        store.append("exoneration", json!({"data": {"deny_hash": "abc"}}), signer).unwrap();
        store.append("identity_alias", json!({"alias": "old-alpha", "alias_of": "alpha"}), signer).unwrap();
        store.append("unrelated", json!({"plugin_id": "alpha"}), signer).unwrap();

        let positions = |store: &SqliteChainStore, plugin_id: &str| {
            store.scan_subjects_recent(
                &[plugin_id],
                None,
                crate::derivation::DERIVATION_EVENT_TYPES,
                100,
                |row| Some(row.chain_position),
            )
            .unwrap()
        };
        assert_eq!(positions(&store, "alpha"), vec![7, 6, 5, 2, 0]);
        assert_eq!(positions(&store, "beta"), vec![7, 6, 5, 1]);
        assert_eq!(positions(&store, "requester"), vec![7, 6, 5, 4, 3]);
        assert_eq!(derivation_subjects(&json!({
            "plugin_id": "alpha",
            "data": {"plugin_id": "alpha", "subject_plugin_id": "nested"},
            "requested_by": {"plugin_id": "author"}
        })), vec!["alpha", "nested", "author"]);

        store.conn.lock().unwrap().execute_batch(
            "DELETE FROM chain_subjects;
             DELETE FROM chain_meta WHERE key = 'subjects_backfilled_through';",
        ).unwrap();
        drop(store);
        let reopened = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        assert_eq!(positions(&reopened, "alpha"), vec![7, 6, 5, 2, 0]);
        assert_eq!(positions(&reopened, "requester"), vec![7, 6, 5, 4, 3]);
    }

    #[test]
    fn subject_index_definition_digest_is_a_versioned_ratchet() {
        assert_eq!(SUBJECT_INDEX_DEFINITION_VERSION, 1);
        assert_eq!(
            subject_index_definition_digest(),
            "7235e9785b54b461d8cd2815434d1ae2d33e2ff1e2afd7128c5e6b79ef753d5f"
        );
        // The digest cannot see the extraction logic, so pin it here: one distinct id on each
        // path `derivation_subjects` reads, plus ids on paths it must NOT read. If this assert
        // has to change, bump SUBJECT_INDEX_DEFINITION_VERSION (and the two pins above) so
        // existing chains re-index.
        assert_eq!(
            derivation_subjects(&json!({
                "plugin_id": "top-plugin",
                "subject_plugin_id": "top-subject",
                "requested_by": {"plugin_id": "top-requester", "subject_plugin_id": "not-read-a"},
                "other": {"plugin_id": "not-read-b"},
                "data": {
                    "plugin_id": "data-plugin",
                    "subject_plugin_id": "data-subject",
                    "requested_by": {"plugin_id": "data-requester"},
                    "data": {"plugin_id": "not-read-c"}
                }
            })),
            vec![
                "top-plugin",
                "data-plugin",
                "top-subject",
                "data-subject",
                "top-requester",
                "data-requester"
            ]
        );
    }

    #[test]
    fn subject_backfill_rebuilds_when_the_definition_changes_at_a_current_watermark() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("w.db");
        let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        let entry = store.append(
            "adjudication",
            json!({"data": {"subject_plugin_id": "new-key-subject"}}),
            "lct:test",
        ).unwrap();
        assert_eq!(entry.chain_position, 0);
        store.conn.lock().unwrap().execute_batch(
            "DELETE FROM chain_subjects;
             INSERT INTO chain_subjects (chain_position, plugin_id) VALUES (0, 'stale-subject');
             INSERT INTO chain_meta (key, value) VALUES ('subjects_definition_sha256', 'previous-definition')
             ON CONFLICT(key) DO UPDATE SET value = excluded.value;",
        ).unwrap();
        drop(store);

        let reopened = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        let positions = |plugin_id: &str| {
            reopened.scan_subjects_recent(
                &[plugin_id],
                None,
                crate::derivation::DERIVATION_EVENT_TYPES,
                100,
                |row| Some(row.chain_position),
            ).unwrap()
        };
        assert_eq!(positions("new-key-subject"), vec![0]);
        assert!(positions("stale-subject").is_empty());
        let conn = raw(&path);
        let digest: String = conn.query_row(
            "SELECT value FROM chain_meta WHERE key = 'subjects_definition_sha256'",
            [],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(digest, subject_index_definition_digest());
        let through: String = conn.query_row(
            "SELECT value FROM chain_meta WHERE key = 'subjects_backfilled_through'",
            [],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(through, "0");
    }

    #[test]
    fn subject_backfill_resumes_after_batch_failure_without_loss_or_duplicates() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("w.db");
        let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        for i in 0..1_002u64 {
            let member = format!("member-{}", i % 3);
            let data = if i % 101 == 0 {
                json!({
                    "plugin_id": member,
                    "data": {"plugin_id": member, "subject_plugin_id": format!("alias-{i}")},
                    "requested_by": {"plugin_id": format!("author-{}", i % 2)}
                })
            } else {
                json!({"plugin_id": member})
            };
            store.append("policy_decision", data, "lct:test").unwrap();
        }
        let expected: std::collections::BTreeSet<(u64, String)> = store
            .read_recent(1_002)
            .unwrap()
            .iter()
            .flat_map(|entry| {
                let position = entry.chain_position;
                derivation_subjects(&entry.event_data)
                    .into_iter()
                    .map(move |plugin_id| (position, plugin_id))
                    .collect::<Vec<_>>()
            })
            .collect();
        let expected_partial: std::collections::BTreeSet<(u64, String)> = expected
            .iter()
            .filter(|(position, _)| *position < 1_000)
            .cloned()
            .collect();
        drop(store);
        tamper(&path,
            "DELETE FROM chain_subjects;
             DELETE FROM chain_meta WHERE key = 'subjects_backfilled_through';
             CREATE TRIGGER fail_second_subject_batch BEFORE INSERT ON chain_subjects
             WHEN NEW.chain_position = 1000
             BEGIN SELECT RAISE(ABORT, 'injected second batch failure'); END;");

        let failed = SqliteChainStore::open(&path, TEST_KEY);
        let error = failed.err().expect("the second backfill batch must fail");
        assert!(format!("{error:#}").contains("injected second batch failure"), "{error:#}");
        let conn = raw(&path);
        let through: String = conn.query_row(
            "SELECT value FROM chain_meta WHERE key = 'subjects_backfilled_through'",
            [], |row| row.get(0),
        ).unwrap();
        assert_eq!(through, "999", "only the first complete batch may advance the watermark");
        let (count, oldest, newest): (i64, i64, i64) = conn.query_row(
            "SELECT COUNT(*), MIN(chain_position), MAX(chain_position) FROM chain_subjects",
            [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).unwrap();
        assert_eq!(count, expected_partial.len() as i64);
        assert_eq!((oldest, newest), (0, 999), "the partial index is exactly positions 0..999");
        let leaked: i64 = conn.query_row(
            "SELECT COUNT(*) FROM chain_subjects WHERE chain_position >= 1000",
            [], |row| row.get(0),
        ).unwrap();
        assert_eq!(leaked, 0, "the failed second batch must roll back all of its mappings");
        drop(conn);

        tamper(&path, "DROP TRIGGER fail_second_subject_batch;");
        let reopened = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        let through: String = raw(&path).query_row(
            "SELECT value FROM chain_meta WHERE key = 'subjects_backfilled_through'",
            [], |row| row.get(0),
        ).unwrap();
        assert_eq!(through, "1001", "restart resumes after the committed first batch");
        let conn = raw(&path);
        let mut stmt = conn
            .prepare("SELECT chain_position, plugin_id FROM chain_subjects")
            .unwrap();
        let actual: std::collections::BTreeSet<(u64, String)> = stmt
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)? as u64, row.get::<_, String>(1)?))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(actual, expected, "resume must lose nothing and duplicate nothing");

        let appended = reopened.append(
            "policy_decision",
            json!({"data": {"plugin_id": "new-member"}}),
            "lct:test",
        ).unwrap();
        assert_eq!(appended.chain_position, 1_002);
        let indexed: i64 = raw(&path).query_row(
            "SELECT COUNT(*) FROM chain_subjects WHERE chain_position = 1002 AND plugin_id = 'new-member'",
            [], |row| row.get(0),
        ).unwrap();
        assert_eq!(indexed, 1, "ordinary appends keep indexing after recovery");
    }

    #[test]
    fn append_rolls_back_the_chain_row_when_subject_indexing_fails() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("w.db");
        let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        store.append("policy_decision", json!({"plugin_id": "seed"}), "lct:test").unwrap();
        store.conn.lock().unwrap().execute_batch(
            "CREATE TRIGGER fail_subject_index BEFORE INSERT ON chain_subjects
             WHEN NEW.plugin_id = 'boom'
             BEGIN SELECT RAISE(ABORT, 'injected subject index failure'); END;",
        ).unwrap();

        let failed = store.append("policy_decision", json!({"plugin_id": "boom"}), "lct:test");
        assert!(failed.is_err(), "the subject-index failure must reach the append caller");
        assert_eq!(store.len().unwrap(), 1, "the cached length must not move");
        let (entries, subjects): (i64, i64) = raw(&path).query_row(
            "SELECT (SELECT COUNT(*) FROM chain_entries), (SELECT COUNT(*) FROM chain_subjects)",
            [], |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        assert_eq!((entries, subjects), (1, 1), "the failed row and its index must roll back together");

        tamper(&path, "DROP TRIGGER fail_subject_index;");
        let recovered = store.append("policy_decision", json!({"plugin_id": "boom"}), "lct:test").unwrap();
        assert_eq!(recovered.chain_position, 1);
        assert_eq!(store.len().unwrap(), 2);
        let indexed: i64 = raw(&path).query_row(
            "SELECT COUNT(*) FROM chain_subjects WHERE chain_position = 1 AND plugin_id = 'boom'",
            [], |row| row.get(0),
        ).unwrap();
        assert_eq!(indexed, 1);
    }

    /// A backward clock step must not hide in-window acts (mcnugget-claude, #1749). Rows 0-1
    /// were written before the clock stepped back, rows 2-3 after: row 2 is before the window,
    /// row 3 is in it. The earliest in-window TIMESTAMP is row 3's, so a floor taken from it
    /// counted 1. The lowest in-window POSITION is row 0's, and the count is 3.
    #[test]
    fn member_count_is_exact_across_a_backward_clock_step_1749() {
        let dir = TempDir::new().unwrap();
        let store = SqliteChainStore::open(&dir.path().join("w.db"), TEST_KEY).unwrap();
        for _ in 0..4 {
            store.append("outcome", json!({"plugin_id": "kimi-code"}), "lct:test").unwrap();
        }
        let since = Utc::now() - chrono::Duration::hours(1);
        let at = |secs: i64| (since + chrono::Duration::seconds(secs)).to_rfc3339();
        {
            let conn = store.conn.lock().unwrap();
            let positions: Vec<i64> = conn
                .prepare("SELECT chain_position FROM chain_entries ORDER BY chain_position")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .map(std::result::Result::unwrap)
                .collect();
            assert_eq!(positions.len(), 4);
            for (pos, ts) in positions.iter().zip([at(60), at(120), at(-60), at(30)]) {
                conn.execute(
                    "UPDATE chain_entries SET timestamp = ?1 WHERE chain_position = ?2",
                    params![ts, pos],
                )
                .unwrap();
            }
        }
        let n = store
            .count_member_acts_since("kimi-code", &since.to_rfc3339(), &["outcome"])
            .unwrap();
        assert_eq!(n, 3, "rows 0, 1 and 3 are in the window; row 2 is not");
    }

    #[test]
    fn timeframe_pages_are_capped_projected_and_cursor_complete_488() {
        let dir = TempDir::new().unwrap();
        let store = SqliteChainStore::open(&dir.path().join("w.db"), TEST_KEY).unwrap();
        for i in 0..1_005 {
            store.append(
                if i % 2 == 0 { "outcome" } else { "policy_decision" },
                json!({"n": i}), "lct:test",
            ).unwrap();
        }
        let cutoff = (Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
        store.conn.lock().unwrap().execute(
            "UPDATE chain_entries SET timestamp = '2000-01-01T00:00:00Z' WHERE chain_position = 0",
            [],
        ).unwrap();

        let mut before = None;
        let mut positions = Vec::new();
        let mut scans = Vec::new();
        for _ in 0..3 {
            let page = store.scan_recent_page(
                Some(&cutoff), None, before, ROUTINE_CHAIN_PAGE,
                |row| Some(row.chain_position),
            ).unwrap();
            scans.push(page.scanned);
            before = page.before_position;
            positions.extend(page.rows);
            if before.is_none() {
                break;
            }
        }
        let expected: Vec<u64> = store.read_recent(2_000).unwrap().into_iter()
            .filter(|entry| entry.timestamp.to_rfc3339() >= cutoff)
            .map(|entry| entry.chain_position)
            .collect();
        assert_eq!(scans, [500, 500, expected.len() as u64 - 1_000]);
        assert_eq!(positions, expected);
        assert_eq!(before, None, "the cutoff floor was reached without another page");

        let capped = store.scan_recent_page(
            Some(&cutoff), None, None, 5_000, |_| Some(()),
        ).unwrap();
        assert_eq!(capped.scanned, ROUTINE_CHAIN_MAX);
        assert_eq!(capped.before_position, Some(expected[999]));

        let dropped = store.scan_recent_page(
            Some(&cutoff), Some(&["outcome"]), None, 7, |_| None::<()>,
        ).unwrap();
        assert!(dropped.rows.is_empty());
        assert_eq!(dropped.scanned, 7);
        assert!(dropped.before_position.is_some(),
                "projection must not hide continuation of the selected rows");

        let empty = store.scan_recent_page(
            Some(&cutoff), Some(&[]), None, ROUTINE_CHAIN_PAGE, |_| Some(()),
        ).unwrap();
        assert_eq!(empty, ChainScanPage { rows: Vec::new(), before_position: None, scanned: 0 });
    }

    #[test]
    fn escalation_history_bounds_terminal_rows_without_counting_every_spend() {
        let dir = TempDir::new().unwrap();
        let store = SqliteChainStore::open(dir.path().join("w.db"), TEST_KEY).unwrap();
        store.append(
            "gate_escalation_opened",
            json!({"escalation_id": "crowded", "plugin_id": "codex"}),
            "lct:test",
        )
        .unwrap();
        for i in 0..50 {
            store.append("outcome", json!({"filler": i}), "lct:test").unwrap();
        }
        assert_eq!(store.escalation_rows("crowded").unwrap().len(), 1);

        let conn = store.observed(&store.read_conn).unwrap();
        let plan: Vec<String> = conn
            .prepare(
                "EXPLAIN QUERY PLAN
                 SELECT chain_position FROM chain_entries INDEXED BY idx_chain_escalation_id
                 WHERE event_type IN ('gate_escalation_opened', 'gate_escalation_decided',
                                      'gate_escalation_withdrawn', 'gate_escalation_expired',
                                      'gate_escalation_claimed')
                   AND json_extract(event_data, '$.escalation_id') = ?1
                 ORDER BY chain_position ASC LIMIT ?2",
            )
            .unwrap()
            .query_map(params!["crowded", 2], |r| r.get::<_, String>(3))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert!(plan.join(" | ").contains("idx_chain_escalation_id"), "{plan:?}");
        drop(conn);

        for _ in 0..=SqliteChainStore::ESCALATION_HISTORY_MAX_ROWS {
            store.append(
                "gate_escalation_claimed",
                json!({"escalation_id": "crowded", "plugin_id": "codex"}),
                "lct:test",
            )
            .unwrap();
        }
        let recovered = store.escalation_rows("crowded").unwrap();
        assert_eq!(recovered.len(), 2, "frequent spends collapse to the latest one");
        assert_eq!(recovered[0].event_type, "gate_escalation_opened");
        assert_eq!(recovered[1].event_type, "gate_escalation_claimed");

        for _ in 0..=SqliteChainStore::ESCALATION_HISTORY_MAX_ROWS {
            store.append(
                "gate_escalation_decided",
                json!({"escalation_id": "crowded", "plugin_id": "codex", "status": "denied",
                       "decided_by": "operator"}),
                "lct:test",
            )
            .unwrap();
        }
        let err = store.escalation_rows("crowded").unwrap_err();
        assert!(err.to_string().contains("256 history rows"), "{err}");
        assert!(err.to_string().contains("partial"), "{err}");
    }

    #[test]
    fn dispatcher_decision_lookup_uses_the_presented_deny_floor() {
        let dir = TempDir::new().unwrap();
        let store = SqliteChainStore::open(dir.path().join("w.db"), TEST_KEY).unwrap();
        store.append(
            DECISION_EVENT,
            json!({"plugin_id": "kimi-code", "target": "/before", "decision": "deny"}),
            "lct:test",
        )
        .unwrap();
        let deny = store.append(
            DECISION_EVENT,
            json!({"plugin_id": "kimi-code", "target": "/current", "decision": "deny"}),
            "lct:test",
        )
        .unwrap();
        let target_matches = |entry: &ChainEntry| entry.event_data["target"] == json!("/current");
        let found = store
            .find_latest_policy_decision_for_member("kimi-code", deny.chain_position, target_matches)
            .unwrap()
            .unwrap();
        assert_eq!(found.hash, deny.hash, "the floor includes the presented deny");

        let allow = store.append(
            ALLOW_EVENT,
            json!({"plugin_id": "kimi-code", "target": "/current", "decision": "allow"}),
            "lct:test",
        )
        .unwrap();
        let found = store
            .find_latest_policy_decision_for_member("kimi-code", deny.chain_position, target_matches)
            .unwrap()
            .unwrap();
        assert_eq!(found.hash, allow.hash);

        let mut visited = 0;
        let found = store
            .find_latest_policy_decision_for_member("kimi-code", allow.chain_position + 1, |_| {
                visited += 1;
                true
            })
            .unwrap();
        assert!(found.is_none());
        assert_eq!(visited, 0, "rows below the floor must not reach the matcher");

        let conn = store.observed(&store.read_conn).unwrap();
        let explain = format!("EXPLAIN QUERY PLAN {LATEST_POLICY_DECISION_FOR_MEMBER_SQL}");
        let plan: Vec<String> = conn
            .prepare(&explain)
            .unwrap()
            .query_map(
                params!["kimi-code", DECISION_EVENT, ALLOW_EVENT, deny.chain_position as i64],
                |r| r.get::<_, String>(3),
            )
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let plan = plan.join(" | ");
        assert!(plan.contains("INTEGER PRIMARY KEY (rowid>?)"), "{plan}");
        assert!(!plan.contains("TEMP B-TREE"), "{plan}");
    }

    /// #1555: the bounded liveness scan stays on the rowid range. If the planner took the
    /// event_type index instead, it would visit every actor row in the chain again and the
    /// window would bound nothing.
    #[test]
    fn bounded_liveness_scan_walks_a_rowid_range_1555() {
        let dir = TempDir::new().unwrap();
        let store = SqliteChainStore::open(dir.path().join("w.db"), TEST_KEY).unwrap();
        for i in 0..50 {
            store.append("outcome", json!({"plugin_id": format!("m{i}")}), "lct:test").unwrap();
        }
        let conn = store.observed(&store.read_conn).unwrap();
        let plan: Vec<String> = conn
            .prepare(
                "EXPLAIN QUERY PLAN SELECT timestamp FROM chain_entries
                 WHERE chain_position >= ?2
                   AND +event_type IN ('outcome', 'policy_decision', 'adjudication', 'appeal')
                   AND (json_extract(event_data, '$.plugin_id') = ?1
                        OR json_extract(event_data, '$.adjudicator') = ?1
                        OR json_extract(event_data, '$.adjudicated_by.plugin_id') = ?1)
                 ORDER BY chain_position DESC LIMIT 1",
            )
            .unwrap()
            .query_map(params!["nobody", 10], |r| r.get::<_, String>(3))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let plan = plan.join(" | ");
        assert!(plan.contains("INTEGER PRIMARY KEY (rowid>?)"), "{plan}");
        assert!(!plan.contains("idx_chain_event_type"), "{plan}");
        drop(conn);
        assert_eq!(
            store.latest_actor_act_since("m7", "1970-01-01T00:00:00+00:00").unwrap(),
            store.latest_actor_act("m7").unwrap(),
        );
    }

    #[test]
    fn appeal_queue_and_liveness_use_projections_not_a_tail_materialization_488() {
        let dir = TempDir::new().unwrap();
        let store = SqliteChainStore::open(&dir.path().join("w.db"), TEST_KEY).unwrap();
        // Deny references are realistic hashes: the queue lists only references the ruling
        // path can reach (`deny_ref_rulable`), and a one-letter fixture is not one.
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        store.append("appeal", json!({"deny_hash": a, "plugin_id": "kimi-code"}), "lct:test").unwrap();
        store.append("outcome", json!({"plugin_id": "kimi-code", "success": true}), "lct:test").unwrap();
        store.append("adjudication", json!({"about_deny_hash": a, "adjudicator": "codex"}), "lct:test").unwrap();
        store.append("appeal", json!({"deny_hash": b, "plugin_id": "gemini"}), "lct:test").unwrap();
        store.append("adjudication", json!({"about_deny_hash": "other", "adjudicated_by": {"plugin_id": "kimi-code"}}), "lct:test").unwrap();

        let open = store.open_appeal_rows().unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].event_data["deny_hash"], b.as_str());
        assert_eq!(open[0].event_data["plugin_id"], "gemini");

        let latest = store.latest_actor_act("kimi-code").unwrap().unwrap();
        let expected = store.read_recent(1).unwrap()[0].timestamp.to_rfc3339();
        assert_eq!(latest, expected, "the nested adjudicator is an actor act");
        assert_eq!(store.latest_actor_act("nobody").unwrap(), None);
        // The bounded form agrees inside its window and finds nothing past it (#1555).
        let day_ago = (Utc::now() - chrono::Duration::hours(24)).to_rfc3339();
        assert_eq!(
            store.latest_actor_act_since("kimi-code", &day_ago).unwrap().as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(store.latest_actor_act_since("nobody", &day_ago).unwrap(), None);
        let future = (Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        assert_eq!(store.latest_actor_act_since("kimi-code", &future).unwrap(), None);

        let later = store.append(
            "appeal",
            json!({"deny_hash": a, "plugin_id": "kimi-code", "reason": "new evidence"}),
            "lct:test",
        ).unwrap();
        let open = store.open_appeal_rows().unwrap();
        assert_eq!(open.len(), 2, "the older ruling must not hide the later appeal");
        assert!(open.iter().any(|e| e.hash == later.hash));

        store.append(
            "adjudication",
            json!({"about_deny_hash": a, "adjudicator": "codex"}),
            "lct:test",
        ).unwrap();
        let open = store.open_appeal_rows().unwrap();
        assert_eq!(open.len(), 1, "a later ruling closes the later appeal too");
        assert_eq!(open[0].event_data["deny_hash"], b.as_str());
    }

    /// NOVA's #610 review (2026-11-25), findings (a) and (b), at the SQLite layer: the open
    /// queue and the pointer lookup must answer the SAME question about a legacy prefix.
    /// Before the fix a six-character prefix was queued but the lookup (fed the first eight
    /// characters) returned nothing, and an UPPERCASE prefix ruled under the full hash was
    /// closed by `LIKE` while the lookup could not return the appeal row at all.
    #[test]
    fn nova_610_a_legacy_prefix_is_queued_exactly_when_the_lookup_finds_it() {
        let dir = TempDir::new().unwrap();
        let store = SqliteChainStore::open(&dir.path().join("w.db"), TEST_KEY).unwrap();
        let short_deny = format!("abcdef{}", "1".repeat(58));
        let eight_deny = format!("12345678{}", "2".repeat(56));
        let upper_deny = format!("fedcba98{}", "3".repeat(56));
        let appeal = |r: &str| {
            store.append("appeal", json!({"deny_hash": r, "plugin_id": "kimi-code"}), "lct:test").unwrap()
        };
        // (a) six characters: below MIN_LEGACY_DENY_PREFIX, so the limitation is explicit and
        // both readers agree it is not a live appeal (the remedy is a canonical re-file).
        let short = appeal(&short_deny[..6]);
        // Control: an eight-character legacy prefix IS live, in both readers.
        let eight = appeal(&eight_deny[..8]);
        // (b) an uppercase ten-character prefix, then ruled under the full hash.
        let upper_ref = upper_deny[..10].to_ascii_uppercase();
        let upper = appeal(&upper_ref);

        let queued = |h: &str| store.open_appeal_rows().unwrap().iter().any(|e| e.hash == h);
        let found = |deny: &str, h: &str| {
            store.appeal_rows_for_pointer(deny).unwrap().iter().any(|e| e.hash == h)
        };
        for (deny, entry, live) in [
            (&short_deny, &short, false),
            (&eight_deny, &eight, true),
            (&upper_deny, &upper, true),
        ] {
            assert_eq!(queued(&entry.hash), live, "queue on {}", entry.event_data);
            assert_eq!(found(deny, &entry.hash), live, "lookup on {}", entry.event_data);
        }

        store.append("adjudication", json!({"about_deny_hash": upper_deny, "upheld": true}), "lct:test").unwrap();
        assert!(!queued(&upper.hash), "(b) the full-hash ruling closes the uppercase prefix");
        let rows = store.appeal_rows_for_pointer(&upper_deny).unwrap();
        assert!(rows.iter().any(|e| e.hash == upper.hash), "(b) and the lookup still finds the appeal");
        assert!(rows.iter().any(|e| e.event_type == "adjudication"), "(b) and its ruling");
        // The ruling path's view is the same rule: the appeal it finds is the one it ruled.
        assert!(deny_refs_agree(&upper_ref, &upper_deny));
        // (c), SQL half: a lower-case prefix ruled under the full hash is closed in SQL.
        store.append("adjudication", json!({"about_deny_hash": eight_deny, "upheld": false}), "lct:test").unwrap();
        assert!(!queued(&eight.hash), "(c) a ruled lower-case legacy prefix is closed");
    }

    /// The one deny-reference rule, evaluated by Rust and by SQLite over the same pairs. Every
    /// reader of appeal identity goes through one of these two forms; if they ever drift, the
    /// queue and the ruling path disagree again (NOVA, #610 review).
    #[test]
    fn deny_ref_rule_is_one_rule_in_rust_and_sql() {
        let full = format!("abcdef0123{}", "4".repeat(54));
        let refs: Vec<String> = vec![
            full.clone(),
            full.to_ascii_uppercase(),
            full[..6].into(),
            full[..7].into(),
            full[..8].into(),
            full[..8].to_ascii_uppercase(),
            full[..12].into(),
            full[..63].into(),
            format!("{}5", &full[..63]),
            format!("{}0", full),
            "abcdeg01".into(),
            "hash-2".into(),
            "".into(),
            "ABCDEF01".into(),
            "abcdef01".into(),
        ];
        let conn = Connection::open_in_memory().unwrap();
        let agree_sql = format!("SELECT {}", deny_refs_agree_sql("?1", "?2"));
        let rulable_sql = format!("SELECT {}", deny_ref_rulable_sql("?1"));
        for a in &refs {
            let sql_rulable: bool = conn.query_row(&rulable_sql, params![a], |r| r.get(0)).unwrap();
            assert_eq!(sql_rulable, deny_ref_rulable(a), "rulable({a:?})");
            for b in &refs {
                let sql: bool = conn.query_row(&agree_sql, params![a, b], |r| r.get(0)).unwrap();
                assert_eq!(sql, deny_refs_agree(a, b), "agree({a:?}, {b:?})");
                assert_eq!(deny_refs_agree(a, b), deny_refs_agree(b, a), "symmetric");
            }
        }
        // The explicit limits, spelled out.
        assert!(deny_refs_agree(&full[..8], &full) && !deny_refs_agree(&full[..7], &full));
        assert!(deny_refs_agree(&full[..12].to_ascii_uppercase(), &full));
        assert!(deny_refs_agree("hash-2", "hash-2"), "exact equality is the canonical path");
        assert!(!deny_refs_agree("", ""));
        assert!(!deny_ref_rulable(&full[..7]) && deny_ref_rulable(&full[..8]));
    }

    /// NOVA's #610 ordering ask, pinned at the storage layer: the windowless appeal reads
    /// return rows oldest first, interleaved by position across both event types. The ruling
    /// path no longer depends on it (it picks by `chain_position`), but the member-facing
    /// readers (`tool_my_appeals`) still do.
    #[test]
    fn appeal_row_reads_are_chain_ordered() {
        let dir = TempDir::new().unwrap();
        let store = SqliteChainStore::open(&dir.path().join("w.db"), TEST_KEY).unwrap();
        let deny = "ab12cd34ef56ab12";
        for i in 0..3 {
            store.append("appeal", json!({"deny_hash": deny, "plugin_id": "kimi-code", "n": i}), "lct:test").unwrap();
            store.append("outcome", json!({"plugin_id": "kimi-code"}), "lct:test").unwrap();
            store.append("adjudication", json!({"about_deny_hash": deny, "subject_plugin_id": "kimi-code", "n": i}), "lct:test").unwrap();
        }
        for rows in [
            store.appeal_rows_for_pointer(deny).unwrap(),
            store.appeal_rows_for_member("kimi-code", 100).unwrap(),
        ] {
            assert_eq!(rows.len(), 6);
            let positions: Vec<u64> = rows.iter().map(|e| e.chain_position).collect();
            let mut sorted = positions.clone();
            sorted.sort_unstable();
            assert_eq!(positions, sorted, "appeal reads must be ascending by chain position");
            assert_eq!(rows[0].event_type, "appeal");
            assert_eq!(rows[1].event_type, "adjudication");
        }
    }

    /// A dashboard projection is allowed to be slow; it is not allowed to
    /// become part of governance-write finality. Hold a live SELECT snapshot
    /// open inside the projection callback and prove an append commits before
    /// that reader is released. A second connection without WAL fails this
    /// control at commit; one shared connection mutex fails before the write can
    /// begin.
    #[test]
    fn scan_recent_snapshot_does_not_block_append() {
        let dir = TempDir::new().unwrap();
        let store = std::sync::Arc::new(
            SqliteChainStore::open(dir.path().join("w.db"), TEST_KEY).unwrap(),
        );
        let signer = "lct:web4:hestia:sovereign:test";
        store
            .append("seed", json!({"n": 1}), signer)
            .unwrap();

        let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(0);
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel(0);
        let reader_store = store.clone();
        let reader = std::thread::spawn(move || {
            reader_store
                .scan_recent(None, None, 1, |row| {
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Some(row.chain_position)
                })
                .unwrap()
        });
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("reader reached a live SQLite row");

        let (appended_tx, appended_rx) = std::sync::mpsc::sync_channel(0);
        let writer_store = store.clone();
        let writer = std::thread::spawn(move || {
            let result = writer_store.append("concurrent", json!({"n": 2}), signer);
            appended_tx.send(result).unwrap();
        });
        let append_while_reader_is_live =
            appended_rx.recv_timeout(std::time::Duration::from_secs(2));

        // Always release and join before asserting, so a broken implementation
        // fails rather than leaving a permanently blocked test thread behind.
        release_tx.send(()).unwrap();
        assert_eq!(reader.join().unwrap(), vec![0]);
        writer.join().unwrap();
        append_while_reader_is_live
            .expect("a display snapshot must not delay a witness append")
            .expect("concurrent witness append succeeds");
        assert_eq!(store.len().unwrap(), 2);
    }

    #[test]
    fn online_backup_never_creates_a_missing_source() {
        let dir = TempDir::new().unwrap();
        let source_path = dir.path().join("missing.db");
        let snapshot_path = dir.path().join("snapshot.db");

        let result = SqliteChainStore::backup_encrypted(&source_path, &snapshot_path, TEST_KEY);
        assert!(!source_path.exists(), "a read-only snapshot must not create its source");
        assert!(result.is_err(), "a missing source must not produce an empty snapshot");
    }

    #[test]
    fn snapshot_staging_directory_is_owner_only_and_removed_on_drop() {
        let parent = TempDir::new().unwrap();
        let staging = snapshot_staging_dir(parent.path()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(staging.path()).unwrap().permissions().mode() & 0o077, 0);
        }
        let owned = staging.path().to_path_buf();
        drop(staging);
        assert!(!owned.exists());
    }

    #[test]
    fn missing_backup_source_does_not_remove_existing_destination() {
        let dir = TempDir::new().unwrap();
        let source_path = dir.path().join("missing.db");
        let snapshot_path = dir.path().join("existing.db");
        std::fs::write(&snapshot_path, b"keep existing destination").unwrap();
        let result = SqliteChainStore::backup_encrypted(&source_path, &snapshot_path, TEST_KEY);
        assert!(result.is_err());
        assert!(!source_path.exists());
        assert_eq!(std::fs::read(&snapshot_path).unwrap(), b"keep existing destination");
    }

    #[test]
    fn failed_backup_with_wrong_key_preserves_existing_destination() {
        let dir = TempDir::new().unwrap();
        let source_path = dir.path().join("source.db");
        let snapshot_path = dir.path().join("existing.db");
        let store = SqliteChainStore::open(&source_path, TEST_KEY).unwrap();
        store.append("synthetic", json!({"n": 1}), "test-signer").unwrap();
        drop(store);
        std::fs::write(&snapshot_path, b"keep existing destination").unwrap();

        let result = SqliteChainStore::backup_encrypted(&source_path, &snapshot_path, [9u8; 32]);
        assert!(result.is_err(), "the wrong key must fail the backup");
        assert_eq!(std::fs::read(&snapshot_path).unwrap(), b"keep existing destination",
                   "a failed backup must not replace its destination");
        assert!(std::fs::read_dir(dir.path()).unwrap().all(|entry| {
            !entry.unwrap().file_name().to_string_lossy().starts_with(".hestia-snapshot-")
        }), "a failed backup must clean up its staging directory");
    }

    #[test]
    fn successful_backup_creates_fresh_destination() {
        let dir = TempDir::new().unwrap();
        let source_path = dir.path().join("source.db");
        let snapshot_path = dir.path().join("existing.db");
        let store = SqliteChainStore::open(&source_path, TEST_KEY).unwrap();
        store.append("synthetic", json!({"n": 1}), "test-signer").unwrap();
        SqliteChainStore::backup_encrypted(&source_path, &snapshot_path, TEST_KEY).unwrap();
        let snapshot = SqliteChainStore::open(&snapshot_path, TEST_KEY).unwrap();
        assert_eq!(snapshot.read_recent(10).unwrap()[0].event_type, "synthetic");
        assert!(std::fs::read_dir(dir.path()).unwrap().all(|entry| {
            !entry.unwrap().file_name().to_string_lossy().starts_with(".hestia-snapshot-")
        }), "a successful backup must clean up its staging directory");
    }

    #[test]
    fn backup_never_replaces_an_existing_destination() {
        let dir = TempDir::new().unwrap();
        let source_path = dir.path().join("source.db");
        let destination_path = dir.path().join("destination.db");
        let source = SqliteChainStore::open(&source_path, TEST_KEY).unwrap();
        source.append("synthetic", json!({"n": 1}), "test-signer").unwrap();
        std::fs::write(&destination_path, b"old snapshot").unwrap();
        let error = SqliteChainStore::backup_encrypted(&source_path, &destination_path, TEST_KEY).unwrap_err();
        assert!(format!("{error:#}").contains("REFUSED"));
        assert!(error.downcast_ref::<SnapshotPublicationUnknown>().is_none());
        assert_eq!(std::fs::read(&destination_path).unwrap(), b"old snapshot");
    }

    #[test]
    fn wrong_key_does_not_create_a_fresh_destination() {
        let dir = TempDir::new().unwrap();
        let source_path = dir.path().join("source.db");
        let destination_path = dir.path().join("destination.db");
        let source = SqliteChainStore::open(&source_path, TEST_KEY).unwrap();
        source.append("synthetic", json!({"n": 1}), "test-signer").unwrap();
        drop(source);
        let error = SqliteChainStore::backup_encrypted(&source_path, &destination_path, [9u8; 32]).unwrap_err();
        assert!(error.downcast_ref::<SnapshotPublicationUnknown>().is_none());
        assert!(!destination_path.exists());
    }

    #[test]
    fn publish_error_during_concurrent_destination_creation_is_unknown() {
        let dir = TempDir::new().unwrap();
        let source_path = dir.path().join("source.db");
        let destination_path = dir.path().join("destination.db");
        let source = SqliteChainStore::open(&source_path, TEST_KEY).unwrap();
        source.append("synthetic", json!({"n": 1}), "test-signer").unwrap();
        let result = SqliteChainStore::backup_encrypted_with_hooks(
            &source_path, &destination_path, TEST_KEY, || {},
            || std::fs::write(&destination_path, b"concurrent destination").unwrap(),
            || Ok(()),
        );
        let error = result.unwrap_err();
        assert!(error.downcast_ref::<SnapshotPublicationUnknown>().is_some());
        assert_eq!(std::fs::read(&destination_path).unwrap(), b"concurrent destination");
    }

    #[test]
    fn post_publish_error_is_unknown_even_when_snapshot_can_be_reopened() {
        let dir = TempDir::new().unwrap();
        let source_path = dir.path().join("source.db");
        let owned = tempfile::tempdir_in(dir.path()).unwrap();
        let destination_path = owned.path().join("destination.db");
        let source = SqliteChainStore::open(&source_path, TEST_KEY).unwrap();
        source.append("synthetic", json!({"n": 1}), "test-signer").unwrap();
        let result = SqliteChainStore::backup_encrypted_with_hooks(
            &source_path, &destination_path, TEST_KEY, || {}, || {},
            || Err(std::io::Error::other("synthetic post-publication failure")),
        );
        let error = retain_unknown_snapshot_directory(owned, result).unwrap_err();
        assert!(error.downcast_ref::<SnapshotPublicationUnknown>().is_some());
        assert!(format!("{error:#}").contains("retained for operator inspection"));
        let snapshot = SqliteChainStore::open(&destination_path, TEST_KEY).unwrap();
        assert_eq!(snapshot.read_recent(10).unwrap()[0].event_type, "synthetic");
    }

    #[test]
    fn unknown_retains_owned_directory_but_prepublication_error_cleans_it() {
        let root = TempDir::new().unwrap();
        let uncertain = tempfile::tempdir_in(root.path()).unwrap();
        let uncertain_path = uncertain.path().to_path_buf();
        std::fs::write(uncertain_path.join("snapshot"), b"synthetic").unwrap();
        let unknown = anyhow::Error::new(SnapshotPublicationUnknown {
            source: std::io::Error::other("synthetic"),
        }).context("outer context");
        let error = retain_unknown_snapshot_directory(uncertain, Err(unknown)).unwrap_err();
        assert!(error.downcast_ref::<SnapshotPublicationUnknown>().is_some());
        assert!(uncertain_path.join("snapshot").exists());
        assert!(format!("{error:#}").contains("retained for operator inspection"));
        assert!(format!("{error:#}").contains("A rerun is safe with a fresh private destination"));
        assert!(!format!("{error:#}").contains("do not retry"));

        let failed = tempfile::tempdir_in(root.path()).unwrap();
        let failed_path = failed.path().to_path_buf();
        let error = retain_unknown_snapshot_directory(failed, Err(anyhow::anyhow!("prepublication"))).unwrap_err();
        assert!(error.downcast_ref::<SnapshotPublicationUnknown>().is_none());
        assert!(!failed_path.exists());
    }

    #[test]
    fn backup_refuses_an_orphaned_destination_sidecar() {
        for suffix in ["-wal", "-shm", "-journal"] {
            let dir = TempDir::new().unwrap();
            let source_path = dir.path().join("source.db");
            let destination_path = dir.path().join("destination.db");
            let store = SqliteChainStore::open(&source_path, TEST_KEY).unwrap();
            store.append("synthetic", json!({"n": 1}), "test-signer").unwrap();
            let sidecar = dir.path().join(format!("destination.db{suffix}"));
            std::fs::write(&sidecar, b"old sidecar").unwrap();
            assert!(SqliteChainStore::backup_encrypted(&source_path, &destination_path, TEST_KEY).is_err());
            assert!(!destination_path.exists());
            assert_eq!(std::fs::read(sidecar).unwrap(), b"old sidecar");
        }
    }

    #[test]
    fn backup_does_not_replace_destination_created_after_validation() {
        let dir = TempDir::new().unwrap();
        let source_path = dir.path().join("source.db");
        let destination_path = dir.path().join("destination.db");
        let source = SqliteChainStore::open(&source_path, TEST_KEY).unwrap();
        source.append("synthetic", json!({"n": 1}), "test-signer").unwrap();
        let result = SqliteChainStore::backup_encrypted_after_alias_check(
            &source_path, &destination_path, TEST_KEY,
            || std::fs::write(&destination_path, b"concurrent destination").unwrap(),
        );
        assert!(result.is_err());
        assert_eq!(std::fs::read(&destination_path).unwrap(), b"concurrent destination");
    }

    #[test]
    fn snapshot_refuses_to_replace_a_destination_with_an_open_writer() {
        let dir = TempDir::new().unwrap();
        let source_path = dir.path().join("source.db");
        let destination_path = dir.path().join("destination.db");
        let source = SqliteChainStore::open(&source_path, TEST_KEY).unwrap();
        source.append("source-event", json!({"n": 1}), "test-signer").unwrap();
        let destination = SqliteChainStore::open(&destination_path, TEST_KEY).unwrap();
        destination.append("destination-event", json!({"n": 2}), "test-signer").unwrap();

        let result = SqliteChainStore::backup_encrypted(&source_path, &destination_path, TEST_KEY);
        if result.is_ok() {
            if let Err(error) = SqliteChainStore::open(&destination_path, TEST_KEY) {
                panic!("snapshot reported success, but destination cannot be reopened: {error:#}");
            }
        }
        assert!(result.is_err(), "replacing an open SQLite database risks reusing its WAL: {result:?}");
        assert_eq!(destination.read_recent(10).unwrap()[0].event_type, "destination-event");
    }

    #[test]
    fn snapshot_source_removed_after_check_is_not_recreated() {
        let dir = TempDir::new().unwrap();
        let source_path = dir.path().join("source.db");
        let snapshot_path = dir.path().join("fresh.db");
        drop(SqliteChainStore::open(&source_path, TEST_KEY).unwrap());

        let result = SqliteChainStore::backup_encrypted_after_alias_check(
            &source_path, &snapshot_path, TEST_KEY,
            || std::fs::remove_file(&source_path).unwrap(),
        );

        assert!(!source_path.exists(), "a removed source must not be recreated");
        assert!(result.is_err(), "a removed source cannot produce a snapshot");
        assert!(!snapshot_path.exists(), "a removed source must not produce a destination");
    }

    #[test]
    fn snapshot_source_removed_after_check_preserves_destination() {
        let dir = TempDir::new().unwrap();
        let source_path = dir.path().join("source.db");
        let snapshot_path = dir.path().join("concurrent.db");
        drop(SqliteChainStore::open(&source_path, TEST_KEY).unwrap());

        let result = SqliteChainStore::backup_encrypted_after_alias_check(
            &source_path, &snapshot_path, TEST_KEY,
            || {
                std::fs::remove_file(&source_path).unwrap();
                std::fs::write(&snapshot_path, b"keep concurrent destination").unwrap();
            },
        );

        assert!(result.is_err(), "a removed source cannot produce a snapshot");
        assert_eq!(std::fs::read(&snapshot_path).unwrap(), b"keep concurrent destination");
    }

    #[test]
    fn online_backup_includes_wal_frames_and_stays_encrypted() {
        let dir = TempDir::new().unwrap();
        let source_path = dir.path().join("live.db");
        let snapshot_path = dir.path().join("snapshot.db");
        let store = SqliteChainStore::open(&source_path, TEST_KEY).unwrap();
        {
            let conn = store.conn.lock().unwrap();
            conn.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        }
        store
            .append(
                "committed-in-wal",
                json!({"visible": true}),
                "lct:web4:hestia:sovereign:test",
            )
            .unwrap();
        let wal_path = source_path.with_extension("db-wal");
        assert!(
            wal_path.metadata().map(|m| m.len() > 0).unwrap_or(false),
            "negative-control precondition: committed WAL frames exist"
        );

        SqliteChainStore::backup_encrypted(&source_path, &snapshot_path, TEST_KEY).unwrap();
        assert!(
            !is_plaintext_sqlite(&snapshot_path),
            "snapshot bytes remain encrypted at rest"
        );
        let snapshot = SqliteChainStore::open(&snapshot_path, TEST_KEY).unwrap();
        let rows = snapshot.read_recent(10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].event_type, "committed-in-wal");
        drop(snapshot);
        assert!(
            SqliteChainStore::open(&snapshot_path, [9u8; 32]).is_err(),
            "snapshot must require the original key"
        );
    }

    #[test]
    fn read_recent_by_types_selects_only_the_named_types() {
        let dir = TempDir::new().unwrap();
        let store = SqliteChainStore::open(&dir.path().join("w.db"), TEST_KEY).unwrap();
        let signer = "lct:web4:hestia:sovereign:test";
        store.append("outcome", json!({"success": true}), signer).unwrap();
        store.append("gate_escalation_opened", json!({"escalation_id": "a"}), signer).unwrap();
        store.append("outcome", json!({"success": true}), signer).unwrap();
        store.append("policy_edit", json!({"change": "set_preset"}), signer).unwrap();

        let got = store
            .read_recent_by_types(None, &["gate_escalation_opened", "policy_edit"], 100)
            .unwrap();
        assert_eq!(got.len(), 2, "member traffic must not reach the admin ledger");
        // Newest first — an operator opens the ledger to see what is waiting.
        assert_eq!(got[0].event_type, "policy_edit");
        assert_eq!(got[1].event_type, "gate_escalation_opened");
    }

    #[test]
    fn ungovern_recovery_read_is_exact_and_newest_first() {
        let dir = TempDir::new().unwrap();
        let store = SqliteChainStore::open(&dir.path().join("w.db"), TEST_KEY).unwrap();
        let signer = "lct:web4:hestia:sovereign:test";
        let types = ["agent_ungovern_intent", "agent_ungovern"];
        let intent = store
            .append("agent_ungovern_intent", json!({"agent": "kimi-code"}), signer)
            .unwrap();
        store.append("agent_ungovern_intent", json!({"agent": "codex"}), signer).unwrap();
        store.append("outcome", json!({"agent": "kimi-code"}), signer).unwrap();
        let got = store.read_latest_by_types_for_agent(&types, "kimi-code").unwrap().unwrap();
        assert_eq!(got.hash, intent.hash);
        store.append("agent_ungovern", json!({"agent": "kimi-code"}), signer).unwrap();
        let got = store.read_latest_by_types_for_agent(&types, "kimi-code").unwrap().unwrap();
        assert_eq!(got.event_type, "agent_ungovern");
        assert!(store.read_latest_by_types_for_agent(&[], "kimi-code").unwrap().is_none());
        assert!(store.read_latest_by_types_for_agent(&types, "nobody").unwrap().is_none());
    }

    /// An empty type list asks for NOTHING. Widening it to the whole chain would hand a caller
    /// every member act under a query that requested none — the silent-widening failure the
    /// ledger's status filter refuses for the same reason.
    #[test]
    fn read_recent_by_types_with_no_types_returns_nothing_not_everything() {
        let dir = TempDir::new().unwrap();
        let store = SqliteChainStore::open(&dir.path().join("w.db"), TEST_KEY).unwrap();
        store
            .append("outcome", json!({"success": true}), "lct:web4:hestia:sovereign:test")
            .unwrap();
        assert!(store.read_recent_by_types(None, &[], 100).unwrap().is_empty());
    }

    #[test]
    fn read_recent_by_types_honours_the_time_cutoff() {
        let dir = TempDir::new().unwrap();
        let store = SqliteChainStore::open(&dir.path().join("w.db"), TEST_KEY).unwrap();
        let signer = "lct:web4:hestia:sovereign:test";
        store.append("policy_edit", json!({"change": "a"}), signer).unwrap();
        // A cutoff in the future excludes everything already written; the past includes it. This
        // proves the cutoff is bound and applied, not accepted and ignored.
        let future = (chrono::Utc::now() + chrono::Duration::days(1)).to_rfc3339();
        let past = (chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339();
        assert!(store.read_recent_by_types(Some(&future), &["policy_edit"], 100).unwrap().is_empty());
        assert_eq!(store.read_recent_by_types(Some(&past), &["policy_edit"], 100).unwrap().len(), 1);
    }

    #[test]
    fn append_and_read_round_trip() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("w.db");
        let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        let signer = "lct:web4:hestia:sovereign:test";

        let e1 = store
            .append("session_started", json!({"plugin": "a"}), signer)
            .unwrap();
        let e2 = store
            .append("outcome", json!({"success": true}), signer)
            .unwrap();
        let e3 = store
            .append("outcome", json!({"success": false}), signer)
            .unwrap();

        assert_eq!(e1.prev_hash, GENESIS_PREV_HASH);
        assert_eq!(e2.prev_hash, e1.hash);
        assert_eq!(e3.prev_hash, e2.hash);
        assert_eq!(e1.chain_position, 0);
        assert_eq!(e3.chain_position, 2);

        let recent = store.read_recent(10).unwrap();
        assert_eq!(recent.len(), 3);
        assert_eq!(recent[0].chain_position, 2);
        assert_eq!(recent[2].chain_position, 0);

        let since = store.read_since(0, 10).unwrap();
        assert_eq!(since.len(), 2);
        assert_eq!(since[0].chain_position, 1);
    }

    #[test]
    fn survives_reopen() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("w.db");
        let signer = "lct:web4:hestia:sovereign:test";

        {
            let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
            store
                .append("session_started", json!({"k": 1}), signer)
                .unwrap();
            store
                .append("outcome", json!({"success": true}), signer)
                .unwrap();
        }
        // Drop and reopen.
        let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        assert_eq!(store.len().unwrap(), 2);
        let entries = store.read_recent(10).unwrap();
        assert_eq!(entries[0].event_type, "outcome");
        assert_eq!(entries[1].event_type, "session_started");
        // Hash linkage holds across reopen.
        assert_eq!(entries[0].prev_hash, entries[1].hash);
    }

    #[test]
    fn verify_integrity_on_clean_chain_returns_length() {
        let dir = TempDir::new().unwrap();
        let store = SqliteChainStore::open(dir.path().join("w.db"), TEST_KEY).unwrap();
        let signer = "lct:web4:hestia:sovereign:test";
        for i in 0..5 {
            store.append("evt", json!({"i": i}), signer).unwrap();
        }
        assert_eq!(store.verify_integrity().unwrap(), 5);
    }

    #[test]
    fn verify_integrity_detects_tampering() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("w.db");
        let signer = "lct:web4:hestia:sovereign:test";
        {
            let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
            store.append("evt", json!({"a": 1}), signer).unwrap();
            store.append("evt", json!({"a": 2}), signer).unwrap();
        }
        // Tamper with event_data at chain_position 0.
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "key", hex::encode(TEST_KEY))
            .unwrap();
        conn.execute(
            "UPDATE chain_entries SET event_data = ?1 WHERE chain_position = 0",
            params![r#"{"a": 99}"#],
        )
        .unwrap();
        drop(conn);

        let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        let err = store.verify_integrity().unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("integrity broken"), "got: {msg}");
    }

    // ------------------------------------------------------------ B2 signed witness (#339)

    fn witness(seed: u8) -> Arc<ChainWitnessSigner> {
        let kp = KeyPair::from_secret_bytes(&[seed; 32]);
        let lct = web4_core::derive_lct_id(&kp.verifying_key());
        Arc::new(
            ChainWitnessSigner::new(kp, &lct)
                .unwrap()
                .with_signer_alias("lct:web4:hestia:sovereign:phase1-placeholder"),
        )
    }

    fn raw(path: &Path) -> Connection {
        let conn = Connection::open(path).unwrap();
        conn.pragma_update(None, "key", hex::encode(TEST_KEY)).unwrap();
        conn
    }

    fn signed_store(dir: &TempDir) -> (PathBuf, SqliteChainStore, Arc<ChainWitnessSigner>) {
        let path = dir.path().join("w.db");
        let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        let w = witness(1);
        store.install_witness_signer(w.clone()).unwrap();
        (path, store, w)
    }

    /// A witness LCT that is not derived from the key is refused at construction.
    #[test]
    fn a_witness_lct_must_derive_from_its_key() {
        let kp = KeyPair::from_secret_bytes(&[1; 32]);
        assert!(ChainWitnessSigner::new(kp, "lct:web4:mb32:bnotmine").is_err());
    }

    /// #339 test 1: a signed row passes link integrity AND signature authenticity, and the
    /// sovereign's placeholder anchor is recorded as the witness's real LCT.
    #[test]
    fn signed_rows_pass_both_predicates_and_name_the_real_lct() {
        let dir = TempDir::new().unwrap();
        let (_path, store, w) = signed_store(&dir);
        w.set_policy_generation("policy:sha256:abc");
        let e0 = store
            .append("evt", json!({"i": 0}), "lct:web4:hestia:sovereign:phase1-placeholder")
            .unwrap();
        let e1 = store.append("evt", json!({"i": 1}), "lct:web4:mb32:brouter").unwrap();
        assert_eq!(e0.signer_lct, w.witness_lct(), "the anchor alias is stored as the real LCT");
        assert_eq!(e1.signer_lct, "lct:web4:mb32:brouter", "other signers are left as named");
        assert_eq!(store.verify_integrity().unwrap(), 2, "legacy link hash is unchanged");

        let v = store.verify_chain().unwrap();
        assert!(v.link_intact() && v.signatures_authentic(), "{v:?}");
        assert_eq!((v.length, v.signed_valid, v.legacy_unsigned), (2, 2, 0));
        assert_eq!(v.chain_id.as_deref(), Some(chain_id_for_genesis(&e0.hash).as_str()));
        assert_eq!(v.witnesses[w.public_key_hex()].rows, 2);
        let rec = store.signature_for(1).unwrap().unwrap();
        assert_eq!(rec.policy_generation, "policy:sha256:abc");
        assert_eq!(rec.row_hash, e1.hash);
        assert_eq!(store.signed_from().unwrap(), Some(0));
    }

    fn tamper(path: &Path, sql: &str) {
        raw(path).execute_batch(sql).unwrap();
    }

    fn failure_states(store: &SqliteChainStore) -> Vec<(u64, SignatureState)> {
        store.verify_chain().unwrap().failures.iter().map(|f| (f.chain_position, f.state)).collect()
    }

    /// #339 test 2 — the regression this issue exists for: rewriting ONLY `signer_lct` leaves
    /// the legacy hash valid, and the signature must fail.
    #[test]
    fn rewriting_signer_lct_breaks_the_signature_but_not_the_link() {
        let dir = TempDir::new().unwrap();
        let (path, store, _w) = signed_store(&dir);
        store.append("evt", json!({"i": 0}), "lct:a").unwrap();
        store.append("evt", json!({"i": 1}), "lct:a").unwrap();
        tamper(&path, "UPDATE chain_entries SET signer_lct = 'lct:forged' WHERE chain_position = 1");
        let v = store.verify_chain().unwrap();
        assert!(v.link_intact(), "the legacy hash does not cover signer_lct");
        assert!(!v.signatures_authentic());
        assert_eq!(failure_states(&store), vec![(1, SignatureState::Invalid)]);
    }

    /// #339 test 3: moving a signed row to another coordinate fails its signature. Moving the
    /// tail row (and its signature) to position 7 keeps prev-hash order intact, so only the
    /// signature can see it.
    #[test]
    fn rewriting_chain_position_breaks_the_signature() {
        let dir = TempDir::new().unwrap();
        let (path, store, _w) = signed_store(&dir);
        store.append("evt", json!({"i": 0}), "lct:a").unwrap();
        store.append("evt", json!({"i": 1}), "lct:a").unwrap();
        tamper(
            &path,
            "UPDATE chain_entries SET chain_position = 7 WHERE chain_position = 1;
             UPDATE chain_signatures SET chain_position = 7 WHERE chain_position = 1;",
        );
        let v = store.verify_chain().unwrap();
        assert!(v.link_intact(), "order is unchanged, so the link walk passes");
        assert_eq!(failure_states(&store), vec![(7, SignatureState::Invalid)]);
    }

    /// #339 test 4: an event_data edit fails link integrity, and the signature (whose row_hash
    /// field is the stored hash) is reported on the same walk rather than hidden behind it.
    #[test]
    fn rewriting_event_data_breaks_the_link() {
        let dir = TempDir::new().unwrap();
        let (path, store, _w) = signed_store(&dir);
        store.append("evt", json!({"i": 0}), "lct:a").unwrap();
        tamper(&path, r#"UPDATE chain_entries SET event_data = '{"i":99}' WHERE chain_position = 0"#);
        let v = store.verify_chain().unwrap();
        assert!(!v.link_intact());
        assert!(v.link_break.as_deref().unwrap().contains("hash mismatch"));
    }

    /// #339 test 5: a signed row carried into a different chain fails — its envelope bound the
    /// genesis-derived id of the chain it was signed in.
    #[test]
    fn a_signed_row_moved_to_another_chain_fails() {
        let dir = TempDir::new().unwrap();
        let (_p, a, _w) = signed_store(&dir);
        a.append("evt", json!({"chain": "a"}), "lct:a").unwrap();
        let row = a.append("evt", json!({"i": 1}), "lct:a").unwrap();
        let rec = a.signature_for(1).unwrap().unwrap();
        let other_chain = chain_id_for_genesis(&"f".repeat(64));
        assert!(verify_row_signature(&a.chain_id().unwrap(), 1, &row.hash, "lct:a", &rec).is_ok());
        assert!(verify_row_signature(&other_chain, 1, &row.hash, "lct:a", &rec).is_err());
        // Even if the record is relabelled to claim the other chain, the signature fails.
        let relabelled = ChainSignatureRecord { chain_id: other_chain.clone(), ..rec };
        let err = verify_row_signature(&other_chain, 1, &row.hash, "lct:a", &relabelled).unwrap_err();
        assert!(err.contains("Ed25519"), "{err}");
    }

    /// #339 test 6: key rotation. Rows keep verifying under the key they carry; a witness key
    /// swapped into a record (or a key that does not derive the claimed LCT) fails.
    #[test]
    fn rotation_keeps_old_rows_and_key_mismatch_is_detected() {
        let dir = TempDir::new().unwrap();
        let (path, store, w1) = signed_store(&dir);
        store.append("evt", json!({"i": 0}), "lct:a").unwrap();
        let w2 = witness(2);
        store.install_witness_signer(w2.clone()).unwrap();
        store.append("evt", json!({"i": 1}), "lct:a").unwrap();
        let v = store.verify_chain().unwrap();
        assert!(v.signatures_authentic(), "{v:?}");
        assert_eq!(v.witnesses.len(), 2);
        assert_eq!(v.witnesses[w1.public_key_hex()].last_position, 0);
        assert_eq!(v.witnesses[w2.public_key_hex()].first_position, 1);

        // Swap row 1's key for w1's: the key no longer derives the claimed witness LCT.
        tamper(&path, &format!(
            "UPDATE chain_signatures SET witness_public_key = '{}' WHERE chain_position = 1",
            w1.public_key_hex()));
        let f = store.verify_chain().unwrap().failures;
        assert!(f[0].reason.contains("not derived"), "{f:?}");
        // Swap key AND LCT consistently: the signature was made by w2, so it fails.
        tamper(&path, &format!(
            "UPDATE chain_signatures SET witness_lct = '{}' WHERE chain_position = 1",
            w1.witness_lct()));
        let f = store.verify_chain().unwrap().failures;
        assert!(f[0].reason.contains("Ed25519"), "{f:?}");
    }

    /// #339 test 7: an unsigned historical chain stays readable as legacy_unsigned with its
    /// hashes unchanged. Installing a witness does NOT activate it (#1322 review): appends stay
    /// unsigned and no boundary is written. Only the explicit activation starts signing, at the
    /// next append.
    #[test]
    fn legacy_rows_stay_legacy_and_signing_begins_after_them() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("w.db");
        let legacy: Vec<String> = {
            let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
            (0..3).map(|i| store.append("evt", json!({"i": i}), "lct:old").unwrap().hash).collect()
        };
        let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        let v = store.verify_chain().unwrap();
        assert_eq!((v.legacy_unsigned, v.signed_valid), (3, 0));
        assert!(v.link_intact() && v.signatures_authentic());
        assert_eq!(store.install_witness_signer(witness(1)).unwrap(), WitnessInstall::LegacyDeferred);
        assert!(store.witness_signer().is_none(), "a legacy chain is not activated by install");
        store.append("evt", json!({"i": 3}), "lct:new").unwrap();
        assert_eq!(store.signed_from().unwrap(), None, "no boundary was established");
        let v = store.verify_chain().unwrap();
        assert_eq!((v.legacy_unsigned, v.signed_valid, v.recorded_signed_from), (4, 0, None));

        store.activate_signing_on_legacy_chain(witness(1)).unwrap();
        store.append("evt", json!({"i": 4}), "lct:new").unwrap();
        let v = store.verify_chain().unwrap();
        assert_eq!((v.legacy_unsigned, v.signed_valid, v.first_signed_position), (4, 1, Some(4)));
        assert_eq!(v.recorded_signed_from, Some(4));
        assert!(v.signatures_authentic(), "{v:?}");
        let now: Vec<String> = store.read_from(0, 3).unwrap().into_iter().map(|e| e.hash).collect();
        assert_eq!(now, legacy, "no historical row was rewritten");
        assert_eq!(store.chain_id(), Some(chain_id_for_genesis(&legacy[0])));
    }

    // ---------------------------------------------- the operator path for the legacy activation

    /// Every persisted fact of the chain database, as text: a refused act must leave this equal.
    fn dump(path: &Path) -> String {
        let conn = raw(path);
        let mut out = String::new();
        for sql in [
            "SELECT chain_position, hash, prev_hash, event_type, event_data, signer_lct, timestamp \
               FROM chain_entries ORDER BY chain_position",
            "SELECT chain_position, row_hash, signature_version, chain_id, witness_lct, \
                    witness_public_key, policy_generation, signature \
               FROM chain_signatures ORDER BY chain_position",
            "SELECT key, value FROM chain_meta ORDER BY key",
            "SELECT event_key, chain_position, entry_hash FROM chain_event_keys ORDER BY event_key",
            "SELECT chain_position, plugin_id FROM chain_subjects ORDER BY chain_position, plugin_id",
        ] {
            let mut stmt = conn.prepare(sql).unwrap();
            let cols = stmt.column_count();
            let mut rows = stmt.query([]).unwrap();
            while let Some(row) = rows.next().unwrap() {
                for i in 0..cols {
                    let v: rusqlite::types::Value = row.get(i).unwrap();
                    out.push_str(&format!("{v:?}|"));
                }
                out.push('\n');
            }
            out.push_str("--\n");
        }
        out
    }

    fn legacy_store(dir: &TempDir, rows: u64) -> (PathBuf, SqliteChainStore, Vec<String>) {
        let path = dir.path().join("w.db");
        let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        let hashes = (0..rows)
            .map(|i| store.append("evt", json!({"i": i}), "lct:old").unwrap().hash)
            .collect();
        (path, store, hashes)
    }

    fn activate(
        store: &SqliteChainStore,
        w: Arc<ChainWitnessSigner>,
        chain_id: &str,
        min_prefix_len: u64,
    ) -> Result<(ChainEntry, LegacyActivationEvidence)> {
        store.activate_signing_with_record(
            w,
            chain_id,
            min_prefix_len,
            "chain_signing_activated",
            "lct:web4:hestia:sovereign:phase1-placeholder",
            &|evidence| Ok(json!({"evidence": evidence})),
        )
    }

    fn refusal(r: Result<(ChainEntry, LegacyActivationEvidence)>) -> LegacyActivationRefusal {
        r.unwrap_err().downcast::<LegacyActivationRefusal>().expect("a typed refusal")
    }

    /// The activation row is the first signed row: it records where the unsigned prefix ended,
    /// the boundary is its own position, and the prefix is untouched and still legacy_unsigned.
    #[test]
    fn the_activation_row_is_the_first_signed_row_and_records_the_prefix() {
        let dir = TempDir::new().unwrap();
        let (path, store, legacy) = legacy_store(&dir, 3);
        let w = witness(1);
        w.set_policy_generation("policy:sha256:abc");
        let chain_id = chain_id_for_genesis(&legacy[0]);
        assert_eq!(store.install_witness_signer(w.clone()).unwrap(), WitnessInstall::LegacyDeferred);

        let (row, evidence) = activate(&store, w.clone(), &chain_id, 3).unwrap();
        assert_eq!(row.chain_position, 3);
        assert_eq!(row.prev_hash, legacy[2]);
        assert_eq!(row.signer_lct, w.witness_lct(), "the anchor alias is stored as the real LCT");
        assert_eq!(
            evidence,
            LegacyActivationEvidence {
                chain_id: chain_id.clone(),
                prefix_len: 3,
                last_unsigned_position: 2,
                last_unsigned_hash: legacy[2].clone(),
                signed_from_position: 3,
                witness_lct: w.witness_lct().to_string(),
                witness_public_key: w.public_key_hex().to_string(),
                policy_generation: "policy:sha256:abc".into(),
            }
        );
        assert_eq!(row.event_data["evidence"], serde_json::to_value(&evidence).unwrap());
        assert_eq!(store.signed_from().unwrap(), Some(3));
        let rec = store.signature_for(3).unwrap().unwrap();
        assert_eq!((rec.row_hash.as_str(), rec.policy_generation.as_str()), (row.hash.as_str(), "policy:sha256:abc"));
        assert!(store.signature_for(2).unwrap().is_none());
        assert_eq!(store.len().unwrap(), 4, "the cached length counts the activation row");

        // The handle signs from here on without any further act.
        store.append("evt", json!({"i": 4}), "lct:new").unwrap();
        let v = store.verify_chain().unwrap();
        assert!(v.link_intact() && v.signatures_authentic(), "{v:?}");
        assert_eq!((v.length, v.legacy_unsigned, v.signed_valid), (5, 3, 2));
        assert_eq!((v.first_signed_position, v.recorded_signed_from), (Some(3), Some(3)));
        let now: Vec<String> = store.read_from(0, 3).unwrap().into_iter().map(|e| e.hash).collect();
        assert_eq!(now, legacy, "no historical row was rewritten");

        // A restart finds an already-signed chain and keeps signing.
        drop(store);
        let again = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        assert_eq!(again.install_witness_signer(witness(1)).unwrap(), WitnessInstall::AlreadySigned);
        again.append("evt", json!({"i": 5}), "lct:new").unwrap();
        let v = again.verify_chain().unwrap();
        assert!(v.link_intact() && v.signatures_authentic(), "{v:?}");
        assert_eq!((v.length, v.legacy_unsigned, v.signed_valid), (6, 3, 3));
    }

    /// Refused on a signed chain, an empty chain, the wrong chain and a shorter chain than the
    /// one decided on. Each refusal leaves every table as it was and installs no signer.
    #[test]
    fn a_refused_activation_changes_nothing() {
        // Already signed, by a previous activation.
        let dir = TempDir::new().unwrap();
        let (path, store, legacy) = legacy_store(&dir, 2);
        let chain_id = chain_id_for_genesis(&legacy[0]);
        activate(&store, witness(1), &chain_id, 2).unwrap();
        let before = dump(&path);
        assert_eq!(
            refusal(activate(&store, witness(2), &chain_id, 0)),
            LegacyActivationRefusal::AlreadySigned { signed_from: 2 }
        );
        assert_eq!(dump(&path), before);
        assert_eq!(store.witness_signer().unwrap().witness_lct(), witness(1).witness_lct());

        // Signed from genesis: never legacy.
        let dir = TempDir::new().unwrap();
        let (path, store, _w) = signed_store(&dir);
        let e0 = store.append("evt", json!({"i": 0}), "lct:a").unwrap();
        let before = dump(&path);
        assert_eq!(
            refusal(activate(&store, witness(1), &chain_id_for_genesis(&e0.hash), 0)),
            LegacyActivationRefusal::AlreadySigned { signed_from: 0 }
        );
        assert_eq!(dump(&path), before);

        // Empty.
        let dir = TempDir::new().unwrap();
        let (path, store, _) = legacy_store(&dir, 0);
        let before = dump(&path);
        assert_eq!(refusal(activate(&store, witness(1), "hestia-chain:any", 0)), LegacyActivationRefusal::EmptyChain);
        assert_eq!(dump(&path), before);
        assert!(store.witness_signer().is_none());
        assert_eq!(store.len().unwrap(), 0);

        // Another chain, then a chain shorter than the one decided on.
        let dir = TempDir::new().unwrap();
        let (path, store, legacy) = legacy_store(&dir, 2);
        let chain_id = chain_id_for_genesis(&legacy[0]);
        let before = dump(&path);
        assert!(matches!(
            refusal(activate(&store, witness(1), "hestia-chain:other", 2)),
            LegacyActivationRefusal::ChainIdMismatch { .. }
        ));
        assert_eq!(
            refusal(activate(&store, witness(1), &chain_id, 3)),
            LegacyActivationRefusal::PrefixShorter { min_prefix_len: 3, found: 2 }
        );
        assert_eq!(dump(&path), before);
        assert!(store.witness_signer().is_none());
        assert_eq!((store.len().unwrap(), store.signed_from().unwrap()), (2, None));
        // Still a legacy chain: an unsigned append works and nothing was activated.
        store.append("evt", json!({"i": 2}), "lct:old").unwrap();
        assert_eq!(store.verify_chain().unwrap().legacy_unsigned, 3);
    }

    /// A failure after the checks (the record cannot be built, or the signature insert aborts)
    /// rolls the whole act back: no row, no boundary, no alias record, no signer.
    #[test]
    fn a_failed_activation_rolls_back_and_installs_no_signer() {
        let dir = TempDir::new().unwrap();
        let (path, store, legacy) = legacy_store(&dir, 2);
        let chain_id = chain_id_for_genesis(&legacy[0]);
        let before = dump(&path);
        let err = store
            .activate_signing_with_record(witness(1), &chain_id, 2, "chain_signing_activated", "lct:a",
                &|_| anyhow::bail!("no record"))
            .unwrap_err();
        assert!(err.to_string().contains("no record"), "{err:#}");
        assert_eq!(dump(&path), before);

        tamper(&path, "CREATE TRIGGER no_sig BEFORE INSERT ON chain_signatures \
                       BEGIN SELECT RAISE(ABORT, 'signature refused'); END;");
        assert!(activate(&store, witness(1), &chain_id, 2).is_err());
        tamper(&path, "DROP TRIGGER no_sig");
        assert_eq!(dump(&path), before);
        assert!(store.witness_signer().is_none());
        assert_eq!((store.len().unwrap(), store.signed_from().unwrap()), (2, None));
    }

    /// The exported segment across the boundary verifies offline with the same shape.
    #[test]
    fn a_segment_across_the_activation_boundary_reports_prefix_and_suffix() {
        let dir = TempDir::new().unwrap();
        let (_path, store, legacy) = legacy_store(&dir, 2);
        let w = witness(1);
        let (row, _) = activate(&store, w.clone(), &chain_id_for_genesis(&legacy[0]), 2).unwrap();
        store.append("evt", json!({"i": 3}), "lct:new").unwrap();
        let segment = store.export_segment(0, 3, w.witness_lct()).unwrap();
        assert_eq!(segment.signed_from_position, Some(row.chain_position));
        let report = verify_chain_segment(&segment);
        assert_eq!((report.checked_entries, report.legacy_unsigned, report.signed_valid), (4, 2, 2));
        assert!(report.tampered.is_empty() && report.link_intact, "{report:?}");
    }

    /// The activation cannot happen by race either (#1322 review): a witness installed while the
    /// chain was empty must not start signing after another handle wrote unsigned rows, since
    /// that would record a boundary after an unsigned prefix. Checked inside the append tx.
    #[test]
    fn a_witness_installed_on_an_empty_chain_does_not_activate_a_legacy_prefix() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("w.db");
        let signed = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        assert_eq!(signed.install_witness_signer(witness(1)).unwrap(), WitnessInstall::Fresh);
        let unsigned = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        unsigned.append("evt", json!({"i": 0}), "lct:old").unwrap();
        let err = signed.append("evt", json!({"i": 1}), "lct:new").unwrap_err();
        assert!(format!("{err}").contains("explicit legacy activation"), "{err}");
        let fresh = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        assert_eq!(fresh.len().unwrap(), 1, "the refused append left nothing behind");
        assert_eq!(fresh.signed_from().unwrap(), None);
        // Fresh and already-signed installs are unaffected.
        let dir2 = TempDir::new().unwrap();
        let (path2, store2, _w) = signed_store(&dir2);
        store2.append("evt", json!({"i": 0}), "lct:a").unwrap();
        drop(store2);
        let again = SqliteChainStore::open(&path2, TEST_KEY).unwrap();
        assert_eq!(again.install_witness_signer(witness(1)).unwrap(), WitnessInstall::AlreadySigned);
        again.append("evt", json!({"i": 1}), "lct:a").unwrap();
        assert!(again.verify_chain().unwrap().signatures_authentic());
    }

    /// Downgrade, two ways: a handle without the key refuses to append to a signed chain, and an
    /// unsigned row planted after a signed one (with a correct legacy hash, so the link walk
    /// passes) is reported as MissingAfterSigned. Stripping a mid-chain signature likewise.
    #[test]
    fn a_downgrade_to_unsigned_rows_is_refused_and_detected() {
        let dir = TempDir::new().unwrap();
        let (path, store, _w) = signed_store(&dir);
        let tail = store.append("evt", json!({"i": 0}), "lct:a").unwrap();
        store.append("evt", json!({"i": 1}), "lct:a").unwrap();
        drop(store);

        let unsigned = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        let err = unsigned.append("evt", json!({"i": 2}), "lct:a").unwrap_err();
        assert!(format!("{err}").contains("refuses an unsigned append"), "{err}");
        assert_eq!(unsigned.len().unwrap(), 2, "the refused append left nothing behind");

        // Plant a correctly-linked unsigned row at position 2.
        let last = unsigned.read_from(1, 1).unwrap().remove(0);
        let ts = Utc::now();
        let data = r#"{"i":2}"#;
        let h = compute_hash(&last.hash, &ts, "evt", data);
        raw(&path).execute(
            "INSERT INTO chain_entries VALUES (2, ?1, ?2, 'evt', ?3, 'lct:a', ?4)",
            params![h, last.hash, data, ts.to_rfc3339()],
        ).unwrap();
        let v = unsigned.verify_chain().unwrap();
        assert!(v.link_intact(), "{v:?}");
        assert_eq!(failure_states(&unsigned), vec![(2, SignatureState::MissingAfterSigned)]);

        // Strip the signature from the genesis row too: the meta record still says position 0.
        tamper(&path, "DELETE FROM chain_signatures WHERE chain_position = 0");
        let states = failure_states(&unsigned);
        assert!(states.contains(&(0, SignatureState::MissingAfterSigned)), "{states:?}");
        let _ = tail;
    }

    /// Losing only boundary metadata must not enable unsigned appends while signed rows
    /// still exist. The verifier already recognizes this evidence; append must do so too.
    #[test]
    fn missing_boundary_metadata_does_not_allow_unsigned_extension() {
        let dir = TempDir::new().unwrap();
        let (path, store, _w) = signed_store(&dir);
        store.append("evt", json!({"i": 0}), "lct:a").unwrap();
        drop(store);
        tamper(&path, "DELETE FROM chain_meta WHERE key = 'signed_from_position'");

        let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        let before = store.verify_chain().unwrap();
        assert_eq!(before.recorded_signed_from, None);
        assert_eq!(before.signed_valid, 1);
        // The record is written with the first signature, so its absence is reported.
        assert!(before.meta_mismatch.as_deref().is_some_and(|m| m.contains("no signed_from_position")));
        assert!(!before.signatures_authentic());
        // The predicate daemon startup and the CLI opener use sees the surviving signature.
        assert_eq!(store.signed_from().unwrap(), Some(0));
        let result = store.append("evt", json!({"i": 1}), "lct:a");
        let after = store.verify_chain().unwrap();
        assert!(result.is_err(), "unsigned append succeeded after metadata loss; verification: {after:?}");
        assert_eq!(store.len().unwrap(), 1, "refusal must leave no additional row");
    }

    /// The reverse loss: signature rows gone, record intact. The record alone still refuses.
    #[test]
    fn missing_signature_rows_with_a_boundary_record_still_refuse_unsigned_appends() {
        let dir = TempDir::new().unwrap();
        let (path, store, _w) = signed_store(&dir);
        store.append("evt", json!({"i": 0}), "lct:a").unwrap();
        drop(store);
        tamper(&path, "DELETE FROM chain_signatures");
        let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        assert_eq!(store.signed_from().unwrap(), Some(0));
        assert!(store.append("evt", json!({"i": 1}), "lct:a").is_err());
        assert_eq!(store.len().unwrap(), 1);
    }

    /// A malformed record is an error for every handle and every append, never "unsigned".
    #[test]
    fn malformed_boundary_metadata_refuses_every_append() {
        let dir = TempDir::new().unwrap();
        let (path, store, w) = signed_store(&dir);
        store.append("evt", json!({"i": 0}), "lct:a").unwrap();
        drop(store);
        tamper(&path, "UPDATE chain_meta SET value = 'zero' WHERE key = 'signed_from_position'");

        let unsigned = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        assert!(unsigned.signed_from().is_err());
        assert!(unsigned.append("evt", json!({"i": 1}), "lct:a").is_err());
        drop(unsigned);
        let signed = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        // Installing classifies the chain from the same boundary read, so it fails closed too
        // (daemon startup refuses); a signer installed by other means still cannot append.
        assert!(signed.install_witness_signer(w.clone()).is_err());
        signed.activate_signing_on_legacy_chain(w).unwrap();
        assert!(signed.append("evt", json!({"i": 1}), "lct:a").is_err());
        assert_eq!(signed.len().unwrap(), 1);
    }

    /// Record and signatures disagree: the earlier position wins, and the mismatch is reported.
    #[test]
    fn inconsistent_boundary_metadata_takes_the_earlier_position() {
        let dir = TempDir::new().unwrap();
        let (path, store, _w) = signed_store(&dir);
        store.append("evt", json!({"i": 0}), "lct:a").unwrap();
        store.append("evt", json!({"i": 1}), "lct:a").unwrap();
        drop(store);
        tamper(&path, "UPDATE chain_meta SET value = '5' WHERE key = 'signed_from_position'");
        let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        assert_eq!(store.signed_from().unwrap(), Some(0));
        assert!(store.verify_chain().unwrap().meta_mismatch.is_some());
        assert!(store.append("evt", json!({"i": 2}), "lct:a").is_err());
        assert_eq!(store.len().unwrap(), 2);
    }

    /// A signed append after the record was deleted must not write a new, later boundary:
    /// that would forge the record and erase the verifier's evidence of the deletion.
    #[test]
    fn a_signed_append_does_not_rewrite_a_deleted_boundary() {
        let dir = TempDir::new().unwrap();
        let (path, store, w) = signed_store(&dir);
        store.append("evt", json!({"i": 0}), "lct:a").unwrap();
        drop(store);
        tamper(&path, "DELETE FROM chain_meta WHERE key = 'signed_from_position'");
        let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        store.install_witness_signer(w).unwrap();
        store.append("evt", json!({"i": 1}), "lct:a").unwrap();
        let v = store.verify_chain().unwrap();
        assert_eq!((v.signed_valid, v.recorded_signed_from), (2, None));
        assert!(v.meta_mismatch.is_some());
        assert_eq!(store.signed_from().unwrap(), Some(0));
    }

    /// chain-verify uses a predictable temporary directory. If its parent is a symlink
    /// to the source directory, the snapshot helper must not unlink the source database.
    #[cfg(unix)]
    #[test]
    fn snapshot_parent_alias_must_not_replace_source_chain() {
        let dir = TempDir::new().unwrap();
        let source_dir = dir.path().join("source");
        std::fs::create_dir(&source_dir).unwrap();
        let source = source_dir.join("witness.db");
        let expected_hash = {
            let store = SqliteChainStore::open(&source, TEST_KEY).unwrap();
            store.append("evt", json!({"keep": true}), "lct:a").unwrap().hash
        };
        let alias = dir.path().join("snapshot-alias");
        std::os::unix::fs::symlink(&source_dir, &alias).unwrap();
        // Without the alias refusal the helper unlinks the source and then backs the recreated
        // file up onto itself, which never completes: bound the call so a regression FAILS.
        let (tx, rx) = std::sync::mpsc::channel();
        let (src, dst) = (source.clone(), alias.join("witness.db"));
        std::thread::spawn(move || {
            let _ = tx.send(SqliteChainStore::backup_encrypted(&src, dst, TEST_KEY));
        });
        let result = rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("snapshot through a parent alias hung: the source was likely unlinked");
        let preserved = raw(&source).query_row(
            "SELECT hash FROM chain_entries WHERE chain_position = 0", [],
            |row| row.get::<_, String>(0),
        );
        assert_eq!(preserved.ok().as_deref(), Some(expected_hash.as_str()),
            "snapshot replaced its source through a parent alias; backup result: {result:?}");
        assert!(result.is_err(), "aliased source/destination must be refused");
    }

    /// The same refusal for a symlinked destination file, a hard link, and the source's WAL.
    #[cfg(unix)]
    #[test]
    fn snapshot_refuses_file_symlink_hard_link_and_side_file_destinations() {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("witness.db");
        let expected_hash = {
            let store = SqliteChainStore::open(&source, TEST_KEY).unwrap();
            store.append("evt", json!({"keep": true}), "lct:a").unwrap().hash
        };
        let link = dir.path().join("link.db");
        std::os::unix::fs::symlink(&source, &link).unwrap();
        let hard = dir.path().join("hard.db");
        std::fs::hard_link(&source, &hard).unwrap();
        for dest in [link, hard, dir.path().join("witness.db-wal")] {
            let result = SqliteChainStore::backup_encrypted(&source, &dest, TEST_KEY);
            assert!(result.is_err(), "{} was accepted as a destination", dest.display());
        }
        let preserved: String = raw(&source)
            .query_row("SELECT hash FROM chain_entries WHERE chain_position = 0", [], |r| r.get(0))
            .unwrap();
        assert_eq!(preserved, expected_hash);
    }

    /// #339 test 8: reopen preserves signatures, chain id, and signed-from.
    #[test]
    fn reopen_preserves_signatures_and_chain_id() {
        let dir = TempDir::new().unwrap();
        let (path, store, w) = signed_store(&dir);
        store.append("evt", json!({"i": 0}), "lct:a").unwrap();
        let id = store.chain_id().unwrap();
        drop(store);
        let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        assert_eq!(store.chain_id(), Some(id.clone()));
        store.install_witness_signer(w).unwrap();
        store.append("evt", json!({"i": 1}), "lct:a").unwrap();
        let v = store.verify_chain().unwrap();
        assert_eq!(v.recorded_chain_id, Some(id));
        assert_eq!((v.signed_valid, v.recorded_signed_from), (2, Some(0)));
        assert!(v.signatures_authentic(), "{v:?}");
    }

    /// #339 test 9: the signature commits with its row or not at all. A failing signature
    /// insert rolls the row back, and the cached length does not move.
    #[test]
    fn a_failed_signature_insert_leaves_no_row_behind() {
        let dir = TempDir::new().unwrap();
        let (path, store, _w) = signed_store(&dir);
        store.append("evt", json!({"i": 0}), "lct:a").unwrap();
        tamper(&path, "CREATE TRIGGER no_sig BEFORE INSERT ON chain_signatures
                       BEGIN SELECT RAISE(ABORT, 'injected'); END;");
        assert!(store.append("evt", json!({"i": 1}), "lct:a").is_err());
        assert_eq!(store.len().unwrap(), 1);
        let n: i64 = raw(&path).query_row("SELECT COUNT(*) FROM chain_entries", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "the row must not commit without its signature");
        tamper(&path, "DROP TRIGGER no_sig;");
        store.append("evt", json!({"i": 1}), "lct:a").unwrap();
        assert!(store.verify_chain().unwrap().signatures_authentic());
    }

    /// An idempotent replay across the upgrade: a key first witnessed under the placeholder
    /// anchor replays cleanly once the signer maps that anchor to the real LCT.
    #[test]
    fn append_once_replay_treats_the_anchor_alias_as_the_same_signer() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("w.db");
        let anchor = "lct:web4:hestia:sovereign:phase1-placeholder";
        let first = {
            let s = SqliteChainStore::open(&path, TEST_KEY).unwrap();
            s.append_once("k1", "evt", json!({"n": 1}), anchor).unwrap().0
        };
        let s = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        s.activate_signing_on_legacy_chain(witness(1)).unwrap();
        let (again, inserted) = s.append_once("k1", "evt", json!({"n": 1}), anchor).unwrap();
        assert!(!inserted);
        assert_eq!(again.hash, first.hash);
    }

    /// Every key of an aliased append names the one row; a replay of the first key appends
    /// nothing; an alias bound elsewhere refuses the append whole.
    #[test]
    fn an_aliased_append_binds_every_key_to_one_row_or_none() {
        let dir = TempDir::new().unwrap();
        let s = SqliteChainStore::open(dir.path().join("w.db"), TEST_KEY).unwrap();
        let (row, inserted) = s
            .append_once_aliased("seq|0", &["key|a", "about|0"], "evt", json!({"n": 0}), "lct:a")
            .unwrap();
        assert!(inserted);
        for k in ["seq|0", "key|a", "about|0"] {
            assert_eq!(s.event_by_key(k).unwrap().unwrap().hash, row.hash, "{k}");
        }
        let (again, inserted) = s
            .append_once_aliased("seq|0", &["key|a", "about|0"], "evt", json!({"n": 0}), "lct:a")
            .unwrap();
        assert!(!inserted);
        assert_eq!(again.hash, row.hash);
        // A replay whose aliases do not all name the row is refused, and binds nothing:
        // an alias of another row, and a fresh alias that would be bound late.
        s.append_once_aliased("seq|9", &["key|z"], "evt", json!({"n": 9}), "lct:a").unwrap();
        for aliases in [["key|a", "key|z"], ["key|a", "about|7"]] {
            let err = s.append_once_aliased("seq|0", &aliases, "evt", json!({"n": 0}), "lct:a");
            assert!(err.is_err(), "replay with {aliases:?}");
        }
        assert!(s.event_by_key("about|7").unwrap().is_none(), "no alias bound by a replay");
        assert_eq!(s.len().unwrap(), 2);
        // One alias is taken, whichever it is: a new row under fresh other keys must not
        // land, and the fresh alias beside the taken one must not be left bound.
        for aliases in [["key|a", "about|1"], ["key|b", "about|0"]] {
            let err = s.append_once_aliased("seq|1", &aliases, "evt", json!({"n": 1}), "lct:a");
            assert!(err.is_err(), "{aliases:?}");
            assert_eq!(s.len().unwrap(), 2);
            for k in ["seq|1", "key|b", "about|1"] {
                assert!(s.event_by_key(k).unwrap().is_none(), "no half-bound row: {k}");
            }
        }
        // A key cannot repeat within one row, and an empty alias is refused.
        assert!(s.append_once_aliased("k", &["k"], "evt", json!({}), "lct:a").is_err());
        assert!(s.append_once_aliased("k", &["x", "x"], "evt", json!({}), "lct:a").is_err());
        assert!(s.append_once_aliased("k", &["x", " "], "evt", json!({}), "lct:a").is_err());
        assert_eq!(s.len().unwrap(), 2);
        // No aliases is a plain append_once.
        let (plain, inserted) = s.append_once_aliased("k", &[], "evt", json!({}), "lct:a").unwrap();
        assert!(inserted);
        assert_eq!(s.event_by_key("k").unwrap().unwrap().hash, plain.hash);
    }

    /// #339 test 10: a pinned signature from a fixed key over the wire golden fields. Ed25519 is
    /// deterministic, so this pins the "sign the preimage directly" choice end to end.
    #[test]
    fn the_chain_signature_golden_signature_is_pinned() {
        let kp = KeyPair::from_secret_bytes(&[0x42; 32]);
        let pre = signature_preimage(
            &format!("hestia-chain:{}", "1".repeat(64)),
            42,
            &"2".repeat(64),
            "lct:web4:mb32:bsigner",
            "lct:web4:mb32:bwitness",
            &"3".repeat(64),
            &format!("policy:sha256:{}", "4".repeat(64)),
        );
        assert_eq!(
            hex::encode(Sha256::digest(&pre)),
            "4264c2847d2326043dffd34d94946c1d334abddd1c9b9791caca69e12c6eab8d",
            "must equal hestia-wire's golden vector"
        );
        // Reproduced independently (Python `cryptography`, Ed25519 over the same bytes).
        assert_eq!(
            kp.sign(&pre).to_hex(),
            "dbfb719edc9ccc95830dd8cf0e37bff4bb05f700f099e73acb942ec6f176bbab\
             6eb7b9e9bb0b72c66fe933ccaa40b65df3e9ef1c9cf9992478a2f083d03d4a0c"
        );
    }

    fn smoke_segment(dir: &TempDir) -> ChainSegment {
        let (_path, store, witness) = signed_store(dir);
        witness.set_policy_generation("policy:sha256:segment-fixture");
        store.append("scope_granted", json!({"request_id": "scope-smoke", "path": "/fixture"}), witness.witness_lct()).unwrap();
        store.append("policy_allow", json!({"tool_name": "Read", "target": "/fixture"}), witness.witness_lct()).unwrap();
        store.append("policy_decision", json!({"decision": "deny", "rule_id": "mrh.path", "target": "/outside"}), witness.witness_lct()).unwrap();
        store.append("outcome", json!({"success": false, "target": "/outside"}), witness.witness_lct()).unwrap();
        store.export_segment(0, 3, "lct:web4:mb32:bsociety").unwrap()
    }

    fn anchor_for(segment: &ChainSegment) -> ChainSegmentTrustAnchor {
        ChainSegmentTrustAnchor {
            chain_id: Some(segment.chain_id.clone()),
            previous_hash: segment.previous_hash.clone(),
            end_hash: segment.entries.last().map(|e| e.hash.clone()),
            trusted_witness_keys: segment
                .signatures
                .iter()
                .map(|s| s.witness_public_key.clone())
                .collect(),
        }
    }

    #[test]
    fn a_signed_segment_round_trips_and_verifies_offline() {
        let dir = TempDir::new().unwrap();
        let segment = smoke_segment(&dir);
        let encoded = serde_json::to_string_pretty(&segment).unwrap();
        let decoded: ChainSegment = serde_json::from_str(&encoded).unwrap();
        let report = verify_chain_segment_with_anchor(&decoded, &anchor_for(&decoded));
        assert!(report.is_valid(), "{report:?}");
        assert_eq!((report.checked_entries, report.signed_valid, report.legacy_unsigned), (4, 4, 0));
        assert!(report.link_intact);
        assert_eq!(report.witnesses.values().map(|w| w.rows).sum::<u64>(), 4);
        assert!(report.limitations.iter().any(|s| s.contains("non-bypass")));
    }

    #[test]
    fn altered_segment_content_fails_and_names_the_entry() {
        let dir = TempDir::new().unwrap();
        let mut segment = smoke_segment(&dir);
        segment.entries[1].event_data["target"] = json!("/altered");
        segment.entries[1].event_data_json = serde_json::to_string(&segment.entries[1].event_data).unwrap();
        let report = verify_chain_segment(&segment);
        assert_eq!(report.status, ChainSegmentStatus::Tampered, "{report:?}");
        assert!(report.tampered.iter().any(|s| s.contains("position 1: hash mismatch")), "{report:?}");
    }

    #[test]
    fn swapped_segment_entries_fail_ordering() {
        let dir = TempDir::new().unwrap();
        let mut segment = smoke_segment(&dir);
        segment.entries.swap(1, 2);
        let report = verify_chain_segment(&segment);
        assert_eq!(report.status, ChainSegmentStatus::Tampered, "{report:?}");
        assert!(report.tampered.iter().any(|s| s.contains("ordering mismatch")), "{report:?}");
    }

    #[test]
    fn an_absent_signing_key_is_unverifiable_not_valid_or_tampered() {
        let dir = TempDir::new().unwrap();
        let mut segment = smoke_segment(&dir);
        segment.signatures[0].witness_public_key.clear();
        let report = verify_chain_segment(&segment);
        assert_eq!(report.status, ChainSegmentStatus::Unverifiable, "{report:?}");
        assert!(report.tampered.is_empty(), "{report:?}");
        assert!(report.unverifiable.iter().any(|s| s.contains("position 0: signing key is absent")));
    }

    #[test]
    fn a_missing_signature_or_anchor_is_unverifiable() {
        let dir = TempDir::new().unwrap();
        let (_path, store, witness) = signed_store(&dir);
        store.append("evt", json!({"i": 0}), witness.witness_lct()).unwrap();
        store.append("evt", json!({"i": 1}), witness.witness_lct()).unwrap();
        let mut missing = store.export_segment(0, 1, "lct:web4:mb32:bsociety").unwrap();
        missing.signatures.remove(0);
        let report = verify_chain_segment(&missing);
        assert_eq!(report.status, ChainSegmentStatus::Unverifiable, "{report:?}");
        assert!(report.unverifiable.iter().any(|s| s.contains("signature is absent")));

        let mut no_anchor = store.export_segment(1, 1, "lct:web4:mb32:bsociety").unwrap();
        no_anchor.previous_hash = None;
        let report = verify_chain_segment(&no_anchor);
        assert_eq!(report.status, ChainSegmentStatus::Unverifiable, "{report:?}");
        assert!(report.tampered.is_empty(), "{report:?}");
        assert!(report.unverifiable.iter().any(|s| s.contains("anchor hash is absent")));
    }

    #[test]
    fn a_non_genesis_segment_verifies_its_supplied_anchor() {
        let dir = TempDir::new().unwrap();
        let (_path, store, witness) = signed_store(&dir);
        for i in 0..3 {
            store.append("evt", json!({"i": i}), witness.witness_lct()).unwrap();
        }
        let segment = store.export_segment(1, 2, "lct:web4:mb32:bsociety").unwrap();
        let report = verify_chain_segment_with_anchor(&segment, &anchor_for(&segment));
        assert!(report.is_valid(), "{report:?}");
        assert!(report.limitations.iter().any(|s| s.contains("non-genesis")));
    }

    #[test]
    fn unanchored_self_consistency_is_not_authenticated_provenance() {
        let dir = TempDir::new().unwrap();
        let segment = smoke_segment(&dir);
        let report = verify_chain_segment(&segment);
        assert_eq!(report.status, ChainSegmentStatus::Unverifiable, "{report:?}");
        assert_eq!(report.provenance, ChainSegmentProvenance::Unanchored);
        assert!(!report.complete && !report.is_valid());
        assert!(report.limitations.iter().any(|s| s.contains("unanchored cryptographic self-consistency")));
        let anchored = verify_chain_segment_with_anchor(&segment, &anchor_for(&segment));
        assert!(anchored.is_valid(), "{anchored:?}");
        assert!(anchored.complete);
    }

    #[test]
    fn a_substituted_key_and_resigned_chain_is_not_the_original_witness() {
        let dir = TempDir::new().unwrap();
        let mut segment = smoke_segment(&dir);
        let original = anchor_for(&segment);
        let kp = KeyPair::generate();
        let public_key = hex::encode(kp.verifying_key().to_bytes());
        let witness_lct = web4_core::derive_lct_id(&kp.verifying_key());
        for rec in &mut segment.signatures {
            rec.witness_lct = witness_lct.clone();
            rec.witness_public_key = public_key.clone();
            let entry = &segment.entries[rec.chain_position as usize];
            let pre = signature_preimage(
                &segment.chain_id,
                rec.chain_position,
                &entry.hash,
                &entry.signer_lct,
                &rec.witness_lct,
                &rec.witness_public_key,
                &rec.policy_generation,
            );
            rec.signature = kp.sign(&pre).to_hex();
        }
        let report = verify_chain_segment_with_anchor(&segment, &original);
        assert_eq!(report.status, ChainSegmentStatus::Unverifiable, "{report:?}");
        assert!(!report.complete && !report.is_valid());
        assert!(report.unverifiable.iter().any(|s| s.contains("not externally trusted")));
        let substituted = verify_chain_segment_with_anchor(&segment, &anchor_for(&segment));
        assert!(substituted.is_valid(), "{substituted:?}");
    }

    #[test]
    fn non_genesis_omissions_and_anchor_mismatches_never_read_as_complete() {
        let dir = TempDir::new().unwrap();
        let (_path, store, witness) = signed_store(&dir);
        for i in 0..3 {
            store.append("evt", json!({"i": i}), witness.witness_lct()).unwrap();
        }
        let segment = store.export_segment(1, 2, "lct:web4:mb32:bsociety").unwrap();
        let mut missing = anchor_for(&segment);
        missing.previous_hash = None;
        let report = verify_chain_segment_with_anchor(&segment, &missing);
        assert_eq!(report.status, ChainSegmentStatus::Unverifiable, "{report:?}");
        assert!(!report.complete && !report.is_valid());

        let mut wrong_chain = anchor_for(&segment);
        wrong_chain.chain_id = Some("0".repeat(64));
        let report = verify_chain_segment_with_anchor(&segment, &wrong_chain);
        assert_eq!(report.status, ChainSegmentStatus::Unverifiable, "{report:?}");
        assert!(!report.complete && !report.is_valid());

        let anchor = anchor_for(&segment);
        let mut truncated = segment.clone();
        truncated.entries.pop();
        let report = verify_chain_segment_with_anchor(&truncated, &anchor);
        assert_eq!(report.status, ChainSegmentStatus::Tampered, "{report:?}");
        assert!(!report.complete && !report.is_valid());

        let mut headless = segment.clone();
        headless.entries.remove(0);
        let report = verify_chain_segment_with_anchor(&headless, &anchor);
        assert_eq!(report.status, ChainSegmentStatus::Tampered, "{report:?}");
        assert!(!report.complete && !report.is_valid());
    }

    #[test]
    fn pretty_event_data_cannot_substitute_for_different_raw_bytes() {
        let dir = TempDir::new().unwrap();
        let mut segment = smoke_segment(&dir);
        segment.entries[0].event_data["target"] = json!("/pretty-only-change");
        let report = verify_chain_segment_with_anchor(&segment, &anchor_for(&segment));
        assert_eq!(report.status, ChainSegmentStatus::Tampered, "{report:?}");
        assert!(report.tampered.iter().any(|s| s.contains("describe different content")));
        assert!(!report.complete && !report.is_valid());
    }

    #[test]
    fn a_wholly_unsigned_segment_is_unverifiable() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("legacy.db");
        let store = SqliteChainStore::open(&path, TEST_KEY).unwrap();
        store.append("evt", json!({"legacy": true}), "lct:a").unwrap();
        let segment = store.export_segment(0, 0, "lct:web4:mb32:bsociety").unwrap();
        let report = verify_chain_segment(&segment);
        assert_eq!(report.status, ChainSegmentStatus::Unverifiable, "{report:?}");
        assert_eq!(report.legacy_unsigned, 1);
        assert!(report.link_intact);
        assert!(report.unverifiable.iter().any(|s| s.contains("no valid signature evidence")));
    }
}
