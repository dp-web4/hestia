//! The window: the app's own page, the daemon's dashboard, and the two-command bridge between
//! them. The rules live in `crate::shell`; this file applies them to the real window.

use serde_json::Value;
use tauri::ipc::CapabilityBuilder;
use tauri::{AppHandle, Manager, Runtime, State, Url, Webview};

use crate::shell::{self, BRIDGE_PERMISSION, MAIN_WINDOW};
use crate::AppState;

/// Build the one window from tauri.conf.json (`"create": false` there, so it is built here
/// and can carry the two things a config file cannot):
///
/// * the navigation rule: the window goes only to the app's own page, or to the configured
///   daemon's origin while the vault is unlocked;
/// * the flag the dashboard reads to know it is inside the app.
pub fn create_main_window<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == MAIN_WINDOW)
        .cloned()
        .ok_or(tauri::Error::WindowNotFound)?;
    let handle = app.clone();
    tauri::WebviewWindowBuilder::from_config(app, &config)?
        .initialization_script(shell::SHELL_FLAG_SCRIPT)
        .on_navigation(move |url| {
            let state = handle.state::<AppState>();
            shell::navigation_allowed(&state, url, state.dev_url().as_ref())
        })
        .build()?;
    Ok(())
}

/// Where the app's own page lives. Learned from the page itself on its first status call;
/// the fallback is Tauri's fixed address for bundled pages on each platform.
fn home_url(state: &AppState) -> Url {
    state.home().unwrap_or_else(|| {
        let fixed = if cfg!(any(windows, target_os = "android")) {
            "http://tauri.localhost/"
        } else {
            "tauri://localhost/"
        };
        Url::parse(fixed).expect("a constant URL")
    })
}

/// Give the daemon's origin the two bridge commands, once per origin per run.
///
/// The capability is remote-only (`local(false)`), names this one origin, this one window and
/// the one permission that holds the two commands. Tauri cannot take a capability away again,
/// which is why every bridge command also checks the calling page against the daemon address
/// configured at that moment (`shell::session_for_page`, `shell::may_leave`).
pub fn grant_bridge<R: Runtime>(
    app: &AppHandle<R>,
    state: &AppState,
    daemon: &Url,
) -> Result<(), String> {
    let origin = shell::origin_string(daemon);
    if !state.note_granted(&origin) {
        return Ok(());
    }
    let id = format!(
        "dashboard-bridge-{}",
        origin
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            })
            .collect::<String>()
    );
    app.add_capability(
        CapabilityBuilder::new(id)
            .local(false)
            .remote(origin.clone())
            .window(MAIN_WINDOW)
            .permission(BRIDGE_PERMISSION),
    )
    .map_err(|e| format!("could not allow {origin} to ask the app for a session: {e}"))
}

/// What the app's own screen shows: the daemon address, what is on the other end of it, and
/// whether the identity vault is unlocked. Never a key or a token.
#[tauri::command]
pub async fn shell_status<R: Runtime>(
    app: AppHandle<R>,
    webview: Webview<R>,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    // Only the app's own page may call this (capabilities/default.json), so the address it is
    // called from is the address to come back to.
    if let Ok(here) = webview.url() {
        if shell::is_app_page(&here, state.dev_url().as_ref()) {
            state.set_home(here);
        }
    }
    let url = state.daemon_url();
    // Always a fresh probe: this is the screen that says what is on the other end.
    let h = crate::handshake::handshake(&url).await;
    state.store_handshake(&url, &h);
    let operator = super::operator::status_with_default_path(&app, &state)?;
    // "plain_http": another machine, not encrypted. The screen warns and asks before going on.
    let transport = match shell::daemon_origin(&url) {
        Ok(d) if !shell::is_private_transport(&d) => "plain_http",
        _ => "private",
    };
    Ok(serde_json::json!({
        "daemon_url": url,
        "handshake": h,
        "operator": operator,
        "transport": transport,
    }))
}

/// Leave the app's page for the daemon's dashboard. Only the app's own page may call this.
#[tauri::command]
pub async fn open_dashboard<R: Runtime>(
    app: AppHandle<R>,
    webview: Webview<R>,
    state: State<'_, AppState>,
    accept_plain_http: Option<bool>,
) -> Result<(), String> {
    let here = webview
        .url()
        .map_err(|e| format!("read the window address: {e}"))?;
    if accept_plain_http == Some(true) {
        state.accept_plain_http(&state.endpoint());
    }
    let target = shell::prepare_dashboard(&state, &here, state.dev_url().as_ref()).await?;
    grant_bridge(&app, &state, &target)?;
    webview
        .navigate(target)
        .map_err(|e| format!("could not open the dashboard: {e}"))
}

/// BRIDGE 1 of 2, callable by the daemon's dashboard page: a session token for that daemon.
/// No arguments. See `shell::session_for_page` for every condition.
#[tauri::command]
pub async fn dashboard_session<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let page = webview
        .url()
        .map_err(|e| format!("read the window address: {e}"))?;
    shell::session_for_page(&state, &page).await
}

/// BRIDGE 2 of 2, callable by the daemon's dashboard page: sign out and go back to the app's
/// own page. No arguments. The vault is locked again, so the dashboard cannot be reopened
/// without the passphrase.
#[tauri::command]
pub async fn dashboard_leave<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let page = webview
        .url()
        .map_err(|e| format!("read the window address: {e}"))?;
    shell::may_leave(&state, &page)?;
    state.clear_operator();
    webview
        .navigate(home_url(&state))
        .map_err(|e| format!("could not return to the app: {e}"))
}

/// Send the window back to the app's own page, from the menu. `sign_out` also locks the vault.
#[cfg(desktop)]
fn go_home<R: Runtime>(app: &AppHandle<R>, sign_out: bool) {
    let state = app.state::<AppState>();
    if sign_out {
        state.clear_operator();
    }
    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
        if sign_out {
            // The dashboard keeps its session token in the page's sessionStorage. The page drops
            // any saved token when it loads inside the app (index.html, the shell branch of
            // `auth`), which is the guarantee; this also forgets it in the page now, as the
            // page's own sign-out button does, rather than leaving it until the next load.
            // The script is a constant; nothing from the page or the daemon goes into it.
            let _ = window.eval("try { sessionStorage.removeItem('hestia_op_token'); } catch (_) {}");
        }
        let _ = window.navigate(home_url(&state));
    }
}

/// The way back when the dashboard cannot offer one (the daemon went away and the page is an
/// error page): a small window menu. On macOS it is added to the standard menu, so copy and
/// paste keep their shortcuts.
#[cfg(desktop)]
pub fn install_menu<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuBuilder, SubmenuBuilder};

    let hestia = SubmenuBuilder::new(app, "Connection")
        .text("shell-home", "Daemon and sign-in…")
        .text("shell-reload", "Reload")
        .separator()
        .text("shell-sign-out", "Sign out")
        .build()?;
    let menu = if cfg!(target_os = "macos") {
        let menu = Menu::default(app)?;
        menu.append(&hestia)?;
        menu
    } else {
        MenuBuilder::new(app).item(&hestia).build()?
    };
    app.set_menu(menu)?;
    app.on_menu_event(|app, event| match event.id().as_ref() {
        "shell-home" => go_home(app, false),
        "shell-sign-out" => go_home(app, true),
        "shell-reload" => {
            if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
                if let Ok(here) = window.url() {
                    let _ = window.navigate(here);
                }
            }
        }
        _ => {}
    });
    Ok(())
}
