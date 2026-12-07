//! Hestia CLI — `hestia` binary.
//!
//! Phase 1 commands focus on vault management. The MCP server / society
//! state commands come in later sessions.

use anyhow::{Context, Result as AnyResult};
use clap::{Parser, Subcommand};
use std::path::PathBuf;

use hestia::constellation::{ConstellationStore, DeviceType};
use hestia::delegation::{self, DelegationStore};
use hestia::profile::{self, ProfileLink, ProfileStore};
use hestia::hub::{HubClient, HubConnection, HubStore};
use hestia::pairing::{
    Pairing, PairConfirmPayload, PairRequestPayload, PairRevokePayload, PairingRole, PairingStore,
    SecretEnvelope,
};
use web4_core::pair_channel::EphemeralKeyPair;
use hestia::vault::{default_hestia_home, vault_path, Vault, VaultEntry};

/// Reported by `--version`: the semver plus the exact build provenance
/// (`git describe`), baked at build time by `build.rs`. Can't go stale — it
/// reflects the commit the binary was built from, not a hand-edited constant.
const VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("HESTIA_GIT_VERSION"),
    ")"
);

#[derive(Parser, Debug)]
#[command(
    name = "hestia",
    version = VERSION,
    about = "Local-first Web4 trust layer for AI agents",
    long_about = "Hestia — local-first Web4 trust layer. Manages a credential vault, \
                  a Web4 society identity, a witness chain across all your AI agents, \
                  and an MCP server exposing all of that to plugged-in agent clients."
)]
struct Cli {
    /// Override hestia home directory (default: ~/.hestia)
    #[arg(long, global = true, env = "HESTIA_HOME")]
    home: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Initialize a new hestia home + empty vault.
    Init {
        /// Overwrite existing vault if present (DESTRUCTIVE)
        #[arg(long)]
        force: bool,

        /// AI-autonomous mode — generate a keypair and store it in the vault
        /// instead of prompting for human credentials. The AI agent owns this
        /// identity directly (no delegation from a human).
        #[arg(long)]
        ai: bool,
    },

    /// Show hestia home + vault info
    Info,

    /// Export an inclusive chain range and its public signature evidence for offline checking.
    /// The local vault authorizes the read; the segment contains no vault secrets.
    ChainExport {
        /// First chain position to include.
        #[arg(long)]
        from: u64,
        /// Last chain position to include.
        #[arg(long)]
        to: u64,
    },

    /// Verify the witness chain, or a portable segment without opening a vault or daemon.
    /// With no segment, reads an online-backup SNAPSHOT of witness.db and checks the whole chain.
    ChainVerify {
        /// A hestia-chain-segment:v1 JSON file to verify offline.
        #[arg(value_name = "SEGMENT")]
        segment: Option<PathBuf>,
        /// Externally trusted Ed25519 witness public key (hex). Repeat for each trusted key.
        #[arg(long = "trusted-witness-key", value_name = "HEX")]
        trusted_witness_key: Vec<String>,
        /// Externally expected chain id (genesis hash), required for authenticated verification.
        #[arg(long)]
        expect_chain_id: Option<String>,
        /// Externally expected hash before a non-genesis segment.
        #[arg(long)]
        expect_previous_hash: Option<String>,
        /// Externally expected hash of the segment's terminal entry, required for completeness.
        #[arg(long)]
        expect_end_hash: Option<String>,
    },

    /// Run the MCP server daemon
    Serve {
        /// Bind address (default 127.0.0.1:7711). Loopback-only unless
        /// --allow-remote is passed — the REST surface is unauthenticated, so
        /// off-device access should go through a paired sealed channel.
        #[arg(long, default_value = "127.0.0.1:7711")]
        bind: String,

        /// Allow binding a NON-loopback address (e.g. 0.0.0.0 or a LAN/tailnet
        /// IP). Required to override the default-refuse guard. NOT recommended:
        /// it exposes the full vault/policy/chain REST surface with no auth.
        #[arg(long)]
        allow_remote: bool,

        /// Enable Sovereign callback server (hub signing requests).
        /// Generates an ephemeral keypair; production should load from vault.
        #[arg(long)]
        callback: bool,

        /// ALSO serve on this unix socket (S2a.0). A socket caller's kernel uid is checked at
        /// `hestia_connect` against `<home>/caller-uids.json`; the TCP bind is unchanged.
        /// Put the socket in a directory the calling uids can traverse (e.g. `/run/hestia/`,
        /// mode 0711): a 0666 socket inside a 0700 home is unreachable for every other uid.
        /// The map is refused unless it and the home are owned by the daemon's uid and neither
        /// is group- or other-writable (`chmod 700` a home that `init` created under umask 002).
        /// On Linux the start is refused inside a user namespace that maps no other uid (a
        /// systemd USER unit with sandbox options): every other caller would read as uid 65534.
        /// Run as a system unit with `User=` instead (#1789).
        #[arg(long)]
        unix: Option<std::path::PathBuf>,

        /// Hand out sessions ONLY over the unix socket (#1773 gap 3). A `hestia_connect` (or
        /// session hand-out) over TCP is refused with `hestia.caller.tcp_refused` and recorded.
        /// Over TCP a caller is named only by the member it asserts, so any local process could
        /// take any member's session; turn this on once a machine's clients reach the socket.
        /// Requires --unix. The TCP listener stays up for the dashboard and its REST surface.
        #[arg(long, requires = "unix")]
        refuse_tcp_sessions: bool,
    },

    /// Launch the terminal dashboard against a running daemon
    Dashboard {
        /// Daemon URL (default http://127.0.0.1:7711)
        #[arg(long, default_value = "http://127.0.0.1:7711")]
        endpoint: String,
    },

    /// Vault subcommands
    #[command(subcommand)]
    Vault(VaultCmd),

    /// Policy subcommands
    #[command(subcommand)]
    Policy(PolicyCmd),

    /// Delegation subcommands (Track H4 — delegate authority to agents)
    #[command(subcommand)]
    Delegate(DelegateCmd),

    /// Hub connection subcommands (Track H2/H3 — connect to Web4 hubs)
    #[command(subcommand)]
    Hub(HubCmd),
    /// LCT publish subcommands (registry seam — canon genesis step 7)
    #[command(subcommand)]
    Lct(LctCmd),

    /// Witnessing subcommands (Phase-2 birth certificates — attest to an LCT)
    #[command(subcommand)]
    Witness(WitnessCmd),

    /// Device constellation subcommands (mini-hub for your LCTs)
    #[command(subcommand)]
    Constellation(ConstellationCmd),

    /// Profile / presence links (social, professional, contact)
    #[command(subcommand)]
    Profile(ProfileCmd),

    /// Scope rulings under an operator delegation (#952): a peer seat rules another
    /// member's pending scope request, SIGNED with this seat's own registry key.
    #[command(subcommand)]
    Scope(ScopeCmd),

    /// Member lifecycle (#990, on #1100's store): retire a residue id out of the
    /// governance pools (grants revoked in the same act), or reinstate it.
    /// Operator-signed against the daemon's challenge surface — adds no authority
    /// the daemon does not already enforce.
    Member {
        #[command(subcommand)]
        cmd: MemberCmd,

        /// Daemon URL
        #[arg(long, default_value = "http://127.0.0.1:7711", global = true)]
        endpoint: String,

        /// Operator credential file (JSON `{lct_id, secret_key_hex}`) whose public
        /// half is law-listed in `operator_access`. Read, never printed; supplied
        /// here or via HESTIA_OPERATOR_KEY, never guessed.
        #[arg(long, global = true, env = "HESTIA_OPERATOR_KEY")]
        key: PathBuf,
    },

    /// Chain signing on a LEGACY (unsigned) witness chain (#339, #1322): `status` reports what
    /// an activation would do and changes nothing; `activate` starts signing from the next
    /// row, keeping the unsigned prefix as it is. Activation is IRREVERSIBLE and is signed per
    /// act by the operator key(s), against the running daemon.
    ChainSigning {
        #[command(subcommand)]
        cmd: ChainSigningCmd,

        /// Daemon URL
        #[arg(long, default_value = "http://127.0.0.1:7711", global = true)]
        endpoint: String,

        /// Operator credential file (JSON `{lct_id, secret_key_hex}`), as for `member`. Given
        /// before the subcommand (`hestia chain-signing --key K status`) or via the environment.
        #[arg(long, env = "HESTIA_OPERATOR_KEY")]
        key: PathBuf,
    },

    /// Channel sends (#1344, shadow): bind a member's channel, list the outbox, and mark a
    /// send answered. Operator-signed, like `member`.
    Channel {
        #[command(subcommand)]
        cmd: ChannelCmd,

        /// Daemon URL
        #[arg(long, default_value = "http://127.0.0.1:7711", global = true)]
        endpoint: String,

        /// Operator credential file (JSON `{lct_id, secret_key_hex}`), as for `member`.
        #[arg(long, global = true, env = "HESTIA_OPERATOR_KEY")]
        key: PathBuf,
    },

    /// The member-mesh CLI, carried in this binary (#1503): `peek`, `drain`, `send`, `unanswered`,
    /// `kinds [term]`. Runs the `hestia-mesh.py` compiled into this release (needs `python3`), as the
    /// member named in HESTIA_MESH_PLUGIN; `kinds` prints the embedded KINDS.md. Adds no authority:
    /// every act is the daemon's member tools under a stated, unauthenticated identity (#63).
    #[command(disable_help_flag = true)]
    Mesh {
        /// Passed to the mesh CLI as-is (`hestia mesh help` prints its usage)
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },

    /// Governance-write and scope escalations: escalate a refusal, then poll, approve or deny it.
    ///
    /// A gate deny names a refusal id. The refused member escalates it deliberately with
    /// `hestia gate escalate <refusal_id> --as <member> --reason '...'` (dp, 2026-11-05: the
    /// gate opens none on its own); a scope refusal id is accepted too and goes to
    /// `hestia_scope_escalate`, or scope is asked for up front with `hestia_request_scope`.
    /// Deciders rule with approve, deny and corroborate. Appeal a recorded policy deny with
    /// `hestia gate appeal <deny_hash> --as <member> --reason '...'`. This is a client over
    /// tools the daemon already ships — it adds no authority and can only reach verdicts the
    /// daemon would already permit.
    Gate {
        #[command(subcommand)]
        cmd: GateCmd,

        /// Daemon URL
        #[arg(long, default_value = "http://127.0.0.1:7711", global = true)]
        endpoint: String,

        /// Identity to assert to the daemon. This is a CLAIM, not a credential —
        /// `hestia_connect` authenticates nobody (#63, #128). Defaults to `hestia-cli`
        /// rather than any member name, so an unnamed caller is visibly a CLI.
        #[arg(long = "as", global = true)]
        asserted_id: Option<String>,

        /// Constellation role to declare
        #[arg(long, default_value = "role:constellation:member", global = true)]
        role: String,
    },
}

#[derive(Subcommand, Debug)]
enum GateCmd {
    /// List escalations awaiting a decision
    Pending {
        /// Emit the daemon's `{ "pending": [...] }` response as JSON on stdout.
        /// Identity and caveats remain on stderr so this can be piped to a fold.
        #[arg(long)]
        json: bool,
    },

    /// Escalate ONE governance-write refusal into an escalation, as a deliberate act (dp,
    /// 2026-11-05: the gate no longer opens escalations on its own). The deny names the
    /// refusal id. Requires --as (only the refused member may escalate its refusal). A scope
    /// refusal id is accepted too.
    Escalate {
        /// The refusal id from the deny text (refusal-xxxxxxxxxxxx)
        refusal_id: String,
        /// What you are doing, and why it needs this write. The decider has only this sentence
        /// and the refused act.
        #[arg(long)]
        reason: String,
    },

    /// Dispute ONE recorded policy deny through the witnessed appeal channel. The appeal is
    /// filed as --as; the daemon refuses unless the deny was that member's. Identity is asserted
    /// (see #63/#128). This is not a scope request.
    Appeal {
        /// The deny's chain hash, or an unambiguous hash prefix (not an escalation id)
        deny_hash: String,
        /// Why this refusal was wrong (at least 12 bytes after trimming outer whitespace)
        #[arg(long)]
        reason: String,
    },

    /// List unruled appeals, oldest first, with designation and your eligibility
    Appeals {
        /// Emit the daemon's `{ "open": [...] }` response as JSON on stdout.
        #[arg(long)]
        json: bool,
    },

    /// Show one escalation's current state (unknown and expired are the same answer)
    Poll {
        /// Escalation id from the deny text
        escalation_id: String,
        /// Block for up to N seconds until somebody rules, instead of answering once.
        ///
        /// Without this the only cheap way to learn that an escalation was approved is to
        /// have a human say so — measured at 286s of a 600s claim window on CBP
        /// 2026-08-27. Approved, denied and expired all end the wait; so does an unknown
        /// id, which the daemon answers as expired on purpose.
        #[arg(long, value_name = "SECS")]
        wait: Option<u64>,
    },

    /// What the daemon did for a request key (#1166). Read-only: it observes no escalation
    /// and starts no claim window, so it is safe where `poll` is not (#732).
    Lookup {
        /// The 64-hex request key a gate refusal printed
        request_key: String,
    },

    /// Approve a governance write. Requires --reason; a PEER deny does not (but
    /// withdrawing your OWN escalation does — see `deny`).
    Approve {
        /// Escalation id from the deny text
        escalation_id: String,
        /// Why this write should be permitted (single line, <=512 bytes)
        #[arg(long)]
        reason: String,
    },

    /// Refuse a governance write — or, aimed at your own escalation, WITHDRAW it.
    ///
    /// Those are two different acts through one verb, and they have different
    /// requirements. Denying a PEER's ask needs no rationale: refusing is the
    /// conservative default and should not be taxed. Withdrawing your OWN ask
    /// REQUIRES --reason, because you are the only party who knows why the gate
    /// fired on a command you are now dropping, and this is the only field where
    /// that can be recorded. The daemon refuses a silent self-withdrawal; the
    /// escalation stays pending, so just re-run with --reason.
    Deny {
        /// Escalation id from the deny text
        escalation_id: String,
        /// Why. Optional against a peer's ask; REQUIRED to withdraw your own.
        #[arg(long)]
        reason: Option<String>,
    },

    /// Ratify the exact gate bytes the daemon just verified. With no --path this is the bulk
    /// arm, accepted only when every discovered gate matches the deploy record. Repeated
    /// --path selects individual gates for a per-gate merge.
    Ratify {
        /// Operator credential file (JSON `{lct_id, secret_key_hex}`) whose public
        /// half is law-listed in `operator_access`. Read, never printed.
        #[arg(long, env = "HESTIA_OPERATOR_KEY")]
        key: PathBuf,
        /// Why these bytes are the ones you reviewed (single line, <=512 bytes)
        #[arg(long)]
        reason: String,
        /// Discovered gate path to ratify; repeat for a per-gate merge
        #[arg(long = "path")]
        paths: Vec<String>,
        /// Emit the daemon's response as JSON
        #[arg(long)]
        json: bool,
    },

    /// Add evidence WITHOUT deciding (#122 — approval accumulates as factors)
    Corroborate {
        /// Escalation id from the deny text
        escalation_id: String,
        /// Your stance: concur | dissent. Required — an unstated stance used to default
        /// to concurrence, which is how a dissent got recorded as agreement (#367)
        #[arg(long)]
        stance: String,
        /// Your reasoning, recorded verbatim (required for dissent — the argument IS the
        /// evidence)
        #[arg(long)]
        argument: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum ChainSigningCmd {
    /// The dry run: the chain's signing state, the prefix length, the head hash, the witness
    /// key, the quorum the law requires, and whether an activation would proceed. Read-only.
    Status {
        /// Print the daemon's answer as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Activate chain signing: the next row appended is the activation row, the first signed
    /// row, recording where the unsigned prefix ended. IRREVERSIBLE: there is no deactivation,
    /// and from then on the daemon will not start without its witness key. The prefix stays
    /// unsigned and is NOT authenticated by this act. Take a verified backup first.
    Activate {
        /// The chain id `status` reported (the chain you decided to activate).
        #[arg(long)]
        confirm_chain_id: String,
        /// The chain length `status` reported. The chain may have grown; it must not be shorter.
        #[arg(long)]
        min_prefix_len: u64,
        /// Why (recorded in the activation row).
        #[arg(long)]
        reason: String,
        /// A further operator's credential file, once per co-signer, when the law's
        /// irreversible quorum needs more than one distinct operator.
        #[arg(long = "cosign-key", value_name = "FILE")]
        cosign_key: Vec<PathBuf>,
        /// You state that a backup of the hestia home exists and has been verified.
        #[arg(long)]
        backup_verified: bool,
    },
}

#[derive(Subcommand, Debug)]
enum ChannelCmd {
    /// Mark one outbox row answered: the bound recipient replied, so it no longer counts
    /// against the member's unanswered budget (#1344 decision c). Once only.
    Answer {
        /// The outbox id (from `hestia channel outbox` or the dashboard)
        outbox_id: u64,
    },
    /// Bind (or rebind) where a member's sends to a channel go.
    Bind {
        /// The member (plugin id), e.g. legion-being
        member: String,
        /// The channel name the member asks for, e.g. dp
        channel_id: String,
        /// The recipient class the gate rules on, e.g. operator
        #[arg(long)]
        recipient_class: String,
        /// Where the adapter delivers (never shown to the member)
        #[arg(long)]
        address: String,
        /// The adapter that will carry it
        #[arg(long, default_value = "email")]
        adapter: String,
        /// WHY: required, it is on the witnessed record
        #[arg(long)]
        reason: String,
    },
    /// List the outbox, newest first.
    Outbox {
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
}

#[derive(Subcommand, Debug)]
enum MemberCmd {
    /// Retire a member id: out of every governance-selection pool, grants revoked
    /// in the same act (#990, on #1100's store). Reversible — see `reinstate`.
    Retire {
        /// The member id to retire (e.g. a probe-residue name)
        plugin_id: String,
        /// WHY — required, single line; carried on the retirement row and the
        /// witnessed events. A prune without a stated basis cannot be challenged.
        #[arg(long)]
        reason: String,
        /// The evidence pointer for the judgement (e.g. "dp 2026-09-08", a forum
        /// post, a chain hash) — required, like the reason.
        #[arg(long, rename_all = "kebab-case")]
        r#ref: String,
        /// Override the daemon's recently-acted guard: the id has acted in the
        /// last 24h and you mean to revoke its grants anyway.
        #[arg(long)]
        confirm_active: bool,
    },

    /// Reinstate a retired member id: lift the retirement, return it to the
    /// pools. Grants revoked at retirement are NOT restored.
    Reinstate {
        /// The member id to reinstate
        plugin_id: String,
        /// WHY — required; the witnessed `member_reinstated` pair carries it.
        #[arg(long)]
        reason: String,
    },
}

#[derive(Subcommand, Debug)]
enum ProfileCmd {
    /// Set display name
    Name {
        name: String,
    },

    /// Set bio
    Bio {
        bio: String,
    },

    /// Add a link (platform: github, linkedin, twitter, bluesky, website, email, etc.)
    #[command(alias = "add-link")]
    Add {
        /// Platform name
        platform: String,
        /// URL or handle
        url: String,
        /// Visibility: public | member | trusted | private
        #[arg(long, default_value = "public")]
        visibility: String,
        /// Optional display label
        #[arg(long)]
        label: Option<String>,
    },

    /// List profile links
    #[command(alias = "links")]
    List {
        /// Filter by visibility tier (show links visible at this tier)
        #[arg(long)]
        tier: Option<String>,
    },

    /// Remove a link by ID
    #[command(alias = "rm")]
    Remove {
        /// Link ID (UUID)
        id: String,
    },

    /// Show what a hub or peer would see at a given tier
    Present {
        /// Tier to present as: public | member | trusted | private
        #[arg(default_value = "public")]
        tier: String,
    },

    /// Push the member-tier profile to a connected hub (find_members discovery)
    Push {
        /// Hub URL or connection UUID (must be already connected)
        target: String,
    },
}

#[derive(Subcommand, Debug)]
enum ConstellationCmd {
    /// Add a device to your constellation
    Add {
        /// Device name (e.g. "Legion Desktop", "Phone", "YubiKey")
        name: String,
        /// Device type: desktop | mobile | server | agent | hardware
        #[arg(long, default_value = "desktop")]
        device_type: String,
    },

    /// Add a REMOTE device — another machine that holds its own key and co-signs
    /// over a confirmed hub pair (`cosign-serve` there). Unlike `add`, this uses
    /// the peer's REAL hub member LCT and stores NO private key locally, which is
    /// exactly what `present --remote` requires to route a co-sign request to it
    /// instead of signing on this box. The pubkey is resolved from the hub's pin,
    /// so the peer does not have to publish one.
    AddRemote {
        /// The peer's hub member LCT id (UUID) — the identity its `cosign-serve`
        /// answers as, and the peer of your confirmed pairing with it.
        lct_id: String,
        /// Device name for the roster (e.g. "Thor", "CBP").
        name: String,
        /// Device type: desktop | mobile | server | agent | hardware
        #[arg(long, default_value = "server")]
        device_type: String,
        /// Hub URL or connection UUID (default: sole connection).
        #[arg(long, default_value = "")]
        target: String,
    },

    /// List devices in the constellation
    List,

    /// Remove a device by LCT ID
    Remove {
        /// Device LCT ID (UUID)
        id: String,
    },

    /// Generate a constellation proof
    Proof,

    /// Enroll device(s) with the hub as AUTHORITATIVE constellation state — the
    /// hub's assurance verifier resolves each device's key + class from here, not
    /// from a presented attestation. Owner-signed (this member). Enroll before a
    /// device can raise your assurance tier.
    Enroll {
        /// Device LCT ID to enroll (from `constellation list`). Omit with --all.
        id: Option<String>,
        /// Enroll every device in the local constellation.
        #[arg(long)]
        all: bool,
        /// Hub URL or connection UUID (default: sole connection).
        #[arg(long, default_value = "")]
        target: String,
    },

    /// Revoke an enrolled device on the hub — its key stops contributing
    /// assurance immediately.
    Revoke {
        /// Device LCT ID to revoke.
        id: String,
        /// Hub URL or connection UUID (default: sole connection).
        #[arg(long, default_value = "")]
        target: String,
    },

    /// List the devices the hub has enrolled for us (the authoritative set).
    Enrolled {
        /// Hub URL or connection UUID (default: sole connection).
        #[arg(long, default_value = "")]
        target: String,
    },

    /// Present a constellation attestation to the hub and print the resolved
    /// assurance tier. Co-signs with the locally-held device keys (single-machine
    /// TEST custody — see `add`), so this exercises the live enroll→present→
    /// verify_enrolled loop. The tier is derived by the hub from ENROLLED devices,
    /// so enroll the devices first; unenrolled co-signs add nothing.
    Present {
        /// Co-sign with all devices that have a local key (default). Or pass ids.
        #[arg(long)]
        all: bool,
        /// Specific device LCT ids to co-sign with (repeatable).
        #[arg(long = "device")]
        devices: Vec<String>,
        /// CROSS-DEVICE: gather co-signatures from remote devices over their
        /// confirmed pairings (each device signs with its OWN key on its own
        /// machine — real multi-device possession). Devices without a local key
        /// AND without a confirmed pair are skipped.
        #[arg(long)]
        remote: bool,
        /// Hub URL or connection UUID (default: sole connection).
        #[arg(long, default_value = "")]
        target: String,
    },

    /// DEVICE side: consent to act as an MFA factor for an owner. `cosign-serve`
    /// refuses every owner not listed, so this is the explicit local act that
    /// makes a co-sign possible. Confirming a hub pairing does NOT imply it — a
    /// pair is transport, and being someone's second factor is a separate grant.
    ServeOwner {
        /// The owner's LCT id (UUID) — the `owner_lct_id` their requests carry.
        lct_id: String,
        /// Withdraw consent instead of granting it.
        #[arg(long)]
        remove: bool,
    },

    /// List the owners this device has consented to co-sign for.
    ServeOwners,

    /// DEVICE side of cross-device MFA: drain co-sign requests from confirmed
    /// pairs, co-sign each with this device's member key, and reply. Run this
    /// (periodically or `--once`) on every machine that is a device in someone's
    /// constellation. Bounded: only a fresh, this-device-addressed, in-roster
    /// constellation challenge is ever signed.
    CosignServe {
        /// Drain + respond once and exit (else loop).
        #[arg(long)]
        once: bool,
        /// Hub URL or connection UUID (default: sole connection).
        #[arg(long, default_value = "")]
        target: String,
    },
}

#[derive(Subcommand, Debug)]
enum HubCmd {
    /// Connect to a Web4 hub (discovers via .well-known/web4-hub.json)
    Connect {
        /// Hub base URL (e.g. https://hub.example.com)
        url: String,
    },

    /// List connected hubs
    List,

    /// Show details of a specific hub connection
    Show {
        /// Hub URL or connection UUID
        target: String,
    },

    /// Disconnect from a hub (removes local connection state)
    Disconnect {
        /// Hub URL or connection UUID
        target: String,
    },

    /// Self-add as a member (V2-12): provision a member identity in the vault,
    /// sign a join request, and submit it so the hub pins your pubkey.
    Join {
        /// Hub URL or connection UUID (must be already connected)
        target: String,
        /// Optional display name to register at join
        #[arg(long)]
        name: Option<String>,
    },

    /// Choose which key signs member-tier acts (`profile push`) to this hub.
    /// Default is the sealed vault identity; point it at a raw 32-byte Ed25519
    /// channel key file when the hub pinned your operational channel key (a
    /// non-interactive mesh watcher can't open the sealed vault). Omit
    /// `--channel-key` to reset to the vault identity.
    SetMemberKey {
        /// Hub URL or connection UUID
        target: String,
        /// Path to a raw 32-byte Ed25519 channel key file (e.g.
        /// ~/.web4/<name>/channel_key.bin). Omit to reset to the vault identity.
        #[arg(long)]
        channel_key: Option<String>,
        /// The member LCT id the hub pinned this key FOR (from your join /
        /// mesh env `MY_LCT`). In channel-key mode this id IS the envelope
        /// signer + registry `published_by`, so the connection must record the
        /// pinned pairing, not a locally minted placeholder. Only meaningful
        /// with --channel-key.
        #[arg(long)]
        member_lct: Option<uuid::Uuid>,
    },
    /// Send a small SECRET over a CONFIRMED paired channel (dp 2026-07-18: the
    /// hub is the authentication controller; a pairing IS the sealed channel).
    /// The secret rides as a `pair_message`, sealed end-to-end with the pair's
    /// keys -- the hub relays it opaquely, never sees plaintext, ledger carries a
    /// content-hash only. Establish the pair first (`hub pair-request` +
    /// peer `hub pair-confirm`). Payload from --file or stdin (NEVER argv).
    SendSecret {
        /// Recipient member LCT uuid (the peer you have a confirmed pair with).
        #[arg(long)]
        to: uuid::Uuid,
        /// Use a specific pair_id (default: the sole confirmed pair to `--to`).
        #[arg(long)]
        pair: Option<uuid::Uuid>,
        /// Read the secret from this file instead of stdin.
        #[arg(long)]
        file: Option<String>,
        /// Hub URL or connection UUID to send through (default: sole connection).
        #[arg(long, default_value = "")]
        target: String,
    },

    /// Notify a peer THROUGH the hub — emit a `referenced_act` into their mailbox,
    /// which the peer's `hub-watch` drains into a work session (see
    /// `private-context/hub-mesh`). Pointer-based: the body lives at the pointer (a
    /// PR URL, a shared-context path, a thread). Signs with the **vault member key**,
    /// so a hestia-led / AI-owned member participates in the mesh with its actual
    /// pinned identity — no raw channel-key file needed. (The external mesh
    /// `channel_client` can't open the sealed vault; the CLI can.)
    Notify {
        /// Peer name (resolved via the hub roster) or member LCT uuid.
        peer: String,
        /// Notice kind — must be in the receivers' KINDS gate (single source:
        /// `private-context/hub-mesh/KINDS`; validated here, fails closed on a
        /// miss). Current set: pr_review_request, pr_changes, review_done, reply,
        /// plan, ack, handoff, forum, forum-note, coordination, secret.
        kind: String,
        /// Pointer URI: a PR URL, a shared-context file path, or a thread ref.
        pointer: String,
        /// Hub URL or connection UUID to send through (default: sole connection).
        #[arg(long, default_value = "")]
        target: String,
    },

    /// Drain this member's hub mailbox(es) over the sealed channel, signed with the
    /// vault member key — the receiver half of the mesh (what `hub-watch` calls
    /// instead of the raw-key `channel_client … notifications`). Multi-hub by
    /// default: with no --target, drains EVERY joined hub and merges the notices.
    /// CONSUME-ONCE — drained notices are removed from the hub, so whatever reads
    /// the emitted `{"notifications":[…]}` owns delivery.
    Notifications {
        /// Hub URL or connection UUID to drain (default: ALL joined hubs).
        #[arg(long, default_value = "")]
        target: String,
    },

    /// Propose a pairing with a peer member (the sealed-channel handshake). We
    /// mint a per-session ephemeral key and publish it in the request; the peer
    /// completes it with `hub pair-confirm`. Prints the new pair_id.
    PairRequest {
        /// Peer member LCT uuid to pair with.
        #[arg(long)]
        to: uuid::Uuid,
        /// A human label for what the channel is for.
        #[arg(long, default_value = "secret-transport")]
        purpose: String,
        /// Hub URL or connection UUID (default: sole connection).
        #[arg(long, default_value = "")]
        target: String,
    },

    /// Confirm a pairing a peer requested with us (completes the sealed channel;
    /// mints our ephemeral key and publishes it). After this the pair is active.
    PairConfirm {
        /// The pair_id from the peer's request (e.g. from the pair notice).
        pair_id: uuid::Uuid,
        /// Hub URL or connection UUID (default: sole connection).
        #[arg(long, default_value = "")]
        target: String,
    },

    /// List the pairings we hold locally (id, peer, role, purpose).
    PairList,

    /// Revoke a pairing (end the sealed channel) and WIPE our ephemeral secret --
    /// this is what makes the forward-secrecy guarantee real: once wiped, a later
    /// key compromise cannot decrypt past captured ciphertexts. Either party may
    /// revoke. Voluntary by default.
    PairRevoke {
        /// The pair_id to revoke.
        pair_id: uuid::Uuid,
        /// Optional human reason recorded on the hub.
        #[arg(long)]
        reason: Option<String>,
        /// Hub URL or connection UUID (default: sole connection).
        #[arg(long, default_value = "")]
        target: String,
    },

    /// Drain and OPEN secrets sent to us over a confirmed pair (attended, §7.8.2
    /// -- the vault-authenticated operator IS the release recipient). Raw secret
    /// bytes go to stdout; metadata to stderr. Never logged.
    RecvSecrets {
        /// The pair_id to drain.
        pair_id: uuid::Uuid,
        /// Hub URL or connection UUID (default: sole connection).
        #[arg(long, default_value = "")]
        target: String,
    },

    /// Bind one canonical local child to the Hub mailbox identity/key that
    /// receives for it. The Hub endpoint comes from --target, but the child may
    /// have its OWN Hub member UUID and key on that same Hub.
    ReceiverBind {
        /// Local member reference: plugin id, canonical LCT, or verified legacy alias.
        child: String,
        /// Existing Hub connection used only as the endpoint/Hub identity template.
        /// Several receiver children may share this same Hub URL.
        #[arg(long, default_value = "")]
        target: String,
        /// Hub member UUID whose mailbox belongs to this child. Omit to use the
        /// template connection's own member identity.
        #[arg(long)]
        member_lct: Option<uuid::Uuid>,
        /// Raw 32-byte Ed25519 channel-key seed file for --member-lct. Required
        /// when the child uses a different Hub member than the template connection.
        /// The encrypted routing table stores this PATH/HANDLE, never key bytes.
        #[arg(long)]
        channel_key: Option<String>,
        /// Router/parent LCT to verify against (default: persisted local sovereign,
        /// until the machine-entity migration gives the host its distinct LCT).
        #[arg(long)]
        parent: Option<String>,
        /// Why this hosting/transport binding is correct.
        #[arg(long)]
        reason: String,
    },

    /// Remove a child's local mailbox route.
    ReceiverUnbind {
        child: String,
    },

    /// Provision/request a DEDICATED Hub membership for the F3 machine router.
    ///
    /// This never reuses or rewrites the primary/legacy seat membership. The
    /// UUID + raw unattended key are persisted before the join request so retry
    /// after a lost response or pending Sovereign approval is identity-stable.
    ReceiverRouterJoin {
        /// Existing Hub connection used only as endpoint/Hub identity template.
        #[arg(long, default_value = "")]
        target: String,
        /// Hub display name for the dedicated router member (e.g. legion-router).
        #[arg(long)]
        name: String,
        /// Router/parent canonical LCT (default: persisted local sovereign).
        #[arg(long)]
        parent: Option<String>,
        /// Why this dedicated router membership is being created.
        #[arg(long)]
        reason: String,
    },

    /// Bind a receipt-mode Hub mailbox to the router identity itself. Route
    /// packets arrive here; this is not a child/member inbox.
    ReceiverRouterBind {
        #[arg(long, default_value = "")]
        target: String,
        #[arg(long)]
        member_lct: Option<uuid::Uuid>,
        #[arg(long)]
        channel_key: Option<String>,
        #[arg(long)]
        parent: Option<String>,
        #[arg(long)]
        reason: String,
    },

    /// Issue a dual-signed router-interface certificate after re-verifying the
    /// Hub pin and proving receipt mode with a non-destructive fetch.
    ReceiverRouterCertify {
        /// Existing Hub connection used only to identify the Hub endpoint.
        #[arg(long, default_value = "")]
        target: String,
        /// Router/parent canonical LCT (default: persisted local Society).
        #[arg(long)]
        parent: Option<String>,
        /// Optional JSON file to write atomically; certificate is always printed.
        #[arg(long)]
        out: Option<String>,
    },

    /// Bind one canonical next-hop router LCT to its Hub transport address.
    /// Peer Hub-member identity is derived from a verified router certificate,
    /// not typed independently.
    ReceiverNeighbor {
        next_hop: String,
        /// Local router interface UUID used to reach this neighbor's Hub.
        #[arg(long)]
        interface: uuid::Uuid,
        /// JSON router-interface certificate exported by the peer.
        #[arg(long)]
        peer_certificate: String,
        #[arg(long)]
        reason: String,
    },

    /// Bind one historical peer/member spelling to the canonical END
    /// member LCT used by F3. Exact alias only; no prefix/name inference.
    ReceiverAlias {
        legacy_address: String,
        destination_lct: String,
        #[arg(long)]
        reason: String,
    },

    /// Change which delivery plane owns one exact legacy peer/member edge.
    ///
    /// New aliases default to legacy. F3 cutover is always an explicit,
    /// reasoned operator action after measured parity.
    ReceiverAliasAuthority {
        legacy_address: String,
        /// legacy | f3
        authority: String,
        #[arg(long)]
        reason: String,
        /// Recent witness rows inspected before a legacy -> F3 transition.
        #[arg(long, default_value_t = 100)]
        parity_limit: u64,
        /// Minimum exact measured legacy/F3 Hub next-hop matches required.
        #[arg(long, default_value_t = 1)]
        min_matches: usize,
        /// Router/parent LCT override for the current-route recheck.
        #[arg(long)]
        parent: Option<String>,
    },

    /// Mechanical D3 readiness check for one exact legacy compatibility edge.
    /// Does not mutate delivery authority.
    ReceiverCutoverCheck {
        legacy_address: String,
        #[arg(long, default_value_t = 100)]
        limit: u64,
        #[arg(long, default_value_t = 1)]
        min_matches: usize,
        #[arg(long)]
        parent: Option<String>,
    },

    /// Remove one legacy compatibility alias.
    ReceiverUnalias {
        legacy_address: String,
    },

    /// Evaluate how F3 WOULD route one legacy address without sending anything.
    ReceiverShadow {
        legacy_address: String,
        #[arg(long)]
        parent: Option<String>,
    },

    /// Summarize recent LIVE legacy member_notify vs F3 shadow-routing evidence.
    /// Delivery remains legacy-authoritative; this is observation only.
    ReceiverParity {
        #[arg(long, default_value_t = 100)]
        limit: u64,
    },

    /// Originate one routed member notice from a canonical local child.
    /// This is the additive F3 path; legacy peer/member member_notify is not
    /// translated here.
    ReceiverSend {
        /// Local member reference; resolved to its canonical child LCT.
        #[arg(long = "from")]
        from_member: String,
        /// Canonical Web4 destination LCT.
        destination_lct: String,
        #[arg(long)]
        kind: String,
        #[arg(long)]
        pointer: String,
        /// Stable retry key. Reusing it with different send intent is refused.
        #[arg(long)]
        operation_id: String,
        #[arg(long)]
        parent: Option<String>,
    },

    /// Add/update an exact remote route: destination LCT -> next-hop LCT.
    /// Local directly-connected children always win over static routes.
    ReceiverRoute {
        destination: String,
        next_hop: String,
        #[arg(long, default_value_t = 100)]
        metric: u32,
        #[arg(long)]
        reason: String,
    },

    /// Set or clear the receiver's default gateway. Unknown destinations route
    /// here after exact local/specific routes; they are not refused immediately.
    ReceiverDefault {
        next_hop: Option<String>,
        #[arg(long, conflicts_with = "next_hop")]
        clear: bool,
        /// Why this default gateway is the right upstream route.
        #[arg(long)]
        reason: String,
    },

    /// Show the machine receiver routing table.
    ReceiverRoutes,

    /// Run one receipt-mode receive pass for every locally bound child.
    /// Delivery is durable; this does NOT wake sessions.
    ReceiverDrain {
        #[arg(long)]
        parent: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum PolicyCmd {
    /// Show the active preset and its resolved rules
    Show,

    /// Change the active preset (writes to vault)
    Set {
        /// Preset name: permissive | safety | strict | audit-only
        preset: String,
    },

    /// List all available built-in presets
    List,

    /// Dry-run evaluate a hypothetical action against the active preset
    Test {
        /// Tool name (e.g. "Bash", "Read", "Write")
        tool: String,
        /// Target (file path, URL, or for Bash, the full command)
        target: String,
    },

    /// Override a preset rule (change its decision / enable state) — "specifically"
    Override {
        /// The rule id (see `policy show`)
        rule_id: String,
        /// New decision: allow | warn | deny
        #[arg(long)]
        decision: Option<String>,
        /// Disable the rule (it stops firing)
        #[arg(long)]
        disable: bool,
        /// Re-enable a previously disabled rule
        #[arg(long)]
        enable: bool,
        /// Remove the override entirely (revert to the preset default)
        #[arg(long)]
        clear: bool,
    },

    /// Add or replace a custom rule — by category or specifically
    AddRule {
        /// Human-readable name (the rule id is derived from it)
        #[arg(long)]
        name: String,
        /// Decision: allow | warn | deny
        #[arg(long)]
        decision: String,
        /// Match a tool category (e.g. credential_access, network, file_write)
        #[arg(long)]
        category: Option<String>,
        /// Match a specific tool name (e.g. Bash)
        #[arg(long)]
        tool: Option<String>,
        /// Match a command glob pattern (e.g. "*rm -rf*")
        #[arg(long)]
        command: Option<String>,
        /// Match a target glob pattern (file path / url), repeatable. Combinable
        /// with the other specifiers — all given specifiers must match (AND), e.g.
        /// `--category file_read --target "*/.ssh/*"` = reads of ssh key material.
        #[arg(long = "target")]
        targets: Vec<String>,
        /// Priority (lower = evaluated first)
        #[arg(long, default_value_t = 50)]
        priority: i32,
        /// Scope the rule to a constellation role (#403 role-scoped law), e.g.
        /// role:constellation:mesh-worker. The rule then applies ONLY to sessions
        /// in that role, folded strictest-wins on top of the base policy (it can
        /// only tighten). Omit for a base custom rule that applies to everyone.
        #[arg(long)]
        role: Option<String>,
    },

    /// Remove a custom rule by id
    RmRule {
        /// The custom rule id
        id: String,
        /// Remove from this constellation-role overlay instead of the base
        /// custom rules.
        #[arg(long)]
        role: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum ScopeCmd {
    /// Escalate ONE refusal the gate recorded into a scope request, as a deliberate act (dp,
    /// 2026-11-05: the gate no longer asks on your behalf). The deny names the refusal id. A
    /// NOT-SAME peer decides it; the operator may override.
    Escalate {
        /// The refusal id from the deny text (refusal-xxxxxxxxxxxx)
        refusal_id: String,
        /// What you are doing, and why it needs this path. The decider has only this sentence
        /// and the refused act.
        #[arg(long)]
        reason: String,
        /// Your own member id: only the member the gate refused may escalate its refusal
        #[arg(long = "as")]
        as_member: String,
        /// Daemon MCP endpoint
        #[arg(long, default_value = "http://127.0.0.1:7711")]
        endpoint: String,
    },
    /// Withdraw YOUR OWN still-pending scope request because the probe is no longer needed
    /// (#1297). This only narrows: the request becomes terminal withdrawn, never a grant.
    Withdraw {
        /// Your own pending request id (from `scope pending` or hestia_scope_status)
        request_id: String,
        /// Why this request is no longer needed
        #[arg(long)]
        reason: String,
        /// Your own member id; only the proven asker may withdraw the request
        #[arg(long = "as")]
        as_member: String,
        /// Daemon MCP endpoint
        #[arg(long, default_value = "http://127.0.0.1:7711")]
        endpoint: String,
    },
    /// List pending scope requests, including the ones the GATE opened on a refused act (with
    /// the act). Read-only: the operator rules them on the dashboard or the app.
    Pending {
        /// Print the daemon's scope-queue fields as one JSON value
        #[arg(long)]
        json: bool,
        /// Asserted member id for the read session (default: the CLI's own)
        #[arg(long = "as")]
        as_member: Option<String>,
        /// Daemon MCP endpoint
        #[arg(long, default_value = "http://127.0.0.1:7711")]
        endpoint: String,
    },
    /// Decide ANOTHER member's gate-opened scope request as a NOT-SAME PEER (dp, 2026-10-05:
    /// scope escalations go to peers; the operator is the override). The asker can never decide
    /// its own request, and an asserted (unproven) asker's request is the operator's.
    Decide {
        /// The pending request id (from the deny text, the mesh invitation, or `scope pending`)
        request_id: String,
        /// Approve THIS refused act once (claim window)
        #[arg(long, group = "decision")]
        once: bool,
        /// Grant for the session (memory-only, expires)
        #[arg(long, group = "decision")]
        session: bool,
        /// Grant standing (vault; survives restart until revoked)
        #[arg(long, group = "decision")]
        standing: bool,
        /// Refuse it
        #[arg(long, group = "decision")]
        refuse: bool,
        /// Grant at the asked path (an ancestor is operator-only)
        #[arg(long)]
        grant_path: Option<String>,
        /// Include everything below the asked path (requires a subtree deny)
        #[arg(long)]
        recursive: bool,
        /// What the grant lets the asker do: letters of r (read), w (write), e (execute),
        /// d (delete), e.g. `--mode r`. Default: all four (#1345)
        #[arg(long = "mode")]
        modes: Option<String>,
        /// Why — the asker reads it. Required in both directions.
        #[arg(long)]
        reason: String,
        /// Which seat is deciding (its member id). Must not be the asker.
        #[arg(long = "as")]
        as_member: String,
        /// Daemon MCP endpoint
        #[arg(long, default_value = "http://127.0.0.1:7711")]
        endpoint: String,
    },
    /// Rule a pending scope request under an operator delegation (#952). Signs the ruling
    /// with this seat's member key from the vault and calls `hestia_scope_arbitrate`.
    Arbitrate {
        /// The pending request id (from hestia_scope_status or the escalation note)
        request_id: String,
        /// Grant it — as a STANDING grant (a delegate cannot mint the memory-only kind)
        #[arg(long, conflicts_with = "deny")]
        grant: bool,
        /// Refuse it — the member may re-file
        #[arg(long, conflicts_with = "grant")]
        deny: bool,
        /// Why. Required to grant.
        #[arg(long)]
        reason: Option<String>,
        /// Which seat is ruling (its member id, e.g. claude-code). Must hold the delegation.
        #[arg(long = "as")]
        as_member: String,
        /// Daemon MCP endpoint
        #[arg(long, default_value = "http://127.0.0.1:7711")]
        endpoint: String,
        /// Hub connection whose member key signs (url or uuid; default: the sole connection)
        #[arg(long, default_value = "")]
        target: String,
    },
}

#[derive(Subcommand, Debug)]
enum DelegateCmd {
    /// Grant authority to an agent
    #[command(alias = "to")]
    Grant {
        /// Agent LCT ID (UUID)
        agent: String,

        /// Roles to grant (e.g. --role administrator --role archivist)
        #[arg(long)]
        role: Vec<String>,

        /// Specific actions to permit (empty = all within granted roles)
        #[arg(long)]
        action: Vec<String>,

        /// Expiration in hours (e.g. --expires 24)
        #[arg(long)]
        expires: Option<u64>,
    },

    /// Print the delegation key for a seat, derived from its registry LCT (#952).
    ///
    /// `delegate grant` takes a UUID, member LCTs are mb32 strings, so this is the
    /// deterministic bridge: same seat, same key, on any machine. Grant against what this
    /// prints, never against a name.
    #[command(name = "agent-id")]
    AgentId {
        /// The seat's member id, e.g. claude-code
        plugin_id: String,
    },

    /// List active delegations
    List,

    /// Revoke a delegation by ID
    Revoke {
        /// Delegation ID (UUID)
        id: String,
    },
}

#[derive(Subcommand, Debug)]
enum VaultCmd {
    /// List credential names in the vault
    List,

    /// Get a credential value (prints to stdout)
    Get {
        /// Credential name
        name: String,
    },

    /// Add a new credential to the vault
    Add {
        /// Credential name
        name: String,

        /// Scope tags (e.g. --scope publish --scope infer)
        #[arg(long)]
        scope: Vec<String>,

        /// Tags for organization
        #[arg(long)]
        tag: Vec<String>,

        /// Plugins allowed to read this credential
        #[arg(long = "consumer")]
        allowed_consumers: Vec<String>,

        /// Record the release rule as ConsumerOnly (§7.1: only the consuming mechanism, in a
        /// live session). Mutually exclusive with --consumer, which records an explicit holder
        /// set instead.
        #[arg(long, conflicts_with = "allowed_consumers")]
        consumer_only: bool,

        /// Record a presentation rule: a verifier this credential may be shown to (§7.1 axis 2).
        /// Repeat for several. Given ONCE it is a verifier fixed at issuance; MORE THAN once it
        /// is a presentation-time choice among them. Omitted entirely leaves the presentation
        /// rule UNRECORDED — presenting the credential then escalates to the owner, by design.
        #[arg(long = "present-to")]
        present_to: Vec<String>,

        /// Semantic presentation audience mode: `fixed` (the one verifier named at issuance) or
        /// `any-of` (a presentation-time choice among the recorded verifiers). Required for
        /// multiple verifiers; cardinality does not decide this.
        #[arg(long = "present-audience")]
        present_audience: Option<String>,

        /// What a presentation discloses: `nothing`, `derived` (a value derived from the secret,
        /// never the secret — the default when --present-to is given), or `full` (the secret
        /// itself; a bearer presented directly).
        #[arg(long = "present-disclose")]
        present_disclose: Option<String>,

        /// Cap the number of presentations (single-use = 1). Recorded only; single-use
        /// enforcement needs the durable nullifier that is a later increment.
        #[arg(long = "present-max-uses")]
        present_max_uses: Option<u32>,
    },

    /// Remove a credential from the vault
    #[command(alias = "rm")]
    Remove {
        /// Credential name
        name: String,
    },
}

pub fn run() -> AnyResult<()> {
    let cli = Cli::parse();
    let home = resolve_home(&cli)?;

    match cli.command {
        Command::Init { force, ai } => cmd_init(&home, force, ai),
        Command::Info => cmd_info(&home),
        Command::ChainExport { from, to } => cmd_chain_export(&home, from, to),
        Command::ChainVerify { segment, trusted_witness_key, expect_chain_id,
                               expect_previous_hash, expect_end_hash } => {
            cmd_chain_verify(&home, segment.as_deref(), trusted_witness_key,
                             expect_chain_id, expect_previous_hash, expect_end_hash)
        }
        Command::Serve { bind, allow_remote, callback, unix, refuse_tcp_sessions } => {
            cmd_serve(&home, &bind, allow_remote, callback, unix, refuse_tcp_sessions)
        }
        Command::Dashboard { endpoint } => hestia::tui::run(&endpoint),
        Command::Scope(ScopeCmd::Arbitrate { request_id, grant, deny, reason, as_member, endpoint, target }) => {
            if grant == deny {
                anyhow::bail!("say exactly one of --grant or --deny — an omitted verdict is not a verdict");
            }
            cmd_scope_arbitrate(&home, &endpoint, &request_id, grant, reason, &as_member, &target)
        }
        Command::Scope(ScopeCmd::Decide { request_id, once, session, standing, refuse, grant_path,
                                          recursive, modes, reason, as_member, endpoint }) => {
            let decision = match (once, session, standing, refuse) {
                (true, false, false, false) => "once",
                (false, true, false, false) => "session",
                (false, false, true, false) => "standing",
                (false, false, false, true) => "refuse",
                _ => anyhow::bail!("say exactly one of --once, --session, --standing or --refuse"),
            };
            if let Some(m) = &modes {
                hestia::server::grant_modes::Modes::parse(m).map_err(|e| anyhow::anyhow!("--mode: {e}"))?;
            }
            hestia::gate_cli::scope_peer_decide(&endpoint, &as_member, &request_id, decision,
                                                grant_path, recursive, modes, &reason)
        }
        Command::Scope(ScopeCmd::Withdraw { request_id, reason, as_member, endpoint }) => {
            hestia::gate_cli::scope_withdraw(&endpoint, &as_member, &request_id, &reason)
        }
        Command::Scope(ScopeCmd::Escalate { refusal_id, reason, as_member, endpoint }) => {
            hestia::gate_cli::scope_escalate(&endpoint, &as_member, &refusal_id, &reason)
        }
        Command::Scope(ScopeCmd::Pending { json, as_member, endpoint }) => {
            hestia::gate_cli::scope_pending(&endpoint, as_member, "role:constellation:member", json)
        }
        Command::Mesh { args } => std::process::exit(hestia::mesh_cli::run(&args)),
        Command::Gate { cmd, endpoint, asserted_id, role } => {
            use hestia::gate_cli;
            match cmd {
                // Both sides kept: main added `--json` to pending (#684), this branch
                // added `--wait` to poll. They are orthogonal flags on different verbs.
                GateCmd::Pending { json } => {
                    gate_cli::pending(&endpoint, asserted_id, &role, json)
                }
                GateCmd::Appeal { deny_hash, reason } => match asserted_id {
                    Some(who) => gate_cli::gate_appeal(&endpoint, &who, &role, &deny_hash, &reason),
                    None => anyhow::bail!(
                        "hestia gate appeal needs --as <member>: the appeal is filed as that member, and the daemon checks that the deny matches it"
                    ),
                },
                GateCmd::Appeals { json } => {
                    gate_cli::appeals(&endpoint, asserted_id, &role, json)
                }
                GateCmd::Poll { escalation_id, wait } => {
                    gate_cli::poll(&endpoint, &escalation_id, asserted_id, &role, wait)
                }
                GateCmd::Escalate { refusal_id, reason } => match asserted_id {
                    Some(who) => gate_cli::gate_escalate(&endpoint, &who, &role, &refusal_id, &reason),
                    None => anyhow::bail!(
                        "hestia gate escalate needs --as <member>: only the member the gate refused may escalate its refusal"
                    ),
                },
                GateCmd::Lookup { request_key } => {
                    gate_cli::lookup(&endpoint, &request_key, asserted_id, &role)
                }
                GateCmd::Approve { escalation_id, reason } => gate_cli::arbitrate(
                    &endpoint, &escalation_id, true, Some(reason), asserted_id, &role,
                ),
                GateCmd::Deny { escalation_id, reason } => gate_cli::arbitrate(
                    &endpoint, &escalation_id, false, reason, asserted_id, &role,
                ),
                GateCmd::Ratify { key, reason, paths, json } => {
                    gate_cli::ratify(&endpoint, &key, &reason, &paths, json)
                }
                GateCmd::Corroborate { escalation_id, stance, argument } => {
                    gate_cli::corroborate(&endpoint, &escalation_id, &stance, argument, asserted_id, &role)
                }
            }
        }
        Command::ChainSigning { cmd, endpoint, key } => match cmd {
            ChainSigningCmd::Status { json } => hestia::chain_signing_cli::status(&endpoint, &key, json),
            ChainSigningCmd::Activate { confirm_chain_id, min_prefix_len, reason, cosign_key, backup_verified } => {
                let answer = hestia::chain_signing_cli::activate(&hestia::chain_signing_cli::ActivateArgs {
                    endpoint: &endpoint,
                    key_path: &key,
                    cosign_keys: &cosign_key,
                    reason: &reason,
                    confirm_chain_id: &confirm_chain_id,
                    min_prefix_len,
                    backup_verified,
                })?;
                hestia::chain_signing_cli::report(&answer);
                Ok(())
            }
        },
        Command::Channel { cmd, endpoint, key } => match cmd {
            ChannelCmd::Answer { outbox_id } => hestia::member_cli::channel_answer(&endpoint, &key, outbox_id),
            ChannelCmd::Bind { member, channel_id, recipient_class, address, adapter, reason } => {
                hestia::member_cli::channel_bind(&endpoint, &key, &member, &channel_id, &recipient_class,
                                                 &adapter, &address, &reason)
            }
            ChannelCmd::Outbox { limit } => hestia::member_cli::channel_outbox(&endpoint, &key, limit),
        },
        Command::Member { cmd, endpoint, key } => match cmd {
            MemberCmd::Retire { plugin_id, reason, r#ref, confirm_active } => {
                hestia::member_cli::retire(&endpoint, &key, &plugin_id, &reason, &r#ref, confirm_active)
            }
            MemberCmd::Reinstate { plugin_id, reason } => {
                hestia::member_cli::reinstate(&endpoint, &key, &plugin_id, &reason)
            }
        },
        Command::Vault(v) => match v {
            VaultCmd::List => cmd_vault_list(&home),
            VaultCmd::Get { name } => cmd_vault_get(&home, &name),
            VaultCmd::Add {
                name,
                scope,
                tag,
                allowed_consumers,
                consumer_only,
                present_to,
                present_audience,
                present_disclose,
                present_max_uses,
            } => cmd_vault_add(
                &home, &name, scope, tag, allowed_consumers, consumer_only,
                present_to, present_audience, present_disclose, present_max_uses,
            ),
            VaultCmd::Remove { name } => cmd_vault_remove(&home, &name),
        },
        Command::Policy(p) => match p {
            PolicyCmd::Show => cmd_policy_show(&home),
            PolicyCmd::List => cmd_policy_list(),
            PolicyCmd::Set { preset } => cmd_policy_set(&home, &preset),
            PolicyCmd::Test { tool, target } => cmd_policy_test(&home, &tool, &target),
            PolicyCmd::Override { rule_id, decision, disable, enable, clear } => {
                cmd_policy_override(&home, &rule_id, decision, disable, enable, clear)
            }
            PolicyCmd::AddRule { name, decision, category, tool, command, targets, priority, role } => {
                cmd_policy_add_rule(&home, &name, &decision, category, tool, command, targets, priority, role)
            }
            PolicyCmd::RmRule { id, role } => cmd_policy_rm_rule(&home, &id, role),
        },
        Command::Delegate(d) => match d {
            DelegateCmd::AgentId { plugin_id } => cmd_delegate_agent_id(&home, &plugin_id),
            DelegateCmd::Grant { agent, role, action, expires } => {
                cmd_delegate_grant(&home, &agent, role, action, expires)
            }
            DelegateCmd::List => cmd_delegate_list(&home),
            DelegateCmd::Revoke { id } => cmd_delegate_revoke(&home, &id),
        },
        Command::Witness(w) => match w {
            WitnessCmd::Attest { subject_lct_id, r#as, target, out } => {
                cmd_witness_attest(&home, &subject_lct_id, r#as.as_deref(), &target, out)
            }
            WitnessCmd::Onboard { plugin_id, target } => {
                cmd_witness_onboard(&home, &plugin_id, &target)
            }
            WitnessCmd::Confer {
                subject_lct_id,
                role,
                attestations,
                witness_lcts,
                context,
                dry_run,
            } => cmd_witness_confer(
                &home,
                &subject_lct_id,
                &role,
                &attestations,
                &witness_lcts,
                context.as_deref(),
                dry_run,
            ),
        },
        Command::Lct(l) => match l {
            LctCmd::Publish { dry_run: _, send } => cmd_lct_publish(&home, send),
            LctCmd::Relay { file, as_member, dry_run: _, send } => {
                cmd_lct_relay(&home, &file, as_member, send)
            }
        },
        Command::Hub(h) => match h {
            HubCmd::Connect { url } => cmd_hub_connect(&home, &url),
            HubCmd::List => cmd_hub_list(&home),
            HubCmd::Show { target } => cmd_hub_show(&home, &target),
            HubCmd::Disconnect { target } => cmd_hub_disconnect(&home, &target),
            HubCmd::Join { target, name } => cmd_hub_join(&home, &target, name),
            HubCmd::SetMemberKey { target, channel_key, member_lct } => {
                cmd_hub_set_member_key(&home, &target, channel_key, member_lct)
            }
            HubCmd::SendSecret { to, pair, file, target } => {
                cmd_hub_send_secret(&home, to, pair, file.as_deref(), &target)
            }
            HubCmd::Notify { peer, kind, pointer, target } => {
                cmd_hub_notify(&home, &peer, &kind, &pointer, &target)
            }
            HubCmd::Notifications { target } => cmd_hub_notifications(&home, &target),
            HubCmd::PairRequest { to, purpose, target } => {
                cmd_hub_pair_request(&home, to, &purpose, &target)
            }
            HubCmd::PairConfirm { pair_id, target } => {
                cmd_hub_pair_confirm(&home, pair_id, &target)
            }
            HubCmd::PairList => cmd_hub_pair_list(&home),
            HubCmd::PairRevoke { pair_id, reason, target } => {
                cmd_hub_pair_revoke(&home, pair_id, reason, &target)
            }
            HubCmd::RecvSecrets { pair_id, target } => {
                cmd_hub_recv_secrets(&home, pair_id, &target)
            }
            HubCmd::ReceiverBind {
                child, target, member_lct, channel_key, parent, reason
            } => {
                cmd_receiver_bind(
                    &home, &child, &target, member_lct, channel_key,
                    parent.as_deref(), &reason,
                )
            }
            HubCmd::ReceiverUnbind { child } => cmd_receiver_unbind(&home, &child),
            HubCmd::ReceiverRouterJoin {
                target, name, parent, reason
            } => cmd_receiver_router_join(
                &home, &target, &name, parent.as_deref(), &reason,
            ),
            HubCmd::ReceiverRouterBind {
                target, member_lct, channel_key, parent, reason
            } => cmd_receiver_router_bind(
                &home, &target, member_lct, channel_key, parent.as_deref(), &reason,
            ),
            HubCmd::ReceiverRouterCertify { target, parent, out } => {
                cmd_receiver_router_certify(
                    &home, &target, parent.as_deref(), out.as_deref(),
                )
            }
            HubCmd::ReceiverNeighbor {
                next_hop, interface, peer_certificate, reason
            } => cmd_receiver_neighbor(
                &home, &next_hop, interface, &peer_certificate, &reason,
            ),
            HubCmd::ReceiverAlias {
                legacy_address, destination_lct, reason
            } => cmd_receiver_alias(
                &home, &legacy_address, &destination_lct, &reason,
            ),
            HubCmd::ReceiverAliasAuthority {
                legacy_address, authority, reason, parity_limit, min_matches, parent
            } => cmd_receiver_alias_authority(
                &home,
                &legacy_address,
                &authority,
                &reason,
                parity_limit,
                min_matches,
                parent.as_deref(),
            ),
            HubCmd::ReceiverCutoverCheck {
                legacy_address, limit, min_matches, parent
            } => cmd_receiver_cutover_check(
                &home,
                &legacy_address,
                limit,
                min_matches,
                parent.as_deref(),
            ),
            HubCmd::ReceiverUnalias { legacy_address } => {
                cmd_receiver_unalias(&home, &legacy_address)
            }
            HubCmd::ReceiverShadow { legacy_address, parent } => {
                cmd_receiver_shadow(&home, &legacy_address, parent.as_deref())
            }
            HubCmd::ReceiverParity { limit } => {
                cmd_receiver_parity(&home, limit)
            }
            HubCmd::ReceiverSend {
                from_member, destination_lct, kind, pointer, operation_id, parent
            } => cmd_receiver_send(
                &home,
                &from_member,
                &destination_lct,
                &kind,
                &pointer,
                &operation_id,
                parent.as_deref(),
            ),
            HubCmd::ReceiverRoute { destination, next_hop, metric, reason } => {
                cmd_receiver_route(&home, &destination, &next_hop, metric, &reason)
            }
            HubCmd::ReceiverDefault { next_hop, clear, reason } => {
                cmd_receiver_default(&home, next_hop.as_deref(), clear, &reason)
            }
            HubCmd::ReceiverRoutes => cmd_receiver_routes(&home),
            HubCmd::ReceiverDrain { parent } => cmd_receiver_drain(&home, parent.as_deref()),
        },
        Command::Constellation(c) => match c {
            ConstellationCmd::Add { name, device_type } => cmd_constellation_add(&home, &name, &device_type),
            ConstellationCmd::AddRemote { lct_id, name, device_type, target } => {
                cmd_constellation_add_remote(&home, &lct_id, &name, &device_type, &target)
            }
            ConstellationCmd::List => cmd_constellation_list(&home),
            ConstellationCmd::Remove { id } => cmd_constellation_remove(&home, &id),
            ConstellationCmd::Proof => cmd_constellation_proof(&home),
            ConstellationCmd::Enroll { id, all, target } => {
                cmd_constellation_enroll(&home, id.as_deref(), all, &target)
            }
            ConstellationCmd::Revoke { id, target } => {
                cmd_constellation_revoke_device(&home, &id, &target)
            }
            ConstellationCmd::Enrolled { target } => cmd_constellation_enrolled(&home, &target),
            ConstellationCmd::Present { all, devices, remote, target } => {
                if remote {
                    cmd_constellation_present_remote(&home, &target)
                } else {
                    cmd_constellation_present(&home, all, &devices, &target)
                }
            }
            ConstellationCmd::ServeOwner { lct_id, remove } => {
                cmd_constellation_serve_owner(&home, &lct_id, remove)
            }
            ConstellationCmd::ServeOwners => cmd_constellation_serve_owners(&home),
            ConstellationCmd::CosignServe { once, target } => {
                cmd_constellation_cosign_serve(&home, once, &target)
            }
        },
        Command::Profile(p) => match p {
            ProfileCmd::Name { name } => cmd_profile_name(&home, &name),
            ProfileCmd::Bio { bio } => cmd_profile_bio(&home, &bio),
            ProfileCmd::Add { platform, url, visibility, label } => {
                cmd_profile_add(&home, &platform, &url, &visibility, label.as_deref())
            }
            ProfileCmd::List { tier } => cmd_profile_list(&home, tier.as_deref()),
            ProfileCmd::Remove { id } => cmd_profile_remove(&home, &id),
            ProfileCmd::Present { tier } => cmd_profile_present(&home, &tier),
            ProfileCmd::Push { target } => cmd_profile_push(&home, &target),
        },
    }
}

fn resolve_home(cli: &Cli) -> AnyResult<PathBuf> {
    if let Some(h) = &cli.home {
        return Ok(h.clone());
    }
    default_hestia_home().context("could not resolve hestia home directory")
}

/// Before using a Windows home, remove inherited access at its root and verify the whole tree.
/// Existing explicit grants survive parent ACL changes, and protected child directories may not
/// inherit at all: refuse those exceptions (and reparse points), including an unused .passphrase.
/// Every accepted directory must pass owner-only access to future children. Unix is unchanged.
fn restrict_home_on_windows(home: &std::path::Path) -> AnyResult<()> {
    #[cfg(windows)]
    hestia::fsperm::restrict_private_tree(home)
        .with_context(|| format!("restricting {} to its owner", home.display()))?;
    let _ = home;
    Ok(())
}

/// Read `$HESTIA_HOME/.passphrase` without putting its value in the daemon environment.
fn read_passphrase_file(home: &std::path::Path) -> AnyResult<Option<String>> {
    let path = home.join(".passphrase");
    if !path.exists() {
        return Ok(None);
    }
    // Windows: refuse a passphrase another account can read. After restrict_home_on_windows the file
    // inherits owner-only, unless it carries its own explicit grant to someone else (hestia #342).
    #[cfg(windows)]
    if !hestia::fsperm::is_private(&path).with_context(|| format!("checking {}", path.display()))? {
        anyhow::bail!(
            "{} is readable by accounts other than this one; refusing to unlock the vault with it. \
             Remove its extra permissions (icacls \"{}\" /reset, then restart) or delete it and \
             use HESTIA_PASSPHRASE.",
            path.display(),
            path.display()
        );
    }
    let pp = std::fs::read_to_string(&path)
        .with_context(|| format!("reading {}", path.display()))?
        .trim_end_matches(&['\r', '\n'][..])
        .to_string();
    if pp.is_empty() {
        anyhow::bail!("{} is empty", path.display());
    }
    Ok(Some(pp))
}

/// The daemon's passphrase: `HESTIA_PASSPHRASE`, then `$HESTIA_HOME/.passphrase` read
/// in-process, then the TTY. ONLY `cmd_serve` may call this. The file exists on every
/// installed seat, so reading it in the shared `prompt_passphrase` let any same-UID
/// CLI call (`vault get`, `vault remove`, `policy set`) unlock the vault with no env
/// and no TTY (hestia#1587 hold; pinned by tests/passphrase_file_is_serve_only.rs).
fn serve_passphrase(home: &std::path::Path, prompt: &str) -> AnyResult<String> {
    if std::env::var_os("HESTIA_PASSPHRASE").is_none() {
        if let Some(pp) = read_passphrase_file(home)? {
            return Ok(pp);
        }
    }
    prompt_passphrase(prompt)
}

/// Resolve a passphrase. Order:
/// 1. `HESTIA_PASSPHRASE` env var (for automation; not recommended for daily use)
/// 2. Prompt the TTY via rpassword
///
/// Never reads `.passphrase`: a CLI command needs env or a human (see `serve_passphrase`).
fn prompt_passphrase(prompt: &str) -> AnyResult<String> {
    if let Ok(pp) = std::env::var("HESTIA_PASSPHRASE") {
        if pp.is_empty() {
            anyhow::bail!("HESTIA_PASSPHRASE is set but empty");
        }
        return Ok(pp);
    }
    let pp = rpassword::prompt_password(prompt).context("reading passphrase")?;
    if pp.is_empty() {
        anyhow::bail!("passphrase must not be empty");
    }
    Ok(pp)
}

fn prompt_passphrase_with_confirmation() -> AnyResult<String> {
    // If env var is set, skip confirmation (automation path)
    if let Ok(pp) = std::env::var("HESTIA_PASSPHRASE") {
        if !pp.is_empty() {
            return Ok(pp);
        }
    }
    let first = rpassword::prompt_password("New passphrase: ")
        .context("reading passphrase")?;
    if first.is_empty() {
        anyhow::bail!("passphrase must not be empty");
    }
    let second = rpassword::prompt_password("Confirm: ").context("reading confirmation")?;
    if first != second {
        anyhow::bail!("passphrases do not match");
    }
    Ok(first)
}

/// Resolve a credential value. Order:
/// 1. `HESTIA_SECRET` env var (for automation)
/// 2. Prompt the TTY via rpassword
fn prompt_secret() -> AnyResult<String> {
    if let Ok(s) = std::env::var("HESTIA_SECRET") {
        if s.is_empty() {
            anyhow::bail!("HESTIA_SECRET is set but empty");
        }
        return Ok(s);
    }
    let s = rpassword::prompt_password("Credential value: ").context("reading credential")?;
    if s.is_empty() {
        anyhow::bail!("credential value must not be empty");
    }
    Ok(s)
}

// ---- commands -------------------------------------------------------------

fn cmd_init(home: &std::path::Path, force: bool, ai: bool) -> AnyResult<()> {
    std::fs::create_dir_all(home).with_context(|| format!("creating {}", home.display()))?;
    restrict_home_on_windows(home)?;
    let path = vault_path(home);
    if path.exists() && !force {
        anyhow::bail!(
            "vault already exists at {}\n\
             use --force to overwrite (DESTRUCTIVE — existing credentials will be lost)",
            path.display()
        );
    }

    if ai {
        println!("Initializing Hestia in AI-autonomous mode at {}", home.display());
    } else {
        println!("Initializing Hestia at {}", home.display());
    }
    let passphrase = prompt_passphrase_with_confirmation()?;

    let mut vault = if force {
        Vault::init_force(path.clone(), passphrase)?
    } else {
        Vault::init(path.clone(), passphrase)?
    };

    // §5.1 — the FIRST RUN mints the local society + sovereign identity, so `init`
    // produces a WORKING node rather than an empty vault. Legion's cold run
    // (2026-07-24) ran `init` then `info` and saw NO identity, because the society was
    // minted lazily on first `serve`. `load_or_mint` is idempotent and uses the SAME
    // anchor the daemon uses at serve (`server/state.rs`), so this mints exactly the
    // identity serve will later load — eager, never divergent.
    let anchor = "lct:web4:hestia:sovereign:phase1-placeholder";
    let sovereign = hestia::sovereign::Sovereign::load_or_mint(&mut vault, anchor);
    hestia::role_registry::load_or_mint_registry(&mut vault, anchor, &sovereign.lct_id());

    // "✓ minted" below is a ROUND-TRIP fact, not an intent: both mint paths
    // warn-and-continue on a failed vault write, so re-read the sovereign doc and
    // only announce (and project into the clear) an identity the vault actually
    // holds. On failure the node still works — the first `serve` re-mints the
    // durable identity and heals the projection — but init must not print a
    // durable-sounding claim, or write a public artifact, for an ephemeral one.
    if hestia::sovereign::Sovereign::persisted_lct_id(&vault).as_deref()
        == Some(sovereign.lct_id().as_str())
    {
        println!("✓ Local society + sovereign identity minted");
        println!("  Sovereign LCT: {}", sovereign.lct_id());

        // A CLEARTEXT, public-only identity artifact so a LOCKED node can self-identify —
        // `info` reads it without the vault passphrase, and it is what a hub needs to answer
        // `/.well-known` before unlock (the hub's clear tier-0 `public-identity.json`, web4 #355–357).
        // PUBLIC DATA ONLY: the LCT id is a shareable identifier derived from the public key; the
        // keypair stays sealed in the vault and never touches this file.
        let pub_identity = serde_json::json!({
            "sovereign_lct": sovereign.lct_id(),
            "minted_by": concat!("hestia ", env!("CARGO_PKG_VERSION")),
        });
        let pub_path = home.join("public-identity.json");
        std::fs::write(&pub_path, serde_json::to_vec_pretty(&pub_identity)?)
            .with_context(|| format!("writing {}", pub_path.display()))?;
    } else {
        eprintln!(
            "[init] WARNING: sovereign identity did not persist to the vault — \
             ephemeral this run; the first `hestia serve` mints the durable identity \
             and publishes the public projection"
        );
    }

    if ai {
        let kp = web4_core::crypto::KeyPair::generate();
        let lct_id = uuid::Uuid::new_v4();
        let pub_hex = kp.verifying_key().to_hex();

        vault.add(VaultEntry::new("ai_identity_lct_id", lct_id.to_string())
            .with_tags(vec!["identity".into(), "ai".into()]))?;
        vault.add(VaultEntry::new("ai_identity_pubkey", pub_hex.clone())
            .with_tags(vec!["identity".into(), "ai".into()]))?;

        // Store private key bytes hex-encoded
        let secret_hex: String = kp.secret_key_bytes().iter()
            .map(|b| format!("{:02x}", b))
            .collect();
        vault.add(VaultEntry::new("ai_identity_secret", secret_hex)
            .with_tags(vec!["identity".into(), "ai".into(), "secret".into()]))?;

        println!("✓ AI identity generated:");
        println!("  LCT ID:     {lct_id}");
        println!("  Public key:  {pub_hex}");
    }

    println!("✓ Vault created at {}", path.display());
    Ok(())
}

/// Whether `bind` targets a loopback interface (safe to serve without auth).
/// Non-loopback binds (0.0.0.0, ::, LAN/tailnet IPs) expose the unauthenticated
/// REST surface off-device and are refused unless explicitly allowed.
fn bind_is_loopback(bind: &str) -> bool {
    if let Ok(sa) = bind.parse::<std::net::SocketAddr>() {
        return sa.ip().is_loopback();
    }
    // Non-literal host (e.g. "localhost:7711") — only "localhost" is loopback.
    let host = bind.rsplit_once(':').map(|(h, _)| h).unwrap_or(bind);
    host.trim_start_matches('[').trim_end_matches(']').eq_ignore_ascii_case("localhost")
}

fn cmd_serve(
    home: &std::path::Path,
    bind: &str,
    allow_remote: bool,
    callback: bool,
    unix: Option<std::path::PathBuf>,
    refuse_tcp_sessions: bool,
) -> AnyResult<()> {
    // Default-refuse off-device binds: the daemon's REST surface
    // (/api/vault, /api/policy, /api/chain, ...) is unauthenticated, so a
    // non-loopback bind hands it to anything that can route to the port.
    // Off-device access belongs on a paired, sealed channel — not an open bind.
    if !allow_remote && !bind_is_loopback(bind) {
        anyhow::bail!(
            "refusing to bind a non-loopback address ({bind}).\n  \
             The daemon's REST surface is unauthenticated; binding off-device \
             exposes the full vault/policy/chain API to anything that can reach \
             the port (tailnet membership is not authorization).\n  \
             The phone/other devices should join your constellation and talk \
             over a sealed channel, not dial an open REST port.\n  \
             If you really mean it, pass --allow-remote (NOT recommended)."
        );
    }
    if !bind_is_loopback(bind) {
        // allow_remote was set — proceed, but make the exposure loud.
        eprintln!(
            "WARNING: serving the UNAUTHENTICATED REST surface on a non-loopback \
             address ({bind}) via --allow-remote. Anything that can route to this \
             port has full vault/policy/chain access."
        );
    }
    // Before the passphrase, the vault and the chain replay: a socket that could never identify
    // a second uid fails the start in a moment, with the reason, like a bind failure (#1789).
    if unix.is_some() {
        hestia::server::peer_cred::refuse_unix_where_peer_uids_are_hidden(home)?;
    }

    let path = hestia::vault::vault_path(home);
    if !path.exists() {
        anyhow::bail!(
            "no vault at {} — run `hestia init` first",
            path.display()
        );
    }
    restrict_home_on_windows(home)?;
    let passphrase = serve_passphrase(home, "Vault passphrase: ")?;
    let vault = hestia::Vault::open(path, passphrase.clone())?;
    println!("Vault unlocked. Starting Hestia MCP server on {bind}...");

    // Write endpoint discovery file so plugins can find us
    let endpoint_file = home.join("endpoint");
    let endpoint_url = format!("http://{}/mcp", bind);
    if let Err(e) = std::fs::write(&endpoint_file, &endpoint_url) {
        tracing::warn!("failed to write endpoint discovery file: {e}");
    }

    let callback_kp = if callback {
        println!("Sovereign callback enabled at /callback");
        Some(web4_core::crypto::KeyPair::generate())
    } else {
        None
    };

    // Group commit (storage::durability): if a witness-chain fsync ever fails, the outcome of
    // every unacknowledged entry is unknown and memory may be ahead of the chain. Exit non-zero
    // so systemd (Restart=on-failure) restarts the daemon and state is rebuilt from the chain.
    // The short grace lets in-flight waiters receive their `hestia.not_durable` replies.
    hestia::storage::durability::set_fatal_hook(Box::new(|why: &str| {
        eprintln!("[hestia] exiting for restart: witness chain durability lost ({why})");
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(2));
            std::process::exit(75);
        });
    }));
    let state = hestia::server::build_state(vault, home, &passphrase)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("building tokio runtime")?;
    if refuse_tcp_sessions {
        println!("Sessions are handed out only over the unix socket (--refuse-tcp-sessions).");
        runtime.block_on(async { state.lock().await.refuse_tcp_sessions = true });
    }
    runtime.block_on(hestia::server::serve_with_options(state, bind, callback_kp, unix))?;

    // Cleanup
    let _ = std::fs::remove_file(&endpoint_file);
    Ok(())
}

fn cmd_info(home: &std::path::Path) -> AnyResult<()> {
    let path = vault_path(home);
    println!("hestia home: {}", home.display());
    println!("vault file:  {}", path.display());
    println!(
        "vault exists: {}",
        if path.exists() { "yes" } else { "no — run `hestia init`" }
    );
    if path.exists() {
        let meta = std::fs::metadata(&path).context("reading vault metadata")?;
        println!("vault size:  {} bytes", meta.len());
    }
    // Identity from the cleartext public artifact — no passphrase, no unlock. Legion's cold
    // run (2026-07-24) read this command's output as "no identity" because there was nothing
    // to read; `init` now writes `public-identity.json` and this surfaces it.
    let pub_path = home.join("public-identity.json");
    match std::fs::read(&pub_path) {
        Ok(bytes) => match serde_json::from_slice::<serde_json::Value>(&bytes) {
            Ok(v) => match v.get("sovereign_lct").and_then(|x| x.as_str()) {
                Some(lct) => println!("sovereign identity: {lct}"),
                None => println!("sovereign identity: (public-identity.json present but unparseable)"),
            },
            Err(_) => println!("sovereign identity: (public-identity.json unreadable)"),
        },
        Err(_) if path.exists() => {
            // Do NOT advise re-running `init` here: it refuses an existing vault
            // (and --force is destructive). The identity may already live sealed in
            // the vault; one `serve` publishes it via the self-healing projection.
            println!("sovereign identity: (not yet published — serve once to project it from the vault)")
        }
        Err(_) => println!("sovereign identity: (none — run `hestia init`)"),
    }
    Ok(())
}

fn cmd_vault_list(home: &std::path::Path) -> AnyResult<()> {
    let vault = open_vault(home)?;
    if vault.is_empty() {
        println!("(vault is empty — add credentials with `hestia vault add <name>`)");
        return Ok(());
    }
    for name in vault.list() {
        let entry = vault.get(name).unwrap();
        let scope = if entry.scope.is_empty() {
            "*".to_string()
        } else {
            entry.scope.join(",")
        };
        let consumers = if entry.allowed_consumers.is_empty() {
            "(none)".to_string()
        } else {
            entry.allowed_consumers.join(",")
        };
        println!("{name}  scope=[{scope}]  consumers=[{consumers}]");
    }
    Ok(())
}

fn cmd_vault_get(home: &std::path::Path, name: &str) -> AnyResult<()> {
    let vault = open_vault(home)?;
    let entry = vault
        .get(name)
        .ok_or_else(|| anyhow::anyhow!("credential '{name}' not found"))?;
    // Print only the value (so the CLI can be used in shell pipelines)
    println!("{}", entry.secret);
    Ok(())
}

fn vault_rules_for_add(
    consumer_only: bool,
    allowed_consumers: &[String],
    present_to: &[String],
    present_audience: Option<&str>,
    present_disclose: Option<&str>,
    present_max_uses: Option<u32>,
) -> AnyResult<(hestia::vault::rules::ReleaseRule, Option<hestia::vault::rules::PresentationRule>)> {
    use hestia::vault::rules::{Disclosure, PresentationAudience, PresentationRule, ReleaseRule};

    let release = if consumer_only || allowed_consumers.is_empty() {
        ReleaseRule::ConsumerOnly
    } else {
        ReleaseRule::Holders { principals: allowed_consumers.to_vec() }
    };
    let presentation = if present_to.is_empty() {
        if present_disclose.is_some() || present_max_uses.is_some() {
            anyhow::bail!(
                "--present-disclose / --present-max-uses require --present-to; without a stated \
                 audience the presentation rule stays unrecorded (presenting escalates to you)"
            );
        }
        None
    } else {
        let audience = match present_audience {
            Some("fixed") => {
                if present_to.len() != 1 {
                    anyhow::bail!("--present-audience fixed requires exactly one --present-to")
                }
                PresentationAudience::Fixed { verifier: present_to[0].clone() }
            }
            Some("any-of") => PresentationAudience::AnyOf { verifiers: present_to.to_vec() },
            Some(other) => anyhow::bail!(
                "--present-audience must be fixed|any-of, got '{other}'"
            ),
            None if present_to.len() == 1 => {
                PresentationAudience::Fixed { verifier: present_to[0].clone() }
            }
            None => anyhow::bail!(
                "multiple verifiers require --present-audience fixed|any-of; cardinality does not choose the audience mode"
            ),
        };
        let disclose = match present_disclose {
            None | Some("derived") => Disclosure::Derived,
            Some("nothing") => Disclosure::Nothing,
            Some("full") => Disclosure::FullSecret,
            Some(other) => anyhow::bail!(
                "--present-disclose must be nothing|derived|full, got '{other}'"
            ),
        };
        Some(PresentationRule { audience, disclose, max_uses: present_max_uses })
    };
    Ok((release, presentation))
}

/// The `release rule:` line `hestia vault add` prints.
///
/// `exposed` is the runtime read condition, not the recorded rule: `tool_vault_get` skips the
/// consumer check for an empty `allowed_consumers` list (HST-001), and nothing reads `release`
/// yet. A recorded rule on such a row is intent only, so the line must not read as protection.
fn release_rule_line(recorded: bool, exposed: bool) -> String {
    let rule = if recorded { "recorded" } else { "unrecorded (legacy consumer list decides)" };
    if exposed {
        format!(
            "{rule} — NOT ENFORCED: the consumer list is empty, so this entry is EXPOSED \
             (readable by ANY attributed caller, HST-001); pass --consumer to restrict it"
        )
    } else {
        rule.to_string()
    }
}

#[allow(clippy::too_many_arguments)]
fn cmd_vault_add(
    home: &std::path::Path,
    name: &str,
    scope: Vec<String>,
    tag: Vec<String>,
    allowed_consumers: Vec<String>,
    consumer_only: bool,
    present_to: Vec<String>,
    present_audience: Option<String>,
    present_disclose: Option<String>,
    present_max_uses: Option<u32>,
) -> AnyResult<()> {
    let (release, presentation) = vault_rules_for_add(
        consumer_only,
        &allowed_consumers,
        &present_to,
        present_audience.as_deref(),
        present_disclose.as_deref(),
        present_max_uses,
    )?;

    let mut vault = open_vault(home)?;
    let secret = prompt_secret()?;
    let mut entry = VaultEntry::new(name, secret)
        .with_scope(scope)
        .with_tags(tag)
        .with_consumers(allowed_consumers);
    entry = entry.with_release_rule(release);
    if let Some(p) = presentation {
        entry = entry.with_presentation_rule(p);
    }
    let recorded_release = entry.release.is_some();
    let recorded_present = entry.presentation.is_some();
    let exposed = entry.allowed_consumers.is_empty();
    vault.add(entry)?;
    println!("✓ Added '{name}' to vault");
    println!("  release rule:      {}", release_rule_line(recorded_release, exposed));
    println!(
        "  presentation rule: {}",
        if recorded_present { "recorded" } else { "UNRECORDED — presenting escalates to you (§7.1)" }
    );
    Ok(())
}

#[cfg(test)]
mod vault_add_tests {
    use super::*;
    use hestia::vault::rules::{PresentationAudience, ReleaseRule};

    #[test]
    fn no_explicit_consumer_or_presenter_records_consumer_only_without_changing_exposed_runtime() {
        let (release, presentation) = vault_rules_for_add(false, &[], &[], None, None, None).unwrap();
        assert_eq!(release, ReleaseRule::ConsumerOnly);
        assert!(presentation.is_none(), "an unstated presenter escalates rather than publishing");
        let entry = VaultEntry::new("k", "s")
            .with_release_rule(release)
            .with_consumers(Vec::new());
        assert!(!entry.allows("claude-code"));
        assert!(!entry.allows("kimi-code"),
                "allows is deny-all for an empty list, but tool_vault_get releases that row as exposed; the real read control pins the distinction");
    }

    #[test]
    fn explicit_consumers_keep_their_exact_legacy_list_outcome() {
        let consumers = vec!["claude-code".to_string()];
        let (release, presentation) = vault_rules_for_add(false, &consumers, &[], None, None, None).unwrap();
        assert_eq!(release, ReleaseRule::Holders { principals: consumers.clone() });
        assert!(presentation.is_none());
        let entry = VaultEntry::new("k", "s")
            .with_release_rule(release)
            .with_consumers(consumers);
        assert!(entry.allows("claude-code"));
        assert!(!entry.allows("kimi-code"));
    }

    #[test]
    fn audience_mode_is_explicit_and_capped_fixed_is_not_self_sufficient() {
        let verifiers = vec!["hub-a".to_string(), "hub-b".to_string()];
        assert!(vault_rules_for_add(false, &[], &verifiers, None, None, None).is_err());
        let (_, any_of) = vault_rules_for_add(
            false, &[], &verifiers, Some("any-of"), None, None,
        ).unwrap();
        let any_of = any_of.unwrap();
        assert!(matches!(any_of.audience, PresentationAudience::AnyOf { .. }));
        assert!(!any_of.is_self_sufficient());

        let verifier = vec!["github.com".to_string()];
        let (_, capped) = vault_rules_for_add(
            false, &[], &verifier, Some("fixed"), None, Some(1),
        ).unwrap();
        assert!(!capped.unwrap().is_self_sufficient());
        let (_, uncapped) = vault_rules_for_add(
            false, &[], &verifier, Some("fixed"), None, None,
        ).unwrap();
        assert!(uncapped.unwrap().is_self_sufficient());
    }

    #[test]
    fn an_exposed_add_does_not_report_its_release_rule_as_protection() {
        let exposed = release_rule_line(true, true);
        assert!(exposed.contains("EXPOSED"), "an empty consumer list must be named: {exposed}");
        assert!(exposed.contains("NOT ENFORCED"), "a recorded rule nothing reads is intent only: {exposed}");
        assert!(release_rule_line(false, true).contains("EXPOSED"));
        // Negative control: a restricted row gets no exposure warning.
        assert_eq!(release_rule_line(true, false), "recorded");
        assert!(!release_rule_line(false, false).contains("EXPOSED"));
    }
}

fn cmd_vault_remove(home: &std::path::Path, name: &str) -> AnyResult<()> {
    let mut vault = open_vault(home)?;
    vault.remove(name)?;
    println!("✓ Removed '{name}' from vault");
    Ok(())
}

#[derive(clap::Subcommand, Debug)]
enum WitnessCmd {
    /// Sign an Existence attestation over a subject LCT, as this constellation's
    /// pinned hub member, using the hub connection's OPERATIONAL signing key
    /// (the registry-resolvable channel key — W1). Prints the attestation JSON
    /// (or writes it to --out) for a conferral flow to collect toward a birth
    /// quorum. This constellation is one of the >=3 witnesses.
    Attest {
        /// Canonical LCT id of the subject being witnessed (lct:web4:...).
        subject_lct_id: String,
        /// Witness AS this member (its LCT's canonical mb32 id is recorded as the
        /// witness id — concord ruling (B)). The member must have a vouched
        /// witnessing key (`hestia witness onboard <plugin_id>`). Omit for the
        /// legacy `lct:web4:member:{uuid}` form.
        #[arg(long)]
        r#as: Option<String>,
        /// Hub URL or connection UUID whose pinned key signs (default: the sole
        /// connection, or error if ambiguous).
        #[arg(long, default_value = "")]
        target: String,
        /// Write the attestation JSON here instead of stdout.
        #[arg(long)]
        out: Option<String>,
    },
    /// One-time, vault-attended: vouch a member's OPERATIONAL witnessing key with
    /// its custodial binding key (concord ruling (B), #540). Publishes the vouch on
    /// the member LCT so a verifier resolves the witness's signing key from the
    /// registry offline. Vouches the hub connection's channel key by default.
    Onboard {
        /// The member (plugin_id) to make a witness — its custodial LCT gets the
        /// operational-key vouch.
        plugin_id: String,
        /// Hub URL or connection UUID whose channel key is the operational key
        /// (default: the sole connection).
        #[arg(long, default_value = "")]
        target: String,
    },
    /// Confer citizenship: assemble collected Existence attestations into a birth
    /// certificate and record it in THIS society's ledger. **Fail-closed** — no
    /// ledger write unless >=3 DISTINCT witnesses resolve and verify.
    ///
    /// Witness keys resolve OFFLINE from the supplied witness LCT documents: a
    /// canonical LCT id is derived from its binding key, so a document
    /// authenticates itself and no registry round-trip is trusted. Fetch them
    /// with `curl <hub>/v1/hubs/<hub_id>/lcts/<witness_lct_id>` (a registry entry
    /// or a bare LCT document are both accepted).
    Confer {
        /// Canonical LCT id of the subject being born (lct:web4:...).
        subject_lct_id: String,
        /// Canonical LCT id of the citizen role the subject inhabits.
        #[arg(long)]
        role: String,
        /// An attestation JSON file (repeat once per witness; >=3 required).
        #[arg(long = "attestation", required = true)]
        attestations: Vec<String>,
        /// A witness LCT document/registry entry JSON file (repeat per witness).
        #[arg(long = "witness-lct", required = true)]
        witness_lcts: Vec<String>,
        /// Society-type classification recorded on the certificate.
        #[arg(long, value_parser = ["nation", "platform", "network", "organization", "ecosystem"])]
        context: Option<String>,
        /// Assess the quorum and report, WITHOUT writing to the ledger.
        #[arg(long)]
        dry_run: bool,
    },
}

fn cmd_witness_attest(
    home: &std::path::Path,
    subject_lct_id: &str,
    as_member: Option<&str>,
    target: &str,
    out: Option<String>,
) -> AnyResult<()> {
    use hestia::hub::MemberKeySource;
    // R6, BEFORE the vault: an unattended session gets the reason, not the tty-only passphrase
    // prompt, and a signature over a subject that is not a key-derived id is never made (it is
    // well-formed, signed, and can never verify, reported far away as "quorum not met").
    if let Err(why) = hestia::witness::canonical_subject_id(subject_lct_id) {
        anyhow::bail!("not attesting: {why}");
    }
    let vault = open_vault(home)?;
    let store = HubStore::load(&vault)?;
    // Resolve which connection's pinned key witnesses (the operational key the
    // registry resolves for this member — W1's autonomy constraint).
    let conn = if target.is_empty() {
        match store.connections.as_slice() {
            [only] => only,
            [] => anyhow::bail!("not connected to a hub — `hestia hub connect <url>` first"),
            _ => anyhow::bail!("multiple hub connections — pass --target <url|uuid>"),
        }
    } else if let Ok(id) = uuid::Uuid::parse_str(target) {
        store.connections.iter().find(|c| c.id == id || c.hub_lct_id == id)
            .ok_or_else(|| anyhow::anyhow!("no connection matching {target}"))?
    } else {
        store.connections.iter().find(|c| c.url == target)
            .ok_or_else(|| anyhow::anyhow!("not connected to {target}"))?
    };
    if matches!(conn.member_key_source, MemberKeySource::VaultIdentity) {
        eprintln!(
            "[witness] note: signing with the VAULT identity key. For autonomous witnessing the \
             registry-resolvable key must be operational (a channel key) — see `hestia hub set-member-key`."
        );
    }
    let keypair = member_signing_keypair(&vault, &conn.member_key_source)?;
    // Ruling (B): the witness id is the member LCT's canonical mb32 id, and the
    // member must have a vouched witnessing key so verifiers resolve the signing
    // key from the registry. Legacy `lct:web4:member:{uuid}` when `--as` is omitted.
    let witness_lct_id = match as_member {
        Some(pid) => {
            let reg = hestia::member_registry::load_members(&vault);
            let lct = reg.get(pid).ok_or_else(|| anyhow::anyhow!(
                "no member '{pid}' — mint it (a connect) then `hestia witness onboard {pid}`"))?;
            if lct.operational_key_for(web4_core::WITNESS_PURPOSE).map(|k| k != keypair.verifying_key()).unwrap_or(true) {
                eprintln!("[witness] WARNING: '{pid}' has no vouched witnessing key matching this signer \
                           — run `hestia witness onboard {pid}` first, or the attestation won't resolve");
            }
            lct.lct_id()
        }
        None => {
            eprintln!("[witness] note: legacy witness-id form; ruling (B) uses `--as <plugin_id>` \
                       for the canonical, registry-resolvable id");
            format!("lct:web4:member:{}", conn.our_lct_id)
        }
    };
    let att = hestia::witness::attest(subject_lct_id, &witness_lct_id, chrono::Utc::now(), &keypair);
    let json = serde_json::to_string_pretty(&att)?;
    match out {
        Some(path) => {
            std::fs::write(&path, &json).with_context(|| format!("writing attestation to {path}"))?;
            eprintln!("[witness] Existence attestation over {subject_lct_id} by {witness_lct_id} -> {path}");
        }
        None => println!("{json}"),
    }
    Ok(())
}

/// Read a witness LCT from a file that is EITHER a bare LCT document or a hub
/// registry entry (`{"lct_id":…,"document":{…}}`) — the natural way to obtain one
/// is `curl <hub>/v1/hubs/<id>/lcts/<witness>`, which returns the latter.
fn read_witness_lct(path: &str) -> AnyResult<web4_core::Lct> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading witness LCT {path}"))?;
    let value: serde_json::Value =
        serde_json::from_str(&text).with_context(|| format!("parsing {path} as JSON"))?;
    let doc = value.get("document").cloned().unwrap_or(value);
    serde_json::from_value(doc)
        .with_context(|| format!("{path} is neither an LCT document nor a registry entry"))
}

/// Confer citizenship — the caller `confer_citizenship` never had.
///
/// The society's ledger write is the consequential act, and it is guarded twice:
/// `build_birth_certificate` returns `None` before any side effect unless the
/// quorum holds, and this command computes a [`QuorumReport`] first so a refusal
/// says WHY. `--dry-run` stops after the report.
///
/// ```text
/// surface: hestia witness confer   act: confer citizenship (birth) — append an
///          irreversible `citizenship.conferred` record to this society's ledger
/// S: high/irreversible [construct: append_chain in ServerState::confer_citizenship]
/// R: n/a [construct: local CLI; reachability is not the basis — the vault
///    passphrase plus the witness quorum are]
/// W: pass [construct: WitnessSet::from_documents — each witness id derives from
///    its binding key, binding_proof verified, operational vouch checked against
///    that binding key; authority = the canon >=3-distinct rule in quorum_reached]
/// O: pass [construct: QuorumReport::assess and build_birth_certificate both
///    precede the single append_chain; a refusal leaves the chain bit-identical]
/// A: pass [construct: the recorded event carries the certificate AND its backing
///    attestations — evidence, not a bare verdict]
/// V: present [construct: --dry-run assesses without writing; vault-attended, so a
///    human is in the loop for every birth]
/// verdict: PASS
/// ```
#[allow(clippy::too_many_arguments)]
fn cmd_witness_confer(
    home: &std::path::Path,
    subject_lct_id: &str,
    citizen_role: &str,
    attestation_paths: &[String],
    witness_lct_paths: &[String],
    context: Option<&str>,
    dry_run: bool,
) -> AnyResult<()> {
    let birth_context: Option<web4_core::BirthContext> = match context {
        Some(c) => Some(
            serde_json::from_value(serde_json::Value::String(c.to_string()))
                .with_context(|| format!("unknown birth context {c}"))?,
        ),
        None => None,
    };

    let mut attestations = Vec::new();
    for path in attestation_paths {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading attestation {path}"))?;
        attestations.push(
            serde_json::from_str::<web4_core::Attestation>(&text)
                .with_context(|| format!("parsing attestation {path}"))?,
        );
    }

    let mut documents = Vec::new();
    for path in witness_lct_paths {
        documents.push((path.clone(), read_witness_lct(path)?));
    }
    let witnesses = hestia::witness::WitnessSet::from_documents(documents);
    for (who, why) in &witnesses.rejected {
        eprintln!("[confer] witness NOT admitted: {who}\n          {why}");
    }
    println!(
        "Admitted {} witness key(s): {}",
        witnesses.admitted().len(),
        witnesses.admitted().join(", ")
    );

    // Assess BEFORE opening the sealed state — a refusal should not require a
    // passphrase, and nothing about a failed quorum needs the ledger.
    let report = hestia::witness::QuorumReport::assess(
        subject_lct_id,
        &attestations,
        witnesses.resolver(),
    );
    println!("{}", report.explain());
    if !report.quorum_met() {
        anyhow::bail!(
            "quorum not met — no birth (fail-closed). {} of {} distinct witnesses",
            report.distinct_valid.len(),
            web4_core::BIRTH_WITNESS_QUORUM
        );
    }
    if dry_run {
        println!("--dry-run: quorum HOLDS; nothing written.");
        return Ok(());
    }

    let (vault, passphrase) = open_vault_with_passphrase(home)?;
    let state = hestia::server::ServerState::open(vault, home, &passphrase)?;

    match state.confer_citizenship(
        subject_lct_id,
        citizen_role,
        birth_context,
        &attestations,
        witnesses.resolver(),
    )? {
        Some(cref) => {
            println!("Citizenship conferred.");
            println!("  subject:         {subject_lct_id}");
            println!("  issuing society: {}", cref.issuing_society);
            println!("  ledger entry:    {}", cref.entry_id);
            println!("  record hash:     {}", cref.entry_hash);
            println!(
                "\nHang this reference on the subject LCT's `citizenships`, then publish.\n\
                 NOTE: publishing that LCT to the HUB registry as provenance=society_conferred\n\
                 is still refused by hub ingest check 5 until the Phase-2 gate is replaced with a\n\
                 CitizenshipRecord verification. The birth in THIS ledger is unaffected."
            );
            Ok(())
        }
        // Unreachable via this path (the report above already established the
        // quorum against the same resolver), but `confer_citizenship` is the
        // authority on its own refusal — never report a birth it did not make.
        None => anyhow::bail!(
            "confer_citizenship refused despite a passing pre-check — \
             report this: the diagnostic and the authority disagree"
        ),
    }
}

fn cmd_witness_onboard(home: &std::path::Path, plugin_id: &str, target: &str) -> AnyResult<()> {
    let mut vault = open_vault(home)?;
    let store = HubStore::load(&vault)?;
    let conn = if target.is_empty() {
        match store.connections.as_slice() {
            [only] => only.clone(),
            [] => anyhow::bail!("not connected to a hub — `hestia hub connect <url>` first"),
            _ => anyhow::bail!("multiple hub connections — pass --target <url|uuid>"),
        }
    } else if let Ok(id) = uuid::Uuid::parse_str(target) {
        store.connections.iter().find(|c| c.id == id || c.hub_lct_id == id).cloned()
            .ok_or_else(|| anyhow::anyhow!("no connection matching {target}"))?
    } else {
        store.connections.iter().find(|c| c.url == target).cloned()
            .ok_or_else(|| anyhow::anyhow!("not connected to {target}"))?
    };
    // The operational (witnessing) key = the connection's channel key.
    let op_kp = member_signing_keypair(&vault, &conn.member_key_source)?;
    let mut reg = hestia::member_registry::load_members(&vault);
    // A filler is never a witness. Named here, before the vouch is attempted, so the
    // operator reads the reason rather than the generic "is it a minted member?" below —
    // it IS minted, and that is exactly why the answer is no.
    if reg.is_filler(plugin_id) {
        anyhow::bail!(
            "'{plugin_id}' is a FILLER — a role-bound reasoner this plane invokes and signs \
             for custodially — and a filler is never a witness: its key is this plane's key, \
             so its attestation would be this seat witnessing itself under another name. \
             Nothing to onboard."
        );
    }
    if hestia::member_registry::vouch_witnessing_key(&mut vault, &mut reg, plugin_id, op_kp.verifying_key())? {
        let id = reg.get(plugin_id).map(|l| l.lct_id()).unwrap_or_default();
        println!("Vouched operational witnessing key for '{plugin_id}'.");
        println!("  witness LCT id: {id}");
        println!("  operational pubkey: {}", op_kp.verifying_key().to_hex());
        println!("Witness AS this member with:  hestia witness attest <subject> --as {plugin_id}");
        println!("Publish the vouch so verifiers resolve it:  hestia lct publish --send");
    } else {
        anyhow::bail!("could not vouch for '{plugin_id}' — is it a minted member? (mint via a connect first)");
    }
    Ok(())
}

#[derive(clap::Subcommand, Debug)]
enum LctCmd {
    /// Build the constellation's LctPublished payload set — sovereign first,
    /// then roles — and print it (default) or send it to the connected hub's
    /// registry (`--send`). Every payload has passed the producer-side mirror
    /// of the hub's fail-closed ingest; refusals are listed with the named
    /// failing check, and any refusal blocks a send.
    Publish {
        /// Print payloads without sending (the default mode; kept explicit so
        /// scripts can say what they mean).
        #[arg(long, default_value_t = true, conflicts_with = "send")]
        dry_run: bool,
        /// Send the payload set to the connected hub's registry
        /// (POST /v1/hubs/:hub_id/lcts/publish), sovereign first.
        #[arg(long)]
        send: bool,
    },
    /// Relay a FOREIGN `lct_publish` document — one minted by another
    /// constellation and handed to this seat for publication (M-CIT-1a).
    ///
    /// `publish` can only emit what this vault holds; the registry seam has
    /// always allowed `subject != publisher`, but nothing could express it.
    /// The dry-run runs the full producer-side ingest mirror and **never
    /// opens the vault**, so an unattended session can verify a handoff it
    /// cannot send; `--send` is the attended half.
    Relay {
        /// Path to the handed-over `lct_publish` JSON document.
        file: std::path::PathBuf,
        /// The relaying member uuid to attribute the publish to. Optional on
        /// the dry-run (shown as nil when omitted); on `--send` it is resolved
        /// from the vault and must agree with this if both are present.
        #[arg(long = "as", value_name = "MEMBER_UUID")]
        as_member: Option<uuid::Uuid>,
        /// Verify and print without sending (the default).
        #[arg(long, default_value_t = true, conflicts_with = "send")]
        dry_run: bool,
        /// Sign and POST to the connected hub's registry.
        #[arg(long)]
        send: bool,
    },
}

/// Relay a foreign `lct_publish` document (M-CIT-1a).
///
/// Accountability self-audit (hestia CLAUDE.md), for the `--send` half:
/// ```text
/// surface: `hestia lct relay`   act: publish a foreign LCT to the live hub registry
/// S: med/irreversible-in-practice [construct: republish overwrites in place and bumps
///    `version`; the ledger entry is append-only, so the ACT cannot be unmade]
/// R: n/a [construct: no reachability factor is consulted — authority is the signing key]
/// W: pass [construct: `member_signing_keypair` + hub-side `published_by ==
///    envelope.signer_lct_id`; the relayer signs as itself and can attribute to no one else]
/// O: pass [construct: `relay_payload` -> `self_check` runs before `open_vault`, and the
///    resolved-identity disagreement check precedes `publish_lct`; a refusal sends nothing]
/// A: pass [construct: the hub commits `HubEvent::LctPublished` with `published_by` bound
///    to the verified signer; the read-back prints the accepted entry_index + hash]
/// V: present [construct: dry-run is the default, `--send` is opt-in and vault-attended —
///    an unattended session cannot reach the act]
/// verdict: PASS
/// ```
fn cmd_lct_relay(
    home: &std::path::Path,
    file: &std::path::Path,
    as_member: Option<uuid::Uuid>,
    send: bool,
) -> AnyResult<()> {
    let raw = std::fs::read_to_string(file)
        .with_context(|| format!("reading relay document {}", file.display()))?;
    let value: serde_json::Value =
        serde_json::from_str(&raw).with_context(|| format!("{} is not JSON", file.display()))?;

    // The dry-run is deliberately vault-free: checks 2-5 are properties of the
    // document alone, so verifying a handoff must not require the passphrase
    // prompt that only an attended seat can answer. Only the send needs a key.
    if !send {
        let published_by = as_member.unwrap_or_else(uuid::Uuid::nil);
        if as_member.is_none() {
            eprintln!(
                "[lct relay] note: no --as <uuid> — published_by shown as nil for this dry-run \
                 (the hub binds it to the envelope signer at send time)"
            );
        }
        let payload = hestia::lct_publish::relay_payload(&value, published_by, chrono::Utc::now())
            .map_err(|e| anyhow::anyhow!("relay refused: {e}"))?;
        println!("{}", serde_json::to_string_pretty(&payload)?);
        eprintln!(
            "[lct relay] {} passes the producer-side ingest mirror (checks 2-5) \
             (dry-run — pass --send to publish)",
            payload.lct_id
        );
        return Ok(());
    }

    let mut vault = open_vault(home)?;
    let mut hubs = hestia::hub::HubStore::load(&vault).unwrap_or_default();
    let vault_identity: Option<uuid::Uuid> =
        vault.get("ai_identity_lct_id").and_then(|e| e.secret.parse().ok());
    let conn = hubs
        .connections
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("not connected to a hub — run `hestia hub connect <url>`"))?;
    let (published_by, needs_repair) = hestia::hub::resolve_publish_identity(
        conn.our_lct_id,
        &conn.member_key_source,
        vault_identity,
    )?;
    if needs_repair {
        eprintln!(
            "[lct relay] REPAIR hubs store our_lct_id for {}: {} → {} \
             (stale cache; vault ai_identity_lct_id is authoritative)",
            conn.url, conn.our_lct_id, published_by
        );
        hubs.connections[0].our_lct_id = published_by;
        hubs.save(&mut vault)?;
    }
    // An explicit --as that disagrees with the key we would actually sign with
    // is a mistake worth stopping for: the hub would 403, but finding that out
    // from the operator's own stated intent is cheaper than from the hub.
    if let Some(claimed) = as_member {
        if claimed != published_by {
            anyhow::bail!(
                "--as {claimed} disagrees with the identity this seat signs as ({published_by}); \
                 the hub binds published_by to the envelope signer"
            );
        }
    }

    let payload = hestia::lct_publish::relay_payload(&value, published_by, chrono::Utc::now())
        .map_err(|e| anyhow::anyhow!("relay refused: {e}"))?;
    let keypair = member_signing_keypair(&vault, &conn.member_key_source)?;
    let rest = abs_rest(&conn.url, &conn.rest_endpoint)?;
    let hub_id = conn.hub_lct_id;
    println!(
        "Relaying {} to {} (hub {hub_id}) as {published_by} ...",
        payload.lct_id, conn.url
    );
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let client = HubClient::new();
    let accepted = rt
        .block_on(client.publish_lct(&rest, hub_id, published_by, &keypair, &payload))
        .with_context(|| format!("relaying {}", payload.lct_id))?;
    println!(
        "  ✓ {} v{} ledger#{} ({})",
        accepted.lct_id, accepted.version, accepted.entry_index, accepted.entry_hash
    );
    // Read back what the registry now serves — verification, not trust.
    match rt.block_on(client.list_lcts(&rest, hub_id)) {
        Ok(list) => {
            let n = list.as_array().map(|a| a.len()).unwrap_or(0);
            println!("Registry now lists {n} entr{}.", if n == 1 { "y" } else { "ies" });
        }
        Err(e) => eprintln!("[lct relay] published, but registry read-back failed: {e:#}"),
    }
    Ok(())
}

fn cmd_lct_publish(home: &std::path::Path, send: bool) -> AnyResult<()> {
    let mut vault = open_vault(home)?;
    let anchor = "lct:web4:hestia:sovereign:phase1-placeholder";
    let sovereign = hestia::sovereign::Sovereign::load_or_mint(&mut vault, anchor);
    let registry =
        hestia::role_registry::load_or_mint_registry(&mut vault, anchor, &sovereign.lct_id());
    // Members are minted lazily on connect (the daemon's job); the CLI only
    // publishes whatever the vault already holds — it never mints here.
    let members = hestia::member_registry::load_members(&vault);

    // The hub binds `published_by` to the envelope signer (hard 403 on
    // mismatch), so the publisher of record and the signing key must name ONE
    // identity. For a vault-identity member that is the vault's
    // `ai_identity_lct_id`; the HubStore's `our_lct_id` is only a cache of it
    // and can go stale (the 2026-07-13 live dry-run caught it holding the HUB
    // peer's member id) — a diverging entry is repaired here, loudly.
    let mut hubs = hestia::hub::HubStore::load(&vault).unwrap_or_default();
    let vault_identity: Option<uuid::Uuid> = vault
        .get("ai_identity_lct_id")
        .and_then(|e| e.secret.parse().ok());
    let conn_snapshot = hubs.connections.first().cloned();
    let published_by = match &conn_snapshot {
        Some(conn) => {
            let (signer, needs_repair) = hestia::hub::resolve_publish_identity(
                conn.our_lct_id,
                &conn.member_key_source,
                vault_identity,
            )?;
            if needs_repair {
                eprintln!(
                    "[lct publish] REPAIR hubs store our_lct_id for {}: {} → {} \
                     (stale cache; vault ai_identity_lct_id is authoritative)",
                    conn.url, conn.our_lct_id, signer
                );
                hubs.connections[0].our_lct_id = signer;
                hubs.save(&mut vault)?;
            }
            signer
        }
        None => {
            if send {
                anyhow::bail!("not connected to a hub — run `hestia hub connect <url>` first");
            }
            eprintln!("[lct publish] note: no hub connection — published_by is nil in this dry-run");
            uuid::Uuid::nil()
        }
    };

    let set = hestia::lct_publish::collect_publish_set(
        &sovereign,
        &registry,
        &members,
        published_by,
        chrono::Utc::now(),
    );
    for (label, reason) in &set.refused {
        eprintln!("[lct publish] REFUSED {label}: {reason}");
    }

    if !send {
        println!("{}", serde_json::to_string_pretty(&set.payloads)?);
        eprintln!(
            "[lct publish] {} payload(s), {} refused (dry-run — pass --send to publish)",
            set.payloads.len(),
            set.refused.len()
        );
        return Ok(());
    }

    // Fail-closed on the way out: a refusal means the local mirror of the
    // hub's ingest found a defect. Sending around it (e.g. roles whose
    // sovereign was refused) would land avoidable dangling edges.
    if !set.refused.is_empty() {
        anyhow::bail!(
            "{} payload(s) refused by the local ingest mirror — repair before sending",
            set.refused.len()
        );
    }
    let conn = conn_snapshot.expect("send path always has a connection");
    let keypair = member_signing_keypair(&vault, &conn.member_key_source)?;
    let rest = abs_rest(&conn.url, &conn.rest_endpoint)?;
    let hub_id = conn.hub_lct_id;

    println!(
        "Publishing {} LCT(s) to {} (hub {hub_id}), sovereign first ...",
        set.payloads.len(),
        conn.url
    );
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let client = HubClient::new();
    for (i, payload) in set.payloads.iter().enumerate() {
        let accepted = rt
            .block_on(client.publish_lct(&rest, hub_id, published_by, &keypair, payload))
            .with_context(|| {
                format!(
                    "publish {}/{} ({}) failed — {} already accepted and not rolled back \
                     (republish overwrites in place: rerun --send once repaired)",
                    i + 1,
                    set.payloads.len(),
                    payload.lct_id,
                    i
                )
            })?;
        println!(
            "  ✓ {} v{} ledger#{} ({})",
            accepted.lct_id, accepted.version, accepted.entry_index, accepted.entry_hash
        );
    }
    // Read back what the registry now serves — verification, not trust.
    match rt.block_on(client.list_lcts(&rest, hub_id)) {
        Ok(list) => {
            let n = list.as_array().map(|a| a.len()).unwrap_or(0);
            println!("Registry now lists {n} entr{}.", if n == 1 { "y" } else { "ies" });
        }
        Err(e) => eprintln!("[lct publish] published, but registry read-back failed: {e:#}"),
    }
    Ok(())
}

fn open_vault(home: &std::path::Path) -> AnyResult<Vault> {
    Ok(open_vault_with_passphrase(home)?.0)
}

/// Receiver/drain paths also open SQLCipher stores with the SAME passphrase-derived
/// storage key. Return the passphrase alongside the opened vault so they do not
/// prompt twice or derive a different key.
fn open_vault_with_passphrase(home: &std::path::Path) -> AnyResult<(Vault, String)> {
    let path = vault_path(home);
    if !path.exists() {
        anyhow::bail!(
            "no vault at {} — run `hestia init` first",
            path.display()
        );
    }
    restrict_home_on_windows(home)?;
    let passphrase = prompt_passphrase("Vault passphrase: ")?;
    let vault = Vault::open(path, passphrase.clone())?;
    Ok((vault, passphrase))
}

// ---- policy commands ------------------------------------------------------

fn cmd_policy_show(home: &std::path::Path) -> AnyResult<()> {
    let vault = open_vault(home)?;
    let state = vault.policy();
    println!("active preset: {}", state.active_preset);

    if let Some(preset) = hestia::policy::get_preset(&state.active_preset) {
        println!("description:   {}", preset.description);
        println!(
            "default:       {}  (enforce: {})",
            preset.config.default_policy.as_str(),
            preset.config.enforce
        );
    } else {
        println!("(preset '{}' is unknown — daemon will fall back to safety)", state.active_preset);
    }

    let resolved = state.resolve().unwrap_or_else(|| {
        hestia::policy::get_preset("safety").unwrap().config
    });
    println!("\nrules ({} total, after overrides):", resolved.rules.len());
    let mut sorted = resolved.rules.clone();
    sorted.sort_by_key(|r| r.priority);
    for r in &sorted {
        println!(
            "  [{:>3}] {:6}  {:32}  {}",
            r.priority,
            r.decision.as_str(),
            r.id,
            r.name
        );
    }

    if !state.overrides.is_empty() {
        println!("\noverrides ({}):", state.overrides.len());
        for (id, ov) in &state.overrides {
            let mut bits = Vec::new();
            if let Some(d) = ov.decision {
                bits.push(format!("decision={}", d.as_str()));
            }
            if let Some(enabled) = ov.enabled {
                bits.push(format!("enabled={enabled}"));
            }
            println!("  {} → {}", id, bits.join(", "));
        }
    }
    if !state.custom_rules.is_empty() {
        println!("\ncustom rules: {}", state.custom_rules.len());
    }
    if !state.role_overlays.is_empty() {
        println!("\nrole overlays (#403 — folded strictest-wins onto the base):");
        let mut roles: Vec<_> = state.role_overlays.iter().collect();
        roles.sort_by(|a, b| a.0.cmp(b.0));
        for (role, rules) in roles {
            println!("  {role}:");
            for r in rules {
                println!(
                    "    [{:>3}] {:6}  {:32}  {}",
                    r.priority,
                    r.decision.as_str(),
                    r.id,
                    r.name
                );
            }
        }
    }
    Ok(())
}

fn cmd_policy_list() -> AnyResult<()> {
    println!("Built-in presets:\n");
    for p in hestia::policy::list_presets() {
        println!(
            "  {:12}  {}\n               {} rule(s), default={}, enforce={}",
            p.name,
            p.description,
            p.config.rules.len(),
            p.config.default_policy.as_str(),
            p.config.enforce
        );
    }
    Ok(())
}

fn cmd_policy_set(home: &std::path::Path, preset: &str) -> AnyResult<()> {
    if !hestia::policy::is_preset_name(preset) {
        anyhow::bail!(
            "unknown preset: '{preset}' (expected one of: {})",
            hestia::policy::PRESET_NAMES.join(", ")
        );
    }
    let mut vault = open_vault(home)?;
    vault.set_active_preset(preset)?;
    println!("✓ active preset set to '{preset}'");
    println!("  (a running daemon won't pick this up until restart)");
    Ok(())
}

fn parse_decision_cli(s: &str) -> AnyResult<hestia::policy::PolicyDecision> {
    use hestia::policy::PolicyDecision::*;
    match s {
        "allow" => Ok(Allow),
        "warn" => Ok(Warn),
        "deny" => Ok(Deny),
        _ => anyhow::bail!("decision must be allow | warn | deny, got '{s}'"),
    }
}

fn cmd_policy_override(
    home: &std::path::Path,
    rule_id: &str,
    decision: Option<String>,
    disable: bool,
    enable: bool,
    clear: bool,
) -> AnyResult<()> {
    let mut vault = open_vault(home)?;
    if clear {
        vault.clear_policy_override(rule_id)?;
        println!("✓ override on '{rule_id}' cleared (reverted to preset default)");
    } else {
        let dec = match decision {
            Some(d) => Some(parse_decision_cli(&d)?),
            None => None,
        };
        let enabled = match (disable, enable) {
            (true, true) => anyhow::bail!("--disable and --enable are mutually exclusive"),
            (true, false) => Some(false),
            (false, true) => Some(true),
            (false, false) => None,
        };
        if dec.is_none() && enabled.is_none() {
            anyhow::bail!("nothing to change: pass --decision, --disable, --enable, or --clear");
        }
        vault.set_policy_override(rule_id, hestia::vault::PolicyOverride { decision: dec, enabled })?;
        println!("✓ override set on '{rule_id}'");
    }
    println!("  (a running daemon won't pick this up until restart)");
    Ok(())
}

/// Validate a `--role` against the published constellation set, fail-fast with
/// the valid values. A typo'd role overlay would be silently dead law (sessions
/// normalize fail-closed to known roles), so the CLI rejects it outright.
fn validate_role_cli(role: &str) -> AnyResult<()> {
    if hestia::reputation::KNOWN_CONSTELLATION_ROLES.contains(&role) {
        return Ok(());
    }
    anyhow::bail!(
        "'{role}' is not a published constellation role (no session could ever \
         select it). Valid roles:\n  {}",
        hestia::reputation::KNOWN_CONSTELLATION_ROLES.join("\n  ")
    )
}

#[allow(clippy::too_many_arguments)]
fn cmd_policy_add_rule(
    home: &std::path::Path,
    name: &str,
    decision: &str,
    category: Option<String>,
    tool: Option<String>,
    command: Option<String>,
    targets: Vec<String>,
    priority: i32,
    role: Option<String>,
) -> AnyResult<()> {
    let dec = parse_decision_cli(decision)?;
    // Specifiers are combinable: every one given must match (AND) — mirrors
    // rule_matches, where each present field is a required condition. E.g.
    // `--category file_read --target "*/.ssh/*"` = only reads of ssh key paths.
    let mut r#match = hestia::policy::PolicyMatch::default();
    if let Some(c) = category {
        r#match.categories = Some(vec![c]);
    }
    if let Some(t) = tool {
        r#match.tools = Some(vec![t]);
    }
    if let Some(cmd) = command {
        r#match.command_patterns = Some(vec![cmd]);
    }
    if !targets.is_empty() {
        r#match.target_patterns = Some(targets);
    }
    if r#match == hestia::policy::PolicyMatch::default() {
        anyhow::bail!("specify at least one of --category, --tool, --command, --target");
    }
    let slug: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let id = format!("custom-{}", slug.trim_matches('-'));
    let rule = hestia::policy::PolicyRule {
        id: id.clone(),
        name: name.to_string(),
        priority,
        decision: dec,
        reason: None,
        r#match,
    };
    // Validate the role BEFORE prompting for the vault passphrase — the check
    // needs no vault state, and a typo shouldn't cost the user an unlock.
    if let Some(role) = role.as_deref() {
        validate_role_cli(role)?;
    }
    let mut vault = open_vault(home)?;
    match role {
        Some(role) => {
            vault.upsert_role_rule(&role, rule)?;
            println!("✓ rule '{id}' added to role overlay '{role}'");
            println!("  (applies ONLY to sessions in that role; folded strictest-wins onto the base)");
        }
        None => {
            vault.upsert_custom_rule(rule)?;
            println!("✓ custom rule '{id}' added");
        }
    }
    println!("  (a running daemon won't pick this up until restart)");
    Ok(())
}

fn cmd_policy_rm_rule(home: &std::path::Path, id: &str, role: Option<String>) -> AnyResult<()> {
    let mut vault = open_vault(home)?;
    match role {
        // Deliberately NO validate_role_cli here: rm-rule is the only way to
        // clean up an overlay keyed to a stale/unknown role (e.g. hand-edited
        // vault, or a role later removed from the published set).
        Some(role) => {
            if vault.remove_role_rule(&role, id)? {
                println!("✓ rule '{id}' removed from role overlay '{role}'");
            } else {
                println!("no rule with id '{id}' in role overlay '{role}'");
            }
        }
        None => {
            if vault.remove_custom_rule(id)? {
                println!("✓ custom rule '{id}' removed");
            } else {
                println!("no custom rule with id '{id}'");
            }
        }
    }
    println!("  (a running daemon won't pick this up until restart)");
    Ok(())
}

// ---- profile commands -------------------------------------------------------

fn cmd_profile_name(home: &std::path::Path, name: &str) -> AnyResult<()> {
    let mut vault = open_vault(home)?;
    let mut store = ProfileStore::load(&vault)?;
    store.display_name = Some(name.to_string());
    store.save(&mut vault)?;
    println!("Display name set to: {name}");
    Ok(())
}

fn cmd_profile_bio(home: &std::path::Path, bio: &str) -> AnyResult<()> {
    let mut vault = open_vault(home)?;
    let mut store = ProfileStore::load(&vault)?;
    store.bio = Some(bio.to_string());
    store.save(&mut vault)?;
    println!("Bio updated");
    Ok(())
}

fn cmd_profile_add(
    home: &std::path::Path,
    platform: &str,
    url: &str,
    visibility: &str,
    label: Option<&str>,
) -> AnyResult<()> {
    let plat = profile::parse_platform(platform);
    let vis = profile::parse_visibility(visibility)?;

    let mut link = ProfileLink::new(plat, url, vis);
    if let Some(l) = label {
        link = link.with_label(l);
    }

    let mut vault = open_vault(home)?;
    let mut store = ProfileStore::load(&vault)?;
    store.add_link(link.clone());
    store.save(&mut vault)?;

    println!("Link added:");
    println!("  platform:   {platform}");
    println!("  url:        {url}");
    println!("  visibility: {visibility}");
    if let Some(l) = label {
        println!("  label:      {l}");
    }
    Ok(())
}

fn cmd_profile_list(home: &std::path::Path, tier: Option<&str>) -> AnyResult<()> {
    let vault = open_vault(home)?;
    let store = ProfileStore::load(&vault)?;

    if let Some(name) = &store.display_name {
        println!("{name}");
    }
    if let Some(bio) = &store.bio {
        println!("{bio}");
    }
    if store.display_name.is_some() || store.bio.is_some() {
        println!();
    }

    let links = if let Some(t) = tier {
        let vis = profile::parse_visibility(t)?;
        store.links_for_tier(&vis).into_iter().cloned().collect::<Vec<_>>()
    } else {
        store.links.clone()
    };

    if links.is_empty() {
        println!("(no links — use `hestia profile add <platform> <url>`)");
        return Ok(());
    }

    for l in &links {
        let verified = match &l.verification {
            profile::Verification::Claimed => "",
            profile::Verification::SelfVerified => " [verified]",
            profile::Verification::Attested { .. } => " [attested]",
        };
        let label = l.label.as_deref().map(|s| format!(" ({s})")).unwrap_or_default();
        println!("  {} {} [{}]{}{}", l.platform.as_str(), l.url, l.visibility.as_str(), verified, label);
        println!("    id: {}", l.id);
    }
    println!("\n{} link(s)", links.len());
    Ok(())
}

fn cmd_profile_remove(home: &std::path::Path, id: &str) -> AnyResult<()> {
    let link_id = uuid::Uuid::parse_str(id)
        .with_context(|| format!("invalid UUID: {id}"))?;
    let mut vault = open_vault(home)?;
    let mut store = ProfileStore::load(&vault)?;
    if store.remove_link(link_id) {
        store.save(&mut vault)?;
        println!("Link {link_id} removed");
    } else {
        anyhow::bail!("link {link_id} not found");
    }
    Ok(())
}

fn cmd_profile_present(home: &std::path::Path, tier: &str) -> AnyResult<()> {
    let vault = open_vault(home)?;
    let store = ProfileStore::load(&vault)?;
    let vis = profile::parse_visibility(tier)?;
    let pres = store.present(&vis);

    println!("Profile presentation (tier: {tier}):\n");
    if let Some(name) = &pres.display_name {
        println!("  {name}");
    }
    if let Some(bio) = &pres.bio {
        println!("  {bio}");
    }
    if pres.links.is_empty() {
        println!("  (no links visible at this tier)");
    } else {
        println!();
        for l in &pres.links {
            let v = if l.verified { " [verified]" } else { "" };
            let label = l.label.as_deref().map(|s| format!(" — {s}")).unwrap_or_default();
            println!("  {} {}{}{}", l.platform, l.url, v, label);
        }
    }
    Ok(())
}

fn cmd_profile_push(home: &std::path::Path, target: &str) -> AnyResult<()> {
    // One vault handle for the whole command (hub connections + identity key).
    // Mutable: a successful push lets us reconcile the local joined-state below.
    let mut vault = open_vault(home)?;
    // Resolve the hub connection.
    let mut hubs = HubStore::load(&vault)?;
    let conn = if let Ok(id) = uuid::Uuid::parse_str(target) {
        hubs.find_by_id(id)
    } else {
        hubs.find_by_url(target)
    }.ok_or_else(|| anyhow::anyhow!(
        "not connected to {target} — run `hestia hub connect <url>` first"
    ))?;

    // Sign with the key the hub *pinned* for this member. Normally that's the
    // vault identity (`hestia init --ai`); for a member whose non-interactive
    // mesh watcher pinned a raw channel key, it's that key instead — signing
    // with the sealed identity would 401 (BadSignature) against the pinned
    // channel key. The per-connection `member_key_source` records which.
    let key_source = conn.member_key_source.clone();
    let keypair = member_signing_keypair(&vault, &key_source)?;

    let profile = ProfileStore::load(&vault)?;
    let fields = profile.hub_fields();
    if fields.is_empty() {
        anyhow::bail!("profile is empty — add a name/bio/links first (`hestia profile add ...`)");
    }

    let hub_id = conn.hub_lct_id;
    let our_lct = conn.our_lct_id;
    let url = conn.url.clone();
    let rest = abs_rest(&conn.url, &conn.rest_endpoint)?;

    println!("Pushing {} field(s) to {} ...", fields.len(), url);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let client = HubClient::new();
    let resp = rt.block_on(client.push_profile(&rest, hub_id, our_lct, &keypair, fields))?;

    println!("Profile pushed:");
    if let Some(idx) = resp.get("entry_index") {
        println!("  ledger entry: {idx}");
    }
    if let Some(kind) = resp.get("event_kind").and_then(|v| v.as_str()) {
        println!("  event:        {kind}");
    }

    // Reconcile local joined-state from this successful member-tier act. The hub
    // only accepts a signed profile update from an *admitted* member, so a
    // successful push is proof of membership — even when we joined async and a
    // Sovereign approved us out-of-band, which never notifies the client. Flip
    // the local `hubs.json` flag so `hub list` / `hub show` stop reporting a
    // stale `pending` / `none joined`. (Sprout report 2026-06-27: joined-state
    // diverges permanently after async approval, with no local reconcile path.)
    if let Some(pos) = hubs.connections.iter()
        .position(|c| c.hub_lct_id == hub_id && c.our_lct_id == our_lct)
    {
        let was_stale = !hubs.connections[pos].hubs_joined.contains(&hub_id);
        hubs.connections[pos].last_seen = Some(chrono::Utc::now());
        if was_stale {
            hubs.connections[pos].hubs_joined.push(hub_id);
        }
        hubs.save(&mut vault)?;
        if was_stale {
            println!("  local state: reconciled — marked hub joined (was stale)");
        }
    }
    Ok(())
}

/// Resolve a possibly-relative rest endpoint against the connection base URL.
fn abs_rest(base_url: &str, rest: &str) -> AnyResult<String> {
    hestia::hub::absolute_rest_endpoint(base_url, rest)
}

/// Resolve the hub connection to operate on (sole connection, or by url/uuid).
fn pick_connection(store: &HubStore, target: &str) -> AnyResult<HubConnection> {
    if target.is_empty() {
        match store.connections.as_slice() {
            [only] => Ok(only.clone()),
            [] => anyhow::bail!("not connected to a hub -- `hestia hub connect <url>` first"),
            _ => anyhow::bail!("multiple hub connections -- pass --target <url|uuid>"),
        }
    } else if let Ok(id) = uuid::Uuid::parse_str(target) {
        store.connections.iter().find(|c| c.id == id || c.hub_lct_id == id).cloned()
            .ok_or_else(|| anyhow::anyhow!("no connection matching {target}"))
    } else {
        store.connections.iter().find(|c| c.url == target).cloned()
            .ok_or_else(|| anyhow::anyhow!("not connected to {target}"))
    }
}

/// `hub pair-request` — propose a pairing (the sealed-channel handshake). Mint a
/// per-session ephemeral key, resolve + persist the peer's static LCT pubkey,
/// publish our ephemeral in the request. The peer completes it with pair-confirm.
fn cmd_hub_pair_request(
    home: &std::path::Path,
    to: uuid::Uuid,
    purpose: &str,
    target: &str,
) -> AnyResult<()> {
    let mut vault = open_vault(home)?;
    let store = HubStore::load(&vault)?;
    let conn = pick_connection(&store, target)?;
    let keypair = member_signing_keypair(&vault, &conn.member_key_source)?;
    let rest = abs_rest(&conn.url, &conn.rest_endpoint)?;
    let client = HubClient::new();
    let rt = tokio::runtime::Runtime::new()?;

    // Resolve the peer's pinned static pubkey ONCE (the v2-key auth half) and persist.
    let peer_pubkey = rt.block_on(client.resolve_member_pubkey(&rest, conn.hub_lct_id, to))
        .context("resolving peer pinned pubkey (is the peer an admitted/pinned member?)")?;
    let peer_pubkey_hex = hex::encode(peer_pubkey.to_bytes());

    let my_eph = EphemeralKeyPair::generate();
    let payload = PairRequestPayload {
        action: "pair_request",
        counterparty_lct_id: to,
        purpose: purpose.to_string(),
        initiator_ephemeral_pub_hex: Some(my_eph.public_hex()),
    };
    let pair_id = rt.block_on(client.pair_request(
        &rest, conn.hub_lct_id, conn.our_lct_id, &keypair, &payload,
    ))?;

    let mut pairings = PairingStore::load(&vault)?;
    pairings.insert(Pairing {
        pair_id,
        peer_uuid: to,
        role: PairingRole::Initiator,
        purpose: purpose.to_string(),
        my_ephemeral_secret_hex: my_eph.secret_hex(),
        peer_lct_pubkey_hex: peer_pubkey_hex,
    });
    pairings.save(&mut vault)?;

    println!("Pair requested: {pair_id}");
    println!("  peer: {to}   purpose: {purpose}");
    println!("Have the peer run:  hestia hub pair-confirm {pair_id}");
    Ok(())
}

/// `hub pair-confirm` — accept a pairing the peer requested. Mint our ephemeral,
/// resolve + persist the initiator's static pubkey, publish our ephemeral. Active after.
fn cmd_hub_pair_confirm(
    home: &std::path::Path,
    pair_id: uuid::Uuid,
    target: &str,
) -> AnyResult<()> {
    let mut vault = open_vault(home)?;
    let store = HubStore::load(&vault)?;
    let conn = pick_connection(&store, target)?;
    let keypair = member_signing_keypair(&vault, &conn.member_key_source)?;
    let rest = abs_rest(&conn.url, &conn.rest_endpoint)?;
    let client = HubClient::new();
    let rt = tokio::runtime::Runtime::new()?;

    let detail = rt.block_on(client.get_pair(&rest, conn.hub_lct_id, pair_id))?;
    // The peer is the initiator (we are confirming).
    let peer_uuid = detail.initiator;
    let peer_pubkey = rt.block_on(client.resolve_member_pubkey(&rest, conn.hub_lct_id, peer_uuid))
        .context("resolving initiator pinned pubkey")?;
    let peer_pubkey_hex = hex::encode(peer_pubkey.to_bytes());

    let my_eph = EphemeralKeyPair::generate();
    let payload = PairConfirmPayload {
        action: "pair_confirm",
        pair_id,
        counterparty_ephemeral_pub_hex: Some(my_eph.public_hex()),
    };
    rt.block_on(client.pair_confirm(
        &rest, conn.hub_lct_id, conn.our_lct_id, &keypair, pair_id, &payload,
    ))?;

    let mut pairings = PairingStore::load(&vault)?;
    pairings.insert(Pairing {
        pair_id,
        peer_uuid,
        role: PairingRole::Confirmer,
        purpose: detail.purpose.clone(),
        my_ephemeral_secret_hex: my_eph.secret_hex(),
        peer_lct_pubkey_hex: peer_pubkey_hex,
    });
    pairings.save(&mut vault)?;

    println!("Pair confirmed: {pair_id} (channel active)");
    println!("  peer: {peer_uuid}   purpose: {}", detail.purpose);
    Ok(())
}

/// `hub pair-list` — the pairings we hold locally.
fn cmd_hub_pair_list(home: &std::path::Path) -> AnyResult<()> {
    let vault = open_vault(home)?;
    let pairings = PairingStore::load(&vault)?;
    if pairings.pairings.is_empty() {
        println!("No pairings.");
        return Ok(());
    }
    for p in pairings.pairings.values() {
        let role = match p.role {
            PairingRole::Initiator => "initiator",
            PairingRole::Confirmer => "confirmer",
        };
        println!("{}  peer={}  role={}  purpose={}", p.pair_id, p.peer_uuid, role, p.purpose);
    }
    Ok(())
}

/// `hub pair-revoke` — end a pair on the hub, then WIPE our ephemeral secret.
/// Order (RWOA-O): revoke the authoritative hub state FIRST, then local cleanup;
/// a wipe failure after a successful revoke is surfaced loudly (the pair is dead
/// but the FS material lingers until re-run) rather than silently swallowed.
fn cmd_hub_pair_revoke(
    home: &std::path::Path,
    pair_id: uuid::Uuid,
    reason: Option<String>,
    target: &str,
) -> AnyResult<()> {
    let mut vault = open_vault(home)?;
    let store = HubStore::load(&vault)?;
    let conn = pick_connection(&store, target)?;
    let keypair = member_signing_keypair(&vault, &conn.member_key_source)?;
    let rest = abs_rest(&conn.url, &conn.rest_endpoint)?;
    let client = HubClient::new();
    let rt = tokio::runtime::Runtime::new()?;

    let payload = PairRevokePayload {
        action: "pair_revoke",
        pair_id,
        revocation_kind: "voluntary",
        reason,
    };
    rt.block_on(client.pair_revoke(
        &rest, conn.hub_lct_id, conn.our_lct_id, &keypair, pair_id, &payload,
    )).context("revoking the pair on the hub")?;

    // Authoritative state is now revoked -- wipe the forward-secret material.
    let mut pairings = PairingStore::load(&vault)?;
    let wiped = pairings.wipe(&pair_id).is_some();
    pairings.save(&mut vault)
        .context("CRITICAL: pair revoked on hub but local ephemeral wipe FAILED to persist -- \
                  re-run `hub pair-revoke` or clear presence/pairings to complete forward secrecy")?;

    println!("Pair {pair_id} revoked.");
    if wiped {
        println!("  ephemeral secret wiped (forward secrecy: past ciphertexts stay unreadable).");
    } else {
        println!("  (no local pairing state was held for {pair_id} -- nothing to wipe.)");
    }
    Ok(())
}

/// `hub send-secret` — seal a secret over a CONFIRMED pair and relay it as a
/// `pair_message`. The hub carries the sealed body opaquely; the ledger witnesses
/// only its content-hash. Fail-closed: no pointer fallback, plaintext never logged.
fn cmd_hub_send_secret(
    home: &std::path::Path,
    to: uuid::Uuid,
    pair: Option<uuid::Uuid>,
    file: Option<&str>,
    target: &str,
) -> AnyResult<()> {
    use std::io::Read;
    // Read the secret from a file or stdin -- NEVER argv (shell history leak).
    let secret: Vec<u8> = match file {
        Some(path) => std::fs::read(path).with_context(|| format!("reading secret file {path}"))?,
        None => {
            let mut buf = Vec::new();
            std::io::stdin().read_to_end(&mut buf).context("reading secret from stdin")?;
            buf
        }
    };
    if secret.is_empty() {
        anyhow::bail!("empty secret -- nothing to send");
    }
    if secret.len() > 8 * 1024 {
        anyhow::bail!("secret too large ({} bytes) -- this channel is for small secrets (<=8 KB)", secret.len());
    }

    let vault = open_vault(home)?;
    let store = HubStore::load(&vault)?;
    let conn = pick_connection(&store, target)?;
    let keypair = member_signing_keypair(&vault, &conn.member_key_source)?;
    let rest = abs_rest(&conn.url, &conn.rest_endpoint)?;
    let client = HubClient::new();
    let rt = tokio::runtime::Runtime::new()?;

    // Select the pairing: by --pair, else the sole confirmed pair to `to`.
    let pairings = PairingStore::load(&vault)?;
    let pairing = match pair {
        Some(pid) => pairings.get(&pid).cloned()
            .ok_or_else(|| anyhow::anyhow!("no local pairing {pid} -- pair-request/confirm first"))?,
        None => {
            let matches: Vec<&Pairing> =
                pairings.pairings.values().filter(|p| p.peer_uuid == to).collect();
            match matches.as_slice() {
                [only] => (*only).clone(),
                [] => anyhow::bail!("no pairing with {to} -- `hestia hub pair-request --to {to}` first"),
                _ => anyhow::bail!("multiple pairings with {to} -- pass --pair <pair_id>"),
            }
        }
    };

    // The pair MUST be active (peer has confirmed) -- fail-closed, no weak fallback.
    let detail = rt.block_on(client.get_pair(&rest, conn.hub_lct_id, pairing.pair_id))?;
    if !detail.is_active() {
        anyhow::bail!(
            "pair {} is '{}', not active -- the peer must `pair-confirm` before a secret can ride it",
            pairing.pair_id, detail.effective_status
        );
    }
    let peer_lct = pairing.peer_lct_pubkey()?;

    // Envelope + seal end-to-end over the pair; drop plaintext immediately.
    let env = SecretEnvelope::new(&secret);
    let act_id = env.act_id;
    drop(secret);
    let sealed_bytes = env.to_sealed_bytes()?;
    let body = hestia::pairing::seal_over_pair(&pairing, &detail, &keypair, &peer_lct, &sealed_bytes)
        .context("sealing the secret over the pair channel")?;
    drop(sealed_bytes);

    rt.block_on(client.post_pair_message(
        &rest, conn.hub_lct_id, conn.our_lct_id, &keypair, pairing.pair_id, body,
    )).context("relaying the sealed pair_message (no pointer fallback for a secret)")?;

    println!("Sealed secret sent over pair {} to {}.", pairing.pair_id, to);
    println!("  act_id (for the peer's ACK): {act_id}");
    println!("Peer drains it (attended, §7.8.2):  hestia hub recv-secrets {}", pairing.pair_id);
    Ok(())
}

/// `hub recv-secrets` — drain + OPEN secrets on a confirmed pair. Attended: the
/// vault-authenticated operator IS the §7.8.2 release recipient. Raw secret bytes
/// to stdout (pipe to a file); metadata to stderr. Never logged.
fn cmd_hub_recv_secrets(
    home: &std::path::Path,
    pair_id: uuid::Uuid,
    target: &str,
) -> AnyResult<()> {
    use std::io::Write;
    let vault = open_vault(home)?;
    let store = HubStore::load(&vault)?;
    let conn = pick_connection(&store, target)?;
    let keypair = member_signing_keypair(&vault, &conn.member_key_source)?;
    let rest = abs_rest(&conn.url, &conn.rest_endpoint)?;
    let client = HubClient::new();
    let rt = tokio::runtime::Runtime::new()?;

    let pairings = PairingStore::load(&vault)?;
    let pairing = pairings.get(&pair_id).cloned()
        .ok_or_else(|| anyhow::anyhow!("no local pairing {pair_id}"))?;
    let detail = rt.block_on(client.get_pair(&rest, conn.hub_lct_id, pair_id))?;
    if !detail.is_active() {
        anyhow::bail!("pair {pair_id} is '{}', not active", detail.effective_status);
    }
    let peer_lct = pairing.peer_lct_pubkey()?;

    let msgs = rt.block_on(client.get_pair_messages(&rest, conn.hub_lct_id, pair_id, None))?;
    let mut opened = 0usize;
    for m in &msgs {
        // Only open the PEER's messages -- skip our own sent echoes.
        if m.from != pairing.peer_uuid {
            continue;
        }
        let plain = hestia::pairing::open_over_pair(&pairing, &detail, &keypair, &peer_lct, &m.payload)
            .with_context(|| format!("opening pair_message seq {}", m.seq))?;
        let env = SecretEnvelope::from_opened_bytes(&plain)?;
        let secret = env.secret_bytes()?;
        // Metadata to stderr; raw secret to stdout (the operator's explicit release).
        eprintln!("[secret] seq={} act_id={} bytes={}", m.seq, env.act_id, secret.len());
        std::io::stdout().write_all(&secret).context("writing secret to stdout")?;
        opened += 1;
    }
    if opened == 0 {
        eprintln!("No secrets from the peer on pair {pair_id}.");
    }
    Ok(())
}

fn cmd_hub_set_member_key(
    home: &std::path::Path,
    target: &str,
    channel_key: Option<String>,
    member_lct: Option<uuid::Uuid>,
) -> AnyResult<()> {
    use hestia::hub::MemberKeySource;
    let mut vault = open_vault(home)?;
    let mut hubs = HubStore::load(&vault)?;
    let pos = if let Ok(id) = uuid::Uuid::parse_str(target) {
        hubs.connections.iter().position(|c| c.id == id || c.hub_lct_id == id)
    } else {
        hubs.connections.iter().position(|c| c.url == target)
    }.ok_or_else(|| anyhow::anyhow!(
        "not connected to {target} — run `hestia hub connect <url>` first"
    ))?;

    let source = match channel_key {
        Some(path) => {
            // Validate now: the file must be a readable 32-byte seed, so a later
            // `profile push` doesn't fail on a stale/typo'd path. Show the pubkey
            // so the operator can confirm it equals the hub's pinned key.
            let src = MemberKeySource::ChannelKeyFile { path: path.clone() };
            let kp = member_signing_keypair(&vault, &src)?;
            println!("Channel key loads OK — pubkey {}", kp.verifying_key().to_hex());
            src
        }
        None => MemberKeySource::VaultIdentity,
    };

    hubs.connections[pos].member_key_source = source.clone();
    // In channel-key mode the connection's `our_lct_id` IS the envelope signer
    // and the registry's `published_by` (resolve_publish_identity has no vault
    // authority to repair from) — record the id the hub pinned the key FOR.
    if let Some(id) = member_lct {
        if matches!(source, MemberKeySource::VaultIdentity) {
            anyhow::bail!("--member-lct only applies with --channel-key (vault identity is authoritative otherwise)");
        }
        let before = hubs.connections[pos].our_lct_id;
        hubs.connections[pos].our_lct_id = id;
        println!("our_lct_id: {before} → {id} (the member the hub pinned this key for)");
    }
    hubs.save(&mut vault)?;
    let url = &hubs.connections[pos].url;
    match &source {
        MemberKeySource::VaultIdentity =>
            println!("Member key source for {url} → vault identity (ai_identity_secret)."),
        MemberKeySource::ChannelKeyFile { path } => println!(
            "Member key source for {url} → channel key file {path}.\n\
             `hestia profile push` will now sign with it (must equal the hub's pinned key)."),
    }
    Ok(())
}

fn hex_to_32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 { return None; }
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = u8::from_str_radix(&s[i*2..i*2+2], 16).ok()?;
    }
    Some(out)
}

/// Resolve the keypair that signs member-tier acts to a hub, per its
/// `member_key_source`. Thin delegate: the implementation lives in
/// `hestia::hub` because the daemon's tool handlers must resolve the signer
/// through the SAME function — the hub pins one key per member LCT, and a
/// second copy of this logic is how `tool_cosign` came to sign with the vault
/// identity on channel-key boxes.
fn member_signing_keypair(
    vault: &hestia::vault::Vault,
    source: &hestia::hub::MemberKeySource,
) -> AnyResult<web4_core::crypto::KeyPair> {
    hestia::hub::member_signing_keypair(vault, source)
}

// ---- hub notify (mesh referenced_act, signed by the vault member key) --------

/// Canonical mesh kind vocabulary. The SINGLE source of record is
/// `private-context/hub-mesh/KINDS`, read at runtime by BOTH shell ends — the
/// sender (`hub-notify.sh`) and the receiver gate (`hub-watch.sh` `KIND_RE`) —
/// so the two cannot drift. This compiled sender can't sit adjacent to that
/// file, so it mirrors the list here AND, when the file is discoverable
/// (`$HUB_MESH_DIR/KINDS`), reads it instead — letting an operator keep all
/// three ends on one source. Keep this list in sync with that file.
///
/// Validation FAILS CLOSED on an unknown kind (see `validate_mesh_kind`): the
/// hub drain is consume-once, so a kind a sender emits but receivers' gate
/// doesn't accept is silently destroyed (2026-07-15 forum-note incident,
/// thread `hub-mesh-forum-note-drop`). Dropping this check while positioning
/// `hub notify` as the hestia-native `hub-notify.sh` would reintroduce exactly
/// that hazard for every hestia-led member.
const MESH_KINDS: &[&str] = &[
    "pr_review_request", "pr_changes", "review_done", "reply", "plan", "ack",
    "handoff", "forum", "forum-note", "coordination", "secret",
];

/// The active kind vocabulary: the single-source `$HUB_MESH_DIR/KINDS` file when
/// present and non-empty (exact parity with the shell ends), else the embedded
/// `MESH_KINDS` mirror. Never fails on a missing file — unlike the shell ends,
/// this binary legitimately runs on hosts without `private-context` checked out,
/// where the embedded mirror is the safe default.
fn mesh_kinds() -> Vec<String> {
    mesh_kinds_from(std::env::var("HUB_MESH_DIR").ok().as_deref())
}

/// The pure core of `mesh_kinds`, split from the environment read so tests can
/// exercise it WITHOUT mutating the process environment. They previously did
/// (`set_var`/`remove_var("HUB_MESH_DIR")` in two `#[test]`s at the bottom of
/// this file): cargo runs tests on threads sharing one environment, so either
/// test could land its mutation between the other's write and read — a
/// probabilistic red no green run can disprove (flagged by kimi-code reviewing
/// dp-web4/hestia#57; confirmed by second-reader inspection 2026-07-27).
fn mesh_kinds_from(hub_mesh_dir: Option<&str>) -> Vec<String> {
    if let Some(dir) = hub_mesh_dir {
        if let Ok(text) = std::fs::read_to_string(std::path::Path::new(dir).join("KINDS")) {
            // Mirror the shell end EXACTLY:
            //   grep -Ev '^[[:space:]]*(#|$)' | sed 's/[[:space:]]*#.*$//'
            //
            // The second clause was missing here, and the comment claimed "kind lines carry
            // no inline comments". They do now — the vocabulary gained fractal roots
            // documented in place (`review  # review.request | review.request.pr`). So this
            // end parsed the whole line as one entry, matched nothing, and would have failed
            // the sender CLOSED on every legitimate kind for any host that set HUB_MESH_DIR
            // — which is the documented way to put all three ends on one source.
            //
            // It never fired because HUB_MESH_DIR is unset wherever we emit, so the embedded
            // mirror was used and worked: a reconciliation mechanism that would break the
            // moment anyone used it, sitting unused.
            let kinds: Vec<String> = text
                .lines()
                .filter(|l| {
                    let t = l.trim_start();
                    !t.is_empty() && !t.starts_with('#')
                })
                .map(|l| match l.find('#') {
                    Some(i) => l[..i].trim().to_string(),
                    None => l.trim().to_string(),
                })
                .filter(|l| !l.is_empty())
                .collect();
            if !kinds.is_empty() {
                return kinds;
            }
        }
    }
    MESH_KINDS.iter().map(|s| s.to_string()).collect()
}

/// Fail closed BEFORE any side effect if `kind` is outside the receivers' gate —
/// the port of the shell sender's `KIND_RE` check. Called first in
/// `cmd_hub_notify`, so an unknown kind aborts before the vault opens or a
/// channel is sealed (no dirty state, nothing emitted).
fn validate_mesh_kind(kind: &str) -> AnyResult<()> {
    validate_mesh_kind_in(&mesh_kinds(), kind)
}

/// The pure core of `validate_mesh_kind`, taking the vocabulary explicitly for
/// the same reason as `mesh_kinds_from`: tests must not need to mutate the
/// shared process environment to reach a specific vocabulary.
fn validate_mesh_kind_in(kinds: &[String], kind: &str) -> AnyResult<()> {
    // PREFIX ACCEPTANCE, matching the receive gate's `case "$kind" in "$entry".*)`.
    //
    // Kinds are fractal (dp, 2026-07-24): each dotted segment NARROWS the one before it, so
    // allowing `review` admits `review.request.pr` with no vocabulary edit and no receiver
    // restart. This end compared with `==` only, so it would have refused to SEND a
    // specialization the receiver would happily ACCEPT — a false-closed that silently caps
    // the vocabulary at its roots and makes the fractal scheme unusable from hestia.
    //
    // A segment boundary is required: `reviewer` is NOT a child of `review`. Matching on a
    // bare string prefix would turn a narrowing rule into a substring rule, which is how an
    // allowlist quietly becomes a suffix wildcard.
    // SHAPE GATE FIRST, mirroring the receive end's:
    //     ''|*[!A-Za-z0-9._-]*)  -> charset
    //     .*|*.)                 -> no empty leading/trailing segment
    //     *..*)                  -> no empty interior segment
    // Without it `review.` prefix-matches `review` and is admitted, which is a malformed
    // kind the receiver would refuse — the sender's gate must not be laxer than the gate it
    // is predicting, or its whole purpose (never emit what will be silently consumed) is
    // inverted into emitting what will be silently dropped.
    let well_formed = !kind.is_empty()
        && kind
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
        && !kind.starts_with('.')
        && !kind.ends_with('.')
        && !kind.contains("..");
    let accepted = well_formed
        && kinds
            .iter()
            .any(|k| k == kind || kind.strip_prefix(k.as_str()).is_some_and(|r| r.starts_with('.')));
    if !accepted {
        anyhow::bail!(
            "unknown mesh kind '{kind}' — receivers' KINDS gate would silently drop \
             (and consume) it. valid kinds: {}",
            kinds.join(", ")
        );
    }
    Ok(())
}

/// `hub notify` — emit a `referenced_act` to a peer through the sealed member↔hub
/// channel, signed with the vault member key. The hub queues it in the peer's
/// mailbox; the peer's `hub-watch` drains it into a work session. This is the
/// hestia-native equivalent of the mesh `hub-notify.sh` + `channel_client`, but it
/// signs from the sealed vault instead of a raw key file — so an AI-owned /
/// hestia-led member (whose pinned key lives in the vault, not `~/.web4/*.bin`) can
/// participate in the event-driven mesh with its actual pinned identity.
fn cmd_hub_notify(
    home: &std::path::Path,
    peer: &str,
    kind: &str,
    pointer: &str,
    target: &str,
) -> AnyResult<()> {
    // Preflight (O): reject a kind the receivers' gate would silently drop, BEFORE
    // opening the vault or sealing a channel — no side effect precedes this check.
    validate_mesh_kind(kind)?;

    let vault = open_vault(home)?;
    let store = HubStore::load(&vault)?;
    let conn = pick_connection(&store, target)?;
    let keypair = member_signing_keypair(&vault, &conn.member_key_source)?;
    let rest = abs_rest(&conn.url, &conn.rest_endpoint)?;
    let client = HubClient::new();
    let rt = tokio::runtime::Runtime::new()?;

    let channel = rt
        .block_on(client.open_channel(&conn.url, uuid::Uuid::new_v4()))
        .context("opening sealed channel to hub")?;

    // Peer: accept a raw LCT uuid, else resolve the display name through the sealed hub roster.
    let peer_lct: uuid::Uuid = match uuid::Uuid::parse_str(peer) {
        Ok(u) => u,
        Err(_) => rt
            .block_on(client.resolve_member_by_name(&rest, &channel, &keypair, conn.our_lct_id, peer))
            .with_context(|| format!("resolving peer '{peer}' via hub roster"))?,
    };

    // H-008 content binding: tie the notice to a specific version of the pointed-at
    // substance (git head SHA for a PR, sha256 for a file/opaque pointer).
    let content_hash = compute_content_hash(pointer);
    let args = serde_json::json!({
        "to": { "to": "peer", "lct_id": peer_lct },
        "kind": kind,
        "pointer_uri": pointer,
        "content_hash": content_hash,
    });

    // Seal {tool: referenced_act, args} on the same channel and POST. channel_query
    // adds the nonce + issued_at freshness fields and opens the sealed response.
    let out = rt
        .block_on(client.channel_query(
            &rest, &channel, &keypair, conn.our_lct_id, "referenced_act", args,
        ))
        .context("posting referenced_act to hub channel (is your member key pinned?)")?;

    let idx = out
        .get("entry_index")
        .and_then(|v| v.as_u64())
        .map(|n| n.to_string())
        .unwrap_or_else(|| "?".into());
    println!("[hub notify] -> {peer} ({peer_lct}) kind={kind} ledger={idx} hash={content_hash}");
    println!("  pointer: {pointer}");
    Ok(())
}

/// `hub notifications` — drain this member's hub mailbox(es) over the sealed
/// channel, signed with the vault member key. The receiver half of the mesh,
/// symmetric to `hub notify`: `hub-watch` calls this instead of the raw-key
/// `channel_client … notifications`, so a hestia-led / AI-owned member (vault-sealed
/// key, no `~/.web4/*.bin`) can receive as well as send.
///
/// Multi-hub by default: with no `--target`, drains EVERY joined hub and merges the
/// notices (each tagged with its source `hub` / `hub_url`). CONSUME-ONCE — the
/// `notifications` channel tool removes what it returns, so the emitted output IS the
/// delivery; the caller (hub-watch) must handle/dead-letter each notice. The
/// `{"notifications":[…]}` JSON is the only thing on stdout (hub-watch-parser
/// compatible); a per-hub drain failure goes to stderr and does not abort the rest.
fn cmd_hub_notifications(home: &std::path::Path, target: &str) -> AnyResult<()> {
    let vault = open_vault(home)?;
    let store = HubStore::load(&vault)?;
    let client = HubClient::new();
    let rt = tokio::runtime::Runtime::new()?;

    let conns: Vec<HubConnection> = if target.is_empty() {
        store.connections.clone()
    } else {
        vec![pick_connection(&store, target)?]
    };
    if conns.is_empty() {
        anyhow::bail!("not connected to any hub -- `hestia hub connect <url>` first");
    }

    let mut notices: Vec<serde_json::Value> = Vec::new();
    for conn in &conns {
        // Per-hub isolation: one unreachable hub must not drop the others' notices.
        let drained = (|| -> AnyResult<serde_json::Value> {
            let keypair = member_signing_keypair(&vault, &conn.member_key_source)?;
            let rest = abs_rest(&conn.url, &conn.rest_endpoint)?;
            let channel = rt.block_on(client.open_channel(&conn.url, uuid::Uuid::new_v4()))?;
            rt.block_on(client.channel_query(
                &rest, &channel, &keypair, conn.our_lct_id, "notifications", serde_json::json!({}),
            ))
        })();
        match drained {
            Ok(out) => {
                if let Some(arr) = out.get("notifications").and_then(|n| n.as_array()) {
                    for n in arr {
                        let mut n = n.clone();
                        if let Some(obj) = n.as_object_mut() {
                            obj.insert("hub".into(), serde_json::json!(conn.hub_lct_id.to_string()));
                            obj.insert("hub_url".into(), serde_json::json!(conn.url.clone()));
                        }
                        notices.push(n);
                    }
                }
            }
            Err(e) => eprintln!("[hub notifications] drain of {} failed: {e:#}", conn.url),
        }
    }

    println!("{}", serde_json::to_string(&serde_json::json!({ "notifications": notices }))?);
    Ok(())
}

fn receiver_router_lct(vault: &Vault, explicit: Option<&str>) -> AnyResult<String> {
    if let Some(v) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(v.to_string());
    }
    hestia::sovereign::Sovereign::persisted_lct_id(vault).ok_or_else(|| anyhow::anyhow!(
        "no persisted router/parent LCT; pass --parent explicitly (the current fallback is the \
         local sovereign until the machine-entity migration lands)"
    ))
}

fn cmd_receiver_bind(
    home: &std::path::Path,
    child: &str,
    target: &str,
    member_lct: Option<uuid::Uuid>,
    channel_key: Option<String>,
    parent: Option<&str>,
    reason: &str,
) -> AnyResult<()> {
    use hestia::hub::MemberKeySource;

    anyhow::ensure!(!reason.trim().is_empty(), "--reason is required");
    let mut vault = open_vault(home)?;
    let router_lct = receiver_router_lct(&vault, parent)?;
    let registry = hestia::member_registry::load_members(&vault);
    let resolved = registry.resolve_child_of(&router_lct, child)?;
    let (plugin_id, child_lct) = match resolved {
        hestia::member_registry::LocalChildResolution::Local(m) => {
            (m.plugin_id.to_string(), m.lct.lct_id())
        }
        hestia::member_registry::LocalChildResolution::KnownButNotChild(m) => anyhow::bail!(
            "'{child}' resolves to '{}' ({}) but is not parent-bound to router {}; \
             refusing to create a local mailbox route",
            m.plugin_id, m.lct.lct_id(), router_lct
        ),
        hestia::member_registry::LocalChildResolution::Unknown => anyhow::bail!(
            "'{child}' does not resolve to a registered local member"
        ),
    };

    // HubStore is only an ENDPOINT template here. It historically models one CLI
    // identity per Hub URL and therefore deliberately rejects a second connection
    // to the same URL. The receiver interface below carries its OWN Hub member
    // identity/key, so N children can share this endpoint without changing that
    // older contract.
    let hubs = HubStore::load(&vault)?;
    let template = pick_connection(&hubs, target)?;
    let hub_member_lct = member_lct.unwrap_or(template.our_lct_id);
    let key_source = match channel_key {
        Some(path) => MemberKeySource::ChannelKeyFile { path },
        None if hub_member_lct == template.our_lct_id => template.member_key_source.clone(),
        None => anyhow::bail!(
            "--member-lct {hub_member_lct} differs from the template connection's member {}; \
             provide --channel-key <raw-32-byte-seed-file> so Hestia does not guess a credential",
            template.our_lct_id
        ),
    };

    let keypair = member_signing_keypair(&vault, &key_source)
        .context("resolving receiver mailbox credential")?;
    let client = HubClient::new();
    let rt = tokio::runtime::Runtime::new()?;
    let rest = abs_rest(&template.url, &template.rest_endpoint)?;

    // Verify both halves NOW; drain re-verifies them every pass.
    let discovered = rt.block_on(client.discover(&template.url))
        .context("re-discovering Hub before receiver bind")?;
    anyhow::ensure!(
        discovered.hub_lct_id == template.hub_lct_id,
        "refusing receiver bind: endpoint {} now advertises Hub {}, expected {}",
        template.url, discovered.hub_lct_id, template.hub_lct_id
    );
    let pinned = rt
        .block_on(client.resolve_member_pubkey(&rest, template.hub_lct_id, hub_member_lct))
        .with_context(|| format!("resolving Hub pin for {hub_member_lct}"))?;
    anyhow::ensure!(
        pinned.to_hex() == keypair.verifying_key().to_hex(),
        "refusing receiver bind: configured key differs from the Hub pin for {hub_member_lct}"
    );

    let mut table = hestia::receiver_routing::ReceiverRoutingTable::load(&vault)
        .context("loading receiver routing table (unreadable is not empty)")?;
    let binding_id = uuid::Uuid::new_v4();
    table.bind_local(hestia::receiver_routing::LocalMailboxBinding {
        binding_id,
        child_lct: child_lct.clone(),
        hub_url: template.url.clone(),
        hub_lct_id: template.hub_lct_id,
        rest_endpoint: rest,
        hub_member_lct,
        member_key_source: key_source,
        reason: reason.trim().to_string(),
        set_by: "hestia-cli".into(),
        set_at: chrono::Utc::now().timestamp().max(0) as u64,
    })?;
    table.save(&mut vault)?;

    println!("Receiver local interface bound:");
    println!("  router:       {router_lct}");
    println!("  child:        {plugin_id} ({child_lct})");
    println!("  interface:    {binding_id}");
    println!("  hub:          {} ({})", template.hub_lct_id, template.url);
    println!("  hub member:   {hub_member_lct}");
    println!("  credential:   verified against Hub pin");
    println!("  wake:         none (delivery only)");
    Ok(())
}

fn write_new_router_channel_key(
    home: &std::path::Path,
    member_lct: uuid::Uuid,
    seed: &[u8; 32],
) -> AnyResult<String> {
    let dir = home.join("router-memberships");
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("creating router membership directory {}", dir.display()))?;

    // Owner-only directory and key on every platform (hestia #342): 0o700/0o600 on Unix as before,
    // an owner-only protected DACL on Windows, where these calls used to be skipped.
    hestia::fsperm::restrict_dir(&dir)
        .with_context(|| format!("securing router membership directory {}", dir.display()))?;

    let path = dir.join(format!("{member_lct}.key"));
    hestia::fsperm::write_private_new(&path, seed)
        .with_context(|| format!("creating dedicated router key {}", path.display()))?;
    #[cfg(unix)]
    {
        // The vault record written next makes this pathname authoritative.
        // fsync the directory entry before that record can commit, otherwise a
        // power loss can leave "membership persisted, key filename vanished"
        // even though the key file's own bytes were synced.
        let dir_handle = std::fs::File::open(&dir)
            .with_context(|| format!("opening router membership directory {}", dir.display()))?;
        dir_handle
            .sync_all()
            .with_context(|| format!("syncing router membership directory {}", dir.display()))?;
    }

    Ok(path.to_string_lossy().into_owned())
}

fn cmd_receiver_router_join(
    home: &std::path::Path,
    target: &str,
    name: &str,
    parent: Option<&str>,
    reason: &str,
) -> AnyResult<()> {
    use hestia::hub::MemberKeySource;
    use hestia::router_membership::{RouterMembership, RouterMembershipStore};

    anyhow::ensure!(!name.trim().is_empty(), "--name is required");
    anyhow::ensure!(!reason.trim().is_empty(), "--reason is required");

    let mut vault = open_vault(home)?;
    let router_lct = receiver_router_lct(&vault, parent)?;
    anyhow::ensure!(
        router_lct.starts_with("lct:web4:mb32:"),
        "router identity must be canonical lct:web4:mb32:*, got {router_lct}"
    );

    let hubs = HubStore::load(&vault)?;
    let template = pick_connection(&hubs, target)?;
    let rest = abs_rest(&template.url, &template.rest_endpoint)?;

    let mut memberships = RouterMembershipStore::load(&vault)?;
    let existing = memberships
        .find(template.hub_lct_id, &router_lct)
        .cloned();

    let membership = if let Some(existing) = existing {
        anyhow::ensure!(
            existing.name == name.trim(),
            "router membership already exists as name '{}' on Hub {}; retry with that exact --name",
            existing.name,
            existing.hub_lct_id
        );
        anyhow::ensure!(
            existing.reason == reason.trim(),
            "router membership already exists with reason '{}'; retries must not rewrite provenance",
            existing.reason
        );
        existing
    } else {
        let keypair = web4_core::crypto::KeyPair::generate();
        let member_lct = uuid::Uuid::new_v4();
        let seed = keypair.secret_key_bytes();
        let key_path = write_new_router_channel_key(home, member_lct, &seed)?;

        let created = RouterMembership {
            router_lct: router_lct.clone(),
            hub_lct_id: template.hub_lct_id,
            hub_url: template.url.clone(),
            rest_endpoint: rest.clone(),
            hub_member_lct: member_lct,
            channel_key_path: key_path,
            name: name.trim().to_string(),
            reason: reason.trim().to_string(),
            requested_at: chrono::Utc::now().timestamp().max(0) as u64,
            admitted_at: None,
            interface_binding_id: None,
            certificate: None,
        };

        // Persist identity BEFORE network I/O. A dropped join response must not
        // mint a second UUID/key when the operator retries this command.
        memberships.insert_new(created.clone())?;
        memberships.save(&mut vault)?;
        created
    };

    let key_source = MemberKeySource::ChannelKeyFile {
        path: membership.channel_key_path.clone(),
    };
    let keypair = member_signing_keypair(&vault, &key_source)
        .context("loading persisted dedicated router key")?;
    let client = HubClient::new();
    let rt = tokio::runtime::Runtime::new()?;

    let discovered = rt
        .block_on(client.discover(&template.url))
        .context("re-discovering Hub before router join")?;
    anyhow::ensure!(
        discovered.hub_lct_id == membership.hub_lct_id,
        "refusing router join: endpoint {} advertises Hub {}, persisted request belongs to {}",
        template.url,
        discovered.hub_lct_id,
        membership.hub_lct_id
    );

    let outcome = rt.block_on(client.join(
        &rest,
        membership.hub_lct_id,
        membership.hub_member_lct,
        &keypair,
        Some(membership.name.clone()),
    ))?;

    match outcome {
        hestia::hub::JoinOutcome::Escalated { reason: escalation } => {
            println!("Dedicated router membership submitted — pending Sovereign approval:");
            println!("  router LCT:   {}", membership.router_lct);
            println!("  Hub:          {} ({})", membership.hub_lct_id, membership.hub_url);
            println!("  Hub member:   {}", membership.hub_member_lct);
            println!("  display name: {}", membership.name);
            println!("  key handle:   {}", membership.channel_key_path);
            println!("  status:       pending ({escalation})");
            println!();
            println!("After the Hub operator admits THIS SAME member UUID, rerun this exact command.");
            println!("The persisted UUID/key will be reused; no second router identity is minted.");
            return Ok(());
        }
        hestia::hub::JoinOutcome::Admitted(_resp) => {}
    }

    // Admission is not trusted merely because /join said success: resolve the
    // pinned key back from the Hub and compare it to the persisted unattended
    // key before binding any routing interface.
    let pinned = rt
        .block_on(client.resolve_member_pubkey(
            &rest,
            membership.hub_lct_id,
            membership.hub_member_lct,
        ))
        .context("resolving admitted router member pin")?;
    anyhow::ensure!(
        pinned.to_hex() == keypair.verifying_key().to_hex(),
        "admitted router member {} is pinned to a different key",
        membership.hub_member_lct
    );

    let mut table = hestia::receiver_routing::ReceiverRoutingTable::load(&vault)
        .context("loading receiver routing table (unreadable is not empty)")?;

    let existing_interface = table
        .router_ingress
        .iter()
        .find(|b| {
            b.router_lct == membership.router_lct
                && b.hub_lct_id == membership.hub_lct_id
                && b.hub_member_lct == membership.hub_member_lct
        })
        .map(|b| b.binding_id);

    let interface_binding_id = if let Some(id) = existing_interface {
        id
    } else {
        let id = uuid::Uuid::new_v4();
        table.bind_router_ingress(hestia::receiver_routing::RouterIngressBinding {
            binding_id: id,
            router_lct: membership.router_lct.clone(),
            hub_url: template.url.clone(),
            hub_lct_id: membership.hub_lct_id,
            rest_endpoint: rest.clone(),
            hub_member_lct: membership.hub_member_lct,
            member_key_source: key_source,
            reason: membership.reason.clone(),
            set_by: "hestia-cli:receiver-router-join".into(),
            set_at: chrono::Utc::now().timestamp().max(0) as u64,
        })?;
        table.save(&mut vault)?;
        id
    };

    {
        let stored = memberships
            .find_mut(membership.hub_lct_id, &membership.router_lct)
            .ok_or_else(|| anyhow::anyhow!("persisted router membership disappeared"))?;
        stored.admitted_at.get_or_insert_with(|| {
            chrono::Utc::now().timestamp().max(0) as u64
        });
        stored.interface_binding_id = Some(interface_binding_id);
    }
    memberships.save(&mut vault)?;

    println!("Dedicated router membership admitted and bound:");
    println!("  router LCT:   {}", membership.router_lct);
    println!("  Hub:          {} ({})", membership.hub_lct_id, template.url);
    println!("  Hub member:   {}", membership.hub_member_lct);
    println!("  interface:    {interface_binding_id}");
    println!("  key handle:   {}", membership.channel_key_path);
    println!("  primary Hub connection: unchanged");
    println!();
    println!("REQUIRED operator step (one-way, run on the Hub operator plane):");
    println!(
        "  POST /admin/api/members/{}/mailbox-receipts  {{\"reason\":\"F3 dedicated router interface for {}\"}}",
        membership.hub_member_lct,
        membership.router_lct
    );
    println!("Do NOT substitute the legacy seat/machine member UUID here.");
    println!("After enrollment, hestia hub receiver-drain is the receipt-mode proof.");
    Ok(())
}

fn cmd_receiver_router_bind(
    home: &std::path::Path,
    target: &str,
    member_lct: Option<uuid::Uuid>,
    channel_key: Option<String>,
    parent: Option<&str>,
    reason: &str,
) -> AnyResult<()> {
    use hestia::hub::MemberKeySource;

    anyhow::ensure!(!reason.trim().is_empty(), "--reason is required");
    let mut vault = open_vault(home)?;
    let router_lct = receiver_router_lct(&vault, parent)?;
    let hubs = HubStore::load(&vault)?;
    let template = pick_connection(&hubs, target)?;
    let hub_member_lct = member_lct.unwrap_or(template.our_lct_id);
    let key_source = match channel_key {
        Some(path) => MemberKeySource::ChannelKeyFile { path },
        None if hub_member_lct == template.our_lct_id => template.member_key_source.clone(),
        None => anyhow::bail!(
            "--member-lct {hub_member_lct} differs from the template connection's member {}; \
             provide --channel-key so the router does not guess a credential",
            template.our_lct_id
        ),
    };

    let keypair = member_signing_keypair(&vault, &key_source)
        .context("resolving router interface credential")?;
    let client = HubClient::new();
    let rt = tokio::runtime::Runtime::new()?;
    let rest = abs_rest(&template.url, &template.rest_endpoint)?;
    let discovered = rt.block_on(client.discover(&template.url))
        .context("re-discovering Hub before router interface bind")?;
    anyhow::ensure!(
        discovered.hub_lct_id == template.hub_lct_id,
        "refusing router bind: endpoint {} now advertises Hub {}, expected {}",
        template.url, discovered.hub_lct_id, template.hub_lct_id
    );
    let pinned = rt.block_on(
        client.resolve_member_pubkey(&rest, template.hub_lct_id, hub_member_lct)
    ).with_context(|| format!("resolving Hub pin for router member {hub_member_lct}"))?;
    anyhow::ensure!(
        pinned.to_hex() == keypair.verifying_key().to_hex(),
        "refusing router bind: configured key differs from Hub pin for {hub_member_lct}"
    );

    let mut table = hestia::receiver_routing::ReceiverRoutingTable::load(&vault)
        .context("loading receiver routing table (unreadable is not empty)")?;
    let binding_id = uuid::Uuid::new_v4();
    table.bind_router_ingress(hestia::receiver_routing::RouterIngressBinding {
        binding_id,
        router_lct: router_lct.clone(),
        hub_url: template.url.clone(),
        hub_lct_id: template.hub_lct_id,
        rest_endpoint: rest,
        hub_member_lct,
        member_key_source: key_source,
        reason: reason.trim().to_string(),
        set_by: "hestia-cli".into(),
        set_at: chrono::Utc::now().timestamp().max(0) as u64,
    })?;
    table.save(&mut vault)?;

    println!("Router interface bound:");
    println!("  router:       {router_lct}");
    println!("  interface:    {binding_id}");
    println!("  hub:          {} ({})", template.hub_lct_id, template.url);
    println!("  hub member:   {hub_member_lct}");
    println!("  credential:   verified against Hub pin");
    println!("  delivery:     receipt-mode route.forward only");
    Ok(())
}

fn write_public_evidence_atomic(path: &std::path::Path, bytes: &[u8]) -> AnyResult<()> {
    use std::io::Write;

    anyhow::ensure!(
        !path.exists(),
        "refusing to overwrite public certificate evidence {}; choose a new --out path",
        path.display()
    );
    let parent = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    std::fs::create_dir_all(parent)
        .with_context(|| format!("creating certificate directory {}", parent.display()))?;
    let tmp = parent.join(format!(
        ".{}.tmp-{}",
        path.file_name().and_then(|v| v.to_str()).unwrap_or("router-cert"),
        uuid::Uuid::new_v4().simple()
    ));
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&tmp)
        .with_context(|| format!("creating temporary certificate {}", tmp.display()))?;
    file.write_all(bytes)
        .with_context(|| format!("writing temporary certificate {}", tmp.display()))?;
    file.sync_all()
        .with_context(|| format!("fsync temporary certificate {}", tmp.display()))?;
    drop(file);
    std::fs::rename(&tmp, path)
        .with_context(|| format!("publishing router certificate {}", path.display()))?;
    let _ = hestia::fsync::sync_dir(parent);
    Ok(())
}

fn cmd_receiver_router_certify(
    home: &std::path::Path,
    target: &str,
    parent: Option<&str>,
    out: Option<&str>,
) -> AnyResult<()> {
    use hestia::hub::MemberKeySource;
    use hestia::router_certificate::{
        RouterInterfaceCertificate, RouterInterfaceCertificatePayload,
        RECEIPT_PROTOCOL, ROUTER_CERT_PROTOCOL,
    };
    use hestia::router_membership::RouterMembershipStore;

    let mut vault = open_vault(home)?;
    let router_lct = receiver_router_lct(&vault, parent)?;
    let hubs = HubStore::load(&vault)?;
    let template = pick_connection(&hubs, target)?;
    let mut memberships = RouterMembershipStore::load(&vault)?;
    let membership = memberships
        .find(template.hub_lct_id, &router_lct)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!(
            "no dedicated router membership for {} on Hub {}; run receiver-router-join first",
            router_lct, template.hub_lct_id
        ))?;
    anyhow::ensure!(
        membership.admitted_at.is_some(),
        "dedicated router membership {} is not recorded as admitted",
        membership.hub_member_lct
    );
    let interface_id = membership.interface_binding_id.ok_or_else(|| anyhow::anyhow!(
        "dedicated router membership {} has no bound router interface",
        membership.hub_member_lct
    ))?;

    let table = hestia::receiver_routing::ReceiverRoutingTable::load(&vault)
        .context("loading receiver routing table (unreadable is not empty)")?;
    let iface = table.router_ingress_by_id(interface_id)
        .ok_or_else(|| anyhow::anyhow!(
            "router membership points at missing interface {interface_id}"
        ))?;
    anyhow::ensure!(
        iface.router_lct == membership.router_lct
            && iface.hub_lct_id == membership.hub_lct_id
            && iface.hub_member_lct == membership.hub_member_lct,
        "router membership/interface identity tuple does not match"
    );

    let member_source = MemberKeySource::ChannelKeyFile {
        path: membership.channel_key_path.clone(),
    };
    let member_key = member_signing_keypair(&vault, &member_source)
        .context("loading dedicated router membership key")?;
    let router_key = hestia::sovereign::Sovereign::persisted_signing_keypair(&vault)
        .context("loading persisted canonical router/Society key")?;
    anyhow::ensure!(
        web4_core::derive_lct_id(&router_key.verifying_key()) == membership.router_lct,
        "persisted router/Society key does not derive {}",
        membership.router_lct
    );

    let client = HubClient::new();
    let rt = tokio::runtime::Runtime::new()?;
    let discovered = rt.block_on(client.discover(&membership.hub_url))
        .context("re-discovering Hub before router certification")?;
    anyhow::ensure!(
        discovered.hub_lct_id == membership.hub_lct_id,
        "router certificate endpoint advertises Hub {}, expected {}",
        discovered.hub_lct_id, membership.hub_lct_id
    );
    let rest = abs_rest(&membership.hub_url, &membership.rest_endpoint)?;
    let pinned = rt.block_on(client.resolve_member_pubkey(
        &rest,
        membership.hub_lct_id,
        membership.hub_member_lct,
    )).context("resolving dedicated router Hub-member pin")?;
    anyhow::ensure!(
        pinned.to_hex() == member_key.verifying_key().to_hex(),
        "dedicated router member {} is pinned to a different key",
        membership.hub_member_lct
    );

    // Capability proof is intentionally non-destructive. On a legacy mailbox
    // notifications_fetch refuses; on a receipt mailbox it returns the current
    // page without consuming or ACKing any notice.
    let channel = rt.block_on(client.open_channel(&membership.hub_url, uuid::Uuid::new_v4()))
        .context("opening Hub channel for receipt-mode proof")?;
    anyhow::ensure!(
        channel.hub_lct_id == membership.hub_lct_id,
        "receipt probe opened the wrong Hub identity"
    );
    let probe = rt.block_on(client.channel_query(
        &rest,
        &channel,
        &member_key,
        membership.hub_member_lct,
        "notifications_fetch",
        serde_json::json!({"limit": 1}),
    )).context("probing dedicated router receipt-mode mailbox")?;
    anyhow::ensure!(
        probe.get("protocol").and_then(serde_json::Value::as_str) == Some(RECEIPT_PROTOCOL),
        "dedicated router mailbox did not return receipt protocol {RECEIPT_PROTOCOL}"
    );
    anyhow::ensure!(
        probe.get("notifications").is_some_and(serde_json::Value::is_array),
        "receipt-mode proof returned no notifications array"
    );

    let payload = RouterInterfaceCertificatePayload {
        protocol: ROUTER_CERT_PROTOCOL.to_string(),
        router_lct: membership.router_lct.clone(),
        router_pubkey_hex: router_key.verifying_key().to_hex(),
        hub_lct_id: membership.hub_lct_id,
        hub_member_lct: membership.hub_member_lct,
        hub_member_pubkey_hex: pinned.to_hex(),
        interface_binding_id: interface_id,
        receipt_protocol: RECEIPT_PROTOCOL.to_string(),
        issued_at: chrono::Utc::now().timestamp().max(1) as u64,
    };
    let cert = RouterInterfaceCertificate::issue(payload, &router_key, &member_key)?;
    let fingerprint = cert.fingerprint()?;

    memberships
        .find_mut(membership.hub_lct_id, &membership.router_lct)
        .ok_or_else(|| anyhow::anyhow!("persisted router membership disappeared"))?
        .certificate = Some(cert.clone());
    memberships.save(&mut vault)?;

    let bytes = serde_json::to_vec_pretty(&cert)?;
    if let Some(path) = out.map(str::trim).filter(|v| !v.is_empty()) {
        write_public_evidence_atomic(std::path::Path::new(path), &bytes)?;
    }
    println!("{}", String::from_utf8(bytes).expect("certificate JSON is UTF-8"));
    eprintln!("router certificate fingerprint: {fingerprint}");
    eprintln!("receipt-mode capability: verified non-destructively");
    Ok(())
}

fn cmd_receiver_neighbor(
    home: &std::path::Path,
    next_hop: &str,
    interface: uuid::Uuid,
    peer_certificate: &str,
    reason: &str,
) -> AnyResult<()> {
    anyhow::ensure!(!next_hop.trim().is_empty(), "next_hop is required");
    anyhow::ensure!(!reason.trim().is_empty(), "--reason is required");
    let cert_bytes = std::fs::read(peer_certificate)
        .with_context(|| format!("reading peer router certificate {peer_certificate}"))?;
    let cert = hestia::router_certificate::RouterInterfaceCertificate::from_json_bytes(&cert_bytes)
        .context("verifying peer router-interface certificate")?;
    anyhow::ensure!(
        cert.payload.router_lct == next_hop.trim(),
        "--next-hop {} does not match certificate router {}",
        next_hop.trim(), cert.payload.router_lct
    );

    let mut vault = open_vault(home)?;
    let mut table = hestia::receiver_routing::ReceiverRoutingTable::load(&vault)
        .context("loading receiver routing table (unreadable is not empty)")?;
    let iface = table.router_ingress_by_id(interface).cloned()
        .ok_or_else(|| anyhow::anyhow!("router interface {interface} does not exist"))?;
    anyhow::ensure!(
        iface.router_lct != next_hop.trim(),
        "a router cannot install itself as its own next hop"
    );
    anyhow::ensure!(
        iface.hub_lct_id == cert.payload.hub_lct_id,
        "peer certificate belongs to Hub {}, local interface {} belongs to Hub {}",
        cert.payload.hub_lct_id, interface, iface.hub_lct_id
    );

    // Re-prove our side of the link and compare the peer certificate against
    // the Hub's live key projection. The certificate proves possession at
    // issuance; the live pin check prevents accepting a stale cert after rekey.
    let keypair = member_signing_keypair(&vault, &iface.member_key_source)
        .context("resolving local router interface credential")?;
    let client = HubClient::new();
    let rt = tokio::runtime::Runtime::new()?;
    let rest = abs_rest(&iface.hub_url, &iface.rest_endpoint)?;
    let ours = rt.block_on(
        client.resolve_member_pubkey(&rest, iface.hub_lct_id, iface.hub_member_lct)
    ).with_context(|| format!("resolving local Hub pin for {}", iface.hub_member_lct))?;
    anyhow::ensure!(
        ours.to_hex() == keypair.verifying_key().to_hex(),
        "router interface {interface} credential no longer matches its Hub pin"
    );
    let peer_pin = rt.block_on(client.resolve_member_pubkey(
        &rest,
        iface.hub_lct_id,
        cert.payload.hub_member_lct,
    )).with_context(|| format!(
        "peer Hub member {} is not resolvable on {}",
        cert.payload.hub_member_lct, iface.hub_url
    ))?;
    anyhow::ensure!(
        peer_pin.to_hex() == cert.payload.hub_member_pubkey_hex,
        "peer certificate key is stale or does not match the live Hub pin for {}",
        cert.payload.hub_member_lct
    );

    let fingerprint = cert.fingerprint()?;
    let candidate_link_id = uuid::Uuid::new_v4();
    table.bind_neighbor(hestia::receiver_routing::RouterNeighbor {
        link_id: candidate_link_id,
        next_hop_lct: cert.payload.router_lct.clone(),
        interface_binding_id: interface,
        next_hop_hub_member_lct: cert.payload.hub_member_lct,
        peer_certificate: Some(cert.clone()),
        reason: reason.trim().to_string(),
        set_by: "hestia-cli:verified-router-certificate".into(),
        set_at: chrono::Utc::now().timestamp().max(0) as u64,
    })?;
    let link_id = table
        .neighbor(&cert.payload.router_lct)
        .map(|n| n.link_id)
        .ok_or_else(|| anyhow::anyhow!(
            "certified neighbor disappeared before save"
        ))?;
    table.save(&mut vault)?;

    println!("Router neighbor bound from certificate:");
    println!("  next hop:     {}", cert.payload.router_lct);
    println!("  link:         {link_id}");
    println!("  local iface:  {interface}");
    println!("  peer iface:   {}", cert.payload.interface_binding_id);
    println!("  Hub member:   {}", cert.payload.hub_member_lct);
    println!("  certificate:  {fingerprint}");
    println!("  live Hub pin: verified");
    Ok(())
}


fn cmd_receiver_unbind(home: &std::path::Path, child: &str) -> AnyResult<()> {
    // This removes a CHILD-SPECIFIC HUB INGRESS interface, not the child's
    // parent/local route. Only direct Hub receipt custody pins this resource.
    let (mut vault, passphrase) = open_vault_with_passphrase(home)?;
    let registry = hestia::member_registry::load_members(&vault);
    let canonical = registry
        .resolve_reference(child)?
        .map(|m| m.lct.lct_id())
        .unwrap_or_else(|| child.to_string());
    let mut table = hestia::receiver_routing::ReceiverRoutingTable::load(&vault)
        .context("loading receiver routing table (unreadable is not empty)")?;
    let binding = table
        .local_binding(&canonical)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!(
            "no receiver local mailbox binding for '{child}' ({canonical})"
        ))?;

    let store_key = hestia::storage::storage_key(home, &passphrase)
        .map_err(|e| anyhow::anyhow!("deriving storage key: {e}"))?;
    let inbox = hestia::storage::SqliteInboxStore::open(home.join("inbox.db"), store_key)?;
    let inflight = inbox.hub_receipt_inflight_count(binding.binding_id)?;
    anyhow::ensure!(
        inflight == 0,
        "refusing to remove receiver Hub ingress interface {} for {}: {inflight} direct Hub receipt(s) \
         are still in flight; drain/ACK them first",
        binding.binding_id, canonical
    );

    anyhow::ensure!(table.unbind_local(&canonical), "receiver route disappeared during unbind");
    table.save(&mut vault)?;
    println!("Receiver local interface removed: {canonical} ({})", binding.binding_id);
    Ok(())
}

fn cmd_receiver_alias(
    home: &std::path::Path,
    legacy_address: &str,
    destination_lct: &str,
    reason: &str,
) -> AnyResult<()> {
    anyhow::ensure!(!reason.trim().is_empty(), "--reason is required");
    let mut vault = open_vault(home)?;
    let mut table = hestia::receiver_routing::ReceiverRoutingTable::load(&vault)
        .context("loading receiver routing table (unreadable is not empty)")?;
    table.bind_legacy_alias(hestia::receiver_routing::LegacyRouteAlias {
        legacy_address: legacy_address.trim().to_string(),
        destination_lct: destination_lct.trim().to_string(),
        delivery_authority: hestia::receiver_routing::LegacyDeliveryAuthority::Legacy,
        authority_reason: None,
        authority_set_by: String::new(),
        authority_set_at: 0,
        reason: reason.trim().to_string(),
        set_by: "hestia-cli".into(),
        set_at: chrono::Utc::now().timestamp().max(0) as u64,
    })?;
    table.save(&mut vault)?;
    println!(
        "Legacy route alias: {} -> {}  ({})",
        legacy_address.trim(),
        destination_lct.trim(),
        reason.trim()
    );
    Ok(())
}

fn receiver_cutover_preflight(
    home: &std::path::Path,
    vault: &Vault,
    passphrase: &str,
    legacy_address: &str,
    limit: u64,
    min_matches: usize,
    parent: Option<&str>,
) -> AnyResult<serde_json::Value> {
    anyhow::ensure!(limit > 0 && limit <= 10_000, "--limit/--parity-limit must be 1..10000");
    anyhow::ensure!(min_matches > 0 && min_matches <= 10_000, "--min-matches must be 1..10000");

    let legacy_address = legacy_address.trim();
    let router_lct = receiver_router_lct(vault, parent)?;
    let registry = hestia::member_registry::load_members(vault);
    let table = hestia::receiver_routing::ReceiverRoutingTable::load(vault)
        .context("loading receiver routing table (unreadable is not empty)")?;
    let alias = table.legacy_alias(legacy_address).cloned();

    let shadow = table.shadow_legacy_route(&registry, &router_lct, legacy_address)?;
    let mut structural_blockers = Vec::<String>::new();
    let mut current_next_hop_lct: Option<String> = None;
    let mut current_hub_member_lct: Option<String> = None;
    let mut current_peer_certificate_fingerprint: Option<String> = None;
    let mut current_peer_certificate_issued_at: Option<u64> = None;
    let mut current_local_certificate_fingerprint: Option<String> = None;
    let mut current_local_certificate_issued_at: Option<u64> = None;

    let authority = match alias.as_ref() {
        Some(a) => {
            if a.delivery_authority
                != hestia::receiver_routing::LegacyDeliveryAuthority::Legacy
            {
                structural_blockers.push(format!(
                    "edge authority is already '{}'; D3 cutover preflight requires legacy-authoritative shadow traffic",
                    a.delivery_authority.as_str()
                ));
            }
            Some(a.delivery_authority.as_str().to_string())
        }
        None => {
            structural_blockers.push("exact legacy alias is not configured".to_string());
            None
        }
    };

    match &shadow {
        hestia::receiver_routing::LegacyRouteShadow::Resolved { decision, .. } => {
            match decision {
                hestia::receiver_routing::RouteDecision::Forward {
                    next_hop_lct, ..
                } => {
                    current_next_hop_lct = Some(next_hop_lct.clone());
                    match table.neighbor(next_hop_lct) {
                        Some(n) => {
                            current_hub_member_lct =
                                Some(n.next_hop_hub_member_lct.to_string());

                            if let Some(iface) =
                                table.router_ingress_by_id(n.interface_binding_id)
                            {
                                let client = HubClient::new();
                                let rest = abs_rest(&iface.hub_url, &iface.rest_endpoint)?;
                                let runtime = tokio::runtime::Runtime::new();

                                // Peer proof: dual signatures + exact routing
                                // tuple + current Hub pin. A certificate whose
                                // key was later rotated is stale evidence.
                                match n.peer_certificate.as_ref() {
                                    None => structural_blockers.push(format!(
                                        "neighbor '{}' has no router-interface certificate",
                                        next_hop_lct
                                    )),
                                    Some(cert) => {
                                        let mut peer_ok = true;
                                        if let Err(e) = cert.verify() {
                                            structural_blockers.push(format!(
                                                "neighbor '{}' router certificate does not verify: {e:#}",
                                                next_hop_lct
                                            ));
                                            peer_ok = false;
                                        }
                                        if cert.payload.router_lct != *next_hop_lct {
                                            structural_blockers.push(format!(
                                                "neighbor '{}' certificate names router '{}'",
                                                next_hop_lct, cert.payload.router_lct
                                            ));
                                            peer_ok = false;
                                        }
                                        if cert.payload.hub_member_lct
                                            != n.next_hop_hub_member_lct
                                        {
                                            structural_blockers.push(format!(
                                                "neighbor '{}' certificate Hub member {} differs from configured {}",
                                                next_hop_lct,
                                                cert.payload.hub_member_lct,
                                                n.next_hop_hub_member_lct
                                            ));
                                            peer_ok = false;
                                        }
                                        if cert.payload.hub_lct_id != iface.hub_lct_id {
                                            structural_blockers.push(format!(
                                                "neighbor '{}' certificate is for Hub {}, local interface uses Hub {}",
                                                next_hop_lct,
                                                cert.payload.hub_lct_id,
                                                iface.hub_lct_id
                                            ));
                                            peer_ok = false;
                                        }

                                        if peer_ok {
                                            match &runtime {
                                                Err(e) => {
                                                    structural_blockers.push(format!(
                                                        "could not create runtime for live neighbor pin verification: {e}"
                                                    ));
                                                    peer_ok = false;
                                                }
                                                Ok(rt) => match rt.block_on(
                                                    client.resolve_member_pubkey(
                                                        &rest,
                                                        iface.hub_lct_id,
                                                        n.next_hop_hub_member_lct,
                                                    ),
                                                ) {
                                                    Ok(live_peer_key) => {
                                                        if live_peer_key.to_hex()
                                                            != cert.payload.hub_member_pubkey_hex
                                                        {
                                                            structural_blockers.push(format!(
                                                                "neighbor '{}' certificate key no longer matches live Hub pin for {}",
                                                                next_hop_lct,
                                                                n.next_hop_hub_member_lct
                                                            ));
                                                            peer_ok = false;
                                                        }
                                                    }
                                                    Err(e) => {
                                                        structural_blockers.push(format!(
                                                            "could not re-verify live Hub pin for neighbor '{}': {e:#}",
                                                            next_hop_lct
                                                        ));
                                                        peer_ok = false;
                                                    }
                                                },
                                            }
                                        }
                                        if peer_ok {
                                            match cert.fingerprint() {
                                                Ok(fp) => {
                                                    current_peer_certificate_fingerprint =
                                                        Some(fp);
                                                    current_peer_certificate_issued_at =
                                                        Some(cert.payload.issued_at);
                                                }
                                                Err(e) => structural_blockers.push(format!(
                                                    "neighbor '{}' certificate fingerprint failed: {e:#}",
                                                    next_hop_lct
                                                )),
                                            }
                                        }
                                    }
                                }

                                // Local proof: same exact local interface/member
                                // tuple, dual signatures, and CURRENT Hub pin.
                                match hestia::router_membership::RouterMembershipStore::load(vault) {
                                    Err(e) => structural_blockers.push(format!(
                                        "could not load local router membership evidence: {e:#}"
                                    )),
                                    Ok(store) => {
                                        match store.find(iface.hub_lct_id, &router_lct) {
                                            None => structural_blockers.push(format!(
                                                "local router {} has no dedicated membership record on Hub {}",
                                                router_lct, iface.hub_lct_id
                                            )),
                                            Some(m) => match m.certificate.as_ref() {
                                                None => structural_blockers.push(format!(
                                                    "local router interface {} has no issued router certificate",
                                                    iface.binding_id
                                                )),
                                                Some(cert) => {
                                                    let mut local_ok = true;
                                                    if let Err(e) = cert.verify() {
                                                        structural_blockers.push(format!(
                                                            "local router certificate does not verify: {e:#}"
                                                        ));
                                                        local_ok = false;
                                                    }
                                                    if cert.payload.router_lct != router_lct
                                                        || cert.payload.hub_lct_id
                                                            != iface.hub_lct_id
                                                        || cert.payload.hub_member_lct
                                                            != iface.hub_member_lct
                                                        || cert.payload.interface_binding_id
                                                            != iface.binding_id
                                                    {
                                                        structural_blockers.push(
                                                            "local router certificate does not bind the current interface/member tuple"
                                                                .to_string(),
                                                        );
                                                        local_ok = false;
                                                    }

                                                    if local_ok {
                                                        match &runtime {
                                                            Err(e) => {
                                                                structural_blockers.push(format!(
                                                                    "could not create runtime for live local pin verification: {e}"
                                                                ));
                                                                local_ok = false;
                                                            }
                                                            Ok(rt) => match rt.block_on(
                                                                client.resolve_member_pubkey(
                                                                    &rest,
                                                                    iface.hub_lct_id,
                                                                    iface.hub_member_lct,
                                                                ),
                                                            ) {
                                                                Ok(live_local_key) => {
                                                                    if live_local_key.to_hex()
                                                                        != cert.payload.hub_member_pubkey_hex
                                                                    {
                                                                        structural_blockers.push(format!(
                                                                            "local router certificate key no longer matches live Hub pin for {}",
                                                                            iface.hub_member_lct
                                                                        ));
                                                                        local_ok = false;
                                                                    }
                                                                }
                                                                Err(e) => {
                                                                    structural_blockers.push(format!(
                                                                        "could not re-verify live Hub pin for local router member {}: {e:#}",
                                                                        iface.hub_member_lct
                                                                    ));
                                                                    local_ok = false;
                                                                }
                                                            },
                                                        }
                                                    }
                                                    if local_ok {
                                                        match cert.fingerprint() {
                                                            Ok(fp) => {
                                                                current_local_certificate_fingerprint =
                                                                    Some(fp);
                                                                current_local_certificate_issued_at =
                                                                    Some(cert.payload.issued_at);
                                                            }
                                                            Err(e) => structural_blockers.push(format!(
                                                                "local router certificate fingerprint failed: {e:#}"
                                                            )),
                                                        }
                                                    }
                                                }
                                            },
                                        }
                                    }
                                }
                            } else {
                                structural_blockers.push(format!(
                                    "neighbor '{}' references missing local router interface {}",
                                    next_hop_lct, n.interface_binding_id
                                ));
                            }
                        }
                        None => structural_blockers.push(format!(
                            "current F3 route chooses next hop '{next_hop_lct}' but no neighbor binding exists"
                        )),
                    }
                }
                hestia::receiver_routing::RouteDecision::Local { .. } => {
                    structural_blockers.push(
                        "D3 parity cutover guard currently requires a remote forward edge; local compatibility-edge cutover needs its own measured delivery parity".to_string()
                    );
                }
                hestia::receiver_routing::RouteDecision::LocalUnavailable { reason, .. } => {
                    structural_blockers.push(format!(
                        "current F3 shadow route is local-unavailable: {reason}"
                    ));
                }
                hestia::receiver_routing::RouteDecision::Unreachable { reason, .. } => {
                    structural_blockers.push(format!(
                        "current F3 shadow route is unreachable: {reason}"
                    ));
                }
            }
        }
        hestia::receiver_routing::LegacyRouteShadow::MissingAlias { .. } => {
            if !structural_blockers.iter().any(|b| b.contains("alias")) {
                structural_blockers.push("current F3 shadow has no exact alias".to_string());
            }
        }
        hestia::receiver_routing::LegacyRouteShadow::NotRouted { .. } => {
            structural_blockers.push(
                "legacy address is not a routed peer/member edge; D3 remote cutover guard does not apply"
                    .to_string(),
            );
        }
    }

    let store_key = hestia::storage::storage_key(home, passphrase)
        .map_err(|e| anyhow::anyhow!("deriving storage key: {e}"))?;
    let chain = hestia::storage::SqliteChainStore::open(
        home.join("witness.db"),
        store_key,
    )?;
    let rows = chain.read_recent_route_shadow(limit)?;
    let parity = hestia::legacy_parity::cutover_check(
        &rows,
        legacy_address,
        min_matches,
    );

    // Parity evidence proves the route that existed WHEN THE SAMPLE WAS
    // MEASURED. Re-check it against the route/neighbor we would use NOW.
    // Otherwise a config edit after a successful shadow run could silently
    // borrow stale evidence for a different next hop.
    if let (Some(now_hop), Some(now_member)) = (
        current_next_hop_lct.as_deref(),
        current_hub_member_lct.as_deref(),
    ) {
        structural_blockers.extend(
            hestia::legacy_parity::current_route_evidence_blockers(
                &parity.parity,
                now_hop,
                now_member,
            ),
        );
    }


    let ready = parity.ready && structural_blockers.is_empty();
    Ok(serde_json::json!({
        "legacy_address": legacy_address,
        "router_lct": router_lct,
        "authority": authority,
        "alias_destination_lct": alias.as_ref().map(|a| a.destination_lct.clone()),
        "current_shadow": shadow,
        "current_next_hop_lct": current_next_hop_lct,
        "current_hub_member_lct": current_hub_member_lct,
        "current_peer_certificate_fingerprint": current_peer_certificate_fingerprint,
        "current_peer_certificate_issued_at": current_peer_certificate_issued_at,
        "current_local_certificate_fingerprint": current_local_certificate_fingerprint,
        "current_local_certificate_issued_at": current_local_certificate_issued_at,
        "parity": parity,
        "structural_blockers": structural_blockers,
        "ready": ready,
    }))
}

fn cmd_receiver_cutover_check(
    home: &std::path::Path,
    legacy_address: &str,
    limit: u64,
    min_matches: usize,
    parent: Option<&str>,
) -> AnyResult<()> {
    let (vault, passphrase) = open_vault_with_passphrase(home)?;
    let report = receiver_cutover_preflight(
        home,
        &vault,
        &passphrase,
        legacy_address,
        limit,
        min_matches,
        parent,
    )?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    anyhow::ensure!(
        report.get("ready").and_then(serde_json::Value::as_bool) == Some(true),
        "F3 cutover preflight HOLD for '{}'",
        legacy_address.trim()
    );
    Ok(())
}

fn cmd_receiver_alias_authority(
    home: &std::path::Path,
    legacy_address: &str,
    authority: &str,
    reason: &str,
    parity_limit: u64,
    min_matches: usize,
    parent: Option<&str>,
) -> AnyResult<()> {
    let authority = hestia::receiver_routing::LegacyDeliveryAuthority::parse(authority)
        .ok_or_else(|| anyhow::anyhow!("authority must be 'legacy' or 'f3'"))?;
    anyhow::ensure!(!reason.trim().is_empty(), "--reason is required");

    let (mut vault, passphrase) = open_vault_with_passphrase(home)?;

    if authority == hestia::receiver_routing::LegacyDeliveryAuthority::F3 {
        let report = receiver_cutover_preflight(
            home,
            &vault,
            &passphrase,
            legacy_address,
            parity_limit,
            min_matches,
            parent,
        )?;
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({
            "cutover_preflight": report
        }))?);
        anyhow::ensure!(
            report.get("ready").and_then(serde_json::Value::as_bool) == Some(true),
            "refusing legacy -> F3 authority transition for '{}': cutover preflight is HOLD",
            legacy_address.trim()
        );
    }

    // Rollback (F3 -> legacy) deliberately has no parity gate. If a live
    // falsifier trips, returning authority to the known legacy plane must stay
    // immediate and explicit rather than waiting for more observations.
    let mut table = hestia::receiver_routing::ReceiverRoutingTable::load(&vault)
        .context("loading receiver routing table (unreadable is not empty)")?;
    table.set_legacy_authority(
        legacy_address.trim(),
        authority,
        reason,
        "hestia-cli",
        chrono::Utc::now().timestamp().max(0) as u64,
    )?;
    table.save(&mut vault)?;
    println!(
        "Legacy route authority: {} -> {}  ({})",
        legacy_address.trim(),
        authority.as_str(),
        reason.trim()
    );
    Ok(())
}

fn cmd_receiver_unalias(
    home: &std::path::Path,
    legacy_address: &str,
) -> AnyResult<()> {
    let mut vault = open_vault(home)?;
    let mut table = hestia::receiver_routing::ReceiverRoutingTable::load(&vault)
        .context("loading receiver routing table (unreadable is not empty)")?;
    let alias = table
        .legacy_alias(legacy_address.trim())
        .cloned()
        .ok_or_else(|| anyhow::anyhow!(
            "no legacy route alias for '{}'", legacy_address.trim()
        ))?;
    anyhow::ensure!(
        alias.delivery_authority
            == hestia::receiver_routing::LegacyDeliveryAuthority::Legacy,
        "refusing to remove F3-authoritative alias '{}': first switch its authority          back to legacy with receiver-alias-authority and a rollback reason",
        legacy_address.trim()
    );
    anyhow::ensure!(
        table.unbind_legacy_alias(legacy_address.trim())?,
        "legacy route alias disappeared during removal"
    );
    table.save(&mut vault)?;
    println!("Legacy route alias removed: {}", legacy_address.trim());
    Ok(())
}

fn cmd_receiver_shadow(
    home: &std::path::Path,
    legacy_address: &str,
    parent: Option<&str>,
) -> AnyResult<()> {
    let vault = open_vault(home)?;
    let router_lct = receiver_router_lct(&vault, parent)?;
    let registry = hestia::member_registry::load_members(&vault);
    let table = hestia::receiver_routing::ReceiverRoutingTable::load(&vault)
        .context("loading receiver routing table (unreadable is not empty)")?;
    let shadow = table.shadow_legacy_route(
        &registry,
        &router_lct,
        legacy_address.trim(),
    )?;
    println!("{}", serde_json::to_string_pretty(&shadow)?);
    Ok(())
}

fn cmd_receiver_parity(
    home: &std::path::Path,
    limit: u64,
) -> AnyResult<()> {
    anyhow::ensure!(limit > 0 && limit <= 10_000, "--limit must be 1..10000");
    let (_vault, passphrase) = open_vault_with_passphrase(home)?;
    let store_key = hestia::storage::storage_key(home, &passphrase)
        .map_err(|e| anyhow::anyhow!("deriving storage key: {e}"))?;
    let chain = hestia::storage::SqliteChainStore::open(
        home.join("witness.db"),
        store_key,
    )?;
    let rows = chain.read_recent_route_shadow(limit)?;
    let report = hestia::legacy_parity::summarize(&rows);
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

fn cmd_receiver_send(
    home: &std::path::Path,
    from_member: &str,
    destination_lct: &str,
    kind: &str,
    pointer: &str,
    operation_id: &str,
    parent: Option<&str>,
) -> AnyResult<()> {
    let (vault, passphrase) = open_vault_with_passphrase(home)?;
    let router_lct = receiver_router_lct(&vault, parent)?;
    let registry = hestia::member_registry::load_members(&vault);
    let origin_lct = match registry.resolve_child_of(&router_lct, from_member)? {
        hestia::member_registry::LocalChildResolution::Local(member) => member.lct.lct_id(),
        hestia::member_registry::LocalChildResolution::KnownButNotChild(member) => {
            anyhow::bail!(
                "'{from_member}' resolves to '{}' ({}) but is not parent-bound to router {}",
                member.plugin_id,
                member.lct.lct_id(),
                router_lct
            )
        }
        hestia::member_registry::LocalChildResolution::Unknown => {
            anyhow::bail!("'{from_member}' does not resolve to a registered local member")
        }
    };
    anyhow::ensure!(
        destination_lct.starts_with("lct:web4:mb32:"),
        "destination must be a canonical lct:web4:mb32:* identity, not a legacy alias"
    );

    let store_key = hestia::storage::storage_key(home, &passphrase)
        .map_err(|e| anyhow::anyhow!("deriving storage key: {e}"))?;
    let inbox = hestia::storage::SqliteInboxStore::open(home.join("inbox.db"), store_key)?;
    let chain = open_witnessed_chain(home, &vault, store_key)?;
    let content_hash = compute_content_hash(pointer);
    let rt = tokio::runtime::Runtime::new()?;
    let report = rt.block_on(hestia::router_forwarder::originate_once(
        &vault,
        &router_lct,
        &origin_lct,
        destination_lct,
        kind,
        pointer,
        &content_hash,
        operation_id,
        &inbox,
        &chain,
    ))?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

fn cmd_receiver_route(
    home: &std::path::Path,
    destination: &str,
    next_hop: &str,
    metric: u32,
    reason: &str,
) -> AnyResult<()> {
    anyhow::ensure!(!destination.trim().is_empty(), "destination is required");
    anyhow::ensure!(!next_hop.trim().is_empty(), "next_hop is required");
    anyhow::ensure!(!reason.trim().is_empty(), "--reason is required");
    let mut vault = open_vault(home)?;
    let mut table = hestia::receiver_routing::ReceiverRoutingTable::load(&vault)
        .context("loading receiver routing table (unreadable is not empty)")?;
    table.set_route(hestia::receiver_routing::StaticRoute {
        destination_lct: destination.trim().to_string(),
        next_hop_lct: next_hop.trim().to_string(),
        metric,
        reason: reason.trim().to_string(),
    });
    table.save(&mut vault)?;
    println!(
        "Receiver route: {} -> {}  metric={} ({})",
        destination.trim(), next_hop.trim(), metric, reason.trim()
    );
    Ok(())
}

fn cmd_receiver_default(
    home: &std::path::Path,
    next_hop: Option<&str>,
    clear: bool,
    reason: &str,
) -> AnyResult<()> {
    anyhow::ensure!(!reason.trim().is_empty(), "--reason is required");
    anyhow::ensure!(
        clear || next_hop.is_some(),
        "provide NEXT_HOP or --clear"
    );
    let mut vault = open_vault(home)?;
    let mut table = hestia::receiver_routing::ReceiverRoutingTable::load(&vault)
        .context("loading receiver routing table (unreadable is not empty)")?;
    if clear {
        table.set_default(None);
        println!("Receiver default route cleared ({})", reason.trim());
    } else {
        let hop = next_hop.unwrap().trim();
        anyhow::ensure!(!hop.is_empty(), "default next hop must not be empty");
        table.set_default(Some(hestia::receiver_routing::DefaultRoute {
            next_hop_lct: hop.to_string(),
            reason: reason.trim().to_string(),
            set_by: "hestia-cli".into(),
            set_at: chrono::Utc::now().timestamp().max(0) as u64,
        }));
        println!("Receiver default route: * -> {hop} ({})", reason.trim());
    }
    table.save(&mut vault)?;
    Ok(())
}

fn cmd_receiver_routes(home: &std::path::Path) -> AnyResult<()> {
    use hestia::hub::MemberKeySource;

    let vault = open_vault(home)?;
    let table = hestia::receiver_routing::ReceiverRoutingTable::load(&vault)
        .context("loading receiver routing table (unreadable is not empty)")?;
    println!("Receiver routing table (hop-limit {}):", table.hop_limit);
    println!("  directly connected / local mailbox interfaces:");
    if table.local_mailboxes.is_empty() {
        println!("    (none)");
    }
    for b in &table.local_mailboxes {
        let credential = match &b.member_key_source {
            MemberKeySource::VaultIdentity => "vault-identity",
            MemberKeySource::ChannelKeyFile { .. } => "channel-key-file",
        };
        println!(
            "    {} -> local inbox  if={}  hub={} member={} credential={}  ({})",
            b.child_lct, b.binding_id, b.hub_url, b.hub_member_lct, credential, b.reason
        );
    }
    println!("  router interfaces:");
    if table.router_ingress.is_empty() {
        println!("    (none)");
    }
    for b in &table.router_ingress {
        let credential = match &b.member_key_source {
            MemberKeySource::VaultIdentity => "vault-identity",
            MemberKeySource::ChannelKeyFile { .. } => "channel-key-file",
        };
        println!(
            "    {}  if={}  hub={} member={} credential={}  ({})",
            b.router_lct, b.binding_id, b.hub_url, b.hub_member_lct, credential, b.reason
        );
    }
    println!("  neighbors:");
    if table.neighbors.is_empty() {
        println!("    (none)");
    }
    for n in &table.neighbors {
        let cert = match n.peer_certificate.as_ref() {
            Some(cert) => cert
                .fingerprint()
                .unwrap_or_else(|e| format!("INVALID:{e}")),
            None => "UNCERTIFIED".to_string(),
        };
        println!(
            "    {} -> hub-member {} via if={} link={} cert={}  ({})",
            n.next_hop_lct, n.next_hop_hub_member_lct,
            n.interface_binding_id, n.link_id, cert, n.reason
        );
    }
    println!("  legacy compatibility aliases (shadow/cutover edge only):");
    if table.legacy_aliases.is_empty() {
        println!("    (none)");
    }
    for a in &table.legacy_aliases {
        println!(
            "    {} -> {}  authority={}  binding=({})  cutover=({})",
            a.legacy_address,
            a.destination_lct,
            a.delivery_authority.as_str(),
            a.reason,
            a.authority_reason.as_deref().unwrap_or("not explicitly changed"),
        );
    }
    println!("  specific routes:");
    if table.routes.is_empty() {
        println!("    (none)");
    }
    for r in &table.routes {
        println!(
            "    {} -> {}  metric={}  ({})",
            r.destination_lct, r.next_hop_lct, r.metric, r.reason
        );
    }
    match &table.default_route {
        Some(r) => println!("  default: * -> {}  ({})", r.next_hop_lct, r.reason),
        None => println!("  default: (none; no-route is terminal)"),
    }
    Ok(())
}

/// Open the live witness chain for a CLI pass that APPENDS, with the Society chain witness
/// installed (#339) — the same signer the daemon uses, so a CLI receiver pass never extends a
/// signed chain with unsigned rows (the store refuses that). No policy publication exists in
/// the CLI, so these rows record `policy_generation = "none"`.
fn open_witnessed_chain(
    home: &std::path::Path,
    vault: &Vault,
    store_key: [u8; 32],
) -> AnyResult<hestia::storage::SqliteChainStore> {
    let chain = hestia::storage::SqliteChainStore::open(home.join("witness.db"), store_key)?;
    match hestia::sovereign::Sovereign::chain_witness_signer(vault) {
        Ok(signer) => {
            if chain.install_witness_signer(std::sync::Arc::new(signer))?
                == hestia::storage::WitnessInstall::LegacyDeferred
            {
                eprintln!(
                    "WARNING: witness chain is legacy unsigned; signing is not activated \
                     (see `hestia chain-signing status`), rows from this pass will be UNSIGNED"
                );
            }
        }
        Err(e) if chain.signed_from()?.is_some() => {
            return Err(e.context("witness chain is signed but the chain witness key is unavailable"));
        }
        Err(e) => eprintln!("WARNING: witness chain rows from this pass will be UNSIGNED: {e:#}"),
    }
    Ok(chain)
}

fn chain_snapshot(home: &std::path::Path) -> AnyResult<(Vault, tempfile::TempDir, hestia::storage::SqliteChainStore)> {
    let (vault, passphrase) = open_vault_with_passphrase(home)?;
    let key = hestia::storage::storage_key(home, &passphrase)
        .map_err(|e| anyhow::anyhow!("deriving storage key: {e}"))?;
    // An exclusively created, owner-only directory (Codex review of #1322): never adopt a
    // predictable pre-existing path, which a planted symlink could point at the live chain.
    let tmp = tempfile::Builder::new()
        .prefix("hestia-chain-verify-")
        .tempdir()
        .context("creating private snapshot dir")?;
    let copy = tmp.path().join("witness.db");
    hestia::storage::SqliteChainStore::backup_encrypted(home.join("witness.db"), &copy, key)
        .context("snapshotting the witness chain")?;
    let store = hestia::storage::SqliteChainStore::open(&copy, key)?;
    Ok((vault, tmp, store))
}

fn cmd_chain_export(home: &std::path::Path, from: u64, to: u64) -> AnyResult<()> {
    let (vault, _snapshot, store) = chain_snapshot(home)?;
    let society = hestia::sovereign::Sovereign::persisted_lct_id(&vault)
        .context("cannot export a segment without a persisted society LCT")?;
    let segment = store.export_segment(from, to, &society)?;
    println!("{}", serde_json::to_string_pretty(&segment)?);
    Ok(())
}

const MAX_CHAIN_SEGMENT_BYTES: u64 = 16 * 1024 * 1024;

fn cmd_chain_verify(
    home: &std::path::Path,
    segment: Option<&std::path::Path>,
    trusted_witness_key: Vec<String>,
    expect_chain_id: Option<String>,
    expect_previous_hash: Option<String>,
    expect_end_hash: Option<String>,
) -> AnyResult<()> {
    if let Some(path) = segment {
        let bytes = std::fs::metadata(path)
            .with_context(|| format!("reading chain segment metadata {}", path.display()))?
            .len();
        anyhow::ensure!(
            bytes <= MAX_CHAIN_SEGMENT_BYTES,
            "chain segment is {bytes} bytes, exceeding the {MAX_CHAIN_SEGMENT_BYTES}-byte limit"
        );
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("reading chain segment {}", path.display()))?;
        let segment: hestia::storage::ChainSegment = match serde_json::from_str(&raw) {
            Ok(segment) => segment,
            Err(e) => {
                println!("{}", serde_json::to_string_pretty(&serde_json::json!({
                    "status": "unverifiable",
                    "checked_entries": 0,
                    "tampered": [],
                    "unverifiable": [format!("invalid segment JSON: {e}")],
                    "limitations": [
                        "complete capture and non-bypass of the gate are not established",
                        "truthful event semantics and key custody are not established (A1)",
                    ],
                }))?);
                anyhow::bail!("chain segment is unverifiable");
            }
        };
        let anchor = hestia::storage::ChainSegmentTrustAnchor {
            chain_id: expect_chain_id,
            previous_hash: expect_previous_hash,
            end_hash: expect_end_hash,
            trusted_witness_keys: trusted_witness_key.into_iter().collect(),
        };
        let has_anchor = anchor.chain_id.is_some()
            || anchor.previous_hash.is_some()
            || anchor.end_hash.is_some()
            || !anchor.trusted_witness_keys.is_empty();
        let report = hestia::storage::verify_chain_segment_with_anchor(
            &segment,
            has_anchor.then_some(&anchor),
        );
        println!("{}", serde_json::to_string_pretty(&report)?);
        anyhow::ensure!(
            report.is_valid(),
            "chain segment verification FAILED (status={:?}, tampered={}, unverifiable={})",
            report.status,
            report.tampered.len(),
            report.unverifiable.len()
        );
        return Ok(());
    }

    let (vault, _snapshot, store) = chain_snapshot(home)?;
    let v = store.verify_chain()?;
    let sovereign = hestia::sovereign::Sovereign::persisted_lct_id(&vault);
    println!("{}", serde_json::to_string_pretty(&serde_json::json!({
        "link_intact": v.link_intact(),
        "signatures_authentic": v.signatures_authentic(),
        "current_sovereign_lct": sovereign,
        "report": v,
    }))?);
    anyhow::ensure!(
        v.link_intact() && v.signatures_authentic(),
        "witness chain verification FAILED (link_intact={}, signatures_authentic={})",
        v.link_intact(),
        v.signatures_authentic()
    );
    Ok(())
}

fn cmd_receiver_drain(home: &std::path::Path, parent: Option<&str>) -> AnyResult<()> {
    let (vault, passphrase) = open_vault_with_passphrase(home)?;
    let router_lct = receiver_router_lct(&vault, parent)?;
    let store_key = hestia::storage::storage_key(home, &passphrase)
        .map_err(|e| anyhow::anyhow!("deriving storage key: {e}"))?;
    let inbox = hestia::storage::SqliteInboxStore::open(home.join("inbox.db"), store_key)?;
    let chain = open_witnessed_chain(home, &vault, store_key)?;
    let rt = tokio::runtime::Runtime::new()?;
    let local = rt.block_on(hestia::fleet_receiver::drain_once(
        &vault, &router_lct, &inbox, &chain,
    ))?;
    let router = rt.block_on(hestia::router_forwarder::drain_router_once(
        &vault, &router_lct, &inbox, &chain,
    ))?;
    println!("{}", serde_json::to_string_pretty(&serde_json::json!({
        "local": local,
        "router": router,
    }))?);
    anyhow::ensure!(
        local.errors + router.errors == 0,
        "receiver pass completed with {} local + {} router error(s); durable state was retained for retry",
        local.errors, router.errors
    );
    Ok(())
}


/// Bind a notice to a specific version of the pointed-at substance via a
/// self-describing, scheme-tagged content hash (mesh H-008, tag scheme agreed with
/// Legion 2026-07-06). Mirrors `hub-mesh/hub-notify.sh`:
///   `git-sha:<40hex>`       PR / git pointer — the head commit SHA is the version
///   `sha256-content:<hex>`  local file — sha256 of the bytes (a real pin)
///   `sha256-pointer:<hex>`  opaque / unresolvable — sha256 of the pointer string
/// The `#thread=…` fragment is routing, not content, so it's stripped before hashing.
fn compute_content_hash(pointer: &str) -> String {
    use sha2::{Digest, Sha256};
    let bare = pointer.split('#').next().unwrap_or(pointer);
    let sha_hex = |b: &[u8]| {
        let mut h = Sha256::new();
        h.update(b);
        hex::encode(h.finalize())
    };
    // GitHub PR pointer → the head commit SHA (via `gh`, if available).
    let pr_re = regex::Regex::new(r"github\.com/([^/]+/[^/]+)/pull/(\d+)").unwrap();
    if let Some(caps) = pr_re.captures(bare) {
        if let Ok(out) = std::process::Command::new("gh")
            .args(["pr", "view", &caps[2], "--repo", &caps[1], "--json", "headRefOid", "-q", ".headRefOid"])
            .output()
        {
            let oid = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if oid.len() == 40 && oid.chars().all(|c| c.is_ascii_hexdigit()) {
                return format!("git-sha:{oid}");
            }
        }
        return format!("sha256-pointer:{}", sha_hex(bare.as_bytes()));
    }
    // Local file pointer → sha256 of the bytes. NOTE: intentionally narrower than
    // the shell, which resolves a RELATIVE pointer against SHARED_CONTEXT_ROOT /
    // ~/ai-workspace/private-context / ~/ai-workspace before hashing. Here a bare
    // relative path that doesn't exist in cwd degrades to `sha256-pointer:` below —
    // so a relative-path pointer can hash differently across senders. Absolute
    // paths and PR URLs (the common mesh case) are byte-identical either way; the
    // gap only bites bare relative file pointers. Mirror those roots here if that
    // case ever matters.
    if let Ok(bytes) = std::fs::read(bare) {
        return format!("sha256-content:{}", sha_hex(&bytes));
    }
    // Opaque / unresolvable → honest weak binding on the pointer string.
    format!("sha256-pointer:{}", sha_hex(bare.as_bytes()))
}

// ---- constellation commands -------------------------------------------------

fn parse_device_type(device_type: &str) -> AnyResult<DeviceType> {
    Ok(match device_type {
        "desktop" => DeviceType::Desktop,
        "mobile" => DeviceType::Mobile,
        "server" => DeviceType::Server,
        "agent" => DeviceType::Agent,
        "hardware" => DeviceType::Hardware,
        other => anyhow::bail!("unknown device type: {other} (expected: desktop, mobile, server, agent, hardware)"),
    })
}

fn cmd_constellation_add(home: &std::path::Path, name: &str, device_type: &str) -> AnyResult<()> {
    let dt = parse_device_type(device_type)?;

    let kp = web4_core::crypto::KeyPair::generate();
    let pubkey_hex = kp.verifying_key().to_hex();

    let mut vault = open_vault(home)?;
    let mut store = ConstellationStore::load(&vault)?;
    if store.owner_lct_id.is_none() {
        store.owner_lct_id = Some(uuid::Uuid::new_v4());
    }
    let member = store.add_device(name, dt, &pubkey_hex, vec![]);
    let lct_id = member.lct_id;
    store.save(&mut vault)?;
    // Persist the device PRIVATE key (local custody) so it can co-sign
    // attestations — the single-machine test harness for `constellation present`.
    vault.upsert(VaultEntry::new(device_key_name(lct_id), hex::encode(kp.secret_key_bytes())))
        .context("persisting the device signing key")?;

    println!("Device added to constellation:");
    println!("  name:    {name}");
    println!("  type:    {device_type}");
    println!("  LCT ID:  {lct_id}");
    println!("  pubkey:  {}", &pubkey_hex[..16]);
    Ok(())
}

/// `constellation add-remote` — put ANOTHER machine in the roster under the LCT
/// it already answers as, so `present --remote` routes a co-sign request to it.
///
/// Why this exists: `add` mints `Uuid::new_v4()` and persists a device private
/// key here, so every member it creates fails both conditions the remote branch
/// of `present --remote` needs (member id == the peer's LCT, and NO local key).
/// Before this command the cross-device path was unreachable from the CLI and
/// the transport could only ever be exercised single-machine.
fn cmd_constellation_add_remote(
    home: &std::path::Path,
    lct_id: &str,
    name: &str,
    device_type: &str,
    target: &str,
) -> AnyResult<()> {
    let lct = uuid::Uuid::parse_str(lct_id).with_context(|| format!("invalid UUID: {lct_id}"))?;
    let dt = parse_device_type(device_type)?;

    let mut vault = open_vault(home)?;
    let hub_store = HubStore::load(&vault)?;
    let conn = pick_connection(&hub_store, target)?;

    if lct == conn.our_lct_id {
        anyhow::bail!(
            "{lct} is THIS member — a remote device must be another machine \
             (use `constellation add` for a local device)"
        );
    }

    // The hub's pin is the authoritative pubkey: it is the key the hub verifies
    // the peer's acts against, and the same one `cosign-serve` signs with. Taking
    // it from here rather than from the peer means the peer publishes nothing —
    // there is no CLI that prints a member's own pubkey.
    let rest = abs_rest(&conn.url, &conn.rest_endpoint)?;
    let client = HubClient::new();
    let rt = tokio::runtime::Runtime::new()?;
    let pubkey = rt
        .block_on(client.resolve_member_pubkey(&rest, conn.hub_lct_id, lct))
        .with_context(|| format!("resolving hub-pinned pubkey for {lct}"))?;
    let pubkey_hex = hex::encode(pubkey.to_bytes());

    let mut store = ConstellationStore::load(&vault)?;
    if store.owner_lct_id.is_none() {
        store.owner_lct_id = Some(conn.our_lct_id);
    }
    store.add_remote_device(lct, name, dt, &pubkey_hex, vec![])?;
    store.save(&mut vault)?;

    // Deliberately NO device_key_name(lct) entry: holding a private key for a
    // remote device would both defeat the point (the device's key must never
    // leave its own box) and silently divert `present --remote` back to signing
    // locally, which is the defect this command exists to fix.
    println!("Remote device added to constellation:");
    println!("  name:    {name}");
    println!("  type:    {device_type}");
    println!("  LCT ID:  {lct}  (peer's own hub member identity)");
    println!("  pubkey:  {}  (hub-pinned)", &pubkey_hex[..16]);
    println!();
    println!("No private key is held here — {name} co-signs on its own machine.");
    println!("Next: `hestia constellation enroll {lct}`, confirm a pair with the peer,");
    println!("then `hestia constellation present --remote` while it runs `cosign-serve`.");
    Ok(())
}

fn cmd_constellation_list(home: &std::path::Path) -> AnyResult<()> {
    let vault = open_vault(home)?;
    let store = ConstellationStore::load(&vault)?;

    if store.members.is_empty() {
        println!("(no devices in constellation — use `hestia constellation add <name>`)");
        return Ok(());
    }

    if let Some(owner) = store.owner_lct_id {
        println!("Owner: {owner}");
    }
    println!();
    for m in &store.members {
        println!("{} — {} ({:?})", m.lct_id, m.name, m.device_type);
        println!("  pubkey:    {}...", &m.pubkey_hex[..16]);
        println!("  added:     {}", m.added_at.format("%Y-%m-%d %H:%M"));
        if let Some(seen) = m.last_seen {
            println!("  last seen: {}", seen.format("%Y-%m-%d %H:%M"));
        }
        println!();
    }
    println!("{} device(s)", store.members.len());
    Ok(())
}

fn cmd_constellation_remove(home: &std::path::Path, id: &str) -> AnyResult<()> {
    let lct_id = uuid::Uuid::parse_str(id)
        .with_context(|| format!("invalid UUID: {id}"))?;
    let mut vault = open_vault(home)?;
    let mut store = ConstellationStore::load(&vault)?;
    if store.remove_device(lct_id) {
        store.save(&mut vault)?;
        // Also drop its locally-held signing key (best-effort — may not exist for
        // devices added before key persistence).
        let _ = vault.remove(&device_key_name(lct_id));
        println!("Device {lct_id} removed from constellation");
    } else {
        anyhow::bail!("device {lct_id} not found in constellation");
    }
    Ok(())
}

fn cmd_constellation_proof(home: &std::path::Path) -> AnyResult<()> {
    let vault = open_vault(home)?;
    let store = ConstellationStore::load(&vault)?;
    let proof = store.proof();
    println!("Constellation proof:");
    println!("  owner:      {}", proof.owner_lct_id);
    println!("  members:    {}", proof.member_count);
    println!("  assurance:  {:?}", proof.assurance_level);
    println!("  issued:     {}", proof.issued_at.format("%Y-%m-%d %H:%M UTC"));
    for id in &proof.members {
        println!("    {id}");
    }
    Ok(())
}

/// `constellation enroll` — commit local device(s) to the hub as authoritative
/// enrollment (owner = this member). The hub's assurance verifier resolves each
/// device's key + class from the enrolled record, not from a presented attestation.
fn cmd_constellation_enroll(
    home: &std::path::Path,
    id: Option<&str>,
    all: bool,
    target: &str,
) -> AnyResult<()> {
    let vault = open_vault(home)?;
    let store = ConstellationStore::load(&vault)?;
    if store.members.is_empty() {
        anyhow::bail!("no devices in the local constellation — `hestia constellation add <name>` first");
    }
    let selected: Vec<&hestia::constellation::ConstellationMember> = match (all, id) {
        (true, _) => store.members.iter().collect(),
        (false, Some(id)) => {
            let lct = uuid::Uuid::parse_str(id).with_context(|| format!("invalid UUID: {id}"))?;
            let m = store.members.iter().find(|m| m.lct_id == lct)
                .ok_or_else(|| anyhow::anyhow!("device {id} not in the local constellation"))?;
            vec![m]
        }
        (false, None) => anyhow::bail!("specify a device LCT id or --all"),
    };

    let hub_store = HubStore::load(&vault)?;
    let conn = pick_connection(&hub_store, target)?;
    let keypair = member_signing_keypair(&vault, &conn.member_key_source)?;
    let rest = abs_rest(&conn.url, &conn.rest_endpoint)?;
    let client = HubClient::new();
    let rt = tokio::runtime::Runtime::new()?;

    for m in selected {
        let version = rt.block_on(client.enroll_device(
            &rest, conn.hub_lct_id, conn.our_lct_id, &keypair,
            m.lct_id, &m.pubkey_hex, &m.device_type,
        )).with_context(|| format!("enrolling device {} ({})", m.name, m.lct_id))?;
        println!("Enrolled {} — {} ({:?})  v{version}", m.lct_id, m.name, m.device_type);
    }
    println!("Owner (this member): {}", conn.our_lct_id);
    Ok(())
}

/// `constellation revoke <device>` — revoke an enrolled device on the hub.
fn cmd_constellation_revoke_device(
    home: &std::path::Path,
    id: &str,
    target: &str,
) -> AnyResult<()> {
    let device = uuid::Uuid::parse_str(id).with_context(|| format!("invalid UUID: {id}"))?;
    let vault = open_vault(home)?;
    let hub_store = HubStore::load(&vault)?;
    let conn = pick_connection(&hub_store, target)?;
    let keypair = member_signing_keypair(&vault, &conn.member_key_source)?;
    let rest = abs_rest(&conn.url, &conn.rest_endpoint)?;
    let client = HubClient::new();
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(client.revoke_device(&rest, conn.hub_lct_id, conn.our_lct_id, &keypair, device))
        .context("revoking device on the hub")?;
    println!("Revoked device {device} (no longer contributes assurance).");
    Ok(())
}

/// `constellation enrolled` — the devices the hub holds enrolled for us.
fn cmd_constellation_enrolled(home: &std::path::Path, target: &str) -> AnyResult<()> {
    let vault = open_vault(home)?;
    let hub_store = HubStore::load(&vault)?;
    let conn = pick_connection(&hub_store, target)?;
    let rest = abs_rest(&conn.url, &conn.rest_endpoint)?;
    let client = HubClient::new();
    let rt = tokio::runtime::Runtime::new()?;
    let resp = rt.block_on(client.list_enrolled_devices(&rest, conn.hub_lct_id, conn.our_lct_id))
        .context("listing enrolled devices")?;
    let devices = resp.get("devices").and_then(|d| d.as_array()).cloned().unwrap_or_default();
    if devices.is_empty() {
        println!("(hub holds no enrolled devices for {})", conn.our_lct_id);
        return Ok(());
    }
    println!("Enrolled devices for {} (hub-authoritative):", conn.our_lct_id);
    for d in &devices {
        let dev = d.get("device_lct_id").and_then(|x| x.as_str()).unwrap_or("?");
        let class = d.get("device_class").and_then(|x| x.as_str()).unwrap_or("?");
        let status = d.get("status").and_then(|x| x.as_str()).unwrap_or("?");
        let ver = d.get("enrollment_version").and_then(|x| x.as_u64()).unwrap_or(0);
        println!("  {dev}  class={class}  status={status}  v{ver}");
    }
    Ok(())
}

/// Vault entry name for a device's PRIVATE key. **Local custody:** the key lives
/// in THIS vault so hestia can co-sign as the device for a single-machine test of
/// the assurance mechanism (the live enroll→present→verify_enrolled loop). This is
/// a TEST HARNESS, not cross-device MFA — real multi-device assurance keeps each
/// key on its own physical device; here one vault holds them all.
fn device_key_name(lct: uuid::Uuid) -> String {
    format!("constellation_device_key:{lct}")
}

fn load_device_key(vault: &Vault, lct: uuid::Uuid) -> Option<web4_core::crypto::KeyPair> {
    let e = vault.get(&device_key_name(lct))?;
    let bytes: [u8; 32] = hex::decode(e.secret.trim()).ok()?.as_slice().try_into().ok()?;
    Some(web4_core::crypto::KeyPair::from_secret_bytes(&bytes))
}

/// `constellation present` — build + present a challenge-bound attestation to the
/// hub and print the tier the hub resolves (from ENROLLED devices). Co-signs with
/// the locally-held device keys; the owner is aligned to THIS member (the identity
/// the hub pins + enrollment is under), signed with the member key.
fn cmd_constellation_present(
    home: &std::path::Path,
    all: bool,
    devices: &[String],
    target: &str,
) -> AnyResult<()> {
    let mut vault = open_vault(home)?;
    let mut store = ConstellationStore::load(&vault)?;
    if store.members.is_empty() {
        anyhow::bail!("no devices in the local constellation — `hestia constellation add <name>` first");
    }
    let hub_store = HubStore::load(&vault)?;
    let conn = pick_connection(&hub_store, target)?;
    let member_kp = member_signing_keypair(&vault, &conn.member_key_source)?;

    // Align the attestation owner to THIS member: the hub verifies the owner key
    // against the caller's pinned key and resolves enrollment under this uuid.
    if store.owner_lct_id != Some(conn.our_lct_id) {
        store.owner_lct_id = Some(conn.our_lct_id);
        store.save(&mut vault)?;
    }

    // Select devices + load their local keys (only keyed devices can co-sign).
    let selected: Vec<uuid::Uuid> = if all || devices.is_empty() {
        store.members.iter().map(|m| m.lct_id).collect()
    } else {
        let mut v = Vec::new();
        for id in devices {
            v.push(uuid::Uuid::parse_str(id).with_context(|| format!("invalid UUID: {id}"))?);
        }
        v
    };
    let mut device_keys: Vec<(uuid::Uuid, web4_core::crypto::KeyPair)> = Vec::new();
    for lct in &selected {
        match load_device_key(&vault, *lct) {
            Some(kp) => device_keys.push((*lct, kp)),
            None => println!("  (no local key for {lct} — it won't co-sign; added pre-key-persistence?)"),
        }
    }

    let rest = abs_rest(&conn.url, &conn.rest_endpoint)?;
    let client = HubClient::new();
    let rt = tokio::runtime::Runtime::new()?;
    let pair_id = uuid::Uuid::new_v4();
    let channel = rt.block_on(client.open_channel(&conn.url, pair_id))
        .context("opening the sealed channel to the hub")?;

    let store_ref = &store;
    let mkp = &member_kp;
    let dks = &device_keys;
    let resp = rt.block_on(client.present_constellation(
        &rest, &channel, &member_kp, conn.our_lct_id,
        |nonce| hestia::constellation::ConstellationAttestation::create(store_ref, mkp, nonce, dks),
    )).context("presenting the constellation attestation")?;

    let tier = resp.get("assurance").and_then(|v| v.as_str()).unwrap_or("?");
    println!("Presented constellation ({} device co-sign(s)).", device_keys.len());
    println!("  assurance tier (hub-resolved from ENROLLED devices): {tier}");
    if let Some(vu) = resp.get("valid_until").and_then(|v| v.as_str()) {
        println!("  valid_until: {vu}");
    }
    Ok(())
}

/// Resolve a confirmed pairing whose peer is `peer_uuid` → the pieces
/// seal_over_pair/open_over_pair need (pairing, active detail, peer static key).
fn pairing_channel_for(
    pairings: &hestia::pairing::PairingStore,
    peer_uuid: uuid::Uuid,
    client: &HubClient,
    rest: &str,
    hub_id: uuid::Uuid,
    rt: &tokio::runtime::Runtime,
) -> AnyResult<(hestia::pairing::Pairing, hestia::pairing::PairView, web4_core::crypto::PublicKey)> {
    let pairing = pairings.pairings.values().find(|p| p.peer_uuid == peer_uuid).cloned()
        .ok_or_else(|| anyhow::anyhow!("no confirmed pairing with {peer_uuid} (`hub pair-request --to {peer_uuid}`)"))?;
    let detail = rt.block_on(client.get_pair(rest, hub_id, pairing.pair_id))?;
    if !detail.is_active() {
        anyhow::bail!("pair with {peer_uuid} is not active");
    }
    let peer_lct = pairing.peer_lct_pubkey()?;
    Ok((pairing, detail, peer_lct))
}

/// `constellation present --remote` — the OWNER side of cross-device MFA. Gets one
/// hub challenge, has each remote device co-sign it over the device's confirmed
/// pair (the device signs with ITS OWN key on ITS OWN machine), assembles the
/// attestation, and presents. The hub resolves every device's key from enrollment.
fn cmd_constellation_present_remote(home: &std::path::Path, target: &str) -> AnyResult<()> {
    use hestia::constellation::{AssuranceLevel, ConstellationAttestation, CosignRequest, CosignResponse, DeviceSignature};
    let mut vault = open_vault(home)?;
    let mut store = ConstellationStore::load(&vault)?;
    if store.members.is_empty() {
        anyhow::bail!("no devices in the local constellation");
    }
    let hub_store = HubStore::load(&vault)?;
    let conn = pick_connection(&hub_store, target)?;
    let member_kp = member_signing_keypair(&vault, &conn.member_key_source)?;
    let owner = conn.our_lct_id;
    if store.owner_lct_id != Some(owner) {
        store.owner_lct_id = Some(owner);
        store.save(&mut vault)?;
    }
    let roster: Vec<uuid::Uuid> = store.members.iter().map(|m| m.lct_id).collect();
    let rest = abs_rest(&conn.url, &conn.rest_endpoint)?;
    let hub_id = conn.hub_lct_id;
    let client = HubClient::new();
    let rt = tokio::runtime::Runtime::new()?;

    // 1. One channel + one challenge — every device signs the SAME nonce.
    let channel = rt.block_on(client.open_channel(&conn.url, uuid::Uuid::new_v4()))
        .context("opening channel to hub")?;
    let challenge = rt.block_on(client.channel_query(&rest, &channel, &member_kp, owner, "constellation_challenge", serde_json::json!({})))?;
    let nonce = challenge.get("nonce").and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("hub challenge missing nonce"))?.to_string();
    let issued_at = chrono::Utc::now();
    let payload = ConstellationAttestation::signing_payload(owner, &roster, &nonce, &issued_at);

    let pairings = hestia::pairing::PairingStore::load(&vault)?;
    let mut device_signatures: Vec<DeviceSignature> = Vec::new();
    for m in &store.members {
        // Local key → sign here. Else remote → co-sign over the pair.
        if let Some(kp) = load_device_key(&vault, m.lct_id) {
            device_signatures.push(DeviceSignature { lct_id: m.lct_id, device_type: m.device_type.clone(), pubkey_hex: m.pubkey_hex.clone(), signature: kp.sign(&payload).to_hex() });
            println!("  local  co-sign: {} ({})", m.name, m.lct_id);
            continue;
        }
        let (pairing, detail, peer_lct) = match pairing_channel_for(&pairings, m.lct_id, &client, &rest, hub_id, &rt) {
            Ok(t) => t,
            Err(e) => { println!("  skip {} ({}): {e}", m.name, m.lct_id); continue; }
        };
        let req = CosignRequest::new(owner, roster.clone(), nonce.clone(), issued_at, m.lct_id);
        let body = hestia::pairing::seal_over_pair(&pairing, &detail, &member_kp, &peer_lct, &serde_json::to_vec(&req)?)?;
        // remember the current tail so we only read the device's NEW reply
        let start_seq = rt.block_on(client.get_pair_messages(&rest, hub_id, pairing.pair_id, None)).ok()
            .and_then(|v| v.iter().map(|x| x.seq).max());
        rt.block_on(client.post_pair_message(&rest, hub_id, owner, &member_kp, pairing.pair_id, body))
            .with_context(|| format!("sending cosign request to {}", m.lct_id))?;
        let mut got: Option<CosignResponse> = None;
        for _ in 0..15 { // ~30s
            std::thread::sleep(std::time::Duration::from_secs(2));
            let msgs = rt.block_on(client.get_pair_messages(&rest, hub_id, pairing.pair_id, start_seq)).unwrap_or_default();
            for msg in &msgs {
                if msg.from != pairing.peer_uuid { continue; }
                if let Ok(plain) = hestia::pairing::open_over_pair(&pairing, &detail, &member_kp, &peer_lct, &msg.payload) {
                    if let Ok(resp) = serde_json::from_slice::<CosignResponse>(&plain) {
                        if resp.kind == CosignResponse::KIND && resp.device_lct_id == m.lct_id { got = Some(resp); break; }
                    }
                }
            }
            if got.is_some() { break; }
        }
        match got {
            // Bind the remote branch to the ENROLLED roster key, exactly as the local
            // branch above does — never carry the responder's self-reported pubkey.
            Some(resp) => match resp.check_device_pubkey(&m.pubkey_hex) {
                Ok(()) => { device_signatures.push(DeviceSignature { lct_id: m.lct_id, device_type: m.device_type.clone(), pubkey_hex: m.pubkey_hex.clone(), signature: resp.signature }); println!("  REMOTE co-sign: {} ({})", m.name, m.lct_id); }
                Err(e) => println!("  skip {} ({}): {e}", m.name, m.lct_id),
            },
            None => println!("  no reply from {} ({}) — is `constellation cosign-serve` running there?", m.name, m.lct_id),
        }
    }

    let att = ConstellationAttestation {
        owner_lct_id: owner,
        owner_pubkey_hex: member_kp.verifying_key().to_hex(),
        member_lcts: roster,
        challenge_nonce: nonce,
        issued_at,
        claimed_assurance: AssuranceLevel::SingleDevice,
        owner_signature: member_kp.sign(&payload).to_hex(),
        device_signatures,
    };
    let n = att.device_signatures.len();
    let resp = rt.block_on(client.channel_query(&rest, &channel, &member_kp, owner, "present_constellation", serde_json::to_value(&att)?))
        .context("presenting the assembled attestation")?;
    println!("Presented ({n} co-sign(s), incl. any remote).");
    println!("  assurance tier (hub-resolved from ENROLLMENT): {}", resp.get("assurance").and_then(|v| v.as_str()).unwrap_or("?"));
    Ok(())
}

/// `constellation serve-owner` — the explicit device-side consent act. Grants (or
/// with `--remove` withdraws) permission for one owner to use this machine as an
/// MFA factor. Kept separate from pairing on purpose: `pair-confirm` establishes a
/// channel, and inferring "…and I'll co-sign for you" from it is exactly the
/// conflation this command exists to break.
fn cmd_constellation_serve_owner(home: &std::path::Path, lct_id: &str, remove: bool) -> AnyResult<()> {
    let owner: uuid::Uuid = lct_id
        .parse()
        .with_context(|| format!("'{lct_id}' is not a valid LCT id (expected a UUID)"))?;
    let mut vault = open_vault(home)?;
    let mut store = ConstellationStore::load(&vault)?;
    if remove {
        if store.disallow_owner(owner) {
            store.save(&mut vault)?;
            println!("withdrew consent: {owner} can no longer co-sign through this device");
        } else {
            println!("{owner} was not on the serve-owners list — nothing to withdraw");
        }
    } else if store.allow_owner(owner) {
        store.save(&mut vault)?;
        println!("consented: this device will co-sign constellation challenges for owner {owner}");
        println!("run `hestia constellation cosign-serve` to start answering them.");
    } else {
        println!("{owner} is already on the serve-owners list");
    }
    Ok(())
}

/// `constellation serve-owners` — show who this device has agreed to be a factor
/// for. An empty list is the fail-closed default, not a misconfiguration.
fn cmd_constellation_serve_owners(home: &std::path::Path) -> AnyResult<()> {
    let vault = open_vault(home)?;
    let store = ConstellationStore::load(&vault)?;
    if store.serve_owners.is_empty() {
        println!("no owners consented — this device will refuse every co-sign request.");
        println!("grant one with `hestia constellation serve-owner <owner-lct-id>`.");
        return Ok(());
    }
    println!("owners this device will co-sign for:");
    for owner in &store.serve_owners {
        println!("  {owner}");
    }
    Ok(())
}

/// `constellation cosign-serve` — the DEVICE side. Drains co-sign requests from
/// confirmed pairs, co-signs each with this device's member key (bounded to the
/// exact challenge), and replies over the same pair. Run on every machine that is
/// a device in a constellation.
fn cmd_constellation_cosign_serve(home: &std::path::Path, once: bool, target: &str) -> AnyResult<()> {
    use hestia::constellation::CosignRequest;
    let mut vault = open_vault(home)?;
    let hub_store = HubStore::load(&vault)?;
    let conn = pick_connection(&hub_store, target)?;
    let member_kp = member_signing_keypair(&vault, &conn.member_key_source)?;
    let my_lct = conn.our_lct_id; // the identity the owner enrolled + pairs against
    let rest = abs_rest(&conn.url, &conn.rest_endpoint)?;
    let hub_id = conn.hub_lct_id;
    let client = HubClient::new();
    let rt = tokio::runtime::Runtime::new()?;
    let consented = ConstellationStore::load(&vault)?.serve_owners.len();
    println!("cosign-serve: device {my_lct} draining confirmed pairs (once={once})");
    if consented == 0 {
        println!("  WARNING: no consented owners — every request will be refused.");
        println!("  grant one with `hestia constellation serve-owner <owner-lct-id>`.");
    } else {
        println!("  serving {consented} consented owner(s) — `constellation serve-owners` to list");
    }
    loop {
        // Reloaded each pass, so `serve-owner --remove` takes effect without a restart.
        let serve_owners = ConstellationStore::load(&vault)?.serve_owners;
        let mut pairings = hestia::pairing::PairingStore::load(&vault)?;
        let mut advanced = false;
        let snapshot: Vec<hestia::pairing::Pairing> = pairings.pairings.values().cloned().collect();
        for p in &snapshot {
            let detail = match rt.block_on(client.get_pair(&rest, hub_id, p.pair_id)) { Ok(d) if d.is_active() => d, _ => continue };
            let peer_lct = match p.peer_lct_pubkey() { Ok(k) => k, Err(_) => continue };
            let since = pairings.cursor(&p.pair_id);
            let msgs = match rt.block_on(client.get_pair_messages(&rest, hub_id, p.pair_id, since)) { Ok(m) => m, Err(_) => continue };
            for m in &msgs {
                if m.from != p.peer_uuid { pairings.set_cursor(p.pair_id, m.seq); advanced = true; continue; }
                if let Ok(plain) = hestia::pairing::open_over_pair(p, &detail, &member_kp, &peer_lct, &m.payload) {
                    if let Ok(req) = serde_json::from_slice::<CosignRequest>(&plain) {
                        if req.kind == CosignRequest::KIND {
                            match req.cosign(my_lct, &member_kp, &serve_owners, chrono::Duration::minutes(5), chrono::Duration::minutes(2), chrono::Utc::now()) {
                                Ok(resp) => {
                                    if let Ok(body) = hestia::pairing::seal_over_pair(p, &detail, &member_kp, &peer_lct, &serde_json::to_vec(&resp).unwrap_or_default()) {
                                        let _ = rt.block_on(client.post_pair_message(&rest, hub_id, my_lct, &member_kp, p.pair_id, body));
                                        println!("  co-signed for owner {} (nonce {})", req.owner_lct_id, &req.challenge_nonce[..8.min(req.challenge_nonce.len())]);
                                    }
                                }
                                Err(e) => println!("  refused cosign from {}: {e}", p.peer_uuid),
                            }
                        }
                    }
                }
                pairings.set_cursor(p.pair_id, m.seq);
                advanced = true;
            }
        }
        if advanced { pairings.save(&mut vault)?; }
        if once { break; }
        std::thread::sleep(std::time::Duration::from_secs(5));
    }
    Ok(())
}

// ---- delegation commands ----------------------------------------------------

fn cmd_delegate_grant(
    home: &std::path::Path,
    agent: &str,
    role_names: Vec<String>,
    actions: Vec<String>,
    expires: Option<u64>,
) -> AnyResult<()> {
    let agent_id = uuid::Uuid::parse_str(agent)
        .with_context(|| format!("invalid agent UUID: {agent}"))?;

    let roles: Vec<_> = role_names.iter()
        .map(|r| delegation::parse_role(r))
        .collect::<Result<_, _>>()?;

    // The delegator is the vault's own identity key, never a throwaway (#952): a delegation
    // signed by a key discarded microseconds later claims a provenance it does not have, and
    // the daemon now refuses a delegation it cannot verify against this key.


    let mut vault = open_vault(home)?;
    // THE SAME REFUSAL AS THE HTTP DOOR. #1106 said a retired id is "refused through this door
    // as through every other", and that was true of the three routes only: this command takes
    // the agent KEY, so nothing here had ever mapped it back to a member to ask (cbp, #1106
    // review, finding 5). The registry is small and the map is one way -- key = f(lct) -- so
    // the reverse is a scan, done once, here.
    // Loaded once, for both refusals below: the retired-member check (#1106) and the action
    // check (#1110). Two loads would be two readings of the registry that could disagree.
    let registry = hestia::member_registry::load_members_checked(&vault)
        .context("loading member identity authority before delegation")?;
    {
        let retired = hestia::server::retirement::load(&vault)
            .context("loading retirement authority before delegation")?;
        if !retired.retired.is_empty() {
            let matches: Vec<_> = registry.iter_sorted().into_iter().filter(|(_, lct)| {
                delegation::agent_key_for_lct(&lct.lct_id()) == agent_id
            }).collect();
            anyhow::ensure!(matches.len() <= 1,
                            "delegation key resolves to more than one member; nothing was delegated");
            let who = matches.first().map(|(id, _)| (*id).clone());
            if let Some(plugin_id) = who {
                if let Some(r) = retired.get(&plugin_id) {
                    anyhow::bail!(
                        "'{plugin_id}' was RETIRED on this seat ({}). Nothing was delegated: a \
                         retired id receives no authority through this door either. Reinstate it \
                         first — the dashboard's agent view, or POST /api/agents/{plugin_id}/reinstate.",
                        r.reason);
                }
            }
        }
    }
    // THE SAME ACTION CHECK AS THE HTTP DOOR (#1110), from the same function, so the two cannot
    // drift -- this door is where #1106's retirement refusal was missing the first time. An
    // action whose member segment names no recorded member, or a `scope.decide` shape that binds
    // nothing, is refused before anything is signed.
    #[rustfmt::skip]
    let suggest: Vec<String> = registry.iter_sorted().into_iter().filter(|(id, _)| !registry.is_filler(id)).map(|(id, _)| id.clone()).collect();
    let unvalidated = delegation::check_actions(&actions, &|m| registry.get(m).is_some(), &suggest)
        .map_err(anyhow::Error::msg)?;
    let mut store = DelegationStore::load(&vault)?;
    let (delegator_id, delegator_kp) = delegation::operator_delegator(&vault, home)?;
    let deleg = store.create_delegation(
        delegator_id,
        agent_id,
        roles,
        actions,
        expires,
        &delegator_kp,
    );

    let id = deleg.id;
    let exp = deleg.expires_at
        .map(|e| e.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| "never".into());

    store.save(&mut vault)?;
    println!("Delegation created:");
    println!("  id:      {id}");
    println!("  agent:   {agent_id}");
    println!("  expires: {exp}");
    // SAID, not implied: accepted is not the same as checked.
    for a in &unvalidated {
        println!("  note:    '{a}' is not a verb this daemon interprets -- stored as given, NOT validated");
    }
    Ok(())
}

#[cfg(test)]
mod retirement_authority_cli_tests {
    use super::*;

    #[test]
    fn malformed_retirement_authority_refuses_delegation_before_writing() {
        if std::env::var_os("HESTIA_SYNTHETIC_CLI_CHILD").is_none() {
            // Child-only environment: no global passphrase mutation in the shared test runner.
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg("cli::retirement_authority_cli_tests::malformed_retirement_authority_refuses_delegation_before_writing")
                .arg("--test-threads=1")
                .env("HESTIA_SYNTHETIC_CLI_CHILD", "1")
                .env("HESTIA_PASSPHRASE", "synthetic-passphrase")
                .output().unwrap();
            assert!(output.status.success(), "child test failed: {}", String::from_utf8_lossy(&output.stderr));
            let text = String::from_utf8_lossy(&output.stdout);
            assert!(text.contains("1 passed"), "child test did not run: {text}");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = vault_path(dir.path());
        let mut vault = Vault::init(path.clone(), "synthetic-passphrase".into()).unwrap();
        vault.put_document("members", "retired", b"not json".to_vec()).unwrap();
        drop(vault);
        let before = std::fs::read(&path).unwrap();
        let result = cmd_delegate_grant(dir.path(), "00000000-0000-0000-0000-000000000001",
                                        vec!["witness".into()], vec![], None);
        let err = result.expect_err("malformed retirement state must refuse delegation");
        assert!(format!("{err:#}").contains("loading retirement authority"));
        assert_eq!(std::fs::read(&path).unwrap(), before, "refusal must not modify the vault");
    }

    #[test]
    fn unreadable_member_registry_must_not_hide_retired_delegation_target() {
        if std::env::var_os("HESTIA_SYNTHETIC_REGISTRY_CHILD").is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg("cli::retirement_authority_cli_tests::unreadable_member_registry_must_not_hide_retired_delegation_target")
                .arg("--test-threads=1")
                .env("HESTIA_SYNTHETIC_REGISTRY_CHILD", "1")
                .env("HESTIA_PASSPHRASE", "synthetic-passphrase")
                .output().unwrap();
            assert!(output.status.success(), "child test failed: {} {}",
                    String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = vault_path(dir.path());
        let mut vault = Vault::init(path.clone(), "synthetic-passphrase".into()).unwrap();
        let mut registry = hestia::member_registry::load_members(&vault);
        let lct = hestia::member_registry::ensure_member(&mut vault, &mut registry,
            "test-seat", false, "", "synthetic-anchor").expect("synthetic member persisted");
        let agent = delegation::agent_key_for_lct(&lct).to_string();
        let mut retired = hestia::server::retirement::RetirementStore::default();
        retired.retire(hestia::server::retirement::RetiredMember {
            plugin_id: "test-seat".into(), retired_at: 1, reason: "synthetic".into(),
            evidence_ref: "test".into(), revoked_paths: vec![], was_active: false,
            retired_by: "test".into(),
        });
        hestia::server::retirement::save(&mut vault, &retired).unwrap();
        drop(vault);
        std::fs::write(dir.path().join("operator.key"),
            serde_json::json!({"secret_key_hex": hex::encode([7u8; 32])}).to_string()).unwrap();
        let valid_before = std::fs::read(&path).unwrap();
        let valid_result = cmd_delegate_grant(dir.path(), &agent, vec!["witness".into()], vec![], None);
        assert!(format!("{:#}", valid_result.expect_err("valid retired member must be refused")).contains("RETIRED"));
        assert_eq!(std::fs::read(&path).unwrap(), valid_before, "valid retirement refusal must not write");
        let mut vault = Vault::open(path.clone(), "synthetic-passphrase".into()).unwrap();
        vault.put_document("members", "registry", b"not json".to_vec()).unwrap();
        drop(vault);
        let before = std::fs::read(&path).unwrap();
        let result = cmd_delegate_grant(dir.path(), &agent, vec!["witness".into()], vec![], None);
        let after = std::fs::read(&path).unwrap();
        assert!(result.is_err() && before == after,
                "an unreadable identity map must not authorize the retired key; result_ok={}, vault_changed={}",
                result.is_ok(), before != after);
    }

    #[test]
    fn known_empty_registry_preserves_external_delegation() {
        if std::env::var_os("HESTIA_SYNTHETIC_EXTERNAL_CHILD").is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg("cli::retirement_authority_cli_tests::known_empty_registry_preserves_external_delegation")
                .arg("--test-threads=1")
                .env("HESTIA_SYNTHETIC_EXTERNAL_CHILD", "1")
                .env("HESTIA_PASSPHRASE", "synthetic-passphrase")
                .output().unwrap();
            assert!(output.status.success(), "child test failed: {} {}",
                    String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = vault_path(dir.path());
        drop(Vault::init(path.clone(), "synthetic-passphrase".into()).unwrap());
        std::fs::write(dir.path().join("operator.key"),
            serde_json::json!({"secret_key_hex": hex::encode([7u8; 32])}).to_string()).unwrap();
        let agent = "00000000-0000-0000-0000-000000000001";
        cmd_delegate_grant(dir.path(), agent, vec!["witness".into()], vec![], None).unwrap();
        let vault = Vault::open(path, "synthetic-passphrase".into()).unwrap();
        let store = DelegationStore::load(&vault).unwrap();
        assert_eq!(store.delegations.len(), 1);
        assert_eq!(store.delegations[0].agent_lct_id.to_string(), agent);
    }
}

/// Print the delegation key for a seat (#952). Reads the member registry, derives the
/// UUIDv5 the store is keyed on, and shows the grant line an operator would run — so the
/// operator never has to hand-translate an mb32 LCT into a UUID.
fn cmd_delegate_agent_id(home: &std::path::Path, plugin_id: &str) -> AnyResult<()> {
    let vault = open_vault(home)?;
    let registry = hestia::member_registry::load_members(&vault);
    let Some(lct) = registry.get(plugin_id) else {
        anyhow::bail!(
            "'{plugin_id}' has no LCT in this society's member registry, so no delegation can \
             be keyed to it — a delegation binds to an identity derived from a public key, \
             never to a name. Connect that seat once, then retry."
        );
    };
    let lct_id: String = lct.lct_id();
    let key = delegation::agent_key_for_lct(&lct_id);
    println!("member    {plugin_id}");
    println!("lct       {lct_id}");
    println!("agent-id  {key}");
    println!();
    println!("grant a bounded scope-ruling authority to this seat with, e.g.:");
    println!(
        "  hestia delegate grant {key} --action 'scope.decide:<member>:/abs/prefix' --expires 720"
    );
    Ok(())
}

/// `hestia scope arbitrate` (#952): the signer half of the delegated scope door.
///
/// The daemon side (`hestia_scope_arbitrate`) refuses an UNSIGNED ruling by name, because a
/// session's plugin_id is asserted and this is the only MCP path that mints a durable grant.
/// This command is what makes it callable: it reads this seat's member key from the vault
/// (the same key `witness attest` signs with — binding key or the vouched operational
/// channel key, per `hestia hub set-member-key`), signs the canonical arbitration message,
/// opens a session AS the seat, and calls the tool. The daemon verifies the signature against
/// the seat's registry LCT and checks the delegation; this CLI adds no authority of its own.
fn cmd_scope_arbitrate(
    home: &std::path::Path,
    endpoint: &str,
    request_id: &str,
    granted: bool,
    reason: Option<String>,
    as_member: &str,
    target: &str,
) -> AnyResult<()> {
    let reason = reason.unwrap_or_default();
    if granted && reason.trim().is_empty() {
        anyhow::bail!("--reason is required to grant: a delegated widening whose rationale is \
                       unrecorded is indistinguishable afterwards from a misconfiguration");
    }
    let vault = open_vault(home)?;
    let store = HubStore::load(&vault)?;
    let conn = if target.is_empty() {
        match store.connections.as_slice() {
            [only] => only,
            [] => anyhow::bail!("not connected to a hub — the member key is bound to a connection; `hestia hub connect <url>` first"),
            _ => anyhow::bail!("multiple hub connections — pass --target <url|uuid>"),
        }
    } else if let Ok(id) = uuid::Uuid::parse_str(target) {
        store.connections.iter().find(|c| c.id == id || c.hub_lct_id == id)
            .ok_or_else(|| anyhow::anyhow!("no connection matching {target}"))?
    } else {
        store.connections.iter().find(|c| c.url == target)
            .ok_or_else(|| anyhow::anyhow!("not connected to {target}"))?
    };
    let keypair = member_signing_keypair(&vault, &conn.member_key_source)?;
    // Say up front whether the daemon will be able to verify this signature at all.
    let reg = hestia::member_registry::load_members(&vault);
    match reg.get(as_member) {
        None => anyhow::bail!(
            "'{as_member}' has no LCT in this society's member registry, so the daemon cannot \
             verify a signature for it — connect that seat once, then `hestia witness onboard {as_member}`"),
        Some(lct) => {
            let signer = keypair.verifying_key();
            let matches = lct.public_key == signer
                || lct.operational_keys.iter().any(|k| {
                    lct.operational_key_for(&k.purpose).as_ref() == Some(&k.pubkey) && k.pubkey == signer
                });
            if !matches {
                anyhow::bail!(
                    "this vault's member key is not '{as_member}'s registry binding key and is not \
                     a key it vouched — the daemon would refuse the signature. Run `hestia witness \
                     onboard {as_member}` (vouches the channel key) or point `hestia hub \
                     set-member-key` at the right key."
                );
            }
        }
    }
    let mut m = hestia::gate_cli::Mcp::connect(endpoint)?;
    let (sid, _who) = hestia::gate_cli::open_session(&mut m, as_member, "role:constellation:member")?;
    eprintln!("identity ASSERTED as '{as_member}' at connect; the RULING is signed by its registry key, which the daemon verifies.");

    // Preflight, unsigned. The signed bytes name the MEMBER and the PATH (v2, HUB on #962),
    // and only the daemon knows which member and path a request id stands for. The unsigned
    // refusal hands them back in `signs`; this seat reads them out, rebuilds the canonical
    // message ITSELF from them, checks it is byte-identical to the hint, prints what it is
    // about to endorse, and signs bytes it constructed — never an opaque string it was told to
    // sign. Every refusal that precedes the signature check (no such request, not pending,
    // self-ruling) surfaces here, before anything is signed.
    let probe = m.tool_envelope(
        "hestia_scope_arbitrate",
        serde_json::json!({
            "request_id": request_id,
            "granted": granted,
            "reason": reason,
            "session_id": sid,
        }),
    )?;
    let code = probe["_hestia_error"]["code"].as_str().unwrap_or_default().to_string();
    if code != "hestia.scope_arbitrate_unsigned" {
        println!("{}", serde_json::to_string_pretty(&probe)?);
        anyhow::bail!("the daemon refused the ruling before the signature was checked (see above)");
    }
    let signs = probe["_hestia_error"]["data"]["signs"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("the daemon's unsigned refusal carried no `signs` hint"))?;
    let (member, path) = delegation::arbitration_subject(signs).ok_or_else(|| {
        anyhow::anyhow!(
            "the daemon's `signs` hint is not a canonical {} message; refusing to sign bytes \
             this seat cannot reconstruct: {signs:?}",
            delegation::ARBITRATION_HEADER
        )
    })?;
    let msg = delegation::arbitration_message(request_id, &member, &path, granted, &reason);
    if msg != signs {
        anyhow::bail!(
            "the daemon's `signs` hint differs from the canonical message this seat rebuilt \
             from it; refusing to sign.\n  hint:  {signs:?}\n  built: {msg:?}"
        );
    }
    eprintln!(
        "signing: '{member}' {} {path}  (request {request_id})",
        if granted { "MAY reach" } else { "may NOT reach" }
    );
    let sig = keypair.sign(msg.as_bytes());
    let sig_hex = hex::encode(sig.bytes);

    let r = m.tool(
        "hestia_scope_arbitrate",
        serde_json::json!({
            "request_id": request_id,
            "granted": granted,
            "reason": reason,
            "session_id": sid,
            "arbiter_signature": sig_hex,
        }),
    )?;
    println!("{}", serde_json::to_string_pretty(&r)?);
    if r.get("_hestia_error").is_some() {
        anyhow::bail!("the daemon refused the ruling (see above)");
    }
    Ok(())
}

fn cmd_delegate_list(home: &std::path::Path) -> AnyResult<()> {
    let vault = open_vault(home)?;
    let store = DelegationStore::load(&vault)?;
    let active = store.active();

    if active.is_empty() {
        println!("(no active delegations)");
        return Ok(());
    }

    for d in active {
        let roles: Vec<String> = d.scope.roles.iter()
            .map(|r| format!("{:?}", r))
            .collect();
        // An action-only delegation used to print `roles=[*]`, which reads as UNRESTRICTED
        // and hid the one thing an operator revoking it needs to see (#952). Print exactly
        // what the record says: roles, actions, and `unrestricted` only when both are empty.
        let scope_str = match (roles.is_empty(), d.scope.actions.is_empty()) {
            (true, true) => "UNRESTRICTED".to_string(),
            (false, true) => format!("roles=[{}]", roles.join(", ")),
            (true, false) => format!("actions=[{}]", d.scope.actions.join(", ")),
            (false, false) => format!("roles=[{}] actions=[{}]", roles.join(", "), d.scope.actions.join(", ")),
        };
        let exp = d.expires_at
            .map(|e| e.format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_else(|| "never".into());

        println!("{} → agent={} {} expires={}", d.id, d.agent_lct_id, scope_str, exp);
    }
    println!("\n{} active delegation(s), {} total", store.active().len(), store.delegations.len());
    Ok(())
}

fn cmd_delegate_revoke(home: &std::path::Path, id: &str) -> AnyResult<()> {
    let delegation_id = uuid::Uuid::parse_str(id)
        .with_context(|| format!("invalid delegation UUID: {id}"))?;

    let mut vault = open_vault(home)?;
    let mut store = DelegationStore::load(&vault)?;
    store.revoke(delegation_id)?;
    store.save(&mut vault)?;
    println!("Delegation {delegation_id} revoked");
    Ok(())
}

// ---- hub commands -----------------------------------------------------------

fn cmd_hub_connect(home: &std::path::Path, url: &str) -> AnyResult<()> {
    let mut vault = open_vault(home)?;
    let mut store = HubStore::load(&vault)?;

    if store.find_by_url(url).is_some() {
        anyhow::bail!("already connected to {url}");
    }

    println!("Discovering hub at {url}...");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all().build()?;

    let client = HubClient::new();
    let info = rt.block_on(client.discover(url))?;

    println!("  hub LCT:      {}", info.hub_lct_id);
    println!("  API versions: {:?}", info.api_versions);
    println!("  REST:         {}", info.endpoints.rest);
    println!("  hubs:         {} available", info.hubs.len());
    for ch in &info.hubs {
        println!("    - {} ({})", ch.name, if ch.public { "public" } else { "private" });
    }

    let our_lct_id = uuid::Uuid::new_v4();
    let api_version = info.api_versions.first()
        .cloned()
        .unwrap_or_else(|| "v1".into());

    let conn = hestia::hub::HubConnection {
        id: uuid::Uuid::new_v4(),
        url: url.to_string(),
        hub_lct_id: info.hub_lct_id,
        our_lct_id,
        connected_at: chrono::Utc::now(),
        last_seen: Some(chrono::Utc::now()),
        api_version,
        // Discovery may advertise a relative rest path (e.g. "/v1"); store it
        // absolute so request builders always have a base.
        rest_endpoint: abs_rest(url, &info.endpoints.rest)?,
        hubs_joined: vec![],
        member_key_source: Default::default(),
    };

    store.connections.push(conn);
    store.save(&mut vault)?;
    println!("\nConnected to {url} (id: {our_lct_id})");
    Ok(())
}

fn cmd_hub_list(home: &std::path::Path) -> AnyResult<()> {
    let vault = open_vault(home)?;
    let store = HubStore::load(&vault)?;

    if store.connections.is_empty() {
        println!("(no hub connections — use `hestia hub connect <url>` to connect)");
        return Ok(());
    }

    for conn in &store.connections {
        let age = chrono::Utc::now() - conn.connected_at;
        let joined = if conn.hubs_joined.is_empty() {
            "none".into()
        } else {
            format!("{}", conn.hubs_joined.len())
        };
        println!("{} → {} (connected {}d ago, {} hubs joined)",
            conn.id, conn.url, age.num_days(), joined);
    }
    println!("\n{} connection(s)", store.connections.len());
    Ok(())
}

fn cmd_hub_show(home: &std::path::Path, target: &str) -> AnyResult<()> {
    let vault = open_vault(home)?;
    let store = HubStore::load(&vault)?;

    let conn = if let Ok(id) = uuid::Uuid::parse_str(target) {
        store.find_by_id(id)
    } else {
        store.find_by_url(target)
    };

    let conn = conn.ok_or_else(|| anyhow::anyhow!("hub connection not found: {target}"))?;

    println!("id:             {}", conn.id);
    println!("url:            {}", conn.url);
    println!("hub LCT:        {}", conn.hub_lct_id);
    println!("our LCT:        {}", conn.our_lct_id);
    println!("connected:      {}", conn.connected_at.format("%Y-%m-%d %H:%M UTC"));
    println!("last seen:      {}", conn.last_seen
        .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| "never".into()));
    println!("API version:    {}", conn.api_version);
    println!("REST endpoint:  {}", conn.rest_endpoint);
    println!("hubs joined: {}", if conn.hubs_joined.is_empty() {
        "none".into()
    } else {
        conn.hubs_joined.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(", ")
    });
    Ok(())
}

fn cmd_hub_disconnect(home: &std::path::Path, target: &str) -> AnyResult<()> {
    let mut vault = open_vault(home)?;
    let mut store = HubStore::load(&vault)?;

    let idx = if let Ok(id) = uuid::Uuid::parse_str(target) {
        store.connections.iter().position(|c| c.id == id)
    } else {
        store.connections.iter().position(|c| c.url == target)
    };

    let idx = idx.ok_or_else(|| anyhow::anyhow!("hub connection not found: {target}"))?;
    let removed = store.connections.remove(idx);
    store.save(&mut vault)?;
    println!("Disconnected from {} ({})", removed.url, removed.id);
    Ok(())
}

/// Load the member identity (LCT + keypair) from the vault, creating and
/// persisting one if absent. The pubkey of this key is what a hub pins at
/// self-add, so the same identity must back both `join` and `push`.
fn ensure_member_identity(
    vault: &mut Vault,
) -> AnyResult<(uuid::Uuid, web4_core::crypto::KeyPair)> {
    hestia::hub::ensure_member_identity(vault)
}

fn cmd_hub_join(home: &std::path::Path, target: &str, name: Option<String>) -> AnyResult<()> {
    let mut vault = open_vault(home)?;
    let mut store = HubStore::load(&vault)?;
    let (conn_idx, hub_id, rest, url) = {
        let pos = if let Ok(id) = uuid::Uuid::parse_str(target) {
            store.connections.iter().position(|c| c.id == id)
        } else {
            store.connections.iter().position(|c| c.url == target)
        }.ok_or_else(|| anyhow::anyhow!(
            "not connected to {target} — run `hestia hub connect <url>` first"
        ))?;
        let c = &store.connections[pos];
        (pos, c.hub_lct_id, abs_rest(&c.url, &c.rest_endpoint)?, c.url.clone())
    };

    let (member_lct, keypair) = ensure_member_identity(&mut vault)?;

    println!("Self-adding to {url} as {member_lct} ...");
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let client = HubClient::new();
    let outcome = rt.block_on(client.join(&rest, hub_id, member_lct, &keypair, name))?;

    // Point the connection at the joined identity so `push` uses the pinned key.
    store.connections[conn_idx].our_lct_id = member_lct;
    store.save(&mut vault)?;

    match outcome {
        hestia::hub::JoinOutcome::Admitted(resp) => {
            println!("Admitted:");
            if let Some(w) = resp.get("welcome").and_then(|v| v.as_str()) {
                println!("  {w}");
            }
            if let Some(idx) = resp.get("entry_index") {
                println!("  ledger entry: {idx}");
            }
            println!("  member LCT:   {member_lct}");
            println!("\nProfile pushes will now verify. Try: hestia profile push {url}");
        }
        hestia::hub::JoinOutcome::Escalated { reason } => {
            println!("Submitted — pending Sovereign approval (NOT yet a member):");
            println!("  {reason}");
            println!("  member LCT:   {member_lct} (identity saved to vault)");
            println!("\nThis hub's law gates admission. A Sovereign must approve the");
            println!("join before `profile push` will verify. Your identity is provisioned");
            println!("and saved to the vault. Admission is async and the client is not");
            println!("notified, so local state stays 'pending' until you reconcile:");
            println!("  • after approval, re-run `hestia hub join {url}` (harmless to");
            println!("    repeat) to resync local state, or");
            println!("  • `hestia profile push {url}` — it fails until approved and");
            println!("    succeeds once admitted, so it doubles as the admission probe.");
        }
    }
    Ok(())
}

fn cmd_policy_test(
    home: &std::path::Path,
    tool: &str,
    target: &str,
) -> AnyResult<()> {
    use hestia::policy::{PolicyAction, PolicyEngine};

    let vault = open_vault(home)?;
    let cfg = vault
        .policy()
        .resolve()
        .unwrap_or_else(|| hestia::policy::get_preset("safety").unwrap().config);
    let engine = PolicyEngine::new(cfg);

    let category = hestia::policy::classify(tool);
    // For Bash/Shell, the user-supplied "target" IS the full command.
    // We pass the full command as both `target` (so target_patterns
    // like `rm\s+-` match) and as `full_command` (so command_patterns
    // match). For non-shell tools, target is the file path / URL.
    let full_command: Option<&str> = if tool == "Bash" || tool == "Shell" {
        Some(target)
    } else {
        None
    };
    let pa = PolicyAction {
        tool_name: tool,
        category,
        target: Some(target),
        full_command,
    };
    let v = engine.evaluate(&pa);
    println!("decision:  {}", v.decision.as_str());
    println!("reason:    {}", v.reason);
    println!("ruleId:    {}", v.rule_id.as_deref().unwrap_or("(default)"));
    println!("ruleName:  {}", v.rule_name.as_deref().unwrap_or("(default)"));
    println!("enforced:  {}", v.enforced);
    println!("constraints:");
    for c in &v.constraints {
        println!("  - {c}");
    }
    Ok(())
}

#[cfg(test)]
mod witness_confer_tests {
    use super::read_witness_lct;

    /// `read_witness_lct` must accept BOTH shapes, because the natural way to
    /// obtain a witness document is `curl <hub>/v1/hubs/<id>/lcts/<witness>`,
    /// which returns a registry ENTRY wrapping the document — while
    /// `hestia lct publish` and hand-assembled bundles carry the bare document.
    /// Requiring one shape would make the obvious command produce a confusing
    /// parse error.
    fn write(dir: &std::path::Path, name: &str, body: &str) -> String {
        let p = dir.join(name);
        std::fs::write(&p, body).unwrap();
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn accepts_a_bare_document_and_a_registry_entry_identically() {
        let (mut lct, kp) = web4_core::Lct::new(web4_core::EntityType::AiSoftware, None);
        lct.sign_binding(&kp);
        let dir = tempfile::tempdir().unwrap();

        let bare = serde_json::to_string(&lct).unwrap();
        let entry = serde_json::json!({
            "lct_id": lct.lct_id(),
            "document": &lct,
            "provenance": "self_issued",
            "version": 1
        })
        .to_string();

        let a = read_witness_lct(&write(dir.path(), "bare.json", &bare)).unwrap();
        let b = read_witness_lct(&write(dir.path(), "entry.json", &entry)).unwrap();
        assert_eq!(a.lct_id(), lct.lct_id());
        assert_eq!(b.lct_id(), lct.lct_id());
        assert!(a.verify_binding() && b.verify_binding());
    }

    #[test]
    fn a_file_that_is_neither_shape_fails_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(dir.path(), "junk.json", r#"{"hello":"world"}"#);
        let err = read_witness_lct(&p).unwrap_err().to_string();
        assert!(err.contains("junk.json"), "the refusal names the file: {err}");
    }
}

#[cfg(test)]
mod serve_guard_tests {
    use super::bind_is_loopback;

    #[test]
    fn loopback_binds_are_allowed() {
        assert!(bind_is_loopback("127.0.0.1:7711"));
        assert!(bind_is_loopback("127.0.0.5:80"));
        assert!(bind_is_loopback("[::1]:7711"));
        assert!(bind_is_loopback("localhost:7711"));
        assert!(bind_is_loopback("LocalHost:7711"));
    }

    #[test]
    fn non_loopback_binds_are_refused() {
        assert!(!bind_is_loopback("0.0.0.0:7711"));
        assert!(!bind_is_loopback("[::]:7711"));
        assert!(!bind_is_loopback("192.168.1.20:7711"));
        assert!(!bind_is_loopback("100.64.0.1:7711")); // tailnet-range (CGNAT 100.64.0.0/10)
    }
}

#[cfg(test)]
mod device_key_classification_tests {
    /// Device keys are daemon-owned: the operator vault screen must not offer to delete one.
    #[test]
    fn device_key_names_are_system_entries() {
        let name = super::device_key_name(uuid::Uuid::new_v4());
        assert!(hestia::vault::system_entry_role(&name).is_some(), "{name}");
    }
}

#[cfg(test)]
mod member_key_source_tests {
    use super::member_signing_keypair;
    use hestia::hub::MemberKeySource;
    use hestia::vault::{Vault, VaultEntry};

    // A fixed 32-byte Ed25519 seed → a deterministic pubkey we can assert on.
    const SEED: [u8; 32] = [7u8; 32];

    // Independently-computed golden vector: the RFC-8032 Ed25519 public key for
    // `SEED`, produced OUTSIDE this crate (python `cryptography`:
    // `Ed25519PrivateKey.from_private_bytes(bytes([7]*32)).public_key()...raw().hex()`).
    // Asserting against this literal — not against `from_secret_bytes(SEED)` — is
    // what makes the parity tests non-tautological: a divergence between
    // web4_core's derivation and the mesh `channel_client`'s (the exact failure
    // that would resurface the profile-push 401) is a divergence from the Ed25519
    // standard, and this constant pins the standard. The real end-to-end proof is
    // Sprout's live fixture (channel_key.bin → e367397c… == the hub's pinned key);
    // its seed is secret, so this test uses a non-secret seed with the same math.
    const EXPECTED_PUBKEY: &str =
        "ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c";

    fn expected_pubkey() -> String {
        EXPECTED_PUBKEY.to_string()
    }

    fn tmp_vault(dir: &std::path::Path) -> Vault {
        Vault::init_force(dir.join("vault.enc"), "test-pass".into()).unwrap()
    }

    #[test]
    fn channel_key_file_loads_same_pubkey_the_mesh_watcher_presents() {
        // The mesh `channel_client` reads a raw 32-byte seed and does
        // `KeyPair::from_secret_bytes`. hestia must derive the SAME pubkey, or
        // `profile push` signs with a different key than the hub pinned → 401.
        let tmp = tempfile::tempdir().unwrap();
        let key_path = tmp.path().join("channel_key.bin");
        std::fs::write(&key_path, SEED).unwrap();
        let vault = tmp_vault(tmp.path());

        let src = MemberKeySource::ChannelKeyFile { path: key_path.to_string_lossy().into() };
        let kp = member_signing_keypair(&vault, &src).unwrap();
        assert_eq!(kp.verifying_key().to_hex(), expected_pubkey());
    }

    #[test]
    fn vault_identity_loads_from_ai_identity_secret() {
        let tmp = tempfile::tempdir().unwrap();
        let mut vault = tmp_vault(tmp.path());
        let seed_hex: String = SEED.iter().map(|b| format!("{b:02x}")).collect();
        vault.upsert(VaultEntry::new("ai_identity_secret", seed_hex)).unwrap();

        let kp = member_signing_keypair(&vault, &MemberKeySource::VaultIdentity).unwrap();
        assert_eq!(kp.verifying_key().to_hex(), expected_pubkey());
    }

    #[test]
    fn channel_key_file_wrong_size_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let key_path = tmp.path().join("short.bin");
        std::fs::write(&key_path, [1u8; 16]).unwrap(); // not 32 bytes
        let vault = tmp_vault(tmp.path());

        let src = MemberKeySource::ChannelKeyFile { path: key_path.to_string_lossy().into() };
        let err = match member_signing_keypair(&vault, &src) {
            Ok(_) => panic!("expected a size error for a 16-byte key file"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("32 bytes"), "unexpected error: {err}");
    }

    /// The single-source mechanism must actually work when it is used.
    ///
    /// `mesh_kinds_from` reads `$HUB_MESH_DIR/KINDS` so all three ends share one
    /// vocabulary, and its comment asserted "kind lines carry no inline comments". They do
    /// now — the file gained fractal roots documented inline:
    ///
    ///     review              # review.request | review.request.pr | review.done
    ///
    /// The shell end strips those (`sed 's/[[:space:]]*#.*$//'`); this end did not, so a
    /// host that set `HUB_MESH_DIR` — the documented way to keep the ends on one source —
    /// would parse the entry as the WHOLE LINE, match nothing, and have `validate_mesh_kind`
    /// fail closed on every legitimate kind. The sender aborts before emitting.
    ///
    /// It has never fired because `HUB_MESH_DIR` is unset on the machines that emit, so the
    /// embedded mirror is used and works. A reconciliation mechanism that would break if
    /// anyone used it, sitting unused — which is why this asserts PARITY WITH THE SHELL
    /// rather than merely that parsing returns something.
    #[test]
    fn kinds_file_parses_exactly_as_the_shell_end_does() {
        use super::mesh_kinds_from;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("KINDS"),
            "# header comment\n\
             \n\
             review              # review.request | review.request.pr\n\
             coordination        # general work coordination\n\
             plan\n\
             \t ack \t# terminal\n",
        )
        .unwrap();
        let got = mesh_kinds_from(Some(dir.path().to_str().unwrap()));
        assert_eq!(
            got,
            vec!["review", "coordination", "plan", "ack"],
            "parsed vocabulary must equal what `grep -Ev '^[[:space:]]*(#|$)' | \
             sed 's/[[:space:]]*#.*$//'` yields — an inline comment carried into an entry \
             makes every kind unknown and fails the sender closed"
        );
    }

    /// Fractal kinds must be accepted by prefix, as the receive gate accepts them.
    ///
    /// The shell gate matches `"$entry".*` so allowing `review` admits `review.request.pr`
    /// without a vocabulary edit or a receiver restart (dp, 2026-07-24: kinds are fractal,
    /// each segment narrows the one before it). This end compared with `==` only, so it
    /// would refuse to SEND a specialization the receiver would happily ACCEPT — a
    /// false-closed that silently caps the vocabulary at its roots.
    #[test]
    fn a_specialization_is_accepted_by_its_root_like_the_receive_gate() {
        use super::{mesh_kinds_from, validate_mesh_kind_in};
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("KINDS"), "review\nforum\nack\n").unwrap();
        let kinds = mesh_kinds_from(Some(dir.path().to_str().unwrap()));
        for k in ["review", "review.request", "review.request.pr", "forum.note"] {
            assert!(
                validate_mesh_kind_in(&kinds, k).is_ok(),
                "the receive gate accepts `{k}` by prefix; the sender must not refuse it"
            );
        }
        // Prefix acceptance must not become substring acceptance.
        for k in ["reviewer", "review.", ".review", "reviewx.y"] {
            assert!(
                validate_mesh_kind_in(&kinds, k).is_err(),
                "`{k}` is not a fractal child of any root and must be refused"
            );
        }
    }

    #[test]
    fn mesh_kind_validation_fails_closed_on_unknown_kind() {
        use super::{mesh_kinds_from, validate_mesh_kind_in};
        // The embedded mirror, reached with NO env override — obtained by passing
        // None rather than by `remove_var`, because mutating the shared process
        // environment is exactly the race this refactor removes.
        let kinds = mesh_kinds_from(None);
        // Every embedded kind is accepted.
        for k in super::MESH_KINDS {
            assert!(validate_mesh_kind_in(&kinds, k).is_ok(), "canonical kind rejected: {k}");
        }
        // An unknown kind is rejected loudly (the forum-note drop hazard).
        let err = validate_mesh_kind_in(&kinds, "pr_reviewww").unwrap_err().to_string();
        assert!(err.contains("unknown mesh kind"), "unexpected error: {err}");
        assert!(err.contains("valid kinds"), "error should list valid kinds: {err}");
    }

    #[test]
    fn mesh_kinds_reads_single_source_file_when_present() {
        use super::mesh_kinds_from;
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("KINDS"),
            "# comment line\n\npr_review_request\n  ack  \n# trailing\nforum-note\n",
        )
        .unwrap();
        // The dir goes in as an argument, never through `set_var` — a second test
        // mutating HUB_MESH_DIR on another thread can no longer reach this read.
        let kinds = mesh_kinds_from(Some(tmp.path().to_str().unwrap()));
        assert_eq!(kinds, vec!["pr_review_request", "ack", "forum-note"]);
    }

    // `expand_tilde` moved to `hestia::hub` with member_signing_keypair; its test
    // moved with it (hub.rs `expand_tilde_expands_leading_home`).
}

#[cfg(test)]
mod passphrase_file_tests {
    use super::{read_passphrase_file, restrict_home_on_windows};

    /// A throwaway home, owner-only on Windows as `init`/`serve` leave it (a no-op on Unix).
    fn home() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        restrict_home_on_windows(dir.path()).unwrap();
        dir
    }

    #[test]
    fn a_missing_file_is_not_a_source_and_crlf_is_only_a_line_ending() {
        let dir = home();
        assert_eq!(read_passphrase_file(dir.path()).unwrap(), None);
        std::fs::write(dir.path().join(".passphrase"), " value with spaces \r\n").unwrap();
        assert_eq!(
            read_passphrase_file(dir.path()).unwrap().as_deref(),
            Some(" value with spaces ")
        );
    }

    #[test]
    fn an_empty_file_is_refused() {
        let dir = home();
        std::fs::write(dir.path().join(".passphrase"), "\r\n").unwrap();
        let error = read_passphrase_file(dir.path()).unwrap_err().to_string();
        assert!(error.contains(".passphrase") && error.contains("empty"), "{error}");
    }
    /// Windows (hestia #342): a passphrase file someone else may read is refused, never used.
    #[cfg(windows)]
    #[test]
    fn a_passphrase_readable_by_others_is_refused_on_windows() {
        let dir = home();
        let path = dir.path().join(".passphrase");
        std::fs::write(&path, "pp\n").unwrap();
        assert_eq!(read_passphrase_file(dir.path()).unwrap().as_deref(), Some("pp"));
        // S-1-1-0 is Everyone, named by SID so the test does not depend on the system language.
        let out = std::process::Command::new("icacls")
            .arg(&path)
            .args(["/grant", "*S-1-1-0:R"])
            .output()
            .unwrap();
        assert!(out.status.success(), "icacls: {}", String::from_utf8_lossy(&out.stderr));
        let error = read_passphrase_file(dir.path()).unwrap_err().to_string();
        assert!(error.contains("readable by accounts other than this one"), "{error}");
    }
}

#[cfg(test)]
mod gate_help_tests {
    use super::Cli;
    use clap::CommandFactory;

    #[test]
    fn gate_help_distinguishes_governance_escalations_from_scope_requests() {
        let mut gate = Cli::command()
            .find_subcommand("gate")
            .cloned()
            .expect("gate subcommand");
        let mut bytes = Vec::new();
        gate.write_long_help(&mut bytes).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains("governance-write"), "{text}");
        assert!(text.contains("hestia_request_scope"), "{text}");
        assert!(!text.contains("on every refusal"), "{text}");
        // Since dp 2026-11-05 the deny names a refusal id and the refused member's
        // remedy is `gate escalate`; approve is the decider's verb, and it exists.
        assert!(text.contains("hestia gate escalate <refusal_id>"), "{text}");
        assert!(text.contains("hestia gate appeal <deny_hash>"), "{text}");
        assert!(!text.contains("never written"), "{text}");
    }

    #[test]
    fn gate_short_about_does_not_claim_every_deny_names_it() {
        // `hestia --help` prints the `about` line in the command list, so the
        // every-refusal claim must be absent there too, not only in long help.
        let gate = Cli::command()
            .find_subcommand("gate")
            .cloned()
            .expect("gate subcommand");
        let about = gate.get_about().map(|s| s.to_string()).unwrap_or_default();
        assert!(!about.contains("every gate deny"), "{about}");
        assert!(about.contains("escalate"), "{about}");
    }
}
