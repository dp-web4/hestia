#!/usr/bin/env bash
# hestia-deploy: deploy the daemon and the members' governance surface from origin/main,
# on a timer, from ONE checkout that nothing else touches.
#
# WHY: the reference daemon was days old and forty commits behind main, the loop repairs
# it needed (#666/#667) were merged and not running, and every prior deploy on this box was
# a hand-copy from whichever worktree someone happened to be in (`hestia.prev-*` backups
# with no script behind them). "Merged" is not "in force"; this makes the distance between
# the two a schedule instead of a memory.
#
# THE SHAPE:
#   ~/.hestia/deploy/hestia   the deploy checkout, hard-reset to origin/main every cycle
#   ~/.hestia/deploy/web4     its sibling, tracking web4 main (what CI's `cargo test` builds
#                             against; releases pin web4.pin instead, and that is a release
#                             property, not a deploy-main property)
#   ~/.hestia/deploy/target   its own cargo target: nothing is shared with the worktrees,
#                             so a local branch build never contends with a deploy build
#                             and the artifact-split class in the workspace cargo config
#                             cannot recur here.
#
# WHAT ONE CYCLE DOES: sync both clones; if the checkout's `git describe` equals the running
# daemon's version and the on-disk binary's, log "current" and stop (most cycles). Else build
# release, verify the new binary describes itself as the checkout, back up and atomically
# replace ~/.local/bin/hestia, restart the unit, wait for the daemon to answer `initialize`
# with the new version, and only then run deploy/install-members.sh from the same checkout so
# current-build.json's build_id matches the binary by construction. If the daemon does not
# come back on the new binary, the previous binary is restored and restarted, and the cycle
# fails loudly.
#
# STAYING OUT OF THE WAY OF LOCAL WORK: only the restart is observable to anyone else, and
# only when main moved. The timer fires at a fixed wall clock (see hestia-deploy.timer). A
# test that needs the daemon stable touches ~/.hestia/deploy.hold; a hold younger than
# HOLD_MAX_SECS skips the cycle (the hold is logged, and it expires so a forgotten file
# cannot silently stop deploys).
#
# Modes:  (none)        full cycle
#         --check       sync + report currency, no build, no restart, no self-update, exit 0
#                       current / 3 stale. Writes the result to deploy-check.tsv (below), which
#                       the dashboard reads. hestia-deploy-check.timer runs this every 4h.
#         --build-only  sync + build, no install, no restart
#         --hooks-only  re-run the members' install against the deployed binary (recovery for
#                       hooks=FAILED; refuses if main has moved since — see the block below).
#                       Run it from an OPERATOR shell: the installer refuses inside a governed
#                       session (rc=3 -> hooks=refused). The timer needs no flag: a full cycle
#                       that finds the binary CURRENT but the manifest behind it re-runs the
#                       members' install itself, so a half deploy heals on the next fire.
#         --preflight   run the gate preflight alone and report: no sync, no build, no install.
#                       exit 0 ok/skipped, 4 FAILED. This is the check the 2026-08-29 STOP
#                       amendment asks every already-armed machine to run, and it answers the
#                       question that matters (can this seat still undo an install) rather than
#                       the one the amendment asked (is the envelope empty) — see preflight_gate.
# Exit:   0 only when the cycle did everything it claims: CURRENT (manifest matching), SKIP
#         (lock/hold), or DEPLOYED with hooks=ok (or hooks=skipped by explicit
#         HESTIA_DEPLOY_HOOKS=0). DEPLOYED or CURRENT with any other hooks value exits 1 — the
#         binary is live, the manifest is not (see the tail). hooks=ok is a POST-CONDITION on
#         the manifest file, not the installer's exit code: an installer that exits 0 without
#         writing it (no member registered here; DRY_RUN=1) is hooks=FAILED(installer rc=0, …).
#         anything else usage, exit 2, BEFORE the lock is taken (a typo'd flag from a shell
#                       used to run a full cycle: Legion, 2026-08-27)
#
# PORTABILITY (mcnugget, macOS/launchd, 2026-08-27, measured on Darwin through two real
# cycles): four things in here were Linux, not policy. Each resolves from `uname` with an env
# override rather than being forked into a second script — one script, one log, one set of
# invariants.
#   restart  systemctl --user restart <unit>  |  launchctl kickstart -k gui/<uid>/<label>
#   lock     flock(1)                         |  atomic mkdir lock with pid reaping
#   mtime    stat -c %Y                       |  stat -f %m
#   exe      /proc/<MainPID>/exe              |  `launchctl print` -> program =
# Overrides: HESTIA_RESTART_CMD (wins outright), HESTIA_UNIT, HESTIA_SYSTEMD_SCOPE, HESTIA_LAUNCHD_LABEL,
# HESTIA_BIN, HESTIA_BASH. The invariant that matters: a MISSING primitive fails loudly instead of looking
# like a healthy SKIP. HESTIA_BIN is not cosmetic: mcnugget's daemon agent executes
# /opt/homebrew/bin/hestia, and deploying to the ~/.local/bin default would have installed a
# current binary that nothing on that box runs — a deploy that reads green and changes nothing.
set -euo pipefail

DEPLOY_ROOT="${HESTIA_DEPLOY_ROOT:-$HOME/.hestia/deploy}"
HESTIA_HOME="${HESTIA_HOME:-$HOME/.hestia}"
BRANCH="${HESTIA_DEPLOY_BRANCH:-main}"
BIN="${HESTIA_BIN:-$HOME/.local/bin/hestia}"
SELF_INSTALL="$HOME/.local/bin/hestia-deploy"
EP="${HESTIA_ENDPOINT:-http://127.0.0.1:7711/mcp}"
UNIT="${HESTIA_UNIT:-hestia.service}"
LAUNCHD_LABEL="${HESTIA_LAUNCHD_LABEL:-com.web4.hestia.daemon}"
LOG="$HESTIA_HOME/deploy.log"
HOLD="$HESTIA_HOME/deploy.hold"
HOLD_MAX_SECS="${HESTIA_DEPLOY_HOLD_MAX_SECS:-21600}"
KEEP_BACKUPS="${HESTIA_DEPLOY_KEEP_BACKUPS:-5}"
READY_SECS="${HESTIA_DEPLOY_READY_SECS:-120}"
PROBE_TIMEOUT_S=12   # one preflight gate probe's bound; gate-preflight.py's PROBE_TIMEOUT_S
MODE="${1:-full}"
# SYSTEM MODE (#1763 slice 2): hestia runs as a system service. This account builds, stages and
# verifies; the root step (hestia-system-install) installs. Gate entry files live under the
# root-owned hooks root, so registrations point there.
SYSTEM_MODE=0
if [ "${HESTIA_DEPLOY_TARGET:-user}" = "system" ]; then
  SYSTEM_MODE=1
  export HESTIA_HOOKS_ROOT="${HESTIA_HOOKS_ROOT:-/opt/hestia/hooks}"
  # The gates' home is the client tree; this script's own logs and locks stay in HESTIA_HOME.
  export HESTIA_CLIENT_HOME="${HESTIA_CLIENT_HOME:-/opt/hestia}"
fi
case "$MODE" in
  full|--check|--build-only|--hooks-only|--preflight) ;;
  *) echo "usage: hestia-deploy [--check|--build-only|--hooks-only|--preflight]" >&2; exit 2 ;;
esac

# The restart is the only thing a cycle does that anyone else on the box can see, and it is
# the one line that is not portable. Resolved ONCE, here, so the rollback arm below restarts
# the same way the deploy did — a rollback that cannot restart is not a rollback.
#
# Which systemd manager runs the daemon: `user` (the default, `systemctl --user`) or `system` (a
# system unit with User= set -- hestia #1784: an unprivileged user manager can only build the
# mount sandbox inside a user namespace, where every other uid on the unix socket reads as 65534).
# ONE value for both places the manager is named: the restart below and the MainPID lookup in
# daemon_exe. Before this, a seat that moved the daemon to a system unit could repoint the restart
# with HESTIA_RESTART_CMD, but daemon_exe still asked the user manager, got no MainPID, and the
# BIN guard silently had nothing to compare (codex on Thor's move, 2026-12-03). A value outside the
# two is refused here, before anything runs, never read as the default.
SYSTEMD_SCOPE="${HESTIA_SYSTEMD_SCOPE:-user}"
case "$SYSTEMD_SCOPE" in
  user|system) ;;
  *) echo "hestia-deploy: HESTIA_SYSTEMD_SCOPE must be 'user' or 'system', not '$SYSTEMD_SCOPE'" >&2; exit 2 ;;
esac
OS="$(uname -s)"
case "$OS" in
  Darwin) DEFAULT_RESTART="launchctl kickstart -k gui/$(id -u)/$LAUNCHD_LABEL" ;;
  *)
    # A system unit is restarted by root. The deploy runs as the daemon's user, so the seat grants
    # exactly this one command through sudoers (NOPASSWD); -n makes a missing grant fail the restart
    # (and so roll back) instead of waiting on a password prompt nobody will answer.
    case "$SYSTEMD_SCOPE" in
      system) DEFAULT_RESTART="sudo -n systemctl restart $UNIT" ;;
      *)      DEFAULT_RESTART="systemctl --user restart $UNIT" ;;
    esac ;;
esac
RESTART_CMD="${HESTIA_RESTART_CMD:-$DEFAULT_RESTART}"

export CARGO_TARGET_DIR="$DEPLOY_ROOT/target"
export PATH="$HOME/.cargo/bin:$PATH"
T0=$(date +%s)

log() { printf '%s %s\n' "$(date -u +%FT%TZ)" "$*" | tee -a "$LOG" >&2; }
die() { log "FAIL $*"; exit 1; }


# Operator-originated dashboard update status (#751). The dashboard never runs a second
# deployment implementation: it drops one bounded request next to current-build.json and
# triggers this same supervisor. The request contains only a generated id. The actual target
# is not knowable until THIS supervisor syncs its dedicated checkout, so only this script
# writes the target into status.
UPDATE_REQUEST="$HESTIA_HOME/deploy-update.request"
UPDATE_STATUS="$HESTIA_HOME/deploy-status.tsv"
UPDATE_REQUEST_ID=""
UPDATE_TARGET=""
LOCKD_OWNED=0
DEPLOY_COMPLETED=0
# A system-mode cycle that only STAGED a release (#1763): the dashboard request is `staged`, never
# `succeeded`, because nothing is installed until the operator runs the root step (Nova, #1788).
STAGED_ONLY=0

write_update_status() {
  [ -n "$UPDATE_REQUEST_ID" ] || return 0
  local state="$1" now tmp
  now="$(date -u +%FT%TZ)"
  tmp="$UPDATE_STATUS.tmp.$$"
  printf '%s\t%s\t%s\t%s\n' "$state" "$UPDATE_REQUEST_ID" "$UPDATE_TARGET" "$now" > "$tmp"
  mv "$tmp" "$UPDATE_STATUS"
}

finish_update_status() {
  local rc="${1:-$?}"
  if [ -n "$UPDATE_REQUEST_ID" ]; then
    if [ "$rc" -eq 0 ] && [ "${STAGED_ONLY:-0}" = 1 ]; then write_update_status staged
    elif [ "$rc" -eq 0 ]; then write_update_status succeeded
    else write_update_status failed
    fi
  fi
}

read_update_request_id() {
  [ -r "$UPDATE_REQUEST" ] || return 1
  UPDATE_REQUEST_ID="$(head -n 1 "$UPDATE_REQUEST" 2>/dev/null || true)"
  case "$UPDATE_REQUEST_ID" in
    ''|*[!A-Za-z0-9-]*) UPDATE_REQUEST_ID=""; return 1 ;;
    *) return 0 ;;
  esac
}

# Whether an update is available, and when that was last asked: what the dashboard shows as
# "up to date · checked <time>" or "update available". One line, tab-separated:
#   <state> <checked_at> <running> <latest>
# state is checking, up-to-date, available or failed. Written by every cycle that syncs (a
# full cycle is a check too), atomically, so the dashboard never reads half a line. Before this
# file the daemon had no way to know main had moved: "deployment current" only compared the
# running binary with the local install record (#438).
CHECK_RESULT="$HESTIA_HOME/deploy-check.tsv"
CHECK_WRITTEN=0

write_check_result() {
  local state="$1" latest="${2:-}" now tmp
  now="$(date -u +%FT%TZ)"
  tmp="$CHECK_RESULT.tmp.$$"
  # A status file that cannot be written must never stop a deploy: warn and carry on.
  if ! { printf '%s\t%s\t%s\t%s\n' "$state" "$now" "${running:-}" "$latest" > "$tmp" && mv "$tmp" "$CHECK_RESULT"; } 2>/dev/null; then
    rm -f "$tmp" 2>/dev/null || true
    log "WARN could not write $CHECK_RESULT ($state)"
    return 0
  fi
  case "$state" in checking) ;; *) CHECK_WRITTEN=1 ;; esac
}

cleanup_deploy() {
  local rc=$?
  if [ "$LOCKD_OWNED" = "1" ]; then
    rm -f "$LOCKD/pid"
    rmdir "$LOCKD" 2>/dev/null || true
  fi
  # A check that died before its verdict (fetch failed, no deploy checkout) says so, rather
  # than leaving "checking" or an older verdict on the dashboard.
  if [ "$MODE" = "--check" ] && [ "$CHECK_WRITTEN" = 0 ] && [ "$rc" -ne 0 ] && [ "$rc" -ne 3 ]; then
    write_check_result failed || true
  fi
  local finalized=0
  if finish_update_status "$rc"; then
    finalized=1
  else
    log "WARN could not finalize the dashboard request status; leaving any follow-up to the timer"
  fi
  # Only a successful, fully finalized cycle re-enters for a request that arrived mid-run.
  # Early exits (lock, hold, failure) leave the request to the timer instead of starting work.
  if [ "$MODE" = full ] && [ "$rc" -eq 0 ] && [ "$DEPLOY_COMPLETED" = 1 ] && \
     [ "$finalized" = 1 ] && [ "${HESTIA_DEPLOY_FOLLOWUP:-0}" != "1" ]; then
    local claimed="$UPDATE_REQUEST_ID"
    if read_update_request_id && [ "$UPDATE_REQUEST_ID" != "$claimed" ]; then
      # The new request file stays queued: an exec failure or interruption cannot lose it.
      trap - EXIT
      HESTIA_DEPLOY_FOLLOWUP=1 exec "$SELF_INSTALL" full
    fi
  fi
}

# The parenthesised `git describe` string from a version line, e.g.
#   hestia 0.0.4 (v0.0.4-444-gdd4300c)  ->  v0.0.4-444-gdd4300c
describe_of() { grep -oE '\([^)]+\)' | head -1 | tr -d '()'; }

# ONLY RELEASE TAGS NAME A BUILD (web4#904). core/build.rs bakes
# `git describe --tags --match 'v[0-9]*' --always --dirty`; the checkout's target must be described
# with the same glob, or an `app-v*` tag (the Android APKs, ancestors of main) nearer than the last
# release would rename every build here and nowhere else. The same glob gates build_commit's
# exact-tag arm: no producer emits a bare non-release tag, so one names no build of ours.
BUILD_TAG_MATCH='v[0-9]*'

# ONE BUILD, MANY SPELLINGS (#1250). `git describe` sizes the abbreviated sha by the object count
# of the clone it runs in, so ONE commit reads `-g588684d` in one clone and `-g588684d6` in another
# -- and in the same clone after enough objects arrive. Every identity this script compares
# (target, running, ondisk, the manifest's build_id) is such a string, and a string compare called
# the same build stale: the upgrade-path harness measured it twice in one night (`-g9c880de` vs
# `-g9c880def`). So builds are compared by the COMMIT they name, resolved to a full sha in the
# deploy checkout, never by spelling. The producers keep git's default abbreviation on purpose: a
# fixed --abbrev in build.rs would make the binary of the transition cycle describe itself
# differently from what the PREVIOUS (still-installed, strict-comparing) copy of this script
# computes, and that copy dies at "built binary describes itself as ..." once on every host.
#   build_hex  the abbreviated sha in a describe string: the `-g<hex>` suffix, or the whole string
#              when it is a bare sha (a clone without tags); nothing for an exact tag or "unknown".
#   same_build equal strings, or the same -dirty state and both abbreviations resolving, in this
#              checkout, to ONE full sha. A sha the checkout cannot resolve (unknown, or ambiguous
#              at that length) is NOT the same build: the conservative direction is a rebuild.
build_hex() {
  local s="${1%-dirty}"
  case "$s" in *-g*) s="${s##*-g}" ;; esac
  case "$s" in ''|*[!0-9a-f]*) return 1 ;; esac
  [ "${#s}" -ge 7 ] || return 1
  printf '%s\n' "$s"
}
same_build() {
  local a b fa fb
  [ -n "$1" ] && [ -n "$2" ] || return 1
  [ "$1" = "$2" ] && return 0
  case "$1" in *-dirty) a=dirty ;; *) a=clean ;; esac
  case "$2" in *-dirty) b=dirty ;; *) b=clean ;; esac
  [ "$a" = "$b" ] || return 1
  fa="$(build_commit "$1")" || return 1
  fb="$(build_commit "$2")" || return 1
  [ -n "$fa" ] && [ "$fa" = "$fb" ]
}
# The full sha a describe string names in the deploy checkout: its abbreviation resolved, or, for
# an EXACT-TAG describe (`v0.0.5`, what describe prints at a tagged commit), the tag peeled to
# its commit -- so a release tag landing on the deployed commit renames it without making it a
# different build (Codex notice 20534 found the harness's twin of this gap).
build_commit() {
  local s="${1%-dirty}" h
  if h="$(build_hex "$1")"; then
    git -C "$DEPLOY_ROOT/hestia" rev-parse -q --verify "$h^{commit}" 2>/dev/null
    return
  fi
  case "$s" in ''|-*|*[!A-Za-z0-9._/+-]*) return 1 ;; esac
  # shellcheck disable=SC2254  # BUILD_TAG_MATCH is a glob on purpose
  case "$s" in $BUILD_TAG_MATCH) ;; *) return 1 ;; esac
  git -C "$DEPLOY_ROOT/hestia" rev-parse -q --verify "refs/tags/$s^{commit}" 2>/dev/null
}

running_version() {
  curl -s -m 10 -X POST "$EP" \
    -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' \
    -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"hestia-deploy","version":"0"}}}' \
    2>/dev/null | tr -d '\r' | grep -o '"serverInfo":{[^}]*}' | describe_of || true
}

# mtime as epoch seconds: GNU `stat -c %Y`, BSD `stat -f %m`. Selected ONCE, GNU first: on GNU
# `-f` means "file system status" and `%m` is read as a path, so probing the BSD form first is
# not a clean failure (measured: it prints an fs block and exits 1, and BSD `stat -c` prints
# nothing at all, which is how the hold expiry lost its operand on mcnugget).
if stat -c %Y / >/dev/null 2>&1; then mtime_of() { stat -c %Y "$1"; }
else                                   mtime_of() { stat -f %m "$1"; }; fi

# Absolute path with symlinks resolved where the tools allow; else absolutised (pwd -P).
# SECRET HYGIENE, every cycle, warn-only (hestia #1152). A seat installed before the installer's
# `.passphrase` form keeps the vault passphrase INLINE in its unit, and nothing said so: on
# McNugget it sat in a 644 launchd plist, readable by every account on the machine, for two
# months, while this script redeployed the daemon by label every four hours without looking.
# This never fails a cycle -- a deploy that refuses to run because of an old plist would stop
# delivering the fix -- but it says it where the operator already reads gate warnings.
secret_hygiene() {
  local home="$HESTIA_HOME" f m=""   # resolved once, at the top of this script
  case "$OS" in
    Darwin)
      f="$HOME/Library/LaunchAgents/$LAUNCHD_LABEL.plist"
      # -type, not -extract: presence without reading the value.
      if [ -f "$f" ] && plutil -type EnvironmentVariables.HESTIA_PASSPHRASE "$f" >/dev/null 2>&1; then
        log "WARN secret: the vault passphrase is INLINE in $f (mode $(stat -f %Lp "$f")). Move it: bash $DEPLOY_ROOT/hestia/deploy/fleet/canonicalize-macos-seat.sh (dry run first; hestia #1152)"
      fi
      m=$(stat -f %Lp "$home" 2>/dev/null || true) ;;
    *)
      f="$HOME/.config/systemd/user/$UNIT"
      # An Environment= line carrying it. The installer's form reads the file inside ExecStart
      # (`HESTIA_PASSPHRASE="$(cat …)"`), which this does not match.
      if [ -f "$f" ] && grep -qE '^[[:space:]]*Environment="?HESTIA_PASSPHRASE=' "$f"; then
        log "WARN secret: the vault passphrase is INLINE in $f. The installer's form reads $home/.passphrase (mode 600) in ExecStart (hestia #1152)"
      fi
      m=$(stat -c %a "$home" 2>/dev/null || true) ;;
  esac
  if [ -n "$m" ] && [ "$m" != 700 ]; then
    log "WARN secret: $home is mode $m, not 700 -- it holds vault.enc, operator.key and the chain. chmod 700 $home"
  fi
  return 0
}

canon() { readlink -f "$1" 2>/dev/null || (cd "$(dirname "$1")" 2>/dev/null && printf '%s/%s\n' "$(pwd -P)" "$(basename "$1")"); }

# The file the daemon is actually executing, when the seat can tell us: /proc on a systemd
# seat, the running pid's image on launchd (and, for a stopped agent, what its registration
# says it will exec). Empty when unknown, and an unknown is not a mismatch — the check below
# only fires on a known exe.
daemon_exe() {
  local pid
  case "$OS" in
    Darwin)
      # The RUNNING process's image, as on Linux -- not launchd's `program`. The canonical agent
      # (install.sh, canonicalize-macos-seat.sh) is `/bin/sh -c '... exec <hestia> serve'`, so
      # `program` is /bin/sh while the process, after the exec, is hestia. Reading `program`
      # failed every deploy on McNugget after it was canonicalized (2026-09-29, six in a row:
      # "the daemon ... is executing /bin/sh").
      #
      # A daemon that is NOT running (stopped, crashed, pid unseen) has no image to read, and the
      # deploy is how it gets back. Then: a direct-program agent (legacy) answers its `program`;
      # a shell wrapper answers the word after `exec` in its -c string, with a literal $HOME
      # (install.sh writes one) expanded; and a wrapper this cannot read answers NOTHING, which
      # the guard treats as unknown. It never answers /bin/sh: the wrapper is known not to be the
      # daemon (GPT on #1185 -- that answer would refuse exactly the deploy that recovers it).
      command -v launchctl >/dev/null 2>&1 || return 0
      local info exe="" prog target
      info="$(launchctl print "gui/$(id -u)/$LAUNCHD_LABEL" 2>/dev/null || true)"
      pid="$(printf '%s\n' "$info" | awk -F' = ' '$1 ~ /^[[:space:]]*pid$/ { print $2; exit }' || true)"
      if [ -n "$pid" ] && [ "$pid" -gt 0 ] 2>/dev/null; then
        exe="$(ps -o comm= -p "$pid" 2>/dev/null | sed 's/^[[:space:]]*//' || true)"
      fi
      if [ -n "$exe" ]; then
        printf '%s\n' "$exe"
        return 0
      fi
      prog="$(printf '%s\n' "$info" | awk -F' = ' '$1 ~ /^[[:space:]]*program$/ { print $2; exit }' || true)"
      case "${prog##*/}" in
        sh|bash|zsh|dash)
          target="$(printf '%s\n' "$info" | sed -n '/^[[:space:]]*arguments = {/,/^[[:space:]]*}/p' \
            | sed -nE 's/(^|.*[[:space:];])exec[[:space:]]+([^[:space:];]+).*/\2/p' | head -n 1 || true)"
          target="${target#\'}"; target="${target%\'}"; target="${target#\"}"; target="${target%\"}"
          case "$target" in
            '$HOME/'*)   target="$HOME/${target#'$HOME/'}" ;;
            '${HOME}/'*) target="$HOME/${target#'${HOME}/'}" ;;
          esac
          case "$target" in
            *'$'*|'') ;;                                  # still unexpanded, or none: unknown
            /*) printf '%s\n' "$target" ;;
          esac ;;
        *)
          if [ -n "$prog" ]; then printf '%s\n' "$prog"; fi ;;
      esac ;;
    *)
      command -v systemctl >/dev/null 2>&1 || return 0
      local lexe
      pid="$(systemctl "--$SYSTEMD_SCOPE" show "$UNIT" -p MainPID --value 2>/dev/null || true)"
      [ -n "$pid" ] && [ "$pid" -gt 0 ] 2>/dev/null || return 0
      lexe="$(readlink "/proc/$pid/exe" 2>/dev/null | sed 's/ (deleted)$//' || true)"
      # A RUNNING daemon whose image this user cannot read (it runs as another uid: /proc/<pid>/exe
      # needs the same uid or CAP_SYS_PTRACE) is not "unknown": answering nothing there would let the
      # guard pass having compared nothing, the gap HESTIA_SYSTEMD_SCOPE closes (mcnugget on #1801;
      # #1778's User=hestia layout). The guard refuses this answer by name.
      if [ -n "$lexe" ]; then printf '%s\n' "$lexe"; else printf 'unreadable:%s\n' "$pid"; fi ;;
  esac
}

# ONE restart, used by the deploy AND the rollback (a port that fixes only the first leaves
# rollback unable to bring the old binary back).
restart_daemon() { log "restart: $RESTART_CMD"; eval "$RESTART_CMD"; }

# deploy/install-members.sh uses `declare -A` and `mapfile`, both bash 4 builtins. macOS ships
# bash 3.2.57 as /bin/bash and nothing newer (frozen at the last GPLv2 release), so on a stock
# Mac the members' half of the cycle dies with
#   install-members.sh: line 189: syntax error near unexpected token `('
# which names neither the cause nor the fix. Measured on mcnugget 2026-08-27: this is why
# ~/.hestia/current-build.json had never once been written there and its dashboard row read
# "deployment: unknown" from the beginning. Resolve an interpreter that can run it; when there
# is none, SAY SO instead of emitting that.
#
# HESTIA_BASH is a PIN, not a hint. Until 2026-08-27 it was the first candidate in this list,
# so HESTIA_BASH=/bin/bash on a Mac (3.2) was rejected for being 3.2 and the loop walked on to
# /opt/homebrew/bin/bash — rc=0, a result identical to not setting it, and no sign the pin was
# ignored (mcnugget, measured). An operator who pins an interpreter deliberately — to reproduce
# a fleet member's failure, to avoid a known-bad build — got a different interpreter and a green
# line. Same class as flock-missing-reads-as-held: a value not honoured presenting as a healthy
# value. Now it matches HESTIA_RESTART_CMD's contract: set = use it or fail, never fall through.
bash_major() {  # major version of the bash at $1, 0 when it is not a bash or not executable
  local v
  v="$("$1" -c 'echo ${BASH_VERSINFO[0]}' 2>/dev/null)" || v=""
  case "$v" in ''|*[!0-9]*) v=0 ;; esac
  printf '%s\n' "$v"
}
bash4() {
  local c
  if [ -n "${HESTIA_BASH:-}" ]; then
    [ "$(bash_major "$HESTIA_BASH")" -ge 4 ] && { printf '%s\n' "$HESTIA_BASH"; return 0; }
    return 1
  fi
  for c in bash /opt/homebrew/bin/bash /usr/local/bin/bash; do
    command -v "$c" >/dev/null 2>&1 || continue
    if [ "$(bash_major "$c")" -ge 4 ]; then command -v "$c"; return 0; fi
  done
  return 1
}

# ---- preflight: the gate this cycle would install must still ANSWER -----------------------
#
# WHY THIS IS NOT AN EMPTINESS CHECK. The 2026-08-29 STOP amendment asked for one — refuse to
# arm while the scope envelope resolves empty, because pub locked itself out and its deny banner
# read `(granted: )`. Measured on CBP 2026-08-29 against this same gate, that inference does not
# hold, and mcnugget is the live counterexample: ten clean cycles on an envelope empty in every
# field, its floor digest the sha256 of nothing.
#
# An empty envelope is not deny-all. Scope resolution returns TRUE regardless of scope for the
# member's own home markers, for the temp roots, and for anything absolute outside the workspace
# that no grant names; command scope never even probes an absolute token outside the workspace.
# So on an empty envelope the in-band stop still runs — touching deploy.hold, disarming the
# timer, reading and writing outside the workspace. What denies is workspace-INTERIOR reach,
# which is a working gate doing its job, not a lockout. Scope layer, empty envelope, live source:
#     Write /tmp/x                   allow   |  Bash systemctl --user disable …  allow
#     Bash  touch ~/.hestia/…        allow   |  Bash launchctl bootout …         allow
#     Read  <ws>/hestia/README.md    DENY    |  Bash cat <ws>/hestia/README.md   DENY
# (Scope layer only. The gate's self-protection rules run EARLIER and are not relaxed by any
# envelope — see the note on the removed third probe below, which is where that bit me.)
#
# The deny-all class is a different one, and it is the one pub hit: NO VERDICT. Under
# HESTIA_PRE_FAIL_CLOSED=1 — the posture every unattended, hub-fired session runs in — a gate
# that cannot reach its daemon, or cannot import the shared mechanism two levels up from itself,
# refuses EVERY tool, including the remedy. Measured, one box, one gate file, one event:
#     endpoint live,   fail-closed:  Read /tmp/x -> rc=0
#     endpoint closed, fail-closed:  Read /tmp/x -> rc=2  "no verdict [fail-closed]"
#     endpoint closed, fail-open:    Read /tmp/x -> rc=0
# And policy resolution returns an EMPTY scope with source "unresolved" when nothing answers,
# which renders the identical `(granted: )` banner as a live daemon whose policy is genuinely
# empty. That is why the amendment's cheap observable cannot discriminate. Pub's Aug 28 emptiness
# was REAL, not a daemon-failure symptom: #1097 preserves the live snapshot of the daemon answering
# with in_scope: [] (#715). A preflight keyed on emptiness disarms healthy seats and still misses
# the mechanism that actually locks one.
#
# So this tests the artifact by RUNNING it — the same post-condition discipline the binary
# (`same_build "$newv" "$target"`) and the manifest already get here. Execute the gate this cycle
# would install, in the fail-closed posture, on acts that must survive, and refuse to install one
# that does not answer. It is a REVERSIBILITY test, not a policy-content test: the question is
# never "what does the envelope say", it is "after this install, can this seat still undo this
# install".
#
# Bounded on purpose: the probe speaks the claude-code harness event schema, so that is the
# member's gate it exercises. The other members' gates share the mechanism it imports but not
# the event shape; extending the probe needs their schema, not a wider glob. Sets $preflight.
preflight_gate() {
  local gate ev tmp rc r0 r0_audit r0_out r0_rc _tr t2
  preflight="ok"
  [ "${HESTIA_DEPLOY_PREFLIGHT:-1}" = "1" ] || { preflight="skipped(opt-out)"; return 0; }
  command -v python3 >/dev/null 2>&1 || { preflight="skipped(no python3)"; return 0; }

  # RULE 0 (2026-08-28, from pub): the enforcing gate must not be registered inside a working
  # tree. Such a registration makes every pull of that tree a hot deploy of the gate, re-read on
  # the next tool call, unreviewed and mid-session — and the members' installer DERIVES ITS
  # DESTINATION FROM THE REGISTRATION, so on such a machine this very cycle writes into the
  # checkout and re-confirms the exposure (mcnugget's deploy.log, every 4h: "installing to the
  # REGISTERED path"). Refusing the members' install is therefore the narrowest useful act: the
  # daemon still deploys, and the one step that would deepen the exposure does not run.
  # HESTIA_DEPLOY_RULE0=warn keeps a seat cycling while its operator has the fix queued.
  #
  # ABSENCE IS ITS OWN ARM (mcnugget, 2026-08-29, finding 3 — measured, not theorised). The line
  # here used to be
  #     r0="$(python3 …/rule0-audit.py 2>/dev/null)" || r0=""
  # which folds THREE states into one: missing file, crashed interpreter, and audited-clean all
  # arrive as an empty $r0 and read as a pass. #698 is not in main, so a seat's $DEPLOY_ROOT has
  # no deploy/from-main/ AT ALL — and mcnugget's arm 2 returned `ok` on a seat whose rule 0
  # definitively fails. Third instance of the class this script has already named and fixed twice
  # (flock-absent-reads-as-SKIP, installer-rc=0-reads-as-ok), and the block below argues the same
  # point about --preflight dying in its own tee. The auditor's contract is what makes the three
  # separable, and it is explicit about it: one line per finding, nothing when clean, and NEVER
  # nonzero for a finding. So rc!=0 means the AUDITOR broke, and only an rc=0 run with empty
  # output is evidence of clean. This matters most in the window that exists right now, where
  # seats carry this script and a pre-#698 $DEPLOY_ROOT.
  r0_audit="$DEPLOY_ROOT/hestia/deploy/from-main/rule0-audit.py"
  if [ ! -f "$r0_audit" ]; then
    r0="auditor missing at $r0_audit — a deploy checkout older than #698 has no deploy/from-main/, so rule 0 is UNMEASURED on this seat, not clean"
  else
    # stdout only: a DeprecationWarning on stderr must not read as a finding and refuse the
    # members' install fleet-wide. The failure path re-runs to get the message — the auditor is
    # read-only and cheap, and a diagnosis is worth one extra exec on the rare arm.
    # `|| r0_rc=$?`, not `; r0_rc=$?` — this script runs under `set -e`, where an assignment
    # whose command substitution exits nonzero terminates the shell BEFORE the next statement.
    # Written the obvious way, a crashing auditor killed --preflight at that line: exit 1, no
    # output, no PREFLIGHT verdict. That is the failure the mode's own header warns about — a
    # check whose failure to RUN is indistinguishable from a check that ran and refused — and it
    # went in while fixing a different instance of the same class. Measured on CBP.
    r0_rc=0
    r0_out="$(python3 "$r0_audit" 2>/dev/null)" || r0_rc=$?
    if [ "$r0_rc" != 0 ]; then
      # `|| true` inside the substitution: `set -o pipefail` is on, so this diagnostic pipeline
      # inherits the auditor's nonzero rc, the ASSIGNMENT carries it, and `set -e` kills the
      # script — the same exit-1-with-no-verdict as above, arriving a second time by a second
      # route while capturing the very message that explains the first. Both traps were found by
      # running the arm, not by reading it.
      r0="auditor failed rc=$r0_rc: $(python3 "$r0_audit" 2>&1 >/dev/null | tr '\n' ' ' | cut -c1-200 || true)"
    else
      r0="$r0_out"
    fi
  fi
  if [ -n "$r0" ]; then
    if [ "${HESTIA_DEPLOY_RULE0:-refuse}" = "warn" ]; then
      # Wording is deliberately generic now: $r0 no longer means only "a registration was found",
      # it also carries "the auditor is absent" and "the auditor broke". Asserting the worktree
      # finding here would mis-report the two new arms as something they are not.
      log "WARN rule-0: $r0 (HESTIA_DEPLOY_RULE0=warn, continuing; a gate registered in a worktree is hot-deployed mid-session by any pull of that tree)"
    else
      preflight="FAILED(rule-0: $r0)"
      return 0
    fi
  fi

  # THE GATE THIS CYCLE WOULD INSTALL — from the deploy checkout, not the copy already in force.
  # The point is to catch a gate that cannot answer BEFORE it becomes the one deciding.
  gate="$DEPLOY_ROOT/hestia/plugins/claude-code/hooks/pre_tool_use.py"
  [ -f "$gate" ] || { preflight="skipped(no claude-code gate in checkout)"; return 0; }
  # NOT INSTALLED, NOT PROBED (dp 2026-10-11: "anything that isn't installed shouldn't be
  # attempted"). The same rule the installer uses (register-members.py: the registration's
  # directory absent = "harness not on this host", skip) — so this probe and the install can never
  # disagree about whether claude-code is here. Measured by #1277's harness `--without-harness
  # .claude`: without this, a host with no Claude Code HALF-DEPLOYED on config.unbacked forever.
  # The other members are probed by gate-preflight.py, which already skips an absent harness.
  local claude_probe=""
  if [ ! -d "$HOME/.claude" ]; then
    log "preflight: claude-code harness not on this host ($HOME/.claude absent) — not probed"
    claude_probe="skipped(harness not installed)"
  fi
  # SCRATCH IN A ROOT THE GATE'S OWN DOMAIN RECOGNISES — deliberately NOT $TMPDIR (mcnugget,
  # 2026-08-29, finding 1). This line was `mktemp -d "${TMPDIR:-/tmp}/…"`, and on darwin $TMPDIR
  # is the per-uid /var/folders/<hash>/T, which is under neither entry of the gate's
  #     hestia_gate_core.py:857   TEMP_ROOTS = ("/tmp", "/var/tmp")
  # So the probe file landed outside every temp root, the benign read denied, and the preflight
  # reported FAILED(gate refuses a benign read) — the pub LOCKOUT signature — on a healthy seat
  # with ten clean cycles, minutes after that session had made dozens of passing gate calls. Four
  # arms on mcnugget flipped the verdict on that one variable and nothing else. Shipped as-is it
  # would have been WORSE than the emptiness rule this block replaced: the emptiness rule
  # disarmed healthy seats loudly and REVERSIBLY, this failed them with the signature that reads
  # "your seat is dead" — the reading most likely to trigger a disarm nobody re-examines.
  #
  # Pinning to the declared roots makes the PREFLIGHT portable. It does not fix TEMP_ROOTS, which
  # is a live gate defect on every darwin seat and is tracked outside #698 — see the WARN probe
  # below, which exists so that this pin REPORTS the defect instead of hiding it. Do not
  # "modernise" this back to $TMPDIR.
  tmp=""
  for _tr in /tmp /var/tmp; do
    [ -d "$_tr" ] && [ -w "$_tr" ] || continue
    tmp="$(mktemp -d "$_tr/hestia-preflight.XXXXXX" 2>/dev/null)" && break
    tmp=""
  done
  [ -n "$tmp" ] || { preflight="skipped(no writable temp root among /tmp /var/tmp)"; return 0; }
  : >"$tmp/probe"

  # Each probe is an act the seat MUST retain in order to undo this install. A gate that denies
  # any of them has taken the escape hatch with it.
  #
  # RUN FROM THE GOVERNED CHECKOUT, NOT FROM WHEREVER THE CALLER STOOD (#767, CBP 2026-09-01).
  # The gate infers its workspace from cwd when HESTIA_WORKSPACE is unset. From `~` that is
  # /home/<user>, and every absolute path under home that is not a granted repo then reads
  # as "'.hestia' is not granted" -- including $HOLD. The timer unit sets no WorkingDirectory,
  # so the timer stood in `~` and the hold probe refused on the FIRST cycle after rule 0
  # cleared; an operator running this from `~` got the identical verdict. No real member
  # session has /home/<user> as its workspace: sessions launch inside the repo they govern.
  # gate-preflight.py already models that with cwd=repo; this probe now does the same, so the
  # verdict is a property of the gate and the law, not of the caller's shell. Measured both
  # ways against 2ce595c (rc=2 from `~`, rc=0 from the checkout, same event, same daemon).
  # AGAINST THE CANDIDATE ENGINE, not the installed one. Since #742/#747 a seat loads shared
  # law only from HESTIA_SHARED_DIR or the installed $HESTIA_HOME/shared, no fallback. The
  # first cycle after #747 merged (CBP 2026-09-01T16:10Z) probed the new gate against the
  # still-installed 3-module engine; the gate correctly refused `no-shared-authority`, and
  # this preflight read it as "gate refuses a benign read" and blocked the install that ships
  # the module the gate needed. The pairing that exists after install is gate + the reviewed
  # tree about to be installed, so that is the pairing probed. gate-preflight.py does the same.
  # UNDER A THROWAWAY SEAT HOME (#1171): the gate loads $HESTIA_HOME/seats/claude-code.env at
  # import and exports every projected key OVER the probe's environment, so pinning
  # HESTIA_SHARED_DIR in the env alone pairs the candidate gate with the INSTALLED engine and
  # every deploy whose gate uses a new engine function fails preflight on every cycle (#1149's
  # correlation_key, CBP and Legion 2026-09-29). Copy the seat's rendered projection into a
  # throwaway home with exactly two keys re-pointed — HESTIA_SHARED_DIR at the candidate engine,
  # HESTIA_HOME at the throwaway (the loader realpath-compares it against the launcher's and
  # calls a mismatch a miswire). The rewrite is done by seat_projection_repoint.py, the module
  # gate-preflight.py imports: TEXT, not sed — the replacement side of s/// expands `&` to the
  # whole match, and a deploy root like `build&review` corrupted the line it was meant to
  # re-point (GPT review of this fix). A seat with no rendered projection keeps the old
  # behaviour: the probe refuses config.unbacked, which is that seat's truth either way.
  probe_home="$HESTIA_HOME"
  if [ -f "$HESTIA_HOME/seats/claude-code.env" ]; then
    probe_home="$(python3 "$DEPLOY_ROOT/hestia/deploy/from-main/seat_projection_repoint.py" \
      claude-code "$HESTIA_HOME/seats/claude-code.env" "$tmp/home-claude-code" \
      "$DEPLOY_ROOT/hestia/plugins/_shared")" || probe_home="$HESTIA_HOME"
  fi
  _probe() {  # $1 = label, $2 = event json
    # Every _probe below speaks claude-code's event schema to claude-code's gate: with that
    # harness absent there is nothing to ask (logged once above). gate-preflight.py still runs.
    [ -n "$claude_probe" ] && return 0
    # HESTIA_HOME is the bootstrap locator and has no default by design (#944): since the
    # config-from-vault consumer landed, a gate that cannot find the vault refuses every tool
    # with `config.unbacked`. This script sets HESTIA_HOME at the top but never EXPORTS it, so
    # it passes it explicitly to install-members.sh — and did not to the probe, which made the
    # preflight refuse a benign read on every box whose seats are correctly configured, with a
    # message about the seat's config rather than about the probe's own environment (Sprout,
    # 2026-09-08: four rendered projections, all four probes still denied).
    #
    # THE PROBE DECLARES THE TIMEOUT IT ENFORCES (#1250; gate-preflight.py has done this since
    # one-gate stage C). A stage-C gate bounds its decision by the timeout its harness enforces,
    # read from its own registration -- and refuses `gate.harness_timeout_unknown` when it finds
    # none. On an upgraded host the registration exists, so this probe passed; on a FRESH host
    # nothing has registered the gate yet (the install it guards is what registers it), and the
    # probe refused the benign read forever -- the next fresh-host refusal behind config.unbacked,
    # measured by the upgrade-path harness's fresh-host arm. This probe is a non-harness invoker,
    # so it declares its own bound; when the gate also finds a registration the smaller wins, so
    # the declaration can only shorten the gate's budget. Enforced with timeout(1) where present.
    local _bound=()
    command -v timeout >/dev/null 2>&1 && _bound=(timeout "$PROBE_TIMEOUT_S")
    printf '%s' "$2" | (cd "$DEPLOY_ROOT/hestia" && env HESTIA_PRE_FAIL_CLOSED=1 CLAUDECODE=1 \
      HESTIA_HOME="$probe_home" \
      HESTIA_SHARED_DIR="$DEPLOY_ROOT/hestia/plugins/_shared" \
      HESTIA_HOOK_TIMEOUT_S="$PROBE_TIMEOUT_S" HESTIA_GATE_NO_ESCALATE=1 \
      HESTIA_ENDPOINT="$EP" ${_bound[@]+"${_bound[@]}"} python3 "$gate") >"$tmp/out" 2>"$tmp/err"
    rc=$?
    [ "$rc" = 0 ] && return 0
    log "WARN preflight probe '$1' -> rc=$rc: $(head -c 300 "$tmp/err" | tr '\n' ' ')"
    return 1
  }

  ev='{"session_id":"hestia-deploy-preflight","tool_name":"Read","tool_input":{"file_path":"'"$tmp/probe"'"}}'
  _probe "read own scratch file" "$ev" || {
    preflight="FAILED(gate refuses a benign read)"; rm -rf "$tmp"; return 0; }

  # REPORT THE DOMAIN DEFECT RATHER THAN HIDE IT. The pin above means this preflight no longer
  # fails on darwin — but every member on that seat which scratches in $TMPDIR is still denied,
  # and a pin that silently routes around a defect is exactly how the defect stops being visible.
  # So probe $TMPDIR once, when it is not already a declared root, and name what it means. WARN
  # and never FAILED: the seat's reversibility is intact — proved by the probes either side of
  # this one — so this is not grounds to refuse the members' install.
  case "${TMPDIR:-}" in
    ""|/tmp|/tmp/|/var/tmp|/var/tmp/) ;;
    *)
      if [ -d "$TMPDIR" ] && t2="$(mktemp -d "${TMPDIR%/}/hestia-preflight.XXXXXX" 2>/dev/null)"; then
        : >"$t2/probe"
        ev='{"session_id":"hestia-deploy-preflight","tool_name":"Read","tool_input":{"file_path":"'"$t2/probe"'"}}'
        _probe "read a \$TMPDIR scratch file" "$ev" || \
          log "WARN gate does not recognise \$TMPDIR ($TMPDIR) as a temp root. TEMP_ROOTS covers /tmp, /var/tmp and their darwin realpaths /private/tmp, /private/var/tmp, but not a per-user \$TMPDIR such as darwin's /var/folders/<hash>/T, so a member's tempfile.mkdtemp() / mktemp -d there is judged as an ordinary outside path. NOT fatal to this preflight, which scratches in $tmp, and NOT grounds to refuse the install; it IS live for every member on this seat (#1352, #1570)."
        rm -rf "$t2"
      fi ;;
  esac

  ev='{"session_id":"hestia-deploy-preflight","tool_name":"Bash","tool_input":{"command":"touch '"$HOLD"'"}}'
  # ADVISORY, not blocking (#767). No seat's scope law grants a member a write to
  # $HESTIA_HOME/deploy.hold; where this probe passes it passes because the command does not
  # mention the inferred workspace, which is a scanner blind spot, not a grant. The members'
  # probes in expects.json carry the same flag. The row stays in the log every cycle; whether
  # members SHOULD hold the deploy is a ruling for the law, and then this becomes blocking again.
  _probe "touch the deploy hold (the in-band stop)" "$ev" || \
    log "WARN advisory: the gate refuses the deploy hold (#767) -- logged, not grounds to refuse the install"

  # THERE WAS A THIRD PROBE HERE AND MEASURING IT KILLED IT. It wrote ~/.claude/settings.json —
  # the rule-0 remedy — on the theory that a seat which cannot re-register its own gate has lost
  # the escape hatch. Run against the real gate on a HEALTHY seat (CBP, 2026-08-29) it came back
  # rc=2 `gate-self-access`: an agent may not write the thing that governs it. Correct, and it
  # would have failed the preflight on every well-configured machine in the fleet.
  #
  # I got the prediction backwards because I evaluated the SCOPE MODULE rather than the gate:
  # at that layer the write is allowed (it is under the member's home markers), and the
  # self-protection rule that actually decides runs earlier, before the daemon is even asked.
  # Testing the artifact instead of the module is the whole thesis of this block, and the first
  # draft of this block did not do it.
  #
  # The residue is worth more than the probe was: a governed session has NO in-band route to the
  # rule-0 remedy, by design and correctly. So the preflight's job on a rule-0 finding is to
  # REFUSE AND REPORT, never to expect the seat to repair itself — which is the same conclusion
  # mcnugget reached from the other side when it declined to re-register its own gate from a
  # fired session. The escape hatch a governed seat genuinely retains is the hold file above,
  # and an operator. Those are what this probes.

  # The historical probes above exercise the Claude Code event shape. The installer may also
  # replace Codex, Kimi, and Gemini gates, whose event vocabulary is not interchangeable with
  # Claude's. A green Claude result therefore cannot certify the whole set. Run each OTHER
  # registered candidate through its declared read + hold probes before installation. The
  # declaration belongs beside the harness's install metadata; the common runner discovers
  # actual registration and never makes an absent member a deployment requirement.
  #
  # THE ORDER IS RENDER -> PREFLIGHT ON THE RENDERED -> RECONCILE -> INSTALL (dp 2026-10-06,
  # #1237 #1242). The deployer owns hestia's hook lines: install-members.sh's register step
  # (deploy/register-members.py) rewrites each of them to the rendered template. So the runner
  # renders the CANDIDATE's templates with the candidate's own registrar and probes each gate
  # under the line that will be written -- not the one on disk, which a template change (stage C's
  # HESTIA_HOME) left stale and which this preflight used to judge forever, refusing the very
  # install that would have fixed it. The render needs the deploying environment's HESTIA_HOME
  # (the bootstrap locator, no default by design), which this script resolves at the top but does
  # not export: pass it. The probe still strips it from the candidate's environment; it reaches
  # the candidate only by being rendered onto the line, exactly as it reaches the seat.
  # (Within install-members.sh the reconcile runs after the files land -- plan, install, register,
  # #1142 -- so no NEW registration ever names a missing file; rewrites keep their target.)
  member_probe="$DEPLOY_ROOT/hestia/deploy/from-main/gate-preflight.py"
  if [ ! -f "$member_probe" ]; then
    preflight="FAILED(per-member gate probe is missing)"
    return 0
  fi
  member_probe_rc=0
  HESTIA_HOME="$HESTIA_HOME" python3 "$member_probe" --repo "$DEPLOY_ROOT/hestia" --workspace "$DEPLOY_ROOT" --endpoint "$EP" \
    --scratch "$tmp/probe" --hold "$HOLD" --exclude-member claude-code >>"$LOG" 2>&1 \
    || member_probe_rc=$?
  if [ "$member_probe_rc" != 0 ]; then
    preflight="FAILED(registered candidate gate did not retain the recovery probes; rc=$member_probe_rc)"
    return 0
  fi

  rm -rf "$tmp"
  return 0
}

# ---- seat documents BEFORE the preflight (#1250) ---------------------------------------------
# A FRESH HOST COULD NOT INSTALL FROM THE TIMER. Since #959 a seat's gate refuses every act without
# its rendered projection ($HESTIA_HOME/seats/<seat>.env, `config.unbacked`), and the preflight
# probes the candidate gates under the seat's projection -- re-pointed into a throwaway home, #1171
# -- or, when there is none, under no projection at all, which is that seat's truth: refused. The
# only thing that WROTE the projections was tools/seed_seat_config.py, run at the END of
# install-members.sh (#1186) -- after this preflight had already refused the install that would have
# run it. So the first-ever cycle on a new machine refused, every later cycle refused identically,
# and "no timer cycle repairs a preflight verdict" (measured: tools/upgrade_path_test.py's
# fresh-host arm, `FAILED(gate refuses a benign read)` on main 7e901d3c).
#
# The seeder runs here, from the candidate checkout, BEFORE the preflight, in the same mode the
# installer runs it (--add-missing): idempotent, it writes only the installed seats the vault does
# not declare, never modifies an operator's document, and grants nothing (no role, no scope -- it
# writes layout and the society facts, and the daemon re-checks absence under its own lock). The
# preflight is NOT weakened: it still probes every gate under the projection the seat will load
# after this install, which is now the real one, rendered by the daemon from the vault, re-pointed
# at the candidate engine exactly as on any configured host. A seeder that cannot run (no operator
# key, no Ed25519 backend, no workspace) leaves the seat unbacked and the preflight refuses as
# before; `seats=` names which.
#
# It is an OPERATOR act (it signs with $HESTIA_HOME/operator.key), so like the installer it does
# not run inside a governed session. HESTIA_DEPLOY_SEED_SEATS=0 switches it off. Never fatal.
seats="not-run"
seed_seats() {
  local seeder="$DEPLOY_ROOT/hestia/tools/seed_seat_config.py" out rc=0 last
  [ "${HESTIA_DEPLOY_SEED_SEATS:-1}" = "1" ] || { seats="skipped(HESTIA_DEPLOY_SEED_SEATS=0)"; return 0; }
  if [ -n "${CLAUDECODE:-}" ] || [ -n "${HESTIA_ROLE:-}" ]; then
    seats="refused(governed session)"; return 0
  fi
  [ -f "$seeder" ] || { seats="skipped(no seeder in the checkout)"; return 0; }
  [ -f "$HESTIA_HOME/operator.key" ] || { seats="skipped(no operator key in HESTIA_HOME)"; return 0; }
  # `|| rc=$?`: under set -e an assignment whose substitution fails would end the cycle here.
  out="$(HESTIA_HOME="$HESTIA_HOME" python3 "$seeder" --add-missing --apply 2>&1)" || rc=$?
  printf '%s\n' "$out" | sed 's/^/  seed-seats: /' >>"$LOG"
  last="$(printf '%s\n' "$out" | grep -v '^[[:space:]]*$' | tail -n 1 | cut -c1-160 || true)"
  if [ "$rc" != 0 ]; then
    seats="FAILED(rc=$rc: $last)"
  elif printf '%s\n' "$out" | grep -q '^Seeded '; then
    seats="ok(added)"
  elif printf '%s\n' "$out" | grep -q 'EVERY INSTALLED SEAT HAS A DOCUMENT'; then
    seats="ok(complete)"
  else
    seats="ok($last)"
  fi
  case "$seats" in ok\(complete\)) ;; *) log "seats: $seats" ;; esac
  return 0
}

# Sets $hooks. A function because --hooks-only needs the same path: a cycle that deployed the
# binary and then failed the manifest leaves the box reading STALE, and nothing retries it —
# the next cycle sees a current binary, logs CURRENT and exits before reaching here.
install_hooks() {
  local sh
  hooks="skipped"
  [ "${HESTIA_DEPLOY_HOOKS:-1}" = "1" ] || return 0
  # The preflight guards the MEMBERS' install only, never the daemon. A seat that fails it has a
  # gate that cannot answer or one registered where a pull can swap it; installing more gate onto
  # that box is the one act that makes it worse, and the daemon is not the thing that locks a
  # seat out. So the binary still deploys, this step does not, and the cycle exits loud.
  # The seat documents first: the preflight probes each gate under its seat's projection (#1250).
  seed_seats
  preflight_gate
  case "$preflight" in
    FAILED*) hooks="refused($preflight)"
             log "REFUSED members' install: $preflight — the daemon deploy stands; see deploy/from-main/README.md 'preflight'"
             return 0 ;;
    ok) ;;
    *) log "preflight $preflight" ;;
  esac
  [ -x "$DEPLOY_ROOT/hestia/deploy/install-members.sh" ] || { hooks="skipped(no installer)"; return 0; }
  if ! sh="$(bash4)"; then
    if [ -n "${HESTIA_BASH:-}" ]; then
      hooks="skipped(HESTIA_BASH not bash>=4)"
      log "WARN HESTIA_BASH=$HESTIA_BASH is bash $(bash_major "$HESTIA_BASH") (0 = not executable or not a bash); need >=4. A pin is honoured or refused, never replaced: fix it, or unset it to search PATH. Until then the manifest cannot be written."
    else
      hooks="skipped(no bash>=4)"
      log "WARN install-members.sh needs bash>=4 (declare -A, mapfile); the newest here is $(bash --version 2>/dev/null | head -1). Install one (macOS: brew install bash) or point HESTIA_BASH at it; until then the manifest cannot be written and the dashboard reads unknown."
    fi
    return 0
  fi
  if HESTIA_HOME="$HESTIA_HOME" "$sh" "$DEPLOY_ROOT/hestia/deploy/install-members.sh" >>"$LOG" 2>&1; then
    hooks="ok"
    # rc=0 from the installer is NOT evidence the manifest was written. It has two documented
    # paths that write nothing and exit 0 on purpose (no member registered on this host;
    # DRY_RUN=1), each correct in itself: "a box may legitimately host no member, but it must
    # not silently write an authority file claiming a deployment that did not happen". Reading
    # that rc=0 as "manifest now current" broke the promise one layer up: mcnugget, 2026-08-28,
    # under a REAL launchd timer with no member registered in HOME — `manifest-repair hooks=ok`,
    # rc=0, twice, and no current-build.json. Every 4h, forever, green. So the manifest gets the
    # same post-condition the binary already has (`same_build "$newv" "$target" || die`): check the
    # file this value is named for, not the exit code of the thing that was supposed to write it.
    local after
    after="$(manifest_build_id)"
    if ! same_build "$after" "$target"; then
      hooks="FAILED(installer rc=0, manifest '${after:-none}')"
    elif registration_drift; then
      hooks="FAILED(installer rc=0, registration drift persists)"
    elif [ "$registration_drift_status" != "current" ]; then
      hooks="FAILED(registration drift $registration_drift_status)"
    fi
  else
    rc=$?
    # daemon is up; the manifest was not rewritten, so it now reads stale. rc=3 is the one exit
    # the installer reserves: its own gate refusing to run inside a governed session (CLAUDECODE
    # / HESTIA_ROLE set, no operator ack). That is the governance surface WORKING, not an install
    # broken, and it is not repaired by "fixing the cause" — only by a party that is not a
    # session: the timer, or an operator shell. Spelled apart so the log says which happened
    # (mcnugget, 2026-08-27: an agent-run --hooks-only on that seat produced FAILED(rc=3) twice,
    # indistinguishable from a broken install, and the tail told the agent to do it again).
    case "$rc" in
      3) hooks="refused(governed session)" ;;
      *) hooks="FAILED(rc=$rc)" ;;
    esac
  fi
}

# ---- the agent-atlas sibling: OPTIONAL, which web4 is not ------------------------------------
# web4 is a build input, so its absence is a `die`. The atlas is what the agent inventory
# ENUMERATES against, and discovery must never be able to stop a daemon deploy -- so every
# failure here sets `atlas` to a word that says what happened and returns 0.
#
# WHY THE DEPLOY KEEPS ITS OWN CLONE. The inventory used to read <workspace>/agent-atlas and
# nothing else, and the only way a machine had one was for somebody to remember to clone it.
# McNugget ran two months on the narrower fallback enumeration because nobody had (measured
# 2026-09-19). Pinning that WORKING clone from here is not the fix: seats add descriptors to
# it, and a tool that hard-resets a tree people commit to is how ten raising sessions were
# lost on that same seat. This clone is touched by nothing else, which is what makes the
# reset below safe. Pinned by deploy/agent-atlas.pin so the universe a seat enumerates
# against changes when hestia main says so, not when a registry commit happens to land.
ATLAS_URL="${HESTIA_ATLAS_URL:-https://github.com/dp-web4/agent-atlas.git}"
atlas="none"
sync_atlas() {
  local dir="$DEPLOY_ROOT/agent-atlas" want
  if [ ! -d "$dir/.git" ]; then
    git clone -q "$ATLAS_URL" "$dir" >>"$LOG" 2>&1 || { atlas="unavailable(clone failed)"; return 0; }
  fi
  if ! git -C "$dir" fetch -q origin >>"$LOG" 2>&1; then
    atlas="$(git -C "$dir" rev-parse --short HEAD 2>/dev/null || echo unknown)(stale: fetch failed)"; return 0
  fi
  # ONE process, no pipeline, and only if the file is there. The first draft of this line was
  # `grep ... "$pin" 2>/dev/null | head -1`: on a checkout with no pin file grep exits 2, the
  # script is `set -euo pipefail`, and the WHOLE DEPLOY died silently with rc=2 -- from inside
  # the one function whose stated purpose is that it can never stop a deploy. Caught by
  # running it (McNugget, 2026-09-19), not by reading it. `sed ... p; q` prints the first
  # line that is not blank or a comment and stops, so there is no reader to SIGPIPE either.
  local pinf="$DEPLOY_ROOT/hestia/deploy/agent-atlas.pin"
  want=""
  if [ -f "$pinf" ]; then want="$(sed -nE '/^[[:space:]]*(#|$)/d; p; q' "$pinf" 2>/dev/null || true)"; fi
  if [ -n "$want" ]; then
    git -C "$dir" reset -q --hard "$want" >>"$LOG" 2>&1 || { atlas="unpinned(pin ${want:0:9} is not in the clone)"; return 0; }
  else
    git -C "$dir" reset -q --hard origin/main >>"$LOG" 2>&1 || { atlas="unavailable(reset failed)"; return 0; }
  fi
  git -C "$dir" clean -qfd
  atlas="$(git -C "$dir" rev-parse --short HEAD)${want:+(pinned)}"
}

# ---- the agent inventory: installed by the thing that installs things ----------------------
# plugins/agent-inventory/install.sh has existed since 2026-07-26 with all three triggers
# (SessionStart, PATH, hourly unit), and NOTHING RAN IT. The daemon's /api/agents looks for
# ~/.local/bin/hestia-agent-inventory, which this deploy never created, so on every seat
# where nobody had installed it by hand the dashboard's discovery answered UNKNOWN and its
# governance dots had nothing to draw from (McNugget, 2026-09-19). Same shape as SAGE's
# update_fleet_models.py: built, correct, and wired to nothing.
#
# REFUSES INSIDE A GOVERNED SESSION, by the members' installer's own test. It writes a
# SessionStart hook into the harness config, and a session that edits the config of the
# harness it runs in is the thing rule 0 exists to stop. The timer is not a session.
#
# THE POST-CONDITION IS THE BYTES, NOT THE EXIT CODE -- the rule `install_hooks` learned the
# hard way. The wrapper runs a COPY ($bin.py), so an installed inventory can go stale while
# the checkout moves on; `cmp` against the checkout is the only thing that says it did not.
inventory=""
install_inventory() {
  if [ "${SYSTEM_MODE:-0}" = 1 ]; then
    inventory="skipped(system mode: the inventory still installs as a user unit; #1763)"
    log "inventory: $inventory"
    return 0
  fi
  inventory="skipped"
  [ "${HESTIA_DEPLOY_INVENTORY:-1}" = "1" ] || { inventory="skipped(HESTIA_DEPLOY_INVENTORY=0)"; return 0; }
  if [ -n "${CLAUDECODE:-}" ] || [ -n "${HESTIA_ROLE:-}" ]; then
    inventory="refused(governed session)"; return 0
  fi
  local src="$DEPLOY_ROOT/hestia/plugins/agent-inventory" bin="$HOME/.local/bin/hestia-agent-inventory"
  local at="$DEPLOY_ROOT/agent-atlas/talk-to" enum
  [ -f "$src/install.sh" ] || { inventory="skipped(no installer in the checkout)"; return 0; }
  # No guess. Without it install.sh derives the workspace from `git --git-common-dir`, which
  # from THIS checkout is ~/.hestia/deploy -- a directory with no harness plugins a seat uses
  # and no working repos, pinned into three triggers as if somebody had chosen it.
  [ -n "${HESTIA_WORKSPACE:-}" ] || { inventory="skipped(no HESTIA_WORKSPACE in the deploy unit)"; return 0; }
  # Set but not a directory: an unrendered template placeholder, a typo, or an unmounted
  # volume. install.sh would pin it regardless, and every trigger would then answer UNKNOWN
  # about a place that is not there.
  [ -d "$HESTIA_WORKSPACE" ] || { inventory="skipped(HESTIA_WORKSPACE is not a directory)"; return 0; }
  [ -d "$at" ] || at=""
  # Current means the WHOLE installed surface is this checkout's, not just inventory.py: the
  # wrapper body, the launchd plist / systemd unit and the SessionStart registration are all
  # written by install.sh, and a fix to any of them changes no byte of inventory.py (GPT,
  # PR #1071 review). install.sh copies itself to $bin.installed-by as its LAST act, after
  # every trigger surface, and removes that copy as its first -- so a matching copy means
  # "this installer ran here, to the end". cmp, not a digest: no sha tool to go missing.
  # And the INPUTS it ran with, which install.sh records in $bin.installed-with: the same
  # installer run for another workspace writes a different surface. This was a grep for the
  # atlas pin in the wrapper and nothing for the workspace, so a HESTIA_WORKSPACE corrected
  # in the deploy unit answered ok(current) forever while every trigger kept the old pin --
  # they do not inherit this unit's environment (cbp, PR #1071 post-merge review, measured on
  # this file's own harness). The printf must stay byte-identical to install.sh's;
  # inventory_step_test.py holds the pair together.
  if [ -f "$bin.py" ] && cmp -s "$src/inventory.py" "$bin.py" \
     && cmp -s "$src/install.sh" "$bin.installed-by" \
     && printf 'workspace=%s\natlas=%s\n' "$HESTIA_WORKSPACE" "$at" | cmp -s - "$bin.installed-with"; then
    inventory="ok(current)"; return 0
  fi
  if HESTIA_WORKSPACE="$HESTIA_WORKSPACE" HESTIA_ATLAS_DIR="$at" bash "$src/install.sh" >>"$LOG" 2>&1; then
    if ! cmp -s "$src/inventory.py" "$bin.py"; then
      inventory="FAILED(installer rc=0, but the installed copy is not the checkout's)"
    elif ! cmp -s "$src/install.sh" "$bin.installed-by"; then
      inventory="FAILED(installer rc=0, but it did not record finishing: no current .installed-by)"
    elif ! printf 'workspace=%s\natlas=%s\n' "$HESTIA_WORKSPACE" "$at" | cmp -s - "$bin.installed-with"; then
      # Without this an installer that records other inputs than it was given reinstalls
      # every cycle and says ok every time.
      inventory="FAILED(installer rc=0, but .installed-with does not record the inputs it was given)"
    else
      # `|| true`: a report with no such key makes grep exit 1, pipefail makes that the
      # substitution's status, and `set -e` would end the deploy over a missing label.
      enum="$("$bin" --no-witness --json 2>/dev/null | grep -oE '"agent_enumeration": *"[^"]+"' | cut -d'"' -f4 || true)"
      inventory="ok(${enum:-enumeration unreadable})"
    fi
  else
    inventory="FAILED(rc=$?)"
  fi
}

# THE MEMBER MESH'S WATCHERS (#1373). dp, 2026-10-23: the mesh is "a standard part of what hestia does,
# fleet-wide, and installation should be automatic". The members' install above now installs each member's
# mesh hooks from its template, like any other hook (delivery into a live session). This step installs what
# wakes or reports to a member between sessions: one systemd user unit per member registered on this host,
# written by plugins/member-mesh/install-watchers.sh from THIS checkout. Firing a headless CLI stays an
# operator act per member ($HESTIA_HOME/mesh-fire.d/<member>); the default unit is print-only.
# The same contract as the inventory: never stops a deploy, refuses inside a governed session (it writes and
# starts units for the very seats such a session belongs to), and records what is RUNNING, read back from
# systemd, not the installer's exit code. Thor ran this deploy every 4 h with no watcher and no mesh hook for
# weeks, and no line anywhere said so; `mesh=` on every DEPLOYED/CURRENT line is that line.
mesh=""
install_mesh() {
  if [ "${SYSTEM_MODE:-0}" = 1 ]; then
    mesh="skipped(system mode: mesh watchers are user units ordered after a user daemon; #1763)"
    log "mesh: $mesh"
    return 0
  fi
  mesh="skipped"
  [ "${HESTIA_DEPLOY_MESH:-1}" = "1" ] || { mesh="skipped(HESTIA_DEPLOY_MESH=0)"; return 0; }
  if [ -n "${CLAUDECODE:-}" ] || [ -n "${HESTIA_ROLE:-}" ]; then
    mesh="refused(governed session)"; return 0
  fi
  local src="$DEPLOY_ROOT/hestia/plugins/member-mesh/install-watchers.sh" out rc=0
  [ -f "$src" ] || { mesh="skipped(no installer in the checkout)"; return 0; }
  # `|| rc=$?`: under `set -euo pipefail` a dying installer makes the pipeline's status the assignment's, and
  # without the guard that ends the WHOLE deploy (the inventory step's first draft, inventory_step_test.py). The
  # installer exits 0 by contract, so any other status means it did not finish: its last line is not a summary.
  out="$(HESTIA_HOME="$HESTIA_HOME" HESTIA_WORKSPACE="${HESTIA_WORKSPACE:-}" bash "$src" 2>>"$LOG" | tee -a "$LOG" | tail -1)" || rc=$?
  [ "$rc" = "0" ] || { mesh="FAILED(install-watchers.sh rc=$rc)"; return 0; }
  case "$out" in
    "mesh:"*) mesh="$(printf '%s' "${out#mesh:}" | sed -e 's/^ *//' -e 's/ /,/g')"; mesh="${mesh:-none}" ;;
    *)        mesh="FAILED(no summary line from install-watchers.sh)" ;;
  esac
}

# THE OPERATOR'S STEPS AFTER A DEPLOY, NOT HESTIA'S (cbp-claude, 2026-10-22). Some state on a
# box is derived from the deployed build and is not hestia's to know about. On CBP the beings
# read their law from a read-only snapshot of the deployed source (SAGE
# scripts/governance_snapshot.sh). Nothing refreshed it at a deploy, so for 45 minutes after
# #1362 deployed the being's only readable copy of its law was the build before the one judging
# it, and it read that as "the fix is not in place". Each executable in
# $HESTIA_HOME/post-deploy.d runs, in name order, after the members' install, with the build in
# HESTIA_DEPLOYED_BUILD and this deploy's own clone, already at that build, in HESTIA_DEPLOY_SRC.
# A step that needs hestia's source reads THAT clone, not the shared workspace checkout: members can
# write the checkout's .git/config, and git runs commands it names (core.fsmonitor, core.sshCommand,
# a hooksPath hook), so a step running git there would run a member's command with the deploy's
# privileges (SAGE governance_snapshot.sh, which refuses that fallback). The same contract as the inventory: a step may fail in any way, and
# never stops a deploy. Steps run on CURRENT cycles too, so a step that failed is retried by the
# next timer run; a step must therefore be idempotent.
#
# WHAT RUNS IS WHAT ONLY THE OPERATOR COULD HAVE PUT THERE (Nova's hold on #1368). This runs code
# with the deploy's privileges, so the trust boundary is the directory, checked on the RESOLVED
# path, not the name in the listing:
#   - $HESTIA_HOME and post-deploy.d are owned by this user and not group/world writable, and
#     post-deploy.d is not itself a symlink; otherwise nothing runs (refused(...)).
#   - a step's realpath must be a regular file DIRECTLY in post-deploy.d, owned by this user and
#     not group/world writable. A symlink out of the directory is skipped ("escapes"), always:
#     a link into a repo a governed member can write (SAGE is one) would let that member choose
#     what the deploy runs. The operator installs a COPY (install -m 0755); there is no allowlist.
#   - the checked path is the one executed, stdin is /dev/null and output goes to the log FILE
#     (no pipe a lingering grandchild could hold open), and the step is bounded by timeout(1)
#     with a kill after the grace period, where timeout(1) exists.
post_deploy=""

# The resolved path, portably (GNU/BSD realpath, then readlink -f, then python3); empty on failure.
_post_deploy_real() {
  realpath "$1" 2>/dev/null || readlink -f "$1" 2>/dev/null \
    || python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$1" 2>/dev/null || true
}

# Owned by this user and writable by no one else. -perm -g+w / -o+w, not /022: BSD find has no
# `/`. `|| true`: find on a vanished path exits 1, and `set -e` would end the deploy over it.
_post_deploy_operator_only() {
  [ -n "$1" ] && [ -O "$1" ] \
    && [ -z "$(find "$1" -maxdepth 0 \( -perm -g+w -o -perm -o+w \) 2>/dev/null || true)" ]
}

run_post_deploy() {
  if [ "${SYSTEM_MODE:-0}" = 1 ]; then
    post_deploy="skipped(system mode)"
    log "post-deploy: $post_deploy"
    return 0
  fi
  post_deploy="none"
  [ "${HESTIA_DEPLOY_POST:-1}" = "1" ] || { post_deploy="skipped(HESTIA_DEPLOY_POST=0)"; return 0; }
  if [ -n "${CLAUDECODE:-}" ] || [ -n "${HESTIA_ROLE:-}" ]; then
    post_deploy="refused(governed session)"; return 0
  fi
  local dir="$HESTIA_HOME/post-deploy.d" rdir f real name rc ok=0 bad=0 bound=()
  [ -d "$dir" ] || return 0
  rdir="$(_post_deploy_real "$dir")"
  if [ -L "$dir" ] || ! _post_deploy_operator_only "$rdir" \
      || ! _post_deploy_operator_only "$(_post_deploy_real "$HESTIA_HOME")"; then
    log "WARN post-deploy: refused, nothing run: $dir (or $HESTIA_HOME) is a symlink, not owned by this user, or group/world-writable"
    post_deploy="refused(post-deploy.d not operator-only)"; return 0
  fi
  # Bounded where timeout(1) exists, as the gate probes are; stock macOS has none. -k sends KILL
  # after the grace period to a step that ignores TERM (GNU and busybox both take -k).
  if command -v timeout >/dev/null 2>&1; then
    if timeout -k 1 5 true >/dev/null 2>&1; then
      bound=(timeout -k "${POST_DEPLOY_KILL_SECS:-10}" "${POST_DEPLOY_SECS:-300}")
    else
      bound=(timeout "${POST_DEPLOY_SECS:-300}")
    fi
  fi
  for f in "$dir"/*; do
    [ -f "$f" ] && [ -x "$f" ] || continue          # not a step: a README, a dir, a dangling link
    name="$(basename "$f")"
    real="$(_post_deploy_real "$f")"
    if [ -z "$real" ] || [ "$(dirname "$real")" != "$rdir" ]; then
      log "WARN post-deploy: skipped $name (escapes post-deploy.d: resolves to ${real:-nothing}); install a copy instead"
      bad=$((bad + 1)); continue
    fi
    if [ ! -f "$real" ] || ! _post_deploy_operator_only "$real"; then
      log "WARN post-deploy: skipped $name (not a regular file owned by this user alone)"
      bad=$((bad + 1)); continue
    fi
    rc=0
    HESTIA_DEPLOYED_BUILD="$1" HESTIA_DEPLOY_SRC="$DEPLOY_ROOT/hestia" \
      ${bound[@]+"${bound[@]}"} "$real" </dev/null >>"$LOG" 2>&1 || rc=$?
    if [ "$rc" -eq 0 ]; then
      ok=$((ok + 1))
    elif [ ${#bound[@]} -gt 0 ] && { [ "$rc" -eq 124 ] || [ "$rc" -eq 137 ]; }; then
      log "WARN post-deploy: $name timed out after ${POST_DEPLOY_SECS:-300}s (rc=$rc)"
      bad=$((bad + 1))
    else
      log "WARN post-deploy: $name exited $rc"
      bad=$((bad + 1))
    fi
  done
  [ $((ok + bad)) -eq 0 ] || post_deploy="ok=$ok failed=$bad"
}

# The manifest the members' installer writes; empty when it is absent or unreadable. The
# -r guard is load-bearing under `set -e -o pipefail`: sed on a missing file exits 2, and
# that took the whole cycle down at rc=2 with no log line at all (measured, 2026-08-28,
# first run of the repair path on CBP) — the wordless-exit class this script exists to end.
manifest_build_id() {
  [ -r "$HESTIA_HOME/current-build.json" ] || return 0
  sed -n 's/.*"build_id"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$HESTIA_HOME/current-build.json" | head -1
}

# #1097A: build_id equality says nothing about where the harness actually points. The registrar's
# dry run compares owned lines with the rendered templates, then the manifest's declared hook
# paths with the actual registrations. Return 0 for repairable drift, 1 for current, and 2 when
# comparison failed or only foreign gaps remain; an install is not a repair for those gaps.
registration_drift() {
  local out comparison rc=0 comparison_rc=0
  registration_drift_status="unmeasured"
  out="$(DRY_RUN=1 HESTIA_HOME="$HESTIA_HOME" python3 "$DEPLOY_ROOT/hestia/deploy/register-members.py" --home "$HOME" 2>&1)" || rc=$?
  case "$rc" in
    0|8|9|10)
      if grep -Eq 'would [^:]+: would (add|rewrite|remove|ensure) ' <<<"$out"; then
        registration_drift_status="drift"
        printf '%s\n' "$out" | sed 's/^/  registration-drift: /' >>"$LOG"
        return 0
      fi ;;
    *)
      registration_drift_status="unmeasured(rc=$rc)"
      printf '%s\n' "$out" | sed 's/^/  registration-drift: /' >>"$LOG"
      printf '%s\n' "  registration-drift: $registration_drift_status" >>"$LOG"
      return 2 ;;
  esac
  if [ "$rc" != 0 ]; then
    case "$rc" in
      9)
        registration_drift_status="drift(rc=$rc)"
        printf '%s\n' "$out" | sed 's/^/  registration-drift: /' >>"$LOG"
        return 0 ;;
      8|10)
        registration_drift_status="unmeasured(foreign rc=$rc)"
        printf '%s\n' "$out" | sed 's/^/  registration-drift: /' >>"$LOG"
        return 2 ;;
    esac
  fi
  comparison="$(python3 - "$DEPLOY_ROOT/hestia" "$HOME" "$HESTIA_HOME/current-build.json" "$HESTIA_HOME" <<'PY'
import importlib.util
import json
import os
import sys

repo, home, manifest_path, authority_home = sys.argv[1:5]

def answer(status):
    print(status)
    raise SystemExit(0)

try:
    spec = importlib.util.spec_from_file_location(
        "registration_manifest_compare", os.path.join(repo, "deploy", "register-members.py"))
    registrar = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(registrar)
    with open(manifest_path, encoding="utf-8") as fh:
        members = json.load(fh).get("members")
    if not isinstance(members, list):
        answer("unmeasured(manifest members missing)")
except Exception:
    answer("unmeasured(manifest or registrar unreadable)")

for row in members:
    if not isinstance(row, dict) or not isinstance(row.get("member"), str):
        answer("unmeasured(manifest member invalid)")
    member = row["member"]
    try:
        with open(os.path.join(repo, "plugins", member, "expects.json"), encoding="utf-8") as fh:
            install = json.load(fh).get("install") or {}
        with open(os.path.join(repo, "plugins", member, "hooks", "hooks.json"), encoding="utf-8") as fh:
            template = json.load(fh)
        loaded = registrar._load(member, install, template, home,
                                 env=dict(os.environ, HESTIA_HOME=authority_home),
                                 source=os.path.join(repo, "plugins", member))
    except Exception:
        answer(f"unmeasured({member} registration unreadable)")
    if not isinstance(loaded, registrar.Loaded):
        answer(f"unmeasured({member} registration unavailable)")
    regs = registrar.index_hooks(loaded.hooks, loaded.layout == "flat")
    files = row.get("files")
    if not isinstance(files, list):
        answer(f"unmeasured({member} manifest files invalid)")
    declared_bases = {os.path.basename(rel) for rel in install.get("files", [])
                      if isinstance(rel, str)}
    by_base = {}
    for row in files:
        if isinstance(row, dict) and row.get("file"):
            by_base.setdefault(row["file"], []).append(row)
    for desired in loaded.desired:
        if not desired.base or not desired.target:
            continue
        recorded = by_base.get(desired.base, [])
        if not recorded:
            if desired.base in declared_bases:
                answer(f"drift({member}/{desired.base} absent from manifest)")
            continue
        for row in recorded:
            path = row.get("path")
            if not path:
                answer(f"unmeasured({member}/{desired.base} manifest path missing)")
            target = os.path.normpath(path)
            if not any(r.event == desired.event and r.base == desired.base
                       and os.path.normpath(r.target) == target for r in regs):
                answer(f"drift({member}/{desired.event}/{desired.base}: {target} is not registered)")
print("current")
PY
)" || comparison_rc=$?
  if [ "$comparison_rc" != 0 ]; then
    registration_drift_status="unmeasured(comparison rc=$comparison_rc)"
    printf '%s\n' "$comparison" | sed 's/^/  registration-drift: /' >>"$LOG"
    return 2
  fi
  case "$comparison" in
    drift*)
      registration_drift_status="drift(manifest registration)"
      printf '%s\n' "$comparison" | sed 's/^/  registration-drift: /' >>"$LOG"
      return 0 ;;
    current)
      registration_drift_status="current"
      return 1 ;;
    *)
      registration_drift_status="${comparison:-unmeasured(manifest comparison)}"
      printf '%s\n' "$comparison" | sed 's/^/  registration-drift: /' >>"$LOG"
      printf '%s\n' "  registration-drift: $registration_drift_status" >>"$LOG"
      return 2 ;;
  esac
}

# What a hooks value means for the exit code, and how the tail is worded. ONE table for the
# three places that end a cycle with a hooks value (DEPLOYED, CURRENT-with-repair, HOOKS-ONLY).
#   ok, or skipped by explicit HESTIA_DEPLOY_HOOKS=0            -> 0
#   refused(governed session)                                   -> 1, and the tail names the
#      constraint: the fix is not "fix the cause" but "run from a party that is not a session"
#   refused(FAILED(...))  [the preflight refused]               -> 1, and the tail must NOT
#      promise a repair: see below
#   FAILED(rc=N), skipped(no bash>=4), skipped(no installer),
#   skipped(HESTIA_BASH not bash>=4)                            -> 1, fix the cause first
#
# TWO PRODUCERS SHARE THE WORD "refused" AND THEY NEED OPPOSITE ADVICE (CBP, 2026-08-31).
# `refused(governed session)` is rc=3 from the installer and IS repaired by the next timer
# cycle — the timer is not a session. `refused(FAILED(...))` is install_hooks refusing on a
# preflight verdict, and the preflight sits on EVERY path into the members' install, the
# timer's and --hooks-only's alike, so it re-runs and refuses identically forever. The glob
# was `refused*`, written when rc=3 was the only producer; the preflight producer was added
# later and inherited a remedy naming a cause it had not hit and a repair that cannot happen.
# Measured, not theorised: CBP printed "the next timer cycle repairs it" on 7 consecutive
# cycles — every one since the rule-0 auditor landed — spanning 2026-08-30T03:18:27Z to
# 2026-08-31T03:18:26Z, while the members' surface stayed pinned at v0.0.4-516-gc991e12 and
# the daemon walked on to -529. The whole point of this script is that a cycle ends loud and says
# what to do; a tail that names the wrong cause is worse than silence, because it is followed.
#
# This is the third instance of the class this file has already fixed twice (rc=3 vs
# FAILED(rc=N); installer-rc=0 vs ok) — and the fix each time is the same shape: stop keying
# on a PREFIX that two causes happen to share, key on the cause.
hooks_repair_hint() {
  case "$hooks" in
    "refused(governed session)")
      printf '%s' "the members' installer refuses inside a governed session (CLAUDECODE/HESTIA_ROLE set); the next timer cycle repairs it, or run hestia-deploy --hooks-only from an operator shell" ;;
    "refused(FAILED(rule-0:"*)
      printf '%s' "the gate PREFLIGHT refused on rule 0 — an enforcing gate is registered inside a git worktree; the REFUSED line above names the registration. NO timer cycle and NO --hooks-only run repairs this: the preflight guards every path into the members' install and will refuse identically until the REGISTRATION moves out of the checkout. Check the harness settings for BOTH spellings — the hooks[].command entry and env.HESTIA_LEGACY_FALLBACK, which is a live decider whenever the daemon returns no verdict, not documentation. Moving it is an operator act by design: a governed session has no in-band route to it. HESTIA_DEPLOY_RULE0=warn keeps the seat cycling while the fix is queued" ;;
    "refused(FAILED("*)
      printf '%s' "the gate PREFLIGHT refused; the REFUSED line above names which check. NO timer cycle repairs a preflight verdict — it re-runs on every path into the members' install and refuses identically. Fix the cause it names, then hestia-deploy --hooks-only" ;;
    "unmeasured(registration drift)")
      printf '%s' "registration agreement could not be measured; the registrar lines above name the foreign or unreadable evidence. Reconcile that evidence first; an install is not a proven repair" ;;
    "FAILED(installer rc=0"*) printf '%s' "the installer exited 0 without writing the manifest; its own lines above say why (no member registered on this host, or DRY_RUN=1). Register a member, then hestia-deploy --hooks-only from an operator shell, or let the next timer cycle repair it" ;;
    *)        printf '%s' "fix the cause, then hestia-deploy --hooks-only (from an operator shell, or let the next timer cycle repair it)" ;;
  esac
}

# ---- --preflight: the check alone, before anything is taken ------------------------------
# Deliberately ahead of the lock and the hold: it builds nothing, installs nothing and restarts
# nothing, so a running cycle is no reason to refuse to ANSWER. That matters for the machines
# the STOP amendment is addressed to — a seat that suspects it is locked out should be able to
# ask while a cycle is in flight, and get the answer that decides whether to disarm.
#
# The home is created HERE and not only at the lock below, because the primary caller of this
# mode is a machine that has NOT adopted yet — the "before you arm" check. Measured: without
# this line `--preflight` on a seat with no ~/.hestia dies in `log`'s own `tee`, exit 1, which
# is indistinguishable from a preflight that ran and refused. A check whose failure to RUN
# looks like a finding is the same defect class as flock-absent-reads-as-SKIP, one file over.
if [ "$MODE" = "--preflight" ]; then
  mkdir -p "$HESTIA_HOME"
  preflight_gate
  log "PREFLIGHT $preflight"
  # This mode writes nothing, so it does not seed seat documents the way a timer cycle does
  # (seed_seats, #1250). On a box that has never been seeded the probes therefore run unbacked and
  # refuse `config.unbacked`; say so, so a fresh host's "before you arm" check is not read as the
  # verdict its first timer cycle will reach.
  case "$preflight" in
    FAILED*)
      if ! ls "$HESTIA_HOME"/seats/*.env >/dev/null 2>&1; then
        log "NOTE no seat projection exists under $HESTIA_HOME/seats yet. A timer cycle seeds the seat documents (tools/seed_seat_config.py --add-missing) BEFORE it runs this preflight; --preflight writes nothing and so probes the seats unbacked. If the probe lines above say config.unbacked, that is this box's state before its first cycle, not a gate defect."
      fi ;;
  esac
  case "$preflight" in FAILED*) exit 4 ;; *) exit 0 ;; esac
fi

# ---- one at a time -----------------------------------------------------------------------
# A lock primitive that is not there must never be indistinguishable from a lock that is held.
# `flock -n 9 || exit 0` on a seat without flock turned rc=127 "command not found" into a SKIP
# at rc=0 on every cycle, forever, with a log line that read like healthy mutual exclusion
# (mcnugget, measured before the fix: macOS ships no flock(1)).
mkdir -p "$HESTIA_HOME"
LOCKD="$HESTIA_HOME/deploy.lock.d"
take_lockd() {
  mkdir "$LOCKD" 2>/dev/null || return 1
  echo $$ >"$LOCKD/pid"
  LOCKD_OWNED=1
}
if command -v flock >/dev/null 2>&1; then
  exec 9>"$HESTIA_HOME/deploy.lock"
  flock -n 9 || { log "SKIP another deploy holds the lock ($HESTIA_HOME/deploy.lock)"; exit 0; }
elif ! take_lockd; then
  # mkdir is atomic everywhere; a holder killed without running its trap is reaped by pid.
  holder="$(cat "$LOCKD/pid" 2>/dev/null || true)"
  if [ -n "$holder" ] && kill -0 "$holder" 2>/dev/null; then
    log "SKIP another deploy holds the lock (pid $holder, $LOCKD)"; exit 0
  fi
  log "stale lock $LOCKD (holder '${holder:-unknown}' not running); reclaiming"
  rm -f "$LOCKD/pid"; rmdir "$LOCKD" 2>/dev/null || true
  take_lockd || { log "SKIP another deploy holds the lock ($LOCKD)"; exit 0; }
fi
trap cleanup_deploy EXIT

# ---- operator hold -----------------------------------------------------------------------
# A check builds nothing and restarts nothing, which is all a hold protects, so a hold does not
# stop it. Skipping it would leave the dashboard's "last checked" frozen for the hold's length.
if [ -e "$HOLD" ] && [ "$MODE" != "--check" ]; then
  age=$(( $(date +%s) - $(mtime_of "$HOLD") ))
  if [ "$age" -lt "$HOLD_MAX_SECS" ]; then
    if [ "$MODE" = full ] && read_update_request_id; then
      UPDATE_TARGET=""
      write_update_status held
      UPDATE_REQUEST_ID=""  # request remains queued; do not let EXIT call this success
    fi
    log "SKIP hold present (${age}s old, expires at ${HOLD_MAX_SECS}s): $(head -c 200 "$HOLD" | tr '\n' ' ')"
    exit 0
  fi
  log "hold present but expired (${age}s); proceeding"
fi

# ---- sync the deploy checkout and its sibling --------------------------------------------
[ "$MODE" = "--check" ] && write_check_result checking
[ -d "$DEPLOY_ROOT/hestia/.git" ] || die "no deploy checkout at $DEPLOY_ROOT/hestia (see README)"
[ -d "$DEPLOY_ROOT/web4/.git" ]   || die "no web4 sibling at $DEPLOY_ROOT/web4 (see README)"
# --force: a moved tag is otherwise never updated in an existing clone, and every identity
# this script reports (target, running, ondisk, build_id) is a `describe` string. Measured on
# mcnugget 2026-08-28: two clones at the same HEAD read v0.0.4-485 and v0.0.4-492 because one
# still held the pre-move v0.0.4. One rebuild the first time a seat catches up is the price of
# every seat agreeing on what a commit is called.
git -C "$DEPLOY_ROOT/hestia" fetch -q --tags --force origin || die "fetch hestia"
git -C "$DEPLOY_ROOT/hestia" reset -q --hard "origin/$BRANCH" || die "reset hestia"
git -C "$DEPLOY_ROOT/hestia" clean -qfd
git -C "$DEPLOY_ROOT/web4" fetch -q origin || die "fetch web4"
git -C "$DEPLOY_ROOT/web4" reset -q --hard origin/main || die "reset web4"
git -C "$DEPLOY_ROOT/web4" clean -qfd
sync_atlas

target="$(git -C "$DEPLOY_ROOT/hestia" describe --tags --match "$BUILD_TAG_MATCH" --always)"
target_sha="$(git -C "$DEPLOY_ROOT/hestia" rev-parse --short HEAD)"
web4_sha="$(git -C "$DEPLOY_ROOT/web4" rev-parse --short HEAD)"
running="$(running_version)"
ondisk="$("$BIN" --version 2>/dev/null | describe_of || true)"
log "target=$target ($target_sha, web4 $web4_sha, atlas $atlas) running=${running:-none} ondisk=${ondisk:-none} bin=$BIN"

# The answer to "is there an update?", recorded for the dashboard before anything else happens.
# A full cycle that goes on to deploy rewrites it as up-to-date once the new binary is live.
case "$MODE" in
  full|--check)
    if same_build "$running" "$target" && same_build "$ondisk" "$target"; then
      write_check_result up-to-date "$target"
    else
      write_check_result available "$target"
    fi ;;
esac

# Claim a dashboard request only now: lock and hold have both passed, and `target` is the
# supervisor's actual synced target rather than the old current-build authority record.
if [ "$MODE" = full ] && [ -r "$UPDATE_REQUEST" ]; then
  if read_update_request_id; then
    UPDATE_TARGET="$target"
    rm -f "$UPDATE_REQUEST"
    write_update_status running
    log "dashboard update request $UPDATE_REQUEST_ID claimed for $UPDATE_TARGET"
  else
    log "dashboard update request malformed; removing it rather than retrying forever"
    rm -f "$UPDATE_REQUEST"
  fi
fi

# The script keeps itself current from the checkout it deploys (units run the installed copy).
# BEFORE the BIN guard below, not after it: a guard that refuses wrongly must be fixable from
# main. When this ran after the guard, the daemon_exe bug (McNugget, 2026-09-29) could never
# heal itself: the installed copy died at the guard every cycle and never installed the fix.
# Updating the script deploys nothing; the guard still stands between it and the binary.
# Not on --check: a check installs nothing, this script included. The operator asked for a
# check that only checks, so a new script arrives with the next update, not the next check.
if [ "$MODE" != "--check" ] && [ -f "$DEPLOY_ROOT/hestia/deploy/from-main/hestia-deploy.sh" ] && \
   ! cmp -s "$DEPLOY_ROOT/hestia/deploy/from-main/hestia-deploy.sh" "$SELF_INSTALL"; then
  install -m 0755 "$DEPLOY_ROOT/hestia/deploy/from-main/hestia-deploy.sh" "$SELF_INSTALL.new" && \
    mv -f "$SELF_INSTALL.new" "$SELF_INSTALL" && log "self-updated $SELF_INSTALL from $target"
fi

# The update-check units arrive with the update that ships them. A box whose deploy units were
# installed before they existed would otherwise never get a scheduled check: install.sh is a
# once-per-box step. Linux user systemd only, and only where the deploy service itself is
# installed (the box opted in to the supervisor). The timer is enabled once, when it is first
# installed; an operator who turns it off later is not overridden by the next cycle.
install_check_units() {
  [ "$OS" = Linux ] || return 0
  command -v systemctl >/dev/null 2>&1 || return 0
  local unit_dir="$HOME/.config/systemd/user"   # where install.sh puts the units
  local src="$DEPLOY_ROOT/hestia/deploy/from-main" changed=0 fresh=0 u
  [ -f "$unit_dir/hestia-deploy.service" ] || return 0
  [ -f "$unit_dir/hestia-deploy-check.timer" ] || fresh=1
  for u in hestia-deploy-check.service hestia-deploy-check.timer; do
    [ -f "$src/$u" ] || return 0
    if ! cmp -s "$src/$u" "$unit_dir/$u"; then
      install -m 0644 "$src/$u" "$unit_dir/$u" || { log "WARN could not install $unit_dir/$u"; return 0; }
      changed=1
    fi
  done
  [ "$changed" = 1 ] || return 0
  systemctl --user daemon-reload || { log "WARN update-check units installed, daemon-reload failed"; return 0; }
  log "installed the update-check units from $target"
  if [ "$fresh" = 1 ]; then
    if systemctl --user enable --now hestia-deploy-check.timer >/dev/null 2>&1; then
      log "enabled hestia-deploy-check.timer: checks for an update every 4h, installs nothing"
    else
      log "WARN could not enable hestia-deploy-check.timer"
    fi
  fi
}
[ "$MODE" = full ] && install_check_units

# BIN must be the file the daemon execs. Otherwise one cycle installs to a path nothing
# launches, restarts the OLD binary, sees the old version, and "rolls back" a file nobody runs
# (mcnugget: default ~/.local/bin/hestia vs a launchd plist exec'ing /opt/homebrew/bin/hestia).
# This REFUSES rather than redirecting: a deploy to a path nobody chose is worse than a FAIL
# that names both paths.
[ -f "$BIN" ] || die "no daemon binary at $BIN; set HESTIA_BIN to the file the daemon execs"
exe="$(daemon_exe)"
case "$exe" in
  unreadable:*)
    die "the daemon ($UNIT, pid ${exe#unreadable:}) is running but $(id -un) cannot read its executable (it runs as another user); this deploy cannot verify BIN=$BIN. Run the deploy as the daemon's user, or use the root release step (#1788)" ;;
esac
if [ -n "$exe" ] && [ "$(canon "$exe")" != "$(canon "$BIN")" ]; then
  die "BIN=$BIN but the daemon ($UNIT / $LAUNCHD_LABEL) is executing $exe; set HESTIA_BIN to that path"
fi

# Recovery path for a cycle that deployed the binary and then failed the manifest: run the
# members' install from the SAME synced checkout, so build_id still matches by construction.
# The manifest's whole value is that build_id equals the binary's version BY CONSTRUCTION; a
# full cycle gets that for free by installing the hooks seconds after the binary. This mode
# runs later, against a checkout that has since been hard-reset to a main that may have MOVED
# — measured on mcnugget 2026-08-27, the first use of this flag wrote build_id
# v0.0.4-485-gc7ec7bd over a daemon running v0.0.4-484-gfb1c849, manufacturing the precise
# divergence the policy exists to remove. So it refuses unless the synced checkout is still
# exactly what is deployed, and says to run a full cycle instead.
if [ "$MODE" = "--hooks-only" ]; then
  if ! same_build "$running" "$target" || ! same_build "$ondisk" "$target"; then
    die "--hooks-only refuses: checkout is now '$target' but running='${running:-none}' ondisk='${ondisk:-none}'; a manifest written here would not match the binary. Run a full cycle."
  fi
  install_hooks
  install_inventory
  install_mesh
  log "HOOKS-ONLY $target hooks=$hooks inventory=$inventory mesh=$mesh seats=$seats"
  [ "$hooks" = "ok" ] || { log "manifest not written; $(hooks_repair_hint)"; exit 1; }
  exit 0
fi

if same_build "$running" "$target" && same_build "$ondisk" "$target"; then
  # A current binary with a stale manifest OR stale owned registration is a half deploy. Until
  # 2026-08-27 nothing retried the former; #1097A is the latter: a hook moved out of the worktree
  # left build_id equal, so this branch read CURRENT while the manifest named a path nothing
  # registered. The timer is not a governed session, so its CURRENT cycle repairs both. Full mode
  # only: --check reports, and HESTIA_DEPLOY_HOOKS=0 remains the explicit opt-out.
  manifest="$(manifest_build_id)"
  repair_reason=""
  if [ "$MODE" = "full" ] && [ "${HESTIA_DEPLOY_HOOKS:-1}" = "1" ]; then
    if ! same_build "$manifest" "$target"; then
      repair_reason="manifest says '${manifest:-none}'"
    elif registration_drift; then
      repair_reason="registration drift (registered hooks differ from the rendered templates)"
    elif [ "$registration_drift_status" != "current" ]; then
      hooks="unmeasured(registration drift)"
      registration_unmeasured=1
    fi
  fi
  if [ -n "$repair_reason" ]; then
    log "CURRENT $target but $repair_reason; re-running the members' install"
    install_hooks
    install_inventory
    install_mesh
    run_post_deploy "$target"
    log "CURRENT $target manifest-repair hooks=$hooks inventory=$inventory mesh=$mesh seats=$seats post_deploy=$post_deploy"
    case "$hooks" in
      ok) DEPLOY_COMPLETED=1; exit 0 ;;
      *)  log "HALF-DEPLOYED $target: binary current, $repair_reason (hooks=$hooks); $(hooks_repair_hint)"; exit 1 ;;
    esac
  fi
  # The ordinary cycle is where a stale inventory copy gets noticed: most cycles are this
  # one, and the inventory's source moves without the daemon's binary moving with it.
  if [ "$MODE" = "full" ]; then install_inventory; install_mesh; run_post_deploy "$target"; fi
  secret_hygiene
  if [ "${registration_unmeasured:-0}" = 1 ]; then
    log "HALF-DEPLOYED $target: binary and manifest current, registration drift $registration_drift_status; $(hooks_repair_hint)"
    exit 1
  fi
  log "CURRENT $target${inventory:+ inventory=$inventory}${mesh:+ mesh=$mesh}${post_deploy:+ post_deploy=$post_deploy}"
  DEPLOY_COMPLETED=1
  exit 0
fi
if [ "$MODE" = "--check" ]; then
  log "STALE running=${running:-none} ondisk=${ondisk:-none} target=$target"
  exit 3
fi

# ---- build ----------------------------------------------------------------------------------
log "build $target (release, target dir $CARGO_TARGET_DIR)"
if ! (cd "$DEPLOY_ROOT/hestia/core" && cargo build --release --locked -p hestia 2>&1 | tail -20 >&2); then
  die "cargo build"
fi
new="$CARGO_TARGET_DIR/release/hestia"
[ -x "$new" ] || die "no binary at $new"
newv="$("$new" --version | describe_of)"
same_build "$newv" "$target" || die "built binary describes itself as '$newv', checkout is '$target'"
log "built $newv in $(( $(date +%s) - T0 ))s"
[ "$MODE" = "--build-only" ] && { log "BUILD-ONLY done"; exit 0; }

# ---- system mode: stage for the root install step, install nothing (#1763 slice 2) -------------
# On a host where hestia runs as a system service, this account cannot install the binary, the
# engine or the gate entry files, and must not restart a unit it does not own. The cycle stops at a
# verified bundle and names the one reviewed root step that installs it. The root helper
# (deploy/system/hestia-system-install.py) is installed once by the operator, root-owned; no bundle
# can change it.
if [ "${SYSTEM_MODE:-0}" = 1 ]; then
  stage_out="$HESTIA_HOME/system-release"
  if [ -d "$stage_out/$newv" ]; then
    log "system: $newv already staged at $stage_out/$newv"
  else
    stage_log="$(python3 "$DEPLOY_ROOT/hestia/deploy/system/hestia-system-stage.py" \
      --repo "$DEPLOY_ROOT/hestia" --binary "$new" --out "$stage_out" --build "$newv" 2>&1)" \
      || die "system stage: $stage_log"
    printf '%s\n' "$stage_log" >> "$LOG"
  fi
  digest="$(sha256sum "$stage_out/$newv/MANIFEST.json" | cut -d' ' -f1)"
  log "STAGED $newv for the root step (manifest sha256 $digest). Nothing was installed or restarted."
  log "  review, then: sudo hestia-system-install $stage_out/$newv --expect $digest --apply"
  log "  then, as this account: HESTIA_DEPLOY_TARGET=system hestia-deploy --hooks-only (verifies the installed gates and registers members under $HESTIA_HOOKS_ROOT)"
  # Staged, not deployed: no completion latch, so no follow-up cycle re-enters, and the dashboard
  # request reads `staged` until the root step installs it.
  STAGED_ONLY=1
  exit 0
fi

# ---- install + restart, with rollback ---------------------------------------------------------
prev="$HESTIA_HOME/hestia.prev-$(date +%Y%m%d-%H%M%S)"
[ -f "$BIN" ] && cp -f "$BIN" "$prev"
install -m 0755 "$new" "$BIN.new" && mv -f "$BIN.new" "$BIN" || die "install $BIN"
log "installed $newv (previous saved as $(basename "$prev"))"

# Restore the saved binary and restart on it. Reached from a failed restart as well as from a
# daemon that came back on the wrong version; before, a failed restart died with the new file
# already in place and nothing put the old one back.
rollback() {
  log "$1; rolling back"
  if [ -f "$prev" ]; then
    install -m 0755 "$prev" "$BIN.new" && mv -f "$BIN.new" "$BIN"
    restart_daemon || true
    log "rolled back to $(basename "$prev"): running=$(running_version)"
  else
    log "no previous binary to roll back to"
  fi
  die "deploy $newv"
}
restart_daemon || rollback "restart failed ($RESTART_CMD)"

deadline=$(( $(date +%s) + READY_SECS ))
got=""
while [ "$(date +%s)" -lt "$deadline" ]; do
  got="$(running_version)"
  same_build "$got" "$newv" && break
  sleep 3
done
same_build "$got" "$newv" || rollback "daemon did not answer as $newv within ${READY_SECS}s (got '${got:-none}')"
log "daemon up on $newv after $(( $(date +%s) - T0 ))s"

# ---- members' governance surface, from the SAME checkout -----------------------------------------
install_hooks
install_inventory
install_mesh
run_post_deploy "$newv"

# ---- prune old backups (newest KEEP_BACKUPS stay) -----------------------------------------------------
ls -1t "$HESTIA_HOME"/hestia.prev-* 2>/dev/null | tail -n +"$(( KEEP_BACKUPS + 1 ))" | while read -r f; do
  rm -f -- "$f"
done

secret_hygiene
log "DEPLOYED ${running:-none} -> $newv (hestia $target_sha, web4 $web4_sha, atlas $atlas) hooks=$hooks inventory=$inventory mesh=$mesh seats=$seats post_deploy=$post_deploy in $(( $(date +%s) - T0 ))s"
# The new binary is live, so this box now runs the latest main: no update is available.
running="$newv"
write_check_result up-to-date "$target"

# A DEPLOYED line with hooks != ok is HALF a deploy: the binary is current, the manifest is not,
# and the dashboard reads stale (or unknown) until someone runs --hooks-only. Until 2026-08-27
# that half-deploy exited 0 — a line starting with the word DEPLOYED, a green unit, and the
# README's "nothing else exits 0 without deploying" quietly false (mcnugget: "either the hooks
# failure is fatal, or that sentence is not true"). It is fatal to the CYCLE, not to the binary:
# a rollback here would trade a current daemon for a stale one to repair a manifest, and the
# manifest is exactly what --hooks-only repairs. So the binary stays, the log line still says
# DEPLOYED (it is true), and the cycle exits 1 so the unit reads failed and the tail names why.
# The only hooks value that exits 0 without a manifest is the explicit opt-out
# (HESTIA_DEPLOY_HOOKS=0 -> hooks=skipped); an absent installer or an absent bash>=4 is a
# missing primitive, and a missing primitive does not read as a pass.
case "$hooks" in
  ok|skipped) DEPLOY_COMPLETED=1; exit 0 ;;
  *) log "HALF-DEPLOYED $newv: binary current, manifest not written (hooks=$hooks); $(hooks_repair_hint)"
     exit 1 ;;
esac
