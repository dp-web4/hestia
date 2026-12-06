//! hestia-core — local-first Web4 trust layer for AI agents.
//!
//! See `docs/ARCHITECTURE.md` in the repo root for the technical shape.
//!
//! Phase 1 scope:
//! - **Vault**: ChaCha20-Poly1305 encrypted credential storage (this session)
//! - **MCP server**: rmcp-backed server exposing the surface in ADR-0005 (next)
//! - **Society state**: Web4 society with witness chain + trust evolution (after that)

pub mod sovereign_phrase;
pub mod addressing;
pub mod arbiter;
pub mod callback;
pub mod chain_signing_cli;
pub mod constellation;
pub mod delegation;
pub mod derivation;
pub mod derivation_cache;
pub mod error;
pub mod evidence;
pub mod fleet_receiver;
pub mod fsperm;
pub mod fsync;
pub mod gate_cli;
pub mod hub;
pub mod lct_publish;
pub mod legacy_parity;
pub mod member_cli;
pub mod member_registry;
pub mod mesh_cli;
pub mod orchestrators;
pub mod pairing;
pub mod path_form;
pub mod plugin;
pub mod policy;
pub mod profile;
pub mod rdf;
pub mod reputation;
pub mod receiver_routing;
pub mod role_registry;
pub mod router_certificate;
pub mod router_forwarder;
pub mod router_membership;
pub mod server;
pub mod sovereign;
pub mod storage;
pub mod tui;
pub mod vault;
pub mod witness;
pub mod witness_act;

pub use constellation::ConstellationStore;
pub use delegation::DelegationStore;
pub use error::{CoreError, Result};
pub use hub::{HubClient, HubStore};
pub use plugin::PluginRegistry;
pub use profile::ProfileStore;
pub use vault::{Vault, VaultEntry};
