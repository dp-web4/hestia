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

/// The dashboard's "add a rule" form. The rule id is derived from the name
/// (`custom-<slug>`), as the dashboard derives it.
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
    // One form, as on the dashboard: what the rule matches is a choice, and the choice
    // decides the shape of `match` (the option's value is that piece of the body, filled
    // from the "value" field).
    let mut kind = field("kind", "Matches", "select", true, "");
    kind["options"] = json!([
        {"value": {"categories": [input("value")]}, "label": "a category"},
        {"value": {"tools": [input("value")]}, "label": "a tool"},
        {"value": {"command_patterns": [input("value")]}, "label": "a command pattern"},
    ]);
    vec![form(
        "Add a custom rule",
        "A rule of your own, for every member, on top of the preset's.",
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
                "match": {"$field": "kind", "nested": true},
            }),
        )
        .fields(vec![
            field("name", "Rule name", "text", true, "Its id becomes custom-<name>."),
            kind,
            field(
                "value",
                "Value",
                "text",
                true,
                &format!("A tool's name, a command pattern, or one of the categories: {}.", categories.join(", ")),
            ),
            field("decision", "Decision", "select", true, "").option_values(decisions),
        ]),
    )]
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
        field("note", "Note", "text", false, "Why this config is what it is. A new note is required to change a capacity role (HESTIA_ROLE)."),
    ])
    .confirm(if configured {
        "Opening this editor read this seat's current values; the daemon recorded that read. \
         Saving replaces the seat's whole config."
    } else {
        "Saving creates this seat's config."
    })
    // The dashboard's question, in its words, when the capacity role is being changed. The
    // role it was comes from the values the editor opened with, not from this description.
    .ask(
        json!({"changed": "env.HESTIA_ROLE"}),
        &format!(
            "Change capacity role for {member} from {{was:env.HESTIA_ROLE|member}} to \
             {{field:env.HESTIA_ROLE|member}}?"
        ),
    );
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
        .confirm("Saving replaces that seat's whole config if it already has one.")
        .ask(
            json!({"changed": "env.HESTIA_ROLE"}),
            "Change capacity role for {field:plugin_id} from {was:env.HESTIA_ROLE|member} to \
             {field:env.HESTIA_ROLE|member}?",
        ),
    )
}

// ---------------------------------------------------------------------------------------
// Retiring members
// ---------------------------------------------------------------------------------------

fn retire_fields(reason_label: &str) -> Vec<Value> {
    vec![
        field("reason", reason_label, "text", true, "Recorded with the act."),
        field("ref", "Evidence pointer", "text", true, "Evidence pointer (required): where the reason is recorded."),
    ]
}

/// Retire one member, as the dashboard does it: a reason and an evidence pointer, sent
/// WITHOUT any override. If the daemon refuses because the member acted recently, or because
/// it could not count, its answer becomes a second question in the dashboard's words, and
/// only a "yes" to that sends again with `confirm_active`.
pub(super) fn retire_action(id: &str) -> Value {
    action(
        "Retire",
        "danger",
        "POST",
        format!("/api/agents/{}/retire", segment(id)),
        json!({"reason": input("reason"), "ref": input("ref")}),
    )
    .fields(retire_fields("Why?"))
    .confirm(&format!(
        "Retire \"{id}\" on this seat?\n\nIts standing grants are revoked and the row is hidden. \
         Not deletion: the chain keeps every act it made, and this is reversible."
    ))
    .follow_up(
        409,
        "acts_recently",
        &format!(
            "\"{id}\" has taken {{answer:acts_recently}} act(s) in the last {{answer:window_hours}}h — \
             this is a LIVE member, not a phantom.\n\nRetiring it revokes its standing grants. Continue?"
        ),
        json!({"confirm_active": true}),
    )
    .follow_up(
        409,
        "unmeasurable",
        &format!(
            "hestia could not count \"{id}\"'s recent acts, so whether it is live is unknown:\n\n\
             {{answer:error}}\n\nRetire it anyway? Only if you have checked yourself that it is not a live seat."
        ),
        json!({"confirm_active": true}),
    )
}

/// The dashboard's "retire all N never-acted ids": one reason and one evidence pointer, then
/// the same retire route once per id, never with an override. An id that has acted is
/// refused by the daemon and reported, not overridden.
pub(super) fn retire_never_acted_action(ids: Vec<String>) -> Value {
    let n = ids.len();
    action(
        &format!("Retire all {n} never-acted ids"),
        "danger",
        "POST",
        "/api/agents/{item}/retire".into(),
        json!({"reason": input("reason"), "ref": input("ref")}),
    )
    .fields(retire_fields(&format!("One reason for all {n} (recorded on each)")))
    .confirm(&format!(
        "Retire these {n} ids on this seat?\n\n  {}\n\nEach has never acted here. Each one's \
         standing, live and delegated authority is revoked. Not deletion; each is reversible.",
        ids.join("\n  ")
    ))
    .each(ids)
}

/// Hestia's own tools connect as members; they are not agents and are never "unaccounted".
const HESTIA_OWN_CLIENTS: &[&str] = &["hestia-cli", "agent-inventory"];

/// Members the registry has recorded and nothing on this machine accounts for: the
/// dashboard's "unaccounted" group, built the same way, from the inventory report and the
/// snapshot's members. Each row can be retired; two or more that never acted can be retired
/// in one go.
pub(super) fn unaccounted_blocks(report: &Value, snap: Option<&Value>) -> Vec<Value> {
    let Some(snap) = snap else { return Vec::new() };
    let mut accounted: Vec<String> = Vec::new();
    for d in list(report, "detail") {
        for key in ["member", "plugin"] {
            let id = text(d, key);
            if !id.is_empty() {
                accounted.push(id);
            }
        }
    }
    let retired: Vec<&str> = list(snap, "retired").iter().filter_map(Value::as_str).collect();
    let acts = |id: &str| -> u64 {
        list(snap, "trust")
            .iter()
            .filter(|t| text(t, "plugin_id") == id)
            .filter_map(|t| t.get("action_count").and_then(Value::as_u64))
            .sum()
    };
    let mut ids: Vec<String> = list(snap, "trust").iter().map(|t| text(t, "plugin_id")).collect();
    ids.extend(list(snap, "members").iter().filter_map(Value::as_str).map(str::to_string));
    ids.sort();
    ids.dedup();
    let orphans: Vec<(String, u64)> = ids
        .into_iter()
        .filter(|id| {
            !id.is_empty()
                && !accounted.contains(id)
                && !HESTIA_OWN_CLIENTS.contains(&id.as_str())
                && !retired.contains(&id.as_str())
        })
        .map(|id| {
            let n = acts(&id);
            (id, n)
        })
        .collect();
    if orphans.is_empty() {
        return Vec::new();
    }
    let never_acted: Vec<String> = orphans.iter().filter(|(_, n)| *n == 0).map(|(id, _)| id.clone()).collect();
    let rows: Vec<Value> = orphans
        .iter()
        .map(|(id, n)| {
            row(
                vec![id.clone(), if *n == 0 { "never acted".to_string() } else { format!("{n} act(s)") }],
                "warn",
                "",
                vec![retire_action(id)],
            )
        })
        .collect();
    let mut blocks = vec![
        table(
            "Recorded as a member here, and nothing on this machine accounts for it",
            vec![col("Member", 8), col("Acts", 4)],
            rows,
            "",
        ),
        paragraph(
            "A member id hestia has recorded, with no harness on disk behind it. A grant made \
             before the agent first connected looks like this, and so does a typo. Retiring \
             revokes its standing, live and delegated authority.",
        ),
    ];
    if never_acted.len() > 1 {
        blocks.push(actions_block(vec![retire_never_acted_action(never_acted)]));
    }
    blocks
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
            // No roles and no actions is a scope with no limit: say "unrestricted", as the
            // dashboard does, rather than show two empty cells that read as "nothing".
            let (roles, acts) = match (text(&scope, "roles"), text(&scope, "actions")) {
                (r, a) if r.is_empty() && a.is_empty() => ("unrestricted".to_string(), "unrestricted".to_string()),
                pair => pair,
            };
            row(
                vec![short, roles, acts, expires, state.to_string()],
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
        .fields(vec![field("reason", "Reason", "text", true, "Why remove its governance wiring? Recorded on the chain.")])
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

/// What the deployment is doing and the one thing the operator can ask for now: the same
/// decision, in the same order, as the dashboard's `renderDeployment`. Returns the status
/// line, a notice severity, and the control as (label, "check" | "update"), if any.
fn deployment_view(dep: &Value) -> (String, &'static str, Option<(&'static str, &'static str)>) {
    let state = text(dep, "state");
    let update_state = text(dep, "update_state");
    let updating = ["requested", "held", "running"].contains(&update_state.as_str());
    let failed = update_state == "failed";
    let check_capable = flag(dep, "check_capable");
    // Only a check can say whether a newer build exists; "up to date" is said only when a
    // check said so, with the time it said it.
    let check = if check_capable { dep.get("check").filter(|c| c.is_object()) } else { None };
    let check_state = match check {
        Some(c) => text(c, "state"),
        None if check_capable => "never".to_string(),
        None => "none".to_string(),
    };
    let checked = check
        .map(|c| text(c, "at"))
        .filter(|at| !at.is_empty())
        .map(|at| format!(" (checked {at})"))
        .unwrap_or_default();
    if state != "current" && state != "stale" {
        return ("Update status unknown.".into(), "info", None);
    }
    if updating {
        let what = if update_state == "held" { "Update held." } else { "Updating…" };
        return (what.into(), "info", None);
    }
    if update_state == "staged" {
        return ("Release staged: waiting for the root install step.".into(), "info", None);
    }
    if state == "stale" {
        // The running build is not the one this box last installed: an install did not finish.
        return ("Install incomplete.".into(), "warning", Some((if failed { "Retry update" } else { "Update" }, "update")));
    }
    if failed {
        return ("The last update failed.".into(), "error", Some(("Retry update", "update")));
    }
    match check_state.as_str() {
        "requested" | "checking" => ("Checking for updates…".into(), "info", None),
        "available" => (format!("Update available{checked}."), "warning", Some(("Update", "update"))),
        "up-to-date" => (format!("Up to date{checked}."), "success", Some(("Check for updates", "check"))),
        "failed" => (format!("The update check failed{checked}."), "error", Some(("Retry check", "check"))),
        "unchecked" => ("Not checked since this build.".into(), "info", Some(("Check for updates", "check"))),
        "never" => ("Not checked yet.".into(), "info", Some(("Check for updates", "check"))),
        // No check on this box: nothing here can see whether a newer build exists, so say
        // that, and offer the one action there is.
        _ => ("Update status unknown.".into(), "info", Some(("Update", "update"))),
    }
}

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

    // ONE control, whichever applies now: the dashboard's single button is "check" or
    // "update" (or absent) depending on what the supervisor last reported, and so is this.
    let (status, tone, control) = deployment_view(dep);
    blocks.push(notice(tone, &status));
    let mut actions = Vec::new();
    if flag(dep, "update_capable") {
        match control {
            Some((label, "check")) => actions.push(
                action(label, "normal", "POST", "/api/operator/deployment/check".into(), Value::Null)
                    .show(&["request_id"]),
            ),
            Some((label, _)) => actions.push(
                action(label, "primary", "POST", "/api/operator/deployment/update".into(), Value::Null)
                    .show(&["request_id"]),
            ),
            None => {}
        }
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
    if !flag(dep, "update_capable") {
        blocks.push(paragraph("This machine has no deploy supervisor the daemon can ask."));
    }
    if !actions.is_empty() {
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
            "Not yet implemented. Device / constellation management is a reserved slot, not a \
             finished screen. The daemon carries the real mechanism (paired device identities, \
             capabilities, liveness) and this view does not yet render or drive it. What \
             follows is the raw constellation field from the dashboard snapshot, shown so this \
             screen cannot imply your constellation is empty when it is only unrendered.",
        ),
    ];
    match snap.get("constellation").filter(|c| !c.is_null()) {
        Some(c) => blocks.push(paragraph(
            &serde_json::to_string_pretty(c).unwrap_or_else(|_| c.to_string()),
        )),
        None => blocks.push(paragraph("The snapshot loaded and carries no constellation field.")),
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
        ("/api/agents/:x/retire", Action("/api/agents/{}/retire")),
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
    /// would not be a described route), and with string continuations joined, so a sentence
    /// broken across source lines still reads as one.
    fn screens_source() -> String {
        let cut = |src: &str| src.split("\n#[cfg(test)]").next().unwrap_or("").to_string();
        let both = cut(include_str!("../screens.rs")) + &cut(include_str!("more.rs"));
        regex::Regex::new(r"\\\r?\n\s*").unwrap().replace_all(&both, "").to_string()
    }

    /// THE QUESTIONS TABLE. Every `confirm(` and `prompt(` in the dashboard page is a question
    /// the dashboard puts to the operator before it acts: a part of its text, and the text in
    /// the descriptions that asks the same thing (a confirmation, a follow-up question, or the
    /// help of the field that asks for the reason). Kept by hand, checked by machine, like the
    /// routes table: a question added to the page fails the test until it is described.
    const DASHBOARD_QUESTIONS: &[(&str, &str)] = &[
        ("Revoke delegation", "Revoke delegation {short} from {member}?"),
        ("Its standing grants are revoked and the row is hidden", "Its standing grants are revoked and the row is hidden"),
        ("Evidence pointer for retiring", "Evidence pointer (required): where the reason is recorded."),
        ("this is a LIVE member, not a phantom", "this is a LIVE member, not a phantom"),
        ("could not count", "hestia could not count"),
        ("Retire these", "Retire these {n} ids on this seat?"),
        ("One reason for all", "One reason for all {n} (recorded on each)"),
        ("Evidence pointer (required", "Evidence pointer (required)"),
        ("NOT restored", "are NOT restored"),
        ("Turn on scheduled auto-update?", "Turn on scheduled auto-update?"),
        ("Mark outbox #", "this frees the member's budget. Once only."),
        ("only (not the society)", "only (not the society)"),
        ("Change SOCIETY policy from", "Change SOCIETY policy from"),
        ("this loosening is recorded in the witness chain", "this loosening is recorded in the witness chain"),
        ("as a member of this society?", "as a member of this society?"),
        ("UNWIRE", "UNWIRE"),
        ("governance wiring?", "Why remove its governance wiring?"),
        ("BYPASS the gate for", "BYPASS the gate for"),
        ("act ungoverned?", "Why may it act ungoverned?"),
        ("Its registration goes back exactly as it was before the bypass", "Its registration goes back exactly as it was before the bypass"),
        ("Its value cannot be recovered", "Its value cannot be recovered"),
        ("has no allowed consumers, so ANY member could read it", "has no allowed consumers, so ANY member could read it"),
        ("Ratify ${what}", "Ratify this gate's installed bytes"),
        ("Forget the ratified expectation for", "Forget the ratified expectation for"),
        ("Change capacity role for", "Change capacity role for"),
        ("This WIDENS what the member may reach or do", "WIDENS what the member may reach or do"),
        ("This only narrows. Reason (optional)", "optional when it only narrows"),
        ("Save this change to the society floor, for EVERY member?", "Save this change to the society floor, for EVERY member?"),
        ("from the society floor?", "This narrows EVERY member at once."),
        ("Add to the society floor, for EVERY member without a grant of its own there?", "Add to the society floor, for EVERY member without a grant of its own there?"),
        ("Make this grant STANDING for", "Make this grant STANDING for"),
        ("Make this grant RECURSIVE for", "Make this grant RECURSIVE for"),
        ("Narrow this grant back to EXACTLY", "Narrow this grant back to EXACTLY"),
        ("MOVE this", "MOVE this"),
        ("this widens ${dest}'s reach", "this widens that member's reach"),
        ("DUPLICATE this grant for another member", "DUPLICATE this grant for another member"),
        ("Revoke live scope for", "Revoke live scope for"),
        ("Revoke standing scope for", "Revoke standing scope for"),
        ("This ends your membership now. Re-joining is a new application, not an undo.", "This ends your membership now. Re-joining is a new application, not an undo."),
        ("recorded by the hub", "recorded by the hub"),
    ];

    #[test]
    fn every_question_the_dashboard_asks_before_acting_is_asked_by_a_description() {
        let lines: Vec<&str> = DASHBOARD_HTML.lines().collect();
        let mut asked = 0;
        for (i, line) in lines.iter().enumerate() {
            if line.trim_start().starts_with("//") || !(line.contains("confirm(") || line.contains("prompt(")) {
                continue;
            }
            asked += 1;
            // A question's text may start on the line after the call.
            let window = lines[i..lines.len().min(i + 3)].join("\n");
            assert!(
                DASHBOARD_QUESTIONS.iter().any(|(fragment, _)| window.contains(fragment)),
                "the dashboard page asks a question (line {}) that no line of DASHBOARD_QUESTIONS accounts for: {}",
                i + 1,
                line.trim()
            );
        }
        assert!(asked >= 40, "the page's confirm()/prompt() calls were not found ({asked}): the pattern needs updating");
        let source = screens_source();
        for (fragment, needle) in DASHBOARD_QUESTIONS {
            assert!(DASHBOARD_HTML.contains(fragment), "DASHBOARD_QUESTIONS has a question the page no longer asks: {fragment}");
            assert!(source.contains(needle), "`{fragment}` is listed as asked, but `{needle}` is not in the screens source");
        }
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
        assert_eq!(forms.len(), 1, "one form, as on the dashboard");
        let add = &forms[0]["action"];
        assert_eq!((add["method"].as_str(), add["path"].as_str()), (Some("PUT"), Some("/api/policy/rule")));
        assert_eq!(add["body"]["id"], json!({"$field": "name", "as": "slug", "prefix": "custom-"}));
        assert_eq!(add["body"]["match"], json!({"$field": "kind", "nested": true}));
        let kinds: Vec<&Value> = add["fields"][1]["options"].as_array().unwrap().iter().map(|o| &o["value"]).collect();
        assert_eq!(
            kinds,
            [
                &json!({"categories": [{"$field": "value"}]}),
                &json!({"tools": [{"$field": "value"}]}),
                &json!({"command_patterns": [{"$field": "value"}]}),
            ]
        );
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
                    {"id": "33333333-cccc", "scope": {"roles": [], "actions": []}, "active": true, "revoked": false},
                ],
            }))),
        );
        let table = blocks.iter().find(|b| b["kind"] == "table").unwrap();
        let rows = table["rows"].as_array().unwrap();
        assert_eq!((&rows[0]["cells"][1], &rows[0]["cells"][2]), (&json!("auditor"), &json!("")));
        assert_eq!(
            (&rows[2]["cells"][1], &rows[2]["cells"][2]),
            (&json!("unrestricted"), &json!("unrestricted")),
            "a scope with no roles and no actions is unrestricted, not blank"
        );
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
        // One update control, whichever applies: the dashboard's single adaptive button.
        let control = |deployment: Value| -> Vec<(String, String)> {
            deployment_blocks(&json!({ "deployment": deployment }))
                .iter()
                .filter(|b| b["kind"] == "actions")
                .flat_map(|b| b["actions"].as_array().unwrap().clone())
                .filter(|a| a["path"] != "/api/operator/deployment/auto-update")
                .map(|a| (a["label"].as_str().unwrap().to_string(), a["path"].as_str().unwrap().to_string()))
                .collect()
        };
        let base = |check: Value, state: &str, update_state: &str| {
            json!({"state": state, "running_build": "abc", "update_capable": true, "check_capable": true,
                   "update_state": update_state, "auto_update": "absent", "check": check})
        };
        let check = "/api/operator/deployment/check".to_string();
        let update = "/api/operator/deployment/update".to_string();
        assert_eq!(control(base(json!({"state": "up-to-date", "at": "t"}), "current", "idle")), [("Check for updates".to_string(), check.clone())]);
        assert_eq!(control(base(json!({"state": "available", "at": "t"}), "current", "idle")), [("Update".to_string(), update.clone())]);
        assert_eq!(control(base(json!({"state": "failed", "at": "t"}), "current", "idle")), [("Retry check".to_string(), check.clone())]);
        assert_eq!(control(base(Value::Null, "current", "idle")), [("Check for updates".to_string(), check)], "never checked");
        assert_eq!(control(base(json!({"state": "up-to-date"}), "stale", "failed")), [("Retry update".to_string(), update.clone())]);
        assert_eq!(control(base(json!({"state": "up-to-date"}), "current", "failed")), [("Retry update".to_string(), update)]);
        assert!(control(base(json!({"state": "available"}), "current", "running")).is_empty(), "nothing to press while it runs");
        assert!(control(base(json!({"state": "checking"}), "current", "idle")).is_empty());
        assert!(control(base(json!({"state": "available"}), "unknown", "idle")).is_empty(), "unknown state offers nothing");
        // Auto-update: a toggle, with the dashboard's question before turning it on.
        let on = deployment_blocks(&json!({"deployment": {"state": "current", "update_capable": true,
            "check_capable": true, "update_state": "idle", "auto_update": "off"}}));
        let toggle = on.iter().filter(|b| b["kind"] == "actions").flat_map(|b| b["actions"].as_array().unwrap().clone())
            .find(|a| a["path"] == "/api/operator/deployment/auto-update").unwrap();
        assert_eq!(toggle["body"], json!({"enabled": true}));
        assert!(toggle["confirm"].as_str().unwrap().starts_with("Turn on scheduled auto-update?"));
    }

    #[test]
    fn retire_asks_again_only_when_the_daemon_says_the_member_is_live() {
        let a = retire_action("codex");
        assert_eq!(a["body"], json!({"reason": {"$field": "reason"}, "ref": {"$field": "ref"}}), "no override on the first send");
        let follow = a["follow_up"].as_array().unwrap();
        assert_eq!(follow.len(), 2);
        assert_eq!((follow[0]["status"].as_u64(), follow[0]["has"].as_str()), (Some(409), Some("acts_recently")));
        assert_eq!(follow[0]["resend"], json!({"confirm_active": true}));
        assert!(follow[0]["text"].as_str().unwrap().contains("{answer:acts_recently} act(s) in the last {answer:window_hours}h"));
        assert_eq!(follow[1]["has"], "unmeasurable");
        assert!(follow[1]["text"].as_str().unwrap().contains("{answer:error}"));
    }

    #[test]
    fn members_nothing_accounts_for_can_be_retired_one_by_one_or_all_that_never_acted_at_once() {
        let report = json!({"status": "OK", "detail": [{"agent": "claude", "member": "claude-code", "plugin": "claude-code"}]});
        let snap = json!({
            "members": ["claude-code", "codex-typo", "old-seat", "hestia-cli", "gone"],
            "retired": ["gone"],
            "trust": [{"plugin_id": "busy-orphan", "action_count": 3}, {"plugin_id": "claude-code", "action_count": 9}],
        });
        let blocks = unaccounted_blocks(&report, Some(&snap));
        let rows = blocks[0]["rows"].as_array().unwrap();
        let ids: Vec<&str> = rows.iter().map(|r| r["cells"][0].as_str().unwrap()).collect();
        assert_eq!(ids, ["busy-orphan", "codex-typo", "old-seat"], "not the accounted, the retired, or hestia's own tools");
        assert_eq!(rows[0]["actions"][0]["path"], "/api/agents/busy-orphan/retire");
        let bulk = &blocks.iter().find(|b| b["kind"] == "actions").unwrap()["actions"][0];
        assert_eq!(bulk["each"], json!({"items": ["codex-typo", "old-seat"]}), "only the ones that never acted");
        assert_eq!(bulk["path"], "/api/agents/{item}/retire");
        assert!(bulk.get("follow_up").is_none(), "a bulk act never overrides the live-member check");
        assert!(bulk["confirm"].as_str().unwrap().starts_with("Retire these 2 ids on this seat?"));
        // One never-acted id: its own button is enough, as on the dashboard.
        let one = unaccounted_blocks(&report, Some(&json!({"members": ["claude-code", "codex-typo"], "trust": []})));
        assert!(one.iter().all(|b| b["kind"] != "actions"));
        assert!(unaccounted_blocks(&report, None).is_empty());
    }

    #[test]
    fn a_seat_edit_asks_the_dashboards_role_question_from_values_the_editor_opened_with() {
        let edit = seat_edit_action("codex", true);
        assert_eq!(edit["ask"][0]["when"], json!({"changed": "env.HESTIA_ROLE"}));
        assert_eq!(
            edit["ask"][0]["text"],
            "Change capacity role for codex from {was:env.HESTIA_ROLE|member} to {field:env.HESTIA_ROLE|member}?"
        );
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
