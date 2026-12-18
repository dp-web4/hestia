#!/usr/bin/env bash
# Hestia fleet installer.
#
# Detects platform, downloads the prebuilt binary from GitHub Releases,
# initialises the vault, installs the systemd user unit (Linux) or
# launchd agent (macOS), and prints a smoke-test result.
#
# Idempotent: re-running upgrades the binary and reloads the service
# without touching the vault or chain.
#
# Usage:
#   bash <(curl -fsSL https://raw.githubusercontent.com/dp-web4/hestia/main/deploy/fleet/install.sh)
#
# Or, on a checked-out repo:
#   bash deploy/fleet/install.sh
#
# Environment overrides:
#   HESTIA_VERSION   pin a specific release tag (default: latest)
#   HESTIA_HOME      override install location for state (default: ~/.hestia)
#   HESTIA_BIND      bind address for the daemon (default: 127.0.0.1:7711)
#   HESTIA_SKIP_HOOK if set, do NOT wire ~/.claude/settings.json hooks
#   HESTIA_SKIP_DEPLOY   if set, do NOT install the deploy supervisor (dashboard update button)
#   HESTIA_AUTO_UPDATE   =1 also arms the 4-hourly deploy timer (default: installed but OFF)
#   HESTIA_MEMORY_HIGH   =1 opt into MemoryHigh=1G (default: no memory ceiling)
#
set -euo pipefail

REPO="dp-web4/hestia"
# The release a pin-less install gets. #520: this was a literal (v0.0.3) for two months after
# v0.0.4 shipped -- every curl|sh install got a binary that cannot read v0.0.4's databases, and
# the header above said "default: latest". It resolves GitHub's marked-latest release. There is
# NO floor literal any more (#1444): the v0.0.4 floor outlived three release candidates and no
# release step updated it. A rate-limited API falls back to the releases/latest redirect, which
# is not rate-limited; if neither answers, GitHub is unreachable, the download would fail too,
# and the installer stops and says so.
VERSION="${HESTIA_VERSION:-}"
# The default home, named once: the deploy units are bound to it (step_deploy_supervisor).
HESTIA_HOME_DEFAULT="$HOME/.hestia"
HESTIA_HOME="${HESTIA_HOME:-$HESTIA_HOME_DEFAULT}"
HESTIA_BIND="${HESTIA_BIND:-127.0.0.1:7711}"
# DERIVE, do not enumerate. The first draft of this block listed the workspace roots of
# the machines in this fleet, which is wrong twice: it is a guess on any machine not on
# the list, and it bakes an installation-local path into the public tree — the class
# `tools/public_boundary.py` exists to reject, and it did reject it.
#
# The layout is readable instead of guessable. A checkout install is running THIS FILE out
# of `<workspace>/hestia/deploy/fleet/`, so the workspace is two levels up from the script,
# established from the filesystem on the machine being installed.
#
# A release install (`curl | sh`) has no checkout and no way to know: it keeps the empty
# value, which is the original contract here — inventory reports the scope as unknown
# rather than reporting OK off a guess. An explicit HESTIA_WORKSPACE still wins over both.
if [ -z "${HESTIA_WORKSPACE:-}" ]; then
  _self_dir="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)"
  _repo_root="${_self_dir%/deploy/fleet}"
  if [ "$_repo_root" != "$_self_dir" ] && [ -e "$_repo_root/.git" ]; then
    HESTIA_WORKSPACE="$(dirname -- "$_repo_root")"
  fi
  unset _self_dir _repo_root
fi
# "Keeps the empty value" has to mean SET to empty: under `set -u` an unset name kills the
# install at its first use (the unit heredoc on Linux, the environment report on macOS).
# Every `curl | sh` install without HESTIA_WORKSPACE died that way until the v0.3.0-rc.5
# install smoke, the first run against a published release rather than a checkout.
HESTIA_WORKSPACE="${HESTIA_WORKSPACE:-}"
BIN_DIR="$HOME/.local/bin"
BIN_PATH="$BIN_DIR/hestia"

c_dim()  { printf '\033[2m%s\033[0m\n' "$*"; }
c_ok()   { printf '\033[32m%s\033[0m\n' "$*"; }
c_warn() { printf '\033[33m%s\033[0m\n' "$*"; }
c_err()  { printf '\033[31m%s\033[0m\n' "$*" >&2; }
c_hdr()  { printf '\n\033[1m== %s ==\033[0m\n' "$*"; }

detect_target() {
  local os arch
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$os::$arch" in
    Linux::x86_64)        echo "x86_64-unknown-linux-gnu" ;;
    Linux::aarch64)       echo "aarch64-unknown-linux-gnu" ;;
    Linux::arm64)         echo "aarch64-unknown-linux-gnu" ;;
    Darwin::arm64)        echo "aarch64-apple-darwin" ;;
    Darwin::x86_64)       echo "x86_64-apple-darwin" ;;
    *) c_err "unsupported platform: $os $arch"; exit 1 ;;
  esac
}

step_download() {
  local target="$1" tmpdir url filename checksum_url
  tmpdir="$(mktemp -d)"
  filename="hestia-${VERSION}-${target}.tar.gz"
  url="https://github.com/${REPO}/releases/download/${VERSION}/${filename}"
  checksum_url="${url}.sha256"
  c_hdr "downloading $filename"
  c_dim "$url"
  if ! curl -fsSL "$url" -o "$tmpdir/$filename"; then
    c_err "download failed; check that ${VERSION} has a release with ${filename}"
    if [ "$target" = x86_64-apple-darwin ]; then
      # Intel Mac builds start with the first release cut after hestia#1845; v0.4.0-rc.1 and
      # earlier have none, so this is the expected failure for those (and for latest until then).
      c_err "intel mac builds are published only from the first release after v0.4.0-rc.1;"
      c_err "for an older release use 'cargo install hestia' instead"
    fi
    exit 1
  fi
  # P0 (public-release): verify SHA-256 checksum. Signatures will be added in
  # the next phase (minisign/cosign) — this step at least detects corruption
  # or accidental mismatches and prepares the installer shape.
  if curl -fsSL "$checksum_url" -o "$tmpdir/$filename.sha256" 2>/dev/null; then
    (
      cd "$tmpdir"
      # macOS ships `shasum`, not `sha256sum` (found by install smoke, web4#904: every macOS
      # install refused a correct download). Same `<hex>  <name>` check-file format for both.
      if command -v sha256sum >/dev/null 2>&1; then sumcheck=(sha256sum -c)
      else sumcheck=(shasum -a 256 -c); fi
      if ! "${sumcheck[@]}" "$filename.sha256" >/dev/null 2>&1; then
        c_err "SHA-256 checksum verification failed for $filename"
        exit 1
      fi
      c_ok "SHA-256 checksum verified"
    )
  else
    c_warn "no checksum file found at $checksum_url — proceeding without verification"
  fi
  tar -xzf "$tmpdir/$filename" -C "$tmpdir"
  mkdir -p "$BIN_DIR"
  install -m 0755 "$tmpdir/hestia-${VERSION}-${target}/hestia" "$BIN_PATH"
  c_ok "installed $BIN_PATH"
  "$BIN_PATH" --version || true
  rm -rf "$tmpdir"
}

step_vault() {
  c_hdr "vault"
  mkdir -p "$HESTIA_HOME"
  chmod 700 "$HESTIA_HOME"
  local pp="$HESTIA_HOME/.passphrase"
  # Read the vault state BEFORE minting, so the mint can be honest about what it
  # is about to do. The bad case: a vault sealed out-of-band (its passphrase held
  # somewhere other than this file -- e.g. inline in a launchd plist, McNugget
  # 2026-07-25) plus a missing .passphrase. We then mint a FRESH secret, find
  # vault.enc already present, leave it alone, and hand the daemon a key that
  # does not open it. Two green lines, an unopenable vault, nothing said so.
  local vault_pre=no
  [ -f "$HESTIA_HOME/vault.enc" ] && vault_pre=yes
  if [ -f "$pp" ] && [ -s "$pp" ]; then
    c_dim "passphrase exists; leaving alone"
  elif [ "$vault_pre" = yes ]; then
    c_warn "VAULT/PASSPHRASE MISMATCH: $HESTIA_HOME/vault.enc exists but $pp does not."
    c_warn "  This vault was sealed with a secret held somewhere else. A generated one will NOT open it."
    c_warn "  Recover the real passphrase first (check launchd plists / systemd units for an inline"
    c_warn "  HESTIA_PASSPHRASE), write it to $pp mode 600, and re-run. Skipping generation."
  else
    if command -v openssl >/dev/null 2>&1; then
      openssl rand -base64 30 | tr -d '\n' > "$pp"
    else
      # Fallback: /dev/urandom + base64 from python (always present)
      head -c 24 /dev/urandom | python3 -c "import sys,base64; sys.stdout.write(base64.b64encode(sys.stdin.buffer.read()).decode())" > "$pp"
    fi
    chmod 600 "$pp"
    c_ok "generated passphrase at $pp (mode 600)"
  fi
  local vault="$HESTIA_HOME/vault.enc"
  if [ -f "$vault" ]; then
    c_dim "vault already initialised at $vault"
  else
    HESTIA_PASSPHRASE="$(cat "$pp")" \
      HESTIA_HOME="$HESTIA_HOME" \
      "$BIN_PATH" init
    c_ok "vault initialised"
  fi
}

step_service_linux() {
  c_hdr "systemd user service"
  local unit_dir="$HOME/.config/systemd/user"
  local unit="$unit_dir/hestia.service"
  mkdir -p "$unit_dir"
  cat > "$unit" <<UNIT
[Unit]
Description=Hestia local-first Web4 trust daemon
Documentation=https://github.com/dp-web4/hestia
# NOT After=default.target. This unit is WantedBy=default.target; ordering it
# *after* the target that wants it is the latent charge. It does NOT cycle on
# its own -- systemd refuses to build the two-node loop ("Don't create loops"):
# a target skips its implicit "order me after what I want" edge for any unit
# that declares a contradicting order. The cycle needs a THIRD unit to bridge:
#   default.target -> watcher (implicit) -> hestia (After=hestia.service)
#                  -> default.target (the bad line)
# systemd breaks that by DELETING a start job, and the victim is whichever unit
# closes the loop -- not necessarily this one. On CBP it silently deleted both
# member-mesh watchers at every boot: the mesh was "enabled" and never ran.
# Found 2026-07-25, the first reboot after the mesh was armed.
# Reboot-free detector: wanted-but-not-ordered == loop-avoidance already fired.
# (No backticks in this heredoc: it is unquoted, so they would be command
# substitution and silently eat the text -- which is what happened to the
# original of this comment.)

# Bound the retry loop. NOT because a start limit was missing: systemd already
# applies StartLimitIntervalSec=10s / StartLimitBurst=5 by default (measured on
# CBP's live unit, which declares neither and still reads 10s/5). The limit was
# there and structurally could not fire -- at RestartSec=5s at most 2-3 attempts
# land in any 10s window, so a burst of 5 is unreachable, the unit never enters
# failed, and nothing reports it broken (nomad: 289 consecutive restarts against
# status=226/NAMESPACE under a WSL kernel).
# The fix is a window WIDER than burst x RestartSec, not the setting's presence:
# 5 x 5s = 25s, so 120s trips. Writing StartLimitIntervalSec=10 here would
# reproduce the forever-loop exactly. Keep this in sync with RestartSec below.
# These are [Unit] keys, not [Service] -- they moved in systemd 229, and are
# silently ignored anywhere else (verify_service_linux probes 1b/1c).
# Measured, not asserted (CBP, systemd 255.4/WSL2, two units identical but for
# the window): 120 -> failed at t=30s on the 5th start ("Start request repeated
# too quickly"); 10 -> 13 restarts at t=70s and still climbing. Probe 1d now
# enforces "keep in sync" instead of leaving it to this comment.
# Boundary, also measured (four units, only the window differing): 20 and 25
# both climb past 15 restarts at t=80s without firing; 30 fails at 5. systemd
# permits burst starts per window and refuses the burst+1-th, which lands at
# burst x RestartSec -- so a window of (burst-1) x RestartSec never fires, and
# window == burst x RestartSec is decided by sub-second jitter. Hence "wider
# than", strictly.
StartLimitIntervalSec=120
StartLimitBurst=5

[Service]
Type=simple
ExecStart=%h/.local/bin/hestia serve --bind ${HESTIA_BIND}
Environment=HESTIA_HOME=${HESTIA_HOME}
Environment=RUST_LOG=warn
# THE GAUGE'S ONLY INPUT. \`deployment_health\` reads this env var and has NO fallback:
# unset means \`deployment_health_from_path(None)\` -> state "unknown". It was present in
# deploy/templates/hestia.service and MISSING here, and this heredoc is what actually
# installs — so running this script would have rewritten the live unit without it and taken
# the deployment badge from "stale" (a signal) to "unknown" (no signal), silently. The tool
# you reach for to deploy would have disabled the instrument that tells you whether the
# deploy landed. Found 2026-08-24 while answering "what are the obstacles to deployment".
Environment=HESTIA_CURRENT_BUILD_FILE=${HESTIA_HOME}/current-build.json
# ARENA CAP (#354). glibc allocates one 64 MB arena per thread up to 8 x cores — a 4 GB
# fragmentation ceiling on an 8-core host. An arena only returns memory by trimming its
# TOP, so one live allocation above a freed block pins the whole region and every heavy
# read permanently claims arena space. Measured on CBP 2026-08-24 at ~20h uptime: 21 arenas
# of exactly 64.0 MB, RSS 1,767 MB against an all-time peak of 1,777 MB — essentially
# nothing ever returned.
#
# That RSS floor is what makes the box swap, which makes the daemon slow under its single
# global lock, which makes gate calls exceed budget and DENY writes fleet-wide (377
# gate-unavailable events on 2026-08-23, peaking at 65/hour against a 64/DAY baseline).
# Daemon memory is a governance-availability parameter.
#
# 2 rather than 1: a single arena serialises allocation across ~12 tokio threads. This
# workload is I/O-bound on SQLCipher, so the contention is cheap and the fragmentation
# surface drops ~30x. Paired with malloc_trim(0) on the daemon's maintenance tick.
Environment=MALLOC_ARENA_MAX=2
# MEMORY CEILING (#592). 1G is a provisional starting bound, not 3x headroom: process
# RSS excludes page cache, kernel memory, and child processes charged to this cgroup.
# Validate the value from MemoryCurrent/MemoryPeak and memory.stat during the #592 soak.
# Above MemoryHigh, anonymous memory can swap and allocating threads throttle; gate
# timeouts fail closed, and Restart=on-failure does not fire. Track memory.events high
# and gate-unavailable frequency before treating the bound as validated. This is not the
# hard MemoryMax kill switch. MemoryHigh is OFF by default: HESTIA_MEMORY_HIGH=1
# renders hestia.service.d/10-memory-high.conf; no MemoryHigh assignment appears here.
# The workspace the daemon hands to agent-inventory when the dashboard asks for the
# read list. Without it the inventory falls back to a compiled-in default that is only
# correct on the machine it was written on, and — correctly — degrades its whole report
# to UNKNOWN rather than reporting OK off a guess (thor, agent-inventory review §5).
# Per-machine and derived above from where this script sits, not from a list of layouts.
Environment=HESTIA_WORKSPACE=${HESTIA_WORKSPACE}
NoNewPrivileges=true
ProtectSystem=strict
ProtectHome=read-only
ReadWritePaths=${HESTIA_HOME}
PrivateTmp=true
Restart=on-failure
RestartSec=5s
StandardOutput=journal
StandardError=journal

[Install]
WantedBy=default.target
UNIT
  if [ "${HESTIA_MEMORY_HIGH:-0}" = "1" ]; then
    mkdir -p "$unit_dir/hestia.service.d"
    cat > "$unit_dir/hestia.service.d/10-memory-high.conf" <<'UNIT'
[Service]
MemoryHigh=1G
UNIT
    chmod 644 "$unit_dir/hestia.service.d/10-memory-high.conf"
  else
    rm -f "$unit_dir/hestia.service.d/10-memory-high.conf"
  fi
  # `cat >` inherits the caller's umask, so a permissive umask writes a
  # world-writable unit (nomad's live unit was mode 755, which systemd-analyze
  # warns on). Pin it rather than depend on the environment.
  chmod 644 "$unit"
  systemctl --user daemon-reload
  if systemctl --user is-active --quiet hestia.service; then
    systemctl --user restart hestia.service
    c_ok "restarted hestia.service"
  else
    systemctl --user enable --now hestia.service
    c_ok "enabled + started hestia.service"
  fi
  # Linger so the service survives session logout (matters for headless boxes).
  if ! loginctl show-user "$USER" 2>/dev/null | grep -q 'Linger=yes'; then
    sudo loginctl enable-linger "$USER" 2>/dev/null || \
      c_warn "could not enable-linger (sudo may have prompted); service will stop on logout until you run: sudo loginctl enable-linger $USER"
  fi

  verify_service_linux
}

# Normalise a systemd timespan to seconds: "120", "120s", "2min", "1min 30s",
# "1h", "500ms", "infinity". Prints NOTHING when it cannot parse -- callers must
# treat empty as UNKNOWN, never as a match. Needed because systemd echoes a
# written 120 back as "2min", so comparing the rendered strings would report a
# working setting as broken.
_timespan_secs() {
  awk -v s="$1" 'BEGIN{
    if (s == "") exit
    if (s == "infinity") { print "infinity"; exit }
    if (s ~ /^[0-9]+$/)  { print s + 0; exit }
    t = 0; ok = 0
    while (match(s, /[0-9]+(us|ms|min|s|m|h|d)/)) {
      tok = substr(s, RSTART, RLENGTH); s = substr(s, RSTART + RLENGTH)
      v = tok + 0; u = tok; sub(/^[0-9]+/, "", u)
      if (u == "us") v /= 1000000; else if (u == "ms") v /= 1000
      else if (u == "min" || u == "m") v *= 60
      else if (u == "h") v *= 3600; else if (u == "d") v *= 86400
      t += v; ok = 1
    }
    if (ok) print t
  }'
}

# Post-install verification. The recurring defect this guards is "install
# reported success, unit never ran, nothing said so" -- an `enabled` unit reads
# as "will come back" when it may not. Reports inspectable evidence and warns;
# it does NOT fail the install, because the caller decides what the evidence is
# worth. Two known instances: the default.target ordering cycle (2026-07-25) and
# the unbounded 226/NAMESPACE restart loop on WSL (nomad, 289 retries).
verify_service_linux() {
  c_hdr "post-install verification"

  # NOTE on style: this runs under `set -euo pipefail`, and verification must
  # never abort an otherwise-good install. So every probe is `|| true`, and no
  # probe puts a pipeline in an `if` condition -- `grep -q` exits early, which
  # SIGPIPEs the upstream systemctl, and under pipefail the pipeline would then
  # report failure on exactly the runs where the pattern DID match. Capture
  # first, test the string second.

  local unit_file="$HOME/.config/systemd/user/hestia.service"

  # 1. The unit as written must parse. Catches typo'd/misplaced keys -- e.g.
  #    StartLimit* in [Service] instead of [Unit], which systemd silently ignores.
  #    It does NOT catch the ordering cycle, and must not be cited as evidence
  #    that a unit is cycle-free. Measured on CBP (systemd 255.4): against a unit
  #    carrying both After=default.target and WantedBy=default.target, verify
  #    prints nothing and exits 0 -- equally clean before and after the repair.
  #    It never builds a job transaction, so it cannot see a transaction-time
  #    property. Probes 2a-2c are the cycle evidence; this one is "it parses".
  local vout
  vout=$(systemd-analyze --user verify "$unit_file" 2>&1 || true)
  if [ -n "$vout" ]; then
    c_warn "systemd-analyze verify reported:"; printf '%s\n' "$vout"
  else
    c_ok "unit verifies clean"
  fi

  # 1b. Toolchain-free check of StartLimit* placement. Probe 1 does catch the
  #     misplacement -- but only when systemd-analyze actually speaks. Measured:
  #     a stub that exits 0 silently makes probe 1 print "verifies clean" on a
  #     unit with StartLimit* in [Service]; the key is written, ignored by
  #     systemd, and reported green. (A genuinely absent binary is fine: the
  #     "command not found" lands in $vout and warns.) This check needs neither
  #     the toolchain nor a bus.
  local bad_section
  bad_section=$(awk '
    /^[[:space:]]*\[/            { sect = $0 }
    /^[[:space:]]*StartLimit[A-Za-z]*=/ { if (sect != "[Unit]") print "    " sect "  " $0 }
  ' "$unit_file" 2>/dev/null || true)
  if [ -n "$bad_section" ]; then
    c_warn "StartLimit* in the wrong section -- [Unit] keys since systemd 229, ignored where they are:"
    printf '%s\n' "$bad_section"
  else
    c_ok "StartLimit* placement ok (or absent)"
  fi

  # 1c. Readback: did the written StartLimitIntervalSec actually take effect?
  #     Independent of 1b -- catches "right section, still not live" (missing
  #     daemon-reload, a drop-in override). Bus-gated: with no user bus
  #     `systemctl --user show` prints nothing, and empty must read UNKNOWN,
  #     never OK. That exact false-CLEAN is what c510b1e fixed in probe 2c; do
  #     not reintroduce it here. Compare normalised seconds rather than the
  #     rendered string -- systemd echoes 120 back as "2min".
  local written effective ws es
  written=$(awk -F= '/^[[:space:]]*StartLimitIntervalSec=/ {gsub(/[[:space:]]/,"",$2); v=$2} END{print v}' \
              "$unit_file" 2>/dev/null || true)
  if [ -n "$written" ]; then
    effective=$(systemctl --user show hestia.service -p StartLimitIntervalUSec --value 2>/dev/null || true)
    ws=$(_timespan_secs "$written"); es=$(_timespan_secs "$effective")
    if [ -z "$effective" ]; then
      c_warn "StartLimit readback UNKNOWN: no reachable user bus. Probe 1b above is the witness here."
    elif [ -z "$ws" ] || [ -z "$es" ]; then
      c_warn "StartLimit readback UNKNOWN: could not parse written='$written' effective='$effective'."
    elif [ "$ws" != "$es" ]; then
      c_warn "StartLimitIntervalSec=$written written but NOT in effect (live value: $effective)."
      c_warn "  systemd did not take it. Check the section ([Unit], not [Service]) and daemon-reload."
    else
      c_ok "StartLimitIntervalSec=$written is in effect ($effective)"
    fi
  fi

  # 1d. Reachability: CAN the start limit fire at all? Present-and-in-effect is
  #     not the property that matters. systemd counts starts per window, so a
  #     window <= burst x RestartSec can never be filled and the limit is decor.
  #     This is not hypothetical -- it is the actual mechanism behind nomad's 289
  #     restarts on 226/NAMESPACE: the unit declared neither key, inherited the
  #     10s/5 default, and at RestartSec=5s only 2-3 attempts land per window.
  #     Measured on CBP (systemd 255.4, WSL2), two units identical but for the
  #     window: 120 -> failed at t=30s on the 5th start ("Start request repeated
  #     too quickly"); 10 -> 13 restarts at t=70s, still climbing.
  #     The template says "keep in sync with RestartSec"; a comment stating a
  #     rule nothing enforces is the same class of defect as the rest of this
  #     campaign. This probe enforces it.
  #     NOTE: a unit stopped by the start limit keeps Result=exit-code -- it does
  #     NOT become start-limit-hit (measured). Do not key a detector on Result;
  #     ActiveState=failed and the journal line are the witnesses.
  #     DO NOT TIGHTEN the "<=" below to "<", and do not re-derive the threshold
  #     as (burst-1) x RestartSec. That derivation assumes the burst-th start is
  #     the one refused; systemd permits burst starts per window and refuses the
  #     burst+1-th, which lands at burst x RestartSec. Measured on CBP, four
  #     units differing only in the window (burst=5, RestartSec=5s): 20 -> 15
  #     restarts at t=80s and still climbing; 25 -> same, still climbing; 30 ->
  #     failed at 5 starts. So (burst-1) x RestartSec = 20s does not fire, and
  #     at window == burst x RestartSec the refusing start landed at t~=25.0s
  #     against a 25s window -- sub-second jitter decides, and here it decided
  #     against firing. Warning on "<=" is the boundary, not slack above it.
  local restart_pol iv bu rs ivs rss need verdict
  restart_pol=$(systemctl --user show hestia.service -p Restart --value 2>/dev/null || true)
  if [ -z "$restart_pol" ]; then
    c_warn "start-limit reachability UNKNOWN: no reachable user bus."
  elif [ "$restart_pol" = no ]; then
    c_ok "start-limit reachability n/a (Restart=no)"
  else
    iv=$(systemctl --user show hestia.service -p StartLimitIntervalUSec --value 2>/dev/null || true)
    bu=$(systemctl --user show hestia.service -p StartLimitBurst --value 2>/dev/null || true)
    rs=$(systemctl --user show hestia.service -p RestartUSec --value 2>/dev/null || true)
    ivs=$(_timespan_secs "$iv"); rss=$(_timespan_secs "$rs")
    if [ "$ivs" = infinity ]; then
      c_ok "start-limit reachability ok (window is infinity)"
    elif [ -z "$ivs" ] || [ -z "$rss" ] || [ "$rss" = infinity ] || [ -z "$bu" ]; then
      c_warn "start-limit reachability UNKNOWN: window='$iv' burst='$bu' RestartSec='$rs'."
    else
      need=$(awk -v b="$bu" -v r="$rss" 'BEGIN{ printf "%g", b * r }' 2>/dev/null || true)
      verdict=$(awk -v i="$ivs" -v n="$need" 'BEGIN{ print (i <= n) ? "bad" : "ok" }' 2>/dev/null || true)
      if [ "$verdict" = bad ]; then
        c_warn "START LIMIT UNREACHABLE: window $iv <= burst($bu) x RestartSec($rs) = ${need}s."
        c_warn "  The limit is configured and can never fire; a persistent failure retries forever"
        c_warn "  and the unit never enters 'failed'. This is nomad's 289-restart loop."
        c_warn "  Fix: widen StartLimitIntervalSec past ${need}s (or lengthen RestartSec)."
      elif [ "$verdict" = ok ]; then
        c_ok "start-limit reachable (window $iv > burst($bu) x RestartSec($rs) = ${need}s)"
      else
        c_warn "start-limit reachability UNKNOWN: could not compare window='$iv' need='$need'."
      fi
    fi
  fi

  # 2a. On-disk check: the dormant charge. Works with NO user bus at all, which
  #     matters because this probe gets run from headless mesh sessions where
  #     `systemctl --user` reaches nothing. This is the only honest witness there
  #     (HUB and sprout both hit exactly that, 2026-07-24/25).
  local line_present=no
  if [ -f "$unit_file" ] && grep -qE '^[[:space:]]*After=([^#]*[[:space:]])?default\.target([[:space:]]|$)' "$unit_file"; then
    line_present=yes
    c_warn "ORDERING-CYCLE LINE PRESENT on disk: $unit_file declares After=default.target"
    c_warn "  Fix: sed -i '/^After=default\\.target\$/d' $unit_file && systemctl --user daemon-reload"
  else
    c_ok "no After=default.target on disk"
  fi

  # 2b. Is the charge ARMED? The line alone does not detonate -- it needs a third
  #     unit bridging default.target -> watcher -> hestia -> default.target. A box
  #     with the line but no bridge is dormant (sprout); a box with both is one
  #     reboot from silently losing that watcher (cbp was).
  local bridges
  bridges=$(grep -lE '^[[:space:]]*After=([^#]*[[:space:]])?hestia\.service([[:space:]]|$)' \
              "$HOME"/.config/systemd/user/*.service 2>/dev/null || true)
  if [ "$line_present" = yes ]; then
    if [ -n "$bridges" ]; then
      c_warn "  ARMED: these units bridge the loop and can have their start job deleted at next boot:"
      printf '    %s\n' $bridges
    else
      c_warn "  dormant: no unit currently declares After=hestia.service, so nothing closes the loop yet."
      c_warn "  Still fix it -- adding any such watcher later arms it silently."
    fi
  fi

  # 2c. Runtime fingerprint, via the live user manager: wanted-but-not-ordered
  #     means loop-avoidance already fired. Corroborates 2a from the manager's
  #     own graph -- but ONLY if the bus is actually reachable. With no user bus
  #     `systemctl --user show` returns empty and the naive test reads "clean" on
  #     a box that is in fact latent. Empty output is UNKNOWN, never CLEAN.
  #     Match whole space-delimited tokens: a bare `grep hestia.service` also
  #     hits a unit merely named like it (myhestia.service).
  local wants after
  wants=" $(systemctl --user show default.target -p Wants --value 2>/dev/null || true) "
  after=" $(systemctl --user show default.target -p After --value 2>/dev/null || true) "
  if [ -z "${wants// /}" ] && [ -z "${after// /}" ]; then
    c_warn "runtime fingerprint UNKNOWN: no reachable user bus (empty systemctl output)."
    c_warn "  Not a clean result -- the on-disk check above is the authoritative one here."
    c_warn "  To query the real manager: export XDG_RUNTIME_DIR=/run/user/\$(id -u) and re-run."
  elif [ "${wants#* hestia.service }" != "$wants" ] && [ "${after#* hestia.service }" = "$after" ]; then
    c_warn "LATENT ORDERING CYCLE (runtime): hestia.service is wanted by default.target but not ordered after it."
    c_warn "  systemd's loop-avoidance has already fired; a bridging unit can lose its start job at boot."
  else
    c_ok "runtime fingerprint clean (bus reachable, ordering acyclic)"
  fi

  # 3. Cycles are logged against the target and the DELETED victim, never against
  #    hestia.service -- so this must not filter by unit.
  local cyc
  cyc=$(journalctl --user -b 2>/dev/null | grep -i 'ordering cycle\|deleted to break' | tail -5 || true)
  if [ -n "$cyc" ]; then
    c_warn "this boot's journal contains ordering-cycle breakage:"
    printf '%s\n' "$cyc"
  fi

  # 4. active, not merely enabled.
  if systemctl --user is-active --quiet hestia.service; then
    c_ok "hestia.service is active"
  else
    local state
    state=$(systemctl --user is-active hestia.service 2>&1 || true)
    c_warn "hestia.service is NOT active (state: $state)"
    c_warn "  'enabled' alone does not mean it is running; see: journalctl --user -u hestia.service -b"
  fi
}

step_service_macos() {
  c_hdr "launchd user agent"
  local agent_dir="$HOME/Library/LaunchAgents"
  # The label hestia-deploy restarts (its LAUNCHD_LABEL default) and the fleet's Mac runs. This
  # was `io.hestia.tools` until 2026-09-28, so a seat installed here was one deploy could not
  # restart without HESTIA_LAUNCHD_LABEL set by hand.
  local label="com.web4.hestia.daemon"
  local plist="$agent_dir/$label.plist"
  local legacy="$agent_dir/io.hestia.tools.plist"
  mkdir -p "$agent_dir"
  cat > "$plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>${label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>${HOME}/.local/bin/hestia</string>
    <string>serve</string>
    <string>--bind</string>
    <string>${HESTIA_BIND}</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>HESTIA_HOME</key><string>${HESTIA_HOME}</string>
    <key>HESTIA_CURRENT_BUILD_FILE</key><string>${HESTIA_HOME}/current-build.json</string>
    <key>HESTIA_WORKSPACE</key><string>${HESTIA_WORKSPACE:-}</string>
    <key>HOME</key><string>${HOME}</string>
    <key>RUST_LOG</key><string>warn</string>
  </dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>StandardOutPath</key><string>${HESTIA_HOME}/hestia.log</string>
  <key>StandardErrorPath</key><string>${HESTIA_HOME}/hestia.err</string>
</dict>
</plist>
PLIST
  # The values above go into XML as written. A home or workspace path containing `&` or `<`
  # makes the file invalid, and launchd refuses an invalid agent without saying why. Say why.
  if ! plutil -lint "$plist" >/dev/null 2>&1; then
    c_err "the generated agent $plist is not a valid plist (a path with & or < in it?). Nothing was started."
    plutil -lint "$plist" >&2 || true
    exit 1
  fi
  # A seat installed under the OLD label would otherwise keep a second hestia contending for
  # the same port -- the collision probe 2 below warns about. Retire it: it is ours by name.
  if [ -f "$legacy" ]; then
    launchctl bootout "gui/$(id -u)/io.hestia.tools" 2>/dev/null || true
    mv "$legacy" "$legacy.retired-$(date +%Y%m%d)"
    c_warn "retired the old io.hestia.tools agent (kept as $legacy.retired-*)"
  fi
  # bootout/bootstrap, not unload/load: the latter are deprecated and report nothing useful.
  launchctl bootout "gui/$(id -u)/$label" 2>/dev/null || true
  launchctl bootstrap "gui/$(id -u)" "$plist"
  c_ok "bootstrapped $plist"

  verify_service_macos "$plist" "$label"
}

# launchd's PID for a label, or empty. `launchctl list <label>` prints a plist-ish
# dict and exits non-zero when the label is not loaded at all.
macos_agent_pid() {
  launchctl list "$1" 2>/dev/null | sed -n 's/.*"PID"[[:space:]]*=[[:space:]]*\([0-9]*\);.*/\1/p' | head -1 || true
}

# Prints the path if this plist sets KeepAlive to the literal <true/>; silent otherwise.
# The thing being asked is "what is KeepAlive's VALUE", and neither grep scope answers it:
#   line-scope  -- `<key>KeepAlive</key>[[:space:]]*<true/>` only matches when key and
#                  value share a line. That is the form the heredoc above writes; the
#                  canonical form `plutil` emits, and what a hand-written plist looks
#                  like, puts <true/> on the NEXT line. Measured (GNU grep 3.11): the
#                  two-line and `<true />` forms both read CLEAN.
#   file-scope  -- "<key>KeepAlive</key> somewhere AND <true/> somewhere", the shape
#                  probe 2 uses for `hestia`+`serve`, WARNS ON OUR OWN PLIST: RunAtLoad
#                  supplies the <true/> and KeepAlive is a dict. Measured: it flags the
#                  repo template, the plist written above, and KeepAlive{Crashed:true}.
#                  A probe that fires on its own known-good output is not the safe
#                  direction -- it teaches the operator to skip the whole section.
# So: adjacency, across lines, with comments removed first (a commented-out decoy must
# not fire; a comment BETWEEN key and value must not hide it). Comments are stripped
# with index(), not a regex, because an XML comment may legally contain ">". `[ \t]`
# rather than [[:space:]] -- newlines are already folded to spaces, and character
# classes are not safe on every awk this may meet. Verified identical on gawk 5.2.1,
# mawk and nawk (BWK awk, macOS's).
# Known limit: this reads text, not structure. `plutil -extract KeepAlive xml1 -o -`
# is the right tool and plutil is already a hard dependency (probe 1) -- but this was
# written on Linux and could not be executed against it. Shipping an unrun command is
# the defect this file is about. Left for the Mac; see the PR thread.
plist_uncond_keepalive() {
  # plutil answers the actual question -- is KeepAlive's VALUE the boolean true -- through the
  # plist PARSER, so comments, line breaks and `<true />` spacing cannot fool it. Measured on
  # macOS (McNugget, 2026-09-28): `plutil -type KeepAlive` says bool / dictionary / (absent,
  # non-zero); a dict value is conditional and never flagged; an XML-commented decoy is ignored.
  # The awk text reading below stays as the fallback for a machine without plutil, which is
  # only ever reached off macOS.
  if command -v plutil >/dev/null 2>&1; then
    if [ "$(plutil -type KeepAlive "$1" 2>/dev/null)" = bool ] \
       && [ "$(plutil -extract KeepAlive raw "$1" 2>/dev/null)" = true ]; then
      printf '%s\n' "$1"
    fi
    return 0
  fi
  awk -v f="$1" '
    { doc = doc $0 " " }
    END {
      while ((i = index(doc, "<!--")) > 0) {
        keep = keep substr(doc, 1, i - 1)
        rest = substr(doc, i + 4)
        j = index(rest, "-->")
        if (j == 0) { doc = ""; break }   # unterminated comment: drop the remainder
        doc = substr(rest, j + 3)
      }
      doc = keep doc
      if (doc ~ /<key>KeepAlive<\/key>[ \t]*<true[ \t]*\/>/) print f
    }
  ' "$1" 2>/dev/null || true
}

# The macOS half of verify_service_linux. Same defect class, different platform,
# and the platform is strictly worse at reporting it (mcnugget, forum 2026-07-25):
#   - `launchctl load` succeeds on a syntactically valid plist and says NOTHING
#     about whether the process runs. `c_ok "loaded"` above is not evidence.
#   - there is no `failed` state to check. KeepAlive respawns forever by design;
#     ThrottleInterval bounds the rate, not the count. So "is it enabled" is
#     unanswerable-by-construction here -- the only honest probe is LIVENESS OVER
#     TIME (same pid across two samples), which is what probe 4 does.
#   - observed instance on the one Mac in the fleet: `com.dp-web4.supervisor`,
#     loaded, no pid, LastExitStatus 78 (EX_CONFIG), silent about all of it.
# Same style discipline as the Linux side: every probe `|| true`, capture first
# and test the string second, warn but never gate.
verify_service_macos() {
  local plist="$1" label="$2"
  c_hdr "post-install verification"

  # 1. The plist as written must parse. Analogue of `systemd-analyze verify`:
  #    launchctl will refuse a malformed file, but say so unhelpfully.
  local lint
  lint=$(plutil -lint "$plist" 2>&1 || true)
  case "$lint" in
    *OK*) c_ok "plist lints clean" ;;
    *)    c_warn "plutil -lint reported:"; printf '%s\n' "$lint" ;;
  esac

  # 2. Label drift: is some OTHER agent already serving hestia under a different
  #    label? The repo template was `io.hestia.tools` until 2026-09-28; McNugget has been running
  #    `com.web4.hestia.daemon` since 2026-05-21 and ROSTER.md certifies THAT one.
  #    Installing here does not replace it -- it adds a second agent contending for
  #    the same port, and whichever loses is invisible in both.
  #    Match FILE-scope, not line-scope: `hestia serve` is one line in our template
  #    but two separate <string> elements in a hand-written plist (McNugget's is
  #    /opt/homebrew/bin/hestia + serve as distinct array entries), and a
  #    line-anchored regex reads CLEAN on precisely the drift it exists to catch.
  #    Verified: a line-scoped version of this probe missed McNugget's shape.
  local others=""
  local cand
  for cand in "$HOME"/Library/LaunchAgents/*.plist; do
    [ -f "$cand" ] || continue
    [ "$cand" = "$plist" ] && continue
    grep -q 'hestia' "$cand" 2>/dev/null || continue
    grep -q 'serve'  "$cand" 2>/dev/null || continue
    others="${others:+$others
}$cand"
  done
  if [ -n "$others" ]; then
    c_warn "LABEL DRIFT: other LaunchAgents also run 'hestia serve':"
    # read-loop, not `printf %s\\n $var`: macOS paths have spaces in them.
    printf '%s\n' "$others" | while IFS= read -r f; do c_warn "    $f"; done
    c_warn "  Two agents, one bind address. Unload the stale one before trusting this install:"
    c_warn "    launchctl bootout gui/\$(id -u)/<label>   # then confirm only one pid answers on ${HESTIA_BIND}"
  else
    c_ok "no competing hestia agent in ~/Library/LaunchAgents"
  fi

  # 3. Loaded WITH a pid, not merely loaded. This is the exit-78 shape.
  local pid1
  pid1=$(macos_agent_pid "$label")
  if [ -z "$pid1" ]; then
    local st
    st=$(launchctl list "$label" 2>&1 | sed -n 's/.*"LastExitStatus"[[:space:]]*=[[:space:]]*\([0-9-]*\);.*/\1/p' | head -1 || true)
    c_warn "$label is NOT running (no pid). LastExitStatus: ${st:-<label not loaded>}"
    c_warn "  'loaded' alone does not mean it is running; see: tail ${HESTIA_HOME}/hestia.err"
    [ "$st" = "78" ] && c_warn "  78 = EX_CONFIG: the plist loaded but the program rejected its configuration."
    return 0
  fi
  c_ok "$label is running (pid $pid1)"

  # 4. Liveness over time. A crash loop under KeepAlive presents as a HEALTHY
  #    single sample -- there is always a pid, just never the same one. One extra
  #    sample is the whole difference between "running" and "restarting forever".
  sleep 4
  local pid2
  pid2=$(macos_agent_pid "$label")
  if [ -z "$pid2" ]; then
    c_warn "RESPAWN/EXIT: pid $pid1 is gone 4s later and nothing replaced it."
  elif [ "$pid2" != "$pid1" ]; then
    c_warn "CRASH LOOP: pid changed $pid1 -> $pid2 within 4s. launchd has no 'failed' state,"
    c_warn "  so this can respawn indefinitely while every 'is it loaded' check reads green."
    c_warn "  See: tail ${HESTIA_HOME}/hestia.err"
  else
    c_ok "stable across two samples (pid $pid1 held 4s)"
  fi

  # 5. Secret posture of the LaunchAgents dir. READ-ONLY -- reports, never edits:
  #    relocating a vault passphrase is an operator action, not an installer one.
  #    The template deliberately reads the secret from a 600 file and documents
  #    that as the consumer-tier boundary; a plist carrying the literal inverts it,
  #    because plists are world-readable by default and get copied around.
  local inline
  inline=$(grep -lE '<key>HESTIA_PASSPHRASE</key>' "$HOME"/Library/LaunchAgents/*.plist 2>/dev/null || true)
  if [ -n "$inline" ]; then
    c_warn "INLINE VAULT SECRET: these plists carry HESTIA_PASSPHRASE as a literal:"
    printf '%s\n' "$inline" | while IFS= read -r f; do
      c_warn "    $f (mode $(stat -f '%Lp' "$f" 2>/dev/null || echo '?'))"
    done
    c_warn "  The documented boundary is \$HOME/.hestia/.passphrase at mode 600. Operator call --"
    c_warn "  moving it touches the key that opens the vault; do it deliberately, not from a script."
  fi
  # Unconditional KeepAlive. Same line-scope-vs-file-scope trap probe 2 documents,
  # and BOTH scopes are wrong here -- see plist_uncond_keepalive above (HUB caught
  # the line-anchored miss reviewing eed7254; its proposed two-grep fix flags this
  # installer's own plist).
  local uncond=""
  local ka
  for ka in "$HOME"/Library/LaunchAgents/*.plist; do
    [ -f "$ka" ] || continue
    # Found while exercising this loop: a plist we cannot read used to fall through
    # to silence, i.e. "not inspected" rendered as "clean" -- the c510b1e rule, one
    # more time. UNKNOWN is not a pass.
    if [ ! -r "$ka" ]; then
      c_warn "UNREADABLE: $ka -- KeepAlive posture UNKNOWN, not clean"
      continue
    fi
    [ -n "$(plist_uncond_keepalive "$ka")" ] || continue
    uncond="${uncond:+$uncond
}$ka"
  done
  if [ -n "$uncond" ]; then
    c_warn "UNCONDITIONAL KeepAlive in:"
    printf '%s\n' "$uncond" | while IFS= read -r f; do c_warn "    $f"; done
    c_warn "  Respawns even after a clean exit, so a deliberate shutdown is indistinguishable"
    c_warn "  from a crash loop. Prefer KeepAlive{SuccessfulExit:false}, as this template does."
  fi
}

step_workspace_marker() {
  c_hdr "workspace marker"
  # WHY THIS EXISTS. The gate resolves its scope root from, in order: $HESTIA_WORKSPACE in
  # the HOOK PROCESS env, a `.hestia-workspace` marker walked up from cwd, else cwd itself.
  # As of be944a9 those are the only two non-degenerate branches — and MEASURED on
  # 2026-08-18, neither had a producer anywhere in the tree:
  #
  #   * the env branch needs the variable in the harness hook command. No installer writes
  #     that command; `step_claude_hooks` below prints instructions and returns. The hook
  #     lines on every seat are hand-wired, so there is nothing for an installer to set.
  #   * the marker branch had exactly one writer on main, and it was a test fixture
  #     (tools/public_boundary_test.py). No installed seat has ever had the file.
  #
  # So the gate fell through to cwd on every seat: a session launched inside a repo resolved
  # its workspace to that repo, and sibling-repository grants went inert. That is the
  # documented fail-narrow intent, but it was the ONLY reachable state rather than a
  # fallback. This step gives the portable branch its producer.
  #
  # The marker, not the env var, on purpose: it is per-workspace rather than per-hook, so it
  # covers every harness and every seat at once, it survives a hand-edited settings.json, and
  # it needs no gate edit. Content is documentation only — the gate tests presence.
  if [ -z "${HESTIA_WORKSPACE:-}" ]; then
    c_warn "no workspace root detected — skipping .hestia-workspace marker"
    c_warn "  the gate will resolve its scope root to each session's cwd (fail narrow)"
    c_warn "  re-run with: HESTIA_WORKSPACE=/path/to/workspace $0"
    return
  fi
  local marker="$HESTIA_WORKSPACE/.hestia-workspace"
  if [ -f "$marker" ]; then
    c_ok "marker present: $marker"
    return
  fi
  if [ ! -d "$HESTIA_WORKSPACE" ]; then
    c_warn "workspace root does not exist: $HESTIA_WORKSPACE — marker not written"
    return
  fi
  # Written, then READ BACK. `printf` exiting 0 is not evidence the bytes landed on a
  # filesystem this fleet actually runs on (WSL over NTFS has surprised this repo before).
  printf '%s\n' \
    "# hestia workspace root marker." \
    "# Read by the gate's workspace resolution: presence of this file marks the directory" \
    "# as the gate's scope root. Content is ignored." \
    "# Written by deploy/fleet/install.sh. Safe to commit, safe to delete (deleting it" \
    "# narrows scope resolution to each session's cwd, it does not widen anything)." \
    > "$marker"
  if [ -f "$marker" ]; then
    c_ok "marker written: $marker"
  else
    c_err "marker write reported success but the file is absent: $marker"
    return 1
  fi
}

# The deploy supervisor (deploy/from-main): what the dashboard's update / "check for updates"
# button starts, and what its auto-update toggle schedules.
#
# WHY HERE. Until this step the supervisor was a separate once-per-box install in
# deploy/from-main/README.md that no installer ran, so on every box set up from this script the
# dashboard offered an update button that could only fail with "Unit hestia-deploy.service not
# found" (#791, Nomad 2026-09-01; tl-dell 2026-10-16). An operator should not need a README of
# shell lines to get a working update button.
#
# WHAT IT INSTALLS, AND WHAT IT LEAVES OFF. The two deploy clones under $HESTIA_HOME/deploy, the
# hestia-deploy script, the service + timer units with HESTIA_WORKSPACE rendered, and the
# update-check service + timer. The DEPLOY TIMER STAYS OFF unless HESTIA_AUTO_UPDATE=1: nothing
# builds or restarts until the operator clicks update or switches auto-update on in the
# dashboard. The CHECK timer is on: it only reports whether an update is available. A re-run
# never turns an armed timer off and never touches the deploy clones' history.
#
# WHEN IT SKIPS (and says so). The supervisor builds hestia main from source, so it needs a
# checkout install (a resolved HESTIA_WORKSPACE) with git and cargo. A release install
# (`curl | sh`) tracks releases, not main, and is updated by re-running this script; converting
# it to main-tracking is a choice this step does not make for it. macOS: the launchd agent's
# binary path must be derived from the daemon's registration (README), so it is not automated
# here yet.
# One systemd `Environment=` line for VAR=VALUE that survives systemd's own parser. Unquoted,
# the value is split at whitespace (a workspace under "/home/x/My Projects" became two
# assignments, one of them invalid and dropped: measured with systemd-analyze verify), `%` is
# a specifier, and backslash and quote are special. So: double-quote the whole assignment,
# escape backslash and quote, and double every `%` (systemd.exec(5), systemd.unit(5)
# "Specifiers"). A newline cannot be expressed in a unit file at all: refuse it.
systemd_env_line() {
  local var="$1" val="$2" nl=$'\n'
  case "$val" in *"$nl"*) return 1 ;; esac
  val="${val//\\/\\\\}"
  val="${val//\"/\\\"}"
  val="${val//%/%%}"
  printf 'Environment="%s=%s"\n' "$var" "$val"
}

step_deploy_supervisor() {
  if [ -n "${HESTIA_SKIP_DEPLOY:-}" ]; then
    c_dim "deploy supervisor skipped (HESTIA_SKIP_DEPLOY set)"
    return
  fi
  c_hdr "deploy supervisor (dashboard update button)"
  if [ "$(uname -s)" != Linux ]; then
    c_dim "not automated on $(uname -s) yet: see deploy/from-main/README.md (launchd)"
    return
  fi
  if [ -z "${HESTIA_WORKSPACE:-}" ]; then
    c_dim "release install (no checkout): update by re-running this installer."
    c_dim "  the deploy supervisor builds hestia main from source; to opt in, run this script"
    c_dim "  from a checkout, or see deploy/from-main/README.md"
    return
  fi
  # The deploy units are bound to ~/.hestia (the daemon unit takes HESTIA_HOME since #1444, the
  # deploy units do not yet), and hestia-deploy defaults its clones to
  # ~/.hestia/deploy. Installing for another HESTIA_HOME would put the clones where the
  # supervisor never looks and deploy into a home the daemon does not read. Until the units
  # take HESTIA_HOME from configuration, say so instead of installing a half-wired supervisor.
  if [ "$HESTIA_HOME" != "${HESTIA_HOME_DEFAULT:?}" ]; then
    c_warn "deploy supervisor not installed: HESTIA_HOME is $HESTIA_HOME, but the deploy units"
    c_warn "  run against $HESTIA_HOME_DEFAULT. Install it by hand (deploy/from-main/README.md) if this box"
    c_warn "  should deploy from main, with HESTIA_HOME and HESTIA_DEPLOY_ROOT set in the unit."
    return
  fi
  local missing=""
  command -v git >/dev/null 2>&1   || missing="$missing git"
  command -v cargo >/dev/null 2>&1 || missing="$missing cargo"
  if [ -n "$missing" ]; then
    c_warn "deploy supervisor not installed: needs$missing (it builds hestia main from source)"
    c_warn "  install the missing tool(s) and re-run this installer"
    return
  fi
  local deploy_root="$HESTIA_HOME/deploy" unit_dir="$HOME/.config/systemd/user"
  local src="$deploy_root/hestia/deploy/from-main"
  mkdir -p "$deploy_root" "$unit_dir" "$BIN_DIR"
  # https, not ssh: the units run without an agent or a key, and both repos are public.
  local name
  for name in hestia web4; do
    if [ ! -d "$deploy_root/$name/.git" ]; then
      git clone -q "https://github.com/dp-web4/$name.git" "$deploy_root/$name" \
        || { c_err "clone of $name into $deploy_root failed"; return 1; }
    fi
  done
  if [ ! -f "$src/hestia-deploy.sh" ]; then
    c_err "deploy checkout has no deploy/from-main/hestia-deploy.sh: $deploy_root/hestia"
    return 1
  fi
  install -m 0755 "$src/hestia-deploy.sh" "$BIN_DIR/hestia-deploy"
  # The shipped unit leaves HESTIA_WORKSPACE empty on purpose ("render it from explicit operator
  # configuration"); this installer's resolved workspace is that configuration. The line is
  # replaced by awk reading it from the environment, not by sed: a workspace path containing
  # `|`, `&` or `\` would otherwise be read as sed syntax.
  local env_line
  if ! env_line="$(systemd_env_line HESTIA_WORKSPACE "$HESTIA_WORKSPACE")"; then
    c_err "HESTIA_WORKSPACE contains a newline; a systemd unit cannot carry it"
    return 1
  fi
  if ! ENV_LINE="$env_line" awk '
      $0 == "Environment=HESTIA_WORKSPACE=" { print ENVIRON["ENV_LINE"]; n++; next }
      { print }
      END { exit n == 1 ? 0 : 1 }' \
      "$src/hestia-deploy.service" > "$unit_dir/hestia-deploy.service"; then
    c_err "hestia-deploy.service no longer has exactly one empty HESTIA_WORKSPACE= line: $src"
    return 1
  fi
  install -m 0644 "$src/hestia-deploy.timer" "$unit_dir/hestia-deploy.timer"
  # The update CHECK (report only, never installs): what the dashboard's "check for updates"
  # starts and what keeps its "checked <time>" fresh. Its timer is switched on the first time it
  # is installed; a re-run leaves an operator's later choice alone.
  local check_fresh=0
  [ -f "$unit_dir/hestia-deploy-check.timer" ] || check_fresh=1
  install -m 0644 "$src/hestia-deploy-check.service" "$unit_dir/hestia-deploy-check.service"
  install -m 0644 "$src/hestia-deploy-check.timer" "$unit_dir/hestia-deploy-check.timer"
  # Read back, as the other steps do: a zero exit is not evidence the bytes landed.
  if ! grep -qxF -- "$env_line" "$unit_dir/hestia-deploy.service"; then
    c_err "hestia-deploy.service was written without HESTIA_WORKSPACE: $unit_dir/hestia-deploy.service"
    return 1
  fi
  # And have systemd itself parse it, where it can: an assignment it splits or rejects is a
  # warning on stderr with exit 0, so the warning is what is checked.
  if command -v systemd-analyze >/dev/null 2>&1; then
    local verify
    verify="$(systemd-analyze verify "$unit_dir/hestia-deploy.service" 2>&1 || true)"
    case "$verify" in
      *"nvalid environment"*|*"Failed to resolve"*)
        c_err "systemd does not parse the rendered unit: $verify"
        return 1 ;;
    esac
  fi
  systemctl --user daemon-reload
  c_ok "deploy supervisor installed: the dashboard update button works"
  if [ "$check_fresh" = 1 ]; then
    systemctl --user enable --now hestia-deploy-check.timer
    c_ok "update check ON: checks hestia main every 4h and shows the result; installs nothing"
  fi
  if [ "${HESTIA_AUTO_UPDATE:-}" = 1 ]; then
    systemctl --user enable --now hestia-deploy.timer
    c_ok "auto-update ON (HESTIA_AUTO_UPDATE=1): deploys hestia main every 4h"
  elif systemctl --user is-enabled --quiet hestia-deploy.timer 2>/dev/null; then
    c_ok "auto-update already ON: left as it is"
  else
    c_dim "auto-update OFF: updates happen when you click update; switch it on in the dashboard"
  fi
}

# THE POLICY GATE, FROM THE RELEASE (#1443). Before this step a release install fetched only
# plugins/claude-code and printed "add the hooks to ~/.claude/settings.json": the hook it pointed
# at loads its engine from $HESTIA_HOME/shared, which nothing in this script wrote, so following
# the instruction gave a gate that refused every call, and not following it gave an ungoverned
# Claude Code beside a daemon that witnessed nothing.
#
# Now it runs the SAME members' install a deploy runs (deploy/install-members.sh: the shared
# engine, each member's hooks, the registration lines, the seat documents), from the source of
# the SAME tag as the binary. Nothing is reimplemented here. Source comes from a shallow
# `git clone --branch <tag>` so install-members.sh records the audited `git describe` build id;
# without git it falls back to the tag archive and the build id reads "unknown" (said aloud).
#
# Preconditions are checked first and each failure says what to do; none is guessed:
#   - Claude Code on this machine (~/.claude exists). Absent -> skip, never mint a config for a
#     harness that is not here (#1130), unless HESTIA_INSTALL_GATE=1 asks for it explicitly.
#   - HESTIA_WORKSPACE: the directory the agent works in, the gate's scope root. No default.
#   - bash >= 4 (install-members.sh uses declare -A / mapfile; macOS ships 3.2).
#   - an Ed25519 backend for python3 (PyNaCl or cryptography): the seat seeder signs the
#     operator challenge with the key the daemon minted at genesis.
# It runs after the smoke test: the seeder needs the running daemon's endpoint and operator key.
find_bash4() {
  local b
  for b in "${HESTIA_BASH:-}" bash /opt/homebrew/bin/bash /usr/local/bin/bash; do
    [ -n "$b" ] || continue
    command -v "$b" >/dev/null 2>&1 || continue
    if "$b" -c '[ "${BASH_VERSINFO[0]}" -ge 4 ]' 2>/dev/null; then
      command -v "$b"
      return 0
    fi
  done
  return 1
}

step_claude_hooks() {
  if [ -n "${HESTIA_SKIP_HOOK:-}" ]; then
    c_dim "claude-code gate skipped (HESTIA_SKIP_HOOK set)"
    return
  fi
  c_hdr "claude-code policy gate"
  local claude_dir="$HOME/.claude"
  if [ ! -d "$claude_dir" ]; then
    if [ "${HESTIA_INSTALL_GATE:-}" = "1" ]; then
      mkdir -p "$claude_dir"
      c_warn "created $claude_dir (HESTIA_INSTALL_GATE=1)"
    else
      c_dim "Claude Code is not on this machine ($claude_dir absent); gate not installed."
      c_dim "  install Claude Code, then re-run this installer (or set HESTIA_INSTALL_GATE=1)"
      return
    fi
  fi
  local missing=()
  if [ -z "${HESTIA_WORKSPACE:-}" ] || [ ! -d "${HESTIA_WORKSPACE:-}" ]; then
    missing+=("HESTIA_WORKSPACE=<the directory your agent works in> (the gate's scope root; none is guessed)")
  fi
  local bash4=""
  bash4="$(find_bash4)" || missing+=("bash >= 4 (macOS: brew install bash; or point HESTIA_BASH at one)")
  if ! python3 -c 'import nacl.signing' >/dev/null 2>&1 \
     && ! python3 -c 'from cryptography.hazmat.primitives.asymmetric import ed25519' >/dev/null 2>&1; then
    missing+=("an Ed25519 library for python3: python3 -m pip install --user cryptography (or PyNaCl)")
  fi
  if [ "${#missing[@]}" -gt 0 ]; then
    c_warn "gate NOT installed; this machine still needs:"
    local m
    for m in "${missing[@]}"; do c_warn "  - $m"; done
    c_warn "  then re-run this installer. The daemon above is installed and running either way."
    return
  fi

  local src="$HESTIA_HOME/src/hestia-${VERSION}"
  if [ ! -f "$src/deploy/install-members.sh" ]; then
    rm -rf "$src.partial"
    mkdir -p "$HESTIA_HOME/src"
    if command -v git >/dev/null 2>&1 \
       && git clone -q --depth 1 --branch "$VERSION" "https://github.com/${REPO}.git" "$src.partial" 2>/dev/null; then
      c_ok "source for ${VERSION} cloned (the members' install records its git describe)"
    else
      rm -rf "$src.partial"
      mkdir -p "$src.partial"
      curl -fsSL "https://github.com/${REPO}/archive/refs/tags/${VERSION}.tar.gz" \
        | tar -xz -C "$src.partial" --strip-components=1
      c_warn "source for ${VERSION} from the tag archive (no git): the install records build id 'unknown'"
    fi
    mv "$src.partial" "$src"
  fi
  c_ok "source at $src"

  # install-members.sh hashes with `sha256sum`, which macOS does not ship (found by the install
  # smoke gate arm, #1443). It is a governed file, so the installer supplies the command rather
  # than editing it: `shasum -a 256` prints the same `<hex>  <name>` lines, stdin included.
  local shim_path="$PATH"
  if ! command -v sha256sum >/dev/null 2>&1 && command -v shasum >/dev/null 2>&1; then
    local shim="$HESTIA_HOME/src/.shim"
    mkdir -p "$shim"
    printf '#!/bin/sh\nexec shasum -a 256 "$@"\n' > "$shim/sha256sum"
    chmod 0755 "$shim/sha256sum"
    shim_path="$shim:$PATH"
  fi
  local rc=0
  PATH="$shim_path" HESTIA_HOME="$HESTIA_HOME" HESTIA_WORKSPACE="$HESTIA_WORKSPACE" \
    "$bash4" "$src/deploy/install-members.sh" || rc=$?
  if [ "$rc" -ne 0 ]; then
    c_err "the members' install failed (exit $rc); the gate is NOT installed. Output above."
    c_dim "  re-run: HESTIA_HOME=$HESTIA_HOME HESTIA_WORKSPACE=$HESTIA_WORKSPACE $bash4 $src/deploy/install-members.sh"
    exit 1
  fi
  c_ok "claude-code gate installed from ${VERSION}; it governs the next Claude Code session"
  step_initial_workspace_grant "$src"
}

# THE OPERATOR'S INITIAL GRANT (dp, 2026-10-30, on #1448): "supplied workspace means a working
# workspace". Supplying HESTIA_WORKSPACE to this installer authorises ONE grant of exactly that
# path to the claude-code seat. It is a real operator act: signed with the operator key the daemon
# minted at genesis, through the same /api/scope/grant the dashboard uses, so it lands on the chain
# as scope_granted and is inspectable, editable and revocable there. An environment variable is
# never itself a grant.
#   - exactly the supplied path (recursive), nothing wider;
#   - `expected_existing: null`: written only if no standing grant on (claude-code, that path)
#     exists. A re-install finds the operator's current grant and leaves it as it is, never
#     replacing or widening it;
#   - a failed grant is a visible, non-zero failure of the gate setup, not a warning.
step_initial_workspace_grant() {
  local src="$1" rc=0 out
  out="$(python3 - "$src/tools/seed_seat_config.py" "$HESTIA_HOME" "$HESTIA_WORKSPACE" "$VERSION" <<'PY'
import importlib.util, json, sys
from pathlib import Path
seed_py, home, ws, version = sys.argv[1:5]
spec = importlib.util.spec_from_file_location("seed_seat_config", seed_py)
seed = importlib.util.module_from_spec(spec)
spec.loader.exec_module(seed)
home = Path(home)
endpoint = (home / "endpoint").read_text().strip()
op = seed.Operator(endpoint.rsplit("/mcp", 1)[0], home / "operator.key")
op.open_session()
status, body = op.call("POST", "/api/scope/grant", {
    "plugin_id": "claude-code", "path": ws, "recursive": True, "expected_existing": None,
    # The seat was installed a moment ago and has not connected yet (its first Claude Code
    # session will); the daemon refuses a grant to a never-connected member unless told so.
    "grant_ahead_of_connect": True,
    "reason": f"initial workspace grant: the operator supplied HESTIA_WORKSPACE={ws} to the "
              f"release installer ({version}); dp ruling 2026-10-30 (hestia #1448)"})
if status == 200:
    print("granted " + json.dumps(body)[:200]); sys.exit(0)
if status == 409 and isinstance(body, dict) and body.get("moved") and body.get("current"):
    print("kept " + json.dumps(body.get("current"))[:200]); sys.exit(3)
print(f"refused {status} " + json.dumps(body)[:300]); sys.exit(1)
PY
)" || rc=$?
  case "$rc" in
    0) c_ok "operator granted the seat its workspace: $HESTIA_WORKSPACE (recursive; on the chain as scope_granted)"
       c_dim "  edit or revoke it on the dashboard: http://${HESTIA_BIND}/" ;;
    3) c_ok "the seat already holds a grant on $HESTIA_WORKSPACE; left as it is (a re-install never widens it)"
       c_dim "  $out" ;;
    *) c_err "the gate is installed but its initial workspace grant FAILED: $out"
       c_err "  the seat holds no scope, so every act it tries is refused. Grant $HESTIA_WORKSPACE on"
       c_err "  the dashboard (http://${HESTIA_BIND}/, sign in with the operator key in $HESTIA_HOME), then"
       c_err "  re-run this installer to confirm."
       exit 1 ;;
  esac
}

step_smoketest() {
  c_hdr "smoke test"
  local host="${HESTIA_BIND%:*}" port="${HESTIA_BIND##*:}" body got want="${VERSION}"
  # /api/version is the daemon's open handshake route (the app reads it before sign-in).
  # This step used /api/dashboard, which became operator-authenticated: on a healthy fresh
  # install it answered 401 and the installer reported a dead daemon and exited 1 (found by
  # install smoke, web4#904). The daemon must also be the release this run installed: a release
  # binary built at its tag reports that tag as its build_id (`git describe`).
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    if body="$(curl -fsS "http://${host}:${port}/api/version" 2>/dev/null)"; then
      got="$(printf '%s' "$body" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("build_id",""))' 2>/dev/null || true)"
      if [ "$got" = "$want" ]; then
        c_ok "daemon ${got} answering at http://${host}:${port}/ (sign in from the dashboard)"
        return 0
      fi
      c_err "a daemon answers at http://${host}:${port}/ but reports build '${got}', not '${want}'"
      c_dim "  another hestia may own ${HESTIA_BIND}; stop it, or set HESTIA_BIND and re-run"
      exit 1
    fi
    sleep 1
  done
  c_err "daemon did not respond at http://${host}:${port}/api/version"
  exit 1
}

resolve_version() {
  [ -n "$VERSION" ] && return 0
  local tag
  tag="$(curl -fsSL --max-time 15 "https://api.github.com/repos/${REPO}/releases/latest" 2>/dev/null \
    | sed -n 's/^[[:space:]]*"tag_name":[[:space:]]*"\([^"]*\)".*/\1/p' | head -n1)" || true
  case "$tag" in
    v[0-9]*) ;;
    *) tag="$(curl -fsS -o /dev/null --max-time 15 -w '%{redirect_url}' "https://github.com/${REPO}/releases/latest" 2>/dev/null \
         | sed -n 's#.*/releases/tag/\(v[0-9][^/?]*\)$#\1#p')" || true ;;
  esac
  case "$tag" in
    v[0-9]*) VERSION="$tag" ;;
    *) c_err "could not resolve the latest release from GitHub (API and releases/latest both failed)"
       c_dim "  set HESTIA_VERSION to a release tag (https://github.com/${REPO}/releases) and re-run"
       exit 1 ;;
  esac
}

# Never replace a newer daemon with an older release (#520: the v0.0.3 default downgraded a
# v0.0.4 host and took its daemon down -- v0.0.3 cannot open v0.0.4's databases). Compares the
# installed binary's package version with the target tag; a deliberate downgrade must say so.
#
# Portable on purpose (#1279 review): no GNU version-sort (stock macOS has none). Fail CLOSED: an
# installed binary whose version cannot be read, or a target that is not X.Y.Z, refuses unless
# the operator opts in. Only an affirmative HESTIA_ALLOW_DOWNGRADE (1/true/yes) is an opt-in;
# `0`, `false` or any other value is not.

# version_newer A B -> exit 0 iff X.Y.Z A is strictly newer than X.Y.Z B (numeric per field).
version_newer() {
  awk -v a="$1" -v b="$2" 'BEGIN {
    na = split(a, x, "."); nb = split(b, y, ".")
    for (i = 1; i <= 3; i++) { xi = (i <= na) ? x[i] + 0 : 0; yi = (i <= nb) ? y[i] + 0 : 0
      if (xi > yi) exit 0; if (xi < yi) exit 1 }
    exit 1 }'
}

downgrade_opted_in() {
  case "$(printf '%s' "${HESTIA_ALLOW_DOWNGRADE:-}" | tr '[:upper:]' '[:lower:]')" in
    1|true|yes) return 0 ;;
    *) return 1 ;;
  esac
}

guard_downgrade() {
  [ -x "$BIN_PATH" ] || return 0
  local have want semver='^[0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*$'
  have="$("$BIN_PATH" --version 2>/dev/null | sed -n 's/^[^0-9]*\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\).*/\1/p' | head -n1)"
  want="${VERSION#v}"; want="${want%%-*}"
  if ! printf '%s' "$have" | grep -Eq "$semver" || ! printf '%s' "$want" | grep -Eq "$semver"; then
    if downgrade_opted_in; then
      c_warn "cannot compare installed hestia (${have:-unreadable}) with ${VERSION}; proceeding (HESTIA_ALLOW_DOWNGRADE set)"
      return 0
    fi
    c_err "cannot compare installed hestia (${have:-version unreadable}) with ${VERSION}; refusing in case this is a downgrade. Set HESTIA_ALLOW_DOWNGRADE=1 to install anyway."
    exit 1
  fi
  [ "$have" = "$want" ] && return 0
  if version_newer "$have" "$want"; then
    if downgrade_opted_in; then
      c_warn "downgrading hestia ${have} -> ${want} (HESTIA_ALLOW_DOWNGRADE set)"
    else
      c_err "installed hestia ${have} is newer than ${VERSION}; refusing to downgrade (a newer daemon's databases may not open). Set HESTIA_ALLOW_DOWNGRADE=1 to force."
      exit 1
    fi
  fi
}

main() {
  local target os
  target="$(detect_target)"
  os="$(uname -s)"
  resolve_version
  guard_downgrade
  c_hdr "hestia fleet installer — ${VERSION} → ${target}"
  step_download "$target"
  step_vault
  case "$os" in
    Linux)  step_service_linux ;;
    Darwin) step_service_macos ;;
    *) c_err "unsupported OS"; exit 1 ;;
  esac
  step_workspace_marker
  step_deploy_supervisor
  step_smoketest
  step_claude_hooks
  c_hdr "done"
  c_ok "open http://${HESTIA_BIND}/ for the dashboard"
  c_dim "logs: journalctl --user -u hestia (Linux) | tail $HESTIA_HOME/hestia.log (macOS)"
  step_environment_report
}

# Say what the environment ended up as, especially the parts left empty.
#
# WHY: every path Hestia uses comes from the environment, and an UNSET path variable is a
# supported state with a defined behaviour — the capability reports unknown and declines,
# rather than probing for a workspace (docs/PUBLIC_PRIVATE_BOUNDARY.md forbids enumerating
# familiar layouts, and hestia.service says so at the HESTIA_WORKSPACE line: "Unset or empty
# means the inventory must report inference/unknown rather than guess").
#
# That is correct and it is also SILENT: nothing errors, a capability is simply not there.
# An operator who never learns the variable exists cannot tell "installed without it" from
# "installed and broken". So the installer states what it rendered. It does not guess a value
# and it does not prompt — it reports, and points at the one document that explains the rest.
step_environment_report() {
  c_hdr "environment"
  c_dim "these are the values this install rendered; see docs/ENVIRONMENT.md"
  printf '  %-22s %s\n' "HESTIA_HOME" "$HESTIA_HOME"
  printf '  %-22s %s\n' "HESTIA_BIND" "$HESTIA_BIND"
  if [ -n "$HESTIA_WORKSPACE" ]; then
    printf '  %-22s %s\n' "HESTIA_WORKSPACE" "$HESTIA_WORKSPACE"
  else
    printf '  %-22s %s\n' "HESTIA_WORKSPACE" "(empty)"
    c_dim "    optional, and empty is a complete install. Workspace-dependent reads"
    c_dim "    (e.g. agent-inventory) report unknown rather than guessing a layout."
    # Not "$0": the documented install is `bash <(curl ...)`, where $0 is a process
    # substitution fd (/dev/fd/63) and useless as advice to re-run.
    c_dim "    To enable them, re-run the installer with:"
    c_dim "      HESTIA_WORKSPACE=/path/to/workspace bash deploy/fleet/install.sh"
  fi
}

main "$@"
