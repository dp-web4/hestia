//! Screen descriptions: each dashboard screen as data a client can draw without knowing it.
//!
//! `GET /api/screens` lists the screens. `GET /api/screens/:id` returns one screen as an
//! ordered list of blocks from a small fixed vocabulary (heading, paragraph, notice,
//! key_values, stats, choices, table, form, actions). A native client (the Slint app) draws
//! the blocks and performs the actions they carry; it has no per-screen code.
//!
//! Three rules hold this file together:
//!
//! 1. **No second source of truth.** Every screen is built by calling the same read handler
//!    the web dashboard calls (`governance_ledger`, `policy_get`, `vault_list`, ...) in
//!    process and reshaping the JSON it returns. Nothing here reads daemon state on its own.
//! 2. **No new write path.** An action is data: a method, a path and a body for a route that
//!    already exists. The client sends it to that route, where the usual checks apply.
//! 3. **Same door.** Both routes are mounted behind the operator session check with every
//!    other `/api/*` route, and are plain GETs, so they are treated like the reads they wrap.
//!    The two reads that reveal values (`GET /api/vault/:name`, `GET /api/config/seat/:id`)
//!    are never called from here.
//!
//! The format is documented in `docs/SCREEN_DESCRIPTIONS.md`.

use super::*;
use serde_json::{Value, json};

/// The vocabulary version, served on every answer. See `hestia_wire::SCREEN_VOCABULARY`.
const VOCABULARY: u32 = hestia_wire::SCREEN_VOCABULARY;

/// How often a client should re-read a screen, in seconds.
const REFRESH_SECS: u64 = 10;
/// Screens that run the agent inventory or call a hub are slow; re-read them less often.
const SLOW_REFRESH_SECS: u64 = 60;

/// Table rows per table. A description is a page for a person, not an export.
const MAX_ROWS: usize = 300;

struct ScreenDef {
    id: &'static str,
    title: &'static str,
    group: &'static str,
    order: u32,
}

mod more;

/// The screens, in the order of the dashboard's navigation. `deployment` and
/// `govern.delegations` are parts of the dashboard's header and agents view given a screen of
/// their own. `more::tests` checks this list against the dashboard page.
const SCREENS: &[ScreenDef] = &[
    ScreenDef { id: "agents", title: "Agents", group: "", order: 10 },
    ScreenDef { id: "hubs", title: "Hubs", group: "", order: 20 },
    ScreenDef { id: "channels", title: "Channels", group: "", order: 30 },
    ScreenDef { id: "devices", title: "Devices", group: "", order: 34 },
    ScreenDef { id: "deployment", title: "Deployment", group: "", order: 36 },
    ScreenDef { id: "govern.ledger", title: "Ledger", group: "Govern", order: 40 },
    ScreenDef { id: "govern.grants", title: "Grants", group: "Govern", order: 50 },
    ScreenDef { id: "govern.delegations", title: "Delegations", group: "Govern", order: 55 },
    ScreenDef { id: "govern.acts", title: "Acts", group: "Govern", order: 60 },
    ScreenDef { id: "govern.policy", title: "Policy", group: "Govern", order: 70 },
    ScreenDef { id: "govern.config", title: "Runtime config", group: "Govern", order: 80 },
    ScreenDef { id: "govern.vault", title: "Vault", group: "Govern", order: 90 },
    ScreenDef { id: "govern.gates", title: "Gates", group: "Govern", order: 100 },
    ScreenDef { id: "govern.discover", title: "Discover", group: "Govern", order: 110 },
];

// ---------------------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------------------

/// `GET /api/screens`: the list of screens, plus anything waiting on the operator.
///
/// `attention` mirrors the dashboard's pending banners, which stay visible on every view: a
/// decision that is waiting must not be one click away from being seen.
pub(super) async fn screens_manifest(
    Extension(model): Extension<DashboardReadModel>,
) -> axum::response::Response {
    let screens: Vec<Value> = SCREENS
        .iter()
        .map(|d| json!({"id": d.id, "title": d.title, "group": d.group, "order": d.order}))
        .collect();
    model.request_refresh(DashboardRange::Hour);
    let attention = match model.get(DashboardRange::Hour) {
        Some(snapshot) => attention_from(&serde_json::to_value(snapshot.as_ref()).unwrap_or(Value::Null)),
        None => Vec::new(),
    };
    Json(json!({
        "vocabulary": VOCABULARY,
        "screens": screens,
        "attention": attention,
    }))
    .into_response()
}

/// `GET /api/screens/:id`: one screen. Query parameters are the screen's own filters (the
/// `choices` blocks name them); unknown ones are ignored.
pub(super) async fn screen_describe(
    State(state): State<SharedState>,
    Extension(model): Extension<DashboardReadModel>,
    Path(id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> axum::response::Response {
    let Some(def) = SCREENS.iter().find(|d| d.id == id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": format!("no screen named '{id}'"),
                "screens": SCREENS.iter().map(|d| d.id).collect::<Vec<_>>(),
            })),
        )
            .into_response();
    };
    let param = |name: &str| params.get(name).map(String::as_str);
    // The member filter, shared by every screen that has one. Empty means all members.
    let member = param("member").unwrap_or("").to_string();
    let mut refresh = REFRESH_SECS;
    let blocks = match def.id {
        "govern.ledger" => {
            let status = param("status").unwrap_or("all").to_string();
            let range = param("range").unwrap_or("month").to_string();
            let snap = snapshot(&model, None).await.ok();
            let read = read_json(
                governance_ledger(
                    State(state),
                    Query(LedgerQuery {
                        status: Some(status.clone()),
                        range: Some(range.clone()),
                        limit: None,
                        before_position: None,
                    }),
                )
                .await,
            )
            .await;
            match read {
                Ok(v) => ledger_blocks(&v, &status, &range, snap.as_ref(), &member),
                Err(e) => vec![e],
            }
        }
        "govern.grants" => match snapshot(&model, None).await {
            Ok(v) => grants_blocks(&v, &member),
            Err(e) => vec![e],
        },
        "govern.delegations" => {
            let snap = snapshot(&model, None).await.ok();
            let read = if member.is_empty() {
                None
            } else {
                Some(read_json(agent_delegations_list(State(state), Path(member.clone())).await).await)
            };
            more::delegations_blocks(snap.as_ref(), &member, read)
        }
        "devices" => match snapshot(&model, None).await {
            Ok(v) => more::devices_blocks(&v),
            Err(e) => vec![e],
        },
        "deployment" => match snapshot(&model, None).await {
            Ok(v) => more::deployment_blocks(&v),
            Err(e) => vec![e],
        },
        "govern.acts" => {
            let chain = read_json(
                chain_query(
                    State(state),
                    Query(ChainQuery {
                        limit: Some(50),
                        event_type: None,
                        tool: None,
                        range: None,
                        before_position: None,
                    }),
                )
                .await,
            )
            .await;
            let members = snapshot(&model, None).await.ok();
            acts_blocks(chain, members.as_ref())
        }
        "govern.policy" => {
            let snap = snapshot(&model, None).await.ok();
            match read_json(policy_get(State(state)).await).await {
                Ok(v) => policy_blocks(&v, snap.as_ref(), &member),
                Err(e) => vec![e],
            }
        }
        "govern.config" => match read_json(config_list_seats(State(state)).await).await {
            Ok(v) => config_blocks(&v),
            Err(e) => vec![e],
        },
        "govern.vault" => match read_json(vault_list(State(state)).await).await {
            Ok(v) => vault_blocks(&v),
            Err(e) => vec![e],
        },
        "govern.gates" => {
            refresh = SLOW_REFRESH_SECS;
            match read_json(gates_verify(State(state)).await).await {
                Ok(v) => gates_blocks(&v),
                Err(e) => vec![e],
            }
        }
        "govern.discover" => {
            refresh = SLOW_REFRESH_SECS;
            match read_json(agents_inventory(State(state)).await).await {
                Ok(v) => {
                    // What the registry has recorded comes from the snapshot, as on the
                    // dashboard: registry state and disk state are different sources.
                    let snap = snapshot(&model, None).await.ok();
                    discover_blocks(&v, snap.as_ref())
                }
                Err(e) => vec![e],
            }
        }
        "agents" => {
            let range = param("range").unwrap_or("hour").to_string();
            let aliases = read_json(ui_alias_list(State(state.clone())).await).await.ok();
            let failures = read_json(failures_json(State(state.clone())).await).await;
            // The operator's active gate bypasses: the `bypassed` map `GET /api/agents`
            // (`agents_inventory`) adds beside the inventory, read here without running the
            // whole inventory on every refresh of this screen.
            let bypassed = {
                let home = state.lock().await.home.clone();
                bypassed_json(&home)
            };
            match snapshot(&model, Some(range.as_str())).await {
                Ok(v) => {
                    let evidence = more::trust_evidence(&state, &v, &member).await;
                    agents_blocks(&v, &range, &member, aliases.as_ref(), failures, evidence, &bypassed)
                }
                Err(e) => vec![e],
            }
        }
        "hubs" => {
            refresh = SLOW_REFRESH_SECS;
            // The three hub reads each call out to the hub; run them side by side so an
            // unreachable hub costs one timeout, not three.
            let (urls, status, memberships, topics) = tokio::join!(
                async { read_json(super::super::hub_tab::hub_urls_list(State(state.clone())).await).await },
                async { read_json(super::super::hub_tab::hub_status(State(state.clone())).await).await },
                async { read_json(super::super::hub_tab::hub_memberships(State(state.clone())).await).await },
                async { read_json(super::super::hub_tab::hub_topics(State(state.clone())).await).await },
            );
            hubs_blocks(urls, status, memberships, topics)
        }
        "channels" => {
            let mut q = HashMap::new();
            q.insert("limit".to_string(), "100".to_string());
            let outbox = read_json(channel_outbox_list(State(state.clone()), Query(q)).await).await;
            let bindings = read_json(channel_binding_list(State(state)).await).await;
            channels_blocks(outbox, bindings)
        }
        _ => vec![notice("error", "this screen has no description yet")],
    };
    Json(json!({
        "vocabulary": VOCABULARY,
        "id": def.id,
        "title": def.title,
        "group": def.group,
        "refresh_secs": refresh,
        "blocks": blocks,
    }))
    .into_response()
}

/// Run a read handler's answer back into JSON. A refusal becomes an error notice carrying the
/// handler's own words, so the screen says what the dashboard would have said.
async fn read_json(resp: impl IntoResponse) -> Result<Value, Value> {
    let resp = resp.into_response();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 64 << 20)
        .await
        .map_err(|e| notice("error", &format!("could not read the daemon's answer: {e}")))?;
    let value: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .map_err(|e| notice("error", &format!("the daemon's answer was not JSON: {e}")))?
    };
    if status.is_success() {
        return Ok(value);
    }
    let mut text = match value.get("error").and_then(Value::as_str) {
        Some(e) => e.to_string(),
        None => format!("the daemon answered {status}"),
    };
    if let Some(steps) = value.get("recovery").and_then(Value::as_array) {
        // Some handlers already put the first step in the error sentence; do not say it twice.
        for step in steps.iter().filter_map(Value::as_str) {
            if !text.contains(step) {
                text.push('\n');
                text.push_str(step);
            }
        }
    }
    let severity = if status == StatusCode::SERVICE_UNAVAILABLE { "info" } else { "error" };
    Err(notice(severity, &text))
}

/// The dashboard snapshot, through the same cached read the dashboard polls.
async fn snapshot(model: &DashboardReadModel, range: Option<&str>) -> Result<Value, Value> {
    read_json(
        dashboard_json(
            Extension(model.clone()),
            Query(DashboardQuery { range: range.map(str::to_string) }),
        )
        .await,
    )
    .await
}

// ---------------------------------------------------------------------------------------
// The vocabulary
// ---------------------------------------------------------------------------------------

fn heading(text: &str) -> Value {
    json!({"kind": "heading", "text": text})
}

fn paragraph(text: &str) -> Value {
    json!({"kind": "paragraph", "text": text})
}

/// `severity`: info | success | warning | error.
fn notice(severity: &str, text: &str) -> Value {
    json!({"kind": "notice", "severity": severity, "text": text})
}

fn key_values(title: &str, items: Vec<(&str, String)>) -> Value {
    let items: Vec<Value> = items
        .into_iter()
        .map(|(k, v)| json!({"key": k, "value": v}))
        .collect();
    json!({"kind": "key_values", "title": title, "items": items})
}

/// `tone`: "" | ok | warn | bad | dim.
fn stat(label: &str, value: String, tone: &str) -> Value {
    json!({"label": label, "value": value, "tone": tone})
}

fn stats(items: Vec<Value>) -> Value {
    json!({"kind": "stats", "items": items})
}

/// A filter. Choosing an option re-reads the screen with `?<param>=<value>`.
fn choices(param: &str, label: &str, current: &str, options: Vec<(String, String)>) -> Value {
    let options: Vec<Value> = options
        .into_iter()
        .map(|(value, label)| json!({"value": value, "label": label}))
        .collect();
    json!({"kind": "choices", "param": param, "label": label, "current": current, "options": options})
}

/// A column: its title and a relative width.
fn col(title: &str, weight: u32) -> Value {
    json!({"title": title, "weight": weight})
}

fn table(title: &str, columns: Vec<Value>, mut rows: Vec<Value>, empty: &str) -> Value {
    let total = rows.len();
    rows.truncate(MAX_ROWS);
    let mut t = json!({
        "kind": "table", "title": title, "columns": columns, "rows": rows, "empty": empty,
    });
    if total > MAX_ROWS {
        t["truncated"] = json!(format!("showing the first {MAX_ROWS} of {total} rows"));
    }
    t
}

fn row(cells: Vec<String>, tone: &str, detail: &str, actions: Vec<Value>) -> Value {
    json!({"cells": cells, "tone": tone, "detail": detail, "actions": actions})
}

/// A titled action with an explanation: a client draws it as a form.
fn form(title: &str, help: &str, action: Value) -> Value {
    json!({"kind": "form", "title": title, "help": help, "action": action})
}

fn actions_block(actions: Vec<Value>) -> Value {
    json!({"kind": "actions", "actions": actions})
}

/// An action: one request to an existing route. `body` may contain `{"$field": "<name>"}`
/// where a typed value goes; everything else in it is sent as written.
fn action(label: &str, style: &str, method: &str, path: String, body: Value) -> Value {
    json!({
        "label": label, "style": style, "method": method, "path": path, "body": body,
        "fields": [], "confirm": "", "success": "", "show": [], "refresh": "screen",
    })
}

trait ActionExt {
    fn fields(self, fields: Vec<Value>) -> Value;
    fn confirm(self, text: &str) -> Value;
    fn show(self, keys: &[&str]) -> Value;
    fn ask(self, when: Value, text: &str) -> Value;
    fn follow_up(self, status: u16, has: &str, text: &str, resend: Value) -> Value;
    fn each(self, items: Vec<String>) -> Value;
}

impl ActionExt for Value {
    /// A question put after the operator presses send and before anything is sent. `when`
    /// is `{}` (always), `{"changed": field}`, `{"empty": field}` or
    /// `{"field": f, "one_of": [...]}`. The text may use `{field:..}` and `{was:..}`.
    fn ask(mut self, when: Value, text: &str) -> Value {
        let mut asks = self.get("ask").and_then(Value::as_array).cloned().unwrap_or_default();
        asks.push(json!({"when": when, "text": text}));
        self["ask"] = Value::Array(asks);
        self
    }
    /// A question put when the route answers `status` with a member `has`: on yes, the same
    /// request is sent again with `resend` added to its body. The text may use `{answer:..}`.
    fn follow_up(mut self, status: u16, has: &str, text: &str, resend: Value) -> Value {
        let mut all = self.get("follow_up").and_then(Value::as_array).cloned().unwrap_or_default();
        all.push(json!({"status": status, "has": has, "text": text, "resend": resend}));
        self["follow_up"] = Value::Array(all);
        self
    }
    /// Send once per item: `{item}` in the path is replaced by each in turn. Every item is
    /// attempted and nothing is overridden; follow-ups do not apply.
    fn each(mut self, items: Vec<String>) -> Value {
        self["each"] = json!({"items": items});
        self
    }
    fn fields(mut self, fields: Vec<Value>) -> Value {
        self["fields"] = Value::Array(fields);
        self
    }
    fn confirm(mut self, text: &str) -> Value {
        self["confirm"] = json!(text);
        self
    }
    /// Keys of the route's answer worth showing the operator after it succeeds.
    fn show(mut self, keys: &[&str]) -> Value {
        self["show"] = json!(keys);
        self
    }
}

/// Where a typed value goes in an action's body.
fn input(name: &str) -> Value {
    json!({"$field": name})
}

/// A field. `kind`: text | secret | number | bool | select | list.
fn field(name: &str, label: &str, kind: &str, required: bool, help: &str) -> Value {
    json!({
        "name": name, "label": label, "type": kind, "required": required, "help": help,
        "default": "", "options": [], "must_equal": "",
    })
}

trait FieldExt {
    fn default(self, value: &str) -> Value;
    fn options(self, options: &[(&str, &str)]) -> Value;
    fn option_values(self, options: Vec<String>) -> Value;
    fn must_equal(self, value: &str) -> Value;
}

impl FieldExt for Value {
    fn default(mut self, value: &str) -> Value {
        self["default"] = json!(value);
        self
    }
    fn options(mut self, options: &[(&str, &str)]) -> Value {
        self["options"] = options
            .iter()
            .map(|(value, label)| json!({"value": value, "label": label}))
            .collect();
        self
    }
    fn option_values(mut self, options: Vec<String>) -> Value {
        self["options"] = options
            .into_iter()
            .map(|v| json!({"value": v, "label": v}))
            .collect();
        self
    }
    /// The typed text must equal this before the action is sent ("type the name to confirm").
    fn must_equal(mut self, value: &str) -> Value {
        self["must_equal"] = json!(value);
        self
    }
}

fn reason_required() -> Value {
    field("reason", "Reason", "text", true, "Recorded with the act.")
}

fn reason_optional() -> Value {
    field("reason", "Reason", "text", false, "Optional. Recorded with the act.")
}

// ---------------------------------------------------------------------------------------
// Small readers
// ---------------------------------------------------------------------------------------

/// A field as display text: strings as they are, numbers and booleans printed, null empty.
fn text(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(Value::Bool(b)) => if *b { "yes".into() } else { "no".into() },
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| match x {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .collect::<Vec<_>>()
            .join(", "),
        Some(other) => other.to_string(),
    }
}

fn flag(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

/// "12s", "5m", "3h", "2d": how long something has left.
fn span(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}

fn remaining(v: &Value, when_none: &str) -> String {
    match v.get("secs_remaining").and_then(Value::as_u64) {
        Some(secs) => format!("{} left", span(secs)),
        None => when_none.to_string(),
    }
}

/// An RFC 3339 timestamp cut to the minute, marked UTC. The daemon does not know the
/// client's time zone, so it does not pretend to.
fn short_time(stamp: &str) -> String {
    if stamp.is_ascii() && stamp.len() >= 16 && stamp.as_bytes()[10] == b'T' {
        format!("{} {} UTC", &stamp[..10], &stamp[11..16])
    } else {
        stamp.to_string()
    }
}

fn unix_time(secs: Option<u64>) -> String {
    secs.and_then(|s| chrono::DateTime::<chrono::Utc>::from_timestamp(s as i64, 0))
        .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_default()
}

fn short_hash(hash: &str) -> String {
    hash.chars().take(12).collect()
}

/// Percent-encode one path segment, so an id like `*` or `a/b` stays one segment.
fn segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn tone_for_status(status: &str) -> &'static str {
    match status {
        "open" | "pending" | "modified" | "unratified" | "miswired" | "FINDINGS" | "MODIFIED" => "warn",
        "approved" | "verified" | "VERIFIED" | "member" => "ok",
        "denied" | "missing" | "unreadable" | "UNKNOWN" => "bad",
        "expired" | "withdrawn" => "dim",
        _ => "",
    }
}

// ---------------------------------------------------------------------------------------
// Attention (the dashboard's pending banners)
// ---------------------------------------------------------------------------------------

fn attention_from(snap: &Value) -> Vec<Value> {
    let escalations = list(snap, "pending_escalations").len();
    let requests = list(snap, "pending_scope_requests").len();
    let mut out = Vec::new();
    if escalations > 0 {
        out.push(json!({
            "severity": "warning",
            "text": format!("{escalations} escalation(s) waiting for a decision"),
            "screen": "govern.ledger",
            "params": {"status": "open"},
        }));
    }
    if requests > 0 {
        out.push(json!({
            "severity": "warning",
            "text": format!("{requests} scope request(s) waiting for a decision"),
            "screen": "govern.ledger",
            "params": {"status": "open"},
        }));
    }
    let forwarder = text(snap, "mesh_forwarder_notice");
    if !forwarder.is_empty() {
        out.push(json!({"severity": "warning", "text": forwarder, "screen": "agents", "params": {}}));
    }
    out
}

// ---------------------------------------------------------------------------------------
// Govern: ledger
// ---------------------------------------------------------------------------------------

const LEDGER_STATUSES: &[&str] =
    &["all", "open", "approved", "denied", "expired", "withdrawn", "recorded"];

fn ledger_blocks(page: &Value, status: &str, range: &str, snap: Option<&Value>, member: &str) -> Vec<Value> {
    let mut blocks = vec![heading("Governance ledger"), more::member_choices(snap, member)];
    let counts = page.get("counts").cloned().unwrap_or(Value::Null);
    blocks.push(choices(
        "status",
        "Status",
        status,
        LEDGER_STATUSES
            .iter()
            .map(|s| {
                let n = counts.get(*s).and_then(Value::as_u64).unwrap_or(0);
                (s.to_string(), format!("{s} ({n})"))
            })
            .collect(),
    ));
    blocks.push(choices(
        "range",
        "Period",
        range,
        vec![
            ("day".into(), "last day".into()),
            ("week".into(), "last week".into()),
            ("month".into(), "last 30 days".into()),
            ("all".into(), "all time".into()),
        ],
    ));
    let read_error = text(page, "read_error");
    if !read_error.is_empty() {
        blocks.push(notice("error", &format!("the chain could not be read completely: {read_error}")));
    }
    if flag(page, "truncated") {
        blocks.push(notice(
            "warning",
            "Older entries exist beyond this page. Choose a shorter period to see everything in it.",
        ));
    }
    // With a member chosen: that member's rows, and rows that name no member (as the
    // dashboard keeps them: an act of the operator's concerns every member).
    let rows: Vec<Value> = list(page, "rows")
        .iter()
        .filter(|r| {
            let who = text(r, "plugin_id");
            member.is_empty() || who.is_empty() || who == member
        })
        .map(ledger_row)
        .collect();
    blocks.push(table(
        &format!("{} entries scanned", text(page, "scanned")),
        vec![col("Kind", 2), col("Status", 2), col("What", 4), col("Who", 4), col("Opened", 4)],
        rows,
        "Nothing in this period with this status.",
    ));
    blocks
}

fn ledger_row(r: &Value) -> Value {
    let kind = text(r, "kind");
    let status = text(r, "status");
    let what = match text(r, "tool_name") {
        t if t.is_empty() => text(r, "event_type"),
        t => t,
    };
    let who = match (text(r, "role"), text(r, "plugin_id")) {
        (_, p) if p.is_empty() => "unknown".to_string(),
        (role, p) if role.is_empty() => p,
        (role, p) => format!("{role}@{p}"),
    };
    let mut opened = short_time(&text(r, "opened_at"));
    if status == "open" {
        if let Some(secs) = r.get("secs_remaining").and_then(Value::as_u64) {
            opened.push_str(&format!(" · {} left", span(secs)));
        }
    }

    let mut lines: Vec<String> = Vec::new();
    for key in ["subject", "reason", "detail"] {
        let v = text(r, key);
        if !v.is_empty() {
            lines.push(v);
        }
    }
    if flag(r, "open_not_in_window") {
        lines.push("The original request is outside this period.".into());
    }
    let corroborations = text(r, "corroborations");
    if !corroborations.is_empty() {
        lines.push(format!("Corroborated by {corroborations}."));
    }
    let decided_by = text(r, "decided_by");
    if !decided_by.is_empty() {
        let via = text(r, "decided_via");
        let why = text(r, "decision_reason");
        let mut verdict = format!("{status} by {decided_by}");
        if !via.is_empty() {
            verdict.push_str(&format!(" ({via})"));
        }
        if !why.is_empty() {
            verdict.push_str(&format!(": {why}"));
        }
        lines.push(verdict);
    } else if status == "expired" {
        lines.push("No ruling before the window closed.".into());
    } else if status == "withdrawn" {
        lines.push("The asker retired it; nobody ruled.".into());
    }
    let id = text(r, "id");
    let decidable = status == "open" && (kind == "escalation" || kind == "scope_request");
    if decidable {
        lines.push(format!("id {id}"));
    }

    let mut actions = Vec::new();
    if decidable && kind == "escalation" {
        actions.push(
            action(
                "Approve",
                "primary",
                "POST",
                "/api/operator/gate-escalation".into(),
                json!({"id": id, "approve": true, "reason": input("reason")}),
            )
            .fields(vec![reason_required()]),
        );
        actions.push(
            action(
                "Deny",
                "danger",
                "POST",
                "/api/operator/gate-escalation".into(),
                json!({"id": id, "approve": false, "reason": input("reason")}),
            )
            .fields(vec![reason_optional()]),
        );
    }
    if decidable && kind == "scope_request" {
        // Offer exactly the decisions the daemon lists for this request, as the dashboard does.
        let allowed: Vec<&str> = list(r, "allowed_decisions").iter().filter_map(Value::as_str).collect();
        let decide = "/api/scope/decide";
        if allowed.contains(&"once") {
            actions.push(
                action(
                    "Approve once",
                    "primary",
                    "POST",
                    decide.into(),
                    json!({"request_id": id, "granted": true, "reason": input("reason"), "once": true}),
                )
                .fields(vec![reason_required()])
                .confirm("Approves this one act only."),
            );
        }
        // How far the grant reaches is chosen at decide time, from the dashboard's own
        // choices: the path, the path and below, or a directory above it (never the root).
        let reach = more::reach_field(&text(r, "subject"));
        let (recursive, grant_path) = match &reach {
            Some(_) => (more::pick("reach", "recursive"), more::pick("reach", "grant_path")),
            None => (json!(false), Value::Null),
        };
        let decide_fields = || {
            let mut fields = vec![reason_required()];
            fields.extend(reach.clone());
            fields
        };
        if allowed.contains(&"session") {
            actions.push(
                action(
                    "Approve for now",
                    "primary",
                    "POST",
                    decide.into(),
                    json!({"request_id": id, "granted": true, "reason": input("reason"),
                           "standing": false, "recursive": recursive, "grant_path": grant_path}),
                )
                .fields(decide_fields())
                .confirm("The grant lasts until it expires or the daemon restarts."),
            );
        }
        if allowed.contains(&"standing") {
            actions.push(
                action(
                    "Approve standing",
                    "normal",
                    "POST",
                    decide.into(),
                    json!({"request_id": id, "granted": true, "reason": input("reason"),
                           "standing": true, "recursive": recursive, "grant_path": grant_path}),
                )
                .fields(decide_fields())
                .confirm("A standing grant survives restarts and lasts until it is revoked."),
            );
        }
        actions.push(
            action(
                "Refuse",
                "danger",
                "POST",
                decide.into(),
                json!({"request_id": id, "granted": false, "reason": input("reason")}),
            )
            .fields(vec![reason_optional()]),
        );
    }

    row(
        vec![kind.replace('_', " "), status.clone(), what, who, opened],
        tone_for_status(&status),
        &lines.join("\n"),
        actions,
    )
}

// ---------------------------------------------------------------------------------------
// Govern: grants
// ---------------------------------------------------------------------------------------

fn member_field(snap: Option<&Value>, name: &str, label: &str) -> Value {
    let members: Vec<String> = snap
        .map(|s| list(s, "members").iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    if members.is_empty() {
        field(name, label, "text", true, "The member's id.")
    } else {
        field(name, label, "select", true, "").option_values(members)
    }
}

fn modes_field(current: &str) -> Value {
    field("modes", "Modes", "text", true, "Letters from r (read), w (write), e (execute), d (delete).")
        .default(if current.is_empty() { "rwed" } else { current })
}

fn grants_blocks(snap: &Value, member: &str) -> Vec<Value> {
    let generation = snap.get("standing_generation").cloned().unwrap_or(Value::Null);
    let mut blocks = vec![heading("Grants"), more::member_choices(Some(snap), member)];

    blocks.push(form(
        "Grant a path to a member",
        "Gives one member reach to a path. Exact path unless \"Include everything below\" is ticked.",
        action(
            "Grant",
            "primary",
            "POST",
            "/api/scope/grant".into(),
            json!({
                "plugin_id": input("plugin_id"), "path": input("path"), "reason": input("reason"),
                "recursive": input("recursive"), "modes": input("modes"),
                "expires_in_secs": input("expires_in_secs"),
            }),
        )
        .fields(vec![
            // Typed, not picked: a grant may be made ahead of a member's first connect.
            field("plugin_id", "Member", "text", true, &format!("Known members: {}.", more::member_ids(Some(snap)).join(", ")))
                .default(member),
            field("path", "Path", "text", true, "An absolute path, starting with /."),
            field("recursive", "Include everything below", "bool", false, ""),
            modes_field(""),
            field("expires_in_secs", "Expires in (seconds)", "number", false, "Leave empty for the default term."),
            reason_required(),
        ])
        // As on the dashboard: the daemon refuses a member id it has never seen (which is
        // also what a typo looks like), and only on exactly that refusal is granting ahead
        // of the member's first connect offered. The first request never carries it.
        .follow_up(
            409,
            "nearest",
            "{answer:error}\n\nGrant ahead of first connect? Only if this member is real and simply \
             has not connected yet. A typo granted this way reaches nothing, and shows up as a phantom agent.",
            json!({"grant_ahead_of_connect": true}),
        ),
    ));

    let rows: Vec<Value> = list(snap, "scope_grants")
        .iter()
        .filter(|g| member.is_empty() || text(g, "plugin_id") == member)
        .map(|g| grant_row(g, &generation))
        .collect();
    blocks.push(table(
        "Grants in force",
        vec![col("Member", 3), col("Kind", 2), col("Modes", 2), col("Path", 6), col("Term", 3), col("Origin", 3)],
        rows,
        "No grants in force.",
    ));

    let floor_rows: Vec<Value> = list(snap, "society_floor")
        .iter()
        .map(|f| {
            let path = text(f, "path");
            let shown = if flag(f, "recursive") { format!("{path}/**") } else { path.clone() };
            row(
                vec![shown, text(f, "modes"), text(f, "added_by"), text(f, "reason")],
                "",
                "",
                vec![
                    // Reach and modes of one floor entry, bound to the generation shown: the
                    // daemon refuses the edit if the standing set moved in between.
                    action(
                        "Edit",
                        "normal",
                        "POST",
                        "/api/scope/floor".into(),
                        json!({
                            "path": path, "reason": input("reason"), "recursive": input("recursive"),
                            "modes": input("modes"), "expected_generation": generation,
                        }),
                    )
                    .fields(vec![
                        field("recursive", "Include everything below", "bool", false, "")
                            .default(if flag(f, "recursive") { "true" } else { "false" }),
                        modes_field(&text(f, "modes")),
                        field("reason", "Reason", "text", true, "Required. Say whether this WIDENS what every member may reach or do, or only narrows it."),
                    ])
                    .confirm(&format!("Save this change to the society floor, for EVERY member?\n\n{path}")),
                    action(
                        "Remove",
                        "danger",
                        "POST",
                        "/api/scope/floor/remove".into(),
                        json!({"path": path, "reason": input("reason")}),
                    )
                    .fields(vec![reason_optional()])
                    .confirm(&format!("Remove {path} from the society floor?\n\nThis narrows EVERY member at once.")),
                ],
            )
        })
        .collect();
    blocks.push(table(
        "Society floor (every member)",
        vec![col("Path", 6), col("Modes", 2), col("Added by", 4), col("Reason", 6)],
        floor_rows,
        "The floor is empty.",
    ));
    blocks.push(form(
        "Add to the society floor",
        "The floor is reach every member has. Adding to it widens every member at once.",
        action(
            "Add to floor",
            "normal",
            "POST",
            "/api/scope/floor".into(),
            json!({"path": input("path"), "reason": input("reason"),
                   "recursive": input("recursive"), "modes": input("modes")}),
        )
        .fields(vec![
            field("path", "Path", "text", true, "An absolute path, starting with /."),
            field("recursive", "Include everything below", "bool", false, ""),
            modes_field(""),
            reason_required(),
        ])
        .confirm("Add to the society floor, for EVERY member without a grant of its own there?"),
    ));
    blocks
}

fn grant_row(g: &Value, generation: &Value) -> Value {
    let plugin_id = text(g, "plugin_id");
    let path = text(g, "path");
    let lifetime = text(g, "lifetime");
    let standing = lifetime == "standing";
    let recursive = flag(g, "recursive");
    let request_id = text(g, "request_id");
    let shown_path = if recursive { format!("{path}/**") } else { path.clone() };
    let term = remaining(g, if standing { "until revoked" } else { "" });

    let mut actions = Vec::new();
    if !standing {
        actions.push(
            action(
                "Make standing",
                "normal",
                "POST",
                "/api/scope/standing/promote".into(),
                json!({"plugin_id": plugin_id, "path": path, "reason": input("reason")}),
            )
            .fields(vec![field("reason", "Reason", "text", false, "Leave empty to keep the live grant's reason.")])
            .confirm(&format!(
                "Make this grant STANDING for {plugin_id}?\n\n{path}\n\nIt will survive daemon restarts until revoked."
            )),
        );
    }
    // Reach: the opposite of what the grant has now. Widening needs a reason; narrowing does not.
    actions.push(
        action(
            if recursive { "Make exact" } else { "Include below" },
            "normal",
            "POST",
            "/api/scope/standing/recursive".into(),
            json!({"plugin_id": plugin_id, "path": path, "recursive": !recursive, "reason": input("reason")}),
        )
        .fields(vec![if recursive { reason_optional() } else { reason_required() }])
        .confirm(&if recursive {
            format!("Narrow this grant back to EXACTLY {path} for {plugin_id}?")
        } else {
            format!("Make this grant RECURSIVE for {plugin_id}?\n\n{path}\n\nIt will reach everything under this path.")
        }),
    );
    if standing {
        actions.push(
            action(
                "Edit",
                "normal",
                "POST",
                "/api/scope/standing/edit".into(),
                // Bound to what the operator saw: the daemon refuses the edit if the grant or
                // the standing set changed since this description was built.
                json!({
                    "plugin_id": plugin_id, "path": path, "new_path": input("new_path"),
                    "recursive": input("recursive"), "modes": input("modes"),
                    "reason": input("reason"),
                    "expected_generation": generation, "expected_existing": g,
                }),
            )
            .fields(vec![
                field("new_path", "Path", "text", true, "").default(&path),
                field("recursive", "Include everything below", "bool", false, "")
                    .default(if recursive { "true" } else { "false" }),
                modes_field(&text(g, "modes")),
                field("reason", "Reason", "text", false, "Required when this WIDENS what the member may reach or do; optional when it only narrows."),
            ]),
        );
        actions.push(
            action(
                "Move",
                "normal",
                "POST",
                "/api/scope/standing/reassign".into(),
                json!({"plugin_id": plugin_id, "path": path, "to": input("to"), "reason": input("reason")}),
            )
            .fields(vec![
                field("to", "Move to member", "text", true, "The id of the member that should hold this grant."),
                field("reason", "Reason", "text", true, "Required: this widens that member's reach."),
            ])
            .confirm(&format!(
                "MOVE this {} grant from \"{plugin_id}\" to another member?\n\n{path}",
                if recursive { "recursive" } else { "exact" }
            )),
        );
        // The dashboard's "duplicate": the same grant for another member; this one keeps it.
        // A grant with a term is copied with what is left of that term.
        let term = match g.get("secs_remaining").and_then(Value::as_u64) {
            Some(secs) => json!(secs.max(1)),
            None => Value::Null,
        };
        actions.push(
            action(
                "Copy to member",
                "normal",
                "POST",
                "/api/scope/grant".into(),
                json!({
                    "plugin_id": input("to"), "path": path, "recursive": recursive,
                    "modes": text(g, "modes"), "reason": input("reason"),
                    "expected_existing": null, "expires_in_secs": term,
                }),
            )
            .fields(vec![
                field("to", "Copy to member", "text", true, "The id of the member that should also hold this grant."),
                field("reason", "Reason", "text", true, "Required: this widens that member's reach.")
                    .default(&text(g, "reason")),
            ])
            .confirm(&format!(
                "DUPLICATE this grant for another member (\"{plugin_id}\" keeps it)?\n\n{path}"
            )),
        );
        actions.push(
            action(
                "Revoke",
                "danger",
                "POST",
                "/api/scope/standing/revoke".into(),
                json!({"plugin_id": plugin_id, "path": path, "reason": input("reason")}),
            )
            .fields(vec![reason_optional()])
            .confirm(&format!("Revoke standing scope for {plugin_id}?\n\n{path}")),
        );
    } else if !request_id.is_empty() {
        actions.push(
            action(
                "Revoke",
                "danger",
                "POST",
                "/api/scope/revoke".into(),
                json!({"request_id": request_id, "reason": input("reason")}),
            )
            .fields(vec![reason_optional()])
            .confirm(&format!("Revoke live scope for {plugin_id}?\n\n{path}")),
        );
    }

    let mut lines = Vec::new();
    let reason = text(g, "reason");
    if !reason.is_empty() {
        lines.push(reason);
    }
    let by = text(g, "granted_by");
    if !by.is_empty() {
        lines.push(format!("granted by {by}"));
    }
    row(
        vec![plugin_id, lifetime, text(g, "modes"), shown_path, term, text(g, "origin").replace('_', " ")],
        if standing { "ok" } else { "" },
        &lines.join("\n"),
        actions,
    )
}

// ---------------------------------------------------------------------------------------
// Govern: acts
// ---------------------------------------------------------------------------------------

fn acts_blocks(chain: Result<Value, Value>, snap: Option<&Value>) -> Vec<Value> {
    let mut blocks = vec![heading("Operator acts")];
    blocks.push(form(
        "Adjudicate",
        "Record a ruling about a member's work.",
        action(
            "Record ruling",
            "primary",
            "POST",
            "/api/operator/adjudicate".into(),
            json!({
                "subject_plugin_id": input("subject_plugin_id"), "subject_role": input("subject_role"),
                "axis": input("axis"), "verdict": input("verdict"),
                "ref": input("ref"), "reason": input("reason"),
            }),
        )
        .fields(vec![
            member_field(snap, "subject_plugin_id", "Member"),
            field("subject_role", "Role", "text", true, ""),
            field("axis", "Axis", "select", true, "")
                .options(&[("validity", "validity"), ("valuation", "valuation")]),
            field("verdict", "Verdict", "select", true, "").options(&[
                ("upheld", "upheld"), ("partial", "partial"), ("refuted", "refuted"), ("deferred", "deferred"),
            ]),
            field("ref", "Reference", "text", true, "What the ruling is about: a chain entry, an issue, a document."),
            reason_optional(),
        ])
        .show(&["witnessEntryHash"]),
    ));
    blocks.push(form(
        "Alias",
        "Record that one identity is another name for a member.",
        action(
            "Record alias",
            "primary",
            "POST",
            "/api/operator/alias".into(),
            json!({"alias_of": input("alias_of"), "alias": input("alias"),
                   "ref": input("ref"), "reason": input("reason")}),
        )
        .fields(vec![
            field("alias_of", "Member", "text", true, "The id the alias stands for."),
            field("alias", "Alias", "text", true, "The other id."),
            field("ref", "Reference", "text", true, ""),
            reason_optional(),
        ])
        .show(&["witnessEntryHash"]),
    ));
    blocks.push(form(
        "Amnesty",
        "Set aside refusals recorded before a chain position.",
        action(
            "Record amnesty",
            "normal",
            "POST",
            "/api/operator/amnesty".into(),
            json!({"class": "deny", "before_position": input("before_position"),
                   "reason": input("reason"), "ref": input("ref")}),
        )
        .fields(vec![
            field("before_position", "Before chain position", "number", true, ""),
            field("ref", "Reference", "text", true, ""),
            reason_required(),
        ])
        .show(&["witnessEntryHash"]),
    ));
    match chain {
        Ok(v) => {
            let read_error = text(&v, "read_error");
            if !read_error.is_empty() {
                blocks.push(notice("error", &format!("the chain could not be read completely: {read_error}")));
            }
            let rows: Vec<Value> = list(&v, "entries").iter().map(chain_row).collect();
            blocks.push(table(
                "Latest chain entries",
                recent_columns(),
                rows,
                "The chain is empty.",
            ));
        }
        Err(e) => blocks.push(e),
    }
    blocks
}

fn recent_columns() -> Vec<Value> {
    vec![col("#", 2), col("When", 5), col("Agent", 4), col("Event", 7), col("Tool / target", 7), col("Result", 2), col("Hash", 4)]
}

fn chain_row(e: &Value) -> Value {
    let decision = text(e, "decision");
    let (result, tone) = match (e.get("success").and_then(Value::as_bool), decision.as_str()) {
        (_, "deny") => ("blocked", "bad"),
        (_, "warn") => ("warn", "warn"),
        (Some(true), _) => ("ok", "ok"),
        (Some(false), _) => ("fail", "bad"),
        _ => ("", ""),
    };
    let tool = text(e, "tool_name");
    let target = text(e, "target");
    let what = match (tool.is_empty(), target.is_empty()) {
        (false, false) => format!("{tool} {target}"),
        (false, true) => tool,
        _ => target,
    };
    let mut lines = Vec::new();
    for key in ["rule_name", "reason", "error"] {
        let v = text(e, key);
        if !v.is_empty() {
            lines.push(v);
        }
    }
    row(
        vec![
            text(e, "chain_position"),
            short_time(&text(e, "timestamp")),
            text(e, "plugin_id"),
            text(e, "event_type"),
            what,
            result.to_string(),
            short_hash(&text(e, "hash")),
        ],
        tone,
        &lines.join("\n"),
        vec![],
    )
}

// ---------------------------------------------------------------------------------------
// Govern: policy
// ---------------------------------------------------------------------------------------

fn policy_blocks(policy: &Value, snap: Option<&Value>, member: &str) -> Vec<Value> {
    let presets: Vec<String> = list(policy, "presets")
        .iter()
        .map(|p| text(p, "name"))
        .filter(|n| !n.is_empty())
        .collect();
    let mut blocks = vec![heading("Policy"), more::member_choices(snap, member)];
    blocks.push(key_values(
        "Society policy",
        vec![
            ("Active preset", text(policy, "active_preset")),
            ("Enforced", text(policy, "enforce")),
            ("When no rule matches", text(policy, "default_policy")),
        ],
    ));
    let preset_help: Vec<String> = list(policy, "presets")
        .iter()
        .map(|p| format!("{}: {}", text(p, "name"), text(p, "description")))
        .collect();
    if member.is_empty() {
        blocks.push(form(
            "Change the society preset",
            &preset_help.join("\n"),
            action(
                "Change preset",
                "normal",
                "PUT",
                "/api/policy/preset".into(),
                json!({"preset": input("preset"), "reason": input("reason")}),
            )
            .fields(vec![
                field("preset", "Preset", "select", true, "")
                    .option_values(presets.clone())
                    .default(&text(policy, "active_preset")),
                field("reason", "Reason", "text", false, "Required when the change loosens the policy: this loosening is recorded in the witness chain."),
            ])
            // The dashboard's question, asked only when the chosen preset is looser than
            // the one in force (the same strictness order the dashboard uses).
            .ask(
                json!({"field": "preset", "one_of": looser_presets(&text(policy, "active_preset"))}),
                &format!(
                    "Change SOCIETY policy from {}{} to {{field:preset}}. This loosens every member. Continue?",
                    text(policy, "active_preset"),
                    if flag(policy, "enforce") { "" } else { " (audit)" }
                ),
            ),
        ));
    } else {
        // As on the dashboard: with a member chosen, the preset control scopes to that
        // member (every role of it). Rules and overrides below stay society-wide.
        blocks.push(form(
            &format!("Change the preset for {member} only"),
            &preset_help.join("\n"),
            action(
                "Change preset",
                "normal",
                "POST",
                "/api/policy/instance".into(),
                json!({"plugin_id": member, "role": "*", "preset": input("preset"), "reason": input("reason")}),
            )
            .fields(vec![
                field("preset", "Preset", "select", true, "").option_values(presets.clone()),
                reason_required(),
            ])
            .confirm(&format!(
                "Set policy for {member} only (not the society).\n\nThe reason is recorded in the witness chain. The rules and overrides below are society-wide and are not changed."
            )),
        ));
    }

    let decisions: Vec<String> = list(policy, "decisions")
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let rule_rows: Vec<Value> = list(policy, "preset_rules")
        .iter()
        .map(|r| {
            let id = text(r, "id");
            let enabled = flag(r, "enabled");
            let overridden = flag(r, "overridden");
            let mut actions = vec![
                action(
                    "Set decision",
                    "normal",
                    "PUT",
                    "/api/policy/override".into(),
                    json!({"rule_id": id, "decision": input("decision")}),
                )
                .fields(vec![field("decision", "Decision", "select", true, "")
                    .option_values(decisions.clone())
                    .default(&text(r, "decision"))]),
                action(
                    if enabled { "Disable" } else { "Enable" },
                    "normal",
                    "PUT",
                    "/api/policy/override".into(),
                    json!({"rule_id": id, "enabled": !enabled}),
                )
                .confirm(if enabled {
                    "Turns this rule off for every member."
                } else {
                    "Turns this rule back on."
                }),
            ];
            if overridden {
                actions.push(
                    action(
                        "Revert",
                        "normal",
                        "DELETE",
                        format!("/api/policy/override/{}", segment(&id)),
                        Value::Null,
                    )
                    .confirm("Puts this rule back to the preset's own setting."),
                );
            }
            let state = match (enabled, overridden) {
                (false, _) => "off",
                (true, true) => "changed",
                (true, false) => "preset",
            };
            row(
                vec![text(r, "name"), text(r, "match"), text(r, "decision"), text(r, "default_decision"), state.into()],
                if !enabled { "dim" } else if overridden { "warn" } else { "" },
                &text(r, "reason"),
                actions,
            )
        })
        .collect();
    blocks.push(table(
        "Preset rules",
        vec![col("Rule", 5), col("Matches", 6), col("Decision", 2), col("Preset says", 2), col("State", 2)],
        rule_rows,
        "This preset has no rules.",
    ));

    let custom_rows: Vec<Value> = list(policy, "custom_rules")
        .iter()
        .map(|r| {
            let id = text(r, "id");
            let matches = r.get("match").map(compact_match).unwrap_or_default();
            row(
                vec![text(r, "name"), matches, text(r, "decision"), text(r, "priority")],
                "",
                &text(r, "reason"),
                vec![action(
                    "Remove",
                    "danger",
                    "DELETE",
                    format!("/api/policy/rule/{}", segment(&id)),
                    Value::Null,
                )
                .confirm("Removes this custom rule.")],
            )
        })
        .collect();
    blocks.push(table(
        "Custom rules",
        vec![col("Rule", 5), col("Matches", 8), col("Decision", 2), col("Priority", 2)],
        custom_rows,
        "No custom rules.",
    ));
    blocks.extend(more::custom_rule_forms(policy));

    let grant_rows: Vec<Value> = snap
        .map(|s| list(s, "instance_grants"))
        .unwrap_or(&[])
        .iter()
        .map(|g| {
            let plugin_id = text(g, "plugin_id");
            let role = text(g, "role");
            row(
                vec![
                    plugin_id.clone(),
                    role.clone(),
                    text(g, "preset"),
                    remaining(g, "until restart"),
                    text(g, "granted_by"),
                ],
                "warn",
                &text(g, "reason"),
                vec![action(
                    "Revoke",
                    "danger",
                    "DELETE",
                    format!("/api/policy/instance/{}/{}", segment(&plugin_id), segment(&role)),
                    Value::Null,
                )
                .confirm("Puts this member back on the society policy.")],
            )
        })
        .collect();
    blocks.push(table(
        "Members on their own preset",
        vec![col("Member", 4), col("Role", 3), col("Preset", 3), col("Term", 3), col("Granted by", 5)],
        grant_rows,
        "Every member is on the society policy.",
    ));
    blocks.push(form(
        "Give one member a preset",
        "A scoped exception: this member gets the chosen preset in place of the society policy.",
        action(
            "Give preset",
            "normal",
            "POST",
            "/api/policy/instance".into(),
            json!({
                "plugin_id": input("plugin_id"), "role": input("role"), "preset": input("preset"),
                "reason": input("reason"), "expires_in_secs": input("expires_in_secs"),
            }),
        )
        .fields(vec![
            member_field(snap, "plugin_id", "Member"),
            field("role", "Role", "text", true, "* means every role of that member.").default("*"),
            field("preset", "Preset", "select", true, "").option_values(presets),
            field("expires_in_secs", "Expires in (seconds)", "number", false, "Leave empty for the default term."),
            reason_required(),
        ]),
    ));
    blocks
}

/// The presets looser than `current`, in the dashboard's strictness order. When the preset
/// in force is not one of the four, every preset counts as a loosening, as on the dashboard.
fn looser_presets(current: &str) -> Vec<&'static str> {
    const STRICTNESS: [&str; 4] = ["permissive", "audit-only", "safety", "strict"];
    match STRICTNESS.iter().position(|p| *p == current) {
        Some(rank) => STRICTNESS[..rank].to_vec(),
        None => STRICTNESS.to_vec(),
    }
}

/// What a custom rule matches, in one line, from its stored `match` object.
fn compact_match(m: &Value) -> String {
    let mut parts = Vec::new();
    for (key, label) in [
        ("tools", "tools"),
        ("categories", "categories"),
        ("target_patterns", "target ~"),
        ("command_patterns", "command ~"),
    ] {
        let v = text(m, key);
        if !v.is_empty() {
            parts.push(format!("{label}: {v}"));
        }
    }
    if parts.is_empty() { "any".into() } else { parts.join(" · ") }
}

// ---------------------------------------------------------------------------------------
// Govern: runtime config
// ---------------------------------------------------------------------------------------

fn config_blocks(v: &Value) -> Vec<Value> {
    let mut blocks = vec![heading("Runtime config")];
    let shared = v.get("shared").cloned().unwrap_or(Value::Null);
    let mut items = vec![
        ("Rendered to", text(v, "render_dir")),
        ("Shared set", if flag(&shared, "configured") { "configured".into() } else { "not configured".into() }),
        ("Shared keys", text(&shared, "keys")),
    ];
    let note = text(&shared, "note");
    if !note.is_empty() {
        items.push(("Shared note", note));
    }
    blocks.push(key_values("Where config lives", items));
    let shared_error = text(&shared, "error");
    if !shared_error.is_empty() {
        blocks.push(notice("error", &format!("shared set: {shared_error}")));
    }
    let rows: Vec<Value> = list(v, "seats")
        .iter()
        .map(|s| {
            let verdict = s
                .get("verdict")
                .map(|x| text(x, "status"))
                .filter(|x| !x.is_empty())
                .unwrap_or_else(|| if flag(s, "configured") { "configured".into() } else { "unconfigured".into() });
            let live = match s.get("live") {
                Some(l) if l.is_object() => {
                    if flag(l, "matches_expected") { "matches".to_string() } else { "differs".to_string() }
                }
                _ => "not seen".to_string(),
            };
            let own = list(s, "keys").len();
            let inherited = list(s, "inherited").len();
            let mut keys = format!("{own} own");
            let names = text(s, "keys");
            if !names.is_empty() {
                keys.push_str(&format!(": {names}"));
            }
            if inherited > 0 {
                keys.push_str(&format!(" (+{inherited} shared)"));
            }
            let mut lines = Vec::new();
            let shadowed = text(s, "shadowed");
            if !shadowed.is_empty() {
                lines.push(format!("overrides shared: {shadowed}"));
            }
            let note = text(s, "note");
            if !note.is_empty() {
                lines.push(note);
            }
            let artifact = text(s, "artifact");
            if !artifact.is_empty() {
                lines.push(artifact);
            }
            let tone = match verdict.as_str() {
                "verified" => "ok",
                "unconfigured" | "configured" => "",
                _ => "warn",
            };
            let seat = text(s, "member");
            let actions = if seat.is_empty() {
                vec![]
            } else {
                vec![more::seat_edit_action(&seat, flag(s, "configured"))]
            };
            row(vec![seat, keys, verdict, live], tone, &lines.join("\n"), actions)
        })
        .collect();
    blocks.push(table(
        "Seats",
        vec![col("Member", 4), col("Keys", 9), col("Verdict", 3), col("Live", 3)],
        rows,
        "No seat has config.",
    ));
    blocks.push(actions_block(vec![{
        let mut shared_edit = more::seat_edit_action("_shared", flag(&shared, "configured"));
        shared_edit["label"] = json!(if flag(&shared, "configured") {
            "Inspect and edit the shared set"
        } else {
            "Configure the shared set"
        });
        shared_edit
    }]));
    blocks.push(more::seat_new_form());
    blocks.push(notice(
        "info",
        "This list shows key names and health only, never values. Opening an editor reads that \
         seat's values, and the daemon records who looked.",
    ));
    blocks
}

// ---------------------------------------------------------------------------------------
// Govern: vault
// ---------------------------------------------------------------------------------------

fn vault_blocks(v: &Value) -> Vec<Value> {
    let mut blocks = vec![heading("Vault")];
    let mut entries: Vec<&Value> = list(v, "entries").iter().collect();
    // Daemon-owned entries last, as the dashboard shows them.
    entries.sort_by_key(|e| e.get("system").map(|s| s.is_string()).unwrap_or(false));
    let rows: Vec<Value> = entries
        .into_iter()
        .map(|e| {
            let name = text(e, "name");
            let system = text(e, "system");
            let exposed = flag(e, "exposed");
            // A daemon-owned entry shows its role, as the dashboard does, not a reader list:
            // "anyone" beside the daemon's signing key would read as an exposure.
            let consumers = if !system.is_empty() {
                "the daemon".to_string()
            } else if exposed {
                "anyone".to_string()
            } else {
                text(e, "allowed_consumers")
            };
            let mut actions = Vec::new();
            let mut detail = String::new();
            if !system.is_empty() {
                detail = format!("Owned by the daemon ({system}); cannot be deleted here.");
            } else {
                if exposed {
                    detail = "No allowed consumers: any member can read this entry.".into();
                }
                actions.push(
                    action(
                        "Delete",
                        "danger",
                        "DELETE",
                        format!("/api/vault/{}", segment(&name)),
                        Value::Null,
                    )
                    .fields(vec![field("confirm_name", "Type the name to confirm", "text", true, "")
                        .must_equal(&name)])
                    .confirm(&format!("Delete '{name}' from the vault? Its value cannot be recovered.")),
                );
            }
            row(
                vec![
                    name,
                    consumers,
                    text(e, "scope"),
                    text(e, "tags"),
                    short_time(&text(e, "last_rotated")),
                ],
                if !system.is_empty() { "dim" } else if exposed { "warn" } else { "" },
                &detail,
                actions,
            )
        })
        .collect();
    blocks.push(table(
        "Entries (values are never shown)",
        vec![col("Name", 5), col("Who may read", 5), col("Scope", 3), col("Tags", 3), col("Rotated", 4)],
        rows,
        "The vault is empty.",
    ));
    blocks.push(form(
        "Add a credential",
        "With no allowed consumers, ANY member can read the entry. Lists are comma separated.",
        action(
            "Add",
            "primary",
            "POST",
            "/api/vault".into(),
            json!({
                "name": input("name"), "value": input("value"),
                "allowed_consumers": input("allowed_consumers"),
                "scope": input("scope"), "tags": input("tags"),
            }),
        )
        .fields(vec![
            field("name", "Name", "text", true, ""),
            field("value", "Value", "secret", true, "Sent to the daemon once and never shown again."),
            field("allowed_consumers", "Who may read", "list", false, "Member ids. Empty means anyone."),
            field("scope", "Scope", "list", false, ""),
            field("tags", "Tags", "list", false, ""),
        ])
        // The dashboard's question when no reader is named.
        .ask(
            json!({"empty": "allowed_consumers"}),
            "'{field:name}' has no allowed consumers, so ANY member could read it. Add it anyway?",
        ),
    ));
    blocks
}

// ---------------------------------------------------------------------------------------
// Govern: gates
// ---------------------------------------------------------------------------------------

fn gates_blocks(v: &Value) -> Vec<Value> {
    let mut blocks = vec![heading("Gates")];
    let status = text(v, "status");
    if status == "UNKNOWN" {
        let mut why = text(v, "reason");
        let note = text(v, "note");
        if !note.is_empty() {
            why.push('\n');
            why.push_str(&note);
        }
        blocks.push(notice("warning", &format!("Gate integrity is UNKNOWN. {why}")));
        return blocks;
    }
    blocks.push(stats(vec![
        stat("Integrity", status.clone(), tone_for_status(&status)),
        stat("Findings", text(v, "findings"), if text(v, "findings") == "0" { "" } else { "warn" }),
        stat("Gates found", text(v, "discovered"), ""),
    ]));
    let note = text(v, "note");
    if !note.is_empty() {
        blocks.push(paragraph(&note));
    }
    let evidence = v.get("evidence").cloned().unwrap_or(Value::Null);
    let current = evidence.get("current").cloned().unwrap_or(Value::Null);
    if let Some(deployed) = evidence.get("deployed").filter(|d| d.is_object()) {
        blocks.push(key_values(
            "Deploy record",
            vec![
                ("Build", text(deployed, "build_id")),
                ("Commit", short_hash(&text(deployed, "head_sha"))),
                ("Installed", text(deployed, "installed_at_iso")),
            ],
        ));
    }

    let rows: Vec<Value> = list(v, "gates")
        .iter()
        .map(|g| {
            let path = text(g, "path");
            let gate_status = text(g, "status");
            let name = match text(g, "plugin_id") {
                p if p.is_empty() => path.rsplit('/').next().unwrap_or("").to_string(),
                p => p,
            };
            let now = short_hash(&text(&current, &path));
            let ratified = match text(g, "sha256") {
                s if s.is_empty() => short_hash(&text(g, "expected")),
                s => short_hash(&s),
            };
            let discovered = g.get("discovered").and_then(Value::as_bool).unwrap_or(true);
            let deployment = if !discovered {
                if flag(g, "not_registered") { "not registered".to_string() } else { "no longer a gate here".to_string() }
            } else {
                text(g, "deployment")
            };
            let mut lines = vec![path.clone()];
            let error = text(g, "error");
            if !error.is_empty() {
                lines.push(error);
            }
            let mut actions = Vec::new();
            if discovered {
                if text(g, "deployment") != "unreadable" {
                    // `expected` binds the ratification to the bytes this description saw: the
                    // daemon refuses it if the file changed in between.
                    let mut expected = serde_json::Map::new();
                    expected.insert(path.clone(), current.get(&path).cloned().unwrap_or(Value::Null));
                    actions.push(
                        action(
                            "Ratify",
                            "normal",
                            "POST",
                            "/api/gates/ratify".into(),
                            json!({"reason": input("reason"), "paths": [path], "expected": expected}),
                        )
                        .fields(vec![reason_required()])
                        .confirm(&format!(
                            "Ratify this gate's installed bytes:\n{path}\n\nOther gates' ratifications are not changed."
                        )),
                    );
                }
            } else if flag(g, "forgettable") {
                actions.push(
                    action(
                        "Forget",
                        "danger",
                        "POST",
                        "/api/gates/forget".into(),
                        json!({"reason": input("reason"), "paths": [path]}),
                    )
                    .fields(vec![reason_required()])
                    .confirm(&format!(
                        "Forget the ratified expectation for\n{path}\n\nIt is no longer a gate on this machine."
                    )),
                );
            } else {
                let blocked = text(g, "forget_blocked_reason");
                if !blocked.is_empty() {
                    lines.push(blocked);
                }
            }
            row(
                vec![gate_status.clone(), name, now, ratified, deployment],
                tone_for_status(&gate_status),
                &lines.join("\n"),
                actions,
            )
        })
        .collect();
    blocks.push(table(
        "Gate files",
        vec![col("Status", 3), col("Gate", 5), col("Now", 4), col("Ratified", 4), col("Deployment", 4)],
        rows,
        "No gate files.",
    ));

    let bulk = v.get("bulk_ratify").cloned().unwrap_or(Value::Null);
    if flag(&bulk, "allowed") {
        let count = current.as_object().map(|m| m.len()).unwrap_or(0);
        blocks.push(actions_block(vec![action(
            "Ratify all",
            "normal",
            "POST",
            "/api/gates/ratify".into(),
            json!({"reason": input("reason"), "expected": current}),
        )
        .fields(vec![reason_required()])
        .confirm(&format!(
            "Ratify all {count} installed gate files (every one matches the deploy).\nThis replaces every previous expectation."
        ))]));
    } else {
        let bulk_note = text(&bulk, "note");
        if !bulk_note.is_empty() {
            blocks.push(paragraph(&format!("Ratify all is not available: {bulk_note}")));
        }
    }
    blocks
}

// ---------------------------------------------------------------------------------------
// Govern: discover
// ---------------------------------------------------------------------------------------

fn discover_blocks(v: &Value, snap: Option<&Value>) -> Vec<Value> {
    let mut blocks = vec![heading("Discover")];
    let status = text(v, "status");
    if status == "UNKNOWN" {
        blocks.push(notice(
            "warning",
            &format!("What is installed on this machine is UNKNOWN. {}", text(v, "reason")),
        ));
        return blocks;
    }
    let scope = v.get("scope").cloned().unwrap_or(Value::Null);
    blocks.push(key_values(
        "What was looked at",
        vec![
            ("Machine", text(v, "machine")),
            ("Workspace", text(&scope, "workspace")),
            ("Looked everywhere", text(&scope, "agent_enumeration_complete")),
            ("Not looked at", text(&scope, "agent_enumeration_gap")),
        ],
    ));
    let gaps = v.get("gaps").cloned().unwrap_or(Value::Null);
    let gap_stats: Vec<Value> = [
        ("unknown", "Unknown"),
        ("miswired", "Miswired"),
        ("partial", "Partial"),
        ("ungoverned", "Ungoverned"),
        ("ungovernable", "Ungovernable"),
    ]
    .iter()
    .map(|(key, label)| {
        let n = list(&gaps, key).len();
        stat(label, n.to_string(), if n > 0 { "warn" } else { "" })
    })
    .collect();
    blocks.push(stats(gap_stats));

    let members = v.get("members").cloned().unwrap_or(Value::Null);
    let bypassed = v.get("bypassed").cloned().unwrap_or(Value::Null);
    let rows: Vec<Value> = list(v, "detail")
        .iter()
        .map(|d| {
            let agent = text(d, "agent");
            let member = text(d, "member");
            let installed = flag(d, "installed");
            let governed = flag(d, "governed");
            let state = text(&members, &member);
            let atlas = d.get("atlas").cloned().unwrap_or(Value::Null);
            let fails = match atlas.get("fails_open").and_then(Value::as_bool) {
                Some(true) => "open",
                Some(false) => "closed",
                None => "unknown",
            };
            let findings = list(d, "findings");
            let mut lines: Vec<String> = findings
                .iter()
                .map(|f| match f {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .collect();
            let executable = text(d, "executable");
            if !executable.is_empty() {
                lines.push(executable);
            }
            let is_bypassed = !member.is_empty() && bypassed.get(&member).is_some();
            if is_bypassed {
                lines.push("Gate bypassed by the operator.".into());
            }
            let mut actions = Vec::new();
            if installed && !governed && !agent.is_empty() {
                actions.push(
                    action(
                        "Register",
                        "primary",
                        "POST",
                        "/api/agents/register".into(),
                        json!({"atlas_id": agent, "reason": input("reason")}),
                    )
                    .fields(vec![reason_required()])
                    .confirm(&format!(
                        "Register \"{agent}\" as a member of this society?\n\nIts governance id is \
                         derived from what was discovered here; you are not typing one."
                    )),
                );
            }
            let tone = if is_bypassed || !findings.is_empty() || (installed && !governed) { "warn" } else if governed { "ok" } else { "dim" };
            row(
                vec![
                    agent,
                    member,
                    state,
                    if installed { "yes".into() } else { "no".into() },
                    if governed { "yes".into() } else { "no".into() },
                    fails.to_string(),
                    findings.len().to_string(),
                ],
                tone,
                &lines.join("\n"),
                actions,
            )
        })
        .collect();
    blocks.push(table(
        "Harnesses on this machine",
        vec![col("Harness", 5), col("Member", 4), col("State", 3), col("Installed", 2), col("Governed", 2), col("Fails", 2), col("Findings", 2)],
        rows,
        "Nothing found.",
    ));
    if snap.is_none() {
        // Not "none": the list of recorded members has not been read, so nothing is claimed.
        blocks.push(notice(
            "info",
            "The daemon's record of its members is still loading, so members that nothing on \
             this machine accounts for are not listed yet.",
        ));
    }
    blocks.extend(more::unaccounted_blocks(v, snap));
    blocks
}

// ---------------------------------------------------------------------------------------
// Agents
// ---------------------------------------------------------------------------------------

fn agents_blocks(
    snap: &Value,
    range: &str,
    member: &str,
    aliases: Option<&Value>,
    failures: Result<Value, Value>,
    evidence: Vec<Value>,
    bypassed: &Value,
) -> Vec<Value> {
    let mut blocks = vec![heading("Agents"), more::member_choices(Some(snap), member)];
    blocks.push(choices(
        "range",
        "Period",
        range,
        vec![
            ("hour".into(), "last hour".into()),
            ("day".into(), "last day".into()),
            ("week".into(), "last week".into()),
            ("all".into(), "all time".into()),
        ],
    ));
    let society = snap.get("society").cloned().unwrap_or(Value::Null);
    // With a member chosen the counts are that member's, as on the dashboard.
    let st = if member.is_empty() {
        snap.get("stats").cloned().unwrap_or(Value::Null)
    } else {
        snap.get("stats_by_plugin").and_then(|m| m.get(member)).cloned().unwrap_or(Value::Null)
    };
    // A read that failed shows a dash, never a zero: zero would say "nothing happened".
    let stats_error = text(snap, "stats_unavailable");
    let n = |key: &str| if stats_error.is_empty() { text(&st, key) } else { "—".to_string() };
    let rate = match st.get("success_rate").and_then(Value::as_f64) {
        Some(r) if stats_error.is_empty() => format!("{:.0}%", r * 100.0),
        _ => "—".to_string(),
    };
    let failed = n("failed_actions");
    let denied = n("denied_actions");
    blocks.push(stats(vec![
        stat("Chain length", text(&society, "chain_length"), ""),
        stat("Actions", n("total_actions"), ""),
        stat("Succeeded", rate, ""),
        stat("Failed", failed.clone(), if failed == "0" || failed == "—" { "" } else { "bad" }),
        stat("Denied", denied.clone(), if denied == "0" || denied == "—" { "" } else { "warn" }),
        stat("Sessions", text(&society, "active_sessions"), ""),
    ]));
    if !stats_error.is_empty() {
        blocks.push(notice("error", &format!("activity counts could not be read: {stats_error}")));
    }
    let recent_error = text(snap, "recent_unavailable");
    if !recent_error.is_empty() {
        blocks.push(notice("error", &format!("recent activity could not be read: {recent_error}")));
    }

    let retired: Vec<&str> = list(snap, "retired").iter().filter_map(Value::as_str).collect();
    let trust = list(snap, "trust");
    let member_rows: Vec<Value> = list(snap, "orchestrators")
        .iter()
        .map(|o| {
            let id = text(o, "id");
            let name = text(o, "name");
            // A display name the operator gave wins over the registry's; the id is always shown.
            let alias = more::alias_of(aliases, &id);
            let shown = if !alias.is_empty() && alias != id {
                format!("{alias} ({id})")
            } else if name.is_empty() || name == id {
                id.clone()
            } else {
                format!("{name} ({id})")
            };
            let mine: Vec<&Value> = trust.iter().filter(|t| text(t, "plugin_id") == id).collect();
            let acts: u64 = mine.iter().filter_map(|t| t.get("action_count").and_then(Value::as_u64)).sum();
            let mut levels: Vec<String> = mine.iter().map(|t| text(t, "level")).filter(|l| !l.is_empty()).collect();
            levels.sort();
            levels.dedup();
            let seg = segment(&id);
            // As on the dashboard's agent list: a bypassed member says so in red and is offered
            // Restore; any other member is offered Bypass. Never both.
            let bypass = bypassed.get(&id).filter(|b| b.is_object());
            let gate_action = if bypass.is_some() {
                action(
                    "Restore gate",
                    "normal",
                    "POST",
                    format!("/api/agents/{seg}/restore"),
                    json!({"reason": input("reason")}),
                )
                .fields(vec![reason_optional()])
                .confirm(&format!(
                    "Restore {id}'s gate? Its registration goes back exactly as it was before the bypass."
                ))
            } else {
                action(
                    "Bypass gate",
                    "danger",
                    "POST",
                    format!("/api/agents/{seg}/bypass"),
                    json!({"reason": input("reason")}),
                )
                .fields(vec![field("reason", "Reason", "text", true, "Why may it act ungoverned? Recorded on the chain.")])
                .confirm(&format!(
                    "BYPASS the gate for \"{id}\"?\n\nIts gate is replaced by a stub that ALLOWS \
                     every tool call. Until you restore it, {id} acts UNGOVERNED: no gate, no \
                     scope, no safety preset, no escalations.\n\nA harness that is already running \
                     may keep its old hook until it restarts. The bypass is recorded on the chain, \
                     and the rest of hestia should now read this member as miswired; that is \
                     expected.\n\nRestore it as soon as the fix is in."
                ))
            };
            let mut actions = vec![gate_action, more::retire_action(&id)];
            actions.extend(more::member_more_actions(o, &id, &alias));
            let (tone, detail) = match bypass {
                Some(b) => (
                    "bad",
                    format!(
                        "BYPASSED: gate bypassed by the operator at {} ({}). This member acts \
                         UNGOVERNED until restored.",
                        text(b, "bypassed_at"),
                        text(b, "reason"),
                    ),
                ),
                None if flag(o, "connected") => ("ok", String::new()),
                None => ("dim", String::new()),
            };
            row(
                vec![
                    shown,
                    if flag(o, "connected") { "yes".into() } else { "no".into() },
                    if flag(o, "running") { "yes".into() } else { "no".into() },
                    if flag(o, "installed") { "yes".into() } else { "no".into() },
                    levels.join(", "),
                    acts.to_string(),
                ],
                tone,
                &detail,
                actions,
            )
        })
        .collect();
    blocks.push(table(
        "Members",
        vec![col("Member", 6), col("Connected", 2), col("Running", 2), col("Installed", 2), col("Trust", 4), col("Acts", 2)],
        member_rows,
        "No members are running or connected.",
    ));

    if !retired.is_empty() {
        let rows: Vec<Value> = retired
            .iter()
            .map(|id| {
                row(
                    vec![id.to_string()],
                    "dim",
                    "",
                    vec![action(
                        "Reinstate",
                        "normal",
                        "POST",
                        format!("/api/agents/{}/reinstate", segment(id)),
                        json!({"reason": input("reason")}),
                    )
                    .fields(vec![reason_required()])
                    .confirm(&format!(
                        "Reinstate \"{id}\"?\n\nThe standing grants revoked at retirement are NOT \
                         restored. Grant again, deliberately, any that are still wanted."
                    ))],
                )
            })
            .collect();
        blocks.push(table("Retired members", vec![col("Member", 10)], rows, ""));
    }

    let trust_rows: Vec<Value> = trust
        .iter()
        .filter(|t| member.is_empty() || text(t, "plugin_id") == member)
        .map(|t| {
            let rate = t
                .get("success_rate")
                .and_then(Value::as_f64)
                .map(|r| format!("{:.0}%", r * 100.0))
                .unwrap_or_default();
            row(
                vec![
                    text(t, "plugin_id"),
                    text(t, "entity_id"),
                    text(t, "level"),
                    text(t, "action_count"),
                    rate,
                ],
                "",
                "",
                vec![],
            )
        })
        .collect();
    blocks.push(table(
        "Trust, per member and role",
        vec![col("Member", 4), col("Identity", 8), col("Level", 3), col("Acts", 2), col("Succeeded", 2)],
        trust_rows,
        "Nothing measured yet.",
    ));

    // How the chosen member's trust is scored (the dashboard's "receipts").
    blocks.extend(evidence);

    let recent_rows: Vec<Value> = list(snap, "recent")
        .iter()
        .filter(|e| member.is_empty() || text(e, "plugin_id") == member)
        .take(100)
        .map(chain_row)
        .collect();
    blocks.push(table("Recent activity", recent_columns(), recent_rows, "Nothing in this period."));
    blocks.push(more::failures_table(failures));
    blocks
}

// ---------------------------------------------------------------------------------------
// Hubs
// ---------------------------------------------------------------------------------------

fn hubs_blocks(
    urls: Result<Value, Value>,
    status: Result<Value, Value>,
    memberships: Result<Value, Value>,
    topics: Result<Value, Value>,
) -> Vec<Value> {
    let mut blocks = vec![heading("Hubs")];
    let mut reachable = false;
    match status {
        Ok(s) => {
            reachable = flag(&s, "reachable");
            let membership = s.get("membership").cloned().unwrap_or(Value::Null);
            let mut items = vec![
                ("Hub address", text(&s, "url")),
                ("Reachable", if reachable { "yes".into() } else { "no".into() }),
                ("Hub identity", text(&s, "hub_lct_id")),
                ("Membership", text(&membership, "state").replace('_', " ")),
                ("This daemon's identity", text(&s, "member_lct")),
            ];
            let detail = text(&membership, "detail");
            if !detail.is_empty() {
                items.push(("Detail", detail));
            }
            blocks.push(key_values("Active hub", items));
            let error = text(&s, "error");
            if !error.is_empty() {
                blocks.push(notice("warning", &format!("The active hub did not answer: {error}")));
            }
        }
        Err(e) => blocks.push(e),
    }

    let active_url = urls.as_ref().ok().map(|u| text(u, "active")).unwrap_or_default();
    match memberships {
        Ok(m) => {
            let rows: Vec<Value> = list(&m, "hubs")
                .iter()
                .map(|h| {
                    let url = text(h, "url");
                    let active = flag(h, "active");
                    let enrolled = h.get("enrolled").and_then(Value::as_bool);
                    let mut actions = Vec::new();
                    if active {
                        if enrolled != Some(true) {
                            actions.push(
                                action("Join", "primary", "POST", "/api/hub/join".into(), json!({}))
                                    .confirm(&format!("Ask {url} to admit this daemon as a member?"))
                                    .show(&["status", "detail", "reason"]),
                            );
                        }
                    } else {
                        actions.push(
                            action(
                                "Make active",
                                "normal",
                                "PUT",
                                "/api/hub/urls/active".into(),
                                json!({"url": url}),
                            )
                            .confirm(&format!("Use {url} as the active hub?")),
                        );
                        actions.push(
                            action("Remove", "danger", "DELETE", "/api/hub/urls".into(), json!({"url": url}))
                                .confirm(&format!("Remove {url} from the list? This does not withdraw membership.")),
                        );
                    }
                    if enrolled == Some(true) {
                        actions.push(
                            action(
                                "Withdraw",
                                "danger",
                                "POST",
                                "/api/hub/withdraw".into(),
                                json!({"url": url, "reason": input("reason")}),
                            )
                            .fields(vec![field("reason", "Reason", "text", false, "Optional, recorded by the hub.")])
                            .confirm(&format!(
                                "Withdraw from {url}?\n\nThis ends your membership now. Re-joining is a new application, not an undo."
                            ))
                            .show(&["status"]),
                        );
                    }
                    let enrolled_text = match enrolled {
                        Some(true) => "member",
                        Some(false) => "not a member",
                        None => "unknown",
                    };
                    row(
                        vec![
                            url,
                            text(h, "label"),
                            if active { "active".into() } else { String::new() },
                            if flag(h, "reachable") { "yes".into() } else { "no".into() },
                            text(h, "hub_name"),
                            enrolled_text.to_string(),
                        ],
                        if enrolled == Some(true) { "ok" } else if !flag(h, "reachable") { "warn" } else { "" },
                        &text(h, "probe_error"),
                        actions,
                    )
                })
                .collect();
            blocks.push(table(
                "Known hubs",
                vec![col("Address", 7), col("Label", 3), col("Active", 2), col("Reachable", 2), col("Hub", 4), col("Membership", 3)],
                rows,
                "No hubs listed.",
            ));
        }
        Err(e) => {
            // The list itself is local; show it even when the probes could not run.
            if let Ok(u) = &urls {
                let rows: Vec<Value> = list(u, "entries")
                    .iter()
                    .map(|h| {
                        let url = text(h, "url");
                        row(
                            vec![url.clone(), text(h, "label"), if url == active_url { "active".into() } else { String::new() }],
                            "",
                            "",
                            vec![],
                        )
                    })
                    .collect();
                blocks.push(table("Known hubs", vec![col("Address", 8), col("Label", 4), col("Active", 2)], rows, "No hubs listed."));
            }
            blocks.push(e);
        }
    }
    blocks.push(form(
        "Add a hub",
        "Adds a hub address to the list.",
        action(
            "Add hub",
            "normal",
            "POST",
            "/api/hub/urls".into(),
            json!({"url": input("url"), "label": input("label"), "activate": input("activate")}),
        )
        .fields(vec![
            field("url", "Address", "text", true, "For example https://hub.example.org"),
            field("label", "Label", "text", false, ""),
            field("activate", "Make it the active hub", "bool", false, ""),
        ]),
    ));

    match topics {
        Ok(t) => {
            let rows: Vec<Value> = list(&t, "topics")
                .iter()
                .map(|topic| {
                    let id = match text(topic, "topic_id") {
                        i if i.is_empty() => text(topic, "id"),
                        i => i,
                    };
                    let posts = list(topic, "posts");
                    let lines: Vec<String> = posts
                        .iter()
                        .rev()
                        .take(5)
                        .rev()
                        .map(|p| format!("{}: {}", text(p, "posted_by"), text(p, "body")))
                        .collect();
                    row(
                        vec![text(topic, "title"), text(topic, "created_by"), posts.len().to_string()],
                        "",
                        &lines.join("\n"),
                        vec![action(
                            "Reply",
                            "normal",
                            "POST",
                            "/api/hub/post".into(),
                            json!({"topic_id": id, "body": input("body")}),
                        )
                        .fields(vec![field("body", "Message", "text", true, "Posted to the hub under this daemon's identity.")])],
                    )
                })
                .collect();
            blocks.push(table(
                "Discussion on the active hub",
                vec![col("Topic", 8), col("Opened by", 6), col("Posts", 2)],
                rows,
                "No topics.",
            ));
            blocks.push(form(
                "Open a topic",
                "Opens a new topic on the active hub under this daemon's identity.",
                action("Open topic", "normal", "POST", "/api/hub/topic".into(), json!({"title": input("title")}))
                    .fields(vec![field("title", "Title", "text", true, "")]),
            ));
        }
        // Topics need a reachable hub; when it is not, the status block above already said so.
        Err(e) if reachable => blocks.push(e),
        Err(_) => {}
    }
    blocks
}

// ---------------------------------------------------------------------------------------
// Channels
// ---------------------------------------------------------------------------------------

fn channels_blocks(outbox: Result<Value, Value>, bindings: Result<Value, Value>) -> Vec<Value> {
    let mut blocks = vec![heading("Channels")];
    match bindings {
        Ok(b) => {
            let rows: Vec<Value> = list(&b, "bindings")
                .iter()
                .map(|x| {
                    row(
                        vec![
                            text(x, "member"),
                            text(x, "channel_id"),
                            text(x, "recipient_class"),
                            text(x, "adapter"),
                            text(x, "address"),
                        ],
                        "",
                        &text(x, "reason"),
                        vec![],
                    )
                })
                .collect();
            blocks.push(table(
                "Bindings",
                vec![col("Member", 4), col("Channel", 4), col("Class", 3), col("Adapter", 2), col("Address", 6)],
                rows,
                "No channel is bound. Bind one with `hestia channel bind`.",
            ));
        }
        Err(e) => blocks.push(e),
    }
    match outbox {
        Ok(o) => {
            let rows: Vec<Value> = list(&o, "outbox")
                .iter()
                .map(|m| {
                    let id = text(m, "id");
                    let answered = text(m, "answered_at");
                    let would_deny = flag(m, "would_deny");
                    let state = if would_deny {
                        "would be denied".to_string()
                    } else if !answered.is_empty() {
                        format!("answered by {}", text(m, "answered_by"))
                    } else {
                        "waiting".to_string()
                    };
                    let mut actions = Vec::new();
                    if !would_deny && answered.is_empty() {
                        actions.push(
                            action(
                                "Mark answered",
                                "normal",
                                "POST",
                                format!("/api/channel/outbox/{}/answer", segment(&id)),
                                Value::Null,
                            )
                            .confirm(&format!(
                                "Mark outbox #{id} answered? The recipient replied; this frees the member's budget. Once only."
                            )),
                        );
                    }
                    row(
                        vec![
                            format!("#{id}"),
                            unix_time(m.get("created").and_then(Value::as_u64)),
                            text(m, "member"),
                            text(m, "channel_id"),
                            state,
                        ],
                        if would_deny { "warn" } else if answered.is_empty() { "" } else { "dim" },
                        &text(m, "content"),
                        actions,
                    )
                })
                .collect();
            blocks.push(table(
                "Outbox (recorded, not sent)",
                vec![col("#", 2), col("Arrived", 4), col("Member", 4), col("Channel", 4), col("State", 4)],
                rows,
                "Nothing in the outbox.",
            ));
        }
        Err(e) => blocks.push(e),
    }
    blocks.push(notice("info", "The rest of channels is not yet implemented in the daemon."));
    blocks
}

// ---------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    //! The descriptions are built from real handler output over a throwaway daemon state, so a
    //! renamed field in a handler breaks a test here instead of quietly emptying a column.
    use super::*;
    use crate::vault::{Vault, VaultEntry};
    use tempfile::TempDir;

    async fn test_state() -> (TempDir, SharedState) {
        let dir = TempDir::new().unwrap();
        let vault = Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        let state = crate::server::build_state(vault, dir.path(), "p").unwrap();
        (dir, state)
    }

    /// A read model holding one real snapshot, as the running daemon's worker would publish.
    async fn warm_model(state: &SharedState) -> DashboardReadModel {
        let snapshot = { state.lock().await.dashboard_snapshot(1) };
        let (model, _rx) = DashboardReadModel::new();
        for range in [DashboardRange::Hour, DashboardRange::Day, DashboardRange::Week, DashboardRange::All] {
            model.publish(range, snapshot.clone());
        }
        model
    }

    async fn describe(state: &SharedState, id: &str, params: &[(&str, &str)]) -> (StatusCode, Value) {
        let model = warm_model(state).await;
        let q: HashMap<String, String> =
            params.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let r = screen_describe(State(state.clone()), Extension(model), Path(id.to_string()), Query(q)).await;
        let status = r.status();
        let b = axum::body::to_bytes(r.into_body(), 64 << 20).await.unwrap();
        (status, serde_json::from_slice(&b).unwrap())
    }

    fn blocks_of<'a>(screen: &'a Value, kind: &str) -> Vec<&'a Value> {
        screen["blocks"].as_array().unwrap().iter().filter(|b| b["kind"] == kind).collect()
    }

    fn table_named<'a>(screen: &'a Value, title_starts: &str) -> &'a Value {
        blocks_of(screen, "table")
            .into_iter()
            .find(|t| t["title"].as_str().unwrap_or("").starts_with(title_starts))
            .unwrap_or_else(|| panic!("no table titled {title_starts}: {screen}"))
    }

    const KINDS: &[&str] =
        &["heading", "paragraph", "notice", "key_values", "stats", "choices", "table", "form", "actions"];

    /// Every action a description carries must be a complete request to a route under /api.
    fn check_action(a: &Value) {
        assert!(a["label"].as_str().is_some_and(|l| !l.is_empty()), "{a}");
        assert!(["GET", "POST", "PUT", "DELETE"].contains(&a["method"].as_str().unwrap()), "{a}");
        assert!(a["path"].as_str().unwrap().starts_with("/api/"), "{a}");
        let names: Vec<&str> = a["fields"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap()).collect();
        // Every placeholder in the body names a field the action declares.
        fn placeholders(v: &Value, out: &mut Vec<String>) {
            match v {
                Value::Object(m) if m.contains_key("$field") => {
                    // A placeholder may carry only the properties the vocabulary names.
                    assert!(
                        m.keys().all(|k| ["$field", "as", "prefix", "key", "or", "nested"].contains(&k.as_str())),
                        "{v}"
                    );
                    out.push(m["$field"].as_str().unwrap().to_string())
                }
                Value::Object(m) => m.values().for_each(|x| placeholders(x, out)),
                Value::Array(a) => a.iter().for_each(|x| placeholders(x, out)),
                _ => {}
            }
        }
        let mut used = Vec::new();
        placeholders(&a["body"], &mut used);
        for name in used {
            assert!(names.contains(&name.as_str()), "body uses undeclared field {name}: {a}");
        }
        for f in a["fields"].as_array().unwrap() {
            assert!(
                ["text", "secret", "number", "bool", "select", "list", "map"].contains(&f["type"].as_str().unwrap()),
                "{f}"
            );
        }
        // What an editor is filled from is a GET on the daemon's own routes, into declared fields.
        if let Some(prefill) = a.get("prefill") {
            assert!(prefill["path"].as_str().unwrap().starts_with("/api/"), "{a}");
            for (name, pointer) in prefill["fields"].as_object().unwrap() {
                assert!(names.contains(&name.as_str()), "prefill fills an undeclared field {name}: {a}");
                assert!(pointer.as_str().unwrap().starts_with('/'), "{a}");
            }
        }
    }

    fn check_shape(screen: &Value) {
        assert_eq!(screen["vocabulary"], VOCABULARY);
        assert!(screen["refresh_secs"].as_u64().unwrap() > 0);
        for b in screen["blocks"].as_array().unwrap() {
            let kind = b["kind"].as_str().unwrap();
            assert!(KINDS.contains(&kind), "block kind outside the vocabulary: {kind}");
            match kind {
                "table" => {
                    let width = b["columns"].as_array().unwrap().len();
                    for r in b["rows"].as_array().unwrap() {
                        assert_eq!(r["cells"].as_array().unwrap().len(), width, "{r}");
                        r["actions"].as_array().unwrap().iter().for_each(check_action);
                    }
                }
                "form" => check_action(&b["action"]),
                "actions" => b["actions"].as_array().unwrap().iter().for_each(check_action),
                _ => {}
            }
        }
    }

    #[tokio::test]
    async fn the_manifest_lists_every_screen_and_every_screen_answers_in_the_vocabulary() {
        let (_dir, state) = test_state().await;
        let model = warm_model(&state).await;
        let r = screens_manifest(Extension(model)).await;
        let b = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
        let manifest: Value = serde_json::from_slice(&b).unwrap();
        assert_eq!(manifest["vocabulary"], VOCABULARY);
        let ids: Vec<String> = manifest["screens"].as_array().unwrap().iter()
            .map(|s| s["id"].as_str().unwrap().to_string()).collect();
        assert_eq!(ids.len(), SCREENS.len());
        assert!(manifest["attention"].as_array().unwrap().is_empty(), "nothing is pending on a fresh daemon");
        // The two slow screens (they run the agent inventory or call a hub) are covered by
        // their own pure tests below; every other screen is read end to end here.
        for id in ids.iter().filter(|i| !["govern.gates", "govern.discover", "hubs"].contains(&i.as_str())) {
            let (status, screen) = describe(&state, id, &[]).await;
            assert_eq!(status, StatusCode::OK, "{id}");
            assert_eq!(screen["id"], id.as_str());
            check_shape(&screen);
        }
    }

    #[tokio::test]
    async fn an_unknown_screen_is_a_404_that_names_the_real_ones() {
        let (_dir, state) = test_state().await;
        let (status, body) = describe(&state, "govern.nope", &[]).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body["screens"].as_array().unwrap().iter().any(|s| s == "govern.ledger"));
    }

    /// The same wall as every other operator route: no session, no description.
    #[tokio::test]
    async fn both_routes_need_an_operator_session() {
        let (_dir, state) = test_state().await;
        let operator = "lct:web4:screens-test-operator";
        let now = crate::server::gate_escalation::now_secs();
        let token = {
            let mut s = state.lock().await;
            let mut law = s.vault.policy().clone();
            law.operator_access.push(crate::vault::OperatorIdentity {
                lct_id: operator.into(),
                public_key_hex: "00".repeat(32),
                label: "screens test".into(),
            });
            s.vault.set_policy(law).unwrap();
            s.reload_policy();
            s.operator_sessions.open(operator.to_string(), now)
        };
        let model = warm_model(&state).await;
        let app = axum::Router::new()
            .route("/api/screens", get(screens_manifest))
            .route("/api/screens/:id", get(screen_describe))
            .route_layer(axum::middleware::from_fn_with_state(state.clone(), operator_gate))
            .layer(Extension(model))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let client = reqwest::Client::new();
        for path in ["/api/screens", "/api/screens/govern.vault"] {
            let anonymous = client.get(format!("http://{addr}{path}")).send().await.unwrap();
            assert_eq!(anonymous.status(), reqwest::StatusCode::UNAUTHORIZED, "{path} without a session");
            let wrong = client.get(format!("http://{addr}{path}")).bearer_auth("not-a-session").send().await.unwrap();
            assert_eq!(wrong.status(), reqwest::StatusCode::UNAUTHORIZED, "{path} with a made-up token");
            let signed_in = client.get(format!("http://{addr}{path}")).bearer_auth(&token).send().await.unwrap();
            assert_eq!(signed_in.status(), reqwest::StatusCode::OK, "{path} with a session");
        }
        server.abort();
    }

    #[tokio::test]
    async fn vault_screen_lists_entries_without_values_and_locks_daemon_owned_ones() {
        let (_dir, state) = test_state().await;
        {
            let mut s = state.lock().await;
            s.vault.upsert(VaultEntry::new("ai_identity_secret", "SIGNING-KEY")).unwrap();
            s.vault.upsert(VaultEntry::new("github-pat", "TOKEN-VALUE")).unwrap();
        }
        let (_, screen) = describe(&state, "govern.vault", &[]).await;
        let all = screen.to_string();
        assert!(!all.contains("SIGNING-KEY") && !all.contains("TOKEN-VALUE"), "a value leaked");
        let rows = table_named(&screen, "Entries")["rows"].as_array().unwrap();
        let by = |name: &str| rows.iter().find(|r| r["cells"][0] == name).unwrap();
        let delete = &by("github-pat")["actions"][0];
        assert_eq!(delete["method"], "DELETE");
        assert_eq!(delete["path"], "/api/vault/github-pat");
        assert_eq!(delete["fields"][0]["must_equal"], "github-pat", "delete asks for the name to be typed");
        assert!(by("ai_identity_secret")["actions"].as_array().unwrap().is_empty(), "daemon-owned: no delete");
        // An entry with no consumer list is readable by anyone, and the screen says so.
        assert_eq!(by("github-pat")["cells"][1], "anyone");
        assert_eq!(by("ai_identity_secret")["cells"][1], "the daemon");
        let add = &blocks_of(&screen, "form")[0]["action"];
        assert_eq!((add["method"].as_str(), add["path"].as_str()), (Some("POST"), Some("/api/vault")));
        assert_eq!(add["fields"][1]["type"], "secret");
    }

    #[tokio::test]
    async fn policy_screen_shows_the_active_preset_and_offers_the_existing_edits() {
        let (_dir, state) = test_state().await;
        let active = state.lock().await.vault.policy().active_preset.clone();
        let (_, screen) = describe(&state, "govern.policy", &[]).await;
        let kv = blocks_of(&screen, "key_values")[0];
        assert_eq!(kv["items"][0]["value"], active.as_str());
        let rules = table_named(&screen, "Preset rules")["rows"].as_array().unwrap();
        if let Some(rule) = rules.first() {
            let set = &rule["actions"][0];
            assert_eq!((set["method"].as_str(), set["path"].as_str()), (Some("PUT"), Some("/api/policy/override")));
            assert!(set["body"]["rule_id"].is_string());
            assert_eq!(set["body"]["decision"], json!({"$field": "decision"}));
            let toggle = &rule["actions"][1];
            assert!(toggle["body"]["enabled"].is_boolean(), "the toggle states the new value outright");
        }
        let preset = blocks_of(&screen, "form").into_iter()
            .find(|f| f["action"]["path"] == "/api/policy/preset").expect("preset form");
        assert!(!preset["action"]["fields"][0]["options"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn config_screen_lists_names_only_and_edits_through_the_existing_routes() {
        let (_dir, state) = test_state().await;
        let (_, screen) = describe(&state, "govern.config", &[]).await;
        check_shape(&screen);
        // Describing the screen reads no values: the recorded inspect is not triggered.
        let after = state.lock().await.recent_chain(50);
        assert!(!after.iter().any(|e| e.event_type == "config_seat_inspected"));
        let shared = &blocks_of(&screen, "actions")[0]["actions"][0];
        assert_eq!((shared["method"].as_str(), shared["path"].as_str()), (Some("PUT"), Some("/api/config/seat")));
        assert_eq!(shared["body"]["plugin_id"], "_shared");
        for r in table_named(&screen, "Seats")["rows"].as_array().unwrap() {
            let edit = &r["actions"][0];
            assert_eq!(edit["path"], "/api/config/seat");
        }
        let new_seat = &blocks_of(&screen, "form")[0]["action"];
        assert_eq!(new_seat["fields"][1]["type"], "map");
    }

    #[tokio::test]
    async fn the_member_filter_scopes_policy_to_that_member_and_delegations_need_one() {
        let (_dir, state) = test_state().await;
        let (_, society) = describe(&state, "govern.policy", &[]).await;
        check_shape(&society);
        assert!(blocks_of(&society, "form").iter().any(|f| f["action"]["path"] == "/api/policy/preset"));
        assert!(blocks_of(&society, "form").iter().any(|f| f["action"]["path"] == "/api/policy/rule"));
        let (_, scoped) = describe(&state, "govern.policy", &[("member", "codex")]).await;
        check_shape(&scoped);
        let filter = blocks_of(&scoped, "choices")[0];
        assert_eq!((filter["param"].as_str(), filter["current"].as_str(), filter["shared"].as_bool()), (Some("member"), Some("codex"), Some(true)));
        assert!(!blocks_of(&scoped, "form").iter().any(|f| f["action"]["path"] == "/api/policy/preset"),
                "with a member chosen the preset control is that member's, not the society's");
        let preset = blocks_of(&scoped, "form").into_iter()
            .find(|f| f["action"]["path"] == "/api/policy/instance" && f["action"]["body"]["role"] == "*")
            .expect("the member-scoped preset form");
        assert_eq!(preset["action"]["body"]["plugin_id"], "codex");
        assert_eq!(preset["action"]["fields"][1]["required"], true, "a member preset needs a reason");

        let (_, none) = describe(&state, "govern.delegations", &[]).await;
        check_shape(&none);
        assert!(blocks_of(&none, "table").is_empty());
        let (status, devices) = describe(&state, "devices", &[]).await;
        assert_eq!(status, StatusCode::OK);
        assert!(blocks_of(&devices, "notice")[0]["text"].as_str().unwrap().starts_with("Not yet implemented"));
        let (_, deployment) = describe(&state, "deployment", &[]).await;
        check_shape(&deployment);
        assert!(!blocks_of(&deployment, "key_values").is_empty() || !blocks_of(&deployment, "notice").is_empty());
        let (_, agents) = describe(&state, "agents", &[("member", "codex")]).await;
        check_shape(&agents);
        assert!(blocks_of(&agents, "table").iter().any(|t| t["title"] == "Failures"));
    }

    #[tokio::test]
    async fn grants_and_agents_screens_are_built_from_the_dashboard_snapshot() {
        let (_dir, state) = test_state().await;
        let (_, grants) = describe(&state, "govern.grants", &[]).await;
        assert_eq!(table_named(&grants, "Grants in force")["rows"].as_array().unwrap().len(), 0);
        assert!(blocks_of(&grants, "form").iter().any(|f| f["action"]["path"] == "/api/scope/grant"));
        let (_, agents) = describe(&state, "agents", &[("range", "day")]).await;
        let period = blocks_of(&agents, "choices")[1];
        assert_eq!((period["param"].as_str(), period["current"].as_str()), (Some("range"), Some("day")));
        let chain_length = state.lock().await.dashboard_snapshot(1).society.chain_length;
        assert_eq!(blocks_of(&agents, "stats")[0]["items"][0]["value"], chain_length.to_string());
    }

    #[tokio::test]
    async fn a_cold_snapshot_is_a_notice_not_an_empty_screen() {
        let (_dir, state) = test_state().await;
        let (model, _rx) = DashboardReadModel::new();
        let r = screen_describe(State(state.clone()), Extension(model), Path("govern.grants".into()), Query(HashMap::new())).await;
        let b = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
        let screen: Value = serde_json::from_slice(&b).unwrap();
        let notices = blocks_of(&screen, "notice");
        assert_eq!(notices.len(), 1);
        assert!(notices[0]["text"].as_str().unwrap().contains("warming"), "{screen}");
        assert!(blocks_of(&screen, "table").is_empty(), "no table that would read as 'no grants'");
    }

    #[tokio::test]
    async fn ledger_screen_filters_by_status_and_reads_the_real_ledger() {
        let (_dir, state) = test_state().await;
        let (_, screen) = describe(&state, "govern.ledger", &[("status", "open"), ("range", "week")]).await;
        let filters = blocks_of(&screen, "choices");
        assert_eq!(filters[0]["param"], "member");
        assert_eq!(filters[1]["current"], "open");
        assert_eq!(filters[2]["current"], "week");
        assert_eq!(filters[1]["options"].as_array().unwrap().len(), LEDGER_STATUSES.len());
        check_shape(&screen);
    }

    /// The decide buttons, pinned against rows shaped as `governance_ledger::LedgerRow`
    /// serializes them.
    #[test]
    fn an_open_escalation_gets_approve_with_a_required_reason_and_deny_without() {
        let r = ledger_row(&json!({
            "id": "esc-1", "kind": "escalation", "status": "open", "event_type": "gate_escalation_opened",
            "opened_at": "2026-12-09T10:11:12Z", "opened_hash": "abc", "chain_position": 7,
            "plugin_id": "codex", "role": "builder", "tool_name": "Write", "secs_remaining": 300,
        }));
        assert_eq!(r["cells"], json!(["escalation", "open", "Write", "builder@codex", "2026-12-09 10:11 UTC · 5m left"]));
        let (approve, deny) = (&r["actions"][0], &r["actions"][1]);
        assert_eq!(approve["path"], "/api/operator/gate-escalation");
        assert_eq!(approve["body"], json!({"id": "esc-1", "approve": true, "reason": {"$field": "reason"}}));
        assert_eq!(approve["fields"][0]["required"], true);
        assert_eq!(deny["body"]["approve"], false);
        assert_eq!(deny["fields"][0]["required"], false);
    }

    #[test]
    fn a_scope_request_offers_only_the_decisions_the_daemon_allows() {
        let base = json!({
            "id": "scope-1", "kind": "scope_request", "status": "open", "event_type": "scope_requested",
            "opened_at": "2026-12-09T10:11:12Z", "opened_hash": "abc", "chain_position": 8,
        });
        let labels = |allowed: Value| -> Vec<String> {
            let mut r = base.clone();
            r["allowed_decisions"] = allowed;
            ledger_row(&r)["actions"].as_array().unwrap().iter()
                .map(|a| a["label"].as_str().unwrap().to_string()).collect()
        };
        assert_eq!(labels(json!(["once", "refuse"])), ["Approve once", "Refuse"]);
        assert_eq!(labels(json!(["session", "standing", "refuse"])), ["Approve for now", "Approve standing", "Refuse"]);
        assert_eq!(labels(json!([])), ["Refuse"], "nothing listed: only a refusal is offered");
        let mut once = base.clone();
        once["allowed_decisions"] = json!(["once"]);
        assert_eq!(ledger_row(&once)["actions"][0]["body"]["once"], true);
        let mut decided = base.clone();
        decided["status"] = json!("approved");
        assert!(ledger_row(&decided)["actions"].as_array().unwrap().is_empty(), "a decided row has no buttons");
    }

    #[test]
    fn a_standing_grant_edit_is_bound_to_what_the_operator_saw() {
        let grant = json!({
            "lifetime": "standing", "plugin_id": "codex", "path": "/work/x", "reason": "build",
            "granted_by": "lct:op", "recursive": false, "modes": "rw", "secs_remaining": null,
        });
        let r = grant_row(&grant, &json!(41));
        assert_eq!(r["cells"][4], "until revoked");
        let edit = r["actions"].as_array().unwrap().iter().find(|a| a["label"] == "Edit").unwrap();
        assert_eq!(edit["body"]["expected_generation"], 41);
        assert_eq!(edit["body"]["expected_existing"], grant);
        let widen = r["actions"].as_array().unwrap().iter().find(|a| a["label"] == "Include below").unwrap();
        assert_eq!(widen["body"]["recursive"], true);
        assert_eq!(widen["fields"][0]["required"], true, "widening needs a reason");
        check_shape(&json!({"vocabulary": VOCABULARY, "refresh_secs": 1, "blocks": [
            table("t", vec![col("a", 1); 6], vec![r], "")]}));
    }

    #[test]
    fn a_gate_ratification_carries_the_hash_the_description_saw() {
        let v = json!({
            "status": "FINDINGS", "findings": 1, "discovered": 2, "note": "n",
            "evidence": {"current": {"/g/a.py": "aaaa", "/g/b.py": "bbbb"}, "deployed": null},
            "gates": [
                {"status": "modified", "path": "/g/a.py", "plugin_id": "codex", "expected": "0000", "actual": "aaaa",
                 "discovered": true, "forgettable": false, "deployment": "differs"},
                {"status": "verified", "path": "/g/old.py", "plugin_id": "gone", "sha256": "cccc",
                 "discovered": false, "forgettable": true, "not_registered": false, "deployment": "not-deployed"},
            ],
            "bulk_ratify": {"allowed": false, "blocked_by": [], "note": "one gate differs from the deploy"},
        });
        let blocks = gates_blocks(&v);
        let screen = json!({"vocabulary": VOCABULARY, "refresh_secs": 1, "blocks": blocks});
        check_shape(&screen);
        let rows = table_named(&screen, "Gate files")["rows"].as_array().unwrap();
        let ratify = &rows[0]["actions"][0];
        assert_eq!(ratify["body"]["paths"], json!(["/g/a.py"]));
        assert_eq!(ratify["body"]["expected"], json!({"/g/a.py": "aaaa"}));
        assert_eq!(rows[1]["actions"][0]["path"], "/api/gates/forget");
        assert!(blocks_of(&screen, "actions").is_empty(), "ratify-all is not offered when the daemon disallows it");
        let unknown = gates_blocks(&json!({"status": "UNKNOWN", "reason": "inventory missing"}));
        assert_eq!(unknown.len(), 2);
        assert_eq!(unknown[1]["severity"], "warning");
    }

    #[test]
    fn discover_says_unknown_when_the_inventory_could_not_run() {
        let blocks = discover_blocks(&json!({"status": "UNKNOWN", "reason": "inventory could not run: x"}), None);
        assert!(blocks.iter().all(|b| b["kind"] != "table"), "no empty table that reads as 'nothing ungoverned'");
        assert!(blocks[1]["text"].as_str().unwrap().contains("UNKNOWN"));
        let found = discover_blocks(&json!({
            "status": "OK", "machine": "m", "scope": {}, "gaps": {"ungoverned": ["x"]}, "members": {},
            "detail": [{"agent": "x", "member": "", "installed": true, "governed": false, "findings": ["no hook"]}],
        }), None);
        let screen = json!({"vocabulary": VOCABULARY, "refresh_secs": 1, "blocks": found});
        check_shape(&screen);
        let row = &table_named(&screen, "Harnesses")["rows"][0];
        assert_eq!(row["actions"][0]["body"]["atlas_id"], "x");
    }

    #[test]
    fn hubs_screen_keeps_the_local_list_when_the_hub_does_not_answer() {
        let urls = Ok(json!({"active": "https://h1", "entries": [{"url": "https://h1", "label": "one"}]}));
        let down = || Err(notice("error", "hub timed out"));
        let blocks = hubs_blocks(urls, down(), down(), down());
        let screen = json!({"vocabulary": VOCABULARY, "refresh_secs": 1, "blocks": blocks});
        check_shape(&screen);
        assert_eq!(table_named(&screen, "Known hubs")["rows"][0]["cells"][2], "active");
        assert_eq!(blocks_of(&screen, "notice").len(), 2, "status and probes each say why; topics stay quiet");

        let up = hubs_blocks(
            Ok(json!({"active": "https://h1", "entries": []})),
            Ok(json!({"url": "https://h1", "reachable": true, "hub_lct_id": "lct:hub", "member_lct": "lct:me",
                      "membership": {"state": "not_member"}})),
            Ok(json!({"hubs": [{"url": "https://h1", "label": "one", "active": true, "reachable": true,
                                "hub_name": "H", "enrolled": false}]})),
            Ok(json!({"topics": [{"topic_id": "t-1", "title": "hello", "created_by": "lct:a",
                                  "posts": [{"body": "hi", "posted_by": "lct:a", "entry_index": 0}]}]})),
        );
        let screen = json!({"vocabulary": VOCABULARY, "refresh_secs": 1, "blocks": up});
        check_shape(&screen);
        assert_eq!(table_named(&screen, "Known hubs")["rows"][0]["actions"][0]["label"], "Join");
        let reply = &table_named(&screen, "Discussion")["rows"][0]["actions"][0];
        assert_eq!(reply["body"], json!({"topic_id": "t-1", "body": {"$field": "body"}}));
    }

    #[tokio::test]
    async fn channels_screen_reads_bindings_and_the_outbox() {
        let (_dir, state) = test_state().await;
        let (_, screen) = describe(&state, "channels", &[]).await;
        assert_eq!(blocks_of(&screen, "table").len(), 2);
        let pure = channels_blocks(
            Ok(json!({"outbox": [{"id": 3, "member": "codex", "channel_id": "ops", "content": "hello",
                                  "created": 1_780_000_000u64, "would_deny": false, "answered_at": null}]})),
            Ok(json!({"bindings": []})),
        );
        let screen = json!({"vocabulary": VOCABULARY, "refresh_secs": 1, "blocks": pure});
        check_shape(&screen);
        let answer = &table_named(&screen, "Outbox")["rows"][0]["actions"][0];
        assert_eq!(answer["path"], "/api/channel/outbox/3/answer");
        assert!(answer["body"].is_null());
    }

    #[test]
    fn path_segments_are_encoded() {
        assert_eq!(segment("*"), "%2A");
        assert_eq!(segment("a/b c"), "a%2Fb%20c");
        assert_eq!(segment("codex-1_x.y"), "codex-1_x.y");
    }

    /// As on the dashboard's agent list: a bypassed member is marked in red as acting
    /// ungoverned and is offered Restore; any other member is offered Bypass. Never both.
    #[test]
    fn a_bypassed_member_says_so_and_is_offered_restore_not_bypass() {
        let snap = json!({"orchestrators": [
            {"id": "codex", "name": "codex", "connected": true},
            {"id": "claude-code", "name": "claude-code", "connected": true},
        ]});
        let bypassed = json!({"codex": {
            "bypassed_at": "2026-12-09T10:00:00Z", "reason": "locked out by its own gate",
            "stub": "/x/stub", "configs": [],
        }});
        let blocks = agents_blocks(&snap, "hour", "", None, Ok(json!({})), vec![], &bypassed);
        let screen = json!({"blocks": blocks});
        let rows = table_named(&screen, "Members")["rows"].as_array().unwrap().clone();
        let labels = |id: &str| -> (Value, Vec<String>) {
            let r = rows.iter().find(|r| r["cells"][0] == id).unwrap_or_else(|| panic!("no row {id}"));
            let labels = r["actions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a["label"].as_str().unwrap_or("").to_string())
                .collect();
            (r.clone(), labels)
        };
        let (codex, codex_labels) = labels("codex");
        assert_eq!(codex["tone"], "bad");
        let detail = codex["detail"].as_str().unwrap();
        assert!(detail.contains("BYPASSED") && detail.contains("UNGOVERNED") && detail.contains("locked out"), "{detail}");
        assert!(codex_labels.contains(&"Restore gate".to_string()), "{codex_labels:?}");
        assert!(!codex_labels.contains(&"Bypass gate".to_string()), "{codex_labels:?}");
        let (other, other_labels) = labels("claude-code");
        assert_eq!(other["tone"], "ok");
        assert_eq!(other["detail"], "");
        assert!(other_labels.contains(&"Bypass gate".to_string()), "{other_labels:?}");
        assert!(!other_labels.contains(&"Restore gate".to_string()), "{other_labels:?}");
    }
}
