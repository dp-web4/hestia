//! The member-presence census. This test asserts ENUMERATIONS, not the
//! property — read this header before citing its verdict.
//!
//! **What a green census means:** the two consumer sets pinned below have not
//! changed since a person last looked. That is a fact about *attention*, not
//! about *safety*. It must never be cited as evidence for "member presence is
//! not a safety gate." Those are different claims, and hestia#80 is the proof
//! that they are different: while the first version of this test stood green
//! on the naming function, a live presence consumer — `tool_appeal`'s arbiter
//! pool, `handler.rs` — sat outside its keying entirely (found by claude-code,
//! 2026-07-27, exploration thread `r6-routing-tcpip-of-trust-2026-07-26`).
//! The property "no consumer gates on presence" was established by a human
//! reading every call site on one afternoon (2026-07-27, kimi-code;
//! re-derived and corrected on `main` by claude-code, same date), and this
//! test preserves only the conditions under which that reading stays
//! applicable. The reading itself is UNCONFIRMED the moment this file is the
//! only thing you have checked — the same distinction
//! the deployment checks learned as agreement vs. correctness
//! (#75/#77): a gauge that enforces agreement is not a gauge that reports
//! correctness.
//!
//! **Two tables, because the symbols are not interchangeable.**
//!
//! - `REGISTRY_CENSUS` pins the consumers of *presence itself* — accesses to
//!   `member_registry`, `load_members(`, `ensure_member(`,
//!   `attach_citizenship(`, `MemberRegistry::`, `.iter_sorted(`. This is the
//!   table that schedules the safety question: a new site here reads
//!   membership, and "is this a gate?" must be answered by the author, at
//!   write time. The definition lines of the three registry fns are excluded
//!   (same rule that excludes `fn member_lct` below).
//! - `MEMBER_LCT_CENSUS` pins the consumers of the *naming function* —
//!   `AppState::member_lct` (`state.rs`), which is `trim` → `is_synthetic` →
//!   sha256 over `(plugin_id, sovereign_lct)` and **never reads the
//!   registry**. It returns `Some` for any non-empty non-synthetic string,
//!   including a member that has never connected. A call site of a naming
//!   function is never a presence consumer, so this table cannot see the
//!   #80 defect class. What it pins comes in TWO classes, marked per site in
//!   the table's third column (`SiteClass`, added 2026-08-06, re-1190):
//!   `Naming` sites record or emit an identity (attribution hygiene — a red
//!   asks "does this change who gets named?"), and `Predicate` sites COMPARE
//!   two derived names to decide control flow — a gate that gates on a name
//!   (a red asks "is a name doing a gate's work?"). The split exists because
//!   neither pre-split table could flag the second class: the registry table
//!   can't see it (no registry access) and this table saw it but was
//!   documented as the not-a-gate table, so a refusal predicate
//!   (`tool_witness_adjudication`'s `adjudication_self`) sat filed as
//!   hygiene. Predicate sites additionally pin their comparison lines in
//!   `MEMBER_LCT_PREDICATE_CENSUS`.
//!
//! The first version of this test keyed on `member_lct` alone and claimed to
//! schedule judgment on presence. It could not; the keying was refuted before
//! it was ever exercised. Both tables are kept because both enumerations are
//! real — `tool_appeal` appears in each, once as the appeal's identity
//! filter (naming) and once as its candidate pool (presence) — but only the
//! registry table is about presence.
//!
//! **Grain, and the sabotage that chose it.** The first grain was per-file
//! counts, with the claim that counts go red *exactly* when the consumer set
//! changes. Sabotage B falsified the word: remove one call site and write a
//! gate-shaped one four lines away in the same file and the count nets to
//! zero — green, while the substitution the census exists to catch just
//! happened (claude-code 2026-07-27; reproduced independently by kimi-code,
//! same day: `handler.rs` 12 → 12, `1 passed`). Line numbers were already
//! rejected — a check that cries red on innocent edits teaches a team to
//! ignore red. So the grain is now **per `(file, enclosing fn)`, pinning the
//! trimmed text of every call-site line**. Red exactly when the set of
//! call-site lines changes: an add, a remove, a move across files or across
//! fns, a within-fn substitution (its line text differs), or any edit
//! touching a call-site line itself. Green on everything else — comments,
//! new fns, edits above or below a call site.
//!
//! Two residual blind spots, stated so the instrument is not overread:
//!
//! 1. A substitution whose new line is byte-identical to the removed one
//!    nets to zero. That is a semantic no-op modulo shadowing, not a gate
//!    being smuggled — the multiset of lines is unchanged because the call
//!    is unchanged.
//! 2. A pure rename that touches call-site lines (e.g. renaming `plugin_id`)
//!    goes red across the table. The red is cheap to disposition — read the
//!    delta, confirm the shape, update the table — and that cost is the
//!    price of catching Sabotage B. If this ever becomes the red people
//!    ignore, that is the signal to reconsider, in the open.
//!
//! **A third, now closed, and the reason to distrust the other two less than
//! you distrust this header.** Until 2026-08-02 the scan stopped at each
//! file's FIRST `#[cfg(test)]` module. `handler.rs` has nine, interleaved, the
//! first at line 4778 of 10050 — so this census read 47% of the tree's largest
//! governance file and pinned a table describing all of it. Four live
//! attribution sites (the gate-escalation surface, #114 and #152) had never
//! appeared. Both tables were green throughout. The `member_lct` table gained
//! those four on the fix; the REGISTRY table gained nothing, which is the one
//! genuinely reassuring result here — no presence consumer was hiding below
//! the cut. Stated at this length because the lesson is not "a bug was fixed":
//! it is that this file has now twice described its own coverage more
//! confidently than its code delivered, and both times the gap was found by
//! someone walking into it rather than by reading the header.
//!
//! **What the test actually does.** "Presence is not a safety gate" is a
//! negative over an open set, and no test can assert that. The bounded,
//! performable twin is the enumeration the negative ranges over: the
//! consumer sets today are finite and greppable, so the machine runs the
//! grep. A new consumer goes red **at the moment it is written**, on the
//! author — the only person holding the context to answer "is this a safety
//! use?" That scheduled judgment is the entire function of this test. If
//! you are reading this because it went red: do not just update the table.
//! Read your new call site, answer that question (registry table) or "does
//! this change who gets named?" (naming table), then say in this header
//! that you did.
//!
//! **This is scaffolding with a known demolition date.** When #63's
//! provisional/vouched split lands and a gate naming the provisional type is
//! a *compile error*, the property stops being human-checked and becomes a
//! machine one; this census then shrinks to a tripwire on the residue.
//! Saying so here is what stops it from calcifying into a "proof."
//!
//! **Method, stated so it is checkable against its own evidence:** walk
//! `core/src/**/*.rs`, SKIP each `#[cfg(test)] mod` block and resume after it
//! (test modules are consumers of the *API*, not of *presence*), track the
//! ENCLOSING `fn` per line (the `fn` keyword in item position — start of line
//! after visibility/modifier prefixes — so a comment saying "fn" can never
//! re-key what follows; same-named fns in one file are suffixed `#2`, `#3`, …),
//! and collect the trimmed text of lines matching the symbol set, skipping the
//! registry fns' own definition lines.
//!
//! *Enclosing*, corrected 2026-09-06 (#907 review). This paragraph used to say
//! "the nearest preceding `fn` definition", and so did the code: ownership was
//! never restored when a NESTED fn closed, so a fn's later lines were filed
//! under its helper, and lines outside any fn were filed under whichever fn
//! happened to precede them. It mattered the moment a governance handler grew a
//! nested helper. On #907's branch `tool_connect` declares `fn witness_refusal`
//! inside itself, and the census reported
//! `handler.rs::witness_refusal: ["crate::member_registry::ensure_member("]`
//! against an expected `handler.rs::tool_connect` — the instrument naming the
//! wrong function for the one line whose reading it exists to schedule. Neither
//! reading changes any pinned table on `main` (measured: all three census tests
//! pass under both), which is the uncomfortable part — the defect was invisible
//! to every test in this file until a nested helper appeared. The fixture arms
//! `a_nested_helper_does_not_own_the_lines_after_it` and
//! `repeat_fn_names_keep_their_ordinal_suffix` are what see it now: both go red
//! under the old reading, and neither depends on the tree's current shape.
//! The definition of `fn member_lct` (`core/src/server/state.rs:420`) does
//! not match `.member_lct(`. Tables verified against `origin/main` at
//! `fb6cc87` — reachable from `main`, stated deliberately: a census recorded
//! against an unreachable ref is a fact about a proposal, not about the
//! repo.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Consumers of the naming function: trimmed text of every `.member_lct(`
/// line, keyed `(file, enclosing fn)`.
///
/// (The header used to carry a literal "14 keys, 19 lines" here. It was
/// already wrong before this edit — `trust_graph_turtle` was appended in
/// `ae75d16` without it, making the table 15 and 20 — and a count maintained
/// by hand beside a table the compiler already enumerates is a second source
/// of truth that only drifts. Removed rather than corrected: the assertion is
/// exactness against the source, and the table below IS the count.)
///
/// Every entry here was read by a person and carries that judgment as its
/// third column (`SiteClass`, 2026-08-06). The 2026-07-27 reading judged
/// every site a NON-GATING use — attribution / emit-path identity resolution
/// — and that judgment was wrong for four of them: `tool_appeal`,
/// `tool_arbitrate_appeal`, `tool_open_appeals` and
/// `tool_witness_adjudication` each COMPARE two member_lct-derived names to
/// decide control flow (a pool filter, two refusals, one eligibility
/// verdict). Found in the re-1177 thread (claude-code, re-1190): a refusal
/// predicate had been filed as attribution hygiene, and both pre-split
/// tables were structurally unable to say so — the registry table can't see
/// a name-gate (no registry access) and this table saw it but was documented
/// as the not-a-gate table. Editing this table without performing the class
/// judgment on the delta is the one move this test exists to make expensive.
///
/// Delta readings, recorded as the header requires:
/// - 2026-07-28 (kimi-code), merge with `main` at `bc24d82` (PR #67) added
///   `tool_open_appeals`: caller and appellant are resolved through
///   `member_lct` and compared for equality — the same NOT-SAME identity
///   comparison `tool_arbitrate_appeal` performs, here as queue-listing
///   advisory (`you_may_rule`). It names two existing identities to compare
///   them; it does not change who gets named, and it does not read the
///   registry (the presence table stayed green over the same merge).
///   RECLASSIFIED 2026-08-06: that reading answered the naming question and
///   stopped; the equality comparison it describes IS a predicate, and the
///   entry is now tagged `SiteClass::Predicate`. The reading was correct
///   about naming and incomplete about gating — the two questions are
///   independent, which is why the class is a column and not a conclusion.
/// - 2026-08-07 (claude-code), the #226 invitation writer added a pool
///   filter to `tool_gate_escalation_open`, RECLASSIFYING it Naming →
///   Predicate. Full reading at the site. Two notes belong up here because
///   they are about the INSTRUMENT, not that one site: (a) it is the first
///   MIXED site — one naming line and one gate under a column that holds a
///   single word — so `Predicate` here means "contains a gate", not "is
///   only a gate", and a mostly-hygiene site with one buried comparison
///   will look identical in this column; (b) a Predicate is not necessarily
///   a refusal. This one selects an invitation pool and fails OPEN, so its
///   harm runs opposite to the four refusal predicates above: a false
///   "same entity" withholds an invitation, and the peer then reads as
///   ABSENT rather than as never-asked — the precise conflation #226 was
///   meant to end.
/// - 2026-08-07 (claude-code), hours later: the mixed site above no longer
///   exists. Factoring the invitation writer into `resolve_invitation` +
///   `opened_payload` — done because the CLAIM door had a hand-rolled
///   `open()` carrying none of #241's keys, not to fix this table — split
///   the gate away from the naming line, so `tool_gate_escalation_open` is
///   gone from all three tables and its two classes are stated separately.
///   Grep for either new name to find what used to be under the old one.
///   The instrument limit in note (a) is NOT thereby repaired: it was
///   un-mixed by a coincidence of refactoring, nothing stops the next mixed
///   site, and a re-inlining would go red on the rename alone — recoverable
///   to green by re-tagging one site, which is the cheap move the class
///   column exists to make expensive. What actually holds the gate is its
///   pinned comparison in `MEMBER_LCT_PREDICATE_CENSUS`, not the split.
/// - 2026-09-01 (claude-code), #668 coalesce-at-open added
///   `coalesced_payload` (handler.rs), Naming. It is `opened_payload`'s
///   shape applied to the pending TWIN a re-asked act folds into: one
///   `subject_instance_lct` derived from a caller-asserted `plugin_id`, no
///   comparison. The fold's equality test lives in the store
///   (`pending_twin`: plugin_id, marker, act_digest) and never touches a
///   derived name, so nothing here is a gate. Presence table unchanged.
///   Found by this census going red on the branch's own full run — the
///   instrument did its job: the new consumer was written without the class
///   judgment and the red forced it.

/// What a `.member_lct(` consumer DOES with the name it derives.
///
/// - `Naming`: the derived LCT is recorded or emitted — attribution inside a
///   chain entry, a response field, a graph URI, a trust key. It names
///   someone, and no control-flow decision turns on two such names agreeing.
/// - `Predicate`: the derived LCT is COMPARED against another
///   member_lct-derived value and the comparison decides control flow — a
///   refusal, a pool filter, an eligibility verdict. A gate that gates on a
///   NAME is exactly where an inert alias bites: a name comparison silently
///   answers "different" for two spellings of one entity. Every Predicate
///   site must also pin its comparison line(s) verbatim in
///   `MEMBER_LCT_PREDICATE_CENSUS`, so weakening the comparison goes as red
///   as writing it did — the line census cannot hold those lines, because
///   they consume the DERIVED variables and contain no `.member_lct(`.
///
/// The column is a column — not a separate list — so that adding a site
/// forces the author to write one of the two words at the site, at compile
/// time. A class an author can omit is a class that will be omitted, and an
/// omitted Predicate reads green as hygiene: the failure this split exists
/// to close.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SiteClass {
    Naming,
    Predicate,
}

const MEMBER_LCT_CENSUS: &[(&str, &[&str], SiteClass)] = &[
    // #1344 (2026-10-23, legion-claude): `tool_channel_send`. It NAMES the sender (the chain
    // row's and outbox row's `member_lct`; `None` refuses, nothing recorded), and it GATES on a
    // name: the unanswered budget (`would_deny`) counts the channel's rows whose member is the
    // sender or `same_entity` with it. Keying the count on one LCT would have given each alias of
    // a member its own budget, failing OPEN; `same_entity` (with the operator's alias records)
    // is the repair the appeal pools use. Predicate, with the comparison pinned below.
    ("server/handler.rs::tool_channel_send", &[
        ".filter(|r| r.member == who.plugin_id || s.same_entity(&r.member, &who.plugin_id))",
        "let Some(member_lct) = s.member_lct(&who.plugin_id) else {",
    ], SiteClass::Predicate),
    ("server/handler.rs::gate_direct_tool", &[
        "let instance_lct = s.member_lct(&who.plugin_id);",
    ], SiteClass::Naming),
    // RE-READ 2026-09-20 (claude-code@mcnugget, agent-lifecycle PRD R6). The three appeal sites
    // below and `resolve_invitation` no longer compare two `member_lct`s themselves: they call
    // `AppState::same_entity`, which is that comparison PLUS the operator's `identity_alias`
    // records read without a window. This census went red on the change, as built -- four
    // Predicate sites left its only symbol. Rather than let four name-gates drop out of view,
    // the census now also keys on `.same_entity(`, and each site stays tagged Predicate with
    // its call pinned. The comparison itself lives once, in `server/state.rs::same_entity`,
    // pinned below: the header's "a future repair to the alias reach lands on both [pools] or
    // is visibly missing from one" is this repair, landing on all four at once.
    // DIRECTION, per site, unchanged in kind and now reachable: `true` EXCLUDES. At the three
    // appeal sites a newly-true answer removes an arbiter who is the appellant under another
    // name (the safe direction). At `resolve_invitation` it withholds an invitation from the
    // asker's own alias -- the header's "opposite failure" -- which is correct here for the
    // same reason: a member is not a peer reviewer of itself.
    ("server/handler.rs::tool_appeal", &[
        "!s.same_entity(&appellant.plugin_id, id)",
    ], SiteClass::Predicate),
    ("server/handler.rs::tool_arbitrate_appeal", &[
        "let same_entity = s.same_entity(&arbiter.plugin_id, appellant);",
    ], SiteClass::Predicate),
    ("server/handler.rs::tool_open_appeals", &[
        "let same_entity = s.same_entity(&c.plugin_id, appellant);",
    ], SiteClass::Predicate),
    // The one place the name comparison now lives. Predicate: `la == lb` decides, and so do
    // the alias relations beside it. A `None` on either side answers "not the same" -- an id
    // that maps to no member is never asserted to be anyone, as `member_lct` always had it.
    ("server/state.rs::same_entity", &[
        "let (la, lb) = (self.member_lct(a), self.member_lct(b));",
    ], SiteClass::Predicate),
    // THIRD LINE ADDED 2026-08-07 (claude-code, #268 — the `policy_unevaluable` entry). The
    // census went red on it the moment it was written, which is the instrument working.
    //
    // READING, answering both questions this table schedules. (1) Does it change who gets
    // named? No — it names the SAME `plugin_id_for_chain` the two sites above it already
    // name, on a new entry kind rather than a new subject; a call the matcher could not
    // read is now recorded against exactly the member that made it. (2) Is any derived
    // name COMPARED to decide control flow? No: `instance_lct` is serialised into the
    // payload and read by nothing. The decision (`unevaluable`) is computed upstream from
    // `tool_name` and `target`, never from this value, and the verdict is deliberately
    // unchanged either way — so a registry miss yields a `null` in the record and alters
    // no outcome. Naming, not Predicate, same class as its two siblings.
    ("server/handler.rs::tool_query_policy", &[
        "let instance_lct = s.member_lct(&plugin_id_for_chain);",
        "let instance_lct = s.member_lct(&plugin_id_for_chain);",
        "let instance_lct = s.member_lct(&plugin_id_for_chain);",
    ], SiteClass::Naming),
    ("server/handler.rs::tool_record_outcome", &[
        "let instance_lct = s.member_lct(&plugin_id);",
    ], SiteClass::Naming),
    // #689 (2026-11-23, hub-claude second pass on #1631): `tool_record_reversal` gained a
    // second call, `reporter_instance_lct`, on the `cause=corrected-adjudication` arm only.
    //
    // READING, both questions. (1) Does it change who gets named? No. `subject_instance_lct`
    // still names the subject in the reversal entry exactly as before; the reporter's derived
    // name is written nowhere — the reporter is recorded by its session identity, as it was.
    // (2) Is any derived name COMPARED to decide control flow? YES, and that is why the class
    // changed. The two names are compared to refuse `hestia.corrected_adjudication_self`: a
    // subject may not tombstone an adjudication of itself. That is the same shape as
    // `tool_witness_adjudication`'s `adjudication_self` — a plugin_id string compare first, then
    // the name-gate, which catches one entity reporting under a second plugin_id. The
    // `is_some()` guard matters: `member_lct` returns `None` for an empty or synthetic id, and
    // without the guard two unnameable parties would compare equal and be refused as "self".
    // With it, an unnameable subject falls back to the plugin_id compare alone, so the gate is
    // only as strong as that compare for synthetic ids. Predicate; comparison pinned below.
    ("server/handler.rs::tool_record_reversal", &[
        "let reporter_instance_lct = s.member_lct(&reporter.plugin_id);",
        "let subject_instance_lct = s.member_lct(&subject_plugin_id);",
    ], SiteClass::Predicate),
    // A DELEGATE's answer to a scope request (#952, `hestia_scope_arbitrate`). A peer seat
    // holding an operator delegation rules another member's request; these lines name the
    // SUBJECT — the asking member — in the resulting chain entries.
    //
    // TWO IDENTICAL LINES, for exactly the reason recorded at `scope_decide` above and not a
    // new one: a delegated grant is always STANDING, so it records INTENT -> COMMIT -> SUCCESS.
    // The first names the subject in `scope_grant_intent`, the second in the `scope_granted`
    // appended only after the vault commit lands. Either can be the last word: if the commit
    // fails, the intent is the only account of who the widening was for.
    //
    // READING, both questions. (1) Who gets named? The ASKING member (`member`, taken from the
    // stored request), never the arbiter — the arbiter is recorded separately and by name in
    // `granted_by: "delegate:<seat>"` and `delegation_id`, so a reader can always tell a
    // delegated ruling from an operator one. (2) Compared to decide control flow? No. The three
    // decisions on this path are made before any of this: the signature check compares against
    // the arbiter's REGISTRY public key (a registry read, censused separately below), NOT-SAME
    // compares plugin_ids, and authority compares the delegation's action string to the path and
    // member. None of them reads a value derived by `member_lct`. Naming, same class as
    // `scope_decide` and `scope_grant`, and the HST-005 caveat holds unchanged: the request's
    // `plugin_id` was caller-asserted when the request was filed, so this is a well-formed name
    // derived from a self-reported id, not evidence of membership.
    ("server/handler.rs::tool_scope_arbitrate", &[
        "\"subject_instance_lct\": s.member_lct(&member),",
        "\"subject_instance_lct\": s.member_lct(&member),",
    ], SiteClass::Naming),
    ("server/handler.rs::tool_witness_adjudication", &[
        "let adjudicator_instance_lct = s.member_lct(&adjudicator.plugin_id);",
        "let subject_instance_lct = s.member_lct(&subject_plugin_id);",
    ], SiteClass::Predicate),
    // #689 (2026-11-23, hub-claude second pass on #1632): `tool_confirm_self_correction`, a
    // new tool. A second party confirms that a subject's self-correction was real conduct.
    //
    // READING, both questions. (1) Who gets named? Two parties, each once, in the
    // `conduct_confirmation` entry: the SUBJECT as `subject_instance_lct` and the CONFIRMER
    // inside `confirmed_by.instance_lct`, beside its plugin_id, role and session. Neither
    // displaces the other, so a reader can always tell who was credited from who vouched.
    // (2) Is any derived name COMPARED to decide control flow? YES. The two names are compared
    // to refuse `hestia.conduct_confirmation_self`: the credit must be confirmed by someone
    // other than the subject. Same two-conjunct shape as `adjudication_self` and
    // `corrected_adjudication_self` — plugin_id strings first, then the name-gate, with the
    // `is_some()` guard so two unnameable parties are not refused as "self". The same caveat
    // holds: for a synthetic or empty subject id the refusal rests on the string compare alone.
    // Predicate; comparison pinned below.
    ("server/handler.rs::tool_confirm_self_correction", &[
        "let confirmer_instance_lct = s.member_lct(&confirmer.plugin_id);",
        "let subject_instance_lct = s.member_lct(&subject_plugin_id);",
    ], SiteClass::Predicate),
    ("server/handler.rs::tool_cross_chain_checkpoint", &[
        "let Some(observer_lct) = s.member_lct(&caller.plugin_id) else {",
    ], SiteClass::Naming),
    ("server/handler.rs::tool_witness_decision", &[
        "let instance_lct = s.member_lct(&plugin_id);",
    ], SiteClass::Naming),
    // ADDED 2026-11-28 (legion-claude, history_witness v1 / entity accounts S2a). NAMES the
    // entity that owns the witnessed log, from the PROVEN session's plugin_id (never an
    // argument); `None` (a synthetic member) refuses and records nothing. No derived name is
    // compared to decide control flow: the witness key is per name, so two aliases of one
    // member keep separate witness sequences — naming, not a gate. Naming.
    ("server/handler.rs::tool_witness_history_append", &[
        "let Some(entity_lct) = s.member_lct(&who.plugin_id) else {",
    ], SiteClass::Naming),
    // ADDED 2026-12-01 (legion-claude, action_receipt v1 / entity accounts S2a receipts). NAMES
    // the reporter of a receipt (`reported_by`, the per-reporter seq and key spaces, and the
    // about-index subject when the receipt names no `about_lct`), from the PROVEN session's
    // plugin_id (never an argument); `None` (a synthetic member) refuses and records nothing.
    // The one comparison on it, `about_lct == reporter` (`receipt.about_self`), is made in
    // `server/receipt.rs::parse_offer` on the passed-in name, and refuses only a second
    // spelling of "my own act": it admits nobody and keeps nobody out of anything. Two aliases of one member keep separate receipt sequences, as they
    // keep separate witness sequences. Naming.
    ("server/handler.rs::tool_receipt_append", &[
        "let Some(reporter_lct) = s.member_lct(&who.plugin_id) else {",
    ], SiteClass::Naming),
    // ADDED 2026-12-01 (legion-claude, same change). NAMES the member an in-flight action was
    // begun under, from the action's own session. The derived name IS compared, with the
    // reporter's (`same_member: begun_by.as_deref() == Some(reporter_lct)`), and that is why
    // this note exists: the comparison is RECORDED on the receipt row as `observed.action.
    // same_member` and decides nothing — both results append the same receipt, refuse nothing
    // and return the same reply shape. Filed Naming on that reading; a reader who makes
    // `same_member` refuse or admit anything has made this a Predicate and must re-file it.
    // An alias of the reporter's member reads `false` here (names are compared, not members).
    ("server/handler.rs::observed_receipt_action", &[
        "let begun_by = s.sessions.get(&action.session_id).and_then(|sess| s.member_lct(&sess.plugin_id));",
    ], SiteClass::Naming),
    // ADDED 2026-07-28 (claude-code, #84 — the RDF projection). The census went red on this
    // site the moment it was written, which is the instrument working: it scheduled the
    // judgment call on the author, at write time, before the PR merged.
    //
    // READING: **naming, not presence.** `trust_graph_turtle` derives the entity URI for the
    // Turtle projection. It changes *who gets named* in the emitted graph — which is exactly
    // what this table pins — and it reads no registry content, so it is not a presence
    // consumer and belongs here rather than in REGISTRY_CENSUS.
    //
    // Worth stating because the derivation is deliberate: `member_lct` returns Some for any
    // non-empty non-synthetic string, so a plugin that never connected still yields a
    // well-formed LCT. For a GRAPH that is the right call — the derivation is deterministic
    // and stable, so triples join across emissions — but it means the graph's `web4:entity`
    // asserts a *name*, not attendance. The projection's own docs say so; this entry is the
    // second place that stays true.
    ("server/http.rs::trust_graph_turtle", &[
        ".member_lct(&q.plugin_id)",
    ], SiteClass::Naming),
    ("server/http.rs::operator_adjudicate", &[
        "let subject_instance_lct = s.member_lct(&a.subject_plugin_id);",
    ], SiteClass::Naming),
    // ADDED 2026-07-30 (claude-code). #114 (stage 2 of the governance-write escalation) landed
    // this site and the census went red — on `main`, not on the PR, because the merge did not
    // wait for its own checks. The instrument worked; nothing was listening. See the companion
    // finding in this PR's description.
    //
    // READING: **naming, not presence**, same class as `operator_adjudicate` directly above.
    // `subject_instance_lct` is attribution inside the `gate_escalation_decided` chain entry —
    // it records WHO the approved-or-refused governance write belonged to. It changes who gets
    // named (a new witness event type names a subject), and it reads no registry, so it belongs
    // in this table rather than REGISTRY_CENSUS.
    //
    // One caveat worth pinning at this site specifically. `member_lct` derives an LCT from any
    // non-empty non-synthetic string, and `esc.plugin_id` is caller-asserted — the escalation
    // record says so itself (`gate_escalation.rs:125`, HST-005). So the `subject_instance_lct`
    // in a decision record is a well-formed name derived from a self-reported id, not evidence
    // that the subject is a registered member. That is the same "asserts a name, not
    // attendance" property recorded for `trust_graph_turtle` above, and it lands harder here:
    // this record is the one an operator reads back to justify having permitted a write to the
    // governance surface.
    ("server/http.rs::operator_gate_escalation", &[
        "\"subject_instance_lct\": s.member_lct(&esc.plugin_id),",
    ], SiteClass::Naming),
    // Per-member policy grants (2026-08-01). Same property as the escalation record above and
    // for the same reason: `member_lct` asserts a NAME, not attendance, so the subject of a
    // grant may be a plugin_id no member has ever registered under. That is tolerable here
    // because a grant is keyed on `(plugin_id, role)` at evaluation time — an id nobody acts
    // under simply never matches and the grant is inert — but it means an operator can type a
    // typo and see a live-looking grant that governs nothing. Registered here so the next
    // reader meets that fact deliberately rather than discovering it from a grant that did
    // nothing.
    ("server/http.rs::policy_set_instance_grant", &[
        "\"subject_instance_lct\": s.member_lct(&plugin_id),",
    ], SiteClass::Naming),
    ("server/http.rs::policy_revoke_instance_grant", &[
        "\"subject_instance_lct\": s.member_lct(&plugin_id),",
    ], SiteClass::Naming),
    // RE-READ 2026-10-07 (claude-code, #1271 trust as a projection of the chain). The three
    // `apply_*_ctx` sites folded into ONE: `trust_grain`, which names the trust grain and the
    // delta subject. Who gets named is unchanged (the same member LCT); when projecting from a
    // chain row it is the LCT the ROW recorded, so a replay names exactly what the live write
    // named even if the member was minted later. No derived name is compared: Naming.
    ("server/state.rs::trust_grain", &[
        "None => self.member_lct(plugin_id),",
    ], SiteClass::Naming),
    // ADDED 2026-10-07 (#1271): the `decision_charge_settled` row records the member's LCT so a
    // replay keys the settled charge on the grain the live settle used. Recorded, never
    // compared: Naming.
    ("server/handler.rs::settle_decision_charge", &[
        "let instance_lct = s.member_lct(member);",
    ], SiteClass::Naming),
    // ── ADDED 2026-08-02 (claude-code). FOUR OF THESE FIVE ARE NOT NEW CODE. ──
    //
    // They became visible when `production_lines` replaced `prod_prefix` (see its doc comment):
    // the scanner used to stop at the FIRST `#[cfg(test)] mod`, and `handler.rs` carries nine
    // of them interleaved with production code, the first at line 4778 of 10050. So this table
    // has been pinning 47% of that file and reporting on all of it. The gate-escalation naming
    // surface — landed in #114 and #152 — has never been in the census at all.
    //
    // This is recorded as a finding, not a tidy-up: the census's own header warns that a cut
    // which hides code "goes quiet, which is the worse direction", names two files where it
    // happened, and then the instrument had the same defect one level up, in the largest
    // governance file in the tree. It was found only because a new surface straddled the cut
    // and went red on one of its two sites. A change landing entirely below line 4778 would
    // have passed green through a whole new consequential path.
    //
    // READING for the four pre-existing sites (`tool_gate_escalation_open`,
    // `tool_gate_escalation_claim` ×2, `tool_gate_arbitrate_escalation`): **naming, not
    // presence**, identical in class to `operator_gate_escalation` above — attribution inside
    // the escalation chain entries, recording WHOSE governance write was asked for, claimed or
    // ruled. No registry read. The HST-005 caveat recorded at `operator_gate_escalation`
    // applies unchanged and now applies at four more sites: `esc.plugin_id` is caller-asserted,
    // so `subject_instance_lct` is a well-formed name derived from a self-reported id, not
    // evidence of membership. These records are what an operator reads back to justify having
    // permitted a governance write, so that caveat is load-bearing here.
    //
    // READING for `tool_request_scope` (genuinely new): **naming, not presence**, same class.
    // It attributes a scope REQUEST to its asker in the `scope_requested` entry. Asking permits
    // nothing, and the same self-reported-id caveat holds — but the paired decision record
    // (`http.rs::scope_decide`) is the one that widens reach, and it is keyed on the same
    // asserted `plugin_id`. As with `policy_set_instance_grant`, a typo yields a live-looking
    // grant that matches nothing and is inert. Read deliberately, not discovered later.
    // RECLASSIFIED 2026-08-07 (claude-code, the #226 invitation writer). This site was
    // `Naming` on one line and now carries three: the original attribution line, plus a
    // pool filter that compares the asker's derived name against each candidate's to
    // decide who is invited. That comparison decides control flow, so the site is
    // `Predicate` and pins its comparison below.
    //
    // Two things about this reading, because the honest answer is not the flattering one:
    //
    // 1. The class is per-SITE and the classes are per-LINE. This is the first genuinely
    //    MIXED site in the table — `"subject_instance_lct"` names, the filter gates, and
    //    the column can hold only one word. `Predicate` is the correct choice because it
    //    is the stronger claim and forces the comparison pin; tagging `Naming` would have
    //    made the red go away while leaving the gate unpinned, which is the exact move
    //    the class column exists to make expensive. Recorded as an instrument limit: a
    //    future site that is mostly hygiene with one buried comparison will look, in this
    //    column, identical to a pure gate.
    // 2. This predicate is NOT a refusal and must not be read as one. Nothing it decides
    //    can block the open, delay it, or move `bar_met` — it selects an invitation pool,
    //    and it fails OPEN (an unmappable candidate is invited, not dropped). What makes
    //    it a Predicate is that a name comparison chooses who is asked; what makes that
    //    consequential is the inverse of a refusal — a peer wrongly judged "same entity"
    //    is never invited, and then reads as ABSENT in `peer_participation()`. The
    //    alias-guard reach is whitespace only
    //    (`state::tests::the_member_lct_alias_guard_reaches_only_whitespace`), so
    //    `codex` vs `codex-cli` are two invitees, not one — over-inviting, the safe
    //    direction here, and the reason the fail-open was chosen deliberately.
    // SPLIT 2026-08-07, hours after the reading above was written, by the factoring that
    // moved the invitation writer to the door the gate actually walks through. The mixed
    // site is GONE, and not because the instrument improved: a production refactor done
    // for an unrelated reason (the claim path had a hand-rolled `open()` whose payload
    // carried none of #241's keys) happened to put the naming line and the gate in
    // separate functions. `opened_payload` is the attribution; `resolve_invitation` is the
    // pool filter. Both classes are now stated at their own site and the column holds one
    // word honestly.
    //
    // Two things this does NOT establish. (a) The instrument limit recorded above stands
    // unrepaired — nothing stops the next mixed site, and this one was un-mixed by luck,
    // so the limit is still the right thing to have written down. (b) Nothing prevents a
    // future re-inlining from silently re-mixing it: the census would go red on the
    // rename and an author could restore green by re-tagging one site `Predicate`, which
    // is exactly the cheap move the class column was built to make expensive. The
    // protection is the pinned comparison in `MEMBER_LCT_PREDICATE_CENSUS`, not the split.
    //
    // The reading itself is unchanged and carries over verbatim: still a pool filter,
    // still NOT a refusal, still fails OPEN, still the whitespace-only alias reach
    // (`state::tests::the_member_lct_alias_guard_reaches_only_whitespace`), so
    // over-inviting remains the safe direction it errs in.
    // (2026-09-20: now via `same_entity`, so the alias reach is no longer whitespace-only.
    // Still a pool filter, still not a refusal. See the re-read note at `tool_appeal`.)
    ("server/handler.rs::resolve_invitation", &[
        "!s.same_entity(&esc.plugin_id, id)",
    ], SiteClass::Predicate),
    // The shared attribution line, now emitted once for BOTH doors. Naming, unchanged in
    // class from when it sat inline in each. The HST-005 caveat is load-bearing here and
    // is now carried on one line instead of three: `esc.plugin_id` is caller-asserted, so
    // `subject_instance_lct` is a well-formed name derived from a self-reported id, not
    // evidence of membership.
    ("server/handler.rs::opened_payload", &[
        "\"subject_instance_lct\": s.member_lct(&esc.plugin_id),",
    ], SiteClass::Naming),
    // Added 2026-09-01 (#668 coalesce-at-open): the fold answers a re-asked pending act with
    // its TWIN's record, so the response names the twin's asker the same way `opened_payload`
    // names the original's. Same caller-asserted `plugin_id`, same derived name, no
    // comparison — the fold's match is on (plugin_id, marker, act_digest) equality upstream in
    // the store, not on this name. Naming, not Predicate.
    ("server/handler.rs::coalesced_payload", &[
        "\"subject_instance_lct\": s.member_lct(&twin.plugin_id),",
    ], SiteClass::Naming),
    // Was two identical lines; the duplicate was the hand-rolled fallback payload this
    // change deleted in favour of `opened_payload`. The remaining line is the claim
    // response's own attribution, which is not the chain entry and did not move.
    // 2026-11-05: the body moved into `gate_escalation_claim_inner` (shared by the gate's claim
    // and the member's deliberate escalation); the naming site is the same `claimed` row.
    ("server/handler.rs::gate_escalation_claim_inner", &[
        "\"subject_instance_lct\": s.member_lct(&esc.plugin_id),",
    ], SiteClass::Naming),
    // ADDED 2026-09-29 (#1169, the reclaim of one lost claim answer, #1166/#774). Red on CI
    // the moment the site was written, on the integration test `cargo test --lib` never runs
    // -- the instrument working, and the reason this row exists.
    //
    // READING, both questions. (1) Who gets named? The member whose already-spent permit is
    // being re-delivered -- attribution inside the `gate_escalation_reclaimed` entry, the
    // same record-whose-permit class as `tool_gate_escalation_claim`'s `claimed` row above,
    // with the same HST-005 caveat (`prev.plugin_id` is the caller-asserted id recorded at
    // the first claim). (2) Compared to decide control flow? No -- the reclaim decision is
    // `EscalationStore::reclaimable` over the request-key record, the begin_action
    // execution evidence and the proven host session; no derived name is compared anywhere
    // on that path. Naming, not Predicate. No registry read, so no REGISTRY_CENSUS row.
    ("server/handler.rs::commit_reclaim", &[
        "\"subject_instance_lct\": s.member_lct(&prev.plugin_id),",
    ], SiteClass::Naming),
    ("server/handler.rs::tool_gate_arbitrate_escalation", &[
        "\"subject_instance_lct\": s.member_lct(&decided.plugin_id),",
    ], SiteClass::Naming),
    // ADDED 2026-08-16 (kimi-code, revised #480 review defect 4b — the lapse recorder's
    // `gate_escalation_expired` entry). The census went red the moment the site was written —
    // the instrument working, again on an integration test `cargo test --lib` never runs.
    //
    // READING, both questions. (1) Who gets named? The ASKER of a petition that ran out its
    // clock unruled — attribution inside the lapse record, recording WHO the lapsed
    // escalation belonged to. (2) Compared to decide control flow? No — the lapse decision
    // is the clock (`newly_lapsed` keys on stored status and `expires_at`); the derived LCT
    // is serialised into the witness entry and read by nothing. Naming, same class as the
    // decided-entry sibling directly above, and the same HST-005 caveat holds unchanged:
    // `esc.plugin_id` is caller-asserted, so this is a well-formed name derived from a
    // self-reported id, not evidence of membership.
    ("server/handler.rs::record_newly_lapsed", &[
        "\"subject_instance_lct\": s.member_lct(&esc.plugin_id),",
    ], SiteClass::Naming),
    ("server/handler.rs::tool_request_scope", &[
        "\"subject_instance_lct\": s.member_lct(&plugin_id),",
    ], SiteClass::Naming),
    // The operator's answer to a scope request. Widens what a member may reach; this line names
    // the subject in the `scope_granted`/`scope_refused` entry.
    //
    // TWO IDENTICAL LINES as of 2026-08-15, and the duplication is the fix, not sloppiness. A
    // STANDING grant now records INTENT → COMMIT → SUCCESS: the first line names the subject in
    // the `scope_grant_intent` entry, the second names it again in the `scope_granted` entry
    // that is appended only once the vault commit has landed. Before that split there was one
    // append, named `scope_granted`, written BEFORE the commit — so a failed vault write left
    // the chain asserting a grant that never came into force (GPT review of #462). The subject
    // must be named in both records because either one can be the last word: if the commit
    // fails, the intent is the only account of who the widening was for.
    //
    // Both remain Naming. Neither derived lct is compared to anything — the decision keys on
    // `request_id` and the `(plugin_id, path)` strings, and these values are serialised into
    // witness entries and read by nothing.
    //
    // RENAMED 2026-10-05 (#1232): the body moved into `scope_decide_as`, which the operator's
    // HTTP route AND a NOT-SAME peer (`hestia_scope_peer_decide`) both call, so the duration /
    // breadth / once rules cannot drift between them. Lines byte-identical; reading unchanged.
    ("server/http.rs::scope_decide_as", &[
        "\"subject_instance_lct\": s.member_lct(&plugin_id),",
        "\"subject_instance_lct\": s.member_lct(&plugin_id),",
    ], SiteClass::Naming),
    // ADDED 2026-10-11 (#1232, the gate-opened scope request). The census was red on the branch
    // from the daemon commits on; registered here with the reading it schedules.
    //
    // READING for `tool_scope_claim` (two lines: `scope_once_spent`, `scope_requested`),
    // `scope_claim_spend_all` (`scope_once_reserved`) and `scope_claim_settle`
    // (`scope_once_spent` / `scope_once_released`). (1) Who gets named? The member a scope
    // request is FOR, in the witness entry that opens, reserves, spends or releases it — the
    // same subject `tool_request_scope` names for a member-filed ask. A session-resolved
    // `plugin_id` when the gate presented one, else the asserted id (HST-005 / A1: a name, not
    // attendance). (2) Compared to decide control flow? No — every decision keys on
    // `(plugin_id, path)` strings, the request id and the act digest; the derived LCT is
    // serialised into the entry and read by nothing. Naming.
    // 2026-11-05: the body moved into `scope_claim_inner` (shared by the gate's claim and the
    // member's deliberate `tool_scope_escalate`); same two lines, same Naming class.
    ("server/handler.rs::scope_claim_inner", &[
        "\"subject_instance_lct\": s.member_lct(&plugin_id),",
        "\"subject_instance_lct\": s.member_lct(&plugin_id),",
    ], SiteClass::Naming),
    ("server/handler.rs::scope_claim_spend_all", &[
        "\"subject_instance_lct\": s.member_lct(&plugin_id),",
    ], SiteClass::Naming),
    ("server/handler.rs::scope_claim_settle", &[
        "\"subject_instance_lct\": s.member_lct(&plugin_id),",
    ], SiteClass::Naming),
    // #1297 (2026-11-23): `tool_scope_withdraw` NAMES the asker on its `scope_withdrawn` row.
    // Naming only. Who may withdraw is decided earlier, by plain equality of the session's
    // resolved `plugin_id` with the request's (`hestia.scope_withdraw_not_yours`), not by a
    // derived name: an alias of the asker cannot withdraw, which is the narrow direction.
    ("server/handler.rs::tool_scope_withdraw", &[
        "\"subject_instance_lct\": s.member_lct(&plugin_id),",
    ], SiteClass::Naming),
    // READING for `scope_peer_pool` and `tool_scope_peer_decide` (dp, 2026-10-05: "scope
    // escalations should go to peers not to me"). Both COMPARE names, so both are Predicate.
    // `scope_peer_pool` is `resolve_invitation`'s arm for a scope request: a candidate who is the
    // asker under another name is not invited (true EXCLUDES — the safe direction; a false
    // "same" withholds an invitation and the operator's override remains). `tool_scope_peer_decide`
    // REFUSES a peer that is the asker under any name (`hestia.scope_peer_decide_self`): a false
    // "different" there would let a member rule its own request, so it fails toward refusal,
    // and `arbiter::eligibility_for` runs after it as the second check.
    ("server/handler.rs::scope_peer_pool", &[
        ".filter(|id| id != asker && !s.same_entity(asker, id))",
    ], SiteClass::Predicate),
    ("server/handler.rs::tool_scope_peer_decide", &[
        "if arb.plugin_id == req.plugin_id || s.same_entity(&arb.plugin_id, &req.plugin_id) {",
    ], SiteClass::Predicate),
    // #1450 phase 0 follow-up (2026-11-02): `tool_scope_request_view` serves ONE request to a
    // member that may rule it, and REFUSES the asker under any name
    // (`hestia.scope_request_view_self`), the same comparison as the decide above. A false
    // "different" would serve the asker its own request through this door instead of
    // `hestia_scope_status` and then stop at `eligibility_for`, which runs after it; it reveals
    // nothing the asker does not already hold. Predicate.
    ("server/handler.rs::tool_scope_request_view", &[
        "if viewer.plugin_id == req.plugin_id || s.same_entity(&viewer.plugin_id, &req.plugin_id) {",
    ], SiteClass::Predicate),
    // ADDED 2026-08-14 (claude-code, Sprint F R1 — the standing-scope surface). The census
    // went red the moment the site was written — the instrument working.
    //
    // READING, both questions. (1) Who gets named? The subject of a `scope_standing_revoked`
    // chain entry — the member whose DURABLE grant an operator just removed. Same shape and
    // same caveat as `scope_decide` directly above: `plugin_id` is operator-typed here, so
    // this is a name, not attendance; a typo'd revoke 404s on the store lookup before this
    // line runs, which bounds the mismatch. (2) Compared to decide control flow? No — the
    // revoke keys on the store's `(member, path)` strings; the derived LCT is serialised
    // into the witness entry and read by nothing. Naming, like its sibling.
    ("server/http.rs::scope_standing_revoke", &[
        "\"subject_instance_lct\": s.member_lct(&plugin_id),",
    ], SiteClass::Naming),
    // ADDED 2026-09-15 (dp: "i want to be able to revoke a live grant, right now i can only
    // revoke standing ones"). The LIVE twin of the site above.
    //
    // READING, both questions. (1) Who gets named? The subject of a `scope_revoked` chain
    // entry — the member whose LIVE, memory-only grant an operator withdrew before it lapsed.
    // The name is NOT operator-typed here and is tighter than its standing sibling: the call
    // keys on `request_id`, and the member is read off the stored request, so the entry names
    // whoever actually held the grant. (2) Compared to decide control flow? No — the
    // revocation keys on the request id; the derived LCT is serialised into the witness and
    // read by nothing. Naming, like its sibling.
    ("server/http.rs::scope_live_revoke", &[
        "\"subject_instance_lct\": s.member_lct(&req.plugin_id),",
    ], SiteClass::Naming),
    // ADDED 2026-10-27 (cbp-claude, hestia#1417: a refusal can stand like a grant). The
    // operator's lift of a standing refusal, the third sibling of the two revokes above.
    //
    // READING, both questions. (1) Who gets named? The subject of a `scope_refusal_lifted`
    // chain entry — the member whose standing refusal the operator just lifted. `plugin_id`
    // is operator-typed, exactly as in `scope_standing_revoke`; a typo 404s on the
    // `refusals` lookup before this line runs. (2) Compared to decide control flow? No — the
    // lift keys on the store's `(member, path)` strings; the derived LCT is serialised into
    // the witness entry and read by nothing. Naming, like its siblings.
    ("server/http.rs::scope_refusal_lift", &[
        "\"subject_instance_lct\": s.member_lct(&plugin_id),",
    ], SiteClass::Naming),
    // ADDED 2026-10-27 (cbp-claude, hestia#1418, nomad's (b)): a STANDING GRANT that covers a
    // standing refusal lifts it in the same act, and the lift is witnessed here, after the vault
    // commit, as `scope_refusal_lifted` with `via: covering_standing_grant`.
    //
    // READING, both questions. (1) Who gets named? The subject of that chain entry — the member
    // whose refusal the grant just lifted, read from the refusal row (`r.member`), which came
    // from the store, not from operator typing. (2) Compared to decide control flow? No — which
    // refusals lift is decided by `StandingRefusal::lifted_by` on the store's strings and modes;
    // the derived LCT is serialised into the witness entry and read by nothing. Naming.
    ("server/state.rs::commit_standing_scope", &[
        "\"subject_instance_lct\": self.member_lct(&r.member),",
    ], SiteClass::Naming),
    // ADDED 2026-09-08 (legion-claude, dp's "make standing" / "make recursive" buttons).
    // The census went red on the full `cargo test` after `--lib` was green — the exact
    // trap this file's header describes, and the reason the branch was not pushed on
    // the `--lib` result.
    //
    // READING, both questions. (1) Who gets named? The subject of a `scope_grant_intent`
    // and, after the vault commit, a `scope_granted` entry — the member whose LIVE grant is
    // being made durable. TWO IDENTICAL LINES for the same reason as `scope_decide`: the
    // intent record and the success record each name the subject, and the success is
    // appended only after the commit landed. `plugin_id` is operator-typed here
    // (HST-005 caveat unchanged), but a mismatch 404s on the live-grant lookup before either
    // line runs. (2) Compared to decide control flow? No — the promotion keys on the live
    // request's `(plugin_id, path)` strings; the derived LCT is serialised into the two
    // witness entries and read by nothing. Naming.
    ("server/http.rs::scope_standing_promote", &[
        "\"subject_instance_lct\": s.member_lct(&plugin_id),",
        "\"subject_instance_lct\": s.member_lct(&plugin_id),",
    ], SiteClass::Naming),
    // READING, both questions. (1) Who gets named? The subject of a
    // `scope_reach_change_intent` and, after the vault commit, a `scope_reach_changed`
    // entry — the member whose grant is being widened to its subtree or narrowed back to
    // exact. Derived ONCE into a local and serialised into both records (GPT review of
    // #1002, blocker 2: the first cut witnessed completion before the durable effect; the
    // rewrite is intent -> commit -> terminal, so one derivation feeds two records).
    // (2) Compared to decide control flow? No — keyed on `(member, path)` strings against
    // both stores; the LCT is serialised and read by nothing. Naming.
    ("server/http.rs::scope_standing_recursive", &[
        "let subject = s.member_lct(&plugin_id);",
    ], SiteClass::Naming),
    // ADDED 2026-10-22 (nomad-claude, #1345 part A: the one-act grant Edit). (1) Changes who
    // is named? No: it names the grant's own member in the edit's intent and terminal rows,
    // the subject `scope_standing_recursive` names for the same kind of act. (2) Compared to
    // decide control flow? No: the edit is keyed on `(member, path)` strings; the LCT is only
    // serialised into the record. Naming. Caught by the full `cargo test` after `--lib`.
    ("server/http.rs::scope_standing_edit", &[
        "let subject = s.member_lct(&plugin_id);",
    ], SiteClass::Naming),
    // ADDED 2026-09-09 (cbp, the atomic `reassign` — GPT's hold on #1006). Caught by the
    // full `cargo test` after `--lib` was green, exactly as the header warns.
    //
    // READING, both questions. (1) Who gets named? TWO members, in one record pair: the
    // source (`subject_instance_lct`, the mistyped id the grant is leaving) and the
    // destination (`destination_instance_lct`, the real seat receiving it), on both the
    // `scope_reassign_intent` and the `scope_reassigned` entry. Both ids are operator-typed
    // (HST-005 caveat unchanged); the destination is additionally checked against the
    // member registry BEFORE either line runs (see this fn in REGISTRY_CENSUS), and the
    // source is corroborated by the grant lookup 404ing on a mismatch. (2) Compared to
    // decide control flow? No — the move keys on `(member, path)` strings in the store;
    // both LCTs are derived once into locals, serialised into the two witness entries and
    // read by nothing. Naming.
    ("server/http.rs::scope_standing_reassign", &[
        "let subject_from = s.member_lct(&from);",
        "let subject_to = s.member_lct(&to);",
    ], SiteClass::Naming),
    // ADDED 2026-08-15 (claude-code, the operator-originated grant `POST /api/scope/grant`).
    // The census went red the moment the site was written — the instrument working, and it
    // caught a change I had already convinced myself was verified: I had run only
    // `--lib server::dashboard` locally, and this is an integration test.
    //
    // READING, both questions. (1) Who gets named? The subject of a `scope_granted` entry —
    // the member whose DURABLE reach an operator just widened WITHOUT any member having asked.
    // Same shape as `scope_decide` and `scope_standing_revoke` above, with one difference
    // worth recording: those two name a subject the member itself put on the record by
    // filing a request, whereas here `plugin_id` is operator-TYPED and there is no ask to
    // corroborate the spelling. That makes this the weakest-corroborated naming site of the
    // three, which is precisely why the handler also reports `member_known` (see this same fn
    // in REGISTRY_CENSUS) so a typo is visible to the operator at the moment it is made.
    // (2) Compared to decide control flow? No. The derived LCT is serialised into the witness
    // entry and read by nothing; the grant keys on the `(plugin_id, path)` strings. Naming.
    ("server/http.rs::scope_grant", &[
        "\"subject_instance_lct\": s.member_lct(&plugin_id),",
    ], SiteClass::Naming),
    // ADDED 2026-09-21 (claude-code@mcnugget, agent-lifecycle R1 -- retire/reinstate). The
    // census went red the moment the routes were written, which is the instrument working.
    //
    // READING, both questions. (1) Who gets named? The subject of a `member_retire_intent` /
    // `member_retired` (and the reinstate pair) -- the member whose standing on this seat the
    // operator just ended or restored. Weakly corroborated like `scope_grant`'s: `plugin_id`
    // arrives in the URL path, typed or clicked by the operator, with no member ask to confirm
    // the spelling. Unlike `scope_grant` it is not a widening -- retiring a MISSPELLED id is
    // inert rather than dangerous, because it retires a member nobody has heard of; the
    // dangerous misspelling is the one that hits a REAL neighbouring id, and that is what the
    // recently-acted guard (`agent_acts_since`, 409 + `confirm_active`) exists to catch. The
    // guard does not use this symbol: it counts the id's own `policy_decision`/`outcome`
    // entries, so it is not a Predicate site.
    // (2) Compared to decide control flow? No. The derived LCT is serialised into the witness
    // record and read by nothing; the retirement store keys on the `plugin_id` STRING, and the
    // refusals (retired-id grant, not-retired reinstate) compare that string. Naming.
    ("server/http.rs::agent_retire", &[
        "\"subject_instance_lct\": s.member_lct(&plugin_id),",
    ], SiteClass::Naming),
    ("server/http.rs::agent_reinstate", &[
        "\"subject_instance_lct\": s.member_lct(&plugin_id),",
    ], SiteClass::Naming),
    // ADDED 2026-09-22 (claude-code@mcnugget, agent-lifecycle R5 -- delegations from the agent).
    // READING: the subject of a `delegation_grant_intent`/`delegation_granted` (and the revoke
    // pair). Same corroboration as retire's: the id arrives in the URL path. NOT the key the
    // delegation binds to -- that is `agent_key_for_lct` over the registry LCT, derived one
    // line earlier, and this derived label is serialised beside it for the reader and read by
    // nothing. Naming.
    ("server/http.rs::agent_delegation_grant", &[
        "\"subject_instance_lct\": s.member_lct(&plugin_id),",
    ], SiteClass::Naming),
    ("server/http.rs::agent_delegation_revoke", &[
        "\"subject_instance_lct\": s.member_lct(&plugin_id),",
    ], SiteClass::Naming),
    ("server/state.rs::trust_entity_key", &[
        "match self.member_lct(plugin_id) {",
    ], SiteClass::Naming),
    // ADDED 2026-08-11 (claude-code, #352 — idle-but-known harness surfacing). The census went
    // red the moment this site was written — the instrument working.
    //
    // READING, both questions. (1) Who gets named? It RECOVERS a persisted grain's harness pid
    // for the dashboard trust list: reverse-mapping a stored key (`{member_lct}#{role}`) back to
    // the registry harness that owns it, so an idle-but-known member (kimi, days quiet) shows its
    // most recent standing instead of dropping off the list. It surfaces an EXISTING name; it
    // mints and records nothing. It is the exact INVERSE of `trust_entity_key` above (which
    // derives the same lct to BUILD the key) and shares its class. (2) Compared to gate a
    // governance decision? No — the derived lct enters a reverse-lookup map, and the only control
    // flow it gates is which read-only rows appear, and under which harness name, in the trust
    // box. No allow/deny, no chain attribution, no NOT-SAME independence check. Naming, not
    // Predicate; no comparison pinned.
    ("server/dashboard.rs::dashboard_snapshot_from_projection", &[
        "if let Some(lct) = self.member_lct(orch.id) {",
    ], SiteClass::Naming),
];

/// The comparison lines of every `SiteClass::Predicate` site, pinned verbatim
/// against the named fn's production text. These lines cannot live in the
/// line census above: they consume the DERIVED variables, so they contain no
/// `.member_lct(` and the scanner never sees them. Without this table a gate
/// weakened below the variable level (an `==` becoming an `!=`, a
/// `same_entity` arm deleted) stays green while its inputs remain pinned —
/// the substitution Sabotage B demonstrated at line level, one level down.
/// Keyed on the exact site set the main table tags Predicate; the test
/// asserts the two agree, so a new Predicate site without a pinned
/// comparison — or a pinned comparison at a Naming site — is red on arrival.
const MEMBER_LCT_PREDICATE_CENSUS: &[(&str, &[&str])] = &[
    // #1344: the channel-send budget counts the sender's rows AND its aliases'.
    ("server/handler.rs::tool_channel_send", &[
        ".filter(|r| r.member == who.plugin_id || s.same_entity(&r.member, &who.plugin_id))",
    ]),
    // #1232 (2026-10-11): the scope-request peer pool (excludes the asker's aliases) and the
    // peer decide's self-refusal. See their readings in the line census.
    ("server/handler.rs::scope_peer_pool", &[
        ".filter(|id| id != asker && !s.same_entity(asker, id))",
    ]),
    ("server/handler.rs::tool_scope_peer_decide", &[
        "if arb.plugin_id == req.plugin_id || s.same_entity(&arb.plugin_id, &req.plugin_id) {",
    ]),
    ("server/handler.rs::tool_scope_request_view", &[
        "if viewer.plugin_id == req.plugin_id || s.same_entity(&viewer.plugin_id, &req.plugin_id) {",
    ]),
    // The arbiter pool filter: a candidate whose member LCT equals the
    // appellant's is dropped. Documents its own reach in `handler.rs`
    // (whitespace only — `the_member_lct_alias_guard_reaches_only_whitespace`).
    ("server/handler.rs::tool_appeal", &[
        "!s.same_entity(&appellant.plugin_id, id)",
    ]),
    // The `same_entity` arm feeding `hestia.arbitration_self`.
    ("server/handler.rs::tool_arbitrate_appeal", &[
        "let same_entity = s.same_entity(&arbiter.plugin_id, appellant);",
    ]),
    // The escalation INVITATION pool filter (#226's missing writer): a candidate whose
    // member LCT equals the asker's is not invited. Byte-identical to `tool_appeal`'s
    // arm above and deliberately so — one comparison, two pools, so a future repair to
    // the alias reach lands on both or is visibly missing from one. The direction of
    // harm inverts between them: at `tool_appeal` a false "different" admits an arbiter
    // who should not rule; here a false "same" withholds an invitation and the peer then
    // reads as absent. Same line, opposite failure — which is why the pin is per site.
    ("server/handler.rs::resolve_invitation", &[
        "!s.same_entity(&esc.plugin_id, id)",
    ]),
    // The same arm, advisory here (`you_may_rule: false`). An advisory
    // predicate is still a predicate: it is the answer a member acts on when
    // deciding whether to file a ruling.
    ("server/handler.rs::tool_open_appeals", &[
        "let same_entity = s.same_entity(&c.plugin_id, appellant);",
    ]),
    // THE comparison, since 2026-09-20. Three lines, because weakening any one of them is a
    // different defect: drop the first and an unmappable id can be "the same" as another;
    // drop the second and the whitespace reach goes; change the third and the alias relation
    // (direct either way, or a shared target -- ONE level, never a chain) changes meaning.
    //
    // SPLIT 2026-09-20 (GPT seat, PR #1075). The comparison now lives in two halves and BOTH
    // are pinned, because the defect was in the seam: `same_entity` documented "fails toward
    // same" and returned `false` when the alias record could not be READ, and `false` is the
    // permissive answer at every call site -- an unreadable chain would have admitted a party
    // as its own arbiter. The unreadable arm is now `alias_relates`'s, and pinned as its own
    // line; it has a test (`an_unreadable_alias_record_excludes_rather_than_admits`) because a
    // working store cannot reach it.
    ("server/state.rs::same_entity", &[
        "if la.is_none() || lb.is_none() {",
        "if la == lb {",
    ]),
    // The relation itself moved with the split, to `state.rs::alias_relates`, and is NOT
    // pinned here -- deliberately. That fn consumes neither of this file's two symbols, so it
    // is not a census site, and listing it would make this table a general-purpose pin board
    // rather than the enumeration of `member_lct`/`same_entity` consumers it is. What carries
    // it instead is stronger than a textual pin: `alias_relates` is pure, and
    // `state::tests::an_unreadable_alias_record_excludes_rather_than_admits` exercises the
    // unreadable arm directly (verified by sabotage -- restore the old `false` and it fails).
    // The `hestia.adjudication_self` refusal. The first conjunct compares
    // plugin_id strings (not this census's symbol); the second is the
    // name-gate, pinned.
    ("server/handler.rs::tool_witness_adjudication", &[
        "|| (subject_instance_lct.is_some() && subject_instance_lct == adjudicator_instance_lct)",
    ]),
    // The `hestia.corrected_adjudication_self` refusal (#689), same two-conjunct shape as the
    // site above: plugin_id strings first (not this census's symbol), then the name-gate.
    ("server/handler.rs::tool_record_reversal", &[
        "|| (subject_instance_lct.is_some() && subject_instance_lct == reporter_instance_lct)",
    ]),
    // The `hestia.conduct_confirmation_self` refusal (#689), same shape again.
    ("server/handler.rs::tool_confirm_self_correction", &[
        "|| (subject_instance_lct.is_some() && subject_instance_lct == confirmer_instance_lct)",
    ]),
];

/// Consumers of presence itself: trimmed text of every line touching
/// `member_registry` / `load_members(` / `ensure_member(` /
/// `attach_citizenship(` / `MemberRegistry::` / `.iter_sorted(`, minus the
/// three registry fns' own definition lines, keyed `(file, enclosing fn)`.
///
/// Every entry here was read by a person on 2026-07-27 and judged: one
/// producer (`tool_connect`'s mint), one boot load, three operator surfaces,
/// one publish set, one counter — and one **consequential read**,
/// `tool_appeal`'s candidate pool, whose fail-open degradation is hestia#80.
/// That entry is the reason this table exists: the first census keying could
/// not see it at all.
const REGISTRY_CENSUS: &[(&str, &[&str])] = &[
    // #952 adds three registry READS, and all three are the safety direction: each one
    // REFUSES when the registry does not hold the member, rather than proceeding on a name.
    //
    // READING for `cmd_delegate_agent_id`: presence, and it is the whole point of the verb.
    // A delegation is keyed to a seat's LCT-derived id, so this prints what an operator must
    // grant against. A seat absent from the registry has no id to key to, and the command
    // says so and exits non-zero rather than emitting a plausible-looking UUID that would
    // mint a delegation nothing could ever satisfy. Fail-CLOSED, and visibly.
    ("cli.rs::cmd_delegate_agent_id", &[
        "let registry = hestia::member_registry::load_members(&vault);",
    ]),
    // ADDED 2026-09-23 (claude-code@mcnugget, #1106 review, cbp finding 5). READING: presence,
    // read to answer "which member is this agent KEY?" so the command can refuse a retired one.
    // The map is one-way -- key = f(lct) -- so the reverse is a scan of the registry, done once.
    // The HTTP doors all refused a retired id and this one did not, which made the PR's claim
    // ("refused through this door as through every other") true of HTTP only.
    //
    // DEGRADATION DIRECTION: an unreadable or empty registry yields no match, and an unmatched
    // key is DELEGATED TO rather than refused. That is the permissive direction, and it is the
    // right one here: the key may legitimately belong to no member of this seat (a filler, a
    // peer's agent), and refusing every key this registry cannot name would break the command
    // for its normal use. The refusal it adds is exact -- this key IS this retired member --
    // and the authority it gates is bounded by the delegation's own scope. If this ever becomes
    // the only check on a consequential path, that reading must be redone.
    ("cli.rs::cmd_delegate_grant", &[
        "let registry = hestia::member_registry::load_members(&vault);",
        // ADDED 2026-09-25 (#1110): a READ FOR A MESSAGE, feeding the refusal's "did you mean"
        // exactly as the HTTP door's does. The presence check itself (`registry.get(m)`) sits
        // in the next line and gates in the fail-closed direction -- an unreadable registry
        // refuses every member-bound action, never mints one.
        "let suggest: Vec<String> = registry.iter_sorted().into_iter().filter(|(id, _)| !registry.is_filler(id)).map(|(id, _)| id.clone()).collect();",
        "let who = registry.iter_sorted().into_iter().find(|(_, lct)| {",
    ]),
    ("cli.rs::cmd_lct_publish", &[
        "let members = hestia::member_registry::load_members(&vault);",
    ]),
    // F3 ROUTING PRESENCE READING, 2026-10-04 (GPT seat, D3 recovery pass).
    // These consumers landed across #1211-#1221 without being added to this census;
    // the census is correctly red now. Each site was re-read rather than copied from
    // the observed set:
    //
    // * receiver-bind and receiver-send are SAFETY gates. They require the named
    //   identity to resolve as an exact child of this router before an interface is
    //   bound or a packet is originated. Missing/non-child => refusal, no mutation/send.
    // * receiver-shadow is OBSERVATION ONLY. Presence determines whether the shadow can
    //   produce comparable evidence; it never changes the legacy-authoritative delivery.
    // * receiver-unbind uses presence only to canonicalize an operator spelling; removal
    //   still requires an exact existing binding and zero in-flight custody. A miss does
    //   not authorize removal.
    // * fleet_receiver::drain_once is a SAFETY delivery confinement: only an identity
    //   that still resolves as this router's child is polled/delivered; stale/non-local
    //   bindings are refused rather than reinterpreted.
    // * router_forwarder::drain_router_once is SAFETY-bearing route classification:
    //   presence distinguishes exact local delivery from forwarding/unreachable, and
    //   configured-neighbor ingress is checked independently.
    // * originate_once_constrained is a SAFETY origin gate: the origin must be the
    //   canonical LCT of a directly-connected child or no packet is minted.
    // * member_notify_f3_plan is a SAFETY identity/authority gate: F3 delivery requires
    //   a canonical sender with exactly one parent/router. Absence/ambiguity refuses the
    //   F3 plan; a legacy spelling remains legacy unless explicitly cut over.
    // * tool_member_notify has two OBSERVATION-ONLY D2 registry reads (shadow identity
    //   and shadow route evaluation), plus one SAFETY read from a fresh vault for the
    //   direct_required check. The latter refuses a network hop before origination;
    //   failure to read/decide is loud and no F3 packet is sent.
    ("cli.rs::cmd_receiver_bind", &[
        "let registry = hestia::member_registry::load_members(&vault);",
    ]),
    ("cli.rs::cmd_receiver_send", &[
        "let registry = hestia::member_registry::load_members(&vault);",
    ]),
    ("cli.rs::cmd_receiver_shadow", &[
        "let registry = hestia::member_registry::load_members(&vault);",
    ]),
    ("cli.rs::cmd_receiver_unbind", &[
        "let registry = hestia::member_registry::load_members(&vault);",
    ]),
    // SAFETY CUTOVER GATE (D3): re-run the exact F3 route against CURRENT
    // membership/parentage before legacy -> F3 authority can change. Missing
    // alias, unavailable/local/unreachable route, missing neighbor, stale parity,
    // or measured/current next-hop disagreement => HOLD. Rollback remains a
    // separate immediate path and does not consult this reader.
    ("cli.rs::receiver_cutover_preflight", &[
        "let registry = hestia::member_registry::load_members(vault);",
    ]),
    ("fleet_receiver.rs::drain_once", &[
        "let registry = load_members(vault);",
    ]),
    ("router_forwarder.rs::drain_router_once", &[
        "let registry = load_members(vault);",
    ]),
    ("router_forwarder.rs::originate_once_constrained", &[
        "let registry = load_members(vault);",
    ]),
    ("server/handler.rs::member_notify_f3_plan", &[
        ".member_registry",
    ]),
    ("server/handler.rs::tool_member_notify", &[
        "&s.member_registry,",
        "let registry = crate::member_registry::load_members(&vault);",
        "let resolved_origin = s.member_registry.resolve_reference(&sender.plugin_id);",
    ]),
    // READING for `cmd_scope_arbitrate`: presence, used to PREFLIGHT the signer against the
    // key the daemon will verify with. The command holds a vault key and is about to sign a
    // ruling; this read answers "would the daemon accept this signature for `--as <seat>`?"
    // before anything is signed, and names the fixing command (`witness onboard`) when the
    // answer is no. It grants nothing: the daemon repeats the check against its own registry
    // and refuses independently. A local check that only ever turns a remote refusal into an
    // earlier, clearer one is conservative by construction.
    ("cli.rs::cmd_scope_arbitrate", &[
        "let reg = hestia::member_registry::load_members(&vault);",
    ]),
    ("cli.rs::cmd_witness_attest", &[
        "let reg = hestia::member_registry::load_members(&vault);",
    ]),
    ("cli.rs::cmd_witness_onboard", &[
        "let mut reg = hestia::member_registry::load_members(&vault);",
    ]),
    ("lct_publish.rs::collect_publish_set", &[
        "for (plugin_id, lct) in members.iter_sorted() {",
    ]),
    ("server/dashboard.rs::dashboard_snapshot_from_projection", &[
        // ADDED 2026-09-28 (claude-code@mcnugget). READING: presence, for DISPLAY -- every registry
        // id the dashboard lists, so a member that never acted (a being awaiting its heartbeat, a
        // phantom awaiting retirement) is visible at all. It gates nothing: an unreadable or empty
        // registry lists fewer rows, never grants or refuses anything.
        "let member_ids: Vec<String> = self.member_registry.iter_sorted().into_iter().map(|(id, _)| id.clone()).filter(|id| !self.member_registry.is_filler(id) && !self.is_synthetic(id)).collect();",
        "member_entities: self.member_registry.len(),",
    ]),
    // Added 2026-08-17 (codex, PR #490 NOT-SAME pass). READING, answering the question
    // this table schedules — **is this a safety use of presence?**
    //
    // NO. `deployment_health` enumerates known members only to report which of them have
    // supplied an A1 gate-capability self-report. The result is dashboard evidence; it is
    // never consulted by authorization, floor serving, or mutation. A missing/corrupt
    // registry can make the coverage report incomplete (and therefore potentially
    // over-optimistic), but cannot admit an act. That limitation is stated in the returned
    // note: these are last accepted, unauthenticated self-reports, not current loaded-byte
    // attestation; #481 owns the stronger claim.
    ("server/dashboard.rs::deployment_health", &[
        ".iter_sorted()",
        ".member_registry",
    ]),
    // Added 2026-08-15 (claude-code, `POST /api/scope/grant`). READING, answering the question
    // this table schedules — **is this a safety use of presence?**
    //
    // NO, and deliberately not. The grant proceeds whether or not the member is in the
    // registry; presence changes only the ADVISORY the operator is handed back. Granting
    // ahead of a member's first connect is legitimate, so refusing on absence would break a
    // real workflow to catch a typo.
    //
    // It exists because the alternative failed silently: a grant to `kimi-cod` persists, moves
    // the generation, and never matches anything, and nothing on screen would have said so.
    // Worth recording that the FIRST version of this check was inert — it asked
    // `member_lct(..).is_some()`, and `member_lct` DERIVES a label by hashing the plugin_id, so
    // it returned `Some` for every string ever passed to it. It printed "the gate consults it
    // immediately" over grants that could never match. A guard structurally incapable of
    // failing is worse than none, because it reassures; this now asks the registry, which can
    // answer no, and both arms were demonstrated on one daemon before it shipped.
    //
    // DEGRADATION DIRECTION, since that is what this table really wants to know: if the
    // registry were empty or unreadable, every grant would be labelled "no member by that
    // name" — over-warning, not under-warning. The operator is told to check a spelling that
    // was fine. That is the loud direction and the safe one: it cannot cause a grant to be
    // made, and it cannot cause one to be silently trusted. The opposite failure — a registry
    // that wrongly reports a member present — would restore exactly the silent-typo state this
    // was added to end, so if this ever becomes a gate rather than an advisory, that reading
    // must be redone.
    //
    // READING REDONE 2026-09-20 (claude-code@mcnugget, #1067) -- because it BECAME A GATE, which
    // the paragraph above said would require exactly this. An unknown `plugin_id` is now
    // refused (409, nothing written) unless the caller says `grant_ahead_of_connect: true`.
    // Why the advisory was not enough: it was accurate and it was shown inside the success
    // element; three typo'd grants went through on one seat in forty minutes while the real
    // seat stayed denied, and the ids sat in the trust list as extra agents for twelve days.
    //
    // DEGRADATION DIRECTION, now that it gates: a registry that is empty or unreadable refuses
    // EVERY operator-originated grant. Fail-closed and loud -- it cannot cause a grant, and the
    // refusal says what to send instead. The cost is an operator blocked from a legitimate
    // grant by a broken registry, so the deliberate path must be reachable from every surface
    // that can grant: the API flag, AND the dashboard, which offers "grant ahead of first
    // connect" on exactly this refusal (pinned in tools/grant_refusal_contract_test.py). The
    // opposite failure -- a registry wrongly reporting a member present -- lets a typo through
    // as before; no worse than the advisory it replaces.
    //
    // The second line is a READ FOR A MESSAGE: it lists recorded ids so the refusal can name
    // the one the operator probably meant. It redirects nothing -- `nearest_member_ids` only
    // ever feeds the error text -- so it is not a second gate.
    ("server/http.rs::scope_grant", &[
        "let known: Vec<String> = s.member_registry.iter_sorted().into_iter().filter(|(id, _)| !s.member_registry.is_filler(id)).map(|(id, _)| id.clone()).collect();",
        "let member_known = s.member_registry.get(&plugin_id).is_some();",
    ]),
    // ADDED 2026-09-25 (claude-code@mcnugget, #1110 -- cbp's finding 4 on #1106). READING: the
    // member segment INSIDE a delegated action (`scope.decide:<member>:/prefix`) is checked for
    // presence before anything is signed. A segment naming no recorded member used to be stored,
    // signed and witnessed as a delegation that enforced against no one (`action_covers`
    // compares it to the asker by string equality) -- #1067's silent inertness, one layer in.
    //
    // DEGRADATION DIRECTION: an empty or unreadable registry REFUSES every member-bound action.
    // Fail-closed and loud; it cannot cause a delegation, and the member-free forms
    // (`scope.decide:/prefix`) are unaffected. A registry wrongly reporting a member present
    // lets a typo through as before -- no worse than the silence it replaces.
    //
    // The first line is a READ FOR A MESSAGE, exactly as in `scope_grant`: it feeds
    // `nearest_member_ids` for the refusal's "did you mean", and redirects nothing.
    ("server/http.rs::agent_delegation_grant", &[
        "let suggest: Vec<String> = s.member_registry.iter_sorted().into_iter().filter(|(id, _)| !s.member_registry.is_filler(id)).map(|(id, _)| id.clone()).collect();",
        "let unvalidated = match crate::delegation::check_actions(&actions, &|m| s.member_registry.get(m).is_some(), &suggest) {",
    ]),
    // ADDED 2026-09-21 (claude-code@mcnugget, agent-lifecycle R4 -- register). The census went
    // red on the route the moment it was written.
    //
    // READING: this is a PRODUCER, the second after `tool_connect`'s mint and the first that is
    // an operator act rather than a consequence of a member showing up. Both reads are in the
    // safety direction:
    //   * `get(..).is_some()` -> already a member: return 200 having minted NOTHING and
    //     witnessed nothing. Idempotent, so a double-click cannot make two records of one id.
    //   * `ensure_member(..)` -> the mint itself. Fail-CLOSED where it can be: a synthetic or
    //     empty id yields None and the route answers 409 with nothing registered.
    // What makes a producer safe here is upstream of the registry and NOT visible in this
    // table: the id is DERIVED from the inventory record and never taken from the caller (a
    // body carrying `plugin_id` is refused outright), and an atlas id absent from this
    // machine's report registers nothing. That is the property to re-read if this route ever
    // accepts an id -- at which point it becomes #1067 with a mint attached.
    ("server/http.rs::agent_register", &[
        "crate::member_registry::ensure_member(",
        "if s.member_registry.get(&plugin_id).is_some() {",
    ]),
    // ADDED 2026-09-22 (claude-code@mcnugget, agent-lifecycle R5 -- delegations). READING:
    // presence, used to DERIVE the delegation key (`agent_key_for_lct` over the registry LCT)
    // -- so a member the registry has not recorded gets 404 and no delegation, which is #952's
    // rule: a delegation binds to an identity derived from a public key, never to a name.
    // Fail-CLOSED: no registry entry, no key, no grant. The revoke route reads it for the same
    // derivation, to check the delegation being struck belongs to THIS agent. And
    // `commit_retirement` reads it to find which delegations a retiring member holds -- a
    // member with no LCT has none, so the absent case is correctly a no-op there.
    ("server/http.rs::delegation_key_for", &[
        "let Some(lct) = s.member_registry.get(plugin_id) else {",
    ]),
    ("server/http.rs::agent_delegation_revoke", &[
        "let Some(lct) = s.member_registry.get(&plugin_id).map(|l| l.lct_id()) else {",
    ]),
    ("server/state.rs::commit_retirement", &[
        "if let Some(lct) = self.member_registry.get(member).map(|l| l.lct_id()) {",
    ]),
    // ADDED 2026-09-09 (cbp, the atomic `reassign`). READING: presence, used as a GATE, not
    // an advisory — the one thing the `scope_grant` reading above said would need its own
    // reading if it ever happened. An unknown destination is refused with 400 before any
    // durable mutation. Why a gate is right here and an advisory was right there: `scope_grant`
    // may legitimately grant AHEAD of a member's first connect, so it warns; `reassign` exists
    // only to repair a grant made to a member nobody has seen, and a reassign to another
    // unseen id would recreate that state under a new name, so it refuses.
    //
    // DEGRADATION DIRECTION: an empty or unreadable registry refuses every reassign — the
    // operator is told "not a member this daemon has recorded" and falls back to revoke +
    // grant, which still warns. Nothing is moved and nothing is silently trusted: the loud,
    // narrow direction. The opposite failure (a registry wrongly reporting presence) would
    // let a grant move to a phantom, which is exactly what the source grant already was —
    // no worse than the state being repaired, and visible on the row it produces.
    ("server/http.rs::scope_standing_reassign", &[
        "if s.member_registry.get(&to).is_none() {",
    ]),
    // ADDED 2026-09-09 (cbp, #998 display alias). READING: presence, used as a GATE on a
    // PRESENTATION write — a display alias may not be another member's real id, or the
    // console would show one member under another's name (the #1007 typo class from the
    // other side). No authority is involved: the alias store is read by the console only,
    // never by anything witnessed, and the refusal protects what a human sees.
    //
    // DEGRADATION DIRECTION: an empty or unreadable registry accepts any alias, including a
    // real member's id — the console could then mislabel, and nothing else changes: no grant,
    // no row, no reach. The wrong direction would be a registry that refuses every alias,
    // which merely leaves ids on screen. Both are cosmetic, which is the point of the design.
    ("server/http.rs::ui_alias_set", &[
        "if !alias.is_empty() && alias != plugin_id && s.member_registry.get(&alias).is_some() {",
    ]),
    // Added 2026-08-17 (codex, PR #490 NOT-SAME pass). READING, answering the question
    // this table schedules — **is this a safety use of presence?**
    //
    // NO. `scope_floor_add` reads only `member_registry.len()` and writes that number into
    // the immutable INTENT as contemporaneous context. It does not branch on the value:
    // zero, stale, or incomplete membership produces the same operator-authorized floor
    // mutation, whose stated scope is every present and future member. A bad count weakens
    // the evidence record; it cannot widen or refuse authority.
    ("server/http.rs::scope_floor_add", &[
        "let members_affected = s.member_registry.len();",
    ]),
    // Added 2026-08-07 (claude-code, the #226 invitation writer). READING, answering the
    // question this table schedules — **is this a safety use of presence?**
    //
    // RENAMED 2026-08-07, same day, by the factoring that moved the writer to the door the
    // gate actually walks through: this site was `tool_gate_escalation_open` and is now
    // `resolve_invitation`, a helper both doors call. The lines are byte-identical and the
    // reading below is unchanged — but the site is now reached from the CLAIM path too,
    // which is where the production traffic was all along, so the reading went from
    // describing a surface with no callers to describing the live one.
    //
    // NOT a gate, and structurally cannot become one: this read happens after the
    // escalation is opened, and nothing it produces is consulted by `bar_met` or can
    // refuse, delay or alter the open. A registry that returned zero members yields an
    // empty invitation list and an escalation that proceeds exactly as it does today.
    //
    // But it is CONSEQUENTIAL in the same shape as `tool_appeal`'s pool — hestia#80 — and
    // for the same reason, so it is logged here rather than waved through: presence
    // decides WHO IS ASKED. A member absent from the registry is never invited, and the
    // record then shows it as not-invited rather than as unreachable. That is the fail-
    // open direction (the escalation stands; the pool silently shrinks), which is the
    // #80 degradation exactly: the pool quietly narrows and the entry that results still
    // looks complete. The mitigation is that the invitation is RECORDED with its
    // evidence — `invited_peers` plus `invitation_evidence` (liveness at invite) plus
    // `invitation_passed_over` (cap overflow) — so a reader can tell an empty pool from
    // an unasked one. That is a record that makes the narrowing visible; it is not a
    // check that prevents it. The unclosed half: nothing distinguishes "registry holds
    // no other member" from "registry failed to load", because `state::open` fails open
    // to an empty registry. If that distinction ever matters, it is measured HERE.
    //
    // AMENDED 2026-09-15 (kimi-code, #990 — the registry's one administrative REMOVE).
    // The census went red the moment the two filter lines were written — the instrument
    // working again, on the integration binary `cargo test --lib` never runs.
    //
    // RE-AMENDED 2026-10-13 (kimi-code, claude-code's #1036 re-review): the retired
    // half of the exclusion moved OFF the registry. The pool now reads
    // `s.retired_members.is_retired(id)` — the store the ONE retire verb writes
    // (`POST /api/agents/:id/retire`, #1100, the dashboard's surface) — instead of a
    // registry tombstone this PR had added beside it; two stores could disagree, and
    // each covered half the job. CONSEQUENCE FOR THIS TABLE: the retired line names
    // no REGISTRY_SYMBOLS symbol, so this census no longer sees it — the line is
    // pinned instead by the pool tests (`a_retired_member_holds_no_invitation_slot_…`,
    // `a_retired_recognised_prefix_name_is_live_and_still_not_routed`, control
    // included). A `retired_members` consumer sweep of the whole tree belongs to a
    // follow-up: #1100's own routes predate any census of that store, and a half-
    // sweep here would read as coverage it is not.
    //
    // READING of the remaining site, against the question this table schedules — **is
    // this a safety use of presence?** The `is_filler` line is the first site in this
    // entry that EXCLUDES rather than enumerates: until now every line here built a
    // candidate list and the only subtraction was the asker itself. It gates on a
    // registry TYPE mark set at mint (never-a-member) — a SELECTION gate on a
    // rivalrous slot, and the direction the record has always wanted said out loud:
    // the names it drops are the ones that could never answer.
    //
    // Why this does not violate the rule recorded above ("presence decides WHO IS
    // ASKED" is fail-open, never an exclusion): the rule governs EVIDENCE (liveness,
    // mailbox rows — dp: *"it reorders routing, it never excludes"*), and this line
    // reads no evidence. A filler mark is a TYPE decided at mint; the retirement row
    // beside it is an administrative ACT — witnessed with who/when/why, reversible by
    // reinstate. The narrowing the reading above warns about was dangerous because it
    // was SILENT; both narrowings are witnessed and undoable, which is precisely the
    // property that makes an exclusion admissible where a silent shrink was not. The
    // `probe_residue_no_longer_evicts...` test one module over pins the evidence half
    // and passes unmodified.
    //
    // DEGRADATION DIRECTION, the question this table really asks: a WRONG mark or
    // retirement excludes a real seat — visible, attributable (`retired_by` names the
    // principal the gate authenticated), and undone by one operator command; a
    // registry that fails to load still yields the empty pool the reading above
    // already measures. Neither failure is silent, and neither can mint an
    // invitation to a name that cannot receive.
    ("server/handler.rs::resolve_invitation", &[
        ".filter(|id| !s.member_registry.is_filler(id))",
        ".iter_sorted()",
        ".member_registry",
    ]),
    // AMENDED 2026-09-17 (kimi-code, #1036 NOT-SAME review by claude-code, item 3).
    // The census went red the moment the two filter lines were written — the
    // instrument working, on the integration binary `cargo test --lib` never runs.
    // RE-AMENDED 2026-10-13 with the single-store reconciliation: the retired half
    // reads `retired_members` and so left this census's symbol set — see the
    // `resolve_invitation` entry above for why, and for where the line is pinned.
    //
    // READING of the remaining site, against the question this table schedules —
    // **is this a safety use of presence?** The reading recorded at
    // `resolve_invitation` carries over with ONE difference: this pool is MORE
    // rivalrous, not less. Invitations spend up to `MAX_INVITED_PEERS` slots;
    // this pool spends exactly ONE, on `select_arbiter`'s pick. The review found
    // the gap: `is_recognised_reasoner` is a lineage PREFIX match, so residue
    // names (`codex-cli`, `claudecode`) pass it, and act-liveness can rank one
    // first — codex acting as `codex` while its gate witnessed as `codex-cli` is
    // the measured case this file already records. An operator retiring such a
    // name reasonably reads it as out of EVERY selection path, and the open pool
    // routed the appeal to a mailbox nobody reads. The exclusion lines gate on
    // recorded STATE (the retirement row, the mint-time type mark), never on
    // evidence — dp's reorder-never-exclude rule stands beside them, exactly as
    // at `resolve_invitation`.
    //
    // DEGRADATION DIRECTION: a WRONG mark or retirement excludes a real arbiter —
    // visible, attributable (`retired_by`), undoable by one operator command, and
    // the appeal then routes to the next candidate rather than to silence; a
    // registry that fails to load yields the empty pool the tool already renders
    // as "no admissible arbiter is known". The pre-filter failure was the opposite
    // direction: a routed appeal that LOOKED answered and was not.
    ("server/handler.rs::tool_appeal", &[
        ".filter(|id| !s.member_registry.is_filler(id))",
        ".iter_sorted()",
        ".member_registry",
    ]),
    // READING for `scope_peer_pool` (#1232, 2026-10-11): presence decides WHO IS ASKED to rule a
    // gate-opened scope request — the `resolve_invitation` shape exactly, and the same fail-open
    // direction: a member absent from the registry is never invited and the pool silently
    // narrows. NOT a gate: an empty pool sends the request to the operator (the record says
    // `decided_by_default: operator`), so nothing is granted or refused by this read.
    //
    // AMENDED 2026-10-13 (kimi-code, claude-code's #1036 re-review finding): the pool now also
    // EXCLUDES by type, like the two sibling pools — the filler mark (this line) and the
    // retirement row (on `retired_members`, outside this census's symbol set; pinned by
    // `a_retired_name_holds_no_scope_peer_slot`, control included). The review's measurement:
    // with `take(3)` over the registry's ALPHABETICAL order and no liveness ranking, this was
    // the most rivalrous pool of the three — residue took two of three live slots within the
    // hour the review landed. The reading above stands: the exclusion is a witnessed,
    // undoable administrative act, never an evidence read.
    ("server/handler.rs::scope_peer_pool", &[
        ".filter(|id| !s.member_registry.is_filler(id))",
        ".iter_sorted()",
        "s.member_registry",
    ]),
    // READING for `tool_scope_arbitrate` (#952): presence, and SAFETY-BEARING — this is the
    // strongest use of the registry in the tree, so it is logged rather than waved through.
    //
    // Both lines read the ARBITER, never the asker. The first derives the arbiter's LCT id to
    // key the delegation lookup; the second takes its LCT to verify the ruling's signature
    // against the binding key, or an operational key that binding key vouched. A seat absent
    // from the registry is REFUSED by name (`scope_arbitrate_unregistered_arbiter`) and no
    // grant is minted — the fail-CLOSED direction, unlike `resolve_invitation` above, where
    // absence silently shrinks a pool.
    //
    // Why this matters more here than anywhere else in this table: `hestia_connect`
    // authenticates nobody (#63/#128), so a session's `plugin_id` is asserted. This is the one
    // MCP door that mints a STANDING grant, and the registry public key is what turns an
    // asserted name into a checked signature. If this read ever became advisory, the durable
    // widening would rest on a name a caller typed. It must stay a refusal.
    ("server/handler.rs::tool_scope_arbitrate", &[
        "let Some(arbiter_lct_id) = s.member_registry.get(&arb.plugin_id).map(|l| l.lct_id()) else {",
        "let Some(lct) = s.member_registry.get(&arb.plugin_id) else {",
    ]),
    // ADDED 2026-11-23 (hub-claude second pass on #1710, closing mcnugget-claude's census hold at
    // `d2a9c4df`; reading drafted by mcnugget-claude, corrected against the code where noted).
    // Delegation EVIDENCE (#1320, record-only slice) is a new reader of presence, at three sites:
    //
    // * `delegation_gate.rs::build` enumerates the registry to derive each member's agent key
    //   (`agent_key_for_lct`) so an operator-signed `act` scope can be matched to the session.
    // * `tool_query_policy` and `tool_witness_decision` hand the registry to `build` and record
    //   the resulting finding on the decision row.
    //
    // READING, against the question this table schedules — is this a safety use of presence?
    // NOT TODAY. Every finding is serialized with `mode: record` and `verdict_changed: false`,
    // and nothing on the decision path reads it: the verdict is computed before and without it.
    //
    // DEGRADATION DIRECTION, stated exactly because the short version is wrong in two places:
    // * A registry that is empty or lacks the member yields no MEMBER key. That is `unkeyed`
    //   only when there is also no role key, or no delegation names the role key. A session
    //   absent from the registry whose role has an LCT can still record `match` with
    //   `matched_via: role`. Absence removes member coverage; it does not remove role coverage.
    // * Fillers are NOT excluded. `build` keys every row of `iter_sorted()`, fillers included
    //   (compare `cmd_delegate_grant`, which filters them from its suggestions). A filler is
    //   keyed like any member and would match a delegation granted to its key.
    //
    // THIS READING EXPIRES with #1320's enforcement slice. The day a verdict reads the finding,
    // `build`'s use of presence decides whether an act is covered and becomes a SAFETY use. The
    // enforcement PR must redo this entry rather than inherit "evidence-only", and must answer
    // the two points above on purpose: may a role key cover a session the registry does not
    // hold, and may a filler be keyed at all.
    ("server/delegation_gate.rs::build", &[
        "for (id, lct) in members.iter_sorted() {",
    ]),
    ("server/handler.rs::tool_query_policy", &[
        "&s.member_registry,",
    ]),
    ("server/handler.rs::tool_witness_decision", &[
        "&s.member_registry,",
    ]),
    // RENAMED 2026-12-01 (legion-claude, #1773 gaps 1 and 2): the same producer, the same call.
    // `tool_connect`'s body moved into `tool_connect_handed`, which also takes how the caller
    // was admitted (its listener and kernel uid) so the session can remember it; `tool_connect`
    // is now the in-process wrapper. The mint is unchanged and reads nothing new: the
    // acquisition basis is not consulted to decide whether a member is minted.
    ("server/handler.rs::tool_connect_handed", &[
        "crate::member_registry::ensure_member(",
    ]),
    // Startup preloading is a producer, not an authorization decision. It mints only the
    // durable LCT that the member's first connect would mint later; synthetic and shared
    // pseudo-seat exclusions stay explicit, and no session, role or grant is created.
    ("server/state.rs::warm_configured_members", &[
        "crate::member_registry::ensure_member(",
    ]),
    ("server/state.rs::open", &[
        "let mut member_registry = crate::member_registry::load_members(&vault);",
    ]),
];

const REGISTRY_SYMBOLS: &[&str] = &[
    ".member_registry",
    "load_members(",
    "ensure_member(",
    "attach_citizenship(",
    "MemberRegistry::",
    ".iter_sorted(",
];

/// Definition lines of the registry fns are excluded from the registry
/// census — same rule that excludes `fn member_lct` from the naming census.
const REGISTRY_DEF_FNS: &[&str] = &["load_members(", "ensure_member(", "attach_citizenship("];

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in
        fs::read_dir(dir).unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()))
    {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            rs_files(&path, out);
        } else if path.extension().map_or(false, |x| x == "rs") {
            out.push(path);
        }
    }
}

/// The production lines of a file: everything OUTSIDE a `#[cfg(test)] mod` block.
///
/// The cut must be a `#[cfg(test)]` in ITEM POSITION at column 0 whose next
/// non-blank line opens a module — the same item-position discipline
/// [`fn_item_name`] applies to `fn`, and for the same reason, one severity
/// worse. A raw `text.find("#[cfg(test)]")` cuts on the token wherever it
/// appears, and in this tree it appears twice where it must not:
/// `constellation.rs:96` writes it inside a doc comment (1088 production
/// lines below the cut) and `operator_auth.rs:71` uses it as an item-level
/// attribute on a test-only helper INSIDE a production impl (496 lines
/// below). A consumer written below either cut is invisible to this census
/// and the test stays GREEN — verified by inserting one identical registry
/// consumer twice into `constellation.rs`: above the cut RED and named,
/// below the cut green (claude-code, 2026-07-28). The `fn`-in-a-comment
/// defect cried wolf; this one goes quiet, which is the worse direction.
///
/// **2026-08-02, claude-code — the same quiet defect, one layer up, found by
/// walking into it.** This was `prod_prefix`, returning everything before the
/// FIRST test module and calling it "the trailing `#[cfg(test)] mod`". That
/// name encodes an assumption — one test module, at the end — which
/// `handler.rs` has never satisfied: it carries **nine** `#[cfg(test)]` blocks
/// interleaved with production code, the first at line 4778 of 10050. So the
/// census read 47% of the largest and most governance-dense file in the tree
/// and reported on all of it. Everything past 4778 was invisible: the entire
/// gate-escalation surface, and four live `member_lct` attribution sites that
/// have never appeared in the pinned table.
///
/// It was found because adding a tenth production fn below the cut went red on
/// one of its two new naming sites and green on the other. A tripwire that
/// fires on half of a change is how you learn the tripwire is the thing being
/// measured — and had the new code landed entirely below 4778, the census
/// would have stayed green through a whole new consequential surface.
///
/// So the scan now SKIPS test modules and resumes after them, rather than
/// stopping at the first one. The end of a module is a `}` at column 0: an
/// item-position brace, the mirror of the item-position rules above, and far
/// more robust than counting braces through test bodies full of `json!({..})`
/// and string literals. If a file is ever formatted so that a top-level item
/// does not close at column 0, this reverts to over-scanning — a LOUD failure
/// (test code shows up in the census and a human dispositions it), which is
/// the correct direction for this instrument to fail.
fn production_lines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut lines = text.lines().enumerate().peekable();
    let all: Vec<&str> = text.lines().collect();
    let mut skipping = false;
    while let Some((i, line)) = lines.next() {
        if skipping {
            // Item-position closing brace ends the module.
            if line == "}" {
                skipping = false;
            }
            continue;
        }
        if line.starts_with("#[cfg(test)]") {
            // Look ahead past blank lines for a module opener.
            let opens_mod = all[i + 1..]
                .iter()
                .find(|l| !l.trim().is_empty())
                .is_some_and(|l| {
                    let t = l.trim_start();
                    t.starts_with("mod ") || t.starts_with("pub mod ")
                });
            if opens_mod {
                skipping = true;
                continue;
            }
        }
        out.push(line);
    }
    out
}

/// The name defined by a `fn` item on this line, if any. The `fn` keyword
/// must sit in item position — start of the trimmed line, after any
/// visibility/modifier prefixes — so prose like "a new helper fn above" in a
/// comment can never hijack the enclosing-fn tracking (an innocent-edit red
/// is how a team learns to ignore red).
fn fn_item_name(line: &str) -> Option<String> {
    const PREFIXES: &[&str] = &[
        "pub(crate) ",
        "pub ",
        "async ",
        "const ",
        "unsafe ",
        "extern \"C\" ",
    ];
    let mut t = line.trim_start();
    loop {
        match PREFIXES.iter().find_map(|p| t.strip_prefix(p)) {
            Some(rest) => t = rest,
            None => break,
        }
    }
    let rest = t.strip_prefix("fn ")?;
    let name: String = rest
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    if name.is_empty() { None } else { Some(name) }
}

/// Walk `src`, and for every line matching `symbols` (in the production
/// prefix, skipping registry fn definition lines when `skip_defs`) record
/// its trimmed text under `(file, enclosing fn)`.
///
/// ENCLOSING, not most-recently-declared (#907 review, 2026-09-06). The first version set
/// `current_fn` to the last `fn` token it had seen and never restored it, so a fn's ownership
/// of its own lines ended at the first NESTED fn inside it — every consumer line after that
/// point was filed under the helper. On #907's branch that is not hypothetical: `tool_connect`
/// declares a nested `fn witness_refusal`, and the pinned table it produces says the nested
/// helper calls `crate::member_registry::ensure_member(` while `tool_connect` does not. Both
/// halves are false, and this table's whole job is to schedule a human's reading of exactly
/// that line ("is this a safety use of presence?"). A table that names the wrong function
/// sends the reading to the wrong place, and blessing it writes the error into the pin.
///
/// Ownership is tracked by INDENTATION, the same item-position discipline `production_lines`
/// uses to find the test module's closing brace, and for the same reason: it needs no Rust
/// parser and it is exact on rustfmt-formatted code, where a fn's closing brace sits at the
/// column of its `fn`. A stack of `(name, indent)` opens on a fn item line and closes on a
/// `}` at or left of that indent. The assumption is stated because it is falsifiable: hand-
/// formatted code that closes a fn at the wrong column would mis-scope, and `cargo fmt --check`
/// is the guard that keeps that out of this tree.
fn census(symbols: &[&str], skip_defs: bool) -> BTreeMap<String, Vec<String>> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rs_files(&src, &mut files);

    let mut found: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for f in &files {
        let text = fs::read_to_string(f)
            .unwrap_or_else(|e| panic!("read {}: {e}", f.display()));
        let rel = f
            .strip_prefix(&src)
            .expect("walked file is under src")
            .to_str()
            .expect("utf-8 path")
            .replace('\\', "/");
        let lines = production_lines(&text);
        for (line, current_fn) in lines.iter().zip(fn_owners(&text)) {
            let line = *line;
            if !symbols.iter().any(|s| line.contains(s)) {
                continue;
            }
            if skip_defs
                && line.contains("fn ")
                && REGISTRY_DEF_FNS.iter().any(|d| line.contains(d))
            {
                continue;
            }
            found
                .entry(format!("{rel}::{current_fn}"))
                .or_default()
                .push(line.trim().to_string());
        }
    }
    for lines in found.values_mut() {
        lines.sort();
    }
    found
}

fn expected(table: &[(&str, &[&str])]) -> BTreeMap<String, Vec<String>> {
    table
        .iter()
        .map(|(k, v)| (k.to_string(), v.iter().map(|s| s.to_string()).collect()))
        .collect()
}

/// Trimmed production lines of one named fn in one file under `src`, using
/// the same item-position fn tracking as `census`. Matching is on the base
/// name (a `#N` suffix, if the key carries one, is stripped): no file in the
/// pinned sets currently needs the suffix, and if one ever does, the line
/// census goes red first and schedules the human this helper would need.
fn fn_production_lines(rel: &str, want_fn: &str) -> Vec<String> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let text = fs::read_to_string(src.join(rel))
        .unwrap_or_else(|e| panic!("read {rel}: {e}"));
    let want = want_fn.split('#').next().unwrap_or(want_fn);
    production_lines(&text)
        .iter()
        .zip(fn_owners(&text))
        .filter(|(_, owner)| owner.split('#').next().unwrap_or(owner) == want)
        .map(|(line, _)| line.trim().to_string())
        .collect()
}

/// The ENCLOSING fn of every production line of `text`, in the order `production_lines`
/// returns them — the whole of this file's lexical-ownership reading, in one place both
/// consumers call, so a sabotage arm can drive it on a fixture rather than on the tree.
///
/// A fn opens on its item line and closes on a `}` at or left of that line's column. The
/// closing brace itself is attributed to the PARENT (the pop runs before the line is read),
/// which is what makes a fn's last line its own and the line after it the parent's.
///
/// Repeat names get the `#N` suffix the tables use, counted per file in item order.
fn fn_owners(text: &str) -> Vec<String> {
    let mut stack: Vec<(String, usize)> = Vec::new();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut out = Vec::new();
    for line in production_lines(text) {
        let indent = indent_of(line);
        let code = code_before_comment(line);
        if code == "}" {
            while stack.last().is_some_and(|(_, w)| *w >= indent) {
                stack.pop();
            }
        }
        if let Some(name) = fn_item_name(line) {
            // A DECLARATION OPENS NO SCOPE. `fn malloc_trim(pad: usize) -> c_int;` in an
            // `extern "C"` block, and a trait's method signatures, have no body, so pushing
            // them starts a scope nothing closes until an enclosing brace does — every line
            // after such a declaration would be filed under it (#975 review). Two live today
            // (`vault/storage.rs::flock`, `server/http.rs::malloc_trim`), neither followed by
            // a pinned symbol, so no table moves either way; the fixture arm is what holds it.
            // Bounded honestly: a declaration whose signature WRAPS to several lines does not
            // end in `;` on its item line and still opens a scope, closed by the block around
            // it. None exist here; if one appears, this is where it is handled.
            if !code.ends_with(';') {
                // The `#N` ordinal counts scopes that can own a line, so adding an extern
                // declaration cannot renumber the real fns the tables key on.
                let n = seen.entry(name.clone()).or_insert(0);
                *n += 1;
                let display = if *n == 1 { name } else { format!("{name}#{n}") };
                stack.push((display, indent));
            }
        }
        out.push(
            stack
                .last()
                .map(|(n, _)| n.clone())
                .unwrap_or_else(|| "(top-level)".to_string()),
        );
    }
    out
}

/// Leading-space count. This tree is `cargo fmt`-formatted and uses no tabs; a tab would
/// count as one column, which mis-scopes rather than crashes. The arms below assert the
/// property on realistic formatting rather than trusting this note.
fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The line with any trailing `//` comment and inline `/* … */` spans removed, trimmed.
///
/// USED ONLY TO CLASSIFY THE LINE — does it close a scope, is it a bodyless declaration —
/// never to decide whether a line matches the symbol set. The tables pin the trimmed text of
/// call-site lines exactly as written, comments included, and stripping there would move every
/// pinned line that carries one.
///
/// The `//` cut is naive about string literals, and that is safe HERE for a reason worth
/// stating: a wrong cut can only shorten the line, and the two questions asked of the result
/// are "is it exactly `}`" and "does it end in `;`". `println!("//");` cuts to `println!("`,
/// which answers no to both, as it should. What the cut buys is the case that matters:
/// `}  // end of the helper` is a closing brace, and the first version of this reader — which
/// compared the whole trimmed line to `}` — left that fn open forever (#975 review, GPT).
fn code_before_comment(line: &str) -> String {
    let mut s = line.to_string();
    while let Some(a) = s.find("/*") {
        match s[a..].find("*/") {
            Some(b) => s.replace_range(a..a + b + 2, ""),
            None => {
                s.truncate(a);
                break;
            }
        }
    }
    if let Some(i) = s.find("//") {
        s.truncate(i);
    }
    s.trim().to_string()
}

/// SABOTAGE ARM (#907 review, 2026-09-06). The reading this file needs is *enclosing* fn, and
/// the cheap reading — "the last `fn` token I saw" — is indistinguishable from it on a file
/// with no nested fns, which is most files. It is not indistinguishable on `tool_connect`,
/// which declares `fn witness_refusal` inside itself: under the cheap reading every consumer
/// line after that helper is filed under the helper, so the table asserts that a nested
/// closure-shaped helper mints members and that the connect handler does not. Measured on
/// #907's branch: the registry census went red naming
/// `handler.rs::witness_refusal: ["crate::member_registry::ensure_member("]` against an
/// expected `handler.rs::tool_connect`, and blessing that table would have written the false
/// attribution into the pin.
///
/// Each assertion below is FALSIFIED by the cheap reading, so this test fails if the tracker
/// regresses to it — that is the arm, not the coverage.
#[test]
fn a_nested_helper_does_not_own_the_lines_after_it() {
    let src = "\
fn outer() {
    let reg = &state.member_registry;
    fn helper(x: u8) -> u8 {
        x + 1
    }
    crate::member_registry::ensure_member(reg);
}

pub struct State {
    pub member_registry: MemberRegistry,
}

impl State {
    fn open() -> Self {
        Self { member_registry: MemberRegistry::new() }
    }
}
";
    let lines = production_lines(src);
    let owners = fn_owners(src);
    assert_eq!(lines.len(), owners.len(), "one owner per production line");
    let owner_of = |needle: &str| -> String {
        let i = lines
            .iter()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("fixture line {needle:?} not found"));
        owners[i].clone()
    };

    // THE MEASURED CASE. Under the cheap reading this is "helper".
    assert_eq!(
        owner_of("ensure_member(reg)"),
        "outer",
        "a line after a nested fn still belongs to the fn that lexically contains it"
    );
    // The nested fn still owns its own body.
    assert_eq!(owner_of("x + 1"), "helper");
    // The line before it was never in doubt, and must not become collateral.
    assert_eq!(owner_of("&state.member_registry"), "outer");
    // Items outside any fn belong to no fn. Under the cheap reading this is "helper" too:
    // a struct field filed under a function is how a pinned table grows a member it can
    // never explain.
    assert_eq!(
        owner_of("pub member_registry: MemberRegistry"),
        "(top-level)",
        "a struct field belongs to no fn"
    );
    // A method inside an impl opens and closes like any other fn.
    assert_eq!(owner_of("Self { member_registry"), "open");
    // Nothing is left open at the end of a balanced file.
    assert_eq!(owners.last().map(String::as_str), Some("(top-level)"));
}

/// A nested fn closed by `} // comment` is closed (#975 review, GPT). rustfmt keeps a trailing
/// comment on a closing brace, so this is valid formatting the first reader mis-read: it
/// compared the whole trimmed line to `}`, found `} // done`, and left the helper open — the
/// same false ownership the enclosing-fn repair exists to end, reintroduced by punctuation.
///
/// LATENT, measured: zero production `}` lines in this tree carry a trailing comment (main
/// 40cf00de and `legion/connect-pop` 957e3fe, both 0). So no pinned table can hold this — a
/// tree-derived pin cannot see a shape the tree does not contain, which is exactly why the
/// acceptance rule for these readers is a synthetic fixture that makes the cheap
/// implementation disagree with the intended one.
#[test]
fn a_closing_brace_with_a_trailing_comment_still_closes_its_fn() {
    let src = "\
fn outer() {
    fn helper() {
        let inner = a.member_registry;
    } // the helper ends here, and rustfmt keeps this comment
    crate::member_registry::ensure_member(reg);
    let after = b.member_registry;
} /* and a block comment closes the outer one */

pub struct S {
    pub member_registry: R,
}
";
    let lines = production_lines(src);
    let owners = fn_owners(src);
    let owner_of = |needle: &str| {
        owners[lines.iter().position(|l| l.contains(needle)).expect("fixture line")].clone()
    };
    assert_eq!(owner_of("let inner"), "helper");
    // Both FAIL when the pop test is `line.trim() == "}"`: the helper never closes.
    assert_eq!(
        owner_of("ensure_member(reg)"),
        "outer",
        "a closing brace with a trailing comment closes the helper, so the parent owns what follows"
    );
    assert_eq!(owner_of("let after"), "outer");
    assert_eq!(
        owner_of("pub member_registry: R"),
        "(top-level)",
        "and a closing brace with a block comment closes the outer fn"
    );
}

/// A bodyless `fn …;` opens no scope (#975 review, GPT). `extern "C"` blocks and trait method
/// signatures declare functions that own no lines; pushing one starts a scope that only an
/// enclosing brace can close, so every line after it is filed under a function that has no
/// body to contain them.
///
/// LIVE but currently harmless, measured on main: two such items (`vault/storage.rs::flock`,
/// `server/http.rs::malloc_trim`), neither followed by a pinned symbol inside its block, so
/// the tables are identical either way. Recorded as a count rather than a reassurance.
#[test]
fn a_bodyless_fn_declaration_opens_no_scope() {
    let src = "\
extern \"C\" {
    fn malloc_trim(pad: usize) -> c_int;
}

static REG: Registry = Registry::new();

fn real() {
    let x = s.member_registry;
}
";
    let lines = production_lines(src);
    let owners = fn_owners(src);
    let owner_of = |needle: &str| {
        owners[lines.iter().position(|l| l.contains(needle)).expect("fixture line")].clone()
    };
    // FAILS when a declaration pushes: the static, and the `}` closing the extern block,
    // are filed under `malloc_trim`.
    assert_eq!(
        owner_of("static REG"),
        "(top-level)",
        "an item after a bodyless declaration belongs to no fn"
    );
    assert_eq!(owner_of("let x"), "real", "and the next real fn owns its own body");
    assert!(
        !owners.iter().any(|o| o == "malloc_trim"),
        "a declaration owns no line at all: {owners:?}"
    );
}

/// The `#N` suffix is per NAME per file and survives the stack, so two same-named nested
/// helpers stay distinguishable — the tables key on the suffixed form. The ordinal counts
/// scopes that can own a line, so a bodyless declaration sharing a name with a real fn does
/// not renumber it (the wrapper-over-`extern` shape, which this tree has).
#[test]
fn repeat_fn_names_keep_their_ordinal_suffix() {
    let src = "\
fn a() {
    fn dup() {
        let one = x.member_registry;
    }
    let mid = y.member_registry;
    fn dup() {
        let two = z.member_registry;
    }
}
";
    let lines = production_lines(src);
    let owners = fn_owners(src);
    let owner_of = |needle: &str| {
        owners[lines.iter().position(|l| l.contains(needle)).expect("line")].clone()
    };
    assert_eq!(owner_of("let one"), "dup");
    assert_eq!(owner_of("let mid"), "a", "the parent resumes between the two helpers");
    assert_eq!(owner_of("let two"), "dup#2");
}

#[test]
fn member_lct_consumer_census_is_exact() {
    let found = census(&[".member_lct(", ".same_entity("], false);
    let projected: Vec<(&str, &[&str])> = MEMBER_LCT_CENSUS
        .iter()
        .map(|(k, v, _)| (*k, *v))
        .collect();
    let expected = expected(&projected);
    assert_eq!(
        found, expected,
        "\n\nCENSUS RED — the naming-function consumer set changed.\n\
         This table pins ATTRIBUTION hygiene AND name-gates, not presence\n\
         (see header). Before editing it, read the delta and answer BOTH\n\
         questions: does this change who gets named, and does any derived\n\
         name get COMPARED to decide control flow? Assign the site's\n\
         SiteClass accordingly — a Predicate also pins its comparison in\n\
         MEMBER_LCT_PREDICATE_CENSUS — then record the reading in the header.\n\
         found:    {found:?}\n\
         expected: {expected:?}\n"
    );
}

/// The class column and the comparison-pin table must describe the same site
/// set, and every pinned comparison must exist verbatim in the named fn.
/// This is the assertion that makes a NEW refusal-on-a-name go red as a
/// gate: the author who tags a site `Predicate` is compile-compelled to pin
/// its comparison, and the author who weakens a comparison without touching
/// any `.member_lct(` line is caught here, where the line census is blind.
#[test]
fn member_lct_predicate_sites_pin_their_comparison() {
    let tagged: std::collections::BTreeSet<&str> = MEMBER_LCT_CENSUS
        .iter()
        .filter(|(_, _, c)| *c == SiteClass::Predicate)
        .map(|(k, _, _)| *k)
        .collect();
    let pinned: std::collections::BTreeSet<&str> =
        MEMBER_LCT_PREDICATE_CENSUS.iter().map(|(k, _)| *k).collect();
    assert_eq!(
        tagged, pinned,
        "\n\nCENSUS RED — the Predicate class column and the comparison-pin table\n\
         disagree. Every site that gates on a name must pin its comparison line,\n\
         and only those sites may appear in MEMBER_LCT_PREDICATE_CENSUS.\n\
         tagged: {tagged:?}\n\
         pinned: {pinned:?}\n"
    );
    for (site, lines) in MEMBER_LCT_PREDICATE_CENSUS {
        let (file, f) = site.rsplit_once("::").expect("site key is file::fn");
        let body = fn_production_lines(file, f);
        assert!(
            !body.is_empty(),
            "\n\nCENSUS RED — predicate site {site} resolves to no production lines:\n\
             the fn was renamed, moved, or deleted. Re-key or re-classify the site.\n"
        );
        for want in *lines {
            assert!(
                body.iter().any(|l| l == want),
                "\n\nCENSUS RED — the comparison this site is classified on was edited\n\
                 or removed.\nsite: {site}\nmissing line: {want}\n\
                 If the gate moved, re-pin it. If it was deleted, the site is no\n\
                 longer a Predicate and the class column must change DELIBERATELY —\n\
                 a name-gate quietly becoming hygiene is the defect this table\n\
                 exists to catch.\n"
            );
        }
    }
}

#[test]
fn member_registry_consumer_census_is_exact() {
    let found = census(REGISTRY_SYMBOLS, true);
    let expected = expected(REGISTRY_CENSUS);
    assert_eq!(
        found, expected,
        "\n\nCENSUS RED — the member-PRESENCE consumer set changed.\n\
         This test asserts the ENUMERATION, not the property (see header).\n\
         Before editing the table, read the new/removed call site and answer:\n\
         is this a safety use of presence? Then record that reading in the\n\
         header.\n\
         found:    {found:?}\n\
         expected: {expected:?}\n"
    );
}
