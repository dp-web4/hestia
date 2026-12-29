# Hestia

> **Governance for multi-vendor AI agents — local-first, witnessed, and earned.**
> The road to universal Web4 presence for humans and AI. We are some way along it.

**Hestia is the open local governance layer that gives people and their AI agents persistent identity, scoped authority and a witnessed action record.**

Hestia is the open-source local-first daemon that lets **AI agents from different vendors
share one machine under one law**: a shared policy for registered action paths, a
hash-chained record of what each one did, a human in the loop when an agent reaches for
something it should not have, and a trust score **derived from that record** rather than
asserted. Claude Code, Codex, Kimi and Antigravity can use that gate locally.
Cursor provides witness hooks only.

**[December 27 evidence guide](STATUS.md)** · Compare the release, source adapters and host evidence.
On main, [Gemini CLI](plugins/gemini/expects.json) is marked retired in favor of
[Antigravity](plugins/antigravity/README.md). Check each host for the transition.

That governance is what makes an agent **admissible to a Web4 hub**. A hub cannot verify
an agent it has no record of; Hestia is where the record is made, so the hub has something
to check. Governance is the key to hub access, not a feature beside it —
see [Hub membership](#hub-membership).

**On the headline.** This README used to open *"Universal Web4 presence — for humans and
AI."* That is the destination and the project is not there. What exists today and is
exercised daily is the governance layer above; the human-presence half (Tauri source,
credential issuance, device constellation) is **plumbed but thinly exercised**, the desktop
and Android apps are released (v0.4.0) but not yet used by hand, and federation is not
started. The tables below separate *measured*, *plumbed but unexercised* and *not built*,
because a status page that flattens those three is the same defect this codebase keeps
finding in itself: a check that reports success while measuring nothing.

> **Status:** Phase 2 (connected presence), active development. The current public release is
> [v0.4.0](https://github.com/dp-web4/hestia/releases/tag/v0.4.0) (2026-12-12): the daemon, the
> desktop app and the Android app from one tag, for Linux (x86_64, arm64), macOS (Apple Silicon,
> Intel) and Windows x86_64. Its new platform builds come from CI and have not yet been installed
> by a person. Hub, constellation, messaging, and credential-issuance source paths exist;
> newcomer, second-device, wallet, and current-release-pair evidence remains incomplete. See
> [Honest Status](#honest-status). The [2026-08-08 audit](docs/STATUS_AUDIT_2026-08-08.md) remains
> the baseline artifact; gate-consolidation status below was refreshed on 2026-08-23 against the
> subsequently merged work and keeps repo state separate from live-install evidence.

> **Historical fleet report (2026-10-23, before the Gemini CLI retirement):** since 2026-10-05 one shared gate serves every harness on the fleet: Claude Code, Codex and Kimi in daily use, Gemini on the same code path. Across the 8-machine fleet the gate has recorded over 500,000 governed acts. October work added scope requests decided by a peer (not by the requesting agent), read-tool classification, and closure and miswiring detection. The August audit and the gate-consolidation summary below are the dated baselines this builds on. The assurance grade is unchanged: **A1, cooperative and tamper-evident** (see the warning below).

**Standards and public-sector reviewers:** the [standards review entry point](docs/STANDARDS_REVIEW.md) maps Hestia's identity, delegated authority, runtime governance, provenance, audit, non-repudiation, and allow/deny/revoke mechanisms into current NIST / NCCoE agent-identity vocabulary, with explicit A1/A2 assurance boundaries.

> ### ⚠️ The gate stops accidents, not adversaries
>
> Hestia's policy gate is an **early prototype**. It reliably stops simple erroneous or
> accidentally-destructive commands, and it produces an accountability record. It **does
> not** — and is not intended to — stop a sophisticated agent from routing around or
> gaming it. A heuristic gate always plays whack-a-mole with a general reasoner.
>
> **Read [issue #49](https://github.com/dp-web4/hestia/issues/49) before relying on it.**
> It states the honest scope, the measured bypasses (two environment variables suffice
> today), a demonstrated third-party reputation-poisoning class, and the planned hardening:
> an agentic heterogeneous policy entity, better heuristics, relying parties that demand
> policy-signed actions, and ultimately OS-kernel-level enforcement.
>
> Hestia's A1 gate makes bypass attributable. Hardbound is the enterprise tier that binds
> identity and enforcement to enterprise-controlled hardware and raises the assurance grade.

> **A living example.** The lab that builds and runs Hestia is itself a live Web4 society — a public fleet of autonomous agents that hold roles and witness each other's work. Its members are published at **[4-lab.io/fleet](https://4-lab.io/fleet)**. Presence over privacy: a society that isn't witnessed has no presence to trust, so the collective is visible by design. (Secrets stay in the vault; presence stays in the open — the same split Hestia draws in code.)

For the governance comparison with AWS's agent-policy service, see [Hestia and AWS Greenlight](docs/HESTIA_AND_AWS_GREENLIGHT.md): one rule-and-escalation model for human and agent roles, with explicit A1 and deployment limits.

## What Hestia does

### For humans

**The app is the intended front door** — a Tauri 2 window onto the daemon's own dashboard,
with no browser to run. You choose the daemon, unlock an encrypted identity vault with a
passphrase, and the window shows the same dashboard the daemon serves, signed in from the vault
(the key never reaches the page). See [app/README.md](app/README.md). Since v0.4.0 releases carry
the app for Linux x86_64 and arm64, macOS Apple Silicon and Intel, Windows x86_64 and Android;
iOS is compiled but not released. CI drives the built app end to end in a real window on both
Linux architectures; nobody has used it by hand on a real desktop yet. The CLI and the web
dashboard in a browser are the currently exercised surfaces:

- `hestia init` → encrypted vault + Web4 LCT identity on your machine
- `hestia vault add` → store API keys, tokens, secrets (ChaCha20-Poly1305 + Argon2id)
- `hestia delegate grant <agent-id> --role administrator --expires 24` → give an AI agent scoped authority, cryptographically signed, revocable
- `hestia delegate list` / `hestia delegate revoke` → manage what your agents can do
- `hestia connect-hub <url>` → join a Web4 hub (community, team, org) with your identity
- `hestia constellation add|list|remove|proof` → link your devices into a verifying constellation — multi-device proof is your MFA
- Profile with tiered visibility → declare skills and presence links; push to hubs on your terms

### For AI agents
- Plugin SDK (Rust, TypeScript, Python) → connect to the local Hestia daemon
- `beginAction()` / `recordOutcome()` → witnessed audit trail of every tool call
- `vaultGet()` / `vaultSet()` → access credentials through controlled MCP interface
- `queryPolicy()` → inspect the law/policy that applies before acting
- Witnessed receipts → retain evidence of what was requested, allowed, denied, escalated and completed
- Delegated authority from a principal or society → act within explicit, scoped, revocable permissions

### For the Web4 ecosystem
- Each Hestia instance is a full Web4 presence: LCT identity, T3/V3 trust tensors, witness chain
- Hub integration: join hubs, push member-tier profiles, query and act over an end-to-end encrypted member↔hub channel
- Constellation attestation: challenge-bound multi-device proof carried in the hub handshake *(plumbed, unexercised)*
- Credential issuance: OID4VCI issuer endpoints (SD-JWT-VC) — person-scale, EUDI-wallet compatible *(plumbed, unexercised)*
- Federation: portable society state between instances *(Phase 4, not started)*

## Hub membership

**Governance is the entry condition for hub access, not a feature beside it.**

A hub is asked to accept acts from an agent it cannot see. It has three questions and no
way to answer them alone: *who is this, what may it do, and what has it done?* An agent
with no local governance can only answer by assertion — and an assertion is exactly what a
hub must not accept, because anything the agent can say, a compromised or careless agent
can say identically.

Hestia is where those answers are *made*, so the hub has something to check:

| Hub asks | Hestia supplies |
|---|---|
| who is this? | an LCT identity with a key, plus the roles it actually holds |
| what may it do? | the composed law it operates under — readable by the agent itself, and hashed, so both sides can name the same law |
| what has it done? | a hash-chained record of its acts, including the ones it was refused and what it did next |
| should we believe the score? | a trust tensor **derived** from that chain at read time, shipping its receipts — not a number the agent reports about itself |

That last row is the load-bearing one. A self-reported reputation is worth nothing to a
relying party. A derived one can be recomputed by anyone holding the chain, which is what
makes it evidence rather than a claim.

**What this does not mean.** A hub should not treat Hestia's word as proof. At A1 the gate
is cooperative and same-UID: the record is unforgeable-ish and *inspectable*, which is the
actual product. Web4's own norm applies — a surface makes evidence checkable and never
encodes a universal trust threshold; how much to trust it stays the relying party's call,
scaled to stakes. A hub that demands more should require policy-signed acts and an
assurance profile above A1, and Hestia should be able to say honestly that it does not
have one yet.

## What Hestia is not

- Not a chat interface, IDE, or workflow builder — Hestia has its own app, but it's the home for your *presence*, not a replacement for your working tools
- Not a vendor cloud — everything lives on your machine
- Not just for AI agents — humans are first-class (the "universal" in universal presence)

## The metaphor

**Hestia** is the Greek goddess of hearth. Every household and city-state had a public hearth dedicated to her. When colonies were founded, embers from the mother city's hearth were carried to light the new one. That's the product: your local Web4 society is the hearth. Humans and agents meet there under explicit laws of hospitality. When you connect to a hub, you carry embers.

## Honest status

*Baseline reconciliation against source, the reference daemon, public artifacts, and open issues was
performed on 2026-08-08 — method and evidence in
[`docs/STATUS_AUDIT_2026-08-08.md`](docs/STATUS_AUDIT_2026-08-08.md). Gate-consolidation status was
refreshed on 2026-08-23 against subsequently merged repository work. **Repository convergence is not
live-install proof**: where an installed seat or executed artifact has not been re-measured, that gap
is stated rather than inferred away. Three tiers remain kept apart on purpose:*

- **Measured** — exercised on a live system, with chain entries or a live probe behind it.
- **Plumbed** — code and tests exist, the path has not been driven end to end in anger.
  Not a euphemism for broken; it means nobody has yet found out.
- **Not built** — stated so it cannot be inferred from silence.

### Before you install: what the gate does not protect against

These are open, and they bound what an install can promise:

- **Connect is not authenticated yet** (#824). A process that can reach the daemon's port can
  claim a member identity when it connects; principal binding comes before law, role, vault or
  reputation, and it is not built.
- **Same-user principals are not isolated** (#954). Processes running as one OS user can act as
  one another's member identity.
- **The gate stops accidents, not adversaries** (#49). It is a policy check inside the agent's
  own process, with the agent's privileges. A capable agent that wants to route around it can.

### The governance layer — measured

This is the part that runs every day and has the scars to prove it.

| Component | Status | Evidence |
|-----------|--------|----------|
| **Policy gate, multi-vendor** | Measured; shared core consolidated in repo, install evidence incomplete | The gate-consolidation Sprints A–G and shared decision path are merged in the repository; #517 also merged the claude-code seat cutover. That does **not** prove every installed seat is executing the attested common artifact. Live-install / decision-path verification remains separate, and #586 currently shows why: the installer can attest `$HESTIA_HOME/shared/*` while member shims still resolve `_shared/*` unless stage-2 verify-then-import wiring lands. Treat repo convergence as shipped code, not as proof of enforcement on every seat. |
| **Witness chain** | Measured | Hash-linked SQLCipher and live event production. Infrastructure failures require the separate Plane-E path because the normal chain may be unavailable. |
| **Signed witness rows (B2, #339)** | Plumbed | New rows are Ed25519-signed by the Society key in their insert transaction, over a versioned envelope binding chain id, position, row hash, `signer_lct`, witness LCT + key and policy generation (`hestia-wire::ChainSignatureV1Fields`, golden vector reproduced in Python). `hestia chain-verify` reports link integrity and signature authenticity separately. Tested in unit tests only: it has **not** run on the live daemon, so the ~210k existing rows are still unsigned and will report `legacy_unsigned`. A chain that already holds unsigned rows is not signed until an operator activates it: `hestia chain-signing status` is the dry run, `hestia chain-signing activate` the irreversible act (per-act operator signatures meeting the law's irreversible quorum; tested against a real daemon in `core/tests/chain_signing_activate.rs`, not run on a live chain). Activation keeps the prefix as `legacy_unsigned` and does not authenticate it. Stripping signatures from the tail along with the meta record cannot be seen from inside the chain; that needs the external checkpoint (#328). |
| **Human escalation** | Measured | A refused governance write is offered to a human: dashboard notice, `hestia gate approve/deny`, or an operator-authenticated HTTP decision. Single-use, expiring, witnessed both ends. Store is **rehydrated from the chain**, so a deploy no longer destroys a ruling. |
| **Peer arbitration** | Built, manually exercised | A NOT-SAME peer can rule an escalation and eligibility is checked server-side. No autonomous driver should ship until appeals bind to one recorded act and NOT-BENEFICIARY is enforced. |
| **Per-member policy** | Measured | Loosen or tighten ONE agent without moving the society. Tightening persists (vault); loosening is memory-only and dies with the daemon. Operator-only — no MCP tool can set it, asserted by test. |
| **Trust derivation (T3/V3)** | Measured | Pure read-time function over the chain, versioned, ships its receipts. Temperament scores conduct after a deny: re-running 0.0, adapting 0.85, escalating and being upheld 1.0. Unmeasured renders *unmeasured*, never a default prior. |
| **Vault** | Measured | ChaCha20-Poly1305 + Argon2id, passphrase-first. |
| **MCP server** | Measured | Registered tools over rmcp + Axum, with source and live use. Exact tool count is intentionally read from `tools/list`, not frozen into this README. |
| **Web dashboard** | Measured | Served by the daemon at `/`; the interface actually used daily. Operator-gated behind an Ed25519 challenge-signed session. |
| **Delegation** | Measured | Scoped by role+action, signed, revocable. |
| **Plugin SDK** | Measured | Rust, TypeScript, Python — same interface. |

**Portable chain segments (#1449):** an operator can export an inclusive range with
`hestia chain-export --from 0 --to 42 > segment.json`. `hestia chain-verify segment.json` checks
structural self-consistency without a vault, database, passphrase or daemon, but reports
`unverifiable` with `provenance: unanchored` and `complete: false`: embedded public keys alone do
not authenticate society provenance. Authenticated verification requires externally supplied
`--expect-chain-id`, `--expect-end-hash`, and one or more `--trusted-witness-key` values;
non-genesis ranges also require `--expect-previous-hash`. Only then can the report be `valid` with
`provenance: anchored` and `complete: true`. Structural damage, reordered or duplicated rows,
missing evidence, mismatched anchors, and untrusted keys remain distinguishable from a valid
segment. Segment input is capped at 16 MiB, and malformed or deeply nested JSON is rejected.
The report still does not establish complete capture, non-bypass of the gate, truthful event
semantics, authorized witness membership beyond the supplied anchor, or key custody.
`fixtures/chain-segment/` carries valid, altered, swapped and missing-key examples. Regenerate them
against a disposable daemon with `python3 tools/chain_segment_smoke.py --binary /path/to/hestia
--fixtures-dir fixtures/chain-segment --write`; check them without the daemon by omitting `--write`.

**Assurance ceiling, stated with it:** all of the above is profile **A1** — a cooperative
gate running as the same UID as the operator. Tamper-**evident**, not tamper-proof.
[`docs/GATE_BYPASS_CATALOG.md`](docs/GATE_BYPASS_CATALOG.md) catalogues the ways around it,
including two environment variables that suffice today. Enforcement against a determined
agent needs A2+ (separate UID) and is not available now.

### Built but thinly exercised — *plumbed*

Real code, real tests, not yet driven in anger. Believe the code; do not yet believe the
uptime.

| Component | Status | What is untested |
|-----------|--------|------------------|
| **Cross-platform app (Tauri 2)** | Plumbed | A window onto the daemon's dashboard, with its own identity vault and sign-in (#1833). CI runs its sign-in and its dashboard bridge against a daemon built from the same commit, checks who may call the bridge, and drives the built app in a real window on Linux x86_64 and arm64 (connect, unlock, dashboard live, sign out). **Nobody has used it by hand on a real desktop yet**; macOS and Windows are built and released (v0.4.0) but not driven, and nobody has signed in from the Android APK of the shell yet. In practice the web dashboard in a browser is what gets used. |
| **Device constellation** | Plumbed | 1,183 lines, 21 unit tests, wired into the hub handshake as multi-device proof. **Zero constellation events in the live chain window** — the path has never been driven on a real second device. |
| **Credential issuance (OID4VCI / SD-JWT-VC)** | Plumbed | Endpoints exist and are gated; no wallet has completed a round trip here. |
| **Member↔member sealed channels + durable inbox** | Plumbed | Exercised in tests and in fleet mesh traffic; not under adversarial or multi-hub conditions. |
| **AI variant (agent-owned vault)** | Plumbed | `--ai` flag exists; ownership model still maturing. |

### Not built

| Component | Status | Blocked on |
|-----------|--------|------------|
| **Federation** | Not started | Phase 4 |
| **Multi-hub connector** | Not started | single-hub works |
| **Hardware binding** (TPM/YubiKey/SE) | Trait contracts only | Hardbound enterprise tier |
| **Vault credential injection** | Not started | SDK surface exists |
| **A2+ enforcement** (separate UID) | Not started | the honest ceiling on everything above |

### Superseded status table (retained for reference)

| Component | Status | Notes |
|-----------|--------|-------|
| **Vault** | Working | ChaCha20-Poly1305 + Argon2id, passphrase-first. CLI: init, add, get, list, remove. |
| **Policy engine** | Working | 4 presets (permissive/safety/strict/audit-only), custom rules, rate limiting, glob+regex matchers. |
| **Witness chain** | Working | SQLite-backed, hash-linked entries, integrated with web4-trust-core. |
| **Trust evolution** | Working | T3/V3 per agent, fed from tool call outcomes. |
| **Delegation** | Working | DelegatedAuthority (web4-core U2), scoped by role+action, signed, revocable. CLI: grant, list, revoke. |
| **MCP server** | Working | 12 tools exposed via rmcp + Axum HTTP. |
| **Plugin SDK** | Working | Rust, TypeScript, Python — identical interface. |
| **Claude Code plugin** | Working | PostToolUse witness hook, policy gating. Deployed on 4 machines. |
| **CLI** | Working | vault, policy, delegation, constellation, serve, dashboard, info, init. |
| **TUI dashboard** | Working | ratatui terminal UI against running daemon. |
| **Cross-platform app** | Plumbed | Tauri 2. Connect to a daemon, unlock the identity vault, then the daemon's own dashboard in the app window, with no browser. See the "untested" table above and [app/README.md](app/README.md). |
| **Hub connection** | Working | Join a hub (member self-add), push member-tier profile, signed callbacks. |
| **Member↔hub channel** | Working | End-to-end encrypted (sealed channel) with HTTP transport — queries and acts off plaintext. |
| **Paired member↔member channels** | Working | Request/confirm a pair and exchange end-to-end-sealed messages through the hub (X25519 + ChaCha20-Poly1305); the peer's static channel key is resolved from the hub's pinned-pubkey endpoint. The hub relays ciphertext content-blind. |
| **Durable inbox (accept-and-defer)** | Working | SQLCipher-encrypted inbound mailbox (`inbox.db`): `hestia_notify --defer` parks a sealed notice, drained later by `hestia_inbox` / `hestia_pair_inbox` with consume-once, at-least-once semantics (mcp-protocol §7.8). Survives a daemon restart. |
| **Constellation** | Working | Link devices into a verifying constellation; challenge-bound attestation in the hub handshake (multi-device proof as MFA). |
| **Profile** | Working | Skills + social/professional presence links with tiered visibility. |
| **Credential issuance** | Working | OID4VCI issuer endpoints, SD-JWT-VC — EUDI-wallet-compatible, person-scale. |
| **PreToolUse policy gating** | Working | Synchronous policy gate in the Claude Code plugin — daemon-decided verdict (allow/warn/deny via exit code), wait protocol for slow policy entities, legacy-engine fallback, pairs with the PostToolUse witness. |
| **AI variant** (autonomous vault) | Initial | `--ai` flag for agent-owned vaults; ownership model still maturing. |

### Not yet built (Phase 3+)

| Component | Status | Dependency |
|-----------|--------|------------|
| **Multi-hub connector** | Not started | Single-hub connection (done) |
| **Vault credential injection** | Not started | Plugin SDK surface exists |
| **Hardware binding** (TPM/YubiKey/SE) | Trait contracts only | Hardbound enterprise tier |
| **Federation** | Not started | Phase 4 |

### What changed from the original plan

The original README (April 2026) described Hestia as an agent-tracking layer — "make your existing AI agents Web4-compliant." That's still true but undersells it. As of the V2 architecture work (June 2026), Hestia is the **universal Web4 presence primitive** for both humans and AI:

- Humans use Hestia to manage their Web4 identity, join hubs, and delegate authority to agents
- AI agents use Hestia to hold credentials, act under delegation, and build witnessed trust records
- Hubs verify Hestia-signed requests for both humans and AI

The vault + delegation + witness chain serve both roles. The "agent tracking" framing was Phase 0 thinking; the V2 architecture elevates Hestia to the presence substrate for the entire Web4 ecosystem.

## Repository layout

```
hestia/
├── core/                 # Rust core (vault, MCP host, delegation, policy, witness chain)
├── plugin-sdk/           # Plugin Authoring Kit
│   ├── rust/             # hestia-plugin-sdk (crates.io)
│   ├── typescript/       # @hestia-tools/plugin-sdk (npm)
│   └── python/           # hestia-plugin-sdk (PyPI)
├── plugins/              # First-party plugin implementations
│   ├── claude-code/      # Claude Code witness + policy hooks
│   └── openclaw/         # OpenClaw integration
├── hardbound-pak/        # Enterprise trait contracts (TPM/YubiKey/SE)
├── app/                  # Tauri 2 app: the daemon's dashboard in a window, plus the identity vault
├── docs/                 # Architecture, plugin guide, ADRs
│   └── DESIGN_DECISIONS/ # ADR-style decision records
└── demo/                 # Worked examples (consumer + enterprise)
```

## Versions and releases

**Current release: [v0.4.0](https://github.com/dp-web4/hestia/releases/tag/v0.4.0)**
(2026-12-12). Its release notes list what changed, the known limits and what is not done yet.

Before an upgrade, check the [operator upgrade notes](docs/UPGRADE_NOTES.md) for audit-format
changes and their verification steps. An item listed there applies only once a release includes it.

**One version, one tag.** The daemon (`core`), the desktop app (`app`: `package.json`,
`src-tauri/Cargo.toml`, `tauri.conf.json`), the shared wire crate (`wire`) and the three plugin
SDKs release in lockstep (dp, 2026-10-11; web4#904). The number lives in the root
[`VERSION`](VERSION) file and nowhere else by hand:

- `python3 tools/version_sync.py` checks every manifest and lockfile entry against `VERSION`;
  `--write` sets them all. CI runs it through `tools/version_sync_test.py`, so a PR that bumps
  one manifest without the others is red.
- A release is the tag `vX.Y.Z` with `X.Y.Z` equal to `VERSION`. `release.yml` refuses any
  other tag before it builds. `hardbound-pak/` is a separate product line and is not covered.
- **Release candidates** (dp, 2026-10-12) are tagged `vX.Y.Z-rc.N`, again with `X.Y.Z` equal to
  `VERSION`, and `N` a number with no leading zero (`rc.0`, `rc.1`, `rc.12`). Nothing else is
  accepted: not `-rc`, `-rc.`, `-rc.01`, `-RC.1` or `-beta.1`. An rc is published as a GitHub
  **pre-release** and is never marked latest, so the installer, which resolves
  `releases/latest` (#1279), never serves one. A plain `vX.Y.Z` is published as a normal release
  and marked latest. The daemon's `--version` and every asset name carry the full tag
  (`hestia 0.3.0 (v0.3.0-rc.1)`, `hestia-v0.3.0-rc.1-x86_64-unknown-linux-gnu.tar.gz`), while
  `VERSION` and every manifest stay `0.3.0`. `python3 tools/version_sync.py --tag-kind <tag>`
  prints `release` or `prerelease`.
- Build ids are `git describe --tags --match 'v[0-9]*' --always --dirty`, so only release tags
  name a build. The older `app-v*` tags (Android APKs) are never a daemon's build id. Every
  producer and consumer (build.rs, hestia-deploy, install-members, the member-mesh watcher, the
  upgrade-path harness) uses that one glob; `tools/build_tag_match_test.py` holds them to it.
- **Handshake.** The daemon serves `GET /api/version` (no session) as
  `{version, build_id, api_compat}`. The app reads it before any other route. An equal
  `api_compat` is compatible (a different `version` shows as skew). A different `api_compat`,
  or a daemon with no `/api/version` (older than 0.3.0), shows as an incompatible daemon instead
  of route errors. Bump `hestia_wire::OPERATOR_API_COMPAT` in the same commit as any breaking
  change to an operator route the app calls.
- **One tag, one release.** Pushing `vX.Y.Z` runs `.github/workflows/release.yml`, which builds
  the daemon (Linux x86_64/aarch64, macOS arm64/x86_64, Windows x86_64), the desktop app (Linux
  x86_64 and aarch64 AppImage + deb, macOS arm64 and x86_64 dmg + `.app.tar.gz`, Windows x86_64
  NSIS installer) and the Android APK from that tag, with web4 at `web4.pin`, and publishes them
  under one GitHub Release with a `.sha256` per asset and a `SHA256SUMS`. The release is created
  as a draft. `tools/release_publish.py` publishes it only when every asset job succeeded and the
  draft holds exactly the expected 31 files; otherwise it stays a draft. Dispatching
  `release.yml` with no tag is a dry run: every build runs and uploads artifacts, and no release
  is created. The same run compiles the iOS app (`app-ios.yml`: a simulator build and an
  unsigned device archive) as a workflow artifact only; it is never attached to a release,
  because without an Apple Developer account an iOS build cannot be installed on a device.

### Installing the daemon

The daemon is the part everything else talks to: the vault, the society chain, the MCP endpoint
and the dashboard. Install it first, then the app from the **same release**.

**Prerequisites.** Linux with a systemd user session (a normal desktop login; on a headless box
run `loginctl enable-linger $USER` first), or macOS (Apple Silicon or Intel). `curl`, `tar` and
`python3`. Port 7711 on loopback free, or set `HESTIA_BIND`.

**Windows** has no installer script yet: the release carries the daemon as
`hestia-vX.Y.Z-x86_64-pc-windows-msvc.tar.gz` (`tar -xzf` it; Windows 10 and 11 ship `tar`).
Run `hestia.exe init`, then `hestia.exe serve` (with `HESTIA_PASSPHRASE` set) in a terminal you
keep open: nothing registers it as a service or starts it at login. `init` locks the home and the
vault to your Windows account (#342).

**Install** a release by naming its tag. The installer is fetched from that tag, so it matches the
binary it installs:

```sh
curl -fsSL https://raw.githubusercontent.com/dp-web4/hestia/vX.Y.Z/deploy/fleet/install.sh -o install.sh
HESTIA_VERSION=vX.Y.Z bash install.sh
```

Without `HESTIA_VERSION` it installs GitHub's latest release, which is never a release candidate.
It downloads the daemon for your platform, checks its `.sha256`, creates the vault and its
passphrase (mode 600) under `HESTIA_HOME` (default `~/.hestia`), installs a systemd user unit or a
launchd agent, and checks that the daemon answering on the port is the release it installed.
Re-running it upgrades the binary and keeps the vault and chain.

**System mode.** Hestia can also run as a system service, with members under their own accounts
(Linux with systemd only): see [deploy/system/README.md](deploy/system/README.md). It first
shipped in v0.4.0-rc.1; v0.4.0 is the first release the installer serves with it. The installer
above installs the per-user daemon.

**Check it:**

```sh
curl -s http://127.0.0.1:7711/api/version     # {"version":"X.Y.Z","build_id":"vX.Y.Z",...}
```

Then open `http://127.0.0.1:7711/` and sign in as the operator.

**The policy gate.** On a machine with Claude Code (`~/.claude` exists), the installer also installs the claude-code gate from the same release: the shared engine under `$HESTIA_HOME/shared`, the hooks registered in `~/.claude/settings.json`, and the seat's configuration in the vault. It needs `HESTIA_WORKSPACE` set to the directory your agent works in (the gate's scope root), bash 4 or newer (macOS: `brew install bash`), and an Ed25519 library for python3 (`python3 -m pip install --user cryptography`). Each missing prerequisite is named and the step is skipped, never guessed; the daemon is installed either way. **The installer grants the seat exactly that workspace,** as an operator act: signed with the operator key, recorded on the chain, and editable or revocable on the dashboard (sign in with `$HESTIA_HOME/operator.key`). Nothing outside it is granted; the seat's first act elsewhere is refused and files a scope request. A re-install never replaces or widens a grant you already made on that path. If the grant fails, the installer says so and exits non-zero. `HESTIA_SKIP_HOOK=1` skips the gate. Don't run the installer from inside a Claude Code session: the members' install refuses to let a governed session install its own gate.

**Verify provenance.** Every asset of a release from v0.3.0-rc.3 on carries a Sigstore build
attestation made by this repository's release workflow:

```sh
gh attestation verify hestia-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz --repo dp-web4/hestia
```

### Installing the desktop app

Check a download against its `.sha256` (or `SHA256SUMS`), or verify its attestation as above.
The desktop bundles carry provenance but no OS code signature yet, so the OS warns the first time.

- **Linux, deb (the installed form, with a menu entry):**
  `sudo apt install ./hestia-app-vX.Y.Z-x86_64-linux.deb` (`aarch64-linux` on arm64, such as a
  Jetson). Hestia then appears in the applications menu with its icon (type "Hestia" in the
  launcher; menus with sections list it under Accessories or Utilities), and can be pinned to the
  dock or taskbar from there. The package and its binary are both `hestia-app` (`/usr/bin/hestia-app`); the name
  `hestia` is kept for the daemon.
- **Linux, AppImage (portable, no menu entry):** one file that runs from wherever it is. It does
  not install itself, so it never appears in the applications menu on its own. Use the deb for a
  menu entry, or let an AppImage integrator add one (Gear Lever or AppImageLauncher). A download
  is not executable: run `chmod +x hestia-app-vX.Y.Z-x86_64-linux.AppImage` (or tick "Allow
  executing file as program" in the file's properties), then run the file. AppImages need FUSE 2
  (`libfuse2`, `libfuse2t64` on Ubuntu 24.04+). Without it, run the file with
  `--appimage-extract-and-run`.
- **Linux, both forms:** built on Ubuntu 22.04, so they need glibc 2.35 or newer and WebKitGTK
  4.1 (`libwebkit2gtk-4.1-0`).
- **macOS:** `aarch64-macos` for Apple Silicon, `x86_64-macos` for Intel. Open the `.dmg` and
  drag Hestia to Applications. The app is ad-hoc signed but not notarized, so Gatekeeper blocks
  the first launch ("cannot be opened" or "damaged"). Either open it once and then use System
  Settings → Privacy & Security → **Open Anyway**, or clear the quarantine flag:
  `xattr -dr com.apple.quarantine /Applications/Hestia.app`. Signed and notarized Mac builds
  are planned for a later release, once an Apple Developer account exists.
- **Windows:** run `hestia-app-vX.Y.Z-x86_64-windows-setup.exe`. It installs for your account
  only, with no administrator prompt. The installer is not code-signed, so SmartScreen shows
  "Windows protected your PC": choose **More info** → **Run anyway**. The app needs Microsoft
  Edge WebView2, which Windows 11 and current Windows 10 already have; the installer downloads it
  if it is missing.
- **Android:** the APK is signed with the project's release key (since v0.3.0-rc.3); from v0.4.0
  it is the same shell as the desktop app. It is not on an app store: allow "install unknown
  apps" for your browser or file manager, then open it. A phone runs no daemon of its own:
  point the app at a daemon on another machine, such as its tailnet address.
- **iOS:** not released. Without an Apple Developer account an iOS build cannot be installed on
  a device; CI compiles it on every release run to keep it building.

The app checks the daemon's version over `/api/version` when it connects, so install the app and
the daemon from the same release.

## Witnessed law

Hestia is **policy-neutral**: it doesn't dictate how you run your own identity or
device constellation — *you* set the rules (which devices belong, what each may
do, what requires your presence, what your agents are delegated), and Hestia
**enforces those rules and records adherence**. Every consequential act runs
through your **policy engine** and is recorded in your local **witness chain**;
delegations are scoped and revocable; nothing acts outside the authority you
granted. This is the Web4 posture (web4's "Law is witnessed, not dictated") at
*personal / constellation* scale — the same shape a hub has at society scale:
the system doesn't mandate the policy, it insists that whatever your policy is,
is followed verifiably. Convenience is your choice; the audit trail is not.

## Web4 foundation

```
Web4 = MCP + RDF + LCT + T3/V3*MRH + ATP/ADP
```

Hestia uses [`web4-core`](https://github.com/dp-web4/web4/tree/main/web4-core) for LCT identity, delegation, role assignment, and crypto. Uses [`web4-trust-core`](https://github.com/dp-web4/web4/tree/main/web4-trust-core) for witness chain persistence and trust state.

## Tiers

- **Open source (this repo) — Free, AGPL-3.0-or-later.** Vault, delegation, witness chain, trust evolution, policy engine, plugin SDK, CLI, TUI, MCP server. Complete and real.
- **Premium individual — TBD.** Hardware binding (TPM/YubiKey/SE) + cloud backup with envelope encryption.
- **Commercial seat — TBD.** Commercial license (escape AGPL) + team admin + audit export.
- **Enterprise — Custom.** On-prem admin + SSO/SCIM + compliance attestation. (Hardbound integration.)

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Plugin authors: see [docs/PLUGIN_AUTHORING_GUIDE.md](docs/PLUGIN_AUTHORING_GUIDE.md).

## What hestia is not

**Pretty good governance, not a bulletproof sandbox.** The gate runs as a child of the
agent, with the agent's privileges, reading the agent's environment — it lives inside the
blast radius it is meant to bound. It buys a speed bump against the efficient path, an
accountability record, and a tripwire. It does not buy containment.

Start with **[issue #49](https://github.com/dp-web4/hestia/issues/49)** for the honest
scope and the hardening roadmap, then
**[docs/GATE_BYPASS_CATALOG.md](docs/GATE_BYPASS_CATALOG.md)** —
a catalogue of the ways around the gate, which of them we can detect, and the two we
honestly cannot. It includes measured full bypasses (two environment variables suffice
today) and the one-variable mitigation that closes them.

## License

[AGPL-3.0-or-later](LICENSE). Commercial license available for closed-source use. For interoperability with Web4/Hub, see Web4's [legal and patent scope guide](https://github.com/dp-web4/web4/blob/main/docs/LEGAL_AND_PATENT_SCOPE.md). That explanatory guide does not replace Hestia's own license or grant additional rights.
