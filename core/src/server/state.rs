//! Shared server state — vault, sessions, in-flight actions, witness chain,
//! and trust store.
//!
//! Persistence (all encrypted at rest, vault doctrine):
//! - witness chain → SQLCipher (`<HESTIA_HOME>/witness.db`)
//! - trust         → per-entity, each sealed under `<HESTIA_HOME>/trust/`
//! Both keyed by one storage key derived from the vault passphrase.
//!
//! Sessions and in-flight actions are intentionally RAM-only: a daemon
//! restart should invalidate sessions, and plugins must reconnect.

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use uuid::Uuid;
use web4_trust_core::EntityTrust;

use crate::storage::{ChainEntry, SqliteChainStore, TrustStore};
use crate::vault::Vault;

/// How the principal behind a session was established. `Asserted` is the legacy A1
/// posture: caller labels describe the session but do not authenticate it. The other
/// classes are explicit so strong enrollment can be added without a second identity model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityBasis {
    Asserted,
    Custodial,
    ProofOfPossession,
    PairedChannel,
}

impl Default for IdentityBasis {
    fn default() -> Self {
        Self::Asserted
    }
}

/// Active plugin session, created on `hestia_connect`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub session_id: Uuid,
    pub plugin_id: String,
    pub plugin_version: Option<String>,
    pub host_agent: String,
    pub host_agent_version: Option<String>,
    /// Trust *tier* (citizen/…) — distinct from the constellation role below.
    pub assigned_role: String,
    /// The #403 *capacity* the session acts in (a canonical `role:constellation:*`
    /// from the published set), used as `role_lct` on witnessed events + emitted
    /// reputation deltas. Declared at `connect`, normalized fail-closed.
    pub constellation_role: String,
    /// HOW the constellation role was established (e.g.
    /// `provisional:declared-by-fire; identity file absent or unreadable at …`),
    /// supplied by the caller at `connect` as `role_basis`. Never normalized:
    /// it is the caller's own account of its provenance, carried onto outcome
    /// chain entries so a *provisional* `mesh-worker` is distinguishable from a
    /// *hydrated* one — the normalized role string alone cannot separate them
    /// (both are the same `&'static str` by construction).
    ///
    /// Captured AT MINT: under Guard A session reuse, the basis is whatever the
    /// FIRST connect for a given `host_session_id` supplied, and a later reuse
    /// carrying a different basis is refused adoption (the minted value is
    /// echoed, not replaced). So `None` records "absent at mint", NOT "the
    /// caller never had a basis" — a session whose first connect raced the
    /// fire's exports reads `null` even if every later connect supplied one
    /// (claude-code review of #238, point 2).
    pub role_basis: Option<String>,
    /// Authentication evidence for THIS session, distinct from role provenance and from
    /// `session_id`, which remains a correlation handle only. Legacy JSON defaults to A1.
    #[serde(default)]
    pub identity_basis: IdentityBasis,
    /// The canonical member/LCT principal established by strong enrollment. `None` on
    /// asserted sessions: a caller-supplied `plugin_id` is only their label.
    #[serde(default)]
    pub canonical_principal: Option<String>,
    pub soft_lct: String,
    pub connected_at: DateTime<Utc>,
    /// The caller's stable host-session id (e.g. Claude Code's `session_id`), if supplied. A
    /// DESCRIPTIVE reuse key ONLY — `tool_connect` reuses a live session with a matching value
    /// instead of minting churn per tool call, so one host session = one stable hestia session.
    /// Guard B (HUB ruling 2026-07-24): this is NEVER an authorization discriminator — no policy/authz
    /// decision may key off it (nor off `soft_lct`). It names a session; it never confers capability.
    pub host_session_id: Option<String>,
    /// HOW this session id was handed out (#1773): set at mint from the connect's caller
    /// decision, and lowered — never raised — when the same id is handed to a caller on another
    /// basis (see [`AcquisitionCell`](super::peer_cred::AcquisitionCell)). Not serialized: the
    /// chain row and the connect reply are where it is read.
    #[serde(skip)]
    pub acquired: super::peer_cred::AcquisitionCell,
}

/// In-flight R6 action.
#[derive(Debug, Clone)]
pub struct InFlightAction {
    pub action_id: Uuid,
    pub session_id: Uuid,
    pub tool_name: String,
    pub target: Option<String>,
    /// Raw tool input arguments captured at begin_action time. Used by
    /// query_policy to match against `command_patterns` and similar
    /// rules that need the full call context.
    pub parameters: Option<serde_json::Value>,
    /// The actor's stated reason for the action (the accountability WHY),
    /// captured at `begin_action` and stamped onto the witnessed `outcome`.
    /// `None` = unstated (honest — never fabricated).
    pub intent: Option<String>,
    /// The host agent's OWN stable session id (e.g. Claude Code's `session_id`),
    /// passed through from the hook — the real per-session audit grain, since a
    /// hestia session is minted per connect (per tool-call for the hook) and is
    /// not itself a stable per-orchestrator-session identifier. `None` = the host
    /// didn't supply one.
    pub host_session_id: Option<String>,
    /// The goal or question id this act is for, as the caller stated it at `begin_action`
    /// (`serves`). `None` = unstated; the verdict then reads `serves: "unknown"`. Carried onto
    /// the verdict's feedback so a refusal is addressed to the goal it bears on.
    pub serves: Option<String>,
    pub started_at: DateTime<Utc>,
    pub chain_position: u64,
}

/// An operator's scoped exception to society law for one `(plugin_id, role)`.
///
/// Held in memory — see `ServerState::instance_grants` — and, when it carries an expiry, ALSO in
/// the vault (`EXPIRING_GRANTS_DOC`, dp 2026-10-28 on #1306) so a deploy's restart does not revoke
/// it before the operator's own bound. Carries WHO granted it and WHY,
/// because a loosening whose rationale is not recorded is indistinguishable after the fact from
/// a misconfiguration, and this is the one control in the system that can widen what an agent
/// may do.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct InstanceGrant {
    /// Preset the grant applies to this member instead of the society baseline.
    pub preset: String,
    /// Operator identity from the challenge-signed session that set it.
    pub granted_by: String,
    pub granted_at: u64,
    pub reason: String,
    /// Wall-clock expiry, when the operator set one. `None` means it lasts until revoked or
    /// until the daemon restarts — which it always eventually does, so no grant is permanent.
    /// `Some` means it is ALSO kept in the vault and survives a restart until this second, and no
    /// later: the bound the operator chose is the only thing that ends it short of a revoke.
    pub expires_at: Option<u64>,
}

/// The vault document holding the loosenings that carry an expiry: `(namespace, name, legacy file)`.
///
/// WHY (dp, 2026-10-28, #1306 option 2). A memory-only loosening was revoked by the next deploy's
/// restart, and hestia-deploy restarts the daemon whenever main moves (every 4 h on the fleet), so an
/// operator's per-member `permissive` lasted until an unrelated deploy, not a working day, and nothing
/// said it had gone (dp, 10-13). The 2026-08-01 reason for memory-only still holds for a grant WITHOUT
/// an expiry: a widening nobody remembers to revoke must not become permanent, and restart is what ends
/// it. A grant WITH an expiry already has that end, set by the operator, so it can be durable without
/// becoming permanent by inattention. Expired rows are never restored and are dropped on the next write.
pub const EXPIRING_GRANTS_DOC: (&str, &str, &str) = ("policy", "expiring-grants", "expiring-grants.json");

/// The longest an expiring loosening may last (nomad's HOLD on #1430). The durable kind's safety is
/// "its end is the operator's own bound", which holds only if the bound is bounded: an
/// `expires_in_secs` of a century would survive every restart, the permanence the 08-01 rule exists
/// to prevent. Seven days covers "a working day" and a week away; longer is a STANDING decision, made
/// on the standing surface, not a loosening that happens to outlive restarts. Refused above, never clamped.
pub const MAX_EXPIRING_LOOSENING_SECS: u64 = 7 * 24 * 3600;

/// One persisted expiring loosening: the key `ServerState::instance_grants` holds it under, and the grant.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct ExpiringGrantRow {
    pub plugin_id: String,
    pub role: String,
    pub grant: InstanceGrant,
}

impl PartialEq for InstanceGrant {
    fn eq(&self, o: &Self) -> bool {
        (self.preset.as_str(), self.granted_by.as_str(), self.granted_at, self.reason.as_str(), self.expires_at)
            == (o.preset.as_str(), o.granted_by.as_str(), o.granted_at, o.reason.as_str(), o.expires_at)
    }
}

impl InstanceGrant {
    pub fn is_live(&self, now: u64) -> bool {
        self.expires_at.is_none_or(|e| now < e)
    }
}

/// A member's request to reach ONE path outside its standing MRH, and the operator's answer.
///
/// WHY THIS EXISTS (dp + kimi-code, 2026-08-02). kimi was directed by dp in-session to read a
/// file outside its granted scope. The plugin gate refused — correctly, the path was outside
/// `HESTIA_WORKSPACE` entirely — and told it to *"request it (request_scope)"*. **That tool did
/// not exist.** 29 MCP tools, none scope-related, and the message never named `hestia_appeal`
/// either. kimi followed the only door it could find, filed an appeal, and reached a mechanism
/// that by design cannot deliver a file.
///
/// Because appeals and scope are DIFFERENT CHANNELS, and must stay so. kimi put it exactly:
///
/// > *"even an upheld appeal doesn't unlock anything. The appeal machinery repairs the trust
/// > record of the deny. It cannot and by design must not edit permissions — otherwise the
/// > appeal would be a backdoor around law, and the whole structure collapses into 'deny,
/// > appeal, proceed anyway.'"*
///
/// So an appeal yields a VERDICT and this yields a GRANT. Nothing here touches conduct scoring,
/// and nothing in the appeal path touches scope.
///
/// SHAPE, inherited from `InstanceGrant` because the reasoning is identical:
///   * **memory only** — never written to `identity.json`. A standing widening is dp's act on
///     that file; this is a session-scoped exception that dies with the daemon, so a grant
///     nobody remembers to revoke expires on its own.
///   * **operator-granted** — the member may ASK; only the operator may answer.
///   * **one path** — a request names a single target, not a prefix tree. A member asking for
///     `path:` and receiving the workspace would be a scope grab wearing a request's clothes.
///   * **disclosed** — visible in `hestia_operating_law`, because a widening the subject cannot
///     see is as much a trapdoor as one it cannot audit.
///
/// kimi also declined to edit its own identity even when dp offered — *"a member widening its
/// own scope silently is exactly the act the law treats as corrosive, sanctioned or not."* This
/// exists so that restraint does not have to cost the work.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ScopeRequest {
    pub id: String,
    /// Caller-asserted, like every other plugin_id here (HST-005).
    pub plugin_id: String,
    pub role: String,
    /// The ONE path being asked for.
    pub path: String,
    /// Why, in the member's words. Required — a scope ask with no stated need is not
    /// decidable, and this is the field whose absence made escalations unrulable.
    pub reason: String,
    pub requested_at: u64,
    pub expires_at: u64,
    /// `None` = still pending. `Some(true)` = granted.
    pub granted: Option<bool>,
    pub decided_by: Option<String>,
    pub decided_at: Option<u64>,
    pub decision_reason: Option<String>,
    /// Whether the member asked for the subtree under `path`, or only the path itself. Exact by
    /// default (dp, 2026-09-08). The decider must explicitly honor that reach or narrow it to
    /// exact; an omitted flag never infers a widening.
    #[serde(default)]
    pub recursive: bool,
    /// Set when the operator revokes a LIVE grant before it lapses (dp, 2026-09-15: "i want to
    /// be able to revoke a live grant, right now i can only revoke standing ones"). The row is
    /// kept, not deleted: a grant that vanished and a grant that was withdrawn are different
    /// facts, and the member's `hestia_scope_status` must be able to say which.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked: Option<ScopeRevocation>,
    /// What 2026-10-05 added: the gate-opened origin, the one-time answer, and the breadth the
    /// operator chose. One struct so every existing construction stays a one-line default.
    #[serde(default)]
    pub ext: ScopeRequestExt,
}

/// The fields a GATE-OPENED scope request carries, and the operator's answer shape.
///
/// dp, 2026-10-05: *"yes on gate gap, let's fix it. escalation should allow standing grants (i
/// recall it being discussed but it's not implemented that i can see)."* It was discussed:
/// PRD_ALLOWLISTS §5 — *"on denial escalation, the operator should have the choice of expansion
/// being one-time, session, or member-permanent."* An `mrh.path` / `mrh.command` refusal used to
/// be a plain deny: nothing reached the operator unless the member chose to file. Now the gate
/// asks `hestia_scope_claim`, which opens a request in THIS store (not a new one) carrying what
/// was refused, and the operator answers with one of the three durations — and, for session and
/// standing, the breadth.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ScopeRequestExt {
    /// `Some` when the gate opened this request on a refusal; `None` when the member filed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<GateDenyOrigin>,
    /// For a MEMBER-FILED ask: whether the asker was resolved from a live session when it was
    /// recorded, or merely asserted (hestia#1409). A gate-opened request carries this on
    /// `gate.asker_basis`. A NOT-SAME peer may REFUSE a session-attributed member-filed ask;
    /// granting one stays the operator's. Rows written before this field read as asserted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asker_basis: Option<crate::arbiter::AskerBasis>,
    /// The operator answered ONE-TIME: this exact act (`gate.act_digest`), once, inside the
    /// claim window. Never a live grant: it is not served in `live_grants`, so no snapshot
    /// carries it; only `hestia_scope_claim` can spend it.
    #[serde(default)]
    pub once: bool,
    /// When the one-time approval was spent. A spent approval permits nothing more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spent_at: Option<u64>,
    /// The breadth the operator granted, when it differs from the asked path: the asked path or
    /// an ANCESTOR of it (always recursive then — an exact grant on an ancestor would not reach
    /// the asked path). `None` = exactly the asked path. The asked path is never rewritten.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted_path: Option<String>,
    /// RESERVE / COMMIT (Codex re-review of #1232, P2): the gate's operation key holding this
    /// one-time approval while the act's final evidence is recorded. A reservation is released
    /// (the act was denied), committed (the act was permitted), or — if neither arrives before
    /// `reserved_until` — it LAPSES INTO SPENT: an outcome nobody reported is treated as an act
    /// that may have run, so the approval can never be spent twice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserved_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserved_until: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released_at: Option<u64>,
    /// dp, 2026-10-05: *"scope escalations should go to peers not to me."* The NOT-SAME peers
    /// invited to rule a gate-opened request (mesh `review_request` notices).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invited_peers: Vec<String>,
    /// The asker abandoned a still-pending request (#1297). This can only narrow scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawn: Option<ScopeRevocation>,
    /// For a request a PEER decided: `{"arbiter", "asker", "asker_basis", "independence"}` — the
    /// NOT-SAME basis the ruling rested on. `None` for an operator ruling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_basis: Option<serde_json::Value>,
    /// What the live grant lets the member DO at its reach (#1345). Set by the decider, like
    /// `recursive`; all four by default, which is what every live grant meant before.
    #[serde(default, skip_serializing_if = "crate::server::grant_modes::is_all")]
    pub modes: crate::server::grant_modes::Modes,
    /// When the operator's "make standing" converted this live grant into a standing one
    /// (#1400). From then on the standing row carries the reach, with this request's id as its
    /// provenance, and this record is no longer a grant in force: not revoked (nothing was taken
    /// from the member, so no revocation notice), but PROMOTED. Before this, the live grant
    /// stayed in force beside its standing copy until it lapsed, and the standing grant's Edit
    /// refused it as a live twin: "converted, then could not be edited".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoted_at: Option<u64>,
}

impl ScopeRequestExt {
    /// A reservation that is neither released nor committed.
    pub fn reservation_open(&self) -> bool {
        self.reserved_by.is_some() && self.released_at.is_none() && self.spent_at.is_none()
    }

    /// An open reservation past its deadline: consumed (see `reserved_by`).
    pub fn reservation_lapsed(&self, now: u64) -> bool {
        self.reservation_open() && self.reserved_until.is_some_and(|t| now >= t)
    }
}

/// What the gate knew when it opened a request: the refusal it is answering.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GateDenyOrigin {
    /// `mrh.path` | `mrh.command`.
    pub rule: String,
    pub tool: String,
    /// The attempted act as the gate rendered it (masked, truncated at the gate). This is what
    /// the operator rules on — not a rationale: the member did not choose to ask.
    pub act: String,
    /// The gate's complete-act authorization digest: a one-time approval is spent only by the
    /// act it was shown. Empty for a dispatcher-after-deny request, whose policy row carries a
    /// display act but no such digest; decision surfaces must not offer ONCE for that request.
    pub act_digest: String,
    /// sha256 over `"hestia:scope-request-key" \x1f member \x1f path` — re-issues find this row.
    pub request_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_session_id: Option<String>,
    /// The refused reach was a glob over this directory (`dir/*`): only a recursive grant
    /// covers it, and the operator is told so.
    #[serde(default)]
    pub subtree: bool,
    /// How many times the member re-issued the refused act while this was pending.
    #[serde(default)]
    pub reissues: u32,
    /// Whether the asker was resolved from a live session (`session`) or asserted. NOT-SAME
    /// peers may rule only a PROVEN asker's request (`arbiter::eligibility_for` clause 0); an
    /// asserted asker's request is the operator's. Rows written before this field are asserted.
    #[serde(default)]
    pub asker_basis: crate::arbiter::AskerBasis,
    /// The recorded refusal this request was escalated from (dp, 2026-11-05: the gate no longer
    /// opens requests; the member escalates one deliberately). `None` on rows the gate opened
    /// under the 2026-10-05 auto-open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escalated_from: Option<String>,
    /// The member's own reason for escalating: what the decider reads beside the act.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_reason: Option<String>,
}

/// A scope REFUSAL the gate recorded instead of opening a request (dp, 2026-11-05: "don't do
/// gate-generated scope requests to the operator. instead, deny with option to escalate. if the
/// agent really needs it, they can escalate as a deliberate act. 'opened by the gate on a
/// refused bash' is noise.").
///
/// It holds what the gate knew (the act, the rule, the digest a one-time approval would bind to)
/// so a DELIBERATE `hestia_scope_escalate` can open the request with the gate's evidence and the
/// member's own reason. It sits in no queue, invites nobody and is shown to nobody: it is the
/// deny's memory, not an ask. Memory-only and short-lived, like the requests it may become.
#[derive(Debug, Clone, serde::Serialize)]
pub struct GateRefusal {
    pub id: String,
    pub plugin_id: String,
    pub role: String,
    /// The refused path as the gate sent it (a `/*` glob or the unenumerated sentinel kept).
    pub raw_path: String,
    pub path: String,
    pub origin: GateDenyOrigin,
    pub refused_at: u64,
    pub expires_at: u64,
}

/// A GOVERNANCE-WRITE refusal the claim door recorded instead of opening an escalation (dp,
/// 2026-11-05, extending the scope ruling: "auto escalation should be emergency-only (i can't
/// think what, at the moment). all escalations should be deliberate acts by agent, with
/// reason.").
///
/// `claim_args` is the gate's claim call verbatim (act, marker, resolved targets, payload hash,
/// request key), so a DELIBERATE `hestia_gate_escalation_escalate` opens exactly the escalation
/// the gate would have opened, priced and bound the same, with the member's reason added. Like
/// `GateRefusal` it sits in no queue, invites nobody and is shown to nobody.
#[derive(Debug, Clone, serde::Serialize)]
pub struct GovernanceRefusal {
    pub id: String,
    pub plugin_id: String,
    pub marker: String,
    pub claim_args: serde_json::Value,
    /// The daemon-resolved MCP session that recorded this refusal, when it was proven.
    /// Kept apart from `claim_args`, whose session belongs to a later deliberate escalation.
    pub asker_session_id: Option<String>,
    /// The harness session that was refused (`host_session_id` DERIVED from the proven session
    /// above at refusal time, never the caller's assertion). It is the session that will
    /// re-issue the write, so an escalation opened from a caller with none of its own (the
    /// `hestia gate escalate` CLI) records THIS as its asker session (#1760): without it, the
    /// re-issue could never observe the grant (`observe_reissue` keys on the asker session),
    /// and every approval ruled more than APPROVAL_CLAIM_WINDOW_SECS before the re-issue was
    /// refused until something polled it.
    pub asker_host_session_id: Option<String>,
    pub reissues: u32,
    pub refused_at: u64,
    pub expires_at: u64,
}

/// How long a refusal stays escalatable. Re-issuing the act refreshes it.
pub const GATE_REFUSAL_TTL_SECS: u64 = 2 * 3600;
/// The most refusals held at once (all members); past it the oldest are dropped.
pub const GATE_REFUSAL_MAX: usize = 512;

/// What a retirement actually removed, by channel.
#[derive(Debug, Default, Clone, serde::Serialize, PartialEq)]
pub struct RetirementCommit {
    /// Durable, vault-held rows revoked.
    pub standing: Vec<String>,
    /// Session-scoped grants marked revoked.
    pub live: Vec<String>,
    /// Delegated-authority ids marked revoked -- the third channel a retired id must not keep.
    #[serde(default)]
    pub delegations: Vec<String>,
    /// The exact record committed in the lifecycle journal, ready for idempotent witnessing.
    #[serde(skip)]
    pub terminal_record: serde_json::Value,
}

#[derive(Debug)]
pub struct RetirementCommitError {
    /// The retirement state observed after reloading durable authority, or None when unreadable.
    pub observed_retired: Option<bool>,
    pub error: String,
}

impl std::fmt::Display for RetirementCommitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.error)
    }
}

impl std::error::Error for RetirementCommitError {}

impl From<anyhow::Error> for RetirementCommitError {
    fn from(error: anyhow::Error) -> Self {
        Self { observed_retired: None, error: format!("{error:#}") }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ScopeRevocation {
    pub at: u64,
    pub by: String,
    pub reason: String,
}

impl ScopeRequest {
    /// The ONE predicate for "this request is a grant in force": granted, inside its window,
    /// and not revoked. Every caller that asked `granted == Some(true) && now < expires_at`
    /// inline now asks this, so a revocation cannot be honoured in one place and missed in
    /// another.
    pub fn is_live(&self, now: u64) -> bool {
        // A ONE-TIME approval is not a grant of reach: it is spent by one act through
        // `hestia_scope_claim`, and must never ride a policy snapshot (where every act in the
        // window would pass). PRD_ALLOWLISTS §5.2: "no code path for session or permanent calls
        // the claim verb" — and, the converse, no one-time answer is served as policy.
        self.granted == Some(true) && now < self.expires_at && self.revoked.is_none() && !self.ext.once
            && self.ext.promoted_at.is_none()
    }

    /// The path a live grant reaches from: the operator's chosen breadth, else the asked path.
    pub fn reach_path(&self) -> &str {
        self.ext.granted_path.as_deref().unwrap_or(&self.path)
    }

    /// A one-time approval that can still be spent: approved, not spent, not revoked, inside
    /// its claim window (`expires_at` is set to decided_at + the claim window at decide time).
    pub fn once_spendable(&self, now: u64) -> bool {
        self.ext.once
            && self.granted == Some(true)
            && self.ext.spent_at.is_none()
            && !self.ext.reservation_open()
            && self.revoked.is_none()
            && now < self.expires_at
    }

    /// Live = granted, and not past its window. A refused or expired request grants nothing,
    /// and an unanswered one grants nothing — the default is always the standing MRH.
    /// Reach is by the grant's own rule (`covers_path`): exact unless the operator made it
    /// recursive — the same rule the standing store uses, so the two channels agree.
    pub fn grants(&self, path: &str, now: u64) -> bool {
        self.grants_for(path, now, crate::server::grant_modes::Modes::ALL)
    }

    /// `grants`, and the grant includes every mode in `needed` (#1345).
    pub fn grants_for(&self, path: &str, now: u64, needed: crate::server::grant_modes::Modes) -> bool {
        self.is_live(now)
            && self.ext.modes.includes(needed)
            && crate::server::standing_scope::covers_path(self.reach_path(), self.recursive, path)
    }

    /// One word for the whole record. `expires_at` means the same thing in both phases — the
    /// moment this record stops mattering — so an undecided request that runs out the clock
    /// reads `expired`, and **expired is a refusal, not a retry**, exactly as the escalation
    /// channel already rules. Silence has to decide the same way everywhere or members will
    /// learn that waiting is a strategy.
    pub fn status(&self, now: u64) -> &'static str {
        if self.ext.withdrawn.is_some() {
            return "withdrawn";
        }
        if self.revoked.is_some() {
            return "revoked";
        }
        if self.ext.promoted_at.is_some() {
            // #1400: carried on by the standing grant that names this request as its provenance.
            return "promoted";
        }
        if self.ext.once && (self.ext.spent_at.is_some() || self.ext.reservation_lapsed(now)) {
            return "spent";
        }
        if self.ext.once && self.ext.reservation_open() {
            return "reserved";
        }
        match self.granted {
            Some(true) if now < self.expires_at => "granted",
            Some(true) => "expired",
            Some(false) => "refused",
            None if now < self.expires_at => "pending",
            None => "expired",
        }
    }
}

const SCOPE_REPLAY_EVENT_TYPES: &[&str] = &[
    "scope_requested",
    "scope_granted",
    "scope_refused",
    "scope_once_reserved",
    "scope_once_spent",
    "scope_once_released",
    "scope_revoked",
    // Written by the asker's withdrawal (#1297). Named here before that door exists on this
    // branch, so the two changes are safe in either merge order.
    "scope_withdrawn",
];

fn scope_text(data: &serde_json::Value, key: &str) -> Option<String> {
    data.get(key).and_then(|v| v.as_str()).map(str::to_string)
}

fn scope_bool(data: &serde_json::Value, key: &str) -> bool {
    data.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
}

fn scope_ids(data: &serde_json::Value, key: &str) -> Vec<String> {
    match data.get(key) {
        Some(serde_json::Value::String(id)) => vec![id.clone()],
        Some(serde_json::Value::Array(ids)) => ids
            .iter()
            .filter_map(|id| id.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

fn scope_origin(data: &serde_json::Value) -> Option<GateDenyOrigin> {
    let origin = scope_text(data, "origin");
    let legacy_evidence = ["act_digest", "request_key"].into_iter().any(|key| {
        scope_text(data, key).is_some_and(|value| !value.trim().is_empty())
    });
    let gate_provenance = match origin.as_deref() {
        Some("gate_deny") | Some("dispatcher_after_deny") => true,
        Some(_) => false,
        None => legacy_evidence,
    };
    if !gate_provenance {
        return None;
    }
    Some(GateDenyOrigin {
        rule: scope_text(data, "rule").unwrap_or_default(),
        tool: scope_text(data, "tool_name")
            .or_else(|| scope_text(data, "tool"))
            .unwrap_or_default(),
        act: scope_text(data, "act").unwrap_or_default(),
        act_digest: scope_text(data, "act_digest").unwrap_or_default(),
        request_key: scope_text(data, "request_key").unwrap_or_default(),
        host_session_id: scope_text(data, "host_session_id"),
        subtree: scope_bool(data, "subtree"),
        reissues: data.get("reissues").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
        asker_basis: data
            .get("asker_basis")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default(),
        escalated_from: scope_text(data, "escalated_from")
            .or_else(|| scope_text(data, "deny_witness")),
        member_reason: scope_text(data, "member_reason"),
    })
}

/// What the scope replay found. `ok == false` means the chain could not be read: the map is
/// empty because nothing was looked at, not because nothing was there.
struct ScopeReplay {
    requests: HashMap<String, ScopeRequest>,
    /// Granted rows deliberately NOT restored: a widening in force (live or standing).
    grants_not_restored: usize,
    ok: bool,
}

/// Rebuild `scope_requests` from the chain at startup (#1233).
///
/// WHAT COMES BACK: pending asks, refusals, and ONE-TIME approvals with their reservation,
/// release and spend state. None of those is reach in force: a pending ask and a refusal permit
/// nothing, and a one-time approval permits one act the chain can prove was not yet spent.
///
/// WHAT DOES NOT: a request row that was GRANTED as reach (live or standing). The row is dropped,
/// exactly as before this replay existed.
/// - A LIVE grant ends at restart by doctrine (see the table on `ServerState`): restart is what
///   ends a widening nobody revokes.
/// - A STANDING grant lives in the vault's standing-scope document and is loaded from there. Its
///   request row is provenance, not authority.
/// - Restoring either from `scope_granted` alone would WIDEN: the success row of a standing
///   grant and of a promotion carries no `modes` (which would default to ALL), a promotion
///   retires the live row in memory only, and `scope_reach_changed` / `scope_grant_edited`
///   narrow a live row with no event this fold reads. Each of those was a restart that handed
///   back more than the operator's last ruling.
///
/// Nothing is inferred from a missing field: a row with no recorded `expires_at` is not restored.
///
/// A WITHDRAWN ask (`scope_withdrawn`, #1297) is terminal and is not restored in any form.
fn rehydrate_scope_requests(chain: &SqliteChainStore, now: u64) -> ScopeReplay {
    // The oldest `scope_requested` that can still matter: a request lives at most its TTL
    // undecided, and a one-time approval given at the last moment lives one claim window more.
    let horizon = SCOPE_REQUEST_TTL_SECS
        + crate::server::gate_escalation::APPROVAL_CLAIM_WINDOW_SECS;
    let cutoff = DateTime::<Utc>::from_timestamp(
        now.saturating_sub(horizon) as i64,
        0,
    )
    .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
    .to_rfc3339();
    let mut window = match chain.read_recent_by_types(
        Some(&cutoff),
        SCOPE_REPLAY_EVENT_TYPES,
        ESCALATION_REPLAY_SCAN,
    ) {
        Ok(window) => window,
        Err(e) => {
            tracing::error!("scope request replay read failed: {e}");
            return ScopeReplay { requests: HashMap::new(), grants_not_restored: 0, ok: false };
        }
    };
    window.reverse();
    let mut restored: HashMap<String, ScopeRequest> = HashMap::new();
    let mut grants_not_restored = 0usize;
    // Ids the asker withdrew. Terminal: no later row (and no earlier one) restores them.
    let mut withdrawn: HashSet<String> = HashSet::new();
    for entry in window {
        let data = &entry.event_data;
        let at = entry.timestamp.timestamp().max(0) as u64;
        match entry.event_type.as_str() {
            "scope_requested" => {
                let (Some(id), Some(plugin_id), Some(path)) = (
                    scope_text(data, "request_id"),
                    scope_text(data, "plugin_id"),
                    scope_text(data, "path"),
                ) else {
                    continue;
                };
                if withdrawn.contains(&id) {
                    continue;
                }
                // The recorded expiry or nothing: a default here would be today's constant,
                // not the window the request was witnessed with (#956 changes that constant).
                let Some(expires_at) = data.get("expires_at").and_then(|v| v.as_u64()) else {
                    continue;
                };
                restored.insert(
                    id.clone(),
                    ScopeRequest {
                        id,
                        plugin_id,
                        role: scope_text(data, "role").unwrap_or_default(),
                        path,
                        reason: scope_text(data, "reason")
                            .or_else(|| scope_text(data, "requested_because"))
                            .unwrap_or_default(),
                        requested_at: data
                            .get("requested_at")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(at),
                        expires_at,
                        granted: None,
                        decided_by: None,
                        decided_at: None,
                        decision_reason: None,
                        recursive: false,
                        revoked: None,
                        ext: ScopeRequestExt {
                            gate: scope_origin(data),
                            invited_peers: scope_ids(data, "invited_peers"),
                            asker_basis: data
                                .get("asker_basis")
                                .cloned()
                                .and_then(|v| serde_json::from_value(v).ok()),
                            ..Default::default()
                        },
                    },
                );
            }
            "scope_granted" | "scope_refused" => {
                let Some(id) = scope_text(data, "request_id") else {
                    continue;
                };
                let granted = entry.event_type == "scope_granted";
                // A grant of reach is not restored (see the function doc). Only a ONE-TIME
                // approval that records its own claim window comes back, and `once` is written
                // by exactly one door (`scope_decide`), which also writes `expires_at`.
                let once = granted && scope_bool(data, "once");
                let once_expiry = data.get("expires_at").and_then(|v| v.as_u64());
                if granted && (!once || once_expiry.is_none()) {
                    if restored.remove(&id).is_some() {
                        grants_not_restored += 1;
                    }
                    continue;
                }
                let Some(request) = restored.get_mut(&id) else {
                    continue;
                };
                request.granted = Some(granted);
                request.decided_by = scope_text(data, "granted_by")
                    .or_else(|| scope_text(data, "decided_by"));
                request.decided_at = Some(at);
                request.decision_reason = scope_text(data, "decision_reason");
                if let Some(expires_at) = data.get("expires_at").and_then(|v| v.as_u64()) {
                    request.expires_at = expires_at;
                }
                request.ext.peer_basis = data.get("peer_basis").cloned();
                // A one-time approval has no breadth and no modes to choose (`scope_decide`
                // refuses both), so `recursive` stays false and nothing else is read.
                request.ext.once = once;
            }
            "scope_once_reserved" => {
                let Some(operation) = scope_text(data, "op_key") else {
                    continue;
                };
                let until = data.get("reserved_until").and_then(|v| v.as_u64());
                for id in scope_ids(data, "request_ids") {
                    if let Some(request) = restored.get_mut(&id) {
                        request.ext.reserved_by = Some(operation.clone());
                        request.ext.reserved_until = until;
                        request.ext.released_at = None;
                    }
                }
            }
            "scope_once_spent" | "scope_once_released" => {
                let spent = entry.event_type == "scope_once_spent";
                let ids = scope_ids(data, "request_ids");
                let ids = if ids.is_empty() { scope_ids(data, "request_id") } else { ids };
                for id in ids {
                    if let Some(request) = restored.get_mut(&id) {
                        if spent {
                            request.ext.spent_at = Some(at);
                        } else {
                            request.ext.released_at = Some(at);
                        }
                    }
                }
            }
            "scope_withdrawn" => {
                // The asker abandoned the ask. It is not pending, not a refusal anyone ruled,
                // and never a one-time approval: the row is dropped and the id stays dead.
                if let Some(id) = scope_text(data, "request_id") {
                    restored.remove(&id);
                    withdrawn.insert(id);
                }
            }
            "scope_revoked" => {
                let Some(id) = scope_text(data, "request_id") else {
                    continue;
                };
                if let Some(request) = restored.get_mut(&id) {
                    request.revoked = Some(ScopeRevocation {
                        at,
                        by: scope_text(data, "revoked_by").unwrap_or_else(|| "operator".into()),
                        reason: scope_text(data, "reason")
                            .or_else(|| scope_text(data, "decision_reason"))
                            .unwrap_or_default(),
                    });
                }
            }
            _ => {}
        }
    }
    ScopeReplay {
        requests: restored
            .into_iter()
            .filter(|(id, request)| request.expires_at > now && !withdrawn.contains(id))
            .collect(),
        grants_not_restored,
        ok: true,
    }
}

/// The disposition projector's cursor row name (inbox.db `projection_cursors`).
/// Lives here rather than in handler.rs because the cursor is initialized at
/// state OPEN — `ServerState::open` — not at the worker's first pass.
pub(crate) const DISPOSITION_PROJECTION_CURSOR: &str = "disposition";

/// How long an undecided scope request stays askable. Twenty-four hours clears the measured
/// 8h39m mesh round trip plus an operator's day (#956); an unanswered request still grants
/// nothing, it only leaves the witnessed question open long enough to be answered.
pub const SCOPE_REQUEST_TTL_SECS: u64 = 24 * 3600;
/// The default life of a session grant. This stays shorter on purpose: permission to do the
/// work, unlike the question asking for it, must not become a standing exception by inattention.
pub const SCOPE_GRANT_TTL_SECS: u64 = 8 * 3600;

/// THE ASYMMETRY, stated once so neither half drifts (dp, 2026-08-01; amended 2026-08-14):
///
/// | direction           | where it lives                      | survives restart |
/// |---------------------|-------------------------------------|------------------|
/// | TIGHTENING          | vault (`instance_overlays`)         | **yes**          |
/// | LIVE loosening      | memory (`instance_grants`,          | **no**           |
/// |                     |  granted `scope_requests`)          |                  |
/// | scope asks, refusals| memory + chain replay (#1233)       | **until expiry** |
/// | and ONE-TIME        |                                     |                  |
/// | approvals           |                                     |                  |
/// | EXPIRING loosening  | vault (`policy/expiring-grants`)    | **until expiry** |
/// |                     |  + memory (`instance_grants`)       |                  |
/// | STANDING loosening  | vault (`scope`/`standing` document) | **yes**          |
///
/// EXPIRING (dp, 2026-10-28, #1306 option 2): an operator's per-member preset loosening that carries
/// an `expires_at` is restored after a restart until that second, because a deploy restarts the
/// daemon every few hours and was revoking it early. It can't become permanent by inattention: its
/// end is the operator's own bound. A loosening with no expiry is still LIVE (memory-only).
///
/// The first two rows are the 2026-08-01 doctrine and are unchanged: a RESTRICTION has to be
/// durable — a member restricted for cause must not be freed by a reboot — and a LIVE
/// permission has to be ephemeral, with the daemon restarting as the backstop that guarantees
/// a grant nobody remembers to revoke dies on its own.
///
/// AMENDED 2026-09-15 (dp: "i want to be able to revoke a live grant, right now i can only
/// revoke standing ones"). The restart backstop is a FLOOR on how long a live grant can
/// outlive its need, not a ceiling: until now the only ways to end one early were to wait out
/// its 8 h window or to make it standing and revoke that — a widening performed in order to
/// narrow. `POST /api/scope/revoke` withdraws a live grant directly, witnessed as
/// `scope_revoked` and reported to the member. The row is marked, not deleted, so the member
/// reads `revoked` rather than inferring an expiry. What is unchanged is the direction of the
/// asymmetry: the live channel still cannot be made durable by anything but the standing one.
///
/// The third row was added on dp's explicit ruling (2026-08-14, Sprint F R1 "the real fix"):
/// standing member scope needs a daemon surface, or the only durable widening is a
/// member-writable `identity.json` the certified-replica logic rightly refuses. A STANDING
/// permission is durable ON PURPOSE — but it trades the restart backstop for four explicit
/// controls: operator-only mutation (the challenge-signed HTTP surface; no MCP tool), an
/// honoured `expires_at`, a first-class witnessed revoke, and a monotonic `generation` so a
/// consumer can tell WHICH policy a copy is. See `server::standing_scope`.
///
/// None of the three lives in an external plaintext file. Both durable rows are vault↔memory:
/// written into the encrypted vault and read back at startup, never to a plaintext config on
/// disk that could be edited around the gate — which is the hole `#133` recorded, where
/// widening a member's authority was a `json.dump` nobody had to ask permission for.
pub const POLICY_SCOPE_ASYMMETRY: () = ();

/// How much chain the escalation replay scans at startup.
///
/// Bounded on purpose: escalations live at most `DEFAULT_TTL_SECS` (1h) plus a claim window, so
/// anything older than a few thousand entries is terminal by time and cannot be ruled. Scanning
/// the whole chain (96 MB here) to rebuild an hour of state would make every daemon start pay
/// for all of history.
const ESCALATION_REPLAY_SCAN: u64 = 5_000;

/// The mutable core state passed to every request handler.
pub struct ServerState {
    /// Last accepted runtime reports from callers that connected to this daemon.
    ///
    /// These are A1 self-reports, not artifact attestation: a caller can assert a plugin id
    /// and a capability. Omission intentionally preserves an earlier report because ordinary
    /// clients do not carry gate metadata, so this map is historical within one daemon run:
    /// it has no freshness/session/build binding and cannot prove what is loaded now. It still
    /// answers a narrower question the daemon's build id cannot — whether a caller ever said
    /// it understood a newly served field. #481 remains the integrity boundary for proving
    /// which installed bytes made that report.
    pub gate_capabilities: Arc<crate::server::published::GateCapabilities>,
    /// Member → wall-clock time its current seat-config finding was FIRST observed.
    ///
    /// The edge, not the level. A stateless check can only ever report "miswired again" on every
    /// pass, which makes the chain a function of the poll interval, and it can never report the
    /// close — so drift has no duration and a fixed one is indistinguishable from an unexamined
    /// one (GPT review of #898, finding 3).
    ///
    /// DERIVED FROM THE CHAIN, REBUILT AT OPEN. It stays observation bookkeeping rather than
    /// vault authority — the chain already records both edges, so it is the source, and a second
    /// durable copy could drift from it. But it must be RECONSTRUCTED, not started empty.
    ///
    /// An earlier version of this comment said losing the map on restart "re-opens the finding,
    /// which is the safe direction". That was wrong, and wrong in the unsafe direction: the pass
    /// that opens a finding also repairs the artifact, so after a restart the next pass sees a
    /// clean file, has no memory of anything open, and writes no resolution. Nothing re-opens.
    /// The chain is simply left asserting a finding that is permanently open, for drift that was
    /// fixed before the restart (GPT blocker on #898).
    ///
    /// Keyed by member, but the VALUE carries the finding's fingerprint (#971): two distinct
    /// findings on one member are two events, and a map that only knew the member folded the
    /// second into the first.
    pub config_findings_open: HashMap<String, crate::server::seat_config::OpenConfigFinding>,
    /// Gate path → the integrity finding open against it (`gate_watch`). Rebuilt from the chain
    /// at startup for the same reason as `config_findings_open`: a restart that forgot an open
    /// finding would re-witness it, and lose the duration of its eventual resolution.
    pub gate_findings_open: HashMap<String, crate::server::gate_watch::OpenGateFinding>,
    /// Members whose own wired gate files all verified on the last `gate_watch` pass (#1782).
    /// This is the agents screen's "known harness" list (dp, 2026-12-02: if it is wired, it
    /// is known). RAM-only: empty until the first pass, which runs at startup, and empty
    /// again whenever the gate set cannot be established.
    pub gate_wired_verified: Vec<String>,
    /// Member → the projection digest it PRESENTED on its last connect, against what the vault
    /// expected at that moment (#944 liveness). RAM-only and rebuilt by the next connect: a
    /// seat that has not connected since the restart has no liveness claim, which is the truth.
    pub seat_live: HashMap<String, crate::server::seat_config::LiveProjection>,
    /// In-scope work awaiting attestation, keyed by (plugin_id, role_lct) → (allows, denies).
    ///
    /// WHY THIS EXISTS. Trust could only be earned two ways — be denied and comply, or be
    /// adjudicated by a peer — so a member doing quiet, in-scope, competent work was
    /// literally unmeasurable. On 2026-07-26 kimi-code/member had 2,214 actions at 99.5%
    /// success and read `unmeasured`, while the same agent's interactive-dev grain read
    /// `high` off 40 actions and 25 complied-with denials. The system measured how a member
    /// behaved when caught, not whether it did good work.
    ///
    /// Every ALLOW is the gate — NOT the actor — asserting "this was inside your grant".
    /// That is exactly the not-self-reported evidence the design asks for, and all 17,649 of
    /// them were being discarded because they arrived bundled with the self-reported "it
    /// worked". These counters separate the two claims so the trustworthy half can count.
    ///
    /// In memory on purpose: a restart forfeits at most one partial window, and persisting
    /// a tally would make the ATTESTATION rather than the chain the source of truth.
    pub scope_tally: std::collections::HashMap<(String, String), (u64, u64)>,
    pub vault: Vault,
    pub sessions: crate::server::published::Sessions,
    /// The dry-run session lookup returns a real bearer id for a claimed member/host pair,
    /// so it is admitted only when the HTTP listener is loopback. Off-host ownership is #824.
    pub allow_connect_dry_run: bool,
    /// #1773 gap 3: refuse every session acquisition that arrives over TCP (`serve
    /// --refuse-tcp-sessions`). Over TCP a caller is named only by the member it asserts, so
    /// any local process could take any member's session; with this set, a session is had
    /// only over the unix socket, where the kernel names the caller. Off by default: a machine
    /// turns it on once its clients reach the socket.
    pub refuse_tcp_sessions: bool,
    pub actions: HashMap<Uuid, InFlightAction>,
    /// BEHIND AN `Arc` SO A HEAVY READ NEED NOT HOLD THE GLOBAL STATE LOCK.
    ///
    /// The store already locks internally (`conn: Mutex<Connection>`) and is `Send + Sync`, so
    /// holding `state.lock()` across a chain read bought nothing but contention. It cost a
    /// great deal: `/api/governance/ledger` takes 8–15s against the live chain, and it held
    /// this lock for all of it, so every other caller queued behind a UI panel.
    ///
    /// Measured on CBP 2026-08-16, with the dashboard open vs closed:
    ///   `hestia_connect`  3.3–7.0s  ->  0.001s
    /// That is not a latency nuisance. The plugin gate's witness budget is 1.5s and its
    /// escalation round trip is barely more, so while the governance screen was open the gate
    /// could neither witness a refusal nor open an escalation — and the harness kills a hook
    /// at 5s, which the hook's own comments note FAILS OPEN. The governance dashboard was
    /// disabling governance enforcement for every member, silently, while being read.
    ///
    /// The `len()` doc-comment below already diagnosed this exact shape for a different
    /// caller. This is the same lesson applied to the field itself: shared ownership, so the
    /// expensive work happens with the state lock released.
    ///
    /// The disposition projector relies on the same ownership boundary: it clones
    /// this handle while holding `SharedState`, then pages the chain after releasing
    /// that outer lock. The store's internal `Mutex<Connection>` remains the sole
    /// serialization point, and existing field reads dereference transparently.
    pub chain_store: Arc<SqliteChainStore>,
    /// One-gate stage A: the committed decision rows per `(member, action_id)` and the one row
    /// whose charge was applied — exactly one, whatever writes the rows and in whatever order.
    /// Rebuilt at startup. See `decision_witness::DecisionLedger`.
    pub decision_ledger: super::decision_witness::DecisionLedger,
    /// The first witnessed verdict per (member, act, decision, rule): how an identical act is
    /// answered by reference (`feedback.repeat_of`). Rebuilt from the chain at startup. See
    /// `verdict_feedback::RepeatIndex`.
    pub repeat_index: super::verdict_feedback::RepeatIndex,
    pub trust_store: TrustStore,
    /// Durable inbound mailbox (entity-edge inbox): still-sealed notices parked
    /// by `hestia_notify {defer: true}` before the hub is ACKed, drained by
    /// `hestia_inbox`. Encrypted at rest under the same storage key as the
    /// witness chain, in its own file (queue ≠ ledger — two persistences).
    /// Shared for the same reason as `chain_store`: the projector's obligations
    /// and cursor live here.
    pub inbox_store: Arc<crate::storage::SqliteInboxStore>,
    /// The legacy sovereign anchor string — witness-chain authorship + member-label
    /// derivation still key on this verbatim. See `sovereign` for the LCT identity.
    pub sovereign_lct: String,
    /// The constellation sovereign as a first-class, vault-persisted LCT (durable
    /// key-derived identity, sealed keypair). The society that mints the roles, with
    /// presence of its own. `sovereign.lct_id()` is its canonical id. See `sovereign`.
    pub sovereign: crate::sovereign::Sovereign,
    /// Phase-1 audit-first mirror: the published constellation roles as first-class
    /// `web4_core::RoleEntity` LCT entities (additive + read-only — law evaluation
    /// still uses the string-keyed `role_policy_engines` fold). See `role_registry`.
    pub role_registry: web4_core::RoleRegistry,
    /// Custodial member LCTs (the third registry consumer), `plugin_id → Lct`.
    /// Minted on a member's first connect, vault-persisted, each carrying a
    /// verifiable legacy alias to its `member_lct` label. See `member_registry`.
    pub member_registry: crate::member_registry::MemberRegistry,
    pub shared_context: serde_json::Map<String, serde_json::Value>,
    pub policy_engine: crate::server::published::Watched<crate::policy::PolicyEngine>,
    /// Per-constellation-role policy engines (#403 role-scoped law), built from
    /// the vault's `role_overlays`. A session's declared role selects its engine;
    /// its verdict is folded into `policy_engine` by strictest-wins in
    /// `query_policy`, so a role can only tighten the base, never loosen it.
    pub role_policy_engines: crate::server::published::Watched<HashMap<String, crate::policy::PolicyEngine>>,
    /// Per-`(instance, role)` policy engines (the finest grain), keyed by
    /// `(plugin_id, role)`. Selected AFTER the role engine and folded strictest-
    /// wins in the gate, so a specific orchestrator can only tighten its role's
    /// law, never loosen it. Built from the vault's `instance_overlays`.
    pub instance_policy_engines: crate::server::published::Watched<HashMap<(String, String), crate::policy::PolicyEngine>>,
    /// OPERATOR GRANTS — per-`(plugin_id, role)`, and the ONLY input in the whole fold that
    /// may LOOSEN (dp, 2026-08-01).
    ///
    /// Every other input tightens by construction: role overlay, instance overlay and hub law
    /// all fold strictest-wins, so law can only get stricter as it gets more specific. That
    /// invariant is load-bearing and is NOT relaxed here — this is a separate, narrower channel
    /// that sits outside the fold, and three properties are what make it safe to have at all:
    ///
    /// 1. **Memory only.** Never serialized, never written to the vault file. A grant cannot
    ///    outlive the daemon, so the blast radius of forgetting to revoke one is bounded by the
    ///    next restart. Ephemerality is the safety property here — the exact inverse of the
    ///    escalation store, where persistence is the safety property, because a human RULING
    ///    must survive a deploy while a standing GRANT must not.
    /// 2. **Operator-set only.** Reachable through the operator-gated HTTP surface
    ///    (challenge-signed session) and deliberately NOT exposed as an MCP tool. An agent
    ///    cannot change its own policy or another agent's. `no_mcp_tool_can_set_an_operator_grant`
    ///    asserts this rather than leaving it to nobody having written the tool yet.
    /// 3. **Readable by the subject.** An agent can always ask what it is operating under via
    ///    `hestia_operating_law`, which reports the grant and who made it. A loosening the
    ///    subject cannot see is a trapdoor; one it can see is a disclosed exception.
    ///
    /// Society baseline is NOT this. The baseline lives in society law and moves only by
    /// amendment — a grant is a scoped exception to it, never an edit of it.
    pub instance_grants: crate::server::published::Watched<HashMap<(String, String), InstanceGrant>>,
    /// Scope requests and the operator's answers, keyed by request id. See `ScopeRequest`.
    ///
    /// Memory-only for the same reason `instance_grants` is: this widens reach, so it must
    /// expire on its own. It is the ANSWER to the deny text that has been telling members to
    /// "request it" since before there was anywhere to send the request.
    ///
    /// Deliberately keyed by id and not by `(plugin, path)`: the record of an ASK that was
    /// refused is as much of the account as the record of one that was granted, and a map
    /// keyed by target would let a re-ask overwrite a refusal.
    pub scope_requests: crate::server::published::Watched<HashMap<String, ScopeRequest>>,
    /// Scope refusals the gate recorded (see `GateRefusal`), keyed by refusal id. Not published:
    /// nothing reads them but `hestia_scope_escalate`.
    pub gate_refusals: HashMap<String, GateRefusal>,
    /// Governance-write refusals the claim door recorded (see `GovernanceRefusal`), keyed by
    /// refusal id. Not published: nothing reads them but `hestia_gate_escalation_escalate`.
    pub governance_refusals: HashMap<String, GovernanceRefusal>,
    /// STANDING scope grants — the third row of `POLICY_SCOPE_ASYMMETRY`: durable,
    /// operator-decided, vault-persisted (`scope`/`standing` document), generation-counted.
    /// Loaded at startup, written back through `persist_standing_scope` on every operator
    /// decision. Mutated ONLY from the operator-gated HTTP surface; no MCP tool reaches it
    /// (`no_mcp_tool_can_mutate_standing_scope`). See `server::standing_scope`.
    pub standing_scope: crate::server::published::Watched<crate::server::standing_scope::StandingScopeStore>,
    /// Ids the operator has retired on THIS seat: no longer parties, their standing grants
    /// revoked in the same commit, hidden from the default agent view. Rebuilt from the vault
    /// at load like `member_registry`. Never deletion -- see `server::retirement`.
    pub retired_members: crate::server::retirement::RetirementStore,
    /// What was found where the standing authority should be, at launch. Set once during
    /// construction and served beside the envelope so an unmigrated society is legible
    /// rather than silently empty.
    pub authority_status: crate::server::published::Watched<crate::server::standing_scope::AuthorityStatus>,
    /// The most recent proof that the runtime projection still equals the vault. `None`
    /// until the first verification runs, which is itself information: it means no
    /// verification has happened yet, not that everything is fine.
    pub standing_projection_audit: crate::server::published::Watched<Option<crate::server::standing_scope::ProjectionAudit>>,
    /// TRUE while the in-memory standing store is TIGHTER than the persisted vault copy —
    /// set when a revoke's vault write fails after the row was already removed from memory
    /// (memory keeps the tighter state on purpose). While set, the revoke surface accepts a
    /// retry for a row memory no longer holds and re-persists the current state, instead of
    /// 404ing the operator out of the promised recovery (GPT review of #431, blocker 2).
    /// Never persisted: a restart reloads the vault copy, at which point memory and vault
    /// agree again (the grant resurrects, visibly, and a fresh revoke takes the normal path).
    pub standing_scope_dirty: bool,
    /// TEST SEAMS for the two-phase witness arms that no external injection can time: a chain
    /// append that fails for the named event types only (so an intent lands and its success row
    /// does not), and a `persist_standing_scope` that fails (the memory-first rollback's vault
    /// write). Compiled out of the daemon.
    /// Witness budget for refusals of UNATTRIBUTED would-be arbiters (#991): `(window start,
    /// rows written in the window, refusals not written since the last row)`. The caller is
    /// nobody the daemon can name, so nothing else bounds how many chain rows it can cause.
    pub unattributed_arbiter_refusals: (u64, u32, u64),
    #[cfg(test)]
    pub chain_fault_on: std::collections::HashSet<String>,
    #[cfg(test)]
    pub vault_fault_on_persist: bool,
    /// Moves on every policy republish (`server::published`).
    pub publication_version: u64,
    /// The vault policy-list generation the current publication was built from.
    published_lists_gen: u64,
    /// Transport bindings (#1030): which hub identity carries each member's routed acts,
    /// and where the answer belongs. Operator-written through `commit_transport_bindings`,
    /// vault-persisted, read by `member_notify` at enqueue and by the egress plane.
    pub transport_bindings: crate::server::transport_binding::TransportBindingStore,
    /// Channel bindings (#1344): where each member's `hestia_channel_send` to a channel goes.
    /// Operator-written through `commit_channel_bindings`, vault-persisted.
    pub channel_bindings: crate::server::channel::ChannelBindingStore,
    /// Hub-law gate (consolidation, 2026-07-10): the third fold input.
    /// `None` = no law file at `$HESTIA_HOME/law/hub-law.yaml` (no-op);
    /// `Some(Invalid)` fails closed. See `policy::law_gate`.
    pub law_gate: crate::server::published::Watched<Option<Arc<crate::policy::LawGate>>>,
    /// Plugin IDs that self-declared as synthetic (test harnesses,
    /// fuzzers, etc.). Excluded from operator-facing aggregations by
    /// default. Enclosed in the vault (document `presence`/`synthetic`).
    pub synthetic_plugins: HashSet<String>,
    pub home: PathBuf,
    /// Structural per-sender flood guard on the member mesh (Kimi review
    /// 2026-07-24, Finding 2): `member_notify` is law-gateable but default-allow
    /// on a permissive base, so the daemon itself bounds wake volume. This is
    /// not trust law — it is plumbing that keeps a runaway sender from evicting
    /// queued notices (drop-oldest cap) or spinning another member's auto-fire.
    pub member_notify_limiter: crate::policy::RateLimiter,
    /// Single-use OID4VCI `c_nonce`s issued but not yet redeemed.
    pub vci_nonces: HashSet<String>,
    /// Operator-surface auth (RWOA W/O): issued challenges (anti-replay) and
    /// established operator sessions. See `server::operator_auth`.
    pub operator_challenges: crate::server::operator_auth::ChallengeStore,
    pub operator_sessions: crate::server::operator_auth::SessionStore,
    /// Pending human-approval escalations for writes to the governance surface (stage 2 of
    /// dp's 2026-07-29 ruling). In-memory ON PURPOSE: a restart drops them, and every
    /// escalation in flight then reads Expired, which is a deny. Persisting them would let a
    /// write survive a restart nobody witnessed.
    pub gate_escalations: crate::server::gate_escalation::EscalationStore,
}

/// Unix seconds now — the single clock for operator challenge/session TTLs.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Lexically normalise a scope path so that a grant and a check agree on what "the same file"
/// means, without touching the filesystem.
///
/// Collapses repeated separators, drops `.`, and resolves `..` against the accumulated prefix.
/// Purely textual: it does NOT resolve symlinks and does not stat anything, because the daemon
/// records the grant while the plugin gate enforces it, and the two may not even see the same
/// mount. What this buys is that `/a//b/../b/c` and `/a/b/c` cannot become two different grants
/// — which would let a member hold a grant it cannot use, or an operator revoke one that stays
/// live under another spelling.
///
/// A `..` that would escape the root is dropped rather than kept, so no normalised path can
/// climb above `/`.
pub fn normalize_scope_path(path: &str) -> String {
    let p = path.trim();
    let mut out: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    let joined = out.join("/");
    if p.starts_with('/') {
        format!("/{joined}")
    } else {
        joined
    }
}

/// The "path" of a scope request for an act whose reach the gate could NOT ENUMERATE (dp,
/// 2026-10-10, #1232 narrowed): #1274's sentinel (`gate_escalation::UNPRICEABLE_PREFIX` +
/// `unenumerated` | `overflow`), keyed on the act by `#` and the first 16 hex of its complete-act
/// digest — `hestia:unpriceable:unenumerated#0123456789abcdef`. Nothing an expansion produces is
/// modelled any more, so a command whose reach depends on one names no path at all; the gate asks
/// for THE ACT instead. Such a request can be granted ONCE (that act, exactly) or refused —
/// never for a session or standing, because there is no path a grant could name. Returns the
/// canonical spelling, or `None` for anything else (a real path is `normalize_scope_path`'s).
pub fn unpriceable_scope_path(raw: &str) -> Option<String> {
    let t = raw.trim();
    let rest = t.strip_prefix(crate::server::gate_escalation::UNPRICEABLE_PREFIX)?;
    let (class, key) = rest.split_once('#')?;
    if !matches!(class, "unenumerated" | "overflow") {
        return None;
    }
    if key.len() != 16 || !key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    Some(t.to_string())
}

/// Whether a scope request's path is an UNENUMERATED act (see `unpriceable_scope_path`).
pub fn is_unpriceable_scope_path(path: &str) -> bool {
    unpriceable_scope_path(path).is_some()
}

/// The ruling KINDS a pending scope request can take: `once` (this act, exactly), `session`
/// (memory-only, expires), `standing` (vault), `refuse`.
pub const SCOPE_DECISION_KINDS: [&str; 4] = ["once", "session", "standing", "refuse"];

/// Which kind a decide body asks for. A refusal is `refuse` whatever else it carries; the
/// decide endpoint rejects the malformed combinations (once+standing, a standing refusal) on
/// their own terms before this matters.
pub fn scope_decision_kind(granted: bool, once: bool, standing: bool) -> &'static str {
    match (granted, once, standing) {
        (false, _, _) => "refuse",
        (true, true, _) => "once",
        (true, false, true) => "standing",
        (true, false, false) => "session",
    }
}

/// THE decisions a pending scope request accepts (#1287 part 2) — the one source both the decide
/// endpoint's refusal and every operator surface's offer read, so the UI cannot offer a ruling
/// the endpoint then refuses after the click.
///
/// * `once` only when the request carries the gate's complete-act authorization digest. A
///   display act alone is not a binding; a member-filed ask names neither.
/// * `session` and `standing` only when the request names a PATH: an act whose reach the gate
///   could not enumerate (`is_unpriceable_scope_path`, #1232) names none a grant could reach.
/// * `refuse` always.
///
/// Order is `SCOPE_DECISION_KINDS` order, so surfaces can render it as given.
pub fn scope_allowed_decisions(path: &str, gate_act: bool) -> Vec<&'static str> {
    let enumerable = !is_unpriceable_scope_path(path);
    SCOPE_DECISION_KINDS
        .into_iter()
        .filter(|k| match *k {
            "once" => gate_act,
            "session" | "standing" => enumerable,
            _ => true,
        })
        .collect()
}

/// How long a peer-routed scope request waits for a NOT-SAME peer before it ESCALATES to the
/// operator (dp, 2026-10-13: "escalate to me after a timeout"). On 10-13 every gate-opened
/// request invited peers (codex, kimi-code), none ruled, and requests sat 8 h unseen. Default
/// 30 min; `HESTIA_SCOPE_PEER_WINDOW_SECS` overrides it.
pub const SCOPE_PEER_WINDOW_SECS_DEFAULT: u64 = 1800;

pub fn scope_peer_window_secs() -> u64 {
    std::env::var("HESTIA_SCOPE_PEER_WINDOW_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(SCOPE_PEER_WINDOW_SECS_DEFAULT)
}

/// Who a pending scope request is waiting on, and whether its peer window has lapsed.
/// Authority does not change: peers may still decide after the window, and the operator could
/// always override. What changes is whose queue it is in -- after the window it is the
/// operator's, and the surfaces show it as awaiting the operator.
/// Returns `("peer", false)` inside the window, `("operator", true)` once it has lapsed, and
/// `("operator", false)` for a request no peer was invited to (it was always the operator's).
pub fn scope_decided_by(gate_opened: bool, invited_peers: usize, requested_at: u64, now: u64,
                        window_secs: u64) -> (&'static str, bool) {
    if !(gate_opened && invited_peers > 0) {
        return ("operator", false);
    }
    if now.saturating_sub(requested_at) >= window_secs {
        ("operator", true)
    } else {
        ("peer", false)
    }
}

/// A `path:` scope grant MUST be stored absolute (#722). A relative grant renders in the seat's
/// grant set — e.g. `path:home/dp/ai-workspace` with no leading slash — but can never match a
/// resolved absolute candidate under #597 prefix containment (`_within_path_grant`/`_scope_parts`),
/// so it is dead weight: the seat reads a workspace-wide grant it does not actually hold.
///
/// `normalize_scope_path` is deliberately LEXICAL and cannot safely absolutise — the daemon RECORDS
/// the grant while the plugin gate ENFORCES it, and the two may not even share a mount (see its
/// doc). So admission REJECTS a relative path, naming it, rather than guessing an absolute one
/// against the daemon's own workspace (which could mint a grant for a path the seat cannot reach).
/// This is #722 ask #1, the "refuse with a message that names the grant" arm.
pub fn require_absolute_grant_path(path: &str) -> Result<(), String> {
    if path.starts_with('/') {
        Ok(())
    } else {
        Err(format!(
            "scope grant path must be absolute; got '{path}'. A relative path grant renders in the \
             grant set but can never match a resolved path under #597 prefix containment, so the \
             seat would read a workspace-wide grant it does not hold (#722). Re-issue with a \
             leading slash."
        ))
    }
}

/// A durable scope widening that failed part-way, named by WHAT IS TRUE AFTERWARDS.
///
/// The variants are the point. Each says exactly what the chain holds and what the store
/// holds, so an HTTP surface can report the real state instead of a generic 500 that leaves
/// the operator guessing which half landed — and so the one genuinely dangerous case
/// (`LiveButUnconfirmed`) is distinguishable from the two benign ones.
#[derive(Debug)]
pub enum StandingGrantFailure {
    /// Nothing happened. No record, no grant.
    IntentNotWitnessed(anyhow::Error),
    /// The intent is on the chain; the store is untouched. No `scope_granted` exists, so no
    /// reader can conclude the member holds this reach. Retryable.
    NotCommitted {
        intent_hash: String,
        err: anyhow::Error,
    },
    /// The grant IS LIVE and durable, but the success record could not be appended. The intent
    /// is on the chain, so the widening is not unrecorded — it is UNDER-recorded. This is the
    /// variant a caller must surface loudly rather than retry: retrying would commit a second
    /// identical grant (harmless — `add` replaces) but would not undo the missing record.
    LiveButUnconfirmed {
        intent_hash: String,
        err: anyhow::Error,
    },
}

fn warm_configured_members(
    vault: &mut Vault,
    registry: &mut crate::member_registry::MemberRegistry,
    synthetic: &HashSet<String>,
    home: &Path,
    sovereign_lct_id: &str,
    sovereign_anchor: &str,
) {
    let seats = home.join("seats");
    let mut paths = match std::fs::read_dir(&seats) {
        Ok(entries) => entries.filter_map(|entry| entry.ok().map(|e| e.path())).collect::<Vec<_>>(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => {
            eprintln!("[hestia] WARNING: configured-member warm-up could not read {}: {e}", seats.display());
            Vec::new()
        }
    };
    paths.sort();
    let before = registry.len();
    for path in paths {
        if path.extension().and_then(|ext| ext.to_str()) != Some("env") {
            continue;
        }
        let Some(plugin_id) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if plugin_id.starts_with('_') {
            continue;
        }
        crate::member_registry::ensure_member(
            vault,
            registry,
            plugin_id,
            synthetic.contains(plugin_id),
            sovereign_lct_id,
            sovereign_anchor,
        );
    }
    let minted = registry.len().saturating_sub(before);
    if minted > 0 {
        eprintln!("[hestia] warmed {minted} configured member LCT(s) at startup (#423)");
    }
}

impl ServerState {
    /// Open all persistent stores rooted at `home` and prepare server state.
    /// `passphrase` is the vault passphrase — used to derive the storage key
    /// that seals the witness chain + trust files.
    pub fn open(mut vault: Vault, home: &Path, passphrase: &str) -> Result<Self> {
        use anyhow::Context as _;
        // Validate retirement authority before startup can mint identities or open mutation paths.
        let retired_members = crate::server::retirement::load(&vault)
            .context("loading retirement authority at startup; inspect and repair the vault record with the daemon stopped, then restart")?;
        let mut member_registry = crate::member_registry::load_members_checked(&vault)
            .context("loading member identity authority at startup; inspect and repair the named member record with the daemon stopped, then restart")?;
        // One stable storage key (Argon2 once) seals both the witness chain
        // (SQLCipher) and the trust files.
        let store_key = crate::storage::storage_key(home, passphrase)
            .map_err(|e| anyhow::anyhow!("deriving storage key: {e}"))?;
        let chain_store = Arc::new(SqliteChainStore::open(home.join("witness.db"), store_key)?);
        // The vault never reaches disk ahead of the chain rows that justify its writes (group
        // commit): every save first makes everything committed to the chain durable.
        {
            let durability = chain_store.durability().clone();
            vault.set_pre_save_barrier(Arc::new(move || {
                durability.flush_committed_blocking().map_err(|e| format!("{e:#}"))
            }));
        }
        let trust_store = TrustStore::open(home.join("trust"), store_key)?;
        // Durable cache: no trust file reaches disk ahead of the chain row it projects.
        {
            let durability = chain_store.durability().clone();
            trust_store.persister().set_pre_write_barrier(Arc::new(move || {
                durability.flush_committed_blocking().map_err(|e| format!("{e:#}"))
            }));
        }
        // TRUST IS A PROJECTION OF THE CHAIN (#1271). `since` is the projection EPOCH (fixed;
        // the decision ledger derives charges from the chain from there); `from` is where replay
        // starts — the cache's checkpoint only where its manifest verifies against the files,
        // else the epoch (see `TrustStore::recover`).
        let (trust_projection_since, trust_projection_from) = trust_store.recover(chain_store.len()?)?;
        let inbox_store = crate::storage::SqliteInboxStore::open(home.join("inbox.db"), store_key)?;
        // Durable reads: inbox rows carry chain hashes; no inbox write reaches disk ahead of them.
        {
            let durability = chain_store.durability().clone();
            inbox_store.set_pre_write_barrier(Arc::new(move || {
                durability.flush_committed_blocking().map_err(|e| format!("{e:#}"))
            }));
        }
        chain_store.durability().flush_committed_blocking()?;
        inbox_store.reconcile_member_notice_lease_intents(&chain_store)?;
        // The disposition projection cursor is initialized HERE — synchronously,
        // at state open, before any ruling surface is reachable (revised #480
        // review, blocker 2). The r3 shape initialized it lazily on the worker's
        // first pass, which had a loss window: cursor not yet written + a ruling
        // lands + its fast-path ensure fails = the later cold start jumps to the
        // new tail and permanently skips that ruling. With the watermark written
        // at open, no ruling can ever land before the cursor exists. Cold start
        // still means THE TAIL (history is not backfilled implicitly); on any
        // daemon that already ran once, the row exists and this is a no-op read.
        if inbox_store
            .projection_cursor(DISPOSITION_PROJECTION_CURSOR)?
            .is_none()
        {
            let tail = chain_store.len()?;
            inbox_store.set_projection_cursor(DISPOSITION_PROJECTION_CURSOR, tail)?;
        }
        let sovereign_lct = "lct:web4:hestia:sovereign:phase1-placeholder".to_string();
        // The sovereign as a first-class, vault-persisted LCT — the society that
        // mints the roles now has durable presence of its own (id stable across
        // restarts, keypair sealed). `anchor` stays the legacy string, so member
        // labels + witness-chain authorship keyed on `sovereign_lct` are unchanged.
        let sovereign = crate::sovereign::Sovereign::load_or_mint(&mut vault, &sovereign_lct);
        eprintln!(
            "[hestia] sovereign LCT {} (self-issued bootstrap, placeholder strength)",
            sovereign.lct_id()
        );
        // B2 (#339): the Society key witnesses the chain. On an empty or already-signed chain,
        // every row appended from here on is signed in its own insert transaction, and rows
        // appended "as the sovereign" name the real key-derived LCT (the anchor string above is
        // recorded as its alias). A LEGACY chain (unsigned rows, no signing evidence) is left
        // unsigned: activating it is the separate, operator-signed act in
        // `server::chain_activation` (#1322 review), never a side effect of startup. A chain
        // that is already signed and a key that cannot be
        // recovered is a refusal to start: the alternative is a daemon whose every append
        // fails, or a silent downgrade.
        match crate::sovereign::Sovereign::chain_witness_signer(&vault) {
            Ok(signer) if signer.witness_lct() == sovereign.lct_id() => {
                if chain_store.install_witness_signer(Arc::new(signer))?
                    == crate::storage::WitnessInstall::LegacyDeferred
                {
                    eprintln!(
                        "[hestia] WARNING: witness chain is LEGACY UNSIGNED ({} rows, no signing \
                         boundary); chain signing is NOT activated and rows this boot are \
                         UNSIGNED. Activation is an explicit, irreversible operator act \
                         (#339/#1322): `hestia chain-signing status` reports what it would do, \
                         `hestia chain-signing activate` does it. Take a verified backup first.",
                        chain_store.len()?
                    );
                }
            }
            other => {
                let why = match other {
                    Ok(signer) => format!(
                        "persisted witness LCT {} is not the loaded sovereign {}",
                        signer.witness_lct(),
                        sovereign.lct_id()
                    ),
                    Err(e) => format!("{e:#}"),
                };
                if let Some(from) = chain_store.signed_from()? {
                    anyhow::bail!(
                        "witness chain is signed from position {from} but the chain witness key \
                         is unavailable ({why}); refusing to start rather than downgrade"
                    );
                }
                eprintln!("[hestia] WARNING: witness chain rows will be UNSIGNED this boot: {why}");
            }
        }
        // Phase-1 mirror: the constellation roles as Role LCT entities, with
        // VAULT-STABLE identities (same LCT across restarts; secrets sealed).
        let role_registry = crate::role_registry::load_or_mint_registry(
            &mut vault,
            &sovereign_lct,
            &sovereign.lct_id(),
        );
        // Resolve the active policy from the vault. Falls back to the
        // safety preset if the vault's named preset isn't built-in.
        let policy_config = vault
            .policy()
            .resolve()
            .unwrap_or_else(|| crate::policy::get_preset("safety").unwrap().config);
        let policy_engine = crate::policy::PolicyEngine::new(policy_config);
        // Per-role overlay engines (#403). Empty unless the vault declares
        // `role_overlays`; each is folded strictest-wins into the base.
        let role_policy_engines = vault
            .policy()
            .role_configs()
            .into_iter()
            .map(|(role, cfg)| (role, crate::policy::PolicyEngine::new(cfg)))
            .collect();
        let instance_policy_engines = vault
            .policy()
            .instance_configs()
            .into_iter()
            .map(|(key, cfg)| (key, crate::policy::PolicyEngine::new(cfg)))
            .collect();

        // Hub-law third input (machine-local copy; hub is the content
        // authority). Absent file => None; invalid file => fail-closed gate.
        let law_gate = crate::policy::LawGate::load(home);
        if let Some(g) = &law_gate {
            match g.law_sha256() {
                Some(h) => eprintln!("[hestia] hub law loaded (sha256 {h})"),
                None => eprintln!("[hestia] WARNING: hub law present but INVALID — failing closed"),
            }
        }

        // Synthetic-plugin set lives in the vault (migrating a legacy
        // synthetic.json). Absent doc = fresh install (empty set is correct);
        // a present-but-unparseable doc must abort startup — collapsing it to
        // an empty set would silently drop the synthetic exclusion in
        // `member_lct` and mint durable, derivation-valid member LCTs for
        // synthetic plugins.
        let synthetic_plugins: HashSet<String> = {
            use anyhow::Context;
            crate::vault::load_doc(&vault, "presence", "synthetic", "synthetic.json").context(
                "synthetic-plugin set unreadable — failing closed instead of treating it as empty",
            )?
        };
        // Pay every configured member's first-LCT mint here, before the first request can take
        // the state lock. Unknown future members still use ensure_member on first connect.
        warm_configured_members(
            &mut vault,
            &mut member_registry,
            &synthetic_plugins,
            home,
            &sovereign.lct_id(),
            &sovereign_lct,
        );

        // Standing scope grants (durable loosenings — POLICY_SCOPE_ASYMMETRY row 3).
        // Present-but-unparseable must abort startup like the synthetic set: collapsing a
        // corrupt store to empty would silently drop operator-made durable grants, and a
        // ruling that vanishes without a trace is the exact failure the escalation-replay
        // block above refuses. An ABSENT document is a fresh install and empty is correct.
        // ABSENT IS TWO STATES, AND ONLY ONE OF THEM IS "EMPTY IS CORRECT" (dp's ruling on
        // #715/#596, 2026-08-29: "society exists but generation is 0 because the feature
        // arrived later must not silently become deny-all"). A fresh install has no standing
        // document and no history, and empty is right. A society that has been acting since
        // before the standing-scope feature landed also has no document, and empty is a
        // 24-hour outage wearing the same face. The chain tells them apart: it is this
        // society's history, and a society that has acted has entries.
        let transport_bindings: crate::server::transport_binding::TransportBindingStore = {
            use anyhow::Context;
            crate::vault::load_doc(&vault, "transport", "bindings", "transport-bindings.json").context(
                "transport-binding store unreadable: failing closed rather than forwarding members' \
                 acts under carriers nobody bound",
            )?
        };
        let channel_bindings: crate::server::channel::ChannelBindingStore = {
            use anyhow::Context;
            crate::vault::load_doc(&vault, "channel", "bindings", "channel-bindings.json").context(
                "channel-binding store unreadable: failing closed rather than sending members' \
                 messages to recipients nobody bound",
            )?
        };
        // #1306: the expiring loosenings, restored only while live. Unreadable fails CLOSED the
        // other way from standing scope: an unreadable store restores NOTHING (no widening comes
        // back on a doubt) and the daemon still starts, because losing a loosening is the safe side.
        let restored_grants: HashMap<(String, String), InstanceGrant> = {
            let (ns, name, legacy) = EXPIRING_GRANTS_DOC;
            let rows: Vec<ExpiringGrantRow> = crate::vault::load_doc(&vault, ns, name, legacy).unwrap_or_else(|e| {
                tracing::warn!("expiring-grants store unreadable ({e:#}): no expiring loosening restored");
                Vec::new()
            });
            let now = crate::server::gate_escalation::now_secs();
            rows.into_iter()
                .filter(|r| r.grant.expires_at.is_some() && r.grant.is_live(now))
                .map(|r| {
                    // said, not silent (nomad on #1430): after a deploy a reader can see a loosening is live
                    tracing::info!(plugin_id = %r.plugin_id, role = %r.role, preset = %r.grant.preset,
                                   expires_at = ?r.grant.expires_at,
                                   "restored an expiring loosening from the vault (#1306)");
                    ((r.plugin_id, r.role), r.grant)
                })
                .collect()
        };
        let standing_doc_present = vault.get_document("scope", "standing").is_some();
        let standing_scope: crate::server::standing_scope::StandingScopeStore = {
            use anyhow::Context;
            crate::vault::load_doc(&vault, "scope", "standing", "standing-scope.json").context(
                "standing-scope store unreadable — failing closed instead of dropping \
                 operator-made durable grants",
            )?
        };
        let authority_status = if standing_doc_present {
            crate::server::standing_scope::AuthorityStatus::Loaded
        } else if chain_store.len().unwrap_or(0) > 0 {
            tracing::warn!(
                "standing-scope authority ABSENT on a society with history: the vault holds no \
                 scope/standing document, so every member's envelope is empty. This is a \
                 migration, not a fresh install. Grant scope or seed a floor through the \
                 operator surface; the daemon serves the state rather than hiding it."
            );
            crate::server::standing_scope::AuthorityStatus::MigrationRequired
        } else {
            crate::server::standing_scope::AuthorityStatus::Fresh
        };

        let mut st = Self {
            gate_capabilities: Arc::new(crate::server::published::GateCapabilities::default()),
            // REBUILT FROM THE CHAIN, not started empty. Starting empty loses the ability to
            // close any finding opened before this restart, because the pass that opened it
            // also repaired the artifact — so the next pass sees clean, has nothing to close,
            // and the chain keeps asserting an open finding forever.
            config_findings_open: crate::server::seat_config::rehydrate_open_findings(&chain_store),
            gate_findings_open: crate::server::gate_watch::rehydrate(&chain_store),
            gate_wired_verified: Vec::new(),
            seat_live: HashMap::new(),
            scope_tally: std::collections::HashMap::new(),
            vault,
            sessions: crate::server::published::Sessions::default(),
            // In-process/IPC handlers are local; the HTTP bind may narrow this before serving.
            allow_connect_dry_run: true,
            refuse_tcp_sessions: false,
            actions: HashMap::new(),
            // Rebuilt from the chain + settle record, so a late witness for an action from before
            // this restart finds its row and its charge state (one-gate stage A). Evaluated
            // before `chain_store` moves into the struct below.
            decision_ledger: super::decision_witness::rehydrate_from(
                &chain_store,
                &home.join(super::decision_witness::SETTLED_FILE),
                trust_projection_since,
            ),
            repeat_index: super::verdict_feedback::rehydrate(&chain_store),
            chain_store,
            trust_store,
            inbox_store: Arc::new(inbox_store),
            sovereign_lct,
            sovereign,
            role_registry,
            member_registry,
            retired_members,
            shared_context: serde_json::Map::new(),
            policy_engine: crate::server::published::Watched::new(policy_engine),
            role_policy_engines: crate::server::published::Watched::new(role_policy_engines),
            instance_policy_engines: crate::server::published::Watched::new(instance_policy_engines),
            // Empty at every startup EXCEPT for loosenings that carry an expiry (#1306): those
            // are restored from the vault until their own `expires_at`. A grant with no expiry
            // still does not survive a restart: restart is what ends a widening nobody revokes.
            // Escalations DO survive — see the rehydrate call after construction.
            instance_grants: crate::server::published::Watched::new(restored_grants),
            // Replaced below with the chain projection: pending asks, refusals and one-time
            // approvals survive restart inside their recorded windows. A row GRANTED as reach is
            // not restored: same reasoning, same lifetime, a widening dies with the daemon.
            scope_requests: crate::server::published::Watched::new(HashMap::new()),
            // Refusals are the deny's memory, not asks: they die with the daemon.
            gate_refusals: HashMap::new(),
            governance_refusals: HashMap::new(),
            // The deliberate exception (row 3): standing grants are durable and were just
            // loaded from the vault, so an operator's standing ruling survives the deploy.
            standing_scope: crate::server::published::Watched::new(standing_scope),
            authority_status: crate::server::published::Watched::new(authority_status),
            // No verification has run yet. Deliberately not a synthetic "matches: true":
            // construction agreeing with itself is not a proof, and claiming one here would
            // make the freshness timestamp lie from the first second.
            standing_projection_audit: crate::server::published::Watched::new(None),
            // Memory was just loaded FROM the vault, so the two agree by construction.
            standing_scope_dirty: false,
            unattributed_arbiter_refusals: (0, 0, 0),
            #[cfg(test)]
            chain_fault_on: std::collections::HashSet::new(),
            #[cfg(test)]
            vault_fault_on_persist: false,
            publication_version: 0,
            published_lists_gen: u64::MAX,
            transport_bindings,
            channel_bindings,
            law_gate: crate::server::published::Watched::new(law_gate.map(Arc::new)),
            synthetic_plugins,
            home: home.to_path_buf(),
            member_notify_limiter: crate::policy::RateLimiter::new(),
            vci_nonces: HashSet::new(),
            operator_challenges: crate::server::operator_auth::ChallengeStore::default(),
            operator_sessions: crate::server::operator_auth::SessionStore::default(),
            gate_escalations: Default::default(),
        };

        // REHYDRATE ESCALATIONS FROM THE CHAIN.
        //
        // Without this, a restart destroyed every pending escalation and every approval a human
        // had already granted. Measured 2026-08-01: dp approved a governance write, a deploy
        // restarted the daemon minutes later, and the ruling was gone — so the act of deploying
        // governance was what destroyed the governance. Under fail-closed with one gate, that is
        // a fleet stopped mid-approval with the approval lost.
        //
        // The chain is read NEWEST-first, so it is reversed: replay amends in arrival order and
        // applying a decision before the open it belongs to would drop it.
        let now = crate::server::gate_escalation::now_secs();
        // A FAILED replay read must not look like "there was nothing to restore". Under
        // `.unwrap_or_default()` a read error silently produced zero live escalations, and the
        // only log line fired when the count was NON-zero — so the failure case was the silent
        // one. That is the worst direction here: every in-flight approval an operator had already
        // granted would be gone, with the daemon reporting nothing at all.
        let mut window = match st.chain_store.read_recent(ESCALATION_REPLAY_SCAN) {
            Ok(w) => w,
            Err(e) => {
                eprintln!(
                    "[hestia] CRITICAL: escalation replay read FAILED ({e}) — live escalations \
                     were NOT restored. Any approval granted before this restart is lost and must \
                     be re-filed. This is not the same as there having been none."
                );
                tracing::error!("escalation replay chain read failed: {e}");
                Vec::new()
            }
        };
        window.reverse();
        let scope_replay = rehydrate_scope_requests(&st.chain_store, now);
        let restored_scope_count = scope_replay.requests.len();
        let live_ended = scope_replay.grants_not_restored;
        st.scope_requests = crate::server::published::Watched::new(scope_replay.requests);
        if scope_replay.ok {
            eprintln!(
                "[hestia] restored {restored_scope_count} scope request(s) from the chain \
                 (pending, refused, one-time); {live_ended} granted row(s) not restored: a live \
                 grant ends at restart and a standing grant is read from the vault"
            );
        } else {
            eprintln!(
                "[hestia] CRITICAL: scope request replay read FAILED — requests and unspent \
                 one-time approvals were NOT restored. This is not an empty history."
            );
        }
        let restored = st.gate_escalations.rehydrate(&window, now);
        // Log the zero too. "restored 0" and "did not look" are different facts, and only one of
        // them used to be visible.
        eprintln!("[hestia] restored {restored} live escalation(s) from the chain");
        let lifecycle_recovered = st.reconcile_member_lifecycle_witnesses()?;
        if lifecycle_recovered > 0 {
            eprintln!("[hestia] reconciled {lifecycle_recovered} member lifecycle outcome record(s)");
        }
        // Restore whatever the trust cache lost: replay from where it is current.
        match st.replay_trust_projection(trust_projection_from) {
            Ok(n) if n > 0 => eprintln!("[hestia] trust projection: replayed {n} row(s) from {trust_projection_from}"),
            Ok(_) => {}
            Err(e) => tracing::error!("trust projection replay failed: {e:#}"),
        }
        Ok(st)
    }

    /// Mark a plugin_id as synthetic and persist. Idempotent on membership;
    /// `Ok(true)` if this call added a new entry.
    ///
    /// The persist is fail-closed. A member already present was loaded from the vault or
    /// persisted by an earlier call, so re-marking it writes nothing. If every attempt to
    /// persist a NEW member fails, this call's insertion is rolled back: in-set therefore
    /// always implies persisted, and the next connect must retry instead of being admitted.
    pub fn mark_synthetic(&mut self, plugin_id: &str, max_attempts: u32) -> anyhow::Result<bool> {
        let added = self.synthetic_plugins.insert(plugin_id.to_string());
        if !added {
            return Ok(false);
        }
        let attempts = max_attempts.max(1);
        let mut last_err = None;
        for _ in 0..attempts {
            match crate::vault::save_doc(
                &mut self.vault,
                "presence",
                "synthetic",
                "synthetic.json",
                &self.synthetic_plugins,
            ) {
                Ok(()) => return Ok(added),
                Err(e) => last_err = Some(e),
            }
        }
        self.synthetic_plugins.remove(plugin_id);
        Err(last_err
            .expect("attempts >= 1 so the loop ran at least once")
            .context(format!(
                "failed to persist synthetic exclusion for '{plugin_id}' after {attempts} attempt(s)"
            )))
    }

    pub fn is_synthetic(&self, plugin_id: &str) -> bool {
        self.synthetic_plugins.contains(plugin_id)
    }

    /// Bounded, self-witnessing operator bootstrap (RWOA genesis window). If the
    /// law's `operator_access` is EMPTY (genesis), mint one operator: generate a
    /// keypair, write the private key 0600 to `<home>/operator.key` for the
    /// operator to load into their client (browser/helper/TPM), seed the PUBLIC
    /// key into the law, and witness the act AS a bootstrap (genesis evidence).
    /// The window ratchets shut the moment `operator_access` is non-empty — this
    /// no-ops on every subsequent start, so "claim you're still bootstrapping"
    /// has no re-entry. Returns the new operator's lct_id if one was minted.
    pub fn bootstrap_operator_if_genesis(&mut self) -> Result<Option<String>> {
        if self.vault.policy().operator_access_bootstrapped() {
            return Ok(None); // window shut — no re-entry
        }
        let kp = web4_core::crypto::KeyPair::generate();
        let lct_id = web4_core::lct::derive_lct_id(&kp.verifying_key());
        // Self-contained credential the operator loads into their client: the
        // lct_id (so the client knows WHICH operator it is) + the raw Ed25519 seed
        // (hex) the client wraps + imports for signing. 0600, genesis handoff.
        // Self-witnessing A, and FIRST (#1131 class A: this append's result used to be discarded
        // after the key and the law were already written). The genesis act is recorded AS a
        // bootstrap act, with the evidence available at genesis, BEFORE anything is written: a
        // record that cannot be made leaves no key on disk and no operator in the law, the window
        // stays open, and the next start retries. Recording first rather than undoing after means
        // the undo never has to delete an operator.key.
        self.append_chain(
            "operator_bootstrap",
            serde_json::json!({
                "operator": lct_id,
                "window": "genesis",
                "evidence": "sovereign-process-minting-first-operator",
                "note": "bounded self-terminating bootstrap; no re-entry once operator_access is non-empty",
            }),
        )
        .map_err(|e| anyhow::anyhow!("recording the operator bootstrap: {e}; nothing was minted"))?;
        let key_path = self.home.join("operator.key");
        let cred = serde_json::json!({
            "lct_id": lct_id,
            "secret_key_hex": hex::encode(kp.secret_key_bytes()),
            "note": "genesis operator credential — load into your dashboard client to sign in; keep private; rotate to a hardware key when able",
        });
        // PRIVATE FROM THE FIRST BYTE (hestia #342). This used to write the seed with the umask's
        // mode and chmod it 0600 afterwards, so for a moment it was readable by other accounts, and on
        // Windows the chmod did not compile at all. Now a sibling is created owner-only (0o600 /
        // owner-only DACL), written, synced, and renamed over operator.key: a retried genesis still
        // replaces a key left by an earlier attempt, as the plain write did.
        let staged = self.home.join(format!(".operator.key.{}", uuid::Uuid::new_v4()));
        crate::fsperm::write_private_new(&staged, &serde_json::to_vec_pretty(&cred).unwrap_or_default())
            .map_err(|e| anyhow::anyhow!("writing operator.key: {e}"))?;
        if let Err(e) = std::fs::rename(&staged, &key_path) {
            let _ = std::fs::remove_file(&staged);
            return Err(anyhow::anyhow!("placing operator.key: {e}"));
        }

        let mut policy = self.vault.policy().clone();
        policy.operator_access.push(crate::vault::OperatorIdentity {
            lct_id: lct_id.clone(),
            public_key_hex: hex::encode(kp.public_key_bytes()),
            label: "genesis operator (bootstrap)".into(),
        });
        self.vault
            .set_policy(policy)
            .map_err(|e| anyhow::anyhow!("persisting bootstrapped operator: {e}"))?;

        eprintln!(
            "[hestia] OPERATOR BOOTSTRAP: minted genesis operator {lct_id}\n\
             [hestia]   private key written to {} (0600) — load it into your operator client;\n\
             [hestia]   the bootstrap window is now SHUT (add further operators via law).",
            key_path.display()
        );
        Ok(Some(lct_id))
    }

    /// Re-build the policy engine from the vault's current state. Call
    /// after `vault.set_active_preset` or any policy mutation.
    pub fn reload_policy(&mut self) {
        let config = self
            .vault
            .policy()
            .resolve()
            .unwrap_or_else(|| crate::policy::get_preset("safety").unwrap().config);
        *self.policy_engine = crate::policy::PolicyEngine::new(config);
        *self.role_policy_engines = self
            .vault
            .policy()
            .role_configs()
            .into_iter()
            .map(|(role, cfg)| (role, crate::policy::PolicyEngine::new(cfg)))
            .collect();
        *self.instance_policy_engines = self
            .vault
            .policy()
            .instance_configs()
            .into_iter()
            .map(|(key, cfg)| (key, crate::policy::PolicyEngine::new(cfg)))
            .collect();
        // Re-read the machine-local hub law alongside vault policy so an
        // operator law update lands without a daemon restart.
        *self.law_gate = crate::policy::LawGate::load(&self.home).map(Arc::new);
    }

    /// Issue a Soft LCT for a new session.
    pub fn issue_soft_lct(&self, session_id: Uuid) -> String {
        let mut hasher = Sha256::new();
        hasher.update(session_id.as_bytes());
        hasher.update(self.sovereign_lct.as_bytes());
        let digest = hasher.finalize();
        let hex: String = digest[..8].iter().map(|b| format!("{:02x}", b)).collect();
        format!("lct:web4:session:{}", hex)
    }

    /// Resolve a durable **member LCT** for a plugin, for use as `subject_lct`
    /// on an emitted `ReputationDelta` (the `repemit-1` LCT-mapping). Fail-closed:
    /// returns `None` for any plugin that must not have reputation reported to the
    /// hub — synthetic/test plugins and malformed ids — so no un-mappable
    /// `plugin:` string ever reaches the emit path.
    ///
    /// The LCT is derived deterministically from the **durable** `plugin_id`
    /// bound to hestia's sovereign LCT — mirroring `issue_soft_lct`, but keyed on
    /// the stable plugin identity rather than the ephemeral session, so a given
    /// member has ONE member LCT across all its sessions. The plugin never
    /// supplies its own LCT: hestia mints it, so a member cannot forge a foreign
    /// `subject`. For v1 the hub trusts hestia's sovereign to attest its own
    /// constellation's members; v2's constellation-publish makes membership
    /// independently attestable and removes that residual trust.
    /// Apply an operator grant for `(plugin_id, role)`, if one is live.
    ///
    /// ONE implementation for every evaluation site. There are three — `tool_operating_law`
    /// (what a member is told it is under), `tool_query_policy` (what it is told when it asks
    /// about an action), and `gate_direct_tool` (what actually happens). A grant applied to
    /// some of those and not others produces the worst possible failure: the member is told one
    /// law and enforced under another, and whichever surface someone checks will look correct.
    /// Duplicating this by hand is how that happens, so it is written once and called thrice.
    ///
    /// SUBSTITUTION, not a fold. The operator said "this member runs under THIS preset"; taking
    /// the stricter of the two would silently discard the instruction, which is the entire point
    /// of the control. Every other input composes strictest-wins and keeps that invariant intact
    /// — this is the one explicit exception, and it is a separate function so it stays legible
    /// rather than becoming a branch inside a comparator.
    ///
    /// Callers must apply this BEFORE folding hub law, so ratified society law still binds. See
    /// the ordering note at the `gate_direct_tool` call site.
    /// The full law fold for an action, on LIVE state (lock holders). One implementation with
    /// the publication's: `published::evaluate_folded`.
    pub fn evaluate_folded(
        &self,
        plugin_id: &str,
        role: &str,
        pa: &crate::policy::PolicyAction,
    ) -> crate::policy::PolicyEvaluation {
        crate::server::published::evaluate_folded(
            &self.policy_engine,
            &self.role_policy_engines,
            &self.instance_policy_engines,
            &self.instance_grants,
            self.law_gate.as_deref(),
            plugin_id,
            role,
            pa,
        )
    }

    pub fn apply_instance_grant(
        &self,
        plugin_id: &str,
        role: &str,
        pa: &crate::policy::PolicyAction,
        evaluation: crate::policy::PolicyEvaluation,
    ) -> crate::policy::PolicyEvaluation {
        match self
            .instance_grant(plugin_id, role)
            .and_then(|g| crate::policy::get_preset(&g.preset))
        {
            Some(p) => crate::policy::PolicyEngine::new(p.config).evaluate(pa),
            None => evaluation,
        }
    }

    /// Strictness ordering over the built-in presets, so the daemon can tell a TIGHTENING from a
    /// LOOSENING and route each to the store that fits its lifetime (dp, 2026-08-01).
    ///
    /// `permissive` and `audit-only` both let everything through — audit-only records and does
    /// not enforce — so both rank below the enforcing presets. The exact spacing does not
    /// matter; only the order does, and only to answer one question: does this grant widen what
    /// the member may do, or narrow it?
    pub fn preset_strictness(name: &str) -> u8 {
        match name {
            "permissive" => 0,
            "audit-only" => 1,
            "safety" => 2,
            "strict" => 3,
            // An unknown preset is treated as the strictest thing we know. It cannot be used to
            // widen by being unrecognised.
            _ => u8::MAX,
        }
    }

    /// Is `preset` a loosening relative to the society baseline currently in force?
    pub fn is_loosening(&self, preset: &str) -> bool {
        let society = self.vault.policy().active_preset.clone();
        Self::preset_strictness(preset) < Self::preset_strictness(&society)
    }

    /// The live grant for `(plugin_id, role)`, for surfaces that must DISCLOSE it rather than
    /// merely apply it. A loosening the subject cannot see is a trapdoor.
    ///
    /// Falls back to the wildcard role `*` for the same plugin. dp, 2026-08-01: the operator
    /// selects an AGENT on the dashboard, not an (agent, role) pair — "when an agent is selected
    /// and the chain shows only its actions, clicking the policy button should only change the
    /// policy for the selected agent". A member acts under several roles over its life, and
    /// requiring the operator to know which one is live right now would make the control
    /// unusable at exactly the moment it is reached for: something is stuck and needs unblocking.
    ///
    /// Exact match wins, so a role-specific grant is still expressible and still beats the
    /// wildcard — narrow before broad, which is the same precedence every other layer uses.
    pub fn instance_grant(&self, plugin_id: &str, role: &str) -> Option<&InstanceGrant> {
        let now = crate::server::gate_escalation::now_secs();
        crate::server::published::instance_grant_in(&self.instance_grants, plugin_id, role, now)
    }

    /// Every live scope grant a member currently holds — what the gate consults, and what
    /// `hestia_operating_law` discloses.
    ///
    /// NOT role-scoped, unlike `instance_grant`. A path grant answers "may this member read
    /// this file for this session", and the member does not change identity when it changes
    /// role. Adding a role dimension here would only create a way for a grant to silently
    /// stop applying midway through the work it was granted for.
    pub fn live_scope_grants(&self, plugin_id: &str) -> Vec<&ScopeRequest> {
        let now = crate::server::gate_escalation::now_secs();
        crate::server::published::live_scope_grants_in(&self.scope_requests, plugin_id, now)
    }

    /// Does this member hold a live grant for exactly this path?
    ///
    /// **Exact match, deliberately.** A grant is for one file. Prefix matching here would turn
    /// "you may read `/x/y/notes.md`" into "you may read everything under `/x/y`", which is the
    /// scope grab this whole mechanism exists to make unnecessary — and it would do it silently,
    /// with the operator's approval attached to the narrower thing they actually read.
    ///
    /// Paths are compared after lexical normalisation only. This is A1: the caller asserts its
    /// own plugin_id and the plugin-side gate does the enforcing, so this answers "is there a
    /// grant of record", not "is this filesystem object reachable". A symlink is still a
    /// symlink; see `docs/GATE_BYPASS_CATALOG.md`.
    pub fn has_scope_grant(&self, plugin_id: &str, path: &str) -> bool {
        // ALL MODES (#1345): every caller of this asks "may the member act here", without
        // saying how, and answers `already_granted` / `in_force: permits` on a yes. A grant
        // narrower than rwed cannot answer that yes, or a read-only grant would be reported
        // in force for a write.
        self.has_scope_grant_for(plugin_id, path, crate::server::grant_modes::Modes::ALL)
    }

    /// `has_scope_grant` for an act that needs exactly `needed`.
    pub fn has_scope_grant_for(&self, plugin_id: &str, path: &str,
                               needed: crate::server::grant_modes::Modes) -> bool {
        let now = crate::server::gate_escalation::now_secs();
        let want = normalize_scope_path(path);
        self.scope_requests
            .values()
            .any(|r| r.plugin_id == plugin_id && r.grants_for(&want, now, needed))
            // A STANDING grant answers the same question — "is there a grant of record for
            // this reach" — so a member re-asking for a path it durably holds hears
            // `already_granted` instead of filing an ask nobody needs to rule on.
            || self.standing_scope.has_live_for(plugin_id, &want, now, needed)
    }

    /// Every live STANDING grant this member holds (durable row of the asymmetry).
    /// Expiry is filtered at the read, in the store, so no serving surface can leak one.
    pub fn live_standing_grants(
        &self,
        plugin_id: &str,
    ) -> Vec<&crate::server::standing_scope::StandingGrant> {
        let now = crate::server::gate_escalation::now_secs();
        self.standing_scope.live_for(plugin_id, now)
    }

    /// Write the standing-scope store back to its vault document. The vault's own save is
    /// temp-file-and-rename, so the on-disk document is atomic. Prefer the two shaped
    /// entry points below — `commit_standing_scope` for widenings, `apply_standing_revoke`
    /// for tightenings — which encode what a failed persist means for each direction.
    pub fn persist_standing_scope(&mut self) -> Result<()> {
        #[cfg(test)]
        if self.vault_fault_on_persist {
            anyhow::bail!("injected vault fault (test seam)");
        }
        crate::vault::save_doc(
            &mut self.vault,
            "scope",
            "standing",
            "standing-scope.json",
            &*self.standing_scope,
        )
    }

    /// Mutate the standing store through a CANDIDATE that is persisted BEFORE it becomes
    /// live (GPT review of #431, blocker 1). The first version mutated live and "rolled
    /// back" a failed persist by calling `revoke()` — which bumped the generation a second
    /// time and, for a REPLACEMENT, discarded the prior durable grant instead of restoring
    /// it, while the error text claimed the store was unchanged. Here unchangedness is a
    /// property of the construction: on any persist failure the live store was never
    /// touched, generation included, so there is nothing to claim and nothing to restore.
    /// The live loosenings that carry an expiry, as the vault holds them, without `exclude` (a revoke
    /// computes its candidate this way before anything changes). Sorted, so the document is stable.
    pub fn expiring_grant_rows(&self, exclude: Option<&(String, String)>) -> Vec<ExpiringGrantRow> {
        let now = crate::server::gate_escalation::now_secs();
        let mut rows: Vec<ExpiringGrantRow> = self.instance_grants.iter()
            .filter(|(k, g)| Some(*k) != exclude && g.expires_at.is_some() && g.is_live(now))
            .map(|((p, r), g)| ExpiringGrantRow { plugin_id: p.clone(), role: r.clone(), grant: g.clone() })
            .collect();
        rows.sort_by(|a, b| (&a.plugin_id, &a.role).cmp(&(&b.plugin_id, &b.role)));
        rows
    }

    /// Persist exactly `rows` as the expiring-grants document (#1306).
    pub fn save_expiring_grants(&mut self, rows: &[ExpiringGrantRow]) -> Result<()> {
        let (ns, name, legacy) = EXPIRING_GRANTS_DOC;
        crate::vault::save_doc(&mut self.vault, ns, name, legacy, &rows.to_vec())
    }

    pub fn commit_standing_scope<F>(&mut self, mutate: F) -> Result<()>
    where
        F: FnOnce(&mut crate::server::standing_scope::StandingScopeStore),
    {
        let mut candidate = self.standing_scope.clone();
        mutate(&mut candidate);
        crate::vault::save_doc(&mut self.vault, "scope", "standing", "standing-scope.json", &candidate)?;
        // Standing refusals the mutation removed by GRANTING over them (`StandingScopeStore::add`),
        // witnessed after the commit so the record never says closed where the door is open
        // (nomad on #1418). A refusal removed by the explicit lift route is witnessed by that
        // route's own two-phase rows, not here.
        let lifted: Vec<crate::server::standing_scope::StandingRefusal> = self.standing_scope.refusals.iter()
            .filter(|old| !candidate.refusals.iter().any(|n| n.member == old.member && n.path == old.path))
            .filter(|old| candidate.grants.iter().any(|g| old.lifted_by(g)))
            .cloned()
            .collect();
        *self.standing_scope = candidate;
        // The vault now holds exactly what memory holds, so any earlier revoke-persist
        // failure has been overtaken: the synced state is the tighter one plus this
        // committed mutation.
        self.standing_scope_dirty = false;
        for r in lifted {
            let by = self.standing_scope.grants.iter()
                .find(|g| r.lifted_by(g))
                .map(|g| format!("grant {}", g.request_id.clone().unwrap_or_else(|| g.path.clone())))
                .unwrap_or_else(|| "grant".into());
            self.append_chain("scope_refusal_lifted", serde_json::json!({
                "plugin_id": r.member,
                "subject_instance_lct": self.member_lct(&r.member),
                "path": r.path,
                "recursive": r.recursive,
                "lifted_by": by,
                "via": "covering_standing_grant",
                "refused_by": r.refused_by,
                "refused_at": r.refused_at,
                "reason": r.reason,
                "standing_generation": self.standing_scope.generation,
            }))?;
        }
        Ok(())
    }

    /// Mutate the transport-binding store through a candidate persisted BEFORE it becomes
    /// live, the same construction as `commit_standing_scope`: on a persist failure the live
    /// store, generation included, was never touched.
    pub fn commit_transport_bindings<F, R>(&mut self, mutate: F) -> Result<R>
    where
        F: FnOnce(&mut crate::server::transport_binding::TransportBindingStore) -> R,
    {
        let mut candidate = self.transport_bindings.clone();
        let out = mutate(&mut candidate);
        crate::vault::save_doc(&mut self.vault, "transport", "bindings", "transport-bindings.json", &candidate)?;
        self.transport_bindings = candidate;
        Ok(out)
    }

    /// Mutate the channel-binding store through a candidate persisted BEFORE it becomes live
    /// (the `commit_transport_bindings` construction).
    pub fn commit_channel_bindings<F, R>(&mut self, mutate: F) -> Result<R>
    where
        F: FnOnce(&mut crate::server::channel::ChannelBindingStore) -> R,
    {
        let mut candidate = self.channel_bindings.clone();
        let out = mutate(&mut candidate);
        crate::vault::save_doc(&mut self.vault, "channel", "bindings", "channel-bindings.json", &candidate)?;
        self.channel_bindings = candidate;
        Ok(out)
    }

    /// Re-read the authority from the vault and prove the runtime projection still equals it.
    ///
    /// This is the "continuously proves the published projection matches it" half of dp's
    /// 2026-08-29 ruling. It reads the vault fresh rather than trusting any cached copy,
    /// because a verifier that compares memory to memory proves nothing.
    ///
    /// It reports and does not repair. Repair direction is a governed decision: a PHANTOM
    /// grant should lose to the vault, but a LOST grant may mean the vault write failed and
    /// the operator's intent is the one in memory. Choosing silently would make the verifier
    /// an authority, which is exactly what the ruling says it must not be.
    pub fn verify_standing_projection(&self, now: u64) -> Result<crate::server::standing_scope::ProjectionAudit> {
        use crate::server::standing_scope::{ProjectionAudit, StandingScopeStore};
        let vault_copy: StandingScopeStore =
            crate::vault::load_doc(&self.vault, "scope", "standing", "standing-scope.json")?;
        let divergence = self.standing_scope.divergence_from(&vault_copy);
        Ok(ProjectionAudit {
            verified_at: now,
            matches: divergence.is_empty(),
            runtime_generation: self.standing_scope.generation,
            vault_generation: vault_copy.generation,
            runtime_digest: self.standing_scope.authority_digest(),
            vault_digest: vault_copy.authority_digest(),
            divergence,
        })
    }

    /// INTENT → COMMIT → SUCCESS. The one place the ordering of a durable scope widening is
    /// decided, so both doors (`/api/scope/grant` and `/api/scope/decide {standing:true}`)
    /// obey it by construction rather than by each remembering to.
    ///
    /// WHY THIS EXISTS (GPT review of #462, 2026-08-15). Both doors used to
    /// `append_chain("scope_granted", ..)` and THEN `commit_standing_scope(..)`. The ordering
    /// was deliberate and half right: witness-then-widen is correct, because the opposite
    /// order can leave a LIVE grant that nothing recorded. But the event appended first was
    /// named `scope_granted` — a SUCCESS NAME — so a failed vault write left the chain
    /// asserting a grant that never came into force.
    ///
    /// I had documented that outcome and called it "the safe direction, and legible". It is
    /// not. It is safe only against the other ordering; in the auditing direction it is the
    /// worse failure, because a false `scope_granted` is a PHANTOM WIDENING — a reader, the
    /// reputation fold, and the ledger all conclude a member held reach it never had, and
    /// nothing in the chain contradicts them. "Legible" was doing the work of a mechanism.
    ///
    /// The split fixes it without giving up witness-then-widen:
    ///   1. `scope_grant_intent` — the full evidence, named as an ATTEMPT.
    ///   2. the durable commit.
    ///   3. `scope_granted` — appended only once the grant is really in force, carrying
    ///      `intent` so the pair is joinable.
    /// A reader that sees an intent with no matching `scope_granted` is looking at a widening
    /// that did not take effect, which is exactly what happened.
    ///
    /// Old readers are strictly better off, not worse: `scope_granted` now appears only when
    /// it is true. They ignore the new `scope_grant_intent` kind, so a FAILED grant becomes
    /// invisible to them rather than a false success — incomplete beats actively misleading,
    /// and the intent record is there for anyone who looks.
    pub fn witness_and_commit_standing_grant(
        &mut self,
        grant: crate::server::standing_scope::StandingGrant,
        record: serde_json::Value,
    ) -> std::result::Result<(String, String), StandingGrantFailure> {
        // 1. INTENT. Carries the same evidence the success record will, so a failure at step 2
        //    still leaves a complete account of what was attempted and why.
        let intent = self
            .append_chain("scope_grant_intent", record.clone())
            .map_err(StandingGrantFailure::IntentNotWitnessed)?;

        // 2. COMMIT. `commit_standing_scope` persists a candidate before swapping it live, so
        //    on failure the live store is bit-identical — generation included.
        if let Err(err) = self.commit_standing_scope(|st| st.add(grant)) {
            return Err(StandingGrantFailure::NotCommitted {
                intent_hash: intent.hash,
                err,
            });
        }

        // 3. SUCCESS — now, and only now, is `scope_granted` true.
        let mut success = record;
        if let Some(map) = success.as_object_mut() {
            map.insert("intent".into(), serde_json::json!(intent.hash));
            map.insert(
                "standing_generation".into(),
                serde_json::json!(self.standing_scope.generation),
            );
        }
        match self.append_chain("scope_granted", success) {
            Ok(e) => Ok((intent.hash, e.hash)),
            Err(err) => Err(StandingGrantFailure::LiveButUnconfirmed {
                intent_hash: intent.hash,
                err,
            }),
        }
    }

    /// Apply a standing revoke: remove from memory FIRST (a failure may only ever leave
    /// the TIGHTER state in force), then persist. Idempotent by design — revoking a row
    /// memory no longer holds still persists the current state — which is what makes the
    /// failure mode RETRYABLE (GPT review of #431, blocker 2): after a failed vault write
    /// the row is gone from memory, so a retry that demanded in-memory existence would 404
    /// the operator out of the promised recovery while the vault still held the grant,
    /// waiting to resurrect it at the next restart. `standing_scope_dirty` tracks the
    /// memory-tighter-than-vault window so the HTTP surface can tell a legitimate retry
    /// from a typo.
    pub fn apply_standing_revoke(&mut self, member: &str, path: &str) -> Result<()> {
        self.standing_scope.revoke(member, path);
        match self.persist_standing_scope() {
            Ok(()) => {
                self.standing_scope_dirty = false;
                Ok(())
            }
            Err(e) => {
                self.standing_scope_dirty = true;
                Err(e)
            }
        }
    }

    pub fn member_lct(&self, plugin_id: &str) -> Option<String> {
        let id = plugin_id.trim();
        if id.is_empty() || self.is_synthetic(id) {
            return None; // fail-closed: no emit for unmapped / synthetic members
        }
        let mut hasher = Sha256::new();
        hasher.update(b"web4:member:");
        hasher.update(id.as_bytes());
        hasher.update(self.sovereign_lct.as_bytes());
        let digest = hasher.finalize();
        let hex: String = digest[..12].iter().map(|b| format!("{:02x}", b)).collect();
        Some(format!("lct:web4:member:{hex}"))
    }

    /// Are these two plugin ids ONE member, on the record? True when they hash to the same
    /// member LCT (equal after trimming), or when the operator's witnessed `identity_alias`
    /// records join them: one is an alias of the other, or both are aliases of one target.
    ///
    /// Reads the alias records with no recency window -- the measured reason the four guards
    /// that call this were inert (`the_member_lct_alias_guard_reaches_only_whitespace`): the
    /// resolver existed, but over a window the record had already left. Type-indexed, so the
    /// cost is the number of alias records, not the length of the chain.
    ///
    /// An unmappable (synthetic/empty) id is `false`, as `member_lct` has always had it:
    /// identity that was never established is not asserted. Which way an UNREADABLE record
    /// falls, and why, is on `alias_relates` -- the half that decides it.
    pub fn same_entity(&self, a: &str, b: &str) -> bool {
        let (la, lb) = (self.member_lct(a), self.member_lct(b));
        if la.is_none() || lb.is_none() {
            return false;
        }
        if la == lb {
            return true;
        }
        // The alias relation needs the record, and a read that FAILS is not an answer. It is
        // passed through as `None` rather than resolved here, because resolving it here is
        // what went wrong the first time: this function documented "fails toward same" and
        // returned `false` on a read error, which at all four call sites is the PERMISSIVE
        // answer -- an unreadable chain would have admitted a party as its own arbiter (GPT
        // seat review, PR #1075).
        let aliases = match self.chain_store.scan_recent(
            None,
            Some(&[crate::derivation::IDENTITY_ALIAS_EVENT]),
            crate::derivation::ALIAS_SCAN,
            crate::derivation::project_row,
        ) {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::error!(
                    "same_entity: alias read failed ({e}); until the chain is readable every \
                     pair of distinct ids reads as ONE member, so no party can rule on or \
                     review another's act"
                );
                None
            }
        };
        Self::alias_relates(a, b, aliases.as_deref())
    }

    /// The relation itself: pure, so the arm that cannot be reached with a live store has a
    /// test. `aliases` is `None` when the record could not be READ -- distinct from an empty
    /// slice, which means the record was read and holds no aliases.
    ///
    /// UNREADABLE FAILS TOWARD "SAME". Every caller uses a `true` to EXCLUDE a party from
    /// ruling on, or reviewing, an act of its own, so `true` is the conservative answer and
    /// `false` is the permissive one. The cost is real and worth naming: while the chain is
    /// unreadable every distinct pair reads as one member, the arbiter and reviewer pools
    /// empty, and appeals cannot be routed at all. That is the right direction anyway. The
    /// chain is the store the ruling itself must be written to, so a read failing there is
    /// trouble in the one place accountability lives; routing an appeal on the strength of a
    /// failed look would risk an unwitnessed ruling, which is the outcome this whole surface
    /// exists to prevent. Refusing to route reaches the same conclusion one step earlier, and
    /// LOUDLY -- the appellant is told no arbiter is eligible -- rather than silently.
    /// (The read and the append use different sqlite connections, so a failed read does not
    /// PROVE the append would fail. It is evidence, not a proof, and the direction follows
    /// from which error is recoverable.)
    ///
    /// ONE LEVEL, like `derivation::aliased_identities` and for its reason: following chains
    /// would let two independent aliases silently join two unrelated members.
    fn alias_relates(a: &str, b: &str, aliases: Option<&[ChainEntry]>) -> bool {
        let Some(aliases) = aliases else {
            return true;
        };
        // Stated as the relations themselves, not as "compare canonical forms": canonicalising
        // both sides silently breaks the DIRECT relation whenever the target is itself an
        // alias (cc -> bb, bb -> aa: canon(cc)=bb, canon(bb)=aa, and the pair the operator
        // explicitly joined reads as two members). Caught by this function's own test.
        let (a, b) = (a.trim(), b.trim());
        let (ta, tb) = (
            crate::derivation::alias_target(a, aliases),
            crate::derivation::alias_target(b, aliases),
        );
        ta.as_deref() == Some(b) || tb.as_deref() == Some(a) || (ta.is_some() && ta == tb)
    }

    /// Retire or reinstate an id and revoke EVERY grant it holds -- standing and live -- as one
    /// step. Standing, delegation and retirement candidates are serialized first, then committed
    /// in one whole-vault replacement, so no prefix of those documents can commit by itself.
    /// Their in-memory stores publish only after that save succeeds. Definitive pre-publication
    /// failures leave memory untouched. A publication-ambiguous error reloads durable authority
    /// without loosening dirty state; if reload fails, retirement holds the tighter candidate and
    /// requires restart.
    ///
    /// Live grants (cbp, finding 2) are the session-scoped `ScopeRequest`s. They are memory-only
    /// and lapse on their own, but "no window in which a retired id still reaches a path" is the
    /// claim, so they are marked revoked in the same act, last, after everything that can fail.
    /// The terminal witness append is a separate recovery boundary (#1468).
    pub fn commit_retirement<F>(
        &mut self,
        member: &str,
        reason: &str,
        intent_hash: &str,
        mut terminal_record: serde_json::Value,
        mutate: F,
    ) -> std::result::Result<RetirementCommit, RetirementCommitError>
    where
        F: FnOnce(&mut crate::server::retirement::RetirementStore) -> Option<String>,
    {
        use anyhow::Context;
        let mut retired = self.retired_members.clone();
        let revoke_for = mutate(&mut retired);
        let mut scope = self.standing_scope.clone();
        let mut standing: Vec<String> = Vec::new();
        let mut delegations: Vec<String> = Vec::new();
        let mut documents: Vec<(String, String, Vec<u8>)> = Vec::new();
        let mut legacy_files = Vec::new();
        if let Some(member) = revoke_for.as_deref() {
            for path in scope.grants.iter().filter(|g| g.member == member)
                .map(|g| g.path.clone()).collect::<Vec<_>>()
            {
                if scope.revoke(member, &path) { standing.push(path); }
            }
            if !standing.is_empty() {
                let bytes = serde_json::to_vec_pretty(&scope)
                    .context("serializing standing scope for retirement")?;
                documents.push(("scope".into(), "standing".into(), bytes));
                legacy_files.push("standing-scope.json");
            }
            if let Some(lct) = self.member_registry.get(member).map(|l| l.lct_id()) {
                let key = crate::delegation::agent_key_for_lct(&lct);
                // An unreadable store is not evidence that this member has no delegations.
                // Read it before any candidate is offered to the single vault commit.
                let mut store = crate::delegation::DelegationStore::load(&self.vault)
                    .context("NOT RETIRED: the delegation store could not be READ before the atomic \
                              retirement commit, so this id's delegations are in an unknown state; \
                              no vault mutation was attempted")?;
                for d in store.delegations.iter_mut().filter(|d| d.agent_lct_id == key && d.is_active()) {
                    d.revoke();
                    delegations.push(d.id.to_string());
                }
                if !delegations.is_empty() {
                    let bytes = serde_json::to_vec_pretty(&store)
                        .context("serializing delegations for retirement")?;
                    documents.push(("presence".into(), "delegations".into(), bytes));
                    legacy_files.push("delegations.json");
                }
            }
        }
        let now = crate::server::gate_escalation::now_secs();
        let mut live: Vec<String> = revoke_for.as_deref().map(|member| {
            self.scope_requests.values()
                .filter(|request| request.plugin_id == member && request.is_live(now))
                .map(|request| request.path.clone()).collect()
        }).unwrap_or_default();
        standing.sort(); live.sort(); delegations.sort();
        if revoke_for.is_some() {
            if let Some(fields) = terminal_record.as_object_mut() {
                fields.insert("revoked_standing_paths".into(), serde_json::json!(standing.clone()));
                fields.insert("revoked_live_paths".into(), serde_json::json!(live.clone()));
                fields.insert("revoked_delegations".into(), serde_json::json!(delegations.clone()));
            }
        }
        if let Some(fields) = terminal_record.as_object_mut() {
            fields.insert("intent".into(), serde_json::json!(intent_hash));
        }
        let operation = if revoke_for.is_some() { "retire" } else { "reinstate" };
        let journal = serde_json::json!({
            "journal_version": 1, "committed": true, "intentEntryHash": intent_hash,
            "operation": operation, "terminal_record": terminal_record.clone(),
        });
        documents.push(("members".into(), format!("lifecycle-{intent_hash}"),
            serde_json::to_vec_pretty(&journal).context("serializing lifecycle journal")?));
        documents.push(("members".into(), "retired".into(),
            serde_json::to_vec_pretty(&retired).context("serializing retirement")?));
        legacy_files.push("retired-members.json");
        let document_refs: Vec<_> = documents.iter()
            .map(|(namespace, name, bytes)| (namespace.as_str(), name.as_str(), bytes.as_slice()))
            .collect();
        if let Err(error) = self.vault.put_document_set(&document_refs) {
            let error = anyhow::Error::new(error);
            let operation = if revoke_for.is_some() { "retirement" } else { "reinstatement" };
            if !matches!(
                error.downcast_ref::<crate::error::CoreError>(),
                Some(crate::error::CoreError::VaultPublicationUnknown { .. })
            ) {
                return Err(RetirementCommitError {
                    observed_retired: Some(self.retired_members.is_retired(member)),
                    error: format!("{error:#}; the save failed before publication, so no {operation} was committed and memory was not reloaded"),
                });
            }
            let error = error.context(format!(
                "{operation} storage outcome is UNKNOWN; inspect the standing, delegation and \
                 retirement records before retrying"
            ));
            return Err(self.reconcile_retirement_error(
                member, revoke_for.is_some(), scope, retired, reason, error,
            ));
        }
        for filename in legacy_files {
            crate::vault::remove_legacy_sidecar(&self.vault, filename);
        }
        if !standing.is_empty() {
            *self.standing_scope = scope;
            self.standing_scope_dirty = false;
        }
        self.retired_members = retired;
        if let Some(member) = revoke_for.as_deref() {
            let _ = self.revoke_live_for_retirement_at(member, reason, now);
        }
        Ok(RetirementCommit { standing, live, delegations, terminal_record })
    }

    fn reconcile_retirement_error(
        &mut self,
        member: &str,
        retiring: bool,
        mut scope: crate::server::standing_scope::StandingScopeStore,
        retired: crate::server::retirement::RetirementStore,
        reason: &str,
        error: anyhow::Error,
    ) -> RetirementCommitError {
        let recovered = self.vault.reload_from_disk(|vault| {
            let durable_retired = crate::server::retirement::load(vault)?;
            let durable_scope: crate::server::standing_scope::StandingScopeStore =
                crate::vault::load_doc_checked(vault, "scope", "standing", "standing-scope.json")?;
            let _ = crate::delegation::DelegationStore::load(vault)?;
            Ok((durable_retired, durable_scope))
        });
        match recovered {
            Ok((durable_retired, durable_scope)) => {
                let observed_retired = durable_retired.is_retired(member);
                let was_scope_dirty = self.standing_scope_dirty;
                if was_scope_dirty {
                    let mut merged = durable_retired.clone();
                    for record in &self.retired_members.retired {
                        if merged.get(&record.plugin_id).is_none() {
                            merged.retired.push(record.clone());
                        }
                    }
                    merged.generation = merged.generation.max(self.retired_members.generation);
                    merged.retired.sort_by(|a, b| a.plugin_id.cmp(&b.plugin_id));
                    if !retiring && !observed_retired {
                        merged.reinstate(member);
                    }
                    self.retired_members = merged;
                    if retiring && observed_retired {
                        scope.grants.retain(|grant| durable_scope.grants.contains(grant));
                        scope.generation = scope.generation.max(durable_scope.generation);
                        *self.standing_scope = scope;
                    }
                    self.standing_scope_dirty = true;
                } else {
                    self.retired_members = durable_retired;
                    *self.standing_scope = durable_scope;
                    self.standing_scope_dirty = false;
                }
                if retiring && observed_retired {
                    let _ = self.revoke_live_for_retirement(member, reason);
                }
                RetirementCommitError {
                    observed_retired: Some(observed_retired),
                    error: format!("{error:#}; reloaded durable authority"),
                }
            }
            Err(recovery_error) => {
                if retiring {
                    *self.standing_scope = scope;
                    self.standing_scope_dirty = true;
                    self.retired_members = retired;
                    let _ = self.revoke_live_for_retirement(member, reason);
                }
                let memory = if retiring {
                    "memory holds the authority-reducing candidate; restart is required; \
                     subsequent vault writes may be refused by generation CAS until then"
                } else {
                    "memory remains retired; restart is required; \
                     subsequent vault writes may be refused by generation CAS until then"
                };
                RetirementCommitError {
                    observed_retired: None,
                    error: format!(
                        "{error:#}; reloading durable authority failed ({recovery_error:#}); {memory}"
                    ),
                }
            }
        }
    }

    fn revoke_live_for_retirement(&mut self, member: &str, reason: &str) -> Vec<String> {
        self.revoke_live_for_retirement_at(member, reason, crate::server::gate_escalation::now_secs())
    }

    fn revoke_live_for_retirement_at(&mut self, member: &str, reason: &str, now: u64) -> Vec<String> {
        let mut live = Vec::new();
        for request in self.scope_requests.values_mut()
            .filter(|request| request.plugin_id == member && request.is_live(now))
        {
            request.revoked = Some(ScopeRevocation {
                at: now, by: "operator".into(), reason: format!("retired: {reason}"),
            });
            live.push(request.path.clone());
        }
        live
    }

    /// `(caller_basis, caller_uid)` for a row written under `session`: how that session id was
    /// acquired, in the row vocabulary of
    /// [`Acquisition::row_caller`](super::peer_cred::Acquisition::row_caller). A session that is
    /// gone, or none at all, is `("token", None)` — the weakest claim, never a guess upward.
    ///
    /// It describes the SESSION, not the call: the id is a bearer value, and a call presenting
    /// it is not re-checked against the uid it was acquired by (not planned: #1773).
    pub fn session_caller(&self, session: Option<&Uuid>) -> (&'static str, Option<u32>) {
        session
            .and_then(|id| self.sessions.get(id))
            .map(|s| s.acquired.get())
            .unwrap_or(super::peer_cred::Acquisition::Asserted)
            .row_caller()
    }

    fn reconcile_member_lifecycle_witnesses(&mut self) -> Result<usize> {
        let mut intents = Vec::new();
        let mut completed = HashSet::new();
        let mut unknown = HashSet::new();
        let mut cursor = 0;
        loop {
            let batch = self.chain_store.read_member_lifecycle_from(cursor, 5_000)?;
            if batch.is_empty() { break; }
            cursor = batch.last().unwrap().chain_position + 1;
            for entry in batch {
                match entry.event_type.as_str() {
                    "member_retire_intent" | "member_reinstate_intent" => intents.push(entry),
                    "member_retired" | "member_reinstated" => {
                        if let Some(intent) = entry.event_data["intent"].as_str() {
                            completed.insert(intent.to_string());
                        }
                    }
                    "member_lifecycle_outcome_unknown" => {
                        if let Some(intent) = entry.event_data["intent"].as_str() {
                            unknown.insert(intent.to_string());
                        }
                    }
                    _ => {}
                }
            }
        }

        let mut appended = 0;
        for intent in intents {
            let intent_hash = intent.hash.clone();
            if completed.contains(&intent_hash) { continue; }
            let (operation, terminal_type) = match intent.event_type.as_str() {
                "member_retire_intent" => ("retire", "member_retired"),
                "member_reinstate_intent" => ("reinstate", "member_reinstated"),
                _ => continue,
            };
            let plugin_id = intent.event_data["plugin_id"].as_str().unwrap_or("").to_string();
            match self.lifecycle_terminal_from_journal(&intent, operation) {
                Ok(Some(mut terminal)) => {
                    if let Some(fields) = terminal.as_object_mut() {
                        fields.insert("recovered_at_startup".into(), true.into());
                        fields.insert("intent_chain_position".into(), intent.chain_position.into());
                    }
                    self.append_chain_once(
                        &format!("{terminal_type}:{intent_hash}"), terminal_type, terminal,
                    )?;
                    completed.insert(intent_hash.clone());
                    appended += 1;
                }
                Ok(None) => {
                    if !unknown.contains(&intent_hash) {
                        self.append_chain_once(
                            &format!("member_lifecycle_outcome_unknown:{intent_hash}"),
                            "member_lifecycle_outcome_unknown",
                            serde_json::json!({
                                "intent": intent_hash, "plugin_id": plugin_id, "operation": operation,
                                "observed_retired": self.retired_members.is_retired(&plugin_id),
                                "reason": "no committed lifecycle journal exists for this intent",
                            }),
                        )?;
                        appended += 1;
                    }
                }
                Err(error) => {
                    if !unknown.contains(&intent_hash) {
                        self.append_chain_once(
                            &format!("member_lifecycle_outcome_unknown:{intent_hash}"),
                            "member_lifecycle_outcome_unknown",
                            serde_json::json!({
                                "intent": intent_hash, "plugin_id": plugin_id, "operation": operation,
                                "observed_retired": self.retired_members.is_retired(&plugin_id),
                                "reason": format!("lifecycle journal is invalid: {error:#}"),
                            }),
                        )?;
                        appended += 1;
                    }
                }
            }
        }
        let existing: HashSet<String> = self.vault.document_index().into_iter()
            .filter(|item| item.namespace == "members" && item.name.starts_with("lifecycle-"))
            .map(|item| item.name)
            .collect();
        let prune: Vec<String> = completed.into_iter()
            .map(|intent| format!("lifecycle-{intent}"))
            .filter(|name| existing.contains(name))
            .collect();
        if !prune.is_empty() {
            if let Err(error) = self.vault.remove_documents("members", &prune) {
                eprintln!("[hestia] WARNING: lifecycle journal cleanup failed ({error:#}); retained for the next restart");
            }
        }
        Ok(appended)
    }

    fn lifecycle_terminal_from_journal(
        &self,
        intent: &ChainEntry,
        operation: &str,
    ) -> Result<Option<serde_json::Value>> {
        let intent_hash = &intent.hash;
        let name = format!("lifecycle-{intent_hash}");
        let matches: Vec<_> = self.vault.document_index().into_iter()
            .filter(|item| item.namespace == "members" && item.name == name)
            .collect();
        anyhow::ensure!(matches.len() <= 1, "duplicate lifecycle journals for {intent_hash}");
        if matches.is_empty() { return Ok(None); }
        let bytes = self.vault.get_document("members", &name)
            .ok_or_else(|| anyhow::anyhow!("lifecycle journal for {intent_hash} is sealed or unreadable"))?;
        let journal: serde_json::Value = serde_json::from_slice(bytes)?;
        anyhow::ensure!(journal["journal_version"] == 1, "unsupported lifecycle journal version");
        anyhow::ensure!(journal["committed"] == true, "lifecycle journal is not committed");
        anyhow::ensure!(journal["intentEntryHash"] == intent_hash.as_str(), "lifecycle journal intent mismatch");
        anyhow::ensure!(journal["operation"] == operation, "lifecycle journal operation mismatch");
        let terminal = journal["terminal_record"].clone();
        anyhow::ensure!(terminal["intent"] == intent_hash.as_str(), "terminal record intent mismatch");
        anyhow::ensure!(
            terminal["plugin_id"] == intent.event_data["plugin_id"],
            "terminal record member mismatch"
        );
        Ok(Some(terminal))
    }

    /// Append a chain entry under the sovereign LCT.
    pub fn append_chain(
        &self,
        event_type: &str,
        event_data: serde_json::Value,
    ) -> Result<ChainEntry> {
        #[cfg(test)]
        if self.chain_fault_on.contains(event_type) {
            anyhow::bail!("injected chain fault on {event_type} (test seam)");
        }
        super::state_lock::time_section("chain.append", || {
            self.chain_store
                .append(event_type, event_data, &self.sovereign_lct)
        })
    }

    pub fn append_chain_once(
        &self,
        event_key: &str,
        event_type: &str,
        event_data: serde_json::Value,
    ) -> Result<ChainEntry> {
        #[cfg(test)]
        if self.chain_fault_on.contains(event_type) {
            anyhow::bail!("injected chain fault on {event_type} (test seam)");
        }
        super::state_lock::time_section("chain.append", || {
            self.chain_store
                .append_once(event_key, event_type, event_data, &self.sovereign_lct)
                .map(|(entry, _)| entry)
        })
    }

    /// [`append_chain_once`](Self::append_chain_once) with more lookup keys bound to the same
    /// row in the same transaction. Returns the row and whether this call inserted it
    /// (`false` = a replay of `event_key` whose aliases all already name that row).
    pub fn append_chain_once_aliased(
        &self,
        event_key: &str,
        alias_keys: &[&str],
        event_type: &str,
        event_data: serde_json::Value,
    ) -> Result<(ChainEntry, bool)> {
        #[cfg(test)]
        if self.chain_fault_on.contains(event_type) {
            anyhow::bail!("injected chain fault on {event_type} (test seam)");
        }
        super::state_lock::time_section("chain.append", || {
            self.chain_store
                .append_once_aliased(event_key, alias_keys, event_type, event_data, &self.sovereign_lct)
        })
    }

    /// Confer citizenship on `subject_lct_id` — birth into THIS society's MRH —
    /// by recording a birth certificate in this society's **ledger** (the witness
    /// chain), the authoritative home per the citizenship-is-birth model (dp,
    /// 2026-07-16). The issuing society is this constellation (its sovereign LCT
    /// stands as the society identity until the Society-LCT restructure lands).
    ///
    /// **Fail-closed:** records nothing and returns `None` unless the attestations
    /// meet the ≥3-distinct witness quorum, verified against `resolve_witness_pubkey`
    /// (the registry is that resolver). The recorded event carries both the
    /// certificate AND the backing attestations (the evidence), so any reader of
    /// this ledger can re-verify the quorum — evidence, not a bare verdict.
    ///
    /// This is hestia's conferral lane (members/roles born into the constellation);
    /// the sovereign's own citizenship is conferred by the hub's ledger (it is a
    /// citizen of the hub, its parent society).
    pub fn confer_citizenship<F>(
        &self,
        subject_lct_id: &str,
        citizen_role: &str,
        birth_context: Option<web4_core::BirthContext>,
        attestations: &[web4_core::Attestation],
        resolve_witness_pubkey: F,
    ) -> Result<Option<web4_core::BirthCertificateRef>>
    where
        F: Fn(&str) -> Option<web4_core::PublicKey>,
    {
        let issuing_society = self.sovereign.lct_id();
        let ts = Utc::now();
        let Some((certificate, evidence)) = crate::witness::build_birth_certificate(
            subject_lct_id,
            citizen_role,
            &issuing_society,
            birth_context,
            attestations,
            ts,
            resolve_witness_pubkey,
        ) else {
            return Ok(None); // quorum not met — no birth (fail-closed)
        };
        // The authoritative record: certificate + backing attestations. Its
        // content hash binds the reference the subject LCT will carry.
        let record = web4_core::CitizenshipRecord {
            certificate,
            attestations: evidence,
        };
        let entry_hash = record.content_hash();
        // Record the record in THIS society's ledger (its witness chain) — the
        // authoritative home. The event data IS the CitizenshipRecord, so a
        // reader re-verifies quorum + re-hashes it against any presented reference.
        let entry = self.append_chain(
            "citizenship.conferred",
            serde_json::json!({
                "citizen": subject_lct_id,
                "record": record,
            }),
        )?;
        // The tamper-evident reference the subject LCT carries in `citizenships`:
        // society + ledger locator (chain position) + content hash.
        Ok(Some(web4_core::BirthCertificateRef {
            issuing_society,
            entry_id: entry.chain_position.to_string(),
            entry_hash,
        }))
    }

    pub fn chain_len(&self) -> u64 {
        self.chain_store.len().unwrap_or(0)
    }

    pub fn recent_chain(&self, limit: u64) -> Vec<ChainEntry> {
        self.chain_store.read_recent(limit).unwrap_or_default()
    }

    /// Resolve a chain-entry pointer — full hash or an abbreviation of it.
    ///
    /// The chain's public identifier is its hash: appeals cite `deny_hash`,
    /// adjudications cite `claim_ref`, mesh notices carry
    /// `hestia://adjudication/<hash>`, and the operating law cites rulings by an
    /// eight-character prefix. Every one of those is a POINTER, and until this
    /// existed no read surface could follow one — `recent_chain` is the only
    /// exposed reader and it is a count-window over the tail, so an entry more
    /// than a few hundred events old was addressable and unreachable at the same
    /// time. That is the filtered-window illusion one level up: the reference
    /// looks resolvable, and the failure to resolve it looks like absence.
    ///
    /// Returns the matches (0, 1, or several on an ambiguous prefix) and lets the
    /// caller report which case it is. `Err` means the pointer was malformed.
    /// Ambiguity is reported, not resolved — but the report must not lie about
    /// its own scale, so this cap bounds the ENTRIES LISTED only; the count
    /// beside them comes from `chain_prefix_match_count` and is uncapped.
    pub const CHAIN_POINTER_LIST_CAP: u64 = 8;

    pub fn chain_by_pointer(&self, hash_or_prefix: &str) -> Result<Vec<ChainEntry>> {
        // Validate BEFORE branching on length. The full-hash arm is an equality
        // match that would happily return "no such entry" for a 64-character
        // non-hash, which is the malformed-reads-as-absent conflation this
        // resolver was written to remove.
        let ptr = crate::storage::chain::validate_hash_pointer(hash_or_prefix)?;
        if ptr.len() == 64 {
            return Ok(self.chain_store.read_by_hash(&ptr)?.into_iter().collect());
        }
        self.chain_store
            .read_by_hash_prefix(&ptr, Self::CHAIN_POINTER_LIST_CAP)
    }

    /// True number of entries a prefix matches, for the ambiguity report only.
    pub fn chain_prefix_match_count(&self, prefix: &str) -> Result<u64> {
        self.chain_store.count_by_hash_prefix(prefix)
    }

    /// Apply an outcome to the trust state for a plugin.
    pub fn apply_outcome(
        &self,
        plugin_id: &str,
        success: bool,
        magnitude: f64,
    ) -> Result<EntityTrust> {
        let ctx = crate::reputation::RepContext {
            // Same reasoning as `tool_record_outcome`: this wrapper takes
            // `success` as a PARAMETER, so it cannot establish whether a
            // failure was member conduct or an environmental one. Held.
            // (Only test callers reach it today; classifying it honestly now
            // means a future production caller inherits the safe answer rather
            // than an inherited claim.)
            class: crate::reputation::DeltaClass::Unclassified,
            role_lct: crate::reputation::V1_CONSTELLATION_ROLE,
            action_type: "outcome",
            action_target: "",
            action_id: "",
            rule_triggered: "",
            reason: if success {
                "outcome:success"
            } else {
                "outcome:failure"
            },
        };
        self.apply_outcome_ctx(plugin_id, success, magnitude, &ctx, None)
    }

    /// Apply an outcome AND emit the trust movement as a role-scoped
    /// `web4_core::r6::ReputationDelta` to the local sink — the local half of the
    /// trust-tensor bridge (P3a; `designs/2026-07-01-trust-tensor-bridge.md`).
    /// The delta is the exact before/after diff, ready to emit to the hub §5.3
    /// projection once a member-emit path exists.
    pub fn apply_outcome_ctx(
        &self,
        plugin_id: &str,
        success: bool,
        magnitude: f64,
        ctx: &crate::reputation::RepContext,
        row: Option<&ChainEntry>,
    ) -> Result<EntityTrust> {
        // Trust accrues to the #403 (instance, role) grain, NOT the plugin type: keyed on the
        // (instance_lct, role_lct) pair so a role's reputation can't be diluted or poisoned by
        // another capacity of the same instance.
        let (base, lct) = self.trust_grain(plugin_id, ctx.role_lct, row);
        self.apply_change(&base, lct.as_deref(), TrustChange::Outcome { success, magnitude }, ctx, row)
    }

    /// The trust grain for `(plugin_id, role)`: `<instance_lct>#<role>` for a mapped member,
    /// `plugin:<id>#<role>` otherwise. Projected from a chain ROW, the LCT is the one the row
    /// recorded at the time — so a replay keys exactly as the live write did, even if the member
    /// was minted after the row.
    fn trust_grain(
        &self,
        plugin_id: &str,
        role_lct: &str,
        row: Option<&ChainEntry>,
    ) -> (String, Option<String>) {
        let lct = match row {
            Some(r) => row_instance_lct(r),
            None => self.member_lct(plugin_id),
        };
        let base = match &lct {
            Some(l) => format!("{l}#{role_lct}"),
            None => format!("plugin:{plugin_id}#{role_lct}"),
        };
        (base, lct)
    }

    /// Apply one trust change. With a `row`, it is a PROJECTION of that chain row: idempotent by
    /// position (an entity already projected through it skips it), clocked by the row, and the
    /// delta is stamped with the row's time — so replaying the chain reproduces it exactly.
    fn apply_change(
        &self,
        key: &str,
        lct: Option<&str>,
        change: TrustChange,
        ctx: &crate::reputation::RepContext,
        row: Option<&ChainEntry>,
    ) -> Result<EntityTrust> {
        let changed = super::state_lock::time_section("trust_store.update", || match (row, change) {
            (Some(r), TrustChange::Outcome { success, magnitude }) => self.trust_store.update_at(
                key, success, magnitude,
                crate::storage::trust::RowAt { pos: r.chain_position, ts: r.timestamp },
            ),
            (Some(r), TrustChange::V3 { dimension, score }) => self.trust_store.update_v3_at(
                key, dimension, score,
                crate::storage::trust::RowAt { pos: r.chain_position, ts: r.timestamp },
            ),
            (None, TrustChange::Outcome { success, magnitude }) => {
                self.trust_store.update_returning_prior(key, success, magnitude).map(Some)
            }
            (None, TrustChange::V3 { dimension, score }) => {
                self.trust_store.update_v3_returning_prior(key, dimension, score).map(Some)
            }
        })?;
        let Some((before, after)) = changed else {
            return self.trust_store.get(key); // already projected through this row
        };
        // LCT-mapping (`repemit-1`): only a member with a durable LCT emits a delta; an unmapped
        // plugin (synthetic or malformed) emits none. Local bookkeeping above runs for everyone.
        if let Some(subject_lct) = lct {
            if let Some(delta) = crate::reputation::delta_from_change(
                subject_lct,
                ctx,
                &before,
                &after,
                row.map(|r| r.timestamp).unwrap_or_else(chrono::Utc::now),
            ) {
                if let Some(line) = crate::reputation::delta_line(&delta) {
                    if let Err(e) = self.trust_store.append_after_trust(&self.reputation_sink(), line) {
                        tracing::warn!("reputation delta not queued: {e:#}");
                    }
                }
            }
        }
        Ok(after)
    }

    /// Local sink for emitted reputation deltas — the ready-to-emit queue and a
    /// `calib`-ready reputation stream (`<home>/reputation-deltas.jsonl`).
    pub fn reputation_sink(&self) -> std::path::PathBuf {
        self.home.join(crate::reputation::SINK_FILE)
    }

    /// The durable trust-store key: the #403 `(instance_lct, role_lct)` grain.
    /// A mapped plugin keys on `<instance_lct>#<role_lct>` — the (subject, role)
    /// pair the hub fold also scopes on. An unmapped / synthetic plugin (no member
    /// LCT — it never emits) still gets a role-scoped local key so bookkeeping
    /// stays coherent. Old `plugin:<id>` trust blobs are legacy: they carried the
    /// degenerate all-sessions-smeared-together grain, so role-scoped trust starts
    /// fresh here rather than migrating that saturated history forward.
    pub fn trust_entity_key(&self, plugin_id: &str, role_lct: &str) -> String {
        match self.member_lct(plugin_id) {
            Some(instance_lct) => format!("{instance_lct}#{role_lct}"),
            None => format!("plugin:{plugin_id}#{role_lct}"),
        }
    }

    /// Read the trust for a specific `(instance, role)` grain.
    pub fn trust_for_role(&self, plugin_id: &str, role_lct: &str) -> EntityTrust {
        let key = self.trust_entity_key(plugin_id, role_lct);
        self.trust_store
            .get(&key)
            .unwrap_or_else(|_| EntityTrust::new(key))
    }

    /// The judgment-axis trust key: `<instance_lct>#<role_lct>#judgment`.
    ///
    /// Judgment outcomes (reversals/overrides) get their OWN trust entity, not a
    /// share of the execution scalar. The calibration join (calibration-prd4)
    /// measured why: execution outcomes arrive ~10³/day/machine and judgment
    /// outcomes ~10⁰/day fleet-wide, so a reversal's dip in a shared `t3_average`
    /// refills within minutes and the estimator stays a constant (pinned at the
    /// 0.8 cap for the entire label era). Keying judgment on its own entity means
    /// ONLY judgment events move it — its timescale is its own, and the estimator
    /// can hold variance across a label window.
    pub fn judgment_entity_key(&self, plugin_id: &str, role_lct: &str) -> String {
        format!("{}#judgment", self.trust_entity_key(plugin_id, role_lct))
    }

    /// Read the judgment-axis trust for a `(instance, role)` grain.
    pub fn judgment_for_role(&self, plugin_id: &str, role_lct: &str) -> EntityTrust {
        let key = self.judgment_entity_key(plugin_id, role_lct);
        self.trust_store
            .get(&key)
            .unwrap_or_else(|_| EntityTrust::new(key))
    }

    /// The adjudicated-V3 grain for an `(instance, role)` pair — Stage 1 of the
    /// T3-from-V3 arc. A DEDICATED entity for the same reason `#judgment`
    /// exists: the ~10^3/day execution stream refills any shared scalar within
    /// minutes, and the execution entity's stored V3 is a saturating action
    /// counter (+0.01/outcome), not value. Only adjudications move this one.
    pub fn adjudicated_entity_key(&self, plugin_id: &str, role_lct: &str) -> String {
        format!("{}#adjudicated", self.trust_entity_key(plugin_id, role_lct))
    }

    /// Read the adjudicated-V3 trust for a grain (receipts + derivation read this).
    pub fn adjudicated_for_role(&self, plugin_id: &str, role_lct: &str) -> EntityTrust {
        let key = self.adjudicated_entity_key(plugin_id, role_lct);
        self.trust_store
            .get(&key)
            .unwrap_or_else(|_| EntityTrust::new(key))
    }

    /// Apply one adjudicated V3 observation to the subject's `#adjudicated`
    /// grain and emit the role-scoped delta (action_type `"adjudication"`
    /// separates the stream in the bridge sink; Stage 4 drains it to the hub).
    pub fn apply_adjudication_ctx(
        &self,
        subject_plugin_id: &str,
        dimension: web4_core::v3::ValueDimension,
        score: f64,
        ctx: &crate::reputation::RepContext,
        row: Option<&ChainEntry>,
    ) -> Result<EntityTrust> {
        let (base, lct) = self.trust_grain(subject_plugin_id, ctx.role_lct, row);
        let key = format!("{base}#adjudicated");
        self.apply_change(&key, lct.as_deref(), TrustChange::V3 { dimension, score }, ctx, row)
    }

    /// Apply a judgment outcome to the judgment-axis entity and emit the delta (same bridge as
    /// [`apply_outcome_ctx`]; `action_type` `"reversal"` separates the stream in the sink).
    pub fn apply_judgment_ctx(
        &self,
        plugin_id: &str,
        success: bool,
        magnitude: f64,
        ctx: &crate::reputation::RepContext,
        row: Option<&ChainEntry>,
    ) -> Result<EntityTrust> {
        let (base, lct) = self.trust_grain(plugin_id, ctx.role_lct, row);
        let key = format!("{base}#judgment");
        self.apply_change(&key, lct.as_deref(), TrustChange::Outcome { success, magnitude }, ctx, row)
    }

    /// TRUST IS A PROJECTION OF THE CHAIN (#1271): re-apply every trust-affecting row from
    /// position `from`, through the same functions the live writes use. Idempotent per entity
    /// (`through`), so it is safe over rows the cache already holds. Returns rows applied.
    pub fn replay_trust_projection(&self, from: u64) -> Result<u64> {
        let mut pos = from;
        let mut applied = 0u64;
        loop {
            let rows = self.chain_store.read_from(pos, 2000)?;
            if rows.is_empty() {
                break;
            }
            for r in &rows {
                if self.project_trust_row(r)? {
                    applied += 1;
                }
                pos = r.chain_position + 1;
            }
        }
        Ok(applied)
    }

    /// The trust change one chain row carries, derived from the row's content alone — the same
    /// rule every live write path follows. `true` if the row carries one.
    fn project_trust_row(&self, r: &ChainEntry) -> Result<bool> {
        use crate::reputation::{DeltaClass, RepContext};
        let d = &r.event_data;
        let st = |k: &str| d.get(k).and_then(serde_json::Value::as_str).unwrap_or("").to_string();
        match r.event_type.as_str() {
            "outcome" => {
                let success = d.get("success").and_then(serde_json::Value::as_bool).unwrap_or(false);
                let magnitude = d.get("magnitude").and_then(serde_json::Value::as_f64).unwrap_or(0.5);
                let (plugin, role, tool, aid) = (st("plugin_id"), st("role_lct"), st("tool_name"), st("action_id"));
                let ctx = RepContext {
                    class: DeltaClass::Unclassified,
                    role_lct: &role,
                    action_type: "tool_execution",
                    action_target: &tool,
                    action_id: &aid,
                    rule_triggered: "",
                    reason: if success { "outcome:success" } else { "outcome:failure" },
                };
                self.apply_outcome_ctx(&plugin, success, magnitude, &ctx, Some(r))?;
                Ok(true)
            }
            t if t == super::decision_witness::DECISION_EVENT || t == "decision_charge_settled" => {
                let settled = t == "decision_charge_settled";
                let has_action = d.get("action_id").and_then(serde_json::Value::as_str).is_some();
                // Which rows charged, live: a keyed row with a charge and no `charge_held_by`
                // (the first charge on its key); a seat row with no action id (adjudicator
                // present); a settle row for an owed legacy charge. A daemon direct-tool deny
                // (no action id, no adjudicator) never charged.
                let spec = if settled {
                    d.get("charge").and_then(super::decision_witness::ChargeSpec::from_settle)
                } else if has_action {
                    if d.get("charge_held_by").is_some() {
                        None
                    } else {
                        super::decision_witness::ChargeSpec::from_row(d)
                    }
                } else if d.get("adjudicator").and_then(serde_json::Value::as_str).is_some() {
                    super::decision_witness::ChargeSpec::from_row(d).map(|mut c| {
                        c.conduct = false;
                        c
                    })
                } else {
                    None
                };
                let Some(c) = spec else { return Ok(false) };
                let (plugin, aid) = (st(if settled { "member" } else { "plugin_id" }), st("action_id"));
                let ctx = RepContext {
                    class: if c.conduct { DeltaClass::Conduct } else { DeltaClass::Unclassified },
                    role_lct: &c.role_lct,
                    action_type: "policy_gate",
                    action_target: &c.tool_name,
                    action_id: &aid,
                    rule_triggered: &c.rule_id,
                    reason: &c.reason,
                };
                self.apply_outcome_ctx(&plugin, false, c.magnitude, &ctx, Some(r))?;
                Ok(true)
            }
            "adjudication" => {
                let Some(score) = d.get("score").and_then(serde_json::Value::as_f64) else {
                    return Ok(false); // deferred: no trust change
                };
                let axis = st("axis");
                let operator = d.pointer("/adjudicated_by/operator").and_then(serde_json::Value::as_bool) == Some(true);
                // The two adjudication doors map axes differently; the row says which door.
                let dimension = if operator {
                    if axis == "validity" { web4_core::v3::ValueDimension::Validity } else { web4_core::v3::ValueDimension::Valuation }
                } else {
                    match crate::server::handler::axis_dimension(&axis) {
                        Some(dim) => dim,
                        None => return Ok(false),
                    }
                };
                let (plugin, role, target) = (st("subject_plugin_id"), st("subject_role"), st("ref"));
                let reason = format!("adjudication:{axis}:{}:{}", st("verdict"), st("method"));
                let ctx = RepContext {
                    class: DeltaClass::Conduct,
                    role_lct: &role,
                    action_type: "adjudication",
                    action_target: &target,
                    action_id: "",
                    rule_triggered: "",
                    reason: &reason,
                };
                self.apply_adjudication_ctx(&plugin, dimension, score, &ctx, Some(r))?;
                Ok(true)
            }
            "reversal" => {
                if d.get("validity_effect").and_then(serde_json::Value::as_str) != Some("refuted") {
                    return Ok(false);
                }
                let magnitude = d.get("magnitude").and_then(serde_json::Value::as_f64).unwrap_or(0.5);
                let (plugin, role, target) = (st("subject_plugin_id"), st("subject_role"), st("ref"));
                let reason = format!("reversal:{}:{}", st("kind"), st("cause"));
                let ctx = RepContext {
                    class: DeltaClass::Conduct,
                    role_lct: &role,
                    action_type: "reversal",
                    action_target: &target,
                    action_id: "",
                    rule_triggered: "",
                    reason: &reason,
                };
                self.apply_judgment_ctx(&plugin, false, magnitude, &ctx, Some(r))?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Read trust for a plugin in the default (member) capacity. Retained for the
    /// non-role-aware call sites (dashboard/tests); role-aware reads should use
    /// [`trust_for_role`].
    pub fn trust(&self, plugin_id: &str) -> EntityTrust {
        self.trust_for_role(plugin_id, crate::reputation::DEFAULT_CONSTELLATION_ROLE)
    }

    pub fn trust_count(&self) -> usize {
        self.trust_store.list().map(|v| v.len()).unwrap_or(0)
    }

    /// Resolve a plugin_id from a session_id provided in tool args. FAIL-CLOSED: an absent or
    /// unresolvable session_id yields None (deny) — never the most-recently-connected session. That
    /// former fallback was ambient authority and it races under exactly the concurrency the session
    /// coordinator manages (same class as the session/own fix, dfe4c6f; §5.5 defect, McNugget). WHO on
    /// the credential path must be an explicit, resolvable session, not whoever connected last.
    pub fn resolve_plugin_id(&self, session_id: Option<&str>) -> Option<String> {
        let uuid = Uuid::parse_str(session_id?).ok()?;
        self.sessions.get(&uuid).map(|s| s.plugin_id.clone())
    }
}

impl ServerState {
    pub(super) fn build_publication(&self) -> crate::server::published::PolicyPublication {
        use crate::server::published::PolicyPublication;
        PolicyPublication {
            version: self.publication_version,
            society: (*self.policy_engine).clone(),
            roles: (*self.role_policy_engines).clone(),
            instances: (*self.instance_policy_engines).clone(),
            instance_grants: (*self.instance_grants).clone(),
            law_gate: (*self.law_gate).clone(),
            policy_lists: self.vault.policy_lists(),
            scope_requests: (*self.scope_requests).clone(),
            standing_scope: (*self.standing_scope).clone(),
            authority_status: *self.authority_status,
            standing_projection_audit: (*self.standing_projection_audit).clone(),
            sessions: self.sessions.directory(),
            gate_capabilities: self.gate_capabilities.clone(),
            chain_durability: self.chain_store.durability().clone(),
            observed_len: self.chain_store.len().unwrap_or(0),
        }
    }

    /// Did any policy input change since the last publication? Clears every dirty bit (all of
    /// them, not short-circuiting, so none stays set into the next release).
    fn take_policy_dirty(&mut self) -> bool {
        let mut d = false;
        d |= self.policy_engine.take_dirty();
        d |= self.role_policy_engines.take_dirty();
        d |= self.instance_policy_engines.take_dirty();
        d |= self.instance_grants.take_dirty();
        d |= self.law_gate.take_dirty();
        d |= self.scope_requests.take_dirty();
        d |= self.standing_scope.take_dirty();
        d |= self.authority_status.take_dirty();
        d |= self.standing_projection_audit.take_dirty();
        let lists_gen = self.vault.policy_lists_generation();
        if lists_gen != self.published_lists_gen {
            self.published_lists_gen = lists_gen;
            d = true;
        }
        d
    }
}

#[cfg(test)]
impl ServerState {
    /// Lose every pending dirty bit — the failure the debug staleness check exists to catch.
    pub(crate) fn forget_policy_dirty_for_test(&mut self) {
        let _ = self.take_policy_dirty();
    }
}

impl super::state_lock::Publish for ServerState {
    type Snapshot = crate::server::published::PolicyPublication;

    fn initial_snapshot(&mut self) -> Self::Snapshot {
        let _ = self.take_policy_dirty();
        self.sessions.apply_pending();
        let p = self.build_publication();
        // B2 (#339): rows are witnessed under the generation of the law in force.
        self.chain_store.set_policy_generation(&p.policy_generation());
        p
    }

    fn on_release(&mut self, slot: &std::sync::RwLock<Arc<Self::Snapshot>>) {
        // DURABLE READS: whatever this holder read or will reply with reflects every chain entry
        // committed so far; its request (if any) must not reply before they are durable.
        if crate::storage::durability::observing_releases() {
            crate::storage::durability::note_observed(
                self.chain_store.durability(),
                self.chain_store.len().unwrap_or(0),
            );
        }
        let dirty = self.take_policy_dirty();
        if dirty {
            self.publication_version += 1;
        }
        if dirty || self.sessions.has_pending() {
            // Build outside the slot's write lock; swap (and apply staged session changes)
            // inside it, so a reader sees one consistent (directory, publication) pair.
            let fresh = if dirty { Some(Arc::new(self.build_publication())) } else { None };
            if let Some(f) = &fresh {
                self.chain_store.set_policy_generation(&f.policy_generation());
            }
            let mut w = slot.write().unwrap_or_else(|p| p.into_inner());
            self.sessions.apply_pending();
            if let Some(f) = fresh {
                *w = f;
            }
            return;
        }
        // THE STALENESS CHECK (debug builds, so every test): nothing was marked dirty, so the
        // published snapshot must equal one built from the live state right now. A mutation that
        // escaped `Watched` fails here, at the release that made it, naming nothing stale.
        #[cfg(debug_assertions)]
        {
            if std::env::var_os("HESTIA_SKIP_PUBLICATION_CHECK").is_none() {
                let current = slot.read().unwrap_or_else(|p| p.into_inner()).clone();
                let fresh = self.build_publication();
                let (a, b) = (fresh.canonical(), current.canonical());
                assert!(
                    a == b,
                    "STALE POLICY PUBLICATION: a policy input changed without passing through                      `Watched` (or the vault list generation). live={a} published={b}"
                );
            }
        }
    }
}

/// One trust change, as a chain row carries it.
#[derive(Clone, Copy)]
enum TrustChange {
    Outcome { success: bool, magnitude: f64 },
    V3 { dimension: web4_core::v3::ValueDimension, score: f64 },
}

/// The member LCT a row recorded for its subject at the time (`instance_lct` on outcome and
/// decision rows, `subject_instance_lct` on adjudications and reversals).
fn row_instance_lct(r: &ChainEntry) -> Option<String> {
    r.event_data
        .get("instance_lct")
        .or_else(|| r.event_data.get("subject_instance_lct"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

/// The daemon's shared state behind its one global lock, instrumented (see `state_lock`).
pub type SharedState = Arc<super::state_lock::StateCell<ServerState>>;

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn make_state() -> (TempDir, ServerState) {
        let dir = TempDir::new().unwrap();
        let vault = Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        let state = ServerState::open(vault, dir.path(), "p").unwrap();
        (dir, state)
    }

    #[test]
    fn legacy_session_json_defaults_to_asserted_identity_basis() {
        let legacy = serde_json::json!({
            "session_id": Uuid::nil(),
            "plugin_id": "legacy-member",
            "host_agent": "legacy-harness",
            "assigned_role": "citizen",
            "constellation_role": "role:constellation:member",
            "soft_lct": "lct:test:legacy",
            "connected_at": "2026-01-01T00:00:00Z",
        });
        let session: Session = serde_json::from_value(legacy).unwrap();
        assert_eq!(session.identity_basis, IdentityBasis::Asserted);
        assert_eq!(session.canonical_principal, None);
        assert_eq!(session.plugin_id, "legacy-member");
    }

    #[test]
    fn identity_basis_wire_names_cover_every_enrollment_class() {
        for (basis, wire) in [
            (IdentityBasis::Asserted, "asserted"),
            (IdentityBasis::Custodial, "custodial"),
            (IdentityBasis::ProofOfPossession, "proof_of_possession"),
            (IdentityBasis::PairedChannel, "paired_channel"),
        ] {
            assert_eq!(serde_json::to_value(basis).unwrap(), wire);
        }
    }

    #[test]
    fn retirement_unreadable_malformed_vault_document_refuses_startup() {
        let dir = TempDir::new().unwrap();
        let mut vault = Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        vault.put_document("members", "retired", b"not json".to_vec()).unwrap();
        assert!(ServerState::open(vault, dir.path(), "p").is_err(),
                "unreadable retirement authority must not be treated as an empty list");
        assert!(!dir.path().join("witness.db").exists(), "refuse before opening writable stores");
    }

    #[test]
    fn retirement_unreadable_sealed_vault_document_refuses_startup() {
        let dir = TempDir::new().unwrap();
        let mut vault = Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        vault.seal_document("members", "retired", b"{}", "other-key").unwrap();
        std::fs::write(dir.path().join("retired-members.json"), br#"{"retired":[]}"#).unwrap();
        assert!(ServerState::open(vault, dir.path(), "p").is_err(),
                "a sealed authority record must not be treated as absent or fall back to legacy");
        assert!(!dir.path().join("witness.db").exists(), "refuse before opening writable stores");
    }

    #[test]
    fn startup_warms_configured_member_lcts_before_any_connect() {
        let dir = TempDir::new().unwrap();
        let vault = Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        let mut initial = ServerState::open(vault, dir.path(), "p").unwrap();
        initial.mark_synthetic("synthetic-seat", 1).unwrap();
        drop(initial);
        let seats = dir.path().join("seats");
        std::fs::create_dir(&seats).unwrap();
        for name in ["alpha-seat", "beta-seat", "_shared", "synthetic-seat"] {
            std::fs::write(seats.join(format!("{name}.env")), "# fixture\n").unwrap();
        }
        std::fs::write(seats.join("not-a-seat.txt"), "# fixture\n").unwrap();

        let vault = Vault::open(dir.path().join("v.enc"), "p".into()).unwrap();
        let state = ServerState::open(vault, dir.path(), "p").unwrap();
        let alpha = state.member_registry.get("alpha-seat").expect("alpha minted at startup");
        let beta = state.member_registry.get("beta-seat").expect("beta minted at startup");
        assert!(alpha.lct_id().starts_with("lct:web4:mb32:"));
        assert!(beta.lct_id().starts_with("lct:web4:mb32:"));
        assert!(state.member_registry.get("_shared").is_none());
        assert!(state.member_registry.get("synthetic-seat").is_none());
        assert!(state.member_registry.get("not-a-seat").is_none());
    }

    #[test]
    fn policy_generation_binds_projection_verdict_not_verification_time() {
        let (_dir, mut state) = make_state();
        let audit = |verified_at| crate::server::standing_scope::ProjectionAudit {
            verified_at,
            matches: true,
            runtime_generation: 7,
            vault_generation: 7,
            runtime_digest: "same-runtime".into(),
            vault_digest: "same-vault".into(),
            divergence: vec![],
        };

        state.standing_projection_audit = crate::server::published::Watched::new(Some(audit(100)));
        let first = state.build_publication();
        let first_generation = first.policy_generation();
        state.standing_projection_audit = crate::server::published::Watched::new(Some(audit(900)));
        let second = state.build_publication();
        let second_generation = second.policy_generation();

        assert_eq!(first.canonical()["standing_projection_audit"]["verified_at"].as_u64(),
                   Some(100));
        assert_eq!(second.canonical()["standing_projection_audit"]["verified_at"].as_u64(),
                   Some(900));
        assert_eq!(first_generation, second_generation);

        let mut assert_moves = |changed: crate::server::standing_scope::ProjectionAudit| {
            state.standing_projection_audit = crate::server::published::Watched::new(Some(changed));
            assert_ne!(first_generation, state.build_publication().policy_generation());
        };
        let mut changed = audit(901);
        changed.matches = false;
        assert_moves(changed);
        let mut changed = audit(901);
        changed.runtime_generation = 8;
        assert_moves(changed);
        let mut changed = audit(901);
        changed.vault_generation = 8;
        assert_moves(changed);
        let mut changed = audit(901);
        changed.runtime_digest = "changed-runtime".into();
        assert_moves(changed);
        let mut changed = audit(901);
        changed.vault_digest = "changed-vault".into();
        assert_moves(changed);
        let mut changed = audit(901);
        changed.divergence = vec!["standing grant differs".into()];
        assert_moves(changed);
    }

    #[test]
    fn retirement_unreadable_malformed_legacy_document_refuses_startup() {
        let dir = TempDir::new().unwrap();
        let vault = Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        std::fs::write(dir.path().join("retired-members.json"), b"not json").unwrap();
        assert!(ServerState::open(vault, dir.path(), "p").is_err(),
                "an unreadable legacy retirement record must not become an empty list");
        assert!(!dir.path().join("witness.db").exists(), "refuse before opening writable stores");
    }

    #[test]
    fn member_registry_unreadable_refuses_startup_before_writable_stores() {
        let dir = TempDir::new().unwrap();
        let mut vault = Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        vault.put_document("members", "registry", b"not json".to_vec()).unwrap();
        let error = match ServerState::open(vault, dir.path(), "p") {
            Err(error) => error,
            Ok(_) => panic!("unreadable member authority must refuse startup"),
        };
        assert!(format!("{error:#}").contains("daemon stopped"), "the refusal needs a recovery step: {error:#}");
        assert!(!dir.path().join("witness.db").exists());
    }

    #[test]
    fn startup_authority_preserves_valid_member_and_retirement() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("v.enc");
        let mut vault = Vault::init(path.clone(), "p".into()).unwrap();
        let mut registry = crate::member_registry::MemberRegistry::default();
        crate::member_registry::ensure_member(&mut vault, &mut registry, "test-seat", false, "", "anchor").unwrap();
        let mut retired = crate::server::retirement::RetirementStore::default();
        retired.retire(crate::server::retirement::RetiredMember {
            plugin_id: "test-seat".into(), retired_at: 1, reason: "synthetic".into(),
            evidence_ref: "test".into(), revoked_paths: vec![], was_active: false,
            retired_by: "test".into(),
        });
        crate::server::retirement::save(&mut vault, &retired).unwrap();
        drop(vault);
        let reopened = Vault::open(path, "p".into()).unwrap();
        let state = ServerState::open(reopened, dir.path(), "p").unwrap();
        assert!(state.retired_members.is_retired("test-seat"));
        assert!(state.member_registry.get("test-seat").is_some());
    }

    /// B2 (#339): the daemon's chain rows are witnessed by the Society key, name the real
    /// key-derived sovereign LCT rather than the placeholder anchor, and bind the published
    /// policy generation — which moves when the law does.
    #[test]
    fn daemon_rows_are_signed_by_the_society_under_the_policy_generation() {
        use super::super::state_lock::Publish;
        let (_dir, mut state) = make_state();
        let snap = state.initial_snapshot();
        let gen0 = snap.policy_generation();
        assert!(gen0.starts_with("policy:sha256:"), "{gen0}");
        let e = state.append_chain("evt", serde_json::json!({"n": 1})).unwrap();
        assert_eq!(e.signer_lct, state.sovereign.lct_id());
        assert_ne!(e.signer_lct, state.sovereign_lct, "the anchor is an alias, not the signer");
        let rec = state.chain_store.signature_for(e.chain_position).unwrap().unwrap();
        assert_eq!(rec.witness_lct, state.sovereign.lct_id());
        assert_eq!(rec.policy_generation, gen0);
        let v = state.chain_store.verify_chain().unwrap();
        assert!(v.link_intact() && v.signatures_authentic(), "{v:?}");

        // A law change moves the generation the next row is witnessed under.
        let mut cfg = state.policy_engine.config().clone();
        cfg.enforce = !cfg.enforce;
        *state.policy_engine = crate::policy::PolicyEngine::new(cfg);
        let gen1 = state.build_publication().policy_generation();
        assert_ne!(gen0, gen1);
        state.chain_store.set_policy_generation(&gen1);
        let e2 = state.append_chain("evt", serde_json::json!({"n": 2})).unwrap();
        let rec2 = state.chain_store.signature_for(e2.chain_position).unwrap().unwrap();
        assert_eq!(rec2.policy_generation, gen1);
    }

    /// #1322 review: daemon startup on a LEGACY chain (unsigned rows, never signed) must not
    /// establish a signing boundary. The witness is not installed, appends stay unsigned, and
    /// activation is left to the explicit migration call.
    #[test]
    fn startup_on_a_legacy_chain_does_not_establish_a_signing_boundary() {
        let dir = TempDir::new().unwrap();
        let vault = Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        {
            let key = crate::storage::storage_key(dir.path(), "p").unwrap();
            let legacy = SqliteChainStore::open(dir.path().join("witness.db"), key).unwrap();
            legacy.append("evt", serde_json::json!({"n": 0}), "lct:old").unwrap();
        }
        let state = ServerState::open(vault, dir.path(), "p").unwrap();
        assert!(state.chain_store.witness_signer().is_none());
        let e = state.append_chain("evt", serde_json::json!({"n": 1})).unwrap();
        assert!(state.chain_store.signature_for(e.chain_position).unwrap().is_none());
        assert_eq!(state.chain_store.signed_from().unwrap(), None);
        let v = state.chain_store.verify_chain().unwrap();
        assert_eq!((v.legacy_unsigned, v.signed_valid), (state.chain_store.len().unwrap(), 0));
        assert!(v.link_intact() && v.signatures_authentic(), "{v:?}");
    }

    fn ctx_for(role: &'static str) -> crate::reputation::RepContext<'static> {
        crate::reputation::RepContext {
            class: crate::reputation::DeltaClass::Conduct,
            role_lct: role,
            action_type: "outcome",
            action_target: "",
            action_id: "",
            rule_triggered: "",
            reason: "outcome:failure",
        }
    }

    /// The re-key: one instance acting in TWO roles accrues trust INDEPENDENTLY.
    /// A mesh-worker's failures must not dilute the interactive-dev reputation of
    /// the same plugin instance (the seam this closes).
    #[test]
    fn trust_is_scoped_per_instance_role_not_per_plugin() {
        let (_dir, state) = make_state();
        let mw = "role:constellation:mesh-worker";
        let dev = "role:constellation:interactive-dev";
        // Same plugin, mesh-worker role: two failures.
        state
            .apply_outcome_ctx("claude-code", false, 0.8, &ctx_for(mw), None)
            .unwrap();
        let mw_trust = state
            .apply_outcome_ctx("claude-code", false, 0.8, &ctx_for(mw), None)
            .unwrap();
        // Same plugin, interactive-dev role: one success.
        let dev_trust = state
            .apply_outcome_ctx(
                "claude-code",
                true,
                0.8,
                &crate::reputation::RepContext {
                    reason: "outcome:success",
                    ..ctx_for(dev)
                },
                None,
            )
            .unwrap();
        // Distinct entities: the two roles carry different entity_ids + scores.
        assert_ne!(mw_trust.entity_id, dev_trust.entity_id);
        assert!(
            mw_trust.entity_id.ends_with(mw),
            "got {}",
            mw_trust.entity_id
        );
        assert!(
            dev_trust.entity_id.ends_with(dev),
            "got {}",
            dev_trust.entity_id
        );
        // The mesh-worker's failures did not touch the dev role's trust.
        assert!(
            dev_trust.talent() > mw_trust.talent(),
            "dev(success) {} must outrank mesh-worker(2 failures) {}",
            dev_trust.talent(),
            mw_trust.talent()
        );
        // Same instance underlies both (the shared member LCT prefix).
        let inst = state.member_lct("claude-code").unwrap();
        assert!(mw_trust.entity_id.starts_with(&inst));
        assert!(dev_trust.entity_id.starts_with(&inst));
        // Re-reading by role recovers the same accrued entity.
        assert_eq!(
            state.trust_for_role("claude-code", mw).entity_id,
            mw_trust.entity_id
        );
    }

    #[test]
    fn scope_replay_requires_provenance_not_null_keys() {
        for row in [
            serde_json::json!({}),
            serde_json::json!({"origin": "member_request"}),
            serde_json::json!({"origin": "member_request", "act_digest": null, "request_key": null}),
            serde_json::json!({"act_digest": null, "request_key": null}),
            serde_json::json!({"act_digest": "", "request_key": " "}),
            serde_json::json!({"origin": "member_request", "act_digest": "digest"}),
        ] {
            assert!(scope_origin(&row).is_none(), "{row}");
        }

        let dispatcher = scope_origin(&serde_json::json!({
            "origin": "dispatcher_after_deny", "act_digest": "", "request_key": "",
            "deny_witness": "deny-hash",
        }))
        .unwrap();
        assert_eq!(dispatcher.escalated_from.as_deref(), Some("deny-hash"));

        let legacy = scope_origin(&serde_json::json!({"act_digest": "legacy-digest"})).unwrap();
        assert_eq!(legacy.act_digest, "legacy-digest");
        assert!(scope_origin(&serde_json::json!({
            "origin": "gate_deny", "act_digest": null, "request_key": null,
        }))
        .is_some());
    }

    #[test]
    fn scope_requests_rehydrate_across_a_real_restart() {
        let (dir, state) = make_state();
        let now = crate::server::gate_escalation::now_secs();
        let expires = now + 3600;
        let open = |state: &ServerState, id: &str, plugin: &str, path: &str| {
            state
                .append_chain(
                    "scope_requested",
                    serde_json::json!({
                        "request_id": id,
                        "plugin_id": plugin,
                        "role": "role:constellation:member",
                        "path": path,
                        "reason": format!("need {id}"),
                        "expires_at": expires,
                        "origin": "gate_deny",
                        "rule": "mrh.path",
                        "tool_name": "Edit",
                        "act": format!("Edit -> {path}"),
                        "act_digest": format!("digest-{id}"),
                        "request_key": format!("key-{id}"),
                        "host_session_id": "host-session",
                        "invited_peers": ["codex"],
                        "asker_basis": "session",
                    }),
                )
                .unwrap();
        };
        for (id, path) in [
            ("scope-pending", "/w/pending"),
            ("scope-once", "/w/once"),
            ("scope-live", "/w/live"),
            ("scope-shallow", "/w/shallow"),
            ("scope-refused", "/w/refused"),
            ("scope-reserved", "/w/reserved"),
            ("scope-released", "/w/released"),
            ("scope-spent", "/w/spent"),
            ("scope-revoked", "/w/revoked"),
        ] {
            open(&state, id, "kimi-code", path);
        }
        state
            .append_chain(
                "scope_requested",
                serde_json::json!({
                    "request_id": "scope-expired",
                    "plugin_id": "kimi-code",
                    "path": "/w/expired",
                    "reason": "already terminal",
                    "expires_at": now - 1,
                }),
            )
            .unwrap();
        for id in ["scope-once", "scope-live", "scope-shallow", "scope-refused", "scope-reserved", "scope-released", "scope-spent", "scope-revoked"] {
            state
                .append_chain(
                    if id == "scope-refused" { "scope_refused" } else { "scope_granted" },
                    serde_json::json!({
                        "request_id": id,
                        "plugin_id": "kimi-code",
                        "path": format!("/w/{}", id.trim_start_matches("scope-")),
                        "granted_by": if id == "scope-refused" { "codex" } else { "dp" },
                        "decision_reason": "reviewed",
                        "expires_at": expires,
                        "once": id != "scope-live" && id != "scope-shallow" && id != "scope-refused" && id != "scope-revoked",
                        "grant_path": format!("/w/{}", id.trim_start_matches("scope-")),
                        "recursive": id != "scope-shallow",
                        "shallow": id == "scope-shallow",
                        "modes": if id == "scope-shallow" { "r" } else { "rwed" },
                        "peer_basis": {"independence": "cross_vendor"},
                    }),
                )
                .unwrap();
        }
        state
            .append_chain(
                "scope_once_reserved",
                serde_json::json!({
                    "request_ids": ["scope-reserved", "scope-released"],
                    "op_key": "operation-1",
                    "reserved_until": now + 600,
                }),
            )
            .unwrap();
        state
            .append_chain(
                "scope_once_released",
                serde_json::json!({"request_ids": ["scope-released"], "op_key": "operation-1"}),
            )
            .unwrap();
        state
            .append_chain(
                "scope_once_spent",
                serde_json::json!({"request_id": "scope-spent", "plugin_id": "kimi-code"}),
            )
            .unwrap();
        state
            .append_chain(
                "scope_revoked",
                serde_json::json!({
                    "request_id": "scope-revoked",
                    "plugin_id": "kimi-code",
                    "revoked_by": "operator",
                    "reason": "no longer needed",
                }),
            )
            .unwrap();
        drop(state);

        let vault = Vault::open(dir.path().join("v.enc"), "p".into()).unwrap();
        let restored = ServerState::open(vault, dir.path(), "p").unwrap();
        assert!(restored.scope_requests.get("scope-pending").is_some_and(|r| {
            r.status(now) == "pending"
                && r.reason == "need scope-pending"
                && r.ext.gate.as_ref().is_some_and(|g| g.act_digest == "digest-scope-pending")
        }));
        assert!(restored.scope_requests.get("scope-once").is_some_and(|r| {
            r.once_spendable(now)
                && r.ext.gate.as_ref().is_some_and(|g| g.act_digest == "digest-scope-once")
                && r.ext.invited_peers == ["codex"]
                && r.ext.granted_path.is_none()
                && !r.recursive
                // A one-time approval is never reach in force: it is spent by the claim verb.
                && !r.is_live(now)
                && !r.grants("/w/once", now)
        }));
        // A grant of REACH is not restored, live or shallow, revoked or not: a live widening
        // ends at restart, and the fold does not read every event that narrows one.
        for id in ["scope-live", "scope-shallow", "scope-revoked"] {
            assert!(!restored.scope_requests.contains_key(id), "{id} was restored");
        }
        assert!(!restored.scope_requests.values().any(|r| r.is_live(now)));
        assert!(restored.scope_requests.get("scope-refused").is_some_and(|r| {
            r.status(now) == "refused" && r.decided_by.as_deref() == Some("codex")
        }));
        assert!(restored.scope_requests.get("scope-reserved").is_some_and(|r| {
            r.status(now) == "reserved"
                && !r.once_spendable(now)
                && r.ext.reserved_by.as_deref() == Some("operation-1")
        }));
        assert!(restored.scope_requests.get("scope-released").is_some_and(|r| {
            r.once_spendable(now) && r.ext.released_at.is_some()
        }));
        assert!(restored.scope_requests.get("scope-spent").is_some_and(|r| {
            r.status(now) == "spent" && !r.once_spendable(now)
        }));
        assert!(!restored.scope_requests.contains_key("scope-expired"));
    }

    /// A `scope_requested` row in the shape `hestia_scope_claim` writes (handler.rs).
    fn scope_open(state: &ServerState, id: &str, path: &str, expires_at: Option<u64>) {
        let mut data = serde_json::json!({
            "request_id": id, "plugin_id": "kimi-code", "role": "role:constellation:member",
            "path": path, "path_as_asked": path, "reason": "need it",
            "origin": "gate_deny", "rule": "mrh.path", "tool_name": "Edit",
            "act": format!("Edit -> {path}"), "act_digest": format!("digest-{id}"),
            "request_key": format!("key-{id}"), "host_session_id": "host-session",
            "subtree": false, "invited_peers": ["codex"], "asker_basis": "session",
        });
        if let Some(e) = expires_at {
            data["expires_at"] = serde_json::json!(e);
        }
        state.append_chain("scope_requested", data).unwrap();
    }

    /// A memory-only `scope_granted` row in the shape `scope_decide` writes (http.rs).
    fn scope_grant_live(state: &ServerState, id: &str, path: &str, expires_at: u64, recursive: bool, modes: &str) {
        state.append_chain("scope_granted", serde_json::json!({
            "request_id": id, "plugin_id": "kimi-code", "path": path,
            "decision_reason": "reviewed", "granted_by": "dp", "via": "operator_session",
            "expires_at": expires_at, "standing": false, "recursive": recursive, "modes": modes,
            "once": false, "grant_path": path, "origin": "gate_deny",
        })).unwrap();
    }

    fn restart(dir: &TempDir, state: ServerState) -> ServerState {
        drop(state);
        let vault = Vault::open(dir.path().join("v.enc"), "p".into()).unwrap();
        ServerState::open(vault, dir.path(), "p").unwrap()
    }

    /// #1400 retires a promoted live grant in memory only (`promoted_at`). The promotion's
    /// `scope_granted` row names the live request and carries no `modes`. Replaying it as a
    /// decision brought the retired read-only live grant back, in force, with every mode.
    #[test]
    fn a_promoted_live_grant_is_not_revived_by_restart() {
        let (dir, state) = make_state();
        let now = crate::server::gate_escalation::now_secs();
        scope_open(&state, "scope-promoted", "/w/promoted", Some(now + 3600));
        scope_grant_live(&state, "scope-promoted", "/w/promoted", now + 3600, false, "r");
        // The promotion's success row, as `scope_promote` writes it.
        state.append_chain("scope_granted", serde_json::json!({
            "request_id": "scope-promoted", "plugin_id": "kimi-code", "path": "/w/promoted",
            "decision_reason": "keep it", "granted_by": "operator", "via": "operator_session",
            "origin": "promoted_from_live", "recursive": false, "standing": true,
            "standing_expires_at": null, "standing_generation": 1, "intent": "h",
            "live_superseded": "scope-promoted",
        })).unwrap();
        let restored = restart(&dir, state);
        assert!(
            !restored.scope_requests.values().any(|r| r.is_live(now)),
            "a retired live grant came back in force"
        );
        assert!(!restored.scope_requests.values().any(|r| {
            r.grants_for("/w/promoted", now, crate::server::grant_modes::Modes::ALL)
        }), "a read-only grant came back with every mode");
    }

    /// `scope_reach_changed` narrows a live grant from recursive to exact. The replay does not
    /// read that event, so a restored live grant would reach the whole tree again.
    #[test]
    fn a_narrowed_live_grant_does_not_come_back_recursive() {
        let (dir, state) = make_state();
        let now = crate::server::gate_escalation::now_secs();
        scope_open(&state, "scope-narrowed", "/w/narrowed", Some(now + 3600));
        scope_grant_live(&state, "scope-narrowed", "/w/narrowed", now + 3600, true, "rwed");
        state.append_chain("scope_reach_changed", serde_json::json!({
            "plugin_id": "kimi-code", "path": "/w/narrowed", "recursive": false, "phase": "terminal",
        })).unwrap();
        let restored = restart(&dir, state);
        assert!(
            !restored.scope_requests.values().any(|r| r.grants("/w/narrowed/deep/child.txt", now)),
            "the operator narrowed this grant to exact; the restart widened it back"
        );
    }

    /// A STANDING decision writes `scope_grant_intent` (with the modes) and then a
    /// `scope_granted` success row with none. The vault carries the grant; the request row
    /// must not come back as a second grant with the default, which is every mode.
    #[test]
    fn a_standing_grant_row_is_not_restored_with_every_mode() {
        let (dir, state) = make_state();
        let now = crate::server::gate_escalation::now_secs();
        scope_open(&state, "scope-standing", "/w/standing", Some(now + 3600));
        state.append_chain("scope_grant_intent", serde_json::json!({
            "request_id": "scope-standing", "plugin_id": "kimi-code", "path": "/w/standing",
            "expires_at": now + 3600, "standing": true, "recursive": false, "modes": "r",
            "once": false, "grant_path": "/w/standing",
        })).unwrap();
        state.append_chain("scope_granted", serde_json::json!({
            "request_id": "scope-standing", "plugin_id": "kimi-code", "path": "/w/standing",
            "asked_path": "/w/standing", "recursive": false, "decision_reason": "read only",
            "granted_by": "dp", "via": "operator_session", "origin": "gate_deny",
            "standing": true, "standing_expires_at": null, "standing_generation": 1, "intent": "h",
        })).unwrap();
        let restored = restart(&dir, state);
        assert!(!restored.scope_requests.values().any(|r| {
            r.grants_for("/w/standing", now, crate::server::grant_modes::Modes::ALL)
        }), "a read-only standing grant's request row came back granting every mode");
    }

    /// A one-time approval REVOKED before the restart stays unspendable after it.
    #[test]
    fn a_revoked_once_approval_stays_revoked_across_restart() {
        let (dir, state) = make_state();
        let now = crate::server::gate_escalation::now_secs();
        scope_open(&state, "scope-once-revoked", "/w/once-revoked", Some(now + 3600));
        state.append_chain("scope_granted", serde_json::json!({
            "request_id": "scope-once-revoked", "plugin_id": "kimi-code", "path": "/w/once-revoked",
            "granted_by": "dp", "expires_at": now + 600, "standing": false, "recursive": false,
            "modes": "rwed", "once": true, "grant_path": "/w/once-revoked",
        })).unwrap();
        state.append_chain("scope_revoked", serde_json::json!({
            "request_id": "scope-once-revoked", "plugin_id": "kimi-code", "path": "/w/once-revoked",
            "reason": "changed my mind", "revoked_by": "operator", "lifetime": "live",
        })).unwrap();
        let restored = restart(&dir, state);
        assert!(restored.scope_requests.get("scope-once-revoked").is_some_and(|r| {
            r.status(now) == "revoked" && !r.once_spendable(now)
        }));
    }

    /// A one-time approval with no recorded claim window is dropped, not given the request's.
    #[test]
    fn a_once_approval_with_no_recorded_expiry_is_not_restored() {
        let (dir, state) = make_state();
        let now = crate::server::gate_escalation::now_secs();
        scope_open(&state, "scope-once-open", "/w/once-open", Some(now + 3600));
        state.append_chain("scope_granted", serde_json::json!({
            "request_id": "scope-once-open", "plugin_id": "kimi-code", "path": "/w/once-open",
            "granted_by": "dp", "once": true,
        })).unwrap();
        let restored = restart(&dir, state);
        assert!(!restored.scope_requests.contains_key("scope-once-open"));
    }

    /// A request approved once in its last minutes outlives the request TTL by the claim
    /// window. The replay must still read its `scope_requested` row: a cutoff of one TTL
    /// dropped the row and the unspent approval with it.
    #[test]
    fn a_late_once_approval_is_inside_the_replay_horizon() {
        let (_dir, state) = make_state();
        let now = crate::server::gate_escalation::now_secs();
        // Rows are stamped `now`; the replay is asked as of TTL + 60s later.
        let later = now + SCOPE_REQUEST_TTL_SECS + 60;
        scope_open(&state, "scope-late", "/w/late", Some(now + SCOPE_REQUEST_TTL_SECS));
        state.append_chain("scope_granted", serde_json::json!({
            "request_id": "scope-late", "plugin_id": "kimi-code", "path": "/w/late",
            "granted_by": "dp", "expires_at": later + 300, "standing": false, "recursive": false,
            "modes": "rwed", "once": true, "grant_path": "/w/late",
        })).unwrap();
        let replay = rehydrate_scope_requests(&state.chain_store, later);
        assert!(replay.ok);
        assert!(replay.requests.get("scope-late").is_some_and(|r| r.once_spendable(later)));
        // And one claim window further on, it is gone.
        let gone = rehydrate_scope_requests(&state.chain_store, later + 301);
        assert!(!gone.requests.contains_key("scope-late"));
    }

    /// #1297 (PR #1709) lets the asker withdraw a pending ask and witnesses it as
    /// `scope_withdrawn`. That row is terminal: a restart must not bring the ask back as pending
    /// (and so approvable), in whichever order the two changes land. The row is in the shape
    /// `tool_scope_withdraw` writes.
    #[test]
    fn a_withdrawn_request_is_not_restored_as_pending() {
        let (dir, state) = make_state();
        let now = crate::server::gate_escalation::now_secs();
        scope_open(&state, "scope-withdrawn", "/w/withdrawn", Some(now + 3600));
        scope_open(&state, "scope-kept", "/w/kept", Some(now + 3600));
        state.append_chain("scope_withdrawn", serde_json::json!({
            "request_id": "scope-withdrawn", "plugin_id": "kimi-code", "path": "/w/withdrawn",
            "requested_because": "need it", "decision_reason": "the probe was mistaken",
            "granted_by": "asker:kimi-code", "withdrawn_by": "kimi-code", "withdrawn_at": now,
            "via": "asker_withdrawal", "expires_at": now + 3600, "origin": "gate_deny",
        })).unwrap();
        // A ruling that names the id AFTER the withdrawal (a late or replayed decide) revives nothing.
        state.append_chain("scope_granted", serde_json::json!({
            "request_id": "scope-withdrawn", "plugin_id": "kimi-code", "path": "/w/withdrawn",
            "granted_by": "dp", "expires_at": now + 600, "standing": false, "recursive": false,
            "modes": "rwed", "once": true, "grant_path": "/w/withdrawn",
        })).unwrap();
        let restored = restart(&dir, state);
        // Nothing to rule on: the decide doors look the id up in this map and refuse an unknown one.
        assert!(
            !restored.scope_requests.contains_key("scope-withdrawn"),
            "a withdrawn ask came back: status {:?}",
            restored.scope_requests.get("scope-withdrawn").map(|r| r.status(now))
        );
        assert!(!restored.scope_requests.values().any(|r| {
            r.path == "/w/withdrawn" && (r.status(now) == "pending" || r.once_spendable(now))
        }));
        // The control: an ask nobody withdrew is still pending.
        assert!(restored.scope_requests.get("scope-kept").is_some_and(|r| r.status(now) == "pending"));
    }

    /// Nothing is inferred from a missing field: a request with no recorded expiry is not
    /// given today's TTL constant.
    #[test]
    fn a_request_with_no_recorded_expiry_is_not_restored() {
        let (dir, state) = make_state();
        scope_open(&state, "scope-no-expiry", "/w/no-expiry", None);
        let restored = restart(&dir, state);
        assert!(!restored.scope_requests.contains_key("scope-no-expiry"));
    }

    #[test]
    fn chain_grows_with_hash_linkage() {
        let (_dir, state) = make_state();
        let e1 = state
            .append_chain("evt1", serde_json::json!({"a": 1}))
            .unwrap();
        let e2 = state
            .append_chain("evt2", serde_json::json!({"b": 2}))
            .unwrap();
        assert_eq!(e1.prev_hash, "0".repeat(64));
        assert_eq!(e2.prev_hash, e1.hash);
        assert_eq!(e1.chain_position, 0);
        assert_eq!(e2.chain_position, 1);
        assert_eq!(state.chain_len(), 2);
    }

    #[test]
    fn trust_evolves_with_outcomes() {
        let (_dir, state) = make_state();
        let t1 = state.apply_outcome("plug-1", true, 0.8).unwrap();
        assert_eq!(t1.action_count, 1);
        assert_eq!(t1.success_count, 1);
        let t2 = state.apply_outcome("plug-1", false, 0.8).unwrap();
        assert_eq!(t2.action_count, 2);
        assert_eq!(t2.success_count, 1);
    }

    #[test]
    fn issue_soft_lct_is_deterministic_given_inputs() {
        let (_dir, state) = make_state();
        let sid = Uuid::new_v4();
        let l1 = state.issue_soft_lct(sid);
        let l2 = state.issue_soft_lct(sid);
        assert_eq!(l1, l2);
        assert!(l1.starts_with("lct:web4:session:"));
    }

    #[test]
    fn member_lct_is_stable_per_plugin_and_distinct_across_plugins() {
        let (_dir, state) = make_state();
        // Same plugin -> same member LCT (stable across sessions), well-formed.
        let a1 = state.member_lct("alice").unwrap();
        let a2 = state.member_lct("alice").unwrap();
        assert_eq!(a1, a2);
        assert!(a1.starts_with("lct:web4:member:"));
        // Distinct plugins -> distinct member LCTs; neither leaks the raw id.
        let b = state.member_lct("bob").unwrap();
        assert_ne!(a1, b);
        assert!(!a1.contains("alice") && !b.contains("bob"));
    }

    /// THE ALIAS GUARD REACHES NOTHING ITS CALL SITES CLAIM. Measured 2026-08-06.
    ///
    /// Three surfaces decide "same entity wearing two names" by comparing
    /// `member_lct(a) == member_lct(b)`, and each cites the same evidence: codex
    /// acting as `codex` while its gate witnesses as `codex-cli`, "the measured case
    /// on this fleet".
    ///
    ///   - `handler.rs` `select_arbiter` pool filter — drops same-entity candidates
    ///   - `handler.rs` `tool_arbitrate_appeal`  — `same_entity` before eligibility
    ///   - `handler.rs` `tool_open_appeals`      — `same_entity` in `you_may_rule`
    ///
    /// None of them can. `member_lct` is sha256 over the TRIMMED RAW STRING (note
    /// `legacy_alias` is derivation provenance, label↔LCT — it does not relate two
    /// members). So the comparison is true iff the two ids are equal after trimming,
    /// which `arbiter::eligibility` clause 1 already refuses on, one line earlier. The
    /// guard's entire reach beyond clause 1 is WHITESPACE, pinned below.
    ///
    /// THE ALIAS IS NOT MISSING — IT IS UNREAD. `derivation::alias_target` resolves
    /// `IDENTITY_ALIAS_EVENT` records, and the chain carries one, witnessed by the
    /// operator 2026-07-26, for precisely `codex-cli → codex`. Its only caller is the
    /// dashboard, for display. So a ratified governance fact about who is one actor
    /// governs nothing on the path whose comments cite it.
    ///
    /// AND THE OBVIOUS WIRING IS A NO-OP. `alias_target` scans a chain window; the
    /// appeal path's is `APPEAL_CHAIN_WINDOW = 20_000`, which on 2026-08-06 reached
    /// back only to 08-01 — the 07-26 alias record had already scrolled out. Passing
    /// the existing window returns None and changes nothing while reviewing like a
    /// fix. A correct repair needs a durable alias index rebuilt at load, as
    /// `member_registry` and `role_registry` already are — not a window scan over a
    /// chain that rotates past governance facts. Assert the EFFECT at the read.
    ///
    /// See `member_lct_is_stable_per_plugin_and_distinct_across_plugins`: the
    /// invariant that makes this guard inert is itself a tested, deliberate property.
    #[test]
    fn the_member_lct_alias_guard_reaches_only_whitespace() {
        let (_dir, state) = make_state();
        let same_entity = |a: &str, b: &str| {
            let (x, y) = (state.member_lct(a), state.member_lct(b));
            x.is_some() && x == y
        };
        // The cited case. Distinct strings => distinct hashes => the guard is silent.
        assert!(
            !same_entity("codex", "codex-cli"),
            "if this ever passes an alias map was added — update the three call-site \
             comments, which have claimed this since before one existed"
        );
        // Nor any other two-names-one-actor shape a reader might assume is covered.
        assert!(!same_entity("claude-code", "claude"));
        assert!(!same_entity("kimi-code", "kimi"));
        // What it DOES add over clause 1's `p.arbiter == p.appellant` string compare.
        assert!(same_entity("codex", " codex "), "trim is the guard's whole reach");
    }

    /// The repair `the_member_lct_alias_guard_reaches_only_whitespace` asked for. That test
    /// still stands, unchanged: `member_lct` equality alone is exactly as inert as it says.
    /// `same_entity` adds the operator's alias records, read without a window.
    #[test]
    fn same_entity_follows_the_operators_alias_and_does_not_forget_it() {
        let (_dir, state) = make_state();
        let alias = crate::derivation::IDENTITY_ALIAS_EVENT;
        assert!(!state.same_entity("codex", "codex-cli"), "no record yet: two members");
        assert!(state.same_entity("codex", " codex "), "what the old guard did reach");

        state
            .append_chain(alias, serde_json::json!({"alias": "codex-cli", "alias_of": "codex", "ref": "t"}))
            .unwrap();
        assert!(state.same_entity("codex", "codex-cli"));
        assert!(state.same_entity("codex-cli", "codex"), "symmetric");
        assert!(!state.same_entity("codex", "claude-code"), "an alias joins two ids, not everyone");

        // Two typos of one id are each other, through their shared target.
        for typo in ["Claude-code", "caude-code"] {
            state
                .append_chain(alias, serde_json::json!({"alias": typo, "alias_of": "claude-code", "ref": "t"}))
                .unwrap();
        }
        assert!(state.same_entity("Claude-code", "caude-code"));

        // ONE level. b -> a and c -> b does not make c the same entity as a.
        state.append_chain(alias, serde_json::json!({"alias": "bb", "alias_of": "aa", "ref": "t"})).unwrap();
        state.append_chain(alias, serde_json::json!({"alias": "cc", "alias_of": "bb", "ref": "t"})).unwrap();
        assert!(state.same_entity("cc", "bb") && state.same_entity("bb", "aa"));
        assert!(!state.same_entity("cc", "aa"), "alias chains are not followed, by design");

        // An id that maps to no member is never asserted to be anyone.
        assert!(!state.same_entity("", "codex") && !state.same_entity("", ""));

        // THE POINT: bury the record under more traffic than any window this path ever used,
        // proportionally -- the read is by type, so distance does not matter.
        for i in 0..500 {
            state
                .append_chain("policy_decision", serde_json::json!({"plugin_id": "codex", "decision": "allow", "n": i}))
                .unwrap();
        }
        assert!(state.same_entity("codex", "codex-cli"), "a ruling does not age out");
    }

    /// THE ARM A LIVE STORE CANNOT REACH: the alias record could not be READ.
    ///
    /// The first cut of `same_entity` documented "fails toward same" and returned `false`
    /// there. At all four call sites `false` is the PERMISSIVE answer -- it says "independent,
    /// eligible" -- so an unreadable chain would have admitted a party as the arbiter of its
    /// own appeal, or as the reviewer of its own escalation. A docstring claiming one
    /// direction over code taking the other, which is the defect class this module's census
    /// exists to make visible. Caught by the GPT seat on PR #1075; the happy-path tests above
    /// cannot see it, because a working store never takes the branch.
    #[test]
    fn an_unreadable_alias_record_excludes_rather_than_admits() {
        use crate::derivation::IDENTITY_ALIAS_EVENT;
        let entry = |alias: &str, of: &str| ChainEntry {
            chain_position: 1,
            hash: "h".into(),
            prev_hash: "p".into(),
            event_type: IDENTITY_ALIAS_EVENT.into(),
            event_data: serde_json::json!({"alias": alias, "alias_of": of}),
            signer_lct: "lct:test".into(),
            timestamp: chrono::Utc::now(),
        };
        let relates = ServerState::alias_relates;

        // READ, and holds nothing: these two ids are two members. `false` is an ANSWER here.
        assert!(!relates("codex", "codex-cli", Some(&[])));
        // READ, and joins them.
        assert!(relates("codex", "codex-cli", Some(&[entry("codex-cli", "codex")])));

        // NOT READ. Every pair reads as one member -- including pairs no operator ever joined,
        // which is the whole point: the answer is unknown, and unknown must not read as
        // independent.
        for (a, b) in [("codex", "codex-cli"), ("claude-code", "kimi-code"), ("x", "y")] {
            assert!(
                relates(a, b, None),
                "an unreadable alias record must EXCLUDE ({a}, {b}) from judging each other, \
                 not admit them: every caller's `true` is the conservative branch"
            );
        }

        // ...and the id that maps to no member is still nobody, decided before the read is
        // even attempted -- an unreadable chain must not conjure an identity for a synthetic.
        let (_dir, state) = make_state();
        assert!(!state.same_entity("", "codex"));
    }

    #[test]
    fn confer_citizenship_records_a_birth_cert_in_the_ledger_only_on_quorum() {
        let (_dir, state) = make_state();
        // a real key-derived subject (R6): the readable stand-in had a 14-char body where a derived id has 52
        let subject_id = web4_core::derive_lct_id(&web4_core::crypto::KeyPair::generate().verifying_key());
        let subject = subject_id.as_str();
        let w: Vec<web4_core::crypto::KeyPair> = (0..3)
            .map(|_| web4_core::crypto::KeyPair::generate())
            .collect();
        let wid: Vec<String> = (0..3).map(|i| format!("lct:web4:member:w{i}")).collect();
        let resolver = {
            let ks: Vec<_> = w.iter().map(|k| k.verifying_key()).collect();
            let wid = wid.clone();
            move |id: &str| wid.iter().position(|x| x == id).map(|i| ks[i].clone())
        };
        let ts = chrono::Utc::now();
        let chain_before = state.chain_len();

        // Below quorum → None, and NOTHING written to the ledger (fail-closed).
        let two: Vec<_> = (0..2)
            .map(|i| crate::witness::attest(subject, &wid[i], ts, &w[i]))
            .collect();
        assert!(
            state
                .confer_citizenship(subject, "lct:web4:role:citizen", None, &two, &resolver)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            state.chain_len(),
            chain_before,
            "no birth on < 3 witnesses = no ledger write"
        );

        // Quorum → the birth cert is recorded in this society's ledger.
        let three: Vec<_> = (0..3)
            .map(|i| crate::witness::attest(subject, &wid[i], ts, &w[i]))
            .collect();
        let cref = state
            .confer_citizenship(subject, "lct:web4:role:citizen", None, &three, &resolver)
            .unwrap()
            .unwrap();
        assert_eq!(cref.issuing_society, state.sovereign.lct_id());
        assert!(
            !cref.entry_hash.is_empty(),
            "reference binds the record content hash"
        );
        assert_eq!(
            state.chain_len(),
            chain_before + 1,
            "conferral wrote one ledger event"
        );
        let recent = state.recent_chain(1);
        assert_eq!(recent[0].event_type, "citizenship.conferred");
        assert_eq!(recent[0].event_data["citizen"], subject);
        // the reference's hash matches the recorded record (tamper-evident bind)
        let record: web4_core::CitizenshipRecord =
            serde_json::from_value(recent[0].event_data["record"].clone()).unwrap();
        assert_eq!(record.content_hash(), cref.entry_hash);
        assert!(
            record.verify_quorum(subject, &resolver),
            "recorded evidence re-verifies"
        );
    }

    #[test]
    fn member_lct_matches_web4core_legacy_derivation_byte_for_byte() {
        // Lockstep contract (hestia-lct-concord 2026-07-10): the alias the hub
        // registry verifies is computed by web4_core::LegacyDerivation::HestiaMember;
        // it MUST reproduce this daemon's member_lct exactly, or a published member
        // LCT's legacy alias fails ingest. Proven here against the live function, not
        // a copy of the formula.
        let (_dir, state) = make_state();
        for plugin in ["alice", "claude-code", "supervisor-timer"] {
            let native = state.member_lct(plugin).unwrap();
            let via_web4core = web4_core::LegacyDerivation::HestiaMember {
                plugin_id: plugin.to_string(),
                sovereign: state.sovereign_lct.clone(),
            }
            .derive();
            assert_eq!(
                native, via_web4core,
                "member_lct must equal the canonical derivation for {plugin}"
            );
        }
    }

    #[test]
    fn operator_bootstrap_is_bounded_and_no_reentry() {
        let (_dir, mut state) = make_state();
        // genesis: empty operator_access → mints exactly one operator
        assert!(!state.vault.policy().operator_access_bootstrapped());
        let first = state.bootstrap_operator_if_genesis().unwrap();
        assert!(first.is_some(), "genesis mints an operator");
        assert!(state.vault.policy().operator_access_bootstrapped());
        assert_eq!(state.vault.policy().operator_access.len(), 1);
        // the credential was written 0600 for the operator to load, and is a
        // valid {lct_id, secret_key_hex} the client can sign with
        let key = state.home.join("operator.key");
        assert!(key.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&key).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(crate::fsperm::is_private(&key).unwrap(), "operator.key is owner-only");
        let staged: Vec<_> = std::fs::read_dir(&state.home)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".operator.key."))
            .collect();
        assert!(staged.is_empty(), "no staged operator key is left behind");
        let cred: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&key).unwrap()).unwrap();
        assert_eq!(cred["lct_id"], first.clone().unwrap());
        assert_eq!(cred["secret_key_hex"].as_str().unwrap().len(), 64); // 32-byte seed hex
        // window shut: re-run is a no-op (no re-entry, no second operator)
        assert!(state.bootstrap_operator_if_genesis().unwrap().is_none());
        assert_eq!(state.vault.policy().operator_access.len(), 1);
    }

    #[test]
    fn member_lct_fails_closed_for_synthetic_and_empty() {
        let (_dir, mut state) = make_state();
        assert!(state.mark_synthetic("conformance-runner", 3).unwrap());
        // Synthetic plugins never map -> no delta will be emitted for them.
        assert!(state.member_lct("conformance-runner").is_none());
        // Malformed / empty ids also fail closed.
        assert!(state.member_lct("").is_none());
        assert!(state.member_lct("   ").is_none());
        // A real member still maps.
        assert!(state.member_lct("claude-code").is_some());
    }

    #[test]
    fn emit_uses_member_lct_not_raw_plugin_id_and_skips_synthetic() {
        use std::io::BufRead;
        let (_dir, mut state) = make_state();
        // A real member: a moving outcome emits a delta whose subject_lct is the
        // mapped member LCT, not the raw plugin_id.
        state.apply_outcome("real-plugin", false, 0.7).unwrap();
        crate::storage::trust::flush_all_for_test();
        let sink = state.reputation_sink();
        let expected = state.member_lct("real-plugin").unwrap();
        crate::storage::trust::flush_all_for_test();
        let lines: Vec<String> = std::fs::File::open(&sink)
            .map(|f| {
                std::io::BufReader::new(f)
                    .lines()
                    .map_while(Result::ok)
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(lines.len(), 1, "one delta emitted for a real member");
        assert!(
            lines[0].contains(&expected),
            "subject_lct is the member LCT"
        );
        assert!(
            !lines[0].contains("real-plugin"),
            "raw plugin_id never leaks"
        );

        // A synthetic member: trust still updates locally, but NO delta is emitted.
        state.mark_synthetic("synthetic-plugin", 3).unwrap();
        state.apply_outcome("synthetic-plugin", false, 0.7).unwrap();
        crate::storage::trust::flush_all_for_test();
        let after: Vec<String> = std::fs::File::open(&sink)
            .map(|f| {
                std::io::BufReader::new(f)
                    .lines()
                    .map_while(Result::ok)
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(
            after.len(),
            1,
            "synthetic plugin emits no delta (fail-closed)"
        );
    }

    #[test]
    fn synthetic_set_persists_across_reopen() {
        let dir = TempDir::new().unwrap();
        let vault_path = dir.path().join("v.enc");

        {
            let vault = Vault::init(vault_path.clone(), "p".into()).unwrap();
            let mut state = ServerState::open(vault, dir.path(), "p").unwrap();
            assert!(state.mark_synthetic("conformance-runner", 3).unwrap());
            assert!(state.mark_synthetic("conformance-runner-py", 3).unwrap());
            // Re-marking the same id is a no-op.
            assert!(!state.mark_synthetic("conformance-runner", 3).unwrap());
            assert!(state.is_synthetic("conformance-runner"));
            assert!(!state.is_synthetic("claude-code"));
        }

        // Reopen with the same home — synthetic set is restored from disk.
        let vault = Vault::open(vault_path.clone(), "p".into()).unwrap();
        let state = ServerState::open(vault, dir.path(), "p").unwrap();
        assert!(state.is_synthetic("conformance-runner"));
        assert!(state.is_synthetic("conformance-runner-py"));
        assert!(!state.is_synthetic("claude-code"));
        assert_eq!(state.synthetic_plugins.len(), 2);
    }

    #[test]
    fn synthetic_mark_writes_once_and_rolls_back_a_failed_insert() {
        let dir = TempDir::new().unwrap();
        let vault_path = dir.path().join("v.enc");
        let vault = Vault::init(vault_path.clone(), "p".into()).unwrap();
        let mut state = ServerState::open(vault, dir.path(), "p").unwrap();
        assert!(state.mark_synthetic("repeat-seat", 3).unwrap());
        std::thread::sleep(std::time::Duration::from_millis(30));
        let before = std::fs::metadata(&vault_path).unwrap().modified().unwrap();
        for _ in 0..5 {
            assert!(!state.mark_synthetic("repeat-seat", 3).unwrap());
        }
        let after = std::fs::metadata(&vault_path).unwrap().modified().unwrap();
        assert_eq!(after, before, "an already-persisted id must not re-encrypt the vault");

        state.vault.set_pre_save_barrier(std::sync::Arc::new(|| Err("injected save failure".into())));
        let err = state.mark_synthetic("retry-seat", 2).expect_err("save must fail");
        assert!(format!("{err:#}").contains("injected save failure"), "{err:#}");
        assert!(!state.is_synthetic("retry-seat"), "the failed insert was not rolled back");
        state.vault.set_pre_save_barrier(std::sync::Arc::new(|| Ok(())));
        assert!(state.mark_synthetic("retry-seat", 1).unwrap(), "the next connect retries");
        assert!(state.is_synthetic("retry-seat"));
    }

    #[test]
    fn corrupt_synthetic_doc_fails_startup_not_open() {
        // A present-but-unparseable synthetic set must abort startup: treating
        // it as empty would drop the member_lct exclusion and mint durable
        // member LCTs for synthetic plugins.
        let dir = TempDir::new().unwrap();
        let vault_path = dir.path().join("v.enc");
        let mut vault = Vault::init(vault_path.clone(), "p".into()).unwrap();
        vault
            .put_document("presence", "synthetic", b"{ not valid json".to_vec())
            .unwrap();
        assert!(ServerState::open(vault, dir.path(), "p").is_err());

        // Same for a corrupt legacy plaintext sidecar (no vault doc present).
        let dir2 = TempDir::new().unwrap();
        let vault2 = Vault::init(dir2.path().join("v.enc"), "p".into()).unwrap();
        std::fs::write(dir2.path().join("synthetic.json"), "][").unwrap();
        assert!(ServerState::open(vault2, dir2.path(), "p").is_err());

        // Absent doc stays a fresh install: empty set, startup succeeds.
        let dir3 = TempDir::new().unwrap();
        let vault3 = Vault::init(dir3.path().join("v.enc"), "p".into()).unwrap();
        let state = ServerState::open(vault3, dir3.path(), "p").unwrap();
        assert!(state.synthetic_plugins.is_empty());
    }

    #[test]
    fn resolve_plugin_id_uses_session_id_when_provided() {
        let (_dir, mut state) = make_state();
        let sid_a = Uuid::new_v4();
        let sid_b = Uuid::new_v4();
        state.sessions.insert(
            sid_a,
            Session {
                session_id: sid_a,
                plugin_id: "alice".into(),
                plugin_version: None,
                host_agent: "x".into(),
                host_agent_version: None,
                assigned_role: "citizen".into(),
                constellation_role: "role:constellation:member".into(),
                role_basis: None,
                identity_basis: crate::server::state::IdentityBasis::Asserted,
                canonical_principal: None,
                soft_lct: "lct:test:a".into(),
                connected_at: Utc::now(),
                host_session_id: None,
                acquired: Default::default(),
            },
        );
        state.sessions.insert(
            sid_b,
            Session {
                session_id: sid_b,
                plugin_id: "bob".into(),
                plugin_version: None,
                host_agent: "x".into(),
                host_agent_version: None,
                assigned_role: "citizen".into(),
                constellation_role: "role:constellation:member".into(),
                role_basis: None,
                identity_basis: crate::server::state::IdentityBasis::Asserted,
                canonical_principal: None,
                soft_lct: "lct:test:b".into(),
                connected_at: Utc::now() + chrono::Duration::seconds(1),
                host_session_id: None,
                acquired: Default::default(),
            },
        );

        assert_eq!(
            state.resolve_plugin_id(Some(&sid_a.to_string())),
            Some("alice".into())
        );
        // FAIL-CLOSED: absent session_id resolves to None, NOT the most-recent session (the ambient-
        // authority fallback was removed — §5.5; a caller that doesn't identify itself gets no identity).
        assert_eq!(state.resolve_plugin_id(None), None);
        // unknown session_id resolves to None (no fallback)
        assert_eq!(
            state.resolve_plugin_id(Some("00000000-0000-0000-0000-000000000000")),
            None
        );
    }

    fn a_grant(member: &str, path: &str) -> crate::server::standing_scope::StandingGrant {
        crate::server::standing_scope::StandingGrant {
            member: member.into(),
            path: path.into(),
            granted_at: 1_000,
            granted_by: "operator".into(),
            reason: "forced-failure fixture".into(),
            expires_at: None,
            request_id: None,
        recursive: false,
        modes: crate::server::grant_modes::Modes::ALL,
        }
    }

    /// Chain-ordered (OLDEST first). `read_recent` returns newest-first, and asserting on its
    /// raw order made a correct implementation look reversed — the assertion was wrong, not
    /// the code. Sorting by `chain_position` here states the property the tests actually mean.
    fn kinds(state: &ServerState) -> Vec<String> {
        let mut es = state.chain_store.read_recent(50).unwrap();
        es.sort_by_key(|e| e.chain_position);
        es.into_iter().map(|e| e.event_type).collect()
    }

    fn position_of(state: &ServerState, hash: &str) -> u64 {
        state
            .chain_store
            .read_recent(50)
            .unwrap()
            .into_iter()
            .find(|e| e.hash == hash)
            .unwrap_or_else(|| panic!("{hash} is not on the chain"))
            .chain_position
    }

    /// THE HAPPY ARM. Both records land, in order, and the success record joins to its intent.
    #[test]
    fn a_durable_grant_witnesses_intent_then_commits_then_success() {
        let (_dir, mut state) = make_state();
        let before = kinds(&state).len();
        let (intent_hash, granted_hash) = state
            .witness_and_commit_standing_grant(
                a_grant("kimi-code", "/w/hestia"),
                serde_json::json!({"plugin_id": "kimi-code", "path": "/w/hestia"}),
            )
            .expect("the happy path commits");

        let ks = kinds(&state);
        let added: Vec<&String> = ks.iter().skip(before).collect();
        assert_eq!(
            added,
            vec!["scope_grant_intent", "scope_granted"],
            "intent must precede success, and both must exist: {ks:?}"
        );
        assert_ne!(intent_hash, granted_hash);
        // The ORDERING invariant, stated directly rather than inferred from list order.
        assert!(
            position_of(&state, &intent_hash) < position_of(&state, &granted_hash),
            "the intent must sit strictly BELOW the success on the chain — that ordering is \
             the whole guarantee: a reader scanning forward can never meet a `scope_granted` \
             whose grant had not yet committed"
        );
        assert!(state.standing_scope.has_live("kimi-code", "/w/hestia", 1_000));

        // The pair must be JOINABLE — an intent nobody can match to its outcome is only half
        // a record.
        let success = state
            .chain_store
            .read_recent(50)
            .unwrap()
            .into_iter()
            .find(|e| e.hash == granted_hash)
            .unwrap();
        assert_eq!(
            success.event_data["intent"].as_str(),
            Some(intent_hash.as_str()),
            "the success record must name the intent it completes"
        );
    }

    /// THE FORCED-FAILURE ARM (GPT review of #462) — the arm the old ordering got wrong.
    ///
    /// Inject the test-only pre-rename vault failure after staging. It fails only this thread's
    /// next vault publication, leaving the witness chain writable and avoiding permissions-based
    /// assumptions that vary by platform or privilege.
    #[test]
    fn a_failed_commit_leaves_an_intent_and_no_scope_granted() {
        let (_dir, mut state) = make_state();

        // Land one good grant first, so the test proves the failure is caused by the
        // injection and not by the mechanism never having worked.
        state
            .witness_and_commit_standing_grant(
                a_grant("kimi-code", "/w/first"),
                serde_json::json!({"plugin_id": "kimi-code", "path": "/w/first"}),
            )
            .expect("control: the mechanism works before the injection");
        let gen_before = state.standing_scope.generation;
        let kinds_before = kinds(&state);

        crate::vault::storage::fail_next_save_before_rename();

        let err = state
            .witness_and_commit_standing_grant(
                a_grant("codex", "/w/second"),
                serde_json::json!({"plugin_id": "codex", "path": "/w/second"}),
            )
            .expect_err("the staged vault write must fail before rename");

        let intent_hash = match err {
            StandingGrantFailure::NotCommitted { intent_hash, .. } => intent_hash,
            other => panic!("expected NotCommitted, got {other:?}"),
        };

        // 1. The store is bit-identical — the grant did NOT come into force.
        assert_eq!(
            state.standing_scope.generation, gen_before,
            "a failed commit must not move the generation"
        );
        assert!(
            !state.standing_scope.has_live("codex", "/w/second", 1_000),
            "the grant must not be live"
        );

        // 2. THE POINT: the chain gained an INTENT and NO `scope_granted`. Under the old
        //    ordering this arm left a `scope_granted` for a grant that never existed — a
        //    phantom widening that every reader, including the reputation fold, would believe.
        let added: Vec<String> = kinds(&state).into_iter().skip(kinds_before.len()).collect();
        assert_eq!(
            added,
            vec!["scope_grant_intent".to_string()],
            "a failed durable grant must leave its INTENT and nothing that claims success"
        );

        // 3. The intent is findable, so the attempt is auditable rather than merely absent.
        let intent = state
            .chain_store
            .read_recent(50)
            .unwrap()
            .into_iter()
            .find(|e| e.hash == intent_hash)
            .expect("the intent must be on the chain");
        assert_eq!(intent.event_data["plugin_id"].as_str(), Some("codex"));
    }
}

#[cfg(test)]
mod scope_peer_window_tests {
    use super::scope_decided_by;

    #[test]
    fn a_peer_routed_request_escalates_to_the_operator_when_the_window_lapses() {
        // invited peers, inside the window: the peers' queue
        assert_eq!(scope_decided_by(true, 2, 1_000, 1_000 + 1_799, 1_800), ("peer", false));
        // exactly at the window and after: escalated to the operator
        assert_eq!(scope_decided_by(true, 2, 1_000, 1_000 + 1_800, 1_800), ("operator", true));
        assert_eq!(scope_decided_by(true, 2, 1_000, 1_000 + 29_000, 1_800), ("operator", true));
    }

    #[test]
    fn a_request_no_peer_was_invited_to_was_always_the_operators() {
        assert_eq!(scope_decided_by(true, 0, 1_000, 1_001, 1_800), ("operator", false));
        assert_eq!(scope_decided_by(false, 3, 1_000, 1_001, 1_800), ("operator", false));
    }
}

/// #1743 step 1: `path_form`'s POSIX dialect must not change what a grant means on Linux. It lives
/// here because `state` is private to `server`.
#[cfg(test)]
mod path_form_agreement {
    use super::normalize_scope_path;
    use crate::path_form::{canonical, Dialect};

    #[test]
    fn the_posix_form_agrees_with_normalize_scope_path_on_absolute_paths() {
        for raw in ["/a//b/../b/c", "/../../etc", "/a/./b/", "/", "/c/Users/x", "/a\\b"] {
            assert_eq!(canonical(raw, Dialect::Posix).unwrap(), normalize_scope_path(raw), "{raw:?}");
        }
    }
}
