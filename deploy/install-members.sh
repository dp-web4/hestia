#!/usr/bin/env bash
# Install every member's governance surface from this checkout, and record what was
# installed so the running daemon can prove it.
#
# WHY THIS EXISTS, in one line: the fleet had three one-off installers, two members with
# none, and nothing anywhere that wrote the deployment-authority file the dashboard reads —
# so "deployment: unknown" was the only value it could ever show.
#
# THE SHAPE (dp, 2026-08-07): "don't do for one, do for all. one at a time is how we drift.
# core lives as high up the hierarchy as possible, details decompose/recompose only as
# needed." So: the INVARIANTS live here, once. WHAT each member installs is DATA, in that
# member's own `expects.json`. Adding a member is a data edit, never another script.
#
# THE INVARIANTS, each of them learned from a defect:
#
#   1. DERIVE THE TARGET FROM THE REGISTRATION; NEVER ASSUME IT. The copy that ENFORCES is
#      by definition the one the harness invokes, so reading the invocation MEASURES the
#      deployment instead of trusting a note about it. A declared `dest` is a declared
#      value where an audited one is available — the same class as `merged != deployed`.
#      (Mechanism folded from #273, which this PR closed in favour of; dp's disposition on
#      that close asked for exactly this fold. Measured 2026-08-08, all four members:
#      claude-code, codex and kimi declared correctly — and `gemini` declared
#      `~/.gemini/hooks`, which DOES NOT EXIST, while its three hooks are registered and
#      enforcing from a `hestia-plugins` subtree. Under the declared reading this script
#      printed "SKIP gemini — member not installed on this host" about a fully installed,
#      currently-enforcing member. That is the invariant failing in its quiet direction:
#      not "a directory exists with nothing invoking it" but "nothing is at the declared
#      directory while something IS invoking, from elsewhere.")
#
#      COROLLARY — AN ABSENT REGISTRATION MEANS THE MEMBER IS NOT ON THIS BOX. Skip it,
#      never mkdir. Creating the directory fabricates a member that was never installed,
#      and the next audit reads the fabrication as a real deployment. (From
#      member-mesh/install.sh, the only pre-existing installer that gets this right.)
#      Skipping on the REGISTRATION rather than on the DIRECTORY is the sharper test: a
#      directory can exist with nothing invoking it, and — per gemini above — can be
#      absent while the member is fully live.
#
#   2. BACK UP BEFORE OVERWRITE. The running gate is the only copy of what is currently
#      enforcing; losing it loses the ability to answer "what changed?" after a bad deploy.
#
#   3. VERIFY AFTER WRITING, PER FILE. `cp` exiting 0 is not evidence the bytes landed.
#      A deploy that cannot prove itself is the thing this script exists to end.
#
#   4. WRITE THE AUTHORITY FILE LAST, AND ONLY ON FULL SUCCESS. `current-build.json` is
#      what the dashboard reads to say green/amber. Writing it on a partial install would
#      make the indicator confidently wrong, which is worse than "unknown".
#
#   5. HESTIA_HOME RESOLVES env-first, else the standard home — never assumed present.
#      (codex's review of #253: its hook env carries HESTIA_WORKSPACE and not HESTIA_HOME,
#      so a resolver that requires the variable fails on a real member.)
#
# WHAT THIS DELIBERATELY DOES NOT DO: install the daemon binary, or restart anything. A
# member's gate and the daemon fail differently and are approved differently — the gate is
# a governance surface needing an operator decision, the binary is not. Conflating them is
# how a hook install rides in on a binary approval.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
HESTIA_HOME="${HESTIA_HOME:-$HOME/.hestia}"
AUTHORITY="$HESTIA_HOME/current-build.json"
DRY_RUN="${DRY_RUN:-0}"

log()  { printf '%s\n' "$*"; }
warn() { printf 'WARN: %s\n' "$*" >&2; }
die()  { printf 'FATAL: %s\n' "$*" >&2; exit 1; }

command -v python3 >/dev/null || die "python3 is required (manifest parsing + hashing)"

# --- A governed session must not install its own gate. -----------------------------------
# Folded from #273. An agent that can refresh the thing that governs it is not governed, and
# it does not stop being true because the refresh is spelled as a deploy. This script is a
# WRITE POSITION THE GATE DOES NOT MARK: `_SELF_MARKERS` catches the per-plugin `hooks`
# directories, and this file sits outside all of them, so `bash deploy/install-members.sh`
# carries no marker in its command text and a governed session could reach every member's
# enforcing gate through it — including its own. The check below removes the cheap, silent
# version of that and removes "I didn't know" as an account; it does not make it impossible.
# The complete fix is a marker for this path in the gate's `_SELF_MARKERS`, which is a gate
# edit, and is disclosed here rather than quietly taken.
#
# The override exists because an operator genuinely at the keyboard inside a session should
# not be stuck — but it is loud, it is recorded in the output, and it names itself.
#
# DRY_RUN is deliberately exempt. A governed member reading which copy is enforcing is the
# measurement this whole line of work runs on; refusing it would only push the seat to
# re-derive the same answer by other means. Reading a deployment is not performing one —
# the same distinction the law already draws between `dd if=/dev/sda` and `of=/dev/sda`.
if [ "$DRY_RUN" != "1" ] && { [ -n "${CLAUDECODE:-}" ] || [ -n "${HESTIA_ROLE:-}" ]; }; then
  if [ "${HESTIA_GATE_INSTALL_ACK:-}" != "i-am-the-operator" ]; then
    cat >&2 <<'EOF'
REFUSED: this looks like a governed agent session (CLAUDECODE / HESTIA_ROLE are set).

Installing here would let a session refresh the gates that decide its own calls — and this
installer does it for EVERY member at once, so the blast radius is the whole fleet, not one
seat. That is the act the gate's self-access rule exists to make visible, and routing it
through a deploy script does not change what it is.

Run this from a plain operator shell instead. If you ARE the operator and are deliberately
running inside a session, re-run with:

    HESTIA_GATE_INSTALL_ACK=i-am-the-operator deploy/install-members.sh

which proceeds and says so in the output. DRY_RUN=1 is exempt: it writes nothing.
EOF
    exit 3
  fi
  echo "!! OVERRIDE: installing from inside an agent session on an explicit operator ack."
fi

# ONLY RELEASE TAGS NAME A BUILD (web4#904): the same glob core/build.rs bakes in, so the
# authority's build_id is spelled like the binary's --version even when an app-v* tag (the
# Android APKs, ancestors of main) sits nearer than the last release.
build_id="$(git -C "$REPO_ROOT" describe --tags --match 'v[0-9]*' --always --dirty 2>/dev/null || echo unknown)"
head_sha="$(git -C "$REPO_ROOT" rev-parse HEAD 2>/dev/null || echo unknown)"
case "$build_id" in
  *-dirty)
    # A dirty tree can still be installed deliberately, but it must never be recorded as a
    # clean build id — that is precisely the declared-where-audited-belongs defect.
    warn "working tree is DIRTY; the authority file will record it as such"
    ;;
esac

log "hestia member install"
log "  repo      : $REPO_ROOT"
log "  build     : $build_id"
log "  home      : $HESTIA_HOME"
[ "$DRY_RUN" = "1" ] && log "  MODE      : DRY RUN (nothing will be written)"
log ""

# THE LOCATOR IS CHECKED BEFORE ANYTHING IS PLANNED, INSTALLED OR REGISTERED (Codex review 17401 of #1245).
# deploy/register-members.py renders HESTIA_HOME onto every gate and witness line and refuses a path it will
# not write onto a shell line; that refusal used to arrive first, at PLAN, so nothing was planned, nothing
# installed, and the run took the "no member installed" exit 0 -- the same unsafe path that the publication
# step below refuses (#1188 review) was swallowed. Same allowlist, checked here once, before any write
# (DRY_RUN included); a home that does not exist yet is checked as spelled (the step below creates it).
_hh_early="$(cd "$HESTIA_HOME" 2>/dev/null && pwd -P || printf '%s' "$HESTIA_HOME")"
case "$_hh_early" in
  *[!A-Za-z0-9/._+@,:-]*)
    die "HESTIA_HOME resolves to '$_hh_early', which contains characters this installer will not write onto a hook line, into a sourced shell file or environment.d (allowed: letters, digits and / . _ + @ , : -). Move it to such a path." ;;
esac

# THE MEMBER MESH RUNTIME IS CHECKED HERE TOO, before any member file is written (Nova, #1374 review). Its
# refusals are repo-side -- a manifest name that is not a bare filename, a source that is a symlink, a
# plugins/member-mesh that resolves outside this checkout -- so they answer the same for every member; found
# inside the member loop they would die after that member's own hooks were already written, a partial install.
# The per-member block below uses mesh_names as validated here. Host-side anomalies (a symlinked TARGET, a
# LOSS) stay per member: they skip that member's mesh, said aloud, and never stop the run.
mesh_root="$REPO_ROOT/plugins/member-mesh"
mesh_manifest="$mesh_root/RUNTIME_MANIFEST.txt"
mesh_names=()
if [ -f "$mesh_manifest" ]; then
  mesh_real="$(cd "$mesh_root" && pwd -P)"
  repo_real="$(cd "$REPO_ROOT" && pwd -P)"
  [ "$mesh_real" = "$repo_real/plugins/member-mesh" ] || die "plugins/member-mesh resolves to $mesh_real, outside this checkout's plugins/"
  mapfile -t mesh_names < <(sed -e 's/[[:space:]]*$//' -e '/^[[:space:]]*#/d' -e '/^$/d' "$mesh_manifest")
  for name in "${mesh_names[@]}"; do
    case "$name" in
      .*|*/*|"") die "plugins/member-mesh/RUNTIME_MANIFEST.txt: '$name' is not a bare filename" ;;
    esac
    [[ "$name" =~ ^[A-Za-z0-9_][A-Za-z0-9._-]*$ ]] || die "plugins/member-mesh/RUNTIME_MANIFEST.txt: '$name' is not a bare filename"
    [ -L "$mesh_root/$name" ] && die "mesh runtime source $mesh_root/$name is a symlink"
    [ -f "$mesh_root/$name" ] || die "mesh runtime source $mesh_root/$name does not exist"
  done
fi

# ORDER IS LOAD-BEARING: the engine is installed and $HESTIA_HOME/shared is repointed
# BEFORE any hook entrypoint is written. Hooks import their decision engine from that
# symlink, so installing a hook first opens a window in which the installed hook is newer
# than the engine it imports -- and since 2026-08-31 the seats import the shared shell
# classifier with no local copy to fall back to, that window is a hook that cannot start.
# The engine swap is already atomic (build dir, verify digests, rename the symlink); this
# ordering is what makes the whole install atomic from a hook's point of view.
# --- THE SHARED ENGINE IS AN INSTALL ARTIFACT TOO. ----------------------------------------
# Every hook entrypoint installed by the loop below imports its decision engine from plugins/_shared/ —
# and until now the ledger bound the entrypoints and ZERO bytes of the engine they call
# (#481: current-build.json binds hook entrypoints but 0 bytes of _shared; the hooks digested
# to installed paths while the engine executed from the mutable workspace checkout). An audit
# that digests the hook but not the engine the hook imports proves the shape of the gate, not
# its decisions.
#
# WHAT IS INSTALLED IS WHAT THE MANIFEST DECLARES (#525 review, the "option B" ruling). The
# runtime set is plugins/_shared/RUNTIME_MANIFEST.txt, one filename per line — NOT a glob of
# the directory, because _shared holds the tests beside the engine, and "which files are
# engine" as an implicit rule is exactly the rule that drifts. The manifest declares; this
# script deploys precisely that set; the test suite pins the declaration against what the
# hooks actually import, in both directions.
#
# THE ACTIVE SET IS EXACTLY THE RECORDED SET. A per-file overwrite loop leaves a deleted or
# renamed module live on disk while the ledger stops naming it — bytes executable that no
# deployment truth represents, the failure the #525 review blocked on. So the engine installs
# as ONE content-addressed build: stage every declared file into a fresh directory, verify
# each digest THERE, and only then point $HESTIA_HOME/shared — a symlink — at the verified
# build with a single atomic rename. Three consequences, each load-bearing:
#   * a source file deleted in build N+1 is absent from build N+1's directory, so it leaves
#     the ACTIVE set the moment the symlink flips — ledger and executable set cannot disagree;
#   * an interrupted install never flips, so the running engine is never a half-written mix
#     of two builds;
#   * old builds stay, content-addressed and inert — they ARE the backup invariant 2 asks
#     for, and a build whose bytes no longer match its address is quarantined, never reused.
# The ledger still records the stable active paths ($HESTIA_HOME/shared/<file>) and is still
# written last, only on full success — a failed stage or verify dies BEFORE any flip.
#
# What is deliberately NOT here: plugins/lib/path_scope.py (gemini's installed lib) is copied
# by plugins/gemini/install.sh, a different installer with its own discipline. Folding it in
# would mean this script deriving gemini's ext4 layout — the one-off shape this script exists
# to end. Recording gemini's lib belongs to gemini's installer gaining ledger discipline, not
# to this section reaching sideways.
log "SHARED ENGINE (plugins/_shared)"
engine_manifest="$REPO_ROOT/plugins/_shared/RUNTIME_MANIFEST.txt"
[ -f "$engine_manifest" ] || die "plugins/_shared/RUNTIME_MANIFEST.txt is missing — the engine set is a declaration, not a glob"
mapfile -t engine_names < <(grep -vE '^[[:space:]]*(#|$)' "$engine_manifest")
[ "${#engine_names[@]}" -gt 0 ] || die "RUNTIME_MANIFEST.txt declares no files — refusing to record an empty engine"

engine_hashes=()
set_fingerprint=""
for base in "${engine_names[@]}"; do
  src="$REPO_ROOT/plugins/_shared/$base"
  [ -f "$src" ] || die "RUNTIME_MANIFEST.txt declares '$base' but $src does not exist"
  src_hash="$(sha256sum "$src" | cut -d' ' -f1)"
  engine_hashes+=("$src_hash")
  set_fingerprint="$set_fingerprint$src_hash  $base
"
done
# One address for the whole set: the build directory's name IS the digests of its contents.
build_digest="$(printf '%s' "$set_fingerprint" | sha256sum | cut -c1-16)"
builds_dir="$HESTIA_HOME/shared.builds"
# SYSTEM MODE (#1763 slice 2): with HESTIA_HOOKS_ROOT set, the engine and every gate entry file
# under that root are installed by the root step (deploy/system/hestia-system-install.py), and
# this account cannot write there. This run then VERIFIES them and writes nothing under the root.
HOOKS_ROOT="${HESTIA_HOOKS_ROOT:-}"
# THE GATES' HOME IS NOT THE OPERATOR'S (Nova's review of #1788). On a system host the gates read
# their engine, projections and telemetry from the client tree (HESTIA_CLIENT_HOME, /opt/hestia),
# while this run's own state (the authority record, logs) stays in the operator's HESTIA_HOME.
# The engine is verified at the client tree's link, and the registrar renders the client tree onto
# every gate line. Unset, both are HESTIA_HOME, exactly as before.
CLIENT_HOME="${HESTIA_CLIENT_HOME:-$HESTIA_HOME}"
build_dir="$builds_dir/$build_digest"
if [ -n "$HOOKS_ROOT" ]; then
  shared_link="$CLIENT_HOME/shared"
else
  shared_link="$HESTIA_HOME/shared"
fi

# Every declared file present in $1, each hashing to its declared digest. Applied to the
# STAGED set before it may become active, and to an existing build before it may be reused.
engine_build_ok() {
  local i
  for i in "${!engine_names[@]}"; do
    [ -f "$1/${engine_names[$i]}" ] || return 1
    [ "$(sha256sum "$1/${engine_names[$i]}" | cut -d' ' -f1)" = "${engine_hashes[$i]}" ] || return 1
  done
}

shared_engine_json="["
for i in "${!engine_names[@]}"; do
  [ "$i" -eq 0 ] || shared_engine_json="$shared_engine_json,"
  # Same record shape as the member files below, so one audit reads both sections. The path
  # is the stable ACTIVE path, not the build directory: the symlink is the contract.
  shared_engine_json="$shared_engine_json{\"file\":\"${engine_names[$i]}\",\"path\":\"$shared_link/${engine_names[$i]}\",\"sha256\":\"${engine_hashes[$i]}\"}"
done
shared_engine_json="$shared_engine_json]"

# ACTIVATION IS LAZY, ON THE FIRST REAL MEMBER (codex pin, codex/final-747 831d760). The
# engine must be active before the first hook byte lands (a hook imports it at start), and
# a box with NO registered member must not have its state mutated by a run that then says
# "no member installed" and withholds the authority record. Engine-before-loop satisfied
# the first by breaking the second. So: computed above, activated here, called from inside
# the member loop immediately before the first install, once.
engine_active=0
activate_shared_engine() {
  [ "$engine_active" = 1 ] && return 0
  if [ -n "$HOOKS_ROOT" ]; then
    local active
    active="$(readlink -f "$shared_link" 2>/dev/null || true)"
    if [ -n "$active" ] && engine_build_ok "$active"; then
      log "  ok    shared -> $(readlink "$shared_link") (installed by the root step, verified)"
    else
      die "system mode: the active engine at $shared_link is not this checkout's build $build_digest; run the root install step (hestia-system-install) for this release first"
    fi
    engine_active=1
    return 0
  fi
  # Bash variables are global unless declared. The caller is mid-loop over member files
  # with $base bound to the hook it is about to install and RECORD; this body's own loop
  # over engine names reused the name and the first probe run ledgered hook.py as
  # engine.py. Every name this body binds is local.
  local base i stale staging current_target flip
  if [ "$DRY_RUN" = "1" ]; then
    # Answer the same question the real pass answers — is the ENGINE current? — instead of
    # always printing the plan. The flip below decides currency by comparing the symlink
    # target to this build, and that comparison costs nothing and writes nothing, so a dry
    # run can make it too. It could not before, so these four files printed `would` on a
    # box that was exactly current, and DEPLOY.md's verify step ("every member should
    # report already current") was unachievable for them: a reader following it concludes
    # the deploy failed and runs it again. Measured on HUB 2026-09-21, minutes after a
    # successful install.
    current_target="$(readlink "$shared_link" 2>/dev/null || true)"
    if [ "$current_target" = "shared.builds/$build_digest" ]; then
      log "  ok    shared -> $current_target (already current)"
    else
      for base in "${engine_names[@]}"; do
        log "  would $base -> $shared_link (build $build_digest)"
      done
    fi
  else
    mkdir -p "$builds_dir"
    # Staging dirs from an interrupted run are inert — nothing points at them. Sweep them.
    for stale in "$builds_dir"/.staging.*; do
      [ -e "$stale" ] && rm -rf "$stale"
    done

    if [ -d "$build_dir" ]; then
      if engine_build_ok "$build_dir"; then
        log "  ok    build $build_digest (already staged, re-verified)"
      else
        # A content-addressed directory whose bytes no longer match their address: an installed
        # engine file was rewritten after deploy. Quarantine loudly; never silently reuse. The
        # symlink dangles until the rebuild below lands — the honest direction for a tampered
        # engine is to fail, not to coast on bytes the ledger no longer recognizes.
        warn "build $build_digest FAILED re-verification — quarantining as $build_dir.corrupt.$$ and rebuilding"
        mv "$build_dir" "$build_dir.corrupt.$$"
      fi
    fi
    if [ ! -d "$build_dir" ]; then
      staging="$builds_dir/.staging.$$"
      mkdir -p "$staging"
      for i in "${!engine_names[@]}"; do
        # Imported, not executed: 0644, not the entrypoints' 0755.
        install -m 0644 "$REPO_ROOT/plugins/_shared/${engine_names[$i]}" "$staging/${engine_names[$i]}"
      done
      # INVARIANT 3: prove the bytes landed — the WHOLE staged set, before it can become active.
      engine_build_ok "$staging" || die "engine build $build_digest verify FAILED in staging; nothing was activated"
      mv "$staging" "$build_dir"
      log "  wrote build $build_digest (${#engine_names[@]} files, staged and verified)"
    fi

    # THE FLIP: one atomic rename of a symlink. Before it, the active engine is untouched;
    # after it, it is exactly the verified build. There is no between.
    if [ -e "$shared_link" ] && [ ! -L "$shared_link" ]; then
      # A pre-symlink install left shared/ as a real directory. INVARIANT 2: preserve, then move.
      warn "migrating legacy shared/ directory aside to $shared_link.pre-flip.bak"
      mv "$shared_link" "$shared_link.pre-flip.bak"
    fi
    current_target="$(readlink "$shared_link" 2>/dev/null || true)"
    if [ "$current_target" = "shared.builds/$build_digest" ]; then
      log "  ok    shared -> $current_target (already current)"
    else
      flip="$HESTIA_HOME/.shared.flip.$$"
      ln -s "shared.builds/$build_digest" "$flip"
      python3 -c 'import os, sys; os.rename(sys.argv[1], sys.argv[2])' "$flip" "$shared_link"
      log "  wrote shared -> shared.builds/$build_digest"
    fi
  fi
  engine_active=1
}

installed_json="["
first_entry=1
any_installed=0
any_skipped=0
seeds_json=""   # identity seeds placed or found, per member (#1250); written into the manifest

# --- PLAN, INSTALL, THEN REGISTER (dp 2026-09-27 #1133; #1142 review 2026-09-28) -----------
# "the auto install process is supposed to take care of all this. isn't there a script? editing
# files by hand is unacceptable friction for product we're trying to release generally."
# This script derives every target from the harness's OWN registration and never writes one —
# correct (#315). deploy/register-members.py renders each member's hooks/hooks.json into that
# member's config. The ORDER is the invariant (#1142 review): registering first left live
# registrations pointing into a directory nothing had created, and the loop below then died on
# it. So: (1) ask the registrar which hooks it WOULD add and where (`--plan`); (2) the member loop
# creates each planned destination and installs its file exactly as it installs a registered
# one; (3) only then does the registrar write registrations, and it refuses any whose target file
# is not on disk (PENDING). No registration ever points at a missing file. A matcher narrower
# than the template's (a gate on `Read` only) is reported NARROW and left untouched.
declare -A planned=()
if [ "${HESTIA_SKIP_REGISTER:-0}" != "1" ]; then
  log "PLAN (deploy/register-members.py --plan)"
  plan_rc=0
  # HESTIA_HOME is passed explicitly: the registrar renders it onto every gate and witness line
  # (@HESTIA_HOME@, resolved to an absolute path) and refuses when it is unset, and this script's
  # env-first-else-standard resolution above does not export a defaulted value.
  plan_out="$(HESTIA_HOME="$CLIENT_HOME" python3 "$REPO_ROOT/deploy/register-members.py" --plan 2>&1)" || plan_rc=$?
  if [ "$plan_rc" != "0" ]; then
    log "  WARN register-members.py --plan failed (rc=$plan_rc): ${plan_out:0:200}"
    any_skipped=1
    plan_out=""
  fi
  while IFS=$'\t' read -r p_member p_base p_target; do
    [ -n "${p_target:-}" ] || continue
    planned["$p_member/$p_base"]="$p_target"
    log "  plan  $p_member: $p_base -> $(dirname "$p_target") (installed first, then registered)"
  done <<< "$plan_out"
  [ "${#planned[@]}" -gt 0 ] || log "  nothing to add: every templated hook is registered or its member is absent"
fi

has_plan() {   # has_plan <member> — any planned hook for this member?
  local k
  for k in "${!planned[@]}"; do [ "${k%%/*}" = "$1" ] && return 0; done
  return 1
}

[ -f "$REPO_ROOT/tools/registration_resolver.py" ] || die "canonical registration resolver is missing at $REPO_ROOT/tools/registration_resolver.py"

# Each member declares WHAT it installs and HOW its harness records a registration;
# the canonical resolver derives WHERE from that registration, never from a guessed layout.
# Resolve registrations and check their completeness and hydrate roots for EVERY member
# before the shared engine or any member file changes.
# Command substitution, NOT `mapfile < <(...)`: a process substitution's exit status is
# not the producer's, so the resolver's SKIP codes below would all read as success.
declare -A preflight_members=()
declare -A resolved_registrations=()
for expects in "$REPO_ROOT"/plugins/*/expects.json; do
  [ -e "$expects" ] || continue
  member="$(basename "$(dirname "$expects")")"
  # A RETIRED MEMBER IS NEVER INSTALLED (#1874). Its expects.json carries `retired`; the decision is
  # reviewed data on main, and this host acts on it: no file of it is installed or refreshed here, and
  # the REGISTER step (deploy/register-members.py) unwires any line of it still registered, warns when
  # its binary is still on PATH or its replacement is not wired, and retires the id locally or prints
  # the command. The registrar's own reader decides, so the two can never disagree; a malformed
  # block stops the run here, before any write.
  retired_rc=0
  retired_line="$(python3 - "$REPO_ROOT/deploy/register-members.py" "$expects" "$member" <<'PY'
import importlib.util, json, os, sys
spec = importlib.util.spec_from_file_location("register_members", sys.argv[1])
rm = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rm)
try:
    doc = json.load(open(sys.argv[2], encoding="utf-8"))
except (OSError, ValueError):
    raise SystemExit(0)          # unreadable: the resolver below refuses it, as before
retired, bad = rm.retirement_of(doc, os.path.dirname(os.path.dirname(sys.argv[2])), sys.argv[3])
if bad:
    print(bad)
    raise SystemExit(2)
if retired:
    rb = retired.get("replaced_by")
    print(f"retired {retired['date']} ({retired['ref']})" + (f", replaced by {rb}" if rb else ""))
    raise SystemExit(1)
PY
)" || retired_rc=$?
  case "$retired_rc" in
    0) ;;
    1) log "RETIRED $member — $retired_line; not installed (the REGISTER step unwires it where it is still wired)"
       continue ;;
    2) die "$member: malformed retirement in expects.json: $retired_line" ;;
    *) die "$member: could not read its retirement state (rc=$retired_rc)" ;;
  esac
  reg_rc=0
  reg_out="$(python3 "$REPO_ROOT/tools/registration_resolver.py" "$expects")" || reg_rc=$?
  case "$reg_rc" in
    2) if python3 -c 'import json,sys; d=json.load(sys.stdin); sys.exit(0 if d.get("state") == "not_declared" else 1)' <<<"$reg_out"; then
         log "SKIP  $member — declares no install.registration (nothing to derive a target from)"
         any_skipped=1
         continue
       else
         die "$member canonical registration resolver failed (rc=2); refusing to guess a target"
       fi ;;
    3) if has_plan "$member"; then
         log "  $member: no registration file yet — installing its planned hooks, then registering"
         reg_out=""
       else
         log "SKIP  $member — its harness registration file is absent (member not on this host)"; any_skipped=1; continue
       fi ;;
    4) die "$member registration file is present but unparseable; refusing to guess a target" ;;
    5) die "$member declares an unknown install.registration.reader" ;;
    6) die "$member registration file is unreadable; refusing to guess a target" ;;
    *) if [ "$reg_rc" != 0 ]; then
         die "$member canonical registration resolver failed (rc=$reg_rc); refusing to guess a target"
       fi ;;
  esac

  if [ "$reg_rc" = 0 ]; then
    reg_complete_rc=0
    reg_targets="$(python3 -c '
import json,sys
result=json.load(sys.stdin)
if not result.get("complete"):
    sys.exit(7)
for target in result["targets"]:
    print(f"{target['"'"'basename'"'"']}\t{target['"'"'path'"'"']}")' <<<"$reg_out")" || reg_complete_rc=$?
    if [ "$reg_complete_rc" != 0 ]; then
      die "$member registration has unclassified commands; refusing to guess a complete target set"
    fi
    reg_out="$reg_targets"
  fi

  preflight_members["$member"]=1
  declare -A registered=()
  while IFS=$'\t' read -r reg_base reg_path; do
    [ -n "$reg_base" ] || continue
    registered["$reg_base"]="${registered[$reg_base]:-}${reg_path}"$'\n'
  done <<< "$reg_out"
  if [ -f "$REPO_ROOT/plugins/$member/instance/identity.seed.json" ] && [ -n "${registered[hydrate.sh]:-}" ]; then
    declare -A hydrate_seed_roots=()
    mapfile -t hydrate_targets < <(printf '%s' "${registered[hydrate.sh]}")
    for hydrate_target in "${hydrate_targets[@]}"; do
      hydrate_seed_root="$(dirname "$(dirname "$hydrate_target")")"
      hydrate_seed_roots["$hydrate_seed_root"]=1
    done
    if [ "${#hydrate_seed_roots[@]}" -gt 1 ]; then
      die "$member has hydrate.sh targets with distinct identity-seed roots: ${!hydrate_seed_roots[*]}; refusing to choose one consumer"
    fi
  fi
  validated_reg_out=""
  for reg_base in "${!registered[@]}"; do
    mapfile -t same_base_targets < <(printf '%s' "${registered[$reg_base]}" | sort -u)
    if [ "${#same_base_targets[@]}" -eq 1 ]; then
      validated_reg_out+="$reg_base"$'\t'"${same_base_targets[0]}"$'\n'
      continue
    fi
    ownership_out="$(python3 - "$AUTHORITY" "$expects" "$member" "$reg_base" "${same_base_targets[@]}" <<'PY'
import filecmp
import json
import os
import sys

authority, expects, member, base, *targets = sys.argv[1:]
install = (json.load(open(expects, encoding="utf-8")).get("install") or {})
sources = [os.path.join(os.path.dirname(expects), rel)
           for rel in install.get("files", []) if os.path.basename(rel) == base]
if not sources:
    for target in targets:
        print(f"owned\t{target}")
    raise SystemExit(0)
try:
    with open(authority, encoding="utf-8") as fh:
        ledger = json.load(fh)
except (OSError, ValueError):
    ledger = {}
owned = {
    row.get("path")
    for entry in ledger.get("members", [])
    if entry.get("member") == member
    for row in entry.get("files", [])
    if row.get("file") == base
}
declared = os.path.expanduser(install.get("dest") or "")
declared_target = os.path.normpath(os.path.join(declared, base)) if declared else None

def matches_source(target):
    for source in sources:
        try:
            if filecmp.cmp(source, target, shallow=False):
                return True
        except OSError:
            pass
    return False

owned_rows = []
foreign = []
for target in targets:
    is_owned = (target in owned
                or os.path.normpath(target) == declared_target
                or matches_source(target)
                or (base == "hydrate.sh" and not os.path.lexists(target)))
    (owned_rows if is_owned else foreign).append(target)
if not owned_rows:
    print(f"{member}/{base}: no registered target is proven hestia-owned: {', '.join(foreign)}. "
          "Refusing the ambiguous same-basename registration before any write. "
          "Register hestia's hook at its declared destination, establish a current-build.json "
          "row, or leave an installed target whose bytes match this checkout.")
    raise SystemExit(1)
for target in owned_rows:
    print(f"owned\t{target}")
for target in foreign:
    print(f"foreign\t{target}")
PY
)" || die "$ownership_out"
    while IFS=$'\t' read -r ownership target; do
      [ -n "${target:-}" ] || continue
      case "$ownership" in
        owned) validated_reg_out+="$reg_base"$'\t'"$target"$'\n' ;;
        foreign)
          log "  skip  FOREIGN $member/$base -> $target (left untouched)"
          any_skipped=1
          ;;
        *) die "$member/$base returned an unknown ownership classification: $ownership" ;;
      esac
    done <<< "$ownership_out"
  done
  resolved_registrations["$member"]="$validated_reg_out"
done

for expects in "$REPO_ROOT"/plugins/*/expects.json; do
  [ -e "$expects" ] || continue
  member="$(basename "$(dirname "$expects")")"

  [ "${preflight_members[$member]:-0}" = 1 ] || continue
  reg_out="${resolved_registrations[$member]}"
  declare -A registered=()
  while IFS=$'\t' read -r reg_base reg_path; do
    [ -n "$reg_base" ] || continue
    registered["$reg_base"]="${registered[$reg_base]:-}${reg_path}"$'\n'
  done <<< "$reg_out"

  mapfile -t files < <(python3 -c '
import json,sys
for f in (json.load(open(sys.argv[1])).get("install") or {}).get("files",[]):
    print(f)' "$expects")

  [ "${#files[@]}" -gt 0 ] || { log "SKIP  $member — install.files is empty"; any_skipped=1; continue; }

  # The declared `dest` is KEPT — but as a CLAIM THIS SCRIPT CHECKS, never as a value it
  # uses. Deleting it would delete the only place the drift can be caught; using it is the
  # defect. Divergence is the signal that a member's manifest has rotted away from its
  # harness, and it is exactly how gemini's was found.
  #
  # 2026-08-18: the divergence is STRUCTURAL for claude-code, not a stale string. Three
  # layouts are now measured, one per seat that looked:
  #   declaration  ~/.claude/hooks/hestia          (an installed hooks dir)
  #   Legion       ~/.claude/plugins/hestia/hooks  (a different installed subtree)
  #   HUB          the hestia git checkout, in place — the declared dir does not exist there
  # No single string is right for all three, so the warning below must NOT tell the operator
  # to "fix the declaration": that instruction is unsatisfiable fleet-wide and would invite
  # someone to pick a winner and break the other two seats. What is per-seat is the SHAPE of
  # the answer, not just its content. HUB's case is the sharp one — its enforcing copy is a
  # working tree, so `git pull` is a gate deployment there and a survey keyed on installed
  # paths reads HUB as ungated while it runs the newest code in the fleet.
  declared="$(python3 -c '
import json,os,sys
p=((json.load(open(sys.argv[1])).get("install") or {}).get("dest") or "")
print(os.path.expanduser(p) if p else "")' "$expects")"

  log "MEMBER $member"
  member_files_json=""
  seed_anchor=""
  for rel in "${files[@]}"; do
    src="$REPO_ROOT/plugins/$member/$rel"
    [ -f "$src" ] || die "$member declares '$rel' but $src does not exist"
    base="$(basename "$rel")"

    mapfile -t targets < <(printf '%s' "${registered[$base]:-}")
    is_planned=""
    if [ "${#targets[@]}" -eq 0 ] && [ -n "${planned[$member/$base]:-}" ]; then
      targets=("${planned[$member/$base]}")
      is_planned=1
    fi
    if [ "${#targets[@]}" -eq 0 ]; then
      # NOT an error and NOT a silent success: a host that does not register this hook has
      # nothing to deploy, which is a different outcome from "deployed". Same reason the
      # deploy gauge must not read amber as green.
      log "  skip  $base — not registered on this host"
      any_skipped=1
      continue
    fi
    src_hash="$(sha256sum "$src" | cut -d' ' -f1)"
    for target in "${targets[@]}"; do
      target_dir="$(dirname "$target")"
      target_is_rooted=""
      if [ -n "$HOOKS_ROOT" ] && [ "${target#"$HOOKS_ROOT"/}" != "$target" ]; then
        target_is_rooted=1
      fi
      if [ ! -d "$target_dir" ] && [ -z "$target_is_rooted" ]; then
        if [ -n "$is_planned" ]; then
          if [ "$DRY_RUN" = "1" ]; then
            log "  would create $target_dir"
          else
            mkdir -p -m 0755 "$target_dir"
            log "  made  $target_dir"
          fi
        else
          die "$member/$base is registered at $target but $target_dir does not exist"
        fi
      fi
      if [ -n "$declared" ] && [ "$target_dir" != "$declared" ]; then
        warn "$member/$base: expects.json declares '$declared' but the harness invokes it from '$target_dir' — installing to the REGISTERED path. The declared value is a per-seat CLAIM this run just checked, not a fleet-wide target: layouts differ by seat, so this divergence may be structural rather than a stale string to correct"
      fi

      # A registered consumer exists on this host: the engine it imports must be active (and
      # re-verified) before its bytes are touched or confirmed current. Once per run, lazily.
      activate_shared_engine
      if [ -n "$target_is_rooted" ]; then
        # Under the root: the root step installed it. Verify; never write.
        if [ -f "$target" ] && [ "$(sha256sum "$target" | cut -d' ' -f1)" = "$src_hash" ]; then
          log "  ok    $base (installed by the root step) -> $target_dir"
        else
          die "system mode: $target is not this checkout's $member/$base; run the root install step (hestia-system-install) for this release first"
        fi
      elif [ -f "$target" ] && [ "$(sha256sum "$target" | cut -d' ' -f1)" = "$src_hash" ]; then
        log "  ok    $base (already current) -> $target_dir"
      elif [ "$DRY_RUN" = "1" ]; then
        log "  would $base -> $target_dir"
      else
        # INVARIANT 2: preserve what is currently enforcing before replacing it.
        [ -f "$target" ] && cp -p "$target" "$target.pre-install.bak"
        install -m 0755 "$src" "$target"
        # INVARIANT 3: prove the bytes landed. cp exiting 0 is not evidence.
        got="$(sha256sum "$target" | cut -d' ' -f1)"
        [ "$got" = "$src_hash" ] || die "$member/$base verify FAILED (src $src_hash != installed $got)"
        log "  wrote $base -> $target_dir"
      fi
      # The recorded path is the DERIVED one, so the authority file says where the bytes
      # actually went — not where a manifest said they would. An audit that reads this can
      # now be checked against the live registration instead of against the same claim.
      member_files_json="$member_files_json{\"file\":\"$base\",\"path\":\"$target\",\"sha256\":\"$src_hash\"},"
      # Where the hooks actually run from anchors the identity seed below. hydrate.sh's fallback is
      # $(dirname "$0")/.., so its own directory wins when it is one of the files.
      if [ -z "$seed_anchor" ] || [ "$base" = "hydrate.sh" ]; then seed_anchor="$target_dir"; fi
    done
  done

  # --- THE MEMBER MESH RUNTIME (#1373) ------------------------------------------------------------
  # A member that declares install.mesh_member carries the mesh: its template registers the two mesh
  # hooks, and both run $(dirname "$0")/hestia-mesh.py. The three files are ONE shared runtime listed in
  # plugins/member-mesh/RUNTIME_MANIFEST.txt (the _shared engine's shape), never copied into a member's
  # plugin dir and never named by a path that leaves it.
  #   WHERE: the directory the member's mesh hook is registered or planned at -- derived (invariant 1) --
  #     and only when that is the member's own install.dest. A mesh hook registered anywhere else was put
  #     there by hand (CBP's ~/.claude/hooks/member-mesh); it is left to plugins/member-mesh/install.sh,
  #     whose pin and loss refusals own that layout, and said aloud.
  #   WHAT (Nova, #1374 review): every manifest name is a bare filename; a source that is a symlink, or a
  #     plugins/member-mesh that resolves outside this checkout, is refused at the preflight, before any
  #     member file is written; a target that is a symlink skips this member's mesh, said aloud.
  #   LOSS (member-mesh/install.sh's rule, kimi notice 352): an installed session-mesh-inbox.sh -- the
  #     hook, where a member's grain is set -- that ASSIGNS a HESTIA_* the pinned line does not is not
  #     overwritten: the overwrite would silently change the member's grain. Refused for this member,
  #     named, and left for the operator. Only the pinned pair is credited, never the new source: a text
  #     scan cannot tell the source's echoed banner from a live assignment, and crediting it would mask
  #     exactly the loss this exists to catch (kimi, #1374 v2 review). hestia-mesh.py is not scanned,
  #     as in install.sh: its HESTIA_*= text is docstrings and f-strings, so scanning it would refuse
  #     every upgrade.
  # Same backup (2) and per-file verify (3); each file is a row in the manifest.
  # mesh_member is a presence flag here: there is one shared runtime and one manifest, not one per id.
  mesh_id="$(python3 -c '
import json,sys
print((json.load(open(sys.argv[1])).get("install") or {}).get("mesh_member") or "")' "$expects")"
  if [ -n "$mesh_id" ]; then
    [ -f "$mesh_manifest" ] || die "$member declares mesh_member but $mesh_manifest is missing"
    mapfile -t mesh_anchors < <(printf '%s' "${registered[session-mesh-inbox.sh]:-}")
    if [ "${#mesh_anchors[@]}" -eq 0 ] && [ -n "${planned[$member/session-mesh-inbox.sh]:-}" ]; then
      mesh_anchors=("${planned[$member/session-mesh-inbox.sh]}")
    fi
    mesh_anchor=""; mesh_dir=""; mesh_skip=""
    for mesh_candidate in "${mesh_anchors[@]}"; do
      if [ -z "$mesh_anchor" ]; then
        mesh_anchor="$mesh_candidate"
      elif [ "$mesh_candidate" != "$mesh_anchor" ]; then
        mesh_skip="multiple registered targets for session-mesh-inbox.sh: $mesh_anchor and $mesh_candidate"
        break
      fi
    done
    if [ -n "$mesh_skip" ]; then
      :
    elif [ -z "$mesh_anchor" ]; then
      mesh_skip="its mesh hooks are neither registered nor planned on this host"
    else
      mesh_dir="$(dirname "$mesh_anchor")"
      if [ -n "$declared" ] && [ "$mesh_dir" != "$declared" ]; then
        mesh_skip="its mesh hooks run from $mesh_dir, not hestia's dest $declared (hand-installed: plugins/member-mesh/install.sh owns that layout)"
      fi
    fi
    if [ -z "$mesh_skip" ]; then
      for name in "${mesh_names[@]}"; do
        src="$mesh_root/$name"   # name, source and directory validated before any write (preflight above)
        mapfile -t name_targets < <(printf '%s' "${registered[$name]:-}")
        if [ "${#name_targets[@]}" -eq 0 ] && [ -n "${planned[$member/$name]:-}" ]; then
          name_targets=("${planned[$member/$name]}")
        fi
        for t in "${name_targets[@]}"; do
          if [ "$t" != "$mesh_dir/$name" ]; then
            mesh_skip="its $name is registered at $t, apart from session-mesh-inbox.sh in $mesh_dir"; break
          fi
        done
        [ -z "$mesh_skip" ] || break
        t="$mesh_dir/$name"
        if [ -L "$t" ]; then mesh_skip="$t is a symlink"; break; fi
        if [ "$name" = "session-mesh-inbox.sh" ] && [ -f "$t" ] && ! cmp -s "$src" "$t"; then
          lost=""
          for v in $(sed -e '/^[[:space:]]*#/d' -e '/^[[:space:]]*\/\//d' "$t" | grep -oE '(^|[[:space:]]|[;&(])HESTIA_[A-Z0-9_]*=' | grep -oE 'HESTIA_[A-Z0-9_]*' | sort -u); do
            case "$v" in
              HESTIA_MESH_PLUGIN|HESTIA_ROLE) : ;;
              *) lost="$lost $v" ;;
            esac
          done
          if [ -n "$lost" ]; then
            mesh_skip="the installed $t assigns$lost, which its pinned line does not (see plugins/member-mesh/install.sh --check)"; break
          fi
        fi
      done
    fi
    if [ -n "$mesh_skip" ]; then
      log "  skip  member mesh — $mesh_skip"
      any_skipped=1
    else
      for name in "${mesh_names[@]}"; do
        src="$mesh_root/$name"; target="$mesh_dir/$name"
        src_hash="$(sha256sum "$src" | cut -d' ' -f1)"
        if [ -f "$target" ] && [ "$(sha256sum "$target" | cut -d' ' -f1)" = "$src_hash" ]; then
          log "  ok    $name (member mesh, already current) -> $mesh_dir"
        elif [ "$DRY_RUN" = "1" ]; then
          log "  would $name (member mesh) -> $mesh_dir"
        else
          [ -d "$mesh_dir" ] || mkdir -p -m 0755 "$mesh_dir"
          [ -f "$target" ] && cp -p "$target" "$target.pre-install.bak"
          install -m 0755 "$src" "$target"
          got="$(sha256sum "$target" | cut -d' ' -f1)"
          [ "$got" = "$src_hash" ] || die "$member/$name verify FAILED (src $src_hash != installed $got)"
          log "  wrote $name (member mesh) -> $mesh_dir"
        fi
        member_files_json="$member_files_json{\"file\":\"$name\",\"path\":\"$target\",\"sha256\":\"$src_hash\"},"
      done
    fi
  fi

  # A member every one of whose files was unregistered installed NOTHING; recording it
  # would be invariant 4's failure one level down — a partial (here, empty) install
  # written up as a deployment.
  if [ -z "$member_files_json" ]; then
    log "SKIP  $member — none of its declared files are registered on this host"
    any_skipped=1
    continue
  fi
  any_installed=1

  # --- THE MEMBER'S IDENTITY SEED (#1250) ----------------------------------------------------
  # A member that ships instance/identity.seed.json hydrates its live identity from it at its first
  # session end: hydrate.sh reads ${<X>_PLUGIN_ROOT:-$(dirname "$0")/..}/instance/identity.seed.json,
  # the directory ABOVE the one its hooks run from. Nothing installed it there. Kimi's and gemini's
  # existed on CBP only because they were placed by hand once, codex's was missing (#1245 points
  # codex's hydrate line at the deploy clone as a stopgap), and a fresh host had none: every
  # hydrate's `cp "$SEED"` failed silently and the member never got a continuity file. Installed
  # here, beside the hooks it serves, at a place derived from where those hooks actually went
  # (invariant 1), never from a declared dest.
  #
  # NEVER OVERWRITTEN. Identity is per host: a seed already present is this host's and it is
  # authoritative (an operator may have customised it -- kimi's README says to -- and the live
  # identity.json it seeded has accrued state against it). An existing seed is reported and left
  # byte-for-byte alone, even when it differs from this build's; only an ABSENT seed is written, and
  # a writer that places one between the check and the move wins (`mv -n`). Recorded in the
  # manifest's `identity_seeds` as installed or present, and never digested as a governed byte: a
  # seed is continuity, not law.
  seed_src="$REPO_ROOT/plugins/$member/instance/identity.seed.json"
  if [ -n "$HOOKS_ROOT" ] && [ -n "$seed_anchor" ] && [ "${seed_anchor#"$HOOKS_ROOT"/}" != "$seed_anchor" ]; then
    # The seed lands in <hook dir>/../instance, which under the root is shared by every member and
    # is root's. Not placed in system mode yet (#1763 slice 2 open item); said, not skipped silently.
    [ -f "$seed_src" ] && log "  skip  identity seed for $member: system mode does not place it yet"
  elif [ -f "$seed_src" ] && [ -n "$seed_anchor" ]; then
    seed_dir="$(dirname "$seed_anchor")/instance"
    seed_dst="$seed_dir/identity.seed.json"
    seed_hash="$(sha256sum "$seed_src" | cut -d' ' -f1)"
    if [ -e "$seed_dst" ] || [ -L "$seed_dst" ]; then
      seed_state="present"
      if [ "$(sha256sum "$seed_dst" 2>/dev/null | cut -d' ' -f1)" = "$seed_hash" ]; then
        log "  ok    identity.seed.json (present) -> $seed_dir"
      else
        log "  ok    identity.seed.json (present and differs from this build's; this host's seed is authoritative, left as-is) -> $seed_dir"
      fi
    elif [ "$DRY_RUN" = "1" ]; then
      seed_state="planned"
      log "  would identity.seed.json -> $seed_dir"
    else
      mkdir -p -m 0755 "$seed_dir"
      seed_tmp="$seed_dir/.identity.seed.json.$$"
      seed_mv_rc=""
      install -m 0644 "$seed_src" "$seed_tmp"
      # mv -n's exit status on a refused overwrite differs across coreutils versions and BSD, so
      # the OUTCOME is read from the filesystem, never from the status -- and a refusal counts as
      # a lost race only with the destination there to prove it (Codex notice 20534: a rename
      # that simply failed used to be recorded as "present" with no seed anywhere, and a current
      # manifest then stopped every later cycle from retrying it).
      mv -n "$seed_tmp" "$seed_dst" 2>/dev/null || seed_mv_rc=$?
      if [ -e "$seed_tmp" ]; then
        rm -f "$seed_tmp"
        if [ -e "$seed_dst" ] || [ -L "$seed_dst" ]; then
          # Another writer placed a seed between the check and the move: theirs stands.
          seed_state="present"
          log "  ok    identity.seed.json (appeared during this install; left as-is) -> $seed_dir"
        else
          die "$member identity seed was not placed at $seed_dst (mv rc=${seed_mv_rc:-0}, and no seed is there): nothing is recorded as installed"
        fi
      else
        seed_state="installed"
        # INVARIANT 3: prove the bytes landed.
        [ -f "$seed_dst" ] && [ "$(sha256sum "$seed_dst" | cut -d' ' -f1)" = "$seed_hash" ] \
          || die "$member identity seed verify FAILED at $seed_dst"
        log "  wrote identity.seed.json -> $seed_dir"
      fi
    fi
    seeds_json="$seeds_json{\"member\":\"$member\",\"path\":\"$seed_dst\",\"state\":\"$seed_state\"},"
  fi

  [ $first_entry -eq 1 ] || installed_json="$installed_json,"
  first_entry=0
  installed_json="$installed_json{\"member\":\"$member\",\"declared_dest\":\"$declared\",\"files\":[${member_files_json%,}]}"
done

installed_json="$installed_json]"
log ""

# (3) REGISTER, now that every planned file is on disk. Since dp's 2026-10-06 ruling the registrar
# is a RECONCILER: every hook line hestia installed (target = <install.dest>/<templated basename>)
# is rewritten to the rendered template -- command, timeout, matcher -- and duplicates reduced to
# one; lines it did not install are never touched. It refuses a target that is not on disk
# (PENDING, rc 9), reports a FOREIGN line narrower than the template (NARROW, rc 8) without
# touching it, refuses a config whose edit it cannot prove (rc 7), and fails closed on a config
# it cannot parse or re-read (rc 6). Any of those is a gap in this deploy,
# said loudly; none of them rolls back what installed correctly.
if [ "${HESTIA_SKIP_REGISTER:-0}" != "1" ]; then
  log "REGISTER (deploy/register-members.py)"
  reg_rc=0
  # The operator key, where this host keeps one (the seat-document step's convention), reaches the
  # registrar as HESTIA_OPERATOR_KEY, the hestia CLI's own variable: the run that unwires a retired
  # member retires its id locally with it, and without it prints the command (#1874). An explicit
  # HESTIA_OPERATOR_KEY in the environment wins.
  op_key="${HESTIA_OPERATOR_KEY:-}"
  [ -z "$op_key" ] && [ -f "$HESTIA_HOME/operator.key" ] && op_key="$HESTIA_HOME/operator.key"
  reg_log="$(DRY_RUN="$DRY_RUN" HESTIA_HOME="$CLIENT_HOME" HESTIA_OPERATOR_KEY="$op_key" python3 "$REPO_ROOT/deploy/register-members.py" 2>&1)" || reg_rc=$?
  printf '%s\n' "$reg_log" | sed 's/^/  /'
  # A retired harness left running ungoverned, or a replacement missing, is said on stderr too.
  while IFS= read -r ret_line; do
    case "$ret_line" in
      *"UNGOVERNED "*|*"NOT-WIRED "*|*"RETIRE-ID "*) warn "${ret_line#"${ret_line%%[! ]*}"}" ;;
    esac
  done <<< "$reg_log"
  case "$reg_rc" in
    0) ;;
    8) warn "a hook hestia does not own is registered under a matcher narrower than its template's (NARROW above) — not widened, not counted as registered"; any_skipped=1 ;;
    9) warn "a planned hook's file is not on disk after install (PENDING above) — it was NOT registered"; any_skipped=1 ;;
    *) warn "register-members.py failed (rc=$reg_rc) — installed files stand; their registration did not happen"; any_skipped=1 ;;
  esac
fi
log ""

if [ "$any_installed" = "0" ]; then
  # Not an error: a box may legitimately host no member. But it must not silently write an
  # authority file claiming a deployment that did not happen.
  log "no member installed on this host; authority file NOT written"
  exit 0
fi

log ""

if [ "$DRY_RUN" = "1" ]; then
  log "DRY RUN complete; authority file NOT written"
  exit 0
fi

# HESTIA_HOME REACHES EVERY SEAT, GLOBALLY (#1186; dp 2026-09-30: "that has to be part of the install
# globally" ... "it has to be an exact path for the machine, hestia won't recognise $HOME").
# The shared outcome witness records nothing unless HESTIA_HOME is in the SEAT's process environment:
# it is the bootstrap locator, so the vault's shared config cannot supply it. Nothing set it durably,
# so a harness launched from any terminal that had not exported it by hand (kimi, codex on 09-30)
# silently witnessed nothing. The installer now publishes it, as an EXACT ABSOLUTE PATH resolved here
# once — never `$HOME`, `~` or `%h` in anything written — to every place a seat's environment comes from:
#   * ~/.config/environment.d (the systemd user manager: terminals and user services it starts),
#   * the running user manager, at once (`systemctl --user set-environment`) — only when $HOME is this
#     account's real home, so the isolated-HOME tests never touch a live session,
#   * macOS: `launchctl setenv` for the GUI session,
#   * a marked, idempotent block in ~/.profile and ~/.bashrc (GNOME terminals run non-login shells from
#     an already-running terminal server, which does not see a new user-manager variable until relogin).
HESTIA_HOME_ABS="$(cd "$HESTIA_HOME" 2>/dev/null && pwd -P || true)"
[ -z "$HESTIA_HOME_ABS" ] && { mkdir -p "$HESTIA_HOME" && HESTIA_HOME_ABS="$(cd "$HESTIA_HOME" && pwd -P)"; }
case "$HESTIA_HOME_ABS" in
  /*) ;;
  *) die "HESTIA_HOME did not resolve to an absolute path ('$HESTIA_HOME' -> '$HESTIA_HOME_ABS')" ;;
esac
# THE PATH IS WRITTEN INTO SOURCED SHELL AND INTO environment.d, so it is checked, not trusted (#1188 review):
# a `$`, backtick, quote, backslash or space would be reinterpreted when ~/.profile is sourced, or split by
# environment.d. Refused explicitly rather than written and silently changed.
case "$HESTIA_HOME_ABS" in
  *[!A-Za-z0-9/._+@,:-]*)
    die "HESTIA_HOME resolves to '$HESTIA_HOME_ABS', which contains characters this installer will not write into a sourced shell file or environment.d (allowed: letters, digits and / . _ + @ , : -). Move it to such a path." ;;
esac
publish_hestia_home() {
  local abs="$1" line="HESTIA_HOME=$1" envd="$HOME/.config/environment.d" f
  local begin="# >>> hestia (managed by deploy/install-members.sh; do not hand-edit) >>>"
  local end="# <<< hestia <<<"
  if [ "$(uname -s)" = "Linux" ]; then
    f="$envd/50-hestia.conf"
    mkdir -p "$envd"
    if [ "$(cat "$f" 2>/dev/null)" != "$line" ]; then
      printf '%s\n' "$line" > "$f"
      log "  env       : wrote $f ($line)"
    fi
  fi
  # THE ACCOUNT'S REAL HOME, PORTABLY (#1188 review): `getent` does not exist on macOS, so the old lookup was
  # always empty there and `launchctl setenv` never ran on the platform it exists for. Python's `pwd` answers
  # on both. The live session is touched only when $HOME IS that home, so an isolated-HOME test never reaches
  # it. `_HESTIA_TEST_ACCOUNT_HOME` exists ONLY so a test can make that condition true with `systemctl` /
  # `launchctl` stubbed on PATH; nothing in the install sets it.
  local real_home
  real_home="${_HESTIA_TEST_ACCOUNT_HOME:-$(python3 -c 'import os, pwd; print(pwd.getpwuid(os.getuid()).pw_dir)' 2>/dev/null || true)}"
  if [ -n "$real_home" ] && [ "$HOME" = "$real_home" ]; then
    if [ "$(uname -s)" = "Linux" ] && command -v systemctl >/dev/null 2>&1; then
      systemctl --user set-environment "$line" 2>/dev/null \
        || warn "could not set HESTIA_HOME in the running user manager; it applies from the next login"
    elif [ "$(uname -s)" = "Darwin" ] && command -v launchctl >/dev/null 2>&1; then
      launchctl setenv HESTIA_HOME "$abs" 2>/dev/null \
        || warn "launchctl setenv HESTIA_HOME failed; login shells still get it from ~/.profile"
    fi
  fi
  for f in "$HOME/.profile" "$HOME/.bashrc"; do
    [ "$f" = "$HOME/.bashrc" ] && [ ! -e "$f" ] && continue
    local block
    block="$(printf '%s\nexport HESTIA_HOME="%s"\n%s' "$begin" "$abs" "$end")"
    if [ -e "$f" ] && grep -qF "$begin" "$f"; then
      if ! grep -qxF "export HESTIA_HOME=\"$abs\"" "$f"; then
        python3 - "$f" "$begin" "$end" "$block" <<'PY'
import sys
path, begin, end, block = sys.argv[1:5]
text = open(path).read()
a = text.index(begin); b = text.index(end, a) + len(end)
open(path, "w").write(text[:a] + block + text[b:])
PY
        log "  env       : updated the hestia block in $f"
      fi
    else
      printf '\n%s\n' "$block" >> "$f"
      log "  env       : added the hestia block to $f"
    fi
  done
}
publish_hestia_home "$HESTIA_HOME_ABS"

# INVARIANT 4: written last, only after every file verified.
mkdir -p "$HESTIA_HOME"
tmp="$AUTHORITY.$$.tmp"
python3 - "$tmp" "$build_id" "$head_sha" "$installed_json" "$shared_engine_json" "[${seeds_json%,}]" <<'PY'
import json, sys, time
tmp, build_id, head_sha, installed, shared_engine, seeds = sys.argv[1:7]
json.dump({
    "build_id": build_id,
    "head_sha": head_sha,
    "installed_at": int(time.time()),
    "installed_at_iso": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    "members": json.loads(installed),
    # Additive (#481 stage 1): the only shipped consumer reads `build_id` alone
    # (core/src/server/dashboard.rs's deployment_health), so nothing existing
    # can be broken by a key it never looks up.
    "shared_engine": json.loads(shared_engine),
    # Additive (#1250): each member's identity seed, "installed" by this run or "present" already
    # (a host's seed is authoritative and never overwritten). Continuity, not law: no digest.
    "identity_seeds": json.loads(seeds),
}, open(tmp, "w"), indent=2, sort_keys=True)
PY
mv "$tmp" "$AUTHORITY"
log "authority written: $AUTHORITY (build_id=$build_id)"
log ""
log "The daemon defaults to current-build.json under its server home;"
log "HESTIA_CURRENT_BUILD_FILE overrides that default. If the dashboard reports"
log "unknown deployment authority, compare the daemon's server home with the"
log "HESTIA_HOME used by this installer ($HESTIA_HOME)."

# --------------------------------------------------------------------------------
# CERTIFY THE INSTALLED GATES AGAINST THE VAULT — or say plainly that we did not.
#
# dp, 2026-09-20: "we must have an audit mechanism vs vault reference to check for
# drift ... the whole shim hashed on release with hash stored in vault on deploy."
#
# The mechanism already exists and had ZERO callers: `vault::gate_integrity` plus
# `/api/gates/verify` and `/api/gates/ratify`, built 2026-07-27 and never wired to
# anything. This is the deploy-side caller. It VERIFIES; it deliberately does not
# ratify.
#
# WHY NOT RATIFY HERE, though a one-line `curl` to /api/gates/ratify was the obvious
# move: ratification is the operator asserting "this build is the one I trust", and
# the handler's own doc says so — "nothing here can tell a good build from a bad one;
# the operator must ratify from a state they believe correct." An installer that
# ratified whatever it had just written would bless a tampered build automatically
# and convert a human judgement into a no-op. The whole point of hashing on release
# is lost if the release hashes itself.
#
# The daemon hashes the files itself rather than trusting anything reported here, and
# refuses both an empty gate set and an unreadable gate, so this caller cannot launder
# a bad state by lying about it.
#
# THREE OUTCOMES, AND NONE OF THEM IS SILENT:
#   VERIFIED - installed gates match what the operator ratified.
#   DRIFT    - they do not. Loud, and a non-zero exit: this is the event the whole
#              mechanism exists to surface.
#   UNKNOWN  - the daemon could not establish the set, nothing is ratified yet, or we
#              could not reach/authenticate to it. Reported as UNKNOWN and never as
#              success. `gates_verify` already refuses to answer VERIFIED over an
#              empty denominator (http.rs) after thor measured a host reporting
#              "VERIFIED, findings: 0, gates: []" while its gate pointed at a missing
#              file and was failing open. This block must not re-introduce that
#              inversion one level up by reading a failed check as a passed one.
#
# HOW IT READS THE VERDICT (reworked after GPT's HOLD on #1085). The first version
# called /api/gates/verify, which sits behind the operator gate; the installer carries
# no operator session, so against a real daemon every run landed on UNKNOWN and the
# VERIFIED/DRIFT arms were unreachable. dp ruled 2026-09-21 (option 1): the DAEMON
# verifies its own gates — at startup and on its maintenance tick, witnessing each
# finding and resolution to the chain (core/src/server/gate_watch.rs) — and writes a
# readable projection, $HESTIA_HOME/status/gate-integrity.json. This reads that file
# through tools/gate_verdict.py. No operator session, no chain walk, and the operator
# wall is untouched.
#
# THE VERDICT IS BOUND TO BYTES. The file lists the hash the daemon judged for each
# gate; a verdict counts only if the bytes on disk still match. A gate this install just
# rewrote has not been judged yet, so it reads PENDING until the daemon's next pass —
# never the stale verdict about the bytes it replaced.
#
# NO OUTCOME FAILS THE INSTALL. Installing new hook bytes makes them differ from the
# ratified ones by construction, so MODIFIED after a deploy is the normal state before
# the operator ratifies; exiting non-zero on it would make every hook deploy read as
# failed. Every outcome is reported loudly, and none is reported as success unless it is.
verify_installed_gates() {
    local out rc=0
    # Branch on the status explicitly: `set -e` must not turn a finding into an abort.
    out=$(python3 "$REPO_ROOT/tools/gate_verdict.py" --home "$HESTIA_HOME" 2>&1) || rc=$?
    printf '%s\n' "$out" | while IFS= read -r line; do log "$line"; done
    case "$rc" in
        0) log "gate certification: VERIFIED — the daemon judged exactly these bytes against the vault." ;;
        2) log "gate certification: PENDING — this install changed gate bytes the daemon has not"
           log "  judged yet. Re-check after its next pass:"
           log "    python3 $REPO_ROOT/tools/gate_verdict.py --home $HESTIA_HOME --wait 330" ;;
        3) log "gate certification: the installed gates DO NOT match what the operator ratified."
           log "  After a deploy of new hooks this is expected until the operator ratifies the"
           log "  build (POST /api/gates/ratify, operator-gated, witnessed). If this install did"
           log "  not change hooks, a gate changed underneath it: read the chain rows named above." ;;
        4) log "gate certification: UNKNOWN — the daemon could not establish the gate set." ;;
        *) log "gate certification: NOT CERTIFIED — no usable gate status (reader exit $rc): an"
           log "  older daemon, one not restarted since the upgrade, or the reader itself failed."
           log "  Absence of evidence, not a pass." ;;
    esac
    return 0
}

verify_installed_gates || exit 1

# ---- every installed seat gets its seat document (#1186) ------------------------------------
# A registered, hooked seat with no document in the vault has no rendered projection, and the
# shared witness then records none of its allowed acts: every one returns `config.unbacked`,
# silently, because the witness runs detached. On thor, codex and kimi-code were green for a
# day like that until dp wrote their documents by hand. dp, 2026-09-30: "this all needs to be
# automated in the install - we can't expect average users to fuss with this stuff."
#
# The seeder's --add-missing writes the minimum for each installed seat the vault does not
# declare. It never modifies an existing document (the daemon re-checks every member is absent
# under its own lock), and it grants nothing: no role and no scope. A seat with no HESTIA_ROLE
# connects as the society default, role:constellation:member.
#
# NO OUTCOME FAILS THE INSTALL, the same rule as the gate verdict above. The hooks are installed
# either way; a seat left without a document is named here, with the command that repairs it.
add_missing_seat_documents() {
    local seeder="$REPO_ROOT/tools/seed_seat_config.py" out rc=0 apply="--apply"
    log "SEATS (tools/seed_seat_config.py --add-missing)"
    if [ ! -f "$seeder" ]; then
        log "  skipped: no seeder in this checkout ($seeder)"
        return 0
    fi
    if [ ! -f "$HESTIA_HOME/operator.key" ]; then
        log "  skipped: no operator key at $HESTIA_HOME/operator.key, so seat documents cannot be"
        log "  written from here. Every hooked seat needs one, or its allowed acts go unwitnessed."
        log "  As the operator:  HESTIA_HOME=$HESTIA_HOME python3 $seeder --add-missing --apply"
        return 0
    fi
    [ "$DRY_RUN" = "1" ] && apply=""
    out=$(HESTIA_HOME="$HESTIA_HOME" python3 "$seeder" --add-missing $apply 2>&1) || rc=$?
    printf '%s\n' "$out" | while IFS= read -r line; do log "  $line"; done
    if [ "$rc" != "0" ]; then
        warn "seat documents were not all written (seeder exit $rc). Hooked seats without one"
        warn "  record none of their allowed acts. Re-run as the operator:"
        warn "    HESTIA_HOME=$HESTIA_HOME python3 $seeder --add-missing --apply"
    fi
    return 0
}

add_missing_seat_documents || exit 1
