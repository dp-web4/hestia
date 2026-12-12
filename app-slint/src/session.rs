//! Connecting and signing in: where the identity vault and the remembered daemon address
//! live, and the sign-in itself.
//!
//! The cryptography and the wire protocol are not here. They are the Tauri app's own modules,
//! compiled into this crate unchanged (see `lib.rs`): `identity_vault` opens the encrypted
//! vault with the passphrase, `identity` builds the request the three keys sign, `operator`
//! runs the challenge and gets the session token, `handshake` checks the daemon's version and
//! `daemon` sends every later request with the token attached.
//!
//! DUPLICATION, TO FOLD LATER. `sign_in` repeats the order of steps in the Tauri command
//! `operator_sign_in` (`app/src-tauri/src/commands/operator.rs`), which cannot be reused
//! because it is written against Tauri's handles. About twenty lines.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::{daemon, handshake, identity_vault, operator, AppState};

/// The Tauri app's identifier. The vault lives in that app's data directory, so both apps
/// open the same identity and nobody has two vaults to keep in step.
const TAURI_APP_ID: &str = "com.web4.hestia";
/// This app's own directory name, for the remembered daemon address.
const CONFIG_DIR: &str = "hestia-app-slint";

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

fn env_dir(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// The per-user data directory, by the platform's convention (what Tauri's `app_data_dir`
/// resolves to before the app identifier is appended).
fn data_root() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        home().map(|h| h.join("Library").join("Application Support"))
    } else if cfg!(windows) {
        env_dir("APPDATA")
    } else {
        env_dir("XDG_DATA_HOME").or_else(|| home().map(|h| h.join(".local").join("share")))
    }
}

fn config_root() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        home().map(|h| h.join("Library").join("Application Support"))
    } else if cfg!(windows) {
        env_dir("APPDATA")
    } else {
        env_dir("XDG_CONFIG_HOME").or_else(|| home().map(|h| h.join(".config")))
    }
}

/// Where the identity vault is: `HESTIA_APP_VAULT` if set, otherwise the same file the Tauri
/// app uses.
pub fn vault_path() -> Result<PathBuf, String> {
    if let Some(p) = env_dir("HESTIA_APP_VAULT") {
        return Ok(p);
    }
    default_vault_path()
}

fn default_vault_path() -> Result<PathBuf, String> {
    data_root()
        .map(|d| d.join(TAURI_APP_ID).join("identity.vault"))
        .ok_or_else(|| "cannot find this user's data directory (HOME is not set)".to_string())
}

fn config_file() -> Option<PathBuf> {
    config_root().map(|d| d.join(CONFIG_DIR).join("config.json"))
}

/// The daemon address saved by the last run, if any.
pub fn load_daemon_url() -> Option<String> {
    let raw = std::fs::read_to_string(config_file()?).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    v.get("daemon_url")?.as_str().map(str::to_string)
}

/// Remember the daemon address for the next run. Best effort: a read-only home must not stop
/// the app from working.
pub fn save_daemon_url(url: &str) {
    let Some(path) = config_file() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_string_pretty(&serde_json::json!({ "daemon_url": url })) {
        let _ = std::fs::write(path, json);
    }
}

/// Tidy and check a typed daemon address: `http(s)://host[:port]` and nothing else.
///
/// The address is parsed the way the request library parses it, and what comes back is that
/// parse written out again, so the address the plain-http rule judges is the address the app
/// connects to. Text that only looks like a local address (for example a backslash before an
/// `@`, which the parser reads as the start of a path) is refused. Same rule as the Tauri
/// app's `daemon_origin` (#1834): no user name or password, no path, query or fragment.
pub fn normalize_url(raw: &str) -> Result<String, String> {
    let typed = raw.trim();
    let bad = |why: &str| format!("\"{typed}\" is not a daemon address; expected http://host:port ({why})");
    let url = reqwest::Url::parse(typed).map_err(|e| bad(&e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(bad("http:// or https:// only"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(bad("no user name or password"));
    }
    if !matches!(url.path(), "" | "/") || url.query().is_some() || url.fragment().is_some() {
        return Err(bad("no path, query or fragment"));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(bad("no host"));
    }
    Ok(url.origin().ascii_serialization())
}

/// Is this address this machine itself: a loopback IP (`127.0.0.0/8`, `::1`) or exactly the
/// name `localhost`? Decided on the parsed host, so a lookalike name such as
/// `127.0.0.1.example.org` is a name, not loopback. Same rule as #1834's
/// `is_private_transport`.
pub fn is_loopback(url: &reqwest::Url) -> bool {
    let host = url.host_str().unwrap_or("");
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    match bare.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => host.eq_ignore_ascii_case("localhost"),
    }
}

/// Is `url` plain http to a machine other than this one? Then the session token, and
/// everything the screens show, crosses the network unencrypted, and the sign-in view says so.
/// (The web dashboard and the desktop app have the same exposure; this app names it.)
///
/// Decided on the host the request library parses out of `url`, never on the text. An
/// address that does not parse counts as exposed; it cannot be contacted anyway.
pub fn plain_http_to_another_machine(url: &str) -> bool {
    match reqwest::Url::parse(url.trim()) {
        Ok(parsed) => parsed.scheme() != "https" && !is_loopback(&parsed),
        Err(_) => true,
    }
}

/// May anything at all be sent to `url`? Yes for https and for this machine. For plain http
/// to another machine, only when the operator accepted exactly that address (`accepted`) in
/// this run. Acceptance is never saved, and accepting one address accepts no other. This is
/// the same rule as the Tauri app's (#1834): until accepted, no version check, no sign-in,
/// nothing.
pub fn may_contact(url: &str, accepted: Option<&str>) -> Result<(), String> {
    if !plain_http_to_another_machine(url) || accepted == Some(url) {
        return Ok(());
    }
    Err(format!(
        "Not contacted. {url} is plain http to another machine, so the session and everything \
         shown would travel unencrypted, readable by anyone on the network path. Use https, or \
         run the app on the daemon's machine. To go ahead anyway, tick the box to accept this \
         for this address; the app asks again every time it starts."
    ))
}

/// What the sign-in screen shows before anyone has signed in.
#[derive(Debug, Clone, Default)]
pub struct VaultStatus {
    pub path: String,
    pub exists: bool,
    /// No vault yet, but the daemon's own operator credential is on this machine and can be
    /// imported into a new vault on first sign-in.
    pub import_available: bool,
}

pub fn vault_status() -> VaultStatus {
    match vault_path() {
        Ok(path) => {
            let exists = path.exists();
            VaultStatus {
                import_available: !exists
                    && default_vault_path().is_ok_and(|d| d == path)
                    && operator::default_legacy_key_path().is_some(),
                exists,
                path: path.to_string_lossy().to_string(),
            }
        }
        Err(e) => VaultStatus { path: e, ..VaultStatus::default() },
    }
}

/// Point the app at `url`, check that daemon's version, and say what was found.
pub async fn connect(state: &AppState, url: &str) -> handshake::Handshake {
    state.set_daemon_url(url);
    state.forget_handshake();
    let ep = state.endpoint();
    daemon::current_handshake(state, &ep).await
}

/// Unlock the vault with `passphrase` and sign in to the selected daemon.
///
/// The order matters and matches the Tauri app: check the daemon speaks this app's API before
/// showing it anything; open the vault (or, on first use only, import the daemon's local
/// operator credential into a new one); run the three-key challenge; keep the session only if
/// the daemon it came from is still the one selected.
pub async fn sign_in(state: &AppState, passphrase: String) -> Result<String, String> {
    let passphrase = zeroize::Zeroizing::new(passphrase);
    if passphrase.is_empty() {
        return Err("enter the identity vault passphrase".into());
    }
    let path = vault_path()?;
    let legacy = if default_vault_path().is_ok_and(|d| d == path) {
        operator::default_legacy_key_path()
    } else {
        None
    };
    let ep = state.endpoint();
    daemon::ensure_compatible(state, &ep).await?;
    // Opening the vault stretches the passphrase (64 MiB, several passes): off the async
    // threads, so the window keeps answering while it runs.
    let vault = tokio::task::spawn_blocking(move || {
        open_vault(&path, legacy.as_deref(), passphrase.as_str())
    })
    .await
    .map_err(|e| format!("opening the vault did not finish: {e}"))??;
    let session = operator::authenticate(&ep.url, Arc::new(vault)).await?;
    let who = session.lct_id.clone();
    if !state.set_operator_for(&ep, session) {
        return Err(format!(
            "the daemon address changed during sign-in; the session from {} was discarded. Sign in again.",
            ep.url
        ));
    }
    Ok(who)
}

fn open_vault(
    path: &Path,
    legacy: Option<&Path>,
    passphrase: &str,
) -> Result<identity_vault::IdentityVault, String> {
    if let Some(dir) = path.parent() {
        // First use: the Tauri app may never have run here, so its data directory may not exist.
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("create identity-vault directory {}: {e}", dir.display()))?;
    }
    identity_vault::open_or_import(path, legacy, passphrase)
}

/// One signed-in request, with the daemon's status and answer both kept: a refusal's body
/// can carry what a follow-up question is worded from. Same transport as every other
/// request (version check, bearer, one re-sign-in on 401).
pub async fn request(
    state: &AppState,
    method: reqwest::Method,
    path: &str,
    body: Option<serde_json::Value>,
) -> Result<(u16, serde_json::Value), String> {
    daemon::request_status(state, method, path, body)
        .await
        .map(|(status, answer)| (status.as_u16(), answer))
}

/// Forget the session and the unlocked vault. The next sign-in needs the passphrase again.
pub fn sign_out(state: &AppState) {
    state.clear_operator();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daemon_addresses_are_tidied_and_checked() {
        assert_eq!(normalize_url(" http://127.0.0.1:7711/ ").unwrap(), "http://127.0.0.1:7711");
        assert_eq!(normalize_url("https://box.example:7711").unwrap(), "https://box.example:7711");
        assert_eq!(normalize_url("HTTP://LocalHost:7711").unwrap(), "http://localhost:7711");
        assert_eq!(normalize_url("http://[::1]:7711").unwrap(), "http://[::1]:7711");
        for bad in [
            "127.0.0.1:7711",
            "",
            "ftp://box:7711",
            "http://user@box:7711",
            "http://box:7711/api",
            "http://box:7711?x=1",
            // The parser reads the backslash as the start of the path: the host is
            // evil.example and "@127.0.0.1:7711" is path. Refused, not taken for loopback.
            "http://evil.example\\@127.0.0.1:7711",
        ] {
            assert!(normalize_url(bad).is_err(), "{bad:?} was accepted as {:?}", normalize_url(bad));
        }
    }

    #[test]
    fn plain_http_is_flagged_only_when_it_leaves_this_machine() {
        for local in ["http://127.0.0.1:7711", "http://localhost:7711", "http://[::1]:7711", "http://127.8.9.10", "http://LOCALHOST/x"] {
            assert!(!plain_http_to_another_machine(local), "{local}");
        }
        for remote in [
            "http://192.168.1.20:7711",
            "http://sprout:7711",
            "http://127.0.0.1.example.org",
            "http://localhost.example.org",
            "http://user@box:7711/",
            // Where the request really goes is evil.example, whatever follows the backslash.
            "http://evil.example\\@127.0.0.1:7711",
            "http://evil.example\\@localhost:7711",
            "not a url",
        ] {
            assert!(plain_http_to_another_machine(remote), "{remote}");
        }
        assert!(!plain_http_to_another_machine("https://box.example:7711"), "https is encrypted");
    }

    /// The backslash form is judged by where the request library would really connect.
    #[test]
    fn the_gate_reads_the_host_the_request_goes_to() {
        let tricky = "http://evil.example\\@127.0.0.1:7711";
        let parsed = reqwest::Url::parse(tricky).unwrap();
        assert_eq!(parsed.host_str(), Some("evil.example"), "the parser requests are sent with");
        assert!(may_contact(tricky, None).is_err(), "contacted without acceptance");
    }

    #[test]
    fn plain_http_to_another_machine_needs_acceptance_of_that_exact_address() {
        let remote = "http://192.168.1.20:7711";
        assert!(may_contact("http://127.0.0.1:7711", None).is_ok());
        assert!(may_contact("https://box.example:7711", None).is_ok());
        let refused = may_contact(remote, None).unwrap_err();
        assert!(refused.contains("Not contacted") && refused.contains("unencrypted"), "{refused}");
        assert!(may_contact(remote, Some(remote)).is_ok(), "accepted for this address");
        assert!(
            may_contact("http://192.168.1.21:7711", Some(remote)).is_err(),
            "accepting one address does not accept another"
        );
    }

    /// Signing in to a daemon that speaks another API generation stops at the version check:
    /// the vault is not opened and no credential is sent.
    #[tokio::test]
    async fn sign_in_stops_at_an_incompatible_daemon() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let mut seen = Vec::new();
            // Answer the version check, then report anything else that arrives.
            while let Ok(Ok((mut sock, _))) =
                tokio::time::timeout(std::time::Duration::from_millis(500), listener.accept()).await
            {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap();
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                seen.push(head.lines().next().unwrap_or("").to_string());
                let body = serde_json::json!({
                    "version": handshake::APP_VERSION, "build_id": "test",
                    "api_compat": handshake::APP_API_COMPAT + 1,
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
            seen
        });
        let state = AppState::new();
        let h = connect(&state, &url).await;
        assert!(!h.state.usable(), "{h:?}");
        let err = sign_in(&state, "any passphrase".into()).await.unwrap_err();
        assert!(err.contains("incompatible"), "{err}");
        let seen = server.await.unwrap();
        assert!(
            seen.iter().all(|line| line.starts_with("GET /api/version ")),
            "something other than the version check reached the daemon: {seen:?}"
        );
    }
}
