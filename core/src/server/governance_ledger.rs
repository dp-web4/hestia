//! The operator's ledger of ADMIN acts — escalations, law edits, grants, adjudications.
//!
//! dp, 2026-08-05: *"i need a separate witness chain of admin actions from which i can
//! select/review/approve/deny, sortable by all/open/approved/denied. the chain would also record
//! any law edits, permission grants/restrictions, etc. currently i do not see any escalations for
//! me to approve/deny, nor can i see any history."*
//!
//! # Why this is a PROJECTION and not a second chain
//!
//! The ask says "separate witness chain". This module builds a separate *view* over the one chain
//! instead, and the reason is dp's own earlier ruling, already quoted in `gate_escalation.rs`:
//! a governance act is *"a separate act, linked to the previous act it modifies, both properly
//! witnessed, all one chain."* A second durable store of the same acts is the two-copies-no-
//! comparison shape — it can disagree with the chain, and then neither is evidence.
//!
//! So: one chain, one append path, and a projection that makes the admin subset selectable. What
//! dp asked for operationally — see it, sort it, rule on it — is delivered. What is deliberately
//! NOT delivered is a second place where an admin act could exist without existing on the chain.
//! (GPT's PRD §14 proposes physically separate member and role chains; that is a larger change
//! with its own atomicity requirements, and this module does not prejudge it.)
//!
//! # Why the operator was seeing nothing
//!
//! Two independent causes, both real, found 2026-08-05:
//!
//! 1. **Pending was genuinely empty.** `DEFAULT_TTL_SECS` is 3600. Escalations `797ac6cf` and
//!    `f0cda5bc` opened at ~22:12 and were reaped before dp looked in the morning. The store's own
//!    comment already conceded the shape — *"a window sized for someone already watching"* — and
//!    records `8bb08a85` expiring unruled on 2026-07-30. An operator who sleeps sees an empty list,
//!    and an empty list is indistinguishable from a quiet night.
//! 2. **There was no history surface at all.** The dashboard renders `pending_escalations`, and
//!    `pending()` drops the expired by design. Nothing rendered a decided or lapsed one, ever. The
//!    entries were on the chain the whole time — `rehydrate` proves it, since it rebuilds live
//!    escalations from exactly these events — but no reader projected them.
//!
//! This module answers (2) directly and makes (1) *visible* rather than silently fixing it:
//! `Expired` is a first-class status, so "nobody ruled in time" reads as a governance outcome
//! instead of as an absence. Whether the TTL itself should change is dp's call, not this file's.
//!
//! # Windowing is disclosed, never silent
//!
//! The chain is read through a bounded window. A window that fills can cut a `decided` off from
//! its `opened`, so:
//!
//! * a decision with no visible open still produces a row (synthesised from the decision), rather
//!   than being dropped — a ruling must never vanish because its ask scrolled off;
//! * `LedgerPage::truncated` says the window filled, so a caller can render "windowed" instead of
//!   implying it is looking at everything.
//!
//! A silent cap here would read as "no admin acts", which is the exact failure this module exists
//! to end.

use crate::storage::chain::ChainEntry;
use serde::Serialize;
use std::collections::HashMap;

/// Every event type that is an ADMIN act — something an operator did, must decide, or should be
/// able to read back later.
///
/// Grouped by what a reader is looking for, not by which module writes them.
pub const GOVERNANCE_EVENTS: &[&str] = &[
    // Governance-surface escalations — the decidable ones.
    "gate_escalation_opened",
    "gate_escalation_decided",
    "gate_escalation_claimed",
    "gate_escalation_corroborated",
    // A second ask for an act whose first ask was still pending, handed back the first id
    // instead of a fresh one (#668). Annotates the open row: the operator ledger should show
    // that an ask was re-asked — that is the load the coalescing removed — without a second
    // row that would re-create, in the ledger, the inflation the event exists to end.
    "gate_escalation_coalesced",
    // #1056: an approval's bound bytes moved (`_payload_drift`), or a member named a hash that
    // is not what the daemon read (`_payload_assertion_mismatch`). Both name an escalation and
    // both were PRODUCED AND UNDECLARED when #1063 was approved — the ledger would have
    // filtered out exactly the two events that exist to make a substitution visible.
    // `every_escalation_event_a_producer_emits_is_a_declared_governance_event` stayed green
    // because its drive-list never exercises these paths, which is the blind spot its own doc
    // comment describes ("THE DRIVE-LIST IS A SET TOO"). Found when the same guard caught a
    // sibling event on the ladder branch; declared AND projected, since a declared event with
    // no arm falls into `_ => {}` and is invisible again.
    "gate_escalation_payload_drift",
    "gate_escalation_payload_assertion_mismatch",
    // What an ADVISORY rung said about an ask (PRD_ADJUDICATOR_LADDER §3.4). It decides
    // nothing and annotates the open row, like a corroboration — but it must be declared, or
    // the ledger filters it out and stage A runs where the operator cannot see it. Caught by
    // `every_escalation_event_a_producer_emits_is_a_declared_governance_event` the first time
    // the shadow rung ran; declared AND projected below, because a declared event with no arm
    // falls into `_ => {}` and is invisible all over again.
    "ladder_advisory_verdict",
    "gate_escalation_refused",
    "gate_escalation_arbiter_refused",
    // The two TERMINAL states that are not decisions. Both were produced by `handler.rs` and
    // declared here by nothing, for as long as each has existed — found by codex reviewing #499,
    // reproduced against 151,172 chain entries. The cost was not bookkeeping: with neither
    // declared, an escalation that LAPSED and one the asker WITHDREW both fell through to the
    // clock-derived branch at the bottom of `project` and rendered as `Expired`, so the operator
    // ledger could not tell "nobody answered" from "the asker took it back". That is the same
    // lossy-finality defect #499 records at the chain layer, one surface up.
    "gate_escalation_expired",
    "gate_escalation_withdrawn",
    // Scope requests — also decidable, same operator, different surface.
    "scope_requested",
    // A DURABLE grant that was attempted. Listed so a grant that failed its vault write is
    // VISIBLE here rather than only in the raw chain: `scope_granted` is now appended after
    // the commit, so a failed durable grant emits an intent and no success, and without this
    // line the ledger would show nothing at all for it — an invisible failure, which is the
    // class this whole surface exists to end.
    //
    // The cost, named rather than hidden: a SUCCESSFUL standing grant now emits two entries,
    // intent and success. They key on the same `request_id` where one exists, so the scope
    // row resolves to `granted` either way and the noise is bounded to operator-originated
    // grants (which carry no request_id). Truthful-and-slightly-noisy beats tidy-and-silent.
    "scope_grant_intent",
    "scope_granted",
    "scope_refused",
    "scope_withdrawn",
    "scope_attestation",
    // Society-wide permission mutations. Intent and terminal fact remain separate rows so a
    // failed durable change is visible without being mistaken for one that landed.
    "society_floor_intent",
    "society_floor_added",
    "society_floor_remove_intent",
    "society_floor_removed",
    // The law itself.
    "policy_edit",
    // Permission grants and restrictions.
    "policy_instance_grant",
    "policy_instance_grant_revoked",
    "agent_ungovern",
    "amnesty",
    // Conduct adjudication.
    "appeal",
    "adjudication",
    "reversal",
    // Operator presence and identity acts.
    "operator_session_opened",
    "operator_gate",
    "operator_bootstrap",
    "gate_ratified",
    "credential_issued",
    "orchestrator_connect",
    // Secret release. A vault write is an admin act; a vault read is a release of a secret, which
    // an operator reviewing conduct needs to see for the same reason.
    "vault_set",
    "vault_get",
];

fn is_zero(n: &u32) -> bool {
    *n == 0
}

pub fn is_governance_event(event_type: &str) -> bool {
    GOVERNANCE_EVENTS.contains(&event_type)
}

/// What kind of admin act a row is. Drives grouping in the UI, not the decision logic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LedgerKind {
    Escalation,
    ScopeRequest,
    LawEdit,
    Permission,
    Adjudication,
    OperatorAct,
}

/// The facets dp asked to sort by, plus the two the data actually contains.
///
/// `Expired` is separate from `Denied` on purpose. Both refuse the act, but they are different
/// governance facts: denied means someone ruled, expired means nobody did. Folding them together
/// would hide exactly the failure that produced this module.
///
/// `Recorded` is for acts that were not requests — a law edit already happened; there is nothing
/// to approve. It is still ledger content, because dp asked for law edits and grants to be here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LedgerStatus {
    Open,
    Approved,
    Denied,
    Expired,
    /// The asker took its own ask back. A terminal state that is NOT a verdict — nobody ruled,
    /// and nobody failed to. Its own variant rather than folding into `Expired`, because those
    /// two are exactly the pair the ledger used to render identically.
    Withdrawn,
    Recorded,
}

impl LedgerStatus {
    /// Match against the `status` query filter. `all` matches everything.
    pub fn matches(&self, filter: &str) -> bool {
        match filter {
            "all" | "" => true,
            "open" => *self == LedgerStatus::Open,
            "approved" => *self == LedgerStatus::Approved,
            "denied" => *self == LedgerStatus::Denied,
            "expired" => *self == LedgerStatus::Expired,
            "withdrawn" => *self == LedgerStatus::Withdrawn,
            "recorded" => *self == LedgerStatus::Recorded,
            // An unrecognised filter matches NOTHING rather than everything. A typo that silently
            // widened to "all" would show an operator more than they asked to see and call it a
            // filtered view.
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Corroboration {
    pub by: String,
    pub stance: String,
    pub independence: Option<String>,
    pub at: String,
    /// Bounded by 4,000 characters; chain_hash is the full-text evidence link.
    pub argument: Option<String>,
    pub argument_truncated: bool,
    pub chain_hash: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct LedgerRow {
    /// The join key for decidable rows (escalation_id / request_id); the chain hash for one-shots.
    pub id: String,
    pub kind: LedgerKind,
    pub status: LedgerStatus,
    pub event_type: String,
    /// RFC3339. When the ask was filed, or when the one-shot act happened.
    pub opened_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<String>,
    /// Who is the SUBJECT of the act — the member being governed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    /// role@agent, both halves. Either alone lets the surface lie.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// What was attempted — tool, path, rule id, whatever the act was about.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// Why the member says it needs this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Bounded, secret-scrubbed summary of the attempted operation, when the gate reported one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    /// `operator_session` (proved an LCT) vs `cli` (proved only filesystem access). A reader must
    /// be able to tell a proof from a convenience.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decided_via: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision_reason: Option<String>,
    /// Unix seconds. Present on decidable rows; drives the Open→Expired transition.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// Seconds left to rule. 0 once expired.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secs_remaining: Option<u64>,
    /// Evidence added without deciding (#122 — approval accumulates as factors).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub corroborations: Vec<Corroboration>,
    /// Whether an approved escalation was actually spent. An approval nobody claimed is a
    /// different fact from one that was used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claimed_at: Option<String>,
    /// When an APPROVED escalation's claim window passed with the approval unspent
    /// (`gate_escalation_expired`, `lapse_kind: approved_unclaimed`). The row stays `approved`:
    /// someone ruled, and "expired" on this ledger means nobody did (#1760). The asker's
    /// byte-identical re-issue can still claim it until `expires_at` + the claim window
    /// (`gate_escalation::observe_reissue`); a later claim sets `claimed_at` as usual.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lapsed_unclaimed_at: Option<String>,
    /// How many further asks for this same act arrived while it was still pending and were
    /// folded into this row rather than minted (#668). Zero is omitted: it is the normal case.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub coalesced: u32,
    /// Payload integrity events on this ask (#1056), in order. Empty is the normal case. Shown
    /// ON the ask because the approver is who needs it: "the bytes you approved are not the
    /// bytes being written" is not a fact to leave in the raw chain.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub payload_flags: Vec<String>,
    /// What each advisory rung said, in the order it said it: `rung: decision (confidence)`,
    /// with the decline reason where there is one. Rendered beside the ask because that is
    /// where §4.3's comparison happens — the operator's ruling and the rung's view of the same
    /// case, on one row. Advisory: nothing here permitted or refused anything.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub advisories: Vec<String>,
    /// A scope request's rulings the decide endpoint ACCEPTS (#1287 part 2), from
    /// `state::scope_allowed_decisions` over the asked path and its complete-act digest — the
    /// function the endpoint's refusal reads. The ledger's buttons render exactly these. Empty on
    /// every other kind.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_decisions: Vec<String>,
    /// The chain entry this row opened at, and the one that decided it. Both, so an operator can
    /// go from the ledger to the witnessed evidence without a search.
    pub opened_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decided_hash: Option<String>,
    pub chain_position: u64,
    /// True when the row was built from a decision whose opening act was outside the window. The
    /// row is real; its ask is simply not in view.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub open_not_in_window: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct LedgerPage {
    pub rows: Vec<LedgerRow>,
    /// Per-status totals BEFORE the status filter is applied, so the UI can label its tabs with
    /// counts without issuing five queries.
    pub counts: LedgerCounts,
    /// The window filled. There may be older admin acts this page cannot see.
    pub truncated: bool,
    /// How many chain entries were scanned to build this page.
    pub scanned: u64,
    /// Exclusive cursor for the next older chain page; null when this page reached the floor.
    pub before_position: Option<u64>,
    /// Set when the chain read FAILED. The rows are then whatever was readable — which may be
    /// nothing — and a caller must render this rather than an empty ledger.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct LedgerCounts {
    pub all: usize,
    pub open: usize,
    pub approved: usize,
    pub denied: usize,
    pub expired: usize,
    pub withdrawn: usize,
    pub recorded: usize,
}

impl LedgerCounts {
    fn tally(&mut self, s: LedgerStatus) {
        self.all += 1;
        match s {
            LedgerStatus::Open => self.open += 1,
            LedgerStatus::Approved => self.approved += 1,
            LedgerStatus::Denied => self.denied += 1,
            LedgerStatus::Expired => self.expired += 1,
            LedgerStatus::Withdrawn => self.withdrawn += 1,
            LedgerStatus::Recorded => self.recorded += 1,
        }
    }
}

fn s(v: &serde_json::Value, k: &str) -> Option<String> {
    v.get(k)
        .and_then(|x| x.as_str())
        .filter(|x| !x.is_empty())
        .map(str::to_string)
}

fn u(v: &serde_json::Value, k: &str) -> Option<u64> {
    v.get(k).and_then(serde_json::Value::as_u64)
}

/// Fold chain entries into ledger rows.
///
/// `entries` may arrive in either order; this reverses to arrival order internally when needed,
/// because a decision applied before the open it belongs to would be dropped. `now` is unix
/// seconds and decides Open vs Expired.
pub fn project(entries: &[ChainEntry], now: u64) -> Vec<LedgerRow> {
    // Arrival order: the fold applies `opened` then its `decided`.
    let mut ordered: Vec<&ChainEntry> = entries.iter().collect();
    ordered.sort_by_key(|e| e.chain_position);

    // Decidable rows are keyed by their join key so a later decision lands on the same row.
    let mut keyed: HashMap<String, LedgerRow> = HashMap::new();
    // Insertion order of keyed rows, plus one-shot rows, so output order is deterministic.
    let mut order: Vec<Row> = Vec::new();

    enum Row {
        Keyed(String),
        OneShot(LedgerRow),
    }

    for e in ordered {
        let d = &e.event_data;
        let ts = e.timestamp.to_rfc3339();
        match e.event_type.as_str() {
            "gate_escalation_opened" => {
                let Some(id) = s(d, "escalation_id") else { continue };
                let expires_at = u(d, "expires_at");
                let row = LedgerRow {
                    id: id.clone(),
                    kind: LedgerKind::Escalation,
                    status: LedgerStatus::Open,
                    event_type: e.event_type.clone(),
                    opened_at: ts,
                    decided_at: None,
                    plugin_id: s(d, "plugin_id"),
                    role: s(d, "role"),
                    subject: s(d, "marker"),
                    tool_name: s(d, "tool_name"),
                    reason: s(d, "reason").or_else(|| s(d, "stated_reason")),
                    detail: s(d, "detail").or_else(|| s(d, "stated_detail")),
                    decided_by: None,
                    decided_via: None,
                    decision_reason: None,
                    expires_at,
                    secs_remaining: None,
                    corroborations: Vec::new(),
                    claimed_at: None,
                    lapsed_unclaimed_at: None,
                    coalesced: 0,
                    payload_flags: Vec::new(),
        advisories: Vec::new(),
        allowed_decisions: Vec::new(),
                    opened_hash: e.hash.clone(),
                    decided_hash: None,
                    chain_position: e.chain_position,
                    open_not_in_window: false,
                };
                if keyed.insert(id.clone(), row).is_none() {
                    order.push(Row::Keyed(id));
                }
            }
            "scope_requested" => {
                let Some(id) = s(d, "request_id").or_else(|| s(d, "id")) else { continue };
                let row = LedgerRow {
                    id: id.clone(),
                    kind: LedgerKind::ScopeRequest,
                    status: LedgerStatus::Open,
                    event_type: e.event_type.clone(),
                    opened_at: ts,
                    decided_at: None,
                    plugin_id: s(d, "plugin_id"),
                    role: s(d, "role"),
                    subject: s(d, "path"),
                    tool_name: None,
                    reason: s(d, "reason").or_else(|| s(d, "requested_because")),
                    detail: None,
                    decided_by: None,
                    decided_via: None,
                    decision_reason: None,
                    expires_at: u(d, "expires_at"),
                    secs_remaining: None,
                    corroborations: Vec::new(),
                    claimed_at: None,
                    lapsed_unclaimed_at: None,
                    coalesced: 0,
                    payload_flags: Vec::new(),
        advisories: Vec::new(),
                    // #1287 part 2: the chain row carries the asked path and the complete-act
                    // digest, the two inputs the decide endpoint's check reads off the live request.
                    allowed_decisions: crate::server::state::scope_allowed_decisions(
                        s(d, "path").as_deref().unwrap_or(""),
                        d.get("act_digest").and_then(|v| v.as_str()).is_some_and(|h| !h.is_empty()),
                    )
                    .into_iter()
                    .map(String::from)
                    .collect(),
                    opened_hash: e.hash.clone(),
                    decided_hash: None,
                    chain_position: e.chain_position,
                    open_not_in_window: false,
                };
                if keyed.insert(id.clone(), row).is_none() {
                    order.push(Row::Keyed(id));
                }
            }
            "gate_escalation_decided" | "scope_granted" | "scope_refused" | "scope_withdrawn" => {
                let is_scope = e.event_type != "gate_escalation_decided";
                let Some(id) = (if is_scope {
                    s(d, "request_id").or_else(|| s(d, "id"))
                } else {
                    s(d, "escalation_id")
                }) else {
                    continue;
                };
                let approved = if is_scope {
                    e.event_type == "scope_granted"
                } else {
                    // `status` is the stored verdict; fall back to an explicit bool if present.
                    match s(d, "status").as_deref() {
                        Some("approved") => true,
                        Some("denied") => false,
                        _ => d.get("approve").and_then(serde_json::Value::as_bool).unwrap_or(false),
                    }
                };
                let status = if e.event_type == "scope_withdrawn" {
                    LedgerStatus::Withdrawn
                } else if approved {
                    LedgerStatus::Approved
                } else {
                    LedgerStatus::Denied
                };

                if let Some(row) = keyed.get_mut(&id) {
                    row.status = status;
                    row.decided_at = Some(ts);
                    row.decided_by = s(d, "decided_by").or_else(|| s(d, "granted_by"));
                    row.decided_via = s(d, "decided_via").or_else(|| s(d, "via"));
                    row.decision_reason = s(d, "reason").or_else(|| s(d, "decision_reason"));
                    row.decided_hash = Some(e.hash.clone());
                } else {
                    // A ruling whose ask scrolled out of the window. It is still a ruling, and
                    // dropping it would be the silent-truncation failure this module refuses.
                    let row = LedgerRow {
                        id: id.clone(),
                        kind: if is_scope { LedgerKind::ScopeRequest } else { LedgerKind::Escalation },
                        status,
                        event_type: e.event_type.clone(),
                        opened_at: ts.clone(),
                        decided_at: Some(ts),
                        plugin_id: s(d, "plugin_id"),
                        role: s(d, "role"),
                        subject: s(d, "marker").or_else(|| s(d, "path")),
                        tool_name: s(d, "tool_name"),
                        reason: s(d, "requested_because"),
                        detail: None,
                        decided_by: s(d, "decided_by").or_else(|| s(d, "granted_by")),
                        decided_via: s(d, "decided_via").or_else(|| s(d, "via")),
                        decision_reason: s(d, "reason").or_else(|| s(d, "decision_reason")),
                        expires_at: u(d, "expires_at"),
                        secs_remaining: None,
                        corroborations: Vec::new(),
                        claimed_at: None,
                        lapsed_unclaimed_at: None,
                    coalesced: 0,
                    payload_flags: Vec::new(),
        advisories: Vec::new(),
        allowed_decisions: Vec::new(),
                        opened_hash: e.hash.clone(),
                        decided_hash: Some(e.hash.clone()),
                        chain_position: e.chain_position,
                        open_not_in_window: true,
                    };
                    keyed.insert(id.clone(), row);
                    order.push(Row::Keyed(id));
                }
            }
            "gate_escalation_claimed" => {
                if let Some(id) = s(d, "escalation_id") {
                    if let Some(row) = keyed.get_mut(&id) {
                        row.claimed_at = Some(ts);
                    }
                }
            }
            "gate_escalation_coalesced" => {
                if let Some(id) = s(d, "escalation_id") {
                    if let Some(row) = keyed.get_mut(&id) {
                        row.coalesced += 1;
                    }
                }
            }
            "gate_escalation_payload_drift" | "gate_escalation_payload_assertion_mismatch" => {
                if let Some(id) = s(d, "escalation_id") {
                    if let Some(row) = keyed.get_mut(&id) {
                        let short = |k: &str| {
                            s(d, k).map(|h| h.chars().take(12).collect::<String>())
                                .unwrap_or_else(|| "none".into())
                        };
                        row.payload_flags.push(if e.event_type.ends_with("_drift") {
                            format!("DRIFT: approval bound {} but the claim presented {}",
                                    short("bound_payload_sha256"),
                                    short("presented_payload_sha256"))
                        } else {
                            format!("MISMATCH: member stated {} but the daemon measured {}",
                                    short("stated_payload_sha256"),
                                    short("measured_payload_sha256"))
                        });
                    }
                }
            }
            "ladder_advisory_verdict" => {
                if let Some(id) = s(d, "escalation_id") {
                    if let Some(row) = keyed.get_mut(&id) {
                        let rung = s(d, "rung").unwrap_or_else(|| "unknown-rung".into());
                        let decision = s(d, "decision").unwrap_or_else(|| "?".into());
                        let conf = d.get("confidence").and_then(serde_json::Value::as_f64);
                        let why = s(d, "declined_because");
                        row.advisories.push(match (conf, why) {
                            (Some(c), Some(w)) => format!("{rung}: {decision} [{w}] ({c:.2})"),
                            (Some(c), None) => format!("{rung}: {decision} ({c:.2})"),
                            (None, _) => format!("{rung}: {decision}"),
                        });
                    }
                }
            }
            "gate_escalation_corroborated" => {
                if let Some(id) = s(d, "escalation_id") {
                    if let Some(row) = keyed.get_mut(&id) {
                        let who = s(d, "by")
                            .or_else(|| s(d, "corroborated_by"))
                            .unwrap_or_else(|| "unknown".into());
                        let stance = s(d, "stance").unwrap_or_else(|| {
                            if d.get("dissent").and_then(serde_json::Value::as_bool).unwrap_or(false) {
                                "dissent".into()
                            } else {
                                "support".into()
                            }
                        });
                        let argument = s(d, "argument");
                        let truncated = argument.as_ref().map(|a| a.chars().count() > 4000)
                            .unwrap_or(false);
                        row.corroborations.push(Corroboration {
                            by: who,
                            stance,
                            independence: s(d, "independence"),
                            at: ts,
                            argument: argument.map(|a| a.chars().take(4000).collect()),
                            argument_truncated: truncated,
                            chain_hash: e.hash.clone(),
                        });
                    }
                }
            }
            // The two terminal-but-not-decided ends of an ask. Same JOIN as `decided` — they land
            // ON the open row rather than beside it — but they set no `decided_by`, because
            // nobody decided: one is the clock winning, the other is the asker leaving.
            //
            // Reaching a RECORDED terminal here is the point. The clock-derived fallback below
            // still answers for rows whose terminal event is not in the window, but where the
            // event exists it now wins, and `withdrawn` stops being spelled `expired`.
            "gate_escalation_expired" | "gate_escalation_withdrawn" => {
                let Some(id) = s(d, "escalation_id") else { continue };
                let status = if e.event_type == "gate_escalation_expired" {
                    LedgerStatus::Expired
                } else {
                    LedgerStatus::Withdrawn
                };
                // AN APPROVAL THAT LAPSED UNSPENT IS STILL AN APPROVAL (#1760). The daemon writes
                // `gate_escalation_expired` with `lapse_kind: approved_unclaimed` when the claim
                // window passes on an approved row, and this arm used to repaint it `expired`
                // ("expired by operator") -- on a ledger whose own definition is that expired
                // means NOBODY ruled. The asker's exact re-issue can still claim it, so the
                // operator was being invited to approve again what was already approved. Kept
                // `approved`, with the lapse recorded beside it.
                if status == LedgerStatus::Expired
                    && s(d, "lapse_kind").as_deref() == Some("approved_unclaimed")
                {
                    if let Some(row) = keyed.get_mut(&id) {
                        if row.status == LedgerStatus::Approved {
                            row.lapsed_unclaimed_at = Some(ts);
                            continue;
                        }
                    }
                }
                if let Some(row) = keyed.get_mut(&id) {
                    row.status = status;
                    row.decided_at = Some(ts);
                    row.decided_hash = Some(e.hash.clone());
                    // `Some(0)` reads as "the clock ran out", which is true of a lapse and false
                    // of a withdrawal — the countdown was still running when the asker left.
                    // Same distinction this arm exists to make, one field down.
                    if status == LedgerStatus::Expired {
                        row.secs_remaining = Some(0);
                    }
                } else {
                    // Terminal fact whose `opened` row scrolled out of the window. Kept for the
                    // same reason the `decided` arm keeps its orphans: dropping it would be the
                    // silent truncation this module refuses, and a lapse nobody can see is the
                    // defect #499 exists to close.
                    let mut row = one_shot(e, LedgerKind::Escalation, status, s(d, "marker"));
                    row.id = id;
                    row.plugin_id = s(d, "plugin_id");
                    row.tool_name = s(d, "tool_name");
                    row.expires_at = u(d, "expires_at");
                    row.decided_at = Some(ts);
                    row.decided_hash = Some(e.hash.clone());
                    if status == LedgerStatus::Expired {
                        row.secs_remaining = Some(0);
                    }
                    order.push(Row::OneShot(row));
                }
            }
            // A refusal to OPEN — quota, flood, or an arbiter that would not rule. Not a decision
            // on an ask, so it is its own row rather than an update to one.
            "gate_escalation_refused" | "gate_escalation_arbiter_refused" => {
                order.push(Row::OneShot(one_shot(
                    e,
                    LedgerKind::Escalation,
                    LedgerStatus::Denied,
                    s(d, "marker"),
                )));
            }
            "policy_edit" => {
                let subject = s(d, "change")
                    .map(|c| match s(d, "rule_id").or_else(|| s(d, "preset")) {
                        Some(t) => format!("{c}: {t}"),
                        None => c,
                    })
                    .or_else(|| s(d, "rule_id"));
                order.push(Row::OneShot(one_shot(e, LedgerKind::LawEdit, LedgerStatus::Recorded, subject)));
            }
            "policy_instance_grant" | "policy_instance_grant_revoked" | "agent_ungovern"
            | "amnesty" => {
                let subject = s(d, "preset")
                    .or_else(|| s(d, "path"))
                    .or_else(|| s(d, "scope"))
                    .or_else(|| s(d, "role"));
                order.push(Row::OneShot(one_shot(e, LedgerKind::Permission, LedgerStatus::Recorded, subject)));
            }
            // A durable grant that was ATTEMPTED. Its own row, as a Permission act, because the
            // question it answers is "was a widening tried here, and did it land" — and the
            // answer is legible only if the attempt is visible beside its outcome.
            //
            // It is a one-shot rather than a keyed row on purpose: keying it by `request_id`
            // would make it collide with the `scope_granted`/`scope_refused` that closes the
            // scope row, and the LAST write would win — so a successful grant's intent would
            // overwrite, or be overwritten by, its own success depending on scan order. That is
            // a coin-flip in a governance ledger. Separate rows cost one extra line per durable
            // grant and cannot lie about which one happened.
            //
            // A FAILED durable grant therefore shows exactly one intent row and no success —
            // which is the state — while its scope row (keyed on request_id, for the
            // member-asked path) correctly remains undecided, because nothing was granted.
            "scope_grant_intent" => {
                let subject = s(d, "path").or_else(|| s(d, "plugin_id"));
                order.push(Row::OneShot(one_shot(
                    e,
                    LedgerKind::Permission,
                    LedgerStatus::Recorded,
                    subject,
                )));
            }
            // A society-floor mutation is wider than a member grant, but has the same
            // evidentiary shape: intent says it was attempted; the terminal event says it
            // became durable. Never fold the pair into one row because, on a failed persist or
            // terminal append, the surviving intent must stay visible without implying success.
            "society_floor_intent" | "society_floor_added"
            | "society_floor_remove_intent" | "society_floor_removed" => {
                order.push(Row::OneShot(one_shot(
                    e,
                    LedgerKind::Permission,
                    LedgerStatus::Recorded,
                    s(d, "path"),
                )));
            }
            "appeal" | "adjudication" | "reversal" => {
                let subject = s(d, "deny_hash")
                    .or_else(|| s(d, "claim_ref"))
                    .or_else(|| s(d, "verdict"));
                order.push(Row::OneShot(one_shot(e, LedgerKind::Adjudication, LedgerStatus::Recorded, subject)));
            }
            "scope_attestation" | "operator_session_opened" | "operator_gate"
            | "operator_bootstrap" | "gate_ratified" | "credential_issued"
            | "orchestrator_connect" | "vault_set" | "vault_get" => {
                let subject = s(d, "name")
                    .or_else(|| s(d, "path"))
                    .or_else(|| s(d, "gate"))
                    .or_else(|| s(d, "operator"));
                order.push(Row::OneShot(one_shot(e, LedgerKind::OperatorAct, LedgerStatus::Recorded, subject)));
            }
            _ => {}
        }
    }

    // Resolve Open → Expired on the clock alone, and compute the countdown. An undecided ask past
    // its horizon is not still open; the write it would have permitted was refused long ago.
    let mut out: Vec<LedgerRow> = Vec::with_capacity(order.len());
    for r in order {
        let mut row = match r {
            Row::Keyed(id) => match keyed.remove(&id) {
                Some(row) => row,
                None => continue,
            },
            Row::OneShot(row) => row,
        };
        if row.status == LedgerStatus::Open {
            match row.expires_at {
                Some(exp) if now >= exp => {
                    row.status = LedgerStatus::Expired;
                    row.secs_remaining = Some(0);
                }
                Some(exp) => row.secs_remaining = Some(exp - now),
                // No horizon recorded. Leaving it Open forever would show an operator a button
                // that cannot work, so it reads as expired — the same answer `poll` already gives
                // for an id it cannot account for.
                None => row.status = LedgerStatus::Expired,
            }
        }
        out.push(row);
    }

    // Newest first: an operator opens this to see what is waiting, not what is oldest.
    out.sort_by(|a, b| b.chain_position.cmp(&a.chain_position));
    out
}

fn one_shot(
    e: &ChainEntry,
    kind: LedgerKind,
    status: LedgerStatus,
    subject: Option<String>,
) -> LedgerRow {
    let d = &e.event_data;
    LedgerRow {
        id: e.hash.clone(),
        kind,
        status,
        event_type: e.event_type.clone(),
        opened_at: e.timestamp.to_rfc3339(),
        decided_at: None,
        plugin_id: s(d, "plugin_id"),
        role: s(d, "role"),
        subject,
        tool_name: s(d, "tool_name"),
        reason: s(d, "reason").or_else(|| s(d, "requested_because")),
        detail: s(d, "detail"),
        decided_by: s(d, "decided_by")
            .or_else(|| s(d, "granted_by"))
            .or_else(|| s(d, "by")),
        decided_via: s(d, "via").or_else(|| s(d, "decided_via")),
        decision_reason: s(d, "decision_reason"),
        expires_at: None,
        secs_remaining: None,
        corroborations: Vec::new(),
        claimed_at: None,
        lapsed_unclaimed_at: None,
                    coalesced: 0,
                    payload_flags: Vec::new(),
        advisories: Vec::new(),
        allowed_decisions: Vec::new(),
        opened_hash: e.hash.clone(),
        decided_hash: None,
        chain_position: e.chain_position,
        open_not_in_window: false,
    }
}

/// Apply the status filter and count. Counts are computed over ALL rows, before filtering, so tab
/// labels stay honest while a tab is selected.
pub fn page(rows: Vec<LedgerRow>, status_filter: &str, limit: usize) -> LedgerPage {
    let mut counts = LedgerCounts::default();
    for r in &rows {
        counts.tally(r.status);
    }
    let rows: Vec<LedgerRow> = rows
        .into_iter()
        .filter(|r| r.status.matches(status_filter))
        .take(limit)
        .collect();
    LedgerPage {
        rows,
        counts,
        truncated: false,
        scanned: 0,
        before_position: None,
        read_error: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    const T0: u64 = 1_700_000_000;

    fn entry(pos: u64, secs: u64, event_type: &str, data: serde_json::Value) -> ChainEntry {
        ChainEntry {
            hash: format!("hash{pos}"),
            prev_hash: format!("hash{}", pos.saturating_sub(1)),
            timestamp: Utc.timestamp_opt((T0 + secs) as i64, 0).unwrap(),
            event_type: event_type.to_string(),
            event_data: data,
            signer_lct: "lct:sovereign".into(),
            chain_position: pos,
        }
    }

    fn opened(pos: u64, id: &str, secs: u64) -> ChainEntry {
        entry(
            pos,
            secs,
            "gate_escalation_opened",
            serde_json::json!({
                "escalation_id": id,
                "plugin_id": "claude-code",
                "role": "role:constellation:member",
                "tool_name": "Bash",
                "marker": "pre_tool_use.py",
                "expires_at": T0 + secs + 3600,
                "reason": "needs to deploy the gate",
            }),
        )
    }

    fn decided(pos: u64, id: &str, secs: u64, status: &str) -> ChainEntry {
        entry(
            pos,
            secs,
            "gate_escalation_decided",
            serde_json::json!({
                "escalation_id": id,
                "plugin_id": "claude-code",
                "status": status,
                "decided_by": "role:operator@dp",
                "decided_via": "operator_session",
                "reason": "reviewed the diff",
            }),
        )
    }

    /// A PAYLOAD SUBSTITUTION IS VISIBLE ON THE ASK, NOT ONLY IN THE RAW CHAIN (#1056).
    ///
    /// When #1063 was approved these two events were produced and declared by nothing, so the
    /// operator ledger filtered out exactly the rows that exist to make a substitution
    /// visible. Pins the PROJECTION: a declared event with no arm falls into `_ => {}` and
    /// vanishes again, so asserting the declaration alone would prove nothing a reader sees.
    #[test]
    fn payload_drift_and_a_false_stated_hash_both_show_on_the_ask() {
        let drift = entry(2, 5, "gate_escalation_payload_drift", serde_json::json!({
            "escalation_id": "797ac6cf",
            "bound_payload_sha256": "aaaaaaaaaaaa1111", "presented_payload_sha256": "bbbbbbbbbbbb2222",
        }));
        let lie = entry(3, 6, "gate_escalation_payload_assertion_mismatch", serde_json::json!({
            "escalation_id": "797ac6cf",
            "stated_payload_sha256": "ffffffffffff0000", "measured_payload_sha256": "aaaaaaaaaaaa1111",
        }));
        let rows = project(&[opened(1, "797ac6cf", 0), drift, lie], T0 + 60);
        assert_eq!(rows.len(), 1, "integrity events annotate the ask, never add a row");
        assert_eq!(rows[0].payload_flags.len(), 2, "{:?}", rows[0].payload_flags);
        assert!(rows[0].payload_flags[0].starts_with("DRIFT: approval bound aaaaaaaaaaaa"));
        assert!(rows[0].payload_flags[1].starts_with("MISMATCH: member stated ffffffffffff"));
        // Both are declared, or the ledger's own window filter drops them before `project`.
        assert!(is_governance_event("gate_escalation_payload_drift"));
        assert!(is_governance_event("gate_escalation_payload_assertion_mismatch"));
        // CONTROL: an ordinary ask carries no flags, or every row would look compromised.
        assert!(project(&[opened(1, "clean", 0)], T0 + 60)[0].payload_flags.is_empty());
    }

    /// AN ADVISORY VERDICT IS VISIBLE ON THE ASK IT IS ABOUT, AND DECIDES NOTHING.
    ///
    /// Declared-but-unprojected would fall into `_ => {}` and be invisible all over again — so
    /// this pins the projection, not the declaration. And it pins the half that keeps
    /// "advisory" honest: a rung's confident DENY leaves the row's status exactly where the
    /// operator's ruling (or its absence) puts it.
    #[test]
    fn an_advisory_verdict_annotates_its_ask_and_never_moves_its_status() {
        let advisory = entry(2, 1, "ladder_advisory_verdict", serde_json::json!({
            "escalation_id": "797ac6cf", "rung": "baseline:v1", "decision": "decline",
            "declined_because": "abstained", "confidence": 0.2, "permits_write": false,
        }));
        let loud_deny = entry(3, 2, "ladder_advisory_verdict", serde_json::json!({
            "escalation_id": "797ac6cf", "rung": "agent:v0", "decision": "deny",
            "declined_because": null, "confidence": 0.99, "permits_write": false,
        }));
        let rows = project(&[opened(1, "797ac6cf", 0), advisory, loud_deny], T0 + 60);
        assert_eq!(rows.len(), 1, "an advisory is an annotation, never a second row");
        assert_eq!(rows[0].advisories, vec![
            "baseline:v1: decline [abstained] (0.20)".to_string(),
            "agent:v0: deny (0.99)".to_string(),
        ]);
        assert_eq!(rows[0].status, LedgerStatus::Open,
                   "a 0.99 advisory deny must leave the ask OPEN — it is not a ruling");

        // And when the operator DOES rule, theirs is the status; the rung's view stays beside
        // it, which is the comparison §4.3 is made of.
        let ruled = project(
            &[opened(1, "797ac6cf", 0),
              entry(2, 1, "ladder_advisory_verdict", serde_json::json!({
                  "escalation_id": "797ac6cf", "rung": "agent:v0", "decision": "deny",
                  "confidence": 0.99})),
              decided(3, "797ac6cf", 5, "approved")],
            T0 + 60,
        );
        assert_eq!(ruled[0].status, LedgerStatus::Approved);
        assert_eq!(ruled[0].advisories.len(), 1, "the disagreement is preserved, not overwritten");
    }

    /// The defect that produced this module: an undecided escalation must still be READABLE after
    /// its window closes, and it must read as EXPIRED — not as absent, and not as denied.
    #[test]
    fn an_unruled_escalation_reads_as_expired_not_as_absent() {
        let rows = project(&[opened(1, "797ac6cf", 0)], T0 + 7_200);
        assert_eq!(rows.len(), 1, "the ask must survive its own expiry as a record");
        assert_eq!(rows[0].status, LedgerStatus::Expired);
        assert_eq!(rows[0].secs_remaining, Some(0));
        // Expired is NOT denied. Nobody ruled; that is a different governance fact.
        assert_ne!(rows[0].status, LedgerStatus::Denied);
    }

    #[test]
    fn a_live_escalation_is_open_and_carries_its_countdown() {
        let rows = project(&[opened(1, "abc", 0)], T0 + 600);
        assert_eq!(rows[0].status, LedgerStatus::Open);
        assert_eq!(rows[0].secs_remaining, Some(3_000));
        assert_eq!(rows[0].plugin_id.as_deref(), Some("claude-code"));
        assert_eq!(rows[0].tool_name.as_deref(), Some("Bash"));
    }

    #[test]
    fn a_decision_lands_on_the_row_it_decides() {
        let rows = project(
            &[opened(1, "abc", 0), decided(2, "abc", 60, "approved")],
            T0 + 120,
        );
        assert_eq!(rows.len(), 1, "one ask and its answer are ONE row");
        assert_eq!(rows[0].status, LedgerStatus::Approved);
        assert_eq!(rows[0].decided_by.as_deref(), Some("role:operator@dp"));
        assert_eq!(rows[0].decided_via.as_deref(), Some("operator_session"));
        assert_eq!(rows[0].opened_hash, "hash1");
        assert_eq!(rows[0].decided_hash.as_deref(), Some("hash2"));
    }

    /// #668: a second ask for a still-pending act is folded into the first. The ledger counts
    /// the fold ON the open row and adds no row — a second row here would re-create, for the
    /// operator, exactly the inflation the fold removed.
    #[test]
    fn a_coalesced_ask_counts_on_its_open_row_and_adds_no_row() {
        let fold = |pos: u64, secs: u64| {
            entry(pos, secs, "gate_escalation_coalesced",
                  serde_json::json!({ "escalation_id": "abc", "plugin_id": "p", "opened_via": "claim" }))
        };
        let rows = project(&[opened(1, "abc", 0), fold(2, 9), fold(3, 40)], T0 + 60);
        assert_eq!(rows.len(), 1, "one act, one row: {rows:?}");
        assert_eq!(rows[0].coalesced, 2);
        assert_eq!(rows[0].status, LedgerStatus::Open, "a fold decides nothing");
    }

    /// A decision cannot expire out from under itself: once ruled, the clock is irrelevant.
    #[test]
    fn a_decided_escalation_does_not_become_expired_later() {
        let rows = project(
            &[opened(1, "abc", 0), decided(2, "abc", 60, "denied")],
            T0 + 999_999,
        );
        assert_eq!(rows[0].status, LedgerStatus::Denied);
    }

    /// Windowing must not swallow a ruling. If the `opened` scrolled off, the decision still
    /// produces a row — flagged, so the reader knows the ask is out of view rather than missing.
    #[test]
    fn a_ruling_whose_ask_scrolled_off_still_appears() {
        let rows = project(&[decided(9, "orphan", 60, "approved")], T0 + 120);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, LedgerStatus::Approved);
        assert!(rows[0].open_not_in_window, "the reader must be told the ask is out of window");
    }

    #[test]
    fn claims_and_corroborations_annotate_without_changing_the_verdict() {
        let rows = project(
            &[
                opened(1, "abc", 0),
                entry(2, 30, "gate_escalation_corroborated",
                      serde_json::json!({"escalation_id": "abc", "by": "kimi-code"})),
                decided(3, "abc", 60, "approved"),
                entry(4, 90, "gate_escalation_claimed",
                      serde_json::json!({"escalation_id": "abc"})),
            ],
            T0 + 120,
        );
        assert_eq!(rows[0].status, LedgerStatus::Approved);
        assert_eq!(rows[0].corroborations.len(), 1);
        assert_eq!(rows[0].corroborations[0].by, "kimi-code");
        assert_eq!(rows[0].corroborations[0].stance, "support");
        assert!(rows[0].claimed_at.is_some(), "a spent approval is a different fact from an unspent one");
    }

    /// #1163: dissent keeps its stance, argument, independence and full-text chain link.
    #[test]
    fn dissent_keeps_stance_argument_independence_and_chain_link() {
        let long = "x".repeat(4500);
        let rows = project(&[
            opened(1, "abc", 0),
            entry(2, 30, "gate_escalation_corroborated", serde_json::json!({
                "escalation_id": "abc", "by": "codex", "stance": "dissent",
                "independence": "cross_vendor", "argument": long,
            })),
        ], T0 + 120);
        let factor = &rows[0].corroborations[0];
        assert_eq!(factor.by, "codex");
        assert_eq!(factor.stance, "dissent");
        assert_eq!(factor.independence.as_deref(), Some("cross_vendor"));
        assert_eq!(factor.argument.as_ref().unwrap().chars().count(), 4000);
        assert!(factor.argument_truncated);
        assert_eq!(factor.chain_hash, "hash2");
        assert!(!factor.at.is_empty());
    }

    /// #1760: an APPROVED escalation whose claim window lapsed unspent stays `approved`, with the
    /// lapse beside it, and a later claim (the asker's exact re-issue revives it) reads as claimed.
    /// The dashboard showed "EXPIRED ... expired by operator" for an approval that was then
    /// claimed, on a ledger where expired means nobody ruled.
    #[test]
    fn an_approval_that_lapsed_unspent_stays_approved_and_a_later_claim_shows() {
        let lapsed = |pos: u64, secs: u64| {
            entry(pos, secs, "gate_escalation_expired", serde_json::json!({
                "escalation_id": "abc", "plugin_id": "p", "lapse_kind": "approved_unclaimed",
            }))
        };
        let rows = project(&[opened(1, "abc", 0), decided(2, "abc", 60, "approved"), lapsed(3, 700)],
                           T0 + 800);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].status, LedgerStatus::Approved, "someone ruled: not `expired`");
        assert!(rows[0].lapsed_unclaimed_at.is_some(), "the lapse is recorded beside the approval");
        assert!(rows[0].claimed_at.is_none());

        let rows = project(
            &[opened(1, "abc", 0), decided(2, "abc", 60, "approved"), lapsed(3, 700),
              entry(4, 900, "gate_escalation_claimed", serde_json::json!({"escalation_id": "abc"}))],
            T0 + 1000,
        );
        assert_eq!(rows[0].status, LedgerStatus::Approved);
        assert!(rows[0].claimed_at.is_some(), "the re-issue's claim reads as claimed");

        // Nobody ruled: still `expired`, exactly as before.
        let rows = project(
            &[opened(1, "abc", 0), entry(2, 3700, "gate_escalation_expired", serde_json::json!({
                "escalation_id": "abc", "plugin_id": "p", "lapse_kind": "undecided",
            }))],
            T0 + 3800,
        );
        assert_eq!(rows[0].status, LedgerStatus::Expired);
        assert!(rows[0].lapsed_unclaimed_at.is_none());
    }

    /// dp asked for law edits and grants in the same ledger. They are not decidable, so they are
    /// Recorded — present and reviewable, with nothing to approve.
    #[test]
    fn law_edits_and_grants_are_recorded_rows() {
        let rows = project(
            &[
                entry(1, 0, "policy_edit",
                      serde_json::json!({"change": "set_preset", "preset": "safety"})),
                entry(2, 10, "policy_instance_grant",
                      serde_json::json!({"plugin_id": "kimi-code", "preset": "permissive"})),
            ],
            T0 + 100,
        );
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.status == LedgerStatus::Recorded));
        let law = rows.iter().find(|r| r.kind == LedgerKind::LawEdit).expect("law edit row");
        assert_eq!(law.subject.as_deref(), Some("set_preset: safety"));
        assert!(rows.iter().any(|r| r.kind == LedgerKind::Permission));
    }

    /// A LAPSE AND A WITHDRAWAL ARE NOT THE SAME END, and until these two events were declared
    /// the ledger rendered them identically.
    ///
    /// Both fell through to the clock-derived branch at the bottom of `project`, which turns any
    /// still-`Open` row past its horizon into `Expired`. So "nobody answered" and "the asker took
    /// it back" arrived at the operator as one word. That is #499's lossy-finality defect on the
    /// operator surface rather than the chain.
    ///
    /// The `now` here is the control, and it is the whole test: it sits BEFORE both horizons, so
    /// the clock branch would call each of these rows `Open`. Any `Expired` or `Withdrawn` below
    /// can therefore only have come from the RECORDED terminal event. Read with a `now` past the
    /// horizon this test would pass on the old code for the expiry arm and prove nothing.
    #[test]
    fn a_withdrawal_and_a_lapse_are_distinguishable_and_read_from_the_record_not_the_clock() {
        let rows = project(
            &[
                opened(1, "lapsed", 0),
                entry(2, 10, "gate_escalation_expired",
                      serde_json::json!({"escalation_id": "lapsed", "plugin_id": "claude-code"})),
                opened(3, "taken-back", 0),
                entry(4, 10, "gate_escalation_withdrawn",
                      serde_json::json!({"escalation_id": "taken-back", "plugin_id": "claude-code"})),
            ],
            // Both `opened` rows expire at T0+3600. Well inside it: the clock says Open.
            T0 + 20,
        );
        assert_eq!(rows.len(), 2, "each terminal event lands ON its open row, not beside it");
        let lapsed = rows.iter().find(|r| r.id == "lapsed").expect("the lapsed row");
        let taken_back = rows.iter().find(|r| r.id == "taken-back").expect("the withdrawn row");
        assert_eq!(
            lapsed.status,
            LedgerStatus::Expired,
            "a recorded lapse must terminate the row even though the clock still calls it open"
        );
        assert_eq!(
            taken_back.status,
            LedgerStatus::Withdrawn,
            "a withdrawal read as anything else is the defect: nobody ruled, and nobody failed to"
        );
        assert_ne!(
            lapsed.status, taken_back.status,
            "the two ends this test exists to separate came back as one status"
        );
        // Nobody decided either of these. A `decided_by` here would manufacture a ruler.
        assert!(lapsed.decided_by.is_none() && taken_back.decided_by.is_none());
        // But both are terminal, so both carry WHEN and the hash that says so.
        assert!(lapsed.decided_at.is_some() && lapsed.decided_hash.is_some());
        assert!(taken_back.decided_at.is_some() && taken_back.decided_hash.is_some());
        // And the countdown says which end it was. `0s left` is true of the lapse and a small
        // lie about the withdrawal — its window was still open when the asker retired it.
        assert_eq!(lapsed.secs_remaining, Some(0), "a lapse is the clock running out");
        assert_eq!(
            taken_back.secs_remaining, None,
            "a withdrawal did not run out of time, and must not report that it did"
        );
    }

    /// The orphan direction: a terminal event whose `opened` row scrolled out of the window is
    /// still a fact, and dropping it would be the silent truncation this module refuses.
    #[test]
    fn a_terminal_escalation_event_survives_losing_its_open_row() {
        let rows = project(
            &[entry(1, 0, "gate_escalation_withdrawn",
                    serde_json::json!({"escalation_id": "orphan", "plugin_id": "claude-code",
                                       "marker": "pre_tool_use.py"}))],
            T0 + 100,
        );
        assert_eq!(rows.len(), 1, "an orphaned terminal event must still produce a row");
        assert_eq!(rows[0].id, "orphan", "the row must key on the escalation, not the hash");
        assert_eq!(rows[0].status, LedgerStatus::Withdrawn);
    }

    /// Non-governance traffic must not leak into the admin ledger — that is the whole point of a
    /// separate view.
    #[test]
    fn member_acts_are_not_admin_acts() {
        let rows = project(
            &[
                entry(1, 0, "outcome", serde_json::json!({"plugin_id": "claude-code"})),
                entry(2, 10, "policy_decision", serde_json::json!({"decision": "deny"})),
                opened(3, "abc", 20),
            ],
            T0 + 100,
        );
        assert_eq!(rows.len(), 1, "only the escalation is an admin act");
        assert_eq!(rows[0].id, "abc");
    }

    #[test]
    fn newest_first() {
        let rows = project(&[opened(1, "old", 0), opened(2, "new", 10)], T0 + 20);
        assert_eq!(rows[0].id, "new");
        assert_eq!(rows[1].id, "old");
    }

    #[test]
    fn counts_are_computed_before_the_filter_so_tabs_stay_honest() {
        let rows = project(
            &[
                opened(1, "live", 0),
                opened(2, "stale", 0),
                decided(3, "stale", 60, "denied"),
                entry(4, 70, "policy_edit", serde_json::json!({"change": "add_rule"})),
            ],
            T0 + 600,
        );
        let p = page(rows, "open", 100);
        assert_eq!(p.rows.len(), 1, "the page shows only open");
        assert_eq!(p.counts.all, 3, "but the counts still describe everything");
        assert_eq!(p.counts.open, 1);
        assert_eq!(p.counts.denied, 1);
        assert_eq!(p.counts.recorded, 1);
    }

    /// A typo in the filter must show nothing, not everything. Widening on an unrecognised value
    /// would hand an operator an unfiltered view labelled as filtered.
    #[test]
    fn an_unknown_status_filter_matches_nothing() {
        let rows = project(&[opened(1, "abc", 0)], T0 + 10);
        assert_eq!(page(rows, "aproved", 100).rows.len(), 0);
    }

    #[test]
    fn an_escalation_with_no_horizon_is_not_shown_as_decidable() {
        let e = entry(
            1,
            0,
            "gate_escalation_opened",
            serde_json::json!({"escalation_id": "nohorizon", "plugin_id": "x"}),
        );
        let rows = project(&[e], T0 + 10);
        assert_eq!(rows[0].status, LedgerStatus::Expired,
                   "a button that cannot work must not be rendered as open");
    }

    #[test]
    fn scope_requests_share_the_ledger_with_escalations() {
        let rows = project(
            &[
                entry(1, 0, "scope_requested",
                      serde_json::json!({"request_id": "r1", "plugin_id": "kimi-code",
                                         "path": "/repo/x", "expires_at": T0 + 3600,
                                         "reason": "needs the file"})),
                entry(2, 60, "scope_granted",
                      serde_json::json!({"request_id": "r1", "plugin_id": "kimi-code",
                                         "granted_by": "operator", "via": "operator_session",
                                         "decision_reason": "fine"})),
            ],
            T0 + 120,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, LedgerKind::ScopeRequest);
        assert_eq!(rows[0].status, LedgerStatus::Approved);
        assert_eq!(rows[0].subject.as_deref(), Some("/repo/x"));
    }

    #[test]
    fn a_scope_withdrawal_closes_the_request_as_withdrawn_not_denied() {
        let rows = project(
            &[
                entry(1, 0, "scope_requested",
                      serde_json::json!({"request_id": "r1", "plugin_id": "kimi-code",
                                         "path": "/repo/x", "expires_at": T0 + 3600,
                                         "reason": "an unnecessary probe"})),
                entry(2, 60, "scope_withdrawn",
                      serde_json::json!({"request_id": "r1", "plugin_id": "kimi-code",
                                         "granted_by": "asker:kimi-code", "via": "asker_withdrawal",
                                         "decision_reason": "the probe was mistaken"})),
            ],
            T0 + 120,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, LedgerKind::ScopeRequest);
        assert_eq!(rows[0].status, LedgerStatus::Withdrawn);
        assert!(rows[0].status.matches("withdrawn"));
        assert!(!rows[0].status.matches("denied"));
        assert_eq!(rows[0].decided_by.as_deref(), Some("asker:kimi-code"));
        assert_eq!(rows[0].decided_via.as_deref(), Some("asker_withdrawal"));
        assert_eq!(rows[0].decision_reason.as_deref(), Some("the probe was mistaken"));
    }

    /// The society floor is the widest permission surface on the box. Its attempts and
    /// completions must each remain independently reviewable: folding an intent into its
    /// terminal fact would make a failed durable mutation disappear from the ledger.
    #[test]
    fn society_floor_intents_and_terminal_facts_are_distinct_permission_rows() {
        let rows = project(
            &[
                entry(1, 0, "society_floor_intent",
                      serde_json::json!({"path": "/repo/shared"})),
                entry(2, 10, "society_floor_added",
                      serde_json::json!({"path": "/repo/shared", "intent": "hash1"})),
                entry(3, 20, "society_floor_remove_intent",
                      serde_json::json!({"path": "/repo/shared"})),
                entry(4, 30, "society_floor_removed",
                      serde_json::json!({"path": "/repo/shared", "intent": "hash3"})),
            ],
            T0 + 60,
        );
        assert_eq!(rows.len(), 4, "every intent and terminal fact is its own row");
        assert!(rows.iter().all(|r| r.kind == LedgerKind::Permission));
        assert!(rows.iter().all(|r| r.status == LedgerStatus::Recorded));
        assert!(rows.iter().all(|r| r.subject.as_deref() == Some("/repo/shared")));
        assert_eq!(
            rows.iter().map(|r| r.event_type.as_str()).collect::<Vec<_>>(),
            vec![
                "society_floor_removed",
                "society_floor_remove_intent",
                "society_floor_added",
                "society_floor_intent",
            ],
            "newest-first projection must retain all four event identities"
        );
    }

    /// Events that annotate an existing row rather than creating one. They are governance events —
    /// the ledger must read them — but a claim with no ask in the window is not itself a row.
    const ANNOTATION_ONLY: &[&str] = &[
        "gate_escalation_claimed",
        "gate_escalation_corroborated",
        "gate_escalation_coalesced",
        "gate_escalation_payload_drift",
        "gate_escalation_payload_assertion_mismatch",
        "ladder_advisory_verdict",
    ];

    #[test]
    fn every_declared_governance_event_is_actually_projected() {
        // A drift guard: adding a name to GOVERNANCE_EVENTS without a match arm would silently
        // filter entries in and then drop them, producing a ledger that under-reports.
        let mut missing = Vec::new();
        for ev in GOVERNANCE_EVENTS.iter().filter(|e| !ANNOTATION_ONLY.contains(e)) {
            let data = serde_json::json!({
                "escalation_id": "x", "request_id": "x", "plugin_id": "p",
                "change": "c", "path": "/repo/x", "expires_at": T0 + 3600,
            });
            if project(&[entry(1, 0, ev, data)], T0).is_empty() {
                missing.push(*ev);
            }
        }
        assert!(missing.is_empty(), "declared but not projected: {missing:?}");
    }

    /// THE EXEMPTION ABOVE WAS A HOLE. `ANNOTATION_ONLY` excuses an event from the guard
    /// entirely, so an annotation event with NO match arm at all passed it: declared, filtered
    /// in, dropped in `_ => {}`, and green. That is precisely the under-reporting the guard
    /// exists to stop, reachable through its own exception list.
    ///
    /// An annotation is projected iff it CHANGES the row it annotates. So each one is projected
    /// beside an open ask and the row must differ from the ask alone. Compared as serialized
    /// JSON because that is what a ledger reader actually receives — a field skipped from
    /// serialization is, to them, a field that does not exist.
    #[test]
    fn every_annotation_only_event_visibly_changes_the_row_it_annotates() {
        let bare = serde_json::to_value(project(&[opened(1, "x", 0)], T0 + 60)).unwrap();
        let mut inert = Vec::new();
        for ev in ANNOTATION_ONLY {
            let data = serde_json::json!({"escalation_id": "x", "plugin_id": "p"});
            let with = serde_json::to_value(
                project(&[opened(1, "x", 0), entry(2, 5, ev, data)], T0 + 60),
            )
            .unwrap();
            if with == bare {
                inert.push(*ev);
            }
        }
        assert!(
            inert.is_empty(),
            "annotation events that leave their row untouched — declared, exempted, and \
             invisible to every ledger reader: {inert:?}"
        );
    }
}
