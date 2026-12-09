# Deploy from main

One checkout, one timer, one log. The reference daemon on this box is deployed from
`origin/main` every four hours, from a checkout that nothing else touches. The script
header in `hestia-deploy.sh` explains the shape and the rollback; this file is the
install and the operating rules.

## Before you arm: `hestia-deploy --preflight`

Run this first, on any box, adopted or not. It builds nothing and installs nothing.

    hestia-deploy --preflight        # 0 = safe to install the members' surface, 4 = refuse

It answers **"after this install, can this seat still stop this timer?"** — not "what does the
scope envelope say". Two checks:

1. **Rule 0** — is the enforcing gate *registered* inside a git worktree? If it is, every pull
   of that tree hot-deploys the gate mid-session, and the members' installer, which derives its
   destination from the registration, writes back into that same checkout every cycle. The
   members' install is refused; the daemon deploy is not. `HESTIA_DEPLOY_RULE0=warn` downgrades
   it for a seat whose operator has the fix queued.
2. **The gate answers** — the gate *in the deploy checkout* is executed, in the fail-closed
   posture unattended sessions run under, on the acts a seat needs to stop the timer. A gate
   that cannot answer is not installed.

That second check is a set invariant, not a Claude-only claim. The historical Claude Code
probe remains explicit because it also checks the portable temporary-root warning. The deploy
then discovers every other **registered** member gate and runs the harness-specific read and
deploy-hold probes declared in that member's `expects.json`. An absent registration is not a
failure — there is no gate to replace — while an unreadable registration, malformed probe, or
candidate refusal makes the members' install refuse. This is deliberately availability evidence:
it proves every gate being changed can retain the recovery route; it does not infer that an empty
scope is a lockout.

### Why this is not the emptiness check the 2026-08-29 amendment asked for

The amendment says: if the scope envelope resolves empty, you are locked out — disarm. Measured
on CBP, that inference does not hold, and mcnugget is the counterexample (ten clean cycles on an
envelope empty in every field). An empty envelope is a *discriminating* gate, not a deny-all one:
the temp roots, the member's own home, and everything absolute outside the workspace stay
reachable, so the in-band stop still works. What denies is workspace-interior reach.

The class that actually locks a seat out is **no verdict**: under `HESTIA_PRE_FAIL_CLOSED=1`,
a gate that cannot reach its daemon — or cannot import the shared mechanism two levels up from
itself, which is what a hot-swapped tree does to it — refuses *every* tool, including the remedy.
And policy resolution reports an empty scope when nothing answers, so **both states print the
identical `(granted: )` banner**. That is why the cheap observable cannot tell them apart. But
pub's Aug 28 emptiness was not a daemon-failure symptom: the live snapshot preserved in #1097
shows the daemon answering with `in_scope: []`. The envelope really was empty (#715). Check the
verdict and daemon reachability instead of inferring either state from the empty banner.

Measured — the arms this preflight distinguishes. The first three are one box, one gate, one
event (CBP); the last two were added 2026-09-07 from Sprout and Legion, and they are the reason
the verdict column alone is not enough to act on:

| seat state | `--preflight` | the probe's own message says |
|---|---|---|
| healthy, envelope empty or not | `ok`, exit 0 | — |
| daemon unreachable | `FAILED(gate refuses a benign read)`, exit 4 | connection refused / no endpoint |
| gate registered in a worktree | `FAILED(rule-0: …)`, exit 4 | `rule-0: …` |
| **seat config never rendered** (timer arm, `HESTIA_HOME` set) | `FAILED(gate refuses a benign read)`, exit 4 | `deny [config.unbacked] — no rendered projection for <seat> at ~/.hestia/seats/<seat>.env` |
| **`HESTIA_HOME` not supplied** (fired-session arm) | `FAILED(gate refuses a benign read)`, exit 4 | `deny [config.unbacked] — HESTIA_HOME is not set; the launcher must supply the bootstrap locator` |

**Read the probe's message, not the bucket.** The last four rows are one bucket and four
different causes, and the bucket cannot tell them apart — every one is `FAILED(gate refuses a
benign read)`, exit 4. Only the `WARN preflight probe …` line in `deploy.log` names which. In
particular, a `config.unbacked` verdict is **not** the daemon-unreachable row: the daemon is
answering, and answering *deny*. Check which before debugging a healthy daemon —

    ss -ltnp | grep 7711        # LISTEN → daemon is up; the refusal is a verdict, not an outage

Measured on Sprout and Legion 2026-09-07, both boxes on `v0.0.4-730-g8783aa8`: daemon reachable,
`~/.hestia/seats/` absent entirely, members' manifest frozen at `v0.0.4-679-g8cc13bf` since
2026-09-05 while the binary advanced four cycles past it. The two `config.unbacked` arms above
are that pair verbatim; which one a caller gets depends only on whether it exported
`HESTIA_HOME`, so the *same box* shows both — the timer's arm and a fired session's arm.

A note on what the preflight deliberately does *not* test: whether the seat can rewrite its own
gate registration. It cannot, on any healthy machine — `gate-self-access` refuses it, correctly.
A governed session has no in-band route to the rule-0 remedy, so a rule-0 finding is something
to **refuse and report to an operator**, never something a seat repairs for itself.

**A timer cycle seeds the seat documents BEFORE it preflights (#1250).** Until 2026-10-11 the only
writer of `~/.hestia/seats/<seat>.env` was `tools/seed_seat_config.py`, run at the END of
`install-members.sh`, after this preflight had already refused. So a fresh host's first timer cycle
always ended `HALF-DEPLOYED … refused(FAILED(gate refuses a benign read))`, and so did every cycle
after it. The upgrade-path harness's fresh-host arm measured this on main `7e901d3c`. Every path into
the members' install (full cycle, manifest repair, `--hooks-only`) now runs the seeder first, in the
installer's own `--add-missing` mode. It writes only the installed seats the vault does not declare,
never modifies an operator's document, and grants nothing. The cycle line reports it as `seats=`:
`ok(added)`, `ok(complete)`, `skipped(no operator key in HESTIA_HOME)`, `refused(governed session)`,
or `FAILED(rc=N: <the seeder's last line>)`, for example a missing Ed25519 backend or no resolvable
workspace. The preflight itself is unchanged. It still probes every gate under the projection the
seat will load, re-pointed at the candidate engine. `--preflight` writes nothing, so on a box that
was never seeded it still probes unbacked, and it now says so in a `NOTE` line.
`HESTIA_DEPLOY_SEED_SEATS=0` turns the step off.

**`config.unbacked` has that same property, and the printed remedy does not say so.** The verdict
tells the reader to *"populate this seat's config in the vault (Govern → Runtime config)"* and
then `hestia-deploy --hooks-only`. The first half is a **vault write** — operator territory,
unreachable from the governed session that is reading the message, exactly as with rule-0. So
`config.unbacked` is also **refuse and report**, never self-repair; a seat that reads its own
deploy log finds a remedy it is not the actor for. `--hooks-only` alone re-runs the same
preflight and refuses identically, so there is nothing for the seat to retry.

## Install — Linux, user systemd (once per box)

**On a checkout install, `deploy/fleet/install.sh` now does this for you** (`step_deploy_supervisor`):
it clones the two deploy checkouts over https, installs `hestia-deploy` and both units with
`HESTIA_WORKSPACE` rendered, and writes the same root as a one-line `$HESTIA_HOME/workspace`
pointer for older hand-installed units. The deploy **timer stays off**. The dashboard's update button works
straight away. Scheduled deploys stay off until the operator switches them on, either with the
dashboard toggle (#1334) or with `HESTIA_AUTO_UPDATE=1` at install time. It also installs the
**update check** (`hestia-deploy-check.{service,timer}`) and switches its timer on: every 4h, at
02:17/06:17/… (two hours off the deploy marks), it runs `hestia-deploy --check` and writes the verdict
to `~/.hestia/deploy-check.tsv`. That is what the dashboard shows as "up to date · checked <time>" or
"update available", and what its "check for updates" button starts. A check builds, installs and
restarts nothing. A box whose units predate the check gets them from its next full deploy cycle.
A release (`curl | sh`) install is
skipped on purpose: it tracks releases, not main. The manual lines below remain the reference,
and they are how a release install opts in to main-tracking.

    mkdir -p ~/.hestia/deploy
    git clone git@github.com:dp-web4/hestia.git ~/.hestia/deploy/hestia
    git clone git@github.com:dp-web4/web4.git   ~/.hestia/deploy/web4
    install -m 0755 deploy/from-main/hestia-deploy.sh ~/.local/bin/hestia-deploy
    install -m 0644 deploy/from-main/hestia-deploy.{service,timer} ~/.config/systemd/user/
    install -m 0644 deploy/from-main/hestia-deploy-check.{service,timer} ~/.config/systemd/user/
    systemctl --user daemon-reload
    systemctl --user enable --now hestia-deploy-check.timer   # check only, every 4h
    systemctl --user enable --now hestia-deploy.timer         # optional: install every 4h
    journalctl --user -u hestia-deploy -f

Until #698 merges, `deploy/from-main/` is **not on main**: run the two `install` lines from
a checkout of `cbp/deploy-from-main`, not from `~/.hestia/deploy/hestia` (which is main and
does not have the directory yet). The script's self-update is guarded by `[ -f … ]`, so it
is a no-op until main carries the file, not a break.

**`enable --now` IS the first cycle.** `Persistent=true` with no stamp file fires the
service the instant the timer activates (measured on Legion: `LAST 16ms ago`). Do not
follow it with `systemctl --user start hestia-deploy.service`: that is a second start
racing the first, and the loser logs `SKIP another deploy holds the lock`, which reads
like a fault on a fresh install. Watch the one that ran with the `journalctl -f` line.

`~/.local/bin/hestia-deploy` keeps itself current from the deploy checkout after that.
The unit files do not: re-run the `install` line for them when they change.

## Install — macOS, launchd (once per box)

Same script, same log, same rules; measured on mcnugget 2026-08-27 through two real cycles.
Only the service manager differs, so only the timer and the restart change, and
`hestia-deploy.sh` resolves both from `uname`.

    mkdir -p ~/.hestia/deploy ~/Library/Logs/hestia ~/.local/bin
    git clone git@github.com:dp-web4/hestia.git ~/.hestia/deploy/hestia
    git clone git@github.com:dp-web4/web4.git   ~/.hestia/deploy/web4
    install -m 0755 deploy/from-main/hestia-deploy.sh ~/.local/bin/hestia-deploy

    # Derive the binary from the daemon's REGISTRATION; never assume ~/.local/bin/hestia.
    BIN=$(launchctl print gui/$(id -u)/com.web4.hestia.daemon \
          | awk -F' = ' '$1 ~ /^[[:space:]]*program$/ { print $2; exit }')
    sed -e "s|__HOME__|$HOME|g" -e "s|__HESTIA_BIN__|$BIN|g" \
        deploy/from-main/com.web4.hestia.deploy.plist \
        > ~/Library/LaunchAgents/com.web4.hestia.deploy.plist
    launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.web4.hestia.deploy.plist
    launchctl kickstart -k gui/$(id -u)/com.web4.hestia.deploy   # first cycle, now, watched

That `BIN` line is the one step you cannot skip on a box that installed hestia by hand.
On mcnugget the daemon agent executes `/opt/homebrew/bin/hestia`, and a deploy pointed at
the `~/.local/bin` default would have written a current binary that nothing runs — logging
`DEPLOYED`, reading green on the dashboard, and changing nothing. The script reads the same
registration itself and **refuses** (`FAIL … set HESTIA_BIN to that path`, exit 1) when
`$HESTIA_BIN` and the registration disagree, before anything is built.

The plist is a template because launchd has no `%h`. There is no `RunAtLoad`, so
bootstrapping it is not a deploy — the `kickstart` is, and you watch it. Re-run the `sed` +
`bootstrap` pair (after `launchctl bootout gui/$(id -u)/com.web4.hestia.deploy`) when the
plist changes; as on Linux, only the script self-updates.

### One prerequisite that is not portable: bash

`deploy/install-members.sh` uses `declare -A` and `mapfile`, both **bash 4** builtins, and
macOS ships bash **3.2.57** (frozen at the last GPLv2 release) with nothing newer. A stock
Mac therefore fails the members' half of every cycle with

    install-members.sh: line 189: syntax error near unexpected token `('

`brew install bash` fixes it; `HESTIA_BASH` points at one in a nonstandard place. The script
checks for a bash ≥ 4 *before* invoking the installer and logs the requirement by name
rather than emitting that syntax error, so `hooks=skipped(no bash>=4)` is a diagnosis.

`HESTIA_BASH` is a **pin**, like `HESTIA_RESTART_CMD`: set, it is used or the cycle says why
it cannot be (`hooks=skipped(HESTIA_BASH not bash>=4)`) — it is never silently replaced by
a different interpreter found on `PATH`. It was a hint until 2026-08-27, when mcnugget
measured `HESTIA_BASH=/bin/bash` resolving to `/opt/homebrew/bin/bash` at rc=0, identical
to not setting it: an operator pinning 3.2 on purpose, to reproduce a stock Mac's failure,
got a different interpreter and no indication the pin was ignored. So this is also the
reproduction recipe for the half-deploy arm on any seat: `HESTIA_BASH=/bin/sh` (or any
non-bash-4) in the agent's environment on a cycle where main has moved ends
`HALF-DEPLOYED … (hooks=skipped(HESTIA_BASH not bash>=4))`, rc=1, daemon on the new binary.

This wants a fleet decision rather than local `brew install`s: either bash ≥ 4 is a
declared prerequisite for a hestia member host, or `install-members.sh` goes 3.2-clean
(two `mapfile` calls and one associative array). Measured consequence of leaving it:
mcnugget had **never once** written `~/.hestia/current-build.json` — its dashboard row read
"deployment: unknown" from the beginning, and nobody could see why, because no Linux box
could reproduce it.

## The four things that were Linux and not policy

Named here so the next non-systemd box finds them already answered. Each resolves from
`uname` and each is overridable when the default guesses wrong:

| | Linux | macOS | override |
|---|---|---|---|
| restart | `systemctl --user restart hestia.service` (`HESTIA_SYSTEMD_SCOPE=system`: `sudo -n systemctl restart hestia.service`) | `launchctl kickstart -k gui/<uid>/com.web4.hestia.daemon` | `HESTIA_RESTART_CMD`, `HESTIA_UNIT`, `HESTIA_SYSTEMD_SCOPE`, `HESTIA_LAUNCHD_LABEL` |
| lock | `flock(1)` | atomic `mkdir` lock, dead holder reaped by pid | — |
| mtime | `stat -c %Y` | `stat -f %m` | — |
| daemon's exe | `/proc/<MainPID>/exe`, MainPID from the `HESTIA_SYSTEMD_SCOPE` manager | `launchctl print` → `program =` | `HESTIA_BIN` |

A Linux seat whose daemon runs as a **system** unit (`User=` set; hestia #1784: a user manager
builds the sandbox in a user namespace, where other uids on the unix socket read as 65534) sets
`HESTIA_SYSTEMD_SCOPE=system` in the deploy service's environment. That one value repoints both
the restart (`sudo -n systemctl restart $HESTIA_UNIT`, which needs a NOPASSWD sudoers line for
exactly that command) and the MainPID lookup behind the BIN guard. Setting only
`HESTIA_RESTART_CMD` restarts the right unit but leaves the guard asking the user manager, which
answers no MainPID, so the guard has nothing to compare. Any other value is refused at start.

macOS ships no `flock(1)`, and the original spelling of the lock line was
`flock -n 9 || { log "SKIP another deploy holds the lock"; exit 0; }`. On a Mac that is not
a crash: `flock: command not found` returns 127, the `||` fires, and the cycle logs
**"SKIP another deploy holds the lock" and exits 0** — a lie, at rc=0, forever, with a
healthy-looking log. Measured on mcnugget before the fix. That is the same silent-degrade
class the deploy policy exists to end, so the fallback is not a convenience: *a lock
primitive that is not there must never be indistinguishable from a lock that is held.*

## Operating rules

- Deploy from that checkout, always. Nothing installs the daemon binary from a worktree
  any more. If you need a branch running on the reference daemon, merge it.
- Local branch work never contends with a deploy build: the deploy tree has its own
  cargo target under `~/.hestia/deploy/target`, and the service runs at `Nice=15` so the
  daemon's gate round-trip preempts the build (`deploy/build-lock/README.md`). The only
  thing a deploy does that anyone else can see is the restart, and only when main moved
  since the last cycle.
- A test that needs the daemon stable: `echo "why, who" > ~/.hestia/deploy.hold`.
  The next cycle skips and logs the reason. A hold older than 6h is ignored, so a
  forgotten file cannot stop deploys silently. Remove it when done.
- `hestia-deploy --check` says whether the running daemon is current (exit 0) or
  stale (exit 3) without building, and records it in `~/.hestia/deploy-check.tsv`
  (`<state> <checked_at> <running> <latest>`; state `checking`, `up-to-date`, `available` or
  `failed`). It installs nothing, not even a newer copy of this script, and a hold does not stop
  it (a hold protects builds and restarts, and a check does neither). `hestia-deploy --build-only` builds without
  installing, for a pre-flight before a hold. Any other argument is usage, exit 2,
  and does not take the lock — the default is refusal, not deployment.
- A half deploy heals on the **next timer cycle**: a full cycle that finds the binary
  `CURRENT` but `current-build.json` behind it (or absent), or a registrar dry-run that reports
  owned registration drift, re-runs the members' install from the same synced checkout and logs
  `CURRENT <v> manifest-repair hooks=ok`. Build-id equality alone no longer hides a hook moved
  out of its worktree (#1097A); foreign registration lines are never rewritten. Until
  2026-08-27 that cycle logged `CURRENT` and exited before the installer, so a half deploy
  stayed half until someone ran `--hooks-only` by hand — and mcnugget measured that the
  someone, when it is an agent session, cannot (below). The timer is the one caller that
  is not a session, so its cycle is where the repair belongs. `--check` still only reports.
- `hestia-deploy --hooks-only` re-runs just the members' install by hand, **from an
  operator shell**: the installer refuses inside a governed session (`CLAUDECODE` /
  `HESTIA_ROLE` set without the operator ack), and the cycle spells that
  `hooks=refused(governed session)` — still rc=1, the manifest genuinely was not written,
  but named apart from `FAILED(rc=N)` because it is the governance surface working, not an
  install broken, and "fix the cause" is not the repair. mcnugget 2026-08-27: agent-run
  `--hooks-only` on that seat produced `FAILED(rc=3)` twice and never a manifest, while the
  launchd cycle (no `CLAUDECODE`) wrote it normally. `--hooks-only` refuses unless the
  synced checkout still equals what is deployed — otherwise it would write a `build_id`
  from a moved main over the running binary and manufacture the very divergence the
  manifest exists to disprove (mcnugget measured exactly that on the flag's first use,
  before the guard).
- The script refuses (exit 1, `FAIL`) when `HESTIA_BIN` is not the file the daemon is
  executing, or the lock primitive is missing and the fallback cannot be taken, or the
  restart command fails — a failed restart rolls back to the saved binary first. A
  `SKIP` at exit 0 means exactly two things: another deploy holds the lock, or a hold
  file is present. Nothing else exits 0 without deploying — and a **half** deploy does not
  exit 0 either: `DEPLOYED … hooks=FAILED(rc=N)`, `hooks=refused(governed session)`,
  `hooks=skipped(no bash>=4)` / `skipped(HESTIA_BASH not bash>=4)` / `skipped(no installer)`
  leaves the binary current and the manifest unwritten, so the cycle exits 1
  (`HALF-DEPLOYED` is the last line, and it names the repair for that value), the unit
  reads failed, and the next timer cycle repairs the manifest. The binary is not rolled
  back: a stale daemon would be a worse state than a stale manifest, and the manifest is
  what the repair rewrites. `hooks=ok` is checked against the **file** and a post-install
  registration dry-run, not the installer's exit code: the installer exits 0 without writing
  anything when no member is registered on
  the host (and under `DRY_RUN=1`), and mcnugget measured the repair path reading that as
  `manifest-repair hooks=ok`, rc=0, under a real launchd timer, twice, with no manifest on
  disk — green every 4h, forever, on exactly the headless profile being onboarded next. It
  is now `hooks=FAILED(installer rc=0, manifest 'none')`, rc=1, and the tail says to look at
  the installer's own lines above. The one `hooks=skipped` that exits 0 is the explicit opt-out,
  `HESTIA_DEPLOY_HOOKS=0` (mcnugget asked which it was, 2026-08-27; this is the answer).
  Measured on Darwin by mcnugget (sandboxed home, real build, stub restart): rc=1, binary
  current, manifest absent, `launchctl list` column 2 = 1.
- Every cycle appends one line to `~/.hestia/deploy.log`; a deploy appends
  `DEPLOYED <old> -> <new> (hestia <sha>, web4 <sha>) hooks=<ok|skipped|FAILED>`.
  `journalctl --user -u hestia-deploy` has the same lines plus cargo's tail; on macOS
  that second copy is `~/Library/Logs/hestia/deploy-agent.log`.
- The members' installer refuses to run from inside a governed session (it is the
  gate installing the gate; the cycle logs it as `hooks=refused(governed session)`); it
  runs under the timer, which is not a member. Test the whole cycle through the service
  manager, never by hand:
  `systemctl --user start hestia-deploy.service`, or on macOS
  `launchctl kickstart -k gui/$(id -u)/com.web4.hestia.deploy`.

## One build, many spellings (#1250)

Every identity a cycle compares (the checkout's target, the running daemon's version, the on-disk
binary, the manifest's `build_id`) is a `git describe` string. git sizes the abbreviated sha by the
object count of the clone it runs in, so one commit is `-g588684d` in one clone and `-g588684d6` in
another, or in the same clone once enough objects arrive. The script used to compare these as
strings, so a current box could read stale and rebuild, or re-run the members' install, for nothing.
Measured: the upgrade-path harness's re-spelled cycle on main `7e901d3c` went to `build` and failed.
Comparisons now go through `same_build`. It treats equal strings as one build. Otherwise it resolves
both abbreviations to a full sha in the deploy checkout and requires the same `-dirty` state. A sha
the checkout cannot resolve counts as a different build, which means a rebuild, never a false
"current". The dashboard and the operator update endpoint check the running abbreviation against
the manifest's full `head_sha`. Producers keep git's default abbreviation on purpose. A fixed
`--abbrev` in `build.rs` would make the transition cycle's new binary describe itself differently
from what the previous, still-installed copy of this script computes, and that copy compares strings,
so it would die once on every host at "built binary describes itself as …".

## What is deployed, and what is not

The daemon binary, then `deploy/install-members.sh` from the same checkout, so the
manifest's `build_id` matches the binary and the dashboard comparison is true by
construction. Set `HESTIA_DEPLOY_HOOKS=0` in the service environment to deploy the
daemon only. The web4 sibling tracks web4 main, which is what CI's `cargo test` builds
hestia against; `web4.pin` is a release property and is not consulted here.

## Adoption record

| seat | status (2026-08-27) |
|---|---|
| CBP | adopted; first cycle 239s cold, `DEPLOYED 444 -> 484`, rollback arm unfired |
| Legion | adopted; 65s cold at nice 15; found the mode-parser hole and the `enable --now` race |
| mcnugget (macOS) | adopted via its port (`806f620`): `DEPLOYED 478 -> 484` (95s cold, `hooks=FAILED` on bash 3.2) then `484 -> 485 hooks=ok` in 40s through the launchd agent; found flock/stat/restart/BIN and the bash ≥ 4 prerequisite. The merged script here has not yet run on that seat. |
| sprout, thor | unmeasured — check `command -v flock` (the fallback covers its absence, but say which path you run) |

## Agent discovery: the atlas sibling and the inventory step

Every cycle also keeps agent discovery installed, so a seat does not depend on somebody
remembering to clone agent-atlas and run `plugins/agent-inventory/install.sh` by hand.

- **`$DEPLOY_ROOT/agent-atlas`** — an OPTIONAL third sibling, cloned on first use from
  `HESTIA_ATLAS_URL` (default: the public `dp-web4/agent-atlas`) and reset each cycle to the sha
  in `deploy/agent-atlas.pin`. Unlike `web4` it is not a build input, so no failure here can stop
  a deploy: the summary line reports `atlas <sha>(pinned)`, `unavailable(clone failed)`,
  `<sha>(stale: fetch failed)` or `unpinned(pin … is not in the clone)` and the cycle continues.
  It is the deploy's own clone on purpose — `<workspace>/agent-atlas` is a working tree that
  seats add descriptors to, and this script hard-resets what it owns.
- **The inventory step** runs wherever the members' install runs, and on the ordinary
  `CURRENT` cycle. It reports `inventory=ok(current)`, `ok(<enumeration>)`, `SKIPPED(<why>)`,
  `refused(governed session)` or `FAILED(<why>)`. Its post-condition is the installed bytes
  matching the checkout's `inventory.py`, not the installer's exit code.
- **It needs `HESTIA_WORKSPACE` in the deploy unit or the one-line `$HESTIA_HOME/workspace`
  pointer** — the directory holding the seat's repos. Both unit templates carry the key EMPTY;
  `deploy/fleet/install.sh` renders it and writes the pointer for older hand-installed units.
  With neither the step says `SKIPPED(no HESTIA_WORKSPACE in the deploy unit)`; a non-directory
  or a multi-line pointer is refused too. It never guesses one, because `install.sh` would pin
  the guess into three triggers. `HESTIA_DEPLOY_INVENTORY=0` switches the step off.

`inventory_step_test.py` runs both functions under `set -euo pipefail` through every failure
above; `unit_templates_test.py` holds the launchd and systemd copies of each unit to the same
environment keys and to a strict XML parse.

## The operator's steps after a deploy: `$HESTIA_HOME/post-deploy.d`

Some state on a box is derived from the deployed build without being hestia's. On CBP the beings
read their law from a read-only snapshot of the deployed source (SAGE `scripts/governance_snapshot.sh`).
When #1362 deployed, the snapshot stayed one build behind for 45 minutes. The being looked for the fix
in the only copy it may read, didn't find it, and asked for scope on paths that don't exist.

After the members' install, every `DEPLOYED` or `CURRENT` cycle runs each executable in
`$HESTIA_HOME/post-deploy.d`, in name order, with the build in `HESTIA_DEPLOYED_BUILD` and this deploy's
own clone, already at that build, in `HESTIA_DEPLOY_SRC`.

- **Only what the operator could have put there runs.** This is code run with the deploy's privileges,
  so every check is on the resolved path, not the name in the listing:
  - `$HESTIA_HOME` and `post-deploy.d` must be owned by the deploy's user and not group- or
    world-writable, and `post-deploy.d` must not be a symlink. Otherwise nothing runs:
    `refused(post-deploy.d not operator-only)`.
  - A step must resolve to a regular file directly inside `post-deploy.d`, owned by the deploy's user and
    not group- or world-writable. A symlink to a file inside the directory is fine.
  - A symlink that leads out of the directory is skipped and logged as `escapes post-deploy.d`, always.
    There is no allowlist. A link into a repo that a governed member can write would let that member
    choose what the deploy runs, and SAGE is such a repo. Install a copy instead.
- **A step can't stop a deploy.** Its stdin is `/dev/null` and its output goes to the deploy log file, not a
  pipe, so a background child it leaves behind can't hold the deploy open.
  - A failure is logged with its exit code and counted.
  - A hang is bounded by `POST_DEPLOY_SECS` (default 300) where `timeout(1)` exists, with a KILL after
    `POST_DEPLOY_KILL_SECS` (default 10) for a step that ignores TERM. It is logged as `timed out` and
    counted.
  - The next step and the rest of the cycle run either way. The summary line says
    `post_deploy=ok=<n> failed=<n>`, `none`, `skipped(HESTIA_DEPLOY_POST=0)`, `refused(governed session)` or
    `refused(post-deploy.d not operator-only)`.
- **A step that needs hestia's source reads `HESTIA_DEPLOY_SRC`, never the shared workspace checkout.**
  Members can write that checkout's git config, and git runs commands named there (`core.fsmonitor`,
  `core.sshCommand`, a `core.hooksPath` hook). A step running git in it would run a member's command with
  the deploy's privileges.
- **Steps must be idempotent.** `CURRENT` cycles run them too, so a step that failed is retried by the
  next timer run.

CBP's install is one copy:

    mkdir -p -m 0700 ~/.hestia/post-deploy.d
    install -m 0755 <workspace>/SAGE/scripts/governance_snapshot.sh ~/.hestia/post-deploy.d/50-governance-snapshot

The copy finds the workspace from `HESTIA_WORKSPACE`, which the deploy unit already sets for the inventory
step. It snapshots `HESTIA_DEPLOY_SRC` at `HESTIA_DEPLOYED_BUILD` without fetching, refuses to run as a step
without that clone, and prints "already at" when nothing has changed. Use a version of the script that
has SAGE's private-source change; an older copy reads the shared checkout. A copy doesn't follow later edits to SAGE's script, by design: re-run the `install`
to take a new version, after reading it. `post_deploy_step_test.py` covers each of these cases under
`set -euo pipefail`.
