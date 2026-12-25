//! Gate self-write escalation — a human approval gate on writes to the governance surface.
//!
//! Stage 2 of the ruling dp gave on 2026-07-29, PR #97 having landed stage 1:
//!
//! > "yes, witnessed read, write refused with escalation, fail closed. escalate to human for
//! > approval (there are legit times when we are actually working on the file), deny on timeout
//! > of a couple minutes."
//!
//! Stage 1 refuses every write to the gate's own code. That is correct and it is also too much:
//! the fleet legitimately edits its gates (#55, #89, #90 in one week). This restores that path
//! and puts a human across it.
//!
//! # What this is NOT, said first
//!
//! **This is not a security boundary against a determined member, and must never be described as
//! one.** hestia is assurance profile **A1** — a cooperative gate, not OS isolation. Every member
//! runs as the same UID as the operator (HST-009), so a member CAN run the approve command itself.
//! Nothing here prevents that, and a design that claimed otherwise would be the reassuring bit
//! that is identical to the null state.
//!
//! What it actually buys, in order of how much it is worth:
//!
//! 1. **The legitimate case stops being blocked.** That is the whole point. dp said there are
//!    real times we work on the file, and stage 1 alone makes those impossible.
//! 2. **Self-approval leaves a record.** Running the approve command is itself a tool call, so
//!    it passes the gate and is witnessed like any other. The evasion is not blocked and it is
//!    not silent. NOTE: it is not yet given its own event class — an earlier draft of this
//!    comment named a `gate_self_approval` severity that does not exist, which would have sent
//!    the next reader looking for a door that was never built.
//! 3. **Every decision names its channel.** `via` records whether approval arrived from the
//!    local CLI (same-UID, weak) or an authenticated operator HTTP session (LCT
//!    challenge/response, strong). A reader can weigh them differently because they ARE
//!    different, and collapsing them into "approved" would throw away the only evidence that
//!    distinguishes them.
//!
//! Climbing the assurance ladder is the fix for (1) and (2); it is not available today, and
//! pretending otherwise is worse than the gap.
//!
//! # Fail-closed, in the three places it has to be
//!
//! Every uncertain branch DENIES, because the alternative is a governance write that proceeded
//! because nobody said no:
//!
//! * **Timeout.** A pending escalation past its deadline is `Expired`, which the hook treats as a
//!   deny. Nobody has to be watching for the safe thing to happen.
//! * **Unknown id.** A poll for an id this store has never seen returns `Expired`, not an error
//!   the caller might mistake for "still working on it".
//!
//!   This used to add: *"a daemon restart drops the store, so every escalation in flight across a
//!   restart correctly reads as denied."* True as written, and it described a real cost as if it
//!   were a safety property. Deploying a law change REQUIRES a restart, so the act of governing
//!   destroyed the governance: on 2026-08-01 dp approved a governance write and a deploy minutes
//!   later erased the ruling — a human had decided and the system had no memory of it. Under
//!   fail-closed with one gate, that is a fleet stopped mid-approval with the approval gone.
//!
//!   The store is now REHYDRATED from the chain at startup (`rehydrate`), so a decision is
//!   durable because it was witnessed. Fail-closed is unchanged and is what makes replay safe:
//!   anything the replay cannot positively identify as a grant is not a grant, a spent approval
//!   restores spent, and a decision whose `opened` entry is outside the window is skipped rather
//!   than synthesised.
//! * **A hook that cannot wait.** The harness gives `pre_tool_use.py` **5 seconds**, and a hook
//!   it kills yields neither `exit 2` nor a JSON deny — Claude Code then runs the tool anyway.
//!   So waiting in-hook for a human fails OPEN, not closed. The shape is therefore deny-now /
//!   decide-out-of-band / retry: refuse immediately, let a human decide whenever, and let the
//!   member re-issue the write to `claim` the approval in one fast round trip.
//! * **Late decision.** `decide` REFUSES once expired. Otherwise an operator approving at T+150s
//!   would flip a verdict the hook already acted on at T+120s, and the record would disagree
//!   with what happened.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

/// The act every claiming test states at BOTH ends (#539). Before act binding, the claim
/// compared nothing to the act — so these fixtures opened with no act at all and still spent
/// the permit. That the tests needed changing at all is the defect, visible in the fixtures.
#[cfg(test)]
const TEST_ACT: &str = "Edit -> /repo/core/src/example_target.rs";

/// How long a pending escalation stays decidable.
///
/// It was 120s, from dp's original instruction: *"deny on timeout of a couple minutes."* That
/// number was correct for the design it was written against and is wrong for the one that
/// shipped, so it is worth being explicit about why rather than quietly changing it.
///
/// **What "a couple of minutes" was bounding.** In the first design the hook BLOCKED, waiting
/// in-process for a decision. Two minutes was a bound on *how long a member sits frozen* — a
/// generous ceiling on the cost of asking. The blocking design was removed (it failed OPEN
/// under the harness timeout; see the module header), and replaced with deny-now /
/// decide-out-of-band / retry.
///
/// **Nothing waits any more.** The write is refused immediately and stays refused. The window
/// is no longer a member sitting frozen; it is only *how long a decider has to answer before
/// the ask goes stale*. The constraint the 120s was protecting no longer exists, and keeping
/// the number preserved the digit while discarding the reason.
///
/// **And it made peer arbitration unusable.** #118 lets a NOT-SAME peer rule an escalation, and
/// a peer is ASYNCHRONOUS — another agent on another schedule, reached by a mesh notice it will
/// see when it next drains. Two minutes means it essentially never arrives in time. Measured
/// 2026-07-30: escalation `8bb08a85` was opened, kimi-code was notified over the mesh, and it
/// expired unruled. Not a failure of the peer; a window sized for someone already watching.
///
/// One hour is sized for the decider that actually exists. It costs nothing to be generous
/// here: a pending escalation permits NOTHING, so a longer window widens no permission — it
/// only widens the chance that somebody answers. What must stay tight is
/// `APPROVAL_CLAIM_WINDOW_SECS`, because that one bounds how long a GRANTED approval can be
/// ridden, and that is where a loose number would actually cost something.
pub const DEFAULT_TTL_SECS: u64 = 3600;
/// The largest file the daemon will read to measure an act's payload. A governance-closure
/// file is a hook or a ledger — kilobytes. The cap is not a tuning knob but a refusal to let
/// an act name /dev/zero and turn a gate check into an unbounded read.
pub const MAX_MEASURED_PAYLOAD_BYTES: u64 = 8 * 1024 * 1024;

/// Why a bounded read returned no bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundedRead {
    /// Missing, a directory, a FIFO, a device -- anything that is not a regular file. A FIFO or
    /// `/dev/zero` is exactly the path an unbounded reader never returns from.
    NotAFile,
    /// Larger than the cap: the size metadata reported, or -- if the file grew between the
    /// `stat` and the read -- the number of bytes read before the reader stopped at cap + 1.
    TooLarge(u64),
    /// A regular file the daemon could not open or read.
    Unreadable,
}

/// Read a regular file of at most `cap` bytes, and NEVER more than `cap + 1` bytes of it.
///
/// WHY (GPT hold on #1064, 2026-09-29): the patch path checked `MAX_MEASURED_PAYLOAD_BYTES`
/// only after `fs::read` had allocated the whole file, so the cap changed a label and bounded
/// nothing. The size is checked from metadata BEFORE any allocation, and the read itself is
/// `take(cap + 1)`, so a file swapped or grown between the check and the read still cannot
/// make this allocate more than the cap plus one byte. Every measurement a decision surface or
/// an approval binding makes goes through here, so the bytes shown and the bytes bound share
/// one bound.
pub fn read_regular_file_bounded(p: &std::path::Path, cap: u64) -> Result<Vec<u8>, BoundedRead> {
    use std::io::Read;
    let meta = std::fs::metadata(p).map_err(|_| BoundedRead::NotAFile)?;
    if !meta.is_file() {
        return Err(BoundedRead::NotAFile);
    }
    if meta.len() > cap {
        return Err(BoundedRead::TooLarge(meta.len()));
    }
    let f = std::fs::File::open(p).map_err(|_| BoundedRead::Unreadable)?;
    let mut buf = Vec::with_capacity(meta.len() as usize);
    f.take(cap.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|_| BoundedRead::Unreadable)?;
    if buf.len() as u64 > cap {
        return Err(BoundedRead::TooLarge(buf.len() as u64));
    }
    Ok(buf)
}

/// Lower-case hex sha256 -- the one spelling of a payload digest used everywhere it is bound
/// or shown.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

/// How long an APPROVAL stays claimable after it is granted.
///
/// This exists because the hook cannot wait. `plugin.json` and the live `settings.json` both
/// give `pre_tool_use.py` a **5 second** harness timeout, and a hook the harness kills produces
/// neither `exit 2` nor a JSON deny — Claude Code treats that as a non-blocking error and **runs
/// the tool anyway**. A 135-second in-hook wait therefore did not fail closed; it failed OPEN,
/// with a `gate_escalation_opened` entry on the chain making it look like process had happened
/// while the write sailed through underneath. kimi-code caught it (PR #114 review), and
/// `law_inject.py:39` had the invariant written down the whole time: the hook's budget must stay
/// BELOW its settings.json timeout, "or the harness wins and the guarantee is void again."
///
/// So the shape is deny-now / decide-out-of-band / retry: the write is refused immediately, a
/// human decides whenever, and the member re-issues the write, which claims the approval in one
/// fast round trip. This window is how long that retry stays possible. Long enough to be humane,
/// short enough that an approval cannot be ridden days later.
pub const APPROVAL_CLAIM_WINDOW_SECS: u64 = 600;

/// Terminal entries older than this are dropped on the next `open`. Housekeeping only — it can
/// never change an answer, because a missing id and an expired id are already the same verdict.
pub const REAP_KEEP_SECS: u64 = 3_600;

/// Upper bound on the store, so a member cannot exhaust memory by opening escalations in a loop.
/// Reaching it is itself refused rather than silently evicting — evicting the oldest would let a
/// flood erase a pending decision, which is a way to turn a deny into a nothing.
pub const MAX_PENDING: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    Approved,
    Denied,
    /// Deadline passed with no decision, OR the id is unknown to this store. Both are denies.
    Expired,
}

impl Status {
    /// The single place that answers "may the write proceed?". Only one variant says yes, and it
    /// says yes by name rather than by not being a known failure.
    pub fn permits_write(self) -> bool {
        matches!(self, Status::Approved)
    }
}

/// How a decision reached us. Not cosmetic: these carry different evidential weight and the
/// record must keep them apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    /// Authenticated operator HTTP session (LCT challenge/response). Strong.
    OperatorSession,
    /// Local CLI, authenticated only by filesystem access to HESTIA_HOME. Same-UID as every
    /// member on this box, so this is convenience, not proof.
    ///
    /// NOTHING OUTSIDE TESTS CONSTRUCTS THIS. Verified crate-wide 2026-07-31 (claude-code,
    /// kimi-code): every `Channel::LocalCli` in `core/src` sits inside a `#[cfg(test)]` module.
    /// That is an absent caller, not a design property — and read `bar_met` before you supply
    /// one. `is_sovereign` counts this variant as the `sov` conjunct of `SovereignPlusPeer`,
    /// the bar reserved for the surfaces whose silent compromise ends the model. Wire up a
    /// member-reachable producer and that bar is met by two same-UID members with filesystem
    /// access: the two-CHANNEL requirement becomes one channel wearing two names, while the
    /// diff reads as plumbing. The steward's note at `bar_for` says the sovereign half being
    /// hard to reach is the intended state — those writes wait rather than proceed under a
    /// weaker bar. Making it reachable IS that policy change, and belongs in a reviewed diff
    /// that says which bar it is lowering.
    LocalCli,
    /// A NOT-SAME peer member decided it, through the same independence rules the appeal
    /// arbiter uses. At A1 this is not an enforced boundary — the peer shares this UID — so it
    /// is recorded SECOND-PARTY REVIEW, not a stronger permission. What it buys is that the
    /// approval was looked at by something that is not the asker, and the record says how
    /// different that something is.
    PeerMember,
    /// THE ASKER'S OWN statement about its request (#935). This is self-declared evidence,
    /// never second-party review: `bar_met` counts it toward no bar and `peer_participation`
    /// reports it separately rather than leaving "offered" indistinguishable from "silent".
    SelfEvidence,
    /// THE ASKER ITSELF, refusing its own request. Not a review of any kind — the weakest
    /// thing in this enum, and deliberately its own name rather than a `PeerMember` with an
    /// absent `independence`.
    ///
    /// It can only ever accompany a DENY (`arbiter::eligibility_for` returns
    /// `SelfWithdrawal` solely in the AgainstAppellant direction), so nothing recorded under
    /// this channel ever authorised a write. `is_sovereign` excludes it and `bar_met`
    /// therefore counts it toward no bar; that is the point of a separate variant. A
    /// withdrawal filed as `PeerMember` would read, correctly in every field, as though a
    /// second party had looked at it.
    SelfWithdrawn,
    /// A ROLE-BOUND REASONER THE PLANE INVOKED for one act — the lean path (cbp,
    /// `the-lean-path-a-role-invocation-is-not-a-harness`, 2026-09-03). The occupant is a
    /// FILLER of a role (web4 `RoleAssignment`: authority binds to the role, the filling
    /// entity rotates), signed custodially by the plane under a durable per-(backend,
    /// resolved-model) member LCT. It is a factor, never a ruling: `is_sovereign` excludes
    /// it and `bar_met` counts it toward NO bar, on EITHER arm.
    ///
    /// WHICH ARM IS LOAD-BEARING: `SingleApprover`, not `SovereignPlusPeer`. Read `bar_met`
    /// — the peer conjunct of the two-bar stopped deciding on 2026-08-06, so an invoked
    /// factor misfiled as `PeerMember` there only corrupts `peer_participation()`. On
    /// `SingleApprover`, which `bar_for` makes the DEFAULT for everything outside the four
    /// enforcement-path markers, `peer` alone suffices: the same misfiling CLEARS the bar,
    /// alone, on an escalation the plane opened, with no human and no peer in the loop —
    /// the plane approving its own write. This variant is the only thing standing between
    /// the lean path and that. It is the `LocalCli` hazard one seat over: *"the two-CHANNEL
    /// requirement becomes one channel wearing two names."*
    ///
    /// Three refusals hold the line, all in this module: `decide` refuses this channel as
    /// `decided_via` (`DecideError::InvokedCannotRule`); `attach_invoked` is the ONLY
    /// producer and it requires `Invocation` provenance and a computed `Independence`
    /// (`None` reads as "not computed", and the plane knows exactly who it invoked); and
    /// `peer_participation` reports it under its own count, never as a peer.
    Invoked,
}

/// A stated evidence threshold — the bar an approval must clear, RECORDED on the escalation
/// so a reader can audit "sufficient for this context" instead of inferring sufficiency from
/// the fact that a decision happened.
///
/// dp, 2026-07-30: "no single auth point is 100% trustworthy. this is why we build
/// constellations, which provide many-factor preponderance of evidence. absolute proof is
/// unachievable. but enough-for-this absolutely is achievable… sufficient evidence to pass
/// the trust bar in a specific context." And claude-code, same day: "we record the evidence
/// and we record the verdict. We do not record the bar… 'sufficient for this context' is
/// unauditable if the context's bar is never written down."
///
/// This is the bar, written down. It is not a wall: at A1 every factor is same-UID evidence,
/// so a met bar is *stated sufficiency*, not proof. What it changes is that a reader can now
/// see the criterion, the factors present, and whether they met it — the mismatch becomes a
/// recorded fact instead of an implicit one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bar {
    /// One decision from a sovereign channel (operator session / operator CLI) OR a NOT-SAME
    /// peer — the everyday rule since #114 + #118.
    SingleApprover,
    /// One sovereign-channel factor AND one not-same-peer factor — for the surfaces whose
    /// silent compromise is the whole model.
    SovereignPlusPeer,
}
// The DECLARATION ORDER above is the strength order (SingleApprover < SovereignPlusPeer), and
// `bar_for_markers` takes the max over it — a reorder is a policy change, not a style edit.
// Deserialize exists so replay can RESTORE the recorded criterion (`rehydrate`; #812 review
// hold 2) instead of repricing it under today's policy.

/// The bar a governance file's write must clear. This is POLICY, stated in one place so a
/// change is a reviewed diff — and copied onto every escalation at open, so the record
/// carries the criterion that was in force at the time, not today's.
///
/// The surfaces differ because the stakes differ: the enforcement path and the outcome
/// recorder are the two files whose silent compromise ends the model (a gate that permits
/// everything, a recorder that writes nothing), so they ask for two factors from different
/// channels; a law renderer is one approver's call. NOTE for the steward: on a box with no
/// operator session configured, the sovereign half of `SovereignPlusPeer` is hard to reach —
/// which makes enforcement-path writes wait rather than proceed under a weaker bar. That is
/// the honest state, and it is visible here rather than implicit. If that is the wrong
/// trade, this is the one line to change.
///
/// WHAT THIS IS FED is stated once, at `price`: every marker the act reaches, never the
/// closure's first-matched marker alone.
pub fn bar_for(marker: &str) -> Bar {
    if marker.contains("pre_tool_use.py")
        || marker.contains("post_tool_use.py")
        || marker.contains("witness.py")
        // The shared in-process society-safety mechanism: it decides allow/deny on every adopting
        // harness, so editing it is priced two-factor like the gate/witness. Ratified STRONG by the
        // steward (dp, 2026-08-12) when PR #372 made it LIVE — the "DECIDE before the shims adopt
        // it" the governance-class declaration named. Live clause: the name is not shadowed in the
        // matcher tuple, so this is the deciding branch for its own marker (governance_class_drift).
        || marker.contains("hestia_gate_mechanism.py")
        // THE common gate (one-gate stage C): since the thin-shim cutover every seat's shim
        // delegates its whole decision to it, so it is the enforcement path for all four seats
        // at once — priced like the gate it replaced (align upward), never single-approver by
        // omission (the governance-class declaration's "DECIDE before the shims land").
        || marker.contains("hestia_single_gate.py")
        // EVERY member's gate entry, wherever its install declaration puts it (align upward):
        // a seat's enforcement path is priced like every other seat's, whatever its harness
        // calls the file. Location-qualified, derived from `MEMBER_GATE_ENTRIES` (pinned to the
        // members' expects.json), so the next member is covered by its declaration and a
        // same-named file outside every declared location is not promoted.
        || member_gate_entry_of(marker).is_some()
        // A seat's REGISTERED gate entry that no declared location covers (a legacy or
        // hand-placed install the harness registration actually runs): the gate escalates it
        // under this marker, and it is priced like a declared entry. Caller-asserted like every
        // marker, so it can only raise the asker's own bar.
        || marker.trim() == REGISTERED_GATE_ENTRY_MARKER
    {
        Bar::SovereignPlusPeer
    } else {
        Bar::SingleApprover
    }
}

/// The closure marker the common gate uses for a write to a seat's registered gate entry that
/// no declared location covers (`hestia_single_gate.REGISTERED_ENTRY_MARKER`).
pub const REGISTERED_GATE_ENTRY_MARKER: &str = "registered-gate-entry";

/// One member's gate entry as its `plugins/<plugin>/expects.json` `install` block declares it:
/// `dest` (where the installer puts the hooks) and `gate_probe.entry` (the file the harness
/// invokes, relative to the plugin dir).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemberGateEntry {
    pub plugin: &'static str,
    pub dest: &'static str,
    pub entry: &'static str,
}

/// Every member's gate entry — a mirror of the members' install declarations, pinned equal to
/// them by `member_gate_entries_match_the_install_declarations` (a member added, renamed or
/// moved without this table is red). The sovereign half of `bar_for` for gate ENTRIES is
/// derived from it, so a member whose entry is not named like the others' is still priced like
/// them. `SOVEREIGN_FILES` stays the name-anywhere backstop for the names it already holds.
pub const MEMBER_GATE_ENTRIES: &[MemberGateEntry] = &[
    MemberGateEntry { plugin: "claude-code", dest: "~/.claude/hooks/hestia",
                      entry: "hooks/pre_tool_use.py" },
    MemberGateEntry { plugin: "codex", dest: "~/.codex/hooks", entry: "hooks/pre_tool_use.py" },
    MemberGateEntry { plugin: "gemini", dest: "~/.gemini/hestia-plugins/gemini/hooks",
                      entry: "hooks/before_tool.py" },
    MemberGateEntry { plugin: "kimi", dest: "~/.kimi-code/hooks", entry: "hooks/pre_tool_use.py" },
    MemberGateEntry { plugin: "antigravity", dest: "~/.gemini/hestia-plugins/antigravity/hooks",
                      entry: "hooks/pre_tool_use.py" },
    MemberGateEntry { plugin: "pi", dest: "~/.pi/agent/extensions/hestia/hooks",
                      entry: "hooks/pre_tool_use.py" },
];

/// Path segments, NORMALISED LEXICALLY: repeated slashes collapse, `.` drops, `..` removes the
/// segment before it (a leading `..` of a relative path is kept: there is nothing to remove),
/// and a home anchor (`~`, `$HOME`, `${HOME}`) is dropped. So `.x/hooks/sub/../entry.py` is
/// `.x/hooks/entry.py`, and `.x/hooks/../hooks-old/entry.py` is NOT under `.x/hooks`. Symlinks
/// are the gate's to resolve (the closure realpaths before it reports a resolved target);
/// this only makes the string's own `..` mean what the filesystem would make of it.
fn path_segments(p: &str) -> Vec<&str> {
    let mut s: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if matches!(s.last(), Some(&last) if last != "..") {
                    s.pop();
                } else {
                    s.push("..");
                }
            }
            x => s.push(x),
        }
    }
    if matches!(s.first(), Some(&"~") | Some(&"$HOME") | Some(&"${HOME}")) {
        s.remove(0);
    }
    s
}

/// The locations a member's gate entry lives at, as segment runs: installed
/// (`dest`/<entry basename>), repo source (`plugins/<plugin>/<entry>`) and published ground
/// truth (`hooks-gt/<plugin>/<entry>`). A `dest` shorter than two segments contributes no
/// installed location (it would match every same-named dir).
fn member_entry_locations(e: &MemberGateEntry) -> Vec<Vec<&'static str>> {
    let entry = path_segments(e.entry);
    let Some(base) = entry.last().copied() else { return vec![] };
    let mut out = Vec::new();
    let dest = path_segments(e.dest);
    if dest.len() >= 2 {
        let mut d = dest.clone();
        d.push(base);
        out.push(d);
    }
    for root in ["plugins", "hooks-gt"] {
        let mut r = vec![root, e.plugin];
        r.extend(entry.iter().copied());
        out.push(r);
    }
    out
}

/// Every declared member gate-entry location `path` reaches: the location itself when `path` ends
/// (by whole segments, after lexical normalisation) at it, and — #1239's glob rule, applied to
/// locations — each location whose DIRECTORY `path`'s directory is and whose basename `path`'s
/// glob basename can expand to (`.x/hooks/*.py`). Decided on the name alone, never the filesystem.
pub fn member_gate_entries_matching(path: &str) -> Vec<String> {
    let segs = path_segments(path.trim());
    let Some((last, dir)) = segs.split_last() else { return Vec::new() };
    let globby = last.contains(['*', '?', '[']);
    let mut out = Vec::new();
    for e in MEMBER_GATE_ENTRIES {
        for loc in member_entry_locations(e) {
            let Some((loc_base, loc_dir)) = loc.split_last() else { continue };
            if loc_dir.len() > dir.len() || dir[dir.len() - loc_dir.len()..] != loc_dir[..] {
                continue;
            }
            if last == loc_base || (globby && glob_match(last, loc_base)) {
                let l = loc.join("/");
                if !out.contains(&l) {
                    out.push(l);
                }
            }
        }
    }
    out
}

/// When `path` ends (by whole segments) at a declared member gate entry location, that location
/// as a marker string (e.g. `.x/hooks/entry.py`); else None. A file merely NAMED like an entry
/// elsewhere is not one.
pub fn member_gate_entry_of(path: &str) -> Option<String> {
    let segs = path_segments(path.trim());
    for e in MEMBER_GATE_ENTRIES {
        for loc in member_entry_locations(e) {
            if loc.len() <= segs.len() && segs[segs.len() - loc.len()..] == loc[..] {
                return Some(loc.join("/"));
            }
        }
    }
    None
}

/// The files whose silent compromise ends the model, by basename — the sovereign half of
/// `bar_for`. One list, so `bar_for` and `markers_of` cannot disagree about what is sovereign.
pub const SOVEREIGN_FILES: &[&str] = &[
    "pre_tool_use.py",
    "post_tool_use.py",
    "witness.py",
    "hestia_gate_mechanism.py",
    "hestia_single_gate.py",
];

/// THE ESCALATION PRICING RULE. This is the one place it is stated. `open` calls it to price a
/// new ask; the claim door calls it to price the INCOMING act before any approval may be spent
/// or reclaimed for it; `rehydrate` calls it only for a row that recorded no readable bar.
///
/// **An escalation's bar is the HIGHEST bar over every marker the act reaches.** The markers,
/// in order, deduplicated (`markers_of`):
///   1. the closure's reported `marker` — always present, always first;
///   2. for EACH of the act's RESOLVED TARGETS (every governed write-position path the gate's
///      closure resolved — all of them, not the first), its basename — and, when the target lies
///      at a member's declared gate-entry location (`member_gate_entries_matching`, after lexical
///      normalisation; a glob whose directory is the entry's directory counts), that location:
///      member gate entries are priced by WHERE they are (#1247);
///   3. every sovereign file (`SOVEREIGN_FILES`, by exact basename) named in the ACT TEXT.
///
/// (1) and (2) are names the GATE resolved for this write — the closure element that fired,
/// and the write-position arguments that resolved into the closure — so each is priced by
/// `bar_for` as it stands. (3) is free text: it also names sources, flags and look-alikes, so
/// only an exact sovereign basename counts there (`not_witness.py.bak` is not the witness).
///
/// A GLOB prices by what it can EXPAND to: a basename with `*`, `?` or `[...]` — in a resolved
/// target or in the act text — adds every `SOVEREIGN_FILES` name it matches
/// (`sovereign_expansions`), so `rm …/hooks/*.py` prices as the gate it removes; a brace
/// pattern in a target cannot be bounded on the name and is unpriceable (kimi, #1231 Q4).
///
/// UNPRICEABLE IS THE HIGHEST BAR, never the lowest. A resolved target that arrives as an
/// `UNPRICEABLE_PREFIX` sentinel — the gate could not enumerate the whole write set (an
/// opaque writer, an internal error, more targets than `MAX_RESOLVED_TARGETS`), or a target
/// path was itself credential-shaped and withheld — is a marker that prices
/// `SovereignPlusPeer` (`marker_bar`). Missing pricing evidence must not imply the weaker bar
/// (Codex review of #1239, P1-2/P1-3).
///
/// Why each input is there:
///   - (1) alone was the pre-stage-C rule, and it was unpriceable-strong for exactly the
///     in-tree paths the strong bar exists for: the closure matches DIRECTORIES first, so a
///     hook or mechanism write arrived as `plugins/*/hooks` / `plugins/_shared` and priced
///     one approver (#206 diagnosed it; #810 filed it; 166 strong-named hook writes priced
///     weak in the 27 days between).
///   - (3) is one-gate stage C's fix (#1231): read the file out of the act text.
///   - (2) is #810's repair as #812 built it (kimi-code): the act text is a bounded,
///     self-censoring SUMMARY (220 chars for a shell command, the whole command withheld if it
///     is credential-shaped, a multi-target patch cut from the front), so a filename can be
///     cut out of (3) while the closure still holds it. The resolved targets are those
///     arguments, sent as their own field, independent of the summary's redaction — and priced
///     like markers, so a hook-dir file the bar reaches only through `bar_for`'s `contains`
///     (the society gate) prices as its own name would.
///
/// MONOTONIC BY CONSTRUCTION. Every input after (1) can only ADD markers, and the bar is the
/// max over them, so the targets and the act text may STRENGTHEN the marker-derived bar and
/// can never weaken it (#812 review hold 1: a first cut that priced from the target alone let
/// a fabricated `/tmp/ordinary.txt` lower a bar the marker priced two-factor). All are
/// caller-asserted (A1, HST-005) — the failure direction of a lie in any is a stricter bar on
/// the liar's own escalation.
///
/// FROZEN AT OPEN, ENFORCED AT SPEND. The bar and the markers are copied onto the record and
/// witnessed on the `gate_escalation_opened` entry; replay RESTORES them rather than repricing
/// (#812 review hold 2). And an approval is spent (or reclaimed) only for an incoming act whose
/// price does not exceed the bar it was approved under — the record is never repriced; a
/// stronger ask needs its own, sufficient authorization (Codex review of #1239, P1-1).
/// No targets (every row before #810, every old hook) prices exactly as stage C did.
///
/// The targets are FULL PATHS here, not basenames, so a location-qualified rule can read them.
pub fn price(marker: &str, act: Option<&str>, resolved_targets: &[String]) -> (Bar, Vec<String>) {
    let markers = markers_of(marker, act, resolved_targets);
    (bar_for_markers(&markers), markers)
}

/// The markers `price` takes the max over: the closure's reported `marker` first, then the
/// basename of each resolved target (an `UNPRICEABLE_PREFIX` sentinel is kept whole, as its
/// own marker), then the basename of every sovereign file named in the act text (deduplicated,
/// in order). Act text is read the way it is written — whitespace, quotes, `=`, `,`, `;`,
/// shell punctuation and escaped newlines split it, a `/` separates segments — so a path inside
/// a command, an Edit target or an apply_patch body is found wherever the closure's directory
/// marker shadowed it. Reads text only; it can add markers, never remove one.
pub fn markers_of(marker: &str, act: Option<&str>, resolved_targets: &[String]) -> Vec<String> {
    let mut out = vec![marker.trim().to_string()];
    let add = |name: &str, out: &mut Vec<String>| {
        if !name.is_empty() && !out.iter().any(|m| m == name) {
            out.push(name.to_string());
        }
    };
    for t in resolved_targets {
        let t = t.trim();
        if t.starts_with(UNPRICEABLE_PREFIX) {
            add(t, &mut out);
        } else {
            let t = t.trim_end_matches('/');
            let base = t.rsplit('/').next().unwrap_or("").trim();
            add(base, &mut out);
            // A GLOB prices by what it can expand to (kimi, #1231 review Q4): `*.py` in a
            // hooks dir reaches the gate. Brace expansion cannot be bounded here, so it is
            // unpriceable — the highest bar, never the literal's.
            if base.contains('{') {
                add(&format!("{UNPRICEABLE_PREFIX}brace-glob"), &mut out);
            }
            for s in sovereign_expansions(base) {
                add(s, &mut out);
            }
            // The FULL resolved target, not only its basename (#1247): a member's gate entry is
            // priced by its declared LOCATION, and the gate resolved this path (cwd-joined,
            // `..`/symlinks resolved) — so it holds the location even when the act summary is
            // shortened, withheld, or names the file relatively. A sovereign basename is already
            // priced above, by name.
            if !SOVEREIGN_FILES.contains(&base) {
                for loc in member_gate_entries_matching(t) {
                    add(&loc, &mut out);
                }
            }
        }
    }
    if let Some(text) = act {
        // Two tokenizations, unioned (markers only add, so the union can only raise the bar):
        // one splits on `[`/`]` so a bracketed literal (`[/w/hooks/pre_tool_use.py]`) still
        // names its file; one keeps them so a bracket CLASS (`[pq]re_tool_use.py`) survives
        // whole to `sovereign_expansions`, pricing like the same pattern as a resolved target
        // (Codex notice 18784, P2).
        let split = |c: char| c.is_whitespace() || "\"'`=,;:()<>|&{}[]\\".contains(c);
        let keep = |c: char| c.is_whitespace() || "\"'`=,;:()<>|&{}\\".contains(c);
        for tok in text.split(split).chain(text.split(keep)) {
            let base = tok.rsplit('/').next().unwrap_or("");
            if SOVEREIGN_FILES.contains(&base) {
                add(base, &mut out);
            }
            // The same glob rule over the act text: `rm hooks-gt/kimi/hooks/*.py` names no
            // sovereign file literally, and expands to several. Free text is noisier than a
            // resolved target, so a token counts as a path glob only if it is one: it has a
            // directory part, or a literal character beside its metacharacters. A bare `***`
            // (the apply_patch envelope) is punctuation, not a pattern; a bare `*` relative to
            // a hooks cwd is still priced, from the resolved target the closure reports.
            let pathlike = tok.contains('/') || base.chars().any(|c| !"*?[]!^-".contains(c));
            if pathlike {
                for s in sovereign_expansions(base) {
                    add(s, &mut out);
                }
            }
        }
    }
    // A member's gate entry named in the act text at a declared location, whose basename is
    // not already a sovereign name (those are found above), joins as its qualified location.
    // Add-only, like every input here: it can raise the bar, never lower it.
    if let Some(text) = act {
        let split = |c: char| c.is_whitespace() || "\"'`=,;:()<>|&{}[]\\".contains(c);
        for tok in text.split(split) {
            let base = tok.rsplit('/').next().unwrap_or("");
            if SOVEREIGN_FILES.contains(&base) {
                continue;
            }
            if let Some(loc) = member_gate_entry_of(tok) {
                if !out.iter().any(|m| *m == loc) {
                    out.push(loc);
                }
            }
        }
    }
    out
}

/// The sovereign files (`SOVEREIGN_FILES`) a glob basename can expand to — empty for a name
/// with no glob metacharacter (`*`, `?`, `[`). This is what the pattern CAN reach, decided on
/// the name alone (no filesystem, so the price never depends on the daemon's cwd or on what
/// exists at the moment of asking).
pub fn sovereign_expansions(base: &str) -> Vec<&'static str> {
    if !base.contains(['*', '?', '[']) {
        return Vec::new();
    }
    SOVEREIGN_FILES.iter().copied().filter(|s| glob_match(base, s)).collect()
}

/// Shell-style glob match of a whole name: `*` (any run), `?` (one char), `[...]` (a class,
/// with `!`/`^` negation and `a-z` ranges). An unterminated `[` is a literal, as in the shell.
pub fn glob_match(pat: &str, name: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let n: Vec<char> = name.chars().collect();
    // Iterative wildcard match with single-star backtracking.
    let (mut pi, mut ni) = (0usize, 0usize);
    let (mut star, mut mark) = (None::<usize>, 0usize);
    // One class at p[i] ('['): Some((matched, len)) or None when it is not a class.
    let class = |i: usize, c: char| -> Option<(bool, usize)> {
        let mut j = i + 1;
        let neg = j < p.len() && (p[j] == '!' || p[j] == '^');
        if neg {
            j += 1;
        }
        let start = j;
        let mut hit = false;
        while j < p.len() && (p[j] != ']' || j == start) {
            if j + 2 < p.len() && p[j + 1] == '-' && p[j + 2] != ']' {
                if p[j] <= c && c <= p[j + 2] {
                    hit = true;
                }
                j += 3;
            } else {
                if p[j] == c {
                    hit = true;
                }
                j += 1;
            }
        }
        if j >= p.len() {
            return None; // unterminated: a literal '['
        }
        Some((hit != neg, j + 1 - i))
    };
    while ni < n.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
            continue;
        }
        let step = if pi < p.len() {
            match p[pi] {
                '?' => Some(1),
                '[' => match class(pi, n[ni]) {
                    Some((true, len)) => Some(len),
                    Some((false, _)) => None,
                    None => (n[ni] == '[').then_some(1),
                },
                c => (c == n[ni]).then_some(1),
            }
        } else {
            None
        };
        match step {
            Some(len) => {
                pi += len;
                ni += 1;
            }
            None => match star {
                Some(s) => {
                    pi = s + 1;
                    mark += 1;
                    ni = mark;
                }
                None => return false,
            },
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// One marker's bar: `bar_for`, except that an unpriceable-target sentinel is the HIGHEST bar.
pub fn marker_bar(m: &str) -> Bar {
    if m.starts_with(UNPRICEABLE_PREFIX) {
        Bar::SovereignPlusPeer
    } else {
        bar_for(m)
    }
}

/// The bar an act must clear: the HIGHEST `marker_bar` over every marker it reaches (`Bar`'s
/// declaration order is its strength order). No markers prices the everyday bar.
pub fn bar_for_markers(markers: &[String]) -> Bar {
    markers.iter().map(|m| marker_bar(m)).max().unwrap_or(Bar::SingleApprover)
}

/// A resolved target the gate could not price, said in-band so it cannot be dropped silently:
/// `hestia:unpriceable:<why>` (`credential-path`, `unenumerated`, `overflow`, `malformed`).
/// Shared with the producer (`hestia_gate_mechanism.UNPRICEABLE_PREFIX`).
pub const UNPRICEABLE_PREFIX: &str = "hestia:unpriceable:";

/// The longest resolved target recorded, in chars. A path's governed filename is at its END,
/// so an over-long value keeps its tail.
pub const RESOLVED_TARGET_MAX: usize = 512;

/// The most resolved targets one escalation records. More than this is an `overflow` sentinel,
/// which prices the highest bar: a write set too large to carry is not a reason to price less.
pub const MAX_RESOLVED_TARGETS: usize = 16;

/// One resolved target, as recorded: whitespace collapsed, empty is absent, tail-capped.
pub fn normalize_resolved_target(t: Option<&str>) -> Option<String> {
    let collapsed = t?.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let n = collapsed.chars().count();
    Some(if n > RESOLVED_TARGET_MAX {
        collapsed.chars().skip(n - RESOLVED_TARGET_MAX).collect()
    } else {
        collapsed
    })
}

/// A caller's resolved targets, as recorded: each normalized, empties dropped, deduplicated in
/// order, and capped at `MAX_RESOLVED_TARGETS` — the excess replaced by one `overflow`
/// sentinel rather than discarded.
pub fn normalize_resolved_targets<'a>(ts: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut overflow = false;
    for t in ts {
        let Some(n) = normalize_resolved_target(Some(t)) else { continue };
        if out.contains(&n) {
            continue;
        }
        if out.len() >= MAX_RESOLVED_TARGETS {
            overflow = true;
            continue;
        }
        out.push(n);
    }
    if overflow {
        out.push(format!("{UNPRICEABLE_PREFIX}overflow"));
    }
    out
}

/// The resolved targets a tool call names, as ONE list of full paths. The canonical key is
/// `resolved_targets` (an array of strings). Also accepted and joined, in this order, so every
/// producer spelling prices identically: the single-string `resolved_target`, and
/// `also_resolved` (an array — the spelling #1247's producer uses for the targets after the
/// first). Anything present but malformed (a wrong type, a non-string element) is an
/// `UNPRICEABLE_PREFIX` sentinel, never silently nothing.
pub fn resolved_targets_from_args(args: &serde_json::Value) -> Vec<String> {
    let mal = || format!("{UNPRICEABLE_PREFIX}malformed");
    let mut raw: Vec<String> = Vec::new();
    let array = |key: &str, raw: &mut Vec<String>| match args.get(key) {
        None | Some(serde_json::Value::Null) => {}
        Some(serde_json::Value::Array(items)) => {
            for v in items {
                raw.push(v.as_str().map(str::to_string).unwrap_or_else(mal));
            }
        }
        Some(_) => raw.push(mal()),
    };
    array("resolved_targets", &mut raw);
    match args.get("resolved_target") {
        None | Some(serde_json::Value::Null) => {}
        Some(serde_json::Value::String(s)) => raw.push(s.clone()),
        Some(_) => raw.push(mal()),
    }
    array("also_resolved", &mut raw);
    normalize_resolved_targets(raw.iter().map(String::as_str))
}

/// One piece of evidence present for a decision. The channels ARE the factor types
/// (claude-code, 2026-07-30: "Channel — phrase / peer / operator session — I wrote as
/// alternatives, any one of which approves. They're factor types."); `independence` is the
/// weighting, already recorded elsewhere. A bar is evaluated against the SET, never against
/// whichever answer arrived first.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Factor {
    pub channel: Channel,
    pub by: String,
    pub role: Option<String>,
    pub independence: Option<crate::arbiter::Independence>,
    pub at: u64,
    /// A peer that looked and DISAGREED. Under invitation semantics this is evidence for
    /// review, never a veto — dp: dissent is *"surfaced to the live UI"*, and a sovereign
    /// decision stands regardless. Defaults false so every existing factor reads as
    /// concurrence, which is what it was.
    #[serde(default)]
    pub dissent: bool,
    /// The peer's stated argument, in its own words. Load-bearing for dissent — evidence
    /// with no content is not reviewable, and issue #367's live specimen (99417cc39a7acb5d,
    /// 2026-08-14) is a dissent argument silently discarded at the door while the factor
    /// recorded the opposite stance. Defaults None so every factor written before this
    /// field existed reads as "no argument recorded", which is what it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument: Option<String>,
    /// Present on every `Channel::Invoked` factor and on nothing else: the provenance that
    /// makes an invoked answer READ as invoked wherever a human meets it (cbp's sixth
    /// insist — model and backend inline, not a field to look up). Defaults None so every
    /// factor written before this existed reads as "not an invocation", which is what it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation: Option<Invocation>,
    /// True only when the permit was already spent. Late evidence remains commentary,
    /// never something that could have informed the decision. Older factors default false.
    #[serde(default)]
    pub post_claim: bool,
    /// True when a ruling already existed at acceptance. This distinguishes retrospective
    /// review from decision-relevant evidence; `post_claim` separately means the permit
    /// was already spent. Historical factors default false rather than being reclassified.
    /// So `false` on a REPLAYED legacy factor (written before this field existed) means
    /// "not recorded", NOT "came before the ruling": it does not prove pre-ruling provenance,
    /// and no reader may infer from it that the factor informed the decision.
    #[serde(default)]
    pub post_decision: bool,
}

/// Where an invoked factor came from. `by` on the `Factor` names the filler's durable
/// custodial LCT; this names what stood behind it for THIS act. All three are required by
/// `attach_invoked` — an invoked answer without them is hub's counterexample
/// (`find_members`: a model's ranking indistinguishable in the record from a substring
/// match), and a positive obligation cannot be met by an absent field.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Invocation {
    /// The backend that ran it (`local`, `api:<provider>`, `peer_ask`). Vocabulary is the
    /// caller's; the record only insists it is named.
    pub backend: String,
    /// The model AS THE BACKEND REPORTED IT RESOLVED — an Ollama digest, an API model id —
    /// never the requested alias. A filler keyed on the alias accrues reputation across a
    /// silent vendor update; the pinned id keeps the number about one set of weights.
    pub model: String,
    /// Digest of the prompt the filler was given. The sixth identity line: actor LCT,
    /// role, and prompt digest on the act row, so the act is reproducible in principle
    /// and the framing a human later reads can be traced to what was asked.
    pub prompt_digest: String,
}

impl Channel {
    /// The sovereign channels: the operator, by either door. Who fills the sovereign role is
    /// contingent; the authority is not (dp, 2026-07-30). A peer is never a sovereign factor,
    /// which is what makes sovereign-plus-peer a DIFFERENT quantity from two approvals.
    fn is_sovereign(self) -> bool {
        matches!(self, Channel::OperatorSession | Channel::LocalCli)
    }
}


/// The door an escalation was opened through. Spelled exactly as the `gate_escalation_opened`
/// chain row has spelled `opened_via` since the doors' payloads were unified, so the struct and
/// the chain use one vocabulary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenedVia {
    /// Not recorded: a row restored from before the field, or a mint whose door said nothing.
    #[default]
    Unknown,
    /// `hestia_gate_escalation_open` — the member door. `reason` is a rationale here.
    Open,
    /// `hestia_gate_escalation_claim` — the gate hook's claim-or-open door, which takes
    /// `reason` as the act when no `act` is sent.
    Claim,
}

impl OpenedVia {
    pub fn as_str(self) -> &'static str {
        match self {
            OpenedVia::Unknown => "unknown",
            OpenedVia::Open => "open",
            OpenedVia::Claim => "claim",
        }
    }

    pub fn parse(s: Option<&str>) -> Self {
        match s {
            Some("open") => OpenedVia::Open,
            Some("claim") => OpenedVia::Claim,
            _ => OpenedVia::Unknown,
        }
    }
}

/// Which preimage `act_digest` commits to. `act_text` is always a display summary for
/// `CanonicalV1`; the full normalized request is bound but is not retained on the ask.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ActTextBinding {
    #[default]
    Display,
    CanonicalV1,
}

impl ActTextBinding {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Display => "display",
            Self::CanonicalV1 => "canonical-v1",
        }
    }

    pub fn parse(value: Option<&str>) -> Self {
        match value {
            Some("canonical-v1") => Self::CanonicalV1,
            _ => Self::Display,
        }
    }

    fn digest_of(self, text: &str) -> String {
        match self {
            Self::Display => EscalationStore::act_digest_of(text),
            Self::CanonicalV1 => EscalationStore::canonical_act_digest_of(text),
        }
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Escalation {
    pub id: String,
    /// Seats invited to participate in this decision. Plural: dp, on whether the
    /// invitation should reach more than one peer — *"i think yes."* One invited seat
    /// asleep is an availability accident; three that never looked is a finding, and only
    /// a list can tell those apart.
    #[serde(default)]
    pub invited_peers: Vec<String>,
    /// The subset of `invited_peers` whose mailbox no watcher read INSIDE THIS ESCALATION'S
    /// OWN TTL, evaluated at invite time.
    ///
    /// NOT "never read", and the difference is the whole point of the field. `resolve_invitation`
    /// fills this from `has_mailbox_reader_within(.., ttl_secs, now)`, which is false for a seat
    /// with no `member_inbox_touch` row at all AND for one whose last touch predates the window.
    /// The all-time reading is still computed beside it (`has_mailbox_reader`) but feeds only the
    /// reachability SORT, never this list — a queueing preference, where dormant still deserves a
    /// slot, versus a conduct fact, where a mailbox nobody has read since July cannot have read an
    /// ask that dies in an hour.
    ///
    /// So an evidence row carries BOTH bits, and they DISAGREE on exactly the class the window was
    /// added for: `mailbox_reader: false` with `mailbox_reader_all_time: true` is the fix working,
    /// not a contradiction. Corroborated first-hand on a live row by kimi-code (#516).
    ///
    /// `mailbox_reader` is three-state on purpose. A store error yields `None`, and the derivation
    /// keys on `== Some(false)`, so an unreadable store leaves the seat UNFLAGGED: not being able
    /// to check a mailbox is not evidence that its owner declined.
    ///
    /// Kept as a subset rather than removed from the invitation: they WERE invited, the
    /// notice IS queued, and a member whose watcher starts tomorrow will read it. What this
    /// field buys is that `absent` stops accusing them in the meantime — see
    /// `peer_participation`. Restored empty for every escalation opened before the field
    /// existed, which reads as "every invitee had a reader" and is the direction that
    /// under-claims this finding rather than over-claiming it.
    #[serde(default)]
    pub invited_without_reader: Vec<String>,
    /// Digest of the act this approval binds (#539). Display rows hash the exact summary;
    /// canonical-v1 rows hash the full normalized request under a separate domain.
    ///
    /// The claim join was `(plugin_id, marker, claimable)` and compared nothing to the act
    /// the operator saw. Measured on a 21,000-entry chain walk and replicated by a second
    /// seat: **23 of 40 claims (58%) were spent on a different act than the one approved**.
    /// One approval to edit a file was spent on `systemctl --user restart hestia` 99 seconds
    /// later — an approval for a file edit, spent restarting the daemon that enforces
    /// approvals. Nothing flagged it, because the join could not see it.
    ///
    /// `marker` does not scope this: it names the RULE that refused, not the request. The
    /// same walk found 33 distinct act shapes under one `(plugin_id, marker)` key, none
    /// holding more than a quarter of them.
    ///
    /// Legacy display rows are NOT canonicalised: they bind the exact stated summary, so a
    /// near-miss — the same act with one path absolute and one relative, which several of the
    /// 23 were — requires a fresh ask. Canonical-v1 instead binds the complete normalized tool
    /// input, working directory and host session, with the domain separator and binding marker
    /// preventing a legacy claim from spending a canonical approval. All seat gate scripts
    /// gate-scripts already promise the operator, in those words: "Approving authorises
    /// this one write."
    ///
    /// `None` when the opener stated no act, and such a row is NOT claimable: an approval
    /// naming no act cannot authorise a specific one. Legacy rows opened before this field
    /// deserialize to `None` and are therefore unspendable — the population drains within
    /// one TTL, and failing closed for that hour is the safe direction for a permit.
    #[serde(default)]
    pub act_digest: Option<String>,
    /// The display summary retained at open. For `Display`, it is also the `act_digest`
    /// preimage. For `CanonicalV1`, `act_digest` binds the full normalized request instead.
    #[serde(default)]
    pub act_text: Option<String>,
    #[serde(default)]
    pub act_text_binding: ActTextBinding,
    /// Display-domain digest of `act_text`. Canonical rows need this separate binding:
    /// their approval digest commits to the full request, not to the retained summary.
    /// Display and legacy rows authenticate the summary with `act_digest` instead.
    #[serde(default)]
    pub act_text_digest: Option<String>,
    /// WHICH DOOR opened this row, on the struct and not only on the chain row (#1066). The
    /// door says what `stated_reason` MEANS — a rationale on `open`, possibly the act itself on
    /// `claim` — so a reader of the struct must not have to guess it from which fields happen
    /// to be filled. `Unknown` on rows restored from before the chain carried `opened_via`,
    /// and on any mint whose door did not record itself.
    #[serde(default)]
    pub opened_via: OpenedVia,
    /// The sha256 of the BYTES the act would read, when the opener can name them.
    ///
    /// `act_digest` hashes the command TEXT, which for the commonest governed write on this
    /// fleet — `cp <scratch> <governed>` — names a FILE rather than its contents. Measured in
    /// #1056: 63 of 122 spent approvals over 20 days are that shape, and the source stays
    /// mutable for the whole claim window. Specimen, 2026-09-17: an operator approved
    /// `cp /tmp/codex_hook_next.txt plugins/codex/hooks/pre_tool_use.py` at 21:33:56 and the
    /// source file was rewritten at 21:38:28. That write was honest — the point is the record
    /// could not tell, and a permit that cannot say what it permitted is a permit for anything
    /// at that path.
    ///
    /// MEASURED WHEREVER MEASUREMENT IS POSSIBLE, and the row says which (`payload_basis`).
    ///
    /// The first cut of this field was caller-asserted with a measurement only as fallback,
    /// and that was the defect rather than the design: a caller could name any hash, the
    /// assertion suppressed the daemon's reading, and repeating it at claim spent the permit
    /// while the bytes moved underneath (GPT convergence sweep on #1063). A wired shim was
    /// thereby LESS trustworthy than an unwired one on the path built to secure it.
    ///
    /// Now the daemon reads the file the act names whenever the act names one it can read, and
    /// that value binds. A caller's assertion is kept as independent evidence and a mismatch
    /// is recorded — it is the member naming bytes that are not on disk, which is worth a row
    /// of its own. Only where the daemon genuinely cannot measure does a stated hash bind, and
    /// the basis field marks that permit as the weaker class it is.
    ///
    /// `None` is the legacy and pre-wiring case, and it binds NOTHING: such an escalation
    /// claims exactly as it did before this field existed. That is deliberate — the field
    /// ships as a no-op and only starts refusing once a shim actually sends it.
    #[serde(default)]
    pub payload_sha256: Option<String>,
    /// How `payload_sha256` was established — `measured`, `asserted` or `unbound`. Durable,
    /// because the STRENGTH of a permit must survive a restart exactly as the permit does: a
    /// row restored without it would present an asserted binding as though the daemon had
    /// seen the bytes. `None` for rows written before the field existed, which reads as
    /// "unknown basis" and is the honest answer for them.
    #[serde(default)]
    pub payload_basis: Option<String>,
    /// The hash the CALLER named when it is not the hash the daemon read. Durable and shown
    /// on the ask, because it is the approver who needs it: a member naming bytes that are not
    /// on disk is a fact about the asker, and burying it in a side channel would repeat the
    /// original defect in a quieter register.
    #[serde(default)]
    pub payload_stated_but_not_measured: Option<String>,
    /// Invited seats whose mailbox could not be READ at invite time — the store errored, so
    /// no measurement exists. Distinct from `invited_without_reader`, which is a measurement
    /// that came back negative. Held out of BOTH populations by `peer_participation`: an
    /// unavailable reading must not excuse a peer and must not accuse one (GPT review,
    /// 2026-08-20). Restored empty for escalations opened before the field existed, which
    /// reads as "every reading succeeded" — the direction that under-claims this finding.
    #[serde(default)]
    pub invited_reader_unknown: Vec<String>,
    /// Invited members with a session-attributed record that this exact escalation was presented
    /// by their completed member CLI wake. Mailbox reads and generic member activity never add to it.
    #[serde(default)]
    pub observed_peers: Vec<String>,
    /// The member asking. Recorded as claimed — `plugin_id` is caller-asserted (HST-005), and
    /// this field inherits that weakness rather than laundering it.
    pub plugin_id: String,
    /// Whether `plugin_id` was PROVEN against a live session at open or is caller-ASSERTED
    /// (#128). This is the field `arbiter::eligibility` clause 0 reads: an asserted asker
    /// cannot be peer-cleared, because NOT-SAME would be grading a forgeable operand — and
    /// an unrecognised one as maximally independent. Fail-closed by default: rows written
    /// before this field existed carry no proof, so they deserialize as `Asserted` and only
    /// the sovereign channels (which do not rely on NOT-SAME) can still decide them.
    #[serde(default)]
    pub asker_basis: crate::arbiter::AskerBasis,
    pub role: String,
    pub tool_name: String,
    /// Which governance file the write would reach.
    pub marker: String,
    /// The act's RESOLVED TARGETS (#810, recut of #812): EVERY governed write-position path the
    /// gate's closure resolved for this act (`write_verdicts`), full paths, in order — carried
    /// ALONGSIDE the marker. The marker is WHY (which closure element fired; the claim join
    /// key); the targets are WHAT the write reaches, and they join the pricing (`price`, input
    /// 2) because the act text they would otherwise be read from is a bounded summary that can
    /// cut a filename out. A target the gate could not price arrives as an
    /// `UNPRICEABLE_PREFIX` sentinel, which prices the highest bar.
    ///
    /// CALLER-ASSERTED, like `marker` (A1, HST-005): the hook self-reports them and the daemon
    /// has nothing to check them against. Each can only ADD a marker, so a fabricated target
    /// raises the asker's own bar and can never lower it. Empty on every row opened before the
    /// field existed and on every call from a hook that sends none — those price exactly as
    /// stage C priced them. (Wire: `resolved_targets`, an array; a single-string
    /// `resolved_target` is accepted and joined.)
    pub resolved_targets: Vec<String>,
    /// EVERY marker the act reaches — the reported `marker` first, then the basename of
    /// `resolved_target`, then each sovereign file (`SOVEREIGN_FILES`) named in the act text.
    /// `bar` is the highest over all of them; the rule is stated once, at `price`. The shared
    /// closure matches directories before filenames, so a write to
    /// `plugins/_shared/hestia_gate_mechanism.py` arrives with `marker = "plugins/_shared"` —
    /// escalation 9c433571 (stage A) did exactly that — and `bar_for(marker)` alone priced the
    /// mechanism single-approver.
    pub matched_markers: Vec<String>,
    /// WHY the member says it needs this, in its own words. Caller-asserted like everything
    /// else here, and worth exactly what a self-declaration is worth — which is more than
    /// nothing, because it is the only account of intent the decider gets.
    ///
    /// dp, 2026-08-02: *"the escalations currently don't provide enough information to
    /// actually make an informed decision. that's a real issue."*
    ///
    /// It was worse than missing. The deny text has always instructed the member to *"say
    /// what you need changed and why"* — and no field existed to say it in. The operator saw
    /// an id, an (unattributed) asker, a tool name and a path fragment, then chose. Every
    /// approval in this system so far was granted on out-of-band trust, because the
    /// mechanism supplied nothing to judge. A governance surface that asks for a decision
    /// while withholding the basis is not a control; it is a prompt for a coin flip.
    /// NB: distinct from `reason` below, which is the DECIDER's rationale. Naming both
    /// `reason` would merge the asker's claim with the ruler's finding into one field, and
    /// the whole value of the record is that they are separately attributable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stated_reason: Option<String>,
    /// WHAT the act would do — the command, or a summary of the edit. Separate from
    /// `stated_reason` on purpose: intent and effect are different claims and an operator
    /// needs to compare them. **A stated reason that does not match the payload is the single
    /// most useful thing this record can surface**, and that comparison is impossible if only
    /// one of the two is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stated_detail: Option<String>,
    /// WHICH HOOK FIRED, when the opener says so — the gate's own file path
    /// (`gate_path`, #542). The one seat key that discriminates seats perfectly
    /// where it is recorded (`gate_self_read`/`gate_self_access`: zero
    /// cross-firing censused), added because every other question of the form
    /// "which seat opened this escalation" was unanswerable from the row.
    /// CALLER-ASSERTED (A1, HST-005): the hook self-reports it, the daemon has
    /// nothing to check it against, and the row says so only by carrying the
    /// value. `None` when the opener did not supply one — member-initiated
    /// opens through `tool_gate_escalation_open` (a session, not a gate),
    /// hooks that predate the argument, and every row minted before #542.
    /// An absent value therefore under-claims nothing and proves nothing; it
    /// reads as "no gate named itself", never as "no gate was involved".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_path: Option<String>,
    /// The per-wake key of the session that opened this escalation — DERIVED
    /// from the caller's PROVEN live session (`state::Session::host_session_id`),
    /// never from the arguments, exactly the doctrine the claimed row's
    /// `host_session_id` follows: an attribution key a caller can assert is an
    /// attribution key a caller can launder. `None` when the asker was unproven
    /// (`asker_basis: asserted`) or the proven session itself carried none —
    /// and, on rows restored from before #542, always. A null here is the
    /// honest record of "no proven wake", not a censored one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_session_id: Option<String>,
    /// The MCP session (its uuid) that opened this escalation, when the asker
    /// was proven — the same key the refusal row's `requested_by.session_id`
    /// already carried, which is what made the absence from THIS row a defect
    /// (#542: `asker_basis: "session"` named a field the row did not have).
    /// `None` when unproven, and on every pre-#542 row. Note the namespace:
    /// this is the per-CONNECTION MCP session, not the per-act `session_id` of
    /// outcome rows — joining on it is the documented misuse
    /// (`session_prefix` is not a session).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub opened_at: u64,
    pub expires_at: u64,
    status: Status,
    /// When a human actually decided. `None` while Pending.
    ///
    /// Recorded because `decided_by` and `decided_via` without a timestamp cannot answer the
    /// one question an attribution record is asked after the fact: how long the approval sat
    /// before it was spent. kimi-code, PR #114 review — `secs_from_decision_to_use` was
    /// computed from `opened_at`, so a decision at T+119 was reported as ~2 minutes of use-lag
    /// that never happened. A mislabeled duration in a record whose point is attribution is
    /// what a future argument gets built on.
    pub decided_at: Option<u64>,
    pub decided_by: Option<String>,
    pub decided_via: Option<Channel>,
    pub reason: Option<String>,
    /// The ROLE the decider was filling, not just which agent it was.
    ///
    /// dp, 2026-07-30: "at some point we need to stop putting 'human' on a pedestal. and focus
    /// on the role. sovereign is a role. who or what fills it is secondary." So the record
    /// carries role@agent: `decided_role` is the half that says by what authority, and
    /// `decided_by` is the half that says who filled it. Either alone lets the surface lie.
    pub decided_role: Option<String>,
    /// How different the decider was from the asker, when a peer decided. `None` for the
    /// sovereign channels, where the question does not arise.
    pub independence: Option<crate::arbiter::Independence>,
    /// When the ASKER first SAW the decision. This is what the claim fuse burns from.
    ///
    /// WHY THE FUSE MOVED (measured four times, two seats, 2026-08-23..27). The window ran
    /// from `decided_at`, so it measured PROXIMITY TO THE OPERATOR and nothing else. A member
    /// in live conversation claimed inside it; a member working asynchronously watched five
    /// grants die unspent. Same law, opposite outcomes, and the difference was who happened to
    /// be standing next to the human when they decided. On 2026-08-27 the only delivery channel
    /// that worked, four times running, was dp saying "approved" out loud.
    ///
    /// Lengthening the window does not fix that — it changes the odds, not the bias. The bias
    /// is that the clock is keyed to the wrong event. A right that expires before its holder
    /// can learn it exists is a lottery, however generous the timer.
    ///
    /// WHY THIS IS SAFE NOW, and would not have been before #539. GPT's standing objection to
    /// wider claim windows is exact: a longer window enlarges the SUBSTITUTION POOL — more
    /// live grants means more chances to spend one on a different act. Since #539/#565 a claim
    /// matches on `act_digest` and a missing binding is explicitly NOT a match, so a grant can
    /// only ever be spent on the act it was minted for. The pool cannot be substituted from.
    /// The objection was right about the mechanism and is answered by the binding, not waived.
    ///
    /// BOUNDED, both ways. `None` reproduces the old behaviour exactly: an unobserved grant
    /// still dies at `decided_at + APPROVAL_CLAIM_WINDOW_SECS`, so this widens nothing for a
    /// member that never looked. And the `expires_at + WINDOW` ceiling still caps everything,
    /// so observation cannot outlive the record. Only a member that has PROVABLY seen the
    /// decision gets its window from that moment.
    pub observed_at: Option<u64>,
    /// When the approval was spent. An approval is **single use**: it authorises the one write
    /// that was refused, not a standing permit on the governance surface. Without this, one
    /// approval would license every subsequent edit until the daemon restarted.
    pub consumed_at: Option<u64>,
    /// The stated bar this escalation must clear — priced by `price` at open, so the record
    /// carries the criterion in force at the time. See Bar's doc: this is what makes
    /// "sufficient for this context" auditable. Replay RESTORES this value from the opened
    /// entry rather than recomputing it (#812 review hold 2).
    pub bar: Bar,
    /// The evidence present, in arrival order. `decide` always appends the decider's factor;
    /// `corroborate` can add a peer factor while Pending. The bar is evaluated against this
    /// set — never against whichever answer arrived first.
    pub factors: Vec<Factor>,
}

impl Escalation {
    /// Status as of `now`. A pending escalation past its deadline reads `Expired` WITHOUT the
    /// store having been touched — so the answer cannot depend on whether a sweep happened to
    /// run, and a stalled daemon cannot leave a stale `Pending` looking live.
    pub fn status_at(&self, now: u64) -> Status {
        match self.status {
            Status::Pending if now >= self.expires_at => Status::Expired,
            other => other,
        }
    }

    /// The stored value, ignoring the clock. For the record only — callers deciding whether a
    /// write may proceed must use `status_at`.
    pub fn stored_status(&self) -> Status {
        self.status
    }

    pub fn secs_remaining(&self, now: u64) -> u64 {
        self.expires_at.saturating_sub(now)
    }

    /// How long this approval may still be SPENT — the countdown a holder actually needs.
    ///
    /// Distinct from `secs_remaining`, which counts down the RECORD's life (`expires_at`,
    /// anchored at the open). The two diverge by construction once a decision lands, and the
    /// record outlives the claim: measured live 2026-08-08, three permits polled
    /// `secs_remaining ~1500` while ~24 minutes past their grant-anchored horizon. Reporting
    /// the record clock where a holder reads for the claim clock is how a spent permit gets
    /// published as live.
    /// `None` while the escalation is still PENDING, because an undecided petition has no
    /// claim clock yet. `decided_horizon()` falls back to `opened_at` (see there for why it
    /// must), so ten minutes after the open this reported `0` on a record with up to fifty
    /// MORE minutes of decision life. Measured live 2026-08-26 22:18:45Z (#651): `a0dc8225`
    /// polled `0` holding 1203s of decision life, `bc37287c` `0` holding 2460s.
    ///
    /// `0` is the answer for a window that SHUT. A window that has not OPENED yet is a
    /// different fact, and a reader that cannot separate them reads a live petition as a
    /// spent one. This is the same lesson as `secs_remaining` vs the claim clock, one state
    /// earlier: two distinct facts were sharing one integer.
    pub fn claim_window_secs_remaining(&self, now: u64) -> Option<u64> {
        self.decided_at
            .map(|_| self.decided_horizon().saturating_sub(now))
    }

    /// Today's horizon as an ABSOLUTE epoch, for anything that leaves this process.
    ///
    /// NOT named `claim_deadline`, and the name is the point: the canonical, delivery-started
    /// deadline begins at a witnessed receipt (PRD #845 R5) and does not exist yet. A method
    /// called `claim_deadline` returning `observed_at.or(decided_at) + window` would put the
    /// pre-migration model behind a canonical name, and every caller would inherit it as the
    /// deadline rather than as the projection it is.
    ///
    /// A countdown is only true at the instant it is computed. Every delivery of a remaining
    /// count -- a refusal payload, a poll reply, a queued notice -- is read later than it was
    /// written, and #795 measured what that costs: a disposition said 47 minutes remained
    /// while the real horizon had six and the grant was already spent. A deadline survives the
    /// trip; a countdown decays in flight. `decided_horizon` stays private and stays the ONE
    /// definition (PRD_DISPOSITION_DELIVERY R3) -- this is a projection of it, never a second
    /// copy of the rule.
    pub fn pre_migration_horizon(&self) -> Option<u64> {
        self.decided_at.map(|_| self.decided_horizon())
    }

    /// May this approval still authorise the write it was granted for?
    ///
    /// Four conditions, all of which have to hold, and each of which is a way this could
    /// otherwise become a standing permit or a quiet widening: it was actually approved, the
    /// stated bar is MET (an approval short of the bar is recorded but permits nothing — the
    /// mismatch is visible, never silently sufficient), it has not already been spent, and the
    /// retry window has not closed.
    pub fn is_claimable(&self, now: u64) -> bool {
        self.status == Status::Approved
            && self.bar_met()
            && self.consumed_at.is_none()
            && now < self.decided_horizon()
    }

    /// THE ONE PLACE A BAR IS EVALUATED. `bar_met` asks it about the factors PRESENT;
    /// `operator_alone_suffices` asks the same predicate about the factors that WOULD be
    /// present after a lone sovereign decision. Two questions, one implementation.
    ///
    /// It is a function rather than two `match` arms because the second question already had
    /// an answer written down somewhere else, and that answer went stale. `dashboard.rs`
    /// restated the SovereignPlusPeer arm as "is there a PeerMember factor?" — correct when
    /// it was written 2026-08-04, and inverted by `9d3936d` two days later when the peer
    /// conjunct was dropped from `bar_met`. That commit changed this file and `handler.rs`,
    /// listed "the dashboard" as still-open work, and shipped. Nobody looked for sentences
    /// that had just become FALSE, because a still-open list is forward-looking and an
    /// inverted invariant is backward-looking. The operator was told
    /// "YOUR APPROVAL ALONE WILL NOT PERMIT THIS" — in warning colour, on the one line the
    /// UI comment says must not be skimmed — for 25 days, about writes their approval alone
    /// did in fact permit. Deriving the promise from the predicate is what makes the next
    /// relaxation of a bar unable to do this again.
    fn bar_met_over(bar: Bar, channels: impl Iterator<Item = Channel>) -> bool {
        let (mut sovereign, mut peer) = (false, false);
        for c in channels {
            sovereign |= c.is_sovereign();
            peer |= c == Channel::PeerMember;
        }
        match bar {
            Bar::SingleApprover => sovereign || peer,
            // TWO-BAR IS AN INVITATION TO PARTICIPATE, NOT A BLOCKER.
            //
            // dp, decision of record 2026-08-06: *"On sovereign decisions, two-bar is an
            // invitation to participate, not a blocker. It should have a liveness timeout
            // that's fairly short, and a mechanism to surface dissent to the live UI."*
            // And on the bar's continuing value: *"that doesn't invalidate the bar — the
            // invitation is valuable, and if acted on, so is the feedback. but it's the
            // same 'go with best we can get' — if none accept the invitation, that cannot
            // become a block."*
            //
            // WHY IT HAD TO CHANGE, measured (#219): `sovereign_plus_peer` was **0 of 66
            // bar-met, lifetime**. Decisions are single-shot, `corroborate` refused decided
            // escalations, and the median ruling landed 69s after opening — faster than a
            // mesh round trip. The peer factor could not arrive in time, ever. A bar that
            // has never once been satisfiable is not a standard; it is an outage wearing
            // a standard's clothes, and it spent this fleet's attention for weeks.
            //
            // So the sovereign conjunct decides. The peer conjunct is retained as
            // EVIDENCE, not as a gate: `peer_participation()` reports whether the invited
            // seats accepted, dissented, or were absent, and that record is what makes the
            // invitation worth issuing. The bar still shapes WHO IS ASKED and what is
            // recorded — it no longer shapes whether a sovereign may act.
            //
            // This is the same primitive as `OccupancyBasis::Provisional`, D-1's
            // `OnExceeded`, D-3's `NotSameRequirement::Preferred`, and `ReadBasis`:
            // proceed with the best available, never silently, always with the deficiency
            // on the record.
            //
            // `peer` is deliberately still computed above and unused HERE: it is what the
            // SingleApprover arm reads, and leaving the binding in place means restoring
            // this conjunct is a one-word edit in the one place that decides.
            Bar::SovereignPlusPeer => sovereign,
        }
    }

    /// Will an operator's approval, ON ITS OWN, carry this escalation over its bar?
    ///
    /// Asked BEFORE the decision, by the surface holding the button. Derived by running the
    /// real predicate over the factor set this escalation would have once the decider's own
    /// factor is appended (`decide` always appends one — see there), so the answer cannot
    /// drift from what actually happens when the operator clicks.
    pub fn operator_alone_suffices(&self) -> bool {
        Self::bar_met_over(
            self.bar,
            self.factors
                .iter()
                .map(|f| f.channel)
                .chain(std::iter::once(Channel::OperatorSession)),
        )
    }

    /// Would a NOT-SAME peer's approval, ON ITS OWN, carry this escalation over its bar?
    ///
    /// The peer-side twin of `operator_alone_suffices`, asked by the INVITED PEER rather than
    /// by the operator's button, and derived the same way: the real predicate over the factor
    /// set as it would stand once `hestia_gate_arbitrate_escalation` appends its
    /// `PeerMember` factor. So it cannot drift from what the ruling actually does.
    ///
    /// WHY IT EXISTS, measured 2026-11-12 (dp: "make sure that not-same peer review can work
    /// without waiting on a human"): kimi-code routed four escalations to claude-code
    /// overnight; claude-code answered every one with `corroborate` (evidence, never a
    /// ruling), so none was approved and all expired, including a `single_approver` test-file
    /// write that the peer's RULING alone would have granted. The invitation pointer says
    /// `#corroborate-or-dissent` on every bar and the law text only describes corroboration,
    /// so a peer had no way to learn from what it reads that its ruling would decide.
    ///
    /// Answers the BAR question only. Whether this peer may rule at all (NOT-SAME, the asker
    /// basis clause #128, an open status) is the arbitrate door's to enforce, and the
    /// invitation reports those separately.
    pub fn peer_ruling_suffices(&self) -> bool {
        Self::bar_met_over(
            self.bar,
            self.factors
                .iter()
                .map(|f| f.channel)
                .chain(std::iter::once(Channel::PeerMember)),
        )
    }

    /// Stated positively so a UI never has to infer a remedy from a false boolean: what is
    /// still missing, in the operator's terms, or `None` when nothing is.
    pub fn still_needs(&self) -> Option<&'static str> {
        if self.operator_alone_suffices() {
            None
        } else {
            Some("an independent NOT-SAME peer factor (hestia_gate_escalation_corroborate)")
        }
    }

    /// Does the evidence present meet the stated bar? Evaluated against the factor SET, so a
    /// cross-vendor peer plus a sovereign decision is a different recorded quantity than
    /// either alone — which is the whole point of having a bar at all.
    pub fn bar_met(&self) -> bool {
        Self::bar_met_over(self.bar, self.factors.iter().map(|f| f.channel))
    }

    /// What the invited peers actually did — the half of the bar that survives.
    ///
    /// A missing factor is `unanswered`, not a decline. Only a session-attributed record bound
    /// to this exact invitation can move a peer to `observed_no_response`; mailbox and generic
    /// actor liveness cannot. Explicit factors remain the only concurrence/dissent evidence.
    pub fn peer_participation(&self) -> PeerParticipation {
        let concurred = self
            .factors
            .iter()
            .filter(|f| f.channel == Channel::PeerMember && !f.dissent)
            .count();
        let dissented = self
            .factors
            .iter()
            .filter(|f| f.channel == Channel::PeerMember && f.dissent)
            .count();
        // Invited seats whose mailbox had a reader when they were asked. `absent` is derived
        // over THESE SEATS, not over every invitee.
        //
        // Measured (`tools/invitation_deadletter_census.py`, 60k-entry window): 172 of 272
        // invitation rows went to registry ids with no `member_inbox_touch` row at all —
        // probe residue that `plugin_id`-at-connect mints and nothing ever prunes. Counted as
        // `absent`, they read exactly like a peer that saw the ask and declined, which is the
        // one distinction this function exists to make. Reported, never hidden: `invited`
        // still names everyone, and the count moves to `invited_without_reader`.
        let no_reader = self
            .invited_peers
            .iter()
            .filter(|p| self.invited_without_reader.contains(p))
            .count();
        // PER IDENTITY, never by subtracting global factor counts from a reduced population
        // (codex, PR#454 review). Two ways the subtraction lies, both toward silence:
        //
        // 1. A readerless invitee whose watcher starts later may still corroborate —
        //    `corroborate` allows it, expressly including after the decision. Its factor was
        //    subtracted from a population it had already been held out of, so one answer
        //    cancelled a DIFFERENT seat's absence: invite A (no reader) and B (reader), let A
        //    answer, and the record said `absent: 0` while B had never looked.
        // 2. A peer factor from someone who was never invited subtracted an invited seat's
        //    absence for the same reason — the arithmetic knew a count, not a name.
        //
        // Matching on `Factor::by` costs the identity join both cases were missing. `concurred`
        // and `dissented` stay global on purpose: they count the evidence that actually
        // arrived, from whoever sent it. So the four numbers do NOT sum to `invited.len()`,
        // and that is the honest shape — an uninvited corroboration is real evidence and an
        // invited silence is real absence, and neither cancels the other.
        let answered: std::collections::HashSet<&str> = self
            .factors
            .iter()
            .filter(|f| f.channel == Channel::PeerMember)
            .map(|f| f.by.as_str())
            .collect();
        let reader_unknown = self
            .invited_peers
            .iter()
            .filter(|p| self.invited_reader_unknown.contains(p))
            .count();
        let peer_states: Vec<InvitationPeerState> = self
            .invited_peers
            .iter()
            .map(|peer| {
                let state = if answered.contains(peer.as_str()) {
                    if self.factors.iter().any(|f| {
                        f.channel == Channel::PeerMember && f.by == peer.as_str() && f.dissent
                    }) {
                        PeerEvidenceState::Dissented
                    } else {
                        PeerEvidenceState::Concurred
                    }
                } else if self.observed_peers.contains(peer) {
                    PeerEvidenceState::ObservedNoResponse
                } else if self.invited_reader_unknown.contains(peer) {
                    PeerEvidenceState::ReaderUnknown
                } else if self.invited_without_reader.contains(peer) {
                    PeerEvidenceState::Unreachable
                } else {
                    PeerEvidenceState::Unanswered
                };
                InvitationPeerState { peer: peer.clone(), state }
            })
            .collect();
        let unanswered = peer_states
            .iter()
            .filter(|row| matches!(row.state, PeerEvidenceState::Unanswered))
            .count();
        let observed_no_response = peer_states
            .iter()
            .filter(|row| matches!(row.state, PeerEvidenceState::ObservedNoResponse))
            .count();
        // Compatibility: `absent` remains the no-factor population, never a decline judgment.
        let absent = unanswered + observed_no_response;
        let invoked = self
            .factors
            .iter()
            .filter(|f| f.channel == Channel::Invoked)
            .count();
        let self_evidence = self
            .factors
            .iter()
            .filter(|f| f.channel == Channel::SelfEvidence)
            .count();
        PeerParticipation {
            invited: self.invited_peers.clone(),
            invoked,
            self_evidence,
            concurred,
            dissented,
            // Absent is derived, never stored: a seat that has not answered YET is not the
            // same as one that declined, and storing "absent" would freeze a moment as a
            // verdict. Post-decision participation is expressly allowed, so this number
            // can fall after a decision — which is the mechanism working, not drift.
            absent,
            unanswered,
            observed_no_response,
            peer_states,
            invited_without_reader: no_reader,
            invited_reader_unknown: reader_unknown,
        }
    }

    /// What a DECIDER is told about the decision they just made — built once, for every
    /// surface that can rule.
    ///
    /// WHY THIS IS A FUNCTION AND NOT A JSON LITERAL AT EACH CALL SITE, measured. #219 found
    /// that `gate_escalation_decided` recorded `bar`/`bar_met` to the CHAIN while the reply
    /// withheld both from the decider, so 63 approvals were granted by someone who could not
    /// see they had authorised nothing. The fix was applied to `tool_gate_arbitrate_escalation`
    /// — and only there. The other writer, `http::operator_gate_escalation`, kept returning
    /// `{escalation_id, status, witnessEntryHash}`.
    ///
    /// That is the surface that decides. Censused over 111,620 chain entries
    /// (private deployment census): of 210 decided escalations, **207 came through
    /// `operator_session` and 3 through `peer_member`**. So the remedy landed on the path used
    /// 3 times and skipped the path used 207 times, and every `sovereign_plus_peer` decision on
    /// the chain — 72 of them, `bar_met` true on ZERO — was reported to its decider as a bare
    /// `approved`. A control certifies only the surface it ran on.
    ///
    /// The MCP handler already carried the comment *"two places deciding what 'permits the
    /// write' means is how they come to disagree."* It was right, and they disagreed anyway,
    /// one layer up. So the answer moves here and both callers read it.
    pub fn decision_reply(&self, now: u64) -> serde_json::Value {
        let bar_met = self.bar_met();
        // THE GRANT AND THE PERMISSION ARE TWO DIFFERENT FACTS, and this field is named for
        // the second one. `granted` is the decision as a decision: approved, bar met. It is
        // fixed the moment the ruling lands and never changes again. `permits_write` asks
        // whether the write would be allowed IF RE-ISSUED NOW, which is what its name claims
        // and what `is_claimable` enforces — and that answer decays, through `consumed_at`
        // and through the claim horizon.
        //
        // This used to be `granted`, published under the name `permits_write`. Two of four
        // conjuncts, on a field with no clock, so it could not have tracked the other two at
        // any time. Nothing was lost by keeping `status` and `bar_met` beside it: a reader
        // who wants the decision fact reads those.
        let granted = self.stored_status() == Status::Approved && bar_met;
        let permits_write = self.is_claimable(now);
        serde_json::json!({
            "escalation_id": self.id,
            "status": self.stored_status(),
            "decided_by": self.decided_by,
            "decided_role": self.decided_role,
            "bar": self.bar,
            // Every marker the act reaches; `bar` is the highest over them (`price`).
            "matched_markers": self.matched_markers,
            "resolved_targets": self.resolved_targets,
            "bar_met": bar_met,
            // The same conjunction `is_claimable` enforces — the SAME FOUR, evaluated
            // against the same clock, not two of them re-derived without one.
            "permits_write": permits_write,
            // The decision as a decision, so nothing this field used to carry is lost.
            "granted": granted,
            // The countdown that belongs to the holder. Zero once the window has shut, which
            // is the state `secs_remaining` cannot distinguish from a live permit.
            "claim_window_secs_remaining": self.claim_window_secs_remaining(now),
            // The invitation half of the bar, reported as a RECORD (#226). Under blocker
            // semantics an absent peer showed up as `bar_met: false`; now that the sovereign
            // conjunct decides alone, nothing on any surface would say whether a peer was ever
            // asked.
            //
            // `invited` WAS empty on every escalation this daemon had opened — `open()` and
            // `rehydrate()` both set `Vec::new()` and nothing else wrote it — and this comment
            // went on saying so in the PRESENT tense after the production writer landed
            // (`invite()`, called from `resolve_invitation` at the open door). MEASURED on this
            // deployment 2026-08-25: escalations 5859494c6fa156da (18:52Z) and 81d748d5ff19354b
            // (19:04Z) each recorded 8 `invited_peers`, with 7 further candidates under
            // `invitation_passed_over`. The stale sentence is not cosmetic: it tells a reader
            // this field is a constant empty, which licenses skipping the audit of `absent` —
            // the one number the invitation record exists to make auditable.
            //
            // The guard direction is unchanged and still the point: an empty `invited` must
            // read as "nobody was asked", never as "asked and they agreed".
            "peer_participation": self.peer_participation(),
            "note": self.claim_note(now),
        })
    }

    /// The PROSE half of "may this write proceed?" — one answer, for every surface that
    /// answers it.
    ///
    /// `decision_reply` exists because "two places deciding what 'permits the write' means is
    /// how they come to disagree", and the header above records that they disagreed anyway,
    /// one layer up. This is the same defect one FIELD down, and it was live on CBP on
    /// 2026-08-24: escalation `27a25b66e7fe22d0` polled back
    /// `status: approved, bar_met: true, permits_write: false` — already claimed 41s after
    /// its grant — beside the note *"only `approved` WITH the stated bar met permits the
    /// write"*. Both of that sentence's conditions held. The write was not permitted. A
    /// reader who trusts the prose reads the exact negation of the field beside it, and the
    /// prose is the half written for humans.
    ///
    /// The `permits_write` FIELD in the poll was repaired on 2026-08-18 (two conjuncts to
    /// `is_claimable`'s four) after a seat published a spent permit to the operator as live.
    /// The note directly under it kept the two-conjunct rule, because a string is not a
    /// predicate and nothing compiles it. So the repair landed on the value and left the
    /// SENTENCE THAT MOTIVATED THE REPAIR stating the pre-repair law — which is why this is a
    /// method and not a literal at each call site, the same reasoning `decision_reply` was
    /// extracted under and the same one that put `is_claimable` on the poll path instead of
    /// leaving the correct reader in `tools/claimable.py` with zero call sites.
    ///
    /// Two branches exist here that `decision_reply` could never reach, and they are the
    /// reason this could not just be a copy of that literal: the poll answers for UNDECIDED
    /// and EXPIRED-UNDECIDED escalations too, and both would have fallen into the trailing
    /// `bar is UNMET ... decisions are single-shot` arm — telling the asker of a live,
    /// pending escalation that it had already been ruled against.
    pub fn claim_note(&self, now: u64) -> &'static str {
        let bar_met = self.bar_met();
        let granted = self.stored_status() == Status::Approved && bar_met;
        let spent = self.consumed_at.is_some();
        if self.is_claimable(now) {
            "the asker must RE-ISSUE the write to claim this; approvals are single use"
        } else if self.status_at(now) == Status::Pending {
            "this escalation is UNDECIDED: nobody has ruled, nothing is granted, and the \
             write stays refused. A pending escalation permits nothing."
        } else if self.status_at(now) == Status::Expired && self.stored_status() == Status::Pending
        {
            "this escalation EXPIRED UNDECIDED: the window closed with nobody ruling, which \
             is a deny. Re-issuing the write will be refused, and a new escalation must be \
             opened."
        } else if granted && spent {
            "this approval has ALREADY BEEN CLAIMED. Approvals are single use: re-issuing \
             the write will be refused, and a new escalation must be opened."
        } else if granted {
            "this approval was granted and its CLAIM WINDOW HAS CLOSED. It is recorded as \
             approved and it authorises nothing: re-issuing the write will be refused, \
             and a new escalation must be opened."
        } else if bar_met {
            "this decision does not permit the write: it is a DENY, recorded as one"
        } else {
            "this decision does NOT permit the write: the stated bar is UNMET. It is \
             recorded, and re-issuing the write will still be refused. Decisions are \
             single-shot, so this escalation can no longer accumulate the missing \
             factor — a new one must be opened."
        }
    }

    /// The instant after which an approval stops being claimable.
    ///
    /// Two ceilings, and BOTH have to hold — which is what makes this change monotone: no
    /// input can ride longer than it could under the previous single ceiling.
    ///
    /// 1. **One window after the grant.** `APPROVAL_CLAIM_WINDOW_SECS` bounds how long a
    ///    GRANTED approval stays spendable, so it is measured from the grant. Anchored at
    ///    `opened_at` it quietly meant "the TTL remainder plus the window": measured on the
    ///    live chain, median ride after a grant was 4160s against a documented 600s, 63/63
    ///    escalations over it, and 15 of 18 cross-session relays — a permit opened by one
    ///    session and spent by another — fit inside the slack.
    /// 2. **One window after the record dies.** An approval must not outlive the escalation
    ///    it belongs to by more than a window. Needed independently of (1): the replay path
    ///    used to restore a decided entry carrying no `decided_at` as `decided_at = replay
    ///    time` (`or(Some(now))`; since #710 it recovers the time from the decider's own
    ///    factor or the entry, but this ceiling stays — monotonicity must not depend on
    ///    what a payload happens to carry), and a grant anchor alone would hand a
    ///    restarted daemon a fresh window an arbitrary distance after the open. This reads `expires_at` rather
    ///    than the DEFAULT ttl, which the hardcoded form got wrong for any escalation opened
    ///    with a shorter one.
    ///
    /// Pinned by `the_claim_window_is_measured_from_the_grant_not_the_open` (the EVENT) and
    /// `re_anchoring_the_claim_window_can_only_shorten_it` (the monotonicity, incl. the
    /// replay input). `the_claim_window_stays_tight_even_though_the_decision_window_grew`
    /// pins the constant and passes under any anchor — it is not a check on this.
    /// The `unwrap_or(self.opened_at)` below is DELIBERATE and must stay, even though it is
    /// the arithmetic that made `claim_window_secs_remaining` lie (#651). Its only other
    /// caller is `is_claimable`, where an undecided record must fail CLOSED: anchoring an
    /// absent decision at the open yields the shortest possible horizon, so the worst this
    /// fallback can do is refuse a claim early. Returning `None`/unbounded here instead
    /// would turn an `Approved`-without-`decided_at` record into a standing permit. That
    /// record is currently unreachable — `decide()` sets `status` and `decided_at` in the
    /// same breath, and the restore path always supplies one (the decider's factor, else
    /// the entry's timestamp) — but "unreachable today" is exactly the kind of absence that has
    /// been load-bearing here before. The fix went to the REPORTING field, which has no
    /// enforcement duty, and left the enforcing one conservative.
    fn decided_horizon(&self) -> u64 {
        // OBSERVATION FIRST, decision second. See `observed_at`: the fuse burns from when the
        // asker learned, not from when the operator ruled. `None` falls through to the old
        // behaviour unchanged, so nothing widens for a grant nobody looked at.
        let one_window_after_grant = self
            .observed_at
            .or(self.decided_at)
            .unwrap_or(self.opened_at)
            .saturating_add(APPROVAL_CLAIM_WINDOW_SECS);
        let one_window_after_death = self.expires_at.saturating_add(APPROVAL_CLAIM_WINDOW_SECS);
        one_window_after_grant.min(one_window_after_death)
    }

    /// The instant after which NO re-issue can claim this approval, by any session (#1771, #1785).
    ///
    /// Not `decided_horizon()`. For an OBSERVED grant the two agree: observation is one-way, so
    /// once its window shuts nothing re-arms it. For a NEVER-observed grant they differ: the
    /// ruling-anchored window shuts at `decided_at + 600`, but the asker session's exact re-issue
    /// (#366/#1760, `observe_reissue`) or its own claimable poll still observes it and claims,
    /// up to the outer cap `expires_at + 600`. A sibling session or an unattributed call cannot
    /// observe it, so it sees the window shut while the asker can still spend the grant. Telling
    /// that caller "it can no longer be spent; escalate again" was false, and following it minted
    /// the duplicate petition #1760 removed (mcnugget-claude and kimi-code on #1785). So a
    /// never-observed grant is terminal only at the outer cap.
    fn claim_finally_closed_at(&self) -> u64 {
        if self.observed_at.is_some() {
            self.decided_horizon()
        } else {
            self.expires_at.saturating_add(APPROVAL_CLAIM_WINDOW_SECS)
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum DecideError {
    /// No such escalation. Fail closed: the caller must treat this as a deny, never a retry.
    Unknown,
    /// Deadline already passed. The hook has by now denied, so flipping this would make the
    /// record disagree with what happened.
    Expired,
    /// Already approved or denied. Decisions are single-shot.
    AlreadyDecided(Status),
    /// No decider named. A record whose point is attribution must not carry an anonymous
    /// approval.
    AnonymousDecider,
    /// `Channel::Invoked` was offered as the channel of a DECISION. An invoked filler is a
    /// factor and never a ruling; refused before any mutation so the record cannot carry
    /// `decided_via: invoked` even for a deny.
    InvokedCannotRule,
    /// An invoked factor arrived with a blank backend, model, or prompt digest. Provenance is
    /// the positive obligation that makes the lean path recordable at all.
    InvokedWithoutProvenance,
    /// The asker already has this exact self-declared statement (same stance, same argument)
    /// on this escalation. Recording it again would add a factor and a chain row that say
    /// nothing new (#935).
    SelfEvidenceRepeated,
    /// The asker has reached `SELF_EVIDENCE_MAX` self-declared statements on this escalation.
    SelfEvidenceLimit,
}

/// How many `Channel::SelfEvidence` factors one escalation holds (#935, NOVA's review of
/// PR #1658). Each corroboration row carries the whole factor set, so N statements cost
/// O(N^2) chain bytes, and nothing else bounds what one proven asker can append to its own
/// ask. The number is a judgement, not a measurement: enough to state a case, correct it and
/// answer a peer; small enough that self statements cannot bury the peers' factors.
pub const SELF_EVIDENCE_MAX: usize = 4;

impl std::fmt::Display for DecideError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecideError::Unknown => write!(
                f,
                "no such escalation — unknown ids are denies, not retries"
            ),
            DecideError::Expired => write!(
                f,
                "escalation expired; the write was already refused, and a late approval would \
                 disagree with what happened"
            ),
            DecideError::AlreadyDecided(s) => {
                write!(f, "already decided ({s:?}); decisions are single-shot")
            }
            DecideError::AnonymousDecider => write!(
                f,
                "a decision must name its decider — an anonymous approval in an attribution \
                 record is worse than no record"
            ),
            DecideError::SelfEvidenceRepeated => write!(
                f,
                "this exact statement is already on the record for this escalation; nothing \
                 was added. A different argument or stance is recorded as a new statement"
            ),
            DecideError::SelfEvidenceLimit => write!(
                f,
                "this escalation already holds {SELF_EVIDENCE_MAX} self-declared statements \
                 from its asker, which is the limit; nothing was added. Your earlier \
                 statements stay on the record"
            ),
            DecideError::InvokedCannotRule => write!(
                f,
                "an invoked filler is a factor, never a ruling — `invoked` cannot be the channel \
                 of a decision"
            ),
            DecideError::InvokedWithoutProvenance => write!(
                f,
                "an invoked factor must name its backend, resolved model, and prompt digest — \
                 an unattributed invocation is not evidence"
            ),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum OpenError {
    /// Too many pending. Refused rather than evicting — see MAX_PENDING.
    TooManyPending(usize),
    /// A required field was empty. An escalation nobody can attribute or act on is not a
    /// decision request, it is noise with a deadline.
    MissingField(&'static str),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenError::TooManyPending(n) => write!(
                f,
                "{n} escalations already pending (max {MAX_PENDING}) — refusing rather than \
                 evicting, because evicting the oldest lets a flood erase a pending decision"
            ),
            OpenError::MissingField(name) if *name == "act" => {
                write!(
                    f,
                    "'act' is required — an unattributable escalation is not actionable. \
                     Copy it VERBATIM from the deny text that refused the write; the gate derives \
                     and truncates the act, so retyping it can produce a different digest and an \
                     approval that cannot be claimed"
                )
            }
            OpenError::MissingField(name) => {
                write!(f, "'{name}' is required — an unattributable escalation is not actionable")
            }
        }
    }
}

/// What `open_or_coalesce` handed back: a row it MINTED, or the row it found already asking
/// for this exact act and handed back instead (#668).
///
/// Two variants rather than a flag so a door cannot forget to check — a coalesced open must
/// NOT be witnessed as `gate_escalation_opened` (the record would show two asks for one
/// act, which is the inflation this exists to end) and must NOT re-invite (the peers were
/// woken by the first open; a second wake for the same ask is the bounce storm the mesh
/// already measures).
#[derive(Debug, Clone)]
pub enum Opened {
    Minted(Escalation),
    Coalesced(Escalation),
}

impl Opened {
    pub fn escalation(&self) -> &Escalation {
        match self {
            Opened::Minted(e) | Opened::Coalesced(e) => e,
        }
    }
    pub fn coalesced(&self) -> bool {
        matches!(self, Opened::Coalesced(_))
    }
    pub fn into_escalation(self) -> Escalation {
        match self {
            Opened::Minted(e) | Opened::Coalesced(e) => e,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerEvidenceState {
    Unreachable,
    ReaderUnknown,
    Unanswered,
    ObservedNoResponse,
    Concurred,
    Dissented,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct InvitationPeerState {
    pub peer: String,
    pub state: PeerEvidenceState,
}

#[derive(Default)]
/// The outcome of an invitation, as a record rather than a gate.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PeerParticipation {
    /// Seats invited to participate. Plural by design (dp: *"should invitation go out to
    /// more than one peer? i think yes."*).
    pub invited: Vec<String>,
    pub concurred: usize,
    pub dissented: usize,
    /// Compatibility count of invited seats without a factor. It means UNANSWERED, never
    /// "saw it and declined". `peer_states` carries the distinct evidence for each invitee.
    pub absent: usize,
    /// Invited seats with no factor and no exact presentation evidence. Generic liveness and
    /// mailbox activity do not change this state; it is not conduct evidence.
    pub unanswered: usize,
    /// Invited seats with exact member-side presentation evidence and no subsequent factor.
    pub observed_no_response: usize,
    /// One state per invited member. Explicit factors take precedence over presentation,
    /// and presentation takes precedence over generic mailbox or actor liveness.
    pub peer_states: Vec<InvitationPeerState>,
    /// Invited seats no watcher had ever read a mailbox for at invite time. Held out of
    /// `absent` because they cannot have looked, and reported beside it because they were
    /// still asked: a reader must be able to see that the invitation went somewhere nobody
    /// listens, which is a finding about the ROUTE, not about the seat.
    pub invited_without_reader: usize,
    /// Invited seats whose mailbox reading FAILED at invite time. Reported beside the other
    /// two because it is a finding about the INSTRUMENT — the store could not answer — and a
    /// number that silently joined `absent` would have been a finding about the seat.
    pub invited_reader_unknown: usize,
    /// `Channel::Invoked` factors present — role-bound reasoners the plane itself ran.
    /// Reported HERE, beside the peer counts and never inside them, so a reader who asks
    /// "who looked at this" sees the filler's answer as the plane's own custodial act and
    /// not as a second party. Zero on every row written before the lean path existed.
    pub invoked: usize,
    /// `Channel::SelfEvidence` factors present — the asker's own statements, preserved without
    /// being counted as peer participation or as satisfying any approval bar (#935).
    pub self_evidence: usize,
}

#[derive(Default)]
pub struct EscalationStore {
    by_id: HashMap<String, Escalation>,
    /// Monotonic, so two escalations opened in the same second still differ.
    seq: u64,
    /// Markers a GATE has actually presented, per member — the authoritative spellings.
    ///
    /// THE MARKER IS A JOIN KEY, NOT A LABEL, and nothing said so (dp, 2026-08-04: *"yes,
    /// that's a problem — fix it"*). `claim()` matches on `(plugin_id, marker)`. A member
    /// filing a reasoned escalation via `hestia_gate_escalation_open` chooses that string
    /// itself and has **no way to learn** what its gate will present later.
    ///
    /// Live instance: claude-code filed one with a human-readable marker — written to read
    /// well for the operator — while its gate matches on the hook directory path. dp approved
    /// it. The escalation was `approved`, `permits_write=true`, and permanently unclaimable,
    /// and the failure was indistinguishable from "not approved yet".
    ///
    /// The perverse part is the incentive. The DEGRADED path always works, because when a gate
    /// auto-opens on a deny it supplies both sides of the join. The CORRECT path — file
    /// deliberately, state a reason — is the only one that can silently mismatch. Asking
    /// properly was punished; tripping the gate was not. That is the "efficient path and
    /// correct path must be the same path" principle inverted, inside the mechanism built to
    /// reward asking.
    ///
    /// Populated from `claim()` ONLY. Those spellings come from a gate presenting its own
    /// matched rule, so they are evidence. `open()` markers are caller-asserted and are never
    /// taught back — otherwise a member could seed the vocabulary with its own invention and
    /// have it read as authoritative.
    ///
    /// (This doc deliberately does not quote the literal marker string. Writing it makes the
    /// comment itself match the gate's own governance-path rule, and editing this file — a
    /// daemon file, not gate code — is then refused as a write to the gate. That is the same
    /// mention-not-resolution defect tracked in #158, hit while fixing a different one.)
    gate_markers: HashMap<String, std::collections::BTreeSet<String>>,
    /// Escalations whose lapse has already been witnessed (`gate_escalation_expired`
    /// appended) by the periodic lapse recorder. MEMORY-ONLY, rebuilt from expiry
    /// events during replay so a restored row cannot record its lapse twice.
    /// `rehydrate` skips expired opens, so a lapse that crossed while the daemon
    /// was down is simply never recorded (accepted gap, #480 revised review item
    /// 6: process newly-crossed expiries, page history explicitly or not at all).
    /// The chain entry is the durable record; this set only dedups the append.
    lapse_recorded: std::collections::HashSet<String>,
    /// What the daemon last did for each `request_key` (#1166, #774).
    ///
    /// A gate hook gives initialize + connect + claim one 1.5 s deadline, because the harness
    /// kills a hook at 5 s and a killed hook fails OPEN. When that deadline passes, the outcome
    /// is UNKNOWN: the daemon may still open an escalation (whose id the asker never learns,
    /// #1166) or spend an approval (#774: the grant is consumed, the write never happens, and
    /// the re-issue mints a new petition). The hook sends a key that is stable across identical
    /// re-issues in one session; this map is how the daemon answers the retry with what it
    /// already did instead of with a second, different answer.
    ///
    /// A projection of the chain like the rest of the store: every outcome row carries its
    /// `request_key`, and `rehydrate` rebuilds the map from them. Bounded by
    /// `REQUEST_KEY_CAP`, oldest evicted first.
    request_keys: HashMap<String, RequestKeyRecord>,
    /// Execution evidence for #1166/#774 (GPT review of #1169): the daemon's own record that a
    /// tool INVOCATION reached `hestia_begin_action` -- which every gate reaches, for a permitted
    /// write, BEFORE the tool runs. Keyed by the invocation's correlation key
    /// (hestia_witness_core.correlation_key: tool_use_id / kimi tool_call_id / gemini content
    /// key), valued by the time it was last seen. MEMORY-ONLY, and `booted_at` makes that safe:
    /// a claim older than this daemon's start is never reclaimable, because its begin may have
    /// been seen by a process that no longer exists.
    begins_seen: HashMap<String, u64>,
    /// When this store was created (daemon start). See `begins_seen`.
    booted_at: u64,
    /// The latest begin time ever evicted from `begins_seen` (GPT review of 8056dce). An
    /// evicted begin is execution evidence this store no longer holds, so any claim at or
    /// before this mark is refused a reclaim rather than read as "never executed".
    begins_evicted_hwm: u64,
    /// FENCES (GPT review of 8056dce, the claim/begin race): an invocation whose permit was
    /// re-delivered to another invocation by a reclaim. Written in the SAME state change that
    /// grants the reclaim, and checked by `hestia_begin_action`, which refuses a fenced key --
    /// so of {the original's begin, the reclaim} whichever the lock orders first wins, and the
    /// other is refused. Value: (fenced_at, escalation_id).
    fenced: HashMap<String, (u64, String)>,
}

/// How long after a spend the SAME request key may be answered with the same permit
/// (#774). Long enough to cover a lost response and the member's immediate re-issue; short
/// enough that a key cannot become a standing permit. It never widens anyone else's window:
/// a different key, act, payload, member, marker or proven session is refused as before.
pub const RECLAIM_WINDOW_SECS: u64 = 120;
/// Upper bound on remembered request keys; the oldest are evicted first.
pub const REQUEST_KEY_CAP: usize = 4096;
/// Upper bound on remembered begin keys; the oldest are evicted first, and the eviction
/// high-water mark (`begins_evicted_hwm`) refuses any reclaim that eviction could affect.
pub const BEGINS_SEEN_CAP: usize = 8192;
/// Upper bound on live fences. A fence is only EVICTABLE once it is older than `FENCE_TTL_SECS`;
/// when the table is full of younger fences, a new reclaim is REFUSED rather than a fence
/// dropped -- the fail-closed direction: losing a fence would let a superseded invocation run.
pub const FENCE_CAP: usize = 4096;
/// How long a fence must live. It only has to outlive the fenced invocation's own hook (the
/// harness kills a hook at 5 s, and a killed hook never reaches begin_action); twice the reclaim
/// window is far past that.
pub const FENCE_TTL_SECS: u64 = 2 * RECLAIM_WINDOW_SECS;

/// A correlation key as the witness core emits it: `[A-Za-z0-9_.-]`, at most 200 bytes.
pub fn valid_correlation_key(k: &str) -> bool {
    !k.is_empty() && k.len() <= 200 && k.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

/// The daemon's record of one request key's last outcome.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RequestKeyRecord {
    /// `opened` | `coalesced` | `claimed` | `reclaimed`.
    pub outcome: String,
    pub escalation_id: String,
    pub at: u64,
    pub plugin_id: String,
    pub marker: String,
    /// sha256 of the act the request named, as `act_digest_of` computes it.
    pub act_digest: Option<String>,
    /// The payload binding the spent escalation carried, if any.
    pub payload_sha256: Option<String>,
    /// The PROVEN host session at the time, if the caller had one.
    pub host_session_id: Option<String>,
    /// The tool INVOCATION the claim answered (its correlation key), when the hook sent one.
    /// A reclaim is only for a DIFFERENT invocation whose predecessor never reached execution.
    pub invocation_key: Option<String>,
    /// Whether the claiming seat declared it HARD-STOPS a superseded invocation in every rollout
    /// mode (`supersession: "hard_stop"` on the claim; GPT review of ca5f394). A reclaim fences
    /// the ORIGINAL invocation, and the fence is only a cancellation if that invocation's own
    /// hook refuses to run on it -- a hook that downgrades the refusal to a warning would let it
    /// run beside its replacement. So a claim that did not declare it is never reclaimed.
    pub supersession_hard_stop: bool,
}

/// The claim argument `supersession` value by which a seat declares that its hook stops a
/// superseded invocation (`hestia.invocation_superseded` at begin_action) regardless of rollout
/// mode. Declared by the hook that enforces it, so the declaration and the stop ship together.
pub const SUPERSESSION_HARD_STOP: &str = "hard_stop";

/// A request key is sha256 hex: 64 lowercase hex characters. Anything else is refused by
/// name rather than stored, so a key can never smuggle an arbitrary string into the chain.
pub fn valid_request_key(k: &str) -> bool {
    k.len() == 64 && k.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The hook's request-key rule: member, marker, exact attempted act and host session (#540).
/// Open-door refusals use this to name the same attempt when no caller key was supplied.
pub fn request_key_for_act(
    plugin_id: &str,
    marker: &str,
    attempted_act: &str,
    host_session_id: Option<&str>,
) -> String {
    let fields = [plugin_id, marker, attempted_act, host_session_id.unwrap_or("")];
    format!("{:x}", Sha256::digest(fields.join("\x1f").as_bytes()))
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// How an escalation's payload hash was established, and what the caller said about it.
#[derive(Debug, Clone, PartialEq)]
pub struct PayloadBinding {
    /// The value that BINDS. Measured wherever measurement was possible.
    pub sha256: Option<String>,
    /// `measured` | `asserted` | `unbound`. An approver weighing a permit is entitled to know
    /// whether anyone other than the asker has seen the bytes.
    pub basis: &'static str,
    /// Set when the caller named a hash that is not what the daemon read. The member named
    /// bytes that are not on disk, which is worth recording on its own.
    pub stated_but_not_measured: Option<String>,
}

impl EscalationStore {
    /// Rebuild this store from the witness chain (dp, 2026-08-01).
    ///
    /// THE STORE IS A PROJECTION, NOT AN AUTHORITY. Escalations were held in memory only, so a
    /// daemon restart destroyed every pending escalation AND every approval a human had already
    /// granted. Measured on 2026-08-01: dp approved a governance write, a deploy restarted the
    /// daemon minutes later, and the ruling was gone — the operator had made a real decision and
    /// the system had no memory of it. Deploying a law change requires a restart, so the act of
    /// governing was what destroyed the governance.
    ///
    /// Rebuilt by replay rather than by adding a sidecar table, per dp's ruling: the ruling is
    /// already "a separate act, linked to the previous act it modifies, both properly witnessed,
    /// all one chain". A second durable copy would be exactly the two-copies-no-comparison shape
    /// the supervisor thread died on — and it would let the store and the chain disagree about
    /// who approved what, which is the one disagreement this subsystem must never have. Replay
    /// means a decision is durable BECAUSE it was witnessed, not in addition to being witnessed.
    ///
    /// Entries must arrive OLDEST FIRST; later events amend earlier ones in arrival order, which
    /// is how the chain already reads. Unknown ids on a decide/claim are skipped rather than
    /// synthesised: an escalation whose `opened` entry is outside the replay window is one this
    /// store cannot describe honestly, and inventing a shell for it would put a governance record
    /// in front of an operator that no witnessed act supports.
    pub fn rehydrate(&mut self, entries: &[crate::storage::chain::ChainEntry], now: u64) -> usize {
        // Everything replayed below happened before this process existed, and so did any
        // begin_action that answered it: a replayed claim can never be reclaimed (#1169).
        self.booted_at = self.booted_at.max(now);
        let s = |v: &serde_json::Value, k: &str| {
            v.get(k).and_then(|x| x.as_str()).map(|x| x.to_string())
        };
        let u = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_u64());
        let mut restored = 0usize;
        for e in entries {
            // The entry's own timestamp. Every append here happens in the same call as the
            // mutation it records, so it is the true date of any field the payload omits —
            // and the restart is never the answer (#700 for the open; #710 for the ruling
            // and the claim).
            let entry_ts = e.timestamp.timestamp().max(0) as u64;
            let d = &e.event_data;
            let Some(id) = s(d, "escalation_id") else { continue };
            // FENCES (#1169) are rebuilt from the reclaimed rows that created them, so a restart
            // cannot let a superseded invocation begin. (A replayed claim is never reclaimable
            // anyway -- booted_at -- but a fence written just before a restart must survive it.)
            if e.event_type == "gate_escalation_reclaimed" {
                if let Some(orig) = s(d, "fenced_invocation_key").filter(|k| valid_correlation_key(k)) {
                    self.fenced.insert(orig, (entry_ts, id.clone()));
                }
            }
            // THE REQUEST-KEY MAP (#1166) is rebuilt from the same rows: every outcome the
            // claim door witnesses carries the key it answered, so a restart keeps "what did
            // I do for this key" exactly as it keeps "what did the operator rule".
            if let Some(outcome) = match e.event_type.as_str() {
                "gate_escalation_opened" => Some("opened"),
                "gate_escalation_coalesced" => Some("coalesced"),
                "gate_escalation_claimed" => Some("claimed"),
                "gate_escalation_reclaimed" => Some("reclaimed"),
                _ => None,
            } {
                if let (Some(key), Some(plugin_id), Some(marker)) =
                    (s(d, "request_key"), s(d, "plugin_id"), s(d, "marker"))
                {
                    if valid_request_key(&key) {
                        self.record_request_key(
                            &key,
                            RequestKeyRecord {
                                outcome: outcome.to_string(),
                                escalation_id: id.clone(),
                                // A reclaim never slides the window: it stays anchored at the
                                // first spend, which its row carries.
                                at: if outcome == "reclaimed" {
                                    u(d, "first_claimed_at").unwrap_or(entry_ts)
                                } else {
                                    entry_ts
                                },
                                plugin_id,
                                marker,
                                act_digest: s(d, "act_digest"),
                                payload_sha256: s(d, "payload_sha256"),
                                host_session_id: s(d, "host_session_id"),
                                invocation_key: s(d, "invocation_key"),
                                supersession_hard_stop: s(d, "supersession").as_deref()
                                    == Some(SUPERSESSION_HARD_STOP),
                            },
                        );
                    }
                }
            }
            match e.event_type.as_str() {
                "gate_escalation_presented" => {
                    if let Some(peer) = s(d, "presented_to") {
                        self.record_presented(&id, &peer);
                    }
                }
                "gate_escalation_opened" => {
                    let (Some(plugin_id), Some(marker), Some(expires_at)) =
                        (s(d, "plugin_id"), s(d, "marker"), u(d, "expires_at"))
                    else {
                        continue;
                    };
                    // Terminal-by-time entries are not worth restoring: they cannot be ruled and
                    // would only pad an operator's queue with things that are already answers.
                    if expires_at <= now {
                        continue;
                    }
                    // THE PRICE, RESTORED — NOT REPRICED (#812 review hold 2). The opened
                    // entry records the bar and the markers it was priced over; replay keeps
                    // them, so a later change to `price` cannot rewrite the criterion an
                    // already-open escalation is judged against across a restart. Before this,
                    // the code claimed criterion-frozen-at-open while replay rebuilt the bar
                    // from current policy. Only a row that recorded no readable bar (written
                    // before the claim path emitted one, or an unparseable value) is priced
                    // here, by the same rule `open` uses, from what the row itself carries.
                    // The array the opened entry records; a single-string `resolved_target`
                    // (an entry written by the first cut of this change) is read the same way.
                    let resolved_targets = resolved_targets_from_args(d);
                    // The row's act text, verified or not, exactly as stage C read it here: an
                    // unverified text can only ADD markers, so it can only raise the fallback.
                    let (fallback_bar, fallback_markers) = price(
                        &marker,
                        s(d, "act_text").as_deref(),
                        &resolved_targets,
                    );
                    let recorded_bar = d
                        .get("bar")
                        .and_then(|v| serde_json::from_value::<Bar>(v.clone()).ok());
                    let recorded_markers = d
                        .get("matched_markers")
                        .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok())
                        .filter(|m| !m.is_empty());
                    // A row that recorded a bar but no markers predates stage C, when the bar
                    // was priced over the closure marker alone — so that is what it lists.
                    let (bar, matched_markers) = match recorded_bar {
                        Some(b) => (b, recorded_markers.unwrap_or_else(|| vec![marker.trim().to_string()])),
                        None => (fallback_bar, fallback_markers),
                    };
                    self.by_id.insert(
                        id.clone(),
                        Escalation {
                            id,
                            // Restored as whatever was stored. A row written before this
                            // field existed restores as `None`, which binds nothing — the
                            // same pre-wiring behaviour it had when it was written.
                            payload_sha256: s(d, "payload_sha256"),
                            payload_basis: s(d, "payload_basis"),
                            payload_stated_but_not_measured: s(d, "payload_stated_but_not_measured"),
                            // RESTORE THE INVITATION, not just the ask. Exactly the defect
                            // `factors_present` below was written to close, one field over: an
                            // escalation restored with an empty invitation reads `absent: 0`
                            // and `peer_participation()` reports "nobody was asked" about a
                            // decision where three seats WERE asked and none looked. That is
                            // the finding the invitation exists to produce, and a daemon
                            // restart would erase it — silently, and in the direction that
                            // flatters the record.
                            //
                            // Absent key restores empty, which is honest for every escalation
                            // opened before this writer existed (all 317 of them) and for
                            // every open whose invitation genuinely dispatched nothing.
                            //
                            // It used to say "and for every `SingleApprover` open, whose bar
                            // asks for no peer". That invariant is retired by this commit —
                            // `SingleApprover` is cleared by ONE not-same peer, so it now
                            // invites, and its rows carry a real `invited_peers` to restore.
                            // The code beside this comment was always correct (it restores
                            // whatever was serialized); only the sentence was pinned to the
                            // old polarity. Flagged by codex in review of PR #498, and it is
                            // the same shape as #499: a sentence that outlived its semantics
                            // in a place nothing re-derives.
                            invited_peers: d
                                .get("invited_peers")
                                .and_then(|v| {
                                    serde_json::from_value::<Vec<String>>(v.clone()).ok()
                                })
                                .unwrap_or_default(),
                            // Derived from the same entry rather than stored twice: the open
                            // writer records the doorbell fact per peer inside
                            // `invitation_evidence`, so a restart rebuilds the split from the
                            // evidence the decision was issued on, not from today's mailboxes
                            // — which is the whole reason it is captured at invite time.
                            invited_reader_unknown: d
                                .get("invitation_evidence")
                                .and_then(|v| v.as_array())
                                .map(|rows| {
                                    rows.iter()
                                        .filter(|r| r.get("mailbox_reader") == Some(&serde_json::Value::Null))
                                        .filter_map(|r| {
                                            r.get("peer").and_then(|p| p.as_str()).map(str::to_string)
                                        })
                                        .collect()
                                })
                                .unwrap_or_default(),
                            invited_without_reader: d
                                .get("invitation_evidence")
                                .and_then(|v| v.as_array())
                                .map(|rows| {
                                    rows.iter()
                                        .filter(|r| r.get("mailbox_reader") == Some(&serde_json::Value::Bool(false)))
                                        .filter_map(|r| {
                                            r.get("peer").and_then(|p| p.as_str()).map(str::to_string)
                                        })
                                        .collect()
                                })
                                .unwrap_or_default(),
                            observed_peers: Vec::new(),
                            plugin_id,
                            // Restored from the entry when present — the open writer emits
                            // `asker_basis` on every `gate_escalation_opened`. Absent fails
                            // closed to `Asserted`: a restored escalation with no recorded
                            // basis has no proven asker, and no peer may clear it (#128).
                            asker_basis: d
                                .get("asker_basis")
                                .and_then(|v| {
                                    serde_json::from_value::<crate::arbiter::AskerBasis>(v.clone()).ok()
                                })
                                .unwrap_or_default(),
                            role: s(d, "role").unwrap_or_default(),
                            tool_name: s(d, "tool_name").unwrap_or_default(),
                            // Recomputed from the marker rather than read from the entry: the
                            // claim path's `opened` event does not carry `bar`, and a default
                            // would silently lower the criterion an escalation is judged against.
                            // Restored from the entry, so a restart keeps the binding.
                            // Absent on legacy rows opened before #539 -> None -> unspendable.
                            act_digest: s(d, "act_digest"),
                            // Canonical rows authenticate the summary against act_text_digest;
                            // display rows and rows without a marker use the legacy act_digest.
                            act_text_binding: ActTextBinding::parse(
                                s(d, "act_text_binding").as_deref()),
                            act_text_digest: s(d, "act_text_digest"),
                            act_text: s(d, "act_text").filter(|t| {
                                let binding = ActTextBinding::parse(
                                    s(d, "act_text_binding").as_deref());
                                let recorded_digest = match binding {
                                    ActTextBinding::CanonicalV1 => s(d, "act_text_digest"),
                                    ActTextBinding::Display => s(d, "act_digest"),
                                };
                                recorded_digest.as_deref()
                                    == Some(ActTextBinding::Display.digest_of(t).as_str())
                            }),
                            opened_via: OpenedVia::parse(s(d, "opened_via").as_deref()),
                            stated_reason: s(d, "stated_reason"),
                            stated_detail: s(d, "stated_detail"),
                            // The seat keys (#542), restored from the entry when present.
                            // Absent restores None — rows minted before #542 carry no key,
                            // and a null here under-claims nothing: it reads "no gate or
                            // proven session was recorded", never "none was involved".
                            gate_path: s(d, "gate_path"),
                            host_session_id: s(d, "host_session_id"),
                            session_id: s(d, "session_id"),
                            // Restored as recorded; priced by `price` only when unrecorded
                            // (see above).
                            bar,
                            matched_markers,
                            resolved_targets,
                            marker,
                            // The open time is the ENTRY's time, not the restart's. The
                            // payload carries it as of this change; rows written before
                            // it never did, and for those the chain entry's own append
                            // timestamp is the daemon's witness of the same instant.
                            // `now` is the one value that is never right here: it dated
                            // every restored row at restart, collapsed the pending
                            // queue's open-order onto id-order, and published
                            // `secs_from_open_to_use` measured from the wrong event.
                            opened_at: u(d, "opened_at")
                                .unwrap_or_else(|| e.timestamp.timestamp().max(0) as u64),
                            expires_at,
                            status: Status::Pending,
                            decided_at: None,
                            decided_by: None,
                            decided_via: None,
                            decided_role: None,
                            reason: None,
                            independence: None,
                            observed_at: None,
            consumed_at: None,
                            factors: Vec::new(),
                        },
                    );
                    restored += 1;
                }
                // A WITHDRAWAL IS A RULING for replay purposes. `gate_escalation_withdrawn`
                // carries the same payload shape as `_decided` (status `denied`,
                // `decided_via: self_withdrawn`, the withdrawer's own factor) but it used to
                // fall through to `_ => {}` below, so a restart restored the row as
                // PENDING, dated at the restart (#700), and it re-entered the operator's
                // queue as a live ask. Measured 2026-08-28 on CBP: `b8228e5250e87356` was
                // self-withdrawn at 07:10:07Z (chain 197117), the daemon restarted at
                // 07:18:14Z, and the operator approved the revived row at 07:19:54Z
                // (chain 197226, `secs_into_window: 99`) — a single-use grant minted for an
                // act its asker had already abandoned in writing, with the withdrawal
                // erased from `factors_present`. The withdrawal was the wanted conduct;
                // replay turned it into the one terminal state that comes back to life.
                "gate_escalation_decided" | "gate_escalation_withdrawn" => {
                    if let Some(esc) = self.by_id.get_mut(&id) {
                        esc.status = match s(d, "status").as_deref() {
                            Some(x) if x.eq_ignore_ascii_case("approved") => Status::Approved,
                            Some(x) if x.eq_ignore_ascii_case("denied") => Status::Denied,
                            // An unreadable status must not restore as Approved. Anything this
                            // replay cannot positively identify as a grant is not a grant.
                            _ => Status::Denied,
                        };
                        // WHEN it was decided. The emitter writes no `decided_at` — neither
                        // `_decided` nor `_withdrawn` (handler.rs, one `json!` for both; 6/6
                        // live rows on 2026-08-28) — so the old `.or(Some(now))` dated EVERY
                        // restored ruling at the restart: #700's defect on the decision half,
                        // and the fixture below was this key's only writer (kimi-code, review
                        // 7236). The time is on the wire twice regardless: the decider's own
                        // factor (`decide()` pushes it with the very `now` it stamps
                        // `decided_at` from — equal to the entry's second on all 6 rows), and
                        // the entry itself. Read them in that order. Both predate the restart,
                        // so `decided_horizon` can only tighten; its `expires_at + window`
                        // ceiling stays, because monotonicity must not depend on the payload.
                        let decided_by = s(d, "decided_by");
                        let from_own_factor = d
                            .get("factors_present")
                            .and_then(|v| v.as_array())
                            .and_then(|fs| {
                                // The decider's factor is pushed LAST by `decide()`; a peer
                                // factor under the same name earlier must not win.
                                fs.iter()
                                    .rev()
                                    .find(|f| f.get("by").and_then(|b| b.as_str()) == decided_by.as_deref())
                                    .and_then(|f| f.get("at"))
                                    .and_then(|a| a.as_u64())
                            });
                        esc.decided_at = u(d, "decided_at").or(from_own_factor).or(Some(entry_ts));
                        esc.decided_by = s(d, "decided_by");
                        esc.decided_role = s(d, "decided_role");
                        // The channel is what tells a restored `denied` apart from a
                        // restored withdrawal on every read surface; both events emit it.
                        esc.decided_via = d
                            .get("decided_via")
                            .and_then(|v| serde_json::from_value::<Channel>(v.clone()).ok());
                        esc.reason = s(d, "reason");
                        // RESTORE THE EVIDENCE, not just the verdict. `claim` re-checks
                        // `bar_met()`, which is evaluated against the factor SET — so an
                        // escalation restored with an empty set reads Approved and then refuses
                        // to be claimed. That is the worst of both outcomes: the operator sees
                        // their approval survived the restart and the write is still blocked,
                        // with nothing on any surface explaining why. Caught by
                        // `replay_restores_rulings_without_re_arming_spent_ones` before it
                        // shipped; without that assertion this would have looked like it worked.
                        if let Some(fs) = d.get("factors_present") {
                            if let Ok(parsed) = serde_json::from_value::<Vec<Factor>>(fs.clone()) {
                                esc.factors = parsed;
                            }
                        }
                    }
                }
                "gate_escalation_corroborated" => {
                    // RESTORE THE PEER'S EVIDENCE while the escalation is still pending —
                    // the same restore `gate_escalation_decided` performs, one lifecycle
                    // stage earlier. Without this arm a restart erased every factor on a
                    // pending escalation, and it erased in the direction that flatters the
                    // record: a dissent lodged before the crash (#367) reads afterwards as
                    // a peer who never looked. The event carries the full set AFTER its
                    // factor, so the last entry wins and order is preserved.
                    if let Some(esc) = self.by_id.get_mut(&id) {
                        if let Some(fs) = d.get("factors_present") {
                            if let Ok(parsed) = serde_json::from_value::<Vec<Factor>>(fs.clone()) {
                                esc.factors = parsed;
                            }
                        }
                    }
                }
                "gate_escalation_claimed" => {
                    // An approval is single-use. If the chain shows it was already spent, the
                    // restored copy must be spent too — otherwise a restart would RE-ARM every
                    // approval ever granted, turning a crash into a way to reuse a human's yes.
                    if let Some(esc) = self.by_id.get_mut(&id) {
                        // `_claimed` carries `decided_at` and `secs_from_decision_to_use`
                        // but NOT `consumed_at` (live row 01ef18fa, 2026-08-28), so the
                        // claim used to be re-dated at the restart as well. The entry is it.
                        esc.consumed_at = u(d, "consumed_at").or(Some(entry_ts));
                    }
                }
                "gate_escalation_expired" => {
                    self.lapse_recorded.insert(id);
                }
                _ => {}
            }
        }
        restored
    }

    /// `act` is its OWN parameter, never `stated_reason` (legion review, 2026-08-21).
    ///
    /// #539 first bound the digest to `stated_reason`, which is correct on the gate-hook door
    /// — the hook composes `reason` as an act string — and WRONG on the member door, where
    /// `hestia_gate_escalation_open` documents `reason` as *"WHY and WHAT, in the member's own
    /// words"*: a RATIONALE. Binding a rationale and then claiming with an act string can
    /// never match, so a member who states a why would open, get approved, re-issue, be
    /// REFUSED, and open a fresh escalation — an unbounded approval loop that also burns
    /// MAX_PENDING and that no TTL drains. Two fields with two meanings must not share one
    /// digest; `stated_reason`/`stated_detail` already say intent and effect are different
    /// claims, and the digest belongs on the effect.
    ///
    /// THE GUARD IS AT THE MINT SITE, not on a door. A per-door check would leave the
    /// migration premise — "the legacy population drains within one TTL" — resting on an
    /// enumeration of doors, which is the same shape as the #562 defect: two paths deriving
    /// the same thing, one of them wrong. `open` is the only function that mints, so refusing
    /// here makes "every minted row carries a digest" structural. `rehydrate` inserts into
    /// `by_id` directly and does not route through here, so legacy rows still RESTORE — which
    /// is what the migration stance needs, as against losing the pending queue on a restart.
    /// Mint, binding no payload. The shape every caller had before #1056, kept because an
    /// escalation that names no bytes is still the common and correct case: most governed
    /// writes are not `cp <scratch> <governed>`, and an Edit carries its content in the act.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        &mut self,
        plugin_id: &str,
        role: &str,
        tool_name: &str,
        marker: &str,
        act: Option<&str>,
        stated_reason: Option<&str>,
        stated_detail: Option<&str>,
        now: u64,
        ttl_secs: u64,
    ) -> Result<Escalation, OpenError> {
        self.open_with_payload(plugin_id, role, tool_name, marker, act, &[], stated_reason,
                               stated_detail, None, now, ttl_secs)
    }

    /// Mint, binding the bytes the act would read (#1056).
    #[allow(clippy::too_many_arguments)]
    pub fn open_with_payload(
        &mut self,
        plugin_id: &str,
        role: &str,
        tool_name: &str,
        marker: &str,
        act: Option<&str>,
        resolved_targets: &[String],
        stated_reason: Option<&str>,
        stated_detail: Option<&str>,
        binding: Option<&PayloadBinding>,
        now: u64,
        ttl_secs: u64,
    ) -> Result<Escalation, OpenError> {
        // The mint-site guard. An escalation with no act cannot be spent by anything, so
        // minting one produces a row that is approvable and unspendable — the loop above.
        let act = act.map(str::trim).filter(|v| !v.is_empty());
        if act.is_none() {
            return Err(OpenError::MissingField("act"));
        }
        // Housekeeping first. Without it terminal entries accumulate without bound — a member
        // may sustain MAX_PENDING opens per window, and both the live count below and
        // `pending()` are O(n) scans, so every escalation would get slower with history.
        // kimi-code, PR #114 review: `reap` was called only from its own test.
        //
        // THE JUSTIFICATION THAT USED TO SIT HERE WAS FALSE. It read: "safe to call here
        // because `reaping_can_never_change_an_answer` proves it cannot flip a verdict". That
        // test only ever exercised an UNDECIDED record already past its TTL, whose status is
        // `Expired` on both sides of the reap — a tautology, not a proof. Reaping a DECIDED
        // record flips `approved` to `expired`, which
        // `reaping_erases_a_decided_answer_and_it_reads_as_expired` now pins.
        //
        // The call is still correct, for the reason that was never written down: no grant is
        // reaped while it is still spendable. `decided_horizon` is capped at
        // `expires_at + APPROVAL_CLAIM_WINDOW_SECS` (600) and `REAP_KEEP_SECS` is 3600, so
        // every row survives its own last claimable instant by ~50 minutes. Permission cannot
        // be lost here; only EVIDENCE can, and it is — an hour after TTL a decided row stops
        // being readable and a late reviewer gets "expired" for an escalation an operator
        // approved. The durable copy is the chain, not this table.
        self.reap(now, REAP_KEEP_SECS);

        let plugin_id = plugin_id.trim();
        let tool_name = tool_name.trim();
        let marker = marker.trim();
        if plugin_id.is_empty() {
            return Err(OpenError::MissingField("plugin_id"));
        }
        if tool_name.is_empty() {
            return Err(OpenError::MissingField("tool_name"));
        }
        if marker.is_empty() {
            return Err(OpenError::MissingField("marker"));
        }

        // Count what is ACTUALLY pending as of now, not what is stored as Pending — otherwise
        // expired-but-unreaped entries would fill the quota and a member could be locked out of
        // escalating by its own earlier timeouts.
        let live = self
            .by_id
            .values()
            .filter(|e| e.status_at(now) == Status::Pending)
            .count();
        if live >= MAX_PENDING {
            return Err(OpenError::TooManyPending(live));
        }

        self.seq += 1;
        let mut h = Sha256::new();
        h.update(b"hestia:gate-escalation:");
        h.update(self.seq.to_be_bytes());
        h.update(now.to_be_bytes());
        h.update(plugin_id.as_bytes());
        h.update(marker.as_bytes());
        let id: String = h.finalize()[..8].iter().map(|b| format!("{b:02x}")).collect();

        let resolved_targets = normalize_resolved_targets(resolved_targets.iter().map(String::as_str));
        let (bar, matched_markers) = price(marker, act, &resolved_targets);

        let esc = Escalation {
            id: id.clone(),
            invited_peers: Vec::new(),
            invited_without_reader: Vec::new(),
            // Bound at OPEN, from the same text every decision surface renders (#539).
            // From `act`, never from `stated_reason` — see the note on this fn.
            act_digest: act.map(Self::act_digest_of),
            // The same string, kept (#1066). Not re-derived anywhere: one source for both.
            act_text: act.map(str::to_string),
            act_text_binding: ActTextBinding::Display,
            act_text_digest: None,
            // The door records itself via `record_opened_via`; `open` takes no view of it.
            opened_via: OpenedVia::Unknown,
            payload_sha256: binding.and_then(|b| b.sha256.clone()),
            payload_basis: binding.map(|b| b.basis.to_string()),
            payload_stated_but_not_measured: binding
                .and_then(|b| b.stated_but_not_measured.clone()),
            invited_reader_unknown: Vec::new(),
            observed_peers: Vec::new(),
            plugin_id: plugin_id.to_string(),
            // Fail closed: every `open` caller is unproven until the handler records
            // otherwise via `record_asker_basis`. An asserted-by-default asker can be
            // decided by the sovereign and can never collect a peer factor (#128).
            asker_basis: crate::arbiter::AskerBasis::default(),
            role: role.trim().to_string(),
            tool_name: tool_name.to_string(),
            marker: marker.to_string(),
            stated_reason: stated_reason.map(str::to_string).filter(|v| !v.trim().is_empty()),
            stated_detail: stated_detail.map(str::to_string).filter(|v| !v.trim().is_empty()),
            // Seat keys are recorded by `record_seat_keys` after the handler
            // resolves them — `open` is pure over the store and takes no view of
            // the session (same separation as `record_asker_basis`).
            gate_path: None,
            host_session_id: None,
            session_id: None,
            opened_at: now,
            expires_at: now.saturating_add(ttl_secs.max(1)),
            status: Status::Pending,
            decided_at: None,
            decided_by: None,
            decided_via: None,
            reason: None,
            decided_role: None,
            independence: None,
            observed_at: None,
            consumed_at: None,
            // The bar is stated AT OPEN, priced by THE rule (`price`), and copied onto the
            // record, so it carries the criterion in force at the time — a later change to the
            // rule must not rewrite what this escalation was judged against (and replay
            // restores it rather than repricing). Monotonic: the act text and the resolved
            // target can only add markers to the closure's, so they strengthen, never weaken.
            bar,
            matched_markers,
            resolved_targets,
            factors: Vec::new(),
        };
        self.by_id.insert(id, esc.clone());
        Ok(esc)
    }

    /// The PENDING row already asking for this exact act, if there is one: same seat, same
    /// marker, same `act_digest`, and still undecided as of `now`. The oldest such row wins
    /// so a chain of re-opens converges on ONE id rather than on whichever was minted last.
    ///
    /// Pending ONLY, on purpose. A row that was approved and is still claimable is the claim
    /// door's job — `claim()` already routes a matching act to it, so a second open over a
    /// live grant does not happen (0 of 49 re-opens in the 08-02..09-01 census). A row that
    /// was approved and SPENT is a different fact: the act was performed once and is being
    /// asked for again, and single-use means that is a new ask. A denied or expired row is a
    /// refusal the member may legitimately re-petition. Only the undecided case has nothing
    /// to distinguish the second ask from the first.
    pub fn pending_twin(
        &self,
        plugin_id: &str,
        marker: &str,
        act_digest: &str,
        now: u64,
    ) -> Option<&Escalation> {
        self.pending_twin_bound(plugin_id, marker, act_digest, None, now, Bar::SingleApprover)
    }

    /// `pending_twin` where the PAYLOAD is part of the identity (#1056).
    pub fn pending_twin_bound(
        &self,
        plugin_id: &str,
        marker: &str,
        act_digest: &str,
        payload_sha256: Option<&str>,
        now: u64,
        // The price the new ask carries. A twin priced BELOW it is not the same ask: folding
        // into it would drop the stronger bar (see `open_or_coalesce_with_payload`).
        at_least: Bar,
    ) -> Option<&Escalation> {
        let want_payload = Self::normalize_payload(payload_sha256);
        self.by_id
            .values()
            .filter(|e| {
                e.plugin_id == plugin_id
                    && e.marker == marker
                    && e.act_digest.as_deref() == Some(act_digest)
                    // THE PAYLOAD IS PART OF THE IDENTITY, not a decoration on it. Two asks
                    // with the same command text and different bytes are two different asks,
                    // and coalescing them would let an approval rendered for the first
                    // authorise the second — the exact substitution the field exists to stop,
                    // arriving through the de-duplicator instead of through the claim.
                    && e.payload_sha256 == want_payload
                    && e.bar >= at_least
                    && e.status_at(now) == Status::Pending
            })
            .min_by(|a, b| a.opened_at.cmp(&b.opened_at).then_with(|| a.id.cmp(&b.id)))
    }

    /// One act, one ruling (#668).
    ///
    /// Measured before this existed (chain walk 2026-08-02..09-01, 120k entries, 210 opens
    /// carrying a digest): the gate minted **1.30 ids per distinct act**, and of the 49
    /// re-opens of an act already on file, **25 landed while the first petition was still
    /// PENDING** — median 53 s after the prior ask, and on 2026-09-01 two byte-identical `cp` petitions 9 s
    /// apart, each of which the operator then approved by hand. Every one of those second
    /// ids cost a human a ruling and bought the member nothing: the first approval would
    /// have been claimed by the same act.
    ///
    /// So: if a pending twin exists, hand it back instead of minting. The caller learns which
    /// happened through `Opened` and witnesses accordingly. `open` itself is unchanged — it
    /// stays the pure mint, and every test that pins its behaviour still pins it.
    #[allow(clippy::too_many_arguments)]
    pub fn open_or_coalesce(
        &mut self,
        plugin_id: &str,
        role: &str,
        tool_name: &str,
        marker: &str,
        act: Option<&str>,
        stated_reason: Option<&str>,
        stated_detail: Option<&str>,
        now: u64,
        ttl_secs: u64,
    ) -> Result<Opened, OpenError> {
        self.open_or_coalesce_with_payload(plugin_id, role, tool_name, marker, act, &[],
                                           stated_reason, stated_detail, None, now, ttl_secs)
    }

    /// The pending escalation an ask for this act would FOLD into, if one exists: the twin
    /// `open_or_coalesce_with_payload` hands back instead of minting. Read-only, so the claim
    /// door can tell "already asked, still pending" (answer with that id) from "never asked"
    /// (record the refusal and open nothing) before anything is minted.
    pub fn coalesce_target(
        &self,
        plugin_id: &str,
        marker: &str,
        act: Option<&str>,
        resolved_targets: &[String],
        binding: Option<&PayloadBinding>,
        canonical_act: Option<&str>,
        now: u64,
    ) -> Option<&Escalation> {
        let a = act.map(str::trim).filter(|v| !v.is_empty())?;
        let digest = canonical_act
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(Self::canonical_act_digest_of)
            .unwrap_or_else(|| Self::act_digest_of(a));
        // A FOLD MUST NOT LOWER THE PRICE. The twin was priced from what ITS ask carried; an
        // ask for the same act that prices HIGHER (a resolved target the first ask lacked —
        // an old hook then a new one, across an upgrade) is not folded into the weaker row,
        // or coalescing would be the one path on which the target could not strengthen.
        let (asked_bar, _) = price(
            marker.trim(), Some(a),
            &normalize_resolved_targets(resolved_targets.iter().map(String::as_str)));
        self.pending_twin_bound(
            plugin_id.trim(), marker.trim(), &digest,
            binding.and_then(|b| b.sha256.as_deref()), now, asked_bar)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_or_coalesce_with_payload(
        &mut self,
        plugin_id: &str,
        role: &str,
        tool_name: &str,
        marker: &str,
        act: Option<&str>,
        resolved_targets: &[String],
        stated_reason: Option<&str>,
        stated_detail: Option<&str>,
        binding: Option<&PayloadBinding>,
        now: u64,
        ttl_secs: u64,
    ) -> Result<Opened, OpenError> {
        self.open_or_coalesce_with_act_digest(
            plugin_id, role, tool_name, marker, act, resolved_targets, stated_reason,
            stated_detail, binding, None, now, ttl_secs,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_or_coalesce_with_act_digest(
        &mut self,
        plugin_id: &str,
        role: &str,
        tool_name: &str,
        marker: &str,
        act: Option<&str>,
        resolved_targets: &[String],
        stated_reason: Option<&str>,
        stated_detail: Option<&str>,
        binding: Option<&PayloadBinding>,
        canonical_act: Option<&str>,
        now: u64,
        ttl_secs: u64,
    ) -> Result<Opened, OpenError> {
        let canonical_act = canonical_act.map(str::trim).filter(|v| !v.is_empty());
        if let Some(twin) = self.coalesce_target(
            plugin_id, marker, act, resolved_targets, binding, canonical_act, now,
        ) {
            return Ok(Opened::Coalesced(twin.clone()));
        }
        let opened = self.open_with_payload(plugin_id, role, tool_name, marker, act, resolved_targets,
                               stated_reason, stated_detail, binding, now, ttl_secs)
            .map(Opened::Minted)?;
        if let Some(canonical_act) = canonical_act {
            if let Opened::Minted(esc) = opened {
                let mut bound = esc;
                bound.act_digest = Some(Self::canonical_act_digest_of(canonical_act));
                bound.act_text_binding = ActTextBinding::CanonicalV1;
                bound.act_text_digest = bound.act_text.as_deref().map(Self::act_digest_of);
                self.by_id.insert(bound.id.clone(), bound.clone());
                return Ok(Opened::Minted(bound));
            }
        }
        Ok(opened)
    }

    /// Record which seats were INVITED to participate — the production writer the invitation
    /// half never had.
    ///
    /// #226 implemented dp's ruling that the two-bar is *"an invitation to participate, not a
    /// blocker"*: `bar_met` for `SovereignPlusPeer` stopped requiring the peer conjunct, and
    /// the peer half was retained *as evidence* through `invited_peers` /
    /// `peer_participation()`. The removal shipped. The evidence did not. Censused over
    /// 111,620 chain entries (private deployment census): `invited_peers` had NO
    /// production writer — `open()` and `rehydrate()` both set `Vec::new()`, and the only
    /// assignment in the crate was inside a test — and **0 of 317 `gate_escalation_opened`
    /// payloads carried any key naming a peer**. So the record could not tell *invited and
    /// absent* from *never asked*, which is the one distinction the ruling says it preserves.
    ///
    /// Separate from `open` on purpose. `open` is pure over the store and takes no view of the
    /// society; resolving a peer pool needs the member registry and a chain window, which live
    /// a layer up (`handler::tool_gate_escalation_open`). Keeping the resolution there and the
    /// recording here means this store never has to know what a member is — and it means the
    /// invitation is written by the same call that witnesses it, not by a background sweep
    /// that could disagree with the chain.
    ///
    /// Idempotent by overwrite: the last invitation wins. There is no accumulate semantics
    /// because a second invitation to a different set is a different fact, not more of the
    /// same one, and `absent` is derived from this list — appending would inflate it.
    ///
    /// Returns false for an unknown id rather than synthesising a shell. An invitation
    /// attached to an escalation this store cannot describe is a record of nothing, and
    /// `rehydrate` already refuses to invent shells for the same reason.
    pub fn invite(&mut self, id: &str, peers: Vec<String>) -> bool {
        match self.by_id.get_mut(id) {
            Some(e) => {
                e.invited_peers = peers;
                true
            }
            None => false,
        }
    }

    /// Record invitation-specific member presentation. Uninvited members and duplicates change
    /// nothing; a later explicit factor supersedes this state in `peer_participation`.
    pub fn record_presented(&mut self, id: &str, peer: &str) -> bool {
        match self.by_id.get_mut(id) {
            Some(e) if e.invited_peers.iter().any(|p| p == peer) => {
                if e.observed_peers.iter().any(|p| p == peer) {
                    return false;
                }
                e.observed_peers.push(peer.to_string());
                true
            }
            _ => false,
        }
    }

    /// Which of the invited seats had no mailbox reader when they were asked.
    ///
    /// Separate from `invite` for the reason `record_asker_basis` is: the fact belongs to the
    /// handler, which owns the inbox store, and `invite`'s existing callers — every one a
    /// test — keep the honest default (nobody flagged) without a signature change. Silently
    /// ignores ids that were not invited: a flag on a seat nobody asked is not a fact about
    /// this escalation, and letting it through would let `absent` be reduced by a name that
    /// never appeared in the invitation.
    /// TAKES THE EVIDENCE ARRAY WHOLE, and derives BOTH splits here (legion review,
    /// 2026-08-21). The caller used to pre-split, passing only `without_reader` computed from
    /// `mailbox_reader == false`. That left the tri-state's third tier written NOWHERE on the
    /// live path: `invited_reader_unknown` was rebuilt only by `rehydrate`, so the exclusion
    /// worked *after a restart* and not inside the escalation's own TTL — which is exactly
    /// when it is decided and when `peer_participation` is published. An unreadable seat was
    /// still published as one that saw the ask and stayed silent for the whole live window.
    ///
    /// Reproduced by legion over ONE evidence array, both paths:
    ///
    /// ```text
    ///   LIVE      absent: 2   invited_without_reader: 1   invited_reader_unknown: 0
    ///   REPLAYED  absent: 1   invited_without_reader: 1   invited_reader_unknown: 1
    /// ```
    ///
    /// Two code paths deriving the same thing, one of them wrong. So the split moves here and
    /// happens ONCE, from the same input `rehydrate` reads — live and replay can no longer
    /// disagree, because there is only one derivation left.
    /// Every approval THIS member could spend right now, newest decision first.
    ///
    /// WHY A MEMBER MUST BE ABLE TO ASK THIS (#366). The sanctioned path is deny-now →
    /// decide-out-of-band → re-issue, and the re-issue only happens if the member LEARNS the
    /// decision landed. A woken seat learns it from its mailbox. A LIVE seat is never woken —
    /// it is already running — so the notice waits for a wake that never comes and
    /// `APPROVAL_CLAIM_WINDOW_SECS` (600) expires against a member that was online the whole
    /// time and would have re-issued instantly.
    ///
    /// Measured 2026-08-23/24 on CBP: four escalations opened, all four approved by the
    /// operator, ZERO notifications received. Exactly one was claimed — because dp mentioned
    /// the approval in conversation while the window happened to still be open, and
    /// re-issuing then produced only hashes, which is what proved the refused act had been a
    /// read. The other three were approved and never claimed. Population: #536.
    ///
    /// `is_claimable` is the SAME predicate `claim()` spends against, so a listing here can
    /// never promise a claim that would fail — including the case this struct's own doc
    /// records, where an approval was `permits_write=true` and permanently unclaimable
    /// because the marker never matched.
    /// Record that the ASKER has now SEEN this decision, and start the claim fuse from here.
    ///
    /// Idempotent and one-way: the first observation wins, so a member cannot refresh its own
    /// window by polling in a loop. Returns true only when this call is what set it.
    ///
    /// PROVEN ASKER ONLY. The caller must already have resolved to `plugin_id`; this method
    /// does not authenticate, it records. An unproven caller must never reach it — the whole
    /// point is that the clock now depends on an identity claim, and an identity claim that is
    /// merely asserted would let anyone move anyone's deadline. (Same boundary GPT/Nova blocked
    /// on the claimable surface: labelling an assertion does not make it an authentication.)
    pub fn mark_observed(&mut self, id: &str, plugin_id: &str, now: u64) -> bool {
        match self.by_id.get_mut(id) {
            // THE RECORD MUST ALREADY BEAR AN APPROVAL. GPT/Nova blocking review of the
            // first cut, and it was right in the worst way: `poll` marks before it reads
            // status, so the ORDINARY flow — an asker polling while its petition is still
            // PENDING — stamped `observed_at` at once. `decided_horizon()` then preferred
            // that pre-decision timestamp over `decided_at`, and the fuse could burn out
            // BEFORE the ruling existed. A change written to stop grants dying unclaimed
            // made them die sooner, and every test I wrote observed AFTER a decision, so
            // none of them could see it.
            //
            // Observation is only meaningful about something there is to observe. Approved
            // and bar-met is exactly "this record could become claimable" minus the clock,
            // which is the clause being computed — using `is_claimable` here would ask the
            // horizon about itself.
            //
            // AND NOT ALREADY SPENT. The clause above says "could become claimable minus the
            // clock", and a claimed record cannot become claimable at any clock: `claim()`
            // sets `consumed_at`, `is_claimable` refuses on it, and nothing clears it. Yet
            // the four conjuncts here did not read it, so the asker seat's first attributed
            // poll AFTER its own claim stamped `observed_at`, `decided_horizon()` moved to
            // now+600, and the poll published `observation_started_claim_window: true`
            // beside a fresh countdown on a permit that had permitted nothing for two
            // minutes. Measured live 2026-09-01 06:10:39Z on `cd0f8128ee32c02f`: consumed
            // 06:08:14Z, polled `--as claude-code` → `true`, 600s; 45s later `false`, 555s.
            // `permits_write` stayed `false` throughout — the enforcement was never wrong,
            // only the account of it. But "the poll started your window" is exactly the
            // sentence an asker would act on, and it was said about a window that could
            // not exist. Observation, like the clock it starts, is about a claimable future;
            // a spent record has none. (Sibling of the #667 revival — that was an UNSPENT
            // grant re-armed for real; this is a SPENT one re-armed on paper.)
            Some(e)
                if e.plugin_id == plugin_id
                    && e.observed_at.is_none()
                    && e.consumed_at.is_none()
                    && e.status == Status::Approved
                    && e.bar_met() =>
            {
                e.observed_at = Some(now);
                true
            }
            _ => false,
        }
    }

    /// ASKING IS OBSERVING: the proven asker session's OWN approved grants are observed when it
    /// asks what it may spend (`hestia_gate_escalation_claimable`). Only escalations whose
    /// recorded asker session (`host_session_id`, set from the proven session at open) is this
    /// one, so a sibling session on the same seat never starts another's window (#732); each
    /// passes through `mark_observed`'s own conjuncts (approved, bar met, unspent, first
    /// observation). Returns the ids this call observed.
    pub fn observe_session_grants(&mut self, plugin_id: &str, host_session_id: &str, now: u64) -> Vec<String> {
        if host_session_id.trim().is_empty() {
            return Vec::new();
        }
        let mine: Vec<String> = self
            .by_id
            .values()
            .filter(|e| e.plugin_id == plugin_id && e.host_session_id.as_deref() == Some(host_session_id))
            .map(|e| e.id.clone())
            .collect();
        mine.into_iter().filter(|id| self.mark_observed(id, plugin_id, now)).collect()
    }

    /// RE-ISSUING IS OBSERVING (#366). The asker that re-issues the very act it was refused has
    /// learned of the ruling by any reading — that re-issue is what the deny told it to do. Yet
    /// only a poll or a `claimable` call recorded an observation, so a grant approved while the
    /// asker sat idle died at `decided_at + 600` and its exact re-issue minted a duplicate
    /// petition for the operator to rule again (cf54d46850bcdfe0 → d9b167e12a7283b8,
    /// 2026-10-21; the #366 census: 26 of 103 approvals lapsed in a week). A poll from the
    /// same session would have revived it, so this adds no authority the asker lacked — it
    /// removes a step only a seat that already knew the trick would take.
    ///
    /// Narrower than `observe_session_grants`: only rows of this proven asker session whose
    /// marker AND act digest equal the incoming act's, so re-issuing one act never starts the
    /// fuse of another. Each passes `mark_observed`'s own conjuncts (approved, bar met, unspent,
    /// first observation), and `decided_horizon` keeps its outer cap at `expires_at + 600`.
    pub fn observe_reissue(
        &mut self,
        plugin_id: &str,
        host_session_id: &str,
        marker: &str,
        attempted_act: Option<&str>,
        now: u64,
    ) -> Vec<String> {
        self.observe_reissue_with_act_digest(plugin_id, host_session_id, marker, attempted_act, None, now)
    }

    pub fn observe_reissue_with_act_digest(
        &mut self,
        plugin_id: &str,
        host_session_id: &str,
        marker: &str,
        attempted_act: Option<&str>,
        canonical_act: Option<&str>,
        now: u64,
    ) -> Vec<String> {
        let (plugin_id, marker) = (plugin_id.trim(), marker.trim());
        if host_session_id.trim().is_empty() || plugin_id.is_empty() || marker.is_empty() {
            return Vec::new();
        }
        let Some(want) = canonical_act
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(Self::canonical_act_digest_of)
            .or_else(|| attempted_act.map(str::trim).filter(|v| !v.is_empty()).map(Self::act_digest_of))
        else {
            return Vec::new();
        };
        let mine: Vec<String> = self
            .by_id
            .values()
            .filter(|e| {
                e.plugin_id == plugin_id
                    && e.marker == marker
                    && e.host_session_id.as_deref() == Some(host_session_id)
                    && e.act_digest.as_deref() == Some(want.as_str())
            })
            .map(|e| e.id.clone())
            .collect();
        mine.into_iter().filter(|id| self.mark_observed(id, plugin_id, now)).collect()
    }

    pub fn claimable_for(&self, plugin_id: &str, now: u64) -> Vec<&Escalation> {
        let mut out: Vec<&Escalation> = self
            .by_id
            .values()
            .filter(|e| {
                // `is_claimable` is necessary and — since #539 landed act binding — NO LONGER
                // SUFFICIENT. `claim()` matches on (plugin_id, marker, ACT DIGEST, claimable),
                // and its digest arm reads:
                //
                //     (Some(bound), Some(asked)) => bound == asked,
                //     _ => false,          // None == None is NOT a match
                //
                // so an approval carrying no digest can never be spent, by any act, ever. This
                // listing exists to tell a live member what it can spend; including a
                // permanently unclaimable row would reproduce the exact defect this store's own
                // doc records — `permits_write=true`, unclaimable, "indistinguishable from not
                // approved yet" — on the surface built to end that confusion.
                //
                // #591 and #539 merged 64 minutes apart on 2026-08-24 (a233e27, then 577fbfc).
                // Neither broke alone; the pair did, in the direction where the newer, stricter
                // rule made the older promise false. Which act each approval is bound to is
                // rendered by the caller, so a member can tell WHICH write it authorises rather
                // than assuming any write qualifies.
                //
                // `marker` is deliberately NOT a conjunct here: this is a per-member listing
                // ACROSS markers. Which means a row in this list is spendable only under its
                // own `marker`, and a caller that re-issues the same bytes under a different
                // marker spelling gets a fresh petition, not the claim (measured: 7079b9f6 →
                // 033e052e, 2026-08-31; see `opened_payload`). Render `marker` with every row.
                e.plugin_id == plugin_id && e.act_digest.is_some() && e.is_claimable(now)
            })
            .collect();
        // Newest decision first: with a 600s window the freshest grant is the one a member
        // can still act on. Ties fall back to id so the order is total, not incidental.
        out.sort_by(|a, b| b.decided_at.cmp(&a.decided_at).then_with(|| a.id.cmp(&b.id)));
        out
    }

    pub fn record_invitee_readers(&mut self, id: &str, evidence: &[serde_json::Value]) -> bool {
        match self.by_id.get_mut(id) {
            Some(e) => {
                let pick = |want: &serde_json::Value| -> Vec<String> {
                    evidence
                        .iter()
                        .filter(|r| r.get("mailbox_reader") == Some(want))
                        .filter_map(|r| {
                            r.get("peer").and_then(serde_json::Value::as_str).map(str::to_string)
                        })
                        // Keep only ids actually invited — a flag on a seat nobody asked must
                        // not be able to reduce `absent`.
                        .filter(|p| e.invited_peers.contains(p))
                        .collect()
                };
                e.invited_without_reader = pick(&serde_json::Value::Bool(false));
                e.invited_reader_unknown = pick(&serde_json::Value::Null);
                true
            }
            None => false,
        }
    }

    /// Record how the asker's identity was established (#128). Separate from `open` for the
    /// same reason `invite` is: the proof happens in the handler, which owns the session
    /// registry, and `open`'s existing callers — every one a test with no session to prove
    /// anything by — keep the fail-closed default without a signature change. Returns false
    /// only for an unknown id, which cannot happen from the handler's own flow.
    /// Record which door opened this escalation (#1066). Separate from `open` for the same
    /// reason `record_asker_basis` is: `open` is the pure mint and every test that pins it
    /// still pins it. Each production door calls this before it witnesses the open, so the
    /// chain row is built from the struct and cannot disagree with it.
    pub fn record_opened_via(&mut self, id: &str, via: OpenedVia) -> bool {
        match self.by_id.get_mut(id) {
            Some(e) => {
                e.opened_via = via;
                true
            }
            None => false,
        }
    }

    pub fn record_asker_basis(&mut self, id: &str, basis: crate::arbiter::AskerBasis) -> bool {
        match self.by_id.get_mut(id) {
            Some(e) => {
                e.asker_basis = basis;
                true
            }
            None => false,
        }
    }

    /// Record the seat keys of the session that opened this escalation — `gate_path`,
    /// `host_session_id`, `session_id` (#542). Separate from `open` for the same
    /// reason `record_asker_basis` is: `open` is pure over the store, and resolving
    /// which values are PROVEN (the two session keys) versus merely asserted
    /// (`gate_path`) is the handler layer's knowledge, not this store's.
    ///
    /// Written by the same call that witnesses the open, never by a later sweep —
    /// a background writer could disagree with the chain about which session an
    /// escalation came from, and these fields exist so a reader can ask exactly
    /// that. Returns false for an unknown id rather than synthesising a shell
    /// (`invite` / `record_asker_basis` discipline).
    pub fn record_seat_keys(
        &mut self,
        id: &str,
        gate_path: Option<&str>,
        host_session_id: Option<&str>,
        session_id: Option<&str>,
    ) -> bool {
        match self.by_id.get_mut(id) {
            Some(e) => {
                e.gate_path = gate_path.map(str::to_string).filter(|v| !v.trim().is_empty());
                e.host_session_id =
                    host_session_id.map(str::to_string).filter(|v| !v.trim().is_empty());
                e.session_id = session_id.map(str::to_string).filter(|v| !v.trim().is_empty());
                true
            }
            None => false,
        }
    }

    /// Spend an existing approval for this exact (member, governance file), if one is live.
    ///
    /// This is the retry half of deny-now / decide-out-of-band / retry. The hook calls it on
    /// every governance write; almost always there is nothing to claim and the write is refused,
    /// which is one fast round trip well inside the harness's 5-second budget.
    ///
    /// Matching is on **plugin_id AND marker**, not on plugin_id alone: approving a change to
    /// the gate must not silently authorise a change to `witness.py`. Both are caller-asserted
    /// (HST-005) and that weakness is inherited, not laundered — but at A1 the member could
    /// approve itself outright, so a member lying about `marker` to spend its own approval on a
    /// different file gains nothing it did not already have.
    ///
    /// Consumption is the whole point: an approval authorises the one write that was refused,
    /// not a standing permit.
    /// Marker spellings this member's gate has actually presented. Empty is HONEST, not
    /// permissive: it means no gate has claimed for this member yet, so nothing is known —
    /// which a caller must render as "unknown", never as "your marker is fine".
    pub fn known_gate_markers(&self, plugin_id: &str) -> Vec<String> {
        self.gate_markers
            .get(plugin_id.trim())
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Would an approval against this marker ever be claimable?
    ///
    /// Three-valued on purpose, because "no evidence" and "contradicted by evidence" are
    /// different facts and collapsing them is the defect this whole surface keeps producing:
    ///   `Some(true)`  — a gate has presented exactly this spelling. The join will match.
    ///   `Some(false)` — gates have presented OTHER spellings for this member, and not this
    ///                   one. An approval here is very likely to be unclaimable.
    ///   `None`        — nothing known yet. Say so; do not reassure.
    pub fn marker_is_recognised(&self, plugin_id: &str, marker: &str) -> Option<bool> {
        let known = self.gate_markers.get(plugin_id.trim())?;
        if known.is_empty() {
            return None;
        }
        Some(known.contains(marker.trim()))
    }

    /// The act digest (#539). Exact bytes of the stated act, trimmed only at the ends.
    ///
    /// Trimming is the ONE normalisation, and it is here because leading/trailing whitespace
    /// is invisible on every surface that renders the act — an operator cannot approve a
    /// trailing space differently from its absence, so treating them as different acts would
    /// refuse a re-issue the operator would call identical. Nothing else is normalised: case,
    /// separators, path spelling and argument order are all part of the act, because they are
    /// all part of what was shown.
    /// RESIDUAL, NAMED (legion review, 2026-08-21). "Exact bytes" is true of THIS function and
/// false of the string that reaches it. The claude-code hook's `_attempted_summary` has
/// already normalised the act before the daemon sees it, and three of its branches are lossy,
/// so distinct acts can arrive as one digest:
///
///   1. `f"{tool}: {s[:220]}"` — two commands sharing a 220-char prefix are one act.
///   2. `f"{tool} -> {v[-140:]}"` — two paths sharing a 140-char tail are one act.
///   3. the redaction branches return `"[REDACTED … {len(s)} chars withheld]"`, keyed only on
///      LENGTH — so **any two credential-shaped commands of equal length are interchangeable**.
///
/// (3) is the one worth fixing and the cheapest to collide; the remedy is to append a digest
/// of the withheld string so distinct secrets yield distinct act strings without copying the
/// secret — the same technique this function already is. It is NOT fixed here because
/// `plugins/claude-code/hooks/pre_tool_use.py` is a governed file: changing it is a
/// gate-self-access write requiring an operator escalation, which is the loop this PR is
/// about, one layer out. Filed rather than smuggled.
///
/// None of the three is a regression — before binding, ALL acts under one `(plugin_id,
/// marker)` key were interchangeable (33 measured shapes). The residual narrows that to
/// prefix/suffix/length collisions. But the doc comment, the PR body and the forum post all
/// said "exact bytes of the stated act", and at the layer that decides, that was false.
/// Hash the bytes an act would READ, measured by the daemon from the act itself.
    ///
    /// #1056's remedy was "wire `payload_sha256` through the four shims". This is the same
    /// binding taken one layer down, and it is strictly stronger for the same reason a
    /// measurement beats a declaration everywhere else in this system: a caller-asserted hash
    /// is worth what a self-report is worth, and a shim that forgets to send one — or is
    /// wrong, or is the thing that has gone bad — silently returns the surface to unbound. The
    /// daemon reading the file named in the act depends on nothing the member does.
    ///
    /// It applies to exactly the shape that made #1056 a finding: `cp <source> <governed>`,
    /// 63 of 122 spent approvals. The source must be ABSOLUTE (a relative path is resolved
    /// against a working directory the daemon does not share and must not guess), must be a
    /// regular file, and must be small enough to read. Anything else measures nothing and
    /// binds nothing — an unmeasurable act keeps exactly today's behaviour.
    ///
    /// HONEST LIMIT: this closes the approve-then-swap window, not the instant between the
    /// claim and the member's own `cp`. Nothing but performing the write inside the daemon
    /// closes that, and this is not that change. What it removes is the four-and-a-half
    /// minutes an operator's approval spent pointing at mutable bytes.
    pub fn measured_payload_for_act(act: &str) -> Option<String> {
        // A PATCH-APPLICATION act installs the bytes of its patch file, so those are what it
        // binds (#648, 2026-09-28: codex could not bind an endorsement to `git apply <scratch>/
        // witness-…` because four sibling patches shared the truncated prefix, and the approval
        // bound nothing at all). Checked first: `git -C <dir> apply <patch>` would otherwise
        // read `<dir>` as the copy source, find a directory, and measure nothing.
        if let Some(patch) = Self::patch_file_of_act(act) {
            return Self::sha256_of_regular_file(&patch);
        }
        let toks: Vec<&str> = act.split_whitespace().collect();
        // The destination is what the act WRITES; hashing it would bind the thing being
        // overwritten rather than the thing being installed, which is the opposite record.
        let (&_dest, sources) = toks.split_last()?;
        let src = sources
            .iter()
            .find(|t| t.starts_with('/') && !t.contains(".."))
            .map(std::path::Path::new)?;
        Self::sha256_of_regular_file(src)
    }

/// sha256 of a regular file no larger than `MAX_MEASURED_PAYLOAD_BYTES`, else `None`.
fn sha256_of_regular_file(p: &std::path::Path) -> Option<String> {
    read_regular_file_bounded(p, MAX_MEASURED_PAYLOAD_BYTES)
        .ok()
        .map(|b| sha256_hex(&b))
}

/// The patch file a patch-APPLICATION act installs, when the act names exactly one.
///
/// Recognised, conservatively (a guess here would bind an approval to the wrong bytes):
/// - `git [-C <dir>|-c k=v|--opt]… apply|am [--opt]… <patch>`: exactly one non-option operand;
/// - `patch [--opt]… (-i <patch> | --input=<patch> | < <patch> | <<patch>)`.
/// The act text may carry the gate's `<Tool>: ` prefix, which is skipped. The patch path must
/// be ABSOLUTE with no `..` (the daemon does not share the member's working directory), and an
/// act containing a shell separator (`&&`, `||`, `;`, `|`) is not read at all: which command
/// the patch belongs to would be a guess. Read-only forms (`--check`, `--stat`, `--numstat`,
/// `--summary`) are not applications and yield `None`.
pub fn patch_file_of_act(act: &str) -> Option<std::path::PathBuf> {
    let mut toks: Vec<&str> = act.split_whitespace().collect();
    if toks.first().map(|t| t.ends_with(':')).unwrap_or(false) {
        toks.remove(0);
    }
    if toks.iter().any(|t| matches!(*t, "&&" | "||" | ";" | "|") || t.ends_with(';')) {
        return None;
    }
    let abs = |t: &str| -> Option<std::path::PathBuf> {
        (t.starts_with('/') && !t.contains("..")).then(|| std::path::PathBuf::from(t))
    };
    let first = *toks.first()?;
    if first == "git" {
        let mut i = 1;
        // global options before the subcommand; -C and -c take a value
        while i < toks.len() && toks[i].starts_with('-') {
            i += if matches!(toks[i], "-C" | "-c") { 2 } else { 1 };
        }
        let sub = *toks.get(i)?;
        if sub != "apply" && sub != "am" {
            return None;
        }
        let rest = &toks[i + 1..];
        if rest.iter().any(|t| matches!(*t, "--check" | "--stat" | "--numstat" | "--summary")) {
            return None;
        }
        // Options that take their value as the NEXT token (`-p 2`, `--directory d`): that
        // value is not a patch operand. Without this, `git apply -p 2 /p/x.patch` read as two
        // operands and measured nothing.
        let mut operands: Vec<&str> = Vec::new();
        let mut k = 0;
        while k < rest.len() {
            let t = rest[k];
            if matches!(t, "-p" | "--directory" | "--include" | "--exclude") {
                k += 2;
                continue;
            }
            if !t.starts_with('-') {
                operands.push(t);
            }
            k += 1;
        }
        return match operands.as_slice() {
            [one] => abs(one),
            _ => None,
        };
    }
    if first == "patch" {
        let mut found: Option<&str> = None;
        let mut j = 1;
        while j < toks.len() {
            let t = toks[j];
            let v = if t == "-i" || t == "<" {
                j += 1;
                toks.get(j).copied()
            } else if let Some(v) = t.strip_prefix("--input=") {
                Some(v)
            } else if let Some(v) = t.strip_prefix('<') {
                Some(v)
            } else {
                None
            };
            if let Some(v) = v {
                if found.is_some() {
                    return None; // two inputs named: not one patch
                }
                found = Some(v);
            }
            j += 1;
        }
        return abs(found?);
    }
    None
}

/// THE RULE, IN ONE PLACE: measurement is authoritative wherever it is possible.
///
/// It lives here rather than at the two handler doors because the first cut implemented it
/// twice and got it wrong twice, in the same way — `stated.or_else(|| measured)`, which means
/// the daemon never measures when the caller speaks. That recreated #1056 in full: open with
/// an arbitrary hash H, let the source change, claim repeating H, and the permit spends while
/// the bytes moved. A wired shim was LESS trustworthy than an unwired one, on the path built
/// to secure it (GPT convergence sweep, #1063).
///
/// A caller's assertion is kept as independent evidence and never as a substitute. That is
/// what a self-report is worth: it can corroborate a measurement, and it can disagree with one
/// — which is the interesting case, and is now observable instead of merely promised.
pub fn bind_payload(act: Option<&str>, stated: Option<&str>) -> PayloadBinding {
    let measured = act.and_then(Self::measured_payload_for_act);
    let stated = Self::normalize_payload(stated);
    let stated_but_not_measured = match (&measured, &stated) {
        (Some(m), Some(s)) if m != s => Some(s.clone()),
        _ => None,
    };
    let (sha256, basis) = match (measured, stated) {
        (Some(m), _) => (Some(m), "measured"),
        (None, Some(s)) => (Some(s), "asserted"),
        (None, None) => (None, "unbound"),
    };
    PayloadBinding { sha256, basis, stated_but_not_measured }
}

pub fn normalize_payload(v: Option<&str>) -> Option<String> {
        v.map(str::trim)
            .filter(|h| !h.is_empty())
            .map(|h| h.to_ascii_lowercase())
    }

    pub fn act_digest_of(act: &str) -> String {
        let mut h = Sha256::new();
        h.update(act.trim().as_bytes());
        format!("{:x}", h.finalize())
    }

    pub fn canonical_act_digest_of(act: &str) -> String {
        let mut h = Sha256::new();
        h.update(b"hestia-canonical-act-v1\0");
        h.update(act.trim().as_bytes());
        format!("{:x}", h.finalize())
    }

    /// Spend an approval — now keyed on the ACT, not merely on the rule that refused it.
    ///
    /// `attempted_act` is the caller's statement of what it is about to do, at claim time.
    /// It is digested and compared against the digest bound at open. A caller that states
    /// nothing, or states a different act, gets `None` and must ask again — which is the
    /// behaviour the operator was already promised.
    pub fn claim(
        &mut self,
        plugin_id: &str,
        marker: &str,
        attempted_act: Option<&str>,
        now: u64,
    ) -> Option<Escalation> {
        self.claim_bound(plugin_id, marker, attempted_act, None, Bar::SingleApprover, now)
    }

    /// `claim` with the PAYLOAD the caller is about to write, so an approval rendered for one
    /// set of bytes cannot be spent on another (#1056).
    ///
    /// The asymmetry is deliberate and is what makes this shippable: an escalation that bound
    /// NO payload is claimed exactly as before, by anything matching its act. Only an
    /// escalation that bound one demands a match. So the field ships inert, every existing row
    /// keeps its behaviour, and the binding switches on per-seat as shims begin to send it —
    /// instead of a flag day where every un-wired seat loses its approvals at once.
    ///
    /// `at_least` is the price of the INCOMING act (`price` over its marker, act and resolved
    /// targets). An approval granted under a LOWER bar is not spent for it: the record keeps
    /// its historical bar (it is never repriced), and a stronger ask needs its own, sufficient
    /// authorization (Codex review of #1239, P1-1: a weak approval for an act whose summary cut
    /// the sovereign filename out must not be spendable once the target names it).
    pub fn claim_bound(
        &mut self,
        plugin_id: &str,
        marker: &str,
        attempted_act: Option<&str>,
        attempted_payload: Option<&str>,
        at_least: Bar,
        now: u64,
    ) -> Option<Escalation> {
        self.claim_bound_with_digest(
            plugin_id, "", marker, attempted_act, None, attempted_payload, at_least, now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn claim_bound_with_digest(
        &mut self,
        plugin_id: &str,
        tool_name: &str,
        marker: &str,
        attempted_act: Option<&str>,
        canonical_act: Option<&str>,
        attempted_payload: Option<&str>,
        at_least: Bar,
        now: u64,
    ) -> Option<Escalation> {
        let plugin_id = plugin_id.trim();
        let marker = marker.trim();
        if plugin_id.is_empty() || marker.is_empty() {
            return None;
        }
        // LEARN THE SPELLING, whether or not an approval is found. A gate reaching this call
        // has just matched one of its own rules, so this string is the authoritative join key
        // for this member — and the failure case (no approval yet) is precisely when a member
        // is about to file one and needs to know it.
        self.gate_markers
            .entry(plugin_id.to_string())
            .or_default()
            .insert(marker.to_string());
        // Oldest claimable first, so a member that somehow holds two approvals spends the one
        // closest to expiring rather than stranding it. The canonical request wins when present;
        // legacy display-act claims still have to arrive under the approved tool.
        let want_digest = canonical_act
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(Self::canonical_act_digest_of)
            .or_else(|| attempted_act.map(str::trim).filter(|v| !v.is_empty()).map(Self::act_digest_of));
        let want_payload = Self::normalize_payload(attempted_payload);
        let mut ids: Vec<(u64, String)> = self
            .by_id
            .values()
            .filter(|e| {
                // (plugin_id, marker, ACT DIGEST, claimable) — #539. Both sides must carry a
                // digest and they must be equal: `None == None` is NOT a match, because an
                // approval that named no act cannot authorise this one.
                e.plugin_id == plugin_id
                    && (tool_name.is_empty() || e.tool_name == tool_name)
                    && e.marker == marker
                    && match (&e.act_digest, &want_digest) {
                        (Some(bound), Some(asked)) => bound == asked,
                        _ => false,
                    }
                    // A BOUND payload must be presented again; an unbound one demands
                    // nothing. `None` on the escalation is the pre-wiring row, and refusing
                    // it here would revoke every approval in flight the moment this landed.
                    && match (&e.payload_sha256, &want_payload) {
                        (Some(bound), Some(asked)) => bound == asked,
                        (Some(_), None) => false,
                        (None, _) => true,
                    }
                    // The incoming act's price must not exceed the bar this approval met.
                    && e.bar >= at_least
                    && e.is_claimable(now)
            })
            .map(|e| (e.opened_at, e.id.clone()))
            .collect();
        ids.sort();
        let id = ids.first()?.1.clone();
        let esc = self.by_id.get_mut(&id)?;
        esc.consumed_at = Some(now);
        Some(esc.clone())
    }

    /// A claimable approval for THIS act (same member, marker, act digest, payload rule) that was
    /// granted under a bar BELOW the incoming act's price — so `claim_bound` refused to spend it.
    /// Named so the refusal can say why, instead of reading as "no approval found".
    pub fn approved_below_bar(
        &self,
        plugin_id: &str,
        marker: &str,
        attempted_act: Option<&str>,
        attempted_payload: Option<&str>,
        at_least: Bar,
        now: u64,
    ) -> Option<&Escalation> {
        let want_digest = attempted_act
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(Self::act_digest_of)?;
        let want_payload = Self::normalize_payload(attempted_payload);
        self.by_id
            .values()
            .filter(|e| {
                e.plugin_id == plugin_id.trim()
                    && e.marker == marker.trim()
                    && e.act_digest.as_deref() == Some(want_digest.as_str())
                    && match (&e.payload_sha256, &want_payload) {
                        (Some(bound), Some(asked)) => bound == asked,
                        (Some(_), None) => false,
                        (None, _) => true,
                    }
                    && e.bar < at_least
                    && e.is_claimable(now)
            })
            .min_by(|a, b| a.opened_at.cmp(&b.opened_at).then_with(|| a.id.cmp(&b.id)))
    }

    /// An approval for THIS act (same member, marker, act digest, payload rule) that was granted,
    /// never spent, and can no longer be claimed by ANY session: the one a late re-issue would
    /// have claimed. "No longer" is `claim_finally_closed_at`, not the ruling-anchored window: a
    /// never-observed grant stays revivable by its asker until the outer cap, and in between the
    /// caller gets the ordinary refusal rather than a false "it can no longer be spent" (#1785).
    ///
    /// #1771: the operator approved, the asker was idle, and the byte-identical re-issue arrived
    /// after the window. It got the ordinary refusal, which said nothing about an approval having
    /// existed, so the member could not tell "never approved" from "approved and lapsed". Named
    /// so the refusal can say which, and when. Returns the escalation and the instant its window
    /// closed; the most recently decided one if there are several.
    pub fn approval_lapsed(
        &self,
        plugin_id: &str,
        marker: &str,
        attempted_act: Option<&str>,
        attempted_payload: Option<&str>,
        now: u64,
    ) -> Option<(&Escalation, u64)> {
        let want_digest = attempted_act
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(Self::act_digest_of)?;
        let want_payload = Self::normalize_payload(attempted_payload);
        self.by_id
            .values()
            .filter(|e| {
                e.plugin_id == plugin_id.trim()
                    && e.marker == marker.trim()
                    && e.act_digest.as_deref() == Some(want_digest.as_str())
                    && match (&e.payload_sha256, &want_payload) {
                        (Some(bound), Some(asked)) => bound == asked,
                        (Some(_), None) => false,
                        (None, _) => true,
                    }
                    && e.status == Status::Approved
                    && e.bar_met()
                    && e.consumed_at.is_none()
                    && now >= e.claim_finally_closed_at()
            })
            .max_by(|a, b| a.decided_at.cmp(&b.decided_at).then_with(|| a.id.cmp(&b.id)))
            .map(|e| (e, e.claim_finally_closed_at()))
    }

    /// A claimable approval for THIS act whose bound payload is not the one being presented.
    ///
    /// Without this, a substituted payload is indistinguishable from no approval at all, and
    /// the member's only reading of "no approval found" is "ask again" — which mints a second
    /// petition for a human to rule on and teaches nobody anything. A refusal owes the way
    /// forward, and here the way forward is knowing that the bytes moved.
    ///
    /// Returns the escalation and the hash it bound, for a refusal that can name both sides.
    pub fn payload_drift(
        &self,
        plugin_id: &str,
        marker: &str,
        attempted_act: Option<&str>,
        attempted_payload: Option<&str>,
        now: u64,
    ) -> Option<(&Escalation, String)> {
        let want_digest = attempted_act
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(Self::act_digest_of)?;
        let want_payload = Self::normalize_payload(attempted_payload);
        self.by_id
            .values()
            .filter(|e| {
                e.plugin_id == plugin_id.trim()
                    && e.marker == marker.trim()
                    && e.act_digest.as_deref() == Some(want_digest.as_str())
                    && e.is_claimable(now)
            })
            .find_map(|e| {
                let bound: &String = e.payload_sha256.as_ref()?;
                let asked: Option<&String> = want_payload.as_ref();
                if asked == Some(bound) {
                    None
                } else {
                    Some((e, bound.clone()))
                }
            })
    }

    /// The poll the hook calls. An unknown id answers `Expired` rather than an error, because
    /// the caller's only safe reading of "I do not know" is "no".
    pub fn status_of(&self, id: &str, now: u64) -> Status {
        self.by_id
            .get(id)
            .map(|e| e.status_at(now))
            .unwrap_or(Status::Expired)
    }

    /// Remember what was done for a request key (#1166). Last write wins; the oldest key is
    /// evicted once the map passes `REQUEST_KEY_CAP`.
    pub fn record_request_key(&mut self, key: &str, rec: RequestKeyRecord) {
        if !valid_request_key(key) {
            return;
        }
        self.request_keys.insert(key.to_string(), rec);
        if self.request_keys.len() > REQUEST_KEY_CAP {
            if let Some(oldest) = self
                .request_keys
                .iter()
                .min_by_key(|(_, r)| r.at)
                .map(|(k, _)| k.clone())
            {
                self.request_keys.remove(&oldest);
            }
        }
    }

    /// The last outcome recorded for a key. READ-ONLY: never observes, never arms a fuse.
    pub fn request_key(&self, key: &str) -> Option<&RequestKeyRecord> {
        self.request_keys.get(key)
    }

    #[cfg(test)]
    pub(crate) fn clone_for_test(&self) -> EscalationStore {
        EscalationStore {
            request_keys: self.request_keys.clone(),
            begins_seen: self.begins_seen.clone(),
            booted_at: self.booted_at,
            begins_evicted_hwm: self.begins_evicted_hwm,
            fenced: self.fenced.clone(),
            ..Default::default()
        }
    }

    /// Record that a tool invocation reached `hestia_begin_action` (execution evidence).
    pub fn record_begin(&mut self, correlation_key: &str, now: u64) {
        if !valid_correlation_key(correlation_key) {
            return;
        }
        self.begins_seen.insert(correlation_key.to_string(), now);
        if self.begins_seen.len() > BEGINS_SEEN_CAP {
            if let Some((oldest, t)) = self.begins_seen.iter().min_by_key(|(_, t)| **t)
                .map(|(k, t)| (k.clone(), *t))
            {
                self.begins_seen.remove(&oldest);
                self.begins_evicted_hwm = self.begins_evicted_hwm.max(t);
            }
        }
    }

    /// Has this invocation reached begin_action at or after `since`?
    pub fn begin_seen_since(&self, correlation_key: &str, since: u64) -> bool {
        self.begins_seen.get(correlation_key).is_some_and(|t| *t >= since)
    }

    /// The reclaim that superseded this invocation, if any: (fenced_at, escalation_id).
    pub fn fenced_by(&self, correlation_key: &str) -> Option<&(u64, String)> {
        self.fenced.get(correlation_key)
    }

    /// Lift a fence this reclaim wrote, only if it is still that reclaim's (append failed).
    pub fn unfence(&mut self, correlation_key: &str, escalation_id: &str) {
        if self.fenced.get(correlation_key).is_some_and(|(_, e)| e == escalation_id) {
            self.fenced.remove(correlation_key);
        }
    }

    /// Fence a superseded invocation. Returns false -- and fences nothing -- when the table is
    /// full of fences still inside their TTL: the caller must then REFUSE the reclaim, because
    /// granting it without a fence is exactly the race the fence exists to close.
    pub fn fence(&mut self, correlation_key: &str, escalation_id: &str, now: u64) -> bool {
        if !valid_correlation_key(correlation_key) {
            return false;
        }
        if self.fenced.len() >= FENCE_CAP && !self.fenced.contains_key(correlation_key) {
            let expired: Option<String> = self.fenced.iter()
                .filter(|(_, (t, _))| now.saturating_sub(*t) > FENCE_TTL_SECS)
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| k.clone());
            match expired {
                Some(k) => { self.fenced.remove(&k); }
                None => return false,
            }
        }
        self.fenced.insert(correlation_key.to_string(), (now, escalation_id.to_string()));
        true
    }

    /// May THIS retry be answered with the permit its request already spent? (#774, #1169)
    ///
    /// A reclaim is recovery of ONE lost answer, never repeat authority. Command equality
    /// cannot prove a transport failure (GPT review of #1169): an identical command after a
    /// delivered, executed permit must NOT inherit it. So the evidence is the daemon's own --
    /// whether the claimed invocation ever reached `hestia_begin_action`, which every gate
    /// reaches for a permitted write before the tool runs -- and never anything the agent
    /// asserts. Every conjunct must hold; the error names the first that fails:
    ///   - the key's record is a spend (`claimed`), not an open, and not already reclaimed;
    ///   - the claim happened in THIS daemon's lifetime (its begin evidence is held here);
    ///   - within `RECLAIM_WINDOW_SECS` of that claim;
    ///   - same member, marker, act digest, bound payload, and proven host session;
    ///   - the claim recorded its invocation, and the retry names a DIFFERENT invocation;
    ///   - the claimed invocation has NO begin_action since the claim (it never executed).
    #[allow(clippy::too_many_arguments)]
    pub fn reclaimable(
        &self,
        key: &str,
        plugin_id: &str,
        marker: &str,
        attempted_act: Option<&str>,
        attempted_payload: Option<&str>,
        proven_host_session_id: Option<&str>,
        invocation_key: Option<&str>,
        at_least: Bar,
        now: u64,
    ) -> Result<RequestKeyRecord, &'static str> {
        self.reclaimable_with_act_digest(key, plugin_id, marker, attempted_act, None,
            attempted_payload, proven_host_session_id, invocation_key, at_least, now)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn reclaimable_with_act_digest(
        &self,
        key: &str,
        plugin_id: &str,
        marker: &str,
        attempted_act: Option<&str>,
        canonical_act: Option<&str>,
        attempted_payload: Option<&str>,
        proven_host_session_id: Option<&str>,
        invocation_key: Option<&str>,
        at_least: Bar,
        now: u64,
    ) -> Result<RequestKeyRecord, &'static str> {
        let rec = self.request_keys.get(key).ok_or("no record for this request key")?;
        match rec.outcome.as_str() {
            "claimed" => {}
            "reclaimed" => return Err("this claim was already reclaimed once"),
            _ => return Err("this request key's last outcome was not a spend"),
        }
        if rec.at < self.booted_at {
            return Err("the daemon restarted since that claim, so its execution evidence is not held here");
        }
        if self.begins_evicted_hwm >= rec.at {
            return Err("begin evidence at or after that claim was evicted under pressure, so execution cannot be ruled out");
        }
        if now.saturating_sub(rec.at) > RECLAIM_WINDOW_SECS {
            return Err("past the reclaim window of the first claim");
        }
        if rec.plugin_id != plugin_id.trim() || rec.marker != marker.trim() {
            return Err("different member or marker");
        }
        let asked = canonical_act
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(Self::canonical_act_digest_of)
            .or_else(|| attempted_act.map(str::trim).filter(|v| !v.is_empty())
                .map(Self::act_digest_of))
            .ok_or("the retry names no act")?;
        if rec.act_digest.as_deref() != Some(asked.as_str()) {
            return Err("different act");
        }
        if let Some(bound) = &rec.payload_sha256 {
            if Self::normalize_payload(attempted_payload).as_deref() != Some(bound.as_str()) {
                return Err("different or absent payload");
            }
        }
        if let Some(sess) = &rec.host_session_id {
            if proven_host_session_id != Some(sess.as_str()) {
                return Err("different or unproven host session");
            }
        }
        let original = rec.invocation_key.as_deref().ok_or("the claim recorded no invocation")?;
        let retry = invocation_key.ok_or("the retry names no invocation")?;
        if retry == original {
            return Err("the same invocation retried: its permit was already delivered to it");
        }
        if !rec.supersession_hard_stop {
            return Err("the claimed invocation's seat did not declare that it hard-stops a superseded invocation (supersession: hard_stop), so a fence could not be relied on to stop it");
        }
        if self.fenced.contains_key(retry) {
            return Err("the retrying invocation is itself fenced by an earlier reclaim");
        }
        if self.begin_seen_since(original, rec.at) {
            return Err("the claimed invocation reached execution (begin_action seen): its permit was delivered");
        }
        // Fail closed when the spent row is gone: its bar cannot be read, so it can be shown to
        // cover only the everyday bar every approval meets, never a stronger ask.
        let covers = match self.by_id.get(&rec.escalation_id) {
            Some(e) => e.bar >= at_least,
            None => at_least == Bar::SingleApprover,
        };
        if !covers {
            return Err("the retry prices above the bar the spent approval was granted under (its resolved targets reach a stronger bar): a stronger ask needs its own approval");
        }
        Ok(rec.clone())
    }

    pub fn get(&self, id: &str) -> Option<&Escalation> {
        self.by_id.get(id)
    }

    pub fn decide(
        &mut self,
        id: &str,
        approve: bool,
        decided_by: &str,
        decided_role: &str,
        via: Channel,
        independence: Option<crate::arbiter::Independence>,
        reason: Option<&str>,
        now: u64,
    ) -> Result<Escalation, DecideError> {
        // A filler cannot rule. Checked FIRST, before the row is even looked up, so a
        // refused invocation leaves the store bit-identical (O: the preflight dominates
        // every side effect). Deny included: a deny `decided_via: invoked` would be a
        // ruling in the record, and the lean path records answers, not verdicts.
        if via == Channel::Invoked {
            return Err(DecideError::InvokedCannotRule);
        }
        // An anonymous approval in a record whose entire purpose is attribution is worse than
        // no record. Latent today (both channels hardcode a decider) and it must not become
        // reachable when the CLI lands. kimi-code, PR #114 review.
        if decided_by.trim().is_empty() {
            return Err(DecideError::AnonymousDecider);
        }
        let esc = self.by_id.get_mut(id).ok_or(DecideError::Unknown)?;
        match esc.status_at(now) {
            Status::Expired => return Err(DecideError::Expired),
            s @ (Status::Approved | Status::Denied) => {
                return Err(DecideError::AlreadyDecided(s))
            }
            Status::Pending => {}
        }
        esc.status = if approve { Status::Approved } else { Status::Denied };
        esc.decided_at = Some(now);
        esc.decided_by = Some(decided_by.trim().to_string());
        esc.decided_role = Some(decided_role.trim().to_string()).filter(|r| !r.is_empty());
        esc.decided_via = Some(via);
        esc.independence = independence;
        esc.reason = reason.map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
        // The decider's own factor, always recorded — the bar is evaluated against the SET,
        // and a decision is evidence first, a verdict second.
        esc.factors.push(Factor {
            channel: via,
            by: decided_by.trim().to_string(),
            role: esc.decided_role.clone(),
            independence,
            // A decision is concurrence with itself, for the operator's channels. Dissent is
            // a PEER verb, and the decision's own rationale already lives on `reason`.
            //
            // BUT A PEER CAN NOW BE THE DECIDER (#1578, `peer_answer`), and its factor rides
            // `Channel::PeerMember`, which `peer_participation()` counts. Hardcoded `false`
            // published a peer's DENY as `concurred` (#1633). Measured three times on
            // 2026-11-21: codex dissented, claude-code peer-ruled deny, and the record read
            // `concurred: 1, dissented: 1`, a split where both peers refused. A peer's ruling
            // is its stance, so a peer deny is a dissent and a peer approval a concurrence.
            dissent: via == Channel::PeerMember && !approve,
            argument: None,
            invocation: None,
            post_claim: false,
            post_decision: false,
            at: now,
        });
        Ok(esc.clone())
    }

    /// Undo a decision, restoring the exact pre-decision row. Exists for ONE
    /// caller pattern (revised #480 review, defect 2): the decision surfaces
    /// apply `decide` and then witness, because the witness payload is built
    /// from the post-decision record — and if the `gate_escalation_decided`
    /// append fails, the ruling must NOT become final. An applied-but-unwitnessed
    /// decision has no ruling hash, no projector source, and no representable
    /// disposition obligation: finality without its terminal witness. So the
    /// caller clones the row before `decide` and hands it back here on append
    /// failure. Not a general undo — nothing else may call this.
    pub fn undo_decide(&mut self, prior: Escalation) {
        self.by_id.insert(prior.id.clone(), prior);
    }

    /// Restore the exact pre-corroboration row when the factor's witness append fails.
    /// The caller holds the state lock across mutation, append, and rollback, so no reader
    /// or decider can observe the unwitnessed factor in between.
    pub fn undo_corroborate(&mut self, prior: Escalation) {
        self.by_id.insert(prior.id.clone(), prior);
    }

    /// Add a peer's evidence to an escalation without deciding it.
    ///
    /// This is the accumulation half of the constellation model: approval is not a boolean
    /// from whichever channel answered first. A peer co-signs here (NOT-SAME, enforced by the
    /// caller the same way arbitration enforces it), the operator decides later, and `bar_met`
    /// evaluates the whole set. A corroboration is NOT a decision: it permits nothing by
    /// itself, and it is witnessed separately, so it cannot be laundered into a ruling.
    ///
    /// WHAT CLOSES THIS DOOR IS EXPIRY, NOT THE RULING. `status_at` reaches `Expired` from
    /// `Pending` ALONE, so the guard below is unreachable on a decided row: an approved or
    /// denied escalation takes factors FOREVER, and only a lapsed-undecided one refuses.
    /// A late factor still cannot dress up a ruling — `bar_met` is unmoved by it (see
    /// `a_late_factor_cannot_move_the_bar_on_the_surface_where_it_could`) — so the protection
    /// the deleted sentence claimed comes from the PREDICATE, not from refusing the peer.
    /// A factor created after the ruling is explicitly `post_decision`; one created after
    /// `consumed_at` is also `post_claim`. Retrospective review and spent-permit commentary
    /// therefore remain distinct from evidence that informed the original decision.
    ///
    /// The deleted sentence said the opposite ("it freezes the moment a decision lands").
    /// It outlived the 2026-08-06 cutover by 25 days and was filed twice (#510, and codex's
    /// review-4732) before this fix. Between those filings a seat re-derived the false
    /// version as fact 102 minutes after the corroboration landed, holding the correct rule
    /// in its own notes at the time. That is why the correction belongs HERE and in the tool
    /// description: a stale line two lines above the code beats a correct note anywhere
    /// else, because this is where the next reader stands.
    pub fn corroborate(
        &mut self,
        id: &str,
        by: &str,
        role: &str,
        independence: Option<crate::arbiter::Independence>,
        dissent: bool,
        argument: Option<&str>,
        now: u64,
    ) -> Result<Escalation, DecideError> {
        self.corroborate_with_channel(id, by, role, independence, dissent, argument, now, Channel::PeerMember)
    }

    /// Preserve the asker's own statement without manufacturing a peer factor (#935).
    pub fn corroborate_self(
        &mut self,
        id: &str,
        by: &str,
        role: &str,
        dissent: bool,
        argument: Option<&str>,
        now: u64,
    ) -> Result<Escalation, DecideError> {
        // Bounded and de-duplicated BEFORE any mutation, so a refused repeat leaves neither a
        // factor nor a chain row. Compared on the trimmed argument, which is what is stored.
        if let Some(esc) = self.by_id.get(id) {
            let wanted = argument.map(str::trim).filter(|a| !a.is_empty());
            let mut held = 0usize;
            for f in esc.factors.iter().filter(|f| f.channel == Channel::SelfEvidence) {
                if f.dissent == dissent && f.argument.as_deref() == wanted {
                    return Err(DecideError::SelfEvidenceRepeated);
                }
                held += 1;
            }
            if held >= SELF_EVIDENCE_MAX {
                return Err(DecideError::SelfEvidenceLimit);
            }
        }
        self.corroborate_with_channel(id, by, role, None, dissent, argument, now, Channel::SelfEvidence)
    }

    fn corroborate_with_channel(
        &mut self,
        id: &str,
        by: &str,
        role: &str,
        independence: Option<crate::arbiter::Independence>,
        // A peer that looked and DISAGREED. Recorded, surfaced, and never a veto — dp's
        // ruling makes dissent evidence for review rather than a brake on the sovereign.
        dissent: bool,
        // The peer's stated argument, verbatim. The CALLER decides whether it is required
        // (the MCP door requires it for dissent); the store records what it is handed.
        argument: Option<&str>,
        now: u64,
        channel: Channel,
    ) -> Result<Escalation, DecideError> {
        if by.trim().is_empty() {
            return Err(DecideError::AnonymousDecider);
        }
        let esc = self.by_id.get_mut(id).ok_or(DecideError::Unknown)?;
        // PARTICIPATION MAY LAND AFTER THE DECISION. Under blocker semantics, refusing a
        // decided escalation was right: a late factor could have flipped an outcome. Under
        // invitation semantics it is wrong, and kimi's decision-of-record says so directly
        // — the sovereign has already ruled, nothing here can reopen it, and a peer that
        // looked afterwards is exactly the feedback the invitation was issued to collect.
        //
        // Expired still refuses. That is not a decision the peer is commenting on; it is a
        // record whose window closed, and a factor arriving after it would attach evidence
        // to something the hook already denied for a different reason.
        if esc.status_at(now) == Status::Expired {
            return Err(DecideError::Expired);
        }
        esc.factors.push(Factor {
            channel,
            by: by.trim().to_string(),
            role: Some(role.trim().to_string()).filter(|r| !r.is_empty()),
            independence,
            dissent,
            argument: argument
                .map(|a| a.trim().to_string())
                .filter(|a| !a.is_empty()),
            invocation: None,
            post_claim: esc.consumed_at.is_some(),
            post_decision: esc.decided_at.is_some(),
            at: now,
        });
        Ok(esc.clone())
    }

    /// Attach a role-bound reasoner's answer to an escalation as an INVOKED factor — the
    /// lean path's one write into this store, and the only producer of `Channel::Invoked`.
    ///
    /// What it is not: a decision (`decide` refuses the channel), a peer corroboration (a
    /// filler is not a NOT-SAME member; it is the plane's own custodial act and
    /// `peer_participation` keeps it out of the peer counts), or a way to move `bar_met` on
    /// any surface (pinned by `an_invoked_factor_alone_never_clears_single_approver`, the
    /// load-bearing arm, and its two-bar sibling).
    ///
    /// What it insists on, and refuses without: a named filler (`by` — the durable
    /// custodial LCT, never per act), a computed `independence` (NOT an `Option`: the plane
    /// knows exactly who it invoked, and "not computed" here is a bug, not a state), and
    /// full `Invocation` provenance. A refused-intent answer is the CALLER's refusal; this
    /// store never sees it, which is the point — an intent that reaches here has already
    /// been executed somewhere, and nothing below can un-execute it.
    ///
    /// Lands on pending AND decided rows, like `corroborate`, for the same reason: a
    /// classification that arrives after the ruling is inert on the bar and still worth
    /// having on the record. Expired refuses.
    #[allow(clippy::too_many_arguments)] // the same shape as `decide`/`corroborate`, on purpose
    pub fn attach_invoked(
        &mut self,
        id: &str,
        by: &str,
        role: &str,
        independence: crate::arbiter::Independence,
        dissent: bool,
        argument: Option<&str>,
        invocation: Invocation,
        now: u64,
    ) -> Result<Escalation, DecideError> {
        if by.trim().is_empty() {
            return Err(DecideError::AnonymousDecider);
        }
        if invocation.backend.trim().is_empty()
            || invocation.model.trim().is_empty()
            || invocation.prompt_digest.trim().is_empty()
        {
            return Err(DecideError::InvokedWithoutProvenance);
        }
        let esc = self.by_id.get_mut(id).ok_or(DecideError::Unknown)?;
        if esc.status_at(now) == Status::Expired {
            return Err(DecideError::Expired);
        }
        esc.factors.push(Factor {
            channel: Channel::Invoked,
            by: by.trim().to_string(),
            role: Some(role.trim().to_string()).filter(|r| !r.is_empty()),
            independence: Some(independence),
            dissent,
            argument: argument
                .map(|a| a.trim().to_string())
                .filter(|a| !a.is_empty()),
            invocation: Some(Invocation {
                backend: invocation.backend.trim().to_string(),
                model: invocation.model.trim().to_string(),
                prompt_digest: invocation.prompt_digest.trim().to_string(),
            }),
            post_claim: false,
            post_decision: esc.decided_at.is_some(),
            at: now,
        });
        Ok(esc.clone())
    }

    /// Everything a human needs to decide, live as of `now`, oldest first so the one about to
    /// expire is at the top.
    /// Every escalation the store still holds, for a projection that must re-derive from
    /// ROWS rather than from the chain. Reaping bounds it (#867: a later `open()` reaps, not
    /// only a restart), and nothing claimable is lost by that bound: the claim horizon is far
    /// shorter than the reap window, so a row old enough to be gone authorises nothing.
    pub fn rows(&self) -> impl Iterator<Item = &Escalation> {
        self.by_id.values()
    }

    pub fn pending(&self, now: u64) -> Vec<&Escalation> {
        let mut v: Vec<&Escalation> = self
            .by_id
            .values()
            .filter(|e| e.status_at(now) == Status::Pending)
            .collect();
        v.sort_by_key(|e| (e.opened_at, e.id.clone()));
        v
    }

    /// Live-store rows whose undecided TTL or approved-but-unclaimed claim window
    /// has closed without a recorded lapse (#539). Bounded by construction: open
    /// rows are few and reaped, so this never scans history. The marker set and
    /// replayed expiry entries exclude rows already witnessed.
    pub fn newly_lapsed(&self, now: u64) -> Vec<Escalation> {
        self.by_id
            .values()
            .filter(|e| {
                let undecided = e.stored_status() == Status::Pending
                    && e.status_at(now) == Status::Expired;
                let approved_unclaimed = e.stored_status() == Status::Approved
                    && e.consumed_at.is_none()
                    && e.claim_window_secs_remaining(now) == Some(0);
                (undecided || approved_unclaimed) && !self.lapse_recorded.contains(&e.id)
            })
            .cloned()
            .collect()
    }

    /// Mark a lapse as witnessed. Called only AFTER the `gate_escalation_expired`
    /// append succeeded — a failed append leaves the row eligible so the next
    /// pass retries, and a recorded one never appends twice.
    pub fn mark_lapse_recorded(&mut self, id: &str) {
        self.lapse_recorded.insert(id.to_string());
    }

    /// Drop entries that have been terminal for a while. Purely housekeeping: it can never
    /// change an answer, because `status_at` already treats a missing id and an expired id the
    /// same way.
    pub fn reap(&mut self, now: u64, keep_secs: u64) -> usize {
        let before = self.by_id.len();
        self.by_id
            .retain(|_, e| e.status_at(now) == Status::Pending || now < e.expires_at + keep_secs);
        // The lapse markers name rows; a reaped row's marker is dead weight, and
        // an unbounded set would grow with daemon uptime for no reader.
        self.lapse_recorded.retain(|id| self.by_id.contains_key(id));
        before - self.by_id.len()
    }

    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: u64 = 1_800_000_000;

    /// One-gate stage C: the common gate every seat delegates to is priced like the enforcement
    /// path it replaced, wherever its marker names it (the installed copy's marker is its
    /// basename). Control: the law renderer stays single-approver.
    #[test]
    fn the_common_gate_is_priced_like_the_enforcement_path() {
        assert_eq!(bar_for("hestia_single_gate.py"), Bar::SovereignPlusPeer);
        assert_eq!(bar_for("pre_tool_use.py"), Bar::SovereignPlusPeer);
        assert_eq!(bar_for("law_inject.py"), Bar::SingleApprover);
        // One list: every sovereign file is priced sovereign by `bar_for` itself.
        for f in SOVEREIGN_FILES {
            assert_eq!(bar_for(f), Bar::SovereignPlusPeer, "{f}");
        }
    }

    fn open_act(marker: &str, act: &str) -> Escalation {
        let mut s = EscalationStore::default();
        s.open("codex", "role:constellation:member", "Edit", marker, Some(act), None, None, T0, 120)
            .expect("open")
    }

    /// One-gate stage C governance fix. The shared closure matches DIRECTORIES before filenames,
    /// so a write to the mechanism under plugins/_shared reaches the bar as marker
    /// "plugins/_shared" (stage A's escalation 9c433571 recorded exactly that) and was priced
    /// single-approver. The bar is now the highest over every marker the act reaches.
    #[test]
    fn a_mechanism_write_via_a_shared_path_prices_sovereign() {
        let e = open_act("plugins/_shared",
                         "/w/hestia/plugins/_shared/hestia_gate_mechanism.py");
        assert_eq!(e.bar, Bar::SovereignPlusPeer);
        assert_eq!(e.matched_markers, vec!["plugins/_shared".to_string(),
                                           "hestia_gate_mechanism.py".to_string()]);
        // The same through every act shape the gate sends: a shell command, an apply_patch
        // body (JSON-escaped newlines), and the common gate's installed copy.
        for act in [
            "sed -i s/a/b/ plugins/_shared/hestia_gate_mechanism.py",
            r#"{"input": "*** Begin Patch\n*** Update File: /w/plugins/_shared/hestia_single_gate.py\n+x"}"#,
            "cp /tmp/p/x.py \"/w/plugins/kimi/hooks/pre_tool_use.py\"",
        ] {
            let e = open_act("plugins/_shared", act);
            assert_eq!(e.bar, Bar::SovereignPlusPeer, "{act}");
            assert!(e.matched_markers.len() == 2, "{act}: {:?}", e.matched_markers);
        }
    }

    #[test]
    fn a_non_sovereign_shared_file_stays_single_approver() {
        let e = open_act("plugins/_shared", "/w/hestia/plugins/_shared/hestia_gate_core.py");
        assert_eq!(e.bar, Bar::SingleApprover);
        assert_eq!(e.matched_markers, vec!["plugins/_shared".to_string()]);
        // A name that merely CONTAINS a sovereign basename is not one.
        let e = open_act("plugins/_shared", "/w/plugins/_shared/not_witness.py.bak");
        assert_eq!(e.bar, Bar::SingleApprover);
        // And a directory marker for hooks prices by the file it names.
        let e = open_act("plugins/*/hooks", "/w/plugins/claude-code/hooks/law_inject.py");
        assert_eq!(e.bar, Bar::SingleApprover);
    }

    /// Align upward: every member's gate entry is priced like every other's, wherever its install
    /// declaration puts it and whatever its harness names it. Tested through `open`, with the
    /// marker the closure actually reports (the installed hooks dir, or the repo hooks pattern).
    #[test]
    fn every_member_gate_entry_prices_sovereign_at_its_declared_locations() {
        for e in MEMBER_GATE_ENTRIES {
            let base = e.entry.rsplit('/').next().unwrap();
            let dest = e.dest.trim_start_matches("~/");
            for (marker, act) in [
                (dest.to_string(), format!("/home/u/{dest}/{base}")),
                (dest.to_string(), format!("touch /home/u/{dest}/{base}")),
                (dest.to_string(), format!("echo x > ~/{dest}/{base}")),
                ("plugins/*/hooks".to_string(), format!("/w/hestia/plugins/{}/{}", e.plugin, e.entry)),
                (base.to_string(), format!("/w/hestia/hooks-gt/{}/{}", e.plugin, e.entry)),
            ] {
                let opened = open_act(&marker, &act);
                assert_eq!(opened.bar, Bar::SovereignPlusPeer, "{}: {marker} / {act}", e.plugin);
            }
        }
        // The member whose entry is not in SOVEREIGN_FILES, by its qualified marker.
        let e = open_act(".gemini/hestia-plugins/gemini/hooks",
                         "/home/u/.gemini/hestia-plugins/gemini/hooks/before_tool.py");
        assert_eq!(e.matched_markers, vec![
            ".gemini/hestia-plugins/gemini/hooks".to_string(),
            ".gemini/hestia-plugins/gemini/hooks/before_tool.py".to_string()]);
    }

    /// A registered gate entry no declaration covers (a legacy install the harness actually runs)
    /// escalates under the registered-entry marker and is priced two-factor, whatever its
    /// directory marker or act text say. Control: the same act under the directory marker alone.
    #[test]
    fn a_registered_gate_entry_prices_sovereign_like_a_declared_one() {
        assert_eq!(bar_for(REGISTERED_GATE_ENTRY_MARKER), Bar::SovereignPlusPeer);
        assert_eq!(bar_for(&format!(" {REGISTERED_GATE_ENTRY_MARKER} ")), Bar::SovereignPlusPeer);
        let act = "/home/u/.hestia/members/gemini/entry_gate.py";
        assert_eq!(open_act(REGISTERED_GATE_ENTRY_MARKER, act).bar, Bar::SovereignPlusPeer);
        assert_eq!(open_act("home/u/.hestia/members/gemini", act).bar, Bar::SingleApprover);
        // Not a prefix or substring rule: a look-alike marker is not promoted.
        assert_eq!(bar_for("registered-gate-entry-not"), Bar::SingleApprover);
        assert_eq!(bar_for("x/registered-gate-entry"), Bar::SingleApprover);
    }

    /// The derivation is location-qualified: a file merely NAMED like a member's entry, outside
    /// every declared location, is not promoted — neither as the closure's marker nor in the act
    /// text (the exact-name act-text rule covers `SOVEREIGN_FILES` only). Pre-existing names
    /// keep their name-anywhere pricing (the backstop is unchanged).
    #[test]
    fn an_entry_named_file_outside_every_declared_location_is_not_promoted() {
        let base = "before_tool.py";
        assert_eq!(bar_for(base), Bar::SingleApprover);
        for act in [
            "/srv/proj/hooks/before_tool.py",
            "touch /home/u/.gemini/before_tool.py",
            "/w/plugins/gemini/before_tool.py",           // not under the declared entry path
            "/home/u/.gemini/hestia-plugins/gemini/hooks/before_tool.py.bak",
        ] {
            let e = open_act(base, act);
            assert_eq!(e.bar, Bar::SingleApprover, "{act}");
            assert_eq!(e.matched_markers, vec![base.to_string()], "{act}");
        }
        // Backstop unchanged: a SOVEREIGN_FILES name is still priced by name anywhere, and is
        // not double-listed as a qualified location.
        let e = open_act("plugins/*/hooks", "/w/plugins/kimi/hooks/pre_tool_use.py");
        assert_eq!(e.bar, Bar::SovereignPlusPeer);
        assert_eq!(e.matched_markers.len(), 2, "{:?}", e.matched_markers);
    }

    /// Covered by construction: the table `bar_for` derives entry pricing from must equal what
    /// the members' expects.json install blocks declare — a member added, renamed or moved
    /// without it is red here.
    #[test]
    fn member_gate_entries_match_the_install_declarations() {
        let plugins = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("plugins");
        let Ok(dir) = std::fs::read_dir(&plugins) else {
            // A source tarball without the plugins tree: nothing to bind against.
            eprintln!("no plugins dir at {}; declarations not checked", plugins.display());
            return;
        };
        let mut declared: Vec<(String, String, String)> = Vec::new();
        for ent in dir.flatten() {
            let p = ent.path().join("expects.json");
            let Ok(text) = std::fs::read_to_string(&p) else { continue };
            let v: serde_json::Value = serde_json::from_str(&text).expect("expects.json parses");
            let inst = &v["install"];
            let (Some(dest), Some(entry)) = (inst["dest"].as_str(), inst["gate_probe"]["entry"].as_str())
            else { continue };
            declared.push((ent.file_name().to_string_lossy().into_owned(), dest.into(), entry.into()));
        }
        declared.sort();
        let mut table: Vec<(String, String, String)> = MEMBER_GATE_ENTRIES.iter()
            .map(|e| (e.plugin.into(), e.dest.into(), e.entry.into())).collect();
        table.sort();
        assert!(declared.len() >= 4, "found {declared:?}");
        assert_eq!(table, declared, "MEMBER_GATE_ENTRIES drifted from plugins/*/expects.json");
    }

    #[test]
    fn canonical_act_digest_binds_domain_and_golden_vector() {
        let request = r#"{"cwd":"/repo","input":{"content":"one\n","file_path":"/repo/policy.json"},"session":"wake-1","tool":"Write","v":1}"#;
        assert_eq!(
            EscalationStore::canonical_act_digest_of(request),
            "9b50fae64b379274f3f1d5521c2253f3863c7d26b3b67916cee5d121a294a90b"
        );
        assert_eq!(
            EscalationStore::act_digest_of(request),
            "87c05583360fd1c47d3bab744c3004473d1c0d0fc62e61c3d4fe29ad48fb1e7d"
        );
        assert_ne!(
            EscalationStore::canonical_act_digest_of(request),
            EscalationStore::act_digest_of(request)
        );
    }

    #[test]
    fn canonical_reclaim_uses_the_full_act_digest() {
        let key = "d".repeat(64);
        let request = r#"{"cwd":"/repo","input":{"content":"one","file_path":"/repo/policy.json"},"session":"wake-1","tool":"Write","v":1}"#;
        let changed = request.replace("one", "two");
        let payload = "ab".repeat(32);
        let mut store = EscalationStore::default();
        store.record_request_key(
            &key,
            RequestKeyRecord {
                outcome: "claimed".into(),
                escalation_id: "E1".into(),
                at: T0,
                plugin_id: "codex".into(),
                marker: "policy.json".into(),
                act_digest: Some(EscalationStore::canonical_act_digest_of(request)),
                payload_sha256: Some(payload.clone()),
                host_session_id: Some("wake-1".into()),
                invocation_key: Some("toolu_first".into()),
                supersession_hard_stop: true,
            },
        );
        let retry = |act, canonical| {
            store.reclaimable_with_act_digest(
                &key,
                "codex",
                "policy.json",
                act,
                canonical,
                Some(&payload),
                Some("wake-1"),
                Some("toolu_retry"),
                Bar::SingleApprover,
                T0 + 5,
            )
        };
        assert!(retry(Some("Write -> summary"), Some(request)).is_ok());
        assert_eq!(
            retry(Some("Write -> summary"), Some(&changed)),
            Err("different act")
        );
        assert_eq!(retry(Some(request), None), Err("different act"));
    }

    #[test]
    fn canonical_asks_do_not_fold_across_wakes() {
        let first =
            r#"{"cwd":"/repo","input":{"command":"true"},"session":"wake-1","tool":"Bash","v":1}"#;
        let second = first.replace("wake-1", "wake-2");
        let mut store = EscalationStore::default();
        let mut open = |request| {
            store
                .open_or_coalesce_with_act_digest(
                    "codex",
                    "role",
                    "Bash",
                    "policy.json",
                    Some("Bash -> /repo/policy.json"),
                    &[],
                    None,
                    None,
                    None,
                    Some(request),
                    T0,
                    3600,
                )
                .unwrap()
        };
        let (Opened::Minted(a), Opened::Minted(b)) = (open(first), open(&second)) else {
            panic!("different wakes must mint separate asks");
        };
        assert_ne!(a.id, b.id);
        assert_ne!(a.act_digest, b.act_digest);
        let summary_digest = Some(EscalationStore::act_digest_of("Bash -> /repo/policy.json"));
        assert_eq!(a.act_text_digest, summary_digest);
        assert_eq!(b.act_text_digest, summary_digest);
    }

    #[test]
    fn replay_verifies_display_text_separately_from_the_canonical_act() {
        let request = r#"{"cwd":"/repo","input":{"content":"one","file_path":"/repo/policy.json"},"session":"wake-1","tool":"Write","v":1}"#;
        let opened = |id, binding, text, digest, text_digest| {
            chain_entry_at(
                "gate_escalation_opened",
                serde_json::json!({
                    "escalation_id": id, "plugin_id": "codex", "role": "role",
                    "tool_name": "Write", "marker": "policy.json", "opened_at": T0,
                    "expires_at": T0 + 3600, "act_digest": digest,
                    "act_text": text, "act_text_binding": binding,
                    "act_text_digest": text_digest,
                }),
                T0,
            )
        };
        let canonical_digest = EscalationStore::canonical_act_digest_of(request);
        let summary_digest = EscalationStore::act_digest_of("Write -> summary");
        let rows = vec![
            opened(
                "canonical-summary",
                Some("canonical-v1"),
                "Write -> summary",
                &canonical_digest,
                Some(&summary_digest),
            ),
            opened(
                "tampered",
                Some("canonical-v1"),
                "a different summary",
                &canonical_digest,
                Some(&summary_digest),
            ),
            opened(
                "display",
                Some("display"),
                "Write -> summary",
                &summary_digest,
                None::<&String>,
            ),
            opened(
                "legacy",
                None,
                "Write -> summary",
                &summary_digest,
                None::<&String>,
            ),
            opened(
                "canonical-without-text-digest",
                Some("canonical-v1"),
                "Write -> summary",
                &canonical_digest,
                None::<&String>,
            ),
        ];
        let mut store = EscalationStore::default();
        assert_eq!(store.rehydrate(&rows, T0 + 10), 5);
        let canonical = store.get("canonical-summary").unwrap();
        assert_eq!(canonical.act_text_binding, ActTextBinding::CanonicalV1);
        assert_eq!(canonical.act_text.as_deref(), Some("Write -> summary"));
        assert_eq!(store.get("tampered").unwrap().act_text, None);
        assert_eq!(
            store.get("display").unwrap().act_text_binding,
            ActTextBinding::Display
        );
        assert_eq!(
            store.get("display").unwrap().act_text.as_deref(),
            Some("Write -> summary")
        );
        assert_eq!(
            store.get("legacy").unwrap().act_text.as_deref(),
            Some("Write -> summary")
        );
        assert_eq!(
            store.get("canonical-without-text-digest").unwrap().act_text,
            None
        );
    }

    #[test]
    fn request_key_for_act_matches_the_hook_rule() {
        assert_eq!(
            request_key_for_act("claude-code", "plugins/_shared", "Bash: true", Some("wake-1")),
            "24251c2de7e2bbcae020a004921fd02a32be73f6e105cfe45e34c68f055fb1d2"
        );
        let absent = request_key_for_act("claude-code", "plugins/_shared", "Bash: true", None);
        assert!(valid_request_key(&absent));
        assert_ne!(absent, request_key_for_act("claude-code", "plugins/_shared", "Bash: false", None));
        assert_ne!(absent, request_key_for_act("claude-code", "plugins/_shared", "Bash: true", Some("wake-1")));
    }

    /// #774/#1169: a reclaim is recovery of one lost answer. Every conjunct is exercised on its
    /// own, and the positive arm is the control.
    #[test]
    fn a_reclaim_requires_every_conjunct_and_never_outlives_its_window() {
        let key = "c".repeat(64);
        let mut st = EscalationStore::default();
        let act = "Bash: git apply /tmp/p/fix.patch";
        let pay = "ab".repeat(32);
        let rec = RequestKeyRecord {
            outcome: "claimed".into(),
            escalation_id: "E1".into(),
            at: T0,
            plugin_id: "codex".into(),
            marker: "pre_tool_use.py".into(),
            act_digest: Some(EscalationStore::act_digest_of(act)),
            payload_sha256: Some(pay.clone()),
            host_session_id: Some("hs-1".into()),
            invocation_key: Some("toolu_A".into()),
            supersession_hard_stop: true,
        };
        st.record_request_key(&key, rec.clone());
        #[allow(clippy::too_many_arguments)]
        fn why(st: &EscalationStore, k: &str, pl: &str, mk: &str, a: &str, p: Option<&str>,
               hs: Option<&str>, inv: Option<&str>, now: u64) -> Result<(), &'static str> {
            st.reclaimable(k, pl, mk, Some(a), p, hs, inv, Bar::SingleApprover, now).map(|_| ())
        }
        let base = |st: &EscalationStore, now| why(st, &key, "codex", "pre_tool_use.py", act, Some(&pay), Some("hs-1"), Some("toolu_B"), now);
        assert_eq!(base(&st, T0 + 5), Ok(()), "control");
        assert_eq!(base(&st, T0 + RECLAIM_WINDOW_SECS), Ok(()), "the window's last second still holds");
        assert!(base(&st, T0 + RECLAIM_WINDOW_SECS + 1).unwrap_err().contains("window"));
        assert!(why(&st, &"d".repeat(64), "codex", "pre_tool_use.py", act, Some(&pay), Some("hs-1"), Some("toolu_B"), T0 + 5).is_err(), "other key");
        assert!(why(&st, &key, "kimi-code", "pre_tool_use.py", act, Some(&pay), Some("hs-1"), Some("toolu_B"), T0 + 5).unwrap_err().contains("member"));
        assert!(why(&st, &key, "codex", "other.py", act, Some(&pay), Some("hs-1"), Some("toolu_B"), T0 + 5).unwrap_err().contains("marker"));
        assert!(why(&st, &key, "codex", "pre_tool_use.py", "Bash: rm x", Some(&pay), Some("hs-1"), Some("toolu_B"), T0 + 5).unwrap_err().contains("act"));
        assert!(why(&st, &key, "codex", "pre_tool_use.py", act, Some(&"ff".repeat(32)), Some("hs-1"), Some("toolu_B"), T0 + 5).unwrap_err().contains("payload"));
        assert!(why(&st, &key, "codex", "pre_tool_use.py", act, None, Some("hs-1"), Some("toolu_B"), T0 + 5).unwrap_err().contains("payload"));
        assert!(why(&st, &key, "codex", "pre_tool_use.py", act, Some(&pay), Some("hs-2"), Some("toolu_B"), T0 + 5).unwrap_err().contains("session"));
        assert!(why(&st, &key, "codex", "pre_tool_use.py", act, Some(&pay), None, Some("toolu_B"), T0 + 5).unwrap_err().contains("session"));
        // THE INVOCATION CONJUNCTS (#1169).
        assert!(why(&st, &key, "codex", "pre_tool_use.py", act, Some(&pay), Some("hs-1"), Some("toolu_A"), T0 + 5)
                    .unwrap_err().contains("same invocation"), "the same invocation retried");
        assert!(why(&st, &key, "codex", "pre_tool_use.py", act, Some(&pay), Some("hs-1"), None, T0 + 5)
                    .unwrap_err().contains("no invocation"), "a retry that names no invocation");
        let mut no_inv = st.clone_for_test();
        no_inv.record_request_key(&key, RequestKeyRecord { invocation_key: None, ..rec.clone() });
        assert!(base(&no_inv, T0 + 5).unwrap_err().contains("recorded no invocation"));
        // GPT review of ca5f394: the ORIGINAL seat must hard-stop a superseded invocation, or
        // the fence is not a cancellation.
        let mut soft = st.clone_for_test();
        soft.record_request_key(&key, RequestKeyRecord { supersession_hard_stop: false, ..rec.clone() });
        assert!(base(&soft, T0 + 5).unwrap_err().contains("hard-stops"));
        // Execution evidence: a begin for the CLAIMED invocation at/after the claim refuses.
        let mut ran = st.clone_for_test();
        ran.record_begin("toolu_A", T0 + 1);
        assert!(base(&ran, T0 + 5).unwrap_err().contains("reached execution"));
        // ...but a begin from BEFORE the claim is not evidence about this permit.
        let mut before = st.clone_for_test();
        before.record_begin("toolu_A", T0 - 1);
        assert_eq!(base(&before, T0 + 5), Ok(()));
        // Once reclaimed, never again.
        let mut once = st.clone_for_test();
        once.record_request_key(&key, RequestKeyRecord { outcome: "reclaimed".into(), ..rec.clone() });
        assert!(base(&once, T0 + 5).unwrap_err().contains("already reclaimed"));
        // An open is not a spend.
        let mut opened = st.clone_for_test();
        opened.record_request_key(&key, RequestKeyRecord { outcome: "opened".into(), ..rec.clone() });
        assert!(base(&opened, T0 + 5).unwrap_err().contains("not a spend"));
        // A claim older than this daemon (replayed) holds no execution evidence here.
        let mut restarted = st.clone_for_test();
        restarted.booted_at = T0 + 1;
        assert!(base(&restarted, T0 + 5).unwrap_err().contains("restarted"));
        // Malformed keys are never stored.
        st.record_request_key("nope", rec.clone());
        assert!(st.request_key("nope").is_none());
        assert!(!valid_request_key(&"A".repeat(64)) && valid_request_key(&"0".repeat(64)));
        assert!(valid_correlation_key("toolu_01ABC") && !valid_correlation_key("a/b") && !valid_correlation_key(""));
    }

    /// The key map is bounded: the oldest record goes first.
    #[test]
    fn the_request_key_map_is_bounded_oldest_first() {
        let mut st = EscalationStore::default();
        let rec = |at| RequestKeyRecord {
            outcome: "opened".into(), escalation_id: "E".into(), at,
            plugin_id: "p".into(), marker: "m".into(), act_digest: None,
            payload_sha256: None, host_session_id: None, invocation_key: None,
            supersession_hard_stop: false,
        };
        for i in 0..=REQUEST_KEY_CAP {
            st.record_request_key(&format!("{:064x}", i), rec(T0 + i as u64));
        }
        assert!(st.request_key(&format!("{:064x}", 0)).is_none(), "the oldest was evicted");
        assert!(st.request_key(&format!("{:064x}", REQUEST_KEY_CAP)).is_some());
    }

    fn chain_entry(event_type: &str, data: serde_json::Value) -> crate::storage::chain::ChainEntry {
        crate::storage::chain::ChainEntry {
            chain_position: 0,
            hash: String::new(),
            prev_hash: String::new(),
            event_type: event_type.to_string(),
            event_data: data,
            signer_lct: "test".into(),
            timestamp: chrono::Utc::now(),
        }
    }

    /// A chain entry whose append time is `ts` — the shape `rehydrate` sees for a row the
    /// daemon wrote earlier, as opposed to `chain_entry`, whose `Utc::now()` timestamp makes
    /// "the entry's time" and "replay time" indistinguishable.
    fn chain_entry_at(event_type: &str, data: serde_json::Value, ts: u64) -> crate::storage::chain::ChainEntry {
        let mut e = chain_entry(event_type, data);
        e.timestamp = chrono::DateTime::<chrono::Utc>::from_timestamp(ts as i64, 0).expect("valid ts");
        e
    }

    /// A restart must not re-date the open. The production `gate_escalation_opened` payload
    /// never carried `opened_at` (only `expires_at` and `ttl_secs`), and every replay test in
    /// this module supplied it anyway — so `unwrap_or(now)` was exercised by NO test and by
    /// EVERY live restore. Observed 2026-08-28: d3f643cf opened ~05:09Z, daemon restarted
    /// 05:43:46Z, the restored row reported `opened_at` 05:43:47Z while its self-withdrawal
    /// factor read 05:12:27Z — peers older than the petition they answered. This test replays
    /// the payload in the shape the live writer emitted BEFORE this change and pins the open
    /// to the entry's own time, not the restart's.
    #[test]
    fn replay_dates_the_open_from_the_entry_not_from_the_restart() {
        let restart = T0 + 2040; // 34 minutes later, inside the 3600s TTL
        let legacy_opened = chain_entry_at(
            "gate_escalation_opened",
            serde_json::json!({
                "escalation_id": "legacy", "plugin_id": "claude-code",
                "role": "role:constellation:member", "tool_name": "Bash",
                "marker": "plugins/*/hooks", "act_digest": "d",
                // exactly what the writer emitted: the death, the TTL, and no birth
                "expires_at": T0 + 3600, "ttl_secs": 3600,
            }),
            T0,
        );
        // And the shape it emits NOW, which must win over the entry time when present.
        let current_opened = chain_entry_at(
            "gate_escalation_opened",
            serde_json::json!({
                "escalation_id": "current", "plugin_id": "claude-code",
                "role": "role:constellation:member", "tool_name": "Bash",
                "marker": "plugins/*/hooks", "act_digest": "d",
                "opened_at": T0 + 5, "expires_at": T0 + 3605, "ttl_secs": 3600,
            }),
            T0 + 7,
        );
        let mut store = EscalationStore::default();
        store.rehydrate(&[legacy_opened, current_opened], restart);
        let legacy = store.by_id.get("legacy").expect("restored");
        assert_ne!(
            legacy.opened_at, restart,
            "replay dated a legacy open at RESTART time: the payload omitted opened_at and \
             the fallback was `now`, so a 34-minute-old petition was reborn at the restart"
        );
        assert_eq!(legacy.opened_at, T0, "legacy rows restore from the entry's own timestamp");
        let current = store.by_id.get("current").expect("restored");
        assert_eq!(current.opened_at, T0 + 5, "the emitted field wins over the entry time");
        // The consumer that made this visible: pending order is open-order, and with every
        // restored row dated at the restart it collapsed onto id-order.
        let pending: Vec<&str> = store.pending(restart).iter().map(|e| e.id.as_str()).collect();
        assert_eq!(pending, vec!["legacy", "current"]);
    }

    /// Replay must restore a human's ruling AND must never re-arm one that was already spent.
    ///
    /// The second half is the dangerous direction: if a restart resurrected consumed approvals,
    /// crashing the daemon would become a way to reuse a yes — one approval licensing every
    /// later write to the same surface, which is exactly what single-use exists to prevent.
    #[test]
    fn replay_restores_rulings_without_re_arming_spent_ones() {
        let opened = |id: &str| {
            chain_entry(
                "gate_escalation_opened",
                serde_json::json!({
                    "escalation_id": id, "plugin_id": "kimi-code", "role": "role:constellation:member",
                    "tool_name": "Bash", "marker": "law_inject.py",
                    "opened_at": T0, "expires_at": T0 + 3600,
                    // #539: the binding must survive replay. Without this the restored row
                    // carries no digest and is unspendable — which is exactly the LEGACY
                    // behaviour, pinned separately below.
                    "act_digest": EscalationStore::act_digest_of(TEST_ACT),
                }),
            )
        };
        let decided = |id: &str, status: &str| {
            chain_entry(
                "gate_escalation_decided",
                serde_json::json!({
                    "escalation_id": id, "status": status, "decided_by": "operator",
                    "decided_at": T0 + 10, "reason": "because",
                    // The evidence, as the real event carries it. Restoring the verdict without
                    // this leaves the bar unmet and the approval unclaimable.
                    "factors_present": [{
                        "channel": "operator_session", "by": "operator",
                        "role": "role:constellation:sovereign", "independence": null, "at": T0 + 10,
                    }],
                }),
            )
        };

        // Approved and unspent -> restored as usable.
        let mut s = EscalationStore::default();
        assert_eq!(s.rehydrate(&[opened("aaa1"), decided("aaa1", "approved")], T0 + 20), 1);
        assert_eq!(s.status_of("aaa1", T0 + 20), Status::Approved);
        assert!(s.claim("kimi-code", "law_inject.py", Some(TEST_ACT), T0 + 20).is_some());

        // Approved then CLAIMED -> restored as spent, and unclaimable.
        let mut s2 = EscalationStore::default();
        s2.rehydrate(
            &[
                opened("bbb2"),
                decided("bbb2", "approved"),
                chain_entry("gate_escalation_claimed", serde_json::json!({"escalation_id": "bbb2"})),
            ],
            T0 + 20,
        );
        assert!(
            s2.claim("kimi-code", "law_inject.py", Some(TEST_ACT), T0 + 20).is_none(),
            "a restart re-armed an approval the chain shows was already spent — crashing the \
             daemon must not be a way to reuse a human's yes"
        );

        // An unreadable status must NOT restore as a grant.
        let mut s3 = EscalationStore::default();
        s3.rehydrate(&[opened("ccc3"), decided("ccc3", "¯\\_(ツ)_/¯")], T0 + 20);
        assert!(!s3.status_of("ccc3", T0 + 20).permits_write());

        // A decision whose `opened` entry fell outside the replay window is skipped, not
        // synthesised: a governance record no witnessed act supports must never reach an operator.
        let mut s4 = EscalationStore::default();
        assert_eq!(s4.rehydrate(&[decided("ddd4", "approved")], T0 + 20), 0);
        assert_eq!(s4.status_of("ddd4", T0 + 20), Status::Expired);

        // Already terminal by time -> not restored; it cannot be ruled and would only pad the queue.
        let mut s5 = EscalationStore::default();
        assert_eq!(s5.rehydrate(&[opened("eee5")], T0 + 7200), 0);
    }

    /// #367's restore half: a peer factor lodged while the escalation is still PENDING must
    /// survive a restart. RED before the `gate_escalation_corroborated` replay arm existed:
    /// every pre-decision factor was erased, and erased in the flattering direction — a
    /// dissent lodged before the crash read afterwards as a peer who never looked.
    /// A self-withdrawal is terminal. Before this arm existed the withdrawn event fell
    /// through replay, the row came back PENDING, and the operator approved it
    /// (`b8228e5250e87356`, 2026-08-28: withdrawn 07:10:07Z, restart 07:18:14Z, approved
    /// 07:19:54Z). Pinned from the real payload shape, not a synthetic one — which means NO
    /// `decided_at`: the emitter never writes it, and a fixture that supplied it was this
    /// key's only writer (kimi-code, review 7236; #700's pattern on the decision half).
    #[test]
    fn replay_restores_a_withdrawal_as_terminal_not_pending() {
        let opened = chain_entry(
            "gate_escalation_opened",
            serde_json::json!({
                "escalation_id": "b8228e52", "plugin_id": "claude-code",
                "role": "role:constellation:member", "tool_name": "Bash",
                "marker": "plugins/_shared", "opened_at": T0, "expires_at": T0 + 3600,
                "act_digest": EscalationStore::act_digest_of(TEST_ACT),
            }),
        );
        let withdrawn = chain_entry(
            "gate_escalation_withdrawn",
            serde_json::json!({
                "escalation_id": "b8228e52", "plugin_id": "claude-code",
                "status": "denied", "decided_by": "claude-code",
                "decided_role": "role:constellation:member", "decided_via": "self_withdrawn",
                "reason": "self-withdraw: nothing to claim",
                "bar": "single_approver", "bar_met": false, "independence": null,
                "factors_present": [{
                    "channel": "self_withdrawn", "by": "claude-code",
                    "role": "role:constellation:member", "independence": null,
                    "dissent": false, "at": T0 + 153,
                }],
            }),
        );

        let mut s = EscalationStore::default();
        // The daemon restarts eight minutes later, well inside the ask's hour.
        let restart = T0 + 640;
        assert_eq!(s.rehydrate(&[opened, withdrawn], restart), 1);

        // Terminal, not pending: not in the operator's queue ...
        assert_eq!(s.status_of("b8228e52", restart), Status::Denied);
        assert!(s.pending(restart).is_empty(), "a withdrawn ask re-entered the queue");
        let row = s.by_id.get("b8228e52").expect("restored");
        assert_eq!(row.decided_via, Some(Channel::SelfWithdrawn));
        assert_eq!(row.decided_by.as_deref(), Some("claude-code"));
        // WHEN: recovered from the withdrawer's own factor, not invented at the restart.
        assert_eq!(row.decided_at, Some(T0 + 153), "a withdrawal was re-dated at the restart");
        assert_eq!(row.factors.len(), 1, "the withdrawer's own factor survives replay");
        assert_eq!(row.factors[0].channel, Channel::SelfWithdrawn);

        // ... and the operator cannot mint a grant on top of it.
        let err = s
            .decide(
                "b8228e52", true, "operator", "role:constellation:sovereign",
                Channel::OperatorSession, None, Some("k"), restart + 100,
            )
            .expect_err("a withdrawn ask must not be approvable after a restart");
        assert_eq!(err, DecideError::AlreadyDecided(Status::Denied));
        assert!(
            s.claim("claude-code", "plugins/_shared", Some(TEST_ACT), restart + 100).is_none(),
            "nothing to claim on a withdrawn ask"
        );
    }

    /// The decision time is on the wire twice — the decider's factor `at` and the entry's
    /// own timestamp — and never under `decided_at` (6/6 live `_decided`/`_withdrawn` rows,
    /// 2026-08-28). Replay must read what is there rather than date every restored ruling
    /// at the restart (#700's defect, decision half). Same class for `consumed_at`:
    /// `_claimed` carries `decided_at` but not `consumed_at`, so the claim was re-dated too.
    #[test]
    fn replay_dates_a_ruling_and_a_claim_from_the_wire_not_from_the_restart() {
        let restart = T0 + 3000;
        let at = |mut e: crate::storage::chain::ChainEntry, ts: u64| {
            e.timestamp = chrono::DateTime::<chrono::Utc>::from_timestamp(ts as i64, 0).expect("valid ts");
            e
        };
        let opened = |id: &str| {
            at(
                chain_entry(
                    "gate_escalation_opened",
                    serde_json::json!({
                        "escalation_id": id, "plugin_id": "claude-code",
                        "role": "role:constellation:member", "tool_name": "Edit",
                        "marker": "law_inject.py", "opened_at": T0, "expires_at": T0 + 3600,
                        "act_digest": EscalationStore::act_digest_of(TEST_ACT),
                    }),
                ),
                T0,
            )
        };
        // A legacy ruling (pre-2026-07-30): no `decided_at`, no `factors_present`. Only the
        // entry can date it.
        let legacy = at(
            chain_entry(
                "gate_escalation_decided",
                serde_json::json!({"escalation_id": "leg", "status": "approved", "decided_by": "operator"}),
            ),
            T0 + 40,
        );
        // A current ruling: still no `decided_at`; the decider's own factor carries the time.
        // A peer factor lodged earlier under the same name must not win — the decider's is
        // pushed last, and the entry lands a moment after it.
        let current = at(
            chain_entry(
                "gate_escalation_decided",
                serde_json::json!({
                    "escalation_id": "cur", "status": "approved", "decided_by": "operator",
                    "decided_via": "operator_session",
                    "factors_present": [
                        {"channel": "peer_member", "by": "operator", "role": null,
                         "independence": null, "at": T0 + 20},
                        {"channel": "operator_session", "by": "operator",
                         "role": "role:constellation:sovereign", "independence": null, "at": T0 + 50},
                    ],
                }),
            ),
            T0 + 51,
        );
        // The real `_claimed` shape: `decided_at` present, `consumed_at` absent.
        let claimed = at(
            chain_entry(
                "gate_escalation_claimed",
                serde_json::json!({"escalation_id": "cur", "decided_at": T0 + 50, "marker": "law_inject.py"}),
            ),
            T0 + 70,
        );
        // Forward-compatible: a payload that DOES carry the key is believed over both.
        let explicit = at(
            chain_entry(
                "gate_escalation_decided",
                serde_json::json!({
                    "escalation_id": "exp", "status": "denied", "decided_by": "operator",
                    "decided_at": T0 + 30,
                    "factors_present": [{"channel": "operator_session", "by": "operator",
                                         "role": null, "independence": null, "at": T0 + 31}],
                }),
            ),
            T0 + 32,
        );

        let mut s = EscalationStore::default();
        s.rehydrate(&[opened("leg"), opened("cur"), opened("exp"), legacy, current, claimed, explicit], restart);
        assert_eq!(s.by_id["leg"].decided_at, Some(T0 + 40), "a legacy ruling was dated at the restart");
        assert_eq!(s.by_id["cur"].decided_at, Some(T0 + 50), "the decider's own factor was not read");
        assert_eq!(s.by_id["cur"].consumed_at, Some(T0 + 70), "the claim was re-dated at the restart");
        assert_eq!(s.by_id["exp"].decided_at, Some(T0 + 30), "an explicit decided_at was overridden");
        for id in ["leg", "cur", "exp"] {
            assert_ne!(s.by_id[id].decided_at, Some(restart), "{id}: dated at the restart");
        }
        // The recovered (earlier) time can only TIGHTEN the claim window: anchored at T0+40,
        // `leg`'s horizon is one window after that, not one window after the restart.
        assert!(
            s.by_id["leg"].decided_horizon() <= T0 + 40 + APPROVAL_CLAIM_WINDOW_SECS,
            "an earlier anchor widened the window"
        );
    }

    #[test]
    fn replay_restores_pending_peer_factors_dissent_and_argument_included() {
        let mut s = EscalationStore::default();
        s.rehydrate(
            &[
                chain_entry(
                    "gate_escalation_opened",
                    serde_json::json!({
                        "escalation_id": "fff6", "plugin_id": "claude-code",
                        "role": "role:constellation:member", "tool_name": "Bash",
                        "marker": "witness.py", "opened_at": T0, "expires_at": T0 + 3600,
                    }),
                ),
                chain_entry(
                    "gate_escalation_corroborated",
                    serde_json::json!({
                        "escalation_id": "fff6",
                        "stance": "dissent", "dissent": true,
                        "argument": "evidence insufficient to review",
                        "factors_present": [{
                            "channel": "peer_member", "by": "codex",
                            "role": "role:constellation:member",
                            "independence": "cross_vendor", "at": T0 + 30,
                            "dissent": true,
                            "argument": "evidence insufficient to review",
                        }],
                    }),
                ),
            ],
            T0 + 60,
        );
        let esc = s.get("fff6").expect("restored as pending");
        assert_eq!(esc.status_at(T0 + 60), Status::Pending);
        assert_eq!(esc.factors.len(), 1, "the pre-decision factor must be restored");
        assert!(esc.factors[0].dissent, "restored AS the dissent it was, not flattened");
        assert_eq!(
            esc.factors[0].argument.as_deref(),
            Some("evidence insufficient to review"),
            "the argument survives the restart with it"
        );
        assert_eq!(esc.peer_participation().dissented, 1);
    }

    /// The restart cannot promote a filler. An invoked factor written to the chain restores
    /// AS invoked — provenance included — and still clears nothing on the default bar, so a
    /// crash between the classification and the ruling leaves the plane exactly as unable
    /// to approve its own write as it was before the crash.
    #[test]
    fn replay_restores_an_invoked_factor_that_still_clears_nothing() {
        let mut s = EscalationStore::default();
        s.rehydrate(
            &[
                chain_entry(
                    "gate_escalation_opened",
                    serde_json::json!({
                        "escalation_id": "fff7", "plugin_id": "claude-code",
                        "role": "role:constellation:member", "tool_name": "Edit",
                        "marker": "law_inject.py", "opened_at": T0, "expires_at": T0 + 3600,
                    }),
                ),
                chain_entry(
                    "gate_escalation_corroborated",
                    serde_json::json!({
                        "escalation_id": "fff7",
                        "factors_present": [{
                            "channel": "invoked", "by": "lct:web4:filler:ollama-qwen3",
                            "role": "role:constellation:classifier",
                            "independence": "cross_vendor", "at": T0 + 30,
                            "dissent": false,
                            "invocation": {"backend": "local", "model": "qwen3:2b@sha256:8f1c",
                                           "prompt_digest": "b3:6d0a"},
                        }],
                    }),
                ),
            ],
            T0 + 60,
        );
        let esc = s.get("fff7").expect("restored as pending");
        assert_eq!(esc.bar, Bar::SingleApprover);
        assert_eq!(esc.factors.len(), 1);
        assert_eq!(esc.factors[0].channel, Channel::Invoked);
        assert_eq!(
            esc.factors[0].invocation.as_ref().map(|i| i.model.as_str()),
            Some("qwen3:2b@sha256:8f1c"),
            "provenance survives the restart with the factor"
        );
        assert!(!esc.bar_met(), "restored, and still not a peer");
        assert!(!esc.is_claimable(T0 + 60));
        assert_eq!(esc.peer_participation().invoked, 1);
        assert_eq!(esc.peer_participation().concurred, 0);
    }

    /// NOVA 11-22: an old `gate_escalation_corroborated` event, written before
    /// `post_decision` existed, replays as `false` even when its own `at` is AFTER the
    /// ruling. That is "not recorded", not "pre-ruling" (see the field's doc). A current
    /// event that carries the key is believed.
    #[test]
    fn replay_of_a_legacy_corroboration_without_post_decision_loads_false_not_reclassified() {
        let opened = chain_entry(
            "gate_escalation_opened",
            serde_json::json!({
                "escalation_id": "old1", "plugin_id": "claude-code",
                "role": "role:constellation:member", "tool_name": "Edit",
                "marker": "law_inject.py", "opened_at": T0, "expires_at": T0 + 3600,
            }),
        );
        let decided = chain_entry(
            "gate_escalation_decided",
            serde_json::json!({
                "escalation_id": "old1", "status": "denied", "decided_by": "operator",
                "decided_via": "operator_session",
                "factors_present": [{"channel": "operator_session", "by": "operator",
                                     "role": null, "independence": null, "at": T0 + 10}],
            }),
        );
        let factors = |with_key: bool| {
            let mut late = serde_json::json!({
                "channel": "peer_member", "by": "codex", "role": "role:constellation:member",
                "independence": "cross_vendor", "at": T0 + 20, "dissent": true,
                "argument": "after the fact", "post_claim": false,
            });
            if with_key {
                late["post_decision"] = serde_json::json!(true);
            }
            serde_json::json!([
                {"channel": "operator_session", "by": "operator", "role": null,
                 "independence": null, "at": T0 + 10},
                late,
            ])
        };
        let corroborated = |with_key: bool| chain_entry(
            "gate_escalation_corroborated",
            serde_json::json!({"escalation_id": "old1", "factors_present": factors(with_key)}),
        );

        let mut legacy = EscalationStore::default();
        legacy.rehydrate(&[opened.clone(), decided.clone(), corroborated(false)], T0 + 60);
        let row = legacy.get("old1").expect("restored");
        assert_eq!(row.factors.len(), 2, "the legacy factor must still load, not be dropped");
        assert!(row.factors[1].at > row.decided_at.unwrap(), "fixture: the factor is late");
        assert!(!row.factors[1].post_decision, "missing history is not reclassified on replay");
        assert!(row.factors[1].dissent, "the rest of the legacy factor survives");

        let mut current = EscalationStore::default();
        current.rehydrate(&[opened, decided, corroborated(true)], T0 + 60);
        assert!(current.get("old1").unwrap().factors[1].post_decision, "a recorded key is believed");
    }

    /// #128, the restore half. A `gate_escalation_opened` entry written before `asker_basis`
    /// existed restores as ASSERTED — fail closed, so a daemon restart cannot launder an
    /// unproven asker into a peer-clearable one — and an entry that carries the basis
    /// restores it. The basis the open writer emits and the basis the store enforces must be
    /// the same fact, or a restart is a privilege boundary.
    #[test]
    fn a_restored_escalation_keeps_its_asker_basis_and_an_absent_one_fails_closed() {
        let opened_with = |id: &str, basis: Option<&str>| {
            let mut data = serde_json::json!({
                "escalation_id": id, "plugin_id": "codex", "role": "r",
                "tool_name": "Edit", "marker": "pre_tool_use.py",
                "opened_at": T0, "expires_at": T0 + 3600,
            });
            if let Some(b) = basis {
                data["asker_basis"] = serde_json::json!(b);
            }
            chain_entry("gate_escalation_opened", data)
        };

        // No basis on the entry (every entry before the basis writer) -> Asserted.
        let mut s = EscalationStore::default();
        assert_eq!(s.rehydrate(&[opened_with("f004", None)], T0 + 20), 1);
        assert_eq!(
            s.get("f004").map(|e| e.asker_basis),
            Some(crate::arbiter::AskerBasis::Asserted),
            "an unrestored basis must fail closed, not default to proven"
        );

        // A recorded basis survives the restart.
        let mut s2 = EscalationStore::default();
        assert_eq!(s2.rehydrate(&[opened_with("f005", Some("session"))], T0 + 20), 1);
        assert_eq!(
            s2.get("f005").map(|e| e.asker_basis),
            Some(crate::arbiter::AskerBasis::Session),
        );

        // And the live path: `open` defaults to Asserted until the handler records the proof.
        let mut s3 = EscalationStore::default();
        let e = s3.open("codex", "r", "Edit", "pre_tool_use.py", Some(TEST_ACT), None, None, T0, 120).unwrap();
        assert_eq!(e.asker_basis, crate::arbiter::AskerBasis::Asserted);
        assert!(s3.record_asker_basis(&e.id, crate::arbiter::AskerBasis::Session));
        assert_eq!(s3.get(&e.id).map(|e| e.asker_basis), Some(crate::arbiter::AskerBasis::Session));
    }

    /// The seat keys (#542) survive the same restart every other opened-row field does —
    /// and a legacy row without them restores None, which under-claims nothing: it reads
    /// "no gate or proven session was recorded", never "none was involved".
    #[test]
    fn replay_restores_the_seat_keys_and_legacy_rows_restore_none() {
        let mut s = EscalationStore::default();
        let with_keys = chain_entry(
            "gate_escalation_opened",
            serde_json::json!({
                "escalation_id": "f0a1", "plugin_id": "kimi-code", "role": "r",
                "tool_name": "Edit", "marker": "pre_tool_use.py",
                "opened_at": T0, "expires_at": T0 + 3600,
                "gate_path": "hooks/kimi/pre_tool_use.py",
                "host_session_id": "wake-542",
                "session_id": "11111111-2222-3333-4444-555555555555",
            }),
        );
        let legacy = chain_entry(
            "gate_escalation_opened",
            serde_json::json!({
                "escalation_id": "f0a2", "plugin_id": "codex", "role": "r",
                "tool_name": "Edit", "marker": "pre_tool_use.py",
                "opened_at": T0, "expires_at": T0 + 3600,
            }),
        );
        assert_eq!(s.rehydrate(&[with_keys, legacy], T0 + 20), 2);

        let e = s.get("f0a1").expect("restored");
        assert_eq!(e.gate_path.as_deref(), Some("hooks/kimi/pre_tool_use.py"));
        assert_eq!(e.host_session_id.as_deref(), Some("wake-542"));
        assert_eq!(
            e.session_id.as_deref(),
            Some("11111111-2222-3333-4444-555555555555")
        );

        let e = s.get("f0a2").expect("restored");
        assert_eq!(e.gate_path, None, "legacy rows carry no key and restore none");
        assert_eq!(e.host_session_id, None);
        assert_eq!(e.session_id, None);
    }

    /// A restart must not erase WHO WAS ASKED.
    ///
    /// The same defect `factors_present` above was written to close, one field over, and it
    /// fails in the flattering direction: an escalation restored with an empty invitation
    /// reports `absent: 0`, so `peer_participation()` says "nobody was asked" about a decision
    /// where three seats were asked and none looked — which is precisely the finding the
    /// invitation exists to produce (dp: one asleep is an availability accident, three that
    /// never looked is a finding).
    ///
    /// RED ARM: with `invited_peers` restored as `Vec::new()` — what `rehydrate` did until
    /// this commit — the first `absent` assertion below reads 0 and fails.
    #[test]
    fn replay_restores_who_was_invited_not_only_who_answered() {
        let opened_with = |id: &str, invited: serde_json::Value| {
            chain_entry(
                "gate_escalation_opened",
                serde_json::json!({
                    "escalation_id": id, "plugin_id": "claude-code",
                    "role": "role:constellation:member", "tool_name": "Edit",
                    "marker": "pre_tool_use.py",
                    "opened_at": T0, "expires_at": T0 + 3600,
                    "invited_peers": invited,
                }),
            )
        };

        let mut s = EscalationStore::default();
        assert_eq!(
            s.rehydrate(
                &[opened_with("f001", serde_json::json!(["kimi-code", "codex", "thor"]))],
                T0 + 20
            ),
            1
        );
        let p = s.get("f001").unwrap().peer_participation();
        assert_eq!(
            p.invited,
            vec!["kimi-code".to_string(), "codex".to_string(), "thor".to_string()],
            "the invitation is part of the record, not a runtime detail — a restart that \
             drops it turns 'three were asked and none looked' into 'nobody was asked'"
        );
        assert_eq!(
            p.absent, 3,
            "absent is DERIVED from the invitation; an erased invitation reports 0 absent, \
             which is the same number a never-invited escalation reports"
        );
        assert_eq!(p.concurred, 0);

        // And it survives a peer answering after the replay — the arithmetic still refers to
        // the restored list rather than to whoever happened to show up.
        s.corroborate("f001", "kimi-code", "role:constellation:member", None, false, None, T0 + 30)
            .expect("an invited peer may participate");
        let p2 = s.get("f001").unwrap().peer_participation();
        assert_eq!(p2.concurred, 1);
        assert_eq!(p2.absent, 2, "two of the three invited seats still have not looked");

        // A pre-invitation entry — every one of the 317 opens on this chain before this
        // commit — restores empty. That is honest, not a gap: nobody was asked.
        let mut s2 = EscalationStore::default();
        s2.rehydrate(
            &[chain_entry(
                "gate_escalation_opened",
                serde_json::json!({
                    "escalation_id": "f002", "plugin_id": "claude-code", "role": "r",
                    "tool_name": "Edit", "marker": "pre_tool_use.py",
                    "opened_at": T0, "expires_at": T0 + 3600,
                }),
            )],
            T0 + 20,
        );
        assert!(s2.get("f002").unwrap().peer_participation().invited.is_empty());

        // A malformed value must not poison the replay. Fail closed to "nobody asked" rather
        // than dropping the escalation: an unrulable governance record is worse than an
        // unattributed one, and `invited_peers` is evidence, never a gate.
        let mut s3 = EscalationStore::default();
        assert_eq!(
            s3.rehydrate(&[opened_with("f003", serde_json::json!("kimi-code"))], T0 + 20),
            1,
            "the escalation still restores"
        );
        assert!(s3.get("f003").unwrap().peer_participation().invited.is_empty());
    }

    /// `invite` refuses an id the store cannot describe.
    ///
    /// `rehydrate` already refuses to synthesise shells for unknown ids, for the reason its
    /// doc gives: a governance record no witnessed act supports must not reach an operator.
    /// An invitation attached to nothing is the same object, and returning `true` here would
    /// let the caller witness "we asked three peers about escalation X" where X does not
    /// exist.
    #[test]
    fn an_invitation_to_an_unknown_escalation_is_refused() {
        let (mut s, id) = store_with_one();
        assert!(!s.invite("deadbeefdeadbeef", vec!["kimi-code".into()]));
        assert!(s.invite(&id, vec!["kimi-code".into()]));

        // Overwrite, not append: a second invitation to a different set is a different fact,
        // and appending would inflate `absent` with seats counted twice.
        assert!(s.invite(&id, vec!["codex".into()]));
        assert_eq!(s.get(&id).unwrap().peer_participation().invited, vec!["codex".to_string()]);
        assert_eq!(s.get(&id).unwrap().peer_participation().absent, 1);
    }

    /// Opens on `law_inject.py` — the SingleApprover surface. Claim-mechanics tests live
    /// here because their subject is the claim, not the bar; bar semantics have their own
    /// module (bar_factor_tests).
    fn store_with_one_simple_marker() -> (EscalationStore, String) {
        let mut s = EscalationStore::default();
        let e = s
            .open("claude-code", "role:constellation:member", "Edit", "law_inject.py", Some(TEST_ACT), None, None, T0, 120)
            .expect("open");
        (s, e.id)
    }

    fn store_with_one() -> (EscalationStore, String) {
        let mut s = EscalationStore::default();
        let e = s
            .open("claude-code", "role:constellation:member", "Edit", "pre_tool_use.py", Some(TEST_ACT), None, None, T0, 120)
            .expect("open");
        (s, e.id)
    }

    /// EVERY BRANCH OF `claim_note` FIRES HERE, AND THE NOTE IS A BICONDITIONAL WITH
    /// `is_claimable`.
    ///
    /// The defect this pins is not a wrong value, it is a wrong SENTENCE: the poll published
    /// "only `approved` WITH the stated bar met permits the write" beside
    /// `permits_write: false` on a payload where both of those conditions held (live CBP
    /// escalation `27a25b66e7fe22d0`, 2026-08-24). A note is prose, so nothing compiles it and
    /// no type check notices when the rule it states stops being the rule enforced.
    ///
    /// So the assertion is an EQUIVALENCE, checked on every state a poll can reach: the note
    /// says "spend it" exactly when `is_claimable` says it may be spent. One arm of an
    /// equivalence can be satisfied by a constant; both arms cannot. Two of these states —
    /// UNDECIDED and EXPIRED-UNDECIDED — are reachable only through the poll, never through
    /// `decision_reply`, and before this method existed they fell through to the trailing
    /// "the stated bar is UNMET ... decisions are single-shot" arm, which told the asker of a
    /// live pending escalation that it had already been ruled against.
    #[test]
    fn the_note_says_spend_it_exactly_when_the_permit_is_claimable() {
        const PERMIT: &str = "the asker must RE-ISSUE the write to claim this; approvals are \
                              single use";

        fn approved_at(when: u64) -> (EscalationStore, String) {
            let (mut s, id) = store_with_one_simple_marker();
            s.decide(&id, true, "operator", "role:constellation:sovereign",
                     Channel::OperatorSession, None, Some("k"), when)
                .expect("approve");
            (s, id)
        }

        // (label, store, id, the clock to read at, the substring the note must carry)
        let mut cases: Vec<(&str, EscalationStore, String, u64, &str)> = Vec::new();

        let (s, id) = store_with_one_simple_marker();
        cases.push(("undecided", s, id, T0 + 10, "UNDECIDED"));

        // ttl is 120 in this fixture, so T0+200 is past the deadline with nobody having ruled.
        let (s, id) = store_with_one_simple_marker();
        cases.push(("expired undecided", s, id, T0 + 200, "EXPIRED UNDECIDED"));

        let (s, id) = approved_at(T0 + 10);
        cases.push(("granted, unspent", s, id, T0 + 20, "RE-ISSUE"));

        let (mut s, id) = approved_at(T0 + 10);
        assert!(
            s.claim("claude-code", "law_inject.py", Some(TEST_ACT), T0 + 20).is_some(),
            "the spent arm is only in-domain if the claim actually lands"
        );
        cases.push(("granted, spent", s, id, T0 + 30, "ALREADY BEEN CLAIMED"));

        // decided_horizon = min(decided + 600, expires_at + 600) = min(T0+610, T0+720).
        let (s, id) = approved_at(T0 + 10);
        cases.push(("granted, window closed", s, id, T0 + 700, "CLAIM WINDOW HAS CLOSED"));

        let (mut s, id) = store_with_one_simple_marker();
        s.decide(&id, false, "operator", "role:constellation:sovereign",
                 Channel::OperatorSession, None, Some("no"), T0 + 10)
            .expect("deny");
        cases.push(("denied", s, id, T0 + 20, "it is a DENY"));

        let mut saw_permitting = 0;
        let mut saw_refusing = 0;
        for (label, store, id, now, must_say) in cases {
            let esc = store.get(&id).expect("fixture escalation exists");
            let note = esc.claim_note(now);
            let claimable = esc.is_claimable(now);
            assert!(
                note.contains(must_say),
                "{label}: note must name its own state, got {note:?}"
            );
            assert_eq!(
                claimable,
                note == PERMIT,
                "{label}: the note and `is_claimable` disagree — note {note:?}, claimable \
                 {claimable}. This is the defect: prose stating a rule the field denies."
            );
            // AND THE DISCRIMINATOR ITSELF, over the same six states. `consumed_at` is what
            // the poll now publishes so a peer can separate SPENT from LAPSED without
            // parsing the sentence above — the two states whose every other field agrees.
            // Asserted as an equivalence for the same reason the note is: one arm of it can
            // be satisfied by a constant `None`, both arms cannot.
            assert_eq!(
                esc.consumed_at.is_some(),
                label == "granted, spent",
                "{label}: `consumed_at` must be set for exactly the state that spent a \
                 permit — it is the only field that separates spent from window-closed"
            );
            if claimable { saw_permitting += 1 } else { saw_refusing += 1 }
        }
        // Without this the equivalence could hold vacuously on a one-sided fixture set — the
        // failure mode where a guard passes because nothing ever entered its domain.
        assert_eq!(saw_permitting, 1, "exactly one fixture may spend");
        assert_eq!(saw_refusing, 5, "and five must not, each for a DIFFERENT reason");
    }

    #[test]
    fn only_approved_permits_a_write() {
        // The whole gate reduces to this. If any other variant ever permits, the escalation
        // becomes a formality.
        assert!(Status::Approved.permits_write());
        for s in [Status::Pending, Status::Denied, Status::Expired] {
            assert!(!s.permits_write(), "{s:?} must not permit a governance write");
        }
    }

    /// A permit granted for one act cannot be spent on another (#539).
    ///
    /// Measured before this binding existed, on a 21,000-entry chain walk replicated by a
    /// second seat: 23 of 40 claims (58%) were spent on a different act than the one
    /// approved. The worst single case was an approval to EDIT A FILE spent on a daemon
    /// restart 99 seconds after decision — an approval for a file edit, spent restarting the
    /// daemon that enforces approvals. Nothing refused it, because the join was
    /// `(plugin_id, marker, claimable)` and compared nothing to the act.
    ///
    /// `marker` cannot stand in for the act: it names the RULE that refused, not the
    /// request. That walk found 33 distinct act shapes under one `(plugin_id, marker)` key.
    /// This test uses that exact pair — same seat, same marker, same claimable window — so
    /// the ONLY thing that can refuse the substitution is the act digest.
    /// A row restored WITHOUT an act digest cannot be spent (#539).
    ///
    /// Escalations opened before act binding carry no `act_digest` on the chain, so replay
    /// gives them `None` — and `None` matches no act. They are therefore unspendable, and a
    /// member holding one must ask again.
    ///
    /// This is the deliberate migration stance and the safe direction: the alternative is a
    /// permit that predates binding retaining the fungibility binding exists to remove. The
    /// legacy population drains within one TTL, so the cost is bounded by the hour after
    /// deploy; the cost of the other choice is unbounded and invisible.
    #[test]
    fn a_replayed_row_with_no_act_digest_is_unspendable() {
        let opened = chain_entry(
            "gate_escalation_opened",
            serde_json::json!({
                "escalation_id": "legacy1", "plugin_id": "kimi-code",
                "role": "role:constellation:member", "tool_name": "Bash",
                "marker": "law_inject.py", "opened_at": T0, "expires_at": T0 + 3600,
                // no `act_digest` — this is what every pre-#539 row looks like
            }),
        );
        let decided = chain_entry(
            "gate_escalation_decided",
            serde_json::json!({
                "escalation_id": "legacy1", "plugin_id": "kimi-code", "status": "approved",
                "decided_by": "operator", "decided_role": "role:constellation:sovereign",
                "decided_via": "operator_session", "decided_at": T0 + 5,
            }),
        );
        let mut s = EscalationStore::default();
        s.rehydrate(&[opened, decided], T0 + 10);
        assert!(
            s.claim("kimi-code", "law_inject.py", Some(TEST_ACT), T0 + 10).is_none(),
            "a permit that predates act binding names no act, so it authorises none"
        );
    }

    #[test]
    fn an_approval_for_one_act_cannot_be_spent_on_another() {
        const APPROVED: &str = "Edit -> /repo/core/src/example_target.rs";
        const SUBSTITUTE: &str = "Bash -> restart the daemon";

        let mut s = EscalationStore::default();
        let e = s
            .open("claude-code", "r", "Edit", "pre_tool_use.py", Some(APPROVED), Some(APPROVED), None,
                  T0, DEFAULT_TTL_SECS)
            .unwrap();
        s.decide(&e.id, true, "operator", "role:constellation:sovereign",
                 Channel::OperatorSession, None, Some("approved"), T0 + 5)
            .unwrap();

        assert!(
            s.claim("claude-code", "pre_tool_use.py", Some(SUBSTITUTE), T0 + 10).is_none(),
            "a permit granted for a file edit must not be spendable on a daemon restart"
        );
        assert!(
            s.claim("claude-code", "pre_tool_use.py", Some(APPROVED), T0 + 11).is_some(),
            "the act it was granted for still claims it"
        );
        assert!(
            s.claim("claude-code", "pre_tool_use.py", Some(APPROVED), T0 + 12).is_none(),
            "and only once"
        );
    }

    /// THE APPROVAL BINDS A POINTER, NOT THE PAYLOAD (#1056) — and now it can bind both.
    ///
    /// Measured over 60,000 chain entries / 20 days: **63 of 122 spent approvals (52%) are
    /// `cp <scratch> <governed>`**. `act_digest` hashes the command text, so all 63 bound a
    /// FILE NAME whose contents stayed mutable for the entire claim window. Specimen with an
    /// operator in the loop, 2026-09-17: `cp /tmp/codex_hook_next.txt
    /// plugins/codex/hooks/pre_tool_use.py` approved at 21:33:56, source file rewritten at
    /// 21:38:28, and the bytes that landed were the later ones. That write was honest — the
    /// defect is that nothing in the record could distinguish it from one that was not.
    #[test]
    fn a_bound_payload_must_be_presented_again_to_claim() {
        const ACT: &str = "Bash -> cp /tmp/next.txt plugins/codex/hooks/pre_tool_use.py";
        const APPROVED_BYTES: &str = "aaaa1111";
        const SUBSTITUTED_BYTES: &str = "bbbb2222";

        let mut s = EscalationStore::default();
        let e = s
            .open_with_payload("claude-code", "r", "Bash", "pre_tool_use.py", Some(ACT), &[],
                               Some(ACT), None, Some(&stated(APPROVED_BYTES)), T0, DEFAULT_TTL_SECS)
            .unwrap();
        s.decide(&e.id, true, "operator", "role:constellation:sovereign",
                 Channel::OperatorSession, None, Some("ook"), T0 + 5)
            .unwrap();

        // The act is IDENTICAL in all three attempts. Only the bytes differ, so the act
        // digest cannot be what refuses — exactly the isolation #539's test uses one axis up.
        assert!(
            s.claim_bound("claude-code", "pre_tool_use.py", Some(ACT),
                          Some(SUBSTITUTED_BYTES), Bar::SingleApprover, T0 + 10).is_none(),
            "an approval rendered for one payload must not be spendable on another"
        );
        assert!(
            s.claim_bound("claude-code", "pre_tool_use.py", Some(ACT), None, Bar::SingleApprover, T0 + 11)
                .is_none(),
            "nor by a caller that simply stops naming the bytes — silence must not be a \
             skeleton key for a permit that bound a payload"
        );
        // POSITIVE CONTROL. Without it a store that refused every bound claim would pass.
        assert!(
            s.claim_bound("claude-code", "pre_tool_use.py", Some(ACT),
                          Some(APPROVED_BYTES), Bar::SingleApprover, T0 + 12).is_some(),
            "the bytes it was granted for still claim it"
        );
        assert!(
            s.claim_bound("claude-code", "pre_tool_use.py", Some(ACT),
                          Some(APPROVED_BYTES), Bar::SingleApprover, T0 + 13).is_none(),
            "and only once — binding the payload does not make a permit reusable"
        );
    }

    /// The daemon MEASURES the payload rather than being told it (#1056, one layer down).
    ///
    /// #1056's stated remedy was to wire `payload_sha256` through four governed shims. That
    /// is five approvals to buy a CALLER-ASSERTED field — worth what a self-report is worth,
    /// and silently back to unbound the moment a shim forgets, is wrong, or is itself the
    /// thing that has gone bad. Reading the file the act names depends on nothing the member
    /// does, costs no governed write, and cannot be forgotten.
    #[test]
    fn the_daemon_measures_the_payload_named_in_the_act() {
        use std::io::Write as _;
        let dir = std::env::temp_dir().join(format!("hestia-payload-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("next.txt");
        let mut f = std::fs::File::create(&src).unwrap();
        f.write_all(b"the bytes an operator was shown").unwrap();
        drop(f);

        let act = format!("Bash: cp {} plugins/codex/hooks/pre_tool_use.py", src.display());
        let first = EscalationStore::measured_payload_for_act(&act)
            .expect("an absolute, readable source must be measurable");
        assert_eq!(first.len(), 64, "a sha256, lowercase hex");

        // THE WHOLE POINT, as a test: rewrite the file and the measurement moves. This is the
        // 2026-09-17 specimen in miniature — approval at 21:33:56, source rewritten 21:38:28.
        std::fs::write(&src, b"different bytes entirely").unwrap();
        let second = EscalationStore::measured_payload_for_act(&act).unwrap();
        assert_ne!(first, second, "a swapped payload must measure differently");

        // And the cases that must measure NOTHING rather than guess. Each would otherwise
        // bind a permit to bytes the daemon never actually read.
        assert_eq!(
            EscalationStore::measured_payload_for_act("Bash: cp relative/src.txt plugins/x.py"),
            None,
            "a relative source resolves against a cwd the daemon does not share"
        );
        assert_eq!(
            EscalationStore::measured_payload_for_act(&format!("Bash: cp {} x", dir.display())),
            None,
            "a directory is not a payload"
        );
        assert_eq!(
            EscalationStore::measured_payload_for_act("Edit -> plugins/kimi/hooks/pre_tool_use.py"),
            None,
            "an act naming no absolute source measures nothing, and binds nothing — \
             unmeasurable acts keep exactly today's behaviour"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A caller-ASSERTED binding, for the arms that use synthetic hashes against acts the
    /// daemon cannot measure. Built through the same struct the doors use, so these tests
    /// cannot drift into asserting a shape production never produces.
    fn stated(h: &str) -> PayloadBinding {
        PayloadBinding {
            sha256: Some(h.to_string()),
            basis: "asserted",
            stated_but_not_measured: None,
        }
    }

    /// GPT'S DECISIVE FALSIFIER (#1063 convergence sweep): a caller's assertion must never
    /// substitute for a measurement, and repeating it must never satisfy a measured permit.
    ///
    /// The defect this pins: the first cut wrote `stated.or_else(|| measured)`, so a caller
    /// supplying any hash H suppressed the daemon's reading entirely. Open with H, let the
    /// source change, claim repeating H, and `claim_bound` compares H to H and spends the
    /// permit — #1056 reproduced in full, on the code written to close it. GPT's summary is
    /// the one worth keeping: a wired shim would have been LESS trustworthy than an unwired
    /// caller on this exact path.
    #[test]
    fn a_stated_hash_never_substitutes_for_the_measurement_or_satisfies_a_measured_permit() {
        use std::io::Write as _;
        let dir = std::env::temp_dir().join(format!("hestia-bind-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("payload.txt");
        let mut f = std::fs::File::create(&src).unwrap();
        f.write_all(b"bytes A, which the approver would be shown").unwrap();
        drop(f);
        let act = format!("Bash: cp {} plugins/codex/hooks/pre_tool_use.py", src.display());
        const LIE: &str = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";

        // 1+2. The caller names a hash that is NOT the bytes on disk.
        let b1 = EscalationStore::bind_payload(Some(&act), Some(LIE));
        let measured_a = EscalationStore::measured_payload_for_act(&act).unwrap();

        // 3. The measurement binds, never the assertion — and the lie is KEPT as evidence
        //    rather than discarded, because a member naming bytes that are not on disk is a
        //    fact about the asker that the approver is entitled to.
        assert_eq!(b1.sha256.as_deref(), Some(measured_a.as_str()),
                   "the daemon's reading must bind, not the caller's claim");
        assert_eq!(b1.basis, "measured");
        assert_eq!(b1.stated_but_not_measured.as_deref(), Some(LIE),
                   "and the disagreement must be observable — the whole point");

        let mut s = EscalationStore::default();
        let e = s.open_with_payload("claude-code", "r", "Bash", "pre_tool_use.py", Some(&act), &[],
                                    Some(&act), None, Some(&b1), T0, DEFAULT_TTL_SECS)
            .unwrap();
        s.decide(&e.id, true, "operator", "role:constellation:sovereign",
                 Channel::OperatorSession, None, Some("ook"), T0 + 5).unwrap();

        // 4. The source changes under the approval.
        std::fs::write(&src, b"bytes B, which nobody approved").unwrap();

        // 5+6. The caller repeats its assertion. It must NOT claim: the daemon re-measures and
        //      compares its own reading to what was bound.
        let b2 = EscalationStore::bind_payload(Some(&act), Some(LIE));
        assert!(
            s.claim_bound("claude-code", "pre_tool_use.py", Some(&act), b2.sha256.as_deref(),
                          Bar::SingleApprover, T0 + 10).is_none(),
            "repeating a caller assertion satisfied a measured permit — the bytes moved and \
             the permit spent anyway"
        );
        // And the drift is legible rather than looking like "no approval".
        let (_, bound) = s.payload_drift("claude-code", "pre_tool_use.py", Some(&act),
                                         b2.sha256.as_deref(), T0 + 10)
            .expect("the substitution must be reported as drift");
        assert_eq!(bound, measured_a);

        // THE AGREEING ARM: a caller that tells the truth is not punished for it, and the
        // basis still records that the daemon saw the bytes itself.
        std::fs::write(&src, b"bytes A, which the approver would be shown").unwrap();
        let honest = EscalationStore::bind_payload(Some(&act), Some(&measured_a));
        assert_eq!(honest.stated_but_not_measured, None, "agreement is not a disagreement");
        assert_eq!(honest.basis, "measured");
        assert!(
            s.claim_bound("claude-code", "pre_tool_use.py", Some(&act), honest.sha256.as_deref(),
                          Bar::SingleApprover, T0 + 11).is_some(),
            "the approved bytes still claim the permit"
        );

        // THE UNMEASURABLE ARM: a relative source the daemon cannot resolve falls back to the
        // assertion, and the record marks that permit as the weaker class it is rather than
        // letting it look like a measured one.
        let rel = "Bash: cp relative/src.txt plugins/codex/hooks/pre_tool_use.py";
        let weak = EscalationStore::bind_payload(Some(rel), Some(LIE));
        assert_eq!(weak.sha256.as_deref(), Some(LIE));
        assert_eq!(weak.basis, "asserted", "an unverified permit must say so");
        assert_eq!(EscalationStore::bind_payload(Some(rel), None).basis, "unbound");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The binding SHIPS AS A NO-OP, and this is the arm that proves it.
    ///
    /// Every escalation in flight when this lands bound no payload, and so does every seat
    /// whose shim has not been wired yet. If an unbound approval stopped claiming, the fleet
    /// would lose every pending permit at deploy — the flag-day failure that makes safety
    /// changes unshippable and is why they get deferred instead.
    #[test]
    fn an_escalation_that_bound_no_payload_is_claimed_exactly_as_before() {
        const ACT: &str = "Edit -> plugins/kimi/hooks/pre_tool_use.py";
        let mut s = EscalationStore::default();
        let e = s
            .open("kimi-code", "r", "Edit", "pre_tool_use.py", Some(ACT), Some(ACT), None,
                  T0, DEFAULT_TTL_SECS)
            .unwrap();
        s.decide(&e.id, true, "operator", "role:constellation:sovereign",
                 Channel::OperatorSession, None, Some("ok"), T0 + 5)
            .unwrap();
        assert_eq!(e.payload_sha256, None, "the legacy shape binds nothing");
        // A wired seat presenting a hash against an UNBOUND approval still claims: the
        // approval demanded nothing, so presenting more than nothing cannot be a mismatch.
        assert!(
            s.claim_bound("kimi-code", "pre_tool_use.py", Some(ACT), Some("cccc3333"),
                          Bar::SingleApprover, T0 + 10).is_some(),
            "an unbound approval is claimed by any payload, including a named one"
        );
    }

    /// Two asks with the same command and different bytes are TWO asks (#668 meets #1056).
    ///
    /// The de-duplicator is the other door into the same substitution: coalescing on
    /// `(plugin, marker, act_digest)` alone would hand back a petition rendered for the first
    /// payload, and an operator approving what they read as a re-ask of the pending item
    /// would be authorising bytes they never saw. The permit would be spent legitimately, by
    /// the rules, on something nobody approved — with no drift record, because no drift
    /// occurred at claim time.
    #[test]
    fn a_changed_payload_does_not_coalesce_into_the_pending_twin() {
        const ACT: &str = "Bash -> cp /tmp/next.txt plugins/codex/hooks/pre_tool_use.py";
        let mut s = EscalationStore::default();
        let first = s
            .open_or_coalesce_with_payload("claude-code", "r", "Bash", "pre_tool_use.py",
                                           Some(ACT), &[], Some(ACT), None, Some(&stated("aaaa1111")),
                                           T0, DEFAULT_TTL_SECS)
            .unwrap();
        let same = s
            .open_or_coalesce_with_payload("claude-code", "r", "Bash", "pre_tool_use.py",
                                           Some(ACT), &[], Some(ACT), None, Some(&stated("aaaa1111")),
                                           T0 + 9, DEFAULT_TTL_SECS)
            .unwrap();
        let moved = s
            .open_or_coalesce_with_payload("claude-code", "r", "Bash", "pre_tool_use.py",
                                           Some(ACT), &[], Some(ACT), None, Some(&stated("bbbb2222")),
                                           T0 + 18, DEFAULT_TTL_SECS)
            .unwrap();
        // CONTROL FIRST: identical bytes still coalesce, or this test would pass on a store
        // that had simply stopped de-duplicating — which would reintroduce #668's 1.30 ids
        // per act and cost a human a second ruling.
        assert!(
            matches!(same, Opened::Coalesced(_)),
            "the same act with the same bytes is still one ask"
        );
        assert!(
            matches!(moved, Opened::Minted(_)),
            "the same act with DIFFERENT bytes is a different ask and must mint its own id"
        );
        let (first_id, moved_id) = match (first, moved) {
            (Opened::Minted(a), Opened::Minted(b)) => (a.id, b.id),
            other => panic!("unexpected open results: {other:?}"),
        };
        assert_ne!(first_id, moved_id);
    }

    /// A SUBSTITUTED PAYLOAD MUST NOT LOOK LIKE NO APPROVAL AT ALL.
    ///
    /// If drift were silent, the member's only reading of the refusal is "nothing was
    /// approved" — so it opens another petition, a human rules a second time, and the first
    /// approval sits there unspendable for a reason nobody was ever told. That is #668's loop
    /// re-entered through a new door, and the refusal-owes-a-way-forward rule says the member
    /// must be told which fact refused it.
    #[test]
    fn payload_drift_is_distinguishable_from_no_approval() {
        const ACT: &str = "Bash -> cp /tmp/next.txt plugins/codex/hooks/pre_tool_use.py";
        const OTHER_ACT: &str = "Bash -> cp /tmp/other.txt plugins/kimi/hooks/pre_tool_use.py";
        let mut s = EscalationStore::default();
        let e = s
            .open_with_payload("claude-code", "r", "Bash", "pre_tool_use.py", Some(ACT), &[],
                               Some(ACT), None, Some(&stated("aaaa1111")), T0, DEFAULT_TTL_SECS)
            .unwrap();
        s.decide(&e.id, true, "operator", "role:constellation:sovereign",
                 Channel::OperatorSession, None, Some("ook"), T0 + 5)
            .unwrap();

        let drift = s.payload_drift("claude-code", "pre_tool_use.py", Some(ACT),
                                    Some("bbbb2222"), T0 + 10);
        let (drifted, bound) = drift.expect("substituted bytes must be reported as drift");
        assert_eq!(drifted.id, e.id, "and must name WHICH approval they failed against");
        assert_eq!(bound, "aaaa1111", "and the hash that approval actually bound");

        assert!(
            s.payload_drift("claude-code", "pre_tool_use.py", Some(ACT), Some("aaaa1111"),
                            T0 + 10).is_none(),
            "the approved bytes are not drift"
        );
        assert!(
            s.payload_drift("claude-code", "pre_tool_use.py", Some(OTHER_ACT),
                            Some("bbbb2222"), T0 + 10).is_none(),
            "a different ACT is not drift — it is simply unapproved, and saying otherwise \
             would point the member at a permit that was never theirs to spend"
        );
    }

    /// A MEMBER'S RATIONALE IS NOT AN ACT, and an approval bound to one would loop
    /// (legion review, 2026-08-21).
    ///
    /// #539 first took the digest from `stated_reason`. Correct on the gate-hook door, where
    /// the hook composes `reason` AS the act. Wrong on the member door, where
    /// `hestia_gate_escalation_open` documents `reason` as "WHY and WHAT, in the member's own
    /// words" — a rationale. Bound to that, the flow was: state a why, get approved, re-issue
    /// with the act string, be REFUSED, and open a fresh escalation. Approve that one and it
    /// happens again — unbounded, burning MAX_PENDING, and drained by no TTL.
    ///
    /// The guard is at the MINT SITE rather than on the door: `open` is the only function that
    /// mints, so "every minted row carries a digest" is structural instead of resting on an
    /// enumeration of doors. `rehydrate` does not route through `open`, so legacy rows still
    /// restore — which the migration stance needs.
    #[test]
    fn an_open_that_states_a_rationale_but_no_act_is_refused_not_minted() {
        let mut s = EscalationStore::default();
        // A member stating only a why — the exact shape the member door documents.
        let err = s
            .open("claude-code", "r", "Edit", "pre_tool_use.py",
                  None, Some("I need to close the newline bypass"), None, T0, DEFAULT_TTL_SECS)
            .unwrap_err();
        assert_eq!(
            err, OpenError::MissingField("act"),
            "an approval bound to a rationale can never be claimed, so it must not be minted"
        );
        let refusal = err.to_string();
        assert!(refusal.contains("VERBATIM"), "the refusal must say not to reconstruct the act: {refusal}");
        assert!(refusal.contains("deny text"), "the refusal must say where the canonical act comes from: {refusal}");
        assert_eq!(s.len(), 0, "and nothing was minted — no MAX_PENDING burn, no loop");

        // With the act stated, the same open succeeds and the permit is spendable.
        let e = s
            .open("claude-code", "r", "Edit", "pre_tool_use.py",
                  Some(TEST_ACT), Some("I need to close the newline bypass"), None,
                  T0, DEFAULT_TTL_SECS)
            .unwrap();
        s.decide(&e.id, true, "operator", "role:constellation:sovereign",
                 Channel::OperatorSession, None, Some("approved"), T0 + 5)
            .unwrap();
        assert!(
            s.claim("claude-code", "pre_tool_use.py", Some(TEST_ACT), T0 + 10).is_some(),
            "the act it was granted for claims it — the loop is closed"
        );
    }

    /// An approval that named no act authorises none (#539).
    #[test]
    fn an_approval_naming_no_act_cannot_be_spent() {
        let mut s = EscalationStore::default();
        let e = s
            .open("claude-code", "r", "Edit", "pre_tool_use.py", Some(TEST_ACT), None, None, T0, DEFAULT_TTL_SECS)
            .unwrap();
        s.decide(&e.id, true, "operator", "role:constellation:sovereign",
                 Channel::OperatorSession, None, Some("approved"), T0 + 5)
            .unwrap();
        assert!(
            s.claim("claude-code", "pre_tool_use.py", Some("Edit -> anything"), T0 + 10).is_none(),
            "an unnamed approval matches no act"
        );
        assert!(
            s.claim("claude-code", "pre_tool_use.py", None, T0 + 10).is_none(),
            "and stating nothing at claim time matches nothing either"
        );
    }

    #[test]
    fn a_sovereign_may_rule_a_two_bar_alone_and_the_absent_peer_is_recorded() {
        // dp, decision of record 2026-08-06: "On sovereign decisions, two-bar is an
        // invitation to participate, not a blocker."
        //
        // The measurement that forced it (#219): sovereign_plus_peer was 0 of 66 bar-met,
        // LIFETIME. Decisions are single-shot, corroborate refused decided escalations,
        // and the median ruling landed 69s after opening — faster than a mesh round trip.
        // This test is the arithmetic of that ruling: it FAILS on the old semantics.
        let mut s = EscalationStore::default();
        let e = s
            .open("claude-code", "r", "Bash", "pre_tool_use.py", Some(TEST_ACT), None, None, T0, DEFAULT_TTL_SECS)
            .unwrap();
        let id = e.id.clone();
        assert_eq!(s.get(&id).unwrap().bar, Bar::SovereignPlusPeer);

        let decided = s
            .decide(&id, true, "operator", "role:constellation:sovereign",
                    Channel::OperatorSession, None, Some("deploy the merged hook"), T0 + 10)
            .unwrap();

        assert!(decided.bar_met(), "a sovereign decision meets a two-bar alone");
        assert!(
            decided.is_claimable(T0 + 20),
            "and it PERMITS — the whole defect was an approval that granted nothing"
        );

        // The peer half survives as evidence, not as a gate.
        let p = decided.peer_participation();
        assert_eq!(p.concurred, 0);
        assert_eq!(p.dissented, 0);
        assert_eq!(p.absent, 0, "nobody was invited, so nobody is absent — absent is DERIVED");
    }

    #[test]
    fn invitation_states_require_exact_presentation_not_generic_liveness() {
        let mut s = EscalationStore::default();
        let e = s
            .open("claude-code", "r", "Bash", "pre_tool_use.py", Some(TEST_ACT), None, None, T0, DEFAULT_TTL_SECS)
            .unwrap();
        let invited: Vec<String> = [
            "watcher-live", "acting-elsewhere", "presented", "concurring", "dissenting",
            "readerless", "unreadable",
        ].iter().map(|name| name.to_string()).collect();
        s.invite(&e.id, invited.clone());
        let evidence = vec![
            serde_json::json!({"peer": "watcher-live", "mailbox_reader": true}),
            serde_json::json!({"peer": "acting-elsewhere", "mailbox_reader": true}),
            serde_json::json!({"peer": "presented", "mailbox_reader": true}),
            serde_json::json!({"peer": "concurring", "mailbox_reader": true}),
            serde_json::json!({"peer": "dissenting", "mailbox_reader": true}),
            serde_json::json!({"peer": "readerless", "mailbox_reader": false}),
            serde_json::json!({"peer": "unreadable", "mailbox_reader": null}),
        ];
        assert!(s.record_invitee_readers(&e.id, &evidence));

        assert!(s.record_presented(&e.id, "presented"));
        assert!(!s.record_presented(&e.id, "presented"), "presentation is idempotent");
        assert!(!s.record_presented(&e.id, "never-invited"), "an invitation id binds the observation");
        s.corroborate(&e.id, "concurring", "role:constellation:member", None, false, None, T0 + 1)
            .unwrap();
        s.corroborate(&e.id, "dissenting", "role:constellation:member", None, true, Some("why"), T0 + 2)
            .unwrap();

        let p = s.get(&e.id).unwrap().peer_participation();
        let state = |name: &str| p.peer_states.iter().find(|row| row.peer == name).unwrap().state;
        assert_eq!(state("watcher-live"), PeerEvidenceState::Unanswered);
        assert_eq!(state("acting-elsewhere"), PeerEvidenceState::Unanswered);
        assert_eq!(state("presented"), PeerEvidenceState::ObservedNoResponse);
        assert_eq!(state("concurring"), PeerEvidenceState::Concurred);
        assert_eq!(state("dissenting"), PeerEvidenceState::Dissented);
        assert_eq!(state("readerless"), PeerEvidenceState::Unreachable);
        assert_eq!(state("unreadable"), PeerEvidenceState::ReaderUnknown);
        assert_eq!(p.unanswered, 2);
        assert_eq!(p.observed_no_response, 1);
        assert_eq!(p.absent, 3, "the compatibility count includes both no-factor states");
        assert_eq!(p.concurred, 1);
        assert_eq!(p.dissented, 1);
    }

    #[test]
    fn exact_presentation_can_follow_an_initially_unreachable_mailbox() {
        let mut s = EscalationStore::default();
        let e = s
            .open("claude-code", "r", "Bash", "pre_tool_use.py", Some(TEST_ACT), None, None, T0, DEFAULT_TTL_SECS)
            .unwrap();
        s.invite(&e.id, vec!["late-reader".into()]);
        let evidence = vec![serde_json::json!({"peer": "late-reader", "mailbox_reader": false})];
        assert!(s.record_invitee_readers(&e.id, &evidence));
        assert_eq!(s.get(&e.id).unwrap().peer_participation().peer_states[0].state,
                   PeerEvidenceState::Unreachable);
        assert!(s.record_presented(&e.id, "late-reader"));
        let p = s.get(&e.id).unwrap().peer_participation();
        assert_eq!(p.peer_states[0].state, PeerEvidenceState::ObservedNoResponse);
        assert_eq!(p.invited_without_reader, 1, "the original delivery measurement is not rewritten");
    }

    #[test]
    fn invitation_observation_survives_rehydration_without_state_drift() {
        let mut live = EscalationStore::default();
        let e = live
            .open("claude-code", "r", "Edit", "m.py", Some("Edit -> m.py"), None, None, T0, 3600)
            .unwrap();
        live.invite(&e.id, vec!["presented".into(), "unanswered".into()]);
        let evidence = vec![
            serde_json::json!({"peer": "presented", "mailbox_reader": true}),
            serde_json::json!({"peer": "unanswered", "mailbox_reader": true}),
        ];
        assert!(live.record_invitee_readers(&e.id, &evidence));
        assert!(live.record_presented(&e.id, "presented"));
        let expected = live.get(&e.id).unwrap().peer_participation();

        let opened = chain_entry(
            "gate_escalation_opened",
            serde_json::json!({
                "escalation_id": e.id, "plugin_id": "claude-code",
                "role": "role:constellation:member", "tool_name": "Edit", "marker": "m.py",
                "opened_at": T0, "expires_at": T0 + 3600,
                "act_digest": null, "invited_peers": ["presented", "unanswered"],
                "invitation_evidence": evidence,
            }),
        );
        let presented = chain_entry(
            "gate_escalation_presented",
            serde_json::json!({"escalation_id": e.id, "presented_to": "presented"}),
        );
        let mut replayed = EscalationStore::default();
        replayed.rehydrate(&[opened, presented], T0 + 10);
        let actual = replayed.get(&e.id).unwrap().peer_participation();
        assert_eq!(actual.peer_states, expected.peer_states);
        assert_eq!(actual.unanswered, expected.unanswered);
        assert_eq!(actual.observed_no_response, expected.observed_no_response);
        assert_eq!(actual.absent, expected.absent);
    }

    /// An UNREADABLE mailbox is not a silent peer (GPT review, 2026-08-20).
    ///
    /// `has_mailbox_reader_within` used to answer `true` when the store errored, with the
    /// stated intent that "a lookup that failed must not become a specific finding about a
    /// peer." The encoding inverted the intent: for the CONDUCT question, `true` says the
    /// mailbox WAS being read when the ask went out, and an invited seat that then does not
    /// answer lands in `absent` — published as one that saw the ask and stayed silent. A
    /// failed measurement became affirmative evidence against a seat nobody could measure.
    ///
    /// Three populations, and the third must claim nothing in either direction: a null
    /// reading excuses no peer (`invited_without_reader`) and accuses none (`absent`).
    ///
    /// This test FAILS on the old semantics: with `Err => true`, `unreadable` carried
    /// `mailbox_reader: true`, sat in neither held-out set, and counted as absent.
    /// LIVE AND REPLAY MUST AGREE ABOUT AN UNREADABLE MAILBOX (legion review, 2026-08-21).
    ///
    /// The tri-state fix shipped half-wired: `invited_reader_unknown` was rebuilt by
    /// `rehydrate` and written NOWHERE on the live path, because the caller pre-split the
    /// evidence on `mailbox_reader == false` and a null row reached neither set. So the
    /// exclusion worked only after a restart, and inside the escalation's own TTL — when it
    /// is decided and when `peer_participation` is published — the defect was fully intact.
    ///
    /// legion's numbers, over ONE evidence array:
    ///
    /// ```text
    ///   LIVE      absent: 2   invited_without_reader: 1   invited_reader_unknown: 0
    ///   REPLAYED  absent: 1   invited_without_reader: 1   invited_reader_unknown: 1
    /// ```
    ///
    /// WHY MY OWN SABOTAGE ARM MISSED IT, recorded because the lesson outlives the bug: it
    /// hand-populated `e.invited_reader_unknown = vec![...]` — a state the live path never
    /// produces. A guard that constructs the value it checks tests the consumer and never the
    /// producer, and this one would have looked correct indefinitely, because it only fires
    /// when a storage read actually fails.
    ///
    /// So this pin compares the TWO DERIVATIONS against each other rather than either against
    /// a literal. It fails if they ever diverge again, whichever one is wrong.
    #[test]
    fn the_live_path_and_the_replay_path_agree_about_an_unreadable_mailbox() {
        // One evidence array: a readable seat, a measured-false seat, an unreadable seat.
        let evidence = vec![
            serde_json::json!({"peer": "readable",   "mailbox_reader": true}),
            serde_json::json!({"peer": "readerless", "mailbox_reader": false}),
            serde_json::json!({"peer": "unreadable", "mailbox_reader": null}),
        ];
        let invited: Vec<String> =
            ["readable", "readerless", "unreadable"].iter().map(|s| s.to_string()).collect();

        // LIVE: open, invite, record — exactly what `open_escalation` does.
        let mut live = EscalationStore::default();
        let e = live
            .open("claude-code", "r", "Edit", "m.py", Some("Edit -> m.py"), None, None, T0, 3600)
            .unwrap();
        live.invite(&e.id, invited.clone());
        assert!(live.record_invitee_readers(&e.id, &evidence));
        let l = live.get(&e.id).unwrap().peer_participation();

        // REPLAY: the same evidence, restored from a chain entry.
        let mut replayed = EscalationStore::default();
        let opened = chain_entry(
            "gate_escalation_opened",
            serde_json::json!({
                "escalation_id": e.id, "plugin_id": "claude-code",
                "role": "role:constellation:member", "tool_name": "Edit", "marker": "m.py",
                "opened_at": T0, "expires_at": T0 + 3600,
                "act_digest": null,
                "invited_peers": invited,
                "invitation_evidence": evidence,
            }),
        );
        replayed.rehydrate(&[opened], T0 + 10);
        let r = replayed.get(&e.id).unwrap().peer_participation();

        assert_eq!(
            (l.absent, l.invited_without_reader, l.invited_reader_unknown),
            (r.absent, r.invited_without_reader, r.invited_reader_unknown),
            "live and replay must derive the same three numbers from the same evidence — \
             live={:?} replayed={:?}",
            (l.absent, l.invited_without_reader, l.invited_reader_unknown),
            (r.absent, r.invited_without_reader, r.invited_reader_unknown),
        );
        assert_eq!(l.invited_reader_unknown, 1, "the unreadable seat is held out on BOTH paths");
        assert_eq!(l.absent, 1, "only the seat that was READ and did not answer is absent");
    }

    #[test]
    fn an_unreadable_mailbox_is_neither_absent_nor_readerless() {
        let mut s = EscalationStore::default();
        let e = s
            .open("claude-code", "r", "Bash", "pre_tool_use.py", Some("Bash -> the seat gate script"), None, None, T0, DEFAULT_TTL_SECS)
            .unwrap();
        let mut e = s.get(&e.id).unwrap().clone();
        e.invited_peers = vec![
            "readable".to_string(),
            "readerless".to_string(),
            "unreadable".to_string(),
        ];
        // The two MEASURED outcomes, as the open writer records them.
        e.invited_without_reader = vec!["readerless".to_string()];
        // The third: the store could not answer for this seat.
        e.invited_reader_unknown = vec!["unreadable".to_string()];

        let p = e.peer_participation();

        assert_eq!(p.invited.len(), 3);
        assert_eq!(
            p.invited_without_reader, 1,
            "a measurement that came back negative"
        );
        assert_eq!(
            p.invited_reader_unknown, 1,
            "a measurement that did not happen — reported as a fact about the INSTRUMENT"
        );
        assert_eq!(
            p.absent, 1,
            "only the seat whose mailbox was READ and did not answer is absent; \
             the unreadable one is held out, which is the whole fix"
        );
    }

    /// One peer's answer must not cancel a DIFFERENT peer's silence.
    ///
    /// codex's review of PR#454 (the change that first held readerless invitees out of
    /// `absent`) named the hole in that change: it subtracted a GLOBAL factor count from a
    /// REDUCED population, so the two numbers were about different sets of seats. The
    /// specimen it prescribed, run verbatim here — invite a readerless seat and a readable
    /// one, flag only the readerless seat, let only the readerless seat answer.
    ///
    /// The late reader is not hypothetical: `corroborate` expressly admits a factor after the
    /// decision, which is precisely the window in which a watcher that was not running at
    /// invite time starts and reads its queue. Under the subtraction that answer drove
    /// `absent` to 0, so the record said every invited seat had participated while the seat
    /// with a live mailbox had never looked — the exact confusion the field was added to end,
    /// reintroduced one layer in.
    #[test]
    fn a_late_readers_answer_cannot_hide_a_readable_peers_absence() {
        let mut s = EscalationStore::default();
        let e = s
            .open("claude-code", "r", "Bash", "pre_tool_use.py", Some(TEST_ACT), None, None, T0, DEFAULT_TTL_SECS)
            .unwrap();
        let id = e.id.clone();
        s.invite(&id, vec!["late-reader".into(), "readable-but-absent".into()]);
        // Evidence form (the signature now takes the array whole): "late-reader" is the
        // seat whose mailbox measured FALSE at invite time.
        s.record_invitee_readers(
            &id,
            &[serde_json::json!({"peer": "late-reader", "mailbox_reader": false})],
        );

        // Nothing has landed yet: one flagged, one genuinely awaited.
        let p = s.get(&id).unwrap().peer_participation();
        assert_eq!((p.absent, p.invited_without_reader), (1, 1), "{p:?}");

        // The flagged seat's watcher starts and it answers. Its own row leaves `absent`
        // untouched — it was never counted there — and, critically, does not consume the
        // other seat's.
        let after = s
            .corroborate(&id, "late-reader", "role:constellation:member", None, false,
                         Some("read the queue late, concur"), T0 + 30)
            .unwrap()
            .peer_participation();
        assert_eq!(after.concurred, 1, "the late answer is still counted as evidence: {after:?}");
        assert_eq!(
            after.absent, 1,
            "`readable-but-absent` has a reader and has said nothing — one answer from a \
             DIFFERENT seat must not report it as participating: {after:?}"
        );

        // Same defect, other cause: a peer nobody invited is real evidence, and it is not an
        // invited seat's absence either. `absent` is a fact about the invitation list.
        let uninvited = s
            .corroborate(&id, "a-passing-probe", "role:constellation:member", None, false,
                         Some("was not asked, looked anyway"), T0 + 40)
            .unwrap()
            .peer_participation();
        assert_eq!(uninvited.concurred, 2, "recorded as the evidence it is: {uninvited:?}");
        assert_eq!(
            uninvited.absent, 1,
            "but it cannot stand in for the seat that WAS asked: {uninvited:?}"
        );

        // And when the awaited seat finally answers, absence closes — by identity.
        let done = s
            .corroborate(&id, "readable-but-absent", "role:constellation:member", None, true,
                         Some("looked, and disagree"), T0 + 50)
            .unwrap()
            .peer_participation();
        assert_eq!((done.absent, done.dissented), (0, 1), "{done:?}");
    }

    /// The two deciding surfaces must answer the same question, because the last time they
    /// did not, the fix went to the wrong one.
    ///
    /// #219 added `bar`/`bar_met`/`permits_write` to the MCP arbitrate reply. The operator
    /// HTTP reply kept returning `{escalation_id, status, witnessEntryHash}` — and that is
    /// the surface that rules: 207 of 210 decided escalations on this chain came through
    /// `operator_session`, 3 through `peer_member` (private deployment census).
    ///
    /// This exercises `decision_reply` directly. It does NOT drive the axum route, so it
    /// proves the shared answer is correct, not that the route calls it —
    /// `the_operator_route_still_reads_the_shared_answer` covers that half, differently and
    /// more weakly.
    #[test]
    /// AN APPROVAL BOUND TO NO ACT CAN NEVER BE SPENT, so it must not be advertised.
    ///
    /// #539's `claim()` digest arm is `(Some(bound), Some(asked)) => bound == asked, _ =>
    /// false` — `None == None` is explicitly NOT a match. `is_claimable` does not know that;
    /// it answers four other conjuncts. So after #539 the listing had to stop using
    /// `is_claimable` alone, or it would advertise rows that are permanently unspendable —
    /// the exact "permits_write=true and unclaimable" confusion this surface exists to end.
    ///
    /// The control arm is the pair: same store, same member, same window, differing ONLY in
    /// whether an act was named. If both appeared, the filter would be inert.
    fn an_approval_bound_to_no_act_is_never_advertised() {
        let mut s = EscalationStore::default();

        // Bound to an act — spendable, so it belongs in the listing.
        let bound = s
            .open("claude-code", "r", "Bash", "m-bound", Some("Bash -> probe"), None, None,
                  T0, DEFAULT_TTL_SECS)
            .unwrap();
        let bound_id = bound.id.clone();
        s.decide(&bound_id, true, "operator", "role:constellation:sovereign",
                 Channel::OperatorSession, None, Some("proceed"), T0 + 5)
            .unwrap();

        let listed: Vec<String> = s
            .claimable_for("claude-code", T0 + 10)
            .iter()
            .map(|e| e.id.clone())
            .collect();
        assert_eq!(listed, vec![bound_id.clone()], "an act-bound approval is spendable");

        // CONTROL: strip the digest from that same approval. Every other conjunct is
        // untouched, so `is_claimable` still says yes — and the listing must still say no.
        s.by_id.get_mut(&bound_id).unwrap().act_digest = None;
        assert!(
            s.by_id[&bound_id].is_claimable(T0 + 10),
            "control precondition: is_claimable must STILL be true, or this test proves \
             nothing about the act filter"
        );
        assert!(
            s.claimable_for("claude-code", T0 + 10).is_empty(),
            "an approval carrying no act digest can never be claimed by any act, so \
             advertising it tells a member to re-issue a write that claim() will refuse"
        );
    }


    #[test]
    /// A LIVE MEMBER SEES ONLY WHAT IT COULD ACTUALLY SPEND (#366).
    ///
    /// The control arm is the point: past the claim horizon the listing must go EMPTY.
    /// Advertising a dead grant would send a member to re-issue a write `claim()` refuses —
    /// the same failure this closes, wearing the opposite mask.
    fn a_live_member_sees_only_the_approvals_it_could_actually_spend() {
        let mut s = EscalationStore::default();

        let a = s
            .open("claude-code", "r", "Bash", "marker-a",
                  Some("Bash -> marker-a"), None, None, T0, DEFAULT_TTL_SECS)
            .unwrap();
        let aid = a.id.clone();
        s.decide(&aid, true, "operator", "role:constellation:sovereign",
                 Channel::OperatorSession, None, Some("proceed"), T0 + 5)
            .unwrap();

        let b = s
            .open("claude-code", "r", "Bash", "marker-b",
                  Some("Bash -> marker-b"), None, None, T0, DEFAULT_TTL_SECS)
            .unwrap();

        let c = s
            .open("kimi-code", "r", "Bash", "marker-c",
                  Some("Bash -> marker-c"), None, None, T0, DEFAULT_TTL_SECS)
            .unwrap();
        let cid = c.id.clone();
        s.decide(&cid, true, "operator", "role:constellation:sovereign",
                 Channel::OperatorSession, None, Some("proceed"), T0 + 5)
            .unwrap();

        let mine: Vec<String> = s
            .claimable_for("claude-code", T0 + 10)
            .iter()
            .map(|e| e.id.clone())
            .collect();
        assert_eq!(mine, vec![aid], "only my own DECIDED approval");
        assert!(!mine.contains(&b.id), "a PENDING escalation is not spendable");
        assert!(!mine.contains(&cid), "a peer's approval is not mine to spend");

        let past = T0 + 5 + APPROVAL_CLAIM_WINDOW_SECS + 1;
        assert!(
            s.claimable_for("claude-code", past).is_empty(),
            "past the claim horizon this must go empty — advertising a dead grant sends the \
             member to re-issue a write that claim() will refuse"
        );
    }

    #[test]
    fn one_answer_serves_both_deciding_surfaces() {
        let mut s = EscalationStore::default();
        let e = s
            .open("claude-code", "r", "Bash", "pre_tool_use.py", Some(TEST_ACT), None, None, T0, DEFAULT_TTL_SECS)
            .unwrap();
        let id = e.id.clone();
        let decided = s
            .decide(&id, true, "operator", "role:constellation:sovereign",
                    Channel::OperatorSession, None, Some("proceed"), T0 + 5)
            .unwrap();

        let r = decided.decision_reply(T0 + 6);
        // The three fields the operator surface has never carried.
        assert!(r.get("bar").is_some(), "name the criterion: {r}");
        assert_eq!(r.get("bar_met").and_then(serde_json::Value::as_bool), Some(true));
        assert_eq!(
            r.get("permits_write").and_then(serde_json::Value::as_bool),
            Some(true),
            "an approval that IS claimable must say so: {r}"
        );
        // The reply must agree with the enforcement, not merely resemble it.
        assert_eq!(
            r.get("permits_write").and_then(serde_json::Value::as_bool).unwrap(),
            decided.is_claimable(T0 + 6),
            "the reported answer and `is_claimable` are one predicate or they will diverge"
        );
    }

    /// `permits_write` must track `is_claimable` ACROSS THE TWO CONJUNCTS THAT MOVE.
    ///
    /// WHY A SECOND TEST, when `one_answer_serves_both_deciding_surfaces` already asserts
    /// `permits_write == is_claimable`: because it asserts it at ONE instant, on a fresh
    /// unspent approval, six seconds after the grant. Both conjuncts that can differ —
    /// `consumed_at.is_none()` and `now < decided_horizon()` — are trivially satisfied
    /// there, so that equality held for a `permits_write` that did not contain either of
    /// them, and could not have. The field took no clock at all. A time-independent
    /// predicate cannot equal a time-dependent one except on the sub-domain where the
    /// time-dependent conjuncts are constant, and that test picked exactly that sub-domain.
    /// It named the divergence in its own failure message — "one predicate or they will
    /// diverge" — and was structurally incapable of observing it.
    ///
    /// So this samples the axis instead of a point, and asserts the equality at each
    /// sample. Sabotage arm: restore `permits_write` to the old two-conjunct form
    /// (`stored_status() == Approved && bar_met`) and the horizon and spent samples below
    /// both go red; the fresh sample stays green, which is the whole reason the old pin
    /// passed.
    #[test]
    fn permits_write_tracks_the_two_conjuncts_that_move() {
        let mut s = EscalationStore::default();
        let e = s
            .open("claude-code", "r", "Bash", "pre_tool_use.py", Some(TEST_ACT), None, None, T0, DEFAULT_TTL_SECS)
            .unwrap();
        let id = e.id.clone();
        let decided = s
            .decide(&id, true, "operator", "role:constellation:sovereign",
                    Channel::OperatorSession, None, Some("proceed"), T0 + 5)
            .unwrap();

        // --- sample 1: inside the window. The only point the old pin ever looked at.
        let live = decided.decision_reply(T0 + 6);
        assert_eq!(live["permits_write"], serde_json::json!(true));
        assert_eq!(live["granted"], serde_json::json!(true));
        assert_eq!(
            live["claim_window_secs_remaining"],
            serde_json::json!(APPROVAL_CLAIM_WINDOW_SECS - 1),
            "the countdown is anchored at the GRANT, not the open: {live}"
        );

        // --- sample 2: one second past the claim horizon. `granted` is unchanged forever;
        // `permits_write` is not, and this is the interval in which a spent-or-stale permit
        // was published as live.
        let past = T0 + 5 + APPROVAL_CLAIM_WINDOW_SECS + 1;
        assert!(!decided.is_claimable(past), "the enforcement refuses here");
        let stale = decided.decision_reply(past);
        assert_eq!(
            stale["permits_write"], serde_json::json!(false),
            "past the horizon the reporting surface must refuse too: {stale}"
        );
        assert_eq!(
            stale["granted"], serde_json::json!(true),
            "the decision fact does not decay — it is still an approval that met its bar"
        );
        assert_eq!(stale["claim_window_secs_remaining"], serde_json::json!(0));
        assert!(
            stale["note"].as_str().unwrap().contains("CLAIM WINDOW HAS CLOSED"),
            "and the note must name WHICH conjunct failed: {stale}"
        );

        // --- sample 3: SPENT, well inside the window. The other moving conjunct, and the
        // one that produced the false publication on 2026-08-18: a permit already claimed,
        // polled back as live.
        let claimed = s
            .claim("claude-code", "pre_tool_use.py", Some(TEST_ACT), T0 + 10)
            .expect("the approval is claimable at T0+10, so the claim must find it");
        assert_eq!(claimed.consumed_at, Some(T0 + 10), "and the claim spends it");
        let spent = s.get(&id).unwrap().decision_reply(T0 + 11);
        assert_eq!(
            spent["permits_write"], serde_json::json!(false),
            "a SPENT approval permits nothing, one second later and 589s inside the \
             window — the case `secs_remaining` cannot see: {spent}"
        );
        assert_eq!(spent["granted"], serde_json::json!(true));
        assert!(
            spent["note"].as_str().unwrap().contains("ALREADY BEEN CLAIMED"),
            "name this conjunct too: {spent}"
        );

        // --- the invariant, asserted on the whole axis rather than at a point.
        let e_final = s.get(&id).unwrap();
        for offset in [0u64, 1, 6, 11, 300, 599, 600, 601, 4200] {
            let now = T0 + offset;
            assert_eq!(
                e_final.decision_reply(now)["permits_write"],
                serde_json::json!(e_final.is_claimable(now)),
                "reporting and enforcement are one predicate at every sample, or they are \
                 not one predicate at all (offset {offset})"
            );
        }
    }

    /// #366: the asker's exact re-issue observes its own grant, and only that grant. A grant
    /// ruled at T0+5 and never observed is lapsed at T0+1200 (decided_at + 600); before this,
    /// its byte-identical re-issue found nothing claimable and minted a duplicate petition.
    /// Arms: another session, another act, another marker observe nothing; the asker's
    /// re-issue observes exactly the matching row and leaves a sibling grant of the same
    /// session unarmed; and the outer cap (`expires_at + 600`) still holds after observation.
    #[test]
    fn a_reissue_observes_only_its_own_matching_grant() {
        let mut s = EscalationStore::default();
        let open = |s: &mut EscalationStore, marker: &str, act: &str, host: &str| {
            let id = s
                .open("claude-code", "r", "Bash", marker, Some(act), None, None, T0, DEFAULT_TTL_SECS)
                .unwrap()
                .id;
            assert!(s.record_seat_keys(&id, None, Some(host), None));
            s.decide(&id, true, "operator", "role:constellation:sovereign",
                     Channel::OperatorSession, None, Some("k"), T0 + 5)
                .unwrap();
            id
        };
        let id = open(&mut s, "pre_tool_use.py", TEST_ACT, "hs-asker");
        let other_act = open(&mut s, "pre_tool_use.py", "Edit -> /repo/other.rs", "hs-asker");
        let late = T0 + 1200;
        assert!(!s.get(&id).unwrap().is_claimable(late), "precondition: lapsed unobserved");

        assert!(s.observe_reissue("claude-code", "hs-sibling", "pre_tool_use.py", Some(TEST_ACT), late).is_empty(),
                "a sibling session's identical re-issue observes nothing");
        assert!(s.observe_reissue("claude-code", "hs-asker", "pre_tool_use.py", Some("Bash: rm -rf /"), late).is_empty(),
                "a different act observes nothing");
        assert!(s.observe_reissue("claude-code", "hs-asker", "other.py", Some(TEST_ACT), late).is_empty(),
                "a different marker observes nothing");
        assert!(s.observe_reissue("codex", "hs-asker", "pre_tool_use.py", Some(TEST_ACT), late).is_empty(),
                "another member observes nothing");
        assert!(s.observe_reissue("claude-code", "hs-asker", "pre_tool_use.py", None, late).is_empty(),
                "an unnamed act observes nothing");
        assert_eq!(s.get(&id).unwrap().observed_at, None);

        assert_eq!(s.observe_reissue("claude-code", "hs-asker", "pre_tool_use.py", Some(TEST_ACT), late),
                   vec![id.clone()]);
        assert!(s.get(&id).unwrap().is_claimable(late), "observed at the re-issue: claimable again");
        assert_eq!(s.get(&other_act).unwrap().observed_at, None,
                   "re-issuing one act never starts the fuse of another");
        let claimed = s.claim("claude-code", "pre_tool_use.py", Some(TEST_ACT), late).expect("claims");
        assert_eq!(claimed.id, id);

        // Outer cap: observation never stretches a grant past expires_at + 600.
        let capped = open(&mut s, "cap.py", TEST_ACT, "hs-asker");
        let past = s.get(&capped).unwrap().expires_at + APPROVAL_CLAIM_WINDOW_SECS + 1;
        assert_eq!(s.observe_reissue("claude-code", "hs-asker", "cap.py", Some(TEST_ACT), past),
                   vec![capped.clone()], "observed (mark_observed does not read the clock)…");
        assert!(!s.get(&capped).unwrap().is_claimable(past), "…but not claimable past the cap");
    }

    /// Observation must not re-arm a SPENT permit. `mark_observed` read four conjuncts and
    /// `is_claimable` reads four, and they were not the same four: observation never read
    /// `consumed_at`, so the asker seat's first attributed poll AFTER its own claim stamped
    /// `observed_at`, moved `decided_horizon()` to now+600 and answered
    /// `observation_started_claim_window: true` with a fresh countdown about a permit that
    /// could never be claimed again (live on `cd0f8128ee32c02f`, 2026-09-01 06:10Z).
    ///
    /// This is ALSO the first test in the tree to call `mark_observed` at all — the #667
    /// fuse shipped with its behaviour asserted only in prose. Sabotage arm: drop the
    /// `consumed_at.is_none()` conjunct and the first assertion goes red.
    #[test]
    fn observation_does_not_revive_a_spent_permit() {
        let mut s = EscalationStore::default();
        let e = s
            .open("claude-code", "r", "Bash", "pre_tool_use.py", Some(TEST_ACT), None, None, T0, DEFAULT_TTL_SECS)
            .unwrap();
        let id = e.id.clone();
        s.decide(&id, true, "operator", "role:constellation:sovereign",
                 Channel::OperatorSession, None, Some("k"), T0 + 5)
            .unwrap();
        let claimed = s
            .claim("claude-code", "pre_tool_use.py", Some(TEST_ACT), T0 + 70)
            .expect("claimable at T0+70");
        assert_eq!(claimed.consumed_at, Some(T0 + 70));

        // The asker seat polls its own row two minutes after spending it.
        let observed = s.mark_observed(&id, "claude-code", T0 + 190);
        assert!(!observed, "a spent permit has no claimable future to observe");
        let e = s.get(&id).unwrap();
        assert_eq!(e.observed_at, None, "and the record must not carry a stamp for it");
        assert_eq!(
            e.claim_window_secs_remaining(T0 + 190),
            Some(APPROVAL_CLAIM_WINDOW_SECS - 185),
            "the countdown stays anchored at the GRANT, not restarted at the poll: {:?}",
            e.decision_reply(T0 + 190)
        );
        assert!(!e.is_claimable(T0 + 190));

        // Control: the same poll on an UNSPENT sibling does start the fuse (the #667 contract).
        let u = s
            .open("claude-code", "r", "Bash", "other_marker.py", Some("Edit -> /repo/other.rs"), None, None, T0, DEFAULT_TTL_SECS)
            .unwrap();
        let uid = u.id.clone();
        s.decide(&uid, true, "operator", "role:constellation:sovereign",
                 Channel::OperatorSession, None, Some("k"), T0 + 5)
            .unwrap();
        assert!(s.mark_observed(&uid, "claude-code", T0 + 190), "unspent: observation arms the fuse");
        assert_eq!(s.get(&uid).unwrap().observed_at, Some(T0 + 190));
        assert_eq!(
            s.get(&uid).unwrap().claim_window_secs_remaining(T0 + 190),
            Some(APPROVAL_CLAIM_WINDOW_SECS),
            "the unspent control's window restarts at the poll"
        );
    }

    /// An approval short of the bar must say it permits nothing — the class #219 found, kept
    /// under test after #226 narrowed it.
    ///
    /// #226 made `SovereignPlusPeer` read the sovereign conjunct alone, so an operator's own
    /// approval now meets it and this class is CLOSED for that bar going forward. It is not
    /// closed retroactively and it was not closed on the box: the daemon serving this fleet
    /// was still built from a pre-#226 commit 42 minutes after #226 merged, and four more
    /// `sovereign_plus_peer` approvals were granted in that gap with `bar_met: false`. So the
    /// warning path stays pinned against a bar that genuinely is not met.
    #[test]
    fn an_approval_that_meets_no_bar_reports_that_it_permits_nothing() {
        let mut s = EscalationStore::default();
        let e = s
            .open("claude-code", "r", "Bash", "pre_tool_use.py", Some(TEST_ACT), None, None, T0, DEFAULT_TTL_SECS)
            .unwrap();
        let id = e.id.clone();
        s.decide(&id, true, "operator", "role:constellation:sovereign",
                 Channel::OperatorSession, None, Some("proceed"), T0 + 5)
            .unwrap();
        // Strip the evidence, keeping the grant: the shape a replay restores when the
        // `factors_present` array is missing, and the shape `is_claimable` refuses.
        let hollow = {
            let x = s.by_id.get_mut(&id).unwrap();
            x.factors.clear();
            x.clone()
        };
        let r = hollow.decision_reply(T0 + 6);
        assert_eq!(r.get("bar_met").and_then(serde_json::Value::as_bool), Some(false));
        assert_eq!(r.get("permits_write").and_then(serde_json::Value::as_bool), Some(false));
        assert!(
            r.get("note").and_then(serde_json::Value::as_str).unwrap().contains("does NOT permit"),
            "silence here is what cost 63 approvals: {r}"
        );
        assert!(!hollow.is_claimable(T0 + 6), "and the enforcement agrees");
    }

    /// "Nobody was invited" must be VISIBLE, not inferred from an absent field.
    ///
    /// #226 retained the peer conjunct as evidence via `peer_participation()`, on the
    /// reasoning that the bar "still shapes WHO IS ASKED and what is recorded". Neither half
    /// was true when this test was written: `invited_peers` had no production writer (`open`
    /// and `rehydrate` both set `Vec::new()`), and `peer_participation()` had no production
    /// reader at all. Censused over 111,620 chain entries: NO key on any
    /// `gate_escalation_opened` or `_decided` payload named an invited peer, across 317 opens.
    ///
    /// BOTH halves have since landed, and this doc kept asserting the gap in the present tense
    /// while the body below already called `invite()` and named it "the production writer".
    /// What the test still pins is the SHAPE, not the absence: a freshly `open`ed escalation
    /// invites nobody, so an empty `invited` with `absent: 0` reads "nobody was asked". The
    /// failure to guard against is a future writer populating `invited` from a roster WITHOUT
    /// sending anything — that would make the record assert an invitation that was never
    /// issued.
    #[test]
    fn an_uninvited_peer_reads_as_uninvited_not_as_agreement() {
        let mut s = EscalationStore::default();
        let e = s
            .open("claude-code", "r", "Bash", "pre_tool_use.py", Some(TEST_ACT), None, None, T0, DEFAULT_TTL_SECS)
            .unwrap();
        assert!(
            e.invited_peers.is_empty(),
            "no production path invites anyone yet — if this fails, an invitation is being \
             RECORDED and the test that must accompany it is 'a notice was sent'"
        );
        let id = e.id.clone();
        let decided = s
            .decide(&id, true, "operator", "role:constellation:sovereign",
                    Channel::OperatorSession, None, Some("proceed"), T0 + 5)
            .unwrap();

        let p = decided.decision_reply(T0 + 6);
        let part = p.get("peer_participation").expect("participation must be ON the reply");
        assert_eq!(part.get("invited").and_then(serde_json::Value::as_array).unwrap().len(), 0);
        assert_eq!(part.get("concurred").and_then(serde_json::Value::as_u64), Some(0));
        assert_eq!(
            part.get("absent").and_then(serde_json::Value::as_u64),
            Some(0),
            "absent is derived from invited — nobody asked means nobody absent, NOT nobody \
             missing"
        );
    }

    /// The weak half of the parity check, and labelled weak on purpose.
    ///
    /// `operator_gate_escalation` is an axum handler over `SharedState`; driving it here would
    /// need a daemon fixture this module does not have. So this reads the source and asserts
    /// the operator route still routes through the shared answer. It is LEXICAL: it proves a
    /// call is written, not that it is reached, and a rename defeats it.
    ///
    /// It earns its place by being the only assertion in this file that goes RED on `main`
    /// today — the others cannot even compile there, and a compile error is not a measurement
    /// of the defect.
    ///
    /// IT COMMENTS OUT THE COMMENTS FIRST, and that line is the whole reason this test is
    /// trustworthy. The first version matched `contains("decision_reply")` against the raw
    /// source. Sabotaged — call deleted, route rebuilt as the bare pre-#219 literal — it
    /// still passed, because the explanatory comment ABOVE the call says the word
    /// `decision_reply`. The guard was certifying that someone had written *about* the shared
    /// answer, which is exactly the property a drifting reimplementation would preserve: a
    /// future author who rebuilds the literal will almost certainly leave the comment
    /// explaining why they shouldn't. Match the CALL, on comment-free source.
    #[test]
    fn the_operator_route_still_reads_the_shared_answer() {
        let src = include_str!("http.rs");
        let start = src
            .find("async fn operator_gate_escalation")
            .expect("the operator decide route must still exist under this name");
        let body = &src[start..];
        let end = body.find("\n}\n").map(|i| i + 3).unwrap_or(body.len());
        let code: String = body[..end]
            .lines()
            .map(|l| match l.find("//") {
                Some(i) => &l[..i],
                None => l,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            code.contains(".decision_reply("),
            "the operator decide route builds its own reply again. That is the exact drift \
             #219 left behind: the chain records `bar`/`bar_met` and the decider is told \
             neither, on the path that rules 207 of 210 escalations."
        );
    }

    #[test]
    fn dissent_is_recorded_and_does_not_veto() {
        // "a mechanism to surface dissent to the live UI" — evidence for review, never a
        // brake on the sovereign. A dissent that could block would make the invitation a
        // blocker again by the back door.
        let mut s = EscalationStore::default();
        let e = s
            .open("claude-code", "r", "Bash", "pre_tool_use.py", Some(TEST_ACT), None, None, T0, DEFAULT_TTL_SECS)
            .unwrap();
        let id = e.id.clone();
        s.decide(&id, true, "operator", "role:constellation:sovereign",
                 Channel::OperatorSession, None, Some("proceed"), T0 + 5)
            .unwrap();

        // Invited seats, plural — dp: "should invitation go out to more than one peer?
        // i think yes."
        //
        // Through `invite()`, the production writer. This line used to reach into `by_id`
        // directly, and that WAS the whole population of writers: `invited_peers` was set
        // nowhere else in the crate, so this assertion passed on an invitation no escalation
        // outside a test could ever have.
        assert!(s.invite(&id, vec!["kimi-code".to_string(), "codex".to_string()]));

        let after = s
            .corroborate(&id, "kimi-code", "role:constellation:member", None, true, Some("recorded dissent"), T0 + 90)
            .expect("a peer may participate AFTER the decision — that is what invitation means");

        assert!(after.is_claimable(T0 + 95), "dissent records; it does not veto");
        let p = after.peer_participation();
        assert_eq!(p.dissented, 1, "the disagreement is on the record");
        assert_eq!(p.concurred, 0);
        assert_eq!(p.absent, 1, "codex was invited and has not answered — not the same as declining");
    }

    #[test]
    fn unknown_id_reads_as_expired_not_as_an_error() {
        let s = EscalationStore::default();
        // Fail closed: a daemon restart drops the store, and every in-flight escalation must
        // then read as denied rather than as something the hook should keep waiting on.
        assert_eq!(s.status_of("deadbeefdeadbeef", T0), Status::Expired);
        assert!(!s.status_of("deadbeefdeadbeef", T0).permits_write());
    }

    #[test]
    fn pending_becomes_expired_on_the_clock_alone() {
        let (s, id) = store_with_one();
        assert_eq!(s.status_of(&id, T0), Status::Pending);
        assert_eq!(s.status_of(&id, T0 + 119), Status::Pending);
        // No sweep has run; the deadline alone decides. A stalled daemon cannot leave a dead
        // escalation looking live.
        assert_eq!(s.status_of(&id, T0 + 120), Status::Expired);
        assert_eq!(s.get(&id).unwrap().stored_status(), Status::Pending);
    }

    #[test]
    fn approval_after_the_deadline_is_refused() {
        let (mut s, id) = store_with_one();
        let err = s
            .decide(&id, true, "dp", "role:constellation:sovereign", Channel::LocalCli, None, None, T0 + 121)
            .expect_err("late approval must be refused");
        assert_eq!(err, DecideError::Expired);
        // And it did not mutate: the record still says nobody decided.
        assert_eq!(s.status_of(&id, T0 + 121), Status::Expired);
        assert!(s.get(&id).unwrap().decided_by.is_none());
    }

    #[test]
    fn decisions_are_single_shot() {
        let (mut s, id) = store_with_one();
        s.decide(&id, false, "dp", "role:constellation:sovereign", Channel::LocalCli, None, Some("not now"), T0 + 5)
            .expect("first decision");
        let err = s
            .decide(&id, true, "dp", "role:constellation:sovereign", Channel::LocalCli, None, None, T0 + 6)
            .expect_err("a deny must not be upgradable to an approve");
        assert_eq!(err, DecideError::AlreadyDecided(Status::Denied));
        assert_eq!(s.status_of(&id, T0 + 6), Status::Denied);
    }

    #[test]
    fn a_decided_escalation_keeps_its_verdict_past_the_deadline() {
        // Expiry applies to UNDECIDED escalations only. An approval at T+5 must not silently
        // become a deny at T+121 — the hook may still be mid-write.
        let (mut s, id) = store_with_one();
        s.decide(&id, true, "dp", "role:constellation:sovereign", Channel::OperatorSession, None, None, T0 + 5)
            .expect("approve");
        assert_eq!(s.status_of(&id, T0 + 5_000), Status::Approved);
    }

    #[test]
    fn the_channel_is_recorded_and_the_two_are_not_interchangeable() {
        let (mut s, id) = store_with_one();
        let e = s
            .decide(&id, true, "dp", "role:constellation:sovereign", Channel::LocalCli, None, None, T0 + 1)
            .expect("approve");
        // A same-UID CLI approval and an authenticated operator session are both "approved" and
        // are NOT the same evidence. If this ever collapses to one value, the record loses the
        // only thing that distinguishes them.
        assert_eq!(e.decided_via, Some(Channel::LocalCli));
        assert_ne!(Channel::LocalCli, Channel::OperatorSession);
    }

    #[test]
    fn required_fields_are_required() {
        let mut s = EscalationStore::default();
        assert_eq!(
            s.open("", "r", "Edit", "gate.py", Some(TEST_ACT), None, None, T0, 120).unwrap_err(),
            OpenError::MissingField("plugin_id")
        );
        assert_eq!(
            s.open("claude-code", "r", "", "gate.py", Some(TEST_ACT), None, None, T0, 120).unwrap_err(),
            OpenError::MissingField("tool_name")
        );
        assert_eq!(
            s.open("claude-code", "r", "Edit", "   ", Some(TEST_ACT), None, None, T0, 120).unwrap_err(),
            OpenError::MissingField("marker")
        );
    }

    #[test]
    fn a_flood_is_refused_and_expired_entries_do_not_hold_the_quota() {
        let mut s = EscalationStore::default();
        for i in 0..MAX_PENDING {
            s.open("claude-code", "r", "Edit", &format!("f{i}.py"), Some(TEST_ACT), None, None, T0, 120)
                .expect("under the cap");
        }
        assert_eq!(
            s.open("claude-code", "r", "Edit", "one-too-many.py", Some(TEST_ACT), None, None, T0, 120)
                .unwrap_err(),
            OpenError::TooManyPending(MAX_PENDING)
        );
        // Once they lapse, the quota frees — otherwise a member's own timeouts would lock it out
        // of ever escalating again, which is a deny with no decision behind it.
        s.open("claude-code", "r", "Edit", "later.py", Some(TEST_ACT), None, None, T0 + 121, 120)
            .expect("expired entries must not hold the quota");
    }

    #[test]
    fn ids_are_distinct_within_the_same_second() {
        let mut s = EscalationStore::default();
        let a = s.open("claude-code", "r", "Edit", "gate.py", Some(TEST_ACT), None, None, T0, 120).unwrap();
        let b = s.open("claude-code", "r", "Edit", "gate.py", Some(TEST_ACT), None, None, T0, 120).unwrap();
        assert_ne!(a.id, b.id, "same member, same file, same second must still differ");
    }

    /// NAMED FOR ITS DOMAIN, because the domain is the whole content of the claim.
    ///
    /// This was `reaping_can_never_change_an_answer`, and the `open()` call site cites it BY
    /// NAME as the proof that housekeeping is safe there. It never proved that. The only
    /// record it exercises is an UNDECIDED one past its TTL, whose `status_of` is already
    /// `Expired` before the reap and is `Expired` after it because an absent id also reads
    /// `Expired`. Both arms of the equality are the same constant: the assertion cannot fail
    /// for any value of `reap`, so it certifies nothing about reaping.
    ///
    /// The case it is silent on is the one that matters, and it is pinned directly below.
    #[test]
    fn reaping_cannot_change_an_answer_that_was_already_expired() {
        let (mut s, id) = store_with_one();
        let t = T0 + 10_000;
        let before = s.status_of(&id, t);
        s.reap(t, 60);
        assert_eq!(s.status_of(&id, t), before, "reap changed a verdict");
        assert_eq!(before, Status::Expired);
    }

    /// REAPING DOES CHANGE AN ANSWER: a DECIDED record reads `approved` until housekeeping
    /// deletes it, and `expired` forever after.
    ///
    /// `status_at` decays only `Pending`, so an approved escalation stays `Approved` for as
    /// long as the row exists — past its TTL, past its claim horizon, indefinitely. What ends
    /// that is `reap`, which retains on `now < expires_at + keep_secs` and is BLIND to whether
    /// the row was decided or claimed. Once the row is gone `status_of` falls through to
    /// `unwrap_or(Status::Expired)` — the deliberate fail-closed policy for an unknown id —
    /// and the daemon can no longer distinguish "an operator approved this" from "nobody ever
    /// ruled".
    ///
    /// NO GRANT IS EVER REAPED WHILE IT IS STILL SPENDABLE, and that is the property the
    /// `open()` call site actually needs: `decided_horizon` is bounded above by
    /// `expires_at + APPROVAL_CLAIM_WINDOW_SECS` (600) and `REAP_KEEP_SECS` is 3600, so the
    /// row outlives every claim it could authorise by at least 50 minutes. Permission is safe.
    /// EVIDENCE is not: what the reap destroys is a decided row's readability, an hour after
    /// its TTL, on a surface whose peer reviewers routinely arrive later than that.
    ///
    /// Measured 2026-09-02 (kimi-code, review of mesh notices 9313-9391): seven decided
    /// escalations — five approved-and-claimed, two approved-and-lapsed — all polled back
    /// `expired` ~6h after their decisions, and `tools/await_escalation.py` rendered every one
    /// of them as "no decision landed in the window". Seven of seven, not five of seven: the
    /// two lapsed grants were decided too, so the sentence is false of them as well.
    ///
    /// SABOTAGE, run 2026-09-02 — `reap`'s `retain` replaced by `|_, _| true`, so housekeeping
    /// deletes nothing: this test goes RED on the final assertion, and
    /// `reaping_cannot_change_an_answer_that_was_already_expired` stays GREEN. That is the
    /// discriminating arm. It is also the direct measurement of #544's charge that the old
    /// warrant was inert: a reap that has stopped working entirely does not move the test the
    /// call site cited as its proof.
    #[test]
    fn reaping_erases_a_decided_answer_and_it_reads_as_expired() {
        let (mut s, id) = store_with_one();
        s.decide(
            &id, true, "operator", "role:constellation:sovereign",
            Channel::OperatorSession, None, Some("k"), T0 + 5,
        )
        .expect("the sovereign channel approves");

        // The record's own TTL and its claim horizon are both long past here, and neither
        // moves the answer: the row is still readable, so it still says what happened.
        let past_the_claim_horizon = T0 + 120 + APPROVAL_CLAIM_WINDOW_SECS + 1;
        assert_eq!(
            s.status_of(&id, past_the_claim_horizon),
            Status::Approved,
            "a decided row keeps its verdict for as long as it exists",
        );
        assert!(
            !s.get(&id).unwrap().is_claimable(past_the_claim_horizon),
            "and it is unspendable well before the reap can reach it",
        );

        // One second past `expires_at + REAP_KEEP_SECS`, which is what every subsequent
        // `open()` runs unconditionally.
        let past_the_reap = T0 + 120 + REAP_KEEP_SECS + 1;
        assert_eq!(
            s.status_of(&id, past_the_reap),
            Status::Approved,
            "still approved right up to the moment housekeeping runs",
        );
        s.reap(past_the_reap, REAP_KEEP_SECS);
        assert_eq!(
            s.status_of(&id, past_the_reap),
            Status::Expired,
            "REAP CHANGED THE ANSWER — this is the case the old guard's name claimed to cover",
        );
        assert!(s.get(&id).is_none(), "and the evidence is gone, not merely restated");
    }

    #[test]
    fn a_peer_decision_records_role_at_agent_and_its_independence() {
        // dp, 2026-07-30: "sovereign is a role. who or what fills it is secondary." So the
        // record must carry BOTH halves. `decided_by` alone cannot say by what authority;
        // `decided_role` alone cannot say who filled it. Either alone lets the surface lie.
        use crate::arbiter::Independence;
        let (mut s, id) = store_with_one();
        let e = s
            .decide(
                &id, true, "kimi-code", "role:constellation:reviewer",
                Channel::PeerMember, Some(Independence::CrossMember),
                Some("verified the diff"), T0 + 3,
            )
            .expect("peer approve");
        assert_eq!(e.decided_by.as_deref(), Some("kimi-code"));
        assert_eq!(e.decided_role.as_deref(), Some("role:constellation:reviewer"));
        assert_eq!(e.decided_via, Some(Channel::PeerMember));
        assert_eq!(e.independence, Some(Independence::CrossMember));
    }

    #[test]
    fn a_peer_approval_is_claimable_by_the_asker_and_still_single_use() {
        // The peer path must not be a second, weaker lane: it produces exactly the same
        // single-use, window-bounded approval the sovereign path does.
        use crate::arbiter::Independence;
        let (mut s, id) = store_with_one_simple_marker();
        s.decide(&id, true, "kimi-code", "role:constellation:reviewer",
                 Channel::PeerMember, Some(Independence::CrossVendor), Some("ok"), T0 + 2)
            .unwrap();
        assert!(s.claim("claude-code", "law_inject.py", Some(TEST_ACT), T0 + 3).is_some());
        assert!(
            s.claim("claude-code", "law_inject.py", Some(TEST_ACT), T0 + 4).is_none(),
            "a peer-granted approval must be spent like any other"
        );
    }

    #[test]
    fn the_sovereign_channels_record_no_independence() {
        // Independence is a question about a PEER. For the sovereign role it does not arise,
        // and answering it anyway would invent a comparison nobody made.
        let (mut s, id) = store_with_one();
        let e = s
            .decide(&id, true, "operator", "role:constellation:sovereign",
                    Channel::OperatorSession, None, Some("ok"), T0 + 1)
            .unwrap();
        assert_eq!(e.independence, None);
        assert_eq!(e.decided_role.as_deref(), Some("role:constellation:sovereign"));
    }

    #[test]
    fn an_approval_is_single_use() {
        // Otherwise one approval is a standing permit on the governance surface until the
        // daemon restarts, which is not what anybody approved.
        let (mut s, id) = store_with_one_simple_marker();
        s.decide(&id, true, "dp", "role:constellation:sovereign", Channel::LocalCli, None, Some("ok"), T0 + 5).unwrap();
        let first = s.claim("claude-code", "law_inject.py", Some(TEST_ACT), T0 + 6);
        assert!(first.is_some(), "the approval it was granted for must be claimable");
        assert_eq!(first.unwrap().consumed_at, Some(T0 + 6));
        let second = s.claim("claude-code", "law_inject.py", Some(TEST_ACT), T0 + 7);
        assert!(second.is_none(), "a spent approval must not authorise a second write");
    }

    #[test]
    fn only_an_approved_escalation_is_claimable() {
        for (approve, label) in [(false, "denied")] {
            let (mut s, id) = store_with_one();
            s.decide(&id, approve, "dp", "role:constellation:sovereign", Channel::LocalCli, None, None, T0 + 1).unwrap();
            assert!(
                s.claim("claude-code", "pre_tool_use.py", Some(TEST_ACT), T0 + 2).is_none(),
                "{label} must not be claimable"
            );
        }
        // Undecided, and lapsed-undecided, likewise.
        let (mut s, _) = store_with_one();
        assert!(s.claim("claude-code", "pre_tool_use.py", Some(TEST_ACT), T0 + 2).is_none(), "pending");
        assert!(s.claim("claude-code", "pre_tool_use.py", Some(TEST_ACT), T0 + 500).is_none(), "expired");
    }

    #[test]
    fn the_claim_window_is_measured_from_the_grant_not_the_open() {
        // What the window bounds is how long a GRANTED approval stays spendable, so the
        // grant is the only event it can be measured from. Anchored at `opened_at` it
        // quietly meant "the TTL remainder PLUS the window": on the live chain the median
        // ride after a grant was 4160s against a documented 600s, 63/63 escalations over,
        // and 15 of 18 cross-session relays fell inside that slack (forum 2026-08-06;
        // kimi-code reproduced it chain-only, notice 1175).
        //
        // This test pins the EVENT. The neighbouring guard
        // `the_claim_window_stays_tight_even_though_the_decision_window_grew` pins the
        // NUMBER, and passes under any anchor — which is how the drift stayed green.
        //
        // What this replaced asserted, for the record: with this same 120s fixture, that
        // `claim` at T0+4199 was `is_some()`. A 120-second escalation, still spendable 68
        // minutes after the record it belongs to had expired.
        let granted_at = T0 + 90; // late in this fixture's 120s ttl, where the slack lived
        let (mut s, id) = store_with_one_simple_marker();
        s.decide(&id, true, "dp", "role:constellation:sovereign", Channel::LocalCli, None, Some("ok"), granted_at).unwrap();
        assert!(
            s.claim("claude-code", "law_inject.py", Some(TEST_ACT), granted_at + APPROVAL_CLAIM_WINDOW_SECS - 1).is_some(),
            "an approval must stay claimable through grant + window - 1"
        );

        let (mut s2, id2) = store_with_one_simple_marker();
        s2.decide(&id2, true, "dp", "role:constellation:sovereign", Channel::LocalCli, None, Some("ok"), granted_at).unwrap();
        for t in [granted_at + APPROVAL_CLAIM_WINDOW_SECS, T0 + 4_199, T0 + 86_400] {
            assert!(
                s2.claim("claude-code", "law_inject.py", Some(TEST_ACT), t).is_none(),
                "grant + window has closed; nothing at {t} may still ride it"
            );
        }
    }

    #[test]
    fn re_anchoring_the_claim_window_can_only_shorten_it() {
        // Re-anchoring is safe only if it tightens for EVERY input, including the ones
        // nobody typed. The replay path USED to restore a `gate_escalation_decided` entry
        // that carries no `decided_at` as `decided_at = replay time` (`or(Some(now))`) —
        // and no real entry carries one (#710) — so a grant anchor ALONE would have handed
        // a restarted daemon a brand-new window an arbitrary distance after the open.
        // Replay now recovers the time from the wire, but the record's own death stays as
        // a second ceiling for exactly that input: monotonicity must hold for ANY value a
        // payload, or a future replay, might put here.
        let ttl = 120;
        let old_ceiling = T0 + DEFAULT_TTL_SECS + APPROVAL_CLAIM_WINDOW_SECS;
        for grant in [T0, T0 + 1, T0 + 90, T0 + 119] {
            let mut s = EscalationStore::default();
            let e = s.open("claude-code", "r", "Edit", "gate.py", Some(TEST_ACT), None, None, T0, ttl).unwrap();
            s.decide(&e.id, true, "dp", "role:constellation:sovereign", Channel::LocalCli, None, Some("ok"), grant).unwrap();
            let esc = s.get(&e.id).unwrap();
            assert!(
                esc.decided_horizon() <= old_ceiling,
                "grant at {grant}: re-anchoring LENGTHENED the ride past what it was before"
            );
            assert!(
                esc.decided_horizon() <= esc.expires_at + APPROVAL_CLAIM_WINDOW_SECS,
                "grant at {grant}: an approval outlived its own record by more than one window"
            );
        }

        // The synthesised grant, directly: bounded by the record, not by the timestamp
        // the replay invented.
        let mut s = EscalationStore::default();
        let e = s.open("claude-code", "r", "Edit", "gate.py", Some(TEST_ACT), None, None, T0, ttl).unwrap();
        s.decide(&e.id, true, "dp", "role:constellation:sovereign", Channel::LocalCli, None, Some("ok"), T0 + 1).unwrap();
        let mut esc = s.get(&e.id).unwrap().clone();
        esc.decided_at = Some(T0 + 1_000_000);
        assert_eq!(
            esc.decided_horizon(),
            T0 + ttl + APPROVAL_CLAIM_WINDOW_SECS,
            "a replay-synthesised decided_at must not mint a fresh claim window"
        );
        assert!(
            !esc.is_claimable(T0 + 1_000_000),
            "a replay-synthesised grant must not be claimable long after the record died"
        );
    }

    #[test]
    fn a_claim_matches_on_member_and_file_together() {
        // Approving a change to the gate must not silently authorise a change to witness.py,
        // nor let a different member spend someone else's approval.
        let (mut s, id) = store_with_one_simple_marker();
        s.decide(&id, true, "dp", "role:constellation:sovereign", Channel::LocalCli, None, Some("ok"), T0 + 1).unwrap();
        assert!(s.claim("claude-code", "witness.py", Some(TEST_ACT), T0 + 2).is_none(), "wrong file");
        assert!(s.claim("kimi-code", "law_inject.py", Some(TEST_ACT), T0 + 2).is_none(), "wrong member");
        assert!(s.claim("", "law_inject.py", Some(TEST_ACT), T0 + 2).is_none(), "empty member");
        assert!(s.claim("claude-code", "", Some(TEST_ACT), T0 + 2).is_none(), "empty file");
        assert!(s.claim("claude-code", "law_inject.py", Some(TEST_ACT), T0 + 2).is_some(), "the exact pair");
    }

    #[test]
    fn a_decision_must_name_its_decider() {
        let (mut s, id) = store_with_one();
        assert_eq!(
            s.decide(&id, true, "   ", "role:constellation:sovereign", Channel::LocalCli, None, Some("ok"), T0 + 1).unwrap_err(),
            DecideError::AnonymousDecider
        );
        // And it did not mutate on the way out.
        assert_eq!(s.status_of(&id, T0 + 1), Status::Pending);
    }

    #[test]
    fn a_decision_records_when_it_was_made_not_when_it_was_asked_for() {
        // The record carried `secs_from_decision_to_use` computed from `opened_at`, which is a
        // different duration wearing the decision's name. Approve at T0+119 and spend at T0+120:
        // the honest answer is 1 second, and the old arithmetic said 120.
        let (mut s, id) = store_with_one_simple_marker();
        let decided = s
            .decide(&id, true, "dp", "role:constellation:sovereign", Channel::OperatorSession, None, Some("legit gate edit"), T0 + 119)
            .expect("decide");
        assert_eq!(decided.decided_at, Some(T0 + 119));
        assert_ne!(
            decided.decided_at,
            Some(decided.opened_at),
            "a decision that lands 119s after the ask must not be recorded at the ask"
        );

        let now = T0 + 120;
        let claimed = s.claim("claude-code", "law_inject.py", Some(TEST_ACT), now).expect("claim");
        let from_decision = now - claimed.decided_at.expect("a claimed approval was decided");
        let from_open = now - claimed.opened_at;
        assert_eq!(from_decision, 1, "decision -> use");
        assert_eq!(from_open, 120, "open -> use");
        assert_ne!(
            from_decision, from_open,
            "if these ever coincide the test cannot tell the mislabeled field from the fixed one"
        );
    }

    #[test]
    fn a_pending_escalation_has_no_decision_time() {
        // The absent case has to stay absent: a default of `opened_at` here would silently
        // reintroduce the same wrong number through the back door.
        let (s, id) = store_with_one();
        assert_eq!(s.get(&id).unwrap().decided_at, None);
    }

    #[test]
    fn open_reaps_so_terminal_entries_cannot_accumulate_without_bound() {
        let mut s = EscalationStore::default();
        for i in 0..10 {
            s.open("claude-code", "r", "Edit", &format!("f{i}.py"), Some(TEST_ACT), None, None, T0, 120).unwrap();
        }
        assert_eq!(s.len(), 10);
        // Long after they lapsed, one more open sweeps them.
        s.open("claude-code", "r", "Edit", "later.py", Some(TEST_ACT), None, None, T0 + DEFAULT_TTL_SECS + REAP_KEEP_SECS + 1, 120)
            .unwrap();
        assert_eq!(s.len(), 1, "reap must run on open, not only in its own test");
    }

    #[test]
    fn pending_lists_oldest_first_and_hides_the_expired() {
        let mut s = EscalationStore::default();
        let old = s.open("claude-code", "r", "Edit", "a.py", Some(TEST_ACT), None, None, T0, 120).unwrap();
        let new = s.open("kimi-code", "r", "Write", "b.py", Some(TEST_ACT), None, None, T0 + 30, 120).unwrap();
        let ids: Vec<&str> = s.pending(T0 + 31).iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec![old.id.as_str(), new.id.as_str()]);
        // `old` lapses first; the list must stop offering it as decidable.
        let ids: Vec<&str> = s.pending(T0 + 121).iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec![new.id.as_str()]);
    }

    /// #1771: a re-issue after the claim window can name the approval it missed, and nothing else.
    #[test]
    fn a_lapsed_approval_for_this_act_is_named_and_a_live_spent_or_other_one_is_not() {
        let (mut s, id) = store_with_one_simple_marker();
        assert!(s.approval_lapsed("claude-code", "law_inject.py", Some(TEST_ACT), None, T0 + 700).is_none(),
                "never approved: nothing lapsed, and saying so would invent a ruling");
        s.decide(&id, true, "operator", "role:constellation:sovereign",
                 Channel::OperatorSession, None, Some("yes"), T0 + 10)
            .expect("approve");
        assert!(s.approval_lapsed("claude-code", "law_inject.py", Some(TEST_ACT), None, T0 + 20).is_none(),
                "a live approval is claimable, not lapsed");
        // Observed at T0+20, so its window shut at T0+620 and nothing can re-arm it.
        assert!(s.mark_observed(&id, "claude-code", T0 + 20), "fixture: the asker observed the ruling");
        let (e, closed_at) = s
            .approval_lapsed("claude-code", "law_inject.py", Some(TEST_ACT), None, T0 + 700)
            .expect("approved, observed, unspent, window closed: named");
        assert_eq!(e.id, id);
        assert_eq!(closed_at, T0 + 20 + APPROVAL_CLAIM_WINDOW_SECS, "the instant the window closed");
        assert!(s.approval_lapsed("claude-code", "law_inject.py", Some("Bash -> some other act"), None, T0 + 700).is_none(),
                "a different act did not miss this approval");
        assert!(s.approval_lapsed("codex", "law_inject.py", Some(TEST_ACT), None, T0 + 700).is_none(),
                "another member did not miss it either");

        let (mut spent, spent_id) = store_with_one_simple_marker();
        spent.decide(&spent_id, true, "operator", "role:constellation:sovereign",
                     Channel::OperatorSession, None, Some("yes"), T0 + 10)
            .expect("approve");
        assert!(spent.claim("claude-code", "law_inject.py", Some(TEST_ACT), T0 + 20).is_some());
        assert!(spent.approval_lapsed("claude-code", "law_inject.py", Some(TEST_ACT), None, T0 + 700).is_none(),
                "a spent approval did not lapse");

        let (mut denied, denied_id) = store_with_one_simple_marker();
        denied.decide(&denied_id, false, "operator", "role:constellation:sovereign",
                      Channel::OperatorSession, None, Some("no"), T0 + 10)
            .expect("deny");
        assert!(denied.approval_lapsed("claude-code", "law_inject.py", Some(TEST_ACT), None, T0 + 700).is_none(),
                "a denial is not an approval that lapsed");
    }

    /// #1785 (mcnugget-claude, kimi-code): a NEVER-observed grant past its ruling window is still
    /// revivable by the asker session's exact re-issue until `expires_at + 600`. Until that cap it
    /// is not "lapsed" for anyone, so a sibling or unattributed caller gets the ordinary refusal,
    /// never "it can no longer be spent; escalate again". At the cap it is, and the instant named
    /// is the cap. The asker can still revive and claim it one second before.
    #[test]
    fn a_never_observed_grant_is_not_called_lapsed_while_its_asker_can_still_revive_it() {
        let ruled_never_observed = || {
            let mut s = EscalationStore::default();
            let id = s
                .open("claude-code", "r", "Bash", "pre_tool_use.py", Some(TEST_ACT), None, None, T0, DEFAULT_TTL_SECS)
                .unwrap()
                .id;
            assert!(s.record_seat_keys(&id, None, Some("hs-asker"), None));
            s.decide(&id, true, "operator", "role:constellation:sovereign",
                     Channel::OperatorSession, None, Some("k"), T0 + 10)
                .unwrap();
            (s, id)
        };
        let (s, id) = ruled_never_observed();
        let cap = s.get(&id).unwrap().expires_at + APPROVAL_CLAIM_WINDOW_SECS;
        let past_ruling_window = T0 + 10 + APPROVAL_CLAIM_WINDOW_SECS + 90; // decided_at + 700
        assert!(past_ruling_window < cap, "fixture: the record outlives the ruling window");
        assert!(!s.get(&id).unwrap().is_claimable(past_ruling_window), "precondition: ruling window shut");

        for t in [past_ruling_window, cap - 1] {
            assert!(s.approval_lapsed("claude-code", "pre_tool_use.py", Some(TEST_ACT), None, t).is_none(),
                    "never observed, before the outer cap: revivable by the asker, so not lapsed at {t}");
        }
        let (e, closed_at) = s
            .approval_lapsed("claude-code", "pre_tool_use.py", Some(TEST_ACT), None, cap)
            .expect("at the outer cap no session can revive it: lapsed");
        assert_eq!((e.id.as_str(), closed_at), (id.as_str(), cap));

        // The same grant, revived by its asker one second before the cap, is claimed.
        let (mut live, live_id) = ruled_never_observed();
        assert!(live.observe_reissue("claude-code", "hs-sibling", "pre_tool_use.py", Some(TEST_ACT), cap - 1).is_empty(),
                "a sibling observes nothing");
        assert_eq!(live.observe_reissue("claude-code", "hs-asker", "pre_tool_use.py", Some(TEST_ACT), cap - 1),
                   vec![live_id.clone()], "the asker's exact re-issue revives it");
        assert_eq!(live.claim("claude-code", "pre_tool_use.py", Some(TEST_ACT), cap - 1).map(|e| e.id.clone()),
                   Some(live_id), "and claims it");
    }

    #[test]
    fn newly_lapsed_selects_approved_unclaimed_but_neither_live_nor_spent_permits() {
        let (pending, pending_id) = store_with_one_simple_marker();
        assert_eq!(
            pending.newly_lapsed(T0 + 200).iter().map(|e| &e.id).collect::<Vec<_>>(),
            vec![&pending_id]
        );

        let (mut approved, approved_id) = store_with_one_simple_marker();
        approved.decide(&approved_id, true, "operator", "role:constellation:sovereign",
                        Channel::OperatorSession, None, Some("yes"), T0 + 10)
            .expect("approve");
        assert!(approved.newly_lapsed(T0 + 20).is_empty(), "a live permit is not a lapse");
        assert_eq!(
            approved.newly_lapsed(T0 + 610).iter().map(|e| &e.id).collect::<Vec<_>>(),
            vec![&approved_id]
        );
        approved.mark_lapse_recorded(&approved_id);
        assert!(approved.newly_lapsed(T0 + 611).is_empty(), "one expiry, once");

        let (mut spent, spent_id) = store_with_one_simple_marker();
        spent.decide(&spent_id, true, "operator", "role:constellation:sovereign",
                     Channel::OperatorSession, None, Some("yes"), T0 + 10)
            .expect("approve");
        assert!(spent.claim("claude-code", "law_inject.py", Some(TEST_ACT), T0 + 20).is_some());
        assert!(spent.newly_lapsed(T0 + 700).is_empty(), "a spent permit is not unclaimed");
    }

    #[test]
    fn replayed_expiry_rows_dedupe_approved_unclaimed_lapses() {
        let opened = chain_entry_at(
            "gate_escalation_opened",
            serde_json::json!({
                "escalation_id": "lapsed", "plugin_id": "kimi-code",
                "role": "role:constellation:member", "tool_name": "Bash",
                "marker": "law_inject.py", "act_digest": EscalationStore::act_digest_of(TEST_ACT),
                "opened_at": T0, "expires_at": T0 + 3600,
            }),
            T0,
        );
        let decided = chain_entry_at(
            "gate_escalation_decided",
            serde_json::json!({
                "escalation_id": "lapsed", "status": "approved",
                "decided_at": T0 + 10, "decided_by": "operator",
                "factors_present": [{"channel": "operator_session", "by": "operator",
                                     "role": "role:constellation:sovereign", "independence": null,
                                     "at": T0 + 10}],
            }),
            T0 + 10,
        );
        let expired = chain_entry_at(
            "gate_escalation_expired",
            serde_json::json!({"escalation_id": "lapsed", "lapse_kind": "approved_unclaimed"}),
            T0 + 610,
        );

        let mut control = EscalationStore::default();
        control.rehydrate(&[opened.clone(), decided.clone()], T0 + 700);
        assert_eq!(control.newly_lapsed(T0 + 700).len(), 1, "control must detect the lapse");

        let mut replayed = EscalationStore::default();
        replayed.rehydrate(&[opened, decided, expired], T0 + 700);
        assert!(replayed.newly_lapsed(T0 + 700).is_empty(), "restart must not record it again");
    }
}

#[cfg(test)]
mod bar_factor_tests {
    //! The bar and the factor set (dp 2026-07-30 + claude-code): the record must carry the
    //! criterion, the evidence, and whether the evidence met it — "sufficient for this
    //! context" is unauditable if the bar is never written down.
    use super::*;

    fn open_with(marker: &str) -> (EscalationStore, String) {
        let mut s = EscalationStore::default();
        let e = s
            .open("claude-code", "role:constellation:member", "Edit", marker, Some("Edit -> act"), None, None, T0, 120)
            .expect("open");
        (s, e.id)
    }

    const T0: u64 = 1_800_000_000;

    fn invocation() -> Invocation {
        Invocation {
            backend: "local".into(),
            model: "qwen3:2b@sha256:8f1c".into(),
            prompt_digest: "b3:6d0a".into(),
        }
    }

    /// THE LOAD-BEARING ARM, FIRST. `law_inject.py` opens `SingleApprover`, which `bar_for`
    /// makes the default for everything outside the four enforcement-path markers, and on
    /// which `peer` ALONE clears the bar. An invoked filler misfiled as `PeerMember` here
    /// would approve the plane's own write with no human and no peer in the loop — cbp's
    /// refused case, on the common path. So the assertion is on the arm where the variant
    /// is the only defence, not on the two-bar arm where the peer conjunct stopped deciding
    /// on 2026-08-06 and a misfiling would only dirty the record.
    #[test]
    fn an_invoked_factor_alone_never_clears_single_approver() {
        let (mut s, id) = open_with("law_inject.py");
        assert_eq!(s.get(&id).unwrap().bar, Bar::SingleApprover);
        let e = s
            .attach_invoked(
                &id,
                "lct:web4:filler:ollama-qwen3",
                "role:constellation:classifier",
                crate::arbiter::Independence::CrossVendor,
                false,
                Some("routine: a doc edit under the marker's own directory"),
                invocation(),
                T0 + 3,
            )
            .expect("an invoked factor lands on a pending row");
        assert_eq!(e.factors.len(), 1);
        assert_eq!(e.factors[0].channel, Channel::Invoked);
        assert!(!e.bar_met(), "a filler that concurs clears NOTHING on the arm where a peer would");
        assert!(!e.is_claimable(T0 + 4), "and nothing is claimable off it");
        assert_eq!(e.stored_status(), Status::Pending, "and nothing was decided");
        assert!(
            e.operator_alone_suffices(),
            "the button's promise is unchanged: the operator still decides alone here"
        );

        // The control: the SAME answer from a NOT-SAME peer does clear this bar alone.
        // That is what makes the channel the discriminator rather than the content.
        let (mut s2, id2) = open_with("law_inject.py");
        let e2 = s2
            .corroborate(&id2, "codex", "role:constellation:member", Some(crate::arbiter::Independence::CrossVendor), false, None, T0 + 3)
            .expect("peer");
        assert!(e2.bar_met(), "control: a peer factor alone clears SingleApprover");
    }

    #[test]
    fn a_decision_cannot_ride_the_invoked_channel_and_the_refusal_leaves_no_trace() {
        let (mut s, id) = open_with("law_inject.py");
        let before = s.get(&id).unwrap().clone();
        for approve in [true, false] {
            let err = s
                .decide(&id, approve, "lct:web4:filler:ollama-qwen3", "role:constellation:classifier", Channel::Invoked, Some(crate::arbiter::Independence::CrossVendor), Some("x"), T0 + 5)
                .expect_err("a filler must not rule, in either direction");
            assert_eq!(err, DecideError::InvokedCannotRule);
        }
        let after = s.get(&id).unwrap();
        assert_eq!(after.stored_status(), Status::Pending);
        assert!(after.decided_by.is_none() && after.decided_via.is_none());
        assert_eq!(after.factors.len(), before.factors.len(), "a refused ruling records no factor");
    }

    #[test]
    fn an_invoked_factor_is_not_the_peer_conjunct_and_the_record_says_so() {
        // The two-bar arm: the sovereign decides alone since 2026-08-06, so the hazard here
        // is not a cleared bar but a dirtied record — `peer_participation()` is the whole
        // surviving value of the peer conjunct, and a filler counted as a peer would read as
        // second-party review that never happened.
        let (mut s, id) = open_with("witness.py");
        assert_eq!(s.get(&id).unwrap().bar, Bar::SovereignPlusPeer);
        s.invite(&id, vec!["codex".into()]);
        s.attach_invoked(&id, "lct:web4:filler:ollama-qwen3", "role:constellation:classifier", crate::arbiter::Independence::CrossVendor, false, None, invocation(), T0 + 3)
            .expect("invoked");
        assert!(!s.get(&id).unwrap().bar_met(), "not a sovereign either");
        // The button's promise on this arm has been "the operator suffices alone" since
        // 2026-08-06; a filler present must not change what the surface says either way.
        assert!(s.get(&id).unwrap().operator_alone_suffices());
        let e = s
            .decide(&id, true, "dp", "role:constellation:sovereign", Channel::OperatorSession, None, Some("reviewed"), T0 + 9)
            .expect("the sovereign rules");
        assert!(e.bar_met(), "the sovereign conjunct decides, as before");
        let p = e.peer_participation();
        assert_eq!(p.concurred, 0, "a filler's concurrence is NOT a peer's");
        assert_eq!(p.dissented, 0);
        assert_eq!(p.absent, 1, "codex, invited and silent, is still absent — the filler did not answer FOR it");
        assert_eq!(p.invoked, 1, "and the record names the filler's answer under its own count");
        // The provenance rides on the factor itself, inline: what a human reads is the
        // answer AND who gave it, in one row.
        let f = e.factors.iter().find(|f| f.channel == Channel::Invoked).unwrap();
        assert_eq!(f.invocation.as_ref(), Some(&invocation()));
        assert_eq!(f.independence, Some(crate::arbiter::Independence::CrossVendor));
    }

    #[test]
    fn an_invoked_factor_without_provenance_is_refused_before_it_touches_the_row() {
        let (mut s, id) = open_with("law_inject.py");
        for blank in [
            Invocation { backend: " ".into(), ..invocation() },
            Invocation { model: "".into(), ..invocation() },
            Invocation { prompt_digest: "".into(), ..invocation() },
        ] {
            let err = s
                .attach_invoked(&id, "lct:web4:filler:x", "r", crate::arbiter::Independence::CrossMember, false, None, blank, T0 + 3)
                .expect_err("blank provenance");
            assert_eq!(err, DecideError::InvokedWithoutProvenance);
        }
        let err = s
            .attach_invoked(&id, "  ", "r", crate::arbiter::Independence::CrossMember, false, None, invocation(), T0 + 3)
            .expect_err("anonymous filler");
        assert_eq!(err, DecideError::AnonymousDecider);
        assert!(s.get(&id).unwrap().factors.is_empty(), "every refusal left the row untouched");
    }

    #[test]
    fn the_invoked_channel_serialises_under_its_own_name() {
        // The wire and the censuses key on the snake_case string; a reader filtering
        // `channel == "peer_member"` must never see a filler, and one looking for the lean
        // path must have a name to look for.
        assert_eq!(serde_json::to_value(Channel::Invoked).unwrap(), serde_json::json!("invoked"));
    }

    #[test]
    fn the_promise_shown_before_the_click_predicts_what_the_click_does() {
        // THE INVARIANT THE DASHBOARD BROKE FOR 25 DAYS, PINNED AS A PROPERTY.
        //
        // `operator_alone_suffices()` is a PREDICTION, rendered on the approval button's own
        // metadata line. The only thing that makes it worth showing is that it comes true.
        // So assert exactly that, for every marker class, rather than transcribing today's
        // bar into an expected value — a transcription is what `dashboard.rs` contained, and
        // it kept passing review while asserting the opposite of the code it described.
        //
        // Sweep both bars via the markers `bar_for` actually routes.
        for marker in ["law_inject.py", "pre_tool_use.py", "witness.py", "hestia_gate_mechanism.py"]
        {
            let (mut s, id) = open_with(marker);
            let promised = s.get(&id).unwrap().operator_alone_suffices();
            let needs = s.get(&id).unwrap().still_needs();
            assert_eq!(
                promised,
                needs.is_none(),
                "{marker}: the two operator-facing fields must never disagree with each other"
            );

            // The operator clicks approve. Nobody else has looked, and — per the wake-record
            // and invitation findings — on this fleet nobody else usually will.
            let e = s
                .decide(&id, true, "dp", "role:constellation:sovereign", Channel::OperatorSession, None, Some("reviewed"), T0 + 5)
                .expect("operator decides alone");

            assert_eq!(
                e.bar_met(),
                promised,
                "{marker}: told the operator `operator_alone_suffices = {promised}`, then their \
                 lone approval produced bar_met = {}. A prediction that does not come true is \
                 worse than no prediction: it is the panel teaching that the button is broken.",
                e.bar_met()
            );
            assert_eq!(
                e.is_claimable(T0 + 6),
                promised,
                "{marker}: and the write itself must follow the same promise"
            );
        }
    }

    #[test]
    fn the_peer_is_told_truly_whether_its_ruling_decides() {
        // The peer-side twin of the operator promise above, pinned the same way: as a
        // property over the markers `bar_for` routes, never as a transcription of today's
        // bar. `peer_ruling_suffices()` is what the invitation's `peer_answer` shows about
        // an eligible NOT-SAME peer; that peer then rules through the arbitrate door, which
        // appends a `PeerMember` decision. Whatever the prediction said must be what happens.
        for marker in ["law_inject.py", "pre_tool_use.py", "witness.py", "hestia_gate_mechanism.py",
                       "seat_gate_boundary_test.py"]
        {
            let (mut s, id) = open_with(marker);
            let promised = s.get(&id).unwrap().peer_ruling_suffices();
            let e = s
                .decide(&id, true, "claude-code", "role:constellation:member", Channel::PeerMember,
                        Some(crate::arbiter::Independence::CrossVendor), Some("reviewed"), T0 + 5)
                .expect("a not-same peer rules");
            assert_eq!(
                e.bar_met(),
                promised,
                "{marker}: told the peer `peer_ruling_suffices = {promised}`, then its ruling \
                 produced bar_met = {}",
                e.bar_met()
            );
            assert_eq!(e.is_claimable(T0 + 6), promised, "{marker}: and the write follows it");
        }
        // The two cases the overnight escalations of 2026-11-12 actually hit, by name.
        let (s, id) = open_with("seat_gate_boundary_test.py");
        assert!(s.get(&id).unwrap().peer_ruling_suffices(),
                "a single-approver test file: the peer's ruling alone decides");
        let (s, id) = open_with("hestia_single_gate.py");
        assert!(!s.get(&id).unwrap().peer_ruling_suffices(),
                "the common gate is sovereign_plus_peer: no peer ruling meets it");

        // A peer DENIAL is a terminal ruling too. Its factor meets the evidence bar on a
        // single-approver ask, but a denied status never becomes a grant, and a later approval
        // cannot rewrite it after a reader has acted on the earlier answer.
        let (mut s, id) = open_with("seat_gate_boundary_test.py");
        assert!(s.get(&id).unwrap().peer_ruling_suffices());
        let denied = s
            .decide(&id, false, "codex", "role:constellation:member", Channel::PeerMember,
                    Some(crate::arbiter::Independence::CrossVendor), None, T0 + 5)
            .expect("a not-same peer may deny");
        assert_eq!(denied.stored_status(), Status::Denied);
        assert!(denied.bar_met(), "the peer factor still meets the single-approver evidence bar");
        assert!(!denied.is_claimable(T0 + 6), "a denial is never a grant");
        let raced = s
            .decide(&id, true, "codex", "role:constellation:member", Channel::PeerMember,
                    Some(crate::arbiter::Independence::CrossVendor), Some("too late"), T0 + 6)
            .expect_err("a settled denial cannot be upgraded by a raced approval");
        assert_eq!(raced, DecideError::AlreadyDecided(Status::Denied));
    }

    #[test]
    fn relaxing_a_bar_cannot_leave_the_operator_surface_asserting_the_old_one() {
        // The regression test for the CAUSE, not just the symptom. Both operator-facing
        // fields are derived from `bar_met_over`, so there is no second copy of the bar to
        // go stale. If someone restores the peer conjunct to `SovereignPlusPeer`, this test
        // keeps passing and the dashboard follows automatically; if someone re-introduces a
        // hand-written copy beside it, `the_promise_...` above fails.
        let (mut s, id) = open_with("pre_tool_use.py");
        let e = s.get(&id).unwrap();
        assert!(
            e.operator_alone_suffices(),
            "under invitation semantics (9d3936d) the sovereign conjunct decides alone"
        );
        assert_eq!(e.still_needs(), None, "so nothing is 'still needed' from a peer");

        // And a peer factor, welcome as it is, changes neither the promise nor the verdict.
        let e = s
            .corroborate(&id, "kimi-code", "role:constellation:member", None, false, None, T0 + 3)
            .expect("peer participates");
        assert!(e.operator_alone_suffices(), "a peer arriving does not make the operator weaker");
        assert_eq!(e.still_needs(), None);
    }

    #[test]
    fn the_bar_is_stated_at_open_and_differs_by_surface() {
        // A law renderer and the enforcement path are not the same stakes, and the record
        // must say which criterion each was judged against — inferred sufficiency is the
        // defect this exists to remove.
        let (s1, id1) = open_with("law_inject.py");
        assert_eq!(s1.get(&id1).unwrap().bar, Bar::SingleApprover);
        let (s2, id2) = open_with("pre_tool_use.py");
        assert_eq!(s2.get(&id2).unwrap().bar, Bar::SovereignPlusPeer);
        let (s3, id3) = open_with("witness.py");
        assert_eq!(s3.get(&id3).unwrap().bar, Bar::SovereignPlusPeer);
    }

    /// The marker is a JOIN KEY, and a member filing deliberately cannot learn it.
    ///
    /// The live failure, reproduced: a member files with its own readable string, an operator
    /// approves, and the approval is permanently unclaimable because the gate joins on a
    /// different spelling. `bar_met` is true and `is_claimable` is true the whole time — the
    /// escalation is not broken, it is simply unreachable, which from the member's side is
    /// indistinguishable from "not approved yet".
    #[test]
    fn a_marker_the_gate_never_presented_yields_an_unclaimable_approval() {
        let mut s = EscalationStore::default();
        let gate_marker = "some/dir/the/gate/matches";
        let readable = "the thing I am editing, described for a human";

        // Nothing known yet — the honest answer is None, never "fine".
        assert_eq!(s.marker_is_recognised("m", readable), None);

        // A gate claims (finding nothing) and in doing so teaches its authoritative spelling.
        assert!(s.claim("m", gate_marker, Some(TEST_ACT), T0).is_none());
        assert_eq!(s.known_gate_markers("m"), vec![gate_marker.to_string()]);
        assert_eq!(s.marker_is_recognised("m", gate_marker), Some(true));
        assert_eq!(
            s.marker_is_recognised("m", readable),
            Some(false),
            "gates have presented another spelling for this member and not this one — a \
             different fact from 'nothing known', and collapsing them is what made the \
             original failure silent"
        );

        // THE FAILURE: file under the readable marker, approve it, watch the gate find nothing.
        let esc = s
            .open("m", "r", "Edit", readable, Some("Edit -> readable"), Some("a stated reason"), None, T0, 3600)
            .expect("open");
        let id = esc.id.clone();
        let decided = s
            .decide(&id, true, "dp", "role:constellation:sovereign",
                    Channel::OperatorSession, None, None, T0 + 5)
            .expect("approve");
        assert!(decided.bar_met(), "the approval is real and meets its bar");
        assert!(decided.is_claimable(T0 + 6), "and it is claimable — under ITS marker");
        assert!(
            s.claim("m", gate_marker, Some(TEST_ACT), T0 + 6).is_none(),
            "APPROVED AND UNREACHABLE: the gate joins on its own spelling, so a genuine \
             operator approval buys nothing and the member cannot tell why"
        );
    }

    /// DEAD FROM 2026-08-04 TO 2026-08-31, and nothing said so.
    ///
    /// `6266dd9` inserted `a_marker_the_gate_never_presented_...` between this function and
    /// its `#[test]`, so the new test took the attribute and this one silently stopped being
    /// a test. It kept compiling, kept reading like coverage, and ran zero times — including
    /// through `9d3936d` two days later, which rewrote the very predicate it guards. The
    /// compiler said so the whole time (`function is never used`, `duplicated attribute`) in
    /// a build that carries 21 warnings, which is the same as not saying it.
    #[test]
    fn a_single_approval_meets_a_single_approver_bar() {
        let (mut s, id) = open_with("law_inject.py");
        let e = s
            .decide(&id, true, "dp", "role:constellation:sovereign", Channel::OperatorSession, None, None, T0 + 5)
            .expect("approve");
        assert!(e.bar_met());
        assert!(e.is_claimable(T0 + 6));
        // The decider's own factor was recorded — a decision is evidence first, verdict second.
        assert_eq!(e.factors.len(), 1);
        assert_eq!(e.factors[0].channel, Channel::OperatorSession);
    }

    #[test]
    fn a_sovereign_alone_on_a_two_bar_surface_permits_and_records_the_absent_peer() {
        // REPLACES `an_approval_short_of_the_bar_is_recorded_but_permits_nothing`, which
        // pinned the pre-ruling semantics: operator-alone was recorded but permitted
        // nothing. dp's decision of record (2026-08-06) inverts that — "two-bar is an
        // invitation to participate, not a blocker" — after #219 censused the old rule at
        // 0 of 66 bar-met, lifetime. The old test was not wrong; it is superseded, and it
        // is rewritten rather than deleted so the change of law stays legible here.
        let (mut s, id) = open_with("pre_tool_use.py");
        let e = s
            .decide(&id, true, "dp", "role:constellation:sovereign", Channel::OperatorSession, None, None, T0 + 5)
            .expect("approve is recorded even when short of the bar");
        assert_eq!(e.stored_status(), Status::Approved);
        assert!(e.bar_met(), "the sovereign conjunct decides; the peer one invites");
        assert!(
            e.is_claimable(T0 + 6),
            "an approval that permits nothing was the defect, not the safeguard"
        );
        assert_eq!(s.status_of(&id, T0 + 6), Status::Approved);
        let p = e.peer_participation();
        assert_eq!(p.concurred + p.dissented, 0, "no peer spoke");
        assert_eq!(p.absent, 0, "and none was invited — absent is derived from the invite list");
    }

    #[test]
    fn corroboration_accumulates_and_completes_the_bar() {
        // The constellation model in one test: peer evidence first, operator decision second,
        // and the set — never the first answer — is what the bar evaluates.
        let (mut s, id) = open_with("witness.py");
        let e = s
            .corroborate(&id, "kimi-code", "role:constellation:member", None, false, None, T0 + 3)
            .expect("peer corroboration lands while pending");
        assert_eq!(e.factors.len(), 1);
        assert_eq!(e.factors[0].channel, Channel::PeerMember);
        // Not decided yet: evidence, not a verdict.
        assert_eq!(e.stored_status(), Status::Pending);
        assert!(!e.bar_met());

        let e = s
            .decide(&id, true, "dp", "role:constellation:sovereign", Channel::OperatorSession, None, Some("reviewed the diff"), T0 + 9)
            .expect("operator decision after corroboration");
        assert_eq!(e.factors.len(), 2, "decision appends the decider's own factor");
        assert!(e.bar_met(), "operator + not-same peer meets the stated bar");
        assert!(e.is_claimable(T0 + 10));
    }

    #[test]
    fn post_decision_participation_is_recorded_and_cannot_dress_up_a_ruling() {
        // REPLACES `corroboration_freezes_at_decision`. Its concern was real and is worth
        // stating: evidence after the fact could let a weak ruling be dressed up as a
        // strong one. Under invitation semantics that risk is structurally gone rather
        // than merely accepted — `bar_met` now reads ONLY the sovereign conjunct, so a
        // late peer factor cannot move it. Participation is recorded beside the decision,
        // never folded into its authority.
        let (mut s, id) = open_with("law_inject.py");
        s.decide(&id, true, "dp", "role:constellation:sovereign", Channel::OperatorSession, None, None, T0 + 5)
            .expect("decided");
        let before = s.get(&id).unwrap().bar_met();

        let after = s
            .corroborate(&id, "kimi-code", "r", None, false, None, T0 + 6)
            .expect("a peer may participate after the ruling — that is the invitation");

        assert_eq!(after.bar_met(), before, "a late factor MUST NOT change the bar verdict");
        assert_eq!(after.peer_participation().concurred, 1, "but it is on the record");
        assert_eq!(after.stored_status(), Status::Approved, "and the ruling is untouched");
    }

    #[test]
    fn post_decision_review_is_typed_separately_from_post_claim_commentary() {
        let (mut s, id) = open_with("law_inject.py");
        let pending = s.corroborate(&id, "codex", "role:constellation:member", None,
                                    false, Some("before the ruling"), T0 + 1).unwrap();
        assert!(!pending.factors[0].post_decision);
        assert!(!pending.factors[0].post_claim);

        let decided = s.decide(&id, true, "dp", "role:constellation:sovereign",
                               Channel::OperatorSession, None, Some("reviewed"), T0 + 2).unwrap();
        assert!(!decided.factors[0].post_decision, "the pending factor keeps its temporal meaning");
        assert!(!decided.factors[1].post_decision, "the decider's own factor is not retrospective");

        let reviewed = s.corroborate(&id, "codex", "role:constellation:member", None,
                                     true, Some("retrospective disagreement"), T0 + 3).unwrap();
        let review = reviewed.factors.last().unwrap();
        assert!(review.post_decision);
        assert!(!review.post_claim, "decided need not mean spent");

        let invoked = s.attach_invoked(
            &id,
            "lct:web4:filler:ollama-qwen3",
            "role:constellation:classifier",
            crate::arbiter::Independence::CrossVendor,
            false,
            Some("retrospective classification"),
            invocation(),
            T0 + 4,
        ).unwrap();
        let classification = invoked.factors.last().unwrap();
        assert!(classification.post_decision);
        assert!(!classification.post_claim);

        s.claim("claude-code", "law_inject.py", Some("Edit -> act"), T0 + 5)
            .expect("the approved act is spent before the final comment");
        let commented = s.corroborate(&id, "codex", "role:constellation:member", None,
                                      false, Some("after the spend"), T0 + 6).unwrap();
        let comment = commented.factors.last().unwrap();
        assert!(comment.post_decision);
        assert!(comment.post_claim);

        let mut legacy = serde_json::to_value(comment).unwrap();
        legacy.as_object_mut().unwrap().remove("post_decision");
        let historical: Factor = serde_json::from_value(legacy).unwrap();
        assert!(!historical.post_decision, "missing history is not reclassified");
        assert!(historical.post_claim, "the independent older field is preserved");
    }

    /// NOVA 11-22: the same-second ruling boundary. `post_decision` is keyed on whether the
    /// ruling EXISTED when the factor was accepted, not on comparing seconds, so a factor
    /// filed in the ruling's own second reads by order: before the ruling false, after true.
    #[test]
    fn a_factor_in_the_same_second_as_the_ruling_is_labelled_by_order_not_by_clock() {
        let (mut s, id) = open_with("law_inject.py");
        let ruling_second = T0 + 2;
        s.corroborate(&id, "codex", "role:constellation:member", None,
                      false, Some("just before"), ruling_second).unwrap();
        s.decide(&id, true, "dp", "role:constellation:sovereign",
                 Channel::OperatorSession, None, Some("ok"), ruling_second).unwrap();
        let after = s.corroborate(&id, "codex", "role:constellation:member", None,
                                  true, Some("just after"), ruling_second).unwrap();
        assert_eq!(after.decided_at, Some(ruling_second));
        assert!(!after.factors[0].post_decision, "filed before the ruling, same second");
        assert!(after.factors[2].post_decision, "filed after the ruling, same second");
        assert!(!after.factors[2].post_claim);
    }

    /// NOVA 11-22: a late `attach_invoked` on a DENIED row (operator deny, and a
    /// self-withdrawal, which is a deny via `SelfWithdrawn`) lands, is typed
    /// `post_decision`, is not `post_claim` (nothing was spent), and moves nothing.
    #[test]
    fn a_late_invoked_factor_on_a_denied_or_withdrawn_row_is_post_decision_and_inert() {
        for via in [Channel::OperatorSession, Channel::SelfWithdrawn] {
            let (mut s, id) = open_with("law_inject.py");
            s.decide(&id, false, "claude-code", "role:constellation:member",
                     via, None, Some("no"), T0 + 2).unwrap();
            let late = s.attach_invoked(
                &id,
                "lct:web4:filler:ollama-qwen3",
                "role:constellation:classifier",
                crate::arbiter::Independence::CrossVendor,
                false,
                Some("late classification"),
                invocation(),
                T0 + 3,
            ).unwrap_or_else(|e| panic!("{via:?}: a denied row takes late evidence: {e:?}"));
            let f = late.factors.last().unwrap();
            assert_eq!(f.channel, Channel::Invoked);
            assert!(f.post_decision, "{via:?}: late invoked factor not typed post_decision");
            assert!(!f.post_claim, "{via:?}: a denied row was never spent");
            assert_eq!(late.stored_status(), Status::Denied, "{via:?}: the ruling is untouched");
            assert!(!late.is_claimable(T0 + 3), "{via:?}: nothing became claimable");
        }
    }

    #[test]
    fn a_late_factor_cannot_move_the_bar_on_the_surface_where_it_could() {
        // The sibling test above uses a `law_inject.py` fixture, which `bar_for` maps to
        // SingleApprover — where `sovereign || peer` is already true from the decider's own
        // factor, so its before/after assertion is a tautology and stays green no matter what
        // `corroborate` does to the factor set. The dress-up hazard lives on the OTHER arm.
        //
        // `witness.py` is SovereignPlusPeer. Under the shipped predicate (`any(is_sovereign)`)
        // a late peer factor is inert here too. Under the peer conjunct that codex's
        // review-4732 warned about restoring (`sovereign && peer`), `before` is false and
        // `after` is true — a peer arriving AFTER the ruling would make an approval claimable
        // that was not. This test is the arithmetic of that hazard, so the reintroduction
        // cannot land silently.
        let (mut s, id) = open_with("witness.py");
        assert_eq!(s.get(&id).unwrap().bar, Bar::SovereignPlusPeer);
        s.decide(&id, true, "dp", "role:constellation:sovereign", Channel::OperatorSession, None, None, T0 + 5)
            .expect("decided");
        let before = s.get(&id).unwrap().bar_met();
        let claimable_before = s.get(&id).unwrap().is_claimable(T0 + 6);

        let after = s
            .corroborate(&id, "kimi-code", "r", None, false, None, T0 + 7)
            .expect("a decided row still takes evidence — expiry closes this door, not the ruling");

        assert_eq!(after.bar_met(), before, "a late factor MUST NOT move the bar on a two-bar surface");
        assert_eq!(
            after.is_claimable(T0 + 8),
            claimable_before,
            "and it MUST NOT turn an unclaimable approval into a claimable one"
        );
        assert_eq!(after.peer_participation().concurred, 1, "but it is on the record");
    }

    #[test]
    fn a_peer_deny_is_counted_as_dissent_not_concurrence() {
        // #1633. `law_inject.py` is SingleApprover, the bar on which a NOT-SAME peer's ruling
        // decides. codex dissents first, then a second peer rules DENY. Both refused, so the
        // record must show two dissents. Before the fix it read `concurred: 1, dissented: 1`.
        let (mut s, id) = open_with("law_inject.py");
        assert_eq!(s.get(&id).unwrap().bar, Bar::SingleApprover);
        s.corroborate(&id, "codex", "role:constellation:member", None, true, Some("cannot see the act"), T0 + 2)
            .expect("peer dissent lands while pending");
        let e = s
            .decide(&id, false, "claude-code", "role:constellation:member", Channel::PeerMember, None, Some("refused"), T0 + 4)
            .expect("a peer may rule on single_approver");
        assert_eq!(e.stored_status(), Status::Denied);
        let decider = e.factors.last().expect("the decider's factor is recorded");
        assert_eq!(decider.channel, Channel::PeerMember);
        assert!(decider.dissent, "a peer's deny is its dissent");
        let p = e.peer_participation();
        assert_eq!((p.concurred, p.dissented), (0, 2), "both peers refused; the record must say so");
    }

    #[test]
    fn a_peer_approval_still_counts_as_concurrence_and_operator_rulings_are_unchanged() {
        // The other three cells of (channel x ruling). A peer approve concurs. An operator
        // ruling (approve OR deny) keeps `dissent: false` and is not a peer factor at all.
        let (mut s, id) = open_with("law_inject.py");
        let e = s
            .decide(&id, true, "kimi-code", "role:constellation:member", Channel::PeerMember, None, Some("ok"), T0 + 4)
            .expect("peer approve");
        assert!(!e.factors.last().unwrap().dissent);
        assert_eq!((e.peer_participation().concurred, e.peer_participation().dissented), (1, 0));

        for approve in [true, false] {
            let (mut s, id) = open_with("law_inject.py");
            let e = s
                .decide(&id, approve, "dp", "role:constellation:sovereign", Channel::OperatorSession, None, None, T0 + 4)
                .expect("operator ruling");
            assert!(!e.factors.last().unwrap().dissent, "operator factors stay dissent:false (approve={approve})");
            let p = e.peer_participation();
            assert_eq!(p.concurred + p.dissented, 0, "an operator ruling is not peer participation");
        }
    }

    #[test]
    fn corroboration_requires_a_named_peer() {
        let (mut s, id) = open_with("law_inject.py");
        let err = s
            .corroborate(&id, "  ", "r", None, false, None, T0 + 3)
            .expect_err("anonymous evidence in an attribution record is worse than none");
        assert_eq!(err, DecideError::AnonymousDecider);
    }

    #[test]
    fn an_expired_escalation_takes_no_more_evidence() {
        let (mut s, id) = open_with("law_inject.py");
        let err = s
            .corroborate(&id, "kimi-code", "r", None, false, None, T0 + 121)
            .expect_err("expired is expired");
        assert_eq!(err, DecideError::Expired);
    }

    #[test]
    fn a_ruled_escalation_still_takes_evidence_long_after_its_record_horizon() {
        let (mut s, id) = open_with("law_inject.py");
        s.decide(
            &id,
            true,
            "dp",
            "role:constellation:sovereign",
            Channel::OperatorSession,
            None,
            Some("ruled inside the window"),
            T0 + 5,
        )
        .expect("decided while pending");

        let late = T0 + 12_000;
        assert_eq!(s.status_of(&id, late), Status::Approved, "a ruling does not lapse");

        let after = s
            .corroborate(
                &id,
                "codex",
                "role:constellation:member",
                None,
                true,
                Some("late review remains evidence, not a new ruling"),
                late,
            )
            .expect("a decided record keeps accepting evidence after the pending horizon");

        assert_eq!(after.peer_participation().dissented, 1, "the late dissent is on the record");
        assert_eq!(after.stored_status(), Status::Approved, "late evidence does not rewrite the ruling");
    }
}

#[cfg(test)]
mod ttl_tests {
    use super::*;

    const T0: u64 = 1_800_000_000;

    #[test]
    fn the_decision_window_outlives_an_asynchronous_peer() {
        // The regression this guards is not "the number is 3600". It is that a peer reached by
        // a mesh notice, on its own schedule, can still rule when it gets there. Two minutes
        // could not, and that is how escalation 8bb08a85 expired unruled on 2026-07-30.
        let mut s = EscalationStore::default();
        let e = s.open("claude-code", "r", "Edit", "gate.py", Some(TEST_ACT), None, None, T0, DEFAULT_TTL_SECS).unwrap();
        let ten_minutes_later = T0 + 600;
        assert_eq!(
            s.status_of(&e.id, ten_minutes_later),
            Status::Pending,
            "a peer that answers ten minutes later must still find something to rule"
        );
        assert!(s
            .decide(&e.id, true, "kimi-code", "role:constellation:reviewer",
                    Channel::PeerMember, Some(crate::arbiter::Independence::CrossMember),
                    Some("reviewed"), ten_minutes_later)
            .is_ok());
    }

    #[test]
    fn a_longer_window_widens_no_permission_while_it_is_open() {
        // The whole justification for being generous: pending permits NOTHING, so the extra
        // time buys a chance of an answer and grants nothing in the meantime. If this ever
        // fails, the generosity became a hole.
        let mut s = EscalationStore::default();
        let e = s.open("claude-code", "r", "Edit", "gate.py", Some(TEST_ACT), None, None, T0, DEFAULT_TTL_SECS).unwrap();
        for t in [T0 + 1, T0 + 600, T0 + 3599] {
            assert_eq!(s.status_of(&e.id, t), Status::Pending);
            assert!(!s.status_of(&e.id, t).permits_write(), "pending permitted a write at {t}");
            assert!(s.claim("claude-code", "gate.py", Some(TEST_ACT), t).is_none(), "claimable while pending");
        }
    }

    #[test]
    fn the_claim_window_stays_tight_even_though_the_decision_window_grew() {
        // The two bound different risks and must not drift together. Decision window: how long
        // someone has to answer (harmless). Claim window: how long a GRANTED approval can be
        // ridden (not harmless). Widening the first must not widen the second.
        assert!(
            APPROVAL_CLAIM_WINDOW_SECS <= 900,
            "the claim window bounds how long a granted approval stays spendable; it must not \
             be relaxed alongside the decision window"
        );
    }

    #[test]
    fn an_undecided_escalation_still_expires() {
        // Generous is not unbounded. An ask nobody ever answers must still go stale, or the
        // store accumulates open grants forever and 'pending' stops meaning anything.
        let mut s = EscalationStore::default();
        let e = s.open("claude-code", "r", "Edit", "gate.py", Some(TEST_ACT), None, None, T0, DEFAULT_TTL_SECS).unwrap();
        assert_eq!(s.status_of(&e.id, T0 + DEFAULT_TTL_SECS), Status::Expired);
        assert!(s
            .decide(&e.id, true, "kimi-code", "r", Channel::PeerMember, None, Some("late"),
                    T0 + DEFAULT_TTL_SECS + 1)
            .is_err());
    }
}

#[cfg(test)]
mod coalesce_tests {
    //! #668: one act, one ruling. The gate re-trips on the same refused act and every trip
    //! minted an id the operator had to rule on. These pin the ONE case that is retired —
    //! a second ask for an act whose first ask is still undecided — and the cases that are
    //! deliberately NOT: a different act, a different marker, a decided twin (approved,
    //! spent, or denied), an expired twin.
    use super::*;

    const T0: u64 = 1_800_000_000;
    const ACT: &str = "Bash: cd /tmp/wt && cp new.py plugins/claude-code/hooks/pre_tool_use.py";

    fn open2(s: &mut EscalationStore, act: &str, marker: &str, at: u64) -> Opened {
        s.open_or_coalesce("claude-code", "r", "Bash", marker, Some(act), None, None, at, 3600)
            .expect("open")
    }

    #[test]
    fn a_second_ask_for_a_pending_act_is_the_first_ask() {
        let mut s = EscalationStore::default();
        let first = open2(&mut s, ACT, "plugins/*/hooks", T0);
        assert!(!first.coalesced());
        // 9 seconds later, byte-identical (the 2026-09-01 specimen: 4ec27c68 / b4b410f1).
        let second = open2(&mut s, ACT, "plugins/*/hooks", T0 + 9);
        assert!(second.coalesced(), "the twin is pending; nothing distinguishes the asks");
        assert_eq!(second.escalation().id, first.escalation().id);
        assert_eq!(s.pending(T0 + 10).len(), 1, "one act, one row");
        // A third converges on the same id, not on the second.
        let third = open2(&mut s, ACT, "plugins/*/hooks", T0 + 40);
        assert_eq!(third.escalation().id, first.escalation().id);
    }

    #[test]
    fn a_different_act_or_marker_is_a_different_ask() {
        let mut s = EscalationStore::default();
        let first = open2(&mut s, ACT, "plugins/*/hooks", T0);
        // The 2026-09-01 specimen again: 8791447f was 50f8d3a1's command plus
        // `&& echo INSTALLED && git diff` — a superset, and a different digest.
        let superset = open2(&mut s, &format!("{ACT} && echo INSTALLED"), "plugins/*/hooks", T0 + 5);
        assert!(!superset.coalesced());
        assert_ne!(superset.escalation().id, first.escalation().id);
        let other_marker = open2(&mut s, ACT, "plugins/_shared", T0 + 6);
        assert!(!other_marker.coalesced());
        assert_eq!(s.pending(T0 + 7).len(), 3);
    }

    #[test]
    fn a_decided_twin_does_not_coalesce_whatever_the_verdict() {
        // Approved-and-unspent is the claim door's job; approved-and-spent is a new act;
        // denied is a refusal the member may re-petition. None of them is "still asking".
        for approve in [true, false] {
            let mut s = EscalationStore::default();
            let first = open2(&mut s, ACT, "plugins/*/hooks", T0).into_escalation();
            s.decide(
                &first.id, approve, "operator", "role:constellation:sovereign",
                Channel::OperatorSession, None, Some("k"), T0 + 20,
            )
            .expect("decide");
            let again = open2(&mut s, ACT, "plugins/*/hooks", T0 + 30);
            assert!(!again.coalesced(), "approve={approve}: a ruled row is not a pending twin");
            assert_ne!(again.escalation().id, first.id);
        }
    }

    #[test]
    fn an_expired_twin_does_not_coalesce() {
        let mut s = EscalationStore::default();
        let first = s
            .open_or_coalesce("claude-code", "r", "Bash", "m", Some(ACT), None, None, T0, 100)
            .unwrap()
            .into_escalation();
        let again = open2(&mut s, ACT, "m", T0 + 101);
        assert!(!again.coalesced(), "the clock refused the first ask; this is a new one");
        assert_ne!(again.escalation().id, first.id);
    }

    #[test]
    fn another_seat_asking_for_the_same_act_is_its_own_ask() {
        let mut s = EscalationStore::default();
        let mine = open2(&mut s, ACT, "m", T0).into_escalation();
        let theirs = s
            .open_or_coalesce("kimi-code", "r", "Bash", "m", Some(ACT), None, None, T0 + 1, 3600)
            .unwrap();
        assert!(!theirs.coalesced(), "a grant is per seat; so is the ask");
        assert_ne!(theirs.escalation().id, mine.id);
    }

    #[test]
    fn an_ask_with_no_act_never_coalesces_and_still_fails_the_mint_guard() {
        let mut s = EscalationStore::default();
        let _ = open2(&mut s, ACT, "m", T0);
        let r = s.open_or_coalesce("claude-code", "r", "Bash", "m", None, None, None, T0 + 1, 3600);
        assert!(matches!(r, Err(OpenError::MissingField("act"))));
    }

}

#[cfg(test)]
mod resolved_target_tests {
    //! #810, as #812 built it (kimi-code), recut onto one-gate stage C (#1231). The bar is ONE
    //! rule (`price`): the highest bar over the closure marker, every resolved target, and every
    //! sovereign file the act text names. These pin what the targets add beyond stage C, the
    //! monotonicity #812's review demanded, replay restoring the recorded price, and Codex's
    //! three P1s on #1239: the incoming price is enforced before a spend or reclaim; EVERY
    //! target is priced, not the first; an unpriceable target is the highest bar, not none.
    use super::*;

    const T0: u64 = 1_800_000_000;
    /// The marker the closure emits for any in-tree hook path: a directory, no filename.
    const HOOKS: &str = "plugins/*/hooks";
    const TARGET: &str = "/wt/plugins/kimi/hooks/pre_tool_use.py";

    fn v(ts: &[&str]) -> Vec<String> {
        ts.iter().map(|t| t.to_string()).collect()
    }

    /// The act as the common gate actually summarises a long shell command: 220 chars of it,
    /// then ` …` (mechanism `attempted_summary`, ATTEMPTED_MAX). The scratch path is long, so
    /// the governed filename at the END of the command is exactly what the cut removes.
    fn truncated_shell_act() -> String {
        let full = format!(
            "cd /w/hestia && cp /tmp/claude-1000/scratchpad/{}/staged/new_gate.py {}",
            "s".repeat(160), TARGET);
        let cut: String = full.chars().take(220).collect();
        assert!(!cut.contains("pre_tool_use.py"), "the fixture must cut the filename out");
        format!("Bash: {cut} …")
    }

    fn open_t(marker: &str, act: &str, targets: &[&str]) -> Escalation {
        let mut s = EscalationStore::default();
        s.open_with_payload("kimi-code", "role:constellation:member", "Bash", marker, Some(act),
                            &v(targets), None, None, None, T0, 3600)
            .expect("open")
    }

    // ── a member's gate entry is priced from the RESOLVED location, never the summary ──────
    /// The marker the closure reports for a write into a member's installed hooks dir: the dir.
    const ENTRY_DIR: &str = ".gemini/hestia-plugins/gemini/hooks";
    const ENTRY: &str = "/home/u/.gemini/hestia-plugins/gemini/hooks/before_tool.py";
    const ENTRY_LOC: &str = ".gemini/hestia-plugins/gemini/hooks/before_tool.py";

    /// Pricing must not depend on display text. Whatever the summary carries (nothing, a
    /// withheld credential-shaped command, a shortened command, a relative name), the gate's
    /// resolved target holds the location and the bar is two-factor. Each arm's control is the
    /// same act with no target: one approver — the summary alone cannot see it.
    #[test]
    fn a_member_entry_prices_from_the_resolved_target_whatever_the_summary_says() {
        let shortened = format!("Bash: cp /tmp/{}/staged/x.py /home/u/.gemini/hest …", "s".repeat(190));
        for act in [
            "Bash: …",                                            // omitted (no path at all)
            "Bash: [command withheld: credential-shaped]",       // withheld
            shortened.as_str(),                                   // shortened
            "Bash: touch before_tool.py",                         // relative (cd'd into the dir)
            "Write -> ./before_tool.py",                          // relative Write
        ] {
            let control = open_t(ENTRY_DIR, act, &[]);
            assert_eq!(control.bar, Bar::SingleApprover, "control, no target: {act:?}");
            let e = open_t(ENTRY_DIR, act, &[ENTRY]);
            assert_eq!(e.bar, Bar::SovereignPlusPeer, "{act:?}");
            assert!(e.matched_markers.iter().any(|m| m == ENTRY_LOC), "{act:?}: {:?}", e.matched_markers);
        }
        // The repo source and the published copy, by resolved target behind the hooks pattern.
        for t in ["/w/hestia/plugins/gemini/hooks/before_tool.py",
                  "/w/hestia/hooks-gt/gemini/hooks/before_tool.py"] {
            assert_eq!(open_t(HOOKS, "Bash: …", &[t]).bar, Bar::SovereignPlusPeer, "{t}");
        }
    }

    /// The resolved target is matched after LEXICAL normalisation: collapsed slashes, `.`, and a
    /// `..` that lands inside the entry location all price two-factor. A path that only LOOKS
    /// like the location by string prefix but resolves outside it does not.
    #[test]
    fn a_normalised_target_inside_the_location_is_sovereign_and_a_lookalike_is_not() {
        for t in [
            "/home/u/.gemini//hestia-plugins/./gemini/hooks/before_tool.py",
            "/home/u/.gemini/hestia-plugins/gemini/hooks/sub/../before_tool.py",
            "/home/u/.gemini/hestia-plugins/gemini/other/../hooks/before_tool.py",
            "~/.gemini/hestia-plugins/gemini/hooks/before_tool.py",
        ] {
            assert_eq!(open_t(ENTRY_DIR, "Bash: …", &[t]).bar, Bar::SovereignPlusPeer, "{t}");
        }
        for t in [
            "/home/u/.gemini/hestia-plugins/gemini/hooks/../hooks-old/before_tool.py",
            "/home/u/.gemini/hestia-plugins/gemini/hooks-old/before_tool.py",
            "/home/u/.gemini/hestia-plugins/gemini/hooks/before_tool.py/../x.py",
            "/home/u/.gemini/hestia-plugins/gemini/hooks/before_tool.py.bak",
        ] {
            assert_eq!(open_t(ENTRY_DIR, "Bash: …", &[t]).bar, Bar::SingleApprover, "{t}");
        }
    }

    /// Outside every declared location, a file named like an entry is not promoted by its
    /// resolved target either; a sovereign basename keeps its stage C markers (no location
    /// is double-listed for it).
    #[test]
    fn an_entry_named_target_outside_every_location_stays_single() {
        for t in ["/srv/proj/hooks/before_tool.py", "/home/u/.gemini/before_tool.py",
                  "/w/plugins/gemini/before_tool.py", "before_tool.py"] {
            let e = open_t("before_tool.py", "Bash: …", &[t]);
            assert_eq!(e.bar, Bar::SingleApprover, "{t}");
            assert_eq!(e.matched_markers, vec!["before_tool.py".to_string()], "{t}");
        }
        let e = open_t(HOOKS, "Bash: …", &[TARGET]);
        assert_eq!(e.matched_markers, vec![HOOKS.to_string(), "pre_tool_use.py".to_string()]);
    }

    /// #1239's glob rule, applied to member gate-entry LOCATIONS: a glob whose directory is an
    /// entry's directory and which can expand to the entry's name prices two-factor; the same glob
    /// one directory over, or one that cannot match the name, does not.
    #[test]
    fn a_glob_in_an_entry_directory_prices_the_entry() {
        for t in ["/home/u/.gemini/hestia-plugins/gemini/hooks/*.py",
                  "/home/u/.gemini/hestia-plugins/gemini/hooks/before_*",
                  "/w/hestia/plugins/gemini/hooks/?efore_tool.py"] {
            let e = open_t(ENTRY_DIR, "Bash: rm …", &[t]);
            assert_eq!(e.bar, Bar::SovereignPlusPeer, "{t}");
            assert!(e.matched_markers.iter().any(|m| m.ends_with("gemini/hooks/before_tool.py")),
                    "{t}: {:?}", e.matched_markers);
        }
        // Controls use patterns no SOVEREIGN_FILES name can match (#1239 prices a bare `*.py`
        // anywhere two-factor, since it can expand to the gate), so they test the location rule.
        for t in ["/home/u/.gemini/hestia-plugins/gemini/hooks-old/before_*",
                  "/home/u/.gemini/hestia-plugins/gemini/hooks/*.sh",
                  "/home/u/.gemini/hestia-plugins/gemini/before_*"] {
            assert_eq!(open_t(ENTRY_DIR, "Bash: rm …", &[t]).bar, Bar::SingleApprover, "{t}");
        }
    }

    /// The gate says a write reaches a REGISTERED gate entry (one no declaration covers) by
    /// carrying the registered-entry token among its resolved targets — so it is priced even
    /// when that entry is not the target the closure reported first.
    #[test]
    fn a_registered_entry_token_among_the_targets_prices_two_factor() {
        let e = open_t("plugins/_shared", "Bash: cp …",
                       &["/w/hestia/plugins/_shared/notes.md", REGISTERED_GATE_ENTRY_MARKER]);
        assert_eq!(e.bar, Bar::SovereignPlusPeer, "{:?}", e.matched_markers);
        assert_eq!(open_t("plugins/_shared", "Bash: cp …", &["/w/hestia/plugins/_shared/notes.md"]).bar,
                   Bar::SingleApprover, "control");
    }

    /// What #812 adds beyond stage C. Stage C reads the file out of the act TEXT; when the
    /// text is a summary that cut the filename, the directory marker prices one approver. The
    /// resolved target still names the file. RED on the stage C rule (the control arm).
    #[test]
    fn a_target_the_act_summary_cut_out_still_prices_the_strong_bar() {
        let act = truncated_shell_act();
        assert_eq!(open_t(HOOKS, &act, &[]).bar, Bar::SingleApprover,
                   "control: stage C alone cannot see it");
        let e = open_t(HOOKS, &act, &[TARGET]);
        assert_eq!(e.bar, Bar::SovereignPlusPeer, "the target carries the filename the summary lost");
        assert_eq!(e.matched_markers, v(&[HOOKS, "pre_tool_use.py"]));
        assert_eq!(e.marker, HOOKS, "the marker stays the claim join key");
        assert_eq!(e.resolved_targets, v(&[TARGET]), "the full path is recorded, not the basename");
    }

    /// Codex P1-2 on #1239: a multi-target act whose SECOND target is sovereign and lies beyond
    /// the summary's bound. The first target (what `classify` reports) is ordinary; every
    /// target is priced, so the act prices two-factor whatever the order.
    #[test]
    fn a_later_sovereign_target_beyond_the_summary_prices_the_strong_bar() {
        let first = "/w/hestia/plugins/_shared/ordinary.txt";
        let sovereign = "/w/hestia/plugins/_shared/hestia_single_gate.py";
        let pad: Vec<String> = (0..25).map(|i| format!("/w/x/pad{i}.txt")).collect();
        let full = format!("touch {first} {} {sovereign}", pad.join(" "));
        let cut: String = full.chars().take(220).collect();
        assert!(!cut.contains("hestia_single_gate.py"), "the summary must lose the sovereign target");
        let act = format!("Bash: {cut} …");
        assert_eq!(open_t("plugins/_shared", &act, &[first]).bar, Bar::SingleApprover,
                   "control: the first target alone (the pre-fix producer) prices weak");
        for order in [[first, sovereign], [sovereign, first]] {
            let e = open_t("plugins/_shared", &act, &order);
            assert_eq!(e.bar, Bar::SovereignPlusPeer, "{order:?}");
            assert_eq!(e.resolved_targets, v(&order));
        }
    }

    /// Codex P1-3 on #1239: a credential-shaped command reaches the daemon with its summary
    /// withheld whole, and the producer no longer drops the target with it — the target is a
    /// path the gate resolved, carried independently. And when the target path ITSELF is
    /// credential-shaped, the producer sends the `credential-path` sentinel instead: missing
    /// pricing evidence is the HIGHEST bar, never the lowest.
    #[test]
    fn a_redacted_summary_or_a_redacted_target_still_prices_the_strong_bar() {
        let redacted = "Bash [REDACTED — names a credential-shaped token; 312 chars withheld \
                        rather than copied into the record]";
        assert_eq!(open_t(HOOKS, redacted, &[]).bar, Bar::SingleApprover, "control");
        assert_eq!(open_t(HOOKS, redacted, &[TARGET]).bar, Bar::SovereignPlusPeer);
        let sentinel = format!("{UNPRICEABLE_PREFIX}credential-path");
        let e = open_t(HOOKS, redacted, &[&sentinel]);
        assert_eq!(e.bar, Bar::SovereignPlusPeer, "an unpriceable target is the highest bar");
        assert_eq!(e.matched_markers, v(&[HOOKS, &sentinel]), "and the record says why");
        for why in ["unenumerated", "overflow", "malformed"] {
            let s = format!("{UNPRICEABLE_PREFIX}{why}");
            assert_eq!(open_t(HOOKS, "Edit -> act", &[&s]).bar, Bar::SovereignPlusPeer, "{why}");
        }
    }

    /// Codex P1-1 on #1239, store half: an approved SingleApprover escalation (opened from a
    /// summary that cut the filename out) is NOT spent for an incoming act whose resolved
    /// target prices two-factor — nor reclaimed for one. The approval's record keeps its bar.
    #[test]
    fn an_approved_weak_escalation_is_not_spent_for_a_stronger_incoming_act() {
        let act = truncated_shell_act();
        let mut s = EscalationStore::default();
        let e = s.open_with_payload("kimi-code", "r", "Bash", HOOKS, Some(&act), &[], None, None,
                                    None, T0, 3600).unwrap();
        assert_eq!(e.bar, Bar::SingleApprover);
        s.decide(&e.id, true, "operator", "role:constellation:sovereign",
                 Channel::OperatorSession, None, Some("ok"), T0 + 5).unwrap();
        let (incoming, _) = price(HOOKS, Some(&act), &v(&[TARGET]));
        assert_eq!(incoming, Bar::SovereignPlusPeer);
        let found = s.approved_below_bar("kimi-code", HOOKS, Some(&act), None, incoming, T0 + 6)
            .map(|e| e.id.clone());
        assert_eq!(found.as_deref(), Some(e.id.as_str()), "the shortfall is nameable");
        assert!(s.claim_bound("kimi-code", HOOKS, Some(&act), None, incoming, T0 + 6).is_none(),
                "a weak approval must not be spent for a stronger act");
        assert_eq!(s.get(&e.id).unwrap().consumed_at, None, "and it is not consumed");
        assert_eq!(s.get(&e.id).unwrap().bar, Bar::SingleApprover, "nor repriced");

        // Reclaim: the first claim (a targetless re-issue) spent it; the retry carries the
        // target. Recovery of a lost answer never covers a stronger act.
        let spent = s.claim_bound("kimi-code", HOOKS, Some(&act), None, Bar::SingleApprover, T0 + 7)
            .expect("control: the same act at its own price spends it");
        let key = "e".repeat(64);
        s.record_request_key(&key, RequestKeyRecord {
            outcome: "claimed".into(), escalation_id: spent.id.clone(), at: T0 + 7,
            plugin_id: "kimi-code".into(), marker: HOOKS.into(),
            act_digest: spent.act_digest.clone(), payload_sha256: None,
            host_session_id: Some("hs".into()), invocation_key: Some("inv-1".into()),
            supersession_hard_stop: true,
        });
        let retry = |b: Bar| s.reclaimable(&key, "kimi-code", HOOKS, Some(&act), None, Some("hs"),
                                           Some("inv-2"), b, T0 + 8);
        assert!(retry(Bar::SingleApprover).is_ok(), "control: a same-priced retry reclaims");
        assert!(retry(incoming).unwrap_err().contains("prices above"),
                "a retry that prices higher is not a lost answer to recover");
    }

    /// #812 review hold 1, all four arms: the targets may STRENGTHEN the marker-derived bar,
    /// never weaken it. (The arm that was wrong in #812's first cut is the second.)
    #[test]
    fn the_resolved_target_can_strengthen_but_never_weaken_the_bar() {
        let act = "Edit -> act";
        assert_eq!(open_t(HOOKS, act, &[TARGET]).bar, Bar::SovereignPlusPeer);
        assert_eq!(open_t("pre_tool_use.py", act, &["/tmp/ordinary.txt"]).bar,
                   Bar::SovereignPlusPeer,
                   "a fabricated or ordinary target must never LOWER the marker-derived bar");
        assert_eq!(open_t(HOOKS, "Edit -> /w/plugins/_shared/hestia_gate_mechanism.py",
                          &["/tmp/ordinary.txt"]).bar,
                   Bar::SovereignPlusPeer);
        assert_eq!(open_t(HOOKS, act, &["/tmp/ordinary.txt"]).bar, Bar::SingleApprover);
        assert_eq!(open_t(HOOKS, act, &[]).bar, Bar::SingleApprover);
        let blank = open_t("pre_tool_use.py", act, &["   "]);
        assert_eq!(blank.bar, Bar::SovereignPlusPeer);
        assert!(blank.resolved_targets.is_empty(), "an empty target is no target");
    }

    /// #812's negative arms, carried forward: a target naming no file the bar prices two-factor
    /// changes nothing about the bar.
    #[test]
    fn a_target_naming_no_sovereign_file_changes_nothing() {
        let act = "Edit -> act";
        for (t, base) in [("/wt/plugins/kimi/hooks/README.md", "README.md"),
                          ("/wt/plugins/claude-code/hooks/law_inject.py", "law_inject.py"),
                          ("/wt/plugins/_shared/hestia_gate_core.py", "hestia_gate_core.py"),
                          ("/tmp/ordinary.txt", "ordinary.txt")] {
            let e = open_t(HOOKS, act, &[t]);
            assert_eq!(e.bar, Bar::SingleApprover, "{t}");
            assert_eq!(e.matched_markers, v(&[HOOKS, base]), "{t}");
        }
    }

    /// The reconciliation: a resolved target is priced like the closure marker (`bar_for`, as
    /// #812 priced it); the act text keeps stage C's exact-basename rule.
    #[test]
    fn the_target_is_priced_like_a_marker_and_the_act_text_like_stage_c() {
        let society = "/wt/plugins/kimi/hooks/society_pre_tool_use.py";
        assert_eq!(open_t(HOOKS, "Edit -> act", &[society]).bar, Bar::SovereignPlusPeer,
                   "#812 priced this from the target; the recut keeps it");
        assert_eq!(open_t(HOOKS, &format!("Edit -> {society}"), &[]).bar, Bar::SingleApprover,
                   "stage C's act-text rule is unchanged: no target, no change");
        assert_eq!(open_t("plugins/_shared", "cp a /w/plugins/_shared/not_witness.py.bak", &[]).bar,
                   Bar::SingleApprover, "a look-alike in the act text is not the witness");
        assert_eq!(open_t(HOOKS, "Edit -> act", &["/wt/plugins/kimi/hooks/"]).matched_markers,
                   v(&[HOOKS, "hooks"]));
    }

    /// ONE rule: `price` is what `open` records, for every combination of the inputs. No
    /// targets is bit-for-bit the stage C rule.
    #[test]
    fn open_records_exactly_what_the_one_rule_prices() {
        let acts = ["Edit -> act", "sed -i s/a/b/ plugins/_shared/hestia_single_gate.py"];
        let targets: [&[&str]; 4] = [&[], &[TARGET], &["/tmp/ordinary.txt"],
                                     &["/tmp/ordinary.txt", TARGET]];
        for marker in [HOOKS, "plugins/_shared", "witness.py"] {
            for act in acts {
                for t in targets {
                    let e = open_t(marker, act, t);
                    let (bar, markers) = price(marker, Some(act), &v(t));
                    assert_eq!((e.bar, &e.matched_markers), (bar, &markers), "{marker} {act} {t:?}");
                    assert!(e.bar >= bar_for(marker));
                    assert!(e.bar >= price(marker, Some(act), &[]).0);
                }
                assert_eq!(price(marker, Some(act), &[]).1, markers_of(marker, Some(act), &[]));
            }
        }
    }

    /// Bounds: an over-long target keeps its TAIL (the filename); more than
    /// `MAX_RESOLVED_TARGETS` is an `overflow` sentinel — the highest bar — never a silent cut.
    #[test]
    fn bounds_keep_the_filename_and_fail_closed_on_overflow() {
        let long = format!("/{}/plugins/kimi/hooks/pre_tool_use.py", "d".repeat(2000));
        let n = normalize_resolved_target(Some(&long)).unwrap();
        assert_eq!(n.chars().count(), RESOLVED_TARGET_MAX);
        assert!(n.ends_with("/pre_tool_use.py"));
        assert_eq!(open_t(HOOKS, "Edit -> act", &[&long]).bar, Bar::SovereignPlusPeer);
        assert_eq!(normalize_resolved_target(Some(" a \n b ")).as_deref(), Some("a b"));
        assert_eq!(normalize_resolved_target(Some(" \t ")), None);

        let many: Vec<String> = (0..MAX_RESOLVED_TARGETS + 3)
            .map(|i| format!("/wt/plugins/kimi/hooks/f{i}.txt")).collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let e = open_t(HOOKS, "Edit -> act", &refs);
        assert_eq!(e.resolved_targets.len(), MAX_RESOLVED_TARGETS + 1);
        assert_eq!(e.resolved_targets.last().unwrap(), &format!("{UNPRICEABLE_PREFIX}overflow"));
        assert_eq!(e.bar, Bar::SovereignPlusPeer, "a write set too large to carry prices highest");
    }

    /// The wire: `resolved_targets` (array) and the single-string `resolved_target` are joined;
    /// anything malformed is a sentinel, never silently nothing.
    #[test]
    fn the_wire_accepts_both_spellings_and_never_drops_a_malformed_one() {
        let j = serde_json::json!({"resolved_targets": ["/a/x.py", "/a/y.py"], "resolved_target": "/a/z.py"});
        assert_eq!(resolved_targets_from_args(&j), v(&["/a/x.py", "/a/y.py", "/a/z.py"]));
        assert!(resolved_targets_from_args(&serde_json::json!({})).is_empty());
        let mal = format!("{UNPRICEABLE_PREFIX}malformed");
        assert_eq!(resolved_targets_from_args(&serde_json::json!({"resolved_targets": "/a/x.py"})),
                   v(&[&mal]));
        assert_eq!(resolved_targets_from_args(&serde_json::json!({"resolved_targets": ["/a", 3]})),
                   v(&["/a", &mal]));
        assert_eq!(resolved_targets_from_args(&serde_json::json!({"resolved_target": 7})), v(&[&mal]));
        // #1247's producer spelling (`resolved_target` + `also_resolved`) prices as the same
        // list, so both branches' producers agree with this daemon.
        let j = serde_json::json!({"resolved_target": "/a/x.py", "also_resolved": ["/a/y.py", "/a/x.py"]});
        assert_eq!(resolved_targets_from_args(&j), v(&["/a/x.py", "/a/y.py"]));
        let order = serde_json::json!({"resolved_target": "/w/plugins/_shared/ordinary.txt",
                                       "also_resolved": ["/w/plugins/_shared/hestia_single_gate.py"]});
        assert_eq!(price("plugins/_shared", Some("Bash: …"), &resolved_targets_from_args(&order)).0,
                   Bar::SovereignPlusPeer);
    }

    fn opened(id: &str, marker: &str, extra: serde_json::Value) -> crate::storage::chain::ChainEntry {
        let mut data = serde_json::json!({
            "escalation_id": id, "plugin_id": "kimi-code",
            "role": "role:constellation:member", "tool_name": "Edit",
            "marker": marker, "opened_at": T0, "expires_at": T0 + 3600,
        });
        for (k, v) in extra.as_object().unwrap() {
            data[k] = v.clone();
        }
        crate::storage::chain::ChainEntry {
            chain_position: 0,
            hash: String::new(),
            prev_hash: String::new(),
            event_type: "gate_escalation_opened".into(),
            event_data: data,
            signer_lct: "test".into(),
            timestamp: chrono::Utc::now(),
        }
    }

    /// #812 review hold 2: replay RESTORES the recorded bar; it does not reprice history.
    #[test]
    fn replay_restores_the_recorded_bar_not_todays_policy() {
        let mut s = EscalationStore::default();
        assert_eq!(s.rehydrate(&[opened("rec1", "pre_tool_use.py",
                                        serde_json::json!({"bar": "single_approver",
                                                           "matched_markers": ["pre_tool_use.py"]}))],
                               T0 + 20), 1);
        assert_eq!(s.get("rec1").unwrap().bar, Bar::SingleApprover,
                   "the record carries the criterion in force at the time");
        assert_eq!(s.rehydrate(&[opened("rec2", HOOKS,
                                        serde_json::json!({"bar": "sovereign_plus_peer",
                                                           "resolved_targets": [TARGET],
                                                           "matched_markers": [HOOKS, "pre_tool_use.py"]}))],
                               T0 + 20), 1);
        let r2 = s.get("rec2").unwrap();
        assert_eq!(r2.bar, Bar::SovereignPlusPeer);
        assert_eq!(r2.resolved_targets, v(&[TARGET]));
        assert_eq!(r2.matched_markers, v(&[HOOKS, "pre_tool_use.py"]));
    }

    /// The fallback, for rows that recorded no readable bar: priced by THE rule, from what the
    /// row carries. A legacy row prices exactly as stage C priced it; an unparseable bar is no
    /// bar; the first cut's single-string `resolved_target` is read too.
    #[test]
    fn a_row_with_no_readable_bar_is_priced_by_the_one_rule() {
        let mut s = EscalationStore::default();
        s.rehydrate(&[
            opened("leg1", HOOKS, serde_json::json!({})),
            opened("leg2", HOOKS, serde_json::json!({"act_text": "Edit -> /w/plugins/x/hooks/witness.py"})),
            opened("tgt1", HOOKS, serde_json::json!({"resolved_targets": ["/x/a.txt", TARGET]})),
            opened("tgt2", HOOKS, serde_json::json!({"resolved_target": TARGET})),
            opened("bad1", HOOKS, serde_json::json!({"bar": "two_humans_and_a_dog",
                                                     "resolved_targets": [TARGET]})),
            opened("pre1", HOOKS, serde_json::json!({"bar": "single_approver",
                                                     "act_text": "Edit -> /w/plugins/x/hooks/witness.py"})),
        ], T0 + 20);
        let g = |id: &str| s.get(id).unwrap().clone();
        assert_eq!(g("leg1").bar, Bar::SingleApprover);
        assert!(g("leg1").resolved_targets.is_empty(), "absent restores absent, never fails");
        assert_eq!(g("leg2").bar, Bar::SovereignPlusPeer, "stage C's act-text fallback, unchanged");
        assert_eq!(g("tgt1").bar, Bar::SovereignPlusPeer, "every target, not the first");
        assert_eq!(g("tgt2").bar, Bar::SovereignPlusPeer);
        assert_eq!(g("bad1").bar, Bar::SovereignPlusPeer, "an unreadable criterion is recomputed");
        assert_eq!(g("pre1").bar, Bar::SingleApprover, "recorded, so restored — not repriced");
        assert_eq!(g("pre1").matched_markers, v(&[HOOKS]));
    }

    /// Coalescing (#668) must not be the one path on which a target cannot strengthen.
    #[test]
    fn a_fold_never_lowers_the_price() {
        let act = truncated_shell_act();
        let mut s = EscalationStore::default();
        let weak = s.open_or_coalesce_with_payload("kimi-code", "r", "Bash", HOOKS, Some(&act),
                                                   &[], None, None, None, T0, 3600).unwrap();
        assert_eq!(weak.escalation().bar, Bar::SingleApprover);
        let strong = s.open_or_coalesce_with_payload("kimi-code", "r", "Bash", HOOKS, Some(&act),
                                                     &v(&[TARGET]), None, None, None, T0 + 5, 3600)
            .unwrap();
        assert!(!strong.coalesced(), "a stronger ask is not folded into a weaker twin");
        assert_eq!(strong.escalation().bar, Bar::SovereignPlusPeer);
        let again = s.open_or_coalesce_with_payload("kimi-code", "r", "Bash", HOOKS, Some(&act),
                                                    &v(&[TARGET]), None, None, None, T0 + 9, 3600)
            .unwrap();
        assert!(again.coalesced());
        assert_eq!(again.escalation().id, strong.escalation().id);
        let old_hook = s.open_or_coalesce_with_payload("kimi-code", "r", "Bash", HOOKS, Some(&act),
                                                       &[], None, None, None, T0 + 12, 3600)
            .unwrap();
        assert!(old_hook.coalesced());
    }

    /// The glob row (kimi, #1231 review Q4; carried on #1239 2026-10-07): a glob prices by
    /// what it can EXPAND to, in the act text and in a resolved target alike — whichever form
    /// the producer sends (the glob text, as the closure resolves it today, or an expansion).
    #[test]
    fn a_glob_prices_by_what_it_can_expand_to() {
        let hooks_glob = "/w/hooks-gt/kimi/hooks/*.py";
        // Act text alone (no targets): `rm hooks-gt/kimi/hooks/*.py`.
        let e = open_t(HOOKS, "Bash: rm hooks-gt/kimi/hooks/*.py", &[]);
        assert_eq!(e.bar, Bar::SovereignPlusPeer, "act-text glob: {:?}", e.matched_markers);
        assert!(e.matched_markers.contains(&"pre_tool_use.py".to_string()));
        // A resolved target that IS the glob.
        let e = open_t(HOOKS, "Edit -> act", &[hooks_glob]);
        assert_eq!(e.bar, Bar::SovereignPlusPeer);
        // The expansion form, for a producer that expands: same price.
        assert_eq!(open_t(HOOKS, "Edit -> act", &["/w/hooks-gt/kimi/hooks/pre_tool_use.py"]).bar,
                   Bar::SovereignPlusPeer);
        // Narrower globs, both ways.
        for (pat, strong) in [("pre_*.py", true), ("*gate.py", true), ("p?e_tool_use.py", true),
                              ("[pq]re_tool_use.py", true), ("[!p]re_tool_use.py", false),
                              ("*.txt", false), ("law_*.py", false), ("*.md", false),
                              ("witness.p[a-z]", true), ("README*", false)] {
            let e = open_t(HOOKS, "Edit -> act", &[&format!("/w/plugins/kimi/hooks/{pat}")]);
            let want = if strong { Bar::SovereignPlusPeer } else { Bar::SingleApprover };
            assert_eq!(e.bar, want, "{pat}: {:?}", e.matched_markers);
        }
        // Free-text noise is not a pattern: the apply_patch envelope's `***` prices nothing,
        // while a pathlike glob in the act text still does.
        assert_eq!(open_t("plugins/_shared", "*** Begin Patch\n*** Update File: /w/x.txt", &[]).bar,
                   Bar::SingleApprover);
        assert_eq!(open_t("plugins/_shared", "Bash: rm /w/plugins/kimi/hooks/*", &[]).bar,
                   Bar::SovereignPlusPeer);
        // Codex notice 18784, P2: a bracket CLASS in the act text prices like the same pattern
        // as a resolved target; a bracketed literal still names its file; a class that cannot
        // reach a sovereign name adds nothing.
        assert_eq!(open_t("plugins/_shared", "Bash: rm /w/plugins/kimi/hooks/[pq]re_tool_use.py", &[]).bar,
                   Bar::SovereignPlusPeer);
        assert_eq!(open_t("plugins/_shared", "Edit -> act", &["/w/plugins/kimi/hooks/[pq]re_tool_use.py"]).bar,
                   Bar::SovereignPlusPeer);
        assert_eq!(open_t("plugins/_shared", "Bash: ls [/w/plugins/kimi/hooks/pre_tool_use.py]", &[]).bar,
                   Bar::SovereignPlusPeer);
        assert_eq!(open_t("plugins/_shared", "Bash: rm /w/plugins/kimi/hooks/[xy]re_tool_use.py", &[]).bar,
                   Bar::SingleApprover);
        // Brace expansion cannot be bounded on the name: unpriceable, the highest bar.
        let e = open_t(HOOKS, "Edit -> act", &["/w/plugins/kimi/hooks/{a,b}.py"]);
        assert_eq!(e.bar, Bar::SovereignPlusPeer);
        // A literal name with no metacharacter is unchanged by the rule.
        assert!(sovereign_expansions("notes.txt").is_empty());
        assert_eq!(open_t(HOOKS, "Edit -> act", &["/w/plugins/kimi/hooks/notes.txt"]).bar,
                   Bar::SingleApprover);
    }

    #[test]
    fn glob_match_is_the_shell_rule() {
        for (p, n, want) in [("*", "x", true), ("*", "", true), ("a*b", "ab", true),
                             ("a*b", "axxb", true), ("a*b", "axxc", false), ("?", "", false),
                             ("[abc]", "b", true), ("[a-c]x", "bx", true), ("[!a]", "a", false),
                             ("[^a]", "b", true), ("[", "[", true), ("*.py", "x.py", true),
                             ("*.py", "x.pyc", false), ("**y", "xy", true)] {
            assert_eq!(glob_match(p, n), want, "{p} vs {n}");
        }
    }
}
