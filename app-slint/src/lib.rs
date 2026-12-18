//! The Hestia app without a web engine.
//!
//! Two parts:
//!
//! * **Connect and sign in.** Reused from the Tauri app, not rewritten: the five modules
//!   below are the Tauri app's own source files, compiled into this crate by path. They hold
//!   the encrypted identity vault, the three-key sign-in and the authenticated transport.
//!   Nothing under `app/` is edited or copied, so a fix there is a fix here.
//! * **Everything else is drawn from the daemon's descriptions.** `describe` turns a screen
//!   description (`GET /api/screens/:id`) into lines to draw and requests to send; `ui` is
//!   the window. There is no per-screen code in this crate.
//!
//! What IS duplicated, to fold into a shared crate later: `state` (a trimmed copy of the
//! Tauri app's `AppState`) and the order of steps in `session::sign_in`.

#[path = "../../app/src-tauri/src/daemon.rs"]
pub mod daemon;
#[path = "../../app/src-tauri/src/handshake.rs"]
pub mod handshake;
#[path = "../../app/src-tauri/src/identity.rs"]
pub mod identity;
#[path = "../../app/src-tauri/src/identity_vault.rs"]
pub mod identity_vault;
#[path = "../../app/src-tauri/src/operator.rs"]
pub mod operator;

pub mod describe;
pub mod session;
pub mod state;
pub mod ui;

// The reused modules refer to these as `crate::AppState` and `crate::Endpoint`.
pub use state::{AppState, Endpoint};
