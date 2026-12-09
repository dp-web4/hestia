use serde_json::Value;
use tauri::State;

use crate::AppState;

/// Point the app at another daemon. Only the app's own page may call this.
///
/// A different address is a new selection: a session held for the old daemon is never sent
/// to the new one, and the old daemon's page can no longer use the dashboard bridge (see
/// `shell.rs`). The unlocked vault is kept, so the new daemon is signed in to without asking
/// for the passphrase again.
#[tauri::command]
pub async fn set_daemon_url<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, AppState>,
    url: String,
) -> Result<Value, String> {
    let url = url.trim().trim_end_matches('/').to_string();
    crate::shell::daemon_origin(&url)?;
    state.set_daemon_url(&url);
    crate::persist_config(&app, &state);
    Ok(serde_json::json!({ "daemon_url": url }))
}
