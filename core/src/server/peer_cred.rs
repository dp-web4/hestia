//! S2a.0 — hestia knows its caller (entity-accounts PRD r6, SAGE #834; hestia #954).
//!
//! Over TCP loopback hestia cannot tell one local uid from another: a member proves itself only
//! by the `plugin_id` it asserts, so any local process can connect as any member. A unix-socket
//! listener closes that at the kernel. On accept, the peer's uid is read with `SO_PEERCRED`
//! (tokio's `UnixStream::peer_cred`, `getpeereid` on macOS), carried on every request of that
//! connection inside a [`Transport`] extension, and `hestia_connect` checks the claimed member
//! against the operator's uid map ([`CALLER_UID_MAP_FILE`]). The TCP listener stamps
//! [`Transport::Tcp`], so a connect that arrives with no marker at all is refused rather than
//! read as TCP.
//!
//! HONEST SCOPE of this first slice:
//! - The check binds the CLAIM AT CONNECT. A `session_id` minted over the socket is still a
//!   bearer token afterwards; binding later calls to the minting uid is the next slice.
//! - What the session DOES keep (#1773 gaps 1 and 2) is how its id was handed out
//!   ([`Acquisition`], on the session in an [`AcquisitionCell`]). That is written to the chain
//!   as a [`ACQUIRED_EVENT`] row, bounded as [`AcquisitionRows`] describes, and rows written
//!   under the session carry it (`history_witness`). A refused claim is a
//!   [`ACQUISITION_REFUSED_EVENT`] row, also bounded.
//! - The TCP listener is unchanged and stays open. Callers move to the socket member by member;
//!   closing TCP to members is a deploy decision once they have.
//! - The uid that runs hestia is the operator's. On Legion today every seat shares that uid
//!   (PRD F3), so a caller at the daemon's uid is reported `peercred:daemon-uid` and NOT narrowed:
//!   the kernel proves the uid, and the uid proves nothing finer. That stays true until seats
//!   have their own uids (S8).

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};

/// The kernel's account of who is on the other end of a unix-socket connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallerCred {
    pub uid: u32,
    pub gid: u32,
    /// Linux reports it with the uid; on macOS tokio reads it separately (`LOCAL_PEERPID`).
    /// Nothing here decides on it.
    pub pid: Option<i32>,
}

/// Which listener a request arrived on, stamped on the HTTP request by that listener. The
/// connect handler reads it back through rmcp's request parts; a request carrying neither
/// variant is one whose transport is unknown, and `hestia_connect` refuses it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    /// TCP: the caller is named only by the `plugin_id` it asserts.
    Tcp,
    /// Unix socket: the caller is the uid the kernel reported at accept.
    Unix(CallerCred),
}

/// Stamp [`Transport::Tcp`] on every request `app` serves that carries no marker yet. For the
/// TCP listener only. It never overwrites, so a socket request keeps its credential even if this
/// layer ends up on the app the socket serves.
pub fn mark_tcp(app: axum::Router) -> axum::Router {
    app.layer(axum::middleware::from_fn(
        |mut req: axum::extract::Request, next: axum::middleware::Next| async move {
            if req.extensions().get::<Transport>().is_none() {
                req.extensions_mut().insert(Transport::Tcp);
            }
            next.run(req).await
        },
    ))
}

/// Operator-written map, `<home>/caller-uids.json`: `{"uids": {"1001": "legion-being"}}`.
/// Each value is the member id (`plugin_id`) that uid may connect as. A uid maps to ONE member.
///
/// Optional `"law_askers": ["git-manager"]`: the members the operator lets ask how the law treats
/// ANOTHER member (`hestia_gate_evaluate_member`). Attribution alone is not that permission: a
/// mapped member may evaluate itself, but reading another member's verdicts (its role and
/// instance overlays included) is a cross-member disclosure the operator grants by name.
///
/// Optional `"mesh_forwarders": ["cbp-being"]`: the members the operator lets forward OTHER
/// members' outgoing mesh mail (`hestia_egress_pending`). See [`MeshForwarders`].
pub const CALLER_UID_MAP_FILE: &str = "caller-uids.json";

#[derive(Debug, Default, Deserialize)]
struct UidMapFile {
    #[serde(default)]
    uids: BTreeMap<String, String>,
    #[serde(default)]
    law_askers: std::collections::BTreeSet<String>,
    /// `None` when the key is absent, which is not the same as an empty list: absent means the
    /// operator has not decided, empty means nobody forwards.
    #[serde(default)]
    mesh_forwarders: Option<std::collections::BTreeSet<String>>,
}

/// Read and parse the map under the same strict-ownership rule as [`load_uid_map`]; `None` when
/// it is absent.
fn read_uid_map_file(home: &Path) -> Result<Option<(std::path::PathBuf, UidMapFile)>> {
    use std::io::Read;
    let path = home.join(CALLER_UID_MAP_FILE);
    // `symlink_metadata`, not `exists`: a dangling symlink at the path is present, and refused.
    if matches!(std::fs::symlink_metadata(&path), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        return Ok(None);
    }
    #[cfg(unix)]
    let mut file = open_uid_map_strict(home, &path)?;
    #[cfg(not(unix))]
    let mut file = std::fs::File::open(&path).with_context(|| format!("opening {}", path.display()))?;
    let mut raw = String::new();
    file.read_to_string(&mut raw).with_context(|| format!("reading {}", path.display()))?;
    let parsed: UidMapFile =
        serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
    Ok(Some((path, parsed)))
}

/// The members the operator lets ask the law about another member (`law_askers`). Read fresh on
/// every question, like the uid map on every connect. An absent map or key names nobody; a map
/// that cannot be read safely is an error, which the caller treats as "not declared" (closed).
pub fn load_law_askers(home: &Path) -> Result<std::collections::BTreeSet<String>> {
    Ok(read_uid_map_file(home)?.map(|(_, f)| f.law_askers).unwrap_or_default())
}

/// The first `(major, minor)` release in which a machine whose operator has not written
/// `mesh_forwarders` refuses to hand out or settle other members' outgoing mail. Until then it
/// still does, and says so: refusing on the day of the upgrade would stop the fleet's mail.
pub const UNDESIGNATED_FORWARDING_ENDS: (u64, u64) = (0, 6);

/// Whether a daemon of `version` is still in the warn-first stage. A version that does not parse
/// is treated as past it.
pub fn undesignated_forwarding_admitted(version: &str) -> bool {
    let mut parts = version.split('.').map(|p| p.parse::<u64>().ok());
    match (parts.next().flatten(), parts.next().flatten()) {
        (Some(major), Some(minor)) => (major, minor) < UNDESIGNATED_FORWARDING_ENDS,
        _ => false,
    }
}

/// Who the operator lets forward other members' outgoing mesh mail (`mesh_forwarders`), with the
/// members the same file binds to a uid.
#[derive(Debug, Default)]
pub struct MeshForwarders {
    named: Option<std::collections::BTreeSet<String>>,
    uid_bound: std::collections::BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForwarderCheck {
    /// Named by the operator, and proven as far as this machine can prove it.
    Designated,
    /// The operator has not written `mesh_forwarders` at all.
    Undesignated,
    /// `mesh_forwarders` is written and does not name this member.
    NotNamed,
    /// Named, and bound to a uid in the same file, but this session was not opened over the
    /// socket by that uid: it only claims the name.
    Unproven,
}

/// What the operator is told while no forwarder is designated and `members` act as one: on the
/// dashboard, in the daemon's log and in each full listing. A daemon of `version` either still
/// admits them or has stopped.
pub fn undesignated_forwarding_notice<'a>(
    members: impl Iterator<Item = &'a str>,
    version: &str,
) -> String {
    // Member ids are caller-chosen over TCP, so the list is cut.
    let who = members.take(5).map(|m| format!("{m:?}")).collect::<Vec<_>>().join(", ");
    let (major, minor) = UNDESIGNATED_FORWARDING_ENDS;
    let (state, until) = if undesignated_forwarding_admitted(version) {
        (
            "No mesh forwarder is designated on this machine, so any member may list and settle \
             other members' outgoing mail",
            format!(" From v{major}.{minor}.0 this is refused, and mesh mail stops until it is done."),
        )
    } else {
        (
            "Outgoing mesh mail is stopped: no mesh forwarder is designated on this machine",
            String::new(),
        )
    };
    format!(
        "{state}. Acting as forwarder: {who}. Name this machine's forwarder in \
         \"mesh_forwarders\" in {CALLER_UID_MAP_FILE} (docs/UPGRADE_NOTES.md).{until}"
    )
}

impl MeshForwarders {
    pub fn is_undesignated(&self) -> bool {
        self.named.is_none()
    }

    /// Over TCP a member is only a claimed name, so where the operator HAS bound the forwarder to
    /// a uid the kernel's word is required. Where they have not (every seat under one uid), the
    /// name is all there is, the same as for a member's own inbox (#1773, #954).
    pub fn check(&self, member: &str, acquired: Acquisition) -> ForwarderCheck {
        match &self.named {
            None => ForwarderCheck::Undesignated,
            Some(named) if !named.contains(member) => ForwarderCheck::NotNamed,
            Some(_)
                if self.uid_bound.contains(member)
                    && !matches!(acquired, Acquisition::Peercred { .. }) =>
            {
                ForwarderCheck::Unproven
            }
            Some(_) => ForwarderCheck::Designated,
        }
    }
}

/// Read fresh on every call, like the rest of the file, so an edit needs no restart. An absent
/// file is undesignated; one that cannot be read safely is an error, and the caller refuses.
pub fn load_mesh_forwarders(home: &Path) -> Result<MeshForwarders> {
    Ok(read_uid_map_file(home)?
        .map(|(_, f)| MeshForwarders {
            named: f.mesh_forwarders,
            uid_bound: f.uids.into_values().collect(),
        })
        .unwrap_or_default())
}

/// The map exists but someone other than the daemon's uid could have written or replaced it, so
/// it is not read. Carried through `anyhow` so [`check_claim`] can name it apart from a map that
/// merely fails to parse.
#[derive(Debug)]
pub struct UidMapUnsafe {
    pub path: std::path::PathBuf,
    pub reason: String,
}

impl std::fmt::Display for UidMapUnsafe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.path.display(), self.reason)
    }
}

impl std::error::Error for UidMapUnsafe {}

/// Open the map for reading only if no uid but the daemon's (or root, for the directory) can
/// write or replace it — the rule OpenSSH's StrictModes applies to `authorized_keys`, for the
/// same reason: the file says who a uid may be. The home directory is checked first, then the
/// file: owned by the daemon's effective uid, a regular file and not a symlink, no group or
/// other write bit. The file is checked on the open handle, so what is read is what was checked.
/// Directories above the home are not checked; where the home lives is the installer's to secure.
#[cfg(unix)]
fn open_uid_map_strict(home: &Path, path: &Path) -> Result<std::fs::File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    // SAFETY: geteuid(2) cannot fail and touches no memory.
    let euid = unsafe { libc::geteuid() };
    let refuse = |p: &Path, reason: String| -> anyhow::Error {
        UidMapUnsafe { path: p.to_path_buf(), reason }.into()
    };

    // The map sits directly in the home, so the home is the only directory between them.
    let dir = std::fs::metadata(home).with_context(|| format!("stat {}", home.display()))?;
    if !dir.is_dir() {
        return Err(refuse(home, "is not a directory".into()));
    }
    if dir.uid() != euid && dir.uid() != 0 {
        return Err(refuse(
            home,
            format!("is owned by uid {}, not the daemon's uid {euid} or root", dir.uid()),
        ));
    }
    if dir.mode() & 0o022 != 0 {
        return Err(refuse(
            home,
            format!("is group- or other-writable (mode {:04o})", dir.mode() & 0o7777),
        ));
    }

    let link = std::fs::symlink_metadata(path).with_context(|| format!("stat {}", path.display()))?;
    if link.file_type().is_symlink() {
        return Err(refuse(path, "is a symlink".into()));
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let meta = file.metadata().with_context(|| format!("stat {}", path.display()))?;
    if !meta.is_file() {
        return Err(refuse(path, "is not a regular file".into()));
    }
    if meta.uid() != euid {
        return Err(refuse(
            path,
            format!("is owned by uid {}, not the daemon's uid {euid}", meta.uid()),
        ));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(refuse(
            path,
            format!("is group- or other-writable (mode {:04o})", meta.mode() & 0o7777),
        ));
    }
    Ok(file)
}

/// Read fresh on every connect, so an operator edit takes effect without a restart. A map that
/// is present but unreadable, malformed, or (on unix) writable or replaceable by another uid
/// fails CLOSED: every socket caller other than the daemon's own uid is refused, with the reason
/// named.
pub fn load_uid_map(home: &Path) -> Result<BTreeMap<u32, String>> {
    let Some((path, file)) = read_uid_map_file(home)? else {
        return Ok(BTreeMap::new());
    };
    let mut out = BTreeMap::new();
    for (k, v) in file.uids {
        let uid: u32 = k
            .parse()
            .with_context(|| format!("{}: uid key {k:?} is not a number", path.display()))?;
        if v.is_empty() {
            anyhow::bail!("{}: uid {uid} maps to an empty member id", path.display());
        }
        out.insert(uid, v);
    }
    Ok(out)
}

#[cfg(unix)]
pub fn daemon_uid() -> u32 {
    // SAFETY: getuid(2) cannot fail and touches no memory.
    unsafe { libc::getuid() }
}

/// No unix listener exists off unix, so no `CallerCred` is ever present and this is never compared.
#[cfg(not(unix))]
pub fn daemon_uid() -> u32 {
    u32::MAX
}

/// The refusal for a session asked for over TCP on a daemon that accepts sessions only over its
/// unix socket (#1773 gap 3). Over TCP a caller is named only by the member it asserts.
pub fn tcp_session_refused(plugin_id: Option<&str>) -> ClaimCheck {
    ClaimCheck::Refused {
        code: "hestia.caller.tcp_refused",
        message: "this daemon hands out sessions only over its unix socket, where the kernel \
                  names the caller; over TCP any local process could claim any member. \
                  Connect through the socket (HESTIA_SOCKET, or the daemon's --unix path)"
            .to_string(),
        detail: json!({ "plugin_id": plugin_id, "transport": "tcp" }),
    }
}

/// The outcome of checking a connect claim against the caller's kernel uid.
#[derive(Debug, PartialEq, Eq)]
pub enum ClaimCheck {
    /// No `CallerCred`: the call came over TCP ([`Transport::Tcp`]). Nothing is proven beyond
    /// the assertion.
    Asserted,
    /// The uid is mapped to exactly this member.
    PeercredMapped { uid: u32 },
    /// The caller runs as the daemon's own uid and that uid is not mapped: proven uid, unnarrowed.
    PeercredDaemonUid { uid: u32 },
    Refused { code: &'static str, message: String, detail: Value },
}

impl ClaimCheck {
    pub fn caller_json(&self) -> Option<Value> {
        match self {
            ClaimCheck::Asserted => Some(json!({ "basis": "asserted" })),
            ClaimCheck::PeercredMapped { uid } => Some(json!({ "basis": "peercred", "uid": uid })),
            ClaimCheck::PeercredDaemonUid { uid } => {
                Some(json!({ "basis": "peercred:daemon-uid", "uid": uid }))
            }
            ClaimCheck::Refused { .. } => None,
        }
    }
}

/// How a session id was handed to a caller: the admitted outcomes of [`check_claim`], kept on
/// the session (#1773 gaps 1 and 2) so the chain can say it and later rows can carry it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Acquisition {
    /// Over TCP, or by an in-process caller: the member is named only by assertion.
    Asserted,
    /// Over the socket, by the uid the operator's map binds to this member.
    Peercred { uid: u32 },
    /// Over the socket, by the daemon's own unmapped uid: a proven uid, unnarrowed.
    PeercredDaemonUid { uid: u32 },
}

impl Acquisition {
    /// `None` for a refusal: nothing was handed out.
    pub fn of(check: &ClaimCheck) -> Option<Self> {
        match check {
            ClaimCheck::Asserted => Some(Self::Asserted),
            ClaimCheck::PeercredMapped { uid } => Some(Self::Peercred { uid: *uid }),
            ClaimCheck::PeercredDaemonUid { uid } => Some(Self::PeercredDaemonUid { uid: *uid }),
            ClaimCheck::Refused { .. } => None,
        }
    }

    /// The connect vocabulary, as [`ClaimCheck::caller_json`] spells it.
    pub fn basis(self) -> &'static str {
        match self {
            Self::Asserted => "asserted",
            Self::Peercred { .. } => "peercred",
            Self::PeercredDaemonUid { .. } => "peercred:daemon-uid",
        }
    }

    pub fn uid(self) -> Option<u32> {
        match self {
            Self::Asserted => None,
            Self::Peercred { uid } | Self::PeercredDaemonUid { uid } => Some(uid),
        }
    }

    /// `(caller_basis, caller_uid)` as a row written under the session carries them. A session
    /// with no peer credential keeps the value those rows have always had, `"token"` with a
    /// null uid: the session token was held, nothing is known about the uid. It is NOT renamed
    /// to `asserted`, so rows written before the socket existed and their readers stay valid.
    pub fn row_caller(self) -> (&'static str, Option<u32>) {
        match self {
            Self::Asserted => (ROW_BASIS_TOKEN, None),
            other => (other.basis(), other.uid()),
        }
    }

    fn encode(self) -> u64 {
        match self {
            Self::Asserted => 0,
            Self::Peercred { uid } => (1 << 32) | u64::from(uid),
            Self::PeercredDaemonUid { uid } => (2 << 32) | u64::from(uid),
        }
    }

    fn decode(bits: u64) -> Self {
        let uid = bits as u32;
        match bits >> 32 {
            1 => Self::Peercred { uid },
            2 => Self::PeercredDaemonUid { uid },
            _ => Self::Asserted,
        }
    }
}

/// `caller_basis` on a row written under a session that carries no peer credential.
pub const ROW_BASIS_TOKEN: &str = "token";

/// A session's acquisition, shared by the session and its lock-free directory entry so the
/// connect reuse arm can lower it without the state lock.
///
/// It is set at mint and afterwards can only FALL. A session id is a bearer value and the daemon
/// hands the same one out again on reuse, to the dry run, and to `hestia://session/own`; once it
/// has gone to a caller on another uid, or over TCP, a row saying `peercred` would claim more than
/// the daemon knows, so the session reads [`Acquisition::Asserted`] from then on. It never rises:
/// a socket caller reusing a TCP-minted session does not make the TCP caller that also holds it a
/// kernel-checked one.
///
/// THE SAME UID ON THE OTHER PEERCRED BASIS IS NOT A FALL TO `token`. The operator mapping the
/// daemon's uid to a member (or unmapping it) changes which peercred basis that uid's next connect
/// is admitted on, but every holder is still that one kernel uid. Lowering to `asserted` there
/// would cost every live session `token` rows during exactly the member-by-member move the map
/// exists for (nomad, #1774 review). So the session keeps the WEAKER of the two peercred bases for
/// that uid: minted `peercred:daemon-uid` stays so when handed to the mapped caller (no row
/// change, nothing lowered); minted `peercred` handed to the unmapped daemon uid falls to
/// `peercred:daemon-uid`, and that fall is a row like any other.
#[derive(Clone, Debug, Default)]
pub struct AcquisitionCell(std::sync::Arc<std::sync::atomic::AtomicU64>);

impl AcquisitionCell {
    pub fn new(acquired: Acquisition) -> Self {
        Self(std::sync::Arc::new(std::sync::atomic::AtomicU64::new(acquired.encode())))
    }

    pub fn get(&self) -> Acquisition {
        Acquisition::decode(self.0.load(std::sync::atomic::Ordering::Acquire))
    }

    /// The session id is being handed to a caller admitted as `to`. When this hand-out lowered
    /// the session, returns what it read before and what it reads now; `None` when nothing
    /// changed.
    pub fn hand_out(&self, to: Acquisition) -> Option<Lowered> {
        use std::sync::atomic::Ordering;
        let before = self
            .0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |bits| {
                let after = Acquisition::decode(bits).after_hand_out(to);
                (after.encode() != bits).then_some(after.encode())
            })
            .ok()
            .map(Acquisition::decode)?;
        Some(Lowered { from: before, to: before.after_hand_out(to) })
    }
}

/// A session's basis fell on a hand-out: `from` is what it read before, `to` what it reads now.
/// `to` is the SESSION's basis, not the caller's the id just went to; the row says both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lowered {
    pub from: Acquisition,
    pub to: Acquisition,
}

impl Acquisition {
    /// What a session acquired as `self` reads after its id is handed to a caller admitted as
    /// `to`. Only ever equal or lower; see [`AcquisitionCell`].
    fn after_hand_out(self, to: Acquisition) -> Acquisition {
        match (self, to) {
            (a, b) if a == b => a,
            (Self::PeercredDaemonUid { uid }, Self::Peercred { uid: u })
            | (Self::Peercred { uid }, Self::PeercredDaemonUid { uid: u })
                if uid == u =>
            {
                Self::PeercredDaemonUid { uid }
            }
            _ => Self::Asserted,
        }
    }
}

impl Transport {
    /// The listener's name on a chain row.
    pub fn label(self) -> &'static str {
        match self {
            Transport::Tcp => "tcp",
            Transport::Unix(_) => "unix",
        }
    }
}

/// One chain row for how a member's session was acquired. Reserved: `hestia_request_witness`
/// cannot forge it.
pub const ACQUIRED_EVENT: &str = "session_acquired";
/// One chain row for a refused acquisition. Reserved, for the same reason.
pub const ACQUISITION_REFUSED_EVENT: &str = "session_acquisition_refused";
pub const ACQUISITION_SCHEMA: &str = "hestia:session-acquisition:v1";
/// Most distinct refusals recorded in one daemon run. A refused claim names a member that need
/// not exist, so the names are caller-chosen and nothing else bounds how many there are.
pub const REFUSAL_ROWS_MAX: usize = 256;
/// Most distinct refusals recorded for one uid (TCP and markerless calls share the `None` uid) in
/// one daemon run. Without it, one local uid spraying junk claims spends [`REFUSAL_ROWS_MAX`] and
/// silences every later refusal, another uid's real `mismatch` included (nomad, #1774 review).
pub const REFUSAL_ROWS_PER_UID_MAX: usize = 64;
/// Bound on the claimed member id copied onto a refusal row, in chars.
pub const REFUSED_CLAIM_MAX: usize = 128;

/// Where a session id is handed out, as `via` on the rows.
pub mod via {
    pub const CONNECT: &str = "connect";
    pub const DRY_RUN: &str = "connect_dry_run";
    pub const SESSION_OWN: &str = "session_own";
}

/// Which acquisition rows this daemon run has already written.
///
/// WHY NOT A ROW PER CONNECT. The gate hook connects on every tool call; with a
/// `host_session_id` that is a reuse of one session, and a CLI call without one mints a fresh
/// session each time. A row per connect would be the `session_started` flood `tool_connect`
/// already declines to write. What an auditor needs is which members were handed sessions on
/// which basis, by which uid, over which listener — a small set — so each distinct
/// `(member, basis, uid, transport)` is recorded ONCE per daemon run, at its first hand-out.
/// Sessions are RAM-only and die with the daemon, so a new run records them again: the rows
/// also say that sessions were re-acquired after a restart. The members that can appear are
/// the ones a connect admitted, each of which is already durable state (the member registry).
#[derive(Default)]
pub struct AcquisitionRows {
    inner: std::sync::Mutex<AcquisitionRowsInner>,
}

#[derive(Default)]
struct AcquisitionRowsInner {
    acquired: std::collections::HashSet<(String, Acquisition, &'static str)>,
    refused: std::collections::HashSet<(Option<u32>, String, String)>,
    refused_per_uid: std::collections::HashMap<Option<u32>, usize>,
}

/// Which bound a refusal row spent, as `unrecorded_scope` on it: from then on, further refusals
/// from this uid (`Uid`) or from any uid (`Run`) go unrecorded this daemon run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefusalCap {
    Uid,
    Run,
}

impl RefusalCap {
    pub fn label(self) -> &'static str {
        match self {
            RefusalCap::Uid => "uid",
            RefusalCap::Run => "run",
        }
    }
}

impl AcquisitionRows {
    fn g(&self) -> std::sync::MutexGuard<'_, AcquisitionRowsInner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Claim the one row for this tuple. True exactly once per daemon run, unless
    /// [`Self::release_acquired`] gives it back.
    pub fn claim_acquired(&self, member: &str, acquired: Acquisition, transport: Transport) -> bool {
        self.g().acquired.insert((member.to_string(), acquired, transport.label()))
    }

    /// The row could not be written: let the next hand-out try again.
    pub fn release_acquired(&self, member: &str, acquired: Acquisition, transport: Transport) {
        self.g().acquired.remove(&(member.to_string(), acquired, transport.label()));
    }

    /// Claim the one row for this refusal. `None`: already recorded, or the run's
    /// [`REFUSAL_ROWS_MAX`] or this uid's [`REFUSAL_ROWS_PER_UID_MAX`] is spent. `Some(cap)`:
    /// write it, and `cap` is the bound this row takes the final slot of, if any, so the row
    /// itself can say which later refusals go unrecorded (the run's, when both fill at once).
    pub fn claim_refused(&self, uid: Option<u32>, code: &str, claimed: &str) -> Option<Option<RefusalCap>> {
        let mut g = self.g();
        let for_uid = g.refused_per_uid.get(&uid).copied().unwrap_or(0);
        if g.refused.len() >= REFUSAL_ROWS_MAX || for_uid >= REFUSAL_ROWS_PER_UID_MAX {
            return None;
        }
        if !g.refused.insert((uid, code.to_string(), claimed.to_string())) {
            return None;
        }
        g.refused_per_uid.insert(uid, for_uid + 1);
        Some(if g.refused.len() == REFUSAL_ROWS_MAX {
            Some(RefusalCap::Run)
        } else if for_uid + 1 == REFUSAL_ROWS_PER_UID_MAX {
            Some(RefusalCap::Uid)
        } else {
            None
        })
    }

    pub fn release_refused(&self, uid: Option<u32>, code: &str, claimed: &str) {
        let mut g = self.g();
        if g.refused.remove(&(uid, code.to_string(), claimed.to_string())) {
            if let Some(n) = g.refused_per_uid.get_mut(&uid) {
                *n = n.saturating_sub(1);
            }
        }
    }
}

/// The `event_data` of a [`ACQUIRED_EVENT`] row. The session id is a bearer value and is never
/// on it; `reused` says whether the caller was handed a session that already existed.
///
/// `basis`/`uid` are the CALLER's: how the one the id just went to was admitted. When this
/// hand-out took an existing session's basis down, `lowered_from` is what the session read before
/// and `lowered_to` what it reads from now on, which is what its later rows carry. They differ
/// from `basis`/`uid` whenever the caller is not the session's minter: a session minted
/// `peercred` and handed to a TCP caller writes `basis: "asserted"` with `lowered_to`
/// `asserted`, but one handed to a uid-1002 socket caller writes `basis: "peercred"`, `uid: 1002`
/// with `lowered_to` `asserted` — read the session from `lowered_to`, never from `basis`. Both
/// are null when nothing fell.
pub fn acquired_data(
    member: &str,
    acquired: Acquisition,
    transport: Transport,
    via: &str,
    reused: bool,
    lowered: Option<Lowered>,
) -> Value {
    let pair = |a: Acquisition| json!({ "basis": a.basis(), "uid": a.uid() });
    json!({
        "schema": ACQUISITION_SCHEMA,
        "plugin_id": member,
        "basis": acquired.basis(),
        "uid": acquired.uid(),
        "transport": transport.label(),
        "via": via,
        "reused": reused,
        "lowered_from": lowered.map(|l| pair(l.from)),
        "lowered_to": lowered.map(|l| pair(l.to)),
    })
}

/// The claimed member id as a refusal row carries it: cut to [`REFUSED_CLAIM_MAX`] chars.
pub fn refused_claim(plugin_id: &str) -> String {
    plugin_id.chars().take(REFUSED_CLAIM_MAX).collect()
}

/// The `event_data` of a [`ACQUISITION_REFUSED_EVENT`] row. `transport` is `None` for the
/// `hestia.caller.transport_unknown` refusal, which is the absence of one. `cap` is set on the
/// row that spent a bound: `further_refusals_unrecorded` then says later refusals go unrecorded,
/// and `unrecorded_scope` whose — this row's uid (`"uid"`) or every uid (`"run"`).
pub fn refused_data(
    code: &str,
    claimed: &str,
    uid: Option<u32>,
    transport: Option<Transport>,
    via: &str,
    cap: Option<RefusalCap>,
) -> Value {
    json!({
        "schema": ACQUISITION_SCHEMA,
        "code": code,
        // Null when the refused call named no member (`session/own` with no transport marker).
        "claimed_plugin_id": (!claimed.is_empty()).then_some(claimed),
        "uid": uid,
        "transport": transport.map(Transport::label),
        "via": via,
        "further_refusals_unrecorded": cap.is_some(),
        "unrecorded_scope": cap.map(RefusalCap::label),
    })
}

/// Decide whether `cred` may connect as `plugin_id`, given the operator's map and the daemon uid.
pub fn check_claim(
    cred: Option<CallerCred>,
    plugin_id: &str,
    map: &Result<BTreeMap<u32, String>>,
    daemon_uid: u32,
) -> ClaimCheck {
    let Some(cred) = cred else { return ClaimCheck::Asserted };
    let map = match map {
        Ok(m) => m,
        Err(e) if cred.uid == daemon_uid => {
            // The operator's own uid is never locked out by its own broken map file; it is the
            // uid that has to fix it. Still unnarrowed, still reported.
            tracing::warn!("caller uid map unreadable, daemon-uid caller admitted: {e:#}");
            return ClaimCheck::PeercredDaemonUid { uid: cred.uid };
        }
        Err(e) if e.downcast_ref::<UidMapUnsafe>().is_some() => {
            return ClaimCheck::Refused {
                code: "hestia.caller.uid_map_unsafe",
                message: format!(
                    "the caller uid map ({CALLER_UID_MAP_FILE}) says which member a uid may \
                     connect as, and a uid other than the daemon's could have written it, so it \
                     is not trusted and no socket caller other than the daemon's own uid can be \
                     identified: {e:#}"
                ),
                detail: json!({ "uid": cred.uid, "plugin_id": plugin_id }),
            }
        }
        Err(e) => {
            return ClaimCheck::Refused {
                code: "hestia.caller.uid_map_unreadable",
                message: format!(
                    "the caller uid map ({CALLER_UID_MAP_FILE}) cannot be read, so no socket \
                     caller other than the daemon's own uid can be identified: {e:#}"
                ),
                detail: json!({ "uid": cred.uid, "plugin_id": plugin_id }),
            }
        }
    };
    match map.get(&cred.uid) {
        Some(member) if member == plugin_id => ClaimCheck::PeercredMapped { uid: cred.uid },
        Some(member) => ClaimCheck::Refused {
            code: "hestia.caller.mismatch",
            message: format!(
                "uid {} may connect only as {member:?}, not {plugin_id:?} (kernel peer \
                 credential checked against {CALLER_UID_MAP_FILE})",
                cred.uid
            ),
            detail: json!({ "uid": cred.uid, "plugin_id": plugin_id, "mapped_member": member }),
        },
        None if cred.uid == daemon_uid => ClaimCheck::PeercredDaemonUid { uid: cred.uid },
        None => ClaimCheck::Refused {
            code: "hestia.caller.unmapped",
            message: format!(
                "uid {} is not in {CALLER_UID_MAP_FILE}; a socket caller at a uid other than the \
                 daemon's must be mapped to the one member it may connect as{}",
                cred.uid,
                // The start check below cannot see every case (a container's partial map, a
                // `/proc` it could not read), so the connect side names the symptom too (#1784).
                if cred.uid == OVERFLOW_UID {
                    ". 65534 is the kernel's overflow uid: the caller's real uid is probably not \
                     mapped in the daemon's user namespace (a sandboxed systemd user unit, #1784), \
                     and adding 65534 to the map would admit every such uid as one member"
                } else {
                    ""
                }
            ),
            detail: json!({ "uid": cred.uid, "plugin_id": plugin_id }),
        },
    }
}

/// What the kernel reports for a peer whose uid has no mapping in the reader's user namespace
/// (`/proc/sys/kernel/overflowuid`; 65534 unless an administrator changed it).
pub const OVERFLOW_UID: u32 = 65534;

/// Which peer uids this process can tell apart, as `/proc/self/uid_map` describes it.
/// `SO_PEERCRED` is translated into the READER's user namespace: a peer whose uid has no mapping
/// there reads as [`OVERFLOW_UID`], whatever it really is.
#[derive(Debug, PartialEq, Eq)]
pub enum UidNamespace {
    /// The initial namespace's map, `0 0 4294967295`: every uid reads as itself.
    Initial,
    /// A user namespace that maps uids besides the daemon's own and root (a container). Peers at
    /// the `mapped` uids (inclusive ranges, as seen from inside) are identified; any other reads
    /// as the overflow uid.
    Partial { mapped: Vec<(u32, u32)> },
    /// A user namespace that maps no uid but the daemon's own, and perhaps root. What a systemd
    /// USER manager builds for a unit with a sandbox option (`ProtectSystem=`, `ProtectHome=`,
    /// `PrivateTmp=`, ...): it has no privilege to build the mount namespace any other way, and
    /// `systemctl --user show` still says `PrivateUsers=no` (#1784, #1789).
    OwnUidOnly { mapped: Vec<(u32, u32)> },
    /// The text is not a uid map, or could not be read. Nothing is known.
    Unreadable { reason: String },
}

/// Classify the text of `/proc/self/uid_map` (lines of `<inside> <outside> <count>`) for a
/// process whose uid is `own_uid`. Pure, so every shape is testable without a namespace.
pub fn classify_uid_namespace(uid_map: &str, own_uid: u32) -> UidNamespace {
    let mut rows: Vec<(u32, u32, u64)> = Vec::new();
    for line in uid_map.lines().filter(|l| !l.trim().is_empty()) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let parsed = match fields.as_slice() {
            [inside, outside, count] => inside
                .parse::<u32>()
                .ok()
                .zip(outside.parse::<u32>().ok())
                .zip(count.parse::<u64>().ok())
                .map(|((i, o), c)| (i, o, c)),
            _ => None,
        };
        match parsed {
            Some((i, o, c)) if c > 0 => rows.push((i, o, c)),
            _ => return UidNamespace::Unreadable { reason: format!("not a uid_map line: {line:?}") },
        }
    }
    if rows == [(0, 0, u64::from(u32::MAX))] {
        return UidNamespace::Initial;
    }
    // Inclusive ranges of the uids as this process sees them. The kernel rejects overlapping
    // rows, so the counts add up to the number of mapped uids.
    let mapped: Vec<(u32, u32)> = rows
        .iter()
        .map(|&(i, _, c)| (i, (u64::from(i) + c - 1).min(u64::from(u32::MAX)) as u32))
        .collect();
    let covers = |uid: u32| mapped.iter().any(|&(lo, hi)| lo <= uid && uid <= hi);
    let total: u64 = mapped.iter().map(|&(lo, hi)| u64::from(hi - lo) + 1).sum();
    // Root does not count as a second caller: a map of root and the daemon's uid still cannot
    // tell any two members' accounts apart.
    let own_and_root = u64::from(covers(own_uid)) + u64::from(own_uid != 0 && covers(0));
    if total > own_and_root {
        UidNamespace::Partial { mapped }
    } else {
        UidNamespace::OwnUidOnly { mapped }
    }
}

fn ranges_text(mapped: &[(u32, u32)]) -> String {
    if mapped.is_empty() {
        return "none".into();
    }
    let parts: Vec<String> = mapped
        .iter()
        .map(|&(lo, hi)| if lo == hi { lo.to_string() } else { format!("{lo}-{hi}") })
        .collect();
    parts.join(", ")
}

/// Why `serve --unix` must not start in this namespace, or `None` when it may. `caller_uids` are
/// the uids the operator's map names, when it could be read.
///
/// - [`UidNamespace::OwnUidOnly`] always refuses, an empty caller map included: the map is read
///   fresh on every connect, so an empty one at start promises nothing about the next edit, and
///   a socket that starts here would look exactly like one a second uid can reach.
/// - [`UidNamespace::Partial`] refuses only when the map names a uid the namespace cannot show.
/// - [`UidNamespace::Unreadable`] does not refuse (the caller warns): no `/proc` is not evidence
///   of a namespace, and the connect-side refusal still names the overflow uid.
pub fn unix_socket_refusal(ns: &UidNamespace, own_uid: u32, caller_uids: &[u32]) -> Option<String> {
    const CAUSE_AND_FIX: &str = "The usual cause is a systemd USER unit with a sandbox option \
        (ProtectSystem=, ProtectHome=, PrivateTmp=, ReadWritePaths=, ...): a user manager can \
        build those only inside a user namespace, though `systemctl --user show` still reports \
        PrivateUsers=no.\n  \
        Fix: run hestia as a SYSTEM unit with User=<operator> (the same sandbox options work \
        there and peers keep their real uids), or drop the sandbox options from the user unit, \
        or start without --unix. See hestia #1789 / #1784.";
    match ns {
        UidNamespace::Initial | UidNamespace::Unreadable { .. } => None,
        UidNamespace::OwnUidOnly { mapped } => Some(format!(
            "refusing --unix: this process (uid {own_uid}) is in a user namespace that maps no \
             other caller uid (uids mapped in /proc/self/uid_map: {}).\n  \
             A peer credential is translated into the reader's namespace, so a socket caller at \
             ANY other uid would read as the overflow uid {OVERFLOW_UID} and be refused \
             hestia.caller.unmapped: no second uid could ever connect over this socket.\n  \
             {CAUSE_AND_FIX}",
            ranges_text(mapped)
        )),
        UidNamespace::Partial { mapped } => {
            let hidden: Vec<String> = caller_uids
                .iter()
                .filter(|&&u| !mapped.iter().any(|&(lo, hi)| lo <= u && u <= hi))
                .map(u32::to_string)
                .collect();
            if hidden.is_empty() {
                return None;
            }
            Some(format!(
                "refusing --unix: {CALLER_UID_MAP_FILE} names uid(s) {} but this process (uid \
                 {own_uid}) is in a user namespace that does not map them (uids mapped in \
                 /proc/self/uid_map: {}).\n  \
                 A peer credential is translated into the reader's namespace, so those callers \
                 would read as the overflow uid {OVERFLOW_UID} and be refused \
                 hestia.caller.unmapped.\n  \
                 {CAUSE_AND_FIX}",
                hidden.join(", "),
                ranges_text(mapped)
            ))
        }
    }
}

/// Run before `serve --unix` does anything else: fail the start when this process's user
/// namespace hides the uids the socket exists to tell apart ([`unix_socket_refusal`]). Without
/// it the daemon starts, the socket answers the daemon's own uid, and the first the operator
/// hears is a second uid's refused connect naming uid 65534 (#1789).
#[cfg(target_os = "linux")]
pub fn refuse_unix_where_peer_uids_are_hidden(home: &Path) -> Result<()> {
    let own_uid = daemon_uid();
    let ns = match std::fs::read_to_string("/proc/self/uid_map") {
        Ok(text) => classify_uid_namespace(&text, own_uid),
        Err(e) => UidNamespace::Unreadable { reason: format!("reading /proc/self/uid_map: {e}") },
    };
    // An unreadable or unsafe caller map is refused per connect, with its own reason; here it
    // only means there are no named uids to check against a partial map.
    let caller_uids: Vec<u32> =
        load_uid_map(home).map(|m| m.keys().copied().collect()).unwrap_or_default();
    if let Some(why) = unix_socket_refusal(&ns, own_uid, &caller_uids) {
        anyhow::bail!(why);
    }
    match &ns {
        UidNamespace::Unreadable { reason } => eprintln!(
            "WARNING: --unix: could not tell whether this process is in a user namespace \
             ({reason}). If it is, socket callers at other uids read as uid {OVERFLOW_UID} and \
             are refused hestia.caller.unmapped (hestia #1789)."
        ),
        UidNamespace::Partial { mapped } => eprintln!(
            "NOTE: --unix: this process is in a user namespace; only socket callers at uids {} \
             can be identified, any other reads as uid {OVERFLOW_UID}.",
            ranges_text(mapped)
        ),
        UidNamespace::Initial | UidNamespace::OwnUidOnly { .. } => {}
    }
    Ok(())
}

/// Only Linux has user namespaces; elsewhere a peer credential is the peer's uid.
#[cfg(not(target_os = "linux"))]
pub fn refuse_unix_where_peer_uids_are_hidden(_home: &Path) -> Result<()> {
    Ok(())
}

/// Bind the unix socket at `path`. A stale socket file is removed first; anything else at the
/// path is refused. The socket is created `0666` because the kernel, not the file mode, is what
/// identifies the caller (restrict the parent directory to restrict who may dial at all).
/// Separate from [`serve_bound_unix`] so the daemon learns of a bind or chmod failure before it
/// starts serving, not when the listener task is finally joined.
#[cfg(unix)]
pub fn bind_unix(path: &Path) -> Result<tokio::net::UnixListener> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};

    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_socket() {
            std::fs::remove_file(path)
                .with_context(|| format!("removing stale socket {}", path.display()))?;
        } else {
            anyhow::bail!("{} exists and is not a socket; refusing to replace it", path.display());
        }
    }
    let listener = tokio::net::UnixListener::bind(path)
        .with_context(|| format!("binding unix socket {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))
        .with_context(|| format!("chmod {}", path.display()))?;
    tracing::info!("Hestia MCP server listening on unix:{}", path.display());
    Ok(listener)
}

/// [`bind_unix`] then [`serve_bound_unix`].
#[cfg(unix)]
pub async fn serve_unix(
    app: axum::Router,
    path: std::path::PathBuf,
    shutdown: tokio_util::sync::CancellationToken,
) -> Result<()> {
    let listener = bind_unix(&path)?;
    serve_bound_unix(app, listener, path, shutdown).await
}

/// Serve `app` on a bound unix socket, stamping each connection's peer credential onto every
/// request it carries (as [`Transport::Unix`]). The socket file at `path` is removed on shutdown.
#[cfg(unix)]
pub async fn serve_bound_unix(
    app: axum::Router,
    listener: tokio::net::UnixListener,
    path: std::path::PathBuf,
    shutdown: tokio_util::sync::CancellationToken,
) -> Result<()> {
    use hyper::server::conn::http1::Builder;
    use hyper_util::rt::TokioIo;
    use tower::ServiceExt;

    loop {
        let (stream, _) = tokio::select! {
            _ = shutdown.cancelled() => break,
            r = listener.accept() => match r {
                Ok(s) => s,
                Err(e) => { tracing::warn!("unix accept failed: {e}"); continue; }
            },
        };
        // No credential, no connection: a caller the kernel cannot name is not served here.
        let cred = match stream.peer_cred() {
            Ok(c) => CallerCred { uid: c.uid(), gid: c.gid(), pid: c.pid() },
            Err(e) => {
                tracing::warn!("unix peer credential unavailable, dropping connection: {e}");
                continue;
            }
        };
        let app = app.clone();
        tokio::spawn(async move {
            let svc = hyper::service::service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
                req.extensions_mut().insert(Transport::Unix(cred));
                app.clone().oneshot(req.map(axum::body::Body::new))
            });
            if let Err(e) = Builder::new()
                .serve_connection(TokioIo::new(stream), svc)
                .await
            {
                tracing::debug!("unix connection ended: {e}");
            }
        });
    }
    let _ = std::fs::remove_file(&path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cred(uid: u32) -> Option<CallerCred> {
        Some(CallerCred { uid, gid: uid, pid: None })
    }
    fn map(pairs: &[(u32, &str)]) -> Result<BTreeMap<u32, String>> {
        Ok(pairs.iter().map(|(u, m)| (*u, m.to_string())).collect())
    }

    #[test]
    fn tcp_caller_is_asserted_only() {
        assert_eq!(check_claim(None, "x", &map(&[]), 1000), ClaimCheck::Asserted);
    }

    #[test]
    fn mapped_uid_connects_only_as_its_member() {
        let m = map(&[(1001, "legion-being")]);
        assert_eq!(
            check_claim(cred(1001), "legion-being", &m, 1000),
            ClaimCheck::PeercredMapped { uid: 1001 }
        );
        match check_claim(cred(1001), "claude-code", &m, 1000) {
            ClaimCheck::Refused { code, .. } => assert_eq!(code, "hestia.caller.mismatch"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn unmapped_foreign_uid_is_refused_daemon_uid_is_unnarrowed() {
        let m = map(&[]);
        match check_claim(cred(1002), "anyone", &m, 1000) {
            ClaimCheck::Refused { code, .. } => assert_eq!(code, "hestia.caller.unmapped"),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            check_claim(cred(1000), "anyone", &m, 1000),
            ClaimCheck::PeercredDaemonUid { uid: 1000 }
        );
    }

    #[test]
    fn a_mapped_daemon_uid_is_narrowed_like_any_other() {
        let m = map(&[(1000, "claude-code")]);
        match check_claim(cred(1000), "legion-being", &m, 1000) {
            ClaimCheck::Refused { code, .. } => assert_eq!(code, "hestia.caller.mismatch"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn broken_map_fails_closed_except_for_the_operator_uid() {
        let m: Result<BTreeMap<u32, String>> = Err(anyhow::anyhow!("bad json"));
        match check_claim(cred(1002), "x", &m, 1000) {
            ClaimCheck::Refused { code, .. } => assert_eq!(code, "hestia.caller.uid_map_unreadable"),
            other => panic!("{other:?}"),
        }
        assert_eq!(check_claim(cred(1000), "x", &m, 1000), ClaimCheck::PeercredDaemonUid { uid: 1000 });
    }

    /// The initial namespace: every uid reads as itself, nothing to refuse.
    #[test]
    fn the_initial_namespace_identifies_every_uid() {
        let ns = classify_uid_namespace("         0          0 4294967295\n", 1000);
        assert_eq!(ns, UidNamespace::Initial);
        assert_eq!(unix_socket_refusal(&ns, 1000, &[3000]), None);
    }

    /// What a sandboxed systemd user unit reads (#1789): only the unit's own uid is mapped, so
    /// the start is refused, and the refusal says what was found, what a caller would read as,
    /// the usual cause and the fix.
    #[test]
    fn a_map_of_only_the_daemon_uid_refuses_the_socket() {
        let ns = classify_uid_namespace("      1000       1000          1\n", 1000);
        assert_eq!(ns, UidNamespace::OwnUidOnly { mapped: vec![(1000, 1000)] });
        let why = unix_socket_refusal(&ns, 1000, &[3000]).expect("refused");
        for needle in [
            "uid 1000",
            "uids mapped in /proc/self/uid_map: 1000)",
            "overflow uid 65534",
            "hestia.caller.unmapped",
            "systemd USER unit",
            "SYSTEM unit with User=",
            "#1789",
        ] {
            assert!(why.contains(needle), "missing {needle:?} in: {why}");
        }
        // An empty caller map changes nothing: it is read per connect, and may gain a uid later.
        assert!(unix_socket_refusal(&ns, 1000, &[]).is_some());
    }

    /// Root beside the daemon's uid is still no second member's account.
    #[test]
    fn a_map_of_root_and_the_daemon_uid_refuses_the_socket() {
        for text in ["0 0 1\n1000 1000 1\n", "1000 1000 1\n0 0 1\n"] {
            let ns = classify_uid_namespace(text, 1000);
            assert!(matches!(ns, UidNamespace::OwnUidOnly { .. }), "{text:?}: {ns:?}");
            assert!(unix_socket_refusal(&ns, 1000, &[]).is_some());
        }
        // A daemon that is root in a one-uid namespace (`unshare -r`) is the same case.
        let ns = classify_uid_namespace("0 1000 1\n", 0);
        assert_eq!(ns, UidNamespace::OwnUidOnly { mapped: vec![(0, 0)] });
        // So is a namespace whose map has not been written: nothing is mapped at all.
        let ns = classify_uid_namespace("", 65534);
        assert_eq!(ns, UidNamespace::OwnUidOnly { mapped: vec![] });
        assert!(unix_socket_refusal(&ns, 65534, &[]).expect("refused").contains("mapped in /proc/self/uid_map: none"));
    }

    /// A container's map shows other uids. The socket starts, unless the caller map names a uid
    /// the namespace cannot show: that one entry could never match.
    #[test]
    fn a_multi_line_map_refuses_only_for_caller_uids_it_hides() {
        let ns = classify_uid_namespace("0 100000 1000\n1000 1000 1\n1001 101001 64535\n", 1000);
        assert_eq!(ns, UidNamespace::Partial { mapped: vec![(0, 999), (1000, 1000), (1001, 65535)] });
        assert_eq!(unix_socket_refusal(&ns, 1000, &[]), None);
        assert_eq!(unix_socket_refusal(&ns, 1000, &[3000, 65535]), None);
        let why = unix_socket_refusal(&ns, 1000, &[3000, 70000]).expect("refused");
        assert!(why.contains("names uid(s) 70000 "), "{why}");
        assert!(why.contains("0-999, 1000, 1001-65535"), "{why}");

        // One line, but not the initial map: a rootless container's `0 100000 65536`.
        let ns = classify_uid_namespace("0 100000 65536\n", 1000);
        assert_eq!(ns, UidNamespace::Partial { mapped: vec![(0, 65535)] });
        // A full-width row that is not the identity map is still not the initial namespace, and
        // a count that runs past the last uid does not overflow.
        let ns = classify_uid_namespace("2 2 4294967295\n", 1000);
        assert_eq!(ns, UidNamespace::Partial { mapped: vec![(2, u32::MAX)] });
    }

    /// Text that is not a uid map decides nothing, and so refuses nothing: the start warns.
    #[test]
    fn an_unreadable_map_does_not_refuse() {
        for text in ["0 0\n", "a b c\n", "0 0 1 9\n", "0 0 0\n", "-1 0 1\n", "0 0 1\n\u{0}\n"] {
            let ns = classify_uid_namespace(text, 1000);
            assert!(matches!(ns, UidNamespace::Unreadable { .. }), "{text:?}: {ns:?}");
            assert_eq!(unix_socket_refusal(&ns, 1000, &[3000]), None);
        }
        let ns = UidNamespace::Unreadable { reason: "reading /proc/self/uid_map: denied".into() };
        assert_eq!(unix_socket_refusal(&ns, 1000, &[3000]), None);
    }

    /// The connect side names the overflow uid too, for the cases the start check cannot see.
    #[test]
    fn an_unmapped_overflow_uid_says_what_it_probably_is() {
        let message = |uid| match check_claim(cred(uid), "legion-being", &map(&[(3000, "legion-being")]), 1000) {
            ClaimCheck::Refused { code: "hestia.caller.unmapped", message, .. } => message,
            other => panic!("{other:?}"),
        };
        assert!(message(OVERFLOW_UID).contains("overflow uid"), "{}", message(OVERFLOW_UID));
        assert!(!message(1002).contains("overflow uid"), "{}", message(1002));
    }

    /// The real file, on the machine running the test: whatever it holds, it parses. (Where
    /// there is no `/proc` there is nothing to parse.)
    #[cfg(target_os = "linux")]
    #[test]
    fn this_process_uid_map_parses() {
        let Ok(text) = std::fs::read_to_string("/proc/self/uid_map") else { return };
        let ns = classify_uid_namespace(&text, daemon_uid());
        assert!(!matches!(ns, UidNamespace::Unreadable { .. }), "{text:?}: {ns:?}");
    }

    /// The listener stamps the kernel's uid on the request: a raw HTTP/1.1 GET over the socket
    /// reaches a handler that reads [`Transport`], and the uid it reads is this process's.
    #[cfg(unix)]
    #[tokio::test]
    async fn unix_listener_stamps_the_peer_uid_on_each_request() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = std::env::temp_dir().join(format!("hestia-sock-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("h.sock");
        let app = axum::Router::new().route(
            "/who",
            axum::routing::get(|axum::Extension(t): axum::Extension<Transport>| async move {
                match t {
                    Transport::Unix(c) => c.uid.to_string(),
                    Transport::Tcp => "tcp".to_string(),
                }
            }),
        );
        let stop = tokio_util::sync::CancellationToken::new();
        let task = tokio::spawn(serve_unix(app, sock.clone(), stop.clone()));
        let mut stream = None;
        for _ in 0..100 {
            if let Ok(s) = tokio::net::UnixStream::connect(&sock).await {
                stream = Some(s);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let mut s = stream.expect("socket never came up");
        s.write_all(b"GET /who HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").await.unwrap();
        let mut buf = String::new();
        s.read_to_string(&mut buf).await.unwrap();
        assert!(buf.starts_with("HTTP/1.1 200"), "{buf}");
        assert!(buf.ends_with(&daemon_uid().to_string()), "{buf}");
        stop.cancel();
        task.await.unwrap().unwrap();
        assert!(!sock.exists(), "socket file removed on shutdown");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unix_listener_refuses_to_replace_a_non_socket() {
        let dir = std::env::temp_dir().join(format!("hestia-sock-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("not-a-socket");
        std::fs::write(&path, b"keep me").unwrap();
        let err = serve_unix(axum::Router::new(), path.clone(), Default::default()).await.unwrap_err();
        assert!(format!("{err:#}").contains("not a socket"), "{err:#}");
        assert_eq!(std::fs::read(&path).unwrap(), b"keep me");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Where a test MCP client dials: a fresh connection per request, as the session id (not the
    /// connection) is what carries an MCP session.
    #[cfg(unix)]
    enum Dial {
        Unix(std::path::PathBuf),
        Tcp(std::net::SocketAddr),
    }

    #[cfg(unix)]
    impl Dial {
        /// One JSON-RPC POST to `/mcp`. Returns the response head and its JSON body, if it has one.
        async fn post(&self, session: Option<&str>, body: &Value) -> (String, Option<Value>) {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let body = body.to_string();
            let sid = session.map(|s| format!("mcp-session-id: {s}\r\n")).unwrap_or_default();
            let req = format!(
                "POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
                 Accept: application/json, text/event-stream\r\n{sid}Content-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
            let mut raw = String::new();
            match self {
                Dial::Unix(path) => {
                    let mut s = tokio::net::UnixStream::connect(path).await.unwrap();
                    s.write_all(req.as_bytes()).await.unwrap();
                    s.read_to_string(&mut raw).await.unwrap();
                }
                Dial::Tcp(addr) => {
                    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
                    s.write_all(req.as_bytes()).await.unwrap();
                    s.read_to_string(&mut raw).await.unwrap();
                }
            }
            let (head, rest) = raw.split_once("\r\n\r\n").unwrap_or_else(|| panic!("no head: {raw}"));
            assert!(head.starts_with("HTTP/1.1 2"), "{raw}");
            let json = rest
                .find('{')
                .zip(rest.rfind('}'))
                .map(|(a, b)| serde_json::from_str(&rest[a..=b]).unwrap_or_else(|e| panic!("{e}: {raw}")));
            (head.to_string(), json)
        }

        /// A real MCP exchange: initialize, initialized, then one request. Returns its `result`.
        async fn mcp(&self, method: &str, params: Value) -> Value {
            let (head, init) = self
                .post(
                    None,
                    &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                        "protocolVersion": "2024-11-05", "capabilities": {},
                        "clientInfo": {"name": "peer-cred-test", "version": "0"}}}),
                )
                .await;
            assert!(init.is_some_and(|v| v.get("result").is_some()), "initialize failed: {head}");
            let session = head
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("mcp-session-id").then(|| v.trim().to_string())
                })
                .unwrap_or_else(|| panic!("no mcp-session-id: {head}"));
            self.post(Some(&session), &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
                .await;
            let (_, reply) = self
                .post(
                    Some(&session),
                    &json!({"jsonrpc": "2.0", "id": 2, "method": method, "params": params}),
                )
                .await;
            let reply = reply.unwrap_or_else(|| panic!("{method} returned no body"));
            assert!(reply.get("result").is_some(), "{method}: {reply}");
            reply["result"].clone()
        }

        /// `tools/call`; returns the tool's structured reply.
        async fn tool(&self, name: &str, arguments: Value) -> Value {
            self.mcp("tools/call", json!({"name": name, "arguments": arguments})).await
                ["structuredContent"]
                .clone()
        }

        /// `hestia_connect` as `plugin_id`, with no host session id.
        async fn mcp_connect(&self, plugin_id: &str) -> Value {
            self.tool("hestia_connect", json!({"plugin_id": plugin_id, "host_agent": "peer-cred-test"}))
                .await
        }

        /// `hestia_connect` (or its dry run) as `plugin_id` under a host session id, the reuse key.
        async fn connect_keyed(&self, tool: &str, plugin_id: &str, host_session_id: &str) -> Value {
            self.tool(
                tool,
                json!({"plugin_id": plugin_id, "host_agent": "peer-cred-test",
                       "host_session_id": host_session_id}),
            )
            .await
        }

        /// `resources/read`; returns the resource's JSON body.
        async fn read(&self, uri: &str) -> Value {
            let out = self.mcp("resources/read", json!({"uri": uri})).await;
            let text = out["contents"][0]["text"].as_str().unwrap_or_else(|| panic!("{out}"));
            serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}"))
        }
    }

    /// A daemon state in a fresh `0700` home.
    #[cfg(unix)]
    fn mcp_state() -> (tempfile::TempDir, crate::server::SharedState) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        // A temp dir takes its mode from the umask; the uid map is refused in a writable home.
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let vault = crate::vault::Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        let state = crate::server::build_state(vault, dir.path(), "p").unwrap();
        (dir, state)
    }

    /// [`mcp_state`] and the `/mcp` app the daemon mounts over it.
    #[cfg(unix)]
    fn mcp_app() -> (tempfile::TempDir, axum::Router) {
        let (dir, state) = mcp_state();
        let app = axum::Router::new().nest_service("/mcp", super::super::http::mcp_service(state));
        (dir, app)
    }

    /// The map that lets this process's uid connect as `member` only.
    #[cfg(unix)]
    fn map_this_uid_to(home: &Path, member: &str) {
        write_map(home, &format!(r#"{{"uids":{{"{}":"{member}"}}}}"#, daemon_uid()), 0o600);
    }

    /// Serve `app` on a socket inside `dir` and wait until it accepts.
    #[cfg(unix)]
    async fn serve_on_socket(
        app: axum::Router,
        dir: &Path,
    ) -> (Dial, tokio_util::sync::CancellationToken, tokio::task::JoinHandle<Result<()>>) {
        let sock = dir.join("h.sock");
        let stop = tokio_util::sync::CancellationToken::new();
        let task = tokio::spawn(serve_unix(app, sock.clone(), stop.clone()));
        for _ in 0..100 {
            if tokio::net::UnixStream::connect(&sock).await.is_ok() {
                return (Dial::Unix(sock), stop, task);
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("socket never came up");
    }

    /// The whole link, end to end: the uid the kernel reports for a socket connection reaches the
    /// `hestia_connect` handler through hyper, axum and rmcp, and the reply says so.
    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_connect_over_the_unix_socket_is_peercred() {
        let (dir, app) = mcp_app();
        let (dial, stop, task) = serve_on_socket(app, dir.path()).await;
        let out = dial.mcp_connect("member-a").await;
        assert_eq!(out["caller"]["basis"], "peercred:daemon-uid", "{out}");
        assert_eq!(out["caller"]["uid"], daemon_uid(), "{out}");
        assert!(out["sessionId"].is_string(), "{out}");

        // The operator's map is read on the same path: once this uid is mapped to one member,
        // the socket refuses it as any other.
        map_this_uid_to(dir.path(), "member-a");
        let out = dial.mcp_connect("member-a").await;
        assert_eq!(out["caller"]["basis"], "peercred", "{out}");
        let out = dial.mcp_connect("member-b").await;
        assert_eq!(out["_hestia_error"]["code"], "hestia.caller.mismatch", "{out}");
        assert!(out.get("sessionId").is_none(), "{out}");
        stop.cancel();
        task.await.unwrap().unwrap();
    }

    /// Serve `app` on a loopback TCP port, as given: the caller decides whether it is marked.
    #[cfg(unix)]
    async fn serve_on_tcp(app: axum::Router) -> Dial {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Dial::Tcp(addr)
    }

    /// The TCP listener's marker makes the same journey, and TCP keeps its meaning: asserted.
    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_connect_over_marked_tcp_is_asserted() {
        let (_dir, app) = mcp_app();
        let dial = serve_on_tcp(mark_tcp(app)).await;
        let out = dial.mcp_connect("member-a").await;
        assert_eq!(out["caller"], json!({ "basis": "asserted" }), "{out}");
        assert!(out["sessionId"].is_string(), "{out}");
    }

    /// A listener that stamps nothing stands in for a marker lost on the way to the handler:
    /// the connect is refused by name and no session is minted.
    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_connect_with_no_transport_marker_is_refused() {
        let (_dir, app) = mcp_app();
        let dial = serve_on_tcp(app).await;
        let out = dial.mcp_connect("member-a").await;
        assert_eq!(out["_hestia_error"]["code"], "hestia.caller.transport_unknown", "{out}");
        assert!(out.get("sessionId").is_none(), "{out}");
    }

    /// `mark_tcp` on the app the socket serves does not turn a socket caller into a TCP one.
    #[cfg(unix)]
    #[tokio::test]
    async fn mark_tcp_does_not_overwrite_a_socket_credential() {
        let (dir, app) = mcp_app();
        let (dial, stop, task) = serve_on_socket(mark_tcp(app), dir.path()).await;
        let out = dial.mcp_connect("member-a").await;
        assert_eq!(out["caller"]["basis"], "peercred:daemon-uid", "{out}");
        stop.cancel();
        task.await.unwrap().unwrap();
    }

    /// The dry run returns an existing session's real id, so over the socket it takes the
    /// decision connect takes: a uid mapped to one member cannot lift another member's session
    /// through it, while the daemon uid, an admitted uid and TCP get what they got before.
    #[cfg(unix)]
    #[tokio::test]
    async fn dry_run_over_the_unix_socket_takes_the_connect_decision() {
        const DRY: &str = "hestia_connect_dry_run";
        let (dir, app) = mcp_app();
        let (sock, stop, task) = serve_on_socket(app.clone(), dir.path()).await;
        let tcp = serve_on_tcp(mark_tcp(app.clone())).await;
        let unmarked = serve_on_tcp(app).await;

        let b = tcp.connect_keyed("hestia_connect", "member-b", "hs-b").await;
        let sid_b = b["sessionId"].as_str().unwrap_or_else(|| panic!("{b}")).to_string();

        // No map: this uid is the daemon's, unnarrowed, and the dry run answers as it always did.
        let out = sock.connect_keyed(DRY, "member-b", "hs-b").await;
        assert_eq!(out["sessionId"], sid_b.as_str(), "{out}");
        assert_eq!(out["dryRun"], true, "{out}");
        let out = tcp.connect_keyed(DRY, "member-b", "hs-b").await;
        assert_eq!(out["sessionId"], sid_b.as_str(), "{out}");

        // Mapped to member-a: connect as member-b is refused, and so is the dry run for it.
        map_this_uid_to(dir.path(), "member-a");
        let out = sock.connect_keyed("hestia_connect", "member-b", "hs-b").await;
        assert_eq!(out["_hestia_error"]["code"], "hestia.caller.mismatch", "{out}");
        let out = sock.connect_keyed(DRY, "member-b", "hs-b").await;
        assert_eq!(out["_hestia_error"]["code"], "hestia.caller.mismatch", "{out}");
        assert!(!out.to_string().contains(&sid_b), "the refusal must not carry the session: {out}");

        // Its own member's session it may still look up.
        let a = sock.connect_keyed("hestia_connect", "member-a", "hs-a").await;
        assert_eq!(a["caller"]["basis"], "peercred", "{a}");
        let out = sock.connect_keyed(DRY, "member-a", "hs-a").await;
        assert_eq!(out["sessionId"], a["sessionId"], "{out}");

        // TCP is unchanged by the map; a listener that stamps nothing is refused.
        let out = tcp.connect_keyed(DRY, "member-b", "hs-b").await;
        assert_eq!(out["sessionId"], sid_b.as_str(), "{out}");
        let out = unmarked.connect_keyed(DRY, "member-b", "hs-b").await;
        assert_eq!(out["_hestia_error"]["code"], "hestia.caller.transport_unknown", "{out}");
        assert!(!out.to_string().contains(&sid_b), "{out}");

        stop.cancel();
        task.await.unwrap().unwrap();
    }

    /// A uid other than this process's cannot be had in a test, so its credential is constructed
    /// and handed to the dry run where the dispatch would hand it: unmapped it is refused, mapped
    /// to another member it is refused, mapped to this member it gets the session.
    #[cfg(unix)]
    #[tokio::test]
    async fn dry_run_refuses_a_foreign_uid_that_connect_would_refuse() {
        use super::super::handler::{tool_connect, tool_connect_dry_run_as};
        let (dir, state) = mcp_state();
        let args = json!({"plugin_id": "member-b", "host_agent": "t", "host_session_id": "hs-b"});
        let sid_b = tool_connect(&state, &args).await.unwrap()["sessionId"].as_str().unwrap().to_string();
        let foreign = daemon_uid() + 1;
        let as_foreign = Some(Transport::Unix(CallerCred { uid: foreign, gid: foreign, pid: None }));

        let out = tool_connect_dry_run_as(&state, &args, as_foreign).await.unwrap();
        assert_eq!(out["_hestia_error"]["code"], "hestia.caller.unmapped", "{out}");
        assert!(!out.to_string().contains(&sid_b), "{out}");

        write_map(dir.path(), &format!(r#"{{"uids":{{"{foreign}":"member-a"}}}}"#), 0o600);
        let out = tool_connect_dry_run_as(&state, &args, as_foreign).await.unwrap();
        assert_eq!(out["_hestia_error"]["code"], "hestia.caller.mismatch", "{out}");
        assert!(!out.to_string().contains(&sid_b), "{out}");

        write_map(dir.path(), &format!(r#"{{"uids":{{"{foreign}":"member-b"}}}}"#), 0o600);
        let out = tool_connect_dry_run_as(&state, &args, as_foreign).await.unwrap();
        assert_eq!(out["sessionId"], sid_b.as_str(), "{out}");

        let out = tool_connect_dry_run_as(&state, &args, None).await.unwrap();
        assert_eq!(out["_hestia_error"]["code"], "hestia.caller.transport_unknown", "{out}");
    }

    /// `hestia://session/own` with no session id named hands over the only connected session.
    /// Over the socket that is given only to a uid that could have connected as its member.
    #[cfg(unix)]
    #[tokio::test]
    async fn session_own_over_the_unix_socket_takes_the_connect_decision() {
        const OWN: &str = "hestia://session/own";
        let (dir, app) = mcp_app();
        let (sock, stop, task) = serve_on_socket(app.clone(), dir.path()).await;
        let tcp = serve_on_tcp(mark_tcp(app.clone())).await;
        let unmarked = serve_on_tcp(app).await;

        let b = tcp.mcp_connect("member-b").await;
        let sid_b = b["sessionId"].as_str().unwrap_or_else(|| panic!("{b}")).to_string();

        // The daemon uid, unmapped, and TCP read it as before.
        assert_eq!(sock.read(OWN).await["session_id"], sid_b.as_str());
        assert_eq!(tcp.read(OWN).await["session_id"], sid_b.as_str());

        map_this_uid_to(dir.path(), "member-a");
        let out = sock.read(OWN).await;
        assert_eq!(out["_hestia_error"]["code"], "hestia.caller.mismatch", "{out}");
        assert!(!out.to_string().contains(&sid_b), "{out}");
        // Naming the session id is presenting it: a caller that already holds it reads it back.
        let out = sock.read(&format!("{OWN}?session_id={sid_b}")).await;
        assert_eq!(out["session_id"], sid_b.as_str(), "{out}");

        map_this_uid_to(dir.path(), "member-b");
        assert_eq!(sock.read(OWN).await["session_id"], sid_b.as_str());

        let out = unmarked.read(OWN).await;
        assert_eq!(out["_hestia_error"]["code"], "hestia.caller.transport_unknown", "{out}");
        assert!(!out.to_string().contains(&sid_b), "{out}");

        stop.cancel();
        task.await.unwrap().unwrap();
    }

    #[test]
    fn a_session_acquisition_only_falls_and_falls_to_asserted() {
        let mapped = Acquisition::Peercred { uid: 1001 };
        let daemon = Acquisition::PeercredDaemonUid { uid: 1000 };
        for a in [Acquisition::Asserted, mapped, daemon, Acquisition::Peercred { uid: u32::MAX }] {
            assert_eq!(AcquisitionCell::new(a).get(), a, "the cell holds what it was minted with");
        }
        assert_eq!(AcquisitionCell::default().get(), Acquisition::Asserted);

        // The same caller again changes nothing.
        let cell = AcquisitionCell::new(mapped);
        assert_eq!(cell.hand_out(mapped), None);
        assert_eq!(cell.get(), mapped);
        // Any other caller — TCP, the daemon uid, another mapped uid — takes it to asserted,
        // and the fall is reported once.
        for other in [Acquisition::Asserted, daemon, Acquisition::Peercred { uid: 1002 }] {
            let cell = AcquisitionCell::new(mapped);
            let fell = Lowered { from: mapped, to: Acquisition::Asserted };
            assert_eq!(cell.hand_out(other), Some(fell), "{other:?}");
            assert_eq!(cell.get(), Acquisition::Asserted);
            assert_eq!(cell.hand_out(other), None);
            // It never rises, not even for the caller it was minted for.
            assert_eq!(cell.hand_out(mapped), None);
            assert_eq!(cell.get(), Acquisition::Asserted);
        }
        // The same uid on the other peercred basis (the operator mapped or unmapped the daemon
        // uid) keeps the weaker peercred basis, never `asserted`.
        let daemon_mapped = Acquisition::Peercred { uid: 1000 };
        let cell = AcquisitionCell::new(daemon);
        assert_eq!(cell.hand_out(daemon_mapped), None, "minted daemon-uid stays daemon-uid");
        assert_eq!(cell.get(), daemon);
        let cell = AcquisitionCell::new(daemon_mapped);
        assert_eq!(cell.hand_out(daemon), Some(Lowered { from: daemon_mapped, to: daemon }));
        assert_eq!(cell.get(), daemon);
        assert_eq!(cell.hand_out(daemon_mapped), None, "and does not rise back");
        assert_eq!(cell.hand_out(Acquisition::Asserted), Some(Lowered { from: daemon, to: Acquisition::Asserted }));
        // A clone is the same cell: the session and its directory entry cannot disagree.
        let cell = AcquisitionCell::new(daemon);
        let shared = cell.clone();
        cell.hand_out(Acquisition::Asserted);
        assert_eq!(shared.get(), Acquisition::Asserted);
    }

    #[test]
    fn a_row_says_token_for_a_session_with_no_peer_credential() {
        assert_eq!(Acquisition::Asserted.row_caller(), ("token", None));
        assert_eq!(Acquisition::Peercred { uid: 1001 }.row_caller(), ("peercred", Some(1001)));
        assert_eq!(
            Acquisition::PeercredDaemonUid { uid: 1000 }.row_caller(),
            ("peercred:daemon-uid", Some(1000))
        );
        // The connect vocabulary is the one `caller_json` already speaks.
        for check in [
            ClaimCheck::Asserted,
            ClaimCheck::PeercredMapped { uid: 7 },
            ClaimCheck::PeercredDaemonUid { uid: 8 },
        ] {
            let a = Acquisition::of(&check).unwrap();
            let caller = check.caller_json().unwrap();
            assert_eq!(caller["basis"], a.basis());
            assert_eq!(caller.get("uid").cloned().unwrap_or(Value::Null), json!(a.uid()));
        }
        let refused = ClaimCheck::Refused { code: "x", message: String::new(), detail: json!({}) };
        assert_eq!(Acquisition::of(&refused), None);
    }

    #[test]
    fn each_acquisition_tuple_claims_its_row_once_and_refusals_stop_at_the_cap() {
        let rows = AcquisitionRows::default();
        let unix = Transport::Unix(CallerCred { uid: 1001, gid: 1001, pid: None });
        let mapped = Acquisition::Peercred { uid: 1001 };
        assert!(rows.claim_acquired("a", mapped, unix));
        assert!(!rows.claim_acquired("a", mapped, unix));
        // Each of member, basis, uid and transport makes a different tuple.
        assert!(rows.claim_acquired("b", mapped, unix));
        assert!(rows.claim_acquired("a", Acquisition::Peercred { uid: 1002 }, unix));
        assert!(rows.claim_acquired("a", Acquisition::PeercredDaemonUid { uid: 1001 }, unix));
        assert!(rows.claim_acquired("a", Acquisition::Asserted, Transport::Tcp));
        // A released tuple (its row could not be written) is claimable again.
        rows.release_acquired("a", mapped, unix);
        assert!(rows.claim_acquired("a", mapped, unix));

        const UNMAPPED: &str = "hestia.caller.unmapped";
        assert_eq!(rows.claim_refused(Some(1002), UNMAPPED, "x"), Some(None));
        assert_eq!(rows.claim_refused(Some(1002), UNMAPPED, "x"), None);
        // One uid spraying claims spends ITS cap, and the row that does says so...
        for i in 1..REFUSAL_ROWS_PER_UID_MAX {
            let cap = rows.claim_refused(Some(1002), UNMAPPED, &format!("m{i}"));
            assert_eq!(cap, Some((i == REFUSAL_ROWS_PER_UID_MAX - 1).then_some(RefusalCap::Uid)), "{i}");
        }
        assert_eq!(rows.claim_refused(Some(1002), UNMAPPED, "one-more"), None);
        // ...and another uid's refusal is still recorded.
        assert_eq!(rows.claim_refused(Some(1003), "hestia.caller.mismatch", "x"), Some(None));
        // A released row gives its uid's slot back.
        rows.release_refused(Some(1003), "hestia.caller.mismatch", "x");
        assert_eq!(rows.claim_refused(Some(1003), "hestia.caller.mismatch", "x"), Some(None));
        // The run cap still bounds the total across uids, and the row that spends it says `run`.
        let mut caps = vec![];
        for u in 2000.. {
            for i in 0..REFUSAL_ROWS_PER_UID_MAX {
                match rows.claim_refused(Some(u), UNMAPPED, &format!("m{i}")) {
                    Some(cap) => caps.push(cap),
                    None => break,
                }
            }
            if caps.last() == Some(&Some(RefusalCap::Run)) {
                break;
            }
        }
        assert_eq!(caps.iter().filter(|c| **c == Some(RefusalCap::Run)).count(), 1);
        assert_eq!(rows.claim_refused(Some(9999), "hestia.caller.mismatch", "x"), None);
    }

    /// Gaps 1 and 2 of #1773 over real listeners: the uid the kernel reports for the socket
    /// connection is on the acquisition row and on the history rows the session writes, and a
    /// TCP session's rows say `token` with no uid.
    #[cfg(unix)]
    #[tokio::test]
    async fn rows_written_under_a_socket_session_carry_the_kernel_uid_and_tcp_rows_say_token() {
        const ZEROS: &str = "0000000000000000000000000000000000000000000000000000000000000000";
        let (dir, state) = mcp_state();
        let app = axum::Router::new()
            .nest_service("/mcp", super::super::http::mcp_service(state.clone()));
        let (sock, stop, task) = serve_on_socket(app.clone(), dir.path()).await;
        let tcp = serve_on_tcp(mark_tcp(app)).await;
        let offer = |sid: &Value, log: &str| {
            json!({"session_id": sid, "log_name": log, "seq": 0,
                   "entry_sha256": "a".repeat(64), "prev_sha256": ZEROS})
        };

        let over_sock = sock.mcp_connect("member-a").await;
        let row = sock
            .tool("hestia_witness_history_append", offer(&over_sock["sessionId"], "self_log"))
            .await;
        assert_eq!(row["witness"]["caller_basis"], "peercred:daemon-uid", "{row}");
        assert_eq!(row["witness"]["caller_uid"], daemon_uid(), "{row}");

        let over_tcp = tcp.mcp_connect("member-a").await;
        let row = tcp
            .tool("hestia_witness_history_append", offer(&over_tcp["sessionId"], "tune_log"))
            .await;
        assert_eq!(row["witness"]["caller_basis"], "token", "{row}");
        assert_eq!(row["witness"]["caller_uid"], Value::Null, "{row}");

        // Once mapped, the same uid is `peercred`, and that is a new tuple with its own row.
        map_this_uid_to(dir.path(), "member-a");
        let mapped = sock.mcp_connect("member-a").await;
        let row = sock
            .tool("hestia_witness_history_append", offer(&mapped["sessionId"], "skills_log"))
            .await;
        assert_eq!(row["witness"]["caller_basis"], "peercred", "{row}");
        assert_eq!(row["witness"]["caller_uid"], daemon_uid(), "{row}");
        let refused = sock.mcp_connect("member-b").await;
        assert_eq!(refused["_hestia_error"]["code"], "hestia.caller.mismatch", "{refused}");

        let s = state.lock().await;
        let chain = s.recent_chain(10_000);
        let mut acquired: Vec<_> = chain.iter().filter(|r| r.event_type == ACQUIRED_EVENT).collect();
        acquired.sort_by_key(|r| r.chain_position);
        let said: Vec<(Value, Value, Value)> = acquired
            .iter()
            .map(|r| {
                let d = &r.event_data;
                (d["basis"].clone(), d["uid"].clone(), d["transport"].clone())
            })
            .collect();
        assert_eq!(said, [
            (json!("peercred:daemon-uid"), json!(daemon_uid()), json!("unix")),
            (json!("asserted"), Value::Null, json!("tcp")),
            (json!("peercred"), json!(daemon_uid()), json!("unix")),
        ]);
        for sid in [&over_sock, &over_tcp, &mapped] {
            let sid = sid["sessionId"].as_str().unwrap();
            assert!(acquired.iter().all(|r| !r.event_data.to_string().contains(sid)));
        }
        let refusals: Vec<_> =
            chain.iter().filter(|r| r.event_type == ACQUISITION_REFUSED_EVENT).collect();
        assert_eq!(refusals.len(), 1);
        assert_eq!(refusals[0].event_data["claimed_plugin_id"], "member-b");
        assert_eq!(refusals[0].event_data["uid"], daemon_uid());
        drop(s);

        stop.cancel();
        task.await.unwrap().unwrap();
    }

    /// A requested socket that cannot be bound fails the serve call at once; TCP is not left
    /// serving with the socket silently absent.
    #[cfg(unix)]
    #[tokio::test]
    async fn serve_fails_at_startup_when_the_unix_socket_cannot_be_bound() {
        let (dir, state) = mcp_state();
        let path = dir.path().join("not-a-socket");
        std::fs::write(&path, b"keep me").unwrap();
        let served = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            super::super::serve_with_options(state, "127.0.0.1:0", None, Some(path.clone())),
        )
        .await
        .expect("serve kept running although its unix socket could not be bound");
        let err = served.unwrap_err();
        assert!(format!("{err:#}").contains("not a socket"), "{err:#}");
        assert_eq!(std::fs::read(&path).unwrap(), b"keep me");
    }

    /// A fresh home directory with exactly `mode`, whatever the umask.
    #[cfg(unix)]
    fn home_with_mode(mode: u32) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("hestia-uidmap-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
        dir
    }

    /// Write the map into `home` with exactly `mode`.
    #[cfg(unix)]
    fn write_map(home: &Path, body: &str, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        let path = home.join(CALLER_UID_MAP_FILE);
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    const ONE_MEMBER: &str = r#"{"uids":{"1001":"legion-being"}}"#;

    /// The map is refused as unsafe, the refusal names `what`, and a foreign uid — even the one
    /// the map names — gets `uid_map_unsafe` while the daemon's own uid still connects.
    #[cfg(unix)]
    fn assert_unsafe(home: &Path, what: &str) {
        let loaded = load_uid_map(home);
        let err = loaded.as_ref().expect_err("an unsafe map must not load");
        assert!(err.downcast_ref::<UidMapUnsafe>().is_some(), "{err:#}");
        assert!(format!("{err:#}").contains(what), "{err:#}");
        match check_claim(cred(1001), "legion-being", &loaded, 1000) {
            ClaimCheck::Refused { code, message, .. } => {
                assert_eq!(code, "hestia.caller.uid_map_unsafe");
                assert!(message.contains(what), "{message}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            check_claim(cred(1000), "x", &loaded, 1000),
            ClaimCheck::PeercredDaemonUid { uid: 1000 }
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_owner_only_map_in_an_owner_only_home_is_accepted() {
        let home = home_with_mode(0o700);
        write_map(&home, ONE_MEMBER, 0o600);
        assert_eq!(load_uid_map(&home).unwrap().get(&1001).map(String::as_str), Some("legion-being"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[test]
    fn a_group_writable_map_is_refused() {
        let home = home_with_mode(0o700);
        write_map(&home, ONE_MEMBER, 0o660);
        assert_unsafe(&home, "caller-uids.json is group- or other-writable (mode 0660)");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[test]
    fn an_other_writable_map_is_refused() {
        let home = home_with_mode(0o700);
        write_map(&home, ONE_MEMBER, 0o602);
        assert_unsafe(&home, "caller-uids.json is group- or other-writable (mode 0602)");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_map_is_refused_even_to_a_safe_target() {
        let home = home_with_mode(0o700);
        let target = home.join("real.json");
        std::fs::write(&target, ONE_MEMBER).unwrap();
        std::os::unix::fs::symlink(&target, home.join(CALLER_UID_MAP_FILE)).unwrap();
        assert_unsafe(&home, "caller-uids.json is a symlink");
        // A dangling link is still a link, not an absent map.
        std::fs::remove_file(&target).unwrap();
        assert_unsafe(&home, "caller-uids.json is a symlink");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[test]
    fn a_map_in_a_writable_home_is_refused() {
        for mode in [0o770, 0o707] {
            let home = home_with_mode(mode);
            write_map(&home, ONE_MEMBER, 0o600);
            let dir = home.display().to_string();
            assert_unsafe(&home, &format!("{dir} is group- or other-writable (mode {mode:04o})"));
            let _ = std::fs::remove_dir_all(&home);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_map_that_is_not_a_regular_file_is_refused() {
        let home = home_with_mode(0o700);
        std::fs::create_dir(home.join(CALLER_UID_MAP_FILE)).unwrap();
        assert_unsafe(&home, "caller-uids.json is not a regular file");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn map_file_parses_and_rejects_bad_keys() {
        let dir = std::env::temp_dir().join(format!("hestia-uidmap-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        // The parse is what is under test; pin modes the ownership check accepts under any umask.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        assert!(load_uid_map(&dir).unwrap().is_empty());
        std::fs::write(dir.join(CALLER_UID_MAP_FILE), r#"{"uids":{"1001":"legion-being"}}"#).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let map = dir.join(CALLER_UID_MAP_FILE);
            std::fs::set_permissions(&map, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(load_uid_map(&dir).unwrap().get(&1001).map(String::as_str), Some("legion-being"));
        std::fs::write(dir.join(CALLER_UID_MAP_FILE), r#"{"uids":{"dp":"x"}}"#).unwrap();
        assert!(load_uid_map(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
