//! The rest of the dashboard, described: the member filter shared by every screen, scope
//! reach, custom policy rules, seat config editing, delegations, display names, deployment,
//! devices, trust evidence and failures. And the test that keeps the descriptions and the
//! dashboard page from drifting apart.
//!
//! Same three rules as `screens.rs`: built from the read handlers the dashboard calls, no new
//! write path, same session check. One read needs a word: a seat's config VALUES are revealed
//! only by `GET /api/config/seat/:id`, a read the daemon records. A description never calls
//! it. Instead the edit action carries a `prefill` naming that route, and the client calls it
//! when the operator opens the editor: the same recorded read the dashboard's inspect button
//! makes, by the same route.

use super::*;

// ---------------------------------------------------------------------------------------
// The member filter
// ---------------------------------------------------------------------------------------

/// Every member the snapshot knows: the registry's ids, then anything that is running.
pub(super) fn member_ids(snap: Option<&Value>) -> Vec<String> {
    let Some(s) = snap else { return Vec::new() };
    let mut ids: Vec<String> = list(s, "members")
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    for o in list(s, "orchestrators") {
        let id = text(o, "id");
        if !id.is_empty() && !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// The dashboard's member selector. `shared` tells the client to keep the choice across
/// screens, as the dashboard does: a member picked on one screen is the member on all.
pub(super) fn member_choices(snap: Option<&Value>, current: &str) -> Value {
    let mut ids = member_ids(snap);
    if !current.is_empty() && !ids.iter().any(|m| m == current) {
        ids.push(current.to_string());
    }
    let mut options = vec![(String::new(), "all members".to_string())];
    options.extend(ids.into_iter().map(|m| (m.clone(), m)));
    let mut c = choices("member", "Member", current, options);
    c["shared"] = json!(true);
    c
}

// ---------------------------------------------------------------------------------------
// Scope reach (the dashboard's breadth choice when approving a scope request)
// ---------------------------------------------------------------------------------------

/// The reach choices for a grant, exactly the dashboard's: the asked path, the path and
/// everything below it, and each directory above it (recursive), never the root. `None`
/// when the path is not absolute. Each option's value is an object; the body picks its
/// members with [`pick`].
pub(super) fn reach_field(path: &str) -> Option<Value> {
    let p = path.trim_end_matches('/');
    if !p.starts_with('/') || p.is_empty() {
        return None;
    }
    let mut options = vec![
        json!({"value": {"grant_path": null, "recursive": false}, "label": format!("exactly {p}")}),
        json!({"value": {"grant_path": null, "recursive": true},
               "label": format!("{p}/** (this path and everything below)")}),
    ];
    let parts: Vec<&str> = p.split('/').filter(|x| !x.is_empty()).collect();
    for i in (1..parts.len()).rev() {
        let above = format!("/{}", parts[..i].join("/"));
        options.push(json!({"value": {"grant_path": above, "recursive": true},
                            "label": format!("{above}/** (directory above, recursive)")}));
    }
    let mut f = field("reach", "Reach", "select", true, "What the grant covers.");
    f["options"] = Value::Array(options);
    Some(f)
}

/// One member of the object a `select` field chose.
pub(super) fn pick(name: &str, key: &str) -> Value {
    json!({"$field": name, "key": key})
}

// ---------------------------------------------------------------------------------------
// Govern: policy, custom rules
// ---------------------------------------------------------------------------------------

/// The dashboard's "add a rule" form, as three forms: one per thing a rule can match. The
/// rule id is derived from the name (`custom-<slug>`), as the dashboard derives it.
pub(super) fn custom_rule_forms(policy: &Value) -> Vec<Value> {
    let decisions: Vec<String> = list(policy, "decisions")
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let categories: Vec<String> = list(policy, "categories")
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let rule_form = |title: &str, help: &str, key: &str, value_field: Value| {
        let mut matches = serde_json::Map::new();
        matches.insert(key.to_string(), json!([input("value")]));
        form(
            title,
            help,
            action(
                "Add rule",
                "normal",
                "PUT",
                "/api/policy/rule".into(),
                json!({
                    "id": {"$field": "name", "as": "slug", "prefix": "custom-"},
                    "name": input("name"),
                    "priority": 50,
                    "decision": input("decision"),
                    "match": matches,
                }),
            )
            .fields(vec![
                field("name", "Rule name", "text", true, "Its id becomes custom-<name>."),
                value_field,
                field("decision", "Decision", "select", true, "").option_values(decisions.clone()),
            ]),
        )
    };
    vec![
        rule_form(
            "Add a rule for a tool",
            "A custom rule that applies to one tool, for every member.",
            "tools",
            field("value", "Tool", "text", true, "The tool's name, for example Bash."),
        ),
        rule_form(
            "Add a rule for a category",
            "A custom rule that applies to one category of tools, for every member.",
            "categories",
            field("value", "Category", "select", true, "").option_values(categories),
        ),
        rule_form(
            "Add a rule for a command",
            "A custom rule that applies to commands matching a pattern, for every member.",
            "command_patterns",
            field("value", "Command pattern", "text", true, ""),
        ),
    ]
}

// ---------------------------------------------------------------------------------------
// Govern: runtime config, editing
// ---------------------------------------------------------------------------------------

/// Edit one seat's config (`member` may be `_shared`). Saving replaces the whole document,
/// so the editor starts from the current values: `prefill` names the route that reveals
/// them, which the client calls when the editor opens. That read is recorded by the daemon,
/// exactly as when the dashboard's inspect button makes it.
pub(super) fn seat_edit_action(member: &str, configured: bool) -> Value {
    let mut a = action(
        if configured { "Inspect and edit" } else { "Configure" },
        "normal",
        "PUT",
        "/api/config/seat".into(),
        json!({
            "plugin_id": member,
            "config": {"env": input("env"), "note": {"$field": "note", "or": ""}},
        }),
    )
    .fields(vec![
        field("env", "Settings", "map", false, "One KEY=VALUE per line. Saving replaces the whole set."),
        field("note", "Note", "text", false, "Why this config is what it is."),
    ])
    .confirm(if configured {
        "Opening this editor read this seat's current values; the daemon recorded that read. \
         Saving replaces the seat's whole config. If you change HESTIA_ROLE (the seat's \
         capacity role), change the note too: the daemon refuses a role change without a new note."
    } else {
        "Saving creates this seat's config."
    });
    if configured {
        a["prefill"] = json!({
            "path": format!("/api/config/seat/{}", segment(member)),
            "fields": {"env": "/config/env", "note": "/config/note"},
        });
    }
    a
}

pub(super) fn seat_new_form() -> Value {
    form(
        "Configure a seat by name",
        "For a member that has no config yet. Use _shared for the set every seat inherits.",
        action(
            "Configure",
            "normal",
            "PUT",
            "/api/config/seat".into(),
            json!({
                "plugin_id": input("plugin_id"),
                "config": {"env": input("env"), "note": {"$field": "note", "or": ""}},
            }),
        )
        .fields(vec![
            field("plugin_id", "Member", "text", true, "The member's id."),
            field("env", "Settings", "map", false, "One KEY=VALUE per line."),
            field("note", "Note", "text", false, "Why this config is what it is."),
        ])
        .confirm("Saving replaces that seat's whole config if it already has one."),
    )
}

// ---------------------------------------------------------------------------------------
// Govern: delegations
// ---------------------------------------------------------------------------------------

/// One member's delegated authority, from `GET /api/agents/:id/delegations`.
pub(super) fn delegations_blocks(
    snap: Option<&Value>,
    member: &str,
    read: Option<Result<Value, Value>>,
) -> Vec<Value> {
    let mut blocks = vec![heading("Delegations"), member_choices(snap, member)];
    let Some(read) = read else {
        blocks.push(notice("info", "Choose a member to see and grant its delegated authority."));
        return blocks;
    };
    let v = match read {
        Ok(v) => v,
        Err(e) => {
            blocks.push(e);
            return blocks;
        }
    };
    let retired = flag(&v, "retired");
    if retired {
        blocks.push(notice(
            "warning",
            "This member is retired. Its delegations are shown; none can be granted.",
        ));
    }
    let seg = segment(member);
    let rows: Vec<Value> = list(&v, "delegations")
        .iter()
        .map(|d| {
            let id = text(d, "id");
            let short: String = id.chars().take(8).collect();
            let scope = d.get("scope").cloned().unwrap_or(Value::Null);
            let active = flag(d, "active");
            let state = if active {
                "active"
            } else if flag(d, "revoked") {
                "revoked"
            } else {
                "expired"
            };
            let mut actions = Vec::new();
            if active {
                actions.push(
                    action(
                        "Revoke",
                        "danger",
                        "POST",
                        format!("/api/agents/{seg}/delegations/{}/revoke", segment(&id)),
                        json!({"reason": input("reason")}),
                    )
                    .fields(vec![reason_required()])
                    .confirm(&format!("Revoke delegation {short} from {member}?")),
                );
            }
            let expires = match text(d, "expires_at") {
                e if e.is_empty() => "no expiry".to_string(),
                e => short_time(&e),
            };
            row(
                vec![short, text(&scope, "roles"), text(&scope, "actions"), expires, state.to_string()],
                if active { "ok" } else { "dim" },
                "",
                actions,
            )
        })
        .collect();
    blocks.push(table(
        &format!("Delegations to {member}"),
        vec![col("Id", 2), col("Roles", 5), col("Actions", 7), col("Expires", 4), col("State", 2)],
        rows,
        "Nothing is delegated to this member.",
    ));
    if !retired {
        blocks.push(form(
            &format!("Delegate authority to {member}"),
            &format!("Roles are from: {}.", text(&v, "roles")),
            action(
                "Delegate",
                "normal",
                "POST",
                format!("/api/agents/{seg}/delegations"),
                json!({
                    "roles": input("roles"), "actions": input("actions"),
                    "reason": input("reason"), "expires_hours": input("expires_hours"),
                }),
            )
            .fields(vec![
                field("roles", "Roles", "list", false, "Comma separated. Give roles, actions, or both."),
                field("actions", "Actions", "list", false, "Comma separated, for example scope.decide:codex:/abs/prefix"),
                field("expires_hours", "Expires in (hours)", "number", false, "Leave empty for no expiry."),
                reason_required(),
            ])
            .show(&["unvalidated_actions"]),
        ));
    }
    blocks
}

// ---------------------------------------------------------------------------------------
// Agents: connect, unwire, display names, failures, trust evidence
// ---------------------------------------------------------------------------------------

/// What the console calls a member, if the operator gave it a display name.
pub(super) fn alias_of(aliases: Option<&Value>, id: &str) -> String {
    aliases
        .and_then(|a| a.get("aliases"))
        .map(|m| text(m, id))
        .unwrap_or_default()
}

/// The rest of a member's row actions on the agents screen.
pub(super) fn member_more_actions(o: &Value, id: &str, alias: &str) -> Vec<Value> {
    let seg = segment(id);
    let mut actions = Vec::new();
    if !flag(o, "installed") && flag(o, "plugin_available") {
        actions.push(
            action("Connect", "primary", "POST", format!("/api/orchestrators/{seg}/connect"), Value::Null)
                .confirm(&format!("Install Hestia's wiring for {id} on this machine, so that its acts are governed?"))
                .show(&["message"]),
        );
    }
    actions.push(
        action(
            "Unwire",
            "danger",
            "POST",
            format!("/api/agents/{seg}/ungovern"),
            json!({"reason": input("reason")}),
        )
        .fields(vec![reason_required()])
        .confirm(&format!(
            "UNWIRE \"{id}\"?\n\nThis removes its seat authority and every Hestia-owned hook, and \
             quarantines its rendered projection, as one recorded operator act. It is not atomic: \
             if it stops part-way, the member is refused (not ungoverned) until you run it again, \
             and the result says what was and was not removed. Hooks Hestia does not own are left \
             in place and listed. The projection and chain history are preserved. After it \
             restarts, the member is no longer configured or gated."
        )),
    );
    actions.push(
        action(
            "Set display name",
            "normal",
            "PUT",
            "/api/ui/member-aliases".into(),
            json!({"plugin_id": id, "alias": input("alias")}),
        )
        .fields(vec![field(
            "alias",
            "Display name",
            "text",
            true,
            "Only what this console calls the member. Records keep the id.",
        )
        .default(alias)]),
    );
    if !alias.is_empty() {
        actions.push(
            action("Clear display name", "normal", "DELETE", format!("/api/ui/member-aliases/{seg}"), Value::Null)
                .confirm(&format!("Show {id} by its id again?")),
        );
    }
    actions
}

/// What went wrong lately, from `GET /api/failures`.
pub(super) fn failures_table(read: Result<Value, Value>) -> Value {
    match read {
        Ok(v) => {
            let rows: Vec<Value> = list(&v, "entries").iter().take(50).map(chain_row).collect();
            table("Failures", recent_columns(), rows, "No failures recorded.")
        }
        Err(e) => e,
    }
}

/// How one member's trust is scored, per role: the dashboard's "receipts" view, from
/// `GET /api/trust/derivation`.
pub(super) async fn trust_evidence(state: &SharedState, snap: &Value, member: &str) -> Vec<Value> {
    let mut blocks = Vec::new();
    if member.is_empty() {
        return blocks;
    }
    let mine: Vec<&Value> = list(snap, "trust")
        .iter()
        .filter(|t| text(t, "plugin_id") == member)
        .take(4)
        .collect();
    for t in mine {
        let entity = text(t, "entity_id");
        let role = entity.split_once('#').map(|(_, r)| r.to_string());
        let read = read_json(
            trust_derivation_json(
                State(state.clone()),
                Query(DerivationQuery { plugin_id: member.to_string(), role: role.clone() }),
            )
            .await,
        )
        .await;
        match read {
            Ok(d) => blocks.push(evidence_table(role.as_deref().unwrap_or("the default role"), &d)),
            Err(e) => blocks.push(e),
        }
    }
    blocks
}

fn evidence_table(role: &str, d: &Value) -> Value {
    let rows: Vec<Value> = ["temperament", "validity", "veracity", "valuation"]
        .iter()
        .map(|dimension| {
            let x = d.get(*dimension).cloned().unwrap_or(Value::Null);
            let score = match x.get("score").and_then(Value::as_f64) {
                Some(s) => format!("{s:.3}"),
                None => "unmeasured".to_string(),
            };
            let lines: Vec<String> = list(&x, "evidence")
                .iter()
                .take(10)
                .map(|e| {
                    let reference = text(e, "reference");
                    let mut line = format!("#{} {}", text(e, "chain_position"), text(e, "contribution"));
                    if !reference.is_empty() {
                        line.push_str(&format!(" ({reference})"));
                    }
                    line
                })
                .collect();
            row(
                vec![dimension.to_string(), score, text(&x, "observations"), text(&x, "formula")],
                "",
                &lines.join("\n"),
                vec![],
            )
        })
        .collect();
    table(
        &format!("How trust is scored for {role} ({}; level {})", text(d, "derivation_version"), text(d, "level")),
        vec![col("Dimension", 3), col("Score", 2), col("Observations", 2), col("Formula", 9)],
        rows,
        "",
    )
}

// ---------------------------------------------------------------------------------------
// Deployment (the dashboard's update controls)
// ---------------------------------------------------------------------------------------

pub(super) fn deployment_blocks(snap: &Value) -> Vec<Value> {
    let mut blocks = vec![heading("Deployment")];
    let Some(dep) = snap.get("deployment").filter(|d| d.is_object()) else {
        blocks.push(notice("warning", "The daemon reports nothing about its deployment."));
        return blocks;
    };
    let check = dep.get("check").cloned().unwrap_or(Value::Null);
    let state = text(dep, "state");
    blocks.push(stats(vec![
        stat("Build state", state.clone(), match state.as_str() {
            "current" => "ok",
            "stale" => "warn",
            _ => "",
        }),
        stat("Update", text(dep, "update_state"), if text(dep, "update_state") == "failed" { "bad" } else { "" }),
        stat("Auto-update", text(dep, "auto_update"), ""),
    ]));
    let mut items = vec![
        ("Running build", text(dep, "running_build")),
        ("Installed build", text(dep, "current_build")),
        ("Note", text(dep, "note")),
    ];
    let update_note = text(dep, "update_note");
    if !update_note.is_empty() {
        items.push(("Update note", update_note));
    }
    if check.is_object() {
        items.push(("Last check", format!("{} at {}", text(&check, "state"), text(&check, "at"))));
        items.push(("Latest build seen", text(&check, "latest")));
    }
    if let Some(cycle) = dep.get("last_cycle").filter(|c| !c.is_null()) {
        items.push(("Last supervisor run", cycle.to_string()));
    }
    blocks.push(key_values("This machine's deployment", items));

    let mut actions = Vec::new();
    if flag(dep, "check_capable") {
        actions.push(
            action("Check for updates", "normal", "POST", "/api/operator/deployment/check".into(), Value::Null)
                .confirm("Asks the deploy supervisor whether a newer build exists. Nothing is installed.")
                .show(&["request_id"]),
        );
    }
    if flag(dep, "update_capable") {
        actions.push(
            action("Update now", "primary", "POST", "/api/operator/deployment/update".into(), Value::Null)
                .confirm(
                    "Asks the deploy supervisor to bring this machine's deployment current. The \
                     daemon restarts when a new build is installed, and this app signs in again.",
                )
                .show(&["request_id"]),
        );
    }
    match text(dep, "auto_update").as_str() {
        "off" => actions.push(
            action(
                "Turn auto-update on",
                "normal",
                "POST",
                "/api/operator/deployment/auto-update".into(),
                json!({"enabled": true}),
            )
            .confirm(
                "Turn on scheduled auto-update?\n\nThis box will build and deploy hestia main \
                 every 4 hours, restarting the daemon and reinstalling the hooks when main has \
                 moved. If a scheduled run was missed, one may start right away.",
            )
            .show(&["status"]),
        ),
        "on" => actions.push(
            action(
                "Turn auto-update off",
                "normal",
                "POST",
                "/api/operator/deployment/auto-update".into(),
                json!({"enabled": false}),
            )
            .confirm("Turn off scheduled auto-update? This box then updates only when asked.")
            .show(&["status"]),
        ),
        other => blocks.push(paragraph(&format!(
            "Scheduled auto-update cannot be switched from here on this machine ({other})."
        ))),
    }
    if actions.is_empty() {
        blocks.push(paragraph("This machine has no deploy supervisor the daemon can ask."));
    } else {
        blocks.push(actions_block(actions));
    }
    blocks
}

// ---------------------------------------------------------------------------------------
// Devices
// ---------------------------------------------------------------------------------------

/// The dashboard's devices view has two legal outputs: real device state, or an explicit
/// "not yet implemented". It shows the second, followed by the raw record. So does this.
pub(super) fn devices_blocks(snap: &Value) -> Vec<Value> {
    let mut blocks = vec![
        heading("Devices"),
        notice(
            "info",
            "Not yet implemented. Managing this identity's devices has no screen in the daemon \
             yet; the record the daemon holds is shown below as stored.",
        ),
    ];
    match snap.get("constellation").filter(|c| !c.is_null()) {
        Some(c) => blocks.push(paragraph(
            &serde_json::to_string_pretty(c).unwrap_or_else(|_| c.to_string()),
        )),
        None => blocks.push(paragraph("The daemon's snapshot carries no device record.")),
    }
    blocks
}

// ---------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// How one thing the dashboard page talks to is accounted for in the descriptions.
    enum Covered {
        /// A screen is built by calling this read handler (the text is in the screens source).
        Read(&'static str),
        /// A described action names this route (the text is in the screens source).
        Action(&'static str),
        /// Not a screen: the reason.
        Not(&'static str),
    }
    use Covered::*;

    /// THE COVERAGE TABLE. Every `/api/...` path that appears in the dashboard page, and how
    /// the screen descriptions carry it. `:x` stands for a value the page fills in.
    ///
    /// Kept by hand, checked by machine: the test below extracts the paths from the page and
    /// fails when the page names one that is not here (the dashboard grew something the
    /// descriptions lack), when one here is gone from the page (a stale line), or when the
    /// text a line points at is no longer in the screens source.
    const DASHBOARD_ROUTES: &[(&str, Covered)] = &[
        ("/api", Not("prose in comments, not a route")),
        ("/api/hub", Not("prose in comments, not a route")),
        ("/api/operator/challenge", Not("sign-in: the client does it itself before any screen exists")),
        ("/api/operator/session", Not("sign-in: the client does it itself before any screen exists")),
        // reads
        ("/api/dashboard", Read("dashboard_json(")),
        ("/api/agents", Read("agents_inventory(")),
        ("/api/failures", Read("failures_json(")),
        ("/api/trust/derivation", Read("trust_derivation_json(")),
        ("/api/governance/ledger", Read("governance_ledger(")),
        ("/api/policy", Read("policy_get(")),
        ("/api/gates/verify", Read("gates_verify(")),
        ("/api/hub/status", Read("hub_status(")),
        ("/api/hub/memberships", Read("hub_memberships(")),
        ("/api/hub/topics", Read("hub_topics(")),
        ("/api/channel/binding", Read("channel_binding_list(")),
        ("/api/channel/outbox", Read("channel_outbox_list(")),
        // reads that also carry writes on the same path
        ("/api/vault", Action("\"/api/vault\"")),
        ("/api/config/seat", Action("\"/api/config/seat\"")),
        ("/api/ui/member-aliases", Action("\"/api/ui/member-aliases\"")),
        ("/api/hub/urls", Action("\"/api/hub/urls\"")),
        ("/api/agents/:x/delegations", Action("/api/agents/{seg}/delegations\"")),
        // actions
        ("/api/agents/register", Action("\"/api/agents/register\"")),
        ("/api/agents/:x/bypass", Action("/api/agents/{seg}/bypass")),
        ("/api/agents/:x/restore", Action("/api/agents/{seg}/restore")),
        ("/api/agents/:x/retire", Action("/api/agents/{seg}/retire")),
        ("/api/agents/:x/reinstate", Action("/api/agents/{}/reinstate")),
        ("/api/agents/:x/ungovern", Action("/api/agents/{seg}/ungovern")),
        ("/api/agents/:x/delegations/:x/revoke", Action("/api/agents/{seg}/delegations/{}/revoke")),
        ("/api/orchestrators/:x/connect", Action("/api/orchestrators/{seg}/connect")),
        ("/api/ui/member-aliases/:x", Action("/api/ui/member-aliases/{seg}")),
        ("/api/channel/outbox/:x/answer", Action("/api/channel/outbox/{}/answer")),
        ("/api/gates/ratify", Action("\"/api/gates/ratify\"")),
        ("/api/gates/forget", Action("\"/api/gates/forget\"")),
        ("/api/hub/join", Action("\"/api/hub/join\"")),
        ("/api/hub/withdraw", Action("\"/api/hub/withdraw\"")),
        ("/api/hub/topic", Action("\"/api/hub/topic\"")),
        ("/api/hub/post", Action("\"/api/hub/post\"")),
        ("/api/hub/urls/active", Action("\"/api/hub/urls/active\"")),
        ("/api/operator/adjudicate", Action("\"/api/operator/adjudicate\"")),
        ("/api/operator/alias", Action("\"/api/operator/alias\"")),
        ("/api/operator/amnesty", Action("\"/api/operator/amnesty\"")),
        ("/api/operator/gate-escalation", Action("\"/api/operator/gate-escalation\"")),
        ("/api/operator/deployment/check", Action("\"/api/operator/deployment/check\"")),
        ("/api/operator/deployment/update", Action("\"/api/operator/deployment/update\"")),
        ("/api/operator/deployment/auto-update", Action("\"/api/operator/deployment/auto-update\"")),
        ("/api/policy/preset", Action("\"/api/policy/preset\"")),
        ("/api/policy/override", Action("\"/api/policy/override\"")),
        ("/api/policy/override/:x", Action("/api/policy/override/{}")),
        ("/api/policy/rule", Action("\"/api/policy/rule\"")),
        ("/api/policy/rule/:x", Action("/api/policy/rule/{}")),
        ("/api/policy/instance", Action("\"/api/policy/instance\"")),
        ("/api/policy/instance/:x/:x", Action("/api/policy/instance/{}/{}")),
        ("/api/scope/decide", Action("\"/api/scope/decide\"")),
        ("/api/scope/grant", Action("\"/api/scope/grant\"")),
        ("/api/scope/revoke", Action("\"/api/scope/revoke\"")),
        ("/api/scope/floor", Action("\"/api/scope/floor\"")),
        ("/api/scope/floor/remove", Action("\"/api/scope/floor/remove\"")),
        ("/api/scope/standing/edit", Action("\"/api/scope/standing/edit\"")),
        ("/api/scope/standing/promote", Action("\"/api/scope/standing/promote\"")),
        ("/api/scope/standing/recursive", Action("\"/api/scope/standing/recursive\"")),
        ("/api/scope/standing/reassign", Action("\"/api/scope/standing/reassign\"")),
        ("/api/scope/standing/revoke", Action("\"/api/scope/standing/revoke\"")),
    ];

    /// The source of the descriptions, without their tests (a route named only in a test
    /// would not be a described route).
    fn screens_source() -> String {
        let cut = |src: &str| src.split("\n#[cfg(test)]").next().unwrap_or("").to_string();
        cut(include_str!("../screens.rs")) + &cut(include_str!("more.rs"))
    }

    /// Every `/api/...` path in the page, with `${...}` template parts as `:x`.
    fn dashboard_paths() -> BTreeSet<String> {
        let rx = regex::Regex::new(r"/api/[A-Za-z0-9_/.\-]*(?:\$\{[^}]*\}[A-Za-z0-9_/.\-]*)*").unwrap();
        let fill = regex::Regex::new(r"\$\{[^}]*\}").unwrap();
        rx.find_iter(DASHBOARD_HTML)
            .map(|m| {
                fill.replace_all(m.as_str(), ":x")
                    .trim_end_matches(|c: char| c == '/' || c == '.')
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn every_route_the_dashboard_page_uses_is_described_or_explained() {
        let page = dashboard_paths();
        let table: BTreeSet<String> = DASHBOARD_ROUTES.iter().map(|(p, _)| p.to_string()).collect();
        assert_eq!(table.len(), DASHBOARD_ROUTES.len(), "a path is listed twice");
        let missing: Vec<&String> = page.difference(&table).collect();
        assert!(
            missing.is_empty(),
            "the dashboard page uses routes the screen descriptions do not account for: {missing:?}. \
             Describe them in screens.rs (or screens/more.rs) and add them to DASHBOARD_ROUTES."
        );
        let stale: Vec<&String> = table.difference(&page).collect();
        assert!(stale.is_empty(), "DASHBOARD_ROUTES lists paths the dashboard page no longer uses: {stale:?}");
        let source = screens_source();
        for (path, how) in DASHBOARD_ROUTES {
            match how {
                Read(needle) | Action(needle) => assert!(
                    source.contains(needle),
                    "{path} is listed as described, but `{needle}` is not in the screens source"
                ),
                Not(reason) => assert!(!reason.is_empty()),
            }
        }
    }

    /// Every view in the page's navigation is a described screen. `govern` is the group
    /// that holds the `data-gov` views, not a view of its own.
    #[test]
    fn every_dashboard_view_is_a_described_screen() {
        let rx = regex::Regex::new(r#"data-(view|gov)="([a-z]+)""#).unwrap();
        let mut seen = 0;
        for m in rx.captures_iter(DASHBOARD_HTML) {
            let id = match (&m[1], &m[2]) {
                ("view", "govern") => continue,
                ("view", v) => v.to_string(),
                (_, g) => format!("govern.{g}"),
            };
            seen += 1;
            assert!(
                SCREENS.iter().any(|s| s.id == id),
                "the dashboard page has a view `{id}` with no screen description"
            );
        }
        assert!(seen >= 12, "the page's navigation was not found ({seen} views): the pattern needs updating");
    }

    #[test]
    fn reach_choices_are_the_path_the_subtree_and_each_directory_above_never_the_root() {
        let f = reach_field("/work/app/src/main.rs").unwrap();
        let labels: Vec<&str> = f["options"].as_array().unwrap().iter().map(|o| o["label"].as_str().unwrap()).collect();
        assert_eq!(
            labels,
            [
                "exactly /work/app/src/main.rs",
                "/work/app/src/main.rs/** (this path and everything below)",
                "/work/app/src/** (directory above, recursive)",
                "/work/app/** (directory above, recursive)",
                "/work/** (directory above, recursive)",
            ]
        );
        assert_eq!(f["options"][0]["value"], json!({"grant_path": null, "recursive": false}));
        assert_eq!(f["options"][2]["value"], json!({"grant_path": "/work/app/src", "recursive": true}));
        assert!(reach_field("relative/path").is_none());
        assert!(reach_field("/").is_none());
        assert_eq!(reach_field("/top").unwrap()["options"].as_array().unwrap().len(), 2, "nothing above but the root");
    }

    #[test]
    fn a_custom_rule_gets_its_id_from_its_name_and_matches_one_thing() {
        let forms = custom_rule_forms(&json!({"decisions": ["allow", "warn", "deny"], "categories": ["network"]}));
        assert_eq!(forms.len(), 3);
        let tool = &forms[0]["action"];
        assert_eq!((tool["method"].as_str(), tool["path"].as_str()), (Some("PUT"), Some("/api/policy/rule")));
        assert_eq!(tool["body"]["id"], json!({"$field": "name", "as": "slug", "prefix": "custom-"}));
        assert_eq!(tool["body"]["match"], json!({"tools": [{"$field": "value"}]}));
        assert_eq!(forms[1]["action"]["body"]["match"], json!({"categories": [{"$field": "value"}]}));
        assert_eq!(forms[2]["action"]["body"]["match"], json!({"command_patterns": [{"$field": "value"}]}));
    }

    #[test]
    fn editing_a_seat_reads_its_values_through_the_recorded_route_not_through_the_description() {
        let edit = seat_edit_action("codex", true);
        assert_eq!(edit["prefill"]["path"], "/api/config/seat/codex");
        assert_eq!(edit["prefill"]["fields"], json!({"env": "/config/env", "note": "/config/note"}));
        assert_eq!((edit["method"].as_str(), edit["path"].as_str()), (Some("PUT"), Some("/api/config/seat")));
        assert_eq!(edit["body"]["config"]["note"], json!({"$field": "note", "or": ""}), "an empty note is sent as text, not null");
        assert!(seat_edit_action("new-seat", false).get("prefill").is_none(), "nothing to read for a seat with no config");
        // The value-revealing handler is never called from the descriptions' source.
        assert!(!screens_source().contains("config_get_seat("));
    }

    #[test]
    fn delegations_need_a_member_and_offer_revoke_only_on_active_ones() {
        let none = delegations_blocks(None, "", None);
        assert!(none.iter().any(|b| b["kind"] == "notice"));
        assert!(none.iter().all(|b| b["kind"] != "table"));
        let blocks = delegations_blocks(
            None,
            "codex",
            Some(Ok(json!({
                "plugin_id": "codex", "retired": false, "roles": ["auditor", "witness"],
                "delegations": [
                    {"id": "11111111-aaaa", "scope": {"roles": ["auditor"], "actions": []}, "active": true, "revoked": false},
                    {"id": "22222222-bbbb", "scope": {"roles": [], "actions": ["scope.decide:codex:/w"]}, "active": false, "revoked": true},
                ],
            }))),
        );
        let table = blocks.iter().find(|b| b["kind"] == "table").unwrap();
        let rows = table["rows"].as_array().unwrap();
        assert_eq!(rows[0]["actions"][0]["path"], "/api/agents/codex/delegations/11111111-aaaa/revoke");
        assert_eq!(rows[0]["actions"][0]["fields"][0]["required"], true);
        assert!(rows[1]["actions"].as_array().unwrap().is_empty());
        assert_eq!(rows[1]["cells"][4], "revoked");
        let grant = blocks.iter().find(|b| b["kind"] == "form").unwrap();
        assert_eq!(grant["action"]["path"], "/api/agents/codex/delegations");
        let retired = delegations_blocks(None, "codex", Some(Ok(json!({"retired": true, "delegations": []}))));
        assert!(retired.iter().all(|b| b["kind"] != "form"), "a retired member cannot be granted to");
    }

    #[test]
    fn deployment_offers_only_what_this_machine_can_do() {
        let none = deployment_blocks(&json!({"deployment": {
            "state": "unknown", "running_build": "abc", "update_capable": false, "check_capable": false,
            "update_state": "unavailable", "auto_update": "absent"}}));
        assert!(none.iter().all(|b| b["kind"] != "actions"));
        let all = deployment_blocks(&json!({"deployment": {
            "state": "stale", "running_build": "abc", "current_build": "def", "note": "",
            "update_capable": true, "check_capable": true, "update_state": "idle", "auto_update": "off"}}));
        let actions = all.iter().find(|b| b["kind"] == "actions").unwrap()["actions"].as_array().unwrap();
        let labels: Vec<&str> = actions.iter().map(|a| a["label"].as_str().unwrap()).collect();
        assert_eq!(labels, ["Check for updates", "Update now", "Turn auto-update on"]);
        assert_eq!(actions[2]["body"], json!({"enabled": true}));
        assert!(actions.iter().all(|a| !a["confirm"].as_str().unwrap().is_empty()), "each asks first");
    }

    #[test]
    fn devices_says_not_yet_implemented_and_shows_the_record() {
        let blocks = devices_blocks(&json!({"constellation": {"devices": []}}));
        assert!(blocks[1]["text"].as_str().unwrap().starts_with("Not yet implemented"));
        assert!(blocks[2]["text"].as_str().unwrap().contains("devices"));
    }

    #[test]
    fn the_member_filter_is_shared_across_screens() {
        let c = member_choices(Some(&json!({"members": ["codex"], "orchestrators": [{"id": "claude-code"}]})), "kimi");
        assert_eq!(c["shared"], true);
        let values: Vec<&str> = c["options"].as_array().unwrap().iter().map(|o| o["value"].as_str().unwrap()).collect();
        assert_eq!(values, ["", "codex", "claude-code", "kimi"], "all, the known members, and the one selected");
    }
}
