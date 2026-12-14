# Hestia App — Cross-Platform Build Plan

**Date**: 2026-05-23 · **Status reconciled**: 2026-08-08 at `9a6a5c2`
**Author**: Legion (Opus 4.7); current-state reconciliation by Codex
**Status**: the app is publicly released from v0.4.0 (2026-12-12) for Linux, macOS, Windows and
Android, as a shell onto the daemon's own dashboard (#1834); no clean-device install transcript
on any platform and no iOS release yet. Platform rows below updated 2026-12-12 from the v0.4.0
release notes.

The original size and build-time figures were development measurements, not release guarantees.
They are not repeated as current because the repository has no automated artifact-budget check.

## Current verified state

This file began as a one-session implementation plan. Its unchecked boxes were never maintained,
while its header was changed to “Built,” producing two contradictory status systems in one file.
The table below is the current authority; the sprint list is retained as historical design context.

| capability | source | CI/release | honest status |
|---|---|---|---|
| React/Tauri app shell | since #1834 a shell: it chooses the daemon, holds the identity vault, signs in and shows the daemon's own dashboard; the old screens are no longer built (`app/README.md`) | `app-linux.yml` drives the built app in a real window on Linux x86_64 and arm64 per pull request | **released (v0.4.0), not yet used by hand** |
| Android | generated target; `app-android.yml` called by `release.yml` | v0.4.0 publishes the shell's universal APK, release-key signed | **released; nobody has signed in from the shell's APK yet** |
| Windows desktop app | Tauri bundle config targets desktop | v0.4.0 publishes a per-user NSIS installer (`-setup.exe`), not code-signed | **released; built by CI, no clean-device install recorded** |
| Linux desktop app | Tauri bundle config targets desktop | v0.4.0 publishes AppImage and deb for x86_64 and arm64 (built on Ubuntu 22.04) | **released (x86_64 and arm64); built by CI, CI drives both in a real window, no clean-device install recorded** |
| macOS desktop app | Tauri bundle config targets desktop | v0.4.0 publishes dmg and `.app.tar.gz` for Apple Silicon and Intel, ad-hoc signed, not notarized | **released (Apple Silicon and Intel); built by CI, not driven by any test, no clean-device install recorded; not notarized until an Apple Developer account exists** |
| iOS | `app-ios.yml` compiles a simulator build and an unsigned device archive on every release run | workflow artifact only, never attached to a release | **compiled, not released** (needs an Apple Developer account to sign) |
| daemon/app contract | `operator_live.rs` (handshake, sign-in, gated routes) and the dashboard bridge test | `ci.yml` (`app-daemon-contract`) runs them against a daemon built from the same commit; the app checks `/api/version` on connect | **enforced per commit in CI; no run recorded against a released pair** |
| Sovereign mode | daemon/core and UI paths exist | no clean-device end-to-end artifact | **plumbed** |
| Mirror/fleet mode | remote client and fleet UI code exist | no current multi-device release-pair run | **plumbed** |
| secure mobile key storage | design names platform keystores | no acceptance artifact located | **requirement, not demonstrated** |

### Release contract

A release may claim a platform only when all four are attached to the same release candidate:

1. a downloadable, integrity-addressed artifact for that platform;
2. a current compatible daemon or an embedded daemon with the same build contract;
3. a clean-device install/connect transcript;
4. a live client-contract run against the shipping pair.

At v0.4.0 the artifact rung and the same-tag daemon rung are met for Linux, macOS, Windows and
Android. Rung 3 is met on no platform: no clean-device install/connect transcript is recorded for
any of them. Rung 4 runs per commit in CI on Linux, not against the released pair.

## What we're building

A single Tauri 2.x application that runs on desktop (Linux, macOS, Windows) and
mobile (iOS, Android). Two modes from one binary:

- **Sovereign mode** (full node): local vault, local witness chain, local policy
  engine, local MCP server. The daemon as it exists today, wrapped in an app shell.
- **Mirror mode** (thin client): connects to one or more remote Hestia daemons,
  displays their state, relays policy decisions. No local vault or chain.

Mode is a runtime config toggle (`mode: sovereign | mirror`), not a build-time
split. A sovereign node can also mirror remote peers — these compose, not exclude.

## Why one app, not two

1. Federation (Phase 4) requires every node to be both — sovereign for its own
   actions, mirror for peers. Building them separately means rewriting for
   federation.
2. The thin client IS the full node minus `vault/` + `storage/` init. The UI,
   IPC bridge, and data model are identical — they just point at different
   data sources (local SQLite vs. remote HTTP).
3. Mirror mode is just a feature flag on the sovereign app: `--remote
   <host:port>` adds a remote data source alongside (or instead of) local.

## Architecture

```
hestia-app/
├── src-tauri/                    # Rust backend (Tauri + hestia core)
│   ├── src/
│   │   ├── main.rs               # Tauri entry, setup, system tray
│   │   ├── commands/             # Tauri IPC commands
│   │   │   ├── mod.rs
│   │   │   ├── dashboard.rs      # get_dashboard, get_failures
│   │   │   ├── vault.rs          # vault_list, vault_get, vault_set, vault_delete
│   │   │   ├── policy.rs         # get_policy, set_preset, add_rule
│   │   │   ├── chain.rs          # query_chain, chain_stats
│   │   │   ├── settings.rs       # get_config, set_mode, add_remote
│   │   │   └── remote.rs         # list_remotes, remote_dashboard, remote_status
│   │   ├── bridge.rs             # Wraps hestia core lib for Tauri context
│   │   └── remote.rs             # HTTP client to remote Hestia daemons
│   ├── Cargo.toml                # depends on hestia = { path = "../core" }
│   ├── tauri.conf.json
│   ├── capabilities/
│   │   └── default.json          # Tauri 2 capability permissions
│   └── icons/                    # App icons (flame)
├── src/                          # React + TypeScript frontend
│   ├── main.tsx                  # Entry point
│   ├── App.tsx                   # Router + layout
│   ├── pages/
│   │   ├── Dashboard.tsx         # Society overview, trust cards, chain feed
│   │   ├── Vault.tsx             # Credential management
│   │   ├── Policy.tsx            # Policy preset + rule editor
│   │   ├── Chain.tsx             # Witness chain explorer
│   │   ├── Fleet.tsx             # Remote daemon grid (mirror mode)
│   │   └── Settings.tsx          # Mode toggle, remote config, daemon status
│   ├── components/
│   │   ├── TrustCard.tsx         # Per-plugin trust tensor display
│   │   ├── ChainEntry.tsx        # Single witness chain row
│   │   ├── ChainFeed.tsx         # Live-scrolling chain entries
│   │   ├── TensorBar.tsx         # T3/V3 bar visualization
│   │   ├── ToolHistogram.tsx     # Tool usage chart
│   │   ├── StatusBadge.tsx       # Online/offline/degraded indicator
│   │   ├── PolicyRuleRow.tsx     # Single policy rule editor row
│   │   └── RemoteCard.tsx        # Remote daemon status card
│   ├── hooks/
│   │   ├── useHestia.ts          # Tauri invoke wrapper
│   │   ├── useDashboard.ts       # Polling dashboard data
│   │   └── useRemotes.ts         # Remote daemon state
│   ├── lib/
│   │   ├── types.ts              # TypeScript types mirroring Rust structs
│   │   └── tauri.ts              # Typed invoke bindings
│   └── styles/
│       └── global.css            # Hearth-fire palette, responsive layout
├── package.json
├── tsconfig.json
├── vite.config.ts
└── index.html
```

## Data flow

### Sovereign mode
```
React UI ─── Tauri IPC ───► Rust commands ───► hestia core lib
                                                  │
                                          ┌───────┼────────┐
                                          │       │        │
                                        Vault  Chain   TrustStore
                                     (~/.hestia/)
```

### Mirror mode
```
React UI ─── Tauri IPC ───► Rust commands ───► HTTP client
                                                  │
                                          GET /api/dashboard
                                          GET /api/failures
                                                  │
                                          Remote Hestia daemon
                                          (fleet machine:7711)
```

### Sovereign + Mirror (federation-ready)
```
React UI ─── Tauri IPC ───► Rust commands ─┬─► local hestia core
                                            └─► remote HTTP clients (N)
```

## Mobile considerations

- **Tauri 2.x mobile** uses WKWebView (iOS) and Android WebView. Same React
  frontend, responsive CSS.
- **Vault key storage**: iOS Keychain / Android Keystore for the vault master
  key (replaces passphrase prompt on desktop). Tauri 2 plugin `tauri-plugin-biometric`.
- **Background sync**: mirror mode polls on configurable interval (default 30s).
  iOS background app refresh or Android WorkManager for persistent monitoring.
- **Push notifications**: for policy decisions requiring user approval (Phase 2+).
  Initially: pull-based polling.
- **No local MCP server on mobile**: agents don't run on phones. Mobile is
  always sovereign-for-vault + mirror-for-fleet. MCP server module excluded
  from mobile builds via `#[cfg(not(target_os = "ios/android"))]`.

## What stays unchanged

- The hestia core daemon binary (`hestia serve`) continues to work standalone.
  The app is an additional surface, not a replacement.
- Plugin SDKs unchanged — they connect to the MCP server, which runs whether
  invoked from the app or CLI.
- Existing Claude Code hooks unchanged — they talk to localhost:7711 regardless
  of whether the daemon was started by the app or systemd.
- The embedded HTML dashboard at `/` stays — it's the zero-install fallback.

---

# Historical sprint plan

The checkboxes below describe the original intended decomposition. They are **not** a current
completion ledger. Current work should update the verified-state table above and
`STATUS_AUDIT_2026-08-08.md`, not infer completion from source-file presence.

## Sprint 1: Tauri scaffold + dashboard mirror
**Goal**: App launches, shows live dashboard data from local daemon.
**Estimate**: ~1 hour

- [ ] `npm create tauri-app` with React + TypeScript + Vite
- [ ] Wire `hestia` core as path dependency in `src-tauri/Cargo.toml`
- [ ] IPC command: `get_dashboard()` → calls local `/api/dashboard` or uses
      core lib directly
- [ ] Dashboard page: society stats, trust cards, chain feed, tool histogram
- [ ] Hearth-fire CSS theme (the palette from current HTML dashboard)
- [ ] System tray icon (flame) with show/hide toggle
- [ ] Build and run on Linux (this machine)

**Deliverable**: Desktop app showing same data as `http://127.0.0.1:7711/`

## Sprint 2: Vault + Policy UI
**Goal**: Full credential management and policy configuration through the app.
**Estimate**: ~1 hour

- [ ] Vault page: list credentials (name, scope, tags, last rotated — never
      show secret values in list)
- [ ] Vault add/edit modal: name, secret, scope tags, allowed consumers
- [ ] Vault delete with confirmation
- [ ] IPC commands: `vault_list`, `vault_get`, `vault_set`, `vault_delete`,
      `vault_rotate`
- [ ] Policy page: preset selector (permissive/safety/strict/audit-only)
- [ ] Policy rule list with add/edit/delete
- [ ] IPC commands: `get_policy`, `set_preset`, `add_rule`, `remove_rule`

**Deliverable**: Full vault + policy management without CLI

## Sprint 3: Witness chain explorer + settings
**Goal**: Searchable chain history, daemon configuration.
**Estimate**: ~45 min

- [ ] Chain page: paginated chain entries with search/filter
- [ ] Filter by: event_type, tool_name, success/fail, date range
- [ ] Chain entry detail view (full event_data JSON)
- [ ] Chain integrity indicator (hash verification status)
- [ ] Settings page: mode toggle (sovereign/mirror), bind address, data dir
- [ ] Daemon status panel: uptime, chain length, connected plugins, memory

**Deliverable**: Complete sovereign-mode app

## Sprint 4: Mirror mode + fleet view
**Goal**: Connect to remote Hestia daemons, display fleet state.
**Estimate**: ~1 hour

- [ ] Remote daemon configuration: add/remove/edit remotes (host:port + optional auth token)
- [ ] HTTP client in Rust backend: poll remote `/api/dashboard` on interval
- [ ] Fleet page: grid of remote daemon cards (status, chain length, trust summary)
- [ ] Click-through from fleet card to full remote dashboard view
- [ ] Mode toggle: sovereign-only / mirror-only / sovereign+mirror
- [ ] Connection health: online/offline/degraded per remote, auto-reconnect
- [ ] IPC commands: `add_remote`, `remove_remote`, `list_remotes`,
      `get_remote_dashboard`

**Deliverable**: Phone or second computer can monitor the fleet

## Sprint 5: Mobile targets
**Goal**: iOS and Android builds.
**Estimate**: ~1.5 hours

- [ ] Tauri 2 mobile init (`cargo tauri android init`, `cargo tauri ios init`)
- [ ] Responsive CSS: dashboard, vault, fleet pages adapt to narrow screens
- [ ] Touch-friendly: larger tap targets, swipe gestures for chain feed
- [ ] Conditional compilation: exclude MCP server on mobile
      (`#[cfg(not(any(target_os = "android", target_os = "ios")))]`)
- [ ] Vault master key: iOS Keychain / Android Keystore integration
      (fallback to passphrase if unavailable)
- [ ] Build APK (Android) and test on device/emulator
- [ ] Build IPA (iOS) if Xcode available, otherwise defer to CBP (macOS)

**Deliverable**: Mobile app running on at least Android

## Sprint 6: Polish + packaging
**Goal**: Production-ready packaging for all platforms.
**Estimate**: ~1 hour

- [ ] App icon set (flame, all required sizes)
- [ ] Splash screen (mobile)
- [ ] Linux: AppImage + .deb packaging
- [ ] Windows: MSI installer (can be cross-compiled or deferred to CBP)
- [ ] macOS: .dmg + notarization (deferred to CBP if needed)
- [ ] Android: signed APK/AAB
- [ ] iOS: TestFlight submission (requires Apple dev account)
- [ ] Update ARCHITECTURE.md with app build instructions
- [ ] Update README.md with app screenshots

**Deliverable**: Distributable packages for all platforms

---

## Post-build: what this enables

- **dp's phone** becomes a fleet dashboard — witness chains, trust state,
  policy decisions, all without SSH
- **Any machine** in the fleet can run sovereign + mirror, seeing peers
- **Federation** (Phase 4) is just mirror-mode with mutual trust negotiation
  instead of manual remote config
- **Enterprise** (Phase 4) is sovereign-mode on employee machines +
  admin-mirror for the security team
