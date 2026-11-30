//! Dashboard hub tab — daemon-side client for a Web4 hub (join + discuss).
//!
//! The dashboard card drives these `/api/hub/*` endpoints; the DAEMON does the
//! network calls and the signing, with hestia's own member identity from the
//! vault (`ai_identity_*` — the SAME identity `hestia hub join` / `profile push`
//! use, so the CLI and the dashboard are one member, not two). Browser-side
//! there is no key material and no cross-origin call: the tab works against a
//! hub behind any tunnel (trycloudflare, tailscale funnel) without CORS.
//!
//! Routes ride the operator surface (bearer session), so every act here is
//! operator-driven: reads are cheap, and the consequential acts (join, topic,
//! post — outward messages on behalf of this hestia's identity) happen only for
//! a signed-in operator. The acts themselves are witnessed by the HUB's
//! hash-chained ledger (each response carries the entry index/hash), which is
//! the record of consequence for these remote acts.
//!
//! The hub address comes from the operator-editable vault list; `HESTIA_HUB_URL`
//! overrides it. Missing or invalid configuration never falls back to an implicit origin.

use axum::{extract::State, response::IntoResponse, Json};
use serde::Deserialize;
use uuid::Uuid;

use crate::hub::{
    ensure_member_identity, read_member_identity, HubClient, JoinOutcome, SignedEnvelope,
    WithdrawOutcome,
};
use crate::server::state::SharedState;
use crate::vault::{Vault, VaultEntry};

/// The vault key under which the known-hub list is stored (config-in-vault:
/// PRD_CONFIG_IN_VAULT). The list is not a secret, but the vault is hestia's
/// persistent, encrypted-at-rest config store, so a hub address the daemon will
/// talk to on the operator's behalf lives there and survives restart.
const HUB_URLS_VAULT_KEY: &str = "hub_urls";

/// Network budget per upstream call. The tunnel adds latency; a dead tunnel
/// must fail the card, not hang the daemon worker.
const NET_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(12);

/// One entry in the operator-editable known-hub list.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct HubUrlEntry {
    /// Normalised absolute URL (scheme + host, no trailing slash).
    pub url: String,
    /// Optional operator label ("demo tunnel", "fly prod", …).
    #[serde(default)]
    pub label: Option<String>,
    /// When it was added (RFC3339). Diagnostic only.
    #[serde(default)]
    pub added_at: Option<String>,
}

/// The persisted known-hub list plus which one is active.
///
/// Editable at runtime through `/api/hub/urls*` — the whole point is to point
/// the daemon at a different hub **without a rebuild or a relaunch**. Persisted
/// as JSON in the vault under [`HUB_URLS_VAULT_KEY`].
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct HubUrls {
    /// The URL the daemon uses (unless the env override is set). Must be one of
    /// `entries`, or `None` (then resolution falls to the first entry).
    #[serde(default)]
    pub active: Option<String>,
    #[serde(default)]
    pub entries: Vec<HubUrlEntry>,
}

/// Where the currently-resolved hub URL came from — surfaced to the UI so an
/// operator can see *why* the daemon is talking to a given hub, not just which.
#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HubUrlSource {
    /// `HESTIA_HUB_URL` env override — wins over everything, unchanged behaviour.
    Env,
    /// The `active` selection in the vault list.
    Active,
    /// No active set: the first entry in the list.
    FirstEntry,
    /// No valid origin is configured. No outbound request is made.
    Unconfigured,
    /// The stored or env-supplied origin is invalid. No outbound request is made.
    ConfigInvalid,
}

/// Normalise a URL for storage/compare: trim, strip a trailing slash. Returns
/// `None` for anything that is not an http(s) URL — the list must never hold a
/// value the client cannot dial.
fn normalise_hub_url(raw: &str) -> Option<String> {
    let url = reqwest::Url::parse(raw.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return None;
    }
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    Some(url.to_string().trim_end_matches('/').to_string())
}

impl HubUrls {
    fn validate(&self) -> Result<(), HubUrlSource> {
        let entries_valid = self.entries.iter().all(|entry| {
            normalise_hub_url(&entry.url).as_deref() == Some(entry.url.as_str())
        });
        let active_valid = self.active.as_ref().map_or(true, |active| {
            normalise_hub_url(active).as_deref() == Some(active.as_str())
        });
        if entries_valid && active_valid {
            Ok(())
        } else {
            Err(HubUrlSource::ConfigInvalid)
        }
    }

    /// Load the list, preserving corrupt configuration as a non-dialing state
    /// rather than silently converting it into an approved outbound origin.
    fn load(vault: &Vault) -> Result<Self, HubUrlSource> {
        match vault.get(HUB_URLS_VAULT_KEY) {
            Some(entry) => {
                let list = serde_json::from_str::<HubUrls>(&entry.secret)
                    .map_err(|_| HubUrlSource::ConfigInvalid)?;
                list.validate()?;
                Ok(list)
            }
            None => Ok(Self::default()),
        }
    }

    /// Persist (upsert — create or replace). Auto-saves the encrypted vault.
    fn store(&self, vault: &mut Vault) -> anyhow::Result<()> {
        self.validate().map_err(|_| anyhow::anyhow!("refusing to store an invalid hub list"))?;
        let json = serde_json::to_string(self)?;
        vault.upsert(
            VaultEntry::new(HUB_URLS_VAULT_KEY, json).with_tags(vec!["config".into(), "hub".into()]),
        )?;
        Ok(())
    }

    fn contains(&self, url: &str) -> bool {
        self.entries.iter().any(|e| e.url == url)
    }
}

fn env_hub_url() -> Option<(Option<String>, HubUrlSource)> {
    std::env::var("HESTIA_HUB_URL").ok().map(|raw| {
        match normalise_hub_url(&raw) {
            Some(url) => (Some(url), HubUrlSource::Env),
            None => (None, HubUrlSource::ConfigInvalid),
        }
    })
}

/// Resolve the hub URL the daemon should use right now, and say where it came
/// from. Precedence: env override → vault active → first vault entry. Missing or
/// corrupt configuration never becomes an implicit outbound origin.
fn resolve_hub_url(vault: &Vault) -> (Option<String>, HubUrlSource) {
    if let Some(resolved) = env_hub_url() {
        return resolved;
    }
    match HubUrls::load(vault) {
        Ok(list) => resolve_from_list(&list),
        Err(source) => (None, source),
    }
}

fn resolve_with_env(list: &HubUrls) -> (Option<String>, HubUrlSource) {
    env_hub_url().unwrap_or_else(|| resolve_from_list(list))
}

/// The env-independent half of resolution: active → first entry → non-dialing
/// unconfigured state. Split out so precedence is testable without process-global env.
fn resolve_from_list(list: &HubUrls) -> (Option<String>, HubUrlSource) {
    if list.validate().is_err() {
        return (None, HubUrlSource::ConfigInvalid);
    }
    if let Some(active) = list.active.as_ref().filter(|a| list.contains(a)) {
        return (Some(active.clone()), HubUrlSource::Active);
    }
    if let Some(first) = list.entries.first() {
        return (Some(first.url.clone()), HubUrlSource::FirstEntry);
    }
    (None, HubUrlSource::Unconfigured)
}

/// The refusal for a non-dialing configuration, naming WHAT is wrong and the
/// operator step that clears it. The dashboard and the `/api/hub/urls*` routes
/// refuse to edit a corrupt stored list (they would have to guess at it), so the
/// body must name the break-glass path rather than leave the operator stuck.
fn config_error(source: HubUrlSource, vault: &Vault) -> axum::response::Response {
    let state = match source {
        HubUrlSource::ConfigInvalid => "config_invalid",
        HubUrlSource::Unconfigured => "unconfigured",
        _ => "unavailable",
    };
    let mut recovery: Vec<String> = Vec::new();
    if matches!(source, HubUrlSource::ConfigInvalid) {
        if matches!(env_hub_url(), Some((None, _))) {
            recovery.push(
                "HESTIA_HUB_URL is set but is not a dialable http(s) origin: unset it or set it \
                 to one, then restart the daemon."
                    .into(),
            );
        }
        if HubUrls::load(vault).is_err() {
            recovery.push(format!(
                "The stored hub list (vault entry '{HUB_URLS_VAULT_KEY}') is unparseable or holds \
                 an invalid URL, and it cannot be edited from the dashboard or /api/hub/urls. \
                 Stop the daemon, run `hestia vault remove {HUB_URLS_VAULT_KEY}`, restart it, \
                 then re-add hubs (Hub tab or POST /api/hub/urls)."
            ));
        }
    }
    if recovery.is_empty() {
        recovery.push("Add a hub (Hub tab or POST /api/hub/urls).".into());
    }
    (
        axum::http::StatusCode::FAILED_DEPENDENCY,
        Json(serde_json::json!({
            "error": format!(
                "hub configuration is {state}; no outbound request was made. {}",
                recovery.join(" ")
            ),
            "source": state,
            "recovery": recovery,
        })),
    )
        .into_response()
}

/// Discovery may advertise a relative REST path (e.g. "/v1"); make it absolute,
/// but never let discovery choose a different origin than the operator selected.
fn abs_rest(base: &str, rest: &str) -> Result<String, String> {
    crate::hub::absolute_rest_endpoint(base, rest).map_err(|e| e.to_string())
}

fn err_json(status: axum::http::StatusCode, msg: String) -> axum::response::Response {
    (status, Json(serde_json::json!({ "error": msg }))).into_response()
}

async fn discover_with_timeout(
    url: &str,
) -> anyhow::Result<crate::hub::HubInfo> {
    let client = HubClient::new();
    tokio::time::timeout(NET_TIMEOUT, client.discover(url))
        .await
        .map_err(|_| anyhow::anyhow!("hub discovery timed out after {:?}", NET_TIMEOUT))?
}

fn hub_urls_match(left: &str, right: &str) -> bool {
    match (normalise_hub_url(left), normalise_hub_url(right)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

fn membership_row(entry: &HubUrlEntry, active: bool) -> serde_json::Value {
    serde_json::json!({
        "url": entry.url,
        "label": entry.label,
        "active": active,
        "reachable": false,
        "hub_lct_id": serde_json::Value::Null,
        "hub_name": serde_json::Value::Null,
        // `null` means UNASKED/UNKNOWN, never "no". Only an answered probe sets a bool.
        "enrolled": serde_json::Value::Null,
    })
}

/// What a 404 from `…/members/{lct}/pubkey` says about enrollment. `Ok(())` is the ONE answer
/// that means "not enrolled": the hub's own body for a member with no pinned key. Everything
/// else is "not determined", with the reason for the row's `probe_error`.
///
/// A 404 is not a membership fact by itself (NOVA's hold on #1700). The same route answers 404
/// for a mismatched hub id; a proxy or a wrong REST root answers 404 with a body that is not the
/// hub's; and a body cut or failed read may have lost the phrase that tells these apart. Before
/// this, each of those read as `enrolled: false`.
fn classify_pubkey_404(body: &str) -> Result<(), &'static str> {
    if body.contains(crate::hub::HUB_ERROR_BODY_READ_FAILED) {
        return Err("the hub's 404 body read failed before clean EOF — enrollment not determined");
    }
    if body.ends_with(crate::hub::HUB_ERROR_BODY_TRUNCATED) {
        return Err("the hub's 404 body exceeded the read cap — enrollment not determined");
    }
    let error = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string));
    let Some(error) = error else {
        return Err("a 404 that is not the hub's error shape — enrollment not determined");
    };
    if error.contains("does not match this hub") {
        return Err("hub id mismatch — enrollment not determined");
    }
    if error.contains("has no pinned pubkey") {
        return Ok(());
    }
    Err("an unrecognised 404 from the hub — enrollment not determined")
}

/// How many hubs are probed at once. A long configured list must not open one connection (and
/// one task) per entry in the same instant.
const MEMBERSHIP_PROBE_CONCURRENCY: usize = 8;

/// One hub's probe under an overall bound that covers discovery AND the pubkey read. When the
/// bound passes, the probe is dropped (its requests are cancelled) and the row says so:
/// `enrolled` stays null.
async fn bounded_probe(
    entry: HubUrlEntry,
    active: bool,
    me: Option<Uuid>,
    http: reqwest::Client,
    bound: std::time::Duration,
) -> Result<serde_json::Value, String> {
    let mut fallback = membership_row(&entry, active);
    match tokio::time::timeout(bound, probe_membership(entry, active, me, http)).await {
        Ok(result) => result,
        Err(_) => {
            fallback["probe_error"] = serde_json::json!("membership probe timed out");
            Ok(fallback)
        }
    }
}

async fn probe_membership(
    entry: HubUrlEntry,
    active: bool,
    me: Option<Uuid>,
    http: reqwest::Client,
) -> Result<serde_json::Value, String> {
    let mut row = membership_row(&entry, active);
    if let Ok(info) = discover_with_timeout(&entry.url).await {
        row["reachable"] = serde_json::json!(true);
        row["hub_lct_id"] = serde_json::json!(info.hub_lct_id);
        if let Some(h) = info.hubs.first() {
            row["hub_name"] = serde_json::json!(h.name);
        }
        if let Some(me) = me {
            let rest = abs_rest(&entry.url, &info.endpoints.rest)?;
            let probe = format!(
                "{}/hubs/{}/members/{}/pubkey",
                rest.trim_end_matches('/'),
                info.hub_lct_id, me
            );
            match tokio::time::timeout(NET_TIMEOUT, http.get(&probe).send()).await {
                Ok(Ok(resp)) => {
                    let status = resp.status();
                    if status.is_success() {
                        row["enrolled"] = serde_json::json!(true);
                    } else if status.as_u16() == 404 {
                        let body = crate::hub::bounded_error_text(resp).await;
                        match classify_pubkey_404(&body) {
                            Ok(()) => row["enrolled"] = serde_json::json!(false),
                            Err(why) => row["probe_error"] = serde_json::json!(why),
                        }
                    } else {
                        row["probe_error"] = serde_json::json!(format!("probe HTTP {status}"));
                    }
                }
                Ok(Err(e)) => row["probe_error"] = serde_json::json!(format!("probe failed: {e}")),
                Err(_) => row["probe_error"] = serde_json::json!("probe timed out"),
            }
        } else {
            row["probe_error"] = serde_json::json!(
                "this node has no member identity yet — apply to create one");
        }
    }
    Ok(row)
}

fn spawn_probe_task(
    tasks: &mut tokio::task::JoinSet<(usize, Result<serde_json::Value, String>)>,
    index: usize,
    entry: HubUrlEntry,
    active: Option<&str>,
    me: Option<Uuid>,
    http: reqwest::Client,
) {
    let is_active = active.is_some_and(|active| hub_urls_match(&entry.url, active));
    tasks.spawn(async move {
        (index, bounded_probe(entry, is_active, me, http, NET_TIMEOUT.saturating_mul(2)).await)
    });
}

/// GET /api/hub/memberships — every known hub, with whether this node is ACTUALLY
/// ENROLLED in it, asked of the hub rather than inferred locally (recut of #787).
///
/// Holding a member identity in the vault says only that this node has *an* identity; it
/// says nothing about whether any particular hub admitted it. So enrollment is probed:
/// `GET /v1/hubs/{hub}/members/{me}/pubkey` answers 200 when the hub has this LCT pinned and
/// 404 when it does not. Only those two answers set `enrolled`. Anything else leaves it
/// `null` with a `probe_error`: a 500, or the same route's 404 for a mismatched hub id, says
/// nothing about membership and must not render as "not a member".
///
/// Known limits of the probe, stated rather than hidden (hub-side `get_member_pubkey` reads
/// `member_pubkeys` only): a council holder or a member admitted without a key reads `false`,
/// and an application still awaiting the Sovereign reads `false` until admitted.
///
/// Read-only; every network step is bounded by `NET_TIMEOUT`. An unreachable hub reports
/// `reachable: false` and `enrolled: null` — "we could not ask" is never "you are not in it".
pub async fn hub_memberships(State(state): State<SharedState>) -> impl IntoResponse {
    let (entries, active, active_source, me) = {
        let s = state.lock().await;
        let list = match HubUrls::load(&s.vault) {
            Ok(list) => list,
            Err(source) => return config_error(source, &s.vault),
        };
        let me = read_member_identity(&s.vault).map(|(lct, _)| lct);
        // The EFFECTIVE target (an env override wins), not just the stored selection, so the
        // `active` marker names the hub `join` would actually reach.
        let (active, source) = resolve_hub_url(&s.vault);
        if active.is_none()
            && (!list.entries.is_empty() || matches!(source, HubUrlSource::ConfigInvalid))
        {
            return config_error(source, &s.vault);
        }
        (list.entries, active, source, me)
    };

    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default();
    // At most MEMBERSHIP_PROBE_CONCURRENCY tasks exist at once. Each has one overall bound
    // covering both network steps, and dropping the JoinSet on an early error or client
    // disconnect aborts every in-flight and queued probe rather than detaching them.
    let mut tasks = tokio::task::JoinSet::new();
    let mut pending = entries.into_iter().enumerate();
    for next in pending.by_ref().take(MEMBERSHIP_PROBE_CONCURRENCY) {
        spawn_probe_task(&mut tasks, next.0, next.1, active.as_deref(), me, http.clone());
    }
    let mut rows = Vec::new();
    while let Some(joined) = tasks.join_next().await {
        let (index, result) = match joined {
            Ok(result) => result,
            Err(error) => {
                return err_json(
                    axum::http::StatusCode::BAD_GATEWAY,
                    format!("membership probe task failed: {error}"),
                )
            }
        };
        match result {
            Ok(row) => rows.push((index, row)),
            Err(error) => return err_json(axum::http::StatusCode::BAD_GATEWAY, error),
        }
        if let Some(next) = pending.next() {
            spawn_probe_task(&mut tasks, next.0, next.1, active.as_deref(), me, http.clone());
        }
    }
    rows.sort_by_key(|(index, _)| *index);
    let out: Vec<_> = rows.into_iter().map(|(_, row)| row).collect();

    Json(serde_json::json!({
        "member_lct": me.map(|m| m.to_string()),
        // Where the active hub comes from. `env` (HESTIA_HUB_URL) wins over the stored
        // selection, so retargeting a row cannot change where `join` goes: the UI must not
        // offer apply on any other row then, or "apply to B" would join A.
        "active_source": active_source,
        "hubs": out,
        // Capabilities this build actually has, so the UI renders honest controls.
        "supported": {
            "apply": true,
            "remove_from_list": true,
            // Member-initiated exit exists hub-side since web4#804 (R8.2).
            "withdraw": true,
            // Discovery today is "paste a URL"; there is no registry to search.
            "discover": false
        }
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct WithdrawReq {
    /// The hub to leave, by its URL in the known list. Explicit, never "the active hub":
    /// ending a membership must not depend on which hub happens to be selected.
    pub url: String,
    #[serde(default)]
    pub reason: Option<String>,
}

/// POST /api/hub/withdraw — end THIS node's membership of one hub (web4#804, R8.2).
///
/// Signs `member_withdraw` with the member keypair the hub pinned at admission. Never
/// provisions an identity: with none, there is nothing to withdraw. The hub cannot decline
/// an exit, so the answers are `withdrawn` (with the witnessed entry and any roles vacated),
/// `not_a_member` (already gone — perhaps removed by an operator), or an error. The URL stays
/// in the local list; forgetting it is a separate, local act.
pub async fn hub_withdraw(
    State(state): State<SharedState>,
    Json(req): Json<WithdrawReq>,
) -> impl IntoResponse {
    let (url, ident) = {
        let s = state.lock().await;
        let Some(url) = normalise_hub_url(&req.url) else {
            return err_json(axum::http::StatusCode::BAD_REQUEST, format!("not an http(s) URL: {}", req.url));
        };
        let list = match HubUrls::load(&s.vault) {
            Ok(list) => list,
            Err(source) => return config_error(source, &s.vault),
        };
        if !list.contains(&url) {
            return err_json(axum::http::StatusCode::NOT_FOUND,
                format!("not in the known hub list: {url}"));
        }
        (url, read_member_identity(&s.vault))
    };
    let Some((member_lct, keypair)) = ident else {
        return err_json(axum::http::StatusCode::CONFLICT,
            "this node has no member identity, so it is a member of no hub".into());
    };
    let reason = req.reason.map(|r| r.trim().to_string()).filter(|r| !r.is_empty());

    let info = match discover_with_timeout(&url).await {
        Ok(i) => i,
        Err(e) => return err_json(axum::http::StatusCode::BAD_GATEWAY, e.to_string()),
    };
    let rest = match abs_rest(&url, &info.endpoints.rest) {
        Ok(rest) => rest,
        Err(error) => return err_json(axum::http::StatusCode::BAD_GATEWAY, error),
    };
    let client = HubClient::new();
    match tokio::time::timeout(
        NET_TIMEOUT,
        client.withdraw(&rest, info.hub_lct_id, member_lct, &keypair, reason),
    )
    .await
    {
        Err(_) => err_json(axum::http::StatusCode::GATEWAY_TIMEOUT, "withdraw timed out".into()),
        Ok(Err(e)) => err_json(axum::http::StatusCode::BAD_GATEWAY, e.to_string()),
        Ok(Ok(WithdrawOutcome::Withdrawn(detail))) => Json(serde_json::json!({
            "status": "withdrawn", "url": url, "member_lct": member_lct, "detail": detail,
        }))
        .into_response(),
        Ok(Ok(WithdrawOutcome::NotAMember(msg))) => Json(serde_json::json!({
            "status": "not_a_member", "url": url, "member_lct": member_lct, "detail": msg,
        }))
        .into_response(),
    }
}

/// GET /api/hub/status — hub reachability + our identity state. Read-only.
///
/// When the hub is reachable AND a member identity exists in the vault, this
/// also asks the hub for the pinned pubkey of OUR member LCT and compares it
/// to the local key. That answer is the hub's, not ours: `member` means the
/// hub has admitted and pinned exactly the key this vault holds; a pin that
/// exists but differs is reported as its own state rather than flattened into
/// either yes or no, because "the hub knows a different key for you" is the
/// one answer an operator must never mistake for membership.
pub async fn hub_status(State(state): State<SharedState>) -> impl IntoResponse {
    let (url, url_source, identity) = {
        let s = state.lock().await;
        let (url, src) = match resolve_hub_url(&s.vault) {
            (Some(url), source) => (url, source),
            (_, source) => return config_error(source, &s.vault),
        };
        let identity =
            read_member_identity(&s.vault).map(|(lct, kp)| (lct, kp.verifying_key().to_hex()));
        (url, src, identity)
    };
    let _ = url_source; // (reachability payload already carries `url`; source is on /api/hub/urls)
    let (member_lct, member_pubkey) = match &identity {
        Some((l, p)) => (Some(l.to_string()), Some(p.clone())),
        None => (None, None),
    };

    match discover_with_timeout(&url).await {
        Ok(info) => {
            let membership = match &identity {
                None => serde_json::json!({ "state": "no_identity" }),
                Some((lct, local_pub)) => {
                    let hub_id = info.hubs.first().map(|h| h.id).unwrap_or(info.hub_lct_id);
                    let rest = match abs_rest(&url, &info.endpoints.rest) {
        Ok(rest) => rest,
        Err(error) => return err_json(axum::http::StatusCode::BAD_GATEWAY, error),
    };
                    let client = HubClient::new();
                    match tokio::time::timeout(
                        NET_TIMEOUT,
                        client.resolve_member_pubkey(&rest, hub_id, *lct),
                    )
                    .await
                    {
                        Err(_) => serde_json::json!({
                            "state": "unknown",
                            "detail": "membership check timed out",
                        }),
                        Ok(Err(e)) => {
                            let msg = e.to_string();
                            if msg.contains("HTTP 404") {
                                serde_json::json!({ "state": "not_member" })
                            } else {
                                serde_json::json!({ "state": "unknown", "detail": msg })
                            }
                        }
                        Ok(Ok(pinned)) => {
                            let pinned_hex = hex::encode(pinned.to_bytes());
                            if pinned_hex.eq_ignore_ascii_case(local_pub) {
                                serde_json::json!({ "state": "member", "pinned": true })
                            } else {
                                serde_json::json!({
                                    "state": "pinned_key_mismatch",
                                    "hub_pinned_pubkey": pinned_hex,
                                })
                            }
                        }
                    }
                }
            };
            Json(serde_json::json!({
                "url": url,
                "reachable": true,
                "hub_lct_id": info.hub_lct_id,
                "hubs": info.hubs,
                "member_lct": member_lct,
                "member_pubkey": member_pubkey,
                "membership": membership,
            }))
            .into_response()
        }
        Err(e) => Json(serde_json::json!({
            "url": url,
            "reachable": false,
            "error": e.to_string(),
            "member_lct": member_lct,
            "member_pubkey": member_pubkey,
        }))
        .into_response(),
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Known-hub list — view / add / remove / select, all at runtime, no rebuild.
// ─────────────────────────────────────────────────────────────────────────

/// Build the `/api/hub/urls` response body: the list, the active selection, and
/// the URL that would actually be dialed right now plus WHERE it resolved from
/// (so the UI can show `env`-override precedence honestly rather than implying
/// the list is in control when it is not).
fn hub_urls_response(vault: &Vault) -> serde_json::Value {
    let list = HubUrls::load(vault).unwrap_or_default();
    let (stored_resolved, stored_source) = resolve_from_list(&list);
    let (resolved, source) = resolve_hub_url(vault);
    serde_json::json!({
        "active": list.active,
        "entries": list.entries,
        "resolved": resolved,
        "source": source,
        "stored_active": list.active,
        "stored_resolved": stored_resolved,
        "stored_source": stored_source,
        "effective_active": resolved,
        "effective_source": source,
        // A truthful UI note: while the env override is set it wins over any
        // selection here, so editing the list will not change the dialed hub.
        "env_override_active": matches!(source, HubUrlSource::Env),
    })
}

/// GET /api/hub/urls — view the known-hub list, the active pick, and what
/// resolves right now.
pub async fn hub_urls_list(State(state): State<SharedState>) -> impl IntoResponse {
    let s = state.lock().await;
    Json(hub_urls_response(&s.vault)).into_response()
}

#[derive(Deserialize)]
pub struct HubUrlAddReq {
    pub url: String,
    #[serde(default)]
    pub label: Option<String>,
    /// Make this the active hub in the same call (default: activate iff it is
    /// the only entry, so a first add is usable immediately).
    #[serde(default)]
    pub activate: Option<bool>,
}

fn hub_mutation_failure_response(
    s: &mut crate::server::state::ServerState,
    mut record: serde_json::Value,
    intent: crate::storage::chain::ChainEntry,
    stage: &str,
    error: anyhow::Error,
    restore: anyhow::Result<()>,
) -> axum::response::Response {
    let restore_error = restore.as_ref().err().map(ToString::to_string);
    let restore_state = if restore.is_ok() { "restored" } else { "indeterminate" };
    record["intent"] = serde_json::json!(intent.hash);
    record["success"] = serde_json::json!(false);
    record["stage"] = serde_json::json!(stage);
    record["outcome"] = serde_json::json!(format!("{stage}_failed"));
    record["error"] = serde_json::json!(error.to_string());
    record["restore_success"] = serde_json::json!(restore.is_ok());
    record["restore_state"] = serde_json::json!(restore_state);
    record["restore_error"] = serde_json::json!(restore_error);
    let (outcome_hash, outcome_record_error) = match s.append_chain("hub_url_mutation_outcome", record.clone()) {
        Ok(entry) => (Some(entry.hash), None),
        Err(error) => (None, Some(error.to_string())),
    };
    record["outcomeEntryHash"] = serde_json::json!(outcome_hash);
    record["outcome_record_error"] = serde_json::json!(outcome_record_error);
    (
        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        Json(record),
    )
        .into_response()
}

fn commit_hub_mutation(
    s: &mut crate::server::state::ServerState,
    list: &HubUrls,
    previous: &HubUrls,
    operation: &str,
    url: &str,
    gate: &Option<axum::Extension<super::operator_auth::GateWitness>>,
) -> Result<crate::storage::chain::ChainEntry, axum::response::Response> {
    commit_hub_mutation_with_store(s, list, previous, operation, url, gate, HubUrls::store)
}

fn commit_hub_mutation_with_store(
    s: &mut crate::server::state::ServerState,
    list: &HubUrls,
    previous: &HubUrls,
    operation: &str,
    url: &str,
    gate: &Option<axum::Extension<super::operator_auth::GateWitness>>,
    mut store: impl FnMut(&HubUrls, &mut Vault) -> anyhow::Result<()>,
) -> Result<crate::storage::chain::ChainEntry, axum::response::Response> {
    let (previous_active, previous_active_source) = resolve_with_env(previous);
    let (new_active, new_active_source) = resolve_with_env(list);
    let (previous_stored_resolved, previous_stored_source) = resolve_from_list(previous);
    let (new_stored_resolved, new_stored_source) = resolve_from_list(list);
    let record = serde_json::json!({
        "operation": operation,
        "url": url,
        "previous_active": previous_active,
        "previous_active_source": previous_active_source,
        "new_active": new_active,
        "new_active_source": new_active_source,
        "previous_stored_active": previous.active,
        "previous_stored_resolved": previous_stored_resolved,
        "previous_stored_source": previous_stored_source,
        "new_stored_active": list.active,
        "new_stored_resolved": new_stored_resolved,
        "new_stored_source": new_stored_source,
        "previous_effective_active": previous_active,
        "previous_effective_source": previous_active_source,
        "new_effective_active": new_active,
        "new_effective_source": new_active_source,
    });
    let record = match gate {
        Some(axum::Extension(witness)) => witness.stamp(record),
        None => record,
    };
    let intent = match s.append_chain("hub_url_mutation_intent", record.clone()) {
        Ok(entry) => entry,
        Err(error) => {
            return Err(err_json(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                format!("hub mutation intent was not recorded ({error}); configuration unchanged"),
            ));
        }
    };

    if let Err(error) = store(list, &mut s.vault) {
        let restore = store(previous, &mut s.vault);
        return Err(hub_mutation_failure_response(
            s,
            record,
            intent,
            "save",
            error,
            restore,
        ));
    }
    let mut success = record;
    success["intent"] = serde_json::json!(intent.hash);
    success["success"] = serde_json::json!(true);
    match s.append_chain("hub_url_mutation", success.clone()) {
        Ok(entry) => Ok(entry),
        Err(error) => {
            let restore = store(previous, &mut s.vault);
            Err(hub_mutation_failure_response(
                s,
                success,
                intent,
                "witness",
                error,
                restore,
            ))
        }
    }
}

/// POST /api/hub/urls — add a hub to the list (idempotent on URL).
pub async fn hub_urls_add(
    State(state): State<SharedState>,
    gate: Option<axum::Extension<super::operator_auth::GateWitness>>,
    Json(req): Json<HubUrlAddReq>,
) -> impl IntoResponse {
    let Some(url) = normalise_hub_url(&req.url) else {
        return err_json(
            axum::http::StatusCode::BAD_REQUEST,
            format!("not a dialable http(s) URL: {:?}", req.url),
        );
    };
    let mut s = state.lock().await;
    let mut list = match HubUrls::load(&s.vault) {
        Ok(list) => list,
        Err(source) => return config_error(source, &s.vault),
    };
    let previous = list.clone();

    if let Some(existing) = list.entries.iter_mut().find(|e| e.url == url) {
        // Idempotent: re-adding updates the label rather than duplicating.
        if req.label.is_some() {
            existing.label = req.label.clone();
        }
    } else {
        list.entries.push(HubUrlEntry {
            url: url.clone(),
            label: req.label.clone(),
            added_at: Some(chrono::Utc::now().to_rfc3339()),
        });
    }

    let first_and_only = list.entries.len() == 1;
    if req.activate.unwrap_or(first_and_only) {
        list.active = Some(url.clone());
    }

    let entry = match commit_hub_mutation(&mut s, &list, &previous, "add", &url, &gate) {
        Ok(entry) => entry,
        Err(response) => return response,
    };
    let mut response = hub_urls_response(&s.vault);
    response["witnessEntryHash"] = serde_json::json!(entry.hash);
    Json(response).into_response()
}

#[derive(Deserialize)]
pub struct HubUrlRefReq {
    pub url: String,
}

/// DELETE /api/hub/urls — remove a hub from the list. If it was the active pick,
/// active clears (resolution falls to the first remaining entry, then env/unconfigured).
pub async fn hub_urls_remove(
    State(state): State<SharedState>,
    gate: Option<axum::Extension<super::operator_auth::GateWitness>>,
    Json(req): Json<HubUrlRefReq>,
) -> impl IntoResponse {
    // Normalise the same way it was stored, so a caller passing a trailing slash
    // still matches. If it is not a URL at all, nothing could match — say so.
    let Some(url) = normalise_hub_url(&req.url) else {
        return err_json(
            axum::http::StatusCode::BAD_REQUEST,
            format!("not a URL: {:?}", req.url),
        );
    };
    let mut s = state.lock().await;
    let mut list = match HubUrls::load(&s.vault) {
        Ok(list) => list,
        Err(source) => return config_error(source, &s.vault),
    };
    let previous = list.clone();
    let before = list.entries.len();
    list.entries.retain(|e| e.url != url);
    if list.entries.len() == before {
        return err_json(
            axum::http::StatusCode::NOT_FOUND,
            format!("not in the list: {url}"),
        );
    }
    if list.active.as_deref() == Some(url.as_str()) {
        list.active = None;
    }
    let entry = match commit_hub_mutation(&mut s, &list, &previous, "remove", &url, &gate) {
        Ok(entry) => entry,
        Err(response) => return response,
    };
    let mut response = hub_urls_response(&s.vault);
    response["witnessEntryHash"] = serde_json::json!(entry.hash);
    Json(response).into_response()
}

/// PUT /api/hub/urls/active — select which known hub the daemon uses. The URL
/// must already be in the list (add it first) — activating an unknown URL would
/// point the daemon at a hub the operator never reviewed.
pub async fn hub_urls_set_active(
    State(state): State<SharedState>,
    gate: Option<axum::Extension<super::operator_auth::GateWitness>>,
    Json(req): Json<HubUrlRefReq>,
) -> impl IntoResponse {
    let Some(url) = normalise_hub_url(&req.url) else {
        return err_json(
            axum::http::StatusCode::BAD_REQUEST,
            format!("not a URL: {:?}", req.url),
        );
    };
    let mut s = state.lock().await;
    let mut list = match HubUrls::load(&s.vault) {
        Ok(list) => list,
        Err(source) => return config_error(source, &s.vault),
    };
    if !list.contains(&url) {
        return err_json(
            axum::http::StatusCode::NOT_FOUND,
            format!("not in the list (add it first): {url}"),
        );
    }
    let previous = list.clone();
    list.active = Some(url.clone());
    let entry = match commit_hub_mutation(&mut s, &list, &previous, "activate", &url, &gate) {
        Ok(entry) => entry,
        Err(response) => return response,
    };
    let mut response = hub_urls_response(&s.vault);
    response["witnessEntryHash"] = serde_json::json!(entry.hash);
    Json(response).into_response()
}

#[derive(Deserialize)]
pub struct JoinReq {
    #[serde(default)]
    pub name: Option<String>,
}

/// POST /api/hub/join — provision (if needed) the member identity and self-add
/// to the selected hub. Closed admission comes back as `pending`.
pub async fn hub_join(
    State(state): State<SharedState>,
    Json(req): Json<JoinReq>,
) -> impl IntoResponse {
    let url = {
        let s = state.lock().await;
        match resolve_hub_url(&s.vault) {
            (Some(url), _) => url,
            (_, source) => return config_error(source, &s.vault),
        }
    };

    // Provision under the lock, then release it before any network await —
    // holding the daemon-wide mutex across a tunnel round-trip would stall
    // every other handler.
    let (member_lct, keypair) = {
        let mut s = state.lock().await;
        match ensure_member_identity(&mut s.vault) {
            Ok(v) => v,
            Err(e) => {
                return err_json(
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    format!("provisioning member identity: {e}"),
                )
            }
        }
    };

    let info = match discover_with_timeout(&url).await {
        Ok(i) => i,
        Err(e) => return err_json(axum::http::StatusCode::BAD_GATEWAY, e.to_string()),
    };
    let rest = match abs_rest(&url, &info.endpoints.rest) {
        Ok(rest) => rest,
        Err(error) => return err_json(axum::http::StatusCode::BAD_GATEWAY, error),
    };

    let client = HubClient::new();
    let joined = tokio::time::timeout(
        NET_TIMEOUT,
        client.join(&rest, info.hub_lct_id, member_lct, &keypair, req.name),
    )
    .await;

    match joined {
        Err(_) => err_json(
            axum::http::StatusCode::GATEWAY_TIMEOUT,
            "join timed out".into(),
        ),
        Ok(Err(e)) => err_json(axum::http::StatusCode::BAD_GATEWAY, e.to_string()),
        Ok(Ok(JoinOutcome::Admitted(resp))) => Json(serde_json::json!({
            "status": "admitted",
            "member_lct": member_lct,
            "detail": resp,
        }))
        .into_response(),
        Ok(Ok(JoinOutcome::Escalated { reason })) => Json(serde_json::json!({
            "status": "pending",
            "member_lct": member_lct,
            "reason": reason,
        }))
        .into_response(),
    }
}

/// GET /api/hub/topics — the discussion, topics with posts. Unauthenticated on
/// the hub side; proxied here so the browser never needs cross-origin access.
pub async fn hub_topics(State(state): State<SharedState>) -> impl IntoResponse {
    let url = {
        let s = state.lock().await;
        match resolve_hub_url(&s.vault) {
            (Some(url), _) => url,
            (_, source) => return config_error(source, &s.vault),
        }
    };
    let info = match discover_with_timeout(&url).await {
        Ok(i) => i,
        Err(e) => return err_json(axum::http::StatusCode::BAD_GATEWAY, e.to_string()),
    };
    let rest = match abs_rest(&url, &info.endpoints.rest) {
        Ok(rest) => rest,
        Err(error) => return err_json(axum::http::StatusCode::BAD_GATEWAY, error),
    };
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default();

    let list_url = format!("{rest}/hubs/{}/topics", info.hub_lct_id);
    let list: serde_json::Value = match tokio::time::timeout(NET_TIMEOUT, async {
        http.get(&list_url).send().await?.json().await
    })
    .await
    {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            return err_json(
                axum::http::StatusCode::BAD_GATEWAY,
                format!("listing topics: {e}"),
            )
        }
        Err(_) => {
            return err_json(axum::http::StatusCode::GATEWAY_TIMEOUT, "topics timed out".into())
        }
    };

    // Enrich each topic with its posts (best-effort; a topic whose detail read
    // fails still appears, postless, rather than sinking the whole card).
    let mut topics = list
        .get("topics")
        .and_then(|t| t.as_array())
        .cloned()
        .unwrap_or_default();
    for t in topics.iter_mut() {
        let tid = t
            .get("topic_id")
            .or_else(|| t.get("id"))
            .and_then(|v| v.as_str())
            .map(str::to_string);
        if let Some(tid) = tid {
            let detail_url = format!("{rest}/hubs/{}/topics/{tid}", info.hub_lct_id);
            if let Ok(Ok(detail)) = tokio::time::timeout(NET_TIMEOUT, async {
                http.get(&detail_url).send().await?.json::<serde_json::Value>().await
            })
            .await
            {
                let posts = detail
                    .get("posts")
                    .or_else(|| detail.get("topic").and_then(|x| x.get("posts")))
                    .cloned()
                    .unwrap_or(serde_json::Value::Array(vec![]));
                t["posts"] = posts;
            }
        }
    }

    Json(serde_json::json!({ "hub_lct_id": info.hub_lct_id, "topics": topics })).into_response()
}

#[derive(Deserialize)]
pub struct TopicReq {
    pub title: String,
}

#[derive(Deserialize)]
pub struct PostReq {
    pub topic_id: Uuid,
    pub body: String,
}

/// Shared act path: challenge → SignedEnvelope → POST /events. The hub
/// law-evaluates the act and commits it to its ledger; we pass its verdict
/// (including a deny) through to the card verbatim.
async fn submit_act(
    state: &SharedState,
    payload: serde_json::Value,
) -> axum::response::Response {
    let url = {
        let s = state.lock().await;
        match resolve_hub_url(&s.vault) {
            (Some(url), _) => url,
            (_, source) => return config_error(source, &s.vault),
        }
    };

    let identity = {
        let s = state.lock().await;
        read_member_identity(&s.vault)
    };
    let Some((member_lct, keypair)) = identity else {
        return err_json(
            axum::http::StatusCode::CONFLICT,
            "no member identity yet — join the hub first".into(),
        );
    };

    let info = match discover_with_timeout(&url).await {
        Ok(i) => i,
        Err(e) => return err_json(axum::http::StatusCode::BAD_GATEWAY, e.to_string()),
    };
    let rest = match abs_rest(&url, &info.endpoints.rest) {
        Ok(rest) => rest,
        Err(error) => return err_json(axum::http::StatusCode::BAD_GATEWAY, error),
    };
    let client = HubClient::new();

    let outcome = tokio::time::timeout(NET_TIMEOUT, async {
        let challenge = client.challenge(&rest, member_lct).await?;
        let envelope = SignedEnvelope::create(challenge.nonce, payload, member_lct, &keypair);
        let events_url = format!("{rest}/hubs/{}/events", info.hub_lct_id);
        let resp = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default()
            .post(&events_url)
            .json(&envelope)
            .send()
            .await?;
        let status = resp.status();
        let body: serde_json::Value = resp
            .json()
            .await
            .unwrap_or_else(|_| serde_json::json!({ "note": "non-JSON hub response" }));
        anyhow::Ok((status, body))
    })
    .await;

    match outcome {
        Err(_) => err_json(axum::http::StatusCode::GATEWAY_TIMEOUT, "act timed out".into()),
        Ok(Err(e)) => err_json(axum::http::StatusCode::BAD_GATEWAY, e.to_string()),
        Ok(Ok((status, body))) => {
            let code = axum::http::StatusCode::from_u16(status.as_u16())
                .unwrap_or(axum::http::StatusCode::BAD_GATEWAY);
            (code, Json(body)).into_response()
        }
    }
}

/// POST /api/hub/topic — open a governance topic on the hub.
pub async fn hub_topic_create(
    State(state): State<SharedState>,
    Json(req): Json<TopicReq>,
) -> impl IntoResponse {
    submit_act(
        &state,
        serde_json::json!({ "action": "create_topic", "title": req.title }),
    )
    .await
}

/// POST /api/hub/post — post to a topic on the hub.
pub async fn hub_post(
    State(state): State<SharedState>,
    Json(req): Json<PostReq>,
) -> impl IntoResponse {
    submit_act(
        &state,
        serde_json::json!({ "action": "add_post", "body": req.body, "topic_id": req.topic_id }),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::Vault;

    /// The hub URL entry is daemon-owned: the operator vault screen must not offer to delete it.
    #[test]
    fn hub_urls_key_is_a_system_entry() {
        assert!(crate::vault::system_entry_role(HUB_URLS_VAULT_KEY).is_some());
    }

    fn temp_vault() -> (tempfile::TempDir, Vault) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.enc");
        let v = Vault::init(path, "p".into()).unwrap();
        (dir, v)
    }

    fn shared_state() -> (tempfile::TempDir, SharedState) {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        let state = crate::server::build_state(vault, dir.path(), "p").unwrap();
        (dir, state)
    }

    static HUB_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn take_hub_env() -> Option<String> {
        let previous = std::env::var("HESTIA_HUB_URL").ok();
        std::env::remove_var("HESTIA_HUB_URL");
        previous
    }

    fn restore_hub_env(previous: Option<String>) {
        match previous {
            Some(value) => std::env::set_var("HESTIA_HUB_URL", value),
            None => std::env::remove_var("HESTIA_HUB_URL"),
        }
    }

    async fn assert_config_error(response: axum::response::Response, expected: &str) {
        assert_eq!(response.status(), axum::http::StatusCode::FAILED_DEPENDENCY);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(body.contains(expected), "{body}");
        assert!(body.contains("no outbound request was made"), "{body}");
    }

    #[test]
    fn normalise_rejects_non_dialable_and_strips_trailing_slash() {
        assert_eq!(
            normalise_hub_url("  https://h.example/ "),
            Some("https://h.example".to_string()),
        );
        assert_eq!(normalise_hub_url("http://x"), Some("http://x".to_string()));
        // Not dialable: no scheme, bare scheme, empty.
        assert_eq!(normalise_hub_url("h.example"), None);
        assert_eq!(normalise_hub_url("https://"), None);
        assert_eq!(normalise_hub_url("   "), None);
        assert_eq!(normalise_hub_url("ftp://h"), None);
    }

    #[test]
    fn parser_rejects_ambiguous_authorities_and_accepts_a_local_hub() {
        assert_eq!(normalise_hub_url("http://127.0.0.1:8770/"), Some("http://127.0.0.1:8770".into()));
        assert_eq!(normalise_hub_url("https://?"), None);
        assert_eq!(normalise_hub_url("https://user@example.com"), None);
        assert_eq!(normalise_hub_url("https://user:pass@example.com"), None);
        assert_eq!(normalise_hub_url("https://example.com/#fragment"), None);
        assert_eq!(normalise_hub_url("https://example.com/?query=1"), None);
        assert_eq!(normalise_hub_url("https://example.com:8443/base/"), Some("https://example.com:8443/base".into()));
    }

    #[test]
    fn discovery_cannot_move_rest_to_another_origin() {
        let selected = "http://127.0.0.1:8770";
        assert_eq!(abs_rest(selected, "/v1").unwrap(), "http://127.0.0.1:8770/v1");
        let cross = abs_rest(selected, "http://127.0.0.1:9999/v1").unwrap_err();
        assert!(cross.contains("cross-origin"), "{cross}");
        assert!(abs_rest(selected, "https://127.0.0.1:8770/v1").is_err(), "scheme is origin too");
        assert!(abs_rest(selected, "http://user@127.0.0.1:8770/v1").is_err());
        assert!(abs_rest(selected, "file:///tmp/hook").is_err());
    }

    #[tokio::test]
    async fn a_redirect_is_not_followed_to_another_origin() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = axum::Router::new().fallback(|| async {
            (
                axum::http::StatusCode::FOUND,
                [(axum::http::header::LOCATION, "http://127.0.0.1:1")],
            )
        });
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let error = HubClient::new()
            .discover(&format!("http://{addr}"))
            .await
            .expect_err("redirect must be refused, not followed");
        server.abort();
        assert!(format!("{error:#}").contains("302"), "{error:#}");
    }

    async fn spawn_membership_hub(
        id: Uuid,
        name: &str,
        barrier: std::sync::Arc<tokio::sync::Barrier>,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let name = name.to_string();
        let app = axum::Router::new().fallback(move || {
            let barrier = barrier.clone();
            let name = name.clone();
            async move {
                barrier.wait().await;
                Json(serde_json::json!({
                    "hub_lct_id": id,
                    "endpoints": {"rest": format!("http://{addr}/v1"), "mcp": ""},
                    "hubs": [{"id": id, "name": name, "public": true}],
                }))
            }
        });
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (addr, server)
    }

    #[tokio::test]
    async fn membership_probes_overlap_and_active_is_url_normalised() {
        let _guard = HUB_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = take_hub_env();
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(3));
        let (addr_a, server_a) = spawn_membership_hub(Uuid::new_v4(), "alpha", barrier.clone()).await;
        let (addr_b, server_b) = spawn_membership_hub(Uuid::new_v4(), "beta", barrier.clone()).await;
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        let mut state = crate::server::state::ServerState::open(vault, dir.path(), "p").unwrap();
        ensure_member_identity(&mut state.vault).unwrap();
        let active = format!("http://{addr_a}");
        HubUrls {
            active: Some(active.clone()),
            entries: vec![
                // A stored list is always normalised now (`validate`), so a trailing slash cannot
                // be stored; the slash case is pinned on `hub_urls_match` directly, below.
                HubUrlEntry { url: active.clone(), label: Some("alpha".into()), added_at: None },
                HubUrlEntry { url: format!("http://{addr_b}"), label: Some("beta".into()), added_at: None },
            ],
        }
        .store(&mut state.vault)
        .unwrap();
        let shared = std::sync::Arc::new(crate::server::state_lock::StateCell::new(state));
        let call = tokio::spawn(hub_memberships(State(shared)));
        for stage in ["discovery", "pubkey"] {
            tokio::time::timeout(std::time::Duration::from_secs(2), barrier.wait())
                .await
                .unwrap_or_else(|_| panic!("{stage} requests did not overlap"));
        }
        let response = tokio::time::timeout(std::time::Duration::from_secs(2), call)
            .await
            .unwrap()
            .unwrap();
        let bytes = axum::body::to_bytes(response.into_response().into_body(), 64 * 1024)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        server_a.abort();
        server_b.abort();
        let hubs = body["hubs"].as_array().unwrap();
        assert_eq!(hubs.len(), 2);
        assert!(hubs.iter().all(|row| row["reachable"] == true), "{hubs:?}");
        assert!(hubs.iter().all(|row| row["enrolled"] == true), "{hubs:?}");
        assert_eq!(hubs[0]["active"], true, "the selected hub must read active: {hubs:?}");
        assert_eq!(hubs[1]["active"], false);
        restore_hub_env(previous);
    }

    async fn spawn_counting_hub(count: std::sync::Arc<std::sync::atomic::AtomicUsize>) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let id = Uuid::new_v4();
        let app = axum::Router::new().fallback(move || {
            let count = count.clone();
            async move {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Json(serde_json::json!({
                    "hub_lct_id": id,
                    "endpoints": {"rest": format!("http://{addr}/v1"), "mcp": ""},
                    "hubs": [{"id": id, "name": "counted", "public": true}],
                }))
            }
        });
        (addr, tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }))
    }

    async fn spawn_bad_rest_hub() -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let id = Uuid::new_v4();
        let app = axum::Router::new().fallback(move || async move {
            Json(serde_json::json!({
                "hub_lct_id": id,
                "endpoints": {"rest": "http://user@127.0.0.1:1/v1", "mcp": ""},
                "hubs": [{"id": id, "name": "bad-rest", "public": true}],
            }))
        });
        (addr, tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }))
    }

    #[tokio::test]
    async fn an_early_probe_error_aborts_queued_work() {
        let _guard = HUB_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = take_hub_env();
        let (bad_addr, bad_server) = spawn_bad_rest_hub().await;
        let mut slow_servers = Vec::new();
        let mut entries = vec![HubUrlEntry { url: format!("http://{bad_addr}"), label: Some("bad".into()), added_at: None }];
        for _ in 0..(MEMBERSHIP_PROBE_CONCURRENCY - 1) {
            let (addr, server) = spawn_404_hub(String::new(), true).await;
            slow_servers.push(server);
            entries.push(HubUrlEntry { url: format!("http://{addr}"), label: Some("slow".into()), added_at: None });
        }
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut counted_servers = Vec::new();
        for _ in 0..2 {
            let (addr, server) = spawn_counting_hub(count.clone()).await;
            counted_servers.push(server);
            entries.push(HubUrlEntry { url: format!("http://{addr}"), label: Some("queued".into()), added_at: None });
        }
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        let mut state = crate::server::state::ServerState::open(vault, dir.path(), "p").unwrap();
        ensure_member_identity(&mut state.vault).unwrap();
        HubUrls { active: None, entries }.store(&mut state.vault).unwrap();
        let shared = std::sync::Arc::new(crate::server::state_lock::StateCell::new(state));
        let response = tokio::time::timeout(
            std::time::Duration::from_secs(3), hub_memberships(State(shared)),
        ).await.unwrap().into_response();
        bad_server.abort();
        for server in slow_servers { server.abort(); }
        for server in counted_servers { server.abort(); }
        assert_eq!(response.status(), axum::http::StatusCode::BAD_GATEWAY);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 0,
                   "the two hubs behind the first full queue must never be contacted");
        restore_hub_env(previous);
    }

    /// Only the hub's own "no pinned pubkey" body is an enrollment-negative.
    #[test]
    fn only_the_hubs_own_no_pubkey_404_means_not_enrolled() {
        let me = Uuid::new_v4();
        let hub_body = |msg: String| serde_json::json!({"error": msg}).to_string();
        assert_eq!(
            classify_pubkey_404(&hub_body(format!("member {me} has no pinned pubkey — not an admitted member?"))),
            Ok(())
        );
        let undetermined = [
            hub_body(format!("hub id {me} does not match this hub {me}")),
            hub_body("lct is not published here".into()),
            "<html><body>404 Not Found</body></html>".to_string(),
            String::new(),
            "{\"detail\": \"Not Found\"}".to_string(),
            // The distinguishing phrase lies past the cap: the retained prefix alone looked like
            // "anything else", which used to mean `enrolled: false`.
            format!("{}{}", "x".repeat(crate::hub::HUB_ERROR_BODY_CAP), crate::hub::HUB_ERROR_BODY_TRUNCATED),
            // Even a recognisable negative is not trusted once the body was cut.
            format!("{}{}", hub_body("member x has no pinned pubkey".into()), crate::hub::HUB_ERROR_BODY_TRUNCATED),
            format!("{}{}", hub_body("member x has no pinned pubkey".into()), crate::hub::HUB_ERROR_BODY_READ_FAILED),
        ];
        for body in undetermined {
            let got = classify_pubkey_404(&body);
            assert!(
                matches!(got, Err(why) if why.contains("enrollment not determined")),
                "{:?} classified as {got:?}", &body[..body.len().min(80)]
            );
        }
    }

    /// A hub whose routes all answer one status and body, after one discovery document.
    async fn spawn_404_hub(body: String, hang: bool) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let id = Uuid::new_v4();
        let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
            let body = body.clone();
            async move {
                if hang {
                    std::future::pending::<()>().await;
                }
                if uri.path().ends_with("/pubkey") {
                    (axum::http::StatusCode::NOT_FOUND, body).into_response()
                } else {
                    Json(serde_json::json!({
                        "hub_lct_id": id,
                        "endpoints": {"rest": format!("http://{addr}/v1"), "mcp": ""},
                        "hubs": [{"id": id, "name": "h", "public": true}],
                    })).into_response()
                }
            }
        });
        (addr, tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }))
    }

    /// End to end through `probe_membership`: the row's `enrolled` is false for the hub's own
    /// negative and null (with a reason) for a 404 that proves nothing.
    #[tokio::test]
    async fn a_404_that_is_not_the_hubs_answer_leaves_enrollment_unknown() {
        let me = Uuid::new_v4();
        let cases = [
            (serde_json::json!({"error": format!("member {me} has no pinned pubkey — not an admitted member?")}).to_string(),
             serde_json::json!(false)),
            ("<html>404</html>".to_string(), serde_json::Value::Null),
            ("y".repeat(crate::hub::HUB_ERROR_BODY_CAP + 512) + "does not match this hub", serde_json::Value::Null),
        ];
        for (body, want) in cases {
            let (addr, server) = spawn_404_hub(body.clone(), false).await;
            let entry = HubUrlEntry { url: format!("http://{addr}"), label: None, added_at: None };
            let row = probe_membership(entry, false, Some(me), reqwest::Client::new()).await.unwrap();
            server.abort();
            assert_eq!(row["reachable"], true, "{row}");
            assert_eq!(row["enrolled"], want, "body {:?}: {row}", &body[..body.len().min(40)]);
            assert_eq!(row.get("probe_error").is_some(), want.is_null(), "{row}");
        }
    }

    /// A hub that accepts the connection and never answers costs the overall bound, not
    /// NET_TIMEOUT per step, and the row is UNKNOWN.
    #[tokio::test]
    async fn a_probe_past_its_overall_bound_is_cancelled_and_reads_unknown() {
        let (addr, server) = spawn_404_hub(String::new(), true).await;
        let entry = HubUrlEntry { url: format!("http://{addr}"), label: Some("slow".into()), added_at: None };
        let started = std::time::Instant::now();
        let row = bounded_probe(
            entry, true, Some(Uuid::new_v4()), reqwest::Client::new(),
            std::time::Duration::from_millis(150),
        ).await.unwrap();
        server.abort();
        assert!(started.elapsed() < std::time::Duration::from_secs(3), "{:?}", started.elapsed());
        assert_eq!(row["probe_error"], "membership probe timed out");
        assert!(row["enrolled"].is_null() && row["reachable"] == false, "{row}");
        assert_eq!((row["label"].as_str(), row["active"].as_bool()), (Some("slow"), Some(true)), "{row}");
    }

    #[test]
    fn active_compare_normalises_both_urls_and_never_matches_two_invalid_values() {
        assert!(hub_urls_match(" https://example.com/ ", "https://example.com"));
        assert!(!hub_urls_match("https://example.com/", "https://other.example"));
        assert!(!hub_urls_match("not a url", "also not a url"));
    }

    #[test]
    fn list_resolution_precedence_active_then_first_then_unconfigured() {
        let empty = HubUrls::default();
        let (u, src) = resolve_from_list(&empty);
        assert_eq!(u, None);
        assert!(matches!(src, HubUrlSource::Unconfigured));

        let mut list = HubUrls {
            active: None,
            entries: vec![
                HubUrlEntry { url: "https://a".into(), label: None, added_at: None },
                HubUrlEntry { url: "https://b".into(), label: None, added_at: None },
            ],
        };
        let (u, src) = resolve_from_list(&list);
        assert_eq!(u.as_deref(), Some("https://a"));
        assert!(matches!(src, HubUrlSource::FirstEntry));

        list.active = Some("https://b".into());
        let (u, src) = resolve_from_list(&list);
        assert_eq!(u.as_deref(), Some("https://b"));
        assert!(matches!(src, HubUrlSource::Active));

        // A dangling active selection falls back to the first entry, never to an
        // implicit outbound origin.
        list.active = Some("https://gone".into());
        let (u, src) = resolve_from_list(&list);
        assert_eq!(u.as_deref(), Some("https://a"));
        assert!(matches!(src, HubUrlSource::FirstEntry));
    }

    #[test]
    fn list_round_trips_through_the_vault_and_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.enc");
        {
            let mut v = Vault::init(path.clone(), "p".into()).unwrap();
            let list = HubUrls {
                active: Some("https://one".into()),
                entries: vec![HubUrlEntry {
                    url: "https://one".into(),
                    label: Some("demo".into()),
                    added_at: Some("2026-08-09T00:00:00Z".into()),
                }],
            };
            list.store(&mut v).unwrap();
        }
        // Reopen from disk — the whole point is that config survives a restart.
        let v = Vault::open(path, "p".into()).unwrap();
        let loaded = HubUrls::load(&v).unwrap();
        assert_eq!(loaded.active.as_deref(), Some("https://one"));
        assert_eq!(loaded.entries.len(), 1);
        assert_eq!(loaded.entries[0].label.as_deref(), Some("demo"));
    }

    #[test]
    fn corrupt_config_is_an_explicit_non_dialing_state() {
        let _guard = HUB_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = take_hub_env();
        let (_dir, mut v) = temp_vault();
        v.upsert(VaultEntry::new(HUB_URLS_VAULT_KEY, "not json {{{")).unwrap();
        let error = HubUrls::load(&v).unwrap_err();
        assert!(matches!(error, HubUrlSource::ConfigInvalid));
        let (u, src) = resolve_hub_url(&v);
        assert_eq!(u, None);
        assert!(matches!(src, HubUrlSource::ConfigInvalid));
        let response = hub_urls_response(&v);
        assert_eq!(response["resolved"], serde_json::Value::Null);
        assert_eq!(response["source"], "config_invalid");
        restore_hub_env(previous);
    }

    #[test]
    fn env_override_wins_over_the_list() {
        let _guard = HUB_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = take_hub_env();
        let (_dir, mut v) = temp_vault();
        HubUrls {
            active: Some("https://list-pick".into()),
            entries: vec![HubUrlEntry {
                url: "https://list-pick".into(),
                label: None,
                added_at: None,
            }],
        }
        .store(&mut v)
        .unwrap();

        std::env::set_var("HESTIA_HUB_URL", "https://env-pick/");
        let (u, src) = resolve_hub_url(&v);

        assert_eq!(u.as_deref(), Some("https://env-pick"), "env override must win and be normalised");
        assert!(matches!(src, HubUrlSource::Env));

        std::env::remove_var("HESTIA_HUB_URL");
        let (u2, src2) = resolve_hub_url(&v);
        assert_eq!(u2.as_deref(), Some("https://list-pick"));
        assert!(matches!(src2, HubUrlSource::Active));
        restore_hub_env(previous);
    }

    #[tokio::test]
    async fn missing_and_corrupt_config_are_explicit_non_dialing_states() {
        let _guard = HUB_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = take_hub_env();
        let (_dir, state) = shared_state();

        for (corrupt, expected) in [(false, "unconfigured"), (true, "config_invalid")] {
            if corrupt {
                state.lock().await.vault.upsert(
                    VaultEntry::new(HUB_URLS_VAULT_KEY, "not json {{{"),
                ).unwrap();
            }
            assert_config_error(hub_status(State(state.clone())).await.into_response(), expected).await;
            assert_config_error(hub_topics(State(state.clone())).await.into_response(), expected).await;
            assert_config_error(
                hub_join(State(state.clone()), Json(JoinReq { name: None })).await.into_response(),
                expected,
            ).await;
            assert_config_error(
                submit_act(&state, serde_json::json!({"action": "test"})).await,
                expected,
            ).await;
        }

        assert!(state.lock().await.vault.get("ai_identity_lct_id").is_none(),
                "join must not provision an identity when configuration cannot be dialed");
        restore_hub_env(previous);
    }

    #[tokio::test]
    async fn json_valid_invalid_entries_never_dial_or_provision_an_identity() {
        let _guard = HUB_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = take_hub_env();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listener_url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let server = tokio::spawn(async move {
            while let Ok((_socket, _)) = listener.accept().await {
                if tx.send(()).is_err() {
                    break;
                }
            }
        });
        let (_dir, state) = shared_state();
        let stored = serde_json::json!({
            "active": listener_url,
            "entries": [
                {"url": listener_url, "label": null, "added_at": null},
                {"url": "JSON-valid, not a URL", "label": null, "added_at": null},
            ],
        });
        state.lock().await.vault.upsert(
            VaultEntry::new(HUB_URLS_VAULT_KEY, stored.to_string()),
        ).unwrap();

        let statuses = vec![
            hub_join(State(state.clone()), Json(JoinReq { name: None }))
                .await.into_response().status(),
            hub_status(State(state.clone())).await.into_response().status(),
            hub_topics(State(state.clone())).await.into_response().status(),
            hub_memberships(State(state.clone())).await.into_response().status(),
            submit_act(&state, serde_json::json!({"action": "test"})).await.status(),
        ];

        server.abort();
        assert!(rx.try_recv().is_err(),
                "an invalid stored list reached the configured listener: {statuses:?}");
        assert_eq!(statuses, vec![axum::http::StatusCode::FAILED_DEPENDENCY; 5]);
        assert!(state.lock().await.vault.get("ai_identity_lct_id").is_none(),
                "join provisioned an identity before rejecting the invalid list");
        restore_hub_env(previous);
    }

    #[tokio::test]
    async fn empty_memberships_are_a_list_not_a_configuration_error() {
        let _guard = HUB_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = take_hub_env();
        let (_dir, state) = shared_state();
        let response = hub_memberships(State(state.clone())).await.into_response();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["hubs"], serde_json::json!([]));
        assert_eq!(body["active_source"], "unconfigured");

        state.lock().await.vault.upsert(
            VaultEntry::new(HUB_URLS_VAULT_KEY, "not json {{{"),
        ).unwrap();
        assert_config_error(
            hub_memberships(State(state.clone())).await.into_response(),
            "config_invalid",
        ).await;
        restore_hub_env(previous);
    }

    /// The list-editing routes refuse a corrupt stored list (they cannot repair what
    /// they cannot read), so the refusal itself must name the key and the break-glass
    /// step; and an invalid env override is named as the env, not blamed on the vault.
    #[tokio::test]
    async fn config_invalid_refusals_name_the_recovery_step() {
        let _guard = HUB_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = take_hub_env();
        let (_dir, state) = shared_state();
        state.lock().await.vault.upsert(
            VaultEntry::new(HUB_URLS_VAULT_KEY, "not json {{{"),
        ).unwrap();
        let url = "https://repair.example";
        let refusals = vec![
            hub_urls_add(
                State(state.clone()),
                None,
                Json(HubUrlAddReq { url: url.into(), label: None, activate: Some(true) }),
            ).await.into_response(),
            hub_urls_remove(State(state.clone()), None, Json(HubUrlRefReq { url: url.into() }))
                .await.into_response(),
            hub_urls_set_active(State(state.clone()), None, Json(HubUrlRefReq { url: url.into() }))
                .await.into_response(),
            hub_status(State(state.clone())).await.into_response(),
        ];
        for response in refusals {
            assert_eq!(response.status(), axum::http::StatusCode::FAILED_DEPENDENCY);
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let error = body["error"].as_str().unwrap();
            assert!(error.contains("vault entry 'hub_urls'"), "{error}");
            assert!(error.contains("hestia vault remove hub_urls"), "{error}");
            assert!(!error.contains("HESTIA_HUB_URL"), "the env is not the cause: {error}");
            assert_eq!(body["source"], "config_invalid");
            assert_eq!(body["recovery"].as_array().unwrap().len(), 1, "{body}");
        }

        std::env::set_var("HESTIA_HUB_URL", "not a url");
        state.lock().await.vault.remove(HUB_URLS_VAULT_KEY).unwrap();
        let response = hub_status(State(state.clone())).await.into_response();
        assert_eq!(response.status(), axum::http::StatusCode::FAILED_DEPENDENCY);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let error = body["error"].as_str().unwrap();
        assert!(error.contains("HESTIA_HUB_URL is set but is not a dialable"), "{error}");
        assert!(!error.contains("hestia vault remove"), "the vault is not the cause: {error}");
        restore_hub_env(previous);
    }

    #[tokio::test]
    async fn mutation_intent_survives_a_success_append_failure() {
        let _guard = HUB_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = take_hub_env();
        let (_dir, state) = shared_state();
        let url = "https://rollback.example";
        state.lock().await.chain_fault_on.insert("hub_url_mutation".into());
        let response = hub_urls_add(
            State(state.clone()),
            None,
            Json(HubUrlAddReq { url: url.into(), label: None, activate: Some(true) }),
        ).await.into_response();
        assert_eq!(response.status(), axum::http::StatusCode::INTERNAL_SERVER_ERROR);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["success"], false, "{body}");
        assert_eq!(body["outcome"], "witness_failed", "{body}");
        assert_eq!(body["restore_state"], "restored", "{body}");
        assert!(body["outcomeEntryHash"].is_string(), "{body}");

        {
            let mut s = state.lock().await;
            assert!(HubUrls::load(&s.vault).unwrap().entries.is_empty(),
                    "the failed success append did not restore the previous list");
            let chain = s.recent_chain(20);
            let intents: Vec<_> = chain.iter()
                .filter(|entry| entry.event_type == "hub_url_mutation_intent")
                .collect();
            assert_eq!(intents.len(), 1, "the durable change had no pre-write witness");
            assert_eq!(intents[0].event_data["operation"], "add");
            assert_eq!(intents[0].event_data["url"], url);
            assert_eq!(intents[0].event_data["new_active"], url);
            assert_ne!(intents[0].event_data["success"], true);
            let outcome = chain.iter()
                .find(|entry| entry.event_type == "hub_url_mutation_outcome")
                .expect("the failed success append has a terminal outcome");
            assert_eq!(outcome.event_data["intent"], intents[0].hash);
            assert_eq!(outcome.event_data["outcome"], "witness_failed");
            assert_eq!(outcome.event_data["restore_state"], "restored");
            assert_eq!(outcome.event_data["success"], false);
            assert!(!chain.iter().any(|entry| entry.event_type == "hub_url_mutation"),
                    "a failed append produced a success event");
            s.chain_fault_on.clear();
            s.chain_fault_on.insert("hub_url_mutation_intent".into());
        }

        let refused = hub_urls_add(
            State(state.clone()),
            None,
            Json(HubUrlAddReq {
                url: "https://must-not-persist.example".into(),
                label: None,
                activate: Some(true),
            }),
        ).await.into_response();
        assert_eq!(refused.status(), axum::http::StatusCode::INTERNAL_SERVER_ERROR);
        let s = state.lock().await;
        assert!(HubUrls::load(&s.vault).unwrap().entries.is_empty(),
                "a mutation whose intent could not be witnessed changed the vault");
        assert!(!s.recent_chain(20).iter().any(|entry|
            entry.event_data["url"] == "https://must-not-persist.example"));
        restore_hub_env(previous);
    }

    #[tokio::test]
    async fn failed_saves_record_restore_outcomes_and_stored_selection() {
        let _guard = HUB_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous_env = take_hub_env();
        for restore_ok in [true, false] {
            let (_dir, state) = shared_state();
            let url = if restore_ok { "https://restored.example" } else { "https://indeterminate.example" };
            let list = HubUrls {
                active: Some(url.into()),
                entries: vec![HubUrlEntry { url: url.into(), label: None, added_at: None }],
            };
            let previous = HubUrls::default();
            let gate = None;
            let mut calls = 0;
            let response = {
                let mut s = state.lock().await;
                commit_hub_mutation_with_store(
                    &mut s,
                    &list,
                    &previous,
                    "add",
                    url,
                    &gate,
                    |candidate, vault| {
                        calls += 1;
                        if calls == 1 {
                            Err(anyhow::anyhow!("injected save failure"))
                        } else if restore_ok {
                            candidate.store(vault)
                        } else {
                            Err(anyhow::anyhow!("injected restore failure"))
                        }
                    },
                )
            };
            let response = match response {
                Ok(entry) => panic!("a failed save unexpectedly succeeded: {entry:?}"),
                Err(response) => response,
            };
            assert_eq!(response.status(), axum::http::StatusCode::INTERNAL_SERVER_ERROR);
            let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            let expected_state = if restore_ok { "restored" } else { "indeterminate" };
            assert_eq!(body["success"], false, "{body}");
            assert_eq!(body["outcome"], "save_failed", "{body}");
            assert_eq!(body["stage"], "save", "{body}");
            assert_eq!(body["restore_state"], expected_state, "{body}");
            assert_eq!(body["restore_success"], restore_ok, "{body}");
            assert_eq!(body["new_stored_active"], url, "{body}");
            assert!(body["outcomeEntryHash"].is_string(), "{body}");
            if restore_ok {
                assert_eq!(body["restore_error"], serde_json::Value::Null, "{body}");
            } else {
                assert!(body["restore_error"].as_str().unwrap().contains("restore failure"), "{body}");
            }

            let s = state.lock().await;
            let chain = s.recent_chain(10);
            let intent = chain.iter().find(|entry| entry.event_type == "hub_url_mutation_intent")
                .expect("save intent");
            let outcome = chain.iter().find(|entry| entry.event_type == "hub_url_mutation_outcome")
                .expect("terminal save outcome");
            assert_eq!(outcome.event_data["intent"], intent.hash);
            assert_eq!(outcome.event_data["success"], false);
            assert_eq!(outcome.event_data["outcome"], "save_failed");
            assert_eq!(outcome.event_data["restore_state"], expected_state);
            assert_eq!(outcome.event_data["new_stored_active"], url);
            assert_eq!(outcome.event_data["previous_stored_active"], serde_json::Value::Null);
        }
        restore_hub_env(previous_env);
    }

    #[tokio::test]
    async fn mutation_events_record_effective_fallback_and_env_targets() {
        let _guard = HUB_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = take_hub_env();
        let (_dir, state) = shared_state();
        HubUrls {
            active: None,
            entries: vec![HubUrlEntry {
                url: "https://first.example".into(),
                label: None,
                added_at: None,
            }],
        }.store(&mut state.lock().await.vault).unwrap();

        let added = hub_urls_add(
            State(state.clone()),
            None,
            Json(HubUrlAddReq {
                url: "https://second.example".into(),
                label: None,
                activate: Some(true),
            }),
        ).await.into_response();
        assert_eq!(added.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(added.into_body(), usize::MAX).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["stored_active"], "https://second.example");
        assert_eq!(body["effective_active"], "https://second.example");

        std::env::set_var("HESTIA_HUB_URL", "https://env.example/");
        let activated = hub_urls_set_active(
            State(state.clone()),
            None,
            Json(HubUrlRefReq { url: "https://first.example".into() }),
        ).await.into_response();
        assert_eq!(activated.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(activated.into_body(), usize::MAX).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["active"], "https://first.example");
        assert_eq!(body["stored_active"], "https://first.example");
        assert_eq!(body["effective_active"], "https://env.example");
        assert_eq!(body["stored_source"], "active");
        assert_eq!(body["effective_source"], "env");
        restore_hub_env(previous);

        let chain = state.lock().await.recent_chain(20);
        let added = chain.iter().find(|entry|
            entry.event_type == "hub_url_mutation" && entry.event_data["operation"] == "add"
        ).unwrap();
        assert_eq!(added.event_data["previous_active"], "https://first.example");
        assert_eq!(added.event_data["new_active"], "https://second.example");
        assert_eq!(added.event_data["previous_stored_active"], serde_json::Value::Null);
        assert_eq!(added.event_data["new_stored_active"], "https://second.example");
        let activated = chain.iter().find(|entry|
            entry.event_type == "hub_url_mutation" && entry.event_data["operation"] == "activate"
        ).unwrap();
        assert_eq!(activated.event_data["previous_active"], "https://env.example");
        assert_eq!(activated.event_data["new_active"], "https://env.example");
        assert_eq!(activated.event_data["previous_stored_active"], "https://second.example");
        assert_eq!(activated.event_data["new_stored_active"], "https://first.example");
        assert!(added.event_data["intent"].is_string());
        assert!(activated.event_data["intent"].is_string());
    }

    #[tokio::test]
    async fn successful_mutations_record_the_target_and_operator_provenance() {
        let _guard = HUB_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = take_hub_env();
        let (_dir, state) = shared_state();
        let gate = Some(axum::Extension(crate::server::operator_auth::GateWitness {
            operator: Some("lct:web4:test:operator".into()),
            provenance: Some(crate::server::operator_auth::OperatorProvenance {
                actor: "lct:web4:test:actor".into(),
                principal: "lct:web4:test:principal".into(),
                via_device: "lct:web4:test:device".into(),
                office: "lct:web4:test:office".into(),
                authority: "lct:web4:test:session".into(),
            }),
            gate_entry_hash: Some("gate-1".into()),
        }));
        let url = "http://127.0.0.1:8770/";

        let added = hub_urls_add(
            State(state.clone()),
            gate.clone(),
            Json(HubUrlAddReq { url: url.into(), label: None, activate: Some(true) }),
        ).await.into_response();
        assert_eq!(added.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(added.into_body(), usize::MAX).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(body["witnessEntryHash"].is_string());

        let activated = hub_urls_set_active(
            State(state.clone()), gate.clone(), Json(HubUrlRefReq { url: url.into() }),
        ).await.into_response();
        assert_eq!(activated.status(), axum::http::StatusCode::OK);
        let removed = hub_urls_remove(
            State(state.clone()), gate.clone(), Json(HubUrlRefReq { url: url.into() }),
        ).await.into_response();
        assert_eq!(removed.status(), axum::http::StatusCode::OK);

        let chain = state.lock().await.recent_chain(10);
        let mutations: Vec<_> = chain.iter()
            .filter(|entry| entry.event_type == "hub_url_mutation")
            .collect();
        assert_eq!(mutations.len(), 3);
        for (operation, previous_active, new_active) in [
            ("add", None, Some("http://127.0.0.1:8770")),
            ("activate", Some("http://127.0.0.1:8770"), Some("http://127.0.0.1:8770")),
            ("remove", Some("http://127.0.0.1:8770"), None),
        ] {
            let entry = mutations.iter()
                .find(|entry| entry.event_data["operation"] == operation)
                .unwrap_or_else(|| panic!("missing {operation} event"));
            assert_eq!(entry.event_data["url"], "http://127.0.0.1:8770");
            assert_eq!(entry.event_data["previous_active"], serde_json::json!(previous_active));
            assert_eq!(entry.event_data["new_active"], serde_json::json!(new_active));
            assert_eq!(entry.event_data["success"], true);
            assert_eq!(entry.event_data["authorized_by_gate"], "gate-1");
            assert_eq!(entry.event_data["actor"], "lct:web4:test:actor");
            assert_eq!(entry.event_data["principal"], "lct:web4:test:principal");
            assert_eq!(entry.event_data["via_device"], "lct:web4:test:device");
            assert_eq!(entry.event_data["office"], "lct:web4:test:office");
            assert_eq!(entry.event_data["session_ref"], "lct:web4:test:session");
        }

        let rejected = hub_urls_add(
            State(state.clone()), gate,
            Json(HubUrlAddReq { url: "not a URL".into(), label: None, activate: None }),
        ).await.into_response();
        assert_eq!(rejected.status(), axum::http::StatusCode::BAD_REQUEST);
        let chain = state.lock().await.recent_chain(10);
        assert_eq!(chain.iter().filter(|entry| entry.event_type == "hub_url_mutation").count(), 3,
                   "a rejected mutation must not mint a success event");
        restore_hub_env(previous);
    }
}
