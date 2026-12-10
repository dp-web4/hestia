#!/usr/bin/env python3
"""The deploy names an old unit that cannot read the current-build manifest (#1069)."""
from __future__ import annotations

import os
import re
import subprocess
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
TEXT = (HERE / "hestia-deploy.sh").read_text()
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


def run(*, mode="full", os_name="Linux", environment="", manifest=True, systemctl=True,
        alternate=False, symlink=False) -> str:
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        home = root / ".hestia"
        home.mkdir()
        if manifest:
            if symlink:
                (home / "actual.json").write_text('{"build_id":"v0.0.4-test"}\n')
                (home / "current-build.json").symlink_to(home / "actual.json")
            else:
                (home / "current-build.json").write_text('{"build_id":"v0.0.4-test"}\n')
        if alternate:
            (root / "elsewhere").mkdir()
            (root / "elsewhere/current-build.json").write_text('{"build_id":"v0.0.4-test"}\n')
        mock = root / "mockbin"
        mock.mkdir()
        if systemctl:
            rendered = environment.replace("<HOME>", str(home)).replace("<ROOT>", str(root))
            (mock / "systemctl").write_text(f"#!/bin/sh\nprintf '%s\\n' '{rendered}'\n")
            (mock / "systemctl").chmod(0o755)
        body = (
            "set -euo pipefail\n"
            f"MODE={mode}\nOS={os_name}\nUNIT=hestia.service\n"
            f"HESTIA_HOME={home}\nLOG={root / 'log'}\n"
            "log() { printf '%s\\n' \"$*\" >&2; }\n"
            + extract_function("warn_current_build_env")
            + "\nwarn_current_build_env\n"
        )
        path = f"{mock}:/usr/bin:/bin" if systemctl else str(mock)
        env = {"PATH": path, "HOME": str(root)}
        r = subprocess.run(["/bin/bash", "-c", body], capture_output=True, text=True, env=env, timeout=30)
        assert r.returncode == 0, r.stderr
        return r.stderr.strip()


OLD = run(environment="HESTIA_HOME=/tmp/home")
check("an unavailable unit-home authority warns", "deployment: unknown" in OLD, True)
check("the warning names the unit", "hestia.service" in OLD, True)
check("an absent variable with a valid default manifest stays quiet", run(environment=""), "")
check("the exact explicit path stays quiet", run(environment="HESTIA_CURRENT_BUILD_FILE=<HOME>/current-build.json"), "")
check("a missing alternate authority warns",
      "deployment: unknown" in run(environment="HESTIA_CURRENT_BUILD_FILE=/elsewhere/current-build.json"), True)
check("a valid alternate authority stays quiet",
      run(environment="HESTIA_CURRENT_BUILD_FILE=<ROOT>/elsewhere/current-build.json", alternate=True), "")
check("a valid alternate without the default also stays quiet",
      run(environment="HESTIA_CURRENT_BUILD_FILE=<ROOT>/elsewhere/current-build.json",
          manifest=False, alternate=True), "")
check("an unrelated variable does not displace the valid default",
      run(environment="OTHER_FILE=<HOME>/current-build.json"), "")
check("a longer missing authority path warns",
      "deployment: unknown" in run(environment="HESTIA_CURRENT_BUILD_FILE=<HOME>/current-build.json.bak"), True)
check("an unavailable default authority warns", "deployment: unknown" in run(manifest=False), True)
check("a relative authority cannot be verified by the deploy",
      "deployment: unknown" in run(environment="HESTIA_CURRENT_BUILD_FILE=current-build.json"), True)
check("a wildcard authority is not glob-expanded",
      "resolves *" in run(environment="HESTIA_CURRENT_BUILD_FILE=*"), True)
check("a symlink authority warns", "deployment: unknown" in run(symlink=True), True)
check("check mode does not warn", run(mode="--check"), "")
check("non-Linux is not probed", run(os_name="Darwin"), "")
check("no systemctl is not an error", run(systemctl=False), "")
check("all three success boundaries call the warning", TEXT.count("warn_current_build_env\n") >= 3, True)

if FAILS:
    print("FAIL\n  " + "\n  ".join(FAILS))
    raise SystemExit(1)
print("ok: deployment authority resolution matches the daemon; unavailable authorities warn")
