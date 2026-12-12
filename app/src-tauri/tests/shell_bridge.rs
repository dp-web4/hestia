//! Who may call which app command, checked against what the app actually ships.
//!
//! The app is built here the way `run()` builds it (same command list, same capability and
//! permission files, through `tauri::generate_context!()`), but on Tauri's mock runtime, so no
//! window opens. Each call below is handed to Tauri's real message handler with the address of
//! the page it claims to come from, and Tauri's access control decides.
//!
//! What this pins:
//!   * the app's own page can use the app's screen (status) and none of the bridge;
//!   * the daemon's dashboard page can call NOTHING until the app allows its origin;
//!   * once allowed, it can call the two bridge commands and no other command at all, in
//!     particular not the ones that take a passphrase or change the daemon address;
//!   * a page on any other origin (another port, another host, https for http) can call
//!     nothing, before or after;
//!   * the retired per-page commands are gone for everyone.
//!
//! The rules the bridge commands apply themselves (which daemon is configured now, is the
//! vault unlocked) are tested against real sockets in `src/shell.rs`.

use hestia_app_lib::{shell, AppState};
use serde_json::{json, Value};
use tauri::ipc::{CallbackFn, InvokeBody};
use tauri::test::{get_ipc_response, mock_builder, MockRuntime, INVOKE_KEY};
use tauri::webview::InvokeRequest;
use tauri::{Manager, WebviewWindow, WebviewWindowBuilder};

const APP_PAGE: &str = "tauri://localhost/";

/// An address nothing listens on: bind a port, note it, release it.
fn closed_daemon() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    drop(l);
    url
}

fn call(
    w: &WebviewWindow<MockRuntime>,
    page: &str,
    cmd: &str,
    args: Value,
) -> Result<Value, String> {
    get_ipc_response(
        w,
        InvokeRequest {
            cmd: cmd.into(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: page.parse().unwrap(),
            body: InvokeBody::Json(args),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.to_string(),
        },
    )
    .map(|body| body.deserialize::<Value>().unwrap_or(Value::Null))
    .map_err(|e| {
        e.as_str()
            .map(str::to_string)
            .unwrap_or_else(|| e.to_string())
    })
}

/// Did the call get past access control and into the app's own code? The bridge commands
/// answer a page they do run for with one of these sentences (the mock window has no real
/// address and no daemon is listening, so they always refuse here, in their own words).
fn reached_the_app(err: &str) -> bool {
    err == shell::NOT_THE_DAEMON
        || err == shell::NOT_SIGNED_IN
        || err.contains("daemon unreachable")
        || err.starts_with("read the window address")
}

const LOCAL_ONLY: &[&str] = &[
    "shell_status",
    "set_daemon_url",
    "operator_sign_in",
    "operator_sign_out",
    "open_dashboard",
];
const BRIDGE: &[&str] = &["dashboard_session", "dashboard_leave"];
const RETIRED: &[&str] = &[
    "get_dashboard",
    "vault_list",
    "vault_set",
    "vault_delete",
    "grant_reach",
    "set_preset",
    "decide_gate_escalation",
    "gates_ratify",
    "get_remote_dashboard",
    "set_mode",
    "operator_status",
];

fn args_for(cmd: &str) -> Value {
    match cmd {
        "set_daemon_url" => json!({ "url": "http://127.0.0.1:1" }),
        "operator_sign_in" => {
            json!({ "passphrase": "x", "vaultPath": null, "acceptPlainHttp": true })
        }
        "open_dashboard" => json!({ "acceptPlainHttp": true }),
        _ => json!({}),
    }
}

#[test]
fn only_the_configured_daemons_page_reaches_the_bridge_and_only_the_bridge() {
    let app = hestia_app_lib::configure(mock_builder())
        .build(tauri::generate_context!())
        .expect("the app builds with its shipped capabilities");
    let w = WebviewWindowBuilder::new(&app, shell::MAIN_WINDOW, Default::default())
        .build()
        .unwrap();
    let daemon = closed_daemon();
    app.state::<AppState>().set_daemon_url(&daemon);
    let daemon_page = format!("{daemon}/");
    let port: u16 = daemon.rsplit(':').next().unwrap().parse().unwrap();
    let strangers = [
        format!("http://127.0.0.1:{}/", port.wrapping_add(1).max(1024)),
        format!("https://127.0.0.1:{port}/"),
        format!("http://localhost:{port}/"),
        format!("http://127.0.0.1.evil.example:{port}/"),
        "https://evil.example/".to_string(),
    ];

    // ---- the app's own page ----
    let status =
        call(&w, APP_PAGE, "shell_status", json!({})).expect("the app's page reads status");
    assert_eq!(status["daemon_url"], daemon);
    assert_eq!(status["operator"]["signed_in"], false);
    assert!(status.get("token").is_none() && status["operator"].get("token").is_none());
    for cmd in BRIDGE {
        let err = call(&w, APP_PAGE, cmd, json!({})).unwrap_err();
        assert!(
            !reached_the_app(&err),
            "the app's own page reached {cmd}: {err}"
        );
    }
    for cmd in RETIRED {
        assert!(
            call(&w, APP_PAGE, cmd, json!({})).is_err(),
            "retired command {cmd} still answers"
        );
    }

    // ---- before the app allows the daemon's origin: nothing, for anyone remote ----
    for page in strangers.iter().chain([&daemon_page]) {
        for cmd in BRIDGE.iter().chain(LOCAL_ONLY) {
            let err = call(&w, page, cmd, args_for(cmd)).unwrap_err();
            assert!(
                !reached_the_app(&err),
                "{page} reached {cmd} before any grant: {err}"
            );
        }
    }

    // ---- the app allows the configured daemon's origin (what open_dashboard does) ----
    hestia_app_lib::grant_dashboard_bridge(app.handle(), &daemon).unwrap();
    // Granting twice is a no-op, not an error.
    hestia_app_lib::grant_dashboard_bridge(app.handle(), &daemon).unwrap();

    for cmd in BRIDGE {
        let err = call(&w, &daemon_page, cmd, json!({})).unwrap_err();
        assert!(
            reached_the_app(&err),
            "the daemon's page should now reach {cmd} (and be answered by the app), got: {err}"
        );
    }
    // A deep link on the same origin is the same page as far as the rule goes.
    let err = call(
        &w,
        &format!("{daemon}/?view=govern#x"),
        "dashboard_session",
        json!({}),
    )
    .unwrap_err();
    assert!(reached_the_app(&err), "{err}");

    // ...and nothing else: not the passphrase command, not the address, not status.
    for cmd in LOCAL_ONLY.iter().chain(RETIRED) {
        let err = call(&w, &daemon_page, cmd, args_for(cmd)).unwrap_err();
        assert!(
            !reached_the_app(&err),
            "the daemon's page reached {cmd}: {err}"
        );
    }
    assert_eq!(
        app.state::<AppState>().daemon_url(),
        daemon,
        "a remote page changed the daemon address"
    );
    assert!(!app.state::<AppState>().operator_status().signed_in);
    // The remote page passed `acceptPlainHttp: true` above; the acceptance is the app
    // screen's to give, and a refused call must not have recorded it.
    let state = app.state::<AppState>();
    assert!(
        !state.plain_http_accepted(&state.endpoint()),
        "a remote page accepted plain http on the person's behalf"
    );

    // ---- every other origin still gets nothing ----
    for page in &strangers {
        for cmd in BRIDGE.iter().chain(LOCAL_ONLY) {
            let err = call(&w, page, cmd, args_for(cmd)).unwrap_err();
            assert!(
                !reached_the_app(&err),
                "{page} reached {cmd} after the grant: {err}"
            );
        }
    }
    assert_eq!(app.state::<AppState>().daemon_url(), daemon);
}

/// The two files that decide the above say what the test assumes they say.
#[test]
fn the_shipped_capability_and_permission_files_are_minimal() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let cap: Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("capabilities/default.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        cap["permissions"],
        json!(["local-shell"]),
        "the app's page gained a permission"
    );
    assert_eq!(cap["windows"], json!(["main"]));
    assert!(
        cap.get("remote").is_none(),
        "no origin is allowed by a file: only at run time"
    );
    let caps: Vec<_> = std::fs::read_dir(dir.join("capabilities"))
        .unwrap()
        .collect();
    assert_eq!(caps.len(), 1, "a second capability file appeared");

    let perms = std::fs::read_to_string(dir.join("permissions/shell.toml")).unwrap();
    for cmd in LOCAL_ONLY.iter().chain(BRIDGE) {
        assert_eq!(
            perms.matches(&format!("\"{cmd}\"")).count(),
            1,
            "{cmd} must be allowed exactly once"
        );
    }
    let bridge = &perms[perms.find("identifier = \"dashboard-bridge\"").unwrap()..];
    for cmd in LOCAL_ONLY {
        assert!(
            !bridge.contains(&format!("\"{cmd}\"")),
            "{cmd} leaked into the dashboard's permission"
        );
    }
    assert!(!perms.contains("commands.deny"));
}
