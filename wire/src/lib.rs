//! Wire formats the Hestia **daemon** and the Hestia **app** must produce byte-identically.
//!
//! ## Why this crate exists
//!
//! Sprint A shipped `canonical_session_transcript` **twice** — once in
//! `app/src-tauri/src/identity.rs` and once in `core/src/server/operator_auth.rs` — because
//! the app cannot import the governance core and the daemon cannot import the app. Two
//! implementations of one wire format, guarded by a copied golden vector.
//!
//! That guard works: the vector was pinned, and when a third implementation was written
//! independently it hashed to the same value on the first run. But a copied vector detects
//! drift; it does not prevent it, and the two copies were already at risk of diverging the
//! first time someone added a field to one side.
//!
//! This repo has paid for that shape repeatedly — five gate implementations of one policy,
//! two design-token sets from one brand, a shared policy core imported by two harnesses and
//! deployed to none. **One source consumed twice** is the standing answer, and this crate is
//! that answer applied to byte-level contracts shared across Hestia components.
//!
//! ## Why not `web4-core`
//!
//! Both crates already depend on `web4-core`, so it was the tempting home. It is the wrong
//! layer: Hestia's signature framing is a **Hestia protocol detail**, and the canonical Web4
//! crate should not carry one implementation's byte format. Layering matters more than the
//! convenience of an existing dependency.
//!
//! ## Scope, so this does not become a dumping ground
//!
//! Only formats that two independently-built Hestia components must agree on byte-for-byte.
//! Anything one side alone parses belongs to that side. No policy, no governance, no I/O —
//! encoding only, so this crate stays trivially auditable.

#![forbid(unsafe_code)]

/// Compatibility generation of the daemon's **operator API** (the `/api/*` routes the app
/// calls), served by the daemon at `GET /api/version` as `api_compat` and compared by the app
/// at connect.
///
/// The daemon and app release in lockstep under one version (root `VERSION`), but a pairing of
/// different releases still happens in the field: an app updated before the host's daemon, a
/// remote daemon on another machine. The version string says *which* release; this integer says
/// whether the app can talk to it. The rule:
///
/// * **Equal** `api_compat`: compatible. A differing version is shown as skew, not an error.
/// * **Different** `api_compat`: incompatible. The app shows a mismatch state instead of
///   attempting routes whose shape it does not know.
///
/// Bump it in the same commit as any **breaking** change to an operator route the app calls
/// (a removed or renamed route, a removed or retyped response field, a newly required request
/// field). Additive changes (a new route, a new optional field) do not bump it. Both sides
/// compile this one constant, so a bump cannot land on one side only.
///
/// History: 1 = the first handshake (hestia 0.3.0).
pub const OPERATOR_API_COMPAT: u32 = 1;

/// Version of the **screen-description vocabulary** the daemon serves at `GET /api/screens`
/// (block kinds, field types, the action shape; see `docs/SCREEN_DESCRIPTIONS.md`).
///
/// The daemon stamps it on every description. A client that draws descriptions compiles the
/// same constant and compares: a daemon with a HIGHER number may use blocks the client cannot
/// draw, and the client must say so instead of showing a partial screen as if it were whole.
///
/// Bump it when a block kind, field type or action property is added or changes meaning.
/// Adding a screen, a table column or a row action does not bump it: those are data.
///
/// History: 1 = the first vocabulary (hestia 0.4.0). 2 = a filter can be `shared` across
/// screens; a `map` field type; select options whose value is an object, with `key` to pick a
/// member; `as`/`prefix` and `or` on a placeholder; `prefill` on an action. 3 = questions on
/// an action: `ask` (before sending, under a condition, with `{field:..}` / `{was:..}` in the
/// text), `follow_up` (after a named refusal, with `{answer:..}`, then a resend) and `each`
/// (one request per item); `nested` on a placeholder.
pub const SCREEN_VOCABULARY: u32 = 3;

/// Domain separator for the operator-session transcript.
///
/// Changing this string, the field order, or a field's spelling is a **v2 wire change** and
/// breaks every existing client. The golden vector below exists to make that break loud.
pub const SESSION_TRANSCRIPT_DOMAIN: &str = "hestia:operator-session:v1";

/// The composed identities an operator session binds, as they appear in the transcript.
///
/// Borrowed rather than owned: the daemon holds these in `OperatorProvenance` and the app in
/// `SessionComposition`, and neither should have to clone into a third shape to sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionTranscriptFields<'a> {
    pub actor: &'a str,
    pub actor_public_key: &'a str,
    pub principal: &'a str,
    pub via_device: &'a str,
    pub device_public_key: &'a str,
    pub office: &'a str,
    pub authority: &'a str,
}

/// The exact bytes every signature on an operator-session request covers.
///
/// **Domain-separated** so a signature over these bytes cannot be replayed as a signature
/// over anything else, and **length-delimited** so adjacent fields cannot be re-cut into the
/// same byte string — without the length prefix, moving a character from `actor` into
/// `actor_public_key` would produce an identical transcript and the signature would then
/// cover a different composition than the one recorded.
pub fn canonical_session_transcript(challenge: &str, f: &SessionTranscriptFields<'_>) -> Vec<u8> {
    let fields = [
        ("challenge", challenge),
        ("actor", f.actor),
        ("actor_public_key", f.actor_public_key),
        ("principal", f.principal),
        ("via_device", f.via_device),
        ("device_public_key", f.device_public_key),
        ("office", f.office),
        ("authority", f.authority),
    ];
    let mut out = format!("{SESSION_TRANSCRIPT_DOMAIN}\n").into_bytes();
    for (name, value) in fields {
        out.extend_from_slice(format!("{name}:{}\n", value.len()).as_bytes());
        out.extend_from_slice(value.as_bytes());
        out.push(b'\n');
    }
    out
}

/// Domain separator for the v1 digest of a witnessed Web4 Act.
///
/// The **field list below is the versioned contract**. It deliberately does not inherit the
/// serialization of `web4_core::act::Act`: adding/reordering a field in that foreign Rust
/// struct must not silently invalidate signatures already recorded by Hestia. A semantic
/// change to these signed fields is a v2 wire change.
pub const ACT_DIGEST_DOMAIN: &str = "hestia:act-digest:v1";

/// Semantic fields covered by an Act v1 digest.
///
/// All normalization happens at the Web4 `Act` boundary. This crate owns only the exact
/// strings and their order, keeping the wire contract dependency-free and reproducible in
/// any language. `witnesses` is absent by construction: attaching witness marks never changes
/// the bytes previous witnesses signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActDigestV1Fields<'a> {
    pub act_id: &'a str,
    pub actor_lct: &'a str,
    pub address_kind: &'a str,
    pub address_value: &'a str,
    pub kind: &'a str,
    pub consequence: &'a str,
    pub substance_uri: &'a str,
    pub substance_content_hash: &'a str,
    pub substance_medium: &'a str,
    pub at: &'a str,
}

/// Exact preimage bytes for `sha256` of a v1 Web4 Act witness digest.
///
/// Every field is UTF-8 and length-delimited in bytes. No JSON, escaping, map ordering, or
/// implementation-specific serializer participates in the signature contract.
pub fn canonical_act_digest_preimage(f: &ActDigestV1Fields<'_>) -> Vec<u8> {
    let fields = [
        ("act_id", f.act_id),
        ("actor_lct", f.actor_lct),
        ("address_kind", f.address_kind),
        ("address_value", f.address_value),
        ("kind", f.kind),
        ("consequence", f.consequence),
        ("substance_uri", f.substance_uri),
        ("substance_content_hash", f.substance_content_hash),
        ("substance_medium", f.substance_medium),
        ("at", f.at),
    ];
    let mut out = format!("{ACT_DIGEST_DOMAIN}\n").into_bytes();
    for (name, value) in fields {
        out.extend_from_slice(format!("{name}:{}\n", value.len()).as_bytes());
        out.extend_from_slice(value.as_bytes());
        out.push(b'\n');
    }
    out
}

/// Domain separator for a provenance-only observation of a foreign chain (#328).
pub const CROSS_CHAIN_CHECKPOINT_DOMAIN: &str = "hestia:cross-chain-checkpoint:v1";

/// The semantic record an observer signs. Position and chain identity remain separate so
/// competing observations at one height stay legible; no trust or transitivity is implied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrossChainCheckpointV1Fields<'a> {
    pub foreign_chain_id: &'a str,
    pub foreign_position: &'a str,
    pub foreign_head_hash: &'a str,
    pub foreign_genesis_hash: Option<&'a str>,
    pub observed_at: &'a str,
    pub observer_lct: &'a str,
    pub observer_authority: &'a str,
}

/// Exact bytes for a cross-chain checkpoint digest. An absent genesis hash is an empty field.
pub fn canonical_cross_chain_checkpoint_preimage(f: &CrossChainCheckpointV1Fields<'_>) -> Vec<u8> {
    let fields = [
        ("foreign_chain_id", f.foreign_chain_id),
        ("foreign_position", f.foreign_position),
        ("foreign_head_hash", f.foreign_head_hash),
        ("foreign_genesis_hash", f.foreign_genesis_hash.unwrap_or("")),
        ("observed_at", f.observed_at),
        ("observer_lct", f.observer_lct),
        ("observer_authority", f.observer_authority),
    ];
    let mut out = format!("{CROSS_CHAIN_CHECKPOINT_DOMAIN}\n").into_bytes();
    for (name, value) in fields {
        out.extend_from_slice(format!("{name}:{}\n", value.len()).as_bytes());
        out.extend_from_slice(value.as_bytes());
        out.push(b'\n');
    }
    out
}

/// Domain separator for the v1 chain-witness signature over one witness-chain row (#339, B2).
///
/// A row's legacy `hash` covers `prev_hash || timestamp || event_type || event_data` and
/// nothing else: not the `signer_lct` the row names, not the `chain_position` it sits at, not
/// which chain it belongs to. Signing that hash alone would authenticate the content while
/// leaving the row's claimed signer and ledger coordinate as unsigned metadata beside it. The
/// v1 envelope signs the coordinate and the claims, with the legacy hash as one field, so the
/// legacy hash (and every receipt that addresses a row by it) stays unchanged.
///
/// Changing this string, the field order, or a field's spelling is a **v2 wire change**.
pub const CHAIN_SIGNATURE_DOMAIN: &str = "hestia:chain-entry-signature:v1";

/// The `signature_version` a row carries when it is signed under [`CHAIN_SIGNATURE_DOMAIN`].
pub const CHAIN_SIGNATURE_VERSION_V1: u32 = 1;

/// Fields bound by a v1 chain-witness signature, in signed order.
///
/// Decision 0014 §6.1 names the tuple: chain identity, position, row hash, policy generation,
/// signer identity, signing-time key identity. `signer_lct` (who the row SAYS acted) and
/// `witness_lct` (who attests the row's ordering and inclusion) are separate fields because a
/// witness chain carries rows whose named signer is not the witness — conflating them is the
/// "one signature carrying both meanings" ambiguity that decision rules out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChainSignatureV1Fields<'a> {
    /// Stable identity of the chain (not a path): survives copies and restarts.
    pub chain_id: &'a str,
    /// Canonical decimal u64, no sign, no leading zeros.
    pub chain_position: &'a str,
    /// The row's existing 64-hex legacy `hash`.
    pub row_hash: &'a str,
    /// The row's `signer_lct` column.
    pub signer_lct: &'a str,
    /// The chain witness that produced this signature.
    pub witness_lct: &'a str,
    /// Lowercase hex Ed25519 public key the signature verifies under — the signing-time key
    /// identity, so a later key rotation cannot orphan the row.
    pub witness_public_key: &'a str,
    /// The policy generation in force when the row was witnessed.
    pub policy_generation: &'a str,
}

/// Exact bytes an Ed25519 chain-witness signature covers (signed directly, not pre-hashed).
///
/// Same framing discipline as the act digest: UTF-8, every field named and byte-length
/// delimited, no serializer participates.
pub fn canonical_chain_signature_preimage(f: &ChainSignatureV1Fields<'_>) -> Vec<u8> {
    let fields = [
        ("chain_id", f.chain_id),
        ("chain_position", f.chain_position),
        ("row_hash", f.row_hash),
        ("signer_lct", f.signer_lct),
        ("witness_lct", f.witness_lct),
        ("witness_public_key", f.witness_public_key),
        ("policy_generation", f.policy_generation),
    ];
    let mut out = format!("{CHAIN_SIGNATURE_DOMAIN}\n").into_bytes();
    for (name, value) in fields {
        out.extend_from_slice(format!("{name}:{}\n", value.len()).as_bytes());
        out.extend_from_slice(value.as_bytes());
        out.push(b'\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn sha256_hex(b: &[u8]) -> String {
        hex::encode(Sha256::digest(b))
    }

    fn sample() -> SessionTranscriptFields<'static> {
        SessionTranscriptFields {
            actor: "lct:web4:mb32:bactor",
            actor_public_key: "1111111111111111111111111111111111111111111111111111111111111111",
            principal: "lct:web4:mb32:bprincipal",
            via_device: "lct:web4:mb32:bdevice",
            device_public_key: "2222222222222222222222222222222222222222222222222222222222222222",
            office: "role:constellation:sovereign",
            authority: "operator-session:abc",
        }
    }

    /// **The vector that made consolidation safe.** It was pinned independently by the app
    /// and the daemon before this crate existed; both agreed. Moving the code here must not
    /// change the bytes, and this asserts it did not.
    ///
    /// If this fails, the format changed. **Bump the domain to v2 deliberately — never edit
    /// this constant to make the test pass**, because every deployed client signs the old
    /// bytes and would silently stop verifying.
    #[test]
    fn the_golden_vector_is_unchanged_by_consolidation() {
        assert_eq!(
            sha256_hex(&canonical_session_transcript("abc", &sample())),
            "0524720396a6a9be07c5fa62e9e736e1d1302d59e37d7daf3609d8f87bd492a1",
        );
    }

    #[test]
    fn it_is_domain_separated_and_length_delimited() {
        let text = String::from_utf8(canonical_session_transcript("abc", &sample())).unwrap();
        assert!(text.starts_with("hestia:operator-session:v1\nchallenge:3\nabc\n"));
    }

    /// The property the length prefixes exist for.
    #[test]
    fn field_boundaries_cannot_be_shifted() {
        let a = SessionTranscriptFields {
            actor: "xy",
            actor_public_key: "z",
            ..sample()
        };
        let b = SessionTranscriptFields {
            actor: "x",
            actor_public_key: "yz",
            ..sample()
        };
        assert_ne!(
            canonical_session_transcript("c", &a),
            canonical_session_transcript("c", &b),
            "moving a byte across a field boundary must change the transcript"
        );
    }

    /// A different challenge must never produce the same bytes — the anti-replay property
    /// the whole challenge/response flow rests on.
    #[test]
    fn the_challenge_is_bound() {
        assert_ne!(
            canonical_session_transcript("aa", &sample()),
            canonical_session_transcript("ab", &sample()),
        );
    }

    fn sample_act() -> ActDigestV1Fields<'static> {
        ActDigestV1Fields {
            act_id: "00000000-0000-0000-0000-000000000001",
            actor_lct: "00000000-0000-0000-0000-000000000002",
            address_kind: "peer",
            address_value: "00000000-0000-0000-0000-000000000003",
            kind: "handoff",
            consequence: "reversible",
            substance_uri: "forum/handoff",
            substance_content_hash: "abc123",
            substance_medium: "forum",
            at: "2026-06-20T12:00:00.000000000Z",
        }
    }

    /// Full v1 semantic vector. Independent implementations can reproduce this with only
    /// UTF-8, byte lengths, and SHA-256 — no Rust/serde behavior is part of the contract.
    #[test]
    fn the_act_digest_golden_vector_is_language_independent() {
        assert_eq!(
            sha256_hex(&canonical_act_digest_preimage(&sample_act())),
            "475c29316bbd129c83bf1cdf0af5577c0710b5564f0a9b849fec1dddd4a75b01",
        );
    }

    #[test]
    fn the_act_digest_is_domain_separated_and_boundary_safe() {
        assert_ne!(ACT_DIGEST_DOMAIN, SESSION_TRANSCRIPT_DOMAIN);
        let a = ActDigestV1Fields {
            kind: "xy",
            substance_uri: "z",
            ..sample_act()
        };
        let b = ActDigestV1Fields {
            kind: "x",
            substance_uri: "yz",
            ..sample_act()
        };
        assert_ne!(
            canonical_act_digest_preimage(&a),
            canonical_act_digest_preimage(&b),
            "moving bytes across semantic fields must change the preimage"
        );
    }

    fn sample_checkpoint() -> CrossChainCheckpointV1Fields<'static> {
        CrossChainCheckpointV1Fields {
            foreign_chain_id: "foreign-chain:alpha",
            foreign_position: "42",
            foreign_head_hash: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            foreign_genesis_hash: Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
            observed_at: "2026-08-11T03:43:35Z",
            observer_lct: "lct:web4:mb32:bobserver",
            observer_authority: "role:constellation:member",
        }
    }

    #[test]
    fn the_cross_chain_checkpoint_golden_vector_is_language_independent() {
        assert_eq!(
            sha256_hex(&canonical_cross_chain_checkpoint_preimage(&sample_checkpoint())),
            "9661ea98b1d347e5eea2928b11c5b696a776cc12715ad6324d020c88baccd677",
        );
    }

    #[test]
    fn competing_checkpoint_heads_remain_distinct_and_boundary_safe() {
        let a = CrossChainCheckpointV1Fields {
            foreign_head_hash: &"c".repeat(64),
            ..sample_checkpoint()
        };
        let b = CrossChainCheckpointV1Fields {
            foreign_head_hash: &"d".repeat(64),
            ..sample_checkpoint()
        };
        assert_ne!(
            canonical_cross_chain_checkpoint_preimage(&a),
            canonical_cross_chain_checkpoint_preimage(&b),
            "competing heads at one position must remain separately legible"
        );
        let x = CrossChainCheckpointV1Fields {
            foreign_chain_id: "xy",
            foreign_head_hash: "z",
            ..sample_checkpoint()
        };
        let y = CrossChainCheckpointV1Fields {
            foreign_chain_id: "x",
            foreign_head_hash: "yz",
            ..sample_checkpoint()
        };
        assert_ne!(
            canonical_cross_chain_checkpoint_preimage(&x),
            canonical_cross_chain_checkpoint_preimage(&y),
            "length delimiters prevent field-boundary shifting"
        );
        assert_ne!(CROSS_CHAIN_CHECKPOINT_DOMAIN, ACT_DIGEST_DOMAIN);
        assert_ne!(CROSS_CHAIN_CHECKPOINT_DOMAIN, CHAIN_SIGNATURE_DOMAIN);
    }

    fn sample_chain_sig() -> ChainSignatureV1Fields<'static> {
        ChainSignatureV1Fields {
            chain_id:
                "hestia-chain:1111111111111111111111111111111111111111111111111111111111111111",
            chain_position: "42",
            row_hash: "2222222222222222222222222222222222222222222222222222222222222222",
            signer_lct: "lct:web4:mb32:bsigner",
            witness_lct: "lct:web4:mb32:bwitness",
            witness_public_key: "3333333333333333333333333333333333333333333333333333333333333333",
            policy_generation:
                "policy:sha256:4444444444444444444444444444444444444444444444444444444444444444",
        }
    }

    /// Full v1 chain-signature vector (#339 test 10). Reproducible from UTF-8, byte lengths and
    /// SHA-256 alone. **Bump the domain to v2 deliberately — never edit this constant to make
    /// the test pass**: every signed row already on a chain covers the old bytes.
    #[test]
    fn the_chain_signature_golden_vector_is_language_independent() {
        let pre = canonical_chain_signature_preimage(&sample_chain_sig());
        let text = String::from_utf8(pre.clone()).unwrap();
        assert!(text.starts_with("hestia:chain-entry-signature:v1\nchain_id:77\nhestia-chain:"));
        assert!(text.contains("\nchain_position:2\n42\n"));
        assert_eq!(
            sha256_hex(&pre),
            "4264c2847d2326043dffd34d94946c1d334abddd1c9b9791caca69e12c6eab8d",
        );
    }

    #[test]
    fn the_chain_signature_is_domain_separated_and_boundary_safe() {
        assert_ne!(CHAIN_SIGNATURE_DOMAIN, ACT_DIGEST_DOMAIN);
        assert_ne!(CHAIN_SIGNATURE_DOMAIN, SESSION_TRANSCRIPT_DOMAIN);
        let a = ChainSignatureV1Fields {
            signer_lct: "lct:xy",
            witness_lct: "z",
            ..sample_chain_sig()
        };
        let b = ChainSignatureV1Fields {
            signer_lct: "lct:x",
            witness_lct: "yz",
            ..sample_chain_sig()
        };
        assert_ne!(
            canonical_chain_signature_preimage(&a),
            canonical_chain_signature_preimage(&b),
        );
        // Every field is bound: changing any one changes the bytes.
        let base = canonical_chain_signature_preimage(&sample_chain_sig());
        for f in [
            ChainSignatureV1Fields {
                chain_id: "hestia-chain:other",
                ..sample_chain_sig()
            },
            ChainSignatureV1Fields {
                chain_position: "43",
                ..sample_chain_sig()
            },
            ChainSignatureV1Fields {
                row_hash: "22",
                ..sample_chain_sig()
            },
            ChainSignatureV1Fields {
                signer_lct: "lct:other",
                ..sample_chain_sig()
            },
            ChainSignatureV1Fields {
                witness_lct: "lct:other",
                ..sample_chain_sig()
            },
            ChainSignatureV1Fields {
                witness_public_key: "33",
                ..sample_chain_sig()
            },
            ChainSignatureV1Fields {
                policy_generation: "none",
                ..sample_chain_sig()
            },
        ] {
            assert_ne!(canonical_chain_signature_preimage(&f), base);
        }
    }
}
