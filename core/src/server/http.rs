//! HTTP transport for the Hestia MCP server.
//!
//! Mounts two surfaces on the same listener:
//!   /mcp/*           — the MCP StreamableHttp surface (plugin path)
//!   /                — embedded HTML dashboard (operator path)
//!   /api/dashboard   — JSON snapshot consumed by the dashboard + TUI

use crate::member_registry::nearest_member_ids;
use anyhow::{Context, Result};
use axum::{
    Extension,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Json},
    routing::{delete, get, post, put},
};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex as StdMutex, RwLock};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use web4_core::oid4vc::{CredentialIssuerMetadata, CredentialRequest, verify_holder_proof};
use web4_core::sd_jwt_vc::SdJwtVc;

use super::dashboard::{refresh_derivations, DashboardChainProjection, DashboardSnapshot};
use super::handler::HestiaServer;
use super::state::SharedState;
use crate::callback::{CallbackState, callback_router};

// ---- Allocator arena retention (#354) ------------------------------------------------
//
// THE DAEMON'S MEMORY IS A GOVERNANCE-AVAILABILITY PARAMETER, not hygiene. The chain,
// measured end-to-end on CBP 2026-08-23: arena retention -> RSS floor climbs -> the box
// swaps -> the daemon is slow under its single global lock -> gate calls exceed their
// budget -> the ratified degraded mode DENIES writes for every member. 377 gate-unavailable
// events that day, peaking at 65/hour against a 64/DAY baseline.
//
// IT IS NOT A LEAK. Rust frees the memory; glibc keeps it. Measured 2026-08-24 at ~20h
// uptime: RSS 1,767 MB against VmHWM 1,777 MB — within 10 MB of the all-time peak, so
// essentially nothing had ever been returned. 1,750 MB of that was anonymous private-dirty
// with only 14 MB file-backed, which rules out the SQLCipher page cache. And 21 mappings of
// EXACTLY 64.0 MB — `HEAP_MAX_SIZE`, the per-thread arena size. An arena only releases by
// trimming its TOP, so one live allocation above a freed block pins the whole 64 MB region.
// Every heavy read permanently claims arena space in whichever worker thread ran it.
//
// That is the signature already recorded above `project_row`: "flat at idle and stepping on
// every heavy read". `project_row` shrank each spike; it could not make the allocator hand
// back what it already held. It is also why RESTART has been the only known fix — restart
// does not repair a leak, it discards the arenas.
//
// Growth rate measured here: 1,767 MB / ~1200 min = ~1.47 MB/min, against the ~1.5 MB/min
// recorded independently on #354 months earlier on a different build. A rate that stable is
// proportional to WORK DONE, not to any structure that grows with the chain.

/// Resident set size in kB, or `None` where the kernel does not publish it.
///
/// Read rather than estimated: this is the number the trim below has to move, and a fix for
/// a memory problem that cannot show its own effect is a claim, not a remedy.
fn rss_kb() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|v| v.parse().ok())
}

/// Ask glibc to return free arena pages to the kernel. `true` if it released memory.
///
/// Declared as an extern rather than pulling in `libc`: the call is glibc-only by nature, so
/// it needs the cfg guard either way, and a new dependency for one symbol would churn the
/// lockfile that `--locked` CI and `web4.pin` reproducibility both rest on.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn trim_allocator_arenas() -> bool {
    extern "C" {
        fn malloc_trim(pad: usize) -> std::os::raw::c_int;
    }
    // SAFETY: no arguments borrowed, no Rust invariants involved — glibc walks its own free
    // lists and madvises pages away. Safe to call at any time from any thread.
    unsafe { malloc_trim(0) == 1 }
}

/// Non-glibc targets (macOS on McNugget, musl): nothing to trim, and saying so beats a
/// silent no-op that reads as "the remedy is deployed here".
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn trim_allocator_arenas() -> bool {
    false
}

#[cfg(test)]
mod arena_tests {
    use super::*;

    /// THE INSTRUMENT MUST WORK, or the remedy cannot be checked in production.
    ///
    /// `malloc_trim` returning 1 says glibc released *something*, not how much — the only
    /// number that answers "did this help" is RSS before vs after, and #354's whole history
    /// is of a memory problem diagnosed by restart-and-see. If `rss_kb()` silently returned
    /// `None` the trim would still run, the log line would never fire, and the fix would be
    /// indistinguishable from a no-op.
    #[test]
    #[cfg(target_os = "linux")]
    fn rss_is_readable_so_the_trim_can_be_measured() {
        let rss = rss_kb().expect("VmRSS is published by this kernel");
        assert!(
            rss > 1024,
            "a live test process reporting {rss} kB is not a plausible RSS — the parse is \
             reading the wrong field, and every freed_mb figure downstream would be wrong"
        );
    }

    /// Calling it must be safe and total on every target the fleet runs — glibc hosts trim,
    /// macOS and musl report false rather than pretending the remedy is in force there.
    #[test]
    fn trimming_is_safe_to_call_and_reports_whether_it_applies() {
        let applied = trim_allocator_arenas();
        if cfg!(all(target_os = "linux", target_env = "gnu")) {
            let _ = applied; // glibc decides; either answer is legitimate
        } else {
            assert!(!applied, "a non-glibc target must not report a trim it cannot perform");
        }
    }
}


pub const DEFAULT_BIND: &str = "127.0.0.1:7711";

/// Screen descriptions for native clients (`GET /api/screens`, #1833).
mod screens;

const DASHBOARD_HTML: &str = include_str!("dashboard/index.html");

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum DashboardRange {
    Hour,
    Day,
    Week,
    All,
}

impl DashboardRange {
    fn from_query(range: Option<&str>) -> Self {
        match range {
            Some("day") => Self::Day,
            Some("week") => Self::Week,
            Some("all") => Self::All,
            _ => Self::Hour,
        }
    }

    fn projection(self) -> (Option<chrono::DateTime<chrono::Utc>>, u64, &'static str) {
        let now = chrono::Utc::now();
        match self {
            Self::Hour => (Some(now - chrono::Duration::hours(1)), 2_000, "hour"),
            Self::Day => (Some(now - chrono::Duration::days(1)), 5_000, "day"),
            Self::Week => (Some(now - chrono::Duration::weeks(1)), 10_000, "week"),
            Self::All => (None, 10_000, "all"),
        }
    }
}

/// Immutable, display-only snapshots served without touching authoritative state.
///
/// The tiny locks here protect only an ephemeral cache and its single-flight set;
/// no governance state or chain connection sits behind them. A slow projection can
/// therefore delay a newer dashboard picture, but it cannot delay a gate verdict.
#[derive(Clone)]
struct DashboardReadModel {
    snapshots: Arc<RwLock<HashMap<DashboardRange, Arc<DashboardSnapshot>>>>,
    queued: Arc<StdMutex<HashSet<DashboardRange>>>,
    refresh_tx: mpsc::Sender<DashboardRange>,
}

impl DashboardReadModel {
    fn new() -> (Self, mpsc::Receiver<DashboardRange>) {
        let (refresh_tx, refresh_rx) = mpsc::channel(4);
        (
            Self {
                snapshots: Arc::new(RwLock::new(HashMap::new())),
                queued: Arc::new(StdMutex::new(HashSet::new())),
                refresh_tx,
            },
            refresh_rx,
        )
    }

    fn get(&self, range: DashboardRange) -> Option<Arc<DashboardSnapshot>> {
        self.snapshots.read().ok()?.get(&range).cloned()
    }

    fn request_refresh(&self, range: DashboardRange) {
        let newly_queued = self
            .queued
            .lock()
            .map(|mut q| q.insert(range))
            .unwrap_or(false);
        if newly_queued && self.refresh_tx.try_send(range).is_err() {
            if let Ok(mut q) = self.queued.lock() {
                q.remove(&range);
            }
        }
    }

    fn publish(&self, range: DashboardRange, snapshot: DashboardSnapshot) {
        if let Ok(mut snapshots) = self.snapshots.write() {
            snapshots.insert(range, Arc::new(snapshot));
        }
        if let Ok(mut q) = self.queued.lock() {
            q.remove(&range);
        }
    }

    fn failed(&self, range: DashboardRange) {
        if let Ok(mut q) = self.queued.lock() {
            q.remove(&range);
        }
    }
}

/// How long a cached live read may be served on a chain that has not moved.
///
/// Time-bounded ranges (`hour`, `day`, `week`) still change on a quiet chain — entries age
/// out of them — so reuse is capped rather than unbounded. Thirty seconds of staleness in an
/// operator's rolling-window counts is invisible; re-reading the chain every two seconds to
/// avoid it was not. Trust derivation is not governed by this: it is event-triggered
/// (`derivation_cache`).
const DASHBOARD_PROJECTION_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(30);

/// The live feed (stats + range) is re-read when the chain has moved, or when it is old.
fn live_read_is_current(
    cached_chain_len: u64,
    cached_at: std::time::Instant,
    chain_len: u64,
    now: std::time::Instant,
) -> bool {
    cached_chain_len == chain_len
        && now.saturating_duration_since(cached_at) < DASHBOARD_PROJECTION_MAX_AGE
}

async fn dashboard_read_model_worker(
    state: SharedState,
    model: DashboardReadModel,
    mut refresh_rx: mpsc::Receiver<DashboardRange>,
) {
    // THE DASHBOARD WAS THE DAEMON'S LOAD. The page polls `/api/dashboard` every 2 s and
    // every poll queued a refresh, and every refresh re-read the chain: the trust derivation
    // window (10,000 outcome rows, plus the governance rows — budget 100,000), a 2,000-row
    // stats window and the range's feed, each row decrypted from SQLCipher and parsed from
    // JSON on the blocking pool, and then re-derived every member's trust from it. Measured
    // 2026-09-17 on CBP: the daemon used 1h53m of CPU over 4h24m (43% of a core) while the
    // operator was approving requests in this page; a fresh daemon with the page closed sat
    // at 0.1%. Benched on a 150,000-row chain of CBP's shape, one refresh read the chain for
    // 1.40–1.70 s — back-to-back, since the next poll was already queued.
    //
    // Now: trust derivations are re-derived only when an event that can change them lands
    // (`derivation_cache`), and the live feed is re-read per range when the chain moves. The
    // in-memory fold still runs on every refresh, so sessions, grants and escalations are
    // never shown stale.
    let mut live: HashMap<DashboardRange, (u64, std::time::Instant, DashboardChainProjection)> =
        HashMap::new();
    // Derive everyone at start, not at the first operator poll.
    model.request_refresh(DashboardRange::Hour);
    while let Some(range) = refresh_rx.recv().await {
        let (cutoff, cap, label) = range.projection();
        // Clone the store handle under the authoritative lock; perform every
        // SQLCipher read after releasing it. The store serializes its own
        // connection and the blocking pool keeps SQLite off Tokio's workers.
        let (chain_store, chain_len) = {
            let s = state.lock().await;
            (s.chain_store.clone(), s.chain_len())
        };
        let now = std::time::Instant::now();
        let cached = live
            .get(&range)
            .filter(|(len, at, _)| live_read_is_current(*len, *at, chain_len, now))
            .map(|(_, _, p)| p.clone());
        let fresh = cached.is_none();
        let derivations_due = chain_store.derivations().has_due();
        let projection = if !fresh && !derivations_due {
            cached.expect("checked above")
        } else {
            let store = chain_store.clone();
            let read = tokio::task::spawn_blocking(move || {
                refresh_derivations(&store);
                cached.unwrap_or_else(|| DashboardChainProjection::read(&store, cap, cutoff))
            })
            .await;
            match read {
                Ok(p) => p,
                Err(error) => {
                    tracing::warn!("dashboard projection worker failed: {error}");
                    model.failed(range);
                    continue;
                }
            }
        };
        if fresh {
            if projection.reusable() {
                live.insert(range, (chain_len, now, projection.clone()));
            } else {
                live.remove(&range);
            }
        }

        let (snapshot, observed_len) =
            fold_dashboard_snapshot(&state, &chain_store, projection, cutoff, label, &|| {}).await;
        // DURABLE READS: the operator is never shown a chain fact an OS crash could take back.
        if let Err(e) = chain_store.durability().wait_durable(observed_len).await {
            tracing::warn!("dashboard snapshot withheld: chain not durable ({e:#})");
            model.failed(range);
            continue;
        }
        model.publish(range, snapshot);
    }
}

/// Fold the in-memory state over a chain projection into a dashboard snapshot, and return the
/// chain length the snapshot reflects (what the worker must wait to be durable).
///
/// The fold registers any grain it had no derivation for — at start, all of them. Those are
/// derived off the lock and the state is folded once more, so no snapshot is published with a
/// member's trust missing. `between_folds` runs just before that second fold (a test seam).
///
/// The length is taken WITH the fold that is published (Codex review 18933, P2: the second
/// fold used to keep the first fold's length, so a scope request or escalation committed
/// during the derivation await was shown while the worker waited only for the older length).
/// It is also raised to the store's read high-water: the projection and the derivations were
/// read on the blocking pool, outside any request scope, and every row they returned lies
/// within the frontier those reads registered there.
async fn fold_dashboard_snapshot(
    state: &SharedState,
    chain_store: &Arc<crate::storage::SqliteChainStore>,
    projection: crate::server::dashboard::DashboardChainProjection,
    cutoff: Option<chrono::DateTime<chrono::Utc>>,
    label: &'static str,
    between_folds: &(dyn Fn() + Sync),
) -> (DashboardSnapshot, u64) {
    let (mut snapshot, mut observed_len) = {
        let s = state.lock().await;
        (s.dashboard_snapshot_from_projection(projection.clone(), cutoff, label), s.chain_len())
    };
    if chain_store.derivations().has_due() {
        let store = chain_store.clone();
        if tokio::task::spawn_blocking(move || refresh_derivations(&store)).await.is_ok() {
            between_folds();
            let s = state.lock().await;
            snapshot = s.dashboard_snapshot_from_projection(projection, cutoff, label);
            observed_len = s.chain_len();
        }
    }
    (snapshot, observed_len.max(chain_store.read_high_water()))
}

// ---- Operator-surface authentication (RWOA clauses W + O) -------------------
// The operator proves presence by SIGNING a server-issued challenge with their
// LCT (strong evidence); the `operator_gate` middleware is the preflight (O) over
// the operator routes. See `server::operator_auth`.

/// `POST /api/operator/challenge` → a fresh single-use nonce for the operator to
/// sign. Unauthenticated by design (this is how auth STARTS); the nonce is
/// unpredictable, single-use, and TTL-bounded, so issuing it grants nothing.
async fn operator_challenge(State(state): State<SharedState>) -> impl IntoResponse {
    let now = super::state::unix_now();
    let mut s = state.lock().await;
    let challenge = s.operator_challenges.issue(now);
    s.operator_challenges
        .gc(now, super::operator_auth::CHALLENGE_TTL_SECS);
    (
        StatusCode::OK,
        Json(serde_json::json!({ "challenge": challenge })),
    )
}

/// `POST /api/operator/session` {lct_id, challenge, signature} → open an operator
/// session on a verified LCT signature. Returns an opaque bearer token for
/// reversible acts; the irreversible tail re-collects fresh signatures per act.
async fn operator_session(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    use super::operator_auth::{
        OperatorProvenance, OperatorSessionProof, SESSION_TRANSCRIPT_DOMAIN,
        operator_session_opened_record,
    };

    let composed = [
        "actor",
        "principal",
        "via_device",
        "office",
        "authority",
        "actor_public_key",
        "device_public_key",
        "actor_signature",
        "device_signature",
    ]
    .iter()
    .any(|field| body.get(field).is_some());
    let proof = if composed {
        let required = |field: &str| {
            body.get(field)
                .and_then(|v| v.as_str())
                .filter(|v| !v.is_empty())
                .map(str::to_string)
        };
        let Some(actor) = required("actor") else {
            return bad_operator_session("composed session is missing actor");
        };
        let Some(principal) = required("principal") else {
            return bad_operator_session("composed session is missing principal");
        };
        let Some(via_device) = required("via_device") else {
            return bad_operator_session("composed session is missing via_device");
        };
        let Some(office) = required("office") else {
            return bad_operator_session("composed session is missing office");
        };
        let Some(authority) = required("authority") else {
            return bad_operator_session("composed session is missing authority");
        };
        let candidate = OperatorProvenance {
            actor,
            principal,
            via_device,
            office,
            authority,
        };
        if let Err(reason) = candidate.validate() {
            return bad_operator_session(reason);
        }
        if body.get("lct_id").and_then(|v| v.as_str()) != Some(candidate.principal.as_str()) {
            return bad_operator_session("lct_id must exactly equal principal");
        }
        if body.get("transcript").and_then(|v| v.as_str()) != Some(SESSION_TRANSCRIPT_DOMAIN) {
            return bad_operator_session("unsupported or missing operator-session transcript");
        }
        let Some(actor_public_key) = required("actor_public_key") else {
            return bad_operator_session("composed session is missing actor_public_key");
        };
        let Some(device_public_key) = required("device_public_key") else {
            return bad_operator_session("composed session is missing device_public_key");
        };
        let Some(actor_signature) = required("actor_signature") else {
            return bad_operator_session("composed session is missing actor_signature");
        };
        let Some(device_signature) = required("device_signature") else {
            return bad_operator_session("composed session is missing device_signature");
        };
        Some((
            candidate,
            actor_public_key,
            device_public_key,
            actor_signature,
            device_signature,
        ))
    } else {
        None
    };
    let (principal, challenge, signature) = (
        proof
            .as_ref()
            .map(|p| p.0.principal.as_str())
            .unwrap_or_else(|| body.get("lct_id").and_then(|v| v.as_str()).unwrap_or("")),
        body.get("challenge").and_then(|v| v.as_str()).unwrap_or(""),
        body.get("signature").and_then(|v| v.as_str()).unwrap_or(""),
    );
    let now = super::state::unix_now();
    let mut s = state.lock().await;
    let law = s.vault.policy().clone();
    let authed = match proof.as_ref() {
        Some((provenance, actor_key, device_key, actor_sig, device_sig)) => {
            super::operator_auth::authenticate_composed_operator(
                &law,
                &mut s.operator_challenges,
                provenance,
                challenge,
                actor_key,
                device_key,
                signature,
                actor_sig,
                device_sig,
                now,
                super::operator_auth::CHALLENGE_TTL_SECS,
            )
            .map(|(lct_id, principal_public_key)| (lct_id, Some(principal_public_key)))
        }
        None => super::operator_auth::authenticate_operator(
            &law,
            &mut s.operator_challenges,
            principal,
            challenge,
            signature,
            now,
            super::operator_auth::CHALLENGE_TTL_SECS,
        )
        .map(|lct_id| (lct_id, None)),
    };
    match authed {
        Some((op, principal_public_key)) => {
            let (token, record, session_ref) = match proof {
                Some((provenance, actor_key, device_key, actor_sig, device_sig)) => {
                    // Authentication above proved every identity named in the tuple.
                    debug_assert_eq!(provenance.principal, op);
                    let session_proof = OperatorSessionProof::new(
                        challenge,
                        &provenance,
                        principal_public_key
                            .as_deref()
                            .expect("composed authentication returns its authorized key"),
                        &actor_key,
                        &device_key,
                        signature,
                        &actor_sig,
                        &device_sig,
                    );
                    let record = operator_session_opened_record(&provenance, &session_proof);
                    let session_ref = Some(provenance.authority.clone());
                    (
                        s.operator_sessions.open(provenance, now),
                        record,
                        session_ref,
                    )
                }
                None => (
                    s.operator_sessions.open(op.clone(), now),
                    serde_json::json!({
                        "operator": op,
                        "evidence": "operator-lct-signature",
                    }),
                    None,
                ),
            };
            let _ = s.append_chain("operator_session_opened", record);
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "token": token,
                    "operator": op,
                    "session_ref": session_ref,
                })),
            )
        }
        None => (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "operator authentication failed" })),
        ),
    }
}

fn bad_operator_session(reason: &str) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": reason })),
    )
}

/// The operator-surface preflight (RWOA O): resolve the request's operator from
/// its session, classify the act's stakes (S), and gate on the gradient (W/V).
/// Reversible acts pass on the session; the irreversible tail escalates (202)
/// pending a law-defined quorum; no session ⇒ 401. Every consequential decision
/// is self-witnessed (A). Reachability alone never admits.
async fn operator_gate(
    State(state): State<SharedState>,
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use super::operator_auth::{AuthzOutcome, Stakes, gate_session_request};

    let method = req.method().as_str().to_string();
    let path = req.uri().path().to_string();
    let stakes = Stakes::classify(&method, &path);

    // Dev-only named override — the explicit unsafe escape hatch, refused in the
    // production profile, and loud + witnessed when used. Never the front door.
    let dev_override = std::env::var("HESTIA_OPERATOR_DEV_TOKEN")
        .ok()
        .filter(|t| !t.is_empty());
    let production = std::env::var("HESTIA_PROFILE")
        .map(|p| p == "production")
        .unwrap_or(false);
    let bearer = req
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_string);

    if let Some(dev) = &dev_override {
        if !production && bearer.as_deref() == Some(dev.as_str()) {
            let now = super::state::unix_now();
            let mut s = state.lock().await;
            eprintln!(
                "[hestia] WARNING: operator dev-override used on {method} {path} (dev-only, unsafe)"
            );
            let _ = s.append_chain(
                "operator_gate",
                serde_json::json!({ "act": format!("{method} {path}"), "verdict": "dev-override",
                    "stakes": stakes.as_str(), "unsafe": true, "at": now }),
            );
            drop(s);
            return next.run(req).await;
        }
    }

    let now = super::state::unix_now();
    let (outcome, operator, provenance) = {
        let s = state.lock().await;
        let law = s.vault.policy();
        let operator = bearer
            .as_deref()
            .and_then(|t| {
                s.operator_sessions
                    .operator(t, now, super::operator_auth::SESSION_TTL_SECS)
            })
            .map(str::to_string);
        let provenance = bearer
            .as_deref()
            .and_then(|t| {
                s.operator_sessions
                    .provenance(t, now, super::operator_auth::SESSION_TTL_SECS)
            })
            .cloned();
        (
            gate_session_request(law, operator.as_deref(), stakes),
            operator,
            provenance,
        )
    };

    // Self-witness the authorization decision (A) for consequential acts (skip the
    // low-stakes read flood).
    let mut gate_entry_hash = None;
    if !matches!(stakes, Stakes::LowReversible) {
        let mut s = state.lock().await;
        // The hash was already computed and then dropped. `policy_edit` — law amendment,
        // the highest-consequence act class here — was one of two chain families out of 39
        // naming no author, because this middleware proves the operator, writes it into its
        // OWN row, and discards it one stack frame from the act (forum 2662/2664/2666).
        gate_entry_hash = s
            .append_chain(
                "operator_gate",
                super::operator_auth::attach_operator_provenance(
                    outcome.evidence_record(&format!("{method} {path}")),
                    provenance.as_ref(),
                ),
            )
            .ok()
            .map(|e| e.hash);
    }

    // Carry the authorization across the one boundary that separates the gate from the act.
    //
    // `gate_entry_hash` is the load-bearing half, not `provenance`. Without it an act row
    // and its authorizing gate row are joinable only by POSITION — they land adjacent —
    // and a positional join is not a reference: nothing in either row commits to the pair,
    // so the join's width is chosen by the reader and concurrent traffic silently breaks
    // it. Measured over the eight most recent `policy_edit` rows on this seat: at strict
    // position-1 the gate row is the neighbour for 5 of 8. The other three are separated by
    // an interleaved `outcome`, a `gate_escalation_opened`, and another `policy_edit`.
    //
    // Inserted for EVERY outcome, not only `Authorized`: the extension is the gate's
    // statement about this request, and an act that somehow runs unauthorized should carry
    // a row saying so rather than a row saying nothing.
    req.extensions_mut()
        .insert(super::operator_auth::GateWitness {
            operator,
            provenance,
            gate_entry_hash,
        });

    match outcome {
        AuthzOutcome::Authorized { .. } => next.run(req).await,
        AuthzOutcome::RequiresQuorum { have, need, .. } => (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({
                "escalate": "irreversible act requires a quorum of operator signatures",
                "have": have, "need": need, "act": format!("{method} {path}")
            })),
        )
            .into_response(),
        AuthzOutcome::Denied { reason, .. } => (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": reason })),
        )
            .into_response(),
    }
}


/// Fixed deployment-supervisor trigger. The browser gets no command, path, unit, label,
/// branch, or ref parameter: it can express exactly one intent, "bring the registered
/// deployment current". Platform mechanics stay data here rather than becoming a shell
/// string assembled from request input.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DeploymentUpdateTrigger {
    program: &'static str,
    args: Vec<String>,
}

fn deployment_update_trigger_for(os: &str, uid: Option<&str>) -> Option<DeploymentUpdateTrigger> {
    match os {
        "linux" => Some(DeploymentUpdateTrigger {
            program: "systemctl",
            // --no-block is load-bearing: hestia-deploy.service is Type=oneshot and the
            // deployment restarts this daemon. Waiting for the oneshot from inside the daemon
            // would make the HTTP request depend on surviving its own restart.
            args: vec![
                "--user".into(),
                "--no-block".into(),
                "start".into(),
                "hestia-deploy.service".into(),
            ],
        }),
        "macos" => uid.filter(|u| !u.is_empty()).map(|u| DeploymentUpdateTrigger {
            program: "launchctl",
            // No -k: if a scheduled deployment is already running, the button must not kill it.
            args: vec![
                "kickstart".into(),
                format!("gui/{u}/com.web4.hestia.deploy"),
            ],
        }),
        _ => None,
    }
}

fn deployment_update_authority(home: &std::path::Path) -> std::result::Result<(std::path::PathBuf, String, Option<String>), String> {
    deployment_update_authority_from(
        std::env::var_os("HESTIA_CURRENT_BUILD_FILE").as_deref().map(std::path::Path::new),
        home,
    )
}

fn deployment_update_authority_from(
    configured: Option<&std::path::Path>,
    home: &std::path::Path,
) -> std::result::Result<(std::path::PathBuf, String, Option<String>), String> {
    let manifest_path = super::dashboard::deployment_authority_path_from(configured, home);
    if let Some(error) = super::dashboard::deployment_authority_file_error(&manifest_path) {
        return Err(format!("deployment update unavailable: {error}"));
    }
    let raw = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("deployment update unavailable: cannot read deployment authority: {e}"))?;
    let manifest: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| format!("deployment update unavailable: deployment authority is invalid JSON: {e}"))?;
    let target = manifest
        .get("build_id")
        .or_else(|| manifest.get("git_version"))
        .or_else(|| manifest.get("commit"))
        .and_then(serde_json::Value::as_str)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| "deployment update unavailable: deployment authority has no build_id".to_string())?;
    if target.chars().any(char::is_control) {
        return Err("deployment update unavailable: deployment build_id contains control characters".into());
    }
    let home = manifest_path
        .parent()
        .ok_or_else(|| "deployment update unavailable: deployment authority has no parent directory".to_string())?;
    // The full commit the installer recorded (#1250): builds are compared by commit, not by the
    // clone-dependent abbreviation in the describe string.
    let head_sha = manifest.get("head_sha").and_then(serde_json::Value::as_str).map(str::to_string);
    Ok((home.to_path_buf(), target.to_string(), head_sha))
}

fn create_deployment_update_request(
    path: &std::path::Path,
    contents: &str,
) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(contents.as_bytes())?;
    file.sync_all()?;
    Ok(())
}

fn write_deployment_update_file(path: &std::path::Path, contents: &str) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, contents)?;
    if let Err(error) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    Ok(())
}

fn active_deployment_update(path: &std::path::Path) -> Option<(String, String)> {
    let raw = std::fs::read_to_string(path).ok()?;
    let fields: Vec<&str> = raw.trim_end().split('\t').collect();
    if fields.len() != 4 || fields[1].is_empty() {
        return None;
    }
    let updated = chrono::DateTime::parse_from_rfc3339(fields[3]).ok()?;
    let age_secs = chrono::Utc::now()
        .signed_duration_since(updated.with_timezone(&chrono::Utc))
        .num_seconds();
    let active = match fields[0] {
        "running" => (0..=60 * 60).contains(&age_secs),
        "requested" | "held" => (0..=420 * 60).contains(&age_secs),
        _ => false,
    };
    active.then(|| (fields[0].to_string(), fields[1].to_string()))
}

fn deployment_trigger_output(trigger: &DeploymentUpdateTrigger) -> std::result::Result<(), String> {
    let output = std::process::Command::new(trigger.program)
        .args(&trigger.args)
        .output()
        .map_err(|e| format!("could not start deployment supervisor: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr: String = String::from_utf8_lossy(&output.stderr)
        .trim()
        .chars()
        .take(512)
        .collect();
    Err(if stderr.is_empty() {
        format!("deployment supervisor trigger exited {}", output.status)
    } else {
        format!("deployment supervisor trigger failed: {stderr}")
    })
}

fn current_operator_context(
    state: &super::state::ServerState,
    headers: &HeaderMap,
    now: u64,
) -> (Option<String>, Option<super::operator_auth::OperatorProvenance>) {
    let bearer = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    let operator = bearer.and_then(|token| {
        state
            .operator_sessions
            .operator(token, now, super::operator_auth::SESSION_TTL_SECS)
            .map(str::to_string)
    });
    let provenance = bearer.and_then(|token| {
        state
            .operator_sessions
            .provenance(token, now, super::operator_auth::SESSION_TTL_SECS)
            .cloned()
    });
    (operator, provenance)
}

/// `POST /api/operator/deployment/update` - request the already-installed deployment
/// supervisor to bring this registered deployment current.
///
/// This endpoint never performs the deployment transaction itself. It publishes a bounded
/// request/status record, triggers the existing systemd/launchd supervisor, and returns before
/// the supervisor can restart the daemon. The deployment script owns sync/build/install,
/// preflight, lock/hold behavior, hook postconditions, and rollback exactly as it does on timer.
async fn operator_deployment_update(
    State(state): State<SharedState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let request_id = uuid::Uuid::new_v4().to_string();
    let now = super::state::unix_now();
    let (operator, provenance, server_home) = {
        let s = state.lock().await;
        let (operator, provenance) = current_operator_context(&s, &headers, now);
        (operator, provenance, s.home.clone())
    };

    let (home, authority_build, authority_head_sha) = match deployment_update_authority(&server_home) {
        Ok(value) => value,
        Err(error) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({
                    "status": "update_unavailable",
                    "error": error,
                })),
            );
        }
    };

    // A box that is current against its OWN manifest can still be behind origin/main: the
    // daemon never fetches, so only the supervisor knows. With the timer off, this request is
    // the box's only way to find out, so it is not short-circuited here ("check for updates").
    // The supervisor syncs, compares, and logs CURRENT without building when nothing moved.
    let locally_current = crate::server::dashboard::same_deployed_build(
        &authority_build,
        authority_head_sha.as_deref(),
        env!("HESTIA_GIT_VERSION"),
    );

    // Refuse before witnessing or publishing anything when there is no supervisor to start:
    // the trigger could only fail, and the old failure text named no remedy (#791).
    if !super::dashboard::deploy_supervisor_installed() {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "status": "update_unavailable",
                "error": super::dashboard::DEPLOY_SUPERVISOR_MISSING,
            })),
        );
    }

    let request_path = home.join("deploy-update.request");
    let status_path = home.join("deploy-status.tsv");
    if let Some((status, existing_id)) = active_deployment_update(&status_path) {
        return (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({
                "status": status,
                "request_id": existing_id,
                "message": "a deployment update request is already active",
            })),
        );
    }

    let uid = if std::env::consts::OS == "macos" {
        match std::process::Command::new("id").arg("-u").output() {
            Ok(output) if output.status.success() => {
                Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
            }
            Ok(output) => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(serde_json::json!({
                        "status": "update_unavailable",
                        "error": format!("cannot resolve launchd uid: {}", output.status),
                    })),
                );
            }
            Err(error) => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(serde_json::json!({
                        "status": "update_unavailable",
                        "error": format!("cannot resolve launchd uid: {error}"),
                    })),
                );
            }
        }
    } else {
        None
    };
    let Some(trigger) = deployment_update_trigger_for(std::env::consts::OS, uid.as_deref()) else {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(serde_json::json!({
                "status": "update_unavailable",
                "error": format!("no deployment supervisor trigger for {}", std::env::consts::OS),
            })),
        );
    };

    // SELF-WITNESS BEFORE SIDE EFFECT. The operator middleware witnesses authorization, but
    // this record binds the specific request id + deployment evidence. If the chain cannot
    // accept it, there is no supervisor request file and therefore no deployment act.
    {
        let mut s = state.lock().await;
        let record = super::operator_auth::attach_operator_provenance(
            serde_json::json!({
                "request_id": request_id,
                "operator": operator,
                "running_build": env!("HESTIA_GIT_VERSION"),
                "authority_build": authority_build,
                "platform": std::env::consts::OS,
                "mechanism": "registered-deployment-supervisor",
                "locally_current": locally_current,
            }),
            provenance.as_ref(),
        );
        if let Err(error) = s.append_chain("deployment_update_request_intent", record) {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({
                    "status": "failed",
                    "error": format!("cannot witness deployment update request: {error}"),
                })),
            );
        }
    }

    let requested_at = chrono::Utc::now().to_rfc3339();
    let request_record = format!("{request_id}\n");
    let status_record = format!("requested\t{request_id}\t\t{requested_at}\n");
    match create_deployment_update_request(&request_path, &request_record) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return (
                StatusCode::ACCEPTED,
                Json(serde_json::json!({
                    "status": "requested",
                    "message": "another deployment update request is already queued",
                })),
            );
        }
        Err(error) => {
            let mut s = state.lock().await;
            let _ = s.append_chain(
                "deployment_update_publish_failed",
                super::operator_auth::attach_operator_provenance(
                    serde_json::json!({
                        "request_id": request_id,
                        "operator": operator,
                        "outcome": "not-published",
                        "error": error.to_string(),
                    }),
                    provenance.as_ref(),
                ),
            );
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({
                    "status": "update_unavailable",
                    "error": format!("cannot publish deployment update request: {error}"),
                })),
            );
        }
    }
    if let Err(error) = write_deployment_update_file(&status_path, &status_record) {
        let _ = std::fs::remove_file(&request_path);
        let mut s = state.lock().await;
        let _ = s.append_chain(
            "deployment_update_publish_failed",
            super::operator_auth::attach_operator_provenance(
                serde_json::json!({
                    "request_id": request_id,
                    "operator": operator,
                    "outcome": "not-published",
                    "error": error.to_string(),
                }),
                provenance.as_ref(),
            ),
        );
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "status": "failed",
                "error": format!("cannot publish deployment update status: {error}"),
            })),
        );
    }

    let trigger_for_run = trigger.clone();
    let result = tokio::task::spawn_blocking(move || deployment_trigger_output(&trigger_for_run)).await;
    let trigger_result = match result {
        Ok(result) => result,
        Err(error) => Err(format!("deployment supervisor trigger task failed: {error}")),
    };

    match trigger_result {
        Ok(()) => {
            let mut s = state.lock().await;
            let record = super::operator_auth::attach_operator_provenance(
                serde_json::json!({
                    "request_id": request_id,
                    "operator": operator,
                    "running_build": env!("HESTIA_GIT_VERSION"),
                    "authority_build": authority_build,
                    "platform": std::env::consts::OS,
                    "trigger_program": trigger.program,
                    "trigger_args": trigger.args,
                    "outcome": "requested",
                }),
                provenance.as_ref(),
            );
            let _ = s.append_chain("deployment_update_triggered", record);
            (
                StatusCode::ACCEPTED,
                Json(serde_json::json!({
                    "status": "requested",
                    "request_id": request_id,
                    "authority_build": authority_build,
                    "message": "deployment supervisor accepted the update request",
                })),
            )
        }
        Err(error) => {
            let _ = std::fs::remove_file(&request_path);
            let failed_at = chrono::Utc::now().to_rfc3339();
            let _ = write_deployment_update_file(
                &status_path,
                &format!("failed\t{request_id}\t\t{failed_at}\n"),
            );
            let mut s = state.lock().await;
            let record = super::operator_auth::attach_operator_provenance(
                serde_json::json!({
                    "request_id": request_id,
                    "operator": operator,
                    "running_build": env!("HESTIA_GIT_VERSION"),
                    "authority_build": authority_build,
                    "platform": std::env::consts::OS,
                    "outcome": "trigger-failed",
                    "error": error,
                }),
                provenance.as_ref(),
            );
            let _ = s.append_chain("deployment_update_trigger_failed", record);
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({
                    "status": "failed",
                    "request_id": request_id,
                    "error": error,
                })),
            )
        }
    }
}

/// Fixed check trigger: start the check-only unit, never the deploy. Linux user systemd only;
/// elsewhere there is no check unit, so the dashboard has only the update button.
fn deployment_check_trigger_for(os: &str) -> Option<DeploymentUpdateTrigger> {
    (os == "linux").then(|| DeploymentUpdateTrigger {
        program: "systemctl",
        // --no-block: answer the browser now; the dashboard poll shows the verdict.
        args: vec![
            "--user".into(),
            "--no-block".into(),
            "start".into(),
            "hestia-deploy-check.service".into(),
        ],
    })
}

/// Whether a deploy-check.tsv line is a check still in flight (requested or checking, recent).
fn deployment_check_in_flight(raw: &str) -> bool {
    super::dashboard::deploy_check_in(raw, env!("HESTIA_GIT_VERSION"), chrono::Utc::now())
        .is_some_and(|c| c.state == "requested" || c.state == "checking")
}

/// `POST /api/operator/deployment/check` - ask whether an update is available, and nothing
/// else (operator, tl-dell 2026-10-21: "check for update means ONLY to check").
///
/// Starts hestia-deploy-check.service (`hestia-deploy --check`): sync the deploy checkout,
/// compare it with the running build, write the verdict to deploy-check.tsv. No build, no
/// install, no restart; installing stays with `/deployment/update`. The browser sends no body.
async fn operator_deployment_check(
    State(state): State<SharedState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let now = super::state::unix_now();
    let (operator, provenance, server_home) = {
        let s = state.lock().await;
        let (operator, provenance) = current_operator_context(&s, &headers, now);
        (operator, provenance, s.home.clone())
    };
    let home = match deployment_update_authority(&server_home) {
        Ok((home, _, _)) => home,
        Err(error) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({ "status": "check_unavailable", "error": error })),
            );
        }
    };
    // Refuse before witnessing or writing anything when there is no check unit to start.
    let Some(trigger) = deployment_check_trigger_for(std::env::consts::OS)
        .filter(|_| super::dashboard::deploy_check_installed())
    else {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "status": "check_unavailable",
                "error": "the update-check unit (hestia-deploy-check) is not installed on this box; \
                          the next update installs it, or re-run deploy/fleet/install.sh",
            })),
        );
    };
    let result_path = home.join("deploy-check.tsv");
    if std::fs::read_to_string(&result_path).is_ok_and(|raw| deployment_check_in_flight(&raw)) {
        return (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({ "status": "checking", "message": "a check is already running" })),
        );
    }

    // Witnessed before the side effect, as the update request is: no record, no check.
    {
        let mut s = state.lock().await;
        let record = super::operator_auth::attach_operator_provenance(
            serde_json::json!({
                "operator": operator,
                "running_build": env!("HESTIA_GIT_VERSION"),
                "platform": std::env::consts::OS,
                "mechanism": "hestia-deploy --check (no build, no install, no restart)",
            }),
            provenance.as_ref(),
        );
        if let Err(error) = s.append_chain("deployment_check_requested", record) {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({
                    "status": "failed",
                    "error": format!("cannot witness the update check request: {error}"),
                })),
            );
        }
    }

    // "requested" first, so the dashboard shows "checking…" on its next poll instead of the
    // previous verdict; the supervisor overwrites it with its own.
    let stamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let _ = write_deployment_update_file(
        &result_path,
        &format!("requested\t{stamp}\t{}\t\n", env!("HESTIA_GIT_VERSION")),
    );
    let trigger_for_run = trigger.clone();
    let outcome = match tokio::task::spawn_blocking(move || deployment_trigger_output(&trigger_for_run)).await {
        Ok(result) => result,
        Err(error) => Err(format!("update check trigger task failed: {error}")),
    };
    let mut s = state.lock().await;
    match outcome {
        Ok(()) => {
            let witnessed = s
                .append_chain(
                    "deployment_check_triggered",
                    super::operator_auth::attach_operator_provenance(
                        serde_json::json!({
                            "operator": operator,
                            "trigger_program": trigger.program,
                            "trigger_args": trigger.args,
                            "outcome": "requested",
                        }),
                        provenance.as_ref(),
                    ),
                )
                .is_ok();
            (
                StatusCode::ACCEPTED,
                Json(serde_json::json!({
                    "status": "requested",
                    "witnessed": witnessed,
                    "message": "checking origin/main for an update; nothing will be installed",
                })),
            )
        }
        Err(error) => {
            let stamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            let _ = write_deployment_update_file(
                &result_path,
                &format!("failed\t{stamp}\t{}\t\n", env!("HESTIA_GIT_VERSION")),
            );
            let witnessed = s
                .append_chain(
                    "deployment_check_trigger_failed",
                    super::operator_auth::attach_operator_provenance(
                        serde_json::json!({ "operator": operator, "outcome": "trigger-failed", "error": error }),
                        provenance.as_ref(),
                    ),
                )
                .is_ok();
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({ "status": "failed", "witnessed": witnessed, "error": error })),
            )
        }
    }
}

/// Body of `POST /api/operator/deployment/auto-update`: on or off, nothing else. No unit,
/// path or schedule is taken from the browser.
#[derive(serde::Deserialize)]
struct AutoUpdateToggle {
    enabled: bool,
}

/// Fixed timer toggle. `--now` makes enabled and active move together, so what the dashboard
/// reads from the unit files (`auto_update_state`) is also what is scheduled.
fn auto_update_trigger_for(os: &str, enabled: bool) -> Option<DeploymentUpdateTrigger> {
    match os {
        "linux" => Some(DeploymentUpdateTrigger {
            program: "systemctl",
            args: vec![
                "--user".into(),
                if enabled { "enable" } else { "disable" }.into(),
                "--now".into(),
                "hestia-deploy.timer".into(),
            ],
        }),
        _ => None,
    }
}

/// `POST /api/operator/deployment/auto-update` - switch scheduled deploys (hestia-deploy.timer)
/// on or off. The update button is unaffected: with the timer off the box still updates, but
/// only when the operator asks.
///
/// Turning it ON can start a deploy straight away: the timer is `Persistent=true`, so a missed
/// fire time runs as soon as it is armed. The dashboard says so before it asks.
async fn operator_deployment_auto_update(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Json(toggle): Json<AutoUpdateToggle>,
) -> impl IntoResponse {
    let now = super::state::unix_now();
    let (operator, provenance) = {
        let s = state.lock().await;
        current_operator_context(&s, &headers, now)
    };
    let Some(unit_dir) = super::dashboard::auto_update_unit_dir() else {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(serde_json::json!({
                "status": "unavailable",
                "error": format!("no auto-update toggle for {}", std::env::consts::OS),
            })),
        );
    };
    let Some(trigger) = auto_update_trigger_for(std::env::consts::OS, toggle.enabled) else {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(serde_json::json!({
                "status": "unavailable",
                "error": format!("no auto-update toggle for {}", std::env::consts::OS),
            })),
        );
    };
    let (code, body) = toggle_auto_update(
        &state,
        operator,
        provenance,
        toggle.enabled,
        &unit_dir,
        trigger,
        deployment_trigger_output,
    )
    .await;
    (code, Json(body))
}

/// One auto-update change at a time. Two opposing clicks (two tabs, a double click) would
/// otherwise both read the same `before`, both witness an intent against it and race their
/// systemctl calls, leaving a chain whose before/after pairs describe no real sequence.
static AUTO_UPDATE_TOGGLE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The toggle itself, with the unit directory and the systemctl runner passed in so tests can
/// drive it without a real user systemd. Holds [`AUTO_UPDATE_TOGGLE`] from the first read of the
/// timer state to the outcome record.
async fn toggle_auto_update<F>(
    state: &SharedState,
    operator: Option<String>,
    provenance: Option<super::operator_auth::OperatorProvenance>,
    enabled: bool,
    unit_dir: &std::path::Path,
    trigger: DeploymentUpdateTrigger,
    run: F,
) -> (StatusCode, serde_json::Value)
where
    F: FnOnce(&DeploymentUpdateTrigger) -> std::result::Result<(), String> + Send + 'static,
{
    let _one_at_a_time = AUTO_UPDATE_TOGGLE.lock().await;
    let before = super::dashboard::auto_update_state_in(unit_dir);
    let wanted = if enabled { "on" } else { "off" };
    if before == "absent" {
        return (
            StatusCode::CONFLICT,
            serde_json::json!({
                "status": "absent",
                "error": "hestia-deploy.timer is not installed on this box; see deploy/from-main/README.md",
            }),
        );
    }
    if before == wanted {
        return (
            StatusCode::OK,
            serde_json::json!({ "status": wanted, "message": format!("auto-update is already {wanted}") }),
        );
    }

    // SELF-WITNESS BEFORE SIDE EFFECT, as for the update request: no chain record, no toggle.
    {
        let s = state.lock().await;
        let record = super::operator_auth::attach_operator_provenance(
            serde_json::json!({
                "operator": operator,
                "before": before,
                "requested": wanted,
                "platform": std::env::consts::OS,
                "trigger_program": trigger.program,
                "trigger_args": trigger.args,
            }),
            provenance.as_ref(),
        );
        if let Err(error) = s.append_chain("deployment_auto_update_intent", record) {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                serde_json::json!({
                    "status": "failed",
                    "error": format!("cannot witness auto-update change: {error}"),
                }),
            );
        }
    }

    let trigger_for_run = trigger.clone();
    let trigger_result = match tokio::task::spawn_blocking(move || run(&trigger_for_run)).await {
        Ok(result) => result,
        Err(error) => Err(format!("auto-update toggle task failed: {error}")),
    };
    let after = super::dashboard::auto_update_state_in(unit_dir);
    let outcome = auto_update_outcome(wanted, after, &trigger_result);
    let witness = {
        let s = state.lock().await;
        let record = super::operator_auth::attach_operator_provenance(
            serde_json::json!({
                "operator": operator,
                "before": before,
                "requested": wanted,
                "after": after,
                "outcome": outcome,
                "error": trigger_result.as_ref().err(),
            }),
            provenance.as_ref(),
        );
        s.append_chain("deployment_auto_update_changed", record)
            .map(|_| ())
            .map_err(|error| error.to_string())
    };
    auto_update_reply(wanted, after, outcome, &trigger_result, witness)
}

/// How a toggle ended, judged by the unit files afterwards, not by systemctl's exit alone:
/// `changed` (asked for and now in force), `not-applied` (systemctl said yes but the timer
/// still reads otherwise) or `trigger-failed`.
fn auto_update_outcome(
    wanted: &str,
    after: &str,
    trigger: &std::result::Result<(), String>,
) -> &'static str {
    match trigger {
        Err(_) => "trigger-failed",
        Ok(()) if after == wanted => "changed",
        Ok(()) => "not-applied",
    }
}

/// The caller's answer. A change that took effect but whose outcome record did not land is
/// still an error, and it says the change happened: the operator must not retry a toggle that
/// already took, and must know the chain is one record short.
fn auto_update_reply(
    wanted: &str,
    after: &str,
    outcome: &str,
    trigger: &std::result::Result<(), String>,
    witness: std::result::Result<(), String>,
) -> (StatusCode, serde_json::Value) {
    let witness_error = witness.err().map(|e| format!("the outcome record was not written: {e}"));
    let (code, error) = match (outcome, trigger) {
        ("changed", _) => match &witness_error {
            None => (StatusCode::OK, None),
            Some(w) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Some(format!("auto-update is now {after}, but {w}")),
            ),
        },
        ("not-applied", _) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Some(format!(
                "systemctl reported success but the timer reads {after}, not {wanted}{}",
                witness_error.as_ref().map(|w| format!("; {w}")).unwrap_or_default()
            )),
        ),
        (_, Err(e)) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Some(format!(
                "{e}{}",
                witness_error.as_ref().map(|w| format!("; {w}")).unwrap_or_default()
            )),
        ),
        (_, Ok(())) => (StatusCode::INTERNAL_SERVER_ERROR, Some(format!("unexpected outcome {outcome}"))),
    };
    let mut body = serde_json::json!({
        "status": after,
        "requested": wanted,
        "outcome": outcome,
        "witnessed": witness_error.is_none(),
    });
    if let Some(e) = error {
        body["error"] = e.into();
    }
    (code, body)
}

#[cfg(test)]
mod deployment_update_tests {
    use super::*;

    #[test]
    fn linux_trigger_is_fixed_and_nonblocking() {
        let trigger = deployment_update_trigger_for("linux", None).unwrap();
        assert_eq!(trigger.program, "systemctl");
        assert_eq!(
            trigger.args,
            ["--user", "--no-block", "start", "hestia-deploy.service"]
        );
    }

    #[test]
    fn auto_update_toggle_is_fixed_on_linux_and_absent_elsewhere() {
        let on = auto_update_trigger_for("linux", true).unwrap();
        assert_eq!(on.program, "systemctl");
        assert_eq!(on.args, ["--user", "enable", "--now", "hestia-deploy.timer"]);
        let off = auto_update_trigger_for("linux", false).unwrap();
        assert_eq!(off.args, ["--user", "disable", "--now", "hestia-deploy.timer"]);
        assert!(auto_update_trigger_for("macos", true).is_none());
        assert!(auto_update_trigger_for("windows", false).is_none());
    }

    #[test]
    fn deployment_check_starts_the_check_unit_and_never_the_deploy() {
        let t = deployment_check_trigger_for("linux").unwrap();
        assert_eq!(t.program, "systemctl");
        assert_eq!(t.args, ["--user", "--no-block", "start", "hestia-deploy-check.service"]);
        assert!(!t.args.iter().any(|a| a == "hestia-deploy.service"));
        assert!(deployment_check_trigger_for("macos").is_none());
        assert!(deployment_check_trigger_for("windows").is_none());
    }

    #[test]
    fn deployment_check_in_flight_only_while_requested_or_checking() {
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        assert!(deployment_check_in_flight(&format!("requested\t{now}\t\t\n")));
        assert!(deployment_check_in_flight(&format!("checking\t{now}\t\t\n")));
        assert!(!deployment_check_in_flight(&format!("available\t{now}\t\tv9\n")));
        assert!(!deployment_check_in_flight(&format!("failed\t{now}\t\t\n")));
        assert!(!deployment_check_in_flight("checking\t2020-01-01T00:00:00Z\t\t\n"));
    }

    #[test]
    fn auto_update_reply_reports_what_happened_not_what_was_asked() {
        let ok: std::result::Result<(), String> = Ok(());
        let failed: std::result::Result<(), String> = Err("systemctl exited 1".into());
        // Asked, done, witnessed.
        let (code, body) = auto_update_reply("on", "on", auto_update_outcome("on", "on", &ok), &ok, Ok(()));
        assert_eq!(code, StatusCode::OK);
        assert_eq!((body["outcome"].as_str(), body["witnessed"].as_bool()), (Some("changed"), Some(true)));
        assert!(body.get("error").is_none());
        // Done but the outcome record failed: an error that says the change took.
        let (code, body) = auto_update_reply("on", "on", "changed", &ok, Err("chain poisoned".into()));
        assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body["witnessed"], false);
        let e = body["error"].as_str().unwrap();
        assert!(e.contains("auto-update is now on") && e.contains("chain poisoned"), "{e}");
        // systemctl exit 0, timer unchanged: not reported as success.
        assert_eq!(auto_update_outcome("off", "on", &ok), "not-applied");
        let (code, body) = auto_update_reply("off", "on", "not-applied", &ok, Ok(()));
        assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body["status"], "on");
        assert!(body["error"].as_str().unwrap().contains("reads on, not off"));
        // Trigger failed, and the record of that failed too: both named.
        let (code, body) = auto_update_reply("on", "off", "trigger-failed", &failed, Err("disk full".into()));
        assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
        let e = body["error"].as_str().unwrap();
        assert!(e.contains("systemctl exited 1") && e.contains("disk full"), "{e}");
    }

    async fn toggle_test_state() -> (tempfile::TempDir, SharedState) {
        let dir = tempfile::TempDir::new().unwrap();
        let vault = crate::vault::Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        let state = crate::server::build_state(vault, dir.path(), "p").unwrap();
        (dir, state)
    }

    /// A stand-in for `systemctl --user enable|disable --now`: moves the timers.target.wants
    /// link the dashboard reads, after a pause so concurrent toggles would overlap.
    fn fake_systemctl(
        unit_dir: std::path::PathBuf,
        apply: bool,
    ) -> impl FnOnce(&DeploymentUpdateTrigger) -> std::result::Result<(), String> + Send + 'static {
        move |t| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            if apply {
                let wants = unit_dir.join("timers.target.wants");
                std::fs::create_dir_all(&wants).unwrap();
                let link = wants.join("hestia-deploy.timer");
                if t.args.iter().any(|a| a == "enable") {
                    std::fs::write(&link, "").unwrap();
                } else {
                    let _ = std::fs::remove_file(&link);
                }
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn auto_update_toggle_reports_a_change_systemctl_did_not_make() {
        let (dir, state) = toggle_test_state().await;
        let units = dir.path().join("units");
        std::fs::create_dir_all(&units).unwrap();
        std::fs::write(units.join("hestia-deploy.timer"), "[Timer]\n").unwrap();
        let trigger = auto_update_trigger_for("linux", true).unwrap();
        let (code, body) = toggle_auto_update(
            &state, Some("op".into()), None, true, &units, trigger, fake_systemctl(units.clone(), false),
        )
        .await;
        assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert_eq!(body["outcome"], "not-applied");
        let s = state.lock().await;
        let changed = s
            .recent_chain(50)
            .into_iter()
            .find(|e| e.event_type == "deployment_auto_update_changed")
            .expect("outcome record");
        assert_eq!(changed.event_data["outcome"], "not-applied");
        assert_eq!(changed.event_data["after"], "off");
    }

    #[tokio::test]
    async fn opposing_auto_update_toggles_are_serialized() {
        let (dir, state) = toggle_test_state().await;
        let units = dir.path().join("units");
        std::fs::create_dir_all(&units).unwrap();
        std::fs::write(units.join("hestia-deploy.timer"), "[Timer]\n").unwrap();
        let on = {
            let (state, units) = (state.clone(), units.clone());
            tokio::spawn(async move {
                let t = auto_update_trigger_for("linux", true).unwrap();
                toggle_auto_update(&state, Some("a".into()), None, true, &units, t, fake_systemctl(units.clone(), true)).await
            })
        };
        let off = {
            let (state, units) = (state.clone(), units.clone());
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                let t = auto_update_trigger_for("linux", false).unwrap();
                toggle_auto_update(&state, Some("b".into()), None, false, &units, t, fake_systemctl(units.clone(), true)).await
            })
        };
        let (on, off) = (on.await.unwrap(), off.await.unwrap());
        assert_eq!(on.0, StatusCode::OK, "{}", on.1);
        assert_eq!(off.0, StatusCode::OK, "{}", off.1);
        assert_eq!(super::super::dashboard::auto_update_state_in(&units), "off");
        // Chain order: each intent is followed by its own outcome, and the second toggle's
        // `before` is the first one's `after`.
        let s = state.lock().await;
        let mut recs: Vec<_> = s
            .recent_chain(200)
            .into_iter()
            .filter(|e| e.event_type.starts_with("deployment_auto_update_"))
            .collect();
        recs.sort_by_key(|e| e.chain_position);
        let kinds: Vec<_> = recs.iter().map(|e| e.event_type.as_str()).collect();
        assert_eq!(
            kinds,
            [
                "deployment_auto_update_intent",
                "deployment_auto_update_changed",
                "deployment_auto_update_intent",
                "deployment_auto_update_changed"
            ]
        );
        assert_eq!(recs[1].event_data["after"], "on");
        assert_eq!(recs[2].event_data["before"], "on");
        assert_eq!(recs[3].event_data["after"], "off");
    }

    #[test]
    fn macos_trigger_is_fixed_to_the_registered_launchd_label() {
        let trigger = deployment_update_trigger_for("macos", Some("501")).unwrap();
        assert_eq!(trigger.program, "launchctl");
        assert_eq!(trigger.args, ["kickstart", "gui/501/com.web4.hestia.deploy"]);
    }

    #[test]
    fn unsupported_platform_has_no_shell_fallback() {
        assert_eq!(deployment_update_trigger_for("windows", None), None);
    }

    #[cfg(unix)]
    #[test]
    fn deployment_update_authority_is_fail_visible_and_home_exact() {
        let dir = tempfile::tempdir().unwrap();
        let server_home = dir.path().join("server");
        let install_home = dir.path().join("install");
        std::fs::create_dir_all(&server_home).unwrap();
        std::fs::create_dir_all(&install_home).unwrap();
        let running = env!("HESTIA_GIT_VERSION");
        std::fs::write(server_home.join("current-build.json"), r#"{"build_id":"wrong-home-build"}"#).unwrap();
        let install_manifest = install_home.join("current-build.json");
        std::fs::write(&install_manifest, format!(r#"{{"build_id":"{running}"}}"#)).unwrap();

        let (home, build, _) = deployment_update_authority_from(None, &server_home).unwrap();
        assert_eq!(home, server_home);
        assert_eq!(build, "wrong-home-build");
        assert!(!crate::server::dashboard::same_deployed_build(&build, None, running));
        let (home, build, _) = deployment_update_authority_from(Some(&install_manifest), &server_home).unwrap();
        assert_eq!(home, install_home);
        assert_eq!(build, running);
        assert!(crate::server::dashboard::same_deployed_build(&build, None, running));

        for partial in ["\x7b", "{}"] {
            std::fs::write(&install_manifest, partial).unwrap();
            assert!(deployment_update_authority_from(Some(&install_manifest), &server_home).is_err());
        }
        let linked_home = dir.path().join("linked");
        std::fs::create_dir_all(&linked_home).unwrap();
        let linked_manifest = linked_home.join("current-build.json");
        std::os::unix::fs::symlink(&install_manifest, &linked_manifest).unwrap();
        let error = deployment_update_authority_from(None, &linked_home).unwrap_err();
        assert!(error.contains("symlink"), "{error}");
        assert!(!linked_home.join("deploy-update.request").exists(),
                "invalid authority must not create an update request");
    }

    #[test]
    fn deployment_update_request_file_is_exclusive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("deploy-update.request");
        create_deployment_update_request(&path, "first\n").unwrap();
        let second = create_deployment_update_request(&path, "second\n")
            .expect_err("a second request must not overwrite the queued request id");
        assert_eq!(second.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(path).unwrap(), "first\n");
    }

    #[test]
    fn active_update_status_rejects_expired_and_future_timestamps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("deploy-status.tsv");
        let now = chrono::Utc::now();
        std::fs::write(&path, format!("running\treq-now\ttarget\t{}\n", now.to_rfc3339())).unwrap();
        assert_eq!(active_deployment_update(&path), Some(("running".into(), "req-now".into())));
        std::fs::write(&path, format!("running\treq-old\ttarget\t{}\n", (now - chrono::Duration::minutes(61)).to_rfc3339())).unwrap();
        assert_eq!(active_deployment_update(&path), None);
        std::fs::write(&path, format!("running\treq-future\ttarget\t{}\n", (now + chrono::Duration::seconds(30)).to_rfc3339())).unwrap();
        assert_eq!(active_deployment_update(&path), None);
    }
}

pub async fn serve(state: SharedState, bind: &str) -> Result<()> {
    serve_with_callback(state, bind, None).await
}

pub async fn serve_with_callback(
    state: SharedState,
    bind: &str,
    callback_keypair: Option<web4_core::crypto::KeyPair>,
) -> Result<()> {
    serve_with_options(state, bind, callback_keypair, None).await
}

/// The MCP StreamableHttp service mounted at `/mcp`, on every listener.
pub(crate) fn mcp_service(
    state: SharedState,
) -> StreamableHttpService<HestiaServer, LocalSessionManager> {
    let server = HestiaServer::new(state);

    let mut config = StreamableHttpServerConfig::default();
    config.sse_keep_alive = Some(Duration::from_secs(15));
    config.stateful_mode = true;
    config.json_response = true;

    StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::new(LocalSessionManager::default()),
        config,
    )
}

/// As [`serve_with_callback`], plus an optional unix-socket listener serving the SAME app, whose
/// requests carry the caller's kernel uid (S2a.0, [`super::peer_cred`]). Each listener stamps
/// its own [`super::peer_cred::Transport`] marker on the requests it accepts.
pub async fn serve_with_options(
    state: SharedState,
    bind: &str,
    callback_keypair: Option<web4_core::crypto::KeyPair>,
    unix_socket: Option<std::path::PathBuf>,
) -> Result<()> {
    super::api_version::mark_process_started();
    let addr: SocketAddr = bind
        .parse()
        .with_context(|| format!("parsing bind address '{}'", bind))?;
    // The dry-run reuse lookup returns an existing daemon session id. Without caller
    // ownership proof (#824), it must not become an oracle on a non-loopback listener.
    state.lock().await.allow_connect_dry_run = addr.ip().is_loopback();

    // Bounded operator bootstrap (RWOA genesis window): on a fresh vault this
    // mints the first operator so the gated surface isn't a permanent lockout;
    // it no-ops (window shut) once an operator exists.
    if let Err(e) = state.lock().await.bootstrap_operator_if_genesis() {
        tracing::warn!("operator bootstrap failed: {e}");
    }

    let service = mcp_service(state.clone());

    // One producer, any number of browser/TUI readers. Seed the default view
    // before the listener accepts traffic; callers receive an honest 503 while
    // the first projection warms rather than falling back to a synchronous read.
    let (dashboard_model, dashboard_refresh_rx) = DashboardReadModel::new();
    dashboard_model.request_refresh(DashboardRange::Hour);
    tokio::spawn(dashboard_read_model_worker(
        state.clone(),
        dashboard_model.clone(),
        dashboard_refresh_rx,
    ));

    // The OPERATOR DATA surface (/api/*): every route behind the operator_gate
    // preflight (RWOA O). route_layer applies only to these routes, not fallbacks.
    // NB: the dashboard HTML shell `GET /` is served UNAUTHENTICATED below — it
    // carries no data (only the app skeleton + the sign-in JS), and it must load
    // for the operator to sign in at all. All *data* lives behind the gate.
    let operator_surface = axum::Router::new()
        .route("/api/dashboard", get(dashboard_json))
        .route("/api/hub/status", get(super::hub_tab::hub_status))
        .route(
            "/api/hub/urls",
            get(super::hub_tab::hub_urls_list)
                .post(super::hub_tab::hub_urls_add)
                .delete(super::hub_tab::hub_urls_remove),
        )
        .route(
            "/api/hub/urls/active",
            axum::routing::put(super::hub_tab::hub_urls_set_active),
        )
        .route("/api/hub/join", post(super::hub_tab::hub_join))
        .route("/api/hub/memberships", get(super::hub_tab::hub_memberships))
        .route("/api/hub/withdraw", post(super::hub_tab::hub_withdraw))
        .route("/api/hub/topics", get(super::hub_tab::hub_topics))
        .route("/api/hub/topic", post(super::hub_tab::hub_topic_create))
        .route("/api/hub/post", post(super::hub_tab::hub_post))
        .route("/api/trust/derivation", get(trust_derivation_json))
        .route("/api/trust/graph", get(trust_graph_turtle))
        .route("/api/operator/adjudicate", post(operator_adjudicate))
        .route(
            "/api/operator/deployment/update",
            post(operator_deployment_update),
        )
        .route(
            "/api/operator/deployment/auto-update",
            post(operator_deployment_auto_update),
        )
        .route(
            "/api/operator/deployment/check",
            post(operator_deployment_check),
        )
        .route(
            "/api/operator/gate-escalation",
            post(operator_gate_escalation),
        )
        .route("/api/operator/alias", post(operator_alias))
        .route("/api/operator/amnesty", post(operator_amnesty))
        .route("/api/failures", get(failures_json))
        .route("/api/vault", get(vault_list).post(vault_add))
        .route("/api/vault/:name", delete(vault_delete))
        .route("/api/policy", get(policy_get))
        // Per-member grants. Behind the operator gate like every other /api route, and
        // DELIBERATELY absent from the MCP tool list: an agent must not be able to change its
        // own policy or another agent's, so the only way in is a challenge-signed operator
        // session. `no_mcp_tool_can_set_an_operator_grant` asserts that rather than trusting
        // that nobody adds the tool later.
        .route("/api/policy/instance", post(policy_set_instance_grant))
        .route(
            "/api/policy/instance/:plugin_id/:role",
            delete(policy_revoke_instance_grant),
        )
        // Scope requests. The member half is MCP (`hestia_request_scope`); the deciding half is
        // here, behind the operator gate, for the same reason the grant above is: a member that
        // could answer its own ask would be holding both halves of the control.
        .route("/api/scope/requests", get(scope_list_requests))
        .route("/api/scope/decide", post(scope_decide))
        // The durable channel's revoke verb (Sprint F R1). Same wall, same reasoning: a
        // member that could revoke — or, worse, could NOT be revoked — would hold the
        // control.
        .route("/api/scope/standing/revoke", post(scope_standing_revoke))
        .route("/api/scope/standing/refusal/lift", post(scope_refusal_lift))
        // The LIVE half (dp, 2026-09-15). Memory-only like the grant it withdraws, so there
        // is no vault step: witness, then withdraw, then tell the member.
        .route("/api/scope/revoke", post(scope_live_revoke))
        // dp's two buttons (2026-09-08): a live grant made durable; a grant made to reach
        // its subtree (or back to exact). Exact stays the default everywhere.
        .route("/api/scope/standing/promote", post(scope_standing_promote))
        .route("/api/scope/standing/recursive", post(scope_standing_recursive))
        .route("/api/scope/standing/reassign", post(scope_standing_reassign))
        // dp's Edit row (2026-10-22, #1345): path, reach and modes of ONE standing grant,
        // changed together, bound to the generation the operator saw.
        .route("/api/scope/standing/edit", post(scope_standing_edit))
        .route("/api/scope/reroot", post(scope_reroot))
        // THE GRANT HALF NOW HAS A ROUTE, REVERSING A DELIBERATE DECISION RECORDED HERE.
        //
        // What stood here said: "The GRANT half deliberately has no route of its own: a
        // standing grant is only ever a promotion of a member's witnessed ask, through
        // /api/scope/decide {standing:true}, so the ask and its durable answer stay paired."
        //
        // The pairing was worth wanting and the mechanism was the wrong way to get it. Making
        // the ONLY widening door an answer-to-an-ask made the operator's composing power
        // derivative of a member act — ratify, never originate — against this society's own
        // rule that only an operator-walled act may compose upward. The restart of
        // 2026-08-15 showed what that costs: every member's envelope empty, the remedy
        // (`hestia_request_scope`) denied by the very emptiness it exists to fill, and the
        // operator holding no verb that could reach in from outside the cycle. The single
        // grant that landed did so only because a member routed around its own gate to file
        // the ask. A door reachable only from inside a room nobody can enter is not a door.
        //
        // The pairing's EVIDENTIARY value is kept, which is what actually mattered: a
        // ratification carries a `request_id` and the ask it answered; an originated grant
        // carries `request_id: null` and `origin: "operator_initiated"`. A reader can always
        // tell them apart. What is gone is the DEPENDENCY, not the distinction.
        // Writing a member's config INTO the vault. Same operator wall as every widening, and
        // deliberately not reachable from MCP: a member that could author its own config could
        // set its own `HESTIA_WORKSPACE`, which is to say choose the tree its gate polices.
        // That is the whole boundary, so this door opens from one direction only.
        // The READ half (#944 phase 0). A config system that can fail closed but cannot be
        // viewed from the operator surface is a lockout mechanism, so the view lands before
        // any seat consumes the projection. Two shapes, deliberately: the LIST names keys and
        // health and never a value, so it can sit on a page that refreshes; the INSPECT is the
        // one place a value is revealed, and it is classified above low stakes (see
        // `Stakes::classify`) so the gate witnesses who looked. Neither is reachable from MCP:
        // a member that could read its own authoritative config could read its peers'.
        .route("/api/config/seed", post(config_seed_seats))
        .route("/api/config/seat", put(config_put_seat).get(config_list_seats))
        .route("/api/config/seat/:plugin_id", get(config_get_seat))
        // DISPLAY ALIASES (#998): what the console CALLS a member. Operator-only like every
        // other write here, but — by dp's ruling — NOT witnessed and NOT an artifact of
        // record: the chain, the projections and every `plugin_id` field keep naming the id.
        // See `member_alias.rs` for the invariant and `http.rs` tests for the leak arm.
        .route("/api/ui/member-aliases", get(ui_alias_list).put(ui_alias_set))
        .route("/api/ui/member-aliases/:plugin_id", delete(ui_alias_clear))
        .route("/api/scope/grant", post(scope_grant))
        // THE SOCIETY FLOOR (dp, 2026-08-16). Same operator wall as every other widening, and
        // deliberately NOT reachable from MCP: a member that could edit the floor could widen
        // itself AND every peer in one act, which is the largest privilege escalation this
        // codebase could offer. The floor is the one list that must be editable from exactly
        // one direction.
        .route("/api/scope/floor", post(scope_floor_add))
        .route("/api/scope/floor/remove", post(scope_floor_remove))
        // TRANSPORT BINDINGS (#1030): which hub identity carries a member's routed acts, and
        // where the answer belongs. Operator-only and deliberately absent from MCP (members
        // READ theirs through `hestia_transport_binding`): a member that could choose its own
        // carrier would be choosing whose name its acts travel under.
        .route(
            "/api/transport/binding",
            get(transport_binding_list).post(transport_binding_set),
        )
        .route("/api/transport/binding/remove", post(transport_binding_remove))
        .route("/api/channel/binding", get(channel_binding_list).post(channel_binding_set))
        .route("/api/channel/outbox", get(channel_outbox_list))
        .route("/api/channel/outbox/:id/answer", post(channel_outbox_answer))
        .route("/api/policy/preset", put(policy_set_preset))
        .route("/api/policy/override", put(policy_set_override))
        .route(
            "/api/policy/override/:rule_id",
            delete(policy_clear_override),
        )
        .route("/api/policy/rule", put(policy_upsert_rule))
        .route("/api/policy/rule/:rule_id", delete(policy_delete_rule))
        .route("/api/orchestrators/:id/connect", post(orchestrator_connect))
        .route("/api/agents", get(agents_inventory))
        .route("/api/gates/verify", get(gates_verify))
        .route("/api/gates/ratify", post(gates_ratify))
        .route("/api/gates/forget", post(gates_forget))
        .route("/api/agents/:id/ungovern", post(agent_ungovern))
        // Retire / reinstate a member on THIS seat (agent-lifecycle PRD R1). Operator-gated
        // like every other authority change: retiring revokes the id's standing grants.
        // Register a DISCOVERED harness as a member. No `plugin_id` in the body: the id is
        // derived from the inventory record, because an id that can be typed can be mistyped.
        .route("/api/agents/register", post(agent_register))
        // Delegated authority, keyed by the agent in the URL; the delegation key is derived from
        // the registry, never typed. The three verbs of `hestia delegate`, on the operator plane.
        .route("/api/agents/:id/delegations", get(agent_delegations_list).post(agent_delegation_grant))
        .route("/api/agents/:id/delegations/:deleg/revoke", post(agent_delegation_revoke))
        .route("/api/agents/:id/retire", post(agent_retire))
        .route("/api/agents/:id/retire-if-unretired", post(agent_retire_if_unretired))
        .route("/api/agents/:id/reinstate", post(agent_reinstate))
        .route("/api/agents/:id/bypass", post(agent_gate_bypass))
        .route("/api/agents/:id/restore", post(agent_gate_restore))
        .route("/api/chain", get(chain_query))
        // Chain-signing status / dry run (#339, #1322). The ACT is mounted on the open router
        // below, because a session is not what admits it.
        .route("/api/chain/signing", get(super::chain_activation::chain_signing_status))
        // The admin ledger — governance history with status facets. Operator-gated for the same
        // reason /api/chain is: it is the society's whole record of who ruled on what.
        .route("/api/governance/ledger", get(governance_ledger))
        // Screen descriptions for native clients (#1833): each dashboard screen as data, built
        // from the read handlers above. Read-only GETs behind this same gate; see http/screens.rs.
        .route("/api/screens", get(screens::screens_manifest))
        .route("/api/screens/:id", get(screens::screen_describe))
        // OID4VCI issuance MINTS a presentation SIGNED WITH THE OWNER'S IDENTITY KEY — a consequential
        // act that must be owner-authorized. Fail-closed stopgap (PRD §5.6/§7.1; Nomad's finding, dp's
        // §12 disposition): gate it behind the operator session like every other consequential surface,
        // closing the ungated "any local caller mints an owner-signed claim" hole. `/metadata` + `/nonce`
        // stay open below (discovery + a freshness nonce grant nothing). The full OID4VCI delegation authz
        // — what a wallet flow should require — is a separate design (§8 item b); this only refuses
        // unauthorized minting, it does not decide the wallet flow.
        .route("/credential", post(vci_credential))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            operator_gate,
        ))
        .layer(Extension(dashboard_model));

    // The disposition worker (#459; reshaped to the revised #480 review): the
    // daemon's only periodic task. Two halves per tick:
    //
    // 1. LAPSE RECORDING takes the outer lock briefly — it reads the bounded live
    //    escalation store and appends a `gate_escalation_expired` only when a row
    //    crossed its deadline unruled. Steady state: a small scan, zero appends.
    // 2. PROJECTION never touches the outer lock at all. It pages the witness
    //    chain after a durable cursor (≤ DISPOSITION_PROJECTION_PAGE positions)
    //    on the chain store's OWN connection and writes obligations to inbox.db
    //    on ITS own connection — the r2 sweep materialised 20k entries under the
    //    global lock every pass, the gate-starving shape #488/#482 flagged; this
    //    is the work-queue shape the review asked for instead.
    //

    // Spawned before `app` below moves `state`.
    let (chain_handle, inbox_handle) = {
        let s = state.lock().await;
        (s.chain_store.clone(), s.inbox_store.clone())
    };
    // PERIODIC AUTHORITY VERIFICATION (dp's ruling on #715/#596, 2026-08-29: "on a clock,
    // compare vault truth to every published/runtime projection, report a freshness timestamp
    // and exact divergence ... Silence is not health"). Reports; never repairs. Repair
    // direction is a governed decision, and a verifier that quietly picked one would become
    // the authority it exists to check.
    let verify_state = state.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(
            super::standing_scope::PROJECTION_VERIFY_INTERVAL_SECS,
        ));
        loop {
            tick.tick().await;
            let now = super::gate_escalation::now_secs();
            let (_, durable) = crate::storage::durability::durable_scope(async {
            let mut s = verify_state.lock().await;
            match s.verify_standing_projection(now) {
                Ok(audit) => {
                    if !audit.matches {
                        tracing::error!(
                            runtime_generation = audit.runtime_generation,
                            vault_generation = audit.vault_generation,
                            divergence = ?audit.divergence,
                            "standing-scope projection DIVERGED from the vault authority"
                        );
                    }
                    *s.standing_projection_audit = Some(audit);
                }
                // A vault that cannot be read is itself a finding, and leaving the previous
                // audit in place would let a stale "matches: true" outlive the evidence for
                // it. Record the failure as a non-match with the reason.
                Err(e) => {
                    tracing::error!("standing-scope projection unverifiable: {e}");
                    *s.standing_projection_audit =
                        Some(super::standing_scope::ProjectionAudit {
                            verified_at: now,
                            matches: false,
                            runtime_generation: s.standing_scope.generation,
                            vault_generation: 0,
                            runtime_digest: s.standing_scope.authority_digest(),
                            vault_digest: String::new(),
                            divergence: vec![format!("vault authority unreadable: {e}")],
                        });
                }
            }
            })
            .await;
            if let Err(e) = durable {
                tracing::error!("standing projection verifier: chain not durable ({e:#})");
            }
        }
    });

    let lapse_state = state.clone();
    tokio::spawn(async move {
        let server_home = lapse_state.lock().await.home.clone();
        let mut tick = tokio::time::interval(Duration::from_secs(
            super::handler::DISPOSITION_RECONCILE_INTERVAL_SECS,
        ));
        loop {
            tick.tick().await;
            let now = super::gate_escalation::now_secs();
            // The gate set, discovered BEFORE the lock below: the inventory child takes about a
            // second, and under the lock that second was a stall for every member (#1183).
            let discovered = discovered_gate_paths_off_lock(&server_home).await;
            // DURABLE READS: the pass runs in a durability scope (its outward writes also flush
            // the chain first: inbox barrier, lane, status file, vault barrier).
            let (lapsed, durable) = crate::storage::durability::durable_scope(async {
                let mut s = lapse_state.lock().await;
                // One named pass, so what the worker does is testable: record lapses, then
                // rewrite any lane projection that did not land (PRD #845 R2).
                let n = super::handler::disposition_worker_pass(&mut s, now).0;
                // Config drift on the same cadence: a file that matched at startup and was
                // edited at noon is a miswire from noon, not from the next restart.
                // Not `gate_capabilities.keys()` alone: that is who CONNECTED, which is a
                // different question from who has config (#898 review, finding 4).
                let connected: Vec<String> = s.gate_capabilities.keys().into_iter().collect();
                let home = s.home.clone();
                let members = super::seat_config::members_to_check(&s.vault, &home, &connected);
                let drifted = super::handler::render_and_verify_seat_configs(&mut s, &members)
                    .iter()
                    .filter(|v| v.is_finding())
                    .count();
                if drifted > 0 {
                    tracing::warn!(drifted, "seat config: rendered artifacts do not match the vault");
                }
                // Gate bytes on the same cadence, and at startup (an interval's first tick is
                // immediate). Before this the daemon checked its gates only when an operator
                // asked (#1085); dp, 2026-09-21: the daemon verifies, the installer reads.
                let gates = super::gate_watch::check(&mut s, discovered);
                if gates["status"] != "VERIFIED" {
                    tracing::warn!(status = %gates["status"], "gate integrity: not verified");
                }
                n
            })
            .await;
            if let Err(e) = durable {
                tracing::error!("disposition worker pass: chain not durable ({e:#})");
            }
            match super::handler::project_dispositions(&chain_handle, &inbox_handle) {
                Ok(p) if p.projected > 0 || lapsed > 0 => {
                    tracing::info!(
                        projected = p.projected,
                        lapsed,
                        cursor = p.advanced_to,
                        "disposition worker closed open obligations"
                    );
                }
                Ok(_) => {}
                Err(e) => tracing::warn!("disposition projector: {e}"),
            }
            // Ride the maintenance tick rather than adding a timer: the heavy reads that
            // claim arena space are the same work this loop follows, so trimming here is
            // trimming right after the allocations that caused it.
            let before = rss_kb();
            let released = trim_allocator_arenas();
            if let (Some(b), Some(a)) = (before, rss_kb()) {
                let freed = b.saturating_sub(a);
                // Only worth a line when it actually moved: a log that fires every tick
                // regardless of effect is how a no-op remedy reads as a working one.
                if freed >= 8 * 1024 {
                    tracing::info!(
                        freed_mb = freed / 1024,
                        rss_mb = a / 1024,
                        released,
                        "allocator arenas trimmed (#354)"
                    );
                }
            }
        }
    });

    // Global state-lock wait/hold by label and call site (lock instrumentation, stage 1 of the
    // per-member serialisation plan). Read-only, and NOTHING on its path takes the state lock:
    // the statistics live beside the mutex, and its authorization (`debug_gate`) reads operator
    // sessions from their own lock — so it answers while a holder is starving everyone else,
    // which is exactly when it is needed. Behind `operator_gate` it could not (Codex review of
    // #1265: that middleware resolves the session under the state lock).
    let operator_sessions = state.lock().await.operator_sessions.lockfree_view();
    let debug_surface = axum::Router::new()
        .route("/api/debug/locks", get(debug_locks))
        .route_layer(axum::middleware::from_fn_with_state(
            (state.clone(), operator_sessions),
            debug_gate,
        ));

    let mut app = axum::Router::new()
        .merge(operator_surface)
        .merge(debug_surface)
        // The dashboard HTML shell — unauthenticated (app skeleton + sign-in JS,
        // no data). The operator signs in from here; all /api/* data is gated.
        .route("/", get(dashboard_html))
        // Operator auth bootstrap surface — UNauthenticated by design (this is how
        // an operator establishes a session; issuing a challenge grants nothing).
        .route("/api/operator/challenge", post(operator_challenge))
        .route("/api/operator/session", post(operator_session))
        // Activating chain signing on a legacy chain (#339, #1322): irreversible, so it is NOT
        // behind the session gate, whose token is evidence for reversible acts only. The
        // handler admits nothing without fresh per-act operator signatures meeting the law's
        // irreversible quorum; reaching it grants nothing. See server/chain_activation.rs.
        .route(
            "/api/chain/signing/activate",
            post(super::chain_activation::chain_signing_activate),
        )
        // The app/daemon handshake (web4#904): {version, build_id, api_compat, started_at}. Open for the
        // same reason as the challenge — the app must learn whether it speaks this daemon's
        // API before it can sign in — and it reveals only what `hestia --version` prints.
        // Lock-free; see server/api_version.rs.
        .route("/api/version", get(super::api_version::api_version))
        // OID4VCI issuance (EUDI Phase 2) — hestia as person-scale issuer.
        // /metadata + /nonce are legitimately unauthenticated (discovery + a freshness
        // nonce grant nothing). /credential — which mints an OWNER-SIGNED presentation —
        // was moved behind the operator gate above (fail-closed stopgap, PRD §5.6) and is
        // deliberately NOT mounted here anymore.
        .route("/.well-known/openid-credential-issuer", get(vci_metadata))
        .route("/nonce", post(vci_nonce))
        .with_state(state)
        .nest_service("/mcp", service)
        // Attribute every state-lock acquisition a request makes to its matched route.
        .layer(axum::middleware::from_fn(label_state_lock_by_route));

    if let Some(kp) = callback_keypair {
        let cb_state = Arc::new(tokio::sync::Mutex::new(CallbackState::new(kp)));
        app = app.nest("/callback", callback_router(cb_state));
        tracing::info!("Sovereign callback active at /callback");
    }

    let listener = TcpListener::bind(&addr)
        .await
        .with_context(|| format!("binding {}", addr))?;

    tracing::info!("Hestia MCP server listening on http://{}", addr);
    tracing::info!("Dashboard at http://{}/", addr);

    // Run until ctrl-c
    let shutdown_token = CancellationToken::new();
    let shutdown_clone = shutdown_token.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        tracing::info!("shutdown signal received");
        shutdown_clone.cancel();
    });

    // Bound here, before either listener serves: a requested socket that cannot be bound or
    // chmod-ed fails the serve call, rather than leaving TCP up with the socket silently absent.
    #[cfg(unix)]
    let unix_task = match unix_socket {
        Some(path) => {
            let unix_listener = super::peer_cred::bind_unix(&path)?;
            Some(tokio::spawn(super::peer_cred::serve_bound_unix(
                app.clone(),
                unix_listener,
                path,
                shutdown_token.clone(),
            )))
        }
        None => None,
    };
    #[cfg(not(unix))]
    if unix_socket.is_some() {
        anyhow::bail!("--unix is available only on unix targets");
    }

    axum::serve(listener, super::peer_cred::mark_tcp(app))
        .with_graceful_shutdown(async move { shutdown_token.cancelled().await })
        .await
        .context("axum::serve failed")?;

    #[cfg(unix)]
    if let Some(t) = unix_task {
        t.await.context("unix listener task")??;
    }

    Ok(())
}

/// The REAL operator decision channel, for the concurrency battery (handler.rs): it races this
/// path, with its witness-is-finality append, rather than a store call that writes no ruling row.
#[cfg(test)]
pub(super) async fn battery_decide_via_operator_route(
    state: SharedState,
    d: GateEscalationDecision,
) -> axum::response::Response {
    operator_gate_escalation(State(state), Json(d)).await.into_response()
}

/// Label the state-lock acquisitions a request makes with its MATCHED route template
/// (`http:/api/agents/:id/retire`), never the raw path: the template set is finite, the raw path
/// is caller-chosen.
async fn label_state_lock_by_route(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let label = req
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map(|p| super::state_lock::intern_label("http:", p.as_str()))
        .unwrap_or("http:unmatched");
    // GROUP COMMIT: reply only once this request's chain appends are fsynced.
    // Operator surfaces report shared state: every lock release counts as a read.
    let (resp, durable) = crate::storage::durability::durable_scope_observing(
        super::state_lock::with_label(label, next.run(req)),
    )
    .await;
    match durable {
        Ok(()) => resp,
        Err(e) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "error": format!("{e:#}"),
                "code": "hestia.not_durable",
            })),
        )
            .into_response(),
    }
}

/// The operator check for the lock report, without the state lock (see the route).
///
/// The same admission `operator_gate` gives a low-stakes read: a live, unexpired operator
/// session (401 otherwise), or — outside the production profile — the named dev override, still
/// witnessed, but by a background task so the reply does not wait for the lock. One difference,
/// stated rather than hidden: `operator_gate` also re-checks that operator access is
/// bootstrapped, which lives in the law, under the lock. Sessions can only be opened by an
/// operator the law authorizes, so this differs only for a session opened before the law lost
/// every operator, and only for this read-only report.
async fn debug_gate(
    State((state, sessions)): State<(SharedState, super::operator_auth::OperatorSessionView)>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let path = req.uri().path().to_string();
    let bearer = req
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_string);
    let production = std::env::var("HESTIA_PROFILE")
        .map(|p| p == "production")
        .unwrap_or(false);
    if let Some(dev) = std::env::var("HESTIA_OPERATOR_DEV_TOKEN").ok().filter(|t| !t.is_empty()) {
        if !production && bearer.as_deref() == Some(dev.as_str()) {
            eprintln!("[hestia] WARNING: operator dev-override used on GET {path} (dev-only, unsafe)");
            let now = super::state::unix_now();
            tokio::spawn(async move {
                let mut s = state.lock().await;
                let _ = s.append_chain(
                    "operator_gate",
                    serde_json::json!({ "act": format!("GET {path}"), "verdict": "dev-override",
                        "stakes": "low-reversible", "unsafe": true, "at": now }),
                );
            });
            return next.run(req).await;
        }
    }
    let now = super::state::unix_now();
    let admitted = bearer
        .as_deref()
        .and_then(|t| sessions.operator(t, now, super::operator_auth::SESSION_TTL_SECS))
        .is_some();
    if admitted {
        next.run(req).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "error": "no operator session (present an LCT-signed challenge first)"
            })),
        )
            .into_response()
    }
}

/// `GET /api/debug/locks` — the state lock's own report (see `state_lock::LockStats::report`).
async fn debug_locks(State(state): State<SharedState>) -> impl IntoResponse {
    let mut report = state.stats().report();
    report["sections"] = super::state_lock::sections().report();
    Json(report)
}

async fn dashboard_html() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            // NO-STORE. The page shipped with no Cache-Control, no ETag and no Last-Modified, so
            // a browser is free to heuristically cache it — and this page is a single HTML file
            // containing all of its own JavaScript, redeployed constantly. The operator then
            // reads a stale UI against a current daemon and cannot tell that apart from a broken
            // feature.
            //
            // That is not hypothetical: it cost a long debugging detour on 2026-08-01. The grant
            // was live, the daemon was applying it (`layers: ["operator-grant"]`), and the
            // dashboard kept reporting the society baseline. Two fixes went into the UI before
            // the question "is the browser running the code I deployed?" got asked — and the
            // answer had been unfalsifiable the whole time, because nothing in the response said
            // how old the page was.
            //
            // A governance console must never be able to show a stale reading of state that the
            // operator is about to make decisions from.
            (header::CACHE_CONTROL, "no-store, must-revalidate"),
        ],
        Html(load_dashboard_html()),
    )
}

/// The dashboard HTML to serve. Normally the compiled-in copy. When
/// `HESTIA_DASHBOARD_DEV=1` (or `HESTIA_DASHBOARD_PATH=<file>` for an explicit
/// path) it is read **fresh from disk on every request**, so dashboard edits
/// hot-reload on a browser refresh — no rebuild/restart needed. Falls back to
/// the built-in copy if the file can't be read.
fn load_dashboard_html() -> String {
    let path = std::env::var("HESTIA_DASHBOARD_PATH").ok().or_else(|| {
        match std::env::var("HESTIA_DASHBOARD_DEV") {
            Ok(v) if !v.is_empty() && v != "0" => Some(
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/src/server/dashboard/index.html"
                )
                .to_string(),
            ),
            _ => None,
        }
    });
    match path {
        Some(p) => std::fs::read_to_string(&p).unwrap_or_else(|e| {
            tracing::warn!("dashboard hot-reload: cannot read {p}: {e}; serving built-in copy");
            DASHBOARD_HTML.to_string()
        }),
        None => DASHBOARD_HTML.to_string(),
    }
}

#[derive(serde::Deserialize, Default)]
struct DashboardQuery {
    /// Calendar window for the feed + windowed stat: hour | day | week | all.
    /// Calendar-filtered, not count-filtered — a count window silently evicts
    /// a quiet plugin's entries when busier plugins churn (dp 2026-07-23).
    range: Option<String>,
}

#[derive(serde::Deserialize)]
struct DerivationQuery {
    plugin_id: String,
    #[serde(default)]
    role: Option<String>,
}

/// The RECEIPTS endpoint (Stage 2): score -> versioned formula -> evidence
/// pointers -> witnessed acts, computed at read time over the chain window.
/// This is the auditable-trust contract made clickable.
#[derive(serde::Deserialize)]
struct OperatorIdentityAlias {
    /// The identity that should OWN the evidence (the surviving member).
    alias_of: String,
    /// The identity whose evidence folds into it (the mis-reported one).
    alias: String,
    #[serde(rename = "ref")]
    evidence_ref: String,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(serde::Deserialize)]
struct OperatorAdjudication {
    subject_plugin_id: String,
    subject_role: String,
    axis: String, // validity | valuation (veracity stays daemon-computed via the plugin tool)
    verdict: String, // upheld | partial | refuted | deferred
    #[serde(rename = "ref")]
    evidence_ref: String,
    #[serde(default)]
    score: Option<f64>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    method: Option<String>, // defaults to "review"
}

/// The HUMAN's adjudication surface (dp 2026-07-24: "i would rate you 1.0
/// personally" — the most trusted witness in the system had no way to witness
/// that). Operator-session-gated (the /api operator_gate preflight has already
/// authenticated the sovereign's challenge-signed session before this runs);
/// the adjudication is recorded with the SOVEREIGN as adjudicator. Temperament
/// stays conduct-derived — a human rating enters as validity/valuation, never
/// as a hand-set temperament (that would be prescribed trust again).
/// `POST /api/operator/alias` — record that two plugin_ids are the SAME member, so
/// derivation folds their evidence together.
///
/// Consequential: it joins trust records, so it is operator-gated like adjudication and
/// carries an evidence pointer. It is an APPEND, never a rewrite — history stays where it
/// landed and `derivation::aliased_identities` follows the record at read time. Refuses a
/// self-alias, and refuses without a pointer: no evidence, no join.
///
/// surface: operator identity-alias   act: join two identities' trust evidence
/// S: high/reversible [construct: append-only; a later contradicting alias supersedes, nothing is edited]
/// R: n/a [construct: no reachability-based authority]
/// W: pass [construct: operator_gate — LCT-signed session, same bar as adjudicate]
/// O: pass [construct: all validation precedes append_chain, the only side effect]
/// A: pass [construct: single append_chain carrying alias, alias_of, ref and reason]
/// V: n/a [construct: reversible — supersede by appending, no data destroyed]
/// verdict: PASS
async fn operator_alias(
    State(state): State<SharedState>,
    Json(a): Json<OperatorIdentityAlias>,
) -> impl IntoResponse {
    if a.alias.trim().is_empty() || a.alias_of.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
            "error": "alias and alias_of are both required"})),
        )
            .into_response();
    }
    if a.alias == a.alias_of {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
            "error": "an identity cannot be an alias of itself"})),
        )
            .into_response();
    }
    if a.evidence_ref.is_empty()
        || a.evidence_ref.len() > 512
        || a.evidence_ref.chars().any(char::is_control)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
            "error": "'ref' must be a single-line evidence pointer (<=512 bytes) — \
                      joining two identities' evidence needs a stated basis"})),
        )
            .into_response();
    }
    let mut s = state.lock().await;
    let entry = match s.append_chain(
        crate::derivation::IDENTITY_ALIAS_EVENT,
        serde_json::json!({
            "alias": a.alias,
            "alias_of": a.alias_of,
            "ref": a.evidence_ref,
            "reason": a.reason,
            "recorded_by": "operator",
        }),
    ) {
        Ok(e) => e,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": format!("witnessing: {e}")})),
            )
                .into_response();
        }
    };
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "alias": a.alias,
            "alias_of": a.alias_of,
            "witnessEntryHash": entry.hash,
            "note": "evidence folds at READ time; nothing was rewritten"
        })),
    )
        .into_response()
}

async fn operator_adjudicate(
    State(state): State<SharedState>,
    Json(a): Json<OperatorAdjudication>,
) -> impl IntoResponse {
    if !matches!(a.axis.as_str(), "validity" | "valuation") {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
            "error": "operator adjudications cover axis validity|valuation \
                      (veracity is daemon-computed calibration; temperament is conduct-derived)"})),
        )
            .into_response();
    }
    if !matches!(
        a.verdict.as_str(),
        "upheld" | "partial" | "refuted" | "deferred"
    ) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
            "error": "verdict must be upheld|partial|refuted|deferred"})),
        )
            .into_response();
    }
    if a.evidence_ref.is_empty()
        || a.evidence_ref.len() > 512
        || a.evidence_ref.chars().any(char::is_control)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
            "error": "'ref' must be a single-line evidence pointer (<=512 bytes) — \
                      no pointer, no adjudication"})),
        )
            .into_response();
    }
    let role = crate::reputation::normalize_constellation_role(&a.subject_role);
    let score = match a.verdict.as_str() {
        "deferred" => None,
        "upheld" => Some(a.score.unwrap_or(1.0).clamp(0.0, 1.0)),
        "partial" => Some(a.score.unwrap_or(0.5).clamp(0.0, 1.0)),
        _ => Some(a.score.unwrap_or(0.0).clamp(0.0, 1.0)),
    };
    let dimension = if a.axis == "validity" {
        web4_core::v3::ValueDimension::Validity
    } else {
        web4_core::v3::ValueDimension::Valuation
    };
    let s = state.lock().await;
    let subject_instance_lct = s.member_lct(&a.subject_plugin_id);
    let entry = match s.append_chain(
        "adjudication",
        serde_json::json!({
            "subject_plugin_id": a.subject_plugin_id,
            "subject_instance_lct": subject_instance_lct,
            "subject_role": role,
            "axis": a.axis,
            "verdict": a.verdict,
            "score": score,
            "method": a.method.clone().unwrap_or_else(|| "review".to_string()),
            "ref": a.evidence_ref,
            "reason": a.reason,
            "adjudicated_by": {
                "operator": true,
                "sovereign_lct_id": s.sovereign.lct_id(),
                "role_lct": s.sovereign.sovereign_role_id(),
            },
        }),
    ) {
        Ok(e) => e,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": format!("witnessing: {e}")})),
            )
                .into_response();
        }
    };
    let mut updated = None;
    if let Some(score) = score {
        let adj_reason = format!("adjudication:{}:{}:operator", a.axis, a.verdict);
        let rep_ctx = crate::reputation::RepContext {
            // An OPERATOR adjudication: a human judgment about conduct, the
            // strongest causal provenance in this set.
            class: crate::reputation::DeltaClass::Conduct,
            role_lct: role,
            action_type: "adjudication",
            action_target: "operator",
            action_id: "",
            rule_triggered: "",
            reason: &adj_reason,
        };
        match s.apply_adjudication_ctx(&a.subject_plugin_id, dimension, score, &rep_ctx, Some(&entry)) {
            Ok(t) => updated = Some(t.entity_id),
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": format!("applying: {e}"),
                        "witnessEntryHash": entry.hash})),
                )
                    .into_response();
            }
        }
    }
    Json(serde_json::json!({
        "witnessEntryHash": entry.hash,
        "axis": a.axis, "verdict": a.verdict, "score": score,
        "adjudicatedEntity": updated,
    }))
    .into_response()
}

#[derive(serde::Deserialize)]
struct AmnestyRequest {
    /// Currently only "deny" (conduct-class amnesty).
    class: String,
    /// Denies with chain_position strictly below this are excluded from conduct.
    before_position: u64,
    reason: String,
    /// Evidence pointer (e.g. the fix commit that ended the era being amnestied).
    #[serde(rename = "ref")]
    evidence_ref: String,
}

/// Sovereign amnesty (dp 2026-07-24: rehab/repair policy). A SOCIETY-level act:
/// excludes a class of historical conduct from derivation — history is never
/// deleted; the amnesty is itself a witnessed act and every excluded item shows
/// in receipts with the amnesty as its reason. Operator-session-gated (the
/// /api operator_gate preflight authenticated the sovereign before this runs).
async fn operator_amnesty(
    State(state): State<SharedState>,
    Json(a): Json<AmnestyRequest>,
) -> impl IntoResponse {
    if a.class != "deny" {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
            "error": "only class 'deny' is amnestiable in v1"})),
        )
            .into_response();
    }
    if a.reason.trim().is_empty() || a.evidence_ref.is_empty() || a.evidence_ref.len() > 512 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
            "error": "amnesty requires a reason and a single-line evidence ref"})),
        )
            .into_response();
    }
    let s = state.lock().await;
    match s.append_chain(
        "amnesty",
        serde_json::json!({
            "data": {
                "class": a.class,
                "before_position": a.before_position,
                "reason": a.reason,
                "ref": a.evidence_ref,
            },
            "declared_by": {
                "operator": true,
                "sovereign_lct_id": s.sovereign.lct_id(),
                "role_lct": s.sovereign.sovereign_role_id(),
            },
        }),
    ) {
        Ok(e) => Json(serde_json::json!({"witnessEntryHash": e.hash,
            "excludes": format!("denies before #{}", a.before_position)}))
        .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": format!("witnessing: {e}")})),
        )
            .into_response(),
    }
}

/// One grain's derived trust for the API: the window half from the event-triggered cache
/// (derived now if it has never been, or an event has invalidated it), the volume half from
/// the grain's live totals.
fn cached_derivation(
    s: &super::state::ServerState,
    plugin_id: &str,
    role: &str,
) -> crate::derivation::DerivedTrust {
    let cached = s.chain_store.derivations().get(&s.chain_store, plugin_id, role);
    let vol = s.trust_for_role(plugin_id, role);
    crate::derivation::with_volume(
        (*cached.evidence).clone(),
        Some(crate::derivation::WitnessedVolume {
            total_acts: vol.action_count,
            success_acts: vol.success_count,
        }),
    )
}

async fn trust_derivation_json(
    State(state): State<SharedState>,
    Query(q): Query<DerivationQuery>,
) -> impl IntoResponse {
    let s = state.lock().await;
    let role = q
        .role
        .unwrap_or_else(|| "role:constellation:interactive-dev".to_string());
    // One cache for every derivation surface: each member's subject window uses
    // split budgets, so peer traffic cannot crowd out that member's evidence.
    let derived = cached_derivation(&s, &q.plugin_id, &role);
    drop(s);
    Json(serde_json::to_value(derived).unwrap_or_default())
}

/// The same derived trust as `/api/trust/derivation`, projected into the Web4 T3/V3
/// ontology as Turtle — `role@agent` as two edges, one `DimensionScore` per MEASURED
/// dimension, each traversable back to the chain entries that produced it.
///
/// Served as `text/turtle` so a relying party can pipe it straight into a triple store and
/// ask sufficiency questions of it, rather than parsing our JSON and trusting our field
/// names. That independence is the point: the graph is the portable object, this daemon is
/// just what happened to emit it.
async fn trust_graph_turtle(
    State(state): State<SharedState>,
    Query(q): Query<DerivationQuery>,
) -> impl IntoResponse {
    let s = state.lock().await;
    let role = q
        .role
        .unwrap_or_else(|| "role:constellation:interactive-dev".to_string());
    // One cache for every derivation surface: each member's subject window uses
    // split budgets, so peer traffic cannot crowd out that member's evidence.
    let derived = cached_derivation(&s, &q.plugin_id, &role);
    // The DURABLE member LCT, never the caller-supplied plugin_id — emitting the label here
    // would encode the attribution gap into the graph this projection exists to close.
    // Unmappable (synthetic / malformed) grains get an explicit urn rather than a guess.
    let entity_lct = s
        .member_lct(&q.plugin_id)
        .unwrap_or_else(|| format!("urn:hestia:unmapped:{}", q.plugin_id));
    drop(s);
    let ttl = crate::rdf::trust_to_turtle(&derived, &entity_lct);
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/turtle; charset=utf-8",
        )],
        ttl,
    )
}

async fn dashboard_json(
    Extension(model): Extension<DashboardReadModel>,
    Query(q): Query<DashboardQuery>,
) -> impl IntoResponse {
    let range = DashboardRange::from_query(q.range.as_deref());
    model.request_refresh(range);
    match model.get(range) {
        Some(snapshot) => Json(snapshot.as_ref().clone()).into_response(),
        None => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "error": "dashboard read model is warming",
                "retry": true,
            })),
        )
            .into_response(),
    }
}

async fn failures_json(State(state): State<SharedState>) -> impl IntoResponse {
    let s = state.lock().await;
    let snapshot = s.failures_snapshot(500);
    drop(s);
    Json(snapshot)
}

// --- Vault endpoints ---

async fn vault_list(State(state): State<SharedState>) -> impl IntoResponse {
    let s = state.lock().await;
    let names = s.vault.list();
    let entries: Vec<serde_json::Value> = names
        .iter()
        .filter_map(|name| {
            s.vault.get(name).map(|e| {
                serde_json::json!({
                    "id": name,
                    "name": name,
                    "scope": e.scope,
                    "tags": e.tags,
                    "allowed_consumers": e.allowed_consumers,
                    // HST-001: empty consumer list == readable by any caller. Surfaced so an
                    // operator can see and close exposures rather than discovering them.
                    "exposed": e.allowed_consumers.is_empty(),
                    "created_at": e.created_at,
                    "last_rotated": e.last_rotated,
                    // Daemon-owned (identity, device keys, hub config): shown so the operator
                    // sees everything the vault holds, but locked. Delete refuses it below.
                    "system": crate::vault::system_entry_role(name),
                })
            })
        })
        .collect();
    Json(serde_json::json!({ "entries": entries }))
}

async fn vault_add(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let name = body.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let value = body.get("value").and_then(|v| v.as_str()).unwrap_or("");
    if name.is_empty() || value.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "name and value required"})),
        );
    }
    // A daemon-owned name is not a credential slot. Today `add` only fails if the entry
    // exists, so an absent identity entry could be CREATED here and the daemon would then
    // sign with the operator's text.
    if let Some(role) = crate::vault::system_entry_role(name) {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": format!("'{name}' is reserved for the daemon ({role}); choose another name"),
                "system": role,
            })),
        );
    }
    let scope: Vec<String> = body
        .get("scope")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let tags: Vec<String> = body
        .get("tags")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let consumers: Vec<String> = body
        .get("allowed_consumers")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();

    let entry = crate::vault::VaultEntry::new(name, value)
        .with_scope(scope.clone())
        .with_tags(tags.clone())
        .with_consumers(consumers.clone());

    let mut s = state.lock().await;
    match s.vault.add(entry) {
        Ok(()) => {
            // Witness the operator's write: the name and its policy, never the value. FAIL CLOSED
            // (GPT review of #1123): a credential must not be in the vault without its record. If
            // the append fails, the add is undone, and the response says whether the undo worked.
            // That is the same terminal-append-or-rollback order as transport_binding_set.
            match s.append_chain(
                "vault_entry_added",
                serde_json::json!({
                    "name": name, "scope": scope, "tags": tags,
                    "allowed_consumers": consumers, "via": "operator",
                }),
            ) {
                Ok(_) => (StatusCode::OK, Json(serde_json::json!({"ok": true}))),
                Err(e) => {
                    let undone = s.vault.remove(name);
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({"error": format!(
                            "the vault_entry_added record could not be appended ({e}); rollback: {}",
                            match undone {
                                Ok(_) => format!("'{name}' removed again — NOT stored"),
                                Err(rb) => format!("FAILED ({rb}) — '{name}' IS STORED without its record"),
                            })})),
                    )
                }
            }
        }
        Err(crate::error::CoreError::CredentialAlreadyExists(_)) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": format!("'{name}' already exists; delete it first to replace it")})),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        ),
    }
}

/// Remove one credential. Refuses daemon-owned entries: from a running surface, deleting
/// `ai_identity_secret` would destroy this daemon's signing identity in one click. The
/// break-glass path for those is `hestia vault remove` with the daemon stopped.
async fn vault_delete(
    State(state): State<SharedState>,
    Path(name): Path<String>,
) -> impl IntoResponse {
    if let Some(role) = crate::vault::system_entry_role(&name) {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": format!("'{name}' belongs to the daemon ({role}) and cannot be deleted from a running surface"),
                "system": role,
            })),
        );
    }
    let mut s = state.lock().await;
    match s.vault.remove(&name) {
        Ok(removed) => {
            // FAIL CLOSED, as in vault_add: no deletion without its record. If the append fails,
            // the removed entry goes back exactly as it was (same id, dates and policy), and the
            // response says whether that worked.
            match s.append_chain(
                "vault_entry_removed",
                serde_json::json!({
                    "name": name, "scope": removed.scope, "tags": removed.tags,
                    "allowed_consumers": removed.allowed_consumers, "via": "operator",
                }),
            ) {
                Ok(_) => (StatusCode::OK, Json(serde_json::json!({"ok": true}))),
                Err(e) => {
                    let restored = s.vault.add(removed);
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({"error": format!(
                            "the vault_entry_removed record could not be appended ({e}); rollback: {}",
                            match restored {
                                Ok(()) => format!("'{name}' restored — NOT deleted"),
                                Err(rb) => format!("FAILED ({rb}) — '{name}' IS DELETED without its record"),
                            })})),
                    )
                }
            }
        }
        Err(crate::error::CoreError::CredentialNotFound(_)) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": format!("no vault entry named '{name}'")})),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        ),
    }
}

// --- OID4VCI issuance endpoints (EUDI Phase 2) ---

/// Issuer base URL from the request Host header (the credential `iss`/audience).
fn issuer_base(headers: &HeaderMap) -> String {
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("127.0.0.1:7711");
    format!("http://{host}")
}

async fn vci_metadata(headers: HeaderMap) -> impl IntoResponse {
    let base = issuer_base(&headers);
    Json(CredentialIssuerMetadata::for_vct(&base, "Web4Presence"))
}

async fn vci_nonce(State(state): State<SharedState>) -> impl IntoResponse {
    // 128-bit random, hex. Single-use; consumed at the credential endpoint.
    let nonce = web4_core::sha256_hex(uuid::Uuid::new_v4().as_bytes());
    let mut s = state.lock().await;
    s.vci_nonces.insert(nonce.clone());
    Json(serde_json::json!({ "c_nonce": nonce }))
}

async fn vci_credential(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Json(req): Json<CredentialRequest>,
) -> impl IntoResponse {
    let base = issuer_base(&headers);
    let now = chrono::Utc::now().timestamp();

    // Extract the c_nonce the wallet's proof was bound to (from the proof JWT
    // payload) so we can check it's one we issued.
    let proof_nonce = match web4_core::oid4vc::proof_nonce(&req.proof_jwt) {
        Some(n) => n,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error":"proof missing nonce"})),
            );
        }
    };

    let mut s = state.lock().await;

    // Single-use: must be a nonce we issued; consume it.
    if !s.vci_nonces.remove(&proof_nonce) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error":"unknown or used c_nonce"})),
        );
    }

    // Verify the holder key-possession proof (aud = us, fresh).
    let holder_pk = match verify_holder_proof(&req.proof_jwt, &base, &proof_nonce, 300, now) {
        Ok(pk) => pk,
        Err(e) => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": e})),
            );
        }
    };

    // Load the daemon's issuer identity from the vault (init --ai).
    let (issuer_lct, issuer_key) = match s.vault.get("ai_identity_secret").map(|e| e.secret.clone())
    {
        Some(hex) => {
            let lct = s
                .vault
                .get("ai_identity_lct_id")
                .map(|e| e.secret.clone())
                .unwrap_or_default();
            match hex32(&hex) {
                Some(b) => (lct, web4_core::crypto::KeyPair::from_secret_bytes(&b)),
                None => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({"error":"identity key malformed"})),
                    );
                }
            }
        }
        None => {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({"error":"no issuer identity — run `hestia init --ai`"})),
            );
        }
    };

    // Assurance level from the local constellation (ties the credential to the
    // device-constellation work); default single_device if none.
    let assurance = crate::constellation::ConstellationStore::load(&s.vault)
        .ok()
        .and_then(|st| serde_json::to_value(st.proof().assurance_level).ok())
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_else(|| "single_device".into());

    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("127.0.0.1:7711");
    let issuer_did = if issuer_lct.is_empty() {
        format!("did:web:{host}")
    } else {
        format!("did:web4:{host}:{issuer_lct}")
    };

    let credential = SdJwtVc::new("Web4Presence", &issuer_did)
        .iat(now)
        .holder_binding(&holder_pk)
        .sd_claim("assurance_level", serde_json::json!(assurance))
        .sd_claim("issued_by", serde_json::json!("hestia"))
        .issue(&issuer_key, &format!("{issuer_did}#key-0"));

    // Witness the issuance (RWOA A): minting a claim signed with the owner's key is a consequential act
    // and must be on the chain, not just the write of a name. The operator gate (route_layer) did the
    // R+W preflight; this records the act it authorized.
    // Nothing is stored by issuing: the act IS handing the signed credential out. So an issuance
    // that cannot be recorded is not released (#1131 class A) — the credential is dropped here
    // unseen, and a retry mints a fresh one once the chain is writable.
    if let Err(e) = s.append_chain(
        "credential_issued",
        serde_json::json!({
            "vct": "Web4Presence",
            "issuer": issuer_did,
            "holder": format!("{holder_pk:?}"),
            "assurance_level": assurance,
            "evidence": "operator-gated + holder-proof",
        }),
    ) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": format!("the issuance could not be recorded ({e}); no credential was released"),
            })),
        );
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({ "credential": credential, "format": "vc+sd-jwt" })),
    )
}

fn hex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

// --- Policy endpoints ---

/// Tool categories the policy can match on (mirrors `policy::classify`).
const POLICY_CATEGORIES: &[&str] = &[
    "command",
    "file_read",
    "file_write",
    "network",
    "credential_access",
    "task_management",
];

fn parse_decision(s: &str) -> Option<crate::policy::PolicyDecision> {
    use crate::policy::PolicyDecision::*;
    match s {
        "allow" => Some(Allow),
        "deny" => Some(Deny),
        "warn" => Some(Warn),
        _ => None,
    }
}

/// A short human label for what a rule matches, for the editor list.
fn match_summary(m: &crate::policy::PolicyMatch) -> String {
    let mut parts = Vec::new();
    let join = |v: &Vec<String>| v.join(", ");
    if let Some(t) = m.tools.as_ref().filter(|v| !v.is_empty()) {
        parts.push(format!("tools: {}", join(t)));
    }
    if let Some(c) = m.categories.as_ref().filter(|v| !v.is_empty()) {
        parts.push(format!("categories: {}", join(c)));
    }
    if let Some(p) = m.target_patterns.as_ref().filter(|v| !v.is_empty()) {
        parts.push(format!("target ~ {}", join(p)));
    }
    if let Some(p) = m.command_patterns.as_ref().filter(|v| !v.is_empty()) {
        parts.push(format!("command ~ {}", join(p)));
    }
    if parts.is_empty() {
        "any".into()
    } else {
        parts.join(" · ")
    }
}

/// `GET /api/policy` — the full editable policy state for the dashboard editor:
/// active preset, the preset's rules with their current override state, the
/// custom rules, and the available presets / categories / decisions.
async fn policy_get(State(state): State<SharedState>) -> impl IntoResponse {
    let s = state.lock().await;
    let ps = s.vault.policy();
    let resolved = ps
        .resolve()
        .unwrap_or_else(|| crate::policy::get_preset("safety").unwrap().config);

    let preset_rules: Vec<_> = crate::policy::get_preset(&ps.active_preset)
        .map(|p| p.config.rules)
        .unwrap_or_default()
        .iter()
        .map(|r| {
            let ov = ps.overrides.get(&r.id);
            let decision = ov.and_then(|o| o.decision).unwrap_or(r.decision);
            let enabled = ov.and_then(|o| o.enabled).unwrap_or(true);
            serde_json::json!({
                "id": r.id,
                "name": r.name,
                "priority": r.priority,
                "default_decision": r.decision.as_str(),
                "decision": decision.as_str(),
                "enabled": enabled,
                "overridden": ov.is_some(),
                "match": match_summary(&r.r#match),
                "reason": r.reason,
            })
        })
        .collect();

    let presets: Vec<_> = crate::policy::list_presets()
        .iter()
        .map(|p| serde_json::json!({"name": p.name, "description": p.description}))
        .collect();

    Json(serde_json::json!({
        "active_preset": ps.active_preset,
        "enforce": resolved.enforce,
        "default_policy": resolved.default_policy.as_str(),
        "presets": presets,
        "categories": POLICY_CATEGORIES,
        "decisions": ["allow", "warn", "deny"],
        "preset_rules": preset_rules,
        "custom_rules": ps.custom_rules,
    }))
}

/// `POST /api/policy/instance` {plugin_id, role, preset, reason, expires_in_secs?}
///
/// Grant one member a preset in place of the local baseline — the operator's scoped exception,
/// so unblocking one agent no longer means setting the whole society permissive.
///
/// Witnessed, because this is the only control in the system that can WIDEN what an agent may
/// do. A tightening that goes unrecorded is an inconvenience; a loosening that goes unrecorded
/// is an unexplained capability in the chain later.
async fn policy_set_instance_grant(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    use crate::server::state::InstanceGrant;
    let sv = |k: &str| {
        body.get(k)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let (plugin_id, role, preset, reason) =
        (sv("plugin_id"), sv("role"), sv("preset"), sv("reason"));
    if plugin_id.is_empty() || role.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "plugin_id and role are required"})),
        );
    }
    if !crate::policy::is_preset_name(&preset) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": format!("unknown preset: {preset}")})),
        );
    }
    // A reason is REQUIRED to widen, mirroring the escalation channel where approving needs a
    // stated why and refusing does not. Revocation (DELETE) needs none: tightening back toward
    // the baseline is the safe direction and should never be friction.
    if reason.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "reason is required — a grant is an exception to society law and the \
                          record has to say why it was made"
            })),
        );
    }
    let now = crate::server::gate_escalation::now_secs();
    let expires_in = body.get("expires_in_secs").and_then(|v| v.as_u64());
    // checked (nomad on #1430): `now + s` panicked in debug and wrapped in release on a huge `s`,
    // making a grant already expired while the reply said it was kept until its expiry
    let expires_at = match expires_in.map(|s| now.checked_add(s)) {
        None => None,
        Some(Some(e)) => Some(e),
        Some(None) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "expires_in_secs is out of range"})),
            );
        }
    };

    let mut s = state.lock().await;

    // THE DIRECTION DECIDES THE STORE (dp, 2026-08-01). Each half already had the right
    // mechanism; what was missing was routing to it.
    //
    //   TIGHTENING -> vault instance overlay. Persists across restarts and folds strictest-wins
    //                 with everything else, which is exactly what a restriction should do. A
    //                 member restricted for cause must not be freed by a reboot.
    //   LOOSENING  -> in-memory grant. Substitutes the local baseline and dies with the daemon,
    //                 so a permission nobody remembers to revoke expires on its own. ONE amendment
    //                 (dp, 2026-10-28, #1306 option 2): a loosening WITH an expiry is also kept in
    //                 the vault until that expiry, because a deploy's restart was revoking it hours
    //                 early. Its end is still the operator's own bound, never inattention.
    //
    // Sending a tightening through the memory path would have made restrictions evaporate on
    // restart; sending a loosening through the vault would have made permissions permanent and
    // written to disk. Same control, opposite correct answers.
    let loosening = s.is_loosening(&preset);
    // the durable kind is bounded (nomad's HOLD on #1430): a loosening that survives restarts may
    // not outlast MAX_EXPIRING_LOOSENING_SECS. Refused, not clamped, so the operator knows.
    let ceiling = crate::server::state::MAX_EXPIRING_LOOSENING_SECS;
    if loosening && expires_in.is_some_and(|s| s > ceiling) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": format!("a loosening that survives restarts may last at most {ceiling} s ({} days); \
                                  ask for that or less, or make it a standing grant on the standing surface",
                                 ceiling / 86400),
                "max_expires_in_secs": ceiling,
            })),
        );
    }
    // What this grant replaces, for the undo below if it cannot be recorded (#1131 class A, the
    // sibling the `let _` sweep missed: this route kept a failed append as an empty hash).
    let key = (plugin_id.clone(), role.clone());
    let previous_grant = s.instance_grants.get(&key).cloned();
    let previous_policy = s.vault.policy().clone();
    let durability = if loosening {
        s.instance_grants.insert(
            (plugin_id.clone(), role.clone()),
            InstanceGrant {
                preset: preset.clone(),
                granted_by: "operator".to_string(),
                granted_at: now,
                reason: reason.clone(),
                expires_at,
            },
        );
        // #1306 (dp, 2026-10-28, option 2): a loosening WITH an expiry is kept in the vault too, so a
        // deploy's restart does not revoke it before the operator's own bound; one without stays
        // memory-only. Rewritten on every loosening, so a grant replaced by one without an expiry
        // leaves the document as well. A write that fails undoes the grant: nothing half-durable.
        let rows = s.expiring_grant_rows(None);
        if let Err(e) = s.save_expiring_grants(&rows) {
            match previous_grant.clone() {
                Some(g) => { s.instance_grants.insert(key.clone(), g); }
                None => { s.instance_grants.remove(&key); }
            }
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": format!("vault write failed ({e}); the grant is undone and nothing changed")})),
            );
        }
        if expires_at.is_some() {
            "vault until its expiry — a daemon restart does not revoke it; it lapses at expires_at"
        } else {
            "memory-only — a daemon restart revokes it (set an expiry to keep it across restarts)"
        }
    } else {
        // A tightening is expressed as the preset's own rules laid over this member, so it
        // composes with society law by the ordinary fold rather than replacing it.
        let rules = crate::policy::get_preset(&preset)
            .map(|p| p.config.rules)
            .unwrap_or_default();
        if let Err(e) = s.vault.set_instance_overlay(&plugin_id, &role, rules) {
            // Fail LOUD. A tightening that silently did not persist is the worst outcome
            // available here: the operator believes a member is restricted, the UI shows the
            // restriction until the next restart, and then it is simply gone.
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": format!("vault write failed: {e}")})),
            );
        }
        s.reload_policy();
        "vault — survives a daemon restart"
    };
    let entry = match s.append_chain(
        "policy_instance_grant",
        serde_json::json!({
            "plugin_id": plugin_id,
            "subject_instance_lct": s.member_lct(&plugin_id),
            "role": role,
            "preset": preset,
            "reason": reason,
            "expires_at": expires_at,
            "granted_by": "operator",
            "via": "operator_session",
            "direction": if loosening { "loosening" } else { "tightening" },
            "durability": durability,
        }),
    ) {
        Ok(e) => e,
        Err(e) => {
            // Recorded or undone: put back exactly what was there.
            let undone = if loosening {
                match previous_grant {
                    Some(g) => { s.instance_grants.insert(key, g); }
                    None => { s.instance_grants.remove(&key); }
                }
                // and the vault back to what memory now holds (#1306)
                let rows = s.expiring_grant_rows(None);
                s.save_expiring_grants(&rows).map_err(|e| e.to_string())
            } else {
                let r = s.vault.set_policy(previous_policy);
                s.reload_policy();
                r.map_err(|e| e.to_string())
            };
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                "error": match undone {
                    Ok(()) => format!("the grant was not recorded ({e}); it is undone and nothing changed"),
                    Err(re) => format!("the grant was not recorded ({e}) AND the tightening could not be \
                                        undone ({re}): the restriction in force is unwitnessed"),
                },
            })));
        }
    };
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "plugin_id": plugin_id,
            "role": role,
            "preset": preset,
            "expires_at": expires_at,
            "witnessEntryHash": entry.hash,
            "direction": if loosening { "loosening" } else { "tightening" },
            "durability": durability,
        })),
    )
}

/// `DELETE /api/policy/instance/:plugin_id/:role` — revoke a grant, returning the member to the
/// society baseline. No reason required: tightening is the safe direction.
async fn policy_revoke_instance_grant(
    State(state): State<SharedState>,
    Path((plugin_id, role)): Path<(String, String)>,
) -> impl IntoResponse {
    let mut s = state.lock().await;
    let key = (plugin_id.clone(), role.clone());
    let had = s.instance_grants.contains_key(&key);
    if had {
        // #1306: the vault FIRST, without this grant. A revoke whose vault write failed would come
        // back at the next restart, so it is refused before anything is recorded or removed.
        let prior_rows = s.expiring_grant_rows(None);
        let rows = s.expiring_grant_rows(Some(&key));
        if let Err(e) = s.save_expiring_grants(&rows) {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                "error": format!("the revoke could not be written to the vault ({e}); the grant is still in force — retry"),
            })));
        }
        // Witness, then remove — removing from memory cannot fail, so the order is exact, and a
        // revoke that cannot be recorded is refused (the scope revoke's rule), never left
        // unwitnessed (#1131 class A); the vault is put back to what is still in force.
        if let Err(e) = s.append_chain(
            "policy_instance_grant_revoked",
            serde_json::json!({
                "plugin_id": plugin_id,
                "subject_instance_lct": s.member_lct(&plugin_id),
                "role": role,
                "via": "operator_session",
            }),
        ) {
            if let Err(e2) = s.save_expiring_grants(&prior_rows) {
                // the safe direction (the grant is lost at the next restart, not kept), but said
                tracing::warn!("revoke unrecorded and the vault could not be restored ({e2:#}): \
                                the grant stays in force until the next restart only");
            }
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                "error": format!("the revoke could not be recorded ({e}); the grant is still in force — retry"),
            })));
        }
        s.instance_grants.remove(&key);
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({"ok": true, "revoked": had})),
    )
}

/// `GET /api/scope/requests` — every scope request, newest first, with everything needed to rule.
///
/// Carries the member's stated reason inline rather than an id the operator must go look up.
/// dp, 2026-08-02: *"the escalations currently don't provide enough information to actually make
/// an informed decision. that's a real issue."* A decision surface that shows only WHO and WHAT
/// invites approval-by-fatigue; the WHY is the field the ruling is actually about.
async fn scope_list_requests(State(state): State<SharedState>) -> impl IntoResponse {
    let now = crate::server::gate_escalation::now_secs();
    let s = state.lock().await;
    let mut all: Vec<&crate::server::state::ScopeRequest> = s.scope_requests.values().collect();
    all.sort_by_key(|r| std::cmp::Reverse(r.requested_at));
    let items: Vec<serde_json::Value> = all
        .iter()
        .map(|r| {
            serde_json::json!({
                "request_id": r.id,
                "plugin_id": r.plugin_id,
                "role": r.role,
                "path": r.path,
                "reason": r.reason,
                "status": r.status(now),
                "requested_at": r.requested_at,
                "expires_at": r.expires_at,
                "decided_by": r.decided_by,
                "decided_at": r.decided_at,
                "decision_reason": r.decision_reason,
                // 2026-10-05: what the gate refused, when the gate opened it.
                "origin": if r.ext.gate.is_some() { "gate_deny" } else { "member_request" },
                "gate": r.ext.gate,
                "once": r.ext.once,
                "spent_at": r.ext.spent_at,
                "grant_path": r.reach_path(),
                "recursive": r.recursive,
                "invited_peers": r.ext.invited_peers,
                "peer_basis": r.ext.peer_basis,
                // #1287 part 2: what a surface may offer, from the decide endpoint's own source.
                "enumerable": !crate::server::state::is_unpriceable_scope_path(&r.path),
                "allowed_decisions": crate::server::state::scope_allowed_decisions(
                    &r.path, r.ext.gate.as_ref().is_some_and(|g| !g.act_digest.is_empty())),
            })
        })
        .collect();
    let pending = items.iter().filter(|i| i["status"] == "pending").count();
    (
        StatusCode::OK,
        Json(serde_json::json!({"requests": items, "pending": pending})),
    )
}

/// `POST /api/scope/decide` {request_id, granted, reason?, expires_in_secs?, standing?}
///
/// The operator's answer. Plain grants are memory-only and time-bounded; refusals are recorded
/// with the same weight, because a channel that only remembers its approvals cannot show that it
/// was ever used as a filter.
///
/// `standing: true` PROMOTES the grant into the durable store (Sprint F R1, dp 2026-08-14):
/// the same ask/answer shape, the same operator wall, but the grant is written to the vault's
/// standing-scope document and survives a restart. `expires_in_secs` then bounds the STANDING
/// grant when given; absent, the grant is durable until revoked (`/api/scope/standing/revoke`)
/// — which is exactly the trade the asymmetry doc records: durability in exchange for an
/// explicit revoke verb, a generation counter, and disclosure in the hashed operating law.
async fn scope_decide(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    scope_decide_as(state, body, ScopeDecider::operator()).await
}

/// WHO rules a scope request, carried into every record the ruling writes.
///
/// dp, 2026-10-05: *"scope escalations should go to peers not to me."* A gate-opened scope
/// request is decided by a NOT-SAME PEER (`hestia_scope_peer_decide`, eligibility by
/// `arbiter::eligibility_for`); the operator keeps the override through this HTTP surface. Both
/// land through ONE decision function so the duration / breadth / once rules cannot drift
/// between them, and the record names the decider, its channel and — for a peer — its NOT-SAME
/// basis.
#[derive(Debug, Clone)]
pub(crate) struct ScopeDecider {
    /// `operator`, or `peer:<member>`.
    pub by: String,
    /// `operator_session` | `peer_not_same`.
    pub via: &'static str,
    /// For a peer: `{"arbiter", "asker", "asker_basis", "independence"}`.
    pub basis: Option<serde_json::Value>,
}

impl ScopeDecider {
    pub(crate) fn operator() -> Self {
        Self { by: "operator".into(), via: "operator_session", basis: None }
    }
}

/// Read an optional `modes` field (#1345): absent = all four, today's meaning; present must be a
/// non-empty subset of `r w e d`. A malformed value is a 400, never a guess, because guessing
/// either way would put a grant in the store nobody chose.
fn modes_arg(body: &serde_json::Value)
    -> Result<crate::server::grant_modes::Modes, (StatusCode, Json<serde_json::Value>)> {
    match body.get("modes") {
        None | Some(serde_json::Value::Null) => Ok(crate::server::grant_modes::Modes::ALL),
        Some(serde_json::Value::String(m)) => crate::server::grant_modes::Modes::parse(m)
            .map_err(|e| (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": e})))),
        Some(_) => Err((StatusCode::BAD_REQUEST, Json(serde_json::json!({
            "error": "modes must be a string of r, w, e, d (e.g. \"r\" or \"rw\")"
        })))),
    }
}

pub(crate) async fn scope_decide_as(
    state: SharedState,
    body: serde_json::Value,
    decider: ScopeDecider,
) -> (StatusCode, Json<serde_json::Value>) {
    use crate::server::state::SCOPE_GRANT_TTL_SECS;
    let request_id = body
        .get("request_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let standing = body.get("standing").and_then(|v| v.as_bool()).unwrap_or(false);
    // Exact by default (dp, 2026-09-08). A member may ASK for a subtree; the decider must say
    // whether to honor that or narrow it to exact. Omitting the flag never infers a widening.
    let recursive_arg = body.get("recursive").and_then(|v| v.as_bool());
    let recursive = recursive_arg.unwrap_or(false);
    // ONE-TIME (2026-10-05; PRD_ALLOWLISTS §5's first duration): approve exactly the act the
    // gate refused, once, inside the claim window. Not a grant of reach — never served as
    // policy; only `hestia_scope_claim` spends it, and only for that act.
    let once = body.get("once").and_then(|v| v.as_bool()).unwrap_or(false);
    // WHAT THE GRANT LETS THE MEMBER DO (#1345), the decider's choice like `recursive`.
    let modes = match modes_arg(&body) {
        Ok(m) => m,
        Err(e) => return e,
    };
    // BREADTH (2026-10-05, #1022's operator half): the path the grant reaches from — the asked
    // path, or an ANCESTOR of it the operator chose (then necessarily recursive: an exact grant
    // on an ancestor does not reach the asked path). Absent = exactly the asked path.
    let grant_path_arg: Option<String> = body
        .get("grant_path")
        .and_then(|v| v.as_str())
        .map(|p| crate::server::state::normalize_scope_path(p))
        .filter(|p| !p.is_empty());
    let granted = match body.get("granted").and_then(|v| v.as_bool()) {
        Some(g) => g,
        // No default. An absent verdict is not a deny and not an approve — it is a malformed
        // call, and guessing either way would put a ruling in the chain that nobody made.
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "granted must be explicitly true or false"})),
            );
        }
    };
    let reason = body
        .get("reason")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    // Same asymmetry as every other control here: widening needs a stated why, narrowing does
    // not. Refusing is the safe direction and must never carry more friction than approving.
    if granted && reason.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "reason is required to grant — this widens what a member can reach, and \
                          a widening whose rationale is not recorded is indistinguishable \
                          afterwards from a misconfiguration"
            })),
        );
    }
    // A STANDING REFUSAL is a thing (hestia#1417; this block used to refuse it as "already
    // durable in effect"). It was not durable: a refusal lived only as long as its request's
    // window, and a re-ask filed a new record and a new operator card every 8 h. Measured on one
    // member and one path, 2026-10-24..27: 87 refused acts, 17 request ids. With `standing`, the
    // refusal is written to the vault beside the standing grants, the gate answers from it and
    // opens nothing, and only the operator can lift it. It needs a reason: the member reads it
    // on every re-ask, and "refused, no reason given" is what taught the member to re-ask.
    if standing && !granted && reason.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "reason is required to make a refusal standing — the member reads it \
                          on every re-ask, and it is the one thing that can end the re-asking"
            })),
        );
    }
    if once && (!granted || standing || recursive || grant_path_arg.is_some() || !modes.is_all()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "once:true approves ONE act exactly as it was refused — it is a grant, \
                          never standing, never recursive, and has no breadth or modes to choose"
            })),
        );
    }
    let now = crate::server::gate_escalation::now_secs();
    let window = if once {
        // The claim window is the gate escalations' own constant, so a one-time scope approval
        // dies on the same clock a one-time governance approval does.
        crate::server::gate_escalation::APPROVAL_CLAIM_WINDOW_SECS
    } else {
        body.get("expires_in_secs").and_then(|v| v.as_u64()).unwrap_or(SCOPE_GRANT_TTL_SECS)
    };
    // The STANDING expiry is different on purpose: given a window, it is bounded by it;
    // absent one, it is durable until revoked — `None`, never a silent default TTL, because
    // "standing" with an invisible 8h fuse would teach operators the store lies.
    let standing_expires_at: Option<u64> = if standing {
        body.get("expires_in_secs").and_then(|v| v.as_u64()).map(|w| now + w)
    } else {
        None
    };

    let mut s = state.lock().await;
    let Some(req) = s.scope_requests.get(&request_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "no such scope request"})),
        );
    };
    // An expired or already-decided request is not re-openable here. Re-deciding one would let a
    // refusal become an approval with no new ask on the record, which is precisely the shape the
    // escalation store refuses for the same reason.
    let status = req.status(now);
    if status != "pending" {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": format!("request is {status}, not pending — a new request is the way \
                                  back in, so the ask and its answer stay paired"),
            })),
        );
    }
    let (plugin_id, path, ask) = (req.plugin_id.clone(), req.path.clone(), req.reason.clone());
    let gate_origin = req.ext.gate.clone();
    if granted && !once && recursive_arg.is_none() && req.recursive {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "this request asks for recursive reach; set recursive:true to honor it \
                          or recursive:false to narrow it to the exact path"
            })),
        );
    }
    let recursive = recursive_arg.unwrap_or(if granted { false } else { req.recursive });
    // WHICH KINDS this request accepts comes from `scope_allowed_decisions` — the same function
    // every operator surface reads its offer from (`allowed_decisions` on the snapshot, the
    // request listing and the ledger), so a button the UI renders is one this check admits
    // (#1287 part 2: dp clicked a plain grant on an unenumerated request and learnt the rule
    // from this error).
    let kind = crate::server::state::scope_decision_kind(granted, once, standing);
    let allowed = crate::server::state::scope_allowed_decisions(
        &path, gate_origin.as_ref().is_some_and(|g| !g.act_digest.is_empty()));
    if !allowed.contains(&kind) {
        let error = if kind == "once" && gate_origin.is_some() {
            "a one-time approval needs the gate's complete-act authorization digest, which this \
             deny record does not carry. Grant it for the session or standing instead"
        } else if kind == "once" {
            "a one-time approval binds to the act the gate refused, and this request was filed by \
             the member — it names no act. Grant it for the session or standing instead"
        } else {
            // An UNENUMERATED act (dp, 2026-10-10, #1232 narrowed): the gate could not
            // enumerate what it reaches, so the request names the act, not a path. ONCE (that
            // act, exactly) or refuse — a session or standing grant would have to name a path
            // nobody knows.
            "the gate could not enumerate what this act reaches (an expansion decides it), so \
             there is no path a session or standing grant could name: approve it ONCE (this \
             act, exactly) or refuse it"
        };
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": error, "kind": kind, "allowed_decisions": allowed})),
        );
    }
    // The breadth, validated against the ASKED path: equal, or an ancestor at a separator.
    let reach_path: String = match grant_path_arg.as_deref() {
        None => path.clone(),
        Some(gp) if gp == path => path.clone(),
        Some(gp) => {
            let is_ancestor = gp.starts_with('/')
                && gp != "/"
                && crate::server::standing_scope::covers_path(gp, true, &path);
            if !is_ancestor {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "error": format!("grant_path must be the asked path ({path}) or a \
                                          directory above it (and never the root); got {gp}")
                    })),
                );
            }
            if !recursive {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "error": "a grant on a directory ABOVE the asked path must be recursive — \
                                  an exact grant there would not reach what was asked"
                    })),
                );
            }
            gp.to_string()
        }
    };
    // A glob reach (`dir/*`) is covered only by a recursive grant; an exact grant would be
    // spent without ever admitting the act, so it is refused here with the reason.
    if granted && !once && !recursive && gate_origin.as_ref().is_some_and(|g| g.subtree) {
        let once_alternative = if gate_origin.as_ref().is_some_and(|g| !g.act_digest.is_empty()) {
            " (or approve the act once)"
        } else {
            ""
        };
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": format!("the refused act was a glob over this directory; only a \
                                  RECURSIVE grant reaches it{once_alternative}")
            })),
        );
    }
    // A retired id is refused authority through THIS door too, live or standing. A phantom
    // cannot file a request, so this bites only on a retired live seat -- which is the arm the
    // guard exists for, and the one a reviewer probed (cbp, PR #1100).
    if granted {
        if let Some(refusal) = refuse_if_retired(&s, &plugin_id, "a decided request") {
            return refusal;
        }
    }
    let expires_at = if granted {
        now + window
    } else {
        req.expires_at
    };

    // ORDER: WITNESS, THEN WIDEN.
    //
    // The record is written before the grant takes effect, and the grant is applied only if the
    // record committed. The reverse order — which `policy_set_instance_grant` still uses — has a
    // window where a failed chain append leaves a LIVE grant that nothing recorded: the exact
    // shape the accountability block calls an A failure, and the worst version of it, since the
    // unrecorded artifact is a widening of what a member may reach.
    //
    // Nothing observes the entry between the append and the apply — one lock, no await — so a
    // recorded-but-unapplied grant is not reachable either. The residual failure is a panic in
    // between, which leaves a record of a grant that is not live: safe direction, and legible.
    let entry = s.append_chain(
        if granted {
            if standing {
                // A STANDING grant is not in force until the vault write lands, so this first
                // record is an INTENT, not a success (GPT review of #462). Naming it
                // `scope_granted` here — as it was — meant a failed commit below left the
                // chain asserting a durable grant that never existed, and every reader,
                // including the reputation fold, would believe it. The success record is
                // appended after the commit, carrying this entry's hash as `intent`.
                //
                // A MEMORY-ONLY grant keeps the single `scope_granted`: its only "apply" step
                // is the in-memory `scope_requests.get_mut` below, which cannot fail, so there
                // is no window in which the record could outlive the thing it records.
                "scope_grant_intent"
            } else {
                "scope_granted"
            }
        } else {
            "scope_refused"
        },
        serde_json::json!({
            "request_id": request_id,
            "plugin_id": plugin_id,
            "subject_instance_lct": s.member_lct(&plugin_id),
            "path": path,
            // The ask travels with the answer. A ruling that records only the verdict leaves a
            // reader to reconstruct what was asked from a separate entry — and the pairing is
            // the whole evidentiary value of the record.
            "requested_because": ask,
            "decision_reason": reason,
            "granted_by": decider.by,
            "via": decider.via,
            "peer_basis": decider.basis,
            "expires_at": expires_at,
            // The promotion is part of the record, not a separate act: the standing grant's
            // expiry and the generation it will mint travel with the ruling that made it.
            "standing": standing,
            "standing_expires_at": standing_expires_at,
            "recursive": recursive,
            "modes": modes,
            // 2026-10-05: the duration and breadth the operator chose, and what was asked.
            "once": once,
            "grant_path": reach_path,
            "origin": if gate_origin.is_some() { "gate_deny" } else { "member_request" },
            "act_digest": gate_origin.as_ref().map(|g| g.act_digest.clone()),
            "standing_generation": if standing {
                serde_json::json!(s.standing_scope.generation + 1)
            } else {
                serde_json::Value::Null
            },
            "durability": if standing {
                "STANDING — written to the vault's standing-scope document; survives restart; \
                 revocable via /api/scope/standing/revoke; identity.json is untouched"
            } else if once {
                "ONE-TIME — this act, once, inside the claim window; never served as policy; \
                 spent by the gate's hestia_scope_claim"
            } else {
                "memory-only — a daemon restart revokes it; identity.json is untouched"
            },
        }),
    );
    let entry = match entry {
        Ok(e) => e,
        // Fail LOUD and change nothing. A grant that could not be witnessed must not exist:
        // this is the one surface in the system where an unrecorded success is worse than a
        // recorded failure.
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("witness append failed, decision NOT applied: {e}")
                })),
            );
        }
    };

    // The ruling the disposition obligation will anchor to (revised #480 contract:
    // the terminal ruling IS the witness). For a standing grant the INTENT entry is
    // not the terminal fact — the success `scope_granted` below is, and the standing
    // arm replaces this with its hash.
    let mut ruling_hash = entry.hash.clone();

    // THE STANDING WIDENING, applied after its record committed (same order rule as above).
    // The in-memory mutation and the vault write must land together: a grant live in memory
    // but absent from the vault would silently die at the next restart — the exact lie this
    // store exists to end. `commit_standing_scope` persists a CANDIDATE before swapping it
    // live (GPT review of #431, blocker 1: the previous revoke-as-rollback double-moved the
    // generation and, on a replacement, discarded the prior grant), so on a failed vault
    // write the live store is bit-identical to before — generation included.
    //
    // This comment used to end "...and the chain holds a record of a grant that is not live:
    // the safe direction, and legible." That was wrong, and it is corrected rather than
    // deleted because the wrong version is instructive: the record in question was named
    // `scope_granted`, so "legible" was being asked to do a mechanism's job. It is only the
    // safe direction relative to the OTHER ordering (a live grant nothing recorded); against
    // an auditor it is the worse one, because a false `scope_granted` is a phantom widening
    // nothing contradicts. The first record is now an INTENT and the success is appended
    // after the commit, so neither direction can lie.
    // THE STANDING REFUSAL (hestia#1417), applied after its `scope_refused` record committed,
    // the same order rule as the grant below. Nothing widens, so a failed vault write leaves
    // the member exactly where a window-bound refusal would: refused for this request, and
    // free to re-ask after it, which the response says.
    if standing && !granted {
        // What the ask was FOR: a read when the gate opened it for a read-only tool, else every
        // mode (a member-filed ask names no tool; the conservative side). A later standing grant
        // lifts the refusal only when its modes include these (Nova on #1418).
        let asked = match gate_origin.as_ref() {
            Some(g) if crate::server::handler::READ_ONLY_PATH_TOOLS.contains(&g.tool.as_str()) =>
                crate::server::grant_modes::Modes::READ,
            _ => crate::server::grant_modes::Modes::ALL,
        };
        let refusal = crate::server::standing_scope::StandingRefusal {
            member: plugin_id.clone(),
            path: path.clone(),
            recursive,
            refused_at: now,
            refused_by: decider.by.clone(),
            reason: reason.clone(),
            request_id: Some(request_id.clone()),
            modes: Some(asked),
        };
        if let Err(e) = s.commit_standing_scope(|st| {
            st.refusals.retain(|r| !(r.member == refusal.member && r.path == refusal.path));
            st.refusals.push(refusal);
            st.generation += 1;
        }) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("the refusal was recorded for this request, but could NOT be \
                                      made standing — vault write failed ({e}); re-decide a later \
                                      ask with standing:true to retry"),
                    "witnessEntryHash": entry.hash,
                })),
            );
        }
    }

    if standing && granted {
        // Snapshot for rollback (revised #480 review, blocker 3): the SUCCESS
        // witness below is part of the grant's finality. If it fails after the
        // commit landed, the grant must NOT stay live — permission in force,
        // requester uninformed, projector without a terminal source is the
        // escalation defect one door over. A whole-store snapshot, not
        // `revoke(member, path)`: a decide can REPLACE an existing grant on the
        // same path, and revoking would destroy the predecessor along with the
        // new grant; restoring the snapshot loses neither.
        let standing_prior = s.standing_scope.clone();
        let grant = crate::server::standing_scope::StandingGrant {
            member: plugin_id.clone(),
            // The breadth the decider chose (the asked path or a directory above it).
            path: reach_path.clone(),
            granted_at: now,
            // `operator`, or `peer:<member>` — the record names who ruled.
            granted_by: decider.by.clone(),
            reason: reason.clone(),
            expires_at: standing_expires_at,
            request_id: Some(request_id.clone()),
            recursive,
            modes,
        };
        if let Err(e) = s.commit_standing_scope(|st| st.add(grant)) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!(
                        "standing grant NOT applied — vault write failed ({e}); the live store \
                         is untouched (the candidate was persisted first), re-decide to retry"
                    ),
                    // The chain holds the INTENT and no `scope_granted`, so nothing reads this
                    // member as holding the path. That is the whole reason the first record is
                    // named for an attempt rather than an outcome.
                    "state": "the chain holds the INTENT and no scope_granted",
                    "intentEntryHash": entry.hash,
                })),
            );
        }
        // SUCCESS — appended only now, when the grant is really durable. Carries the intent's
        // hash so the pair is joinable, and the generation the commit actually produced rather
        // than the `+1` the intent could only predict.
        let success = match s.append_chain(
            "scope_granted",
            serde_json::json!({
                "request_id": request_id,
                "plugin_id": plugin_id,
                "subject_instance_lct": s.member_lct(&plugin_id),
                "path": reach_path,
                "asked_path": path,
                "recursive": recursive,
                "decision_reason": reason,
                "granted_by": decider.by,
                "via": decider.via,
                "peer_basis": decider.basis,
                "origin": if gate_origin.is_some() { "gate_deny" } else { "member_request" },
                "standing": true,
                "standing_expires_at": standing_expires_at,
                "standing_generation": s.standing_scope.generation,
                "intent": entry.hash,
            }),
        ) {
            Ok(e) => e,
            Err(e) => {
                // Roll the grant back THROUGH the commit path, so memory and the
                // vault's standing-scope document move together and the store is
                // bit-identical to before the decide — generation included. If
                // THAT write fails the grant is live with no terminal record:
                // the dire case, said as loudly as this surface can say it.
                return match s.commit_standing_scope(|st| *st = standing_prior) {
                    Ok(()) => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({
                            "error": format!(
                                "decision NOT applied — the terminal scope_granted append \
                                 failed ({e}); the standing grant was ROLLED BACK (live store \
                                 and vault), the chain holds only the intent. Re-decide to retry."
                            ),
                            "state": "grant NOT in force; chain holds the intent of a \
                                      rolled-back decision",
                            "intentEntryHash": entry.hash,
                        })),
                    ),
                    Err(rb) => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({
                            "error": format!(
                                "THE STANDING GRANT IS LIVE but its success record could not be \
                                 appended ({e}) AND the rollback failed ({rb}). Revoke via \
                                 /api/scope/standing/revoke or repair the chain — do not assume \
                                 the grant is absent because the confirmation is."
                            ),
                            "state": "grant IS in force; chain holds only the intent",
                            "intentEntryHash": entry.hash,
                        })),
                    ),
                };
            }
        };
        // The TERMINAL ruling for a standing grant is this success entry, not the
        // intent: the disposition's obligation key must name the record that says
        // the grant is in force.
        ruling_hash = success.hash;
    }

    if let Some(req) = s.scope_requests.get_mut(&request_id) {
        req.granted = Some(granted);
        req.decided_by = Some(decider.by.clone());
        req.ext.peer_basis = decider.basis.clone();
        req.decided_at = Some(now);
        req.decision_reason = if reason.is_empty() {
            None
        } else {
            Some(reason.clone())
        };
        req.expires_at = expires_at;
        req.recursive = recursive;
        req.ext.modes = modes;
        req.ext.once = granted && once;
        req.ext.granted_path = (granted && reach_path != path).then(|| reach_path.clone());
    }

    // #459: the decision's RETURN EDGE. The requester filed through MCP and until
    // now had no way to learn the answer short of polling — a granted or refused
    // ask read exactly like a pending one. Revised #480 contract: the ruling entry
    // IS the witness, so the obligation anchors to its hash directly; a failed
    // ensure is warned about inside `ensure_disposition`, not returned — the
    // decision landed, and the cursor projector retries the notification half.
    let disposition_notice_id = super::handler::ensure_disposition(
        &s,
        &plugin_id,
        &format!("hestia://scope/{request_id}"),
        &ruling_hash,
    );

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "request_id": request_id,
            "granted": granted,
            "path": path,
            "grant_path": reach_path,
            "recursive": recursive,
            "once": once,
            "expires_at": expires_at,
            "standing": standing,
            "standing_expires_at": standing_expires_at,
            "generation": if standing { serde_json::json!(s.standing_scope.generation) } else { serde_json::Value::Null },
            "witnessEntryHash": entry.hash,
            "disposition_notice_id": disposition_notice_id,
        })),
    )
}

/// `POST /api/scope/grant` {plugin_id, path, reason, expires_in_secs?, grant_ahead_of_connect?}
///
/// An unknown `plugin_id` is refused (409, nothing written) unless `grant_ahead_of_connect` is
/// the boolean `true` (#1067). The flag registers NOTHING: no member is minted, and the 200
/// still says `member_known: false`. It only says the operator meant it.
///
/// THE OPERATOR'S OWN GRANT — no `request_id`, because no member asked.
///
/// dp, 2026-08-15: *"i still don't have a way of actually granting scope."* This is why.
/// `/api/scope/decide` is the only widening door that existed, and it opens with
/// `scope_requests.get(&request_id)` — it can only ANSWER an ask. So the operator could
/// ratify a member's request and could not originate a grant, and the fleet reached a state
/// no one intended: every member's authoritative envelope empty after a restart, the remedy
/// (`hestia_request_scope`) itself denied by the empty envelope it exists to fill, and the
/// operator holding no verb that could break the cycle from outside it. The one grant that
/// did land only landed because a member routed around its own gate to file the ask.
///
/// That is not a missing convenience, it is backwards against this society's own rule that
/// **only an operator-walled act may compose upward; admission may only narrow**. Making the
/// operator's composing power conditional on a member first failing makes it derivative of a
/// member act — the operator could ratify, never originate. This verb restores the direction.
///
/// **It is its own act, not a synthesized ask.** The obvious shortcut — mint a fake
/// `ScopeRequest` and immediately decide it — would put a request in the chain that no member
/// made, and every later reader of that record would mis-attribute the asking. So this appends
/// `scope_granted` with `request_id: null` and `origin: "operator_initiated"`: a reader can
/// always tell a grant that answered someone from a grant the operator chose to make.
///
/// **It mints a STANDING grant, and only a standing grant.** Live grants are rows in
/// `scope_requests` (see `live_scope_grants`), so a memory-only version would need exactly the
/// fake ask this refuses to write. That constraint points the right way: a proactive grant
/// should outlive a restart. The memory-only form exists because it answers a time-bounded
/// ask; this one answers nothing, so it is durable until revoked, or until `expires_in_secs`
/// if the operator wants it bounded — and a bounded STANDING grant still survives a restart,
/// which is strictly better than what the fleet has been losing on every deploy.
/// Write a member's configuration into the vault, and render it in the same act.
///
/// The missing half of #898: the substrate could render and verify, but nothing could put a
/// document there, so the vault was authoritative over content only a Rust test could create. A
/// mechanism whose authority cannot be written to is not yet the source of truth for anything.
///
/// VALIDATED BEFORE IT IS STORED, not only before it is rendered. Storing content that cannot
/// render would leave the vault holding an authority that produces a permanent finding and no
/// artifact — an unbacked projection one layer up, where nothing can quarantine it.
/// `POST /api/config/seed` — initialise an EMPTY seat-config namespace in ONE act.
///
/// WHY A SEPARATE DOOR AND NOT A LOOP OVER `config_put_seat`. A client that reads the
/// namespace, finds it empty and then writes N documents has two failure classes it cannot
/// repair: another writer can occupy the namespace between the read and the writes, and a
/// failure after the first document leaves a namespace that is neither empty nor complete.
/// The second is the worse one, because the ratchet that makes seeding safe — write only into
/// an empty namespace — then refuses to touch the half-state forever. The bootstrap's own
/// guard would strand the box it exists to rescue (#987 review).
///
/// So the whole act happens here, under one lock: verify emptiness, validate and render
/// EVERY proposed document, then commit them as a single vault write. A failure before the
/// commit leaves the namespace byte-identical; a concurrent writer makes this refuse cleanly
/// with what it found. One intent row, one authority result row, and one projection-readiness
/// observation, not one pair per document — the chain should say "this box was initialised",
/// because that is the act.
///
/// It seeds DESCRIPTION. Nothing here grants: the documents are seat layout and society
/// facts, and every authority surface (scope, standing scope, operator sets) is untouched and
/// unreadable from this handler.
///
/// `"mode": "add_missing"` (#1186). The empty-namespace ratchet seeds a box ONCE, so a harness
/// installed after that first seed never got a document: on thor, codex and kimi-code were
/// registered, hooked and green for a day while every allowed act they took returned
/// `config.unbacked`, until dp wrote their documents by hand. This mode is the same act with a
/// per-member compare instead of a namespace-wide one: every proposed member must be ABSENT from
/// the vault, under the same lock, or nothing is written. It never modifies a document an operator
/// wrote; a present member is refused by name. Still all-or-nothing, still one intent and one
/// result row, still description only.
async fn config_seed_seats(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    use super::seat_config as sc;

    let add_missing = match body.get("mode").and_then(|v| v.as_str()) {
        None | Some("namespace_empty") => false,
        Some("add_missing") => true,
        Some(other) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": format!(
                        "mode {other:?} is not a seed mode; use \"namespace_empty\" (the default) \
                         or \"add_missing\""
                    )
                })),
            );
        }
    };

    let proposed = match body.get("documents").and_then(|v| v.as_object()) {
        Some(map) if !map.is_empty() => map.clone(),
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": "documents is required and must be a non-empty object of \
                              member -> {env, note}"
                })),
            );
        }
    };

    // PARSE AND VALIDATE EVERYTHING BEFORE ANYTHING IS WRITTEN. The commit below is one
    // vault save; the point of validating first is that the save is then the only thing that
    // can fail, and it fails whole.
    let mut parsed: Vec<(String, sc::SeatConfig)> = Vec::new();
    for (member, value) in proposed.iter() {
        let member = member.trim().to_string();
        if member.is_empty()
            || member.contains('/')
            || member.contains('\\')
            || member.contains("..")
            || member.starts_with('.')
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": format!(
                        "member {member:?} becomes a filename and may not be empty or contain a \
                         path separator, a parent reference, or a leading dot"
                    )
                })),
            );
        }
        let cfg: sc::SeatConfig = match serde_json::from_value(value.clone()) {
            Ok(c) => c,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "error": format!("document for {member:?} does not parse: {e}")
                    })),
                );
            }
        };
        if let Err(msg) = cfg.validate() {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": format!("{member}: {msg}")})),
            );
        }
        if let Err(msg) = sc::validate_attribution(&member, &cfg) {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": format!("{member}: {msg}"), "attribution": true})),
            );
        }
        parsed.push((member, cfg));
    }
    parsed.sort_by(|a, b| a.0.cmp(&b.0));

    // A SEAT MAY NOT RESTATE A SHARED KEY — checked against the set being seeded in the same
    // act, since there is no earlier one to check against.
    let shared_proposed = parsed
        .iter()
        .find(|(m, _)| sc::is_shared(m))
        .map(|(_, c)| c.clone());
    for (member, cfg) in &parsed {
        if sc::is_shared(member) {
            continue;
        }
        let owned = sc::keys_owned_by_shared(shared_proposed.as_ref(), cfg);
        if !owned.is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": format!(
                        "{member} restates keys {owned:?} that the shared set in this same seed \
                         already owns; every seat inherits them"
                    ),
                    "shared_keys": owned,
                })),
            );
        }
    }

    let mut encoded: Vec<(String, Vec<u8>)> = Vec::new();
    for (member, cfg) in &parsed {
        match serde_json::to_vec(cfg) {
            Ok(b) => encoded.push((member.clone(), b)),
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "error": format!("could not serialise {member}: {e}")
                    })),
                );
            }
        }
    }

    let mut s = state.lock().await;

    // THE COMPARE. Under the same lock the commit runs under, so nothing can occupy the
    // namespace between deciding and writing.
    if add_missing {
        let present: Vec<String> = parsed
            .iter()
            .filter(|(m, _)| s.vault.get_document(sc::SEAT_CONFIG_NS, m).is_some())
            .map(|(m, _)| m.clone())
            .collect();
        if !present.is_empty() {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": format!(
                        "add_missing writes only members the vault does not declare; {present:?} \
                         already have a document, and changing one is the operator's act \
                         (PUT /api/config/seat), not a seed's"
                    ),
                    "present": present,
                    "declared": sc::declared_members(&s.vault),
                })),
            );
        }
        // Without a shared set in this seed, a seat is checked against the one the vault holds.
        if shared_proposed.is_none() {
            match sc::load_shared(&s.vault) {
                Some(Ok(shared_now)) => {
                    for (member, cfg) in &parsed {
                        let owned = sc::keys_owned_by_shared(Some(&shared_now), cfg);
                        if !owned.is_empty() {
                            return (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": format!(
                                        "{member} restates keys {owned:?} that the vault's shared \
                                         set owns; every seat inherits them"
                                    ),
                                    "shared_keys": owned,
                                })),
                            );
                        }
                    }
                }
                Some(Err(e)) => {
                    return (
                        StatusCode::CONFLICT,
                        Json(serde_json::json!({
                            "error": format!(
                                "the vault's shared set is unusable ({e}); every seat built on it is \
                                 unbacked, so repair it before adding seats"
                            )
                        })),
                    );
                }
                None => {}
            }
        }
    } else if !sc::namespace_is_empty(&s.vault) {
        let occupied = sc::declared_members(&s.vault);
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "the seat-config namespace is not empty; seeding initialises a box that \
                          has never been configured, and the half it does not know about is a \
                          choice it must not overwrite",
                "declared": occupied,
            })),
        );
    }

    // WITNESS FIRST, and once: the act is "this box was initialised", not N writes. Keys only,
    // never values — a config document can carry a token and the chain never forgets.
    let record = serde_json::json!({
        "members": parsed.iter().map(|(m, _)| m.clone()).collect::<Vec<_>>(),
        "keys": parsed
            .iter()
            .map(|(m, c)| (m.clone(), c.env.keys().cloned().collect::<Vec<_>>()))
            .collect::<std::collections::BTreeMap<_, _>>(),
        "decided_by": "operator",
        "via": "operator_session",
        "precondition": if add_missing { "members_absent" } else { "namespace_empty" },
    });
    let intent = match s.append_chain("config_seed_intent", record.clone()) {
        Ok(e) => e,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("witness append failed, nothing was seeded: {e}")
                })),
            );
        }
    };

    // THE COMMIT. One vault save for every document; on failure the vault is byte-identical
    // and the namespace is still empty, so the next attempt is a clean retry rather than a
    // repair.
    if let Err(e) = s.vault.put_documents(sc::SEAT_CONFIG_NS, &encoded) {
        let _ = s.append_chain(
            "config_seed_failed",
            serde_json::json!({"error": e.to_string(), "intent": intent.hash}),
        );
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": format!("seed NOT committed, the namespace is unchanged: {e}"),
                "intent": intent.hash,
            })),
        );
    }

    // TERMINAL RECORD, before anything is rendered to disk (#1131 class A: it used to be
    // appended after rendering and discarded). If it cannot be written, the seed is undone — the
    // namespace goes back to empty — so no config is in force that the chain holds only an
    // intent for, and nothing was rendered from it.
    let seeded_names: Vec<String> = encoded.iter().map(|(n, _)| n.clone()).collect();
    if let Err(e) = s.append_chain(
        "config_seeded",
        serde_json::json!({
            "members": parsed.iter().map(|(m, _)| m.clone()).collect::<Vec<_>>(),
            "intent": intent.hash,
        }),
    ) {
        let undone = s.vault.remove_documents(sc::SEAT_CONFIG_NS, &seeded_names);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": match undone {
                    Ok(()) => format!("the seed was not recorded ({e}); it is undone and the namespace is back to its prior state"),
                    Err(re) => format!("the seed was not recorded ({e}) AND could not be undone ({re}): the \
                                        seat configs in the vault are unwitnessed"),
                },
                "intentEntryHash": intent.hash,
            })),
        );
    }

    // Render immediately rather than waiting for the worker's next tick. A projection failure
    // does not undo the valid authority commit; the response and its own witness say which half
    // succeeded instead of treating `config_seeded` as evidence that seats can act.
    let members: Vec<String> = parsed
        .iter()
        .map(|(m, _)| m.clone())
        .filter(|m| !sc::is_shared(m))
        .collect();
    let verdicts = super::handler::render_and_verify_seat_configs_as(
        &mut s,
        &members,
        super::handler::ConfigPass::Author,
    );
    let readiness = seed_readiness(&members, &verdicts);
    // A POINT-IN-TIME OBSERVATION, and it says so. This row is what the render found at the
    // moment of the seed; it is never rewritten. What happens to a seat's projection afterwards
    // is witnessed per seat by the render pass (`config_integrity_finding` / `config_miswire`
    // when it is wrong, `config_integrity_resolved` when a later pass verifies it), so a seed
    // that was not ready does not leave `ready: false` as the last word on the chain.
    //
    // RECORDED OR SAID NOT TO BE (NOVA's review of #1665). The seats' readiness is a fact about
    // the disk and stands either way, but a caller must not be told a witnessed readiness exists
    // when the append failed: `readiness_recorded` is false and there is no entry hash.
    let recorded = s.append_chain(
        "config_seed_readiness",
        serde_json::json!({
            "intent": intent.hash,
            "authority_committed": true,
            "ready": readiness.ready,
            "ready_reason": readiness.reason,
            "missing_verdicts": readiness.missing,
            "duplicate_verdicts": readiness.duplicated,
            "verdicts": verdicts,
            "observation": "at_seed",
            "later_state": "per-seat config_integrity_finding / config_miswire / config_integrity_resolved rows",
        }),
    );
    let (readiness_recorded, readiness_hash) = match recorded {
        Ok(entry) => (true, serde_json::json!(entry.hash)),
        Err(e) => {
            tracing::warn!(error = %e, "seed projection readiness could not be witnessed");
            (false, serde_json::Value::Null)
        }
    };

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "authority_committed": true,
            "ready": readiness.ready,
            "ready_reason": readiness.reason,
            "readiness_recorded": readiness_recorded,
            "readinessEntryHash": readiness_hash,
            "seeded": parsed.iter().map(|(m, _)| m.clone()).collect::<Vec<_>>(),
            "verdict": verdicts,
            "not_ready": readiness.not_verified,
            "missing_verdicts": readiness.missing,
            "duplicate_verdicts": readiness.duplicated,
            "intentEntryHash": intent.hash,
        })),
    )
}

/// Whether a seed's projections are ready, judged per seat rather than by counting.
struct SeedReadiness<'a> {
    ready: bool,
    /// One word for why: `verified`, `no_seats`, `missing_verdict`, `duplicate_verdict`,
    /// `not_verified`. The first that applies, in that order of severity of ignorance.
    reason: &'static str,
    /// Verdicts that are not `verified`.
    not_verified: Vec<&'a super::seat_config::ConfigVerdict>,
    /// Seeded seats the render pass returned no verdict for.
    missing: Vec<String>,
    /// Seats the render pass returned more than one verdict for.
    duplicated: Vec<String>,
}

/// Ready means: at least one seat was seeded, and EVERY seeded seat has exactly one verdict and
/// that verdict is `verified`. The first version compared `verdicts.len() == members.len()`,
/// which two verdicts for one seat and none for another satisfy.
fn seed_readiness<'a>(
    members: &[String],
    verdicts: &'a [super::seat_config::ConfigVerdict],
) -> SeedReadiness<'a> {
    use super::seat_config::ConfigVerdict;
    let count = |m: &String| verdicts.iter().filter(|v| v.member() == m).count();
    let missing: Vec<String> = members.iter().filter(|m| count(m) == 0).cloned().collect();
    let duplicated: Vec<String> = members.iter().filter(|m| count(m) > 1).cloned().collect();
    let not_verified: Vec<&ConfigVerdict> = verdicts
        .iter()
        .filter(|v| !matches!(v, ConfigVerdict::Verified { .. }))
        .collect();
    let reason = if members.is_empty() {
        "no_seats"
    } else if !missing.is_empty() {
        "missing_verdict"
    } else if !duplicated.is_empty() {
        "duplicate_verdict"
    } else if !not_verified.is_empty() {
        "not_verified"
    } else {
        "verified"
    };
    SeedReadiness { ready: reason == "verified", reason, not_verified, missing, duplicated }
}

async fn config_put_seat(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    use super::seat_config as sc;

    let member = body
        .get("plugin_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if member.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "plugin_id is required"})),
        );
    }
    // A member id becomes a FILENAME (`<home>/seats/<member>.env`). A separator or a parent
    // reference here would place the artifact outside the render directory, turning a config
    // write into an arbitrary file write on the operator surface.
    if member.contains('/') || member.contains('\\') || member.contains("..") || member.starts_with('.')
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "plugin_id becomes a filename and may not contain a path separator, a \
                          parent reference, or a leading dot"
            })),
        );
    }

    let cfg: sc::SeatConfig = match serde_json::from_value(
        body.get("config").cloned().unwrap_or(serde_json::Value::Null),
    ) {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": format!("config does not parse: {e}")})),
            );
        }
    };
    if let Err(msg) = cfg.validate() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": msg})),
        );
    }
    // WHO this document is for is its name, not a value in it. Refused before the vault holds
    // it, so the authority can never carry a mis-attributed seat (dp, 2026-09-05).
    if let Err(msg) = sc::validate_attribution(&member, &cfg) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": msg, "attribution": true})),
        );
    }

    let bytes = match serde_json::to_vec(&cfg) {
        Ok(b) => b,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": format!("could not serialise config: {e}")})),
            );
        }
    };

    let mut s = state.lock().await;
    let home = s.home.clone();
    let previous: Option<Vec<u8>> = s.vault.get_document(sc::SEAT_CONFIG_NS, &member).map(<[u8]>::to_vec);
    let existed = previous.is_some();
    let writing_shared = sc::is_shared(&member);

    // A SEAT MAY NOT RESTATE A SHARED KEY. The shared set owns the society's facts; a seat
    // document is only what is genuinely per-harness. Refused at the door so a new collision
    // cannot be created (an existing one is reported as `shadowed`, never silently resolved).
    if !writing_shared {
        let shared_now = match sc::load_shared(&s.vault) {
            Some(Ok(c)) => Some(c),
            _ => None,
        };
        let owned = sc::keys_owned_by_shared(shared_now.as_ref(), &cfg);
        if !owned.is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": format!(
                        "keys {:?} belong to the shared set and are inherited by every seat; \
                         remove them from this seat's document (edit `_shared` to change them)",
                        owned
                    ),
                    "shared_keys": owned,
                })),
            );
        }
    }

    // The role the seat RUNS AS, not the one its own document states: a shared HESTIA_ROLE wins
    // over a seat's (`sc::effective`), so the gate and the receipt compare effective authority.
    // For the shared set itself the document IS the effective value of every seat.
    let previous_cfg = previous.as_ref()
        .and_then(|bytes| serde_json::from_slice::<sc::SeatConfig>(bytes).ok());
    let inherited_role = if writing_shared { None } else {
        match sc::load_shared(&s.vault) {
            Some(Ok(c)) => c.env.get("HESTIA_ROLE").cloned(),
            _ => None,
        }
    };
    let previous_role = inherited_role.clone()
        .or_else(|| previous_cfg.as_ref().and_then(|old| old.env.get("HESTIA_ROLE").cloned()));
    let next_role = inherited_role.clone().or_else(|| cfg.env.get("HESTIA_ROLE").cloned());
    let role_changed = previous_role != next_role;
    // A SHARED write moves the effective role of every seat that inherits it, so its receipt
    // names each seat whose effective role moves (NOVA, #1648 updated-head review): a seat's own
    // HESTIA_ROLE stands only where the shared set states none (`sc::effective`).
    let seat_role_transitions: Vec<serde_json::Value> = if !writing_shared { Vec::new() } else {
        sc::declared_members(&s.vault).into_iter()
            .filter(|m| !sc::is_shared(m))
            .filter_map(|m| {
                let own = s.vault.get_document(sc::SEAT_CONFIG_NS, &m)
                    .and_then(|bytes| serde_json::from_slice::<sc::SeatConfig>(bytes).ok())
                    .and_then(|c| c.env.get("HESTIA_ROLE").cloned());
                let before = previous_role.clone().or_else(|| own.clone());
                let after = next_role.clone().or(own);
                (before != after).then(|| serde_json::json!({
                    "member": m, "previous_hestia_role": before, "next_hestia_role": after,
                }))
            })
            .collect()
    };
    // The reason is for THIS act. `note` is stored in the document and the editor opens with it,
    // so the stored note re-sent unchanged is the last change's reason, not this one's.
    let previous_note = previous_cfg.as_ref().map(|old| old.note.trim()).unwrap_or("");
    if role_changed && (cfg.note.trim().is_empty() || cfg.note.trim() == previous_note) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "a new note is required to change HESTIA_ROLE — say why this capacity role \
                          changes authority (the stored note is the previous change's reason)"
            })),
        );
    }

    // WITNESS FIRST, the same ordering as every other authority write here: a failed vault write
    // must not leave the chain silent about an attempted change to what a seat runs with. The
    // record names the KEYS, never the values — a config document can carry a token, and the
    // chain is the one store that never forgets.
    let record = serde_json::json!({
        "member": member,
        "shared": writing_shared,
        "keys": cfg.env.keys().cloned().collect::<Vec<_>>(),
        "previous_hestia_role": previous_role,
        "next_hestia_role": next_role,
        "role_changed": role_changed,
        "hestia_role_inherited": inherited_role.is_some(),
        "seat_role_transitions": seat_role_transitions,
        "note": cfg.note,
        "replaces": existed,
        "decided_by": "operator",
        "via": "operator_session",
    });
    let intent = match s.append_chain("config_seat_write_intent", record.clone()) {
        Ok(e) => e,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("witness append failed, config NOT written: {e}")
                })),
            );
        }
    };

    if let Err(e) = s.vault.put_document(sc::SEAT_CONFIG_NS, &member, bytes) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": format!("config NOT written to the vault: {e}"),
                "intentEntryHash": intent.hash,
            })),
        );
    }

    // TERMINAL RECORD before rendering (#1131 class A: it used to follow the render and be
    // discarded). If it cannot be written, the previous document is put back — or removed if there
    // was none — so the config in force is always one the chain accounts for.
    let mut done = record;
    if let Some(m) = done.as_object_mut() {
        m.insert("intent".into(), serde_json::json!(intent.hash));
    }
    if let Err(e) = s.append_chain("config_seat_written", done) {
        let undone = match previous {
            Some(bytes) => s.vault.put_document(sc::SEAT_CONFIG_NS, &member, bytes),
            None => s.vault.remove_document(sc::SEAT_CONFIG_NS, &member),
        };
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": match undone {
                    Ok(()) => format!("the config write was not recorded ({e}); the previous document is restored"),
                    Err(re) => format!("the config write was not recorded ({e}) AND could not be undone ({re}): \
                                        the seat config in the vault is unwitnessed"),
                },
                "intentEntryHash": intent.hash,
            })),
        );
    }

    // Render immediately rather than waiting for the worker's next tick: an operator who just
    // set a workspace root should not have to guess whether the artifact has caught up. As an
    // AUTHOR pass: render, then verify — the artifact is expected to differ from what it was,
    // and that difference is the operator's act, not drift. A write to the shared set
    // re-renders every seat in the same act, because every seat inherits it.
    let members = if writing_shared {
        let connected: Vec<String> = s.gate_capabilities.keys().into_iter().collect();
        sc::members_to_check(&s.vault, &home, &connected)
    } else {
        vec![member.clone()]
    };
    let verdicts = super::handler::render_and_verify_seat_configs_as(
        &mut s, &members, super::handler::ConfigPass::Author,
    );

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "member": member,
            "shared": writing_shared,
            "replaced": existed,
            // The shared set renders no artifact of its own; its effect is every seat's.
            "artifact": if writing_shared { serde_json::Value::Null } else {
                serde_json::json!(sc::render_path(&home, &member).to_string_lossy())
            },
            "verdict": verdicts,
            "intentEntryHash": intent.hash,
        })),
    )
}

/// `plugin_id` becomes a filename (`<home>/seats/<member>.env`) on the write side, and the same
/// rule holds on the read side so a GET cannot name a document the PUT could never have made.
fn seat_id_is_a_plain_name(member: &str) -> bool {
    !member.is_empty()
        && !member.contains('/')
        && !member.contains('\\')
        && !member.contains("..")
        && !member.starts_with('.')
}

/// What the operator surface says about one seat WITHOUT revealing a value. Shared by the list
/// and the inspect so the two cannot disagree about health.
///
/// Read-only by construction: `verify_one` compares and never writes, and no finding is opened
/// or closed here. The worker and the PUT are the two places that render and witness; a GET
/// that repaired the artifact would be a read with a side effect, and a page refresh would
/// become the drift detector.
fn seat_config_summary(
    s: &super::state::ServerState,
    member: &str,
) -> serde_json::Value {
    use super::seat_config as sc;
    let home = s.home.clone();
    let artifact = sc::render_path(&home, member);
    let declared = s.vault.get_document(sc::SEAT_CONFIG_NS, member).map(|bytes| {
        serde_json::from_slice::<sc::SeatConfig>(bytes)
            .map_err(|e| format!("vault config does not decode as seat config: {e}"))
            .and_then(|c| c.validate().map(|_| c))
    });
    let open_since = s.config_findings_open.get(member).map(|f| f.first_observed_at);
    let live = s.seat_live.get(member).map(|l| {
        serde_json::json!({
            "sha256": l.sha256,
            "expected_sha256": l.expected_sha256,
            "matches_expected": l.matches_expected(),
            "first_seen_at": l.first_seen_at,
            "last_seen_at": l.last_seen_at,
        })
    });
    let shared = sc::load_shared(&s.vault);
    let declared = match (&shared, declared) {
        (Some(Err(e)), Some(_)) => Some(Err(format!("shared set unusable: {e}"))),
        (_, d) => d,
    };
    let shared_ok: Option<&sc::SeatConfig> = match &shared {
        Some(Ok(c)) => Some(c),
        _ => None,
    };
    match declared {
        Some(Ok(cfg)) => {
            let verdict = sc::verify_effective(&home, member, shared_ok, &cfg);
            let (expected_bytes, shadowed) = sc::render_effective(member, shared_ok, &cfg);
            serde_json::json!({
                "member": member,
                "configured": true,
                // What THIS seat carries. The inherited keys are listed apart, so a reader can
                // tell a seat fact from a society fact at a glance.
                "keys": cfg.env.keys().cloned().collect::<Vec<_>>(),
                "inherited": shared_ok.map(|sh| sh.env.keys().cloned().collect::<Vec<_>>()).unwrap_or_default(),
                "shadowed": shadowed,
                "note": cfg.note,
                "artifact": artifact.to_string_lossy(),
                "expected_sha256": sc::sha256_of(expected_bytes.as_bytes()),
                "verdict": verdict,
                "finding_open_since": open_since,
                // What the seat itself last said it was running (#944 liveness). Absent until
                // the seat connects with a digest; `matches_expected` is against the render
                // current at that connect, which is why it is stored rather than recomputed.
                "live": live,
            })
        }
        Some(Err(reason)) => serde_json::json!({
            "member": member,
            "configured": true,
            "keys": [],
            "note": "",
            "artifact": artifact.to_string_lossy(),
            "verdict": {"status": "unbacked", "member": member, "reason": reason},
            "finding_open_since": open_since,
            "live": live,
        }),
        None => serde_json::json!({
            "member": member,
            "configured": false,
            "keys": [],
            "note": "",
            "artifact": artifact.to_string_lossy(),
            // Nothing declared. If an artifact is on disk anyway the worker will quarantine
            // it on its next pass and say so; this read only reports what it sees.
            "verdict": {
                "status": if artifact.exists() { "unbacked" } else { "unconfigured" },
                "member": member,
            },
            "finding_open_since": open_since,
            "live": live,
        }),
    }
}

/// `GET /api/config/seat` — every seat this daemon would check (vault-declared ∪ connected ∪
/// on-disk, the same domain as the worker), with keys, note, health and digests. NO VALUES:
/// this is the view a page polls, and a polled surface is the one an operator leaves open.
async fn config_list_seats(State(state): State<SharedState>) -> impl IntoResponse {
    let s = state.lock().await;
    let connected: Vec<String> = s.gate_capabilities.keys().into_iter().collect();
    let home = s.home.clone();
    let members = super::seat_config::members_to_check(&s.vault, &home, &connected);
    let seats: Vec<serde_json::Value> = members.iter().map(|m| seat_config_summary(&s, m)).collect();
    let shared = match super::seat_config::load_shared(&s.vault) {
        None => serde_json::json!({"configured": false, "keys": [], "note": ""}),
        Some(Ok(c)) => serde_json::json!({
            "configured": true,
            "keys": c.env.keys().cloned().collect::<Vec<_>>(),
            "note": c.note,
        }),
        Some(Err(e)) => serde_json::json!({"configured": true, "keys": [], "note": "", "error": e}),
    };
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "shared": shared,
            "seats": seats,
            "render_dir": home.join(super::seat_config::RENDER_DIR).to_string_lossy(),
        })),
    )
}

/// `GET /api/config/seat/:plugin_id` — the authoritative `SeatConfig` from the vault, values
/// included, plus the current projection verdict. THE ONE DELIBERATE VALUE REVEAL on this
/// surface. `Stakes::classify` rates it above the read flood so the operator gate writes a row
/// naming who looked; this handler adds the member and the KEYS looked at, never the values —
/// the chain is the one store that never forgets, and a config document can carry a token.
///
/// THE ROW NAMES ITS AUTHORIZATION (GPT DA review of #949). The first version wrote
/// `decided_by: operator / via: operator_session` — a generic claim — while the proof of WHO
/// and WHICH authorization sat in the adjacent `operator_gate` row. Adjacency is not a join
/// (forum 2662/2664/2666; `GateWitness`): the act row must carry the pointer to the gate row
/// that admitted it, hash-committed, and the composed provenance when the session has one.
/// Same mechanism as every `policy_edit` site, for the same reason.
async fn config_get_seat(
    State(state): State<SharedState>,
    gate: Option<axum::Extension<super::operator_auth::GateWitness>>,
    axum::extract::Path(plugin_id): axum::extract::Path<String>,
) -> impl IntoResponse {
    use super::seat_config as sc;
    let member = plugin_id.trim().to_string();
    if !seat_id_is_a_plain_name(&member) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "plugin_id names one document and may not contain a path separator, a \
                          parent reference, or a leading dot"
            })),
        );
    }
    let mut s = state.lock().await;
    let summary = if sc::is_shared(&member) {
        // The shared set has no artifact and no verdict of its own: its health is every seat's.
        serde_json::json!({
            "member": member,
            "configured": s.vault.get_document(sc::SEAT_CONFIG_NS, &member).is_some(),
            "keys": [], "inherited": [], "shadowed": [], "note": "",
            "artifact": serde_json::Value::Null,
            "verdict": {"status": "shared", "member": member},
        })
    } else {
        seat_config_summary(&s, &member)
    };
    let cfg: Option<sc::SeatConfig> = s
        .vault
        .get_document(sc::SEAT_CONFIG_NS, &member)
        .and_then(|bytes| serde_json::from_slice::<sc::SeatConfig>(bytes).ok());
    let shared_ok: Option<sc::SeatConfig> = match sc::load_shared(&s.vault) {
        Some(Ok(c)) => Some(c),
        _ => None,
    };
    let Some(cfg) = cfg else {
        // Absent or undecodable: the summary already says which, and there is no value to
        // reveal, so nothing is witnessed beyond the gate's own row.
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({
                "error": format!("the vault declares no decodable config for '{member}'"),
                "summary": summary,
            })),
        );
    };
    let _ = s.append_chain(
        "config_seat_inspected",
        stamp_gate(
            serde_json::json!({
                "member": member,
                "keys": cfg.env.keys().cloned().collect::<Vec<_>>(),
                "act": format!("GET /api/config/seat/{member}"),
            }),
            &gate,
        ),
    );
    let (effective, _) = if sc::is_shared(&member) {
        (cfg.clone(), Vec::new())
    } else {
        sc::effective_for(&member, shared_ok.as_ref(), &cfg)
    };
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "member": member,
            "config": cfg,
            // The composed set the seat actually renders — shared keys included, values and
            // all — so the operator can see the whole projection in one place while editing
            // only the seat's own lines.
            "effective": effective.env,
            "summary": summary,
        })),
    )
}


/// The fields a standing grant REPLACES — the binding a surface was shown — for the unexpired
/// standing grant on (member, path), or `null`. Unexpired only, because the snapshot a surface
/// renders drops expired rows: an expired row was shown as "none" and must compare as none.
fn standing_grant_binding(
    grants: &[crate::server::standing_scope::StandingGrant],
    member: &str,
    path: &str,
    now: u64,
) -> serde_json::Value {
    grants
        .iter()
        .find(|g| g.member == member && g.path == path && g.expires_at.is_none_or(|e| now < e))
        .map(|g| {
            serde_json::json!({
                "reason": g.reason, "recursive": g.recursive, "granted_by": g.granted_by,
                "expires_at": g.expires_at, "request_id": g.request_id,
                // #1345: what the operator was shown includes what the grant lets the member
                // do, so a row narrowed or widened since the read is refused as moved.
                "modes": g.modes.as_letters(),
            })
        })
        .unwrap_or(serde_json::Value::Null)
}

/// The same five fields out of whatever row a surface sends back (a whole snapshot row is fine;
/// its clock fields are ignored). `null` stays `null`.
fn grant_binding_of(v: &serde_json::Value) -> serde_json::Value {
    if v.is_null() {
        return serde_json::Value::Null;
    }
    let f = |k: &str| v.get(k).cloned().unwrap_or(serde_json::Value::Null);
    // A row from a surface that predates #1345 carries no `modes`: every grant it could have
    // been shown was all-modes, so that is what it saw. Any other spelling is canonicalised, so
    // "wr" and "rw" bind alike; an unparseable one is kept verbatim and can never match.
    let modes = match v.get("modes") {
        None | Some(serde_json::Value::Null) => serde_json::json!("rwed"),
        Some(serde_json::Value::String(m)) => match crate::server::grant_modes::Modes::parse(m) {
            Ok(m) => serde_json::json!(m.as_letters()),
            Err(_) => serde_json::json!(m),
        },
        Some(other) => other.clone(),
    };
    serde_json::json!({
        "reason": f("reason"), "recursive": f("recursive"), "granted_by": f("granted_by"),
        "expires_at": f("expires_at"), "request_id": f("request_id"), "modes": modes,
    })
}

async fn scope_grant(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let plugin_id = body
        .get("plugin_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let raw_path = body
        .get("path")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if plugin_id.is_empty() || raw_path.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "plugin_id and path are required"})),
        );
    }
    let path = crate::server::state::normalize_scope_path(&raw_path);
    let reason = body
        .get("reason")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    // Same asymmetry as every other widening on this surface, and it binds harder here: this
    // grant has no member ask attached to explain it, so the reason is the ONLY statement of
    // why the reach exists. Without it the record is a widening from nowhere.
    if reason.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "reason is required — an operator-initiated grant carries no member \
                          request to explain it, so its rationale is the only account of why \
                          this reach exists"
            })),
        );
    }
    // #722: a relative `path:` grant can never match under #597 prefix containment — reject at the
    // write site rather than store dead weight the seat reads as a workspace-wide grant it lacks.
    if let Err(msg) = crate::server::state::require_absolute_grant_path(&path) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": msg})),
        );
    }
    let now = crate::server::gate_escalation::now_secs();
    let expires_at: Option<u64> = body
        .get("expires_in_secs")
        .and_then(|v| v.as_u64())
        .filter(|w| *w > 0)
        .map(|w| now + w);
    // Exact by default; the operator opts into the subtree (dp, 2026-09-08).
    let recursive = body.get("recursive").and_then(|v| v.as_bool()).unwrap_or(false);
    // All four by default, today's meaning; the operator narrows explicitly (#1345).
    let modes = match modes_arg(&body) {
        Ok(m) => m,
        Err(e) => return e,
    };

    let mut s = state.lock().await;
    // A GRANT TO A MEMBER NOBODY HAS SEEN IS ALMOST ALWAYS A TYPO, and it fails silently:
    // the row persists, the generation moves, and nothing ever matches it. Not refused —
    // granting ahead of a member's first connect is legitimate — but REPORTED, so the caller
    // can tell "granted to kimi-code" from "granted to kimi-cod" while still on the screen.
    //
    // THE REGISTRY, NOT `member_lct`. The first version of this asked `member_lct(..).is_some()`
    // and was structurally incapable of failing: `member_lct` DERIVES a label by hashing the
    // plugin_id with the sovereign LCT, so it returns `Some` for any non-empty, non-synthetic
    // string — including `kimi-cod`. It was a guard that could only ever say "known", printing
    // "the gate consults it immediately" over a grant that would never match anything. Caught
    // by running the negative case rather than the happy one; a guard nobody has watched FAIL
    // is a claim, not a check. `member_registry` is the store of members actually recorded, so
    // asking it can return false.
    // A RETIRED id is not a party here any more (agent-lifecycle R1). Refused BEFORE the
    // unknown-member check below, and not escapable by `register_new_member`: that flag says
    // "this member is real and has not connected yet", which is a different claim from "this
    // member was deliberately retired". Granting to a retired id would also be silently undone
    // by nothing -- retirement revokes grants once, at retirement; it is not a standing filter.
    if let Some(refusal) = refuse_if_retired(&s, &plugin_id, "an operator grant") {
        return refusal;
    }
    let member_known = s.member_registry.get(&plugin_id).is_some();
    // AND NOW REFUSED BY DEFAULT (#1067). The paragraph above chose "reported, not refused",
    // and the report was accurate, well worded, and defeated by where it was shown: inside the
    // SUCCESS element, after the word "Granted". Measured on McNugget 2026-09-08: three grants
    // across forty minutes to `Claude-code` and `Claude-Code`, each witnessed and durable, while
    // `claude-code` -- the seat that needed them -- stayed denied. The ids then sat in the trust
    // list as two extra agents until 2026-09-20. A warning that arrives with a success is read
    // as a success.
    //
    // Granting ahead of a first connect is still legitimate, so it is still possible: say so,
    // with `grant_ahead_of_connect: true`. What changes is which of the two outcomes needs a
    // deliberate extra word -- it used to be the safe one.
    let ahead_of_connect = body
        .get("grant_ahead_of_connect")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !member_known && !ahead_of_connect {
        // One line on purpose: tests/member_presence_census.rs pins registry reads by line, and
        // a chain split across five lines pins as a bare field access -- a pin that says nothing.
        #[rustfmt::skip]
        // Fillers are left out: a custodial id the plane invokes is nobody to grant to, so the
        // refusal must not suggest one (cbp's review of #1078).
        let known: Vec<String> = s.member_registry.iter_sorted().into_iter().filter(|(id, _)| !s.member_registry.is_filler(id)).map(|(id, _)| id.clone()).collect();
        let nearest = nearest_member_ids(&plugin_id, &known);
        let hint = match nearest.as_slice() {
            [] => "No recorded member resembles it.".to_string(),
            [one] => format!("Did you mean '{one}'?"),
            many => format!("Closest recorded members: {}.", many.join(", ")),
        };
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": format!(
                    "no member '{plugin_id}' has ever connected to this daemon, so this grant \
                     would reach nothing. {hint} Nothing was written. To grant ahead of a \
                     member's first connect, resend with \"grant_ahead_of_connect\": true."
                ),
                "member_known": false,
                "nearest": nearest,
            })),
        );
    }
    // BOUND TO WHAT THE OPERATOR SAW (spec rule `bound-to-rendered-evidence`; the #1132 lesson).
    // Last edit wins (ruled 2026-09-25), so a grant on a (member, path) that already holds a
    // standing grant REPLACES its reason, reach and expiry. A surface that showed the operator
    // the row it is about to replace sends it back as `expected_existing` (`null` = "I was shown
    // none"), and it is compared HERE, under the lock, so nothing another view writes between
    // the surface's read and this write can be replaced unseen. Absent = unbound: the older
    // callers keep working, and say nothing about what they saw.
    if let Some(expected) = body.get("expected_existing") {
        let now_b = crate::server::gate_escalation::now_secs();
        let current = standing_grant_binding(&s.standing_scope.grants, &plugin_id, &path, now_b);
        if grant_binding_of(expected) != current {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "the standing grant on this (member, path) is not the one you were                               shown — another view changed it since. Nothing was written; review                               the current row and resend.",
                    "moved": true,
                    "current": current,
                })),
            );
        }
    }
    let replaces = s
        .standing_scope
        .grants
        .iter()
        .any(|g| g.member == plugin_id && g.path == path);
    // WHAT was replaced, not only THAT something was (NOVA, #1638): the same path with other
    // modes, reach or expiry is a replacement -- last edit wins -- and never an overlap, so
    // without the old row's terms the reader cannot see what the new grant narrowed or
    // widened. `live: false` says the row being replaced had already lapsed.
    let replaced_terms = s
        .standing_scope
        .grants
        .iter()
        .find(|g| g.member == plugin_id && g.path == path)
        .map(|g| {
            serde_json::json!({
                "modes": g.modes.as_letters(),
                "recursive": g.recursive,
                "expires_at": g.expires_at,
                "live": g.is_live(now),
            })
        })
        .unwrap_or(serde_json::Value::Null);
    let coverage_overlaps: Vec<serde_json::Value> = s
        .standing_scope
        .grants
        .iter()
        .filter(|g| g.member == plugin_id && g.is_live(now) && g.path != path)
        .filter_map(|g| {
            // A PATH relation, and named as one (NOVA, #1638): containment of paths alone.
            // Modes, reach and expiry are NOT compared, so neither grant is implied redundant;
            // the row carries the existing grant's own modes/reach/expiry for the reader to
            // compare. This label is recorded in the witnessed intent, so it must not overclaim.
            let relation = if g.covers(&path) {
                "existing_path_covers_new"
            } else if recursive
                && crate::server::standing_scope::covers_path(&path, true, &g.path)
            {
                "new_path_covers_existing"
            } else {
                return None;
            };
            Some(serde_json::json!({
                "path": g.path,
                "relation": relation,
                "recursive": g.recursive,
                "modes": g.modes.as_letters(),
                "expires_at": g.expires_at,
            }))
        })
        .collect();

    // ORDER: INTENT → COMMIT → SUCCESS, via the one function that owns it
    // (`witness_and_commit_standing_grant`). This used to append `scope_granted` and THEN
    // commit, so a failed vault write left the chain asserting a grant that never came into
    // force — a PHANTOM WIDENING that the reputation fold, the ledger and any auditor would
    // believe, with nothing to contradict it. GPT caught it on #462 and was right; I had
    // documented the outcome and called it "the safe direction, and legible", which was true
    // only against the OTHER ordering and did the work of a mechanism with a word.
    let record = serde_json::json!({
        // NULL, and load-bearing: this grant answered no ask. A reader that finds a
        // request_id here is looking at a ratification; one that finds null is looking at
        // an act the operator originated.
        "request_id": serde_json::Value::Null,
        "origin": "operator_initiated",
        "recursive": recursive,
        "modes": modes,
        "plugin_id": plugin_id,
        "subject_instance_lct": s.member_lct(&plugin_id),
        "path": path,
        "path_as_asked": raw_path,
        // There is no `requested_because` because nobody requested it. Saying so beats
        // omitting the field, which reads as a record that lost its ask.
        "requested_because": serde_json::Value::Null,
        "decision_reason": reason,
        "granted_by": "operator",
        "via": "operator_session",
        "standing": true,
        "standing_expires_at": expires_at,
        "replaces_existing": replaces,
        "replaced_terms": replaced_terms.clone(),
        "coverage_overlaps": coverage_overlaps.clone(),
        "member_known": member_known,
        "durability": "STANDING — written to the vault's standing-scope document; survives \
                       restart; revocable via /api/scope/standing/revoke; identity.json is \
                       untouched",
    });
    let grant = crate::server::standing_scope::StandingGrant {
        member: plugin_id.clone(),
        path: path.clone(),
        granted_at: now,
        granted_by: "operator".to_string(),
        reason: reason.clone(),
        expires_at,
        // None, for the same reason `request_id` is null in the record above.
        request_id: None,
        recursive,
        modes,
    };
    let (intent_hash, entry_hash) = match s.witness_and_commit_standing_grant(grant, record) {
        Ok(pair) => pair,
        // Each arm reports WHAT IS TRUE NOW, because "500" alone leaves the operator unable to
        // tell an attempt that changed nothing from one that widened reach without saying so.
        Err(crate::server::state::StandingGrantFailure::IntentNotWitnessed(e)) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("witness append failed, grant NOT applied: {e}"),
                    "state": "nothing was recorded and nothing was granted",
                })),
            );
        }
        Err(crate::server::state::StandingGrantFailure::NotCommitted { intent_hash, err }) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!(
                        "grant NOT applied — vault write failed ({err}); the live store is \
                         untouched (the candidate was persisted first), retry to apply"
                    ),
                    "state": "the chain holds the INTENT and no scope_granted, so nothing \
                              reads this member as holding the path",
                    "intentEntryHash": intent_hash,
                })),
            );
        }
        Err(crate::server::state::StandingGrantFailure::LiveButUnconfirmed {
            intent_hash,
            err,
        }) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!(
                        "THE GRANT IS LIVE but its success record could not be appended \
                         ({err}). This is under-recorded, not unrecorded: the intent is on \
                         the chain. Revoke and re-grant, or repair the chain — do not assume \
                         the grant is absent because the confirmation is."
                    ),
                    "state": "grant IS in force; chain holds only the intent",
                    "intentEntryHash": intent_hash,
                })),
            );
        }
    };

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "plugin_id": plugin_id,
            "path": path,
            "standing": true,
            "expires_at": expires_at,
            "generation": s.standing_scope.generation,
            "replaced_existing": replaces,
            "replaced_terms": replaced_terms,
            "coverage_overlaps": coverage_overlaps,
            // Surfaced so a typo is visible at the moment it is made, not at the moment the
            // grant fails to help someone.
            "member_known": member_known,
            "note": if member_known {
                "granted — durable until revoked or expiry; the gate consults it immediately"
            } else {
                "GRANTED, BUT NO MEMBER BY THAT plugin_id HAS EVER CONNECTED to this daemon. \
                 That is legitimate if you are granting ahead of a first connect, and it is \
                 what a typo looks like too. Check the spelling before relying on this."
            },
            "witnessEntryHash": entry_hash,
            // Both halves of the pair are returned, so a caller can verify the ordering on the
            // chain itself rather than trusting this response's word for it.
            "intentEntryHash": intent_hash,
        })),
    )
}

/// `POST /api/scope/floor` {path, reason, recursive?, modes?, expected_generation?} — add a path
/// to THE SOCIETY FLOOR, or replace its entry (keyed by path). `modes` is r/w/e/d as on a grant
/// (#1345), all four when absent; `expected_generation` makes it the dashboard's Edit Save:
/// a store that moved since is refused (409), and so is a Save that changes nothing. The
/// witness records the entry before and after and whether the change widens.
///
/// dp, 2026-08-16: *"law has to be applied uniformly to ALL. that is the only way the law is
/// trusted."* This is the surface that makes that structural rather than aspirational: one
/// list, consulted for every member, that no member can hold a different copy of.
///
/// **Wider than any grant on this box, and the response says so.** A standing grant widens one
/// member; this widens every member at once, including ones that have never connected and ones
/// nobody is watching. It is operator-walled like every other widening, requires a stated
/// reason for the same evidentiary purpose, and is witnessed before it takes effect.
///
/// **Why this is nonetheless the SAFER instrument.** The alternative — granting each member
/// the same list — produces N copies that drift the moment one member is granted something the
/// others are not, and then the law differs per seat while looking identical. Uniformity has
/// to be structural or it decays. One list cannot drift.
// ---- #1344: channel bindings and the channel outbox (operator-gated) -------------------------

/// Every channel binding, addresses included: this is the operator's own view.
async fn channel_binding_list(State(state): State<SharedState>) -> impl IntoResponse {
    let s = state.lock().await;
    Json(serde_json::json!({
        "bindings": s.channel_bindings.bindings,
        "generation": s.channel_bindings.generation,
    }))
}

fn channel_operator(gate: &Option<axum::Extension<super::operator_auth::GateWitness>>) -> String {
    gate.as_ref().and_then(|g| g.0.operator.clone()).unwrap_or_else(|| "operator".to_string())
}

/// Bind (insert or replace) a member's channel. The chain row names the recipient by the hash of
/// its address, never the address: chain rows are readable by members, and who a message
/// reaches is the operator's. Persist first, then witness; if the witness fails, the store is
/// rolled back, so no binding is in force without its record.
async fn channel_binding_set(
    State(state): State<SharedState>,
    gate: Option<axum::Extension<super::operator_auth::GateWitness>>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    use crate::server::channel::{validate, ChannelBinding};
    let field = |k: &str| {
        body.get(k).and_then(|v| v.as_str()).map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
    };
    let operator = channel_operator(&gate);
    let binding = ChannelBinding {
        member: field("member").unwrap_or_default(),
        channel_id: field("channel_id").unwrap_or_default(),
        recipient_class: field("recipient_class").unwrap_or_default(),
        adapter: field("adapter").unwrap_or_else(|| "email".to_string()),
        address: field("address").unwrap_or_default(),
        reason: field("reason").unwrap_or_default(),
        set_by: operator.clone(),
        set_at: crate::server::gate_escalation::now_secs(),
        version: 0,
    };
    if let Err(msg) = validate(&binding) {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": msg})));
    }
    let address_sha256 = {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(binding.address.as_bytes()))
    };
    let mut s = state.lock().await;
    let prior = s.channel_bindings.clone();
    let version = match s.commit_channel_bindings(|st| st.set(binding.clone())) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": format!("binding NOT changed: vault write failed ({e})")})),
            );
        }
    };
    match s.append_chain(
        "channel_binding_set",
        serde_json::json!({
            "member": binding.member, "channel_id": binding.channel_id,
            "recipient_class": binding.recipient_class, "adapter": binding.adapter,
            "address_sha256": address_sha256, "reason": binding.reason, "set_by": operator,
            "version": version, "operator_gate": gate.as_ref().and_then(|g| g.0.gate_entry_hash.clone()),
        }),
    ) {
        Ok(entry) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true, "member": binding.member, "channel_id": binding.channel_id,
                "target": binding.target(), "version": version, "witnessEntryHash": entry.hash,
            })),
        ),
        Err(e) => {
            let restored = s.commit_channel_bindings(|st| *st = prior);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("the channel_binding_set append failed ({e}); rollback: {}",
                        match restored {
                            Ok(()) => "prior bindings restored, the binding is NOT in force".to_string(),
                            Err(rb) => format!("FAILED ({rb}): the binding is live without its record"),
                        }),
                })),
            )
        }
    }
}

/// The whole outbox, newest first (`?limit=`, default 100): the operator's view, content included.
async fn channel_outbox_list(
    State(state): State<SharedState>,
    Query(q): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let limit = q.get("limit").and_then(|v| v.parse::<u32>().ok()).unwrap_or(100);
    let s = state.lock().await;
    match s.inbox_store.channel_outbox_list(None, limit) {
        Ok(rows) => (StatusCode::OK, Json(serde_json::json!({"outbox": rows, "shadow": true}))),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": e.to_string()}))),
    }
}

/// Mark one outbox row answered (#1344 decision c: in this slice there is no email ingress, so
/// the operator says when the bound recipient replied). Once only: an answer is never moved.
async fn channel_outbox_answer(
    State(state): State<SharedState>,
    gate: Option<axum::Extension<super::operator_auth::GateWitness>>,
    Path(id): Path<u64>,
) -> impl IntoResponse {
    let operator = channel_operator(&gate);
    let s = state.lock().await;
    let row = match s.inbox_store.channel_outbox_get(id) {
        Ok(Some(r)) => r,
        Ok(None) => {
            return (StatusCode::NOT_FOUND, Json(serde_json::json!({"error": format!("no outbox row #{id}")})));
        }
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": e.to_string()}))),
    };
    if row.answered_at.is_some() {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": format!("outbox #{id} was already answered"), "row": row})),
        );
    }
    let now = crate::server::gate_escalation::now_secs();
    let entry = match s.append_chain(
        "channel_answer",
        serde_json::json!({
            "outbox_id": id, "member": row.member, "member_lct": row.member_lct,
            "channel_id": row.channel_id, "channel_send": row.chain_hash, "answered_by": operator,
            "via": "operator", "operator_gate": gate.as_ref().and_then(|g| g.0.gate_entry_hash.clone()),
        }),
    ) {
        Ok(e) => e,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": format!("witness append failed, NOT marked answered: {e}")})),
            );
        }
    };
    match s.inbox_store.channel_mark_answered(id, &operator, now) {
        Ok(true) => (
            StatusCode::OK,
            Json(serde_json::json!({"ok": true, "outbox_id": id, "answered_at": now, "witnessEntryHash": entry.hash})),
        ),
        Ok(false) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": format!("outbox #{id} was answered concurrently"),
                                    "witnessEntryHash": entry.hash})),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": format!("witnessed but NOT marked answered: {e}"),
                                    "witnessEntryHash": entry.hash})),
        ),
    }
}

async fn transport_binding_list(State(state): State<SharedState>) -> impl IntoResponse {
    let s = state.lock().await;
    Json(serde_json::json!({
        "bindings": s.transport_bindings.bindings,
        "generation": s.transport_bindings.generation,
    }))
}

/// Set (insert or replace) a member's transport binding. Witness the intent, persist the
/// candidate, then witness the terminal fact, rolling the store back if that last append
/// fails: the same finality construction as `scope_floor_add`, because a binding decides
/// whose key signs a member's acts and a record that overstates it is the defect #1030 is.
async fn transport_binding_set(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    use crate::server::transport_binding::{validate, TransportBinding, TransportMode, ANY_HUB};
    let field = |k: &str| {
        body.get(k)
            .and_then(|v| v.as_str())
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let Some(mode) = field("mode").as_deref().and_then(TransportMode::parse) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "mode is required: direct | relay | direct_required"
            })),
        );
    };
    let binding = TransportBinding {
        member: field("member").unwrap_or_default(),
        hub: field("hub").unwrap_or_else(|| ANY_HUB.to_string()),
        mode,
        carrier_lct: field("carrier_lct"),
        reply_to_lct: field("reply_to_lct"),
        delegation_ref: field("delegation_ref"),
        reason: field("reason").unwrap_or_default(),
        set_by: "operator".to_string(),
        set_at: crate::server::gate_escalation::now_secs(),
        version: 0,
    };
    if let Err(msg) = validate(&binding) {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": msg})));
    }

    let mut s = state.lock().await;
    let replaces = s.transport_bindings.get(&binding.member, &binding.hub).filter(|b| b.hub == binding.hub).cloned();
    let intent = match s.append_chain(
        "transport_binding_intent",
        serde_json::json!({
            "binding": binding,
            "replaces": replaces,
            "via": "operator_session",
            "effect": "rows this member queued under any other binding are failed toward the \
                       member at the next drain, never relabelled",
        }),
    ) {
        Ok(e) => e,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("witness append failed, binding NOT changed: {e}"),
                })),
            );
        }
    };
    let prior = s.transport_bindings.clone();
    let version = match s.commit_transport_bindings(|st| st.set(binding.clone())) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("binding NOT changed — vault write failed ({e}); the live \
                                      store is untouched, retry"),
                    "intentEntryHash": intent.hash,
                })),
            );
        }
    };
    let success = match s.append_chain(
        "transport_binding_set",
        serde_json::json!({
            "member": binding.member, "hub": binding.hub, "mode": binding.mode.as_str(),
            "carrier_lct": binding.carrier_lct, "reply_to_lct": binding.reply_to_lct,
            "delegation_ref": binding.delegation_ref, "reason": binding.reason,
            "version": version, "intent": intent.hash,
        }),
    ) {
        Ok(e) => e,
        Err(e) => {
            let restored = s.commit_transport_bindings(|st| *st = prior);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("the terminal transport_binding_set append failed ({e}); \
                                      rollback: {}", match restored {
                        Ok(()) => "prior bindings restored in memory and vault — NOT in force".to_string(),
                        Err(rb) => format!("FAILED ({rb}) — THE BINDING IS LIVE without its success record"),
                    }),
                    "intentEntryHash": intent.hash,
                })),
            );
        }
    };
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "member": binding.member,
            "hub": binding.hub,
            "mode": binding.mode.as_str(),
            "version": version,
            "replaced": replaces.is_some(),
            "successEntryHash": success.hash,
        })),
    )
}

/// Remove a member's transport binding for one hub. The member returns to unbound (the drain
/// chooses, every forward witnessed `transport: "unbound"`); rows queued under the removed
/// binding are failed toward the member at the next drain.
async fn transport_binding_remove(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    use crate::server::transport_binding::ANY_HUB;
    let member = body.get("member").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let hub = body
        .get("hub")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .unwrap_or(ANY_HUB)
        .to_string();
    let reason = body.get("reason").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if member.is_empty() || reason.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "member and reason are required"})),
        );
    }
    let mut s = state.lock().await;
    let Some(existing) = s
        .transport_bindings
        .bindings
        .iter()
        .find(|b| b.member == member && b.hub == hub)
        .cloned()
    else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "no binding for that member and hub", "member": member, "hub": hub})),
        );
    };
    let intent = match s.append_chain(
        "transport_binding_remove_intent",
        serde_json::json!({"binding": existing, "reason": reason, "via": "operator_session"}),
    ) {
        Ok(e) => e,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": format!("witness append failed, binding NOT removed: {e}")})),
            );
        }
    };
    let prior = s.transport_bindings.clone();
    if let Err(e) = s.commit_transport_bindings(|st| st.remove(&member, &hub)) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": format!("binding NOT removed — vault write failed ({e}); retry"),
                "intentEntryHash": intent.hash,
            })),
        );
    }
    let generation = s.transport_bindings.generation;
    match s.append_chain(
        "transport_binding_removed",
        serde_json::json!({
            "member": member, "hub": hub, "reason": reason,
            "removed_version": existing.version, "generation": generation, "intent": intent.hash,
        }),
    ) {
        Ok(e) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true, "member": member, "hub": hub, "generation": generation,
                "successEntryHash": e.hash,
            })),
        ),
        Err(e) => {
            let restored = s.commit_transport_bindings(|st| *st = prior);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("the terminal transport_binding_removed append failed ({e}); \
                                      rollback: {}", match restored {
                        Ok(()) => "binding restored in memory and vault — still in force".to_string(),
                        Err(rb) => format!("FAILED ({rb}) — THE BINDING IS GONE without its success record"),
                    }),
                    "intentEntryHash": intent.hash,
                })),
            )
        }
    }
}

async fn scope_floor_add(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let raw_path = body.get("path").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let reason = body.get("reason").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    // Both default to the pre-existing meaning (exact, all), so a caller that sends neither
    // gets exactly the entry it got before these fields existed.
    let recursive = body.get("recursive").and_then(|v| v.as_bool()).unwrap_or(false);
    // The same r/w/e/d modes a grant carries (#1345); all four when absent.
    let modes = match body.get("modes").and_then(|v| v.as_str()) {
        None => crate::server::grant_modes::Modes::ALL,
        Some(raw) => match crate::server::grant_modes::Modes::parse(raw) {
            Ok(m) => m,
            Err(e) => {
                return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": e})));
            }
        },
    };
    // An EDIT from the dashboard names the generation it was staged against; a store that has
    // moved since gets 409 and nothing is written, as /api/scope/standing/edit does (#1370).
    let expected_generation = body.get("expected_generation").and_then(|v| v.as_u64());
    if raw_path.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "path is required"})),
        );
    }
    if reason.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "reason is required — this widens EVERY member of this society at \
                          once, and a widening of that breadth whose rationale is not recorded \
                          is indistinguishable afterwards from a misconfiguration"
            })),
        );
    }
    let path = crate::server::state::normalize_scope_path(&raw_path);
    // #722: reject a relative path at admission — a floor grant that can never match under #597
    // is worse than none (it reads as society-wide coverage the seats do not actually hold).
    if let Err(msg) = crate::server::state::require_absolute_grant_path(&path) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": msg})),
        );
    }
    let now = crate::server::gate_escalation::now_secs();

    let mut s = state.lock().await;
    if let Some(g) = expected_generation {
        if g != s.standing_scope.generation {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": format!("the scope store moved since this edit was staged (generation \
                                      {g}, now {}); nothing was written. Reload and stage it again",
                                     s.standing_scope.generation),
                })),
            );
        }
    }
    let before = s.standing_scope.floor.iter().find(|f| f.path == path).cloned();
    let replaces = before.is_some();
    // What this change adds: a mode, or exact made recursive. A new entry widens by definition.
    let widens = match &before {
        None => true,
        Some(b) => modes.widens(b.modes) || (recursive && !b.recursive),
    };
    // Save with nothing changed is not a mutation (an Edit only; a plain re-add still replaces).
    if expected_generation.is_some()
        && before.as_ref().is_some_and(|b| b.modes == modes && b.recursive == recursive) {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "that floor entry already has exactly this reach and these modes; \
                          nothing was written",
            })),
        );
    }
    let members_affected = s.member_registry.len();

    // ORDER: WITNESS, THEN WIDEN — and the intent/success split, for the same reason the
    // per-member grant has it: a failed vault write must not leave the chain asserting that
    // the whole society was widened when it was not.
    let entry = match s.append_chain(
        "society_floor_intent",
        serde_json::json!({
            "path": path,
            "path_as_asked": raw_path,
            "recursive": recursive,
            "modes": modes,
            "before": before.as_ref().map(|b| serde_json::json!({
                "recursive": b.recursive, "modes": b.modes, "reason": b.reason,
            })),
            "widens": widens,
            "reason": reason,
            "added_by": "operator",
            "via": "operator_session",
            "replaces_existing": replaces,
            "members_in_registry": members_affected,
            "scope": "SOCIETY — every member of this society, present and future",
            "semantics": "a member's own grant decides where it reaches; the floor applies \
                          where none of the member's grants does (PRD_ALLOWLISTS AC-1, amended \
                          2026-10-23)",
        }),
    ) {
        Ok(e) => e,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("witness append failed, floor NOT changed: {e}"),
                    "state": "nothing recorded, nothing widened",
                })),
            );
        }
    };

    let fe = crate::server::standing_scope::FloorEntry {
        path: path.clone(),
        added_at: now,
        added_by: "operator".to_string(),
        reason: reason.clone(),
        recursive,
        modes,
    };
    // The terminal success witness is part of finality. Preserve the exact prior store so
    // a failed terminal append can restore both memory and vault, including a predecessor
    // when this call replaces an existing floor entry.
    let standing_prior = s.standing_scope.clone();
    if let Err(e) = s.commit_standing_scope(|st| st.floor_add(fe)) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": format!("floor NOT changed — vault write failed ({e}); the live store \
                                  is untouched (the candidate was persisted first), retry"),
                "state": "the chain holds the INTENT and no society_floor_added",
                "intentEntryHash": entry.hash,
            })),
        );
    }
    let generation = s.standing_scope.generation;
    let success = match s.append_chain(
        "society_floor_added",
        serde_json::json!({
            "path": path, "reason": reason, "added_by": "operator",
            "recursive": recursive, "modes": modes, "widens": widens,
            "intent": entry.hash, "standing_generation": generation,
        }),
    ) {
        Ok(e) => e,
        Err(e) => {
            return match s.commit_standing_scope(|st| *st = standing_prior) {
                Ok(()) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "error": format!("floor NOT applied — the terminal society_floor_added \
                                          append failed ({e}); the prior floor was restored in \
                                          memory and vault. Retry this exact call."),
                        "state": "floor change NOT in force; chain holds only the intent",
                        "intentEntryHash": entry.hash,
                    })),
                ),
                Err(rb) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "error": format!("THE FLOOR CHANGE IS LIVE but its success record could \
                                          not be appended ({e}) AND rollback failed ({rb}). \
                                          Remove or repair it explicitly; do not infer absence \
                                          from the missing terminal record."),
                        "state": "floor change IS in force; chain holds only the intent",
                        "intentEntryHash": entry.hash,
                    })),
                ),
            };
        }
    };
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "path": path,
            "generation": generation,
            "replaced_existing": replaces,
            "applies_to": "every member of this society, including any that connect later",
            "modes": modes,
            "widens": widens,
            "note": "a member's own grant decides wherever it reaches; this entry applies only \
                     where none of a member's grants does",
            // The terminal fact, not the intent. This is the record that says the floor is
            // durably in force and is the only correct pointer for downstream consumers.
            "witnessEntryHash": success.hash,
            "intentEntryHash": entry.hash,
        })),
    )
}

/// `POST /api/scope/floor/remove` {path, reason?} — take a path OFF the society floor.
///
/// The tightening direction, and the only one on this surface. It narrows every member at
/// once — including members that never asked for the path, are not watching, and may be
/// mid-act against it. That is strictly more consequential than revoking one member's grant,
/// so it is recorded with the same weight rather than treated as cleanup.
async fn scope_floor_remove(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let raw_path = body.get("path").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let reason = body.get("reason").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if raw_path.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "path is required"})),
        );
    }
    let path = crate::server::state::normalize_scope_path(&raw_path);
    let mut s = state.lock().await;
    let was_present = s.standing_scope.floor_allows(&path);
    if !was_present && !s.standing_scope_dirty {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "that path is not on the society floor"})),
        );
    }
    let prior = s.standing_scope.clone();
    let intended_generation = if was_present {
        prior.generation + 1
    } else {
        prior.generation
    };

    // A removal is a terminal FACT only after the vault holds it. Writing
    // `society_floor_removed` first made a failed persist plus restart resurrect the path
    // while the immutable chain claimed completion. Use the same truthful three-stage
    // contract as the widening: intent -> durable candidate -> terminal fact.
    let intent = match s.append_chain(
        "society_floor_remove_intent",
        serde_json::json!({
            "path": path, "reason": reason, "removed_by": "operator",
            "via": "operator_session",
            "scope": "SOCIETY — narrows every member at once",
            "standing_generation": intended_generation,
            "retry_sync": !was_present,
        }),
    ) {
        Ok(e) => e,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("witness append failed, floor NOT changed: {e}")
                })),
            );
        }
    };

    // Persist a candidate before swapping it into live memory. Tightening is fail-safe, but
    // a terminal chain claim that is false after restart is not: durability and witnessing
    // are both parts of finality.
    if let Err(e) = s.commit_standing_scope(|st| {
        st.floor_remove(&path);
    }) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": format!("floor NOT removed — vault write failed ({e}); the live store \
                                  is untouched (the candidate was persisted first), retry"),
                "state": "the chain holds the remove INTENT and no society_floor_removed",
                "intentEntryHash": intent.hash,
            })),
        );
    }
    let generation = s.standing_scope.generation;
    let success = match s.append_chain(
        "society_floor_removed",
        serde_json::json!({
            "path": path, "reason": reason, "removed_by": "operator",
            "via": "operator_session",
            "scope": "SOCIETY — narrows every member at once",
            "intent": intent.hash,
            "standing_generation": generation,
            "retry_sync": !was_present,
        }),
    ) {
        Ok(e) => e,
        Err(e) => {
            return match s.commit_standing_scope(|st| *st = prior) {
                Ok(()) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "error": format!("floor removal NOT applied — the terminal \
                                          society_floor_removed append failed ({e}); the prior \
                                          floor was restored in memory and vault. Retry this \
                                          exact call."),
                        "state": "floor removal NOT in force; chain holds only the intent",
                        "intentEntryHash": intent.hash,
                    })),
                ),
                Err(rb) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "error": format!("THE FLOOR REMOVAL IS LIVE but its terminal record \
                                          could not be appended ({e}) AND rollback failed \
                                          ({rb}). Restore or retry explicitly; do not infer \
                                          completion from the intent."),
                        "state": "floor removal IS in force; chain holds only the intent",
                        "intentEntryHash": intent.hash,
                    })),
                ),
            };
        }
    };
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true, "path": path, "removed": was_present,
            "generation": generation,
            "effect": "every member of this society loses this path unless they hold their own \
                       grant for it",
            "witnessEntryHash": success.hash,
            "intentEntryHash": intent.hash,
        })),
    )
}

/// `POST /api/scope/standing/revoke` {plugin_id, path, reason?}
///
/// The revoke half of the durable channel — first-class because a durable widening with no
/// revocation verb would make "restart the daemon" the only way out, which is precisely the
/// backstop the standing store gave up. Behind the operator gate like every scope decision.
///
/// ORDER, deliberately different from the grant path: witness first (a revoke that could not
/// be recorded is refused, same as the grant), but on a failed PERSIST the in-memory removal
/// is KEPT rather than rolled back — a failure here may only ever leave the TIGHTER state in
/// force, and the error says the disk still holds the grant so the operator retries.
/// `POST /api/scope/revoke` {request_id, reason} — withdraw a LIVE grant before it lapses.
///
/// Until this existed a live grant could only be waited out (8 h) or made standing and then
/// revoked, and the second is a widening performed in order to narrow. Same wall as every
/// other scope write. ORDER: the `scope_revoked` witness first; a failed append changes
/// nothing. The row is marked, never deleted, so `hestia_scope_status` reads `revoked` with
/// who and why. The member is told through the same disposition channel a decision uses,
/// anchored to the witness hash, and the projector derives the same obligation from the chain
/// if the direct ensure fails. A STANDING grant for the same path is a separate authority: it
/// is named in the response, not silently revoked with it.
async fn scope_live_revoke(
    State(state): State<SharedState>,
    gate: Option<axum::Extension<super::operator_auth::GateWitness>>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let request_id = body.get("request_id").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let reason = body.get("reason").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if request_id.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": "request_id is required"})));
    }
    let now = crate::server::gate_escalation::now_secs();
    let mut s = state.lock().await;
    let Some(req) = s.scope_requests.get(&request_id).cloned() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "no scope request with that id", "request_id": request_id})),
        );
    };
    if !req.is_live(now) {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "not a live grant: nothing to revoke",
                "request_id": request_id,
                "status": req.status(now),
            })),
        );
    }
    // WHO revoked it, from the session that was actually admitted — not a literal (GPT review
    // of #1035, point 1). `stamp_gate` attaches the composed operator provenance (actor,
    // principal, via_device, office, authority) when the session has one, and the gate entry
    // hash that admitted this call, so a reader can join the revocation to the authorization.
    // The NAME comes from the authenticated operator, which a direct browser session also has
    // and a composition does not add to (codex review of #1035, finding 1). It is the same
    // value in the chain event and in the stored row; the office literal is left only for a
    // call that reached the handler with no session at all (dev override, direct tests).
    let revoked_by = gate
        .as_ref()
        .and_then(|axum::Extension(w)| {
            w.operator.clone().or_else(|| w.provenance.as_ref().map(|p| p.principal.clone()))
        })
        .unwrap_or_else(|| "operator".to_string());
    let record = stamp_gate(
        serde_json::json!({
            "request_id": request_id,
            "plugin_id": req.plugin_id,
            "subject_instance_lct": s.member_lct(&req.plugin_id),
            "path": req.path,
            "recursive": req.recursive,
            "reason": reason,
            "revoked_by": revoked_by,
            "via": "operator_session",
            "granted_by": req.decided_by,
            "was_expiring_at": req.expires_at,
            "lifetime": "live",
        }),
        &gate,
    );
    let entry = match s.append_chain("scope_revoked", record) {
        Ok(e) => e,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": format!("witness append failed, grant NOT revoked: {e}")})),
            );
        }
    };
    if let Some(r) = s.scope_requests.get_mut(&request_id) {
        r.revoked = Some(crate::server::state::ScopeRevocation {
            at: now,
            by: revoked_by.clone(),
            reason: reason.clone(),
        });
    }
    let disposition_notice_id = super::handler::ensure_disposition(
        &s,
        &req.plugin_id,
        &format!("hestia://scope/{request_id}#revoked"),
        &entry.hash,
    );
    let standing_still_covers = s
        .standing_scope
        .grants
        .iter()
        .any(|g| g.member == req.plugin_id && crate::server::standing_scope::covers_path(&g.path, g.recursive, &req.path)
             && g.expires_at.is_none_or(|e| now < e));
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "request_id": request_id,
            "plugin_id": req.plugin_id,
            "path": req.path,
            "witnessEntryHash": entry.hash,
            "disposition_notice_id": disposition_notice_id,
            "standing_grant_still_covers_path": standing_still_covers,
            "note": if standing_still_covers {
                "the live grant is revoked, but a STANDING grant still covers this path; revoke it \
                 separately with /api/scope/standing/revoke"
            } else {
                "revoked; the member's next gate check for this path is refused"
            },
        })),
    )
}

/// `POST /api/scope/standing/refusal/lift {plugin_id, path, reason}` — the operator lifts a
/// standing refusal (hestia#1417). Operator-gated with the rest of /api/*; a peer may add a
/// standing refusal through `hestia_scope_peer_decide` but never lift one. Witnessed as
/// `scope_refusal_lifted` BEFORE the store changes; the next act on the path opens a request
/// again, as it did before the refusal stood.
async fn scope_refusal_lift(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let plugin_id = body.get("plugin_id").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let raw_path = body.get("path").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if plugin_id.is_empty() || raw_path.is_empty() {
        return (StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "plugin_id and path are required"})));
    }
    let path = crate::server::state::normalize_scope_path(&raw_path);
    let reason = body.get("reason").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let mut s = state.lock().await;
    let Some(row) = s.standing_scope.refusals.iter()
        .find(|r| r.member == plugin_id && r.path == path).cloned() else {
        return (StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "no standing refusal of record for that (plugin_id, path)"})));
    };
    // TWO-PHASE (Nova on #1418): the first row is an INTENT, not a success. A `lifted` row
    // written before the vault commit would, on a failed commit, leave the chain asserting a
    // lift that never happened while the refusal still stood. The success row is appended only
    // after the commit landed, carrying the intent's hash.
    let record = serde_json::json!({
        "plugin_id": plugin_id,
        "subject_instance_lct": s.member_lct(&plugin_id),
        "path": path,
        "recursive": row.recursive,
        "reason": reason,
        "lifted_by": "operator",
        "via": "operator_session",
        "refused_by": row.refused_by,
        "refused_at": row.refused_at,
        "standing_generation": s.standing_scope.generation + 1,
    });
    let intent = match s.append_chain("scope_refusal_lift_intent", record.clone()) {
        Ok(e) => e,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR,
                          Json(serde_json::json!({"error": format!("witness append failed, nothing lifted: {e}")}))),
    };
    if let Err(e) = s.commit_standing_scope(|st| {
        st.refusals.retain(|r| !(r.member == plugin_id && r.path == path));
        st.generation += 1;
    }) {
        return (StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": format!("vault write failed, the refusal still stands: {e}"),
                                        "state": "the chain holds the INTENT and no scope_refusal_lifted",
                                        "intentEntryHash": intent.hash})));
    }
    let mut success = record;
    success["intent"] = serde_json::json!(intent.hash);
    let entry = match s.append_chain("scope_refusal_lifted", success) {
        Ok(e) => e,
        Err(e) => {
            // The lift is live but its success is unrecorded: the chain holds an intent and no
            // `lifted`, which every reader takes as "not lifted", so the store must say the same.
            // Restore the refusal MEMORY-FIRST (the tighter state, which cannot fail and is what
            // the gate answers from), then persist. Nova on #1418: never claim a restoration the
            // vault did not take. A failed persist is reported as what it is: memory tighter than
            // the vault, the `standing_scope_dirty` window a failed revoke-persist uses, which a
            // restart would reopen (the vault copy wins) and the next successful persist closes.
            s.standing_scope.refusals.push(row.clone());
            s.standing_scope.generation += 1;
            match s.persist_standing_scope() {
                Ok(()) => {
                    s.standing_scope_dirty = false;
                    return (StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": format!("lift committed but its success could not be witnessed ({e}); \
                                                  the refusal was restored, in memory and in the vault"),
                                "state": "restored",
                                "intentEntryHash": intent.hash})));
                }
                Err(e2) => {
                    s.standing_scope_dirty = true;
                    tracing::error!(plugin_id = %plugin_id, path = %path, intent = %intent.hash,
                        "scope refusal lift: success unwitnessed ({e}) AND rollback persist failed ({e2}): \
                         the refusal stands in memory, the vault holds the lift, repair required");
                    return (StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": format!("lift committed but its success could not be witnessed ({e}), \
                                                  and restoring the refusal to the vault failed ({e2})"),
                                "state": "UNKNOWN_REPAIR_REQUIRED",
                                "detail": "the refusal stands in MEMORY and the gate answers from it; the VAULT \
                                           still holds the lift and the chain holds only the intent, so a \
                                           restart would reopen the door. Repair: once the vault is writable, \
                                           any standing-scope write (a revoke retry, a decide) re-persists \
                                           memory; or decide a later ask standing:false→true again.",
                                "standing_scope_dirty": true,
                                "intentEntryHash": intent.hash})));
                }
            }
        }
    };
    // Lifting means "asking again is welcome now": the window-bound refusal on the request this
    // stood on (and any other refused ask for the path) would otherwise still answer `refused`
    // until its 8 h window ran out, and the lift would look like it did nothing.
    let now = crate::server::gate_escalation::now_secs();
    let mut closed = 0u32;
    for r in s.scope_requests.values_mut() {
        if r.plugin_id == plugin_id && r.path == path && r.granted == Some(false) && r.expires_at > now {
            r.expires_at = now;
            closed += 1;
        }
    }
    (StatusCode::OK, Json(serde_json::json!({"lifted": true, "plugin_id": plugin_id, "path": path,
                                             "window_refusals_closed": closed,
                                             "witnessEntryHash": entry.hash})))
}

async fn scope_standing_revoke(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let plugin_id = body
        .get("plugin_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let raw_path = body
        .get("path")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if plugin_id.is_empty() || raw_path.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "plugin_id and path are required"})),
        );
    }
    let path = crate::server::state::normalize_scope_path(&raw_path);
    let reason = body
        .get("reason")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    let mut s = state.lock().await;
    let in_memory = s
        .standing_scope
        .grants
        .iter()
        .any(|g| g.member == plugin_id && g.path == path);
    // 404 only when the store is CONSISTENT and holds no such grant — a typo, bounded here.
    // While `standing_scope_dirty` is set, memory is tighter than the vault (a prior revoke's
    // vault write failed after the row left memory), so a row absent from memory may still be
    // in the vault: that retry must be accepted and re-persisted, not 404ed out of the
    // promised recovery (GPT review of #431, blocker 2).
    if !in_memory && !s.standing_scope_dirty {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "no standing grant of record for that (plugin_id, path)"})),
        );
    }

    let entry = match s.append_chain(
        "scope_standing_revoked",
        serde_json::json!({
            "plugin_id": plugin_id,
            "subject_instance_lct": s.member_lct(&plugin_id),
            "path": path,
            "reason": reason,
            "revoked_by": "operator",
            "via": "operator_session",
            // A retry after a failed vault write re-persists a removal memory already made:
            // recorded as such, so the chain distinguishes the ruling from its durability.
            "retry_sync": !in_memory,
            "standing_generation": if in_memory {
                s.standing_scope.generation + 1
            } else {
                s.standing_scope.generation
            },
        }),
    ) {
        Ok(e) => e,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("witness append failed, revoke NOT applied: {e}")
                })),
            );
        }
    };

    // Remove-from-memory-first, then persist; idempotent so the failure mode is retryable.
    if let Err(e) = s.apply_standing_revoke(&plugin_id, &path) {
        // Memory is already the tighter state; keep it. The vault still holds the grant, so
        // a restart would resurrect a widening — said loudly, and THIS EXACT CALL is the
        // retry (the dirty flag keeps the door open even though the row has left memory).
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": format!(
                    "revoked in memory but the vault write FAILED ({e}) — a restart before a \
                     successful retry would resurrect this grant; RETRY this same revoke to \
                     persist the removal"
                ),
                "witnessEntryHash": entry.hash,
            })),
        );
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "plugin_id": plugin_id,
            "path": path,
            "retry_sync": !in_memory,
            "generation": s.standing_scope.generation,
            "witnessEntryHash": entry.hash,
        })),
    )
}

/// Stamp an act record with the authorization that admitted it.
///
/// The act row must NAME its authorization, not sit next to it. `policy_edit` is the
/// law-amendment class; a row that records the change and not the authorizer leaves the
/// join to a reader who has to guess how wide a window to look in. See the note in
/// `operator_gate` for the 5-of-8 adjacency measurement.
///
/// `None` is a real state and stamps nothing: a route reachable without the gate (or a
/// dev-override) must produce an unstamped row rather than a row that claims an
/// authorization it never had.
/// `POST /api/scope/standing/promote` {plugin_id, path, reason?, expires_in_secs?}
///
/// A LIVE grant becomes a STANDING one — dp's "make standing" button (2026-09-08). The
/// live channel is memory-only and dies with the daemon; an operator who has watched a
/// member use a grant well should not have to re-decide it from a fresh ask after every
/// restart. The promotion carries the live grant's provenance (its request id, the
/// member's stated need, its reach) into the durable store, so the standing row still
/// says why it exists and how far it goes.
///
/// Same discipline as a standing decide: witness the INTENT, commit the vault write,
/// witness the SUCCESS carrying the intent's hash, roll back through the commit path if
/// the success record fails. A standing grant nothing recorded must not exist.
async fn scope_standing_promote(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let plugin_id = body.get("plugin_id").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let raw_path = body.get("path").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if plugin_id.is_empty() || raw_path.is_empty() {
        return (StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "plugin_id and path are required"})));
    }
    let path = crate::server::state::normalize_scope_path(&raw_path);
    let now = crate::server::gate_escalation::now_secs();
    let expires_at: Option<u64> = body
        .get("expires_in_secs").and_then(|v| v.as_u64()).filter(|w| *w > 0).map(|w| now + w);

    let mut s = state.lock().await;
    if let Some(refusal) = refuse_if_retired(&s, &plugin_id, "promotion of a live grant") {
        return refusal;
    }
    // A grant this button already promoted (#1400) is found too, so a second press answers
    // "already standing" below instead of "no live grant".
    let Some(live) = s
        .scope_requests
        .values()
        .find(|r| r.plugin_id == plugin_id && r.reach_path() == path
                  && (r.is_live(now) || (r.ext.promoted_at.is_some() && r.revoked.is_none())))
        .cloned()
    else {
        return (StatusCode::NOT_FOUND, Json(serde_json::json!({
            "error": "no LIVE grant of record for that (plugin_id, path) — only a live grant \
                      can be promoted; an operator-originated standing grant goes through \
                      /api/scope/grant"
        })));
    };
    // Idempotent: a second press on an already-promoted grant is not a second widening.
    // Three presses on one grant appended three scope_grant_intent/scope_granted pairs to
    // the chain (cbp-being's home, 2026-09-12) while the store deduplicated to one row.
    // Reach-aware (GPT review of #1021): "already standing" only when the standing grant
    // reaches at least as far as the live one. An EXACT standing twin beside a RECURSIVE live
    // grant is not the same grant, the dashboard keeps both rows for exactly that reason, and
    // pressing "make standing" on the recursive row must widen the standing grant (the store's
    // add() replaces by (member, path)) instead of answering a no-op.
    if let Some(existing) = s.standing_scope.grants.iter()
        .find(|g| g.member == plugin_id && g.path == path && g.expires_at.is_none_or(|e| now < e)
                  && (g.recursive || !live.recursive) && g.modes.includes(live.ext.modes))
    {
        return (StatusCode::OK, Json(serde_json::json!({
            "status": "already_standing",
            "plugin_id": plugin_id,
            "path": path,
            "recursive": existing.recursive,
            "granted_at": existing.granted_at,
            "standing_generation": s.standing_scope.generation,
            "note": "this grant is already standing; nothing was appended to the chain",
        })));
    }
    if live.ext.promoted_at.is_some() {
        return (StatusCode::NOT_FOUND, Json(serde_json::json!({
            "error": "that live grant was already promoted, and the standing grant it became is \
                      no longer in force as it was (revoked, expired or edited); nothing to \
                      promote — grant it again through /api/scope/grant if it is wanted",
            "promoted_from_request": live.id,
        })));
    }
    // A STANDING TWIN WITH OTHER MODES (#1345). `add` replaces by (member, path), so promoting
    // here would rewrite the twin's modes to the live grant's: a twin holding a mode the live
    // grant lacks would lose it silently, a narrowing nobody chose. Which modes the durable
    // grant should carry is the operator's call, and Edit makes it explicitly.
    if let Some(twin) = s.standing_scope.grants.iter()
        .find(|g| g.member == plugin_id && g.path == path && g.expires_at.is_none_or(|e| now < e)
                  && g.modes != live.ext.modes)
    {
        return (StatusCode::CONFLICT, Json(serde_json::json!({
            "error": format!(
                "a standing grant on this path already allows {} and this live grant allows {}; \
                 promoting would replace one with the other. Nothing was written. Edit the \
                 standing grant instead, choosing its modes explicitly.",
                twin.modes, live.ext.modes),
            "standing_modes": twin.modes,
            "live_modes": live.ext.modes,
        })));
    }
    let reason = {
        let given = body.get("reason").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        if given.is_empty() { live.decision_reason.clone().unwrap_or_default() } else { given }
    };
    if reason.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
            "error": "reason is required: the live grant carried none and none was given — a \
                      durable widening whose rationale is not recorded is indistinguishable \
                      afterwards from a misconfiguration"
        })));
    }

    let intent = match s.append_chain("scope_grant_intent", serde_json::json!({
        "request_id": live.id,
        "plugin_id": plugin_id,
        "subject_instance_lct": s.member_lct(&plugin_id),
        "path": path,
        "requested_because": live.reason,
        "decision_reason": reason,
        "granted_by": "operator",
        "via": "operator_session",
        "origin": "promoted_from_live",
        "recursive": live.recursive,
        "modes": live.ext.modes,
        "standing": true,
        "standing_expires_at": expires_at,
        "standing_generation": s.standing_scope.generation + 1,
    })) {
        Ok(e) => e,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": format!("witness append failed, promotion NOT applied: {e}")}))),
    };
    let prior = s.standing_scope.clone();
    let grant = crate::server::standing_scope::StandingGrant {
        member: plugin_id.clone(),
        path: path.clone(),
        granted_at: now,
        granted_by: "operator".to_string(),
        reason: reason.clone(),
        expires_at,
        request_id: Some(live.id.clone()),
        recursive: live.recursive,
        // Promotion changes how LONG a grant lasts, never what it allows (#1345).
        modes: live.ext.modes,
    };
    if let Err(e) = s.commit_standing_scope(|st| st.add(grant)) {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": format!("promotion NOT applied — vault write failed ({e}); the live store \
                              is untouched, retry"),
            "intentEntryHash": intent.hash,
        })));
    }
    let success = match s.append_chain("scope_granted", serde_json::json!({
        "request_id": live.id,
        "plugin_id": plugin_id,
        "subject_instance_lct": s.member_lct(&plugin_id),
        "path": path,
        "decision_reason": reason,
        "granted_by": "operator",
        "via": "operator_session",
        "origin": "promoted_from_live",
        "recursive": live.recursive,
        "standing": true,
        "standing_expires_at": expires_at,
        "standing_generation": s.standing_scope.generation,
        "intent": intent.hash,
        // #1400: the live grant is retired as promoted, after this record, in the same act.
        "live_superseded": live.id,
    })) {
        Ok(e) => e,
        Err(e) => {
            return match s.commit_standing_scope(|st| *st = prior) {
                Ok(()) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                    "error": format!("promotion NOT applied — the terminal record failed ({e}); \
                                      rolled back, the chain holds only the intent. Retry."),
                    "intentEntryHash": intent.hash,
                }))),
                Err(rb) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                    "error": format!("THE STANDING GRANT IS LIVE but its success record could not \
                                      be appended ({e}) AND the rollback failed ({rb}). Revoke or \
                                      repair the chain — do not assume the store is consistent."),
                    "intentEntryHash": intent.hash,
                }))),
            };
        }
    };
    // CONVERT, NOT COPY (#1400, legion-claude for dp): the standing row now carries this reach
    // and names the live request as its provenance, so the live grant is retired as PROMOTED.
    // Left in force, it was a live twin the standing grant's Edit refused until it lapsed.
    if let Some(r) = s.scope_requests.get_mut(&live.id) {
        r.ext.promoted_at = Some(now);
    }
    (StatusCode::OK, Json(serde_json::json!({
        "ok": true,
        "plugin_id": plugin_id,
        "path": path,
        "recursive": live.recursive,
        "promoted_from_request": live.id,
        "generation": s.standing_scope.generation,
        "witnessEntryHash": success.hash,
        "durability": "STANDING — written to the vault; survives restart; revocable via \
                       /api/scope/standing/revoke. The live grant it came from is retired as \
                       promoted: the standing grant carries its reach from here.",
    })))
}

/// `POST /api/scope/standing/recursive` {plugin_id, path, recursive, reason}
///
/// dp's "make recursive" button (2026-09-08): a grant on a directory reaches the whole
/// subtree under it, or — `recursive: false` — goes back to exactly that path. Exact is the
/// default everywhere; this is the one explicit, witnessed act that widens a grant to a
/// tree, so the operator has READ the word before it means anything. Applies to the
/// standing grant of record and, if a live grant on the same path exists, to that too, so
/// the two channels never disagree about the same (member, path).
///
/// ORDER: INTENT, COMMIT, THEN THE TERMINAL RECORD (GPT review of #1002, blocker 2). The
/// first cut appended `scope_reach_changed` and THEN wrote the vault — so a failed commit
/// left the chain permanently asserting a reach change that never happened, and a no-op
/// request pre-announced `generation + 1` for a store that did not move. Now: a no-op is a
/// 409 and writes nothing; a standing change witnesses an intent, commits, and appends the
/// terminal `scope_reach_changed` carrying the intent's hash and the generation the commit
/// actually produced, rolling back through the commit path if that terminal append fails;
/// a live-only change (nothing durable to fail) witnesses first and applies the in-memory
/// flag after, which cannot fail — the same order `scope_decide` uses for a memory-only grant.
async fn scope_standing_recursive(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let plugin_id = body.get("plugin_id").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let raw_path = body.get("path").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let Some(recursive) = body.get("recursive").and_then(|v| v.as_bool()) else {
        return (StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "recursive must be explicitly true or false"})));
    };
    if plugin_id.is_empty() || raw_path.is_empty() {
        return (StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "plugin_id and path are required"})));
    }
    let reason = body.get("reason").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if recursive && reason.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
            "error": "reason is required to make a grant recursive — it widens what a member \
                      can reach from one path to a whole tree"
        })));
    }
    let path = crate::server::state::normalize_scope_path(&raw_path);
    let now = crate::server::gate_escalation::now_secs();

    let mut s = state.lock().await;
    // What WOULD change, decided before anything is written: a grant of record whose reach
    // already equals the request is a no-op, and a no-op mints no witness and moves no
    // generation. `set_recursive` is idempotent, but the record must be too.
    let standing_now: Option<bool> = s.standing_scope.grants.iter()
        .find(|g| g.member == plugin_id && g.path == path && g.is_live(now))
        .map(|g| g.recursive);
    let live: Option<(String, bool)> = s.scope_requests.values()
        .find(|r| r.plugin_id == plugin_id && r.reach_path() == path && r.is_live(now))
        .map(|r| (r.id.clone(), r.recursive));
    if standing_now.is_none() && live.is_none() {
        return (StatusCode::NOT_FOUND, Json(serde_json::json!({
            "error": "no grant of record (live or standing) for that (plugin_id, path)"})));
    }
    let standing_changes = standing_now.is_some_and(|cur| cur != recursive);
    let live_changes = live.as_ref().is_some_and(|(_, cur)| *cur != recursive);
    if !standing_changes && !live_changes {
        return (StatusCode::CONFLICT, Json(serde_json::json!({
            "error": format!("that grant is already {}; nothing to change, nothing witnessed",
                             if recursive { "recursive" } else { "exact" }),
            "recursive": recursive,
            "generation": s.standing_scope.generation,
        })));
    }
    let live_id = live.as_ref().map(|(id, _)| id.clone());

    let subject = s.member_lct(&plugin_id);
    let record = |kind: &str, extra: serde_json::Value| {
        let mut v = serde_json::json!({
            "plugin_id": plugin_id,
            "subject_instance_lct": subject,
            "path": path,
            "recursive": recursive,
            "reason": reason,
            "changed_by": "operator",
            "via": "operator_session",
            "applies_to": {"standing": standing_changes, "live": if live_changes { live_id.clone() } else { None }},
        });
        v.as_object_mut().unwrap().insert("kind".into(), serde_json::Value::String(kind.into()));
        if let Some(obj) = extra.as_object() {
            for (k, val) in obj { v.as_object_mut().unwrap().insert(k.clone(), val.clone()); }
        }
        v
    };

    if standing_changes {
        // INTENT first: the durable effect has not happened and may not.
        let intent = match s.append_chain("scope_reach_change_intent",
            record("intent", serde_json::json!({"standing_generation": s.standing_scope.generation + 1}))) {
            Ok(e) => e,
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                "error": format!("witness append failed, reach NOT changed: {e}")}))),
        };
        let prior = s.standing_scope.clone();
        if let Err(e) = s.commit_standing_scope(|st| { st.set_recursive(&plugin_id, &path, recursive); }) {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                "error": format!("reach NOT changed — vault write failed ({e}); the live store is \
                                  untouched (the candidate was persisted first). Retry."),
                "state": "the chain holds the INTENT and no scope_reach_changed",
                "intentEntryHash": intent.hash,
            })));
        }
        // TERMINAL, only now, with the generation the commit actually produced.
        let success = match s.append_chain("scope_reach_changed",
            record("terminal", serde_json::json!({
                "standing_generation": s.standing_scope.generation, "intent": intent.hash}))) {
            Ok(e) => e,
            Err(e) => {
                return match s.commit_standing_scope(|st| *st = prior) {
                    Ok(()) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                        "error": format!("reach NOT changed — the terminal record failed ({e}); \
                                          rolled back (live store and vault), the chain holds \
                                          only the intent. Retry."),
                        "intentEntryHash": intent.hash,
                    }))),
                    Err(rb) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                        "error": format!("THE REACH CHANGE IS LIVE but its terminal record could \
                                          not be appended ({e}) AND the rollback failed ({rb}). \
                                          Repair the chain — do not assume the store is consistent."),
                        "intentEntryHash": intent.hash,
                    }))),
                };
            }
        };
        if live_changes {
            if let Some(id) = &live_id {
                if let Some(r) = s.scope_requests.get_mut(id) { r.recursive = recursive; }
            }
        }
        return (StatusCode::OK, Json(serde_json::json!({
            "ok": true, "plugin_id": plugin_id, "path": path, "recursive": recursive,
            "applied_to": {"standing": true, "live": if live_changes { live_id } else { None }},
            "generation": s.standing_scope.generation,
            "witnessEntryHash": success.hash,
        })));
    }

    // LIVE ONLY: nothing durable can fail, so witness first and apply after — the order
    // scope_decide uses for a memory-only grant.
    let entry = match s.append_chain("scope_reach_changed",
        record("terminal", serde_json::json!({"standing_generation": s.standing_scope.generation}))) {
        Ok(e) => e,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": format!("witness append failed, reach NOT changed: {e}")}))),
    };
    if let Some(id) = &live_id {
        if let Some(r) = s.scope_requests.get_mut(id) { r.recursive = recursive; }
    }
    (StatusCode::OK, Json(serde_json::json!({
        "ok": true, "plugin_id": plugin_id, "path": path, "recursive": recursive,
        "applied_to": {"standing": false, "live": live_id},
        "generation": s.standing_scope.generation,
        "witnessEntryHash": entry.hash,
    })))
}

/// Validate an operator-typed grant path for an EDIT (#1345). Stricter than a grant's
/// `normalize_scope_path`, which resolves `..` lexically: here a `..` is refused rather than
/// resolved, because the operator approves the path they typed and a before→after summary
/// showing a path they did not type is the misreading this workflow exists to prevent.
fn edit_path_arg(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("path must not be empty".into());
    }
    if raw.chars().any(|c| c.is_control()) {
        return Err("path must not contain control characters".into());
    }
    if raw.split('/').any(|seg| seg == "..") {
        return Err(format!("path must not contain '..' (got {raw}); type the path it should be"));
    }
    if raw.starts_with(crate::server::gate_escalation::UNPRICEABLE_PREFIX) {
        return Err("that is an unenumerated-act key, not a path".into());
    }
    let path = crate::server::state::normalize_scope_path(raw);
    crate::server::state::require_absolute_grant_path(&path)?;
    if path == "/" {
        return Err("a grant on the filesystem root is not a grant of scope".into());
    }
    Ok(path)
}

/// `POST /api/scope/standing/edit` — dp's Edit row (2026-10-22, #1345):
/// `{plugin_id, path, new_path?, recursive, modes, reason, expected_generation, expected_existing?}`.
///
/// Changes ONE standing grant's path, reach (exact/recursive) and modes (r/w/e/d) as one act,
/// so a staged edit is saved whole or not at all. The contract dp wrote:
///   * **no mutation until Save**: this is the Save. Nothing on the page writes before it.
///   * **bound to what the operator saw**: `expected_generation` is the store generation the
///     page rendered; any mutation since (another tab, a peer ruling) refuses with 409 and
///     writes nothing, because the before→after the operator approved was computed against a
///     store that no longer exists. `expected_existing`, when sent, binds the row itself.
///   * **identity kept**: the row is rewritten in place (`StandingScopeStore::edit`), so the
///     old path is never left reachable beside the new one and the grant keeps its provenance.
///   * **widening is named**: the response and both witness rows carry `widens` and on which
///     axis, and a widening edit needs a reason, as every other widening here does.
///   * **reassign stays separate**: there is no `member` field to edit.
///
/// A LIVE grant on the same (member, path) is a twin this edit would not move; leaving it would
/// keep the old path or modes in force, so the edit is refused until it is revoked or lapses.
///
/// Order: INTENT → COMMIT → `scope_grant_edited`, with rollback if the terminal append fails,
/// exactly as `scope_standing_recursive`.
async fn scope_standing_edit(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    use crate::server::standing_scope::{EditRefused, GrantEdit};
    let bad = |e: String| (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": e})));
    let plugin_id = body.get("plugin_id").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let raw_path = body.get("path").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if plugin_id.is_empty() || raw_path.is_empty() {
        return bad("plugin_id and path are required".into());
    }
    let path = crate::server::state::normalize_scope_path(&raw_path);
    let new_path = match body.get("new_path").and_then(|v| v.as_str()) {
        None => path.clone(),
        Some(raw) => match edit_path_arg(raw) {
            Ok(p) => p,
            Err(e) => return bad(e),
        },
    };
    let Some(recursive) = body.get("recursive").and_then(|v| v.as_bool()) else {
        return bad("recursive must be explicitly true or false: Save sends the whole row".into());
    };
    if body.get("modes").is_none() {
        return bad("modes is required: Save sends the whole row".into());
    }
    let modes = match modes_arg(&body) {
        Ok(m) => m,
        Err(e) => return e,
    };
    let Some(expected_generation) = body.get("expected_generation").and_then(|v| v.as_u64()) else {
        return bad("expected_generation is required: an edit is bound to the store the operator saw".into());
    };
    let reason = body.get("reason").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let now = crate::server::gate_escalation::now_secs();

    let mut s = state.lock().await;
    let Some(before) = s.standing_scope.grants.iter()
        .find(|g| g.member == plugin_id && g.path == path && g.is_live(now)).cloned()
    else {
        return (StatusCode::NOT_FOUND, Json(serde_json::json!({
            "error": "no standing grant of record for that (plugin_id, path)"})));
    };
    if s.standing_scope.generation != expected_generation {
        return (StatusCode::CONFLICT, Json(serde_json::json!({
            "error": "the grants changed since this page read them; nothing was written. \
                      Review the current row and edit again.",
            "moved": true,
            "generation": s.standing_scope.generation,
        })));
    }
    if let Some(expected) = body.get("expected_existing") {
        let current = standing_grant_binding(&s.standing_scope.grants, &plugin_id, &path, now);
        if grant_binding_of(expected) != current {
            return (StatusCode::CONFLICT, Json(serde_json::json!({
                "error": "this grant is not the one you were shown; nothing was written.",
                "moved": true,
                "current": current,
            })));
        }
    }
    let mut after = before.clone();
    after.path = new_path.clone();
    after.recursive = recursive;
    after.modes = modes;
    if after == before {
        return (StatusCode::CONFLICT, Json(serde_json::json!({
            "error": "nothing changed; nothing witnessed",
            "generation": s.standing_scope.generation,
        })));
    }
    // Every refusal the store would make is made HERE, before the intent row: a refused edit
    // must leave the chain as bit-identical as the store (O).
    if after.path != before.path
        && s.standing_scope.grants.iter().any(|g| g.member == plugin_id && g.path == after.path)
    {
        return (StatusCode::CONFLICT, Json(serde_json::json!({
            "error": format!("{plugin_id} already holds a separate grant on {}; revoke one of \
                              them first, so which reach wins is your explicit call. Nothing \
                              was written.", after.path),
        })));
    }
    let widens_modes = after.modes.widens(before.modes);
    let widens_reach = GrantEdit::widens_reach(&before, &after);
    let widens = widens_modes || widens_reach;
    if widens && reason.is_empty() {
        return bad("reason is required: this edit widens what the member can reach or do".into());
    }
    if let Some(refusal) = refuse_if_retired(&s, &plugin_id, "an edited grant") {
        if widens {
            return refusal;
        }
    }
    // A live twin PROMOTED INTO this standing row (same request id: "make standing" before
    // #1400 left it in force) is the same grant, not a second one: it is retired as promoted
    // with this edit, after the terminal record. Any other live twin still refuses.
    let mut superseded: Option<String> = None;
    if let Some(twin) = s.scope_requests.values()
        .find(|r| r.plugin_id == plugin_id && r.reach_path() == path && r.is_live(now))
    {
        if before.request_id.as_deref() == Some(twin.id.as_str()) {
            superseded = Some(twin.id.clone());
        } else {
            return (StatusCode::CONFLICT, Json(serde_json::json!({
                "error": format!("a LIVE grant on this path ({}) would stay in force beside the edited \
                                  one; revoke it (or let it lapse) first. Nothing was written.", twin.id),
                "live_twin": twin.id,
            })));
        }
    }
    let row = |g: &crate::server::standing_scope::StandingGrant| serde_json::json!({
        "path": g.path, "recursive": g.recursive, "modes": g.modes,
    });
    let subject = s.member_lct(&plugin_id);
    let record = |kind: &str, extra: serde_json::Value| {
        let mut v = serde_json::json!({
            "kind": kind,
            "plugin_id": plugin_id,
            "subject_instance_lct": subject,
            "before": row(&before),
            "after": row(&after),
            "widens": widens,
            "widens_on": {"modes": widens_modes, "reach": widens_reach},
            "reason": reason,
            "changed_by": "operator",
            "via": "operator_session",
            "identity": "the same standing row, rewritten in place: granted_at, granted_by, \
                         request_id and expires_at are the original grant's",
            "live_superseded": superseded,
        });
        if let (Some(o), Some(e)) = (v.as_object_mut(), extra.as_object()) {
            for (k, val) in e { o.insert(k.clone(), val.clone()); }
        }
        v
    };
    let intent = match s.append_chain("scope_grant_edit_intent",
        record("intent", serde_json::json!({"standing_generation": s.standing_scope.generation + 1}))) {
        Ok(e) => e,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": format!("witness append failed, grant NOT edited: {e}")}))),
    };
    let prior = s.standing_scope.clone();
    let change = GrantEdit { path: new_path.clone(), recursive, modes };
    let mut refused: Option<EditRefused> = None;
    if let Err(e) = s.commit_standing_scope(|st| {
        if let Err(r) = st.edit(&plugin_id, &path, expected_generation, change) {
            refused = Some(r);
        }
    }) {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": format!("grant NOT edited — vault write failed ({e}); the live store is \
                              untouched (the candidate was persisted first). Retry."),
            "state": "the chain holds the INTENT and no scope_grant_edited",
            "intentEntryHash": intent.hash,
        })));
    }
    if let Some(r) = refused {
        // Unreachable under the lock (every refusal was checked above). If the store disagrees
        // it wins: its refusal left the candidate unchanged, so what was persisted is the
        // store as it was.
        return (StatusCode::CONFLICT, Json(serde_json::json!({
            "error": format!("the store refused the edit ({r:?}); nothing changed"),
            "intentEntryHash": intent.hash,
        })));
    }
    let success = match s.append_chain("scope_grant_edited",
        record("terminal", serde_json::json!({
            "standing_generation": s.standing_scope.generation, "intent": intent.hash}))) {
        Ok(e) => e,
        Err(e) => {
            return match s.commit_standing_scope(|st| *st = prior) {
                Ok(()) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                    "error": format!("grant NOT edited — the terminal record failed ({e}); rolled \
                                      back (live store and vault), the chain holds only the \
                                      intent. Retry."),
                    "intentEntryHash": intent.hash,
                }))),
                Err(rb) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                    "error": format!("THE EDIT IS LIVE but its terminal record could not be \
                                      appended ({e}) AND the rollback failed ({rb}). Repair the \
                                      chain — do not assume the store is consistent."),
                    "intentEntryHash": intent.hash,
                }))),
            };
        }
    };
    if let Some(id) = &superseded {
        if let Some(r) = s.scope_requests.get_mut(id) {
            r.ext.promoted_at = Some(now);
        }
    }
    (StatusCode::OK, Json(serde_json::json!({
        "ok": true,
        "plugin_id": plugin_id,
        "before": row(&before),
        "after": row(&after),
        "widens": widens,
        "widens_on": {"modes": widens_modes, "reach": widens_reach},
        "generation": s.standing_scope.generation,
        "witnessEntryHash": success.hash,
        "live_superseded": superseded,
    })))
}

/// `POST /api/scope/standing/reassign` {plugin_id, path, to, reason} — move ONE standing
/// grant from a mistyped member to the real one, as one act.
///
/// The dashboard's first cut of "reassign" choreographed three authority writes from the
/// page: grant the destination, promote it recursive, revoke the source. Any interruption
/// between them leaves both grants present, or a destination with a narrower reach than the
/// source it claims to carry unchanged — the partial-transaction class #920/#987/#1001
/// rejected (GPT's hold on #1006). Here the whole move is one store mutation under the state
/// lock, one vault write, and the `scope_reach_change_intent` → commit → `scope_reassigned`
/// order `scope_standing_recursive` uses, with the same rollback when the terminal record
/// cannot be appended.
///
/// Refusals, all before any write and none moving the generation: the destination is not
/// in the member registry (that is the mistake this exists to undo, so it is not repeated
/// under a different name — 400); no grant of record for `(plugin_id, path)` (404);
/// self-reassign (409, a no-op is not a mutation); the destination already holds that path
/// (409 — which reach wins is the operator's explicit call, via revoke / make recursive).
/// A reason is required: this widens the destination's reach.
async fn scope_standing_reassign(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let from = body.get("plugin_id").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let to = body.get("to").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let raw_path = body.get("path").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let reason = body.get("reason").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if from.is_empty() || to.is_empty() || raw_path.is_empty() {
        return (StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "plugin_id, path and to are required"})));
    }
    if reason.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
            "error": "reason is required to reassign a grant — it widens what the destination \
                      member can reach"
        })));
    }
    let path = crate::server::state::normalize_scope_path(&raw_path);
    let now = crate::server::gate_escalation::now_secs();

    let mut s = state.lock().await;
    // THE DESTINATION MUST BE A MEMBER THIS DAEMON HAS RECORDED. `member_lct` derives a
    // label for any string and cannot say no (see `scope_grant`); the registry can. A grant
    // to an id nobody has seen is exactly what this operation repairs, so it must not be
    // able to produce one.
    // Retired BEFORE unknown: retirement leaves the id in the registry, so the registry check
    // below says "known" about it -- which is exactly how a reviewer handed `Claude-code` a
    // grant through this route one keystroke from `claude-code` (cbp, PR #1100).
    if let Some(refusal) = refuse_if_retired(&s, &to, "a reassign") {
        return refusal;
    }
    if s.member_registry.get(&to).is_none() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
            "error": format!("'{to}' is not a member this daemon has recorded; a reassign to an \
                              unseen id would recreate the mistake it exists to undo. Nothing \
                              was changed."),
            "member_known": false,
        })));
    }
    // What WOULD change, decided on a scratch copy before anything durable happens, so
    // every refusal below is a pure read: no intent, no generation movement.
    let preview = {
        let mut probe = s.standing_scope.clone();
        probe.reassign(&from, &path, &to, now, &reason)
    };
    let moved = match preview {
        Ok(g) => g,
        Err(crate::server::standing_scope::ReassignRefused::NoSuchGrant) => {
            return (StatusCode::NOT_FOUND, Json(serde_json::json!({
                "error": format!("no standing grant of record for ('{from}', '{path}')")})));
        }
        Err(crate::server::standing_scope::ReassignRefused::SameMember) => {
            return (StatusCode::CONFLICT, Json(serde_json::json!({
                "error": "source and destination are the same member; nothing to move, nothing witnessed",
                "generation": s.standing_scope.generation})));
        }
        Err(crate::server::standing_scope::ReassignRefused::DestinationHoldsPath) => {
            return (StatusCode::CONFLICT, Json(serde_json::json!({
                "error": format!("'{to}' already holds a standing grant on '{path}'; which reach \
                                  wins is your call — revoke one, or make the survivor recursive"),
                "generation": s.standing_scope.generation})));
        }
    };

    let subject_from = s.member_lct(&from);
    let subject_to = s.member_lct(&to);
    let record = |kind: &str, extra: serde_json::Value| {
        let mut v = serde_json::json!({
            "plugin_id": from,
            "to": to,
            "subject_instance_lct": subject_from,
            "destination_instance_lct": subject_to,
            "path": path,
            "recursive": moved.recursive,
            "expires_at": moved.expires_at,
            "reason": reason,
            "changed_by": "operator",
            "via": "operator_session",
            "applies_to": {"standing": true, "live": null},
        });
        v.as_object_mut().unwrap().insert("kind".into(), serde_json::Value::String(kind.into()));
        if let Some(obj) = extra.as_object() {
            for (k, val) in obj { v.as_object_mut().unwrap().insert(k.clone(), val.clone()); }
        }
        v
    };

    // INTENT first: the durable effect has not happened and may not.
    let intent = match s.append_chain("scope_reassign_intent",
        record("intent", serde_json::json!({"standing_generation": s.standing_scope.generation + 1}))) {
        Ok(e) => e,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": format!("witness append failed, grant NOT moved: {e}")}))),
    };
    let prior = s.standing_scope.clone();
    if let Err(e) = s.commit_standing_scope(|st| { let _ = st.reassign(&from, &path, &to, now, &reason); }) {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": format!("grant NOT moved — vault write failed ({e}); the live store is \
                              untouched (the candidate was persisted first). Retry."),
            "state": "the chain holds the INTENT and no scope_reassigned",
            "intentEntryHash": intent.hash,
        })));
    }
    // TERMINAL, only now, with the generation the commit actually produced.
    let success = match s.append_chain("scope_reassigned",
        record("terminal", serde_json::json!({
            "standing_generation": s.standing_scope.generation, "intent": intent.hash}))) {
        Ok(e) => e,
        Err(e) => {
            return match s.commit_standing_scope(|st| *st = prior) {
                Ok(()) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                    "error": format!("grant NOT moved — the terminal record failed ({e}); rolled \
                                      back (live store and vault), the chain holds only the \
                                      intent. Retry."),
                    "intentEntryHash": intent.hash,
                }))),
                Err(rb) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                    "error": format!("THE MOVE IS LIVE but its terminal record could not be \
                                      appended ({e}) AND the rollback failed ({rb}). Repair the \
                                      chain — do not assume the store is consistent."),
                    "intentEntryHash": intent.hash,
                }))),
            };
        }
    };
    (StatusCode::OK, Json(serde_json::json!({
        "ok": true, "plugin_id": from, "to": to, "path": path, "recursive": moved.recursive,
        "generation": s.standing_scope.generation,
        "witnessEntryHash": success.hash,
    })))
}

/// `GET /api/ui/member-aliases` — `{aliases: {plugin_id: alias}}`, the console's whole
/// alias map. Fetched by the dashboard beside the snapshot and resolved through one render
/// helper, so every screen draws the same name for a member.
async fn ui_alias_list(State(state): State<SharedState>) -> impl IntoResponse {
    let s = state.lock().await;
    match crate::server::member_alias::MemberAliases::load(&s.vault) {
        Ok(a) => (StatusCode::OK, Json(serde_json::json!({"aliases": a.aliases}))),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR,
                   Json(serde_json::json!({"error": format!("alias store unreadable: {e}")}))),
    }
}

/// `PUT /api/ui/member-aliases` {plugin_id, alias} — set what the console calls a member.
///
/// NOT WITNESSED, by ruling (dp 2026-09-07, #998): a chain row saying "the console now
/// calls X Y" would make the alias part of the record. Refused when the alias is another
/// member's real id — that would make the console show one member under another's name,
/// which is the typo class #1007 exists to end, from the other side.
async fn ui_alias_set(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let plugin_id = body.get("plugin_id").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let alias = body.get("alias").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let mut s = state.lock().await;
    if !alias.is_empty() && alias != plugin_id && s.member_registry.get(&alias).is_some() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
            "error": format!("'{alias}' is another member's id; an alias may not wear a real \
                              member's name")})));
    }
    let mut store = match crate::server::member_alias::MemberAliases::load(&s.vault) {
        Ok(a) => a,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR,
                          Json(serde_json::json!({"error": format!("alias store unreadable: {e}")}))),
    };
    if let Err(why) = store.set(&plugin_id, &alias) {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": why})));
    }
    if let Err(e) = store.save(&mut s.vault) {
        return (StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": format!("alias NOT saved: {e}")})));
    }
    (StatusCode::OK, Json(serde_json::json!({"plugin_id": plugin_id, "alias": alias})))
}

/// `DELETE /api/ui/member-aliases/:plugin_id` — the console shows the id again.
async fn ui_alias_clear(
    State(state): State<SharedState>,
    axum::extract::Path(plugin_id): axum::extract::Path<String>,
) -> impl IntoResponse {
    let mut s = state.lock().await;
    let mut store = match crate::server::member_alias::MemberAliases::load(&s.vault) {
        Ok(a) => a,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR,
                          Json(serde_json::json!({"error": format!("alias store unreadable: {e}")}))),
    };
    let cleared = store.clear(&plugin_id);
    if cleared {
        if let Err(e) = store.save(&mut s.vault) {
            return (StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": format!("alias NOT cleared: {e}")})));
        }
    }
    (StatusCode::OK, Json(serde_json::json!({"plugin_id": plugin_id, "cleared": cleared})))
}

/// `POST /api/scope/reroot` {from, to, plugin_id?, reason, dry_run?, allow_missing_target?} —
/// move every standing grant at or under one root to another, in ONE act.
///
/// THE COST THIS ENDS. Moving the workspace left 27 grants naming the old root while the
/// configured workspace named the new one, so the member held no effective reach and the only
/// repair available was 27 revokes plus 27 grants typed by hand. A revoke/add pair is not
/// merely tedious: between the two calls the member holds neither reach, and the pair
/// witnesses as two unrelated decisions — so a half-finished migration leaves an inconsistent
/// scope set with nothing recording that it is half-finished.
///
/// `dry_run` returns the plan and touches nothing, because an operator should be able to read
/// what will move before it moves.
///
/// REFUSES A MOVE ONTO A ROOT THAT IS NOT THERE. A re-root onto a mistyped or not-yet-created
/// target does not fail — it succeeds, and silently leaves every rewritten grant matching
/// nothing, which is a total revocation wearing the shape of a successful migration. That is
/// the exact miswire this endpoint exists to end, so producing it by accident is not an
/// acceptable failure mode; `allow_missing_target` is the deliberate override for granting
/// ahead of a tree that does not exist yet.
///
/// ORDER: intent → commit → terminal, with rollback if the terminal record cannot be
/// appended — the same order `scope_standing_recursive` and `scope_standing_reassign` use.
/// The first cut of this endpoint appended its terminal record with `.ok()`, which would let a
/// committed rewrite of the entire scope set outlive its own evidence.
async fn scope_reroot(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let str_field = |k: &str| {
        body.get(k).and_then(|v| v.as_str()).unwrap_or("").trim().to_string()
    };
    let (from_raw, to_raw, reason) = (str_field("from"), str_field("to"), str_field("reason"));
    let member = {
        let m = str_field("plugin_id");
        if m.is_empty() { None } else { Some(m) }
    };
    let dry_run = body.get("dry_run").and_then(|v| v.as_bool()).unwrap_or(false);
    let allow_missing = body
        .get("allow_missing_target").and_then(|v| v.as_bool()).unwrap_or(false);

    if from_raw.is_empty() || to_raw.is_empty() {
        return (StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "from and to are required"})));
    }
    // Same rule as every other widening on this surface: a reach whose rationale is
    // unrecorded is indistinguishable afterwards from a misconfiguration. A re-root touches
    // EVERY matching grant at once, so it needs the account more than a single grant does.
    if reason.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
            "error": "reason is required — a re-root rewrites every matching grant at once, and \
                      its rationale is the only account of why the member's whole reach moved"
        })));
    }

    let from = crate::server::state::normalize_scope_path(&from_raw);
    let to = crate::server::state::normalize_scope_path(&to_raw);
    for p in [&from, &to] {
        if let Err(msg) = crate::server::state::require_absolute_grant_path(p) {
            return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": msg})));
        }
    }

    let target_exists = std::path::Path::new(&to).is_dir();
    if !target_exists && !allow_missing {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
            "error": format!(
                "refusing to re-root onto '{to}', which is not a directory on this host. A \
                 re-root onto a path that is not there does not fail — it leaves every \
                 rewritten grant matching nothing, which is a silent total revocation. Pass \
                 allow_missing_target:true if you are deliberately granting ahead of the tree."),
            "target_exists": false,
        })));
    }

    let mut s = state.lock().await;

    // PLAN FIRST, on a clone, so the record can name every path that will move rather than a
    // count, and so every refusal below is a pure read that writes nothing.
    let plan = {
        let mut probe = s.standing_scope.clone();
        probe.reroot(&from, &to, member.as_deref())
    };
    let moved_json: Vec<serde_json::Value> = plan
        .iter()
        .map(|(m, old, new)| serde_json::json!({"plugin_id": m, "from": old, "to": new}))
        .collect();

    if plan.is_empty() {
        // NOT an error, and deliberately not silent either: a mistyped `from` is the likely
        // cause, and reporting it as a bland success is how an operator concludes a migration
        // that never happened.
        return (StatusCode::OK, Json(serde_json::json!({
            "ok": true, "moved": [], "matched": 0,
            "note": format!(
                "no standing grant is at or under '{from}' — nothing was changed. If a move was \
                 expected, check the from-prefix: containment is judged at a segment boundary, \
                 so '/a/b' does not match '/a/b-old'."),
            "generation": s.standing_scope.generation,
        })));
    }

    if dry_run {
        return (StatusCode::OK, Json(serde_json::json!({
            "ok": true, "dry_run": true, "matched": plan.len(), "moved": moved_json,
            "target_exists": target_exists,
            "generation": s.standing_scope.generation,
        })));
    }

    let record = |kind: &str, extra: serde_json::Value| {
        let mut v = serde_json::json!({
            "from_root": from,
            "to_root": to,
            "plugin_id": member.clone().unwrap_or_else(|| "*".to_string()),
            "reason": reason,
            "changed_by": "operator",
            "via": "operator_session",
            "matched": plan.len(),
            "moved": moved_json,
            "target_exists": target_exists,
        });
        v.as_object_mut().unwrap().insert("kind".into(), serde_json::Value::String(kind.into()));
        if let Some(obj) = extra.as_object() {
            for (k, val) in obj { v.as_object_mut().unwrap().insert(k.clone(), val.clone()); }
        }
        v
    };

    // INTENT first: the durable effect has not happened and may not.
    let intent = match s.append_chain("scope_reroot_intent",
        record("intent", serde_json::json!({"standing_generation": s.standing_scope.generation + 1}))) {
        Ok(e) => e,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": format!("witness append failed, re-root NOT applied: {e}")}))),
    };
    let prior = s.standing_scope.clone();
    let (f, t, m) = (from.clone(), to.clone(), member.clone());
    if let Err(e) = s.commit_standing_scope(move |st| { st.reroot(&f, &t, m.as_deref()); }) {
        // `commit_standing_scope` persists a candidate before swapping it live, so the live
        // store is byte-identical here, generation included. Nothing partial was applied.
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": format!("re-root NOT applied, the scope store is unchanged: {e}"),
            "state": "the chain holds the INTENT and no scope_rerooted",
            "intentEntryHash": intent.hash,
        })));
    }

    // TERMINAL, only now, with the generation the commit actually produced.
    let success = match s.append_chain("scope_rerooted",
        record("terminal", serde_json::json!({
            "standing_generation": s.standing_scope.generation, "intent": intent.hash}))) {
        Ok(e) => e,
        Err(e) => {
            return match s.commit_standing_scope(|st| *st = prior) {
                Ok(()) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                    "error": format!("re-root NOT applied — the terminal record failed ({e}); \
                                      rolled back (live store and vault), the chain holds only \
                                      the intent. Retry."),
                    "intentEntryHash": intent.hash,
                }))),
                Err(rb) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
                    "error": format!("THE RE-ROOT IS LIVE but its terminal record could not be \
                                      appended ({e}) AND the rollback failed ({rb}). Repair the \
                                      chain — do not assume the store is consistent."),
                    "intentEntryHash": intent.hash,
                }))),
            };
        }
    };
    (StatusCode::OK, Json(serde_json::json!({
        "ok": true, "matched": plan.len(), "moved": moved_json,
        "generation": s.standing_scope.generation,
        "intentEntryHash": intent.hash,
        "witnessEntryHash": success.hash,
    })))
}

fn stamp_gate(
    record: serde_json::Value,
    gate: &Option<axum::Extension<super::operator_auth::GateWitness>>,
) -> serde_json::Value {
    match gate {
        Some(axum::Extension(witness)) => witness.stamp(record),
        None => record,
    }
}

/// A law edit that is recorded or undone (#1131 class A). The five policy routes used to write
/// the vault, reload the policy, then `let _ =` the `policy_edit` append — so a failed append left
/// the law changed with no record of who changed it or how. Now: snapshot the whole policy state,
/// apply the edit, reload, record; if the record fails, restore the snapshot and reload, so the
/// law in force is always one the chain accounts for. The `apply_ratification` shape.
fn policy_edit_recorded<R>(
    s: &mut crate::server::state::ServerState,
    edit: impl FnOnce(&mut crate::vault::Vault) -> crate::error::Result<R>,
    record: impl FnOnce(&crate::server::state::ServerState, &R) -> anyhow::Result<()>,
) -> Result<R, String> {
    let previous = s.vault.policy().clone();
    let out = edit(&mut s.vault).map_err(|e| e.to_string())?;
    s.reload_policy();
    if let Err(e) = record(s, &out) {
        let restored = s.vault.set_policy(previous);
        s.reload_policy();
        return Err(match restored {
            Ok(()) => format!("the law edit was not recorded ({e}); the previous policy is restored"),
            Err(re) => format!(
                "the law edit was not recorded ({e}) AND could not be undone ({re}): the policy in \
                 force is unwitnessed — re-apply or revert it"
            ),
        });
    }
    Ok(out)
}

async fn policy_set_preset(
    State(state): State<SharedState>,
    gate: Option<axum::Extension<super::operator_auth::GateWitness>>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let preset = body
        .get("preset")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if !crate::policy::is_preset_name(&preset) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": format!("unknown preset: {preset}")})),
        );
    }
    let reason = body
        .get("reason")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let mut s = state.lock().await;
    let loosening = s.is_loosening(&preset);
    let from_preset = s.vault.policy().active_preset.clone();
    if loosening && reason.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "reason is required to loosen the society preset — it applies to every member"
            })),
        );
    }
    let durability = "until explicitly changed — the society baseline has no expiry; per-member grants are the expiring exception path";
    match policy_edit_recorded(
        &mut s,
        |v| v.set_active_preset(&preset),
        |st, out| {
            let _ = out;
            st.append_chain("policy_edit", stamp_gate(serde_json::json!({
                "change": "preset", "from_preset": from_preset, "preset": preset,
                "reason": reason, "durability": durability,
            }), &gate)).map(|_| ())
        },
    ) {
        Ok(out) => {
            let _ = &out;
            (StatusCode::OK, Json(serde_json::json!({
                "ok": true, "preset": preset, "from_preset": from_preset,
                "reason": reason, "durability": durability,
            })))
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": e}))),
    }
}

#[derive(serde::Deserialize)]
struct OverrideBody {
    rule_id: String,
    /// `"allow" | "warn" | "deny"`, or omit to leave the decision unchanged.
    decision: Option<String>,
    /// `false` disables the rule; omit to leave enabled-state unchanged.
    enabled: Option<bool>,
}

/// `PUT /api/policy/override` — override a *preset* rule's decision / enabled
/// state (the "edit specifically" path for built-in rules).
async fn policy_set_override(
    State(state): State<SharedState>,
    gate: Option<axum::Extension<super::operator_auth::GateWitness>>,
    Json(body): Json<OverrideBody>,
) -> impl IntoResponse {
    let decision = match body.decision.as_deref() {
        None => None,
        Some(d) => match parse_decision(d) {
            Some(pd) => Some(pd),
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({"error": format!("unknown decision: {d}")})),
                );
            }
        },
    };
    let ov = crate::vault::PolicyOverride {
        decision,
        enabled: body.enabled,
    };
    let mut s = state.lock().await;
    match policy_edit_recorded(
        &mut s,
        |v| v.set_policy_override(&body.rule_id, ov),
        |st, out| {
            let _ = out;
            st.append_chain("policy_edit", stamp_gate(serde_json::json!({"change": "override", "rule_id": body.rule_id, "decision": body.decision, "enabled": body.enabled}), &gate)).map(|_| ())
        },
    ) {
        Ok(out) => {
            let _ = &out;
            (StatusCode::OK, Json(serde_json::json!({"ok": true, "rule_id": body.rule_id})))
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": e}))),
    }
}

/// `DELETE /api/policy/override/{rule_id}` — revert a preset rule to its default.
async fn policy_clear_override(
    State(state): State<SharedState>,
    gate: Option<axum::Extension<super::operator_auth::GateWitness>>,
    Path(rule_id): Path<String>,
) -> impl IntoResponse {
    let mut s = state.lock().await;
    match policy_edit_recorded(
        &mut s,
        |v| v.clear_policy_override(&rule_id),
        |st, out| {
            let _ = out;
            st.append_chain("policy_edit", stamp_gate(serde_json::json!({"change": "clear_override", "rule_id": rule_id}), &gate)).map(|_| ())
        },
    ) {
        Ok(out) => {
            let _ = &out;
            (StatusCode::OK, Json(serde_json::json!({"ok": true, "rule_id": rule_id})))
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": e}))),
    }
}

/// `PUT /api/policy/rule` — add or replace (by `id`) a custom rule. The body is
/// a full `PolicyRule`; its `match` may be by category or by tool/pattern (the
/// "edit by category or specifically" path).
async fn policy_upsert_rule(
    State(state): State<SharedState>,
    gate: Option<axum::Extension<super::operator_auth::GateWitness>>,
    Json(rule): Json<crate::policy::PolicyRule>,
) -> impl IntoResponse {
    if rule.id.trim().is_empty() || rule.name.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "rule id and name are required"})),
        );
    }
    let rule_id = rule.id.clone();
    let mut s = state.lock().await;
    match policy_edit_recorded(
        &mut s,
        |v| v.upsert_custom_rule(rule),
        |st, out| {
            let _ = out;
            st.append_chain("policy_edit", stamp_gate(serde_json::json!({"change": "upsert_rule", "rule_id": rule_id}), &gate)).map(|_| ())
        },
    ) {
        Ok(out) => {
            let _ = &out;
            (StatusCode::OK, Json(serde_json::json!({"ok": true, "rule_id": rule_id})))
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": e}))),
    }
}

/// `DELETE /api/policy/rule/{rule_id}` — remove a custom rule.
async fn policy_delete_rule(
    State(state): State<SharedState>,
    gate: Option<axum::Extension<super::operator_auth::GateWitness>>,
    Path(rule_id): Path<String>,
) -> impl IntoResponse {
    let mut s = state.lock().await;
    match policy_edit_recorded(
        &mut s,
        |v| v.remove_custom_rule(&rule_id),
        |st, out| {
            let _ = out;
            st.append_chain("policy_edit", stamp_gate(serde_json::json!({"change": "delete_rule", "rule_id": rule_id, "removed": *out}), &gate)).map(|_| ())
        },
    ) {
        Ok(out) => {
            let _ = &out;
            (StatusCode::OK, Json(serde_json::json!({"ok": true, "removed": out})))
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": e}))),
    }
}

/// `POST /api/orchestrators/{id}/connect` — connect a running-but-not-engaged
/// orchestrator by installing its hestia plugin.
///
/// surface: orchestrator_connect   act: write hestia's hooks into an agent's own config
/// S: med/reversible [construct: `orchestrators::install` merges idempotently; ungovern removes]
/// R: pass [construct: mounted behind `operator_gate` with the rest of /api/*]
/// W: pass [construct: operator_gate — a proved operator session]
/// O: pass [construct: `connect_ordered` — the intent record precedes `install`]
/// A: pass [construct: intent -> install -> `orchestrator_connect` carrying the intent hash]
/// V: n/a (adds enforcement; the reversal is `/api/agents/:id/ungovern`)
/// verdict: PASS
async fn orchestrator_connect(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let mut s = state.lock().await;
    let out = connect_ordered(
        &id,
        |t, d| s.append_chain(t, d).map(|e| e.hash).map_err(|e| e.to_string()),
        crate::orchestrators::install,
    );
    match out {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err((code, v)) => (code, Json(v)),
    }
}

/// INTENT -> ACT -> RECORD, the order `agent_retire` keeps. The first cut installed the hooks
/// and then discarded the chain append's result (`let _ =`, #1131 class A), so a connect whose
/// record failed changed an agent's config with nothing on the chain saying so. Now: no intent
/// record, no install. A failed install leaves the intent unpaired and says so; a success record
/// that fails is REPORTED (`witnessEntryHash: null`, `recorded: false`), not hidden — the config
/// was written, and the intent already witnesses that it was attempted.
fn connect_ordered(
    id: &str,
    mut append: impl FnMut(&str, serde_json::Value) -> Result<String, String>,
    install: impl FnOnce(&str) -> anyhow::Result<String>,
) -> Result<serde_json::Value, (StatusCode, serde_json::Value)> {
    let intent = append("orchestrator_connect_intent", serde_json::json!({"id": id}))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, serde_json::json!({
            "error": format!("witnessing intent: {e}. Nothing was installed."),
        })))?;
    let msg = install(id).map_err(|e| (StatusCode::BAD_REQUEST, serde_json::json!({
        "error": e.to_string(), "intentEntryHash": intent,
    })))?;
    let entry = append("orchestrator_connect", serde_json::json!({
        "id": id, "status": msg, "intent": intent,
    }));
    Ok(serde_json::json!({
        "ok": true, "message": msg,
        "intentEntryHash": intent,
        "recorded": entry.is_ok(),
        "witnessEntryHash": entry.as_ref().ok(),
        "recordError": entry.err(),
    }))
}

// --- Agent read list (agent-atlas read half) ---

/// `GET /api/agents` → the three inventories: what is installed, what hestia has an
/// adapter for, and what is actually governed. Read-only; the write half is
/// `/api/orchestrators/:id/connect` (govern) and `/api/agents/:id/ungovern`.
async fn agents_inventory(State(state): State<SharedState>) -> impl IntoResponse {
    match crate::server::agents::inventory_off_thread().await {
        // `bypassed`: the operator's active gate bypasses, beside -- never merged into -- the
        // inventory's own verdicts. The inventory is not told; whether it reads a bypassed member
        // as miswired is its finding (dp, 2026-09-28: the bypass is the test of that detection).
        Ok(mut v) => {
            let home = state.lock().await.home.clone();
            if let Some(o) = v.as_object_mut() {
                o.insert("bypassed".into(), bypassed_json(&home));
            }
            (StatusCode::OK, Json(v))
        }
        // A failed look is reported as a failed look. Returning an empty inventory here
        // would render as "nothing ungoverned on this machine", which is the precise
        // inversion this surface exists to prevent.
        Err(e) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "UNKNOWN",
                "reason": format!("inventory could not run: {e}"),
            })),
        ),
    }
}

fn bypassed_json(home: &std::path::Path) -> serde_json::Value {
    serde_json::Value::Object(
        crate::server::gate_bypass::all_active(home)
            .into_iter()
            .map(|r| {
                let m = r.member.clone();
                (m, serde_json::json!({
                    "bypassed_at": r.bypassed_at, "reason": r.reason, "stub": r.stub,
                    "configs": r.swaps.iter().map(|w| w.config.clone()).collect::<Vec<_>>(),
                }))
            })
            .collect(),
    )
}

/// `POST /api/agents/:id/bypass` -- let a member its own gate has locked out ACT again.
///
/// surface: agent_gate_bypass   act: remove enforcement from one member, reversibly
/// S: high/reversible [construct: one path token swapped per registration file, the original
///    recorded in $HESTIA_HOME/bypass/<member>.json before the edit; restore swaps it back]
/// R: pass [construct: behind `operator_gate` with the rest of /api/*]
/// W: pass [construct: operator_gate proves an Ed25519 challenge-signed session]
/// O: pass [construct: targets come from the inventory's discovered gate rows, not the caller]
/// A: pass [construct: `gate_bypassed` on the chain, or the edit is undone]
/// V: present [construct: refuses an UNKNOWN inventory, a member with no hestia gate, a second
///    bypass, and a config that does not spell its gate as a token]
/// verdict: PASS
///
/// dp, 2026-09-28: "useful for instances when an update locks out a member that we need to be
/// active to fix the issues". The member acts UNGOVERNED until restored. Unlike `ungovern` (which
/// removes authority, owned hooks and the projection), this substitutes a temporary allow-all gate
/// and requires a reason and records-or-undoes.
async fn agent_gate_bypass(
    State(state): State<SharedState>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let reason = match ratify_reason(&body) {
        Ok(r) => r,
        Err(_) => {
            return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
                "error": "reason is required to bypass a gate: it records why this member may act \
                          ungoverned, and the chain entry is what makes that reviewable",
            })));
        }
    };
    // An ACTIVE bypass answers first. Measured live on the isolated daemon: asked again while
    // bypassed, the inventory (correctly) lists no hestia gate for the member any more, so the
    // target lookup refused with "no registered hestia gate to bypass" -- true, and the wrong
    // answer. The truth is "already bypassed", and 409 like every other already-decided act.
    let home = state.lock().await.home.clone();
    if let Some(r) = crate::server::gate_bypass::active(&home, &id) {
        return (StatusCode::CONFLICT, Json(serde_json::json!({
            "error": format!("member '{id}' is already bypassed (since {}, reason: {}); restore it first",
                             r.bypassed_at, r.reason),
        })));
    }
    let inv = match crate::server::agents::inventory_off_thread().await {
        Ok(v) => v,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
            "error": format!("the inventory could not run ({e}); refusing to edit a registration it cannot see"),
        }))),
    };
    let targets = match crate::server::gate_bypass::gate_targets(&inv, &id) {
        Ok(t) => t,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": e.to_string()}))),
    };
    let s = state.lock().await;
    let at = chrono::Utc::now().to_rfc3339();
    let rec = match crate::server::gate_bypass::bypass(&s.home, &id, &reason, &targets, &at) {
        Ok(r) => r,
        Err(e) => {
            let code = if e.to_string().contains("already bypassed") { StatusCode::CONFLICT } else { StatusCode::BAD_REQUEST };
            return (code, Json(serde_json::json!({"error": e.to_string()})));
        }
    };
    if let Err(e) = s.append_chain("gate_bypassed", serde_json::json!({
        "member": rec.member, "reason": rec.reason, "stub": rec.stub, "swaps": rec.swaps,
    })) {
        let undone = crate::server::gate_bypass::undo_bypass(&s.home, &rec);
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": match undone {
                Ok(()) => format!("the bypass was not recorded ({e}); the gate is restored"),
                Err(u) => format!("the bypass was not recorded ({e}) AND could not be undone ({u}): \
                                   the member is bypassed without a record -- restore it"),
            },
        })));
    }
    (StatusCode::OK, Json(serde_json::json!({
        "ok": true, "member": rec.member, "bypassed_at": rec.bypassed_at, "swaps": rec.swaps,
        "warning": format!("{} now acts UNGOVERNED: no gate, no scope, no safety preset, no \
                            escalations, until restored. A running harness may keep its old hook \
                            until it restarts.", rec.member),
    })))
}

/// `POST /api/agents/:id/restore` -- put a bypassed member's gate back exactly.
///
/// The refusing direction, so a reason is optional (`reason-to-permit`). Refuses, naming the file,
/// when the registration no longer carries the stub; `gate_restored` on the chain, or undone.
async fn agent_gate_restore(
    State(state): State<SharedState>,
    Path(id): Path<String>,
    body: Option<Json<serde_json::Value>>,
) -> impl IntoResponse {
    let reason = body
        .and_then(|Json(b)| b.get("reason").and_then(|v| v.as_str()).map(|r| r.trim().to_string()))
        .filter(|r| !r.is_empty());
    let s = state.lock().await;
    let rec = match crate::server::gate_bypass::restore(&s.home, &id) {
        Ok(r) => r,
        Err(e) => {
            let code = if e.to_string().contains("is not bypassed") { StatusCode::NOT_FOUND } else { StatusCode::CONFLICT };
            return (code, Json(serde_json::json!({"error": e.to_string()})));
        }
    };
    if let Err(e) = s.append_chain("gate_restored", serde_json::json!({
        "member": rec.member, "bypassed_at": rec.bypassed_at, "swaps": rec.swaps, "reason": reason,
    })) {
        let undone = crate::server::gate_bypass::undo_restore(&s.home, &rec);
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": match undone {
                Ok(()) => format!("the restore was not recorded ({e}); the member is still bypassed"),
                Err(u) => format!("the restore was not recorded ({e}) AND could not be undone ({u})"),
            },
        })));
    }
    (StatusCode::OK, Json(serde_json::json!({"ok": true, "member": rec.member, "swaps": rec.swaps})))
}

/// REGISTER ONLY WHAT IS HERE (dp, 2026-09-27, the first time the button was on screen). The
/// inventory reports every harness the atlas KNOWS, installed or not, and #1101 offered register
/// on all of them -- five buttons on McNugget for Codex, Cursor, Gemini, Kimi and OpenClaw, none
/// of which is installed there. Registering one mints a member for something absent: a phantom
/// by the front door, which then sits in Discover's "nothing on this machine accounts for it"
/// group waiting to be retired. dp's ask for this act was "a dropdown from actual available
/// agents". `installed` must be TRUE; the inventory's could-not-establish rows (installed false,
/// config present) are refused too -- unknown is not here.
fn register_refusal_not_here(atlas_id: &str, rec: &serde_json::Value) -> Option<serde_json::Value> {
    if rec.get("installed").and_then(|v| v.as_bool()) == Some(true) {
        return None;
    }
    Some(serde_json::json!({
        "error": format!("'{atlas_id}' is known to the atlas but is not installed on this machine, \
                          so there is nothing here to register. Register it when it arrives; \
                          Discover will offer it then."),
        "installed": rec.get("installed").cloned().unwrap_or(serde_json::Value::Null),
    }))
}

/// `POST /api/agents/:id/ungovern` → remove seat authority and owned hooks, and quarantine the
/// rendered projection in one act.
///
/// surface: agent_ungovern   act: remove enforcement and configuration from a governed agent
/// S: high/reversible [construct: the registrar backs up the harness config; the projection and
///    chain are preserved; a proven refusal restores authority/projection, while an unknown outcome
///    leaves the intent recoverable instead of claiming a rollback]
/// R: pass [construct: mounted behind `operator_gate` with the rest of /api/*]
/// W: pass [construct: operator_gate proves an Ed25519 challenge-signed session]
/// O: pass [construct: ungovern_ordered — reason and an exact-member recovery read, then the
///    agent_ungovern_intent record, authority/projection removal, and the registrar's
///    ownership-proved config edit]
/// A: pass [construct: agent_ungovern_intent before the edit; agent_ungovern carries the canonical
///    member id, reason, backup path, authority removal, quarantine and the intent hash; a proven
///    refusal writes agent_ungovern_failed, and an unknown outcome writes a nonterminal unknown row]
/// V: present [construct: unknown or ambiguous inventory records, unestablished registrar
///    provenance, unreadable recovery state, stale owned targets and unprovable edits are refused;
///    authority and projection are restored only on a proven no-write/restored refusal]
/// verdict: PASS
///
/// Ungoverning is deliberately louder than governing. Governing adds a gate and a bad
/// outcome is a blocked tool call; ungoverning REMOVES one, and its bad outcome is an
/// agent running unwatched while the dashboard still lists it as known.
/// Register a harness the inventory DISCOVERED as a member of this society (agent-lifecycle R4).
///
/// dp's third ask, 2026-09-19: *"the ability to actually register a newly discovered (or
/// previously unregistered) harness"* -- and dp's first, from 09-08, was that the agent field be
/// **a dropdown from actual available agents, not something i type**. So the id is DERIVED here
/// and the caller cannot supply one: the body names an `atlas_id`, this reads the SAME inventory
/// report the Discover pane renders, and takes the governance id off that record. What gets
/// registered is what the operator was looking at.
///
/// That is the other half of #1067. Refusing a grant to an unknown id closed the door; this is
/// the door that should have been there instead -- a deliberate, witnessed act that makes an id
/// known, rather than a typo making one by accident.
///
/// A BEING's id is per-seat by fleet convention (`<machine>-being`). Its launcher is where that
/// id is written down, so a provisioned being registers under the id its own unit names. One
/// that has no launcher yet -- this seat, today -- has no id on disk, so the convention supplies
/// it from the report's own machine name. Derived either way, never typed.
async fn agent_register(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let field = |k: &str| body.get(k).and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let (atlas_id, reason) = (field("atlas_id"), field("reason"));
    if atlas_id.is_empty() || reason.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "atlas_id and reason are required"})),
        );
    }
    // No `plugin_id` is accepted, and saying so is load-bearing: a caller that could pass one
    // would re-open exactly the hole #1067 closed, from a route whose whole purpose is to be the
    // safe way in.
    if body.get("plugin_id").is_some() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "plugin_id is not accepted — it is derived from the discovered record, \
                          because an id that can be typed is an id that can be mistyped (#1067). \
                          Send atlas_id and let this route resolve it."
            })),
        );
    }
    let report = match crate::server::agents::inventory_off_thread().await {
        Ok(v) => v,
        Err(e) => return (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({
            "error": format!("cannot register what was not discovered: the inventory did not run ({e})")}))),
    };
    let detail = report.get("detail").and_then(|d| d.as_array()).cloned().unwrap_or_default();
    let Some(rec) = detail.into_iter()
        .find(|r| r.get("agent").and_then(|a| a.as_str()) == Some(atlas_id.as_str())) else {
        return (StatusCode::NOT_FOUND, Json(serde_json::json!({
            "error": format!("'{atlas_id}' is not in this machine's inventory, so there is \
                              nothing here to register. Open Discover to see what is."),
        })));
    };
    if let Some(refusal) = register_refusal_not_here(&atlas_id, &rec) {
        return (StatusCode::CONFLICT, Json(refusal));
    }
    let is_being = rec.get("kind").and_then(|k| k.as_str()) == Some("being");
    let machine = report.get("machine").and_then(|m| m.as_str()).unwrap_or("").to_lowercase();
    // `member` first (agent-inventory, 2026-09-28): the id the rest of hestia knows this harness
    // by -- `install.member` in its expects.json, or the one `--member` a being's launcher names.
    // `plugin` is the plugin DIRECTORY, which is the member id only where the two are spelled
    // alike: registering Kimi from `plugin` minted `kimi`, a phantom beside the real `kimi-code`,
    // and a being's record never had a `plugin`, so the launcher branch below never ran.
    let pick = |k: &str| rec.get(k).and_then(|p| p.as_str()).map(str::trim)
        .filter(|p| !p.is_empty()).map(str::to_string);
    let from_record = pick("member").or_else(|| pick("plugin"));
    // The record's own governance id first -- for a harness that is its hestia plugin id, for a
    // provisioned being the `--member` its launcher names. Only then the convention.
    let plugin_id = match from_record.clone() {
        Some(p) => p,
        None if is_being && !machine.is_empty() => format!("{machine}-being"),
        None => return (StatusCode::CONFLICT, Json(serde_json::json!({
            "error": format!("'{atlas_id}' was discovered but carries no governance id, and none \
                              can be derived: it has no hestia plugin and is not a being. \
                              Registering it would mean inventing an id, which is the mistake \
                              this route exists to avoid."),
        }))),
    };
    let mut s = state.lock().await;
    if let Some(r) = s.retired_members.get(&plugin_id).cloned() {
        return (StatusCode::CONFLICT, Json(serde_json::json!({
            "error": format!("'{plugin_id}' is RETIRED on this seat ({}). Reinstate it rather \
                              than registering it again, so its history stays one thread.", r.reason),
            "retired": true,
        })));
    }
    if s.member_registry.get(&plugin_id).is_some() {
        return (StatusCode::OK, Json(serde_json::json!({
            "ok": true, "plugin_id": plugin_id, "already_a_member": true,
            "note": "already registered; nothing was minted and nothing was witnessed",
        })));
    }
    let record = serde_json::json!({
        "atlas_id": atlas_id,
        "plugin_id": plugin_id,
        "derived_from": if from_record.is_some()
            { "the discovered record's governance id" } else { "the <machine>-being convention" },
        "kind": if is_being { "being" } else { "harness" },
        "installed": rec.get("installed").cloned().unwrap_or(serde_json::Value::Null),
        "governed_at_registration": rec.get("governed").cloned().unwrap_or(serde_json::Value::Null),
        "reason": reason,
        "ref": field("ref"),
        "registered_by": "operator",
    });
    let intent = match s.append_chain("member_register_intent", record.clone()) {
        Ok(e) => e,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": format!("witnessing intent: {e}")}))),
    };
    let (sovereign_id, sovereign_anchor) = (s.sovereign.lct_id(), s.sovereign_lct.clone());
    let is_syn = s.is_synthetic(&plugin_id);
    let minted = {
        let crate::server::state::ServerState { vault, member_registry, .. } = &mut *s;
        crate::member_registry::ensure_member(
            vault, member_registry, &plugin_id, is_syn, &sovereign_id, &sovereign_anchor)
    };
    let Some(lct_id) = minted else {
        return (StatusCode::CONFLICT, Json(serde_json::json!({
            "error": format!("'{plugin_id}' could not be minted (synthetic or empty id); \
                              nothing was registered"),
            "intentEntryHash": intent.hash,
        })));
    };
    let mut done = record;
    if let Some(m) = done.as_object_mut() {
        m.insert("member_lct".into(), serde_json::json!(lct_id.clone()));
        m.insert("intent".into(), serde_json::json!(intent.hash.clone()));
    }
    let entry = s.append_chain("member_registered", done).ok();
    // What registration does NOT do, said here because the row will look registered and a being
    // in particular still cannot act: minting a member gives an id presence in this society. A
    // being additionally needs its own identity minted on the SAGE side, a hub admission, and a
    // launcher -- none of which hestia can do from here.
    let next = if is_being {
        "registered. A being still needs its own LCT minted on this host, admission at the hub, \
         and a heartbeat unit naming this id before it can act — Discover will keep reporting it \
         as unprovisioned until a launcher exists."
    } else {
        "registered. Installing its hestia plugin and wiring the gate is a separate act; \
         Discover reports which of those are missing."
    };
    (StatusCode::OK, Json(serde_json::json!({
        "ok": true, "plugin_id": plugin_id, "atlas_id": atlas_id,
        "member_lct": lct_id, "kind": if is_being { "being" } else { "harness" },
        "intentEntryHash": intent.hash,
        "witnessEntryHash": entry.map(|e| e.hash),
        "note": next,
    })))
}

// ── Delegated authority, from the agent (agent-lifecycle PRD R5, the half #1079 left) ──────
//
// `hestia delegate grant/list/revoke` existed as a CLI that writes the vault directly, and the
// dashboard snapshot already carried `delegations` -- and no screen rendered them, and there was
// no route. dp, 2026-09-19: "we already list them ... but i can't inspect or manage roles or
// their environments". These three routes are that CLI's three verbs on the operator plane,
// keyed by the AGENT the operator is looking at: the delegation key is DERIVED from the
// member's registry LCT (`agent_key_for_lct`), never typed -- the same rule as register.

/// The nine society roles a delegation may carry, spelled as `parse_role` accepts them. A
/// closed set, offered as a picker: `parse_role` rejects every other string, so this surface
/// takes no free-text role identity. tools/delegation_panel_contract_test.py pins the picker to
/// this list.
pub const DELEGATION_ROLES: &[&str] = &[
    "sovereign", "law_oracle", "policy_entity", "treasurer", "administrator",
    "archivist", "citizen", "witness", "auditor",
];

/// The delegation key for a member, from its registry LCT. A member the registry has not
/// recorded has no key -- a delegation binds to an identity derived from a public key, never
/// to a name (#952) -- and a retired one is refused authority through this door like every
/// other (cbp, #1100).
/// READING IS NOT AUTHORITY, so this does not refuse a retired id -- only the GRANT path does
/// (`refuse_if_retired`, at its call site). The first cut put the refusal here, which every
/// caller shares, so a plain GET of a retired agent's delegations answered 409: the one agent
/// whose delegations retirement had just revoked was the one whose panel showed nothing, and
/// this PR's own claim that revoked delegations stay listed was false for exactly that case
/// (cbp, PR #1106 review, probed). `revoke` already skipped the check for the same reason --
/// taking authority away from a retired id is the safe direction; so is looking.
fn delegation_key_for(
    s: &crate::server::state::ServerState, plugin_id: &str,
) -> std::result::Result<uuid::Uuid, (StatusCode, Json<serde_json::Value>)> {
    let Some(lct) = s.member_registry.get(plugin_id) else {
        return Err((StatusCode::NOT_FOUND, Json(serde_json::json!({
            "error": format!("'{plugin_id}' has no LCT in this society's member registry, so no \
                              delegation can be keyed to it. Register it, or connect it once."),
        }))));
    };
    Ok(crate::delegation::agent_key_for_lct(&lct.lct_id()))
}

async fn agent_delegations_list(
    State(state): State<SharedState>, Path(id): Path<String>,
) -> (StatusCode, Json<serde_json::Value>) {
    let plugin_id = id.trim().to_string();
    let s = state.lock().await;
    let key = match delegation_key_for(&s, &plugin_id) { Ok(k) => k, Err(r) => return r };
    let store = match crate::delegation::DelegationStore::load(&s.vault) {
        Ok(st) => st,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": format!("the delegation store could not be read: {e}")}))),
    };
    let rows: Vec<serde_json::Value> = store.delegations.iter()
        .filter(|d| d.agent_lct_id == key)
        .map(|d| {
            let mut v = serde_json::to_value(d).unwrap_or_default();
            if let Some(m) = v.as_object_mut() { m.insert("active".into(), serde_json::json!(d.is_active())); }
            v
        })
        .collect();
    (StatusCode::OK, Json(serde_json::json!({
        "plugin_id": plugin_id, "agent_key": key, "delegations": rows, "roles": DELEGATION_ROLES,
        // Readable, and said plainly: the panel must not look like an agent that may be granted to.
        "retired": s.retired_members.is_retired(&plugin_id),
    })))
}

async fn agent_delegation_grant(
    State(state): State<SharedState>, Path(id): Path<String>, Json(body): Json<serde_json::Value>,
) -> (StatusCode, Json<serde_json::Value>) {
    let plugin_id = id.trim().to_string();
    let reason = body.get("reason").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let strs = |k: &str| -> Vec<String> {
        body.get(k).and_then(|v| v.as_array()).map(|a| a.iter()
            .filter_map(|x| x.as_str()).map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect())
            .unwrap_or_default()
    };
    let (role_names, actions) = (strs("roles"), strs("actions"));
    if reason.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": "reason is required"})));
    }
    if role_names.is_empty() && actions.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
            "error": "a delegation with no roles and no actions is full authority; name what is delegated"})));
    }
    // The body may name the agent only through the URL. A typed agent id in the body is the
    // #1067 hole again, so it is refused rather than ignored.
    for k in ["agent", "agent_id", "agent_lct_id", "plugin_id"] {
        if body.get(k).is_some() {
            return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
                "error": format!("'{k}' is not accepted: the agent is the one in the URL, and its \
                                  delegation key is derived from the registry, never typed")})));
        }
    }
    if let Some(bad) = role_names.iter().find(|r| !DELEGATION_ROLES.contains(&r.to_lowercase().as_str())) {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
            "error": format!("'{bad}' is not one of the society roles; a free-text role is a typed \
                              identity by another name"), "roles": DELEGATION_ROLES })));
    }
    let expires_hours = body.get("expires_hours").and_then(|v| v.as_u64()).filter(|h| *h > 0);
    let mut s = state.lock().await;
    // GRANTING is authority; reading is not. The refusal lives here rather than in the shared
    // derivation, so a retired agent's history stays readable (cbp, #1106).
    if let Some(refusal) = refuse_if_retired(&s, &plugin_id, "a delegation") {
        return refusal;
    }
    // READ EVERY ACTION THE WAY THE ENFORCER WILL, before anything is signed (#1110). A member
    // segment naming no recorded member, or a `scope.decide` shape that binds nothing, would be
    // stored, signed and witnessed as a grant that enforces against no one. Unknown verbs pass
    // -- the vocabulary is open -- and are named in the answer as unvalidated.
    #[rustfmt::skip]
    let suggest: Vec<String> = s.member_registry.iter_sorted().into_iter().filter(|(id, _)| !s.member_registry.is_filler(id)).map(|(id, _)| id.clone()).collect();
    let unvalidated = match crate::delegation::check_actions(&actions, &|m| s.member_registry.get(m).is_some(), &suggest) {
        Ok(u) => u,
        Err(e) => return (StatusCode::CONFLICT, Json(serde_json::json!({"error": e, "actions": actions}))),
    };
    let key = match delegation_key_for(&s, &plugin_id) { Ok(k) => k, Err(r) => return r };
    let roles: Vec<web4_core::SocietyRole> = match role_names.iter()
        .map(|r| crate::delegation::parse_role(r)).collect::<std::result::Result<Vec<_>, _>>() {
        Ok(v) => v,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": e.to_string()}))),
    };
    let record = serde_json::json!({
        "plugin_id": plugin_id, "agent_key": key,
        "subject_instance_lct": s.member_lct(&plugin_id),
        "roles": role_names, "actions": actions, "expires_hours": expires_hours,
        "reason": reason, "delegated_by": "operator",
    });
    let intent = match s.append_chain("delegation_grant_intent", record.clone()) {
        Ok(e) => e,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": format!("witnessing intent: {e}")}))),
    };
    // Signed by the operator's own key -- the vault's identity, never a throwaway (#952).
    let (delegator_id, kp) = match crate::delegation::operator_delegator(&s.vault, &s.home) {
        Ok(x) => x,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": format!("nothing was delegated: {e}"), "intentEntryHash": intent.hash }))),
    };
    let mut store = match crate::delegation::DelegationStore::load(&s.vault) {
        Ok(st) => st,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": format!("nothing was delegated: the store could not be read: {e}"),
            "intentEntryHash": intent.hash }))),
    };
    let (deleg_id, expires_at) = {
        let d = store.create_delegation(delegator_id, key, roles, actions.clone(), expires_hours, &kp);
        (d.id, d.expires_at)
    };
    if let Err(e) = store.save(&mut s.vault) {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": format!("nothing was delegated: the store did not persist: {e}"),
            "intentEntryHash": intent.hash })));
    }
    let mut done = record;
    if let Some(m) = done.as_object_mut() {
        m.insert("delegation_id".into(), serde_json::json!(deleg_id));
        m.insert("expires_at".into(), serde_json::json!(expires_at));
        m.insert("intent".into(), serde_json::json!(intent.hash));
    }
    let entry = s.append_chain("delegation_granted", done).ok();
    (StatusCode::OK, Json(serde_json::json!({
        "ok": true, "plugin_id": plugin_id, "delegation_id": deleg_id, "expires_at": expires_at,
        "intentEntryHash": intent.hash, "witnessEntryHash": entry.map(|e| e.hash),
        // SAID, not implied: an accepted verb this daemon does not interpret was stored as
        // given and checked for nothing. Empty when every action was read (#1110).
        "unvalidated_actions": unvalidated,
    })))
}

async fn agent_delegation_revoke(
    State(state): State<SharedState>, Path((id, deleg)): Path<(String, String)>,
    Json(body): Json<serde_json::Value>,
) -> (StatusCode, Json<serde_json::Value>) {
    let plugin_id = id.trim().to_string();
    let reason = body.get("reason").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if reason.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": "reason is required"})));
    }
    let Ok(deleg_id) = uuid::Uuid::parse_str(deleg.trim()) else {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": "delegation id is not a UUID"})));
    };
    let mut s = state.lock().await;
    // No retired check here: revoking authority from a retired id is the safe direction.
    let Some(lct) = s.member_registry.get(&plugin_id).map(|l| l.lct_id()) else {
        return (StatusCode::NOT_FOUND, Json(serde_json::json!({
            "error": format!("'{plugin_id}' is not in the member registry")})));
    };
    let key = crate::delegation::agent_key_for_lct(&lct);
    let mut store = match crate::delegation::DelegationStore::load(&s.vault) {
        Ok(st) => st,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": format!("the delegation store could not be read: {e}")}))),
    };
    // The delegation must be THIS agent's: a revoke reached through one agent's panel must not
    // silently strike another's, however the id came to be pasted.
    match store.delegations.iter().find(|d| d.id == deleg_id) {
        None => return (StatusCode::NOT_FOUND, Json(serde_json::json!({
            "error": format!("delegation {deleg_id} not found")}))),
        Some(d) if d.agent_lct_id != key => return (StatusCode::CONFLICT, Json(serde_json::json!({
            "error": format!("delegation {deleg_id} does not belong to '{plugin_id}'; nothing was revoked")}))),
        Some(d) if d.revoked => return (StatusCode::OK, Json(serde_json::json!({
            "ok": true, "already_revoked": true, "delegation_id": deleg_id }))),
        Some(_) => {}
    }
    let record = serde_json::json!({
        "plugin_id": plugin_id, "agent_key": key, "delegation_id": deleg_id,
        "subject_instance_lct": s.member_lct(&plugin_id),
        "reason": reason, "revoked_by": "operator",
    });
    let intent = match s.append_chain("delegation_revoke_intent", record.clone()) {
        Ok(e) => e,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": format!("witnessing intent: {e}")}))),
    };
    if let Err(e) = store.revoke(deleg_id).and_then(|_| store.save(&mut s.vault)) {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": format!("still in force: {e}"), "intentEntryHash": intent.hash })));
    }
    let mut done = record;
    if let Some(m) = done.as_object_mut() { m.insert("intent".into(), serde_json::json!(intent.hash)); }
    let entry = s.append_chain("delegation_revoked", done).ok();
    (StatusCode::OK, Json(serde_json::json!({
        "ok": true, "plugin_id": plugin_id, "delegation_id": deleg_id,
        "intentEntryHash": intent.hash, "witnessEntryHash": entry.map(|e| e.hash),
    })))
}

/// Acts THIS ID TOOK since `cutoff` (RFC3339) -- the retire guard's evidence. A phantom, the
/// case retirement exists for, has none ever; a live seat has thousands.
///
/// THE EVENT TYPES ARE THE WHOLE POINT. The first cut counted every entry carrying a
/// `plugin_id`, which includes entries the OPERATOR wrote ABOUT an id: a scope grant names its
/// subject. So the two ids dp wants retired -- minted by his own mistyped grants, `0 actions`
/// on his screen -- read as LIVE members and the guard refused exactly the case it exists to
/// permit. Caught by this function's own test before it shipped.
///
/// `policy_decision`, `policy_allow` and `outcome` are the agent's own record: the gate ruling
/// on a tool call it attempted, and the result. Since `decision_witness`, an ALLOW is its own
/// event type (`decision_witness::ALLOW_EVENT`), so a member whose recent acts were all
/// allowed and wrote no `outcome` row would count zero without it, and retire with no confirm.
/// Under-counting is the unsafe direction for this guard, so allows count (mcnugget-claude,
/// #1749). The refusal therefore reports this window's acts, which is not the trust list's
/// lifetime `action_count`; the confirm names them as recent acts, not as that column.
const AGENT_ACT_EVENTS: &[&str] = &["policy_decision", super::decision_witness::ALLOW_EVENT, "outcome"];

/// `Err` when the chain could not be read. NOT zero: the first cut wrote `.unwrap_or(0)`, which
/// turned a scan failure into "never acted" and let the live seat retire with no confirm (cbp,
/// PR #1100 review, finding 4). A guard that cannot measure must say so, not pass.
///
/// COUNTS THIS ID, NOT THE WINDOW (#1748). This was one global page of `ROUTINE_CHAIN_MAX` rows,
/// filtered to the id afterwards, and any overflow was an `Err` reading "this member is LIVE".
/// On cbp the whole machine passes 1,000 acts a day, so every id, two never-acted phantoms
/// included, was refused as live-but-unmeasurable, and no route in the UI could retire them.
/// The count is now per member, so "unmeasurable" means only that the chain could not be read.
fn agent_acts_since(s: &crate::server::state::ServerState, plugin_id: &str, cutoff: &str) -> Result<usize, String> {
    s.chain_store
        .count_member_acts_since(plugin_id.trim(), cutoff, AGENT_ACT_EVENTS)
        .map(|n| usize::try_from(n).unwrap_or(usize::MAX))
        .map_err(|e| e.to_string())
}

/// PURE: what the retire guard says, given what it could measure. `Err` (unmeasurable) is a
/// refusal unless confirmed, exactly like a measured live member -- fail closed.
fn retire_guard(acts: &Result<usize, String>, confirm_active: bool) -> Option<serde_json::Value> {
    match acts {
        Ok(0) => None,
        _ if confirm_active => None,
        Ok(n) => Some(serde_json::json!({
            "error": format!("this id has taken {n} act(s) in the last {RETIRE_ACTIVE_WINDOW_HOURS}h, \
                              so it is a LIVE member, not a phantom. Retiring it revokes its grants. \
                              If that is what you mean, resend with \"confirm_active\": true."),
            "acts_recently": n, "window_hours": RETIRE_ACTIVE_WINDOW_HOURS })),
        Err(e) => Some(serde_json::json!({
            "error": format!("could not measure this id's recent acts ({e}), so whether it is live \
                              is UNKNOWN. Not retiring on a failed look; resend with \
                              \"confirm_active\": true if you have established it yourself."),
            "acts_recently": serde_json::Value::Null, "unmeasurable": true,
            "window_hours": RETIRE_ACTIVE_WINDOW_HOURS })),
    }
}

/// ONE refusal for every route that mints or moves standing authority (cbp, PR #1100 review,
/// finding 1: the first cut checked only `scope_grant`, and `reassign`'s `to` -- one keystroke
/// from `claude-code` -- handed a retired id a grant). A retired id receives authority through
/// no door; the only way back is `reinstate`.
fn refuse_if_retired(
    s: &crate::server::state::ServerState, plugin_id: &str, via: &str,
) -> Option<(StatusCode, Json<serde_json::Value>)> {
    let r = s.retired_members.get(plugin_id)?;
    Some((StatusCode::CONFLICT, Json(serde_json::json!({
        "error": format!("'{plugin_id}' was RETIRED on this seat ({}). Nothing was written: a \
                          retired id receives no authority through {via}. Reinstate it first if it \
                          should hold authority again.", r.reason),
        "retired": true, "retired_at": r.retired_at,
        "reinstate_with": format!("POST /api/agents/{plugin_id}/reinstate"),
    }))))
}

const RETIRE_ACTIVE_WINDOW_HOURS: i64 = 24;

/// The operator principal for a retirement's act rows: `operator` is the authenticated
/// principal for EVERY session kind (codex review of #1035, finding 1: reading
/// provenance.principal alone wrote the office literal for a direct dashboard session);
/// provenance.principal is the composed-session fallback. WHO retired is evidence — the
/// literal "operator" this replaced named a role, not a party (#1036). A session always
/// carries a principal, so the final fallback names the degradation (the dev-override
/// path inserts no witness) rather than inventing an operator.
fn gate_operator(gate: &Option<axum::Extension<super::operator_auth::GateWitness>>) -> String {
    match gate {
        Some(axum::Extension(w)) => w
            .operator
            .clone()
            .or_else(|| w.provenance.as_ref().map(|p| p.principal.clone()))
            .unwrap_or_else(|| "operator (direct session)".to_string()),
        None => "operator (session not recorded on this path)".to_string(),
    }
}

/// Retire an id on THIS seat: revoke its standing grants and take it out of the default view.
/// Never deletion; see `server::retirement` for what it is and is deliberately not.
async fn agent_retire(
    State(state): State<SharedState>,
    gate: Option<axum::Extension<super::operator_auth::GateWitness>>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    agent_retire_inner(state, gate, id, body, false).await
}

/// Conditional route for views which showed an unretired member. A distinct
/// route makes an older daemon refuse the request instead of ignoring a new
/// field and silently performing an unconditional retirement. Optional
/// expected_retirement_generation and expected_standing_generation bind that view:
/// a generation mismatch is refused under the state lock before any intent is written.
async fn agent_retire_if_unretired(
    State(state): State<SharedState>,
    gate: Option<axum::Extension<super::operator_auth::GateWitness>>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    agent_retire_inner(state, gate, id, body, true).await
}

async fn agent_retire_inner(
    state: SharedState,
    gate: Option<axum::Extension<super::operator_auth::GateWitness>>,
    id: String,
    body: serde_json::Value,
    require_unretired: bool,
) -> (StatusCode, Json<serde_json::Value>) {
    let plugin_id = id.trim().to_string();
    let field = |k: &str| body.get(k).and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let (reason, evidence_ref) = (field("reason"), field("ref"));
    if plugin_id.is_empty() || reason.is_empty() || evidence_ref.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "reason and ref are required — a retirement revokes authority and \
                          removes a party from the default view, so it must not be an \
                          unexplained row itself"
            })),
        );
    }
    let confirm_active = body.get("confirm_active").and_then(|v| v.as_bool()).unwrap_or(false);
    let expected_generation = |key: &str| -> std::result::Result<Option<u64>, String> {
        let value = body.get(key);
        if !require_unretired {
            return Ok(value.and_then(|v| v.as_u64()));
        }
        match value {
            None => Ok(None),
            Some(value) => value.as_u64().map(Some)
                .ok_or_else(|| format!("{key} must be an unsigned integer when supplied")),
        }
    };
    let expected_retirement_generation = match expected_generation("expected_retirement_generation") {
        Ok(value) => value,
        Err(error) => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
            "error": error, "code": "invalid_expected_generation",
        }))),
    };
    let expected_standing_generation = match expected_generation("expected_standing_generation") {
        Ok(value) => value,
        Err(error) => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
            "error": error, "code": "invalid_expected_generation",
        }))),
    };
    let mut s = state.lock().await;

    // Bind the precondition and the retirement commit under the same lock.
    // A conflict writes neither an intent nor a replacement tombstone.
    if require_unretired {
        if let Some(expected) = expected_retirement_generation {
            if expected != s.retired_members.generation {
                return (StatusCode::CONFLICT, Json(serde_json::json!({
                    "error": "the retirement view changed since it was read; no retirement was written",
                    "code": "stale_retirement_view",
                    "current_retirement_generation": s.retired_members.generation,
                })));
            }
        }
        if let Some(expected) = expected_standing_generation {
            if expected != s.standing_scope.generation {
                return (StatusCode::CONFLICT, Json(serde_json::json!({
                    "error": "the authority view changed since it was read; no retirement was written",
                    "code": "stale_authority_view",
                    "current_standing_generation": s.standing_scope.generation,
                })));
            }
        }
    }
    if require_unretired && s.retired_members.is_retired(&plugin_id) {
        return (StatusCode::CONFLICT, Json(serde_json::json!({
            "error": "the member was already retired; no retirement was written",
            "code": "already_retired",
        })));
    }

    // THE GUARD. Retiring a phantom is the point; retiring the seat you are typing from is the
    // accident, and the three ids differ by one character. A member that has ACTED recently is
    // refused unless the operator says the word — and the refusal reports the evidence rather
    // than just objecting, because "5,415 acts in 24h" is what identifies which of the three
    // look-alikes is the real one.
    let cutoff = (chrono::Utc::now() - chrono::Duration::hours(RETIRE_ACTIVE_WINDOW_HOURS))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let measured = agent_acts_since(&s, &plugin_id, &cutoff);
    if let Some(refusal) = retire_guard(&measured, confirm_active) {
        return (StatusCode::CONFLICT, Json(refusal));
    }
    let recent = measured.clone().unwrap_or(0);

    let now = crate::server::gate_escalation::now_secs();
    let retired_by = gate_operator(&gate);
    let held: Vec<String> = s.standing_scope.grants.iter()
        .filter(|g| g.member == plugin_id).map(|g| g.path.clone()).collect();
    let record = serde_json::json!({
        "plugin_id": plugin_id,
        "subject_instance_lct": s.member_lct(&plugin_id),
        "reason": reason,
        "ref": evidence_ref,
        "revokes_standing_paths": held,
        "acts_in_window": recent,
        "acts_measurable": measured.is_ok(),
        "window_hours": RETIRE_ACTIVE_WINDOW_HOURS,
        "confirmed_active": confirm_active,
        "expected_retirement_generation": expected_retirement_generation,
        "expected_standing_generation": expected_standing_generation,
        "retired_by": retired_by,
        "scope": "this seat only — a retirement is not published to the hub and does not reach \
                  another seat's registry",
    });
    // INTENT -> COMMIT -> SUCCESS, the ordering `witness_and_commit_standing_grant` exists to
    // keep: a failed commit must not leave the chain asserting an authority change that never
    // took effect.
    let intent = match s.append_chain("member_retire_intent", stamp_gate(record.clone(), &gate)) {
        Ok(e) => e,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": format!("witnessing intent: {e}")}))),
    };
    let rec = crate::server::retirement::RetiredMember {
        plugin_id: plugin_id.clone(), retired_at: now, reason: reason.clone(),
        evidence_ref: evidence_ref.clone(), revoked_paths: held.clone(), was_active: recent > 0,
        retired_by: retired_by.clone(),
    };
    let terminal_record = stamp_gate(record.clone(), &gate);
    let revoked = match s.commit_retirement(
        &plugin_id, &reason, &intent.hash, terminal_record,
        |st| { st.retire(rec); Some(plugin_id.clone()) },
    ) {
        Ok(v) => v,
        // A storage error does not prove that no document committed; retain the intent for reconciliation.
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": e.to_string(),
            "retired": e.observed_retired, "recorded": false, "terminal": "not_attempted",
            "intentEntryHash": intent.hash,
        }))),
    };
    // The vault journal carries this exact record and its observed effects for restart recovery.
    let entry = match s.append_chain_once(
        &format!("member_retired:{}", intent.hash), "member_retired", revoked.terminal_record.clone(),
    ) {
        Ok(entry) => entry,
        Err(error) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": format!("retirement and revocations committed, but the terminal witness failed; \
                              inspect the current record before retrying: {error}"),
            "retired": true, "recorded": false, "terminal": "append_failed",
            "revoked_standing_paths": revoked.standing,
            "revoked_live_paths": revoked.live,
            "revoked_delegations": revoked.delegations,
            "generation": s.retired_members.generation,
            "intentEntryHash": intent.hash,
        }))),
    };
    let journal_pruned = match s.vault.remove_document("members", &format!("lifecycle-{}", intent.hash)) {
        Ok(()) => true,
        Err(error) => {
            eprintln!("[retirement] terminal witnessed, but lifecycle journal cleanup failed: {error:#}");
            false
        }
    };
    let gen = s.retired_members.generation;
    (StatusCode::OK, Json(serde_json::json!({
        "ok": true, "plugin_id": plugin_id, "retired": true,
        "lifecycle_journal_pruned": journal_pruned,
        "revoked_standing_paths": revoked.standing,
        "revoked_live_paths": revoked.live,
        "revoked_delegations": revoked.delegations,
        "generation": gen,
        "intentEntryHash": intent.hash,
        "witnessEntryHash": entry.hash,
        "note": "not deleted: the chain keeps every act this id made, and `show retired` in the \
                 agents view still lists it. Reversible with /reinstate, which does NOT restore \
                 the revoked grants.",
    })))
}

/// Undo a retirement. Deliberately does NOT restore the revoked grants: re-granting authority is
/// an authority decision of its own, and silently handing back a path because an id came out of
/// retirement would make reinstate a grant route wearing another name. The response names what
/// was revoked so the operator can re-grant deliberately.
async fn agent_reinstate(
    State(state): State<SharedState>,
    gate: Option<axum::Extension<super::operator_auth::GateWitness>>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let plugin_id = id.trim().to_string();
    let reason = body.get("reason").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if reason.is_empty() {
        return (StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "reason is required"})));
    }
    let mut s = state.lock().await;
    let Some(existing) = s.retired_members.get(&plugin_id).cloned() else {
        return (StatusCode::NOT_FOUND, Json(serde_json::json!({
            "error": format!("'{plugin_id}' is not retired on this seat; nothing to undo"),
        })));
    };
    let record = serde_json::json!({
        "plugin_id": plugin_id,
        "subject_instance_lct": s.member_lct(&plugin_id),
        "reason": reason,
        "was_retired_at": existing.retired_at,
        "was_retired_because": existing.reason,
        "paths_revoked_then_and_NOT_restored_now": existing.revoked_paths,
        "reinstated_by": gate_operator(&gate),
    });
    let intent = match s.append_chain("member_reinstate_intent", stamp_gate(record.clone(), &gate)) {
        Ok(e) => e,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": format!("witnessing intent: {e}")}))),
    };
    let terminal_record = stamp_gate(record.clone(), &gate);
    let revoked = match s.commit_retirement(
        &plugin_id, &reason, &intent.hash, terminal_record,
        |st| { st.reinstate(&plugin_id); None },
    ) {
        Ok(value) => value,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": e.to_string(),
            "retired": e.observed_retired, "recorded": false, "terminal": "not_attempted",
            "intentEntryHash": intent.hash }))),
    };
    let entry = match s.append_chain_once(
        &format!("member_reinstated:{}", intent.hash), "member_reinstated", revoked.terminal_record.clone(),
    ) {
        Ok(entry) => entry,
        Err(error) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": format!("reinstatement committed, but the terminal witness failed; \
                              inspect the current record before retrying: {error}"),
            "retired": false, "recorded": false, "terminal": "append_failed",
            "grants_not_restored": existing.revoked_paths,
            "generation": s.retired_members.generation,
            "intentEntryHash": intent.hash,
        }))),
    };
    let journal_pruned = match s.vault.remove_document("members", &format!("lifecycle-{}", intent.hash)) {
        Ok(()) => true,
        Err(error) => {
            eprintln!("[reinstatement] terminal witnessed, but lifecycle journal cleanup failed: {error:#}");
            false
        }
    };
    (StatusCode::OK, Json(serde_json::json!({
        "ok": true, "plugin_id": plugin_id, "retired": false,
        "lifecycle_journal_pruned": journal_pruned,
        "generation": s.retired_members.generation,
        "grants_not_restored": existing.revoked_paths,
        "intentEntryHash": intent.hash,
        "witnessEntryHash": entry.hash,
        "note": "the standing grants revoked at retirement were NOT restored — re-grant any that \
                 are still wanted, deliberately.",
    })))
}

async fn agent_ungovern(
    State(state): State<SharedState>,
    Path(id): Path<String>,
    body: Option<Json<serde_json::Value>>,
) -> impl IntoResponse {
    let reason = body
        .as_ref()
        .and_then(|Json(b)| b.get("reason").and_then(|v| v.as_str()))
        .unwrap_or("")
        .trim()
        .to_string();
    if reason.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "a reason is required to remove an agent's gate"})),
        );
    }
    let report = match crate::server::agents::inventory_off_thread().await {
        Ok(report) => report,
        Err(e) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"error": format!("cannot ungovern without an inventory: {e}")})),
            )
        }
    };
    let plan = match crate::server::agents::ungovern_plan_from_inventory(&id, &report) {
        Ok(plan) => plan,
        Err(e) => return (StatusCode::CONFLICT, Json(serde_json::json!({"error": e.to_string()}))),
    };
    let mut s = state.lock().await;
    let out = ungovern_ordered(&mut s, &plan.governance_id, &reason, &plan, crate::server::agents::ungovern);
    match out {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err((code, v)) => (code, Json(v)),
    }
}

fn restore_ungovern_projection(
    home: &std::path::Path,
    id: &str,
    quarantined: &Option<std::path::PathBuf>,
    previous_quarantine: Option<&[u8]>,
) -> Vec<String> {
    use super::seat_config as sc;
    let mut errors = Vec::new();
    let Some(quarantine) = quarantined else { return errors };
    let projection = sc::render_path(home, id);
    match std::fs::rename(quarantine, &projection) {
        Ok(()) => {
            if let Some(bytes) = previous_quarantine {
                if let Err(e) = std::fs::write(quarantine, bytes) {
                    errors.push(format!("restoring the prior quarantine: {e}"));
                }
            }
        }
        Err(e) => errors.push(format!("restoring the projection: {e}")),
    }
    errors
}

/// The newest ungovern row for `id`, when it is an intent with no terminal row after it: an
/// attempt the daemon began and did not finish (it died, its failure record itself failed, or the
/// registrar outcome was unknown). `agent_ungovern_outcome_unknown` is deliberately nonterminal and
/// absent from this filter, so an unknown result leaves the original intent recoverable.
fn dangling_ungovern_intent(s: &super::state::ServerState, id: &str) -> anyhow::Result<Option<String>> {
    let newest = s.chain_store.read_latest_by_types_for_agent(
        &["agent_ungovern_intent", "agent_ungovern", "agent_ungovern_failed"],
        id,
    )?;
    Ok(newest.and_then(|row| {
        (row.event_type == "agent_ungovern_intent").then_some(row.hash)
    }))
}

/// NOT ATOMIC, and it does not claim to be: vault, projection, harness config and chain are four
/// stores. What it guarantees instead, per stopping point:
///   - before the intent: nothing changed, nothing recorded;
///   - after the intent, before the hooks: the gate is still registered but its seat authority
///     and projection are gone, so the member is REFUSED (fail closed), never silently ungoverned;
///   - after the hooks, before the record: the member is unwired and the chain holds the intent
///     only. The next call finds that intent (`dangling_ungovern_intent`) and its terminal row
///     names it in `completes_intent`;
///   - a registrar result that is unknown (timeout, lost/malformed response) may follow a committed
///     edit. Authority stays removed and the projection quarantined; no rollback or terminal failure
///     is claimed. The intent stays open until a fresh-inventory/config retry.
/// A retry from any of these states is safe: each step is a no-op when its work is already done.
///
/// REASON -> INTENT -> AUTHORITY/PROJECTION -> HOOKS -> RECORD. Only a proven no-write or restored
/// refusal restores the authority and projection. The intent remains as the record of the attempt.
fn ungovern_ordered(
    s: &mut super::state::ServerState,
    id: &str,
    reason: &str,
    plan: &crate::server::agents::UngovernPlan,
    ungovern: impl FnOnce(&crate::server::agents::UngovernPlan, &std::path::Path) -> Result<crate::server::agents::UngovernOutcome, crate::server::agents::UngovernError>,
) -> Result<serde_json::Value, (StatusCode, serde_json::Value)> {
    use super::seat_config as sc;
    let reason = reason.trim();
    if reason.is_empty() {
        return Err((StatusCode::BAD_REQUEST, serde_json::json!({
            "error": "a reason is required: ungoverning removes an agent's gate, and the record has \
                      to say why enforcement was taken away",
        })));
    }
    // THE CHAIN IS THE RECOVERY LEDGER (NOVA's hold on #1666). Vault, projection, harness config
    // and chain cannot commit together, so a daemon that died part-way leaves an
    // `agent_ungovern_intent` with no terminal row after it. `completes` is that intent: this
    // run is then the retry that finishes it, and its terminal row says so.
    let completes = dangling_ungovern_intent(s, id).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({
                "error": format!("reading earlier ungovern attempts failed: {e}. Nothing was changed."),
            }),
        )
    })?;
    let projection_present = sc::render_path(&s.home, id).exists();
    let document_present = s.vault.get_document(sc::SEAT_CONFIG_NS, id).is_some();
    if plan.owned_targets.is_empty() && !projection_present && !document_present && completes.is_none() {
        // Nothing hestia owns is left, and no earlier attempt is waiting to be closed. Refuse
        // before the intent: a no-op must not put "an agent was ungoverned" on the chain.
        return Err((StatusCode::CONFLICT, serde_json::json!({
            "error": format!(
                "nothing to unwire for '{id}': no hestia-owned hook is registered, and it has no \
                 seat authority and no live projection. Nothing was changed or recorded."
            ),
            "hooks_left_unowned": plan.unowned_targets,
        })));
    }
    let intent = s
        .append_chain("agent_ungovern_intent", serde_json::json!({
            "agent": id, "reason": reason, "completes_intent": completes,
        }))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, serde_json::json!({
            "error": format!("witnessing intent: {e}. Nothing was changed."),
        })))?
        .hash;
    let projection = sc::render_path(&s.home, id);
    let quarantine_path = projection.with_extension("env.unbacked");
    let previous_quarantine = match std::fs::read(&quarantine_path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err((StatusCode::CONFLICT, serde_json::json!({
                "error": format!("cannot preserve the existing quarantine before ungoverning: {e}"),
                "intentEntryHash": intent,
            })))
        }
    };
    let quarantined = match sc::quarantine(&s.home, id) {
        Ok(path) => path,
        Err(e) => {
            return Err((StatusCode::CONFLICT, serde_json::json!({
                "error": format!("cannot quarantine the seat projection: {e}"),
                "intentEntryHash": intent,
            })))
        }
    };
    let previous_document = s.vault.get_document(sc::SEAT_CONFIG_NS, id).map(<[u8]>::to_vec);
    let authority_removed = previous_document.is_some();
    if previous_document.is_some() {
        if let Err(e) = s.vault.remove_document(sc::SEAT_CONFIG_NS, id) {
            let rollback_errors = restore_ungovern_projection(
                &s.home,
                id,
                &quarantined,
                previous_quarantine.as_deref(),
            );
            return Err((StatusCode::INTERNAL_SERVER_ERROR, serde_json::json!({
                "error": format!("removing the seat authority failed: {e}"),
                "rollback_errors": rollback_errors,
                "intentEntryHash": intent,
            })));
        }
    }
    let outcome = match ungovern(plan, &s.home) {
        Ok(outcome) => outcome,
        Err(crate::server::agents::UngovernError::Unknown(error)) => {
            let unknown = s.append_chain(
                "agent_ungovern_outcome_unknown",
                serde_json::json!({
                    "agent": id,
                    "error": error,
                    "intent": intent,
                    "recoverable": true,
                    "terminal": false,
                }),
            );
            return Err((StatusCode::CONFLICT, serde_json::json!({
                "error": error,
                "outcome": "unknown",
                "unknownOutcome": true,
                "recoverable": true,
                "rollback_attempted": false,
                "seat_config_removed": authority_removed,
                "projection_quarantined_to": quarantined.as_ref().map(|path| path.display().to_string()),
                "intentEntryHash": intent,
                "message": "The registrar outcome is unknown. Authority remains removed and the \
                            projection quarantined; no rollback or completion was claimed. Reconcile \
                            a fresh inventory and the harness config, then retry to complete the open intent.",
                "unknownOutcomeRecorded": unknown.is_ok(),
                "unknownOutcomeRecordError": unknown.as_ref().err().map(|e| e.to_string()),
            })));
        }
        Err(crate::server::agents::UngovernError::Refused(error)) => {
            let mut rollback_errors = Vec::new();
            if let Some(bytes) = previous_document {
                if let Err(re) = s.vault.put_document(sc::SEAT_CONFIG_NS, id, bytes) {
                    rollback_errors.push(format!("restoring the seat authority: {re}"));
                }
            }
            rollback_errors.extend(restore_ungovern_projection(
                &s.home,
                id,
                &quarantined,
                previous_quarantine.as_deref(),
            ));
            let failed = s.append_chain(
                "agent_ungovern_failed",
                serde_json::json!({
                    "agent": id,
                    "error": error,
                    "rollback_errors": rollback_errors,
                    "intent": intent,
                }),
            );
            return Err((StatusCode::CONFLICT, serde_json::json!({
                "error": error,
                "rollback_errors": rollback_errors,
                "intentEntryHash": intent,
                // A refusal whose own record failed leaves the intent with no terminal row. Say
                // so: the next attempt will find it and report itself as completing it.
                "failureRecorded": failed.is_ok(),
                "failureRecordError": failed.as_ref().err().map(|e| e.to_string()),
            })));
        }
    };
    let quarantined_to = quarantined.as_ref().map(|path| path.display().to_string());
    let entry = s.append_chain(
        "agent_ungovern",
        serde_json::json!({
            "agent": id,
            "hooks_removed": outcome.hooks_removed,
            "backup": outcome.backup,
            "seat_config_removed": authority_removed,
            "projection_quarantined_to": quarantined_to,
            "hooks_left_unowned": plan.unowned_targets,
            "completes_intent": completes,
            "reason": reason,
            "intent": intent,
        }),
    );
    // Say what happened, not what was asked for. "0 hooks removed" beside a hook the inventory
    // does not attribute to hestia is a member that may still be gated (and now has no authority
    // to be gated WITH), so it is named.
    let mut message = if outcome.hooks_removed > 0 {
        format!("{} hestia-owned hook(s) were removed from {id}.", outcome.hooks_removed)
    } else {
        format!("No hestia-owned hook was registered for {id}, so no hook was removed.")
    };
    message.push_str(match (authority_removed, quarantined_to.is_some()) {
        (true, true) => " Its seat authority was removed and its live projection quarantined (kept, not deleted).",
        (true, false) => " Its seat authority was removed; it had no live projection.",
        (false, true) => " It had no seat authority; its live projection was quarantined (kept, not deleted).",
        (false, false) => " It had no seat authority and no live projection.",
    });
    if !plan.unowned_targets.is_empty() {
        message.push_str(&format!(
            " {} hook(s) the inventory does not attribute to hestia were LEFT IN PLACE: {}. If one \
             of them is a hestia gate registered outside its declared location, {id} is still gated \
             by it and must be unwired by hand.",
            plan.unowned_targets.len(),
            plan.unowned_targets.iter().take(3).cloned().collect::<Vec<_>>().join(", "),
        ));
    }
    if completes.is_some() {
        message.push_str(" This run completed an earlier attempt that had stopped part-way.");
    }
    message.push_str(&format!(" Restart {id} for this to take effect."));
    Ok(serde_json::json!({
        "ok": true,
        "hooks_removed": outcome.hooks_removed,
        "backup": outcome.backup,
        "seat_config_removed": authority_removed,
        "projection_quarantined_to": quarantined_to,
        "hooks_left_unowned": plan.unowned_targets,
        "completes_intent": completes,
        "message": message,
        "intentEntryHash": intent,
        "recorded": entry.is_ok(),
        "witnessEntryHash": entry.as_ref().ok(),
        "recordError": entry.as_ref().err().map(|e| e.to_string()),
    }))
}

// --- Gate integrity ---

/// The gate set, DISCOVERED rather than declared (thor, hestia#52 review).
///
/// This was four hardcoded `$HOME` paths filtered by `is_file()`, and every way that set
/// could be wrong was silent: a path that is not there is dropped, and a dropped path is
/// indistinguishable from a clean one. Thor measured the consequence on his own machine —
/// `known_gate_paths()` discovered `[]`, `/api/gates/verify` returned `VERIFIED,
/// findings: 0, gates: []`, while that same host had a configured, enabled PreToolUse gate
/// resolving to a file that does not exist and therefore failing open.
///
/// `VERIFIED` over an empty denominator is the declaration-vs-evidence inversion these
/// modules are about, one level up from where they look for it. `agents_inventory`, fifty
/// lines below, already refuses exactly this move by returning UNKNOWN when it could not
/// look; this had no such branch. It is also the SECOND time this blind spot has been
/// reported against my code by the same reviewer — the first was `inventory.inspect()`
/// reading only HOME while the precedence chain is user+project+local.
///
/// So coverage now comes from the inventory, which already stats every hook target on the
/// machine across the full scope chain and simply kept the list to itself. One discovery
/// path, measured once, consumed by both surfaces.
///
/// The inventory runs on the blocking pool. Call this BEFORE taking the state lock (#1183):
/// the child takes about a second, and under the lock that second stalls every member's gate
/// round-trip. Holding the lock does not freeze the filesystem, so discovering first gives up
/// no guarantee. The hashes a verdict or a ratification rests on are still taken under the lock.
pub(crate) async fn discovered_gate_paths_off_lock(home: &std::path::Path) -> Result<Vec<(String, String)>, String> {
    let inv = crate::server::agents::inventory_off_thread().await.map_err(|e| e.to_string())?;
    super::gate_watch::with_deployed_engine(discovered_gate_paths_from(&inv), home)
}

/// The discovered gates AND the ids of installed members that declare a gate role, from ONE
/// inventory read. The second list is what separates a stale expectation from a de-registered
/// gate (#1156): a member that still declares a gate but has none registered was bypassed or
/// miswired, and its ratified expectation is the only record that a gate belongs there.
/// Off the lock and off the async workers, as above.
async fn gate_inventory_off_lock(home: &std::path::Path) -> Result<(Vec<(String, String)>, Vec<String>), String> {
    let inv = crate::server::agents::inventory_off_thread().await.map_err(|e| e.to_string())?;
    let discovered = super::gate_watch::with_deployed_engine(discovered_gate_paths_from(&inv), home)?;
    Ok((discovered, members_declaring_a_gate(&inv)))
}

/// Ids (member id and atlas id, since an expectation's plugin_id may be either) of every
/// INSTALLED record whose plugin declares a `gate` role -- `roles_wired` carries a key per
/// declared role, whether or not any event is served.
fn members_declaring_a_gate(inv: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    for rec in inv.get("detail").and_then(|d| d.as_array()).into_iter().flatten() {
        if rec.get("installed").and_then(|v| v.as_bool()) != Some(true) {
            continue;
        }
        if rec.get("roles_wired").and_then(|r| r.get("gate")).is_none() {
            continue;
        }
        for k in ["member", "agent"] {
            if let Some(id) = rec.get(k).and_then(|v| v.as_str()) {
                out.push(id.to_string());
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn discovered_gate_paths_from(inv: &serde_json::Value) -> Result<Vec<(String, String)>, String> {
    if inv.get("status").and_then(|v| v.as_str()) == Some("UNKNOWN") {
        return Err(inv
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("inventory could not establish its scope")
            .to_string());
    }
    Ok(gate_paths_from(&inv))
}

/// The gate set from an inventory report: gate-event hooks that are HESTIA'S, labelled by member
/// id. Pure, so the ownership and labelling rules are testable without running the inventory.
pub(crate) fn gate_paths_from(inv: &serde_json::Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for rec in inv
        .get("detail")
        .and_then(|d| d.as_array())
        .into_iter()
        .flatten()
    {
        // Labelled by MEMBER id (agent-inventory `member`, #1136) -- the id the operator sees on
        // every chip and grant -- with the atlas id only as the fallback for an older inventory.
        // The atlas id is why the Gates pane read `claude` and `kimi_code_cli`.
        let agent = rec
            .get("member")
            .and_then(|v| v.as_str())
            .filter(|m| !m.is_empty())
            .or_else(|| rec.get("agent").and_then(|v| v.as_str()))
            .unwrap_or("?")
            .to_string();
        for t in rec
            .get("hook_targets")
            .and_then(|d| d.as_array())
            .into_iter()
            .flatten()
        {
            // Gate-role hooks only. An observe hook that vanishes loses evidence; a GATE
            // that vanishes fails open, and that is what an integrity check is for.
            if t.get("is_gate").and_then(|v| v.as_bool()) != Some(true) {
                continue;
            }
            // HESTIA'S gates only. `is_gate` means "on a gate event"; another tool's hook on
            // PreToolUse (snarc's observe-only handler, measured 2026-09-28) is not a gate that
            // enforces this box's law, and ratifying it would record a stranger's build as ours.
            // `owned_by_hestia` is by declared install path or hestia identifier since the same
            // change -- by a mere mention of "hestia" it had claimed snarc's hook.
            if t.get("owned_by_hestia").and_then(|v| v.as_bool()) != Some(true) {
                continue;
            }
            if let Some(p) = t.get("path").and_then(|v| v.as_str()) {
                out.push((agent.clone(), p.to_string()));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The deployment authority's own record of what it installed, per file, read from
/// `HESTIA_CURRENT_BUILD_FILE` or the server home's `current-build.json`.
///
/// This is the evidence an operator ratifies AGAINST. The ratify handler's own doc says
/// "nothing here can tell a good build from a bad one; the operator must ratify from a
/// state they believe correct" — and this is what makes that belief checkable: whether the
/// installed bytes are exactly what the deploy wrote from a named main commit, or have
/// changed since. It is evidence, not a verdict: nothing is refused on it (web4 LCT spec
/// §1.2 — produce checkable evidence and let the relying party decide).
fn deployed_gate_digests_from(path: &std::path::Path) -> Option<serde_json::Value> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let mut files = serde_json::Map::new();
    let file_rows = v
        .get("members")
        .and_then(|m| m.as_array())
        .into_iter()
        .flatten()
        .filter_map(|m| m.get("files").and_then(|f| f.as_array()))
        .flatten()
        .chain(v.get("shared_engine").and_then(|f| f.as_array()).into_iter().flatten());
    for f in file_rows {
        if let (Some(p), Some(h)) = (
            f.get("path").and_then(|x| x.as_str()),
            f.get("sha256").and_then(|x| x.as_str()),
        ) {
            files.insert(p.to_string(), serde_json::Value::String(h.to_string()));
        }
    }
    Some(serde_json::json!({
        "build_id": v.get("build_id"),
        "head_sha": v.get("head_sha"),
        "installed_at_iso": v.get("installed_at_iso"),
        "files": files,
    }))
}

fn deployed_gate_digests(home: &std::path::Path) -> Option<serde_json::Value> {
    let path = super::dashboard::deployment_authority_path(home);
    if super::dashboard::deployment_authority_file_error(&path).is_some() {
        return None;
    }
    deployed_gate_digests_from(&path)
}

/// Ratifying is the approve direction of the most consequential decision on a box — it
/// defines what a correct gate is — so it carries a stated why, like every other
/// permitting act here (`operator_gate_escalation`, `scope_decide`). Same bounds.
fn ratify_reason(body: &serde_json::Value) -> Result<String, String> {
    let r = body.get("reason").and_then(|v| v.as_str()).unwrap_or("").trim();
    if r.is_empty() {
        return Err("reason is required to ratify: it records why these bytes are the ones \
                    you trust, and the chain entry is what makes that judgement reviewable"
            .into());
    }
    if r.len() > 512 || r.chars().any(char::is_control) {
        return Err("reason must be at most 512 bytes with no control characters".into());
    }
    Ok(r.to_string())
}

/// The ratification is bound to the bytes the operator SAW. `expected` is the
/// `evidence.current` map from `GET /api/gates/verify` — `{path: sha256 | null}` — and the
/// daemon recomputes the same map under its lock. Any difference (a path added or gone, a
/// digest changed, an unreadable gate) refuses the ratify before the vault is touched.
///
/// GPT review of #1132: the app compared a fingerprint on a second GET and then POSTed only
/// a `reason`, and the handler hashed whatever was current. A direct API caller skipped the
/// stale-read check entirely, and even the app raced between its GET and its POST — so the
/// "last edit wins" baseline could bless bytes nobody looked at. Required, not optional: an
/// unbound ratify is exactly that act.
fn ratify_binding(
    expected: Option<&serde_json::Value>,
    current: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), serde_json::Value> {
    let Some(expected) = expected.and_then(|v| v.as_object()) else {
        return Err(serde_json::json!({
            "error": "expected is required: send the evidence.current map from                       GET /api/gates/verify — the bytes you reviewed — so the ratification                       cannot bless bytes that changed after you looked",
        }));
    };
    let mut differs = Vec::new();
    for (path, now) in current {
        match expected.get(path) {
            Some(saw) if saw == now => {}
            Some(saw) => differs.push(serde_json::json!({"path": path, "saw": saw, "now": now})),
            None => differs.push(serde_json::json!({"path": path, "saw": "absent", "now": now})),
        }
    }
    for (path, saw) in expected {
        if !current.contains_key(path) {
            differs.push(serde_json::json!({"path": path, "saw": saw, "now": "absent"}));
        }
    }
    if differs.is_empty() {
        Ok(())
    } else {
        Err(serde_json::json!({
            "error": "refusing to ratify: the installed gates are not the bytes you reviewed. \
                      Nothing was ratified — re-read /api/gates/verify and review again.",
            "differs": differs,
        }))
    }
}

/// Install `next` and record it, or leave the vault exactly as it was.
///
/// Until 2026-09-27 the handler wrote the vault and then called
/// `let _ = s.append_chain(..)` — the record's result discarded. A failed append left a
/// new trust baseline in force with no record of who set it or why, while the handler's
/// own RWOA block claimed `A: pass`. The sibling `operator_gate_escalation` already undoes
/// its decision when the append fails; this is that order, for ratification. `record` is
/// a parameter so the failure arm is testable without breaking a real chain store.
fn apply_ratification(
    s: &mut crate::server::state::ServerState,
    previous: crate::vault::gate_integrity::GateExpectations,
    next: crate::vault::gate_integrity::GateExpectations,
    record: impl FnOnce(&crate::server::state::ServerState) -> anyhow::Result<()>,
) -> Result<(), String> {
    s.vault
        .set_gate_expectations(next)
        .map_err(|e| format!("could not store the ratification: {e}"))?;
    if let Err(e) = record(s) {
        return match s.vault.set_gate_expectations(previous) {
            Ok(()) => Err(format!(
                "ratification was not recorded ({e}); the previous expectations are restored"
            )),
            Err(re) => Err(format!(
                "ratification was not recorded ({e}) AND could not be undone ({re}): the \
                 stored expectations are unwitnessed — re-ratify"
            )),
        };
    }
    Ok(())
}

/// Where one gate's CURRENT bytes stand against what the deployment authority recorded
/// installing: `match` | `differs` | `not-deployed` (the deploy record names no such file) |
/// `no-deploy-record` (the authority file is absent or unreadable) | `unreadable` (the
/// daemon could not hash the gate). Evidence per gate, so an operator ratifies ONE gate
/// knowing whether it is the bytes a deploy wrote -- dp, 2026-09-28: "currently gate ratify
/// button ratifies all - including mismatched and non-deployed".
fn gate_deployment_status(
    path: &str,
    current: Option<&serde_json::Value>,
    deployed: Option<&serde_json::Value>,
) -> &'static str {
    let Some(deployed) = deployed else { return "no-deploy-record" };
    let now = match current.and_then(|v| v.as_str()) {
        Some(h) => h,
        None => return "unreadable",
    };
    match deployed.get("files").and_then(|f| f.get(path)).and_then(|v| v.as_str()) {
        None => "not-deployed",
        Some(h) if h == now => "match",
        Some(_) => "differs",
    }
}

/// `{path: sha256 | null}` for the given paths, hashed by the daemon itself.
fn hash_gate_paths<'a>(paths: impl Iterator<Item = &'a String>) -> serde_json::Map<String, serde_json::Value> {
    paths
        .map(|p| {
            let h = crate::vault::gate_integrity::hash_file(std::path::Path::new(p))
                .map(serde_json::Value::String)
                .unwrap_or(serde_json::Value::Null);
            (p.clone(), h)
        })
        .collect()
}

/// The optional `paths` of a per-gate request: None = the whole discovered set (bulk).
fn requested_gate_paths(body: &serde_json::Value) -> Result<Option<Vec<String>>, String> {
    match body.get("paths") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Array(a)) => {
            let mut out = Vec::new();
            for v in a {
                match v.as_str() {
                    Some(s) if !s.is_empty() => {
                        if !out.iter().any(|x: &String| x == s) {
                            out.push(s.to_string());
                        }
                    }
                    _ => return Err("paths must be a list of gate paths (strings)".into()),
                }
            }
            if out.is_empty() {
                return Err("paths is empty: name the gates to act on, or omit it".into());
            }
            Ok(Some(out))
        }
        Some(_) => Err("paths must be a list of gate paths".into()),
    }
}

/// What a ratification will do, decided WITHOUT touching the vault or the chain. Pure, so
/// every refusal below is testable without a live inventory.
struct RatifyPlan {
    next: crate::vault::gate_integrity::GateExpectations,
    entry: serde_json::Value,
    response: serde_json::Value,
    /// path -> the digest being recorded, re-checked against the file right before the write.
    recorded: Vec<(String, String)>,
}

/// Two modes (dp, 2026-09-28):
///
/// * PER GATE (`paths`): ratify exactly the named discovered gates and MERGE them into the
///   existing expectations -- every other gate's ratification is untouched. A gate whose bytes
///   differ from the deploy record, or that no deploy installed, MAY be ratified: that is the
///   operator's explicit judgement about one named gate, and its deployment status is carried
///   on the chain entry per path so the judgement is reviewable.
/// * BULK (no `paths`): allowed only when EVERY discovered gate's current bytes are what the
///   deploy recorded. Otherwise it is refused (409) and the non-matching gates are named: a
///   one-click ratify must never bless a mismatch nobody looked at individually. Bulk still
///   REPLACES the whole expectation set (last edit wins, 2026-09-25), naming what it replaced.
///
/// Both keep the reason and the bytes-you-saw binding (#1132); `expected` binds exactly the
/// gates being ratified.
fn plan_ratification(
    body: &serde_json::Value,
    reason: &str,
    discovered: &[(String, String)],
    current: &serde_json::Map<String, serde_json::Value>,
    deployed: Option<&serde_json::Value>,
    previous: &crate::vault::gate_integrity::GateExpectations,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<RatifyPlan, (StatusCode, serde_json::Value)> {
    use crate::vault::gate_integrity::GateExpectation;
    let bad = |s: StatusCode, e: String| Err((s, serde_json::json!({ "error": e })));
    if discovered.is_empty() {
        return bad(StatusCode::BAD_REQUEST, "refusing to ratify: no gate-role hooks discovered. \
            Ratifying an empty set would record 'this machine's gates are correct' on the basis \
            of having found none.".into());
    }
    let requested = match requested_gate_paths(body) {
        Ok(r) => r,
        Err(e) => return bad(StatusCode::BAD_REQUEST, e),
    };
    let selected: Vec<(String, String)> = match &requested {
        None => discovered.to_vec(),
        Some(paths) => {
            let unknown: Vec<&String> =
                paths.iter().filter(|p| !discovered.iter().any(|(_, d)| d == *p)).collect();
            if !unknown.is_empty() {
                return Err((StatusCode::BAD_REQUEST, serde_json::json!({
                    "error": "refusing to ratify: not a discovered gate. Only a gate this machine \
                              actually wires can be ratified; a stale expectation is removed with \
                              POST /api/gates/forget.",
                    "unknown": unknown,
                })));
            }
            discovered.iter().filter(|(_, d)| paths.contains(d)).cloned().collect()
        }
    };
    let mode = if requested.is_some() { "per-gate" } else { "bulk" };

    // Bind to the bytes seen -- for exactly the gates being ratified.
    let sel_current: serde_json::Map<String, serde_json::Value> = selected
        .iter()
        .map(|(_, p)| (p.clone(), current.get(p).cloned().unwrap_or(serde_json::Value::Null)))
        .collect();
    let expected = match (&requested, body.get("expected")) {
        (Some(_), Some(serde_json::Value::Object(m))) => Some(serde_json::Value::Object(
            m.iter().filter(|(k, _)| sel_current.contains_key(*k)).map(|(k, v)| (k.clone(), v.clone())).collect(),
        )),
        (_, e) => e.cloned(),
    };
    if let Err(refusal) = ratify_binding(expected.as_ref(), &sel_current) {
        return Err((StatusCode::CONFLICT, refusal));
    }

    let mut rows = Vec::new();
    let mut not_matching = Vec::new();
    for (plugin_id, path) in &selected {
        let status = gate_deployment_status(path, sel_current.get(path), deployed);
        if status == "unreadable" {
            return bad(StatusCode::BAD_REQUEST, format!("refusing to ratify: {path} unreadable. \
                Ratifying a gate you could not read would launder the tampering this is meant to catch."));
        }
        if status != "match" {
            not_matching.push(serde_json::json!({"path": path, "plugin_id": plugin_id, "deployment": status}));
        }
        rows.push((plugin_id.clone(), path.clone(), status));
    }
    if mode == "bulk" && !not_matching.is_empty() {
        return Err((StatusCode::CONFLICT, serde_json::json!({
            "error": "refusing to ratify all: these gates are not the bytes the deploy installed. \
                      Nothing was ratified. Review them and ratify each one you trust on its own \
                      (send `paths`), so a mismatch is never blessed by a single click.",
            "not_matching": not_matching,
        })));
    }

    let mut next = if mode == "bulk" { Default::default() } else { previous.clone() };
    let mut recorded_rows = Vec::new();
    let mut recorded = Vec::new();
    let mut replaced = serde_json::Map::new();
    for (plugin_id, path, status) in rows {
        let sha = sel_current.get(&path).and_then(|v| v.as_str()).unwrap_or_default().to_string();
        if mode == "per-gate" {
            if let Some(prev) = previous.get(&path) {
                replaced.insert(path.clone(), serde_json::Value::String(prev.sha256.clone()));
            }
        }
        recorded_rows.push(serde_json::json!({
            "path": path, "plugin_id": plugin_id, "sha256": sha, "deployment": status,
        }));
        recorded.push((path.clone(), sha.clone()));
        next.insert(path, GateExpectation { sha256: sha, plugin_id, ratified_at: now, note: reason.to_string() });
    }
    if mode == "bulk" {
        for (p, e) in previous {
            replaced.insert(p.clone(), serde_json::Value::String(e.sha256.clone()));
        }
    }
    let entry = serde_json::json!({
        "mode": mode,
        "gates": recorded_rows,
        "reason": reason,
        "replaced": replaced,
        // Provenance the operator ratified against, when the authority file was readable.
        "deployment": deployed.map(|d| serde_json::json!({
            "build_id": d.get("build_id"),
            "head_sha": d.get("head_sha"),
        })),
    });
    let response = serde_json::json!({"ok": true, "mode": mode, "ratified": recorded_rows, "replaced": replaced});
    Ok(RatifyPlan { next, entry, response, recorded })
}

/// Removing expectations, per path. Now that ratification merges, an expectation for a gate
/// this machine no longer wires (snarc's `pre-tool-use.js`, ratified while the inventory
/// still misread it as hestia's gate) would otherwise live forever.
///
/// A DISCOVERED gate cannot be forgotten: forgetting a live gate turns MODIFIED (the loud
/// verdict, a rewritten gate) into UNRATIFIED (merely unexamined) -- a way to quiet a tamper
/// finding without re-examining anything. A live gate is re-ratified per gate instead.
/// Why this expectation may NOT be forgotten, or None. `declaring` = installed members that
/// declare a gate, retired ones already removed.
fn forget_blocked_reason(
    path: &str,
    plugin_id: Option<&str>,
    discovered: &[(String, String)],
    declaring: &[String],
) -> Option<String> {
    if discovered.iter().any(|(_, d)| d == path) {
        return Some("this gate is still wired here: forgetting it would turn a MODIFIED finding \
                     into a merely unratified one. Re-ratify it per gate instead.".into());
    }
    match plugin_id {
        Some(m) if declaring.iter().any(|d| d == m) => Some(format!(
            "{m} still declares a gate; a ratified gate that is no longer registered is a bypass \
             or a miswire, not a stale row -- restore the registration, or retire the member first"
        )),
        _ => None,
    }
}

/// A retired member is genuinely gone: its stale expectation may be forgotten.
fn not_retired(ids: Vec<String>, retired: &crate::server::retirement::RetirementStore) -> Vec<String> {
    ids.into_iter().filter(|m| !retired.is_retired(m)).collect()
}

fn plan_forget(
    body: &serde_json::Value,
    reason: &str,
    discovered: &[(String, String)],
    declaring: &[String],
    previous: &crate::vault::gate_integrity::GateExpectations,
) -> Result<(crate::vault::gate_integrity::GateExpectations, serde_json::Value), (StatusCode, serde_json::Value)> {
    let paths = match requested_gate_paths(body) {
        Ok(Some(p)) => p,
        Ok(None) => {
            return Err((StatusCode::BAD_REQUEST, serde_json::json!({
                "error": "paths is required: forget names each expectation it removes; there is no forget-all",
            })))
        }
        Err(e) => return Err((StatusCode::BAD_REQUEST, serde_json::json!({ "error": e }))),
    };
    let not_held: Vec<&String> = paths.iter().filter(|p| !previous.contains_key(*p)).collect();
    if !not_held.is_empty() {
        return Err((StatusCode::BAD_REQUEST, serde_json::json!({
            "error": "refusing to forget: no ratified expectation at these paths",
            "unknown": not_held,
        })));
    }
    let live: Vec<&String> = paths.iter().filter(|p| discovered.iter().any(|(_, d)| d == *p)).collect();
    // #1156: a de-registered gate (bypass: registration re-pointed, ratified file untouched)
    // reads exactly like a stale row. The member still declaring a gate is what tells them apart.
    let unregistered: Vec<serde_json::Value> = paths
        .iter()
        .filter(|p| !live.contains(p))
        .filter_map(|p| {
            let m = previous.get(p).map(|e| e.plugin_id.as_str());
            forget_blocked_reason(p, m, discovered, declaring)
                .map(|why| serde_json::json!({"path": p, "plugin_id": m, "why": why}))
        })
        .collect();
    if !unregistered.is_empty() {
        return Err((StatusCode::CONFLICT, serde_json::json!({
            "error": "refusing to forget: this member still declares a gate; a ratified gate that is \
                      no longer registered is a bypass or a miswire, not a stale row -- restore the \
                      registration, or retire the member first",
            "not_registered": unregistered,
        })));
    }
    if !live.is_empty() {
        return Err((StatusCode::CONFLICT, serde_json::json!({
            "error": "refusing to forget a gate this machine still wires: that would turn a \
                      MODIFIED finding into a merely unratified one. Re-ratify it per gate instead.",
            "live": live,
        })));
    }
    let mut next = previous.clone();
    let mut forgotten = Vec::new();
    for p in &paths {
        if let Some(e) = next.remove(p) {
            forgotten.push(serde_json::json!({
                "path": p, "plugin_id": e.plugin_id, "sha256": e.sha256,
                "ratified_at": e.ratified_at, "note": e.note,
            }));
        }
    }
    Ok((next, serde_json::json!({"forgotten": forgotten, "reason": reason})))
}

/// Each verdict row, plus what a per-gate UI needs beside it: whether the inventory still
/// discovers the gate (`discovered: false` = a stale expectation, offered for forget) and the
/// gate's deployment status. And whether a bulk ratify would be accepted, and why not.
fn annotate_gate_verdicts(
    verdicts: &[crate::vault::gate_integrity::GateVerdict],
    discovered: &[(String, String)],
    declaring: &[String],
    current: &serde_json::Map<String, serde_json::Value>,
    deployed: Option<&serde_json::Value>,
) -> (Vec<serde_json::Value>, serde_json::Value) {
    let mut rows = Vec::new();
    for v in verdicts {
        let mut row = serde_json::to_value(v).unwrap_or(serde_json::Value::Null);
        let path = row.get("path").and_then(|p| p.as_str()).unwrap_or_default().to_string();
        let is_discovered = discovered.iter().any(|(_, d)| d == &path);
        let now = current.get(&path).cloned().or_else(|| {
            crate::vault::gate_integrity::hash_file(std::path::Path::new(&path))
                .ok()
                .map(serde_json::Value::String)
        });
        if let Some(obj) = row.as_object_mut() {
            obj.insert("discovered".into(), serde_json::Value::Bool(is_discovered));
            // The daemon's judgement, rendered by the UIs as-is (#1156). Only a ratified
            // expectation can be forgotten at all.
            let plugin_id = obj.get("plugin_id").and_then(|v| v.as_str()).map(str::to_string)
                .or_else(|| discovered.iter().find(|(_, d)| d == &path).map(|(id, _)| id.clone()));
            if let Some(id) = plugin_id.as_ref() {
                obj.insert("plugin_id".into(), serde_json::Value::String(id.clone()));
            }
            let held = obj.get("status").and_then(|v| v.as_str()) != Some("unratified");
            let blocked = if held {
                forget_blocked_reason(&path, plugin_id.as_deref(), discovered, declaring)
            } else {
                Some("nothing is ratified at this path".into())
            };
            let not_registered = held && !is_discovered && blocked.is_some();
            obj.insert("forgettable".into(), serde_json::Value::Bool(blocked.is_none()));
            obj.insert("forget_blocked_reason".into(),
                blocked.map(serde_json::Value::String).unwrap_or(serde_json::Value::Null));
            obj.insert("not_registered".into(), serde_json::Value::Bool(not_registered));
            obj.insert("deployment".into(),
                serde_json::Value::String(gate_deployment_status(&path, now.as_ref(), deployed).into()));
        }
        rows.push(row);
    }
    let blocked: Vec<serde_json::Value> = discovered
        .iter()
        .filter_map(|(plugin_id, p)| {
            let st = gate_deployment_status(p, current.get(p), deployed);
            (st != "match").then(|| serde_json::json!({"path": p, "plugin_id": plugin_id, "deployment": st}))
        })
        .collect();
    let bulk = serde_json::json!({
        "allowed": blocked.is_empty() && !discovered.is_empty(),
        "blocked_by": blocked,
        "note": "Ratify-all is accepted only when every discovered gate is the bytes the deploy \
                 installed; otherwise ratify each gate on its own (`paths`).",
    });
    (rows, bulk)
}

/// `GET /api/gates/verify` — hash every known gate and compare to the vault's ratified
/// expectation. The DAEMON hashes the file; it never asks a gate about itself.
async fn gates_verify(State(state): State<SharedState>) -> impl IntoResponse {
    // Clone the immutable home briefly, then discover before the evidence lock (#1183).
    let home = state.lock().await.home.clone();
    let inventory = gate_inventory_off_lock(&home).await;
    // The hashes below are still taken under the evidence lock.
    let s = state.lock().await;
    let exp = s.vault.gate_expectations();
    // An unmeasurable denominator is UNKNOWN, never VERIFIED.
    let (discovered, declaring) = match inventory {
        Ok((d, decl)) => (d, not_retired(decl, &s.retired_members)),
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(serde_json::json!({
                    "status": "UNKNOWN",
                    "reason": format!("gate set could not be established: {reason}"),
                    "note": "Coverage is derived from the inventory's discovered hook \
                             targets. Without it this check cannot tell 'no gates' from \
                             'could not look', so it reports neither.",
                })),
            );
        }
    };
    if discovered.is_empty() {
        return (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "UNKNOWN",
                "reason": "no gate-role hooks discovered on this machine — that is either a \
                           genuinely ungoverned host or a discovery failure, and this check \
                           cannot tell them apart. VERIFIED over an empty set would assert \
                           the safer of the two without evidence.",
                "discovered": 0,
            })),
        );
    }
    let wired: Vec<String> = discovered.iter().map(|(_, f)| f.clone()).collect();
    // The daemon hashes every discovered gate itself — an unratified gate included, which
    // `verify` does not hash — so an operator can see which bytes a ratify would bless.
    let current_digests = hash_gate_paths(wired.iter());
    let deployed = deployed_gate_digests(&s.home);
    let verdicts = crate::vault::gate_integrity::verify(&exp, &wired);
    let findings = verdicts.iter().filter(|v| v.is_finding()).count();
    let (rows, bulk) = annotate_gate_verdicts(&verdicts, &discovered, &declaring, &current_digests, deployed.as_ref());
    (
        StatusCode::OK,
        Json(serde_json::json!({
            // MODIFIED outranks everything: a rewritten gate is the live attack, where an
            // unratified one is merely unexamined.
            "status": if verdicts.iter().any(|v| matches!(v, crate::vault::gate_integrity::GateVerdict::Modified{..})) {
                "MODIFIED"
            } else if findings > 0 { "FINDINGS" } else { "VERIFIED" },
            "findings": findings,
            // The denominator, stated. A reader can now tell how many gates this verdict
            // covers, which is the fact the previous version silently omitted.
            "discovered": discovered.len(),
            "coverage_source": "agent-inventory hook_targets plus current-build shared_engine",
            // What an operator needs to ratify responsibly, stated beside the verdicts:
            // the bytes installed NOW, per discovered gate, and what the deployment
            // authority recorded installing. Evidence only; nothing is refused on it.
            "evidence": {
                "current": current_digests,
                "deployed": deployed,
            },
            // Per row: the verdict, `discovered` (false = a stale expectation, forgettable)
            // and `deployment` (match | differs | not-deployed | no-deploy-record | unreadable).
            "gates": rows,
            "bulk_ratify": bulk,
            "note": "Tamper-EVIDENT, not tamper-proof. The agent can rewrite its gate; it \
                     cannot rewrite this expectation, which lives in the operator-gated vault. \
                     See hestia#49 for what would make a rewritten gate's verdicts stop counting.",
        })),
    )
}

/// `POST /api/gates/ratify` — record the CURRENT bytes of named gates (per gate), or of every
/// discovered gate when all of them match the deploy record (bulk). See `plan_ratification`.
///
/// surface: gates_ratify   act: define what a correct gate is
/// S: high/reversible [construct: per-gate merges, bulk replaces; the chain keeps the prior
///    ratification and names what was replaced]
/// R: pass [construct: behind `operator_gate` with the rest of /api/*]
/// W: pass [construct: operator_gate proves an Ed25519 challenge-signed session]
/// O: pass [construct: hashes computed before the vault write; bulk refused unless every gate
///    matches the deploy record]
/// A: pass [construct: append_chain("gate_ratified") carries every path, digest and its
///    deployment status]
/// V: present [construct: refuses when a gate is unreadable — ratifying what you could
///    not read would launder exactly the tampering this exists to catch]
/// verdict: PASS
///
/// The dangerous direction is ratifying an ALREADY-tampered gate, which would bless the
/// attack. The deploy record is the evidence that makes that judgement checkable per gate;
/// the chain entry is what makes it reviewable afterwards.
async fn gates_ratify(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    // Refused before the lock and before any hashing: an unexplained ratification never
    // starts.
    let reason = match ratify_reason(&body) {
        Ok(r) => r,
        Err(e) => {
            return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e })))
                .into_response()
        }
    };
    // Ratify from the DISCOVERED set, for the same reason verify checks it: a hardcoded list
    // would bless whichever gates it happened to name and leave the rest unmentioned.
    // Clone the immutable home briefly, then discover before the evidence lock (#1183). What gets
    // recorded is still hashed under that lock and re-hashed just before the vault write, so a
    // gate that changes in between is refused.
    let home = state.lock().await.home.clone();
    let discovered = discovered_gate_paths_off_lock(&home).await;
    let mut s = state.lock().await;
    let discovered = match discovered {
        Ok(d) => d,
        Err(reason) => {
            return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
                "error": format!("refusing to ratify: gate set could not be established ({reason})"),
            }))).into_response();
        }
    };
    // The same `{path: sha256|null}` map verify shows as evidence.current, recomputed here,
    // under the lock, from the bytes this handler is about to record.
    let current = hash_gate_paths(discovered.iter().map(|(_, p)| p));
    let deployed = deployed_gate_digests(&s.home);
    let previous = s.vault.gate_expectations();
    let plan = match plan_ratification(&body, &reason, &discovered, &current, deployed.as_ref(),
                                       &previous, chrono::Utc::now()) {
        Ok(p) => p,
        Err((code, refusal)) => return (code, Json(refusal)).into_response(),
    };
    // Changed between the binding check and now: refuse rather than record other bytes.
    for (path, sha) in &plan.recorded {
        match crate::vault::gate_integrity::hash_file(std::path::Path::new(path)) {
            Ok(h) if &h == sha => {}
            _ => {
                return (StatusCode::CONFLICT, Json(serde_json::json!({
                    "error": format!("refusing to ratify: {path} changed while ratifying. \
                                      Nothing was ratified — re-read and review again."),
                }))).into_response();
            }
        }
    }
    let entry = plan.entry;
    if let Err(e) = apply_ratification(&mut s, previous, plan.next, |st| {
        st.append_chain("gate_ratified", entry).map(|_| ())
    }) {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e })))
            .into_response();
    }
    (StatusCode::OK, Json(plan.response)).into_response()
}

/// `POST /api/gates/forget {paths, reason}` — remove named expectations for gates this machine
/// no longer wires. Operator-gated with the rest of /api/*; recorded as
/// `gate_expectation_forgotten`, undone if the record cannot be written. See `plan_forget`.
async fn gates_forget(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let reason = match ratify_reason(&body) {
        Ok(r) => r,
        Err(e) => {
            return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
                "error": e.replace("to ratify", "to forget"),
            }))).into_response()
        }
    };
    let home = state.lock().await.home.clone();
    let inventory = gate_inventory_off_lock(&home).await; // before the evidence lock (#1183)
    let mut s = state.lock().await;
    let (discovered, declaring) = match inventory {
        Ok((d, decl)) => (d, not_retired(decl, &s.retired_members)),
        Err(reason) => {
            // Without the discovered set this cannot tell a stale expectation from a live gate.
            return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
                "error": format!("refusing to forget: gate set could not be established ({reason})"),
            }))).into_response();
        }
    };
    let previous = s.vault.gate_expectations();
    let (next, entry) = match plan_forget(&body, &reason, &discovered, &declaring, &previous) {
        Ok(p) => p,
        Err((code, refusal)) => return (code, Json(refusal)).into_response(),
    };
    let response = serde_json::json!({"ok": true, "forgotten": entry["forgotten"].clone()});
    if let Err(e) = apply_ratification(&mut s, previous, next, |st| {
        st.append_chain("gate_expectation_forgotten", entry).map(|_| ())
    }) {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": e.replace("ratification", "forget"),
        }))).into_response();
    }
    (StatusCode::OK, Json(response)).into_response()
}

// --- Chain endpoints ---

#[derive(serde::Deserialize, Default)]
struct ChainQuery {
    limit: Option<u64>,
    event_type: Option<String>,
    tool: Option<String>,
    /// Calendar window: hour | day | week | all. When set, entries are
    /// selected by calendar time (capped) BEFORE the event/tool filters run —
    /// a count-first window makes filtered views shrink as other signers
    /// churn (the filtered-window illusion).
    range: Option<String>,
    /// Exclusive chain cursor returned by the previous page.
    before_position: Option<u64>,
}

async fn chain_query(
    State(state): State<SharedState>,
    Query(q): Query<ChainQuery>,
) -> impl IntoResponse {
    let chain = {
        let s = state.lock().await;
        std::sync::Arc::clone(&s.chain_store)
    };
    let now = chrono::Utc::now();
    let (cutoff, default_cap) = match q.range.as_deref() {
        Some("hour") => (Some(now - chrono::Duration::hours(1)), crate::storage::chain::ROUTINE_CHAIN_PAGE),
        Some("day") => (Some(now - chrono::Duration::days(1)), crate::storage::chain::ROUTINE_CHAIN_PAGE),
        Some("week") => (Some(now - chrono::Duration::weeks(1)), crate::storage::chain::ROUTINE_CHAIN_PAGE),
        Some("all") => (None, crate::storage::chain::ROUTINE_CHAIN_PAGE),
        _ => (None, 50), // legacy: no range → old count-window behavior
    };
    let limit = q.limit.unwrap_or(default_cap).min(crate::storage::chain::ROUTINE_CHAIN_MAX);
    let cutoff_str = cutoff.map(|c: chrono::DateTime<chrono::Utc>| c.to_rfc3339());
    // A FAILED read must not render as an EMPTY chain. This is the third site of the defect fixed
    // in the dashboard snapshot on 2026-08-01 (stats) and 2026-08-02 (#190, the recent feed): a
    // `.unwrap_or_default()` turned a read error into a green, empty, entirely plausible display.
    // dp read that as "chain display still blank for all agents all timelines" — the display was
    // not blank, it was LYING, and a 119MB witness.db is what made the failure ordinary. Fixing
    // one call site and not the class is why it came back; this is the call site the history view
    // actually uses.
    // PROJECT AND FILTER INSIDE THE SCAN. Two wins over the old read-then-filter:
    // no `Vec<ChainEntry>` of parsed documents is ever built, and a row the caller
    // filters out costs nothing at all — previously every row was parsed in full and
    // then discarded by the `event_type` / `tool` predicates below.
    //
    // The event-type filter is applied by the SCAN where it can be, so it becomes an
    // indexed SQL predicate rather than a post-hoc `!=`. The tool filter stays here
    // because it is a substring match on a projected field, which SQL cannot do for us
    // without reaching into the JSON.
    let type_filter: Option<Vec<&str>> = q.event_type.as_deref().map(|t| vec![t]);
    let (entries, before_position, read_error) = match chain.scan_recent_page(
        cutoff_str.as_deref(), type_filter.as_deref(), q.before_position, limit, |r| {
            let e = super::dashboard::flatten_row(r);
            if let Some(ref tf) = q.tool {
                match e.tool_name {
                    Some(ref tn) if tn.contains(tf.as_str()) => {}
                    // A row with no tool_name cannot match a tool filter. Dropping it
                    // here is the same verdict the old post-filter reached.
                    _ => return None,
                }
            }
            Some(e)
        },
    ) {
        Ok(p) => (p.rows, p.before_position, None),
        Err(e) => {
            tracing::error!("chain query read failed: {e}");
            (Vec::new(), None, Some(e.to_string()))
        }
    };
    Json(serde_json::json!({
        "entries": entries, "before_position": before_position, "read_error": read_error
    }))
}

/// `GET /api/governance/ledger?status=&range=&limit=` — the operator's ledger of ADMIN acts.
///
/// dp, 2026-08-05: *"i need a separate witness chain of admin actions from which i can
/// select/review/approve/deny, sortable by all/open/approved/denied ... currently i do not see any
/// escalations for me to approve/deny, nor can i see any history."*
///
/// The pending panels answered only "what is waiting". Everything decided, and everything nobody
/// ruled on before its window closed, was invisible — not missing from the chain, just never
/// projected by any reader. This is that reader. See `governance_ledger` for why it is a
/// projection over the one chain rather than a second store.
///
/// Behind `operator_gate` like every other consequential surface: this is the whole governance
/// history of the society, including who ruled on what and why.
async fn governance_ledger(
    State(state): State<SharedState>,
    Query(q): Query<LedgerQuery>,
) -> impl IntoResponse {
    use crate::server::governance_ledger as gl;

    // THE STATE LOCK IS TAKEN ONLY TO CLONE THE CHAIN HANDLE, AND RELEASED BEFORE THE READ.
    //
    // This handler used to hold `state.lock()` across the SQL read, the projection and the
    // paging — 8–15s against the live chain — so the dashboard's own ledger poll starved every
    // other caller of the daemon. Measured 2026-08-16: with this panel open `hestia_connect`
    // took 3.3–7.0s; with it closed, 0.001s.
    //
    // That is a governance failure, not a performance one. The plugin gate's witness budget is
    // 1.5s and its escalation round trip is barely more, so an operator READING the governance
    // screen prevented every member's gate from witnessing a refusal or opening an escalation
    // — and a hook killed at the harness's 5s clamp FAILS OPEN. The surface built to make
    // governance visible was, while visible, switching governance off.
    //
    // The store locks internally and is Send + Sync, so nothing about correctness required the
    // outer lock. `Arc::clone` here, `drop(s)` immediately, and the expensive work runs with
    // the daemon free.
    let chain = {
        let s = state.lock().await;
        std::sync::Arc::clone(&s.chain_store)
    };
    let now_dt = chrono::Utc::now();
    // Admin acts are rare compared with member traffic, so the default window reaches back FAR.
    // A day-shaped default would reproduce the original complaint for anything ruled last week.
    let cutoff = match q.range.as_deref() {
        Some("day") => Some(now_dt - chrono::Duration::days(1)),
        Some("week") => Some(now_dt - chrono::Duration::weeks(1)),
        Some("all") => None,
        // Default: a month. Long enough that an operator returning after a break sees the period
        // they were away for, which is exactly when this view matters most.
        _ => Some(now_dt - chrono::Duration::days(30)),
    };
    let cutoff_str = cutoff.map(|c: chrono::DateTime<chrono::Utc>| c.to_rfc3339());
    // A routine page is at most 500 selected admin acts by default, never more than 1,000.
    // `before_position` makes older history an explicit follow-up rather than a 5,000-row read.
    let chain_limit = q.limit.unwrap_or(crate::storage::chain::ROUTINE_CHAIN_PAGE)
        .min(crate::storage::chain::ROUTINE_CHAIN_MAX);
    let mut projection_error = None;
    let scan = chain.scan_recent_page(
        cutoff_str.as_deref(),
        Some(gl::GOVERNANCE_EVENTS),
        q.before_position,
        chain_limit,
        |row| match row.to_entry() {
            Ok(entry) => Some(entry),
            Err(e) => {
                projection_error = Some(e.to_string());
                None
            }
        },
    );
    let (raw, scanned, before_position, truncated, read_error) = match scan {
        Ok(p) => {
            let truncated = p.before_position.is_some();
            (p.rows, p.scanned, p.before_position, truncated, projection_error)
        }
        Err(e) => {
            tracing::error!("governance ledger chain read failed: {e}");
            (Vec::new(), 0, None, false, Some(e.to_string()))
        }
    };

    let now = crate::server::gate_escalation::now_secs();
    let rows = gl::project(&raw, now);
    let mut page = gl::page(rows, q.status.as_deref().unwrap_or("all"), chain_limit as usize);
    page.truncated = truncated;
    page.scanned = scanned;
    page.before_position = before_position;
    page.read_error = read_error;
    Json(page)
}

#[derive(serde::Deserialize)]
struct LedgerQuery {
    /// all | open | approved | denied | expired | recorded
    status: Option<String>,
    /// day | week | month (default) | all
    range: Option<String>,
    limit: Option<u64>,
    /// Exclusive chain cursor returned by the previous page.
    before_position: Option<u64>,
}

/// `POST /api/operator/gate-escalation` {id, approve, reason?} — the STRONG decision channel for
/// a governance-surface write (stage 2 of dp's 2026-07-29 ruling).
///
/// Behind `operator_gate`, so the caller has proved an operator LCT by challenge/response. That
/// is what makes this channel different from `hestia gate approve` on the CLI, which is
/// authenticated only by filesystem access to HESTIA_HOME — the same access every member on this
/// box already has. Both are recorded; `via` keeps them apart, because a reader must be able to
/// tell a proof from a convenience.
#[derive(serde::Deserialize)]
pub(super) struct GateEscalationDecision {
    pub(super) id: String,
    pub(super) approve: bool,
    #[serde(default)]
    pub(super) reason: Option<String>,
}

async fn operator_gate_escalation(
    State(state): State<SharedState>,
    Json(d): Json<GateEscalationDecision>,
) -> impl IntoResponse {
    use crate::server::gate_escalation::{Channel, now_secs};

    // A DENY needs no justification; an APPROVE of a governance write does. The asymmetry is the
    // point: refusing is the default and costs nothing to explain, while permitting is the act
    // that will need to be read back later.
    if d.approve {
        let r = d.reason.as_deref().unwrap_or("").trim();
        if r.is_empty() || r.len() > 512 || r.chars().any(char::is_control) {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": "approving a governance-surface write requires a single-line \
                              'reason' (<=512 bytes). A deny does not — refusing is the default \
                              and permitting is what a reader will have to weigh later"
                })),
            )
                .into_response();
        }
    }

    let now = now_secs();
    let mut s = state.lock().await;
    // Witness IS finality (revised #480 review, defect 2), same shape as the MCP
    // surface: the store mutation happens first only because the witness payload
    // is built from the post-decision record, and a failed append ROLLS THE
    // DECISION BACK — an applied-but-unwitnessed ruling has no ruling hash, no
    // projector source, and no representable obligation.
    let prior = s.gate_escalations.get(&d.id).cloned();
    match s.gate_escalations.decide(
        &d.id,
        d.approve,
        "operator",
        // The SOVEREIGN role, named as a role. Who or what fills it is contingent; the
        // authority is not. dp, 2026-07-30.
        "role:constellation:sovereign",
        Channel::OperatorSession,
        None,
        d.reason.as_deref(),
        now,
    ) {
        Ok(esc) => {
            let entry = match s.append_chain(
                "gate_escalation_decided",
                serde_json::json!({
                    "escalation_id": esc.id,
                    "plugin_id": esc.plugin_id,
                    // WHOSE petition this ruling is about, as the asker's PROVEN wake key
                    // (`Escalation::host_session_id`, #542). Deliberately NOT spelled
                    // `host_session_id`: on `gate_escalation_claimed` that name means the
                    // CLAIMANT's session, and one name for two subjects is how an
                    // attribution record starts lying.
                    //
                    // Recorded here because this row is the ONLY row the disposition
                    // projector reads (`handler::disposition_obligation`), and what it
                    // derives from it is a RECIPIENT — the asker. With no asker key on the
                    // ruling, that recipient can only be `plugin_id`, so every seat sharing
                    // the name is woken and the one that asked is not distinguishable
                    // (#732, #1060; `docs/PRD_DISPOSITION_DELIVERY.md` R1 "address the
                    // asker" needs this field to be derivable from the chain, which is what
                    // the projector's retry path reads). Null when the asker was unproven.
                    //
                    // Same remedy class as `bar` on `gate_escalation_expired`: the `opened`
                    // row has always carried it, the terminal row did not, and answering
                    // the obvious question meant joining every ruling back to its open.
                    "asker_host_session_id": esc.host_session_id,
                    "subject_instance_lct": s.member_lct(&esc.plugin_id),
                    "tool_name": esc.tool_name,
                    "marker": esc.marker,
                    "status": esc.stored_status(),
                    "decided_by": esc.decided_by,
                    "decided_role": esc.decided_role,
                    "decided_via": esc.decided_via,
                    "reason": esc.reason,
                    // Bar, evidence, sufficiency — recorded together (dp + claude-code,
                    // 2026-07-30): a reader should never have to infer whether the evidence
                    // was enough from the fact that someone said yes.
                    "bar": esc.bar,
                    "factors_present": esc.factors,
                    "bar_met": esc.bar_met(),
                    "secs_into_window": now.saturating_sub(esc.opened_at),
                }),
            ) {
                Ok(e) => e,
                Err(append_err) => {
                    // The ruling is NOT final: restore the exact pre-decision row
                    // (`decide` succeeded, so it existed) and tell the operator.
                    if let Some(p) = prior {
                        s.gate_escalations.undo_decide(p);
                    }
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({
                            "error": format!(
                                "decision NOT applied — its witness append failed \
                                 ({append_err}); the escalation stays pending and the \
                                 write stays refused"
                            ),
                            "escalation_id": d.id,
                        })),
                    )
                        .into_response();
                }
            };
            // #459: the decision's RETURN EDGE, on the channel that decides 207 of
            // 210 rulings. Minted at this layer because `EscalationStore::decide`
            // has no inbox access. Revised #480 contract: the decision entry IS
            // the witness, so the obligation anchors to its hash, and a failed
            // ensure is warned about rather than returned — the decision landed;
            // the cursor projector re-derives the obligation and retries.
            let disposition_notice_id = super::handler::ensure_disposition(
                &s,
                &esc.plugin_id,
                &format!("hestia://escalation/{}#decided", esc.id),
                &entry.hash,
            );
            // The operator just ruled from the dashboard. The asker is a live session that
            // reads no mailbox until it restarts, so put the ruling where it can see it now
            // (PRD_DISPOSITION_DELIVERY R2).
            let _ = super::handler::ensure_disposition_lane(
                &s,
                &esc,
                &format!("hestia://escalation/{}#decided", esc.id),
                &entry.hash,
                now,
            );
            // THE DECIDER SEES THE BAR — on this surface too.
            //
            // This reply used to be `{escalation_id, status, witnessEntryHash}`. #219 measured
            // what that costs: the chain entry directly above records `bar` and `bar_met`, and
            // the operator who just ruled was told neither, so an approval that `is_claimable`
            // would refuse came back looking identical to one that works. The remedy shipped
            // in `tool_gate_arbitrate_escalation` and stopped there — and THAT path has ruled
            // 3 escalations, lifetime, against 207 through this one
            // (private deployment census, 111,620 entries). The fix landed on the
            // surface nobody uses.
            //
            // `decision_reply` is now the single answer both callers read, so the next field
            // added to one cannot silently miss the other.
            let mut body = esc.decision_reply(now);
            if let Some(o) = body.as_object_mut() {
                o.insert(
                    "witnessEntryHash".into(),
                    serde_json::json!(entry.hash),
                );
                o.insert(
                    "disposition_notice_id".into(),
                    serde_json::json!(disposition_notice_id),
                );
            }
            (StatusCode::OK, Json(body)).into_response()
        }
        // Every failure mode here leaves the write refused, which is why none of them is a 500.
        Err(e) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": e.to_string(),
                "effect": "the write stays refused",
            })),
        )
            .into_response(),
    }
}
#[cfg(test)]
mod disposition_tests {
    //! #459: petition surfaces get a return edge. Ruling a scope request or an
    //! escalation used to end at the ruling — the petitioner was never told and
    //! had to poll. These drive the two operator-side decision surfaces and
    //! assert the daemon-only `disposition` notice lands in the petitioner's
    //! inbox, witnessed first, the way `unreachable` is reported at the
    //! retirement site.
    use super::*;
    use crate::vault::Vault;
    use tempfile::TempDir;

    async fn test_state() -> (TempDir, SharedState) {
        let dir = TempDir::new().unwrap();
        let vault = Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        let state = crate::server::build_state(vault, dir.path(), "p").unwrap();
        (dir, state)
    }

    // ---- gate ratification (the app's gate-integrity surface, 2026-09-27) ----

    fn one_expectation(path: &str, sha: &str) -> crate::vault::gate_integrity::GateExpectations {
        let mut m = crate::vault::gate_integrity::GateExpectations::new();
        m.insert(
            path.to_string(),
            crate::vault::gate_integrity::GateExpectation {
                sha256: sha.to_string(),
                plugin_id: "claude-code".into(),
                ratified_at: chrono::Utc::now(),
                note: "test".into(),
            },
        );
        m
    }

    #[test]
    fn a_ratify_bound_to_bytes_that_changed_after_verify_is_refused() {
        use serde_json::json;
        // GPT's regression for #1132: verify showed A=aaa; A's bytes changed to bbb before
        // the POST. The ratify carrying what the operator saw must be refused, naming A.
        let saw = json!({"/g/a.py": "aaa", "/g/b.py": "ccc"});
        let mut now = serde_json::Map::new();
        now.insert("/g/a.py".into(), json!("bbb"));
        now.insert("/g/b.py".into(), json!("ccc"));
        let err = ratify_binding(Some(&saw), &now).unwrap_err();
        assert_eq!(err["differs"][0]["path"], json!("/g/a.py"), "{err}");
        assert_eq!(err["differs"][0]["saw"], json!("aaa"));
        assert_eq!(err["differs"][0]["now"], json!("bbb"));
        assert_eq!(err["differs"].as_array().unwrap().len(), 1);
        // The same bytes bind.
        now.insert("/g/a.py".into(), json!("aaa"));
        assert!(ratify_binding(Some(&saw), &now).is_ok());
    }

    #[test]
    fn a_ratify_whose_gate_set_moved_or_that_names_nothing_is_refused() {
        use serde_json::json;
        let mut now = serde_json::Map::new();
        now.insert("/g/a.py".into(), json!("aaa"));
        // no expected at all: a direct caller cannot skip the binding
        assert!(ratify_binding(None, &now).unwrap_err()["error"].as_str().unwrap().contains("expected is required"));
        assert!(ratify_binding(Some(&json!("aaa")), &now).is_err(), "not a map");
        // a gate discovered after the review
        now.insert("/g/new.py".into(), json!("nnn"));
        let err = ratify_binding(Some(&json!({"/g/a.py": "aaa"})), &now).unwrap_err();
        assert_eq!(err["differs"][0]["path"], json!("/g/new.py"), "{err}");
        // a reviewed gate that is gone now
        now.remove("/g/new.py");
        let err = ratify_binding(Some(&json!({"/g/a.py": "aaa", "/g/gone.py": "ggg"})), &now).unwrap_err();
        assert_eq!(err["differs"][0]["now"], json!("absent"), "{err}");
        // unreadable (null) is only bound to null, never to a digest
        now.insert("/g/a.py".into(), serde_json::Value::Null);
        assert!(ratify_binding(Some(&json!({"/g/a.py": "aaa"})), &now).is_err());
    }

    #[test]
    fn the_gate_set_is_hestias_gates_labelled_by_member_id() {
        use serde_json::json;
        // dp, 2026-09-28: snarc's observe-only PreToolUse hook sat in the Gates pane as a gate
        // owned by "claude". Only a gate-event hook that is hestia's belongs in the set, and it is
        // labelled by member id.
        let inv = json!({"detail": [
            {"agent": "claude", "member": "claude-code", "hook_targets": [
                {"path": "/h/.claude/hooks/hestia/pre_tool_use.py", "is_gate": true, "owned_by_hestia": true},
                {"path": "/w/snarc/dist/hooks/handlers/pre-tool-use.js", "is_gate": true, "owned_by_hestia": false},
                {"path": "/h/.claude/hooks/hestia/witness.py", "is_gate": false, "owned_by_hestia": true}]},
            {"agent": "kimi_code_cli", "member": "kimi-code", "hook_targets": [
                {"path": "/h/.kimi-code/hooks/pre_tool_use.py", "is_gate": true, "owned_by_hestia": true}]},
            {"agent": "codex", "hook_targets": [
                {"path": "/h/.codex/hooks/pre_tool_use.py", "is_gate": true, "owned_by_hestia": true}]}
        ]});
        assert_eq!(gate_paths_from(&inv), vec![
            ("claude-code".to_string(), "/h/.claude/hooks/hestia/pre_tool_use.py".to_string()),
            // no `member` (an older inventory): the atlas id is the fallback
            ("codex".to_string(), "/h/.codex/hooks/pre_tool_use.py".to_string()),
            ("kimi-code".to_string(), "/h/.kimi-code/hooks/pre_tool_use.py".to_string()),
        ]);
    }

    #[test]
    fn ratify_requires_a_bounded_reason() {
        use serde_json::json;
        assert!(ratify_reason(&json!({})).is_err());
        assert!(ratify_reason(&json!({"reason": "   "})).is_err());
        assert!(ratify_reason(&json!({"reason": "x".repeat(513)})).is_err());
        assert!(ratify_reason(&json!({"reason": "bad\u{7}bell"})).is_err());
        assert_eq!(
            ratify_reason(&json!({"reason": "  deploy 4d59496 installed these bytes  "})).unwrap(),
            "deploy 4d59496 installed these bytes"
        );
    }

    /// The defect this replaces: the vault was written and the chain append's result was
    /// discarded, so a failed record left an unwitnessed trust baseline in force.
    #[tokio::test]
    async fn a_ratification_that_cannot_be_recorded_is_undone() {
        let (_dir, state) = test_state().await;
        let mut s = state.lock().await;
        let previous = one_expectation("/h/pre_tool_use.py", "aaaa");
        s.vault.set_gate_expectations(previous.clone()).unwrap();
        let next = one_expectation("/h/pre_tool_use.py", "bbbb");

        let err = apply_ratification(&mut s, previous.clone(), next, |_| {
            Err(anyhow::anyhow!("chain store refused the append"))
        })
        .unwrap_err();
        assert!(err.contains("not recorded") && err.contains("restored"), "{err}");
        assert_eq!(
            s.vault.gate_expectations(),
            previous,
            "an unrecorded ratification stayed in force"
        );
    }

    #[tokio::test]
    async fn a_recorded_ratification_stands() {
        let (_dir, state) = test_state().await;
        let mut s = state.lock().await;
        let previous = one_expectation("/h/pre_tool_use.py", "aaaa");
        s.vault.set_gate_expectations(previous.clone()).unwrap();
        let next = one_expectation("/h/pre_tool_use.py", "bbbb");

        apply_ratification(&mut s, previous, next.clone(), |_| Ok(())).unwrap();
        assert_eq!(s.vault.gate_expectations(), next);
    }

    /// #1131 class A: connect installed first and discarded its record. No intent, no install.
    #[test]
    fn a_connect_that_cannot_record_its_intent_installs_nothing() {
        let installed = std::cell::Cell::new(false);
        let err = connect_ordered(
            "claude-code",
            |_, _| Err("chain store refused the append".into()),
            |_| { installed.set(true); Ok("installed".into()) },
        ).unwrap_err();
        assert_eq!(err.0, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(err.1["error"].as_str().unwrap().contains("Nothing was installed"), "{}", err.1);
        assert!(!installed.get(), "the hooks were written with no record of the attempt");
    }

    #[test]
    fn a_connect_is_witnessed_as_intent_then_record_carrying_the_intent() {
        let mut log: Vec<(String, serde_json::Value)> = Vec::new();
        let v = connect_ordered(
            "codex",
            |t, d| { log.push((t.to_string(), d)); Ok(format!("h{}", log.len())) },
            |_| Ok("wired".into()),
        ).unwrap();
        let types: Vec<&str> = log.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(types, ["orchestrator_connect_intent", "orchestrator_connect"]);
        assert_eq!(log[1].1["intent"], serde_json::json!("h1"));
        assert_eq!((v["recorded"].clone(), v["witnessEntryHash"].clone()),
                   (serde_json::json!(true), serde_json::json!("h2")));
    }

    #[test]
    fn a_failed_install_and_a_failed_record_are_both_said() {
        let mut n = 0;
        let err = connect_ordered("cursor", |_, _| { n += 1; Ok("h1".into()) },
                                  |_| Err(anyhow::anyhow!("sandbox denied ~/.cursor"))).unwrap_err();
        assert_eq!((err.0, err.1["intentEntryHash"].clone()), (StatusCode::BAD_REQUEST, serde_json::json!("h1")));
        assert_eq!(n, 1, "a failed install must not be recorded as a connect");

        let mut calls = 0;
        let v = connect_ordered("codex", |_, _| {
            calls += 1;
            if calls == 1 { Ok("h1".into()) } else { Err("disk full".into()) }
        }, |_| Ok("wired".into())).unwrap();
        assert_eq!(v["recorded"], serde_json::json!(false), "{v}");
        assert_eq!(v["recordError"], serde_json::json!("disk full"));
    }

    /// Last edit wins, bound to what was shown: a grant that names the row it replaces is refused
    /// — with nothing written — when that row is not the one in the store any more.
    #[tokio::test]
    async fn a_grant_bound_to_a_row_that_moved_is_refused_and_writes_nothing() {
        let (_dir, state) = test_state().await;
        register_member(&state, "hub-being").await;
        let first = serde_json::json!({"plugin_id": "hub-being", "path": "/w/home",
                                       "reason": "its home", "recursive": true});
        assert_eq!(grant(&state, first).await.0, StatusCode::OK);
        let shown = standing_grant_binding(&state.lock().await.standing_scope.grants,
                                           "hub-being", "/w/home", 0);
        assert_eq!(shown["reason"], "its home");

        // Another view replaced it after this surface rendered.
        let other = serde_json::json!({"plugin_id": "hub-being", "path": "/w/home",
                                       "reason": "changed on the dashboard", "recursive": false});
        assert_eq!(grant(&state, other).await.0, StatusCode::OK);
        let before = snapshot(&*state.lock().await);

        let (st, body) = grant(&state, serde_json::json!({"plugin_id": "hub-being", "path": "/w/home",
            "reason": "mine", "expected_existing": shown})).await;
        assert_eq!(st, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["current"]["reason"], "changed on the dashboard");
        assert_eq!(snapshot(&*state.lock().await), before, "a refused bound grant wrote something");

        // "I was shown none" is a binding too.
        let (st, _) = grant(&state, serde_json::json!({"plugin_id": "hub-being", "path": "/w/home",
            "reason": "mine", "expected_existing": null})).await;
        assert_eq!(st, StatusCode::CONFLICT);

        // Bound to the row that IS there: it goes through, and says it replaced one.
        let current = body["current"].clone();
        let (st, ok) = grant(&state, serde_json::json!({"plugin_id": "hub-being", "path": "/w/home",
            "reason": "mine", "expected_existing": current})).await;
        assert_eq!((st, ok["replaced_existing"].clone()), (StatusCode::OK, serde_json::json!(true)), "{ok}");
        // And a new path bound to "none" goes through.
        let (st, _) = grant(&state, serde_json::json!({"plugin_id": "hub-being", "path": "/w/new",
            "reason": "fresh", "expected_existing": null})).await;
        assert_eq!(st, StatusCode::OK);
    }

    #[tokio::test]
    async fn grants_report_replacement_and_live_coverage_without_merging() {
        let (_dir, state) = test_state().await;
        register_member(&state, "hub-being").await;
        let (st, root) = grant(&state, serde_json::json!({
            "plugin_id": "hub-being", "path": "/w/root", "recursive": true, "reason": "root"
        })).await;
        assert_eq!(st, StatusCode::OK, "{root}");
        assert!(root["coverage_overlaps"].as_array().unwrap().is_empty(), "{root}");

        let (st, child) = grant(&state, serde_json::json!({
            "plugin_id": "hub-being", "path": "/w/root/child", "reason": "child"
        })).await;
        assert_eq!(st, StatusCode::OK, "{child}");
        assert_eq!(child["coverage_overlaps"].as_array().unwrap().len(), 1, "{child}");
        assert_eq!(child["coverage_overlaps"][0]["relation"], "existing_path_covers_new");
        assert_eq!(child["coverage_overlaps"][0]["path"], "/w/root");
        assert_eq!(child["replaced_existing"], serde_json::json!(false));

        let (st, replaced) = grant(&state, serde_json::json!({
            "plugin_id": "hub-being", "path": "/w/root/child", "reason": "new reason"
        })).await;
        assert_eq!(st, StatusCode::OK, "{replaced}");
        assert_eq!(replaced["replaced_existing"], serde_json::json!(true));
        assert_eq!(replaced["coverage_overlaps"].as_array().unwrap().len(), 1);

        let (st, wider) = grant(&state, serde_json::json!({
            "plugin_id": "hub-being", "path": "/w", "recursive": true, "reason": "wider"
        })).await;
        assert_eq!(st, StatusCode::OK, "{wider}");
        let overlaps = wider["coverage_overlaps"].as_array().unwrap();
        assert_eq!(overlaps.len(), 2, "{wider}");
        assert!(overlaps.iter().all(|row| row["relation"] == "new_path_covers_existing"), "{wider}");
        assert_eq!(state.lock().await.standing_scope.grants.len(), 3,
                   "coverage is reported, never silently merged");
    }

    /// The overlap row is a PATH relation carrying the existing grant's own terms, so the
    /// reader compares modes, reach and expiry instead of inferring redundancy (NOVA, #1638).
    #[tokio::test]
    async fn a_coverage_overlap_carries_the_existing_grants_modes_reach_and_expiry() {
        let (_dir, state) = test_state().await;
        register_member(&state, "hub-being").await;
        let (st, root) = grant(&state, serde_json::json!({
            "plugin_id": "hub-being", "path": "/w/root", "recursive": true, "modes": "r",
            "expires_in_secs": 3600, "reason": "read the tree for an hour"
        })).await;
        assert_eq!(st, StatusCode::OK, "{root}");
        let (st, child) = grant(&state, serde_json::json!({
            "plugin_id": "hub-being", "path": "/w/root/child", "modes": "rw", "reason": "write one"
        })).await;
        assert_eq!(st, StatusCode::OK, "{child}");
        let o = &child["coverage_overlaps"][0];
        assert_eq!(o["relation"], "existing_path_covers_new", "{child}");
        assert_eq!(o["modes"], "r", "the EXISTING grant's modes, not the new one's: {child}");
        assert_eq!(o["recursive"], serde_json::json!(true), "{child}");
        assert_eq!(o["expires_at"], root["expires_at"], "{child}");
    }

    /// An EXPIRED grant reaches nothing, so it overlaps nothing: a lapsed recursive row over
    /// the new path must not be reported as covering it (the `is_live` filter).
    #[tokio::test]
    async fn an_expired_grant_is_not_reported_as_a_coverage_overlap() {
        let (_dir, state) = test_state().await;
        register_member(&state, "hub-being").await;
        let now = crate::server::gate_escalation::now_secs();
        {
            let mut s = state.lock().await;
            s.commit_standing_scope(|st| st.add(crate::server::standing_scope::StandingGrant {
                member: "hub-being".into(), path: "/w/old".into(), granted_at: now - 7200,
                granted_by: "operator".into(), reason: "lapsed".into(), expires_at: Some(now - 1),
                request_id: None, recursive: true,
                modes: crate::server::grant_modes::Modes::ALL,
            })).unwrap();
        }
        let (st, out) = grant(&state, serde_json::json!({
            "plugin_id": "hub-being", "path": "/w/old/child", "reason": "after it lapsed"
        })).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        assert!(out["coverage_overlaps"].as_array().unwrap().is_empty(),
                "an expired row covers nothing: {out}");
    }

    /// The SAME path with different modes and expiry is a replacement, not an overlap: last
    /// edit wins, one row remains, and it holds the new terms -- nothing merged.
    #[tokio::test]
    async fn the_same_path_with_other_modes_and_expiry_replaces_and_is_not_an_overlap() {
        let (_dir, state) = test_state().await;
        register_member(&state, "hub-being").await;
        let (st, first) = grant(&state, serde_json::json!({
            "plugin_id": "hub-being", "path": "/w/same", "modes": "r", "expires_in_secs": 3600,
            "reason": "read for an hour"
        })).await;
        assert_eq!(st, StatusCode::OK, "{first}");
        let (st, second) = grant(&state, serde_json::json!({
            "plugin_id": "hub-being", "path": "/w/same", "modes": "rw", "reason": "read and write"
        })).await;
        assert_eq!(st, StatusCode::OK, "{second}");
        assert_eq!(second["replaced_existing"], serde_json::json!(true), "{second}");
        assert!(second["coverage_overlaps"].as_array().unwrap().is_empty(), "{second}");
        // The OLD row's terms are reported, so the reader sees what changed (r+1h -> rw+none).
        assert_eq!(second["replaced_terms"], serde_json::json!({
            "modes": "r", "recursive": false, "expires_at": first["expires_at"], "live": true,
        }), "{second}");
        assert_eq!(first["replaced_terms"], serde_json::Value::Null, "{first}");
        let s = state.lock().await;
        let rows: Vec<_> = s.standing_scope.grants.iter()
            .filter(|g| g.member == "hub-being" && g.path == "/w/same").collect();
        assert_eq!(rows.len(), 1, "replaced, not merged or duplicated");
        assert_eq!(rows[0].modes.as_letters(), "rw");
        assert_eq!(rows[0].expires_at, None, "the new grant's expiry, not the old one's");
    }

    /// Containment is at the separator at the route too: `/w/a` (recursive) and `/w/ab` share
    /// a string prefix and no path, in either order of granting.
    #[tokio::test]
    async fn a_sibling_prefix_is_not_a_coverage_overlap_in_either_direction() {
        let (_dir, state) = test_state().await;
        register_member(&state, "hub-being").await;
        let (st, ab) = grant(&state, serde_json::json!({
            "plugin_id": "hub-being", "path": "/w/ab", "reason": "sibling"
        })).await;
        assert_eq!(st, StatusCode::OK, "{ab}");
        let (st, a) = grant(&state, serde_json::json!({
            "plugin_id": "hub-being", "path": "/w/a", "recursive": true, "reason": "tree"
        })).await;
        assert_eq!(st, StatusCode::OK, "{a}");
        assert!(a["coverage_overlaps"].as_array().unwrap().is_empty(),
                "new /w/a/** does not cover existing /w/ab: {a}");
        let (st, abc) = grant(&state, serde_json::json!({
            "plugin_id": "hub-being", "path": "/w/abc", "reason": "another sibling"
        })).await;
        assert_eq!(st, StatusCode::OK, "{abc}");
        assert!(abc["coverage_overlaps"].as_array().unwrap().is_empty(),
                "existing /w/a/** does not cover new /w/abc: {abc}");
    }

    /// Replacing a LAPSED row says so: `replaced_existing` stays true (the row is replaced),
    /// and `replaced_terms.live: false` keeps the reader from taking it as a narrowing of
    /// reach that was in force.
    #[tokio::test]
    async fn replacing_a_lapsed_row_reports_its_terms_as_not_live() {
        let (_dir, state) = test_state().await;
        register_member(&state, "hub-being").await;
        let now = crate::server::gate_escalation::now_secs();
        {
            let mut s = state.lock().await;
            s.commit_standing_scope(|st| st.add(crate::server::standing_scope::StandingGrant {
                member: "hub-being".into(), path: "/w/old".into(), granted_at: now - 7200,
                granted_by: "operator".into(), reason: "lapsed".into(), expires_at: Some(now - 1),
                request_id: None, recursive: true,
                modes: crate::server::grant_modes::Modes::ALL,
            })).unwrap();
        }
        let (st, out) = grant(&state, serde_json::json!({
            "plugin_id": "hub-being", "path": "/w/old", "modes": "r", "reason": "again, read only"
        })).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        assert_eq!(out["replaced_existing"], serde_json::json!(true), "{out}");
        assert_eq!(out["replaced_terms"], serde_json::json!({
            "modes": "rwed", "recursive": true, "expires_at": now - 1, "live": false,
        }), "{out}");
    }

    /// Coverage is LEXICAL over normalised paths (NOVA's normalisation ask): every spelling
    /// is normalised before comparing (`normalize_scope_path`), so `/w/root//x/../child/.` is
    /// `/w/root/child` -- covered by `/w/root/**`, and a replacement of an existing
    /// `/w/root/child` rather than a second row or an overlap with itself.
    #[tokio::test]
    async fn coverage_compares_normalised_spellings() {
        let (_dir, state) = test_state().await;
        register_member(&state, "hub-being").await;
        let (st, _) = grant(&state, serde_json::json!({
            "plugin_id": "hub-being", "path": "/w/root/", "recursive": true, "reason": "tree"
        })).await;
        assert_eq!(st, StatusCode::OK);
        let (st, child) = grant(&state, serde_json::json!({
            "plugin_id": "hub-being", "path": "/w/root//x/../child/.", "reason": "child"
        })).await;
        assert_eq!(st, StatusCode::OK, "{child}");
        assert_eq!(child["path"], "/w/root/child", "{child}");
        assert_eq!(child["coverage_overlaps"].as_array().unwrap().len(), 1, "{child}");
        assert_eq!(child["coverage_overlaps"][0]["path"], "/w/root", "{child}");
        let (st, again) = grant(&state, serde_json::json!({
            "plugin_id": "hub-being", "path": "/w//root/child", "reason": "same, respelled"
        })).await;
        assert_eq!(st, StatusCode::OK, "{again}");
        assert_eq!(again["replaced_existing"], serde_json::json!(true), "{again}");
        assert_eq!(again["coverage_overlaps"].as_array().unwrap().len(), 1,
                   "only /w/root; the respelled row is the same row, not an overlap: {again}");
        assert_eq!(state.lock().await.standing_scope.grants.len(), 2);
    }

    /// Symlinks are NOT resolved (`normalize_scope_path` is textual by design, state.rs: the
    /// daemon records and the plugin gate enforces, and the two may not see the same mount).
    /// So a grant under a symlink to a granted tree is reported as NO overlap, even though on
    /// this filesystem it reaches the same file. The report under-claims; it never infers
    /// reach, and the "Path overlap" label says which relation it is.
    #[tokio::test]
    #[cfg(unix)]
    async fn coverage_does_not_resolve_symlinks() {
        let (_dir, state) = test_state().await;
        register_member(&state, "hub-being").await;
        let fs = tempfile::tempdir().unwrap();
        let root = fs.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("child"), b"x").unwrap();
        let link = fs.path().join("link");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        let (st, _) = grant(&state, serde_json::json!({
            "plugin_id": "hub-being", "path": root.to_str().unwrap(), "recursive": true,
            "reason": "tree"
        })).await;
        assert_eq!(st, StatusCode::OK);
        let via_link = link.join("child");
        assert!(via_link.exists(), "the link really reaches the granted tree");
        let (st, out) = grant(&state, serde_json::json!({
            "plugin_id": "hub-being", "path": via_link.to_str().unwrap(), "reason": "via link"
        })).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        assert_eq!(out["path"], via_link.to_str().unwrap(), "recorded as spelled, not resolved");
        assert!(out["coverage_overlaps"].as_array().unwrap().is_empty(),
                "lexical: a symlinked spelling is a different path: {out}");
    }

    #[test]
    fn the_binding_ignores_clock_fields_and_treats_expired_as_none() {
        let row = serde_json::json!({"lifetime": "standing", "plugin_id": "m", "path": "/p",
            "reason": "r", "recursive": false, "granted_by": "operator", "expires_at": null,
            "request_id": null, "secs_remaining": 12, "granted_at": 99});
        let g = crate::server::standing_scope::StandingGrant {
            member: "m".into(), path: "/p".into(), granted_at: 1, granted_by: "operator".into(),
            reason: "r".into(), expires_at: None, request_id: None, recursive: false,
            modes: crate::server::grant_modes::Modes::ALL,
        };
        assert_eq!(grant_binding_of(&row), standing_grant_binding(&[g.clone()], "m", "/p", 10));
        let expired = crate::server::standing_scope::StandingGrant { expires_at: Some(5), ..g };
        assert!(standing_grant_binding(&[expired], "m", "/p", 10).is_null());
    }

    #[test]
    fn deployment_evidence_reads_every_installed_file_and_nothing_else() {
        let dir = TempDir::new().unwrap();
        let p = dir.path().join("current-build.json");
        std::fs::write(
            &p,
            serde_json::json!({
                "build_id": "v0.0.4-898-g4d59496",
                "head_sha": "4d59496fabc",
                "installed_at_iso": "2026-09-27T19:17:39Z",
                "members": [{"member": "claude-code", "files": [
                    {"file": "pre_tool_use.py", "path": "/h/pre_tool_use.py", "sha256": "1111"},
                    {"file": "witness.py", "path": "/h/witness.py", "sha256": "2222"}
                ]}],
                "shared_engine": [{"file": "core.py", "path": "/s/core.py", "sha256": "3333"}]
            })
            .to_string(),
        )
        .unwrap();
        let d = deployed_gate_digests_from(&p).unwrap();
        assert_eq!(d["build_id"], "v0.0.4-898-g4d59496");
        assert_eq!(d["files"]["/h/pre_tool_use.py"], "1111");
        assert_eq!(d["files"]["/h/witness.py"], "2222");
        assert_eq!(d["files"]["/s/core.py"], "3333");
        assert_eq!(d["files"].as_object().unwrap().len(), 3);

        // Absent or unparseable authority is "no evidence", never an invented one.
        assert!(deployed_gate_digests_from(&dir.path().join("absent.json")).is_none());
        std::fs::write(&p, b"not json").unwrap();
        assert!(deployed_gate_digests_from(&p).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_deployment_authority_cannot_back_bulk_ratify() {
        let dir = TempDir::new().unwrap();
        let real_home = dir.path().join("real");
        let linked_home = dir.path().join("linked");
        std::fs::create_dir_all(&real_home).unwrap();
        std::fs::create_dir_all(&linked_home).unwrap();
        std::fs::write(real_home.join("current-build.json"), serde_json::json!({
            "build_id": "b1",
            "members": [{"files": [{"path": "/h/cc.py", "sha256": "aaaa"}]}],
        }).to_string()).unwrap();
        std::os::unix::fs::symlink(
            real_home.join("current-build.json"), linked_home.join("current-build.json")).unwrap();
        let discovered = vec![("claude-code".to_string(), "/h/cc.py".to_string())];
        let current = serde_json::json!({"/h/cc.py": "aaaa"}).as_object().unwrap().clone();
        let body = serde_json::json!({"expected": current.clone()});
        let previous = Default::default();

        let regular = deployed_gate_digests(&real_home);
        assert!(regular.is_some());
        assert!(plan_ratification(&body, "r", &discovered, &current, regular.as_ref(),
                                  &previous, chrono::Utc::now()).is_ok());

        let linked = deployed_gate_digests(&linked_home);
        assert!(linked.is_none(), "a symlink must not become ratify evidence");
        let Err((code, refusal)) = plan_ratification(
            &body, "r", &discovered, &current, linked.as_ref(), &previous, chrono::Utc::now())
        else {
            panic!("bulk ratify accepted a symlinked deployment authority");
        };
        assert_eq!(code, StatusCode::CONFLICT);
        assert_eq!(refusal["not_matching"][0]["deployment"], "no-deploy-record");
    }

    // ---- per-gate ratification (dp, 2026-09-28) ----

    fn ratify_fixture() -> (Vec<(String, String)>, serde_json::Map<String, serde_json::Value>, serde_json::Value) {
        use serde_json::json;
        let discovered = vec![
            ("claude-code".to_string(), "/h/cc.py".to_string()),
            ("codex".to_string(), "/h/codex.py".to_string()),
            ("kimi-code".to_string(), "/h/kimi.py".to_string()),
        ];
        let mut current = serde_json::Map::new();
        current.insert("/h/cc.py".into(), json!("aaaa"));      // matches the deploy
        current.insert("/h/codex.py".into(), json!("bbbb"));   // deploy wrote cccc: differs
        current.insert("/h/kimi.py".into(), json!("dddd"));    // no deploy wrote it
        let deployed = json!({"build_id": "b1", "head_sha": "h1",
                              "files": {"/h/cc.py": "aaaa", "/h/codex.py": "cccc"}});
        (discovered, current, deployed)
    }

    #[test]
    fn deployment_status_names_every_case() {
        use serde_json::json;
        let (_, current, deployed) = ratify_fixture();
        assert_eq!(gate_deployment_status("/h/cc.py", current.get("/h/cc.py"), Some(&deployed)), "match");
        assert_eq!(gate_deployment_status("/h/codex.py", current.get("/h/codex.py"), Some(&deployed)), "differs");
        assert_eq!(gate_deployment_status("/h/kimi.py", current.get("/h/kimi.py"), Some(&deployed)), "not-deployed");
        assert_eq!(gate_deployment_status("/h/cc.py", current.get("/h/cc.py"), None), "no-deploy-record");
        assert_eq!(gate_deployment_status("/h/cc.py", Some(&json!(null)), Some(&deployed)), "unreadable");
    }

    #[test]
    fn ratify_all_is_refused_while_any_gate_is_not_the_deployed_bytes_and_names_them() {
        use serde_json::json;
        let (discovered, current, deployed) = ratify_fixture();
        let previous = one_expectation("/h/cc.py", "old");
        let body = json!({"reason": "r", "expected": current.clone()});
        let Err((code, refusal)) = plan_ratification(&body, "r", &discovered, &current, Some(&deployed),
                                                     &previous, chrono::Utc::now()) else {
            panic!("a bulk ratify over a mismatch was accepted");
        };
        assert_eq!(code, StatusCode::CONFLICT);
        let names: Vec<(String, String)> = refusal["not_matching"].as_array().unwrap().iter()
            .map(|r| (r["path"].as_str().unwrap().into(), r["deployment"].as_str().unwrap().into())).collect();
        assert_eq!(names, vec![("/h/codex.py".into(), "differs".into()), ("/h/kimi.py".into(), "not-deployed".into())]);
        // And with no deploy record at all, bulk cannot be accepted either.
        assert!(plan_ratification(&body, "r", &discovered, &current, None, &previous, chrono::Utc::now()).is_err());
    }

    #[test]
    fn a_deployed_shared_engine_can_be_ratified() {
        use serde_json::json;
        let path = "/s/core.py";
        let discovered = vec![(crate::server::gate_watch::ENGINE_PLUGIN_ID.to_string(), path.to_string())];
        let current = serde_json::Map::from_iter([(path.to_string(), json!("aaaa"))]);
        let deployed = json!({"files": {"/s/core.py": "aaaa"}});
        let plan = plan_ratification(
            &json!({"expected": current.clone()}), "reviewed engine", &discovered, &current,
            Some(&deployed), &Default::default(), chrono::Utc::now()).unwrap();
        assert_eq!(plan.next[path].plugin_id, crate::server::gate_watch::ENGINE_PLUGIN_ID);
        assert_eq!(plan.next[path].sha256, "aaaa");
    }

    #[test]
    fn ratify_all_is_accepted_when_every_gate_matches_and_replaces_the_set() {
        use serde_json::json;
        let (discovered, mut current, _) = ratify_fixture();
        current.insert("/h/codex.py".into(), json!("cccc"));
        current.insert("/h/kimi.py".into(), json!("eeee"));
        let deployed = json!({"files": {"/h/cc.py": "aaaa", "/h/codex.py": "cccc", "/h/kimi.py": "eeee"}});
        let previous = one_expectation("/stale/snarc.js", "ssss");
        let plan = plan_ratification(&json!({"expected": current.clone()}), "r", &discovered, &current,
                                     Some(&deployed), &previous, chrono::Utc::now()).unwrap();
        assert_eq!(plan.next.len(), 3);
        assert!(!plan.next.contains_key("/stale/snarc.js"), "bulk replaces (last edit wins)");
        assert_eq!(plan.entry["mode"], "bulk");
        assert_eq!(plan.entry["replaced"]["/stale/snarc.js"], "ssss");
    }

    #[test]
    fn ratifying_one_gate_merges_and_records_its_deployment_status() {
        use serde_json::json;
        let (discovered, current, deployed) = ratify_fixture();
        let mut previous = one_expectation("/h/cc.py", "aaaa");
        previous.extend(one_expectation("/stale/snarc.js", "ssss"));
        // The operator reviewed codex's gate and ratifies it although it differs from the deploy.
        let body = json!({"paths": ["/h/codex.py"], "expected": current.clone()});
        let plan = plan_ratification(&body, "reviewed codex hotfix", &discovered, &current,
                                     Some(&deployed), &previous, chrono::Utc::now()).unwrap();
        assert_eq!(plan.next["/h/codex.py"].sha256, "bbbb");
        assert_eq!(plan.next["/h/cc.py"], previous["/h/cc.py"], "another gate's ratification moved");
        assert_eq!(plan.next["/stale/snarc.js"], previous["/stale/snarc.js"]);
        assert_eq!(plan.next.len(), 3);
        assert_eq!(plan.entry["mode"], "per-gate");
        assert_eq!(plan.entry["gates"].as_array().unwrap().len(), 1);
        assert_eq!(plan.entry["gates"][0]["deployment"], "differs");
        assert_eq!(plan.entry["gates"][0]["path"], "/h/codex.py");
        assert_eq!(plan.entry["reason"], "reviewed codex hotfix");
        // A not-deployed gate can be ratified per gate too, and says so on the record.
        let plan = plan_ratification(&json!({"paths": ["/h/kimi.py"], "expected": {"/h/kimi.py": "dddd"}}),
                                     "r", &discovered, &current, Some(&deployed), &previous,
                                     chrono::Utc::now()).unwrap();
        assert_eq!(plan.entry["gates"][0]["deployment"], "not-deployed");
    }

    #[test]
    fn a_per_gate_ratify_is_still_bound_to_the_bytes_seen() {
        use serde_json::json;
        let (discovered, current, deployed) = ratify_fixture();
        let previous = Default::default();
        let now = chrono::Utc::now();
        // saw a different digest for the gate being ratified
        let r = plan_ratification(&json!({"paths": ["/h/codex.py"], "expected": {"/h/codex.py": "cccc"}}),
                                  "r", &discovered, &current, Some(&deployed), &previous, now);
        assert_eq!(r.err().unwrap().0, StatusCode::CONFLICT);
        // no expected at all
        assert!(plan_ratification(&json!({"paths": ["/h/codex.py"]}), "r", &discovered, &current,
                                  Some(&deployed), &previous, now).is_err());
        // a stale digest for a gate NOT being ratified does not block this one
        let body = json!({"paths": ["/h/codex.py"], "expected": {"/h/codex.py": "bbbb", "/h/kimi.py": "zzzz"}});
        assert!(plan_ratification(&body, "r", &discovered, &current, Some(&deployed), &previous, now).is_ok());
        // an undiscovered path is not ratifiable
        let r = plan_ratification(&json!({"paths": ["/elsewhere.py"], "expected": {}}), "r", &discovered,
                                  &current, Some(&deployed), &previous, now);
        let (code, refusal) = r.err().unwrap();
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert_eq!(refusal["unknown"][0], "/elsewhere.py");
        // malformed paths
        assert!(plan_ratification(&json!({"paths": [], "expected": {}}), "r", &discovered, &current,
                                  Some(&deployed), &previous, now).is_err());
        assert!(plan_ratification(&json!({"paths": "/h/cc.py", "expected": {}}), "r", &discovered, &current,
                                  Some(&deployed), &previous, now).is_err());
    }

    #[test]
    fn forget_removes_only_named_stale_expectations_and_never_a_live_gate() {
        use serde_json::json;
        let (discovered, _, _) = ratify_fixture();
        let mut previous = one_expectation("/h/cc.py", "aaaa");
        previous.extend(one_expectation("/stale/snarc.js", "ssss"));
        previous.extend(one_expectation("/stale/other.js", "oooo"));
        let (next, entry) = plan_forget(&json!({"paths": ["/stale/snarc.js"]}), "not a gate", &discovered, &[], &previous).unwrap();
        assert_eq!(next.len(), 2);
        assert!(!next.contains_key("/stale/snarc.js"));
        assert_eq!(next["/h/cc.py"], previous["/h/cc.py"]);
        assert_eq!(next["/stale/other.js"], previous["/stale/other.js"]);
        assert_eq!(entry["forgotten"][0]["path"], "/stale/snarc.js");
        assert_eq!(entry["forgotten"][0]["sha256"], "ssss");
        // a live gate cannot be forgotten: that would quiet a MODIFIED finding
        let (code, refusal) = plan_forget(&json!({"paths": ["/h/cc.py"]}), "r", &discovered, &[], &previous).unwrap_err();
        assert_eq!(code, StatusCode::CONFLICT);
        assert_eq!(refusal["live"][0], "/h/cc.py");
        // nothing held there / no paths at all
        assert!(plan_forget(&json!({"paths": ["/nope"]}), "r", &discovered, &[], &previous).is_err());
        assert!(plan_forget(&json!({}), "r", &discovered, &[], &previous).is_err());
    }

    /// #1156's shape: claude-code's registration was re-pointed (a bypass); its ratified gate file
    /// is still on disk, so verify reads it verified + discovered:false -- and #1150 offered
    /// FORGET, which would delete the only record that a gate belongs there.
    #[test]
    fn a_de_registered_gate_whose_member_still_declares_one_cannot_be_forgotten() {
        use crate::vault::gate_integrity::GateVerdict;
        use serde_json::json;
        let discovered = vec![("codex".to_string(), "/h/codex.py".to_string())];
        let mut previous = one_expectation("/h/cc.py", "aaaa");          // plugin_id claude-code
        previous.extend(one_expectation("/stale/snarc.js", "ssss"));
        previous.get_mut("/stale/snarc.js").unwrap().plugin_id = "retired-seat".into();
        let declaring = vec!["claude-code".to_string(), "codex".to_string()];

        let (code, refusal) = plan_forget(&json!({"paths": ["/h/cc.py"]}), "r", &discovered, &declaring, &previous)
            .unwrap_err();
        assert_eq!(code, StatusCode::CONFLICT);
        assert!(refusal["error"].as_str().unwrap().contains("bypass or a miswire"), "{refusal}");
        assert_eq!(refusal["not_registered"][0]["path"], "/h/cc.py");
        // a member that no longer declares a gate (retired, uninstalled): the stale row goes
        let (next, _) = plan_forget(&json!({"paths": ["/stale/snarc.js"]}), "r", &discovered, &declaring, &previous)
            .unwrap();
        assert!(!next.contains_key("/stale/snarc.js") && next.contains_key("/h/cc.py"));
        // retiring claude-code is what makes its row forgettable
        let retired = not_retired(declaring.clone(), &{
            let mut st = crate::server::retirement::RetirementStore::default();
            st.retired.push(serde_json::from_value(json!({"plugin_id": "claude-code",
                "retired_at": 1_u64, "reason": "r"})).unwrap());
            st
        });
        assert_eq!(retired, vec!["codex".to_string()]);
        assert!(plan_forget(&json!({"paths": ["/h/cc.py"]}), "r", &discovered, &retired, &previous).is_ok());

        // verify renders the daemon's judgement per row
        let verdicts = vec![
            GateVerdict::Verified { path: "/h/cc.py".into(), plugin_id: "claude-code".into(), sha256: "aaaa".into() },
            GateVerdict::Verified { path: "/stale/snarc.js".into(), plugin_id: "retired-seat".into(), sha256: "ssss".into() },
            GateVerdict::Unratified { path: "/h/codex.py".into() },
        ];
        let (rows, _) = annotate_gate_verdicts(&verdicts, &discovered, &declaring, &serde_json::Map::new(), None);
        assert_eq!(rows[0]["forgettable"], false);
        assert_eq!(rows[0]["not_registered"], true);
        assert!(rows[0]["forget_blocked_reason"].as_str().unwrap().contains("still declares a gate"));
        assert_eq!(rows[1]["forgettable"], true);
        assert_eq!(rows[1]["not_registered"], false);
        assert_eq!(rows[1]["forget_blocked_reason"], serde_json::Value::Null);
        assert_eq!(rows[2]["forgettable"], false, "nothing ratified at an unratified row");
        assert_eq!(rows[2]["not_registered"], false);
    }

    #[test]
    fn only_installed_members_that_declare_a_gate_count() {
        let inv = serde_json::json!({"detail": [
            {"agent": "claude", "member": "claude-code", "installed": true, "roles_wired": {"gate": [], "observe": ["PostToolUse"]}},
            {"agent": "gemini", "member": "gemini", "installed": false, "roles_wired": {"gate": []}},
            {"agent": "sage", "member": "cbp-being", "installed": true, "roles_wired": {}},
        ]});
        assert_eq!(members_declaring_a_gate(&inv), vec!["claude".to_string(), "claude-code".to_string()]);
    }

    #[test]
    fn verify_rows_say_which_expectations_are_stale_and_whether_bulk_would_pass() {
        use crate::vault::gate_integrity::GateVerdict;
        let (discovered, current, deployed) = ratify_fixture();
        let verdicts = vec![
            GateVerdict::Verified { path: "/h/cc.py".into(), plugin_id: "claude-code".into(), sha256: "aaaa".into() },
            GateVerdict::Unratified { path: "/h/codex.py".into() },
            GateVerdict::Missing { path: "/stale/snarc.js".into(), plugin_id: "claude-code".into(), expected: "ssss".into() },
        ];
        let (rows, bulk) = annotate_gate_verdicts(&verdicts, &discovered, &[], &current, Some(&deployed));
        assert_eq!(rows[0]["discovered"], true);
        assert_eq!(rows[0]["deployment"], "match");
        assert_eq!(rows[1]["deployment"], "differs");
        assert_eq!(rows[1]["plugin_id"], "codex", "an unratified row names its discovered member");
        assert_eq!(rows[2]["discovered"], false, "a stale expectation must be offered for forget");
        assert_eq!(rows[0]["status"], "verified", "the verdict shape is kept");
        assert_eq!(bulk["allowed"], false);
        assert_eq!(bulk["blocked_by"].as_array().unwrap().len(), 2);
    }

    /// A member id becomes a FILENAME, so it is validated as one.
    ///
    /// Without this the operator surface offers an arbitrary file write: `../../something`
    /// renders outside the seats directory. Written as its own arm because the happy path
    /// cannot show it — a handler that accepts every id passes every ordinary test.
    #[tokio::test]
    async fn a_seat_id_that_would_escape_the_render_directory_is_refused() {
        let (_dir, state) = test_state().await;
        for bad in ["../escape", "a/b", "a\\b", ".hidden", ""] {
            let body = serde_json::json!({
                "plugin_id": bad,
                "config": {"env": {"HESTIA_WORKSPACE": "/w/ai"}, "note": ""},
            });
            let status = axum::response::IntoResponse::into_response(
                super::config_put_seat(axum::extract::State(state.clone()), axum::Json(body)).await,
            )
            .status();
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "id {bad:?} must be refused: it does not name one file inside the render dir"
            );
        }
    }

    /// Content that cannot render is refused BEFORE it reaches the vault.
    ///
    /// Storing it would leave the authority holding something that produces a permanent finding
    /// and no artifact — an unbacked projection one layer up, where nothing can quarantine it.
    #[tokio::test]
    async fn seat_config_that_cannot_render_never_reaches_the_vault() {
        use crate::server::seat_config as sc;
        let (_dir, state) = test_state().await;
        let body = serde_json::json!({
            "plugin_id": "claude-code",
            "config": {"env": {"HESTIA_WORKSPACE": "/w/ai\nHESTIA_ROLE=role:sovereign"}, "note": ""},
        });
        let status = axum::response::IntoResponse::into_response(
            super::config_put_seat(axum::extract::State(state.clone()), axum::Json(body)).await,
        )
        .status();
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let s = state.lock().await;
        assert!(
            s.vault.get_document(sc::SEAT_CONFIG_NS, "claude-code").is_none(),
            "the vault must not hold config that cannot be rendered"
        );
    }

    /// The write lands, renders in the same act, and the chain names KEYS but not VALUES.
    #[tokio::test]
    async fn a_seat_config_write_renders_immediately_and_does_not_log_values() {
        use crate::server::seat_config as sc;
        let (dir, state) = test_state().await;
        let before = {
            let s = state.lock().await;
            s.chain_store.len().unwrap()
        };
        let body = serde_json::json!({
            "plugin_id": "claude-code",
            "config": {
                "env": {"HESTIA_WORKSPACE": "/w/ai", "HESTIA_TOKEN": "super-secret-value"},
                "note": "set by the operator",
            },
        });
        let status = axum::response::IntoResponse::into_response(
            super::config_put_seat(axum::extract::State(state.clone()), axum::Json(body)).await,
        )
        .status();
        assert_eq!(status, StatusCode::OK);

        let rendered = std::fs::read_to_string(sc::render_path(dir.path(), "claude-code"))
            .expect("rendered in the same act, not on the worker's next tick");
        assert!(rendered.contains("CLAUDE_CODE__HESTIA_WORKSPACE=/w/ai"), "{rendered}");

        // The chain is the one store that never forgets, and a config document can carry a
        // token. Keys are evidence; values are not ours to keep.
        let s = state.lock().await;
        let rows = s.chain_store.read_recent(20).unwrap();
        // Named explicitly rather than by prefix. `config_seat_written` does NOT start with
        // `config_seat_write` — it diverges at `writt` — so a prefix filter here matches the
        // intent row only and reads as "the completion was never written". Caught by this
        // assertion failing at 1; the pair was on the chain the whole time.
        let intents = rows.iter().filter(|e| e.event_type == "config_seat_write_intent").count();
        let done = rows.iter().filter(|e| e.event_type == "config_seat_written").count();
        assert_eq!((intents, done), (1, 1), "intent and completion are both witnessed");
        for e in &rows {
            let blob = serde_json::to_string(&e.event_data).unwrap();
            assert!(
                !blob.contains("super-secret-value"),
                "a config VALUE reached the chain in {}: {blob}",
                e.event_type
            );
            if e.event_type == "config_seat_write_intent" {
                assert!(blob.contains("HESTIA_TOKEN"), "but the key is recorded: {blob}");
            }
        }
        assert!(s.chain_store.len().unwrap() > before);
    }

    /// Seeding an empty namespace is ONE act: all documents or none, one authority witness pair
    /// followed by a separate projection-readiness observation.
    ///
    /// The arms below are written against the failure the client-side version had (#987
    /// review): read-then-write-N leaves a half-configured namespace when anything fails
    /// partway, and the ratchet that makes seeding safe then refuses to repair it forever.
    /// So each arm asks what the namespace looks like AFTER a refusal, not merely whether the
    /// call returned an error.
    #[tokio::test]
    async fn seeding_an_empty_namespace_is_one_atomic_act() {
        use super::super::seat_config as sc;
        let (dir, state) = test_state().await;
        let seed = serde_json::json!({"documents": {
            "_shared": {"env": {"HESTIA_WORKSPACE": "/w/ai"}, "note": "society facts"},
            "claude-code": {"env": {"HESTIA_PLUGIN_ID": "claude-code"}, "note": ""},
            "codex": {"env": {"HESTIA_PLUGIN_ID": "codex"}, "note": ""},
        }});
        let before = { state.lock().await.chain_store.len().unwrap() };
        let resp = axum::response::IntoResponse::into_response(
            super::config_seed_seats(axum::extract::State(state.clone()), axum::Json(seed)).await,
        );
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let result: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(result["authority_committed"], true);
        assert_eq!(result["ready"], true, "{result}");
        assert!(result["not_ready"].as_array().unwrap().is_empty(), "{result}");
        assert_eq!(result["readiness_recorded"], true, "{result}");
        assert!(result["readinessEntryHash"].as_str().is_some_and(|h| !h.is_empty()), "{result}");

        let s = state.lock().await;
        assert_eq!(
            sc::declared_members(&s.vault),
            vec!["_shared", "claude-code", "codex"],
            "every proposed document landed"
        );
        assert!(
            sc::render_path(dir.path(), "claude-code").exists()
                && sc::render_path(dir.path(), "codex").exists(),
            "and each seat's projection was rendered in the same act"
        );
        // ONE act, not one per document: intent + seeded, and nothing per-member.
        let rows: Vec<String> = s
            .chain_store
            .read_recent_by_types(None, &["config_seed_intent", "config_seeded", "config_seat_written"], 50)
            .unwrap()
            .into_iter()
            .map(|e| e.event_type.to_string())
            .collect();
        assert_eq!(rows.iter().filter(|t| *t == "config_seed_intent").count(), 1, "{rows:?}");
        assert_eq!(rows.iter().filter(|t| *t == "config_seeded").count(), 1, "{rows:?}");
        let readiness = s
            .chain_store
            .read_recent_by_types(None, &["config_seed_readiness"], 1)
            .unwrap()
            .pop()
            .expect("projection readiness is a separate observation after the authority commit");
        assert_eq!(readiness.event_data["authority_committed"], true);
        assert_eq!(readiness.event_data["ready"], true);
        assert_eq!(
            rows.iter().filter(|t| *t == "config_seat_written").count(),
            0,
            "seeding is not N single writes wearing a hat: {rows:?}"
        );
        assert!(s.chain_store.len().unwrap() > before);
        // The intent names the KEYS and never a value.
        let intent = s
            .chain_store
            .read_recent_by_types(None, &["config_seed_intent"], 1)
            .unwrap()
            .pop()
            .unwrap();
        let blob = serde_json::to_string(&intent.event_data).unwrap();
        assert!(blob.contains("HESTIA_PLUGIN_ID"), "keys are recorded: {blob}");
        assert!(!blob.contains("/w/ai"), "a VALUE reached the chain: {blob}");
    }

    #[tokio::test]
    async fn seed_preserves_authority_when_a_projection_is_not_ready_and_can_be_repaired() {
        use super::super::seat_config as sc;
        let (dir, state) = test_state().await;
        let blocked = sc::render_path(dir.path(), "claude-code");
        std::fs::create_dir_all(&blocked).unwrap();
        let seed = serde_json::json!({"documents": {
            "_shared": {"env": {"HESTIA_WORKSPACE": "/w/ai"}, "note": "society facts"},
            "claude-code": {"env": {"HESTIA_PLUGIN_ID": "claude-code"}, "note": ""},
            "codex": {"env": {"HESTIA_PLUGIN_ID": "codex"}, "note": ""},
        }});

        let (status, text) = seed_json(&state, seed.clone()).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let result: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(result["authority_committed"], true);
        assert_eq!(result["ready"], false, "{result}");
        let not_ready = result["not_ready"].as_array().unwrap();
        assert_eq!(not_ready.len(), 1, "{result}");
        assert_eq!(not_ready[0]["member"], "claude-code");
        assert_eq!(not_ready[0]["status"], "unreadable");
        assert!(result["verdict"].as_array().unwrap().iter().any(|v| {
            v["member"] == "codex" && v["status"] == "verified"
        }), "one bad projection must not hide the ready seat: {result}");

        let committed = {
            let s = state.lock().await;
            let documents: Vec<(String, Vec<u8>)> = ["_shared", "claude-code", "codex"]
                .iter()
                .map(|member| {
                    (
                        member.to_string(),
                        s.vault.get_document(sc::SEAT_CONFIG_NS, member).unwrap().to_vec(),
                    )
                })
                .collect();
            let readiness = s
                .chain_store
                .read_recent_by_types(None, &["config_seed_readiness"], 1)
                .unwrap()
                .pop()
                .expect("the post-commit readiness state is witnessed");
            assert_eq!(readiness.event_data["authority_committed"], true);
            assert_eq!(readiness.event_data["ready"], false);
            assert!(readiness.event_data["verdicts"].as_array().unwrap().iter().any(|v| {
                v["member"] == "claude-code" && v["status"] == "unreadable"
            }));
            documents
        };

        std::fs::remove_dir_all(&blocked).unwrap();
        let repaired = {
            let mut s = state.lock().await;
            super::super::handler::render_and_verify_seat_configs_as(
                &mut s,
                &["claude-code".to_string(), "codex".to_string()],
                super::super::handler::ConfigPass::Author,
            )
        };
        assert_eq!(repaired.len(), 2);
        assert!(repaired.iter().all(|v| matches!(v, sc::ConfigVerdict::Verified { .. })),
            "repair needs only a re-render, not another seed: {repaired:?}");

        // The at-seed row said not ready and is never rewritten. The LATER state is on the chain
        // as the per-seat closing edge, so `ready: false` is not the last word (NOVA's review).
        {
            let s = state.lock().await;
            let resolved = s
                .chain_store
                .read_recent_by_types(None, &["config_integrity_resolved"], 5)
                .unwrap();
            assert!(
                resolved.iter().any(|e| e.event_data["member"] == "claude-code"),
                "the repair must be witnessed for the seat that was not ready: {resolved:?}"
            );
            let readiness = s
                .chain_store
                .read_recent_by_types(None, &["config_seed_readiness"], 5)
                .unwrap();
            assert_eq!(readiness.len(), 1, "a re-render does not mint a second at-seed row");
            assert_eq!(readiness[0].event_data["observation"], "at_seed");
            assert_eq!(readiness[0].event_data["ready_reason"], "not_verified");
        }

        let (status, _) = seed_json(&state, seed).await;
        assert_eq!(status, StatusCode::CONFLICT, "the empty-only ratchet remains intact");
        let s = state.lock().await;
        for (member, bytes) in committed {
            assert_eq!(s.vault.get_document(sc::SEAT_CONFIG_NS, &member).unwrap(), &bytes[..]);
        }
    }

    /// Readiness is per seat. Counting verdicts is not enough: two for one seat and none for
    /// another has the right length.
    #[test]
    fn seed_readiness_needs_exactly_one_verified_verdict_per_seat() {
        use super::super::seat_config::ConfigVerdict as V;
        let ok = |m: &str| V::Verified { member: m.into(), sha256: "h".into() };
        let bad = |m: &str| V::Unreadable { member: m.into(), error: "e".into() };
        let seats = vec!["a".to_string(), "b".to_string()];

        let v = vec![ok("a"), ok("b")];
        let r = super::seed_readiness(&seats, &v);
        assert!(r.ready && r.reason == "verified");

        // A shared-only seed has no seat that could act.
        let r = super::seed_readiness(&[], &[]);
        assert!(!r.ready && r.reason == "no_seats");

        let v = vec![ok("a")];
        let r = super::seed_readiness(&seats, &v);
        assert!(!r.ready && r.reason == "missing_verdict" && r.missing == ["b"], "{:?}", r.missing);

        // Same length as the seat list, and every verdict verified: the old check passed this.
        let v = vec![ok("a"), ok("a")];
        let r = super::seed_readiness(&seats, &v);
        assert!(!r.ready && r.missing == ["b"] && r.duplicated == ["a"]);

        let v = vec![ok("a"), ok("b"), ok("b")];
        let r = super::seed_readiness(&seats, &v);
        assert!(!r.ready && r.reason == "duplicate_verdict" && r.duplicated == ["b"]);

        let v = vec![ok("a"), bad("b")];
        let r = super::seed_readiness(&seats, &v);
        assert!(!r.ready && r.reason == "not_verified" && r.not_verified.len() == 1);
    }

    /// A shared-only seed commits authority and is not ready: there is no seat to act.
    #[tokio::test]
    async fn a_shared_only_seed_commits_and_is_not_ready() {
        let (_dir, state) = test_state().await;
        let (status, text) = seed_json(&state, serde_json::json!({"documents": {
            "_shared": {"env": {"HESTIA_WORKSPACE": "/w/ai"}, "note": "society facts"},
        }})).await;
        // Whatever the door decides about a seed with no seat, it must never say ready.
        let result: serde_json::Value = serde_json::from_str(&text).unwrap();
        if status == StatusCode::OK {
            assert_eq!(result["authority_committed"], true, "{result}");
            assert_eq!(result["ready"], false, "{result}");
            assert_eq!(result["ready_reason"], "no_seats", "{result}");
        } else {
            assert!(result.get("ready").is_none(), "a refused seed reports no readiness: {result}");
        }
    }

    /// The two witness failures, on either side of the commit.
    /// BEFORE (the authority row `config_seeded`): the seed is undone and nothing reports ready.
    /// AFTER (the readiness row): the commit stands, the seats are ready, and the response says
    /// the readiness was NOT recorded instead of implying a witness that does not exist.
    #[tokio::test]
    async fn a_seed_whose_witness_fails_never_claims_a_record_it_does_not_have() {
        use super::super::seat_config as sc;
        let seed = serde_json::json!({"documents": {
            "_shared": {"env": {"HESTIA_WORKSPACE": "/w/ai"}, "note": "society facts"},
            "claude-code": {"env": {"HESTIA_PLUGIN_ID": "claude-code"}, "note": ""},
        }});
        let readiness_rows = |s: &crate::server::state::ServerState| {
            s.chain_store.read_recent_by_types(None, &["config_seed_readiness"], 5).unwrap().len()
        };

        // BEFORE the commit is final.
        let (_dir, state) = test_state().await;
        state.lock().await.chain_fault_on.insert("config_seeded".into());
        let (status, text) = seed_json(&state, seed.clone()).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{text}");
        let result: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(result.get("ready").is_none() && result.get("authority_committed").is_none(), "{result}");
        {
            let s = state.lock().await;
            assert!(s.vault.get_document(sc::SEAT_CONFIG_NS, "claude-code").is_none(), "the seed is undone");
            assert_eq!(readiness_rows(&s), 0);
        }

        // AFTER the commit.
        let (_dir, state) = test_state().await;
        state.lock().await.chain_fault_on.insert("config_seed_readiness".into());
        let (status, text) = seed_json(&state, seed).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let result: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(result["authority_committed"], true, "{result}");
        assert_eq!(result["ready"], true, "the projection did verify: {result}");
        assert_eq!(result["readiness_recorded"], false, "{result}");
        assert!(result["readinessEntryHash"].is_null(), "{result}");
        let s = state.lock().await;
        assert!(s.vault.get_document(sc::SEAT_CONFIG_NS, "claude-code").is_some(), "the commit stands");
        assert_eq!(readiness_rows(&s), 0, "no readiness row exists, and the response said so");
    }

    /// A namespace that is not empty is refused, and says what occupies it.
    #[tokio::test]
    async fn seeding_refuses_a_namespace_that_is_not_empty() {
        use super::super::seat_config as sc;
        let (_dir, state) = test_state().await;
        let first = serde_json::json!({"documents": {
            "_shared": {"env": {"HESTIA_WORKSPACE": "/w/ai"}, "note": ""},
            "claude-code": {"env": {"HESTIA_PLUGIN_ID": "claude-code"}, "note": ""},
        }});
        let resp = axum::response::IntoResponse::into_response(
            super::config_seed_seats(axum::extract::State(state.clone()), axum::Json(first)).await,
        );
        assert_eq!(resp.status(), StatusCode::OK);

        // A second seed — the concurrent-writer case, and the re-run case.
        let second = serde_json::json!({"documents": {
            "codex": {"env": {"HESTIA_PLUGIN_ID": "codex"}, "note": "would overwrite nothing"},
        }});
        let before = {
            let s = state.lock().await;
            (sc::declared_members(&s.vault), s.chain_store.len().unwrap())
        };
        let resp = axum::response::IntoResponse::into_response(
            super::config_seed_seats(axum::extract::State(state.clone()), axum::Json(second)).await,
        );
        assert_eq!(resp.status(), StatusCode::CONFLICT, "the loser refuses cleanly");
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(text.contains("claude-code"), "it names what occupies the namespace: {text}");

        let s = state.lock().await;
        assert_eq!(sc::declared_members(&s.vault), before.0, "and changes nothing");
        assert_eq!(s.chain_store.len().unwrap(), before.1, "not even a chain row");
    }

    async fn seed_json(state: &SharedState, body: serde_json::Value) -> (StatusCode, String) {
        let resp = axum::response::IntoResponse::into_response(
            super::config_seed_seats(axum::extract::State(state.clone()), axum::Json(body)).await,
        );
        let status = resp.status();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    /// #1186: a harness installed after the first seed gets its document from `add_missing`, and
    /// the documents already there are left byte-identical.
    #[tokio::test]
    async fn add_missing_writes_only_the_absent_member_into_an_occupied_namespace() {
        use super::super::seat_config as sc;
        let (_dir, state) = test_state().await;
        let (st, _) = seed_json(&state, serde_json::json!({"documents": {
            "_shared": {"env": {"HESTIA_WORKSPACE": "/w/ai"}, "note": ""},
            "claude-code": {"env": {"HESTIA_PLUGIN_ID": "claude-code"}, "note": ""},
        }})).await;
        assert_eq!(st, StatusCode::OK);
        let (shared_before, claude_before) = {
            let s = state.lock().await;
            (s.vault.get_document(sc::SEAT_CONFIG_NS, "_shared").unwrap().to_vec(),
             s.vault.get_document(sc::SEAT_CONFIG_NS, "claude-code").unwrap().to_vec())
        };
        let (st, text) = seed_json(&state, serde_json::json!({"mode": "add_missing", "documents": {
            "kimi-code": {"env": {"HESTIA_PLUGIN_ID": "kimi-code"}, "note": "installed later"},
        }})).await;
        assert_eq!(st, StatusCode::OK, "{text}");
        let s = state.lock().await;
        assert_eq!(sc::declared_members(&s.vault), vec!["_shared", "claude-code", "kimi-code"]);
        assert_eq!(s.vault.get_document(sc::SEAT_CONFIG_NS, "_shared").unwrap(), &shared_before[..]);
        assert_eq!(s.vault.get_document(sc::SEAT_CONFIG_NS, "claude-code").unwrap(), &claude_before[..]);
        let intent = s.chain_store.read_recent_by_types(None, &["config_seed_intent"], 1)
            .unwrap().pop().expect("an intent row");
        assert_eq!(intent.event_data["precondition"], "members_absent", "the chain says which compare ran");
    }

    /// A present member refuses the WHOLE add, by name: the absent member beside it is not
    /// written either, and nothing reaches the chain.
    #[tokio::test]
    async fn add_missing_refuses_a_present_member_and_writes_nothing() {
        use super::super::seat_config as sc;
        let (_dir, state) = test_state().await;
        let (st, _) = seed_json(&state, serde_json::json!({"documents": {
            "claude-code": {"env": {"HESTIA_PLUGIN_ID": "claude-code"}, "note": ""},
        }})).await;
        assert_eq!(st, StatusCode::OK);
        let before = {
            let s = state.lock().await;
            (sc::declared_members(&s.vault), s.chain_store.len().unwrap())
        };
        let (st, text) = seed_json(&state, serde_json::json!({"mode": "add_missing", "documents": {
            "claude-code": {"env": {"HESTIA_PLUGIN_ID": "claude-code", "EXTRA": "x"}, "note": ""},
            "codex": {"env": {"HESTIA_PLUGIN_ID": "codex"}, "note": ""},
        }})).await;
        assert_eq!(st, StatusCode::CONFLICT, "{text}");
        assert!(text.contains("claude-code") && text.contains("present"), "{text}");
        let s = state.lock().await;
        assert_eq!(sc::declared_members(&s.vault), before.0, "codex was not written either");
        assert_eq!(s.chain_store.len().unwrap(), before.1, "not even a chain row");
    }

    /// With no shared set in the add, a seat is still refused for restating a key the VAULT's
    /// shared set owns; and an unknown mode is a bad request, never a silent default.
    #[tokio::test]
    async fn add_missing_checks_the_vaults_shared_set_and_rejects_unknown_modes() {
        let (_dir, state) = test_state().await;
        let (st, _) = seed_json(&state, serde_json::json!({"documents": {
            "_shared": {"env": {"HESTIA_WORKSPACE": "/w/ai"}, "note": ""},
            "claude-code": {"env": {"HESTIA_PLUGIN_ID": "claude-code"}, "note": ""},
        }})).await;
        assert_eq!(st, StatusCode::OK);
        let (st, text) = seed_json(&state, serde_json::json!({"mode": "add_missing", "documents": {
            "codex": {"env": {"HESTIA_PLUGIN_ID": "codex", "HESTIA_WORKSPACE": "/elsewhere"}, "note": ""},
        }})).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{text}");
        assert!(text.contains("HESTIA_WORKSPACE"), "{text}");
        let (st, text) = seed_json(&state, serde_json::json!({"mode": "upsert", "documents": {
            "codex": {"env": {"HESTIA_PLUGIN_ID": "codex"}, "note": ""},
        }})).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{text}");
    }

    /// ONE bad document refuses the WHOLE seed, and the namespace stays empty.
    ///
    /// This is the arm the sequential client could not pass: it wrote the shared set, then
    /// failed on the seat, and left a namespace that its own empty-only ratchet would refuse
    /// to touch on every later run.
    #[tokio::test]
    async fn one_invalid_document_refuses_the_whole_seed_and_leaves_the_namespace_empty() {
        use super::super::seat_config as sc;
        let (_dir, state) = test_state().await;
        for (label, seed) in [
            (
                "a value carrying a newline renders extra assignments",
                serde_json::json!({"documents": {
                    "_shared": {"env": {"HESTIA_WORKSPACE": "/w/ai"}, "note": ""},
                    "claude-code": {"env": {"HESTIA_X": "a\nINJECTED=1"}, "note": ""},
                }}),
            ),
            (
                "a member id that would escape the render directory",
                serde_json::json!({"documents": {
                    "_shared": {"env": {"HESTIA_WORKSPACE": "/w/ai"}, "note": ""},
                    "../escape": {"env": {"HESTIA_X": "1"}, "note": ""},
                }}),
            ),
            (
                "a seat restating a key the shared set in this same seed owns",
                serde_json::json!({"documents": {
                    "_shared": {"env": {"HESTIA_WORKSPACE": "/w/ai"}, "note": ""},
                    "claude-code": {"env": {"HESTIA_WORKSPACE": "/w/mine"}, "note": ""},
                }}),
            ),
            (
                "a document attributed to another seat",
                serde_json::json!({"documents": {
                    "_shared": {"env": {"HESTIA_WORKSPACE": "/w/ai"}, "note": ""},
                    "claude-code": {"env": {"HESTIA_PLUGIN_ID": "codex"}, "note": ""},
                }}),
            ),
        ] {
            let resp = axum::response::IntoResponse::into_response(
                super::config_seed_seats(axum::extract::State(state.clone()), axum::Json(seed)).await,
            );
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{label}");
            let s = state.lock().await;
            assert!(
                sc::namespace_is_empty(&s.vault),
                "{label}: the namespace must be byte-identical after a refusal, found {:?}",
                sc::declared_members(&s.vault)
            );
        }
        // And the valid form still works afterwards, so nothing above wedged the door.
        let good = serde_json::json!({"documents": {
            "claude-code": {"env": {"HESTIA_PLUGIN_ID": "claude-code"}, "note": ""},
        }});
        let resp = axum::response::IntoResponse::into_response(
            super::config_seed_seats(axum::extract::State(state.clone()), axum::Json(good)).await,
        );
        assert_eq!(resp.status(), StatusCode::OK);
    }

    /// An empty or absent proposal is refused rather than treated as "seed nothing".
    #[tokio::test]
    async fn seeding_nothing_is_a_bad_request_not_a_silent_success() {
        let (_dir, state) = test_state().await;
        for body in [
            serde_json::json!({}),
            serde_json::json!({"documents": {}}),
            serde_json::json!({"documents": []}),
        ] {
            let resp = axum::response::IntoResponse::into_response(
                super::config_seed_seats(axum::extract::State(state.clone()), axum::Json(body)).await,
            );
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        }
    }

    /// The list shows LIVENESS beside drift (#944): absent until the seat connects with a
    /// digest, then what it presented, what the vault expected, and whether they agree — and
    /// still never a value.
    #[tokio::test]
    async fn the_seat_config_list_shows_what_the_seat_is_running() {
        use super::super::seat_config as sc;
        let (dir, state) = test_state().await;
        let body = serde_json::json!({
            "plugin_id": "claude-code",
            "config": {"env": {"HESTIA_WORKSPACE": "/w/ai"}, "note": ""},
        });
        let put = axum::response::IntoResponse::into_response(
            super::config_put_seat(axum::extract::State(state.clone()), axum::Json(body)).await,
        );
        assert_eq!(put.status(), StatusCode::OK);
        let list = || async {
            let resp = axum::response::IntoResponse::into_response(
                super::config_list_seats(axum::extract::State(state.clone())).await,
            );
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
            let text = String::from_utf8(bytes.to_vec()).unwrap();
            assert!(!text.contains("/w/ai"), "a VALUE leaked into the list: {text}");
            let v: serde_json::Value = serde_json::from_str(&text).unwrap();
            v["seats"].as_array().unwrap().iter().find(|s| s["member"] == "claude-code").unwrap().clone()
        };
        assert!(list().await["live"].is_null(), "no connect yet, no liveness claim");

        let on_disk = sc::sha256_of(&std::fs::read(sc::render_path(dir.path(), "claude-code")).unwrap());
        super::super::handler::tool_connect(
            &state,
            &serde_json::json!({"plugin_id": "claude-code", "host_agent": "t", "projection_sha256": on_disk}),
        )
        .await
        .unwrap();
        let seat = list().await;
        assert_eq!(seat["live"]["sha256"], on_disk);
        assert_eq!(seat["live"]["matches_expected"], true);
        assert_eq!(seat["live"]["expected_sha256"], seat["expected_sha256"]);
    }

    /// The LIST never carries a value, on any seat, in any state (#944 phase 0).
    ///
    /// Written against the response bytes rather than the shape, because the shape is the
    /// thing a later edit changes: a field renamed, a verdict enriched, a summary that starts
    /// carrying `config` "for convenience". The bytes cannot carry the value by accident.
    #[tokio::test]
    async fn the_seat_config_list_names_keys_and_health_but_never_a_value() {
        let (_dir, state) = test_state().await;
        let body = serde_json::json!({
            "plugin_id": "claude-code",
            "config": {
                "env": {"HESTIA_WORKSPACE": "/w/ai", "HESTIA_TOKEN": "list-must-not-show-this"},
                "note": "phase 0",
            },
        });
        let put = axum::response::IntoResponse::into_response(
            super::config_put_seat(axum::extract::State(state.clone()), axum::Json(body)).await,
        );
        assert_eq!(put.status(), StatusCode::OK);

        let resp = axum::response::IntoResponse::into_response(
            super::config_list_seats(axum::extract::State(state.clone())).await,
        );
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(!text.contains("list-must-not-show-this"), "a VALUE leaked into the list: {text}");
        assert!(!text.contains("/w/ai"), "a VALUE leaked into the list: {text}");
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        let seat = v["seats"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["member"] == "claude-code")
            .expect("the configured seat is listed");
        assert_eq!(seat["configured"], true);
        let keys: Vec<&str> = seat["keys"].as_array().unwrap().iter().map(|k| k.as_str().unwrap()).collect();
        assert_eq!(keys, vec!["HESTIA_TOKEN", "HESTIA_WORKSPACE"], "keys ARE listed, sorted");
        assert_eq!(seat["verdict"]["status"], "verified", "rendered by the PUT, so verified: {seat}");
        assert!(seat["expected_sha256"].as_str().unwrap().len() == 64);
    }

    /// ATTRIBUTION (dp, 2026-09-05): a document cannot claim to be another seat, the shared
    /// set cannot carry identity, and every rendered projection states its seat's id from
    /// its document's name.
    #[tokio::test]
    async fn a_document_cannot_be_attributed_to_another_seat() {
        use crate::server::seat_config as sc;
        let (dir, state) = test_state().await;
        let put = |body: serde_json::Value| {
            let st = state.clone();
            async move {
                let resp = axum::response::IntoResponse::into_response(
                    super::config_put_seat(axum::extract::State(st), axum::Json(body)).await,
                );
                let status = resp.status();
                let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
                (status, serde_json::from_slice::<serde_json::Value>(&bytes).unwrap())
            }
        };
        // kimi's document claiming to be codex: refused, and the vault never holds it
        let (st, out) = put(serde_json::json!({"plugin_id": "kimi-code", "config": {"env": {"HESTIA_PLUGIN_ID": "codex"}, "note": ""}})).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{out}");
        assert_eq!(out["attribution"], true, "{out}");
        assert!(state.lock().await.vault.get_document(sc::SEAT_CONFIG_NS, "kimi-code").is_none());
        // the shared set carrying an identity key: refused
        let (st, out) = put(serde_json::json!({"plugin_id": "_shared", "config": {"env": {"HESTIA_MESH_PLUGIN": "claude-code"}, "note": ""}})).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{out}");
        assert!(out["error"].as_str().unwrap().contains("never shared"), "{out}");
        // a document with NO id renders one, derived from its name
        let (st, _) = put(serde_json::json!({"plugin_id": "kimi-code", "config": {"env": {"HESTIA_HARNESS_HOME": "/h/kimi"}, "note": ""}})).await;
        assert_eq!(st, StatusCode::OK);
        let rendered = std::fs::read_to_string(sc::render_path(dir.path(), "kimi-code")).unwrap();
        assert!(rendered.contains("KIMI_CODE__HESTIA_PLUGIN_ID=kimi-code\n"), "{rendered}");
        assert!(rendered.contains("KIMI_CODE__HESTIA_HARNESS_HOME=/h/kimi\n"), "{rendered}");
        // and the inspect's effective set shows it, while the own config does not carry it
        let resp = axum::response::IntoResponse::into_response(
            super::config_get_seat(axum::extract::State(state.clone()), None, axum::extract::Path("kimi-code".to_string())).await,
        );
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["effective"]["HESTIA_PLUGIN_ID"], "kimi-code", "{v}");
        assert!(v["config"]["env"].get("HESTIA_PLUGIN_ID").is_none(), "{v}");
    }

    #[tokio::test]
    async fn role_changes_require_a_reason_and_are_witnessed() {
        let (_dir, state) = test_state().await;
        let put = |body: serde_json::Value| {
            let st = state.clone();
            async move {
                axum::response::IntoResponse::into_response(
                    super::config_put_seat(axum::extract::State(st), axum::Json(body)).await,
                )
            }
        };
        let refused = put(serde_json::json!({
            "plugin_id": "claude-code",
            "config": {"env": {"HESTIA_ROLE": "role:constellation:reviewer"}, "note": ""},
        })).await;
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        let accepted = put(serde_json::json!({
            "plugin_id": "claude-code",
            "config": {"env": {"HESTIA_ROLE": "role:constellation:reviewer"},
                       "note": "review duty is deliberate"},
        })).await;
        assert_eq!(accepted.status(), StatusCode::OK);
        let entries = state.lock().await.recent_chain(8);
        let intent = entries.iter().find(|entry| entry.event_type == "config_seat_write_intent")
            .expect("the role change is witnessed");
        assert_eq!(intent.event_data["note"], "review duty is deliberate");
        assert_eq!(intent.event_data["previous_hestia_role"], serde_json::Value::Null);
        assert_eq!(intent.event_data["next_hestia_role"], "role:constellation:reviewer");
        assert_eq!(intent.event_data["role_changed"], true);
        assert!(intent.event_data["keys"].as_array().unwrap()
            .iter().any(|key| key == "HESTIA_ROLE"));
    }

    /// The note is STORED in the document and the editor opens with it, so re-sending it
    /// unchanged is the previous act's reason, not this one's (#1648 sweep finding 1).
    #[tokio::test]
    async fn a_role_change_needs_a_new_reason_not_the_stored_note() {
        let (_dir, state) = test_state().await;
        let put = |body: serde_json::Value| {
            let st = state.clone();
            async move {
                axum::response::IntoResponse::into_response(
                    super::config_put_seat(axum::extract::State(st), axum::Json(body)).await,
                ).status()
            }
        };
        let seat = |role: &str, note: &str| serde_json::json!({
            "plugin_id": "claude-code", "config": {"env": {"HESTIA_ROLE": role}, "note": note},
        });
        assert_eq!(put(seat("role:constellation:member", "initial setup")).await, StatusCode::OK);
        assert_eq!(put(seat("role:constellation:reviewer", "initial setup")).await, StatusCode::BAD_REQUEST,
                   "the stored note is not a reason for a new role change");
        assert_eq!(put(seat("role:constellation:reviewer", " initial setup ")).await, StatusCode::BAD_REQUEST,
                   "nor is the stored note with whitespace around it");
        assert_eq!(put(seat("role:constellation:reviewer", "review duty is deliberate")).await, StatusCode::OK);
        // a no-op role save may keep the stored note
        assert_eq!(put(seat("role:constellation:reviewer", "review duty is deliberate")).await, StatusCode::OK);
    }

    /// NOVA's ask on #1648: the gate and the receipt compare the role a seat RUNS AS. A shared
    /// HESTIA_ROLE wins over a seat's own (`seat_config::effective`), so a seat inheriting it, a
    /// seat dropping a shadowed override, and a shared change affecting every seat are each
    /// judged on effective authority.
    #[tokio::test]
    async fn the_role_gate_compares_effective_roles_under_a_shared_role() {
        let (_dir, state) = test_state().await;
        let put = |body: serde_json::Value| {
            let st = state.clone();
            async move {
                let resp = axum::response::IntoResponse::into_response(
                    super::config_put_seat(axum::extract::State(st), axum::Json(body)).await,
                );
                let status = resp.status();
                let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
                (status, serde_json::from_slice::<serde_json::Value>(&bytes).unwrap())
            }
        };
        let last_intent = |state: SharedState| async move {
            state.lock().await.recent_chain(16).into_iter()   // newest first
                .find(|entry| entry.event_type == "config_seat_write_intent")
                .map(|entry| entry.event_data).expect("a config write is witnessed")
        };
        // a seat override written BEFORE the shared set owned the key: it will be shadowed
        let (st, out) = put(serde_json::json!({"plugin_id": "claude-code",
            "config": {"env": {"HESTIA_ROLE": "role:constellation:reviewer"}, "note": "review duty"}})).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        // a shared role change affects every seat: it needs a reason
        let (st, out) = put(serde_json::json!({"plugin_id": "_shared",
            "config": {"env": {"HESTIA_ROLE": "role:constellation:member"}, "note": ""}})).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{out}");
        let (st, out) = put(serde_json::json!({"plugin_id": "_shared",
            "config": {"env": {"HESTIA_ROLE": "role:constellation:member"}, "note": "society floor"}})).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        let rec = last_intent(state.clone()).await;
        assert_eq!((rec["shared"].clone(), rec["previous_hestia_role"].clone(), rec["next_hestia_role"].clone(), rec["role_changed"].clone()),
                   (serde_json::json!(true), serde_json::Value::Null, serde_json::json!("role:constellation:member"), serde_json::json!(true)), "{rec}");
        // ...and the receipt names the seat whose EFFECTIVE role the shared write moved
        assert_eq!(rec["seat_role_transitions"], serde_json::json!([{"member": "claude-code",
            "previous_hestia_role": "role:constellation:reviewer",
            "next_hestia_role": "role:constellation:member"}]), "{rec}");
        // ...and a stale shared note is no reason for the next shared change
        let (st, out) = put(serde_json::json!({"plugin_id": "_shared",
            "config": {"env": {"HESTIA_ROLE": "role:constellation:witness"}, "note": "society floor"}})).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{out}");
        // a seat inheriting the shared role cannot restate it
        let (st, out) = put(serde_json::json!({"plugin_id": "kimi-code",
            "config": {"env": {"HESTIA_ROLE": "role:constellation:reviewer"}, "note": "want review"}})).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{out}");
        assert_eq!(out["shared_keys"], serde_json::json!(["HESTIA_ROLE"]), "{out}");
        // a seat with no role of its own inherits: its receipt names the effective role, unchanged
        let (st, out) = put(serde_json::json!({"plugin_id": "kimi-code",
            "config": {"env": {"HESTIA_HARNESS_HOME": "/h/kimi"}, "note": ""}})).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        let rec = last_intent(state.clone()).await;
        assert_eq!((rec["previous_hestia_role"].clone(), rec["next_hestia_role"].clone(), rec["role_changed"].clone(), rec["hestia_role_inherited"].clone()),
                   (serde_json::json!("role:constellation:member"), serde_json::json!("role:constellation:member"), serde_json::json!(false), serde_json::json!(true)), "{rec}");
        // dropping the shadowed override changes no authority (shared already won): no reason
        // is manufactured, and the receipt says the effective role did not move
        let (st, out) = put(serde_json::json!({"plugin_id": "claude-code",
            "config": {"env": {"HESTIA_HARNESS_HOME": "/h/claude"}, "note": ""}})).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        let rec = last_intent(state.clone()).await;
        assert_eq!((rec["previous_hestia_role"].clone(), rec["next_hestia_role"].clone(), rec["role_changed"].clone()),
                   (serde_json::json!("role:constellation:member"), serde_json::json!("role:constellation:member"), serde_json::json!(false)), "{rec}");
        // the shared set DROPPING its role moves every inheriting seat to no role: the receipt
        // names each one, not only `_shared`'s own transition
        let (st, out) = put(serde_json::json!({"plugin_id": "_shared",
            "config": {"env": {}, "note": "no society floor"}})).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        let rec = last_intent(state.clone()).await;
        assert_eq!(rec["seat_role_transitions"], serde_json::json!([
            {"member": "claude-code", "previous_hestia_role": "role:constellation:member", "next_hestia_role": null},
            {"member": "kimi-code", "previous_hestia_role": "role:constellation:member", "next_hestia_role": null},
        ]), "{rec}");
    }

    /// THE SHARED SET (dp, 2026-09-05). Written through the same door under the reserved id;
    /// inherited by every seat with shared winning; a seat that restates a shared key is refused
    /// at the door; a shared write re-renders every seat in the same act; the list names the
    /// shared keys and never a value; the projection header names the shared keys.
    #[tokio::test]
    async fn the_shared_set_is_inherited_by_every_seat_and_a_seat_may_not_restate_it() {
        use crate::server::seat_config as sc;
        let (dir, state) = test_state().await;
        let put = |body: serde_json::Value| {
            let st = state.clone();
            async move {
                let resp = axum::response::IntoResponse::into_response(
                    super::config_put_seat(axum::extract::State(st), axum::Json(body)).await,
                );
                let status = resp.status();
                let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
                (status, serde_json::from_slice::<serde_json::Value>(&bytes).unwrap())
            }
        };
        // two seats first, each carrying only its own facts
        for (m, role) in [("claude-code", "role:constellation:interactive-dev"), ("codex", "role:constellation:member")] {
            let (st, _) = put(serde_json::json!({"plugin_id": m, "config": {"env": {"HESTIA_ROLE": role, "HESTIA_PLUGIN_ID": m}, "note": "test role assignment"}})).await;
            assert_eq!(st, StatusCode::OK);
        }
        // the shared set: society facts, and a token-shaped value that must never reach the chain
        let (st, out) = put(serde_json::json!({"plugin_id": "_shared", "config": {
            "env": {"HESTIA_HOME": "/h", "HESTIA_WORKSPACE": "/w/ai", "HESTIA_SHARED_TOKEN": "shared-secret-value"},
            "note": "society"}})).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        assert_eq!(out["shared"], true);
        assert!(out["artifact"].is_null(), "the shared set renders no artifact of its own: {out}");
        let statuses: Vec<&str> = out["verdict"].as_array().unwrap().iter().map(|v| v["status"].as_str().unwrap()).collect();
        assert_eq!(statuses.len(), 2, "a shared write re-renders EVERY seat in the same act: {out}");
        assert!(statuses.iter().all(|s| *s == "verified"), "author pass: render then verify: {out}");

        // every seat's projection now carries the shared keys, names them, and its own keys survive
        for m in ["claude-code", "codex"] {
            let rendered = std::fs::read_to_string(sc::render_path(dir.path(), m)).unwrap();
            assert!(rendered.contains("HESTIA_HOME=/h\n") && rendered.contains("HESTIA_WORKSPACE=/w/ai\n"), "shared lines are plain: {rendered}");
            let token = sc::seat_token(m);
            assert!(rendered.contains(&format!("{token}__HESTIA_PLUGIN_ID={m}\n")), "own lines carry the seat token: {rendered}");
            assert!(rendered.contains("# shared: HESTIA_HOME HESTIA_SHARED_TOKEN HESTIA_WORKSPACE\n"), "{rendered}");
        }

        // a seat may not restate a shared key
        let (st, out) = put(serde_json::json!({"plugin_id": "codex", "config": {"env": {"HESTIA_WORKSPACE": "/w/mine", "HESTIA_PLUGIN_ID": "codex"}, "note": ""}})).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{out}");
        assert!(out["error"].as_str().unwrap().contains("belong to the shared set"), "{out}");

        // the list names the shared keys apart from each seat's own, and carries no value
        let resp = axum::response::IntoResponse::into_response(
            super::config_list_seats(axum::extract::State(state.clone())).await,
        );
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(!text.contains("shared-secret-value") && !text.contains("/w/ai"), "a VALUE leaked into the list: {text}");
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["shared"]["configured"], true);
        assert_eq!(v["shared"]["keys"].as_array().unwrap().len(), 3);
        let codex = v["seats"].as_array().unwrap().iter().find(|s| s["member"] == "codex").unwrap();
        assert_eq!(codex["keys"].as_array().unwrap().len(), 2, "own keys only: {codex}");
        assert_eq!(codex["inherited"].as_array().unwrap().len(), 3, "{codex}");
        assert_eq!(codex["verdict"]["status"], "verified");
        assert!(v["seats"].as_array().unwrap().iter().all(|s| s["member"] != "_shared"), "_shared is not a seat: {text}");

        // inspecting _shared reveals its values (witnessed); inspecting a seat shows own + effective
        let resp = axum::response::IntoResponse::into_response(
            super::config_get_seat(axum::extract::State(state.clone()), None, axum::extract::Path("_shared".to_string())).await,
        );
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["config"]["env"]["HESTIA_SHARED_TOKEN"], "shared-secret-value");
        let resp = axum::response::IntoResponse::into_response(
            super::config_get_seat(axum::extract::State(state.clone()), None, axum::extract::Path("codex".to_string())).await,
        );
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(v["config"]["env"].get("HESTIA_HOME").is_none(), "own config carries no shared key: {v}");
        assert_eq!(v["effective"]["HESTIA_HOME"], "/h", "the effective set carries it: {v}");
        assert_eq!(v["effective"]["HESTIA_PLUGIN_ID"], "codex");

        // and the chain: no value, ever; the shared write is marked as such
        let s = state.lock().await;
        for e in s.chain_store.read_recent(40).unwrap() {
            let blob = serde_json::to_string(&e.event_data).unwrap();
            assert!(!blob.contains("shared-secret-value"), "a VALUE reached the chain in {}: {blob}", e.event_type);
            if e.event_type == "config_seat_written" && e.event_data["member"] == "_shared" {
                assert_eq!(e.event_data["shared"], true);
            }
        }
        // AUTHOR PASS: no seat write opened an integrity finding. Before this, every first
        // write opened `config_integrity_finding{missing}` for a document rendered in the same act.
        let findings = s.chain_store.read_recent(40).unwrap().iter()
            .filter(|e| e.event_type == "config_integrity_finding" || e.event_type == "config_miswire").count();
        assert_eq!(findings, 0, "an authority change was witnessed as drift");
    }

    /// The INSPECT reveals the authoritative values, reports the projection verdict, and
    /// witnesses the LOOK by member and keys — never by value. A hand edit of the artifact
    /// between the write and the inspect is reported as a miswire by the inspect WITHOUT
    /// being repaired: a read is not the drift detector, the worker is.
    #[tokio::test]
    async fn the_seat_config_inspect_reveals_values_and_witnesses_keys_only() {
        use crate::server::seat_config as sc;
        let (dir, state) = test_state().await;
        let body = serde_json::json!({
            "plugin_id": "kimi-code",
            "config": {"env": {"HESTIA_WORKSPACE": "/w/ai", "HESTIA_TOKEN": "inspect-shows-this"}, "note": "n"},
        });
        let put = axum::response::IntoResponse::into_response(
            super::config_put_seat(axum::extract::State(state.clone()), axum::Json(body)).await,
        );
        assert_eq!(put.status(), StatusCode::OK);
        let artifact = sc::render_path(dir.path(), "kimi-code");
        std::fs::write(&artifact, "HESTIA_WORKSPACE=/somewhere/else\n").unwrap();
        let tampered = std::fs::read_to_string(&artifact).unwrap();

        // The witness the middleware would have inserted: a composed session's provenance plus
        // the hash of the gate row that admitted this request.
        let witness = crate::server::operator_auth::GateWitness {
            operator: None,
            provenance: Some(crate::server::operator_auth::OperatorProvenance {
                actor: "lct:web4:actor:app".into(),
                principal: "lct:web4:operator:dp".into(),
                via_device: "lct:web4:device:cbp".into(),
                office: "operator".into(),
                authority: "session-ref-42".into(),
            }),
            gate_entry_hash: Some("gate-row-hash-for-this-request".into()),
        };
        let resp = axum::response::IntoResponse::into_response(
            super::config_get_seat(
                axum::extract::State(state.clone()),
                Some(axum::Extension(witness)),
                axum::extract::Path("kimi-code".to_string()),
            )
            .await,
        );
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["config"]["env"]["HESTIA_TOKEN"], "inspect-shows-this");
        assert_eq!(v["config"]["env"]["HESTIA_WORKSPACE"], "/w/ai");
        assert_eq!(v["summary"]["verdict"]["status"], "miswired", "{v}");
        assert_eq!(
            std::fs::read_to_string(&artifact).unwrap(),
            tampered,
            "a GET must not repair the artifact; that is the worker's act, witnessed as such"
        );

        let s = state.lock().await;
        let rows = s.chain_store.read_recent(20).unwrap();
        let looked: Vec<_> = rows.iter().filter(|e| e.event_type == "config_seat_inspected").collect();
        assert_eq!(looked.len(), 1, "one inspect, one row");
        let row = &looked[0].event_data;
        let blob = serde_json::to_string(row).unwrap();
        assert!(blob.contains("HESTIA_TOKEN") && blob.contains("kimi-code"), "{blob}");
        assert!(!blob.contains("inspect-shows-this") && !blob.contains("/w/ai"), "a VALUE reached the chain: {blob}");
        // THE ROW NAMES ITS AUTHORIZATION — the pointer and the composed provenance, on the act
        // row itself, not in a neighbour. `decided_by: operator` is gone: a generic claim
        // beside a proof is the defect, not a summary of it.
        assert_eq!(row["authorized_by_gate"], "gate-row-hash-for-this-request", "{blob}");
        assert_eq!(row["principal"], "lct:web4:operator:dp", "{blob}");
        assert_eq!(row["actor"], "lct:web4:actor:app", "{blob}");
        assert_eq!(row["authority"], "session-ref-42", "{blob}");
        assert_eq!(row["act"], "GET /api/config/seat/kimi-code", "{blob}");
        assert!(row.get("decided_by").is_none(), "the generic claim must not survive beside the proof: {blob}");
        // The handler locks the state; holding this guard across the next calls deadlocks the
        // test (it did: the first run hung here for 42 minutes at 3% CPU).
        drop(s);

        // CONTROL: no witness (a route reached without the gate, or a dev-override) writes NO
        // authorization field — absent, not null and not empty, so a reader can tell
        // "unauthorized path" from "unrecorded" (PIN 1 of policy_edit_names_its_authorization).
        let resp = axum::response::IntoResponse::into_response(
            super::config_get_seat(
                axum::extract::State(state.clone()),
                None,
                axum::extract::Path("kimi-code".to_string()),
            )
            .await,
        );
        assert_eq!(resp.status(), StatusCode::OK);
        {
            let s = state.lock().await;
            let rows = s.chain_store.read_recent(20).unwrap();
            let bare = rows.iter().filter(|e| e.event_type == "config_seat_inspected").next()
                .expect("the unwitnessed inspect still writes its row");
            assert!(bare.event_data.get("authorized_by_gate").is_none(), "{}", bare.event_data);
            assert!(bare.event_data.get("principal").is_none(), "{}", bare.event_data);
        }

        // An unknown seat is a 404 with the summary, and reveals nothing.
        let resp = axum::response::IntoResponse::into_response(
            super::config_get_seat(
                axum::extract::State(state.clone()),
                None,
                axum::extract::Path("nobody".to_string()),
            )
            .await,
        );
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        for bad in ["../escape", "a/b", ".hidden"] {
            let resp = axum::response::IntoResponse::into_response(
                super::config_get_seat(
                    axum::extract::State(state.clone()),
                    None,
                    axum::extract::Path(bad.to_string()),
                )
                .await,
            );
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{bad:?}");
        }
    }

    /// Codex review of #1265 (P2): `/api/debug/locks` exists to show who holds the state lock
    /// DURING a stall, so its authorization must not queue on that lock. Through the real
    /// served router and middleware: with another task holding the state lock, an operator
    /// session gets the report, and a request without one is still refused — both promptly.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_lock_report_answers_while_the_state_lock_is_held() {
        std::env::remove_var("HESTIA_OPERATOR_DEV_TOKEN");
        let (_dir, state) = test_state().await;
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let bind = format!("127.0.0.1:{port}");
        let served = state.clone();
        let _server = tokio::spawn(async move {
            let _ = super::serve_with_callback(served, &bind, None).await;
        });
        let base = format!("http://127.0.0.1:{port}");
        let client = reqwest::Client::new();
        // The server binds only after `bootstrap_operator_if_genesis` mints the first operator
        // on this fresh vault, and that vault write measured 4.5 s in a debug build on CBP
        // (unoptimized argon2). A 5 s budget passed locally with tries to spare (45-48 of 50)
        // and failed on every CI run of #1265-#1268; the budget is an upper bound, not a delay.
        let mut up = false;
        for _ in 0..600 {
            if client.get(format!("{base}/api/debug/locks")).send().await.is_ok() {
                up = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(up, "the test server never came up on {base}");

        let kp = web4_core::crypto::KeyPair::generate();
        let lct_id = web4_core::lct::derive_lct_id(&kp.verifying_key());
        {
            let mut s = state.lock().await;
            let mut policy = s.vault.policy().clone();
            policy.operator_access.push(crate::vault::OperatorIdentity {
                lct_id: lct_id.clone(),
                public_key_hex: hex::encode(kp.public_key_bytes()),
                label: "test operator".into(),
            });
            s.vault.set_policy(policy).unwrap();
            s.reload_policy();
        }
        let ch: serde_json::Value = client
            .post(format!("{base}/api/operator/challenge"))
            .send().await.unwrap().json().await.unwrap();
        let challenge = ch["challenge"].as_str().expect("a challenge").to_string();
        let sess: serde_json::Value = client
            .post(format!("{base}/api/operator/session"))
            .json(&serde_json::json!({
                "lct_id": lct_id,
                "challenge": challenge,
                "signature": kp.sign(challenge.as_bytes()).to_hex(),
            }))
            .send().await.unwrap().json().await.unwrap();
        let token = sess["token"].as_str().expect(&format!("a session token: {sess}")).to_string();

        // The stall: some other request holds the state lock and does not let go.
        let (held_tx, held_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let holder_state = state.clone();
        let holder = tokio::spawn(async move {
            let _g = holder_state.lock().await;
            let _ = held_tx.send(());
            let _ = release_rx.await;
        });
        held_rx.await.unwrap();

        let budget = std::time::Duration::from_secs(3);
        let authed = tokio::time::timeout(
            budget,
            client.get(format!("{base}/api/debug/locks")).bearer_auth(&token).send(),
        )
        .await;
        let anonymous = tokio::time::timeout(
            budget,
            client.get(format!("{base}/api/debug/locks")).send(),
        )
        .await;
        let wrong = tokio::time::timeout(
            budget,
            client.get(format!("{base}/api/debug/locks")).bearer_auth("not-a-session").send(),
        )
        .await;
        let _ = release_tx.send(());
        holder.await.unwrap();

        let authed = authed.expect("the lock report queued behind the state lock it reports on").unwrap();
        assert_eq!(authed.status(), reqwest::StatusCode::OK);
        let report: serde_json::Value = authed.json().await.unwrap();
        assert!(report.get("sections").is_some(), "{report}");
        let anonymous = anonymous.expect("a refusal queued behind the state lock").unwrap();
        assert_eq!(anonymous.status(), reqwest::StatusCode::UNAUTHORIZED, "no session, no report");
        let wrong = wrong.expect("a refusal queued behind the state lock").unwrap();
        assert_eq!(wrong.status(), reqwest::StatusCode::UNAUTHORIZED, "a wrong bearer is the same as none");
    }

    /// THE NEGATIVE ARM #944 REQUIRES: an unauthenticated HTTP client obtains no value from
    /// either GET. Run against the real served router — the middleware is the thing under
    /// test, and a handler-level test cannot see it. No dev-override token in this process.
    #[tokio::test]
    async fn unauthenticated_http_cannot_read_seat_config_values() {
        std::env::remove_var("HESTIA_OPERATOR_DEV_TOKEN");
        let (_dir, state) = test_state().await;
        {
            let body = serde_json::json!({
                "plugin_id": "codex",
                "config": {"env": {"HESTIA_TOKEN": "never-over-plain-http"}, "note": ""},
            });
            let put = axum::response::IntoResponse::into_response(
                super::config_put_seat(axum::extract::State(state.clone()), axum::Json(body)).await,
            );
            assert_eq!(put.status(), StatusCode::OK);
        }
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let bind = format!("127.0.0.1:{port}");
        let served = state.clone();
        let server = tokio::spawn(async move {
            let _ = super::serve_with_callback(served, &bind, None).await;
        });
        let base = format!("http://127.0.0.1:{port}");
        let client = reqwest::Client::new();
        // The server binds only after `bootstrap_operator_if_genesis` mints the first operator
        // on this fresh vault, and that vault write measured 4.5 s in a debug build on CBP
        // (unoptimized argon2). A 5 s budget passed locally with tries to spare (45-48 of 50)
        // and failed on every CI run of #1265-#1268; the budget is an upper bound, not a delay.
        let mut up = false;
        for _ in 0..600 {
            if client.get(format!("{base}/api/config/seat")).send().await.is_ok() {
                up = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(up, "the test server never came up on {base}");

        for path in ["/api/config/seat", "/api/config/seat/codex"] {
            let resp = client.get(format!("{base}{path}")).send().await.unwrap();
            let status = resp.status();
            let text = resp.text().await.unwrap();
            assert_eq!(status, reqwest::StatusCode::UNAUTHORIZED, "{path}: {text}");
            assert!(!text.contains("never-over-plain-http"), "{path} leaked a value: {text}");
            assert!(!text.contains("HESTIA_TOKEN"), "{path} leaked a key without a session: {text}");
        }
        // A wrong bearer is the same as none.
        let resp = client
            .get(format!("{base}/api/config/seat/codex"))
            .bearer_auth("not-a-session")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::UNAUTHORIZED);

        // THE POSITIVE HALF OF THE SAME ARM, through the real middleware: an operator whose key
        // is in the law signs a challenge, opens a session, and inspects. The chain row for
        // that inspect must NAME the `operator_gate` row that admitted it — by hash, on the
        // row itself — and that gate row must be the one for this very request. Values still
        // never reach the chain.
        let kp = web4_core::crypto::KeyPair::generate();
        let lct_id = web4_core::lct::derive_lct_id(&kp.verifying_key());
        {
            let mut s = state.lock().await;
            let mut policy = s.vault.policy().clone();
            policy.operator_access.push(crate::vault::OperatorIdentity {
                lct_id: lct_id.clone(),
                public_key_hex: hex::encode(kp.public_key_bytes()),
                label: "test operator".into(),
            });
            s.vault.set_policy(policy).unwrap();
            s.reload_policy();
        }
        let ch: serde_json::Value = client
            .post(format!("{base}/api/operator/challenge"))
            .send().await.unwrap().json().await.unwrap();
        let challenge = ch["challenge"].as_str().expect("a challenge").to_string();
        let sess: serde_json::Value = client
            .post(format!("{base}/api/operator/session"))
            .json(&serde_json::json!({
                "lct_id": lct_id,
                "challenge": challenge,
                "signature": kp.sign(challenge.as_bytes()).to_hex(),
            }))
            .send().await.unwrap().json().await.unwrap();
        let token = sess["token"].as_str().expect(&format!("a session token: {sess}")).to_string();

        let resp = client
            .get(format!("{base}/api/config/seat/codex"))
            .bearer_auth(&token)
            .send().await.unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["config"]["env"]["HESTIA_TOKEN"], "never-over-plain-http", "the session DOES see the value");

        let s = state.lock().await;
        let rows = s.chain_store.read_recent(50).unwrap();
        let inspected = rows.iter().filter(|e| e.event_type == "config_seat_inspected").next()
            .expect("the inspect wrote its row");
        let pointer = inspected.event_data["authorized_by_gate"].as_str()
            .expect(&format!("the inspect row must name the gate row that admitted it: {}", inspected.event_data))
            .to_string();
        let gate_row = rows.iter().find(|e| e.hash == pointer)
            .expect(&format!("authorized_by_gate {pointer} must resolve to a chain row"));
        assert_eq!(gate_row.event_type, "operator_gate", "{}", gate_row.event_data);
        let gate_blob = serde_json::to_string(&gate_row.event_data).unwrap();
        assert!(gate_blob.contains("GET /api/config/seat/codex"), "the gate row is for THIS request: {gate_blob}");
        assert!(gate_blob.contains(&lct_id), "the gate row names the operator who signed: {gate_blob}");
        for e in &rows {
            let blob = serde_json::to_string(&e.event_data).unwrap();
            assert!(!blob.contains("never-over-plain-http"), "a VALUE reached the chain in {}: {blob}", e.event_type);
        }
        drop(s);
        server.abort();
    }

    /// Minting site B (#459): the operator's scope decision tells the REQUESTER.
    #[tokio::test]
    async fn a_scope_decision_reports_its_disposition_to_the_requester() {
        let (_dir, state) = test_state().await;
        let now = crate::server::gate_escalation::now_secs();
        {
            let mut s = state.lock().await;
            s.scope_requests.insert(
                "scope-test459b".into(),
                crate::server::state::ScopeRequest {
                    id: "scope-test459b".into(),
                    plugin_id: "kimi-code".into(),
                    role: String::new(),
                    path: "/x/y.md".into(),
                    reason: "needed for the task at hand".into(),
                    requested_at: now,
                    expires_at: now + 3600,
                    granted: None,
                    decided_by: None,
                    decided_at: None,
                    decision_reason: None,
                    recursive: false,
                    revoked: None, ext: Default::default(),
                },
            );
        }
        let resp = scope_decide(
            State(state.clone()),
            Json(serde_json::json!({
                "request_id": "scope-test459b", "granted": true, "reason": "yes, that file",
            })),
        )
        .await
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK, "the decision itself must land");

        let s = state.lock().await;
        // Revised #480 doctrine: the ruling IS the witness — no
        // `member_notice_disposition` entry, and the notice row anchors to the
        // scope_granted entry's hash.
        assert!(
            !s.recent_chain(20)
                .iter()
                .any(|e| e.event_type == "member_notice_disposition"),
            "the struck pre-enqueue witness must stay struck"
        );
        let ruling = s
            .recent_chain(20)
            .into_iter()
            .find(|e| e.event_type == "scope_granted")
            .expect("the decision itself must be witnessed");
        assert_eq!(
            ruling.event_data.get("request_id").and_then(|v| v.as_str()),
            Some("scope-test459b")
        );

        let mail = s.inbox_store.drain_member("kimi-code").unwrap();
        let note = mail
            .iter()
            .find(|n| n.kind == "disposition")
            .expect("the requester must learn its ask was decided: {mail:?}");
        assert_eq!(note.from_plugin, "hestia");
        assert_eq!(note.pointer_uri.as_deref(), Some("hestia://scope/scope-test459b"));
        assert_eq!(
            note.chain_hash, ruling.hash,
            "the obligation anchors to the terminal ruling, not to a notice-side entry"
        );
    }

    /// Minting site C, the operator channel (#459): deciding an escalation tells
    /// the ASKER. Same return edge as the peer-ruling path, minted here because
    /// this surface decides 207 of 210 rulings and the store layer has no inbox.
    #[tokio::test]
    async fn an_operator_escalation_decision_reports_its_disposition_to_the_asker() {
        let (_dir, state) = test_state().await;
        let esc_id = {
            let mut s = state.lock().await;
            let now = crate::server::gate_escalation::now_secs();
            s.gate_escalations
                .open("kimi-code", "", "policy_edit", "policy.json", Some("policy_edit -> policy.json"), None, None, now, 3600)
                .unwrap()
                .id
        };
        let resp = operator_gate_escalation(
            State(state.clone()),
            Json(GateEscalationDecision {
                id: esc_id.clone(),
                approve: true,
                reason: Some("reviewed the diff".into()),
            }),
        )
        .await
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK, "the decision itself must land");

        let s = state.lock().await;
        let mail = s.inbox_store.drain_member("kimi-code").unwrap();
        let note = mail
            .iter()
            .find(|n| n.kind == "disposition")
            .expect("the asker must learn its escalation was decided: {mail:?}");
        assert_eq!(note.from_plugin, "hestia");
        assert_eq!(
            note.pointer_uri.as_deref(),
            Some(format!("hestia://escalation/{esc_id}#decided")).as_deref()
        );
    }

    /// Revised #480 review, defect 2, on the channel that decides 207 of 210
    /// rulings: a failed witness append rolls the decision BACK — the operator
    /// gets a 500, the escalation stays Pending, and nothing was authorised.
    #[tokio::test]
    async fn an_unwitnessed_operator_decision_is_rolled_back() {
        let (dir, state) = test_state().await;
        let esc_id = {
            let mut s = state.lock().await;
            let now = crate::server::gate_escalation::now_secs();
            s.gate_escalations
                .open("kimi-code", "", "policy_edit", "policy.json", Some("policy_edit -> policy.json"), None, None, now, 3600)
                .unwrap()
                .id
        };
        let decision = GateEscalationDecision {
            id: esc_id.clone(),
            approve: true,
            reason: Some("reviewed the diff".into()),
        };

        // RESERVED lock on witness.db: reads proceed, writes fail BUSY.
        let key = crate::storage::storage_key(dir.path(), "p").unwrap();
        let blocker = rusqlite::Connection::open(dir.path().join("witness.db")).unwrap();
        blocker.pragma_update(None, "key", hex::encode(key)).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();

        let resp = operator_gate_escalation(State(state.clone()), Json(decision))
            .await
            .into_response();
        assert_eq!(
            resp.status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "an unwitnessed ruling is an error, not a null-hash success"
        );
        {
            let s = state.lock().await;
            let now = crate::server::gate_escalation::now_secs();
            assert_eq!(
                s.gate_escalations.status_of(&esc_id, now),
                crate::server::gate_escalation::Status::Pending,
                "the decision was rolled back — finality requires its witness"
            );
        }
        blocker.execute_batch("COMMIT").unwrap();

        let decision = GateEscalationDecision {
            id: esc_id.clone(),
            approve: true,
            reason: Some("reviewed the diff".into()),
        };
        let resp = operator_gate_escalation(State(state.clone()), Json(decision))
            .await
            .into_response();
        assert_eq!(resp.status(), StatusCode::OK, "the retry rules cleanly");
    }

    /// Revised #480 review, blocker 3: the standing grant's SUCCESS witness is
    /// part of finality. If the terminal `scope_granted` append fails after the
    /// commit landed, the grant is rolled back (live store AND vault), the
    /// operator gets an error, and the request stays pending. Failure injected
    /// by a trigger that fails only the success insert (the intent names no
    /// `intent` key; the success entry does).
    fn live_req(id: &str, path: &str, now: u64) -> crate::server::state::ScopeRequest {
        crate::server::state::ScopeRequest {
            id: id.into(),
            plugin_id: "kimi-code".into(),
            role: String::new(),
            path: path.into(),
            reason: "the member's stated need".into(),
            requested_at: now,
            expires_at: now + 3600,
            granted: Some(true),
            decided_by: Some("operator".into()),
            decided_at: Some(now),
            decision_reason: Some("watched it used well".into()),
            recursive: false,
            revoked: None, ext: Default::default(),
        }
    }

    /// dp, 2026-09-15: "i want to be able to revoke a live grant, right now i can only revoke
    /// standing ones". The live grant stops granting everywhere (the gate's question, the
    /// member's live list, the dashboard), the row reads `revoked` rather than vanishing, the
    /// revocation is witnessed first, and the member is told through its disposition channel.
    #[tokio::test]
    async fn an_operator_revokes_a_live_grant_and_the_member_is_told() {
        let (_dir, state) = test_state().await;
        let now = crate::server::gate_escalation::now_secs();
        {
            let mut s = state.lock().await;
            s.scope_requests.insert("scope-live-r".into(), live_req("scope-live-r", "/var/log/x.log", now));
            assert!(s.has_scope_grant("kimi-code", "/var/log/x.log"), "setup: the live grant is in force");
        }
        let resp = scope_live_revoke(State(state.clone()), None, Json(serde_json::json!({
            "request_id": "scope-live-r", "reason": "that file does not exist; nothing to diagnose"})))
            .await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let out: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(out["standing_grant_still_covers_path"], false);

        let s = state.lock().await;
        assert!(!s.has_scope_grant("kimi-code", "/var/log/x.log"), "a revoked grant grants nothing");
        assert!(s.live_scope_grants("kimi-code").is_empty(), "and is not listed as live");
        let r = &s.scope_requests["scope-live-r"];
        assert_eq!(r.status(now), "revoked", "the row says what happened to it");
        assert_eq!(r.revoked.as_ref().unwrap().reason, "that file does not exist; nothing to diagnose");
        assert!(!s.dashboard_snapshot(20).scope_grants.iter().any(|g| g["request_id"] == "scope-live-r"));
        let w = s.recent_chain(10).into_iter().find(|e| e.event_type == "scope_revoked").expect("witnessed");
        assert_eq!(w.event_data["request_id"], "scope-live-r");
        assert_eq!(w.hash, out["witnessEntryHash"].as_str().unwrap());
        let mail = s.inbox_store.drain_member("kimi-code").unwrap();
        let note = mail.iter().find(|n| n.kind == "disposition").expect("the member is told");
        assert_eq!(note.pointer_uri.as_deref(), Some("hestia://scope/scope-live-r#revoked"));
        drop(s);

        let again = scope_live_revoke(State(state.clone()), None, Json(serde_json::json!({"request_id": "scope-live-r"})))
            .await.into_response();
        assert_eq!(again.status(), StatusCode::CONFLICT, "a revoked grant is not revoked twice");
        let none = scope_live_revoke(State(state.clone()), None, Json(serde_json::json!({"request_id": "scope-nope"})))
            .await.into_response();
        assert_eq!(none.status(), StatusCode::NOT_FOUND);
    }

    /// GPT review of #1035, point 1: the revocation must name the session that was actually
    /// admitted, not a constant. The gate's `GateWitness` carries the composed provenance and
    /// the hash of the gate row that admitted this call; both land on the act, and the stored
    /// `revoked.by` is the principal rather than the office literal.
    #[tokio::test]
    async fn a_revocation_names_the_session_that_was_admitted() {
        let (_dir, state) = test_state().await;
        let now = crate::server::gate_escalation::now_secs();
        {
            let mut s = state.lock().await;
            s.scope_requests.insert("scope-prov".into(), live_req("scope-prov", "/x/p.md", now));
        }
        let witness = crate::server::operator_auth::GateWitness {
            operator: None,
            provenance: Some(crate::server::operator_auth::OperatorProvenance {
                actor: "lct:web4:harness".into(),
                principal: "lct:web4:dp".into(),
                via_device: "lct:web4:device".into(),
                office: "sovereign".into(),
                authority: "operator-session:nonce-7".into(),
            }),
            gate_entry_hash: Some("gate-row-hash".into()),
        };
        let resp = scope_live_revoke(State(state.clone()), Some(axum::Extension(witness)),
            Json(serde_json::json!({"request_id": "scope-prov", "reason": "no longer needed"})))
            .await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let s = state.lock().await;
        let e = s.recent_chain(10).into_iter().find(|e| e.event_type == "scope_revoked").unwrap();
        assert_eq!(e.event_data["principal"], "lct:web4:dp");
        assert_eq!(e.event_data["actor"], "lct:web4:harness");
        assert_eq!(e.event_data["office"], "sovereign");
        assert_eq!(e.event_data["authority"], "operator-session:nonce-7");
        assert_eq!(s.scope_requests["scope-prov"].revoked.as_ref().unwrap().by, "lct:web4:dp",
                   "the stored revoker is the principal, not the office literal");
    }

    #[tokio::test]
    async fn codex_review_direct_browser_revocation_names_authenticated_operator() {
        let (_dir, state) = test_state().await;
        let now = crate::server::gate_escalation::now_secs();
        let operator = "lct:web4:review-operator";
        let token = {
            let mut s = state.lock().await;
            let mut law = s.vault.policy().clone();
            law.operator_access.push(crate::vault::OperatorIdentity {
                lct_id: operator.into(), public_key_hex: "00".repeat(32),
                label: "review fixture".into(),
            });
            s.vault.set_policy(law).unwrap();
            s.reload_policy();
            s.scope_requests.insert("scope-review-browser".into(),
                live_req("scope-review-browser", "/review/example.txt", now));
            // Exact session-store path used after successful direct browser authentication.
            let token = s.operator_sessions.open(operator.to_string(), now);
            assert_eq!(s.operator_sessions.operator(&token, now, 3600), Some(operator));
            assert!(s.operator_sessions.provenance(&token, now, 3600).is_none());
            token
        };
        let app = axum::Router::new()
            .route("/api/scope/revoke", axum::routing::post(scope_live_revoke))
            .route_layer(axum::middleware::from_fn_with_state(state.clone(), operator_gate))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let resp = reqwest::Client::new().post(format!("http://{addr}/api/scope/revoke"))
            .bearer_auth(token)
            .json(&serde_json::json!({"request_id": "scope-review-browser", "reason": "done"}))
            .send().await.unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        server.abort();
        let s = state.lock().await;
        let rows = s.recent_chain(10);
        let act = rows.iter().find(|e| e.event_type == "scope_revoked").unwrap();
        let gate = rows.iter().find(|e| e.event_type == "operator_gate").unwrap();
        assert_eq!(act.event_data["authorized_by_gate"], gate.hash);
        assert_eq!(s.scope_requests["scope-review-browser"].revoked.as_ref().unwrap().by,
            operator, "the admitted direct operator must survive the middleware boundary");
    }

    /// GPT review of #1035, point 3: delivery cannot race the revocation into an ambiguous
    /// state. The tightening and its witness land first; the notice is an obligation derived
    /// from the chain, so a failed ensure leaves "revoked, witnessed, not yet told" — never
    /// "told but not revoked" — and the projector completes it from the same entry.
    #[tokio::test]
    async fn a_failed_disposition_leaves_the_revocation_applied_and_recoverable() {
        let (dir, state) = test_state().await;
        let now = crate::server::gate_escalation::now_secs();
        {
            let mut s = state.lock().await;
            s.scope_requests.insert("scope-race".into(), live_req("scope-race", "/x/race.md", now));
        }
        let key = crate::storage::storage_key(dir.path(), "p").unwrap();
        let conn = rusqlite::Connection::open(dir.path().join("inbox.db")).unwrap();
        conn.pragma_update(None, "key", hex::encode(key)).unwrap();
        conn.execute_batch("CREATE TRIGGER no_disp BEFORE INSERT ON member_notices
             WHEN NEW.kind = 'disposition' BEGIN SELECT RAISE(FAIL, 'injected'); END;").unwrap();
        let resp = scope_live_revoke(State(state.clone()), None,
            Json(serde_json::json!({"request_id": "scope-race", "reason": "x"}))).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK, "the tightening still lands");
        {
            let s = state.lock().await;
            assert!(!s.has_scope_grant("kimi-code", "/x/race.md"), "revoked despite the failed notice");
            assert!(s.recent_chain(10).iter().any(|e| e.event_type == "scope_revoked"));
            assert!(s.inbox_store.drain_member("kimi-code").unwrap().is_empty(), "nothing delivered yet");
        }
        conn.execute_batch("DROP TRIGGER no_disp").unwrap();
        let s = state.lock().await;
        let out = super::super::handler::project_dispositions(&s.chain_store, &s.inbox_store).unwrap();
        assert!(out.projected >= 1, "the projector derives the obligation from the chain: {out:?}");
        let mail = s.inbox_store.drain_member("kimi-code").unwrap();
        assert!(mail.iter().any(|n| n.pointer_uri.as_deref() == Some("hestia://scope/scope-race#revoked")),
                "the member is told on the retry: {mail:?}");
    }

    /// ORDER: a revocation whose witness cannot be written is not applied.
    #[tokio::test]
    async fn an_unwitnessed_live_revoke_changes_nothing() {
        let (dir, state) = test_state().await;
        let now = crate::server::gate_escalation::now_secs();
        {
            let mut s = state.lock().await;
            s.scope_requests.insert("scope-live-w".into(), live_req("scope-live-w", "/x/w.md", now));
        }
        let key = crate::storage::storage_key(dir.path(), "p").unwrap();
        let conn = rusqlite::Connection::open(dir.path().join("witness.db")).unwrap();
        conn.pragma_update(None, "key", hex::encode(key)).unwrap();
        conn.execute_batch("CREATE TRIGGER no_revoke BEFORE INSERT ON chain_entries
             WHEN NEW.event_type = 'scope_revoked' BEGIN SELECT RAISE(FAIL, 'injected'); END;").unwrap();
        let resp = scope_live_revoke(State(state.clone()), None, Json(serde_json::json!({"request_id": "scope-live-w"})))
            .await.into_response();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let s = state.lock().await;
        assert!(s.has_scope_grant("kimi-code", "/x/w.md"), "still in force: nothing was recorded");
        assert!(s.scope_requests["scope-live-w"].revoked.is_none());
    }

    /// A standing grant over the same path is a separate authority: revoking the live grant
    /// does not touch it, and the operator is told it still covers the path.
    #[tokio::test]
    async fn revoking_a_live_grant_names_a_standing_grant_that_still_covers_it() {
        let (_dir, state) = test_state().await;
        let now = crate::server::gate_escalation::now_secs();
        // A standing grant decided on its own, and a separate live grant on the same path. (Built
        // directly: since #1400 "make standing" retires the live grant it promotes, so a promote
        // no longer leaves a live grant in force beside its standing copy.)
        {
            let mut s = state.lock().await;
            s.scope_requests.insert("scope-live-s".into(), live_req("scope-live-s", "/x/tree", now));
            s.commit_standing_scope(|st| st.add(crate::server::standing_scope::StandingGrant {
                member: "kimi-code".into(), path: "/x/tree".into(), granted_at: now,
                granted_by: "operator".into(), reason: "a separate standing grant".into(),
                expires_at: None, request_id: None, recursive: false,
                modes: crate::server::grant_modes::Modes::ALL,
            })).unwrap();
        }
        let resp = scope_live_revoke(State(state.clone()), None, Json(serde_json::json!({"request_id": "scope-live-s"})))
            .await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let out: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(out["standing_grant_still_covers_path"], true, "{out}");
        let s = state.lock().await;
        assert!(s.standing_scope.has_live("kimi-code", "/x/tree", now), "the standing grant is untouched");
    }

    /// dp's "make standing" button (2026-09-08). A live grant — memory-only, dies with the
    /// daemon — becomes a durable one, carrying its provenance: the request id and the
    /// member's stated need travel into the standing row. Witnessed intent -> commit ->
    /// witnessed success, like a standing decide.
    #[tokio::test]
    async fn promote_makes_a_live_grant_standing_with_its_provenance() {
        let (_dir, state) = test_state().await;
        let now = crate::server::gate_escalation::now_secs();
        {
            let mut s = state.lock().await;
            s.scope_requests.insert("scope-live-1".into(), live_req("scope-live-1", "/x/tree", now));
        }
        // nothing to promote for a path with no live grant
        let resp = scope_standing_promote(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "kimi-code", "path": "/x/other"}))).await.into_response();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);

        let resp = scope_standing_promote(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "kimi-code", "path": "/x/tree"}))).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK, "a live grant promotes");
        let s = state.lock().await;
        let g = s.standing_scope.grants.iter()
            .find(|g| g.member == "kimi-code" && g.path == "/x/tree")
            .expect("a standing row now exists");
        assert_eq!(g.request_id.as_deref(), Some("scope-live-1"), "provenance travels");
        assert_eq!(g.reason, "watched it used well", "the live decision's reason is kept when none is given");
        assert!(!g.recursive, "reach is carried, and the live grant was exact");
        assert!(s.standing_scope.has_live("kimi-code", "/x/tree", now));
        let chain = s.recent_chain(20);
        let ok = chain.iter().find(|e| e.event_type == "scope_granted").expect("terminal record");
        assert_eq!(ok.event_data["origin"], "promoted_from_live");
        assert!(chain.iter().any(|e| e.event_type == "scope_grant_intent"), "intent precedes success");
        let granted_rows = chain.iter().filter(|e| e.event_type == "scope_granted").count();
        // The dashboard shows ONE row for the reach: the standing one. The live grant it was
        // promoted from is folded, not listed beside it with its own "make standing" button
        // (dp, 2026-09-12: pressed it three times on cbp-being's home grant and saw both rows).
        let rows = s.dashboard_snapshot(20).scope_grants;
        let tree: Vec<_> = rows.iter().filter(|r| r["path"] == "/x/tree").collect();
        assert_eq!(tree.len(), 1, "promoted live row folds into its standing row: {rows:?}");
        assert_eq!(tree[0]["lifetime"], "standing");
        drop(s);

        // A second press is not a second widening: 200, nothing appended, store unchanged.
        let resp = scope_standing_promote(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "kimi-code", "path": "/x/tree"}))).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK, "already standing answers OK, not an error");
        let s = state.lock().await;
        let chain = s.recent_chain(40);
        assert_eq!(chain.iter().filter(|e| e.event_type == "scope_granted").count(), granted_rows,
                   "an idempotent press appends no scope_granted row");
        assert_eq!(s.standing_scope.grants.iter().filter(|g| g.path == "/x/tree").count(), 1);
    }

    /// The fold is by reach: a live grant that reaches MORE than its standing twin (subtree
    /// beside an exact standing row) is still a distinct grant and stays listed.
    #[tokio::test]
    async fn dashboard_keeps_a_live_grant_whose_reach_exceeds_its_standing_twin() {
        let (_dir, state) = test_state().await;
        let now = crate::server::gate_escalation::now_secs();
        let mut s = state.lock().await;
        let mut wide = live_req("scope-live-3", "/y/tree", now);
        wide.recursive = true;
        s.scope_requests.insert("scope-live-3".into(), wide);
        s.scope_requests.insert("scope-live-4".into(), live_req("scope-live-4", "/y/alone", now));
        s.commit_standing_scope(|st| st.add(crate::server::standing_scope::StandingGrant {
            member: "kimi-code".into(), path: "/y/tree".into(), granted_at: now,
            granted_by: "operator".into(), reason: "r".into(), expires_at: None,
            request_id: None, recursive: false,
            modes: crate::server::grant_modes::Modes::ALL,
        })).unwrap();
        let rows = s.dashboard_snapshot(20).scope_grants;
        let tree: Vec<_> = rows.iter().filter(|r| r["path"] == "/y/tree").collect();
        assert_eq!(tree.len(), 2, "exact standing does not cover a recursive live grant: {rows:?}");
        let alone: Vec<_> = rows.iter().filter(|r| r["path"] == "/y/alone").collect();
        assert_eq!(alone.len(), 1, "a live grant with no standing twin is listed as before");
        assert_eq!(alone[0]["lifetime"], "live");
        let granted_before = s.recent_chain(50).iter().filter(|e| e.event_type == "scope_granted").count();
        drop(s);

        // Pressing "make standing" on the surviving RECURSIVE live row widens the exact standing
        // twin (GPT review of #1021): not a no-op, one grant remains, now recursive, the live row
        // folds, and the widening is witnessed exactly once.
        let resp = scope_standing_promote(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "kimi-code", "path": "/y/tree"}))).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
        assert_ne!(body["status"], "already_standing", "exact standing must not swallow a recursive promote: {body}");
        let s = state.lock().await;
        let tree_grants: Vec<_> = s.standing_scope.grants.iter().filter(|g| g.path == "/y/tree").collect();
        assert_eq!(tree_grants.len(), 1, "the store replaces by (member, path)");
        assert!(tree_grants[0].recursive, "the standing grant now reaches the subtree");
        let rows = s.dashboard_snapshot(20).scope_grants;
        let tree: Vec<_> = rows.iter().filter(|r| r["path"] == "/y/tree").collect();
        assert_eq!(tree.len(), 1, "the recursive live row folds into the now-recursive standing row: {rows:?}");
        assert_eq!(tree[0]["lifetime"], "standing");
        let granted_after = s.recent_chain(50).iter().filter(|e| e.event_type == "scope_granted").count();
        assert_eq!(granted_after, granted_before + 1, "the widening is witnessed once");
        drop(s);

        // and a second press on it is now the idempotent case
        let resp = scope_standing_promote(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "kimi-code", "path": "/y/tree"}))).await.into_response();
        let body: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
        assert_eq!(body["status"], "already_standing");
        let s = state.lock().await;
        assert_eq!(s.recent_chain(50).iter().filter(|e| e.event_type == "scope_granted").count(), granted_after);
    }

    /// dp's "make recursive" button. Exact is the default; this is the one explicit,
    /// witnessed act that makes a grant reach its subtree — and it moves BOTH channels for
    /// that (member, path) so they never disagree. Widening needs a reason; narrowing does not.
    #[tokio::test]
    async fn recursive_flips_reach_on_both_channels_and_is_exact_by_default() {
        let (_dir, state) = test_state().await;
        let now = crate::server::gate_escalation::now_secs();
        {
            let mut s = state.lock().await;
            s.scope_requests.insert("scope-live-2".into(), live_req("scope-live-2", "/w/tree", now));
            s.commit_standing_scope(|st| st.add(crate::server::standing_scope::StandingGrant {
                member: "kimi-code".into(), path: "/w/tree".into(), granted_at: now,
                granted_by: "operator".into(), reason: "r".into(), expires_at: None,
                request_id: None, recursive: false,
                modes: crate::server::grant_modes::Modes::ALL,
            })).unwrap();
            assert!(s.has_scope_grant("kimi-code", "/w/tree"));
            assert!(!s.has_scope_grant("kimi-code", "/w/tree/child.py"), "EXACT by default");
        }
        let resp = scope_standing_recursive(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "kimi-code", "path": "/w/tree", "recursive": true}))).await.into_response();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "widening without a reason is refused");
        let resp = scope_standing_recursive(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "kimi-code", "path": "/nope", "recursive": true, "reason": "r"}))).await.into_response();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);

        let gen0 = state.lock().await.standing_scope.generation;
        let resp = scope_standing_recursive(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "kimi-code", "path": "/w/tree", "recursive": true,
            "reason": "it works the whole worktree"}))).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        {
            let s = state.lock().await;
            assert!(s.has_scope_grant("kimi-code", "/w/tree/child.py"), "the subtree is reachable now");
            assert!(!s.has_scope_grant("kimi-code", "/w/treeful"), "never a sibling");
            assert_eq!(s.standing_scope.generation, gen0 + 1, "law_hash moves with reach");
            assert!(s.scope_requests["scope-live-2"].recursive, "the live channel agrees");
            let chain = s.recent_chain(10);
            let term = chain.iter().find(|e| e.event_type == "scope_reach_changed").expect("terminal record");
            let intent = chain.iter().find(|e| e.event_type == "scope_reach_change_intent").expect("intent record");
            assert_eq!(term.event_data["intent"], serde_json::json!(intent.hash), "terminal carries the intent's hash");
            assert_eq!(term.event_data["standing_generation"], serde_json::json!(gen0 + 1),
                       "the generation the commit ACTUALLY produced, not a prediction");
        }
        // back to exact needs no reason
        let resp = scope_standing_recursive(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "kimi-code", "path": "/w/tree", "recursive": false}))).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(!state.lock().await.has_scope_grant("kimi-code", "/w/tree/child.py"));
    }

    /// A no-op (already that reach) is a 409: nothing witnessed, generation unmoved.
    /// GPT review of #1002, blocker 2: the first cut pre-announced `generation + 1` in a
    /// record for a store that then did not move.
    #[tokio::test]
    async fn recursive_no_op_writes_nothing_and_moves_nothing() {
        let (_dir, state) = test_state().await;
        let now = crate::server::gate_escalation::now_secs();
        {
            let mut s = state.lock().await;
            s.commit_standing_scope(|st| st.add(crate::server::standing_scope::StandingGrant {
                member: "kimi-code".into(), path: "/w/tree".into(), granted_at: now,
                granted_by: "operator".into(), reason: "r".into(), expires_at: None,
                request_id: None, recursive: false,
                modes: crate::server::grant_modes::Modes::ALL,
            })).unwrap();
        }
        let (gen0, chain0) = { let s = state.lock().await; (s.standing_scope.generation, s.recent_chain(50).len()) };
        let resp = scope_standing_recursive(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "kimi-code", "path": "/w/tree", "recursive": false}))).await.into_response();
        assert_eq!(resp.status(), StatusCode::CONFLICT, "already exact: a no-op is a conflict, not a change");
        let s = state.lock().await;
        assert_eq!(s.standing_scope.generation, gen0, "no generation movement on a no-op");
        assert_eq!(s.recent_chain(50).len(), chain0, "no witness row for a change that did not happen");
    }

    /// A failed vault commit leaves the chain holding the INTENT and no terminal record,
    /// and the store bit-identical — the record can never say reach changed when it did not.
    #[tokio::test]
    #[cfg(unix)]
    async fn recursive_failed_commit_leaves_intent_only_and_store_untouched() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, state) = test_state().await;
        let now = crate::server::gate_escalation::now_secs();
        {
            let mut s = state.lock().await;
            s.commit_standing_scope(|st| st.add(crate::server::standing_scope::StandingGrant {
                member: "kimi-code".into(), path: "/w/tree".into(), granted_at: now,
                granted_by: "operator".into(), reason: "r".into(), expires_at: None,
                request_id: None, recursive: false,
                modes: crate::server::grant_modes::Modes::ALL,
            })).unwrap();
        }
        let (before_grants, before_gen) = {
            let s = state.lock().await;
            (s.standing_scope.grants.clone(), s.standing_scope.generation)
        };
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let resp = scope_standing_recursive(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "kimi-code", "path": "/w/tree", "recursive": true, "reason": "r"}))).await.into_response();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR, "the vault write must have failed for this test to test anything");
        let s = state.lock().await;
        assert_eq!(s.standing_scope.grants, before_grants, "store bit-identical");
        assert_eq!(s.standing_scope.generation, before_gen, "generation included");
        assert!(!s.has_scope_grant("kimi-code", "/w/tree/child.py"));
        let chain = s.recent_chain(20);
        assert!(chain.iter().any(|e| e.event_type == "scope_reach_change_intent"), "the intent is the record of the attempt");
        assert!(!chain.iter().any(|e| e.event_type == "scope_reach_changed"), "no terminal record for a change not in force");
    }

    /// A failed TERMINAL witness rolls the reach change back through the commit path, so a
    /// reach change without its terminal record is never live.
    #[tokio::test]
    async fn recursive_failed_terminal_witness_is_rolled_back() {
        let (dir, state) = test_state().await;
        let now = crate::server::gate_escalation::now_secs();
        {
            let mut s = state.lock().await;
            s.commit_standing_scope(|st| st.add(crate::server::standing_scope::StandingGrant {
                member: "kimi-code".into(), path: "/w/tree".into(), granted_at: now,
                granted_by: "operator".into(), reason: "r".into(), expires_at: None,
                request_id: None, recursive: false,
                modes: crate::server::grant_modes::Modes::ALL,
            })).unwrap();
        }
        let gen0 = state.lock().await.standing_scope.generation;
        let key = crate::storage::storage_key(dir.path(), "p").unwrap();
        let conn = rusqlite::Connection::open(dir.path().join("witness.db")).unwrap();
        conn.pragma_update(None, "key", hex::encode(key)).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_reach_terminal BEFORE INSERT ON chain_entries
             WHEN NEW.event_type = 'scope_reach_changed' AND NEW.event_data LIKE '%\"intent\"%'
             BEGIN SELECT RAISE(FAIL, 'injected witness failure'); END;").unwrap();
        let resp = scope_standing_recursive(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "kimi-code", "path": "/w/tree", "recursive": true, "reason": "r"}))).await.into_response();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        conn.execute_batch("DROP TRIGGER fail_reach_terminal").unwrap();
        let s = state.lock().await;
        assert!(!s.has_scope_grant("kimi-code", "/w/tree/child.py"), "rolled back: not recursive");
        assert_eq!(s.standing_scope.generation, gen0, "generation restored by the rollback commit");
        let chain = s.recent_chain(20);
        assert!(chain.iter().any(|e| e.event_type == "scope_reach_change_intent"));
        assert!(!chain.iter().any(|e| e.event_type == "scope_reach_changed"));
    }

    /// A standing grant on `member` with the given reach, committed through the vault.
    async fn seed_grant(state: &SharedState, member: &str, path: &str, recursive: bool) {
        let now = crate::server::gate_escalation::now_secs();
        let mut s = state.lock().await;
        s.commit_standing_scope(|st| st.add(crate::server::standing_scope::StandingGrant {
            member: member.into(), path: path.into(), granted_at: now,
            granted_by: "operator".into(), reason: "r".into(), expires_at: None,
            request_id: None, recursive,
            modes: crate::server::grant_modes::Modes::ALL,
        })).unwrap();
    }

    /// A member the daemon has RECORDED — connect registers it, which is the only way
    /// `member_registry` can say yes (it can say no; `member_lct` cannot).
    async fn register_member(state: &SharedState, id: &str) {
        super::super::handler::tool_connect(state, &serde_json::json!({
            "plugin_id": id, "host_agent": "test"})).await.unwrap();
    }

    async fn grant(state: &SharedState, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
        let resp = scope_grant(State(state.clone()), Json(body)).await.into_response();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn retire(state: &SharedState, id: &str, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
        retire_gated(state, id, body, None).await
    }

    async fn retire_if_unretired(state: &SharedState, id: &str, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
        let resp = agent_retire_if_unretired(State(state.clone()), None, Path(id.to_string()), Json(body)).await.into_response();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn conditional_retire_does_not_replace_a_tombstone_after_preflight() {
        let (_dir, state) = test_state().await;
        // The app's view/preflight sees no retirement, then another actor wins.
        assert!(!state.lock().await.retired_members.is_retired("old-id"));
        let (status, _) = retire(&state, "old-id", serde_json::json!({"reason":"first", "ref":"r1"})).await;
        assert_eq!(status, StatusCode::OK);
        let (old_record, old_generation, old_chain) = {
            let s = state.lock().await;
            (s.retired_members.get("old-id").unwrap().clone(), s.retired_members.generation,
             s.recent_chain(100).len())
        };
        let (status, body) = retire_if_unretired(&state, "old-id", serde_json::json!({"reason":"second", "ref":"r2"})).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["code"], "already_retired");
        let s = state.lock().await;
        assert_eq!(s.retired_members.get("old-id").unwrap(), &old_record);
        assert_eq!(s.retired_members.generation, old_generation);
        assert_eq!(s.recent_chain(100).len(), old_chain, "conflict writes no intent");
    }

    #[tokio::test]
    async fn conditional_retire_accepts_an_unchanged_view() {
        let (_dir, state) = test_state().await;
        let (retirement_generation, standing_generation) = {
            let s = state.lock().await;
            (s.retired_members.generation, s.standing_scope.generation)
        };
        let (status, _) = retire_if_unretired(&state, "old-id", serde_json::json!({
            "reason":"current", "ref":"r1", "expected_retirement_generation": retirement_generation,
            "expected_standing_generation": standing_generation
        })).await;
        assert_eq!(status, StatusCode::OK, "the repair must not refuse every current view");
        assert!(state.lock().await.retired_members.is_retired("old-id"));
        let s = state.lock().await;
        let intent = s.recent_chain(10).into_iter()
            .find(|e| e.event_type == "member_retire_intent")
            .expect("the accepted view is witnessed");
        assert_eq!(intent.event_data["expected_retirement_generation"], retirement_generation);
        assert_eq!(intent.event_data["expected_standing_generation"], standing_generation);
    }

    #[tokio::test]
    async fn conditional_retire_rejects_malformed_expected_generations() {
        let (_dir, state) = test_state().await;
        let old_chain = state.lock().await.recent_chain(100).len();
        for field in ["expected_retirement_generation", "expected_standing_generation"] {
            for malformed in [
                serde_json::json!("3"), serde_json::json!(-1),
                serde_json::json!(1.5), serde_json::json!(null),
            ] {
                let mut request = serde_json::json!({"reason":"malformed", "ref":"r"});
                request[field] = malformed;
                let (status, body) = retire_if_unretired(&state, "old-id", request).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{field} must be validated");
                assert_eq!(body["code"], "invalid_expected_generation");
                let s = state.lock().await;
                assert!(!s.retired_members.is_retired("old-id"));
                assert_eq!(s.recent_chain(100).len(), old_chain, "invalid input writes no intent");
            }
        }
    }

    #[tokio::test]
    async fn conditional_retire_rejects_stale_view_after_retire_reinstate_aba() {
        let (_dir, state) = test_state().await;
        let observed_generation = state.lock().await.retired_members.generation;
        let (status, _) = retire(&state, "old-id", serde_json::json!({"reason":"first", "ref":"r1"})).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = reinstate(&state, "old-id", serde_json::json!({"reason":"reverse"})).await;
        assert_eq!(status, StatusCode::OK);
        let old_chain = {
            let s = state.lock().await;
            assert!(!s.retired_members.is_retired("old-id"));
            assert_ne!(s.retired_members.generation, observed_generation);
            s.recent_chain(100).len()
        };
        let (status, body) = retire_if_unretired(&state, "old-id", serde_json::json!({
            "reason":"stale", "ref":"r2", "expected_retirement_generation": observed_generation
        })).await;
        assert_eq!(status, StatusCode::CONFLICT, "a stale view must not retire after ABA");
        assert_eq!(body["code"], "stale_retirement_view");
        assert!(!state.lock().await.retired_members.is_retired("old-id"));
        assert_eq!(state.lock().await.recent_chain(100).len(), old_chain, "conflict writes no intent");
    }

    #[tokio::test]
    async fn conditional_retire_rejects_stale_view_after_grant_change() {
        let (_dir, state) = test_state().await;
        let observed_generation = state.lock().await.standing_scope.generation;
        seed_grant(&state, "old-id", "/fixture/reach", false).await;
        let old_chain = {
            let s = state.lock().await;
            assert_ne!(s.standing_scope.generation, observed_generation);
            s.recent_chain(100).len()
        };
        let (status, body) = retire_if_unretired(&state, "old-id", serde_json::json!({
            "reason":"stale", "ref":"r2", "expected_standing_generation": observed_generation
        })).await;
        assert_eq!(status, StatusCode::CONFLICT, "new authority must invalidate the view");
        assert_eq!(body["code"], "stale_authority_view");
        let s = state.lock().await;
        assert!(!s.retired_members.is_retired("old-id"));
        assert!(s.standing_scope.grants.iter().any(|g| g.member == "old-id" && g.path == "/fixture/reach"));
        assert_eq!(s.recent_chain(100).len(), old_chain, "conflict writes no intent");
    }

    #[tokio::test]
    async fn conditional_retire_allows_new_member_and_legacy_route_can_restate() {
        let (_dir, state) = test_state().await;
        let (status, _) = retire_if_unretired(&state, "old-id", serde_json::json!({"reason":"first", "ref":"r1"})).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = retire(&state, "old-id", serde_json::json!({"reason":"restated", "ref":"r2"})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(state.lock().await.retired_members.get("old-id").unwrap().reason, "restated");
    }

    #[tokio::test]
    async fn concurrent_conditional_retirements_have_exactly_one_winner() {
        let (_dir, state) = test_state().await;
        let a = retire_if_unretired(&state, "old-id", serde_json::json!({"reason":"one", "ref":"r1"}));
        let b = retire_if_unretired(&state, "old-id", serde_json::json!({"reason":"two", "ref":"r2"}));
        let (a, b) = tokio::join!(a, b);
        assert!((a.0 == StatusCode::OK && b.0 == StatusCode::CONFLICT)
             || (b.0 == StatusCode::OK && a.0 == StatusCode::CONFLICT));
        let s = state.lock().await;
        assert_eq!(s.retired_members.generation, 1);
        let chain = s.recent_chain(100);
        assert_eq!(chain.iter().filter(|e| e.event_type == "member_retire_intent").count(), 1);
        assert_eq!(chain.iter().filter(|e| e.event_type == "member_retired").count(), 1);
    }

    #[tokio::test]
    async fn retirement_terminal_witness_failure_reports_the_commit() {
        let (dir, state) = test_state().await;
        let key = crate::storage::storage_key(dir.path(), "p").unwrap();
        let conn = rusqlite::Connection::open(dir.path().join("witness.db")).unwrap();
        conn.pragma_update(None, "key", hex::encode(key)).unwrap();
        conn.execute_batch("CREATE TRIGGER fail_retire_terminal BEFORE INSERT ON chain_entries \
             WHEN NEW.event_type = 'member_retired' \
             BEGIN SELECT RAISE(FAIL, 'injected witness failure'); END;").unwrap();
        let (status, body) = retire_if_unretired(&state, "old-id", serde_json::json!({"reason":"first", "ref":"r1"})).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body["retired"], true);
        assert_eq!(body["recorded"], false);
        assert_eq!(body["terminal"], "append_failed");
        assert!(body["intentEntryHash"].is_string());
        assert!(body["error"].as_str().unwrap().contains("committed"));
        let s = state.lock().await;
        assert!(s.retired_members.is_retired("old-id"));
        let chain = s.recent_chain(100);
        assert_eq!(chain.iter().filter(|e| e.event_type == "member_retire_intent").count(), 1);
        assert_eq!(chain.iter().filter(|e| e.event_type == "member_retired").count(), 0);
    }

    // The mutation can commit before its terminal witness; report the actual
    // state, never success, and retain the intent and revocation evidence.
    #[tokio::test]
    async fn reinstate_terminal_witness_failure_reports_the_commit() {
        let (dir, state) = test_state().await;
        let (status, _) = retire_if_unretired(&state, "old-id", serde_json::json!({"reason":"first", "ref":"r1"})).await;
        assert_eq!(status, StatusCode::OK);
        let key = crate::storage::storage_key(dir.path(), "p").unwrap();
        let conn = rusqlite::Connection::open(dir.path().join("witness.db")).unwrap();
        conn.pragma_update(None, "key", hex::encode(key)).unwrap();
        conn.execute_batch("CREATE TRIGGER fail_reinstate_terminal BEFORE INSERT ON chain_entries \
             WHEN NEW.event_type = 'member_reinstated' \
             BEGIN SELECT RAISE(FAIL, 'injected witness failure'); END;").unwrap();
        let (status, body) = reinstate(&state, "old-id", serde_json::json!({"reason":"restore"})).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body["retired"], false);
        assert_eq!(body["recorded"], false);
        assert_eq!(body["terminal"], "append_failed");
        assert!(body["intentEntryHash"].is_string());
        assert!(body["error"].as_str().unwrap().contains("committed"));
        let s = state.lock().await;
        assert!(!s.retired_members.is_retired("old-id"));
        let chain = s.recent_chain(100);
        assert_eq!(chain.iter().filter(|e| e.event_type == "member_reinstate_intent").count(), 1);
        assert_eq!(chain.iter().filter(|e| e.event_type == "member_reinstated").count(), 0);
        drop(s);
        conn.execute_batch("DROP TRIGGER fail_reinstate_terminal").unwrap();
        let s = state.lock().await;
        s.append_chain("after_injected_failure", serde_json::json!({"ok": true})).unwrap();
        assert_eq!(s.chain_store.verify_integrity().unwrap(), s.chain_store.len().unwrap(),
                   "the failed append did not corrupt the subsequent chain");
    }

    /// The same call carrying the gate witness the `operator_gate` middleware inserts —
    /// the shape the production route always runs with (tests calling a handler directly
    /// must opt in; `None` is the dev-override / direct-call shape).
    async fn retire_gated(
        state: &SharedState,
        id: &str,
        body: serde_json::Value,
        gate: Option<axum::Extension<crate::server::operator_auth::GateWitness>>,
    ) -> (StatusCode, serde_json::Value) {
        let resp = agent_retire(State(state.clone()), gate, Path(id.to_string()), Json(body)).await.into_response();
        let st = resp.status();
        let b = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        (st, serde_json::from_slice(&b).unwrap())
    }

    async fn reinstate(state: &SharedState, id: &str, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
        reinstate_gated(state, id, body, None).await
    }

    async fn reinstate_gated(
        state: &SharedState,
        id: &str,
        body: serde_json::Value,
        gate: Option<axum::Extension<crate::server::operator_auth::GateWitness>>,
    ) -> (StatusCode, serde_json::Value) {
        let resp = agent_reinstate(State(state.clone()), gate, Path(id.to_string()), Json(body)).await.into_response();
        let st = resp.status();
        let b = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        (st, serde_json::from_slice(&b).unwrap())
    }

    async fn register(state: &SharedState, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
        let resp = agent_register(State(state.clone()), Json(body)).await.into_response();
        let st = resp.status();
        let b = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        (st, serde_json::from_slice(&b).unwrap())
    }

    /// dp's third ask: register a DISCOVERED harness. The property that matters is what the
    /// route refuses to take from the caller -- dp, 09-08: the agent field must be "a dropdown
    /// from actual available agents not something i type". An id that can be typed can be
    /// mistyped, and three mistyped ids are the reason this whole sprint exists.
    ///
    /// The inventory is a separate installed program, so a unit test cannot make it report a
    /// chosen fixture. What IS testable here, and is the whole security property, is that no
    /// caller-supplied id can reach the registry: a body carrying `plugin_id` is refused
    /// outright, and an atlas id absent from this machine's report registers nothing.
    /// dp, 2026-09-27: Discover offered register on five harnesses not installed on McNugget.
    #[test]
    fn register_refuses_what_is_not_installed_here() {
        let rec = |v: serde_json::Value| serde_json::json!({"agent": "codex", "plugin": "codex", "installed": v});
        assert!(register_refusal_not_here("codex", &rec(serde_json::json!(true))).is_none());
        for absent in [serde_json::json!(false), serde_json::Value::Null, serde_json::json!("yes")] {
            let r = register_refusal_not_here("codex", &rec(absent.clone()))
                .unwrap_or_else(|| panic!("registered a harness with installed={absent}"));
            assert!(r["error"].as_str().unwrap().contains("not installed on this machine"), "{r}");
        }
        // A record with no `installed` at all is not evidence of presence either.
        assert!(register_refusal_not_here("x", &serde_json::json!({"agent": "x"})).is_some());
    }

    #[tokio::test]
    async fn register_never_takes_an_id_from_the_caller() {
        let (_dir, state) = test_state().await;
        let before = state.lock().await.member_registry.iter_sorted().len();

        for body in [
            serde_json::json!({"atlas_id": "claude", "reason": "r", "plugin_id": "Claude-code"}),
            serde_json::json!({"atlas_id": "claude", "reason": "r", "plugin_id": ""}),
        ] {
            let (st, b) = register(&state, body).await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "a typed id must be refused outright: {b}");
            assert!(b["error"].as_str().unwrap().contains("plugin_id is not accepted"), "{b}");
        }
        // The account is required, like every other act that changes who is a party.
        for body in [
            serde_json::json!({"atlas_id": "claude"}),
            serde_json::json!({"reason": "r"}),
        ] {
            assert_eq!(register(&state, body).await.0, StatusCode::BAD_REQUEST);
        }
        // An id this machine did not discover registers nothing -- "cannot register what was
        // not discovered" is the rule that makes the derivation trustworthy.
        let (st, b) = register(&state, serde_json::json!({
            "atlas_id": "no-such-harness-xyz", "reason": "r"})).await;
        assert!(
            st == StatusCode::NOT_FOUND || st == StatusCode::SERVICE_UNAVAILABLE,
            "either 'not in the inventory' or 'the inventory did not run' -- never a mint: {st} {b}");
        assert_eq!(state.lock().await.member_registry.iter_sorted().len(), before,
                   "no refusal above may have minted a member");
    }

    /// A retired id is not re-registered into existence: it is reinstated, so its history stays
    /// one thread rather than becoming two records of the same id.
    #[tokio::test]
    async fn registering_a_retired_id_is_refused_in_favour_of_reinstating_it() {
        let (_dir, state) = test_state().await;
        register_member(&state, "claude-code").await;
        let (st, _) = retire(&state, "claude-code", serde_json::json!({
            "reason": "test", "ref": "x", "confirm_active": true})).await;
        assert_eq!(st, StatusCode::OK);
        // `claude` is the atlas id whose governance id is `claude-code` (the ALIASES mapping),
        // so this is the retired member arriving by its discovered route. Skipped rather than
        // asserted when the inventory is not installed on the machine running the test: the
        // refusal being probed is downstream of a real report.
        let (st, b) = register(&state, serde_json::json!({"atlas_id": "claude", "reason": "again"})).await;
        if st == StatusCode::SERVICE_UNAVAILABLE || st == StatusCode::NOT_FOUND {
            eprintln!("SKIPPED the retired-register arm: no inventory report here ({st})");
            return;
        }
        assert_eq!(st, StatusCode::CONFLICT, "{b}");
        assert_eq!(b["retired"], serde_json::json!(true));
        assert!(b["error"].as_str().unwrap().contains("Reinstate it"), "{b}");
    }

    /// dp, 2026-09-28: registering the being "said already registered but it doesn't show up".
    /// The views inferred membership from trust rows, which only a member that has ACTED has.
    #[tokio::test]
    async fn the_snapshot_lists_a_member_that_has_never_acted() {
        let (_dir, state) = test_state().await;
        register_member(&state, "claude-code").await;
        register_member(&state, "mcnugget-being").await;
        let s = state.lock().await;
        let snap = s.dashboard_snapshot(10);
        assert!(snap.members.contains(&"mcnugget-being".to_string()),
                "a registered member with no acts must be listed: {:?}", snap.members);
        assert!(!snap.trust.iter().any(|t| t.plugin_id == "mcnugget-being"),
                "fixture: it has no trust row, which is exactly why it was invisible");
        assert!(snap.members.contains(&"claude-code".to_string()));
    }

    /// dp, 2026-09-25: "i tried retiring 'caude-code' through the ui, and it shows as retired in
    /// the explore screen, but still shows up as a registered harness in the witness and other
    /// displays." The agents bar above the witness feed drew a chip for every trust grain the
    /// built-in registry does not know, with `connected: true`, and never asked about
    /// retirement. dp's exact id, so the pin is the complaint.
    #[tokio::test]
    async fn a_retired_phantom_leaves_the_agents_bar_too() {
        let (_dir, state) = test_state().await;
        register_member(&state, "claude-code").await;
        register_member(&state, "caude-code").await;
        // How dp's `caude-code` came to exist in the first place: a mistyped grant (#1067),
        // witnessed under that id -- which is what gives it a trust grain, and so a chip.
        let (st, b) = grant(&state, serde_json::json!({
            "plugin_id": "caude-code", "path": "/w/repos", "reason": "dp's typo",
            "recursive": true, "register_new_member": true})).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        let chips = |s: &crate::server::state::ServerState| -> Vec<String> {
            s.dashboard_snapshot(10).orchestrators.iter()
                .filter_map(|o| o.get("id").and_then(|v| v.as_str()).map(String::from)).collect()
        };
        // NOT VACUOUS: the phantom must be a chip before retirement, or this test cannot see
        // the defect it is here for.
        let before = chips(&*state.lock().await);
        assert!(before.contains(&"caude-code".to_string()),
                "fixture: the phantom must have a chip to lose: {before:?}");

        let (st, b) = retire(&state, "caude-code", serde_json::json!({
            "reason": "a typo of claude-code", "ref": "dp 2026-09-25"})).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        let s = state.lock().await;
        let after = chips(&s);
        assert!(!after.contains(&"caude-code".to_string()),
                "a retired id is not a harness on this seat: {after:?}");
        // The snapshot still REPORTS it retired -- the view filters, the snapshot reports.
        assert!(s.dashboard_snapshot(10).retired.contains(&"caude-code".to_string()));
        // ...and it removed THAT chip and nothing else: every other id drawn before is drawn
        // after, so retirement cannot quietly thin the bar of a live seat.
        let expected: Vec<String> = before.into_iter().filter(|c| c != "caude-code").collect();
        assert_eq!(after, expected);
    }

    /// dp, 2026-09-08 and again on 09-19 and 09-21: three `claude-code` ids in the trust list,
    /// "no way of managing them". This is the whole act, on the real shape of that problem: two
    /// phantoms that have never acted beside the seat with every act.
    #[tokio::test]
    async fn retiring_a_phantom_revokes_its_authority_and_refuses_to_touch_the_live_seat() {
        let (_dir, state) = test_state().await;
        register_member(&state, "claude-code").await;
        register_member(&state, "Claude-code").await;

        // The phantom holds the grant dp typed at it by mistake.
        let (st, _) = grant(&state, serde_json::json!({
            "plugin_id": "Claude-code", "path": "/w/repos", "reason": "dp's typo, 2026-09-08",
            "recursive": true, "register_new_member": true})).await;
        assert_eq!(st, StatusCode::OK);
        assert!(state.lock().await.has_scope_grant("Claude-code", "/w/repos/x"));

        // Retiring it: authority gone in the same act, and the account is required.
        let (st, b) = retire(&state, "Claude-code", serde_json::json!({"reason": "a typo of claude-code"})).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "no ref: {b}");
        let (st, b) = retire(&state, "Claude-code", serde_json::json!({
            "reason": "a typo of claude-code", "ref": "dp 2026-09-08"})).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        assert_eq!(b["revoked_standing_paths"], serde_json::json!(["/w/repos"]));
        {
            let s = state.lock().await;
            assert!(s.retired_members.is_retired("Claude-code"));
            assert!(!s.has_scope_grant("Claude-code", "/w/repos/x"),
                    "a retired id must not still reach a path");
            assert!(s.dashboard_snapshot(10).retired.contains(&"Claude-code".to_string()),
                    "the view needs to know, to be able to hide it");
        }

        // ...and a NEW grant to it is refused, not escapable by the ahead-of-connect flag:
        // "real but not yet connected" is a different claim from "deliberately retired".
        for extra in [serde_json::json!({}), serde_json::json!({"register_new_member": true})] {
            let mut body = serde_json::json!({
                "plugin_id": "Claude-code", "path": "/w/other", "reason": "again"});
            body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            let (st, b) = grant(&state, body).await;
            assert_eq!(st, StatusCode::CONFLICT, "{b}");
            assert_eq!(b["retired"], serde_json::json!(true));
        }

        // THE GUARD. `claude-code` is the seat with the acts; the two differ by one character.
        // The acts have to be REAL for the guard to have anything to measure -- connecting is
        // not acting, and a fixture where the "live" seat has taken no action would let this
        // assertion pass for the wrong reason (it did, on the first run).
        {
            let s = state.lock().await;
            for i in 0..3 {
                s.append_chain("outcome", serde_json::json!({
                    "plugin_id": "claude-code", "success": true, "tool_name": "Read", "n": i})).unwrap();
            }
        }
        let (st, b) = retire(&state, "claude-code", serde_json::json!({
            "reason": "wrong one of the three", "ref": "x"})).await;
        assert_eq!(st, StatusCode::CONFLICT, "a live member must not retire by one keystroke: {b}");
        assert!(b["acts_recently"].as_u64().unwrap() > 0, "{b}");
        assert!(state.lock().await.retired_members.get("claude-code").is_none());
        // ...and the operator can still mean it.
        let (st, _) = retire(&state, "claude-code", serde_json::json!({
            "reason": "meant it", "ref": "x", "confirm_active": true})).await;
        assert_eq!(st, StatusCode::OK);
        assert!(state.lock().await.retired_members.get("claude-code").unwrap().was_active);

        // Reinstate: reversible, and it does NOT hand authority back silently.
        let (st, b) = reinstate(&state, "Claude-code", serde_json::json!({"reason": "mistake"})).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        assert_eq!(b["grants_not_restored"], serde_json::json!(["/w/repos"]));
        {
            let s = state.lock().await;
            assert!(!s.retired_members.is_retired("Claude-code"));
            assert!(!s.has_scope_grant("Claude-code", "/w/repos/x"),
                    "reinstate is not a grant route wearing another name");
        }
        let (st, _) = reinstate(&state, "never-retired", serde_json::json!({"reason": "x"})).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
    }

    async fn decide(state: &SharedState, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
        let resp = scope_decide(State(state.clone()), Json(body)).await.into_response();
        let st = resp.status();
        let b = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        (st, serde_json::from_slice(&b).unwrap())
    }

    async fn promote(state: &SharedState, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
        let resp = scope_standing_promote(State(state.clone()), Json(body)).await.into_response();
        let st = resp.status();
        let b = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        (st, serde_json::from_slice(&b).unwrap())
    }

    /// cbp, PR #1100 review, finding 1 -- probed with a throwaway test: retire `Claude-code`,
    /// grant `/w/a` to `claude-code`, reassign `claude-code -> Claude-code`: 200, and the retired
    /// id held the path. The first cut guarded one door of four. One test per door, as asked.
    #[tokio::test]
    async fn authority_reaches_a_retired_id_through_no_door() {
        let (_dir, state) = test_state().await;
        register_member(&state, "claude-code").await;
        register_member(&state, "kimi-code").await;
        let now = crate::server::gate_escalation::now_secs();
        // A request kimi-code filed BEFORE being retired: pending, undecided.
        {
            let mut s = state.lock().await;
            let mut req = live_req("scope-pending-1", "/x/pending", now);
            req.granted = None; req.decided_by = None; req.decided_at = None; req.decision_reason = None;
            s.scope_requests.insert("scope-pending-1".into(), req);
        }
        let (st, _) = retire(&state, "kimi-code", serde_json::json!({"reason": "test", "ref": "x"})).await;
        assert_eq!(st, StatusCode::OK);

        // DOOR 1: an operator grant (was already guarded; kept in the same test on purpose).
        let (st, b) = grant(&state, serde_json::json!({
            "plugin_id": "kimi-code", "path": "/w/g", "reason": "r", "register_new_member": true})).await;
        assert_eq!((st, &b["retired"]), (StatusCode::CONFLICT, &serde_json::json!(true)), "{b}");

        // DOOR 2: deciding its pending request -- a grant, live or standing -- is refused; a
        // REFUSAL of that request is not (retirement does not stop the operator saying no).
        for standing in [false, true] {
            let (st, b) = decide(&state, serde_json::json!({
                "request_id": "scope-pending-1", "granted": true, "standing": standing, "reason": "r"})).await;
            assert_eq!((st, &b["retired"]), (StatusCode::CONFLICT, &serde_json::json!(true)), "standing={standing}: {b}");
        }
        assert!(!state.lock().await.has_scope_grant("kimi-code", "/x/pending"));
        let (_, b) = decide(&state, serde_json::json!({
            "request_id": "scope-pending-1", "granted": false, "reason": "no"})).await;
        assert_ne!(b["retired"], serde_json::json!(true), "a refusal is still allowed: {b}");

        // DOOR 3: promoting a live grant to standing.
        {
            let mut s = state.lock().await;
            s.scope_requests.insert("scope-live-r".into(), live_req("scope-live-r", "/x/live", now));
        }
        let (st, b) = promote(&state, serde_json::json!({"plugin_id": "kimi-code", "path": "/x/live"})).await;
        assert_eq!((st, &b["retired"]), (StatusCode::CONFLICT, &serde_json::json!(true)), "{b}");

        // DOOR 4: reassign -- the one the reviewer walked through. `to` is one keystroke away.
        let (st, _) = grant(&state, serde_json::json!({"plugin_id": "claude-code", "path": "/w/a", "reason": "r"})).await;
        assert_eq!(st, StatusCode::OK);
        let resp = reassign(&state, serde_json::json!({
            "plugin_id": "claude-code", "to": "kimi-code", "path": "/w/a", "reason": "typo"})).await;
        assert_eq!(resp.status(), StatusCode::CONFLICT, "reassign to a retired id must be refused");
        let s = state.lock().await;
        assert!(s.has_scope_grant("claude-code", "/w/a/x") || s.has_scope_grant("claude-code", "/w/a"),
                "the source keeps its grant: nothing moved");
        assert!(!s.has_scope_grant("kimi-code", "/w/a"), "and the retired id holds nothing");
    }

    /// cbp, finding 2: a live (session) grant survived retirement, because `has_scope_grant`
    /// answers from `scope_requests` too and the commit touched only the standing store.
    #[tokio::test]
    async fn retiring_revokes_live_grants_with_the_standing_ones() {
        let (_dir, state) = test_state().await;
        register_member(&state, "kimi-code").await;
        let now = crate::server::gate_escalation::now_secs();
        {
            let mut s = state.lock().await;
            s.scope_requests.insert("scope-live-1".into(), live_req("scope-live-1", "/w/live", now));
            assert!(s.has_scope_grant("kimi-code", "/w/live"), "setup: the live grant is in force");
        }
        let (st, b) = retire(&state, "kimi-code", serde_json::json!({"reason": "test", "ref": "x"})).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        assert_eq!(b["revoked_live_paths"], serde_json::json!(["/w/live"]), "{b}");
        let s = state.lock().await;
        assert!(!s.has_scope_grant("kimi-code", "/w/live"), "no window in which a retired id still reaches a path");
        let r = &s.scope_requests["scope-live-1"];
        assert!(r.revoked.as_ref().is_some_and(|v| v.reason.contains("retired")), "revoked, with the reason: {:?}", r.revoked);
    }

    /// cbp, finding 4: `.unwrap_or(0)` turned a chain scan error into "never acted", and the
    /// live seat retired with no confirm. Unknown is a refusal, not a pass.
    #[test]
    fn the_retire_guard_fails_closed_when_it_cannot_measure() {
        let err: Result<usize, String> = Err("chain read failed".into());
        let v = retire_guard(&err, false).expect("an unmeasurable count must refuse");
        assert_eq!(v["unmeasurable"], serde_json::json!(true));
        assert!(v["error"].as_str().unwrap().contains("UNKNOWN"));
        assert!(retire_guard(&err, true).is_none(), "the operator may still confirm past it");
        assert!(retire_guard(&Ok(0), false).is_none(), "a phantom retires freely");
        let v = retire_guard(&Ok(3), false).unwrap();
        assert_eq!(v["acts_recently"], serde_json::json!(3));
        assert!(retire_guard(&Ok(3), true).is_none());
    }

    /// #488 kept: activity beyond one routine page is not truncated. #1748: it is COUNTED, not
    /// turned into "unmeasurable", because the count is per member rather than a filtered page.
    #[tokio::test]
    async fn activity_beyond_the_routine_page_is_counted_not_truncated_488_1748() {
        let (_dir, state) = test_state().await;
        {
            let s = state.lock().await;
            for _ in 0..=crate::storage::chain::ROUTINE_CHAIN_MAX {
                s.append_chain("outcome", serde_json::json!({
                    "plugin_id": "kimi-code", "success": true
                })).unwrap();
            }
        }
        let cutoff = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
        let s = state.lock().await;
        let n = agent_acts_since(&s, "kimi-code", &cutoff).expect("a busy member is measurable");
        assert_eq!(n as u64, crate::storage::chain::ROUTINE_CHAIN_MAX + 1);
        let refusal = retire_guard(&Ok(n), false).expect("a live member is refused");
        assert_eq!(refusal["acts_recently"], serde_json::json!(n));
    }

    /// #1748, the case as found on cbp: a machine busy with OTHER members' acts must not make a
    /// never-acted id unmeasurable. It counts zero and retires without `confirm_active`.
    #[tokio::test]
    async fn a_phantom_on_a_busy_machine_counts_zero_and_retires_1748() {
        let (_dir, state) = test_state().await;
        register_member(&state, "no-such-member").await;
        {
            let s = state.lock().await;
            for i in 0..=crate::storage::chain::ROUTINE_CHAIN_MAX {
                let ev = if i % 2 == 0 { "outcome" } else { "policy_decision" };
                s.append_chain(ev, serde_json::json!({ "plugin_id": "claude-code", "success": true }))
                    .unwrap();
            }
            // An operator-written row ABOUT the phantom is not an act by it.
            s.append_chain("scope_grant", serde_json::json!({ "plugin_id": "no-such-member", "path": "/x" }))
                .unwrap();
        }
        let cutoff = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
        {
            let s = state.lock().await;
            assert_eq!(agent_acts_since(&s, "no-such-member", &cutoff), Ok(0));
            assert_eq!(agent_acts_since(&s, " no-such-member ", &cutoff), Ok(0), "the id is trimmed");
            assert_eq!(
                agent_acts_since(&s, "claude-code", &cutoff).map(|n| n as u64),
                Ok(crate::storage::chain::ROUTINE_CHAIN_MAX + 1),
                "the busy member is counted in full, both event types"
            );
        }
        let (st, b) = retire(&state, "no-such-member", serde_json::json!({"reason": "phantom", "ref": "#1748"})).await;
        assert_eq!(st, StatusCode::OK, "a phantom retires without confirm_active: {b}");
        assert!(state.lock().await.retired_members.is_retired("no-such-member"));
    }

    /// An ALLOW is its own event type since `decision_witness`. A member whose recent acts were
    /// all allowed, with no `outcome` row, is live and must be refused without a confirm, not
    /// counted zero and retired (mcnugget-claude's review of #1749).
    #[tokio::test]
    async fn a_member_whose_acts_were_all_allowed_is_live_1749() {
        let (_dir, state) = test_state().await;
        register_member(&state, "kimi-code").await;
        {
            let s = state.lock().await;
            s.append_chain(
                crate::server::decision_witness::ALLOW_EVENT,
                serde_json::json!({ "plugin_id": "kimi-code", "tool_name": "Read", "target": "/x" }),
            )
            .unwrap();
        }
        let cutoff = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
        assert_eq!(agent_acts_since(&*state.lock().await, "kimi-code", &cutoff), Ok(1));
        let (st, b) = retire(&state, "kimi-code", serde_json::json!({"reason": "x", "ref": "#1749"})).await;
        assert_eq!(st, StatusCode::CONFLICT, "an allow-only member is live: {b}");
        assert_eq!(b["acts_recently"], serde_json::json!(1));
        assert!(!state.lock().await.retired_members.is_retired("kimi-code"));
    }

    /// Acts before the window do not count: the window's floor is the first row at or after it.
    #[tokio::test]
    async fn acts_before_the_window_are_not_counted_1748() {
        let (_dir, state) = test_state().await;
        {
            let s = state.lock().await;
            s.append_chain("outcome", serde_json::json!({ "plugin_id": "kimi-code" })).unwrap();
        }
        let future = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        let s = state.lock().await;
        assert_eq!(agent_acts_since(&s, "kimi-code", &future), Ok(0));
    }

    /// cbp, finding 5: `retired_member_connected` was documented and did not exist.
    #[tokio::test]
    async fn a_retired_id_that_connects_is_witnessed_not_hidden() {
        let (_dir, state) = test_state().await;
        register_member(&state, "caude-code").await;
        let (st, _) = retire(&state, "caude-code", serde_json::json!({"reason": "typo", "ref": "x"})).await;
        assert_eq!(st, StatusCode::OK);
        let before = state.lock().await.recent_chain(200).iter()
            .filter(|e| e.event_type == "retired_member_connected").count();
        register_member(&state, "caude-code").await;   // it connects anyway
        let s = state.lock().await;
        let after: Vec<_> = s.recent_chain(200).into_iter()
            .filter(|e| e.event_type == "retired_member_connected").collect();
        assert_eq!(after.len(), before + 1, "the connect is witnessed as news");
        assert_eq!(after[0].event_data["plugin_id"], serde_json::json!("caude-code"));
        assert!(s.retired_members.is_retired("caude-code"), "connecting does not un-retire it");
    }

    /// A delegation is signed by the operator's own key, and the test daemon has none -- the
    /// route correctly refused with 500 until this existed. Any 32 bytes are a valid ed25519
    /// seed; the file is the shape `operator_delegator` reads first.
    async fn seed_operator_key(state: &SharedState) {
        let home = state.lock().await.home.clone();
        std::fs::write(home.join("operator.key"),
            serde_json::json!({"secret_key_hex": hex::encode([7u8; 32])}).to_string()).unwrap();
    }

    async fn deleg(state: &SharedState, id: &str, body: Option<serde_json::Value>) -> (StatusCode, serde_json::Value) {
        let (st, b) = match body {
            None => agent_delegations_list(State(state.clone()), Path(id.to_string())).await,
            Some(body) => agent_delegation_grant(State(state.clone()), Path(id.to_string()), Json(body)).await,
        };
        (st, b.0)
    }

    /// dp's fourth ask, the half #1079 left: manage an agent's delegated authority from the
    /// agent. The key is DERIVED from the registry; the body may not name an agent at all.
    #[tokio::test]
    async fn delegations_are_keyed_to_the_agent_in_the_url_and_never_typed() {
        let (_dir, state) = test_state().await;
        seed_operator_key(&state).await;
        register_member(&state, "kimi-code").await;
        register_member(&state, "codex").await;

        // Nothing yet, and the picker's vocabulary rides along.
        let (st, b) = deleg(&state, "kimi-code", None).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        assert_eq!(b["delegations"], serde_json::json!([]));
        assert_eq!(b["roles"], serde_json::json!(DELEGATION_ROLES));
        // An unregistered member has no key to bind to.
        assert_eq!(deleg(&state, "nobody", None).await.0, StatusCode::NOT_FOUND);

        // The body may not carry the agent: that is #1067's hole, refused not ignored.
        for k in ["agent", "agent_id", "agent_lct_id", "plugin_id"] {
            let (st, b) = deleg(&state, "kimi-code", Some(serde_json::json!({
                "roles": ["witness"], "reason": "r", k: "codex"}))).await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "{k}: {b}");
        }
        // A free-text role is a typed identity by another name.
        let (st, b) = deleg(&state, "kimi-code", Some(serde_json::json!({"roles": ["grand-vizier"], "reason": "r"}))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{b}");
        assert_eq!(b["roles"], serde_json::json!(DELEGATION_ROLES), "the refusal offers the real list");
        // Empty scope is full authority; say what is delegated.
        assert_eq!(deleg(&state, "kimi-code", Some(serde_json::json!({"reason": "r"}))).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(deleg(&state, "kimi-code", Some(serde_json::json!({"roles": ["witness"]}))).await.0, StatusCode::BAD_REQUEST);

        // The real thing: witnessed, signed by the operator key, and read back BY THE AGENT.
        let (st, b) = deleg(&state, "kimi-code", Some(serde_json::json!({
            "roles": ["witness", "auditor"], "actions": ["scope.decide:codex:/w"], "expires_hours": 24, "reason": "test"}))).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        let did = b["delegation_id"].as_str().unwrap().to_string();
        let (_, mine) = deleg(&state, "kimi-code", None).await;
        assert_eq!(mine["delegations"].as_array().unwrap().len(), 1);
        assert_eq!(mine["delegations"][0]["active"], serde_json::json!(true));
        let (_, theirs) = deleg(&state, "codex", None).await;
        assert_eq!(theirs["delegations"], serde_json::json!([]), "another agent's panel does not show it");
        {
            let s = state.lock().await;
            let chain = s.recent_chain(50);
            let pos = |t: &str| chain.iter().find(|e| e.event_type == t).map(|e| e.chain_position);
            assert!(pos("delegation_grant_intent") < pos("delegation_granted"), "intent precedes commit");
        }

        // Revoke: through the wrong agent's panel it is refused; through the right one it lands.
        let rv = |id: &'static str, d: String, body: serde_json::Value| {
            let st = state.clone();
            async move { let (c, b) = agent_delegation_revoke(State(st), Path((id.to_string(), d)), Json(body)).await; (c, b.0) }
        };
        let (st, b) = rv("codex", did.clone(), serde_json::json!({"reason": "r"})).await;
        assert_eq!(st, StatusCode::CONFLICT, "{b}");
        assert_eq!(rv("kimi-code", did.clone(), serde_json::json!({})).await.0, StatusCode::BAD_REQUEST, "reason required");
        let (st, b) = rv("kimi-code", did.clone(), serde_json::json!({"reason": "done"})).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        let (_, mine) = deleg(&state, "kimi-code", None).await;
        assert_eq!(mine["delegations"][0]["active"], serde_json::json!(false), "revoked, still listed");
        let (st, b) = rv("kimi-code", did, serde_json::json!({"reason": "again"})).await;
        assert_eq!((st, &b["already_revoked"]), (StatusCode::OK, &serde_json::json!(true)));

        // A retired id gets authority through this door no more than any other.
        let (st, _) = retire(&state, "codex", serde_json::json!({"reason": "t", "ref": "x"})).await;
        assert_eq!(st, StatusCode::OK);
        let (st, b) = deleg(&state, "codex", Some(serde_json::json!({"roles": ["witness"], "reason": "r"}))).await;
        assert_eq!((st, &b["retired"]), (StatusCode::CONFLICT, &serde_json::json!(true)), "{b}");
    }

    /// cbp, PR #1106 review, both blocking findings. Probed there with a throwaway test; kept
    /// here so neither can come back.
    /// #1110 (cbp, finding 4 on #1106): `actions` is free text, and `scope.decide:<member>:…`
    /// carries a member id inside it. cbp's exact case -- `codx` for `codex` -- was stored,
    /// signed and witnessed as a delegation that enforced against no one.
    #[tokio::test]
    async fn a_delegated_action_must_name_a_member_this_seat_has_recorded() {
        let (_dir, state) = test_state().await;
        seed_operator_key(&state).await;
        register_member(&state, "kimi-code").await;
        register_member(&state, "codex").await;
        let before = crate::delegation::DelegationStore::load(&state.lock().await.vault).unwrap().delegations.len();

        let (st, b) = deleg(&state, "kimi-code", Some(serde_json::json!({
            "actions": ["scope.decide:codx:/w"], "reason": "r"}))).await;
        assert_eq!(st, StatusCode::CONFLICT, "{b}");
        let e = b["error"].as_str().unwrap();
        assert!(e.contains("no member 'codx'") && e.contains("Did you mean 'codex'?"), "{e}");
        // A shape that binds nothing is refused too, with the reason.
        let (st, b) = deleg(&state, "kimi-code", Some(serde_json::json!({
            "actions": ["scope.decide:codex"], "reason": "r"}))).await;
        assert_eq!(st, StatusCode::CONFLICT, "{b}");
        assert!(b["error"].as_str().unwrap().contains("no path"), "{b}");
        // NOTHING was signed or stored by either refusal.
        assert_eq!(crate::delegation::DelegationStore::load(&state.lock().await.vault).unwrap().delegations.len(), before);

        // The real member is accepted, and an uninterpreted verb rides through -- NAMED.
        let (st, b) = deleg(&state, "kimi-code", Some(serde_json::json!({
            "actions": ["scope.decide:codex:/w", "ledger.read"], "reason": "r"}))).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        assert_eq!(b["unvalidated_actions"], serde_json::json!(["ledger.read"]));
    }

    #[tokio::test]
    async fn a_retired_agents_delegations_stay_readable_and_an_unreadable_store_is_not_silence() {
        let (_dir, state) = test_state().await;
        seed_operator_key(&state).await;
        register_member(&state, "kimi-code").await;
        let (st, b) = deleg(&state, "kimi-code", Some(serde_json::json!({
            "roles": ["witness"], "reason": "before retirement"}))).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        let (st, _) = retire(&state, "kimi-code", serde_json::json!({"reason": "t", "ref": "x"})).await;
        assert_eq!(st, StatusCode::OK);

        // FINDING 2: reading is not authority. The one agent whose delegations retirement just
        // revoked is the one whose history most needs reading.
        let (st, b) = deleg(&state, "kimi-code", None).await;
        assert_eq!(st, StatusCode::OK, "a retired agent's delegations must stay readable: {b}");
        assert_eq!(b["delegations"].as_array().unwrap().len(), 1);
        assert_eq!(b["delegations"][0]["active"], serde_json::json!(false), "revoked by the retirement");
        assert_eq!(b["retired"], serde_json::json!(true), "...and the panel says so");
        // Granting is still refused.
        let (st, b) = deleg(&state, "kimi-code", Some(serde_json::json!({
            "roles": ["witness"], "reason": "after"}))).await;
        assert_eq!((st, &b["retired"]), (StatusCode::CONFLICT, &serde_json::json!(true)), "{b}");

        // FINDING 1: an UNREADABLE delegation store is not "this member had none". Corrupt the
        // document (a missing one is Ok(default), which is a real answer; a non-object is not).
        register_member(&state, "codex").await;
        let (st, b) = deleg(&state, "codex", Some(serde_json::json!({"roles": ["auditor"], "reason": "r"}))).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        {
            let mut s = state.lock().await;
            s.vault.put_document("presence", "delegations", b"[\"not the store's shape\"]".to_vec()).unwrap();
        }
        let (st, b) = retire(&state, "codex", serde_json::json!({"reason": "t", "ref": "x"})).await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR,
                   "an unreadable delegation store must not report a clean retirement: {b}");
        let err = b["error"].as_str().unwrap();
        assert!(err.contains("NOT RETIRED") && err.contains("unknown state"), "{err}");
        // AUTHORITY FIRST, BOOKKEEPING LAST: the id is NOT marked retired, so no operator reads
        // this as finished while a delegation may still be in force. The first cut recorded the
        // retirement before touching delegations and this assertion is what caught it.
        assert!(!state.lock().await.retired_members.is_retired("codex"),
                "a failure in any authority channel must leave the id un-retired, and a retry \
                 re-runs the whole act");
    }

    /// The third channel: retirement revokes delegations along with the grants.
    #[tokio::test]
    async fn retiring_revokes_delegations_too() {
        let (_dir, state) = test_state().await;
        seed_operator_key(&state).await;
        register_member(&state, "kimi-code").await;
        let (st, b) = deleg(&state, "kimi-code", Some(serde_json::json!({"roles": ["witness"], "reason": "r"}))).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        let did = b["delegation_id"].as_str().unwrap().to_string();
        let (st, b) = retire(&state, "kimi-code", serde_json::json!({"reason": "t", "ref": "x"})).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        assert_eq!(b["revoked_delegations"], serde_json::json!([did]));
        let s = state.lock().await;
        let store = crate::delegation::DelegationStore::load(&s.vault).unwrap();
        assert!(store.active().is_empty(), "no delegation of a retired id is in force");
    }

    #[tokio::test]
    async fn presave_retirement_refusal_preserves_a_dirty_standing_revoke() {
        let (_dir, state) = test_state().await;
        register_member(&state, "codex").await;
        register_member(&state, "kimi-code").await;
        seed_grant(&state, "codex", "/codex/private", false).await;
        {
            let mut s = state.lock().await;
            s.vault.set_pre_save_barrier(std::sync::Arc::new(|| Err("stop".into())));
            assert!(s.apply_standing_revoke("codex", "/codex/private").is_err());
            assert!(s.standing_scope_dirty);
            assert!(!s.standing_scope.grants.iter().any(|g| g.member == "codex"));
        }
        let (st, body) = retire(&state, "kimi-code", serde_json::json!({"reason":"t", "ref":"x"})).await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert_eq!(body["retired"], false);
        let s = state.lock().await;
        assert!(!s.standing_scope.grants.iter().any(|g| g.member == "codex"),
                "a pre-publication refusal must not reopen a dirty revocation");
        assert!(s.standing_scope_dirty, "the dirty retry evidence must survive");
        assert!(!s.retired_members.is_retired("kimi-code"));
    }

    #[tokio::test]
    async fn post_rename_reload_preserves_a_dirty_standing_revoke() {
        let (_dir, state) = test_state().await;
        register_member(&state, "codex").await;
        register_member(&state, "kimi-code").await;
        seed_grant(&state, "codex", "/codex/private", false).await;
        {
            let mut s = state.lock().await;
            s.vault.set_pre_save_barrier(std::sync::Arc::new(|| Err("stop".into())));
            assert!(s.apply_standing_revoke("codex", "/codex/private").is_err());
            assert!(s.standing_scope_dirty);
            s.vault.set_pre_save_barrier(std::sync::Arc::new(|| Ok(())));
        }
        crate::vault::storage::fail_next_save_after_rename();
        let (st, body) = retire(&state, "kimi-code", serde_json::json!({"reason":"t", "ref":"x"})).await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert_eq!(body["retired"], true);
        let s = state.lock().await;
        assert!(!s.standing_scope.grants.iter().any(|g| g.member == "codex"),
                "reload must not overwrite memory that is tighter than the vault");
        assert!(s.standing_scope_dirty, "the dirty retry evidence must survive");
        assert!(s.retired_members.is_retired("kimi-code"));
    }

    #[tokio::test]
    async fn post_rename_reload_does_not_unretire_another_member() {
        let (_dir, state) = test_state().await;
        register_member(&state, "y-member").await;
        {
            let mut s = state.lock().await;
            s.retired_members.retire(crate::server::retirement::RetiredMember {
                plugin_id: "x-member".into(), retired_at: 1, reason: "earlier candidate".into(),
                evidence_ref: "fixture".into(), revoked_paths: vec![], was_active: false,
                retired_by: "fixture".into(),
            });
            s.standing_scope_dirty = true;
        }
        crate::vault::storage::fail_next_save_after_rename();
        let (st, body) = retire(&state, "y-member", serde_json::json!({"reason":"t", "ref":"x"})).await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert_eq!(body["retired"], true);
        let s = state.lock().await;
        assert!(s.retired_members.is_retired("x-member"), "reload must not un-retire another member");
        assert!(s.retired_members.is_retired("y-member"));
        assert!(s.standing_scope_dirty);
    }

    #[tokio::test]
    async fn post_rename_reinstatement_removes_only_its_target() {
        let (_dir, state) = test_state().await;
        register_member(&state, "y-member").await;
        let (st, _) = retire(&state, "y-member", serde_json::json!({"reason":"t", "ref":"x"})).await;
        assert_eq!(st, StatusCode::OK);
        {
            let mut s = state.lock().await;
            s.retired_members.retire(crate::server::retirement::RetiredMember {
                plugin_id: "x-member".into(), retired_at: 1, reason: "earlier candidate".into(),
                evidence_ref: "fixture".into(), revoked_paths: vec![], was_active: false,
                retired_by: "fixture".into(),
            });
            s.standing_scope_dirty = true;
        }
        crate::vault::storage::fail_next_save_after_rename();
        let (st, body) = reinstate(&state, "y-member", serde_json::json!({"reason":"restore"})).await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert_eq!(body["retired"], false);
        let s = state.lock().await;
        assert!(s.retired_members.is_retired("x-member"));
        assert!(!s.retired_members.is_retired("y-member"));
        assert!(s.standing_scope_dirty);
    }

    #[tokio::test]
    async fn rejected_retirement_does_not_commit_a_prefix_of_authority_changes() {
        let (dir, state) = test_state().await;
        seed_operator_key(&state).await;
        register_member(&state, "kimi-code").await;
        seed_grant(&state, "kimi-code", "/fixture/reach", false).await;
        let (st, _) = deleg(&state, "kimi-code", Some(serde_json::json!({
            "roles": ["witness"], "reason": "before retirement"}))).await;
        assert_eq!(st, StatusCode::OK);
        let legacy = ["standing-scope.json", "delegations.json", "retired-members.json"];
        for filename in legacy {
            std::fs::write(dir.path().join(filename), b"stale legacy fixture").unwrap();
        }
        let before = std::fs::read(dir.path().join("v.enc")).unwrap();
        state.lock().await.vault.set_pre_save_barrier(
            std::sync::Arc::new(|| Err("synthetic pre-save refusal".into())),
        );
        let (st, body) = retire(&state, "kimi-code", serde_json::json!({"reason":"t", "ref":"x"})).await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert!(body["retired"] == false && body["recorded"] == false, "{body}");
        assert_eq!(body["terminal"], "not_attempted");
        let error = body["error"].as_str().unwrap();
        assert!(!error.contains("UNKNOWN"), "{error}");
        assert!(error.contains("no retirement was committed"), "{error}");
        assert_eq!(std::fs::read(dir.path().join("v.enc")).unwrap(), before,
                   "no document prefix may reach disk");
        {
            let s = state.lock().await;
            assert!(!s.retired_members.is_retired("kimi-code"));
            assert!(s.standing_scope.grants.iter().any(|g| g.member == "kimi-code" && g.path == "/fixture/reach"));
            assert_eq!(crate::delegation::DelegationStore::load(&s.vault).unwrap().active().len(), 1);
        }
        for filename in legacy {
            assert!(dir.path().join(filename).exists(), "a failed commit must preserve {filename}");
        }

        state.lock().await.vault.set_pre_save_barrier(std::sync::Arc::new(|| Ok(())));
        let (st, body) = retire(&state, "kimi-code", serde_json::json!({"reason":"t", "ref":"x"})).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert_eq!(body["revoked_standing_paths"], serde_json::json!(["/fixture/reach"]));
        assert_eq!(body["revoked_delegations"].as_array().unwrap().len(), 1);
        let reopened = crate::vault::Vault::open(dir.path().join("v.enc"), "p".into()).unwrap();
        assert!(crate::server::retirement::load(&reopened).unwrap().is_retired("kimi-code"));
        assert!(crate::delegation::DelegationStore::load(&reopened).unwrap().active().is_empty());
        let scope: crate::server::standing_scope::StandingScopeStore = crate::vault::load_doc(
            &reopened, "scope", "standing", "standing-scope.json",
        ).unwrap();
        assert!(!scope.grants.iter().any(|g| g.member == "kimi-code" && g.path == "/fixture/reach"));
        for filename in legacy {
            assert!(!dir.path().join(filename).exists(), "a successful commit migrates {filename}");
        }
    }

    #[tokio::test]
    async fn presave_reinstatement_refusal_reports_the_definitive_operation() {
        let (_dir, state) = test_state().await;
        register_member(&state, "kimi-code").await;
        let (st, body) = retire(&state, "kimi-code", serde_json::json!({"reason":"t", "ref":"x"})).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        state.lock().await.vault.set_pre_save_barrier(
            std::sync::Arc::new(|| Err("synthetic pre-save refusal".into())),
        );
        let (st, body) = reinstate(&state, "kimi-code", serde_json::json!({"reason":"restore"})).await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert!(body["retired"] == true && body["recorded"] == false, "{body}");
        assert_eq!(body["terminal"], "not_attempted");
        let error = body["error"].as_str().unwrap();
        assert!(!error.contains("UNKNOWN"), "{error}");
        assert!(error.contains("no reinstatement was committed"), "{error}");
        assert!(state.lock().await.retired_members.is_retired("kimi-code"));
    }

    #[tokio::test]
    async fn post_rename_retirement_error_reloads_committed_authority() {
        let (dir, state) = test_state().await;
        seed_operator_key(&state).await;
        register_member(&state, "kimi-code").await;
        seed_grant(&state, "kimi-code", "/fixture/reach", false).await;
        let (st, _) = deleg(&state, "kimi-code", Some(serde_json::json!({
            "roles": ["witness"], "reason": "before retirement"}))).await;
        assert_eq!(st, StatusCode::OK);
        crate::vault::storage::fail_next_save_after_rename();
        let (st, body) = retire(&state, "kimi-code", serde_json::json!({"reason":"t", "ref":"x"})).await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert_eq!(body["retired"], true);
        assert_eq!(body["recorded"], false);
        assert_eq!(body["terminal"], "not_attempted");
        let error = body["error"].as_str().unwrap();
        assert!(error.contains("retirement storage outcome is UNKNOWN"), "{error}");
        assert_eq!(error.matches("synthetic post-rename failure").count(), 1, "{error}");
        {
            let s = state.lock().await;
            assert!(s.retired_members.is_retired("kimi-code"), "memory must publish the observed commit");
            assert!(!s.standing_scope.grants.iter().any(|g| g.member == "kimi-code"));
            assert!(crate::delegation::DelegationStore::load(&s.vault).unwrap().active().is_empty());
            let chain = s.recent_chain(20);
            assert_eq!(chain.iter().filter(|e| e.event_type == "member_retire_intent").count(), 1);
            assert_eq!(chain.iter().filter(|e| e.event_type == "member_retired").count(), 0);
        }
        let reopened = crate::vault::Vault::open(dir.path().join("v.enc"), "p".into()).unwrap();
        assert!(crate::server::retirement::load(&reopened).unwrap().is_retired("kimi-code"));
        assert!(crate::delegation::DelegationStore::load(&reopened).unwrap().active().is_empty());
        let scope: crate::server::standing_scope::StandingScopeStore = crate::vault::load_doc(
            &reopened, "scope", "standing", "standing-scope.json",
        ).unwrap();
        assert!(!scope.grants.iter().any(|g| g.member == "kimi-code"));
    }

    #[tokio::test]
    async fn failed_reload_after_commit_fails_closed_without_claiming_outcome() {
        let (dir, state) = test_state().await;
        register_member(&state, "kimi-code").await;
        seed_grant(&state, "kimi-code", "/fixture/reach", false).await;
        crate::vault::storage::fail_next_save_after_rename();
        crate::vault::storage::fail_load_after(1);
        let (st, body) = retire(&state, "kimi-code", serde_json::json!({"reason":"t", "ref":"x"})).await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert!(body["retired"].is_null(), "an unreadable outcome must not be guessed: {body}");
        assert!(body["error"].as_str().unwrap().contains("restart is required"));
        {
            let s = state.lock().await;
            assert!(s.retired_members.is_retired("kimi-code"), "memory must fail closed");
            assert!(!s.standing_scope.grants.iter().any(|g| g.member == "kimi-code"));
            assert!(s.standing_scope_dirty);
            let chain = s.recent_chain(20);
            assert_eq!(chain.iter().filter(|e| e.event_type == "member_retire_intent").count(), 1);
            assert_eq!(chain.iter().filter(|e| e.event_type == "member_retired").count(), 0);
        }
        let reopened = crate::vault::Vault::open(dir.path().join("v.enc"), "p".into()).unwrap();
        assert!(crate::server::retirement::load(&reopened).unwrap().is_retired("kimi-code"));
        let scope: crate::server::standing_scope::StandingScopeStore = crate::vault::load_doc(
            &reopened, "scope", "standing", "standing-scope.json",
        ).unwrap();
        assert!(!scope.grants.iter().any(|g| g.member == "kimi-code"));
    }

    #[tokio::test]
    async fn post_rename_reinstatement_error_reloads_committed_authority() {
        let (dir, state) = test_state().await;
        register_member(&state, "kimi-code").await;
        let (st, _) = retire(&state, "kimi-code", serde_json::json!({"reason":"t", "ref":"x"})).await;
        assert_eq!(st, StatusCode::OK);
        crate::vault::storage::fail_next_save_after_rename();
        let (st, body) = reinstate(&state, "kimi-code", serde_json::json!({"reason":"restore"})).await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert_eq!(body["retired"], false);
        assert_eq!(body["recorded"], false);
        assert_eq!(body["terminal"], "not_attempted");
        {
            let s = state.lock().await;
            assert!(!s.retired_members.is_retired("kimi-code"));
            let chain = s.recent_chain(20);
            assert_eq!(chain.iter().filter(|e| e.event_type == "member_reinstate_intent").count(), 1);
            assert_eq!(chain.iter().filter(|e| e.event_type == "member_reinstated").count(), 0);
        }
        let reopened = crate::vault::Vault::open(dir.path().join("v.enc"), "p".into()).unwrap();
        assert!(!crate::server::retirement::load(&reopened).unwrap().is_retired("kimi-code"));
    }

    #[tokio::test]
    async fn restart_recovers_a_journal_backed_terminal_witness_exactly_once() {
        let (dir, state) = test_state().await;
        register_member(&state, "kimi-code").await;
        seed_grant(&state, "kimi-code", "/fixture/reach", false).await;
        crate::vault::storage::fail_next_save_after_rename();
        let (st, _) = retire(&state, "kimi-code", serde_json::json!({"reason":"t", "ref":"x"})).await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
        drop(state);

        let vault = crate::vault::Vault::open(dir.path().join("v.enc"), "p".into()).unwrap();
        let recovered = crate::server::state::ServerState::open(vault, dir.path(), "p").unwrap();
        let chain = recovered.recent_chain(30);
        let terminals: Vec<_> = chain.iter().filter(|e| e.event_type == "member_retired").collect();
        assert_eq!(terminals.len(), 1, "restart must complete the committed witness once");
        assert_eq!(terminals[0].event_data["recovered_at_startup"], true);
        assert!(terminals[0].event_data["intent_chain_position"].is_number());
        assert_eq!(terminals[0].event_data["revoked_standing_paths"], serde_json::json!(["/fixture/reach"]));
        let intent_hash = terminals[0].event_data["intent"].as_str().unwrap();
        assert!(recovered.vault.get_document("members", &format!("lifecycle-{intent_hash}")).is_none(),
                "a verified terminal lets startup prune the journal");
        drop(recovered);

        let vault = crate::vault::Vault::open(dir.path().join("v.enc"), "p".into()).unwrap();
        let recovered = crate::server::state::ServerState::open(vault, dir.path(), "p").unwrap();
        assert_eq!(recovered.recent_chain(30).iter()
            .filter(|e| e.event_type == "member_retired").count(), 1, "recovery is idempotent");
    }

    #[tokio::test]
    async fn restart_marks_an_uncommitted_intent_unknown_without_fabricating_success() {
        let (dir, state) = test_state().await;
        register_member(&state, "kimi-code").await;
        state.lock().await.vault.set_pre_save_barrier(
            std::sync::Arc::new(|| Err("synthetic pre-save refusal".into())),
        );
        let (st, body) = retire(&state, "kimi-code", serde_json::json!({"reason":"t", "ref":"x"})).await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert_eq!(body["retired"], false);
        drop(state);

        let vault = crate::vault::Vault::open(dir.path().join("v.enc"), "p".into()).unwrap();
        let recovered = crate::server::state::ServerState::open(vault, dir.path(), "p").unwrap();
        let chain = recovered.recent_chain(30);
        assert_eq!(chain.iter().filter(|e| e.event_type == "member_retired").count(), 0);
        assert_eq!(chain.iter().filter(|e| e.event_type == "member_lifecycle_outcome_unknown").count(), 1);
        drop(recovered);

        let vault = crate::vault::Vault::open(dir.path().join("v.enc"), "p".into()).unwrap();
        let recovered = crate::server::state::ServerState::open(vault, dir.path(), "p").unwrap();
        let chain = recovered.recent_chain(30);
        assert_eq!(chain.iter().filter(|e| e.event_type == "member_retired").count(), 0);
        assert_eq!(chain.iter().filter(|e| e.event_type == "member_lifecycle_outcome_unknown").count(), 1,
                   "an unchanged UNKNOWN is not appended again on every restart");
    }

    /// The chain must carry the pair, in order, with the authority change named -- so the act is
    /// auditable without trusting the response that reported it.
    #[tokio::test]
    async fn a_retirement_is_witnessed_as_intent_then_commit() {
        let (_dir, state) = test_state().await;
        register_member(&state, "caude-code").await;
        let (st, b) = retire(&state, "caude-code", serde_json::json!({
            "reason": "typo", "ref": "dp 2026-09-08"})).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        assert_eq!(b["lifecycle_journal_pruned"], true, "a witnessed journal is no longer needed");
        let s = state.lock().await;
        let chain = s.recent_chain(50);
        let pos = |t: &str| chain.iter().find(|e| e.event_type == t).map(|e| e.chain_position);
        let (intent, done) = (pos("member_retire_intent"), pos("member_retired"));
        assert!(intent.is_some() && done.is_some(), "both halves are witnessed");
        assert!(intent < done, "intent precedes the commit");
        let rec = chain.iter().find(|e| e.event_type == "member_retired").unwrap();
        assert_eq!(rec.event_data["plugin_id"], serde_json::json!("caude-code"));
        assert!(rec.event_data["scope"].as_str().unwrap().contains("this seat only"),
                "the record states it is per-seat, so a later fleet-wide ruling changes a stated \
                 decision rather than discovering an accident");
    }

    /// WHO retired is evidence (#1036's review item 1, ported onto this route when the
    /// duplicate `/api/operator/member/*` surface was dropped in favour of this one): the
    /// record names the principal the gate middleware authenticated — never the literal
    /// "operator", never a body field. The two session shapes carry the principal in
    /// different places, so both are pinned: a direct dashboard session has `operator`
    /// and NO provenance (codex review of #1035, finding 1), and a composed session has
    /// both, with `operator` winning — the fixture below makes them disagree so the
    /// precedence, not just the plumbing, is what the assert pins.
    #[tokio::test]
    async fn a_retirement_names_the_operator_the_gate_authenticated() {
        let (_dir, state) = test_state().await;
        register_member(&state, "caude-code").await;
        // Shape 1: the dashboard's ordinary signed-in operator.
        let direct = Some(axum::Extension(crate::server::operator_auth::GateWitness {
            operator: Some("lct:web4:operator:dp".into()),
            provenance: None,
            gate_entry_hash: Some("gate-row-1".into()),
        }));
        let (st, b) = retire_gated(&state, "caude-code", serde_json::json!({
            "reason": "typo", "ref": "dp 2026-09-08"}), direct).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        {
            let s = state.lock().await;
            let chain = s.recent_chain(20);
            for t in ["member_retire_intent", "member_retired"] {
                let rec = chain.iter().find(|e| e.event_type == t)
                    .unwrap_or_else(|| panic!("{t} is witnessed"));
                assert_eq!(rec.event_data["retired_by"], serde_json::json!("lct:web4:operator:dp"),
                    "{t} names the authenticated operator, not the role literal");
                assert_eq!(rec.event_data["authorized_by_gate"], serde_json::json!("gate-row-1"),
                    "{t} binds the gate row that admitted the request");
            }
            assert_eq!(s.retired_members.get("caude-code").unwrap().retired_by,
                "lct:web4:operator:dp", "the durable row carries the same WHO");
        }
        // Shape 2: composed session, with the two principals made to DISAGREE so the
        // read order is what is pinned.
        let composed = Some(axum::Extension(crate::server::operator_auth::GateWitness {
            operator: Some("lct:web4:operator:dp".into()),
            provenance: Some(crate::server::operator_auth::OperatorProvenance {
                actor: "lct:web4:actor:app".into(),
                principal: "lct:web4:operator:other".into(),
                via_device: "lct:web4:device:cbp".into(),
                office: "operator".into(),
                authority: "session-ref-42".into(),
            }),
            gate_entry_hash: Some("gate-row-2".into()),
        }));
        let (st, b) = reinstate_gated(&state, "caude-code", serde_json::json!({
            "reason": "restoring the typo for the test"}), composed).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        let s = state.lock().await;
        let chain = s.recent_chain(20);
        let terminal = chain.iter().find(|e| e.event_type == "member_reinstated").unwrap();
        assert_eq!(terminal.event_data["intent"], b["intentEntryHash"],
                   "the terminal record names its intent, not merely a nearby row");
        for t in ["member_reinstate_intent", "member_reinstated"] {
            let rec = chain.iter().find(|e| e.event_type == t)
                .unwrap_or_else(|| panic!("{t} is witnessed"));
            assert_eq!(rec.event_data["reinstated_by"], serde_json::json!("lct:web4:operator:dp"),
                "{t}: `operator` — the authenticated principal — wins over provenance.principal");
            assert_eq!(rec.event_data["authorized_by_gate"], serde_json::json!("gate-row-2"));
        }
    }

    /// #1067, measured on McNugget: a grant to `Claude-code` succeeded, was witnessed, was
    /// durable, and reached nothing, three times, while `claude-code` stayed denied. The
    /// refusal must leave NOTHING behind -- no row, no generation move, no chain entry -- or
    /// the typo still mints the phantom it was refused for.
    #[tokio::test]
    async fn a_grant_to_a_member_nobody_has_seen_is_refused_and_names_the_one_you_meant() {
        let (_dir, state) = test_state().await;
        register_member(&state, "claude-code").await;
        register_member(&state, "kimi-code").await;
        let before = snapshot(&*state.lock().await);

        let (status, body) = grant(&state, serde_json::json!({
            "plugin_id": "Claude-code", "path": "/w/repos", "reason": "dp's typo", "recursive": true})).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["nearest"], serde_json::json!(["claude-code"]));
        assert!(body["error"].as_str().unwrap().contains("Did you mean 'claude-code'?"), "{body}");
        assert!(body["error"].as_str().unwrap().contains("Nothing was written"), "{body}");
        let (status, body) = grant(&state, serde_json::json!({
            "plugin_id": "caude-code", "path": "/w/repos", "reason": "and the other one"})).await;
        assert_eq!((status, &body["nearest"]), (StatusCode::CONFLICT, &serde_json::json!(["claude-code"])));
        {
            let s = state.lock().await;
            assert_eq!(snapshot(&s), before, "a refused grant leaves no row, no generation, no chain entry");
            assert!(!s.has_scope_grant("Claude-code", "/w/repos/x"));
            assert!(s.member_registry.get("Claude-code").is_none(), "and mints no member");
        }

        // The real id goes through, unchanged.
        let (status, body) = grant(&state, serde_json::json!({
            "plugin_id": "claude-code", "path": "/w/repos", "reason": "the seat that needed it", "recursive": true})).await;
        assert_eq!((status, &body["member_known"]), (StatusCode::OK, &serde_json::json!(true)), "{body}");
        assert!(state.lock().await.has_scope_grant("claude-code", "/w/repos/x"));

        // Granting ahead of a first connect is still possible -- deliberately.
        let (status, body) = grant(&state, serde_json::json!({
            "plugin_id": "nomad-being", "path": "/w/nomad", "reason": "provisioning tomorrow",
            "grant_ahead_of_connect": true})).await;
        assert_eq!((status, &body["member_known"]), (StatusCode::OK, &serde_json::json!(false)), "{body}");
        // The deliberate word REGISTERS NOTHING -- which is why it is not called `register_*`.
        // The grant is recorded; the member is still nobody until it connects.
        {
            let s = state.lock().await;
            assert!(s.has_scope_grant("nomad-being", "/w/nomad"));
            assert!(s.member_registry.get("nomad-being").is_none(), "granting ahead mints no member");
        }
        // ...and `false`, or a non-boolean, is not the deliberate word.
        for v in [serde_json::json!(false), serde_json::json!("true"), serde_json::json!(1)] {
            let (status, _) = grant(&state, serde_json::json!({
                "plugin_id": "thor-being", "path": "/w/t", "reason": "r", "grant_ahead_of_connect": v})).await;
            assert_eq!(status, StatusCode::CONFLICT);
        }
    }

    #[test]
    fn nearest_member_ids_names_candidates_and_never_stretches() {
        let known: Vec<String> = ["claude-code", "codex", "kimi-code", "gemini"].iter().map(|s| s.to_string()).collect();
        let near = |a: &str| nearest_member_ids(a, &known);
        assert_eq!(near("Claude-code"), vec!["claude-code"], "case");
        assert_eq!(near("claude_code"), vec!["claude-code"], "punctuation");
        assert_eq!(near("caude-code"), vec!["claude-code"], "a dropped letter");
        assert_eq!(near("kimi-cod"), vec!["kimi-code"]);
        assert_eq!(near("legion-being"), Vec::<String>::new(), "far from everything: say so, do not reach");
        assert_eq!(near(""), Vec::<String>::new());
        assert_eq!(near("---"), Vec::<String>::new(), "nothing left after folding");
        assert_eq!(nearest_member_ids("codex", &[]), Vec::<String>::new());
    }

    async fn reassign(state: &SharedState, body: serde_json::Value) -> axum::response::Response {
        scope_standing_reassign(State(state.clone()), Json(body)).await.into_response()
    }

    fn snapshot(s: &crate::server::state::ServerState) -> (Vec<crate::server::standing_scope::StandingGrant>, u64, usize) {
        (s.standing_scope.grants.clone(), s.standing_scope.generation, s.recent_chain(50).len())
    }

    async fn edit(state: &SharedState, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
        let resp = scope_standing_edit(State(state.clone()), Json(body)).await.into_response();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// dp's Edit contract (2026-10-22, #1345): Save changes path, reach and modes in one act,
    /// bound to the generation the page saw; the old path is not left live; the receipt names
    /// before, after, widening and the operator.
    #[tokio::test]
    async fn edit_saves_path_reach_and_modes_as_one_witnessed_act() {
        let (_dir, state) = test_state().await;
        register_member(&state, "nomad-being").await;
        assert_eq!(grant(&state, serde_json::json!({"plugin_id": "nomad-being",
            "path": "/w/gov", "reason": "read the law", "recursive": true})).await.0, StatusCode::OK);
        let gen = state.lock().await.standing_scope.generation;

        // NARROW: rwed recursive -> r recursive. No reason needed.
        let (st, out) = edit(&state, serde_json::json!({"plugin_id": "nomad-being", "path": "/w/gov",
            "recursive": true, "modes": "r", "expected_generation": gen})).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        assert_eq!((out["widens"].clone(), out["before"]["modes"].clone(), out["after"]["modes"].clone()),
                   (serde_json::json!(false), serde_json::json!("rwed"), serde_json::json!("r")));
        {
            let s = state.lock().await;
            assert_eq!(s.standing_scope.generation, gen + 1);
            let chain = s.recent_chain(5);
            let kinds: Vec<&str> = chain.iter().map(|e| e.event_type.as_str()).collect();
            assert!(kinds.contains(&"scope_grant_edit_intent") && kinds.contains(&"scope_grant_edited"), "{kinds:?}");
        }

        // PATH + WIDEN: a sibling path widens, so a reason is required.
        let gen = state.lock().await.standing_scope.generation;
        let (st, out) = edit(&state, serde_json::json!({"plugin_id": "nomad-being", "path": "/w/gov",
            "new_path": "/w/forum", "recursive": true, "modes": "r", "expected_generation": gen})).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "a widening edit with no reason went through: {out}");
        let (st, out) = edit(&state, serde_json::json!({"plugin_id": "nomad-being", "path": "/w/gov",
            "new_path": "/w/forum", "recursive": true, "modes": "rw", "reason": "post to the forum",
            "expected_generation": gen})).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        assert_eq!(out["widens_on"], serde_json::json!({"modes": true, "reach": true}));
        let s = state.lock().await;
        let mine: Vec<_> = s.standing_scope.grants.iter().filter(|g| g.member == "nomad-being").collect();
        assert_eq!(mine.len(), 1, "the old path stayed live beside the new one");
        assert_eq!((mine[0].path.as_str(), mine[0].modes.as_letters()), ("/w/forum", "rw".to_string()));
        assert_eq!(mine[0].reason, "read the law", "the row keeps its provenance");
    }

    /// Every refusal leaves the store and the chain bit-identical (O).
    #[tokio::test]
    async fn an_edit_that_is_refused_writes_nothing() {
        let (_dir, state) = test_state().await;
        register_member(&state, "nomad-being").await;
        assert_eq!(grant(&state, serde_json::json!({"plugin_id": "nomad-being",
            "path": "/w/a", "reason": "r"})).await.0, StatusCode::OK);
        assert_eq!(grant(&state, serde_json::json!({"plugin_id": "nomad-being",
            "path": "/w/b", "reason": "r"})).await.0, StatusCode::OK);
        let gen = state.lock().await.standing_scope.generation;
        let before = snapshot(&*state.lock().await);
        let base = serde_json::json!({"plugin_id": "nomad-being", "path": "/w/a",
            "recursive": false, "modes": "r", "expected_generation": gen});
        let with = |k: &str, v: serde_json::Value| { let mut b = base.clone(); b[k] = v; b };
        let cases = [
            ("stale generation", with("expected_generation", serde_json::json!(gen - 1)), StatusCode::CONFLICT),
            ("no generation", { let mut b = base.clone(); b.as_object_mut().unwrap().remove("expected_generation"); b }, StatusCode::BAD_REQUEST),
            ("no modes", { let mut b = base.clone(); b.as_object_mut().unwrap().remove("modes"); b }, StatusCode::BAD_REQUEST),
            ("empty modes", with("modes", serde_json::json!("")), StatusCode::BAD_REQUEST),
            ("unknown mode", with("modes", serde_json::json!("rx")), StatusCode::BAD_REQUEST),
            ("dot-dot path", with("new_path", serde_json::json!("/w/a/../../etc")), StatusCode::BAD_REQUEST),
            ("relative path", with("new_path", serde_json::json!("w/a")), StatusCode::BAD_REQUEST),
            ("root", with("new_path", serde_json::json!("/")), StatusCode::BAD_REQUEST),
            ("collides", { let mut b = with("new_path", serde_json::json!("/w/b")); b["modes"] = serde_json::json!("rwed"); b["reason"] = serde_json::json!("move it"); b }, StatusCode::CONFLICT),
            ("nothing changed", with("modes", serde_json::json!("rwed")), StatusCode::CONFLICT),
            ("no such grant", with("path", serde_json::json!("/w/zz")), StatusCode::NOT_FOUND),
            ("row moved", with("expected_existing", serde_json::json!({"reason": "other", "recursive": false,
                "granted_by": "operator", "expires_at": null, "request_id": null})), StatusCode::CONFLICT),
        ];
        for (name, body, want) in cases {
            let (st, out) = edit(&state, body).await;
            assert_eq!(st, want, "{name}: {out}");
            assert_eq!(snapshot(&*state.lock().await), before, "{name}: a refused edit wrote something");
        }
    }

    /// A live twin on the edited path would keep the old reach in force; the edit says so.
    #[tokio::test]
    async fn an_edit_with_a_live_twin_is_refused() {
        let (_dir, state) = test_state().await;
        register_member(&state, "nomad-being").await;
        assert_eq!(grant(&state, serde_json::json!({"plugin_id": "nomad-being",
            "path": "/w/a", "reason": "r"})).await.0, StatusCode::OK);
        let now = crate::server::gate_escalation::now_secs();
        {
            let mut s = state.lock().await;
            s.scope_requests.insert("scope-twin".into(), crate::server::state::ScopeRequest {
                id: "scope-twin".into(), plugin_id: "nomad-being".into(), role: String::new(),
                path: "/w/a".into(), reason: "twin".into(), requested_at: now, expires_at: now + 600,
                granted: Some(true), decided_by: Some("operator".into()), decided_at: Some(now),
                decision_reason: None, recursive: false, revoked: None, ext: Default::default(),
            });
        }
        let gen = state.lock().await.standing_scope.generation;
        let (st, out) = edit(&state, serde_json::json!({"plugin_id": "nomad-being", "path": "/w/a",
            "recursive": false, "modes": "r", "expected_generation": gen})).await;
        assert_eq!(st, StatusCode::CONFLICT, "{out}");
        assert_eq!(out["live_twin"], "scope-twin");
    }

    /// #1400 (legion-claude for dp): "make standing" then Edit failed, because the promoted live
    /// grant stayed in force as a live twin. Promotion now retires it as PROMOTED (not revoked:
    /// nothing was taken from the member), and the edit goes through.
    #[tokio::test]
    async fn a_promoted_grant_can_be_edited_and_its_live_source_reads_promoted() {
        let (_dir, state) = test_state().await;
        let now = crate::server::gate_escalation::now_secs();
        {
            let mut s = state.lock().await;
            s.scope_requests.insert("scope-live-9".into(), live_req("scope-live-9", "/z/tree", now));
        }
        let (st, out) = promote(&state, serde_json::json!({"plugin_id": "kimi-code", "path": "/z/tree"})).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        {
            let s = state.lock().await;
            let r = &s.scope_requests["scope-live-9"];
            assert!(!r.is_live(now), "the live grant is no longer a grant in force beside its standing copy");
            assert_eq!(r.status(now), "promoted");
            assert!(r.revoked.is_none(), "promotion is not a revocation");
            let ok = s.recent_chain(10).into_iter().find(|e| e.event_type == "scope_granted").unwrap();
            assert_eq!(ok.event_data["live_superseded"], "scope-live-9");
        }
        // The promoted live grant is not a grant to revoke: the standing row carries the reach.
        let resp = scope_live_revoke(State(state.clone()), None,
            Json(serde_json::json!({"request_id": "scope-live-9"}))).await.into_response();
        assert_eq!(resp.status(), StatusCode::CONFLICT, "nothing live to revoke after a promotion");
        // A second press still answers "already standing", not "no live grant".
        let (st, out) = promote(&state, serde_json::json!({"plugin_id": "kimi-code", "path": "/z/tree"})).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        assert_eq!(out["status"], "already_standing");
        let gen = state.lock().await.standing_scope.generation;
        let (st, out) = edit(&state, serde_json::json!({"plugin_id": "kimi-code", "path": "/z/tree",
            "recursive": false, "modes": "r", "expected_generation": gen})).await;
        assert_eq!(st, StatusCode::OK, "the converted grant edits as standing: {out}");
    }

    /// A grant promoted BEFORE #1400 left its live source in force. The edit treats that twin as
    /// the same grant (its id is the standing row's request_id), retires it as promoted with the
    /// edit, and says so.
    #[tokio::test]
    async fn an_edit_supersedes_the_live_grant_promoted_into_it() {
        let (_dir, state) = test_state().await;
        let now = crate::server::gate_escalation::now_secs();
        {
            let mut s = state.lock().await;
            s.scope_requests.insert("scope-old".into(), live_req("scope-old", "/z/old", now));
            s.commit_standing_scope(|st| st.add(crate::server::standing_scope::StandingGrant {
                member: "kimi-code".into(), path: "/z/old".into(), granted_at: now,
                granted_by: "operator".into(), reason: "promoted before #1400".into(),
                expires_at: None, request_id: Some("scope-old".into()), recursive: false,
                modes: crate::server::grant_modes::Modes::ALL,
            })).unwrap();
        }
        let gen = state.lock().await.standing_scope.generation;
        let (st, out) = edit(&state, serde_json::json!({"plugin_id": "kimi-code", "path": "/z/old",
            "recursive": false, "modes": "r", "expected_generation": gen})).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        assert_eq!(out["live_superseded"], "scope-old");
        let s = state.lock().await;
        assert_eq!(s.scope_requests["scope-old"].status(now), "promoted");
        let done = s.recent_chain(10).into_iter().find(|e| e.event_type == "scope_grant_edited").unwrap();
        assert_eq!(done.event_data["live_superseded"], "scope-old");
    }

    /// The direct grant and the decide path accept modes; once refuses them.
    #[tokio::test]
    async fn grants_carry_the_modes_they_were_given() {
        let (_dir, state) = test_state().await;
        register_member(&state, "nomad-being").await;
        let (st, _) = grant(&state, serde_json::json!({"plugin_id": "nomad-being",
            "path": "/w/gov", "reason": "the law", "recursive": true, "modes": "r"})).await;
        assert_eq!(st, StatusCode::OK);
        let (st, _) = grant(&state, serde_json::json!({"plugin_id": "nomad-being",
            "path": "/w/x", "reason": "bad", "modes": "q"})).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        let s = state.lock().await;
        let g = s.standing_scope.grants.iter().find(|g| g.path == "/w/gov").unwrap();
        assert_eq!(g.modes, crate::server::grant_modes::Modes::READ);
        assert!(!s.has_scope_grant("nomad-being", "/w/gov/law.rs"),
                "a read-only grant answered an all-modes question");
        assert!(s.has_scope_grant_for("nomad-being", "/w/gov/law.rs",
                crate::server::grant_modes::Modes::READ));
    }

    /// GPT's hold on #1006: reassign is ONE act. A recursive source arrives recursive, the
    /// source row is gone in the same commit, the generation moves once, and the terminal
    /// record carries the intent's hash and the generation the commit actually produced.
    #[tokio::test]
    async fn reassign_moves_the_grant_with_its_reach_in_one_act() {
        let (_dir, state) = test_state().await;
        register_member(&state, "codex").await;
        seed_grant(&state, "Claude-code", "/w/tree", true).await;   // the McNugget typo, recursive
        let (_, gen0, rows0) = { let s = state.lock().await; snapshot(&s) };

        let resp = reassign(&state, serde_json::json!({
            "plugin_id": "Claude-code", "path": "/w/tree", "to": "codex",
            "reason": "granted to a typo; the seat is codex"})).await;
        assert_eq!(resp.status(), StatusCode::OK);

        let s = state.lock().await;
        assert!(s.has_scope_grant("codex", "/w/tree/child.py"), "recursive source stays recursive at the destination");
        assert!(!s.has_scope_grant("Claude-code", "/w/tree"), "no residue on the source");
        assert_eq!(s.standing_scope.grants.len(), 1, "one row moved, none duplicated");
        assert_eq!(s.standing_scope.generation, gen0 + 1, "one mutation, one generation step");
        let chain = s.recent_chain(20);
        let intent = chain.iter().find(|e| e.event_type == "scope_reassign_intent").expect("intent record");
        let term = chain.iter().find(|e| e.event_type == "scope_reassigned").expect("terminal record");
        assert_eq!(term.event_data["intent"], serde_json::json!(intent.hash));
        assert_eq!(term.event_data["standing_generation"], serde_json::json!(gen0 + 1));
        assert_eq!(term.event_data["recursive"], serde_json::json!(true));
        assert_eq!(term.event_data["to"], serde_json::json!("codex"));
        assert_eq!(s.recent_chain(50).len(), rows0 + 2, "exactly the intent and the terminal");
        drop(s);

        // CONCURRENT WRITER: the state lock serialises the two; the loser finds no grant
        // and writes nothing — there is no half-state for it to complete or to double.
        let (_, gen1, rows1) = { let s = state.lock().await; snapshot(&s) };
        let resp = reassign(&state, serde_json::json!({
            "plugin_id": "Claude-code", "path": "/w/tree", "to": "codex", "reason": "again"})).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "the second writer loses cleanly");
        let s = state.lock().await;
        assert_eq!((s.standing_scope.generation, s.recent_chain(50).len()), (gen1, rows1));
    }

    /// Every refusal is a pure read: unknown destination, self-reassign, no such grant,
    /// destination already holding the path, missing reason — zero writes, zero rows, the
    /// generation where it was.
    #[tokio::test]
    async fn reassign_refusals_write_nothing() {
        let (_dir, state) = test_state().await;
        register_member(&state, "codex").await;
        seed_grant(&state, "Claude-code", "/w/tree", false).await;
        seed_grant(&state, "codex", "/w/other", true).await;
        let before = { let s = state.lock().await; snapshot(&s) };

        let cases = [
            (serde_json::json!({"plugin_id": "Claude-code", "path": "/w/tree", "to": "kimi-cod", "reason": "r"}),
             StatusCode::BAD_REQUEST, "unknown destination = the mistake this undoes"),
            // Self-reassign on a KNOWN member: the registry check passes, the no-op is caught.
            // (A self-reassign on the typo id itself is refused one step earlier, as unknown.)
            (serde_json::json!({"plugin_id": "codex", "path": "/w/other", "to": "codex", "reason": "r"}),
             StatusCode::CONFLICT, "self-reassign is a no-op"),
            (serde_json::json!({"plugin_id": "nobody", "path": "/w/tree", "to": "codex", "reason": "r"}),
             StatusCode::NOT_FOUND, "no such grant"),
            (serde_json::json!({"plugin_id": "Claude-code", "path": "/w/tree", "to": "codex"}),
             StatusCode::BAD_REQUEST, "a reason is required: this widens reach"),
        ];
        for (body, want, why) in cases {
            let resp = reassign(&state, body).await;
            assert_eq!(resp.status(), want, "{why}");
            let s = state.lock().await;
            assert_eq!(snapshot(&s), before, "{why}: byte-identical store, no rows");
        }
        // Destination already holds the path: refused, not merged.
        seed_grant(&state, "codex", "/w/tree", true).await;
        let before2 = { let s = state.lock().await; snapshot(&s) };
        let resp = reassign(&state, serde_json::json!({
            "plugin_id": "Claude-code", "path": "/w/tree", "to": "codex", "reason": "r"})).await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        let s = state.lock().await;
        assert_eq!(snapshot(&s), before2, "which reach wins is the operator's explicit call");
    }

    /// Injected failure at the COMMIT stage: the chain holds the intent and no terminal
    /// record, and the store is byte-identical — both grants where they were.
    #[tokio::test]
    #[cfg(unix)]
    async fn reassign_failed_commit_leaves_intent_only_and_store_untouched() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, state) = test_state().await;
        register_member(&state, "codex").await;
        seed_grant(&state, "Claude-code", "/w/tree", true).await;
        let (grants0, gen0, _) = { let s = state.lock().await; snapshot(&s) };
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let resp = reassign(&state, serde_json::json!({
            "plugin_id": "Claude-code", "path": "/w/tree", "to": "codex", "reason": "r"})).await;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR, "the vault write must have failed for this test to test anything");
        let s = state.lock().await;
        assert_eq!(s.standing_scope.grants, grants0, "store byte-identical: the source still holds it, the destination never did");
        assert_eq!(s.standing_scope.generation, gen0);
        assert!(!s.has_scope_grant("codex", "/w/tree"));
        let chain = s.recent_chain(20);
        assert!(chain.iter().any(|e| e.event_type == "scope_reassign_intent"), "the intent is the record of the attempt");
        assert!(!chain.iter().any(|e| e.event_type == "scope_reassigned"), "no terminal record for a move not in force");
    }

    /// Injected failure at the TERMINAL stage: the move is rolled back through the commit
    /// path, so committed authority never outlives a missing terminal record.
    #[tokio::test]
    async fn reassign_failed_terminal_witness_is_rolled_back() {
        let (dir, state) = test_state().await;
        register_member(&state, "codex").await;
        seed_grant(&state, "Claude-code", "/w/tree", true).await;
        let (grants0, gen0, _) = { let s = state.lock().await; snapshot(&s) };
        let key = crate::storage::storage_key(dir.path(), "p").unwrap();
        let conn = rusqlite::Connection::open(dir.path().join("witness.db")).unwrap();
        conn.pragma_update(None, "key", hex::encode(key)).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_reassign_terminal BEFORE INSERT ON chain_entries
             WHEN NEW.event_type = 'scope_reassigned'
             BEGIN SELECT RAISE(FAIL, 'injected witness failure'); END;").unwrap();
        let resp = reassign(&state, serde_json::json!({
            "plugin_id": "Claude-code", "path": "/w/tree", "to": "codex", "reason": "r"})).await;
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        conn.execute_batch("DROP TRIGGER fail_reassign_terminal").unwrap();
        let s = state.lock().await;
        assert_eq!(s.standing_scope.grants, grants0, "rolled back: the source holds it again");
        assert_eq!(s.standing_scope.generation, gen0, "generation restored by the rollback commit");
        assert!(!s.has_scope_grant("codex", "/w/tree/child.py"));
        let chain = s.recent_chain(20);
        assert!(chain.iter().any(|e| e.event_type == "scope_reassign_intent"));
        assert!(!chain.iter().any(|e| e.event_type == "scope_reassigned"));
    }

    /// #998, the invariant that IS the feature: an alias exists at the moment a name is drawn
    /// for a human and nowhere behind it. Set one, exercise the surfaces that produce records
    /// — connect, a governed act and its outcome, a standing-scope change, a self-read — and
    /// assert the alias string reaches no chain row, no identity, and no `plugin_id` field.
    /// Setting and clearing it are themselves unwitnessed: the chain length does not move.
    #[tokio::test]
    async fn a_display_alias_reaches_no_record() {
        use crate::server::member_alias::MemberAliases;
        let (_dir, state) = test_state().await;
        super::super::handler::tool_connect(&state, &serde_json::json!({
            "plugin_id": "claude-code", "host_agent": "test"})).await.unwrap();
        let (lct_before, rows_before) = {
            let s = state.lock().await;
            (s.member_lct("claude-code"), s.recent_chain(200).len())
        };

        // SET — refused when it wears another member's id; accepted otherwise; unwitnessed.
        super::super::handler::tool_connect(&state, &serde_json::json!({
            "plugin_id": "codex", "host_agent": "test"})).await.unwrap();
        let rows_after_connects = state.lock().await.recent_chain(200).len();
        let resp = ui_alias_set(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "claude-code", "alias": "codex"}))).await.into_response();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "an alias may not wear a real member's id");
        let resp = ui_alias_set(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "claude-code", "alias": "Nugget"}))).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        {
            let s = state.lock().await;
            assert_eq!(s.recent_chain(200).len(), rows_after_connects, "setting an alias writes no chain row");
            assert_eq!(MemberAliases::load(&s.vault).unwrap().display("claude-code"), "Nugget");
            assert_eq!(s.member_lct("claude-code"), lct_before, "the identity is a hash of the id, and did not move");
        }

        // EXERCISE the record-producing surfaces under the alias.
        let sid = super::super::handler::tool_connect(&state, &serde_json::json!({
            "plugin_id": "claude-code", "host_agent": "test"})).await.unwrap()["sessionId"]
            .as_str().unwrap().to_string();
        let begin = super::super::handler::tool_begin_action(&state, &serde_json::json!({
            "tool_name": "Bash", "target": "ls -la", "session_id": sid})).await.unwrap();
        let aid = begin["actionId"].as_str().unwrap().to_string();
        super::super::handler::tool_record_outcome(&state, &serde_json::json!({
            "action_id": aid, "success": true})).await.unwrap();
        {
            let now = crate::server::gate_escalation::now_secs();
            let mut s = state.lock().await;
            s.commit_standing_scope(|st| st.add(crate::server::standing_scope::StandingGrant {
                member: "claude-code".into(), path: "/w/tree".into(), granted_at: now,
                granted_by: "operator".into(), reason: "r".into(), expires_at: None,
                request_id: None, recursive: false,
                modes: crate::server::grant_modes::Modes::ALL,
            })).unwrap();
        }
        let resp = scope_standing_recursive(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "claude-code", "path": "/w/tree", "recursive": true, "reason": "r"}))).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);

        // THE ARM: the alias is in no record.
        let s = state.lock().await;
        let chain = s.recent_chain(200);
        // The exercise chains an outcome and the reach change's intent + terminal (an allow
        // decision is not chained; connects are not chained): three rows, at least.
        assert!(chain.len() >= rows_before + 3, "the exercise produced rows: {}", chain.len());
        for e in &chain {
            let text = serde_json::to_string(&e.event_data).unwrap();
            assert!(!text.contains("Nugget"), "the alias leaked into a {} row: {text}", e.event_type);
            if let Some(pid) = e.event_data.get("plugin_id").and_then(|v| v.as_str()) {
                assert_ne!(pid, "Nugget", "a plugin_id field wore the alias");
            }
        }
        // The alias document lives in its own namespace, not beside anything rendered.
        assert!(s.vault.get_document(crate::server::member_alias::NS, crate::server::member_alias::NAME).is_some());
        assert!(s.vault.get_document("seat-config", "claude-code").is_none()
                || !String::from_utf8_lossy(s.vault.get_document("seat-config", "claude-code").unwrap()).contains("Nugget"),
                "the seat document never carries the alias");
        drop(s);

        // CLEAR — the original name is back, still unwitnessed.
        let rows = state.lock().await.recent_chain(200).len();
        let resp = ui_alias_clear(State(state.clone()), axum::extract::Path("claude-code".to_string())).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let s = state.lock().await;
        assert_eq!(MemberAliases::load(&s.vault).unwrap().display("claude-code"), "claude-code");
        assert_eq!(s.recent_chain(200).len(), rows, "clearing an alias writes no chain row");
    }

    async fn reroot(state: &SharedState, body: serde_json::Value) -> axum::response::Response {
        scope_reroot(State(state.clone()), Json(body)).await.into_response()
    }

    /// #920's second falsifier, which the original branch asserted in prose and never pinned:
    /// a re-root onto a path that is not a directory must REFUSE. It would not error — it
    /// would succeed and leave every rewritten grant matching nothing, a total revocation
    /// wearing the shape of a successful migration. `allow_missing_target` is the override.
    #[tokio::test]
    async fn reroot_refuses_a_target_that_is_not_there_unless_told_otherwise() {
        let (dir, state) = test_state().await;
        seed_grant(&state, "claude-code", "/old/ws/repo", false).await;
        let before = { let s = state.lock().await; snapshot(&s) };
        let missing = dir.path().join("not-created").display().to_string();

        let resp = reroot(&state, serde_json::json!({
            "from": "/old/ws", "to": missing, "reason": "the workspace moved"})).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "a missing target is refused");
        {
            let s = state.lock().await;
            assert_eq!(snapshot(&s), before, "the refusal wrote nothing at all");
        }

        // The override lands the same request.
        let resp = reroot(&state, serde_json::json!({
            "from": "/old/ws", "to": missing, "reason": "granting ahead of the tree",
            "allow_missing_target": true})).await;
        assert_eq!(resp.status(), StatusCode::OK, "the deliberate override proceeds");
        let s = state.lock().await;
        assert!(s.has_scope_grant("claude-code", &format!("{missing}/repo")),
                "the grant re-rooted onto the not-yet-existing tree");

        // An existing target needs no override at all.
        drop(s);
        let real = dir.path().display().to_string();
        let resp = reroot(&state, serde_json::json!({
            "from": &missing, "to": real, "reason": "the tree exists now"})).await;
        assert_eq!(resp.status(), StatusCode::OK, "an existing directory needs no override");
    }

    /// The whole rewrite is one act: one generation step, one intent and one terminal record
    /// naming every path that moved, and a dry run that touches nothing.
    #[tokio::test]
    async fn reroot_is_one_witnessed_act_and_dry_run_writes_nothing() {
        let (dir, state) = test_state().await;
        let to = dir.path().display().to_string();
        seed_grant(&state, "claude-code", "/old/ws", false).await;
        seed_grant(&state, "claude-code", "/old/ws/repo-a", false).await;
        seed_grant(&state, "codex", "/old/ws-archive/keep", false).await;
        let (_, gen0, rows0) = { let s = state.lock().await; snapshot(&s) };

        // DRY RUN: the plan, and nothing else.
        let resp = reroot(&state, serde_json::json!({
            "from": "/old/ws", "to": &to, "reason": "r", "dry_run": true})).await;
        assert_eq!(resp.status(), StatusCode::OK);
        {
            let s = state.lock().await;
            assert_eq!(snapshot(&s), (s.standing_scope.grants.clone(), gen0, rows0),
                       "a dry run moves no grant, no generation, no row");
        }

        let resp = reroot(&state, serde_json::json!({
            "from": "/old/ws", "to": &to, "reason": "the workspace moved"})).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let s = state.lock().await;
        assert!(s.has_scope_grant("claude-code", &format!("{to}/repo-a")), "depth preserved");
        assert!(s.has_scope_grant("codex", "/old/ws-archive/keep"),
                "the sibling tree is not swept up by a shared string prefix");
        assert_eq!(s.standing_scope.generation, gen0 + 1, "one act, one generation step");
        let chain = s.recent_chain(20);
        let intent = chain.iter().find(|e| e.event_type == "scope_reroot_intent").expect("intent");
        let term = chain.iter().find(|e| e.event_type == "scope_rerooted").expect("terminal");
        assert_eq!(term.event_data["intent"], serde_json::json!(intent.hash));
        assert_eq!(term.event_data["standing_generation"], serde_json::json!(gen0 + 1),
                   "the generation the commit produced, not a prediction");
        assert_eq!(term.event_data["moved"].as_array().unwrap().len(), 2,
                   "the record NAMES every path that moved, not a count");
        assert_eq!(s.recent_chain(50).len(), rows0 + 2, "exactly the intent and the terminal");
    }

    /// A prefix that matches nothing reports that it matched nothing, and does not pretend to
    /// have migrated anything: no generation movement, no chain row.
    #[tokio::test]
    async fn reroot_that_matches_nothing_says_so_and_writes_nothing() {
        let (dir, state) = test_state().await;
        seed_grant(&state, "claude-code", "/old/ws/repo", false).await;
        let before = { let s = state.lock().await; snapshot(&s) };
        let resp = reroot(&state, serde_json::json!({
            "from": "/old/ws-typo", "to": dir.path().display().to_string(), "reason": "r"})).await;
        assert_eq!(resp.status(), StatusCode::OK, "not an error — a report");
        let s = state.lock().await;
        assert_eq!(snapshot(&s), before, "nothing moved, nothing witnessed");
    }

    /// A missing reason is refused: a re-root rewrites a member's whole reach, and an
    /// unrecorded rationale is indistinguishable afterwards from a misconfiguration.
    #[tokio::test]
    async fn reroot_without_a_reason_is_refused() {
        let (dir, state) = test_state().await;
        seed_grant(&state, "claude-code", "/old/ws/repo", false).await;
        let before = { let s = state.lock().await; snapshot(&s) };
        let resp = reroot(&state, serde_json::json!({
            "from": "/old/ws", "to": dir.path().display().to_string()})).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let s = state.lock().await;
        assert_eq!(snapshot(&s), before);
    }

    /// A failed terminal record rolls the whole rewrite back, so a committed re-root of the
    /// entire scope set never outlives its own evidence. The first cut appended the terminal
    /// with `.ok()` and would have left exactly that.
    #[tokio::test]
    async fn reroot_failed_terminal_witness_is_rolled_back() {
        let (dir, state) = test_state().await;
        let to = dir.path().display().to_string();
        seed_grant(&state, "claude-code", "/old/ws/repo", false).await;
        let (grants0, gen0, _) = { let s = state.lock().await; snapshot(&s) };
        let key = crate::storage::storage_key(dir.path(), "p").unwrap();
        let conn = rusqlite::Connection::open(dir.path().join("witness.db")).unwrap();
        conn.pragma_update(None, "key", hex::encode(key)).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_reroot_terminal BEFORE INSERT ON chain_entries
             WHEN NEW.event_type = 'scope_rerooted'
             BEGIN SELECT RAISE(FAIL, 'injected witness failure'); END;").unwrap();
        let resp = reroot(&state, serde_json::json!({
            "from": "/old/ws", "to": &to, "reason": "r"})).await;
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        conn.execute_batch("DROP TRIGGER fail_reroot_terminal").unwrap();
        let s = state.lock().await;
        assert_eq!(s.standing_scope.grants, grants0, "rolled back: the old paths are back");
        assert_eq!(s.standing_scope.generation, gen0, "generation restored by the rollback");
        let chain = s.recent_chain(20);
        assert!(chain.iter().any(|e| e.event_type == "scope_reroot_intent"));
        assert!(!chain.iter().any(|e| e.event_type == "scope_rerooted"),
                "no terminal record for a rewrite that is not in force");
    }

    // ---- scope refusal → escalation with a standing option (dp, 2026-10-05) ----

    /// The gate's complete-act digest, modelled in tests as sha256 of the act text (the real
    /// gate hashes the canonical complete tool input + cwd + session; the daemon only compares).
    fn digest_of(act: &str) -> String {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(format!("complete-act\u{1f}{act}").as_bytes()))
    }

    async fn claim(state: &SharedState, member: &str, path: &str, act: &str, spend: bool)
        -> serde_json::Value {
        crate::server::handler::claim_and_escalate(state, &serde_json::json!({
            "plugin_id": member, "path": path, "rule": "mrh.command", "tool_name": "Bash",
            "act": act, "act_digest": digest_of(act), "spend": spend,
            "host_session_id": "sess-under-test",
        })).await.expect("claim answers")
    }

    async fn batch(state: &SharedState, member: &str, op: &str, op_key: &str, paths: &[&str],
                   act: &str) -> serde_json::Value {
        crate::server::handler::claim_and_escalate(state, &serde_json::json!({
            "plugin_id": member, "op": op, "op_key": op_key, "paths": paths,
            "act_digest": digest_of(act),
        })).await.expect("batch answers")
    }

    /// Two paths, both once-approved for `act`; returns their request ids.
    async fn two_once_approvals(state: &SharedState, act: &str) -> Vec<String> {
        let mut ids = Vec::new();
        for p in ["/srv/a", "/srv/b"] {
            let id = claim(state, "codex", p, act, false).await["request_id"].as_str().unwrap().to_string();
            assert_eq!(decide(state, serde_json::json!({
                "request_id": &id, "granted": true, "reason": "r", "once": true})).await.0, StatusCode::OK);
            ids.push(id);
        }
        ids
    }

    /// Codex review of #1232, P1-1: the binding is a digest of the COMPLETE act, required, and
    /// two acts that share a display summary but differ in content do not share an approval.
    #[tokio::test]
    async fn scope_claim_requires_a_complete_act_digest_and_binds_to_it() {
        let (_dir, state) = test_state().await;
        let r = crate::server::handler::claim_and_escalate(&state, &serde_json::json!({
            "plugin_id": "codex", "path": "/etc/review-probe", "rule": "mrh.command",
            "tool_name": "Write", "act": "Write -> /etc/review-probe"})).await.unwrap();
        assert_eq!(r["_hestia_error"]["code"], "hestia.scope_claim_act_digest_required", "{r}");
        assert!(state.lock().await.scope_requests.is_empty(), "nothing opened without a digest");
        // Same display summary, different complete act (Write contents): distinct digests.
        let summary = "Write -> /etc/review-probe";
        let id = crate::server::handler::claim_and_escalate(&state, &serde_json::json!({
            "plugin_id": "codex", "path": "/etc/review-probe", "rule": "mrh.path",
            "tool_name": "Write", "act": summary, "act_digest": digest_of("content: one"),
            "spend": false})).await.unwrap()["request_id"].as_str().unwrap().to_string();
        assert_eq!(decide(&state, serde_json::json!({
            "request_id": &id, "granted": true, "reason": "one write", "once": true})).await.0,
            StatusCode::OK);
        let other = crate::server::handler::claim_and_escalate(&state, &serde_json::json!({
            "plugin_id": "codex", "path": "/etc/review-probe", "rule": "mrh.path",
            "tool_name": "Write", "act": summary, "act_digest": digest_of("content: two"),
            "spend": true})).await.unwrap();
        assert_ne!(other["verdict"], "approved", "a different complete act cannot spend it: {other}");
        let s = state.lock().await;
        assert!(s.scope_requests[&id].ext.spent_at.is_none());
        assert!(!serde_json::to_string(&s.scope_requests[&id]).unwrap().contains("content: one"),
                "the complete act is never stored in clear");
    }

    // ---- dp, 2026-10-05: "scope escalations should go to peers not to me" ----

    async fn connect(state: &SharedState, member: &str) -> String {
        crate::server::handler::tool_connect(state, &serde_json::json!({
            "plugin_id": member, "host_agent": member,
        })).await.unwrap()["sessionId"].as_str().unwrap().to_string()
    }

    /// Open a gate request as a PROVEN asker (session) and return (id, invited peers, response).
    async fn proven_claim(state: &SharedState, member: &str, sid: &str, path: &str)
        -> (String, Vec<String>, serde_json::Value) {
        let r = crate::server::handler::claim_and_escalate(state, &serde_json::json!({
            "plugin_id": member, "session_id": sid, "path": path, "rule": "mrh.command",
            "tool_name": "Bash", "act": format!("cat {path}"), "act_digest": digest_of(&format!("cat {path}")),
            "spend": false,
        })).await.unwrap();
        let invited = r["invited_peers"].as_array().cloned().unwrap_or_default().iter()
            .map(|v| v.as_str().unwrap().to_string()).collect();
        (r["request_id"].as_str().unwrap().to_string(), invited, r)
    }

    async fn peer(state: &SharedState, sid: &str, body: serde_json::Value) -> serde_json::Value {
        let mut b = body;
        b["session_id"] = serde_json::json!(sid);
        crate::server::handler::tool_scope_peer_decide(state, &b).await.unwrap()
    }

    /// A gate-opened request from a PROVEN asker invites NOT-SAME peers over the mesh, never the
    /// asker; the asker cannot decide its own request in either direction.
    #[tokio::test]
    async fn scope_peer_decide_invites_peers_and_refuses_the_asker() {
        let (_dir, state) = test_state().await;
        let asker = connect(&state, "codex").await;
        let _k = connect(&state, "kimi-code").await;
        let _c = connect(&state, "claude-code").await;
        let (id, invited, r) = proven_claim(&state, "codex", &asker, "/srv/peer/a.txt").await;
        assert!(invited.contains(&"kimi-code".to_string()) && invited.contains(&"claude-code".to_string()),
                "{r}");
        assert!(!invited.contains(&"codex".to_string()), "never the asker: {invited:?}");
        assert_eq!(r["invitations"].as_array().unwrap().len(), invited.len(), "{r}");
        assert!(r["invitations"].as_array().unwrap().iter().all(|i| !i["queued_id"].is_null()),
                "each invitation is queued on the mesh: {r}");
        assert!(r["how_to_decide"].as_str().unwrap().contains("NOT-SAME peer"), "{r}");
        for d in ["once", "refuse", "standing"] {
            let own = peer(&state, &asker, serde_json::json!({
                "request_id": &id, "decision": d, "reason": "my own request"})).await;
            assert_eq!(own["_hestia_error"]["code"], "hestia.scope_peer_decide_self", "{d}: {own}");
        }
        assert_eq!(state.lock().await.scope_requests[&id].granted, None, "nothing decided");
    }

    async fn view(state: &SharedState, sid: Option<&str>, id: &str) -> serde_json::Value {
        let mut b = serde_json::json!({ "request_id": id });
        if let Some(sid) = sid {
            b["session_id"] = serde_json::json!(sid);
        }
        match crate::server::handler::tool_scope_request_view(state, &b).await {
            Ok(v) => v,
            Err(e) => serde_json::json!({ "_err": e.to_string() }),
        }
    }

    /// #1450 phase 0 follow-up (cbp's claude-code, 2026-11-02): once `hestia_scope_status` refused
    /// another member's session, an invited peer had no way to read the request it was asked to
    /// rule. `hestia_scope_request_view` serves the ONE request to a member that may rule it, and
    /// to nobody else: not the asker, not an asserted name, not an ineligible member.
    #[tokio::test]
    async fn scope_request_view_serves_one_request_to_an_eligible_peer() {
        let (_dir, state) = test_state().await;
        let asker = connect(&state, "codex").await;
        let kimi = connect(&state, "kimi-code").await;
        let (id, invited, _) = proven_claim(&state, "codex", &asker, "/srv/view/a.txt").await;
        // A second request by the same asker, which the view must not disclose.
        let (other, _, _) = proven_claim(&state, "codex", &asker, "/srv/view/secret.txt").await;
        assert!(invited.contains(&"kimi-code".to_string()), "{invited:?}");

        let v = view(&state, Some(&kimi), &id).await;
        assert_eq!(v["request_id"], id.as_str(), "{v}");
        assert_eq!(v["asker"], "codex");
        assert_eq!(v["path"], "/srv/view/a.txt");
        assert_eq!(v["act"], "cat /srv/view/a.txt", "the refused act is what a peer rules on: {v}");
        assert_eq!(v["origin"], "gate_deny");
        assert_eq!(v["recursive"], false);
        assert_eq!(v["status"], "pending");
        assert_eq!(v["decidable"], true);
        assert_eq!(v["invited"], true);
        assert_eq!(v["may_decide"], serde_json::json!(["grant", "refuse"]), "{v}");
        let text = v.to_string();
        assert!(!text.contains(&other) && !text.contains("secret.txt"),
                "one request, never the asker's others: {v}");
        assert!(v.get("live_grants").is_none() && v.get("society_floor").is_none(),
                "never the asker's territory: {v}");

        // The asker reads its own requests through scope_status, not here.
        let own = view(&state, Some(&asker), &id).await;
        assert_eq!(own["_hestia_error"]["code"], "hestia.scope_request_view_self", "{own}");
        // No session, or an unresolvable one: refused, nothing served.
        for sid in [None, Some("not-a-session")] {
            let anon = view(&state, sid, &id).await;
            assert!(anon["_err"].as_str().unwrap_or("").contains("live session_id"), "{sid:?}: {anon}");
        }
        // Unknown id.
        let unknown = view(&state, Some(&kimi), "scope-nope").await;
        assert_eq!(unknown["_hestia_error"]["code"], "hestia.scope_request_unknown", "{unknown}");

        // An ASSERTED asker's request: no peer may clear it in the granting direction, and a
        // gate-opened ask from an asserted asker is not peer-refusable either, so it is not served.
        let r = claim(&state, "codex", "/srv/view/asserted.txt", "cat /srv/view/asserted.txt", false).await;
        let asserted = r["request_id"].as_str().unwrap().to_string();
        let inel = view(&state, Some(&kimi), &asserted).await;
        assert_eq!(inel["_hestia_error"]["code"], "hestia.scope_request_view_ineligible",
                   "no peer may rule an asserted asker's gate-opened ask, so none may read it: {inel}");

        // A member-filed recursive ask discloses that reach BEFORE a peer records a standing
        // refusal whose reach comes from the request. The gate's glob flag is a different field.
        let member_root = _dir.path().join("member-recursive");
        std::fs::create_dir_all(&member_root).unwrap();
        let filed = crate::server::handler::tool_request_scope(&state, &serde_json::json!({
            "plugin_id": "codex", "session_id": &asker, "path": member_root.to_str().unwrap(),
            "recursive": true, "reason": "the peer must see the whole requested reach",
        }))
        .await
        .unwrap();
        let member_id = filed["request_id"].as_str().unwrap();
        let member_view = view(&state, Some(&kimi), member_id).await;
        assert_eq!(member_view["origin"], "member_request", "{member_view}");
        assert_eq!(member_view["recursive"], true, "{member_view}");
        assert_eq!(member_view["subtree"], false, "{member_view}");
        assert_eq!(member_view["may_decide"], serde_json::json!(["refuse"]), "{member_view}");

        // Reading decides nothing.
        assert_eq!(state.lock().await.scope_requests[&id].granted, None);
        assert_eq!(state.lock().await.scope_requests[member_id].granted, None);
    }

    /// #1470 review (Nova; second review): the audience is every member who may RULE the request,
    /// invited or not, because that is who `hestia_scope_peer_decide` accepts. And eligibility is
    /// not decidability: a decided request is still served, but offers no decision.
    #[tokio::test]
    async fn scope_request_view_audience_is_who_may_rule_and_a_decided_request_offers_nothing() {
        let (_dir, state) = test_state().await;
        let asker = connect(&state, "codex").await;
        let kimi = connect(&state, "kimi-code").await;
        let (id, invited, _) = proven_claim(&state, "codex", &asker, "/srv/view2/a.txt").await;
        // A member that connects AFTER the claim was not among those woken, and may still rule it.
        let late = connect(&state, "claude-code").await;
        assert!(!invited.contains(&"claude-code".to_string()), "connected after the claim: {invited:?}");
        let v = view(&state, Some(&late), &id).await;
        assert_eq!(v["invited"], false, "{v}");
        assert_eq!(v["may_decide"], serde_json::json!(["grant", "refuse"]), "eligible though uninvited: {v}");
        let d = peer(&state, &late, serde_json::json!({
            "request_id": &id, "decision": "refuse", "reason": "uninvited, still eligible"})).await;
        assert_eq!(d["granted"], false, "the decide accepts the same uninvited peer, so the view must: {d}");

        // Now decided: served, status says so, nothing left to decide.
        let after = view(&state, Some(&kimi), &id).await;
        assert_eq!(after["status"], "refused", "{after}");
        assert_eq!(after["decidable"], false);
        assert_eq!(after["may_decide"], serde_json::json!([]), "a decided request offers no decision: {after}");
        assert_eq!(after["eligible_directions"], serde_json::json!(["grant", "refuse"]),
                   "eligibility is unchanged; only the status gates: {after}");
        assert_eq!(after["decided_by"], "peer:claude-code");
    }

    /// A peer decides ONCE, SESSION and STANDING at the asked path; the record names the peer
    /// and its NOT-SAME basis, on the request and on the standing grant.
    #[tokio::test]
    async fn scope_peer_decide_once_session_standing_records_peer_and_basis() {
        let (_dir, state) = test_state().await;
        let asker = connect(&state, "codex").await;
        let kimi = connect(&state, "kimi-code").await;
        let (once_id, _, _) = proven_claim(&state, "codex", &asker, "/srv/peer/once.txt").await;
        let o = peer(&state, &kimi, serde_json::json!({
            "request_id": &once_id, "decision": "once", "reason": "one read, reviewed"})).await;
        assert_eq!(o["decided_by"], "peer:kimi-code", "{o}");
        assert_eq!(o["peer_basis"]["independence"], "cross_vendor");
        {
            let s = state.lock().await;
            let r = &s.scope_requests[&once_id];
            assert!(r.ext.once && r.decided_by.as_deref() == Some("peer:kimi-code"));
            assert_eq!(r.ext.peer_basis.as_ref().unwrap()["asker_basis"], "session");
        }
        let (sess_id, _, _) = proven_claim(&state, "codex", &asker, "/srv/peer/sess.txt").await;
        let ss = peer(&state, &kimi, serde_json::json!({
            "request_id": &sess_id, "decision": "session", "reason": "for this session"})).await;
        assert_eq!(ss["granted"], true, "{ss}");
        assert!(state.lock().await.has_scope_grant("codex", "/srv/peer/sess.txt"));
        let (st_id, _, _) = proven_claim(&state, "codex", &asker, "/srv/peer/tree/x.log").await;
        let st = peer(&state, &kimi, serde_json::json!({
            "request_id": &st_id, "decision": "standing", "reason": "this exact log"})).await;
        assert_eq!(st["standing"], true, "{st}");
        let s = state.lock().await;
        let g = s.standing_scope.grants.iter().find(|g| g.member == "codex").expect("standing");
        assert_eq!(g.path, "/srv/peer/tree/x.log");
        assert!(!g.recursive);
        assert_eq!(g.granted_by, "peer:kimi-code", "the standing grant names the peer");
        let granted = s.recent_chain(40).into_iter()
            .find(|e| e.event_type == "scope_granted" && e.event_data["standing"] == true).unwrap();
        assert_eq!(granted.event_data["via"], "peer_not_same");
        assert_eq!(granted.event_data["peer_basis"]["arbiter"], "kimi-code");
        // Only the operator may choose an ancestor; a peer rules on the asked path.
        drop(s);
        let (r_id, _, _) = proven_claim(&state, "codex", &asker, "/srv/peer/root.txt").await;
        let bad = peer(&state, &kimi, serde_json::json!({
            "request_id": &r_id, "decision": "standing", "grant_path": "/srv/peer", "recursive": true,
            "reason": "everything please"})).await;
        assert_eq!(bad["_hestia_error"]["code"], "hestia.scope_peer_decide_widens", "{bad}");
        assert_eq!(state.lock().await.scope_requests[&r_id].granted, None);
    }

    /// An ASSERTED asker (no session) invites nobody and cannot be peer-cleared (clause 0); the
    /// operator can still decide it — and can override and revoke a peer's grant.
    #[tokio::test]
    async fn scope_peer_decide_refuses_an_asserted_asker_and_the_operator_still_overrides() {
        let (_dir, state) = test_state().await;
        let kimi = connect(&state, "kimi-code").await;
        let r = claim(&state, "codex", "/srv/asserted/a.txt", "cat /srv/asserted/a.txt", false).await;
        let id = r["request_id"].as_str().unwrap().to_string();
        assert_eq!(r["invited_peers"], serde_json::json!([]), "no peer can clear it: {r}");
        assert!(r["how_to_decide"].as_str().unwrap().contains("the operator decides"), "{r}");
        let p = peer(&state, &kimi, serde_json::json!({
            "request_id": &id, "decision": "session", "reason": "looks fine to me"})).await;
        assert_eq!(p["_hestia_error"]["code"], "hestia.scope_peer_decide_ineligible", "{p}");
        // The operator decides it (override).
        let (st, _) = decide(&state, serde_json::json!({
            "request_id": &id, "granted": true, "reason": "operator override"})).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(state.lock().await.scope_requests[&id].decided_by.as_deref(), Some("operator"));
        // A peer-decided request the operator then overrides by REVOKING the live grant.
        let asker = connect(&state, "codex").await;
        let (pid, _, _) = proven_claim(&state, "codex", &asker, "/srv/asserted/b.txt").await;
        let ok = peer(&state, &kimi, serde_json::json!({
            "request_id": &pid, "decision": "session", "reason": "for this session"})).await;
        assert_eq!(ok["granted"], true, "{ok}");
        let resp = scope_live_revoke(State(state.clone()), None, Json(serde_json::json!({
            "request_id": &pid, "reason": "operator revokes"})))
            .await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(!state.lock().await.has_scope_grant("codex", "/srv/asserted/b.txt"),
                "the operator's revoke ends the peer's grant");
    }

    /// A member-filed ask (hestia#1409): a NOT-SAME peer may REFUSE a session-attributed one;
    /// it may not grant one, the asker may not refuse its own, and an asserted asker's ask is
    /// not peer-decidable in either direction (clause 0).
    #[tokio::test]
    async fn scope_peer_decide_refuses_a_member_filed_ask_but_never_grants_one() {
        let (dir, state) = test_state().await;
        let asker = connect(&state, "codex").await;
        let kimi = connect(&state, "kimi-code").await;
        let f = dir.path().join("member-filed.txt");
        std::fs::write(&f, "x").unwrap();
        let ask = serde_json::json!({
            "plugin_id": "codex", "session_id": asker.clone(), "path": f.to_str().unwrap(),
            "reason": "a member-filed ask, for the peer-refusal test"});
        let id = crate::server::handler::tool_request_scope(&state, &ask).await.unwrap()
            ["request_id"].as_str().unwrap().to_string();
        assert_eq!(state.lock().await.scope_requests[&id].ext.asker_basis,
                   Some(crate::arbiter::AskerBasis::Session), "a session-attributed filing");
        for d in ["once", "session", "standing"] {
            let g = peer(&state, &kimi, serde_json::json!({
                "request_id": &id, "decision": d, "reason": "a peer may not grant this"})).await;
            assert_eq!(g["_hestia_error"]["code"], "hestia.scope_peer_decide_member_filed", "{d}: {g}");
        }
        let own = peer(&state, &asker, serde_json::json!({
            "request_id": &id, "decision": "refuse", "reason": "withdrawing my own"})).await;
        assert_eq!(own["_hestia_error"]["code"], "hestia.scope_peer_decide_self", "{own}");
        assert_eq!(state.lock().await.scope_requests[&id].granted, None, "nothing decided yet");
        let r = peer(&state, &kimi, serde_json::json!({
            "request_id": &id, "decision": "refuse",
            "reason": "already in your grant at governance/hestia; nothing to add"})).await;
        assert_eq!(r["decided_by"], "peer:kimi-code", "{r}");
        assert_eq!(r["peer_basis"]["origin"], "member_request", "{r}");
        {
            let s = state.lock().await;
            let req = &s.scope_requests[&id];
            assert_eq!(req.granted, Some(false));
            assert_eq!(req.decided_by.as_deref(), Some("peer:kimi-code"));
            assert!(req.decision_reason.as_deref().unwrap().contains("already in your grant"));
        }
        // ASSERTED (no session): a peer cannot refuse it either; the operator still can.
        let a = crate::server::handler::tool_request_scope(&state, &serde_json::json!({
            "plugin_id": "codex", "path": f.to_str().unwrap(),
            "reason": "an asserted member-filed ask"})).await.unwrap();
        let aid = a["request_id"].as_str().unwrap().to_string();
        assert_eq!(state.lock().await.scope_requests[&aid].ext.asker_basis,
                   Some(crate::arbiter::AskerBasis::Asserted));
        let p = peer(&state, &kimi, serde_json::json!({
            "request_id": &aid, "decision": "refuse", "reason": "a peer refusing an asserted ask"})).await;
        assert_eq!(p["_hestia_error"]["code"], "hestia.scope_peer_decide_ineligible", "{p}");
        let (st, _) = decide(&state, serde_json::json!({
            "request_id": &aid, "granted": false, "reason": "operator refuses"})).await;
        assert_eq!(st, StatusCode::OK);
        // A session that belongs to another member cannot file in codex's name.
        let m = crate::server::handler::tool_request_scope(&state, &serde_json::json!({
            "plugin_id": "codex", "session_id": kimi, "path": f.to_str().unwrap(),
            "reason": "filing under another member's name"})).await.unwrap();
        assert_eq!(m["_hestia_error"]["code"], "hestia.scope_request_asker_mismatch", "{m}");
    }

    /// A standing refusal (hestia#1417): once the operator refuses with standing:true, a later
    /// gate claim for the path answers `refused` from the record and opens nothing, a member
    /// ask for it is not filed, the operator can lift it, and a peer can add one but not lift it.
    #[tokio::test]
    async fn a_standing_refusal_closes_the_door_until_the_operator_lifts_it() {
        let (dir, state) = test_state().await;
        let f = dir.path().join("refused.txt");
        std::fs::write(&f, "x").unwrap();
        let p = f.to_str().unwrap().to_string();
        async fn count(state: &SharedState) -> usize { state.lock().await.scope_requests.len() }
        // A gate-opened ask (a write, so the #1411 existence rule is not what answers).
        let r = claim(&state, "codex", &p, &format!("Write -> {p}"), false).await;
        let id = r["request_id"].as_str().unwrap().to_string();
        // No reason: refused, nothing stands.
        let (st, out) = decide(&state, serde_json::json!({
            "request_id": &id, "granted": false, "standing": true})).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{out}");
        assert!(state.lock().await.standing_scope.refusals.is_empty());
        let (st, out) = decide(&state, serde_json::json!({
            "request_id": &id, "granted": false, "standing": true,
            "reason": "this is the writable tree; read the snapshot instead"})).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        {
            let s = state.lock().await;
            let row = s.standing_scope.refusal_for("codex", &p).expect("a standing refusal");
            assert_eq!(row.refused_by, "operator");
            assert!(row.reason.contains("snapshot"));
        }
        // The next act: answered from the record, no new request, no new card.
        let before = count(&state).await;
        let again = claim(&state, "codex", &p, &format!("Write -> {p}"), false).await;
        assert_eq!(again["verdict"], "refused", "{again}");
        assert_eq!(again["standing"], true, "{again}");
        assert!(again["detail"].as_str().unwrap().contains("snapshot"), "{again}");
        assert_eq!(count(&state).await, before, "a standing refusal opens nothing");
        // A member ask for the path is not filed.
        let ask = crate::server::handler::tool_request_scope(&state, &serde_json::json!({
            "plugin_id": "codex", "path": &p, "reason": "asking for it by hand"})).await.unwrap();
        assert_eq!(ask["status"], "refused_standing", "{ask}");
        assert_eq!(count(&state).await, before);
        // The operator lifts it; the next act opens a request again.
        let resp = scope_refusal_lift(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "codex", "path": &p, "reason": "lifting"}))).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(state.lock().await.standing_scope.refusal_for("codex", &p).is_none());
        let reopened = claim(&state, "codex", &p, &format!("Write -> {p}"), false).await;
        assert_eq!(reopened["verdict"], "opened", "{reopened}");
        assert_eq!(count(&state).await, before + 1);
        // A NOT-SAME peer can make its refusal standing too. A fresh path: the `reopened` claim
        // above was ASSERTED, so its pending request could not be peer-cleared (clause 0).
        let f2 = dir.path().join("refused-by-peer.txt");
        std::fs::write(&f2, "x").unwrap();
        let p2 = f2.to_str().unwrap().to_string();
        let asker = connect(&state, "codex").await;
        let kimi = connect(&state, "kimi-code").await;
        let (pid, _, _) = proven_claim(&state, "codex", &asker, &p2).await;
        let pr = peer(&state, &kimi, serde_json::json!({
            "request_id": &pid, "decision": "refuse", "standing": true,
            "reason": "peer: the snapshot is where this is read"})).await;
        assert_eq!(pr["decided_by"], "peer:kimi-code", "{pr}");
        let s = state.lock().await;
        assert_eq!(s.standing_scope.refusal_for("codex", &p2).unwrap().refused_by, "peer:kimi-code");
    }

    /// Nova on #1418 (1): a peer's standing refusal takes its reach from the REQUEST it was asked
    /// to rule. An exact-file request refused standing leaves the file's siblings open; a subtree
    /// request (`<dir>/*`) refused standing closes the subtree.
    #[tokio::test]
    async fn a_peers_standing_refusal_has_the_reach_of_the_request_it_rules() {
        let (dir, state) = test_state().await;
        let one = dir.path().join("one");
        let two = dir.path().join("two");
        std::fs::create_dir_all(&one).unwrap();
        std::fs::create_dir_all(&two).unwrap();
        for f in [one.join("a.txt"), one.join("b.txt"), two.join("c.txt")] { std::fs::write(f, "x").unwrap(); }
        let asker = connect(&state, "codex").await;
        let kimi = connect(&state, "kimi-code").await;
        // Exact file: the refusal is exact, the sibling still opens.
        let a = one.join("a.txt").to_str().unwrap().to_string();
        let (pid, _, _) = proven_claim(&state, "codex", &asker, &a).await;
        let pr = peer(&state, &kimi, serde_json::json!({
            "request_id": &pid, "decision": "refuse", "standing": true, "reason": "peer: not this file"})).await;
        assert_eq!(pr["decided_by"], "peer:kimi-code", "{pr}");
        assert_eq!(pr["recursive"], false, "an exact request refuses exactly: {pr}");
        {
            let s = state.lock().await;
            let row = s.standing_scope.refusal_for("codex", &a).expect("standing refusal on a.txt");
            assert!(!row.recursive, "the peer refused one file, not its directory");
        }
        let b = one.join("b.txt").to_str().unwrap().to_string();
        let sibling = claim(&state, "codex", &b, &format!("cat {b}"), false).await;
        assert_eq!(sibling["verdict"], "opened", "the sibling is not refused: {sibling}");
        // Subtree request: the refusal has the subtree's reach.
        let (pid2, _, _) = proven_claim(&state, "codex", &asker, &format!("{}/*", two.to_str().unwrap())).await;
        let pr2 = peer(&state, &kimi, serde_json::json!({
            "request_id": &pid2, "decision": "refuse", "standing": true, "reason": "peer: not this tree"})).await;
        assert_eq!(pr2["decided_by"], "peer:kimi-code", "{pr2}");
        assert_eq!(pr2["recursive"], true, "a subtree request refuses the subtree: {pr2}");
        let c = two.join("c.txt").to_str().unwrap().to_string();
        let under = claim(&state, "codex", &c, &format!("cat {c}"), false).await;
        assert_eq!(under["verdict"], "refused", "{under}");
        assert_eq!(under["standing"], true, "{under}");
    }

    /// Nova on #1418 (2): the lift is two-phase. A vault write that fails leaves the chain holding
    /// a `scope_refusal_lift_intent` and NO `scope_refusal_lifted`, and the refusal still stands;
    /// the successful lift's `lifted` row names its intent.
    #[tokio::test]
    async fn a_failed_lift_leaves_an_intent_and_the_refusal_standing() {
        let (dir, state) = test_state().await;
        let f = dir.path().join("held.txt");
        std::fs::write(&f, "x").unwrap();
        let p = f.to_str().unwrap().to_string();
        let r = claim(&state, "codex", &p, &format!("Write -> {p}"), false).await;
        let id = r["request_id"].as_str().unwrap().to_string();
        let (st, out) = decide(&state, serde_json::json!({
            "request_id": &id, "granted": false, "standing": true, "reason": "closed"})).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        async fn kinds(state: &SharedState) -> Vec<String> {
            state.lock().await.recent_chain(200).into_iter().map(|e| e.event_type).collect()
        }
        let before = kinds(&state).await;
        let lifted_before = before.iter().filter(|k| *k == "scope_refusal_lifted").count();
        // Fail only the next vault publication on this test thread; the chain stays writable.
        crate::vault::storage::fail_next_save_before_rename();
        let resp = scope_refusal_lift(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "codex", "path": &p, "reason": "lifting"}))).await.into_response();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(state.lock().await.standing_scope.refusal_for("codex", &p).is_some(),
                "a failed commit leaves the refusal standing");
        let after = kinds(&state).await;
        assert_eq!(after.iter().filter(|k| *k == "scope_refusal_lifted").count(), lifted_before,
                   "no row may claim a lift that never landed");
        assert_eq!(after.iter().filter(|k| *k == "scope_refusal_lift_intent").count(),
                   before.iter().filter(|k| *k == "scope_refusal_lift_intent").count() + 1,
                   "the attempt is on the record as an INTENT");
        // The same act is still answered from the record.
        let again = claim(&state, "codex", &p, &format!("Write -> {p}"), false).await;
        assert_eq!(again["verdict"], "refused", "{again}");
        // The one-shot injection is consumed: retry lands and names its intent.
        let resp = scope_refusal_lift(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "codex", "path": &p, "reason": "lifting"}))).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let s = state.lock().await;
        assert!(s.standing_scope.refusal_for("codex", &p).is_none());
        let chain = s.recent_chain(200);
        let lifted = chain.iter().filter(|e| e.event_type == "scope_refusal_lifted").last()
            .expect("the success row");
        let intent_hash = lifted.event_data["intent"].as_str().expect("names its intent");
        assert!(chain.iter().any(|e| e.event_type == "scope_refusal_lift_intent" && e.hash == intent_hash),
                "the named intent is on the chain");
    }

    /// nomad on #1418 (b): a standing grant that covers a standing refusal lifts it EXPLICITLY in
    /// the same act, so the store never says closed where a grant has opened the door, and the
    /// chain says who lifted it (the grant), not just that it is gone.
    #[tokio::test]
    async fn a_covering_standing_grant_lifts_the_refusal_explicitly() {
        let (dir, state) = test_state().await;
        let sub = dir.path().join("tree");
        std::fs::create_dir_all(&sub).unwrap();
        let f = sub.join("held.txt");
        std::fs::write(&f, "x").unwrap();
        let p = f.to_str().unwrap().to_string();
        let _sid = connect(&state, "codex").await; // `scope_grant` grants only to a member that has connected
        let r = claim(&state, "codex", &p, &format!("Write -> {p}"), false).await;
        let id = r["request_id"].as_str().unwrap().to_string();
        let (st, out) = decide(&state, serde_json::json!({
            "request_id": &id, "granted": false, "standing": true, "reason": "closed for now"})).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        assert!(state.lock().await.standing_scope.refusal_for("codex", &p).is_some());
        // The operator grants the tree standing: the refusal under it is lifted, witnessed.
        let resp = scope_grant(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "codex", "path": sub.to_str().unwrap(), "recursive": true,
            "reason": "the tree is theirs now"}))).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let s = state.lock().await;
        assert!(s.standing_scope.refusal_for("codex", &p).is_none(), "the covering grant lifted it");
        let lifted = s.recent_chain(200).into_iter()
            .filter(|e| e.event_type == "scope_refusal_lifted").last()
            .expect("the lift is witnessed, not silent");
        assert_eq!(lifted.event_data["path"], p);
        assert_eq!(lifted.event_data["via"], "covering_standing_grant");
        assert!(lifted.event_data["lifted_by"].as_str().unwrap().starts_with("grant"), "{}", lifted.event_data);
        assert_eq!(lifted.event_data["reason"], "closed for now");
        drop(s);
        let open = claim(&state, "codex", &p, &format!("Write -> {p}"), false).await;
        assert_ne!(open["verdict"], "refused", "the door is open: {open}");
    }

    async fn lift(state: &SharedState, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
        let resp = scope_refusal_lift(State(state.clone()), Json(body)).await.into_response();
        let st = resp.status();
        let b = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        (st, serde_json::from_slice(&b).unwrap())
    }

    // `grant(state, body)` (scope_grant → (status, body)) is the helper defined earlier in this module.

    async fn lifted_rows(state: &SharedState) -> usize {
        state.lock().await.recent_chain(300).iter().filter(|e| e.event_type == "scope_refusal_lifted").count()
    }

    /// Nova on #1418 (residual 2): a standing grant lifts a refusal only when it opens what the
    /// refusal closed, path AND modes. A `w`-only grant over a refused READ leaves the refusal
    /// standing (the read is still unauthorized); an `r` grant lifts it. A refused ask whose modes
    /// are not known (a Bash act, a member-filed ask) is lifted only by an all-modes grant.
    #[tokio::test]
    async fn a_grant_narrower_than_the_refused_ask_lifts_nothing() {
        let (dir, state) = test_state().await;
        let _sid = connect(&state, "codex").await;
        let tree = dir.path().join("tree");
        std::fs::create_dir_all(&tree).unwrap();
        let f = tree.join("held.txt");
        std::fs::write(&f, "x").unwrap();
        let p = f.to_str().unwrap().to_string();
        // A READ, refused standing: the refusal records `r`.
        let act = format!("Read {p}");
        let r = crate::server::handler::claim_and_escalate(&state, &serde_json::json!({
            "plugin_id": "codex", "path": &p, "rule": "mrh.path", "tool_name": "Read",
            "act": &act, "act_digest": digest_of(&act), "spend": false,
            "host_session_id": "sess-under-test"})).await.unwrap();
        let id = r["request_id"].as_str().expect(&format!("opened: {r}")).to_string();
        let (st, out) = decide(&state, serde_json::json!({
            "request_id": &id, "granted": false, "standing": true, "reason": "not this file"})).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        assert_eq!(state.lock().await.standing_scope.refusal_for("codex", &p).unwrap().asked_modes(),
                   crate::server::grant_modes::Modes::READ);
        let rows = lifted_rows(&state).await;
        // w-only over the tree: covers the path, opens no read, lifts nothing, witnesses nothing.
        let (st, out) = grant(&state, serde_json::json!({"plugin_id": "codex", "path": tree.to_str().unwrap(),
            "recursive": true, "modes": "w", "reason": "they may write here"})).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        assert!(state.lock().await.standing_scope.refusal_for("codex", &p).is_some(),
                "a w-only grant must not lift a refused read");
        assert_eq!(lifted_rows(&state).await, rows, "no lift row for a lift that did not happen");
        // The refused read is still answered from the record, not re-asked.
        let again = crate::server::handler::claim_and_escalate(&state, &serde_json::json!({
            "plugin_id": "codex", "path": &p, "rule": "mrh.path", "tool_name": "Read",
            "act": &act, "act_digest": digest_of(&act), "spend": false,
            "host_session_id": "sess-under-test"})).await.unwrap();
        assert_eq!(again["verdict"], "refused", "{again}");
        assert_eq!(again["standing"], true, "{again}");
        // `r` over the tree opens what was closed: lifted, witnessed.
        let (st, out) = grant(&state, serde_json::json!({"plugin_id": "codex", "path": tree.to_str().unwrap(),
            "recursive": true, "modes": "r", "reason": "they may read here"})).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        assert!(state.lock().await.standing_scope.refusal_for("codex", &p).is_none());
        assert_eq!(lifted_rows(&state).await, rows + 1);
        // An ask of unknown modes (a Bash act): only an all-modes grant lifts it.
        let tree2 = dir.path().join("tree2");
        std::fs::create_dir_all(&tree2).unwrap();
        let f2 = tree2.join("x.txt");
        std::fs::write(&f2, "x").unwrap();
        let p2 = f2.to_str().unwrap().to_string();
        let r = claim(&state, "codex", &p2, &format!("Write -> {p2}"), false).await;
        let id2 = r["request_id"].as_str().unwrap().to_string();
        assert_eq!(decide(&state, serde_json::json!({
            "request_id": &id2, "granted": false, "standing": true, "reason": "closed"})).await.0, StatusCode::OK);
        assert_eq!(state.lock().await.standing_scope.refusal_for("codex", &p2).unwrap().asked_modes(),
                   crate::server::grant_modes::Modes::ALL);
        let (st, _) = grant(&state, serde_json::json!({"plugin_id": "codex", "path": tree2.to_str().unwrap(),
            "recursive": true, "modes": "rwe", "reason": "most of it"})).await;
        assert_eq!(st, StatusCode::OK);
        assert!(state.lock().await.standing_scope.refusal_for("codex", &p2).is_some(), "rwe is not rwed");
        let (st, _) = grant(&state, serde_json::json!({"plugin_id": "codex", "path": tree2.to_str().unwrap(),
            "recursive": true, "reason": "all of it"})).await;
        assert_eq!(st, StatusCode::OK);
        assert!(state.lock().await.standing_scope.refusal_for("codex", &p2).is_none());
    }

    /// Nova on #1418 (residual 1): when the lift's SUCCESS row cannot be witnessed, the refusal
    /// is restored memory-first and persisted, and the response says which of the two happened.
    /// Arm A: the persist lands → `restored`, vault and memory agree, the chain holds the intent
    /// and no `lifted`. Arm B: the persist fails too → `UNKNOWN_REPAIR_REQUIRED`, the refusal
    /// stands in memory (the gate still answers from it), `standing_scope_dirty` is set, and
    /// nothing claims a restoration the vault did not take. Then, with both faults cleared, the
    /// lift lands and names its intent.
    #[tokio::test]
    async fn a_lift_whose_success_cannot_be_witnessed_says_what_it_restored() {
        let (dir, state) = test_state().await;
        let f = dir.path().join("held.txt");
        std::fs::write(&f, "x").unwrap();
        let p = f.to_str().unwrap().to_string();
        let r = claim(&state, "codex", &p, &format!("Write -> {p}"), false).await;
        let id = r["request_id"].as_str().unwrap().to_string();
        assert_eq!(decide(&state, serde_json::json!({
            "request_id": &id, "granted": false, "standing": true, "reason": "closed"})).await.0, StatusCode::OK);
        async fn intents(state: &SharedState) -> usize {
            state.lock().await.recent_chain(300).iter().filter(|e| e.event_type == "scope_refusal_lift_intent").count()
        }
        let (lifted0, intents0) = (lifted_rows(&state).await, intents(&state).await);
        // Arm A: the success row faults, the rollback persists.
        state.lock().await.chain_fault_on.insert("scope_refusal_lifted".into());
        let (st, out) = lift(&state, serde_json::json!({"plugin_id": "codex", "path": &p, "reason": "lifting"})).await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{out}");
        assert_eq!(out["state"], "restored", "{out}");
        {
            let s = state.lock().await;
            assert!(s.standing_scope.refusal_for("codex", &p).is_some(), "restored in memory");
            assert!(!s.standing_scope_dirty, "the vault took the restoration");
            let vault: crate::server::standing_scope::StandingScopeStore =
                crate::vault::load_doc(&s.vault, "scope", "standing", "standing-scope.json").unwrap();
            assert!(vault.refusals.iter().any(|r| r.member == "codex" && r.path == p), "restored in the vault");
        }
        assert_eq!(lifted_rows(&state).await, lifted0, "nothing claims a lift");
        assert_eq!(intents(&state).await, intents0 + 1, "the attempt is on the record");
        let again = claim(&state, "codex", &p, &format!("Write -> {p}"), false).await;
        assert_eq!(again["verdict"], "refused", "{again}");
        // Arm B: the success row faults AND the rollback's persist faults.
        state.lock().await.vault_fault_on_persist = true;
        let (st, out) = lift(&state, serde_json::json!({"plugin_id": "codex", "path": &p, "reason": "lifting"})).await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{out}");
        assert_eq!(out["state"], "UNKNOWN_REPAIR_REQUIRED", "{out}");
        assert_eq!(out["standing_scope_dirty"], true, "{out}");
        assert!(out["intentEntryHash"].as_str().is_some(), "{out}");
        {
            let s = state.lock().await;
            assert!(s.standing_scope.refusal_for("codex", &p).is_some(), "memory keeps the tighter state");
            assert!(s.standing_scope_dirty, "memory tighter than the vault is declared, not hidden");
            let vault: crate::server::standing_scope::StandingScopeStore =
                crate::vault::load_doc(&s.vault, "scope", "standing", "standing-scope.json").unwrap();
            assert!(!vault.refusals.iter().any(|r| r.member == "codex" && r.path == p),
                    "the vault holds the lift: the response must not say restored");
        }
        assert_eq!(lifted_rows(&state).await, lifted0, "still nothing claims a lift");
        let again = claim(&state, "codex", &p, &format!("Write -> {p}"), false).await;
        assert_eq!(again["verdict"], "refused", "the gate answers from memory: {again}");
        // Faults cleared: the lift lands and its success names its intent.
        {
            let mut s = state.lock().await;
            s.chain_fault_on.clear();
            s.vault_fault_on_persist = false;
        }
        let (st, out) = lift(&state, serde_json::json!({"plugin_id": "codex", "path": &p, "reason": "lifting"})).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        let s = state.lock().await;
        assert!(s.standing_scope.refusal_for("codex", &p).is_none());
        assert!(!s.standing_scope_dirty, "a successful commit closes the window");
        drop(s);
        assert_eq!(lifted_rows(&state).await, lifted0 + 1);
    }

    /// Codex reviews of #1232, P2: RESERVE is all-or-none through the real handler's batch
    /// branch, binds to the complete-act digest, opens nothing, and is idempotent per op_key;
    /// COMMIT spends exactly the reserved approvals once, witnessed as one row.
    #[tokio::test]
    async fn scope_claim_reserve_is_all_or_none_and_commit_spends_once() {
        let (_dir, state) = test_state().await;
        let act = "cat /srv/a /srv/b";
        // Only /srv/a approved: reserve takes NOTHING.
        let a = claim(&state, "codex", "/srv/a", act, false).await["request_id"].as_str().unwrap().to_string();
        assert_eq!(decide(&state, serde_json::json!({
            "request_id": &a, "granted": true, "reason": "r", "once": true})).await.0, StatusCode::OK);
        let b = claim(&state, "codex", "/srv/b", act, false).await["request_id"].as_str().unwrap().to_string();
        let r = batch(&state, "codex", "reserve", "op-under-test-0001", &["/srv/a", "/srv/b"], act).await;
        assert_eq!(r["verdict"], "not_all", "{r}");
        assert_eq!(r["missing"], serde_json::json!(["/srv/b"]));
        assert!(!state.lock().await.scope_requests[&a].ext.reservation_open(), "nothing reserved");
        assert_eq!(state.lock().await.scope_requests.len(), 2, "a batch opens nothing");
        assert_eq!(decide(&state, serde_json::json!({
            "request_id": &b, "granted": true, "reason": "r", "once": true})).await.0, StatusCode::OK);
        // The digest of a DIFFERENT complete act reserves nothing, even with the same paths.
        let wrong = batch(&state, "codex", "reserve", "op-under-test-0002", &["/srv/a", "/srv/b"],
                          "cat /srv/a /srv/b # different complete input").await;
        assert_eq!(wrong["verdict"], "not_all", "{wrong}");
        let ok = batch(&state, "codex", "reserve", "op-under-test-0003", &["/srv/a", "/srv/b"], act).await;
        assert_eq!(ok["verdict"], "reserved", "{ok}");
        assert_eq!(ok["reserved"].as_array().unwrap().len(), 2);
        let retry = batch(&state, "codex", "reserve", "op-under-test-0003", &["/srv/a", "/srv/b"], act).await;
        assert_eq!(retry["verdict"], "reserved", "an identical retry finds its own reservation");
        let rival = batch(&state, "codex", "reserve", "op-under-test-0004", &["/srv/a", "/srv/b"], act).await;
        assert_eq!(rival["verdict"], "not_all", "a reserved approval is not reservable twice: {rival}");
        assert_eq!(state.lock().await.scope_requests[&a].status(crate::server::gate_escalation::now_secs()),
                   "reserved");
        let c = batch(&state, "codex", "commit", "op-under-test-0003", &[], act).await;
        assert_eq!(c["verdict"], "committed", "{c}");
        let again = batch(&state, "codex", "commit", "op-under-test-0003", &[], act).await;
        assert_eq!(again["verdict"], "settled", "a second commit spends nothing more: {again}");
        let look = batch(&state, "codex", "lookup", "op-under-test-0003", &[], act).await;
        assert_eq!(look["verdict"], "committed");
        assert_eq!(look["consumed"], true);
        let s = state.lock().await;
        let spent: Vec<_> = s.recent_chain(30).into_iter()
            .filter(|e| e.event_type == "scope_once_spent").collect();
        assert_eq!(spent.len(), 1, "one commit, one row");
        assert_eq!(spent[0].event_data["request_ids"].as_array().unwrap().len(), 2);
        assert!(s.scope_requests.values().all(|r| r.ext.spent_at.is_some()));
    }

    /// RELEASE returns a denied act's approvals; LOOKUP reports a lost answer honestly; an
    /// unreported reservation LAPSES INTO SPENT (never spendable twice).
    #[tokio::test]
    async fn scope_claim_release_lookup_and_lapse() {
        let (_dir, state) = test_state().await;
        let act = "cat /srv/a /srv/b";
        let ids = two_once_approvals(&state, act).await;
        assert_eq!(batch(&state, "codex", "lookup", "op-never-dispatched-01", &[], act).await["verdict"],
                   "unknown");
        let r = batch(&state, "codex", "reserve", "op-release-test-0001", &["/srv/a", "/srv/b"], act).await;
        assert_eq!(r["verdict"], "reserved", "{r}");
        let rel = batch(&state, "codex", "release", "op-release-test-0001", &[], act).await;
        assert_eq!(rel["verdict"], "released", "{rel}");
        assert_eq!(batch(&state, "codex", "lookup", "op-release-test-0001", &[], act).await["consumed"], false);
        {
            let s = state.lock().await;
            let now = crate::server::gate_escalation::now_secs();
            assert!(ids.iter().all(|id| s.scope_requests[id].once_spendable(now)),
                    "released approvals are spendable again");
        }
        // Reserve again and go silent: past SCOPE_RESERVATION_SECS the reservation is consumed.
        let r2 = batch(&state, "codex", "reserve", "op-lapse-test-00001", &["/srv/a", "/srv/b"], act).await;
        assert_eq!(r2["verdict"], "reserved");
        {
            let mut s = state.lock().await;
            for id in &ids {
                s.scope_requests.get_mut(id).unwrap().ext.reserved_until = Some(1);
            }
        }
        let look = batch(&state, "codex", "lookup", "op-lapse-test-00001", &[], act).await;
        assert_eq!(look["verdict"], "lapsed", "{look}");
        assert_eq!(look["consumed"], true);
        let rival = batch(&state, "codex", "reserve", "op-lapse-test-00002", &["/srv/a", "/srv/b"], act).await;
        assert_eq!(rival["verdict"], "not_all", "a lapsed reservation is spent, not free: {rival}");
        let s = state.lock().await;
        let now = crate::server::gate_escalation::now_secs();
        assert!(ids.iter().all(|id| s.scope_requests[id].status(now) == "spent"));
        assert!(s.recent_chain(30).iter().any(|e| e.event_type == "scope_once_released"));
    }

    /// The refusal OPENS a request in the existing store, carrying what was refused, and a
    /// re-issue finds the SAME request (no second id, no second chain row) — #956's nine ids
    /// for three paths cannot recur through the gate.
    #[tokio::test]
    async fn scope_claim_opens_once_and_a_reissue_finds_the_same_request() {
        let (_dir, state) = test_state().await;
        let a = claim(&state, "kimi-code", "/outside/mail/profile.ini", "cat /outside/mail/profile.ini", true).await;
        assert_eq!(a["verdict"], "opened", "{a}");
        let id = a["request_id"].as_str().unwrap().to_string();
        let b = claim(&state, "kimi-code", "/outside/mail/profile.ini", "head /outside/mail/profile.ini", true).await;
        assert_eq!(b["verdict"], "pending", "{b}");
        assert_eq!(b["request_id"], id.as_str(), "a re-issue never mints a second ask");
        let s = state.lock().await;
        assert_eq!(s.scope_requests.len(), 1);
        let r = &s.scope_requests[&id];
        assert_eq!(r.granted, None, "a claim never decides");
        let g = r.ext.gate.as_ref().expect("gate origin recorded");
        assert_eq!(g.rule, "mrh.command");
        assert_eq!(g.act, "cat /outside/mail/profile.ini", "the FIRST act is what the operator rules on");
        assert_eq!(g.reissues, 1);
        assert_eq!(g.request_key, crate::server::handler::scope_request_key("kimi-code", "/outside/mail/profile.ini"));
        assert_eq!(g.host_session_id.as_deref(), Some("sess-under-test"));
        let opened: Vec<_> = s.recent_chain(10).into_iter()
            .filter(|e| e.event_type == "scope_requested").collect();
        assert_eq!(opened.len(), 1, "one chain row for one ask");
        assert_eq!(opened[0].event_data["origin"], "gate_deny");
        assert!(!s.has_scope_grant("kimi-code", "/outside/mail/profile.ini"), "asking is not receiving");
    }

    // ---- dp, 2026-11-05: "don't do gate-generated scope requests to the operator. instead,
    // deny with option to escalate. if the agent really needs it, they can escalate as a
    // deliberate act." ----

    fn gate_claim_args(member: &str, path: &str, act: &str) -> serde_json::Value {
        serde_json::json!({
            "plugin_id": member, "path": path, "rule": "mrh.command", "tool_name": "Bash",
            "act": act, "act_digest": digest_of(act), "spend": false,
            "host_session_id": "sess-under-test",
        })
    }

    /// The gate's claim alone opens NOTHING: no request, no chain row, nobody invited. It
    /// records the refusal and names the deliberate way forward; a re-issue keeps the same id.
    #[tokio::test]
    async fn scope_claim_alone_opens_nothing_and_names_the_escalation() {
        let (_dir, state) = test_state().await;
        let args = gate_claim_args("claude-code", "/srv/probe/apt", "grep -n apt /srv/probe/apt");
        let a = crate::server::handler::tool_scope_claim(&state, &args).await.unwrap();
        assert_eq!(a["verdict"], "not_asked", "{a}");
        assert_eq!(a["permits"], false);
        let rid = a["refusal_id"].as_str().expect("a refusal id").to_string();
        assert!(rid.starts_with("refusal-"), "{rid}");
        let detail = a["detail"].as_str().unwrap();
        assert!(detail.contains("nothing was sent to the operator or to any peer"), "{detail}");
        assert!(a["escalate"]["cli"].as_str().unwrap()
                    .contains(&format!("hestia scope escalate {rid} --as claude-code")), "{a}");
        let b = crate::server::handler::tool_scope_claim(&state, &args).await.unwrap();
        assert_eq!(b["refusal_id"], rid.as_str(), "a re-issue keeps the same refusal id");
        let s = state.lock().await;
        assert!(s.scope_requests.is_empty(), "the gate opened nothing");
        assert!(!s.recent_chain(20).iter().any(|e| e.event_type == "scope_requested"),
                "no ask was recorded, because nobody asked");
        assert_eq!(s.gate_refusals[&rid].origin.reissues, 1);
    }

    /// The member's deliberate escalation opens the request: its own reason first, the gate's
    /// record of the act beside it, linked to the refusal, decided as before (peers, operator
    /// override). The refusal is consumed: escalating it again finds nothing.
    #[tokio::test]
    async fn scope_escalate_opens_with_the_members_reason_and_the_gates_act() {
        let (_dir, state) = test_state().await;
        let sid = connect(&state, "kimi-code").await;
        let mut args = gate_claim_args("kimi-code", "/srv/data/report.csv", "cat /srv/data/report.csv");
        args["session_id"] = serde_json::json!(sid);
        let a = crate::server::handler::tool_scope_claim(&state, &args).await.unwrap();
        let rid = a["refusal_id"].as_str().unwrap().to_string();
        let why = "summarising last week's report for the operator; this is the source file";
        let e = crate::server::handler::tool_scope_escalate(&state, &serde_json::json!({
            "plugin_id": "kimi-code", "session_id": sid, "refusal_id": rid, "reason": why,
        })).await.unwrap();
        assert_eq!(e["verdict"], "opened", "{e}");
        assert_eq!(e["escalated_from"], rid.as_str());
        let id = e["request_id"].as_str().unwrap().to_string();
        {
            let s = state.lock().await;
            let r = &s.scope_requests[&id];
            assert!(r.reason.starts_with(why), "the member's words lead: {}", r.reason);
            assert!(r.reason.contains("act: cat /srv/data/report.csv"), "{}", r.reason);
            let g = r.ext.gate.as_ref().unwrap();
            assert_eq!(g.member_reason.as_deref(), Some(why));
            assert_eq!(g.escalated_from.as_deref(), Some(rid.as_str()));
            assert_eq!(g.act_digest, digest_of("cat /srv/data/report.csv"),
                       "a one-time approval still binds to exactly the refused act");
            assert_eq!(g.asker_basis, crate::arbiter::AskerBasis::Session);
            let row = s.recent_chain(10).into_iter().find(|e| e.event_type == "scope_requested").unwrap();
            assert_eq!(row.event_data["origin"], "gate_deny");
            assert_eq!(row.event_data["member_reason"], why);
            assert!(!s.gate_refusals.contains_key(&rid), "the refusal is consumed");
        }
        let again = crate::server::handler::tool_scope_escalate(&state, &serde_json::json!({
            "plugin_id": "kimi-code", "session_id": sid, "refusal_id": rid, "reason": why,
        })).await.unwrap();
        assert_eq!(again["_hestia_error"]["code"], "hestia.scope_refusal_unknown", "{again}");
    }

    /// Only the refused member escalates its refusal; a thin reason opens nothing; an unknown
    /// id says how to get a fresh one.
    #[tokio::test]
    async fn scope_escalate_refuses_another_member_a_thin_reason_and_an_unknown_id() {
        let (_dir, state) = test_state().await;
        let a = crate::server::handler::tool_scope_claim(
            &state, &gate_claim_args("codex", "/srv/x", "cat /srv/x")).await.unwrap();
        let rid = a["refusal_id"].as_str().unwrap().to_string();
        let esc = |member: &str, id: &str, reason: &str| serde_json::json!({
            "plugin_id": member, "refusal_id": id, "reason": reason});
        let other = crate::server::handler::tool_scope_escalate(
            &state, &esc("kimi-code", &rid, "I would like to read that file please")).await.unwrap();
        assert_eq!(other["_hestia_error"]["code"], "hestia.scope_escalate_not_yours", "{other}");
        let thin = crate::server::handler::tool_scope_escalate(&state, &esc("codex", &rid, "need it")).await.unwrap();
        assert_eq!(thin["_hestia_error"]["code"], "hestia.scope_escalate_reason_thin", "{thin}");
        let unknown = crate::server::handler::tool_scope_escalate(
            &state, &esc("codex", "refusal-000000000000", "reading the config to fix the build")).await.unwrap();
        assert_eq!(unknown["_hestia_error"]["code"], "hestia.scope_refusal_unknown", "{unknown}");
        assert!(state.lock().await.scope_requests.is_empty(), "none of these opened anything");
    }

    /// ONE-TIME: spent only by the act that was refused, once, and never served as policy.
    #[tokio::test]
    async fn scope_claim_spends_a_one_time_approval_exactly_once_for_its_own_act() {
        let (_dir, state) = test_state().await;
        let act = "cat /etc/hostname";
        let id = claim(&state, "codex", "/etc/hostname", act, true).await["request_id"]
            .as_str().unwrap().to_string();
        // once cannot be standing, recursive, or widened; and needs a reason like any grant.
        for bad in [
            serde_json::json!({"request_id": &id, "granted": true, "reason": "r", "once": true, "standing": true}),
            serde_json::json!({"request_id": &id, "granted": true, "reason": "r", "once": true, "recursive": true}),
            serde_json::json!({"request_id": &id, "granted": true, "reason": "r", "once": true, "grant_path": "/etc"}),
            serde_json::json!({"request_id": &id, "granted": false, "once": true}),
        ] {
            assert_eq!(decide(&state, bad.clone()).await.0, StatusCode::BAD_REQUEST, "{bad}");
        }
        let resp = decide(&state, serde_json::json!({
            "request_id": &id, "granted": true, "reason": "one hostname read", "once": true})).await;
        assert_eq!(resp.0, StatusCode::OK, "{}", resp.1);
        {
            let s = state.lock().await;
            assert!(!s.has_scope_grant("codex", "/etc/hostname"), "a one-time answer is never policy");
            assert!(s.live_scope_grants("codex").is_empty(), "and never rides a snapshot");
        }
        // another member, or another act, cannot spend it
        let other = claim(&state, "kimi-code", "/etc/hostname", act, true).await;
        assert_ne!(other["verdict"], "approved", "{other}");
        let other_act = claim(&state, "codex", "/etc/hostname", "cp /etc/hostname /tmp/h", true).await;
        assert_ne!(other_act["verdict"], "approved", "{other_act}");
        // a PEEK reports it and spends nothing
        let peek = claim(&state, "codex", "/etc/hostname", act, false).await;
        assert_eq!(peek["verdict"], "approved", "{peek}");
        assert_eq!(peek["spent"], false);
        let spent = claim(&state, "codex", "/etc/hostname", act, true).await;
        assert_eq!(spent["verdict"], "approved", "{spent}");
        assert_eq!(spent["spent"], true);
        assert_eq!(spent["permits"], true);
        let again = claim(&state, "codex", "/etc/hostname", act, true).await;
        assert_ne!(again["verdict"], "approved", "single use: {again}");
        let s = state.lock().await;
        assert_eq!(s.scope_requests[&id].status(crate::server::gate_escalation::now_secs()), "spent");
        assert!(s.recent_chain(20).iter().any(|e| e.event_type == "scope_once_spent"
            && e.event_data["request_id"] == id.as_str()));
    }

    /// dp, 2026-10-10 (#1232 narrowed): an act whose reach the gate cannot ENUMERATE is asked for
    /// as the act — #1274's sentinel keyed on its digest — and the only grant it can take is
    /// "this act once". Session, standing, breadth: refused. In force: never. A malformed
    /// sentinel opens nothing. Two acts are two requests.
    #[tokio::test]
    async fn scope_claim_an_unenumerated_act_is_once_only() {
        let (_dir, state) = test_state().await;
        let act = "cat \"$(date +/etc/hostname)\"";
        let path = format!("hestia:unpriceable:unenumerated#{}", &digest_of(act)[..16]);
        let opened = claim(&state, "codex", &path, act, false).await;
        assert_eq!(opened["verdict"], "opened", "{opened}");
        assert_eq!(opened["path"], path.as_str(), "kept verbatim, never normalised");
        assert_eq!(opened["subtree"], false);
        assert!(opened["how_to_decide"].as_str().unwrap().contains("ONCE"), "{opened}");
        let id = opened["request_id"].as_str().unwrap().to_string();
        assert!(state.lock().await.scope_requests[&id].reason.contains("cannot enumerate"));
        for bad in [
            serde_json::json!({"request_id": &id, "granted": true, "reason": "r"}),
            serde_json::json!({"request_id": &id, "granted": true, "reason": "r", "standing": true}),
            serde_json::json!({"request_id": &id, "granted": true, "reason": "r", "recursive": true}),
            serde_json::json!({"request_id": &id, "granted": true, "reason": "r", "grant_path": "/etc"}),
        ] {
            let (code, body) = decide(&state, bad.clone()).await;
            assert_eq!(code, StatusCode::BAD_REQUEST, "{bad} -> {body}");
        }
        // a second, different unenumerated act is its own request, not "pending" on the first
        let act2 = "cat \"$(date +/etc/os-release)\"";
        let path2 = format!("hestia:unpriceable:unenumerated#{}", &digest_of(act2)[..16]);
        let second = claim(&state, "codex", &path2, act2, false).await;
        assert_eq!(second["verdict"], "opened", "{second}");
        assert_ne!(second["request_id"], id.as_str());
        // once: spendable exactly by the act it was shown, once, through reserve/commit
        let ok = decide(&state, serde_json::json!({
            "request_id": &id, "granted": true, "reason": "read the one file", "once": true})).await;
        assert_eq!(ok.0, StatusCode::OK, "{}", ok.1);
        assert!(!state.lock().await.has_scope_grant("codex", &path), "never policy");
        let r = batch(&state, "codex", "reserve", "op-unenumerated-0001", &[path.as_str()], act).await;
        assert_eq!(r["verdict"], "reserved", "{r}");
        let c = batch(&state, "codex", "commit", "op-unenumerated-0001", &[], act).await;
        assert_eq!(c["verdict"], "committed", "{c}");
        let again = claim(&state, "codex", &path, act, false).await;
        assert_ne!(again["verdict"], "approved", "single use: {again}");
        // a sentinel without the act key, a foreign class, or an uppercase key opens nothing
        for bad in ["hestia:unpriceable:unenumerated", "hestia:unpriceable:malformed#0123456789abcdef",
                    "hestia:unpriceable:unenumerated#0123456789ABCDEF",
                    "hestia:unpriceable:unenumerated#0123"] {
            let r = claim(&state, "codex", bad, act, false).await;
            assert_eq!(r["verdict"], "not_opened", "{bad} -> {r}");
        }
    }

    /// The dashboard says an unenumerated request is once-only, so the surfaces offer nothing
    /// broader (spec decide-scope-request).
    #[tokio::test]
    async fn scope_snapshot_marks_an_unenumerated_request_once_only() {
        let (_dir, state) = test_state().await;
        let act = "for f in a b; do cat $f; done";
        let path = format!("hestia:unpriceable:unenumerated#{}", &digest_of(act)[..16]);
        claim(&state, "codex", &path, act, false).await;
        claim(&state, "codex", "/srv/plain.txt", "cat /srv/plain.txt", false).await;
        let rows = state.lock().await.dashboard_snapshot(10).pending_scope_requests;
        let unenum = rows.iter().find(|r| r["path"] == path.as_str()).expect("listed");
        let plain = rows.iter().find(|r| r["path"] == "/srv/plain.txt").expect("listed");
        assert_eq!(unenum["once_only"], true, "{unenum}");
        assert_eq!(plain["once_only"], false, "{plain}");
    }

    /// #1287 part 2 CONTRACT: for every request shape, the decisions the surfaces are TOLD they
    /// may offer (`allowed_decisions` on the dashboard snapshot, the request listing and the
    /// governance ledger) are EXACTLY the decisions the decide endpoint accepts — every listed
    /// kind is admitted, every unlisted kind is refused. dp clicked a plain grant on
    /// scope-1981a1b1f6e5 (unenumerated) and learnt the rule from the error; this pins that the
    /// offer and the check read one source.
    #[tokio::test]
    async fn scope_allowed_decisions_are_exactly_what_decide_accepts() {
        const KINDS: [&str; 4] = ["once", "session", "standing", "refuse"];
        // BREADTH is a separate axis from the kind: a glob reach is offered recursive breadths
        // only (scopeBreadthOptions), so its session/standing ruling is sent recursive.
        let body_for = |id: &str, kind: &str, glob: bool| match kind {
            "once" => serde_json::json!({"request_id": id, "granted": true, "reason": "r", "once": true}),
            "session" => serde_json::json!({"request_id": id, "granted": true, "reason": "r", "recursive": glob}),
            "standing" => serde_json::json!({"request_id": id, "granted": true, "reason": "r",
                                             "standing": true, "recursive": glob}),
            _ => serde_json::json!({"request_id": id, "granted": false}),
        };
        let unenum_act = "for f in a b; do cat $f; done";
        let overflow_act = "cat /srv/a /srv/b /srv/c";
        // (shape, path, gate-opened?, the kinds it must accept)
        let shapes: Vec<(&str, String, bool, Vec<&str>)> = vec![
            ("gate, a path", "/srv/plain.txt".into(), true, vec!["once", "session", "standing", "refuse"]),
            ("gate, a glob dir", "/srv/logs/*".into(), true, vec!["once", "session", "standing", "refuse"]),
            ("gate, unenumerated",
             format!("hestia:unpriceable:unenumerated#{}", &digest_of(unenum_act)[..16]), true,
             vec!["once", "refuse"]),
            ("gate, overflow",
             format!("hestia:unpriceable:overflow#{}", &digest_of(overflow_act)[..16]), true,
             vec!["once", "refuse"]),
            ("member-filed, a path", "/x/member.txt".into(), false, vec!["session", "standing", "refuse"]),
        ];
        for (shape, path, gate, expect) in &shapes {
            for kind in KINDS {
                let (_dir, state) = test_state().await;
                let id = if *gate {
                    let act = if path.contains("unenumerated") { unenum_act }
                              else if path.contains("overflow") { overflow_act }
                              else { "cat it" };
                    let o = claim(&state, "codex", path, act, false).await;
                    assert_eq!(o["verdict"], "opened", "{shape}: {o}");
                    o["request_id"].as_str().unwrap().to_string()
                } else {
                    let now = crate::server::gate_escalation::now_secs();
                    let mut req = live_req("scope-member-1", path, now);
                    req.granted = None; req.decided_by = None; req.decided_at = None;
                    req.decision_reason = None;
                    state.lock().await.scope_requests.insert("scope-member-1".into(), req);
                    "scope-member-1".to_string()
                };
                // What each surface is TOLD.
                let snap = state.lock().await.dashboard_snapshot(10).pending_scope_requests;
                let row = snap.iter().find(|r| r["request_id"] == id.as_str()).expect("on the snapshot");
                let listed = {
                    let resp = scope_list_requests(State(state.clone())).await.into_response();
                    let b = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
                    let v: serde_json::Value = serde_json::from_slice(&b).unwrap();
                    v["requests"].as_array().unwrap().iter()
                        .find(|r| r["request_id"] == id.as_str()).cloned().expect("listed")
                };
                let offered: Vec<String> = serde_json::from_value(row["allowed_decisions"].clone()).unwrap();
                assert_eq!(&offered, expect, "{shape}: snapshot offer");
                assert_eq!(listed["allowed_decisions"], row["allowed_decisions"], "{shape}: listing agrees");
                assert_eq!(row["enumerable"], !path.starts_with("hestia:unpriceable:"), "{shape}");
                assert_eq!(listed["enumerable"], row["enumerable"], "{shape}");
                if *gate {
                    // The ledger reads the same two inputs off the chain row.
                    let rows = crate::server::governance_ledger::project(
                        &state.lock().await.recent_chain(50),
                        crate::server::gate_escalation::now_secs());
                    let lrow = rows.iter().find(|r| r.id == id).expect("on the ledger");
                    assert_eq!(&lrow.allowed_decisions, expect, "{shape}: ledger offer");
                }
                // What the endpoint ACCEPTS.
                let (code, out) = decide(&state, body_for(&id, kind, path.ends_with("/*"))).await;
                if expect.contains(&kind) {
                    assert_eq!(code, StatusCode::OK, "{shape}: {kind} is offered, so it must land: {out}");
                } else {
                    assert_eq!(code, StatusCode::BAD_REQUEST, "{shape}: {kind} is not offered: {out}");
                    assert_eq!(out["allowed_decisions"], row["allowed_decisions"],
                               "{shape}: the refusal names the same set the surface was told");
                }
            }
        }
    }

    /// A refusal is not reopened by re-issuing inside its window, and a member-filed ask has no
    /// act to bind a one-time approval to.
    #[tokio::test]
    async fn scope_claim_does_not_reopen_a_refusal_and_once_needs_a_gate_act() {
        let (_dir, state) = test_state().await;
        let id = claim(&state, "codex", "/srv/data/a.csv", "cat /srv/data/a.csv", true).await["request_id"]
            .as_str().unwrap().to_string();
        assert_eq!(decide(&state, serde_json::json!({"request_id": &id, "granted": false})).await.0,
                   StatusCode::OK);
        let r = claim(&state, "codex", "/srv/data/a.csv", "cat /srv/data/a.csv", true).await;
        assert_eq!(r["verdict"], "refused", "{r}");
        assert_eq!(r["request_id"], id.as_str());
        let now = crate::server::gate_escalation::now_secs();
        {
            let mut s = state.lock().await;
            let mut m = live_req("scope-member-ask", "/srv/notes.md", now);
            m.granted = None; m.decided_by = None; m.decided_at = None; m.decision_reason = None;
            s.scope_requests.insert("scope-member-ask".into(), m);
        }
        let resp = decide(&state, serde_json::json!({
            "request_id": "scope-member-ask", "granted": true, "reason": "r", "once": true})).await;
        assert_eq!(resp.0, StatusCode::BAD_REQUEST, "a member-filed ask names no act");
    }

    /// STANDING at the operator's chosen BREADTH, and it survives a restart: the vault holds it,
    /// and the gate's re-issue after the restart is answered `in_force` without a new ask.
    #[tokio::test]
    async fn scope_claim_standing_grant_at_a_chosen_directory_survives_restart() {
        let (dir, state) = test_state().await;
        let asked = "/home/someone/.local/state/hestia-mesh/logs/x.log";
        let id = claim(&state, "kimi-code", asked, &format!("tail {asked}"), true).await["request_id"]
            .as_str().unwrap().to_string();
        // An ancestor needs recursion; a non-ancestor and the root are refused.
        for bad in [
            serde_json::json!({"request_id": &id, "granted": true, "reason": "r", "standing": true,
                               "grant_path": "/home/someone/.local/state/hestia-mesh"}),
            serde_json::json!({"request_id": &id, "granted": true, "reason": "r", "standing": true,
                               "recursive": true, "grant_path": "/home/someone/elsewhere"}),
            serde_json::json!({"request_id": &id, "granted": true, "reason": "r", "standing": true,
                               "recursive": true, "grant_path": "/"}),
        ] {
            assert_eq!(decide(&state, bad.clone()).await.0, StatusCode::BAD_REQUEST, "{bad}");
        }
        let resp = decide(&state, serde_json::json!({
            "request_id": &id, "granted": true, "standing": true, "recursive": true,
            "grant_path": "/home/someone/.local/state/hestia-mesh",
            "reason": "the mesh's shared logs, read-only use"})).await;
        assert_eq!(resp.0, StatusCode::OK, "{}", resp.1);
        {
            let s = state.lock().await;
            let g = s.standing_scope.grants.iter().find(|g| g.member == "kimi-code").expect("standing");
            assert_eq!(g.path, "/home/someone/.local/state/hestia-mesh", "the chosen breadth");
            assert!(g.recursive);
            assert_eq!(g.request_id.as_deref(), Some(id.as_str()));
            assert!(s.has_scope_grant("kimi-code", "/home/someone/.local/state/hestia-mesh/sent/k.jsonl"));
            assert!(!s.has_scope_grant("kimi-code", "/home/someone/.local/state/other"));
        }
        // RESTART: nothing in memory, everything from the vault.
        drop(state);
        let vault = Vault::open(dir.path().join("v.enc"), "p".into()).unwrap();
        let state = crate::server::build_state(vault, dir.path(), "p").unwrap();
        let again = claim(&state, "kimi-code", asked, &format!("tail {asked}"), true).await;
        assert_eq!(again["verdict"], "in_force", "{again}");
        assert_eq!(again["permits"], true);
        let s = state.lock().await;
        assert!(s.scope_requests.is_empty(), "no new ask after a restart: the grant answered");
    }

    /// A glob reach (`dir/*`) is filed for the directory and only a recursive grant covers it.
    #[tokio::test]
    async fn scope_claim_glob_reach_needs_a_recursive_grant() {
        let (_dir, state) = test_state().await;
        let a = claim(&state, "codex", "/var/log/app/*", "ls /var/log/app/*", true).await;
        assert_eq!(a["verdict"], "opened", "{a}");
        assert_eq!(a["path"], "/var/log/app");
        assert_eq!(a["subtree"], true);
        let id = a["request_id"].as_str().unwrap().to_string();
        let exact = decide(&state, serde_json::json!({
            "request_id": &id, "granted": true, "reason": "r"})).await;
        assert_eq!(exact.0, StatusCode::BAD_REQUEST, "an exact grant cannot cover a glob");
        let rec = decide(&state, serde_json::json!({
            "request_id": &id, "granted": true, "reason": "app logs", "recursive": true})).await;
        assert_eq!(rec.0, StatusCode::OK, "{}", rec.1);
        let b = claim(&state, "codex", "/var/log/app/*", "ls /var/log/app/*", true).await;
        assert_eq!(b["verdict"], "in_force", "{b}");
    }

    /// The operator may choose recursive AT decide time; the member never can.
    #[tokio::test]
    async fn decide_can_grant_recursive_and_the_ask_stays_one_path() {
        let (_dir, state) = test_state().await;
        let now = crate::server::gate_escalation::now_secs();
        {
            let mut s = state.lock().await;
            let mut r = live_req("scope-ask-3", "/y/tree", now);
            r.granted = None; r.decided_by = None; r.decided_at = None; r.decision_reason = None;
            s.scope_requests.insert("scope-ask-3".into(), r);
        }
        let resp = scope_decide(State(state.clone()), Json(serde_json::json!({
            "request_id": "scope-ask-3", "granted": true, "reason": "whole tree, reviewed",
            "recursive": true}))).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let s = state.lock().await;
        assert!(s.has_scope_grant("kimi-code", "/y/tree/deep/x.rs"));
        assert!(s.recent_chain(5).iter().any(|e| e.event_type == "scope_granted" && e.event_data["recursive"] == true));
    }

    #[tokio::test]
    async fn an_unwitnessed_standing_grant_is_rolled_back() {
        let (dir, state) = test_state().await;
        let now = crate::server::gate_escalation::now_secs();
        {
            let mut s = state.lock().await;
            s.scope_requests.insert(
                "scope-standing-rb".into(),
                crate::server::state::ScopeRequest {
                    id: "scope-standing-rb".into(),
                    plugin_id: "kimi-code".into(),
                    role: String::new(),
                    path: "/x/standing.md".into(),
                    reason: "needed durably".into(),
                    requested_at: now,
                    expires_at: now + 3600,
                    granted: None,
                    decided_by: None,
                    decided_at: None,
                    decision_reason: None,
                    recursive: false,
                    revoked: None, ext: Default::default(),
                },
            );
        }
        let decide = |state: &SharedState| {
            let state = state.clone();
            async move {
                scope_decide(
                    State(state),
                    Json(serde_json::json!({
                        "request_id": "scope-standing-rb", "granted": true,
                        "standing": true, "reason": "durable, reviewed",
                    })),
                )
                .await
                .into_response()
            }
        };

        let key = crate::storage::storage_key(dir.path(), "p").unwrap();
        let conn = rusqlite::Connection::open(dir.path().join("witness.db")).unwrap();
        conn.pragma_update(None, "key", hex::encode(key)).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_scope_granted_success
             BEFORE INSERT ON chain_entries
             WHEN NEW.event_type = 'scope_granted' AND NEW.event_data LIKE '%\"intent\"%'
             BEGIN SELECT RAISE(FAIL, 'injected witness failure'); END;",
        )
        .unwrap();

        let resp = decide(&state).await;
        assert_eq!(
            resp.status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "an unwitnessed standing grant is an error, not a live permission"
        );
        {
            let s = state.lock().await;
            assert!(
                !s.standing_scope.has_live("kimi-code", "/x/standing.md", now),
                "the grant was rolled back — no live permission without its witness"
            );
            let chain = s.recent_chain(20);
            assert!(
                chain.iter().any(|e| e.event_type == "scope_grant_intent"),
                "the intent stays on the chain as the record of the rolled-back act"
            );
            assert!(
                !chain.iter().any(|e| e.event_type == "scope_granted"),
                "no terminal record exists for a grant that is not in force"
            );
            assert_eq!(
                s.scope_requests["scope-standing-rb"].granted, None,
                "the request stays pending — a re-decide is the retry"
            );
        }
        conn.execute_batch("DROP TRIGGER fail_scope_granted_success")
            .unwrap();

        let resp = decide(&state).await;
        assert_eq!(resp.status(), StatusCode::OK, "the retry rules cleanly");
        let s = state.lock().await;
        assert!(s.standing_scope.has_live("kimi-code", "/x/standing.md", now));
    }

    /// #483 finality: a society-wide widening is not in force until its terminal
    /// `society_floor_added` record lands. Failure restores the exact prior store, then an
    /// identical retry succeeds once witnessing is available again.
    #[tokio::test]
    async fn an_unwitnessed_society_floor_change_is_rolled_back() {
        let (dir, state) = test_state().await;
        let (prior_floor, prior_generation) = {
            let mut s = state.lock().await;
            s.commit_standing_scope(|st| {
                st.floor_add(crate::server::standing_scope::FloorEntry {
                    path: "/x/society".into(),
                    added_at: 1,
                    added_by: "operator".into(),
                    reason: "predecessor".into(),
                    ..Default::default()
                })
            })
            .unwrap();
            (s.standing_scope.floor.clone(), s.standing_scope.generation)
        };
        let add = |state: &SharedState| {
            let state = state.clone();
            async move {
                scope_floor_add(
                    State(state),
                    Json(serde_json::json!({
                        "path": "/x/society",
                        "reason": "common working surface",
                    })),
                )
                .await
                .into_response()
            }
        };

        let key = crate::storage::storage_key(dir.path(), "p").unwrap();
        let conn = rusqlite::Connection::open(dir.path().join("witness.db")).unwrap();
        conn.pragma_update(None, "key", hex::encode(key)).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_society_floor_success
             BEFORE INSERT ON chain_entries
             WHEN NEW.event_type = 'society_floor_added'
             BEGIN SELECT RAISE(FAIL, 'injected witness failure'); END;",
        )
        .unwrap();

        let resp = add(&state).await;
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        {
            let s = state.lock().await;
            assert_eq!(
                s.standing_scope.floor, prior_floor,
                "rollback must restore the replaced predecessor byte for byte"
            );
            assert_eq!(
                s.standing_scope.generation, prior_generation,
                "rollback restores the exact prior generation"
            );
            let chain = s.recent_chain(20);
            assert!(chain.iter().any(|e| e.event_type == "society_floor_intent"));
            assert!(!chain.iter().any(|e| e.event_type == "society_floor_added"));
        }
        conn.execute_batch("DROP TRIGGER fail_society_floor_success")
            .unwrap();

        let resp = add(&state).await;
        assert_eq!(resp.status(), StatusCode::OK, "the identical retry lands cleanly");
        let s = state.lock().await;
        assert!(s.standing_scope.floor_allows("/x/society"));
        assert_eq!(s.standing_scope.generation, prior_generation + 1);
        assert_eq!(s.standing_scope.floor[0].reason, "common working surface");
    }

    /// The floor's Edit Save (dp, 2026-10-23: "we want granularity and edit"): modes as on a
    /// grant, a stale staging refused with nothing written, a Save that changes nothing
    /// refused, and the witness recording before/after and whether it widens.
    #[tokio::test]
    async fn a_floor_edit_saves_modes_refuses_stale_and_empty_saves_and_names_widening() {
        let (_dir, state) = test_state().await;
        let post = |state: &SharedState, body: serde_json::Value| {
            let state = state.clone();
            async move { scope_floor_add(State(state), Json(body)).await.into_response() }
        };
        let resp = post(&state, serde_json::json!({
            "path": "/x/law", "reason": "the governed see the law", "recursive": true, "modes": "r",
        })).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let gen = {
            let s = state.lock().await;
            assert_eq!(s.standing_scope.floor[0].modes,
                       crate::server::grant_modes::Modes::READ);
            assert!(!s.standing_scope.floor_allows("/x/law/a.py"), "read-only is not reach");
            s.standing_scope.generation
        };
        // A bad mode is refused before anything is witnessed.
        let resp = post(&state, serde_json::json!({"path": "/x/law", "reason": "r", "modes": "rx"})).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        // Stale staging: 409, nothing written.
        let resp = post(&state, serde_json::json!({
            "path": "/x/law", "reason": "widen", "recursive": true, "modes": "rw",
            "expected_generation": gen + 7,
        })).await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        // A Save that changes nothing: 409.
        let resp = post(&state, serde_json::json!({
            "path": "/x/law", "reason": "same", "recursive": true, "modes": "r",
            "expected_generation": gen,
        })).await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        {
            let s = state.lock().await;
            assert_eq!(s.standing_scope.generation, gen, "no refused Save moved the store");
        }
        // A real widening Save lands and the witness says it widens, with the before state.
        let resp = post(&state, serde_json::json!({
            "path": "/x/law", "reason": "let members write the law", "recursive": true,
            "modes": "rw", "expected_generation": gen,
        })).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let s = state.lock().await;
        assert_eq!(s.standing_scope.floor.len(), 1, "replaced by path, never forked");
        assert_eq!(s.standing_scope.floor[0].modes.as_letters(), "rw");
        // recent_chain is newest first: the first intent found is this Save's.
        let intent = s.recent_chain(20).into_iter()
            .find(|e| e.event_type == "society_floor_intent").unwrap();
        let body = &intent.event_data;
        assert_eq!(body["widens"], true, "{body}");
        assert_eq!(body["before"]["modes"], "r", "{body}");
        assert_eq!(body["modes"], "rw", "{body}");
    }

    /// #490 NOT-SAME: a vault failure cannot leave a terminal removal claim for a path
    /// that restart resurrects. The candidate persist fails before live memory changes;
    /// the chain therefore contains only an intent, and restart reloads the unchanged floor.
    #[tokio::test]
    async fn failed_society_floor_remove_persist_is_an_intent_not_a_terminal_fact() {
        let (dir, state) = test_state().await;
        let (prior_floor, prior_generation) = {
            let mut s = state.lock().await;
            s.commit_standing_scope(|st| {
                st.floor_add(crate::server::standing_scope::FloorEntry {
                    path: "/x/remove-persist".into(),
                    added_at: 1,
                    added_by: "operator".into(),
                    reason: "restart invariant".into(),
                    ..Default::default()
                })
            })
            .unwrap();
            (s.standing_scope.floor.clone(), s.standing_scope.generation)
        };

        // Fail the staged vault save just before rename, without affecting witness.db.
        crate::vault::storage::fail_next_save_before_rename();
        let resp = scope_floor_remove(
            State(state.clone()),
            Json(serde_json::json!({
                "path": "/x/remove-persist",
                "reason": "exercise persist failure",
            })),
        )
        .await
        .into_response();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);

        {
            let s = state.lock().await;
            assert_eq!(s.standing_scope.floor, prior_floor);
            assert_eq!(s.standing_scope.generation, prior_generation);
            let chain = s.recent_chain(20);
            assert!(
                chain
                    .iter()
                    .any(|e| e.event_type == "society_floor_remove_intent")
            );
            assert!(
                !chain
                    .iter()
                    .any(|e| e.event_type == "society_floor_removed"),
                "a failed persist must not mint a terminal removal"
            );
        }

        drop(state);
        let vault = Vault::open(dir.path().join("v.enc"), "p".into()).unwrap();
        let restarted = crate::server::build_state(vault, dir.path(), "p").unwrap();
        let s = restarted.lock().await;
        assert!(
            s.standing_scope.floor_allows("/x/remove-persist"),
            "restart must agree with the non-terminal chain state"
        );
        assert_eq!(s.standing_scope.generation, prior_generation);
    }

    /// The terminal removal witness is part of finality too. If it fails after the durable
    /// candidate lands, restore the exact prior floor and generation in memory and vault;
    /// after the witness recovers, the identical retry removes durably.
    #[tokio::test]
    async fn unwitnessed_society_floor_remove_restores_prior_store_and_restart_state() {
        let (dir, state) = test_state().await;
        let (prior_floor, prior_generation) = {
            let mut s = state.lock().await;
            s.commit_standing_scope(|st| {
                st.floor_add(crate::server::standing_scope::FloorEntry {
                    path: "/x/remove-terminal".into(),
                    added_at: 1,
                    added_by: "operator".into(),
                    reason: "terminal invariant".into(),
                    ..Default::default()
                })
            })
            .unwrap();
            (s.standing_scope.floor.clone(), s.standing_scope.generation)
        };
        let remove = |state: &SharedState| {
            let state = state.clone();
            async move {
                scope_floor_remove(
                    State(state),
                    Json(serde_json::json!({
                        "path": "/x/remove-terminal",
                        "reason": "exercise terminal failure",
                    })),
                )
                .await
                .into_response()
            }
        };

        let key = crate::storage::storage_key(dir.path(), "p").unwrap();
        let conn = rusqlite::Connection::open(dir.path().join("witness.db")).unwrap();
        conn.pragma_update(None, "key", hex::encode(key)).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_society_floor_removed
             BEFORE INSERT ON chain_entries
             WHEN NEW.event_type = 'society_floor_removed'
             BEGIN SELECT RAISE(FAIL, 'injected witness failure'); END;",
        )
        .unwrap();

        let resp = remove(&state).await;
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        {
            let s = state.lock().await;
            assert_eq!(s.standing_scope.floor, prior_floor);
            assert_eq!(s.standing_scope.generation, prior_generation);
            let chain = s.recent_chain(20);
            assert!(
                chain
                    .iter()
                    .any(|e| e.event_type == "society_floor_remove_intent")
            );
            assert!(
                !chain
                    .iter()
                    .any(|e| e.event_type == "society_floor_removed")
            );
        }

        conn.execute_batch("DROP TRIGGER fail_society_floor_removed")
            .unwrap();
        let resp = remove(&state).await;
        assert_eq!(resp.status(), StatusCode::OK, "the identical retry lands cleanly");
        {
            let s = state.lock().await;
            assert!(!s.standing_scope.floor_allows("/x/remove-terminal"));
            assert_eq!(s.standing_scope.generation, prior_generation + 1);
        }
        drop(conn);
        drop(state);

        let vault = Vault::open(dir.path().join("v.enc"), "p".into()).unwrap();
        let restarted = crate::server::build_state(vault, dir.path(), "p").unwrap();
        let s = restarted.lock().await;
        assert!(
            !s.standing_scope.floor_allows("/x/remove-terminal"),
            "a terminal removal must survive restart"
        );
        assert_eq!(s.standing_scope.generation, prior_generation + 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Vault;
    use crate::server::state::ServerState;

    fn make_shared_state() -> (tempfile::TempDir, SharedState) {
        let dir = tempfile::TempDir::new().unwrap();
        let vault = Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        let state = ServerState::open(vault, dir.path(), "p").unwrap();
        (dir, Arc::new(crate::server::state_lock::StateCell::new(state)))
    }

    /// Issue #423: a GET must consume only the immutable read model. Holding
    /// the authoritative state lock simulates a governance write in progress;
    /// the cached dashboard remains immediately readable and cannot join that
    /// write's critical section.
    #[tokio::test]
    async fn dashboard_get_does_not_touch_authoritative_state() {
        let (_dir, state) = make_shared_state();
        let snapshot = { state.lock().await.dashboard_snapshot(1) };
        let (model, _refresh_rx) = DashboardReadModel::new();
        model.publish(DashboardRange::Hour, snapshot);

        let _authoritative_write = state.lock().await;
        let response = tokio::time::timeout(
            Duration::from_millis(100),
            dashboard_json(
                Extension(model),
                Query(DashboardQuery {
                    range: Some("hour".into()),
                }),
            ),
        )
        .await
        .expect("a cached display read must not wait for authoritative state")
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);
    }

    /// A dashboard poll re-reads the live feed only when the chain has moved or the read is
    /// old. Measured 2026-09-17: an open dashboard re-read the chain every two seconds and was
    /// most of the daemon's CPU. (Trust derivation's rule is tested in `derivation_cache`.)
    #[test]
    fn a_quiet_chain_is_not_reread_on_every_poll() {
        let t0 = std::time::Instant::now();
        let two = t0 + std::time::Duration::from_secs(2);
        assert!(live_read_is_current(100, t0, 100, two), "quiet chain, fresh read: reuse");
        assert!(!live_read_is_current(100, t0, 101, two), "the chain moved: re-read");
        assert!(!live_read_is_current(100, t0, 100, t0 + DASHBOARD_PROJECTION_MAX_AGE),
                "rolling windows still roll: a 30 s old live read is re-read on a quiet chain");
    }

    /// Codex review 18933, P2: when derivations are due the worker folds TWICE, and the second
    /// snapshot can reflect rows committed after the first. The length the worker waits for
    /// must cover the snapshot it publishes, not the first fold's. An append lands between the
    /// folds (via the seam) and stays in the commit-to-fsync window.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_second_dashboard_fold_waits_for_what_it_reflects() {
        let (_dir, state) = make_shared_state();
        let sid = crate::server::handler::tool_connect(&state, &serde_json::json!({
            "plugin_id": "codex", "host_agent": "h"})).await.unwrap()["sessionId"]
            .as_str().unwrap().to_string();
        let b = crate::server::handler::tool_begin_action(&state, &serde_json::json!({
            "tool_name": "Read", "target": "/tmp/x", "parameters": {"file_path": "/tmp/x"},
            "session_id": sid})).await.unwrap();
        crate::server::handler::tool_record_outcome(&state, &serde_json::json!({
            "action_id": b["actionId"], "success": true, "session_id": sid})).await.unwrap();
        let chain_store = { state.lock().await.chain_store.clone() };
        chain_store.durability().flush_committed_blocking().unwrap();
        // A fresh derivation cache has derived nobody: the first fold registers the member's
        // grain, so the second fold runs.
        let hold = chain_store.durability().hold_flush_for_test();
        let projection = DashboardChainProjection::read(&chain_store, 100, None);
        let appended = StdMutex::new(None);
        let seam = || {
            let row = chain_store.append("battery_fact", serde_json::json!({"between": "folds"}), "lct:x").unwrap();
            *appended.lock().unwrap() = Some(row.chain_position);
        };
        let (snapshot, observed_len) =
            fold_dashboard_snapshot(&state, &chain_store, projection, None, "all", &seam).await;
        drop(hold);
        let pos = appended.lock().unwrap().expect("setup: derivations were due, so the worker folded twice");
        assert_eq!(snapshot.society.chain_length, pos + 1, "the second fold reflects the append");
        assert!(observed_len > pos,
                "the snapshot reflects chain position {pos}, but the worker would wait only for length {observed_len}");
    }

    #[test]
    fn dashboard_refresh_is_single_flight_and_failure_keeps_last_good_snapshot() {
        let (_dir, state) = make_shared_state();
        let snapshot = state
            .try_lock()
            .expect("fresh test state")
            .dashboard_snapshot(1);
        let expected = snapshot.generated_at;
        let (model, mut refresh_rx) = DashboardReadModel::new();
        model.publish(DashboardRange::Hour, snapshot);

        for _ in 0..8 {
            model.request_refresh(DashboardRange::Hour);
        }
        assert_eq!(refresh_rx.try_recv(), Ok(DashboardRange::Hour));
        assert!(refresh_rx.try_recv().is_err(), "one range queues only once");

        model.failed(DashboardRange::Hour);
        assert_eq!(
            model.get(DashboardRange::Hour).map(|s| s.generated_at),
            Some(expected),
            "a failed refresh must retain the last honest snapshot"
        );
        model.request_refresh(DashboardRange::Hour);
        assert_eq!(
            refresh_rx.try_recv(),
            Ok(DashboardRange::Hour),
            "failure releases the single-flight slot for retry"
        );
    }

    /// Issue #482 regression probe: a governance-ledger read must NOT hold the
    /// global state lock. Before 14be6a5 the handler held `state.lock()` across
    /// the whole SQL read + projection + paging (8–15s on the live chain), so the
    /// dashboard's own poll starved every other caller — and the plugin gate's
    /// witness budget is 1.5s. The acceptance question is therefore: while
    /// ledger reads are in flight, how long does an UNRELATED state-lock
    /// acquisition wait? That is a wall-clock quantity by definition, and that
    /// is what this test measures.
    ///
    /// Construction:
    /// 1. Seed a chain whose rows carry a large padding field, then run ONE
    ///    ledger read to calibrate: `read` is what the expensive section costs
    ///    on THIS box (~2s here; the padding keeps it from collapsing to
    ///    nothing on a fast box — every row is fetched and its event_data
    ///    parsed). The calibration response is also checked field by field:
    ///    the lock change must not change the ledger's answer.
    /// 2. Hold the state lock, spawn ONE reader (it signals `started` and parks
    ///    on the lock in the same poll), then drop the guard and immediately
    ///    re-acquire, timing the wait. `tokio::sync::Mutex` grants fairly, so
    ///    the wait is exactly the reader's lock hold: microseconds under the
    ///    fix (an `Arc::clone`), a full read under the old shape.
    ///
    /// Why the spinner tasks: this probe depends on a woken waiter being
    /// POLLED promptly, and empirically it is not. The reader's read is
    /// synchronous, so once it starts it occupies its worker for the whole
    /// read; a waiter woken into that worker's local queue is not looked at
    /// until the read ends, and on a loaded box no parked worker came to steal
    /// it — measured here: a woken waiter sat unpolled behind NINE completed
    /// 410ms reads on a 14-worker runtime. The spinners (`yield_now` in a loop)
    /// keep every other worker awake and stealing, so a woken waiter is polled
    /// within microseconds. With them, the measured wait is the lock hold and
    /// nothing else.
    ///
    /// Why the margins are safe:
    /// * Fixed code: the wait is one `Arc::clone` hold plus one task handoff —
    ///   microseconds to single-digit milliseconds — against a 1s bound. The
    ///   bound does NOT depend on the read being slow, so the test cannot flake
    ///   on a fast box, and the measured interval starts inside the test task
    ///   itself, so the test's own scheduling latency before the measurement
    ///   is not part of it.
    /// * Old shape: the wait is a full read. The primary bound (1s, against the
    ///   gate's 1.5s witness budget) catches it wherever a padded read costs
    ///   >1s; the comparative bound (wait < read/4, applied only when the
    ///   calibration read is >= 100ms) catches it on any box where the read is
    ///   measurable at all, because under the old shape wait == read.
    /// * Earlier versions of this test failed in instructive ways, recorded so
    ///   they are not re-tried: (a) asserting `JoinHandle::is_finished` at the
    ///   re-acquisition point PASSED against the old shape (the guard's drop
    ///   at function end races the task's completion mark) and FAILED against
    ///   the fixed shape when the read was short (a ~10ms read is the same
    ///   order as wakeup latency); (b) amplifying with K queued readers
    ///   serialized the readers themselves on one worker — K x read even with
    ///   the fix — because nobody was awake to steal the woken waiters.
    #[tokio::test]
    async fn chain_query_returns_bounded_pages_and_continuation_488() {
        let (_dir, state) = make_shared_state();
        {
            let s = state.lock().await;
            for i in 0..1_005 {
                s.append_chain("policy_edit", serde_json::json!({
                    "change": "add_rule", "rule_id": format!("r{i}")
                })).unwrap();
            }
        }
        let expected = state.lock().await.chain_len() as usize;
        let resp = chain_query(
            State(state.clone()),
            Query(ChainQuery {
                range: Some("all".into()), limit: Some(500), ..Default::default()
            }),
        ).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let first: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(first["entries"].as_array().map(Vec::len), Some(500));
        assert!(first["read_error"].is_null());
        let cursor = first["before_position"].as_u64().expect("older rows");

        let resp = chain_query(
            State(state.clone()),
            Query(ChainQuery {
                range: Some("all".into()), limit: Some(500), before_position: Some(cursor),
                ..Default::default()
            }),
        ).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let second: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(second["entries"].as_array().map(Vec::len), Some(500));
        let cursor = second["before_position"].as_u64().expect("the final page");
        assert!(second["read_error"].is_null());

        let resp = chain_query(
            State(state.clone()),
            Query(ChainQuery {
                range: Some("all".into()), limit: Some(500), before_position: Some(cursor),
                ..Default::default()
            }),
        ).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let third: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(third["entries"].as_array().map(Vec::len), Some(expected - 1_000));
        assert_eq!(third["before_position"], serde_json::Value::Null);
        assert!(third["read_error"].is_null());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn governance_ledger_read_does_not_hold_the_state_lock() {
        // ~77MB of event_data in total: the first page costs ~2s on the 2026-08 WSL
        // dev box. ROWS crosses the hard page cap, so the cursor is exercised too.
        const ROWS: usize = 1_200;
        const PAD: usize = 65_536;

        let (_dir, state) = make_shared_state();
        {
            let s = state.lock().await;
            let pad = "x".repeat(PAD);
            for i in 0..ROWS {
                s.append_chain(
                    "policy_edit",
                    serde_json::json!({"change": "add_rule", "rule_id": format!("r{i}"), "pad": pad}),
                )
                .unwrap();
            }
        }

        let spawn_handler = |state: &SharedState| {
            let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
            let handle = tokio::spawn({
                let state = Arc::clone(state);
                async move {
                    let _ = started_tx.send(());
                    governance_ledger(
                        State(state),
                        Query(LedgerQuery {
                            status: None,
                            range: Some("all".into()),
                            limit: Some(2_000),
                            before_position: None,
                        }),
                    )
                    .await
                    .into_response()
                }
            });
            (handle, started_rx)
        };

        // Calibrate one page, then follow its cursor: every seeded admin act is returned,
        // no page exceeds the hard cap, and no read error is hidden.
        let t = std::time::Instant::now();
        let (h, started) = spawn_handler(&state);
        started.await.unwrap();
        let resp = h.await.unwrap();
        let read = t.elapsed();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let page: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(page["scanned"].as_u64(), Some(1_000));
        assert_eq!(page["rows"].as_array().map(Vec::len), Some(1_000));
        assert_eq!(page["truncated"].as_bool(), Some(true));
        assert!(page.get("read_error").is_none());
        let cursor = page["before_position"].as_u64().expect("an older page");
        let resp = governance_ledger(
            State(state.clone()),
            Query(LedgerQuery {
                status: None,
                range: Some("all".into()),
                limit: Some(2_000),
                before_position: Some(cursor),
            }),
        ).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let older: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(older["scanned"].as_u64(), Some((ROWS - 1_000) as u64));
        assert_eq!(older["rows"].as_array().map(Vec::len), Some(ROWS - 1_000));
        assert_eq!(older["before_position"], serde_json::Value::Null);
        assert!(older.get("read_error").is_none());

        // The spinners: keep every other worker awake and stealing, so the
        // woken waiter below is polled promptly (see the doc comment).
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut spinners = Vec::new();
        for _ in 0..6 {
            let stop = Arc::clone(&stop);
            spinners.push(tokio::spawn(async move {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    tokio::task::yield_now().await;
                }
            }));
        }

        let guard = state.lock().await;
        let (h, started) = spawn_handler(&state);
        started.await.unwrap();
        // The handler signalled started and parked on the lock in the same
        // poll; the settle is belt-and-braces. A laggard would only weaken
        // old-shape discrimination, never fail the fixed code.
        tokio::time::sleep(Duration::from_millis(20)).await;

        let t_drop = std::time::Instant::now();
        drop(guard);
        let reacquired = state.lock().await;
        let wait = t_drop.elapsed();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        drop(reacquired);

        assert!(
            wait < Duration::from_secs(1),
            "an unrelated state-lock acquisition waited {wait:?} behind one in-flight \
             ledger read (calibrated at {read:?} on this box) — the read is holding the \
             global lock again (issue #482: the gate's 1.5s witness budget starves \
             behind a dashboard poll)"
        );
        if read >= Duration::from_millis(100) {
            assert!(
                wait < read / 4,
                "the state-lock wait {wait:?} is a substantial fraction of the full \
                 ledger read {read:?} — the read is serialized behind the state lock \
                 again (issue #482)"
            );
        }

        // The reader completes without ever needing the state lock again.
        assert_eq!(h.await.unwrap().status(), StatusCode::OK);
        for s in spinners {
            s.await.unwrap();
        }
    }
}

/// #1030: the operator writes transport bindings. Validation refuses the incomplete shapes,
/// a write is durable across restart, and a set whose terminal witness fails is not in force.
#[cfg(test)]
mod transport_binding_route_tests {
    use super::*;
    use crate::vault::Vault;
    use tempfile::TempDir;

    async fn test_state() -> (TempDir, SharedState) {
        let dir = TempDir::new().unwrap();
        let vault = Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        let state = crate::server::build_state(vault, dir.path(), "p").unwrap();
        (dir, state)
    }

    async fn set(state: &SharedState, body: serde_json::Value) -> axum::response::Response {
        transport_binding_set(State(state.clone()), Json(body)).await.into_response()
    }

    #[tokio::test]
    async fn an_incomplete_binding_is_refused_and_writes_nothing() {
        let (_dir, state) = test_state().await;
        for body in [
            serde_json::json!({"member": "cbp-being", "mode": "relay", "carrier_lct": "seat", "reason": "r"}),
            serde_json::json!({"member": "cbp-being", "mode": "direct", "reason": "r"}),
            serde_json::json!({"member": "cbp-being", "mode": "direct_required"}),
            serde_json::json!({"member": "cbp-being", "mode": "sideways", "reason": "r"}),
            // GPT review of #1031: a hub-scoped binding would be stored and never enforced.
            serde_json::json!({"member": "cbp-being", "hub": "hub-lct-1", "mode": "direct_required", "reason": "r"}),
        ] {
            assert_eq!(set(&state, body.clone()).await.status(), StatusCode::BAD_REQUEST, "{body}");
        }
        let s = state.lock().await;
        assert!(s.transport_bindings.bindings.is_empty());
        assert!(!s.recent_chain(20).iter().any(|e| e.event_type.starts_with("transport_binding")));
    }

    #[tokio::test]
    async fn a_binding_survives_restart_and_removal_moves_the_generation() {
        let (dir, state) = test_state().await;
        let body = serde_json::json!({
            "member": "cbp-being", "mode": "direct", "carrier_lct": "7ba65c0d",
            "reason": "the being holds its own hub identity",
        });
        assert_eq!(set(&state, body).await.status(), StatusCode::OK);
        drop(state);
        let vault = Vault::open(dir.path().join("v.enc"), "p".into()).unwrap();
        let state = crate::server::build_state(vault, dir.path(), "p").unwrap();
        {
            let s = state.lock().await;
            let b = s.transport_bindings.get("cbp-being", "any-hub").expect("restart must reload the binding");
            assert_eq!((b.carrier_lct.as_deref(), b.version), (Some("7ba65c0d"), 1));
        }
        let resp = transport_binding_remove(
            State(state.clone()),
            Json(serde_json::json!({"member": "cbp-being", "reason": "test"})),
        )
        .await
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let s = state.lock().await;
        assert!(s.transport_bindings.get("cbp-being", "*").is_none());
        assert_eq!(s.transport_bindings.generation, 2);
        assert!(s.recent_chain(20).iter().any(|e| e.event_type == "transport_binding_removed"));
    }

    #[tokio::test]
    async fn an_unwitnessed_binding_is_rolled_back() {
        let (dir, state) = test_state().await;
        let key = crate::storage::storage_key(dir.path(), "p").unwrap();
        let conn = rusqlite::Connection::open(dir.path().join("witness.db")).unwrap();
        conn.pragma_update(None, "key", hex::encode(key)).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_binding_success BEFORE INSERT ON chain_entries
             WHEN NEW.event_type = 'transport_binding_set'
             BEGIN SELECT RAISE(FAIL, 'injected witness failure'); END;",
        )
        .unwrap();
        let body = serde_json::json!({"member": "cbp-being", "mode": "direct_required", "reason": "r"});
        assert_eq!(set(&state, body.clone()).await.status(), StatusCode::INTERNAL_SERVER_ERROR);
        {
            let s = state.lock().await;
            assert!(s.transport_bindings.bindings.is_empty(), "not in force without its record");
            assert_eq!(s.transport_bindings.generation, 0);
        }
        conn.execute_batch("DROP TRIGGER fail_binding_success").unwrap();
        assert_eq!(set(&state, body).await.status(), StatusCode::OK, "the identical retry lands");
    }
}

#[cfg(test)]
mod operator_vault_tests {
    //! The operator vault surface (Govern -> vault, and the desktop app's Vault screen) over
    //! GET/POST /api/vault and DELETE /api/vault/:name. Before these pins, DELETE removed any
    //! entry, the daemon's identity keypair included, wrote nothing to the chain, and answered
    //! a missing name with 200 + an error body.
    use super::*;
    use crate::vault::{Vault, VaultEntry};
    use tempfile::TempDir;

    async fn test_state() -> (TempDir, SharedState) {
        let dir = TempDir::new().unwrap();
        let vault = Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        let state = crate::server::build_state(vault, dir.path(), "p").unwrap();
        (dir, state)
    }

    async fn body_json(r: axum::response::Response) -> serde_json::Value {
        let b = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
        serde_json::from_slice(&b).unwrap()
    }

    #[tokio::test]
    async fn list_marks_system_entries_and_carries_no_values() {
        let (_dir, state) = test_state().await;
        {
            let mut s = state.lock().await;
            s.vault.upsert(VaultEntry::new("ai_identity_secret", "SIGNING-KEY")).unwrap();
            s.vault.upsert(VaultEntry::new("github-pat", "TOKEN-VALUE")).unwrap();
        }
        let r = vault_list(State(state.clone())).await.into_response();
        let text = serde_json::to_string(&body_json(r).await).unwrap();
        assert!(!text.contains("SIGNING-KEY") && !text.contains("TOKEN-VALUE"), "{text}");
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        let by = |n: &str| v["entries"].as_array().unwrap().iter().find(|e| e["name"] == n).unwrap().clone();
        assert!(by("ai_identity_secret")["system"].is_string());
        assert!(by("github-pat")["system"].is_null());
    }

    #[tokio::test]
    async fn delete_refuses_system_entries_and_keeps_them() {
        let (_dir, state) = test_state().await;
        state.lock().await.vault.upsert(VaultEntry::new("ai_identity_secret", "K")).unwrap();
        let r = vault_delete(State(state.clone()), Path("ai_identity_secret".into())).await.into_response();
        assert_eq!(r.status(), StatusCode::CONFLICT);
        assert!(state.lock().await.vault.get("ai_identity_secret").is_some());
    }

    #[tokio::test]
    async fn delete_removes_a_credential_and_witnesses_it_without_the_value() {
        let (_dir, state) = test_state().await;
        state.lock().await.vault.upsert(VaultEntry::new("p0-004-cred", "sk-test-1234")).unwrap();
        let r = vault_delete(State(state.clone()), Path("p0-004-cred".into())).await.into_response();
        assert_eq!(r.status(), StatusCode::OK);
        let s = state.lock().await;
        assert!(s.vault.get("p0-004-cred").is_none());
        let e = s.recent_chain(10).into_iter().find(|e| e.event_type == "vault_entry_removed")
            .expect("an operator delete must be on the chain");
        assert_eq!(e.event_data["name"], "p0-004-cred");
        assert!(!e.event_data.to_string().contains("sk-test-1234"));
    }

    /// Make the next chain append of `event_type` fail, the way the transport-binding and
    /// scope rollback tests do: a trigger on the encrypted witness DB.
    fn fail_appends_of(dir: &std::path::Path, event_type: &str) -> rusqlite::Connection {
        let key = crate::storage::storage_key(dir, "p").unwrap();
        let conn = rusqlite::Connection::open(dir.join("witness.db")).unwrap();
        conn.pragma_update(None, "key", hex::encode(key)).unwrap();
        conn.execute_batch(&format!(
            "CREATE TRIGGER fail_vault_witness BEFORE INSERT ON chain_entries
             WHEN NEW.event_type = '{event_type}'
             BEGIN SELECT RAISE(FAIL, 'injected witness failure'); END;")).unwrap();
        conn
    }

    /// GPT review of #1123: a delete must not stand without its record. With the append
    /// failing, the entry is restored exactly (same id and value) and the answer is a 500.
    #[tokio::test]
    async fn delete_whose_witness_fails_is_rolled_back() {
        let (dir, state) = test_state().await;
        state.lock().await.vault.upsert(VaultEntry::new("p0-004-cred", "sk-test-1234")).unwrap();
        let id0 = state.lock().await.vault.get("p0-004-cred").unwrap().id;
        let conn = fail_appends_of(dir.path(), "vault_entry_removed");
        let r = vault_delete(State(state.clone()), Path("p0-004-cred".into())).await.into_response();
        assert_eq!(r.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = body_json(r).await;
        assert!(body["error"].as_str().unwrap().contains("NOT deleted"), "{body}");
        conn.execute_batch("DROP TRIGGER fail_vault_witness").unwrap();
        let s = state.lock().await;
        let e = s.vault.get("p0-004-cred").expect("rolled back: the entry is still there");
        assert_eq!((e.id, e.secret.as_str()), (id0, "sk-test-1234"), "restored exactly");
        assert!(!s.recent_chain(10).iter().any(|e| e.event_type == "vault_entry_removed"));
    }

    /// And an add must not stand without its record: the entry is removed again, 500.
    #[tokio::test]
    async fn add_whose_witness_fails_is_rolled_back() {
        let (dir, state) = test_state().await;
        let conn = fail_appends_of(dir.path(), "vault_entry_added");
        let r = vault_add(State(state.clone()), Json(serde_json::json!(
            {"name": "openai-key", "value": "SECRET-V", "allowed_consumers": ["kimi-code"]}))).await.into_response();
        assert_eq!(r.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = body_json(r).await;
        assert!(body["error"].as_str().unwrap().contains("NOT stored"), "{body}");
        conn.execute_batch("DROP TRIGGER fail_vault_witness").unwrap();
        let s = state.lock().await;
        assert!(s.vault.get("openai-key").is_none(), "rolled back: nothing stored");
        assert!(!s.recent_chain(10).iter().any(|e| e.event_type == "vault_entry_added"));
    }

    #[tokio::test]
    async fn delete_of_a_missing_name_is_404_not_a_green_error() {
        let (_dir, state) = test_state().await;
        let r = vault_delete(State(state.clone()), Path("nope".into())).await.into_response();
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn add_refuses_system_names_and_duplicates_and_witnesses_a_write() {
        let (_dir, state) = test_state().await;
        let add = |b: serde_json::Value| { let st = state.clone(); async move { vault_add(State(st), Json(b)).await.into_response() } };
        let r = add(serde_json::json!({"name":"hub_urls","value":"x"})).await;
        assert_eq!(r.status(), StatusCode::CONFLICT);
        assert!(state.lock().await.vault.get("hub_urls").is_none());
        let r = add(serde_json::json!({"name":"openai-key","value":"SECRET-V","allowed_consumers":["kimi-code"]})).await;
        assert_eq!(r.status(), StatusCode::OK);
        let r = add(serde_json::json!({"name":"openai-key","value":"other"})).await;
        assert_eq!(r.status(), StatusCode::CONFLICT);
        let s = state.lock().await;
        let e = s.recent_chain(10).into_iter().find(|e| e.event_type == "vault_entry_added")
            .expect("an operator add must be on the chain");
        assert_eq!(e.event_data["name"], "openai-key");
        assert!(!e.event_data.to_string().contains("SECRET-V"));
    }

    // ── #1131 class A: every consequential act is recorded or undone ─────────────────────────
    //
    // Each arm injects a failure on exactly ONE event type (fail_appends_of) and asks what the
    // governed state looks like AFTER — not merely whether the call returned an error.

    #[tokio::test]
    async fn society_loosening_requires_reason_and_tightening_does_not() {
        let (_dir, state) = test_state().await;
        state.lock().await.vault.set_active_preset("strict").unwrap();
        let refused = policy_set_preset(State(state.clone()), None,
            Json(serde_json::json!({"preset": "permissive"}))).await.into_response();
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        assert_eq!(state.lock().await.vault.policy().active_preset, "strict");

        let accepted = policy_set_preset(State(state.clone()), None,
            Json(serde_json::json!({"preset": "permissive", "reason": "incident review"})))
            .await.into_response();
        assert_eq!(accepted.status(), StatusCode::OK);
        let body = body_json(accepted).await;
        assert_eq!(body["from_preset"], "strict");
        assert_eq!(body["reason"], "incident review");
        assert!(body["durability"].as_str().unwrap().contains("no expiry"));
        let entries = state.lock().await.recent_chain(8);
        let edit = entries.iter().find(|entry| entry.event_type == "policy_edit")
            .expect("the preset transition is witnessed");
        assert_eq!(edit.event_data["from_preset"], "strict");
        assert_eq!(edit.event_data["preset"], "permissive");
        assert_eq!(edit.event_data["reason"], "incident review");

        state.lock().await.vault.set_active_preset("permissive").unwrap();
        let tightened = policy_set_preset(State(state.clone()), None,
            Json(serde_json::json!({"preset": "strict"}))).await.into_response();
        assert_eq!(tightened.status(), StatusCode::OK);
        assert_eq!(state.lock().await.vault.policy().active_preset, "strict");
    }

    #[tokio::test]
    async fn a_law_edit_whose_record_fails_leaves_the_law_as_it_was() {
        let (dir, state) = test_state().await;
        let before = state.lock().await.vault.policy().active_preset.clone();
        let other = crate::policy::PRESET_NAMES.iter().find(|p| **p != before).unwrap().to_string();
        let conn = fail_appends_of(dir.path(), "policy_edit");
        let r = policy_set_preset(State(state.clone()), None, Json(serde_json::json!({"preset": other, "reason": "test policy change"})))
            .await.into_response();
        assert_eq!(r.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(body_json(r).await["error"].as_str().unwrap().contains("previous policy is restored"));
        assert_eq!(state.lock().await.vault.policy().active_preset, before, "the law changed unrecorded");
        // and the same edit, recordable, stands
        conn.execute_batch("DROP TRIGGER fail_vault_witness").unwrap();
        let r = policy_set_preset(State(state.clone()), None, Json(serde_json::json!({"preset": other, "reason": "test policy change"})))
            .await.into_response();
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(state.lock().await.vault.policy().active_preset, other);
    }

    #[tokio::test]
    async fn a_policy_edit_helper_restores_on_every_route_shape() {
        // The five routes share policy_edit_recorded; this pins the helper on an edit shape the
        // preset test does not cover (an override insert), with the record failing in-process.
        let (_dir, state) = test_state().await;
        let mut s = state.lock().await;
        let before = s.vault.policy().overrides.clone();
        let err = policy_edit_recorded(
            &mut s,
            |v| v.set_policy_override("some-rule", crate::vault::PolicyOverride { decision: None, enabled: Some(false) }),
            |_, _| Err(anyhow::anyhow!("chain store refused the append")),
        )
        .unwrap_err();
        assert!(err.contains("previous policy is restored"), "{err}");
        assert_eq!(s.vault.policy().overrides, before);
    }

    #[tokio::test]
    async fn an_instance_grant_whose_record_fails_is_undone_and_a_revoke_is_refused() {
        let (dir, state) = test_state().await;
        let conn = fail_appends_of(dir.path(), "policy_instance_grant");
        let r = policy_set_instance_grant(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "kimi-code", "role": "worker", "preset": "permissive", "reason": "r"})))
            .await.into_response();
        assert_eq!(r.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(state.lock().await.instance_grants.is_empty(), "a widening stood unrecorded");
        conn.execute_batch("DROP TRIGGER fail_vault_witness").unwrap();
        // now grant for real, then fail the REVOKE's record: the grant must still be in force
        let r = policy_set_instance_grant(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "kimi-code", "role": "worker", "preset": "permissive", "reason": "r"})))
            .await.into_response();
        assert_eq!(r.status(), StatusCode::OK);
        assert!(!state.lock().await.instance_grants.is_empty(),
                "permissive over the default must be a LOOSENING (memory grant), or this test proves nothing");
        let _c2 = fail_appends_of(dir.path(), "policy_instance_grant_revoked");
        let r = policy_revoke_instance_grant(State(state.clone()), Path(("kimi-code".into(), "worker".into())))
            .await.into_response();
        assert_eq!(r.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!state.lock().await.instance_grants.is_empty(), "a revoke stood unrecorded");
    }

    /// #1306 (dp, 2026-10-28, option 2): a loosening WITH an expiry survives a restart until that
    /// expiry; one without does not; a revoke stays revoked; an expired row is never restored.
    #[tokio::test]
    async fn an_expiring_loosening_survives_a_restart_and_an_open_ended_one_does_not() {
        async fn reopen(dir: &TempDir) -> SharedState {
            let vault = Vault::open(dir.path().join("v.enc"), "p".into()).unwrap();
            crate::server::build_state(vault, dir.path(), "p").unwrap()
        }
        let key = |p: &str| (p.to_string(), "worker".to_string());
        let (dir, state) = test_state().await;
        let r = policy_set_instance_grant(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "kimi-code", "role": "worker", "preset": "permissive", "reason": "r",
            "expires_in_secs": 3600})))
            .await.into_response();
        assert_eq!(r.status(), StatusCode::OK);
        assert!(body_json(r).await["durability"].as_str().unwrap().starts_with("vault until its expiry"));
        let r = policy_set_instance_grant(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "codex", "role": "worker", "preset": "permissive", "reason": "r"})))
            .await.into_response();
        assert_eq!(r.status(), StatusCode::OK);
        assert!(body_json(r).await["durability"].as_str().unwrap().starts_with("memory-only"));
        drop(state);

        let state = reopen(&dir).await;
        {
            let s = state.lock().await;
            let g = s.instance_grants.get(&key("kimi-code")).expect("the expiring loosening was not restored");
            assert_eq!(g.preset, "permissive");
            assert!(g.expires_at.is_some());
            assert!(s.instance_grants.get(&key("codex")).is_none(), "an open-ended loosening outlived a restart");
        }
        // a revoke stays revoked across the next restart
        let r = policy_revoke_instance_grant(State(state.clone()), Path(("kimi-code".into(), "worker".into())))
            .await.into_response();
        assert_eq!(r.status(), StatusCode::OK);
        drop(state);
        let state = reopen(&dir).await;
        assert!(state.lock().await.instance_grants.is_empty(), "a revoked grant came back");

        // an expired row in the document is never restored
        {
            let mut s = state.lock().await;
            let rows = vec![crate::server::state::ExpiringGrantRow {
                plugin_id: "kimi-code".into(), role: "worker".into(),
                grant: crate::server::state::InstanceGrant {
                    preset: "permissive".into(), granted_by: "operator".into(), granted_at: 1,
                    reason: "r".into(), expires_at: Some(2),
                },
            }];
            s.save_expiring_grants(&rows).unwrap();
        }
        drop(state);
        let state = reopen(&dir).await;
        assert!(state.lock().await.instance_grants.is_empty(), "an expired loosening was restored");
    }

    #[tokio::test]
    async fn an_expiring_loosening_past_the_ceiling_or_out_of_range_is_refused() {
        let (_dir, state) = test_state().await;
        let ceiling = crate::server::state::MAX_EXPIRING_LOOSENING_SECS;
        for secs in [ceiling + 1, u64::MAX] {
            let r = policy_set_instance_grant(State(state.clone()), Json(serde_json::json!({
                "plugin_id": "kimi-code", "role": "worker", "preset": "permissive", "reason": "r",
                "expires_in_secs": secs})))
                .await.into_response();
            assert_eq!(r.status(), StatusCode::BAD_REQUEST, "{secs}");
            assert!(state.lock().await.instance_grants.is_empty(), "{secs} granted something");
        }
        // the ceiling itself is accepted
        let r = policy_set_instance_grant(State(state.clone()), Json(serde_json::json!({
            "plugin_id": "kimi-code", "role": "worker", "preset": "permissive", "reason": "r",
            "expires_in_secs": ceiling})))
            .await.into_response();
        assert_eq!(r.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn a_seat_config_write_whose_record_fails_restores_the_previous_document() {
        use super::super::seat_config as sc;
        let (dir, state) = test_state().await;
        let put = |env: &str| serde_json::json!({"plugin_id": "claude-code",
            "config": {"env": {"HESTIA_WORKSPACE": env}, "note": ""}});
        let r = config_put_seat(State(state.clone()), Json(put("/w/one"))).await.into_response();
        assert_eq!(r.status(), StatusCode::OK);
        let before = state.lock().await.vault.get_document(sc::SEAT_CONFIG_NS, "claude-code").map(<[u8]>::to_vec);
        let rendered = std::fs::read_to_string(sc::render_path(dir.path(), "claude-code")).unwrap();
        let _c = fail_appends_of(dir.path(), "config_seat_written");
        let r = config_put_seat(State(state.clone()), Json(put("/w/two"))).await.into_response();
        assert_eq!(r.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let s = state.lock().await;
        assert_eq!(s.vault.get_document(sc::SEAT_CONFIG_NS, "claude-code").map(<[u8]>::to_vec), before,
                   "the previous document is restored");
        assert_eq!(std::fs::read_to_string(sc::render_path(dir.path(), "claude-code")).unwrap(), rendered,
                   "and nothing unrecorded was rendered to disk");
    }

    #[tokio::test]
    async fn a_seed_whose_record_fails_leaves_the_namespace_empty() {
        use super::super::seat_config as sc;
        let (dir, state) = test_state().await;
        let _c = fail_appends_of(dir.path(), "config_seeded");
        let seed = serde_json::json!({"documents": {
            "claude-code": {"env": {"HESTIA_PLUGIN_ID": "claude-code"}, "note": ""}}});
        let r = config_seed_seats(State(state.clone()), Json(seed)).await.into_response();
        assert_eq!(r.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let s = state.lock().await;
        assert!(sc::namespace_is_empty(&s.vault), "a seed stood unrecorded");
        assert!(!sc::render_path(dir.path(), "claude-code").exists(), "and nothing was rendered");
    }

    fn test_ungovern_plan() -> crate::server::agents::UngovernPlan {
        crate::server::agents::UngovernPlan {
            member: "claude-code".into(),
            governance_id: "claude-code".into(),
            registrar: None,
            owned_targets: Vec::new(),
            unowned_targets: Vec::new(),
        }
    }

    fn test_ungovern_outcome() -> crate::server::agents::UngovernOutcome {
        crate::server::agents::UngovernOutcome { hooks_removed: 2, backup: Some("/b.json".into()) }
    }

    #[tokio::test]
    async fn ungovern_needs_a_reason_and_an_intent_record_before_it_edits() {
        let (dir, state) = test_state().await;
        let plan = test_ungovern_plan();
        let touched = std::cell::Cell::new(false);
        let e = {
            let mut s = state.lock().await;
            ungovern_ordered(&mut s, "claude-code", "  ", &plan, |_, _| {
                touched.set(true);
                Ok(test_ungovern_outcome())
            })
            .unwrap_err()
        };
        assert_eq!(e.0, StatusCode::BAD_REQUEST);
        // Something to unwire, so the call reaches the intent (a member with nothing left is
        // refused earlier, as a no-op, and never gets as far as the record).
        {
            let mut s = state.lock().await;
            let document = serde_json::to_vec(&super::super::seat_config::SeatConfig::default()).unwrap();
            s.vault
                .put_document(super::super::seat_config::SEAT_CONFIG_NS, "claude-code", document)
                .unwrap();
        }
        let _c = fail_appends_of(dir.path(), "agent_ungovern_intent");
        let e = {
            let mut s = state.lock().await;
            ungovern_ordered(&mut s, "claude-code", "locked out", &plan, |_, _| {
                touched.set(true);
                Ok(test_ungovern_outcome())
            })
            .unwrap_err()
        };
        assert_eq!(e.0, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!touched.get(), "a gate was removed with no reason or no intent record");
        assert!(
            state.lock().await.vault
                .get_document(super::super::seat_config::SEAT_CONFIG_NS, "claude-code")
                .is_some(),
            "the seat authority was removed although the intent could not be recorded"
        );
    }

    #[tokio::test]
    async fn ungovern_removes_authority_projection_and_owned_hooks_through_the_registrar() {
        use super::super::seat_config as sc;
        let (dir, state) = test_state().await;
        let repo = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo = repo.parent().unwrap();
        let operator_home = dir.path().join("operator-home");
        let member = operator_home.join("plugins/claude-code");
        std::fs::create_dir_all(member.join("hooks")).unwrap();
        std::fs::copy(repo.join("plugins/claude-code/expects.json"), member.join("expects.json")).unwrap();
        std::fs::copy(repo.join("plugins/claude-code/hooks/hooks.json"), member.join("hooks/hooks.json")).unwrap();
        let registrar = operator_home.join("deploy/register-members.py");
        std::fs::create_dir_all(registrar.parent().unwrap()).unwrap();
        std::fs::copy(repo.join("deploy/register-members.py"), &registrar).unwrap();
        let dest = operator_home.join(".claude/hooks/hestia");
        let pre = dest.join("pre_tool_use.py");
        let witness = dest.join("witness.py");
        let config = operator_home.join(".claude/settings.json");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        let original_config = serde_json::to_string_pretty(&serde_json::json!({
            "unrelated": {"keep": true},
            "hooks": {"PreToolUse": [{"matcher": "*", "hooks": [
                {"type": "command", "command": format!("python3 {}", pre.display())},
                {"type": "command", "command": "node /elsewhere/foreign.js"},
                {"type": "command", "command": format!("python3 {}", witness.display())},
            ]}]},
        })).unwrap() + "\n";
        std::fs::write(&config, &original_config).unwrap();
        let plan = crate::server::agents::UngovernPlan {
            member: "claude-code".into(),
            governance_id: "claude-code".into(),
            registrar: Some(registrar),
            owned_targets: vec![pre.display().to_string(), witness.display().to_string()],
            unowned_targets: vec!["/elsewhere/foreign.js".into()],
        };
        let document = serde_json::to_vec(&sc::SeatConfig {
            env: std::collections::BTreeMap::from([("A".into(), "one".into())]),
            note: String::new(),
        })
        .unwrap();
        {
            let mut s = state.lock().await;
            s.vault.put_document(sc::SEAT_CONFIG_NS, "claude-code", document.clone()).unwrap();
        }
        let projection = sc::render_path(dir.path(), "claude-code");
        std::fs::create_dir_all(projection.parent().unwrap()).unwrap();
        std::fs::write(&projection, "current projection").unwrap();
        let quarantine = projection.with_extension("env.unbacked");
        std::fs::write(&quarantine, "older quarantine").unwrap();

        let value = {
            let mut s = state.lock().await;
            ungovern_ordered(&mut s, "claude-code", "retire this harness", &plan, |plan, home| {
                crate::server::agents::ungovern_at(plan, home, &operator_home)
            })
            .unwrap()
        };
        assert_eq!(value["recorded"], true);
        assert_eq!(value["seat_config_removed"], true);
        assert_eq!(value["hooks_removed"], 2);
        assert_eq!(std::fs::read_to_string(value["backup"].as_str().unwrap()).unwrap(), original_config);
        let remaining: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        assert_eq!(remaining["unrelated"], serde_json::json!({"keep": true}));
        let hooks = remaining["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0]["hooks"].as_array().unwrap().len(), 1);
        assert_eq!(hooks[0]["hooks"][0]["command"], "node /elsewhere/foreign.js");
        let s = state.lock().await;
        assert!(s.vault.get_document(sc::SEAT_CONFIG_NS, "claude-code").is_none());
        assert!(!projection.exists());
        assert_eq!(std::fs::read_to_string(&quarantine).unwrap(), "current projection");
        let rows = s
            .chain_store
            .read_recent_by_types(None, &["agent_ungovern_intent", "agent_ungovern"], 10)
            .unwrap();
        assert_eq!(rows.iter().map(|row| row.event_type.as_str()).collect::<Vec<_>>(), [
            "agent_ungovern", "agent_ungovern_intent",
        ]);
        assert_eq!(rows[0].event_data["projection_quarantined_to"], quarantine.display().to_string());
        assert_eq!(rows[0].event_data["seat_config_removed"], true);
        // what was left in force is on the record and in the operator's message
        assert_eq!(rows[0].event_data["hooks_left_unowned"], serde_json::json!(["/elsewhere/foreign.js"]));
        assert!(rows[0].event_data["completes_intent"].is_null());
        let message = value["message"].as_str().unwrap();
        assert!(message.contains("2 hestia-owned hook(s) were removed"), "{message}");
        assert!(message.contains("LEFT IN PLACE: /elsewhere/foreign.js"), "{message}");
    }

    /// The states a stopped run leaves, re-invoked. Nothing to do and nothing pending: refused with
    /// no row. Stopped after the hooks and before the record: the retry closes that intent.
    #[tokio::test]
    async fn ungovern_from_a_partly_unwired_state_is_a_safe_retry_and_a_no_op_writes_nothing() {
        use super::super::seat_config as sc;
        let (dir, state) = test_state().await;
        let plan = test_ungovern_plan();
        let count = |s: &crate::server::state::ServerState| {
            s.chain_store
                .read_recent_by_types(None, &["agent_ungovern_intent", "agent_ungovern", "agent_ungovern_failed"], 50)
                .unwrap()
                .len()
        };
        let called = std::cell::Cell::new(0);
        let run = |s: &mut crate::server::state::ServerState| {
            ungovern_ordered(s, "claude-code", "retire this harness", &plan, |_, _| {
                called.set(called.get() + 1);
                Ok(crate::server::agents::UngovernOutcome { hooks_removed: 0, backup: None })
            })
        };

        // 1. Never wired, nothing pending: a refusal, and the chain does not gain a row.
        {
            let mut s = state.lock().await;
            let error = run(&mut s).unwrap_err();
            assert_eq!(error.0, StatusCode::CONFLICT);
            assert!(error.1["error"].as_str().unwrap().contains("nothing to unwire"), "{error:?}");
            assert_eq!((count(&s), called.get()), (0, 0), "a no-op recorded an ungovern");
        }

        // 2. Stopped after the vault delete, before the hooks (the fail-closed window): the
        //    projection is quarantined and no document is left. A retry is not a no-op as long as
        //    anything of the seat remains; here the projection came back from a re-render.
        std::fs::create_dir_all(sc::render_path(dir.path(), "claude-code").parent().unwrap()).unwrap();
        std::fs::write(sc::render_path(dir.path(), "claude-code"), "stale projection").unwrap();
        {
            let mut s = state.lock().await;
            let value = run(&mut s).unwrap();
            assert_eq!(value["seat_config_removed"], false);
            assert!(value["projection_quarantined_to"].is_string(), "{value}");
            assert!(value["message"].as_str().unwrap().starts_with("No hestia-owned hook was registered"), "{value}");
            assert!(value["completes_intent"].is_null());
            assert_eq!(count(&s), 2);
        }

        // 3. Stopped after the hooks, before the record: an intent with nothing after it. Nothing
        //    is left to remove, but the retry is NOT refused as a no-op: it closes that intent.
        let dangling = {
            let s = state.lock().await;
            s.append_chain("agent_ungovern_intent", serde_json::json!({"agent": "claude-code", "reason": "died here"}))
                .unwrap()
                .hash
        };
        {
            let mut s = state.lock().await;
            let value = run(&mut s).unwrap();
            assert_eq!(value["completes_intent"], dangling.as_str());
            assert!(value["message"].as_str().unwrap().contains("completed an earlier attempt"), "{value}");
            let rows = s.chain_store.read_recent_by_types(None, &["agent_ungovern"], 1).unwrap();
            assert_eq!(rows[0].event_data["completes_intent"], dangling.as_str());
            // closed: the next call is the plain no-op again
            let error = run(&mut s).unwrap_err();
            assert!(error.1["error"].as_str().unwrap().contains("nothing to unwire"), "{error:?}");
        }

        // 4. Another member's dangling intent is not this member's to complete.
        {
            let mut s = state.lock().await;
            s.append_chain("agent_ungovern_intent", serde_json::json!({"agent": "kimi-code", "reason": "x"})).unwrap();
            let error = run(&mut s).unwrap_err();
            assert!(error.1["error"].as_str().unwrap().contains("nothing to unwire"), "{error:?}");
        }
    }

    #[tokio::test]
    async fn ungovern_recovery_is_not_hidden_by_other_members_activity() {
        let (_dir, state) = test_state().await;
        let plan = test_ungovern_plan();
        let dangling = {
            let s = state.lock().await;
            s.append_chain("agent_ungovern_intent", serde_json::json!({"agent": "claude-code", "reason": "died here"}))
                .unwrap()
                .hash
        };
        let mut s = state.lock().await;
        for n in 0..205 {
            s.append_chain("agent_ungovern_intent", serde_json::json!({"agent": format!("other-{n}"), "reason": "x"}))
                .unwrap();
        }
        let value = ungovern_ordered(&mut s, "claude-code", "finish the stopped run", &plan, |_, _| {
            Ok(crate::server::agents::UngovernOutcome { hooks_removed: 0, backup: None })
        })
        .unwrap();
        assert_eq!(value["completes_intent"], dangling.as_str());
    }

    #[tokio::test]
    async fn ungovern_with_an_unreadable_recovery_ledger_refuses_before_any_change() {
        let (dir, state) = test_state().await;
        let plan = test_ungovern_plan();
        let key = crate::storage::storage_key(dir.path(), "p").unwrap();
        let conn = rusqlite::Connection::open(dir.path().join("witness.db")).unwrap();
        conn.pragma_update(None, "key", hex::encode(key)).unwrap();
        conn.execute_batch("ALTER TABLE chain_entries RENAME TO unavailable_chain_entries").unwrap();
        drop(conn);
        let called = std::cell::Cell::new(false);
        let mut s = state.lock().await;
        let error = ungovern_ordered(&mut s, "claude-code", "retry", &plan, |_, _| {
            called.set(true);
            Ok(test_ungovern_outcome())
        })
        .unwrap_err();
        assert_eq!(error.0, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(error.1["error"].as_str().unwrap().contains("reading earlier ungovern attempts failed"), "{error:?}");
        assert!(!called.get(), "a recovery read failure must not become a fresh ungovern attempt");
    }

    #[tokio::test]
    async fn a_refused_ungovern_restores_authority_projection_and_prior_quarantine() {
        use super::super::seat_config as sc;
        let (dir, state) = test_state().await;
        let plan = test_ungovern_plan();
        let document = serde_json::to_vec(&sc::SeatConfig::default()).unwrap();
        {
            let mut s = state.lock().await;
            s.vault.put_document(sc::SEAT_CONFIG_NS, "claude-code", document.clone()).unwrap();
        }
        let projection = sc::render_path(dir.path(), "claude-code");
        std::fs::create_dir_all(projection.parent().unwrap()).unwrap();
        std::fs::write(&projection, "current projection").unwrap();
        let quarantine = projection.with_extension("env.unbacked");
        std::fs::write(&quarantine, "older quarantine").unwrap();

        let error = {
            let mut s = state.lock().await;
            ungovern_ordered(&mut s, "claude-code", "try to retire", &plan, |_, _| {
                Err(crate::server::agents::UngovernError::Refused("registrar refused".into()))
            })
            .unwrap_err()
        };
        assert_eq!(error.0, StatusCode::CONFLICT);
        assert!(error.1["rollback_errors"].as_array().unwrap().is_empty(), "{error:?}");
        let s = state.lock().await;
        assert_eq!(s.vault.get_document(sc::SEAT_CONFIG_NS, "claude-code").unwrap(), &document[..]);
        assert_eq!(std::fs::read_to_string(&projection).unwrap(), "current projection");
        assert_eq!(std::fs::read_to_string(&quarantine).unwrap(), "older quarantine");
        let failures = s
            .chain_store
            .read_recent_by_types(None, &["agent_ungovern_failed"], 1)
            .unwrap();
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].event_data["error"], "registrar refused");
    }

    #[tokio::test]
    async fn ungovern_unknown_registrar_result_keeps_intent_open_until_fresh_inventory() {
        use super::super::seat_config as sc;
        let (dir, state) = test_state().await;
        let operator_home = dir.path().join("unknown-home");
        let config = operator_home.join(".claude/settings.json");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        let target = operator_home.join(".claude/hooks/hestia/pre_tool_use.py");
        std::fs::write(&config, serde_json::to_string_pretty(&serde_json::json!({
            "hooks": {"PreToolUse": [{"matcher": "*", "hooks": [
                {"type": "command", "command": format!("python3 {}", target.display())},
                {"type": "command", "command": "node /elsewhere/foreign.js"},
            ]}]},
        })).unwrap()).unwrap();
        let registrar = operator_home.join("deploy/register-members.py");
        std::fs::create_dir_all(registrar.parent().unwrap()).unwrap();
        std::fs::write(&registrar, r#"
import json
import sys

home = sys.argv[sys.argv.index("--home") + 1]
path = home + "/.claude/settings.json"
with open(path, encoding="utf-8") as fh:
    doc = json.load(fh)
for groups in doc.get("hooks", {}).values():
    for group in groups:
        group["hooks"] = [h for h in group.get("hooks", [])
                          if "pre_tool_use.py" not in h.get("command", "")]
with open(path, "w", encoding="utf-8") as fh:
    json.dump(doc, fh)
print("response lost after the config commit")
"#).unwrap();
        let plan = crate::server::agents::UngovernPlan {
            member: "claude-code".into(),
            governance_id: "claude-code".into(),
            registrar: Some(registrar),
            owned_targets: vec![target.display().to_string()],
            unowned_targets: Vec::new(),
        };
        let document = serde_json::to_vec(&sc::SeatConfig::default()).unwrap();
        {
            let mut s = state.lock().await;
            s.vault.put_document(sc::SEAT_CONFIG_NS, "claude-code", document).unwrap();
        }
        let projection = sc::render_path(dir.path(), "claude-code");
        std::fs::create_dir_all(projection.parent().unwrap()).unwrap();
        std::fs::write(&projection, "current projection").unwrap();
        let quarantine = projection.with_extension("env.unbacked");

        let error = {
            let mut s = state.lock().await;
            ungovern_ordered(&mut s, "claude-code", "lose the registrar response", &plan, |plan, home| {
                crate::server::agents::ungovern_at(plan, home, &operator_home)
            })
            .unwrap_err()
        };
        assert_eq!(error.0, StatusCode::CONFLICT);
        assert_eq!(error.1["outcome"], "unknown");
        assert_eq!(error.1["recoverable"], true);
        assert_eq!(error.1["rollback_attempted"], false);
        assert_eq!(error.1["unknownOutcomeRecorded"], true);
        let first_intent = error.1["intentEntryHash"].as_str().unwrap().to_string();
        let current: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        let remaining = current["hooks"]["PreToolUse"][0]["hooks"].as_array().unwrap();
        assert_eq!(remaining.len(), 1, "the synthetic registrar really committed before losing its response");
        assert_eq!(remaining[0]["command"], "node /elsewhere/foreign.js");
        {
            let s = state.lock().await;
            assert!(s.vault.get_document(sc::SEAT_CONFIG_NS, "claude-code").is_none(),
                    "an unknown outcome must not restore authority over an uncertain config");
            assert_eq!(dangling_ungovern_intent(&s, "claude-code").unwrap().as_deref(), Some(first_intent.as_str()));
            let failures = s.chain_store.read_recent_by_types(None, &["agent_ungovern_failed"], 10).unwrap();
            assert!(failures.is_empty(), "an unknown outcome is not a proven refusal and closes no intent");
            let unknown = s.chain_store.read_recent_by_types(None, &["agent_ungovern_outcome_unknown"], 10).unwrap();
            assert_eq!(unknown.len(), 1);
            assert_eq!(unknown[0].event_data["terminal"], false);
        }
        assert!(!projection.exists());
        assert_eq!(std::fs::read_to_string(&quarantine).unwrap(), "current projection");

        let mut reconciled = plan;
        reconciled.owned_targets.clear();
        let value = {
            let mut s = state.lock().await;
            ungovern_ordered(&mut s, "claude-code", "finish after fresh inventory", &reconciled, |plan, home| {
                crate::server::agents::ungovern_at(plan, home, &operator_home)
            })
            .unwrap()
        };
        assert_eq!(value["completes_intent"], first_intent);
        assert_eq!(value["hooks_removed"], 0);
        let s = state.lock().await;
        assert!(dangling_ungovern_intent(&s, "claude-code").unwrap().is_none());
    }

    #[test]
    fn a_bootstrap_that_cannot_be_recorded_mints_nothing() {
        let dir = TempDir::new().unwrap();
        let vault = Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        let state = crate::server::build_state(vault, dir.path(), "p").unwrap();
        let _c = fail_appends_of(dir.path(), "operator_bootstrap");
        let mut s = state.blocking_lock();
        assert!(s.bootstrap_operator_if_genesis().is_err());
        assert!(!dir.path().join("operator.key").exists(), "a key was written for an unrecorded genesis");
        assert!(!s.vault.policy().operator_access_bootstrapped(), "the window closed without a record");
    }

    #[tokio::test]
    async fn a_credential_whose_issuance_cannot_be_recorded_is_not_released() {
        let (dir, state) = test_state().await;
        let issuer = web4_core::crypto::KeyPair::generate();
        state.lock().await.vault.upsert(VaultEntry::new(
            "ai_identity_secret", hex::encode(issuer.secret_key_bytes()))).unwrap();
        let holder = web4_core::crypto::KeyPair::generate();
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "127.0.0.1:7711".parse().unwrap());
        let base = issuer_base(&headers);
        let request = |nonce: &str| {
            web4_core::oid4vc::CredentialRequest {
                credential_configuration_id: "Web4Presence".into(),
                proof_jwt: web4_core::oid4vc::build_holder_proof(&holder, &base, nonce, chrono::Utc::now().timestamp()),
            }
        };
        // recordable: issued
        state.lock().await.vci_nonces.insert("n1".into());
        let r = vci_credential(State(state.clone()), headers.clone(), Json(request("n1"))).await.into_response();
        assert_eq!(r.status(), StatusCode::OK);
        assert!(body_json(r).await["credential"].is_string());
        // unrecordable: nothing released
        let _c = fail_appends_of(dir.path(), "credential_issued");
        state.lock().await.vci_nonces.insert("n2".into());
        let r = vci_credential(State(state.clone()), headers, Json(request("n2"))).await.into_response();
        assert_eq!(r.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let b = body_json(r).await;
        assert!(b.get("credential").is_none(), "a credential was released unrecorded: {b}");
    }
}

#[cfg(test)]
mod channel_route_tests {
    //! #1344: the operator's channel surface. A binding is witnessed by the hash of its address
    //! (never the address) and is not in force without its record; an answer is witnessed,
    //! once only, and frees the member's budget; and the routes sit behind the operator gate.
    use super::*;
    use crate::vault::Vault;
    use tempfile::TempDir;

    async fn test_state() -> (TempDir, SharedState) {
        let dir = TempDir::new().unwrap();
        let vault = Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        let state = crate::server::build_state(vault, dir.path(), "p").unwrap();
        (dir, state)
    }

    fn body() -> serde_json::Value {
        serde_json::json!({
            "member": "legion-being", "channel_id": "dp", "recipient_class": "operator",
            "adapter": "email", "address": "operator@example.invalid",
            "reason": "the being may write to dp",
        })
    }

    async fn set(state: &SharedState, b: serde_json::Value) -> axum::response::Response {
        channel_binding_set(State(state.clone()), None, Json(b)).await.into_response()
    }

    async fn answer(state: &SharedState, id: u64) -> axum::response::Response {
        channel_outbox_answer(State(state.clone()), None, Path(id)).await.into_response()
    }

    fn fail_on(dir: &TempDir, event: &str) -> rusqlite::Connection {
        let key = crate::storage::storage_key(dir.path(), "p").unwrap();
        let conn = rusqlite::Connection::open(dir.path().join("witness.db")).unwrap();
        conn.pragma_update(None, "key", hex::encode(key)).unwrap();
        conn.execute_batch(&format!(
            "CREATE TRIGGER fail_one BEFORE INSERT ON chain_entries WHEN NEW.event_type = '{event}' \
             BEGIN SELECT RAISE(FAIL, 'injected witness failure'); END;"
        ))
        .unwrap();
        conn
    }

    async fn outbox_row(state: &SharedState, n: u64) -> u64 {
        let s = state.lock().await;
        let lct = s.member_lct("legion-being").unwrap();
        s.inbox_store
            .channel_outbox_insert(&crate::storage::inbox::NewChannelOutbox {
                member: "legion-being", member_lct: &lct, channel_id: "dp", recipient_class: "operator",
                binding_version: 1, content: "m", content_sha256: "0", created: n, would_deny: false,
                chain_hash: "h",
            })
            .unwrap()
    }

    #[tokio::test]
    async fn an_incomplete_binding_is_refused_and_writes_nothing() {
        let (_dir, state) = test_state().await;
        for k in ["member", "channel_id", "recipient_class", "address", "reason"] {
            let mut b = body();
            b[k] = serde_json::json!("");
            assert_eq!(set(&state, b).await.status(), StatusCode::BAD_REQUEST, "{k}");
        }
        let mut b = body();
        b["channel_id"] = serde_json::json!("dp/../x");
        assert_eq!(set(&state, b).await.status(), StatusCode::BAD_REQUEST);
        let s = state.lock().await;
        assert!(s.channel_bindings.bindings.is_empty());
        assert!(!s.recent_chain(20).iter().any(|e| e.event_type.starts_with("channel_")));
    }

    #[tokio::test]
    async fn a_binding_is_witnessed_by_its_address_hash_and_survives_restart() {
        let (dir, state) = test_state().await;
        assert_eq!(set(&state, body()).await.status(), StatusCode::OK);
        {
            let s = state.lock().await;
            let row = s.recent_chain(20).into_iter().find(|e| e.event_type == "channel_binding_set").unwrap();
            assert_eq!(row.event_data["address_sha256"].as_str().unwrap().len(), 64);
            assert!(!row.event_data.to_string().contains("example.invalid"), "no address on the chain");
        }
        drop(state);
        let vault = Vault::open(dir.path().join("v.enc"), "p".into()).unwrap();
        let state = crate::server::build_state(vault, dir.path(), "p").unwrap();
        let s = state.lock().await;
        let b = s.channel_bindings.get("legion-being", "dp").expect("restart must reload the binding");
        assert_eq!((b.target(), b.version), ("dp:operator".to_string(), 1));
    }

    #[tokio::test]
    async fn an_unwitnessed_binding_is_rolled_back() {
        let (dir, state) = test_state().await;
        let conn = fail_on(&dir, "channel_binding_set");
        assert_eq!(set(&state, body()).await.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(state.lock().await.channel_bindings.get("legion-being", "dp").is_none(),
                "not in force without its record");
        conn.execute_batch("DROP TRIGGER fail_one").unwrap();
        assert_eq!(set(&state, body()).await.status(), StatusCode::OK, "the identical retry lands");
    }

    #[tokio::test]
    async fn an_answer_is_witnessed_once_and_frees_the_budget() {
        let (_dir, state) = test_state().await;
        let id = outbox_row(&state, 100).await;
        let lct = state.lock().await.member_lct("legion-being").unwrap();
        assert_eq!(state.lock().await.inbox_store.channel_unanswered(&lct, "dp", 0).unwrap().len(), 1);
        assert_eq!(answer(&state, id + 99).await.status(), StatusCode::NOT_FOUND);
        assert_eq!(answer(&state, id).await.status(), StatusCode::OK);
        assert_eq!(answer(&state, id).await.status(), StatusCode::CONFLICT, "answered once, never moved");
        let s = state.lock().await;
        assert!(s.inbox_store.channel_unanswered(&lct, "dp", 0).unwrap().is_empty());
        let rows: Vec<_> = s.recent_chain(20).into_iter().filter(|e| e.event_type == "channel_answer").collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].event_data["outbox_id"], id);
    }

    #[tokio::test]
    async fn an_unwitnessed_answer_is_not_recorded() {
        let (dir, state) = test_state().await;
        let id = outbox_row(&state, 100).await;
        let _conn = fail_on(&dir, "channel_answer");
        assert_eq!(answer(&state, id).await.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let s = state.lock().await;
        assert!(s.inbox_store.channel_outbox_get(id).unwrap().unwrap().answered_at.is_none());
    }

    /// The routes are on the operator-gated router: no session, no answer and no outbox.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_channel_routes_refuse_a_request_without_an_operator_session() {
        std::env::remove_var("HESTIA_OPERATOR_DEV_TOKEN");
        let (_dir, state) = test_state().await;
        let id = outbox_row(&state, 100).await;
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let bind = format!("127.0.0.1:{port}");
        let served = state.clone();
        let _server = tokio::spawn(async move {
            let _ = super::serve_with_callback(served, &bind, None).await;
        });
        let base = format!("http://127.0.0.1:{port}");
        let client = reqwest::Client::new();
        let mut up = false;
        for _ in 0..600 {
            if client.get(format!("{base}/api/channel/outbox")).send().await.is_ok() {
                up = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(up, "the test server never came up on {base}");
        for (method, path) in [("GET", "/api/channel/outbox".to_string()), ("GET", "/api/channel/binding".to_string()),
                               ("POST", "/api/channel/binding".to_string()),
                               ("POST", format!("/api/channel/outbox/{id}/answer"))] {
            let req = if method == "GET" { client.get(format!("{base}{path}")) }
                      else { client.post(format!("{base}{path}")).json(&body()) };
            let st = req.send().await.unwrap().status();
            assert!(st == StatusCode::UNAUTHORIZED || st == StatusCode::FORBIDDEN, "{method} {path}: {st}");
        }
        let s = state.lock().await;
        assert!(s.inbox_store.channel_outbox_get(id).unwrap().unwrap().answered_at.is_none());
        assert!(s.channel_bindings.bindings.is_empty());
    }
}
