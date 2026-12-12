# hestia-app-slint

The Hestia app without a web engine.

It does two things:

1. **Connects and signs in** to a Hestia daemon, with the same encrypted identity vault and
   three-key sign-in as the Hestia desktop app.
2. **Draws what the daemon describes.** After sign-in it asks the daemon for its list of
   screens and for a description of each screen, and draws them: tables, number cards, forms
   and buttons. There is no per-screen code in this app. A screen added to the daemon shows up
   here without an app change.

It exists for machines where memory is scarce and a browser, or a web view, is too much to
keep open next to the daemon. It is a native window drawn by [Slint](https://slint.dev) with
its software renderer: no browser, no web view, no OpenGL.

Status: first version, built and exercised by CI only (see "How it is tested"). Tracking
issue: #1833. A second variant keeps the Tauri app (`app/`) as the window; this one is the
no-web-engine variant.

## Run it

Download the artifact for your machine from the `app-slint` workflow run of the commit you
want (`hestia-app-slint-linux-x86_64` or `hestia-app-slint-linux-arm64`). It holds a deb and
the bare binary.

**Installed, with a menu entry:**

```bash
sudo apt install ./hestia-app-slint_*.deb
```

The app then appears in the applications menu as **Hestia (native)**, with a white outline on
black. Type "Hestia" in the launcher, and pin it to the dock from there. It installs beside the
Tauri app's `hestia-app` deb ("Hestia", green outline): the package, binary, menu entry and icon
names all differ. `sudo apt remove hestia-app-slint` removes it.

**Or the bare binary**, with no menu entry:

```bash
chmod +x hestia-app-slint
./hestia-app-slint                                  # the daemon on this machine
./hestia-app-slint --daemon http://127.0.0.1:7711   # or name it
./hestia-app-slint --screen govern.ledger           # open a particular screen after sign-in
```

It needs a graphical session (X11 or Wayland), glibc 2.35 or newer (Ubuntu 22.04 and later,
including JetPack 6 on a Jetson), and the usual desktop libraries: fontconfig, xkbcommon, and
either the X11 client libraries (`libx11-xcb1 libxcursor1 libxi6 libxkbcommon-x11-0`) or the
Wayland ones. It does not need a GPU.

To build it yourself, with the sibling `web4` checkout next to this repository (the same
layout the daemon needs):

```bash
sudo apt-get install libfontconfig1-dev libxkbcommon-dev libxkbcommon-x11-dev \
  libxcb-shape0-dev libxcb-xfixes0-dev
cd app-slint && cargo build --release --locked
```

| Setting | Meaning |
|---|---|
| `--daemon <url>` or `HESTIA_APP_DAEMON` | daemon address; otherwise the last one used, otherwise `http://127.0.0.1:7711` |
| `--screen <id>` | screen to open after sign-in |
| `HESTIA_APP_VAULT` | identity vault file; otherwise the desktop app's vault. The file must already exist: the first-use import of `~/.hestia/operator.key` happens only at the default vault path |
| `HESTIA_APP_LOG=1` | one line on stderr per sign-in, per screen read, and per change of screen with its cause (never a secret) |

## How it connects and signs in

1. **Address.** The sign-in view shows the daemon address. It is remembered between runs in
   `~/.config/hestia-app-slint/config.json`. For `https` and for this machine itself
   (`localhost`, `127.x`, `::1`) nothing more is asked. For plain `http://` to another
   machine, the session would travel unencrypted, so **nothing is sent to that address, not
   even the version check, until you tick a box accepting it**. The acceptance is for that
   exact address and for this run only; it is never saved. This is the same rule as the Tauri
   app's (#1834).
2. **Version check.** Before anything else the app reads the daemon's `GET /api/version` and
   compares the API generation. A daemon that speaks another generation, or has no version
   route, is refused with a sentence saying which side to upgrade; nothing else is sent to it.
3. **Unlock.** You type the vault passphrase. The vault is the same file the Hestia desktop
   app uses (`~/.local/share/com.web4.hestia/identity.vault` on Linux), so both apps are one
   identity. If there is no vault yet and the daemon's own operator credential is on this
   machine (`~/.hestia/operator.key`), it is imported into a new vault protected by the
   passphrase you type, as the desktop app does on first use. This import happens only at the
   default vault path: with `HESTIA_APP_VAULT` naming another file, that file must already
   exist, and a missing one is an error, never an import.
4. **Three-key sign-in.** The daemon issues a challenge; the vault's three keys (the person,
   this app, this device) sign one transcript of it; the daemon answers with a session token.
   The token and the keys stay inside the process. If the session expires, the still-unlocked
   vault signs in again by itself, once, and retries.
5. **Sign out** forgets the token and the unlocked vault.

None of that is new code. The app compiles the desktop app's own Rust files by path
(`app/src-tauri/src/{daemon,handshake,identity,identity_vault,operator}.rs`; see
`src/lib.rs`), so a fix there is a fix here. Two small things are duplicated because the
originals are tied to Tauri, and should move to a shared crate: `src/state.rs` (a trimmed copy
of the desktop app's `AppState`) and the order of steps in `session::sign_in`.

## How screens are drawn

The daemon serves `GET /api/screens` (the list) and `GET /api/screens/:id` (one screen as an
ordered list of blocks). The format is in [`docs/SCREEN_DESCRIPTIONS.md`](../docs/SCREEN_DESCRIPTIONS.md).

- The navigation list on the left is the daemon's list.
- The screen is one scrolling list of lines built from the blocks.
- A button either sets a filter (the screen is read again) or performs an action. An action
  is a request to a route the daemon already has, described by the daemon: method, path and
  body. If it needs a typed reason, other inputs or a confirmation, a dialog asks first. A
  required field left empty is refused in the app, before anything is sent.
- After an action the screen is read again; nothing is patched locally. "Someone else already
  did this" (HTTP 409) is reported as that, not as an error.
- The screen is re-read on the interval the daemon names (10 s for most, 60 s for the slow
  ones). Re-reading pauses while a dialog is open.
- Decisions waiting on the operator are shown above every screen, with a button that opens
  the ledger filtered to them.
- A block kind the app does not know is drawn as a visible "cannot draw" notice. If the daemon
  describes screens in a newer format than the app was built for, the app says so.
- The app only sends requests to paths under `/api/` on the daemon it signed in to.

## Which screens the daemon describes today

Every view of the web dashboard: agents (with display names, trust evidence and failures),
hubs, channels, devices (which the dashboard itself marks "not yet implemented"), the
deployment controls, and the govern views: ledger (with the approve / deny decisions and the
reach of a grant), grants, delegations, acts, policy (including custom rules), runtime config
(including editing), vault, gates, discover. The dashboard's member selector is a filter that
follows you across screens.

A test in the daemon reads the dashboard page and fails when a view or a route it uses has no
description, and when a question the dashboard asks before acting is not asked by a
description, so the two cannot drift apart silently. Questions are part of the descriptions
too: "change capacity role from A to B?", or the second question when the daemon refuses to
retire a member that acted recently, are asked by this app in the dashboard's words because
the daemon describes them. `docs/SCREEN_DESCRIPTIONS.md` has the full table and how the
tests work.

## Renderer: why software

Slint can draw with its software renderer, with FemtoVG (OpenGL) or with Skia. This app
compiles in **only the software renderer**, on the winit window backend (X11 and Wayland).

- **Memory.** A GPU renderer loads the OpenGL driver into the process and keeps textures and
  a glyph atlas. On a Jetson that driver alone costs tens of megabytes before the first
  frame. The software renderer draws into one frame buffer the size of the window.
- **What is drawn.** Text, rectangles and lines. Nothing here rotates, blurs or animates, so
  there is nothing for a GPU to speed up. The software renderer also redraws only the part of
  the window that changed.
- **Size and dependencies.** No OpenGL, EGL or Vulkan libraries at build or run time; Skia
  alone would add several megabytes of binary.
- **Trade-off accepted.** Slint documents the software renderer's text shaping as limited to
  Western scripts. The daemon's screens are English and identifiers today. If that changes,
  adding `renderer-femtovg` to `Cargo.toml` is a one-line switch.

Slint publishes no memory figures comparing its renderers, so the above is reasoning, not a
measurement. **The number that matters, resident memory on the target machine next to a
browser tab and next to the Tauri app showing the same screen, has not been measured yet.**

Other choices made for size: one widget style compiled in (`fluent-dark`), no accessibility
or system-tray features, release profile `opt-level = "s"`, fat LTO, one codegen unit,
`panic = "abort"`, stripped. The CI job prints the binary size and the libraries it loads.

## Licence

This crate is AGPL-3.0-or-later, like the rest of Hestia.

Slint is offered under three licences, at the user's choice: GPL-3.0-only, the Slint
Royalty-free Desktop, Mobile and Web Applications License 2.0, or a paid commercial licence
(`GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0`, read
from Slint 1.19.1's `LICENSE.md` and `Cargo.toml` on 2026-12-09).

- **For the AGPL build of Hestia, Slint is used under GPL-3.0-only.** GPLv3 and AGPLv3 are
  written to be combined (section 13 of each): the combined program is distributed with
  complete source, the Slint parts stay under GPLv3 and the Hestia parts under AGPLv3. This
  obliges what Hestia's own licence already obliges: source for the whole program to whoever
  receives the binary. No attribution badge is required under the GPL option.
- **For a build under Hestia's commercial option, the GPL route is not available**, because
  that build is not distributed under a GPL-compatible licence. It would need one of:
  - the Royalty-free licence, which requires attribution (showing the `AboutSlint` widget in
    an About screen reachable from the top level, or the Slint badge on a public web page),
    and which **does not permit use in embedded systems**. Whether a Jetson running this app
    counts as an embedded system under that licence is a question for whoever takes the
    commercial route; or
  - Slint's paid commercial licence.
- The app has an About dialog (on the sign-in view and in the sidebar) that shows the
  `AboutSlint` widget, so the attribution condition is already met either way.

This is a reading of the licence texts, not legal advice.

## How it is tested

Nothing here was built on a developer machine; the `app-slint` workflow is the test bench.

- `cargo test` in this crate: the description-to-lines code and action filling
  (`src/describe.rs`), the reused sign-in modules' own tests, and a sign-in that must stop at
  an incompatible daemon.
- The daemon side (`core/src/server/http/screens.rs`) is tested with the daemon's tests: the
  shape of every screen, that both routes refuse a caller with no session, and one test per
  screen built from real handler output.
- The workflow's `live` job builds the daemon from the same commit and starts it with a
  throwaway home. Then:
  - `tests/live.rs` signs in with the app's own code, reads every described screen, and acts
    through the descriptions: adds and deletes a vault entry (the value never comes back, a
    mistyped confirmation is refused), changes and reverts a policy rule, and approves a
    member's pending scope request with a reason and then revokes the grant. Method, path
    and body always come from the description; the test builds no request by hand.
  - the app itself runs under a virtual display, the passphrase is typed into the sign-in
    view, and the app's log must show that sign-in completed and each described screen was
    read and drawn. A screenshot of each is uploaded.

Not tested: mouse clicks on action buttons in the running window (everything behind the click
is tested, the click itself is not), Wayland, and memory use on a real small machine.
