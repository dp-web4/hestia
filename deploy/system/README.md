# Hestia as a system service

**Status: slices 1 to 3 of #1763: the layout, the unit, the release step and gate entry files out of the member's reach, for Linux with systemd. No machine is cut over by anything here, and nothing here is a cutover recipe to follow yet.** macOS (launchd) is a separate slice.

**Released:** first in v0.4.0-rc.1 (#1763, #1786); [v0.4.0](https://github.com/dp-web4/hestia/releases/tag/v0.4.0) is the first release the installer serves with it. Its known limits are carried in that release's notes: system mode is a partial deploy cycle (see below), and seat projections are readable by every member.

Today the daemon is a user unit in the operator's session and every agent runs as that same user. Agents are moving to their own operating-system accounts (SAGE #834), and a daemon in one user's session cannot serve other accounts or tell its callers apart. This directory is the layout that lets it.

## The layout

One directory, `~/.hestia`, did three jobs. It splits three ways.

| Path | Owner, mode | Holds |
|---|---|---|
| `/var/lib/hestia/` | `hestia`, 0700 | The daemon's `HESTIA_HOME`: vault, passphrase file, the chain, stores, `caller-uids.json`. Satisfies #1751's rule for the uid map unchanged. |
| `/run/hestia/hestia.sock` | directory 0711, socket 0666 | Where callers connect. The caller is told apart by its kernel uid, not by a file mode. |
| `/opt/hestia/` | `root`, 0755 | The **client tree**: what a gate reads. A gate's `HESTIA_HOME` is this directory. |
| `/opt/hestia/shared`, `shared.builds/` | `root` | The engine. An agent account cannot change it. |
| `/opt/hestia/seats/` | `hestia`, group `hestia-members`, 2750, files 0640 | Seat projections, rendered by the daemon. Members only. |
| `/opt/hestia/telemetry/` | group `hestia-members`, 2775, default ACL | Gates append here when the daemon cannot answer. |
| `/opt/hestia/endpoint` | `root`, 0644 | The daemon's address. Static. |
| the operator's `~/.hestia` | the operator | The deploy checkout, its logs and locks, rollback binaries, `post-deploy.d`, `mesh-fire.d`. |

**No gate code changes.** A gate uses its `HESTIA_HOME` for three things: `seats/<member>.env`, `shared/` and `telemetry/`. Naming the client tree as a gate's `HESTIA_HOME` gives it all three. The daemon keeps writing where it always has, because `seats`, `shared`, `shared.builds` and `telemetry` in its own home are links into the client tree.

`endpoint` is the one exception: `serve` deletes that file on shutdown, which would delete a link, so the client tree's copy is a static file.

## The tool

```
hestia-system-layout.sh --from OPERATOR_HOME/.hestia --operator OP            # prints the plan
sudo hestia-system-layout.sh --from OPERATOR_HOME/.hestia --operator OP --apply
hestia-system-layout.sh --from DIR --operator OP --destdir /tmp/x --apply   # stage it, no root
```

- **It copies.** The old home is not changed, so the way back is to keep using it.
- **It refuses to copy a chain from under a running daemon** (`--allow-live-copy` builds the layout now; re-run at cutover for the state).
- **It reports what it leaves behind**, and marks anything it does not recognise as unclassified.
- **It prints the cutover and performs none of it.**
- **`--tombstone` is a cutover step, not part of building the layout.** After a cutover, the copied state left in the old home is a second, frozen authority: a gate whose registration was missed would keep judging from stale projections, and the operator's CLI could open a vault and a chain that are no longer the real ones. Tombstoning renames each moved entry to `<name>.moved-to-system`, so anything still pointed there fails closed. It refuses when the system layout is not built. `--untombstone` reverses it.

`system_layout_test.py` stages the layout from a made-up home, checks the tree, and loads a real shim with the client tree as its `HESTIA_HOME`. It also tombstones the old home and checks that a real shim pointed there refuses.

## The release step (slice 2)

The operator's workflow keeps building and testing as the operator. On a system host, the deploy stops at a verified bundle and one reviewed root step installs it.

```
HESTIA_DEPLOY_TARGET=system hestia-deploy        # builds, stages, prints the manifest digest; installs nothing
sudo hestia-system-install BUNDLE --expect DIGEST            # verifies, prints the plan, changes nothing
sudo hestia-system-install BUNDLE --expect DIGEST --apply    # installs, restarts, checks, or rolls back
HESTIA_DEPLOY_TARGET=system hestia-deploy --hooks-only       # as the operator: verifies the installed engine and gates, registers members under the hooks root
```

In system mode the deploy script sets `HESTIA_HOOKS_ROOT=/opt/hestia/hooks` unless it is already set, and skips the steps that still install user units (agent inventory, member mesh, post-deploy hooks), each logged as `skipped(system mode ...)` rather than silently.

- **`hestia-system-stage.py`** (the operator, no root) collects the built binary, the engine (`plugins/_shared`, by `RUNTIME_MANIFEST.txt`) and each member's gate entry files (`expects.json` `install.files`) into `~/.hestia/system-release/<build>/`, with a `MANIFEST.json` listing every file's sha256 and mode. It prints the manifest's sha256. A staged bundle is never rewritten.
- **`hestia-system-install.py`** (root) is installed once and changes only when the operator installs a new copy:

  ```
  sudo install -o root -g root -m 0755 deploy/system/hestia-system-install.py /usr/local/sbin/hestia-system-install
  ```

  No bundle can change the step that installs it. Each run:

  1. **Installs only the bytes it verified.** Every file copied out of the bundle (gate files, engine, binary) is hashed as it is written into a root-owned staging path, opened without following symlinks, and renamed into place only if it matches the reviewed manifest. The bundle belongs to the operator, so a process at the operator's uid could otherwise swap a file between the check and the copy (review of #1788). A swap is refused with nothing live changed.
  1. **Verifies before changing anything.** The manifest must hash to `--expect`, the digest the operator reviewed. Every listed file must match, nothing unlisted may be present, nothing may be a symlink, group- or world-writable, or owned by anyone but root or the operator who ran sudo. Only `bin/hestia`, `shared.builds/<engine>/<file>` and `hooks/<member>/<file>` are accepted.
  2. **Installs beside the live copy and flips with a rename:**
     - the binary, `/usr/local/bin/hestia`, with the previous one kept as `/opt/hestia/releases/hestia.prev`;
     - the engine, `/opt/hestia/shared -> shared.builds/<engine>.<stamp>`;
     - the gate entry files, `/opt/hestia/hooks -> hooks.builds/<build>.<stamp>`.

     Everything installed is root's and writable by no one else. **Both trees are new on every release; no existing directory is reused** (Nova's re-review of #1788 at `1832226f`). A reused engine directory would need its owner, mode and ancestry proved, and also that no one opened one of its files for writing while it was writable, since a descriptor opened then still writes after a `chmod`. The stock layout copies the operator's engine with `cp -a`, so the first release would inherit exactly that history. Before writing the engine the helper also requires `/opt/hestia/shared.builds` to be the client tree's own real directory, not a link elsewhere, with neither it nor anything above it writable by anyone but root; otherwise it refuses with nothing live changed. The daemon accepts any real directory under `<client>/shared.builds` (`client_engine_root` in `core/src/server/gate_watch.rs`), so the name carries the digest only for the reader.
  3. **Restarts `hestia.service`** and waits for the daemon to answer as the bundle's build. Between the flip and the restart the running old daemon serves with the new engine and gate files for a moment; the restart that follows is what makes the set consistent again.
  4. **Checks guarantee 1:** every gate entry file and every engine file is root's, and no directory above either is writable by anyone else.
  5. **Rolls back on any failure after the first change:** the previous binary and both previous links go back, the service is restarted on them, and the helper waits for the previous build to answer. A failed deploy leaves the previous service running (guarantee 5).
  6. **Writes the daemon's deploy record**, `/var/lib/hestia/current-build.json` (what `HESTIA_CURRENT_BUILD_FILE` names), with the stable gate paths, so the gates screen compares what is installed with what this release installed. A rollback puts the previous record back.
  7. **Records the release** in `/opt/hestia/releases/installed.json` and `history.jsonl`, with the reviewed manifest digest, and keeps the last three builds.
- **Registrations point at the stable name**, `/opt/hestia/hooks/<member>/<file>`, never at a build directory. The registrar no longer resolves `HESTIA_HOOKS_ROOT` through its link, and counts the link, the build directory and the directory the builds sit in when it checks that the account cannot reach them.
- **The member installer verifies, and writes nothing under the root** when `HESTIA_HOOKS_ROOT` is set: the active engine and each gate file under the root must already be this checkout's, or it stops and names the root step.

`system_deploy_test.py` stages a release from this checkout and installs it under `--destdir` with a stand-in daemon. It covers the refusals (a manifest not reviewed, a file changed after review, an unlisted file, a group-writable entry, a symlink), the first install, a second release whose daemon never answers (rolled back), and a gate file made writable during the install (guarantee 1 fails it, and it is rolled back). Nova's re-review of `1832226f` adds the engine store: a normal store installs (control); a 0777 directory at the engine's own name holding exactly its files is not reused; a writable store, a writable directory above it, and a store redirected by a link are each refused with nothing live changed; and the stock layout-to-helper path, where `cp -a` carried the operator's modes, now leaves the store 0755, and the first release still installs a fresh engine even if the copied one is loosened again. The suite passes under umask 0002 as well as 0022 (the stage step used to emit 0775 directories under 0002, which the root step refused).

## What is not solved yet

Each of these has to have an answer before a machine cuts over. They follow from the daemon no longer being the operator's user, not from this layout.

- **The rest of the deploy cycle in system mode.** The binary, engine and gate files are covered by the release step. Still open:
  - **registration runs as the operator.** The registrar edits each harness's settings in the account that runs it. For a member still running as the operator that works; for a member in its own account, its registration is written by that account or by root at cutover (being-accounts S8), not by this cycle;
  - member identity seeds (`<hook dir>/../instance`) are not placed under the root: under it, `../instance` is shared by every member. A member keeps the identity already in its own instance directory, and a fresh account has none until its cutover copies one;
  - the inventory, mesh and post-deploy steps still install user units, so system mode skips them, aloud;
  - the deploy timer cannot run the root step, so on a system host it stages and stops.
  - The member installer's verify-only path has no test of its own yet.
- **Dashboard unwire and rewire** edit a harness config in a user's home. This daemon cannot reach there (`ProtectHome=yes`).
- **Agent inventory** runs in the daemon and reads harness homes. Under this account it sees only what those homes expose.
- **Member-mesh watchers** are user units ordered after the user daemon unit. A user unit cannot order after a system unit.
- **Caller identity does not start at cutover.** The client tree's `endpoint` is the TCP address, and a TCP caller is `asserted` whatever `caller-uids.json` says. Separate accounts give filesystem separation at once; they give caller identity only once each seat's gate connects to `/run/hestia/hestia.sock` (#1773 gap 3). SAGE #877 is the first client that can.
- **Seat projections are readable by every member.** `seats/` is closed to other local accounts, but one member can read another's projection. A projection is operator-authored environment with no secret filter, so nothing here proves it carries none. A per-seat boundary needs the renderer to write per-seat directories.
- **Two secrets are in two places after the copy:** the vault passphrase file and the operator key. Tombstoning removes the old home's passphrase copy from use. The operator key stays in both.
- **The operator's CLI does not look for the tombstone marker.** With `vault.enc` renamed it fails for lack of a vault, which is closed but not explained.
- **The operator key** is copied into the daemon's state and stays in the operator's home, because the operator's tools and the dashboard sign-in read it. The daemon no longer needs it to VERIFY a delegation: it verifies against the law's `operator_access` public keys (#1763 slice 4a). It still needs it to SIGN one, from the dashboard's grant button (`POST` in `http.rs`) or `hestia delegate grant` (which also writes the vault directly, so it cannot run as the operator against a system host at all). Each key verifies only as the delegator id it derives to, so one operator's signature cannot pass a record that names another. Until signing moves to the operator's side (slice 4b), removing `/var/lib/hestia/operator.key` keeps every existing delegation verifying and makes those two grant doors refuse, closed and explained, **but only on a vault without `ai_identity_secret`**. When `operator.key` is absent, the daemon signs and verifies with its own identity key from the vault instead. So on a vault initialised with an AI identity, removing the file leaves the grant doors working and the daemon still holding a signing secret. Slice 4b removes that fallback. Keeping an on-disk key that the law does not list is a transition, not revocation: verification becomes law-only in 4b. Two copies of one secret is no weaker than one user holding both, and it is not where this should end.
- **Telemetry lines** can be altered by any member of `hestia-members`. That is true among same-user seats today; the file is a local artifact, not a witnessed record.
- **Ownership, the default ACL and the unit under systemd are untested here.** They need root. The script prints them as `skip` when staging.

## Order of work

1. This slice: layout, unit, staging tool.
2. **Done:** the release step. See above. The rest of the deploy cycle is listed under what is not solved.
3. Gate entry files out of the agent's reach: `/opt/hestia/hooks/<seat>/`, with registrations pointing there.
   - **Done:** the registrar honours `HESTIA_HOOKS_ROOT`. With it set, a member's hooks render under `<root>/<member>/`, and a line hestia already registered in the account's home is rewritten there, so the move leaves exactly one gate.
   - **A move waits for its target.** A working line in the account's home stays untouched until the file under the root is installed, so no registration ever points at a missing file.
   - **An unprotected root is refused.** If the account that owns the harness config can modify the root, its parent, the member directory or a gate file, nothing is changed. The registrar never creates a directory under the root.
   - **Done in slice 2:** putting the files there (`/opt/hestia/hooks -> hooks.builds/<build>`). No host sets `HESTIA_HOOKS_ROOT` yet.
   - **Not solved by this:** the account can still edit its own registration file and remove the hook. Closing that needs a settings path the harness reads and the account cannot write. Claude Code has one (`/etc/claude-code/managed-settings.json`); for Antigravity it is an open question (#1768).
4. The daemon holds the operator's public key only.
5. Gates connect over the unix socket, per seat, with the uid checked.
6. Cut one machine over, on the operator's word.

## Before any cutover

Five guarantees, from review (Nova, 2026-12-01). The release step meets 1 for the gate entry files it installs, and 5. Guarantee 2 has its mechanism (`--tombstone`). Guarantees 3 and 4 are open.

1. No registered gate points to a missing or agent-writable file.
2. Old-home state cannot silently remain an alternative authority. (`--tombstone` is the mechanism.)
3. Seat configuration cannot expose another seat's secrets.
4. Caller identity comes from the unix socket, never from an asserted TCP caller.
5. A failed deployment leaves the previous working service available.
