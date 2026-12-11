//! The app as a shell around the daemon's own dashboard (hestia #1833).
//!
//! The app has one screen of its own: choose the daemon, see whether it is a compatible
//! release, unlock the identity vault. After that the window shows the dashboard the daemon
//! serves at `/`, so every governance screen is the daemon's and there is one UI to maintain.
//!
//! WHAT THE DASHBOARD PAGE MAY ASK THE APP FOR. Exactly two commands, neither of which takes
//! an argument:
//!
//! * `dashboard_session` returns an operator session token for the daemon that served the
//!   page. The app runs the challenge/sign/session handshake itself, from the unlocked vault.
//!   The page never sees a key and never chooses what is signed.
//! * `dashboard_leave` signs out and returns the window to the app's own screen.
//!
//! WHO MAY ASK. Two independent checks, both required:
//!
//! 1. Tauri's access control. Pages that are not part of the app can call nothing unless a
//!    capability names their origin. The app adds one at run time for the daemon's origin and
//!    the `dashboard-bridge` permission (the two commands above) and nothing else. Tauri has no
//!    way to remove a capability again, so on its own this would leave a previously configured
//!    daemon's origin allowed until the app restarts.
//! 2. The check in this file. Each bridge command compares the page it was called from with
//!    the daemon address configured *now*, and refuses any other. This is what makes "only the
//!    configured daemon" true after the address changes.
//!
//! The window also refuses to navigate anywhere except the app's own page and, while the
//! vault is unlocked, the configured daemon's origin.

use std::time::Duration;

use tauri::Url;

use crate::daemon::{ensure_compatible, still_selected};
use crate::{AppState, Endpoint};

/// The window the app runs in. The capabilities name it.
pub const MAIN_WINDOW: &str = "main";

/// The app permission (permissions/shell.toml) that allows the two bridge commands.
pub const BRIDGE_PERMISSION: &str = "dashboard-bridge";

/// Run before any page script, on every page the window loads. The dashboard reads it to tell
/// "inside the app" from "in a browser"; it grants nothing by itself.
pub const SHELL_FLAG_SCRIPT: &str = "window.__HESTIA_SHELL__ = true;";

/// What a dashboard that can take its session from the app carries in its `<head>`. A daemon
/// from before that change would show its browser sign-in (key file, kept in page storage)
/// inside the app, which is exactly what the app exists to avoid, so the app refuses to show
/// a dashboard without this.
pub const BRIDGE_MARKER: &str = r#"<meta name="hestia-shell-bridge" content="1""#;

pub const NOT_THE_DAEMON: &str =
    "refused: this page was not loaded from the daemon the app is configured for";
pub const PLAIN_HTTP: &str =
    "this daemon is on another machine and the connection to it is not encrypted (http). Anyone \
     on the network between here and there could read the session and act as you on that \
     daemon. Use an https address, or accept this on the app's screen for this run.";
pub const NOT_SIGNED_IN: &str =
    "not signed in: the identity vault is locked. Sign out to return to the app and unlock it.";

/// The daemon address as a URL, or why it cannot be one the app shows.
///
/// The dashboard fetches `/api/...` from the root of its origin, so the address must be a bare
/// `http(s)://host[:port]`. The host is restricted to plain names and IP literals because the
/// origin is later written into an access-control pattern, where `*` and `{}` have meaning.
pub fn daemon_origin(daemon_url: &str) -> Result<Url, String> {
    let bad = |why: &str| format!("invalid daemon address {daemon_url:?}: {why}");
    let url = Url::parse(daemon_url.trim()).map_err(|e| bad(&e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(bad("expected http:// or https://"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(bad("must not carry a user name or password"));
    }
    if !matches!(url.path(), "" | "/") || url.query().is_some() || url.fragment().is_some() {
        return Err(bad(
            "expected only http(s)://host:port, with no path, query or fragment",
        ));
    }
    let host = url.host_str().ok_or_else(|| bad("no host"))?;
    let plain = host
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'));
    if !plain {
        return Err(bad("the host may only be a plain name or an IP address"));
    }
    if host.eq_ignore_ascii_case("tauri.localhost") {
        return Err(bad("that name is reserved for the app's own page"));
    }
    Ok(url)
}

/// Is traffic to this daemon out of reach of others on the network: https, or this machine
/// itself (`localhost`, `127.0.0.0/8`, `::1`)? A lookalike name such as
/// `127.0.0.1.example.org` is a name, not a loopback address.
pub fn is_private_transport(daemon: &Url) -> bool {
    if daemon.scheme() == "https" {
        return true;
    }
    let host = daemon.host_str().unwrap_or("");
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    match bare.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => host.eq_ignore_ascii_case("localhost"),
    }
}

/// Refuse to send a credential, or to hand a session to a page, over an unencrypted connection
/// to another machine, unless the person accepted that for this address on the app's own
/// screen. Over plain http anyone on the path can read the session token, or rewrite the
/// dashboard page so that it asks the app for one and sends it elsewhere.
pub fn require_transport(state: &AppState, ep: &Endpoint) -> Result<(), String> {
    let daemon = daemon_origin(&ep.url)?;
    if is_private_transport(&daemon) || state.plain_http_accepted(ep) {
        Ok(())
    } else {
        Err(PLAIN_HTTP.into())
    }
}

/// `scheme://host[:port]` of a daemon address, as written into the access-control pattern.
pub fn origin_string(url: &Url) -> String {
    url.origin().ascii_serialization()
}

/// Same scheme, host and port. Never true for a URL without a real origin (`about:`, `data:`).
pub fn same_origin(a: &Url, b: &Url) -> bool {
    a.origin().is_tuple() && a.origin() == b.origin()
}

/// Is `url` the app's own bundled page? `dev` is the dev-server address in a development
/// build and `None` in a release build.
pub fn is_app_page(url: &Url, dev: Option<&Url>) -> bool {
    let host = url.host_str().unwrap_or("");
    (url.scheme() == "tauri" && host == "localhost")
        || (matches!(url.scheme(), "http" | "https") && host == "tauri.localhost")
        || dev.is_some_and(|d| same_origin(d, url))
}

/// May the window navigate to `url`? Only to the app's own page, and to the configured
/// daemon's origin while the identity vault is unlocked. After a sign-out the dashboard cannot
/// be reached again (history, a link) without unlocking the vault.
pub fn navigation_allowed(state: &AppState, url: &Url, dev: Option<&Url>) -> bool {
    if is_app_page(url, dev) {
        return true;
    }
    state.operator_vault().is_some()
        && daemon_origin(&state.daemon_url()).is_ok_and(|d| same_origin(&d, url))
}

/// Does this dashboard HTML know how to take its session from the app?
pub fn dashboard_supports_shell(html: &str) -> bool {
    html.contains(BRIDGE_MARKER)
}

async fn fetch_dashboard(daemon_url: &str) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let resp = client
        .get(format!("{daemon_url}/"))
        .send()
        .await
        .map_err(|e| format!("could not load the dashboard from {daemon_url}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "could not load the dashboard from {daemon_url}: it answered {}",
            resp.status()
        ));
    }
    resp.text()
        .await
        .map_err(|e| format!("could not read the dashboard from {daemon_url}: {e}"))
}

/// Mint a session for `ep` from the unlocked vault and publish it, unless one is already held
/// for that same selection.
async fn ensure_session(state: &AppState, ep: &Endpoint) -> Result<(), String> {
    if state.operator_token_for(ep).is_some() {
        return Ok(());
    }
    let vault = state.operator_vault().ok_or(NOT_SIGNED_IN)?;
    let session = crate::operator::authenticate(&ep.url, vault).await?;
    if !state.set_operator_for(ep, session) {
        return Err(format!(
            "daemon address changed while signing in; the session from {} was discarded",
            ep.url
        ));
    }
    Ok(())
}

/// Everything that must be true before the window leaves the app's page for the dashboard:
/// a compatible daemon, an unlocked vault that this daemon accepts, and a dashboard that takes
/// its session from the app. Returns the address to show. `page` is the app page asking.
pub async fn prepare_dashboard(
    state: &AppState,
    page: &Url,
    dev: Option<&Url>,
) -> Result<Url, String> {
    let ep = state.endpoint();
    let target = daemon_origin(&ep.url)?;
    if is_app_page(&target, dev) || same_origin(&target, page) {
        return Err(format!(
            "invalid daemon address {:?}: that is the app's own page",
            ep.url
        ));
    }
    require_transport(state, &ep)?;
    ensure_compatible(state, &ep).await?;
    if state.operator_vault().is_none() {
        return Err("unlock your identity vault first".into());
    }
    let html = fetch_dashboard(&ep.url).await?;
    if !dashboard_supports_shell(&html) {
        return Err(format!(
            "the dashboard served by {} cannot take its sign-in from the app (it predates that \
             change). Update the daemon to this app's release, or open that dashboard in a browser.",
            ep.url
        ));
    }
    // Prove this daemon accepts the identity before showing its dashboard, so a refusal is
    // one sentence on the app's screen and not a dashboard that cannot load anything.
    ensure_session(state, &ep).await?;
    still_selected(state, &ep)?;
    Ok(target)
}

/// The body of `dashboard_session`: a session token for the page at `page`, or a refusal.
///
/// `page` is the address the calling window is showing, read from the window itself (never
/// supplied by the page). The token is returned only to a page on the configured daemon's
/// origin, and it was minted by that same daemon, so it tells the daemon's own page nothing the
/// daemon did not already know.
pub async fn session_for_page(state: &AppState, page: &Url) -> Result<String, String> {
    let ep = state.endpoint();
    let daemon = daemon_origin(&ep.url)?;
    if !same_origin(&daemon, page) {
        return Err(NOT_THE_DAEMON.into());
    }
    require_transport(state, &ep)?;
    // The session minted when the vault was unlocked is handed over once, and a recent
    // compatibility answer is enough for that. Every later call means the page's session
    // stopped working (it expired, or the daemon restarted), so a new one is minted from the
    // vault. A restart can be a different daemon, so the cached answer is dropped and the
    // daemon is asked again before it is sent anything to sign: the same cue `daemon::request`
    // takes from a 401.
    let replacing = !state.has_unclaimed_session(&ep);
    if replacing {
        // A replacement is signed from the vault: with the vault locked there is nothing to
        // sign with, so refuse before asking the daemon anything.
        if state.operator_vault().is_none() {
            return Err(NOT_SIGNED_IN.into());
        }
        state.forget_handshake();
    }
    ensure_compatible(state, &ep).await?;
    if let Some(token) = state.claim_operator_token(&ep) {
        return Ok(token);
    }
    if !replacing {
        // Another call claimed the handoff between the check above and here: this call is a
        // replacement after all, and the answer it used may be cached.
        state.forget_handshake();
        ensure_compatible(state, &ep).await?;
    }
    let vault = state.operator_vault().ok_or(NOT_SIGNED_IN)?;
    match crate::operator::authenticate(&ep.url, vault).await {
        Ok(session) => {
            if !state.set_operator_for(&ep, session) {
                return Err(format!(
                    "daemon address changed while signing in; the session from {} was discarded",
                    ep.url
                ));
            }
            state
                .claim_operator_token(&ep)
                .ok_or_else(|| "the new session was replaced before it could be used".to_string())
        }
        Err(e) => Err(format!("the daemon refused this identity: {e}")),
    }
}

/// May the page at `page` use `dashboard_leave`? The same origin rule as the session.
pub fn may_leave(state: &AppState, page: &Url) -> Result<(), String> {
    let daemon = daemon_origin(&state.daemon_url())?;
    if same_origin(&daemon, page) {
        Ok(())
    } else {
        Err(NOT_THE_DAEMON.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handshake;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn a_daemon_address_is_a_bare_http_origin() {
        for ok in [
            "http://127.0.0.1:7711",
            "http://127.0.0.1:7711/",
            "https://hestia.example.org",
            "http://[::1]:7711",
            "http://sprout.local:7711",
        ] {
            assert!(daemon_origin(ok).is_ok(), "{ok}");
        }
        for bad in [
            "ftp://127.0.0.1:7711",
            "file:///etc/passwd",
            "tauri://localhost",
            "http://tauri.localhost",
            "http://user:pw@127.0.0.1:7711",
            "http://127.0.0.1:7711/prefix",
            "http://127.0.0.1:7711/?x=1",
            "http://*:7711",
            "http://*.example.org",
            "not a url",
            "",
        ] {
            assert!(daemon_origin(bad).is_err(), "{bad:?} was accepted");
        }
        assert_eq!(
            origin_string(&daemon_origin("http://127.0.0.1:7711/").unwrap()),
            "http://127.0.0.1:7711"
        );
    }

    #[test]
    fn only_https_or_this_machine_counts_as_a_private_connection() {
        for private in [
            "https://hestia.example.org",
            "https://192.168.1.20:7711",
            "http://127.0.0.1:7711",
            "http://127.8.9.10:7711",
            "http://localhost:7711",
            "http://LOCALHOST:7711",
            "http://[::1]:7711",
        ] {
            assert!(
                is_private_transport(&daemon_origin(private).unwrap()),
                "{private}"
            );
        }
        for exposed in [
            "http://hestia.example.org",
            "http://192.168.1.20:7711",
            "http://100.74.56.106:7711",
            "http://sprout.local:7711",
            "http://127.0.0.1.example.org:7711",
            "http://localhost.example.org:7711",
            "http://[fe80::1]:7711",
        ] {
            assert!(
                !is_private_transport(&daemon_origin(exposed).unwrap()),
                "{exposed}"
            );
        }
    }

    /// Plain http to another machine: no session for its page, no dashboard, and nothing is
    /// sent, until the person accepts it for that address. A different address needs a new
    /// answer.
    #[tokio::test]
    async fn plain_http_to_another_machine_needs_the_persons_acceptance() {
        let (_dir, state) = signed_in("http://hestia.example.org:7711", "token-a");
        let page = u("http://hestia.example.org:7711/");
        assert_eq!(
            session_for_page(&state, &page).await.unwrap_err(),
            PLAIN_HTTP
        );
        assert_eq!(
            prepare_dashboard(&state, &u("tauri://localhost/"), None)
                .await
                .unwrap_err(),
            PLAIN_HTTP
        );
        assert_eq!(
            state.claim_operator_token(&state.endpoint()).as_deref(),
            Some("token-a"),
            "a refused page consumed the session"
        );
        assert!(require_transport(&state, &state.endpoint()).is_err());

        state.accept_plain_http(&state.endpoint());
        assert!(require_transport(&state, &state.endpoint()).is_ok());

        state.set_daemon_url("http://other.example.org:7711");
        assert_eq!(
            require_transport(&state, &state.endpoint()).unwrap_err(),
            PLAIN_HTTP,
            "the acceptance carried over to a different address"
        );
        state.set_daemon_url("https://other.example.org");
        assert!(require_transport(&state, &state.endpoint()).is_ok());
    }

    #[test]
    fn same_origin_is_scheme_host_and_port() {
        let d = u("http://127.0.0.1:7711/");
        assert!(same_origin(&d, &u("http://127.0.0.1:7711/?view=govern#x")));
        assert!(!same_origin(&d, &u("http://127.0.0.1:7712/")));
        assert!(!same_origin(&d, &u("https://127.0.0.1:7711/")));
        assert!(!same_origin(&d, &u("http://localhost:7711/")));
        assert!(!same_origin(&d, &u("http://127.0.0.1.evil.example:7711/")));
        assert!(!same_origin(&u("about:blank"), &u("about:blank")));
        assert!(!same_origin(&u("data:text/html,x"), &u("data:text/html,x")));
    }

    #[test]
    fn the_app_page_is_recognised_on_every_platform_and_nothing_else_is() {
        assert!(is_app_page(&u("tauri://localhost/index.html"), None));
        assert!(is_app_page(&u("http://tauri.localhost/"), None));
        assert!(is_app_page(&u("https://tauri.localhost/"), None));
        assert!(!is_app_page(&u("http://localhost:1420/"), None));
        assert!(is_app_page(
            &u("http://localhost:1420/"),
            Some(&u("http://localhost:1420"))
        ));
        assert!(!is_app_page(
            &u("http://127.0.0.1:7711/"),
            Some(&u("http://localhost:1420"))
        ));
        assert!(!is_app_page(&u("tauri://evil/"), None));
    }

    fn vault() -> (tempfile::TempDir, Arc<crate::identity_vault::IdentityVault>) {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("operator.key");
        let seed: String = [0x5au8; 32].iter().map(|b| format!("{b:02x}")).collect();
        std::fs::write(
            &legacy,
            serde_json::json!({"lct_id": "lct:web4:human:test-principal", "secret_key_hex": seed})
                .to_string(),
        )
        .unwrap();
        let v = crate::identity_vault::migrate_plaintext_operator_key(
            &legacy,
            dir.path().join("identity.vault"),
            "correct horse battery staple",
        )
        .unwrap();
        (dir, Arc::new(v))
    }

    /// Unlocked and signed in to `url` with `token`, as a completed sign-in leaves it.
    fn signed_in(url: &str, token: &str) -> (tempfile::TempDir, Arc<AppState>) {
        let state = Arc::new(AppState::new());
        state.set_daemon_url(url);
        let (dir, vault) = vault();
        let session = crate::operator::OperatorSession {
            lct_id: vault.principal_lct().to_string(),
            token: token.to_string(),
            vault,
        };
        assert!(state.set_operator_for(&state.endpoint(), session));
        (dir, state)
    }

    #[test]
    fn the_window_goes_only_to_the_app_page_or_the_configured_daemon_while_unlocked() {
        let (_dir, state) = signed_in("http://127.0.0.1:7711", "t");
        assert!(navigation_allowed(&state, &u("tauri://localhost/"), None));
        assert!(navigation_allowed(
            &state,
            &u("http://127.0.0.1:7711/"),
            None
        ));
        assert!(!navigation_allowed(
            &state,
            &u("http://127.0.0.1:7712/"),
            None
        ));
        assert!(!navigation_allowed(
            &state,
            &u("https://github.com/dp-web4/hestia"),
            None
        ));
        assert!(!navigation_allowed(&state, &u("data:text/html,x"), None));
        // Another daemon is selected: the old one is no longer reachable.
        state.set_daemon_url("http://127.0.0.1:7712");
        assert!(!navigation_allowed(
            &state,
            &u("http://127.0.0.1:7711/"),
            None
        ));
        assert!(navigation_allowed(
            &state,
            &u("http://127.0.0.1:7712/"),
            None
        ));
        // Signed out: the dashboard is not reachable at all, the app page still is.
        state.clear_operator();
        assert!(!navigation_allowed(
            &state,
            &u("http://127.0.0.1:7712/"),
            None
        ));
        assert!(navigation_allowed(&state, &u("tauri://localhost/"), None));
    }

    #[test]
    fn only_a_dashboard_with_the_marker_is_shown() {
        assert!(dashboard_supports_shell(
            "<head>\n<meta name=\"hestia-shell-bridge\" content=\"1\" />\n</head>"
        ));
        assert!(!dashboard_supports_shell(
            "<head><title>Hestia</title></head>"
        ));
        assert!(!dashboard_supports_shell(
            "<meta name=\"hestia-shell-bridge\" content=\"0\" />"
        ));
    }

    // ---- against real sockets: each daemon is a listener the test answers by hand ----

    async fn daemon() -> (TcpListener, String) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        (l, url)
    }

    async fn next(l: &TcpListener) -> (TcpStream, String) {
        let (mut s, _) = tokio::time::timeout(Duration::from_secs(5), l.accept())
            .await
            .expect("no request arrived")
            .unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = s.read(&mut chunk).await.unwrap();
            buf.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&buf).to_string();
            if let Some(end) = text.find("\r\n\r\n") {
                let len = text[..end]
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                if buf.len() >= end + 4 + len || n == 0 {
                    return (s, text);
                }
            } else if n == 0 {
                return (s, text);
            }
        }
    }

    async fn answer(mut s: TcpStream, status: &str, ctype: &str, body: &str) {
        let resp = format!(
            "HTTP/1.1 {status}\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        s.write_all(resp.as_bytes()).await.unwrap();
    }

    async fn json(s: TcpStream, status: &str, body: &str) {
        answer(s, status, "application/json", body).await
    }

    fn version(compat: u32) -> String {
        serde_json::json!({"version": handshake::APP_VERSION, "build_id": "test", "api_compat": compat})
            .to_string()
    }

    async fn silent(l: &TcpListener) -> bool {
        tokio::time::timeout(Duration::from_millis(300), l.accept())
            .await
            .is_err()
    }

    fn compatible_cached(state: &AppState, url: &str) {
        let h = handshake::classify(
            &handshake::Probe::Answered {
                status: 200,
                body: version(handshake::APP_API_COMPAT),
            },
            handshake::APP_VERSION,
            handshake::APP_API_COMPAT,
        );
        state.store_handshake(url, &h);
    }

    async fn outcome<T: Send + 'static>(call: tokio::task::JoinHandle<T>) -> T {
        tokio::time::timeout(Duration::from_secs(5), call)
            .await
            .expect("the call did not finish: a request went to a daemon nobody answers")
            .unwrap()
    }

    fn ask(state: &Arc<AppState>, page: &str) -> tokio::task::JoinHandle<Result<String, String>> {
        let s = Arc::clone(state);
        let page = u(page);
        tokio::spawn(async move { session_for_page(&s, &page).await })
    }

    /// A page that is not the configured daemon gets nothing, and nothing is sent anywhere.
    #[tokio::test]
    async fn a_page_from_another_origin_is_refused_before_any_request() {
        let (a, a_url) = daemon().await;
        let (_dir, state) = signed_in(&a_url, "token-a");
        compatible_cached(&state, &a_url);
        for page in [
            "http://127.0.0.1:1/",
            "https://evil.example/",
            "tauri://localhost/",
            "about:blank",
        ] {
            let err = outcome(ask(&state, page)).await.unwrap_err();
            assert_eq!(err, NOT_THE_DAEMON, "{page}");
        }
        assert!(silent(&a).await, "a refused page caused a request");
        assert_eq!(
            state.claim_operator_token(&state.endpoint()).as_deref(),
            Some("token-a"),
            "a refused page consumed the session"
        );
    }

    /// The first call hands over the session minted at unlock; nothing new is signed.
    #[tokio::test]
    async fn the_first_call_returns_the_session_minted_at_unlock() {
        let (a, a_url) = daemon().await;
        let (_dir, state) = signed_in(&a_url, "token-a");
        compatible_cached(&state, &a_url);
        let got = outcome(ask(&state, &format!("{a_url}/"))).await.unwrap();
        assert_eq!(got, "token-a");
        assert!(
            silent(&a).await,
            "handing over the held session made a request"
        );
    }

    /// A later call means the page's session stopped working: sign again, with all three
    /// keys, against the configured daemon, and return the new token.
    #[tokio::test]
    async fn a_second_call_signs_a_fresh_challenge_and_returns_a_new_session() {
        let (a, a_url) = daemon().await;
        let (_dir, state) = signed_in(&a_url, "token-a");
        compatible_cached(&state, &a_url);
        assert_eq!(
            outcome(ask(&state, &format!("{a_url}/"))).await.unwrap(),
            "token-a"
        );

        let call = ask(&state, &format!("{a_url}/?view=govern"));
        let (s, req) = next(&a).await;
        assert!(req.starts_with("GET /api/version "), "{req}");
        json(s, "200 OK", &version(handshake::APP_API_COMPAT)).await;
        let (s, req) = next(&a).await;
        assert!(req.starts_with("POST /api/operator/challenge "), "{req}");
        json(s, "200 OK", r#"{"challenge":"c-2"}"#).await;
        let (s, req) = next(&a).await;
        assert!(req.starts_with("POST /api/operator/session "), "{req}");
        for field in [
            "\"signature\"",
            "\"actor_signature\"",
            "\"device_signature\"",
            "\"challenge\":\"c-2\"",
        ] {
            assert!(req.contains(field), "session request lacks {field}: {req}");
        }
        json(s, "200 OK", r#"{"token":"token-b"}"#).await;
        assert_eq!(outcome(call).await.unwrap(), "token-b");
    }

    /// Locked vault: no session, and no request.
    #[tokio::test]
    async fn a_locked_vault_gives_no_session() {
        let (a, a_url) = daemon().await;
        let state = Arc::new(AppState::new());
        state.set_daemon_url(&a_url);
        compatible_cached(&state, &a_url);
        let err = outcome(ask(&state, &format!("{a_url}/")))
            .await
            .unwrap_err();
        assert_eq!(err, NOT_SIGNED_IN);
        assert!(silent(&a).await);
    }

    /// The daemon address changed: the old daemon's page is refused even though the vault is
    /// unlocked, and the old daemon's token is not handed to anyone.
    #[tokio::test]
    async fn after_the_address_changes_the_old_daemons_page_gets_nothing() {
        let (a, a_url) = daemon().await;
        let (b, b_url) = daemon().await;
        let (_dir, state) = signed_in(&a_url, "token-a");
        compatible_cached(&state, &a_url);
        state.set_daemon_url(&b_url);
        let err = outcome(ask(&state, &format!("{a_url}/")))
            .await
            .unwrap_err();
        assert_eq!(err, NOT_THE_DAEMON);
        assert!(silent(&a).await && silent(&b).await);
    }

    /// The new daemon's page gets a session minted by the new daemon, never the old token.
    #[tokio::test]
    async fn the_new_daemons_page_gets_a_session_minted_by_the_new_daemon() {
        let (_a, a_url) = daemon().await;
        let (b, b_url) = daemon().await;
        let (_dir, state) = signed_in(&a_url, "token-a");
        state.set_daemon_url(&b_url);
        let call = ask(&state, &format!("{b_url}/"));
        let (s, req) = next(&b).await;
        assert!(req.starts_with("GET /api/version "), "{req}");
        json(s, "200 OK", &version(handshake::APP_API_COMPAT)).await;
        let (s, req) = next(&b).await;
        assert!(req.starts_with("POST /api/operator/challenge "), "{req}");
        json(s, "200 OK", r#"{"challenge":"c-b"}"#).await;
        let (s, req) = next(&b).await;
        assert!(req.starts_with("POST /api/operator/session "), "{req}");
        assert!(
            !req.contains("token-a"),
            "the old daemon's token reached the new one: {req}"
        );
        json(s, "200 OK", r#"{"token":"token-b"}"#).await;
        assert_eq!(outcome(call).await.unwrap(), "token-b");
    }

    /// An incompatible daemon is not signed in to, even from its own page.
    #[tokio::test]
    async fn an_incompatible_daemon_gets_no_signature() {
        let (a, a_url) = daemon().await;
        let (_dir, state) = signed_in(&a_url, "token-a");
        let call = ask(&state, &format!("{a_url}/"));
        let (s, req) = next(&a).await;
        assert!(req.starts_with("GET /api/version "), "{req}");
        json(s, "200 OK", &version(handshake::APP_API_COMPAT + 1)).await;
        let err = outcome(call).await.unwrap_err();
        assert!(err.contains("incompatible"), "{err}");
        assert!(
            silent(&a).await,
            "an incompatible daemon was sent a sign-in"
        );
    }

    /// A replacement session is asked for within the handshake cache window, after the daemon
    /// behind the same address was swapped for one with another API generation. The cached
    /// "compatible" answer is not trusted: the daemon is asked again, the refusal comes back,
    /// and nothing is sent to sign. The first handoff still uses the cached answer.
    #[tokio::test]
    async fn a_replacement_session_rechecks_compatibility_before_signing() {
        let (a, a_url) = daemon().await;
        let (_dir, state) = signed_in(&a_url, "token-a");
        compatible_cached(&state, &a_url);
        assert_eq!(
            outcome(ask(&state, &format!("{a_url}/"))).await.unwrap(),
            "token-a"
        );
        assert!(silent(&a).await, "the first handoff re-probed");
        assert!(
            state.cached_handshake(&a_url).is_some(),
            "the test must run inside the cache window"
        );

        let call = ask(&state, &format!("{a_url}/"));
        let (s, req) = next(&a).await;
        assert!(
            req.starts_with("GET /api/version "),
            "a replacement session went past the cached handshake: {req}"
        );
        json(s, "200 OK", &version(handshake::APP_API_COMPAT + 1)).await;
        let err = outcome(call).await.unwrap_err();
        assert!(err.contains("incompatible"), "{err}");
        assert!(
            silent(&a).await,
            "a changed daemon was asked for a challenge before its compatibility was checked"
        );
    }

    /// The address changes while the new session is being minted: it is discarded.
    #[tokio::test]
    async fn a_session_minted_after_the_address_changed_is_discarded() {
        let (a, a_url) = daemon().await;
        let (_b, b_url) = daemon().await;
        let (_dir, state) = signed_in(&a_url, "token-a");
        compatible_cached(&state, &a_url);
        assert_eq!(
            outcome(ask(&state, &format!("{a_url}/"))).await.unwrap(),
            "token-a"
        );
        let call = ask(&state, &format!("{a_url}/"));
        let (s, req) = next(&a).await;
        assert!(req.starts_with("GET /api/version "), "{req}");
        json(s, "200 OK", &version(handshake::APP_API_COMPAT)).await;
        let (s, _) = next(&a).await;
        json(s, "200 OK", r#"{"challenge":"c"}"#).await;
        let (s, _) = next(&a).await;
        state.set_daemon_url(&b_url);
        json(s, "200 OK", r#"{"token":"late"}"#).await;
        let err = outcome(call).await.unwrap_err();
        assert!(err.contains("daemon address changed"), "{err}");
        assert_eq!(state.operator_token_for(&state.endpoint()), None);
    }

    fn open(state: &Arc<AppState>) -> tokio::task::JoinHandle<Result<Url, String>> {
        let s = Arc::clone(state);
        tokio::spawn(async move { prepare_dashboard(&s, &u("tauri://localhost/"), None).await })
    }

    const WITH_MARKER: &str =
        "<!doctype html><head><meta name=\"hestia-shell-bridge\" content=\"1\" /></head>";

    /// The dashboard is opened only after: compatible, unlocked, marker present, accepted.
    #[tokio::test]
    async fn opening_the_dashboard_checks_version_then_marker_then_signs_in() {
        let (a, a_url) = daemon().await;
        let state = Arc::new(AppState::new());
        state.set_daemon_url(&a_url);
        // Locked: refused after the version check, before the dashboard is fetched.
        let call = open(&state);
        let (s, req) = next(&a).await;
        assert!(req.starts_with("GET /api/version "), "{req}");
        json(s, "200 OK", &version(handshake::APP_API_COMPAT)).await;
        assert!(outcome(call).await.unwrap_err().contains("unlock"));
        assert!(silent(&a).await);

        // Unlocked and already accepted by this daemon: the page is fetched, checked, and the
        // held session is kept (the version answer above is still fresh, so it is not re-asked).
        let (_dir, v) = vault();
        assert!(state.set_operator_for(
            &state.endpoint(),
            crate::operator::OperatorSession {
                lct_id: v.principal_lct().to_string(),
                token: "held".into(),
                vault: v
            }
        ));
        let call = open(&state);
        let (s, req) = next(&a).await;
        assert!(req.starts_with("GET / "), "{req}");
        answer(s, "200 OK", "text/html", WITH_MARKER).await;
        let target = outcome(call).await.unwrap();
        assert_eq!(target.as_str(), format!("{a_url}/"));
        assert!(
            silent(&a).await,
            "a held session for this daemon was minted again"
        );
    }

    /// A dashboard from before this change is not shown: it would ask for the key file.
    #[tokio::test]
    async fn a_dashboard_without_the_marker_is_refused() {
        let (a, a_url) = daemon().await;
        let (_dir, state) = signed_in(&a_url, "token-a");
        compatible_cached(&state, &a_url);
        let call = open(&state);
        let (s, _) = next(&a).await;
        answer(
            s,
            "200 OK",
            "text/html",
            "<!doctype html><title>Hestia</title>",
        )
        .await;
        let err = outcome(call).await.unwrap_err();
        assert!(
            err.contains("cannot take its sign-in from the app"),
            "{err}"
        );
    }

    /// An incompatible daemon's dashboard is never fetched or shown.
    #[tokio::test]
    async fn an_incompatible_daemons_dashboard_is_not_opened() {
        let (a, a_url) = daemon().await;
        let (_dir, state) = signed_in(&a_url, "token-a");
        let call = open(&state);
        let (s, _) = next(&a).await;
        json(s, "200 OK", &version(handshake::APP_API_COMPAT + 1)).await;
        assert!(outcome(call).await.unwrap_err().contains("incompatible"));
        assert!(silent(&a).await);
    }

    #[test]
    fn leaving_is_for_the_configured_daemons_page_only() {
        let (_dir, state) = signed_in("http://127.0.0.1:7711", "t");
        assert!(may_leave(&state, &u("http://127.0.0.1:7711/")).is_ok());
        assert_eq!(
            may_leave(&state, &u("http://127.0.0.1:7712/")).unwrap_err(),
            NOT_THE_DAEMON
        );
    }
}
