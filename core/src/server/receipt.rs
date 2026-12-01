//! `action_receipt` v1 — a proven session reports that an act ended, as one bounded chain row
//! of digests and outcomes (entity accounts S2a, receipts; SAGE #834). Schema proposed and
//! settled in shared-context/forum:
//! `legion-to-fleet-entity-accounts-action-receipt-schema-v1-2026-12-01.md`, amended by
//! `legion-to-sprout-…-schema-v1-settled-…`, `legion-to-nomad-…-schema-v1-review-reply-…` and
//! `legion-to-cbp-…-schema-v1-seat-side-…` (same date). Where they differ the amendments win.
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
//! | `key` | reporter | the reporter's own id for this receipt, 1..=[`KEY_MAX`] chars; unique per `(reported_by, key)` |
//! | `about_lct` | reporter | whose act it was when not the reporter's own; else `null` |
//! | `reported.at` | reporter | when the act ended by the reporter's clock; text, never parsed, never used for a window |
//! | `reported.beat` | reporter | the beat's id |
//! | `reported.ok`, `reported.exit` | reporter | outcome; both `null` on a `seat_decline` |
//! | `reported.subject_sha256` | reporter | what was acted on |
//! | `reported.result_sha256`, `reported.result_bytes` | reporter | digest and size of the output or beat record line |
//! | `reported.peer_sha256` | reporter | on `ask` only: sha256 of the peer key the ask went to |
//! | `reported.answers` | reporter | on `seat_run` / `seat_decline` only: the conversation seqs this answers |
//! | `reported.ran_as_uid` | reporter | on `seat_run` only, and the key is present ONLY there: the uid the file ran as, `null` = as the seat itself |
//! | `reported.action_id` | reporter | the hestia action this receipt closes, when there is one |
//! | `observed.action` | hestia | `null`, or hestia's own record of `reported.action_id` |
//!
//! **Standing.** `kind`, `key`, `about_lct` and everything under `reported` are the
//! reporter's word: hestia checks their shape and nothing else. It does not check that
//! `about_lct` names anyone, that `answers` names real turns, or that `ran_as_uid` is the uid
//! anything ran as. `seq`, `reported_by`, `caller_*` and `observed` hestia set itself.
//!
//! **What each kind carries** ([`field_rules`]; a breach is [`code::FIELD`], not written):
//!
//! | kind | required | must be null / absent |
//! |---|---|---|
//! | `beat` | `result_sha256` | `peer_sha256`, `answers`, `ran_as_uid` |
//! | `run` | `subject_sha256` | `peer_sha256`, `answers`, `ran_as_uid` |
//! | `ask` | `subject_sha256`, `peer_sha256` | `answers`, `ran_as_uid` |
//! | `seat_run` | `about_lct`, `subject_sha256`, `answers`, the `ran_as_uid` key | `peer_sha256` |
//! | `seat_decline` | `about_lct`, `subject_sha256`, `answers` | `ok`, `exit`, `peer_sha256`, `ran_as_uid` |
//!
//! The rules, which [`parse_offer`] and [`decide`] hold without a daemon:
//!
//! - **A repeat of the same `key` with the same content** (`kind`, `about_lct`, `reported`)
//!   returns the first row and appends nothing. An absent field and an explicit `null` are
//!   one content, with one exception: `ran_as_uid` on a `seat_run`, where the key must be
//!   offered and its absence is a refusal. `observed` is not content: it is hestia's reading
//!   at the first append and is not taken again.
//! - **A repeat of the same `key` with different content** is [`code::CONFLICT`], and that
//!   refusal is written at most ONCE per `(reporter, key)` ([`REFUSED_EVENT`]). It is the one
//!   refusal that is evidence.
//! - **Every other refusal is returned and NOT written** (hestia #1758 keeps refusal rows
//!   bounded): there is no receipt for it to contradict.
//! - **Every field is capped**, and every reporter string is printable ASCII without `"` or
//!   `\`, so a row's bytes are its characters: a receipt row is under [`ROW_BYTES_MAX`] and
//!   a refusal row under [`REFUSAL_ROW_BYTES_MAX`], whatever the input.
//!
//! **Three keys name one row**, all bound in the transaction that inserts it
//! (`append_once_aliased`): [`seq_key`] (the reporter's nth receipt), [`key_key`] (the
//! receipt under the reporter's key) and [`about_key`] (the nth receipt ABOUT its subject,
//! where the subject is `about_lct`, or the reporter when that is null — [`subject_of`]).
//! Each of the two numbered indexes grows only at `last + 1` under the state lock, so its
//! positions are always exactly `0..=L` and `L` is found by the history witness's galloping
//! search ([`super::history_witness::last_witnessed`]); hestia keeps no counter. The about
//! position is an index only: it is not on the row.
//!
//! **Reading** ([`parse_read`]). By `reported_by`, by `about_lct`, or both. "About X" is
//! `about_lct == X`, or `about_lct` null and `reported_by == X` — exactly X's about index, so
//! a being finds its own rows and its seat's rows about it in one walk. With both selectors
//! the reporter's index is walked and filtered. `since` compares hestia's own row time,
//! never `reported.at`.
//! `about_lct` is compared as written: hestia does not canonicalize it, so the about index
//! joins only when the reporter spells the subject exactly as the subject's own rows'
//! `reported_by` does (a seat should copy it from there).
//!
//! **Rules for a reader that decides something** (hestia enforces none of these):
//!
//! - *Filter by reporter.* Anyone with a proven session can append a row about anyone. A
//!   `seat_run` or `seat_decline` counts only when `reported_by` is the being's seat; `ask`,
//!   `run` and `beat` rows about a being count only when `reported_by` is that being.
//! - *Windows use hestia's time*: the chain row's timestamp, not `reported.at`.
//! - *"Did this run as the being"* is `reported.ran_as_uid`, not `reported_by`; exit codes
//!   from the two routes are not comparable.
//! - *Omission* (a send with no receipt) is found by joining the `member_notice` rows that
//!   `hestia_member_notify` writes to `ask` rows, on `member_notice.operation_id` =
//!   `ask.reported.action_id`, AND the notice's sender is the `ask` row's reporter: the
//!   member LCT of `member_notice.from_plugin_id` equals `ask.reported_by`. `operation_id`
//!   is unique only per sender (`member_notify_operation_event_key` scopes it by namespace
//!   and sender plugin), so without the sender term another member's notice that carries
//!   the same UUID would count as cover. That join needs the sender to mint it: for each send the
//!   harness passes a fresh lowercase UUID as `operation_id` to `hestia_member_notify` and
//!   reports the same value as the `ask` row's `action_id`. (A send is not a hestia action:
//!   `hestia_member_notify` takes no `begin_action`, and its `member_notice` row records no
//!   action id, so no action id could join.) An `ask` row's `observed.action` therefore
//!   reads `{"found": false}` by design; that is expected and evidence of nothing. A send
//!   made without an `operation_id` cannot be checked for omission. hestia stores the id
//!   and does not join.
//! - *The append tool is never in a being's offered tool set*; only the harness appends,
//!   after the act. hestia cannot enforce this: the harness and the model are one session.
//!
//! **Digests are unsalted in v1.** A short ask text can be recovered from `subject_sha256`,
//! and `peer_sha256` more easily still, since the fleet's peer names are a small known set:
//! on an open read, who a being asks is effectively public. A digest of a public file shows
//! any reader the being ran exactly that file. The fix is a v2 keyed digest in a new field,
//! for ask text and peer names only, never for `subject_sha256` on `seat_*` rows.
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
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const SCHEMA: &str = "hestia:action-receipt:v1";
/// A reported act. Reserved: `hestia_request_witness` cannot forge it.
pub const RECEIPT_EVENT: &str = "action_receipt";
/// A refused conflicting repeat. Reserved, for the same reason.
pub const REFUSED_EVENT: &str = "action_receipt_refused";
/// The closed v1 kind set. A new kind is a v2 change.
pub const KINDS: [&str; 5] = ["beat", "run", "seat_run", "seat_decline", "ask"];
pub const KEY_MAX: usize = 128;
pub const BEAT_MAX: usize = 128;
/// A member LCT is 40 chars today; the cap leaves room for a longer form.
pub const ABOUT_LCT_MAX: usize = 128;
pub const AT_MAX: usize = 64;
/// `reported.exit` is an i32: every POSIX status and negated signal, and a Windows status.
pub const EXIT_MIN: i64 = i32::MIN as i64;
pub const EXIT_MAX: i64 = i32::MAX as i64;
/// `reported.answers` holds 1..=this many conversation seqs.
pub const ANSWERS_MAX: usize = 16;
/// Each of `reported.answers` is in `0..=this` (a u32: ten digits at most on the row).
pub const ANSWER_SEQ_MAX: u64 = u32::MAX as u64;
/// `reported.ran_as_uid` is in `0..=this`: a kernel uid is a u32.
pub const UID_MAX: u64 = u32::MAX as u64;
/// Bound on the tool name copied from hestia's action record (caller text at begin).
pub const OBSERVED_TOOL_NAME_MAX: usize = 64;
/// How many of the newest `outcome` rows the `observed.action` lookup reads.
pub const OBSERVED_OUTCOME_WINDOW: u64 = 512;
/// Bound on an LCT a read names: it is spliced into a lookup key.
pub const READ_LCT_MAX: usize = hw::OFFERED_FIELD_MAX;
/// Rows one read returns when `limit` is not given.
pub const READ_LIMIT_DEFAULT: u64 = 200;
/// Index positions one read examines, however few rows pass its filters.
pub const READ_SCAN_MAX: u64 = hw::READ_LIMIT_MAX;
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
    "peer_sha256",
    "answers",
    "ran_as_uid",
    "action_id",
];
/// The keys `hestia_receipts` honours.
pub const READ_ACCEPTED_KEYS: &[&str] = &[
    "reported_by",
    "about_lct",
    "kind",
    "key",
    "since",
    "limit",
    "cursor",
    "session_id",
    "sessionId",
];

/// Refusal codes. Each is stable wire vocabulary for the harness side.
pub mod code {
    /// Same reporter, same key, different content. The ONE recorded refusal.
    pub const CONFLICT: &str = "receipt.conflict";
    pub const UNKNOWN_ARGUMENT: &str = "receipt.unknown_argument";
    pub const UNKNOWN_KIND: &str = "receipt.unknown_kind";
    pub const MISSING_KEY: &str = "receipt.missing_key";
    /// A field this kind requires is missing, or one it must not carry is set
    /// (see [`super::field_rules`]).
    pub const FIELD: &str = "receipt.field";
    pub const FIELD_TOO_LONG: &str = "receipt.field_too_long";
    pub const MALFORMED_FIELD: &str = "receipt.malformed_field";
    pub const MALFORMED_HEX: &str = "receipt.malformed_hex";
    /// `about_lct` names the reporter: its own act is `about_lct` absent, one spelling only.
    pub const ABOUT_SELF: &str = "receipt.about_self";
    /// No proven session: there is no reporter to own a row.
    pub const UNATTRIBUTED: &str = "receipt.unattributed";
    /// The session's member maps to no LCT (a synthetic member).
    pub const NO_ENTITY: &str = "receipt.no_entity";
    /// A read names neither `reported_by` nor `about_lct`.
    pub const MISSING_SELECTOR: &str = "receipt.missing_selector";
    pub const MALFORMED_SINCE: &str = "receipt.malformed_since";
    pub const MALFORMED_CURSOR: &str = "receipt.malformed_cursor";
    pub const MALFORMED_LIMIT: &str = "receipt.malformed_limit";
}

/// The reporter's word, validated field by field. [`field_rules`] names what each kind must
/// and must not carry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reported {
    pub at: Option<String>,
    pub beat: Option<String>,
    pub ok: Option<bool>,
    pub exit: Option<i64>,
    pub subject_sha256: Option<String>,
    pub result_sha256: Option<String>,
    pub result_bytes: Option<u64>,
    pub peer_sha256: Option<String>,
    /// As offered: order is kept, and is content.
    pub answers: Option<Vec<u64>>,
    /// `None`: the key was not offered. `Some(None)`: offered as null (ran as the seat).
    pub ran_as_uid: Option<Option<u64>>,
    /// Canonical lowercase hyphenated UUID.
    pub action_id: Option<String>,
}

impl Reported {
    /// The row's `reported` object: every one of [`REPORTED_KEYS`], `null` when not offered,
    /// so "absent" and "null" are one content — except `ran_as_uid`, which is on the row
    /// only when its key was offered (a `seat_run`), because there `null` says something.
    pub fn to_value(&self) -> Value {
        let mut v = json!({
            "at": self.at,
            "beat": self.beat,
            "ok": self.ok,
            "exit": self.exit,
            "subject_sha256": self.subject_sha256,
            "result_sha256": self.result_sha256,
            "result_bytes": self.result_bytes,
            "peer_sha256": self.peer_sha256,
            "answers": self.answers,
            "action_id": self.action_id,
        });
        if let Some(uid) = self.ran_as_uid {
            v["ran_as_uid"] = json!(uid);
        }
        v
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

/// What a kind demands of one field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// The kind cannot be meaningful without it. For `reported.ran_as_uid` this is the KEY:
    /// an explicit null satisfies it.
    Required,
    /// The field belongs to another kind: null or absent here. For `reported.ran_as_uid`
    /// the key itself must be absent, since its null has a meaning.
    NotAllowed,
}

/// What `kind` requires and forbids, as `(field, need)`. Kept minimal: a `beat` row exists to
/// carry the beat record's digest; the others exist to say WHAT was acted on; an `ask` says
/// to whom; a `seat_*` row is a seat's answer to named turns about someone else; a decline
/// ran nothing, so it has no outcome.
pub fn field_rules(kind: &str) -> &'static [(&'static str, Need)] {
    use Need::{NotAllowed, Required};
    match kind {
        "beat" => &[
            ("reported.result_sha256", Required),
            ("reported.peer_sha256", NotAllowed),
            ("reported.answers", NotAllowed),
            ("reported.ran_as_uid", NotAllowed),
        ],
        "run" => &[
            ("reported.subject_sha256", Required),
            ("reported.peer_sha256", NotAllowed),
            ("reported.answers", NotAllowed),
            ("reported.ran_as_uid", NotAllowed),
        ],
        "ask" => &[
            ("reported.subject_sha256", Required),
            ("reported.peer_sha256", Required),
            ("reported.answers", NotAllowed),
            ("reported.ran_as_uid", NotAllowed),
        ],
        "seat_run" => &[
            ("about_lct", Required),
            ("reported.subject_sha256", Required),
            ("reported.answers", Required),
            ("reported.ran_as_uid", Required),
            ("reported.peer_sha256", NotAllowed),
        ],
        "seat_decline" => &[
            ("about_lct", Required),
            ("reported.subject_sha256", Required),
            ("reported.answers", Required),
            ("reported.ok", NotAllowed),
            ("reported.exit", NotAllowed),
            ("reported.peer_sha256", NotAllowed),
            ("reported.ran_as_uid", NotAllowed),
        ],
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

/// A second key of the same row: `(reporter, key)`. The reporter's key rides as its
/// sha256, so no character of it can be read as a separator.
pub fn key_key(reporter_lct: &str, key: &str) -> String {
    format!("action_receipt:v1|key|{reporter_lct}|{}", key_digest(key))
}

/// A third key of the same row: its position `n` among the receipts about `subject_lct`
/// ([`subject_of`]). `n` is all digits and last, so a `|` inside the subject (reporter text)
/// cannot make two `(subject, n)` pairs spell one key.
pub fn about_key(subject_lct: &str, n: u64) -> String {
    format!("action_receipt:v1|about|{subject_lct}|{n}")
}

/// Whose act a receipt is about: `about_lct`, or the reporter when that is null.
pub fn subject_of<'a>(reporter_lct: &'a str, offer: &'a Offer) -> &'a str {
    offer.about_lct.as_deref().unwrap_or(reporter_lct)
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

/// An optional integer in `0..=max`.
fn bounded_u64(v: Option<&Value>, field: &str, max: u64) -> Result<Option<u64>, Refusal> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_u64() {
            Some(n) if n <= max => Ok(Some(n)),
            _ => Err(malformed(field, &format!("an integer in 0..={max}, or null"))),
        },
    }
}

/// `reported.answers`: 1..=[`ANSWERS_MAX`] distinct integers in `0..=`[`ANSWER_SEQ_MAX`].
/// Shape only: hestia does not know what a conversation seq is.
fn parse_answers(v: Option<&Value>) -> Result<Option<Vec<u64>>, Refusal> {
    let field = "reported.answers";
    let want = format!(
        "a list of 1 to {ANSWERS_MAX} distinct integers in 0..={ANSWER_SEQ_MAX}, or null"
    );
    let items = match v {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(items)) => items,
        Some(_) => return Err(malformed(field, &want)),
    };
    if items.len() > ANSWERS_MAX {
        return Err(Refusal::new(
            code::FIELD_TOO_LONG,
            format!("{field} has at most {ANSWERS_MAX} entries"),
            json!({"field": field, "max": ANSWERS_MAX}),
        ));
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match item.as_u64() {
            Some(n) if n <= ANSWER_SEQ_MAX && !out.contains(&n) => out.push(n),
            _ => return Err(malformed(field, &want)),
        }
    }
    if out.is_empty() {
        return Err(malformed(field, &want));
    }
    Ok(Some(out))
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
    // The one field whose KEY matters: offered-as-null is kept apart from not offered.
    let ran_as_uid = match obj.get("ran_as_uid") {
        None => None,
        v => Some(bounded_u64(v, "reported.ran_as_uid", UID_MAX)?),
    };
    Ok(Reported {
        at: text(obj.get("at"), "reported.at", AT_MAX)?,
        beat: text(obj.get("beat"), "reported.beat", BEAT_MAX)?,
        ok,
        exit,
        subject_sha256: hex64(obj.get("subject_sha256"), "reported.subject_sha256")?,
        result_sha256: hex64(obj.get("result_sha256"), "reported.result_sha256")?,
        result_bytes: bounded_u64(obj.get("result_bytes"), "reported.result_bytes", u64::MAX)?,
        peer_sha256: hex64(obj.get("peer_sha256"), "reported.peer_sha256")?,
        answers: parse_answers(obj.get("answers"))?,
        ran_as_uid,
        action_id,
    })
}

/// Whether `field` (a [`field_rules`] name) is set on this offer. `reported.ran_as_uid` is
/// set when its key was offered, null or not.
fn is_set(field: &str, about_lct: Option<&str>, r: &Reported) -> bool {
    match field {
        "about_lct" => about_lct.is_some(),
        "reported.ok" => r.ok.is_some(),
        "reported.exit" => r.exit.is_some(),
        "reported.subject_sha256" => r.subject_sha256.is_some(),
        "reported.result_sha256" => r.result_sha256.is_some(),
        "reported.peer_sha256" => r.peer_sha256.is_some(),
        "reported.answers" => r.answers.is_some(),
        "reported.ran_as_uid" => r.ran_as_uid.is_some(),
        _ => false,
    }
}

/// Validate the arguments into an [`Offer`]. Order: unknown keys, kind, key, about_lct,
/// reported, then what the kind requires and forbids. `reporter_lct` is the session's, for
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
    for (field, need) in field_rules(&kind) {
        let set = is_set(field, about_lct.as_deref(), &reported);
        let (breach, rule, message) = match need {
            Need::Required => (!set, "required", format!("a {kind} receipt requires {field}")),
            Need::NotAllowed => (
                set,
                "not_allowed",
                format!("a {kind} receipt does not carry {field}: leave it out"),
            ),
        };
        if breach {
            return Err(Refusal::new(
                code::FIELD,
                message,
                json!({"kind": kind, "field": field, "rule": rule}),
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
        if have != want["reported"].get(*k).unwrap_or(&Value::Null) {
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

/// Which of a row's two numbered indexes a read walks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Index {
    /// One reporter's receipts, by `seq` ([`seq_key`]).
    Reporter,
    /// The receipts about one subject ([`about_key`]).
    About,
}

impl Index {
    pub fn as_str(self) -> &'static str {
        match self {
            Index::Reporter => "reporter",
            Index::About => "about",
        }
    }

    fn letter(self) -> char {
        match self {
            Index::Reporter => 'r',
            Index::About => 'a',
        }
    }
}

/// Where a read continues: the next position to examine in an index. On the wire it is
/// `"r:<n>"` or `"a:<n>"`; a reader passes back what it was given and does not build one.
pub fn cursor(index: Index, position: u64) -> String {
    format!("{}:{position}", index.letter())
}

fn parse_cursor(s: &str, index: Index) -> Option<u64> {
    let (letter, position) = s.split_once(':')?;
    let n: u64 = position.parse().ok()?;
    (letter.len() == 1 && letter.starts_with(index.letter()) && n.to_string() == position)
        .then_some(n)
}

/// A well-formed `hestia_receipts` read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Read {
    pub reported_by: Option<String>,
    pub about_lct: Option<String>,
    pub kind: Option<String>,
    pub key: Option<String>,
    /// Compared with hestia's own row time, never `reported.at`.
    pub since: Option<DateTime<Utc>>,
    pub limit: u64,
    /// The position to start from, from a previous reply's `next`.
    pub start: Option<u64>,
}

impl Read {
    /// The reporter's index whenever a reporter is named: nobody but the reporter can add
    /// to it. The about index only for an about-only read.
    pub fn index(&self) -> Index {
        if self.reported_by.is_some() { Index::Reporter } else { Index::About }
    }

    /// The lookup key of position `n` in the index this read walks.
    pub fn index_key(&self, n: u64) -> String {
        match (&self.reported_by, &self.about_lct) {
            (Some(r), _) => seq_key(r, n),
            (None, Some(a)) => about_key(a, n),
            (None, None) => unreachable!("parse_read requires a selector"),
        }
    }
}

fn read_lct(args: &Value, field: &str) -> Result<Option<String>, Refusal> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.trim().is_empty() && s.chars().count() <= READ_LCT_MAX => {
            Ok(Some(s.clone()))
        }
        Some(_) => Err(malformed(
            field,
            &format!("a non-empty string of at most {READ_LCT_MAX} characters"),
        )),
    }
}

/// Validate a read. Order: unknown keys, selectors, kind, key, since, limit, cursor.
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
    let reported_by = read_lct(args, "reported_by")?;
    let about_lct = read_lct(args, "about_lct")?;
    if reported_by.is_none() && about_lct.is_none() {
        return Err(Refusal::new(
            code::MISSING_SELECTOR,
            "name reported_by (whose receipts), about_lct (receipts about whom), or both",
            json!({"selectors": ["reported_by", "about_lct"]}),
        ));
    }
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
    if key.is_some() && reported_by.is_none() {
        return Err(malformed(
            "key",
            "given with reported_by: a key is unique per reporter, not across reporters",
        ));
    }
    let since = match args.get("since") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.len() <= AT_MAX => Some(
            DateTime::parse_from_rfc3339(s).map_err(|_| since_refusal())?.with_timezone(&Utc),
        ),
        Some(_) => return Err(since_refusal()),
    };
    let limit = match args.get("limit") {
        None | Some(Value::Null) => READ_LIMIT_DEFAULT,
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
    let mut read = Read { reported_by, about_lct, kind, key, since, limit, start: None };
    read.start = match args.get("cursor") {
        None | Some(Value::Null) => None,
        Some(Value::String(c)) if read.key.is_none() => match parse_cursor(c, read.index()) {
            Some(n) => Some(n),
            None => return Err(cursor_refusal()),
        },
        Some(_) => return Err(cursor_refusal()),
    };
    Ok(read)
}

fn since_refusal() -> Refusal {
    Refusal::new(
        code::MALFORMED_SINCE,
        "since must be an RFC 3339 timestamp (as a chain row's own timestamp is written); it \
         is compared with hestia's row time, never with reported.at",
        json!({"field": "since"}),
    )
}

fn cursor_refusal() -> Refusal {
    Refusal::new(
        code::MALFORMED_CURSOR,
        "cursor must be the `next` of a previous reply to a read with the same selectors, \
         and is not used with key",
        json!({"field": "cursor"}),
    )
}

/// Whether a receipt row passes every filter of a read. Each filter is checked on the row
/// itself, whichever index led to it.
pub fn read_admits(read: &Read, row: &ChainEntry) -> bool {
    if row.event_type != RECEIPT_EVENT {
        return false;
    }
    let field = |k: &str| row.event_data.get(k).and_then(Value::as_str);
    let reporter_ok = read.reported_by.as_deref().is_none_or(|r| field("reported_by") == Some(r));
    // "About X": about_lct is X, or the row is X's own (about_lct null, reported_by X).
    let about_ok = read.about_lct.as_deref().is_none_or(|a| match field("about_lct") {
        Some(about) => about == a,
        None => field("reported_by") == Some(a),
    });
    let kind_ok = read.kind.as_deref().is_none_or(|k| field("kind") == Some(k));
    let since_ok = read.since.is_none_or(|t| row.timestamp >= t);
    reporter_ok && about_ok && kind_ok && since_ok
}

/// The smallest `i` in `0..count` where `at_or_after(i)` holds, or `count`; by bisection, so
/// it assumes the predicate is false then true along the index. Used to start a `since` read
/// without walking the rows before it. Row times are hestia's clock at append and an index
/// is in append order, so the assumption is "the clock did not step back"; a row a step
/// back hid is one this start can skip. [`read_admits`] still checks every returned row.
pub fn first_where<F>(count: u64, mut at_or_after: F) -> anyhow::Result<u64>
where
    F: FnMut(u64) -> anyhow::Result<bool>,
{
    let (mut lo, mut hi) = (0u64, count);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if at_or_after(mid)? {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    Ok(lo)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "lct:web4:member:0123456789abcdef01234567";
    const BEING: &str = "lct:web4:member:76543210fedcba9876543210";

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

    /// The smallest well-formed offer of each kind.
    fn minimal(kind: &str) -> Value {
        match kind {
            "beat" => json!({"kind": "beat", "key": "k", "reported": {"result_sha256": h('a')}}),
            "run" => json!({"kind": "run", "key": "k", "reported": {"subject_sha256": h('a')}}),
            "ask" => json!({"kind": "ask", "key": "k", "reported": {"subject_sha256": h('a'), "peer_sha256": h('d')}}),
            "seat_run" => json!({"kind": "seat_run", "key": "k", "about_lct": BEING, "reported": {
                "subject_sha256": h('a'), "answers": [7], "ran_as_uid": null,
            }}),
            "seat_decline" => json!({"kind": "seat_decline", "key": "k", "about_lct": BEING, "reported": {
                "subject_sha256": h('a'), "answers": [7],
            }}),
            other => panic!("no such kind {other}"),
        }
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

    /// The largest offer the rules admit (a `seat_run`: it alone carries `answers` and
    /// `ran_as_uid`, which outweigh an `ask`'s `peer_sha256`), and the largest `observed`.
    fn worst() -> (Offer, Value) {
        let answers: Vec<u64> = (0..ANSWERS_MAX as u64).map(|i| ANSWER_SEQ_MAX - i).collect();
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
                "answers": answers,
                "ran_as_uid": UID_MAX,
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
        let bare = offer(&minimal("ask"));
        assert_eq!(bare.reported.to_value(), json!({
            "at": null, "beat": null, "ok": null, "exit": null, "subject_sha256": h('a'),
            "result_sha256": null, "result_bytes": null, "peer_sha256": h('d'), "answers": null,
            "action_id": null,
        }));
        // An explicit null is the same content as an absent field.
        let mut nulls = minimal("ask");
        nulls["about_lct"] = Value::Null;
        for f in ["ok", "exit", "at", "action_id", "answers", "result_sha256"] {
            nulls["reported"][f] = Value::Null;
        }
        assert_eq!(offer(&nulls), bare);
    }

    #[test]
    fn the_kind_set_is_closed() {
        for k in KINDS {
            assert!(is_kind(k));
            assert!(parse_offer(&minimal(k), ME).is_ok(), "{k}");
        }
        for bad in ["", "Beat", "run ", "tool_call", "seat-run", "seat_declined"] {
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
        assert_eq!(with(&["reported", "peer_sha256"], json!("legion")), code::MALFORMED_HEX);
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
    fn answers_and_ran_as_uid_are_shape_checked_and_bounded() {
        let seat = |f: &str, v: Value| {
            let mut a = minimal("seat_run");
            a["reported"][f] = v;
            parse_offer(&a, ME)
        };
        let code_of = |r: Result<Offer, Refusal>| r.unwrap_err().code;
        let full: Vec<u64> = (0..ANSWERS_MAX as u64).collect();
        assert_eq!(seat("answers", json!(full)).unwrap().reported.answers, Some(full.clone()));
        // Order is kept as offered: it is the reporter's list, not hestia's to sort.
        assert_eq!(seat("answers", json!([9, 3, 5])).unwrap().reported.answers, Some(vec![9, 3, 5]));
        assert_eq!(seat("answers", json!([0, ANSWER_SEQ_MAX])).unwrap().reported.answers, Some(vec![0, ANSWER_SEQ_MAX]));
        let mut over = full.clone();
        over.push(99);
        assert_eq!(code_of(seat("answers", json!(over))), code::FIELD_TOO_LONG);
        assert_eq!(code_of(seat("answers", json!((0..10_000).collect::<Vec<u64>>()))), code::FIELD_TOO_LONG);
        for bad in [json!([]), json!([3, 3]), json!([-1]), json!([1.5]), json!(["3"]), json!([ANSWER_SEQ_MAX + 1]), json!(3), json!("3"), json!({"0": 3}), json!([[3]])] {
            assert_eq!(code_of(seat("answers", bad.clone())), code::MALFORMED_FIELD, "{bad}");
        }
        // ran_as_uid: null (ran as the seat) and an integer are both kept, and kept apart.
        assert_eq!(seat("ran_as_uid", Value::Null).unwrap().reported.ran_as_uid, Some(None));
        assert_eq!(seat("ran_as_uid", json!(1001)).unwrap().reported.ran_as_uid, Some(Some(1001)));
        assert_eq!(seat("ran_as_uid", json!(0)).unwrap().reported.ran_as_uid, Some(Some(0)));
        assert_eq!(seat("ran_as_uid", json!(UID_MAX)).unwrap().reported.ran_as_uid, Some(Some(UID_MAX)));
        for bad in [json!(UID_MAX + 1), json!(-1), json!(1.5), json!("1001"), json!([1001])] {
            assert_eq!(code_of(seat("ran_as_uid", bad.clone())), code::MALFORMED_FIELD, "{bad}");
        }
        // On the row: null is written for a seat_run, and the key is absent on other kinds.
        assert_eq!(offer(&minimal("seat_run")).reported.to_value()["ran_as_uid"], Value::Null);
        assert!(offer(&minimal("seat_run")).reported.to_value().as_object().unwrap().contains_key("ran_as_uid"));
        for k in ["beat", "run", "ask", "seat_decline"] {
            assert!(!offer(&minimal(k)).reported.to_value().as_object().unwrap().contains_key("ran_as_uid"), "{k}");
        }
    }

    /// The settled per-kind table: each required field missing, and each foreign field set,
    /// is `receipt.field`, naming the kind, the field and which rule.
    #[test]
    fn each_kind_requires_and_refuses_exactly_what_the_settled_schema_says() {
        let breach = |a: &Value| {
            let r = refused(a);
            assert_eq!(r.code, code::FIELD, "{a}");
            assert_eq!(r.detail["kind"], a["kind"]);
            (r.detail["field"].as_str().unwrap().to_string(), r.detail["rule"].as_str().unwrap().to_string())
        };
        let without = |kind: &str, field: &str| {
            let mut a = minimal(kind);
            match field.strip_prefix("reported.") {
                Some(f) => a["reported"].as_object_mut().unwrap().remove(f),
                None => a.as_object_mut().unwrap().remove(field),
            };
            a
        };
        let with = |kind: &str, field: &str, v: Value| {
            let mut a = minimal(kind);
            match field.strip_prefix("reported.") {
                Some(f) => a["reported"][f] = v,
                None => a[field] = v,
            }
            a
        };
        // A value that is well-formed for each field, so only the kind rule can refuse it.
        let sample = |field: &str| match field {
            "about_lct" => json!(BEING),
            "reported.ok" => json!(true),
            "reported.exit" => json!(0),
            "reported.answers" => json!([1, 2]),
            "reported.ran_as_uid" => json!(1001),
            _ => json!(h('e')),
        };
        let required: [(&str, &[&str]); 5] = [
            ("beat", &["reported.result_sha256"]),
            ("run", &["reported.subject_sha256"]),
            ("ask", &["reported.subject_sha256", "reported.peer_sha256"]),
            ("seat_run", &["about_lct", "reported.subject_sha256", "reported.answers", "reported.ran_as_uid"]),
            ("seat_decline", &["about_lct", "reported.subject_sha256", "reported.answers"]),
        ];
        let not_allowed: [(&str, &[&str]); 5] = [
            ("beat", &["reported.peer_sha256", "reported.answers", "reported.ran_as_uid"]),
            ("run", &["reported.peer_sha256", "reported.answers", "reported.ran_as_uid"]),
            ("ask", &["reported.answers", "reported.ran_as_uid"]),
            ("seat_run", &["reported.peer_sha256"]),
            ("seat_decline", &["reported.ok", "reported.exit", "reported.peer_sha256", "reported.ran_as_uid"]),
        ];
        for (kind, fields) in required {
            for field in fields {
                assert_eq!(breach(&without(kind, field)), (field.to_string(), "required".into()), "{kind}");
                // An explicit null does not satisfy a requirement, except the ran_as_uid key.
                let nulled = parse_offer(&with(kind, field, Value::Null), ME);
                assert_eq!(nulled.is_ok(), *field == "reported.ran_as_uid", "{kind} {field}");
            }
        }
        for (kind, fields) in not_allowed {
            for field in fields {
                assert_eq!(breach(&with(kind, field, sample(field))), (field.to_string(), "not_allowed".into()), "{kind}");
                // Null is "not set" — except ran_as_uid, whose null means "ran as the seat".
                let nulled = parse_offer(&with(kind, field, Value::Null), ME);
                assert_eq!(nulled.is_ok(), *field != "reported.ran_as_uid", "{kind} {field}");
            }
        }
        // The two tables above ARE the rules: nothing more, nothing less.
        for kind in KINDS {
            let mut want: Vec<(&str, Need)> = Vec::new();
            want.extend(required.iter().find(|(k, _)| *k == kind).unwrap().1.iter().map(|f| (*f, Need::Required)));
            want.extend(not_allowed.iter().find(|(k, _)| *k == kind).unwrap().1.iter().map(|f| (*f, Need::NotAllowed)));
            let mut have = field_rules(kind).to_vec();
            have.sort_by_key(|(f, _)| *f);
            want.sort_by_key(|(f, _)| *f);
            assert_eq!(have, want, "{kind}");
        }
        // What no rule names stays optional on every kind: ok and exit on a run or a
        // seat_run, about_lct on a being's own kinds.
        assert!(parse_offer(&with("seat_run", "reported.exit", json!(3)), ME).is_ok());
        assert!(parse_offer(&with("run", "about_lct", json!(BEING)), ME).is_ok());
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
                         "result_sha256": [z], "result_bytes": {"x": z}, "peer_sha256": z,
                         "answers": (0..10_000).collect::<Vec<u64>>(), "ran_as_uid": z, "action_id": z},
        });
        let (len, _) = envelope_len(&huge);
        assert!(len < 4_000, "10 kB values made a {len}-byte envelope");
        let v = offered_fields(&huge);
        assert_eq!(v["key"].as_str().unwrap().len(), hw::OFFERED_FIELD_MAX);
        assert_eq!(v["reported"]["result_sha256"], "<array>");
        assert_eq!(v["reported"]["answers"], "<array>");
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

        let conflict = |a: &Value, first: &ChainEntry| match decide(&offer(a), Some(first.clone())) {
            Decision::Refuse(r) => {
                assert_eq!(r.code, code::CONFLICT);
                assert_eq!(r.detail["first_row"], "row-3");
                assert_eq!(r.detail["first_seq"], 3);
                r.detail["differing"].clone()
            }
            other => panic!("expected a conflict, got {other:?}"),
        };
        let differs = |path: &[&str], v: Value| {
            let mut a = good();
            match path {
                [k] => a[*k] = v,
                [k, f] => a[*k][*f] = v,
                _ => unreachable!(),
            }
            conflict(&a, &first)
        };
        assert_eq!(differs(&["about_lct"], json!("lct:other")), json!(["about_lct"]));
        assert_eq!(differs(&["reported", "exit"], json!(1)), json!(["reported.exit"]));
        assert_eq!(differs(&["reported", "ok"], Value::Null), json!(["reported.ok"]));
        assert_eq!(differs(&["reported", "result_sha256"], json!(h('c'))), json!(["reported.result_sha256"]));
        assert_eq!(differs(&["reported", "action_id"], Value::Null), json!(["reported.action_id"]));
        // The kind-bound fields are content too, and so is the order of answers.
        let seat = row(3, &offer(&minimal("seat_run")));
        assert_eq!(decide(&offer(&minimal("seat_run")), Some(seat.clone())), Decision::Existing(seat.clone()));
        let seat_with = |f: &str, v: Value| {
            let mut a = minimal("seat_run");
            a["reported"][f] = v;
            conflict(&a, &seat)
        };
        assert_eq!(seat_with("ran_as_uid", json!(1001)), json!(["reported.ran_as_uid"]));
        assert_eq!(seat_with("answers", json!([7, 8])), json!(["reported.answers"]));
        // Declining what was run under the same key: the kind differs. ran_as_uid does not
        // add to it: the run's null and the decline's absent key compare as one value, and
        // the kind already tells them apart.
        assert_eq!(conflict(&minimal("seat_decline"), &seat), json!(["kind"]));
        let two = {
            let mut a = minimal("seat_run");
            a["reported"]["answers"] = json!([7, 8]);
            row(3, &offer(&a))
        };
        let mut swapped = minimal("seat_run");
        swapped["reported"]["answers"] = json!([8, 7]);
        assert_eq!(conflict(&swapped, &two), json!(["reported.answers"]));
        let ask = row(3, &offer(&minimal("ask")));
        let mut other_peer = minimal("ask");
        other_peer["reported"]["peer_sha256"] = json!(h('9'));
        assert_eq!(conflict(&other_peer, &ask), json!(["reported.peer_sha256"]));
    }

    #[test]
    fn the_keys_of_a_row_cannot_collide_across_reporters_subjects_or_spaces() {
        assert_ne!(seq_key("lct:a", 1), seq_key("lct:a", 11));
        assert_ne!(seq_key("lct:a", 1), seq_key("lct:a|1", 1));
        assert_ne!(key_key("lct:a", "x"), key_key("lct:a", "y"));
        assert_ne!(key_key("lct:a", "x"), key_key("lct:b", "x"));
        // A key spelled like a seq, or carrying the separator, lands in its own space.
        assert_ne!(key_key("lct:a", "1"), seq_key("lct:a", 1));
        assert_eq!(key_key("lct:a", "b|c").matches('|').count(), 3);
        assert_ne!(key_key("lct:a", "k"), refusal_key("lct:a", "k"));
        // The about subject is reporter text and may carry the separator: the position is
        // last and all digits, so (subject, n) is still read one way.
        assert_ne!(about_key("lct:a", 1), seq_key("lct:a", 1));
        assert_ne!(about_key("lct:a|1", 1), about_key("lct:a", 11));
        assert_ne!(about_key("lct:a|1", 1), about_key("lct:a", 1));
        assert_ne!(about_key("x|about|lct:a", 0), about_key("lct:a", 0));
        // The subject of a row: about_lct, or the reporter.
        assert_eq!(subject_of(ME, &offer(&minimal("run"))), ME);
        assert_eq!(subject_of(ME, &offer(&minimal("seat_run"))), BEING);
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
        let keys_of = |v: &Value| {
            let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
            k.sort_unstable();
            k
        };
        let d = receipt_data(ME, 0, &offer(&good()), observed(None, None));
        assert_eq!(
            keys_of(&d),
            ["about_lct", "caller_basis", "caller_uid", "key", "kind", "observed", "reported", "reported_by", "schema", "seq"]
        );
        // `reported` is every reported key; ran_as_uid only on a seat_run.
        let mut all: Vec<String> = REPORTED_KEYS.iter().map(|k| k.to_string()).collect();
        all.sort_unstable();
        let without_uid: Vec<String> = all.iter().filter(|k| *k != "ran_as_uid").cloned().collect();
        assert_eq!(keys_of(&d["reported"]), without_uid);
        for kind in KINDS {
            let r = receipt_data(ME, 0, &offer(&minimal(kind)), observed(None, None));
            assert_eq!(keys_of(&r["reported"]), if kind == "seat_run" { all.clone() } else { without_uid.clone() }, "{kind}");
        }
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
        assert!(receipt.len() > ROW_BYTES_MAX * 3 / 4, "the bound is not slack: {}", receipt.len());
        // The largest ask (the other kind with a field of its own) is smaller.
        let mut ask = minimal("ask");
        ask["key"] = json!("k".repeat(KEY_MAX));
        ask["about_lct"] = json!("l".repeat(ABOUT_LCT_MAX));
        for (f, v) in [("at", json!("t".repeat(AT_MAX))), ("beat", json!("b".repeat(BEAT_MAX))), ("ok", json!(false)),
                       ("exit", json!(EXIT_MIN)), ("result_sha256", json!(h('b'))), ("result_bytes", json!(u64::MAX)),
                       ("action_id", json!("6f1c1f0e-3b0a-4c58-9d3e-0a7c9e1b2d4f"))] {
            ask["reported"][f] = v;
        }
        let ask_row = serde_json::to_string(&receipt_data(ME, u64::MAX, &offer(&ask), worst().1)).unwrap();
        assert!(ask_row.len() < receipt.len(), "ask {} vs seat_run {}", ask_row.len(), receipt.len());
        // A conflict naming every content field a seat_run and an ask can differ in.
        let mut other = minimal("ask");
        other["reported"]["subject_sha256"] = json!(h('c'));
        let mut first = row(u64::MAX, &offer(&other));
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
    fn a_read_parses_its_selectors_and_refuses_each_malformation() {
        let base = Read { reported_by: None, about_lct: None, kind: None, key: None, since: None, limit: READ_LIMIT_DEFAULT, start: None };
        assert_eq!(parse_read(&json!({"reported_by": ME})).unwrap(), Read { reported_by: Some(ME.into()), ..base.clone() });
        assert_eq!(parse_read(&json!({"about_lct": BEING})).unwrap(), Read { about_lct: Some(BEING.into()), ..base.clone() });
        let both = parse_read(&json!({"reported_by": ME, "about_lct": BEING, "kind": "seat_run", "limit": 5})).unwrap();
        assert_eq!((both.index(), both.kind.as_deref(), both.limit), (Index::Reporter, Some("seat_run"), 5));
        // Which index a read walks, and the key of a position in it.
        assert_eq!(both.index_key(4), seq_key(ME, 4), "a named reporter is walked by its own index");
        let about = parse_read(&json!({"about_lct": BEING})).unwrap();
        assert_eq!((about.index(), about.index_key(4)), (Index::About, about_key(BEING, 4)));
        // since is an instant: any RFC 3339 spelling of it is the same read.
        let t = |s: &str| parse_read(&json!({"reported_by": ME, "since": s})).unwrap().since.unwrap();
        assert_eq!(t("2026-12-01T10:00:00Z"), t("2026-12-01T11:00:00+01:00"));
        assert_eq!(t("2026-12-01T10:00:00.250Z").timestamp_subsec_millis(), 250);
        // A cursor is the `next` of the same index, and nothing else.
        let c = |args: Value| parse_read(&args);
        assert_eq!(c(json!({"reported_by": ME, "cursor": cursor(Index::Reporter, 7)})).unwrap().start, Some(7));
        assert_eq!(c(json!({"about_lct": BEING, "cursor": cursor(Index::About, 0)})).unwrap().start, Some(0));
        assert_eq!(c(json!({"reported_by": ME, "about_lct": BEING, "cursor": "r:3"})).unwrap().start, Some(3));
        let bad = |a: Value| parse_read(&a).unwrap_err().code;
        for cur in [json!("a:7"), json!("7"), json!("r:"), json!("r:-1"), json!("r:07"), json!("r:7:1"), json!("rr:7"), json!(":7"), json!(7), json!("r:99999999999999999999999")] {
            assert_eq!(bad(json!({"reported_by": ME, "cursor": cur})), code::MALFORMED_CURSOR, "{cur}");
        }
        assert_eq!(bad(json!({"about_lct": BEING, "cursor": "r:7"})), code::MALFORMED_CURSOR);
        assert_eq!(bad(json!({"reported_by": ME, "key": "k", "cursor": "r:7"})), code::MALFORMED_CURSOR);
        assert_eq!(bad(json!({})), code::MISSING_SELECTOR);
        assert_eq!(bad(json!({"kind": "ask"})), code::MISSING_SELECTOR);
        assert_eq!(bad(json!({"reported_by": " "})), code::MALFORMED_FIELD);
        assert_eq!(bad(json!({"reported_by": 7})), code::MALFORMED_FIELD);
        assert_eq!(bad(json!({"about_lct": "r".repeat(READ_LCT_MAX + 1)})), code::MALFORMED_FIELD);
        assert_eq!(bad(json!({"reported_by": ME, "kind": "x"})), code::UNKNOWN_KIND);
        assert_eq!(bad(json!({"reported_by": ME, "key": "k".repeat(KEY_MAX + 1)})), code::FIELD_TOO_LONG);
        // A key is unique per reporter only, so a key lookup names its reporter.
        assert_eq!(bad(json!({"about_lct": BEING, "key": "k"})), code::MALFORMED_FIELD);
        for since in [json!("yesterday"), json!("2026-12-01"), json!("2026-12-01 10:00:00"), json!(1_764_583_200), json!("9".repeat(10_000))] {
            assert_eq!(bad(json!({"reported_by": ME, "since": since})), code::MALFORMED_SINCE, "{since}");
        }
        assert_eq!(bad(json!({"reported_by": ME, "limit": 0})), code::MALFORMED_LIMIT);
        assert_eq!(bad(json!({"reported_by": ME, "limit": hw::READ_LIMIT_MAX + 1})), code::MALFORMED_LIMIT);
        for stale in ["reporter_lct", "after_seq", "from_seq", "entity_lct"] {
            assert_eq!(bad(json!({"reported_by": ME, stale: 0})), code::UNKNOWN_ARGUMENT, "{stale}");
        }
        let mut many = json!({"reported_by": ME});
        for i in 0..1_000 {
            many[format!("{i:04}{}", "z".repeat(5_000))] = json!(i);
        }
        let r = parse_read(&many).unwrap_err();
        let len = serde_json::to_string(&json!({"m": r.message, "d": r.detail})).unwrap().len();
        assert!(len < 4_000, "a thousand long unknown keys made a {len}-byte envelope");
    }

    #[test]
    fn a_read_admits_by_reporter_about_kind_and_hestias_row_time() {
        let read = |args: Value| parse_read(&args).unwrap();
        let mine = row(2, &offer(&good()));
        let seat_about_being = row(3, &offer(&minimal("seat_run")));
        assert!(read_admits(&read(json!({"reported_by": ME})), &mine));
        assert!(!read_admits(&read(json!({"reported_by": BEING})), &mine));
        assert!(read_admits(&read(json!({"reported_by": ME, "kind": "run"})), &mine));
        assert!(!read_admits(&read(json!({"reported_by": ME, "kind": "ask"})), &mine));
        // About X: about_lct is X, or the row is X's own with about_lct null.
        assert!(read_admits(&read(json!({"about_lct": BEING})), &seat_about_being));
        assert!(read_admits(&read(json!({"about_lct": ME})), &mine), "a reporter's own row is about it");
        assert!(!read_admits(&read(json!({"about_lct": ME})), &seat_about_being), "ME reported it, about someone else");
        assert!(!read_admits(&read(json!({"about_lct": BEING})), &mine));
        assert!(read_admits(&read(json!({"reported_by": ME, "about_lct": BEING})), &seat_about_being));
        assert!(!read_admits(&read(json!({"reported_by": BEING, "about_lct": BEING})), &seat_about_being));
        // since is hestia's row time. reported.at, a day later by the reporter's clock,
        // moves nothing.
        let mut late = good();
        late["reported"]["at"] = json!("2030-01-01T00:00:00+00:00");
        let mut r = row(4, &offer(&late));
        r.timestamp = DateTime::parse_from_rfc3339("2026-12-01T10:00:00Z").unwrap().with_timezone(&Utc);
        assert!(read_admits(&read(json!({"reported_by": ME, "since": "2026-12-01T10:00:00Z"})), &r), "since is inclusive");
        assert!(read_admits(&read(json!({"reported_by": ME, "since": "2026-12-01T09:59:59Z"})), &r));
        assert!(!read_admits(&read(json!({"reported_by": ME, "since": "2026-12-01T10:00:01Z"})), &r));
        assert!(!read_admits(&read(json!({"reported_by": ME, "since": "2029-06-01T00:00:00Z"})), &r), "reported.at is not consulted");
        let mut other = mine.clone();
        other.event_type = REFUSED_EVENT.into();
        assert!(!read_admits(&read(json!({"reported_by": ME})), &other));
    }

    #[test]
    fn first_where_is_the_partition_point_in_log_reads() {
        for count in 0..70u64 {
            for split in 0..=count {
                let calls = std::cell::Cell::new(0u32);
                let got = first_where(count, |i| {
                    assert!(i < count, "never reads past the index");
                    calls.set(calls.get() + 1);
                    Ok(i >= split)
                })
                .unwrap();
                assert_eq!(got, split, "count={count}");
                assert!(calls.get() <= 8, "O(log n) reads: {}", calls.get());
            }
        }
        assert!(first_where(5, |_| anyhow::bail!("read failed")).is_err());
    }

    #[test]
    fn a_cursor_round_trips_per_index() {
        for index in [Index::Reporter, Index::About] {
            for n in [0, 1, 999, u64::MAX] {
                assert_eq!(parse_cursor(&cursor(index, n), index), Some(n));
            }
        }
        assert_eq!(parse_cursor(&cursor(Index::About, 3), Index::Reporter), None);
    }
}
