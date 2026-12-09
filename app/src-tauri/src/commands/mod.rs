//! The commands the app registers (see `configure` in lib.rs).
//!
//! Since hestia #1833 the app's window shows the daemon's dashboard, so the per-page commands
//! the app's own React screens used are retired. Their files are still in this directory
//! (agents, chain, config, dashboard, decide, delegations, gates, grants, policy, remote,
//! scope, trust, vault) but are no longer declared here, so they are not compiled. They are
//! listed for deletion in a follow-up.

pub mod operator;
pub mod settings;
pub mod shell;
