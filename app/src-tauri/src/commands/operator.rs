//! Operator sign-in commands.
//!
//! The webview drives the handshake but never holds the credential: it may
//! submit an unlock passphrase and ask "am I signed in?" — the key bytes and
//! bearer token stay in the shell (`AppState.operator`).

use std::path::PathBuf;
use std::sync::Arc;

use tauri::{AppHandle, Manager, Runtime, State};
use zeroize::Zeroizing;

use crate::{identity_vault, operator, AppState};

fn default_vault_path<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map(|dir| dir.join("identity.vault"))
        .map_err(|e| format!("resolve app identity-vault directory: {e}"))
}

pub(crate) fn status_with_default_path<R: Runtime>(
    app: &AppHandle<R>,
    state: &AppState,
) -> Result<operator::OperatorStatus, String> {
    let mut status = state.operator_status();
    if !status.signed_in {
        let path = default_vault_path(app)?;
        status.vault_exists = path.exists();
        status.vault_path = Some(path.to_string_lossy().to_string());
        status.migration_available = operator::default_legacy_key_path().is_some();
    }
    Ok(status)
}

/// Unlock the encrypted identity vault and sign in. On first use only, a
/// legacy `~/.hestia/operator.key` is migrated into the app-owned vault after
/// the encrypted destination has been written, synced, and reopened.
#[tauri::command]
pub async fn operator_sign_in<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    passphrase: String,
    vault_path: Option<String>,
    accept_plain_http: Option<bool>,
) -> Result<operator::OperatorStatus, String> {
    let passphrase = Zeroizing::new(passphrase);
    if passphrase.is_empty() {
        return Err("enter the identity vault passphrase".into());
    }
    let default_path = default_vault_path(&app)?;
    let path = match vault_path {
        Some(p) if !p.trim().is_empty() => p,
        _ => default_path.to_string_lossy().to_string(),
    };
    let path = PathBuf::from(path);
    // Vault copy only (dp, 2026-09-25). An existing vault is opened and the
    // legacy file is not consulted; with no vault, the legacy credential at the
    // DEFAULT location is imported and left in place. The previous order tried
    // migration first whenever `operator.key` existed, so every sign-in re-read
    // the plaintext and a changed file could refuse it.
    let legacy = if path == default_path {
        operator::default_legacy_key_path()
    } else {
        None
    };
    // The sign-in handshake is itself an operator route whose shape can change: learn
    // whether this daemon speaks our API before sending it a credential.
    // One endpoint for the whole sign-in: the daemon that was probed is the one that mints the
    // session, and the session is published only if that daemon is still the one selected.
    let ep = state.endpoint();
    // An unencrypted connection to another machine carries the session in the clear: refused
    // unless the person accepted it for this address on the app's screen.
    if accept_plain_http == Some(true) {
        state.accept_plain_http(&ep);
    }
    crate::shell::require_transport(&state, &ep)?;
    crate::daemon::ensure_compatible(&state, &ep).await?;
    let vault = identity_vault::open_or_import(&path, legacy.as_deref(), passphrase.as_str())?;
    let session = operator::authenticate(&ep.url, Arc::new(vault)).await?;
    if !state.set_operator_for(&ep, session) {
        return Err(format!(
            "daemon changed in Settings during sign-in; the session from {} was discarded — sign in again",
            ep.url
        ));
    }
    Ok(state.operator_status())
}

#[tauri::command]
pub async fn operator_sign_out<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
) -> Result<operator::OperatorStatus, String> {
    state.clear_operator();
    status_with_default_path(&app, &state)
}
