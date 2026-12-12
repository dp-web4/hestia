# The Hestia app

The app is a window onto the daemon's own dashboard. It runs no browser and has no governance
screens of its own: every screen after sign-in is the page the daemon serves at `/`, so the app
always matches the daemon it is connected to. (Tracking issue: hestia #1833.)

**Released in v0.4.0** for Linux x86_64 and arm64 (AppImage, deb), macOS Apple Silicon and Intel
(dmg, `.app.tar.gz`; ad-hoc signed, not notarized), Windows x86_64 (per-user installer, not
code-signed) and Android (APK, release-key signed). iOS is compiled on every release run but not
released. Downloads and per-platform install steps: the root
[README, "Installing the desktop app"](../README.md#installing-the-desktop-app).

What the app itself does:

1. **Chooses the daemon.** One address (`http://host:port`), remembered between runs. Default
   `http://127.0.0.1:7711`.
2. **Checks the daemon's version** (`GET /api/version`). A daemon that speaks another API
   generation, or has no version endpoint, is named as an incompatible daemon and is never
   signed in to or shown.
3. **Holds your identity.** A passphrase unlocks an encrypted vault file (Argon2id +
   ChaCha20-Poly1305) holding three keys: yours, this app's and this device's. On first use it
   imports `~/.hestia/operator.key` into a new vault and leaves that file as it was. You can
   also open a vault file from another path.
4. **Signs in.** The Rust side fetches the daemon's challenge, signs it with the three keys and
   receives a session.
5. **Shows the dashboard**, in the same window, and signs it in.

## How the dashboard is signed in

In a browser the dashboard asks for your key file and keeps the key in page storage. Inside the
app it does neither. The app sets a flag (`window.__HESTIA_SHELL__`) before the page's scripts
run; the page sees it and asks the app for a session instead.

The page can ask the app for exactly two things, and neither takes an argument:

| command | what it does |
|---|---|
| `dashboard_session` | returns a session token for the daemon that served the page |
| `dashboard_leave` | signs out (locks the vault) and returns to the app's own screen |

Who may ask is decided twice, and both must agree:

- **Tauri's access control.** A page that is not part of the app can call nothing unless a
  capability names its origin. The app's own page gets five commands
  (`src-tauri/capabilities/default.json`, `src-tauri/permissions/shell.toml`). When you open the
  dashboard, the app adds a capability for that daemon's origin holding only the two commands
  above. Tauri cannot remove a capability again before the app restarts.
- **The app's own check** (`src-tauri/src/shell.rs`). Each of the two commands compares the
  address the window is showing with the daemon address configured at that moment and refuses
  any other. This is what keeps a previously configured daemon out after you change the address.

The window itself only navigates to the app's page and, while the vault is unlocked, to the
configured daemon's origin. Links to anywhere else do nothing.

What this means in practice:

- The keys never leave the Rust side. The dashboard page receives a session token, as it does
  in a browser, and nothing else.
- The token was issued by the daemon that served the page, so that page learns nothing the
  daemon did not already know. A page from any other address gets nothing.
- A hostile page at the daemon's address could make the app sign in again (to that same
  daemon) and could sign you out. It cannot read a key, cannot choose what is signed, cannot ask
  for the passphrase command, and cannot change the daemon address.
- That page *receives* the session, so whoever can change the page can take it. Over plain
  `http` to another machine, that is anyone on the network path. The app therefore signs in
  and hands a session over only when the address is `https` or this machine itself
  (`localhost`, `127.x`, `::1`). For plain `http` to another machine it warns on its own
  screen and goes on only after you tick "I accept this for now", asked again on every start.
- Signing out forgets the session in the app and in the page and locks the vault. The daemon
  has no route to end a session early, so the session itself lasts until it expires there.
- The app refuses to show a dashboard that does not know about this arrangement (an older
  daemon), because that page would ask for the key file inside the app.

Getting back from the dashboard: the **sign out** button at the top right of the dashboard, or
the window menu (**Connection**: *Daemon and sign-in…*, *Reload*, *Sign out*). The menu also
works when the daemon has gone away and the page is an error.

## Not here yet

- **Creating a new identity.** The app can import this machine's operator key or open an
  existing vault. It cannot mint a new one, because a daemon only accepts an identity its law
  already names as an operator: a fresh key could sign in nowhere until some daemon enrolled
  it, and that enrolment step is not designed.
- **A raw chain browser.** The app's old Chain page went with the other pages; the dashboard
  has the governance ledger but no raw chain view.
- **Android** shares the code. The v0.4.0 release built and signed the shell's APK, but no
  pull-request build exists for Android and nobody has signed in from it yet. **macOS** and
  **Windows** are built by the release workflow and not driven by any test.
- Links in the dashboard that open another site (the GitHub link) do nothing in the app.

## Layout

```
src/main.tsx, src/App.tsx   entry; renders the one screen
src/shell/                  the one screen and its tests
src/lib/compat.ts, types.ts shared with the one screen
src-tauri/src/shell.rs      the rules: which page may ask for what
src-tauri/src/commands/     shell.rs (window, bridge, menu), operator.rs (unlock), settings.rs (address)
src-tauri/src/              operator.rs, identity.rs, identity_vault.rs, handshake.rs, daemon.rs
src-tauri/capabilities/, permissions/   who may call which command
```

`src/pages/`, most of `src/components/`, `src/hooks/`, `src/lib/tauri.ts`, `src/lib/scope.ts` and
thirteen files under `src-tauri/src/commands/` belong to the screens the app had before. They
are no longer imported, declared or built, and are due to be deleted.

## Building and testing

```bash
npm ci
npm test                      # the one screen (vitest)
npm run build                 # type-check and bundle the page
npx tauri build --bundles appimage,deb    # needs the web4 repository checked out beside hestia
cd src-tauri && cargo test    # vault, sign-in, bridge rules, access control
```

CI: `ci.yml` runs the tests, including the sign-in and the bridge against a daemon built from
the same commit. `app-linux.yml` builds the x86_64 and arm64 Linux bundles for each pull request
that touches the app, uploads them as artifacts, and then drives the built app in a real window
against a daemon from the same commit (`tools/app_shell_e2e.py`, through WebDriver): connect,
unlock, the dashboard goes live signed in by the app, the dashboard page is refused every app
command except its two, sign out. Its screenshots are uploaded too. `release.yml` builds the
released bundles.
