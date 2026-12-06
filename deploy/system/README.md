# Hestia as a system service

**Status: slice 1 of #1763. The layout, the unit and a staging tool, for Linux with systemd. No machine is cut over by anything here, and nothing here is a cutover recipe to follow yet.** macOS (launchd) is a separate slice.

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

## What is not solved yet

Each of these has to have an answer before a machine cuts over. They follow from the daemon no longer being the operator's user, not from this layout.

- **The deploy.** `deploy/from-main/hestia-deploy.sh` assumes one user-owned home and restarts a user unit. After a cutover it would deploy to the wrong place. Until slice 2, a cut-over machine deploys by hand and its deploy timer is off.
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
2. Deploy in system mode. The operator's workflow keeps building and testing as the operator. One small root helper, run as one reviewed `sudo` step per release, verifies the artifact and its permissions, installs the binary, `shared.builds/` and the gate entry files atomically, restarts the unit, checks health, and rolls back by the same path. A failed deploy leaves the previous service running.
3. Gate entry files out of the agent's reach: `/opt/hestia/hooks/<seat>/`, with registrations pointing there.
   - **Done:** the registrar honours `HESTIA_HOOKS_ROOT`. With it set, a member's hooks render under `<root>/<member>/`, and a line hestia already registered in the account's home is rewritten there, so the move leaves exactly one gate.
   - **A move waits for its target.** A working line in the account's home stays untouched until the file under the root is installed, so no registration ever points at a missing file.
   - **An unprotected root is refused.** If the account that owns the harness config can modify the root, its parent, the member directory or a gate file, nothing is changed. The registrar never creates a directory under the root.
   - **Not done:** putting the files there. The root-run install does that, and it is part of slice 2. No host sets `HESTIA_HOOKS_ROOT` yet.
   - **Not solved by this:** the account can still edit its own registration file and remove the hook. Closing that needs a settings path the harness reads and the account cannot write. Claude Code has one (`/etc/claude-code/managed-settings.json`); for Antigravity it is an open question (#1768).
4. The daemon holds the operator's public key only.
5. Gates connect over the unix socket, per seat, with the uid checked.
6. Cut one machine over, on the operator's word.

## Before any cutover

Five guarantees, from review (Nova, 2026-12-01). None is met by this slice alone.

1. No registered gate points to a missing or agent-writable file.
2. Old-home state cannot silently remain an alternative authority. (`--tombstone` is the mechanism.)
3. Seat configuration cannot expose another seat's secrets.
4. Caller identity comes from the unix socket, never from an asserted TCP caller.
5. A failed deployment leaves the previous working service available.
