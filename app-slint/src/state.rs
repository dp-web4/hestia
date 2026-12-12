//! What the app remembers while it runs: which daemon it is pointed at, the signed-in
//! session, and the last version check.
//!
//! DUPLICATION, TO FOLD LATER. `AppState` and `Endpoint` are a copy of the same two types in
//! `app/src-tauri/src/lib.rs`, minus the Tauri-only parts (the "mode" and "remotes" settings
//! and the Tauri config-file helpers). They cannot be imported from there because that file is
//! the Tauri application's crate root and pulls Tauri in. The sign-in modules this crate reuses
//! unchanged (`daemon.rs`, `operator.rs`) reach for `crate::AppState` and `crate::Endpoint`, so
//! the names and methods here must stay the same as the original. The natural fix is a small
//! shared crate that both apps depend on.

use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::{handshake, identity_vault, operator};

/// The daemon the app is pointed at, and which selection that is. `generation` moves every
/// time the address changes, so an operation can capture the endpoint once and prove, after
/// any await, that it is still the one selected. Without it, a version check answered by
/// daemon A could authorize a request to daemon B.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub url: String,
    pub generation: u64,
}

pub struct AppState {
    endpoint: Mutex<Endpoint>,
    /// The live session, and the endpoint generation its token was minted by. The token is
    /// only ever sent to that generation's daemon; the unlocked vault outlives an address
    /// change and signs in again against the new one.
    operator: Mutex<Option<(u64, operator::OperatorSession)>>,
    /// The last `/api/version` check: (daemon url, when, result).
    handshake: Mutex<Option<(String, Instant, handshake::Handshake)>>,
}

/// How long a version check stands before the next request re-checks. Short, because the
/// daemon on the other end can be replaced by a deploy while the app stays open.
pub const HANDSHAKE_TTL: Duration = Duration::from_secs(15);

/// The address used until the operator chooses another.
pub const DEFAULT_DAEMON_URL: &str = "http://127.0.0.1:7711";

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

impl AppState {
    pub fn new() -> Self {
        Self {
            endpoint: Mutex::new(Endpoint {
                url: DEFAULT_DAEMON_URL.to_string(),
                generation: 0,
            }),
            operator: Mutex::new(None),
            handshake: Mutex::new(None),
        }
    }

    pub fn daemon_url(&self) -> String {
        self.endpoint.lock().unwrap().url.clone()
    }

    /// The selected endpoint, captured. Bind every step of one operation to this value.
    pub fn endpoint(&self) -> Endpoint {
        self.endpoint.lock().unwrap().clone()
    }

    /// Is `ep` still the selected endpoint?
    pub fn is_current(&self, ep: &Endpoint) -> bool {
        *self.endpoint.lock().unwrap() == *ep
    }

    /// Point the app at `url`. A different URL is a new generation; re-saving the same one is not.
    pub fn set_daemon_url(&self, url: &str) {
        let mut ep = self.endpoint.lock().unwrap();
        if ep.url != url {
            ep.url = url.to_string();
            ep.generation += 1;
        }
    }

    /// The bearer for `ep`, only if the session was minted by that same selection.
    pub fn operator_token_for(&self, ep: &Endpoint) -> Option<String> {
        self.operator
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(generation, _)| *generation == ep.generation)
            .map(|(_, o)| o.token.clone())
    }

    pub fn operator_vault(&self) -> Option<Arc<identity_vault::IdentityVault>> {
        self.operator
            .lock()
            .unwrap()
            .as_ref()
            .map(|(_, o)| Arc::clone(&o.vault))
    }

    /// Publish a session minted against `ep`, unless the selection moved while it was being
    /// minted, in which case it is dropped and `false` comes back. Checked under the endpoint
    /// lock, so a concurrent `set_daemon_url` cannot slip between the check and the write.
    pub fn set_operator_for(&self, ep: &Endpoint, session: operator::OperatorSession) -> bool {
        let selected = self.endpoint.lock().unwrap();
        if *selected != *ep {
            return false;
        }
        *self.operator.lock().unwrap() = Some((ep.generation, session));
        true
    }

    pub fn clear_operator(&self) {
        *self.operator.lock().unwrap() = None;
    }

    /// What the window may show: signed-in-ness and the identity. Never the token.
    pub fn operator_status(&self) -> operator::OperatorStatus {
        let guard = self.operator.lock().unwrap();
        match guard.as_ref() {
            Some((_, o)) => operator::OperatorStatus {
                signed_in: true,
                lct_id: Some(o.lct_id.clone()),
                vault_path: Some(o.vault.path().to_string_lossy().to_string()),
                vault_exists: true,
                migration_available: false,
            },
            None => operator::OperatorStatus::default(),
        }
    }

    /// The cached version check for `url`, if it is younger than [`HANDSHAKE_TTL`].
    pub fn cached_handshake(&self, url: &str) -> Option<handshake::Handshake> {
        let guard = self.handshake.lock().unwrap();
        guard
            .as_ref()
            .filter(|(u, at, _)| u == url && at.elapsed() < HANDSHAKE_TTL)
            .map(|(_, _, h)| h.clone())
    }

    /// Drop the cached version check, so the next request re-checks. A 401 is the cue: sessions
    /// live in daemon memory, so a session that stopped working is often a replaced daemon.
    pub fn forget_handshake(&self) {
        *self.handshake.lock().unwrap() = None;
    }

    /// Remember a version check. An unreachable result is not cached: the next call re-checks.
    pub fn store_handshake(&self, url: &str, h: &handshake::Handshake) {
        let mut guard = self.handshake.lock().unwrap();
        *guard = if h.state.answered() {
            Some((url.to_string(), Instant::now(), h.clone()))
        } else {
            None
        };
    }
}
