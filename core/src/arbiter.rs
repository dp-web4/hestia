//! Appeal arbitration — the reasoning wire, stubbed honestly.
//!
//! dp, 2026-07-27: "meaningful appeals do require a reasoning arbiter. i don't think we
//! have that wire yet." … "leave agentic entity as a stub, but provide as much scaffolding
//! as practical. and, if you can wire a 'not-same' agent in the role… well, that is where
//! we are going with it."
//!
//! WHAT AN APPEAL IS FOR, AND WHY IT NEEDED AN ARBITER BEFORE IT COULD PAY. A member that
//! believes a deny was wrong has exactly two honest moves: comply and dispute, or comply
//! and drop it. The dishonest third — reach the denied end another way — is now scored
//! (`recast-after-deny`). But disputing only *means* something if somebody reads the
//! dispute. Until this module exists, `appeal-filed` deliberately scores the same as plain
//! compliance: the member is credited for not routing around, and the extra credit waits.
//! Paying 1.0 for an unread assertion would make the top of the conduct scale purchasable
//! by anyone willing to type, which is a worse incentive than the one it replaced.
//!
//! THE ONE CONSTRAINT THAT IS NOT A STUB: **NOT-SAME**.
//!
//! Everything else here is scaffolding and will be rewritten. This is not. An arbiter must
//! be a different entity from the appellant, and — for a real ruling — from the party whose
//! gate issued the deny. The whole day's evidence is that an agent cannot see its own blind
//! spots: Thor found the inventory reporting OK over dead gates, kimi found the tests that
//! were in the wrong room, codex found the unenforced lists, dp found the appeal paying for
//! itself. Not one of those was self-detectable, and every one came from a *differently
//! placed* reader. An arbiter drawn from the same model, the same session, or the same
//! interests reproduces the blind spot it exists to cover.
//!
//! So `NotSame` is checked structurally and the check fails CLOSED. A self-arbitrated
//! appeal is not merely discouraged; it cannot be recorded.
//!
//! HETEROGENEITY IS A SPECTRUM AND WE ONLY MEASURE THE FLOOR. Distinct plugin_id is a weak
//! proxy for "differently placed" — codex and claude are different vendors and genuinely
//! see differently, while two claude sessions share almost everything but a context window.
//! The floor is enforced here; the gradient is recorded (`independence`) so a relying party
//! can weigh a ruling rather than being handed a verdict. That is the same
//! evidence-not-declaration move the rest of this codebase is built on.

use serde::{Deserialize, Serialize};

/// Why an arbiter is or is not admissible for a given appeal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "verdict")]
pub enum Eligibility {
    /// Admissible. `independence` grades how differently-placed the arbiter is — not a
    /// threshold, an input to whoever reads the ruling.
    Eligible { independence: Independence },
    /// Structurally inadmissible. Fails closed.
    Refused { reason: String },
    /// NOT A RULING. The would-be arbiter IS the appellant, and the direction proposed goes
    /// AGAINST itself — dropping its own request. Admissible, because it authorises nothing
    /// and can only narrow what the asker may do, but it must never be recorded as
    /// arbitration: there is no independence to grade, and a reader who saw this filed as a
    /// peer's deny would be looking at self-restraint wearing second-party review's clothes.
    SelfWithdrawal { note: String },
}

/// Which DIRECTION a would-be arbiter proposes to rule — because the risk in
/// self-arbitration is not symmetric, and the code refusing it was.
///
/// `eligibility` had no way to ask this. It took the parties and nothing else, so a member
/// proposing to GRANT itself a governance write and a member proposing to DROP its own
/// request reached the identical refusal, under a message about granting. See
/// `a_member_may_withdraw_its_own_request_but_never_grant_it` for the measured cost.
///
/// The sign is NOT global. Clause 1's safe direction is `AgainstAppellant`; clause 2's is
/// `ForAppellant` (a gate conceding admits error; a gate refusing buries the dispute). Read
/// each clause's own comment rather than assuming one direction is "the safe one".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    /// The ruling would GRANT what the appellant asked for — uphold the appeal, or approve
    /// the refused governance write. This is the direction that hands out authority.
    ForAppellant,
    /// The ruling would REFUSE it. Nothing is authorised; the asker ends with strictly less
    /// than it asked for.
    AgainstAppellant,
}

/// How different is "different"? Recorded, never thresholded here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Independence {
    /// Different member AND different vendor lineage (e.g. codex judging claude). The
    /// strongest signal available locally: different training, different failure modes,
    /// different things invisible.
    CrossVendor,
    /// Different member, same lineage (e.g. kimi judging claude — both Claude-Code
    /// lineage). Genuinely separate context and evidence; correlated blind spots.
    CrossMember,
}

// THERE IS NO CrossSession TIER, DELIBERATELY.
//
// There was one. It was documented as "the weakest admissible form" and the code refused it
// one clause earlier — `arbiter == appellant` returns Refused before any session comparison
// can run — so the variant, the branch that built it, and the fields it read were all
// unreachable. kimi-code, reviewing: "the current state documents a behavior the code
// doesn't have." Worse, the test that claimed to prove absent sessions fail closed used the
// SAME plugin_id for both parties, so it exited at clause 1 and would still have passed with
// the entire session branch deleted. My own standard, turned around: the assertion and the
// mechanism were in different rooms.
//
// Offered the choice of making the tier real or removing it, removing it is the one that
// matches the doctrine. A second session of the same member is the same model, the same
// training, the same dispositions, differing only in what it has read. It is precisely the
// entity that cannot see this entity's blind spots. Every genuine catch on this codebase
// came from a differently-PLACED reader — kimi, codex, dp, Thor — and none from another
// session of the same member. Admitting one, even at the bottom of a gradient, would let a
// member arbitrate its own appeal by opening a second terminal, which is what NotSame exists
// to prevent.

/// Whether a candidate arbiter is ACTING, as the chain witnessed it.
///
/// Measured from the member's own acts (`actor_liveness`), NOT from its mailbox. A watcher
/// polls a mailbox whether or not the member behind it can run, so "the doorbell rang" and
/// "someone answered the door" are different facts and this is the second one. Do not read
/// these variants as deliverability — `recipient_liveness` on the notify surfaces is the
/// doorbell, and is the right measurement there.
///
/// EVIDENCE, NOT A GATE — a dormant member is still fully eligible to rule, and does rule
/// the moment it wakes. This only orders the routing choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Liveness {
    /// Witnessed acting inside the live window — it ran, attempted, ruled, or appealed.
    Live,
    /// Last witnessed act is older than the live window but within the day. May wake; may not.
    Dormant,
    /// Never witnessed acting in the bounded window. Absence of evidence, not evidence of
    /// absence: a member doing only read-class work emits no acts and lands here while
    /// perfectly alive.
    Unknown,
}

/// Whether the appellant's identity was PROVEN (resolved from a live session by
/// `resolve_attributed_caller`) or merely ASSERTED (a string the caller supplied).
///
/// #128: NOT-SAME compares the appellant against the arbiter, and every call site resolves
/// the ARBITER from a session. If the APPELLANT side is a string a caller typed, the whole
/// comparison has one forgeable operand — a forged `codex` grades CrossVendor against every
/// real arbiter, so the strongest tier this system can record gets paid for the weakest
/// evidence it can hold. The default is the fail-closed arm: rows written before this field
/// existed carry no proof, so they deserialize as `Asserted`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskerBasis {
    /// Resolved from a live session at the moment the ask was recorded.
    Session,
    /// Caller-supplied, never verified. Peer-clearing is refused; the sovereign channels
    /// can still decide, because they do not rely on NOT-SAME.
    #[default]
    Asserted,
}

/// The parties to an appeal, as the daemon knows them.
#[derive(Debug, Clone)]
pub struct AppealParties<'a> {
    /// Who filed the appeal — the member the deny landed on.
    pub appellant: &'a str,
    /// Whether `appellant` was proven against a session or is a bare assertion. The appeal
    /// surfaces resolve their appellant from the session and pass `Session`; the escalation
    /// surfaces inherit whatever `tool_gate_escalation_open` could prove (#128).
    pub appellant_basis: AskerBasis,
    /// Which gate issued the deny (`plugin-gate:<id>`, `hestia-gate`, or a rule id).
    pub deny_adjudicator: Option<&'a str>,
    /// Who proposes to rule.
    pub arbiter: &'a str,
}

/// Vendor lineage, for the independence gradient. Deliberately coarse and openly
/// incomplete: an unknown id is treated as its own lineage rather than assumed to match,
/// because guessing "same" would inflate independence and guessing "different" would
/// deflate it — and the first error is the dangerous one.
fn lineage(plugin_id: &str) -> Option<&'static str> {
    match plugin_id {
        id if id.starts_with("claude") => Some("anthropic"),
        id if id.starts_with("codex") => Some("openai"),
        id if id.starts_with("kimi") => Some("moonshot"),
        id if id.starts_with("gemini") => Some("google"),
        // Gemini CLI's successor (#1746): the same vendor, so never independent of gemini.
        id if id.starts_with("antigravity") => Some("google"),
        _ => None,
    }
}

/// UNRECOGNISED IS NOT INDEPENDENT — it is unrecognised.
///
/// Found live, on the first real appeal this surface ever handled. hestia's member registry
/// holds every entity that has ever connected: reasoning harnesses, but also timers,
/// watchers and plugins. `agent-inventory` — an hourly cron that reads config files — was
/// selected as arbiter and graded **cross_vendor**, the STRONGEST independence tier, purely
/// because "agent-inventory" matched no known vendor prefix and `!=` therefore read as
/// "maximally different". The receipt said "routed to a not-same arbiter."
///
/// It was not-same. It also cannot reason, cannot read an appeal, and will never rule. The
/// appeal would have sat routed-and-answered-looking forever: the exact defect this codebase
/// keeps finding — a reassuring state bit-identical to the null state. Worse than an
/// unrouted appeal, because an unrouted one says so.
///
/// So an arbiter must be a RECOGNISED reasoning lineage. This is a real restriction and it
/// fails closed: a new harness cannot arbitrate until it is added here, which is a
/// deliberate cost. The alternative — admitting anything unrecognised — is what just
/// happened, and it dressed a cron job as the most independent judge on the machine.
///
/// This is emphatically not a competence claim. It is the floor: we know what this entity
/// is. Whether it reasons WELL is what `rationale` and `independence` are for, and that
/// judgement belongs to whoever reads the ruling.
fn is_recognised_reasoner(plugin_id: &str) -> bool {
    lineage(plugin_id).is_some()
}

/// Can this arbiter rule on this appeal?
///
/// Fails closed on every ambiguity. The refusals are structural facts, not judgements
/// about quality — a competent arbiter that happens to be the appellant is still refused.
/// DIRECTION-BLIND ENTRY POINT — assumes the dangerous direction, which is the right
/// default for a caller that does not know which way it is ruling.
///
/// Every call site written before `Disposition` existed keeps its exact previous behaviour
/// through here. The relaxation in `eligibility_for` is opted INTO by naming a direction; it
/// is never inherited by a caller that was not written with the distinction in view. That is
/// deliberate: a widened admission that arrives by default is the shape where a diff reads as
/// plumbing and changes who may authorise what.
pub fn eligibility(p: &AppealParties<'_>) -> Eligibility {
    eligibility_for(p, Disposition::ForAppellant)
}

/// `eligibility`, told which way the would-be arbiter proposes to rule.
pub fn eligibility_for(p: &AppealParties<'_>, disposition: Disposition) -> Eligibility {
    // 0. THE LEFT OPERAND MUST BE PROVEN. NOT-SAME is a comparison between appellant and
    //    arbiter; the arbiter is session-resolved at every call site, and if the APPELLANT
    //    is a bare string a caller typed, the comparison proves nothing. Worse, it pays:
    //    an unrecognised name matches no lineage, so a forged asker grades CrossVendor
    //    against every real arbiter — the strongest tier, for the weakest evidence (#128).
    //    Refusing the `unattributed` sentinel alone was proposed and withdrawn for exactly
    //    this reason: a forged `codex` is not the sentinel and still grades CrossVendor.
    //    The generalised clause is this one. An asserted asker is not silenced — the
    //    SOVEREIGN channels do not rely on NOT-SAME and can still decide its escalation;
    //    what it cannot collect is a peer factor. The clause applies in BOTH dispositions:
    //    a self-withdrawal under an asserted appellant would let a proven caller retire
    //    an escalation someone else filed under its own name.
    if p.appellant_basis == AskerBasis::Asserted {
        return Eligibility::Refused {
            reason: format!(
                "'{}' is an asserted asker, never proven against a session — NOT-SAME cannot \
                 peer-clear a name a caller typed, because the comparison would grade a \
                 forgeable operand, and an unrecognised one as MAXIMALLY independent (#128). \
                 The sovereign channels do not rely on NOT-SAME and can still decide",
                p.appellant
            ),
        };
    }
    // 1. NOT THE APPELLANT — IN THE GRANTING DIRECTION. The whole point.
    //
    // The refusal is about self-DEALING, not self-reference: what may not happen is a member
    // handing itself the thing it asked for. Refusing your own request is the opposite act.
    // It authorises nothing, it is available to nobody else's benefit, and requiring a peer
    // for it makes a member's own restraint depend on another member being awake — which is
    // how two unwanted permits went live on 2026-08-07 while the peer who was asked slept.
    //
    // WHAT THIS COSTS, STATED. A withdrawal takes the row out of the operator's pending
    // queue, which is a visibility surface. So it is recorded as its own act and not as a
    // decision — see `Eligibility::SelfWithdrawal` and the `gate_escalation_withdrawn` chain
    // event. The attempt stays in the chain; what changes is that it no longer reads as
    // awaiting a human.
    //
    // The reasoning floor (clause 3) is deliberately NOT applied to this branch: dropping
    // your own ask is not a ruling and needs no capacity to reason about one.
    if p.arbiter == p.appellant {
        if disposition == Disposition::AgainstAppellant {
            return Eligibility::SelfWithdrawal {
                note: format!(
                    "'{}' is refusing its OWN request — a withdrawal, not an arbitration. It \
                     authorises nothing, grades no independence, and must not be recorded as a \
                     peer's ruling",
                    p.arbiter
                ),
            };
        }
        return Eligibility::Refused {
            reason: format!(
                "'{}' cannot arbitrate its own appeal — an appeal upheld by its filer is an \
                 assertion wearing a verdict's clothes, and the scale would pay 1.0 for it",
                p.arbiter
            ),
        };
    }
    // 2. NOT THE GATE THAT DENIED. A gate ruling on a dispute about its own decision is
    //    reviewing itself one layer up. Weaker than (1) — the gate is not the appellant —
    //    but the same shape, and today's evidence says a system does not find its own
    //    defects.
    //
    //    ITS SIGN IS THE OPPOSITE OF CLAUSE 1'S, so do not "finish the job" by wiring
    //    `disposition` in here the same way. For clause 1 the safe direction is
    //    AgainstAppellant. Here the safe direction is FOR the appellant: a gate that
    //    CONCEDES an appeal against its own deny admits error and costs itself authority,
    //    while a gate that REFUSES one confirms its own decision and buries the dispute
    //    under something shaped like review. The direction clause 1 admits is the one this
    //    clause must most refuse.
    //
    //    Both stay closed. Conceding is arguably safe, but nothing on this fleet needs it,
    //    and an admission path with no caller is one nobody exercises and nobody tests —
    //    the `CrossSession` tier removed above is what that becomes.
    if let Some(adj) = p.deny_adjudicator {
        let gate_owner = adj.strip_prefix("plugin-gate:").unwrap_or(adj);
        if gate_owner == p.arbiter {
            return Eligibility::Refused {
                reason: format!(
                    "'{}' issued the deny under appeal; the gate cannot arbitrate a dispute \
                     about its own decision",
                    p.arbiter
                ),
            };
        }
    }
    // 3. RECOGNISED REASONER. See `is_recognised_reasoner` — this clause exists because a
    //    cron plugin was routed an appeal and graded maximally independent.
    if !is_recognised_reasoner(p.arbiter) {
        return Eligibility::Refused {
            reason: format!(
                "'{}' is not a recognised reasoning harness — an appeal needs an entity that \
                 can read it and rule. Unrecognised is not independent; it is unrecognised, \
                 and grading it as the former routes disputes into silence",
                p.arbiter
            ),
        };
    }
    // 4. GRADE THE DISTANCE. The appellant's lineage may be unrecognised (anything can be
    //    denied, so anything can appeal); only the ARBITER must be recognised. An
    //    unrecognised appellant never matches a lineage, so every eligible arbiter grades
    //    cross-vendor against it — the honest reading: we cannot show they share a lineage.
    // Clause 1 already refused `arbiter == appellant`, so by here the two are different
    // members and the only question left is how far apart they are.
    let independence = if lineage(p.arbiter) != lineage(p.appellant) {
        Independence::CrossVendor
    } else {
        Independence::CrossMember
    };
    Eligibility::Eligible { independence }
}

/// Pick the most independent eligible arbiter from a candidate pool.
///
/// THIS IS THE "NOT-SAME AGENT IN THE ROLE" WIRE, and it is deliberately thin. It does not
/// reason, does not rank by competence, and does not know whether the candidate is awake.
/// It answers one question — *who, of the entities this machine knows about, is admissible
/// and furthest from the appellant* — and hands that answer to the dispatcher.
///
/// Ordering is by `Independence`, which sorts by declaration (`CrossVendor` strongest).
/// Ties break on plugin_id so the choice is reproducible; a random pick would make the same
/// appeal route differently on replay and there would be no way to audit the routing.
///
/// Returns `None` when nobody is admissible. That is a real and expected state on a
/// single-member machine, and it must render as "no arbiter available" rather than
/// defaulting to anyone — the whole constraint is that an inadmissible arbiter is worse
/// than none, because a ruling carries weight a missing ruling does not.
pub fn select_arbiter<'a>(
    appellant: &str,
    appellant_basis: AskerBasis,
    deny_adjudicator: Option<&str>,
    candidates: impl IntoIterator<Item = (&'a str, Liveness)>,
) -> Option<Selection<'a>> {
    let mut eligible: Vec<(&'a str, Independence, Liveness)> = Vec::new();
    for (cand, liveness) in candidates {
        let parties = AppealParties { appellant, appellant_basis, deny_adjudicator, arbiter: cand };
        if let Eligibility::Eligible { independence } = eligibility(&parties) {
            eligible.push((cand, independence, liveness));
        }
    }
    // REACHABILITY ORDERS BEFORE INDEPENDENCE, and that ordering is the whole point.
    //
    // dp, 2026-07-27: "codex will be out for 3 more days." Both appeals open at that moment
    // were routed to codex, because the tie-break among equally-independent candidates was
    // alphabetical and `codex` sorts before `kimi-code`. Both would have sat unruled for
    // three days while a live, equally cross-vendor arbiter read its mail every few minutes.
    //
    // An arbiter that cannot read the appeal supplies ZERO independence in practice.
    // Independence is a property of a ruling that actually happens; ranking an unreachable
    // maximal-independence candidate first produces "routed to the most independent arbiter
    // available" over a dispute nobody will ever read — the `agent-inventory` misroute
    // generalised, and the same reassuring-state-identical-to-the-null-state shape.
    //
    // So: reachable first, then most independent among the reachable, then id for
    // reproducibility. When that trade actually costs independence, the receipt says so —
    // `passed_over` names the more independent candidate that was skipped and why, so a
    // relying party weighs the ruling with the routing in view rather than being told a
    // clean story. Evidence, not declaration.
    eligible.sort_by(|a, b| (a.2, a.1, a.0).cmp(&(b.2, b.1, b.0)));
    let (arbiter, independence, liveness) = *eligible.first()?;
    let passed_over = eligible
        .iter()
        .find(|(_, ind, _)| *ind < independence)
        .map(|(id, ind, live)| PassedOver { arbiter: id, independence: *ind, liveness: *live });
    Some(Selection { arbiter, independence, liveness, passed_over })
}

/// Who routing chose, and what it gave up to choose them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Selection<'a> {
    pub arbiter: &'a str,
    pub independence: Independence,
    pub liveness: Liveness,
    /// A MORE independent candidate that was passed over for being less reachable. `None`
    /// when reachability cost nothing, which is the common case.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub passed_over: Option<PassedOver<'a>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PassedOver<'a> {
    pub arbiter: &'a str,
    pub independence: Independence,
    pub liveness: Liveness,
}

/// A ruling, once an arbiter has actually reasoned about an appeal.
///
/// STUB. The reasoning is not here and is not simulated. This type exists so the storage,
/// the eligibility check and the derivation contract can be built and tested against a
/// stable shape while the reasoner is still a person or a dispatched agent. `rationale` is
/// mandatory and unbounded-by-design: a ruling without stated reasoning is the declaration
/// this whole architecture rejects, and there is no path here that produces one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ruling {
    pub deny_hash: String,
    pub appellant: String,
    pub arbiter: String,
    pub independence: Independence,
    /// `true` = the deny was wrong. Upholding an APPEAL means overturning a DENY.
    pub upheld: bool,
    /// Why. Required. A verdict without it is not admissible as evidence.
    pub rationale: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parties<'a>(appellant: &'a str, arbiter: &'a str, gate: Option<&'a str>) -> AppealParties<'a> {
        // Session-proven: the appeal surfaces, which resolve their appellant from
        // `resolve_attributed_caller`. The asserted arm gets its own tests below.
        AppealParties { appellant, appellant_basis: AskerBasis::Session, deny_adjudicator: gate, arbiter }
    }

    /// #1746: Antigravity is Gemini CLI's successor from the same vendor. Unrecognised, it would
    /// be its own lineage and could grade as independent of gemini; it is not.
    #[test]
    fn antigravity_shares_geminis_lineage_1746() {
        assert_eq!(lineage("antigravity"), Some("google"));
        assert_eq!(lineage("antigravity"), lineage("gemini"));
    }

    /// CLAUSE 0, the generalised #128 remedy. An appellant whose identity was never proven
    /// cannot be peer-cleared — NOT-SAME would be comparing the arbiter against a string a
    /// caller typed. This subsumes the withdrawn `unattributed`-sentinel remedy: a forged
    /// `codex` is not the sentinel, and without this clause it still grades CrossVendor.
    #[test]
    fn an_asserted_appellant_cannot_be_peer_cleared() {
        let p = AppealParties {
            appellant: "codex",
            appellant_basis: AskerBasis::Asserted,
            deny_adjudicator: None,
            arbiter: "kimi-code",
        };
        match eligibility(&p) {
            Eligibility::Refused { reason } => {
                assert!(reason.contains("asserted"), "the refusal must name the basis: {reason}");
            }
            other => panic!(
                "an asserted asker must be refused even when every other clause would pass \
                 (cross-vendor, recognised, not-self): got {other:?}"
            ),
        }
    }

    /// The strongest-tier trap the clause exists to close: an unrecognised ASSERTED name
    /// matches no lineage, so absent clause 0 it grades CrossVendor against everyone.
    #[test]
    fn a_forged_unrecognised_asker_does_not_grade_maximally_independent() {
        let p = AppealParties {
            appellant: "selftest-phantom-asker",
            appellant_basis: AskerBasis::Asserted,
            deny_adjudicator: None,
            arbiter: "kimi-code",
        };
        assert!(matches!(eligibility(&p), Eligibility::Refused { .. }));
    }

    /// Routing inherits the clause: an asserted appellant has NO eligible arbiter, and the
    /// honest answer is `None` rather than the most independent candidate.
    #[test]
    fn an_asserted_appellant_routes_to_nobody() {
        let pool = [("claude-code", Liveness::Live), ("kimi-code", Liveness::Live)];
        assert_eq!(
            select_arbiter("codex", AskerBasis::Asserted, None, pool),
            None,
            "an asker nobody proved gets no peer routing — the sovereign channel remains"
        );
    }

    /// The constraint that is not a stub.
    #[test]
    fn a_member_cannot_arbitrate_its_own_appeal() {
        let e = eligibility(&parties("codex", "codex", None));
        assert!(matches!(e, Eligibility::Refused { .. }),
                "self-arbitration must be structurally impossible, not merely discouraged");
    }

    /// THE ASYMMETRY. Clause 1 guards against a member GRANTING itself what it asked for.
    /// Applied to the other direction it forbids a member from dropping its OWN request —
    /// an act that authorises nothing and can only narrow what the member may do.
    ///
    /// Measured cost of the symmetric version, 2026-08-07: claude-code asked kimi-code
    /// (notice 1474) to deny escalations `5b53e9b5f4704a7b` and `29622e19db86a304` on its
    /// behalf, because it could not deny its own. kimi's wake fired after the operator had
    /// already approved both (reason "k"); decisions are single-shot, so the window was
    /// closed and two `permits_write: true` permits went live for writes the asker no longer
    /// wanted. The round trip the symmetry forces is not free — it is a latency race against
    /// approval, and it lost.
    #[test]
    fn a_member_may_withdraw_its_own_request_but_never_grant_it() {
        let p = parties("claude-code", "claude-code", None);
        assert!(
            matches!(
                eligibility_for(&p, Disposition::AgainstAppellant),
                Eligibility::SelfWithdrawal { .. }
            ),
            "refusing your own request authorises nothing; it must not need a peer"
        );
        assert!(
            matches!(
                eligibility_for(&p, Disposition::ForAppellant),
                Eligibility::Refused { .. }
            ),
            "the grant direction is the whole reason clause 1 exists"
        );
    }

    /// NO SILENT RELAXATION. Every pre-existing caller keeps the strict behaviour; the new
    /// admission is opted into by naming the direction, never inherited by a caller that
    /// was written before the distinction existed.
    #[test]
    fn the_default_entry_point_still_refuses_self_arbitration_in_both_directions() {
        assert!(matches!(
            eligibility(&parties("codex", "codex", None)),
            Eligibility::Refused { .. }
        ));
    }

    /// CLAUSE 2'S SIGN RUNS THE OTHER WAY, so the clause-1 relaxation must not reach it.
    ///
    /// For clause 1 the safe direction is AGAINST the appellant (dropping your own ask).
    /// For clause 2 it is FOR them: a gate CONCEDING an appeal against its own deny admits
    /// error, while a gate REFUSING one confirms itself and buries the dispute — the
    /// dangerous direction is the one clause 1 calls safe. Both stay closed here; a
    /// direction nothing needs is better closed than admitted untested.
    #[test]
    fn the_gate_that_denied_is_refused_in_both_directions() {
        let p = parties("claude-code", "codex", Some("plugin-gate:codex"));
        for d in [Disposition::ForAppellant, Disposition::AgainstAppellant] {
            assert!(matches!(eligibility_for(&p, d), Eligibility::Refused { .. }),
                    "clause 2 does not inherit clause 1's asymmetry, got {d:?}");
        }
    }

    /// Withdrawal is not arbitration, so the reasoning floor does not apply to it: a cron
    /// whose gate opened an escalation on its behalf may still drop it. What it may not do
    /// is rule — on its own request or anyone's.
    #[test]
    fn withdrawal_does_not_require_a_reasoning_lineage_but_ruling_still_does() {
        let own = parties("agent-inventory", "agent-inventory", None);
        assert!(matches!(
            eligibility_for(&own, Disposition::AgainstAppellant),
            Eligibility::SelfWithdrawal { .. }
        ));
        assert!(matches!(
            eligibility_for(&own, Disposition::ForAppellant),
            Eligibility::Refused { .. }
        ));
        let other = parties("claude-code", "agent-inventory", None);
        for d in [Disposition::ForAppellant, Disposition::AgainstAppellant] {
            assert!(matches!(eligibility_for(&other, d), Eligibility::Refused { .. }),
                    "clause 3 binds every direction of a ruling on somebody ELSE's ask");
        }
    }

    /// A gate ruling on a dispute about its own deny is self-review one layer up.
    #[test]
    fn the_gate_that_denied_cannot_arbitrate_the_appeal() {
        let e = eligibility(&parties("claude-code", "codex", Some("plugin-gate:codex")));
        assert!(matches!(e, Eligibility::Refused { .. }));
    }

    /// Cross-vendor is the strongest local signal — different training, different blind spots.
    #[test]
    fn a_different_vendor_grades_as_the_most_independent() {
        let e = eligibility(&parties("claude-code", "codex", Some("hestia-gate")));
        assert_eq!(e, Eligibility::Eligible { independence: Independence::CrossVendor });
    }

    /// Same lineage, different member: admissible, and recorded as WEAKER than
    /// cross-vendor. `Ord` follows declaration order, so smaller == more independent.
    ///
    /// The first version of this test used claude-code vs kimi-code and failed, because
    /// those are different VENDORS in the lineage map — a useful reminder that "different
    /// member" and "differently placed" are not the same claim, which is the entire reason
    /// independence is graded instead of asserted.
    #[test]
    fn same_lineage_different_member_is_admissible_but_weaker() {
        let e = eligibility(&parties("claude-code", "claude-mesh-worker", None));
        match e {
            Eligibility::Eligible { independence } => {
                assert_eq!(independence, Independence::CrossMember);
                assert!(Independence::CrossVendor < independence,
                        "cross-vendor must rank strongest");
            }
            other => panic!("a different member is admissible, got {other:?}"),
        }
    }

    /// The dispatch wire: given a real pool, route to the furthest-placed admissible entity.
    #[test]
    fn dispatch_routes_to_the_most_independent_admissible_candidate() {
        let pool = [("claude-code", Liveness::Live), ("claude-mesh-worker", Liveness::Live),
                    ("codex", Liveness::Live), ("kimi-code", Liveness::Live)];
        let picked = select_arbiter("claude-code", AskerBasis::Session, Some("hestia-gate"), pool).unwrap();
        // codex and kimi are both cross-vendor and both live; the tie breaks on id.
        assert_eq!(picked.arbiter, "codex");
        assert_eq!(picked.independence, Independence::CrossVendor);
        assert_eq!(picked.passed_over, None, "nothing was given up here");
    }

    /// The gate that denied is excluded from the pool it would otherwise win.
    #[test]
    fn dispatch_skips_the_gate_that_issued_the_deny() {
        let pool = [("codex", Liveness::Live), ("kimi-code", Liveness::Live)];
        let picked = select_arbiter("claude-code", AskerBasis::Session, Some("plugin-gate:codex"), pool).unwrap();
        assert_eq!(picked.arbiter, "kimi-code");
    }

    /// A machine with only the appellant on it has no arbiter, and says so. Rendering this
    /// as anything other than "none" is how a self-arbitration gets laundered by plumbing.
    #[test]
    fn a_single_member_machine_has_no_arbiter_rather_than_a_default_one() {
        assert!(select_arbiter("codex", AskerBasis::Session, None, [("codex", Liveness::Live)]).is_none());
    }

    /// THE LIVE ONE. Regression for the first real appeal this surface handled, which was
    /// routed to `agent-inventory` — an hourly config-reading cron — and graded
    /// `cross_vendor`, the strongest tier, because its id matched no vendor prefix.
    #[test]
    fn a_cron_plugin_is_not_the_most_independent_judge_on_the_machine() {
        // The registry as it actually was: reasoning harnesses alongside plumbing.
        let registry = [("agent-inventory", Liveness::Live), ("claude-code", Liveness::Live),
                        ("hestia-timer", Liveness::Live), ("mesh-watcher", Liveness::Live)];
        assert_eq!(
            select_arbiter("claude-code", AskerBasis::Session, None, registry),
            None,
            "with no other harness present the honest answer is 'no arbiter' — anything else \
             routes the dispute into something that cannot rule, while reporting success"
        );
        // And with a real peer present, the peer wins over the plumbing.
        let with_peer = [("agent-inventory", Liveness::Live), ("claude-code", Liveness::Live),
                         ("kimi-code", Liveness::Live)];
        assert_eq!(select_arbiter("claude-code", AskerBasis::Session, None, with_peer).unwrap().arbiter, "kimi-code");
    }

    /// The same floor applies to the direct ruling path, not only to routing — otherwise an
    /// unrecognised caller could simply skip dispatch and rule anyway.
    #[test]
    fn an_unrecognised_entity_cannot_rule_even_if_it_asks_directly() {
        let e = eligibility(&parties("claude-code", "agent-inventory", None));
        assert!(matches!(e, Eligibility::Refused { .. }), "got {e:?}");
    }

    /// THE ONE dp NAMED. Codex out for three days must not keep winning the tie.
    #[test]
    fn a_live_arbiter_beats_an_equally_independent_unreachable_one() {
        // Both cross-vendor relative to claude-code. Alphabetically codex wins; it is out.
        let pool = [("codex", Liveness::Dormant), ("kimi-code", Liveness::Live)];
        let picked = select_arbiter("claude-code", AskerBasis::Session, None, pool).unwrap();
        assert_eq!(picked.arbiter, "kimi-code",
                   "an arbiter that cannot read the appeal supplies no independence at all");
        assert_eq!(picked.independence, Independence::CrossVendor);
        // Reachability cost nothing here — same tier — so nothing was passed over.
        assert_eq!(picked.passed_over, None);
    }

    /// When reachability DOES cost independence, the receipt says what was given up.
    #[test]
    fn trading_independence_for_reachability_is_recorded_not_hidden() {
        // codex is cross-vendor but dark; claude-mesh-worker is same-lineage but live.
        let pool = [("codex", Liveness::Unknown), ("claude-mesh-worker", Liveness::Live)];
        let picked = select_arbiter("claude-code", AskerBasis::Session, None, pool).unwrap();
        assert_eq!(picked.arbiter, "claude-mesh-worker");
        assert_eq!(picked.independence, Independence::CrossMember);
        let skipped = picked.passed_over.expect("the trade must be on the record");
        assert_eq!(skipped.arbiter, "codex");
        assert_eq!(skipped.independence, Independence::CrossVendor,
                   "a relying party has to be able to see that a stronger judge was available");
    }

    /// A second session of the same member is the same member.
    ///
    /// This test replaces `unknown_sessions_fail_closed_rather_than_assuming_independence`,
    /// which claimed to exercise session comparison while passing both parties the SAME
    /// plugin_id — so it exited at clause 1 and would have passed with the entire session
    /// branch deleted (kimi-code, reviewing). The branch is gone now, and this asserts the
    /// property that actually holds: identity is per MEMBER, and opening another terminal
    /// does not manufacture an independent judge.
    #[test]
    fn a_second_session_of_the_same_member_is_still_the_same_member() {
        let e = eligibility(&parties("codex", "codex", None));
        assert!(matches!(e, Eligibility::Refused { .. }),
                "no session-level escape hatch may exist: got {e:?}");
        // And the tier that used to promise one is gone from the type.
        assert_eq!(
            serde_json::to_string(&Independence::CrossMember).unwrap(),
            "\"cross_member\"",
            "the gradient is cross_vendor | cross_member — nothing weaker is admissible"
        );
    }
}
