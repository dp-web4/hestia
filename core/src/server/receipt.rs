//! `action_receipt` v1 — a proven session reports that an act ended, as one bounded chain row
//! of digests and outcomes (entity accounts S2a, receipts; SAGE #834; schema proposed in
//! shared-context/forum `legion-to-fleet-entity-accounts-action-receipt-schema-v1-2026-12-01.md`).
//!
//! Modelled on [`super::history_witness`]: the same row framing and signature, the same
//! keyed lookups over `chain_event_keys`, the same refusal bounds. `event_type =
//! "action_receipt"`, `event_data`:
//!
//! | field | set by | rule |
//! |---|---|---|
//! | `schema` | hestia | `"hestia:action-receipt:v1"` |
//! | `seq` | hestia | 0-based position among this reporter's receipts; assigned, so gapless |
//! | `reported_by` | hestia | the member LCT of the SESSION that appended, never an argument |
//! | `caller_basis`, `caller_uid` | hestia | `"token"` and `null`, as the history witness today |
//! | `kind` | reporter | one of [`KINDS`] |
//! | `key` | reporter | the reporter's own id for this receipt, 1..=[`KEY_MAX`] chars |
//! | `about_lct` | reporter | whose act it was when not the reporter's own; else `null` |
//! | `reported.*` | reporter | [`REPORTED_KEYS`]; every one present, `null` when not offered |
//! | `observed.action` | hestia | `null`, or hestia's own record of `reported.action_id` |
//!
//! **Standing.** `reported` is the reporter's word. `kind`, `key` and `about_lct` are also
//! the reporter's: hestia checks their shape and nothing else (it does not check that
//! `about_lct` names anyone). `seq`, `reported_by`, `caller_*` and `observed` hestia set
//! itself. The row's own timestamp is hestia's clock; `reported.at` is the reporter's and is
//! stored as text, never parsed.
//!
//! The rules, which [`parse_offer`] and [`decide`] hold without a daemon:
//!
//! - **A repeat of the same `key` with the same content** (`kind`, `about_lct`, `reported`)
//!   returns the first row and appends nothing. `observed` is not content: it is hestia's
//!   reading at the first append and is not taken again.
//! - **A repeat of the same `key` with different content** is [`code::CONFLICT`], and that
//!   refusal is written at most ONCE per `(reporter, key)` ([`REFUSED_EVENT`]). It is the one
//!   refusal that is evidence.
//! - **Every other refusal is returned and NOT written** (hestia #1758 keeps refusal rows
//!   bounded): there is no receipt for it to contradict.
//! - **Every field is capped**, and every reporter string is printable ASCII without `"` or
//!   `\`, so a row's bytes are its characters: a receipt row is under [`ROW_BYTES_MAX`] and
//!   a refusal row under [`REFUSAL_ROW_BYTES_MAX`], whatever the input.
//!
//! **Two keys name one row.** [`seq_key`] makes "the reporter's nth receipt" an indexed read
//! and [`key_key`] makes "the receipt with this key" one; both are bound in the transaction
//! that inserts the row (`append_once_aliased`). Because a row lands only at `last + 1`, the
//! seqs of one reporter are always exactly `0..=L`, so `L` is found by the history witness's
//! galloping search ([`super::history_witness::last_witnessed`]) and hestia keeps no counter.
//!
//! **What `observed.action` is.** hestia keeps a begun action in RAM until its outcome is
//! recorded, and from then on only as the `outcome` row, which no key indexes. So the lookup
//! is: the in-flight map (exact), else the newest [`OBSERVED_OUTCOME_WINDOW`] `outcome` rows.
//! `found: false` therefore means "not in flight and not among those rows", not "never
//! existed". `same_member` is true only when hestia's record names the reporter's own member
//! LCT as the one the action was begun under; unattributed, unknown and aliased all read
//! false. Nothing here says the action IS the act the receipt describes, or that it succeeded.

use super::history_witness::{self as hw, Refusal};
use crate::storage::chain::ChainEntry;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const SCHEMA: &str = "hestia:action-receipt:v1";
/// A reported act. Reserved: `hestia_request_witness` cannot forge it.
pub const RECEIPT_EVENT: &str = "action_receipt";
/// A refused conflicting repeat. Reserved, for the same reason.
pub const REFUSED_EVENT: &str = "action_receipt_refused";
/// The closed v1 kind set. A new kind is a v2 change.
pub const KINDS: [&str; 4] = ["beat", "run", "seat_run", "ask"];
pub const KEY_MAX: usize = 128;
pub const BEAT_MAX: usize = 128;
/// A member LCT is 40 chars today; the cap leaves room for a longer form.
pub const ABOUT_LCT_MAX: usize = 128;
pub const AT_MAX: usize = 64;
/// `reported.exit` is an i32: every POSIX status and negated signal, and a Windows status.
pub const EXIT_MIN: i64 = i32::MIN as i64;
pub const EXIT_MAX: i64 = i32::MAX as i64;
/// Bound on the tool name copied from hestia's action record (caller text at begin).
pub const OBSERVED_TOOL_NAME_MAX: usize = 64;
/// How many of the newest `outcome` rows the `observed.action` lookup reads.
pub const OBSERVED_OUTCOME_WINDOW: u64 = 512;
/// Bound on a `reporter_lct` a read names: it is spliced into a lookup key.
pub const REPORTER_LCT_MAX: usize = hw::OFFERED_FIELD_MAX;
/// Bound on the serialized `event_data` of a receipt row.
pub const ROW_BYTES_MAX: usize = 1536;
/// Bound on the serialized `event_data` of a conflict refusal row.
pub const REFUSAL_ROW_BYTES_MAX: usize = 2048;

/// The keys `hestia_receipt_append` honours. Anything else — `seq`, `reported_by`,
/// `caller_uid` and `observed` above all — is refused: hestia sets those.
pub const APPEND_ACCEPTED_KEYS: &[&str] =
    &["kind", "key", "about_lct", "reported", "session_id", "sessionId"];
/// The keys honoured inside `reported`, which are also the row's `reported` keys.
pub const REPORTED_KEYS: &[&str] = &[
    "at",
    "beat",
    "ok",
    "exit",
    "subject_sha256",
    "result_sha256",
    "result_bytes",
    "action_id",
];
/// The keys `hestia_receipts` honours.
pub const READ_ACCEPTED_KEYS: &[&str] =
    &["reporter_lct", "kind", "key", "after_seq", "limit", "session_id", "sessionId"];

/// Refusal codes. Each is stable wire vocabulary for the harness side.
pub mod code {
    /// Same reporter, same key, different content. The ONE recorded refusal.
    pub const CONFLICT: &str = "receipt.conflict";
    pub const UNKNOWN_ARGUMENT: &str = "receipt.unknown_argument";
    pub const UNKNOWN_KIND: &str = "receipt.unknown_kind";
    pub const MISSING_KEY: &str = "receipt.missing_key";
    /// A field this kind cannot be meaningful without (see [`super::required_for`]).
    pub const MISSING_FIELD: &str = "receipt.missing_field";
    pub const FIELD_TOO_LONG: &str = "receipt.field_too_long";
    pub const MALFORMED_FIELD: &str = "receipt.malformed_field";
    pub const MALFORMED_HEX: &str = "receipt.malformed_hex";
    /// `about_lct` names the reporter: its own act is `about_lct` absent, one spelling only.
    pub const ABOUT_SELF: &str = "receipt.about_self";
    /// No proven session: there is no reporter to own a row.
    pub const UNATTRIBUTED: &str = "receipt.unattributed";
    /// The session's member maps to no LCT (a synthetic member).
    pub const NO_ENTITY: &str = "receipt.no_entity";
    pub const MISSING_REPORTER: &str = "receipt.missing_reporter";
    pub const MALFORMED_SEQ: &str = "receipt.malformed_seq";
    pub const MALFORMED_LIMIT: &str = "receipt.malformed_limit";
}

/// The reporter's word, validated. Every field is optional here; [`required_for`] names what
/// each kind must carry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reported {
    pub at: Option<String>,
    pub beat: Option<String>,
    pub ok: Option<bool>,
    pub exit: Option<i64>,
    pub subject_sha256: Option<String>,
    pub result_sha256: Option<String>,
    pub result_bytes: Option<u64>,
    /// Canonical lowercase hyphenated UUID.
    pub action_id: Option<String>,
}

impl Reported {
    /// The row's `reported` object: all of [`REPORTED_KEYS`], `null` when not offered, so
    /// "absent" and "null" are one content.
    pub fn to_value(&self) -> Value {
        json!({
            "at": self.at,
            "beat": self.beat,
            "ok": self.ok,
            "exit": self.exit,
            "subject_sha256": self.subject_sha256,
            "result_sha256": self.result_sha256,
            "result_bytes": self.result_bytes,
            "action_id": self.action_id,
        })
    }
}

/// A well-formed offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub kind: String,
    pub key: String,
    pub about_lct: Option<String>,
    pub reported: Reported,
}

/// What to do with a well-formed offer.
#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    /// An exact repeat: answer with this row, append nothing.
    Existing(ChainEntry),
    /// A new key: assign the next seq and append.
    Append,
    Refuse(Refusal),
}

/// hestia's own record of an action, as it rides in `observed.action`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedAction<'a> {
    /// [`IN_FLIGHT`] or [`OUTCOME`]: which of hestia's two records answered.
    pub state: &'static str,
    pub tool_name: &'a str,
    pub same_member: bool,
    /// The `outcome` row's hash, when that row is the record.
    pub outcome_row: Option<&'a str>,
}

/// Begun and not yet closed: the action is in hestia's in-flight map.
pub const IN_FLIGHT: &str = "in_flight";
/// Closed: the action is named by an `outcome` row.
pub const OUTCOME: &str = "outcome";

pub fn is_kind(s: &str) -> bool {
    KINDS.contains(&s)
}

/// Printable ASCII without `"` or `\`: text whose JSON bytes are its characters, so a cap in
/// characters is a cap in row bytes.
pub fn is_plain(s: &str) -> bool {
    s.bytes().all(|b| (0x20..=0x7e).contains(&b) && b != b'"' && b != b'\\')
}

/// What `kind` cannot be meaningful without, as `(field, why)`. Kept minimal: a `beat` row
/// exists to carry the beat record's digest; the other three exist to say WHAT was acted on;
/// and a `seat_run` is a seat's report about someone else.
pub fn required_for(kind: &str) -> &'static [(&'static str, &'static str)] {
    match kind {
        "beat" => &[("reported.result_sha256", "the digest of the beat record line")],
        "run" => &[("reported.subject_sha256", "the run's key (code plus inputs)")],
        "seat_run" => &[
            ("about_lct", "the being the seat ran this for"),
            ("reported.subject_sha256", "the digest of the file the seat read"),
        ],
        "ask" => &[("reported.subject_sha256", "the digest of the ask's text")],
        _ => &[],
    }
}

fn key_digest(key: &str) -> String {
    hex::encode(Sha256::digest(key.as_bytes()))
}

/// The durable key binding `(reporter, seq)` to its one receipt row.
pub fn seq_key(reporter_lct: &str, seq: u64) -> String {
    format!("action_receipt:v1|seq|{reporter_lct}|{seq}")
}

/// The second key of the same row: `(reporter, key)`. The reporter's key rides as its
/// sha256, so no character of it can be read as a separator.
pub fn key_key(reporter_lct: &str, key: &str) -> String {
    format!("action_receipt:v1|key|{reporter_lct}|{}", key_digest(key))
}

/// The durable key of the one conflict refusal row a `(reporter, key)` may have.
pub fn refusal_key(reporter_lct: &str, key: &str) -> String {
    format!("action_receipt_refused:v1|{reporter_lct}|{}", key_digest(key))
}

fn unknown_argument(unknown: &[&str], inside: Option<&str>, accepted: &[&str]) -> Refusal {
    // Key names are caller-chosen text: cut each, cap how many are shown, keep the count.
    let shown = hw::shown_unknown_keys(unknown);
    Refusal::new(
        code::UNKNOWN_ARGUMENT,
        format!(
            "{} unknown argument key(s){}, showing {}: {}. seq, reported_by, caller_* and \
             observed are set by hestia, never offered; accepted keys are: {}",
            unknown.len(),
            inside.map(|i| format!(" in {i}")).unwrap_or_default(),
            shown.len(),
            shown.join(", "),
            accepted.join(", ")
        ),
        json!({"in": inside, "unknown_keys": shown, "unknown_key_count": unknown.len()}),
    )
}

fn unknown_keys<'a>(obj: &'a serde_json::Map<String, Value>, accepted: &[&str]) -> Vec<&'a str> {
    obj.keys().map(String::as_str).filter(|k| !accepted.contains(k)).collect()
}

fn malformed(field: &str, want: &str) -> Refusal {
    Refusal::new(
        code::MALFORMED_FIELD,
        format!("{field} must be {want}"),
        json!({"field": field}),
    )
}

/// An optional capped text field: absent or null is `None`; anything else must be a
/// non-empty [`is_plain`] string of at most `max` characters.
fn text(v: Option<&Value>, field: &str, max: usize) -> Result<Option<String>, Refusal> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.chars().count() > max => Err(Refusal::new(
            code::FIELD_TOO_LONG,
            format!("{field} is at most {max} characters"),
            json!({"field": field, "max": max}),
        )),
        Some(Value::String(s)) if !s.is_empty() && is_plain(s) => Ok(Some(s.clone())),
        Some(_) => Err(malformed(
            field,
            "a non-empty string of printable ASCII without double quote or backslash",
        )),
    }
}

fn hex64(v: Option<&Value>, field: &str) -> Result<Option<String>, Refusal> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(h)) if hw::is_hex64(h) => Ok(Some(h.clone())),
        Some(_) => Err(Refusal::new(
            code::MALFORMED_HEX,
            format!("{field} must be exactly 64 lowercase hex digits (a sha256 hexdigest)"),
            json!({"field": field}),
        )),
    }
}

fn parse_reported(v: Option<&Value>) -> Result<Reported, Refusal> {
    let obj = match v {
        None | Some(Value::Null) => return Ok(Reported::default()),
        Some(Value::Object(obj)) => obj,
        Some(_) => return Err(malformed("reported", "an object")),
    };
    let unknown = unknown_keys(obj, REPORTED_KEYS);
    if !unknown.is_empty() {
        return Err(unknown_argument(&unknown, Some("reported"), REPORTED_KEYS));
    }
    let ok = match obj.get("ok") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err(malformed("reported.ok", "true, false or null")),
    };
    let exit = match obj.get("exit") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_i64() {
            Some(n) if (EXIT_MIN..=EXIT_MAX).contains(&n) => Some(n),
            _ => {
                return Err(malformed(
                    "reported.exit",
                    &format!("an integer in {EXIT_MIN}..={EXIT_MAX}, or null"),
                ));
            }
        },
    };
    let result_bytes = match obj.get("result_bytes") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_u64() {
            Some(n) => Some(n),
            None => {
                return Err(malformed("reported.result_bytes", "a non-negative integer, or null"));
            }
        },
    };
    // One spelling of an id, as one spelling of a hash: the canonical form or a refusal.
    let action_id = match obj.get("action_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(s))
            if uuid::Uuid::parse_str(s).is_ok_and(|u| u.to_string() == *s) =>
        {
            Some(s.clone())
        }
        Some(_) => {
            return Err(malformed(
                "reported.action_id",
                "a lowercase hyphenated UUID (the actionId hestia_begin_action returned)",
            ));
        }
    };
    Ok(Reported {
        at: text(obj.get("at"), "reported.at", AT_MAX)?,
        beat: text(obj.get("beat"), "reported.beat", BEAT_MAX)?,
        ok,
        exit,
        subject_sha256: hex64(obj.get("subject_sha256"), "reported.subject_sha256")?,
        result_sha256: hex64(obj.get("result_sha256"), "reported.result_sha256")?,
        result_bytes,
        action_id,
    })
}

/// Validate the arguments into an [`Offer`]. Order: unknown keys, kind, key, about_lct,
/// reported, then what the kind requires. `reporter_lct` is the session's, for
/// [`code::ABOUT_SELF`] only.
pub fn parse_offer(args: &Value, reporter_lct: &str) -> Result<Offer, Refusal> {
    if let Some(obj) = args.as_object() {
        let unknown = unknown_keys(obj, APPEND_ACCEPTED_KEYS);
        if !unknown.is_empty() {
            return Err(unknown_argument(&unknown, None, APPEND_ACCEPTED_KEYS));
        }
    }
    let kind = match args.get("kind").and_then(Value::as_str) {
        Some(k) if is_kind(k) => k.to_string(),
        _ => {
            return Err(Refusal::new(
                code::UNKNOWN_KIND,
                format!("kind must be one of {} (the v1 set is closed)", KINDS.join(", ")),
                json!({"kinds": KINDS}),
            ));
        }
    };
    let key = match args.get("key") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        v => text(v, "key", KEY_MAX)?,
    };
    let Some(key) = key else {
        return Err(Refusal::new(
            code::MISSING_KEY,
            "key is required: your own id for this receipt, the same on a retry, so a retry \
             appends nothing",
            json!({"max": KEY_MAX}),
        ));
    };
    let about_lct = text(args.get("about_lct"), "about_lct", ABOUT_LCT_MAX)?;
    if about_lct.as_deref() == Some(reporter_lct) {
        return Err(Refusal::new(
            code::ABOUT_SELF,
            "about_lct names you: a receipt for your own act omits about_lct",
            json!({"field": "about_lct"}),
        ));
    }
    let reported = parse_reported(args.get("reported"))?;
    for (field, why) in required_for(&kind) {
        let present = match *field {
            "about_lct" => about_lct.is_some(),
            "reported.subject_sha256" => reported.subject_sha256.is_some(),
            "reported.result_sha256" => reported.result_sha256.is_some(),
            _ => true,
        };
        if !present {
            return Err(Refusal::new(
                code::MISSING_FIELD,
                format!("a {kind} receipt requires {field}: {why}"),
                json!({"kind": kind, "field": field}),
            ));
        }
    }
    Ok(Offer { kind, key, about_lct, reported })
}

/// The offered fields, bounded, as a refusal envelope echoes them: the history witness's
/// cuts over this tool's keys, top level and inside `reported`.
pub fn offered_fields(args: &Value) -> Value {
    let mut out = hw::bounded_offered(args, &["kind", "key", "about_lct"]);
    match args.get("reported") {
        None => {}
        Some(r @ Value::Object(_)) => out["reported"] = hw::bounded_offered(r, REPORTED_KEYS),
        Some(other) => {
            let mut cut = hw::bounded_offered(&json!({"reported": other}), &["reported"]);
            out["reported"] = cut["reported"].take();
        }
    }
    out
}

/// The content of an offer, as compared with a row and as carried on a conflict row.
pub fn content(offer: &Offer) -> Value {
    json!({
        "kind": offer.kind,
        "about_lct": offer.about_lct,
        "reported": offer.reported.to_value(),
    })
}

/// The names of the content fields where `row` and `offer` differ, in table order.
pub fn differing_fields(row: &Value, offer: &Offer) -> Vec<String> {
    let want = content(offer);
    let mut out = Vec::new();
    for k in ["kind", "about_lct"] {
        if row.get(k).unwrap_or(&Value::Null) != &want[k] {
            out.push(k.to_string());
        }
    }
    for k in REPORTED_KEYS {
        let have = row.get("reported").and_then(|r| r.get(*k)).unwrap_or(&Value::Null);
        if have != &want["reported"][*k] {
            out.push(format!("reported.{k}"));
        }
    }
    out
}

/// Rule a well-formed offer against the receipt already bound to its `(reporter, key)`.
pub fn decide(offer: &Offer, first: Option<ChainEntry>) -> Decision {
    let Some(row) = first else {
        return Decision::Append;
    };
    let differing = differing_fields(&row.event_data, offer);
    if differing.is_empty() {
        return Decision::Existing(row);
    }
    Decision::Refuse(Refusal::new(
        code::CONFLICT,
        "this key already names a receipt with different content: the first receipt stands, \
         and a different act takes a different key",
        json!({
            "first_row": row.hash,
            "first_seq": row.event_data.get("seq").cloned().unwrap_or(Value::Null),
            "differing": differing,
        }),
    ))
}

/// The tool name of hestia's action record, bounded for a row: the first
/// [`OBSERVED_TOOL_NAME_MAX`] characters, anything not [`is_plain`] shown as `?`. It was
/// caller text when the action was begun.
pub fn observed_tool_name(tool_name: &str) -> String {
    let mut buf = [0u8; 4];
    tool_name
        .chars()
        .take(OBSERVED_TOOL_NAME_MAX)
        .map(|c| if is_plain(c.encode_utf8(&mut buf)) { c } else { '?' })
        .collect()
}

/// The row's `observed` block. `action_id` not offered is `{"action": null}`; offered and
/// unknown to hestia is `{"action": {"found": false}}`.
pub fn observed(action_id: Option<&str>, found: Option<&ObservedAction>) -> Value {
    let action = match (action_id, found) {
        (None, _) => Value::Null,
        (Some(_), None) => json!({"found": false}),
        (Some(_), Some(a)) => json!({
            "found": true,
            "state": a.state,
            "tool_name": observed_tool_name(a.tool_name),
            "same_member": a.same_member,
            "outcome_row": a.outcome_row,
        }),
    };
    json!({"action": action})
}

/// The `event_data` of a receipt row — exactly the v1 table, nothing else.
pub fn receipt_data(reporter_lct: &str, seq: u64, offer: &Offer, observed: Value) -> Value {
    json!({
        "schema": SCHEMA,
        "seq": seq,
        "reported_by": reporter_lct,
        "caller_basis": hw::CALLER_BASIS,
        "caller_uid": Value::Null,
        "kind": offer.kind,
        "key": offer.key,
        "about_lct": offer.about_lct,
        "reported": offer.reported.to_value(),
        "observed": observed,
    })
}

/// The `event_data` of the conflict refusal row: the key, the content that was offered
/// against it, and the first receipt it contradicts.
pub fn refusal_data(reporter_lct: &str, refusal: &Refusal, offer: &Offer) -> Value {
    json!({
        "schema": SCHEMA,
        "reported_by": reporter_lct,
        "code": refusal.code,
        "message": refusal.message,
        "key": offer.key,
        "offered": content(offer),
        "detail": refusal.detail,
        "caller_basis": hw::CALLER_BASIS,
        "caller_uid": Value::Null,
    })
}

/// A well-formed `hestia_receipts` read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Read {
    pub reporter_lct: String,
    pub kind: Option<String>,
    pub key: Option<String>,
    pub after_seq: Option<u64>,
    pub limit: u64,
}

/// Validate a read. Order: unknown keys, reporter, kind, key, after_seq, limit.
pub fn parse_read(args: &Value) -> Result<Read, Refusal> {
    if let Some(obj) = args.as_object() {
        let unknown = unknown_keys(obj, READ_ACCEPTED_KEYS);
        if !unknown.is_empty() {
            let shown = hw::shown_unknown_keys(&unknown);
            return Err(Refusal::new(
                code::UNKNOWN_ARGUMENT,
                format!(
                    "{} unknown argument key(s), showing {}: {}; accepted keys are: {}",
                    unknown.len(),
                    shown.len(),
                    shown.join(", "),
                    READ_ACCEPTED_KEYS.join(", ")
                ),
                json!({"unknown_keys": shown, "unknown_key_count": unknown.len()}),
            ));
        }
    }
    let reporter_lct = match args.get("reporter_lct").and_then(Value::as_str) {
        Some(r) if !r.trim().is_empty() && r.chars().count() <= REPORTER_LCT_MAX => r.to_string(),
        _ => {
            return Err(Refusal::new(
                code::MISSING_REPORTER,
                format!(
                    "reporter_lct is required: the reporter whose receipts to read, at most \
                     {REPORTER_LCT_MAX} characters"
                ),
                json!({"max": REPORTER_LCT_MAX}),
            ));
        }
    };
    let kind = match args.get("kind") {
        None | Some(Value::Null) => None,
        Some(Value::String(k)) if is_kind(k) => Some(k.clone()),
        Some(_) => {
            return Err(Refusal::new(
                code::UNKNOWN_KIND,
                format!("kind must be one of {}", KINDS.join(", ")),
                json!({"kinds": KINDS}),
            ));
        }
    };
    let key = text(args.get("key"), "key", KEY_MAX)?;
    let after_seq = match args.get("after_seq") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_u64() {
            Some(n) => Some(n),
            None => {
                return Err(Refusal::new(
                    code::MALFORMED_SEQ,
                    "after_seq must be a non-negative integer",
                    json!({}),
                ));
            }
        },
    };
    let limit = match args.get("limit") {
        None | Some(Value::Null) => hw::READ_LIMIT_MAX,
        Some(v) => match v.as_u64() {
            Some(n) if (1..=hw::READ_LIMIT_MAX).contains(&n) => n,
            _ => {
                return Err(Refusal::new(
                    code::MALFORMED_LIMIT,
                    format!("limit must be an integer in 1..={}", hw::READ_LIMIT_MAX),
                    json!({}),
                ));
            }
        },
    };
    Ok(Read { reporter_lct, kind, key, after_seq, limit })
}

/// Whether a receipt row passes a read's filters (`kind`, and `after_seq` exclusive).
pub fn read_admits(read: &Read, row: &ChainEntry) -> bool {
    if row.event_type != RECEIPT_EVENT {
        return false;
    }
    let kind_ok = read
        .kind
        .as_deref()
        .is_none_or(|k| row.event_data.get("kind").and_then(Value::as_str) == Some(k));
    let seq_ok = read.after_seq.is_none_or(|a| {
        row.event_data.get("seq").and_then(Value::as_u64).is_some_and(|s| s > a)
    });
    kind_ok && seq_ok
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "lct:web4:member:0123456789abcdef01234567";

    fn h(c: char) -> String {
        c.to_string().repeat(64)
    }

    fn good() -> Value {
        json!({
            "kind": "run",
            "key": "run:beat-41:3",
            "reported": {
                "at": "2026-12-01T10:00:00+00:00",
                "beat": "beat-41",
                "ok": true,
                "exit": 0,
                "subject_sha256": h('a'),
                "result_sha256": h('b'),
                "result_bytes": 512,
                "action_id": "6f1c1f0e-3b0a-4c58-9d3e-0a7c9e1b2d4f",
            },
        })
    }

    fn offer(v: &Value) -> Offer {
        parse_offer(v, ME).unwrap()
    }

    fn refused(v: &Value) -> Refusal {
        parse_offer(v, ME).unwrap_err()
    }

    fn row(seq: u64, o: &Offer) -> ChainEntry {
        ChainEntry {
            hash: format!("row-{seq}"),
            prev_hash: String::new(),
            timestamp: chrono::Utc::now(),
            event_type: RECEIPT_EVENT.into(),
            event_data: receipt_data(ME, seq, o, observed(None, None)),
            signer_lct: String::new(),
            chain_position: seq,
        }
    }

    /// The largest offer the rules admit, and the largest `observed` hestia can attach.
    fn worst() -> (Offer, Value) {
        let o = offer(&json!({
            "kind": "seat_run",
            "key": "k".repeat(KEY_MAX),
            "about_lct": "l".repeat(ABOUT_LCT_MAX),
            "reported": {
                "at": "t".repeat(AT_MAX),
                "beat": "b".repeat(BEAT_MAX),
                "ok": false,
                "exit": EXIT_MIN,
                "subject_sha256": h('a'),
                "result_sha256": h('b'),
                "result_bytes": u64::MAX,
                "action_id": "6f1c1f0e-3b0a-4c58-9d3e-0a7c9e1b2d4f",
            },
        }));
        let long_tool = "\u{1F600}\"\\\n".repeat(5_000);
        let hash = h('f');
        let obs = observed(
            o.reported.action_id.as_deref(),
            Some(&ObservedAction {
                state: IN_FLIGHT,
                tool_name: &long_tool,
                same_member: false,
                outcome_row: Some(&hash),
            }),
        );
        (o, obs)
    }

    #[test]
    fn a_full_offer_parses_and_a_bare_one_fills_nulls() {
        let o = offer(&good());
        assert_eq!((o.kind.as_str(), o.key.as_str(), o.about_lct.as_deref()), ("run", "run:beat-41:3", None));
        assert_eq!(o.reported.exit, Some(0));
        assert_eq!(o.reported.result_bytes, Some(512));
        let bare = offer(&json!({"kind": "ask", "key": "a1", "reported": {"subject_sha256": h('c')}}));
        assert_eq!(bare.reported.to_value(), json!({
            "at": null, "beat": null, "ok": null, "exit": null, "subject_sha256": h('c'),
            "result_sha256": null, "result_bytes": null, "action_id": null,
        }));
        // An explicit null is the same content as an absent field.
        let nulls = offer(&json!({"kind": "ask", "key": "a1", "about_lct": null, "reported": {
            "subject_sha256": h('c'), "ok": null, "exit": null, "at": null, "action_id": null,
        }}));
        assert_eq!(nulls, bare);
    }

    #[test]
    fn the_kind_set_is_closed() {
        for k in KINDS {
            assert!(is_kind(k));
        }
        for bad in ["", "Beat", "run ", "tool_call", "seat-run"] {
            assert!(!is_kind(bad), "{bad:?}");
        }
    }

    #[test]
    fn parse_refuses_each_malformation_with_its_own_code() {
        let with = |path: &[&str], v: Value| {
            let mut a = good();
            match path {
                [k] => a[*k] = v,
                [k, f] => a[*k][*f] = v,
                _ => unreachable!(),
            }
            refused(&a).code
        };
        assert_eq!(with(&["kind"], json!("tool_call")), code::UNKNOWN_KIND);
        assert_eq!(with(&["kind"], json!(7)), code::UNKNOWN_KIND);
        assert_eq!(with(&["key"], json!("")), code::MISSING_KEY);
        assert_eq!(with(&["key"], Value::Null), code::MISSING_KEY);
        assert_eq!(with(&["key"], json!("k".repeat(KEY_MAX + 1))), code::FIELD_TOO_LONG);
        assert_eq!(with(&["key"], json!(7)), code::MALFORMED_FIELD);
        assert_eq!(with(&["key"], json!("a\nb")), code::MALFORMED_FIELD);
        assert_eq!(with(&["key"], json!("a\"b")), code::MALFORMED_FIELD);
        assert_eq!(with(&["key"], json!("a\\b")), code::MALFORMED_FIELD);
        assert_eq!(with(&["key"], json!("caf\u{e9}")), code::MALFORMED_FIELD);
        assert_eq!(with(&["about_lct"], json!("l".repeat(ABOUT_LCT_MAX + 1))), code::FIELD_TOO_LONG);
        assert_eq!(with(&["about_lct"], json!("")), code::MALFORMED_FIELD);
        assert_eq!(with(&["about_lct"], json!(ME)), code::ABOUT_SELF);
        assert_eq!(with(&["reported"], json!("x")), code::MALFORMED_FIELD);
        assert_eq!(with(&["reported", "at"], json!("t".repeat(AT_MAX + 1))), code::FIELD_TOO_LONG);
        assert_eq!(with(&["reported", "at"], json!(1_764_583_200)), code::MALFORMED_FIELD);
        assert_eq!(with(&["reported", "beat"], json!("b".repeat(BEAT_MAX + 1))), code::FIELD_TOO_LONG);
        assert_eq!(with(&["reported", "ok"], json!("true")), code::MALFORMED_FIELD);
        assert_eq!(with(&["reported", "exit"], json!(EXIT_MAX + 1)), code::MALFORMED_FIELD);
        assert_eq!(with(&["reported", "exit"], json!(EXIT_MIN - 1)), code::MALFORMED_FIELD);
        assert_eq!(with(&["reported", "exit"], json!(1.5)), code::MALFORMED_FIELD);
        assert_eq!(with(&["reported", "exit"], json!("0")), code::MALFORMED_FIELD);
        assert_eq!(with(&["reported", "subject_sha256"], json!(h('A'))), code::MALFORMED_HEX);
        assert_eq!(with(&["reported", "result_sha256"], json!("abc")), code::MALFORMED_HEX);
        assert_eq!(with(&["reported", "result_bytes"], json!(-1)), code::MALFORMED_FIELD);
        assert_eq!(with(&["reported", "result_bytes"], json!("512")), code::MALFORMED_FIELD);
        assert_eq!(with(&["reported", "action_id"], json!("not-a-uuid")), code::MALFORMED_FIELD);
        // One spelling of an id: uppercase and unhyphenated forms are refused, not folded.
        assert_eq!(with(&["reported", "action_id"], json!("6F1C1F0E-3B0A-4C58-9D3E-0A7C9E1B2D4F")), code::MALFORMED_FIELD);
        assert_eq!(with(&["reported", "action_id"], json!("6f1c1f0e3b0a4c589d3e0a7c9e1b2d4f")), code::MALFORMED_FIELD);
        // What hestia sets is never offered, at either level.
        for k in ["seq", "reported_by", "caller_uid", "caller_basis", "observed", "schema"] {
            assert_eq!(with(&[k], json!(0)), code::UNKNOWN_ARGUMENT, "{k}");
        }
        let r = {
            let mut a = good();
            a["reported"]["tool_name"] = json!("Bash");
            refused(&a)
        };
        assert_eq!(r.code, code::UNKNOWN_ARGUMENT);
        assert_eq!(r.detail["in"], "reported");
        assert_eq!(r.detail["unknown_keys"], json!(["tool_name"]));
        // The edges of each range are accepted.
        for (f, v) in [("exit", json!(EXIT_MIN)), ("exit", json!(EXIT_MAX)), ("result_bytes", json!(u64::MAX))] {
            let mut a = good();
            a["reported"][f] = v;
            assert!(parse_offer(&a, ME).is_ok(), "{f}");
        }
    }

    #[test]
    fn each_kind_requires_only_what_it_cannot_mean_anything_without() {
        let base = |kind: &str| json!({"kind": kind, "key": "k"});
        let missing = |a: &Value| {
            let r = refused(a);
            assert_eq!(r.code, code::MISSING_FIELD, "{a}");
            r.detail["field"].as_str().unwrap().to_string()
        };
        assert_eq!(missing(&base("beat")), "reported.result_sha256");
        assert_eq!(missing(&base("run")), "reported.subject_sha256");
        assert_eq!(missing(&base("ask")), "reported.subject_sha256");
        assert_eq!(missing(&base("seat_run")), "about_lct");
        let mut seat = base("seat_run");
        seat["about_lct"] = json!("lct:web4:member:being");
        assert_eq!(missing(&seat), "reported.subject_sha256");
        seat["reported"] = json!({"subject_sha256": h('a')});
        assert_eq!(offer(&seat).about_lct.as_deref(), Some("lct:web4:member:being"));
        let mut beat = base("beat");
        beat["reported"] = json!({"result_sha256": h('a')});
        assert!(parse_offer(&beat, ME).is_ok());
        // Every kind names its requirements, and nothing requires a field outside the table.
        for k in KINDS {
            assert!(!required_for(k).is_empty(), "{k}");
            for (f, _) in required_for(k) {
                assert!(["about_lct", "reported.subject_sha256", "reported.result_sha256"].contains(f));
            }
        }
    }

    /// An unknown key's NAME is caller-chosen text; so is every offered value. Neither rides
    /// whole into a refusal envelope.
    #[test]
    fn a_refusal_envelope_is_bounded_whatever_the_arguments() {
        let envelope_len = |args: &Value| {
            let r = refused(args);
            let data = json!({"offered": offered_fields(args), "detail": r.detail, "message": r.message});
            (serde_json::to_string(&data).unwrap().len(), r)
        };
        let mut long = good();
        long["k".repeat(10_000)] = json!(1);
        let (len, r) = envelope_len(&long);
        assert!(len < 4_000, "one 10 kB key name made a {len}-byte envelope");
        assert_eq!(r.detail["unknown_key_count"], json!(1));
        assert_eq!(r.detail["unknown_keys"][0].as_str().unwrap().len(), hw::OFFERED_FIELD_MAX);

        let mut many = good();
        for i in 0..1_000 {
            many["reported"][format!("extra_{i}")] = json!(i);
        }
        let (len, r) = envelope_len(&many);
        assert!(len < 4_000, "a thousand unknown keys made a {len}-byte envelope");
        assert_eq!(r.detail["unknown_key_count"], json!(1_000));
        assert_eq!(r.detail["unknown_keys"].as_array().unwrap().len(), hw::UNKNOWN_KEYS_SHOWN_MAX);

        // Every offered value at 10 kB, and a wrong type in each place.
        let z = "z".repeat(10_000);
        let huge = json!({
            "kind": z, "key": z, "about_lct": z,
            "reported": {"at": z, "beat": z, "ok": z, "exit": z, "subject_sha256": z,
                         "result_sha256": [z], "result_bytes": {"x": z}, "action_id": z},
        });
        let (len, _) = envelope_len(&huge);
        assert!(len < 4_000, "10 kB values made a {len}-byte envelope");
        let v = offered_fields(&huge);
        assert_eq!(v["key"].as_str().unwrap().len(), hw::OFFERED_FIELD_MAX);
        assert_eq!(v["reported"]["result_sha256"], "<array>");
        assert_eq!(v["reported"]["result_bytes"], "<object>");
        assert_eq!(offered_fields(&json!({"reported": [z]}))["reported"], "<array>");
        assert_eq!(offered_fields(&json!({"reported": z}))["reported"].as_str().unwrap().len(), hw::OFFERED_FIELD_MAX);
        assert!(offered_fields(&json!({"seq": 4, "reported": {"tool_name": "x"}}))
            .to_string()
            .eq(r#"{"reported":{}}"#));
    }

    #[test]
    fn a_repeat_is_idempotent_and_different_content_under_one_key_is_a_conflict() {
        let o = offer(&good());
        assert_eq!(decide(&o, None), Decision::Append);
        let first = row(3, &o);
        assert_eq!(decide(&o, Some(first.clone())), Decision::Existing(first.clone()));
        // `observed` is not content: the same offer against a row with another reading.
        let mut seen = first.clone();
        seen.event_data["observed"] = json!({"action": {"found": false}});
        assert_eq!(decide(&o, Some(seen.clone())), Decision::Existing(seen));

        let differs = |path: &[&str], v: Value| {
            let mut a = good();
            match path {
                [k] => a[*k] = v,
                [k, f] => a[*k][*f] = v,
                _ => unreachable!(),
            }
            match decide(&offer(&a), Some(first.clone())) {
                Decision::Refuse(r) => {
                    assert_eq!(r.code, code::CONFLICT);
                    assert_eq!(r.detail["first_row"], "row-3");
                    assert_eq!(r.detail["first_seq"], 3);
                    r.detail["differing"].clone()
                }
                other => panic!("expected a conflict, got {other:?}"),
            }
        };
        assert_eq!(differs(&["kind"], json!("ask")), json!(["kind"]));
        assert_eq!(differs(&["about_lct"], json!("lct:other")), json!(["about_lct"]));
        assert_eq!(differs(&["reported", "exit"], json!(1)), json!(["reported.exit"]));
        assert_eq!(differs(&["reported", "ok"], Value::Null), json!(["reported.ok"]));
        assert_eq!(differs(&["reported", "result_sha256"], json!(h('c'))), json!(["reported.result_sha256"]));
        assert_eq!(differs(&["reported", "action_id"], Value::Null), json!(["reported.action_id"]));
    }

    #[test]
    fn the_two_keys_of_a_row_cannot_collide_across_reporters_or_spaces() {
        assert_ne!(seq_key("lct:a", 1), seq_key("lct:a", 11));
        assert_ne!(seq_key("lct:a", 1), seq_key("lct:a|1", 1));
        assert_ne!(key_key("lct:a", "x"), key_key("lct:a", "y"));
        assert_ne!(key_key("lct:a", "x"), key_key("lct:b", "x"));
        // A key spelled like a seq, or carrying the separator, lands in its own space.
        assert_ne!(key_key("lct:a", "1"), seq_key("lct:a", 1));
        assert_eq!(key_key("lct:a", "b|c").matches('|').count(), 3);
        assert_ne!(key_key("lct:a", "k"), refusal_key("lct:a", "k"));
    }

    #[test]
    fn observed_names_only_what_hestia_recorded_and_bounds_the_tool_name() {
        assert_eq!(observed(None, None), json!({"action": null}));
        assert_eq!(observed(Some("id"), None), json!({"action": {"found": false}}));
        let a = ObservedAction { state: OUTCOME, tool_name: "Bash", same_member: true, outcome_row: Some("h") };
        assert_eq!(observed(Some("id"), Some(&a)), json!({"action": {
            "found": true, "state": "outcome", "tool_name": "Bash", "same_member": true, "outcome_row": "h",
        }}));
        // No action_id offered: nothing is observed even if a record were passed.
        assert_eq!(observed(None, Some(&a)), json!({"action": null}));
        let name = observed_tool_name(&"\u{1F600}a\"\\\n".repeat(100));
        assert_eq!(name.len(), OBSERVED_TOOL_NAME_MAX, "bytes, not only chars");
        assert!(is_plain(&name));
        assert!(name.starts_with("?a???"));
    }

    #[test]
    fn a_receipt_row_is_exactly_the_v1_table() {
        let d = receipt_data(ME, 0, &offer(&good()), observed(None, None));
        let mut keys: Vec<&str> = d.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["about_lct", "caller_basis", "caller_uid", "key", "kind", "observed", "reported", "reported_by", "schema", "seq"]
        );
        let mut reported: Vec<&str> = d["reported"].as_object().unwrap().keys().map(String::as_str).collect();
        reported.sort_unstable();
        let mut want = REPORTED_KEYS.to_vec();
        want.sort_unstable();
        assert_eq!(reported, want);
        assert_eq!(d["schema"], SCHEMA);
        assert_eq!(d["reported_by"], ME);
        assert_eq!(d["caller_uid"], Value::Null);
        assert_eq!(d["caller_basis"], "token");
        assert_eq!(d["about_lct"], Value::Null);
    }

    /// The stated byte bounds hold at the largest input the rules admit.
    #[test]
    fn every_row_is_under_its_stated_byte_bound() {
        let (o, obs) = worst();
        let receipt = serde_json::to_string(&receipt_data(ME, u64::MAX, &o, obs)).unwrap();
        assert!(receipt.len() < ROW_BYTES_MAX, "worst receipt row is {} bytes", receipt.len());
        assert!(receipt.len() > ROW_BYTES_MAX / 2, "the bound is not slack: {}", receipt.len());
        // A conflict names every content field as differing.
        let other = offer(&json!({"kind": "ask", "key": o.key, "reported": {"subject_sha256": h('c')}}));
        let mut first = row(u64::MAX, &other);
        first.hash = h('e');
        let Decision::Refuse(r) = decide(&o, Some(first)) else { panic!("a conflict") };
        assert_eq!(r.detail["differing"].as_array().unwrap().len(), 2 + REPORTED_KEYS.len());
        let refusal = serde_json::to_string(&refusal_data(ME, &r, &o)).unwrap();
        assert!(refusal.len() < REFUSAL_ROW_BYTES_MAX, "worst refusal row is {} bytes", refusal.len());
        // A typical row, for the "about 1 kB" the schema states.
        let typical = serde_json::to_string(&receipt_data(ME, 4_000, &offer(&good()), observed(None, None))).unwrap();
        assert!(typical.len() < 700, "a typical row is {} bytes", typical.len());
    }

    #[test]
    fn a_read_parses_its_filters_and_refuses_each_malformation() {
        let r = parse_read(&json!({"reporter_lct": ME})).unwrap();
        assert_eq!(r, Read { reporter_lct: ME.into(), kind: None, key: None, after_seq: None, limit: hw::READ_LIMIT_MAX });
        let r = parse_read(&json!({"reporter_lct": ME, "kind": "ask", "key": "a1", "after_seq": 0, "limit": 5})).unwrap();
        assert_eq!((r.kind.as_deref(), r.key.as_deref(), r.after_seq, r.limit), (Some("ask"), Some("a1"), Some(0), 5));
        let bad = |a: Value| parse_read(&a).unwrap_err().code;
        assert_eq!(bad(json!({})), code::MISSING_REPORTER);
        assert_eq!(bad(json!({"reporter_lct": " "})), code::MISSING_REPORTER);
        assert_eq!(bad(json!({"reporter_lct": "r".repeat(REPORTER_LCT_MAX + 1)})), code::MISSING_REPORTER);
        assert_eq!(bad(json!({"reporter_lct": ME, "kind": "x"})), code::UNKNOWN_KIND);
        assert_eq!(bad(json!({"reporter_lct": ME, "key": "k".repeat(KEY_MAX + 1)})), code::FIELD_TOO_LONG);
        assert_eq!(bad(json!({"reporter_lct": ME, "after_seq": -1})), code::MALFORMED_SEQ);
        assert_eq!(bad(json!({"reporter_lct": ME, "limit": 0})), code::MALFORMED_LIMIT);
        assert_eq!(bad(json!({"reporter_lct": ME, "limit": hw::READ_LIMIT_MAX + 1})), code::MALFORMED_LIMIT);
        assert_eq!(bad(json!({"reporter_lct": ME, "from_seq": 0})), code::UNKNOWN_ARGUMENT);
        let mut many = json!({"reporter_lct": ME});
        for i in 0..1_000 {
            many[format!("{i:04}{}", "z".repeat(5_000))] = json!(i);
        }
        let r = parse_read(&many).unwrap_err();
        let len = serde_json::to_string(&json!({"m": r.message, "d": r.detail})).unwrap().len();
        assert!(len < 4_000, "a thousand long unknown keys made a {len}-byte envelope");
    }

    #[test]
    fn a_read_admits_by_kind_and_strictly_after_seq() {
        let run = row(2, &offer(&good()));
        let read = |kind: Option<&str>, after: Option<u64>| Read {
            reporter_lct: ME.into(), kind: kind.map(str::to_string), key: None, after_seq: after, limit: 10,
        };
        assert!(read_admits(&read(None, None), &run));
        assert!(read_admits(&read(Some("run"), Some(1)), &run));
        assert!(!read_admits(&read(Some("ask"), None), &run));
        assert!(!read_admits(&read(None, Some(2)), &run), "after_seq is exclusive");
        let mut other = run.clone();
        other.event_type = REFUSED_EVENT.into();
        assert!(!read_admits(&read(None, None), &other));
    }
}
