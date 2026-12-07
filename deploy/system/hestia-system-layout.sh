#!/usr/bin/env bash
# hestia-system-layout: build the system-service layout from an operator's ~/.hestia (#1763).
#
# WHAT IT DOES. Copies the daemon's private state to /var/lib/hestia, builds the client tree
# that gates read at /opt/hestia, links the two, and installs the system unit. It COPIES: the
# old home is left exactly as it was, so the way back is to keep using it.
#
# WHAT IT DOES NOT DO. It never stops, starts, enables or disables a unit, never edits a harness
# registration, and never changes the vault. Those are the cutover, they are the operator's, and
# this script prints them at the end. No machine is cut over by running this.
#
# DEFAULT IS A PLAN. Without --apply it prints every step and changes nothing.
#
# Linux with systemd only. macOS (launchd, /usr/local/var, /var/run) is a separate slice.
#
# Usage:
#   hestia-system-layout.sh --from OPERATOR_HOME/.hestia --operator OP            # plan
#   sudo hestia-system-layout.sh --from OPERATOR_HOME/.hestia --operator OP --apply
#   hestia-system-layout.sh --from DIR --operator OP --destdir /tmp/x --apply   # staging, no root
#   hestia-system-layout.sh --from DIR --operator OP --tombstone [--apply]      # AFTER cutover
#   hestia-system-layout.sh --from DIR --operator OP --untombstone [--apply]    # the way back
#
# --tombstone is a cutover step, never part of building the layout. Once the system service is
# the authority, the copied state left in the old home is a second, frozen authority: a gate
# whose registration was missed keeps judging from stale projections, and the operator's CLI can
# open a vault and a chain that are no longer the vault and the chain. Tombstoning renames each
# moved entry to <name>.moved-to-system, so anything still pointed at the old home fails closed.
# It is one rename per entry and --untombstone reverses it.
#
# --destdir PREFIX builds the same tree under PREFIX and skips everything that needs root or
# touches the host (accounts, ownership, ACLs). It is what the test uses, and what a reviewer can
# run to look at the result.
set -euo pipefail

FROM="" OPERATOR="" DESTDIR="" APPLY=0 ALLOW_LIVE=0 MODE=layout
STATE=/var/lib/hestia CLIENT=/opt/hestia UNITDIR=/etc/systemd/system
BIND="127.0.0.1:7711"
SELF_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"

usage() { sed -n '2,33p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; }
die() { printf 'hestia-system-layout: FAIL %s\n' "$*" >&2; exit 1; }
say() { printf '%s\n' "$*"; }

while [ $# -gt 0 ]; do
  case "$1" in
    --from) FROM="${2:-}"; shift 2 ;;
    --operator) OPERATOR="${2:-}"; shift 2 ;;
    --destdir) DESTDIR="${2:-}"; shift 2 ;;
    --apply) APPLY=1; shift ;;
    --allow-live-copy) ALLOW_LIVE=1; shift ;;
    --tombstone) MODE=tombstone; shift ;;
    --untombstone) MODE=untombstone; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown argument: $1 (see --help)" ;;
  esac
done

[ -n "$FROM" ] || die "--from <the operator's hestia home> is required; there is no default"
[ -n "$OPERATOR" ] || die "--operator <account name> is required; there is no default"
[ -d "$FROM" ] || die "--from $FROM is not a directory"
[ -f "$FROM/vault.enc" ] || [ -f "$FROM/vault.enc.moved-to-system" ] || die "$FROM holds no vault.enc; this is not a hestia home"
case "$DESTDIR" in ""|/*) ;; *) die "--destdir must be an absolute path" ;; esac

HOST=1; [ -n "$DESTDIR" ] && HOST=0
if [ "$APPLY" = 1 ] && [ "$HOST" = 1 ] && [ "$MODE" = layout ] && [ "$(id -u)" != 0 ]; then
  die "--apply on the host needs root (accounts, ownership, /var/lib, /opt, /etc). Use --destdir to stage without root."
fi

S="$DESTDIR$STATE" C="$DESTDIR$CLIENT" U="$DESTDIR$UNITDIR"

# The three-way split (#1763). Anything in the old home that is on neither list stays where it
# is and is reported, so nothing moves by being forgotten.
STATE_ENTRIES=(vault.enc .passphrase .store-salt witness.db witness.db-wal witness.db-shm
               inbox.db inbox.db-wal inbox.db-shm caller-uids.json trust law peers.json
               router-memberships public-identity.json bypass current-build.json operator.key)
CLIENT_ENTRIES=(seats shared shared.builds telemetry endpoint)
OPERATOR_ENTRIES=(deploy deploy.log deploy.hold deploy.lock deploy.lock.d deploy-status.tsv
                  deploy-check.tsv deploy-update.request post-deploy.d mesh-fire.d)

in_list() { local x="$1"; shift; local e; for e in "$@"; do [ "$e" = "$x" ] && return 0; done; return 1; }

step() {  # step "<what>" cmd args...   prints always, runs under --apply
  local what="$1"; shift
  if [ "$APPLY" = 1 ]; then say "  do   $what"; "$@"; else say "  plan $what"; fi
}
host_step() {  # a step that only makes sense on the real host
  local what="$1"; shift
  if [ "$HOST" = 0 ]; then say "  skip $what   (--destdir)"; return 0; fi
  step "$what" "$@"
}

say "hestia-system-layout: $([ "$APPLY" = 1 ] && echo APPLY || echo PLAN)  mode=$MODE  from=$FROM  operator=$OPERATOR  destdir=${DESTDIR:-<host>}"

# What a tombstone covers: every entry this script copied out, EXCEPT operator.key. The operator's
# own tools and the dashboard sign-in still read that file from the operator's home (slice 4).
TOMB_SUFFIX=".moved-to-system"
tombstone_entries() {
  local e
  for e in "${STATE_ENTRIES[@]}" "${CLIENT_ENTRIES[@]}"; do
    [ "$e" = operator.key ] || printf '%s\n' "$e"
  done
}
if [ "$MODE" = tombstone ]; then
  # Never tombstone a home whose replacement is not there: that would leave no authority at all.
  [ -f "$S/vault.enc" ] || die "no vault at $S/vault.enc: the system layout is not built, so the old home is still the only authority and is not tombstoned"
  [ -d "$C/seats" ] || die "no $C/seats: the client tree is not built; refusing to tombstone"
  say "tombstone: every moved entry in $FROM becomes <name>$TOMB_SUFFIX"
  while IFS= read -r e; do
    if [ -e "$FROM/$e" ] || [ -L "$FROM/$e" ]; then
      step "rename $e -> $e$TOMB_SUFFIX" mv -T "$FROM/$e" "$FROM/$e$TOMB_SUFFIX"
    fi
  done < <(tombstone_entries)
  step "write $FROM/MOVED-TO-SYSTEM" sh -c 'printf "%s\n" "hestia runs as a system service. Its state is $2; gates read $3." "Entries named *$4 here are frozen copies. To go back: hestia-system-layout.sh --untombstone." > "$1/MOVED-TO-SYSTEM"' sh "$FROM" "$STATE" "$CLIENT" "$TOMB_SUFFIX"
  say "  kept operator.key   (the operator's tools and the dashboard sign-in read it here)"
  exit 0
fi
if [ "$MODE" = untombstone ]; then
  say "untombstone: every <name>$TOMB_SUFFIX in $FROM goes back to <name>"
  while IFS= read -r e; do
    if [ -e "$FROM/$e$TOMB_SUFFIX" ] || [ -L "$FROM/$e$TOMB_SUFFIX" ]; then
      [ -e "$FROM/$e" ] || [ -L "$FROM/$e" ] && die "$FROM/$e exists beside its tombstone; refusing to overwrite it"
      step "rename $e$TOMB_SUFFIX -> $e" mv -T "$FROM/$e$TOMB_SUFFIX" "$FROM/$e"
    fi
  done < <(tombstone_entries)
  step "remove $FROM/MOVED-TO-SYSTEM" rm -f "$FROM/MOVED-TO-SYSTEM"
  exit 0
fi

# A live daemon is writing witness.db. A copy taken underneath it can be torn, and a torn chain
# is the one thing this migration must not produce.
if [ "$HOST" = 1 ] && [ "$ALLOW_LIVE" = 0 ] && pgrep -x hestia >/dev/null 2>&1; then
  if [ "$APPLY" = 1 ]; then
    die "a hestia daemon is running. Stop it first (the copy of the chain must be taken at rest), or pass --allow-live-copy to build the layout now and re-copy the state at cutover."
  fi
  say "  NOTE a hestia daemon is running: --apply will refuse until it is stopped (or --allow-live-copy)."
fi

say "1. accounts"
host_step "system account 'hestia' (no login, home $STATE)" \
  sh -c 'getent passwd hestia >/dev/null || useradd --system --home-dir "$1" --shell /usr/sbin/nologin --user-group hestia' sh "$STATE"
host_step "group 'hestia-members' (accounts whose gates may append telemetry)" \
  sh -c "getent group hestia-members >/dev/null || groupadd --system hestia-members"
host_step "add operator '$OPERATOR' to hestia-members" usermod -a -G hestia-members "$OPERATOR"

say "2. daemon state -> $STATE (0700)"
step "mkdir $S" install -d -m 0700 "$S"
for e in "${STATE_ENTRIES[@]}"; do
  [ -e "$FROM/$e" ] || continue
  step "copy $e" cp -a "$FROM/$e" "$S/"
done

say "3. client tree -> $CLIENT (what a gate reads; its HESTIA_HOME)"
step "mkdir $C" install -d -m 0755 "$C"
step "mkdir $C/seats" install -d -m 2750 "$C/seats"
if [ -d "$FROM/seats" ]; then
  step "copy seat projections" sh -c 'cp -a "$1/seats/." "$2/seats/"' sh "$FROM" "$C"
fi
# 2750, group hestia-members: a projection is operator-authored environment with no secret
# filter, so it is not for every local account. Setgid, so a file the daemon renders (a temp file
# renamed into place) carries the group. Members can still read EACH OTHER's projections; a
# per-seat boundary needs the renderer to write per-seat directories (not in this slice).
step "seats/ is 2750 (the copy carries the old mode)" chmod 2750 "$C/seats"
step "mkdir $C/shared.builds" install -d -m 0755 "$C/shared.builds"
if [ -d "$FROM/shared.builds" ]; then
  step "copy shared.builds" sh -c 'cp -a "$1/shared.builds/." "$2/shared.builds/"' sh "$FROM" "$C"
fi
# The copy carries the operator's modes (a 0775 store under umask 0002), and the root install step
# refuses a store anyone but root can write (Nova's re-review of #1788). The copied engine trees
# lose group/other write too, for the gates that read them until the first release replaces them.
step "shared.builds/ is 0755, nothing in it group- or world-writable (the copy carries the old mode)" \
  sh -c 'chmod 0755 "$1/shared.builds" && chmod -R go-w "$1/shared.builds"' sh "$C"
if [ -L "$FROM/shared" ]; then
  # Keep the deploy's structure: `shared` is a link to one build. Re-point it inside the client
  # tree when it pointed inside the old home; otherwise copy what it resolves to.
  target="$(readlink "$FROM/shared")"
  case "$target" in
    "$FROM"/shared.builds/*) target="shared.builds/${target#"$FROM"/shared.builds/}" ;;
    shared.builds/*) ;;
    *) target="" ;;
  esac
  if [ -n "$target" ]; then
    step "link shared -> $target" ln -sfn "$target" "$C/shared"
  else
    step "copy shared (resolved)" cp -aL "$FROM/shared" "$C/shared"
  fi
elif [ -d "$FROM/shared" ]; then
  step "copy shared" cp -a "$FROM/shared" "$C/shared"
else
  say "  NOTE $FROM has no shared/: the engine is not installed there; the deploy will install it."
fi
step "mkdir $C/telemetry (setgid)" install -d -m 2775 "$C/telemetry"
if [ -d "$FROM/telemetry" ]; then
  step "copy telemetry" sh -c 'cp -a "$1/telemetry/." "$2/telemetry/"' sh "$FROM" "$C"
fi
step "telemetry/ is 2775 (the copy carries the old mode)" chmod 2775 "$C/telemetry"
# Static, because `serve` removes its endpoint file on shutdown and would delete a link.
step "write $C/endpoint" sh -c 'printf "%s" "http://$2/mcp" > "$1/endpoint" && chmod 0644 "$1/endpoint"' sh "$C" "$BIND"

say "4. links from the daemon's home into the client tree"
for e in seats shared shared.builds telemetry; do
  step "link $STATE/$e -> $CLIENT/$e" ln -sfn "$CLIENT/$e" "$S/$e"
done

say "5. ownership and access"
host_step "$STATE owned by hestia, 0700" sh -c 'chown -R hestia:hestia "$1" && chmod 0700 "$1"' sh "$STATE"
host_step "$CLIENT owned by root; seats/ by hestia, group hestia-members, no access for others" \
  sh -c 'chown -R root:root "$1" && chown -R hestia:hestia-members "$1/seats" && chmod 2750 "$1/seats" && find "$1/seats" -type f -exec chmod 0640 {} +' sh "$CLIENT"
host_step "add 'hestia' to hestia-members (it reads telemetry and owns seats/)" usermod -a -G hestia-members hestia
host_step "telemetry/ group hestia-members, new files group-writable by default ACL" \
  sh -c 'chgrp -R hestia-members "$1/telemetry" && chmod 2775 "$1/telemetry" && setfacl -m g:hestia-members:rwx,d:g:hestia-members:rw "$1/telemetry" && find "$1/telemetry" -type f -exec chmod 0664 {} +' sh "$CLIENT"

say "6. the unit"
step "install $UNITDIR/hestia.service" install -D -m 0644 "$SELF_DIR/hestia.service" "$U/hestia.service"
host_step "systemctl daemon-reload" systemctl daemon-reload

say "7. left in $FROM (the operator's; not moved)"
for p in "$FROM"/* "$FROM"/.[!.]*; do
  [ -e "$p" ] || [ -L "$p" ] || continue
  b="$(basename "$p")"
  if in_list "$b" "${STATE_ENTRIES[@]}" || in_list "$b" "${CLIENT_ENTRIES[@]}"; then continue; fi
  case "$b" in hestia.prev-*) say "  keep $b   (deploy rollback binary)"; continue ;; esac
  if in_list "$b" "${OPERATOR_ENTRIES[@]}"; then say "  keep $b"; else say "  keep $b   (UNCLASSIFIED: not on any list; look at it before cutover)"; fi
done

cat <<EOF

NOT DONE by this script. The cutover, in order, is the operator's:
  a. In the vault (Govern -> Runtime config), set the shared HESTIA_HOME to $CLIENT.
     A gate's HESTIA_HOME is the client tree; the loader checks the launcher's against the vault's.
  b. Stop the user unit:        systemctl --user disable --now hestia.service hestia-deploy.timer
  c. If the daemon was running during this copy, re-run this script with --apply now (state at rest).
  d. Install the binary:        install -m 0755 <built hestia> /usr/local/bin/hestia
  e. Start the system unit:     systemctl enable --now hestia.service
  f. Re-run the members' install so each registration line carries HESTIA_HOME=$CLIENT.
     Add every account that runs a gate to the group hestia-members (seats/ and telemetry/).
  g. Add each agent account's uid to $STATE/caller-uids.json (owned by hestia, 0600).
     THIS TAKES EFFECT ONLY FOR CALLERS ON THE UNIX SOCKET. $CLIENT/endpoint is the TCP address,
     and a TCP caller is 'asserted' whatever the map says. Until a seat's gate connects to
     /run/hestia/hestia.sock, separate accounts give filesystem separation and not caller identity.
  h. Tombstone the old home, so nothing can keep judging from the frozen copy:
       $0 --from $FROM --operator $OPERATOR --tombstone --apply
     Check first that no registration still names $FROM (a gate pointed there then refuses, loudly).
The way back: stop the system unit, --untombstone, restore the vault's HESTIA_HOME, start the user unit.
TWO SECRETS WERE COPIED and are now in two places until step h:
  .passphrase   the vault's unlock. Step h tombstones the old home's copy.
  operator.key  the daemon signs dashboard delegation grants with it (verifying needs only the
                law's public keys since #1763 slice 4a); the operator's tools and the dashboard
                sign-in read it from $FROM. It stays in both places after step h. No weaker than one
                uid holding both, and not the end state (#1763, slice 4b).
EOF
