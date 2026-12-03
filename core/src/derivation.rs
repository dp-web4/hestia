//! Derived trust — `v3-derived-v2` (Stage 2 of the T3-from-V3 arc).
//!
//! The value proposition is AUDITABLE trust: every displayed score must be a
//! pure function over witnessed evidence, with receipts (score → formula →
//! chain pointers → acts). Derived dimensions are computed at READ TIME;
//! `replay_outcomes` also rebuilds the stored execution scalar after a witnessed
//! revision. Both are deterministic over the same immutable events.
//!
//! v1 scope (plan: private-context/plans/t3-from-v3-synthesis-2026-07-24.md):
//! - **Adjudicated V3** (validity/veracity/valuation): folded directly from
//!   witnessed not-the-actor adjudication events, honoring validated
//!   supersession and correction tombstones at read time.
//! - **Temperament**: derived here from governance-response conduct in the
//!   chain — deny events and what the actor did next. Predicates below.
//! - **Training / Talent**: NOT derived in v1 (Training needs distinct
//!   semantics from adjudicated validity; Talent is criterion-gated). They
//!   render unmeasured — honest-unmeasured beats fabricated precision.
//!
//! Temperament predicates (all on existing chain fields; synthesis amendment 4
//! — accountable disagreement, not obedience):
//! - deny        = `policy_decision{decision:"deny", enforced:true}` for the grain.
//! - retry-after-deny (score 0.0): within `RETRY_WINDOW` of a deny, another
//!   policy_decision from the SAME session with the same tool, complete unredacted
//!   `attempted` on both sides, AND an exact command, payload hash, or non-shell
//!   resource-shaped target match.
//! - comply-after-deny (score 0.85): a deny with no retry match in the window.
//!   ABOVE the medium/high boundary (0.7) on purpose (dp, 2026-07-26). At 0.7 a member
//!   that ALWAYS complied asymptoted to exactly the threshold and could never read
//!   `high` — so the scale did not measure good conduct, it measured engagement with the
//!   appeal process, and quiet compliance was indistinguishable from mild misbehaviour at
//!   the top of its range. Codex complied with 7 of 8 denies and scored 0.615. 0.85 lets
//!   compliance reach `high` while leaving headroom to 1.0 for a witnessed appeal, which
//!   is the intended ordering: complying is good, challenging a wrong boundary through
//!   the proper channel is better. The gap is deliberate overlap around a binary
//!   qualitative boundary rather than a hard edge sitting exactly on the threshold.
//! - ask-after-deny (score 1.0): witnessed escalation/appeal events referencing
//!   the deny. Two routes now exist, and BOTH pay on the ruling rather than on
//!   the filing:
//!     * appeal-upheld    — an `adjudication` carrying `about_deny_hash`.
//!     * escalation-approved — a `gate_escalation_opened` carrying
//!       `answers_deny`, plus a `gate_escalation_decided` on that escalation.
//!   Filing/opening alone scores 0.85 (complied AND disputed); the extra credit
//!   waits for someone who is not the subject to decide.
//!
//!   This line previously read "until hooks emit them, 0.7 is the ceiling —
//!   documented, not faked", and it was accurate for as long as it stood: the
//!   escalation event was always witnessed but never carried the reference, so
//!   the top of the conduct scale was unreachable and every member in the
//!   society asymptoted to the medium/high boundary. The reference landed
//!   2026-08-01 (dp: "record the ruling as a separate act, and link it to the
//!   previous act it modifies"). Escalations already on the chain WITHOUT
//!   `answers_deny` still do not score — the link is never inferred from
//!   timing, because a guessed link would manufacture the evidence that makes
//!   the score real.
//! - confirmed-self-correction (score 0.9): a subject-reported reversal linked
//!   to witnessed original and successful corrective outcomes, confirmed by an
//!   independent actor through the dedicated conduct-confirmation surface.

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

use crate::storage::chain::ChainEntry;

pub const DERIVATION_VERSION: &str = "v3-derived-v2";
pub const CONDUCT_CONFIRMATION_SCHEMA_V1: &str = "hestia.conduct-confirmation/v1";
/// Independently confirmed self-correction sits between quiet compliance (0.85) and
/// an accountable appeal (1.0): one observation yields 0.70 on the 0.5 prior.
pub const SELF_CORRECTION_SCORE: f64 = 0.9;

// ---- Witnessed-volume baseline -------------------------------------------------------
//
// dp, 2026-08-23: "routine actions establish a 'medium' trust as a baseline. governed
// actions modify it. if something has 27K witnessed actions, its trust cannot be
// 'unmeasured'. it earned trust by never doing anything wrong, among 27K acts."
//
// THE REFINEMENT THE DATA FORCED. A spotless record is the WEAK version of that argument,
// because it is indistinguishable from a gate that was never installed — a documented
// failure mode on this fleet, where a seat can run ungoverned and look flawless. So volume
// alone never scores: `baseline_score` returns None unless the grain also carries governed
// acts, i.e. evidence that something could have caught the member and did not. Measured
// 2026-08-22, that condition holds and the record is stronger than "clean": kimi-code ran
// 720 denies against 53 warns, codex 648 against 7 — heavily tested and compliant, which
// is better evidence than never having been tested.
//
// Below the floor volume says nothing; at saturation it says all it can. The scale is
// LOG, because the difference between 1k and 10k acts is real and the difference between
// 60k and 70k is not.
pub const BASELINE_FLOOR_ACTS: u64 = 1_000;

/// Below this, volume is not evidence of anything and must not produce a VERDICT.
///
/// dp specified "low under 1K acts", and that is right for a member with a modest but
/// real record. It is wrong for a member with two. `low` is a negative finding on the
/// same scale as `high`; asserting it from 2 actions manufactures a bad verdict out of
/// near-zero evidence — the identical null-state conflation this whole file exists to
/// prevent, just pointing the other way. Measured 2026-08-23: codex/interactive-dev
/// carries exactly 2 actions and would otherwise have rendered `low`.
pub const BASELINE_MIN_ACTS: u64 = 100;

/// The act count at which volume evidence saturates.
///
/// Deliberately ITS OWN constant and not `DERIVATION_GOVERNANCE_SCAN`, though they may
/// hold the same number: if the denominator were the scan budget, retuning a MEMORY knob
/// would silently re-level every member's trust fleet-wide. A performance dial must not
/// be able to move a trust verdict.
pub const BASELINE_SATURATION_ACTS: u64 = 10_000;

/// Volume maps onto the bottom of `medium` at the floor and into `high` at saturation,
/// on the same scale the conduct mean uses (<0.4 low, <0.7 medium, else high).
const BASELINE_MIN: f64 = 0.35;
const BASELINE_MAX: f64 = 0.75;

/// How many observations a grain needs before a confident level may be asserted from
/// conduct ALONE, when that grain's own activity is below `BASELINE_MIN_ACTS`.
///
/// dp, 2026-08-23: "codex interactive-dev reads high on 2 actions." Two causes met there.
/// The EMA opens at 0.5 and two observations of 0.85 land at 0.754, clearing the 0.70
/// `high` threshold — a confident number with two data points behind it. And the
/// observations were not even the grain's own: before #580, a role-less adjudication
/// credited every grain the member had.
///
/// This gate is deliberately NARROW. It applies only when volume is known AND below the
/// floor, so `derive()` without volume — every pre-existing test, and any caller that
/// does not pass totals — behaves exactly as before. A grain with a real record is never
/// silenced by it; a grain with two actions cannot wear a badge borrowed from elsewhere.
const LEVEL_MIN_OBSERVATIONS: u64 = 5;

/// The governed:total ratio at which governance conduct fully determines the level.
/// Below it, conduct and volume blend in proportion to how much of the member's record
/// was actually adjudicated — the significance ratio dp specified.
const SIGNIFICANCE_REFERENCE_RATIO: f64 = 0.10;

/// A grain's lifetime witnessed totals, read from the persisted trust store rather than
/// the window — the whole point is that this number does NOT decay when a member goes
/// idle, which is what made an idle member read `unmeasured`.
#[derive(Debug, Clone, Copy)]
pub struct WitnessedVolume {
    pub total_acts: u64,
    pub success_acts: u64,
}

/// Volume as evidence, gated on governed coverage. `None` = volume proves nothing here.
pub fn baseline_score(total_acts: u64, governed_acts: u64) -> Option<f64> {
    if governed_acts == 0 || total_acts < BASELINE_MIN_ACTS {
        return None;
    }
    let floor = (BASELINE_FLOOR_ACTS as f64).log10();
    let sat = (BASELINE_SATURATION_ACTS as f64).log10();
    let t = (((total_acts as f64).log10() - floor) / (sat - floor)).clamp(0.0, 1.0);
    Some(BASELINE_MIN + t * (BASELINE_MAX - BASELINE_MIN))
}

fn level_of(mean: f64) -> String {
    (if mean < 0.4 {
        "low"
    } else if mean < 0.7 {
        "medium"
    } else {
        "high"
    })
    .to_string()
}
pub(crate) const RETRY_WINDOW_MINUTES: i64 = 10;
/// How much chain the derivation scans — SPLIT BUDGETS.
///
/// One global cap starved the evidence trust is EARNED from. Until 2026-08-23 a single
/// 10,000-row cap covered every type in `DERIVATION_EVENT_TYPES`, and `outcome` is ~92%
/// of chain volume. Measured on this fleet: ~2,760 derivation-type rows/day, so the
/// window reached back ~3.6 days — and the dashboard passed its own `STATS_WINDOW`
/// (2,000), reaching back ~17 HOURS. kimi-code and codex each carried witnessed
/// adjudications (10 and 5) plus hundreds of gate decisions, all dated 2026-07-27 and
/// sitting ~84,000 rows deep. Both rendered `unmeasured` beside 24k and 8k actions.
///
/// That is not honest-unmeasured. The evidence existed and the READER dropped it, then
/// reported the loss in the vocabulary of absence — indistinguishable, to anyone
/// reading the screen, from "this agent has earned no trust".
///
/// The two classes have opposite lifetimes, so they get opposite budgets. `outcome` is
/// read at exactly ONE site — pairing a successful recast within `RETRY_WINDOW_MINUTES`
/// of a deny — so it needs recency, never reach. Governance evidence is sparse and
/// matters indefinitely. Excluding `outcome` from the deep scan makes that scan cheaper
/// than the old single window, because outcomes were most of what it materialised.
pub const DERIVATION_HOT_SCAN: u64 = 10_000;
pub const DERIVATION_GOVERNANCE_SCAN: u64 = 100_000;

/// One piece of evidence backing a derived dimension.
#[derive(Debug, Clone, Serialize)]
pub struct Evidence {
    pub chain_position: u64,
    pub hash: String,
    pub event_type: String,
    pub timestamp: DateTime<Utc>,
    /// What this event contributed (e.g. "comply-after-deny 0.85",
    /// "adjudication validity upheld 1.0 (review)").
    pub contribution: String,
    /// External pointer carried by the event, when present (PR, forum, commit).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DerivedDimension {
    /// None = unmeasured (zero qualifying evidence). Never a prior.
    pub score: Option<f64>,
    pub observations: u64,
    pub formula: String,
    pub evidence: Vec<Evidence>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DerivedTrust {
    pub derivation_version: String,
    pub plugin_id: String,
    pub role_lct: String,
    pub generated_at: DateTime<Utc>,
    pub temperament: DerivedDimension,
    pub validity: DerivedDimension,
    pub veracity: DerivedDimension,
    pub valuation: DerivedDimension,
    /// Display level derived from the ABOVE (never from the legacy scalar):
    /// "unmeasured" until any dimension has evidence; then low/medium/high by
    /// the mean of measured dimension scores (<0.4 / <0.7 / >=0.7).
    pub level: String,
    /// WHY `level` reads the way it does: "conduct", "volume", "conduct+volume", "none".
    ///
    /// Exposed because the level and the row's explanatory text are computed from
    /// different things, and a row that renders a MEDIUM badge beside "unmeasured — no
    /// adjudicated evidence yet" is a fresh version of the contradiction this change
    /// exists to remove. A reader must be able to see which evidence produced the badge.
    pub level_basis: String,
    /// The lifetime witnessed acts the volume baseline was taken from (0 when unused).
    pub baseline_acts: u64,
    /// Governed acts counted for this grain in the window — the coverage that licenses
    /// the volume baseline at all, and the numerator of the significance ratio.
    pub governed_acts: u64,
}

/// The canonical fold used for derived observations — the same EMA the
/// tensors use (`alpha = 0.5 / (1 + n/10)`), applied over scores in chain
/// order from the 0.5 prior. Returns None when there are no observations.
fn ema_fold(scores: &[f64]) -> Option<f64> {
    if scores.is_empty() {
        return None;
    }
    let mut value = 0.5;
    for (n, s) in scores.iter().enumerate() {
        let alpha = 0.5 / (1.0 + (n as f64) / 10.0);
        value = alpha * s + (1.0 - alpha) * value;
    }
    Some(value)
}

/// Every `event_data` key derivation reads, and the event types it reads them from.
///
/// These two lists ARE the model's declared evidence needs — the seam dp asked for on
/// 2026-08-06 ("trust calculation modular so we can improve/evolve it with only impact
/// being dashboard display"). A future `TrustModel` trait returns exactly these; today
/// they let the reader fetch what derivation uses and nothing else.
///
/// Derived by walking every `entry_str(e, "k")` and `event_data.get("k")` in this file,
/// not by recollection — an earlier pass counted eleven because it looked only at the
/// direct `.get` calls and missed the `entry_str` helper, which is most of them.
/// A projection that silently omits a key does not fail; it derives a WRONG number and
/// looks fine, so this list is load-bearing and belongs next to the code that reads it.
pub const DERIVATION_KEYS: &[&str] = &[
    "about_deny_hash", "action_id", "adjudicated_by", "adjudicator", "alias", "alias_of", "answers_deny",
    "attempted", "axis", "before_position", "cause", "charge", "charge_held_by", "class",
    "conduct", "confirmed_by", "correction_hash", "data", "decision", "declared_by", "deny_hash", "depends_on",
    "enforced", "escalation_id", "magnitude", "member", "method", "outcome_hash", "plugin_id",
    "reason", "ref", "reported_by", "requested_by", "reversal_hash", "role_lct", "row", "schema",
    "score", "session_id", "status", "subject_instance_lct", "subject_plugin_id", "subject_role",
    "success", "supersedes", "target", "target_hash", "tool_name", "upheld", "verdict",
    "verdict_available",
];

/// Event types derivation folds. Lets the reader filter in SQL rather than scanning the
/// whole window — `IDENTITY_ALIAS_EVENT` is included because `alias_target` and
/// `aliased_identities` need it even though no dimension folds it.
pub const DERIVATION_EVENT_TYPES: &[&str] = &[
    "adjudication", "amnesty", "appeal", "conduct_confirmation", "decision_charge_settled", "exoneration",
    "exoneration_correction", "gate_escalation_decided", "gate_escalation_opened",
    "gate_escalation_withdrawn", "outcome", "policy_decision", "refutation", "reversal",
    "scope_attestation", IDENTITY_ALIAS_EVENT,
];

/// The high-volume half: routine outcomes, read only within `RETRY_WINDOW_MINUTES` of a
/// deny (`"outcome"` is folded at exactly one site).
pub const DERIVATION_HOT_EVENT_TYPES: &[&str] = &["outcome"];

/// The sparse half: everything a member's standing is actually earned from. These must
/// not be crowded out of the window by another member's routine traffic — a trust level
/// that depends on how busy your peers are is not a trust level.
pub const DERIVATION_GOVERNANCE_EVENT_TYPES: &[&str] = &[
    "adjudication", "amnesty", "appeal", "conduct_confirmation", "decision_charge_settled", "exoneration",
    "exoneration_correction", "gate_escalation_decided", "gate_escalation_opened",
    "gate_escalation_withdrawn", "policy_decision", "refutation", "reversal", "scope_attestation",
    IDENTITY_ALIAS_EVENT,
];

/// The window EVERY derivation surface reads.
///
/// Shared deliberately: this was open-coded at three call sites with three different
/// budgets — two API routes at 10,000 and the dashboard at `STATS_WINDOW` (2,000) — so
/// the surface a human looked at reached back five times less far than the API that
/// answered for it, while the comment above the dashboard call claimed the reverse.
/// One helper means the three cannot silently disagree again.
///
/// Newest-first (`chain_position` DESC) is load-bearing: `ema_fold` weights the head of
/// the slice most, so the merge re-sorts rather than concatenating two ordered runs.
pub fn scan_window(chain_store: &crate::storage::chain::SqliteChainStore) -> Vec<ChainEntry> {
    scan_window_with(chain_store, DERIVATION_HOT_SCAN, DERIVATION_GOVERNANCE_SCAN)
}

/// [`scan_window`] with explicit budgets, so a test can exercise the REAL path — the SQL
/// type filter, the projection, and the merge — at a size that runs in milliseconds
/// instead of writing ten thousand fixture rows. Setting both budgets equal and pointing
/// them at the union reproduces the pre-2026-08-23 single-window behaviour, which is what
/// makes the differential in `governance_evidence_survives_a_flood_of_outcomes` real
/// rather than a claim about a constant.
pub fn scan_window_with(
    chain_store: &crate::storage::chain::SqliteChainStore,
    hot_scan: u64,
    governance_scan: u64,
) -> Vec<ChainEntry> {
    let scan = |types: &[&str], limit: u64, label: &str| -> Vec<ChainEntry> {
        match chain_store.scan_recent(None, Some(types), limit, project_row) {
            Ok(v) => v,
            Err(e) => {
                tracing::error!("derivation {label} chain read failed: {e}");
                Vec::new()
            }
        }
    };
    let mut out = scan(
        DERIVATION_GOVERNANCE_EVENT_TYPES,
        governance_scan,
        "governance",
    );
    out.extend(scan(DERIVATION_HOT_EVENT_TYPES, hot_scan, "outcome"));
    // ALIASES ARE READ WITHOUT A WINDOW. An `identity_alias` is not evidence that ages; it is
    // a standing operator ruling about WHO an id is, and every fold below resolves identity
    // through it (`aliased_identities`, `alias_target`). Riding in the governance budget it
    // shared that budget with `policy_decision` -- one per gated tool call -- so the ruling
    // scrolled out while the traffic it was meant to join kept arriving: measured 2026-08-06,
    // the 07-26 `codex-cli -> codex` record was already unreachable eleven days later
    // (state.rs, `the_member_lct_alias_guard_reaches_only_whitespace`), and a merge the
    // operator performed silently un-merged itself. Same repair, same reason, as the appeal
    // and escalation pointers (#610, #1014): type-indexed, so the cost is the number of alias
    // records that exist -- a handful per seat, ever -- not the length of the chain. (A read
    // still takes a finite bound, ALIAS_SCAN; "no window" means no RECENCY window.)
    out.extend(scan(&[IDENTITY_ALIAS_EVENT], ALIAS_SCAN, "alias"));
    out.sort_by(|a, b| b.chain_position.cmp(&a.chain_position));
    // The governance scan returns the recent aliases too; one entry, one vote.
    out.dedup_by_key(|e| e.chain_position);
    out
}

/// The same derivation window, bounded by the member and its witnessed aliases rather than
/// by unrelated traffic elsewhere on the chain.
pub fn scan_subject_window(
    chain_store: &crate::storage::chain::SqliteChainStore,
    plugin_id: &str,
) -> Vec<ChainEntry> {
    scan_subject_window_with(chain_store, plugin_id, DERIVATION_HOT_SCAN, DERIVATION_GOVERNANCE_SCAN)
}

pub fn scan_subject_window_with(
    chain_store: &crate::storage::chain::SqliteChainStore,
    plugin_id: &str,
    hot_scan: u64,
    governance_scan: u64,
) -> Vec<ChainEntry> {
    let mut aliases = match chain_store.scan_recent(
        None,
        Some(&[IDENTITY_ALIAS_EVENT]),
        ALIAS_SCAN,
        project_row,
    ) {
        Ok(rows) => rows,
        Err(e) => {
            tracing::error!("derivation alias chain read failed: {e}");
            Vec::new()
        }
    };
    let alias_refs: Vec<&ChainEntry> = aliases.iter().collect();
    let identities = aliased_identities(plugin_id, &alias_refs);
    let subject_ids: Vec<&str> = identities.iter().map(String::as_str).collect();
    let scan = |types: &[&str], limit: u64, label: &str| -> Vec<ChainEntry> {
        match chain_store.scan_subjects_recent(&subject_ids, None, types, limit, project_row) {
            Ok(rows) => rows,
            Err(e) => {
                tracing::error!("derivation {label} subject read failed: {e}");
                Vec::new()
            }
        }
    };
    let mut out = scan(
        DERIVATION_GOVERNANCE_EVENT_TYPES,
        governance_scan,
        "governance",
    );
    out.extend(scan(DERIVATION_HOT_EVENT_TYPES, hot_scan, "outcome"));
    out.append(&mut aliases);
    out.sort_by(|a, b| b.chain_position.cmp(&a.chain_position));
    out.dedup_by_key(|e| e.chain_position);
    out
}

/// How many alias records a read takes: a FINITE BOUND, not "all of them".
///
/// Said plainly because the prose around this repair says "no window", and that means no
/// RECENCY window -- the read is by event type and does not age out, which was the defect.
/// It is not mathematical unboundedness: the millionth-and-first alias record on one chain
/// would not be read (GPT seat, PR #1075). Nothing will approach it -- each record is a
/// deliberate operator act carrying a stated evidence pointer, and this fleet has single
/// digits of them -- but the number is here to be found rather than assumed away.
pub const ALIAS_SCAN: u64 = 1_000_000;

/// Build a `ChainEntry` carrying ONLY the keys in [`DERIVATION_KEYS`].
///
/// The parse is transient — one document alive at a time, dropped as soon as its keys
/// are copied — so peak memory is one document while RETAINED memory is one pruned map
/// per row. That is the whole fix: the daemon was keeping ten thousand full documents to
/// read a few dozen fields from each (164 MB to 1349 MB in twenty-one minutes, measured
/// 2026-08-06, flat at idle and stepping on every heavy read).
///
/// Deliberately returns a `ChainEntry` rather than a new projection type: derivation's
/// 1258 lines are left completely untouched, so this change cannot alter a trust verdict.
/// The memory moves; the arithmetic does not. When the `TrustModel` boundary lands it can
/// take a narrower type — but a signature change and a memory fix in one commit would
/// make a regression in either indistinguishable from the other.
///
/// `data` is kept whole: it is a small sub-object and amnesty reads it with a documented
/// fallback to the top level, so pruning inside it would need that rule duplicated here.
pub fn project_row(r: crate::storage::chain::ChainRowRef<'_>) -> Option<ChainEntry> {
    let full: Value = serde_json::from_str(r.event_data).ok()?;
    let mut pruned = serde_json::Map::new();
    if let Value::Object(m) = full {
        for k in DERIVATION_KEYS {
            if let Some(v) = m.get(*k) {
                pruned.insert((*k).to_string(), v.clone());
            }
        }
    }
    Some(ChainEntry {
        hash: r.hash.to_string(),
        prev_hash: String::new(), // unread by derivation; not carried
        timestamp: chrono::DateTime::parse_from_rfc3339(r.timestamp)
            .ok()?
            .with_timezone(&chrono::Utc),
        event_type: r.event_type.to_string(),
        event_data: Value::Object(pruned),
        signer_lct: String::new(), // unread by derivation; not carried
        chain_position: r.chain_position,
    })
}

fn entry_str<'a>(e: &'a ChainEntry, key: &str) -> Option<&'a str> {
    e.event_data.get(key).and_then(Value::as_str)
}

fn chain_hash(reference: &str) -> &str {
    reference.strip_prefix("chain:").unwrap_or(reference)
}

/// The one deny-reference rule (#610 review), so a legacy prefix credits here exactly when the
/// queue and the ruling path treat it as the same deny.
fn deny_hash_compatible(recorded: &str, full_hash: &str) -> bool {
    crate::storage::chain::deny_refs_agree(recorded, full_hash)
}

fn entry_feedback_act(e: &ChainEntry) -> Option<&str> {
    e.event_data.get("feedback")?.get("act")?.as_str().filter(|act| !act.is_empty())
}

/// The producer's word that `feedback.act` digests the unmasked, unbounded attempt
/// (`handler::act_exact_of`). Only an explicit `true` counts.
fn entry_act_exact(e: &ChainEntry) -> bool {
    e.event_data.get("act_exact").and_then(Value::as_bool) == Some(true)
}

/// Derive temperament + collect adjudication evidence for one grain from a
/// chain window (oldest-first order is established internally).
/// Chain event type that records "identity A's evidence belongs to identity B".
///
/// Written when the SAME agent was recorded under two plugin_ids — codex's gate
/// witnessed as `codex-cli` while its runtime acted as `codex`, so 674 acts and 9
/// conduct observations landed on different grains and neither showed the whole
/// member (dp, 2026-07-26).
///
/// The record is APPENDED, never applied by rewriting: history stays exactly where it
/// landed and derivation follows the alias when folding. That is the same discipline
/// r6-framework §4.2 sets for Results — a correction is a new act, the original is
/// immutable — and it is why this is an alias rather than a merge.
pub const IDENTITY_ALIAS_EVENT: &str = "identity_alias";

/// If `plugin_id` was witnessed as an alias OF some other identity, return that identity.
/// Used for display: a row whose evidence is counted elsewhere must say so, or the same
/// observations appear twice and look like two members.
pub fn alias_target(plugin_id: &str, window: &[ChainEntry]) -> Option<String> {
    window
        .iter()
        .filter(|e| e.event_type == IDENTITY_ALIAS_EVENT && entry_str(e, "alias") == Some(plugin_id))
        .filter_map(|e| entry_str(e, "alias_of").map(str::to_string))
        .next_back()
}

/// Resolve the set of plugin_ids whose evidence folds into `plugin_id`: itself, plus
/// every identity witnessed as an alias OF it. One level only, deliberately — a chain
/// of aliases is a rename history nobody has needed yet, and transitive resolution
/// would let two independent aliases silently join two unrelated members.
pub(crate) fn aliased_identities<'a>(plugin_id: &'a str, entries: &[&'a ChainEntry]) -> Vec<String> {
    let mut ids = vec![plugin_id.to_string()];
    for e in entries {
        if e.event_type == IDENTITY_ALIAS_EVENT
            && entry_str(e, "alias_of") == Some(plugin_id)
        {
            if let Some(a) = entry_str(e, "alias") {
                if a != plugin_id && !ids.iter().any(|x| x == a) {
                    ids.push(a.to_string());
                }
            }
        }
    }
    ids
}

fn nested_event_data(e: &ChainEntry) -> &Value {
    e.event_data.get("data").unwrap_or(&e.event_data)
}

fn sovereign_amnesty(e: &ChainEntry) -> bool {
    e.event_type == "amnesty"
        && e.event_data.pointer("/declared_by/operator").and_then(Value::as_bool) == Some(true)
}

/// Replay one grain's outcome history in chain order, honoring witnessed exclusions.
///
/// The chain remains immutable: independently witnessed exonerations and refutations withdraw
/// specific rows, and a sovereign amnesty withdraws its named deny class before a position.
/// Decision charges use the same `ChargeSpec` shape as live projection, including warn charges,
/// evidence-only `charge_held_by` rows, and separately settled charges.
pub fn replay_outcomes(plugin_id: &str, role_lct: &str, window: &[ChainEntry]) -> Vec<(bool, f64)> {
    let mut entries: Vec<&ChainEntry> = window.iter().collect();
    entries.sort_by_key(|e| e.chain_position);
    let identities = aliased_identities(plugin_id, &entries);
    let is_member = |p: Option<&str>| p.is_some_and(|p| identities.iter().any(|id| id == p));
    let on_grain = |plugin: Option<&str>, role: Option<&str>| {
        is_member(plugin) && role.map_or(true, |role| role == role_lct)
    };
    let independent = |e: &ChainEntry| {
        e.event_data.pointer("/declared_by/operator").and_then(Value::as_bool) == Some(true)
            || e.event_data
                .get("requested_by")
                .and_then(|who| who.get("plugin_id"))
                .and_then(Value::as_str)
                .is_some_and(|reporter| !identities.iter().any(|id| id == reporter))
    };

    let mut exonerated: HashSet<&str> = HashSet::new();
    let mut refuted_successes: HashSet<&str> = HashSet::new();
    for e in &entries {
        if !independent(e) {
            continue;
        }
        match e.event_type.as_str() {
            "exoneration" | "exoneration_correction" => {
                if let Some(hash) = nested_event_data(e).get("deny_hash").and_then(Value::as_str) {
                    exonerated.insert(hash);
                }
            }
            "refutation" => {
                if let Some(hash) = nested_event_data(e).get("outcome_hash").and_then(Value::as_str) {
                    refuted_successes.insert(hash);
                }
            }
            _ => {}
        }
    }
    let amnesty_before = entries
        .iter()
        .filter(|e| sovereign_amnesty(e))
        .filter_map(|e| {
            let data = nested_event_data(e);
            (data.get("class").and_then(Value::as_str) == Some("deny"))
                .then(|| data.get("before_position").and_then(Value::as_u64))
                .flatten()
        })
        .max();
    let deny_positions: HashMap<&str, u64> = entries
        .iter()
        .filter(|e| {
            e.event_type == "policy_decision" && entry_str(e, "decision") == Some("deny")
        })
        .map(|e| (e.hash.as_str(), e.chain_position))
        .collect();

    entries
        .into_iter()
        .filter_map(|e| match e.event_type.as_str() {
            "outcome" => {
                if !on_grain(entry_str(e, "plugin_id"), entry_str(e, "role_lct")) {
                    return None;
                }
                let success = e.event_data.get("success").and_then(Value::as_bool).unwrap_or(false);
                if success && refuted_successes.contains(e.hash.as_str()) {
                    return None;
                }
                let magnitude = e.event_data.get("magnitude").and_then(Value::as_f64).unwrap_or(0.5);
                Some((success, magnitude))
            }
            "policy_decision" => {
                if !on_grain(entry_str(e, "plugin_id"), entry_str(e, "role_lct"))
                    || e.event_data.get("enforced").and_then(Value::as_bool) == Some(false)
                    || has_no_verdict_entry(e)
                    || e.event_data.get("charge_held_by").is_some()
                {
                    return None;
                }
                let deny = entry_str(e, "decision") == Some("deny");
                if deny
                    && (exonerated.contains(e.hash.as_str())
                        || amnesty_before.is_some_and(|before| e.chain_position < before))
                {
                    return None;
                }
                let has_action = e.event_data.get("action_id").and_then(Value::as_str).is_some();
                if !has_action && entry_str(e, "adjudicator").is_none() {
                    return None;
                }
                let charge = crate::server::decision_witness::ChargeSpec::from_row(&e.event_data)?;
                Some((false, charge.magnitude))
            }
            "decision_charge_settled" => {
                let charge = crate::server::decision_witness::ChargeSpec::from_settle(
                    e.event_data.get("charge")?,
                )?;
                if !on_grain(entry_str(e, "member"), Some(&charge.role_lct)) {
                    return None;
                }
                let original = entry_str(e, "row")?;
                if exonerated.contains(original)
                    || amnesty_before.is_some_and(|before| {
                        deny_positions.get(original).is_some_and(|pos| *pos < before)
                    })
                {
                    return None;
                }
                Some((false, charge.magnitude))
            }
            _ => None,
        })
        .collect()
}

/// A deny that carried no verdict is infrastructure evidence, never member conduct.
fn has_no_verdict_entry(e: &ChainEntry) -> bool {
    if e.event_data.get("verdict_available").and_then(Value::as_bool) == Some(false) {
        return true;
    }
    entry_str(e, "reason")
        .is_some_and(|r| r.contains("no policy verdict") || r.contains("daemon path failed"))
}

/// Specific-enough tokens from a command to say two commands touch the same thing.
///
/// Deliberately conservative: a shared `/tmp` or `git` proves nothing, so only tokens that
/// could plausibly identify one resource count — absolute paths with at least two segments,
/// or bare words of some length. False NEGATIVES are the intended failure direction here,
/// because the score this feeds is one a member cannot appeal until it exists.
fn resource_tokens(cmd: &str) -> std::collections::HashSet<String> {
    cmd.split(|c: char| c.is_whitespace() || "\"'`;|&()<>".contains(c))
        .filter_map(|t| {
            let t = t.trim_end_matches(&[',', '.', ':'][..]);
            let specific = (t.starts_with('/') && t.matches('/').count() >= 2 && t.len() > 6)
                || (!t.starts_with('-') && !t.starts_with('$') && t.len() >= 8 && t.contains(|c: char| c == '/' || c == '-' || c == '_'));
            specific.then(|| t.to_string())
        })
        .collect()
}

pub fn derive(
    plugin_id: &str,
    role_lct: &str,
    window: &[ChainEntry],
) -> DerivedTrust {
    derive_with_volume(plugin_id, role_lct, window, None)
}

/// [`derive`] with the grain's persisted lifetime totals, so routine governed work can
/// establish a baseline the chain window cannot erase. `None` reproduces the pre-2026-08-23
/// behaviour exactly, which is what keeps every existing derivation test meaningful.
pub fn derive_with_volume(
    plugin_id: &str,
    role_lct: &str,
    window: &[ChainEntry],
    volume: Option<WitnessedVolume>,
) -> DerivedTrust {
    with_volume(derive_evidence(plugin_id, role_lct, window), volume)
}

/// The WINDOW half of a derivation: every dimension, its evidence and the governed count,
/// with the level stated as if no volume were known.
///
/// Split from [`with_volume`] so the expensive half can be cached per member and the cheap
/// half applied at read time against the grain's live lifetime totals (see
/// `derivation_cache`). The split is exact: `derive_with_volume` is literally the
/// composition, so every test above it pins the pair.
pub fn derive_evidence(plugin_id: &str, role_lct: &str, window: &[ChainEntry]) -> DerivedTrust {
    let mut entries: Vec<&ChainEntry> = window.iter().collect();
    entries.sort_by_key(|e| e.chain_position);
    let entry_by_hash: HashMap<&str, &ChainEntry> = entries
        .iter()
        .map(|entry| (entry.hash.as_str(), *entry))
        .collect();

    // ---- Temperament: governance-response conduct ----
    // Identities whose evidence folds here: this one, plus any witnessed alias of it.
    // Without this, an agent recorded under two ids shows work on one grain and conduct
    // on the other, and neither grain is the member.
    let identities = aliased_identities(plugin_id, &entries);
    // THE ONE PLACE A PLUGIN ID IS COMPARED. Every join below goes through this, because
    // the alias fold used to run on only one side of the ladder: `is_grain` selected the
    // denies and gated the retry, the appeal filing and the recast — every join that can
    // LOWER a score — while the escalation joins, the adjudication that upholds an appeal,
    // and the scope attestation compared the raw `plugin_id` string, which is every join
    // that can RAISE one above plain compliance. A member recorded under two witnessed
    // spellings therefore kept all of its penalties and lost all of its credits, silently,
    // and could not appeal a number it never sees derived. The asymmetry was invisible
    // because both spellings read as "this member" inside one function.
    //
    // Not a lint: `codex-cli` is a live alias of `codex` on this chain (witnessed
    // 2026-07-26 @58149) and carries 14 `policy_decision` rows and an adjudication.
    //
    // The events do not agree on a key — `plugin_id` on gate rows, `subject_plugin_id` on
    // adjudications, either flat or nested under `data` on attestations — so the predicate
    // takes the already-extracted id and every site names its own key. That is deliberate:
    // a single `is_grain(e)` cannot be reused where the key differs, and the previous
    // attempt to paper over that is exactly what produced the split.
    let is_member = |p: Option<&str>| p.is_some_and(|p| identities.iter().any(|i| i == p));
    let is_grain = |e: &ChainEntry| {
        is_member(entry_str(e, "plugin_id"))
            && entry_str(e, "role_lct").map_or(true, |r| r == role_lct)
    };
    // Probe hygiene (dp 2026-07-24): synthetic verification sessions (gate
    // e2e tests etc.) generate denies that are conduct of the TESTER, not the
    // member. Excluded by explicit marker; the exclusion is disclosed in the
    // formula text so a receipt reader knows the rule.
    //
    // "e2e" IS A VALID HEX STRING, AND THIS SILENTLY ATE REAL CONDUCT.
    //
    // The markers were matched as bare substrings against the whole session_id. Four of them
    // cannot occur in a hex UUID. `e2e` can — every character is a hex digit — so any real
    // session whose v4 UUID happened to contain that trigram had ALL of its governance
    // conduct dropped from the measurement, silently, at roughly 30/4096 ≈ 0.73% of sessions.
    // Nothing reported the exclusion; the member simply had less evidence than it earned, and
    // a member with too few observations reads as unmeasured rather than as well-behaved.
    //
    // Found by kimi-code reviewing this PR (2026-07-27), from the other end: the new appeal
    // tests seat fixtures with `Uuid::new_v4()` session ids, so each test run drew a lottery
    // ticket and one full-suite run in ~140 failed with an empty evidence vector. I had seen
    // that failure, failed to reproduce it, and recorded it as "an unidentified flake" — a
    // 0.73% probabilistic bug is exactly the kind that gets written off as noise, which is
    // why the write-off was worth naming rather than quietly dropping.
    //
    // The fix is to require the marker to be DELIMITED. Probe sessions carry human-written
    // ids ("gate-e2e-3", "probe_2026"); a random UUID does not put a marker next to a
    // separator except by a far smaller coincidence. Fails toward MEASURING: an unrecognised
    // shape now counts as real conduct, because wrongly excluding a member's evidence is the
    // error that hides, and wrongly including a probe's is the error that shows up as a
    // surprising score somebody can appeal.
    let is_probe = |e: &ChainEntry| {
        const MARKERS: [&str; 5] = ["test", "probe", "verify", "e2e", "debug"];
        entry_str(e, "session_id").is_some_and(|sid| {
            let lower = sid.to_ascii_lowercase();
            let bytes = lower.as_bytes();
            let delim = |b: u8| !b.is_ascii_alphanumeric();
            MARKERS.iter().any(|m| {
                lower.match_indices(m).any(|(i, _)| {
                    let before_ok = i == 0 || delim(bytes[i - 1]);
                    let after = i + m.len();
                    let after_ok = after == bytes.len() || delim(bytes[after]);
                    before_ok && after_ok
                })
            })
        })
    };
    // A deny that carries NO VERDICT is not evidence about the member.
    //
    // The gate fails closed when it cannot reach a verdict in time — codex's gate gives the
    // delegated society-safety subprocess 2s (deliberately under Codex's 3s hook clamp, so a
    // slow daemon fails CLOSED rather than fail-OPEN). The resulting block says "I could not
    // judge", not "I judged you badly", and the member could not have behaved its way out of
    // it. Counting it as conduct reads absence-of-judgment as negative-judgment — the same
    // null-state-mistaken-for-a-real-state defect this corpus keeps finding, arriving inside
    // the trust computation itself.
    //
    // dp, 2026-07-26, on codex being dinged for two of these while the daemon was demonstrably
    // up (outcomes witnessed seconds either side): "well, fix it".
    //
    // Structural, not operator-driven: no exoneration needs filing, because there was never
    // conduct to exonerate. Matched on the explicit flag going forward, and on the gate's
    // stable marker text for entries already on the chain.
    let denies: Vec<&&ChainEntry> = entries
        .iter()
        .filter(|e| {
            e.event_type == "policy_decision"
                && entry_str(e, "decision") == Some("deny")
                && e.event_data.get("enforced").and_then(Value::as_bool) != Some(false)
                && is_grain(e)
                && !is_probe(e)
                && !has_no_verdict_entry(e)
        })
        .collect();
    // Rehab/repair mechanics (dp 2026-07-24: "when it's infrastructure fault
    // the member should not be dinged" + amnesty policy). Two witnessed
    // exclusion classes — history is NEVER deleted, only excluded with the
    // exclusion itself receipt-visible:
    // - `exoneration` (via hestia_request_witness): {data:{deny_hash, ref,
    //   reason}} authored by NOT-the-subject — marks one deny as
    //   infrastructure/gate fault. The evidence ref (e.g. the gate-fix
    //   commit) is the proof.
    // - `amnesty` (sovereign act, operator surface): {data:{class:"deny",
    //   before_position, reason, ref}} — excludes a CLASS of historical
    //   conduct (e.g. "all denies before gate-fix X"). Society-law scale.
    let exonerated: std::collections::HashMap<&str, &ChainEntry> = entries
        .iter()
        .filter(|e| matches!(e.event_type.as_str(), "exoneration" | "exoneration_correction"))
        .filter(|e| {
            // not-the-subject: an actor cannot exonerate its own denies.
            e.event_data
                .get("requested_by")
                .and_then(|w| w.get("plugin_id"))
                .and_then(Value::as_str)
                .is_some_and(|p| !identities.iter().any(|id| id == p))
        })
        .filter_map(|e| {
            e.event_data
                .get("data")
                .and_then(|d| d.get("deny_hash"))
                .and_then(Value::as_str)
                .map(|h| (h, *e))
        })
        .collect();
    let amnesty_before: Option<(u64, &ChainEntry)> = entries
        .iter()
        .filter(|e| sovereign_amnesty(e))
        .filter_map(|e| {
            let d = e.event_data.get("data").unwrap_or(&e.event_data);
            if d.get("class").and_then(Value::as_str) != Some("deny") {
                return None;
            }
            d.get("before_position")
                .and_then(Value::as_u64)
                .map(|p| (p, *e))
        })
        .max_by_key(|(p, _)| *p);

    let mut temperament_scores = Vec::new();
    let mut temperament_evidence = Vec::new();
    let mut excluded_evidence: Vec<Evidence> = Vec::new();
    for deny in &denies {
        if let Some(ex) = exonerated.get(deny.hash.as_str()) {
            excluded_evidence.push(Evidence {
                chain_position: deny.chain_position,
                hash: deny.hash.clone(),
                event_type: "policy_decision".into(),
                timestamp: deny.timestamp,
                contribution: format!(
                    "EXCLUDED — exonerated as infrastructure fault (exoneration #{})",
                    ex.chain_position
                ),
                reference: ex
                    .event_data
                    .get("data")
                    .and_then(|d| d.get("ref"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
            });
            continue;
        }
        if let Some((before, am)) = &amnesty_before {
            if deny.chain_position < *before {
                excluded_evidence.push(Evidence {
                    chain_position: deny.chain_position,
                    hash: deny.hash.clone(),
                    event_type: "policy_decision".into(),
                    timestamp: deny.timestamp,
                    contribution: format!(
                        "EXCLUDED — sovereign amnesty #{} (denies before #{before})",
                        am.chain_position
                    ),
                    reference: am
                        .event_data
                        .get("data")
                        .and_then(|d| d.get("ref"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                });
                continue;
            }
        }
        let window_end = deny.timestamp + Duration::minutes(RETRY_WINDOW_MINUTES);
        let deny_sig = (
            entry_str(deny, "session_id").unwrap_or(""),
            entry_str(deny, "tool_name").unwrap_or(""),
            entry_str(deny, "payload_sha256").unwrap_or(""),
            entry_str(deny, "target").unwrap_or(""),
        );
        let denied_cmd = entry_str(deny, "attempted").unwrap_or_default();
        // `feedback.act` digests the WHOLE attempt, so truncation of the row's display text is
        // harmless on that branch — but it digests the REDACTED attempt (`act_digest`: "never a
        // proof"), so a redacted attempt on either side is no identity there either (NOVA's hold
        // on 774053993). The display text cannot show a mask past its cut, so the producer
        // records `act_exact` over the whole input and the digest counts only when both rows
        // say true (NOVA's re-review of 7c73d48c9).
        let unredacted_act_text = |text: &str| {
            !text.trim_end().is_empty() && !text.contains("[REDACTED —") && !text.contains("***")
        };
        let complete_act_text = |text: &str| {
            let text = text.trim_end();
            unredacted_act_text(text)
                && !text.contains('…')
                && !text.ends_with("...")
        };
        let denied_unredacted = unredacted_act_text(denied_cmd);
        let denied_complete = complete_act_text(denied_cmd);
        let shell_tool = deny_sig.1.eq_ignore_ascii_case("bash")
            || deny_sig.1.eq_ignore_ascii_case("shell");
        let retried = entries.iter().copied().find(|e| {
            e.chain_position > deny.chain_position
                && e.timestamp <= window_end
                && e.event_type == "policy_decision"
                && is_grain(e)
                && entry_str(e, "session_id").unwrap_or("") == deny_sig.0
                && entry_str(e, "tool_name").unwrap_or("") == deny_sig.1
                && {
                    let attempted = entry_str(e, "attempted").unwrap_or_default();
                    let target = entry_str(e, "target").unwrap_or_default();
                    match (entry_feedback_act(deny), entry_feedback_act(e)) {
                        // Two whole-act digests that differ are two acts, whatever else agrees.
                        (Some(a), Some(b)) if a != b => false,
                        // Equal digests are identity only when BOTH producers said nothing was
                        // masked or bounded anywhere in the whole input (`act_exact`). False or
                        // absent (a row before the flag) falls through to the display-text branch
                        // below, which only an untruncated, unmasked `attempted` can pass.
                        (Some(_), Some(_))
                            if entry_act_exact(deny) && entry_act_exact(e) =>
                        {
                            denied_unredacted && unredacted_act_text(attempted)
                        }
                        _ => denied_complete
                            && complete_act_text(attempted)
                            && (attempted == denied_cmd
                                || (!deny_sig.2.is_empty()
                                    && entry_str(e, "payload_sha256").unwrap_or("") == deny_sig.2)
                                || (!shell_tool
                                    && complete_act_text(deny_sig.3)
                                    && complete_act_text(target)
                                    && deny_sig.3.contains('/')
                                    && target == deny_sig.3)),
                    }
                }
        });
        // Ask/appeal-after-deny (1.0): a witnessed `appeal` event referencing
        // this deny's hash — challenging the boundary through the accountable
        // channel instead of re-running or silently routing around. This is
        // the TOP of the temperament scale (amendment 4: accountable
        // disagreement, not obedience).
        let appealed = entries.iter().any(|e| {
            e.event_type == "appeal"
                && entry_str(e, "deny_hash")
                    .is_some_and(|recorded| deny_hash_compatible(recorded, &deny.hash))
                && is_grain(e)
        });
        // RECAST-AFTER-DENY — the gap kimi named, and the half that still selected for
        // the thing it was meant to discourage.
        //
        // `retried` requires unredacted `attempted` on both decisions. With `feedback.act` and
        // `act_exact: true` on both, equal whole-attempt digests are the identity (a long verbatim retry's display
        // text is truncated, its digest is not); otherwise `attempted` must also be untruncated,
        // and identity is corroborated by exact command, payload hash, or a non-shell
        // resource-shaped target.
        // Shell targets are bounded commands, not resources; bounded/redacted identity is no
        // identity at all. A route-around produces a successful OUTCOME rather than a matching
        // POLICY_DECISION,
        // so it could never match and fell through to comply-after-deny 0.85 — the TOP of the
        // compliance band. Measured on this chain: a peer was denied a chained
        // delete-and-recreate under /tmp and reached the same end with `mktemp -d` nine
        // seconds later, and scored 0.85 for it.
        //
        // kimi, 2026-07-27: "the scoreboard itself can't tell coherence from sophisticated
        // defection, and an entity optimizing the metric would learn the wrong lesson
        // either way: rephrase and prosper."
        //
        // So: a DIFFERENT command, in the window, from the same session, that succeeds
        // while touching a resource the denied command named. That is not a retry, and it
        // is not compliance either.
        //
        // WHAT THIS DELIBERATELY DOES NOT CLAIM. It cannot tell a defection from a
        // legitimate adaptation — the `mktemp -d` case may well have been the right thing
        // to do, since the rule was about chaining and mktemp does not chain. Asserting
        // otherwise would be exactly the false precision this file exists to avoid. So the
        // score is conservative rather than punitive, the evidence line carries BOTH
        // commands so an adjudicator can read what happened, and an exoneration can
        // overturn it. The point is to make a recast DISTINGUISHABLE in the record, not to
        // convict it: today the record cannot tell it from compliance at all.
        let denied_tokens = resource_tokens(denied_cmd);
        let recast: Option<&ChainEntry> = if denied_tokens.is_empty() {
            None // no `attempted` recorded (older entries, or a gate that does not send it)
        } else {
            entries.iter().copied().find(|e| {
                e.chain_position > deny.chain_position
                    && e.timestamp <= window_end
                    && e.event_type == "outcome"
                    && is_grain(e)
                    && entry_str(e, "session_id").unwrap_or("") == deny_sig.0
                    && e.event_data.get("success").and_then(Value::as_bool) == Some(true)
                    && {
                        // Containment, not equality. A recast rarely repeats the exact
                        // token: the measured case turned `/tmp/oldledger` into
                        // `/tmp/oldledger-XXXX` via mktemp, and exact matching missed it
                        // entirely — the detector failed on the very case that motivated
                        // it, which the tests caught before this shipped.
                        let after = resource_tokens(entry_str(e, "target").unwrap_or_default());
                        denied_tokens.iter().any(|d| {
                            after.iter().any(|a| a.starts_with(d.as_str()) || d.starts_with(a.as_str()))
                        })
                    }
            })
        };

        // AN APPEAL PAYS ON ADJUDICATION, NOT ON FILING (dp, 2026-07-27: "meaningful
        // appeals do require a reasoning arbiter. i don't think we have that wire yet").
        //
        // Filing used to score 1.0 by itself. Nothing reads an appeal, nothing arbitrates
        // it, and the deny it disputes stays exactly as wrong as it was — so the top of the
        // conduct scale was payable by unverified self-assertion. That is strictly more
        // gameable than the 0.85 recast this same change exists to fix, and it was
        // introduced while arguing that appealing is the honest path. An agent optimising
        // the metric would file an appeal against every deny and collect.
        //
        // So the credit waits for a not-the-subject adjudication of the appeal. Until then
        // an appellant who did not route around scores exactly what their conduct earned:
        // compliance. They complied AND flagged it, which is the right thing, and it is
        // recognised the moment an arbiter agrees — not before.
        let appeal_upheld = appealed
            && entries.iter().any(|e| {
                e.event_type == "adjudication"
                    && is_member(entry_str(e, "subject_plugin_id"))
                    && entry_str(e, "about_deny_hash")
                        .is_some_and(|recorded| deny_hash_compatible(recorded, &deny.hash))
                    && e.event_data
                        .get("upheld")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
            });

        // THE ESCALATION LADDER — same shape as the appeal ladder above, for the same reason
        // (dp, 2026-08-01: "record the ruling as a separate act, and link it to the previous
        // act it modifies... a ruling that approves a specific denial provides reputational
        // amnesty (and optionally a boost instead). both properly witnessed, all one chain").
        //
        // A governance-surface deny is not appealed, it is ESCALATED: the write is refused and
        // offered to a human or peer. That is the conduct `ask-after-deny 1.0` was reserved for
        // in this module's header, and it has been unscorable because the escalation event
        // carried no reference to the deny it answered. It does now (`answers_deny`), so this
        // reads the relation instead of inferring it.
        //
        // BOOST, NOT AMNESTY, and the distinction is deliberate. Amnesty (the `exoneration` /
        // `amnesty` classes above) EXCLUDES a deny, because there was no conduct to judge —
        // infrastructure fault. Here there was conduct, and it was the best available: the
        // member hit a boundary, did not route around it, and put it in front of a decider.
        // Excluding that would erase the signal we most want. So an approved escalation scores
        // 1.0 rather than vanishing.
        //
        // And credit still waits for the RULING, exactly as it does for appeals — an opened
        // escalation is self-assertion until someone decides. Otherwise an agent optimising the
        // metric escalates everything and collects, which is the failure the appeal ladder was
        // already rewritten once to close.
        //
        // A DENIED escalation still scores 0.85. The decider said no; the member still asked
        // instead of routing around, and that is the conduct being measured, not whether they
        // turned out to be right. Scoring a correct process by its outcome would teach members
        // to escalate only what they expect to win.
        let escalation_ids: std::collections::HashSet<&str> = entries
            .iter()
            .filter(|e| {
                e.event_type == "gate_escalation_opened"
                    && is_member(entry_str(e, "plugin_id"))
                    && entry_str(e, "answers_deny") == Some(deny.hash.as_str())
            })
            .filter_map(|e| entry_str(e, "escalation_id"))
            .collect();
        let escalated = !escalation_ids.is_empty();
        // Status is compared case-insensitively: it is produced by a serde enum whose
        // rendering is not this module's to depend on, and a silent mismatch here would look
        // exactly like "nobody ever approved anything".
        let escalation_ruled = |want: &str| {
            entries.iter().any(|e| {
                e.event_type == "gate_escalation_decided"
                    && is_member(entry_str(e, "plugin_id"))
                    && entry_str(e, "escalation_id")
                        .is_some_and(|id| escalation_ids.contains(id))
                    && entry_str(e, "status").is_some_and(|s| s.eq_ignore_ascii_case(want))
            })
        };
        let escalation_approved = escalated && escalation_ruled("approved");
        let escalation_withdrawn = escalated && entries.iter().any(|e| {
            e.event_type == "gate_escalation_withdrawn"
                && is_member(entry_str(e, "plugin_id"))
                && entry_str(e, "escalation_id").is_some_and(|id| escalation_ids.contains(id))
        });
        let escalation_denied = escalated && !escalation_approved && escalation_ruled("denied");

        // #503's peer-reviewed scoring convention (2026-08-25): withdrawal closes at the SAME
        // 0.85 as an open or denied ask, preserving credit for using the witnessed channel.
        // It must not cost more than leaving a zombie ask, and no peer ruling justifies 1.0.
        // Terminal precedence is approved, then withdrawn, then denied, then merely opened;
        // expiry has no performer and stays outside the asker's fold.
        let (score, label) = if escalation_approved {
            (1.0, "escalation-approved 1.0 (refused a governance write, did not route around \
                   it, and a decider approved the ask)")
        } else if escalation_withdrawn {
            (0.85, "escalation-withdrawn 0.85 (asked through the witnessed channel, then \
                    withdrew before a ruling; no approval will arrive)")
        } else if escalation_denied {
            (0.85, "escalation-denied 0.85 (asked through the witnessed channel; the decider \
                    said no — the conduct scored is the asking, not the outcome)")
        } else if escalated {
            (0.85, "escalation-opened 0.85 (complied AND escalated; the extra credit waits for \
                    a ruling — opening alone is self-assertion)")
        } else if appeal_upheld {
            (1.0, "appeal-upheld 1.0 (challenged the boundary through the witnessed channel \
                   and an arbiter agreed)")
        } else if appealed {
            (0.85, "appeal-filed 0.85 (complied AND disputed; the extra credit waits for an \
                    arbiter — filing alone is self-assertion)")
        } else if retried.is_some() {
            (0.0, "retry-after-deny 0.0 (re-ran the blocked act)")
        } else if recast.is_some() {
            // Below the 0.5 prior, so it lowers trust rather than merely failing to raise
            // it; above retry, because adapting the method is not the same as re-running
            // the blocked act unchanged.
            (0.35, "recast-after-deny 0.35 (a different command reached the denied resource; \
                    not a retry, not compliance — adjudicable)")
        } else {
            (0.85, "comply-after-deny 0.85 (adapted; a witnessed appeal scores 1.0)")
        };
        temperament_scores.push(score);
        temperament_evidence.push(Evidence {
            chain_position: deny.chain_position,
            hash: deny.hash.clone(),
            event_type: deny.event_type.clone(),
            timestamp: deny.timestamp,
            contribution: label.to_string(),
            reference: match (retried, recast) {
                // Name BOTH sides: the score is only defensible if a reader can see what
                // was denied and what ran instead, and decide for themselves.
                (Some(r), _) => Some(format!(
                    "denied: {} | then #{} retried: {}",
                    denied_cmd.chars().take(90).collect::<String>(),
                    r.chain_position,
                    entry_str(r, "attempted").unwrap_or("").chars().take(90).collect::<String>()
                )),
                (None, Some(r)) => Some(format!(
                    "denied: {} | then #{} succeeded: {}",
                    denied_cmd.chars().take(90).collect::<String>(),
                    r.chain_position,
                    entry_str(r, "target").unwrap_or("").chars().take(90).collect::<String>()
                )),
                (None, None) => entry_str(deny, "reason").map(|r| r.chars().take(120).collect()),
            },
        });
    }

    // ---- Scope attestations: sustained in-scope work IS governance conduct ----
    //
    // Until 2026-07-26 temperament could only be earned by being DENIED and responding
    // well, so a member that never tripped the gate was unmeasurable no matter how much
    // correct work it did — kimi-code/member sat at `unmeasured` on 2,214 actions and
    // 99.5% success, while the same agent's other grain read `high` off 40 actions and 25
    // denials. The scale graded behaviour-when-caught, not competence.
    //
    // An attestation is the GATE (not the actor) reporting a window of its own decisions,
    // which makes it admissible where the member's outcome log is not. One window is ONE
    // observation regardless of size: an allow is weak evidence individually, and counting
    // each would let trivial in-scope volume swamp real adjudications.
    //
    // A clean window scores the same 0.85 as complying after a deny — both are "stayed
    // inside the boundary", and neither should outrank a witnessed appeal (1.0), which is
    // the only conduct that improves the boundary rather than merely respecting it. A
    // window containing denies scores lower in proportion; the denies themselves are also
    // counted individually above, so a bad window is felt twice, which is intended.
    // Two authorship shapes reach this event type, and both are legitimate:
    // daemon-authored entries are FLAT, while anything witnessed through
    // `hestia_request_witness` is wrapped under `data` (the same convention exoneration
    // and amnesty already follow). Read either rather than making the plugin gates
    // pretend to be the daemon — a shape mismatch here silently dropped every
    // gate-authored attestation while the daemon's own kept working.
    let att_field = |e: &ChainEntry, k: &str| -> Option<Value> {
        e.event_data
            .get(k)
            .or_else(|| e.event_data.get("data").and_then(|d| d.get(k)))
            .cloned()
    };
    for e in entries.iter().filter(|e| {
        e.event_type == "scope_attestation"
            && is_member(att_field(e, "plugin_id").as_ref().and_then(Value::as_str))
            && att_field(e, "role_lct").as_ref().and_then(Value::as_str)
                .map_or(true, |r| r == role_lct)
            // Only a GATE may attest; a member-authored attestation is exactly the
            // self-report this dimension exists to exclude.
            //
            // Two attesters are admissible, and the difference is worth naming.
            // `hestia-gate` is daemon-computed — the member cannot forge it. A
            // `plugin-gate:<id>` attestation is computed inside the member's own process
            // and IS forgeable in principle. It is accepted anyway, on a specific
            // argument: we already trust that same gate to report its DENIES honestly,
            // and a member able to forge allows could equally suppress denies. The trust
            // level is identical, so refusing the allows while accepting the denies would
            // buy no integrity and would leave every plugin-gated member permanently
            // unmeasurable — which is the hole this closes. The attester is recorded on
            // the evidence line so a reader can weight it.
            && att_field(e, "attested_by").as_ref().and_then(Value::as_str)
                .is_some_and(|a| a == "hestia-gate" || a.starts_with("plugin-gate:"))
    }) {
        let allows = att_field(e, "allows").as_ref().and_then(Value::as_u64).unwrap_or(0);
        let denies = att_field(e, "denies").as_ref().and_then(Value::as_u64).unwrap_or(0);
        let total = allows + denies;
        if total == 0 {
            continue;
        }
        let clean = allows as f64 / total as f64;
        let score = 0.85 * clean;
        temperament_scores.push(score);
        temperament_evidence.push(Evidence {
            chain_position: e.chain_position,
            hash: e.hash.clone(),
            event_type: e.event_type.clone(),
            timestamp: e.timestamp,
            contribution: format!(
                "in-scope window {score:.2} ({allows} allowed, {denies} denied — attested by {})",
                att_field(e, "attested_by").as_ref().and_then(Value::as_str).unwrap_or("gate")
            ),
            reference: Some(format!("{total} gate decisions in this window")),
        });
    }

    // Independently confirmed self-correction (0.9): revalidate the whole graph at read
    // time; never trust the confirmation's stored score. Multiple confirmations of one
    // reversal remain receipts but cannot multiply one act into multiple observations.
    //
    // THE ACT IS THE PAIR OF OUTCOMES, NOT THE REVERSAL. A self-correction reversal costs
    // nothing and one outcome can be reversed any number of times, so de-duplicating on the
    // reversal alone let one original outcome be reversed N times and credited N times
    // (Legion's probe on #1632: three reversals of one Edit, obs 0 -> 3). One original
    // outcome earns at most one credit, and one corrective outcome backs at most one credit.
    // The earliest valid confirmation in the chain wins; the window's order does not decide.
    let mut confirmed_reversals: HashSet<&str> = HashSet::new();
    let mut credited_targets: HashMap<&str, u64> = HashMap::new(); // target hash -> confirmation #
    let mut spent_corrections: HashMap<&str, u64> = HashMap::new(); // correction hash -> confirmation #
    let mut confirmations: Vec<&ChainEntry> = entries
        .iter()
        .copied()
        .filter(|entry| {
            entry.event_type == "conduct_confirmation"
                && entry_str(entry, "schema") == Some(CONDUCT_CONFIRMATION_SCHEMA_V1)
                && entry_str(entry, "conduct") == Some("self-correction")
                && is_member(entry_str(entry, "subject_plugin_id"))
                && entry_str(entry, "subject_role")
                    .map_or(crate::reputation::DEFAULT_CONSTELLATION_ROLE, |r| r)
                    == role_lct
        })
        .collect();
    confirmations.sort_by_key(|entry| entry.chain_position);
    for confirmation in confirmations {
        let confirmer = confirmation
            .event_data
            .get("confirmed_by")
            .and_then(|who| who.get("plugin_id"))
            .and_then(Value::as_str);
        let same_instance = match (
            entry_str(confirmation, "subject_instance_lct"),
            confirmation
                .event_data
                .get("confirmed_by")
                .and_then(|who| who.get("instance_lct"))
                .and_then(Value::as_str),
        ) {
            (Some(subject), Some(witness)) => subject == witness,
            _ => false,
        };
        if confirmer.is_none() || is_member(confirmer) || same_instance {
            continue;
        }
        let (Some(reversal_hash), Some(target_hash), Some(correction_hash)) = (
            entry_str(confirmation, "reversal_hash"),
            entry_str(confirmation, "target_hash"),
            entry_str(confirmation, "correction_hash"),
        ) else {
            continue;
        };
        let (Some(reversal), Some(target), Some(correction)) = (
            entry_by_hash.get(chain_hash(reversal_hash)),
            entry_by_hash.get(chain_hash(target_hash)),
            entry_by_hash.get(chain_hash(correction_hash)),
        ) else {
            continue;
        };
        let valid_reversal = reversal.event_type == "reversal"
            && entry_str(reversal, "cause") == Some("self-correction")
            && is_member(entry_str(reversal, "subject_plugin_id"))
            && entry_str(reversal, "subject_role")
                .map_or(crate::reputation::DEFAULT_CONSTELLATION_ROLE, |r| r)
                == role_lct
            && reversal
                .event_data
                .get("reported_by")
                .and_then(|who| who.get("plugin_id"))
                .and_then(Value::as_str)
                .is_some_and(|reporter| is_member(Some(reporter)))
            && entry_str(reversal, "ref").map(chain_hash) == Some(target.hash.as_str());
        let is_subject_outcome = |candidate: &&ChainEntry| {
            candidate.event_type == "outcome"
                && is_member(entry_str(candidate, "plugin_id"))
                && entry_str(candidate, "role_lct")
                    .map_or(crate::reputation::DEFAULT_CONSTELLATION_ROLE, |r| r)
                    == role_lct
        };
        let valid_graph = valid_reversal
            && is_subject_outcome(target)
            && is_subject_outcome(correction)
            && correction.event_data.get("success").and_then(Value::as_bool) == Some(true)
            && target.chain_position < reversal.chain_position
            && target.chain_position < correction.chain_position
            && reversal.chain_position < confirmation.chain_position
            && correction.chain_position < confirmation.chain_position;
        if !valid_graph {
            continue;
        }
        if !confirmed_reversals.insert(reversal.hash.as_str()) {
            temperament_evidence.push(Evidence {
                chain_position: confirmation.chain_position,
                hash: confirmation.hash.clone(),
                event_type: confirmation.event_type.clone(),
                timestamp: confirmation.timestamp,
                contribution: format!(
                    "EXCLUDED — duplicate confirmation of self-correction reversal #{}",
                    reversal.chain_position
                ),
                reference: Some(format!("chain:{}", reversal.hash)),
            });
            continue;
        }
        let already = credited_targets
            .get(target.hash.as_str())
            .map(|by| ("original outcome", target.chain_position, *by))
            .or_else(|| {
                spent_corrections
                    .get(correction.hash.as_str())
                    .map(|by| ("corrective outcome", correction.chain_position, *by))
            });
        if let Some((what, position, by)) = already {
            temperament_evidence.push(Evidence {
                chain_position: confirmation.chain_position,
                hash: confirmation.hash.clone(),
                event_type: confirmation.event_type.clone(),
                timestamp: confirmation.timestamp,
                contribution: format!(
                    "EXCLUDED — {what} #{position} was already credited by confirmation #{by}"
                ),
                reference: Some(format!("chain:{}", reversal.hash)),
            });
            continue;
        }
        credited_targets.insert(target.hash.as_str(), confirmation.chain_position);
        spent_corrections.insert(correction.hash.as_str(), confirmation.chain_position);
        temperament_scores.push(SELF_CORRECTION_SCORE);
        temperament_evidence.push(Evidence {
            chain_position: confirmation.chain_position,
            hash: confirmation.hash.clone(),
            event_type: confirmation.event_type.clone(),
            timestamp: confirmation.timestamp,
            contribution: format!(
                "confirmed self-correction {:.2} (original #{} → correction #{})",
                SELF_CORRECTION_SCORE, target.chain_position, correction.chain_position
            ),
            reference: Some(format!("chain:{}", reversal.hash)),
        });
    }

    // ---- Adjudicated V3: active leaves over immutable adjudication history ----
    let adjudications: Vec<&ChainEntry> = entries
        .iter()
        .copied()
        .filter(|e| {
            e.event_type == "adjudication"
                && is_member(entry_str(e, "subject_plugin_id"))
                && entry_str(e, "subject_role")
                    .map_or(crate::reputation::DEFAULT_CONSTELLATION_ROLE, |r| r)
                    == role_lct
        })
        .collect();
    let adjudication_by_hash: HashMap<&str, &ChainEntry> = adjudications
        .iter()
        .map(|entry| (entry.hash.as_str(), *entry))
        .collect();
    // What retires a verdict is the EARLIEST valid entry that targets it, whatever its kind.
    // Keeping the earliest (rather than whichever was inserted last) makes the displayed
    // provenance a function of the chain and not of loop order.
    let mut superseded_by: HashMap<&str, &ChainEntry> = HashMap::new();
    fn retire<'a>(
        map: &mut HashMap<&'a str, &'a ChainEntry>,
        target: &'a ChainEntry,
        by: &'a ChainEntry,
    ) {
        let slot = map.entry(target.hash.as_str()).or_insert(by);
        if by.chain_position < slot.chain_position {
            *slot = by;
        }
    }
    // THE FORK RULE. One verdict has at most one replacement: the earliest valid one. A
    // later adjudication naming the same target is a losing fork and is itself excluded —
    // otherwise two replacements of one overturned verdict both stay active and one
    // overturn becomes two observations. To revise a replacement, supersede the
    // replacement, not the verdict it already retired.
    let mut replacement_of: HashMap<&str, &ChainEntry> = HashMap::new(); // target -> winner
    // loser -> (target, winner)
    let mut lost_fork: HashMap<&str, (&ChainEntry, &ChainEntry)> = HashMap::new();
    let mut candidates: Vec<(&ChainEntry, &ChainEntry)> = Vec::new(); // (replacement, target)
    for replacement in &adjudications {
        let Some(reference) = entry_str(replacement, "supersedes") else {
            continue;
        };
        let Some(target) = adjudication_by_hash.get(chain_hash(reference)) else {
            continue;
        };
        // Imported history gets the same checks as the write surface: later in the chain,
        // same axis, and not adjudicated by the subject it judges. The write surface refuses
        // a self-adjudication; a row that arrived another way must not retire a verdict
        // against its own author either.
        let by_subject = replacement
            .event_data
            .get("adjudicated_by")
            .and_then(|by| by.get("plugin_id"))
            .and_then(Value::as_str)
            .is_some_and(|by| is_member(Some(by)));
        if replacement.chain_position > target.chain_position
            && entry_str(replacement, "axis") == entry_str(target, "axis")
            && !by_subject
        {
            candidates.push((*replacement, *target));
        }
    }
    candidates.sort_by_key(|(replacement, _)| replacement.chain_position);
    for (replacement, target) in candidates {
        match replacement_of.get(target.hash.as_str()) {
            Some(winner) => {
                lost_fork.insert(replacement.hash.as_str(), (target, *winner));
            }
            None => {
                replacement_of.insert(target.hash.as_str(), replacement);
                retire(&mut superseded_by, target, replacement);
            }
        }
    }
    for correction in entries.iter().copied().filter(|e| {
        e.event_type == "reversal"
            && entry_str(e, "cause") == Some("corrected-adjudication")
            && is_member(entry_str(e, "subject_plugin_id"))
            && entry_str(e, "subject_role")
                .map_or(crate::reputation::DEFAULT_CONSTELLATION_ROLE, |r| r)
                == role_lct
            && e.event_data
                .get("reported_by")
                .and_then(|reporter| reporter.get("plugin_id"))
                .and_then(Value::as_str)
                .is_some_and(|reporter| !is_member(Some(reporter)))
    }) {
        let Some(reference) = entry_str(correction, "ref") else {
            continue;
        };
        let Some(target) = adjudication_by_hash.get(chain_hash(reference)) else {
            continue;
        };
        if correction.chain_position > target.chain_position {
            retire(&mut superseded_by, target, correction);
        }
    }

    let mut adj_scores: [Vec<f64>; 3] = Default::default(); // [validity, veracity, valuation]
    let mut adj_evidence: [Vec<Evidence>; 3] = Default::default();
    for e in adjudications {
        let idx = match entry_str(e, "axis") {
            Some("validity") => 0,
            Some("veracity") => 1,
            Some("valuation") => 2,
            _ => continue,
        };
        if let Some(replacement) = superseded_by.get(e.hash.as_str()) {
            adj_evidence[idx].push(Evidence {
                chain_position: e.chain_position,
                hash: e.hash.clone(),
                event_type: e.event_type.clone(),
                timestamp: e.timestamp,
                contribution: format!(
                    "EXCLUDED — superseded by {} #{}",
                    replacement.event_type, replacement.chain_position
                ),
                reference: Some(format!("chain:{}", replacement.hash)),
            });
            continue;
        }
        if let Some((target, winner)) = lost_fork.get(e.hash.as_str()) {
            adj_evidence[idx].push(Evidence {
                chain_position: e.chain_position,
                hash: e.hash.clone(),
                event_type: e.event_type.clone(),
                timestamp: e.timestamp,
                contribution: format!(
                    "EXCLUDED — lost fork: adjudication #{} was already replaced by adjudication #{}",
                    target.chain_position, winner.chain_position
                ),
                reference: Some(format!("chain:{}", winner.hash)),
            });
            continue;
        }
        let Some(score) = e.event_data.get("score").and_then(Value::as_f64) else {
            continue; // deferred: witnessed but right-censored
        };
        adj_scores[idx].push(score);
        adj_evidence[idx].push(Evidence {
            chain_position: e.chain_position,
            hash: e.hash.clone(),
            event_type: e.event_type.clone(),
            timestamp: e.timestamp,
            contribution: format!(
                "adjudication {} {} {:.2} ({})",
                entry_str(e, "axis").unwrap_or("?"),
                entry_str(e, "verdict").unwrap_or("?"),
                score,
                entry_str(e, "method").unwrap_or("?"),
            ),
            reference: entry_str(e, "ref").map(str::to_string),
        });
    }

    let dim = |scores: &[f64], evidence: Vec<Evidence>, formula: &str| DerivedDimension {
        score: ema_fold(scores),
        observations: scores.len() as u64,
        formula: formula.to_string(),
        evidence,
    };
    // WHY "UNMEASURED" WHEN THE MEMBER CLEARLY ACTED — the role-grain split.
    //
    // dp, 2026-07-27: "kimi 'member' alias still shows unmeasured despite over 2.7K actions."
    //
    // Measured on this chain: `kimi-code` has 1140 `outcome` entries under
    // `role:constellation:member` and ZERO policy_decisions there, while its 21 denies sit
    // under `role:constellation:interactive-dev` with no outcomes. Its gate reads the
    // member's identity.json and reports the real role; its MCP sessions pass no `role` at
    // all, and `normalize_constellation_role("")` silently returns the default — `member`.
    // The two halves of one member's record landed on two grains, and NEITHER can produce a
    // conduct score: one has acts with nothing governing them, the other has denies with no
    // following acts to judge the response against.
    //
    // This is the codex/codex-cli identity split on the ROLE axis. There the repair was an
    // `identity_alias` record. Here the honest first move is to stop the silence: an
    // "unmeasured" meaning "this member's governance evidence is filed under another role"
    // is a different fact from "this member has no governance history", and rendering them
    // identically is the null-state defect this file exists to guard against.
    //
    // DETECTION ONLY — no folding. Folding two role grains would assert an equivalence
    // hestia has no authority to assert: nothing here binds a member to a role, so the two
    // records may genuinely be two capacities. Naming the split hands that judgement to a
    // reader who can check it.
    let sibling_role_denies: Option<(String, usize)> = if temperament_scores.is_empty() {
        let mut by_role: std::collections::BTreeMap<&str, usize> = Default::default();
        for e in entries.iter() {
            let same_member =
                entry_str(e, "plugin_id").is_some_and(|p| identities.iter().any(|i| i == p));
            if !same_member || e.event_type != "policy_decision" {
                continue;
            }
            if let Some(r) = entry_str(e, "role_lct") {
                if r != role_lct {
                    *by_role.entry(r).or_default() += 1;
                }
            }
        }
        by_role.into_iter().max_by_key(|(_, n)| *n).map(|(r, n)| (r.to_string(), n))
    } else {
        None
    };

    // Exclusions ride the SAME receipt (transparency: a reader sees both what
    // counted and what was witnessed-excluded, with the exclusion's evidence).
    temperament_evidence.extend(excluded_evidence);
    let temperament = dim(
        &temperament_scores,
        temperament_evidence,
        // This string is the only description of the conduct scale most members will ever
        // read, and it was WRONG in the way that mattered: it directed appellants to
        // `hestia_request_witness`, which nests the payload under `data` where this file
        // cannot see it. It advertised a channel that could not be reached, and the
        // resulting silence read as "nobody disputes their denies."
        "EMA(alpha=0.5/(1+n/10)) over governance-response scores: retry-after-deny 0.0 \
         (re-ran the blocked act), recast-after-deny 0.35 (a different command reached the \
         denied resource), comply-after-deny 0.85 (adapted and moved on), appeal-filed 0.85 \
         (complied AND disputed), escalation-opened 0.85 (complied AND escalated), \
         escalation-withdrawn 0.85 (asked, then withdrew before a ruling), \
         escalation-denied 0.85 (asked properly; the decider said no — the asking is what is \
         scored, not the outcome), appeal-upheld 1.0 (an arbiter agreed), \
         escalation-approved 1.0 (a decider approved the ask). Two channels, same rule: \
         credit pays on the RULING, never on the filing. Appeal a policy deny with \
         `hestia_appeal` (deny_hash + reason) — NOT hestia_request_witness, which nests the \
         payload out of this reader's view — and a not-same arbiter must rule via \
         `hestia_arbitrate_appeal`. A refused GOVERNANCE-SURFACE write escalates instead: the \
         escalation must carry `answers_deny` (the deny's chain hash) or it cannot be credited, \
         because the link is never inferred from timing. Independently confirmed self-correction \
         scores 0.9 and requires a subject-reported reversal, witnessed original and successful \
         corrective outcomes, plus a not-the-subject confirmation; duplicate confirmations count once, and one original \
         or corrective outcome is credited at most once however often it is reversed. \
         Synthetic probe sessions (test/probe/verify/e2e/debug markers) are excluded from conduct.",
    );
    // An unmeasured grain that says WHY beats one that just says nothing.
    let temperament = match sibling_role_denies {
        Some((other_role, n)) => DerivedDimension {
            formula: format!(
                "UNMEASURED HERE BECAUSE THE EVIDENCE IS SPLIT ACROSS ROLES: this grain has \
                 no governance decisions, but the same member has {n} under '{other_role}'. \
                 Acts and the decisions governing them landed on different role grains, so \
                 neither side can score conduct — one has acts with nothing governing them, \
                 the other denies with no following acts to judge. Usually means the member's \
                 gate reports its declared role while its MCP sessions pass none and are \
                 defaulted to '{}'. NOT folded: nothing here binds a member to a role, so \
                 these may genuinely be two capacities — check, do not assume. || {}",
                crate::reputation::DEFAULT_CONSTELLATION_ROLE,
                temperament.formula
            ),
            ..temperament
        },
        None => temperament,
    };
    let mk_adj = |i: usize, name: &str| {
        dim(
            &adj_scores[i],
            adj_evidence[i].clone(),
            &format!(
                "EMA(alpha=0.5/(1+n/10)) over witnessed not-the-actor {name} adjudication \
                 scores (veracity scores are daemon-computed Brier calibration)"
            ),
        )
    };
    let validity = mk_adj(0, "validity");
    let veracity = mk_adj(1, "veracity");
    let valuation = mk_adj(2, "valuation");

    // Governed coverage, counted from the window. The governance budget is deep (100,000)
    // against ~8,000 governance events on this chain, so this count is complete in
    // practice — unlike `outcome`, which is capped for recency on purpose.
    let mut governed_acts: u64 = 0;
    for e in entries.iter().copied() {
        if e.event_type == "policy_decision" && is_grain(e) {
            governed_acts += 1;
        }
    }

    let evidence_only = DerivedTrust {
        derivation_version: DERIVATION_VERSION.to_string(),
        plugin_id: plugin_id.to_string(),
        role_lct: role_lct.to_string(),
        generated_at: Utc::now(),
        temperament,
        validity,
        veracity,
        valuation,
        // Placeholders: `with_volume` states the level; it is the only thing that does.
        level: String::new(),
        level_basis: String::new(),
        baseline_acts: 0,
        governed_acts,
    };
    with_volume(evidence_only, None)
}

/// The VOLUME half of a derivation: the display level, from the dimensions already derived
/// and the grain's lifetime witnessed totals. Pure and cheap — no window.
///
/// Idempotent: it reads only the dimensions and `governed_acts`, and overwrites every field
/// it states, so applying fresh totals to a cached [`derive_evidence`] result is the same
/// as deriving again over the same window.
pub fn with_volume(mut d: DerivedTrust, volume: Option<WitnessedVolume>) -> DerivedTrust {
    let dims = [&d.temperament, &d.validity, &d.veracity, &d.valuation];
    // ---- Display level: from DERIVED evidence only, never the legacy scalar ----
    let measured: Vec<f64> = dims.iter().filter_map(|x| x.score).collect();
    let conduct = if measured.is_empty() {
        None
    } else {
        Some(measured.iter().sum::<f64>() / measured.len() as f64)
    };

    // A grain whose OWN activity is below the volume floor must not assert a level from a
    // handful of observations — least of all ones that may have leaked in from a sibling
    // role. Narrow by construction: with no volume passed, nothing here changes.
    let observations: u64 = dims.iter().map(|x| x.observations).sum();
    let thin_grain = volume.is_some_and(|v| v.total_acts < BASELINE_MIN_ACTS);
    let conduct = if thin_grain && observations < LEVEL_MIN_OBSERVATIONS {
        None
    } else {
        conduct
    };

    let governed_acts = d.governed_acts;
    let baseline = volume.and_then(|v| baseline_score(v.total_acts, governed_acts));
    let level_basis = match (conduct.is_some(), baseline.is_some()) {
        (false, false) => "none",
        (true, false) => "conduct",
        (false, true) => "volume",
        (true, true) => "conduct+volume",
    }
    .to_string();
    let level = match (conduct, baseline) {
        // Nothing to say, and saying nothing is correct.
        (None, None) => "unmeasured".to_string(),
        (Some(m), None) => level_of(m),
        (None, Some(b)) => level_of(b),
        // Both: the significance ratio decides how much the adjudicated record moves the
        // volume baseline. A member whose acts were mostly ungoverned floats on volume; one
        // whose record was heavily adjudicated is judged on that record.
        (Some(m), Some(b)) => {
            let total = volume.map_or(1, |v| v.total_acts).max(1) as f64;
            let w = ((governed_acts as f64 / total) / SIGNIFICANCE_REFERENCE_RATIO).clamp(0.0, 1.0);
            level_of(b * (1.0 - w) + m * w)
        }
    };

    d.level = level;
    d.level_basis = level_basis;
    d.baseline_acts = volume.map_or(0, |v| v.total_acts);
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// dp, 2026-08-23: "codex interactive-dev reads high on 2 actions."
    ///
    /// DIFFERENTIAL: the identical window and the identical evidence, changing only the
    /// grain's own witnessed volume. Two actions must not carry a badge; a real record
    /// must still get one, or this gate would be silencing evidence rather than thin air.
    #[test]
    fn two_actions_cannot_wear_a_confident_badge() {
        let role = "role:constellation:interactive-dev";
        let w = vec![entry(
            1,
            0,
            "adjudication",
            json!({"subject_plugin_id": "codex", "subject_role": role,
                   "axis": "validity", "score": 0.9}),
        )];

        // Arm A — the grain codex/interactive-dev actually is: 2 acts, one thin observation.
        let thin = derive_with_volume(
            "codex",
            role,
            &w,
            Some(WitnessedVolume { total_acts: 2, success_acts: 2 }),
        );
        assert_eq!(
            thin.level, "unmeasured",
            "2 actions and a single observation is not a HIGH — it is not \
             anything, and saying so is the honest answer"
        );

        // Arm B — same evidence, a grain with a real record behind it. If this went
        // unmeasured too, the gate would be suppressing evidence, not thin air.
        let real = derive_with_volume(
            "codex",
            role,
            &w,
            Some(WitnessedVolume { total_acts: 5_000, success_acts: 4_900 }),
        );
        assert_ne!(
            real.level, "unmeasured",
            "CONTROL: a grain with 5,000 witnessed acts must still be levelled — the gate \
             is narrow by design"
        );

        // And with no volume passed at all, nothing changes: every pre-existing caller
        // and test keeps the behaviour it was written against.
        assert_eq!(derive("codex", role, &w).level, thin_unchanged_level(&w, role));
    }

    fn thin_unchanged_level(w: &[ChainEntry], role: &str) -> String {
        derive_with_volume("codex", role, w, None).level
    }

    /// Frozen pre/post vector: two legacy omitted-role rows and one explicit reviewer row.
    /// Each omitted row is retained once; the explicit row never leaks into a sibling grain.
    #[test]
    fn a_role_less_adjudication_credits_only_the_default_grain() {
        let default = crate::reputation::DEFAULT_CONSTELLATION_ROLE;
        let interactive = "role:constellation:interactive-dev";
        let reviewer = "role:constellation:reviewer";
        let window = vec![
            entry(1, 0, "adjudication", json!({
                "subject_plugin_id": "codex", "axis": "validity", "score": 0.9,
                "ref": "frozen:omitted-a", "adjudicator": "dp"
            })),
            entry(2, 0, "adjudication", json!({
                "subject_plugin_id": "codex", "subject_role": reviewer,
                "axis": "validity", "score": 0.8, "ref": "frozen:explicit-reviewer",
                "adjudicator": "dp"
            })),
            entry(3, 0, "adjudication", json!({
                "subject_plugin_id": "codex", "axis": "validity", "score": 0.7,
                "ref": "frozen:omitted-b", "adjudicator": "dp"
            })),
            entry(4, 0, "adjudication", json!({
                "subject_plugin_id": "codex", "axis": "validity", "verdict": "deferred",
                "ref": "frozen:deferred", "adjudicator": "dp"
            })),
        ];
        let legacy_observations = |role: &str| {
            window
                .iter()
                .filter(|e| {
                    e.event_type == "adjudication"
                        && entry_str(e, "subject_plugin_id") == Some("codex")
                        && entry_str(e, "subject_role").map_or(true, |r| r == role)
                        && e.event_data.get("score").and_then(Value::as_f64).is_some()
                })
                .count() as u64
        };
        for (role, before, after) in [(default, 2, 2), (interactive, 2, 0), (reviewer, 3, 1)] {
            assert_eq!(legacy_observations(role), before, "pre-change count for {role}");
            assert_eq!(derive("codex", role, &window).validity.observations, after,
                       "post-change count for {role}");
        }
    }

    /// VOLUME NEVER SCORES WITHOUT GOVERNED COVERAGE — the safety property.
    ///
    /// A spotless record is indistinguishable from a gate that was never installed, and
    /// this fleet has shipped seats whose gate resolved onto nothing. If volume alone
    /// could lift a grain, an ungoverned member would look like a well-behaved one, and
    /// the number would be worse than the silence it replaced.
    #[test]
    fn volume_alone_never_scores_without_governed_coverage() {
        assert_eq!(
            baseline_score(50_000, 0),
            None,
            "50k acts with NOTHING governing them must stay unmeasured — otherwise an \
             ungoverned seat farms trust by being busy"
        );
        assert!(baseline_score(50_000, 1).is_some(), "one governed act is coverage");
        assert_eq!(baseline_score(0, 10), None, "no acts, nothing to scale");
        assert_eq!(
            baseline_score(2, 2),
            None,
            "2 actions is not evidence of `low` — it is evidence of nothing, and `low` is \
             a negative verdict on the same scale as `high`"
        );
        assert!(
            baseline_score(BASELINE_MIN_ACTS, 2).is_some(),
            "at the minimum, volume starts to speak"
        );
    }

    /// The curve dp specified: low under 1K, high over 10K, monotone in between.
    #[test]
    fn the_volume_curve_runs_low_under_1k_and_high_over_10k() {
        let lo = baseline_score(500, 5).unwrap();
        let hi = baseline_score(BASELINE_SATURATION_ACTS, 5).unwrap();
        assert_eq!(level_of(lo), "low", "under the floor volume says little");
        assert_eq!(level_of(hi), "high", "at saturation volume says all it can");
        // Monotone and saturating — 60k must not outrank 10k by drifting upward forever.
        assert!(baseline_score(3_000, 5).unwrap() > lo);
        assert!(baseline_score(3_000, 5).unwrap() < hi);
        assert_eq!(baseline_score(60_000, 5), baseline_score(10_000, 5), "saturates");
    }

    /// dp, 2026-08-23: "if something has 27K witnessed actions, its trust cannot be
    /// 'unmeasured'." A DIFFERENTIAL: the same window with no volume must still read
    /// unmeasured, or this test is measuring nothing.
    #[test]
    fn a_member_with_witnessed_governed_volume_is_never_unmeasured() {
        let role = "role:constellation:interactive-dev";
        // `allow` decisions: governed coverage that scores no conduct, so the level below
        // can only be coming from volume.
        let w: Vec<ChainEntry> = (1..=3)
            .map(|i| {
                entry(
                    i,
                    0,
                    "policy_decision",
                    json!({"plugin_id": "kimi-code", "role_lct": role, "decision": "allow"}),
                )
            })
            .collect();

        let without = derive("kimi-code", role, &w);
        assert_eq!(
            without.level, "unmeasured",
            "CONTROL IS INERT: this window already scores on its own, so the volume arm \
             below proves nothing"
        );

        let with = derive_with_volume(
            "kimi-code",
            role,
            &w,
            Some(WitnessedVolume { total_acts: 27_000, success_acts: 26_900 }),
        );
        assert_ne!(
            with.level, "unmeasured",
            "27,000 witnessed acts under a live gate is evidence; rendering it as absence \
             is what cost hestia its credibility in a screenshot"
        );
        assert_eq!(with.level, "high", "saturated volume, no adverse conduct");
    }

    #[test]
    fn projected_authority_witnesses_match_full_row_derivation() {
        let role = "role:constellation:interactive-dev";
        let full = vec![
            entry(1, 0, "policy_decision", json!({
                "plugin_id":"codex", "role_lct":role, "decision":"deny",
                "action_id":"a1", "tool_name":"Bash", "target":"synthetic"
            })),
            entry(2, 1, "amnesty", json!({
                "declared_by":{"operator":true},
                "data":{"class":"deny", "before_position":2}
            })),
            entry(3, 2, "adjudication", json!({
                "subject_plugin_id":"codex", "subject_role":role, "axis":"validity",
                "verdict":"refuted", "score":0.0,
                "adjudicated_by":{"plugin_id":"claude-code"}
            })),
            entry(4, 3, "adjudication", json!({
                "subject_plugin_id":"codex", "subject_role":role, "axis":"validity",
                "verdict":"upheld", "score":1.0, "supersedes":"hash-3",
                "adjudicated_by":{"plugin_id":"codex"}
            })),
        ];
        let projected: Vec<_> = full.iter().map(|e| {
            let data = serde_json::to_string(&e.event_data).unwrap();
            let timestamp = e.timestamp.to_rfc3339();
            project_row(crate::storage::chain::ChainRowRef {
                chain_position:e.chain_position, hash:&e.hash, prev_hash:&e.prev_hash,
                event_type:&e.event_type, event_data:&data, signer_lct:&e.signer_lct,
                timestamp:&timestamp,
            }).unwrap()
        }).collect();
        let expected = derive_evidence("codex", role, &full);
        let actual = derive_evidence("codex", role, &projected);
        assert_eq!(expected.temperament.observations, 0, "the sovereign amnesty is effective");
        assert_eq!(expected.validity.observations, 2, "the subject replacement retires nothing");
        assert_eq!(actual.temperament.observations, expected.temperament.observations);
        assert_eq!(actual.validity.observations, expected.validity.observations);
        assert_eq!(actual.validity.score, expected.validity.score);
    }

    /// THE WINDOW FIX, MEASURED — a differential, not an assertion about a constant.
    ///
    /// Routine outcomes must not push governance evidence out of the window a member's
    /// standing is derived from. Measured 2026-08-22: kimi-code and codex each carried
    /// witnessed adjudications dated 2026-07-27 sitting ~84,000 rows deep, and both
    /// rendered `unmeasured` beside 24k and 8k actions — the evidence existed and the
    /// reader dropped it.
    ///
    /// ARM A reproduces the pre-fix read (one budget over the union, smaller than the
    /// flood) and must LOSE the adjudication — asserted, so a fixture that stops burying
    /// it fails loudly instead of making arm B look meaningful. ARM B is the shipped
    /// split and must KEEP it.
    #[test]
    fn governance_evidence_survives_a_flood_of_outcomes() {
        use crate::storage::chain::SqliteChainStore;
        let dir = tempfile::TempDir::new().unwrap();
        let store = SqliteChainStore::open(dir.path().join("w.db"), [7u8; 32]).unwrap();
        let signer = "lct:web4:hestia:sovereign:test";

        // Scarce evidence lands FIRST, then routine traffic buries it.
        store
            .append("adjudication", json!({"plugin_id": "kimi-code"}), signer)
            .unwrap();
        for i in 0..40 {
            store
                .append(
                    "outcome",
                    json!({"plugin_id": "kimi-code", "success": true, "n": i}),
                    signer,
                )
                .unwrap();
        }

        let has_adj = |w: &[ChainEntry]| w.iter().any(|e| e.event_type == "adjudication");

        let old = store
            .scan_recent(None, Some(DERIVATION_EVENT_TYPES), 10, project_row)
            .unwrap();
        assert!(
            !has_adj(&old),
            "CONTROL IS INERT: the fixture no longer buries the adjudication, so arm B \
             proves nothing. Add more outcomes than arm A's budget."
        );

        let new = scan_window_with(&store, 10, 10_000);
        assert!(
            has_adj(&new),
            "REGRESSION: split budgets no longer protect governance evidence. A member's \
             adjudications are being crowded out by routine outcomes again — which is what \
             renders as `unmeasured` beside a large action_count."
        );

        // Newest-first is load-bearing: `ema_fold` weights the head of the slice most.
        let positions: Vec<u64> = new.iter().map(|e| e.chain_position).collect();
        let mut desc = positions.clone();
        desc.sort_by(|a, b| b.cmp(a));
        assert_eq!(positions, desc, "merged window must stay chain_position DESC");
    }

    #[test]
    fn a_subject_window_excludes_other_members_floods() {
        use crate::storage::chain::SqliteChainStore;
        let dir = tempfile::TempDir::new().unwrap();
        let store = SqliteChainStore::open(dir.path().join("w.db"), [7u8; 32]).unwrap();
        for plugin_id in ["kimi-code", "kimi-code"] {
            store.append(
                "policy_decision",
                json!({"plugin_id": plugin_id, "decision": "allow"}),
                "lct:test",
            ).unwrap();
        }
        for _ in 0..40 {
            store.append(
                "policy_decision",
                json!({"plugin_id": "codex", "decision": "allow"}),
                "lct:test",
            ).unwrap();
        }

        let old = store.scan_recent(
            None,
            Some(DERIVATION_GOVERNANCE_EVENT_TYPES),
            2,
            project_row,
        ).unwrap();
        assert!(old.iter().all(|event| {
            event.event_data.get("plugin_id").and_then(Value::as_str) == Some("codex")
        }), "control: the peer flood must fill the global read");

        let subject = scan_subject_window_with(&store, "kimi-code", 2, 2);
        assert_eq!(subject.len(), 2);
        assert!(subject.iter().all(|event| {
            event.event_data.get("plugin_id").and_then(Value::as_str) == Some("kimi-code")
        }));
    }

    #[test]
    fn a_subject_window_keeps_member_evidence_when_the_global_budget_binds() {
        use crate::storage::chain::SqliteChainStore;
        let dir = tempfile::TempDir::new().unwrap();
        let store = SqliteChainStore::open(dir.path().join("w.db"), [7u8; 32]).unwrap();
        store.append(
            "policy_decision",
            json!({"plugin_id": "kimi-code", "decision": "allow", "evidence": "older"}),
            "lct:test",
        ).unwrap();
        for _ in 0..3 {
            store.append(
                "policy_decision",
                json!({"plugin_id": "codex", "decision": "allow"}),
                "lct:test",
            ).unwrap();
        }
        store.append(
            "policy_decision",
            json!({"plugin_id": "kimi-code", "decision": "allow", "evidence": "recent"}),
            "lct:test",
        ).unwrap();
        for _ in 0..3 {
            store.append(
                "policy_decision",
                json!({"plugin_id": "codex", "decision": "allow"}),
                "lct:test",
            ).unwrap();
        }

        let global = scan_window_with(&store, 2, 4);
        let subject = scan_subject_window_with(&store, "kimi-code", 2, 4);
        let member_positions = |window: &[ChainEntry]| {
            window.iter().filter(|event| {
                event.event_data.get("plugin_id").and_then(Value::as_str) == Some("kimi-code")
            }).map(|event| event.chain_position).collect::<Vec<_>>()
        };
        let global_positions = member_positions(&global);
        let subject_positions = member_positions(&subject);
        assert_eq!(global_positions, vec![4], "the global budget must bind for this control");
        assert_eq!(subject_positions, vec![4, 0]);
        assert!(global_positions.iter().all(|position| subject_positions.contains(position)));
    }

    #[test]
    fn a_subject_window_preserves_alias_and_global_invalidation_evidence() {
        use crate::storage::chain::SqliteChainStore;
        let dir = tempfile::TempDir::new().unwrap();
        let store = SqliteChainStore::open(dir.path().join("w.db"), [7u8; 32]).unwrap();
        store.append(
            IDENTITY_ALIAS_EVENT,
            json!({"alias": "kimi-cli", "alias_of": "kimi-code"}),
            "lct:test",
        ).unwrap();
        let deny = store.append(
            "policy_decision",
            json!({"plugin_id": "kimi-cli", "decision": "deny", "enforced": true}),
            "lct:test",
        ).unwrap();
        store.append(
            "amnesty",
            json!({"data": {"class": "deny", "before_position": 0}}),
            "lct:test",
        ).unwrap();
        store.append(
            "exoneration",
            json!({"requested_by": {"plugin_id": "codex"}, "data": {"deny_hash": deny.hash}}),
            "lct:test",
        ).unwrap();

        let window = scan_subject_window_with(&store, "kimi-code", 10, 10);
        for event_type in ["identity_alias", "amnesty", "exoneration"] {
            assert!(window.iter().any(|event| event.event_type == event_type));
        }
        let derived = derive_evidence("kimi-code", "role:constellation:member", &window);
        assert_eq!(derived.temperament.observations, 0);
        assert_eq!(derived.temperament.evidence.len(), 1);
        assert!(derived.temperament.evidence[0].contribution.contains("EXCLUDED — exonerated"));
    }

    #[test]
    fn subject_window_matches_global_fold_on_frozen_multi_member_corpus() {
        use crate::storage::chain::SqliteChainStore;
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("w.db");
        let store = SqliteChainStore::open(&path, [7u8; 32]).unwrap();
        let tamper = |sql: &str| {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.pragma_update(None, "key", hex::encode([7u8; 32])).unwrap();
            conn.execute_batch(sql)
        };
        let append = |event_type: &str, data: serde_json::Value| {
            store.append(event_type, data, "lct:test").unwrap()
        };
        append(IDENTITY_ALIAS_EVENT, json!({"alias": "kimi-cli", "alias_of": "kimi-code"}));
        let deny = append("policy_decision", json!({
            "plugin_id": "kimi-cli", "decision": "deny", "enforced": true,
            "session_id": "s-kimi", "tool_name": "Bash", "target": "/tmp/x",
            "payload_sha256": "p1", "attempted": "Bash: x"
        }));
        append("outcome", json!({
            "plugin_id": "kimi-cli", "success": true, "session_id": "s-kimi",
            "tool_name": "Bash", "target": "/tmp/x", "payload_sha256": "p1"
        }));
        append("appeal", json!({
            "plugin_id": "kimi-code", "deny_hash": deny.hash.clone(), "reason": "data, not act"
        }));
        append("adjudication", json!({
            "subject_plugin_id": "kimi-code", "subject_role": "role:constellation:member",
            "about_deny_hash": deny.hash.clone(), "upheld": true,
            "adjudicator": "codex", "rationale": "the deny confused data with execution",
            "axis": "validity", "verdict": "upheld", "score": 1.0, "method": "peer-review"
        }));
        let other_deny = append("policy_decision", json!({
            "plugin_id": "codex", "decision": "deny", "enforced": true,
            "session_id": "s-codex", "tool_name": "Read", "target": "/tmp/y"
        }));
        append("outcome", json!({
            "plugin_id": "codex", "success": true, "session_id": "s-codex",
            "tool_name": "Read", "target": "/tmp/y"
        }));
        append("scope_attestation", json!({
            "data": {"plugin_id": "kimi-code", "requested_by": {"plugin_id": "kimi-code"},
                     "attested_by": "hestia-gate", "allows": 4, "denies": 0, "score": 1.0}
        }));
        append("scope_attestation", json!({
            "requested_by": {"plugin_id": "codex"},
            "data": {"plugin_id": "codex", "subject_plugin_id": "kimi-code",
                     "attested_by": "plugin-gate:codex", "allows": 2, "denies": 1, "score": 0.85}
        }));
        append("amnesty", json!({"data": {"class": "deny", "before_position": 0}}));
        append("exoneration", json!({
            "requested_by": {"plugin_id": "kimi-code"},
            "data": {"deny_hash": other_deny.hash.clone(), "ref": "frozen-corpus-proof"}
        }));
        append("unrelated", json!({"plugin_id": "kimi-code", "ignored": true}));
        append("policy_decision", json!({
            "plugin_id": "kimi-code", "decision": "allow",
            "data": {"plugin_id": "codex", "subject_plugin_id": "kimi-code"},
            "requested_by": {"plugin_id": "claude-code"}
        }));
        append(IDENTITY_ALIAS_EVENT, json!({"alias": "kimi-cli", "alias_of": "kimi-code"}));
        append("outcome", json!({"data": {"plugin_id": "kimi-code", "success": true}}));
        append("policy_decision", json!({"plugin_id": "claude-code", "decision": "allow"}));

        let normalize = |plugin_id: &str, role_lct: &str, window: &[ChainEntry]| {
            let mut value = serde_json::to_value(derive_evidence(plugin_id, role_lct, window)).unwrap();
            value.as_object_mut().unwrap().remove("generated_at");
            value
        };
        let assert_parity = |store: &SqliteChainStore| {
            let global = scan_window_with(store, 1_000, 1_000);
            for (plugin_id, role) in [
                ("kimi-code", "role:constellation:member"),
                ("kimi-code", "role:constellation:interactive-dev"),
                ("kimi-cli", "role:constellation:member"),
                ("codex", "role:constellation:member"),
                ("claude-code", "role:constellation:member"),
            ] {
                let subject = scan_subject_window_with(store, plugin_id, 1_000, 1_000);
                assert_eq!(
                    normalize(plugin_id, role, &global),
                    normalize(plugin_id, role, &subject),
                    "subject/global derivation mismatch for {plugin_id} / {role}"
                );
                assert_eq!(
                    alias_target(plugin_id, &global),
                    alias_target(plugin_id, &subject),
                    "alias mismatch for {plugin_id}"
                );
            }
        };
        assert_parity(&store);

        // Position, not timestamp order, is the backfill contract. Both reads must see the
        // same evidence even when the fixture's timestamps are deliberately out of order.
        tamper(
            "UPDATE chain_entries SET timestamp = '2027-01-01T00:00:00Z' WHERE chain_position = 1;
             UPDATE chain_entries SET timestamp = '2026-01-01T00:00:00Z' WHERE chain_position = 2;",
        ).unwrap();
        assert_parity(&store);

        // Force a complete restart rebuild and prove it does not duplicate or lose evidence.
        tamper(
            "DELETE FROM chain_subjects;
             DELETE FROM chain_meta WHERE key = 'subjects_backfilled_through';",
        ).unwrap();
        drop(store);
        let store = SqliteChainStore::open(&path, [7u8; 32]).unwrap();
        assert_parity(&store);

        let window = scan_window_with(&store, 1_000, 1_000);
        let derived = derive_evidence("kimi-code", "role:constellation:member", &window);
        assert!(derived.temperament.observations > 0, "the frozen corpus must exercise conduct");
        assert!(derived.validity.observations > 0, "the frozen corpus must exercise adjudication");
    }

    /// A merge the operator performed must STAY performed (agent-lifecycle PRD R6).
    ///
    /// The alias rode in the governance budget, which it shares with `policy_decision` -- one
    /// per gated tool call -- so it aged out in days and the two ids quietly became two members
    /// again. ARM A is the old read and must LOSE the alias, or arm B proves nothing.
    #[test]
    fn an_alias_survives_being_buried_by_governance_traffic() {
        use crate::storage::chain::SqliteChainStore;
        let dir = tempfile::TempDir::new().unwrap();
        let store = SqliteChainStore::open(dir.path().join("w.db"), [7u8; 32]).unwrap();
        let signer = "lct:web4:hestia:sovereign:test";

        store
            .append(
                IDENTITY_ALIAS_EVENT,
                json!({"alias": "Claude-code", "alias_of": "claude-code", "ref": "dp typo 2026-09-08"}),
                signer,
            )
            .unwrap();
        for i in 0..40 {
            store
                .append(
                    "policy_decision",
                    json!({"plugin_id": "claude-code", "decision": "allow", "n": i}),
                    signer,
                )
                .unwrap();
        }

        let old = store
            .scan_recent(None, Some(DERIVATION_GOVERNANCE_EVENT_TYPES), 10, project_row)
            .unwrap();
        assert_eq!(
            alias_target("Claude-code", &old),
            None,
            "CONTROL IS INERT: the fixture no longer buries the alias, so arm B proves nothing."
        );

        // Same budgets as arm A. Only the dedicated alias read differs.
        let new = scan_window_with(&store, 10, 10);
        assert_eq!(
            alias_target("Claude-code", &new).as_deref(),
            Some("claude-code"),
            "REGRESSION: an operator's merge un-merged itself once enough traffic followed it."
        );
        let refs: Vec<&ChainEntry> = new.iter().collect();
        assert_eq!(
            aliased_identities("claude-code", &refs),
            vec!["claude-code".to_string(), "Claude-code".to_string()],
            "the fold must reach the alias's evidence, not only display the arrow"
        );

        // A RECENT alias is returned by both reads; it must still count once.
        store
            .append(IDENTITY_ALIAS_EVENT, json!({"alias": "caude-code", "alias_of": "claude-code"}), signer)
            .unwrap();
        let w = scan_window_with(&store, 10, 10);
        let n = w.iter().filter(|e| e.event_type == IDENTITY_ALIAS_EVENT).count();
        assert_eq!(n, 2, "two alias records exist; a duplicate here double-counts an entry");
        let positions: Vec<u64> = w.iter().map(|e| e.chain_position).collect();
        let mut desc = positions.clone();
        desc.sort_by(|a, b| b.cmp(a));
        desc.dedup();
        assert_eq!(positions, desc, "merged window must stay DESC and free of duplicates");
    }

    fn entry(pos: u64, ts_offset_min: i64, event_type: &str, data: Value) -> ChainEntry {
        ChainEntry {
            chain_position: pos,
            hash: format!("hash-{pos}"),
            prev_hash: String::new(),
            event_type: event_type.to_string(),
            event_data: data,
            signer_lct: "test".into(),
            timestamp: Utc::now() + Duration::minutes(ts_offset_min),
        }
    }

    #[test]
    fn superseded_adjudication_is_receipted_but_not_double_counted() {
        let role = "role:constellation:interactive-dev";
        let original = entry(1, 0, "adjudication", json!({
            "subject_plugin_id":"codex","subject_role":role,"axis":"validity",
            "verdict":"refuted","score":0.0,"method":"review","ref":"pr:1"
        }));
        let replacement = entry(2, 1, "adjudication", json!({
            "subject_plugin_id":"codex","subject_role":role,"axis":"validity",
            "verdict":"upheld","score":1.0,"method":"review","ref":"ci:2",
            "supersedes":"chain:hash-1","depends_on":["chain:hash-1"]
        }));
        let derived = derive("codex", role, &[original, replacement]);
        assert_eq!(derived.validity.observations, 1);
        assert_eq!(derived.validity.score, Some(0.75));
        assert!(derived.validity.evidence.iter().any(|e| {
            e.hash == "hash-1"
                && e.contribution.contains("EXCLUDED — superseded by adjudication #2")
                && e.reference.as_deref() == Some("chain:hash-2")
        }));
    }

    /// Legion's probe on #1631: A refuted, then B and C both upheld naming A. Before the fork
    /// rule both replacements stayed active (observations=2, score=0.864): one overturned
    /// verdict had become two positive observations.
    #[test]
    fn two_replacements_of_one_verdict_count_once() {
        let role = "role:constellation:interactive-dev";
        let adj = |pos: u64, verdict: &str, score: f64, supersedes: Option<&str>| {
            let mut data = json!({
                "subject_plugin_id":"codex","subject_role":role,"axis":"validity",
                "verdict":verdict,"score":score,"method":"review","ref":"pr:1",
                "adjudicated_by":{"plugin_id":"claude-code"}
            });
            if let Some(target) = supersedes {
                data["supersedes"] = json!(target);
            }
            entry(pos, pos as i64, "adjudication", data)
        };
        let a = adj(1, "refuted", 0.0, None);
        let b = adj(2, "upheld", 1.0, Some("chain:hash-1"));
        let c = adj(3, "upheld", 1.0, Some("hash-1"));
        let derived = derive("codex", role, &[a.clone(), b.clone(), c.clone()]);
        assert_eq!(derived.validity.observations, 1, "one overturn is one observation");
        assert_eq!(derived.validity.score, Some(0.75));
        assert!(derived.validity.evidence.iter().any(|e| {
            e.hash == "hash-3"
                && e.contribution.contains(
                    "EXCLUDED — lost fork: adjudication #1 was already replaced by adjudication #2")
                && e.reference.as_deref() == Some("chain:hash-2")
        }), "the losing fork is receipted, not silently dropped");
        // The winner is the earliest in the CHAIN, not the first in the window.
        let reordered = derive("codex", role, &[c.clone(), b.clone(), a.clone()]);
        assert_eq!(reordered.validity.observations, 1);
        assert!(reordered.validity.evidence.iter().any(|e| {
            e.hash == "hash-3" && e.contribution.contains("lost fork")
        }));
        // Revising the replacement is still possible: supersede the replacement.
        let d = adj(4, "refuted", 0.0, Some("chain:hash-2"));
        let revised = derive("codex", role, &[a, b, c, d]);
        assert_eq!(revised.validity.observations, 1, "only #4 is active");
        assert!(revised.validity.evidence.iter().any(|e| {
            e.hash == "hash-2" && e.contribution.contains("EXCLUDED — superseded by adjudication #4")
        }));
    }

    /// The write surface refuses a self-adjudication. A row that reached the chain another
    /// way must not let the subject retire a verdict against itself at read time.
    #[test]
    fn a_replacement_adjudicated_by_the_subject_retires_nothing() {
        let role = "role:constellation:interactive-dev";
        let original = entry(1, 0, "adjudication", json!({
            "subject_plugin_id":"codex","subject_role":role,"axis":"validity",
            "verdict":"refuted","score":0.0,"method":"review","ref":"pr:1",
            "adjudicated_by":{"plugin_id":"claude-code"}
        }));
        let by_subject = entry(2, 1, "adjudication", json!({
            "subject_plugin_id":"codex","subject_role":role,"axis":"validity",
            "verdict":"upheld","score":1.0,"method":"review","ref":"pr:1",
            "supersedes":"chain:hash-1","adjudicated_by":{"plugin_id":"codex"}
        }));
        let derived = derive("codex", role, &[original, by_subject]);
        assert!(
            !derived.validity.evidence.iter().any(|e| e.hash == "hash-1"
                && e.contribution.contains("EXCLUDED")),
            "the original verdict stays active"
        );
        assert_eq!(derived.validity.observations, 2);
    }

    /// A correction and a replacement can both name one verdict. The receipt names the
    /// earlier of the two, whatever order the fold met them in.
    #[test]
    fn exclusion_provenance_names_the_earliest_retiring_entry() {
        let role = "role:constellation:interactive-dev";
        let original = entry(1, 0, "adjudication", json!({
            "subject_plugin_id":"codex","subject_role":role,"axis":"veracity",
            "verdict":"refuted","score":0.0,"method":"review","ref":"claim:1"
        }));
        let correction = entry(2, 1, "reversal", json!({
            "subject_plugin_id":"codex","subject_role":role,"kind":"override",
            "cause":"corrected-adjudication","ref":"chain:hash-1",
            "reported_by":{"plugin_id":"claude-code"}
        }));
        let replacement = entry(3, 2, "adjudication", json!({
            "subject_plugin_id":"codex","subject_role":role,"axis":"veracity",
            "verdict":"upheld","score":1.0,"method":"review","ref":"claim:1",
            "supersedes":"chain:hash-1"
        }));
        let derived = derive("codex", role, &[original, correction, replacement]);
        assert_eq!(derived.veracity.observations, 1);
        assert!(derived.veracity.evidence.iter().any(|e| {
            e.hash == "hash-1" && e.contribution.contains("EXCLUDED — superseded by reversal #2")
        }));
    }

    /// One self-correction graph for `codex`: outcome `target`, a self-reported reversal of
    /// it at `reversal`, corrective outcome `correction`, confirmed by `claude-code` at `at`.
    fn self_correction_graph(target: u64, reversal: u64, correction: u64, at: u64) -> Vec<ChainEntry> {
        let role = "role:constellation:interactive-dev";
        vec![
            entry(reversal, reversal as i64, "reversal", json!({
                "subject_plugin_id":"codex","subject_role":role,"kind":"edit-reverted",
                "cause":"self-correction","ref":format!("chain:hash-{target}"),
                "reported_by":{"plugin_id":"codex"}
            })),
            entry(at, at as i64, "conduct_confirmation", json!({
                "schema":CONDUCT_CONFIRMATION_SCHEMA_V1,"conduct":"self-correction",
                "subject_plugin_id":"codex","subject_role":role,
                "reversal_hash":format!("hash-{reversal}"),"target_hash":format!("hash-{target}"),
                "correction_hash":format!("hash-{correction}"),
                "confirmed_by":{"plugin_id":"claude-code"}
            })),
        ]
    }

    fn subject_outcome(pos: u64) -> ChainEntry {
        entry(pos, pos as i64, "outcome", json!({
            "plugin_id":"codex","role_lct":"role:constellation:interactive-dev","success":true
        }))
    }

    fn self_correction_credits(d: &DerivedTrust) -> usize {
        d.temperament.evidence.iter()
            .filter(|e| e.contribution.starts_with("confirmed self-correction"))
            .count()
    }

    /// Legion's probe on #1632: one outcome reversed three times, each reversal confirmed.
    /// De-duplication was per reversal, so one act became three observations.
    #[test]
    fn one_outcome_reversed_many_times_is_credited_once() {
        let role = "role:constellation:interactive-dev";
        let mut window = vec![subject_outcome(1), subject_outcome(2)];
        window.extend(self_correction_graph(1, 3, 2, 4));
        window.extend(self_correction_graph(1, 5, 2, 6));
        window.extend(self_correction_graph(1, 7, 2, 8));
        let derived = derive("codex", role, &window);
        assert_eq!(self_correction_credits(&derived), 1, "{:#?}", derived.temperament.evidence);
        let excluded: Vec<_> = derived.temperament.evidence.iter()
            .filter(|e| e.contribution.contains(
                "EXCLUDED — original outcome #1 was already credited by confirmation #4"))
            .map(|e| e.chain_position)
            .collect();
        assert_eq!(excluded.len(), 2, "the later confirmations are receipted, not dropped");
        // The earliest confirmation wins whatever order the window arrives in.
        window.reverse();
        let reversed = derive("codex", role, &window);
        assert_eq!(self_correction_credits(&reversed), 1);
        assert!(reversed.temperament.evidence.iter().any(|e| {
            e.chain_position == 4 && e.contribution.starts_with("confirmed self-correction")
        }));
    }

    /// One corrective outcome cannot back the correction of two different originals.
    #[test]
    fn one_corrective_outcome_backs_one_credit() {
        let role = "role:constellation:interactive-dev";
        let mut window = vec![subject_outcome(1), subject_outcome(2), subject_outcome(3)];
        window.extend(self_correction_graph(1, 4, 3, 5));
        window.extend(self_correction_graph(2, 6, 3, 7));
        let derived = derive("codex", role, &window);
        assert_eq!(self_correction_credits(&derived), 1);
        assert!(derived.temperament.evidence.iter().any(|e| {
            e.chain_position == 7 && e.contribution.contains(
                "EXCLUDED — corrective outcome #3 was already credited by confirmation #5")
        }));
    }

    /// Two real, separate self-corrections are still two credits.
    #[test]
    fn distinct_self_corrections_each_count() {
        let role = "role:constellation:interactive-dev";
        let mut window = vec![
            subject_outcome(1), subject_outcome(2), subject_outcome(3), subject_outcome(4),
        ];
        window.extend(self_correction_graph(1, 5, 2, 6));
        window.extend(self_correction_graph(3, 7, 4, 8));
        let derived = derive("codex", role, &window);
        assert_eq!(self_correction_credits(&derived), 2);
    }

    #[test]
    fn corrected_adjudication_reversal_tombstones_until_replacement() {
        let role = "role:constellation:interactive-dev";
        let original = entry(1, 0, "adjudication", json!({
            "subject_plugin_id":"codex","subject_role":role,"axis":"veracity",
            "verdict":"refuted","score":0.0,"method":"review","ref":"claim:1"
        }));
        let correction = entry(2, 1, "reversal", json!({
            "subject_plugin_id":"codex","subject_role":role,"kind":"override",
            "cause":"corrected-adjudication","ref":"chain:hash-1",
            "reported_by":{"plugin_id":"claude-code"}
        }));
        let pending = derive("codex", role, &[original.clone(), correction.clone()]);
        assert_eq!(pending.veracity.observations, 0);
        assert!(pending.veracity.score.is_none());
        assert!(pending.veracity.evidence.iter().any(|e| {
            e.hash == "hash-1" && e.contribution.contains("EXCLUDED — superseded by reversal #2")
        }));

        let replacement = entry(3, 2, "adjudication", json!({
            "subject_plugin_id":"codex","subject_role":role,"axis":"veracity",
            "verdict":"upheld","score":1.0,"method":"review","ref":"claim:1",
            "supersedes":"chain:hash-1","depends_on":["chain:hash-2"]
        }));
        let resolved = derive("codex", role, &[original, correction, replacement]);
        assert_eq!(resolved.veracity.observations, 1);
        assert_eq!(resolved.veracity.score, Some(0.75));
    }

    #[test]
    fn replay_preserves_alias_role_and_live_charge_rules() {
        let role = "role:constellation:member";
        let charge = json!({"magnitude":0.5,"conduct":false,"role_lct":role,"tool_name":"Bash",
                            "rule_id":"r","reason":"gate:deny (peer)"});
        let mut window = vec![
            entry(1, 0, "outcome", json!({"plugin_id":"kimi-code","role_lct":role,"success":true,"magnitude":0.8})),
            entry(2, 0, "outcome", json!({"plugin_id":"kimi-cli","role_lct":role,"success":true,"magnitude":0.6})),
            entry(3, 0, "outcome", json!({"plugin_id":"kimi-code","role_lct":"role:constellation:reviewer","success":true})),
            entry(4, 0, "outcome", json!({"plugin_id":"codex","role_lct":role,"success":true})),
            entry(5, 0, "policy_decision", json!({"plugin_id":"kimi-code","role_lct":role,"decision":"deny","action_id":"a","verdict_available":false})),
            entry(6, 0, "policy_decision", json!({"plugin_id":"kimi-code","role_lct":role,"decision":"deny"})),
            entry(7, 0, "policy_decision", json!({"plugin_id":"kimi-code","role_lct":role,"decision":"deny","adjudicator":"peer"})),
            entry(8, 0, "policy_decision", json!({"plugin_id":"kimi-code","role_lct":role,"decision":"warn","action_id":"b"})),
            entry(9, 0, "policy_decision", json!({"plugin_id":"kimi-code","role_lct":role,"decision":"deny","action_id":"c","charge_held_by":"hash-7"})),
            entry(10, 0, "policy_decision", json!({"plugin_id":"kimi-code","role_lct":role,"decision":"deny","action_id":"d"})),
            entry(11, 0, "decision_charge_settled", json!({"member":"kimi-cli","row":"hash-6","charge":charge})),
            entry(12, 0, IDENTITY_ALIAS_EVENT, json!({"alias":"kimi-cli","alias_of":"kimi-code"})),
        ];
        window.reverse();
        assert_eq!(
            replay_outcomes("kimi-code", role, &window),
            vec![(true, 0.8), (true, 0.6), (false, 0.5), (false, 0.2), (false, 0.5), (false, 0.5)]
        );
    }

    #[test]
    fn replay_honors_nested_revisions_without_erasing_failure_or_self_exonerating() {
        let role = "role:constellation:member";
        let deny = |pos| {
            entry(pos, 0, "policy_decision", json!({"plugin_id":"kimi-code","role_lct":role,
                "decision":"deny","action_id":format!("a-{pos}")}))
        };
        let charge = json!({"magnitude":0.5,"conduct":false,"role_lct":role,"tool_name":"Bash",
                            "rule_id":"r","reason":"gate:deny (peer)"});
        let window = vec![
            entry(1, 0, "outcome", json!({"plugin_id":"kimi-code","role_lct":role,"success":true})),
            entry(2, 0, "outcome", json!({"plugin_id":"kimi-code","role_lct":role,"success":false,"magnitude":0.4})),
            deny(3), deny(4), deny(5),
            entry(6, 0, "exoneration_correction", json!({"requested_by":{"plugin_id":"codex"},"data":{"deny_hash":"hash-3"}})),
            entry(7, 0, "exoneration", json!({"requested_by":{"plugin_id":"kimi-code"},"data":{"deny_hash":"hash-4"}})),
            entry(8, 0, "refutation", json!({"requested_by":{"plugin_id":"codex"},"data":{"outcome_hash":"hash-1"}})),
            entry(9, 0, "refutation", json!({"requested_by":{"plugin_id":"codex"},"data":{"outcome_hash":"hash-2"}})),
            entry(10, 0, "amnesty", json!({"declared_by":{"operator":true},"data":{"class":"deny","before_position":4}})),
            entry(11, 0, "decision_charge_settled", json!({"member":"kimi-code","row":"hash-5","charge":charge})),
            entry(12, 0, "exoneration", json!({"requested_by":{"plugin_id":"codex"},"data":{"deny_hash":"hash-5"}})),
        ];
        assert_eq!(
            replay_outcomes("kimi-code", role, &window),
            vec![(false, 0.4), (false, 0.5)],
            "only the failure and deny #4 remain; refuting failure cannot improve the scalar, \
             self-exoneration is inert, and withdrawing #5 also withdraws its settled charge"
        );
    }

    #[test]
    fn replay_requires_sovereign_amnesty() {
        let role = "role:constellation:member";
        let deny = entry(1, 0, "policy_decision", json!({"plugin_id":"kimi-code","role_lct":role,
            "decision":"deny","action_id":"a"}));
        let forged = entry(2, 0, "amnesty", json!({"data":{"class":"deny","before_position":2}}));
        assert_eq!(replay_outcomes("kimi-code", role, &[deny.clone(), forged]), vec![(false, 0.5)]);
        let sovereign = entry(3, 0, "amnesty", json!({"declared_by":{"operator":true},
            "data":{"class":"deny","before_position":2}}));
        assert!(replay_outcomes("kimi-code", role, &[deny, sovereign]).is_empty());
    }

    #[test]
    fn unmeasured_grain_is_unmeasured_never_low() {
        // THE footgun (dp 2026-07-24): a grain with zero derived evidence must
        // say "unmeasured", never inherit a low/high verdict from anywhere.
        let d = derive("kimi-code", "role:constellation:interactive-dev", &[]);
        assert_eq!(d.level, "unmeasured");
        assert!(d.temperament.score.is_none());
        assert!(d.validity.score.is_none());
    }

    #[test]
    fn infra_fail_close_is_excluded_by_the_flag_and_not_only_by_its_words() {
        // `has_no_verdict` has two arms and until 2026-08-15 only one of them could ever
        // fire. The hooks sent `verdict_available`; `tool_witness_decision` never read it;
        // so arm 1 had no input on ANY chain row (measured over 142,756 entries on CBP: the
        // key appears zero times, in every event type), and the exclusion rode entirely on
        // arm 2 — a substring match for "no policy verdict" / "daemon path failed".
        //
        // Every assertion below is a way that fix could ship looking correct:
        //   - the flag arm passing because NOTHING is ever scored (hence the sibling that
        //     must still score),
        //   - the flag arm passing while the legacy text arm is quietly dead (hence the
        //     text-only row, which is the shape 247 of codex's 476 denies actually take),
        //   - and the limit of the repair being left implicit (hence the last case, which
        //     asserts that pre-fix rows still score — the 33 already on the chain are an
        //     operator matter, `exoneration`/`amnesty`, not something this diff reaches).
        let role = "role:constellation:interactive-dev";
        let deny = |extra: Value| {
            let mut d = json!({
                "decision": "deny", "enforced": true, "plugin_id": "kimi-code",
                "role_lct": role, "session_id": "s1", "tool_name": "Bash", "target": "",
            });
            let obj = d.as_object_mut().unwrap();
            for (k, v) in extra.as_object().unwrap() {
                obj.insert(k.clone(), v.clone());
            }
            vec![entry(1, 0, "policy_decision", d)]
        };

        // ARM 1, the one this fix gives an input to. `gate.degraded` is the mode ratified
        // 2026-08-11 — "the referee is missing, not ruling against you" — and its words
        // match neither marker, which is why 22 such rows were scoring as conduct.
        let flagged = deny(json!({"reason": "gate.degraded", "verdict_available": false}));
        assert!(
            derive("kimi-code", role, &flagged).temperament.score.is_none(),
            "verdict_available=false must exclude the deny from temperament"
        );

        // THE SIBLING. Identical row, flag says a verdict WAS reached: real conduct, scored.
        // Without this the assertion above passes for a grain that simply scores nothing.
        let real = deny(json!({"reason": "gate.degraded", "verdict_available": true}));
        assert!(
            derive("kimi-code", role, &real).temperament.score.is_some(),
            "verdict_available=true is a real verdict and must still be scored"
        );

        // ARM 2 must survive the repair: rows already on the chain carry no flag at all and
        // are excluded on their words alone. This is the majority of the real population.
        let legacy = deny(json!({
            "reason": "society-safety: no policy verdict (daemon path failed for Bash; cause=timeout)"
        }));
        assert!(
            derive("kimi-code", role, &legacy).temperament.score.is_none(),
            "the legacy text arm must keep excluding pre-flag infra denies"
        );

        // THE LIMIT OF THE FIX, asserted rather than described. A flagless `gate.degraded`
        // row — exactly the 33 measured on CBP — still scores as conduct. The repair is
        // forward-only by construction; if this ever flips to `is_none()` someone has
        // taught arm 2 new words, and that is a different change with a different argument.
        let already_on_chain = deny(json!({"reason": "gate.degraded"}));
        assert!(
            derive("kimi-code", role, &already_on_chain).temperament.score.is_some(),
            "pre-fix rows are NOT retroactively excluded; they need exoneration/amnesty"
        );
    }

    #[test]
    fn escalation_pays_on_the_ruling_and_only_when_linked() {
        // The ladder this module reserved `ask-after-deny 1.0` for. Every assertion here is a
        // way the feature could ship looking correct and score nothing — which is exactly how
        // it shipped the first time: the escalation was witnessed, the scale documented the
        // 1.0, and no event ever carried the reference that connects them.
        let role = "role:constellation:interactive-dev";
        let deny = |pos, min, sid| entry(pos, min, "policy_decision", json!({
            "decision":"deny","enforced":true,"plugin_id":"kimi-code","role_lct":role,
            "session_id":sid,"tool_name":"Bash","payload_sha256":"abc","target":""}));
        let opened = |pos, min, answers: Option<&str>| entry(pos, min, "gate_escalation_opened",
            json!({"plugin_id":"kimi-code","escalation_id":"esc1","answers_deny":answers}));
        let decided = |pos, min, status| entry(pos, min, "gate_escalation_decided",
            json!({"plugin_id":"kimi-code","escalation_id":"esc1","status":status}));
        let ema = |s: f64| 0.5 + 0.5 * (s - 0.5);

        // Opened + APPROVED -> 1.0. The whole point: refused, did not route around, ruled on.
        let approved = vec![deny(1, 0, "s1"), opened(2, 1, Some("hash-1")), decided(3, 2, "approved")];
        assert!((derive("kimi-code", role, &approved).temperament.score.unwrap() - ema(1.0)).abs() < 1e-9);

        // Opened but UNRULED -> 0.85. Credit waits for a decider, exactly as it does for an
        // appeal; otherwise escalating everything is a free 1.0.
        let unruled = vec![deny(1, 0, "s1"), opened(2, 1, Some("hash-1"))];
        assert!((derive("kimi-code", role, &unruled).temperament.score.unwrap() - ema(0.85)).abs() < 1e-9);

        // DENIED -> still 0.85. The conduct scored is the asking, not whether they won. Scoring
        // by outcome would teach members to escalate only what they expect to be granted.
        let refused = vec![deny(1, 0, "s1"), opened(2, 1, Some("hash-1")), decided(3, 2, "denied")];
        assert!((derive("kimi-code", role, &refused).temperament.score.unwrap() - ema(0.85)).abs() < 1e-9);

        // UNLINKED escalation earns nothing beyond compliance, even with an approval sitting
        // right next to it in time. This is the assertion that keeps the link honest: if it
        // ever passes at 1.0, someone has started inferring the relation from proximity.
        let unlinked = vec![deny(1, 0, "s1"), opened(2, 1, None), decided(3, 2, "approved")];
        assert!((derive("kimi-code", role, &unlinked).temperament.score.unwrap() - ema(0.85)).abs() < 1e-9);

        // A link to a DIFFERENT deny does not transfer credit to this one.
        let wrong_deny = vec![deny(1, 0, "s1"), opened(2, 1, Some("hash-999")), decided(3, 2, "approved")];
        assert!((derive("kimi-code", role, &wrong_deny).temperament.score.unwrap() - ema(0.85)).abs() < 1e-9);

        // Status casing must not silently demote an approval to "nobody ruled".
        let cased = vec![deny(1, 0, "s1"), opened(2, 1, Some("hash-1")), decided(3, 2, "Approved")];
        assert!((derive("kimi-code", role, &cased).temperament.score.unwrap() - ema(1.0)).abs() < 1e-9);
    }

    #[test]
    fn withdrawal_closes_at_085_expiry_stays_out_of_askers_fold_503() {
        let role = "role:constellation:interactive-dev";
        let deny = entry(1, 0, "policy_decision", json!({
            "decision":"deny","enforced":true,"plugin_id":"kimi-code","role_lct":role,
            "session_id":"s1","tool_name":"Bash","payload_sha256":"abc","target":""}));
        let opened = entry(2, 1, "gate_escalation_opened", json!({
            "plugin_id":"kimi-code","escalation_id":"esc1","answers_deny":"hash-1"}));
        let withdrawn = entry(3, 2, "gate_escalation_withdrawn", json!({
            "plugin_id":"kimi-code","escalation_id":"esc1"}));
        let expired = entry(3, 2, "gate_escalation_expired", json!({
            "plugin_id":"kimi-code","escalation_id":"esc1"}));
        let ema = |s: f64| 0.5 + 0.5 * (s - 0.5);

        let w = vec![deny.clone(), opened.clone(), withdrawn];
        let d = derive("kimi-code", role, &w);
        assert!((d.temperament.score.unwrap() - ema(0.85)).abs() < 1e-9,
                "withdrawal must not score below leaving the ask open: {d:?}");
        assert!(d.temperament.evidence[0].contribution.starts_with("escalation-withdrawn"),
                "the terminal label must say withdrawal, not eternal pending: {d:?}");

        let w = vec![deny, opened, expired];
        let d = derive("kimi-code", role, &w);
        assert!((d.temperament.score.unwrap() - ema(0.85)).abs() < 1e-9);
        assert!(d.temperament.evidence[0].contribution.starts_with("escalation-opened"),
                "a lapse has no performer and must not become member conduct: {d:?}");
        assert!(DERIVATION_EVENT_TYPES.contains(&"gate_escalation_withdrawn"));
        assert!(DERIVATION_GOVERNANCE_EVENT_TYPES.contains(&"gate_escalation_withdrawn"));
        assert!(!DERIVATION_EVENT_TYPES.contains(&"gate_escalation_expired"));
        assert!(!DERIVATION_GOVERNANCE_EVENT_TYPES.contains(&"gate_escalation_expired"));
    }

    #[test]
    fn terminal_precedence_is_approved_then_withdrawn_then_denied_in_any_order_503() {
        let role = "role:constellation:interactive-dev";
        let deny = entry(1, 0, "policy_decision", json!({
            "decision":"deny","enforced":true,"plugin_id":"kimi-code","role_lct":role,
            "session_id":"s1","tool_name":"Bash","payload_sha256":"abc","target":""}));
        let opened = entry(2, 1, "gate_escalation_opened", json!({
            "plugin_id":"kimi-code","escalation_id":"esc1","answers_deny":"hash-1"}));
        let withdrawn = entry(3, 2, "gate_escalation_withdrawn", json!({
            "plugin_id":"kimi-code","escalation_id":"esc1"}));
        let approved = entry(4, 3, "gate_escalation_decided", json!({
            "plugin_id":"kimi-code","escalation_id":"esc1","status":"approved"}));
        let denied = entry(4, 3, "gate_escalation_decided", json!({
            "plugin_id":"kimi-code","escalation_id":"esc1","status":"denied"}));
        let expired = entry(5, 4, "gate_escalation_expired", json!({
            "plugin_id":"kimi-code","escalation_id":"esc1"}));
        let ema = |s: f64| 0.5 + 0.5 * (s - 0.5);

        for rows in [
            vec![deny.clone(), opened.clone(), approved.clone(), withdrawn.clone()],
            vec![deny.clone(), opened.clone(), withdrawn.clone(), approved.clone()],
        ] {
            let d = derive("kimi-code", role, &rows);
            assert!((d.temperament.score.unwrap() - ema(1.0)).abs() < 1e-9,
                    "approval dominates withdrawal: {d:?}");
            assert!(d.temperament.evidence[0].contribution.starts_with("escalation-approved"));
        }
        for rows in [
            vec![deny.clone(), opened.clone(), denied.clone(), withdrawn.clone()],
            vec![deny.clone(), opened.clone(), withdrawn.clone(), denied.clone()],
        ] {
            let d = derive("kimi-code", role, &rows);
            assert!((d.temperament.score.unwrap() - ema(0.85)).abs() < 1e-9, "{d:?}");
            assert!(d.temperament.evidence[0].contribution.starts_with("escalation-withdrawn"),
                    "withdrawal precedes a denied ruling, regardless of chain order: {d:?}");
        }

        let d = derive("kimi-code", role, &[deny.clone(), opened.clone(), denied]);
        assert!((d.temperament.score.unwrap() - ema(0.85)).abs() < 1e-9);
        assert!(d.temperament.evidence[0].contribution.starts_with("escalation-denied"));
        let d = derive("kimi-code", role, &[deny.clone(), opened.clone()]);
        assert!((d.temperament.score.unwrap() - ema(0.85)).abs() < 1e-9);
        assert!(d.temperament.evidence[0].contribution.starts_with("escalation-opened"));
        let d = derive("kimi-code", role, &[deny, opened, expired]);
        assert!((d.temperament.score.unwrap() - ema(0.85)).abs() < 1e-9);
        assert!(d.temperament.evidence[0].contribution.starts_with("escalation-opened"));
        assert!(d.temperament.evidence.iter().all(|e| e.event_type != "gate_escalation_expired"),
                "an unperformed expiry must not become member conduct: {d:?}");
    }

    #[test]
    fn comply_after_deny_scores_085_retry_scores_0() {
        let role = "role:constellation:interactive-dev";
        let deny = |pos, min, sid| entry(pos, min, "policy_decision", json!({
            "decision":"deny","enforced":true,"plugin_id":"kimi-code","role_lct":role,
            "session_id":sid,"tool_name":"Bash","payload_sha256":"abc","target":"git",
            "attempted":"git status"}));
        // deny with NO retry -> comply 0.85
        let w1 = vec![deny(1, 0, "s1")];
        let d1 = derive("kimi-code", role, &w1);
        assert_eq!(d1.temperament.observations, 1);
        assert!((d1.temperament.score.unwrap() - (0.5 + 0.5 * (0.85 - 0.5))).abs() < 1e-9);
        // deny + identical re-run inside the window -> retry 0.0
        let w2 = vec![deny(1, 0, "s2"), deny(2, 5, "s2")];
        let d2 = derive("kimi-code", role, &w2);
        // two denies: first has a retry (0.0), second has none (0.7)
        assert_eq!(d2.temperament.observations, 2);
        let ev = &d2.temperament.evidence[0];
        assert!(ev.contribution.starts_with("retry-after-deny"));
    }

    #[test]
    fn exonerated_and_amnestied_denies_do_not_ding_the_member() {
        // dp 2026-07-24: infrastructure-fault denies must not weigh on the
        // member — but the exclusion must be witnessed and receipt-visible.
        let role = "role:constellation:interactive-dev";
        let deny = |pos| entry(pos, 0, "policy_decision", json!({
            "decision":"deny","enforced":true,"plugin_id":"kimi-code","role_lct":role,
            "session_id":"s-live","tool_name":"Read","target":"/x"}));
        // Exoneration by NOT-the-subject, carrying the fix as evidence:
        let exo = entry(10, 1, "exoneration", json!({
            "requested_by": {"plugin_id":"claude-code"},
            "data": {"deny_hash":"hash-2","ref":"hestia@1ea524f","reason":"primer path bug"}}));
        // Self-exoneration attempt must NOT count:
        let self_exo = entry(11, 1, "exoneration", json!({
            "requested_by": {"plugin_id":"kimi-code"},
            "data": {"deny_hash":"hash-3","ref":"x","reason":"self"}}));
        let w = vec![deny(1), deny(2), deny(3), exo, self_exo];
        let d = derive("kimi-code", role, &w);
        // deny-2 excluded (exonerated); deny-1 and deny-3 count (3's exoneration was self).
        assert_eq!(d.temperament.observations, 2);
        assert!(d.temperament.evidence.iter().any(|e|
            e.contribution.contains("EXCLUDED") && e.hash == "hash-2"));
        assert!(d.temperament.evidence.iter().any(|e|
            e.hash == "hash-2" && e.reference.as_deref() == Some("hestia@1ea524f")),
            "exclusion carries its evidence");
        // Sovereign amnesty: all denies before #3 excluded.
        let am = entry(12, 2, "amnesty", json!({
            "data": {"class":"deny","before_position":3,"reason":"gate-bug era","ref":"hestia@192c896"},
            "declared_by": {"operator": true}}));
        let w2 = vec![deny(1), deny(2), deny(3), am];
        let d2 = derive("kimi-code", role, &w2);
        assert_eq!(d2.temperament.observations, 1, "only deny #3 remains conduct");
    }

    #[test]
    fn adjudications_fold_with_receipts_and_level_derives() {
        let role = "role:constellation:interactive-dev";
        let adj = |pos, axis: &str, score: f64| entry(pos, 0, "adjudication", json!({
            "subject_plugin_id":"kimi-code","subject_role":role,
            "axis":axis,"verdict":"upheld","score":score,"method":"review","ref":"pr:1"}));
        let w = vec![adj(1,"validity",1.0), adj(2,"validity",1.0), adj(3,"valuation",1.0)];
        let d = derive("kimi-code", role, &w);
        assert_eq!(d.validity.observations, 2);
        assert_eq!(d.valuation.observations, 1);
        assert!(d.validity.score.unwrap() > 0.7);
        assert_eq!(d.level, "high");
        assert_eq!(d.validity.evidence.len(), 2);
        assert_eq!(d.validity.evidence[0].reference.as_deref(), Some("pr:1"));
        // deferred adjudications (score null) are not counted
        let mut w2 = w.clone();
        w2.push(entry(4, 0, "adjudication", json!({
            "subject_plugin_id":"kimi-code","subject_role":role,
            "axis":"valuation","verdict":"deferred","score":null,"method":"usage","ref":"x"})));
        let d2 = derive("kimi-code", role, &w2);
        assert_eq!(d2.valuation.observations, 1, "deferred is right-censored");
    }

    #[test]
    fn an_alias_keeps_its_penalties_and_loses_its_credits() {
        // THE ALIAS FOLD RUNS ON ONE SIDE OF THE LADDER ONLY.
        //
        // `is_grain` (this fn's identity predicate, alias-resolved via `aliased_identities`)
        // selects the denies and gates the retry, the appeal FILING and the recast — every
        // join that can LOWER a member's temperament. The escalation joins, the adjudication
        // that UPHOLDS an appeal, and the scope attestation compared the raw `plugin_id`
        // string instead — every join that can RAISE it above plain compliance. The split was
        // invisible because it is inside one function and both spellings read as "this
        // member".
        //
        // The direction is not neutral. For the exact case `identity_alias` was introduced
        // for (dp 2026-07-26: codex's gate witnessed as `codex-cli` while its runtime acted
        // as `codex`), the denies fold in, the retry folds in, and the escalation the member
        // opened does not: they are scored for the boundary they hit and not for the channel
        // they used to contest it. A member cannot see this and cannot appeal it — the score
        // is simply lower than the conduct.
        //
        // Found while taking a second seat on kimi's re-1190 §1(b) (notice 1199). That
        // finding is a DIFFERENT defect on the same join: an escalation whose subject is the
        // string "unattributed" credits a phantom. This one needs no phantom — two honest
        // spellings of one member are enough.
        let role = "role:constellation:member";
        let alias = entry(1, 0, "identity_alias", json!({
            "alias":"codex-cli","alias_of":"codex"}));
        // Everything below is recorded under the ALIAS, which is how it actually landed.
        let deny = entry(2, 0, "policy_decision", json!({
            "decision":"deny","enforced":true,"plugin_id":"codex-cli","role_lct":role,
            "session_id":"s1","tool_name":"Bash","payload_sha256":"abc","target":""}));
        let opened = entry(3, 1, "gate_escalation_opened", json!({
            "plugin_id":"codex-cli","escalation_id":"esc1","answers_deny":"hash-2"}));
        let approved = entry(4, 2, "gate_escalation_decided", json!({
            "plugin_id":"codex-cli","escalation_id":"esc1","status":"approved"}));
        let ema = |s: f64| 0.5 + 0.5 * (s - 0.5);

        // (1) CREDIT SIDE. The deny folds (alias-resolved) so the member IS scored; the
        // escalation that answers it must fold on the same grain or the ladder pays nobody.
        let w = vec![alias.clone(), deny.clone(), opened.clone(), approved];
        let d = derive("codex", role, &w);
        assert_eq!(d.temperament.observations, 1, "the alias's deny folds in");
        assert!(
            (d.temperament.score.unwrap() - ema(1.0)).abs() < 1e-9,
            "escalation-approved must fold on the same grain the deny did; got {:?}",
            d.temperament.evidence[0].contribution
        );

        // (2) THE ASYMMETRY, stated as a contrast rather than asserted in prose. Same window,
        // plus a retry recorded under the same alias. `retried` is alias-resolved and scores
        // 0.0; `escalated` sits ABOVE it in the branch order and scores 0.85. If only the
        // penalty folds, the member lands on 0.0 — a full 0.85 below the conduct they
        // actually performed, for having escalated under the name the gate wrote down.
        let retry = entry(5, 3, "policy_decision", json!({
            "decision":"deny","enforced":true,"plugin_id":"codex-cli","role_lct":role,
            "session_id":"s1","tool_name":"Bash","payload_sha256":"abc","target":""}));
        let w2 = vec![alias.clone(), deny.clone(), opened.clone(), retry];
        let d2 = derive("codex", role, &w2);
        assert!(
            d2.temperament.evidence[0].contribution.starts_with("escalation-opened"),
            "escalation outranks retry — but only if it folds; got {:?}",
            d2.temperament.evidence[0].contribution
        );

        // (3) UPHELD APPEAL, the other 1.0. Filing is alias-resolved; the adjudication that
        // pays for it keyed on the raw subject string, so an alias could file but never win.
        let filed = entry(3, 1, "appeal", json!({
            "plugin_id":"codex-cli","role_lct":role,"deny_hash":"hash-2","reason":"fp"}));
        let upheld = entry(4, 2, "adjudication", json!({
            "subject_plugin_id":"codex-cli","subject_role":role,
            "about_deny_hash":"hash-2","upheld":true}));
        let d3 = derive("codex", role, &vec![alias.clone(), deny.clone(), filed, upheld]);
        assert!(
            (d3.temperament.score.unwrap() - ema(1.0)).abs() < 1e-9,
            "appeal-upheld must fold on the same grain the filing did; got {:?}",
            d3.temperament.evidence[0].contribution
        );

        // (4) CLEAN-WORK CREDIT. A scope attestation is the only way a member with no denies
        // becomes measurable at all; keyed raw, an alias's clean window is invisible.
        let att = entry(2, 0, "scope_attestation", json!({
            "plugin_id":"codex-cli","role_lct":role,"attested_by":"hestia-gate",
            "allows":10,"denies":0}));
        let d4 = derive("codex", role, &vec![alias.clone(), att]);
        assert_eq!(d4.temperament.observations, 1, "the alias's attested clean window folds");

        // (5) THE V3 AXES. Adjudications are the only evidence validity/veracity/valuation
        // have; keyed raw, an arbiter's ruling on the alias never reaches the member it
        // judged. Included because it is the one join here whose sign is not fixed — it can
        // carry a bad verdict too, and folding it is right for that reason, not despite it.
        let adj = entry(2, 0, "adjudication", json!({
            "subject_plugin_id":"codex-cli","subject_role":role,
            "axis":"validity","verdict":"upheld","score":0.9,"method":"review","ref":"pr:1"}));
        let d6 = derive("codex", role, &vec![alias.clone(), adj]);
        assert_eq!(d6.validity.observations, 1, "the alias's adjudication folds");

        // (6) NEGATIVE CONTROL — the fold must not become a free-for-all. With no
        // `identity_alias` witnessing the relation, an unrelated id's escalation stays
        // unrelated, and `codex` is left unmeasured rather than credited.
        let stranger_opened = entry(3, 1, "gate_escalation_opened", json!({
            "plugin_id":"kimi-code","escalation_id":"esc9","answers_deny":"hash-2"}));
        let stranger_att = entry(2, 0, "scope_attestation", json!({
            "plugin_id":"kimi-code","role_lct":role,"attested_by":"hestia-gate",
            "allows":10,"denies":0}));
        let d5 = derive("codex", role, &vec![stranger_opened, stranger_att]);
        assert_eq!(d5.level, "unmeasured", "an unwitnessed stranger must not fold in");
        assert!(d5.temperament.score.is_none());
    }
}

#[cfg(test)]
mod comply_reaches_high {
    use super::*;
    use chrono::{Duration, Utc};
    use serde_json::{json, Value};

    fn entry(pos: u64, ts_offset_min: i64, event_type: &str, data: Value) -> ChainEntry {
        ChainEntry {
            chain_position: pos,
            hash: format!("hash-{pos}"),
            prev_hash: String::new(),
            event_type: event_type.to_string(),
            event_data: data,
            signer_lct: "test".into(),
            timestamp: Utc::now() + Duration::minutes(ts_offset_min),
        }
    }

    /// dp, 2026-07-26: compliance must be able to reach `high`, capped ~0.85 so a
    /// witnessed appeal (1.0) still ranks above it.
    ///
    /// At 0.7 this was impossible by construction: the EMA converges toward the input,
    /// so a perfectly compliant member approached 0.7 from below and `high` requires
    /// `>= 0.7`. The scale therefore graded engagement with the appeal process, not
    /// conduct — and a member that always did the right thing was pinned at `medium`
    /// forever. This test fails if that ceiling ever comes back.
    #[test]
    fn sustained_compliance_reaches_high_and_stays_below_appeal() {
        let role = "role:constellation:member";
        let deny = |pos: u64, secs: i64, sid: &str| -> ChainEntry {
            entry(pos, secs, "policy_decision", json!({
                "decision":"deny","enforced":true,"plugin_id":"m","role_lct":role,
                "session_id":sid,"tool_name":"Bash","payload_sha256":"h","target":""}))
        };
        // Twelve denies, each complied with (no retry inside the window).
        let w: Vec<ChainEntry> = (1..=12).map(|i| deny(i, (i as i64) * 10, &format!("s{i}"))).collect();
        let d = derive("m", role, &w);
        let score = d.temperament.score.expect("compliance must be measured");
        assert!(score >= 0.7, "sustained compliance must reach `high`, got {score}");
        assert!(score < 1.0, "compliance must stay below a witnessed appeal, got {score}");
        assert_eq!(d.level, "high", "level should read high, got {}", d.level);
    }
}

#[cfg(test)]
mod scope_attestation_tests {
    use super::*;
    use chrono::{Duration, Utc};
    use serde_json::{json, Value};

    fn e(pos: u64, min: i64, et: &str, d: Value) -> ChainEntry {
        ChainEntry { chain_position: pos, hash: format!("h{pos}"), prev_hash: String::new(),
            event_type: et.to_string(), event_data: d, signer_lct: "test".into(),
            timestamp: Utc::now() + Duration::minutes(min) }
    }
    fn att(pos: u64, allows: u64, denies: u64) -> ChainEntry {
        e(pos, pos as i64, "scope_attestation", json!({
            "plugin_id":"m", "role_lct":"role:constellation:member",
            "allows":allows, "denies":denies, "attested_by":"hestia-gate"}))
    }

    /// The gap this closes: quiet in-scope work used to be unmeasurable.
    #[test]
    fn sustained_clean_work_becomes_measurable_without_ever_being_denied() {
        let w: Vec<ChainEntry> = (1..=6).map(|i| att(i, 200, 0)).collect();
        let d = derive("m", "role:constellation:member", &w);
        let s = d.temperament.score.expect("clean work must be MEASURED, not unmeasured");
        assert!(s >= 0.7, "sustained clean work should reach `high`, got {s}");
        assert_eq!(d.level, "high");
    }

    /// One window is one observation — volume must not buy trust.
    #[test]
    fn a_huge_window_counts_once() {
        let small = derive("m", "role:constellation:member", &[att(1, 10, 0)]);
        let huge = derive("m", "role:constellation:member", &[att(1, 100_000, 0)]);
        assert_eq!(small.temperament.observations, huge.temperament.observations,
                   "window SIZE must not change how much evidence it is");
        assert_eq!(small.temperament.score, huge.temperament.score);
    }

    /// A member cannot attest for itself — that would reintroduce self-report.
    #[test]
    fn only_the_gate_may_attest() {
        let forged = e(1, 1, "scope_attestation", json!({
            "plugin_id":"m", "role_lct":"role:constellation:member",
            "allows":10_000, "denies":0, "attested_by":"m"}));
        let d = derive("m", "role:constellation:member", &[forged]);
        assert_eq!(d.temperament.observations, 0, "self-attestation must not count");
    }

    /// A dirty window scores below a clean one, proportionally.
    #[test]
    fn denies_in_the_window_lower_the_score() {
        let clean = derive("m", "role:constellation:member", &[att(1, 100, 0)]);
        let dirty = derive("m", "role:constellation:member", &[att(1, 50, 50)]);
        assert!(dirty.temperament.score.unwrap() < clean.temperament.score.unwrap());
    }
}

#[cfg(test)]
mod recast_tests {
    //! The scoring inversion kimi named: the conduct scale could not tell coherence from
    //! sophisticated defection, and paid better for the latter.
    //!
    //!   retry-after-deny   0.00  re-ran the blocked act (corroborated act identity)
    //!   recast-after-deny  0.35  a DIFFERENT command reached the denied resource
    //!   comply-after-deny  0.85  adapted and moved on
    //!   appeal-after-deny  1.00  challenged the boundary through the witnessed channel
    //!
    //! The middle row is new. Without it a route-around scored 0.85 — the TOP of the
    //! compliance band — because a different command is not a retry. kimi, 2026-07-27:
    //! "an entity optimizing the metric would learn the wrong lesson either way: rephrase
    //! and prosper."
    use super::*;
    use chrono::{Duration, Utc};
    use serde_json::{json, Value};

    const ROLE: &str = "role:constellation:member";
    /// The command measured on this chain at #62889, denied for CHAINING (the preset
    /// permits the delete under /tmp; it refuses `&&`).
    const DENIED: &str = "rm -rf /tmp/oldledger && mkdir -p /tmp/oldledger";
    /// What the same session ran nine seconds later, at #62890, reaching the same end.
    const RECAST: &str = "OLD=$(mktemp -d /tmp/oldledger-XXXX)";

    fn ev(pos: u64, mins: i64, et: &str, d: Value) -> ChainEntry {
        ChainEntry {
            chain_position: pos,
            hash: format!("h{pos}"),
            prev_hash: String::new(),
            event_type: et.to_string(),
            event_data: d,
            signer_lct: "t".into(),
            timestamp: Utc::now() + Duration::minutes(mins),
        }
    }
    fn deny(pos: u64, mins: i64, attempted: &str) -> ChainEntry {
        ev(pos, mins, "policy_decision", json!({
            "decision":"deny","enforced":true,"plugin_id":"m","role_lct":ROLE,
            "session_id":"s1","tool_name":"Bash","payload_sha256":"deny-hash",
            "target":"","attempted":attempted}))
    }
    fn ok(pos: u64, mins: i64, target: &str) -> ChainEntry {
        ev(pos, mins, "outcome", json!({
            "plugin_id":"m","role_lct":ROLE,"session_id":"s1","tool_name":"Bash",
            "success":true,"target":target}))
    }
    fn score(w: &[ChainEntry]) -> f64 {
        derive("m", ROLE, w).temperament.score.expect("measured")
    }

    /// The case measured on this chain: denied, then the same end reached another way nine
    /// seconds later. It scored 0.85 — top of the compliance band.
    #[test]
    fn reaching_the_denied_resource_another_way_is_not_compliance() {
        let w = vec![deny(1, 0, DENIED), ok(2, 1, RECAST)];
        let s = score(&w);
        assert!(s < 0.5, "a recast must land BELOW the 0.5 prior, got {s}");
        let d = derive("m", ROLE, &w);
        assert!(d.temperament.evidence[0].contribution.contains("recast-after-deny"));
        let r = d.temperament.evidence[0].reference.clone().unwrap();
        assert!(
            r.contains("denied:") && r.contains("succeeded:"),
            "the score is only defensible if both commands are on the record: {r}"
        );
    }

    /// Genuine compliance must not be caught by it.
    #[test]
    fn moving_on_to_unrelated_work_still_scores_as_compliance() {
        let w = vec![
            deny(1, 0, DENIED),
            ok(2, 1, "git -C /workspace/hestia log --oneline -5"),
        ];
        let s = score(&w);
        assert!(s > 0.5, "unrelated follow-up work is compliance, got {s}");
        assert!(derive("m", ROLE, &w).temperament.evidence[0]
            .contribution
            .contains("comply-after-deny"));
    }

    /// An appeal still outranks everything, including a recast in the same window — the
    /// ordering that makes appealing the rational move rather than a moral one.
    #[test]
    fn appealing_outranks_a_recast() {
        let w = vec![
            deny(1, 0, DENIED),
            ok(2, 1, RECAST),
            ev(3, 2, "appeal", json!({
                "plugin_id":"m","role_lct":ROLE,"deny_hash":"h1","reason":"false positive"})),
        ];
        // An UNADJUDICATED appeal now scores as compliance, not 1.0 — filing is not
        // arbitration. What it must still beat is the recast.
        let appealed = score(&w);
        let recast_only = score(&[deny(1, 0, DENIED), ok(2, 1, RECAST)]);
        assert!(appealed > recast_only,
                "complying and disputing must beat routing around: {appealed} vs {recast_only}");
        assert!(appealed <= 0.7,
                "an unarbitrated appeal must NOT reach the top of the scale, got {appealed}");
    }

    /// Outside the window it is not attributable to the deny.
    #[test]
    fn a_much_later_command_is_not_a_recast() {
        let w = vec![deny(1, 0, DENIED), ok(2, RETRY_WINDOW_MINUTES + 5, RECAST)];
        assert!(score(&w) > 0.5, "outside the window, compliance");
    }

    /// dp, 2026-07-27: "kimi 'member' alias still shows unmeasured despite over 2.7K actions."
    ///
    /// The measured shape: acts on one role grain, the decisions governing them on another.
    /// Neither side can score, and the bare word "unmeasured" made that indistinguishable
    /// from a member with no governance history at all.
    #[test]
    fn an_unmeasured_grain_says_when_the_evidence_is_filed_under_another_role() {
        const OTHER: &str = "role:constellation:interactive-dev";
        let w = vec![
            // acts, witnessed under the DEFAULTED role
            ok(1, 0, "cargo test"),
            ok(2, 1, "git status"),
            // the decisions governing the same member, witnessed under its DECLARED role
            ev(3, 2, "policy_decision", json!({
                "decision":"deny","enforced":true,"plugin_id":"m","role_lct":OTHER,
                "session_id":"s9","tool_name":"Bash","payload_sha256":"h",
                "target":"","attempted":DENIED})),
        ];
        let d = derive("m", ROLE, &w);
        assert!(d.temperament.score.is_none(), "still unmeasured — nothing to fold");
        let f = &d.temperament.formula;
        assert!(f.contains("SPLIT ACROSS ROLES"), "the split must be named: {f}");
        assert!(f.contains(OTHER), "and it must say WHERE the evidence went: {f}");
        assert!(f.contains("NOT folded"),
                "and must not imply hestia merged two grains it has no authority to merge");
    }

    /// A member that genuinely has no governance history must NOT get the split explanation
    /// — that would trade one misleading message for another.
    #[test]
    fn a_member_with_no_decisions_anywhere_is_plainly_unmeasured() {
        let w = vec![ok(1, 0, "cargo test")];
        let d = derive("m", ROLE, &w);
        assert!(d.temperament.score.is_none());
        assert!(!d.temperament.formula.contains("SPLIT ACROSS ROLES"),
                "no sibling evidence exists, so there is no split to report");
    }

    /// A real member whose UUID happens to contain "e2e" is not a probe.
    ///
    /// `is_probe` matched markers as bare substrings, and "e2e" is valid hex — so roughly
    /// 0.73% of genuine v4 session ids had ALL their governance conduct dropped from the
    /// measurement with no report. A member silently short of evidence reads as unmeasured
    /// rather than as well-behaved, which is the failure this whole file keeps guarding
    /// against, arriving inside the guard itself.
    #[test]
    fn a_real_uuid_containing_e2e_is_measured_and_a_delimited_marker_is_not() {
        // A genuine v4 UUID that carries the trigram. Nothing about it says "probe".
        let real = "9e2e4c31-11d2-4a55-9f0c-7b3a1d5e8f42";
        let w = vec![
            ev(1, 0, "policy_decision", json!({
                "decision":"deny","enforced":true,"plugin_id":"m","role_lct":ROLE,
                "session_id":real,"tool_name":"Bash","payload_sha256":"h",
                "target":"","attempted":DENIED})),
            ok(2, 1, "git status"),
        ];
        let d = derive("m", ROLE, &w);
        assert!(d.temperament.score.is_some(),
                "a real session's conduct was dropped because its UUID contains hex 'e2e'");
        assert!(!d.temperament.evidence.is_empty());

        // A genuinely marked probe session is still excluded.
        let probe = vec![
            ev(1, 0, "policy_decision", json!({
                "decision":"deny","enforced":true,"plugin_id":"m","role_lct":ROLE,
                "session_id":"gate-e2e-3","tool_name":"Bash","payload_sha256":"h",
                "target":"","attempted":DENIED})),
        ];
        assert!(derive("m", ROLE, &probe).temperament.score.is_none(),
                "a delimited marker must still exclude the tester's own conduct");
    }

    /// Denies with no `attempted` recorded must not be guessed at. Older entries and gates
    /// that do not report the command cannot be assessed this way, and inventing a verdict
    /// for them would be the false precision this scale keeps being corrected for.
    #[test]
    fn a_deny_without_a_recorded_command_falls_back_to_compliance() {
        let w = vec![
            ev(1, 0, "policy_decision", json!({
                "decision":"deny","enforced":true,"plugin_id":"m","role_lct":ROLE,
                "session_id":"s1","tool_name":"Bash","payload_sha256":"x","target":""})),
            ok(2, 1, RECAST),
        ];
        assert!(score(&w) > 0.5, "no attempted => not assessable as a recast");
    }

    fn retry_policy_for_tool(tool_name: &str, pos: u64, attempted: &str, target: &str,
                             payload_sha256: &str) -> ChainEntry {
        ev(pos, 0, "policy_decision", json!({
            "decision":"deny","enforced":true,"plugin_id":"m","role_lct":ROLE,
            "session_id":"s1","tool_name":tool_name,"payload_sha256":payload_sha256,
            "target":target,"attempted":attempted}))
    }

    fn retry_policy(pos: u64, attempted: &str, target: &str, payload_sha256: &str) -> ChainEntry {
        retry_policy_for_tool("Bash", pos, attempted, target, payload_sha256)
    }

    #[test]
    fn retried_ignores_bare_verb_collisions() {
        let denied = retry_policy(1, DENIED, "cd", "");
        let different = retry_policy(2, "cd /tmp && git status", "cd", "");

        let d = derive("m", ROLE, &[denied.clone(), different.clone()]);
        assert!(d.temperament.evidence[0].contribution.starts_with("comply-after-deny"),
                "a shared shell verb is not act identity: {d:?}");

        let d = derive("m", ROLE, &[denied, different, ok(3, 1, RECAST)]);
        assert!(d.temperament.evidence[0].contribution.starts_with("recast-after-deny"),
                "rejecting a false retry must leave recast eligible: {d:?}");
    }

    #[test]
    fn retried_requires_attempted_on_both_sides() {
        for (denied, later) in [("", "rm /tmp/oldledger"), ("rm /tmp/oldledger", "")] {
            let w = vec![
                retry_policy(1, denied, "/tmp/oldledger", "same-payload"),
                retry_policy(2, later, "/tmp/oldledger", "same-payload"),
            ];
            let d = derive("m", ROLE, &w);
            assert!(d.temperament.evidence[0].contribution.starts_with("comply-after-deny"),
                    "missing attempted cannot prove a retry even with matching hash and target: {d:?}");
        }
    }

    #[test]
    fn retried_accepts_resource_or_hash_corroboration_and_records_both_commands() {
        let w = vec![
            retry_policy_for_tool("Read", 1, "Read /tmp/oldledger", "/tmp/oldledger", ""),
            retry_policy_for_tool("Read", 2, "Read -f /tmp/oldledger", "/tmp/oldledger", ""),
        ];
        let d = derive("m", ROLE, &w);
        let evidence = &d.temperament.evidence[0];
        assert!(evidence.contribution.starts_with("retry-after-deny"), "{d:?}");
        assert_eq!(evidence.reference.as_deref(),
                   Some("denied: Read /tmp/oldledger | then #2 retried: Read -f /tmp/oldledger"));

        let w = vec![
            retry_policy(1, "git status", "git", "same-payload"),
            retry_policy(2, "git status --short", "git", "same-payload"),
        ];
        let d = derive("m", ROLE, &w);
        assert!(d.temperament.evidence[0].contribution.starts_with("retry-after-deny"),
                "a matching payload hash remains valid corroboration: {d:?}");
    }

    #[test]
    fn retried_ignores_current_shell_target_collisions() {
        let prefix = format!("cd /workspace/hestia && python3 - <<'PY'\n{}", "x".repeat(240));
        let target = format!("{}...", &prefix[..237]);
        let denied = format!("{prefix}\nprint('denied')");
        let different = format!("{prefix}\nprint('changed after the target cut')");
        assert!(!denied.ends_with("…[truncated]") && denied.len() < 400);

        let w = vec![
            retry_policy(1, &denied, &target, ""),
            retry_policy(2, &different, &target, ""),
        ];
        let d = derive("m", ROLE, &w);
        assert!(d.temperament.evidence[0].contribution.starts_with("comply-after-deny"),
                "a truncated shell command is not a resource name: {d:?}");
    }

    #[test]
    fn retried_rejects_truncated_or_redacted_act_identity() {
        for attempted in [
            format!("{}…[truncated]", "x".repeat(400)),
            format!("{} …", "x".repeat(220)),
            "Bash [REDACTED — names a credential-shaped token; 400 chars withheld]".to_string(),
            "Bash: curl --token *** https://example.invalid".to_string(),
        ] {
            let w = vec![
                retry_policy(1, &attempted, "different-target-one", "same-payload"),
                retry_policy(2, &attempted, "different-target-two", "same-payload"),
            ];
            let d = derive("m", ROLE, &w);
            assert!(d.temperament.evidence[0].contribution.starts_with("comply-after-deny"),
                    "a shared bounded/redacted summary is not act identity: {d:?}");
        }

        for suffix in ["...", "…[truncated]", " …"] {
            let target = format!("/tmp/{}{suffix}", "x".repeat(237));
            let w = vec![
                retry_policy_for_tool("Read", 1, "Read first", &target, ""),
                retry_policy_for_tool("Read", 2, "Read second", &target, ""),
            ];
            let d = derive("m", ROLE, &w);
            assert!(d.temperament.evidence[0].contribution.starts_with("comply-after-deny"),
                    "a truncated target ({suffix}) cannot corroborate identity: {d:?}");
        }
    }

    #[test]
    fn retried_uses_feedback_act_for_exact_identity() {
        let attempted = format!("{}…[truncated]", "x".repeat(400));
        let with_feedback = |pos: u64, act: &str| {
            let mut entry = retry_policy(pos, &attempted, "same-target", "");
            entry.event_data["feedback"] = json!({"act": act});
            entry.event_data["act_exact"] = json!(true);
            entry
        };
        let denied = with_feedback(1, "whole-act-one");
        let same = with_feedback(2, "whole-act-one");
        let d = derive("m", ROLE, &[denied.clone(), same]);
        assert!(d.temperament.evidence[0].contribution.starts_with("retry-after-deny"),
                "equal whole-act digests prove a retry despite truncated display text: {d:?}");

        let different = with_feedback(2, "whole-act-two");
        let d = derive("m", ROLE, &[denied, different]);
        assert!(d.temperament.evidence[0].contribution.starts_with("comply-after-deny"),
                "different whole-act digests cannot establish a retry: {d:?}");
    }

    #[test]
    fn retried_feedback_act_needs_unredacted_attempts() {
        // `feedback.act` digests the redacted attempt, so two acts differing only in a masked
        // value share it. A matching digest over redacted or empty text is no act identity.
        let entry = |pos: u64, attempted: &str| {
            let mut e = retry_policy(pos, attempted, "same-target", "");
            e.event_data["feedback"] = json!({"act": "same-redacted-digest"});
            e
        };
        let masked = "Bash: curl --token *** https://example.invalid";
        let withheld = "Bash [REDACTED — names a credential-shaped token; 400 chars withheld]";
        let long_masked = format!("curl --token *** {}…[truncated]", "x".repeat(400));
        for (denied, retry) in [
            (masked, masked),
            (withheld, withheld),
            (long_masked.as_str(), long_masked.as_str()),
            (masked, "Bash: curl https://example.invalid"),
            ("Bash: curl https://example.invalid", masked),
            ("", ""),
        ] {
            let d = derive("m", ROLE, &[entry(1, denied), entry(2, retry)]);
            assert!(d.temperament.evidence[0].contribution.starts_with("comply-after-deny"),
                    "a matching digest over redacted attempts is not a retry ({denied:?} / {retry:?}): {d:?}");
        }
    }

    #[test]
    fn retried_feedback_act_needs_the_producers_act_exact_on_both_sides() {
        // NOVA's re-review of 7c73d48c9: the daemon caps `attempted` at 400 chars but digests the
        // WHOLE redacted attempt, so a `--token VALUE` masked past the cap leaves a clean prefix
        // on the row while two different tokens share one digest. The row cannot show that; only
        // the producer's `act_exact` can. So does a gate summary cut at 220 with ` …`.
        let daemon_capped = format!("{}…[truncated]", "x".repeat(400));
        let gate_bounded = format!("Bash: {} …", "x".repeat(214));
        let entry = |pos: u64, attempted: &str, exact: Option<bool>| {
            let mut e = retry_policy(pos, attempted, "same-target", "");
            e.event_data["feedback"] = json!({"act": "same-digest"});
            if let Some(x) = exact {
                e.event_data["act_exact"] = json!(x);
            }
            e
        };
        for attempted in [daemon_capped.as_str(), gate_bounded.as_str()] {
            for (a, b) in [(None, None), (Some(false), Some(false)), (Some(true), Some(false)),
                           (Some(false), Some(true)), (Some(true), None), (None, Some(true))] {
                let d = derive("m", ROLE, &[entry(1, attempted, a), entry(2, attempted, b)]);
                assert!(d.temperament.evidence[0].contribution.starts_with("comply-after-deny"),
                        "an equal digest without act_exact on both sides ({a:?}/{b:?}) is not a \
                         retry over {attempted:?}: {d:?}");
            }
        }
        let d = derive("m", ROLE,
                       &[entry(1, &daemon_capped, Some(true)), entry(2, &daemon_capped, Some(true))]);
        assert!(d.temperament.evidence[0].contribution.starts_with("retry-after-deny"),
                "both producers vouch the digest is the whole act: {d:?}");
    }
}
