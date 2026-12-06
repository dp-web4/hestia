#!/usr/bin/env python3
"""HESTIA_SYSTEMD_SCOPE names ONE manager for both the restart and the BIN guard's MainPID lookup.

WHY THIS EXISTS (Thor, 2026-12-03; hestia #1784).

An unprivileged systemd USER manager builds ProtectSystem=/ProtectHome=/PrivateTmp= inside a user
namespace that maps only the daemon's uid, so SO_PEERCRED reads every other uid on the unix socket
as 65534. The fix on such a seat is a SYSTEM unit with User= set. Before this setting, the deploy
could be repointed at that unit only through HESTIA_RESTART_CMD, while daemon_exe still asked
`systemctl --user` for the MainPID, got nothing, and the guard "BIN is the file the daemon execs"
silently had nothing to compare (codex's review of Thor's move script).

Arms, each against the REAL script text (functions brace-matched out of it, the top-level scope
block cut from it by its own markers), with `systemctl` mocked on PATH:
  A  scope=system: daemon_exe asks `systemctl --system` and names the running image of MainPID
  B  scope=user (and unset): daemon_exe asks `systemctl --user`, as before
  C  the mock answers only the OTHER manager: daemon_exe prints nothing (unknown, not a mismatch)
  D  the restart default follows the scope; HESTIA_RESTART_CMD still wins outright
  E  a value outside user|system exits 2 at start, before any side effect
  F  the real guard refuses a mismatch found through the system manager
  G  a RUNNING daemon whose image this user cannot read (controlled readlink) is refused by the guard by name,
     not passed as unknown (mcnugget's P2 on #1801)

Run: python3 systemd_scope_test.py     (no pytest needed; exit 1 on failure)
"""
from __future__ import annotations

import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCRIPT = HERE / "hestia-deploy.sh"
TEXT = SCRIPT.read_text()
FAILS: list[str] = []


def check(name: str, got, want) -> None:
    if got != want:
        FAILS.append(f"{name}: got {got!r}, want {want!r}")


def extract_function(fname: str) -> str:
    m = re.search(rf"^{re.escape(fname)}\(\) *\{{", TEXT, re.M)
    assert m, f"{fname}() not found"
    depth = 0
    for j in range(m.start(), len(TEXT)):
        if TEXT[j] == "{":
            depth += 1
        elif TEXT[j] == "}":
            depth -= 1
            if depth == 0:
                return TEXT[m.start():j + 1]
    raise AssertionError(f"{fname}() never closes")


def scope_block() -> str:
    """From the SYSTEMD_SCOPE assignment through RESTART_CMD's, exactly as the script runs them."""
    m = re.search(r'^SYSTEMD_SCOPE=.*?^RESTART_CMD=[^\n]*\n', TEXT, re.M | re.S)
    assert m, "the scope/restart block was not found"
    return m.group(0)


def guard() -> str:
    m = re.search(r'^exe="\$\(daemon_exe\)"\n(?:.*\n)*?fi\n', TEXT, re.M)
    assert m, "the BIN guard was not found"
    return m.group(0)


REAL_READLINK = shutil.which("readlink")


def run(body: str, env_extra: dict, answers: str | None, pid: int = 0, exe_unreadable: bool = False):
    """Run prelude + body under set -euo pipefail. `answers` is the manager flag the mock systemctl
    answers MainPID for ('--system' or '--user'); any other flag gets MainPID 0. exe_unreadable puts a
    readlink on PATH that fails for every /proc/<pid>/exe (as it does for another uid's process) and
    defers to the real one otherwise, so canon is unaffected. Deterministic under any uid, root included
    (codex 20:00Z: pid 1 is readable in some environments)."""
    with tempfile.TemporaryDirectory() as d:
        mock = Path(d) / "systemctl"
        mock.write_text("#!/bin/sh\n"
                        f'echo "$*" >> "{d}/calls"\n'
                        f'if [ "$1" = "{answers}" ]; then echo {pid}; else echo 0; fi\n')
        mock.chmod(0o755)
        if exe_unreadable:
            rl = Path(d) / "readlink"
            rl.write_text("#!/bin/sh\n"
                          'case "$*" in */proc/*/exe*) echo "readlink: Permission denied" >&2; exit 1 ;; esac\n'
                          f'exec {REAL_READLINK} "$@"\n')
            rl.chmod(0o755)
        prelude = ("set -euo pipefail\nOS=Linux\nUNIT=hestia.service\nLAUNCHD_LABEL=x\n"
                   'die() { echo "FAIL $*" >&2; exit 1; }\n')
        env = {"PATH": f"{d}:/usr/bin:/bin", "HOME": d, **env_extra}
        p = subprocess.run(["bash", "-c", prelude + body], capture_output=True, text=True, env=env, timeout=30)
        calls = (Path(d) / "calls").read_text() if (Path(d) / "calls").exists() else ""
        return p.returncode, p.stdout.strip(), p.stderr.strip(), calls


FNS = extract_function("canon") + "\n" + extract_function("daemon_exe") + "\n"
BLOCK = scope_block()
child = subprocess.Popen(["sleep", "60"])
try:
    image = os.readlink(f"/proc/{child.pid}/exe")

    # A: system scope reads the system manager's MainPID and names its image.
    rc, out, err, calls = run(BLOCK + FNS + "daemon_exe\n", {"HESTIA_SYSTEMD_SCOPE": "system"}, "--system", child.pid)
    check("A rc", rc, 0)
    check("A system scope names the running image", out, image)
    check("A asked the system manager", calls.split()[0:1], ["--system"])

    # B: user scope (explicit and default) asks the user manager, as before.
    for label, env in (("explicit", {"HESTIA_SYSTEMD_SCOPE": "user"}), ("default", {})):
        rc, out, err, calls = run(BLOCK + FNS + "daemon_exe\n", env, "--user", child.pid)
        check(f"B {label} rc", rc, 0)
        check(f"B {label} user scope names the running image", out, image)
        check(f"B {label} asked the user manager", calls.split()[0:1], ["--user"])

    # C: the manager that runs the daemon is not the one asked -> nothing, which is the pre-fix
    # silence this setting exists to remove for a seat that names its scope.
    rc, out, err, calls = run(BLOCK + FNS + "daemon_exe\n", {}, "--system", child.pid)
    check("C user scope against a system-only daemon prints nothing", (rc, out), (0, ""))

    # D: the restart default follows the scope; an explicit command still wins.
    show = 'echo "$RESTART_CMD"\n'
    check("D system restart", run(BLOCK + show, {"HESTIA_SYSTEMD_SCOPE": "system"}, None)[1],
          "sudo -n systemctl restart hestia.service")
    check("D user restart", run(BLOCK + show, {}, None)[1], "systemctl --user restart hestia.service")
    check("D override wins", run(BLOCK + show, {"HESTIA_SYSTEMD_SCOPE": "system", "HESTIA_RESTART_CMD": "true"}, None)[1],
          "true")

    # E: anything else is refused at start, by the real script, before it touches anything.
    with tempfile.TemporaryDirectory() as h:
        p = subprocess.run(["bash", str(SCRIPT), "--check"], capture_output=True, text=True, timeout=30,
                           env={"PATH": "/usr/bin:/bin", "HOME": h, "HESTIA_HOME": f"{h}/hh",
                                "HESTIA_DEPLOY_ROOT": f"{h}/dr", "HESTIA_SYSTEMD_SCOPE": "System"})
        check("E bogus scope exits 2", p.returncode, 2)
        check("E the refusal names the setting", "HESTIA_SYSTEMD_SCOPE must be" in p.stderr, True)
        check("E nothing was created", sorted(os.listdir(h)), [])

    # F: the real guard refuses a mismatch it can only see through the system manager.
    with tempfile.TemporaryDirectory() as h:
        b = Path(h) / "hestia"
        b.write_text("")
        body = BLOCK + FNS + f'BIN="{b}"\n' + guard() + 'echo "guard passed" >&2\n'
        rc, out, err, calls = run(body, {"HESTIA_SYSTEMD_SCOPE": "system"}, "--system", child.pid)
        check("F guard refuses through the system manager", rc, 1)
        check("F refusal names the running image", f"executing {image}" in err, True)
        rc, out, err, calls = run(body, {}, "--system", child.pid)
        check("F without the scope the guard sees nothing (the pre-fix gap)", (rc, err), (0, "guard passed"))
    # G: a RUNNING daemon (the live child) whose exe link cannot be read, through a controlled readlink.
    sc = {"HESTIA_SYSTEMD_SCOPE": "system"}
    rc, out, err, calls = run(BLOCK + FNS + "daemon_exe\n", sc, "--system", child.pid, exe_unreadable=True)
    check("G daemon_exe names an unreadable running daemon", (rc, out), (0, f"unreadable:{child.pid}"))
    with tempfile.TemporaryDirectory() as h:
        b = Path(h) / "hestia"
        b.write_text("")
        body = BLOCK + FNS + f'BIN="{b}"\n' + guard() + 'echo "guard passed" >&2\n'
        rc, out, err, calls = run(body, sc, "--system", child.pid, exe_unreadable=True)
        check("G guard refuses an unreadable running daemon", rc, 1)
        check("G refusal says why", "cannot read its executable" in err, True)
        # the same fixture with the daemon NOT running stays "unknown" and passes
        rc, out, err, calls = run(body, sc, "--system", 0, exe_unreadable=True)
        check("G a stopped daemon is still unknown, not refused", (rc, err), (0, "guard passed"))
finally:
    child.kill()
    child.wait()

if FAILS:
    print("FAIL\n  " + "\n  ".join(FAILS))
    sys.exit(1)
print("ok: HESTIA_SYSTEMD_SCOPE drives the restart and the MainPID lookup (A-G)")
