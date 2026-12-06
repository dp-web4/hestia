//! Delegation management — vault-backed storage for DelegatedAuthority grants.
//!
//! Wraps web4-core's `DelegatedAuthority` with local persistence (JSON file
//! alongside the vault) and CLI surface for creating, listing, and revoking
//! delegations.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use web4_core::crypto::KeyPair;
use web4_core::delegation::{DelegatedAuthority, DelegationScope};
use web4_core::role::SocietyRole;

/// On-disk delegation store — a JSON array of DelegatedAuthority.
#[derive(Debug, Serialize, Deserialize, Default)]
pub struct DelegationStore {
    pub delegations: Vec<DelegatedAuthority>,
}

impl DelegationStore {
    /// Load delegations from the vault (migrating a legacy `delegations.json`).
    pub fn load(vault: &crate::vault::Vault) -> Result<Self> {
        crate::vault::load_doc(vault, "presence", "delegations", "delegations.json")
    }

    /// Persist delegations as an encrypted vault document.
    pub fn save(&self, vault: &mut crate::vault::Vault) -> Result<()> {
        crate::vault::save_doc(vault, "presence", "delegations", "delegations.json", self)
    }

    pub fn create_delegation(
        &mut self,
        delegator_lct_id: Uuid,
        agent_lct_id: Uuid,
        roles: Vec<SocietyRole>,
        actions: Vec<String>,
        expires_hours: Option<u64>,
        delegator_keypair: &KeyPair,
    ) -> &DelegatedAuthority {
        let scope = if roles.is_empty() && actions.is_empty() {
            DelegationScope::unrestricted()
        } else {
            DelegationScope {
                roles,
                actions,
                society_lct_id: None,
            }
        };

        let expires_at =
            expires_hours.map(|h| chrono::Utc::now() + chrono::Duration::hours(h as i64));

        let deleg = DelegatedAuthority::create(
            delegator_lct_id,
            agent_lct_id,
            scope,
            expires_at,
            delegator_keypair,
        );

        self.delegations.push(deleg);
        self.delegations.last().unwrap()
    }

    pub fn revoke(&mut self, delegation_id: Uuid) -> Result<()> {
        let deleg = self
            .delegations
            .iter_mut()
            .find(|d| d.id == delegation_id)
            .ok_or_else(|| anyhow::anyhow!("delegation {} not found", delegation_id))?;
        deleg.revoke();
        Ok(())
    }

    pub fn active(&self) -> Vec<&DelegatedAuthority> {
        self.delegations.iter().filter(|d| d.is_active()).collect()
    }

    pub fn for_agent(&self, agent_lct_id: Uuid) -> Vec<&DelegatedAuthority> {
        self.delegations
            .iter()
            .filter(|d| d.agent_lct_id == agent_lct_id && d.is_active())
            .collect()
    }

    /// THE FIRST ENFORCEMENT POINT THIS STORE HAS EVER HAD (#952).
    ///
    /// Until now `DelegationStore` was written by the CLI, listed by the CLI, and rendered by
    /// the dashboard, and **no surface consulted it before deciding anything**. `delegate grant`
    /// recorded an intention with no teeth. That is the honest starting state, and it is why
    /// this lookup is deliberately narrow rather than a general "may agent X do action Y":
    /// giving a dormant store its first authority is the moment to be conservative about what
    /// it can confer, not the moment to generalise.
    ///
    /// Answers exactly one question: may `agent_lct_id` rule a scope request for `path`?
    ///
    /// Matching, and why each clause is the way it is:
    ///
    /// * **`actions` must name it.** An UNRESTRICTED delegation (empty roles AND empty actions,
    ///   `DelegationScope::unrestricted`) does NOT confer this. Every delegation minted before
    ///   this commit is unrestricted or role-only, and none of their delegators could have meant
    ///   "and may also widen a member's filesystem reach" — the power did not exist to mean. A
    ///   dormant record must not gain authority by a later release; the operator re-grants
    ///   naming the action, which is one command and leaves a dated record of the intent.
    /// * **Roles confer nothing here.** Same reasoning: `--role administrator` was never a
    ///   statement about scope rulings.
    /// * **Bounded by path prefix, not by asker.** `scope.decide:<prefix>` lets an operator
    ///   delegate "rulings on that being's own home" without also delegating rulings on
    ///   shared-context, a repo, or `/`. Bounding by asker instead would let one seat grant its
    ///   own being anything that being thought to ask for.
    /// * **Containment is `_within_path_grant`'s rule**, separator-anchored, so a delegation on
    ///   `/a/b` never covers `/a/bc`. Bare `scope.decide` is unbounded and covers any path — an
    ///   operator can still say that, deliberately, and the record shows it.
    ///
    /// Returns the delegation that authorises the ruling, so the caller can name its id in the
    /// witnessed record. A ruling whose authority is not attributable is not auditable.
    pub fn scope_decide_authority_for(
        &self,
        agent_lct_id: Uuid,
        path: &str,
        member: &str,
    ) -> Option<&DelegatedAuthority> {
        self.delegations.iter().find(|d| {
            d.agent_lct_id == agent_lct_id
                && d.is_active()
                && d.scope
                    .actions
                    .iter()
                    .any(|a| action_covers(a, path, member))
        })
    }
}

/// The delegation-store key for a seat, derived from its **registry LCT** — the id that comes
/// from its public key — and not from its plugin name, its UID, or its machine (sprout-claude
/// on #952: "keyed to the seat's LCT rather than a UID or machine name"; hestia #954 is about
/// to make UID identity meaningful and this must not acquire a dependency on it).
///
/// `DelegatedAuthority.agent_lct_id` is a `Uuid` in web4-core while member LCTs are mb32
/// strings, so this is a deterministic UUIDv5 over the LCT string under a fixed hestia
/// namespace: same seat, same key, on any machine, with no schema change and no allocator.
/// `hestia delegate agent-id <plugin_id>` prints it so an operator can grant against it.
pub fn agent_key_for_lct(lct_id: &str) -> Uuid {
    // A fixed, arbitrary namespace constant: it only has to be stable, and it is.
    const NS: Uuid = Uuid::from_bytes([
        0x68, 0x65, 0x73, 0x74, 0x69, 0x61, 0x2d, 0x64, 0x65, 0x6c, 0x65, 0x67, 0x61, 0x74, 0x65,
        0x00,
    ]);
    Uuid::new_v5(&NS, lct_id.trim().as_bytes())
}

/// The exact bytes a delegate signs to rule a scope request (#952).
///
/// WHY A SIGNATURE AT ALL. `hestia_connect` authenticates nobody (#63/#128): a session's
/// `plugin_id` is asserted by the caller. That is tolerable for the escalation arbiter, which
/// records a second-party review; it is NOT tolerable for the one MCP path that mints a
/// STANDING grant, because durable loosening is the thing the operator wall exists to keep
/// attributable. So the ruling carries a signature by the delegate's own registry key, and the
/// daemon verifies it against the public key the member registry already holds.
///
/// This does not create a new preventive boundary at assurance A1 — anyone who can open the
/// vault to sign could also mint a delegation or write a standing grant directly. What it
/// creates is EVIDENCE: the chain records a ruling attributable to a key, not to a name a
/// caller typed. Domain-separated and versioned so it can never be confused with another
/// signature this fleet produces.
///
/// WHAT THE BYTES SAY (v2, HUB review of #962). v1 signed `request_id \n verdict \n reason`,
/// and the mapping from a request id to a member and a path lived only in daemon memory
/// (#908). After a restart the signature's referent survived only through the daemon's own
/// `scope_grant_intent` row — the daemon's assertion, not the signer's — so what was
/// attributable was "the seat said yes to an id", not "the seat said yes to THIS member
/// reaching THIS path". v2 puts the member and the path inside the signed bytes. The daemon
/// fills them from the pending request, so a signature made for one path cannot be verified
/// against a request for another, and a client that honours the `signs` hint from the
/// unsigned envelope sees, in the bytes it signs, exactly what it is endorsing.
///
/// Lines, in order: header, request id, member, path, verdict, reason. The reason is last
/// because it is the only field that may itself contain a newline.
pub fn arbitration_message(
    request_id: &str,
    member: &str,
    path: &str,
    granted: bool,
    reason: &str,
) -> String {
    format!(
        "{ARBITRATION_HEADER}\n{request_id}\n{member}\n{path}\n{}\n{reason}",
        if granted { "granted" } else { "refused" }
    )
}

/// The domain-separation line of [`arbitration_message`]. Bumped with the layout.
pub const ARBITRATION_HEADER: &str = "hestia:scope-arbitrate:v2";

/// Read the member and path back out of a canonical v2 arbitration message — what a signer
/// uses to learn, from the daemon's `signs` hint, WHO it is about to let reach WHAT, before
/// rebuilding the message itself and signing bytes it constructed. Returns `None` for
/// anything that is not a v2 message; a signer must never sign a hint it cannot parse.
pub fn arbitration_subject(message: &str) -> Option<(String, String)> {
    let mut lines = message.split('\n');
    if lines.next()? != ARBITRATION_HEADER {
        return None;
    }
    let _request_id = lines.next()?;
    let member = lines.next()?;
    let path = lines.next()?;
    let verdict = lines.next()?;
    if !matches!(verdict, "granted" | "refused") || member.is_empty() || !path.starts_with('/') {
        return None;
    }
    Some((member.to_string(), path.to_string()))
}

/// The delegable action name for scope rulings.
///
/// Forms, narrowest last:
/// * `scope.decide` — every path, every member. An operator can still say this deliberately.
/// * `scope.decide:/abs/prefix` — that subtree, any member.
/// * `scope.decide:<member>:/abs/prefix` — that subtree AND only that member's requests.
///
/// The member comes BEFORE the path, and the path is always absolute. That ordering is what
/// makes the grammar unambiguous: an earlier draft put the member after the path as
/// `…:/abs/prefix@member`, and `@` is legal in a path (`/home/dp/mail@archive` parsed as
/// prefix `/home/dp/mail`, member `archive`). Caught by the mesh session on #952 before any
/// such delegation existed. With the member first, the first `:` after the action name
/// starts either a member (no leading `/`) or a path (leading `/`), and nothing else can.
///
/// The member form exists because a prefix alone is sufficient for a being's own home but
/// NOT for a shared path (sprout-claude, #952): delegating `scope.decide:/…/shared-context`
/// without it would let the holder rule that path for any member that asks.
pub const ACTION_SCOPE_DECIDE: &str = "scope.decide";

/// Does the delegated action string authorise a scope ruling on `path` for `member`?
///
/// Containment is separator-anchored, matching the gate's `_within_path_grant`: a prefix
/// covers itself and its descendants and nothing else, so a delegation on `/x/b` never covers
/// `/x/bb` — which on this fleet is a DIFFERENT being's home, one directory over. Purely
/// lexical on already-normalised absolute paths: the daemon records and the gate enforces, and
/// the two do not necessarily share a mount, so this must not resolve symlinks it cannot see.
pub fn action_covers(action: &str, path: &str, member: &str) -> bool {
    let path = path.trim_end_matches('/');
    let Some((name, rest)) = action.split_once(':') else {
        return action == ACTION_SCOPE_DECIDE;
    };
    if name != ACTION_SCOPE_DECIDE {
        return false;
    }
    // `rest` is either `/abs/prefix` or `<member>:/abs/prefix`. A member never starts with
    // `/` and never contains `:` (it is a plugin id), so the split is exact.
    let (bound_member, prefix) = if rest.starts_with('/') {
        (None, rest)
    } else {
        match rest.split_once(':') {
            Some((m, p)) => (Some(m.trim()), p),
            None => return false, // `scope.decide:legion-being` with no path binds nothing
        }
    };
    if let Some(m) = bound_member {
        if m.is_empty() || m != member {
            return false;
        }
    }
    let prefix = prefix.trim().trim_end_matches('/');
    // An empty or relative prefix authorises nothing: `scope.decide:` would otherwise read
    // as unbounded, which is the opposite of what typing a bound means.
    if prefix.is_empty() || !prefix.starts_with('/') {
        return false;
    }
    path == prefix || path.starts_with(&format!("{prefix}/"))
}

/// What a delegated action string DOES, read exactly the way [`action_covers`] reads it.
///
/// WHY THIS EXISTS (#1110, cbp's finding 4 on #1106). The delegation routes refuse a typed
/// agent id in any body FIELD, but `actions` is free text, and `scope.decide:<member>:/prefix`
/// carries a member id inside it. A typo there (`scope.decide:codx:/w`) produced a delegation
/// that was well-formed, signed, witnessed -- and enforced against nothing, because
/// `action_covers` compares the member segment to the asker by string equality and no asker is
/// named `codx`. That is #1067's silent inertness one layer in.
///
/// The same is true of the malformed `scope.decide` shapes: `action_covers` returns `false` for
/// every path and every member, so a delegation carrying one binds NOTHING while reading, to
/// whoever granted it, as a bounded grant. Those are [`ActionShape::Inert`], and the grant doors
/// refuse them with the reason rather than store an act that does nothing.
///
/// Verbs this daemon does not interpret are [`ActionShape::Uninterpreted`]: the vocabulary is
/// open by design (it is the extension point), so they are ACCEPTED -- and the grant doors say
/// so in their answer, rather than letting "accepted" read as "checked".
///
/// Kept beside `action_covers` and pinned against it (`action_shape_agrees_with_action_covers`):
/// two readings of one grammar that drift apart would make this a validator of a language the
/// enforcer does not speak.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionShape {
    /// `scope.decide` or `scope.decide:/abs/prefix` -- binds no member.
    ScopeDecide,
    /// `scope.decide:<member>:/abs/prefix` -- binds that member's requests only. The member
    /// must be one this seat has recorded, or the delegation enforces against no one.
    ScopeDecideFor(String),
    /// A `scope.decide` form that authorises nothing at all. The string says why.
    Inert(String),
    /// Not a verb this daemon interprets. Stored as given; not validated.
    Uninterpreted,
}

pub fn action_shape(action: &str) -> ActionShape {
    let Some((name, rest)) = action.split_once(':') else {
        return if action == ACTION_SCOPE_DECIDE { ActionShape::ScopeDecide } else { ActionShape::Uninterpreted };
    };
    if name != ACTION_SCOPE_DECIDE {
        return ActionShape::Uninterpreted;
    }
    let (member, prefix) = if rest.starts_with('/') {
        (None, rest)
    } else {
        match rest.split_once(':') {
            Some((m, p)) => (Some(m.trim()), p),
            None if rest.trim().is_empty() => return ActionShape::Inert(
                "`scope.decide:` with nothing after the colon binds nothing. For every path, \
                 write `scope.decide`; for a subtree, `scope.decide:/abs/prefix`".into()),
            None => return ActionShape::Inert(format!(
                "`{action}` names a member but no path, so it binds nothing. Write \
                 `scope.decide:{}:/abs/prefix`", rest.trim())),
        }
    };
    if member == Some("") {
        return ActionShape::Inert(format!(
            "`{action}` has an empty member segment, so it binds nothing. Name the member, or \
             drop the segment for any member: `scope.decide:{}`", prefix.trim()));
    }
    let p = prefix.trim().trim_end_matches('/');
    if p.is_empty() {
        return ActionShape::Inert(format!(
            "`{action}` has an empty path prefix, which binds nothing (it is not read as \
             'everything' -- for every path, write `scope.decide`)"));
    }
    if !p.starts_with('/') {
        return ActionShape::Inert(format!(
            "`{action}` has a relative path prefix `{}`, which binds nothing; the prefix must be \
             absolute", prefix.trim()));
    }
    match member {
        Some(m) => ActionShape::ScopeDecideFor(m.to_string()),
        None => ActionShape::ScopeDecide,
    }
}

/// Read every action the way the enforcer will, BEFORE anything is signed (#1110).
///
/// `Err` is the refusal, worded for the operator: an Inert shape (it would bind nothing), or a
/// member segment naming no member this seat has recorded (it would enforce against no one),
/// with the nearest recorded ids named -- #1078's shape, one layer in. `Ok` carries the actions
/// this daemon does not interpret, so the door can SAY they went unvalidated rather than let
/// "accepted" read as "checked".
///
/// `is_member` answers for the whole registry; `suggest_from` is what may be suggested (the
/// HTTP door leaves custodial fillers out of suggestions, as #1078 does). One function for both
/// doors, because the CLI door is where #1106's retirement check was missing the first time.
pub fn check_actions(
    actions: &[String],
    is_member: &dyn Fn(&str) -> bool,
    suggest_from: &[String],
) -> std::result::Result<Vec<String>, String> {
    let mut unvalidated = Vec::new();
    for a in actions {
        match action_shape(a) {
            ActionShape::ScopeDecide => {}
            ActionShape::ScopeDecideFor(m) if is_member(&m) => {}
            ActionShape::ScopeDecideFor(m) => {
                let nearest = crate::member_registry::nearest_member_ids(&m, suggest_from);
                let hint = match nearest.as_slice() {
                    [] => "No recorded member resembles it.".to_string(),
                    [one] => format!("Did you mean '{one}'?"),
                    many => format!("Closest recorded members: {}.", many.join(", ")),
                };
                return Err(format!(
                    "nothing was delegated: `{a}` binds the requests of '{m}', and no member \
                     '{m}' is recorded on this seat, so the delegation would enforce against no \
                     one. {hint}"));
            }
            ActionShape::Inert(why) => return Err(format!("nothing was delegated: {why}")),
            ActionShape::Uninterpreted => unvalidated.push(a.clone()),
        }
    }
    Ok(unvalidated)
}

/// Parse a standard role name without minting a custom role for an unknown spelling.
pub fn parse_role(s: &str) -> Result<SocietyRole> {
    match s.to_lowercase().as_str() {
        "sovereign" => Ok(SocietyRole::Sovereign),
        "laworacle" | "law_oracle" | "law-oracle" => Ok(SocietyRole::LawOracle),
        "policyentity" | "policy_entity" | "policy-entity" => Ok(SocietyRole::PolicyEntity),
        "treasurer" => Ok(SocietyRole::Treasurer),
        "administrator" | "admin" => Ok(SocietyRole::Administrator),
        "archivist" => Ok(SocietyRole::Archivist),
        "citizen" => Ok(SocietyRole::Citizen),
        "witness" => Ok(SocietyRole::Witness),
        "auditor" => Ok(SocietyRole::Auditor),
        _ => anyhow::bail!(
            "unknown role '{s}'; use custom_role() to create a custom role explicitly"
        ),
    }
}

/// Construct a custom role explicitly, preserving the identity's case.
pub fn custom_role(name: &str) -> Result<SocietyRole> {
    let name = name.trim();
    if name.is_empty() {
        anyhow::bail!("custom role name cannot be empty");
    }
    Ok(SocietyRole::Custom(name.to_string()))
}

/// The delegator every delegation on this box is signed by: THE OPERATOR'S OWN KEY.
///
/// Preferred source is `<home>/operator.key` — the Ed25519 key the dashboard sign-in and the
/// challenge-signed HTTP wall already treat as the operator (`state.rs` writes it 0600 at
/// init). That is the identity an "operator delegation" is a delegation FROM, so it is the
/// key that should sign one. Fallback is the vault's `ai_identity_secret` for a box that has
/// an identity key but no operator key. Before #952 `delegate grant` signed with
/// `KeyPair::generate()` and named a random UUID, so every record claimed a provenance it
/// did not have. The delegator id is the UUIDv5 of the signing key's derived LCT id, so a
/// reader can recompute who signed from the key alone.
pub fn operator_delegator(vault: &crate::vault::Vault, home: &std::path::Path) -> Result<(Uuid, KeyPair)> {
    let secret_hex: String = match std::fs::read_to_string(home.join("operator.key")) {
        Ok(text) => {
            let v: serde_json::Value = serde_json::from_str(&text).context("operator.key is not JSON")?;
            v.get("secret_key_hex")
                .and_then(|x| x.as_str())
                .map(str::to_string)
                .ok_or_else(|| anyhow::anyhow!("operator.key has no secret_key_hex"))?
        }
        Err(_) => vault
            .get("ai_identity_secret")
            .map(|e| e.secret.clone())
            .ok_or_else(|| anyhow::anyhow!(
                "no operator key on this box (neither <home>/operator.key nor the vault's \
                 ai_identity_secret) — a delegation must be signed by the operator's own key, \
                 not a throwaway"
            ))?,
    };
    let bytes = hex::decode(secret_hex.trim()).context("operator key is not hex")?;
    let arr: [u8; 32] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| anyhow::anyhow!("operator key is not 32 bytes"))?;
    let kp = KeyPair::from_secret_bytes(&arr);
    let lct_id = web4_core::derive_lct_id(&kp.verifying_key());
    Ok((agent_key_for_lct(&lct_id), kp))
}

/// One key a delegation may be verified against, bound to the delegator id it speaks for.
///
/// `id` is `agent_key_for_lct(derive_lct_id(key))`, the id `operator_delegator` stamps into
/// `delegator_lct_id` when it signs, so it is recomputed from the key, never taken from a
/// label. A delegation is checked ONLY against the key whose id equals the delegator it
/// claims (`verify_against`): a signature by operator A over a record naming B as delegator
/// is invalid, even though A is an authorized operator (#1813 review, cbp P2).
#[derive(Debug, Clone, PartialEq)]
pub struct VerifyingKey {
    pub id: Uuid,
    pub key: web4_core::crypto::PublicKey,
}

impl VerifyingKey {
    pub fn new(key: web4_core::crypto::PublicKey) -> Self {
        let id = agent_key_for_lct(&web4_core::derive_lct_id(&key));
        Self { id, key }
    }
}

/// The verifying keys, plus any source that was present but unusable. `notes` is non-empty
/// when a key that EXISTS could not be read (a law entry that does not decode, a corrupt
/// `operator.key`): that is surfaced even when other keys load, so a broken seed stays visible.
#[derive(Debug, Clone, Default)]
pub struct VerifyingKeys {
    pub keys: Vec<VerifyingKey>,
    pub notes: Vec<String>,
}

/// Whether `d` is signed by the key of the delegator it names. A lookup by
/// `delegator_lct_id`, then one signature check; a record whose claimed delegator has no key
/// here is unverified.
pub fn verify_against(keys: &[VerifyingKey], d: &DelegatedAuthority) -> bool {
    keys.iter()
        .find(|k| k.id == d.delegator_lct_id)
        .map(|k| d.verify(&k.key).is_ok())
        .unwrap_or(false)
}

/// The keys a delegation may be VERIFIED against: the operator's public keys, never a secret.
///
/// hestia #1763 slice 4 (the daemon holds the operator's public key only). Verifying a
/// delegation needs only a public key, and the law already carries one for every operator it
/// authorizes (`operator_access[].public_key_hex`, the same set the dashboard sign-in checks).
/// So those come first, read from the law alone. A daemon whose state holds no `operator.key`
/// still verifies every delegation an authorized operator signed.
///
/// The key `operator_delegator` signs with is ADDED when it can be read, so no box verifies
/// less than it did before. TWO SOURCES feed that key, and removing one file does not remove
/// both: `<home>/operator.key`, and when that file is absent, the vault's
/// `ai_identity_secret` (the daemon's own identity key). On a vault initialised with an AI
/// identity, deleting `operator.key` therefore still leaves the daemon a signing secret: it
/// keeps verifying AND signing with its identity key. Slice 4b moves signing to the
/// operator's side; until then "the daemon holds the operator's public key only" is true only
/// on a vault with neither `operator.key` nor `ai_identity_secret` (#1813 review, mcnugget P2).
///
/// Keeping an UNLISTED on-disk key is a transition, not revocation: an operator removed from
/// the law still verifies on a box whose `operator.key` is theirs. When 4b lands, verification
/// should become law-only, so removing an operator from the law is the whole revocation.
///
/// Verification widens in one way: a delegation signed by ANY operator the law lists now
/// verifies, not only the one whose seed sits in the daemon's home, but only as the delegator
/// that key derives to (`verify_against`).
///
/// Errors only when there is no key at all, with every reason, so a refusal can name them.
pub fn operator_verifying_keys(
    vault: &crate::vault::Vault,
    home: &std::path::Path,
) -> Result<VerifyingKeys> {
    let mut out = VerifyingKeys::default();
    let push = |out: &mut VerifyingKeys, pk: web4_core::crypto::PublicKey| {
        let vk = VerifyingKey::new(pk);
        if !out.keys.contains(&vk) {
            out.keys.push(vk);
        }
    };
    let mut unusable: Vec<String> = Vec::new();
    for op in &vault.policy().operator_access {
        match op.public_key() {
            Some(pk) => push(&mut out, pk),
            None => unusable.push(op.lct_id.clone()),
        }
    }
    if !unusable.is_empty() {
        out.notes.push(format!("the law's operator keys do not decode ({})", unusable.join(", ")));
    }
    // A signing source that EXISTS but does not load is a corrupt seed, not an absent one:
    // name it even when the law supplies keys (#1813 review, cbp nit).
    let present = home.join("operator.key").exists() || vault.get("ai_identity_secret").is_some();
    match operator_delegator(vault, home) {
        Ok((_, kp)) => push(&mut out, kp.verifying_key()),
        Err(e) if present => out.notes.push(format!("{e:#}")),
        Err(e) if out.keys.is_empty() => {
            let law = if unusable.is_empty() {
                "the law lists no operator".to_string()
            } else {
                format!("the law's operator keys do not decode ({})", unusable.join(", "))
            };
            anyhow::bail!("{law}, and {e:#}");
        }
        Err(_) => {}
    }
    if out.keys.is_empty() {
        anyhow::bail!("{}", out.notes.join("; "));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- #1763 slice 4: verification needs the operator's PUBLIC key only ----

    fn law_vault(dir: &std::path::Path, operators: &[&KeyPair]) -> crate::vault::Vault {
        let mut v = crate::vault::Vault::init(dir.join("vault.enc"), "p".into()).unwrap();
        let mut policy = v.policy().clone();
        for (i, kp) in operators.iter().enumerate() {
            policy.operator_access.push(crate::vault::OperatorIdentity {
                lct_id: format!("lct:test:op{i}"),
                public_key_hex: hex::encode(kp.public_key_bytes()),
                label: String::new(),
            });
        }
        v.set_policy(policy).unwrap();
        v
    }

    #[test]
    fn a_daemon_with_no_operator_key_on_disk_verifies_against_the_law() {
        let dir = tempfile::tempdir().unwrap();
        let op = KeyPair::generate();
        let vault = law_vault(dir.path(), &[&op]);
        assert!(!dir.path().join("operator.key").exists());
        let vk = operator_verifying_keys(&vault, dir.path()).unwrap();
        assert_eq!(vk.keys, vec![VerifyingKey::new(op.verifying_key())]);
        assert!(vk.notes.is_empty());
        // and signing still refuses: the daemon cannot sign as an operator whose seed it lacks
        assert!(operator_delegator(&vault, dir.path()).is_err());
    }

    #[test]
    fn the_on_disk_signing_key_still_verifies_when_the_law_does_not_list_it() {
        let dir = tempfile::tempdir().unwrap();
        let listed = KeyPair::generate();
        let unlisted = KeyPair::generate();
        let vault = law_vault(dir.path(), &[&listed]);
        std::fs::write(
            dir.path().join("operator.key"),
            serde_json::json!({ "secret_key_hex": hex::encode(unlisted.secret_key_bytes()) }).to_string(),
        )
        .unwrap();
        let vk = operator_verifying_keys(&vault, dir.path()).unwrap();
        assert_eq!(
            vk.keys,
            vec![VerifyingKey::new(listed.verifying_key()), VerifyingKey::new(unlisted.verifying_key())]
        );
    }

    #[test]
    fn the_same_key_in_the_law_and_on_disk_is_listed_once() {
        let dir = tempfile::tempdir().unwrap();
        let op = KeyPair::generate();
        let vault = law_vault(dir.path(), &[&op, &op]);
        std::fs::write(
            dir.path().join("operator.key"),
            serde_json::json!({ "secret_key_hex": hex::encode(op.secret_key_bytes()) }).to_string(),
        )
        .unwrap();
        assert_eq!(
            operator_verifying_keys(&vault, dir.path()).unwrap().keys,
            vec![VerifyingKey::new(op.verifying_key())]
        );
    }

    #[test]
    fn no_key_anywhere_is_an_error_naming_both_sources() {
        let dir = tempfile::tempdir().unwrap();
        let vault = law_vault(dir.path(), &[]);
        let e = format!("{:#}", operator_verifying_keys(&vault, dir.path()).unwrap_err());
        assert!(e.contains("the law lists no operator") && e.contains("no operator key on this box"), "{e}");
    }

    #[test]
    fn a_law_key_that_does_not_decode_is_named_not_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let mut vault = law_vault(dir.path(), &[]);
        let mut policy = vault.policy().clone();
        policy.operator_access.push(crate::vault::OperatorIdentity {
            lct_id: "lct:test:broken".into(),
            public_key_hex: "zz".into(),
            label: String::new(),
        });
        vault.set_policy(policy).unwrap();
        let e = format!("{:#}", operator_verifying_keys(&vault, dir.path()).unwrap_err());
        assert!(e.contains("lct:test:broken"), "{e}");
    }

    #[test]
    fn each_key_is_bound_to_the_delegator_id_the_signer_stamps() {
        // #1813 review (cbp P2): the id a key verifies as is the one `operator_delegator`
        // stamps, and a record claiming another operator's id does not verify against it.
        let dir = tempfile::tempdir().unwrap();
        let a = KeyPair::generate();
        let b = KeyPair::generate();
        let vault = law_vault(dir.path(), &[&a, &b]);
        std::fs::write(
            dir.path().join("operator.key"),
            serde_json::json!({ "secret_key_hex": hex::encode(a.secret_key_bytes()) }).to_string(),
        )
        .unwrap();
        let (a_id, a_kp) = operator_delegator(&vault, dir.path()).unwrap();
        let keys = operator_verifying_keys(&vault, dir.path()).unwrap().keys;
        assert_eq!(keys.iter().find(|k| k.key == a.verifying_key()).unwrap().id, a_id);
        let b_id = VerifyingKey::new(b.verifying_key()).id;
        let mut st = DelegationStore::default();
        let own = st.create_delegation(a_id, Uuid::new_v4(), vec![], vec![], None, &a_kp).clone();
        let forged = st.create_delegation(b_id, Uuid::new_v4(), vec![], vec![], None, &a_kp).clone();
        assert!(verify_against(&keys, &own));
        assert!(!verify_against(&keys, &forged), "A's signature claiming B must not verify");
        let by_b = st.create_delegation(b_id, Uuid::new_v4(), vec![], vec![], None, &b).clone();
        assert!(verify_against(&keys, &by_b));
    }

    #[test]
    fn an_ai_identity_secret_still_signs_and_verifies_with_no_operator_key() {
        // #1813 review (mcnugget P2): removing `operator.key` does NOT leave the daemon
        // secret-free on a vault holding `ai_identity_secret`. Pinned so the docs cannot
        // claim otherwise; slice 4b changes it.
        let dir = tempfile::tempdir().unwrap();
        let listed = KeyPair::generate();
        let ident = KeyPair::generate();
        let mut vault = law_vault(dir.path(), &[&listed]);
        vault
            .add(crate::vault::VaultEntry::new("ai_identity_secret", hex::encode(ident.secret_key_bytes())))
            .unwrap();
        assert!(!dir.path().join("operator.key").exists());
        let vk = operator_verifying_keys(&vault, dir.path()).unwrap();
        assert_eq!(
            vk.keys,
            vec![VerifyingKey::new(listed.verifying_key()), VerifyingKey::new(ident.verifying_key())]
        );
        let (_, kp) = operator_delegator(&vault, dir.path()).expect("the grant paths still sign");
        assert_eq!(kp.verifying_key(), ident.verifying_key());
    }

    #[test]
    fn a_corrupt_operator_key_is_noted_even_when_the_law_supplies_keys() {
        // #1813 review (cbp nit): before 4a a bad seed surfaced as the error; it must not go
        // silent just because the law now supplies a key.
        let dir = tempfile::tempdir().unwrap();
        let op = KeyPair::generate();
        let vault = law_vault(dir.path(), &[&op]);
        std::fs::write(dir.path().join("operator.key"), "not json").unwrap();
        let vk = operator_verifying_keys(&vault, dir.path()).unwrap();
        assert_eq!(vk.keys, vec![VerifyingKey::new(op.verifying_key())]);
        assert!(vk.notes.iter().any(|n| n.contains("operator.key is not JSON")), "{:?}", vk.notes);
    }

    // ---- #952: the first enforcement point, and the cases that would bite ----

    #[test]
    fn parse_role_rejects_a_typo_instead_of_minting_a_custom_role() {
        assert!(parse_role("sovereignn").is_err());
    }

    #[test]
    fn documented_standard_roles_and_aliases_parse_but_other_names_fail_closed() {
        for name in [
            "sovereign", "law_oracle", "policy_entity", "treasurer", "administrator",
            "archivist", "citizen", "witness", "auditor",
        ] {
            assert!(parse_role(name).is_ok(), "documented standard role rejected: {name}");
        }
        for alias in ["laworacle", "law-oracle", "policyentity", "policy-entity", "admin"] {
            assert!(parse_role(alias).is_ok(), "existing alias rejected: {alias}");
        }
        assert!(parse_role("SoVeReIgN").is_ok(), "standard-role case normalization regressed");
        assert!(parse_role("git-manager").is_err(), "custom names must be explicit");
        assert_eq!(custom_role("git-manager").unwrap(), SocietyRole::Custom("git-manager".into()));
    }

    #[test]
    fn custom_role_preserves_case() {
        assert_eq!(
            custom_role(" Git-Manager ").unwrap(),
            SocietyRole::Custom("Git-Manager".to_string())
        );
    }

    #[test]
    fn custom_role_rejects_an_empty_name() {
        assert!(custom_role(" \t").is_err());
    }

    fn store_with(actions: Vec<&str>) -> (DelegationStore, Uuid) {
        let kp = KeyPair::generate();
        let agent = Uuid::new_v4();
        let mut st = DelegationStore::default();
        st.create_delegation(
            Uuid::new_v4(),
            agent,
            vec![],
            actions.into_iter().map(String::from).collect(),
            None,
            &kp,
        );
        (st, agent)
    }

    /// The one sprout-claude flagged: a bare string prefix would also match the being next
    /// door. `/…/instances/b` must never cover `/…/instances/bb`.

    /// THE PIN THAT KEEPS THE VALIDATOR HONEST. Every shape `action_shape` calls Inert must be
    /// one `action_covers` refuses for every path and member; every ScopeDecideFor(m) must
    /// cover m on its own prefix and NOT cover anyone else. If the enforcer's grammar changes
    /// and this one does not, this fails before a delegation is refused -- or accepted -- on a
    /// reading the enforcer does not share.
    #[test]
    fn check_actions_refuses_what_would_enforce_against_no_one() {
        let known: Vec<String> = ["codex", "claude-code", "legion-being"].iter().map(|s| s.to_string()).collect();
        let is_member = |m: &str| known.iter().any(|k| k == m);
        let v = |a: &[&str]| check_actions(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>(), &is_member, &known);
        // cbp's exact case: a one-letter typo in the member segment.
        let e = v(&["scope.decide:codx:/w"]).unwrap_err();
        assert!(e.contains("no member 'codx'") && e.contains("Did you mean 'codex'?"), "{e}");
        // A real member is fine, and so are the member-free forms.
        assert_eq!(v(&["scope.decide:codex:/w", "scope.decide:/w", "scope.decide"]).unwrap(), Vec::<String>::new());
        // Inert shapes are refused with the reason, not stored as a grant that binds nothing.
        assert!(v(&["scope.decide:legion-being"]).unwrap_err().contains("no path"));
        assert!(v(&["scope.decide:/"]).unwrap_err().contains("empty path prefix"));
        // Open vocabulary: accepted, and handed back so the door can SAY it was not checked.
        assert_eq!(v(&["ledger.read", "scope.decide:/w"]).unwrap(), vec!["ledger.read".to_string()]);
        // One bad action refuses the whole grant: a delegation is signed as a unit.
        assert!(v(&["scope.decide:/w", "scope.decide:codx:/w"]).is_err());
        // Nothing resembles it: say so rather than invent a suggestion.
        assert!(v(&["scope.decide:zzzzzzzz:/w"]).unwrap_err().contains("No recorded member resembles it."));
    }

    #[test]
    fn action_shape_agrees_with_action_covers() {
        let probes_paths = ["/", "/a", "/a/b", "/home/dp/ws/x", "/w", "/w/sub"];
        let probes_members = ["m", "codex", "codx", "legion-being", ""];
        let inert = [
            "scope.decide:", "scope.decide:legion-being", "scope.decide::/a",
            "scope.decide:relative/path", "scope.decide:m:relative", "scope.decide:/",
            "scope.decide:m:/", "scope.decide:m:",
        ];
        for a in inert {
            assert!(matches!(action_shape(a), ActionShape::Inert(_)), "{a} should be Inert");
            for p in probes_paths { for m in probes_members {
                assert!(!action_covers(a, p, m), "{a} is called Inert but covers ({p}, {m})");
            }}
        }
        assert_eq!(action_shape("scope.decide"), ActionShape::ScopeDecide);
        assert_eq!(action_shape("scope.decide:/w"), ActionShape::ScopeDecide);
        assert_eq!(action_shape("scope.decide:codex:/w"), ActionShape::ScopeDecideFor("codex".into()));
        // ...and ScopeDecideFor means exactly what the enforcer means by it.
        assert!(action_covers("scope.decide:codex:/w", "/w/sub", "codex"));
        assert!(!action_covers("scope.decide:codex:/w", "/w/sub", "codx"));
        // `@` is legal in a path and must not be read as a member (the #952 grammar lesson).
        assert_eq!(action_shape("scope.decide:/home/dp/mail@archive"), ActionShape::ScopeDecide);
        // Open vocabulary: anything else is stored and named as unvalidated, never refused here.
        assert_eq!(action_shape("ledger.read"), ActionShape::Uninterpreted);
        assert_eq!(action_shape("scope.decidex:/w"), ActionShape::Uninterpreted);
        // Every well-formed shape the enforcer can satisfy is classified as such.
        for (a, p, m) in [("scope.decide", "/x", "m"), ("scope.decide:/w", "/w", "m"),
                          ("scope.decide:m:/w", "/w/sub", "m")] {
            assert!(action_covers(a, p, m));
            assert!(!matches!(action_shape(a), ActionShape::Inert(_) | ActionShape::Uninterpreted));
        }
    }

    #[test]
    fn prefix_is_separator_anchored_not_a_string_prefix() {
        let a = "scope.decide:/home/dp/ws/instances/b";
        assert!(action_covers(a, "/home/dp/ws/instances/b", "m"));
        assert!(action_covers(a, "/home/dp/ws/instances/b/journal.md", "m"));
        assert!(!action_covers(a, "/home/dp/ws/instances/bb", "m"));
        assert!(!action_covers(a, "/home/dp/ws/instances/bb/journal.md", "m"));
        assert!(!action_covers(a, "/home/dp/ws/instances", "m"));
    }

    /// A prefix alone is enough for a being's own home but not for a shared path, so the
    /// `@member` form ANDs the two.
    #[test]
    fn member_bound_action_only_covers_that_member() {
        let a = "scope.decide:legion-being:/home/dp/ws/shared-context";
        assert!(action_covers(a, "/home/dp/ws/shared-context/forum", "legion-being"));
        assert!(!action_covers(a, "/home/dp/ws/shared-context/forum", "sprout-being"));
        assert!(!action_covers(a, "/home/dp/ws/other", "legion-being"));
    }

    #[test]
    fn bare_action_is_unbounded_and_relative_or_empty_prefix_authorises_nothing() {
        assert!(action_covers("scope.decide", "/anything/at/all", "m"));
        assert!(!action_covers("scope.decide:", "/anything", "m"));
        assert!(!action_covers("scope.decide:relative/path", "/relative/path", "m"));
        assert!(!action_covers("scope.decide:legion-being", "/a", "m")); // member, no path
        assert!(!action_covers("scope.decide::/a", "/a", "m"));          // empty member
        // `@` is legal in a path and must never be read as a member separator
        assert!(action_covers("scope.decide:/home/dp/mail@archive", "/home/dp/mail@archive/x", "m"));
        assert!(!action_covers("scope.decide:/home/dp/mail@archive", "/home/dp/mail", "m"));
        assert!(!action_covers("witness.attest:/a", "/a", "m"));
    }

    /// A delegation minted before this action existed must not silently gain the power to
    /// widen a member's filesystem reach.
    #[test]
    fn unrestricted_and_role_only_delegations_confer_nothing() {
        let kp = KeyPair::generate();
        let agent = Uuid::new_v4();
        let mut st = DelegationStore::default();
        st.create_delegation(Uuid::new_v4(), agent, vec![], vec![], None, &kp); // unrestricted
        st.create_delegation(
            Uuid::new_v4(),
            agent,
            vec![SocietyRole::Administrator],
            vec![],
            None,
            &kp,
        );
        assert!(st.scope_decide_authority_for(agent, "/home/dp/ws", "m").is_none());
    }

    #[test]
    fn authority_requires_the_same_agent_and_survives_only_while_active() {
        let (mut st, agent) = store_with(vec!["scope.decide:/home/dp/ws/x"]);
        assert!(st
            .scope_decide_authority_for(agent, "/home/dp/ws/x/journal.md", "m")
            .is_some());
        assert!(st
            .scope_decide_authority_for(Uuid::new_v4(), "/home/dp/ws/x/journal.md", "m")
            .is_none());
        assert!(st.scope_decide_authority_for(agent, "/home/dp/ws/y", "m").is_none());
        let id = st.delegations[0].id;
        st.revoke(id).unwrap();
        assert!(st
            .scope_decide_authority_for(agent, "/home/dp/ws/x/journal.md", "m")
            .is_none());
    }

    /// Keyed to the LCT, so the same seat resolves to the same key anywhere, and two seats
    /// never collide.
    /// HUB on #962: the signed bytes must say what was granted, not just which id. A
    /// signature over "yes to scope-1" that could be verified against ANY request called
    /// scope-1 attributes less than the record claims; naming the member and the path makes
    /// the ruling's referent the signer's statement rather than the daemon's.
    #[test]
    fn arbitration_message_names_the_member_and_the_path_and_round_trips() {
        let m = arbitration_message("scope-1", "legion-being", "/home/x/being", true, "why\nnot");
        assert_eq!(
            m,
            "hestia:scope-arbitrate:v2\nscope-1\nlegion-being\n/home/x/being\ngranted\nwhy\nnot"
        );
        assert_eq!(
            arbitration_subject(&m),
            Some(("legion-being".to_string(), "/home/x/being".to_string()))
        );
        assert_ne!(
            m,
            arbitration_message("scope-1", "legion-being", "/home/x/other", true, "why\nnot"),
            "a different path must be different bytes, or the signature says nothing about it"
        );
        // A v1-shaped hint, a wrong verdict word, or a relative path are not signable.
        assert_eq!(arbitration_subject("hestia:scope-arbitrate:v1\nscope-1\ngranted\nwhy"), None);
        assert_eq!(arbitration_subject("hestia:scope-arbitrate:v2\nscope-1\nm\n/p\ndenied\n"), None);
        assert_eq!(arbitration_subject("hestia:scope-arbitrate:v2\nscope-1\nm\nrel\ngranted\n"), None);
    }

    #[test]
    fn agent_key_is_deterministic_per_lct() {
        let a = agent_key_for_lct("lct:web4:mb32:baaa");
        assert_eq!(a, agent_key_for_lct("  lct:web4:mb32:baaa  "));
        assert_ne!(a, agent_key_for_lct("lct:web4:mb32:bbbb"));
    }

    #[test]
    fn test_create_and_list() {
        let kp = KeyPair::generate();
        let delegator = Uuid::new_v4();
        let agent = Uuid::new_v4();

        let mut store = DelegationStore::default();
        store.create_delegation(
            delegator,
            agent,
            vec![SocietyRole::Administrator],
            vec![],
            None,
            &kp,
        );

        assert_eq!(store.delegations.len(), 1);
        assert_eq!(store.active().len(), 1);
        assert_eq!(store.for_agent(agent).len(), 1);
        assert_eq!(store.for_agent(Uuid::new_v4()).len(), 0);
    }

    #[test]
    fn test_revoke() {
        let kp = KeyPair::generate();
        let mut store = DelegationStore::default();
        store.create_delegation(Uuid::new_v4(), Uuid::new_v4(), vec![], vec![], None, &kp);

        let id = store.delegations[0].id;
        assert_eq!(store.active().len(), 1);

        store.revoke(id).unwrap();
        assert_eq!(store.active().len(), 0);
    }

    #[test]
    fn test_persistence_roundtrip() {
        let kp = KeyPair::generate();
        let mut store = DelegationStore::default();
        store.create_delegation(
            Uuid::new_v4(),
            Uuid::new_v4(),
            vec![SocietyRole::Witness],
            vec!["attest".into()],
            Some(24),
            &kp,
        );

        let json = serde_json::to_string(&store).unwrap();
        let recovered: DelegationStore = serde_json::from_str(&json).unwrap();
        assert_eq!(recovered.delegations.len(), 1);
        assert!(recovered.delegations[0].is_active());
    }
}
