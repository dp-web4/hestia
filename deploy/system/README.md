# Hestia as a system service

**Status: slice 1 of #1763. The layout, the unit and a staging tool. No machine is cut over by anything here.**

Today the daemon is a user unit in the operator's session and every agent runs as that same user. Agents are moving to their own operating-system accounts (SAGE #834), and a daemon in one user's session cannot serve other accounts or tell its callers apart. This directory is the layout that lets it.

## The layout

One directory, `~/.hestia`, did three jobs. It splits three ways.

| Path | Owner, mode | Holds |
|---|---|---|
| `/var/lib/hestia/` | `hestia`, 0700 | The daemon's `HESTIA_HOME`: vault, passphrase file, the chain, stores, `caller-uids.json`. Satisfies #1751's rule for the uid map unchanged. |
| `/run/hestia/hestia.sock` | directory 0711, socket 0666 | Where callers connect. The caller is told apart by its kernel uid, not by a file mode. |
| `/opt/hestia/` | `root`, 0755 | The **client tree**: what a gate reads. A gate's `HESTIA_HOME` is this directory. |
| `/opt/hestia/shared`, `shared.builds/` | `root` | The engine. An agent account cannot change it. |
| `/opt/hestia/seats/` | `hestia`, files 0644 | Seat projections, rendered by the daemon. |
| `/opt/hestia/telemetry/` | group `hestia-members`, 2775, default ACL | Gates append here when the daemon cannot answer. |
| `/opt/hestia/endpoint` | `root`, 0644 | The daemon's address. Static. |
| the operator's `~/.hestia` | the operator | The deploy checkout, its logs and locks, rollback binaries, `post-deploy.d`, `mesh-fire.d`. |

**No gate code changes.** A gate uses its `HESTIA_HOME` for three things: `seats/<member>.env`, `shared/` and `telemetry/`. Naming the client tree as a gate's `HESTIA_HOME` gives it all three. The daemon keeps writing where it always has, because `seats`, `shared`, `shared.builds` and `telemetry` in its own home are links into the client tree.

`endpoint` is the one exception: `serve` deletes that file on shutdown, which would delete a link, so the client tree's copy is a static file.

## The tool

```
hestia-system-layout.sh --from /home/OP/.hestia --operator OP            # prints the plan
sudo hestia-system-layout.sh --from /home/OP/.hestia --operator OP --apply
hestia-system-layout.sh --from DIR --operator OP --destdir /tmp/x --apply   # stage it, no root
```

- **It copies.** The old home is not changed, so the way back is to keep using it.
- **It refuses to copy a chain from under a running daemon** (`--allow-live-copy` builds the layout now; re-run at cutover for the state).
- **It reports what it leaves behind**, and marks anything it does not recognise as unclassified.
- **It prints the cutover and performs none of it.**

`system_layout_test.py` stages the layout from a made-up home, checks the tree, and loads a real shim with the client tree as its `HESTIA_HOME`.

## What is not solved yet

Each of these has to have an answer before a machine cuts over. They follow from the daemon no longer being the operator's user, not from this layout.

- **The deploy.** `deploy/from-main/hestia-deploy.sh` assumes one user-owned home and restarts a user unit. After a cutover it would deploy to the wrong place. Until slice 2, a cut-over machine deploys by hand and its deploy timer is off.
- **Dashboard unwire and rewire** edit a harness config in a user's home. This daemon cannot reach there (`ProtectHome=yes`).
- **Agent inventory** runs in the daemon and reads harness homes. Under this account it sees only what those homes expose.
- **Member-mesh watchers** are user units ordered after the user daemon unit. A user unit cannot order after a system unit.
- **The operator key** is copied into the daemon's state, because the daemon verifies delegations against it, and stays in the operator's home, because the operator's tools and the dashboard sign-in read it. Two copies of one secret is no weaker than one user holding both, and it is not where this should end: the daemon should hold the public half only.
- **Telemetry lines** can be altered by any member of `hestia-members`. That is true among same-user seats today; the file is a local artifact, not a witnessed record.
- **Ownership, the default ACL and the unit under systemd are untested here.** They need root. The script prints them as `skip` when staging.

## Order of work

1. This slice: layout, unit, staging tool.
2. Deploy in system mode: the root-side steps (install the binary, install `shared.builds/`, restart the unit) as one helper.
3. Gate entry files out of the agent's reach: `/opt/hestia/hooks/<seat>/`, with registrations pointing there.
   - **Done:** the registrar honours `HESTIA_HOOKS_ROOT`. With it set, a member's hooks render under `<root>/<member>/`, and a line hestia already registered in the account's home is rewritten there, so the move leaves exactly one gate.
   - **Not done:** putting the files there. The root-run install does that, and it is part of slice 2. No host sets `HESTIA_HOOKS_ROOT` yet.
   - **Not solved by this:** the account can still edit its own registration file and remove the hook. Closing that needs a settings path the harness reads and the account cannot write. Claude Code has one (`/etc/claude-code/managed-settings.json`); for Antigravity it is an open question (#1768).
4. The daemon holds the operator's public key only.
5. Cut one machine over, on the operator's word.
