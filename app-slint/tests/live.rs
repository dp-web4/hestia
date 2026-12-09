//! The app against a real daemon, through everything but the pixels.
//!
//! Ignored by default; the `app-slint` workflow's live job runs it against a daemon built
//! from the same commit, with a throwaway home:
//!
//! ```text
//! HESTIA_APP_LIVE_DAEMON=http://127.0.0.1:7796 \
//! HESTIA_APP_VAULT=/tmp/app-slint-live/identity.vault \
//! HESTIA_APP_LIVE_PASSPHRASE=... \
//! HESTIA_APP_LIVE_SCOPE_PATH=/tmp/app-slint-live/ask.txt \
//!   cargo test --locked --test live -- --ignored --nocapture
//! ```
//!
//! It changes daemon state and creates a vault, so it refuses to start unless both are
//! throwaways: the daemon must be on this machine (a loopback address) and not on the
//! default port 7711, and `HESTIA_APP_VAULT` must name a file under the temporary directory.
//! If that vault does not exist yet and the app would create it by importing the daemon's
//! operator credential from `$HOME/.hestia`, that credential must be under the temporary
//! directory too (the workflow points `HOME` at the throwaway daemon's home).
//!
//! What it proves that the unit tests cannot: the sign-in the app ships works against this
//! daemon; every screen the daemon describes is something this app can draw; and the actions
//! in those descriptions, filled in exactly the way the dialog fills them, are accepted by
//! the daemon's existing routes and change what the next description shows. The test never
//! builds a request by hand: method, path and body all come from the description.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use hestia_app_slint::describe::{self, ActionSpec, FieldInput, FieldKind, Line, Op, View};
use hestia_app_slint::{daemon, operator, session, AppState};
use reqwest::Method;
use serde_json::Value;

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set for the live test"))
}

/// Is `path` inside the temporary directory? Plain components only, so `..` cannot climb out.
fn under_temp(path: &Path) -> bool {
    let plain = path.is_absolute() && path.components().all(|c| matches!(c, Component::RootDir | Component::Normal(_) | Component::Prefix(_)));
    let tmp = std::env::temp_dir();
    let tmp_real = tmp.canonicalize().unwrap_or_else(|_| tmp.clone());
    plain && path != tmp && path != tmp_real && (path.starts_with(&tmp) || path.starts_with(&tmp_real))
}

/// This test changes daemon state and creates a vault: refuse to run against anything but a
/// throwaway daemon on this machine and a throwaway vault.
fn refuse_unless_throwaway(daemon_url: &str) {
    let parsed = reqwest::Url::parse(daemon_url)
        .unwrap_or_else(|e| panic!("HESTIA_APP_LIVE_DAEMON {daemon_url:?} is not an address: {e}"));
    assert!(
        matches!(parsed.scheme(), "http" | "https") && session::is_loopback(&parsed),
        "refusing {daemon_url}: the live test only runs against a daemon on this machine (a loopback address)"
    );
    assert_ne!(
        parsed.port_or_known_default(),
        Some(7711),
        "refusing {daemon_url}: 7711 is the default daemon port; start a throwaway daemon on another"
    );
    let vault = std::env::var_os("HESTIA_APP_VAULT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .expect("HESTIA_APP_VAULT must name a throwaway vault file under the temporary directory");
    assert!(
        under_temp(&vault),
        "refusing HESTIA_APP_VAULT={}: it must be under {}",
        vault.display(),
        std::env::temp_dir().display()
    );
    assert_eq!(session::vault_path().unwrap(), vault, "the app opens the vault named by HESTIA_APP_VAULT");
    if session::vault_status().import_available {
        let key = operator::default_legacy_key_path().expect("import_available names a credential");
        assert!(
            under_temp(&key),
            "refusing: the new vault would be made by importing {}, which is not a throwaway credential",
            key.display()
        );
    }
}

async fn screen(state: &AppState, id: &str, params: &[(&str, &str)]) -> View {
    let params: HashMap<String, String> =
        params.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let v = daemon::get(state, &describe::screen_path(id, &params))
        .await
        .unwrap_or_else(|e| panic!("reading screen {id}: {e}"));
    describe::build_view(&v)
}

/// The action behind the button labelled `label` on `line`.
fn action<'a>(view: &'a View, line: &Line, label: &str) -> &'a ActionSpec {
    line.buttons
        .iter()
        .filter(|b| b.label == label)
        .find_map(|b| match &view.ops[b.op] {
            Op::Action(a) => Some(a),
            Op::Param { .. } => None,
        })
        .unwrap_or_else(|| {
            let offered: Vec<&str> = line.buttons.iter().map(|b| b.label.as_str()).collect();
            panic!("no \"{label}\" action on this line; offered: {offered:?}; line: {line:?}")
        })
}

fn rows<'a>(view: &'a View) -> impl Iterator<Item = &'a Line> {
    view.lines.iter().filter(|l| l.kind == "trow")
}

/// The form whose button is labelled `label`.
fn form<'a>(view: &'a View, label: &str) -> &'a ActionSpec {
    let line = view
        .lines
        .iter()
        .find(|l| l.kind == "form" && l.buttons.iter().any(|b| b.label == label))
        .unwrap_or_else(|| panic!("no form with a \"{label}\" button on screen {}", view.id));
    action(view, line, label)
}

/// Read until `read` finds what it is looking for. Some screens are built from the daemon's
/// cached dashboard snapshot, which catches up a moment after a change (the web dashboard
/// polls it for the same reason).
async fn until<T, F, Fut>(what: &str, mut read: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    for _ in 0..60 {
        if let Some(found) = read().await {
            return found;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    panic!("never happened within 30 s: {what}");
}

/// Perform an action the way the dialog does: typed text for the named fields, the
/// description's defaults for the rest, then the app's own checks, filling and transport.
async fn perform(state: &AppState, action: &ActionSpec, typed: &[(&str, &str)]) -> Result<Value, String> {
    let inputs = typed_inputs(action, typed);
    let was: Vec<FieldInput> = action.fields.iter().map(describe::initial_input).collect();
    converse(state, action, &inputs, &was).await.map(|(_, answer)| answer)
}

/// Use an action the way the window does, answering "yes" to every question: the checks, the
/// questions the description asks before sending, the send, and any follow-up question the
/// daemon's answer calls for (after which the request is sent again). Returns the questions
/// that were put, in order, and the daemon's final answer.
async fn converse(
    state: &AppState,
    action: &ActionSpec,
    inputs: &[FieldInput],
    was: &[FieldInput],
) -> Result<(Vec<String>, Value), String> {
    describe::check_request(action)?;
    let mut talk = describe::Conversation::start(action, inputs, was)?;
    let mut asked = Vec::new();
    while let Some(question) = talk.next_question() {
        asked.push(question);
    }
    let method = Method::from_bytes(action.method.as_bytes()).map_err(|e| e.to_string())?;
    loop {
        let body = talk.body().clone();
        let (status, answer) =
            session::request(state, method.clone(), &action.path, if body.is_null() { None } else { Some(body) }).await?;
        if let Some(question) = talk.after_answer(status, &answer) {
            asked.push(question);
            continue;
        }
        return if (200..300).contains(&status) {
            Ok((asked, answer))
        } else {
            Err(answer
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("daemon returned {status}")))
        };
    }
}

fn typed_inputs(action: &ActionSpec, typed: &[(&str, &str)]) -> Vec<FieldInput> {
    let inputs: Vec<FieldInput> = action
        .fields
        .iter()
        .map(|f| match typed.iter().find(|(name, _)| *name == f.name) {
            Some((_, v)) => match f.kind {
                FieldKind::Bool => FieldInput::Bool(*v == "true"),
                FieldKind::Select => FieldInput::Choice(
                    f.options
                        .iter()
                        .position(|(value, _)| value.as_str() == Some(*v))
                        .unwrap_or_else(|| panic!("\"{v}\" is not an option of {}", f.name)),
                ),
                _ => FieldInput::Text(v.to_string()),
            },
            None => describe::initial_input(f),
        })
        .collect();
    inputs
}

#[tokio::test]
#[ignore = "needs a throwaway daemon; run by the app-slint workflow"]
async fn sign_in_draw_every_screen_and_act_through_the_descriptions() {
    let url = env("HESTIA_APP_LIVE_DAEMON");
    refuse_unless_throwaway(&url);
    let passphrase = env("HESTIA_APP_LIVE_PASSPHRASE");
    let scope_path = env("HESTIA_APP_LIVE_SCOPE_PATH");

    // ---- connect and sign in, with the code the window calls ----
    let state = AppState::new();
    let h = session::connect(&state, &url).await;
    assert!(h.state.usable(), "the daemon built from this commit must be compatible: {h:?}");
    let who = session::sign_in(&state, passphrase.clone()).await.expect("sign-in");
    println!("signed in as {who}");
    // A wrong passphrase, against the same daemon and the same vault file, opens nothing.
    let other = AppState::new();
    assert!(session::connect(&other, &url).await.state.usable());
    let wrong = session::sign_in(&other, format!("{passphrase}-wrong")).await.unwrap_err();
    println!("wrong passphrase: {wrong}");
    assert!(!wrong.contains("unreachable") && !wrong.contains("incompatible"), "{wrong}");
    assert!(other.operator_vault().is_none(), "no session and no unlocked vault after a wrong passphrase");

    // ---- every screen the daemon lists is one this app can draw ----
    let manifest = describe::parse_manifest(&daemon::get(&state, "/api/screens").await.expect("the list of screens"));
    assert_eq!(manifest.vocabulary, u64::from(describe::VOCABULARY), "daemon and app are built from one commit");
    assert!(manifest.screens.len() >= 10, "{:?}", manifest.screens);
    for s in &manifest.screens {
        let view = screen(&state, &s.id, &[]).await;
        assert_eq!(view.id, s.id);
        assert!(!view.lines.is_empty(), "{}: an empty screen", s.id);
        for line in &view.lines {
            assert!(
                !(line.kind == "notice" && line.text.contains("cannot draw")),
                "{}: the daemon described something this app cannot draw: {}",
                s.id,
                line.text
            );
        }
        println!("{}: {} lines, {} operations", s.id, view.lines.len(), view.ops.len());
    }

    // ---- vault: add a credential, see it listed without its value, delete it ----
    let vault = screen(&state, "govern.vault", &[]).await;
    let add = form(&vault, "Add");
    let refused = perform(&state, add, &[("name", "live-test-cred")]).await.unwrap_err();
    assert!(refused.contains("Value") && refused.contains("required"), "refused before sending: {refused}");
    perform(&state, add, &[("name", "live-test-cred"), ("value", "s3cret-live-value"), ("allowed_consumers", "claude-code")])
        .await
        .expect("adding a credential through the described action");
    let vault = screen(&state, "govern.vault", &[]).await;
    assert!(!format!("{vault:?}").contains("s3cret-live-value"), "the description leaked a vault value");
    let row = rows(&vault).find(|l| l.cells[0] == "live-test-cred").expect("the new entry is listed");
    assert_eq!(row.cells[1], "claude-code", "who may read it");
    let delete = action(&vault, row, "Delete");
    let mistyped = perform(&state, delete, &[("confirm_name", "live-test")]).await.unwrap_err();
    assert!(mistyped.contains("must be exactly"), "{mistyped}");
    perform(&state, delete, &[("confirm_name", "live-test-cred")]).await.expect("deleting it");
    let vault = screen(&state, "govern.vault", &[]).await;
    assert!(rows(&vault).all(|l| l.cells[0] != "live-test-cred"), "the entry is gone");
    // A daemon-owned entry offers no delete at all.
    let owned = rows(&vault).find(|l| l.cells[1] == "the daemon").expect("the daemon's own entries are listed");
    assert!(owned.buttons.is_empty(), "{owned:?}");

    // ---- policy: change one rule's decision, see it marked, put it back ----
    let policy = screen(&state, "govern.policy", &[]).await;
    let rule = rows(&policy)
        .find(|l| l.cells.get(4).map(String::as_str) == Some("preset") && l.buttons.iter().any(|b| b.label == "Set decision"))
        .expect("a preset rule")
        .clone();
    let name = rule.cells[0].clone();
    let other = if rule.cells[2] == "warn" { "deny" } else { "warn" };
    perform(&state, action(&policy, &rule, "Set decision"), &[("decision", other)])
        .await
        .expect("overriding a rule's decision");
    let policy = screen(&state, "govern.policy", &[]).await;
    let changed = rows(&policy).find(|l| l.cells[0] == name).expect("the rule is still listed").clone();
    assert_eq!((changed.cells[2].as_str(), changed.cells[4].as_str()), (other, "changed"));
    perform(&state, action(&policy, &changed, "Revert"), &[]).await.expect("reverting the override");
    let policy = screen(&state, "govern.policy", &[]).await;
    let back = rows(&policy).find(|l| l.cells[0] == name).unwrap();
    assert_eq!((back.cells[2].as_str(), back.cells[4].as_str()), (rule.cells[2].as_str(), "preset"));

    // ---- ledger: the pending scope request is announced, approved with a reason, revoked ----
    let waiting = until("the pending scope request is announced on every screen", || async {
        let manifest = describe::parse_manifest(&daemon::get(&state, "/api/screens").await.unwrap());
        manifest.attention.into_iter().find(|a| a.text.contains("scope request"))
    })
    .await;
    assert_eq!(waiting.screen, "govern.ledger");
    assert_eq!(waiting.params.get("status").map(String::as_str), Some("open"));
    let ledger = screen(&state, "govern.ledger", &[("status", "open")]).await;
    let ask = rows(&ledger)
        .find(|l| l.cells[0] == "scope request" && l.sub.contains(&scope_path))
        .unwrap_or_else(|| panic!("the pending scope request is not on the ledger: {:?}", ledger.lines))
        .clone();
    assert_eq!(ask.cells[1], "open");
    let approve = action(&ledger, &ask, "Approve for now");
    let no_reason = perform(&state, approve, &[]).await.unwrap_err();
    assert!(no_reason.contains("Reason") && no_reason.contains("required"), "an approval needs a reason: {no_reason}");
    perform(&state, approve, &[("reason", "live test: this one file is fine to read")])
        .await
        .expect("approving the request through the described action");
    // Deciding it again is not an error of the operator's: the daemon says it is settled.
    let again = perform(&state, approve, &[("reason", "second click")]).await;
    assert!(again.is_err(), "a second decision must be refused by the daemon");
    let ledger = screen(&state, "govern.ledger", &[("status", "all")]).await;
    let decided = rows(&ledger)
        .find(|l| l.cells[0] == "scope request" && l.sub.contains(&scope_path))
        .expect("the request is still on the ledger");
    assert_eq!(decided.cells[1], "approved", "{decided:?}");
    assert!(decided.buttons.is_empty(), "a decided request offers no decision");

    let is_grant = |l: &Line| l.cells.get(3).map(String::as_str) == Some(scope_path.as_str());
    let (grants, grant) = until("the approved path appears among the grants", || async {
        let grants = screen(&state, "govern.grants", &[]).await;
        let grant = rows(&grants).find(|l| is_grant(*l)).cloned();
        grant.map(|g| (grants, g))
    })
    .await;
    assert_eq!((grant.cells[0].as_str(), grant.cells[1].as_str()), ("claude-code", "live"));
    perform(&state, action(&grants, &grant, "Revoke"), &[("reason", "live test done")])
        .await
        .expect("revoking the grant");
    until("the revoked grant disappears", || async {
        let grants = screen(&state, "govern.grants", &[]).await;
        let gone = !rows(&grants).any(|l| is_grant(l));
        gone.then_some(())
    })
    .await;

    // ---- policy: add a custom rule (its id derived from its name), then remove it ----
    let policy = screen(&state, "govern.policy", &[]).await;
    perform(&state, form(&policy, "Add rule"), &[("name", "Live test rule"), ("value", "LiveTestTool"), ("decision", "warn")])
        .await
        .expect("adding a custom rule through the described form");
    let policy = screen(&state, "govern.policy", &[]).await;
    let custom = rows(&policy)
        .find(|l| l.cells[0] == "Live test rule")
        .unwrap_or_else(|| panic!("the custom rule is not listed: {:?}", policy.lines))
        .clone();
    assert!(custom.cells[1].contains("LiveTestTool"), "{custom:?}");
    let remove = action(&policy, &custom, "Remove");
    assert!(remove.path.ends_with("/custom-live-test-rule"), "the id is the slug of the name: {}", remove.path);
    perform(&state, remove, &[]).await.expect("removing the custom rule");
    let policy = screen(&state, "govern.policy", &[]).await;
    assert!(rows(&policy).all(|l| l.cells[0] != "Live test rule"));

    // ---- runtime config: create a seat's config, then edit it from its recorded values ----
    let config = screen(&state, "govern.config", &[]).await;
    perform(
        &state,
        form(&config, "Configure"),
        &[("plugin_id", "live-test-seat"), ("env", "LIVE_TEST_KEY=live-value-7731"), ("note", "live test")],
    )
    .await
    .expect("creating a seat config through the described form");
    let config = screen(&state, "govern.config", &[]).await;
    assert!(!format!("{config:?}").contains("live-value-7731"), "the description leaked a config value");
    let seat = rows(&config)
        .find(|l| l.cells[0] == "live-test-seat")
        .unwrap_or_else(|| panic!("the new seat is not listed: {:?}", config.lines))
        .clone();
    assert!(seat.cells[1].contains("LIVE_TEST_KEY"), "key names are listed: {seat:?}");
    let edit = action(&config, &seat, "Inspect and edit");
    describe::check_request(edit).unwrap();
    // What the app does when the editor opens: read the values by the route the action names.
    let prefill = edit.prefill.as_ref().expect("an edit starts from the current values");
    let current = daemon::get(&state, &prefill.path).await.expect("the recorded read of the seat's values");
    let mut inputs = describe::prefilled_inputs(edit, &current);
    assert_eq!(inputs[0], FieldInput::Text("LIVE_TEST_KEY=live-value-7731".into()));
    assert_eq!(inputs[1], FieldInput::Text("live test".into()));
    inputs[0] = FieldInput::Text("LIVE_TEST_KEY=live-value-7731\nSECOND_KEY=two".into());
    let values = describe::collect_values(edit, &inputs).unwrap();
    let body = describe::fill_body(&edit.body, &values).unwrap();
    daemon::send(&state, Method::PUT, &edit.path, Some(body)).await.expect("saving the edited seat config");
    let config = screen(&state, "govern.config", &[]).await;
    let seat = rows(&config).find(|l| l.cells[0] == "live-test-seat").unwrap();
    assert!(seat.cells[1].contains("LIVE_TEST_KEY") && seat.cells[1].contains("SECOND_KEY"), "{seat:?}");
    // The read of the values is on the record, as it is when the dashboard makes it.
    let acts = screen(&state, "govern.acts", &[]).await;
    assert!(
        rows(&acts).any(|l| l.cells[3] == "config_seat_inspected"),
        "opening the editor must leave the daemon's record of who looked"
    );

    // ---- agents: a display name, set and cleared; the member filter follows across screens ----
    let agents = screen(&state, "agents", &[]).await;
    let row = rows(&agents)
        .find(|l| l.cells[0].contains("claude-code"))
        .unwrap_or_else(|| panic!("claude-code is not among the members: {:?}", agents.lines))
        .clone();
    perform(&state, action(&agents, &row, "Set display name"), &[("alias", "Live Claude")])
        .await
        .expect("setting a display name");
    let agents = screen(&state, "agents", &[]).await;
    let named = rows(&agents).find(|l| l.cells[0] == "Live Claude (claude-code)").expect("the display name is shown").clone();
    perform(&state, action(&agents, &named, "Clear display name"), &[]).await.expect("clearing it");
    let agents = screen(&state, "agents", &[]).await;
    assert!(rows(&agents).all(|l| !l.cells[0].starts_with("Live Claude")));
    let shared_filter = agents.ops.iter().any(|op| matches!(op, Op::Param { name, shared: true, .. } if name == "member"));
    assert!(shared_filter, "the member filter is marked as shared across screens");
    let mine = screen(&state, "govern.grants", &[("member", "claude-code")]).await;
    assert!(mine.lines.iter().any(|l| l.kind == "choices" && l.buttons.iter().any(|b| b.label == "claude-code" && b.style == "selected")));
    let delegations = screen(&state, "govern.delegations", &[("member", "claude-code")]).await;
    assert!(delegations.lines.iter().all(|l| !(l.kind == "notice" && l.text.contains("cannot draw"))));

    // ---- runtime config: changing the capacity role is asked about, in the dashboard's words ----
    for (role, expected) in [
        ("builder", "Change capacity role for live-test-seat from member to builder?"),
        ("reviewer", "Change capacity role for live-test-seat from builder to reviewer?"),
    ] {
        let config = screen(&state, "govern.config", &[]).await;
        let seat = rows(&config).find(|l| l.cells[0] == "live-test-seat").unwrap().clone();
        let edit = action(&config, &seat, "Inspect and edit");
        let current = daemon::get(&state, &edit.prefill.as_ref().unwrap().path).await.expect("reading the seat's values");
        let was = describe::prefilled_inputs(edit, &current);
        let inputs = vec![
            FieldInput::Text(format!("LIVE_TEST_KEY=live-value-7731\nSECOND_KEY=two\nHESTIA_ROLE={role}")),
            FieldInput::Text(format!("live test: this seat now runs as {role}")),
        ];
        let (asked, _) = converse(&state, edit, &inputs, &was).await.expect("changing the capacity role");
        assert_eq!(asked, [expected], "the role question, worded from the values the editor opened with");
    }
    // The same edit with the role unchanged asks nothing.
    let config = screen(&state, "govern.config", &[]).await;
    let seat = rows(&config).find(|l| l.cells[0] == "live-test-seat").unwrap().clone();
    let edit = action(&config, &seat, "Inspect and edit");
    let current = daemon::get(&state, &edit.prefill.as_ref().unwrap().path).await.unwrap();
    let was = describe::prefilled_inputs(edit, &current);
    let mut inputs = was.clone();
    inputs[0] = FieldInput::Text("LIVE_TEST_KEY=live-value-7731\nHESTIA_ROLE=reviewer".into());
    let (asked, _) = converse(&state, edit, &inputs, &was).await.expect("an edit that keeps the role");
    assert!(asked.is_empty(), "no role question when the role does not change: {asked:?}");

    // ---- agents: retiring a member that acted is refused, asked about, and only then done ----
    let agents = screen(&state, "agents", &[]).await;
    let row = rows(&agents).find(|l| l.cells[0].contains("claude-code")).expect("claude-code is a member").clone();
    let retire = action(&agents, &row, "Retire");
    let inputs = typed_inputs(retire, &[("reason", "live test: retire then reinstate"), ("ref", "PR 1835 live test")]);
    // What the first send carries: no override. The daemon must refuse it for a live member.
    let first = describe::Conversation::start(retire, &inputs, &inputs).unwrap();
    assert!(first.body().get("confirm_active").is_none(), "{}", first.body());
    let (status, refusal) = session::request(&state, Method::POST, &retire.path, Some(first.body().clone())).await.unwrap();
    assert_eq!(status, 409, "a member that acted recently is not retired on the first ask: {refusal}");
    assert!(refusal["acts_recently"].as_u64().is_some_and(|n| n > 0), "{refusal}");
    // Through the conversation: the refusal becomes the dashboard's second question; "yes" retires.
    let (asked, _) = converse(&state, retire, &inputs, &inputs).await.expect("retiring after the second question");
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(
        asked[0].starts_with("\"claude-code\" has taken ") && asked[0].contains("act(s) in the last ")
            && asked[0].contains("this is a LIVE member, not a phantom") && asked[0].ends_with("Continue?"),
        "{}",
        asked[0]
    );
    assert!(!asked[0].contains("{answer:"), "the daemon's numbers are filled in: {}", asked[0]);
    // Retired members are listed with a way back; reinstate, so the daemon is left as found.
    let (agents, retired) = until("the retired member is listed", || async {
        let agents = screen(&state, "agents", &[]).await;
        let found = rows(&agents)
            .find(|l| l.cells[0] == "claude-code" && l.buttons.iter().any(|b| b.label == "Reinstate"))
            .cloned();
        found.map(|r| (agents, r))
    })
    .await;
    perform(&state, action(&agents, &retired, "Reinstate"), &[("reason", "live test done")]).await.expect("reinstating");

    // ---- sign out forgets the session ----
    session::sign_out(&state);
    let after = daemon::get(&state, "/api/screens").await.unwrap_err();
    assert!(after.contains("not signed in"), "{after}");
}
