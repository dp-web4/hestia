//! Vault module — encrypted credential storage.
//!
//! The Vault wraps the on-disk file format with high-level operations:
//! list / get / add / remove / rotate. All operations take a passphrase
//! since the file is encrypted at rest.

pub mod crypto;
pub mod document;
pub mod entry;
pub mod rules;
pub mod storage;

pub use document::{Document, ItemRef, Protection};
pub use entry::VaultEntry;
pub use rules::{Disclosure, PresentationAudience, PresentationRule, ReleaseRule};
pub use policy_state::{OperatorIdentity, PolicyOverride, VaultPolicyState};
pub mod policy_lists;
pub mod gate_integrity;
pub mod policy_state;
pub use storage::{VaultData, default_hestia_home, vault_path};

use zeroize::Zeroizing;

use std::path::PathBuf;

use crate::error::{CoreError, Result};

/// Which vault entries the daemon itself owns, and what each one is.
///
/// Credentials and the daemon's own material share `entries`: the identity keypair written by
/// `init --ai`, per-constellation device keys, and the hub URL config. A surface that manages
/// credentials cannot tell them apart by shape, so it asks here. `Some(role)` means the daemon
/// depends on the entry. A running surface must neither remove it nor let a caller write it:
/// deleting `ai_identity_secret` destroys this daemon's signing identity, and overwriting it
/// replaces the identity. The one place to add a new system entry is this function.
pub fn system_entry_role(name: &str) -> Option<&'static str> {
    match name {
        "ai_identity_lct_id" => Some("this daemon's identity (LCT id)"),
        "ai_identity_pubkey" => Some("this daemon's identity (public key)"),
        "ai_identity_secret" => Some("this daemon's identity (signing key)"),
        "hub_urls" => Some("hub connection config"),
        _ if name.starts_with("constellation_device_key:") => Some("constellation device key"),
        _ => None,
    }
}

/// High-level Vault interface. Loads on construction; saves back on mutating ops.
pub struct Vault {
    path: PathBuf,
    passphrase: String,
    data: VaultData,
    /// Long-lived exclusive writer lease when this Vault is the daemon or an explicit
    /// break-glass writer. Read-only Vault opens do not acquire it. Ordinary short-lived
    /// writers acquire the same lease around each save in `storage::save_if_current`.
    writer_lease: Option<storage::WriterLease>,
    /// Process-unique generation of the in-memory policy lists: fresh for every Vault instance
    /// and every `set_policy_lists`, so replacing the vault object (a reopen assigned over the
    /// daemon's) moves it too. Read by the lock-free law publication.
    policy_lists_gen: u64,
    /// Run before every save (see [`Vault::set_pre_save_barrier`]).
    pre_save: Option<PreSaveBarrier>,
}

fn next_policy_lists_gen() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// A hook run before every vault save; an error refuses the save.
pub type PreSaveBarrier = std::sync::Arc<dyn Fn() -> std::result::Result<(), String> + Send + Sync>;

impl Vault {
    /// Re-read THIS vault from disk with the same path and passphrase.
    ///
    /// The daemon holds one `Vault` in memory from startup; documents the CLI writes after
    /// that (a delegation minted with `hestia delegate grant`) are invisible to it until a
    /// restart — and before #1233 a restart destroyed every pending scope request, so "restart to see the
    /// delegation" would also destroy the ask it was minted to answer (measured on Legion,
    /// 2026-09-05, #952). A surface that must see the operator's latest durable state reads
    /// it fresh through this instead of the startup snapshot.
    pub fn reopen(&self) -> Result<Self> {
        Self::open(self.path.clone(), self.passphrase.clone())
    }

    /// Reload the current file without replacing this Vault or its writer lease.
    /// If a dependent authority read fails, the pre-reload in-memory data is restored.
    pub(crate) fn reload_from_disk<T>(
        &mut self,
        read: impl FnOnce(&Vault) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let before = self.data.clone();
        self.data = storage::load(&self.path, &self.passphrase)?;
        match read(self) {
            Ok(value) => Ok(value),
            Err(error) => {
                self.data = before;
                Err(error)
            }
        }
    }

    /// Open an existing vault file at `path` using `passphrase`.
    pub fn open(path: PathBuf, passphrase: String) -> Result<Self> {
        let data = storage::load(&path, &passphrase)?;
        Ok(Self {
            path,
            passphrase,
            data,
            writer_lease: None,
            policy_lists_gen: next_policy_lists_gen(),
            pre_save: None,
        })
    }

    /// Create a new empty vault at `path` with `passphrase`. Errors if a vault
    /// file already exists there (use `init_force` to overwrite).
    pub fn init(path: PathBuf, passphrase: String) -> Result<Self> {
        if path.exists() {
            return Err(CoreError::VaultAlreadyExists(path));
        }
        Self::init_force(path, passphrase)
    }

    pub fn init_force(path: PathBuf, passphrase: String) -> Result<Self> {
        let data = VaultData::default();
        storage::save(&path, &passphrase, &data)?;
        Ok(Self {
            path,
            passphrase,
            data,
            writer_lease: None,
            policy_lists_gen: next_policy_lists_gen(),
            pre_save: None,
        })
    }

    /// Hold the stable exclusive writer lease until this Vault is dropped.
    ///
    /// The daemon calls this before building mutable server state; the offline break-glass
    /// writer calls it before touching authority. Calling it twice is idempotent. A competing
    /// process receives `VaultWriterBusy` rather than relying on a ceremonial "offline" flag.
    pub fn hold_writer_lease(&mut self) -> Result<()> {
        if self.writer_lease.is_none() {
            self.writer_lease = Some(storage::acquire_writer_lease(&self.path)?);
        }
        Ok(())
    }

    /// Current persisted-authority generation as loaded/last saved by this snapshot.
    pub fn generation(&self) -> u64 {
        self.data.generation
    }

    /// Number of entries
    pub fn len(&self) -> usize {
        self.data.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.entries.is_empty()
    }

    /// List entry names, sorted alphabetically.
    pub fn list(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.data.entries.iter().map(|e| e.name.as_str()).collect();
        names.sort();
        names
    }

    /// Get an entry by name. Returns None if not found.
    pub fn get(&self, name: &str) -> Option<&VaultEntry> {
        self.data.entries.iter().find(|e| e.name == name)
    }

    /// Add a new entry. Errors if an entry with the same name exists.
    pub fn add(&mut self, entry: VaultEntry) -> Result<()> {
        if self.data.entries.iter().any(|e| e.name == entry.name) {
            return Err(CoreError::CredentialAlreadyExists(entry.name));
        }
        self.data.entries.push(entry);
        if let Err(error) = self.save() {
            self.data.entries.pop();
            return Err(error);
        }
        Ok(())
    }

    /// Replace an entry (or add it if it doesn't exist).
    pub fn upsert(&mut self, entry: VaultEntry) -> Result<()> {
        if let Some(idx) = self.data.entries.iter().position(|e| e.name == entry.name) {
            let before = std::mem::replace(&mut self.data.entries[idx], entry);
            if let Err(error) = self.save() {
                self.data.entries[idx] = before;
                return Err(error);
            }
            Ok(())
        } else {
            self.add(entry)
        }
    }

    /// Replace or add SEVERAL entries in one vault-file replacement.
    /// A failed save restores the in-memory entries; crash and ambiguous storage outcomes still require reconciliation.
    pub fn upsert_many(&mut self, entries: &[VaultEntry]) -> Result<()> {
        let snapshot = self.data.entries.clone();
        for entry in entries {
            if let Some(idx) = self.data.entries.iter().position(|e| e.name == entry.name) {
                self.data.entries[idx] = entry.clone();
            } else {
                self.data.entries.push(entry.clone());
            }
        }
        if let Err(e) = self.save() {
            self.data.entries = snapshot;
            return Err(e);
        }
        Ok(())
    }

    /// Remove an entry by name. Returns the removed entry.
    ///
    /// Deliberately NOT restricted to credentials: with the daemon stopped, `hestia vault
    /// remove` is the break-glass path, and it must be able to reach a system entry. The
    /// running surfaces (operator HTTP, agent MCP) refuse system entries before they get
    /// here; see [`system_entry_role`].
    pub fn remove(&mut self, name: &str) -> Result<VaultEntry> {
        let idx = self
            .data
            .entries
            .iter()
            .position(|e| e.name == name)
            .ok_or_else(|| CoreError::CredentialNotFound(name.to_string()))?;
        let removed = self.data.entries.remove(idx);
        if let Err(error) = self.save() {
            self.data.entries.insert(idx, removed);
            return Err(error);
        }
        Ok(removed)
    }

    /// Install a hook that runs before EVERY save and may refuse it. The daemon installs one that
    /// makes the witness chain durable first (group commit, storage::durability): a vault write
    /// often follows an `*_intent` chain row, and since chain commits no longer fsync inline, the
    /// vault (which does fsync) could otherwise reach disk ahead of the rows that justify it.
    pub fn set_pre_save_barrier(&mut self, barrier: PreSaveBarrier) {
        self.pre_save = Some(barrier);
    }

    fn save(&mut self) -> Result<()> {
        if let Some(barrier) = &self.pre_save {
            barrier().map_err(CoreError::SaveBarrier)?;
        }
        // Timed (state-lock instrumentation): a vault save derives a fresh Argon2 key, encrypts
        // the whole vault and fsyncs, and the daemon does it while holding its state lock (#453).
        let next_generation = crate::server::state_lock::time_section("vault.save", || {
            if self.writer_lease.is_some() {
                storage::save_if_current_locked(&self.path, &self.passphrase, &self.data)
            } else {
                storage::save_if_current(&self.path, &self.passphrase, &self.data)
            }
        })?;
        self.data.generation = next_generation;
        Ok(())
    }

    /// Keep a rejected policy edit out of later saves. Crash and ambiguous
    /// storage outcomes still require reconciliation.
    fn edit_policy<T>(&mut self, edit: impl FnOnce(&mut VaultPolicyState) -> T) -> Result<T> {
        let before = self.data.policy.clone();
        let value = edit(&mut self.data.policy);
        if let Err(error) = self.save() {
            self.data.policy = before;
            return Err(error);
        }
        Ok(value)
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Read the policy state stored inside the vault.
    pub fn policy(&self) -> &VaultPolicyState {
        &self.data.policy
    }

    /// Operator-authored policy lists. Cloned rather than borrowed so callers can hold
    /// them past the vault lock — the law is read on every session start and every
    /// `hestia_operating_law` call, and holding the vault while composing a reply is how
    /// a read path becomes a contention path.
    /// Moves whenever the policy lists are replaced in memory — the lock-free law publication
    /// (`server::published`) republishes when it does.
    pub fn policy_lists_generation(&self) -> u64 {
        self.policy_lists_gen
    }

    pub fn policy_lists(&self) -> policy_lists::PolicyLists {
        self.data.policy_lists.clone()
    }

    /// Replace the policy lists and persist. Operator-only surface: the caller is
    /// responsible for having established operator authority BEFORE reaching here.
    pub fn set_policy_lists(&mut self, lists: policy_lists::PolicyLists) -> Result<()> {
        let before = std::mem::replace(&mut self.data.policy_lists, lists);
        if let Err(error) = self.save() {
            self.data.policy_lists = before;
            return Err(error);
        }
        self.policy_lists_gen = next_policy_lists_gen();
        Ok(())
    }

    /// Ratified gate hashes. Read freely; only the operator surface may write them.
    pub fn gate_expectations(&self) -> gate_integrity::GateExpectations {
        self.data.gate_expectations.clone()
    }

    /// Ratify gate bytes as expected. OPERATOR-ONLY — the caller must have established
    /// operator authority before reaching here, because ratifying an already-tampered gate
    /// is precisely how an attacker would launder one.
    pub fn set_gate_expectations(&mut self, e: gate_integrity::GateExpectations) -> Result<()> {
        let before = std::mem::replace(&mut self.data.gate_expectations, e);
        if let Err(error) = self.save() {
            self.data.gate_expectations = before;
            return Err(error);
        }
        Ok(())
    }

    /// Replace the vault's policy state and persist.
    pub fn set_policy(&mut self, policy: VaultPolicyState) -> Result<()> {
        self.edit_policy(|current| *current = policy)
    }

    /// Convenience: change just the active preset, keeping overrides + custom rules.
    /// Returns `Err(CoreError::InvalidPreset)` if the preset isn't built-in.
    pub fn set_active_preset(&mut self, preset_name: &str) -> Result<()> {
        if !crate::policy::is_preset_name(preset_name) {
            return Err(CoreError::InvalidPreset(preset_name.to_string()));
        }
        self.edit_policy(|policy| policy.active_preset = preset_name.to_string())
    }

    /// Set (or replace) a per-rule override on a *preset* rule — change its
    /// decision and/or enable/disable it. This is the "edit specifically" path
    /// for the rules that ship with a preset. Sealed on success.
    pub fn set_policy_override(&mut self, rule_id: &str, ov: PolicyOverride) -> Result<()> {
        self.edit_policy(|policy| { policy.overrides.insert(rule_id.to_string(), ov); })
    }

    /// Remove a per-rule override (revert that preset rule to its default).
    pub fn clear_policy_override(&mut self, rule_id: &str) -> Result<()> {
        self.edit_policy(|policy| { policy.overrides.remove(rule_id); })
    }

    /// Set (replace) the per-`(instance, role)` policy overlay for one
    /// orchestrator grain — the dashboard's "edit this orchestrator's policy"
    /// path. Empty `rules` clears the grain. Sealed on success. Access to this
    /// is gated by access to the dashboard/operator surface, not by the call
    /// itself (dp: security is in gating the dashboard, not its functionality).
    pub fn set_instance_overlay(
        &mut self,
        plugin_id: &str,
        role: &str,
        rules: Vec<crate::policy::PolicyRule>,
    ) -> Result<()> {
        self.edit_policy(|policy| { policy.set_instance_overlay(plugin_id, role, rules); })
    }

    /// Add or replace (by `id`) a custom rule layered on top of the preset.
    /// The "edit by category or specifically" path — the rule's `match` may be a
    /// category match or a tool/pattern match. Sealed on success.
    pub fn upsert_custom_rule(&mut self, rule: crate::policy::PolicyRule) -> Result<()> {
        self.edit_policy(|policy| {
            let rules = &mut policy.custom_rules;
            match rules.iter_mut().find(|r| r.id == rule.id) {
                Some(slot) => *slot = rule,
                None => rules.push(rule),
            }
        })
    }

    /// Remove a custom rule by id. Returns whether one was removed.
    pub fn remove_custom_rule(&mut self, rule_id: &str) -> Result<bool> {
        self.edit_policy(|policy| {
            let before = policy.custom_rules.len();
            policy.custom_rules.retain(|r| r.id != rule_id);
            policy.custom_rules.len() != before
        })
    }

    /// Add or replace (by `id`) a rule in a constellation-role overlay (#403
    /// role-scoped law). Overlay rules are folded into the base by strictest
    /// verdict at query time, so they can only tighten. Sealed on success.
    pub fn upsert_role_rule(&mut self, role: &str, rule: crate::policy::PolicyRule) -> Result<()> {
        self.edit_policy(|policy| {
            let rules = policy.role_overlays.entry(role.to_string()).or_default();
            match rules.iter_mut().find(|r| r.id == rule.id) {
                Some(slot) => *slot = rule,
                None => rules.push(rule),
            }
        })
    }

    /// Remove a rule from a role overlay by id; drops the overlay entry when it
    /// empties (so `role_configs` builds no engine for it). Returns whether a
    /// rule was removed.
    pub fn remove_role_rule(&mut self, role: &str, rule_id: &str) -> Result<bool> {
        self.edit_policy(|policy| {
            let mut removed = false;
            if let Some(rules) = policy.role_overlays.get_mut(role) {
                let before = rules.len();
                rules.retain(|r| r.id != rule_id);
                removed = rules.len() != before;
                if rules.is_empty() {
                    policy.role_overlays.remove(role);
                }
            }
            removed
        })
    }

    // ---- Documents: config / metadata / state, enclosed in the vault ----
    //
    // The vault doctrine: every setting and piece of metadata lives here, not in
    // a plaintext sidecar file. A document is `Master` (readable with this
    // outer unlock) or `Sealed` (needs its own credential). Opening a sealed
    // document decrypts into memory only — nothing decrypted touches disk.

    fn doc_pos(&self, namespace: &str, name: &str) -> Option<usize> {
        self.data
            .documents
            .iter()
            .position(|d| d.namespace == namespace && d.name == name)
    }

    /// The content index: every document's namespace + name + protection,
    /// *without* exposing sealed plaintext. Lets a caller enumerate and reason
    /// about contents after the outer unlock.
    pub fn document_index(&self) -> Vec<ItemRef> {
        self.data.documents.iter().map(ItemRef::from).collect()
    }

    /// Store a master-tier document (config / metadata / state). Plaintext is
    /// held inside the outer-encrypted vault. Upserts by (namespace, name).
    pub fn put_document(&mut self, namespace: &str, name: &str, bytes: Vec<u8>) -> Result<()> {
        // Use the same in-memory rollback as the batch path. In particular,
        // a rejected pre-save durability barrier must not leave this failed
        // mutation staged for a later, otherwise unrelated save.
        self.put_documents(namespace, &[(name.to_owned(), bytes)])
    }

    /// Store SEVERAL master-tier documents in one vault-file replacement.
    ///
    /// `put_document` saves per call, so a caller writing a set writes a sequence of commits,
    /// and a failure partway leaves the vault holding a prefix of what was intended. For an
    /// initialisation that claims to be all-or-none (`#987`: seeding an empty seat-config
    /// namespace) a prefix is the worst outcome available — it is neither the old state nor
    /// the new one, and a ratchet that refuses non-empty namespaces can then never repair it.
    ///
    /// The vault file is written whole, so staging every document and saving once avoids a
    /// partial document set. On an error the in-memory index is rolled back to its snapshot,
    /// preventing a rejected mutation from riding on a later save. Crash and ambiguous
    /// storage acknowledgements still require reconciliation.
    pub fn put_documents(&mut self, namespace: &str, entries: &[(String, Vec<u8>)]) -> Result<()> {
        let entries: Vec<_> = entries.iter()
            .map(|(name, bytes)| (namespace, name.as_str(), bytes.as_slice()))
            .collect();
        self.put_document_set(&entries)
    }

    /// Store a cross-namespace document set in one vault-file replacement.
    /// A returned error restores every in-memory document to its pre-call value.
    pub(crate) fn put_document_set(&mut self, entries: &[(&str, &str, &[u8])]) -> Result<()> {
        let snapshot = self.data.documents.clone();
        for &(namespace, name, bytes) in entries {
            let doc = Document::master(namespace, name, bytes.to_vec());
            match self.doc_pos(namespace, name) {
                Some(i) => self.data.documents[i] = doc,
                None => self.data.documents.push(doc),
            }
        }
        if let Err(e) = self.save() {
            self.data.documents = snapshot;
            return Err(e);
        }
        Ok(())
    }

    /// Remove SEVERAL documents as ONE commit — the inverse of [`put_documents`](Self::put_documents),
    /// with the same in-memory rollback on a failed save. Crash and ambiguous storage outcomes
    /// still require reconciliation. Absent names are no-ops. Used to undo a seed whose record failed.
    pub fn remove_documents(&mut self, namespace: &str, names: &[String]) -> Result<()> {
        let snapshot = self.data.documents.clone();
        self.data
            .documents
            .retain(|d| !(d.namespace == namespace && names.iter().any(|n| *n == d.name)));
        if let Err(e) = self.save() {
            self.data.documents = snapshot;
            return Err(e);
        }
        Ok(())
    }

    /// Read a master-tier document's bytes. `None` if absent or sealed (use
    /// [`open_document`](Self::open_document) for sealed items).
    pub fn get_document(&self, namespace: &str, name: &str) -> Option<&[u8]> {
        self.doc_pos(namespace, name)
            .and_then(|i| self.data.documents[i].master_bytes())
    }

    /// Store a document sealed under an INDEPENDENT credential. The outer unlock
    /// will reveal the item exists but not its plaintext; opening needs
    /// `credential`. Upserts by (namespace, name).
    pub fn seal_document(
        &mut self,
        namespace: &str,
        name: &str,
        bytes: &[u8],
        credential: &str,
    ) -> Result<()> {
        let doc = Document::sealed(namespace, name, bytes, credential)?;
        match self.doc_pos(namespace, name) {
            Some(i) => {
                let before = std::mem::replace(&mut self.data.documents[i], doc);
                if let Err(error) = self.save() {
                    self.data.documents[i] = before;
                    return Err(error);
                }
            }
            None => {
                self.data.documents.push(doc);
                if let Err(error) = self.save() {
                    self.data.documents.pop();
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    /// Open a document INTO MEMORY. For a sealed document, `credential` is its
    /// independent secret. Returns a zeroizing buffer; nothing touches disk.
    pub fn open_document(
        &self,
        namespace: &str,
        name: &str,
        credential: &str,
    ) -> Result<Zeroizing<Vec<u8>>> {
        let i = self
            .doc_pos(namespace, name)
            .ok_or_else(|| CoreError::CredentialNotFound(format!("{namespace}/{name}")))?;
        self.data.documents[i].open(credential)
    }

    pub fn remove_document(&mut self, namespace: &str, name: &str) -> Result<()> {
        let i = self
            .doc_pos(namespace, name)
            .ok_or_else(|| CoreError::CredentialNotFound(format!("{namespace}/{name}")))?;
        let removed = self.data.documents.remove(i);
        if let Err(error) = self.save() {
            self.data.documents.insert(i, removed);
            return Err(error);
        }
        Ok(())
    }

    // ---- Recursion: a sub-vault is a sealed document whose plaintext is itself
    // a whole `VaultData`, opened with its own credential. ----

    /// Store a nested vault, sealed under its own `credential`.
    /// The sub-vault's contents are invisible (and unreadable) under the outer unlock alone.
    pub fn put_subvault(
        &mut self,
        namespace: &str,
        name: &str,
        sub: &VaultData,
        credential: &str,
    ) -> Result<()> {
        let bytes = serde_json::to_vec(sub)?;
        self.seal_document(namespace, name, &bytes, credential)
    }

    /// Open a nested vault into memory with its `credential`.
    pub fn open_subvault(
        &self,
        namespace: &str,
        name: &str,
        credential: &str,
    ) -> Result<VaultData> {
        let bytes = self.open_document(namespace, name, credential)?;
        let sub: VaultData = serde_json::from_slice(&bytes)?;
        Ok(sub)
    }

    /// Directory the vault file lives in (where legacy plaintext sidecars sit).
    pub fn home_dir(&self) -> Option<&std::path::Path> {
        self.path.parent()
    }
}

/// Open the vault for a hestia `home` using `HESTIA_PASSPHRASE` (the daemon/CLI
/// automation path). Errors if the passphrase isn't set — naivety: instance
/// data is unreadable until unlock. For read-mostly callers (plugins) that
/// don't hold the long-lived server vault handle.
pub fn open_with_env(home: &std::path::Path) -> anyhow::Result<Vault> {
    let pass = std::env::var("HESTIA_PASSPHRASE")
        .map_err(|_| anyhow::anyhow!("HESTIA_PASSPHRASE not set — vault is locked"))?;
    Vault::open(storage::vault_path(home), pass)
        .map_err(|e| anyhow::anyhow!("opening vault at {}: {e}", home.display()))
}

/// Load a serde value from a master-tier vault document, migrating a legacy
/// plaintext sidecar file if the document doesn't exist yet (older installs).
/// Returns `T::default()` if neither is present. The vault doctrine in one
/// helper: config/metadata/state lives in the vault, not in plaintext files.
pub fn load_doc<T: serde::de::DeserializeOwned + Default>(
    vault: &Vault,
    namespace: &str,
    name: &str,
    legacy_filename: &str,
) -> anyhow::Result<T> {
    use anyhow::Context;
    if let Some(bytes) = vault.get_document(namespace, name) {
        return serde_json::from_slice(bytes)
            .with_context(|| format!("parsing vault document {namespace}/{name}"));
    }
    if let Some(home) = vault.home_dir() {
        let legacy = home.join(legacy_filename);
        if legacy.exists() {
            let data = std::fs::read(&legacy)
                .with_context(|| format!("reading legacy {legacy_filename}"))?;
            return serde_json::from_slice(&data)
                .with_context(|| format!("parsing legacy {legacy_filename}"));
        }
    }
    Ok(T::default())
}

/// Authority-sensitive read: only a genuinely absent item defaults. A present
/// sealed, duplicate or unreadable item is not evidence of an empty store.
pub fn load_doc_checked<T: serde::de::DeserializeOwned + Default>(
    vault: &Vault, namespace: &str, name: &str, legacy_filename: &str,
) -> anyhow::Result<T> {
    use anyhow::Context;
    let matching = vault.document_index().into_iter()
        .filter(|item| item.namespace == namespace && item.name == name).count();
    anyhow::ensure!(matching <= 1, "duplicate authority documents {namespace}/{name}");
    if matching == 1 {
        let bytes = vault.get_document(namespace, name)
            .ok_or_else(|| anyhow::anyhow!("authority document {namespace}/{name} is sealed or unreadable"))?;
        return serde_json::from_slice(bytes).with_context(|| format!("parsing authority document {namespace}/{name}"));
    }
    if let Some(home) = vault.home_dir() {
        let legacy = home.join(legacy_filename);
        match std::fs::read(&legacy) {
            Ok(bytes) => return serde_json::from_slice(&bytes).with_context(|| format!("parsing legacy authority {legacy_filename}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::symlink_metadata(&legacy) {
                    Err(missing) if missing.kind() == std::io::ErrorKind::NotFound => {},
                    Ok(_) => return Err(e).with_context(|| format!("reading legacy authority {legacy_filename}")),
                    Err(other) => return Err(other).with_context(|| format!("checking legacy authority {legacy_filename}")),
                }
            }
            Err(e) => return Err(e).with_context(|| format!("reading legacy authority {legacy_filename}")),
        }
    }
    Ok(T::default())
}

/// Persist a serde value as an encrypted master-tier vault document, then remove
/// any legacy plaintext sidecar (completing migration).
pub fn save_doc<T: serde::Serialize>(
    vault: &mut Vault,
    namespace: &str,
    name: &str,
    legacy_filename: &str,
    value: &T,
) -> anyhow::Result<()> {
    use anyhow::Context;
    let bytes = serde_json::to_vec_pretty(value)
        .with_context(|| format!("serializing {namespace}/{name}"))?;
    vault
        .put_document(namespace, name, bytes)
        .with_context(|| format!("writing vault document {namespace}/{name}"))?;
    remove_legacy_sidecar(vault, legacy_filename);
    Ok(())
}

pub(crate) fn remove_legacy_sidecar(vault: &Vault, legacy_filename: &str) {
    if let Some(legacy) = vault.home_dir().map(|h| h.join(legacy_filename)) {
        if legacy.exists() {
            let _ = std::fs::remove_file(&legacy);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn system_entries_are_classified_and_credentials_are_not() {
        for n in ["ai_identity_lct_id", "ai_identity_pubkey", "ai_identity_secret", "hub_urls",
                  "constellation_device_key:00000000-0000-0000-0000-000000000000"] {
            assert!(system_entry_role(n).is_some(), "{n} is daemon-owned");
        }
        for n in ["github-pat", "p0-004-cred", "openai-key", "ai_identity", "hub_urls_backup",
                  "constellation_device_key"] {
            assert!(system_entry_role(n).is_none(), "{n} is an ordinary credential");
        }
    }

    fn temp_path() -> (TempDir, PathBuf) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("vault.enc");
        (dir, path)
    }

    #[test]
    fn failed_single_document_save_does_not_change_live_document() {
        let (_dir, path) = temp_path();
        let mut vault = Vault::init(path, "p".into()).unwrap();
        vault.put_document("scope", "standing", b"old".to_vec()).unwrap();
        vault.set_pre_save_barrier(std::sync::Arc::new(|| Err("synthetic barrier failure".into())));

        assert!(vault.put_document("scope", "standing", b"failed".to_vec()).is_err());
        assert_eq!(vault.get_document("scope", "standing").unwrap(), b"old");
        assert!(vault.put_document("scope", "new", b"failed".to_vec()).is_err());
        assert!(vault.get_document("scope", "new").is_none());
    }

    #[test]
    fn failed_single_document_save_cannot_ride_on_later_unrelated_save() {
        let (_dir, path) = temp_path();
        let mut vault = Vault::init(path.clone(), "p".into()).unwrap();
        vault.put_document("scope", "standing", b"old".to_vec()).unwrap();
        vault.set_pre_save_barrier(std::sync::Arc::new(|| Err("synthetic barrier failure".into())));
        assert!(vault.put_document("scope", "standing", b"failed".to_vec()).is_err());
        assert_eq!(Vault::open(path.clone(), "p".into()).unwrap()
            .get_document("scope", "standing").unwrap(), b"old");

        vault.set_pre_save_barrier(std::sync::Arc::new(|| Ok(())));
        vault.put_document("unrelated", "record", b"new".to_vec()).unwrap();
        let reopened = Vault::open(path, "p".into()).unwrap();
        assert_eq!(reopened.get_document("scope", "standing").unwrap(), b"old");
        assert_eq!(reopened.get_document("unrelated", "record").unwrap(), b"new");
    }

    #[test]
    fn failed_policy_save_cannot_ride_on_later_document_save() {
        let (_dir, path) = temp_path();
        let mut vault = Vault::init(path.clone(), "p".into()).unwrap();
        assert_eq!(vault.policy().active_preset, "safety");
        vault.set_pre_save_barrier(std::sync::Arc::new(|| Err("synthetic barrier failure".into())));
        assert!(vault.set_active_preset("permissive").is_err());
        assert_eq!(Vault::open(path.clone(), "p".into()).unwrap().policy().active_preset, "safety");

        vault.set_pre_save_barrier(std::sync::Arc::new(|| Ok(())));
        vault.put_document("unrelated", "record", b"new".to_vec()).unwrap();
        let reopened = Vault::open(path, "p".into()).unwrap();
        assert_eq!(reopened.get_document("unrelated", "record").unwrap(), b"new");
        assert_eq!(reopened.policy().active_preset, "safety");
    }

    #[test]
    fn rejected_policy_insert_remove_and_overlay_leave_no_staged_changes() {
        use crate::policy::{PolicyDecision, PolicyMatch, PolicyRule};
        let (_dir, path) = temp_path();
        let mut vault = Vault::init(path.clone(), "p".into()).unwrap();
        let rule = PolicyRule {
            id: "synthetic-rule".into(), name: "synthetic".into(), priority: 5,
            decision: PolicyDecision::Deny, reason: None, r#match: PolicyMatch::default(),
        };
        vault.upsert_custom_rule(rule.clone()).unwrap();
        vault.set_policy_override("warn-network", PolicyOverride {
            decision: Some(PolicyDecision::Deny), enabled: None,
        }).unwrap();
        let before = serde_json::to_value(vault.policy()).unwrap();
        vault.set_pre_save_barrier(std::sync::Arc::new(|| Err("synthetic barrier failure".into())));

        assert!(vault.clear_policy_override("warn-network").is_err());
        assert_eq!(serde_json::to_value(vault.policy()).unwrap(), before);
        assert!(vault.remove_custom_rule("synthetic-rule").is_err());
        assert_eq!(serde_json::to_value(vault.policy()).unwrap(), before);
        assert!(vault.set_instance_overlay("synthetic", "role", vec![rule.clone()]).is_err());
        assert_eq!(serde_json::to_value(vault.policy()).unwrap(), before);
        assert!(vault.upsert_role_rule("role", rule).is_err());
        assert_eq!(serde_json::to_value(vault.policy()).unwrap(), before);

        vault.set_pre_save_barrier(std::sync::Arc::new(|| Ok(())));
        vault.put_document("unrelated", "record", b"new".to_vec()).unwrap();
        let reopened = Vault::open(path, "p".into()).unwrap();
        assert_eq!(serde_json::to_value(reopened.policy()).unwrap(), before);
    }

    #[test]
    fn rejected_policy_lists_cannot_ride_on_later_document_save() {
        let (_dir, path) = temp_path();
        let mut vault = Vault::init(path.clone(), "p".into()).unwrap();
        let generation = vault.policy_lists_generation();
        let mut lists = policy_lists::PolicyLists::new();
        lists.insert("synthetic".into(), policy_lists::PolicyList {
            name: "synthetic".into(), description: "test only".into(),
            kind: policy_lists::ListKind::Allow, entries: vec!["synthetic".into()],
            bound_to: vec!["synthetic".into()], grants: vec![], enabled: true,
        });
        vault.set_pre_save_barrier(std::sync::Arc::new(|| Err("synthetic barrier failure".into())));
        assert!(vault.set_policy_lists(lists.clone()).is_err());
        assert!(Vault::open(path.clone(), "p".into()).unwrap().policy_lists().is_empty());

        vault.set_pre_save_barrier(std::sync::Arc::new(|| Ok(())));
        vault.put_document("unrelated", "record", b"new".to_vec()).unwrap();
        let reopened = Vault::open(path, "p".into()).unwrap();
        assert!(reopened.policy_lists().is_empty());
        assert!(vault.policy_lists().is_empty());
        assert_eq!(vault.policy_lists_generation(), generation);

        vault.set_policy_lists(lists.clone()).unwrap();
        assert_ne!(vault.policy_lists_generation(), generation);
        assert_eq!(Vault::open(reopened.path().to_path_buf(), "p".into()).unwrap().policy_lists(), lists);
    }

    #[test]
    fn upsert_many_commits_as_one_or_rolls_back_every_entry() {
        let (_dir, path) = temp_path();
        let mut vault = Vault::init(path.clone(), "p".into()).unwrap();
        vault.upsert(VaultEntry::new("keep", "old")).unwrap();
        vault.set_pre_save_barrier(std::sync::Arc::new(|| Err("stop".into())));
        let error = vault
            .upsert_many(&[VaultEntry::new("one", "1"), VaultEntry::new("two", "2")])
            .unwrap_err();
        assert!(matches!(error, CoreError::SaveBarrier(_)), "{error:?}");
        assert_eq!(vault.get("keep").map(|e| e.secret.as_str()), Some("old"));
        assert!(vault.get("one").is_none() && vault.get("two").is_none());

        vault.set_pre_save_barrier(std::sync::Arc::new(|| Ok(())));
        vault
            .upsert_many(&[VaultEntry::new("keep", "new"), VaultEntry::new("two", "2")])
            .unwrap();
        let reopened = Vault::open(path, "p".into()).unwrap();
        assert_eq!(reopened.get("keep").map(|e| e.secret.as_str()), Some("new"));
        assert_eq!(reopened.get("two").map(|e| e.secret.as_str()), Some("2"));
    }

    #[test]
    fn cross_namespace_document_set_commits_or_rolls_back_every_document() {
        let (_dir, path) = temp_path();
        let mut vault = Vault::init(path.clone(), "p".into()).unwrap();
        vault.put_document("scope", "standing", b"old-standing".to_vec()).unwrap();
        vault.put_document("members", "retired", b"old-retired".to_vec()).unwrap();
        vault.set_pre_save_barrier(std::sync::Arc::new(|| Err("stop".into())));
        let error = vault.put_document_set(&[
            ("scope", "standing", b"new-standing".as_slice()),
            ("members", "retired", b"new-retired".as_slice()),
        ]).unwrap_err();
        assert!(matches!(error, CoreError::SaveBarrier(_)), "{error:?}");
        assert_eq!(vault.get_document("scope", "standing").unwrap(), b"old-standing");
        assert_eq!(vault.get_document("members", "retired").unwrap(), b"old-retired");

        vault.set_pre_save_barrier(std::sync::Arc::new(|| Ok(())));
        vault.put_document("unrelated", "record", b"new".to_vec()).unwrap();
        let reopened = Vault::open(path.clone(), "p".into()).unwrap();
        assert_eq!(reopened.get_document("scope", "standing").unwrap(), b"old-standing");
        assert_eq!(reopened.get_document("members", "retired").unwrap(), b"old-retired");

        vault.put_document_set(&[
            ("scope", "standing", b"new-standing".as_slice()),
            ("members", "retired", b"new-retired".as_slice()),
        ]).unwrap();
        let reopened = Vault::open(path, "p".into()).unwrap();
        assert_eq!(reopened.get_document("scope", "standing").unwrap(), b"new-standing");
        assert_eq!(reopened.get_document("members", "retired").unwrap(), b"new-retired");
    }

    #[test]
    fn rejected_entry_edits_cannot_ride_on_later_document_save() {
        let mut leaked = Vec::new();
        for op in ["add", "replace", "remove"] {
            let (_dir, path) = temp_path();
            let mut vault = Vault::init(path.clone(), "p".into()).unwrap();
            vault.add(VaultEntry::new("existing", "original")).unwrap();
            vault.set_pre_save_barrier(std::sync::Arc::new(|| Err("synthetic barrier failure".into())));
            let failed = match op {
                "add" => vault.add(VaultEntry::new("new", "rejected")).is_err(),
                "replace" => vault.upsert(VaultEntry::new("existing", "rejected")).is_err(),
                _ => vault.remove("existing").is_err(),
            };
            assert!(failed);
            assert!(vault.get("new").is_none(), "{op}: rejected addition remained in memory");
            assert_eq!(vault.get("existing").map(|e| e.secret.as_str()), Some("original"),
                       "{op}: failed edit changed the in-memory entry");
            let before = Vault::open(path.clone(), "p".into()).unwrap();
            assert!(before.get("new").is_none());
            assert_eq!(before.get("existing").unwrap().secret, "original");

            vault.set_pre_save_barrier(std::sync::Arc::new(|| Ok(())));
            vault.put_document("unrelated", "record", b"new".to_vec()).unwrap();
            let after = Vault::open(path, "p".into()).unwrap();
            if after.get("new").is_some()
                || after.get("existing").map(|e| e.secret.as_str()) != Some("original") {
                leaked.push(op);
            }
        }
        assert!(leaked.is_empty(), "rejected entry operations later persisted: {leaked:?}");
    }

    #[test]
    fn rejected_sealed_and_removed_documents_cannot_ride_on_later_save() {
        let mut leaked = Vec::new();
        for op in ["seal", "seal_new", "remove"] {
            let (_dir, path) = temp_path();
            let mut vault = Vault::init(path.clone(), "p".into()).unwrap();
            vault.put_document("fixture", "existing", b"old".to_vec()).unwrap();
            vault.set_pre_save_barrier(std::sync::Arc::new(|| Err("synthetic barrier failure".into())));
            let failed = match op {
                "seal" => vault.seal_document("fixture", "existing", b"new", "p").is_err(),
                "seal_new" => vault.seal_document("fixture", "new", b"new", "p").is_err(),
                _ => vault.remove_document("fixture", "existing").is_err(),
            };
            assert!(failed);
            let memory_old = vault.get_document("fixture", "existing") == Some(b"old".as_slice())
                && !vault.document_index().iter().any(|item| item.namespace == "fixture" && item.name == "new");
            let before = Vault::open(path.clone(), "p".into()).unwrap();
            assert_eq!(before.get_document("fixture", "existing"), Some(b"old".as_slice()));
            vault.set_pre_save_barrier(std::sync::Arc::new(|| Ok(())));
            vault.put_document("unrelated", "record", b"new".to_vec()).unwrap();
            let after = Vault::open(path, "p".into()).unwrap();
            if !memory_old || after.get_document("fixture", "existing") != Some(b"old".as_slice())
                || after.document_index().iter().any(|item| item.namespace == "fixture" && item.name == "new") {
                leaked.push(op);
            }
        }
        assert!(leaked.is_empty(), "rejected document changes remained staged: {leaked:?}");
    }

    #[test]
    fn rejected_expectations_cannot_ride_on_later_save() {
        let (_dir, path) = temp_path();
        let mut vault = Vault::init(path.clone(), "p".into()).unwrap();
        let mut expectations = gate_integrity::GateExpectations::new();
        expectations.insert("fixture".into(), gate_integrity::GateExpectation {
            sha256: "fixture-digest".into(), plugin_id: "fixture".into(),
            ratified_at: chrono::Utc::now(), note: "synthetic".into(),
        });
        vault.set_pre_save_barrier(std::sync::Arc::new(|| Err("synthetic barrier failure".into())));
        assert!(vault.set_gate_expectations(expectations.clone()).is_err());
        let rejected_in_memory = !vault.gate_expectations().is_empty();
        assert!(Vault::open(path.clone(), "p".into()).unwrap().gate_expectations().is_empty());
        vault.set_pre_save_barrier(std::sync::Arc::new(|| Ok(())));
        vault.put_document("unrelated", "record", b"new".to_vec()).unwrap();
        let reopened = Vault::open(path, "p".into()).unwrap();
        assert!(!rejected_in_memory && reopened.gate_expectations().is_empty(),
                "rejected expectations remained staged");
        vault.set_gate_expectations(expectations.clone()).unwrap();
        assert_eq!(vault.gate_expectations(), expectations);
        assert_eq!(Vault::open(reopened.path().to_path_buf(), "p".into()).unwrap().gate_expectations(), expectations);
    }

    #[test]
    fn init_and_open_round_trip() {
        let (_dir, path) = temp_path();
        let _v = Vault::init(path.clone(), "passphrase".into()).unwrap();
        let v2 = Vault::open(path, "passphrase".into()).unwrap();
        assert_eq!(v2.len(), 0);
        assert_eq!(v2.generation(), 0);
    }

    #[test]
    fn init_fails_when_vault_exists() {
        let (_dir, path) = temp_path();
        Vault::init(path.clone(), "p".into()).unwrap();
        let result = Vault::init(path, "p".into());
        assert!(matches!(result, Err(CoreError::VaultAlreadyExists(_))));
    }

    #[test]
    fn writer_lease_excludes_a_competing_writer_and_releases_on_drop() {
        let (_dir, path) = temp_path();
        let mut daemon = Vault::init(path.clone(), "p".into()).unwrap();
        daemon.hold_writer_lease().unwrap();

        let mut rescue = Vault::open(path.clone(), "p".into()).unwrap();
        assert!(matches!(
            rescue.hold_writer_lease(),
            Err(CoreError::VaultWriterBusy(_))
        ));

        drop(daemon);
        rescue.hold_writer_lease().unwrap();
        rescue
            .put_document("seat-config", "claude-code", b"repaired".to_vec())
            .unwrap();
        assert_eq!(rescue.generation(), 1);
    }

    #[test]
    fn stale_snapshot_cannot_overwrite_newer_authority_after_lease_release() {
        let (_dir, path) = temp_path();
        let mut stale = Vault::init(path.clone(), "p".into()).unwrap();
        let mut writer = Vault::open(path.clone(), "p".into()).unwrap();
        writer.hold_writer_lease().unwrap();
        writer
            .put_document("seat-config", "claude-code", b"new".to_vec())
            .unwrap();
        assert_eq!(writer.generation(), 1);
        drop(writer);

        let err = stale
            .put_document("seat-config", "codex", b"stale".to_vec())
            .unwrap_err();
        assert!(matches!(
            err,
            CoreError::VaultGenerationConflict {
                expected: 0,
                actual: 1,
                ..
            }
        ));
        assert!(stale.get_document("seat-config", "codex").is_none(),
                "a generation-conflicted write must not remain staged");

        let reopened = Vault::open(path, "p".into()).unwrap();
        assert_eq!(reopened.generation(), 1);
        assert_eq!(
            reopened.get_document("seat-config", "claude-code").unwrap(),
            b"new"
        );
        assert!(reopened.get_document("seat-config", "codex").is_none());
    }

    #[test]
    fn add_get_remove_lifecycle() {
        let (_dir, path) = temp_path();
        let mut v = Vault::init(path.clone(), "p".into()).unwrap();

        v.add(VaultEntry::new("key1", "value1")).unwrap();
        v.add(VaultEntry::new("key2", "value2")).unwrap();

        assert_eq!(v.len(), 2);
        assert_eq!(v.list(), vec!["key1", "key2"]);
        assert_eq!(v.get("key1").unwrap().secret, "value1");
        assert!(v.get("nonexistent").is_none());

        let removed = v.remove("key1").unwrap();
        assert_eq!(removed.secret, "value1");
        assert_eq!(v.len(), 1);
        assert!(v.get("key1").is_none());

        // Persists across re-open
        let v2 = Vault::open(path, "p".into()).unwrap();
        assert_eq!(v2.list(), vec!["key2"]);
    }

    #[test]
    fn policy_editing_persists_and_resolves() {
        use crate::policy::{PolicyDecision, PolicyMatch, PolicyRule};
        let (_dir, path) = temp_path();
        let mut v = Vault::init(path.clone(), "p".into()).unwrap();

        // Override a preset rule (warn-network: warn -> deny) — "specifically".
        v.set_policy_override(
            "warn-network",
            PolicyOverride {
                decision: Some(PolicyDecision::Deny),
                enabled: None,
            },
        )
        .unwrap();
        // Add a custom rule matching a category — "by category".
        v.upsert_custom_rule(PolicyRule {
            id: "custom-deny-creds".into(),
            name: "Deny credential access".into(),
            priority: 5,
            decision: PolicyDecision::Deny,
            reason: Some("test".into()),
            r#match: PolicyMatch {
                categories: Some(vec!["credential_access".into()]),
                ..Default::default()
            },
        })
        .unwrap();

        // Sealed in the vault: reopen and confirm both edits survive + apply.
        {
            let v2 = Vault::open(path.clone(), "p".into()).unwrap();
            let cfg = v2.policy().resolve().unwrap();
            assert_eq!(
                cfg.rules
                    .iter()
                    .find(|r| r.id == "warn-network")
                    .unwrap()
                    .decision,
                PolicyDecision::Deny,
                "override persisted + applied",
            );
            assert!(
                cfg.rules.iter().any(|r| r.id == "custom-deny-creds"),
                "custom rule persisted"
            );
        }

        // Clear the override + remove the custom rule; reopen confirms revert.
        let mut v3 = Vault::open(path.clone(), "p".into()).unwrap();
        assert!(v3.remove_custom_rule("custom-deny-creds").unwrap());
        v3.clear_policy_override("warn-network").unwrap();
        let v4 = Vault::open(path, "p".into()).unwrap();
        let cfg = v4.policy().resolve().unwrap();
        assert!(cfg.rules.iter().all(|r| r.id != "custom-deny-creds"));
        assert_eq!(
            cfg.rules
                .iter()
                .find(|r| r.id == "warn-network")
                .unwrap()
                .decision,
            PolicyDecision::Warn,
            "override cleared -> back to preset default",
        );
    }

    #[test]
    fn add_duplicate_fails() {
        let (_dir, path) = temp_path();
        let mut v = Vault::init(path, "p".into()).unwrap();
        v.add(VaultEntry::new("key", "v1")).unwrap();
        let result = v.add(VaultEntry::new("key", "v2"));
        assert!(matches!(result, Err(CoreError::CredentialAlreadyExists(_))));
    }

    #[test]
    fn upsert_replaces_existing() {
        let (_dir, path) = temp_path();
        let mut v = Vault::init(path, "p".into()).unwrap();
        v.add(VaultEntry::new("key", "v1")).unwrap();
        v.upsert(VaultEntry::new("key", "v2")).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v.get("key").unwrap().secret, "v2");
    }

    #[test]
    fn role_rule_upsert_remove_round_trip_and_reload() {
        let (_dir, path) = temp_path();
        let mut v = Vault::init(path.clone(), "p".into()).unwrap();
        let rule = crate::policy::PolicyRule {
            id: "custom-no-x".into(),
            name: "no X".into(),
            priority: 0,
            decision: crate::policy::PolicyDecision::Deny,
            reason: None,
            r#match: crate::policy::PolicyMatch {
                tools: Some(vec!["X".into()]),
                ..Default::default()
            },
        };
        v.upsert_role_rule("role:constellation:mesh-worker", rule.clone())
            .unwrap();
        // Sealed round-trip: reopen and the overlay survives.
        let v2 = Vault::open(path, "p".into()).unwrap();
        let rules = v2
            .policy()
            .role_overlays
            .get("role:constellation:mesh-worker")
            .unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].id, "custom-no-x");
        // Upsert by id replaces, remove empties + drops the overlay key.
        v.upsert_role_rule("role:constellation:mesh-worker", rule)
            .unwrap();
        assert_eq!(
            v.policy().role_overlays["role:constellation:mesh-worker"].len(),
            1
        );
        assert!(
            v.remove_role_rule("role:constellation:mesh-worker", "custom-no-x")
                .unwrap()
        );
        assert!(v.policy().role_overlays.is_empty());
    }

    #[test]
    fn remove_missing_errors() {
        let (_dir, path) = temp_path();
        let mut v = Vault::init(path, "p".into()).unwrap();
        let result = v.remove("nonexistent");
        assert!(matches!(result, Err(CoreError::CredentialNotFound(_))));
    }

    // ---- Recursive-vault doctrine ----

    #[test]
    fn master_document_round_trips_through_the_vault() {
        let (_dir, path) = temp_path();
        let mut v = Vault::init(path.clone(), "master".into()).unwrap();
        v.put_document(
            "config",
            "daemon",
            b"{\"bind\":\"127.0.0.1:7711\"}".to_vec(),
        )
        .unwrap();

        // Persists across re-open, readable with the outer unlock.
        let v2 = Vault::open(path, "master".into()).unwrap();
        assert_eq!(
            v2.get_document("config", "daemon").unwrap(),
            b"{\"bind\":\"127.0.0.1:7711\"}"
        );
        let idx = v2.document_index();
        assert_eq!(idx.len(), 1);
        assert_eq!(idx[0].protection, Protection::Master);
    }

    #[test]
    fn sealed_document_needs_its_own_credential_not_just_the_master() {
        let (_dir, path) = temp_path();
        let mut v = Vault::init(path.clone(), "master".into()).unwrap();
        v.seal_document(
            "secrets",
            "high_tier_key",
            b"top-secret-bytes",
            "second-factor",
        )
        .unwrap();

        let v2 = Vault::open(path, "master".into()).unwrap();
        // The outer unlock reveals the item EXISTS + that it's sealed...
        let idx = v2.document_index();
        assert_eq!(idx[0].name, "high_tier_key");
        assert!(matches!(idx[0].protection, Protection::Sealed { .. }));
        // ...but not its plaintext: get_document (master path) sees nothing.
        assert!(v2.get_document("secrets", "high_tier_key").is_none());
        // Opening with the master passphrase fails — needs the seal credential.
        assert!(
            v2.open_document("secrets", "high_tier_key", "master")
                .is_err()
        );
        // The independent credential opens it, into memory.
        let opened = v2
            .open_document("secrets", "high_tier_key", "second-factor")
            .unwrap();
        assert_eq!(&*opened, b"top-secret-bytes");
    }

    #[test]
    fn no_plaintext_ever_hits_disk() {
        const MASTER_MARK: &[u8] = b"MASTER_PLAINTEXT_MARKER_zzz";
        const SEALED_MARK: &[u8] = b"SEALED_PLAINTEXT_MARKER_qqq";
        let (_dir, path) = temp_path();
        let mut v = Vault::init(path.clone(), "master".into()).unwrap();
        v.put_document("config", "m", MASTER_MARK.to_vec()).unwrap();
        v.seal_document("secrets", "s", SEALED_MARK, "second")
            .unwrap();

        // The on-disk file must contain NEITHER plaintext — master docs are
        // outer-encrypted, sealed docs are double-encrypted.
        let raw = std::fs::read(&path).unwrap();
        assert!(
            !contains(&raw, MASTER_MARK),
            "master plaintext leaked to disk"
        );
        assert!(
            !contains(&raw, SEALED_MARK),
            "sealed plaintext leaked to disk"
        );
    }

    #[test]
    fn subvault_is_recursive_and_independently_locked() {
        let (_dir, path) = temp_path();
        let mut v = Vault::init(path.clone(), "master".into()).unwrap();

        // Build a nested vault in memory and seal it under its own credential.
        let mut sub = VaultData::default();
        sub.entries
            .push(VaultEntry::new("inner_key", "inner_secret"));
        v.put_subvault("nested", "hub_state", &sub, "sub-cred")
            .unwrap();

        let v2 = Vault::open(path, "master".into()).unwrap();
        // Wrong credential → no access to the sub-vault.
        assert!(v2.open_subvault("nested", "hub_state", "master").is_err());
        // Correct credential → the nested vault opens in memory.
        let opened = v2.open_subvault("nested", "hub_state", "sub-cred").unwrap();
        assert_eq!(opened.entries.len(), 1);
        assert_eq!(opened.entries[0].name, "inner_key");
        assert_eq!(opened.entries[0].secret, "inner_secret");
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }
}
