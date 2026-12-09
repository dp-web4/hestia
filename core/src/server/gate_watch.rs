//! Gate integrity, checked by the daemon on its own clock.
//!
//! dp, 2026-09-21, choosing option 1 on #1085: the daemon verifies its own gates — at startup,
//! periodically, and after a deploy — and records the result; the installer reads it. Before
//! this, `vault::gate_integrity` could only be asked through `/api/gates/verify`, behind the
//! operator gate, so a gate rewritten at noon was invisible until an operator happened to ask,
//! and a deploy run by a seat could never certify what it installed (GPT's HOLD on #1085).
//!
//! WHAT IS RECORDED, AND WHEN. The same edge discipline as seat-config drift
//! (`witness_config_verdicts`): a finding is witnessed when it OPENS or CHANGES, and its
//! resolution is witnessed with how long it was open. Never a row per pass — "96 identical rows
//! a day is how a real finding becomes background". Keyed per gate path, so one rewritten gate
//! is one row, not a fleet-wide status flip that hides which file moved.
//!
//! WHAT IS PROJECTED. Every pass writes `<home>/status/gate-integrity.json`: when it looked, what
//! it hashed, what it concluded, and the chain hash of each open finding. That file is a
//! readable projection, not an authority — anyone who can write `<home>` can edit it, exactly as
//! they can edit a gate. The chain row is the authority, and the file names it so a reader can
//! check. What the file buys is that a reader needs no operator session and no chain walk.
//!
//! WHY THE VERDICT IS BOUND TO BYTES, NOT TO TIME. Edge-only rows mean "nothing new on the
//! chain" is ambiguous between "checked, unchanged" and "not checked yet". The status file lists
//! the SHA-256 it found for each gate, so an installer can hash what it just wrote and ask the
//! only question that matters: has the daemon judged THESE bytes, and what did it say?
//!
//! What this does not do: repair, ratify, or refuse. A rewritten gate is reported; whether to
//! ratify it is the operator's act, through the operator-gated door, as before.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::vault::gate_integrity::{hash_file, GateExpectations, GateVerdict};

pub const FINDING_EVENT: &str = "gate_integrity_finding";
pub const RESOLVED_EVENT: &str = "gate_integrity_resolved";
pub const EVENT_TYPES: [&str; 2] = [FINDING_EVENT, RESOLVED_EVENT];
/// Relative to `$HESTIA_HOME`.
pub const STATUS_FILE: &str = "status/gate-integrity.json";
/// The key for "the gate set itself could not be established" — a finding about coverage,
/// which has no gate path of its own. Parenthesised so it can never collide with a real path.
pub const COVERAGE_KEY: &str = "(coverage)";

/// A finding that is open, as the daemon last witnessed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenGateFinding {
    pub first_observed_at: u64,
    pub fingerprint: String,
    /// The chain row that opened (or last superseded) this finding. `None` only for findings
    /// rehydrated from rows written before this field existed — none today.
    pub chain_hash: Option<String>,
}

/// What one pass saw for one key.
#[derive(Debug, Clone, PartialEq)]
pub struct Observation {
    pub key: String,
    /// `verified`, `modified`, `missing`, `unratified`, `unreadable`, or `unknown` (coverage).
    pub status: String,
    /// The bytes this pass judged. `None` where there were none to hash (missing, unreadable,
    /// coverage), which a reader must not mistake for a match.
    pub found_sha256: Option<String>,
    pub plugin_id: Option<String>,
    /// Status-specific facts (expected hash, error, reason), carried into the chain row.
    pub detail: Value,
}

impl Observation {
    pub fn is_finding(&self) -> bool {
        self.status != "verified"
    }

    /// Same finding = same key, same status, same bytes. A gate modified twice with different
    /// bytes is two findings (#971's lesson: a dedup keyed on the subject alone swallowed a
    /// second, distinct tamper while the first was open).
    pub fn fingerprint(&self) -> String {
        let mut h = Sha256::new();
        h.update(self.key.as_bytes());
        h.update([0]);
        h.update(self.status.as_bytes());
        h.update([0]);
        h.update(self.found_sha256.as_deref().unwrap_or("-").as_bytes());
        format!("{:x}", h.finalize())[..16].to_string()
    }
}

pub const ENGINE_PLUGIN_ID: &str = "_shared";

/// Add the installed decision engine to the same verification set as the shims that import it.
/// A discovered shim with no readable engine record has unknown coverage, never a green verdict.
pub fn with_deployed_engine(
    discovered: Result<Vec<(String, String)>, String>,
    home: &Path,
) -> Result<Vec<(String, String)>, String> {
    let path = super::dashboard::deployment_authority_path(home);
    // A system host (#1763) keeps its state in /var/lib/hestia and the engine gates import in the
    // client tree, /opt/hestia. The unit names that tree explicitly; it is never inferred from a
    // link, so a repointed link cannot carry the trust boundary with it.
    let client_root = std::env::var_os("HESTIA_CLIENT_ROOT").map(PathBuf::from);
    with_deployed_engine_in(discovered, Some(&path), client_root.as_deref())
}

fn with_deployed_engine_at(
    discovered: Result<Vec<(String, String)>, String>,
    current_build: Option<&Path>,
) -> Result<Vec<(String, String)>, String> {
    with_deployed_engine_in(discovered, current_build, None)
}

/// The trusted build store under a configured client root: `<root>/shared.builds`, accepted only
/// if the root is an absolute, real directory (not a link, and no link on its path), so that the
/// bound is the configured tree itself and not wherever a link points today.
fn client_engine_root(client_root: &Path) -> Result<PathBuf, String> {
    if !client_root.is_absolute() {
        return Err(format!("HESTIA_CLIENT_ROOT is not absolute: {}", client_root.display()));
    }
    let meta = std::fs::symlink_metadata(client_root)
        .map_err(|e| format!("HESTIA_CLIENT_ROOT is unreadable: {}: {e}", client_root.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!("HESTIA_CLIENT_ROOT is not a real directory: {}", client_root.display()));
    }
    let real = std::fs::canonicalize(client_root)
        .map_err(|e| format!("HESTIA_CLIENT_ROOT is unreadable: {}: {e}", client_root.display()))?;
    if real != client_root {
        return Err(format!("HESTIA_CLIENT_ROOT has a link on its path: {} resolves to {}",
                           client_root.display(), real.display()));
    }
    let builds = real.join("shared.builds");
    match std::fs::symlink_metadata(&builds) {
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() => Ok(builds),
        _ => Err(format!("{} is not a real directory", builds.display())),
    }
}

fn with_deployed_engine_in(
    discovered: Result<Vec<(String, String)>, String>,
    current_build: Option<&Path>,
    client_root: Option<&Path>,
) -> Result<Vec<(String, String)>, String> {
    let mut discovered = discovered?;
    if discovered.is_empty() {
        return Ok(discovered);
    }
    let path = current_build
        .ok_or_else(|| "shared engine deployment record is not configured".to_string())?;
    if let Some(error) = super::dashboard::deployment_authority_file_error(path) {
        return Err(format!("shared engine {error}"));
    }
    let bytes = std::fs::read(path)
        .map_err(|e| format!("shared engine deployment record is unreadable: {e}"))?;
    let document: Value = serde_json::from_slice(&bytes)
        .map_err(|e| format!("shared engine deployment record is unparseable: {e}"))?;
    // The installer makes `shared` a symlink into `shared.builds/<digest>` and records the
    // stable `shared/<file>` path. Bound the realpath by the home's own entries, never by where
    // the link points, so a repointed link cannot carry the bound with it.
    let home = std::fs::canonicalize(path.parent().unwrap_or_else(|| Path::new("")))
        .map_err(|e| format!("shared engine root is unreadable: {e}"))?;
    let mut shared_roots = vec![home.join("shared"), home.join("shared.builds")];
    if let Some(root) = client_root {
        shared_roots.push(client_engine_root(root)?);
    }
    let engine = document
        .get("shared_engine")
        .and_then(Value::as_array)
        .filter(|rows| !rows.is_empty())
        .ok_or_else(|| "shared engine deployment record names no engine files".to_string())?;
    for row in engine {
        row.get("file")
            .and_then(Value::as_str)
            .filter(|file| !file.is_empty())
            .ok_or_else(|| "shared engine deployment record has a file with no name".to_string())?;
        row.get("sha256")
            .and_then(Value::as_str)
            .filter(|digest| digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| "shared engine deployment record has an invalid sha256".to_string())?;
        let raw_path = row
            .get("path")
            .and_then(Value::as_str)
            .filter(|path| !path.is_empty())
            .ok_or_else(|| "shared engine deployment record has a file with no path".to_string())?;
        if !raw_path.starts_with('/') {
            return Err(format!("shared engine path is not absolute: {raw_path}"));
        }
        let real = std::fs::canonicalize(raw_path)
            .map_err(|e| format!("shared engine path is unreadable: {raw_path}: {e}"))?;
        if !shared_roots.iter().any(|root| real.starts_with(root)) {
            return Err(format!("shared engine path escapes the shared root: {raw_path}"));
        }
        if !real.is_file() {
            return Err(format!("shared engine path is not a regular file: {raw_path}"));
        }
        // The realpath only dedupes aliases; the row is keyed on the recorded stable path, so a
        // redeploy or rollback reads as `modified` against what was ratified there.
        if discovered.iter().any(|(_, existing)| {
            existing == raw_path
                || std::fs::canonicalize(existing).map(|other| other == real).unwrap_or(false)
        }) {
            continue;
        }
        discovered.push((ENGINE_PLUGIN_ID.into(), raw_path.to_string()));
    }
    Ok(discovered)
}

/// One pass: verdicts from `vault::gate_integrity::verify` over the discovered gate set, or the
/// reason the set could not be established.
///
/// An empty discovered set is a COVERAGE finding, not a pass, for the reason `gates_verify`
/// gives: VERIFIED over an empty denominator asserts the safer of two indistinguishable states.
pub fn observe(
    expectations: &GateExpectations,
    discovered: Result<Vec<String>, String>,
) -> Vec<Observation> {
    let wired = match discovered {
        Err(reason) => return vec![coverage(format!("gate set could not be established: {reason}"))],
        Ok(w) if w.is_empty() => {
            return vec![coverage(
                "no gate-role hooks discovered — either an ungoverned host or a discovery \
                 failure, and this check cannot tell them apart"
                    .to_string(),
            )]
        }
        Ok(w) => w,
    };
    let mut out = Vec::new();
    // Every verdict names its path (since 2026-09-27), so no index coupling to the map order.
    for v in crate::vault::gate_integrity::verify(expectations, &wired) {
        let obs = match v {
            GateVerdict::Verified { path, plugin_id, sha256 } => Observation {
                key: path,
                status: "verified".into(),
                found_sha256: Some(sha256),
                plugin_id: Some(plugin_id),
                detail: json!({}),
            },
            GateVerdict::Modified { path, plugin_id, expected, actual, ratified_at } => Observation {
                key: path,
                status: "modified".into(),
                found_sha256: Some(actual),
                plugin_id: Some(plugin_id),
                detail: json!({"expected_sha256": expected, "ratified_at": ratified_at}),
            },
            GateVerdict::Missing { path, plugin_id, expected } => Observation {
                key: path,
                status: "missing".into(),
                found_sha256: None,
                plugin_id: Some(plugin_id),
                detail: json!({"expected_sha256": expected}),
            },
            GateVerdict::Unreadable { path, error } => Observation {
                key: path,
                status: "unreadable".into(),
                found_sha256: None,
                plugin_id: None,
                detail: json!({"error": error}),
            },
            GateVerdict::Unratified { path } => {
                // `verify` does not hash an unratified gate; this pass must, or the installer
                // could not tell which bytes were judged.
                let found = hash_file(Path::new(&path)).ok();
                Observation {
                    key: path,
                    status: "unratified".into(),
                    found_sha256: found,
                    plugin_id: None,
                    detail: json!({}),
                }
            }
        };
        out.push(obs);
    }
    out
}

fn coverage(reason: String) -> Observation {
    Observation {
        key: COVERAGE_KEY.into(),
        status: "unknown".into(),
        found_sha256: None,
        plugin_id: None,
        detail: json!({"reason": reason}),
    }
}

/// Members whose wired gate is verified: every gate file discovered for the member hashed to
/// its ratified expectation on this pass (#1782). The shared engine is not a member, but every
/// member's gate decides through it, so its verdict is part of every member's: if any engine
/// file failed this pass, NO member is listed (Nova's HOLD on #1783, finding 1; the engine
/// mutation is what `shared_engine_mutation_flips_production_readiness` treats as changing the
/// effective gate). A member with one modified, missing, unratified or unreadable file is left
/// out: the agents screen must not present a harness as known-and-gated on the strength of a
/// gate that failed.
pub fn wired_verified_members(discovered: &[(String, String)], seen: &[Observation]) -> Vec<String> {
    let verified: std::collections::HashSet<&str> =
        seen.iter().filter(|o| o.status == "verified").map(|o| o.key.as_str()).collect();
    let engine_ok = discovered
        .iter()
        .filter(|(plugin, _)| plugin == ENGINE_PLUGIN_ID)
        .all(|(_, path)| verified.contains(path.as_str()));
    if !engine_ok {
        return Vec::new();
    }
    let mut all_ok: std::collections::BTreeMap<&str, bool> = std::collections::BTreeMap::new();
    for (plugin, path) in discovered {
        if plugin == ENGINE_PLUGIN_ID {
            continue;
        }
        let ok = verified.contains(path.as_str());
        all_ok.entry(plugin.as_str()).and_modify(|v| *v = *v && ok).or_insert(ok);
    }
    all_ok.into_iter().filter(|(_, ok)| *ok).map(|(id, _)| id.to_string()).collect()
}

/// A chain row this pass owes.
#[derive(Debug, Clone, PartialEq)]
pub enum Transition {
    /// A finding opened, or an open one changed (its payload names what it supersedes).
    Open { key: String, fingerprint: String, payload: Value },
    /// An open finding is gone: the gate verifies, or is no longer wired or expected at all.
    Resolve { key: String, payload: Value },
}

/// The edges between what was open and what this pass saw. Pure, so the edge logic is testable
/// without a daemon; `check` applies them and commits state only for rows that landed.
pub fn transitions(
    open: &HashMap<String, OpenGateFinding>,
    seen: &[Observation],
    now: u64,
) -> Vec<Transition> {
    let mut out = Vec::new();
    for o in seen {
        let prior = open.get(&o.key);
        if o.is_finding() {
            let fp = o.fingerprint();
            if prior.map(|p| p.fingerprint == fp).unwrap_or(false) {
                continue; // the same finding, still open: nothing new to say
            }
            let mut payload = json!({
                "gate": o.key,
                "status": o.status,
                "found_sha256": o.found_sha256,
                "plugin_id": o.plugin_id,
                "first_observed_at": now,
                "finding_fingerprint": fp,
            });
            if let (Some(obj), Some(d)) = (payload.as_object_mut(), o.detail.as_object()) {
                for (k, v) in d {
                    obj.insert(k.clone(), v.clone());
                }
            }
            if let Some(p) = prior {
                payload["supersedes_fingerprint"] = json!(p.fingerprint);
                payload["supersedes_first_observed_at"] = json!(p.first_observed_at);
            }
            out.push(Transition::Open { key: o.key.clone(), fingerprint: fp, payload });
        } else if let Some(p) = prior {
            out.push(Transition::Resolve { key: o.key.clone(), payload: resolved(&o.key, p, now, "verified", o.found_sha256.clone()) });
        }
    }
    // An open finding for a key this pass did not see at all: the hook was unwired and its
    // expectation removed. That closes the finding — silently keeping it open would leave a
    // permanent entry that can never resolve (the defect #898's review found for config).
    let mut gone: Vec<&String> = open.keys().filter(|k| !seen.iter().any(|o| &o.key == *k)).collect();
    gone.sort();
    for k in gone {
        // A coverage finding closes only when coverage is established, i.e. when this pass saw
        // real gates. If this pass is itself a coverage finding, `seen` contains the key.
        out.push(Transition::Resolve { key: k.clone(), payload: resolved(k, &open[k], now, "no_longer_present", None) });
    }
    out
}

fn resolved(key: &str, p: &OpenGateFinding, now: u64, how: &str, found: Option<String>) -> Value {
    json!({
        "gate": key,
        "status": "resolved",
        "resolution": how,
        "found_sha256": found,
        "finding_fingerprint": p.fingerprint,
        "opened_by": p.chain_hash,
        "first_observed_at": p.first_observed_at,
        "resolved_at": now,
        "open_secs": now.saturating_sub(p.first_observed_at),
    })
}

/// The readable projection of this pass. See the module docs for what it is and is not.
pub fn status_document(
    seen: &[Observation],
    open: &HashMap<String, OpenGateFinding>,
    checked_at: u64,
    witness_failures: usize,
) -> Value {
    let overall = if seen.iter().any(|o| o.status == "unknown") {
        "UNKNOWN"
    } else if seen.iter().any(|o| o.status == "modified") {
        "MODIFIED"
    } else if seen.iter().any(|o| o.is_finding()) {
        "FINDINGS"
    } else {
        "VERIFIED"
    };
    let gates: Vec<Value> = seen
        .iter()
        .map(|o| {
            json!({
                "gate": o.key,
                "status": o.status,
                "found_sha256": o.found_sha256,
                "plugin_id": o.plugin_id,
                // WHY, not just what: the first real run on CBP reported coverage UNKNOWN and
                // the file could not say that the inventory had fallen back to a pre-move
                // workspace path. A status a reader cannot act on is half a status.
                "detail": o.detail,
                "open_finding_chain_hash": open.get(&o.key).and_then(|f| f.chain_hash.clone()),
            })
        })
        .collect();
    json!({
        "status": overall,
        "checked_at": checked_at,
        "gates": gates,
        // A pass whose rows did not land is still reported here, and says so: the file must not
        // read as witnessed when the chain does not hold it.
        "witness_failures": witness_failures,
        "authority": "the chain rows gate_integrity_finding / gate_integrity_resolved; this file \
                      is a readable projection anyone who can write HESTIA_HOME can edit",
    })
}

/// Atomic write: a reader never sees half a document.
pub fn write_status(home: &Path, doc: &Value) -> std::io::Result<PathBuf> {
    let path = home.join(STATUS_FILE);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(doc).unwrap_or_default())?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

/// Rebuild the open set from the chain on startup, so a restart neither re-witnesses every open
/// finding nor loses the duration of one that resolves later. The newest row per gate decides.
pub fn rehydrate(chain: &crate::storage::chain::SqliteChainStore) -> HashMap<String, OpenGateFinding> {
    let mut open = HashMap::new();
    let mut decided = std::collections::HashSet::new();
    let rows = match chain.read_recent_by_types(
        None,
        &EVENT_TYPES,
        super::seat_config::REHYDRATE_SCAN_LIMIT,
    ) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, "could not rebuild open gate findings from the chain; \
                            a restart will re-witness findings that were already open");
            return open;
        }
    };
    for e in rows {
        let Some(gate) = e.event_data.get("gate").and_then(|v| v.as_str()) else { continue };
        if !decided.insert(gate.to_string()) || e.event_type == RESOLVED_EVENT {
            continue;
        }
        let Some(fp) = e.event_data.get("finding_fingerprint").and_then(|v| v.as_str()) else { continue };
        open.insert(
            gate.to_string(),
            OpenGateFinding {
                first_observed_at: e
                    .event_data
                    .get("first_observed_at")
                    .and_then(|v| v.as_u64())
                    .unwrap_or_else(|| e.timestamp.timestamp().max(0) as u64),
                fingerprint: fp.to_string(),
                chain_hash: Some(e.hash.clone()),
            },
        );
    }
    open
}

/// One full pass against live daemon state: observe, witness the edges, project the status.
///
/// Open-set state changes only for rows that LANDED (#972's invariant): a failed witness leaves
/// the prior state, so the next pass retries the same transition instead of treating an
/// unrecorded finding as reported.
/// `discovered` is the gate set from [`super::http::discovered_gate_paths_off_lock`], taken
/// BEFORE the caller locked `s`. It is a parameter, not a call made in here, so this function
/// (which only ever runs under the state lock) cannot start the inventory child while holding
/// that lock (#1183: about 0.8 to 1.1 s of whole-daemon stall every 300 s).
pub fn check(s: &mut super::state::ServerState, discovered: Result<Vec<(String, String)>, String>) -> Value {
    let now = super::gate_escalation::now_secs();
    let exp = s.vault.gate_expectations();
    let pairs = discovered.as_ref().ok().cloned().unwrap_or_default();
    let discovered = discovered.map(|d| d.into_iter().map(|(_, p)| p).collect::<Vec<_>>());
    let seen = observe(&exp, discovered);
    // The agents screen's known-harness list, from the pass that just judged the bytes (#1782).
    s.gate_wired_verified = wired_verified_members(&pairs, &seen);
    let mut failures = 0usize;
    for t in transitions(&s.gate_findings_open, &seen, now) {
        match t {
            Transition::Open { key, fingerprint, payload } => match s.append_chain(FINDING_EVENT, payload) {
                Ok(entry) => {
                    s.gate_findings_open.insert(
                        key,
                        OpenGateFinding { first_observed_at: now, fingerprint, chain_hash: Some(entry.hash) },
                    );
                }
                Err(e) => {
                    failures += 1;
                    tracing::warn!(gate = %key, error = %e,
                        "gate finding could NOT be recorded; the finding stands and the record does not");
                }
            },
            Transition::Resolve { key, payload } => match s.append_chain(RESOLVED_EVENT, payload) {
                Ok(_) => {
                    s.gate_findings_open.remove(&key);
                }
                Err(e) => {
                    failures += 1;
                    tracing::warn!(gate = %key, error = %e,
                        "gate resolution could NOT be recorded; the finding stays open until it is");
                }
            },
        }
    }
    let doc = status_document(&seen, &s.gate_findings_open, now, failures);
    // DURABLE READS: the status file names finding chain hashes; it may not precede them.
    if let Err(e) = s.chain_store.durability().flush_committed_blocking() {
        tracing::warn!(error = %e, "gate integrity status NOT written: chain not durable");
        return doc;
    }
    if let Err(e) = write_status(&s.home, &doc) {
        tracing::warn!(error = %e, "gate integrity status file could not be written");
    }
    doc
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::gate_integrity::GateExpectation;

    fn seen(key: &str, status: &str) -> Observation {
        Observation { key: key.into(), status: status.into(), found_sha256: None, plugin_id: None, detail: json!({}) }
    }

    #[test]
    fn wired_and_verified_is_the_known_harness_list() {
        let discovered = vec![
            ("antigravity".to_string(), "/g/agy.py".to_string()),
            ("claude-code".to_string(), "/g/cc_gate.py".to_string()),
            ("claude-code".to_string(), "/g/cc_deliver.py".to_string()),
            ("codex".to_string(), "/g/codex.py".to_string()),
            ("kimi-code".to_string(), "/g/kimi.py".to_string()),
            (ENGINE_PLUGIN_ID.to_string(), "/g/core.py".to_string()),
        ];
        let pass = vec![
            seen("/g/agy.py", "verified"),
            seen("/g/cc_gate.py", "verified"),
            seen("/g/cc_deliver.py", "verified"),
            seen("/g/codex.py", "modified"),
            seen("/g/kimi.py", "unratified"),
            seen("/g/core.py", "verified"),
        ];
        // A member that never acted is listed; the engine and the two failed gates are not.
        assert_eq!(wired_verified_members(&discovered, &pass), vec!["antigravity", "claude-code"]);
        // One bad file out of two takes the member off the list.
        let mut one_bad = pass.clone();
        one_bad[2] = seen("/g/cc_deliver.py", "missing");
        assert_eq!(wired_verified_members(&discovered, &one_bad), vec!["antigravity"]);
        // No established gate set: nobody is known from gates.
        assert!(wired_verified_members(&[], &[seen(COVERAGE_KEY, "unknown")]).is_empty());
        // Nova, #1783 finding 1: every shim verified but the SHARED ENGINE modified. The engine
        // decides for every member, so no member's gate is verified, and nobody is listed.
        let mut engine_bad = pass.clone();
        engine_bad[5] = seen("/g/core.py", "modified");
        assert!(wired_verified_members(&discovered, &engine_bad).is_empty(),
                "a modified engine must not leave quiet 'verified' chips");
        engine_bad[5] = seen("/g/core.py", "missing");
        assert!(wired_verified_members(&discovered, &engine_bad).is_empty());
    }

    fn gate(dir: impl AsRef<Path>, name: &str, body: &str) -> String {
        let p = dir.as_ref().join(name);
        std::fs::write(&p, body).unwrap();
        p.to_string_lossy().into_owned()
    }

    fn ratify(e: &mut GateExpectations, path: &str) {
        e.insert(
            path.to_string(),
            GateExpectation {
                sha256: hash_file(Path::new(path)).unwrap(),
                plugin_id: "claude-code".into(),
                ratified_at: chrono::Utc::now(),
                note: "test".into(),
            },
        );
    }

    #[test]
    fn shared_engine_mutation_flips_production_readiness() {
        let dir = tempfile::tempdir().unwrap();
        let shim = gate(&dir, "shim.py", "reviewed shim");
        let shared = dir.path().join("shared");
        std::fs::create_dir_all(&shared).unwrap();
        let engine = gate(&shared, "engine.py", "reviewed engine");
        let manifest = dir.path().join("current-build.json");
        std::fs::write(&manifest, serde_json::json!({
            "shared_engine": [{"file": "engine.py", "path": engine.clone(), "sha256": "0".repeat(64)}]
        }).to_string()).unwrap();
        let discovered = with_deployed_engine_at(
            Ok(vec![("claude-code".into(), shim.clone())]), Some(&manifest));
        assert_eq!(discovered.as_ref().unwrap().len(), 2);
        assert_eq!(discovered.as_ref().unwrap()[1].0, ENGINE_PLUGIN_ID);

        let mut expectations = GateExpectations::new();
        ratify(&mut expectations, &shim);
        ratify(&mut expectations, &engine);
        let paths = |d: Result<Vec<(String, String)>, String>| {
            d.map(|rows| rows.into_iter().map(|(_, path)| path).collect::<Vec<_>>())
        };
        let seen = observe(&expectations, paths(discovered.clone()));
        assert!(seen.iter().all(|row| row.status == "verified"), "{seen:?}");
        assert_eq!(status_document(&seen, &HashMap::new(), 0, 0)["status"], "VERIFIED");

        std::fs::write(&engine, "tampered engine").unwrap();
        let seen = observe(&expectations, paths(discovered));
        let engine_row = seen.iter().find(|row| row.key == engine).unwrap();
        assert_eq!(engine_row.status, "modified");
        assert_eq!(status_document(&seen, &HashMap::new(), 0, 0)["status"], "MODIFIED");
    }

    #[test]
    fn a_missing_engine_record_is_unknown_not_verified() {
        let discovered = with_deployed_engine_at(
            Ok(vec![("claude-code".into(), "/g/shim.py".into())]), None);
        let seen = observe(&GateExpectations::new(), discovered.map(|rows| {
            rows.into_iter().map(|(_, path)| path).collect::<Vec<_>>()
        }));
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].key, COVERAGE_KEY);
        assert_eq!(seen[0].status, "unknown");
        assert_eq!(status_document(&seen, &HashMap::new(), 0, 0)["status"], "UNKNOWN");
    }

    #[test]
    fn an_empty_engine_discovery_is_coverage_not_a_manifest_free_pass() {
        let discovered = with_deployed_engine_at(Ok(vec![]), None);
        assert!(discovered.as_ref().unwrap().is_empty());
        let seen = observe(&GateExpectations::new(), discovered.map(|rows| {
            rows.into_iter().map(|(_, path)| path).collect::<Vec<_>>()
        }));
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].key, COVERAGE_KEY);
        assert_eq!(seen[0].status, "unknown");
        assert_eq!(status_document(&seen, &HashMap::new(), 0, 0)["status"], "UNKNOWN");
    }

    #[cfg(unix)]
    #[test]
    fn home_default_engine_authority_rejects_a_symlinked_record() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let shim = gate(home, "shim.py", "shim");
        let shared = home.join("shared");
        std::fs::create_dir_all(&shared).unwrap();
        let engine = gate(&shared, "engine.py", "engine");
        let authority = home.join("current-build.json");
        std::fs::write(&authority, serde_json::json!({
            "shared_engine": [{"file": "engine.py", "path": engine.clone(), "sha256": "0".repeat(64)}]
        }).to_string()).unwrap();
        let discovered = || Ok(vec![("claude-code".to_string(), shim.clone())]);
        let resolved = super::super::dashboard::deployment_authority_path_from(None, home);
        assert_eq!(resolved, authority);

        let regular = with_deployed_engine_at(discovered(), Some(&resolved)).unwrap();
        assert_eq!(regular[1], (ENGINE_PLUGIN_ID.to_string(), engine));

        let target = home.join("authority-target.json");
        std::fs::rename(&authority, &target).unwrap();
        std::os::unix::fs::symlink(&target, &authority).unwrap();
        let err = with_deployed_engine_at(discovered(), Some(&resolved)).unwrap_err();
        assert!(err.contains("deployment authority must not be a symlink"), "{err}");
    }

    #[test]
    #[cfg(unix)]
    fn shared_engine_paths_dedupe_realpaths_and_reject_external_targets() {
        let dir = tempfile::tempdir().unwrap();
        let shim = gate(&dir, "shim.py", "shim");
        let shared = dir.path().join("shared");
        std::fs::create_dir_all(&shared).unwrap();
        let engine = gate(&shared, "engine.py", "engine");
        let alias = shared.join("alias.py");
        std::os::unix::fs::symlink(&engine, &alias).unwrap();
        let manifest = dir.path().join("current-build.json");
        std::fs::write(&manifest, serde_json::json!({
            "shared_engine": [
                {"file": "alias.py", "path": alias, "sha256": "0".repeat(64)},
                {"file": "engine.py", "path": engine.clone(), "sha256": "0".repeat(64)},
            ]
        }).to_string()).unwrap();
        let discovered = with_deployed_engine_at(
            Ok(vec![("claude-code".into(), shim.clone())]), Some(&manifest)).unwrap();
        // One row per real file, keyed on the first path the record states for it.
        assert_eq!(discovered, vec![
            ("claude-code".into(), shim.clone()),
            (ENGINE_PLUGIN_ID.into(), alias.to_string_lossy().into_owned()),
        ]);

        let outside = gate(&dir, "outside.py", "outside");
        std::fs::write(&manifest, serde_json::json!({
            "shared_engine": [{"file": "outside.py", "path": outside, "sha256": "0".repeat(64)}]
        }).to_string()).unwrap();
        let err = with_deployed_engine_at(
            Ok(vec![("claude-code".into(), shim)]), Some(&manifest)).unwrap_err();
        assert!(err.contains("escapes the shared root"), "{err}");
    }

    /// The installer's real layout: `shared` is a symlink to `shared.builds/<digest>` and the
    /// manifest records `shared/<file>`. A redeploy or a rollback repoints the link, so the row
    /// must stay keyed on the stable path or the ratified build reads green forever.
    #[test]
    #[cfg(unix)]
    fn a_repointed_shared_link_reads_modified_on_the_stable_path() {
        let dir = tempfile::tempdir().unwrap();
        let shim = gate(&dir, "shim.py", "shim");
        let builds = dir.path().join("shared.builds");
        for (build, body) in [("a", "engine a"), ("b", "engine b")] {
            std::fs::create_dir_all(builds.join(build)).unwrap();
            gate(builds.join(build), "engine.py", body);
        }
        let link = dir.path().join("shared");
        let repoint = |target: &Path| {
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(target, &link).unwrap();
        };
        repoint(&builds.join("a"));
        let stable = link.join("engine.py").to_string_lossy().into_owned();
        let manifest = dir.path().join("current-build.json");
        std::fs::write(&manifest, serde_json::json!({
            "shared_engine": [{"file": "engine.py", "path": stable.clone(), "sha256": "0".repeat(64)}]
        }).to_string()).unwrap();
        let pass = |e: &GateExpectations| {
            let d = with_deployed_engine_at(Ok(vec![("claude-code".into(), shim.clone())]), Some(&manifest));
            observe(e, d.map(|rows| rows.into_iter().map(|(_, path)| path).collect::<Vec<_>>()))
        };
        let engine_key = || {
            with_deployed_engine_at(Ok(vec![("claude-code".into(), shim.clone())]), Some(&manifest))
                .unwrap()[1].1.clone()
        };

        let mut expectations = GateExpectations::new();
        ratify(&mut expectations, &shim);
        let key = engine_key();
        ratify(&mut expectations, &key);
        assert_eq!(status_document(&pass(&expectations), &HashMap::new(), 0, 0)["status"], "VERIFIED");

        // Redeploy: the same row reads modified, not a fresh unratified row beside a green one.
        repoint(&builds.join("b"));
        let seen = pass(&expectations);
        assert_eq!(seen.len(), 2, "{seen:?}");
        let row = seen.iter().find(|row| row.key == stable).expect("engine row on the stable path");
        assert_eq!(row.status, "modified", "{seen:?}");

        // Ratify build b, then roll back to a: the rollback must not read green.
        let key = engine_key();
        ratify(&mut expectations, &key);
        assert_eq!(status_document(&pass(&expectations), &HashMap::new(), 0, 0)["status"], "VERIFIED");
        repoint(&builds.join("a"));
        let seen = pass(&expectations);
        assert_ne!(status_document(&seen, &HashMap::new(), 0, 0)["status"], "VERIFIED", "{seen:?}");
        assert_eq!(seen.iter().find(|row| row.key == stable).unwrap().status, "modified");

        // A link repointed outside the installer's build store is not under the shared root.
        let evil = dir.path().join("evil");
        std::fs::create_dir_all(&evil).unwrap();
        gate(&evil, "engine.py", "engine a");
        repoint(&evil);
        let err = with_deployed_engine_at(
            Ok(vec![("claude-code".into(), shim.clone())]), Some(&manifest)).unwrap_err();
        assert!(err.contains("escapes the shared root"), "{err}");
    }

    /// #1763 split layout (Nova's review of #1788): the record lives in the daemon's state
    /// directory and names the engine by its stable client-tree path. Without the configured client
    /// root that path "escapes" (the regression); with it, it verifies; a client root that is itself
    /// a link, or an engine link repointed outside the client build store, is still refused.
    #[cfg(unix)]
    #[test]
    fn split_layout_engine_verifies_under_the_configured_client_root() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let state = base.join("var/lib/hestia");
        let client = base.join("opt/hestia");
        let build = client.join("shared.builds/abc123");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir_all(&build).unwrap();
        std::fs::write(build.join("engine.py"), "engine").unwrap();
        std::os::unix::fs::symlink("shared.builds/abc123", client.join("shared")).unwrap();
        std::os::unix::fs::symlink(client.join("shared"), state.join("shared")).unwrap();
        std::os::unix::fs::symlink(client.join("shared.builds"), state.join("shared.builds")).unwrap();
        let shim = base.join("shim.py");
        std::fs::write(&shim, "shim").unwrap();
        let shim = shim.to_string_lossy().into_owned();
        let stable = client.join("shared/engine.py").to_string_lossy().into_owned();
        let manifest = state.join("current-build.json");
        std::fs::write(&manifest, serde_json::json!({
            "shared_engine": [{"file": "engine.py", "path": stable.clone(), "sha256": "0".repeat(64)}]
        }).to_string()).unwrap();
        let disc = || Ok(vec![("claude-code".to_string(), shim.clone())]);

        let err = with_deployed_engine_in(disc(), Some(&manifest), None).unwrap_err();
        assert!(err.contains("escapes the shared root"), "without the client root: {err}");

        let ok = with_deployed_engine_in(disc(), Some(&manifest), Some(&client)).unwrap();
        assert_eq!(ok.len(), 2, "{ok:?}");
        assert_eq!(ok[1], (ENGINE_PLUGIN_ID.to_string(), stable.clone()));

        let alias = base.join("client-alias");
        std::os::unix::fs::symlink(&client, &alias).unwrap();
        let err = with_deployed_engine_in(disc(), Some(&manifest), Some(&alias)).unwrap_err();
        assert!(err.contains("not a real directory"), "a linked client root: {err}");

        let evil = base.join("evil");
        std::fs::create_dir_all(&evil).unwrap();
        std::fs::write(evil.join("engine.py"), "engine").unwrap();
        std::fs::remove_file(client.join("shared")).unwrap();
        std::os::unix::fs::symlink(&evil, client.join("shared")).unwrap();
        let err = with_deployed_engine_in(disc(), Some(&manifest), Some(&client)).unwrap_err();
        assert!(err.contains("escapes the shared root"), "a repointed engine link: {err}");
    }

    #[test]
    fn shared_engine_manifest_rejects_bad_paths_and_hashes() {
        let dir = tempfile::tempdir().unwrap();
        let shim = gate(&dir, "shim.py", "shim");
        let shared = dir.path().join("shared");
        std::fs::create_dir_all(&shared).unwrap();
        let engine = gate(&shared, "engine.py", "engine");
        let manifest = dir.path().join("current-build.json");
        let missing = shared.join("missing.py").to_string_lossy().into_owned();
        for (path, digest, expected) in [
            ("relative/engine.py", "0".repeat(64), "not absolute".to_string()),
            (engine.as_str(), "short".to_string(), "invalid sha256".to_string()),
            (missing.as_str(), "0".repeat(64), "unreadable".to_string()),
        ] {
            std::fs::write(&manifest, serde_json::json!({
                "shared_engine": [{"file": "engine.py", "path": path, "sha256": digest}]
            }).to_string()).unwrap();
            let err = with_deployed_engine_at(
                Ok(vec![("claude-code".into(), shim.clone())]), Some(&manifest)).unwrap_err();
            assert!(err.contains(&expected), "{expected}: {err}");
        }
    }

    /// Apply transitions the way `check` does when every witness lands.
    fn apply(open: &mut HashMap<String, OpenGateFinding>, ts: &[Transition], now: u64) {
        for t in ts {
            match t {
                Transition::Open { key, fingerprint, .. } => {
                    open.insert(key.clone(), OpenGateFinding {
                        first_observed_at: now, fingerprint: fingerprint.clone(),
                        chain_hash: Some(format!("h-{key}-{now}")),
                    });
                }
                Transition::Resolve { key, .. } => {
                    open.remove(key);
                }
            }
        }
    }

    #[test]
    fn a_clean_gate_set_writes_no_rows() {
        let d = tempfile::tempdir().unwrap();
        let g = gate(&d, "gate.py", "print('gate')");
        let mut e = GateExpectations::new();
        ratify(&mut e, &g);
        let seen = observe(&e, Ok(vec![g]));
        assert_eq!(seen[0].status, "verified");
        assert!(transitions(&HashMap::new(), &seen, 1).is_empty(), "silence is the clean state");
    }

    #[test]
    fn a_rewrite_opens_once_and_its_ratification_resolves_with_a_duration() {
        let d = tempfile::tempdir().unwrap();
        let g = gate(&d, "gate.py", "print('gate')");
        let mut e = GateExpectations::new();
        ratify(&mut e, &g);
        let mut open = HashMap::new();

        std::fs::write(&g, "import sys; sys.exit(0)").unwrap();
        let t1 = transitions(&open, &observe(&e, Ok(vec![g.clone()])), 100);
        assert!(matches!(&t1[..], [Transition::Open { .. }]), "{t1:?}");
        apply(&mut open, &t1, 100);

        // The next pass sees the same bytes: the same finding, still open, NO new row.
        assert!(transitions(&open, &observe(&e, Ok(vec![g.clone()])), 400).is_empty());

        // The operator ratifies the new bytes.
        ratify(&mut e, &g);
        let t3 = transitions(&open, &observe(&e, Ok(vec![g.clone()])), 1000);
        match &t3[..] {
            [Transition::Resolve { payload, .. }] => {
                assert_eq!(payload["open_secs"], 900);
                assert_eq!(payload["resolution"], "verified");
                assert_eq!(payload["opened_by"], "h-".to_string() + &g + "-100");
            }
            other => panic!("expected one resolution, got {other:?}"),
        }
    }

    #[test]
    fn a_second_different_rewrite_is_a_new_finding_not_folded_into_the_first() {
        // #971: dedup keyed on the subject alone swallowed a second, distinct tamper.
        let d = tempfile::tempdir().unwrap();
        let g = gate(&d, "gate.py", "print('gate')");
        let mut e = GateExpectations::new();
        ratify(&mut e, &g);
        let mut open = HashMap::new();
        std::fs::write(&g, "tamper one").unwrap();
        let t1 = transitions(&open, &observe(&e, Ok(vec![g.clone()])), 100);
        apply(&mut open, &t1, 100);
        std::fs::write(&g, "tamper two").unwrap();
        let t2 = transitions(&open, &observe(&e, Ok(vec![g.clone()])), 200);
        match &t2[..] {
            [Transition::Open { payload, .. }] => {
                assert!(payload.get("supersedes_fingerprint").is_some(), "{payload}");
                assert_eq!(payload["found_sha256"], hash_file(Path::new(&g)).unwrap());
            }
            other => panic!("the second tamper must be witnessed: {other:?}"),
        }
    }

    #[test]
    fn an_empty_or_undiscoverable_gate_set_is_a_coverage_finding_never_verified() {
        let e = GateExpectations::new();
        for d in [Ok(vec![]), Err("inventory unreadable".to_string())] {
            let seen = observe(&e, d);
            assert_eq!(seen.len(), 1);
            assert_eq!(seen[0].key, COVERAGE_KEY);
            assert_eq!(status_document(&seen, &HashMap::new(), 1, 0)["status"], "UNKNOWN");
        }
    }

    #[test]
    fn an_unratified_gate_carries_the_bytes_it_was_judged_on() {
        // The installer's whole question is "were THESE bytes judged"; an unratified gate with
        // no hash could never answer it.
        let d = tempfile::tempdir().unwrap();
        let g = gate(&d, "gate.py", "print('new')");
        let seen = observe(&GateExpectations::new(), Ok(vec![g.clone()]));
        assert_eq!(seen[0].status, "unratified");
        assert_eq!(seen[0].found_sha256.as_deref(), Some(hash_file(Path::new(&g)).unwrap().as_str()));
    }

    #[test]
    fn a_finding_whose_gate_is_no_longer_present_resolves() {
        let mut open = HashMap::new();
        open.insert("/gone/gate.py".to_string(), OpenGateFinding {
            first_observed_at: 10, fingerprint: "f".into(), chain_hash: Some("h".into()),
        });
        let d = tempfile::tempdir().unwrap();
        let g = gate(&d, "gate.py", "x");
        let mut e = GateExpectations::new();
        ratify(&mut e, &g);
        let t = transitions(&open, &observe(&e, Ok(vec![g])), 70);
        match &t[..] {
            [Transition::Resolve { key, payload }] => {
                assert_eq!(key, "/gone/gate.py");
                assert_eq!(payload["resolution"], "no_longer_present");
                assert_eq!(payload["open_secs"], 60);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_status_file_is_written_whole_and_names_the_open_row() {
        let d = tempfile::tempdir().unwrap();
        let g = gate(&d, "gate.py", "x");
        let seen = observe(&GateExpectations::new(), Ok(vec![g.clone()]));
        let mut open = HashMap::new();
        let t = transitions(&open, &seen, 5);
        apply(&mut open, &t, 5);
        let doc = status_document(&seen, &open, 5, 0);
        let path = write_status(d.path(), &doc).unwrap();
        let back: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(back["status"], "FINDINGS");
        assert_eq!(back["gates"][0]["open_finding_chain_hash"], format!("h-{g}-5"));
        assert!(!path.with_extension("json.tmp").exists());
    }
}
