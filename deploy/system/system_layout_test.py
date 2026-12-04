#!/usr/bin/env python3
"""The system-service layout (#1763): what the script builds, and that a real gate reads it.

WHAT IS PINNED.
  * PLAN IS THE DEFAULT and changes nothing: no file is created without --apply.
  * --apply under --destdir builds the three-way split: daemon state under var/lib/hestia,
    the client tree under opt/hestia, and links from the first into the second.
  * THE OLD HOME IS NOT CHANGED. The migration copies; the way back is to keep using it.
  * An entry on no list is REPORTED as unclassified, never moved and never silently dropped.
  * A REAL SHIM, launched with HESTIA_HOME naming the client tree, loads its projection and
    finds the engine there. This is the claim the layout rests on: no shim change is needed.
  * The unit carries the user unit's environment keys plus HESTIA_CLIENT_ROOT, runs as its own account, and
    serves the socket where the layout says it is.
  * Seat projections are not for every local account: seats/ is 2750.
  * TOMBSTONE (a cutover step, #1778 review): it refuses when the system layout is not built,
    plans by default, renames every moved entry, keeps operator.key, and afterwards a REAL SHIM
    pointed at the old home REFUSES instead of judging from a frozen projection. --untombstone
    puts the old home back byte for byte.

WHAT IS NOT TESTED HERE, because it needs root: account creation, ownership, and the default
ACL that lets several accounts append to telemetry/. Those steps print as `skip` under --destdir.

Run: python3 system_layout_test.py     (no pytest; exit 1 on failure)
"""
from __future__ import annotations

import hashlib
import importlib.util
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
SCRIPT = HERE / "hestia-system-layout.sh"
UNIT = HERE / "hestia.service"
USER_UNIT = REPO / "deploy" / "templates" / "hestia.service"
FAILS: list[str] = []


def check(label: str, got, want) -> None:
    ok = got == want
    print(("PASS  " if ok else "FAIL  ") + label + ("" if ok else f"   got={got!r} want={want!r}"))
    if not ok:
        FAILS.append(label)


def run(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run(["bash", str(SCRIPT), *args], capture_output=True, text=True)


def tree_digest(root: Path) -> str:
    h = hashlib.sha256()
    for p in sorted(root.rglob("*")):
        rel = p.relative_to(root).as_posix()
        if p.is_symlink():
            h.update(f"L {rel} -> {os.readlink(p)}\n".encode())
        elif p.is_file():
            h.update(f"F {rel} {hashlib.sha256(p.read_bytes()).hexdigest()}\n".encode())
        else:
            h.update(f"D {rel}\n".encode())
    return h.hexdigest()


def make_old_home(home: Path, client: Path) -> None:
    home.mkdir(parents=True)
    for name, body in (("vault.enc", "v"), (".passphrase", "p"), (".store-salt", "s"),
                       ("witness.db", "chain"), ("inbox.db", "i"), ("operator.key", "{}"),
                       ("caller-uids.json", '{"uids":{}}'), ("current-build.json", "{}"),
                       ("deploy.log", "log"), ("endpoint", "http://127.0.0.1:7711/mcp"),
                       ("mystery.txt", "?")):
        (home / name).write_text(body)
    (home / "deploy").mkdir()
    (home / "deploy" / "marker").write_text("checkout")
    (home / "hestia.prev-20261201-000000").write_text("old binary")
    (home / "telemetry").mkdir()
    (home / "telemetry" / "gate-unavailable.jsonl").write_text("{}\n")
    # The engine, installed the way the deploy installs it: builds/<id>, and a link to one.
    build = home / "shared.builds" / "b1"
    shutil.copytree(REPO / "plugins" / "_shared", build,
                    ignore=shutil.ignore_patterns("__pycache__", "*.pyc"))
    os.symlink(str(build), home / "shared")          # absolute, as an old deploy would leave it
    # One seat's projection. Its HESTIA_HOME names the CLIENT TREE: that is cutover step (a).
    (home / "seats").mkdir()
    (home / "seats" / "claude-code.env").write_text(f"HESTIA_HOME={client}\n")


def main() -> int:
    with tempfile.TemporaryDirectory() as tmp:
        tmp_p = Path(tmp)
        dest = tmp_p / "dest"
        state, client = dest / "var/lib/hestia", dest / "opt/hestia"
        home = tmp_p / "op" / ".hestia"
        make_old_home(home, client)
        before = tree_digest(home)

        print("--- refusals ---")
        check("no --from is refused", run("--operator", "op").returncode, 1)
        check("no --operator is refused", run("--from", str(home)).returncode, 1)
        check("a directory with no vault is refused",
              run("--from", str(tmp_p), "--operator", "op").returncode, 1)
        check("a relative --destdir is refused",
              run("--from", str(home), "--operator", "op", "--destdir", "rel").returncode, 1)

        print("--- plan is the default and changes nothing ---")
        p = run("--from", str(home), "--operator", "op", "--destdir", str(dest))
        check("plan exits 0", p.returncode, 0)
        check("plan says PLAN", "hestia-system-layout: PLAN" in p.stdout, True)
        check("plan created nothing", dest.exists(), False)
        check("plan left the old home alone", tree_digest(home), before)

        print("--- apply under --destdir builds the split ---")
        a = run("--from", str(home), "--operator", "op", "--destdir", str(dest), "--apply")
        check("apply exits 0", a.returncode, 0)
        if a.returncode != 0:
            print(a.stdout[-1500:], a.stderr[-1500:])
        for name in ("vault.enc", ".passphrase", ".store-salt", "witness.db", "inbox.db",
                     "caller-uids.json", "current-build.json", "operator.key"):
            check(f"state holds {name}", (state / name).is_file(), True)
        check("state is 0700", oct(state.stat().st_mode & 0o777), "0o700")
        for name in ("deploy", "deploy.log", "mystery.txt", "hestia.prev-20261201-000000"):
            check(f"state does NOT hold the operator's {name}", (state / name).exists(), False)
        check("client holds the projection", (client / "seats" / "claude-code.env").is_file(), True)
        check("client holds the engine build",
              (client / "shared.builds" / "b1" / "hestia_single_gate.py").is_file(), True)
        check("client shared is a link to a build INSIDE the client tree",
              os.readlink(client / "shared"), "shared.builds/b1")
        check("client endpoint is a real file, not a link",
              ((client / "endpoint").is_file() and not (client / "endpoint").is_symlink(),
               (client / "endpoint").read_text()), (True, "http://127.0.0.1:7711/mcp"))
        check("seat projections are for members only (setgid, no access for others)",
              oct((client / "seats").stat().st_mode & 0o7777), "0o2750")
        check("telemetry is setgid and group-writable",
              oct((client / "telemetry").stat().st_mode & 0o7777), "0o2775")
        check("telemetry history came along",
              (client / "telemetry" / "gate-unavailable.jsonl").is_file(), True)
        for name in ("seats", "shared", "shared.builds", "telemetry"):
            check(f"daemon home links {name} to the HOST client tree",
                  os.readlink(state / name), f"/opt/hestia/{name}")
        check("the unit is installed", (dest / "etc/systemd/system/hestia.service").read_bytes(),
              UNIT.read_bytes())
        check("the old home is unchanged by apply", tree_digest(home), before)
        check("an unclassified entry is reported", "keep mystery.txt   (UNCLASSIFIED" in a.stdout, True)
        check("the operator's entries are reported as kept",
              ("  keep deploy\n" in a.stdout, "  keep deploy.log\n" in a.stdout), (True, True))
        check("root-only steps are skipped, and said so", a.stdout.count("(--destdir)") >= 5, True)
        check("the cutover is printed, not performed", "NOT DONE by this script" in a.stdout, True)
        again = run("--from", str(home), "--operator", "op", "--destdir", str(dest), "--apply")
        check("apply is repeatable", again.returncode, 0)

        print("--- a real shim reads the client tree as its HESTIA_HOME ---")
        env_before = dict(os.environ)
        try:
            for k in [k for k in os.environ if k.startswith("HESTIA_")]:
                del os.environ[k]
            os.environ["HESTIA_HOME"] = str(client)
            spec = importlib.util.spec_from_file_location(
                "shim_under_test", REPO / "plugins" / "claude-code" / "hooks" / "pre_tool_use.py")
            shim = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(shim)
            check("the projection loads from the client tree", shim._PROJECTION_ERROR, None)
            check("the projection path is the client tree's",
                  os.environ.get("HESTIA_PROJECTION_PATH"), str(client / "seats" / "claude-code.env"))
            check("the engine is found in the client tree", shim._authority_dir(),
                  os.path.realpath(client / "shared.builds" / "b1"))
            check("the common gate file is there",
                  os.path.isfile(os.path.join(shim._authority_dir(), "hestia_single_gate.py")), True)
            # The daemon's private home is NOT a usable HESTIA_HOME for a gate: nothing a gate
            # reads is there except through links that leave it.
            os.environ["HESTIA_HOME"] = str(state)
            err = shim._load_projection("claude-code")
            # Staged, its seats link points at the host's /opt/hestia and dangles (unbacked); on
            # a real host it resolves and the loader refuses the mismatched home (miswired).
            check("the daemon's home is refused as a gate's HESTIA_HOME",
                  (err or ("", ""))[0] in ("config.unbacked", "config.miswired"), True)
        finally:
            os.environ.clear()
            os.environ.update(env_before)

        print("--- tombstone: the old home stops being a second authority ---")
        base_args = ("--from", str(home), "--operator", "op", "--destdir", str(dest))
        empty = tmp_p / "nothing-built"
        t0 = run("--from", str(home), "--operator", "op", "--destdir", str(empty), "--tombstone", "--apply")
        check("tombstone refuses when the system layout is not built",
              (t0.returncode, "is not tombstoned" in t0.stderr, tree_digest(home) == before), (1, True, True))
        tp = run(*base_args, "--tombstone")
        check("tombstone plans by default and changes nothing",
              (tp.returncode, "plan rename vault.enc" in tp.stdout, tree_digest(home) == before), (0, True, True))
        ta = run(*base_args, "--tombstone", "--apply")
        check("tombstone applies", ta.returncode, 0)
        if ta.returncode != 0:
            print(ta.stdout[-1200:], ta.stderr[-1200:])
        for name in ("vault.enc", ".passphrase", "witness.db", "caller-uids.json", "seats", "shared",
                     "shared.builds", "telemetry", "endpoint"):
            check(f"old home: {name} is tombstoned",
                  ((home / name).exists() or (home / name).is_symlink(),
                   (home / (name + ".moved-to-system")).exists() or (home / (name + ".moved-to-system")).is_symlink()),
                  (False, True))
        check("old home: operator.key stays (the operator's tools read it there)",
              (home / "operator.key").is_file(), True)
        check("old home: the operator's own entries stay",
              ((home / "deploy" / "marker").is_file(), (home / "deploy.log").is_file()), (True, True))
        check("old home: a marker says where everything went",
              "/var/lib/hestia" in (home / "MOVED-TO-SYSTEM").read_text(), True)
        env_before = dict(os.environ)
        try:
            for k in [k for k in os.environ if k.startswith("HESTIA_")]:
                del os.environ[k]
            os.environ["HESTIA_HOME"] = str(home)
            spec2 = importlib.util.spec_from_file_location(
                "shim_old_home", REPO / "plugins" / "claude-code" / "hooks" / "pre_tool_use.py")
            shim2 = importlib.util.module_from_spec(spec2)
            spec2.loader.exec_module(shim2)
            check("a gate still pointed at the old home REFUSES (no frozen projection to judge from)",
                  (shim2._PROJECTION_ERROR or ("", ""))[0], "config.unbacked")
        finally:
            os.environ.clear()
            os.environ.update(env_before)
        tu = run(*base_args, "--untombstone", "--apply")
        check("untombstone restores the old home byte for byte",
              (tu.returncode, tree_digest(home)), (0, before))

    print("--- the unit ---")
    text = UNIT.read_text()
    unit_sec, service_sec = text.split("[Service]")[0], text.split("[Service]")[1]
    env_keys = lambda t: set(re.findall(r"^Environment=([A-Z_]+)=", t, re.M))
    # Plus HESTIA_CLIENT_ROOT, which only a system host has: the gate-integrity check bounds the
    # engine by that configured tree, never by where a link points (review of #1788).
    check("the user unit's environment keys, plus HESTIA_CLIENT_ROOT", env_keys(text),
          env_keys(USER_UNIT.read_text()) | {"HESTIA_CLIENT_ROOT"})
    check("runs as its own account", ("\nUser=hestia\n" in service_sec, "\nGroup=hestia\n" in service_sec),
          (True, True))
    check("systemd owns the state and runtime directories",
          ("\nStateDirectory=hestia\n" in service_sec, "\nStateDirectoryMode=0700\n" in service_sec,
           "\nRuntimeDirectory=hestia\n" in service_sec, "\nRuntimeDirectoryMode=0711\n" in service_sec),
          (True, True, True, True))
    check("the daemon's home is its state directory", "\nEnvironment=HESTIA_HOME=/var/lib/hestia\n" in service_sec, True)
    check("it serves TCP for the dashboard and the socket for callers",
          re.search(r"^ExecStart=/usr/local/bin/hestia serve --bind (\S+) --unix /run/hestia/hestia\.sock$",
                    service_sec, re.M) is not None, True)
    bind = re.search(r"--bind (\S+)", service_sec).group(1)
    check("the script's endpoint names the unit's bind",
          f'BIND="{bind}"' in SCRIPT.read_text(), True)
    check("start-limit keys are in [Unit], where systemd reads them",
          ("StartLimitIntervalSec=120" in unit_sec, "StartLimitBurst=5" in unit_sec,
           "StartLimit" in service_sec.replace("# ", "")), (True, True, False))
    check("it may write only seats/ in the client tree",
          "\nReadWritePaths=/opt/hestia/seats\n" in service_sec, True)
    check("it has no reach into any user's home", "\nProtectHome=yes\n" in service_sec, True)

    # Nova's #1778 review: path data must never be read as a shell program. A source home whose
    # directory name carries a literal command substitution is copied, and nothing runs.
    print("--- path data is data, not a shell program ---")
    with tempfile.TemporaryDirectory() as tmp2:
        t2 = Path(tmp2)
        sentinel = t2 / "NOVA_LITERAL_PATH_RAN"
        odd_home = t2 / ("source$(touch " + str(sentinel) + ")") / ".hestia"
        odd_dest = t2 / "dest"
        make_old_home(odd_home, odd_dest / "opt/hestia")
        r = subprocess.run(["bash", str(SCRIPT), "--from", str(odd_home), "--operator", "op",
                            "--destdir", str(odd_dest), "--apply"],
                           capture_output=True, text=True, cwd=str(t2))
        check("a home path with a literal $(...) applies", r.returncode, 0)
        if r.returncode != 0:
            print(r.stdout[-1200:], r.stderr[-1200:])
        check("and the substitution in it never ran", sentinel.exists(), False)
        check("its seat projections were copied",
              any((odd_dest / "opt/hestia/seats").glob("*.env")), True)

    print(f"\nfailures={len(FAILS)}")
    return 1 if FAILS else 0


if __name__ == "__main__":
    sys.exit(main())
