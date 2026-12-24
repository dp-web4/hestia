#!/usr/bin/env python3
"""deploy/register-members.py: registration is the installer's act, never a hand edit (#1133).

The case that must never regress is thor's, 2026-09-27: codex's config.toml carried observe.sh
on PostToolUse and nothing for witness.py, so the installer skipped the witness every cycle and
no codex act ever reached the chain. Case A reproduces that file shape and asserts the script
adds exactly the missing hook, that install-members.sh's own line-scan reader then SEES it, and
that a second run changes nothing. The rest are the ways this could go wrong quietly: a harness
that is not here must not be minted a registration (#1130), an unrendered placeholder must
refuse, a prepared write must re-check its source before it commits, a broken result must restore,
and DRY_RUN must write nothing.

Run: python3 tools/register_members_test.py   (bare; exit 1 on failure; pytest-collectable)
"""
from __future__ import annotations

import hashlib
import importlib.util
import json
import shutil
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
SCRIPT = REPO / "deploy" / "register-members.py"

_spec = importlib.util.spec_from_file_location("register_members", SCRIPT)
RM = importlib.util.module_from_spec(_spec)
assert _spec.loader is not None
_spec.loader.exec_module(RM)

CODEX_TOML = """approval_policy = "on-request"
sandbox_mode    = "workspace-write"

[features]
codex_hooks = true

# ---- hestia: the fail-closed scope + egress + society-safety gate ----
[[hooks.PreToolUse]]
matcher = ".*"

[[hooks.PreToolUse.hooks]]
type          = "command"
command       = "python3 /home/u/.codex/hooks/pre_tool_use.py"
statusMessage = "hestia: scope + safety gate"
timeout       = 15

[[hooks.SessionStart]]

[[hooks.SessionStart.hooks]]
type    = "command"
command = "/home/u/.codex/hooks/observe.sh"
timeout = 15

[[hooks.PostToolUse]]
matcher = ".*"

[[hooks.PostToolUse.hooks]]
type    = "command"
command = "/home/u/.codex/hooks/observe.sh"
timeout = 10

[[hooks.SessionEnd]]

[[hooks.SessionEnd.hooks]]
type    = "command"
command = "/home/u/.codex/hooks/hydrate.sh"
timeout = 20

[hooks.state]

[hooks.state."/home/u/.codex/config.toml:pre_tool_use:0:0"]
approved = true
"""


#: The hooks that load the seat projection, so carry the bootstrap locator on their line.
_LOCATOR_HOOKS = ("pre_tool_use.py", "before_tool.py", "witness.py")
#: What the governed template patch puts in front of each of them: the locator, and the launch role
#: as a pass-through whose default is the member's install.default_role.
_LOCATOR = 'HESTIA_HOME=@HESTIA_HOME@ HESTIA_ROLE="${HESTIA_ROLE:-@HESTIA_DEFAULT_ROLE@}" '
_ROLE_DEFAULT = "role:constellation:interactive-dev"


def _with_locator(text: str) -> str:
    """The template as the governed half of this change ships it: `HESTIA_HOME=@HESTIA_HOME@` on
    every gate and witness line. A no-op on a template that already carries it, so these tests
    measure the shipped shape whether or not the template edit has landed in this tree
    (test_shipped_templates_render_the_locator_onto_gate_and_witness pins the real files)."""
    doc = json.loads(text)
    for gs in (doc.get("hooks") or {}).values():
        for g in gs:
            for h in g.get("hooks") or []:
                c = h.get("command") or ""
                if c.split("/")[-1] in _LOCATOR_HOOKS and "@HESTIA_HOME@" not in c:
                    h["command"] = _LOCATOR + c
                if c.endswith("@HESTIA_PLUGIN_ROOT@/codex/hooks/hydrate.sh") and "CODEX_PLUGIN_ROOT" not in c:
                    h["command"] = c.replace("@HESTIA_PLUGIN_ROOT@/codex/hooks/hydrate.sh",
                                             "CODEX_PLUGIN_ROOT=@HESTIA_PLUGIN_SOURCE@ @HESTIA_PLUGIN_ROOT@/codex/hooks/hydrate.sh")
    return json.dumps(doc, indent=2) + "\n"


#: The disposition reader's line, as the governed template patch ships it (#845 R4/R4a, #849): on
#: PreToolUse and PostToolUse, the ports that reach a subagent, and on UserPromptSubmit, the port
#: that reaches an idle interactive parent. HESTIA_HOME (the lane is in the daemon's home), no role.
_READER = "HESTIA_HOME=@HESTIA_HOME@ python3 @HESTIA_PLUGIN_ROOT@/claude-code/hooks/disposition_deliver.py"
_READER_EVENTS = ("PreToolUse", "PostToolUse", "UserPromptSubmit")
#: Every file the claude-code template registers once the reader is in it.
_CC_FILES = ("pre_tool_use.py", "witness.py", "law_inject.py", "disposition_deliver.py")
#: The member-mesh pair every member template (claude-code, kimi, codex) registers since #1373:
#: SessionStart/session-mesh-inbox.sh and UserPromptSubmit/prompt-disposition-watch.sh. install-members.sh
#: installs them from plugins/member-mesh/RUNTIME_MANIFEST.txt (with hestia-mesh.py, the CLI they call).
_MESH_FILES = ("session-mesh-inbox.sh", "prompt-disposition-watch.sh")
_MESH_EVENTS = {"session-mesh-inbox.sh": "SessionStart", "prompt-disposition-watch.sh": "UserPromptSubmit"}
#: The id each member's mesh lines pin (#108 removed the CLI default; kimi's mesh id is kimi-code).
_MESH_ID = {"claude-code": "claude-code", "kimi": "kimi-code", "codex": "codex"}


def _mesh_cmd(member: str, dest, base: str, role: str | None = _ROLE_DEFAULT) -> str:
    """The mesh line as the shared renderer must write it: the member's pinned mesh id, the launch role
    pass-through when the member declares a default (codex declares none: the token is dropped)."""
    r = f'HESTIA_ROLE="${{HESTIA_ROLE:-{role}}}" ' if role else ""
    return f"HESTIA_MESH_PLUGIN={_MESH_ID[member]} {r}{dest}/{base}"


def _registered(out: str, member: str) -> list[str]:
    """Every `REGISTERED <member>: <event>/<file>` the run reported, sorted (the ensure line excluded)."""
    return sorted(ln.split(": ", 1)[1] for ln in out.splitlines()
                  if ln.strip().startswith(f"REGISTERED {member}:") and "ensure" not in ln)


def _with_reader(text: str) -> str:
    """The claude-code template as the governed half of THIS change ships it: the disposition reader
    registered on _READER_EVENTS. A no-op once the template carries it, so the fixture tests measure
    the shipped shape whether or not the patch has landed in this tree
    (test_shipped_claude_template_registers_the_disposition_reader pins the real file)."""
    doc = json.loads(text)
    hooks = doc.setdefault("hooks", {})
    for ev in _READER_EVENTS:
        gs = hooks.setdefault(ev, [])
        if any((h.get("command") or "").endswith("/disposition_deliver.py") for g in gs for h in g.get("hooks") or []):
            continue
        g = {"matcher": "*"} if ev != "UserPromptSubmit" else {}
        g["hooks"] = [{"type": "command", "command": _READER, "timeout": 3}]
        gs.append(g)
    return json.dumps(doc, indent=2) + "\n"


def _shipped_template(m: str, text: str) -> str:
    text = _with_locator(text)
    return _with_reader(text) if m == "claude-code" else text


def _copy_member(p: Path, m: str, keep_retired: bool = False) -> None:
    """The member's real manifest and template. A `retired` block (#1874) is dropped unless asked
    for: the reconcile tests use gemini as the real-shaped JSON harness, which retirement would
    turn into an unwire; the retirement tests below keep it."""
    (p / m / "hooks").mkdir(parents=True, exist_ok=True)
    doc = json.loads((REPO / "plugins" / m / "expects.json").read_text())
    if not keep_retired:
        doc.pop("retired", None)
    (p / m / "expects.json").write_text(json.dumps(doc, indent=2) + "\n")
    src = REPO / "plugins" / m / "hooks" / "hooks.json"
    if src.exists():
        (p / m / "hooks" / "hooks.json").write_text(_shipped_template(m, src.read_text()))


def _plugins(tmp: Path, members=("codex", "claude-code")) -> Path:
    """A plugins dir holding the REAL manifests and templates of `members`."""
    p = tmp / "plugins"
    for m in members:
        _copy_member(p, m)
    return p


DEST = {"codex": (".codex", "hooks"), "claude-code": (".claude", "hooks", "hestia"), "kimi": (".kimi-code", "hooks")}


def _install(tmp: Path, member: str, *bases: str) -> Path:
    """Stand in for install-members.sh's file install: put the named hook files at the member's
    declared dest, so the registrar -- which never registers a target that is not on disk -- will."""
    d = tmp.joinpath(*DEST[member])
    d.mkdir(parents=True, exist_ok=True)
    for b in bases:
        (d / b).write_text(f"# installed {b}\n")
    return d


def _installer_reader(path: Path) -> set[str]:
    """install-members.sh's toml-hook-commands reader, verbatim semantics: `command = "..."`
    lines, the absolute-path token's basename."""
    seen = set()
    for line in path.read_text().splitlines():
        m = re.match(r"""\s*command\s*=\s*(['"])(.*)\1\s*$""", line)
        if m:
            for tok in m.group(2).split():
                if tok.startswith("/"):
                    seen.add(os.path.basename(tok))
    return seen


def _hh(tmp: Path) -> str:
    """The HESTIA_HOME every run renders (a value of None in `env` unsets it)."""
    return str(tmp / "hestia-home")


def _run(tmp: Path, plugins: Path, *args: str, env: dict | None = None) -> subprocess.CompletedProcess:
    e = {k: v for k, v in os.environ.items() if k not in ("DRY_RUN", "HESTIA_WORKSPACE")}
    e["HESTIA_HOME"] = _hh(tmp)
    e.update(env or {})
    e = {k: v for k, v in e.items() if v is not None}
    return subprocess.run([sys.executable, str(SCRIPT), "--plugins", str(plugins), "--home", str(tmp), *args],
                          capture_output=True, text=True, env=e)


def test_thor_case_registers_only_the_missing_witness():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        cfg = tmp / ".codex" / "config.toml"
        cfg.parent.mkdir()
        cfg.write_text(CODEX_TOML)
        before = _installer_reader(cfg)
        assert "witness.py" not in before and "observe.sh" in before, before
        # the witness, and the member-mesh pair the template carries since #1373: thor's file had
        # neither, so all three are what is missing (installed, so the registrar may register them)
        _install(tmp, "codex", "witness.py", *_MESH_FILES)

        r = _run(tmp, plugins, "--member", "codex")
        assert r.returncode == 0, r.stdout + r.stderr
        assert "REGISTERED codex: PostToolUse/witness.py" in r.stdout, r.stdout
        # exactly the missing hooks registered, and nothing already present was touched
        assert _registered(r.stdout, "codex") == sorted(
            ["PostToolUse/witness.py"] + [f"{_MESH_EVENTS[b]}/{b}" for b in _MESH_FILES]), r.stdout
        assert r.stdout.count("REGISTERED codex") == 3, r.stdout
        after = cfg.read_text()
        # the mesh lines carry codex's pinned mesh id; codex declares no default role, so no role token
        hooks_dir = tmp / ".codex" / "hooks"
        for b in _MESH_FILES:
            assert f'command = "{_mesh_cmd("codex", hooks_dir, b, role=None)}"' in after, (b, after)
        assert after.startswith(CODEX_TOML), "existing content was rewritten or reordered"
        assert "python3 " + str(tmp / ".codex" / "hooks" / "witness.py") in after, after
        assert "@HESTIA" not in after, "an unrendered placeholder reached the config"
        assert (tmp / ".codex" / "config.toml.pre-register.bak").read_text() == CODEX_TOML

        # the installer's own reader now sees the witness: install-members will install it
        assert "witness.py" in _installer_reader(cfg)
        # and the result parses as TOML on an interpreter that can check
        try:
            import tomllib
            data = tomllib.loads(after)
            posts = data["hooks"]["PostToolUse"]
            cmds = [h["command"] for g in posts for h in g["hooks"]]
            assert any(c.endswith("witness.py") for c in cmds) and any(c.endswith("observe.sh") for c in cmds), cmds
            assert data["features"]["codex_hooks"] is True
        except ImportError:
            pass

        # idempotent: a second run is a byte-identical no-op
        r2 = _run(tmp, plugins, "--member", "codex")
        assert r2.returncode == 0 and "ok    codex" in r2.stdout, r2.stdout
        assert cfg.read_text() == after


KIMI_TOML = """default_model = "kimi"

[[hooks]]
event = "SessionStart"
command = "/HOME/.kimi-code/hooks/observe.sh"
timeout = 15

[[hooks]]
event = "PostToolUse"
command = "/HOME/.kimi-code/hooks/observe.sh"
timeout = 10

[[hooks]]
event = "PostToolUseFailure"
command = "/HOME/.kimi-code/hooks/observe.sh"
timeout = 10

[[hooks]]
event = "SessionEnd"
command = "/HOME/.kimi-code/hooks/observe.sh"
timeout = 10

[[hooks]]
event = "SessionEnd"
command = "/HOME/.kimi-code/hooks/hydrate.sh"
timeout = 20

[[hooks]]
event = "PostToolUse"
command = "HESTIA_PLUGIN_ID=kimi-code python3 /HOME/.kimi-code/hooks/witness.py"
timeout = 10

[[hooks]]
command = "python3 /HOME/.kimi-code/hooks/pre_tool_use.py"
event = "PreToolUse"
timeout = 15
"""


def test_kimi_flat_layout_registers_the_failure_witness_and_reconciles_owned_lines():
    """kimi's config is flat `[[hooks]] event = ...` tables. The seat already ran a witness on
    PostToolUse but none on PostToolUseFailure — the event kimi fires INSTEAD of PostToolUse for a
    failed call — so no failed kimi act was ever witnessed. Registration must see what is there (keys
    in either order) and add that. Since the reconcile (dp 2026-10-06) the owned gate and witness
    lines are also rewritten to the template (the locator added, the hand-added HESTIA_PLUGIN_ID
    gone), IN PLACE: every other line of the file stays where and as it was."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp, ("codex", "claude-code", "kimi"))
        cfg = tmp / ".kimi-code" / "config.toml"
        cfg.parent.mkdir()
        before = KIMI_TOML.replace("/HOME", str(tmp))
        cfg.write_text(before)
        # the seat's hooks are installed (the registrar registers nothing that is not on disk, #1142)
        _install(tmp, "kimi", "observe.sh", "hydrate.sh", "witness.py", "pre_tool_use.py", *_MESH_FILES)
        r = _run(tmp, plugins, "--member", "kimi")
        assert r.returncode == 0, r.stdout + r.stderr
        added = _registered(r.stdout, "kimi")
        assert "PostToolUseFailure/witness.py" in r.stdout, r.stdout
        assert "REGISTERED kimi: PreToolUse/pre_tool_use.py" not in r.stdout, "a key-order-swapped table was not read"
        hh = os.path.realpath(_hh(tmp))
        assert f"REWROTE kimi: PreToolUse/pre_tool_use.py: command 'python3 {tmp}/.kimi-code/hooks/pre_tool_use.py' " \
               f"-> 'HESTIA_HOME={hh} HESTIA_ROLE=\"${{HESTIA_ROLE:-{_ROLE_DEFAULT}}}\" python3 {tmp}/.kimi-code/hooks/pre_tool_use.py'" in r.stdout, r.stdout
        assert "REWROTE kimi: PostToolUse/witness.py: command 'HESTIA_PLUGIN_ID=kimi-code python3" in r.stdout, r.stdout
        after = cfg.read_text()
        # in place: the same lines, in the same order, but the two owned commands
        old_lines, new_lines = before.split("\n"), after.split("\n")[:len(before.split("\n"))]
        diffs = [(a, b) for a, b in zip(old_lines, new_lines) if a != b]
        assert [a for a, _b in diffs] == [
            f'command = "HESTIA_PLUGIN_ID=kimi-code python3 {tmp}/.kimi-code/hooks/witness.py"',
            f'command = "python3 {tmp}/.kimi-code/hooks/pre_tool_use.py"'], diffs
        assert "[[hooks.PostToolUseFailure" not in after, "wrote codex's nested layout into kimi's flat file"
        try:
            import tomllib
            data = tomllib.loads(after)
            evs = [(h["event"], h["command"].split()[-1].rsplit("/", 1)[-1]) for h in data["hooks"]]
            assert ("PostToolUseFailure", "witness.py") in evs, evs
            # the mesh pair (#1373) lands as flat tables, pinned to kimi's MESH id (kimi-code, not the
            # plugin dir name), with the launch role pass-through and nothing left unrendered
            dest = tmp / ".kimi-code" / "hooks"
            mesh = {(h["event"], h["command"]) for h in data["hooks"] if h["command"].endswith(_MESH_FILES)}
            assert mesh == {(_MESH_EVENTS[b], _mesh_cmd("kimi", dest, b)) for b in _MESH_FILES}, mesh
        except ImportError:
            pass
        assert "HESTIA_MESH_PLUGIN=kimi-code " in after and "HESTIA_MESH_PLUGIN=kimi " not in after, after
        assert "@HESTIA" not in after, "an unrendered placeholder reached the config"
        r2 = _run(tmp, plugins, "--member", "kimi")
        assert r2.returncode == 0 and "REGISTERED" not in r2.stdout, r2.stdout
        assert cfg.read_text() == after, "a second run was not a no-op"
        # the failure witness, plus the mesh pair the #1373 template adds (this host had neither)
        assert added == sorted(["PostToolUseFailure/witness.py"] + [f"{_MESH_EVENTS[b]}/{b}" for b in _MESH_FILES]), added


def test_ensure_adds_the_feature_flag_when_absent():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        cfg = tmp / ".codex" / "config.toml"
        cfg.parent.mkdir()
        cfg.write_text('approval_policy = "on-request"\n')     # no [features], no hooks at all
        _install(tmp, "codex", "pre_tool_use.py", "observe.sh", "witness.py", "hydrate.sh", *_MESH_FILES)
        r = _run(tmp, plugins, "--member", "codex")
        assert r.returncode == 0, r.stdout + r.stderr
        text = cfg.read_text()
        assert re.search(r"^\[features\]\n\ncodex_hooks = true|^\[features\]\ncodex_hooks = true", text, re.M) or \
            "codex_hooks = true" in text, text
        assert "ensure [features] codex_hooks = true" in r.stdout, r.stdout
        for base in ("pre_tool_use.py", "observe.sh", "witness.py", "hydrate.sh") + _MESH_FILES:
            assert base in _installer_reader(cfg), base
        try:
            import tomllib
            tomllib.loads(text)
        except ImportError:
            pass


def test_json_member_merges_without_disturbing_other_keys():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        # claude-code ships no hooks.json template in this repo: give the fixture one, in the
        # same shape codex's has, so the JSON path is exercised end to end.
        tpl = {"hooks": {"PreToolUse": [{"matcher": ".*", "hooks": [{"type": "command",
                "command": "python3 @HESTIA_PLUGIN_ROOT@/claude-code/hooks/pre_tool_use.py", "timeout": 15}]}],
                         "PostToolUse": [{"matcher": ".*", "hooks": [{"type": "command",
                "command": "python3 @HESTIA_PLUGIN_ROOT@/claude-code/hooks/witness.py", "timeout": 10}]}]}}
        (plugins / "claude-code" / "hooks" / "hooks.json").write_text(json.dumps(tpl))
        cfg = tmp / ".claude" / "settings.json"
        cfg.parent.mkdir()
        existing = {"permissions": {"allow": ["Bash(ls:*)"]},
                    "hooks": {"PreToolUse": [{"matcher": ".*", "hooks": [
                        {"type": "command", "command": "python3 /somewhere/else/pre_tool_use.py"}]}],
                              "PreCompact": [{"hooks": [{"type": "command", "command": "node /x/pre-compact.js"}]}]}}
        cfg.write_text(json.dumps(existing, indent=2))
        _install(tmp, "claude-code", "witness.py")
        r = _run(tmp, plugins, "--member", "claude-code")
        # One-gate stage C: the gate's existing registration declares NO timeout, which the
        # registrar now reports SHORT (exit 10) — the gate's bound should be explicit. It is a
        # report: nothing about the registration is rewritten without --raise-timeouts.
        assert r.returncode == 10, r.stdout + r.stderr
        assert "SHORT claude-code: PreToolUse/pre_tool_use.py is registered with timeout None" in r.stdout
        data = json.loads(cfg.read_text())
        assert data["permissions"] == existing["permissions"]
        assert data["hooks"]["PreCompact"] == existing["hooks"]["PreCompact"]
        # the gate was already registered (by basename, at a different path): left alone
        assert data["hooks"]["PreToolUse"] == existing["hooks"]["PreToolUse"]
        assert "REGISTERED claude-code: PreToolUse/pre_tool_use.py" not in r.stdout
        posts = [h["command"] for g in data["hooks"]["PostToolUse"] for h in g["hooks"]]
        assert posts == ["python3 " + str(tmp / ".claude" / "hooks" / "hestia" / "witness.py")], posts
        r2 = _run(tmp, plugins, "--member", "claude-code")
        assert "ok    claude-code" in r2.stdout and json.loads(cfg.read_text()) == data


def _claude_foreign_witness_config(tmp, owned=False, failure=False):
    commands = [{"type": "command", "command": "python3 /opt/foreign/witness.py", "timeout": 3}]
    if owned:
        commands.append({"type": "command",
                         "command": f"python3 {tmp}/.claude/hooks/hestia/witness.py", "timeout": 3})
    hooks = {"PostToolUse": [{"matcher": "*", "hooks": commands}]}
    if failure:
        hooks["PostToolUseFailure"] = [{"matcher": "*", "hooks": commands}]
    return {"hooks": hooks}


def test_foreign_success_witness_leaves_failure_gap_visible():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        cfg = tmp / ".claude" / "settings.json"
        cfg.parent.mkdir()
        cfg.write_text(json.dumps(_claude_foreign_witness_config(tmp)))
        _install(tmp, "claude-code", *_CC_FILES, *_MESH_FILES)
        r = _run(tmp, plugins, "--member", "claude-code")
        assert r.returncode == 0, r.stdout + r.stderr
        assert "UNCOVERED claude-code: PostToolUseFailure/witness.py" in r.stdout, r.stdout
        assert "PostToolUseFailure" not in json.loads(cfg.read_text())["hooks"]
        r2 = _run(tmp, plugins, "--member", "claude-code")
        assert "partial claude-code" in r2.stdout and "every templated hook is registered" not in r2.stdout


def test_owned_and_foreign_success_witnesses_do_not_suppress_failure_registration():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        cfg = tmp / ".claude" / "settings.json"
        cfg.parent.mkdir()
        cfg.write_text(json.dumps(_claude_foreign_witness_config(tmp, owned=True)))
        _install(tmp, "claude-code", *_CC_FILES, *_MESH_FILES)
        r = _run(tmp, plugins, "--member", "claude-code")
        assert r.returncode == 0, r.stdout + r.stderr
        assert "UNCOVERED" not in r.stdout, r.stdout
        assert "REGISTERED claude-code: PostToolUseFailure/witness.py" in r.stdout, r.stdout
        data = json.loads(cfg.read_text())
        assert any(h["command"].endswith("witness.py")
                   for group in data["hooks"]["PostToolUseFailure"] for h in group["hooks"])


def test_daemon_shaped_outcome_witness_is_not_reported_uncovered():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        cfg = tmp / ".claude" / "settings.json"
        cfg.parent.mkdir()
        command = {"type": "command", "command": f"python3 {REPO}/plugins/claude-code/hooks/witness.py",
                   "timeout": 3}
        cfg.write_text(json.dumps({"hooks": {
            "PostToolUse": [{"matcher": "*", "hooks": [command]}],
            "PostToolUseFailure": [{"matcher": "*", "hooks": [command]}]}}))
        _install(tmp, "claude-code", *_CC_FILES, *_MESH_FILES)
        r = _run(tmp, plugins, "--member", "claude-code")
        assert r.returncode == 0, r.stdout + r.stderr
        assert "UNCOVERED" not in r.stdout, r.stdout
        r2 = _run(tmp, plugins, "--member", "claude-code")
        assert "partial claude-code" not in r2.stdout and "UNCOVERED" not in r2.stdout, r2.stdout
        assert "ok    claude-code" in r2.stdout and "every templated hook is registered" in r2.stdout, r2.stdout


def test_foreign_failure_witness_is_coverage_not_an_uncovered_seat():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        cfg = tmp / ".claude" / "settings.json"
        cfg.parent.mkdir()
        cfg.write_text(json.dumps(_claude_foreign_witness_config(tmp, failure=True)))
        _install(tmp, "claude-code", *_CC_FILES, *_MESH_FILES)
        r = _run(tmp, plugins, "--member", "claude-code")
        assert r.returncode == 0, r.stdout + r.stderr
        assert "UNCOVERED" not in r.stdout, r.stdout
        r2 = _run(tmp, plugins, "--member", "claude-code")
        assert "partial claude-code" not in r2.stdout and "UNCOVERED" not in r2.stdout, r2.stdout
        assert "ok    claude-code" in r2.stdout and "every templated hook is registered" in r2.stdout, r2.stdout


def test_codex_success_only_template_does_not_invent_a_failure_gap():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        cfg = tmp / ".codex" / "config.toml"
        cfg.parent.mkdir()
        cfg.write_text("""[[hooks.PostToolUse]]
matcher = \".*\"

[[hooks.PostToolUse.hooks]]
type = \"command\"
command = \"python3 /opt/foreign/witness.py\"
timeout = 10
""")
        _install(tmp, "codex", "pre_tool_use.py", "observe.sh", "witness.py", "hydrate.sh", *_MESH_FILES)
        r = _run(tmp, plugins, "--member", "codex")
        assert r.returncode == 0, r.stdout + r.stderr
        assert "UNCOVERED" not in r.stdout, r.stdout
        r2 = _run(tmp, plugins, "--member", "codex")
        assert "partial codex" not in r2.stdout and "UNCOVERED" not in r2.stdout, r2.stdout
        assert "ok    codex" in r2.stdout and "every templated hook is registered" in r2.stdout, r2.stdout


def test_a_harness_not_on_this_host_is_not_minted():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)          # no ~/.codex here
        r = _run(tmp, plugins, "--member", "codex")
        assert r.returncode == 0 and "skip  codex" in r.stdout and "not on this host" in r.stdout, r.stdout
        assert not (tmp / ".codex").exists()


def test_unrendered_placeholder_refuses():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        t = json.loads((plugins / "codex" / "hooks" / "hooks.json").read_text())
        t["hooks"]["PostToolUse"][0]["hooks"][0]["command"] = "@SOMEONE_FORGOT@/observe.sh"
        (plugins / "codex" / "hooks" / "hooks.json").write_text(json.dumps(t))
        cfg = tmp / ".codex" / "config.toml"
        cfg.parent.mkdir()
        cfg.write_text(CODEX_TOML)
        r = _run(tmp, plugins, "--member", "codex")
        assert r.returncode == 7 and "REFUSED codex" in r.stdout, (r.returncode, r.stdout)
        assert cfg.read_text() == CODEX_TOML


def test_dry_run_writes_nothing():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        cfg = tmp / ".codex" / "config.toml"
        cfg.parent.mkdir()
        cfg.write_text(CODEX_TOML)
        r = _run(tmp, plugins, "--member", "codex", env={"DRY_RUN": "1"})
        assert r.returncode == 0 and "would codex: would add PostToolUse/witness.py" in r.stdout, r.stdout
        assert cfg.read_text() == CODEX_TOML
        assert not (tmp / ".codex" / "config.toml.pre-register.bak").exists()
        assert not (tmp / ".codex" / "hooks").exists(), "DRY_RUN made a directory"


def test_workspace_placeholder_renders_from_env_or_drops():
    dest = "/home/u/.codex/hooks"
    c = "HESTIA_WORKSPACE=@HESTIA_WORKSPACE@ python3 @HESTIA_PLUGIN_ROOT@/codex/hooks/pre_tool_use.py"
    saved = os.environ.pop("HESTIA_WORKSPACE", None)
    try:
        assert RM.render_command(c, "codex", dest) == f"python3 {dest}/pre_tool_use.py"
        os.environ["HESTIA_WORKSPACE"] = "/w"
        assert RM.render_command(c, "codex", dest) == f"HESTIA_WORKSPACE=/w python3 {dest}/pre_tool_use.py"
    finally:
        os.environ.pop("HESTIA_WORKSPACE", None)
        if saved is not None:
            os.environ["HESTIA_WORKSPACE"] = saved


def test_a_member_without_a_template_is_named_as_still_a_hand_edit():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        (plugins / "codex" / "hooks" / "hooks.json").unlink()
        (tmp / ".codex").mkdir()
        r = _run(tmp, plugins, "--member", "codex")
        assert r.returncode == 0 and "ships no hooks/hooks.json template" in r.stdout, r.stdout



def test_a_failed_write_restores_what_this_run_read_not_the_first_backup():
    """The restore used to copy `.pre-register.bak`, which is written only on the FIRST run ever:
    a failure later would roll the harness config back past every edit made since."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        cfg = tmp / ".codex" / "config.toml"
        cfg.parent.mkdir()
        cfg.write_text(CODEX_TOML)
        (tmp / ".codex" / "config.toml.pre-register.bak").write_text("# STALE: the config of weeks ago\n")
        _install(tmp, "codex", "witness.py")
        spec = json.loads((plugins / "codex" / "expects.json").read_text())["install"]
        template = json.loads((plugins / "codex" / "hooks" / "hooks.json").read_text())
        calls = []
        orig = RM.validate_toml
        RM.validate_toml = lambda text: calls.append(1) or (None if len(calls) == 1 else "forced: after-write parse failure")
        try:
            verdict, changes = RM.register_member("codex", spec, template, str(tmp), False,
                                                  env={"HESTIA_HOME": _hh(tmp)}, source=str(plugins / "codex"))
        finally:
            RM.validate_toml = orig
        assert verdict == "failed" and "restored as it was" in changes[0], (verdict, changes)
        assert cfg.read_text() == CODEX_TOML, "restored something other than what this run read"
        assert not list(cfg.parent.glob(".config.toml.register-tmp")), "a temp file was left behind"


def test_a_write_keeps_the_config_file_mode():
    """~/.codex/config.toml is 0600; an atomic replace from a fresh temp file must not loosen it."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        cfg = tmp / ".codex" / "config.toml"
        cfg.parent.mkdir()
        cfg.write_text(CODEX_TOML)
        os.chmod(cfg, 0o600)
        _install(tmp, "codex", "witness.py", *_MESH_FILES)
        r = _run(tmp, plugins, "--member", "codex")
        assert r.returncode == 0 and "REGISTERED codex" in r.stdout, r.stdout + r.stderr
        assert (os.stat(cfg).st_mode & 0o777) == 0o600, oct(os.stat(cfg).st_mode & 0o777)

def test_claude_code_template_registers_the_gate_and_law_inject_beside_an_existing_witness():
    """thor 2026-09-28: settings.json carried only the PostToolUse witness (the daemon's merge) plus the
    inventory on SessionStart; the gate and law_inject were hand edits. The shipped template must add
    exactly those two, by basename, and leave the witness, the inventory line and unrelated keys alone."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)          # copies the REAL claude-code template
        assert (plugins / "claude-code" / "hooks" / "hooks.json").exists(), "the claude-code template must ship"
        cfg = tmp / ".claude" / "settings.json"
        cfg.parent.mkdir()
        existing = {"permissions": {"allow": ["Bash(ls:*)"]},
                    "hooks": {"PostToolUse": [{"matcher": "*", "hooks": [
                                  {"type": "command", "command": "python3 /elsewhere/hestia/witness.py", "timeout": 3}]}],
                              "SessionStart": [{"hooks": [
                                  {"type": "command", "command": "/home/u/.local/bin/hestia-agent-inventory --workspace /w --brief", "timeout": 20}]}]}}
        cfg.write_text(json.dumps(existing, indent=2))
        _install(tmp, "claude-code", "pre_tool_use.py", "law_inject.py", "disposition_deliver.py", *_MESH_FILES)
        r = _run(tmp, plugins, "--member", "claude-code")
        assert r.returncode == 0, r.stdout + r.stderr
        assert "REGISTERED claude-code: PreToolUse/pre_tool_use.py" in r.stdout, r.stdout
        assert "REGISTERED claude-code: SessionStart/law_inject.py" in r.stdout, r.stdout
        for ev in _READER_EVENTS:
            assert f"REGISTERED claude-code: {ev}/disposition_deliver.py" in r.stdout, r.stdout
        # and the member-mesh pair the #1373 template adds; nothing else
        for b in _MESH_FILES:
            assert f"REGISTERED claude-code: {_MESH_EVENTS[b]}/{b}" in r.stdout, r.stdout
        assert len(_registered(r.stdout, "claude-code")) == 2 + len(_READER_EVENTS) + len(_MESH_FILES), r.stdout
        assert "REGISTERED claude-code: PostToolUse/witness.py" not in r.stdout, \
            "the witness was already registered (at another path) and must not be duplicated"
        assert "FOREIGN claude-code: PostToolUse/witness.py is registered at /elsewhere/hestia/witness.py" in r.stdout, r.stdout
        data = json.loads(cfg.read_text())
        assert data["permissions"] == existing["permissions"]
        assert "PostToolUseFailure" not in data["hooks"], \
            "a foreign PostToolUse witness owns failures too; Hestia must not install a failure-only twin"
        dest = tmp / ".claude" / "hooks" / "hestia"
        reader = f"HESTIA_HOME={os.path.realpath(_hh(tmp))} python3 {dest}/disposition_deliver.py"
        pre = [h["command"] for g in data["hooks"]["PreToolUse"] for h in g["hooks"]]
        assert pre == [f'HESTIA_HOME={os.path.realpath(_hh(tmp))} HESTIA_ROLE="${{HESTIA_ROLE:-{_ROLE_DEFAULT}}}" '
                       f'python3 {dest}/pre_tool_use.py', reader], pre
        assert data["hooks"]["PreToolUse"][0]["matcher"] == "*"
        posts = [h["command"] for g in data["hooks"]["PostToolUse"] for h in g["hooks"]]
        assert posts == ["python3 /elsewhere/hestia/witness.py", reader], posts
        starts = [h["command"] for g in data["hooks"]["SessionStart"] for h in g["hooks"]]
        assert starts[0].startswith("/home/u/.local/bin/hestia-agent-inventory") and starts[1] == f"python3 {dest}/law_inject.py", starts
        assert starts[2:] == [_mesh_cmd("claude-code", dest, "session-mesh-inbox.sh")], starts
        prompts = [h["command"] for g in data["hooks"]["UserPromptSubmit"] for h in g["hooks"]]
        assert prompts == [reader, _mesh_cmd("claude-code", dest, "prompt-disposition-watch.sh")], prompts
        assert "@HESTIA" not in cfg.read_text()
        r2 = _run(tmp, plugins, "--member", "claude-code")
        assert "UNCOVERED claude-code: PostToolUseFailure/witness.py" in r2.stdout, r2.stdout
        assert "partial claude-code" in r2.stdout and json.loads(cfg.read_text()) == data


def test_claude_code_template_on_an_empty_settings_registers_every_hook_once_installed():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        (tmp / ".claude").mkdir()
        dest = _install(tmp, "claude-code", *_CC_FILES, *_MESH_FILES)
        r = _run(tmp, plugins, "--member", "claude-code")
        assert r.returncode == 0, r.stdout + r.stderr
        text = (tmp / ".claude" / "settings.json").read_text()
        data = json.loads(text)
        got = {ev: [h["command"].split("/")[-1] for g in gs for h in g["hooks"]] for ev, gs in data["hooks"].items()}
        assert got == {"PreToolUse": ["pre_tool_use.py", "disposition_deliver.py"],
                       "PostToolUse": ["witness.py", "disposition_deliver.py"],
                       "PostToolUseFailure": ["witness.py"],
                       "UserPromptSubmit": ["disposition_deliver.py", "prompt-disposition-watch.sh"],
                       "SessionStart": ["law_inject.py", "session-mesh-inbox.sh"]}, got
        # the mesh pair (#1373) renders with claude-code's pinned mesh id and the launch-role pass-through,
        # at the template's timeouts, and nothing is left unrendered
        mesh = {h["command"]: h.get("timeout") for gs in data["hooks"].values() for g in gs for h in g["hooks"]
                if h["command"].endswith(_MESH_FILES)}
        assert mesh == {_mesh_cmd("claude-code", dest, "session-mesh-inbox.sh"): 15,
                        _mesh_cmd("claude-code", dest, "prompt-disposition-watch.sh"): 5}, mesh
        assert "@HESTIA" not in text, text


def test_a_target_not_on_disk_is_pending_never_registered():
    """#1142 review, case 1: registration used to write commands into ~/.claude/hooks/hestia on a
    host where nothing had created it, and install-members.sh then died on the missing directory,
    leaving live registrations pointing at nothing. A target that is not on disk is PENDING."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        (tmp / ".claude").mkdir()
        r = _run(tmp, plugins, "--member", "claude-code")
        assert r.returncode == 9, (r.returncode, r.stdout)
        # one PENDING per (event, file): gate, witness, law_inject, the reader on three events, and
        # (since #1373) the member-mesh pair, session-mesh-inbox.sh + prompt-disposition-watch.sh: 9
        assert r.stdout.count("PENDING claude-code") == 9 and "REGISTERED" not in r.stdout, r.stdout
        for b in _MESH_FILES:
            assert f"PENDING claude-code: {_MESH_EVENTS[b]}/{b}" in r.stdout, r.stdout
        assert "every templated hook is registered" not in r.stdout
        assert not (tmp / ".claude" / "settings.json").exists(), "a registration was written for files that do not exist"


def test_plan_names_every_hook_to_add_with_its_target():
    """install-members.sh reads this to install BEFORE registering: member<TAB>basename<TAB>target."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        (tmp / ".claude").mkdir()
        r = _run(tmp, plugins, "--member", "claude-code", "--plan")
        assert r.returncode == 0, r.stdout + r.stderr
        rows = [ln.split("\t") for ln in r.stdout.splitlines() if ln.strip()]
        dest = str(tmp / ".claude" / "hooks" / "hestia")
        # one row per (event, file), as codex's observe.sh already has: the reader rides three
        # events, and install-members.sh keys its plan by member/basename, so it installs it once
        # (#1373: and one row for each of the member-mesh pair)
        want = [["claude-code", b, f"{dest}/{b}"]
                for b in _CC_FILES + ("witness.py",) + ("disposition_deliver.py",) * 2 + _MESH_FILES]
        assert sorted(rows) == sorted(want), rows
        assert not (tmp / ".claude" / "settings.json").exists() and not (tmp / ".claude" / "hooks").exists(), "--plan wrote something"


def test_a_read_only_gate_is_narrow_when_foreign_and_widened_when_owned():
    """#1142 review, case 2: an existing PreToolUse gate with matcher 'Read' was reported as 'every
    templated hook is registered' and left as it was. The all-tools gate is NOT wired; say so.
    Since the reconcile (dp 2026-10-06) that holds for a line hestia does NOT own (a target outside
    the declared dest): NARROW, exit 8, untouched. A narrow line hestia DID install is rewritten
    to the template's matcher -- the deployer owns it -- and nothing else in its group moves."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        dest = _install(tmp, "claude-code", *_CC_FILES, *_MESH_FILES)
        cfg = tmp / ".claude" / "settings.json"
        narrow = {"hooks": {"PreToolUse": [{"matcher": "Read", "hooks": [
            {"type": "command", "command": "python3 /opt/elsewhere/pre_tool_use.py", "timeout": 10}]}]}}
        cfg.write_text(json.dumps(narrow, indent=2))
        r = _run(tmp, plugins, "--member", "claude-code")
        assert r.returncode == 8, (r.returncode, r.stdout)
        assert "NARROW claude-code: PreToolUse/pre_tool_use.py is registered only for matcher 'Read'" in r.stdout, r.stdout
        assert "every templated hook is registered" not in r.stdout, r.stdout
        data = json.loads(cfg.read_text())
        assert data["hooks"]["PreToolUse"][0] == narrow["hooks"]["PreToolUse"][0], "a foreign narrow gate was rewritten"
        # the other two hooks, which are not narrow, still register
        assert "REGISTERED claude-code: PostToolUse/witness.py" in r.stdout, r.stdout
        assert "REGISTERED claude-code: SessionStart/law_inject.py" in r.stdout, r.stdout

        # owned: the same narrow gate, at the declared dest
        owned = {"hooks": {"PreToolUse": [{"matcher": "Read", "hooks": [
            {"type": "command", "command": f"python3 {dest}/pre_tool_use.py", "timeout": 10}]}]}}
        cfg.write_text(json.dumps(owned, indent=2))
        r = _run(tmp, plugins, "--member", "claude-code")
        assert r.returncode == 0, (r.returncode, r.stdout)
        assert "REWROTE claude-code: PreToolUse/pre_tool_use.py: matcher 'Read' -> '*'" in r.stdout, r.stdout
        pre = json.loads(cfg.read_text())["hooks"]["PreToolUse"]
        gates = [g for g in pre if any(h["command"].endswith("/pre_tool_use.py") for h in g["hooks"])]
        assert len(gates) == 1 and gates[0]["matcher"] == "*", pre
        assert gates[0]["hooks"][0]["command"].startswith("HESTIA_HOME="), pre


def test_an_owned_hook_sharing_a_group_is_moved_never_the_foreign_hooks_matcher():
    """A matcher lives on the GROUP. When an owned narrow hook shares its group with a hook hestia
    does not own, rewriting the group's matcher would widen the foreign hook too: the owned hook is
    moved to a group of its own instead, and the foreign one stays exactly where and as it was."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        dest = _install(tmp, "claude-code", *_CC_FILES, *_MESH_FILES)
        cfg = tmp / ".claude" / "settings.json"
        foreign = {"type": "command", "command": "node /w/snarc/pre-tool-use.js", "timeout": 15}
        cfg.write_text(json.dumps({"hooks": {"PreToolUse": [{"matcher": "Read", "hooks": [
            {"type": "command", "command": f"python3 {dest}/pre_tool_use.py", "timeout": 10}, foreign]}]}}, indent=2))
        r = _run(tmp, plugins, "--member", "claude-code")
        assert r.returncode == 0, (r.returncode, r.stdout)
        assert "moved to its own group" in r.stdout, r.stdout
        pre = json.loads(cfg.read_text())["hooks"]["PreToolUse"]
        assert pre[0] == {"matcher": "Read", "hooks": [foreign]}, pre
        gate = [g for g in pre[1:] if any(h["command"].endswith("/pre_tool_use.py") for h in g["hooks"])]
        assert len(gate) == 1 and gate[0]["matcher"] == "*" and \
            [h["command"].split("/")[-1] for h in gate[0]["hooks"]] == ["pre_tool_use.py"], pre
        again = _run(tmp, plugins, "--member", "claude-code")
        assert again.returncode == 0 and "REWROTE" not in again.stdout and "ok    claude-code" in again.stdout, again.stdout


def test_a_foreign_hook_without_a_command_keeps_its_group_and_matcher():
    """Codex review 17401 P2: group ownership was counted from the hooks the reader INDEXES, and the
    index skips entries with no `command` -- a `type: prompt` (or agent) hook. A group holding an
    owned narrow gate and a foreign prompt read as wholly owned, so the matcher was rewritten on the
    GROUP and the unrelated prompt started running for every tool. Every entry counts: the owned
    hook moves to its own group, and the foreign one stays byte-identical under its own matcher."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        dest = _install(tmp, "claude-code", *_CC_FILES, *_MESH_FILES)
        cfg = tmp / ".claude" / "settings.json"
        prompt = {"type": "prompt", "prompt": "Review this read request."}
        cfg.write_text(json.dumps({"hooks": {"PreToolUse": [{"matcher": "Read", "hooks": [
            {"type": "command", "command": f"python3 {dest}/pre_tool_use.py", "timeout": 10}, prompt]}]}}, indent=2))
        r = _run(tmp, plugins, "--member", "claude-code")
        assert r.returncode == 0, (r.returncode, r.stdout)
        pre = json.loads(cfg.read_text())["hooks"]["PreToolUse"]
        assert pre[0] == {"matcher": "Read", "hooks": [prompt]}, pre
        gate = [g for g in pre[1:] if any(h["command"].endswith("/pre_tool_use.py") for h in g["hooks"])]
        assert len(gate) == 1 and gate[0]["matcher"] == "*" and \
            [h["command"].split("/")[-1] for h in gate[0]["hooks"]] == ["pre_tool_use.py"], pre
        assert "moved to its own group" in r.stdout, r.stdout
        # nested TOML: the same shape, a foreign entry with no command
        _plugins(tmp, ("codex",))
        _install(tmp, "codex", "pre_tool_use.py", "witness.py", "observe.sh", "hydrate.sh", *_MESH_FILES)
        toml = tmp / ".codex" / "config.toml"
        foreign = '[[hooks.PreToolUse.hooks]]\ntype = "prompt"\nprompt = "Review this shell call."\n'
        toml.write_text('[[hooks.PreToolUse]]\nmatcher = "shell"\n\n[[hooks.PreToolUse.hooks]]\ntype = "command"\n'
                        f'command = "python3 {tmp}/.codex/hooks/pre_tool_use.py"\ntimeout = 15\n\n' + foreign)
        r = _run(tmp, plugins, "--member", "codex")
        assert r.returncode == 0, (r.returncode, r.stdout)
        import tomllib
        g = tomllib.loads(toml.read_text())["hooks"]["PreToolUse"]
        assert g[0] == {"matcher": "shell", "hooks": [{"type": "prompt", "prompt": "Review this shell call."}]}, g
        assert any(gg.get("matcher") == ".*" and gg["hooks"][0]["command"].endswith("/pre_tool_use.py") for gg in g[1:]), g
        assert foreign in toml.read_text(), toml.read_text()


def test_a_narrow_toml_matcher_is_read_from_its_group():
    """The TOML reader takes the matcher from the GROUP header, not the `.hooks` entry header."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        cfg = tmp / ".codex" / "config.toml"
        cfg.parent.mkdir()
        cfg.write_text(CODEX_TOML.replace('[[hooks.PreToolUse]]\nmatcher = ".*"', '[[hooks.PreToolUse]]\nmatcher = "shell"'))
        _install(tmp, "codex", "witness.py")
        r = _run(tmp, plugins, "--member", "codex")
        assert r.returncode == 8, (r.returncode, r.stdout)
        assert "NARROW codex: PreToolUse/pre_tool_use.py is registered only for matcher 'shell'" in r.stdout, r.stdout
        assert "REGISTERED codex: PostToolUse/witness.py" in r.stdout, r.stdout


def test_an_inline_comment_on_a_narrow_toml_matcher_is_still_narrow():
    """#1142 re-review P1: `matcher = "shell" # deliberately narrow` was not recognised by the line scan,
    the matcher stayed None (all tools), and the second run certified 'every templated hook is registered'."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        cfg = tmp / ".codex" / "config.toml"
        cfg.parent.mkdir()
        cfg.write_text(CODEX_TOML.replace('[[hooks.PreToolUse]]\nmatcher = ".*"',
                                          '[[hooks.PreToolUse]]\nmatcher = "shell" # deliberately narrow'))
        _install(tmp, "codex", "witness.py")
        for run in (1, 2):
            r = _run(tmp, plugins, "--member", "codex")
            assert r.returncode == 8, (run, r.returncode, r.stdout)
            assert "NARROW codex: PreToolUse/pre_tool_use.py is registered only for matcher 'shell'" in r.stdout, r.stdout
            assert "every templated hook is registered" not in r.stdout, (run, r.stdout)
        assert 'matcher = "shell" # deliberately narrow' in cfg.read_text(), "the narrow gate was rewritten"


def test_the_fallback_line_scan_cannot_widen_a_matcher():
    """The line scan (hosts without tomllib) reads inline comments and escapes, and a matcher line it
    cannot decode is UNPARSED -- which covers nothing, never all tools."""
    with tempfile.TemporaryDirectory() as d:
        p = Path(d) / "config.toml"
        body = ('[[hooks.PreToolUse]]\n{m}\n\n[[hooks.PreToolUse.hooks]]\ntype = "command"\n'
                'command = "python3 /x/pre_tool_use.py" # the gate\n')
        old = RM.FORCE_LINE_SCAN
        RM.FORCE_LINE_SCAN = True
        try:
            cases = {
                'matcher = "shell" # narrow': "shell",
                "matcher = 'Read'   # literal string": "Read",
                'matcher = "sh\\"ell"': 'sh"ell',
                'matcher = ".*"': ".*",
            }
            for line, want in cases.items():
                p.write_text(body.format(m=line))
                got = RM.registered_toml(str(p))
                assert got == {"PreToolUse": {"pre_tool_use.py": [want]}}, (line, got)
            p.write_text(body.format(m="matcher = shell"))               # not a TOML string: undecodable
            try:
                RM.registered_toml(str(p))
                raise AssertionError("an undecodable matcher was read instead of refused")
            except RM.TomlUnsupported:
                pass
            assert not RM.covers(RM.UNPARSED, "*") and not RM.covers(RM.UNPARSED, "Read")
        finally:
            RM.FORCE_LINE_SCAN = old
        # the structural reader agrees on every decodable case
        for line, want in cases.items():
            p.write_text(body.format(m=line))
            assert RM.registered_toml(str(p)) == {"PreToolUse": {"pre_tool_use.py": [want]}}, (line, "structural")


def test_quoted_keys_are_read_through_the_fallback_path():
    """#1142 third review: `"matcher" = "shell"` is valid TOML; the fallback recorded [None] (all tools)
    and certified the narrow gate. Through the COMPOSED registration path with the fallback forced
    (--toml-line-scan), both quoted-key spellings and a quoted header segment are NARROW on every run,
    and the structural reader agrees."""
    variants = {
        "double-quoted key": ('[[hooks.PreToolUse]]\nmatcher = ".*"', '[[hooks.PreToolUse]]\n"matcher" = "shell"'),
        "literal-quoted key": ('[[hooks.PreToolUse]]\nmatcher = ".*"', "[[hooks.PreToolUse]]\n'matcher' = 'shell'"),
        "quoted header": ('[[hooks.PreToolUse]]\nmatcher = ".*"', '[[hooks."PreToolUse"]]\nmatcher = "shell"'),
    }
    for name, (a, b) in variants.items():
        for scan in (["--toml-line-scan"], []):
            with tempfile.TemporaryDirectory() as d:
                tmp = Path(d)
                plugins = _plugins(tmp)
                cfg = tmp / ".codex" / "config.toml"
                cfg.parent.mkdir()
                text = CODEX_TOML.replace(a, b)
                if name == "quoted header":
                    text = text.replace("[[hooks.PreToolUse.hooks]]", '[[hooks."PreToolUse".hooks]]', 1)
                assert text != CODEX_TOML, name
                cfg.write_text(text)
                _install(tmp, "codex", "witness.py")
                for run in (1, 2):
                    r = _run(tmp, plugins, "--member", "codex", *scan)
                    assert r.returncode == 8, (name, scan, run, r.returncode, r.stdout)
                    assert "is registered only for matcher 'shell'" in r.stdout, (name, scan, r.stdout)
                    assert "every templated hook is registered" not in r.stdout, (name, scan, r.stdout)


def test_the_fallback_refuses_toml_it_cannot_verify():
    """Anything outside the fallback's grammar that could bear on hooks is REFUSED (rc 7), never read as
    absence -- absence is all-tools. The config is left untouched and nothing is certified."""
    entry = '[[hooks.PreToolUse.hooks]]\ntype          = "command"'
    forms = {
        "inline array of hook entries": CODEX_TOML.replace(
            '[[hooks.PreToolUse]]\nmatcher = ".*"\n',
            '[[hooks.PreToolUse]]\nmatcher = "shell"\nhooks = [ { type = "command", command = "python3 /x/pre_tool_use.py" } ]\n'),
        "dotted key in a hooks table": CODEX_TOML.replace('matcher = ".*"', 'matcher.x = "shell"', 1),
        "multi-line string anywhere": CODEX_TOML + '\n[notes]\ntext = """\n[[hooks.PreToolUse]]\nmatcher = "*"\n"""\n',
        "a [hooks] table": CODEX_TOML + '\n[hooks]\nPreToolUse = []\n',
    }
    for name, text in forms.items():
        with tempfile.TemporaryDirectory() as d:
            tmp = Path(d)
            plugins = _plugins(tmp)
            cfg = tmp / ".codex" / "config.toml"
            cfg.parent.mkdir()
            cfg.write_text(text)
            _install(tmp, "codex", "witness.py")
            r = _run(tmp, plugins, "--member", "codex", "--toml-line-scan")
            assert r.returncode == 7 and "REFUSED codex" in r.stdout, (name, r.returncode, r.stdout)
            assert "every templated hook is registered" not in r.stdout and "REGISTERED" not in r.stdout, (name, r.stdout)
            assert cfg.read_text() == text, name


def test_the_left_behind_repair_also_works_through_the_fallback():
    """registered_targets() reads targets with the scan when there is no tomllib, so a host left
    registered without its files is PENDING (not ok) through the fallback too."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        cfg = tmp / ".codex" / "config.toml"
        cfg.parent.mkdir()
        cfg.write_text("")
        rows = _plan_rows(tmp, plugins, "codex")
        _install(tmp, "codex", *[b for b, _ in rows])
        assert _run(tmp, plugins, "--member", "codex", "--toml-line-scan").returncode == 0
        shutil.rmtree(tmp / ".codex" / "hooks")
        r = _run(tmp, plugins, "--member", "codex", "--toml-line-scan")
        assert r.returncode == 9 and r.stdout.count("is registered but") == len(rows), r.stdout


def test_a_narrow_kimi_flat_matcher_is_narrow_in_both_readers():
    """#1149's flat reader kept no matchers, so a kimi `[[hooks]]` gate with `matcher = "Shell"` read as
    all-tools -- the same false completeness as #1142's reviews. Flat tables carry their matcher now,
    in the structural reader and in the fallback, quoted key or not. (A FOREIGN line, here: since the
    reconcile an owned narrow line is rewritten -- the second half of this test.)"""
    for spelling in ('matcher = "Shell"', '"matcher" = "Shell" # narrow'):
        for scan in (["--toml-line-scan"], []):
            with tempfile.TemporaryDirectory() as d:
                tmp = Path(d)
                plugins = _plugins(tmp, ("kimi",))
                cfg = tmp / ".kimi-code" / "config.toml"
                cfg.parent.mkdir()
                base = KIMI_TOML.replace("/HOME", str(tmp))
                foreign = base.replace(f"python3 {tmp}/.kimi-code/hooks/pre_tool_use.py",
                                       "python3 /opt/elsewhere/pre_tool_use.py").replace(
                    'event = "PreToolUse"', 'event = "PreToolUse"\n' + spelling)
                cfg.write_text(foreign)
                _install(tmp, "kimi", "observe.sh", "hydrate.sh", "witness.py", "pre_tool_use.py", *_MESH_FILES)
                r = _run(tmp, plugins, "--member", "kimi", *scan)
                assert r.returncode == 8, (spelling, scan, r.returncode, r.stdout)
                assert "PreToolUse/pre_tool_use.py is registered only for matcher 'Shell'" in r.stdout, (spelling, scan, r.stdout)
                assert spelling in cfg.read_text(), "a foreign narrow line was rewritten"
                # owned: the narrow matcher on hestia's own line is removed (kimi's all-tools spelling)
                owned = base.replace('event = "PreToolUse"', 'event = "PreToolUse"\n' + spelling)
                cfg.write_text(owned)
                r = _run(tmp, plugins, "--member", "kimi", *scan)
                assert r.returncode == 0, (spelling, scan, r.returncode, r.stdout)
                assert "REWROTE kimi: PreToolUse/pre_tool_use.py:" in r.stdout and "matcher 'Shell' -> (none)" in r.stdout, r.stdout
                assert "Shell" not in cfg.read_text(), cfg.read_text()


def test_escaped_toml_spellings_are_decoded_or_refused():
    r"""#1142 fourth review: `"\U0000006datcher" = "shell"` is valid TOML for `matcher`. The fallback decoded
    basic strings with JSON (no \U escape), got the raw spelling back, and certified the narrow gate on the
    second run. Every escaped spelling of the key or of a header segment must come out NARROW (rc 8) on every
    run, through the composed path with the fallback forced AND with tomllib, and an escape TOML does not
    define must be REFUSED (rc 7) by both readers -- never a false `ok`."""
    narrow = {
        "U escape in key": ('[[hooks.PreToolUse]]\nmatcher = ".*"', '[[hooks.PreToolUse]]\n"\\U0000006datcher" = "shell"', None),
        "u escape in key": ('[[hooks.PreToolUse]]\nmatcher = ".*"', '[[hooks.PreToolUse]]\n"\\u006datcher" = "shell"', None),
        "escape in value": ('[[hooks.PreToolUse]]\nmatcher = ".*"', '[[hooks.PreToolUse]]\nmatcher = "s\\u0068ell"', None),
        "escaped header segment": ('[[hooks.PreToolUse]]\nmatcher = ".*"', '[[hooks."\\u0050reToolUse"]]\nmatcher = "shell"',
                                   ("[[hooks.PreToolUse.hooks]]", '[[hooks."\\U00000050reToolUse".hooks]]')),
    }
    for name, (a, b, extra) in narrow.items():
        for scan in (["--toml-line-scan"], []):
            with tempfile.TemporaryDirectory() as d:
                tmp = Path(d)
                plugins = _plugins(tmp)
                cfg = tmp / ".codex" / "config.toml"
                cfg.parent.mkdir()
                text = CODEX_TOML.replace(a, b, 1)
                if extra:
                    text = text.replace(extra[0], extra[1], 1)
                assert text != CODEX_TOML, name
                cfg.write_text(text)
                _install(tmp, "codex", "witness.py")
                for run in (1, 2):
                    r = _run(tmp, plugins, "--member", "codex", *scan)
                    assert r.returncode == 8, (name, scan, run, r.returncode, r.stdout)
                    assert "is registered only for matcher 'shell'" in r.stdout, (name, scan, run, r.stdout)
                    assert "every templated hook is registered" not in r.stdout, (name, scan, run, r.stdout)
    refused = {
        "x escape (not TOML)": '"\\x6datcher" = "shell"',
        "surrogate code point": '"\\uD800atcher" = "shell"',
        "truncated u escape": '"\\u6d" = "shell"',
    }
    for name, line in refused.items():
        for scan in (["--toml-line-scan"], []):
            with tempfile.TemporaryDirectory() as d:
                tmp = Path(d)
                plugins = _plugins(tmp)
                cfg = tmp / ".codex" / "config.toml"
                cfg.parent.mkdir()
                text = CODEX_TOML.replace('[[hooks.PreToolUse]]\nmatcher = ".*"', '[[hooks.PreToolUse]]\n' + line, 1)
                cfg.write_text(text)
                _install(tmp, "codex", "witness.py")
                r = _run(tmp, plugins, "--member", "codex", *scan)
                assert r.returncode == 7 and "REFUSED codex" in r.stdout, (name, scan, r.returncode, r.stdout)
                assert "every templated hook is registered" not in r.stdout and "REGISTERED" not in r.stdout, (name, scan, r.stdout)
                assert cfg.read_text() == text, (name, scan)


def test_the_strict_decoder_agrees_with_tomllib():
    """Every basic-string body TOML defines decodes as tomllib decodes it; every other one is refused."""
    import tomllib
    for body in (r"\U0000006datcher", r"\u006datcher", r"sh\"ell", r"a\tb\n", "plain", r"\\back", r"\u00e9"):
        want = next(iter(tomllib.loads('"' + body + '" = 1')))
        assert RM._toml_basic(body) == want, (body, RM._toml_basic(body), want)
    for bad in (r"\x6d", r"\U0000d800", r"\U00110000", r"\u12", "ctl\x01", "x\\"):
        try:
            RM._toml_basic(bad)
            raise AssertionError(f"not refused: {bad!r}")
        except RM.TomlUnsupported:
            pass


def test_mixed_installed_and_missing_targets_exit_pending():
    """#1142 re-review P2: with only witness.py installed, the registrar registered it, printed PENDING
    for the other two, and exited 0. The additions are reported AND the run exits 9."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        _install(tmp, "claude-code", "witness.py")
        r = _run(tmp, plugins, "--member", "claude-code")
        assert r.returncode == 9, (r.returncode, r.stdout)
        assert "REGISTERED claude-code: PostToolUse/witness.py" in r.stdout, r.stdout
        # gate, law_inject, reader x3, and (#1373) the member-mesh pair: 7
        assert r.stdout.count("PENDING claude-code") == 7, r.stdout
        assert "every templated hook is registered" not in r.stdout
        data = json.loads((tmp / ".claude" / "settings.json").read_text())
        assert list(data["hooks"]) == ["PostToolUse", "PostToolUseFailure"], data


def _plan_rows(tmp: Path, plugins: Path, member: str) -> list[tuple[str, str]]:
    r = _run(tmp, plugins, "--member", member, "--plan")
    assert r.returncode == 0, r.stdout + r.stderr
    return [tuple(ln.split("\t")[1:]) for ln in r.stdout.splitlines() if ln.startswith(member + "\t")]


def test_the_hooks_dir_it_registers_into_is_made():
    """HUB, 2026-09-28 (#1153, hub-claude): ~/.codex existed, ~/.codex/hooks never had. The registrar
    registered every hook there and install-members.sh died -- "registered at ... but ... does not exist" --
    which stopped the WHOLE members' install. Under plan -> install -> register the registrar alone
    registers NOTHING that is not on disk; the plan names every target; once the installer has put them
    there, all register and every path the installer reads resolves to a file."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        cfg = tmp / ".codex" / "config.toml"
        cfg.parent.mkdir()
        before = '[projects."/w"]\ntrust_level = "trusted"\n'
        cfg.write_text(before)
        hooks = tmp / ".codex" / "hooks"
        r = _run(tmp, plugins, "--member", "codex")
        assert r.returncode == 9 and "REGISTERED codex: " not in r.stdout.replace("REGISTERED codex: ensure", ""), r.stdout
        assert not _installer_reader(cfg), "registered hooks that are not installed: " + cfg.read_text()
        rows = _plan_rows(tmp, plugins, "codex")
        assert rows and all(tg == str(hooks / b) for b, tg in rows), rows
        _install(tmp, "codex", *[b for b, _ in rows])            # what install-members.sh does next
        r = _run(tmp, plugins, "--member", "codex")
        assert r.returncode == 0, r.stdout + r.stderr
        assert hooks.is_dir()
        for b in _installer_reader(cfg):
            assert (hooks / b).is_file(), b


def test_a_host_already_left_registered_without_the_dir_repairs():
    """The state #1153's bug left behind: registrations present, hooks dir gone. That is not `ok` -- a
    registration is only as good as the file it names -- so it is PENDING (rc 9) with the config left
    byte-identical, the plan lists every missing target (the installer's repair rows), and once they are
    installed the run is the plain `ok` again."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        cfg = tmp / ".codex" / "config.toml"
        cfg.parent.mkdir()
        cfg.write_text("")
        rows = _plan_rows(tmp, plugins, "codex")
        _install(tmp, "codex", *[b for b, _ in rows])
        assert _run(tmp, plugins, "--member", "codex").returncode == 0
        registered = cfg.read_text()
        shutil.rmtree(tmp / ".codex" / "hooks")
        r = _run(tmp, plugins, "--member", "codex")
        assert r.returncode == 9, (r.returncode, r.stdout)
        assert r.stdout.count("is registered but") == len(rows), r.stdout
        assert "every templated hook is registered" not in r.stdout, r.stdout
        assert cfg.read_text() == registered, "a repair rewrote the registration"
        assert sorted(_plan_rows(tmp, plugins, "codex")) == sorted(rows), "the plan did not list the repair"
        _install(tmp, "codex", *[b for b, _ in rows])
        again = _run(tmp, plugins, "--member", "codex")
        assert again.returncode == 0 and "ok    codex" in again.stdout, again.stdout
        assert cfg.read_text() == registered


def test_install_publishes_hestia_home_as_an_exact_path():
    """#1186 (dp 2026-09-30): "that has to be part of the install globally" and "it has to be an exact
    path for the machine, hestia won't recognise $HOME". The shared witness records nothing unless
    HESTIA_HOME is in the SEAT's environment, and nothing set it: kimi and codex witnessed nothing all day.
    The installer now writes the RESOLVED absolute path to environment.d and to a marked block in
    ~/.profile (and ~/.bashrc when present), idempotently; a changed path updates the block in place."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        root, home, env = _e2e_root(tmp)
        (home / ".bashrc").write_text("# user bashrc\nalias ll='ls -l'\n")
        want = str(Path(env["HESTIA_HOME"]).resolve())

        def run():
            p = subprocess.run(["bash", str(root / "deploy" / "install-members.sh")], capture_output=True,
                               text=True, env=env)
            assert p.returncode == 0, (p.stdout + p.stderr)[-3000:]
            return p.stdout + p.stderr

        run()
        envd = home / ".config" / "environment.d" / "50-hestia.conf"
        assert envd.read_text() == f"HESTIA_HOME={want}\n", envd.read_text()
        for f in (home / ".profile", home / ".bashrc"):
            text = f.read_text()
            assert f'export HESTIA_HOME="{want}"' in text, (f, text)
            assert "$HOME" not in text.split(">>> hestia")[-1] and "~/" not in text.split(">>> hestia")[-1], text
        assert "alias ll='ls -l'" in (home / ".bashrc").read_text(), "the user's own bashrc lines were lost"
        before = {f: f.read_text() for f in (home / ".profile", home / ".bashrc", envd)}
        run()                                                    # idempotent: nothing changes
        for f, b in before.items():
            assert f.read_text() == b, f"a second install changed {f}"
            assert f.read_text().count(">>> hestia") <= 1, f
        # a moved home updates the block in place (still exactly one block, the new exact path)
        moved = tmp / "hestia-home-2"
        moved.mkdir()
        env2 = dict(env, HESTIA_HOME=str(moved))
        p = subprocess.run(["bash", str(root / "deploy" / "install-members.sh")], capture_output=True,
                           text=True, env=env2)
        assert p.returncode == 0, (p.stdout + p.stderr)[-3000:]
        prof = (home / ".profile").read_text()
        assert prof.count(">>> hestia") == 1 and f'export HESTIA_HOME="{moved.resolve()}"' in prof, prof
        assert envd.read_text() == f"HESTIA_HOME={moved.resolve()}\n"


def test_install_without_a_bashrc_does_not_create_one():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        root, home, env = _e2e_root(tmp)
        p = subprocess.run(["bash", str(root / "deploy" / "install-members.sh")], capture_output=True,
                           text=True, env=env)
        assert p.returncode == 0, (p.stdout + p.stderr)[-3000:]
        assert not (home / ".bashrc").exists(), "the installer created a .bashrc the user never had"
        assert (home / ".profile").exists()


def _stub_bin(tmp: Path, os_name: str) -> tuple[Path, Path]:
    """A PATH dir whose `uname` reports `os_name` and whose `launchctl` / `systemctl` RECORD their argv, so a test
    can prove the live-session publication runs without ever touching a real session manager."""
    stub = tmp / "stub-bin"
    stub.mkdir()
    rec = tmp / "manager-calls.txt"
    real_uname = shutil.which("uname") or "/usr/bin/uname"
    (stub / "uname").write_text(
        f'#!/bin/sh\nif [ "$1" = "-s" ]; then echo {os_name}; else exec {real_uname} "$@"; fi\n')
    for tool in ("launchctl", "systemctl"):
        (stub / tool).write_text(f'#!/bin/sh\necho "{tool} $*" >> "{rec}"\n')
    for f in stub.iterdir():
        f.chmod(0o755)
    return stub, rec


def test_install_publishes_to_the_live_session_on_darwin_and_linux():
    """#1188 review (HOLD): the account-home lookup used `getent`, absent on macOS, so `launchctl setenv` could never
    run on the platform it exists for. With a portable lookup, and the real-home condition made true through the
    test-only seam, each OS's live-session call must be INVOKED with the exact path, against stubs, never a real
    manager."""
    for os_name, want in (("Darwin", "launchctl setenv HESTIA_HOME "), ("Linux", "systemctl --user set-environment HESTIA_HOME=")):
        with tempfile.TemporaryDirectory() as d:
            tmp = Path(d)
            root, home, env = _e2e_root(tmp)
            stub, rec = _stub_bin(tmp, os_name)
            env = dict(env, PATH=f"{stub}:{env.get('PATH', '')}", _HESTIA_TEST_ACCOUNT_HOME=str(home))
            p = subprocess.run(["bash", str(root / "deploy" / "install-members.sh")], capture_output=True,
                               text=True, env=env)
            assert p.returncode == 0, (os_name, (p.stdout + p.stderr)[-3000:])
            calls = rec.read_text() if rec.exists() else ""
            exact = str(Path(env["HESTIA_HOME"]).resolve())
            assert f"{want}{exact}" in calls, (os_name, calls)


def test_install_without_the_seam_never_touches_a_session_manager():
    """The safety invariant: an isolated-HOME run (HOME is not the account's real home) must not call
    launchctl or systemctl at all, even when they are on PATH."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        root, home, env = _e2e_root(tmp)
        stub, rec = _stub_bin(tmp, "Darwin")
        env = dict(env, PATH=f"{stub}:{env.get('PATH', '')}")
        env.pop("_HESTIA_TEST_ACCOUNT_HOME", None)
        p = subprocess.run(["bash", str(root / "deploy" / "install-members.sh")], capture_output=True,
                           text=True, env=env)
        assert p.returncode == 0, (p.stdout + p.stderr)[-3000:]
        assert not rec.exists(), f"a session manager was called from an isolated HOME: {rec.read_text()}"


def test_install_refuses_a_home_path_with_shell_special_characters():
    """#1188 review: the path is written into a sourced ~/.profile and into environment.d; a `$` would be
    re-expanded when sourced. Refused explicitly, and nothing is written."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        root, home, env = _e2e_root(tmp)
        odd = tmp / "hestia$HOME"
        odd.mkdir()
        env = dict(env, HESTIA_HOME=str(odd))
        p = subprocess.run(["bash", str(root / "deploy" / "install-members.sh")], capture_output=True,
                           text=True, env=env)
        out = p.stdout + p.stderr
        assert p.returncode != 0 and "will not write" in out, out[-2000:]
        assert not (home / ".profile").exists() or ">>> hestia" not in (home / ".profile").read_text()


def test_covers():
    assert RM.covers("*", "*") and RM.covers(None, ".*") and RM.covers(".*", "*") and RM.covers("", None)
    assert not RM.covers("Read", "*") and not RM.covers("shell", ".*")
    assert RM.covers("Read", "Read") and RM.covers("*", "Read") and not RM.covers("Write", "Read")


_SESSION_KEYS = ("CLAUDECODE", "HESTIA_ROLE", "DRY_RUN", "HESTIA_WORKSPACE", "HESTIA_SKIP_REGISTER")


def _e2e_root(tmp: Path):
    """A throwaway repo root with the REAL installer, registrar, shared engine, claude-code plugin and
    member-mesh runtime (claude-code's expects.json declares mesh_member since #1373), and a
    throwaway HOME holding only ~/.claude/ -- the reviewer's case."""
    root = tmp / "repo"
    (root / "deploy").mkdir(parents=True)
    for f in ("install-members.sh", "register-members.py"):
        shutil.copy(INSTALL_MEMBERS if f == "install-members.sh" else REPO / "deploy" / f, root / "deploy" / f)
    (root / "tools").mkdir()
    shutil.copy(REPO / "tools" / "registration_resolver.py", root / "tools" / "registration_resolver.py")
    shutil.copytree(REPO / "plugins" / "_shared", root / "plugins" / "_shared")
    shutil.copytree(REPO / "plugins" / "member-mesh", root / "plugins" / "member-mesh",
                    ignore=shutil.ignore_patterns("__pycache__", "tests"))
    shutil.copytree(REPO / "plugins" / "claude-code", root / "plugins" / "claude-code",
                    ignore=shutil.ignore_patterns("__pycache__", "test_*.py"))
    tpl = root / "plugins" / "claude-code" / "hooks" / "hooks.json"
    tpl.write_text(_shipped_template("claude-code", tpl.read_text()))
    home = tmp / "home"
    (home / ".claude").mkdir(parents=True)
    env = {k: v for k, v in os.environ.items() if k not in _SESSION_KEYS}
    env["HOME"] = str(home)
    env["HESTIA_HOME"] = str(tmp / "hestia-home")
    return root, home, env


def test_install_members_end_to_end_in_an_isolated_home():
    """#1142 review: 'add an end-to-end isolated-home install test.' HOME holds only ~/.claude/. The
    installer must plan, create ~/.claude/hooks/hestia, install the three files, and only then register
    them -- every registered target on disk with the plugin's bytes -- and a second run changes nothing."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        root, home, env = _e2e_root(tmp)
        p = subprocess.run(["bash", str(root / "deploy" / "install-members.sh")], capture_output=True, text=True, env=env)
        out = p.stdout + p.stderr
        assert p.returncode == 0, out[-3000:]
        assert "FATAL" not in out, out[-3000:]
        dest = home / ".claude" / "hooks" / "hestia"
        for b in _CC_FILES:
            assert (dest / b).read_bytes() == (REPO / "plugins" / "claude-code" / "hooks" / b).read_bytes(), b
        # #1373: the member-mesh runtime (RUNTIME_MANIFEST.txt: the pair and the CLI both of them run as
        # $(dirname $0)/hestia-mesh.py), in the directory session-mesh-inbox.sh runs from -- with the plugin's bytes
        mesh_src = REPO / "plugins" / "member-mesh"
        for b in _MESH_FILES + ("hestia-mesh.py",):
            assert (dest / b).read_bytes() == (mesh_src / b).read_bytes(), b
        for b in _MESH_FILES + ("hestia-mesh.py",):
            assert f"wrote {b} (member mesh) -> {dest}" in out, out[-3000:]
        data = json.loads((home / ".claude" / "settings.json").read_text())
        targets = [RM.target_path(h["command"]) for gs in data["hooks"].values() for g in gs for h in g["hooks"]]
        assert sorted(os.path.basename(x) for x in targets) == sorted(
            ["law_inject.py", "pre_tool_use.py"] + ["witness.py"] * 2
            + ["disposition_deliver.py"] * 3 + list(_MESH_FILES)), targets
        assert all(os.path.isfile(x) for x in targets), "a registration points at a file that is not on disk"
        assert "hestia-mesh.py" not in {os.path.basename(x) for x in targets}, "the mesh CLI is installed, never registered"
        mesh_cmds = sorted(h["command"] for gs in data["hooks"].values() for g in gs for h in g["hooks"]
                           if h["command"].endswith(_MESH_FILES))
        assert mesh_cmds == sorted(_mesh_cmd("claude-code", dest, b) for b in _MESH_FILES), mesh_cmds
        assert "@HESTIA" not in (home / ".claude" / "settings.json").read_text()
        # the authority manifest records every file where it actually went, the mesh runtime included
        auth = json.loads((Path(env["HESTIA_HOME"]) / "current-build.json").read_text())
        files = {f["file"]: f for m in auth["members"] if m["member"] == "claude-code" for f in m["files"]}
        for b in _MESH_FILES + ("hestia-mesh.py",):
            assert b in files, (b, sorted(files))
            assert files[b]["path"] == str(dest / b), files[b]
            assert files[b]["sha256"] == hashlib.sha256((mesh_src / b).read_bytes()).hexdigest(), files[b]
        assert data["hooks"]["PreToolUse"][0]["matcher"] == "*"
        assert out.index("PLAN") < out.index("wrote pre_tool_use.py") < out.index("REGISTERED claude-code"), "not plan -> install -> register"
        p2 = subprocess.run(["bash", str(root / "deploy" / "install-members.sh")], capture_output=True, text=True, env=env)
        out2 = p2.stdout + p2.stderr
        assert p2.returncode == 0 and "ok    claude-code — every templated hook is registered" in out2, out2[-2000:]
        assert json.loads((home / ".claude" / "settings.json").read_text()) == data


def test_mesh_runtime_loss_refuses_a_local_tuning_and_upgrades_a_banner_only_copy():
    """#1374 (kimi's v2 review): the LOSS rule is install.sh's. An installed session-mesh-inbox.sh that
    assigns a HESTIA_* its pinned line does not (an operator's HESTIA_MESH_RESEND_WINDOW=600) is NOT
    overwritten, named, and the member is skipped -- even though hestia-mesh.py's source text names the
    same variable. An older copy whose only HESTIA_*= is the banner's HESTIA_MESH_PLUGIN is upgraded, and
    a drifted hestia-mesh.py (docstrings full of HESTIA_*= text) never blocks an upgrade."""
    mesh_src = REPO / "plugins" / "member-mesh"
    inbox = (mesh_src / "session-mesh-inbox.sh").read_text()
    for label, installed, refused in (
            ("local tuning", inbox.replace("\n", "\nexport HESTIA_MESH_RESEND_WINDOW=600\n", 1), True),
            ("banner-only older copy", inbox + "\n# an older revision\n", False)):
        with tempfile.TemporaryDirectory() as d:
            tmp = Path(d)
            root, home, env = _e2e_root(tmp)
            dest = home / ".claude" / "hooks" / "hestia"
            dest.mkdir(parents=True)
            (dest / "session-mesh-inbox.sh").write_text(installed)
            (dest / "hestia-mesh.py").write_text((mesh_src / "hestia-mesh.py").read_text() + "\nHESTIA_LOCAL = 1\n")
            p = subprocess.run(["bash", str(root / "deploy" / "install-members.sh")], capture_output=True, text=True, env=env)
            out = p.stdout + p.stderr
            assert "FATAL" not in out, (label, out[-3000:])
            if refused:
                assert "skip  member mesh — the installed" in out and "HESTIA_MESH_RESEND_WINDOW" in out, (label, out[-3000:])
                assert (dest / "session-mesh-inbox.sh").read_text() == installed, label
                assert not (dest / "prompt-disposition-watch.sh").exists(), label
            else:
                for b in _MESH_FILES + ("hestia-mesh.py",):
                    assert (dest / b).read_bytes() == (mesh_src / b).read_bytes(), (label, b)
                assert (dest / "session-mesh-inbox.sh.pre-install.bak").read_text() == installed, label


def test_mesh_runtime_refuses_unsafe_names_and_symlinks_before_any_write():
    """#1374 (Nova): the mesh runtime refuses, BEFORE writing anything into the member's hooks dir, a manifest
    name that is not a bare filename (`..` traversal, an absolute path, a dotfile), a source that is a symlink,
    and a plugins/member-mesh that resolves outside the checkout -- at the preflight, so not even the member's
    own hooks are written (no partial install). A target that is a symlink is skipped and
    named (a host-side anomaly must not kill the member's whole install), and the symlink is left as it was."""
    def run(mutate):
        d = tempfile.mkdtemp()
        tmp = Path(d)
        root, home, env = _e2e_root(tmp)
        dest = home / ".claude" / "hooks" / "hestia"
        mutate(root, dest, tmp)
        p = subprocess.run(["bash", str(root / "deploy" / "install-members.sh")], capture_output=True, text=True, env=env)
        return p, p.stdout + p.stderr, dest

    def manifest(names):
        def m(root, dest, tmp):
            (root / "plugins" / "member-mesh" / "RUNTIME_MANIFEST.txt").write_text("\n".join(names) + "\n")
        return m

    for bad in ("../claude-code/hooks/witness.py", "/etc/passwd", ".hidden", "sub/x.sh"):
        p, out, dest = run(manifest(["session-mesh-inbox.sh", bad]))
        assert p.returncode != 0 and "is not a bare filename" in out, (bad, out[-2000:])
        assert not dest.exists() or not any(dest.iterdir()), (bad, sorted(os.listdir(dest)))  # nothing at all, not a partial install

    def src_link(root, dest, tmp):
        f = root / "plugins" / "member-mesh" / "hestia-mesh.py"
        (tmp / "elsewhere.py").write_bytes(f.read_bytes())
        f.unlink()
        f.symlink_to(tmp / "elsewhere.py")
    p, out, dest = run(src_link)
    assert p.returncode != 0 and "is a symlink" in out, out[-2000:]
    assert not dest.exists() or not any(dest.iterdir()), sorted(os.listdir(dest))

    def dir_escape(root, dest, tmp):
        mm = root / "plugins" / "member-mesh"
        shutil.move(str(mm), str(tmp / "outside-mesh"))
        mm.symlink_to(tmp / "outside-mesh")
    p, out, dest = run(dir_escape)
    assert p.returncode != 0 and "outside this checkout's plugins/" in out, out[-2000:]
    assert not dest.exists() or not any(dest.iterdir()), sorted(os.listdir(dest))

    def tgt_link(root, dest, tmp):
        dest.mkdir(parents=True)
        (tmp / "victim").write_text("operator's file\n")
        (dest / "hestia-mesh.py").symlink_to(tmp / "victim")
    p, out, dest = run(tgt_link)
    assert "FATAL" not in out, out[-2000:]
    assert "skip  member mesh — " in out and "hestia-mesh.py is a symlink" in out, out[-2000:]
    assert (dest / "hestia-mesh.py").is_symlink() and (dest / "hestia-mesh.py").read_text() == "operator's file\n"


def test_mesh_runtime_refuses_ambiguous_duplicate_hook_targets():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        root, home, env = _e2e_root(tmp)
        dest = home / ".claude" / "hooks" / "hestia"
        elsewhere = tmp / "elsewhere"
        dest.mkdir(parents=True)
        elsewhere.mkdir()
        settings = {"hooks": {"SessionStart": [{"hooks": [
            {"type": "command", "command": _mesh_cmd("claude-code", dest, "session-mesh-inbox.sh")},
            {"type": "command", "command": _mesh_cmd("claude-code", elsewhere, "session-mesh-inbox.sh")},
        ]}]}}
        (home / ".claude" / "settings.json").write_text(json.dumps(settings))
        p = subprocess.run(["bash", str(root / "deploy" / "install-members.sh")],
                           capture_output=True, text=True, env=env)
        out = p.stdout + p.stderr
        assert p.returncode == 0, out[-3000:]
        assert "skip  member mesh — multiple registered targets for session-mesh-inbox.sh" in out, out[-3000:]
        for directory in (dest, elsewhere):
            for base in _MESH_FILES + ("hestia-mesh.py",):
                assert not (directory / base).exists(), f"ambiguous mesh target installed {directory / base}"
        auth = json.loads((Path(env["HESTIA_HOME"]) / "current-build.json").read_text())
        files = [f["file"] for m in auth["members"] if m["member"] == "claude-code" for f in m["files"]]
        assert not set(files) & set(_MESH_FILES + ("hestia-mesh.py",)), files


def test_install_members_reports_a_foreign_narrow_gate_and_widens_an_owned_one():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        root, home, env = _e2e_root(tmp)
        dest = home / ".claude" / "hooks" / "hestia"
        dest.mkdir(parents=True)
        elsewhere = tmp / "elsewhere"
        elsewhere.mkdir()
        narrow = {"hooks": {"PreToolUse": [{"matcher": "Read", "hooks": [
            {"type": "command", "command": f"python3 {elsewhere}/pre_tool_use.py", "timeout": 10}]}]}}
        (home / ".claude" / "settings.json").write_text(json.dumps(narrow, indent=2))
        p = subprocess.run(["bash", str(root / "deploy" / "install-members.sh")], capture_output=True, text=True, env=env)
        out = p.stdout + p.stderr
        assert "NARROW claude-code: PreToolUse/pre_tool_use.py" in out and "narrower than its template" in out, out[-3000:]
        assert "every templated hook is registered" not in out
        got = json.loads((home / ".claude" / "settings.json").read_text())["hooks"]["PreToolUse"]
        assert got[0] == narrow["hooks"]["PreToolUse"][0], got
        assert [h["command"].split("/")[-1] for g in got[1:] for h in g["hooks"]] == ["disposition_deliver.py"], got
        # hestia's own narrow line is the deployer's to rewrite
        owned = {"hooks": {"PreToolUse": [{"matcher": "Read", "hooks": [
            {"type": "command", "command": f"python3 {dest}/pre_tool_use.py", "timeout": 10}]}]}}
        (home / ".claude" / "settings.json").write_text(json.dumps(owned, indent=2))
        p = subprocess.run(["bash", str(root / "deploy" / "install-members.sh")], capture_output=True, text=True, env=env)
        out = p.stdout + p.stderr
        assert p.returncode == 0 and "REWROTE claude-code: PreToolUse/pre_tool_use.py: matcher 'Read' -> '*'" in out, out[-3000:]
        got = json.loads((home / ".claude" / "settings.json").read_text())["hooks"]["PreToolUse"]
        assert got[0]["matcher"] == "*", got


def test_install_names_the_seat_document_step_and_never_fails_on_it():
    """#1186: the installer runs the seeder's --add-missing after the hooks, so a seat installed after the
    first seed gets its document without the operator knowing the step exists. Without an operator key it
    cannot write; it says so, prints the exact repair command, and the install still succeeds."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        root, home, env = _e2e_root(tmp)
        (root / "tools").mkdir(exist_ok=True)
        shutil.copy(REPO / "tools" / "seed_seat_config.py", root / "tools" / "seed_seat_config.py")
        p = subprocess.run(["bash", str(root / "deploy" / "install-members.sh")], capture_output=True,
                           text=True, env=env)
        out = p.stdout + p.stderr
        assert p.returncode == 0, out[-3000:]
        assert "SEATS (tools/seed_seat_config.py --add-missing)" in out, out[-3000:]
        assert "no operator key at" in out and "--add-missing --apply" in out, out[-3000:]
        assert out.index("REGISTERED claude-code") < out.index("SEATS ("), "seat step must follow the hooks"


# ---- one-gate stage C: the registered timeout is the gate's bound -----------------------------
# Fixture members with NEUTRAL hook names (`gate_hook.py`): the registrar locates hooks by the
# basename its template renders, so nothing here needs a governed filename.

def _neutral_plugins(tmp: Path) -> Path:
    """Three fixture members, one per registration reader/layout, each templating gate_hook.py
    on PreToolUse at a 10 s floor."""
    p = tmp / "plugins"
    shapes = {"jseat": ([".jseat", "settings.json"], "json-hook-commands", None),
              "nseat": ([".nseat", "config.toml"], "toml-hook-commands", None),
              "fseat": ([".fseat", "config.toml"], "toml-hook-commands", "flat")}
    for m, (segs, reader, layout) in shapes.items():
        (p / m / "hooks").mkdir(parents=True)
        reg = {"reader": reader, "path": segs}
        if layout:
            reg["layout"] = layout
        (p / m / "expects.json").write_text(json.dumps({"install": {
            "member": m, "dest": f"~/{segs[0]}/hooks", "registration": reg,
            "files": ["hooks/gate_hook.py"]}}))
        (p / m / "hooks" / "hooks.json").write_text(json.dumps({"hooks": {"PreToolUse": [
            {"matcher": "*", "hooks": [{"type": "command", "timeout": 10,
                                        "command": f"python3 @HESTIA_PLUGIN_ROOT@/{m}/hooks/gate_hook.py"}]}]}}))
        (tmp / segs[0] / "hooks").mkdir(parents=True)
        (tmp / segs[0] / "hooks" / "gate_hook.py").write_text("# fixture\n")
    return p


def _neutral_configs(tmp: Path, timeout: int, stray: str = "") -> None:
    h = lambda seat: f"{tmp}/.{seat}/hooks/gate_hook.py"  # noqa: E731
    (tmp / ".jseat" / "settings.json").write_text(json.dumps({"hooks": {"PreToolUse": [
        {"matcher": "*", "hooks": [{"type": "command", "command": f"{stray}python3 {h('jseat')}",
                                    "timeout": timeout}]}]}}))
    (tmp / ".nseat" / "config.toml").write_text(
        f'model = "x"\n\n[[hooks.PreToolUse]]\nmatcher = "*"\n\n[[hooks.PreToolUse.hooks]]\n'
        f'type = "command"\ncommand = "{stray}python3 {h("nseat")}"\ntimeout = {timeout}\n')
    (tmp / ".fseat" / "config.toml").write_text(
        f'[[hooks]]\nevent = "PreToolUse"\ncommand = "{stray}python3 {h("fseat")}"\ntimeout = {timeout}\n'
        f'\n[[hooks]]\nevent = "SessionStart"\ncommand = "/x/other.sh"\ntimeout = 3\n')


def test_a_short_registered_timeout_is_reconciled_in_every_reader():
    """One-gate stage C: the registered timeout is the gate's bound. Since the reconcile an OWNED
    hook registered below its template's timeout is rewritten to it -- in JSON, nested TOML and flat
    TOML -- and only that hook's value moves: the flat file's other table keeps its 3."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _neutral_plugins(tmp)
        _neutral_configs(tmp, 5)
        r = _run(tmp, plugins)
        assert r.returncode == 0, (r.returncode, r.stdout)
        for seat in ("jseat", "nseat", "fseat"):
            assert f"REWROTE {seat}: PreToolUse/gate_hook.py: timeout 5 -> 10" in r.stdout, r.stdout
        assert "SHORT" not in r.stdout, r.stdout
        j = json.loads((tmp / ".jseat" / "settings.json").read_text())
        assert j["hooks"]["PreToolUse"][0]["hooks"][0]["timeout"] == 10, j
        n = (tmp / ".nseat" / "config.toml").read_text()
        assert "timeout = 10" in n and "timeout = 5" not in n and 'model = "x"' in n, n
        f = (tmp / ".fseat" / "config.toml").read_text()
        assert "timeout = 10" in f and "timeout = 3" in f, f"only the gate's table moves: {f}"
        snap = {s: (tmp / f".{s}" / n_).read_bytes() for s, n_ in
                (("jseat", "settings.json"), ("nseat", "config.toml"), ("fseat", "config.toml"))}
        again = _run(tmp, plugins)
        assert again.returncode == 0 and "REWROTE" not in again.stdout, again.stdout
        for s, n_ in (("jseat", "settings.json"), ("nseat", "config.toml"), ("fseat", "config.toml")):
            assert (tmp / f".{s}" / n_).read_bytes() == snap[s], f"{s}: the second run was not byte-identical"


def test_raise_timeouts_is_an_accepted_no_op_and_the_reconcile_lowers_too():
    """--raise-timeouts is redundant (the reconcile covers it) and stays accepted, so an old caller
    does not break. The template's value is the bound in BOTH directions: a hand-raised 30 is set
    back to 10 -- per-seat tuning belongs in the vault, never on a hook line (dp 2026-10-06)."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _neutral_plugins(tmp)
        _neutral_configs(tmp, 30)
        r = _run(tmp, plugins, "--raise-timeouts")
        assert r.returncode == 0, (r.returncode, r.stdout)
        for seat in ("jseat", "nseat", "fseat"):
            assert f"REWROTE {seat}: PreToolUse/gate_hook.py: timeout 30 -> 10" in r.stdout, r.stdout
        assert "timeout = 10" in (tmp / ".nseat" / "config.toml").read_text()
        _neutral_configs(tmp, 30)
        plain = _run(tmp, plugins)
        assert plain.stdout == r.stdout, "--raise-timeouts changed the outcome"


def test_an_untimed_registration_gains_one_and_an_inert_override_is_removed():
    """An owned line with no timeout gets the template's; an owned line carrying an env override no
    gate reads since stage C (kimi's HESTIA_PRE_TOTAL_BUDGET_MS=14000) is rewritten without it. The
    same override on a FOREIGN line is only named (INERT), never edited."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _neutral_plugins(tmp)
        _neutral_configs(tmp, 10, stray="HESTIA_PRE_TOTAL_BUDGET_MS=14000 ")
        (tmp / ".fseat" / "config.toml").write_text(
            f'[[hooks]]\nevent = "PreToolUse"\ncommand = "python3 {tmp}/.fseat/hooks/gate_hook.py"\n')
        r = _run(tmp, plugins)
        assert r.returncode == 0, (r.returncode, r.stdout)
        assert "REWROTE fseat: PreToolUse/gate_hook.py: timeout (none) -> 10" in r.stdout, r.stdout
        assert "REWROTE jseat: PreToolUse/gate_hook.py: command 'HESTIA_PRE_TOTAL_BUDGET_MS=14000 python3" in r.stdout, r.stdout
        assert "HESTIA_PRE_TOTAL_BUDGET_MS" not in (tmp / ".nseat" / "config.toml").read_text()
        assert 'timeout = 10' in (tmp / ".fseat" / "config.toml").read_text()
        # foreign: the same override, on a line outside the declared dest
        (tmp / ".nseat" / "config.toml").write_text(
            'model = "x"\n\n[[hooks.PreToolUse]]\nmatcher = "*"\n\n[[hooks.PreToolUse.hooks]]\n'
            'type = "command"\ncommand = "HESTIA_PRE_TOTAL_BUDGET_MS=14000 python3 /opt/x/gate_hook.py"\ntimeout = 4\n')
        before = (tmp / ".nseat" / "config.toml").read_text()
        r = _run(tmp, plugins, "--member", "nseat")
        assert "INERT nseat" in r.stdout and "SHORT nseat" in r.stdout and "FOREIGN nseat" in r.stdout, r.stdout
        assert r.returncode == 10, (r.returncode, r.stdout)
        assert (tmp / ".nseat" / "config.toml").read_text() == before


# ---- the reconcile on real-shaped configs, all four harnesses (dp 2026-10-06, #1237 #1242) ----
# Shapes follow the live files measured on CBP / Legion / HUB on 2026-10-05: claude's hand line with
# the `${HESTIA_HOME:-$HOME/.hestia}` form, a codex/kimi/gemini gate line WITHOUT HESTIA_HOME (the
# exact #1237/#1242 failure), kimi's inert 14000 override, short timeouts, a duplicate, and foreign
# hooks of other tools sharing the same events (and, for claude, the same groups).

CLAUDE_REAL = {
    "hooks": {
        "SessionStart": [
            {"hooks": [{"type": "command", "command": "node /w/snarc/dist/hooks/handlers/session-start.js", "timeout": 15}]},
            {"hooks": [{"type": "command", "command": "/HOME/.claude/hooks/hestia/law_inject.py", "timeout": 10}]},
        ],
        "PreToolUse": [{"matcher": "*", "hooks": [
            {"type": "command", "command": 'HESTIA_HOME="${HESTIA_HOME:-$HOME/.hestia}" HESTIA_ROLE="${HESTIA_ROLE:-role:constellation:interactive-dev}" python3 /HOME/.claude/hooks/hestia/pre_tool_use.py', "timeout": 10},
            {"type": "command", "command": "node /w/snarc/dist/hooks/handlers/pre-tool-use.js", "timeout": 15},
        ]}],
        "PostToolUse": [{"matcher": "*", "hooks": [
            {"type": "command", "command": "/w/claude-code/plugins/web4-governance/hooks/post_tool_use.py"},
            {"type": "command", "command": 'HESTIA_HOME="${HESTIA_HOME:-$HOME/.hestia}" python3 /HOME/.claude/hooks/hestia/witness.py', "timeout": 3},
            {"type": "command", "command": "python3 /HOME/.claude/hooks/hestia/witness.py", "timeout": 3},
        ]}],
    },
    "theme": "dark",
}

CODEX_REAL = """model = "gpt-5"
approval_policy = "on-request"

[features]
codex_hooks = true

[projects."/w"]
trust_level = "trusted"

# ---- hestia: the fail-closed scope + egress + society-safety gate ----
[[hooks.PreToolUse]]
matcher = ".*"

[[hooks.PreToolUse.hooks]]
type          = "command"
command       = "HESTIA_WORKSPACE=/w python3 /HOME/.codex/hooks/pre_tool_use.py"
statusMessage = "hestia: scope + safety gate"
timeout       = 5   # hand-tuned

[[hooks.SessionStart]]

[[hooks.SessionStart.hooks]]
type    = "command"
command = "/HOME/.codex/hooks/observe.sh"
timeout = 15

[[hooks.PostToolUse]]
matcher = ".*"

[[hooks.PostToolUse.hooks]]
type    = "command"
command = "/HOME/.codex/hooks/observe.sh"
timeout = 10

# someone else's hook: never hestia's to touch
[[hooks.PostToolUse]]
matcher = "apply_patch"

[[hooks.PostToolUse.hooks]]
type    = "command"
command = "/usr/local/bin/notify-patch.sh --quiet"
timeout = 2

[[hooks.SessionEnd]]

[[hooks.SessionEnd.hooks]]
type    = "command"
command = "/HOME/.codex/hooks/hydrate.sh"
timeout = 20

[[hooks.SessionEnd]]

[[hooks.SessionEnd.hooks]]
type    = "command"
command = "/HOME/.codex/hooks/hydrate.sh"
timeout = 20

[hooks.state]

[hooks.state."/HOME/.codex/config.toml:pre_tool_use:0:0"]
approved = true
"""

CODEX_FOREIGN = """# someone else's hook: never hestia's to touch
[[hooks.PostToolUse]]
matcher = "apply_patch"

[[hooks.PostToolUse.hooks]]
type    = "command"
command = "/usr/local/bin/notify-patch.sh --quiet"
timeout = 2
"""

KIMI_REAL = """default_model = "kimi-k2"

# kimi hooks are flat tables
[[hooks]]
event = "SessionStart"
command = "/HOME/.kimi-code/hooks/observe.sh"
timeout = 15

[[hooks]]
event = "PreToolUse"
command = "HESTIA_PRE_TOTAL_BUDGET_MS=14000 HESTIA_WORKSPACE=/w python3 /HOME/.kimi-code/hooks/pre_tool_use.py"
timeout = 15

[[hooks]]
event = "PostToolUse"
command = "/HOME/.kimi-code/hooks/observe.sh"
timeout = 10

[[hooks]]
event = "PostToolUse"
command = "python3 /HOME/.kimi-code/hooks/witness.py"
timeout = 10

[[hooks]]
event = "Stop"
command = "/opt/tools/notify.sh"
timeout = 3

[[hooks]]
event = "PostToolUseFailure"
command = "/HOME/.kimi-code/hooks/observe.sh"
timeout = 10

[[hooks]]
event = "SessionEnd"
command = "/HOME/.kimi-code/hooks/observe.sh"
timeout = 10

[[hooks]]
event = "SessionEnd"
command = "/HOME/.kimi-code/hooks/hydrate.sh"
timeout = 20
"""

KIMI_FOREIGN = """[[hooks]]
event = "Stop"
command = "/opt/tools/notify.sh"
timeout = 3
"""

GEMINI_REAL = {
    "hooksConfig": {"enabled": True},
    "hooks": {
        "BeforeTool": [
            {"matcher": ".*", "hooks": [{"type": "command", "command": "HESTIA_WORKSPACE=/w python3 /HOME/.gemini/hestia-plugins/gemini/hooks/before_tool.py", "timeout": 5000}]},
            {"matcher": "run_shell_command", "hooks": [{"type": "command", "command": "/opt/gem/shell-audit.sh", "timeout": 1000}]},
        ],
        "SessionStart": [{"hooks": [{"type": "command", "command": "/HOME/.gemini/hestia-plugins/gemini/hooks/observe.sh", "timeout": 15000}]}],
        "AfterTool": [{"matcher": ".*", "hooks": [{"type": "command", "command": "/HOME/.gemini/hestia-plugins/gemini/hooks/observe.sh", "timeout": 10000}]}],
        "SessionEnd": [{"hooks": [{"type": "command", "command": "/HOME/.gemini/hestia-plugins/gemini/hooks/hydrate.sh", "timeout": 20000}]}],
    },
    "security": {"auth": {"selectedType": "oauth-personal"}},
}

_REAL_FILES = {   # every hook the template registers is installed, incl. the #1373 mesh pair (gemini has none)
    "claude-code": ((".claude", "settings.json"), _CC_FILES + _MESH_FILES),
    "codex": ((".codex", "config.toml"), ("pre_tool_use.py", "witness.py", "observe.sh", "hydrate.sh") + _MESH_FILES),
    "kimi": ((".kimi-code", "config.toml"), ("pre_tool_use.py", "witness.py", "observe.sh", "hydrate.sh") + _MESH_FILES),
    "gemini": ((".gemini", "settings.json"), ("before_tool.py", "witness.py", "observe.sh", "hydrate.sh")),
}
_REAL_DEST = {"claude-code": (".claude", "hooks", "hestia"), "codex": (".codex", "hooks"),
              "kimi": (".kimi-code", "hooks"), "gemini": (".gemini", "hestia-plugins", "gemini", "hooks")}


def _real_host(tmp: Path) -> tuple[Path, dict[str, Path]]:
    """All four harnesses on one simulated host, their hook files installed, real-shaped configs."""
    plugins = _plugins(tmp, tuple(_REAL_FILES))
    cfgs = {}
    for m, (segs, files) in _REAL_FILES.items():
        dest = tmp.joinpath(*_REAL_DEST[m])
        dest.mkdir(parents=True, exist_ok=True)
        for f in files:
            (dest / f).write_text(f"# installed {f}\n")
        cfgs[m] = tmp.joinpath(*segs)
    H = str(tmp)
    cfgs["claude-code"].write_text(json.dumps(CLAUDE_REAL, indent=2).replace("/HOME", H) + "\n")
    cfgs["codex"].write_text(CODEX_REAL.replace("/HOME", H))
    cfgs["kimi"].write_text(KIMI_REAL.replace("/HOME", H))
    cfgs["gemini"].write_text(json.dumps(GEMINI_REAL, indent=2).replace("/HOME", H) + "\n")
    return plugins, cfgs


def _template_cmds(plugins: Path, member: str, tmp: Path) -> dict[tuple, str]:
    """{(event, basename): the command the template renders} -- the expectation, by the shared renderer."""
    spec = json.loads((plugins / member / "expects.json").read_text())["install"]
    dest = str(tmp.joinpath(*_REAL_DEST[member]))
    groups = RM.rendered_groups(json.loads((plugins / member / "hooks" / "hooks.json").read_text()), member, dest,
                                {"HESTIA_HOME": _hh(tmp)}, default_role=spec.get("default_role"),
                                source=str(plugins / member))
    assert spec["dest"]
    return {(e, RM.target_basename(h["command"])): h["command"] for e, gs in groups.items() for g in gs for h in g["hooks"]}


def _reg_cmds(cfg: Path, member: str) -> dict[tuple, list]:
    layout = "flat" if member == "kimi" else ("json" if cfg.suffix == ".json" else "toml")
    text = cfg.read_text()
    hooks = (json.loads(text).get("hooks") or {}) if layout == "json" else RM.toml_hooks(text, layout == "flat")
    out: dict[tuple, list] = {}
    for r in RM.index_hooks(hooks, layout == "flat"):
        out.setdefault((r.event, r.base), []).append(r.hook)
    return out


def test_the_reconcile_on_real_shaped_configs_of_all_four_harnesses():
    """The fleet's state after #1231, one host, all four harnesses. One deploy run must leave every
    owned line equal to the rendered template (locator added, inert override gone, short timeout
    raised, duplicate reduced, missing witness added), every foreign hook exactly as it was, every
    rewrite reported old -> new, and a second run byte-identical -- through tomllib and through the
    strict line grammar alike."""
    for scan in ([], ["--toml-line-scan"]):
        with tempfile.TemporaryDirectory() as d:
            tmp = Path(d)
            plugins, cfgs = _real_host(tmp)
            H = str(tmp)
            r = _run(tmp, plugins, *scan)
            assert r.returncode == 0, (scan, r.returncode, r.stdout + r.stderr)
            out = r.stdout
            hh = os.path.realpath(_hh(tmp))
            # every reported rewrite names old -> new
            for ln in out.splitlines():
                if "REWROTE" in ln:
                    assert " -> " in ln, ln
            # today's exact failure, per harness: the gate line lacking HESTIA_HOME is rewritten
            assert (f"REWROTE codex: PreToolUse/pre_tool_use.py: command 'HESTIA_WORKSPACE=/w python3 {H}/.codex/hooks/pre_tool_use.py' "
                    f"-> 'HESTIA_HOME={hh} python3 {H}/.codex/hooks/pre_tool_use.py'; timeout 5 -> 15") in out, out
            assert "REWROTE kimi: PreToolUse/pre_tool_use.py: command 'HESTIA_PRE_TOTAL_BUDGET_MS=14000 HESTIA_WORKSPACE=/w python3" in out, out
            assert "REWROTE gemini: BeforeTool/before_tool.py: command" in out and "timeout 5000 -> 15000" in out, out
            assert "REWROTE claude-code: PreToolUse/pre_tool_use.py: command 'HESTIA_HOME=\"${HESTIA_HOME:-$HOME/.hestia}\"" in out, out
            # duplicates reduced, missing added
            assert "REMOVED claude-code: PostToolUse/witness.py: duplicate owned entry" in out, out
            assert "REMOVED codex: SessionEnd/hydrate.sh: duplicate owned entry" in out, out
            for m, ev in (("codex", "PostToolUse"), ("kimi", "PostToolUseFailure"), ("gemini", "AfterTool")):
                assert f"REGISTERED {m}: {ev}/witness.py" in out, (m, out)

            for m, cfg in cfgs.items():
                want = _template_cmds(plugins, m, tmp)
                got = _reg_cmds(cfg, m)
                for key, cmd in want.items():
                    assert key in got and len(got[key]) == 1, (m, key, got.get(key))
                    assert got[key][0]["command"] == cmd, (m, key, got[key][0]["command"], cmd)
                assert "${HESTIA_HOME" not in cfg.read_text() and "14000" not in cfg.read_text(), (m, cfg.read_text())
            # foreign hooks: byte-identical in TOML, identical and in place in JSON
            assert CODEX_FOREIGN in cfgs["codex"].read_text(), cfgs["codex"].read_text()
            assert KIMI_FOREIGN in cfgs["kimi"].read_text(), cfgs["kimi"].read_text()
            c = json.loads(cfgs["claude-code"].read_text())
            assert c["hooks"]["SessionStart"][0] == CLAUDE_REAL["hooks"]["SessionStart"][0]
            assert c["hooks"]["PreToolUse"][0]["hooks"][1] == CLAUDE_REAL["hooks"]["PreToolUse"][0]["hooks"][1]
            assert c["hooks"]["PostToolUse"][0]["hooks"][0] == CLAUDE_REAL["hooks"]["PostToolUse"][0]["hooks"][0]
            assert c["theme"] == "dark"
            g = json.loads(cfgs["gemini"].read_text())
            assert g["hooks"]["BeforeTool"][1] == GEMINI_REAL["hooks"]["BeforeTool"][1]
            assert g["hooksConfig"] == {"enabled": True} and g["security"] == GEMINI_REAL["security"]
            # codex: the approval state and every non-hook table survive the text edit
            import tomllib
            cx = tomllib.loads(cfgs["codex"].read_text())
            assert cx["hooks"]["state"] == {f"{H}/.codex/config.toml:pre_tool_use:0:0": {"approved": True}}, cx["hooks"]["state"]
            assert cx["projects"] == {"/w": {"trust_level": "trusted"}} and cx["model"] == "gpt-5"
            assert "timeout       = 15   # hand-tuned" in cfgs["codex"].read_text(), "the line's alignment/comment were not kept"

            snap = {m: p.read_bytes() for m, p in cfgs.items()}
            again = _run(tmp, plugins, *scan)
            assert again.returncode == 0, again.stdout
            assert "REWROTE" not in again.stdout and "REMOVED" not in again.stdout and "REGISTERED" not in again.stdout, again.stdout
            for m, p in cfgs.items():
                assert p.read_bytes() == snap[m], f"{m}: the second run was not byte-identical"


def test_the_two_toml_readers_write_the_same_bytes():
    """The text edit is the same edit whichever reader proved it."""
    outs = []
    for scan in ([], ["--toml-line-scan"]):
        with tempfile.TemporaryDirectory(prefix="rmsame") as d:
            tmp = Path(d)
            plugins, cfgs = _real_host(tmp)
            _run(tmp, plugins, *scan)
            outs.append({m: cfgs[m].read_text().replace(str(tmp), "/T") for m in ("codex", "kimi")})
    assert outs[0] == outs[1], outs


def test_dry_run_reports_every_rewrite_and_writes_nothing():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, cfgs = _real_host(tmp)
        snap = {m: p.read_bytes() for m, p in cfgs.items()}
        r = _run(tmp, plugins, env={"DRY_RUN": "1"})
        assert r.returncode == 0, r.stdout + r.stderr
        assert "DRY RUN" in r.stdout
        assert "would kimi: would rewrite PreToolUse/pre_tool_use.py: command 'HESTIA_PRE_TOTAL_BUDGET_MS=14000" in r.stdout, r.stdout
        assert "would claude-code: would remove PostToolUse/witness.py" in r.stdout, r.stdout
        assert "would codex: would add PostToolUse/witness.py" in r.stdout, r.stdout
        for m, p in cfgs.items():
            assert p.read_bytes() == snap[m], f"DRY_RUN wrote {m}"
        assert not list(tmp.rglob("*.pre-register.bak")), "DRY_RUN made a backup"


def test_hestia_home_unset_refuses_every_templated_member_and_writes_nothing():
    """The bootstrap locator has no default, by design (#944). A render without it would write the
    #1237 outage onto every gate line, so the member is REFUSED (exit 7) and its config untouched."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, cfgs = _real_host(tmp)
        snap = {m: p.read_bytes() for m, p in cfgs.items()}
        r = _run(tmp, plugins, env={"HESTIA_HOME": None})
        assert r.returncode == 7, (r.returncode, r.stdout)
        for m in cfgs:
            assert f"REFUSED {m}" in r.stdout and "HESTIA_HOME is not set" in r.stdout, (m, r.stdout)
            assert cfgs[m].read_bytes() == snap[m], m
        # a path that cannot sit unquoted on a shell line is refused the same way
        odd = tmp / "hestia home"
        odd.mkdir()
        r = _run(tmp, plugins, "--member", "codex", env={"HESTIA_HOME": str(odd)})
        assert r.returncode == 7 and "will not write onto a shell command line" in r.stdout, r.stdout
        assert cfgs["codex"].read_bytes() == snap["codex"]


def test_hestia_home_renders_as_an_absolute_resolved_path():
    dest = "/home/u/.codex/hooks"
    c = "HESTIA_HOME=@HESTIA_HOME@ HESTIA_WORKSPACE=@HESTIA_WORKSPACE@ python3 @HESTIA_PLUGIN_ROOT@/codex/hooks/pre_tool_use.py"
    with tempfile.TemporaryDirectory() as d:
        real = Path(d).resolve() / "real-home"
        real.mkdir()
        link = Path(d).resolve() / "link-home"
        link.symlink_to(real)
        got = RM.render_command(c, "codex", dest, {"HESTIA_HOME": str(link)})
        assert got == f"HESTIA_HOME={real} python3 {dest}/pre_tool_use.py", got
        got = RM.render_command(c, "codex", dest, {"HESTIA_HOME": str(real), "HESTIA_WORKSPACE": "/w"})
        assert got == f"HESTIA_HOME={real} HESTIA_WORKSPACE=/w python3 {dest}/pre_tool_use.py", got
    try:
        RM.render_command(c, "codex", dest, {})
        raise AssertionError("an unset HESTIA_HOME rendered")
    except RM.Unrendered as e:
        assert "no default" in str(e), e


def test_a_failed_write_of_a_rewrite_restores_what_this_run_read():
    """Parse failure after the write -> restore, on the REWRITE path (kimi flat, owned lines edited
    in place), not only on an append."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, cfgs = _real_host(tmp)
        before = cfgs["kimi"].read_text()
        spec = json.loads((plugins / "kimi" / "expects.json").read_text())["install"]
        template = json.loads((plugins / "kimi" / "hooks" / "hooks.json").read_text())
        calls = []
        orig = RM.validate_toml
        RM.validate_toml = lambda text: calls.append(1) or (None if len(calls) == 1 else "forced: after-write parse failure")
        try:
            verdict, lines = RM.register_member("kimi", spec, template, str(tmp), False, env={"HESTIA_HOME": _hh(tmp)},
                                                source=str(plugins / "kimi"))
        finally:
            RM.validate_toml = orig
        assert verdict == "failed" and "restored as it was" in lines[0], (verdict, lines)
        assert cfgs["kimi"].read_text() == before


def test_a_rewrite_the_text_cannot_place_is_refused_not_guessed():
    """An owned gate written as an INLINE array (`hooks = [{...}]`) is valid TOML the line edit
    cannot place. The reconcile must refuse (exit 7) and write nothing -- never a half edit."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp, ("codex",))
        _install(tmp, "codex", "pre_tool_use.py", "witness.py", "observe.sh", "hydrate.sh")
        cfg = tmp / ".codex" / "config.toml"
        text = ('[features]\ncodex_hooks = true\n\n[[hooks.PreToolUse]]\nmatcher = ".*"\n'
                f'hooks = [ {{ type = "command", command = "python3 {tmp}/.codex/hooks/pre_tool_use.py", timeout = 5 }} ]\n')
        cfg.write_text(text)
        r = _run(tmp, plugins, "--member", "codex")
        assert r.returncode == 7 and "REFUSED codex" in r.stdout and "cannot be placed" in r.stdout, (r.returncode, r.stdout)
        assert cfg.read_text() == text


def test_reconciled_commands_is_the_line_the_install_will_write():
    """The preflight's view (shared renderer): a stale registered gate comes back as the rendered
    line, a missing hook comes back added (its file assumed installed), a harness that is not here
    is `absent`, and an unset HESTIA_HOME is `refused`."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, cfgs = _real_host(tmp)
        env = {"HESTIA_HOME": _hh(tmp)}
        status, cmds, why = RM.reconciled_commands(str(plugins / "codex"), str(tmp), env)
        assert status == "ok", why
        gate = [c for c in cmds if c.endswith("/pre_tool_use.py")]
        assert gate == [f"HESTIA_HOME={os.path.realpath(_hh(tmp))} python3 {tmp}/.codex/hooks/pre_tool_use.py"], cmds
        assert any(c.endswith("/witness.py") for c in cmds), "the missing witness is part of what will be written"
        assert "/usr/local/bin/notify-patch.sh --quiet" in cmds, "foreign hooks stay in the registration"
        assert RM.reconciled_commands(str(plugins / "codex"), str(tmp), {})[0] == "refused"
        shutil.rmtree(tmp / ".codex")
        assert RM.reconciled_commands(str(plugins / "codex"), str(tmp), env)[0] == "absent"


def test_the_launch_role_is_a_pass_through_with_the_members_declared_default():
    """HESTIA_ROLE is launch context, never config: the seat loader refuses it from the vault
    projection (plugins/kimi/hooks/pre_tool_use.py), so the hook line is the ONLY place it can come
    from. Dropping it would silently move claude and kimi to the daemon default (member) and split
    their trust record. It renders as `HESTIA_ROLE="${HESTIA_ROLE:-<install.default_role>}"` -- a
    launcher's own value still wins -- and a member that declares no default gets no token (the
    daemon default, as today). The rendered `${...}` is shell text, never an unrendered placeholder.
    claude's CBP hand line already carries exactly this token: the reconcile keeps it byte for byte."""
    c = _LOCATOR + "python3 @HESTIA_PLUGIN_ROOT@/kimi/hooks/witness.py"
    env = {"HESTIA_HOME": "/srv/hh"}
    got = RM.render_command(c, "kimi", "/d", env, default_role=_ROLE_DEFAULT)
    assert got == f'HESTIA_HOME=/srv/hh HESTIA_ROLE="${{HESTIA_ROLE:-{_ROLE_DEFAULT}}}" python3 /d/witness.py', got
    assert RM.render_command(c, "kimi", "/d", env) == "HESTIA_HOME=/srv/hh python3 /d/witness.py"
    for bad in ("interactive-dev", 'role:x" ; touch /tmp/injected ; "', "role:a b", "role:$(id)"):
        try:
            RM.render_command(c, "kimi", "/d", env, default_role=bad)
            raise AssertionError(f"accepted default_role {bad!r}")
        except RM.Unrendered:
            pass
    # the declarations: claude-code and kimi registered interactive-dev by hand; codex and gemini
    # declared none (their lines carried no role; their seeds say role:constellation:member, the
    # daemon default), so they get no token
    decl = {m: json.loads((REPO / "plugins" / m / "expects.json").read_text())["install"].get("default_role")
            for m in ("claude-code", "kimi", "codex", "gemini")}
    assert decl == {"claude-code": _ROLE_DEFAULT, "kimi": _ROLE_DEFAULT, "codex": None, "gemini": None}, decl
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, cfgs = _real_host(tmp)
        r = _run(tmp, plugins)
        assert r.returncode == 0, r.stdout + r.stderr
        role = f'HESTIA_ROLE="${{HESTIA_ROLE:-{_ROLE_DEFAULT}}}"'
        c = json.loads(cfgs["claude-code"].read_text())
        gate = c["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
        assert role in gate and role in CLAUDE_REAL["hooks"]["PreToolUse"][0]["hooks"][0]["command"], gate
        kimi = {RM.target_basename(t["command"]) + t["event"]: t["command"]
                for t in RM.toml_hooks(cfgs["kimi"].read_text(), True)}
        assert role in kimi["pre_tool_use.pyPreToolUse"] and role in kimi["witness.pyPostToolUse"], kimi
        assert "HESTIA_ROLE" not in cfgs["codex"].read_text() and "HESTIA_ROLE" not in cfgs["gemini"].read_text()


def test_codex_hydrate_is_pointed_at_the_plugin_source_where_its_seed_lives():
    """hydrate.sh seeds a fresh identity from ${CODEX_PLUGIN_ROOT:-$(dirname "$0")/..}/instance/
    identity.seed.json. The installer copies hooks into the dest and never the seed, so the fallback
    (<dest>/..) holds no seed (measured on CBP 2026-10-06: absent at ~/.codex/instance/); rendering
    the root from install.dest would name that same empty place. The line names the deployed plugin
    directory instead, which carries the seed."""
    assert (REPO / "plugins" / "codex" / "instance" / "identity.seed.json").is_file()
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, cfgs = _real_host(tmp)
        r = _run(tmp, plugins, "--member", "codex")
        assert r.returncode == 0, r.stdout + r.stderr
        src = os.path.realpath(plugins / "codex")
        hyd = [h["command"] for h in _reg_cmds(cfgs["codex"], "codex")[("SessionEnd", "hydrate.sh")]]
        assert hyd == [f"CODEX_PLUGIN_ROOT={src} {tmp}/.codex/hooks/hydrate.sh"], hyd
        try:
            RM.render_command("CODEX_PLUGIN_ROOT=@HESTIA_PLUGIN_SOURCE@ /x/hydrate.sh", "codex", "/d", {"HESTIA_HOME": "/h"})
            raise AssertionError("rendered a plugin source nobody supplied")
        except RM.Unrendered:
            pass


def test_shipped_templates_render_the_locator_onto_gate_and_witness():
    """The governed half of this change: every member's gate and witness line carries
    `HESTIA_HOME=@HESTIA_HOME@` (the post-#1231 shims refuse without it, #1237 #1242), and no other
    hook carries it. RED until the template patch is applied: a reconciler that rewrites owned lines
    to a template WITHOUT the locator would strip the one claude's hand line carries today."""
    for m, gate in (("claude-code", "pre_tool_use.py"), ("codex", "pre_tool_use.py"),
                    ("kimi", "pre_tool_use.py"), ("gemini", "before_tool.py")):
        doc = json.loads((REPO / "plugins" / m / "hooks" / "hooks.json").read_text())
        seen = set()
        for gs in doc["hooks"].values():
            for g in gs:
                for h in g["hooks"]:
                    base = h["command"].split("/")[-1]
                    if base in (gate, "witness.py"):
                        assert h["command"].startswith(_LOCATOR), (m, h["command"])
                        seen.add(base)
                    elif m == "claude-code" and base == "disposition_deliver.py":
                        # the reader finds the lane in the daemon's home; it loads no projection,
                        # so it carries the locator and no launch role
                        assert h["command"] == _READER, (m, h["command"])
                    else:
                        assert "@HESTIA_HOME@" not in h["command"], (m, h["command"])
        assert seen == {gate, "witness.py"}, (m, seen)


def test_shipped_claude_template_registers_the_disposition_reader():
    """The governed half of THIS change. dp, 2026-10-06: "we're supposed to have a mechanism that
    notifies the requestor of disposition, without me doing it manually." #849 built the reader and
    no template registered it, so no host ran it (CBP's deploy: "skip disposition_deliver.py - not
    registered on this host"). RED until the template patch is applied: the shipped claude-code
    template must register the reader on PreToolUse and PostToolUse (they reach a subagent: every
    tool call it makes) and UserPromptSubmit (an idle interactive parent), at the witness's 3 s."""
    doc = json.loads((REPO / "plugins" / "claude-code" / "hooks" / "hooks.json").read_text())
    for ev in _READER_EVENTS:
        hs = [h for g in doc["hooks"].get(ev, []) for h in g["hooks"]
              if h["command"].endswith("/disposition_deliver.py")]
        assert len(hs) == 1, (ev, hs)
        assert hs[0] == {"type": "command", "command": _READER, "timeout": 3}, (ev, hs[0])
        if ev != "UserPromptSubmit":
            g = next(g for g in doc["hooks"][ev] if hs[0] in g["hooks"])
            assert g.get("matcher") == "*", (ev, g)
    spec = json.loads((REPO / "plugins" / "claude-code" / "expects.json").read_text())["install"]
    assert "hooks/disposition_deliver.py" in spec["files"], "the installer ships only declared files"


def test_the_reconcile_adds_the_disposition_reader_to_a_host_that_lacks_it():
    """CBP on 2026-10-06, exactly: the gate, witness and law_inject registered as the reconciler
    renders them, the reader shipped on disk and registered NOWHERE, plus the member-mesh prompt
    watch (a foreign UserPromptSubmit hook) and a foreign PreToolUse hook. One deploy run adds the
    reader on all three events, rewrites nothing it already owned, leaves every foreign hook in
    place; a second run is byte-identical and reports nothing."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp)
        dest = _install(tmp, "claude-code", *_CC_FILES, *_MESH_FILES)
        hh = os.path.realpath(_hh(tmp))
        role = f'HESTIA_ROLE="${{HESTIA_ROLE:-{_ROLE_DEFAULT}}}"'
        watch = {"type": "command", "command": "/w/hestia/plugins/member-mesh/prompt-disposition-watch.sh", "timeout": 5}
        snarc = {"type": "command", "command": "node /w/snarc/dist/hooks/handlers/pre-tool-use.js", "timeout": 15}
        before = {"theme": "dark", "hooks": {
            "PreToolUse": [{"matcher": "*", "hooks": [
                {"type": "command", "command": f"HESTIA_HOME={hh} {role} python3 {dest}/pre_tool_use.py", "timeout": 10},
                snarc]}],
            "PostToolUse": [{"matcher": "*", "hooks": [
                {"type": "command", "command": f"HESTIA_HOME={hh} {role} python3 {dest}/witness.py", "timeout": 3}]}],
            "UserPromptSubmit": [{"hooks": [watch]}],
            "SessionStart": [{"hooks": [{"type": "command", "command": f"python3 {dest}/law_inject.py", "timeout": 10}]}],
        }}
        cfg = tmp / ".claude" / "settings.json"
        cfg.write_text(json.dumps(before, indent=2))
        r = _run(tmp, plugins, "--member", "claude-code")
        assert r.returncode == 0, r.stdout + r.stderr
        for ev in _READER_EVENTS:
            assert f"REGISTERED claude-code: {ev}/disposition_deliver.py" in r.stdout, r.stdout
        # #1373: the template now carries the mesh pair too. The hand-registered prompt watch (another
        # target) is FOREIGN -- reported, never rewritten or duplicated; the inbox this host lacked is added
        assert "REGISTERED claude-code: SessionStart/session-mesh-inbox.sh" in r.stdout, r.stdout
        assert ("FOREIGN claude-code: UserPromptSubmit/prompt-disposition-watch.sh is registered at "
                "/w/hestia/plugins/member-mesh/prompt-disposition-watch.sh") in r.stdout, r.stdout
        assert "REGISTERED claude-code: UserPromptSubmit/prompt-disposition-watch.sh" not in r.stdout, r.stdout
        assert _registered(r.stdout, "claude-code") == sorted(
            [f"{ev}/disposition_deliver.py" for ev in _READER_EVENTS]
            + ["PostToolUseFailure/witness.py", "SessionStart/session-mesh-inbox.sh"]), r.stdout
        assert "REWROTE" not in r.stdout and "REMOVED" not in r.stdout, \
            "the lines this host already carried were the template's; only the reader, inbox, and failure witness are new: " + r.stdout
        data = json.loads(cfg.read_text())
        reader = f"HESTIA_HOME={hh} python3 {dest}/disposition_deliver.py"
        for ev in _READER_EVENTS:
            hs = [h for g in data["hooks"][ev] for h in g["hooks"] if h["command"] == reader]
            assert len(hs) == 1 and hs[0]["timeout"] == 3, (ev, data["hooks"][ev])
        assert data["hooks"]["PreToolUse"][0] == before["hooks"]["PreToolUse"][0], "the gate's group moved"
        assert data["hooks"]["UserPromptSubmit"][0] == {"hooks": [watch]}, "the foreign prompt watch moved"
        ups = [h["command"] for g in data["hooks"]["UserPromptSubmit"] for h in g["hooks"]]
        assert sum(c.endswith("/prompt-disposition-watch.sh") for c in ups) == 1, ("the watch was duplicated", ups)
        assert data["hooks"]["PostToolUse"][0] == before["hooks"]["PostToolUse"][0]
        starts = data["hooks"]["SessionStart"]
        assert starts[:1] == before["hooks"]["SessionStart"] and data["theme"] == "dark", starts
        assert [h["command"] for g in starts[1:] for h in g["hooks"]] == \
            [_mesh_cmd("claude-code", dest, "session-mesh-inbox.sh")], starts
        assert "@HESTIA" not in cfg.read_text()
        snap = cfg.read_bytes()
        again = _run(tmp, plugins, "--member", "claude-code")
        assert again.returncode == 0 and "ok    claude-code" in again.stdout, again.stdout
        assert "REGISTERED" not in again.stdout and "REWROTE" not in again.stdout, again.stdout
        assert cfg.read_bytes() == snap, "the second run was not byte-identical"


def test_shipped_member_templates_register_the_mesh_pair_pinned():
    """#1373, the governed half: every mesh member's REAL template registers the mesh pair exactly once --
    session-mesh-inbox.sh on SessionStart (15 s), prompt-disposition-watch.sh on UserPromptSubmit (5 s) --
    pinned to the member's mesh id (an unpinned line is a DARK member since #108), with the launch-role
    pass-through, and its expects.json agrees: the pin is install.mesh_member, the member's own files never
    name ../member-mesh/ (the runtime is one shared unit, plugins/member-mesh/RUNTIME_MANIFEST.txt), and
    install.requires binds all three runtime files into the member's certified version."""
    for m, mid in _MESH_ID.items():
        doc = json.loads((REPO / "plugins" / m / "hooks" / "hooks.json").read_text())
        spec = json.loads((REPO / "plugins" / m / "expects.json").read_text())["install"]
        for b in _MESH_FILES:
            hs = [(ev, h) for ev, gs in doc["hooks"].items() for g in gs for h in g["hooks"]
                  if h["command"].endswith("/" + b)]
            assert len(hs) == 1, (m, b, hs)
            ev, h = hs[0]
            assert ev == _MESH_EVENTS[b], (m, b, ev)
            assert h["command"] == (f'HESTIA_MESH_PLUGIN={mid} HESTIA_ROLE="${{HESTIA_ROLE:-@HESTIA_DEFAULT_ROLE@}}" '
                                    f"@HESTIA_PLUGIN_ROOT@/{m}/hooks/{b}"), (m, h["command"])
            assert h["timeout"] == (15 if b == "session-mesh-inbox.sh" else 5), (m, b, h)
        assert spec.get("mesh_member") == mid, (m, spec.get("mesh_member"))
        assert not any("member-mesh" in f for f in spec["files"]), (m, spec["files"])
        assert "companions" not in spec, (m, spec.get("companions"))
        runtime = [l.strip() for l in (REPO / "plugins" / "member-mesh" / "RUNTIME_MANIFEST.txt").read_text().splitlines()
                   if l.strip() and not l.lstrip().startswith("#")]
        assert sorted(runtime) == sorted(_MESH_FILES + ("hestia-mesh.py",)), runtime
        assert spec.get("requires") == [f"member-mesh/{b}" for b in _MESH_FILES + ("hestia-mesh.py",)], (m, spec.get("requires"))
        for b in runtime:
            assert (REPO / "plugins" / "member-mesh" / b).is_file(), b


def _desired_targets(tmp: Path, plugins: Path, member: str) -> list[str]:
    spec = json.loads((plugins / member / "expects.json").read_text())["install"]
    template = json.loads((plugins / member / "hooks" / "hooks.json").read_text())
    loaded = RM._load(member, spec, template, str(tmp), env={"HESTIA_HOME": _hh(tmp)},
                      source=str(plugins / member))
    assert isinstance(loaded, RM.Loaded), loaded
    desired = {os.path.normpath(d.target) for d in loaded.desired if d.target}
    return sorted({os.path.normpath(r.target)
                   for r in RM.index_hooks(loaded.hooks, loaded.layout == "flat")
                   if r.target and os.path.normpath(r.target) in desired})


def _remove(tmp: Path, plugins: Path, member: str, targets: list[str],
            env: dict | None = None) -> subprocess.CompletedProcess:
    args = ["--remove", "--member", member, "--json"]
    for target in targets:
        args += ["--owned-target", target]
    return _run(tmp, plugins, *args, env=env)


def test_unregistration_removes_only_owned_json_hooks_and_backs_up_the_exact_bytes():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp, ("claude-code",))
        _install(tmp, "claude-code", *_CC_FILES, *_MESH_FILES)
        assert _run(tmp, plugins, "--member", "claude-code").returncode == 0
        cfg = tmp / ".claude" / "settings.json"
        data = json.loads(cfg.read_text())
        foreign = {"type": "command", "command": "node /elsewhere/foreign.js", "timeout": 17}
        data["hooks"]["PreToolUse"].append({"matcher": "Read", "hooks": [foreign]})
        data["unrelated"] = {"keep": [1, 2, 3]}
        cfg.write_text(json.dumps(data, indent=2) + "\n")
        before = cfg.read_text()
        targets = _desired_targets(tmp, plugins, "claude-code")
        r = _remove(tmp, plugins, "claude-code", targets)
        result = json.loads(r.stdout)
        assert r.returncode == 0 and result["status"] == "unregistered", (r.returncode, r.stdout)
        assert result["hooks_removed"] > len(targets), "repeated events must each lose their owned entry"
        after = json.loads(cfg.read_text())
        assert after["unrelated"] == {"keep": [1, 2, 3]}
        assert foreign in after["hooks"]["PreToolUse"][-1]["hooks"]
        remaining = {os.path.normpath(reg.target) for reg in RM.index_hooks(after["hooks"], False)
                     if reg.target}
        assert not remaining.intersection(map(os.path.normpath, targets)), remaining
        assert Path(result["backup"]).read_text() == before


def test_unregistration_refuses_a_named_target_the_template_does_not_own():
    """`--owned-target` is a claim, and the registrar checks it against its own ownership rule. A
    FOREIGN line named as owned (a wrong inventory, a hand-typed call) refuses the whole removal:
    the foreign line stays, the owned lines stay, and no backup is written."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp, ("claude-code",))
        _install(tmp, "claude-code", *_CC_FILES, *_MESH_FILES)
        assert _run(tmp, plugins, "--member", "claude-code").returncode == 0
        cfg = tmp / ".claude" / "settings.json"
        data = json.loads(cfg.read_text())
        # same basename as the gate, outside dest: exactly what the reconciler calls FOREIGN
        foreign_gate = str(tmp / ".claude" / "elsewhere" / "pre_tool_use.py")
        data["hooks"]["PreToolUse"].append({"matcher": "Read", "hooks": [
            {"type": "command", "command": f"python3 {foreign_gate}", "timeout": 17},
            {"type": "command", "command": "node /elsewhere/foreign.js", "timeout": 17}]})
        cfg.write_text(json.dumps(data, indent=2) + "\n")
        before = cfg.read_text()
        owned = _desired_targets(tmp, plugins, "claude-code")
        for named in ([foreign_gate], ["/elsewhere/foreign.js"], owned + [foreign_gate]):
            r = _remove(tmp, plugins, "claude-code", named)
            result = json.loads(r.stdout)
            assert r.returncode == 7 and result["status"] == "refused", (named, r.returncode, r.stdout)
            assert result["hooks_removed"] == 0 and "FOREIGN" in result["error"], result
            assert cfg.read_text() == before, f"a refused removal wrote the config ({named})"
        assert not list(cfg.parent.glob(".settings.json.hestia-unregister.*")), "a refusal left a backup"
        # control: the owned targets alone are still removable, and the foreign gate line survives
        r = _remove(tmp, plugins, "claude-code", owned)
        assert r.returncode == 0 and json.loads(r.stdout)["status"] == "unregistered", r.stdout
        assert foreign_gate in cfg.read_text() and "foreign.js" in cfg.read_text()


def test_unregistration_proves_nested_and_flat_toml_and_preserves_foreign_hooks():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        for member, files in (("codex", ("pre_tool_use.py", "observe.sh", "witness.py", "hydrate.sh")),
                              ("kimi", ("pre_tool_use.py", "observe.sh", "witness.py", "hydrate.sh"))):
            plugins = _plugins(tmp, (member,))
            _install(tmp, member, *files, *_MESH_FILES)
            cfg = tmp.joinpath(*DEST[member]).parent / ("config.toml" if member != "claude-code" else "settings.json")
            if member == "codex":
                cfg.write_text(CODEX_TOML)
            else:
                cfg.write_text(KIMI_TOML.replace("/HOME", str(tmp))
                               + '\n[[hooks]]\nevent = "PreToolUse"\ncommand = "/elsewhere/other.py"\n')
            assert _run(tmp, plugins, "--member", member).returncode == 0, (member, cfg.read_text())
            before = cfg.read_text()
            targets = _desired_targets(tmp, plugins, member)
            r = _remove(tmp, plugins, member, targets)
            result = json.loads(r.stdout)
            assert r.returncode == 0 and result["status"] == "unregistered", (member, r.stdout)
            import tomllib
            document = tomllib.loads(cfg.read_text())
            layout = "flat" if member == "kimi" else "toml"
            hooks = document.get("hooks", [] if layout == "flat" else {})
            remaining = {os.path.normpath(reg.target)
                         for reg in RM.index_hooks(hooks, layout == "flat") if reg.target}
            assert not remaining.intersection(map(os.path.normpath, targets)), (member, remaining)
            if member == "codex":
                assert document["approval_policy"] == "on-request"
                assert document["sandbox_mode"] == "workspace-write"
                assert "state" in document["hooks"], "the non-hook TOML state must survive"
                assert "observe.sh" in cfg.read_text(), "the foreign original observe line stays"
            else:
                assert "other.py" in cfg.read_text(), "the foreign flat hook stays"
            assert Path(result["backup"]).read_text() == before


def test_unregistration_refuses_a_stale_target_set_and_dry_run_writes_nothing():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp, ("codex",))
        _install(tmp, "codex", "pre_tool_use.py", "observe.sh", "witness.py", "hydrate.sh", *_MESH_FILES)
        cfg = tmp / ".codex" / "config.toml"
        cfg.write_text(CODEX_TOML)
        assert _run(tmp, plugins, "--member", "codex").returncode == 0
        before = cfg.read_text()
        targets = _desired_targets(tmp, plugins, "codex")
        r = _remove(tmp, plugins, "codex", targets + [str(tmp / "not-registered.py")])
        assert r.returncode == 7 and json.loads(r.stdout)["status"] == "refused", (r.returncode, r.stdout)
        assert cfg.read_text() == before
        r = _remove(tmp, plugins, "codex", targets, env={"DRY_RUN": "1"})
        result = json.loads(r.stdout)
        assert r.returncode == 0 and result["dry_run"] is True, (r.returncode, r.stdout)
        assert result["hooks_removed"] > 0 and result["backup"] is None
        assert cfg.read_text() == before


def test_unregistration_refuses_to_overwrite_an_intervening_edit_and_backup_keeps_bytes():
    """A prepare/write interleaving must not lose an unrelated edit, and the exact-byte backup
    includes the source's CRLF endings rather than a text-normalized copy."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp, ("claude-code",))
        _install(tmp, "claude-code", *_CC_FILES, *_MESH_FILES)
        assert _run(tmp, plugins, "--member", "claude-code").returncode == 0
        cfg = tmp / ".claude" / "settings.json"
        data = json.loads(cfg.read_text())
        data["unrelated"] = {"keep": [1, 2, 3]}
        original = (json.dumps(data, indent=2).replace("\n", "\r\n") + "\r\n").encode()
        cfg.write_bytes(original)
        targets = _desired_targets(tmp, plugins, "claude-code")
        spec = json.loads((plugins / "claude-code" / "expects.json").read_text())["install"]
        template = json.loads((plugins / "claude-code" / "hooks" / "hooks.json").read_text())
        prepared = RM.prepare_unregistration(
            "claude-code", spec, template, str(tmp), owned_targets=targets,
            env={"HESTIA_HOME": _hh(tmp)}, source=str(plugins / "claude-code"))
        assert isinstance(prepared, RM.Prepared), prepared

        intervening_data = json.loads(original.decode("utf-8"))
        intervening_data["concurrent_user_setting"] = True
        intervening = (json.dumps(intervening_data, indent=2).replace("\n", "\r\n")
                       + "\r\n").encode()
        cfg.write_bytes(intervening)
        refused = RM._commit_unregistration(prepared, False, lock_timeout=0.2)
        assert refused["status"] == "refused", refused
        assert refused["hooks_removed"] == 0 and "changed since the removal was prepared" in refused["error"]
        assert refused["backup"] is None and cfg.read_bytes() == intervening
        assert not list(cfg.parent.glob(".settings.json.hestia-unregister.*"))

        r = _remove(tmp, plugins, "claude-code", targets)
        removed = json.loads(r.stdout)
        assert r.returncode == 0 and removed["status"] == "unregistered", (r.returncode, r.stdout)
        after = json.loads(cfg.read_text())
        assert after["concurrent_user_setting"] is True
        remaining = {os.path.normpath(reg.target) for reg in RM.index_hooks(after["hooks"], False)
                     if reg.target}
        assert not remaining.intersection(map(os.path.normpath, targets)), remaining
        backup = Path(removed["backup"]).read_bytes()
        assert backup == intervening
        assert b"\r\n" in backup


def test_unregistration_lock_timeout_leaves_config_and_backup_untouched():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp, ("claude-code",))
        _install(tmp, "claude-code", *_CC_FILES, *_MESH_FILES)
        assert _run(tmp, plugins, "--member", "claude-code").returncode == 0
        cfg = tmp / ".claude" / "settings.json"
        before = cfg.read_bytes()
        targets = _desired_targets(tmp, plugins, "claude-code")
        spec = json.loads((plugins / "claude-code" / "expects.json").read_text())["install"]
        template = json.loads((plugins / "claude-code" / "hooks" / "hooks.json").read_text())
        prepared = RM.prepare_unregistration(
            "claude-code", spec, template, str(tmp), owned_targets=targets,
            env={"HESTIA_HOME": _hh(tmp)}, source=str(plugins / "claude-code"))
        assert isinstance(prepared, RM.Prepared), prepared

        ready = tmp / "registrar-lock-ready"
        release = tmp / "registrar-lock-release"
        child = """
import pathlib
import runpy
import sys
import time

module = runpy.run_path(sys.argv[1])
with module["_ConfigLock"](sys.argv[2], timeout=1.0):
    pathlib.Path(sys.argv[3]).write_text("ready")
    deadline = time.monotonic() + 5.0
    while not pathlib.Path(sys.argv[4]).exists() and time.monotonic() < deadline:
        time.sleep(0.01)
"""
        proc = subprocess.Popen(
            [sys.executable, "-c", child, str(SCRIPT), str(cfg), str(ready), str(release)],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        try:
            deadline = time.monotonic() + 2.0
            while not ready.exists() and proc.poll() is None and time.monotonic() < deadline:
                time.sleep(0.01)
            if not ready.exists():
                proc.terminate()
                out, err = proc.communicate(timeout=2.0)
                raise AssertionError(f"the lock holder did not start\n{out}{err}")
            result = RM._commit_unregistration(prepared, False, lock_timeout=0.05)
            assert result["status"] == "failed", result
            assert "another registrar operation holds the config lock" in result["error"]
            assert result["hooks_removed"] == 0 and result["backup"] is None
            assert cfg.read_bytes() == before
            assert not list(cfg.parent.glob(".settings.json.hestia-unregister.*"))
        finally:
            release.write_text("release")
            try:
                out, err = proc.communicate(timeout=2.0)
            except subprocess.TimeoutExpired:
                proc.kill()
                out, err = proc.communicate()
                raise AssertionError(f"the lock holder did not exit\n{out}{err}")
        assert proc.returncode == 0, out + err


def _read_only(path: Path):
    """Make `path` unwritable the way a ProtectHome=read-only sandbox makes the home (#1761), and give
    it back. None when this process can write it anyway (root), so the caller skips rather than lies."""
    mode = path.stat().st_mode
    path.chmod(0o555)
    probe = path / ".hestia-write-probe"
    try:
        probe.write_text("x")
    except OSError:
        return lambda: path.chmod(mode)
    probe.unlink()
    path.chmod(mode)
    return None


def test_an_unwritable_config_dir_is_a_refusal_with_json_and_the_shell_command_not_eof():
    # #1761: the daemon's unwire runs this script under ProtectHome=read-only. The lock beside the
    # config could not be created, the OSError escaped, and the daemon read EOF and reported the outcome
    # as NOT known -- when nothing had been written.
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp, ("claude-code",))
        _install(tmp, "claude-code", *_CC_FILES, *_MESH_FILES)
        assert _run(tmp, plugins, "--member", "claude-code").returncode == 0
        cfg = tmp / ".claude" / "settings.json"
        before = cfg.read_bytes()
        targets = _desired_targets(tmp, plugins, "claude-code")
        # On a read-only FILE SYSTEM (the sandbox) even an existing lock file cannot be opened for
        # writing; in a 0555 directory an existing one still can. Remove it, so the lock is what fails.
        lock = cfg.parent / (cfg.name + ".hestia-register.lock")
        if lock.exists():
            lock.unlink()
        restore = _read_only(cfg.parent)
        if restore is None:
            print("      (skipped: this process can write a 0555 directory)")
            return
        try:
            r = _remove(tmp, plugins, "claude-code", targets)
        finally:
            restore()
        result = json.loads(r.stdout)  # an answer, never EOF
        assert result["status"] == "refused", result
        assert result["hooks_removed"] == 0 and result["backup"] is None, result
        assert "cannot be written by this process" in result["error"], result["error"]
        assert "nothing was written" in result["error"], result["error"]
        assert "--remove --member claude-code" in result["error"], result["error"]
        assert "Traceback" not in r.stderr, r.stderr
        assert cfg.read_bytes() == before


def test_an_unwritable_config_dir_refuses_a_registration_too():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp, ("claude-code",))
        _install(tmp, "claude-code", *_CC_FILES, *_MESH_FILES)
        (tmp / ".claude").mkdir(exist_ok=True)
        restore = _read_only(tmp / ".claude")
        if restore is None:
            print("      (skipped: this process can write a 0555 directory)")
            return
        try:
            r = _run(tmp, plugins, "--member", "claude-code")
        finally:
            restore()
        out = r.stdout + r.stderr
        assert "Traceback" not in out, out
        assert "cannot be written by this process" in out and "nothing was written" in out, out
        assert not (tmp / ".claude" / "settings.json").exists()


def test_an_oserror_after_the_write_says_the_file_changed():
    # Only BEFORE the write is it "nothing was written". After it (a read-back or the unlock failing),
    # the file did change, and the result must say so rather than reassure.
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp, ("claude-code",))
        _install(tmp, "claude-code", *_CC_FILES, *_MESH_FILES)
        assert _run(tmp, plugins, "--member", "claude-code").returncode == 0
        cfg = tmp / ".claude" / "settings.json"
        before = cfg.read_bytes()
        targets = _desired_targets(tmp, plugins, "claude-code")
        spec = json.loads((plugins / "claude-code" / "expects.json").read_text())["install"]
        template = json.loads((plugins / "claude-code" / "hooks" / "hooks.json").read_text())
        prepared = RM.prepare_unregistration(
            "claude-code", spec, template, str(tmp), owned_targets=targets,
            env={"HESTIA_HOME": _hh(tmp)}, source=str(plugins / "claude-code"))
        assert isinstance(prepared, RM.Prepared), prepared
        original_exit = RM._ConfigLock.__exit__

        def failing_exit(self, *exc):
            original_exit(self, *exc)
            raise OSError("unlock failed")
        RM._ConfigLock.__exit__ = failing_exit
        try:
            result = RM._commit_unregistration(prepared, False)
        finally:
            RM._ConfigLock.__exit__ = original_exit
        assert result["status"] == "failed", result
        assert "WAS written" in result["error"], result["error"]
        assert cfg.read_bytes() != before, "the removal did land"


def test_an_unexpected_error_in_a_removal_still_answers_in_json():
    import contextlib
    import io
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp, ("claude-code",))
        original = RM.unregister_member

        def boom(*a, **k):
            raise RuntimeError("surprise")
        RM.unregister_member = boom
        buf = io.StringIO()
        try:
            with contextlib.redirect_stdout(buf):
                RM.main(["--plugins", str(plugins), "--home", str(tmp), "--remove",
                         "--member", "claude-code", "--json"])
        finally:
            RM.unregister_member = original
        result = json.loads(buf.getvalue().strip().splitlines()[-1])
        assert result["status"] == "failed" and result["member"] == "claude-code", result
        assert "RuntimeError: surprise" in result["error"] and "NOT known" in result["error"], result



# ---- HESTIA_HOOKS_ROOT: gate entry files in a directory the member's account cannot write (#1763) ----
_ROOT_TPL = {"hooks": {"PreToolUse": [{"matcher": ".*", "hooks": [{"type": "command",
              "command": "python3 @HESTIA_PLUGIN_ROOT@/claude-code/hooks/pre_tool_use.py", "timeout": 15}]}],
                       "PostToolUse": [{"matcher": ".*", "hooks": [{"type": "command",
              "command": "python3 @HESTIA_PLUGIN_ROOT@/claude-code/hooks/witness.py", "timeout": 10}]}]}}


def _hooks_root_fixture(tmp: Path):
    plugins = _plugins(tmp)
    (plugins / "claude-code" / "hooks" / "hooks.json").write_text(json.dumps(_ROOT_TPL))
    cfg = tmp / ".claude" / "settings.json"
    cfg.parent.mkdir()
    root = tmp / "opt" / "hestia" / "hooks"
    root.mkdir(parents=True)
    return plugins, cfg, root


def _root_install(root: Path, member: str, *bases: str) -> Path:
    """Stand in for the ROOT-run install: the files land under <root>/<member>."""
    d = root / member
    d.mkdir(parents=True, exist_ok=True)
    for b in bases:
        (d / b).write_text(f"# installed {b}\n")
    return d


def _commands(cfg: Path, event: str) -> list[str]:
    return [h["command"] for g in json.loads(cfg.read_text()).get("hooks", {}).get(event, []) for h in g["hooks"]]


class _Ran:
    def __init__(self, returncode, stdout):
        self.returncode, self.stdout, self.stderr = returncode, stdout, ""


def _run_rooted(tmp: Path, plugins: Path, root: Path, *args: str, protected: bool = True) -> _Ran:
    """The registrar IN PROCESS with HESTIA_HOOKS_ROOT set. A test cannot make a root-owned
    directory, so `protected=True` answers the one question that needs root -- can the account
    modify this path? -- with NO. `protected=False` leaves the real check in place, and in a temp
    directory this user owns it must refuse."""
    import contextlib
    import io
    env = {k: v for k, v in os.environ.items() if k not in ("DRY_RUN", "HESTIA_WORKSPACE")}
    env.update({"HESTIA_HOME": _hh(tmp), "HESTIA_HOOKS_ROOT": str(root)})
    old_env, old_check = RM.ENV, RM._account_can_modify
    RM.ENV = env
    if protected:
        RM._account_can_modify = lambda path, uid: False
    buf = io.StringIO()
    try:
        with contextlib.redirect_stdout(buf):
            rc = RM.main(["--plugins", str(plugins), "--home", str(tmp), *args])
    finally:
        RM.ENV, RM._account_can_modify = old_env, old_check
    return _Ran(rc, buf.getvalue())


def test_hooks_root_moves_an_owned_gate_line_and_leaves_exactly_one_gate():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, cfg, root = _hooks_root_fixture(tmp)
        cfg.write_text("{}")
        legacy = _install(tmp, "claude-code", "pre_tool_use.py", "witness.py")
        r0 = _run(tmp, plugins, "--member", "claude-code")
        assert r0.returncode == 0, r0.stdout + r0.stderr
        assert _commands(cfg, "PreToolUse") == ["python3 " + str(legacy / "pre_tool_use.py")]
        new = _root_install(root, "claude-code", "pre_tool_use.py", "witness.py")
        r = _run_rooted(tmp, plugins, root, "--member", "claude-code")
        assert r.returncode == 0, r.stdout
        # ONE gate, at the root. A move that left the old line would register two gates, and the
        # one in the account's own home is the one the account can replace.
        assert _commands(cfg, "PreToolUse") == ["python3 " + str(new / "pre_tool_use.py")], _commands(cfg, "PreToolUse")
        assert _commands(cfg, "PostToolUse") == ["python3 " + str(new / "witness.py")]
        assert "REWROTE claude-code: PreToolUse/pre_tool_use.py" in r.stdout, r.stdout
        before = cfg.read_bytes()
        r2 = _run_rooted(tmp, plugins, root, "--member", "claude-code")
        assert r2.returncode == 0 and "ok    claude-code" in r2.stdout and cfg.read_bytes() == before, r2.stdout


def test_hooks_root_keeps_a_working_legacy_gate_until_the_root_file_is_installed():
    # #1779 review P1 (Nova, mcnugget-claude): the root is set BEFORE the root-run install. The
    # first version rewrote the one working gate to a file that did not exist, and a harness that
    # treats a hook that cannot start as non-blocking then runs the act ungoverned.
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, cfg, root = _hooks_root_fixture(tmp)
        cfg.write_text("{}")
        legacy = _install(tmp, "claude-code", "pre_tool_use.py", "witness.py")
        assert _run(tmp, plugins, "--member", "claude-code").returncode == 0
        before = cfg.read_bytes()
        r = _run_rooted(tmp, plugins, root, "--member", "claude-code")
        assert cfg.read_bytes() == before, "the working registration was edited before its target existed"
        for cmd in _commands(cfg, "PreToolUse") + _commands(cfg, "PostToolUse"):
            assert os.path.isfile(cmd.split()[-1]), f"a registered hook points at a missing file: {cmd}"
        assert _commands(cfg, "PreToolUse") == ["python3 " + str(legacy / "pre_tool_use.py")]
        assert r.returncode != 0 and "PENDING claude-code: PreToolUse/pre_tool_use.py stays at" in r.stdout, r.stdout
        assert "pending claude-code" in r.stdout or "PENDING" in r.stdout
        # ...and the move happens on the run after the install.
        new = _root_install(root, "claude-code", "pre_tool_use.py", "witness.py")
        r2 = _run_rooted(tmp, plugins, root, "--member", "claude-code")
        assert r2.returncode == 0, r2.stdout
        assert _commands(cfg, "PreToolUse") == ["python3 " + str(new / "pre_tool_use.py")]


def test_hooks_root_moves_one_hook_and_keeps_the_other_when_only_one_file_is_installed():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, cfg, root = _hooks_root_fixture(tmp)
        cfg.write_text("{}")
        legacy = _install(tmp, "claude-code", "pre_tool_use.py", "witness.py")
        assert _run(tmp, plugins, "--member", "claude-code").returncode == 0
        new = _root_install(root, "claude-code", "pre_tool_use.py")          # witness.py not yet
        r = _run_rooted(tmp, plugins, root, "--member", "claude-code")
        assert _commands(cfg, "PreToolUse") == ["python3 " + str(new / "pre_tool_use.py")]
        assert _commands(cfg, "PostToolUse") == ["python3 " + str(legacy / "witness.py")], r.stdout
        assert "PENDING claude-code: PostToolUse/witness.py stays at" in r.stdout, r.stdout


def test_hooks_root_registers_a_fresh_account_under_the_root_only():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, cfg, root = _hooks_root_fixture(tmp)
        new = _root_install(root, "claude-code", "pre_tool_use.py", "witness.py")
        r = _run_rooted(tmp, plugins, root, "--member", "claude-code")
        assert r.returncode == 0, r.stdout
        assert _commands(cfg, "PreToolUse") == ["python3 " + str(new / "pre_tool_use.py")]
        assert not (tmp / ".claude" / "hooks").exists(), "the declared dest is not used under a root"


def test_hooks_root_never_registers_a_missing_gate_and_never_creates_the_directory():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, cfg, root = _hooks_root_fixture(tmp)
        cfg.write_text("{}")
        _install(tmp, "claude-code", "pre_tool_use.py", "witness.py")   # only the LEGACY files exist
        r = _run_rooted(tmp, plugins, root, "--member", "claude-code")
        assert json.loads(cfg.read_text()).get("hooks", {}).get("PreToolUse", []) == [], cfg.read_text()
        assert "REGISTERED claude-code: PreToolUse/pre_tool_use.py" not in r.stdout, r.stdout
        assert str(root / "claude-code" / "pre_tool_use.py") in r.stdout and "PENDING" in r.stdout, r.stdout
        # #1779 review P2: a registrar that could create <root>/<member> is the proof the account
        # can write there. It is the root-run install's to make.
        assert not (root / "claude-code").exists()
        new = _root_install(root, "claude-code", "pre_tool_use.py", "witness.py")
        r2 = _run_rooted(tmp, plugins, root, "--member", "claude-code")
        assert r2.returncode == 0 and _commands(cfg, "PreToolUse") == ["python3 " + str(new / "pre_tool_use.py")], r2.stdout


def test_hooks_root_the_account_can_write_is_refused_and_nothing_changes():
    # #1779 review P2, with the REAL check: this temp root is owned by the user running the test,
    # who also owns the harness config. That is exactly a root that protects nothing.
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, cfg, root = _hooks_root_fixture(tmp)
        cfg.write_text("{}")
        _install(tmp, "claude-code", "pre_tool_use.py", "witness.py")
        assert _run(tmp, plugins, "--member", "claude-code").returncode == 0
        _root_install(root, "claude-code", "pre_tool_use.py", "witness.py")
        before = cfg.read_bytes()
        r = _run_rooted(tmp, plugins, root, "--member", "claude-code", protected=False)
        assert r.returncode != 0 and "is not out of this account's reach" in r.stdout, r.stdout
        assert cfg.read_bytes() == before
        # the subprocess path agrees (no in-process seam involved)
        r2 = _run(tmp, plugins, "--member", "claude-code", env={"HESTIA_HOOKS_ROOT": str(root)})
        assert r2.returncode != 0 and "is not out of this account's reach" in r2.stdout + r2.stderr
        assert cfg.read_bytes() == before


def test_hooks_root_protection_reads_ownership_mode_and_every_ancestor():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        me, other = os.geteuid(), os.geteuid() + 12345
        root = tmp / "opt" / "hestia" / "hooks"
        dest = root / "claude-code"
        dest.mkdir(parents=True)
        gate = dest / "pre_tool_use.py"
        gate.write_text("#\n")
        for p in (tmp / "opt" / "hestia", root, dest):
            os.chmod(p, 0o755)
        os.chmod(gate, 0o644)
        # Owned by someone else (as seen from `other`), no group/other write: out of reach.
        assert RM.hooks_root_unprotected(str(root), str(dest), [str(gate)], other) == []
        # The owner can always change it.
        assert str(gate) in RM.hooks_root_unprotected(str(root), str(dest), [str(gate)], me)
        # Group- or other-writable is within reach whoever owns it, at ANY level.
        os.chmod(root, 0o775)
        assert RM.hooks_root_unprotected(str(root), str(dest), [str(gate)], other) == [str(root)]
        os.chmod(root, 0o755)
        os.chmod(tmp / "opt" / "hestia", 0o757)       # the root's PARENT: rename `hooks` away
        assert RM.hooks_root_unprotected(str(root), str(dest), [str(gate)], other) == [str(tmp / "opt" / "hestia")]
        os.chmod(tmp / "opt" / "hestia", 0o755)
        # A path that does not exist yet is answered for by its nearest existing ancestor.
        missing = root / "codex"
        os.chmod(root, 0o777)
        assert RM.hooks_root_unprotected(str(root), str(missing), [str(missing / "x.py")], other) == [str(root)]


def test_hooks_root_leaves_a_foreign_gate_line_foreign():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, cfg, root = _hooks_root_fixture(tmp)
        foreign = {"hooks": {"PreToolUse": [{"matcher": ".*", "hooks": [
            {"type": "command", "command": "python3 /somewhere/else/pre_tool_use.py", "timeout": 15}]}]}}
        cfg.write_text(json.dumps(foreign))
        _root_install(root, "claude-code", "pre_tool_use.py", "witness.py")
        r = _run_rooted(tmp, plugins, root, "--member", "claude-code")
        assert _commands(cfg, "PreToolUse") == ["python3 /somewhere/else/pre_tool_use.py"]
        assert "FOREIGN claude-code: PreToolUse/pre_tool_use.py is registered at /somewhere/else/pre_tool_use.py" in r.stdout, r.stdout


def test_hooks_root_removal_takes_out_a_legacy_line_even_under_an_unprotected_root():
    # #1779 review: a legacy line must stay removable with the root set, and a host whose root
    # is misconfigured must still be able to unregister (removal skips the protection check).
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, cfg, root = _hooks_root_fixture(tmp)
        cfg.write_text("{}")
        legacy = _install(tmp, "claude-code", "pre_tool_use.py", "witness.py")
        assert _run(tmp, plugins, "--member", "claude-code").returncode == 0
        targets = [str(legacy / "pre_tool_use.py"), str(legacy / "witness.py")]
        r = _remove(tmp, plugins, "claude-code", targets, env={"HESTIA_HOOKS_ROOT": str(root)})
        result = json.loads(r.stdout)
        assert r.returncode == 0 and result["status"] == "unregistered", (r.returncode, r.stdout, r.stderr)
        assert _commands(cfg, "PreToolUse") == [] and _commands(cfg, "PostToolUse") == [], cfg.read_text()


def test_hooks_root_must_be_absolute_and_unset_changes_nothing():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, cfg, root = _hooks_root_fixture(tmp)
        cfg.write_text("{}")
        legacy = _install(tmp, "claude-code", "pre_tool_use.py", "witness.py")
        r = _run(tmp, plugins, "--member", "claude-code", env={"HESTIA_HOOKS_ROOT": "opt/hooks"})
        assert r.returncode != 0 and "HESTIA_HOOKS_ROOT" in r.stdout + r.stderr, r.stdout + r.stderr
        assert cfg.read_text() == "{}"
        r2 = _run(tmp, plugins, "--member", "claude-code", env={"HESTIA_HOOKS_ROOT": None})
        assert r2.returncode == 0, r2.stdout + r2.stderr
        assert _commands(cfg, "PreToolUse") == ["python3 " + str(legacy / "pre_tool_use.py")]


def test_hooks_root_as_a_flipped_link_registers_the_stable_name_not_the_build():
    # #1763 slice 2: the root install step makes /opt/hestia/hooks a link to hooks.builds/<build>
    # and flips it per release. A registration that carried the resolved build directory would
    # point at a pruned build after the next release.
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, cfg, root = _hooks_root_fixture(tmp)
        root.rmdir()
        build = tmp / "opt" / "hestia" / "hooks.builds" / "v0.4.0-rc.1"
        _root_install(build, "claude-code", "pre_tool_use.py", "witness.py")
        root.symlink_to("hooks.builds/v0.4.0-rc.1")
        cfg.write_text("{}")
        r = _run_rooted(tmp, plugins, root, "--member", "claude-code")
        assert r.returncode == 0, r.stdout
        assert _commands(cfg, "PreToolUse") == ["python3 " + str(root / "claude-code" / "pre_tool_use.py")], \
            _commands(cfg, "PreToolUse")
        assert "hooks.builds" not in cfg.read_text()


def test_hooks_root_link_owned_by_the_account_or_a_writable_build_parent_is_unprotected():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        me, other = os.geteuid(), os.geteuid() + 12345
        builds = tmp / "opt" / "hestia" / "hooks.builds"
        dest_real = builds / "b1" / "claude-code"
        dest_real.mkdir(parents=True)
        gate_real = dest_real / "pre_tool_use.py"
        gate_real.write_text("#\n")
        root = tmp / "opt" / "hestia" / "hooks"
        root.symlink_to("hooks.builds/b1")
        for q in (tmp / "opt" / "hestia", builds, builds / "b1", dest_real):
            os.chmod(q, 0o755)
        os.chmod(gate_real, 0o644)
        dest, gate = root / "claude-code", root / "claude-code" / "pre_tool_use.py"
        # The link is ours (the test's uid): seen from that uid, the link itself is in reach.
        assert str(root) in RM.hooks_root_unprotected(str(root), str(dest), [str(gate)], me)
        # From another account, nothing is in reach...
        assert RM.hooks_root_unprotected(str(root), str(dest), [str(gate)], other) == []
        # ...until the directory the builds sit in is writable: a build can be renamed away.
        os.chmod(builds, 0o777)
        assert RM.hooks_root_unprotected(str(root), str(dest), [str(gate)], other) == [str(builds)]
_ROOT_TPL_FAIL = {"hooks": {**_ROOT_TPL["hooks"],
                            "PostToolUseFailure": [{"matcher": ".*", "hooks": [{"type": "command",
              "command": "python3 @HESTIA_PLUGIN_ROOT@/claude-code/hooks/witness.py", "timeout": 10}]}]}}


def test_hooks_root_first_migration_registers_every_required_witness():
    # Review of #1779 (Nova): with a legacy PreToolUse + PostToolUse registration and a template that
    # also wants PostToolUseFailure, the first rooted run counted only the NEW root target as ours,
    # read its own legacy success witness as FOREIGN, printed UNCOVERED and left the failure witness
    # out until a second run. One run must register all three, at the root.
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, cfg, root = _hooks_root_fixture(tmp)
        cfg.write_text("{}")
        legacy = _install(tmp, "claude-code", "pre_tool_use.py", "witness.py")
        r0 = _run(tmp, plugins, "--member", "claude-code")
        assert r0.returncode == 0, r0.stdout + r0.stderr
        assert _commands(cfg, "PostToolUse") == ["python3 " + str(legacy / "witness.py")]
        assert "PostToolUseFailure" not in json.loads(cfg.read_text())["hooks"]
        (plugins / "claude-code" / "hooks" / "hooks.json").write_text(json.dumps(_ROOT_TPL_FAIL))
        new = _root_install(root, "claude-code", "pre_tool_use.py", "witness.py")
        r = _run_rooted(tmp, plugins, root, "--member", "claude-code")
        assert r.returncode == 0, r.stdout
        assert "UNCOVERED" not in r.stdout, r.stdout
        assert _commands(cfg, "PreToolUse") == ["python3 " + str(new / "pre_tool_use.py")], cfg.read_text()
        assert _commands(cfg, "PostToolUse") == ["python3 " + str(new / "witness.py")], cfg.read_text()
        assert _commands(cfg, "PostToolUseFailure") == ["python3 " + str(new / "witness.py")], cfg.read_text()


def test_hooks_root_a_genuinely_foreign_witness_still_leaves_the_failure_gap_visible():
    # Control for the test above: a success witness outside both the root and the declared dest is
    # foreign, and the rooted run must still say UNCOVERED rather than split the outcome lifecycle.
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, cfg, root = _hooks_root_fixture(tmp)
        (plugins / "claude-code" / "hooks" / "hooks.json").write_text(json.dumps(_ROOT_TPL_FAIL))
        cfg.write_text(json.dumps({"hooks": {"PostToolUse": [{"matcher": "*", "hooks": [
            {"type": "command", "command": "python3 /opt/foreign/witness.py", "timeout": 10}]}]}}))
        _root_install(root, "claude-code", "pre_tool_use.py", "witness.py")
        r = _run_rooted(tmp, plugins, root, "--member", "claude-code")
        assert r.returncode == 0, r.stdout
        assert "UNCOVERED claude-code: PostToolUseFailure/witness.py" in r.stdout, r.stdout
        assert "PostToolUseFailure" not in json.loads(cfg.read_text())["hooks"]


def test_hooks_root_default_removal_takes_the_registered_legacy_lines():
    # Review of #1779 (Nova): with a legacy-only registration and HESTIA_HOOKS_ROOT set, removal
    # with no --owned-target selected the template's root targets (not registered) and refused
    # (exit 7, nothing removed). With no list named it takes every owned line registered now.
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, cfg, root = _hooks_root_fixture(tmp)
        cfg.write_text("{}")
        _install(tmp, "claude-code", "pre_tool_use.py", "witness.py")
        assert _run(tmp, plugins, "--member", "claude-code").returncode == 0
        r = _run(tmp, plugins, "--remove", "--member", "claude-code", "--json",
                 env={"HESTIA_HOOKS_ROOT": str(root)})
        result = json.loads(r.stdout)
        assert r.returncode == 0 and result["status"] == "unregistered", (r.returncode, r.stdout, r.stderr)
        assert result["hooks_removed"] == 2, result
        assert _commands(cfg, "PreToolUse") == [] and _commands(cfg, "PostToolUse") == [], cfg.read_text()


def test_hooks_root_an_explicit_stale_target_list_still_refuses():
    # Control: an EXPLICIT --owned-target list keeps the strict stale-inventory check. Naming the
    # (owned but unregistered) root target refuses and writes nothing.
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, cfg, root = _hooks_root_fixture(tmp)
        cfg.write_text("{}")
        _install(tmp, "claude-code", "pre_tool_use.py", "witness.py")
        assert _run(tmp, plugins, "--member", "claude-code").returncode == 0
        before = cfg.read_bytes()
        stale = [str(root / "claude-code" / "pre_tool_use.py")]
        r = _remove(tmp, plugins, "claude-code", stale, env={"HESTIA_HOOKS_ROOT": str(root)})
        assert r.returncode == 7, (r.returncode, r.stdout, r.stderr)
        assert json.loads(r.stdout)["status"] == "refused", r.stdout
        assert cfg.read_bytes() == before


def _installer_resolved_rows(home: Path, expects: Path) -> list[str]:
    """The installer's canonical resolver, against a home: basename<TAB>path rows."""
    r = subprocess.run(
        [sys.executable, str(REPO / "tools" / "registration_resolver.py"), str(expects),
         "--home", str(home)],
        capture_output=True, text=True,
    )
    assert r.returncode == 0, (r.returncode, r.stdout, r.stderr)
    result = json.loads(r.stdout)
    assert result["complete"], result
    return [f"{target['basename']}\t{target['path']}" for target in result["targets"]]


def test_antigravity_witness_target_is_the_file_not_the_file_and_its_semicolon():
    """#1815: antigravity's witness line is `.../witness.py; printf '%s' '{}'`. A whitespace split
    read its target as `witness.py;`, so the plan named a file that never exists, install-members.sh
    keyed it under a basename no member file has, and the witness stayed PENDING on every deploy
    while the deploy summary said hooks=ok. Plan, register, and the installer's reader must all
    name `witness.py`."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = _plugins(tmp, members=("antigravity",))
        (tmp / ".gemini" / "config").mkdir(parents=True)
        r = _run(tmp, plugins, "--member", "antigravity", "--plan")
        assert r.returncode == 0, r.stdout + r.stderr
        rows = [ln.split("\t") for ln in r.stdout.splitlines() if ln.strip() and "\t" in ln]
        assert sorted(b for _, b, _ in rows) == ["pre_tool_use.py", "witness.py"], rows
        assert not any(t.endswith((";", "&", "|")) for _, _, t in rows), rows
        for _, b, t in rows:
            assert os.path.basename(t) == b, rows
            Path(t).parent.mkdir(parents=True, exist_ok=True)
            Path(t).write_text(f"# installed {b}\n")
        r = _run(tmp, plugins, "--member", "antigravity")
        assert r.returncode == 0, (r.returncode, r.stdout)
        assert "PENDING" not in r.stdout, r.stdout
        cfg = json.loads((tmp / ".gemini" / "config" / "hooks.json").read_text())
        post = [h["command"] for g in cfg["hooks"]["PostToolUse"] for h in g["hooks"]]
        assert len(post) == 1 and "/witness.py;" in post[0], post
        # the installer's canonical resolver must read the same registered target
        seen = dict(ln.split("\t") for ln in _installer_resolved_rows(tmp, plugins / "antigravity" / "expects.json"))
        assert set(seen) == {"pre_tool_use.py", "witness.py"}, seen
        assert seen["witness.py"] == dict((b, t) for _, b, t in rows)["witness.py"], seen


# ---- #1874: a harness retired fleet-wide by reviewed data (first case: gemini -> antigravity) ----
_GEMINI_FILES = ("before_tool.py", "witness.py", "observe.sh", "hydrate.sh")
_AGY_FILES = ("pre_tool_use.py", "witness.py")


def _shared_gemini_tree(tmp: Path, *, gemini=True, agy=True) -> tuple[Path, Path, Path]:
    """One ~/.gemini holding BOTH harnesses, each wired by the registrar itself while gemini was
    still a live member: gemini in ~/.gemini/settings.json (beside keys hestia does not own),
    antigravity in ~/.gemini/config/hooks.json. Then gemini's REAL manifest (with `retired`) is put
    in place, as the next deploy after #1874 lands sees it. -> (plugins, settings, hooks.json)."""
    plugins = tmp / "plugins"
    for m in ("gemini", "antigravity"):
        _copy_member(plugins, m)
    base = tmp / ".gemini"
    (base / "config").mkdir(parents=True)
    settings, agy_cfg = base / "settings.json", base / "config" / "hooks.json"
    settings.write_text(json.dumps({"security": {"auth": {"selectedType": "oauth-personal"}},
                                    "hooksConfig": {"enabled": True}}, indent=2) + "\n")
    for m, files, on in (("gemini", _GEMINI_FILES, gemini), ("antigravity", _AGY_FILES, agy)):
        if not on:
            continue
        dest = base / "hestia-plugins" / m / "hooks"
        dest.mkdir(parents=True)
        for f in files:
            (dest / f).write_text(f"# installed {m}/{f}\n")
        r = _run(tmp, plugins, "--member", m, env={"PATH": str(_empty_bin(tmp))})
        assert r.returncode == 0, (m, r.stdout + r.stderr)
    _copy_member(plugins, "gemini", keep_retired=True)
    assert "retired" in json.loads((plugins / "gemini" / "expects.json").read_text())
    return plugins, settings, agy_cfg


def _empty_bin(tmp: Path) -> Path:
    b = tmp / "bin"
    b.mkdir(exist_ok=True)
    return b


def _stub(bin_dir: Path, name: str, body: str = "exit 0\n") -> Path:
    p = bin_dir / name
    p.write_text("#!/bin/sh\n" + body)
    p.chmod(0o755)
    return p


def _owned_gemini(settings: Path, tmp: Path) -> list[str]:
    dest = str(tmp / ".gemini" / "hestia-plugins" / "gemini" / "hooks")
    hooks = json.loads(settings.read_text()).get("hooks") or {}
    return [r.target for r in RM.index_hooks(hooks, False) if r.target and r.target.startswith(dest + "/")]


def test_gemini_declares_its_retirement_in_favour_of_antigravity():
    """The data #1874 lands: gemini retired, replaced by antigravity, reasoned and referenced, and its
    plugin directory kept (history and reinstate stay possible)."""
    doc = json.loads((REPO / "plugins" / "gemini" / "expects.json").read_text())
    r = doc.get("retired")
    assert isinstance(r, dict), doc
    assert (r["date"], r["replaced_by"], r["ref"]) == ("2026-12-23", "antigravity", "#1874, #1746"), r
    assert r["reason"].strip() and r.get("binary") == "gemini", r
    got, bad = RM.retirement_of(doc, str(REPO / "plugins"), "gemini")
    assert bad is None and got == r, (got, bad)
    assert (REPO / "plugins" / "gemini" / "hooks" / "before_tool.py").is_file(), "plugins/gemini must not be deleted"
    assert "retired" not in json.loads((REPO / "plugins" / "antigravity" / "expects.json").read_text())


def test_retired_and_wired_is_unwired_and_the_shared_tree_neighbour_is_byte_identical():
    """Retired + still wired -> UNWIRED through the --remove path (owned lines only, backup of the exact
    bytes), every key hestia does not own kept, and antigravity's ~/.gemini/config/hooks.json in the
    same tree left BYTE-IDENTICAL. With no operator key the exact retire command is printed, in the form
    `hestia member --key K retire --key K ...` the CLI needs. A second run is a no-op."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, settings, agy_cfg = _shared_gemini_tree(tmp)
        assert len(_owned_gemini(settings, tmp)) == 5, settings.read_text()
        before_settings, before_agy = settings.read_bytes(), agy_cfg.read_bytes()
        r = _run(tmp, plugins, env={"PATH": str(_empty_bin(tmp)), "HESTIA_OPERATOR_KEY": None})
        out = r.stdout
        assert r.returncode == 0, (r.returncode, out + r.stderr)
        assert "UNWIRED gemini — retired 2026-12-23 (#1874, #1746), replaced by antigravity; removed 5 owned hook(s)" in out, out
        assert "REGISTERED gemini" not in out and "REWROTE gemini" not in out, out
        assert agy_cfg.read_bytes() == before_agy, "antigravity's hooks.json changed"
        assert _owned_gemini(settings, tmp) == [], settings.read_text()
        after = json.loads(settings.read_text())
        assert after["security"] == {"auth": {"selectedType": "oauth-personal"}} and after["hooksConfig"] == {"enabled": True}
        backups = list((tmp / ".gemini").glob(".settings.json.hestia-unregister.*"))
        assert len(backups) == 1 and backups[0].read_bytes() == before_settings, backups
        cmd = ("hestia member --key '<operator key>' retire --key '<operator key>' --reason "
               "'harness retired fleet-wide 2026-12-23: ")
        assert f"RETIRE-ID gemini: not retired locally: no operator key" in out and cmd in out, out
        assert "--ref '#1874, #1746' gemini" in out, out
        assert "UNGOVERNED" not in out and "NOT-WIRED" not in out, out
        snap = (settings.read_bytes(), agy_cfg.read_bytes())
        again = _run(tmp, plugins, env={"PATH": str(_empty_bin(tmp)), "HESTIA_OPERATOR_KEY": None})
        assert again.returncode == 0, again.stdout
        assert "RETIRED gemini — retired 2026-12-23 (#1874, #1746), replaced by antigravity; not wired here, nothing to unwire" in again.stdout, again.stdout
        assert "RETIRE-ID" not in again.stdout and "UNWIRED" not in again.stdout, again.stdout
        assert (settings.read_bytes(), agy_cfg.read_bytes()) == snap


def test_explicit_remove_of_gemini_leaves_antigravity_hooks_json_byte_identical():
    """The same shared-tree guarantee through the operator's own `--remove --member gemini`."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, settings, agy_cfg = _shared_gemini_tree(tmp)
        before = agy_cfg.read_bytes()
        r = _run(tmp, plugins, "--remove", "--member", "gemini", "--json")
        res = json.loads(r.stdout)
        assert r.returncode == 0 and res["status"] == "unregistered" and res["hooks_removed"] == 5, r.stdout
        assert agy_cfg.read_bytes() == before
        assert _owned_gemini(settings, tmp) == []


def test_retired_and_absent_is_a_no_op():
    """Retired + harness not on this host (no ~/.gemini): nothing is created, planned or written, and
    no replacement warning nags a host that never ran either harness."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins = tmp / "plugins"
        for m in ("gemini", "antigravity"):
            _copy_member(plugins, m, keep_retired=True)
        env = {"PATH": str(_empty_bin(tmp))}
        r = _run(tmp, plugins, env=env)
        assert r.returncode == 0, r.stdout + r.stderr
        assert "RETIRED gemini — retired 2026-12-23 (#1874, #1746), replaced by antigravity;" in r.stdout, r.stdout
        assert "harness not on this host" in r.stdout, r.stdout
        for bad in ("UNWIRED", "UNGOVERNED", "NOT-WIRED", "RETIRE-ID", "REGISTERED gemini"):
            assert bad not in r.stdout, (bad, r.stdout)
        assert not (tmp / ".gemini").exists()
        p = _run(tmp, plugins, "--plan", env=env)
        assert p.returncode == 0 and "gemini" not in p.stdout, p.stdout


def test_retired_but_binary_on_path_warns_ungoverned():
    """Retired + its binary still on PATH: the deploy says loudly that it runs with no gate, and names
    the remedy. Exit stays 0 (a warning, not a failed deploy)."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, settings, agy_cfg = _shared_gemini_tree(tmp)
        gem = _stub(_empty_bin(tmp), "gemini")
        r = _run(tmp, plugins, env={"PATH": str(_empty_bin(tmp)), "HESTIA_OPERATOR_KEY": None})
        assert r.returncode == 0, r.stdout + r.stderr
        assert f"UNGOVERNED gemini: the retired harness's binary is still on PATH at {gem}" in r.stdout, r.stdout
        assert "NO hestia gate. Uninstall it and use antigravity" in r.stdout, r.stdout
        # and on a later run, already unwired, it still warns
        again = _run(tmp, plugins, env={"PATH": str(_empty_bin(tmp))})
        assert "UNGOVERNED gemini" in again.stdout and "nothing to unwire" in again.stdout, again.stdout


def test_retired_with_the_replacement_unwired_warns_not_wired():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, settings, agy_cfg = _shared_gemini_tree(tmp, agy=False)
        r = _run(tmp, plugins, "--member", "gemini", env={"PATH": str(_empty_bin(tmp)), "HESTIA_OPERATOR_KEY": None})
        assert r.returncode == 0, r.stdout + r.stderr
        assert "UNWIRED gemini" in r.stdout, r.stdout
        assert "NOT-WIRED antigravity: gemini is retired in favour of antigravity, which is not wired on this host" in r.stdout, r.stdout
        ok, why = RM.member_wired("antigravity", str(plugins), str(tmp), {"HESTIA_HOME": _hh(tmp)})
        assert not ok, why


def test_the_run_that_unwires_retires_the_id_locally_when_an_operator_key_is_named():
    """HESTIA_OPERATOR_KEY (the CLI's own variable) names a key file and `hestia` is on PATH: the run
    that unwired gemini runs the retire once, with --key on parent and subcommand. Its refusal (the
    daemon's recently-active guard) is reported with the command, and never fails the deploy."""
    for answer, want in (("echo \"retired 'gemini' (operator session as op)\"\nexit 0\n", "RETIRED-ID gemini: retired locally"),
                         ("echo 'the daemon refused (409 Conflict): acted recently' >&2\nexit 1\n",
                          "RETIRE-ID gemini: the local retirement did not go through")):
        with tempfile.TemporaryDirectory() as d:
            tmp = Path(d)
            plugins, settings, agy_cfg = _shared_gemini_tree(tmp)
            log = tmp / "argv.log"
            _stub(_empty_bin(tmp), "hestia", f'for a in "$@"; do printf "%s\\n" "$a"; done > {log}\n' + answer)
            key = tmp / "operator.key"
            key.write_text("{}")
            r = _run(tmp, plugins, env={"PATH": str(_empty_bin(tmp)), "HESTIA_OPERATOR_KEY": str(key)})
            assert r.returncode == 0, r.stdout + r.stderr
            assert want in r.stdout, r.stdout
            argv = log.read_text().splitlines()
            assert argv[:6] == ["member", "--key", str(key), "retire", "--key", str(key)], argv
            assert argv[-3:] == ["--ref", "#1874, #1746", "gemini"], argv
            assert argv[6] == "--reason" and argv[7].startswith("harness retired fleet-wide 2026-12-23: "), argv
            log.unlink()
            again = _run(tmp, plugins, env={"PATH": str(_empty_bin(tmp)), "HESTIA_OPERATOR_KEY": str(key)})
            assert not log.exists(), "the id was retired again on a run that unwired nothing"
            assert "RETIRE" not in again.stdout.replace("RETIRED gemini", ""), again.stdout


def test_a_malformed_retirement_refuses_and_touches_nothing():
    for bad in (True, {"date": "2026-12-23", "reason": "x"}, {"date": "soon", "reason": "x", "ref": "y"},
                {"date": "2026-12-23", "reason": "x", "ref": "y", "replaced_by": "gemini"},
                {"date": "2026-12-23", "reason": "x", "ref": "y", "replaced_by": "nosuch"},
                {"date": "2026-12-23", "reason": "x", "ref": "y", "binary": "/usr/bin/gemini"}):
        with tempfile.TemporaryDirectory() as d:
            tmp = Path(d)
            plugins, settings, agy_cfg = _shared_gemini_tree(tmp)
            doc = json.loads((plugins / "gemini" / "expects.json").read_text())
            doc["retired"] = bad
            (plugins / "gemini" / "expects.json").write_text(json.dumps(doc))
            before = settings.read_bytes()
            r = _run(tmp, plugins, env={"PATH": str(_empty_bin(tmp))})
            assert r.returncode == 7, (bad, r.returncode, r.stdout)
            assert "REFUSED gemini — malformed retirement in expects.json" in r.stdout, (bad, r.stdout)
            assert settings.read_bytes() == before, bad
            assert RM.reconciled_commands(str(plugins / "gemini"), str(tmp), {"HESTIA_HOME": _hh(tmp)})[0] == "refused"


def test_the_preflight_reads_a_retired_member_as_absent():
    """deploy/from-main/gate-preflight.py probes what the install WILL register: nothing, for a retired
    member, even while its old line is still on disk."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        plugins, settings, agy_cfg = _shared_gemini_tree(tmp)
        st, cmds, why = RM.reconciled_commands(str(plugins / "gemini"), str(tmp), {"HESTIA_HOME": _hh(tmp)})
        assert (st, cmds) == ("absent", []) and "retired 2026-12-23" in why, (st, cmds, why)
        st, cmds, _ = RM.reconciled_commands(str(plugins / "antigravity"), str(tmp), {"HESTIA_HOME": _hh(tmp)})
        assert st == "ok" and cmds, (st, cmds)


#: The installer the end-to-end tests run (the governed half of #1874 lands in it).
INSTALL_MEMBERS = REPO / "deploy" / "install-members.sh"


def test_install_members_never_installs_a_retired_member_and_unwires_it():
    """#1874 end to end, one HOME holding both harnesses in ~/.gemini: gemini still wired from
    before its retirement, antigravity's config dir present. The installer names gemini RETIRED and
    installs nothing of it, installs and registers antigravity, the REGISTER step unwires gemini and
    leaves no gemini row in the authority file, and the warnings (binary still on PATH, the retire
    command for want of an operator key) reach stderr. A second run changes nothing."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        root = tmp / "repo"
        (root / "deploy").mkdir(parents=True)
        shutil.copy(INSTALL_MEMBERS, root / "deploy" / "install-members.sh")
        shutil.copy(SCRIPT, root / "deploy" / "register-members.py")
        (root / "tools").mkdir()
        shutil.copy(REPO / "tools" / "registration_resolver.py", root / "tools" / "registration_resolver.py")
        shutil.copytree(REPO / "plugins" / "_shared", root / "plugins" / "_shared")
        shutil.copytree(REPO / "plugins" / "member-mesh", root / "plugins" / "member-mesh",
                        ignore=shutil.ignore_patterns("__pycache__", "tests"))
        for m in ("gemini", "antigravity"):
            shutil.copytree(REPO / "plugins" / m, root / "plugins" / m,
                            ignore=shutil.ignore_patterns("__pycache__", "test_*.py", "tests"))
        assert "retired" in json.loads((root / "plugins" / "gemini" / "expects.json").read_text())
        home = tmp / "home"
        (home / ".gemini" / "config").mkdir(parents=True)
        settings = home / ".gemini" / "settings.json"
        settings.write_text(json.dumps({"hooksConfig": {"enabled": True}}, indent=2) + "\n")
        # gemini, wired the way the deploy wired it while it was a live member
        pre = tmp / "pre-plugins"
        _copy_member(pre, "gemini")
        gdest = home / ".gemini" / "hestia-plugins" / "gemini" / "hooks"
        gdest.mkdir(parents=True)
        for f in _GEMINI_FILES:
            (gdest / f).write_text(f"# installed gemini/{f}\n")
        r = _run(home, pre, "--member", "gemini", env={"HESTIA_HOME": str(tmp / "hestia-home")})
        assert r.returncode == 0 and len(_owned_gemini(settings, home)) == 5, r.stdout + settings.read_text()
        stub = tmp / "bin"
        stub.mkdir()
        _stub(stub, "gemini")
        env = {k: v for k, v in os.environ.items() if k not in _SESSION_KEYS + ("HESTIA_OPERATOR_KEY",)}
        env.update(HOME=str(home), HESTIA_HOME=str(tmp / "hestia-home"), PATH=f"{stub}:{env.get('PATH', '')}")
        p = subprocess.run(["bash", str(root / "deploy" / "install-members.sh")], capture_output=True, text=True, env=env)
        out, err = p.stdout, p.stderr
        assert p.returncode == 0 and "FATAL" not in out + err, (out + err)[-4000:]
        assert "RETIRED gemini — retired 2026-12-23 (#1874, #1746), replaced by antigravity; not installed" in out, out[-3000:]
        assert "MEMBER gemini" not in out and "plan  gemini" not in out, out[-3000:]
        assert "MEMBER antigravity" in out and "REGISTERED antigravity" in out, out[-3000:]
        assert "UNWIRED gemini — retired 2026-12-23" in out, out[-3000:]
        assert _owned_gemini(settings, home) == [], settings.read_text()
        agy = json.loads((home / ".gemini" / "config" / "hooks.json").read_text())
        assert "hestia-plugins/antigravity/hooks/pre_tool_use.py" in json.dumps(agy), agy
        assert "WARN: UNGOVERNED gemini: the retired harness's binary is still on PATH" in err, err[-3000:]
        assert "WARN: RETIRE-ID gemini: not retired locally: no operator key" in err, err[-3000:]
        assert "NOT-WIRED" not in out + err, (out + err)[-3000:]
        auth = json.loads((tmp / "hestia-home" / "current-build.json").read_text())
        assert sorted(m["member"] for m in auth["members"]) == ["antigravity"], auth["members"]
        snap = (settings.read_bytes(), (home / ".gemini" / "config" / "hooks.json").read_bytes())
        p2 = subprocess.run(["bash", str(root / "deploy" / "install-members.sh")], capture_output=True, text=True, env=env)
        assert p2.returncode == 0, (p2.stdout + p2.stderr)[-3000:]
        assert "nothing to unwire" in p2.stdout and "RETIRE-ID" not in p2.stdout + p2.stderr, p2.stdout[-3000:]
        assert snap == (settings.read_bytes(), (home / ".gemini" / "config" / "hooks.json").read_bytes())


def test_install_members_refuses_a_malformed_retirement_before_any_write():
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        root, home, env = _e2e_root(tmp)
        exp =root / "plugins" / "claude-code" / "expects.json"
        doc = json.loads(exp.read_text())
        doc["retired"] = {"date": "someday", "reason": "x", "ref": "y"}
        exp.write_text(json.dumps(doc))
        p = subprocess.run(["bash", str(root / "deploy" / "install-members.sh")], capture_output=True, text=True, env=env)
        assert p.returncode != 0, (p.stdout + p.stderr)[-2000:]
        assert "FATAL: claude-code: malformed retirement in expects.json: `retired.date`" in p.stderr, p.stderr[-2000:]
        assert not (home / ".claude" / "hooks").exists() and not (home / ".claude" / "settings.json").exists()


TESTS = [
    test_install_members_never_installs_a_retired_member_and_unwires_it,
    test_install_members_refuses_a_malformed_retirement_before_any_write,
    test_gemini_declares_its_retirement_in_favour_of_antigravity,
    test_retired_and_wired_is_unwired_and_the_shared_tree_neighbour_is_byte_identical,
    test_explicit_remove_of_gemini_leaves_antigravity_hooks_json_byte_identical,
    test_retired_and_absent_is_a_no_op,
    test_retired_but_binary_on_path_warns_ungoverned,
    test_retired_with_the_replacement_unwired_warns_not_wired,
    test_the_run_that_unwires_retires_the_id_locally_when_an_operator_key_is_named,
    test_a_malformed_retirement_refuses_and_touches_nothing,
    test_the_preflight_reads_a_retired_member_as_absent,
    test_unregistration_removes_only_owned_json_hooks_and_backs_up_the_exact_bytes,
    test_unregistration_refuses_a_named_target_the_template_does_not_own,
    test_unregistration_proves_nested_and_flat_toml_and_preserves_foreign_hooks,
    test_unregistration_refuses_a_stale_target_set_and_dry_run_writes_nothing,
    test_unregistration_refuses_to_overwrite_an_intervening_edit_and_backup_keeps_bytes,
    test_unregistration_lock_timeout_leaves_config_and_backup_untouched,
    test_thor_case_registers_only_the_missing_witness,
    test_kimi_flat_layout_registers_the_failure_witness_and_reconciles_owned_lines,
    test_ensure_adds_the_feature_flag_when_absent,
    test_json_member_merges_without_disturbing_other_keys,
    test_foreign_success_witness_leaves_failure_gap_visible,
    test_owned_and_foreign_success_witnesses_do_not_suppress_failure_registration,
    test_daemon_shaped_outcome_witness_is_not_reported_uncovered,
    test_foreign_failure_witness_is_coverage_not_an_uncovered_seat,
    test_codex_success_only_template_does_not_invent_a_failure_gap,
    test_a_harness_not_on_this_host_is_not_minted,
    test_unrendered_placeholder_refuses,
    test_dry_run_writes_nothing,
    test_workspace_placeholder_renders_from_env_or_drops,
    test_a_member_without_a_template_is_named_as_still_a_hand_edit,
    test_a_failed_write_restores_what_this_run_read_not_the_first_backup,
    test_a_write_keeps_the_config_file_mode,
    test_claude_code_template_registers_the_gate_and_law_inject_beside_an_existing_witness,
    test_claude_code_template_on_an_empty_settings_registers_every_hook_once_installed,
    test_a_target_not_on_disk_is_pending_never_registered,
    test_plan_names_every_hook_to_add_with_its_target,
    test_a_read_only_gate_is_narrow_when_foreign_and_widened_when_owned,
    test_an_owned_hook_sharing_a_group_is_moved_never_the_foreign_hooks_matcher,
    test_a_foreign_hook_without_a_command_keeps_its_group_and_matcher,
    test_a_narrow_toml_matcher_is_read_from_its_group,
    test_an_inline_comment_on_a_narrow_toml_matcher_is_still_narrow,
    test_the_fallback_line_scan_cannot_widen_a_matcher,
    test_quoted_keys_are_read_through_the_fallback_path,
    test_the_fallback_refuses_toml_it_cannot_verify,
    test_the_left_behind_repair_also_works_through_the_fallback,
    test_a_narrow_kimi_flat_matcher_is_narrow_in_both_readers,
    test_escaped_toml_spellings_are_decoded_or_refused,
    test_the_strict_decoder_agrees_with_tomllib,
    test_mixed_installed_and_missing_targets_exit_pending,
    test_the_hooks_dir_it_registers_into_is_made,
    test_a_host_already_left_registered_without_the_dir_repairs,
    test_install_publishes_hestia_home_as_an_exact_path,
    test_install_without_a_bashrc_does_not_create_one,
    test_install_publishes_to_the_live_session_on_darwin_and_linux,
    test_install_without_the_seam_never_touches_a_session_manager,
    test_install_refuses_a_home_path_with_shell_special_characters,
    test_covers,
    test_install_members_end_to_end_in_an_isolated_home,
    test_mesh_runtime_loss_refuses_a_local_tuning_and_upgrades_a_banner_only_copy,
    test_mesh_runtime_refuses_unsafe_names_and_symlinks_before_any_write,
    test_mesh_runtime_refuses_ambiguous_duplicate_hook_targets,
    test_install_members_reports_a_foreign_narrow_gate_and_widens_an_owned_one,
    test_install_names_the_seat_document_step_and_never_fails_on_it,
    test_a_short_registered_timeout_is_reconciled_in_every_reader,
    test_raise_timeouts_is_an_accepted_no_op_and_the_reconcile_lowers_too,
    test_an_untimed_registration_gains_one_and_an_inert_override_is_removed,
    test_the_reconcile_on_real_shaped_configs_of_all_four_harnesses,
    test_the_two_toml_readers_write_the_same_bytes,
    test_dry_run_reports_every_rewrite_and_writes_nothing,
    test_hestia_home_unset_refuses_every_templated_member_and_writes_nothing,
    test_hestia_home_renders_as_an_absolute_resolved_path,
    test_a_failed_write_of_a_rewrite_restores_what_this_run_read,
    test_a_rewrite_the_text_cannot_place_is_refused_not_guessed,
    test_reconciled_commands_is_the_line_the_install_will_write,
    test_the_launch_role_is_a_pass_through_with_the_members_declared_default,
    test_codex_hydrate_is_pointed_at_the_plugin_source_where_its_seed_lives,
    test_shipped_templates_render_the_locator_onto_gate_and_witness,
    test_shipped_claude_template_registers_the_disposition_reader,
    test_the_reconcile_adds_the_disposition_reader_to_a_host_that_lacks_it,
    test_shipped_member_templates_register_the_mesh_pair_pinned,
    test_an_unwritable_config_dir_is_a_refusal_with_json_and_the_shell_command_not_eof,
    test_an_unwritable_config_dir_refuses_a_registration_too,
    test_an_oserror_after_the_write_says_the_file_changed,
    test_an_unexpected_error_in_a_removal_still_answers_in_json,
    test_hooks_root_moves_an_owned_gate_line_and_leaves_exactly_one_gate,
    test_hooks_root_keeps_a_working_legacy_gate_until_the_root_file_is_installed,
    test_hooks_root_moves_one_hook_and_keeps_the_other_when_only_one_file_is_installed,
    test_hooks_root_registers_a_fresh_account_under_the_root_only,
    test_hooks_root_never_registers_a_missing_gate_and_never_creates_the_directory,
    test_hooks_root_the_account_can_write_is_refused_and_nothing_changes,
    test_hooks_root_protection_reads_ownership_mode_and_every_ancestor,
    test_hooks_root_leaves_a_foreign_gate_line_foreign,
    test_hooks_root_removal_takes_out_a_legacy_line_even_under_an_unprotected_root,
    test_hooks_root_must_be_absolute_and_unset_changes_nothing,
    test_hooks_root_as_a_flipped_link_registers_the_stable_name_not_the_build,
    test_hooks_root_link_owned_by_the_account_or_a_writable_build_parent_is_unprotected,
    test_hooks_root_first_migration_registers_every_required_witness,
    test_hooks_root_a_genuinely_foreign_witness_still_leaves_the_failure_gap_visible,
    test_hooks_root_default_removal_takes_the_registered_legacy_lines,
    test_hooks_root_an_explicit_stale_target_list_still_refuses,
    test_antigravity_witness_target_is_the_file_not_the_file_and_its_semicolon,
]



if __name__ == "__main__":
    # the explicit list is compared against what the module defines, so a test added and not listed is
    # RED here rather than a silently smaller run (tools/ci_selfexec_test.py, the idiom from claimable_test)
    defined = {k for k in globals() if k.startswith("test_")}
    listed = {t.__name__ for t in TESTS}
    if defined != listed:
        print(f"TESTS list is stale: defined-not-listed {sorted(defined - listed)}, listed-not-defined {sorted(listed - defined)}")
        sys.exit(1)
    failed = 0
    for t in TESTS:
        try:
            t()
            print(f"ok    {t.__name__}")
        except AssertionError as e:
            failed += 1
            print(f"FAIL  {t.__name__}: {e}")
    print(f"{len(TESTS) - failed}/{len(TESTS)} passed")
    sys.exit(1 if failed else 0)
