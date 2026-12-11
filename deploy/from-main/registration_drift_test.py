#!/usr/bin/env python3
"""#1097A: a CURRENT binary/manifest does not hide registration drift."""

from __future__ import annotations

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
SCRIPT = HERE / "hestia-deploy.sh"
REGISTRAR = REPO / "deploy" / "register-members.py"
FAILS: list[str] = []


def check(name: str, got, want) -> None:
    if got != want:
        FAILS.append(f"{name}: got {got!r}, want {want!r}")


def extract_function(text: str, name: str) -> str:
    match = re.search(rf"^{re.escape(name)}\(\) *\{{\s*$", text, re.M)
    assert match, f"{name}() not found"
    depth = 0
    for index in range(match.start(), len(text)):
        if text[index] == "{":
            depth += 1
        elif text[index] == "}":
            depth -= 1
            if depth == 0:
                return text[match.start():index + 1]
    raise AssertionError(f"{name}() is not brace-balanced")


def run_drift(function: str, root: Path, home: Path, hestia_home: Path) -> tuple[int, str, str]:
    log = home / "deploy.log"
    program = (
        "set -euo pipefail\n"
        f"DEPLOY_ROOT={root}\nHOME={home}\nHESTIA_HOME={hestia_home}\nLOG={log}\n"
        f"{function}\n"
        "if registration_drift; then rc=0; else rc=$?; fi\n"
        "printf 'RC=%s\\nSTATUS=%s\\n' \"$rc\" \"$registration_drift_status\"\n"
    )
    result = subprocess.run(["bash", "-c", program], capture_output=True, text=True, timeout=30)
    check("drift probe shell succeeds", result.returncode, 0)
    fields = dict(line.split("=", 1) for line in result.stdout.splitlines() if "=" in line)
    return (int(fields.get("RC", "-1")), fields.get("STATUS", ""),
            log.read_text() if log.exists() else "")


def write_manifest(home: Path, member: str, hook: Path) -> None:
    home.mkdir(parents=True, exist_ok=True)
    (home / "current-build.json").write_text(json.dumps({"members": [{
        "member": member,
        "files": [{"file": hook.name, "path": str(hook), "sha256": "test"}],
    }]}))


def make_case(root: Path) -> tuple[Path, Path, Path, Path, str]:
    deploy_root = root / "deploy-root"
    member = deploy_root / "hestia" / "plugins" / "alpha"
    (member / "hooks").mkdir(parents=True)
    (deploy_root / "hestia" / "deploy").mkdir(parents=True)
    shutil.copyfile(REGISTRAR, deploy_root / "hestia" / "deploy" / "register-members.py")
    home = root / "home"
    hestia_home = home / ".hestia"
    installed = home / ".alpha" / "hooks" / "pre_tool_use.py"
    foreign = root / "foreign" / "pre_tool_use.py"
    outside = root / "hand-installed" / "session-mesh-inbox.sh"
    spec = {"install": {
        "dest": str(installed.parent),
        "files": ["hooks/pre_tool_use.py"],
        "default_role": "role:test",
        "registration": {"path": [".alpha", "settings.json"], "reader": "json-hook-commands"},
    }}
    template = {"hooks": {
        "PreToolUse": [{"matcher": "*", "hooks": [{
            "type": "command",
            "command": "HESTIA_HOME=@HESTIA_HOME@ python3 @HESTIA_PLUGIN_ROOT@/alpha/hooks/pre_tool_use.py",
            "timeout": 10,
        }]}],
        "SessionStart": [{"hooks": [{
            "type": "command", "command": f"python3 {outside}", "timeout": 10,
        }]}],
    }}
    (member / "expects.json").write_text(json.dumps(spec))
    (member / "hooks" / "hooks.json").write_text(json.dumps(template))
    config = home / ".alpha" / "settings.json"
    config.parent.mkdir(parents=True)
    installed.parent.mkdir(parents=True, exist_ok=True)
    installed.write_text("# test hook\n")
    outside.parent.mkdir(parents=True, exist_ok=True)
    outside.write_text("# hand-installed mesh hook\n")
    foreign_command = f"python3 {foreign}"
    config.write_text(json.dumps({"hooks": {
        "PreToolUse": [{"matcher": "*", "hooks": [
            {"type": "command", "command": f"python3 {installed}", "timeout": 10},
            {"type": "command", "command": foreign_command, "timeout": 10},
        ]}],
        "SessionStart": [{"hooks": [
            {"type": "command", "command": f"python3 {outside}", "timeout": 10},
        ]}],
    }}))
    write_manifest(hestia_home, "alpha", installed)
    return deploy_root, home, hestia_home, config, foreign_command


def main() -> int:
    text = SCRIPT.read_text()
    function = extract_function(text, "registration_drift")
    with tempfile.TemporaryDirectory(prefix="registration-drift-test-") as raw:
        root = Path(raw)
        deploy_root, home, hestia_home, config, foreign_command = make_case(root)
        before = config.read_bytes()
        rc, status, log = run_drift(function, deploy_root, home, hestia_home)
        check("stale owned registration is drift", (rc, status), (0, "drift"))
        check("dry-run drift check writes no registration", config.read_bytes(), before)
        check("drift output names the planned rewrite", "would rewrite" in log, True)

        env = dict(os.environ, HESTIA_HOME=str(hestia_home), DRY_RUN="0")
        repair = subprocess.run([
            "python3", str(deploy_root / "hestia" / "deploy" / "register-members.py"),
            "--home", str(home),
        ], capture_output=True, text=True, env=env, timeout=30)
        check("real registrar repair succeeds", repair.returncode, 0)
        rc, status, _ = run_drift(function, deploy_root, home, hestia_home)
        check("repaired registration is current", (rc, status), (1, "current"))
        check("foreign registration is untouched", foreign_command in config.read_text(), True)
        rc, status, _ = run_drift(function, deploy_root, home, hestia_home)
        check("outside-dest hook without a manifest row is not owned drift",
              (rc, status), (1, "current"))

        manifest_path = hestia_home / "current-build.json"
        manifest = json.loads(manifest_path.read_text())
        manifest["members"][0]["files"].insert(0, {
            "file": "pre_tool_use.py",
            "path": str(root / "stale-first" / "pre_tool_use.py"),
            "sha256": "stale",
        })
        manifest_path.write_text(json.dumps(manifest))
        rc, status, _ = run_drift(function, deploy_root, home, hestia_home)
        check("a stale first manifest row is checked beside a current row",
              (rc, status), (0, "drift(manifest registration)"))

        write_manifest(hestia_home, "alpha", root / "old-worktree" / "pre_tool_use.py")
        rc, status, _ = run_drift(function, deploy_root, home, hestia_home)
        check("manifest path absent from registration is drift",
              (rc, status), (0, "drift(manifest registration)"))
        write_manifest(hestia_home, "alpha", config.parent / "hooks" / "pre_tool_use.py")
        (hestia_home / "current-build.json").unlink()
        rc, status, _ = run_drift(function, deploy_root, home, hestia_home)
        check("an unreadable manifest is unmeasured",
              (rc, status), (2, "unmeasured(manifest or registrar unreadable)"))
        write_manifest(hestia_home, "alpha", config.parent / "hooks" / "pre_tool_use.py")

        registrar = deploy_root / "hestia" / "deploy" / "register-members.py"
        registrar.write_text("#!/usr/bin/env python3\nprint('  NARROW alpha: measured gap')\nraise SystemExit(8)\n")
        rc, status, _ = run_drift(function, deploy_root, home, hestia_home)
        check("foreign-only registration gap is unmeasured",
              (rc, status), (2, "unmeasured(foreign rc=8)"))
        registrar.write_text("#!/usr/bin/env python3\nraise SystemExit(10)\n")
        rc, status, _ = run_drift(function, deploy_root, home, hestia_home)
        check("foreign short timeout is unmeasured",
              (rc, status), (2, "unmeasured(foreign rc=10)"))
        registrar.write_text("#!/usr/bin/env python3\nprint('  would alpha: would rewrite PreToolUse/pre_tool_use.py')\nraise SystemExit(8)\n")
        rc, status, _ = run_drift(function, deploy_root, home, hestia_home)
        check("owned drift remains repairable beside a foreign gap", (rc, status), (0, "drift"))
        registrar.write_text("#!/usr/bin/env python3\nraise SystemExit(9)\n")
        rc, status, _ = run_drift(function, deploy_root, home, hestia_home)
        check("pending registration is repairable drift", (rc, status), (0, "drift(rc=9)"))
        registrar.write_text("#!/usr/bin/env python3\nraise SystemExit(7)\n")
        rc, status, log = run_drift(function, deploy_root, home, hestia_home)
        check("registrar failure is unmeasured", (rc, status), (2, "unmeasured(rc=7)"))
        check("registrar failure is logged", "rc=7" in log, True)
        registrar.write_text("#!/usr/bin/env python3\nprint('  would alpha: would rewrite PreToolUse/pre_tool_use.py')\nraise SystemExit(7)\n")
        rc, status, _ = run_drift(function, deploy_root, home, hestia_home)
        check("partial would-lines cannot make a failed registrar repairable",
              (rc, status), (2, "unmeasured(rc=7)"))

    current = text.split('\nif same_build "$running" "$target" && same_build "$ondisk" "$target"; then', 1)[1]
    current = current.split('if [ "$MODE" = "--check" ]', 1)[0]
    probe_program = (
        "set -euo pipefail\n"
        "MODE=full\nHESTIA_DEPLOY_HOOKS=1\ntarget=test\n"
        "inventory=\nmesh=\npost_deploy=\n"
        "same_build() { return 0; }\n"
        "manifest_build_id() { printf '%s\\n' test; }\n"
        "registration_drift() { registration_drift_status='unmeasured(foreign rc=8)'; return 2; }\n"
        "install_hooks() { printf '%s\\n' install_hooks; }\n"
        "install_inventory() { printf '%s\\n' install_inventory; }\n"
        "install_mesh() { printf '%s\\n' install_mesh; }\n"
        "run_post_deploy() { printf '%s\\n' run_post_deploy; }\n"
        "secret_hygiene() { printf '%s\\n' secret_hygiene; }\n"
        "hooks_repair_hint() { printf '%s\\n' reconcile-foreign; }\n"
        "log() { printf '%s\\n' \"$*\"; }\n"
        "trap 'printf \"COMPLETED=%s\\n\" \"${DEPLOY_COMPLETED:-0}\"' EXIT\n"
        + current
    )
    probe = subprocess.run(["bash", "-c", probe_program], capture_output=True, text=True, timeout=30)
    lines = probe.stdout.splitlines()
    upkeep = {"install_inventory", "install_mesh", "run_post_deploy", "secret_hygiene"}
    check("CURRENT unmeasured exits failure", probe.returncode, 1)
    check("CURRENT unmeasured preserves ordinary upkeep",
          [line for line in lines if line in upkeep],
          ["install_inventory", "install_mesh", "run_post_deploy", "secret_hygiene"])
    check("CURRENT unmeasured does not run the repair installer", "install_hooks" in lines, False)
    check("CURRENT unmeasured does not set the completion latch", "COMPLETED=0" in lines, True)
    check("CURRENT unmeasured reports HALF-DEPLOYED",
          any(line.startswith("HALF-DEPLOYED") for line in lines), True)
    check("CURRENT branch probes registration drift", "registration_drift" in current, True)
    check("drift triggers the members install",
          "registration drift" in current and "re-running the members' install" in current, True)
    check("CURRENT unmeasured initializes hooks",
          'hooks="unmeasured(registration drift)"' in current, True)
    install_hooks = extract_function(text, "install_hooks")
    check("install proves registrations after writing the manifest",
          "same_build \"$after\"" in install_hooks and
          install_hooks.index("registration_drift") > install_hooks.index('same_build "$after"'), True)

    if FAILS:
        print("FAIL\n  " + "\n  ".join(FAILS))
        return 1
    print("ok: template and manifest drift are measured; foreign gaps and unmeasured states stay distinct")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
