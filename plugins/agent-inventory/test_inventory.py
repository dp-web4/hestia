#!/usr/bin/env python3
"""Tests for the owner-scoped `governed` demotion (inventory.py).

WHY THESE EXIST AND NOT OTHERS. The split between MISWIRED (ours or unattributable —
demotes) and MISWIRED-3P (positively a stranger's — loud, never demotes) has one failure
mode that matters and it is SILENT: if an unrecognised dead gate is filed as third-party,
`governed` stays true while hestia's enforcement is gone (kimi-code, id=133 §2). The case
that must never regress is therefore case D — a dead gate with no marker either way — and
it is the one the live filesystem can no longer produce.

Which is the second reason this file exists. The split was written against a real
MISWIRED on CBP: `ruvector/.claude/settings.json` pointing at a devcontainer path.
(Historical: that fix was later REVERTED — ruvector is a fork of external work and was not
ours to rewrite — and the clone has since been deleted, so the case no longer exists on any
live filesystem. The fixtures below preserve it precisely because the world moved on.)
The config changed between the baseline run and the verification run, so the live evidence
for the change disappeared while the change was being made. A verdict this load-bearing cannot be checked by "run it and look
at today's machine" — today's machine is edited by other members mid-session.

Run: python3 test_inventory.py     (no pytest; exit 1 on failure)
"""
from __future__ import annotations

import json
import os
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET
from pathlib import Path

import inventory

FAILS: list[str] = []


# Hook providers are agent-atlas data (agent-atlas/hooks/*/descriptor.md). The suite runs without
# an atlas checkout, so it carries the descriptors it relies on -- claude-flow's match_paths are the
# ones agent-atlas/hooks/claude-flow/descriptor.md declares. test_hook_providers_load_from_the_atlas
# exercises the real loader against a temporary hooks/ directory.
FIXTURE_PROVIDERS = [
    {"provider": "hestia", "kind": "hook-provider", "match": "provenance", "can_block": True,
     "gate_events": ["PreToolUse", "BeforeTool"]},
    {"provider": "claude-flow", "kind": "hook-provider", "match": "paths",
     "match_paths": ["*claude-flow*", "*/hook-handler.cjs", "*/auto-memory-hook.mjs", "*ruv-swarm*"],
     "can_block": "unknown", "gate_events": "unknown"},   # unassessed, as the atlas says
]
inventory._HOOK_PROVIDERS = FIXTURE_PROVIDERS


def own(*paths) -> None:
    """Declare fixture files hestia's the way a real machine does: as installed paths
    (what expects.json declares). Ownership is provenance, never a file's text."""
    inventory._PROVENANCE = {"declared": {os.path.realpath(str(x)) for x in paths},
                             "deployed": set(), "plugins_root": "", "shipped": set()}


def check(name: str, got, want) -> None:
    if got != want:
        FAILS.append(f"{name}: got {got!r}, want {want!r}")


# --- unit: attribution ------------------------------------------------------------
# Ownership is decided once, where the evidence is. `is_hestia` arrives pre-computed
# because for a MISSING target the content cannot be asked and the caller is the only
# place that could still read a live sibling target.
def test_attribute():
    check("hestia by flag",
          inventory.attribute("node /x/y.js", ["/x/y.js"], True)[0], "hestia")
    check("3p by command marker",
          inventory.attribute("npx claude-flow@alpha hooks pre-command", [], False)[0],
          "third-party")
    check("3p by target marker",
          inventory.attribute("node /w/.claude/helpers/hook-handler.cjs pre-bash",
                              ["/w/.claude/helpers/hook-handler.cjs"], False)[0],
          "third-party")
    # The default, and the whole point: a stranger we have never heard of is treated as
    # ours. Erring toward innocence is what makes a gate failure silent.
    check("unknown name is unattributable, not third-party",
          inventory.attribute("node /w/.claude/helpers/mystery-tool.js", [], False)[0],
          "unattributable")
    # Evidence rides with the verdict — a bare "third-party" nobody can audit is the
    # allowlist drifting in the dark.
    check("3p carries which marker matched",
          "claude-flow" in inventory.attribute("npx claude-flow hooks", [], False)[1],
          True)


# --- unit: tag matching -----------------------------------------------------------
# `startswith("MISWIRED")` also matches "MISWIRED-3P" — i.e. the naive predicate would
# have re-created the exact demotion the split removes, silently and in both consumers.
def test_has_tag():
    findings = ["MISWIRED-3P: PreToolUse enabled, target does not exist (owner: ...)",
                "DEAD_HOOK: Stop enabled, target does not exist (owner: ...)",
                "FRAGILE: hook target on the 9p mount"]
    check("3P does not match MISWIRED", inventory.has_tag(findings, "MISWIRED"), False)
    check("3P matches its own tag", inventory.has_tag(findings, "MISWIRED-3P"), True)
    check("MISWIRED matches itself",
          inventory.has_tag(["MISWIRED: x"], "MISWIRED"), True)


# --- integration: the verdict -----------------------------------------------------
class _FakeRegistry:
    """The registry seam, stubbed at the object rather than at its callers.

    `claude-code` is present and declares the roles; everything else is absent — which is
    also the production shape, since B is read from `origin/main` and most atlas ids name
    no plugin dir at all.
    """

    source = "origin/main"
    ref = "test"
    degraded = None

    def __init__(self, declared: dict):
        self._declared = declared

    def has(self, plugin_dir: str) -> bool:
        return plugin_dir == "claude-code"

    def harnesses(self) -> list[str]:
        return ["claude-code"]

    def expects(self, plugin_dir: str) -> dict:
        return dict(self._declared) if self.has(plugin_dir) else {}


def build(tmp: Path, extra_hooks: list[tuple[str, str]], *,
          post_command: str | None = None, declared: dict | None = None,
          projection: bool = True, home_env: bool = True) -> dict:
    """One agent record, from a config holding a LIVE hestia gate plus `extra_hooks`.

    The live gate is the control: every case below is governed-but-for the extra hook,
    so a difference in `governed` is attributable to the extra hook and nothing else.
    """
    gate = tmp / "hestia-gate.py"          # named so owned_by_hestia sees it by path...
    gate.write_text("# hestia gate\nimport os, sys\nENDPOINT = os.environ.get('HESTIA_ENDPOINT')\n")
    witness = tmp / "witness.py"           # ...and this one only by content, as deployed
    witness.write_text("# hestia witness\nfrom hestia_client import hestia_begin_action\n")
    hooks: dict[str, list] = {
        "PreToolUse": [{"hooks": [{"type": "command", "command": f"python3 {gate}"}]}],
        "PostToolUse": [{"hooks": [{"type": "command",
                                    "command": post_command or f"python3 {witness}"}]}],
    }
    for event, command in extra_hooks:
        hooks.setdefault(event, []).append(
            {"hooks": [{"type": "command", "command": command}]})
    cfg = tmp / "settings.json"
    cfg.write_text(json.dumps({"hooks": hooks}))

    plugins = tmp / "plugins"
    (plugins / "claude-code").mkdir(parents=True, exist_ok=True)
    orig = (inventory.PLUGINS, inventory.config_scopes,
            inventory.real_executable, inventory.REGISTRY)
    inventory.PLUGINS = plugins
    inventory.config_scopes = lambda dirnames: [(cfg, None, "user")]
    inventory.real_executable = lambda exes, roots: "/usr/bin/claude"
    # ONE seam, because `inspect` now asks the registry TWICE — `has()` for B
    # (plugin_available) and `expects()` for the roles — and patching only the second
    # leaves `REGISTRY is None`, whose `plugin_available = ... if REGISTRY else False`
    # reads as "no plugin exists" and demotes `governed` for a reason the case under test
    # has nothing to do with. That is how these tests failed when the registry landed:
    # every case went False, including the two controls, so the suite reported the split
    # broken when what had moved was the fixture. Stub the object, not the functions.
    inventory.REGISTRY = _FakeRegistry(
        declared if declared is not None
        else {"gate": ["PreToolUse"], "witness": ["PostToolUse"]})
    # The live fixture hooks at the tmp root (gate, witness, an observe.sh a case writes) are
    # hestia's by declared install path; the `gone/` ones are dead and must be judged by the
    # attribution rules, so they are NOT declared.
    own(gate, witness, *sorted(tmp.glob("*.sh")))
    # HERMETIC HESTIA_HOME (#1186): the witness check reads $HESTIA_HOME/seats/<member> + the projection
    # suffix. Without this the verdict would depend on whether the machine running the suite happens to
    # hold a real seat projection. Every case gets one unless it asks for none.
    home = tmp / "hestia-home"
    seats = home / "seats"
    seats.mkdir(parents=True, exist_ok=True)
    proj = seats / ("claude-code" + inventory.PROJECTION_SUFFIX)
    if projection:
        proj.write_text("# rendered seat projection (fixture)\n")
    elif proj.exists():
        proj.unlink()
    old_home = os.environ.get("HESTIA_HOME")
    if home_env:
        os.environ["HESTIA_HOME"] = str(home)
    else:
        os.environ.pop("HESTIA_HOME", None)
    try:
        return inventory.inspect("claude", [])
    finally:
        if old_home is None:
            os.environ.pop("HESTIA_HOME", None)
        else:
            os.environ["HESTIA_HOME"] = old_home
        inventory._PROVENANCE = None
        (inventory.PLUGINS, inventory.config_scopes,
         inventory.real_executable, inventory.REGISTRY) = orig


def test_verdict(tmp: Path):
    # A. control — hestia wired, nothing dead.
    a = build(tmp, [])
    check("A governed", a["governed"], True)
    check("A not miswired", a["miswired"], False)
    check("A gate_wired", a["gate_wired"], True)

    # B. a stranger's dead gate. Still a finding, still fails open, still loud — but the
    # remedy is in a repo we do not own, so it must not pin the machine.
    b = build(tmp, [("PreToolUse", f"node {tmp}/gone/.claude/helpers/hook-handler.cjs x")])
    check("B governed despite 3p dead gate", b["governed"], True)
    check("B flagged 3p", b["miswired_3p"], True)
    check("B not miswired", b["miswired"], False)
    check("B classify: own bucket", inventory.classify([b])["miswired_3p"], ["claude"])
    check("B classify: not miswired", inventory.classify([b])["miswired"], [])
    # ...and not swallowed into another gap either: the 3p bucket is a separate `if`, so
    # a real hestia gap on the same agent still gets reported alongside it.
    check("B classify: not ungoverned", inventory.classify([b])["ungoverned"], [])

    # C. our own dead gate. The founding case; must demote.
    c = build(tmp, [("PreToolUse", f"python3 {tmp}/gone/hestia-gate.py")])
    check("C demoted", c["governed"], False)
    check("C miswired", c["miswired"], True)

    # D. THE REGRESSION kimi named. hestia's migrated gates live at nameless ext4 paths
    # (`~/.claude/hooks/pre_tool_use.py`) precisely so the path does not say "hestia" —
    # and once the file is deleted there is no content left to ask. If unattributable
    # meant "not ours", this exact deletion would read as governed with enforcement gone.
    d = build(tmp, [("PreToolUse", f"python3 {tmp}/gone/pre_tool_use.py")])
    check("D unattributable demotes", d["governed"], False)
    check("D miswired", d["miswired"], True)
    check("D not filed as 3p", d["miswired_3p"], False)

    # E. a dead NON-gate hook is still DEAD_HOOK regardless of owner — the split changes
    # which findings are fatal, not which findings exist.
    e = build(tmp, [("PostToolUse", f"node {tmp}/gone/hook-handler.cjs x")])
    check("E dead observer is not miswired", e["miswired"], False)
    check("E dead observer is not 3p-miswired", e["miswired_3p"], False)
    check("E dead observer still reported",
          inventory.has_tag(e["findings"], "DEAD_HOOK"), True)

    # F. #1186: the witness is registered and live, but the seat has NO rendered projection, so every act
    # returns config.unbacked, silently. Registration alone read green on codex and kimi for a day.
    f = build(tmp, [], projection=False)
    check("F unbacked witness is MISWIRED", f["miswired"], True)
    check("F unbacked witness demotes governed", f["governed"], False)
    check("F the finding names the missing projection",
          any("no seat projection" in x and "#1186" in x for x in f["findings"]), True)

    # G. the same seat WITH its projection is governed (the control for F).
    g = build(tmp, [], projection=True)
    check("G projection present: not miswired", g["miswired"], False)
    check("G projection present: governed", g["governed"], True)

    # H. kimi-code's #1187 review: the inventory resolves home as the witness does, with no ~/.hestia
    # fallback. HESTIA_HOME unset where the inventory runs is UNVERIFIABLE (an unknown), not a pass and not
    # MISWIRED, even with a projection sitting at ~/.hestia.
    h = build(tmp, [], projection=True, home_env=False)
    check("H unset home: not miswired", h["miswired"], False)
    check("H unset home: an UNVERIFIABLE finding",
          any(x.startswith("UNVERIFIABLE") and "HESTIA_HOME" in x for x in h["findings"]), True)
    check("H unset home: carried as an unknown", bool(h["unknown"]), True)
    check("H the finding names both operator acts",
          any("seed_seat_config.py --add-missing" in x and "install-members.sh" in x
              for x in h["findings"]), True)


# --- unit: where the atlas is, and what a descriptor says ---------------------------
# The atlas used to be one place, `<workspace>/agent-atlas/talk-to`, and the only way a
# machine had it was for someone to remember to clone it. McNugget ran two months on the
# narrower fallback because nobody had (measured 2026-09-19). The deploy now keeps its own
# pinned checkout and points the inventory at it; these pin the precedence that makes that
# safe -- explicit beats pinned beats default, and the default is unchanged.
def test_resolve_atlas():
    # No `tmp` parameter: pytest reads one as a fixture and errors before the body runs.
    with tempfile.TemporaryDirectory() as d:
        _resolve_atlas_cases(Path(d))


def _resolve_atlas_cases(tmp: Path):
    ws = tmp / "ws"
    saved = os.environ.pop("HESTIA_ATLAS_DIR", None)
    try:
        check("atlas: default is the workspace clone",
              inventory.resolve_atlas([], ws), (ws / "agent-atlas" / "talk-to", "workspace"))
        os.environ["HESTIA_ATLAS_DIR"] = str(tmp / "pinned")
        check("atlas: the deploy's pin wins over the default",
              inventory.resolve_atlas([], ws), (tmp / "pinned", "env"))
        check("atlas: --atlas X beats the pin",
              inventory.resolve_atlas(["--atlas", str(tmp / "cli")], ws), (tmp / "cli", "argv"))
        check("atlas: --atlas=X beats the pin",
              inventory.resolve_atlas(["--brief", f"--atlas={tmp / 'cli'}"], ws),
              (tmp / "cli", "argv"))
        # An empty pin is what a unit template with an unfilled placeholder produces
        # (`Environment=HESTIA_ATLAS_DIR=`). Path("") is the CURRENT DIRECTORY, so treating
        # it as set would enumerate whatever the trigger happened to be standing in.
        os.environ["HESTIA_ATLAS_DIR"] = ""
        check("atlas: an EMPTY pin is no pin, not the current directory",
              inventory.resolve_atlas([], ws), (ws / "agent-atlas" / "talk-to", "workspace"))
    finally:
        os.environ.pop("HESTIA_ATLAS_DIR", None)
        if saved is not None:
            os.environ["HESTIA_ATLAS_DIR"] = saved


# `fails_open` is the field a caller ACTS on: a gate that assumes fail-open mis-gates the
# five harnesses that fail closed. So both failure directions matter -- a missing descriptor
# must not yield a default, and a malformed one must not raise and take the whole inventory
# down from inside a SessionStart hook.
def test_atlas_frontmatter():
    with tempfile.TemporaryDirectory() as d:
        _atlas_frontmatter_cases(Path(d))


def _atlas_frontmatter_cases(tmp: Path):
    atlas = tmp / "atlas"
    good = atlas / "goodone"
    good.mkdir(parents=True)
    (good / "descriptor.md").write_text(
        "---\nharness: Good One\nvendor: Acme\nblocking_capable: true\n"
        "blocking_events: [PreToolUse, Stop]\nfails_open: false\nfidelity: documented\n"
        "sources:\n  - https://example.invalid/docs\nnot_a_field: nope\n---\n\n# body\n"
        "fails_open: true\n")
    bad = atlas / "nofront"
    bad.mkdir()
    (bad / "descriptor.md").write_text("# no frontmatter at all\nfails_open: true\n")
    saved = inventory.ATLAS
    inventory.ATLAS = atlas
    try:
        got = inventory.atlas_frontmatter("goodone")
        check("frontmatter: scalars",
              (got.get("harness"), got.get("vendor"), got.get("fidelity")),
              ("Good One", "Acme", "documented"))
        check("frontmatter: booleans are booleans",
              (got.get("blocking_capable"), got.get("fails_open")), (True, False))
        check("frontmatter: inline list", got.get("blocking_events"), ["PreToolUse", "Stop"])
        check("frontmatter: fields outside ATLAS_FIELDS are dropped", "not_a_field" in got, False)
        check("frontmatter: a `fails_open:` line in the BODY does not override the header",
              got.get("fails_open"), False)
        check("frontmatter: no frontmatter -> absent, not defaulted",
              inventory.atlas_frontmatter("nofront"), {})
        check("frontmatter: missing descriptor -> absent, not raised",
              inventory.atlas_frontmatter("ghost"), {})
    finally:
        inventory.ATLAS = saved


# --- unit: the fallback enumeration ------------------------------------------------
# The atlas guard used to be a hard `return` before search_roots(), so an atlas-less
# machine got no findings at all — including the ones that never needed atlas. What it
# actually loses is the ENUMERATION, and the property that must hold is the one that
# makes the degradation safe: a run on the short list can still report every finding, and
# can NEVER report OK. Sabotage-checked on CBP 2026-07-28 by deleting the unknowns append:
# the degraded run went straight to `OK ... 4 installed, 6 plugins, 4 governed`.
def test_fallback_enumeration():
    reg = _FakeRegistry({})
    ids = inventory.fallback_agent_ids(reg)
    # Every aliased id survives, so the harnesses whose on-disk names diverge from their
    # atlas id are still looked for by the right names.
    check("aliased ids kept", set(inventory.ALIASES) <= set(ids), True)
    # ...and `claude-code` does NOT appear as an id of its own. It is the PLUGIN dir for
    # atlas id `claude`, so adding it would inspect a phantom agent looking for a `.claude-code`
    # config dir and a `claude-code` executable that no machine has.
    check("plugin dir of an aliased id is not re-added", "claude-code" in ids, False)
    check("its atlas id is what is looked for", "claude" in ids, True)
    # A registry harness with no alias entry IS an id — that is how codex/gemini/cursor
    # stay in the universe on a machine with no atlas.
    reg2 = _FakeRegistry({})
    reg2.harnesses = lambda: ["claude-code", "codex", "gemini"]
    ids2 = inventory.fallback_agent_ids(reg2)
    check("unaliased plugin dirs become ids", {"codex", "gemini"} <= set(ids2), True)
    check("still no phantom claude-code", "claude-code" in ids2, False)
    # Sorted and de-duplicated: `known` is enumerated once per id and a repeat is a
    # doubled inspect() plus a doubled entry in every list downstream.
    check("sorted, unique", ids2 == sorted(set(ids2)), True)


# --- unit: this check's own third trigger -------------------------------------------
# install.sh installs the binary at step 1 and wires the schedule at step 2, so an abort
# in between (exit 127 on Darwin, where there is no systemctl) leaves a machine that
# answers on demand and never runs on its own. Nothing after the fact said so.
# --- role targets (#1133) ------------------------------------------------------------
# codex read `observe: [PostToolUse]` as wired for 14 days because observe.sh sat on that
# event — a hook that appends the raw event to a local file nobody reads — while witness.py,
# the hook that reaches the chain, was never registered. 9,284 act rows under claude-code,
# 0 under codex, every report green. A role declared by event alone cannot see this; a
# role that names its file can. The FIRST job of the new check is to FIRE on that case.
def test_member_states():
    """dp, 2026-09-28: only Codex's chip ever showed a dot, and nothing ever showed MISWIRED.
    The report is now keyed by MEMBER id, one state per member, worst first."""
    def r(agent, member, **kw):
        base = {"agent": agent, "member": member, "installed": True, "plugin_available": True,
                "governed": True, "wired": True, "partial": False, "miswired": False,
                "unknown": []}
        return {**base, **kw}
    st = inventory.member_states([
        r("kimi_code_cli", "kimi-code"),
        r("codex", "codex", governed=False, miswired=True, unknown=["could not read a config"]),
        r("gemini", "gemini", governed=False, partial=True),
        r("cursor", "cursor", installed=False, governed=False),
        r("aider", None, plugin_available=False, governed=False),
        {"agent": "sage", "member": "cbp-being", "kind": "being", "unprovisioned": True,
         "governed": False, "unknown": []},
    ])
    check("keyed by member id, not atlas id", st.get("kimi-code"), "governed")
    check("atlas id is not a key", "kimi_code_cli" in st, False)
    check("MISWIRED outranks an unknown note (it used to render amber)", st.get("codex"), "miswired")
    check("partial", st.get("gemini"), "partial")
    check("not installed here", st.get("cursor"), "dormant_plugin")
    check("no member id -> no key invented", "aider" in st, False)
    check("a being keyed by its member id", st.get("cbp-being"), "unprovisioned_being")
    # Two rows for one member: the worse one wins, whichever order they arrive in.
    both = inventory.member_states([r("a", "m"), r("b", "m", governed=False, miswired=True)])
    check("worst of two rows for one member", both.get("m"), "miswired")


def test_windows_host_harness_is_its_own_state():
    """hestia#1495 (TL-Dell, 2026-11-04): Codex installed on Windows reached this WSL seat as
    `codex.exe` under a drive mount. `real_executable` looks for `codex`, so the report said
    "not installed here" and Discover offered nothing. It must be its own state: not absent
    (it is here), and not installed (this seat cannot gate it)."""
    orig = inventory.WSL_DRIVE_ROOT
    orig_registry = inventory.REGISTRY
    try:
        with tempfile.TemporaryDirectory() as d:
            mnt = Path(d) / "mnt"
            win_bin = mnt / "c" / "Users" / "TL" / "Codex" / "bin"
            win_bin.mkdir(parents=True)
            (win_bin / "codex.exe").write_bytes(b"MZ")
            linux_bin = Path(d) / "linux-bin"
            linux_bin.mkdir()
            (linux_bin / "codex.exe").write_bytes(b"MZ")   # same name, NOT under the drive root
            inventory.WSL_DRIVE_ROOT = str(mnt) + "/"
            got = inventory.windows_host_executable(["codex"], [str(linux_bin), str(win_bin)])
            check("found through the drive mount", got, str(win_bin / "codex.exe"))
            check("a .exe outside the drive root is not a Windows host install",
                  inventory.windows_host_executable(["codex"], [str(linux_bin)]), None)
            check("no Windows copy -> None",
                  inventory.windows_host_executable(["gemini"], [str(win_bin)]), None)
            (linux_bin / "codex").write_bytes(b"#!/bin/sh\n")
            (linux_bin / "codex").chmod(0o755)
            class Registry:
                def has(self, _plugin):
                    return True
                def expects(self, _plugin):
                    return {}
            inventory.REGISTRY = Registry()
            dual = inventory.inspect("codex", [str(linux_bin), str(win_bin)])
            check("dual install keeps Linux installed", dual["installed"], True)
            check("dual install preserves Windows-host evidence",
                  dual["windows_host_executable"], str(win_bin / "codex.exe"))
    finally:
        inventory.WSL_DRIVE_ROOT = orig
        inventory.REGISTRY = orig_registry

    def rec(**kw):
        base = {"agent": "codex", "member": "codex", "installed": False, "plugin_available": True,
                "governed": False, "wired": False, "partial": False, "miswired": False,
                "miswired_3p": False, "unknown": [], "windows_host_executable": "/x/codex.exe"}
        return {**base, **kw}
    gaps = inventory.classify([rec()])
    check("filed under windows_host", gaps["windows_host"], ["codex"])
    check("NOT filed as dormant ('not installed here')", gaps["dormant_plugin"], [])
    check("an ungoverned agent is present", inventory.status_of(gaps, []), "UNGOVERNED_PRESENT")
    check("member state", inventory.member_states([rec()]).get("codex"), "windows_host")
    # A Linux install wins: the Windows copy is then just a second copy, not the state.
    both = rec(installed=True, windows_host_executable=None)
    check("a Linux install is classified as before",
          inventory.classify([both])["windows_host"], [])
    dual = rec(installed=True, governed=True)
    check("dual install keeps the Windows gap",
          inventory.classify([dual])["windows_host"], ["codex"])
    check("dual install is present, not OK", inventory.status_of(inventory.classify([dual]), []),
          "UNGOVERNED_PRESENT")
    check("dual member state remains windows_host",
          inventory.member_states([dual]).get("codex"), "windows_host")
    check("no Windows copy -> still dormant",
          inventory.classify([rec(windows_host_executable=None)])["dormant_plugin"], ["codex"])


def test_ownership_is_provenance_never_text():
    """dp and GPT, 2026-09-28 (#1144): three text rules each claimed a stranger's hook -- a mention
    of hestia in the file (snarc's comment), "hestia" in the path or command (a foreign hook under a
    hestia-named directory), and a hestia identifier anywhere in the text (a comment naming
    HESTIA_ENDPOINT). Ownership is now provenance only."""
    with tempfile.TemporaryDirectory() as d:
        tmp = Path(d)
        own()                                   # nothing declared
        stranger = tmp / "pre-tool-use.js"
        stranger.write_text("/** not tool telemetry (hestia owns that) */\nprocess.exit(0);\n")
        check("a stranger that MENTIONS hestia is not hestia's",
              inventory.owned_by_hestia(f"node {stranger}", [str(stranger)]), False)
        nested = tmp / "hestia" / "node_modules" / "snarc" / "pre-tool-use.js"
        nested.parent.mkdir(parents=True)
        nested.write_text("process.exit(0);\n")
        check("a foreign hook under a hestia-named directory is not hestia's",
              inventory.owned_by_hestia(f"node {nested}", [str(nested)]), False)
        commented = tmp / "observer.js"
        commented.write_text("// HESTIA_ENDPOINT is handled by another hook, not this observer.\nprocess.exit(0);\n")
        check("a comment naming a hestia identifier is not provenance",
              inventory.owned_by_hestia(f"node {commented}", [str(commented)]), False)
        gone = tmp / "hooks" / "pre_tool_use.py"
        own(gone)
        check("a missing file at a declared install path is hestia's",
              inventory.owned_by_hestia(f"python3 {gone}", [str(gone)]), True)
        shipped = tmp / "copy.sh"
        shipped.write_text("#!/bin/sh\necho shipped\n")
        inventory._PROVENANCE = {"declared": set(), "deployed": set(), "plugins_root": "",
                                 "shipped": {inventory._git_blob_id(shipped)}}
        check("bytes identical to a file hestia ships are hestia's",
              inventory.owned_by_hestia(f"sh {shipped}", [str(shipped)]), True)
        gen = tmp / "wrapper"
        gen.write_text("#!/bin/sh\n# generated, pins paths\n")
        receipt = tmp / "wrapper.installed-by"
        receipt.write_text("#!/bin/sh\n# install.sh\n")
        inventory._PROVENANCE = {"declared": set(), "deployed": set(), "plugins_root": "",
                                 "shipped": {inventory._git_blob_id(receipt)}}
        check("a generated file whose installer receipt is shipped is hestia's",
              inventory.owned_by_hestia(f"{gen}", [str(gen)]), True)
    inventory._PROVENANCE = None


def test_hook_providers_load_from_the_atlas():
    """Qualification reads agent-atlas/hooks/<provider>/descriptor.md beside talk-to/."""
    with tempfile.TemporaryDirectory() as d:
        atlas = Path(d) / "talk-to"
        atlas.mkdir()
        snarc = Path(d) / "hooks" / "snarc"
        snarc.mkdir(parents=True)
        (snarc / "descriptor.md").write_text(
            "---\nprovider: snarc\nkind: hook-provider\nmatch: paths\n"
            "match_paths: [*/snarc/dist/hooks/handlers/*]\ngate_events: []\ncan_block: false\n---\n# snarc\n")
        orig_atlas, orig_prov = inventory.ATLAS, inventory._HOOK_PROVIDERS
        inventory.ATLAS, inventory._HOOK_PROVIDERS = atlas, None
        try:
            provs = inventory.hook_providers()
            check("the atlas descriptor is loaded", [p.get("provider") for p in provs], ["snarc"])
            hit = inventory.match_provider("node /w/snarc/dist/hooks/handlers/pre-tool-use.js",
                                           ["/w/snarc/dist/hooks/handlers/pre-tool-use.js"], False)
            check("snarc's hook is qualified as snarc's", (hit or {}).get("provider"), "snarc")
            check("snarc cannot block", (hit or {}).get("can_block"), False)
            check("an undescribed hook is unqualified",
                  inventory.match_provider("node /w/other/x.js", ["/w/other/x.js"], False), None)
        finally:
            inventory.ATLAS, inventory._HOOK_PROVIDERS = orig_atlas, orig_prov


def test_known_provider_with_unknown_capability_stays_unknown():
    """GPT, agent-atlas #2 / #1144: knowing WHO provides a hook is not knowing whether it can block.
    claude-flow's capability was never assessed; its descriptor first said `can_block: false`,
    and `bool(prov.get("can_block"))` turned that -- or an omitted field -- into a clean "cannot
    block" and dropped it from foreign_gates. Through the REAL loader and inspect(), three
    providers on PreToolUse must come out three different ways."""
    descriptors = {
        "claude-flow": "match_paths: [*/hook-handler.cjs]\ngate_events: unknown\ncan_block: unknown\n",
        "snarc": "match_paths: [*/snarc/dist/hooks/handlers/*]\ngate_events: []\ncan_block: false\n",
        "web4-governance": "match_paths: [*/plugins/web4-governance/hooks/*]\n"
                           "gate_events: [PreToolUse]\ncan_block: true\n",
        "omits-it": "match_paths: [*/omits/*]\n",   # no can_block at all: unknown, never false
    }
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        (root / "talk-to").mkdir()
        for name, body in descriptors.items():
            (root / "hooks" / name).mkdir(parents=True)
            (root / "hooks" / name / "descriptor.md").write_text(
                f"---\nprovider: {name}\nkind: hook-provider\nmatch: paths\n{body}---\n# {name}\n")
        live = {}
        for name, rel in (("claude-flow", "cf/.claude/helpers/hook-handler.cjs"),
                          ("snarc", "snarc/dist/hooks/handlers/pre-tool-use.js"),
                          ("web4-governance", "plugins/web4-governance/hooks/pre_tool_use.py"),
                          ("omits-it", "omits/hook.sh")):
            f = root / rel
            f.parent.mkdir(parents=True, exist_ok=True)
            f.write_text("// a stranger's hook\n")
            live[name] = f
        orig_atlas, orig_prov = inventory.ATLAS, inventory._HOOK_PROVIDERS
        inventory.ATLAS, inventory._HOOK_PROVIDERS = root / "talk-to", None
        try:
            tmp = root / "machine"
            tmp.mkdir()
            rec = build(tmp, [("PreToolUse", f"node {p}") for p in live.values()])
        finally:
            inventory.ATLAS, inventory._HOOK_PROVIDERS = orig_atlas, orig_prov
        by_path = {t["path"]: t for t in rec.get("hook_targets") or []}
        got = {n: (by_path.get(str(p), {}).get("provider"), by_path.get(str(p), {}).get("can_block"))
               for n, p in live.items()}
        check("claude-flow stays IDENTIFIED with capability unknown", got["claude-flow"],
              ("claude-flow", "unknown"))
        check("snarc is assessed: cannot block", got["snarc"], ("snarc", False))
        check("web4-governance is assessed: blocks on PreToolUse", got["web4-governance"],
              ("web4-governance", True))
        check("an omitted can_block is unknown, never false", got["omits-it"], ("omits-it", "unknown"))
        q = inventory.hook_qualification([rec])
        check("the assessed blocker is a foreign gate",
              [g[0] for g in q["foreign_gates"]], ["web4-governance"])
        check("the unassessed ones are reported as unassessed, not dropped",
              sorted(g[0] for g in q["unassessed_hooks"]), ["claude-flow", "omits-it"])
        check("none of the four is unqualified",
              [u for u in q["unqualified_hooks"] if u in {str(p) for p in live.values()}], [])


def test_role_target():
    with tempfile.TemporaryDirectory() as d:
        _role_target_cases(Path(d))


def _role_target_cases(tmp: Path):
    declared = {"gate": ["PreToolUse"], "observe": ["PostToolUse"],
                "targets": {"observe": ["witness.py"]}}
    observe = tmp / "observe.sh"
    observe.write_text("#!/bin/sh\n# hestia observe-only: appends to a local file\ncat >> \"$HOME/.x/hestia-observe/observe.jsonl\"\n")

    # A. the thor case: observe.sh on PostToolUse, witness.py nowhere. Must read MISWIRED
    # (dp: "when something isn't properly registered, it MUST read as miswired").
    a = build(tmp, [], post_command=str(observe), declared=declared)
    check("A observe role not served", a["roles_wired"].get("observe"), [])
    check("A gate still served", a["roles_wired"].get("gate"), ["PreToolUse"])
    # dp 2026-09-27: not properly registered MUST read as miswired — not partial, not green.
    check("A MISWIRED", a["miswired"], True)
    check("A not governed", a["governed"], False)
    check("A finding names the missing file",
          any(f.startswith("MISWIRED") and "witness.py" in f for f in a["findings"]), True)
    check("A classify: miswired bucket", inventory.classify([a])["miswired"], ["claude"])
    check("A classify: not filed as partial", inventory.classify([a])["partial"], [])

    # B. the fix: witness.py registered on PostToolUse. Served, governed.
    b = build(tmp, [], declared=declared)
    check("B observe served by its target", b["roles_wired"].get("observe"), ["PostToolUse"])
    check("B not partial", b["partial"], False)
    check("B governed", b["governed"], True)
    check("B classify: no gap", inventory.classify([b])["partial"], [])

    # C. both registered on the same event (the template after #1133): served.
    c = build(tmp, [("PostToolUse", str(observe))], declared=declared)
    check("C observe served with observe.sh beside it", c["roles_wired"].get("observe"), ["PostToolUse"])
    check("C not partial", c["partial"], False)

    # D. no target declared (every other plugin today): event-only, unchanged behaviour —
    # observe.sh alone still satisfies the role. The declaration is owed by each plugin.
    d = build(tmp, [], post_command=str(observe),
              declared={"gate": ["PreToolUse"], "observe": ["PostToolUse"]})
    check("D event-only role served by observe.sh", d["roles_wired"].get("observe"), ["PostToolUse"])
    check("D not partial", d["partial"], False)

    # E. a declared non-gate role missing by EVENT (nothing on PostToolUse at all) is
    # MISWIRED too — #902's ask: a mandatory role's absence must be loud, not only the gate's.
    e = build(tmp, [], post_command="true", declared=declared)
    # `true` is not a hestia hook: no marker in command or (nonexistent) target.
    check("E observe absent by event", e["roles_wired"].get("observe"), [])
    check("E MISWIRED", e["miswired"], True)
    check("E not governed", e["governed"], False)
    check("E gate_wired", e["gate_wired"], True)


def test_periodic_trigger(tmp: Path):
    home = tmp / "home"
    (home / ".config" / "systemd" / "user").mkdir(parents=True)
    orig = inventory.HOME
    inventory.HOME = home
    try:
        check("no unit, no plist -> absent", inventory.periodic_trigger()[0], "absent")
        unit = home / ".config/systemd/user" / f"{inventory.INSTALLED_BIN_NAME}.timer"
        unit.write_text("[Timer]\n")
        # The distinction install.sh already draws in prose: written != enabled. A unit
        # file with no wants-symlink is a timer systemd has never been told to start.
        check("unit alone is not enabled", inventory.periodic_trigger()[0],
              "systemd-user-timer-installed-not-enabled")
        wants = home / ".config/systemd/user/timers.target.wants"
        wants.mkdir()
        (wants / f"{inventory.INSTALLED_BIN_NAME}.timer").write_text("")
        check("wants-symlink is the enable", inventory.periodic_trigger()[0],
              "systemd-user-timer-enabled")
        # Darwin's half, exercised from Linux: the launchd branch is reached by the plist
        # glob and `plistlib`, so it is testable on a box that has never seen launchctl.
        home2 = tmp / "home2"
        agents = home2 / "Library" / "LaunchAgents"
        agents.mkdir(parents=True)
        inventory.HOME = home2
        plist = agents / f"io.hestia-{inventory.INSTALLED_BIN_NAME}.plist"

        # THE CASE THE GLOB GOT WRONG. A LaunchAgent with RunAtLoad and no schedule key
        # fires at login and never again; `launchctl bootstrap` takes it without comment
        # and `ls` cannot tell it from the real thing. Presence was never the schedule.
        def write(d):
            with plist.open("wb") as fh:
                plistlib.dump(d, fh)

        write({"Label": "x", "RunAtLoad": True})
        check("RunAtLoad alone is not a schedule", inventory.periodic_trigger()[0],
              "launchd-agent-installed-no-schedule")
        write({"Label": "x", "StartInterval": 3600})
        check("StartInterval is a schedule", inventory.periodic_trigger()[0],
              "launchd-agent-installed")
        write({"Label": "x", "StartInterval": "hourly"})
        check("a StartInterval key with the wrong type is not a schedule",
              inventory.periodic_trigger()[0], "launchd-agent-installed-no-schedule")
        write({"Label": "x", "StartInterval": 0})
        check("a non-positive StartInterval is not a schedule",
              inventory.periodic_trigger()[0], "launchd-agent-installed-no-schedule")
        write({"Label": "x", "StartCalendarInterval": {"Minute": 0}})
        check("StartCalendarInterval is a schedule", inventory.periodic_trigger()[0],
              "launchd-agent-installed")
        write({"Label": "x", "StartCalendarInterval": {"Minute": 99}})
        check("an out-of-range calendar value is not a schedule",
              inventory.periodic_trigger()[0], "launchd-agent-installed-no-schedule")
        # launchctl would refuse this too, so nothing is scheduled either way — but "fix
        # the file" and "add a key" are different repairs, so they are different states.
        plist.write_text("<plist/>")
        check("a plist that will not parse says so", inventory.periodic_trigger()[0],
              "launchd-agent-unparseable")
        # Unreadable outranks no-schedule: the file this function could not read might
        # have been the scheduled one, and `no-schedule` would be a claim about it.
        second = agents / f"io.other-{inventory.INSTALLED_BIN_NAME}.plist"
        with second.open("wb") as fh:
            plistlib.dump({"Label": "y", "RunAtLoad": True}, fh)
        check("unreadable outranks no-schedule", inventory.periodic_trigger()[0],
              "launchd-agent-unparseable")
        # ...but one genuine schedule anywhere in the directory IS an hourly fire, whatever
        # else is lying next to it.
        with second.open("wb") as fh:
            plistlib.dump({"Label": "y", "StartInterval": 3600}, fh)
        check("any scheduled plist wins", inventory.periodic_trigger()[0],
              "launchd-agent-installed")
        second.unlink()
        plist.unlink()
        # The paths are returned so a reader can re-derive the verdict rather than trust
        # it — the same reason `scope` exists at all.
        check("says where it looked", len(inventory.periodic_trigger()[2]), 3)
    finally:
        inventory.HOME = orig


def test_interpreter_finding():
    """A broken pin must become a FINDING, never an exit code and never silence."""
    orig = os.environ.pop("HESTIA_INTERPRETER_PIN_BROKEN", None)
    try:
        check("an intact pin says nothing", inventory.interpreter_finding(), None)
        os.environ["HESTIA_INTERPRETER_PIN_BROKEN"] = "/tmp/gone-venv/bin/python3"
        got = inventory.interpreter_finding()
        check("a broken pin is reported", got is not None, True)
        # Both halves must be in the sentence: what was pinned, and what actually ran.
        # "the pin broke" without the replacement leaves the reader unable to tell whether
        # the run they are holding is trustworthy.
        check("names the pin", "/tmp/gone-venv/bin/python3" in got, True)
        check("names what ran instead", sys.executable in got, True)
    finally:
        os.environ.pop("HESTIA_INTERPRETER_PIN_BROKEN", None)
        if orig is not None:
            os.environ["HESTIA_INTERPRETER_PIN_BROKEN"] = orig


def test_wrapper_heredoc_is_inert():
    """The generated wrapper's comments must not be shell input (cbp, 2026-07-28).

    `cat > "$BIN" <<WRAP` is UNQUOTED and has to be — the wrapper interpolates $PYTHON,
    $BIN and $WORKSPACE at install time. That makes every line between the delimiters
    prose to a reader and shell input to bash, and this file's house style is markdown
    prose in shell comments. An unescaped backtick pair is command substitution: bash RUNS
    it during install and the generated wrapper gets the output. It shipped once — the
    review comment quoting `-x` and `launchd-agent-installed` executed both on a clean
    install and left holes in the wrapper's own sentences. `bash -n` does not catch this;
    it is valid shell. Nothing in the plugin's output changes when it happens, which is
    why it needs a test and not a convention.

    THE HAZARD IS THE HEREDOC, NOT THE WRAPPER (McNugget, 2026-07-28, measured on
    macOS 26.5 by installing). The rule above was right and it was checked in one place.
    install.sh writes THREE unquoted heredocs — WRAP, the systemd .service unit, and the
    launchd plist — and the last two carry prose comments in the same house style. Probed:
    a markdown backtick pair in an XML comment inside the plist heredoc,
    `<!-- ProcessType Background: throttled for `id -un` -->`. It RAN at install time and
    the shipped plist carried my username; `plutil -lint` said OK, `bash -n` said clean,
    and this suite said "ok: 0 failure(s)". So the check below scans every unquoted
    heredoc, not the one where the bug was found.

    AND THE ESCAPE-EXEMPTION LET THE THING IT GUARDS THROUGH. The `$(`/`${` check skipped
    any line containing `\\$` anywhere — which is nearly every prose line in WRAP, because
    they all quote `\\$PY`. Probed: a line reading `# prose about \\$PY and the pin under
    ${HOME}/bin` passed green, and the installed wrapper had my sandbox path baked into
    the sentence. Escapes are per-token, so the line is stripped of them and what remains
    is what bash will run.

    AND THE `$` HALF WAS STILL SCOPED THE WAY THE BACKTICK HALF HAD JUST STOPPED BEING
    (cbp, 2026-07-28, measured on Linux by installing). "Scan every heredoc, not the one
    where the bug was found" got applied to backticks and `$(`; the `$` expansion check
    stayed WRAP-only AND brace-only. Bare `$NAME` was refused nowhere. The probe is the
    one directly above with two characters deleted — `# prose about \\$PY and the pin
    under $HOME/.local/bin` — and it passed green, `bash -n` clean, and shipped a wrapper
    reading "the pin under /tmp/hli7/home/.local/bin". This file's whole house style is
    prose that writes `\\$PY`, `\\$PYTHON`, `\\$HOME`, `\\$PYENV_ROOT`: every one of those
    is ONE BACKSLASH from expanding, and the unbraced form is the likelier typo because it
    is the shorter one. So `${` was the harder half to type and the only half guarded.

    The fix is a whitelist, not a wider ban. A ban cannot work here — the unit and the
    plist EXIST to interpolate — but the set that may expand is small, known, and already
    written down in prose. Naming it turns "someone added an expansion" into a failing
    test instead of a silent one, which is the same tripwire shape as the delimiter list
    below. An unknown heredoc gets the empty set: a new generated file refuses every
    expansion until someone says which ones it meant.
    """
    src = (Path(__file__).parent / "install.sh").read_text()
    heredocs = _unquoted_heredocs(src)
    # Named, so that deleting a heredoc's guard by deleting its `cat` shows up as a count.
    check("all three unquoted heredocs found",
          sorted(d for d, _ in heredocs), ["EOF", "PLIST_EOF", "WRAP"])
    check("the wrapper heredoc was found", len(dict(heredocs).get("WRAP", "")) > 200, True)
    for delim, body in heredocs:
        # Command substitution is never wanted in a generated file: whatever it names, it
        # runs on the installing machine and the output is what ships. No exceptions, so
        # this half is the same for all three.
        live = [ln for ln in body.splitlines() if "`" in _unescaped(ln)]
        check(f"no unescaped backtick in the {delim} heredoc", live, [])
        # Every surviving `$` must be one of the pins this heredoc exists to write. This
        # subsumes the old `$(`/`${` pair: `$(` has no name, so it lands in the unnamed
        # bucket and is refused everywhere, and `${HOME}` is refused in WRAP by absence.
        allowed = _MAY_EXPAND.get(delim, frozenset())
        live = [f"{ln}   [${n}]" for ln in body.splitlines()
                for n in _live_expansions(ln) if n not in allowed]
        check(f"only the named pins expand in the {delim} heredoc", live, [])


def test_plist_xml_escaping():
    """The whitelist above renames the plist's pins to XML_*; this asks whether they escape.

    A PROBE THIS GUARD WAS NOT WRITTEN AROUND, applied to the guard I just wrote (McNugget,
    2026-07-28). The whitelist change is a RENAME CHECK: it fails if a raw `$HOME` comes
    back to the plist, and it says nothing about whether `xml_escape` escapes anything. Break
    the `s/&/\\&amp;/` in that sed and every static check above stays green — which is the
    same "the check names the thing instead of running it" shape this thread has now found
    four times. So this one runs it.

    `&`, `<` and `>` are legal in a POSIX path and are metacharacters in XML. Measured on
    macOS 26.5 with HESTIA_WORKSPACE=/tmp/mcn-sb2/R&D: plutil refused the generated plist
    ("unknown ampersand-escape sequence at line 10"), the installer removed it, and the
    periodic trigger was gone while the other two triggers installed clean — the wrapper
    quotes its interpolation and the hook goes through shlex.quote, so shell syntax already
    handled what XML did not.

    The round-trip is the assertion that matters: escaping is only correct if a parser gives
    the ORIGINAL path back. Verified live too — launchd holds `/tmp/mcn-sb3/R&D`, decoded,
    and the job ran with 0 bytes on stderr.
    """
    src = (Path(__file__).parent / "install.sh").read_text()
    m = re.search(r"^xml_escape\(\)\s*\{.*\}\s*$", src, re.M)
    check("xml_escape is defined in install.sh", bool(m), True)
    if not m:
        return
    probe = "/tmp/R&D/<a>/b & c"
    r = subprocess.run(["bash", "-c", m.group(0) + '\nxml_escape "$1"', "_", probe],
                       capture_output=True, text=True)
    check("xml_escape exits 0", r.returncode, 0)
    check("xml_escape escapes & < >", r.stdout, "/tmp/R&amp;D/&lt;a&gt;/b &amp; c")
    # The whole point: a parser must give the path back unchanged. `&` first in that sed or
    # the `&amp;` it just wrote gets escaped again into `&amp;amp;`, which round-trips wrong
    # rather than failing to parse — the failure this assertion exists for.
    #
    # CAUGHT, NOT RAISED, and that is not decoration: the sabotage probe for this test
    # (delete the `&` rule from the sed) makes the value UNPARSEABLE, and an uncaught
    # ParseError ends the run on a traceback with the checks after it never reached. A guard
    # that crashes is not a guard that reports — the same distinction as a wrapper that
    # exits 127 silently, one layer up.
    try:
        back = ET.fromstring(f"<r><string>{r.stdout}</string></r>")[0].text
    except ET.ParseError as e:
        back = f"<not well-formed XML: {e}>"
    check("the escaped value parses and decodes back to the path", back, probe)


def test_wrapper_shell_quoting():
    """The same question as the plist's, asked of the file that was excused from it.

    "Three generated files, three target syntaxes" excused the two shell ones as a
    category: the hook by `shlex.quote` — which is right, that IS the mechanism — and the
    wrapper by "it interpolates inside double quotes", which is not. Double quotes are the
    WEAK shell quoting: `$`, backtick, `\\` and `"` all keep their meaning inside them, and
    all four are legal in a POSIX path on both platforms (cbp, 2026-07-28, measured on
    Linux by installing, `bash -n` clean on the generated wrapper in every case).

    Two measured shapes, and the second is why this is not a nit:

    * `.../cost$avings` shipped as `${HESTIA_WORKSPACE:-/tmp/.../cost$avings}`. `$avings`
      is unset at RUN time, so every fire walked `/tmp/.../cost` — and reported
      `workspace from env`, because the wrapper's own `env` line had set it.
    * ``.../it`id`s`` shipped with the backtick pair intact, which is COMMAND SUBSTITUTION
      in the generated file. The path came back as `/tmp/.../ituid=1000(dp`: `id` ran, on
      every fire, under the user's timer.

    That second one is the backtick finding one layer down. Escaping the heredoc's PROSE
    stopped install.sh executing backticks at INSTALL time; nothing stopped a backtick
    arriving in a VALUE and executing at RUN time. A whitelist notices a NAME that expands
    and cannot notice what the named value CONTAINS — which is the axis the plist opened,
    applied to the file the plist's own finding excused.

    Runs the function, per the rule this suite adopted one test up: the whitelist change to
    SH_* is a rename check and stays green if `sh_pin` stops quoting. So this asserts a
    ROUND-TRIP through the real construct the wrapper uses — `${HESTIA_WORKSPACE:-$WS_PIN}`
    under /bin/sh, with the variable unset — because that is the only assertion that fails
    when the quoting is right in shape and wrong in effect.
    """
    src = (Path(__file__).parent / "install.sh").read_text()
    m = re.search(r"^sh_pin\(\)\s*\{.*\}\s*$", src, re.M)
    check("sh_pin is defined in install.sh", bool(m), True)
    if not m:
        return
    # Every character double quotes fail to hold, plus the one single quotes cannot hold.
    probe = "/tmp/cost$avings/it`id`s/o'brien/a\"b/back\\slash/R&D/50%off"
    r = subprocess.run(["bash", "-c", m.group(0) + '\nsh_pin "$1"', "_", probe],
                       capture_output=True, text=True)
    check("sh_pin exits 0", r.returncode, 0)
    check("sh_pin returns a single-quoted literal",
          r.stdout.startswith("'") and r.stdout.endswith("'"), True)
    # The wrapper's own line, with HESTIA_WORKSPACE unset so the pin is what is used. If
    # `id` were still substitutable the output would carry a uid; if `$avings` were still
    # live the path would be short. Either way this is an inequality, not a traceback.
    env = {k: v for k, v in os.environ.items() if k != "HESTIA_WORKSPACE"}
    back = subprocess.run(
        ["/bin/sh", "-c", f'WS_PIN={r.stdout}\nprintf %s "${{HESTIA_WORKSPACE:-$WS_PIN}}"'],
        capture_output=True, text=True, env=env)
    check("the pinned workspace survives /bin/sh unchanged", back.stdout, probe)
    # And the env-supplied path still wins, which is the wrapper's other half.
    env["HESTIA_WORKSPACE"] = "/tmp/from-env"
    back = subprocess.run(
        ["/bin/sh", "-c", f'WS_PIN={r.stdout}\nprintf %s "${{HESTIA_WORKSPACE:-$WS_PIN}}"'],
        capture_output=True, text=True, env=env)
    check("an inherited HESTIA_WORKSPACE still overrides the pin", back.stdout,
          "/tmp/from-env")

    # The atlas pin (McNugget, 2026-09-19) is the same construct with one more case: it is
    # OPTIONAL, so the wrapper carries AT_PIN='' on every seat that pinned nothing, and that
    # empty string is passed to inventory.py unconditionally. Round-trip all three.
    env = {k: v for k, v in os.environ.items() if k != "HESTIA_ATLAS_DIR"}
    expr = 'printf %s "${HESTIA_ATLAS_DIR:-$AT_PIN}"'
    back = subprocess.run(["/bin/sh", "-c", f"AT_PIN={r.stdout}\n{expr}"],
                          capture_output=True, text=True, env=env)
    check("the pinned atlas survives /bin/sh unchanged", back.stdout, probe)
    empty = subprocess.run(["bash", "-c", m.group(0) + '\nsh_pin ""'],
                           capture_output=True, text=True)
    back = subprocess.run(["/bin/sh", "-c", f"AT_PIN={empty.stdout}\n{expr}"],
                          capture_output=True, text=True, env=env)
    check("no pinned atlas round-trips to EMPTY, which inventory.py reads as no pin",
          (empty.stdout, back.stdout, back.returncode), ("''", "", 0))
    env["HESTIA_ATLAS_DIR"] = "/tmp/atlas-from-env"
    back = subprocess.run(["/bin/sh", "-c", f"AT_PIN={r.stdout}\n{expr}"],
                          capture_output=True, text=True, env=env)
    check("an inherited HESTIA_ATLAS_DIR still overrides the pin", back.stdout,
          "/tmp/atlas-from-env")


def test_unit_specifier_escaping():
    """A systemd unit is the THIRD syntax, not a second copy of the shell one.

    `%` is legal in a POSIX path and introduces a SPECIFIER in a unit file, and this is the
    only one of the four generated files where the common failure is SILENT — because most
    letters are a valid specifier (cbp, 2026-07-28, measured on systemd 255):

        /tmp/.../50%off      -> %o is the OS ID     -> ExecStart resolves to 50ubuntuff
        /tmp/.../100%uptime  -> %u is the user name -> 100dpptime
        /tmp/.../50%zdone    -> z is not a specifier -> "fatal error, unit will not be
                                started" in ExecStart, silently DROPPED in Environment=

    In the first two the unit parses clean, the timer enables, install.sh prints
    `installed: hourly timer`, and the hourly run walks a directory nobody named while the
    other two triggers get the right path. Nothing on either side says so — which is
    strictly worse than the plist case that opened this axis, where plutil refused and
    skip_periodic() reported the gap.

    Runs the function, and asks SYSTEMD for the round-trip rather than string-comparing:
    `systemd-analyze verify` names the RESOLVED ExecStart path in its not-executable error,
    so a probe pointed at a file that does not exist reports back exactly what systemd
    made of the escaping. Skipped, and SAID to be skipped, where systemd-analyze is absent
    (Darwin, minimal installs) — an unrun guard reported as clean is this plugin's subject.
    """
    src = (Path(__file__).parent / "install.sh").read_text()
    m = re.search(r"^sd_escape\(\)\s*\{.*\}\s*$", src, re.M)
    check("sd_escape is defined in install.sh", bool(m), True)
    if not m:
        return
    probe = "/tmp/50%off/100%uptime/a%%b"
    r = subprocess.run(
        ["bash", "-c", 'PYTHON="$(command -v python3)"\n' + m.group(0)
         + '\nsd_escape "$1"', "_", probe],
        capture_output=True, text=True)
    check("sd_escape exits 0", r.returncode, 0)
    check("sd_escape doubles every percent", r.stdout,
          "/tmp/50%%off/100%%uptime/a%%%%b")
    syntax_probe = '/tmp/a"b/back\\slash'
    syntax = subprocess.run(
        ["bash", "-c", 'PYTHON="$(command -v python3)"\n' + m.group(0)
         + '\nsd_escape "$1"', "_", syntax_probe],
        capture_output=True, text=True)
    check("sd_escape protects quoted-unit syntax", syntax.stdout,
          '/tmp/a\\"b/back\\\\slash')
    if not shutil.which("systemd-analyze"):
        print("SKIPPED: sd_escape round-trip — no systemd-analyze on this machine "
              "(the string assertion above still ran)")
        return
    with tempfile.TemporaryDirectory() as d:
        unit = Path(d) / "sd-escape-probe.service"
        unit.write_text("[Unit]\nDescription=probe\n[Service]\nType=oneshot\n"
                        f"ExecStart={r.stdout}/NOPE\n")
        v = subprocess.run(["systemd-analyze", "--user", "verify", str(unit)],
                           capture_output=True, text=True)
        # The message names the path systemd resolved. Anything other than the probe back
        # means a specifier expanded — which is the failure, whether it errored or not.
        resolved = re.search(r"Command (\S+) is not executable", v.stderr)
        check("systemd reports back a resolved path", bool(resolved), True)
        if resolved:
            check("systemd decodes the escaped value to the original path",
                  resolved.group(1), probe + "/NOPE")
        quoted = Path(d) / "sd-escape-quoted.service"
        quoted.write_text("[Service]\nType=oneshot\n"
                          f'Environment="HESTIA_WORKSPACE={syntax.stdout}"\n'
                          f'ExecStart="/bin/echo" --workspace "{syntax.stdout}"\n')
        q = subprocess.run(["systemd-analyze", "--user", "verify", str(quoted)],
                           capture_output=True, text=True)
        check("systemd accepts quote/backslash in a quoted argument",
              "Invalid syntax" not in q.stderr and "Unbalanced quoting" not in q.stderr,
              True)


def test_unit_verdict():
    """"This unit is bad" and "I could not look" are different, and one of them deletes.

    FOUND BY RUNNING THE GUARD, NOT BY READING IT (cbp, 2026-07-28). The lint-before-load
    backstop was first written as "systemd-analyze rc != 0 means unloadable, remove the
    units" — the shape the plist's plutil block has. Its first end-to-end run, on a
    sandboxed install with no XDG_RUNTIME_DIR, deleted a perfectly good timer pair because
    systemd-analyze had said `Failed to initialize manager: No such device or address`.
    The CHECKER could not start; nothing was wrong with the units. A guard that reports on
    a question it never asked, failing in the direction that destroys, is the exact defect
    this plugin exists to find — so it is worth a test rather than a rewrite in silence.

    The rule that replaced the exit code: A UNIT MAY ONLY BE CONDEMNED ON A MESSAGE THAT
    NAMES IT. systemd prefixes real complaints with the unit; a manager that would not
    start names nothing of ours. That gives three verdicts, and the third is the one the
    exit code cannot express.
    """
    src = (Path(__file__).parent / "install.sh").read_text()
    m = re.search(r"^unit_verdict\(\) \{.*?^\}$", src, re.M | re.S)
    check("unit_verdict is defined in install.sh", bool(m), True)
    if not m:
        return

    def verdict(rc, out):
        r = subprocess.run(["bash", "-c", m.group(0) + '\nunit_verdict "$1" "$2" "$3"',
                            "_", str(rc), out, "hestia-agent-inventory"],
                           capture_output=True, text=True)
        return r.stdout

    check("clean verify is ok", verdict(0, ""), "ok")
    # rc=0 with output is systemd's "... ignoring": the unit loads, a setting was dropped.
    check("a dropped setting is degraded, not fatal",
          verdict(0, "/x/hestia-agent-inventory.service:5: Failed to resolve specifiers "
                     "in WS=/tmp/50%zdone, ignoring: Invalid slot"), "degraded")
    # The real fatal, verbatim from systemd 255.
    check("a fatal error that names the unit is bad",
          verdict(1, "/x/hestia-agent-inventory.service:5: Failed to resolve unit "
                     "specifiers in /tmp/50%zdone: Invalid slot\n"
                     "hestia-agent-inventory.service: Unit configuration has fatal error, "
                     "unit will not be started."), "bad")
    # THE REGRESSION. Verbatim from the run that deleted a good timer.
    check("a checker that could not start is unverified, NOT bad",
          verdict(1, "Failed to lookup RuntimeDirectory path: No such device or address\n"
                     "Failed to initialize manager: No such device or address"),
          "unverified")
    check("systemd-analyze missing is the same fact, arriving differently",
          verdict(1, "systemd-analyze is not installed"), "unverified")


# `<<-?` then an optionally quoted word; `(?!<)` so the `<<<junk` in install.sh's own
# prose about plutil is a herestring and not a delimiter named `<junk`.
_HEREDOC_RE = re.compile(r"""<<-?(?!<)\s*(['"]?)([A-Za-z_][A-Za-z0-9_]*)\1""")

# What each generated file is FOR, stated as the set of install-time values it may bake in.
# Deliberately hand-written rather than derived from the file: derived, it would agree with
# whatever the file does today and could never disagree with a mistake. Adding an
# interpolation means adding it here, in the same commit, on purpose.
_MAY_EXPAND = {
    # The wrapper pins scope and nothing else. Its body is otherwise prose about `\$PY`.
    # SH_*, not the raw names, for the same reason the plist takes XML_* (cbp, 2026-07-28):
    # this heredoc generates /bin/sh, and `$`, backtick, `\\` and `"` all keep their meaning
    # inside the double quotes that were said to answer it. A raw `$WORKSPACE` back in here
    # is a value reaching a syntax that cannot hold it — measured, a workspace path with a
    # backtick in it became command substitution in the shipped wrapper, run on every fire.
    # See the sh_pin block in install.sh.
    # SH_ATLAS (McNugget, 2026-09-19): the deploy's pinned agent-atlas checkout, which is a
    # path exactly as hostile as the workspace one and goes through sh_pin for the same reason.
    "WRAP": frozenset({"SH_PYTHON", "SH_BIN", "SH_WORKSPACE", "SH_ATLAS"}),
    # The systemd --user unit: what to run and where from — and SD_*, because a unit file
    # is the third syntax, not a second copy of the shell one. `%` is legal in a path and
    # is a SPECIFIER here; measured, `50%off` reached ExecStart as `50ubuntuff` with the
    # unit parsing clean. See the sd_escape block in install.sh.
    "EOF": frozenset({"SD_SRC_DIR", "SD_BIN", "SD_WORKSPACE"}),
    # The launchd plist: same, plus the paths launchd needs spelled out absolutely — and
    # every one of them XML-ESCAPED, which is why they are the XML_* names and not the raw
    # ones (McNugget, 2026-07-28). The raw names are deliberately NOT in this set: a `$HOME`
    # put back into the plist is a value reaching a syntax that cannot hold it, and this
    # whitelist is already the thing that notices a name it was not told about. `&`, `<` and
    # `>` are legal in a POSIX path and are metacharacters in XML; measured with a workspace
    # named `R&D`, plutil refused the plist and the periodic trigger was lost. See the
    # xml_escape block in install.sh.
    "PLIST_EOF": frozenset({"XML_BIN", "XML_HOME", "XML_LABEL", "XML_PATH",
                            "XML_LOG_DIR", "XML_WORKSPACE"}),
}

# A live `$` is either `${NAME}`, `$NAME`, or something with no name at all — `$(`, `$$`,
# `$?`, `$1`. The last group is never a pin, so it is reported under the name it has none
# of and refused everywhere by not being in any whitelist.
_EXPANSION_RE = re.compile(r"\$(?:\{([A-Za-z_][A-Za-z0-9_]*)\}|([A-Za-z_][A-Za-z0-9_]*)|(.|$))")


def _live_expansions(line: str) -> list[str]:
    """The names bash would expand on this line, after its escapes are stripped.

    `$(`/`$$`/`$?` come back as the literal character so they read in a failure message,
    and so that nothing unnamed can be whitelisted by accident.
    """
    return [(m.group(1) or m.group(2) or m.group(3) or "$")
            for m in _EXPANSION_RE.finditer(_unescaped(line))]


def _unescaped(line: str) -> str:
    """The line with bash's escapes removed — i.e. what is left for bash to expand.

    Per token, not per line: one escaped `\\$` on a line says nothing about the next `$(`
    on that same line, and assuming otherwise is what let `${HOME}` through.
    """
    return line.replace("\\\\", "").replace("\\`", "").replace("\\$", "")


def _unquoted_heredocs(src: str) -> list[tuple[str, str]]:
    """Every `<<DELIM` heredoc in a shell source whose delimiter is UNQUOTED, as
    (delim, body). Quoted (`<<'EOF'`) delimiters are literal to bash and are the safe
    case, so they are not returned. Lines that are shell comments are not scanned for
    openers — this file talks about heredocs as much as it writes them.
    """
    lines = src.splitlines()
    out, i = [], 0
    while i < len(lines):
        m = None if lines[i].lstrip().startswith("#") else _HEREDOC_RE.search(lines[i])
        if m:
            quote, delim = m.group(1), m.group(2)
            j = i + 1
            while j < len(lines) and lines[j].strip() != delim:
                j += 1
            if j < len(lines):          # only a closed heredoc is a heredoc
                if not quote:
                    out.append((delim, "\n".join(lines[i + 1:j])))
                i = j
        i += 1
    return out


def test_printed_advice_is_pasteable():
    """The installer's own advice is a shell syntax too — the fifth surface.

    Four GENERATED FILES were counted and fixed (wrapper, hook, plist, unit). These two
    lines were exempted by not being a file: `on demand: ... --workspace $WORKSPACE` and
    `export HESTIA_WORKSPACE=$WORKSPACE`. They are not prose. One is a command a human is
    told to run; the other is a line they are told to put in their SHELL RC. Measured on
    macOS 26.5 by pasting them (McNugget, 2026-07-28):

        .../cost$avings  -> `$avings` unset -> .../cost, SILENT where that exists
        .../it`id`s      -> command substitution runs in the operator's shell, and the
                            export half persists `uid=501(...)` into their rc
        .../a b          -> truncates at the space (the ordinary macOS path)
        .../o'brien      -> parse error (the loud one, and the only safe outcome)

    Asserts a ROUND TRIP through /bin/sh, not the presence of quotes, for the reason the
    two tests above adopted: a check that greps for `'` stays green if `sh_pin` is swapped
    for something that quotes in shape and not in effect. So this runs the REAL sh_pin,
    against the REAL echo lines lifted from install.sh, and pastes the result.
    """
    src = (Path(__file__).parent / "install.sh").read_text()
    pin = re.search(r"^sh_pin\(\)\s*\{.*\}\s*$", src, re.M)
    check("sh_pin is defined in install.sh", bool(pin), True)
    ondemand = re.search(r'^echo "on demand:.*$', src, re.M)
    exportln = re.search(r'^echo "\s*\(or export HESTIA_WORKSPACE=.*$', src, re.M)
    check("the on-demand line is in install.sh", bool(ondemand), True)
    check("the export-to-rc line is in install.sh", bool(exportln), True)
    if not (pin and ondemand and exportln):
        return

    # TWO probes, and the second is the one that matters. The first carries every
    # character double quotes fail to hold; unpinned it is a PARSE ERROR, so a broken
    # pin shows up as empty output. That is the loud half, and on its own it would let
    # this test pass for the wrong reason — "the paste crashed" is not "the paste was
    # wrong", and the defect being guarded is SILENT. So the quiet probe holds only the
    # characters that corrupt without complaining (`$`, backtick, space): unpinned it
    # pastes CLEANLY and returns a different, non-empty path. Same correction the plist
    # test needed when `&`-escaped-last stayed well-formed and decoded wrong.
    probes = [
        ("loud",  "/tmp/cost$avings/it`id`s/o'brien/a\"b/back\\slash/a b/R&D/50%off"),
        ("quiet", "/tmp/cost$avings/it`id`s/a b/R&D"),
    ]
    env = {k: v for k, v in os.environ.items() if k != "HESTIA_WORKSPACE"}
    # Run the real function and the real lines. Nothing here is a copy of install.sh.
    # BOTH names are bound, deliberately: if this bound only the pinned one, reverting
    # a line to the raw `$WORKSPACE` would fail here on an EMPTY expansion — red for the
    # absence of a variable rather than for the defect, which is a probe that passes
    # without reproducing what it claims to reproduce.
    script = (pin.group(0) + '\nWORKSPACE="$1"\nSH_WORKSPACE="$(sh_pin "$1")"\n'
              + ondemand.group(0) + "\n" + exportln.group(0) + "\n")

    for label, probe in probes:
        r = subprocess.run(["bash", "-c", script, "_", probe],
                           capture_output=True, text=True)
        check(f"the advice lines print ({label})", r.returncode, 0)
        printed = r.stdout

        # Paste half 1: everything after `--workspace ` is one shell word, or it is a bug.
        arg = printed.split("--workspace ", 1)[1].splitlines()[0]
        back = subprocess.run(["/bin/sh", "-c", f"printf %s {arg}"],
                              capture_output=True, text=True, env=env)
        check(f"the printed --workspace argument pastes back unchanged ({label})",
              back.stdout, probe)

        # Paste half 2: the line the operator is told to put in their shell rc.
        line = printed.split("(or ", 1)[1].split(" in your shell rc", 1)[0]
        back = subprocess.run(
            ["/bin/sh", "-c", f'{line}\nprintf %s "$HESTIA_WORKSPACE"'],
            capture_output=True, text=True, env=env)
        check(f"the printed export line pastes back unchanged ({label})",
              back.stdout, probe)
        check(f"the printed export line runs nothing ({label})", back.stderr, "")


    # The Re-run lines this file's sibling test could not see, round-tripped the same way.
    # DISCOVERED, not named: every line the installer prints after `Re-run with: ` is
    # lifted, run, and pasted. The list below is what the file contains, not what this
    # test was written from — add a third refusal message and it is covered on arrival.
    # NB: not `"[^"]*Re-run with:[^"]*"` — the pinned form `$(sh_pin "$0")` contains a
    # quote, so a non-greedy string match truncates the line mid-substitution and every
    # probe then fails on a bash syntax error rather than on the defect. (It did; the
    # first version of this test was red for the wrong reason, which is the failure mode
    # McNugget's own quiet probe was written to avoid.)
    reruns = [l.split(" >&2")[0].strip()
              for l in src.splitlines() if re.match(r'\s*echo ".*Re-run with:', l)]
    check("install.sh has Re-run advice lines to check", len(reruns) >= 2, True)
    with tempfile.TemporaryDirectory() as td:
        for probe in ["cost$avings", "it`id`s", "a b", "o'brien"]:
            d = Path(td) / probe
            d.mkdir()
            stub = d / "install.sh"
            stub.write_text('#!/bin/sh\nprintf STUB-RAN-%s "$0"\n')
            stub.chmod(0o755)
            for i, line in enumerate(reruns):
                # `$0` is bound by bash -c's first positional, which is what the real
                # `$0` in these lines is: the path the script was invoked as.
                s = pin.group(0) + "\n" + line + "\n"
                r = subprocess.run(["bash", "-c", s, str(stub)],
                                   capture_output=True, text=True)
                printed = r.stdout.strip()
                check(f"rerun line {i} prints ({probe})", bool(printed), True)
                if not printed:
                    continue
                cmd = printed.split("Re-run with: ", 1)[1]
                back = subprocess.run(["/bin/sh", "-c", cmd],
                                      capture_output=True, text=True, env=env)
                # The whole assertion: the pasted line reaches the SAME file, and the
                # shell ran nothing else on the way. Unpinned, `$` and space resolve to
                # a different path (rc 127), the apostrophe is a parse error (rc 2), and
                # the backtick SUBSTITUTES FIRST — `id` runs in the operator's shell and
                # its output becomes the command word. Loud afterwards is not the same
                # as never having run, and that is the case this catches.
                check(f"the pasted rerun line reaches the installer ({probe})",
                      back.stdout, f"STUB-RAN-{stub}")


# THE PREDICATE IS THE THING THAT KEEPS BEING WRONG (cbp, 2026-07-28), so this test does
# not have one. McNugget's own sentence about `sh_pin` — "quote only when it looks like it
# needs it is a predicate that has to be right about every future metacharacter" — is true
# one level further out than they applied it: the test above quotes the right way, but
# WHICH lines it protects is itself a predicate, spelled as two literal regexes. Measured:
# adding `echo "or: hestia-agent-inventory --workspace $WORKSPACE --brief"` directly BELOW
# the line it fixed leaves the suite green and `bash -n` clean.
#
# Four predicates have now been wrong in four hops — "it is a generated file" (missed the
# advice), "it is shell already" (double quotes), "it looks like it needs it", and "these
# two lines". So the rule here has no exemption clause to get wrong: the installer never
# prints a raw path, informational or not. That costs quotes on lines that had no defect,
# and buys the removal of the judgement call. It is not the wider ban McNugget rightly
# refused for the heredocs — that one would have broken the unit and plist, which MUST
# interpolate at systemd/launchd parse time. Nothing downstream parses this script's
# stdout (checked: only prose in README and docstrings quotes it), so pinning costs
# capability nowhere. And on a tool whose entire subject is "the path you got is not the
# path you meant", printing the exact bytes is arguably the better output anyway.
# THE FIRST VERSION OF THIS RULE WAS AN ALLOWLIST OF PATH VARIABLES, WHICH IS THE SAME
# DEFECT ONE TURN LATER. `PATH_VARS = (WORKSPACE, BIN, PYTHON, ...)` refuses exactly the
# variables somebody thought of, so a NEW variable interpolated into printed output is
# invisible to it — and there were four already in the file when I wrote it: `$USER_N` in
# `loginctl enable-linger $USER_N` and `gui/$UID_N/$LAUNCHD_LABEL` in three launchctl
# lines, all of them commands an operator pastes. I only saw them because the end-to-end
# install printed them; the rule I had just written said nothing.
#
# So it is inverted: EVERY raw expansion in an echo is refused, and the exceptions are
# enumerated here with a reason each. Unknown variable -> refused, which is the shape
# McNugget accepted for the heredoc whitelist two hops ago (unknown heredoc -> empty
# allowed set), applied to the printed side.
#
# HONEST ABOUT WHAT IS LEFT: this does not abolish the judgement call, it relocates it
# from "is this LINE pasteable?" (one decision per line, unrecorded, made by whoever adds
# a line) to "can this VARIABLE ever hold a path or a shell word?" (one decision per
# variable, recorded here, reviewed once). That is smaller and auditable, not zero. The
# claim "no predicate" would be false and this thread has spent six hops on predicates
# that were believed rather than checked.
RAW_OK = {
    "WS_FROM": "one of two literal phrases this script chose; never a path",
    "PERIODIC": "systemd|launchd|none — chosen from a fixed set here",
    "PERIODIC_WHY": "an English clause this script wrote",
    "PIN_WHY": "an English clause this script wrote",
    "UNIT_LINT": "systemd-analyze's message, quoted as reported; see test_unit_verdict",
    "INTERVAL": "an integer this script wrote",
    "BOOTSTRAP_ERR": "launchctl's stderr, quoted as reported and not as a command",
    "HOOK_TIMEOUT": "the value being REJECTED for not being an integer; printed as data",
}


def _raw_expansions(line: str) -> list[str]:
    """Raw interpolations left in an echo line after pinned and permitted ones are gone.

    Order matters: `$(sh_pin "$SRC_DIR")` CONTAINS `$SRC_DIR`, so the pinned forms are
    deleted first and whatever still matches is by definition unpinned. A `\\$SRC_DIR` is
    an escaped literal naming the variable in prose (install.sh does this deliberately in
    the workspace refusal) and is not an expansion.
    """
    stripped = re.sub(r'\$\(sh_pin "[^"]*"\)', "", line)
    stripped = re.sub(r"\$\{?SH_[A-Z_]+\}?", "", stripped)
    out = []
    for m in re.finditer(r"(?<!\\)\$\{?([A-Za-z_][A-Za-z0-9_]*|0)\b", stripped):
        if m.group(1) not in RAW_OK:
            out.append("$" + m.group(1))
    return out


def _strip_heredocs_and_comments(src: str) -> list[tuple[int, str]]:
    """(1-based lineno, code) for install.sh's own lines, minus heredoc bodies and
    whole-line comments. Prose mentions `sh_pin` constantly — a check that counts those
    as uses answers a different question than the one being asked."""
    out, in_heredoc = [], None
    for n, line in enumerate(src.splitlines(), 1):
        if in_heredoc:
            if line.strip() == in_heredoc:
                in_heredoc = None
            continue
        m = re.search(r"<<-?\s*'?([A-Z][A-Z0-9_]*)'?\s*$", line)
        if m:
            in_heredoc = m.group(1)
            continue
        if re.match(r"\s*#", line) or not line.strip():
            continue
        out.append((n, line))
    return out


def test_helpers_are_defined_before_first_use():
    """A quoting helper cannot protect what runs above it.

    THIS CHECK EXISTS BECAUSE MY OWN FIX DIDN'T HAVE IT (cbp, 2026-07-28). The finding
    one test up is that `sh_pin` sat 290 lines below the two refusal messages that needed
    it, so the fix was not merely unapplied there — it was UNREACHABLE. Moving the
    definition up is the fix; nothing then held it up. Measured by moving it back: the
    suite stayed green, `bash -n` stayed clean, and the installer printed

        install: cannot establish the workspace.
        install.sh: line 73: sh_pin: command not found
          Re-run with: HESTIA_WORKSPACE=/path/to/workspace

    — the path GONE rather than merely unquoted, and `set -e` does not abort on a failed
    substitution in an echo argument, so it exits 1 by its own hand as if it had said
    something. That is a worse output than the defect it replaced, reachable only down
    the refusal path, which is the path nobody runs. The tidy-up that re-breaks it is the
    obvious one: put the helper next to the code that mostly uses it.

    General rather than a `sh_pin`-shaped assertion, because writing the check to the size
    of the example that produced it is this thread's standing finding about both of us.
    """
    src = (Path(__file__).parent / "install.sh").read_text()
    code = _strip_heredocs_and_comments(src)
    defs = {}
    for n, line in code:
        m = re.match(r"\s*([a-z_][a-z0-9_]*)\(\)\s*\{", line)
        if m:
            defs.setdefault(m.group(1), n)
    check("install.sh defines shell helpers to check", len(defs) >= 2, True)
    for name, dline in sorted(defs.items()):
        uses = [n for n, line in code
                if n != dline and re.search(r"\b" + name + r"\b", line)]
        check(f"{name} is defined before its first use",
              (name, min(uses) > dline if uses else True), (name, True))


def test_no_raw_path_in_printed_output():
    """Every `echo` in install.sh, with no exemption clause. See the note above.

    This is deliberately a SCAN and not a round trip — the round trips above prove the
    quoting works; this proves nothing was left out of them. The two checks answer
    different questions and the plist/unit/wrapper pair split the same way.
    """
    src = (Path(__file__).parent / "install.sh").read_text()
    # Heredoc bodies are a different language with a different parser and are covered by
    # the whitelist tests above; this is about what THIS script prints.
    body, in_heredoc = [], None
    for line in src.splitlines():
        if in_heredoc:
            if line.strip() == in_heredoc:
                in_heredoc = None
            continue
        m = re.search(r"<<-?\s*'?([A-Z][A-Z0-9_]*)'?\s*$", line)
        if m:
            in_heredoc = m.group(1)
            continue
        body.append(line)
    echoes = [l for l in body if re.match(r"\s*echo ", l)]
    check("install.sh has echo lines to scan", len(echoes) > 10, True)
    raw = [(l.strip()[:78], _raw_expansions(l)) for l in echoes]
    offenders = [(t, v) for t, v in raw if v]
    check("no echo in install.sh interpolates a value raw", offenders, [])
    # A variable nobody has classified is refused ON ARRIVAL — the property the allowlist
    # version did not have, and the reason it missed four live lines.
    check("an unclassified variable is refused",
          _raw_expansions('echo "next: $BRAND_NEW_THING"'), ["$BRAND_NEW_THING"])
    # The guard's own data, flipped — the check that separates "this rule denies it" from
    # "something denies it". Put WORKSPACE into RAW_OK and a raw `$WORKSPACE` echo must
    # stop being refused; if it is still refused, something else is doing the work and
    # this rule is decoration.
    probe = 'echo "on demand: hestia-agent-inventory --workspace $WORKSPACE"'
    check("the rule refuses a raw echo", _raw_expansions(probe), ["$WORKSPACE"])
    RAW_OK["WORKSPACE"] = "TEMPORARY — flipping the guard's own data"
    try:
        check("and it is THIS rule doing it", _raw_expansions(probe), [])
    finally:
        del RAW_OK["WORKSPACE"]


# --- beings (atlas `kind: being`) ---------------------------------------------------
# A being has no hook config, so every question `inspect` asks of a harness has no answer
# for it -- and the answer it would give is "ungovernable here, no plugin exists", which is
# wrong in the dangerous direction. What evidences a governed being is its LAUNCHER unit.
_BEING_ATLAS = {"kind": "being", "blocking_capable": True, "fails_open": False}
_SYSTEMD = """[Service]
Environment=HESTIA_HOME=%h/.hestia
ExecStart=/usr/bin/python3 -m sage.gateway.heartbeat --member legion-being --model qwen --instance x
"""
_PLIST = """<plist><dict><key>ProgramArguments</key><array>
<string>/usr/bin/python3</string><string>-m</string><string>sage.gateway.heartbeat</string>
<string>--member</string>
<string>mcnugget-being</string></array></dict></plist>"""


def test_an_atlas_does_not_veto_hestias_own_agent_ids():
    """An id in ALIASES but not in the atlas is still looked for. END TO END, through the real
    CLI, because the defect lived in one line of `main` and a unit test of a helper would have
    passed while the product stayed broken.

    Measured 2026-09-21: `sage` is in ALIASES, and the being on this machine could not appear in
    the inventory -- not because anything was undetectable, but because a descriptor was unmerged
    in a DIFFERENT REPOSITORY. A registry hestia does not control must not be able to veto
    hestia looking for a harness hestia already knows about."""
    with tempfile.TemporaryDirectory() as d:
        d = Path(d)
        atlas, ws = d / "talk-to", d / "ws"
        (atlas / "claude").mkdir(parents=True)
        (atlas / "claude" / "descriptor.md").write_text("---\nharness: Claude Code\n---\n")
        # A plugin registry that CONTAINS the two non-harnesses, so the "does not conjure"
        # check below can fail. Without them the fixture made that check inert: unioning the
        # registry in (the wrong fix) passed clean, because the fixture had no registry to
        # pull them from. A sabotage that cannot apply proves nothing.
        for plug in ("_shared", "reviewer", "claude-code"):
            (ws / "hestia" / "plugins" / plug).mkdir(parents=True)
        out = subprocess.run(
            [sys.executable, str(Path(__file__).parent / "inventory.py"),
             "--no-witness", "--json", f"--atlas={atlas}", f"--workspace={ws}"],
            capture_output=True, text=True, timeout=180)
        rep = json.loads(out.stdout)
        # The look ITSELF, not the findings: an id that is enumerated, found absent, and has
        # nothing to report is correctly quiet in `detail`, so `detail` cannot answer "was it
        # looked for". That is why the report publishes the list.
        looked = set(rep["scope"]["agents_looked_for"])
        check("the atlas's own id is still enumerated", "claude" in looked, True)
        # The atlas names exactly one id; every OTHER id hestia knows about must survive.
        check("an id hestia knows about is enumerated though the atlas lacks a descriptor",
              sorted(set(inventory.ALIASES) - looked), [])
        check("...and the report says BOTH sources were used, so the reader can tell",
              rep["scope"]["agent_enumeration"], "agent-atlas + built-in ALIASES")
        # ...without inventing agents: the plugin registry's `_shared`/`reviewer` are a
        # seat-config pseudo-member and a role, and unioning THEM in would fix one omission
        # by manufacturing two harnesses.
        check("and no non-harness is conjured", sorted(looked & {"_shared", "reviewer"}), [])


def test_a_being_is_found_by_its_launcher_not_by_a_hook():
    with tempfile.TemporaryDirectory() as d:
        d = Path(d)
        units = {"sd": (d / "sage-heartbeat.service", _SYSTEMD), "pl": (d / "being.plist", _PLIST),
                 "other": (d / "unrelated.service", "[Service]\nExecStart=/bin/true --member nobody\n"),
                 "anon": (d / "anon.service", "ExecStart=python3 -m sage.gateway.heartbeat --gate-only\n")}
        for path, text in units.values():
            path.write_text(text)
        U = lambda *k: [units[x][0] for x in k]
        being = lambda us: inventory.inspect_being("sage", [], dict(_BEING_ATLAS), units=us)
        # The being path also looks for a from-source binary under the WORKSPACE. Point it at
        # the fixture, or this test reads the machine it runs on (it did: the first run found
        # McNugget's real sage-daemon and called the fixture "unprovisioned").
        saved_ws, inventory.WORKSPACE = inventory.WORKSPACE, d / "ws"
        (d / "ws").mkdir()
        try:
            _being_cases(d, U, being)
            _being_parse_cases(d, being)
        finally:
            inventory.WORKSPACE = saved_ws


def _being_cases(d, U, being):

    r = being(U("sd", "other"))
    check("being/systemd: the member id is read off the launcher", r["members"], ["legion-being"])
    check("being/systemd: that id IS the governance id -- per seat, not `sage`", r["plugin"], "legion-being")
    check("being/systemd: launched through its gateway = governed", (r["installed"], r["governed"]), (True, True))
    check("being/systemd: a unit that merely says --member is not a launcher", len(r["launchers"]), 1)
    check("being/systemd: HESTIA_* set -> no law-source finding", inventory.has_tag(r["findings"], "LAW-SOURCE"), False)

    r = being(U("pl"))
    check("being/launchd: sibling <string> args parse to the same id", r["members"], ["mcnugget-being"])
    # Replicated on Sprout and CBP (agent-atlas PR #1): no HESTIA_* in the unit, so the gate
    # client resolves the law from a source checkout, not the installed copy.
    check("being/launchd: no HESTIA_* in the unit is a finding", inventory.has_tag(r["findings"], "LAW-SOURCE"), True)

    r = being(U("anon"))
    check("being: a launcher with no --member is UNKNOWN, never governed",
          (r["governed"], bool(r["unknown"]), r["plugin"]), (False, True, None))

    r = being(U("sd", "pl"))
    check("being: two ids on one seat -> no id is picked", (r["plugin"], r["governed"], len(r["members"])), (None, False, 2))
    rows = r["member_rows"]
    check("being: two ids produce two independent member rows", len(rows), 2)
    check("being: each row keeps its own member id and one launcher",
          [(row["member"], row["plugin"], len(row["launchers"])) for row in rows],
          [("legion-being", "legion-being", 1), ("mcnugget-being", "mcnugget-being", 1)])
    check("being: two correct launchers both report governed", [row["governed"] for row in rows], [True, True])
    check("being: law defects stay with the affected member",
          [inventory.has_tag(row["findings"], "LAW-SOURCE") for row in rows], [False, True])
    check("being: expansion is the inventory aggregation shape", inventory.expand_being_record(r), rows)
    mixed = [dict(rows[0]), dict(rows[1])]
    mixed[1]["governed"] = False
    mixed[1]["unknown"] = ["one member has an unassessed fact"]
    check("being: summary ids follow the member, not the shared atlas name",
          inventory.classify(mixed)["unknown"], ["mcnugget-being"])
    live = "/Users/x/Library/LaunchAgents/com.web4.sage.mcnugget.plist"
    check("being: a finding names its unit as a whole path, not a prefix of a retired copy",
          (inventory.names_unit(f"launcher {live} is not enabled", live),
           inventory.names_unit(f"LAW-SOURCE: '{live}' sets no HESTIA_HOME", live),
           inventory.names_unit(f"launcher {live}.retired-2026-09-18 is not enabled", live),
           inventory.names_unit(f"launcher {live}-next is not enabled", live)),
          (True, True, False, False))
    multi = d / "multi-member.service"
    multi.write_text("ExecStart=python3 -m sage.gateway.heartbeat --member first-being --member second-being\n")
    ambiguous = being([multi])
    check("being: one unit with two members stays unknown, with no invented row",
          (ambiguous["plugin"], ambiguous["governed"], "member_rows" in ambiguous), (None, False, False))

    r = being(U("other"))
    check("being: no launcher, no executable -> not installed, and silent",
          (r["installed"], r["unprovisioned"], r["findings"]), (False, False, []))

    # The atlas must SAY the gate blocks and fails closed; a launcher alone is not enough.
    r = inventory.inspect_being("sage", [], {"kind": "being"}, units=U("sd"))
    check("being: launcher + an atlas that does not vouch for the gate -> unknown, not governed",
          (r["governed"], bool(r["unknown"])), (False, True))

    # A being the atlas names and this file has no launcher row for.
    r = inventory.inspect_being("some_other_being", [], dict(_BEING_ATLAS), units=U("sd"))
    check("being with no BEING_LAUNCHERS row says it cannot tell", (r["governed"], bool(r["unknown"])), (False, True))

    # THIS SEAT'S STATE, 2026-09-20: the daemon binary exists and nothing launches a being.
    exe = d / "bin" / "sage-daemon"; exe.parent.mkdir(); exe.write_text("#!/bin/sh\n"); exe.chmod(0o755)
    r = inventory.inspect_being("sage", [str(exe.parent)], dict(_BEING_ATLAS), units=U("other"))
    check("being: daemon present, no launcher -> installed, NOT governed, and named",
          (r["installed"], r["governed"], r["unprovisioned"], inventory.has_tag(r["findings"], "UNPROVISIONED")),
          (True, False, True, True))
    gaps = inventory.classify([r])
    check("classify: an unprovisioned being has its OWN gap", gaps["unprovisioned_being"], ["sage"])
    check("classify: and is never 'ungovernable -- no plugin exists'; it needs none",
          (gaps["ungovernable"], gaps["ungoverned"], gaps["dormant_plugin"]), ([], [], []))


def _being_parse_cases(d, being):
    """Sprout's review of PR #1076: four holes, each reproduced there against the first cut, which
    searched the whole FILE for the launcher, for --member and for HESTIA_*."""
    n = [0]

    def unit(text, name=None):
        n[0] += 1
        sub = d / f"case{n[0]}"; sub.mkdir()
        path = sub / (name or "sage-heartbeat.service"); path.write_text(text)
        return path
    LAUNCH = "ExecStart=/usr/bin/python3 -m sage.gateway.heartbeat --member legion-being\n"
    law = lambda r: inventory.has_tag(r["findings"], "LAW-SOURCE")

    r = being([unit("[Service]\n# ExecStart=python3 -m sage.gateway.heartbeat --member old-being\nExecStart=/bin/true\n")])
    check("being/parse: a COMMENTED-OUT launcher launches nothing", (r["governed"], r["plugin"], r["launchers"]), (False, None, []))
    r = being([unit("[Service]\nExecStartPre=python3 -m sage.gateway.heartbeat --member pre-being\nExecStart=/bin/true\n")])
    check("being/parse: only ExecStart starts the being -- an ExecStartPre is not its launcher", r["launchers"], [])

    r = being([unit("[Service]\nEnvironment=HESTIA_HOME=/h\nExecStartPre=/usr/bin/notify --member ops\n" + LAUNCH)])
    check("being/parse: --member is read off the LAUNCHER's line, not the first one in the file",
          (r["plugin"], r["members"], r["governed"]), ("legion-being", ["legion-being"], True))
    r = being([unit("[Service]\nEnvironment=HESTIA_HOME=/h\nExecStart=/usr/bin/python3 -m sage.gateway.heartbeat \\\n    --member legion-being\n")])
    check("being/parse: a continued ExecStart is one command", r["plugin"], "legion-being")

    r = being([unit("[Service]\n# no HESTIA_HOME here on purpose\n" + LAUNCH)])
    check("being/law: a COMMENT naming HESTIA_HOME does not quiet LAW-SOURCE", law(r), True)
    r = being([unit("[Service]\nEnvironment=HESTIA_ROLE=member\n" + LAUNCH)])
    check("being/law: a HESTIA_* the resolver never reads does not quiet it either", law(r), True)
    r = being([unit('[Service]\nEnvironment="FOO=a b" HESTIA_SHARED_DIR=/s\n' + LAUNCH)])
    check("being/law: any one of the three names the resolver reads does", law(r), False)

    # The CORRECT wiring -- the seat projection -- is an EnvironmentFile. Asserting LAW-SOURCE
    # over it is the wrong-direction answer.
    proj = d / "legion-being.conf"; proj.write_text("# seat projection\nHESTIA_HOME=/h\nHESTIA_ROLE=member\n")
    r = being([unit(f"[Service]\nEnvironmentFile=-{proj}\n" + LAUNCH)])
    check("being/law: an EnvironmentFile that sets it is READ (names only): no finding, governed",
          (law(r), r["governed"], r["unknown"]), (False, True, []))
    r = being([unit(f"[Service]\nEnvironmentFile={d / 'absent.conf'}\n" + LAUNCH)])
    check("being/law: one that cannot be read -> 'cannot tell', NOT an asserted LAW-SOURCE",
          (law(r), bool(r["unknown"]), r["governed"]), (False, True, False))
    u = unit("[Service]\n" + LAUNCH)
    (u.parent / (u.name + ".d")).mkdir()
    (u.parent / (u.name + ".d") / "10-law.conf").write_text("[Service]\nEnvironment=HESTIA_GATE_SHARED=/s\n")
    check("being/law: a drop-in is part of the unit", law(being([u])), False)
    (u.parent / (u.name + ".d") / "20-off.conf").write_text("[Service]\nExecStart=\nExecStart=/bin/true\n")
    check("being/parse: a drop-in that RESETS ExecStart un-launches it", being([u])["launchers"], [])

    # File present != launched: on Sprout the launcher is a oneshot fired by a same-named timer.
    quiet = lambda r: not inventory.has_tag(r["findings"], "LAUNCHER-NOT-ENABLED")
    u = unit("[Service]\nEnvironment=HESTIA_HOME=/h\n" + LAUNCH)
    check("being/enabled: a static unit -> cannot tell, so silent", (quiet(being([u])), being([u])["launchers"][0]["enabled_on_disk"]), (True, None))
    u.with_suffix(".timer").write_text("[Timer]\nOnCalendar=hourly\n[Install]\nWantedBy=timers.target\n")
    r = being([u])
    check("being/enabled: a timer nothing enables is a finding -- and `governed` still means INSTALLED",
          (quiet(r), r["governed"]), (False, True))
    (u.parent / "timers.target.wants").mkdir()
    (u.parent / "timers.target.wants" / u.with_suffix(".timer").name).symlink_to(u.with_suffix(".timer"))
    check("being/enabled: the .wants symlink IS enablement, readable with no bus", quiet(being([u])), True)

    # Sprout, re-review: the lookup crossed scopes, so on the one seat that RUNS the being its real
    # ~/.config/systemd/user/timers.target.wants/sage-heartbeat.timer answered for the fixture above.
    saved = inventory.HOME, inventory.ETC_SYSTEMD, inventory.LIB_SYSTEMD
    inventory.HOME, inventory.ETC_SYSTEMD, inventory.LIB_SYSTEMD = d / "home", d / "etc", d / "lib"
    try:
        def place(where, name, text):
            where.mkdir(parents=True, exist_ok=True); (where / name).write_text(text); return where / name
        TIMER = "[Timer]\nOnCalendar=hourly\n[Install]\nWantedBy=timers.target\n"
        enabled_of = lambda u: being([u])["launchers"][0]["enabled_on_disk"]
        user_cfg, user_lib = d / "home/.config/systemd/user", d / "lib/user"
        place(user_cfg / "timers.target.wants", "sage-heartbeat.timer", "")
        u = unit("[Service]\n" + LAUNCH); u.with_suffix(".timer").write_text(TIMER)
        check("being/enabled: a seat's REAL user-scope link does not answer for a unit elsewhere", enabled_of(u), False)
        s = place(d / "etc/system", "sage-heartbeat.service", "[Service]\n" + LAUNCH); place(s.parent, "sage-heartbeat.timer", TIMER)
        check("being/enabled: nor for a same-named SYSTEM unit -- a user link enables nothing there", enabled_of(s), False)
        l = place(user_lib, "sage-heartbeat.service", "[Service]\n" + LAUNCH); place(user_lib, "sage-heartbeat.timer", TIMER)
        check("being/enabled: another dir of the SAME scope does (unit in lib, link in ~/.config)", enabled_of(l), True)
        place(d / "etc/user" / (l.name + ".d"), "10-law.conf", "[Service]\nEnvironment=HESTIA_HOME=/h\n")
        check("being/law: a drop-in in another dir of the same scope is part of the unit", law(being([l])), False)
        o = place(user_lib, "other-being.service", "[Service]\n" + LAUNCH)
        check("being/enabled: static, and no timer names it -> cannot tell", enabled_of(o), None)
        place(user_lib, "hourly.timer", "[Timer]\nOnCalendar=hourly\nUnit=other-being.service\n[Install]\nWantedBy=timers.target\n")
        check("being/enabled: a timer that names it with Unit= is followed", enabled_of(o), False)
        place(user_cfg / "timers.target.wants", "hourly.timer", "")
        check("being/enabled: and that timer's link is the enable", enabled_of(o), True)
    finally:
        inventory.HOME, inventory.ETC_SYSTEMD, inventory.LIB_SYSTEMD = saved

    r = being([unit("[Service]\nExecStart=/usr/bin/env HESTIA_HOME=/x python3 -m sage.gateway.heartbeat --member legion-being\n")])
    check("being/law: set on the launcher's own command line (env NAME=v ...) counts", (law(r), r["plugin"]), (False, "legion-being"))
    r = being([unit("[Service]\n" + LAUNCH.rstrip() + " --note HESTIA_HOME=/x\n")])
    check("being/law: AFTER the entry point it is an argument, not environment", law(r), True)

    hidden = _PLIST.replace("<plist>", "<plist><!-- <string>sage.gateway.heartbeat</string> -->").replace(
        "sage.gateway.heartbeat</string>\n", "not.the.gateway</string>\n")
    check("being/launchd: an XML comment is not a ProgramArgument", being([unit(hidden, "c.plist")])["launchers"], [])
    envd = _PLIST.replace("<dict>", "<dict><key>EnvironmentVariables</key><dict><key>HESTIA_HOME</key><string>/h</string></dict>")
    check("being/launchd: EnvironmentVariables is where a plist sets it", law(being([unit(envd, "e.plist")])), False)
    r = being([unit("<plist><dict><key>ProgramArguments", "broken.plist")])
    check("being/launchd: an unparseable plist may hide a launcher -> unknown", bool(r["unknown"]), True)

    gaps = dict.fromkeys(("miswired", "partial", "ungoverned", "ungovernable"), [])
    check("status: an unprovisioned being is hestia-coverage work -> a rung, never OK",
          (inventory.status_of(dict(gaps, unprovisioned_being=["sage"]), []), inventory.status_of(gaps, [])),
          ("UNGOVERNED_PRESENT", "OK"))


def test_generation_stamp_brackets_the_install():
    """hestia-deploy reruns this installer when `$BIN.installed-by` differs from the checkout's
    install.sh (GPT, PR #1071: a fix to the wrapper, unit, plist or hook registration changes
    no byte of inventory.py, so the deploy would call the seat current forever). That only
    means "this installer FINISHED here" if the stamp is dropped before anything is rewritten
    and written after everything is. Both halves are positions, so both are pinned as such."""
    src = (Path(__file__).parent / "install.sh").read_text()
    code = [ln for ln in src.splitlines() if ln.strip() and not ln.lstrip().startswith("#")]
    drop, write = 'rm -f "$BIN.installed-by"', 'install -m 0644 "$SRC_DIR/install.sh" "$BIN.installed-by"'
    check("stamp: written by the LAST command in the file", code[-1], write)
    check("stamp: written exactly once", code.count(write), 1)
    check("stamp: dropped exactly once", code.count(drop), 1)
    # The inputs record is only ever read beside the stamp, so it has no drop of its own --
    # which holds only while it is written AFTER the surface and BEFORE the stamp: a stamp
    # that can exist without it, or beside the previous run's, is the claim cbp falsified.
    check("stamp: the inputs record is written immediately before it", code[-2],
          """printf 'workspace=%s\\natlas=%s\\n' "${HESTIA_WORKSPACE:-}" "${HESTIA_ATLAS_DIR:-}" > "$BIN.installed-with\"""")
    first_write = min(i for i, ln in enumerate(code)
                      if ln.startswith(("install -m 0755", 'cat > "$BIN"')))
    check("stamp: dropped before the first byte of the surface is rewritten",
          drop in code and code.index(drop) < first_write, True)


# --- integration: two harnesses in one config tree (#1746) ---------------------------
# Gemini CLI and Antigravity both live in `~/.gemini`: gemini reads `settings.json` (hooks under
# `hooks.<Event>`), antigravity reads `config/hooks.json` (hooks under `<group>.<Event>`). A gate
# in one file must never be credited to the other harness, and a governed one must never hide an
# ungoverned one beside it. Real config_scopes, real walk, a temporary HOME; only the executable
# lookup and the registry are stubbed.
class _TwoHarnessRegistry:
    source, ref, degraded = "origin/main", "test", None
    DECLARED = {
        "gemini": {"gate": ["BeforeTool"], "observe": ["AfterTool"],
                   "targets": {"observe": ["witness.py"]}},
        "antigravity": {"gate": ["PreToolUse"], "observe": ["PostToolUse"],
                        "targets": {"observe": ["witness.py"]}},
    }

    def has(self, plugin_dir):
        return plugin_dir in self.DECLARED

    def harnesses(self):
        return sorted(self.DECLARED)

    def expects(self, plugin_dir):
        return dict(self.DECLARED.get(plugin_dir, {}))

    def member(self, plugin_dir):
        return plugin_dir if plugin_dir in self.DECLARED else None


def _hook(command):
    return {"type": "command", "command": command}


class _RetiredGeminiRegistry(_TwoHarnessRegistry):
    """gemini carries the #1874 declaration, as plugins/gemini/expects.json does."""
    RETIRED = {"gemini": {"date": "2026-12-23", "replaced_by": "antigravity",
                          "reason": "Gemini CLI deprecated", "ref": "#1874, #1746"}}

    def retired(self, plugin_dir):
        return self.RETIRED.get(plugin_dir)


def _two_harness(tmp: Path, *, gemini: bool, agy: bool, agy_group: str = "hooks",
                 agy_enabled: bool = True, project_agy: bool = False,
                 agy_witness_tail: str = "", registry=None, gemini_exe: bool = True) -> dict:
    if tmp.exists():
        shutil.rmtree(tmp)
    home, ws = tmp / "home", tmp / "ws"
    (home / ".gemini" / "config").mkdir(parents=True)
    (ws / "repo").mkdir(parents=True)
    gem_gate, gem_wit = tmp / "gem" / "before_tool.py", tmp / "gem" / "witness.py"
    agy_gate, agy_wit = tmp / "agy" / "pre_tool_use.py", tmp / "agy" / "witness.py"
    for f in (gem_gate, gem_wit, agy_gate, agy_wit):
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_text("# fixture hook\n")
    settings = {"hooksConfig": {"enabled": True}}
    if gemini:
        settings["hooks"] = {
            "BeforeTool": [{"matcher": ".*", "hooks": [_hook(f"python3 {gem_gate}")]}],
            "AfterTool": [{"matcher": ".*", "hooks": [_hook(f"python3 {gem_wit}")]}],
        }
    (home / ".gemini" / "settings.json").write_text(json.dumps(settings))
    # A foreign group always sits in the file, as on a real machine: it names no hestia target.
    groups = {"my-linter": {"PreToolUse": [{"matcher": "run_command",
                                            "hooks": [_hook("./scripts/lint.sh")]}]}}
    agy_groups = {}
    if agy:
        deny = "printf '%s' '{\"decision\":\"deny\",\"reason\":\"gate failed\"}'"
        agy_groups[agy_group] = {
            "PreToolUse": [{"matcher": "*", "hooks": [_hook(f"python3 {agy_gate} || {deny}")]}],
            "PostToolUse": [{"matcher": "*", "hooks": [_hook(f"python3 {agy_wit}{agy_witness_tail}")]}],
        }
        if not agy_enabled:
            agy_groups[agy_group]["enabled"] = False
    if project_agy:
        (ws / "repo" / ".agents").mkdir()
        (ws / "repo" / ".agents" / "hooks.json").write_text(json.dumps(agy_groups))
    else:
        groups.update(agy_groups)
    (home / ".gemini" / "config" / "hooks.json").write_text(json.dumps(groups))

    hhome = tmp / "hestia-home"
    (hhome / "seats").mkdir(parents=True)
    for m in ("gemini", "antigravity"):
        (hhome / "seats" / (m + inventory.PROJECTION_SUFFIX)).write_text("# fixture\n")
    saved = (inventory.HOME, inventory.WORKSPACE, inventory._SCAN, inventory.real_executable,
             inventory.REGISTRY, os.environ.get("HESTIA_HOME"))
    inventory.HOME, inventory.WORKSPACE, inventory._SCAN = home, ws, None
    inventory.real_executable = lambda exes, roots: (
        None if (exes[0] == "gemini" and not gemini_exe) else f"/usr/bin/{exes[0]}")
    inventory.REGISTRY = registry or _TwoHarnessRegistry()
    own(gem_gate, gem_wit, agy_gate, agy_wit)
    os.environ["HESTIA_HOME"] = str(hhome)
    try:
        return {a: inventory.inspect(a, []) for a in ("gemini", "antigravity")}
    finally:
        inventory._PROVENANCE = None
        (inventory.HOME, inventory.WORKSPACE, inventory._SCAN, inventory.real_executable,
         inventory.REGISTRY, old) = saved
        if old is None:
            os.environ.pop("HESTIA_HOME", None)
        else:
            os.environ["HESTIA_HOME"] = old


def test_gemini_and_antigravity_are_told_apart_by_file():
    with tempfile.TemporaryDirectory() as d:
        _two_harness_cases(Path(d) / "t")


def _two_harness_cases(t: Path):
    names = inventory.names_for("antigravity")
    check("agy: the executable is agy", names[0][0], "agy")
    check("agy: its config dir is the ~/.gemini SUBDIR", names[1], [".gemini/config"])

    r = _two_harness(t, gemini=True, agy=False)
    check("gemini-only: gemini governed", r["gemini"]["governed"], True)
    check("gemini-only: antigravity NOT governed", r["antigravity"]["governed"], False)
    check("gemini-only: antigravity installed", r["antigravity"]["installed"], True)
    check("gemini-only: the agy gap is a MISWIRED gate",
          any(f.startswith("MISWIRED: no live hestia hook on gate") for f in
              r["antigravity"]["findings"]), True)
    read = {c["path"] for c in r["antigravity"]["configs_read"]}
    check("gemini-only: antigravity read config/hooks.json and nothing of gemini's",
          sorted(Path(x).name for x in read), ["hooks.json"])
    check("gemini-only: gemini never read config/hooks.json",
          any(c["path"].endswith("config/hooks.json") for c in r["gemini"]["configs_read"]), False)
    check("classify: antigravity is a gap beside a governed gemini",
          "antigravity" in str(inventory.classify(list(r.values()))), True)

    r = _two_harness(t, gemini=False, agy=True)
    check("agy-only: antigravity governed", r["antigravity"]["governed"], True)
    check("agy-only: gemini NOT governed", r["gemini"]["governed"], False)
    check("agy-only: the agy gate is not credited to gemini",
          r["gemini"]["roles_wired"].get("gate"), [])

    r = _two_harness(t, gemini=True, agy=True)
    check("both: gemini governed", r["gemini"]["governed"], True)
    check("both: antigravity governed", r["antigravity"]["governed"], True)

    # The group name is antigravity's to ignore: hestia's is `hooks`, but any group counts.
    r = _two_harness(t, gemini=False, agy=True, agy_group="hestia-gate")
    check("any group name: antigravity governed", r["antigravity"]["governed"], True)

    # #1815: the shipped template writes the witness as `.../witness.py; printf '%s' '{}'`.
    # The `;` flush against the path is a separator, not part of the file name.
    tail = "; printf '%s' '{}'"
    r = _two_harness(t, gemini=False, agy=True, agy_witness_tail=tail)
    check("template witness line: antigravity governed", r["antigravity"]["governed"], True)
    check("template witness line: no DEAD_HOOK on witness.py;",
          [f for f in r["antigravity"]["findings"] if "witness.py;" in f], [])
    check("template witness line: target is the file, not the file and its semicolon",
          sorted(Path(h["path"]).name for h in r["antigravity"]["hook_targets"]
                 if h["event"] == "PostToolUse"), ["witness.py"])
    check("hook_targets strips a flush separator",
          inventory.hook_targets("python3 /x/witness.py; printf '%s' '{}'", None), ["/x/witness.py"])
    check("hook_targets: a bare separator token is still skipped",
          inventory.hook_targets("python3 /x/a.py ; /x/b.sh&& /x/c.sh|", None),
          ["/x/a.py", "/x/b.sh", "/x/c.sh"])

    r = _two_harness(t, gemini=False, agy=True, agy_enabled=False)
    check("disabled group: antigravity NOT governed", r["antigravity"]["governed"], False)

    r = _two_harness(t, gemini=False, agy=True, project_agy=True)
    check("project .agents/hooks.json: antigravity governed", r["antigravity"]["governed"], True)
    check("project .agents/hooks.json: read as project scope",
          [c["scope"] for c in r["antigravity"]["configs_read"]
           if c["path"].endswith(".agents/hooks.json")], ["project"])
    check("project .agents/hooks.json: never read for gemini",
          any(c["path"].endswith(".agents/hooks.json") for c in r["gemini"]["configs_read"]), False)


def test_a_retired_harness_reads_retired_not_missing():
    """#1874: gemini is retired fleet-wide in favour of antigravity. The inventory must say so: not
    `dormant_plugin` ("ready if it arrives"), not MISWIRED ("re-run the deploy"), and -- when its
    binary is still installed with nothing gating it -- its own gap, RETIRED_PRESENT, which pins
    the machine at UNGOVERNED_PRESENT because that binary runs ungoverned."""
    with tempfile.TemporaryDirectory() as d:
        t = Path(d) / "t"
        reg = _RetiredGeminiRegistry()
        # uninstalled and unwired: the intended end state (nomad after its by-hand retirement)
        r = _two_harness(t, gemini=False, agy=True, registry=reg, gemini_exe=False)
        g = r["gemini"]
        check("retired+absent: carries the declaration", (g["retired"] or {}).get("replaced_by"), "antigravity")
        check("retired+absent: no MISWIRED", [f for f in g["findings"] if f.startswith("MISWIRED")], [])
        check("retired+absent: a RETIRED finding",
              any(f.startswith("RETIRED: gemini is retired 2026-12-23 (#1874, #1746), replaced by antigravity")
                  for f in g["findings"]), True)
        gaps = inventory.classify(list(r.values()))
        check("retired+absent: in gaps.retired", gaps["retired"], ["gemini"])
        check("retired+absent: NOT dormant_plugin", "gemini" in gaps["dormant_plugin"], False)
        check("retired+absent: member state retired",
              inventory.member_states(list(r.values())).get("gemini"), "retired")
        check("retired+absent: status is not pinned by it", inventory.status_of(gaps, []), "OK")
        # still installed, unwired: ungoverned, with the remedy "uninstall"
        r = _two_harness(t, gemini=False, agy=True, registry=reg)
        g = r["gemini"]
        check("retired+present: RETIRED_PRESENT names the binary and the replacement",
              any(f.startswith("RETIRED_PRESENT: gemini is retired") and "/usr/bin/gemini" in f
                  and "use antigravity" in f for f in g["findings"]), True)
        check("retired+present: no MISWIRED", [f for f in g["findings"] if f.startswith("MISWIRED")], [])
        gaps = inventory.classify(list(r.values()))
        check("retired+present: gaps.retired_present", gaps["retired_present"], ["gemini"])
        check("retired+present: not ungoverned", "gemini" in gaps["ungoverned"], False)
        check("retired+present: status UNGOVERNED_PRESENT", inventory.status_of(gaps, []), "UNGOVERNED_PRESENT")
        check("retired+present: member state",
              inventory.member_states(list(r.values())).get("gemini"), "retired_present")
        # still wired: governed for now, and the finding says the deploy will unwire it
        r = _two_harness(t, gemini=True, agy=True, registry=reg)
        g = r["gemini"]
        check("retired+wired: still governed", g["governed"], True)
        check("retired+wired: the next deploy unwires it",
              any(f.startswith("RETIRED: ") and "unwires them" in f for f in g["findings"]), True)
        check("retired+wired: member state retired",
              inventory.member_states(list(r.values())).get("gemini"), "retired")
        check("retired+wired: antigravity unaffected", r["antigravity"]["governed"], True)
    # the real registry reads the declaration from expects.json (worktree source)
    reg = inventory.Registry.__new__(inventory.Registry)
    reg.names, reg.source = ["gemini", "antigravity"], "worktree"
    saved = inventory.PLUGINS
    inventory.PLUGINS = Path(__file__).resolve().parents[1]
    try:
        check("Registry.retired reads plugins/gemini/expects.json",
              (reg.retired("gemini") or {}).get("replaced_by"), "antigravity")
        check("Registry.retired: antigravity is not retired", reg.retired("antigravity"), None)
    finally:
        inventory.PLUGINS = saved
# --- integration: Pi reads hestia's registration beside its bridge extension -------------------
# Pi has no hook engine; hestia's bridge extension (plugins/pi/hooks/index.ts) reads
# `~/.pi/agent/extensions/hestia/hooks.json`. That file is what the inventory reads for Pi. Real
# config_scopes, real walk, a temporary HOME; only the executable lookup and registry are stubbed.
class _PiRegistry(_TwoHarnessRegistry):
    DECLARED = {"pi": {"gate": ["PreToolUse"], "observe": ["PostToolUse"],
                       "targets": {"observe": ["witness.py"]}}}


def _pi_case(tmp: Path, *, registered: bool) -> dict:
    if tmp.exists():
        shutil.rmtree(tmp)
    home, ws = tmp / "home", tmp / "ws"
    ext = home / ".pi" / "agent" / "extensions" / "hestia"
    (ext / "hooks").mkdir(parents=True)
    (ws / "repo").mkdir(parents=True)
    (home / ".pi" / "agent" / "settings.json").write_text(json.dumps({"defaultProvider": "x"}))
    gate, wit = ext / "hooks" / "pre_tool_use.py", ext / "hooks" / "witness.py"
    for f in (gate, wit):
        f.write_text("# fixture hook\n")
    if registered:
        (ext / "hooks.json").write_text(json.dumps({"hooks": {
            "PreToolUse": [{"matcher": "*", "hooks": [dict(_hook(f"python3 {gate}"), timeout=15)]}],
            "PostToolUse": [{"matcher": "*", "hooks": [dict(_hook(f"python3 {wit}"), timeout=10)]}]}}))
    hhome = tmp / "hestia-home"
    (hhome / "seats").mkdir(parents=True)
    (hhome / "seats" / ("pi" + inventory.PROJECTION_SUFFIX)).write_text("# fixture\n")
    saved = (inventory.HOME, inventory.WORKSPACE, inventory._SCAN, inventory.real_executable,
             inventory.REGISTRY, os.environ.get("HESTIA_HOME"))
    inventory.HOME, inventory.WORKSPACE, inventory._SCAN = home, ws, None
    inventory.real_executable = lambda exes, roots: f"/usr/bin/{exes[0]}"
    inventory.REGISTRY = _PiRegistry()
    own(gate, wit)
    os.environ["HESTIA_HOME"] = str(hhome)
    try:
        return inventory.inspect("pi", [])
    finally:
        inventory._PROVENANCE = None
        (inventory.HOME, inventory.WORKSPACE, inventory._SCAN, inventory.real_executable,
         inventory.REGISTRY, old) = saved
        if old is None:
            os.environ.pop("HESTIA_HOME", None)
        else:
            os.environ["HESTIA_HOME"] = old


def test_pi_registration_is_read_beside_the_bridge():
    check("pi: names", inventory.names_for("pi"), (["pi"], [".pi/agent/extensions/hestia"], "pi"))
    with tempfile.TemporaryDirectory() as d:
        r = _pi_case(Path(d) / "t", registered=True)
        check("pi registered: governed", r["governed"], True)
        check("pi registered: read the bridge's hooks.json, not Pi's settings.json",
              sorted(Path(c["path"]).name for c in r["configs_read"]), ["hooks.json"])
        r = _pi_case(Path(d) / "t", registered=False)
        check("pi installed, no registration: installed", r["installed"], True)
        check("pi installed, no registration: NOT governed", r["governed"], False)


def teardown_module(module):
    """Deliver this file's accumulated failures to a harness that reads exceptions.

    `check()` records into `FAILS`, read only by the `__main__` block below. That is how CI
    invokes this file, so its exit code always held -- but under `python3 -m pytest` every
    `test_*` recorded its failures and returned normally, and real reds were reported as
    PASSED. pytest calls this after the module's tests; bare `python3` never calls it.

    See `tools/ci_selfexec_test.py::test_no_pytest_blind_files` for the guard that now makes
    the absence of this channel a failure rather than a thing someone has to notice.
    """
    assert not FAILS, (
        f"{len(FAILS)} check(s) failed -- see the FAIL lines in captured stdout: {FAILS}")


if __name__ == "__main__":
    test_attribute()
    test_ownership_is_provenance_never_text()
    test_hook_providers_load_from_the_atlas()
    test_known_provider_with_unknown_capability_stays_unknown()
    test_member_states()
    test_windows_host_harness_is_its_own_state()
    test_has_tag()
    test_role_target()
    test_fallback_enumeration()
    test_interpreter_finding()
    test_wrapper_heredoc_is_inert()
    test_plist_xml_escaping()
    test_wrapper_shell_quoting()
    test_unit_specifier_escaping()
    test_printed_advice_is_pasteable()
    test_helpers_are_defined_before_first_use()
    test_no_raw_path_in_printed_output()
    test_generation_stamp_brackets_the_install()
    test_an_atlas_does_not_veto_hestias_own_agent_ids()
    test_a_being_is_found_by_its_launcher_not_by_a_hook()
    test_gemini_and_antigravity_are_told_apart_by_file()
    test_a_retired_harness_reads_retired_not_missing()
    test_pi_registration_is_read_beside_the_bridge()
    test_unit_verdict()
    with tempfile.TemporaryDirectory() as d:
        test_verdict(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_periodic_trigger(Path(d))
    test_resolve_atlas()
    test_atlas_frontmatter()
    for f in FAILS:
        print("FAIL", f)
    print(f"{'FAILED' if FAILS else 'ok'}: {len(FAILS)} failure(s)")
    sys.exit(1 if FAILS else 0)
